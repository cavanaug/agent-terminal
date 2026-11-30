use super::manager::{default_session_name, validate_session_name};
use super::*;
use agent_terminal_core::error::ErrorCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Helpers for the session tests.
impl Session {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn generation(&self) -> u64 {
        *self.shared.generation.borrow()
    }

    pub fn last_snapshot(&self) -> Option<ScreenSnapshot> {
        lock(&self.memory).last.clone()
    }

    pub async fn write_bytes(&self, bytes: &[u8]) -> Result<String, ApiError> {
        let bytes = bytes.to_vec();
        self.write_input(|_| Ok(vec![bytes]), Duration::ZERO).await
    }

    /// Wait until `check` yields a value, re-evaluating after every change
    /// and on the [`SAFETY_TICK`]. Returns `None` once `deadline` passes.
    pub async fn wait_until<T>(
        &self,
        deadline: Instant,
        mut check: impl FnMut(&Session) -> Option<T>,
    ) -> Option<T> {
        let mut rx = self.subscribe();
        loop {
            rx.borrow_and_update();
            if let Some(v) = check(self) {
                return Some(v);
            }
            if !next_change(&mut rx, deadline).await {
                return check(self);
            }
        }
    }

    pub async fn wait_exit(&self, deadline: Instant) -> Option<SessionStatus> {
        self.wait_until(deadline, |s| {
            let status = s.status();
            (!status.is_running()).then_some(status)
        })
        .await
    }

    /// The program's current terminal input modes (input encoders get them
    /// from [`Session::write_input`]).
    pub fn modes(&self) -> TerminalModes {
        let screen = lock(&self.shared.screen);
        TerminalModes::from_parts(&screen.emulator, screen.scanner.keyboard())
    }
}

impl SessionManager {
    /// Override how long exited sessions are kept.
    pub fn with_exited_ttl(mut self, ttl: Duration) -> Self {
        self.exited_ttl = ttl;
        self
    }

    pub fn session_count(&self) -> usize {
        self.read_map().len()
    }

    /// Get a session ID by name.
    pub fn find_by_name(&self, name: &str) -> Option<SessionId> {
        self.read_map()
            .values()
            .find(|s| s.name.as_deref() == Some(name))
            .map(|s| s.id.clone())
    }
}

/// Wait for the next change notification, the safety tick, or `deadline`,
/// whichever comes first. Returns `false` once `deadline` has passed.
pub async fn next_change(rx: &mut watch::Receiver<u64>, deadline: Instant) -> bool {
    let now = Instant::now();
    if now >= deadline {
        return false;
    }
    let tick = (deadline - now).min(SAFETY_TICK);
    match tokio::time::timeout(tick, rx.changed()).await {
        Ok(Ok(())) | Err(_) => {}
        // Sender gone: nothing will ever change again; fall back to ticking.
        Ok(Err(_)) => tokio::time::sleep(tick).await,
    }
    true
}

fn opts(command: &[&str], name: Option<&str>) -> SpawnOptions {
    SpawnOptions {
        command: command.iter().map(|s| s.to_string()).collect(),
        name: name.map(str::to_string),
        size: TermSize::default(),
        cwd: Some("/".into()),
        env: vec![
            ("HOME".into(), "/".into()),
            ("SHELL".into(), "/bin/sh".into()),
        ],
        term: "xterm-256color".into(),
        colorterm: None,
    }
}

