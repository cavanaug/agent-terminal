//! AI-friendly error types with suggestions.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::keys::KeyError;
use crate::mouse::MouseError;

/// Error codes for protocol responses.
///
/// Serialized in `SCREAMING_SNAKE_CASE`; each maps to a process exit code
/// ([`ErrorCode::exit_code`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidInput,
    UnknownKey,
    UnsupportedKey,
    SessionNotFound,
    NoSession,
    AmbiguousSession,
    DuplicateSession,
    StaleRef,
    NotFound,
    Timeout,
    SessionExited,
    DaemonUnavailable,
    ProtocolMismatch,
    MouseNotEnabled,
    NotSupported,
    SpawnFailed,
    WriteFailed,
    Internal,
}

impl ErrorCode {
    /// Every code, in exit-code order (for tests and docs).
    pub const ALL: [ErrorCode; 18] = [
        ErrorCode::InvalidInput,
        ErrorCode::UnknownKey,
        ErrorCode::UnsupportedKey,
        ErrorCode::SessionNotFound,
        ErrorCode::NoSession,
        ErrorCode::AmbiguousSession,
        ErrorCode::DuplicateSession,
        ErrorCode::StaleRef,
        ErrorCode::NotFound,
        ErrorCode::Timeout,
        ErrorCode::SessionExited,
        ErrorCode::DaemonUnavailable,
        ErrorCode::ProtocolMismatch,
        ErrorCode::MouseNotEnabled,
        ErrorCode::NotSupported,
        ErrorCode::SpawnFailed,
        ErrorCode::WriteFailed,
        ErrorCode::Internal,
    ];

