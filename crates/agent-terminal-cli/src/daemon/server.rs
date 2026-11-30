//! Unix socket server for the daemon process.

use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::{render_ansi_lines, RenderFeatures};
use agent_terminal_core::protocol::{
    Command, Request, Response, ResponseData, SnapshotFormat, PROTOCOL_VERSION,
};
use anyhow::{Context, Result};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use crate::daemon::input::InputService;
use crate::daemon::paths::RuntimePaths;
use crate::daemon::pty::TermSize;
use crate::daemon::session::{SessionManager, SpawnOptions};
use crate::daemon::snapshot::{
    CaptureSnapshotRequest, LiveSnapshotDiffRequest, SavedSnapshotDiffRequest, SnapshotDiffOutcome,
    SnapshotService,
};
use crate::daemon::wait::WaitService;
use crate::daemon::workspace::{detect_git_root, resolve_workspace};

/// Maximum number of concurrent client connections to prevent resource exhaustion.
const MAX_CONNECTIONS: usize = 100;

/// How long the daemon waits with no running sessions and no connections
/// before auto-shutdown (5 minutes).
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How often to check for idle shutdown condition.
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// How long to wait for in-flight connections to complete during shutdown.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Returned by [`DaemonServer::bind`] when another daemon holds the instance
/// lock. The caller should exit quietly with status 0.
#[derive(Debug)]
pub struct AlreadyRunning;

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "another daemon already holds the instance lock")
    }
}

impl std::error::Error for AlreadyRunning {}

/// One-shot shutdown signal. Uses a watch channel (level-triggered) rather
/// than `Notify::notify_waiters`, which loses wakeups for late waiters.
#[derive(Clone)]
pub struct ShutdownSignal(Arc<watch::Sender<bool>>);

impl ShutdownSignal {
    fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    pub fn trigger(&self) {
        self.0.send_replace(true);
    }

    pub async fn wait(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|stop| *stop).await;
    }
}

/// The daemon server that listens for client connections.
pub struct DaemonServer {
    listener: UnixListener,
    socket_path: PathBuf,
    pid_path: PathBuf,
    sessions: Arc<SessionManager>,
    /// Semaphore to limit concurrent connections and prevent resource exhaustion.
    connection_semaphore: Arc<Semaphore>,
    shutdown: ShutdownSignal,
    /// Exclusive flock on `{instance}.lock`, held for the daemon's lifetime.
    /// Declared last so it is released after Drop removes the socket.
    _lock: File,
}

impl DaemonServer {
    /// Bind the daemon for `paths` (creating and validating the runtime dir).
    pub async fn bind(paths: &RuntimePaths) -> Result<Self> {
        paths.ensure_dir().map_err(anyhow::Error::new)?;
        Self::bind_with_lock(paths.socket.clone(), paths.pid.clone(), paths.lock.clone()).await
    }

    /// Bind to an explicit socket path; the lock file sits next to it.
    #[cfg(test)]
    pub async fn bind_to(socket_path: PathBuf, pid_path: PathBuf) -> Result<Self> {
        let lock_path = socket_path.with_extension("lock");
        Self::bind_with_lock(socket_path, pid_path, lock_path).await
    }

    /// Take the instance lock, clear a stale socket (only while holding the
    /// lock), bind, and write the PID file.
    ///
    /// Fails with [`AlreadyRunning`] if another daemon holds the lock.
    async fn bind_with_lock(
        socket_path: PathBuf,
        pid_path: PathBuf,
        lock_path: PathBuf,
    ) -> Result<Self> {
        if let Some(parent) = socket_path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .with_context(|| format!("Failed to create socket directory {:?}", parent))?;
        }

