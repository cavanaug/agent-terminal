//! Protocol types for CLI-daemon communication.

use serde::{Deserialize, Serialize};

use crate::diff::{NoBaselineResult, SnapshotDiffResult};
use crate::error::ApiError;
use crate::format::RenderFeatures;
use crate::snapshot::ScreenState;

/// Default timeout for snapshot await_change/settle operations (30 seconds).
fn default_snapshot_timeout() -> u64 {
    30000
}

/// Default render features for snapshots — all features enabled.
fn default_render_features() -> RenderFeatures {
    RenderFeatures::full()
}

/// Default TERM value for spawned processes.
fn default_term() -> String {
    "xterm-256color".to_string()
}

/// Version of the CLI <-> daemon wire protocol. Bump on any incompatible
/// change to [`Request`], [`Command`] or [`Response`].
pub const PROTOCOL_VERSION: u32 = 1;

/// A request from CLI to daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Protocol version the client speaks. Missing (pre-versioning clients) = 0.
    #[serde(default)]
    pub v: u32,
    pub id: String,
    pub command: Command,
}

impl Request {
    /// Build a request for the current [`PROTOCOL_VERSION`].
    pub fn new(id: impl Into<String>, command: Command) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            command,
        }
    }
}

/// Commands the daemon can execute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    /// Handshake: ask the daemon for its protocol version and load.
    /// Always answered, whatever the request's `v`.
    Hello,
    /// Spawn a new PTY session.
    Spawn {
        command: Vec<String>,
        session_name: Option<String>,
        /// Absolute working directory for the spawned process.
        cwd: Option<String>,
        /// Complete environment for the child, resolved by the client
        /// (caller's env, or the `--clean-env` subset, plus `--env` overrides).
        /// `TERM`/`COLORTERM` come from `term`/`colorterm`; `AGENT_TERMINAL_*`
        /// variables are always removed. When `PATH` is absent the daemon's
        /// `PATH` is used so the command can still be resolved.
        #[serde(default)]
        env: Vec<(String, String)>,
        /// Optional explicit workspace root for the session.
        #[serde(default)]
        workspace: Option<String>,
        /// TERM environment variable value (e.g. "xterm-256color").
        #[serde(default = "default_term")]
        term: String,
        /// COLORTERM environment variable value, if any (e.g. "truecolor").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colorterm: Option<String>,
        /// Terminal columns. Defaults to 80 if not specified.
        #[serde(default)]
        cols: Option<u16>,
        /// Terminal rows. Defaults to 24 if not specified.
        #[serde(default)]
        rows: Option<u16>,
    },
    /// Kill a session.
    Kill { session: Option<String> },
    /// Get a snapshot of the terminal screen.
    ///
    /// Optionally block until the screen changes from a baseline hash and/or
    /// stabilizes for a specified duration.
    Snapshot {
        session: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
        format: Option<SnapshotFormat>,
        /// If set, block until content_hash differs from this value.
        #[serde(default)]
        await_change: Option<u64>,
        /// Wait for screen to be stable for this many ms before returning.
        #[serde(default)]
        settle_ms: u64,
        /// Timeout in ms for await_change/settle operations.
        #[serde(default = "default_snapshot_timeout")]
        timeout_ms: u64,
        /// Controls which data is included in the snapshot output.
        ///
        /// Serialized as a `RenderFeatures` object with boolean flags for
        /// `text`, `style`, and `color`, for example
        /// `{ "text": true, "style": true, "color": false }`.
        /// Default: all features enabled.
        #[serde(default = "default_render_features")]
        render_features: RenderFeatures,
    },
    /// Compare saved or explicit snapshots.
    DiffSnapshot {
        session: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default)]
        baseline: Option<String>,
        #[serde(default)]
        before: Option<String>,
        #[serde(default)]
        after: Option<String>,
    },
    /// Type text at cursor.
    Type {
        text: String,
        session: Option<String>,
    },
    /// Send a key, key combo, or key sequence.
    Key {
        key: String,
        #[serde(default)]
        delay_ms: u32,
        session: Option<String>,
    },
    /// Click at a specific row/column coordinate.
    Click {
        row: u16,
        col: u16,
        session: Option<String>,
    },
    /// Scroll the terminal.
    Scroll {
        direction: ScrollDirection,
        amount: u32,
        session: Option<String>,
    },
    /// List all active sessions.
    ListSessions,
    /// Resize the terminal.
    Resize {
        cols: u16,
        rows: u16,
        session: Option<String>,
    },
    /// Wait for text to appear.
    WaitFor {
        pattern: String,
        timeout_ms: Option<u64>,
        regex: Option<bool>,
        session: Option<String>,
    },
    /// Shutdown the daemon gracefully.
    Shutdown,
}

