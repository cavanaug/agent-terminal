//! Low-level PTY process plumbing: spawning a child on a fresh PTY, reaping it
//! and signalling its process group.
//!
//! The session actor that continuously reads the PTY lives in
//! [`crate::daemon::session`]; this module has no async code.

use std::fs::File;
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

/// Terminal size in columns and rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TermSize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

impl From<TermSize> for PtySize {
    fn from(size: TermSize) -> Self {
        PtySize {
            rows: size.rows,
            cols: size.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// A child process running on a freshly opened PTY.
pub struct SpawnedPty {
    pub master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    /// A private dup of the master fd, so the reader can `poll()` it and be
    /// stopped independently of other handles.
    pub reader: File,
    pub writer: Box<dyn Write + Send>,
    pub pid: Option<u32>,
}

/// Serialises `spawn_command`: portable-pty's `CommandBuilder::as_command`
/// may call the non-thread-safe `getpwuid()`, whose static buffer concurrent
/// spawns would otherwise corrupt.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// The current user's home directory and login shell from the passwd
/// database (via the re-entrant `getpwuid_r`), looked up once.
fn passwd_defaults() -> &'static (Option<String>, Option<String>) {
    static DEFAULTS: OnceLock<(Option<String>, Option<String>)> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        let mut buf = vec![0 as libc::c_char; 16 * 1024];
        // SAFETY: zeroed passwd is a valid out-parameter for getpwuid_r.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: all pointers are valid for the duration of the call and
        // `buf.len()` is the size of `buf`.
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut result,
            )
        };
        if rc != 0 || result.is_null() {
            return (None, None);
        }
        let field = |ptr: *const libc::c_char| {
            if ptr.is_null() {
                return None;
            }
            // SAFETY: getpwuid_r succeeded, so non-null fields point at
            // nul-terminated strings inside `buf`.
            let s = unsafe { std::ffi::CStr::from_ptr(ptr) };
            s.to_str()
                .ok()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        (field(pwd.pw_dir), field(pwd.pw_shell))
    })
}

/// Spawn `command` on a new PTY of `size`.
///
/// The child gets `env` (the daemon's own environment is not inherited),
/// plus `HOME` and `SHELL` from the passwd database when `env` lacks them,
/// and runs in `cwd` when given. The slave side is closed in the
/// daemon before returning so the reader sees EOF once the child (and any
/// process sharing its terminal) has gone.
pub fn spawn_pty(
    command: &[String],
    size: TermSize,
    cwd: Option<&str>,
    env: &[(String, String)],
) -> Result<SpawnedPty> {
    if command.is_empty() {
        anyhow::bail!("Command cannot be empty");
    }

    let pair = native_pty_system()
        .openpty(size.into())
        .context("Failed to open PTY")?;

    let mut cmd = CommandBuilder::new(&command[0]);
    cmd.args(&command[1..]);
    cmd.env_clear();
    for (key, value) in env {
        cmd.env(key, value);
    }
    let (home, shell) = passwd_defaults();
    for (key, default) in [("HOME", home), ("SHELL", shell)] {
        if let Some(value) = default {
            if !env.iter().any(|(k, _)| k == key) {
                cmd.env(key, value);
            }
        }
    }
    if let Some(dir) = cwd {
        cmd.cwd(dir);
    }

    let child = {
        let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        pair.slave
            .spawn_command(cmd)
            .context("Failed to spawn command")?
    };
    drop(pair.slave);

    let master_fd = pair
        .master
        .as_raw_fd()
        .context("PTY master has no file descriptor")?;
    // SAFETY: duplicating a valid fd owned by `pair.master`; the new fd is
    // owned exclusively by the returned File.
    let dup = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(std::io::Error::last_os_error()).context("Failed to dup PTY master");
    }
    // SAFETY: `dup` is a fresh, valid fd we own.
    let reader = File::from(unsafe { OwnedFd::from_raw_fd(dup) });
    let writer = pair
        .master
        .take_writer()
        .context("Failed to take PTY writer")?;
    let pid = child.process_id();

    Ok(SpawnedPty {
        master: pair.master,
        child,
        reader,
        writer,
        pid,
    })
}

/// How a child process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitInfo {
    /// Exit code when the process exited normally.
    pub code: Option<i32>,
    /// Signal name (e.g. `SIGTERM`) when the process was killed by a signal.
    pub signal: Option<String>,
}

impl ExitInfo {
    fn from_wait_status(status: libc::c_int) -> Self {
        if libc::WIFSIGNALED(status) {
            Self {
                code: None,
                signal: Some(signal_name(libc::WTERMSIG(status))),
            }
        } else {
            Self {
                code: Some(libc::WEXITSTATUS(status)),
                signal: None,
            }
        }
    }
}

/// Block until `pid` exits and reap it (no zombie is left behind).
///
/// Returns `None` if the process could not be waited on (e.g. it was already
/// reaped elsewhere).
pub fn wait_pid_blocking(pid: u32) -> Option<ExitInfo> {
    let pid = pid as libc::pid_t;
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: waitpid with a valid out-pointer; blocking is intended and
        // this is only ever called from a dedicated (non-tokio-worker) thread.
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc == pid {
            return Some(ExitInfo::from_wait_status(status));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return None;
    }
}

