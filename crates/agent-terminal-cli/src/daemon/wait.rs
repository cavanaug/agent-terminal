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
use std::pin::Pin;
use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::RenderFeatures;

use crate::daemon::session::{SessionId, SessionManager, SnapshotData, SnapshotOptions};

/// Default wait timeout when the caller doesn't specify one.
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// How often the frame stream is polled while waiting.
const POLL_INTERVAL_MS: u64 = 100;

/// Compiled-regex size limit, to bound compilation cost.
const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;

/// The session-layer capabilities wait-for needs: resolve a session and read
/// the next screen frame. Reuses the same `SessionManager`/fake testing pattern
/// as the snapshot frame seam, but stays narrow to exactly what wait-for uses.
pub trait WaitFrameSource: Send + Sync {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>>;

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>>;
}

impl WaitFrameSource for SessionManager {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::resolve_session(self, requested).await })
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            SessionManager::get_snapshot_data_with_options(
                self,
                session_id,
                options,
                render_features,
            )
            .await
        })
    }
}

impl<T> WaitFrameSource for std::sync::Arc<T>
where
    T: WaitFrameSource,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        (**self).get_snapshot_data_with_options(session_id, options, render_features)
    }
}

impl<T> WaitFrameSource for &T
where
    T: WaitFrameSource + ?Sized,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn get_snapshot_data_with_options<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: SnapshotOptions,
        render_features: RenderFeatures,
    ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
        (**self).get_snapshot_data_with_options(session_id, options, render_features)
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
pub struct WaitService<S> {
    sessions: S,
}

impl<S> WaitService<S>
where
    S: WaitFrameSource,
{
    pub fn new(sessions: S) -> Self {
        Self { sessions }
    }

    /// Poll the session's screen until `pattern` appears, or time out.
    ///
    /// `pattern` is matched literally unless `regex` is `Some(true)`. On a
    /// match, returns the matched text and elapsed time. A timeout (or an
    /// invalid regex) is an `Err`, preserving the daemon's wait-for behaviour.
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

        // wait-for only needs screen text; ask for rows, skip elements/clusters/hash.
        let options = SnapshotOptions {
            with_rows: true,
            ..SnapshotOptions::default()
        };
        let poll_interval = Duration::from_millis(POLL_INTERVAL_MS);
        let start = Instant::now();

        loop {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Err(ApiError::command_failed_with_suggestion(
                    format!(
                        "Timeout waiting for '{}' after {}ms",
                        pattern,
                        elapsed.as_millis()
                    ),
                    "The pattern was not found within the timeout. Try increasing --timeout or check if the expected text actually appears.",
                ));
            }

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

            tokio::time::sleep(poll_interval).await;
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

    /// Frame stream fake: yields scripted screen texts, then repeats the last.
    struct FakeFrames {
        id: SessionId,
        frames: Mutex<VecDeque<String>>,
        last: Mutex<String>,
    }

    impl FakeFrames {
        fn new(frames: &[&str]) -> Self {
            Self {
                id: SessionId::from("session-1"),
                frames: Mutex::new(frames.iter().map(|s| s.to_string()).collect()),
                last: Mutex::new(String::new()),
            }
        }

        fn next_text(&self) -> String {
            let mut q = self.frames.lock().expect("frames lock");
            if let Some(text) = q.pop_front() {
                *self.last.lock().expect("last lock") = text.clone();
                text
            } else {
                self.last.lock().expect("last lock").clone()
            }
        }
    }

    impl WaitFrameSource for FakeFrames {
        fn resolve_session<'a>(
            &'a self,
            _requested: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.id.clone()) })
        }

        fn get_snapshot_data_with_options<'a>(
            &'a self,
            _session_id: &'a SessionId,
            _options: SnapshotOptions,
            _render_features: RenderFeatures,
        ) -> Pin<Box<dyn Future<Output = Result<SnapshotData, ApiError>> + Send + 'a>> {
            Box::pin(async move {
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
            })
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