        let lock = acquire_lock(&lock_path)?;

        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                    anyhow::bail!(
                        "Path {:?} exists and is not a socket; refusing to replace it",
                        socket_path
                    );
                }
                info!("Removing stale socket {:?}", socket_path);
                std::fs::remove_file(&socket_path)
                    .with_context(|| format!("Failed to remove stale socket: {:?}", socket_path))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("Failed to stat {:?}", socket_path));
            }
        }

        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("Failed to bind to socket: {:?}", socket_path))?;
        std::fs::write(&pid_path, std::process::id().to_string())
            .with_context(|| format!("Failed to write PID file: {:?}", pid_path))?;

        info!("Daemon listening on {:?}", socket_path);

        Ok(Self {
            listener,
            socket_path,
            pid_path,
            sessions: Arc::new(SessionManager::new()),
            connection_semaphore: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            shutdown: ShutdownSignal::new(),
            _lock: lock,
        })
    }

    /// Handle used to stop the server from outside (signals).
    pub fn shutdown_signal(&self) -> ShutdownSignal {
        self.shutdown.clone()
    }

    /// Run the server, accepting connections and handling requests.
    ///
    /// Returns after shutdown (via the `shutdown` command, idle timeout, or
    /// [`ShutdownSignal::trigger`]) once all sessions are killed and in-flight
    /// connections have finished (with a timeout).
    pub async fn run(&self) -> Result<()> {
        self.sessions.spawn_reaper();
        self.spawn_idle_shutdown_task();

        let mut connection_tasks: JoinSet<()> = JoinSet::new();

        loop {
            tokio::select! {
                result = self.listener.accept() => {
                    match result {
                        Ok((stream, _addr)) => {
                            let permit = match self.connection_semaphore.clone().try_acquire_owned() {
                                Ok(permit) => permit,
                                Err(_) => {
                                    warn!("Connection limit ({}) reached, rejecting new connection", MAX_CONNECTIONS);
                                    tokio::spawn(reject_connection(stream));
                                    continue;
                                }
                            };

                            debug!("Accepted new connection");
                            let sessions = self.sessions.clone();
                            let shutdown = self.shutdown.clone();
                            connection_tasks.spawn(async move {
                                let _permit = permit;
                                if let Err(e) = handle_connection(stream, sessions, shutdown).await {
                                    debug!("Connection error: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            error!("Accept error: {}", e);
                        }
                    }
                }
                Some(_) = connection_tasks.join_next(), if !connection_tasks.is_empty() => {}
                _ = self.shutdown.wait() => {
                    info!("Shutdown signal received");
                    break;
                }
            }
        }

        self.sessions.kill_all().await;

        if !connection_tasks.is_empty() {
            let finished = tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, async {
                while connection_tasks.join_next().await.is_some() {}
            })
            .await;
            if finished.is_err() {
                warn!(
                    "Graceful shutdown timed out, aborting {} connection(s)",
                    connection_tasks.len()
                );
                connection_tasks.abort_all();
            }
        }

        Ok(())
    }

    /// Exit after IDLE_TIMEOUT with no running sessions and no open connections.
    fn spawn_idle_shutdown_task(&self) {
        let sessions = Arc::downgrade(&self.sessions);
        let shutdown = self.shutdown.clone();
        let semaphore = self.connection_semaphore.clone();

        tokio::spawn(async move {
            let mut idle_since: Option<Instant> = None;
            loop {
                tokio::time::sleep(IDLE_CHECK_INTERVAL).await;
                let Some(sessions) = sessions.upgrade() else {
                    break;
                };
                let running = sessions.counts().1 > 0;
                let connected = semaphore.available_permits() < MAX_CONNECTIONS;
                if running || connected {
                    idle_since = None;
                    continue;
                }
                let idle_start = *idle_since.get_or_insert_with(Instant::now);
                if idle_start.elapsed() >= IDLE_TIMEOUT {
                    info!(
                        "No activity for {} seconds, shutting down",
                        IDLE_TIMEOUT.as_secs()
                    );
                    shutdown.trigger();
                    break;
                }
            }
        });
    }
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        // We hold the instance lock, so these files are ours.
        if let Err(e) = std::fs::remove_file(&self.socket_path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!("Failed to remove socket on shutdown: {}", e);
            }
        }
        let _ = std::fs::remove_file(&self.pid_path);
    }
}

