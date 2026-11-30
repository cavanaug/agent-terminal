//! Wait-for service.
//!
//! Blocks until a text pattern (literal or regex) appears on a session's
//! screen, or a timeout elapses. The sibling of
//! [`crate::daemon::input::InputService`] and
//! [`crate::daemon::snapshot::SnapshotService`]: a deep module over a narrow
//! [`WaitFrameSource`] seam. Production uses [`SessionManager`]; tests use an
//! in-memory fake that scripts the frame stream.
//!
//! The pattern-matching rules live in the pure [`Matcher`] type, which is
//! tested synchronously without any session or clock. `wait_for` owns the
//! orchestration: resolve, compile the matcher, then poll the frame stream
//! until it matches or the timeout fires.

use std::future::Future;
use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::RenderFeatures;
use tokio::sync::watch;

use crate::daemon::session::{
    next_change, SessionId, SessionManager, SessionStatus, SnapshotData, SnapshotOptions,
};

/// Default wait timeout when the caller doesn't specify one.
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Compiled-regex size limit, to bound compilation cost.
const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;

/// The session-layer capabilities wait-for needs: resolve a session, read
/// the current screen, subscribe to change notifications, and check whether
/// the process is still running.
pub trait WaitFrameSource: Send + Sync {
    fn resolve_session(
        &self,
        requested: Option<&str>,
    ) -> impl Future<Output = Result<SessionId, ApiError>> + Send;