fn deadline(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

async fn wait_text(session: &Session, needle: &str) -> bool {
    session
        .wait_until(deadline(5000), |s| {
            s.with_screen(|t| t.get_text().contains(needle))
                .then_some(())
        })
        .await
        .is_some()
}

#[test]
fn child_env_strips_agent_terminal_vars_and_sets_term() {
    let env = child_env(
        &[
            ("PATH".into(), "/p".into()),
            ("FOO".into(), "x".into()),
            ("TERM".into(), "dumb".into()),
            ("AGENT_TERMINAL_INSTANCE".into(), "i".into()),
            ("AGENT_TERMINAL_SOCKET_DIR".into(), "/s".into()),
        ],
        "xterm-direct",
        Some("truecolor"),
    );
    assert_eq!(
        env,
        vec![
            ("PATH".to_string(), "/p".to_string()),
            ("FOO".to_string(), "x".to_string()),
            ("TERM".to_string(), "xterm-direct".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
        ]
    );
}

#[test]
fn status_labels() {
    let at = Utc::now();
    assert_eq!(SessionStatus::Running.label(), "running");
    let exited = |code, signal: Option<&str>| SessionStatus::Exited {
        code,
        signal: signal.map(str::to_string),
        at,
    };
    assert_eq!(exited(Some(0), None).label(), "exited(0)");
    assert_eq!(exited(None, Some("SIGTERM")).label(), "exited(SIGTERM)");
    assert_eq!(exited(None, None).label(), "exited");
}

#[test]
fn child_env_supplies_path_when_missing() {
    let env = child_env(&[], "xterm", None);
    assert!(env.iter().any(|(k, _)| k == "PATH"));
    assert!(env.contains(&("TERM".to_string(), "xterm".to_string())));
}

#[tokio::test]
async fn create_get_and_info() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(&["echo", "hello"], Some("test-session")))
        .await
        .expect("create");
    let info = manager.get(&id).expect("get").info();
    assert_eq!(info.id, id.0);
    assert_eq!(info.name, Some("test-session".to_string()));
    assert_eq!(info.command, vec!["echo", "hello"]);
    assert_eq!((info.cols, info.rows), (80, 24));
    assert!(info.pid.is_some());
}

#[tokio::test]
async fn output_is_fed_continuously_without_polling() {
    let manager = SessionManager::new();
    let marker = tempfile::tempdir().expect("tempdir");
    let done = marker.path().join("done");
    let script = format!("seq 1 200000; touch {}", done.display());
    let id = manager
        .create_session(opts(&["sh", "-c", &script], None))
        .await
        .expect("create");
    let start = Instant::now();
    while !done.exists() && start.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(done.exists(), "child stalled while nobody polled");
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "200000").await);
}

#[tokio::test]
async fn exited_session_keeps_final_screen_and_status() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(&["sh", "-c", "echo final-words; exit 7"], None))
        .await
        .expect("create");
    let session = manager.get(&id).unwrap();
    let status = session.wait_exit(deadline(5000)).await.expect("exits");
    assert!(matches!(
        status,
        SessionStatus::Exited {
            code: Some(7),
            signal: None,
            ..
        }
    ));
    assert!(session.with_screen(|t| t.get_text().contains("final-words")));
    let info = manager.list_sessions().pop().unwrap();
    assert_eq!(info.status, SessionStatusKind::Exited);
    assert_eq!(info.exit_code, Some(7));
    assert_eq!(manager.counts(), (1, 0));
}

#[tokio::test]
async fn input_and_resize_on_exited_session_fail_with_session_exited() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(&["true"], None))
        .await
        .expect("create");
    let session = manager.get(&id).unwrap();
    session.wait_exit(deadline(5000)).await.expect("exits");

    let err = session.write_bytes(b"x").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::SessionExited);
    let err = manager
        .get(&id)
        .unwrap()
        .resize(TermSize {
            cols: 100,
            rows: 30,
        })
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::SessionExited);
    // A write that fails after the child is gone reports SESSION_EXITED.
    assert_eq!(session.write_error("EIO").code, ErrorCode::SessionExited);
}

#[tokio::test]
async fn exited_sessions_are_removed_after_ttl_only() {
    let manager = SessionManager::new().with_exited_ttl(Duration::from_millis(50));
    let running = manager
        .create_session(opts(&["cat"], Some("live")))
        .await
        .unwrap();
    let exited = manager
        .create_session(opts(&["true"], Some("gone")))
        .await
        .unwrap();
    manager
        .get(&exited)
        .unwrap()
        .wait_exit(deadline(5000))
        .await
        .expect("exits");
    assert_eq!(manager.remove_expired(), 0, "TTL not yet elapsed");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(manager.remove_expired(), 1);
    assert!(manager.get(&running).is_ok());
    assert!(manager.get(&exited).is_err());
    manager.kill_all().await;
}

