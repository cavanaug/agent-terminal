use std::fs;
use std::path::{Path, PathBuf};

use agent_terminal_core::error::ApiError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkspace {
    pub root: PathBuf,
    pub anchor: PathBuf,
}

pub fn resolve_workspace<F>(
    explicit: Option<PathBuf>,
    anchor: PathBuf,
    git_root_of: F,
) -> Result<ResolvedWorkspace, ApiError>
where
    F: Fn(&Path) -> Option<PathBuf>,
{
    let canonical_anchor = canonicalize_dir(&anchor)?;
    let root = if let Some(path) = explicit {
        canonicalize_dir(&path)?
    } else {
        git_root_of(&canonical_anchor).unwrap_or_else(|| canonical_anchor.clone())
    };

    Ok(ResolvedWorkspace {
        root,
        anchor: canonical_anchor,
    })
}

pub fn detect_git_root(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if ancestor.join(".git").exists() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn canonicalize_dir(path: &Path) -> Result<PathBuf, ApiError> {
    let canonical = fs::canonicalize(path).map_err(|error| {
        ApiError::invalid_input_with_suggestion(
            format!(
                "Workspace directory '{}' could not be resolved: {}",
                path.display(),
                error
            ),
            "Provide an existing directory path for --workspace or --cwd",
        )
    })?;

    if !canonical.is_dir() {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("'{}' is not a directory", canonical.display()),
            "Use a directory path for workspace resolution",
        ));
    }

    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_workspace_override_wins() {
        let temp = tempfile::tempdir().expect("tempdir");
        let anchor = temp.path().join("anchor");
        let override_dir = temp.path().join("override");
        std::fs::create_dir_all(&anchor).expect("create anchor");
        std::fs::create_dir_all(&override_dir).expect("create override");

        let resolved = resolve_workspace(Some(override_dir.clone()), anchor.clone(), |_| None)
            .expect("workspace should resolve");

        assert_eq!(resolved.root, override_dir.canonicalize().unwrap());
        assert_eq!(resolved.anchor, anchor.canonicalize().unwrap());
    }

    #[test]
    fn non_git_anchor_uses_exact_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let non_git = temp.path().join("non-git");
        std::fs::create_dir_all(&non_git).expect("create non-git dir");

        let resolved = resolve_workspace(None, non_git.clone(), |_| None)
            .expect("workspace should resolve");

        assert_eq!(resolved.root, non_git.canonicalize().unwrap());
        assert_eq!(resolved.anchor, non_git.canonicalize().unwrap());
    }

    #[test]
    fn detect_git_root_finds_git_marker_in_ancestor() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_root = temp.path().join("repo");
        let nested = repo_root.join("nested").join("deeper");

        std::fs::create_dir_all(&nested).expect("create nested dirs");
        std::fs::create_dir_all(repo_root.join(".git")).expect("create git marker");

        let detected = detect_git_root(&nested).expect("git root should be detected");

        assert_eq!(detected, repo_root);
    }
}
