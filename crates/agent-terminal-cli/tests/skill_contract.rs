//! `skill` contract: bundled docs print without a daemon.

use std::process::{Command, Output};

use serde_json::Value;

fn run(args: &[&str]) -> (Output, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_agent-terminal"))
        .env("AGENT_TERMINAL_SOCKET_DIR", dir.path())
        .env("AGENT_TERMINAL_INSTANCE", "skill-test")
        .env_remove("AGENT_TERMINAL_JSON")
        .args(args)
        .output()
        .unwrap();
    (out, dir)
}

fn no_daemon(dir: &tempfile::TempDir) {
    let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
    assert!(
        entries.is_empty(),
        "skill must not start a daemon: {entries:?}"
    );
}

#[test]
fn default_prints_the_main_skill() {
    let (out, dir) = run(&["skill"]);
    assert!(out.status.success());
    let expected = include_str!("../../../skills/agent-terminal/SKILL.md");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    no_daemon(&dir);

    let (out, _dir) = run(&["skill", "agent-terminal/references/key-notation"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        include_str!("../../../skills/agent-terminal/references/key-notation.md")
    );
}

#[test]
fn list_names_every_bundled_doc() {
    let (out, dir) = run(&["skill", "--list"]);
    assert!(out.status.success());
    let names: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    for expected in [
        "README",
        "agent-terminal",
        "agent-terminal-nvim",
        "agent-terminal/references/element-detection",
        "agent-terminal/references/key-notation",
        "agent-terminal/references/session-management",
        "agent-terminal/templates/dialog-interaction.sh",
        "agent-terminal/templates/element-detection.sh",
        "agent-terminal/templates/multi-session.sh",
        "agent-terminal/templates/vim-workflow.sh",
    ] {
        assert!(names.iter().any(|n| n == expected), "{expected}: {names:?}");
    }
    no_daemon(&dir);

    let (out, _dir) = run(&["--json", "skill", "--list"]);
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"].as_array().unwrap().len(), names.len());
}

#[test]
fn unknown_name_is_not_found() {
    let (out, dir) = run(&["skill", "no-such-doc"]);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.starts_with("error[NOT_FOUND]"), "{stderr}");
    assert!(stderr.contains("agent-terminal-nvim"), "{stderr}");
    no_daemon(&dir);

    let (out, _dir) = run(&["--json", "skill", "no-such-doc"]);
    assert_eq!(out.status.code(), Some(3));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "NOT_FOUND");
}