/// Open the lock file and take a non-blocking exclusive flock.
fn acquire_lock(lock_path: &Path) -> Result<File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC)
        .open(lock_path)
        .with_context(|| format!("Failed to open lock file {:?}", lock_path))?;
    loop {
        // SAFETY: flock on a file descriptor we own for the call's duration.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(file);
        }
        let err = std::io::Error::last_os_error();
        match err.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => return Err(AlreadyRunning.into()),
            _ => return Err(err).with_context(|| format!("Failed to lock {:?}", lock_path)),
        }
    }
}

/// Tell a client we're at the connection limit instead of silently closing.
async fn reject_connection(mut stream: UnixStream) {
    let response = Response::error(
        "",
        ApiError::daemon_unavailable(format!(
            "Daemon connection limit ({}) reached",
            MAX_CONNECTIONS
        )),
    );
    if let Ok(mut json) = serde_json::to_string(&response) {
        json.push('\n');
        let _ =
            tokio::time::timeout(Duration::from_secs(1), stream.write_all(json.as_bytes())).await;
    }
}

/// Maximum request size in bytes (1 MB should be plenty for any reasonable request).
const MAX_REQUEST_SIZE: usize = 1024 * 1024;

/// Read a line with a maximum size limit to prevent memory DoS.
///
/// Returns the number of bytes read (0 means EOF).
/// Returns an error if the line exceeds max_size before finding a newline.
async fn read_line_bounded<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut String,
    max_size: usize,
) -> Result<usize> {
    use tokio::io::AsyncBufReadExt;

    let mut total = 0;
    let mut bytes = Vec::new();

    loop {
        let available = reader
            .fill_buf()
            .await
            .context("Failed to read from client")?;

        if available.is_empty() {
            // EOF
            if !bytes.is_empty() {
                let line = std::str::from_utf8(&bytes).context("Invalid UTF-8 in request")?;
                buf.push_str(line);
            }
            return Ok(total);
        }

        // Find newline in available data
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let bytes_to_consume = newline_pos.map(|p| p + 1).unwrap_or(available.len());

        // Check size limit before consuming
        if total + bytes_to_consume > max_size {
            anyhow::bail!("Request too large: exceeded {} byte limit", max_size);
        }

        // Append raw bytes and validate UTF-8 once at the end
        bytes.extend_from_slice(&available[..bytes_to_consume]);
        total += bytes_to_consume;

        reader.consume(bytes_to_consume);

        if newline_pos.is_some() {
            // Found newline, done
            break;
        }
    }

    let line = std::str::from_utf8(&bytes).context("Invalid UTF-8 in request")?;
    buf.push_str(line);
    Ok(total)
}

