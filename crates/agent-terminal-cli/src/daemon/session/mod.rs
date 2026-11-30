//! Sessions: one PTY child process plus the actor threads that keep its
//! terminal emulator current, and the manager that owns them.
//!
//! Each session runs three plain threads (never tokio workers):
//! - **reader**: continuously reads the PTY master, feeds vt100 and the
//!   [`TerminalScanner`], answers terminal queries, and bumps the change
//!   generation. Nothing sits between the PTY and the emulator, so a child is
//!   never stalled by an idle client.
//! - **writer**: owns the PTY writer; serialises client input and query
//!   replies so the reader never blocks on a full input buffer.
//! - **waiter**: `waitpid`s the child (reaping it) and marks the session
//!   [`SessionStatus::Exited`] once the reader has drained the final output.
//!
//! The screen lives in a `std::sync::Mutex` that is never held across an
//! `.await`. The session map holds `Arc<Session>` behind a lock that is held
//! only long enough to clone an `Arc` out.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use portable_pty::MasterPty;
use tokio::sync::{oneshot, watch};

use agent_terminal_core::elements::classify::{detect, ClassifyContext};
use agent_terminal_core::elements::grid::{find_text, TextMatch};
use agent_terminal_core::elements::segment::Cluster;
use agent_terminal_core::elements::Element;
use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::{build_rows, segment_grid, RenderFeatures};
use agent_terminal_core::protocol::{SessionInfo, SessionStatusKind};
use agent_terminal_core::snapshot::{screen_hash_u64, CursorState, RowEntry, ScreenSnapshot};

use crate::daemon::charset::CharsetTranslator;
use crate::daemon::modes::TerminalModes;
use crate::daemon::pty::{self, SpawnedPty, TermSize};
use crate::daemon::query::TerminalScanner;
use crate::daemon::terminal::TerminalEmulator;

mod actor;
mod lifecycle;
mod manager;
#[cfg(test)]
mod tests;

use actor::{lock, reader_loop, spawn_thread, writer_loop, Screen, Shared, WriteJob};
use lifecycle::waiter_loop;
pub use lifecycle::SessionStatus;
pub use manager::SessionManager;

/// Safety tick for event-driven waits: conditions are re-checked at least this
/// often even without a change notification.
pub const SAFETY_TICK: Duration = Duration::from_millis(250);

/// How long a client input write may wait for the PTY to accept it.
const WRITE_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Unique identifier for a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(pub String);

impl SessionId {
    /// Generate a new unique session ID.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<String> for SessionId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl From<&str> for SessionId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

/// Everything needed to spawn a session.
#[derive(Debug, Clone)]
pub struct SpawnOptions {
    pub command: Vec<String>,
    /// Session name; `None` uses `default`.
    pub name: Option<String>,
    pub size: TermSize,
    /// Absolute working directory for the child.
    pub cwd: Option<String>,
    /// Child environment as sent by the client (see [`child_env`]).
    pub env: Vec<(String, String)>,
    pub term: String,
    pub colorterm: Option<String>,
}

/// The single place the session screen hash is computed: core
/// `screen_hash_u64` (style- and cursor-aware) over the live emulator. Its
/// 16-hex-digit form is identical to core `screen_hash`.
pub(crate) fn screen_hash_u64_of(emulator: &TerminalEmulator) -> u64 {
    let (row, col) = emulator.cursor_position();
    let cursor = CursorState {
        row,
        col,
        visible: emulator.cursor_visible(),
    };
    screen_hash_u64(emulator, cursor)
}

/// Hex screen hash (`agent_terminal_core::snapshot::screen_hash` format).
pub(crate) fn screen_hash(emulator: &TerminalEmulator) -> String {
    format!("{:016x}", screen_hash_u64_of(emulator))
}

/// Build the child's environment from the client-supplied `env`.
///
/// Drops `AGENT_TERMINAL_*`, `TERM` and `COLORTERM`, then sets `TERM` (and
/// `COLORTERM` when given) from the spawn options. If the client sent no
/// `PATH`, the daemon's `PATH` is used so the command can be resolved.
pub fn child_env(
    env: &[(String, String)],
    term: &str,
    colorterm: Option<&str>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = env
        .iter()
        .filter(|(k, _)| !k.starts_with("AGENT_TERMINAL_") && k != "TERM" && k != "COLORTERM")
        .cloned()
        .collect();
    if !out.iter().any(|(k, _)| k == "PATH") {
        let path =
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
        out.push(("PATH".to_string(), path));
    }
    out.push(("TERM".to_string(), term.to_string()));
    if let Some(ct) = colorterm {
        out.push(("COLORTERM".to_string(), ct.to_string()));
    }
    out
}

/// A PTY session: a child process and its live terminal state.
pub struct Session {
    pub id: SessionId,
    pub name: Option<String>,
    pub command: Vec<String>,
    pub created_at: DateTime<Utc>,
    /// TERM value advertised to the child process (e.g. "xterm-256color").
    pub term: String,
    pid: Option<u32>,
    shared: Arc<Shared>,
    /// Serialises client input so a multi-key write is atomic.
    input: tokio::sync::Mutex<()>,
    writer_tx: std_mpsc::Sender<WriteJob>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    /// What the daemon last returned for this session (see [`Session::record_snapshot`]).
    memory: Mutex<SnapshotMemory>,
}

/// Per-session memory of returned snapshots.
#[derive(Default)]
struct SnapshotMemory {
    /// The last snapshot returned (any format), as structured rows: the
    /// default `diff` baseline.
    last: Option<ScreenSnapshot>,
    /// The element table of the last `--elements` snapshot: what `@eN`
    /// refs resolve against.
    elements: Option<Vec<Element>>,
}

/// What `wait` reads on each check (see [`Session::read_screen`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenRead {
    pub hash: String,
    pub text: Option<String>,
    pub changed_at: Instant,
}

