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

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use portable_pty::{Child, MasterPty};
use tokio::sync::{oneshot, watch};
use tracing::{debug, info, warn};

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
use crate::daemon::pty::{self, ExitInfo, SpawnedPty, TermSize};
use crate::daemon::query::TerminalScanner;
use crate::daemon::terminal::TerminalEmulator;

/// Exited sessions are removed automatically this long after their process
/// exits (or earlier by an explicit kill/close).
pub const EXITED_SESSION_TTL: Duration = Duration::from_secs(10 * 60);

/// Safety tick for event-driven waits: conditions are re-checked at least this
/// often even without a change notification.
pub const SAFETY_TICK: Duration = Duration::from_millis(250);

/// Maximum number of sessions (running + exited) to prevent resource exhaustion.
const MAX_SESSIONS: usize = 100;

/// PTY read buffer size.
const READ_BUFFER_SIZE: usize = 64 * 1024;

/// How long the waiter gives the reader to drain final output after the child
/// exits (a grandchild may keep the PTY open, so EOF is not guaranteed).
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// How often the reader wakes from `poll()` to check its stop flag.
const READER_POLL_INTERVAL_MS: libc::c_int = 100;

/// How long a client input write may wait for the PTY to accept it.
const WRITE_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the exited-session reaper runs.
const REAPER_INTERVAL: Duration = Duration::from_secs(5);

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

/// Lifecycle state of a session's process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Running,
    Exited {
        code: Option<i32>,
        signal: Option<String>,
        at: DateTime<Utc>,
    },
}

impl SessionStatus {
    pub fn is_running(&self) -> bool {
        matches!(self, SessionStatus::Running)
    }

    /// Compact label for snapshot headers: `running`, `exited(0)`,
    /// `exited(SIGTERM)`, or `exited` when the status is unknown.
    pub fn label(&self) -> String {
        match self {
            SessionStatus::Running => "running".to_string(),
            SessionStatus::Exited {
                signal: Some(sig), ..
            } => format!("exited({sig})"),
            SessionStatus::Exited { code: Some(c), .. } => format!("exited({c})"),
            SessionStatus::Exited { .. } => "exited".to_string(),
        }
    }

