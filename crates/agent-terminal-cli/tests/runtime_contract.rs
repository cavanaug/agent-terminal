//! Runtime contract: daemon lifecycle, continuous PTY feed, exited sessions,
//! caller context. Every test runs the real binary against an isolated
//! runtime directory and a unique instance, and stops its daemon on drop.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

fn agent_terminal() -> &'static str {
    env!("CARGO_BIN_EXE_agent-terminal")
}

/// Unique per call: pid + a process-wide counter (clock resolution alone is
/// too coarse on macOS, where parallel tests collided on the same name).
fn unique() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        nanos % 1_000_000
    )
}

struct Sandbox {
    root: PathBuf,
    instance: String,
}

impl Sandbox {
    fn new() -> Self {
        let root = short_tmp().join(format!("at-rt-{}", unique()));
        fs::create_dir_all(root.join("run")).unwrap();
        Self {
            root,
            instance: format!("rt-{}", unique()),
        }
    }

    fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    fn pid_file(&self) -> PathBuf {
        self.run_dir().join(format!("{}.pid", self.instance))
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(agent_terminal());
        cmd.env("AGENT_TERMINAL_SOCKET_DIR", self.run_dir())
            .env("AGENT_TERMINAL_INSTANCE", &self.instance)
            .env_remove("AGENT_TERMINAL_LOG")
            .env_remove("RUST_LOG");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("run binary")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let stdout = self.ok(args);
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON ({e}):\n{stdout}"))
    }

    fn sessions(&self) -> Vec<Value> {
        self.json(&["--json", "ls"])["data"]["sessions"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn session(&self, name: &str) -> Value {
        self.sessions()
            .into_iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("no session {name}"))
    }

    fn wait_text(&self, session: &str, text: &str) {
        self.ok(&["wait", "-s", session, "-t", "10000", text]);
    }

    fn daemon_pid(&self) -> Option<i32> {
        fs::read_to_string(self.pid_file())
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let pid = self.daemon_pid();
        let _ = self.run(&["stop"]);
        if let Some(pid) = pid {
            let start = Instant::now();
            while process_alive(pid) && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(25));
            }
            if process_alive(pid) {
                // SAFETY: killing the daemon this test started.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if std::thread::panicking() {
            // Leave a trail for CI: the daemon's own log usually explains it.
            for entry in fs::read_dir(self.root.join("run"))
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "log") {
                    let log = fs::read(&path).unwrap_or_default();
                    eprintln!(
                        "--- {} ---\n{}",
                        path.display(),
                        String::from_utf8_lossy(&log)
                    );
                }
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    f()
}

/// Daemon processes for `instance` (Linux: scans /proc cmdlines).
#[cfg(target_os = "linux")]
fn daemon_processes(instance: &str) -> Vec<i32> {
    let mut pids = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(cmdline) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = cmdline
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        if args.iter().any(|a| a == "daemon") && args.iter().any(|a| a == instance) {
            pids.push(pid);
        }
    }
    pids
}

#[test]
fn auto_start_keeps_stdout_clean() {
    let sb = Sandbox::new();
    let out = sb.run(&["--json", "ls"]);
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let value: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout must be pure JSON ({e}):\n{stdout}"));
    assert_eq!(value["data"]["sessions"], Value::Array(vec![]));
    assert!(sb.daemon_pid().is_some(), "daemon was auto-started");
}

#[test]
fn large_output_child_completes_while_nobody_polls() {
    let sb = Sandbox::new();
    let marker = sb.root.join("done");
    let script = format!(
        "yes 'some output line' | head -c 2000000; touch '{}'; sleep 30",
        marker.display()
    );
    sb.ok(&["spawn", "--name", "big", "--", "sh", "-c", &script]);
    assert!(
        wait_until(Duration::from_secs(20), || marker.exists()),
        "child stalled writing 2 MB while no client was polling"
    );
}