/// What an input encoder may depend on, read under the input lock.
#[derive(Debug, Clone, Copy)]
pub struct InputContext {
    pub modes: TerminalModes,
    pub size: TermSize,
}

/// One consistent read of the screen, taken under a single lock.
pub struct Frame {
    /// Status read *before* the screen, so `exited` implies the frame is final.
    pub status: SessionStatus,
    pub size: TermSize,
    pub cursor: CursorState,
    /// Screen hash (16 hex chars).
    pub hash: String,
    /// Every row, full render (text + style + colour).
    pub rows: Vec<RowEntry>,
    /// Every row rendered with the requested features (when they differ
    /// from the full render).
    pub rows_masked: Option<Vec<RowEntry>>,
    /// Segments for the ANSI renderer.
    pub clusters: Option<Vec<Cluster>>,
    /// Detected elements, with refs.
    pub elements: Option<Vec<Element>>,
}

/// What [`Session::frame`] should compute besides rows, cursor and hash.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameOptions {
    /// Features for [`Frame::rows_masked`].
    pub features: Option<RenderFeatures>,
    pub clusters: bool,
    pub elements: bool,
}

impl Session {
    /// Spawn the child and start the session's actor threads.
    pub fn spawn(id: SessionId, opts: SpawnOptions) -> Result<Arc<Session>, ApiError> {
        let env = child_env(&opts.env, &opts.term, opts.colorterm.as_deref());
        let SpawnedPty {
            master,
            child,
            reader,
            writer,
            pid,
        } = pty::spawn_pty(&opts.command, opts.size, opts.cwd.as_deref(), &env)
            .map_err(|e| ApiError::spawn_failed(&opts.command, &format!("{e:#}")))?;

        let (generation, _) = watch::channel(0u64);
        let shared = Arc::new(Shared {
            screen: Mutex::new(Screen {
                emulator: TerminalEmulator::new(opts.size),
                scanner: TerminalScanner::new(),
                charset: CharsetTranslator::new(),
                size: opts.size,
                changed_at: Instant::now(),
            }),
            generation,
            status: Mutex::new(SessionStatus::Running),
            last_input_hash: Mutex::new(None),
            reader_done: AtomicBool::new(false),
            writer_done: AtomicBool::new(false),
            child_reaped: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });

        let (writer_tx, writer_rx) = std_mpsc::channel::<WriteJob>();
        let tag = id.0.chars().take(8).collect::<String>();

        {
            let shared = shared.clone();
            spawn_thread(format!("pty-writer-{tag}"), move || {
                writer_loop(writer, writer_rx, &shared)
            })?;
        }
        {
            let shared = shared.clone();
            let replies = writer_tx.clone();
            spawn_thread(format!("pty-reader-{tag}"), move || {
                reader_loop(reader, &shared, &replies)
            })?;
        }
        {
            let shared = shared.clone();
            spawn_thread(format!("pty-waiter-{tag}"), move || {
                waiter_loop(child, pid, &shared)
            })?;
        }

        Ok(Arc::new(Session {
            id,
            name: opts.name,
            command: opts.command,
            created_at: Utc::now(),
            term: opts.term,
            pid,
            shared,
            input: tokio::sync::Mutex::new(()),
            writer_tx,
            master: Mutex::new(master),
            memory: Mutex::new(SnapshotMemory::default()),
        }))
    }

