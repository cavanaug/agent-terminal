//! `agent-terminal skill`: the docs under `skills/`, embedded at build time.

use agent_terminal_core::error::ApiError;
use serde_json::json;

use crate::args::SkillArgs;
use crate::output::Success;

include!(concat!(env!("OUT_DIR"), "/skills.rs"));

/// Names of every bundled doc, sorted.
pub fn names() -> impl Iterator<Item = &'static str> {
    DOCS.iter().map(|(name, _, _)| *name)
}

/// The content of the doc called `name`.
pub fn find(name: &str) -> Option<&'static str> {
    let name = name.trim_end_matches('/');
    DOCS.iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, _, content)| *content)
}

pub fn run(args: &SkillArgs) -> Result<Success, ApiError> {
    if args.list {
        let names: Vec<&str> = names().collect();
        let mut text = names.join("\n");
        text.push('\n');
        return Ok(Success::with_stdout(json!(names), text));
    }
    let content = find(&args.name).ok_or_else(|| {
        ApiError::not_found(
            format!("No bundled doc named '{}'", args.name),
            format!("Available: {}", names().collect::<Vec<_>>().join(", ")),
        )
    })?;
    let mut text = content.to_string();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(Success::with_stdout(
        json!({"name": args.name, "content": content}),
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().unwrap().to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                files_under(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    #[test]
    fn every_file_under_skills_is_embedded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut files = Vec::new();
        files_under(&root, &mut files);
        assert!(files.len() >= 10, "{files:?}");
        for file in files {
            let rel = file.strip_prefix(&root).unwrap().to_string_lossy();
            let embedded = DOCS
                .iter()
                .find(|(_, path, _)| *path == rel)
                .unwrap_or_else(|| panic!("skills/{rel} is not embedded"));
            assert_eq!(embedded.2, std::fs::read_to_string(&file).unwrap());
        }
    }

    #[test]
    fn names_follow_the_layout() {
        let names: Vec<&str> = names().collect();
        for expected in [
            "README",
            "agent-terminal",
            "agent-terminal-nvim",
            "agent-terminal/references/key-notation",
            "agent-terminal/templates/vim-workflow.sh",
        ] {
            assert!(names.contains(&expected), "{expected} missing: {names:?}");
        }
        assert!(find("agent-terminal")
            .unwrap()
            .contains("name: agent-terminal"));
        assert!(find("nope").is_none());
    }

    #[test]
    fn unknown_name_is_not_found_with_the_list() {
        let err = run(&SkillArgs {
            name: "nope".into(),
            list: false,
        })
        .unwrap_err();
        assert_eq!(err.code, agent_terminal_core::error::ErrorCode::NotFound);
        assert!(err
            .suggestion
            .unwrap()
            .contains("agent-terminal/references/key-notation"));
    }
}