/// Handle a single client connection.
async fn handle_connection(
    stream: UnixStream,
    sessions: Arc<SessionManager>,
    shutdown: ShutdownSignal,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    loop {
        line.clear();

        // Read line with size limit to prevent memory DoS. Idle connections
        // close on shutdown; a request already being handled still completes.
        let bytes_read = tokio::select! {
            read = read_line_bounded(&mut reader, &mut line, MAX_REQUEST_SIZE) => read?,
            _ = shutdown.wait() => {
                debug!("Closing idle connection for shutdown");
                break;
            }
        };

        if bytes_read == 0 {
            debug!("Client disconnected");
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        debug!("Received: {} bytes", trimmed.len());

        let response = match serde_json::from_str::<Request>(trimmed) {
            Ok(request) => handle_request(request, sessions.clone(), shutdown.clone()).await,
            Err(e) => Response::error(
                "unknown",
                ApiError::invalid_input_with_suggestion(
                    format!("Invalid JSON request: {}", e),
                    "Ensure the request is valid JSON with 'id' and 'command' fields. Example: {\"id\":\"1\",\"command\":{\"action\":\"list_sessions\"}}",
                ),
            ),
        };

        let response_json =
            serde_json::to_string(&response).context("Failed to serialize response")?;
        debug!("Sending: {}", response_json);

        writer
            .write_all(response_json.as_bytes())
            .await
            .context("Failed to write response")?;
        writer
            .write_all(b"\n")
            .await
            .context("Failed to write newline")?;
        writer.flush().await.context("Failed to flush")?;
    }

    Ok(())
}

/// Handle a single request and return a response.
async fn handle_request(
    request: Request,
    sessions: Arc<SessionManager>,
    shutdown: ShutdownSignal,
) -> Response {
    debug!("Handling command: {:?}", request.command);

    let always_allowed = matches!(request.command, Command::Hello | Command::Shutdown);
    if request.v != PROTOCOL_VERSION && !always_allowed {
        return Response::error(
            &request.id,
            ApiError::protocol_mismatch(request.v, PROTOCOL_VERSION, sessions.counts().1),
        );
    }

    match request.command {
        Command::Hello => {
            let (total, running) = sessions.counts();
            Response::success(
                &request.id,
                ResponseData::Hello {
                    protocol: PROTOCOL_VERSION,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    pid: std::process::id(),
                    sessions: total,
                    running,
                },
            )
        }

        Command::Spawn {
            command,
            session_name,
            cwd,
            env,
            workspace,
            term,
            colorterm,
            cols,
            rows,
        } => {
            handle_spawn(
                &request.id,
                &sessions,
                SpawnRequest {
                    command,
                    session_name,
                    cwd,
                    env,
                    workspace,
                    term,
                    colorterm,
                    cols,
                    rows,
                },
            )
            .await
        }

        Command::Snapshot {
            session,
            workspace,
            format,
            await_change,
            settle_ms,
            timeout_ms,
            render_features,
        } => {
            handle_snapshot(
                &request.id,
                &sessions,
                SnapshotRequest {
                    session,
                    workspace,
                    format,
                    await_change,
                    settle_ms,
                    timeout_ms,
                    render_features,
                },
            )
            .await
        }

        Command::DiffSnapshot {
            session,
            workspace,
            baseline,
            before,
            after,
        } => {
            handle_diff_snapshot(
                &request.id,
                &sessions,
                session,
                workspace,
                baseline,
                before,
                after,
            )
            .await
        }

        Command::ListSessions => handle_list_sessions(&request.id, &sessions),

        Command::Kill { session } => handle_kill(&request.id, &sessions, session).await,

        Command::Type { text, session } => handle_type(&request.id, &sessions, text, session).await,

        Command::Key {
            key,
            delay_ms,
            session,
        } => handle_key(&request.id, &sessions, key, delay_ms, session).await,

        Command::Click { row, col, session } => {
            handle_click(&request.id, &sessions, row, col, session).await
        }

        Command::Scroll {
            direction,
            amount,
            session,
        } => handle_scroll(&request.id, &sessions, direction, amount, session).await,

        Command::WaitFor {
            pattern,
            timeout_ms,
            regex,
            session,
        } => handle_wait_for(&request.id, &sessions, pattern, timeout_ms, regex, session).await,

        Command::Resize {
            cols,
            rows,
            session,
        } => handle_resize(&request.id, &sessions, cols, rows, session).await,

        Command::Shutdown => handle_shutdown(&request.id, shutdown).await,
    }
}

struct SpawnRequest {
    command: Vec<String>,
    session_name: Option<String>,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    workspace: Option<String>,
    term: String,
    colorterm: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

/// Handle spawn command.
async fn handle_spawn(
    request_id: &str,
    sessions: &SessionManager,
    request: SpawnRequest,
) -> Response {
    let SpawnRequest {
        command,
        session_name,
        cwd,
        env,
        workspace,
        term,
        colorterm,
        cols,
        rows,
    } = request;

    if command.is_empty() {
        return Response::error(
            request_id,
            ApiError::invalid_input_with_suggestion(
                "No command specified",
                "Provide a command to run, e.g., 'agent-terminal spawn bash' or 'agent-terminal spawn vim file.txt'",
            ),
        );
    }

    if let Err(error) = validate_spawn_cwd(cwd.as_deref()) {
        return Response::error(request_id, error);
    }

    let size = build_spawn_term_size(cols, rows).unwrap_or_default();
    let anchor = cwd
        .clone()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let resolved_workspace =
        match resolve_workspace(workspace.map(PathBuf::from), anchor, detect_git_root) {
            Ok(workspace) => workspace,
            Err(error) => return Response::error(request_id, error),
        };

    match sessions
        .create_session(SpawnOptions {
            command,
            name: session_name,
            size,
            cwd,
            env,
            workspace: resolved_workspace,
            term,
            colorterm,
        })
        .await
    {
        Ok(id) => {
            info!("Created session: {}", id);
            Response::success(
                request_id,
                ResponseData::SessionCreated {
                    session_id: id.to_string(),
                    message: "Session created successfully".to_string(),
                },
            )
        }
        Err(e) => Response::error(request_id, e),
    }
}

fn validate_spawn_cwd(cwd: Option<&str>) -> Result<(), ApiError> {
    let Some(dir) = cwd else {
        return Ok(());
    };

    let path = Path::new(dir);
    if !path.is_absolute() {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("Working directory '{}' is not an absolute path", dir),
            "The client resolves --cwd against its own directory; upgrade the client or pass an absolute path",
        ));
    }
    if !path.exists() {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("Working directory '{}' does not exist", dir),
            "Provide an existing directory path, or omit --cwd to use the current directory",
        ));
    }
    if !path.is_dir() {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("'{}' is not a directory", dir),
            "The --cwd option requires a directory path, not a file",
        ));
    }

    Ok(())
}