    /// Name if set, else the id.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id.0)
    }

    /// Subscribe to the change generation (bumped after every output feed,
    /// resize, and on exit).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.generation.subscribe()
    }

    pub fn size(&self) -> TermSize {
        lock(&self.shared.screen).size
    }

    /// Hash of the current screen (see [`screen_hash`]).
    pub fn current_hash(&self) -> String {
        screen_hash(&lock(&self.shared.screen).emulator)
    }

    /// Encode and write input under the per-session input lock, so it is
    /// not interleaved with other clients' input. `encode` gets the
    /// program's modes and the size read under the same lock, just before
    /// the write. With a zero `delay` all chunks go out as one write;
    /// otherwise `delay` separates consecutive chunks.
    ///
    /// The screen hash is captured into [`Session::last_input_hash`] under the
    /// lock, immediately before the first byte is written, and returned.
    pub async fn write_input(
        &self,
        encode: impl FnOnce(InputContext) -> Result<Vec<Vec<u8>>, ApiError>,
        delay: Duration,
    ) -> Result<String, ApiError> {
        let _guard = self.input.lock().await;
        self.ensure_running()?;
        let (context, pre) = {
            let screen = lock(&self.shared.screen);
            let context = InputContext {
                modes: TerminalModes::from_parts(&screen.emulator, screen.scanner.keyboard()),
                size: screen.size,
            };
            (context, screen_hash(&screen.emulator))
        };
        let chunks = encode(context)?;
        *lock(&self.shared.last_input_hash) = Some(pre.clone());

        if delay.is_zero() {
            self.send_bytes(chunks.concat()).await?;
            return Ok(pre);
        }
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(delay).await;
                self.ensure_running()?;
            }
            self.send_bytes(chunk.clone()).await?;
        }
        Ok(pre)
    }

    async fn send_bytes(&self, bytes: Vec<u8>) -> Result<(), ApiError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let (ack, done) = oneshot::channel();
        if self
            .writer_tx
            .send(WriteJob {
                bytes,
                ack: Some(ack),
            })
            .is_err()
        {
            return Err(self.write_error("PTY writer has stopped"));
        }
        match tokio::time::timeout(WRITE_ACK_TIMEOUT, done).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(self.write_error(&e)),
            Ok(Err(_)) => Err(self.write_error("PTY writer has stopped")),
            Err(_) => Err(ApiError::timeout(
                format!(
                    "Timed out after {}ms writing input to session '{}'",
                    WRITE_ACK_TIMEOUT.as_millis(),
                    self.display_name()
                ),
                "The program is not reading its input; check it with 'agent-terminal snapshot'",
            )),
        }
    }

    /// A failed write after the child has gone is "the session exited", not
    /// an I/O error (the exited status may not be published yet).
    fn write_error(&self, detail: &str) -> ApiError {
        if self.shared.child_reaped.load(Ordering::SeqCst) {
            ApiError::session_exited(self.display_name(), "the process exited")
        } else {
            ApiError::write_failed(detail)
        }
    }

    /// Resize the PTY (SIGWINCH to the child) and the emulator.
    pub fn resize(&self, size: TermSize) -> Result<(), ApiError> {
        self.ensure_running()?;
        lock(&self.master)
            .resize(size.into())
            .map_err(|e| ApiError::internal(format!("Failed to resize PTY: {}", e)))?;
        {
            let mut screen = lock(&self.shared.screen);
            screen.emulator.resize(size);
            screen.size = size;
            screen.changed_at = Instant::now();
        }
        self.shared.bump();
        Ok(())
    }

    /// Get session info for protocol responses.
    pub fn info(&self) -> SessionInfo {
        let size = self.size();
        let (status, exit_code, signal, exited_at) = match self.status() {
            SessionStatus::Running => (SessionStatusKind::Running, None, None, None),
            SessionStatus::Exited { code, signal, at } => (
                SessionStatusKind::Exited,
                code,
                signal,
                Some(at.to_rfc3339()),
            ),
        };
        SessionInfo {
            id: self.id.0.clone(),
            name: self.name.clone(),
            command: self.command.clone(),
            created_at: self.created_at.to_rfc3339(),
            status,
            exit_code,
            signal,
            exited_at,
            pid: self.pid,
            cols: size.cols,
            rows: size.rows,
        }
    }

    /// Read the screen once, consistently (see [`Frame`]).
    pub fn frame(&self, options: FrameOptions) -> Frame {
        let status = self.status();
        let screen = lock(&self.shared.screen);
        let terminal = &screen.emulator;
        let (row, col) = terminal.cursor_position();
        let cursor = CursorState {
            row,
            col,
            visible: terminal.cursor_visible(),
        };
        let rows_masked = options
            .features
            .filter(|f| *f != RenderFeatures::full())
            .map(|f| build_rows(terminal, f));
        Frame {
            status,
            size: screen.size,
            cursor,
            hash: format!("{:016x}", screen_hash_u64(terminal, cursor)),
            rows: build_rows(terminal, RenderFeatures::full()),
            rows_masked,
            clusters: options.clusters.then(|| segment_grid(terminal)),
            elements: options.elements.then(|| {
                let ctx = ClassifyContext::new().with_cursor(row, col);
                detect(terminal, &ctx)
            }),
        }
    }
}

