//! Protocol types for CLI-daemon communication.

use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::format::{RenderFeatures, RowRange};
use crate::keys::{parse_notation, parse_press_args, Key, PasteMode};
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
pub const PROTOCOL_VERSION: u32 = 2;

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
    /// Send input (`send` / `type` / `press`), then observe the result.
    Send {
        session: Option<String>,
        payload: SendPayload,
        /// Delay between inputs (`send`) or keys (`press`), in ms (max 10000).
        #[serde(default)]
        delay_ms: u32,
        #[serde(default)]
        observe: Observe,
    },
    /// Click a cell, an element ref or on-screen text, then observe.
    Click {
        session: Option<String>,
        target: ClickTarget,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
        #[serde(default)]
        observe: Observe,
    },
    /// Scroll (mouse wheel, or arrows on the alternate screen), then observe.
    Scroll {
        session: Option<String>,
        direction: ScrollDirection,
        amount: u32,
        #[serde(default)]
        observe: Observe,
    },
    /// List all active sessions.
    ListSessions,
    /// Resize the terminal, then observe.
    Resize {
        cols: u16,
        rows: u16,
        session: Option<String>,
        #[serde(default)]
        observe: Observe,
    },
    /// Wait for a screen condition or the process exit.
    Wait {
        session: Option<String>,
        #[serde(default)]
        condition: WaitCondition,
        /// Total budget (default [`DEFAULT_TIMEOUT_MS`]).
        #[serde(default)]
        timeout_ms: Option<u64>,
        /// Also return a snapshot in this format.
        #[serde(default)]
        snapshot: Option<SnapshotFormat>,
    },
    /// Shutdown the daemon gracefully.
    Shutdown,
}

/// Default budget for `wait` and the observe flags, in ms.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Largest `--delay`, in ms.
pub const MAX_DELAY_MS: u32 = 10_000;

/// Largest number of keys one `press` may send (after `--repeat`).
pub const MAX_PRESS_KEYS: usize = 256;

/// Largest encoded input one `send` / `type` may write.
pub const MAX_INPUT_BYTES: usize = 64 * 1024;

/// Largest `scroll` amount.
pub const MAX_SCROLL_AMOUNT: u32 = 1000;

fn one() -> u32 {
    1
}

/// What `send` / `type` / `press` deliver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SendPayload {
    /// Vim key notation (`send`), e.g. `ihello<Esc>:wq<CR>`.
    Notation { text: String },
    /// Literal text (`type`).
    Text {
        text: String,
        #[serde(default)]
        paste: PasteMode,
    },
    /// Key tokens (`press`); each element is split on whitespace. The whole
    /// list is sent `repeat` times.
    Keys {
        keys: Vec<String>,
        #[serde(default = "one")]
        repeat: u32,
    },
}

impl SendPayload {
    /// Parse a payload without encoding it: catches unknown keys and bad
    /// limits before any daemon round trip.
    pub fn check(&self, delay_ms: u32) -> Result<(), ApiError> {
        if delay_ms > MAX_DELAY_MS {
            return Err(ApiError::invalid_input_with_suggestion(
                format!("--delay {delay_ms} exceeds the maximum of {MAX_DELAY_MS} ms"),
                "Use a smaller delay, or several commands",
            ));
        }
        match self {
            SendPayload::Notation { text } => {
                parse_notation(text)?;
            }
            SendPayload::Text { .. } => {}
            SendPayload::Keys { .. } => {
                self.keys()?;
            }
        }
        Ok(())
    }

    /// The keys of a [`SendPayload::Keys`] payload, repeated and checked
    /// against [`MAX_PRESS_KEYS`]. Empty for other payloads.
    pub fn keys(&self) -> Result<Vec<Key>, ApiError> {
        let SendPayload::Keys { keys, repeat } = self else {
            return Ok(Vec::new());
        };
        if *repeat == 0 {
            return Err(ApiError::invalid_input_with_suggestion(
                "--repeat must be at least 1",
                "e.g. 'press Down --repeat 3'",
            ));
        }
        let once = parse_press_args(keys)?;
        let total = once.len().saturating_mul(*repeat as usize);
        if total > MAX_PRESS_KEYS {
            return Err(ApiError::invalid_input_with_suggestion(
                format!("press would send {total} keys; the maximum is {MAX_PRESS_KEYS}"),
                "Split the keys over several commands",
            ));
        }
        Ok(once.iter().copied().cycle().take(total).collect())
    }
}