fn build_spawn_term_size(cols: Option<u16>, rows: Option<u16>) -> Option<TermSize> {
    match (cols, rows) {
        (Some(c), Some(r)) => Some(TermSize { cols: c, rows: r }),
        (Some(c), None) => Some(TermSize { cols: c, rows: 24 }),
        (None, Some(r)) => Some(TermSize { cols: 80, rows: r }),
        (None, None) => None,
    }
}

struct SnapshotRequest {
    session: Option<String>,
    workspace: Option<String>,
    format: Option<SnapshotFormat>,
    await_change: Option<u64>,
    settle_ms: u64,
    timeout_ms: u64,
    render_features: RenderFeatures,
}

/// Handle snapshot command.
///
/// Supports optional wait-for-change semantics:
/// - `await_change`: Block until content_hash differs from this value
/// - `settle_ms`: After change detected, wait for screen to be stable this long
/// - `timeout_ms`: Maximum time to wait for change/settle
async fn handle_snapshot(
    request_id: &str,
    sessions: &SessionManager,
    request: SnapshotRequest,
) -> Response {
    let SnapshotRequest {
        session,
        workspace,
        format,
        await_change,
        settle_ms,
        timeout_ms,
        render_features,
    } = request;

    let format = format.unwrap_or(SnapshotFormat::Ansi);
    let service = SnapshotService::new(sessions);
    let captured = match service
        .capture(CaptureSnapshotRequest {
            session,
            workspace: workspace.map(PathBuf::from),
            format,
            render_features,
            await_change,
            settle_ms,
            timeout_ms,
        })
        .await
    {
        Ok(captured) => captured,
        Err(e) => return Response::error(request_id, e),
    };

    match format {
        SnapshotFormat::Ansi => {
            let snapshot = &captured.render_data;
            let (cursor_row, cursor_col) = snapshot.cursor_pos;
            let output = if let Some(ref clusters) = snapshot.clusters {
                render_ansi_lines(
                    clusters,
                    cursor_row,
                    cursor_col,
                    snapshot.size.rows,
                    snapshot.size.cols,
                    render_features,
                )
            } else {
                format_text_snapshot(
                    &snapshot.text,
                    cursor_row,
                    cursor_col,
                    snapshot.size,
                    &snapshot.term,
                )
            };
            Response::success(
                request_id,
                ResponseData::Snapshot {
                    format: SnapshotFormat::Ansi,
                    content: output,
                },
            )
        }
        SnapshotFormat::Json => {
            Response::success(request_id, ResponseData::ScreenState(captured.screen_state))
        }
    }
}

