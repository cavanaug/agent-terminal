//! Caller context sent with requests: the child environment and absolute
//! paths, both resolved in the client (the daemon's own cwd and environment
//! are irrelevant to the caller).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Variables kept by `spawn --clean-env` (plus every `LC_*`).
const CLEAN_ENV_KEEP: [&str; 5] = ["PATH", "HOME", "USER", "LANG", "SHELL"];

fn keep_in_clean_env(key: &str) -> bool {
    CLEAN_ENV_KEEP.contains(&key) || key.starts_with("LC_")
}

/// Build the environment for a spawned child.
///
/// Starts from `vars` (the caller's environment, lossily converted to UTF-8),
/// reduced to the `--clean-env` subset when `clean`, then applies `overrides`
/// (`--env K=V`, last one wins). `AGENT_TERMINAL_*`, `TERM` and `COLORTERM`
/// are dropped: the daemon sets `TERM`/`COLORTERM` from `--xterm`.
pub fn build_child_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    clean: bool,
    overrides: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut set = |key: String, value: String| {
        if key.starts_with("AGENT_TERMINAL_") || key == "TERM" || key == "COLORTERM" {
            return;
        }
        match env.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = value,
            None => env.push((key, value)),
        }
    };
    for (key, value) in vars {
        let key = key.to_string_lossy().into_owned();
        if clean && !keep_in_clean_env(&key) {
            continue;
        }
        set(key, value.to_string_lossy().into_owned());
    }
    for (key, value) in overrides {
        set(key.clone(), value.clone());
    }
    env
}

/// The calling process's environment for a spawned child.
pub fn caller_env(clean: bool, overrides: &[(String, String)]) -> Vec<(String, String)> {
    build_child_env(std::env::vars_os(), clean, overrides)
}

/// Make `path` absolute against `base`, normalising `.` and `..` lexically
/// (symlinks are not resolved).
pub fn absolutize_against(path: &str, base: &Path) -> String {
    let joined = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Make `path` absolute against the caller's current directory.
pub fn absolutize(path: &str) -> std::io::Result<String> {
    Ok(absolutize_against(path, &std::env::current_dir()?))
}

/// The caller's current directory as a string.
pub fn current_dir() -> std::io::Result<String> {
    Ok(std::env::current_dir()?.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    #[test]
    fn passes_caller_env_minus_reserved_vars() {
        let env = build_child_env(
            vars(&[
                ("FOO", "1"),
                ("TERM", "screen"),
                ("COLORTERM", "x"),
                ("AGENT_TERMINAL_INSTANCE", "i"),
                ("PATH", "/bin"),
            ]),
            false,
            &[],
        );
        assert_eq!(
            env,
            vec![
                ("FOO".to_string(), "1".to_string()),
                ("PATH".to_string(), "/bin".to_string())
            ]
        );
    }

    #[test]
    fn clean_env_keeps_only_the_basics_and_overrides_win() {
        let env = build_child_env(
            vars(&[
                ("PATH", "/bin"),
                ("HOME", "/h"),
                ("USER", "u"),
                ("LANG", "C"),
                ("LC_ALL", "C.UTF-8"),
                ("SHELL", "/bin/sh"),
                ("SECRET", "s"),
            ]),
            true,
            &[
                ("FOO".to_string(), "a".to_string()),
                ("HOME".to_string(), "/other".to_string()),
                ("FOO".to_string(), "b".to_string()),
                ("AGENT_TERMINAL_X".to_string(), "no".to_string()),
            ],
        );
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec!["PATH", "HOME", "USER", "LANG", "LC_ALL", "SHELL", "FOO"]
        );
        assert!(env.contains(&("HOME".to_string(), "/other".to_string())));
        assert!(env.contains(&("FOO".to_string(), "b".to_string())));
    }

    #[test]
    fn non_utf8_values_are_converted_lossily() {
        use std::os::unix::ffi::OsStringExt;
        let env = build_child_env(
            vec![(OsString::from("BIN"), OsString::from_vec(vec![b'a', 0xff]))],
            false,
            &[],
        );
        assert_eq!(env, vec![("BIN".to_string(), "a\u{fffd}".to_string())]);
    }

    #[test]
    fn absolutize_resolves_relative_paths_against_base() {
        let base = Path::new("/home/me/project");
        assert_eq!(absolutize_against("sub", base), "/home/me/project/sub");
        assert_eq!(absolutize_against("./a/../b", base), "/home/me/project/b");
        assert_eq!(absolutize_against("../x", base), "/home/me/x");
        assert_eq!(absolutize_against("/etc", base), "/etc");
        assert_eq!(absolutize_against(".", base), "/home/me/project");
    }
}