/// Snapshot output format.
///
/// Controls how snapshot data is encoded in the response.
///
/// | Format | Description | Best for |
/// |--------|-------------|----------|
/// | `ansi` | ANSI-escaped terminal text (default) | Human viewing in terminal |
/// | `json` | Structured JSON with `rows` array | LLM/agent consumption |
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotFormat {
    /// ANSI-escaped text output (default). Renders with color/style in a terminal.
    #[default]
    Ansi,
    /// Structured JSON with a `rows` array. Each row has text and optional style spans.
    /// Designed for LLM/agent consumption — use `--render` to control token budget.
    Json,
}

/// Scroll direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
}

/// A response from daemon to CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<ResponseData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Response {
    pub fn success(id: impl Into<String>, data: ResponseData) -> Self {
        Self {
            id: id.into(),
            success: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn error(id: impl Into<String>, error: ApiError) -> Self {
        Self {
            id: id.into(),
            success: false,
            data: None,
            error: Some(error),
        }
    }
}

/// Response payload variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseData {
    /// Handshake reply.
    Hello {
        /// Daemon's [`PROTOCOL_VERSION`].
        protocol: u32,
        /// Daemon's crate version.
        version: String,
        pid: u32,
        /// All sessions, including exited ones not yet removed.
        sessions: usize,
        /// Sessions whose process is still running.
        running: usize,
    },
    /// JSON screen state snapshot (`--format json`).
    ScreenState(ScreenState),
    /// ANSI text snapshot (`--format ansi`).
    Snapshot {
        format: SnapshotFormat,
        content: String,
    },
    /// Snapshot diff result.
    SnapshotDiff(SnapshotDiffResult),
    /// No baseline diff result.
    NoBaseline(NoBaselineResult),
    /// Session created response.
    SessionCreated { session_id: String, message: String },
    /// List of active sessions.
    Sessions { sessions: Vec<SessionInfo> },
    /// Wait-for result with match info.
    WaitForResult {
        found: bool,
        matched_text: Option<String>,
        elapsed_ms: u64,
    },
    /// Generic success message.
    Ok { message: String },
}

/// Whether a session's process is still running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatusKind {
    #[default]
    Running,
    Exited,
}