#[tokio::test]
async fn kill_reaps_child_and_removes_session() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(&["sleep", "30"], None))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    let pid = session.pid().unwrap();
    manager.kill_session(&id).await.expect("kill");
    assert_eq!(manager.session_count(), 0);
    let status = session.wait_exit(deadline(3000)).await.expect("exited");
    assert_eq!(
        status.describe(),
        "killed by SIGHUP",
        "SIGHUP is enough for sleep"
    );
    #[cfg(target_os = "linux")]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} should be reaped"
    );
    let _ = pid;
}

/// Linux: true while `pid` exists and is not a zombie.
#[cfg(target_os = "linux")]
fn process_running(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z"),
        Err(_) => false,
    }
}

fn background_pid(session: &Session) -> i32 {
    let text = session.with_screen(|t| t.get_text());
    text.split("bg=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no bg pid on screen: {text:?}"))
}

async fn eventually(timeout_ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let until = deadline(timeout_ms);
    while Instant::now() < until {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    f()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn background_job_holding_the_pty_is_killed_after_exit() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(
            // Ignoring SIGHUP means the kernel's hangup on exit can't
            // kill it; only the waiter's group SIGKILL can.
            &[
                "sh",
                "-c",
                "trap '' HUP; sleep 100 & echo \"bg=$!\"; exit 0",
            ],
            None,
        ))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "bg=").await);
    let bg = background_pid(&session);
    let status = session.wait_exit(deadline(5000)).await.expect("exits");
    assert_eq!(status.describe(), "exit code 0");
    let shared = session.shared.clone();
    assert!(
        eventually(2000, || shared.reader_done.load(Ordering::SeqCst)).await,
        "reader must end once the background job is gone"
    );
    assert!(
        eventually(2000, || !process_running(bg)).await,
        "background sleep {bg} leaked"
    );
    manager.kill_session(&id).await.unwrap();
    drop(session);
    assert!(eventually(2000, || shared.writer_done.load(Ordering::SeqCst)).await);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn close_releases_threads_even_if_a_detached_process_holds_the_pty() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(
            &[
                "sh",
                "-c",
                "setsid sleep 100 & sleep 0.3; echo \"bg=$!\"; exit 0",
            ],
            None,
        ))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "bg=").await);
    let bg = background_pid(&session);
    session.wait_exit(deadline(5000)).await.expect("exits");
    let shared = session.shared.clone();
    // The detached sleep is in another session: out of reach of killpg,
    // so the PTY stays open and the reader keeps running...
    assert!(!shared.reader_done.load(Ordering::SeqCst));

    // ...until the session is closed.
    manager.kill_session(&id).await.unwrap();
    drop(session);
    let ended = eventually(2000, || {
        shared.reader_done.load(Ordering::SeqCst) && shared.writer_done.load(Ordering::SeqCst)
    })
    .await;
    // SAFETY: killing the test's own leftover process.
    unsafe { libc::kill(bg, libc::SIGKILL) };
    assert!(ended, "reader/writer threads must end on close");
}

#[tokio::test]
async fn ttl_removal_stops_session_io() {
    let manager = SessionManager::new().with_exited_ttl(Duration::ZERO);
    let id = manager.create_session(opts(&["true"], None)).await.unwrap();
    let session = manager.get(&id).unwrap();
    session.wait_exit(deadline(5000)).await.expect("exits");
    assert_eq!(manager.remove_expired(), 1);
    assert!(session.shared.stop.load(Ordering::SeqCst));
    let shared = session.shared.clone();
    drop(session);
    assert!(
        eventually(2000, || shared.reader_done.load(Ordering::SeqCst)
            && shared.writer_done.load(Ordering::SeqCst))
        .await
    );
}

#[tokio::test]
async fn kill_escalates_past_ignored_signals() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(
            &[
                "sh",
                "-c",
                "trap '' HUP TERM; echo armed; while :; do sleep 0.05; done",
            ],
            None,
        ))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "armed").await);
    let start = Instant::now();
    manager.kill_session(&id).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    let status = session.wait_exit(deadline(3000)).await.expect("exited");
    assert_eq!(status.describe(), "killed by SIGKILL");
}

