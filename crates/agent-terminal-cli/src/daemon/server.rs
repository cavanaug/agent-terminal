//! Unix socket server for the daemon process.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::{render_ansi_lines, RenderFeatures};
use agent_terminal_core::protocol::{Command, Request, Response, ResponseData, SnapshotFormat};
use anyhow::{Context, Result};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use crate::daemon::input::InputService;
use crate::daemon::paths;
use crate::daemon::pty::TermSize;
use crate::daemon::session::{SessionId, SessionManager};
use crate::daemon::snapshot::{
    CaptureSnapshotRequest, LiveSnapshotDiffRequest, SavedSnapshotDiffRequest, SnapshotDiffOutcome,
    SnapshotService,
};
use crate::daemon::workspace::{detect_git_root, resolve_workspace};

/// Maximum number of concurrent client connections to prevent resource exhaustion.
const MAX_CONNECTIONS: usize = 100;

/// How long the daemon waits with no sessions before auto-shutdown (5 minutes).
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How often to check for idle shutdown condition.
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// How long to wait for in-flight connections to complete during shutdown.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// The daemon server that listens for client connections.
pub struct DaemonServer {
    listener: UnixListener,
    socket_path: PathBuf,
    pid_path: PathBuf,
    sessions: Arc<SessionManager>,
    /// Semaphore to limit concurrent connections and prevent resource exhaustion.
    connection_semaphore: Arc<Semaphore>,
    /// Shutdown signal for graceful termination (allows Drop to run and clean up files).
    shutdown: Arc<Notify>,
}

impl DaemonServer {
    /// Create a new daemon server bound to the default socket path.
    pub async fn bind() -> Result<Self> {
        let socket_path = paths::get_socket_path(None);
        let pid_path = paths::get_pid_path(None);
        Self::bind_to(socket_path, pid_path).await
    }

