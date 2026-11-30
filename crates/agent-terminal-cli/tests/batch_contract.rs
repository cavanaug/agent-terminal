//! `batch` contract: steps run in order over one daemon connection, stop at
//! the first failure (unless `--keep-going`), and report per-step results.
//! Every test runs the real binary against an isolated runtime directory and
//! a unique instance, and stops its daemon on drop.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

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
        let root = short_tmp().join(format!("at-batch-{}", unique()));
        fs::create_dir_all(root.join("run")).unwrap();
        Self {
            root,
            instance: format!("batch-{}", unique()),
        }
    }

    fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    fn log(&self) -> String {
        // Lossy: debug logs can contain raw PTY bytes that are not UTF-8.
        fs::read(self.run_dir().join(format!("{}.log", self.instance)))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-terminal"));
        cmd.env("AGENT_TERMINAL_SOCKET_DIR", self.run_dir())
            .env("AGENT_TERMINAL_INSTANCE", &self.instance)
            .env("HOME", &self.root)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env_remove("AGENT_TERMINAL_SESSION")
            .env_remove("AGENT_TERMINAL_JSON")
            .env_remove("AGENT_TERMINAL_LOG")
            .env_remove("RUST_LOG");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().expect("run binary")
    }

    fn run_stdin(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn binary");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn daemon_pid(&self) -> Option<i32> {
        fs::read_to_string(self.run_dir().join(format!("{}.pid", self.instance)))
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
            // SAFETY: signal 0 only checks for existence.
            while unsafe { libc::kill(pid, 0) } == 0 && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(25));
            }
            if unsafe { libc::kill(pid, 0) } == 0 {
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

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn describe(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    )
}

#[test]
fn steps_run_in_order_with_text_output() {
    let sb = Sandbox::new();
    let saved = sb.root.join("saved.json");
    let save = format!("snapshot --save={} --format text", saved.display());
    let out = sb.run(&[
        "-s",
        "b",
        "batch",
        "spawn --name b -- cat",
        "send 'hello<CR>' --until hello",
        "wait hello",
        "snapshot --format text --no-header --rows 0:1",
        &save,
        &format!("diff --before {0} --after {0}", saved.display()),
    ]);
    assert!(out.status.success(), "{}", describe(&out));
    let stdout = text(&out.stdout);
    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some("b"), "{stdout}");
    assert_eq!(lines.next(), Some("hello"), "{stdout}");
    assert!(
        lines.next().unwrap_or("").starts_with("# session=b"),
        "{stdout}"
    );
    assert!(saved.exists(), "snapshot --save works inside batch");
    assert!(text(&out.stderr).contains(&saved.display().to_string()));
}

#[test]
fn stops_at_the_first_failure_with_its_exit_code() {
    let sb = Sandbox::new();
    let out = sb.run(&[
        "-s",
        "b",
        "batch",
        "spawn --name b -- cat",
        "wait -t 300 never-appears",
        "snapshot --format text",
    ]);
    assert_eq!(out.status.code(), Some(4), "{}", describe(&out));
    assert_eq!(text(&out.stdout), "b\n", "snapshot must not run");
    let stderr = text(&out.stderr);
    assert!(stderr.starts_with("step 2: error[TIMEOUT]: "), "{stderr}");
}

#[test]
fn steps_starting_with_a_dash_are_steps() {
    let sb = Sandbox::new();
    let out = sb.run(&["--json", "batch", "-s nope snapshot"]);
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value["data"]["steps"][0]["error"]["code"],
        "SESSION_NOT_FOUND"
    );
}

