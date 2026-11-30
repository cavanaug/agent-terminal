//! Process lifecycle: status, termination, reaping the child, and removing
//! exited sessions after their TTL.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use portable_pty::Child;
use tracing::{debug, info, warn};

use agent_terminal_core::error::ApiError;

use crate::daemon::pty;

use super::actor::{lock, wait_reader_done, Shared};
use super::{Session, SessionId, SessionManager};

/// Exited sessions are removed automatically this long after their process
/// exits (or earlier by an explicit kill/close).
pub const EXITED_SESSION_TTL: Duration = Duration::from_secs(10 * 60);

/// How long the waiter gives the reader to drain final output after the child
/// exits (a grandchild may keep the PTY open, so EOF is not guaranteed).
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// How often the exited-session reaper runs.
const REAPER_INTERVAL: Duration = Duration::from_secs(5);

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

impl Session {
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

    /// Stop the actor threads: the reader exits at its next poll (even if a
    /// grandchild keeps the PTY open) and the writer once the last handle to
    /// this session is dropped. Idempotent; does not signal the child.
    pub fn stop_io(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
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

pub(super) fn waiter_loop(
    mut child: Box<dyn Child + Send + Sync>,
    pid: Option<u32>,
    shared: &Shared,
) {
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

impl SessionManager {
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
