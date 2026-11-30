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
    resolve_instance_with(flag, env::var(INSTANCE_ENV_VAR).ok())
}

fn resolve_instance_with(flag: Option<&str>, from_env: Option<String>) -> Result<String, ApiError> {
    let name = match flag {
        Some(name) => name.to_string(),
        None => from_env.unwrap_or_else(|| DEFAULT_INSTANCE.to_string()),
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

/// Resolve the runtime directory from the environment.
///
/// Relative values are made absolute against the current directory, so the
/// client and the daemon it starts (which runs in `/`) agree on the path.
pub fn resolve_runtime_dir() -> (PathBuf, DirOrigin) {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let (dir, origin) = resolve_runtime_dir_with(|name| env::var(name).ok());
    (absolute(&dir, &cwd), origin)
}

fn absolute(dir: &Path, cwd: &Path) -> PathBuf {
    PathBuf::from(crate::daemon::caller::absolutize_against(
        &dir.to_string_lossy(),
        cwd,
    ))
}

fn resolve_runtime_dir_with(get: impl Fn(&str) -> Option<String>) -> (PathBuf, DirOrigin) {
    let non_empty_env = |name: &str| get(name).filter(|v| !v.is_empty());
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

/// Longest Unix socket path the OS accepts (`sun_path` minus the NUL).
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
const MAX_SOCKET_PATH: usize = 103;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
const MAX_SOCKET_PATH: usize = 107;

/// Fail early, with a clear message, when the socket path would not fit in
/// `sun_path` (a long `AGENT_TERMINAL_SOCKET_DIR`, or macOS `$TMPDIR`).
fn check_socket_path_len(socket: &Path) -> Result<(), ApiError> {
    let len = socket.as_os_str().len();
    if len > MAX_SOCKET_PATH {
        return Err(ApiError::daemon_unavailable(format!(
            "Socket path {} is {len} bytes; the limit is {MAX_SOCKET_PATH}. \
             Set AGENT_TERMINAL_SOCKET_DIR to a shorter directory or use a shorter --instance name.",
            socket.display()
        )));
    }
    Ok(())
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

    let existed = std::fs::symlink_metadata(dir).is_ok();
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
        if existed {
            // Not ours to fix silently: someone loosened it, or it predates us.
            return Err(unsafe_dir(format!(
                "its permissions are {:o}; expected 700 (run 'chmod 700 {}')",
                meta.mode() & 0o777,
                dir.display()
            )));
        }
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
        check_socket_path_len(&self.socket)?;
        ensure_runtime_dir(&self.dir, self.origin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::error::ErrorCode;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn instance_defaults_and_env_and_flag() {
        assert_eq!(resolve_instance_with(None, None).unwrap(), "default");
        assert_eq!(
            resolve_instance_with(None, Some("from-env".into())).unwrap(),
            "from-env"
        );
        assert_eq!(
            resolve_instance_with(Some("flag_1"), Some("from-env".into())).unwrap(),
            "flag_1"
        );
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
        assert!(resolve_instance_with(None, Some("../evil".into())).is_err());
    }

    #[test]
    fn valid_instance_names() {
        for good in ["default", "a", "My-inst_2", "_x", &"x".repeat(64)] {
            validate_instance_name(good).expect(good);
        }
    }

    #[test]
    fn runtime_dir_priority() {
        let uid = current_uid();
        assert_eq!(
            resolve_runtime_dir_with(env_of(&[
                (SOCKET_DIR_ENV_VAR, "/custom"),
                (XDG_RUNTIME_DIR_ENV_VAR, "/run/user/1000"),
            ])),
            (PathBuf::from("/custom"), DirOrigin::UserSupplied)
        );
        assert_eq!(
            resolve_runtime_dir_with(env_of(&[
                (SOCKET_DIR_ENV_VAR, ""),
                (XDG_RUNTIME_DIR_ENV_VAR, "/run/user/1000"),
            ])),
            (
                PathBuf::from("/run/user/1000/agent-terminal"),
                DirOrigin::Owned
            )
        );
        assert_eq!(
            resolve_runtime_dir_with(env_of(&[
                (XDG_RUNTIME_DIR_ENV_VAR, ""),
                (TMPDIR_ENV_VAR, "/var/tmpx"),
            ]))
            .0,
            PathBuf::from(format!("/var/tmpx/agent-terminal-{uid}"))
        );
        assert_eq!(
            resolve_runtime_dir_with(env_of(&[])),
            (
                PathBuf::from(format!("/tmp/agent-terminal-{uid}")),
                DirOrigin::Owned
            )
        );
    }

    #[test]
    fn overlong_socket_paths_are_rejected_with_a_clear_error() {
        let dir = PathBuf::from("/tmp").join("x".repeat(MAX_SOCKET_PATH));
        let paths = RuntimePaths::in_dir("default", dir, DirOrigin::UserSupplied);
        let err = paths.ensure_dir().unwrap_err();
        assert!(
            err.message.contains("AGENT_TERMINAL_SOCKET_DIR"),
            "{}",
            err.message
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
    fn owned_dir_is_created_0700() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a/b");
        ensure_runtime_dir(&dir, DirOrigin::Owned).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        ensure_runtime_dir(&dir, DirOrigin::Owned).unwrap();
    }

    #[test]
    fn existing_owned_dir_with_loose_permissions_is_rejected_not_chmodded() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("loose");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = ensure_runtime_dir(&dir, DirOrigin::Owned).unwrap_err();
        assert!(err.message.contains("755"), "{err}");
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o755);
    }

    #[test]
    fn relative_runtime_dirs_are_made_absolute() {
        let cwd = Path::new("/home/me/proj");
        let (dir, origin) = resolve_runtime_dir_with(env_of(&[(SOCKET_DIR_ENV_VAR, "run/at")]));
        assert_eq!(origin, DirOrigin::UserSupplied);
        assert_eq!(absolute(&dir, cwd), PathBuf::from("/home/me/proj/run/at"));
        let (dir, _) = resolve_runtime_dir_with(env_of(&[(XDG_RUNTIME_DIR_ENV_VAR, "./xdg")]));
        assert_eq!(
            absolute(&dir, cwd),
            PathBuf::from("/home/me/proj/xdg/agent-terminal")
        );
        assert!(resolve_runtime_dir().0.is_absolute());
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
