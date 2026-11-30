//! Client for connecting to the daemon: auto-start, protocol handshake and
//! request timeouts.

use std::process::Stdio;
use std::time::{Duration, Instant};

use agent_terminal_core::error::{ApiError, ErrorCode};
use agent_terminal_core::protocol::{
    Command, Observe, Request, Response, ResponseData, SendPayload, SessionStatusKind,
    DEFAULT_TIMEOUT_MS, PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tracing::{debug, info};

use crate::daemon::paths::{RuntimePaths, INSTANCE_ENV_VAR, SOCKET_DIR_ENV_VAR};
use crate::daemon::server::lock_is_free;

/// Maximum time to wait for an auto-started daemon to accept connections.
const DAEMON_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// After the daemon we spawned exits (e.g. it lost the lock race), keep trying
/// to connect this long: the winner may still be binding.
const LOST_RACE_GRACE: Duration = Duration::from_secs(1);

/// Interval between connection attempts while a daemon starts.
const RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Budget for requests without their own timeout.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Slack added to a command's own timeout for the round trip.
const REQUEST_TIMEOUT_SLACK: Duration = Duration::from_secs(5);

/// Budget for the input write itself before observing starts (the daemon
/// gives up on a write the program does not read after 5 s).
const WRITE_BUDGET: Duration = Duration::from_secs(5);

/// How long to wait for an outdated daemon to go away after `Shutdown`.
const OLD_DAEMON_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Starts a daemon process for the given paths.
pub type DaemonStarter =
    dyn Fn(&RuntimePaths) -> std::io::Result<std::process::Child> + Send + Sync;

/// How long the client should wait for the daemon to answer `command`:
/// the command's own timeout plus 5 s for `wait`; for input commands the
/// observe timeout (when observing) plus the write budget and every
/// `--delay`; 15 s for everything else.
pub fn request_timeout(command: &Command) -> Duration {
    let ms = Duration::from_millis;
    let input = |observe: &Observe, delay: Duration| {
        let base = if observe.waits() {
            ms(observe.timeout_ms()) + REQUEST_TIMEOUT_SLACK + WRITE_BUDGET
        } else {
            DEFAULT_REQUEST_TIMEOUT
        };
        base + delay
    };
    match command {
        Command::Wait { timeout_ms, .. } => {
            ms(timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)) + REQUEST_TIMEOUT_SLACK
        }
        Command::Send {
            payload,
            delay_ms,
            observe,
            ..
        } => {
            let steps = match payload {
                SendPayload::Notation { text } => text.chars().count(),
                SendPayload::Text { .. } => 0,
                SendPayload::Keys { keys, repeat } => {
                    keys.iter()
                        .map(|k| k.split_whitespace().count())
                        .sum::<usize>()
                        * *repeat as usize
                }
            };
            input(observe, ms(u64::from(*delay_ms) * steps as u64))
        }
        Command::Click { observe, .. }
        | Command::Scroll { observe, .. }
        | Command::Resize { observe, .. } => input(observe, Duration::ZERO),
        _ => DEFAULT_REQUEST_TIMEOUT,
    }
}

/// Spawn `agent-terminal daemon --instance NAME`, detached.
pub fn spawn_daemon_process(paths: &RuntimePaths) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;

    let exe = std::env::current_exe()?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("daemon")
        .arg("--instance")
        .arg(&paths.instance)
        .env(SOCKET_DIR_ENV_VAR, &paths.dir)
        .env(INSTANCE_ENV_VAR, &paths.instance)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid() is async-signal-safe; it detaches the daemon from the
    // caller's session and controlling terminal (no SIGHUP/SIGINT from it).
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// What the daemon said to `Hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handshake {
    Compatible,
    Mismatch {
        protocol: u32,
        running: usize,
    },
    /// A daemon from before protocol versioning: it does not understand
    /// `Hello`. `running` is its running-session count, if it could be read.
    Legacy {
        running: Option<usize>,
    },
}

