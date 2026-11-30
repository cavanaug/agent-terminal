//! Protocol types for CLI-daemon communication.

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::format::{RenderFeatures, RowRange};
use crate::snapshot::ScreenSnapshot;

/// Default render features for snapshots — all features enabled.
fn default_render_features() -> RenderFeatures {
    RenderFeatures::full()
}

/// Default TERM value for spawned processes.
fn default_term() -> String {
    "xterm-256color".to_string()
}

fn default_true() -> bool {
    true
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
    /// Kill a session if running and remove it.
    Close { session: Option<String> },
    /// Read the screen and render it.
    ///
    /// The daemon remembers the screen it returns (as structured rows) as the
    /// session's last snapshot — the baseline for [`Command::Diff`] — and,
    /// when `elements` is set, the element table for `click @eN`.
    Snapshot {
        session: Option<String>,
        #[serde(default)]
        format: SnapshotFormat,
        /// Which style data to include (text is always included).
        #[serde(default = "default_render_features")]
        render_features: RenderFeatures,
        /// Detect interactive elements.
        #[serde(default)]
        elements: bool,
        /// Only these rows (`--rows A:B`), in every format.
        #[serde(default)]
        rows: Option<RowRange>,
        /// Prefix text/ansi rows with their index (`-n`).
        #[serde(default)]
        line_numbers: bool,
        /// Emit the header line in text/ansi output.
        #[serde(default = "default_true")]
        header: bool,
        /// Also return the full (unfiltered, full-render) JSON snapshot, for
        /// `--save`.
        #[serde(default)]
        full: bool,
    },
    /// Read the screen and return it together with the session's last
    /// returned snapshot (the diff baseline). With `update_baseline` (the
    /// default) the current screen then becomes the baseline; without it
    /// (`diff --against FILE`) the baseline is left alone and `before` is
    /// not returned.
    Diff {
        session: Option<String>,
        #[serde(default = "default_true")]
        update_baseline: bool,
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum SnapshotFormat {
    /// Header line and plain text rows
    #[default]
    Text,
    /// Header line and rows with minimal ANSI styling
    Ansi,
    /// Structured JSON (schema 1)
    Json,
}

/// Scroll direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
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
    /// Snapshot result.
    Snapshot(SnapshotReply),
    /// Current screen and the previous diff baseline.
    DiffBase {
        /// The session's last returned snapshot, if any.
        before: Option<ScreenSnapshot>,
        /// The current screen (now the session's last snapshot).
        after: ScreenSnapshot,
    },
    /// Session created response.
    SessionCreated { session_id: String, name: String },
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

/// A rendered snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotReply {
    pub format: SnapshotFormat,
    /// Rendered `text` / `ansi` output (header + rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The `json` snapshot (filtered by `--rows` / `--render`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<ScreenSnapshot>,
    /// The full snapshot, when requested (for `--save`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<ScreenSnapshot>,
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
    fn spawn_command_serde_roundtrip() {
        let cmd = Command::Spawn {
            command: vec!["bash".to_string(), "-lc".to_string(), "pwd".to_string()],
            session_name: Some("editor".to_string()),
            cwd: Some("/tmp/project".to_string()),
            env: vec![("FOO".to_string(), "bar".to_string())],
            term: "xterm-256color".to_string(),
            colorterm: Some("truecolor".to_string()),
            cols: Some(120),
            rows: Some(40),
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(!json.contains("workspace"));
        let cmd2: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn snapshot_command_defaults() {
        let command: Command =
            serde_json::from_str(r#"{"action":"snapshot","session":null}"#).unwrap();
        assert_eq!(
            command,
            Command::Snapshot {
                session: None,
                format: SnapshotFormat::Text,
                render_features: RenderFeatures::full(),
                elements: false,
                rows: None,
                line_numbers: false,
                header: true,
                full: false,
            }
        );
    }

    #[test]
    fn snapshot_command_roundtrip_with_rows() {
        let cmd = Command::Snapshot {
            session: Some("s".into()),
            format: SnapshotFormat::Json,
            render_features: RenderFeatures::text_and_color(),
            elements: true,
            rows: Some(RowRange::parse("2:-1").unwrap()),
            line_numbers: true,
            header: false,
            full: true,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);
    }

    #[test]
    fn close_and_diff_actions() {
        let json = serde_json::to_string(&Command::Close {
            session: Some("a".into()),
        })
        .unwrap();
        assert_eq!(json, r#"{"action":"close","session":"a"}"#);
        let json = serde_json::to_string(&Command::Diff {
            session: None,
            update_baseline: true,
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"action":"diff","session":null,"update_baseline":true}"#
        );
        let old: Command = serde_json::from_str(r#"{"action":"diff","session":null}"#).unwrap();
        assert_eq!(
            old,
            Command::Diff {
                session: None,
                update_baseline: true
            }
        );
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
    }

    #[test]
    fn snapshot_format_serde() {
        assert_eq!(SnapshotFormat::default(), SnapshotFormat::Text);
        let json = serde_json::to_string(&SnapshotFormat::Json).unwrap();
        assert_eq!(json, "\"json\"");
        let fmt: SnapshotFormat = serde_json::from_str("\"ansi\"").unwrap();
        assert_eq!(fmt, SnapshotFormat::Ansi);
    }
}
