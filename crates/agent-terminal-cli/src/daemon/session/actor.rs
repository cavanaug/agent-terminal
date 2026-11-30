//! The reader and writer threads and the state they share with the
//! [`Session`] handle: the screen (emulator, query scanner, charset
//! translator) and the change generation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::{oneshot, watch};
use tracing::debug;

use agent_terminal_core::error::ApiError;

use crate::daemon::charset::CharsetTranslator;
use crate::daemon::pty::{ExitInfo, TermSize};
use crate::daemon::query::TerminalScanner;
use crate::daemon::terminal::TerminalEmulator;

use super::SessionStatus;

/// PTY read buffer size.
const READ_BUFFER_SIZE: usize = 64 * 1024;

/// How often the reader wakes from `poll()` to check its stop flag.
const READER_POLL_INTERVAL_MS: libc::c_int = 100;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) struct Screen {
    pub(super) emulator: TerminalEmulator,
    pub(super) scanner: TerminalScanner,
    pub(super) charset: CharsetTranslator,
    pub(super) size: TermSize,
    /// When the terminal state last changed; set under this lock together
    /// with the change itself, so a reader never sees new content with an
    /// old timestamp.
    pub(super) changed_at: Instant,
}

/// State shared between the session handle and its actor threads.
pub(super) struct Shared {
    pub(super) screen: Mutex<Screen>,
    pub(super) generation: watch::Sender<u64>,
    pub(super) status: Mutex<SessionStatus>,
    pub(super) last_input_hash: Mutex<Option<String>>,
    pub(super) reader_done: AtomicBool,
    pub(super) writer_done: AtomicBool,
    pub(super) child_reaped: AtomicBool,
    /// Set on close / TTL removal / drop: the reader exits at its next poll.
    pub(super) stop: AtomicBool,
}

impl Shared {
    /// Notify watchers. Call after updating `Screen::changed_at` (under
    /// the screen lock) and releasing the lock.
    pub(super) fn bump(&self) {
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

    pub(super) fn mark_exited(&self, exit: Option<ExitInfo>) {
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

pub(super) struct WriteJob {
    pub(super) bytes: Vec<u8>,
    pub(super) ack: Option<oneshot::Sender<Result<(), String>>>,
}

pub(super) fn spawn_thread(
    name: String,
    f: impl FnOnce() + Send + 'static,
) -> Result<(), ApiError> {
    std::thread::Builder::new()
        .name(name)
        .spawn(f)
        .map(|_| ())
        .map_err(|e| ApiError::internal(format!("Failed to start session thread: {e}")))
}

pub(super) fn reader_loop(
    mut reader: std::fs::File,
    shared: &Shared,
    replies: &std_mpsc::Sender<WriteJob>,
) {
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

pub(super) fn writer_loop(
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

pub(super) fn wait_reader_done(shared: &Shared, grace: Duration) -> bool {
    let until = Instant::now() + grace;
    while !shared.reader_done.load(Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    shared.reader_done.load(Ordering::SeqCst)
}