/// Hint for a pre-versioning daemon that is not stopped automatically
/// (it has running sessions, or it could not say how many).
pub fn legacy_daemon_hint(running: Option<usize>) -> String {
    let sessions = match running {
        Some(n) => format!(" ({n} sessions)"),
        None => String::new(),
    };
    format!(
        "an older agent-terminal daemon is running{sessions}; run `agent-terminal stop` to stop it (this kills its sessions)"
    )
}

/// `PROTOCOL_MISMATCH` for a daemon that predates `Hello`.
fn legacy_daemon_error(paths: &RuntimePaths, running: Option<usize>) -> ApiError {
    let sessions = match running {
        Some(n) => format!(" and has {n} running session(s)"),
        None => String::new(),
    };
    ApiError::new(
        ErrorCode::ProtocolMismatch,
        format!(
            "The daemon at {} is from an older agent-terminal release (it does not answer the version handshake){sessions}",
            paths.socket.display()
        ),
        Some(legacy_daemon_hint(running)),
    )
}

/// How many stale reply lines (left over from an earlier request) a request
/// skips before giving up on the connection.
const MAX_STALE_REPLIES: usize = 16;

/// Client for communicating with the daemon.
pub struct DaemonClient {
    stream: BufReader<UnixStream>,
    /// Set once the connection's request/reply pairing can no longer be
    /// trusted (a transport error or a timed-out request whose reply may
    /// still arrive); the connection must then be discarded.
    poisoned: bool,
}

impl DaemonClient {
    /// Connect to the daemon for `paths`, starting it if necessary, and check
    /// that it speaks our protocol version.
    pub async fn connect(paths: &RuntimePaths) -> Result<Self, ApiError> {
        Self::connect_with(paths, &spawn_daemon_process).await
    }

    /// Connect to an already-running daemon without starting one or checking
    /// its protocol (used by `stop`). Returns `None` if no daemon is listening.
    pub async fn connect_existing(paths: &RuntimePaths) -> Option<Self> {
        UnixStream::connect(&paths.socket)
            .await
            .ok()
            .map(Self::from_stream)
    }

    /// [`DaemonClient::connect`] with an injectable daemon starter.
    pub async fn connect_with(
        paths: &RuntimePaths,
        starter: &DaemonStarter,
    ) -> Result<Self, ApiError> {
        paths.ensure_dir()?;

        let mut client = Self::connect_or_start(paths, starter).await?;
        match client.handshake().await? {
            Handshake::Compatible => return Ok(client),
            Handshake::Legacy { running: Some(0) } => {
                info!("Replacing idle pre-versioning daemon");
                client.replace_idle_daemon(paths).await?;
            }
            Handshake::Legacy { running } => return Err(legacy_daemon_error(paths, running)),
            Handshake::Mismatch { protocol, running } if running > 0 => {
                return Err(ApiError::protocol_mismatch(
                    PROTOCOL_VERSION,
                    protocol,
                    running,
                ));
            }
            Handshake::Mismatch { protocol, .. } => {
                info!(
                    "Replacing idle daemon speaking protocol {} with protocol {}",
                    protocol, PROTOCOL_VERSION
                );
                client.replace_idle_daemon(paths).await?;
            }
        }

        let mut client = Self::connect_or_start(paths, starter).await?;
        match client.handshake().await? {
            Handshake::Compatible => Ok(client),
            Handshake::Mismatch { protocol, running } => Err(ApiError::protocol_mismatch(
                PROTOCOL_VERSION,
                protocol,
                running,
            )),
            Handshake::Legacy { running } => Err(legacy_daemon_error(paths, running)),
        }
    }

    fn from_stream(stream: UnixStream) -> Self {
        Self {
            stream: BufReader::new(stream),
            poisoned: false,
        }
    }