    fn get_snapshot_data_with_options(
        &self,
        session_id: &SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> impl Future<Output = Result<SnapshotData, ApiError>> + Send;

    /// Change-generation receiver for the session.
    fn subscribe(&self, session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError>;

    /// Current lifecycle status of the session.
    fn status(&self, session_id: &SessionId) -> Result<SessionStatus, ApiError>;
}

impl WaitFrameSource for SessionManager {
    async fn resolve_session(&self, requested: Option<&str>) -> Result<SessionId, ApiError> {
        self.resolve_id(requested)
    }

    async fn get_snapshot_data_with_options(
        &self,
        session_id: &SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Result<SnapshotData, ApiError> {
        SessionManager::get_snapshot_data_with_options(self, session_id, options, render_features)
    }

    fn subscribe(&self, session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError> {
        SessionManager::subscribe(self, session_id)
    }

    fn status(&self, session_id: &SessionId) -> Result<SessionStatus, ApiError> {
        SessionManager::status(self, session_id)
    }
}

/// How a wait pattern is matched against screen text. Pure and synchronously
/// testable — no session, no clock.
#[derive(Debug)]
enum Matcher {
    Literal(String),
    Regex(regex::Regex),
}

impl Matcher {
    /// Build a matcher, compiling the regex when `use_regex` is set.
    ///
    /// Returns the "Invalid regex pattern" error when compilation fails.
    fn build(pattern: &str, use_regex: bool) -> Result<Self, ApiError> {
        if use_regex {
            let re = regex::RegexBuilder::new(pattern)
                .size_limit(REGEX_SIZE_LIMIT_BYTES)
                .build()
                .map_err(|e| {
                    ApiError::invalid_input_with_suggestion(
                        format!("Invalid regex pattern: {}", e),
                        "Check your regex syntax. Common issues: unescaped special chars, unbalanced parentheses, or pattern too complex.",
                    )
                })?;
            Ok(Matcher::Regex(re))
        } else {
            Ok(Matcher::Literal(pattern.to_string()))
        }
    }

    /// Return the matched substring if the pattern is present in `text`.
    fn find(&self, text: &str) -> Option<String> {
        match self {
            Matcher::Literal(needle) => {
                if text.contains(needle) {
                    Some(needle.clone())
                } else {
                    None
                }
            }
            Matcher::Regex(re) => re.find(text).map(|m| m.as_str().to_string()),
        }
    }
}

/// Outcome of a successful [`WaitService::wait_for`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitOutcome {
    /// The text that satisfied the pattern.
    pub matched_text: String,
    /// Time from the start of the wait until the match, in milliseconds.
    pub elapsed_ms: u64,
}

/// Waits for screen text to match a pattern, polling a frame stream.
pub struct WaitService<'a, S> {
    sessions: &'a S,
}

impl<'a, S> WaitService<'a, S>
where
    S: WaitFrameSource,
{
    pub fn new(sessions: &'a S) -> Self {
        Self { sessions }
    }

    /// Wait until `pattern` appears on the session's screen, or time out.
    ///
    /// `pattern` is matched literally unless `regex` is `Some(true)`. The
    /// screen is re-checked on every change notification (plus a safety
    /// tick). If the process has exited (or exits while waiting) the final
    /// screen is checked once and an unmet wait fails with `SESSION_EXITED`.
    /// A timeout fails with `TIMEOUT`.
    pub async fn wait_for(
        &self,
        session: Option<&str>,
        pattern: &str,
        timeout_ms: Option<u64>,
        regex: Option<bool>,
    ) -> Result<WaitOutcome, ApiError> {
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        let matcher = Matcher::build(pattern, regex.unwrap_or(false))?;

        let session_id = self.sessions.resolve_session(session).await?;
        let mut changes = self.sessions.subscribe(&session_id)?;

        // wait-for only needs screen text; skip elements/clusters/hash.
        let options = SnapshotOptions::default();
        let start = Instant::now();
        let deadline = start + timeout;

        loop {
            changes.borrow_and_update();
            // Read status before the frame so an exit is never missed: if the
            // status says exited, the frame read after it is final.
            let status = self.sessions.status(&session_id)?;
            let frame = self
                .sessions
                .get_snapshot_data_with_options(&session_id, options, RenderFeatures::text_only())
                .await?;

            if let Some(matched_text) = matcher.find(&frame.text) {
                return Ok(WaitOutcome {
                    matched_text,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }

            if !status.is_running() {
                return Err(ApiError::session_exited(
                    session.unwrap_or("default"),
                    format!("{}; '{}' never appeared", status.describe(), pattern),
                ));
            }

            if !next_change(&mut changes, deadline).await {
                return Err(ApiError::timeout(
                    format!(
                        "Timeout waiting for '{}' after {}ms",
                        pattern,
                        start.elapsed().as_millis()
                    ),
                    "The pattern was not found within the timeout. Try increasing --timeout or check if the expected text actually appears.",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use agent_terminal_core::snapshot::RowEntry;

    use super::*;
    use crate::daemon::pty::TermSize;

    // ---- Matcher: pure, synchronous unit tests ----

    #[test]
    fn matcher_literal_hits_when_substring_present() {
        let m = Matcher::build("Ready", false).expect("build");
        assert_eq!(m.find("System Ready now"), Some("Ready".to_string()));
    }

    #[test]
    fn matcher_literal_misses_when_absent() {
        let m = Matcher::build("Ready", false).expect("build");
        assert_eq!(m.find("still booting"), None);
    }

    #[test]
    fn matcher_regex_returns_matched_substring() {
        let m = Matcher::build("error|warning", true).expect("build");
        assert_eq!(m.find("got a warning here"), Some("warning".to_string()));
    }

    #[test]
    fn matcher_regex_misses_when_no_match() {
        let m = Matcher::build("^DONE$", true).expect("build");
        assert_eq!(m.find("not done yet"), None);
    }

    #[test]
    fn matcher_invalid_regex_is_an_error() {
        let err = Matcher::build("(unclosed", true).expect_err("invalid regex must error");
        assert!(err.message.contains("Invalid regex pattern"));
    }

    #[test]
    fn matcher_literal_does_not_treat_pattern_as_regex() {
        // Regex-special chars are literal when use_regex is false.
        let m = Matcher::build("a.c", false).expect("build");
        assert_eq!(m.find("abc"), None);
        assert_eq!(m.find("xa.cy"), Some("a.c".to_string()));
    }

    // ---- WaitService: interface tests over a fake frame stream ----

    /// Frame stream fake: yields scripted screen texts, then repeats the
    /// last. Signals a change whenever more scripted frames remain.
    struct FakeFrames {
        id: SessionId,
        frames: Mutex<VecDeque<String>>,
        last: Mutex<String>,
        changes: watch::Sender<u64>,
        status: Mutex<SessionStatus>,
    }

    impl FakeFrames {
        fn new(frames: &[&str]) -> Self {
            Self {
                id: SessionId::from("session-1"),
                frames: Mutex::new(frames.iter().map(|s| s.to_string()).collect()),
                last: Mutex::new(String::new()),
                changes: watch::channel(0).0,
                status: Mutex::new(SessionStatus::Running),
            }
        }

        fn exited(self) -> Self {
            *self.status.lock().unwrap() = SessionStatus::Exited {
                code: Some(0),
                signal: None,
                at: chrono::Utc::now(),
            };
            self
        }

        fn next_text(&self) -> String {
            let mut q = self.frames.lock().expect("frames lock");
            let text = if let Some(text) = q.pop_front() {
                *self.last.lock().expect("last lock") = text.clone();
                text
            } else {
                self.last.lock().expect("last lock").clone()
            };
            if !q.is_empty() {
                self.changes.send_modify(|g| *g += 1);
            }
            text
        }
    }

    impl WaitFrameSource for FakeFrames {
        async fn resolve_session(&self, _requested: Option<&str>) -> Result<SessionId, ApiError> {
            Ok(self.id.clone())
        }

        async fn get_snapshot_data_with_options(
            &self,
            _session_id: &SessionId,
            _options: SnapshotOptions,
            _render_features: RenderFeatures,
        ) -> Result<SnapshotData, ApiError> {
            let text = self.next_text();
            Ok(SnapshotData {
                text,
                cursor_pos: (0, 0),
                cursor_visible: true,
                size: TermSize { cols: 80, rows: 24 },
                term: "xterm-256color".to_string(),
                elements: None,
                content_hash: None,
                rows: Some(vec![RowEntry {
                    r: 0,
                    t: String::new(),
                    spans: vec![],
                }]),
                clusters: None,
            })
        }

        fn subscribe(&self, _session_id: &SessionId) -> Result<watch::Receiver<u64>, ApiError> {
            Ok(self.changes.subscribe())
        }

        fn status(&self, _session_id: &SessionId) -> Result<SessionStatus, ApiError> {
            Ok(self.status.lock().unwrap().clone())
        }
    }

    #[tokio::test]
    async fn wait_for_returns_match_on_a_later_frame() {
        // Pattern appears only on the third frame.
        let frames = FakeFrames::new(&["booting", "starting", "Ready to go"]);
        let service = WaitService::new(&frames);

        let outcome = service
            .wait_for(Some("shell"), "Ready", Some(2000), Some(false))
            .await
            .expect("should match before timeout");

        assert_eq!(outcome.matched_text, "Ready");
    }

    #[tokio::test]
    async fn wait_for_matches_regex() {
        let frames = FakeFrames::new(&["clean", "a warning appeared"]);
        let service = WaitService::new(&frames);

        let outcome = service
            .wait_for(Some("shell"), "error|warning", Some(2000), Some(true))
            .await
            .expect("regex should match");

        assert_eq!(outcome.matched_text, "warning");
    }

    #[tokio::test]
    async fn wait_for_times_out_when_no_frame_matches() {
        // No frame ever contains the pattern; tiny timeout keeps the test fast.
        let frames = FakeFrames::new(&["idle", "idle"]);
        let service = WaitService::new(&frames);

        let err = service
            .wait_for(Some("shell"), "NEVER", Some(50), Some(false))
            .await
            .expect_err("should time out");

        assert!(err.message.contains("Timeout waiting for"));
        assert_eq!(err.code, agent_terminal_core::error::ErrorCode::Timeout);
    }

    #[tokio::test]
    async fn wait_for_is_woken_by_changes_not_polling() {
        // Five frames; each read signals the next. Event-driven waiting must
        // reach the last frame long before five safety ticks (1.25 s).
        let frames = FakeFrames::new(&["a", "b", "c", "d", "Ready"]);
        let service = WaitService::new(&frames);
        let start = Instant::now();
        service
            .wait_for(Some("shell"), "Ready", Some(5000), Some(false))
            .await
            .expect("match");
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "{:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn wait_for_on_exited_session_checks_final_screen_once() {
        let frames = FakeFrames::new(&["bye"]).exited();
        let service = WaitService::new(&frames);
        let outcome = service
            .wait_for(Some("shell"), "bye", Some(5000), Some(false))
            .await
            .expect("final screen matches");
        assert_eq!(outcome.matched_text, "bye");

        let frames = FakeFrames::new(&["bye"]).exited();
        let service = WaitService::new(&frames);
        let start = Instant::now();
        let err = service
            .wait_for(Some("shell"), "NEVER", Some(5000), Some(false))
            .await
            .expect_err("unmet wait on exited session");
        assert_eq!(
            err.code,
            agent_terminal_core::error::ErrorCode::SessionExited
        );
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn wait_for_rejects_invalid_regex_before_polling() {
        let frames = FakeFrames::new(&["anything"]);
        let service = WaitService::new(&frames);

        let err = service
            .wait_for(Some("shell"), "(unclosed", Some(2000), Some(true))
            .await
            .expect_err("invalid regex must error");

        assert!(err.message.contains("Invalid regex pattern"));
    }
}