/// Snapshot memory: the last returned snapshot (diff baseline) and the last
/// `--elements` table (`click @eN`).
impl Session {
    /// Remember `snapshot` as the last one returned to a client, returning
    /// the previous one. If it carries elements, its element table replaces
    /// the stored one (what `@eN` refs resolve against).
    pub fn record_snapshot(&self, snapshot: ScreenSnapshot) -> Option<ScreenSnapshot> {
        let mut memory = lock(&self.memory);
        if let Some(elements) = &snapshot.elements {
            memory.elements = Some(elements.clone());
        }
        memory.last.replace(snapshot)
    }

    /// Resolve an element ref (`e3` or `@e3`) against the stored element table.
    /// Fails with `STALE_REF` if there is no table or the ref is unknown.
    pub fn resolve_element_ref(&self, reference: &str) -> Result<Element, ApiError> {
        let wanted = reference.trim_start_matches('@');
        let memory = lock(&self.memory);
        memory
            .elements
            .as_ref()
            .and_then(|table| table.iter().find(|e| e.ref_id == wanted).cloned())
            .ok_or_else(|| ApiError::stale_ref(reference, memory.elements.is_some()))
    }
}

/// Observation API (act-and-observe, `wait`, `click --text`).
impl Session {
    /// Screen hash captured immediately before the most recent input write.
    pub fn last_input_hash(&self) -> Option<String> {
        lock(&self.shared.last_input_hash).clone()
    }

    /// Run `f` against the live emulator. Keep `f` short and synchronous: the
    /// reader thread is blocked while it runs.
    pub fn with_screen<R>(&self, f: impl FnOnce(&TerminalEmulator) -> R) -> R {
        f(&lock(&self.shared.screen).emulator)
    }

    /// The current screen hash, the screen text (when `with_text`) and when
    /// the screen last changed, all read under one lock.
    pub fn read_screen(&self, with_text: bool) -> ScreenRead {
        let screen = lock(&self.shared.screen);
        ScreenRead {
            hash: screen_hash(&screen.emulator),
            text: with_text.then(|| screen.emulator.screen_text()),
            changed_at: screen.changed_at,
        }
    }

    /// The `nth` (1-based) occurrence of `needle` on the current screen.
    pub fn find_text(&self, needle: &str, nth: usize) -> Option<TextMatch> {
        self.with_screen(|t| find_text(t, needle, nth))
    }
}
