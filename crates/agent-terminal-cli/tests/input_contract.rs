//! Input contract: send / type / press / click / scroll, the observe flags and
//! `wait`. Every test runs the real binary against an isolated runtime
//! directory and a unique instance, and stops its daemon on drop.
//!
//! Byte-level checks spawn `stty raw -echo; cat -t`, which shows exactly
//! what the program received (`^[` = ESC, `^M` = CR, `^I` = Tab).

use std::fs;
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

/// Raw byte logger: prints READY, then echoes received bytes via `cat -t`.
const RAW_LOGGER: &str = "stty raw -echo; printf 'READY\\r\\n'; exec cat -t";

struct Sandbox {
    root: PathBuf,
    instance: String,
}

impl Sandbox {
    fn new() -> Self {
        let root = short_tmp().join(format!("at-input-{}", unique()));
        fs::create_dir_all(root.join("run")).unwrap();
        Self {
            root,
            instance: format!("in-{}", unique()),
        }
    }

    fn pid_file(&self) -> PathBuf {
        self.root.join("run").join(format!("{}.pid", self.instance))
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(agent_terminal())
            .env("AGENT_TERMINAL_SOCKET_DIR", self.root.join("run"))
            .env("AGENT_TERMINAL_INSTANCE", &self.instance)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env_remove("AGENT_TERMINAL_SESSION")
            .env_remove("AGENT_TERMINAL_JSON")
            .env_remove("AGENT_TERMINAL_LOG")
            .env_remove("RUST_LOG")
            .args(args)
            .output()
            .expect("run binary")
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

    /// Run and expect exit `code`; returns stderr.
    fn fails(&self, code: i32, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "errors print nothing on stdout");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// `--json` run: (envelope, exit code).
    fn envelope(&self, args: &[&str]) -> (Value, i32) {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let out = self.run(&argv);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "one line expected:\n{stdout}");
        let value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
        (value, out.status.code().unwrap_or(-1))
    }

    fn data(&self, args: &[&str]) -> Value {
        let (value, code) = self.envelope(args);
        assert_eq!(
            (value["ok"].clone(), code),
            (Value::Bool(true), 0),
            "{args:?}: {value}"
        );
        value["data"].clone()
    }

    fn spawn(&self, name: &str, script: &str) {
        self.ok(&["spawn", "--name", name, "--", "bash", "-c", script]);
    }

    fn spawn_logger(&self, name: &str, setup: &str) {
        self.spawn(name, &format!("{setup}{RAW_LOGGER}"));
        self.wait_text(name, "READY");
    }

    fn wait_text(&self, session: &str, text: &str) {
        self.ok(&["wait", "-s", session, "-t", "10000", text]);
    }

    /// Screen rows (text format, no header).
    fn screen(&self, session: &str) -> String {
        self.ok(&["snapshot", "-s", session, "--format", "text", "--no-header"])
    }

    /// Send a marker and wait for it, so everything sent before has arrived.
    fn sync(&self, session: &str) {
        self.ok(&["type", "-s", session, "@@", "--until", "@@", "-t", "10000"]);
    }