    /// Create a new daemon server bound to a specific socket path.
    ///
    /// Uses a bind-first approach to avoid TOCTOU race conditions:
    /// 1. Try to bind directly
    /// 2. If socket in use, check PID file to see if daemon is alive
    /// 3. If daemon dead, remove stale socket and retry
    /// 4. If daemon alive, return error
    pub async fn bind_to(socket_path: PathBuf, pid_path: PathBuf) -> Result<Self> {
        // Ensure socket directory exists with secure permissions (0700)
        paths::ensure_socket_dir().context("Failed to create socket directory")?;

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create socket directory for {:?}", socket_path)
            })?;
        }

        // Helper to write PID file immediately after successful bind.
        // This closes the race window where another process could see our socket
        // but not find a valid PID file, incorrectly assuming we're dead.
        let write_pid = |pid_path: &PathBuf| -> Result<()> {
            std::fs::write(pid_path, std::process::id().to_string())
                .with_context(|| format!("Failed to write PID file: {:?}", pid_path))
        };

        // Try to bind directly (avoid TOCTOU race)
        let listener = match UnixListener::bind(&socket_path) {
            Ok(l) => {
                // Write PID immediately after bind to prevent race condition
                write_pid(&pid_path)?;
                l
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                // Socket exists, check if daemon is still alive
                if is_daemon_alive(&pid_path) {
                    anyhow::bail!(
                        "Daemon already running (socket {:?} in use, PID file valid)",
                        socket_path
                    );
                }

                // Daemon is dead, but verify the socket file is safe to remove
                // Don't follow symlinks (could delete unintended files)
                let metadata = std::fs::symlink_metadata(&socket_path)
                    .with_context(|| format!("Failed to stat socket path: {:?}", socket_path))?;

                if metadata.file_type().is_symlink() {
                    anyhow::bail!(
                        "Socket path {:?} is a symlink, refusing to delete for safety",
                        socket_path
                    );
                }

                // On Unix, verify it's actually a socket file
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileTypeExt;
                    if !metadata.file_type().is_socket() {
                        anyhow::bail!(
                            "Path {:?} exists but is not a socket file (type: {:?})",
                            socket_path,
                            metadata.file_type()
                        );
                    }
                }

                // Safe to remove stale socket
                info!("Removing stale socket from dead daemon");
                std::fs::remove_file(&socket_path)
                    .with_context(|| format!("Failed to remove stale socket: {:?}", socket_path))?;

                let l = UnixListener::bind(&socket_path)
                    .with_context(|| format!("Failed to bind to socket: {:?}", socket_path))?;
                // Write PID immediately after bind to prevent race condition
                write_pid(&pid_path)?;
                l
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Failed to bind to socket: {:?}", socket_path));
            }
        };

        info!("Daemon listening on {:?}", socket_path);

        Ok(Self {
            listener,
            socket_path,
            pid_path,
            sessions: Arc::new(SessionManager::new()),
            connection_semaphore: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            shutdown: Arc::new(Notify::new()),
        })
    }

    /// Run the server, accepting connections and handling requests.
    ///
    /// Limits concurrent connections via semaphore to prevent resource exhaustion.
    /// Spawns background tasks for:
    /// - Session cleaner: removes sessions when their child process exits
    /// - Idle shutdown: signals shutdown after 5 minutes with no sessions
    ///
    /// On shutdown, waits for in-flight connections to complete (with timeout).
    /// Returns when shutdown is signaled, allowing Drop to clean up socket/PID files.
    pub async fn run(&self) -> Result<()> {
        // Spawn session cleaner to remove dead sessions
        self.sessions.spawn_cleaner();

        // Spawn idle shutdown monitor
        self.spawn_idle_shutdown_task();

        // Track spawned connection handlers for graceful shutdown
        let mut connection_tasks: JoinSet<()> = JoinSet::new();

        loop {
            tokio::select! {
                result = self.listener.accept() => {
                    match result {
                        Ok((stream, _addr)) => {
                            // Acquire a permit before spawning the connection handler.
                            // This limits concurrent connections to MAX_CONNECTIONS.
                            let permit = match self.connection_semaphore.clone().try_acquire_owned() {
                                Ok(permit) => permit,
                                Err(_) => {
                                    warn!(
                                        "Connection limit ({}) reached, rejecting new connection",
                                        MAX_CONNECTIONS
                                    );
                                    // Drop the stream to close the connection
                                    drop(stream);
                                    continue;
                                }
                            };

                            debug!("Accepted new connection");
                            let sessions = self.sessions.clone();
                            let shutdown = self.shutdown.clone();
                            connection_tasks.spawn(async move {
                                // Permit is held for the lifetime of the connection handler
                                let _permit = permit;
                                if let Err(e) = handle_connection(stream, sessions, shutdown).await {
                                    error!("Connection error: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            error!("Accept error: {}", e);
                        }
                    }
                }
                // Reap completed connection tasks to prevent unbounded growth
                Some(_) = connection_tasks.join_next(), if !connection_tasks.is_empty() => {
                    // Task completed, nothing to do (errors logged in handler)
                }
                _ = self.shutdown.notified() => {
                    info!("Shutdown signal received, waiting for in-flight connections");
                    break;
                }
            }
        }

        // Graceful shutdown: wait for in-flight connections with timeout
        if !connection_tasks.is_empty() {
            let pending = connection_tasks.len();
            info!(
                "Waiting for {} in-flight connection(s) to complete",
                pending
            );

            let shutdown_deadline = tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, async {
                while connection_tasks.join_next().await.is_some() {
                    // Keep draining until all tasks complete
                }
            })
            .await;

            if shutdown_deadline.is_err() {
                let remaining = connection_tasks.len();
                warn!(
                    "Graceful shutdown timed out after {:?}, aborting {} connection(s)",
                    GRACEFUL_SHUTDOWN_TIMEOUT, remaining
                );
                // JoinSet::abort_all() will cancel remaining tasks
                connection_tasks.abort_all();
            }
        }

        Ok(())
    }

    /// Spawn a background task that monitors for idle shutdown.
    ///
    /// The daemon will exit after IDLE_TIMEOUT (5 minutes) with no active sessions
    /// AND no active client connections. This prevents shutting down while a client
    /// is connected but hasn't spawned a session yet.
    ///
    /// Signals shutdown via Notify instead of calling exit(), allowing Drop to run.
    fn spawn_idle_shutdown_task(&self) {
        let sessions = self.sessions.clone();
        let shutdown = self.shutdown.clone();
        let semaphore = self.connection_semaphore.clone();

        tokio::spawn(async move {
            let mut idle_since: Option<Instant> = None;

            loop {
                tokio::time::sleep(IDLE_CHECK_INTERVAL).await;

                // Check both sessions AND active connections.
                // A client might be connected but not have spawned a session yet.
                let has_sessions = !sessions.is_empty().await;
                let has_connections = semaphore.available_permits() < MAX_CONNECTIONS;

                if has_sessions || has_connections {
                    // Activity detected, reset idle timer
                    if idle_since.is_some() {
                        if has_sessions {
                            debug!("Session activity detected, resetting idle timer");
                        } else {
                            debug!("Active connection detected, resetting idle timer");
                        }
                    }
                    idle_since = None;
                    continue;
                }

                // Truly idle: no sessions and no connections
                let idle_start = *idle_since.get_or_insert_with(Instant::now);

                if idle_start.elapsed() >= IDLE_TIMEOUT {
                    // Double-check to narrow race window
                    let still_has_sessions = !sessions.is_empty().await;
                    let still_has_connections = semaphore.available_permits() < MAX_CONNECTIONS;

                    if still_has_sessions || still_has_connections {
                        debug!("Activity detected during shutdown check, aborting shutdown");
                        idle_since = None;
                        continue;
                    }

                    info!(
                        "No activity for {} seconds, shutting down",
                        IDLE_TIMEOUT.as_secs()
                    );

                    // Kill any remaining sessions (defensive, should be none)
                    kill_all_sessions(&sessions).await;

                    // Signal main loop to exit (allows Drop to clean up files)
                    shutdown.notify_waiters();
                    break;
                }

                debug!(
                    "Idle for {} seconds (shutdown in {} seconds)",
                    idle_start.elapsed().as_secs(),
                    IDLE_TIMEOUT.saturating_sub(idle_start.elapsed()).as_secs()
                );
            }
        });
    }
}

/// Kill all active sessions during shutdown.
///
/// Used by both the shutdown command handler and the idle shutdown task.
async fn kill_all_sessions(sessions: &SessionManager) {
    let session_ids: Vec<_> = sessions
        .list_sessions()
        .await
        .iter()
        .map(|s| s.id.clone())
        .collect();

    for id in session_ids {
        let session_id = SessionId::from(id);
        if let Err(e) = sessions.kill_session(&session_id).await {
            warn!(
                "Failed to kill session {} during shutdown: {}",
                session_id, e
            );
        }
    }
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        // Clean up socket file on shutdown
        if self.socket_path.exists() && std::fs::remove_file(&self.socket_path).is_err() {
            warn!("Failed to remove socket on shutdown");
        }
        // Clean up PID file on shutdown
        if self.pid_path.exists() && std::fs::remove_file(&self.pid_path).is_err() {
            warn!("Failed to remove PID file on shutdown");
        }
    }
}

/// Check if a daemon process is still alive by reading its PID file.
///
/// Returns true if:
/// - PID file exists and contains a valid PID
/// - AND that process is still running (verified via kill(pid, 0))
fn is_daemon_alive(pid_path: &Path) -> bool {
    let pid_str = match std::fs::read_to_string(pid_path) {
        Ok(s) => s,
        Err(_) => return false,
    };

    let pid: i32 = match pid_str.trim().parse() {
        Ok(p) => p,
        Err(_) => return false,
    };

    // kill(pid, 0) checks if process exists without sending a signal.
    // SAFETY: libc::kill with signal 0 is a POSIX-defined no-op that only checks
    // whether the process exists and the caller has permission to signal it.
    // The pid is validated as a valid i32 above. No actual signal is delivered.
    unsafe { libc::kill(pid, 0) == 0 }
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
    shutdown: Arc<Notify>,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    loop {
        line.clear();

        // Read line with size limit to prevent memory DoS
        let bytes_read = read_line_bounded(&mut reader, &mut line, MAX_REQUEST_SIZE).await?;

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
    shutdown: Arc<Notify>,
) -> Response {
    debug!("Handling command: {:?}", request.command);

    match request.command {
        Command::Spawn {
            command,
            session_name,
            cwd,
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

        Command::ListSessions => handle_list_sessions(&request.id, &sessions).await,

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

        Command::Shutdown => handle_shutdown(&request.id, sessions, shutdown).await,
    }
}

struct SpawnRequest {
    command: Vec<String>,
    session_name: Option<String>,
    cwd: Option<String>,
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

    let size = build_spawn_term_size(cols, rows);
    let anchor = cwd
        .clone()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let resolved_workspace =
        match resolve_workspace(workspace.map(PathBuf::from), anchor, detect_git_root) {
            Ok(workspace) => workspace,
            Err(error) => return Response::error(request_id, error),
        };

    match sessions
        .create_session(
            command.clone(),
            session_name,
            size,
            cwd,
            resolved_workspace,
            term,
            colorterm,
        )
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
    if !path.exists() {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("Working directory '{}' does not exist", dir),
            "Provide an existing directory path, or omit --cwd to use the daemon's directory",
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
async fn handle_list_sessions(request_id: &str, sessions: &SessionManager) -> Response {
    let session_list = sessions.list_sessions().await;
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
    let session_id = match sessions.resolve_session(session.as_deref()).await {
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
    use std::time::{Duration, Instant};

    const POLL_INTERVAL_MS: u64 = 100;
    let timeout = Duration::from_millis(timeout_ms.unwrap_or(30000));
    let use_regex = regex.unwrap_or(false);

    // Resolve session first
    let session_id = match sessions.resolve_session(session.as_deref()).await {
        Ok(id) => id,
        Err(e) => return Response::error(request_id, e),
    };

    // Compile regex if needed.
    // Limit compiled pattern size to prevent slow compilation.
    let compiled_regex = if use_regex {
        match regex::RegexBuilder::new(&pattern)
            .size_limit(256 * 1024) // 256KB compiled size limit
            .build()
        {
            Ok(r) => Some(r),
            Err(e) => {
                return Response::error(
                    request_id,
                    ApiError::invalid_input_with_suggestion(
                        format!("Invalid regex pattern: {}", e),
                        "Check your regex syntax. Common issues: unescaped special chars, unbalanced parentheses, or pattern too complex.",
                    ),
                );
            }
        }
    } else {
        None
    };

    let start = Instant::now();

    // Poll loop
    loop {
        // Check timeout first
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Response::error(
                request_id,
                ApiError::command_failed_with_suggestion(
                    format!(
                        "Timeout waiting for '{}' after {}ms",
                        pattern,
                        elapsed.as_millis()
                    ),
                    "The pattern was not found within the timeout. Try increasing --timeout or check if the expected text actually appears.",
                ),
            );
        }

        // Get current screen text (no elements needed for wait_for)
        let snapshot = match sessions.get_snapshot_data(&session_id, false).await {
            Ok(data) => data,
            Err(e) => return Response::error(request_id, e),
        };

        // Check for match
        let matched = if let Some(ref re) = compiled_regex {
            re.find(&snapshot.text).map(|m| m.as_str().to_string())
        } else {
            // Plain text search
            if snapshot.text.contains(&pattern) {
                Some(pattern.clone())
            } else {
                None
            }
        };

        if let Some(matched_text) = matched {
            let elapsed_ms = start.elapsed().as_millis() as u64;
            debug!(
                "Found '{}' after {}ms in session {}",
                matched_text, elapsed_ms, session_id
            );
            return Response::success(
                request_id,
                ResponseData::WaitForResult {
                    found: true,
                    matched_text: Some(matched_text),
                    elapsed_ms,
                },
            );
        }

        // Wait before next poll
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// Handle shutdown command - gracefully stop the daemon.
///
/// Kills all sessions and signals the main run loop to exit.
/// The DaemonServer's Drop impl cleans up the socket and PID files.
async fn handle_shutdown(
    request_id: &str,
    sessions: Arc<SessionManager>,
    shutdown: Arc<Notify>,
) -> Response {
    info!("Received shutdown command, stopping daemon");

    // Spawn shutdown task to run after we return the response
    tokio::spawn(async move {
        // Kill all sessions first
        kill_all_sessions(&sessions).await;

        // Brief delay to allow response to flush before signaling shutdown
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Signal main loop to exit (allows Drop to clean up files)
        shutdown.notify_waiters();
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
