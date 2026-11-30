//! Runtime directory and per-instance file paths.
//!
//! An *instance* selects one daemon (and therefore one socket). It comes from
//! the global `--instance` flag or `AGENT_TERMINAL_INSTANCE`, default
//! `default`. Invalid names are an error, never silently mapped.
//!
//! Runtime directory priority:
//! 1. `AGENT_TERMINAL_SOCKET_DIR` (explicit override; must be ours if it exists)
//! 2. `$XDG_RUNTIME_DIR/agent-terminal`
//! 3. `$TMPDIR/agent-terminal-$UID` (fallback `/tmp/agent-terminal-$UID`)
//!
//! Per-instance files: `{instance}.sock`, `.lock`, `.pid`, `.log`.

use std::env;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use agent_terminal_core::error::ApiError;

pub const INSTANCE_ENV_VAR: &str = "AGENT_TERMINAL_INSTANCE";
pub const SOCKET_DIR_ENV_VAR: &str = "AGENT_TERMINAL_SOCKET_DIR";
const XDG_RUNTIME_DIR_ENV_VAR: &str = "XDG_RUNTIME_DIR";
const TMPDIR_ENV_VAR: &str = "TMPDIR";
const XDG_RUNTIME_SUBDIR: &str = "agent-terminal";
pub const DEFAULT_INSTANCE: &str = "default";
const MAX_INSTANCE_LEN: usize = 64;

/// Validate an instance name: `[A-Za-z0-9_-]{1,64}`, not starting with `-`.
pub fn validate_instance_name(name: &str) -> Result<(), ApiError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_INSTANCE_LEN
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(ApiError::invalid_input_with_suggestion(
            format!("Invalid instance name '{}'", name.escape_debug()),
            "Instance names use 1-64 letters, digits, '-' or '_' and must not start with '-' (set via --instance or AGENT_TERMINAL_INSTANCE)",
        ))
    }
}

/// Pick the instance: explicit flag, else `AGENT_TERMINAL_INSTANCE`, else
/// `default`. The result is validated.
pub fn resolve_instance(flag: Option<&str>) -> Result<String, ApiError> {
    let name = match flag {
        Some(name) => name.to_string(),
        None => env::var(INSTANCE_ENV_VAR).unwrap_or_else(|_| DEFAULT_INSTANCE.to_string()),
    };
    validate_instance_name(&name)?;
    Ok(name)
}

/// Where the runtime directory comes from (decides how strictly it is checked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirOrigin {
    /// `AGENT_TERMINAL_SOCKET_DIR`: require ownership, never chmod.
    UserSupplied,
    /// A directory agent-terminal owns: require ownership and mode 0700.
    Owned,
}

fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// Resolve the runtime directory from the environment.
pub fn resolve_runtime_dir() -> (PathBuf, DirOrigin) {
    if let Some(dir) = non_empty_env(SOCKET_DIR_ENV_VAR) {
        return (PathBuf::from(dir), DirOrigin::UserSupplied);
    }
    if let Some(dir) = non_empty_env(XDG_RUNTIME_DIR_ENV_VAR) {
        return (
            PathBuf::from(dir).join(XDG_RUNTIME_SUBDIR),
            DirOrigin::Owned,
        );
    }
    let tmp = non_empty_env(TMPDIR_ENV_VAR).unwrap_or_else(|| "/tmp".to_string());
    (
        PathBuf::from(tmp).join(format!("agent-terminal-{}", current_uid())),
        DirOrigin::Owned,
    )
}

/// Create (mode 0700) and validate the runtime directory.
///
/// Rejects symlinks, non-directories and directories owned by another user.
/// For directories we own the mode must be 0700 (an existing one with looser
/// permissions is tightened); a user-supplied directory is never chmod'ed.
pub fn ensure_runtime_dir(dir: &Path, origin: DirOrigin) -> Result<(), ApiError> {
    let unsafe_dir = |why: String| {
        ApiError::daemon_unavailable(format!(
            "Refusing to use runtime directory {}: {}",
            dir.display(),
            why
        ))
    };

    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
    {
        Ok(()) => {}
        Err(e) => return Err(unsafe_dir(format!("cannot create it ({e})"))),
    }

    let meta =
        std::fs::symlink_metadata(dir).map_err(|e| unsafe_dir(format!("cannot stat it ({e})")))?;
    if meta.file_type().is_symlink() {
        return Err(unsafe_dir("it is a symlink".into()));
    }
    if !meta.is_dir() {
        return Err(unsafe_dir("it is not a directory".into()));
    }
    if meta.uid() != current_uid() {
        return Err(unsafe_dir(format!(
            "it is owned by uid {}, not {}",
            meta.uid(),
            current_uid()
        )));
    }
    if origin == DirOrigin::Owned && meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| unsafe_dir(format!("cannot restrict its permissions ({e})")))?;
    }
    Ok(())
}

/// Files belonging to one daemon instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub instance: String,
    pub dir: PathBuf,
    pub origin: DirOrigin,
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub pid: PathBuf,
    pub log: PathBuf,
}

impl RuntimePaths {
    /// Paths for `instance` (must already be validated) under the resolved
    /// runtime directory. Does not touch the filesystem.
    pub fn for_instance(instance: &str) -> Self {
        let (dir, origin) = resolve_runtime_dir();
        Self::in_dir(instance, dir, origin)
    }

