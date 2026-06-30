//! Input dispatch service.
//!
//! Turns a single [input intent](../../../CONTEXT.md) — typing text, sending
//! keys, clicking, scrolling, or resizing — into encoded terminal bytes and
//! writes them to the resolved session.
//!
//! This is the sibling of [`crate::daemon::snapshot::SnapshotService`]: a deep
//! module over a narrow [`InputSessionStore`] seam. Production uses
//! [`SessionManager`]; tests use an in-memory fake. The pure byte-encoding
//! primitives live in `agent_terminal_core::input` and are not part of this
//! interface — this module owns the orchestration (resolve → validate → encode
//! → write) and the input invariants.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use agent_terminal_core::error::ApiError;
use agent_terminal_core::input::{
    encode_mouse_click_combined, encode_scroll, encode_text, parse_key_sequence,
};
use agent_terminal_core::protocol::ScrollDirection;

use crate::daemon::pty::TermSize;
use crate::daemon::session::{SessionId, SessionManager};

/// Maximum scroll repeat count for a single scroll intent (DoS guard).
pub const MAX_SCROLL_AMOUNT: u32 = 1000;

/// Maximum inter-key delay in milliseconds (DoS guard).
pub const MAX_KEY_DELAY_MS: u32 = 10_000;

/// Maximum number of keys in a single key sequence (DoS guard).
pub const MAX_KEY_SEQUENCE_LEN: usize = 32;

/// Fallback scroll anchor when a session's terminal size is unavailable.
const SCROLL_FALLBACK_COL: u16 = 40;
const SCROLL_FALLBACK_ROW: u16 = 12;

/// The session-layer capabilities input dispatch needs.
///
/// Narrow by design: only the four operations the five input intents require.
/// Two adapters justify the seam — [`SessionManager`] in production, a fake in
/// tests.
pub trait InputSessionStore: Send + Sync {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>>;

    fn write_to_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;

    fn get_terminal_size<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<TermSize, ApiError>> + Send + 'a>>;

    fn get_application_cursor_mode<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>>;

    fn resize_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cols: u16,
        rows: u16,
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>>;
}

impl InputSessionStore for SessionManager {
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::resolve_session(self, requested).await })
    }

    fn write_to_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::write_to_session(self, session_id, data).await })
    }

    fn get_terminal_size<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<TermSize, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::get_terminal_size(self, session_id).await })
    }

    fn get_application_cursor_mode<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::get_application_cursor_mode(self, session_id).await })
    }

    fn resize_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cols: u16,
        rows: u16,
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        Box::pin(async move { SessionManager::resize_session(self, session_id, cols, rows).await })
    }
}

impl<T> InputSessionStore for std::sync::Arc<T>
where
    T: InputSessionStore,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn write_to_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        (**self).write_to_session(session_id, data)
    }

    fn get_terminal_size<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<TermSize, ApiError>> + Send + 'a>> {
        (**self).get_terminal_size(session_id)
    }

    fn get_application_cursor_mode<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        (**self).get_application_cursor_mode(session_id)
    }

    fn resize_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cols: u16,
        rows: u16,
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        (**self).resize_session(session_id, cols, rows)
    }
}

impl<T> InputSessionStore for &T
where
    T: InputSessionStore + ?Sized,
{
    fn resolve_session<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
        (**self).resolve_session(requested)
    }

    fn write_to_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        (**self).write_to_session(session_id, data)
    }

    fn get_terminal_size<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<TermSize, ApiError>> + Send + 'a>> {
        (**self).get_terminal_size(session_id)
    }

    fn get_application_cursor_mode<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        (**self).get_application_cursor_mode(session_id)
    }

    fn resize_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cols: u16,
        rows: u16,
    ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
        (**self).resize_session(session_id, cols, rows)
    }
}

/// Outcome of a successful [`InputService::send_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSent {
    /// Number of characters in the input text (not the encoded byte count).
    pub char_count: usize,
}