    /// Human-readable exit description, e.g. `exit code 0` or `killed by SIGTERM`.
    pub fn describe(&self) -> String {
        match self {
            SessionStatus::Running => "running".to_string(),
            SessionStatus::Exited {
                signal: Some(sig), ..
            } => format!("killed by {}", sig),
            SessionStatus::Exited { code: Some(c), .. } => format!("exit code {}", c),
            SessionStatus::Exited { .. } => "exit status unknown".to_string(),
        }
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

/// Wait for the next change notification, the safety tick, or `deadline`,
/// whichever comes first. Returns `false` once `deadline` has passed.
#[cfg(test)]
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

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Screen {
    emulator: TerminalEmulator,
    scanner: TerminalScanner,
    charset: CharsetTranslator,
    size: TermSize,
    /// When the terminal state last changed; set under this lock together
    /// with the change itself, so a reader never sees new content with an
    /// old timestamp.
    changed_at: Instant,
}

/// State shared between the session handle and its actor threads.
struct Shared {
    screen: Mutex<Screen>,
    generation: watch::Sender<u64>,
    status: Mutex<SessionStatus>,
    last_input_hash: Mutex<Option<String>>,
    reader_done: AtomicBool,
    writer_done: AtomicBool,
    child_reaped: AtomicBool,
    /// Set on close / TTL removal / drop: the reader exits at its next poll.
    stop: AtomicBool,
}

impl Shared {
    /// Notify watchers. Call after updating `Screen::changed_at` (under
    /// the screen lock) and releasing the lock.
    fn bump(&self) {
        self.generation.send_modify(|g| *g = g.wrapping_add(1));
    }

    /// Feed program output into the emulator, answering queries in-stream.
    fn ingest(&self, bytes: &[u8], writer: &std_mpsc::Sender<WriteJob>) {
        let mut replies = Vec::new();
        {
            let mut guard = lock(&self.screen);
            let screen = &mut *guard;
            let found = screen.scanner.scan(bytes);
            let mut pos = 0;
            for q in found {
                let chunk = screen.charset.translate(&bytes[pos..q.end]);
                screen.emulator.feed(&chunk);
                pos = q.end;
                replies.push(q.query.reply(screen.emulator.cursor_position()));
            }
            let chunk = screen.charset.translate(&bytes[pos..]);
            screen.emulator.feed(&chunk);
            screen.changed_at = Instant::now();
        }
        self.bump();
        for reply in replies {
            let _ = writer.send(WriteJob {
                bytes: reply,
                ack: None,
            });
        }
    }

    fn mark_exited(&self, exit: Option<ExitInfo>) {
        let exit = exit.unwrap_or(ExitInfo {
            code: None,
            signal: None,
        });
        *lock(&self.status) = SessionStatus::Exited {
            code: exit.code,
            signal: exit.signal,
            at: Utc::now(),
        };
        lock(&self.screen).changed_at = Instant::now();
        self.bump();
    }
}

struct WriteJob {
    bytes: Vec<u8>,
    ack: Option<oneshot::Sender<Result<(), String>>>,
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

    pub fn status(&self) -> SessionStatus {
        lock(&self.shared.status).clone()
    }

    pub fn is_running(&self) -> bool {
        lock(&self.shared.status).is_running()
    }

    /// `SESSION_EXITED` unless the process is still running.
    pub fn ensure_running(&self) -> Result<(), ApiError> {
        let status = self.status();
        if status.is_running() {
            Ok(())
        } else {
            Err(ApiError::session_exited(
                self.display_name(),
                status.describe(),
            ))
        }
    }

    pub fn size(&self) -> TermSize {
        lock(&self.shared.screen).size
    }

    /// The program's current terminal input modes (input encoders get them
    /// from [`Session::write_input`]).
    #[cfg(test)]
    pub fn modes(&self) -> TerminalModes {
        let screen = lock(&self.shared.screen);
        TerminalModes::from_parts(&screen.emulator, screen.scanner.keyboard())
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

    /// Stop the actor threads: the reader exits at its next poll (even if a
    /// grandchild keeps the PTY open) and the writer once the last handle to
    /// this session is dropped. Idempotent; does not signal the child.
    pub fn stop_io(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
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

    /// Stop the child: SIGHUP to its process group, SIGTERM after 100 ms,
    /// SIGKILL after another 400 ms. Runs on the blocking pool; returns once
    /// the child has been reaped (or the escalation is exhausted).
    pub async fn terminate(self: &Arc<Self>) {
        let session = self.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || session.terminate_blocking()).await {
            warn!("terminate task failed: {}", e);
        }
    }

    fn terminate_blocking(&self) {
        let Some(pid) = self.pid else {
            return;
        };
        for (signal, grace) in pty::KILL_ESCALATION {
            if self.shared.child_reaped.load(Ordering::SeqCst) {
                return;
            }
            pty::signal_group(pid, signal);
            let until = Instant::now() + grace;
            while Instant::now() < until {
                if self.shared.child_reaped.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        warn!(
            "Session {} (pid {}) did not exit after SIGKILL",
            self.id, pid
        );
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

/// Helpers for the session tests.
#[cfg(test)]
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
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_io();
        // Safety net (e.g. manager dropped without kill): never leave a child
        // running unsupervised. Non-blocking; the waiter thread reaps it.
        //
        // TOCTOU: the waiter may reap the child between the load and the
        // signal. The group is then empty and its pgid could in theory be
        // reused, but only by a new process that makes itself a group leader
        // with exactly that id within this window - accepted as negligible.
        if let Some(pid) = self.pid {
            if !self.shared.child_reaped.load(Ordering::SeqCst) {
                pty::signal_group(pid, libc::SIGKILL);
            }
        }
    }
}

fn spawn_thread(name: String, f: impl FnOnce() + Send + 'static) -> Result<(), ApiError> {
    std::thread::Builder::new()
        .name(name)
        .spawn(f)
        .map(|_| ())
        .map_err(|e| ApiError::internal(format!("Failed to start session thread: {e}")))
}

fn reader_loop(mut reader: std::fs::File, shared: &Shared, replies: &std_mpsc::Sender<WriteJob>) {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let mut buf = vec![0u8; READ_BUFFER_SIZE];
    while !shared.stop.load(Ordering::SeqCst) {
        let mut pfd = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for an fd owned by `reader`.
        let rc = unsafe { libc::poll(&mut pfd, 1, READER_POLL_INTERVAL_MS) };
        if rc == 0 {
            continue;
        }
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if pfd.revents & libc::POLLNVAL != 0 {
            break;
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => shared.ingest(&buf[..n], replies),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            // EIO is how Linux reports "slave closed" on a PTY master.
            Err(e) => {
                debug!("PTY reader stopped: {}", e);
                break;
            }
        }
    }
    shared.reader_done.store(true, Ordering::SeqCst);
}

fn writer_loop(
    mut writer: Box<dyn std::io::Write + Send>,
    rx: std_mpsc::Receiver<WriteJob>,
    shared: &Shared,
) {
    while let Ok(job) = rx.recv() {
        let result = writer
            .write_all(&job.bytes)
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string());
        let failed = result.is_err();
        if let Some(ack) = job.ack {
            let _ = ack.send(result);
        }
        if failed {
            break;
        }
    }
    shared.writer_done.store(true, Ordering::SeqCst);
    debug!("PTY writer exiting");
}

fn wait_reader_done(shared: &Shared, grace: Duration) -> bool {
    let until = Instant::now() + grace;
    while !shared.reader_done.load(Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    shared.reader_done.load(Ordering::SeqCst)
}

fn waiter_loop(mut child: Box<dyn Child + Send + Sync>, pid: Option<u32>, shared: &Shared) {
    let exit = match pid {
        Some(pid) => pty::wait_pid_blocking(pid),
        None => pty::wait_child_blocking(child.as_mut()),
    };
    shared.child_reaped.store(true, Ordering::SeqCst);
    if !wait_reader_done(shared, EXIT_DRAIN_GRACE) {
        if let Some(pid) = pid {
            // Something still holds the PTY open: background processes the
            // child left in its process group. Like a terminal closing, take
            // them down so they don't leak. (Processes that moved to another
            // session are out of reach; `stop_io` ends the reader instead.)
            debug!(
                "PTY still open after child {} exited; killing its group",
                pid
            );
            pty::signal_group_only(pid, libc::SIGKILL);
            wait_reader_done(shared, EXIT_DRAIN_GRACE);
        }
    }
    shared.mark_exited(exit);
}

/// Name given to a session spawned without `--name` while it is free.
pub const DEFAULT_SESSION_NAME: &str = "default";

/// Maximum length of a session name.
const MAX_SESSION_NAME_LEN: usize = 64;

/// Session names: `[A-Za-z0-9_-]{1,64}`, not starting with `-`.
pub fn validate_session_name(name: &str) -> Result<(), ApiError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_SESSION_NAME_LEN
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(ApiError::invalid_input_with_suggestion(
            format!("Invalid session name '{name}'"),
            "Use 1-64 characters from A-Z a-z 0-9 _ - (not starting with '-')",
        ))
    }
}

/// `default` if free, else the first free `sN` (N = 1, 2, …).
fn default_session_name(taken: impl Fn(&str) -> bool) -> String {
    if !taken(DEFAULT_SESSION_NAME) {
        return DEFAULT_SESSION_NAME.to_string();
    }
    (1..)
        .map(|n| format!("s{n}"))
        .find(|name| !taken(name))
        .expect("an unbounded range always has a free name")
}

/// Releases a name claimed by [`SessionManager::reserve_name`].
struct Reservation<'a> {
    manager: &'a SessionManager,
    name: String,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        lock(&self.manager.reserved).remove(&self.name);
    }
}

/// Owns all sessions.
pub struct SessionManager {
    sessions: RwLock<HashMap<SessionId, Arc<Session>>>,
    /// Names claimed by spawns in progress.
    reserved: Mutex<std::collections::HashSet<String>>,
    /// Global snapshot counter for unique snapshot IDs.
    snapshot_counter: AtomicU64,
    exited_ttl: Duration,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            reserved: Mutex::new(std::collections::HashSet::new()),
            snapshot_counter: AtomicU64::new(1),
            exited_ttl: EXITED_SESSION_TTL,
        }
    }

    /// Override how long exited sessions are kept (tests).
    #[cfg(test)]
    pub fn with_exited_ttl(mut self, ttl: Duration) -> Self {
        self.exited_ttl = ttl;
        self
    }

    fn read_map(&self) -> std::sync::RwLockReadGuard<'_, HashMap<SessionId, Arc<Session>>> {
        self.sessions
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_map(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<SessionId, Arc<Session>>> {
        self.sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.read_map().values().cloned().collect()
    }

    /// Get the next snapshot ID (incrementing counter).
    pub fn next_snapshot_id(&self) -> u64 {
        self.snapshot_counter.fetch_add(1, Ordering::Relaxed)
    }

    /// Spawn a new session. Fails if the session limit is reached, the name
    /// is invalid or taken (by a running or exited session), or the spawn
    /// fails. Without a name the session is called `default` if that is
    /// free, else the first free of `s1`, `s2`, …
    pub async fn create_session(&self, opts: SpawnOptions) -> Result<SessionId, ApiError> {
        let mut opts = opts;
        if let Some(name) = &opts.name {
            validate_session_name(name)?;
        }
        let name = self.reserve_name(opts.name.take())?;
        let _reservation = Reservation {
            manager: self,
            name: name.clone(),
        };
        opts.name = Some(name);

        let id = SessionId::new();
        let spawn_id = id.clone();
        let session = tokio::task::spawn_blocking(move || Session::spawn(spawn_id, opts))
            .await
            .map_err(|e| ApiError::internal(format!("spawn task failed: {e}")))??;

        self.write_map().insert(id.clone(), session);
        Ok(id)
    }

    /// Check the session limit and claim a name (the requested one, or the
    /// next default name) until the spawn completes.
    fn reserve_name(&self, requested: Option<String>) -> Result<String, ApiError> {
        let map = self.read_map();
        let mut reserved = lock(&self.reserved);
        if map.len() + reserved.len() >= MAX_SESSIONS {
            return Err(ApiError::session_limit_reached(MAX_SESSIONS));
        }
        let holder = |name: &str| map.values().find(|s| s.name.as_deref() == Some(name));
        let taken = |name: &str| holder(name).is_some() || reserved.contains(name);
        let name = match requested {
            Some(name) => {
                if map.contains_key(&SessionId::from(name.as_str())) {
                    return Err(ApiError::invalid_input_with_suggestion(
                        format!("Session name '{name}' is the id of another session"),
                        "Choose a different --name",
                    ));
                }
                if let Some(existing) = holder(&name) {
                    return Err(ApiError::duplicate_session(&name, !existing.is_running()));
                }
                if reserved.contains(&name) {
                    return Err(ApiError::duplicate_session(&name, false));
                }
                name
            }
            None => default_session_name(taken),
        };
        reserved.insert(name.clone());
        Ok(name)
    }

    /// Look up a session by id.
    pub fn get(&self, id: &SessionId) -> Result<Arc<Session>, ApiError> {
        self.read_map()
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::session_not_found(&id.0))
    }

    /// Resolve a session by id or name.
    ///
    /// Without an identifier: the session named `default` if it exists, else
    /// the only session if exactly one exists, else `NO_SESSION` (none) or
    /// `AMBIGUOUS_SESSION` (several).
    pub fn resolve(&self, identifier: Option<&str>) -> Result<Arc<Session>, ApiError> {
        let map = self.read_map();
        let by_name = |name: &str| map.values().find(|s| s.name.as_deref() == Some(name));
        match identifier {
            Some(wanted) => map
                .get(&SessionId::from(wanted))
                .or_else(|| by_name(wanted))
                .cloned()
                .ok_or_else(|| ApiError::session_not_found(wanted)),
            None => {
                if let Some(session) = by_name(DEFAULT_SESSION_NAME) {
                    return Ok(session.clone());
                }
                let mut all = map.values();
                match (all.next(), all.next()) {
                    (None, _) => Err(ApiError::no_session()),
                    (Some(only), None) => Ok(only.clone()),
                    _ => {
                        let mut names: Vec<String> =
                            map.values().map(|s| s.display_name().to_string()).collect();
                        names.sort();
                        Err(ApiError::ambiguous_session(&names))
                    }
                }
            }
        }
    }

    /// Resolve to a session id (see [`SessionManager::resolve`]).
    pub fn resolve_id(&self, identifier: Option<&str>) -> Result<SessionId, ApiError> {
        self.resolve(identifier).map(|s| s.id.clone())
    }

    /// Kill (if running) and remove a session.
    pub async fn kill_session(&self, id: &SessionId) -> Result<(), ApiError> {
        let session = self
            .write_map()
            .remove(id)
            .ok_or_else(|| ApiError::session_not_found(&id.0))?;
        session.terminate().await;
        session.stop_io();
        Ok(())
    }

    /// Kill and remove every session, concurrently.
    pub async fn kill_all(&self) {
        let sessions: Vec<Arc<Session>> = self.write_map().drain().map(|(_, s)| s).collect();
        let mut tasks = tokio::task::JoinSet::new();
        for session in sessions {
            tasks.spawn(async move {
                session.terminate().await;
                session.stop_io();
            });
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Info for every session (running and exited).
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        self.all().iter().map(|s| s.info()).collect()
    }

    /// (total sessions, running sessions).
    pub fn counts(&self) -> (usize, usize) {
        let all = self.all();
        let running = all.iter().filter(|s| s.is_running()).count();
        (all.len(), running)
    }

    #[cfg(test)]
    pub fn session_count(&self) -> usize {
        self.read_map().len()
    }

    /// Get a session ID by name.
    #[cfg(test)]
    pub fn find_by_name(&self, name: &str) -> Option<SessionId> {
        self.read_map()
            .values()
            .find(|s| s.name.as_deref() == Some(name))
            .map(|s| s.id.clone())
    }

    /// Remove sessions that exited more than the TTL ago.
    pub fn remove_expired(&self) -> usize {
        let now = Utc::now();
        let ttl = chrono::Duration::from_std(self.exited_ttl).unwrap_or(chrono::Duration::MAX);
        let mut map = self.write_map();
        let before = map.len();
        map.retain(|id, s| match s.status() {
            SessionStatus::Exited { at, .. } if now - at >= ttl => {
                info!(
                    "Removing exited session {} ({}) after TTL",
                    id,
                    s.display_name()
                );
                s.stop_io();
                false
            }
            _ => true,
        });
        before - map.len()
    }

    /// Spawn the background task that removes exited sessions after the TTL.
    /// Exits when the manager is dropped.
    pub fn spawn_reaper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REAPER_INTERVAL).await;
                let Some(manager) = weak.upgrade() else {
                    break;
                };
                manager.remove_expired();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::error::ErrorCode;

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
}