#[tokio::test]
async fn answers_cursor_position_query_from_live_screen() {
    let manager = SessionManager::new();
    let script = r#"printf 'abc\033[6nxyz'; IFS=';' read -r -d R row col; printf '\nok:%s;%s\n' "${row#*[}" "$col"; sleep 5"#;
    let id = manager
        .create_session(opts(&["bash", "-c", script], None))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(
        wait_text(&session, "ok:1;4").await,
        "{}",
        session.with_screen(|t| t.get_text())
    );
    manager.kill_all().await;
}

#[tokio::test]
async fn answers_device_attribute_query() {
    let manager = SessionManager::new();
    let script =
        r#"printf '\033[c'; IFS= read -r -d c reply; printf '\nda:%q\n' "$reply"; sleep 5"#;
    let id = manager
        .create_session(opts(&["bash", "-c", script], None))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(
        wait_text(&session, "?62;22").await,
        "{}",
        session.with_screen(|t| t.get_text())
    );
    manager.kill_all().await;
}

#[tokio::test]
async fn write_input_records_pre_input_hash_and_echoes() {
    let manager = SessionManager::new();
    let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
    let session = manager.get(&id).unwrap();
    assert_eq!(session.last_input_hash(), None);
    let before = session.current_hash();
    let mut rx = session.subscribe();
    rx.borrow_and_update();
    session
        .write_input(
            |_| Ok(vec![b"hel".to_vec(), b"lo\r".to_vec()]),
            Duration::from_millis(10),
        )
        .await
        .expect("write");
    assert_eq!(session.last_input_hash(), Some(before.clone()));
    assert!(wait_text(&session, "hello").await);
    assert!(rx.has_changed().unwrap());
    assert_ne!(session.current_hash(), before);
    manager.kill_all().await;
}

#[tokio::test]
async fn modes_track_program_requests() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(
            &[
                "sh",
                "-c",
                "printf '\\033[?1h\\033[>3u\\033[>4;2mREADY'; sleep 5",
            ],
            None,
        ))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "READY").await);
    let modes = session.modes();
    assert!(modes.application_cursor);
    assert_eq!(modes.kitty_flags, 3);
    assert_eq!(modes.modify_other_keys, 2);

    // Encoders get the same modes, read under the input lock; a failing
    // encoder writes nothing and leaves the pre-input hash alone.
    let seen = std::sync::Mutex::new(None);
    session
        .write_input(
            |cx| {
                *seen.lock().unwrap() = Some((cx.modes, cx.size));
                Ok(vec![])
            },
            Duration::ZERO,
        )
        .await
        .unwrap();
    let (seen_modes, seen_size) = seen.lock().unwrap().unwrap();
    assert_eq!(seen_modes, modes);
    assert_eq!(seen_size, session.size());
    session.resize(TermSize { cols: 30, rows: 5 }).unwrap();
    let recorded = session.last_input_hash();
    let err = session
        .write_input(|_| Err(ApiError::invalid_input("nope")), Duration::ZERO)
        .await
        .unwrap_err();
    assert_eq!(err.message, "nope");
    assert_eq!(session.last_input_hash(), recorded);
    assert_ne!(recorded, Some(session.current_hash()));
    manager.kill_all().await;
}

#[tokio::test]
async fn changes_are_timestamped_with_the_screen() {
    let manager = SessionManager::new();
    let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
    let session = manager.get(&id).unwrap();
    let first = session.read_screen(false).changed_at;
    std::thread::sleep(Duration::from_millis(20));
    session.write_bytes(b"x").await.unwrap();
    assert!(wait_text(&session, "x").await);
    let read = session.read_screen(true);
    assert!(read.changed_at > first);
    assert!(read.text.unwrap().starts_with('x'));
    let before_resize = read.changed_at;
    session.resize(TermSize { cols: 50, rows: 10 }).unwrap();
    assert!(session.read_screen(false).changed_at >= before_resize);
    manager.kill_all().await;
}