/// Outcome of a successful [`InputService::send_keys`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysSent {
    /// Number of keys actually sent (the parsed sequence length).
    pub key_count: usize,
}

/// Outcome of a successful [`InputService::send_scroll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollSent {
    /// Number of scroll events emitted.
    pub amount: u32,
}

/// Drives input intents against a session store.
pub struct InputService<S> {
    sessions: S,
}

impl<S> InputService<S>
where
    S: InputSessionStore,
{
    pub fn new(sessions: S) -> Self {
        Self { sessions }
    }

    /// Type text into a session, encoding escape sequences (`\n`, `\t`, …).
    pub async fn send_text(&self, session: Option<&str>, text: &str) -> Result<TextSent, ApiError> {
        let session_id = self.sessions.resolve_session(session).await?;
        let bytes = encode_text(text);
        self.sessions.write_to_session(&session_id, &bytes).await?;
        Ok(TextSent {
            char_count: text.chars().count(),
        })
    }

    /// Send a key, key combo, or space-separated key sequence to a session.
    ///
    /// Owns the full flow: read the session's application-cursor mode (so arrow
    /// keys encode correctly), parse the sequence, enforce the delay and length
    /// limits, then write each key with an optional inter-key delay.
    pub async fn send_keys(
        &self,
        session: Option<&str>,
        key: &str,
        delay_ms: u32,
    ) -> Result<KeysSent, ApiError> {
        if delay_ms > MAX_KEY_DELAY_MS {
            return Err(ApiError::invalid_input_with_suggestion(
                format!(
                    "Key delay {}ms exceeds maximum {}ms",
                    delay_ms, MAX_KEY_DELAY_MS
                ),
                "Use a smaller delay (<= 10000ms). For longer waits, use multiple key commands.",
            ));
        }

        let session_id = self.sessions.resolve_session(session).await?;

        // Application cursor mode (DECCKM) decides whether arrow keys send SS3
        // (\x1bO) instead of CSI (\x1b[). TUI apps like vim/htop/dialog enable it.
        let app_cursor = self
            .sessions
            .get_application_cursor_mode(&session_id)
            .await
            .unwrap_or(false);

        let sequence = parse_key_sequence(key, app_cursor).ok_or_else(|| {
            ApiError::invalid_input_with_suggestion(
                format!("Invalid key: '{}'", key),
                "Use named keys (Enter, Tab, Escape, F1), combos (Control+C, Meta+F), \
                 or space-separated sequences (\"Control+X m\"). Run 'agent-terminal press --help' for examples.",
            )
        })?;

        if sequence.len() > MAX_KEY_SEQUENCE_LEN {
            return Err(ApiError::invalid_input_with_suggestion(
                format!(
                    "Key sequence has {} keys, maximum is {}",
                    sequence.len(),
                    MAX_KEY_SEQUENCE_LEN
                ),
                "Split long sequences into multiple key commands (max 32 keys).",
            ));
        }

        let key_count = sequence.len();
        for (i, bytes) in sequence.into_iter().enumerate() {
            if i > 0 && delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(u64::from(delay_ms))).await;
            }
            self.sessions.write_to_session(&session_id, &bytes).await?;
        }

        Ok(KeysSent { key_count })
    }

    /// Click at a terminal cell coordinate.
    pub async fn send_click(
        &self,
        session: Option<&str>,
        row: u16,
        col: u16,
    ) -> Result<(), ApiError> {
        let session_id = self.sessions.resolve_session(session).await?;
        // encode_mouse_click_combined takes (col, row).
        let bytes = encode_mouse_click_combined(col, row);
        self.sessions.write_to_session(&session_id, &bytes).await
    }

    /// Scroll a session up or down `amount` times, anchored at the screen centre.
    pub async fn send_scroll(
        &self,
        session: Option<&str>,
        direction: ScrollDirection,
        amount: u32,
    ) -> Result<ScrollSent, ApiError> {
        if amount > MAX_SCROLL_AMOUNT {
            return Err(ApiError::invalid_input_with_suggestion(
                format!(
                    "Scroll amount {} exceeds maximum {}",
                    amount, MAX_SCROLL_AMOUNT
                ),
                "Use a smaller scroll amount (<= 1000).",
            ));
        }

        let session_id = self.sessions.resolve_session(session).await?;

        // Anchor scroll at screen centre; fall back if the session vanished mid-request.
        let (scroll_x, scroll_y) = match self.sessions.get_terminal_size(&session_id).await {
            Ok(size) => (size.cols / 2, size.rows / 2),
            Err(_) => (SCROLL_FALLBACK_COL, SCROLL_FALLBACK_ROW),
        };

        for _ in 0..amount {
            let bytes = encode_scroll(direction, scroll_x, scroll_y);
            self.sessions.write_to_session(&session_id, &bytes).await?;
        }

        Ok(ScrollSent { amount })
    }

    /// Resize a session's terminal.
    pub async fn resize(
        &self,
        session: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<(), ApiError> {
        if cols == 0 || rows == 0 {
            return Err(ApiError::invalid_input(
                "Terminal dimensions must be greater than 0",
            ));
        }
        let session_id = self.sessions.resolve_session(session).await?;
        self.sessions.resize_session(&session_id, cols, rows).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::daemon::session::SessionId;

    /// In-memory input store: records every byte written, scripts cursor mode
    /// and terminal size, and resolves to a fixed session.
    struct FakeSessions {
        id: SessionId,
        app_cursor: bool,
        size: TermSize,
        writes: Mutex<Vec<Vec<u8>>>,
        resizes: Mutex<Vec<(u16, u16)>>,
    }

    impl FakeSessions {
        fn new() -> Self {
            Self {
                id: SessionId::from("session-1"),
                app_cursor: false,
                size: TermSize { cols: 80, rows: 24 },
                writes: Mutex::new(Vec::new()),
                resizes: Mutex::new(Vec::new()),
            }
        }

        fn with_app_cursor(mut self, on: bool) -> Self {
            self.app_cursor = on;
            self
        }

        fn with_size(mut self, cols: u16, rows: u16) -> Self {
            self.size = TermSize { cols, rows };
            self
        }

        fn writes(&self) -> Vec<Vec<u8>> {
            self.writes.lock().expect("writes lock").clone()
        }

        fn written_bytes(&self) -> Vec<u8> {
            self.writes().into_iter().flatten().collect()
        }

        fn resizes(&self) -> Vec<(u16, u16)> {
            self.resizes.lock().expect("resizes lock").clone()
        }
    }

    impl InputSessionStore for FakeSessions {
        fn resolve_session<'a>(
            &'a self,
            _requested: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<SessionId, ApiError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.id.clone()) })
        }

        fn write_to_session<'a>(
            &'a self,
            _session_id: &'a SessionId,
            data: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
            Box::pin(async move {
                self.writes.lock().expect("writes lock").push(data.to_vec());
                Ok(())
            })
        }

        fn get_terminal_size<'a>(
            &'a self,
            _session_id: &'a SessionId,
        ) -> Pin<Box<dyn Future<Output = Result<TermSize, ApiError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.size) })
        }

        fn get_application_cursor_mode<'a>(
            &'a self,
            _session_id: &'a SessionId,
        ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
            Box::pin(async move { Ok(self.app_cursor) })
        }

        fn resize_session<'a>(
            &'a self,
            _session_id: &'a SessionId,
            cols: u16,
            rows: u16,
        ) -> Pin<Box<dyn Future<Output = Result<(), ApiError>> + Send + 'a>> {
            Box::pin(async move {
                self.resizes
                    .lock()
                    .expect("resizes lock")
                    .push((cols, rows));
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn send_text_encodes_and_reports_char_count() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        let out = service
            .send_text(Some("shell"), "hi\n")
            .await
            .expect("send_text");

        assert_eq!(out.char_count, 3);
        assert_eq!(sessions.written_bytes(), b"hi\n");
    }

    #[tokio::test]
    async fn send_keys_reports_single_key() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        let out = service
            .send_keys(Some("shell"), "Enter", 0)
            .await
            .expect("send_keys");

        assert_eq!(out.key_count, 1);
        assert_eq!(sessions.written_bytes(), b"\r");
    }

    #[tokio::test]
    async fn send_keys_writes_each_key_in_a_sequence() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        // Two keys: "a" then "b" — verifies count and per-key writes with zero delay.
        let out = service
            .send_keys(Some("shell"), "a b", 0)
            .await
            .expect("send_keys");

        assert_eq!(out.key_count, 2);
        assert_eq!(sessions.writes(), vec![b"a".to_vec(), b"b".to_vec()]);
    }

    #[tokio::test]
    async fn send_keys_rejects_delay_over_limit() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        let err = service
            .send_keys(Some("shell"), "a", MAX_KEY_DELAY_MS + 1)
            .await
            .expect_err("delay over limit must error");

        assert!(err.message.contains("exceeds maximum"));
        assert!(sessions.writes().is_empty(), "nothing written on rejection");
    }

    #[tokio::test]
    async fn send_keys_rejects_invalid_key() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        let err = service
            .send_keys(Some("shell"), "NotAKey", 0)
            .await
            .expect_err("invalid key must error");

        assert!(err.message.contains("Invalid key"));
    }

    #[tokio::test]
    async fn send_keys_application_cursor_mode_changes_arrow_encoding() {
        let normal = FakeSessions::new().with_app_cursor(false);
        let app = FakeSessions::new().with_app_cursor(true);

        InputService::new(&normal)
            .send_keys(Some("s"), "ArrowUp", 0)
            .await
            .expect("normal");
        InputService::new(&app)
            .send_keys(Some("s"), "ArrowUp", 0)
            .await
            .expect("app");

        // CSI in normal mode, SS3 in application-cursor mode.
        assert_eq!(normal.written_bytes(), b"\x1b[A");
        assert_eq!(app.written_bytes(), b"\x1bOA");
    }

    #[tokio::test]
    async fn send_click_encodes_combined_press_release() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        service
            .send_click(Some("shell"), 5, 10)
            .await
            .expect("send_click");

        // encode_mouse_click_combined(col=10, row=5); just assert something was written.
        assert_eq!(sessions.written_bytes(), encode_mouse_click_combined(10, 5));
    }

    #[tokio::test]
    async fn send_scroll_emits_one_event_per_amount_centered_on_size() {
        let sessions = FakeSessions::new().with_size(100, 40);
        let service = InputService::new(&sessions);

        let out = service
            .send_scroll(Some("shell"), ScrollDirection::Up, 3)
            .await
            .expect("send_scroll");

        assert_eq!(out.amount, 3);
        let writes = sessions.writes();
        assert_eq!(writes.len(), 3);
        // Each event is centered: (cols/2, rows/2) = (50, 20).
        let expected = encode_scroll(ScrollDirection::Up, 50, 20);
        assert!(writes.iter().all(|w| *w == expected));
    }

    #[tokio::test]
    async fn send_scroll_rejects_amount_over_limit() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        let err = service
            .send_scroll(Some("shell"), ScrollDirection::Down, MAX_SCROLL_AMOUNT + 1)
            .await
            .expect_err("scroll over limit must error");

        assert!(err.message.contains("exceeds maximum"));
        assert!(sessions.writes().is_empty(), "nothing written on rejection");
    }

    #[tokio::test]
    async fn resize_rejects_zero_dimensions() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        assert!(service.resize(Some("s"), 0, 24).await.is_err());
        assert!(service.resize(Some("s"), 80, 0).await.is_err());
        assert!(sessions.resizes().is_empty(), "no resize on rejection");
    }

    #[tokio::test]
    async fn resize_forwards_dimensions_to_store() {
        let sessions = FakeSessions::new();
        let service = InputService::new(&sessions);

        service
            .resize(Some("shell"), 120, 40)
            .await
            .expect("resize");

        assert_eq!(sessions.resizes(), vec![(120, 40)]);
    }
}