async fn handle_diff_snapshot(
    request_id: &str,
    sessions: &SessionManager,
    session: Option<String>,
    workspace: Option<String>,
    baseline: Option<String>,
    before: Option<String>,
    after: Option<String>,
) -> Response {
    if (before.is_some() && after.is_none()) || (before.is_none() && after.is_some()) {
        return Response::error(
            request_id,
            ApiError::invalid_input_with_suggestion(
                "--before and --after must be provided together",
                "Provide both --before <file> and --after <file>, or omit both to diff against a live session",
            ),
        );
    }
    if baseline.is_some() && (before.is_some() || after.is_some()) {
        return Response::error(
            request_id,
            ApiError::invalid_input_with_suggestion(
                "--baseline cannot be combined with --before/--after",
                "Use --baseline <file> for current-vs-file diff, or --before <file> --after <file> for file-to-file diff",
            ),
        );
    }

    let service = SnapshotService::new(sessions);
    if let (Some(before), Some(after)) = (before, after) {
        return match service.diff_saved_files(SavedSnapshotDiffRequest {
            before: PathBuf::from(before),
            after: PathBuf::from(after),
        }) {
            Ok(diff) => Response::success(request_id, ResponseData::SnapshotDiff(diff)),
            Err(error) => Response::error(request_id, error),
        };
    }

    match service
        .diff_live(LiveSnapshotDiffRequest {
            session,
            workspace: workspace.map(PathBuf::from),
            baseline: baseline.map(PathBuf::from),
        })
        .await
    {
        Ok(SnapshotDiffOutcome::Diff(diff)) => {
            Response::success(request_id, ResponseData::SnapshotDiff(diff))
        }
        Ok(SnapshotDiffOutcome::NoBaseline(result)) => {
            Response::success(request_id, ResponseData::NoBaseline(result))
        }
        Err(error) => Response::error(request_id, error),
    }
}