#[tokio::test]
async fn resize_updates_size_and_bumps_generation() {
    let manager = SessionManager::new();
    let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
    let session = manager.get(&id).unwrap();
    let before = session.generation();
    manager
        .get(&id)
        .unwrap()
        .resize(TermSize {
            cols: 100,
            rows: 30,
        })
        .unwrap();
    assert_eq!(
        session.size(),
        TermSize {
            cols: 100,
            rows: 30
        }
    );
    assert!(session.generation() > before);
    manager.kill_all().await;
}

#[tokio::test]
async fn kill_all_is_concurrent() {
    const STUBBORN: &str = "trap '' HUP; while :; do sleep 0.05; done";
    let manager = SessionManager::new();

    // Baseline: one session through the same escalation.
    manager
        .create_session(opts(&["sh", "-c", STUBBORN], Some("single")))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let start = Instant::now();
    manager.kill_all().await;
    let single = start.elapsed();

    for i in 0..4 {
        manager
            .create_session(opts(&["sh", "-c", STUBBORN], Some(&format!("s{i}"))))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let start = Instant::now();
    manager.kill_all().await;
    let all = start.elapsed();
    // Serial would take ~4x a single kill.
    assert!(
        all < single.mul_f64(2.5),
        "4 kills took {all:?}, one took {single:?}"
    );
    assert_eq!(manager.session_count(), 0);
}

#[tokio::test]
async fn list_sessions_assigns_default_name() {
    let manager = SessionManager::new();
    manager
        .create_session(opts(&["echo", "1"], None))
        .await
        .unwrap();
    manager
        .create_session(opts(&["echo", "2"], Some("named")))
        .await
        .unwrap();
    let sessions = manager.list_sessions();
    assert_eq!(sessions.len(), 2);
    assert!(sessions
        .iter()
        .any(|s| s.name.as_deref() == Some("default")));
    assert!(manager.find_by_name("named").is_some());
    assert_eq!(manager.find_by_name("nope"), None);
}

#[tokio::test]
async fn resolve_by_id_name_and_default() {
    let manager = SessionManager::new();
    let err = manager.resolve_id(None).unwrap_err();
    assert_eq!(err.code, ErrorCode::NoSession);

    let id = manager
        .create_session(opts(&["cat"], Some("my-session")))
        .await
        .unwrap();
    assert_eq!(manager.resolve_id(Some(&id.0)).unwrap(), id);
    assert_eq!(manager.resolve_id(Some("my-session")).unwrap(), id);
    assert_eq!(
        manager.resolve_id(Some("nope")).unwrap_err().code,
        ErrorCode::SessionNotFound
    );
    // Exactly one session: it is the implicit target.
    assert_eq!(manager.resolve_id(None).unwrap(), id);

    let other = manager
        .create_session(opts(&["cat"], Some("other")))
        .await
        .unwrap();
    let err = manager.resolve_id(None).unwrap_err();
    assert_eq!(err.code, ErrorCode::AmbiguousSession);
    assert!(err.message.contains("my-session, other"), "{}", err.message);
    let _ = other;

    // A session named `default` wins.
    let default = manager.create_session(opts(&["cat"], None)).await.unwrap();
    assert_eq!(manager.resolve_id(None).unwrap(), default);
    manager.kill_all().await;
}

#[tokio::test]
async fn default_names_are_default_then_s1_s2_and_reused_after_close() {
    let manager = SessionManager::new();
    let mut names = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
        names.push(manager.get(&id).unwrap().display_name().to_string());
        ids.push(id);
    }
    assert_eq!(names, ["default", "s1", "s2"]);
    manager.kill_session(&ids[1]).await.unwrap();
    let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
    assert_eq!(manager.get(&id).unwrap().display_name(), "s1");
    manager.kill_all().await;
}

#[test]
fn default_session_name_skips_taken_names() {
    assert_eq!(default_session_name(|_| false), "default");
    assert_eq!(default_session_name(|n| n == "default"), "s1");
    assert_eq!(
        default_session_name(|n| ["default", "s1", "s2"].contains(&n)),
        "s3"
    );
}