/// Act-and-observe flags: after the input is sent, wait for a condition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observe {
    /// Wait until this text appears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// Wait until this regex matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_regex: Option<String>,
    /// Wait until the screen hash differs from the pre-input hash.
    #[serde(default)]
    pub until_change: bool,
    /// Then wait until the screen has been unchanged for this long (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_ms: Option<u64>,
    /// Total budget for waiting (default [`DEFAULT_TIMEOUT_MS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Return a snapshot in this format after waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotFormat>,
}

impl Observe {
    /// True when the command has to wait after sending.
    pub fn waits(&self) -> bool {
        self.until.is_some()
            || self.until_regex.is_some()
            || self.until_change
            || self.settle_ms.is_some()
    }

    /// The waiting budget in ms.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)
    }

    /// At most one of `--until`, `--until-regex`, `--until-change`.
    pub fn validate(&self) -> Result<(), ApiError> {
        let primaries = usize::from(self.until.is_some())
            + usize::from(self.until_regex.is_some())
            + usize::from(self.until_change);
        if primaries > 1 {
            return Err(ApiError::invalid_input_with_suggestion(
                "--until, --until-regex and --until-change are mutually exclusive",
                "Pick one condition; add --settle MS to also wait for quiet",
            ));
        }
        if self.until.as_deref() == Some("") {
            return Err(ApiError::invalid_input("--until needs non-empty text"));
        }
        Ok(())
    }
}

/// What `wait` waits for. Exactly one primary condition (`text`, `regex`,
/// `change`, `exit`), or none when `stable_ms` is given alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitCondition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// Wait until `text` / `regex` is absent instead.
    #[serde(default)]
    pub gone: bool,
    /// Wait until the screen hash differs from `change_from`, else from the
    /// session's last pre-input hash, else from the current hash.
    #[serde(default)]
    pub change: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_from: Option<String>,
    /// Then (or alone) wait until the screen is unchanged for this long (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_ms: Option<u64>,
    /// Wait for the process to exit.
    #[serde(default)]
    pub exit: bool,
}

impl WaitCondition {
    /// Enforce the combination rules (`INVALID_INPUT`).
    pub fn validate(&self) -> Result<(), ApiError> {
        let primaries = usize::from(self.text.is_some())
            + usize::from(self.regex.is_some())
            + usize::from(self.change)
            + usize::from(self.exit);
        let usage = "Use one of: wait TEXT | wait -r RE | wait --change [HASH] | wait --exit | wait --stable MS";
        if primaries > 1 {
            return Err(ApiError::invalid_input_with_suggestion(
                "wait takes exactly one of TEXT, --regex, --change, --exit",
                usage,
            ));
        }
        if primaries == 0 && self.stable_ms.is_none() {
            return Err(ApiError::invalid_input_with_suggestion(
                "wait needs a condition",
                usage,
            ));
        }
        if self.gone && self.text.is_none() && self.regex.is_none() {
            return Err(ApiError::invalid_input_with_suggestion(
                "--gone needs TEXT or --regex",
                "e.g. 'wait --gone Loading'",
            ));
        }
        if self.text.as_deref() == Some("") {
            return Err(ApiError::invalid_input("wait needs non-empty TEXT"));
        }
        if let Some(hash) = &self.change_from {
            if !is_screen_hash(hash) {
                return Err(ApiError::invalid_input_with_suggestion(
                    format!("'{hash}' is not a screen hash (16 hex characters)"),
                    "Take the hash from a snapshot header or 'data.hash', or use plain --change",
                ));
            }
        }
        Ok(())
    }
}

/// 16 hex characters, as produced by `screen_hash` (which uses lowercase).
pub fn is_screen_hash(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What `click` targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClickTarget {
    /// A cell (0-based).
    Cell { row: u16, col: u16 },
    /// An element ref from the last `snapshot --elements` (`@e3`).
    Ref { reference: String },
    /// The centre of the `nth` (1-based) occurrence of literal text.
    Text { text: String, nth: u32 },
}

/// Mouse button for `click`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Middle,
    Right,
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
    /// Result of an input command's observation or of `wait`.
    Observed(ObserveReply),
    /// Generic success message.
    Ok { message: String },
}