    pub fn in_dir(instance: &str, dir: PathBuf, origin: DirOrigin) -> Self {
        Self {
            instance: instance.to_string(),
            socket: dir.join(format!("{instance}.sock")),
            lock: dir.join(format!("{instance}.lock")),
            pid: dir.join(format!("{instance}.pid")),
            log: dir.join(format!("{instance}.log")),
            dir,
            origin,
        }
    }

    /// Create and validate the runtime directory.
    pub fn ensure_dir(&self) -> Result<(), ApiError> {
        ensure_runtime_dir(&self.dir, self.origin)
    }
}

pub fn history_root(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".agent-terminal").join("snapshots")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::error::ErrorCode;
    use std::sync::Mutex;

    // Serialises tests that manipulate environment variables.
    static ENV_MUTEX: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        vars: Vec<(String, Option<String>)>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn new(var_names: &[&str]) -> Self {
            let lock = ENV_MUTEX
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let vars = var_names
                .iter()
                .map(|name| (name.to_string(), env::var(name).ok()))
                .collect();
            Self { vars, _lock: lock }
        }

        fn set(&self, name: &str, value: Option<&str>) {
            // SAFETY: ENV_MUTEX is held for the guard's lifetime.
            unsafe {
                match value {
                    Some(v) => env::set_var(name, v),
                    None => env::remove_var(name),
                }
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.vars {
                self.set(name, value.as_deref());
            }
        }
    }

    const DIR_VARS: [&str; 3] = [SOCKET_DIR_ENV_VAR, XDG_RUNTIME_DIR_ENV_VAR, TMPDIR_ENV_VAR];

    #[test]
    fn instance_defaults_and_env_and_flag() {
        let g = EnvGuard::new(&[INSTANCE_ENV_VAR]);
        g.set(INSTANCE_ENV_VAR, None);
        assert_eq!(resolve_instance(None).unwrap(), "default");
        g.set(INSTANCE_ENV_VAR, Some("from-env"));
        assert_eq!(resolve_instance(None).unwrap(), "from-env");
        assert_eq!(resolve_instance(Some("flag_1")).unwrap(), "flag_1");
    }

    #[test]
    fn invalid_instance_names_are_errors_not_default() {
        for bad in [
            "",
            " ",
            "-x",
            "--x",
            "..",
            "a/b",
            "../../etc/passwd",
            "a b",
            "a\0b",
            "$(whoami)",
            &"x".repeat(65),
        ] {
            let err = validate_instance_name(bad).expect_err(bad);
            assert_eq!(err.code, ErrorCode::InvalidInput, "{bad:?}");
        }
        let g = EnvGuard::new(&[INSTANCE_ENV_VAR]);
        g.set(INSTANCE_ENV_VAR, Some("../evil"));
        assert!(resolve_instance(None).is_err());
    }

    #[test]
    fn valid_instance_names() {
        for good in ["default", "a", "My-inst_2", "_x", &"x".repeat(64)] {
            validate_instance_name(good).expect(good);
        }
    }

    #[test]
    fn runtime_dir_priority() {
        let g = EnvGuard::new(&DIR_VARS);
        g.set(SOCKET_DIR_ENV_VAR, Some("/custom"));
        g.set(XDG_RUNTIME_DIR_ENV_VAR, Some("/run/user/1000"));
        assert_eq!(
            resolve_runtime_dir(),
            (PathBuf::from("/custom"), DirOrigin::UserSupplied)
        );

        g.set(SOCKET_DIR_ENV_VAR, Some(""));
        assert_eq!(
            resolve_runtime_dir(),
            (
                PathBuf::from("/run/user/1000/agent-terminal"),
                DirOrigin::Owned
            )
        );

        g.set(XDG_RUNTIME_DIR_ENV_VAR, None);
        g.set(TMPDIR_ENV_VAR, Some("/var/tmpx"));
        let uid = current_uid();
        assert_eq!(
            resolve_runtime_dir().0,
            PathBuf::from(format!("/var/tmpx/agent-terminal-{uid}"))
        );

        g.set(TMPDIR_ENV_VAR, None);
        assert_eq!(
            resolve_runtime_dir().0,
            PathBuf::from(format!("/tmp/agent-terminal-{uid}"))
        );
    }

    #[test]
    fn instance_file_names() {
        let p = RuntimePaths::in_dir("work", PathBuf::from("/r"), DirOrigin::Owned);
        assert_eq!(p.socket, PathBuf::from("/r/work.sock"));
        assert_eq!(p.lock, PathBuf::from("/r/work.lock"));
        assert_eq!(p.pid, PathBuf::from("/r/work.pid"));
        assert_eq!(p.log, PathBuf::from("/r/work.log"));
    }

    #[test]
    fn owned_dir_is_created_0700_and_tightened() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a/b");
        ensure_runtime_dir(&dir, DirOrigin::Owned).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_runtime_dir(&dir, DirOrigin::Owned).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn user_supplied_dir_is_not_chmodded() {
        let base = tempfile::tempdir().unwrap();
        std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        ensure_runtime_dir(base.path(), DirOrigin::UserSupplied).unwrap();
        assert_eq!(
            std::fs::metadata(base.path()).unwrap().mode() & 0o777,
            0o750
        );
    }

    #[test]
    fn symlinked_or_non_dir_runtime_dir_is_rejected() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = ensure_runtime_dir(&link, DirOrigin::Owned).unwrap_err();
        assert!(err.message.contains("symlink"), "{err}");

        let file = base.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(ensure_runtime_dir(&file, DirOrigin::UserSupplied).is_err());
    }
}