/// Fallback reaper for children without a pid.
pub fn wait_child_blocking(child: &mut (dyn Child + Send + Sync)) -> Option<ExitInfo> {
    child.wait().ok().map(|status| ExitInfo {
        code: if status.signal().is_some() {
            None
        } else {
            Some(status.exit_code() as i32)
        },
        signal: status.signal().map(str::to_string),
    })
}

/// Send `signal` to the process group led by `pid` (the PTY child is a session
/// leader, so its pgid is its pid), falling back to the process itself.
pub fn signal_group(pid: u32, signal: libc::c_int) {
    let pid = pid as libc::pid_t;
    if pid <= 0 {
        return;
    }
    // SAFETY: plain signal delivery; pid is positive so this never targets
    // "every process" (-1) or our own group (0).
    unsafe {
        if libc::killpg(pid, signal) != 0 {
            libc::kill(pid, signal);
        }
    }
}

/// Send `signal` to the process group `pgid` only - never to a lone pid.
/// Safe to use after the group leader has been reaped: a pgid cannot be
/// reused while any member of the group is alive.
pub fn signal_group_only(pgid: u32, signal: libc::c_int) {
    let pgid = pgid as libc::pid_t;
    if pgid > 0 {
        // SAFETY: plain signal delivery to a positive process-group id.
        unsafe {
            libc::killpg(pgid, signal);
        }
    }
}

/// Escalation used to stop a session: SIGHUP, then SIGTERM after 100 ms, then
/// SIGKILL after another 400 ms. The last entry's 2000 ms is not a delay
/// before another signal but the grace period for the kernel to deliver
/// SIGKILL and for the waiter thread to reap the child; if it is still not
/// reaped after that (e.g. stuck in uninterruptible sleep) we log and give up.
pub const KILL_ESCALATION: [(libc::c_int, Duration); 3] = [
    (libc::SIGHUP, Duration::from_millis(100)),
    (libc::SIGTERM, Duration::from_millis(400)),
    (libc::SIGKILL, Duration::from_millis(2000)),
];

/// Conventional name for a signal number (`SIGTERM`), or `SIG{n}`.
pub fn signal_name(signal: libc::c_int) -> String {
    let name = match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGCONT => "SIGCONT",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGWINCH => "SIGWINCH",
        libc::SIGSYS => "SIGSYS",
        _ => return format!("SIG{}", signal),
    };
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn path_env() -> Vec<(String, String)> {
        vec![(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )]
    }

    fn read_until(reader: &mut File, needle: &str) -> String {
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if String::from_utf8_lossy(&out).contains(needle) {
                        break;
                    }
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn spawn_echo_reads_output_and_reaps_exit_code() {
        let mut pty = spawn_pty(
            &["sh".into(), "-c".into(), "echo hello; exit 3".into()],
            TermSize::default(),
            None,
            &path_env(),
        )
        .expect("spawn");
        let out = read_until(&mut pty.reader, "hello");
        assert!(out.contains("hello"), "{out:?}");
        let exit = wait_pid_blocking(pty.pid.expect("pid")).expect("reaped");
        assert_eq!(
            exit,
            ExitInfo {
                code: Some(3),
                signal: None
            }
        );
    }

    #[test]
    fn spawn_uses_only_the_given_environment_and_cwd() {
        let mut env = path_env();
        env.push(("AT_PTY_TEST".into(), "given".into()));
        let mut pty = spawn_pty(
            &[
                "sh".into(),
                "-c".into(),
                "echo \"v=$AT_PTY_TEST u=${USER:-unset}\"; pwd".into(),
            ],
            TermSize::default(),
            Some("/tmp"),
            &env,
        )
        .expect("spawn");
        let out = read_until(&mut pty.reader, "tmp");
        assert!(out.contains("v=given u=unset"), "{out:?}");
        assert!(out.contains("tmp"), "{out:?}");
        wait_pid_blocking(pty.pid.unwrap());
    }

    #[test]
    fn spawn_fills_missing_home_and_shell() {
        let mut pty = spawn_pty(
            &[
                "sh".into(),
                "-c".into(),
                "echo \"h=${HOME:-unset} s=${SHELL:-unset} end\"".into(),
            ],
            TermSize::default(),
            None,
            &path_env(),
        )
        .expect("spawn");
        let out = read_until(&mut pty.reader, "end");
        assert!(!out.contains("h=unset"), "{out:?}");
        assert!(!out.contains("s=unset"), "{out:?}");
        wait_pid_blocking(pty.pid.unwrap());
    }

    #[test]
    fn signal_group_kills_and_reports_signal_name() {
        let pty = spawn_pty(
            &["sleep".into(), "30".into()],
            TermSize::default(),
            None,
            &path_env(),
        )
        .expect("spawn");
        let pid = pty.pid.unwrap();
        signal_group(pid, libc::SIGTERM);
        let exit = wait_pid_blocking(pid).expect("reaped");
        assert_eq!(exit.signal.as_deref(), Some("SIGTERM"));
        assert_eq!(exit.code, None);
    }

    #[test]
    fn signal_name_falls_back_to_number() {
        assert_eq!(signal_name(libc::SIGKILL), "SIGKILL");
        assert_eq!(signal_name(77), "SIG77");
    }
}