#[test]
fn keep_going_runs_the_remaining_steps() {
    let sb = Sandbox::new();
    let out = sb.run(&[
        "-s",
        "b",
        "batch",
        "--keep-going",
        "spawn --name b -- cat",
        "wait -t 300 never-appears",
        "close no-such-session",
        "snapshot --format text",
    ]);
    // The exit code is the first failing step's (TIMEOUT), not the last's.
    assert_eq!(out.status.code(), Some(4), "{}", describe(&out));
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("b\n# session=b"), "{stdout}");
    let stderr = text(&out.stderr);
    assert!(stderr.contains("step 2: error[TIMEOUT]"), "{stderr}");
    assert!(
        stderr.contains("step 3: error[SESSION_NOT_FOUND]"),
        "{stderr}"
    );
}

#[test]
fn json_mode_prints_one_steps_envelope() {
    let sb = Sandbox::new();
    let out = sb.run(&[
        "--json",
        "-s",
        "b",
        "batch",
        "--keep-going",
        "spawn --name b -- cat",
        "wait -t 300 never-appears",
        "snapshot",
    ]);
    assert_eq!(out.status.code(), Some(4), "{}", describe(&out));
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["ok"], false);
    let steps = value["data"]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0]["ok"], true);
    assert_eq!(steps[0]["data"]["session"], "b");
    assert_eq!(steps[1]["ok"], false);
    assert_eq!(steps[1]["error"]["code"], "TIMEOUT");
    // --json is inherited: the snapshot step returns a JSON snapshot.
    assert_eq!(steps[2]["data"]["schema"], 1);
    assert_eq!(steps[2]["data"]["session"], "b");

    let ok = sb.run(&["--json", "batch", "ls"]);
    let value: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(value["ok"], true, "{}", describe(&ok));
}

#[test]
fn stdin_mode_mixes_json_and_command_lines() {
    let sb = Sandbox::new();
    let steps = "\
# a comment
[\"spawn\",\"--name\",\"b\",\"--\",\"cat\"]

  # indented comment
send -s b 'from stdin<CR>' --until 'from stdin'
[\"snapshot\",\"-s\",\"b\",\"--format\",\"text\",\"--no-header\",\"--rows\",\"0:1\"]
";
    let out = sb.run_stdin(&["batch"], steps);
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(text(&out.stdout), "b\nfrom stdin\n");

    let bad = sb.run_stdin(&["batch"], "ls\n[\"ls\",1]\nls\n");
    assert_eq!(bad.status.code(), Some(2), "{}", describe(&bad));
    assert!(text(&bad.stderr).starts_with("step 2: error[INVALID_INPUT]"));
}

#[test]
fn all_steps_share_one_connection() {
    let sb = Sandbox::new();
    let debug = |args: &[&str]| {
        sb.command()
            .env("AGENT_TERMINAL_LOG", "debug")
            .args(args)
            .output()
            .unwrap()
    };
    // Start the daemon (with debug logging) first.
    assert!(debug(&["ls"]).status.success());
    let accepted = || sb.log().matches("Accepted new connection").count();
    let before = accepted();
    assert!(before >= 1, "daemon log:\n{}", sb.log());

    let out = debug(&[
        "-s",
        "b",
        "batch",
        "spawn --name b -- cat",
        "send 'x<CR>' --until x",
        "wait x",
        "snapshot --format text",
        "ls",
        "close b",
    ]);
    assert!(out.status.success(), "{}", describe(&out));
    let after = accepted();
    assert_eq!(after, before + 1, "daemon log:\n{}", sb.log());
}

#[test]
fn forbidden_steps_fail_without_a_daemon() {
    let sb = Sandbox::new();
    for step in ["skill", "batch ls", "completions bash", "daemon"] {
        let out = sb.run(&["batch", step]);
        assert_eq!(out.status.code(), Some(2), "{step}: {}", describe(&out));
        let stderr = text(&out.stderr);
        assert!(
            stderr.starts_with("step 1: error[INVALID_INPUT]"),
            "{step}: {stderr}"
        );
    }
    let out = sb.run(&["batch", "spawn bash"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("spawn -- bash"));
    assert!(sb.daemon_pid().is_none(), "no daemon was started");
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