    /// What the raw logger printed after READY, without the sync marker.
    fn received(&self, session: &str) -> String {
        self.sync(session);
        let screen = self.screen(session);
        let after = screen.split_once("READY").map(|(_, r)| r).unwrap_or("");
        after
            .replace('\n', "")
            .trim()
            .trim_end_matches("@@")
            .to_string()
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

#[test]
fn send_runs_a_command_and_waits_for_its_output() {
    let sb = Sandbox::new();
    sb.ok(&[
        "spawn", "--name", "sh", "--env", "PS1=$ ", "--", "bash", "--norc", "-i",
    ]);
    sb.wait_text("sh", "$ ");
    let data = sb.data(&[
        "send",
        "-s",
        "sh",
        "echo $((40+2))",
        "<CR>",
        "--until",
        "42",
        "-t",
        "10000",
    ]);
    assert_eq!(data["matched"], "42");
    assert_eq!(data["hash"].as_str().unwrap().len(), 16);
    assert!(sb.screen("sh").lines().any(|l| l == "42"));
}

#[test]
fn unknown_and_unsupported_keys_are_rejected_and_nothing_is_written() {
    let sb = Sandbox::new();
    sb.spawn_logger("log", "");
    let err = sb.fails(2, &["send", "-s", "log", "a<Foo>"]);
    assert!(err.starts_with("error[UNKNOWN_KEY]"), "{err}");
    assert!(err.contains("<lt>"), "{err}");
    let (env, code) = sb.envelope(&["send", "-s", "log", "<C-Foo>"]);
    assert_eq!(
        (env["error"]["code"].as_str(), code),
        (Some("UNKNOWN_KEY"), 2)
    );

    let err = sb.fails(2, &["press", "-s", "log", "C-S-c"]);
    assert!(err.starts_with("error[UNSUPPORTED_KEY]"), "{err}");
    assert!(err.contains("kitty"), "{err}");
    let err = sb.fails(2, &["press", "-s", "log", "Ctrl+x"]);
    assert!(err.starts_with("error[INVALID_INPUT]"), "{err}");
    assert!(err.contains("C-x"), "{err}");
    sb.fails(2, &["press", "-s", "log", "Tab Tab"]);
    sb.fails(2, &["press", "-s", "log", ":wq"]);
    assert_eq!(sb.received("log"), "", "nothing was written");
}

#[test]
fn press_delivers_exact_bytes() {
    let sb = Sandbox::new();
    sb.spawn_logger("log", "");
    sb.ok(&["press", "-s", "log", "S-Tab"]);
    assert_eq!(sb.received("log"), "^[[Z");

    sb.spawn_logger("a", "");
    sb.ok(&["press", "-s", "a", "Tab", "Tab", "Enter"]);
    sb.spawn_logger("b", "");
    sb.ok(&["press", "-s", "b", "<Tab>", "Tab", "CR"]);
    assert_eq!(sb.received("a"), "^I^I^M");
    assert_eq!(sb.received("b"), "^I^I^M");

    sb.spawn_logger("rep", "");
    sb.ok(&["press", "-s", "rep", "--repeat", "3", "Down"]);
    assert_eq!(sb.received("rep"), "^[[B^[[B^[[B");

    // Application cursor mode switches arrows to SS3.
    sb.spawn_logger("app", "printf '\\033[?1h'; ");
    sb.ok(&["press", "-s", "app", "Up", "C-a"]);
    assert_eq!(sb.received("app"), "^[OA^A");
}

#[test]
fn type_is_literal_and_bracketed_when_the_program_asks() {
    let sb = Sandbox::new();
    sb.spawn_logger("lit", "");
    sb.ok(&["type", "-s", "lit", r"C:\new\x41", "<CR>"]);
    assert_eq!(sb.received("lit"), r"C:\new\x41 <CR>");

    sb.spawn_logger("paste", "printf '\\033[?2004h'; ");
    sb.ok(&["type", "-s", "paste", "one\ntwo"]);
    assert_eq!(sb.received("paste"), "^[[200~one^Mtwo^[[201~");

    sb.spawn_logger("never", "printf '\\033[?2004h'; ");
    sb.ok(&["type", "-s", "never", "--paste", "never", "one\ntwo"]);
    assert_eq!(sb.received("never"), "one^Mtwo");
}

/// A menu whose selection moves by style only: the text never changes.
const STYLE_MENU: &str = "stty -echo -icanon min 1; \
     printf '\\033[7mItem A\\033[0m\\nItem B'; head -c1 >/dev/null; \
     printf '\\033[HItem A\\n\\033[7mItem B\\033[0m'; sleep 30";

#[test]
fn style_only_change_is_detected() {
    let sb = Sandbox::new();
    sb.spawn("m1", STYLE_MENU);
    sb.wait_text("m1", "Item B");
    let before = sb.screen("m1");
    sb.ok(&["press", "-s", "m1", "j", "--until-change", "-t", "10000"]);
    assert_eq!(sb.screen("m1"), before, "only the style changed");

    sb.spawn("m2", STYLE_MENU);
    sb.wait_text("m2", "Item B");
    sb.ok(&["press", "-s", "m2", "j"]);
    // Baseline: the hash just before the last input.
    sb.ok(&["wait", "-s", "m2", "--change", "-t", "10000"]);
}

#[test]
fn wait_change_with_an_explicit_hash() {
    let sb = Sandbox::new();
    sb.spawn("c", "cat");
    let hash = sb.data(&["wait", "-s", "c", "--stable", "50"])["hash"]
        .as_str()
        .unwrap()
        .to_string();
    sb.fails(4, &["wait", "-s", "c", "--change", &hash, "-t", "200"]);
    sb.ok(&["type", "-s", "c", "x"]);
    sb.ok(&["wait", "-s", "c", "--change", &hash, "-t", "10000"]);
    sb.fails(2, &["wait", "-s", "c", "--change", "nothex"]);
}

#[test]
fn settle_returns_after_a_quiet_period() {
    let sb = Sandbox::new();
    sb.spawn("c", "cat");
    let data = sb.data(&["type", "-s", "c", "abc", "--settle", "300", "-t", "10000"]);
    let elapsed = data["elapsed_ms"].as_u64().unwrap();
    assert!((300..5000).contains(&elapsed), "{elapsed}");
}

#[test]
fn wait_gone_stable_and_trailing_space() {
    let sb = Sandbox::new();
    // Each keypress advances one stage: prompt → Loading → Done.
    sb.spawn(
        "g",
        "stty -echo -icanon min 1; printf 'P> '; head -c1 >/dev/null; \
         printf '\\rLoading'; head -c1 >/dev/null; \
         printf '\\033[2J\\033[HDone'; sleep 30",
    );
    // Untrimmed screen text: the trailing space of the prompt matches.
    sb.ok(&["wait", "-s", "g", "P> ", "-t", "10000"]);
    sb.ok(&["press", "-s", "g", "x", "--until", "Loading", "-t", "10000"]);
    sb.fails(4, &["wait", "-s", "g", "--gone", "Loading", "-t", "300"]);
    sb.ok(&["press", "-s", "g", "x"]);
    sb.ok(&["wait", "-s", "g", "--gone", "Loading", "-t", "10000"]);
    assert!(sb.screen("g").contains("Done"));
    sb.ok(&[
        "wait", "-s", "g", "-r", "D.ne", "--stable", "100", "-t", "10000",
    ]);

    sb.spawn("clock", "while :; do date +%s%N; sleep 0.05; done");
    let err = sb.fails(
        4,
        &["wait", "-s", "clock", "--stable", "1000", "-t", "1500"],
    );
    assert!(err.starts_with("error[TIMEOUT]"), "{err}");
    assert!(err.contains("stable"), "{err}");
}

#[test]
fn wait_condition_validation() {
    let sb = Sandbox::new();
    for args in [
        &["wait"][..],
        &["wait", "x", "--exit"],
        &["wait", "x", "-r", "y"],
        &["wait", "--gone"],
    ] {
        let err = sb.fails(2, args);
        assert!(err.starts_with("error[INVALID_INPUT]"), "{args:?}: {err}");
    }
    assert!(!sb.pid_file().exists(), "validation needs no daemon");
}

#[test]
fn exited_sessions() {
    let sb = Sandbox::new();
    sb.spawn("ex", "sleep 0.3; echo bye; exit 3");
    let data = sb.data(&["wait", "-s", "ex", "--exit", "-t", "10000"]);
    assert_eq!(data["exit_code"], 3);
    // Already exited: returns at once.
    let data = sb.data(&["wait", "-s", "ex", "--exit"]);
    assert_eq!(data["exit_code"], 3);
    sb.ok(&["wait", "-s", "ex", "bye"]);
    let start = Instant::now();
    let err = sb.fails(5, &["wait", "-s", "ex", "-t", "10000", "never"]);
    assert!(err.starts_with("error[SESSION_EXITED]"), "{err}");
    assert!(start.elapsed() < Duration::from_secs(5));
    sb.fails(5, &["type", "-s", "ex", "x"]);
    sb.fails(5, &["press", "-s", "ex", "Enter"]);
}

#[test]
fn timeout_says_the_input_was_sent() {
    let sb = Sandbox::new();
    sb.spawn("c", "cat");
    let err = sb.fails(
        4,
        &["type", "-s", "c", "abc", "--until", "NEVER", "-t", "300"],
    );
    assert!(err.contains("Input was sent"), "{err}");
    assert!(sb.screen("c").contains("abc"));
}

#[test]
fn click_requires_mouse_reporting() {
    let sb = Sandbox::new();
    sb.spawn_logger("log", "");
    let err = sb.fails(7, &["click", "-s", "log", "1", "1"]);
    assert!(err.starts_with("error[MOUSE_NOT_ENABLED]"), "{err}");
    assert!(err.contains("hint:"), "{err}");
    assert_eq!(sb.received("log"), "", "nothing was written");
}

#[test]
fn click_targets_cells_refs_and_text() {
    let sb = Sandbox::new();
    let mouse = "printf '\\033[?1000h\\033[?1006h'; ";
    sb.spawn(
        "m",
        &format!("{mouse}stty raw -echo; printf 'READY\\r\\n  [OK]\\r\\n'; exec cat -t"),
    );
    sb.wait_text("m", "[OK]");

    let snap: Value =
        serde_json::from_str(&sb.ok(&["snapshot", "-s", "m", "--format", "json", "--elements"]))
            .unwrap();
    let ok = snap["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == "[OK]")
        .unwrap_or_else(|| panic!("no [OK] element: {snap}"));
    assert_eq!((ok["row"].as_u64(), ok["col"].as_u64()), (Some(1), Some(2)));
    let reference = format!("@{}", ok["ref"].as_str().unwrap());
    // [OK] at row 1, cols 2..6: centre col 4 → SGR x=5, y=2.
    sb.ok(&["click", "-s", "m", &reference]);
    assert!(sb.received("m").ends_with("^[[<0;5;2M^[[<0;5;2m"));

    sb.spawn(
        "t",
        &format!("{mouse}stty raw -echo; printf 'READY\\r\\n  [OK] [OK]\\r\\n'; exec cat -t"),
    );
    sb.wait_text("t", "[OK]");
    sb.ok(&[
        "click", "-s", "t", "--text", "[OK]", "--nth", "2", "--button", "right",
    ]);
    assert!(sb.received("t").ends_with("^[[<2;10;2M^[[<2;10;2m"));

    sb.ok(&["click", "-s", "t", "0", "0", "--double"]);
    assert!(sb
        .received("t")
        .ends_with("^[[<0;1;1M^[[<0;1;1m^[[<0;1;1M^[[<0;1;1m"));

    let err = sb.fails(2, &["click", "-s", "t", "24", "0"]);
    assert!(err.starts_with("error[INVALID_INPUT]"), "{err}");
    let err = sb.fails(3, &["click", "-s", "t", "--text", "missing"]);
    assert!(err.starts_with("error[NOT_FOUND]"), "{err}");
    let err = sb.fails(3, &["click", "-s", "t", "@e99"]);
    assert!(err.starts_with("error[STALE_REF]"), "{err}");
    sb.fails(2, &["click", "-s", "t", "5"]);
}

#[test]
fn scroll_uses_the_wheel_arrows_or_refuses() {
    let sb = Sandbox::new();
    sb.spawn_logger("alt", "printf '\\033[?1049h'; ");
    sb.ok(&["scroll", "-s", "alt", "down", "2"]);
    assert_eq!(sb.received("alt"), "^[[B^[[B");

    sb.spawn_logger("wheel", "printf '\\033[?1000h\\033[?1006h'; ");
    sb.ok(&["scroll", "-s", "wheel", "up"]);
    // Default 80x24: centre row 12, col 40 → x=41, y=13.
    assert_eq!(sb.received("wheel"), "^[[<64;41;13M");

    sb.spawn_logger("plain", "");
    let err = sb.fails(7, &["scroll", "-s", "plain", "up"]);
    assert!(err.starts_with("error[NOT_SUPPORTED]"), "{err}");
}

#[test]
fn snapshot_flag_prints_text_or_nests_json() {
    let sb = Sandbox::new();
    sb.spawn("c", "cat");
    let out = sb.ok(&["type", "-s", "c", "hello", "--until", "hello", "--snapshot"]);
    let mut lines = out.lines();
    assert!(lines.next().unwrap().starts_with("# session=c "), "{out}");
    assert_eq!(lines.next(), Some("hello"));

    let data = sb.data(&["send", "-s", "c", "!", "--until", "hello!", "--snapshot"]);
    assert_eq!(data["snapshot"]["schema"], 1);
    assert_eq!(data["snapshot"]["rows"][0]["t"], "hello!");

    let data = sb.data(&["wait", "-s", "c", "hello", "--snapshot"]);
    assert_eq!(data["matched"], "hello");
    assert_eq!(data["snapshot"]["session"], "c");

    let data = sb.data(&["resize", "-s", "c", "40x10", "--until-change", "--snapshot"]);
    assert_eq!(data["snapshot"]["size"]["cols"], 40);
}

#[test]
fn input_commands_print_nothing_without_snapshot() {
    let sb = Sandbox::new();
    sb.spawn("c", "cat");
    assert_eq!(sb.ok(&["send", "-s", "c", "x"]), "");
    assert_eq!(sb.ok(&["press", "-s", "c", "y"]), "");
    assert_eq!(sb.ok(&["wait", "-s", "c", "xy"]), "");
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