    /// The wire / display name, e.g. `SESSION_NOT_FOUND`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidInput => "INVALID_INPUT",
            ErrorCode::UnknownKey => "UNKNOWN_KEY",
            ErrorCode::UnsupportedKey => "UNSUPPORTED_KEY",
            ErrorCode::SessionNotFound => "SESSION_NOT_FOUND",
            ErrorCode::NoSession => "NO_SESSION",
            ErrorCode::AmbiguousSession => "AMBIGUOUS_SESSION",
            ErrorCode::DuplicateSession => "DUPLICATE_SESSION",
            ErrorCode::StaleRef => "STALE_REF",
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::Timeout => "TIMEOUT",
            ErrorCode::SessionExited => "SESSION_EXITED",
            ErrorCode::DaemonUnavailable => "DAEMON_UNAVAILABLE",
            ErrorCode::ProtocolMismatch => "PROTOCOL_MISMATCH",
            ErrorCode::MouseNotEnabled => "MOUSE_NOT_ENABLED",
            ErrorCode::NotSupported => "NOT_SUPPORTED",
            ErrorCode::SpawnFailed => "SPAWN_FAILED",
            ErrorCode::WriteFailed => "WRITE_FAILED",
            ErrorCode::Internal => "INTERNAL",
        }
    }

    /// Process exit code for this error.
    ///
    /// | code | exit |
    /// |---|---|
    /// | INVALID_INPUT, UNKNOWN_KEY, UNSUPPORTED_KEY | 2 |
    /// | SESSION_NOT_FOUND, NO_SESSION, AMBIGUOUS_SESSION, DUPLICATE_SESSION, STALE_REF, NOT_FOUND | 3 |
    /// | TIMEOUT | 4 |
    /// | SESSION_EXITED | 5 |
    /// | DAEMON_UNAVAILABLE, PROTOCOL_MISMATCH | 6 |
    /// | MOUSE_NOT_ENABLED, NOT_SUPPORTED | 7 |
    /// | SPAWN_FAILED, WRITE_FAILED, INTERNAL | 1 |
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidInput | ErrorCode::UnknownKey | ErrorCode::UnsupportedKey => 2,
            ErrorCode::SessionNotFound
            | ErrorCode::NoSession
            | ErrorCode::AmbiguousSession
            | ErrorCode::DuplicateSession
            | ErrorCode::StaleRef
            | ErrorCode::NotFound => 3,
            ErrorCode::Timeout => 4,
            ErrorCode::SessionExited => 5,
            ErrorCode::DaemonUnavailable | ErrorCode::ProtocolMismatch => 6,
            ErrorCode::MouseNotEnabled | ErrorCode::NotSupported => 7,
            ErrorCode::SpawnFailed | ErrorCode::WriteFailed | ErrorCode::Internal => 1,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error response with AI-friendly context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub suggestion: Option<String>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)?;
        if let Some(suggestion) = &self.suggestion {
            write!(f, " (hint: {})", suggestion)?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// An error with an explicit code, message and optional hint.
    pub fn new(code: ErrorCode, message: impl Into<String>, hint: Option<String>) -> Self {
        Self {
            code,
            message: message.into(),
            suggestion: hint,
        }
    }

    /// Process exit code for this error (see [`ErrorCode::exit_code`]).
    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn session_not_found(session_id: &str) -> Self {
        Self {
            code: ErrorCode::SessionNotFound,
            message: format!("Session '{}' not found", session_id),
            suggestion: Some("Run 'agent-terminal ls' to see available sessions".into()),
        }
    }

    /// No session was named and none exists.
    pub fn no_session() -> Self {
        Self {
            code: ErrorCode::NoSession,
            message: "No sessions exist".to_string(),
            suggestion: Some("Start one with 'agent-terminal spawn -- <command>'".into()),
        }
    }

    /// No session was named, there is no `default` session and several exist.
    pub fn ambiguous_session(names: &[String]) -> Self {
        Self {
            code: ErrorCode::AmbiguousSession,
            message: format!(
                "Several sessions exist and none is named 'default': {}",
                names.join(", ")
            ),
            suggestion: Some("Pick one with -s NAME (or set AGENT_TERMINAL_SESSION)".into()),
        }
    }

    /// The requested session name is already held by a session.
    pub fn duplicate_session(name: &str, holder_exited: bool) -> Self {
        let suggestion = if holder_exited {
            format!(
                "The '{name}' session has exited but still holds its name; run 'agent-terminal close {name}' first, or choose another --name"
            )
        } else {
            format!(
                "Choose a different --name, or close the existing session with 'agent-terminal close {name}'"
            )
        };
        Self {
            code: ErrorCode::DuplicateSession,
            message: format!("Session name '{}' is already in use", name),
            suggestion: Some(suggestion),
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidInput,
            message: message.into(),
            suggestion: Some("Check the command syntax and try again".into()),
        }
    }

    /// Create an invalid input error with a custom suggestion.
    pub fn invalid_input_with_suggestion(
        message: impl Into<String>,
        suggestion: impl Into<String>,
    ) -> Self {
        Self {
            code: ErrorCode::InvalidInput,
            message: message.into(),
            suggestion: Some(suggestion.into()),
        }
    }

    /// Something that was looked up (text on screen, a file, a skill) does
    /// not exist.
    pub fn not_found(message: impl Into<String>, suggestion: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::NotFound,
            message: message.into(),
            suggestion: Some(suggestion.into()),
        }
    }

    /// An element ref (`@eN`) cannot be resolved: there is no element table
    /// (`have_table == false`) or the ref is not in it.
    pub fn stale_ref(reference: &str, have_table: bool) -> Self {
        let message = if have_table {
            format!("Element ref '{reference}' is not in the last element table")
        } else {
            format!("Element ref '{reference}' cannot be resolved: no element table yet")
        };
        Self {
            code: ErrorCode::StaleRef,
            message,
            suggestion: Some("take a new `snapshot --elements`".into()),
        }
    }

    /// Create an error when the session limit is reached.
    pub fn session_limit_reached(max: usize) -> Self {
        Self {
            code: ErrorCode::SpawnFailed,
            message: format!("Maximum session limit ({}) reached", max),
            suggestion: Some(
                "Close an existing session with 'agent-terminal close NAME' before creating a new one"
                    .into(),
            ),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Internal,
            message: message.into(),
            suggestion: Some("This is an internal error. Please report it if it persists.".into()),
        }
    }

    /// Create a spawn failed error with context about what went wrong.
    pub fn spawn_failed(command: &[String], error: &str) -> Self {
        let cmd_str = if command.is_empty() {
            "(empty command)".to_string()
        } else {
            command.join(" ")
        };
        Self {
            code: ErrorCode::SpawnFailed,
            message: format!("Failed to spawn '{}': {}", cmd_str, error),
            suggestion: Some(format!(
                "Verify '{}' exists in your PATH and is executable. Try running it directly in your terminal first.",
                command.first().map_or("the command", |s| s.as_str())
            )),
        }
    }

    /// An operation did not complete within its time budget.
    pub fn timeout(message: impl Into<String>, suggestion: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Timeout,
            message: message.into(),
            suggestion: Some(suggestion.into()),
        }
    }

    /// The session's process has exited; the operation needs a running process.
    pub fn session_exited(session: &str, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let message = if detail.is_empty() {
            format!("Session '{}' has exited", session)
        } else {
            format!("Session '{}' has exited: {}", session, detail)
        };
        Self {
            code: ErrorCode::SessionExited,
            message,
            suggestion: Some(
                "The final screen can still be read with 'agent-terminal snapshot'; spawn a new session to continue"
                    .into(),
            ),
        }
    }

    /// The daemon could not be reached or started.
    pub fn daemon_unavailable(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::DaemonUnavailable,
            message: message.into(),
            suggestion: Some(
                "Run 'agent-terminal daemon --foreground' to see why the daemon cannot start"
                    .into(),
            ),
        }
    }

    /// The running daemon speaks a different protocol version.
    pub fn protocol_mismatch(client: u32, daemon: u32, running_sessions: usize) -> Self {
        Self {
            code: ErrorCode::ProtocolMismatch,
            message: format!(
                "Daemon protocol version {} does not match client version {} and it has {} running session(s)",
                daemon, client, running_sessions
            ),
            suggestion: Some(format!(
                "run 'agent-terminal stop' (kills {} sessions)",
                running_sessions
            )),
        }
    }

    /// Create an error for PTY write failures.
    pub fn write_failed(error: &str) -> Self {
        Self {
            code: ErrorCode::WriteFailed,
            message: format!("Failed to write to terminal: {}", error),
            suggestion: Some(
                "The terminal session may have exited. Run 'agent-terminal ls' to check.".into(),
            ),
        }
    }

    /// The program cannot take this input (e.g. `scroll` with neither mouse
    /// reporting nor the alternate screen).
    pub fn not_supported(message: impl Into<String>, suggestion: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::NotSupported,
            message: message.into(),
            suggestion: Some(suggestion.into()),
        }
    }
}