/// Format a plain text snapshot with cursor position indicator.
fn format_text_snapshot(
    text: &str,
    cursor_row: u16,
    cursor_col: u16,
    size: crate::daemon::pty::TermSize,
    term: &str,
) -> String {
    let mut output = String::new();

    // Header with size, term, and cursor info
    output.push_str(&format!(
        "--- Terminal {}x{} {} | Cursor: ({}, {}) ---\n",
        size.cols, size.rows, term, cursor_row, cursor_col
    ));

    // Screen content
    for (row_idx, line) in text.lines().enumerate() {
        if row_idx == cursor_row as usize {
            // Mark cursor position in this line using char_indices to avoid Vec<char> allocation
            let col = cursor_col as usize;

            // Find byte offset of the col-th character
            let mut char_iter = line.char_indices();
            let cursor_info = char_iter.nth(col);

            if let Some((byte_offset, cursor_char)) = cursor_info {
                // Insert cursor marker using string slices (no allocation)
                let before = &line[..byte_offset];
                let after_offset = byte_offset + cursor_char.len_utf8();
                let after = &line[after_offset..];
                output.push_str(before);
                output.push('[');
                output.push(cursor_char);
                output.push(']');
                output.push_str(after);
                output.push('\n');
            } else {
                // Cursor is at or past end of line
                output.push_str(line);
                let char_count = line.chars().count();
                if col > char_count {
                    output.push_str(&" ".repeat(col - char_count));
                }
                output.push_str("[_]\n");
            }
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }

    // If cursor is on a row beyond the text content
    let text_rows = text.lines().count();
    if cursor_row as usize >= text_rows {
        for _ in text_rows..cursor_row as usize {
            output.push('\n');
        }
        output.push_str(&" ".repeat(cursor_col as usize));
        output.push_str("[_]\n");
    }

    output
}

/// Handle list-sessions command.
fn handle_list_sessions(request_id: &str, sessions: &SessionManager) -> Response {
    let session_list = sessions.list_sessions();
    Response::success(
        request_id,
        ResponseData::Sessions {
            sessions: session_list,
        },
    )
}

/// Handle kill command.
async fn handle_kill(
    request_id: &str,
    sessions: &SessionManager,
    session: Option<String>,
) -> Response {
    // Resolve session
    let session_id = match sessions.resolve_id(session.as_deref()) {
        Ok(id) => id,
        Err(e) => return Response::error(request_id, e),
    };

    match sessions.kill_session(&session_id).await {
        Ok(()) => {
            info!("Killed session: {}", session_id);
            Response::success(
                request_id,
                ResponseData::Ok {
                    message: format!("Session {} killed", session_id),
                },
            )
        }
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle type command - send text to PTY.
async fn handle_type(
    request_id: &str,
    sessions: &SessionManager,
    text: String,
    session: Option<String>,
) -> Response {
    match InputService::new(sessions)
        .send_text(session.as_deref(), &text)
        .await
    {
        Ok(sent) => Response::success(
            request_id,
            ResponseData::Ok {
                message: format!("Typed {} characters", sent.char_count),
            },
        ),
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle key command - send key, key combo, or key sequence to PTY.
///
/// Supports space-separated key sequences like "Ctrl+X m" for chords.
/// If delay_ms > 0, waits that many milliseconds between each key in a sequence.
async fn handle_key(
    request_id: &str,
    sessions: &SessionManager,
    key: String,
    delay_ms: u32,
    session: Option<String>,
) -> Response {
    match InputService::new(sessions)
        .send_keys(session.as_deref(), &key, delay_ms)
        .await
    {
        Ok(sent) => {
            let message = if sent.key_count == 1 {
                format!("Sent key: {}", key)
            } else {
                format!("Sent {} keys: {}", sent.key_count, key)
            };
            Response::success(request_id, ResponseData::Ok { message })
        }
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle click command - click at a specific row/column coordinate.
async fn handle_click(
    request_id: &str,
    sessions: &SessionManager,
    row: u16,
    col: u16,
    session: Option<String>,
) -> Response {
    match InputService::new(sessions)
        .send_click(session.as_deref(), row, col)
        .await
    {
        Ok(()) => Response::success(
            request_id,
            ResponseData::Ok {
                message: format!("Clicked at row {}, col {}", row, col),
            },
        ),
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle scroll command.
async fn handle_scroll(
    request_id: &str,
    sessions: &SessionManager,
    direction: agent_terminal_core::protocol::ScrollDirection,
    amount: u32,
    session: Option<String>,
) -> Response {
    match InputService::new(sessions)
        .send_scroll(session.as_deref(), direction, amount)
        .await
    {
        Ok(sent) => {
            let dir_str = match direction {
                agent_terminal_core::protocol::ScrollDirection::Up => "up",
                agent_terminal_core::protocol::ScrollDirection::Down => "down",
            };
            Response::success(
                request_id,
                ResponseData::Ok {
                    message: format!("Scrolled {} {} times", dir_str, sent.amount),
                },
            )
        }
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle resize command.
async fn handle_resize(
    request_id: &str,
    sessions: &SessionManager,
    cols: u16,
    rows: u16,
    session: Option<String>,
) -> Response {
    match InputService::new(sessions)
        .resize(session.as_deref(), cols, rows)
        .await
    {
        Ok(()) => Response::success(
            request_id,
            ResponseData::Ok {
                message: format!("Resized terminal to {}x{}", cols, rows),
            },
        ),
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle wait-for command - poll for text pattern.
async fn handle_wait_for(
    request_id: &str,
    sessions: &SessionManager,
    pattern: String,
    timeout_ms: Option<u64>,
    regex: Option<bool>,
    session: Option<String>,
) -> Response {
    match WaitService::new(sessions)
        .wait_for(session.as_deref(), &pattern, timeout_ms, regex)
        .await
    {
        Ok(outcome) => Response::success(
            request_id,
            ResponseData::WaitForResult {
                found: true,
                matched_text: Some(outcome.matched_text),
                elapsed_ms: outcome.elapsed_ms,
            },
        ),
        Err(e) => Response::error(request_id, e),
    }
}

/// Handle shutdown command - gracefully stop the daemon.
///
/// Signals the run loop, which kills all sessions and returns; Drop then
/// removes the socket and PID files.
async fn handle_shutdown(request_id: &str, shutdown: ShutdownSignal) -> Response {
    info!("Received shutdown command, stopping daemon");
    tokio::spawn(async move {
        // Let the response flush before the run loop starts tearing down.
        tokio::time::sleep(Duration::from_millis(20)).await;
        shutdown.trigger();
    });
    Response::success(
        request_id,
        ResponseData::Ok {
            message: "Daemon shutting down".to_string(),
        },
    )
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod server_tests;