#[test]
fn final_screen_and_exit_status_survive_exit() {
    let sb = Sandbox::new();
    sb.ok(&[
        "spawn",
        "--name",
        "short",
        "--",
        "sh",
        "-c",
        "echo final-words-here; exit 3",
    ]);
    assert!(
        wait_until(Duration::from_secs(10), || sb.session("short")["status"]
            == "exited"),
        "session should be listed as exited"
    );
    let info = sb.session("short");
    assert_eq!(info["exit_code"], 3);

    let snap = sb.json(&["snapshot", "-s", "short", "--format", "json"]);
    let text = snap["rows"].to_string();
    assert!(text.contains("final-words-here"), "{snap}");

    let ansi = sb.ok(&["snapshot", "-s", "short", "--format", "ansi"]);
    let header = ansi.lines().next().unwrap_or_default();
    assert!(header.contains("session=short"), "{header}");
    assert!(header.contains("status=exited(3)"), "{header}");
    assert!(ansi.contains("final-words-here"), "{ansi}");

    // A wait that can no longer be satisfied fails fast with SESSION_EXITED.
    let start = Instant::now();
    let out = sb.run(&["wait", "-s", "short", "-t", "10000", "never-appears"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("SESSION_EXITED"));
    assert!(start.elapsed() < Duration::from_secs(5));

    let out = sb.run(&["type", "-s", "short", "x"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("SESSION_EXITED"));
}

#[test]
fn killed_child_is_reaped() {
    let sb = Sandbox::new();
    sb.ok(&["spawn", "--name", "sleeper", "--", "sleep", "60"]);
    let pid = sb.session("sleeper")["pid"].as_i64().expect("pid") as i32;
    assert!(process_alive(pid));
    sb.ok(&["close", "sleeper"]);
    if cfg!(target_os = "linux") {
        assert!(
            wait_until(Duration::from_secs(3), || !Path::new(&format!(
                "/proc/{pid}"
            ))
            .exists()),
            "child {pid} left behind (zombie or still running): {:?}",
            fs::read_to_string(format!("/proc/{pid}/stat"))
        );
    }
    assert!(sb.sessions().is_empty());
}

#[test]
fn spawned_env_comes_from_the_caller_not_the_daemon() {
    let sb = Sandbox::new();
    // Daemon starts with FOO=first ...
    sb.command().env("FOO", "first").arg("ls").output().unwrap();
    // ... but the spawning client has FOO=second.
    let out = sb
        .command()
        .env("FOO", "second")
        .args([
            "spawn",
            "--name",
            "envy",
            "--env",
            "BAR=given",
            "--",
            "sh",
            "-c",
            "echo \"foo=$FOO bar=$BAR inst=${AGENT_TERMINAL_INSTANCE:-none}\"; sleep 30",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    sb.wait_text("envy", "foo=second bar=given inst=none");
}

#[test]
fn relative_cwd_resolves_against_caller_cwd() {
    let sb = Sandbox::new();
    let work = sb.root.join("work");
    fs::create_dir_all(work.join("sub")).unwrap();
    let out = sb
        .command()
        .current_dir(&work)
        .args([
            "spawn",
            "--name",
            "where",
            "--size",
            "300x24",
            "--cwd",
            "sub",
            "--",
            "sh",
            "-c",
            "pwd; sleep 30",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    sb.wait_text("where", "work/sub");
}

#[test]
fn concurrent_auto_start_yields_one_daemon() {
    let sb = Sandbox::new();
    let children: Vec<_> = (0..5)
        .map(|_| {
            sb.command()
                .args(["--json", "ls"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "client failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).expect("JSON stdout");
    }
    let pid = sb.daemon_pid().expect("pid file");
    assert!(process_alive(pid));
    #[cfg(target_os = "linux")]
    {
        let instance = sb.instance.clone();
        assert!(
            wait_until(Duration::from_secs(3), || daemon_processes(&instance)
                == vec![pid]),
            "expected exactly daemon {pid}, found {:?}",
            daemon_processes(&instance)
        );
    }
}

#[test]
fn invalid_instance_name_is_an_error() {
    let sb = Sandbox::new();
    let out = sb.run(&["--instance", "../evil", "ls"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("INVALID_INPUT"));

    let out = sb
        .command()
        .env("AGENT_TERMINAL_INSTANCE", "has space")
        .arg("ls")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Invalid instance name"));
    assert!(
        fs::read_dir(sb.run_dir()).unwrap().next().is_none(),
        "no daemon files may be created for an invalid instance"
    );
}

#[test]
fn stop_without_daemon_does_not_start_one() {
    let sb = Sandbox::new();
    sb.ok(&["stop"]);
    assert!(sb.daemon_pid().is_none());
}

#[test]
fn losing_daemon_leaves_the_winners_log_alone() {
    let sb = Sandbox::new();
    sb.ok(&["ls"]); // winner running
    let log = sb.run_dir().join(format!("{}.log", sb.instance));
    let big = vec![b'x'; 2 * 1024 * 1024];
    fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &big))
        .expect("grow log");
    let before = fs::metadata(&log).unwrap().len();

    let out = sb.run(&["daemon"]);
    assert!(out.status.success(), "losing daemon exits 0");
    assert!(
        fs::metadata(&log).unwrap().len() >= before,
        "losing daemon must not truncate the winner's log"
    );
    assert!(sb.daemon_pid().is_some_and(process_alive));
}

#[test]
fn relative_socket_dir_is_resolved_against_caller_cwd() {
    let sb = Sandbox::new();
    let out = sb
        .command()
        .current_dir(&sb.root)
        .env("AGENT_TERMINAL_SOCKET_DIR", "run")
        .arg("ls")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        sb.daemon_pid().is_some(),
        "daemon found the same (absolute) dir"
    );
}

/// A short base directory: macOS `$TMPDIR` is long enough that socket paths
/// under it exceed the 104-byte `sun_path` limit.
fn short_tmp() -> PathBuf {
    let tmp = PathBuf::from("/tmp");
    if tmp.is_dir() {
        tmp
    } else {
        std::env::temp_dir()
    }
}
