//! CLI contract: global flags, output envelope, exit codes, spawn/ls/close,
//! snapshot formats and diff. Every test runs the real binary against an
//! isolated runtime directory and a unique instance, and stops its daemon on
//! drop.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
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
        let root = short_tmp().join(format!("at-cli-{}", unique()));
        fs::create_dir_all(root.join("run")).unwrap();
        fs::create_dir_all(root.join("state")).unwrap();
        Self {
            root,
            instance: format!("cli-{}", unique()),
        }
    }

    fn pid_file(&self) -> PathBuf {
        self.root.join("run").join(format!("{}.pid", self.instance))
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(agent_terminal());
        cmd.env("AGENT_TERMINAL_SOCKET_DIR", self.root.join("run"))
            .env("AGENT_TERMINAL_INSTANCE", &self.instance)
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

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed ({:?})\nstdout:\n{}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// `--json` run; returns the parsed envelope and the exit code.
    fn envelope(&self, args: &[&str]) -> (Value, i32) {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let out = self.run(&argv);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.lines().count(),
            1,
            "exactly one line expected:\n{stdout}"
        );
        let value =
            serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}"));
        (value, out.status.code().unwrap_or(-1))
    }

    fn data(&self, args: &[&str]) -> Value {
        let (value, code) = self.envelope(args);
        assert_eq!(value["ok"], true, "{args:?}: {value}");
        assert_eq!(code, 0);
        value["data"].clone()
    }

    fn snapshot_json(&self, session: &str) -> Value {
        serde_json::from_str(&self.ok(&["snapshot", "-s", session, "--format", "json"])).unwrap()
    }

    fn spawn(&self, name: &str, script: &str) {
        self.ok(&["spawn", "--name", name, "--", "sh", "-c", script]);
    }

    fn wait_text(&self, session: &str, text: &str) {
        self.ok(&["wait", "-s", session, "-t", "10000", text]);
    }

    fn wait_exited(&self, session: &str) {
        let exited = wait_until(Duration::from_secs(10), || {
            self.data(&["ls"])["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == session && s["status"] == "exited")
        });
        assert!(exited, "{session} did not exit");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let pid: Option<i32> = fs::read_to_string(self.pid_file())
            .ok()
            .and_then(|p| p.trim().parse().ok());
        let _ = self.run(&["stop"]);
        if let Some(pid) = pid {
            let start = Instant::now();
            // SAFETY: signal 0 only checks for existence.
            while unsafe { libc::kill(pid, 0) } == 0 && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(25));
            }
            // SAFETY: killing the daemon this test started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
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

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn completions_script_is_under_data_script_with_json() {
    let sb = Sandbox::new();
    let text = sb.ok(&["completions", "bash"]);
    assert!(text.contains("agent-terminal"), "{text}");
    assert_eq!(sb.data(&["completions", "bash"])["script"], text.as_str());
}

#[test]
fn spawn_without_double_dash_errors_with_the_corrected_command() {
    let sb = Sandbox::new();
    let out = sb.run(&["spawn", "--name", "x", "bash", "-c", "echo hi"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        stderr(&out),
        "error[INVALID_INPUT]: spawn needs '--' before the command\n\
         hint: agent-terminal spawn --name x -- bash -c 'echo hi'\n"
    );

    // A mistyped option gets clap's error, not the `--` hint.
    let out = sb.run(&["spawn", "--nmae", "x", "bash"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(!stderr(&out).contains("needs '--'"), "{}", stderr(&out));
    assert!(stderr(&out).contains("--nmae"), "{}", stderr(&out));

    let (env, code) = sb.envelope(&["spawn", "vim"]);
    assert_eq!(code, 2);
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "INVALID_INPUT");
    assert_eq!(env["error"]["hint"], "agent-terminal --json spawn -- vim");
    assert!(!sb.pid_file().exists(), "usage errors never start a daemon");
}

#[test]
fn json_envelopes_for_spawn_ls_snapshot_and_errors() {
    let sb = Sandbox::new();
    let data = sb.data(&["spawn", "--name", "app", "--", "cat"]);
    assert_eq!(data["session"], "app");
    assert!(data["id"].as_str().is_some());

    let sessions = sb.data(&["ls"])["sessions"].clone();
    assert_eq!(sessions[0]["name"], "app");
    assert_eq!(sessions[0]["status"], "running");

    // --json defaults snapshot to the JSON format, nested under data.
    let snap = sb.data(&["snapshot", "-s", "app"]);
    assert_eq!(snap["schema"], 1);
    assert_eq!(snap["session"], "app");
    let text = sb.data(&["snapshot", "--format", "text"]);
    assert!(text["content"]
        .as_str()
        .unwrap()
        .starts_with("# session=app"));

    let (err, code) = sb.envelope(&["snapshot", "-s", "nope"]);
    assert_eq!(code, 3);
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "SESSION_NOT_FOUND");
    assert!(err["error"]["message"].as_str().unwrap().contains("nope"));
    assert!(err["error"]["hint"].as_str().unwrap().contains("ls"));

    // AGENT_TERMINAL_JSON=1 and AGENT_TERMINAL_SESSION work like the flags.
    let out = sb
        .command()
        .env("AGENT_TERMINAL_JSON", "1")
        .env("AGENT_TERMINAL_SESSION", "app")
        .args(["snapshot", "--pretty"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let pretty = String::from_utf8(out.stdout).unwrap();
    assert!(pretty.lines().count() > 3, "--pretty: {pretty}");
    let value: Value = serde_json::from_str(&pretty).unwrap();
    assert_eq!(value["data"]["session"], "app");
}

#[test]
fn session_resolution_and_naming_exit_codes() {
    let sb = Sandbox::new();
    let out = sb.run(&["snapshot"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        stderr(&out).starts_with("error[NO_SESSION]: "),
        "{}",
        stderr(&out)
    );

    sb.spawn("a", "sleep 60");
    sb.spawn("b", "sleep 60");
    let out = sb.run(&["snapshot"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        stderr(&out).contains("AMBIGUOUS_SESSION"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("a, b"), "{}", stderr(&out));

    let out = sb.run(&["spawn", "--name", "a", "--", "true"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stderr(&out).contains("DUPLICATE_SESSION"));

    let out = sb.run(&["spawn", "--name", "-bad", "--", "true"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));

    // Default names: `default`, then s1, s2, …; `default` is the implicit target.
    assert_eq!(sb.ok(&["spawn", "--", "sleep", "60"]), "default\n");
    assert_eq!(sb.ok(&["spawn", "--", "sleep", "60"]), "s1\n");
    assert!(sb.ok(&["snapshot"]).starts_with("# session=default "));

    // close by positional name and by -s.
    sb.ok(&["close", "s1"]);
    sb.ok(&["-s", "b", "close"]);
    sb.ok(&["-s", "a", "close"]);
    let names: Vec<Value> = sb.data(&["ls"])["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].clone())
        .collect();
    assert_eq!(names, vec![Value::from("default")]);
    assert_eq!(
        sb.ok(&["spawn", "--", "sleep", "60"]),
        "s1\n",
        "s1 is free again"
    );
}

/// Slow (~32 s): a wait longer than the default 30 s is the daemon's own
/// TIMEOUT, not the client giving up first.
#[test]
#[ignore]
fn wait_honours_timeout_beyond_30s() {
    let sb = Sandbox::new();
    sb.spawn("live", "sleep 120");
    let start = Instant::now();
    let out = sb.run(&["wait", "-s", "live", "-t", "32000", "never-appears"]);
    let elapsed = start.elapsed();
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(
        stderr(&out).starts_with("error[TIMEOUT]: "),
        "{}",
        stderr(&out)
    );
    assert!(
        !stderr(&out).contains("No response from daemon"),
        "client-side timeout: {}",
        stderr(&out)
    );
    assert!(elapsed >= Duration::from_secs(32), "{elapsed:?}");
}

#[test]
fn timeout_and_session_exited_exit_codes() {
    let sb = Sandbox::new();
    sb.spawn("live", "sleep 60");
    let out = sb.run(&["wait", "-t", "300", "nope"]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(stderr(&out).starts_with("error[TIMEOUT]: "));

    sb.spawn("done", "echo bye; exit 0");
    sb.wait_exited("done");
    let out = sb.run(&["type", "-s", "done", "x"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("SESSION_EXITED"));

    // Exited sessions still hold their name until closed.
    let out = sb.run(&["spawn", "--name", "done", "--", "true"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stderr(&out).contains("agent-terminal close done"));
}

#[test]
fn unusable_runtime_dir_is_daemon_unavailable() {
    let sb = Sandbox::new();
    let file = sb.root.join("not-a-dir");
    fs::write(&file, "").unwrap();
    let out = sb
        .command()
        .env("AGENT_TERMINAL_SOCKET_DIR", &file)
        .arg("ls")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(6), "{}", stderr(&out));
    assert!(stderr(&out).starts_with("error[DAEMON_UNAVAILABLE]: "));
}

#[test]
fn exited_session_final_screen_and_ls() {
    let sb = Sandbox::new();
    sb.spawn("short", "echo final-words; exit 0");
    sb.wait_exited("short");
    let text = sb.ok(&["snapshot", "-s", "short"]);
    let mut lines = text.lines();
    let header = lines.next().unwrap();
    assert!(
        header.starts_with("# session=short size=80x24 "),
        "{header}"
    );
    assert!(header.ends_with(" status=exited(0)"), "{header}");
    assert_eq!(lines.next(), Some("final-words"));

    let json = sb.snapshot_json("short");
    assert_eq!(json["status"], "exited");
    assert_eq!(json["exit_code"], 0);

    let ls = sb.ok(&["ls"]);
    let mut rows = ls.lines();
    let head: Vec<&str> = rows.next().unwrap().split_whitespace().collect();
    assert_eq!(head, ["NAME", "STATUS", "PID", "SIZE", "AGE", "COMMAND"]);
    let row: Vec<&str> = rows.next().unwrap().split_whitespace().collect();
    assert_eq!(&row[..2], ["short", "exited(0)"]);
    assert_eq!(row[3], "80x24");
}

#[test]
fn dec_line_drawing_is_shown_as_box_characters() {
    let sb = Sandbox::new();
    sb.spawn(
        "box",
        "printf '\\033(0lqk\\nx x\\nmqj\\033(B done\\n'; sleep 60",
    );
    sb.wait_text("box", "done");
    let text = sb.ok(&["snapshot", "-s", "box", "--no-header", "--rows", "0:3"]);
    assert_eq!(text, "┌─┐\n│ │\n└─┘ done\n");
}

#[test]
fn snapshot_text_is_clean_and_filters_rows() {
    let sb = Sandbox::new();
    sb.ok(&[
        "spawn",
        "--name",
        "t",
        "--size",
        "40x8",
        "--",
        "sh",
        "-c",
        "printf '\\033[31mred\\033[0m\\n\\n\\033[1mbold\\033[0m   \\nlast\\n'; sleep 60",
    ]);
    sb.wait_text("t", "last");

    let text = sb.ok(&["snapshot", "-s", "t"]);
    assert!(!text.contains('\x1b'), "piped default is text: {text:?}");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("# session=t size=40x8 cursor=4,0 visible hash="));
    assert_eq!(&lines[1..], ["red", "", "bold", "last"]);

    assert_eq!(
        sb.ok(&["snapshot", "-s", "t", "--rows", "2:4", "--no-header", "-n"]),
        " 2│bold\n 3│last\n"
    );
    assert_eq!(
        sb.ok(&["snapshot", "-s", "t", "--rows", "-5:-4", "--no-header"]),
        "last\n"
    );

    let ansi = sb.ok(&["snapshot", "-s", "t", "--format", "ansi", "--no-header"]);
    assert!(ansi.starts_with("\x1b[31mred\x1b[0m\n"), "{ansi:?}");
    let plain = sb.ok(&[
        "snapshot",
        "-s",
        "t",
        "--format",
        "ansi",
        "--render",
        "text",
        "--no-header",
    ]);
    assert!(!plain.contains('\x1b'));

    let json = sb.snapshot_json("t");
    let rows = json["rows"].as_array().unwrap();
    let rs: Vec<u64> = rows.iter().map(|r| r["r"].as_u64().unwrap()).collect();
    assert_eq!(rs, [0, 2, 3], "blank rows omitted");
    assert_eq!(json["size"]["rows"], 8);
    let hash = json["hash"].as_str().unwrap();
    assert_eq!(hash.len(), 16);
    assert!(hash
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert!(json.get("elements").is_none());
    assert!(json.get("exit_code").is_none());
    assert_eq!(rows[0]["spans"][0]["s"]["fg"], 1);

    let text_only: Value = serde_json::from_str(&sb.ok(&[
        "snapshot", "-s", "t", "--format", "json", "--render", "text", "--rows", "0:1",
    ]))
    .unwrap();
    assert_eq!(text_only["rows"], serde_json::json!([{"r": 0, "t": "red"}]));
}

#[test]
fn snapshot_elements_are_listed_with_refs() {
    let sb = Sandbox::new();
    sb.spawn("ui", "printf '  [OK]  [Cancel]\\n'; sleep 60");
    sb.wait_text("ui", "Cancel");
    let json: Value =
        serde_json::from_str(&sb.ok(&["snapshot", "-s", "ui", "--format", "json", "--elements"]))
            .unwrap();
    let elements = json["elements"].as_array().unwrap();
    assert_eq!(elements[0]["ref"], "e1");
    assert_eq!(elements[1]["text"], "[Cancel]");

    let text = sb.ok(&["snapshot", "-s", "ui", "--elements", "--no-header"]);
    assert!(text.contains("# @e2 button 0,8 w=8 \"[Cancel]\""), "{text}");
}

#[test]
fn style_only_change_changes_the_hash() {
    let sb = Sandbox::new();
    sb.spawn(
        "s",
        "stty -echo; printf 'word'; read x; printf '\\r\\033[1mword\\033[0m'; sleep 60",
    );
    sb.wait_text("s", "word");
    let before = sb.snapshot_json("s");
    sb.ok(&["press", "-s", "s", "Enter"]);
    let mut after = before.clone();
    assert!(wait_until(Duration::from_secs(10), || {
        after = sb.snapshot_json("s");
        after["rows"][0]["spans"].is_array()
    }));
    assert_eq!(before["rows"][0]["t"], after["rows"][0]["t"]);
    assert_eq!(before["cursor"], after["cursor"]);
    assert_ne!(before["hash"], after["hash"]);

    let diff = sb.data(&["diff", "-s", "s"]);
    assert_eq!(
        diff["changed"], false,
        "nothing changed since the last snapshot"
    );
}

#[test]
fn snapshot_save_writes_private_files() {
    let sb = Sandbox::new();
    sb.spawn("keep", "echo saved-text; sleep 60");
    sb.wait_text("keep", "saved-text");

    let out = sb.run(&["snapshot", "-s", "keep", "--save"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let path = PathBuf::from(stderr(&out).trim());
    assert!(
        path.starts_with(sb.root.join("state/agent-terminal/snapshots/keep")),
        "{path:?}"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["schema"], 1);
    assert!(saved["rows"].to_string().contains("saved-text"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("saved-text"));

    let target = sb.root.join("explicit.json");
    let data = sb.data(&[
        "snapshot",
        "-s",
        "keep",
        "--rows",
        "5:6",
        &format!("--save={}", target.display()),
    ]);
    assert_eq!(data["saved"], target.display().to_string());
    assert_eq!(data["rows"], serde_json::json!([]), "--rows filters output");
    let saved: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert!(
        saved["rows"].to_string().contains("saved-text"),
        "saved file is the full screen"
    );
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn diff_live_against_and_offline() {
    let sb = Sandbox::new();
    sb.spawn("d", "cat");

    // First diff: no baseline yet.
    assert_eq!(
        sb.ok(&["diff", "-s", "d"]),
        "# no previous snapshot; baseline recorded\n"
    );
    let first = sb.data(&["diff", "-s", "d"]);
    assert_eq!(first["changed"], false);
    assert_eq!(first["baseline"], "last");

    let before_file = sb.root.join("before.json");
    sb.ok(&[
        "snapshot",
        "-s",
        "d",
        &format!("--save={}", before_file.display()),
    ]);

    sb.ok(&["type", "-s", "d", "hello"]);
    sb.ok(&["press", "-s", "d", "Enter"]);
    // Rows are matched untrimmed: allow the padding before the newline.
    sb.ok(&["wait", "-s", "d", "-t", "10000", "-r", r"hello *\nhello"]);
    let live = sb.ok(&["diff", "-s", "d"]);
    assert!(live.starts_with("@@ -0,"), "{live}");
    assert!(live.contains("\n+hello\n"), "{live}");
    assert!(live.contains("# cursor 0,0 -> 2,0"), "{live}");
    assert_eq!(sb.ok(&["diff", "-s", "d"]), "", "unchanged since last");

    let json: Value = serde_json::from_str(&sb.ok(&[
        "diff",
        "-s",
        "d",
        "--against",
        before_file.to_str().unwrap(),
        "--format",
        "json",
    ]))
    .unwrap();
    assert_eq!(json["changed"], true);
    assert_eq!(json["baseline"], before_file.display().to_string());
    let lines = json["hunks"][0]["lines"].as_array().unwrap();
    assert!(lines
        .iter()
        .any(|l| l["op"] == "+" && l["t"] == "hello" && l["r"] == 0));

    // --against left the live baseline alone: still nothing new since last.
    assert_eq!(sb.ok(&["type", "-s", "d", "x"]), "");
    sb.ok(&["wait", "-s", "d", "-t", "10000", "-r", r"hello *\nx"]);
    let live = sb.ok(&["diff", "-s", "d"]);
    assert!(live.contains("\n+x\n"), "{live}");
    assert!(
        !live.contains("+hello"),
        "baseline was not the --against file: {live}"
    );

    let after_file = sb.root.join("after.json");
    sb.ok(&[
        "snapshot",
        "-s",
        "d",
        &format!("--save={}", after_file.display()),
    ]);

    // Offline: no daemon needed.
    let offline = Sandbox::new();
    let out = offline.ok(&[
        "diff",
        "--before",
        before_file.to_str().unwrap(),
        "--after",
        after_file.to_str().unwrap(),
    ]);
    assert!(out.contains("+hello"), "{out}");
    assert!(
        !offline.pid_file().exists(),
        "offline diff started a daemon"
    );

    let out = offline.run(&[
        "diff",
        "--before",
        "/definitely/missing.json",
        "--after",
        after_file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stderr(&out).contains("NOT_FOUND"));
}

#[test]
fn resize_accepts_both_forms_and_validates() {
    let sb = Sandbox::new();
    sb.spawn("r", "sleep 60");
    sb.ok(&["resize", "-s", "r", "100x30"]);
    assert!(sb
        .ok(&["snapshot", "-s", "r"])
        .starts_with("# session=r size=100x30 "));
    sb.ok(&["resize", "-s", "r", "90", "20"]);
    assert!(sb
        .ok(&["snapshot", "-s", "r"])
        .starts_with("# session=r size=90x20 "));
    let out = sb.run(&["resize", "-s", "r", "501x10"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("INVALID_INPUT"));
}

#[test]
fn cjk_rows_render_without_inserted_spaces() {
    let sb = Sandbox::new();
    sb.spawn("cjk", "printf '你好世界 ok\\n'; sleep 60");
    sb.wait_text("cjk", "ok");
    let text = sb.ok(&["snapshot", "-s", "cjk", "--no-header"]);
    assert_eq!(text, "你好世界 ok\n");
    let json = sb.snapshot_json("cjk");
    assert_eq!(json["rows"][0]["t"], "你好世界 ok");
}

#[test]
fn removed_commands_and_flags_are_rejected() {
    let sb = Sandbox::new();
    for args in [
        vec!["examples"],
        vec!["list-sessions"],
        vec!["kill"],
        vec!["key", "Enter"],
        vec!["wait-for", "x"],
        vec!["snapshot", "--await-change", "1"],
        vec!["snapshot", "--settle", "100"],
        vec!["spawn", "--workspace", "/tmp", "--", "true"],
        vec!["spawn", "--geometry", "80x24", "--", "true"],
        vec!["spawn", "--xterm", "basic", "--", "true"],
    ] {
        let out = sb.run(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
    assert!(!sb.pid_file().exists());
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