/// Information about a session (running, or exited and not yet removed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub name: Option<String>,
    pub command: Vec<String>,
    pub created_at: String,
    #[serde(default)]
    pub status: SessionStatusKind,
    /// Exit code when the process exited normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Signal name (e.g. `SIGTERM`) when the process was killed by a signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// RFC 3339 time the process exit was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_snapshot_command_serde_roundtrip() {
        let cmd = Command::DiffSnapshot {
            session: Some("editor".to_string()),
            workspace: Some("/tmp/workspace".to_string()),
            baseline: Some("/tmp/base.json".to_string()),
            before: None,
            after: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        let cmd2: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn spawn_command_serde_roundtrip_includes_workspace() {
        let cmd = Command::Spawn {
            command: vec!["bash".to_string(), "-lc".to_string(), "pwd".to_string()],
            session_name: Some("editor".to_string()),
            cwd: Some("/tmp/project".to_string()),
            env: vec![("FOO".to_string(), "bar".to_string())],
            workspace: Some("/tmp/workspace".to_string()),
            term: "xterm-256color".to_string(),
            colorterm: Some("truecolor".to_string()),
            cols: Some(120),
            rows: Some(40),
        };

        let json = serde_json::to_string(&cmd).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value.get("workspace"),
            Some(&serde_json::json!("/tmp/workspace"))
        );

        let cmd2: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn snapshot_command_defaults_workspace_to_none_when_missing() {
        let command: Command = serde_json::from_str(
            r#"{
                "action": "snapshot",
                "session": "default",
                "format": "json",
                "await_change": null,
                "settle_ms": 0,
                "timeout_ms": 30000
            }"#,
        )
        .expect("snapshot command should deserialize");

        match command {
            Command::Snapshot { workspace, .. } => {
                assert_eq!(workspace, None);
            }
            other => panic!("expected snapshot command, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_diff_response_serde_roundtrip() {
        let data = ResponseData::SnapshotDiff(crate::diff::SnapshotDiffResult {
            changed: true,
            content_hash_changed: true,
            before_snapshot: crate::diff::SnapshotRef {
                path: "/tmp/before.json".to_string(),
                session_id: Some("session-1".to_string()),
                session_name: Some("editor".to_string()),
                content_hash: Some(1),
                captured_at: "2026-05-25T00:00:00Z".to_string(),
            },
            after_snapshot: crate::diff::SnapshotRef {
                path: "/tmp/after.json".to_string(),
                session_id: Some("session-1".to_string()),
                session_name: Some("editor".to_string()),
                content_hash: Some(2),
                captured_at: "2026-05-25T00:01:00Z".to_string(),
            },
            summary: crate::diff::DiffSummary {
                rows_added: 1,
                rows_removed: 0,
                rows_changed: 1,
                elements_added: 0,
                elements_removed: 0,
                elements_changed: 0,
            },
            row_changes: vec![crate::diff::RowChange {
                row: 4,
                before: Some("old".to_string()),
                after: Some("new".to_string()),
            }],
            element_changes: vec![],
        });

        let json = serde_json::to_string(&data).unwrap();
        let decoded: ResponseData = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn no_baseline_response_serde_roundtrip() {
        let data = ResponseData::NoBaseline(crate::diff::NoBaselineResult {
            reason: "no saved baseline snapshot available".to_string(),
            saved_snapshot: crate::diff::SnapshotRef {
                path: "/tmp/current.json".to_string(),
                session_id: Some("session-1".to_string()),
                session_name: Some("editor".to_string()),
                content_hash: Some(2),
                captured_at: "2026-05-25T00:01:00Z".to_string(),
            },
        });

        let json = serde_json::to_string(&data).unwrap();
        let decoded: ResponseData = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn snapshot_defaults_render_features_to_full_when_field_missing() {
        let command: Command = serde_json::from_str(
            r#"{
                "action": "snapshot",
                "session": "default",
                "workspace": null,
                "format": "json",
                "await_change": null,
                "settle_ms": 0,
                "timeout_ms": 30000
            }"#,
        )
        .expect("snapshot command should deserialize");

        match command {
            Command::Snapshot {
                render_features, ..
            } => {
                assert_eq!(render_features, RenderFeatures::full());
            }
            other => panic!("expected snapshot command, got {other:?}"),
        }
    }

    #[test]
    fn request_new_stamps_protocol_version() {
        let request = Request::new("1", Command::Hello);
        assert_eq!(request.v, PROTOCOL_VERSION);
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(json, r#"{"v":1,"id":"1","command":{"action":"hello"}}"#);
    }

    #[test]
    fn request_without_version_deserializes_as_v0() {
        let request: Request =
            serde_json::from_str(r#"{"id":"1","command":{"action":"list_sessions"}}"#).unwrap();
        assert_eq!(request.v, 0);
    }

    #[test]
    fn hello_response_serde_roundtrip() {
        let data = ResponseData::Hello {
            protocol: PROTOCOL_VERSION,
            version: "1.2.3".to_string(),
            pid: 42,
            sessions: 3,
            running: 2,
        };
        let json = serde_json::to_string(&data).unwrap();
        assert!(json.contains(r#""type":"hello""#));
        let decoded: ResponseData = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn spawn_env_defaults_to_empty() {
        let command: Command = serde_json::from_str(
            r#"{"action":"spawn","command":["sh"],"session_name":null,"cwd":null}"#,
        )
        .unwrap();
        match command {
            Command::Spawn { env, .. } => assert!(env.is_empty()),
            other => panic!("expected spawn, got {other:?}"),
        }
    }

    #[test]
    fn session_info_reports_exit_status() {
        let info: SessionInfo = serde_json::from_str(
            r#"{"id":"a","name":"x","command":["sh"],"created_at":"t","status":"exited","exit_code":3}"#,
        )
        .unwrap();
        assert_eq!(info.status, SessionStatusKind::Exited);
        assert_eq!(info.exit_code, Some(3));

        let legacy: SessionInfo =
            serde_json::from_str(r#"{"id":"a","name":null,"command":[],"created_at":"t"}"#)
                .unwrap();
        assert_eq!(legacy.status, SessionStatusKind::Running);
    }

    #[test]
    fn snapshot_format_default_is_ansi() {
        assert_eq!(SnapshotFormat::default(), SnapshotFormat::Ansi);
    }

    #[test]
    fn snapshot_format_serde_roundtrip() {
        let json = serde_json::to_string(&SnapshotFormat::Json).unwrap();
        assert_eq!(json, "\"json\"");
        let fmt: SnapshotFormat = serde_json::from_str("\"ansi\"").unwrap();
        assert_eq!(fmt, SnapshotFormat::Ansi);
    }

    #[test]
    fn render_features_serde_roundtrip_in_command() {
        let cmd = Command::Snapshot {
            session: None,
            workspace: None,
            format: Some(SnapshotFormat::Json),
            await_change: None,
            settle_ms: 0,
            timeout_ms: 30000,
            render_features: RenderFeatures::text_and_color(),
        };
        let json = serde_json::to_string(&cmd).unwrap();
        let cmd2: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }
}