impl From<KeyError> for ApiError {
    fn from(error: KeyError) -> Self {
        let code = match error {
            KeyError::UnknownKey { .. } => ErrorCode::UnknownKey,
            KeyError::UnsupportedCombination { .. } => ErrorCode::UnsupportedKey,
            KeyError::InvalidToken { .. } | KeyError::Empty => ErrorCode::InvalidInput,
        };
        let message = error.to_string();
        Self::new(code, message, error.hint())
    }
}

impl From<MouseError> for ApiError {
    fn from(error: MouseError) -> Self {
        let code = match error {
            MouseError::NotEnabled => ErrorCode::MouseNotEnabled,
            MouseError::OutOfRange { .. } => ErrorCode::InvalidInput,
            MouseError::UnsupportedModifier { .. } => ErrorCode::UnsupportedKey,
        };
        let message = match error {
            MouseError::NotEnabled => "The program has not enabled mouse reporting".to_string(),
            ref other => other.to_string(),
        };
        Self::new(code, message, error.hint())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_serializes_as_its_display_name() {
        for code in ErrorCode::ALL {
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(json, format!("\"{}\"", code.as_str()));
            assert_eq!(code.to_string(), code.as_str());
            let back: ErrorCode = serde_json::from_str(&json).unwrap();
            assert_eq!(back, code);
        }
    }

    #[test]
    fn exit_codes_follow_the_spec_table() {
        let expect = |code: ErrorCode| match code.as_str() {
            "INVALID_INPUT" | "UNKNOWN_KEY" | "UNSUPPORTED_KEY" => 2,
            "SESSION_NOT_FOUND" | "NO_SESSION" | "AMBIGUOUS_SESSION" | "DUPLICATE_SESSION"
            | "STALE_REF" | "NOT_FOUND" => 3,
            "TIMEOUT" => 4,
            "SESSION_EXITED" => 5,
            "DAEMON_UNAVAILABLE" | "PROTOCOL_MISMATCH" => 6,
            "MOUSE_NOT_ENABLED" | "NOT_SUPPORTED" => 7,
            "SPAWN_FAILED" | "WRITE_FAILED" | "INTERNAL" => 1,
            other => panic!("unmapped {other}"),
        };
        for code in ErrorCode::ALL {
            assert_eq!(code.exit_code(), expect(code), "{code}");
        }
    }

    #[test]
    fn constructors_carry_codes_and_hints() {
        let cases = [
            (ApiError::session_not_found("x"), ErrorCode::SessionNotFound),
            (ApiError::no_session(), ErrorCode::NoSession),
            (
                ApiError::ambiguous_session(&["a".into(), "b".into()]),
                ErrorCode::AmbiguousSession,
            ),
            (
                ApiError::duplicate_session("a", true),
                ErrorCode::DuplicateSession,
            ),
            (ApiError::session_limit_reached(4), ErrorCode::SpawnFailed),
            (ApiError::spawn_failed(&[], "x"), ErrorCode::SpawnFailed),
            (ApiError::write_failed("x"), ErrorCode::WriteFailed),
            (ApiError::internal("x"), ErrorCode::Internal),
            (ApiError::not_found("x", "y"), ErrorCode::NotFound),
            (ApiError::stale_ref("@e1", false), ErrorCode::StaleRef),
            (ApiError::timeout("t", "h"), ErrorCode::Timeout),
            (
                ApiError::session_exited("s", "exit 0"),
                ErrorCode::SessionExited,
            ),
            (
                ApiError::daemon_unavailable("d"),
                ErrorCode::DaemonUnavailable,
            ),
            (
                ApiError::protocol_mismatch(1, 0, 2),
                ErrorCode::ProtocolMismatch,
            ),
        ];
        for (err, code) in cases {
            assert_eq!(err.code, code);
            assert!(err.suggestion.is_some(), "{code} needs a hint");
        }
    }

    #[test]
    fn ambiguous_session_lists_names() {
        let err = ApiError::ambiguous_session(&["s1".into(), "web".into()]);
        assert!(err.message.contains("s1, web"), "{}", err.message);
    }

    #[test]
    fn duplicate_session_hint_mentions_close_for_exited_holder() {
        let err = ApiError::duplicate_session("app", true);
        assert!(err.suggestion.unwrap().contains("agent-terminal close app"));
    }

    #[test]
    fn test_protocol_mismatch_hint_counts_sessions() {
        let err = ApiError::protocol_mismatch(1, 0, 3);
        assert_eq!(
            err.suggestion.as_deref(),
            Some("run 'agent-terminal stop' (kills 3 sessions)")
        );
    }

    #[test]
    fn test_display_format_with_suggestion() {
        let err = ApiError::session_not_found("abc");
        let display = format!("{}", err);
        assert!(display.contains("[SESSION_NOT_FOUND]"));
        assert!(display.contains("abc"));
        assert!(display.contains("(hint:"));
    }

    #[test]
    fn key_and_mouse_errors_map_to_codes() {
        let unknown: ApiError = KeyError::UnknownKey {
            token: "<Foo>".into(),
            suggestion: None,
        }
        .into();
        assert_eq!(unknown.code, ErrorCode::UnknownKey);
        assert!(unknown.suggestion.unwrap().contains("<lt>"));
        let unsupported: ApiError = KeyError::UnsupportedCombination {
            key: "<C-S-c>".into(),
            reason: "r".into(),
        }
        .into();
        assert_eq!(unsupported.code, ErrorCode::UnsupportedKey);
        let invalid: ApiError = KeyError::InvalidToken {
            token: "Hyper+x".into(),
            reason: "r".into(),
        }
        .into();
        assert_eq!(invalid.code, ErrorCode::InvalidInput);
        let mouse: ApiError = MouseError::NotEnabled.into();
        assert_eq!(mouse.code, ErrorCode::MouseNotEnabled);
        assert_eq!(mouse.exit_code(), 7);
        assert!(mouse.suggestion.is_some());
        let none = ApiError::not_supported("m", "h");
        assert_eq!(none.exit_code(), 7);
    }

    #[test]
    fn test_json_roundtrip() {
        let json =
            r#"{"code":"SESSION_NOT_FOUND","message":"Session 'x' not found","suggestion":"hint"}"#;
        let err: ApiError = serde_json::from_str(json).unwrap();
        assert_eq!(err.code, ErrorCode::SessionNotFound);
        assert_eq!(err.suggestion, Some("hint".to_string()));
    }
}