/// What an input command observed after sending, or what `wait` saw.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObserveReply {
    /// The text that matched `--until` / `--until-regex` / `wait TEXT|-r`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    /// Time spent waiting, in ms.
    pub elapsed_ms: u64,
    /// Screen hash at the end.
    pub hash: String,
    /// Exit code, for `wait --exit` (`None` when killed by a signal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Signal name, for `wait --exit` when the process was killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// Snapshot requested with `--snapshot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotReply>,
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
        assert_eq!(json, r#"{"v":2,"id":"1","command":{"action":"hello"}}"#);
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
    fn send_command_roundtrip_and_defaults() {
        let cmd = Command::Send {
            session: Some("s".into()),
            payload: SendPayload::Text {
                text: "a\nb".into(),
                paste: PasteMode::Never,
            },
            delay_ms: 0,
            observe: Observe {
                until: Some("$ ".into()),
                settle_ms: Some(100),
                snapshot: Some(SnapshotFormat::Json),
                ..Observe::default()
            },
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), cmd);

        let minimal: Command = serde_json::from_str(
            r#"{"action":"send","session":null,"payload":{"kind":"keys","keys":["Tab"]}}"#,
        )
        .unwrap();
        assert_eq!(
            minimal,
            Command::Send {
                session: None,
                payload: SendPayload::Keys {
                    keys: vec!["Tab".into()],
                    repeat: 1
                },
                delay_ms: 0,
                observe: Observe::default(),
            }
        );
    }

    #[test]
    fn payload_check_catches_bad_keys_and_limits() {
        let notation = |t: &str| SendPayload::Notation { text: t.into() };
        assert!(notation("echo hi<CR>").check(0).is_ok());
        assert_eq!(
            notation("<Foo>").check(0).unwrap_err().code,
            crate::error::ErrorCode::UnknownKey
        );
        assert_eq!(
            notation("x").check(MAX_DELAY_MS + 1).unwrap_err().code,
            crate::error::ErrorCode::InvalidInput
        );
        let keys = |k: &[&str], repeat| SendPayload::Keys {
            keys: k.iter().map(|s| s.to_string()).collect(),
            repeat,
        };
        assert_eq!(keys(&["Down"], 3).keys().unwrap().len(), 3);
        assert_eq!(
            keys(&["Tab", "Enter"], 2).keys().unwrap(),
            keys(&["Tab", "Enter", "Tab", "Enter"], 1).keys().unwrap()
        );
        assert!(keys(&["Tab Enter"], 1).keys().is_err());
        assert!(keys(&["a"], 256).keys().is_ok());
        assert!(keys(&["a"], 257).keys().is_err());
        assert!(keys(&["a"], 0).keys().is_err());
        assert_eq!(
            keys(&["Ctrl+x"], 1).check(0).unwrap_err().code,
            crate::error::ErrorCode::InvalidInput
        );
    }

    #[test]
    fn observe_flags() {
        assert!(!Observe::default().waits());
        assert_eq!(Observe::default().timeout_ms(), DEFAULT_TIMEOUT_MS);
        let settle = Observe {
            settle_ms: Some(1),
            ..Observe::default()
        };
        assert!(settle.waits());
        let both = Observe {
            until: Some("x".into()),
            until_change: true,
            ..Observe::default()
        };
        assert!(both.validate().is_err());
        assert!(settle.validate().is_ok());
    }

    #[test]
    fn wait_condition_validation() {
        let ok = |c: WaitCondition| c.validate().is_ok();
        let text = WaitCondition {
            text: Some("x".into()),
            ..Default::default()
        };
        assert!(ok(text.clone()));
        assert!(ok(WaitCondition {
            gone: true,
            stable_ms: Some(5),
            ..text.clone()
        }));
        assert!(ok(WaitCondition {
            stable_ms: Some(5),
            ..Default::default()
        }));
        assert!(ok(WaitCondition {
            exit: true,
            ..Default::default()
        }));
        assert!(ok(WaitCondition {
            change: true,
            change_from: Some("0123456789abcdef".into()),
            ..Default::default()
        }));
        assert!(!ok(WaitCondition::default()));
        assert!(!ok(WaitCondition {
            exit: true,
            ..text.clone()
        }));
        assert!(!ok(WaitCondition {
            regex: Some("a".into()),
            ..text
        }));
        assert!(!ok(WaitCondition {
            gone: true,
            exit: true,
            ..Default::default()
        }));
        assert!(!ok(WaitCondition {
            change: true,
            change_from: Some("nothex".into()),
            ..Default::default()
        }));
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