#[test]
fn session_name_validation() {
    for ok in ["a", "default", "my_app-2", &"x".repeat(64)] {
        assert!(validate_session_name(ok).is_ok(), "{ok}");
    }
    for bad in ["", "-x", "a b", "a/b", "é", &"x".repeat(65)] {
        let err = validate_session_name(bad).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput, "{bad}");
    }
}

#[tokio::test]
async fn duplicate_names_are_rejected_even_when_exited_until_closed() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(&["true"], Some("unique-name")))
        .await
        .unwrap();
    manager
        .get(&id)
        .unwrap()
        .wait_exit(deadline(5000))
        .await
        .expect("exits");
    let err = manager
        .create_session(opts(&["echo"], Some("unique-name")))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DuplicateSession);
    assert!(err.suggestion.unwrap().contains("close unique-name"));

    manager.kill_session(&id).await.unwrap();
    manager
        .create_session(opts(&["true"], Some("unique-name")))
        .await
        .expect("name is free after close");
}

#[tokio::test]
async fn record_snapshot_keeps_last_and_element_table() {
    let manager = SessionManager::new();
    let id = manager.create_session(opts(&["cat"], None)).await.unwrap();
    let session = manager.get(&id).unwrap();
    assert!(session.last_snapshot().is_none());
    assert_eq!(
        session.resolve_element_ref("@e1").unwrap_err().code,
        ErrorCode::StaleRef
    );

    let frame = session.frame(FrameOptions::default());
    let snap = |n: u64, elements: Option<Vec<Element>>| ScreenSnapshot {
        schema: 1,
        session: "default".into(),
        snapshot_id: n,
        size: agent_terminal_core::snapshot::TerminalSize {
            cols: frame.size.cols,
            rows: frame.size.rows,
        },
        term: "xterm".into(),
        status: "running".into(),
        exit_code: None,
        signal: None,
        cursor: frame.cursor,
        hash: frame.hash.clone(),
        rows: vec![],
        elements,
    };
    let mut button = Element::new(
        agent_terminal_core::elements::ElementKind::Button,
        1,
        2,
        4,
        "[OK]".into(),
        0.8,
    );
    button.ref_id = "e1".into();

    assert!(session
        .record_snapshot(snap(1, Some(vec![button])))
        .is_none());
    let previous = session.record_snapshot(snap(2, None)).expect("previous");
    assert_eq!(previous.snapshot_id, 1);
    assert_eq!(session.last_snapshot().unwrap().snapshot_id, 2);
    // A snapshot without elements keeps the last element table.
    assert_eq!(session.resolve_element_ref("@e1").unwrap().text, "[OK]");
    assert_eq!(session.resolve_element_ref("e1").unwrap().col, 2);
    assert_eq!(
        session.resolve_element_ref("@e9").unwrap_err().code,
        ErrorCode::StaleRef
    );
    manager.kill_all().await;
}

#[tokio::test]
async fn frame_reports_rows_hash_and_optional_parts() {
    let manager = SessionManager::new();
    let id = manager
        .create_session(opts(
            &["sh", "-c", "printf '\\033[1mBOLD\\033[0m [OK]\\n'; sleep 5"],
            None,
        ))
        .await
        .unwrap();
    let session = manager.get(&id).unwrap();
    assert!(wait_text(&session, "BOLD").await);
    let frame = session.frame(FrameOptions {
        features: Some(RenderFeatures::text_only()),
        clusters: true,
        elements: true,
    });
    assert_eq!(frame.hash, session.current_hash());
    assert_eq!(frame.rows.len(), 24);
    assert!(!frame.rows[0].spans.is_empty(), "full render keeps spans");
    assert!(frame.rows_masked.unwrap()[0].spans.is_empty());
    assert!(frame.clusters.is_some());
    assert_eq!(frame.elements.unwrap()[0].ref_id, "e1");
    assert!(frame.status.is_running());
    manager.kill_all().await;
}