    /// Whether this connection must be dropped and a new one opened.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    async fn connect_or_start(
        paths: &RuntimePaths,
        starter: &DaemonStarter,
    ) -> Result<Self, ApiError> {
        if let Ok(stream) = UnixStream::connect(&paths.socket).await {
            debug!("Connected to existing daemon");
            return Ok(Self::from_stream(stream));
        }
        info!("Daemon not running, starting it");
        let child = starter(paths).map_err(|e| {
            ApiError::daemon_unavailable(format!("Failed to start daemon process: {e}"))
        })?;
        let stream = wait_for_daemon(paths, child).await?;
        Ok(Self::from_stream(stream))
    }

    /// Send `Hello` and classify the reply. Transport failures are errors;
    /// any reply that is not a v1 `Hello` (an error envelope, an old error
    /// code, unparseable JSON) means a pre-versioning daemon.
    async fn handshake(&mut self) -> Result<Handshake, ApiError> {
        let raw = self
            .request_raw(
                Request::new(uuid::Uuid::new_v4().to_string(), Command::Hello),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await?;
        match serde_json::from_str::<Response>(&raw) {
            Ok(Response {
                data:
                    Some(ResponseData::Hello {
                        protocol, running, ..
                    }),
                ..
            }) => Ok(if protocol == PROTOCOL_VERSION {
                Handshake::Compatible
            } else {
                Handshake::Mismatch { protocol, running }
            }),
            // Our own daemon at its connection limit.
            Ok(Response {
                error: Some(err), ..
            }) if err.code == ErrorCode::DaemonUnavailable => Err(err),
            _ => Ok(Handshake::Legacy {
                running: self.legacy_running_sessions().await,
            }),
        }
    }

    /// Ask a pre-versioning daemon how many sessions it runs, with a
    /// read-only command every version knows. `None` if it cannot say.
    async fn legacy_running_sessions(&mut self) -> Option<usize> {
        let response = self
            .request_with_timeout(
                Request::new(uuid::Uuid::new_v4().to_string(), Command::ListSessions),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await
            .ok()?;
        match response.data {
            Some(ResponseData::Sessions { sessions }) => Some(
                sessions
                    .iter()
                    .filter(|s| s.status == SessionStatusKind::Running)
                    .count(),
            ),
            _ => None,
        }
    }

    /// Ask an idle, outdated daemon to shut down, then wait until its socket
    /// is gone and the instance lock is free before a new daemon is started.
    ///
    /// Remaining window: between our probe releasing the lock and the new
    /// daemon taking it, another client may start a daemon too; the flock
    /// makes exactly one of them win, so this is benign. Pre-versioning
    /// daemons never take the lock; for them only the socket check applies.
    async fn replace_idle_daemon(mut self, paths: &RuntimePaths) -> Result<(), ApiError> {
        let _ = self
            .request_with_timeout(
                Request::new(uuid::Uuid::new_v4().to_string(), Command::Shutdown),
                DEFAULT_REQUEST_TIMEOUT,
            )
            .await;
        drop(self);
        let start = Instant::now();
        while paths.socket.exists() || !lock_is_free(&paths.lock) {
            if start.elapsed() > OLD_DAEMON_EXIT_TIMEOUT {
                return Err(ApiError::daemon_unavailable(format!(
                    "Outdated daemon did not shut down within {}s",
                    OLD_DAEMON_EXIT_TIMEOUT.as_secs()
                )));
            }
            tokio::time::sleep(RETRY_INTERVAL).await;
        }
        Ok(())
    }

    /// Send a request and wait for the response, with a timeout derived from
    /// the command (see [`request_timeout`]).
    pub async fn request(&mut self, request: Request) -> Result<Response, ApiError> {
        let budget = request_timeout(&request.command);
        self.request_with_timeout(request, budget).await
    }

    /// Send a request and wait for a response with a custom timeout.
    pub async fn request_with_timeout(
        &mut self,
        request: Request,
        timeout: Duration,
    ) -> Result<Response, ApiError> {
        let line = self.request_raw(request, timeout).await?;
        serde_json::from_str(&line).map_err(|e| {
            ApiError::daemon_unavailable(format!("Unreadable response from daemon: {e}"))
        })
    }

    /// Send a request and return the raw response line.
    ///
    /// Reply lines carrying another request's id (a late reply to an
    /// earlier, timed-out request) are skipped. A timeout or transport error
    /// poisons the client.
    async fn request_raw(
        &mut self,
        request: Request,
        timeout: Duration,
    ) -> Result<String, ApiError> {
        if self.poisoned {
            return Err(ApiError::daemon_unavailable(
                "Connection to daemon is no longer usable",
            ));
        }
        let result = self.exchange(request, timeout).await;
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    async fn exchange(&mut self, request: Request, timeout: Duration) -> Result<String, ApiError> {
        let mut line = serde_json::to_string(&request)
            .map_err(|e| ApiError::internal(format!("Failed to serialize request: {e}")))?;
        line.push('\n');
        debug!("Sending: {}", line.trim_end());

        let lost = |e: std::io::Error| {
            ApiError::daemon_unavailable(format!("Lost connection to daemon: {e}"))
        };
        self.stream
            .get_mut()
            .write_all(line.as_bytes())
            .await
            .map_err(lost)?;

        let deadline = tokio::time::Instant::now() + timeout;
        for _ in 0..=MAX_STALE_REPLIES {
            let mut response_line = String::new();
            let read = tokio::time::timeout_at(deadline, self.stream.read_line(&mut response_line))
                .await
                .map_err(|_| {
                    ApiError::timeout(
                        format!(
                            "No response from daemon within {}ms",
                            timeout.as_millis()
                        ),
                        "The daemon may be overloaded or stuck; check its log or run 'agent-terminal stop'",
                    )
                })?
                .map_err(lost)?;
            if read == 0 {
                return Err(ApiError::daemon_unavailable(
                    "Daemon closed the connection unexpectedly",
                ));
            }
            debug!("Received: {}", response_line.trim());
            if is_reply_to(&response_line, &request.id) {
                return Ok(response_line);
            }
            debug!("Skipping stale reply");
        }
        Err(ApiError::daemon_unavailable(
            "Daemon sent too many replies to other requests",
        ))
    }
}

/// Whether `line` answers the request `id`. Replies without a usable id
/// (unparseable JSON, or `"unknown"` for requests the daemon could not
/// parse) are taken as answers, since nothing else could claim them.
fn is_reply_to(line: &str, id: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(value) => match value.get("id").and_then(|v| v.as_str()) {
            Some(reply_id) => reply_id == id || reply_id == "unknown",
            None => true,
        },
        Err(_) => true,
    }
}

/// Poll `connect()` every 25 ms for up to 5 s. If the spawned daemon exits
/// (e.g. another one won the lock), keep trying for up to 1 s more.
async fn wait_for_daemon(
    paths: &RuntimePaths,
    mut child: std::process::Child,
) -> Result<UnixStream, ApiError> {
    let start = Instant::now();
    let mut exited: Option<(Instant, std::process::ExitStatus)> = None;

    loop {
        if let Ok(stream) = UnixStream::connect(&paths.socket).await {
            debug!("Connected to daemon after {:?}", start.elapsed());
            return Ok(stream);
        }
        if exited.is_none() {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some((Instant::now(), status));
            }
        }
        if let Some((at, status)) = exited {
            if at.elapsed() >= LOST_RACE_GRACE {
                return Err(ApiError::daemon_unavailable(format!(
                    "Daemon exited ({}) without accepting connections; see {}",
                    status,
                    paths.log.display()
                )));
            }
        }
        if start.elapsed() >= DAEMON_STARTUP_TIMEOUT {
            return Err(ApiError::daemon_unavailable(format!(
                "Daemon did not accept connections within {}s; see {}",
                DAEMON_STARTUP_TIMEOUT.as_secs(),
                paths.log.display()
            )));
        }
        tokio::time::sleep(RETRY_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::paths::DirOrigin;
    use crate::daemon::server::DaemonServer;
    use agent_terminal_core::protocol::WaitCondition;
    use std::sync::{Arc, Mutex};
    use tokio::net::UnixListener;

    fn temp_paths(dir: &std::path::Path) -> RuntimePaths {
        RuntimePaths::in_dir("test", dir.to_path_buf(), DirOrigin::UserSupplied)
    }

    fn no_start(_: &RuntimePaths) -> std::io::Result<std::process::Child> {
        Err(std::io::Error::other("auto-start disabled in test"))
    }

    #[test]
    fn request_timeout_derivation() {
        let s = Duration::from_secs;
        assert_eq!(request_timeout(&Command::ListSessions), s(15));
        assert_eq!(
            request_timeout(&Command::Diff {
                session: None,
                update_baseline: true,
            }),
            s(15)
        );
        let wait = |t| Command::Wait {
            session: None,
            condition: WaitCondition {
                text: Some("x".into()),
                ..WaitCondition::default()
            },
            timeout_ms: t,
            snapshot: None,
        };
        assert_eq!(request_timeout(&wait(Some(120_000))), s(125));
        assert_eq!(request_timeout(&wait(Some(35_000))), s(40));
        assert_eq!(request_timeout(&wait(None)), s(35));
        let press = |delay_ms, observe| Command::Send {
            session: None,
            payload: SendPayload::Keys {
                keys: vec!["a b".into(), "c".into()],
                repeat: 2,
            },
            delay_ms,
            observe,
        };
        assert_eq!(request_timeout(&press(1000, Observe::default())), s(21));
        let until = Observe {
            until: Some("x".into()),
            timeout_ms: Some(60_000),
            ..Observe::default()
        };
        assert_eq!(request_timeout(&press(0, until.clone())), s(70));
        let settle = Observe {
            settle_ms: Some(100),
            ..Observe::default()
        };
        assert_eq!(request_timeout(&press(0, settle)), s(40));
        let resize = Command::Resize {
            cols: 10,
            rows: 10,
            session: None,
            observe: until,
        };
        assert_eq!(request_timeout(&resize), s(70));
    }

    #[tokio::test]
    async fn connects_to_running_daemon_with_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        let server = DaemonServer::bind_to(paths.socket.clone(), paths.pid.clone())
            .await
            .expect("bind");
        let stop = server.shutdown_signal();
        let handle = tokio::spawn(async move { server.run().await });

        let mut client = DaemonClient::connect_with(&paths, &no_start)
            .await
            .expect("connect");
        let response = client
            .request(Request::new("client-test-1", Command::ListSessions))
            .await
            .expect("request");
        assert!(response.success);
        assert_eq!(response.id, "client-test-1");

        stop.trigger();
        handle.await.unwrap().unwrap();
        assert!(!paths.socket.exists(), "socket removed on shutdown");
    }

    #[tokio::test]
    async fn missing_daemon_and_failed_start_is_daemon_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let err = DaemonClient::connect_with(&temp_paths(dir.path()), &no_start)
            .await
            .err()
            .expect("must fail");
        assert_eq!(err.code, ErrorCode::DaemonUnavailable);
    }

    /// A fake daemon that answers `Hello` with a given protocol/running count
    /// and records every command it receives. Removes its socket on Shutdown.
    async fn fake_daemon(
        paths: &RuntimePaths,
        protocol: u32,
        running: usize,
    ) -> Arc<Mutex<Vec<String>>> {
        let listener = UnixListener::bind(&paths.socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let socket = paths.socket.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let req: Request = serde_json::from_str(&line).unwrap();
                    line.clear();
                    let action = serde_json::to_value(&req.command).unwrap()["action"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    seen2.lock().unwrap().push(action.clone());
                    let response = match req.command {
                        Command::Hello => Response::success(
                            req.id,
                            ResponseData::Hello {
                                protocol,
                                version: "0.0.0".into(),
                                pid: 1,
                                sessions: running,
                                running,
                            },
                        ),
                        _ => Response::success(
                            req.id,
                            ResponseData::Ok {
                                message: "ok".into(),
                            },
                        ),
                    };
                    let mut out = serde_json::to_string(&response).unwrap();
                    out.push('\n');
                    stream.get_mut().write_all(out.as_bytes()).await.unwrap();
                    if action == "shutdown" {
                        let _ = std::fs::remove_file(&socket);
                        return;
                    }
                }
            }
        });
        seen
    }

    /// A pre-versioning daemon: answers every line with `reply(action)` (raw
    /// JSON, `{ID}` replaced by the request id) and records the actions it saw.
    /// Removes its socket on `shutdown`.
    async fn legacy_daemon(
        paths: &RuntimePaths,
        reply: fn(&str) -> String,
    ) -> Arc<Mutex<Vec<String>>> {
        let listener = UnixListener::bind(&paths.socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let socket = paths.socket.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
                    line.clear();
                    let action = value["command"]["action"].as_str().unwrap().to_string();
                    seen2.lock().unwrap().push(action.clone());
                    let id = value["id"].as_str().unwrap();
                    let mut out = reply(&action).replace("{ID}", id);
                    out.push('\n');
                    stream.get_mut().write_all(out.as_bytes()).await.unwrap();
                    if action == "shutdown" {
                        let _ = std::fs::remove_file(&socket);
                        return;
                    }
                }
            }
        });
        seen
    }

    #[tokio::test]
    async fn legacy_daemon_without_session_counts_is_a_mismatch_and_is_not_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        // The old daemon rejects `hello` (and, here, everything else) with
        // its old envelope and an error code this client does not know.
        let seen = legacy_daemon(&paths, |_| {
            r#"{"id":"unknown","success":false,"error":{"code":"COMMAND_FAILED","message":"Invalid JSON request: unknown variant `hello`","suggestion":"x"}}"#.to_string()
        })
        .await;
        let starter = |_: &RuntimePaths| -> std::io::Result<std::process::Child> {
            panic!("must not start a daemon")
        };
        let err = DaemonClient::connect_with(&paths, &starter)
            .await
            .err()
            .expect("legacy daemon must be refused");
        assert_eq!(err.code, ErrorCode::ProtocolMismatch);
        assert_eq!(
            err.suggestion.as_deref(),
            Some("an older agent-terminal daemon is running; run `agent-terminal stop` to stop it (this kills its sessions)")
        );
        assert!(
            err.message.contains("older agent-terminal release"),
            "{}",
            err.message
        );
        assert_eq!(*seen.lock().unwrap(), vec!["hello", "list_sessions"]);
        assert!(paths.socket.exists(), "the old daemon is left running");
    }

    #[tokio::test]
    async fn legacy_daemon_reports_its_running_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        let seen = legacy_daemon(&paths, |action| match action {
            "list_sessions" => r#"{"id":"{ID}","success":true,"data":{"type":"sessions","sessions":[{"id":"a","name":"x","command":["sh"],"created_at":"t"},{"id":"b","name":null,"command":["vim"],"created_at":"t"}]}}"#.to_string(),
            _ => r#"{"id":"unknown","success":false,"error":{"code":"INVALID_INPUT","message":"Invalid JSON request","suggestion":"x"}}"#.to_string(),
        })
        .await;
        let err = DaemonClient::connect_with(&paths, &no_start)
            .await
            .err()
            .expect("legacy daemon must be refused");
        assert_eq!(err.code, ErrorCode::ProtocolMismatch);
        assert!(
            err.message.contains("2 running session(s)"),
            "{}",
            err.message
        );
        assert_eq!(
            err.suggestion.as_deref(),
            Some("an older agent-terminal daemon is running (2 sessions); run `agent-terminal stop` to stop it (this kills its sessions)")
        );
        assert!(!seen.lock().unwrap().contains(&"shutdown".to_string()));
    }

    #[tokio::test]
    async fn protocol_mismatch_with_running_sessions_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        let seen = fake_daemon(&paths, PROTOCOL_VERSION + 1, 2).await;

        let err = DaemonClient::connect_with(&paths, &no_start)
            .await
            .err()
            .expect("mismatch must fail");
        assert_eq!(err.code, ErrorCode::ProtocolMismatch);
        assert_eq!(
            err.suggestion.as_deref(),
            Some("run 'agent-terminal stop' (kills 2 sessions)")
        );
        assert_eq!(*seen.lock().unwrap(), vec!["hello"]);
    }

    #[tokio::test]
    async fn protocol_mismatch_without_running_sessions_replaces_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        let seen = fake_daemon(&paths, PROTOCOL_VERSION + 1, 0).await;

        let started = Arc::new(Mutex::new(0));
        let started2 = started.clone();
        let starter = move |_: &RuntimePaths| {
            *started2.lock().unwrap() += 1;
            Err(std::io::Error::other("no real daemon in tests"))
        };
        let err = DaemonClient::connect_with(&paths, &starter)
            .await
            .err()
            .expect("replacement start fails in test");
        assert_eq!(err.code, ErrorCode::DaemonUnavailable);
        assert_eq!(*seen.lock().unwrap(), vec!["hello", "shutdown"]);
        assert_eq!(*started.lock().unwrap(), 1, "a new daemon was started");
    }

    #[tokio::test]
    async fn idle_legacy_daemon_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        let seen = legacy_daemon(&paths, |action| match action {
            "list_sessions" => r#"{"id":"{ID}","success":true,"data":{"type":"sessions","sessions":[]}}"#.to_string(),
            "shutdown" => r#"{"id":"{ID}","success":true,"data":{"type":"ok","message":"bye"}}"#.to_string(),
            _ => r#"{"id":"unknown","success":false,"error":{"code":"INVALID_INPUT","message":"Invalid JSON request","suggestion":"x"}}"#.to_string(),
        })
        .await;
        let started = Arc::new(Mutex::new(0));
        let started2 = started.clone();
        let starter = move |_: &RuntimePaths| {
            *started2.lock().unwrap() += 1;
            Err(std::io::Error::other("no real daemon in tests"))
        };
        let err = DaemonClient::connect_with(&paths, &starter)
            .await
            .err()
            .expect("replacement start fails in test");
        assert_eq!(err.code, ErrorCode::DaemonUnavailable);
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["hello", "list_sessions", "shutdown"]
        );
        assert_eq!(*started.lock().unwrap(), 1, "a new daemon was started");
    }

    /// A daemon that answers the first request only after `delay`, then
    /// every later request immediately, echoing each request's id.
    async fn slow_first_reply_daemon(paths: &RuntimePaths, delay: Duration) {
        let listener = UnixListener::bind(&paths.socket).unwrap();
        tokio::spawn(async move {
            let mut first = true;
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let req: Request = serde_json::from_str(&line).unwrap();
                    line.clear();
                    if std::mem::take(&mut first) {
                        tokio::time::sleep(delay).await;
                    }
                    let response = Response::success(
                        req.id,
                        ResponseData::Ok {
                            message: "ok".into(),
                        },
                    );
                    let mut out = serde_json::to_string(&response).unwrap();
                    out.push('\n');
                    let _ = stream.get_mut().write_all(out.as_bytes()).await;
                }
            }
        });
    }

    #[tokio::test]
    async fn timed_out_request_poisons_the_client() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        slow_first_reply_daemon(&paths, Duration::from_millis(300)).await;
        let mut client = DaemonClient::connect_existing(&paths).await.unwrap();
        let err = client
            .request_with_timeout(
                Request::new("slow", Command::ListSessions),
                Duration::from_millis(50),
            )
            .await
            .expect_err("times out");
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(client.is_poisoned());
        let err = client
            .request(Request::new("next", Command::ListSessions))
            .await
            .expect_err("poisoned client refuses requests");
        assert_eq!(err.code, ErrorCode::DaemonUnavailable);
    }

    #[tokio::test]
    async fn stale_replies_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let paths = temp_paths(dir.path());
        slow_first_reply_daemon(&paths, Duration::from_millis(200)).await;
        let mut client = DaemonClient::connect_existing(&paths).await.unwrap();
        // Bypass poisoning to simulate a late reply still in the socket.
        let _ = client
            .exchange(
                Request::new("slow", Command::ListSessions),
                Duration::from_millis(20),
            )
            .await;
        let response = client
            .request(Request::new("next", Command::ListSessions))
            .await
            .expect("reply");
        assert_eq!(response.id, "next");
        assert!(!client.is_poisoned());
    }

    #[test]
    fn reply_matching() {
        assert!(is_reply_to(r#"{"id":"a"}"#, "a"));
        assert!(!is_reply_to(r#"{"id":"b"}"#, "a"));
        assert!(is_reply_to(r#"{"id":"unknown"}"#, "a"));
        assert!(is_reply_to("garbage", "a"));
    }
}
