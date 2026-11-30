---
name: agent-terminal
description: Automates terminal TUI applications through managed PTY sessions. Use when the user needs to interact with a terminal app, drive an interactive CLI, inspect a live terminal screen, fill a TUI form, navigate menus, or automate keyboard-driven workflows in tools like vim, htop, lazygit, dialog, database shells, REPLs, or other curses-style apps.
allowed-tools: Bash(agent-terminal:*)
---

# Terminal Automation With agent-terminal

## Critical: Flags Before Positional Arguments

All flags must come before positional arguments.

```bash
# Correct
agent-terminal spawn --name editor vim file.txt
agent-terminal press -s editor Enter
agent-terminal snapshot -s editor --format json

# Wrong
agent-terminal spawn vim file.txt --name editor
agent-terminal press Enter -s editor
```

This is the most common failure mode.

## Critical: `type` For Text, `press` For Keys

Use `agent-terminal type` for literal text.
Use `agent-terminal press` for keys, modifiers, and key sequences.

```bash
# Literal text
agent-terminal type -s editor ":wq"

# Special keys
agent-terminal press -s editor Enter
agent-terminal press -s editor Escape
agent-terminal press -s editor "Control+X m"
```

Do not try to send arbitrary text with `press`.

```bash
# Wrong
agent-terminal press -s editor ":wq Enter"

# Right
agent-terminal type -s editor ":wq"
agent-terminal press -s editor Enter
```

## Version Drift Check

If behavior differs from this skill, trust the installed CLI help over the skill text.

```bash
agent-terminal --help
agent-terminal snapshot --help
agent-terminal press --help
agent-terminal wait --help
```

The tool may evolve faster than the skill text.

## Quick Start

```bash
agent-terminal spawn --name editor vim file.txt
agent-terminal wait -s editor "file.txt"
agent-terminal snapshot -s editor --format json
agent-terminal press -s editor i
agent-terminal type -s editor "Hello, world!"
agent-terminal press -s editor Escape
agent-terminal kill -s editor
```

## Core Workflow

1. Spawn the application.
2. Wait for a reliable readiness signal.
3. Capture a snapshot.
4. Inspect `rows[]`, `elements[]`, `cursor`, and `content_hash`.
5. Interact with `press`, `type`, `click`, or `scroll`.
6. Re-snapshot or use `--await-change` to confirm the UI changed.
7. Use `diff snapshot` to compare the current state with a saved snapshot when a structured delta is useful.

## Commands

### Session Management

```bash
agent-terminal spawn <command>
agent-terminal spawn --name myapp --cwd /tmp bash
agent-terminal kill -s myapp
agent-terminal list-sessions
agent-terminal daemon
agent-terminal stop
```

### Screen Capture

```bash
agent-terminal snapshot --format json
agent-terminal snapshot --format ansi
agent-terminal snapshot --format json --render text
agent-terminal snapshot --format json --render text,color
agent-terminal snapshot -s myapp --format json
```

Use `--format json` for agents.
Use `--format ansi` for terminal-readable output.

### Snapshot History and Diff

Snapshots are automatically saved under the resolved workspace at
`<workspace>/.agent-terminal/snapshots/<session>/`. Use `--workspace <dir>`
to override the workspace.

```bash
# Compare the current state with the previous saved snapshot for the session
agent-terminal diff snapshot -s myapp

# Compare the current state with an explicit saved baseline
agent-terminal diff snapshot -s myapp --baseline /tmp/base.json

# Compare two saved snapshots without a live session
agent-terminal diff snapshot --before /tmp/before.json --after /tmp/after.json
```

### Input

```bash
agent-terminal type "hello"
agent-terminal type -s myapp "literal text"

agent-terminal press Enter
agent-terminal press Escape
agent-terminal press Tab
agent-terminal press ArrowUp
agent-terminal press Control+C
agent-terminal press Meta+F
agent-terminal press -s myapp "Escape : w q Enter"
```

### Interaction

```bash
agent-terminal click 5 10
agent-terminal click -s myapp 10 20
agent-terminal scroll up
agent-terminal scroll down 5
```

### Terminal Control

```bash
agent-terminal resize 120 40
agent-terminal resize -s myapp 180 60

agent-terminal wait "Ready"
agent-terminal wait -r "error|warning"
agent-terminal wait -t 5000 "Done"
agent-terminal wait -s editor "~"
```

`wait-for` and `key` remain supported compatibility aliases, but prefer `wait` and `press` in new work.

## Snapshot Output

With `--format json`, the main screen payload is in `rows[]`.

Example shape:

```json
{
  "snapshot_id": 42,
  "size": { "cols": 80, "rows": 24 },
  "cursor": { "row": 5, "col": 10, "visible": true },
  "rows": [
    { "r": 0, "t": "Settings", "spans": [] },
    { "r": 1, "t": "[Save]  [Cancel]", "spans": [] }
  ],
  "elements": [
    { "kind": "button", "row": 1, "col": 0, "width": 6, "text": "[Save]", "confidence": 0.8 }
  ],
  "content_hash": 12345678901234567890
}
```

Useful patterns:

```bash
agent-terminal snapshot --format json | jq -r '.rows[] | "\(.r):\(.t)"'
agent-terminal snapshot --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
agent-terminal snapshot --format json | jq -r '[.rows[].t]'
agent-terminal snapshot --format json | jq '.elements'
```

Use `--render text` to minimize token usage when style and color are unnecessary.

## Synchronization

### Simple Readiness Wait

Use `wait` when a literal string or regex is enough.

```bash
agent-terminal wait "Ready"
agent-terminal wait -r "error|warning"
```

### Reliable Change Detection

Use `content_hash` plus `--await-change` when you need state transitions, not just string presence.

```bash
HASH=$(agent-terminal snapshot --format json | jq -r '.content_hash')
agent-terminal press Enter
agent-terminal snapshot --format json --await-change "$HASH" --settle 50
```

This is better than guessing with `sleep`.

### Streaming Or Progressively Updating Apps

For AI tools and other streaming TUIs, use a longer settle window.

```bash
HASH=$(agent-terminal snapshot -s ai --format json | jq -r '.content_hash')
agent-terminal type -s ai "explain this screen"
agent-terminal press -s ai Enter
agent-terminal snapshot -s ai --format json --await-change "$HASH" --settle 3000 -t 60000
```

## Element Detection

`elements[]` is read-only context to help you understand the screen.
Use keyboard navigation or typed input for reliable interaction.

```bash
agent-terminal snapshot --format json | jq '.elements[] | {kind, text, row, col, checked}'
agent-terminal press Tab
agent-terminal press Space
agent-terminal press Enter
```

Elements are useful, but row text is often the ground truth.

## Deterministic Vs Realistic Sessions

Choose intentionally:

- Deterministic session: minimal startup, fewer surprises, easier debugging.
- Realistic session: normal user environment, more representative behavior, more noise.

When behavior is confusing, start with the smallest deterministic repro that still demonstrates the issue. Then confirm the result in the realistic session.

## Verify The Subject Under Test

If multiple copies, wrappers, installs, or startup paths may exist, prove which subject you actually launched before trusting the result.

Examples of ambiguity:

- wrapper script vs underlying binary
- local workspace build vs installed copy
- alternate config or startup profile
- one session accidentally targeted instead of another

Do not trust a verification run until you have removed that ambiguity.

## Prefer Localized Screen Inspection

Do not over-trust status bars, prompts, headers, dashboards, or other global chrome.
When verifying behavior, inspect the exact `rows[]` around the area of interest.

```bash
agent-terminal snapshot --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
```

This is often more reliable than inferring state from the bottom status line.

## Minimal Repros

If a UI primitive behaves strangely, isolate that primitive in a tiny session before assuming the target app is wrong.

Good use cases:

- keyboard timing problems
- click coordinate confusion
- screen updates that disappear after redraw
- hover/focus behavior that seems inconsistent

Small reproductions separate:

- tool behavior
- app behavior
- automation mistakes

## Example: Edit A File

```bash
agent-terminal spawn --name editor vim /tmp/hello.txt
agent-terminal wait -s editor "hello.txt"
HASH=$(agent-terminal snapshot -s editor --format json | jq -r '.content_hash')
agent-terminal press -s editor i
agent-terminal type -s editor "Hello from agent-terminal!"
agent-terminal snapshot -s editor --format json --await-change "$HASH" --settle 50
agent-terminal press -s editor Escape
agent-terminal type -s editor ":wq"
agent-terminal press -s editor Enter
```

## Example: Dialog Checklist

```bash
agent-terminal spawn --name opts dialog --checklist "Select features:" 12 50 4 \
  "notifications" "Push notifications" on \
  "darkmode" "Dark mode theme" off

SNAP=$(agent-terminal snapshot -s opts --format json)
HASH=$(echo "$SNAP" | jq -r '.content_hash')
echo "$SNAP" | jq '.elements[] | select(.kind == "toggle")'

agent-terminal press -s opts ArrowDown
agent-terminal press -s opts Space
agent-terminal snapshot -s opts --format json --await-change "$HASH" --settle 50
agent-terminal press -s opts Enter
```

## Example: AI TUI

```bash
agent-terminal spawn --name ai opencode
agent-terminal wait -s ai "Ask anything" -t 15000
HASH=$(agent-terminal snapshot -s ai --format json | jq -r '.content_hash')
agent-terminal type -s ai "summarize the repo"
agent-terminal press -s ai Enter
agent-terminal snapshot -s ai --format json --await-change "$HASH" --settle 3000 -t 60000
agent-terminal scroll -s ai up 20
agent-terminal snapshot -s ai --format ansi
```

## Sessions

Each session has its own PTY, screen buffer, and child process.

```bash
agent-terminal spawn --name monitoring htop
agent-terminal spawn --name editor vim file.txt
agent-terminal snapshot -s monitoring --format json
agent-terminal press -s editor Control+S
agent-terminal kill -s editor
```

## References

Use the bundled references when you need more detail:

- `references/session-management.md`
- `references/key-input.md`
- `references/element-detection.md`

## Templates

Available templates:

- `templates/vim-workflow.sh`
- `templates/dialog-interaction.sh`
- `templates/multi-session.sh`
- `templates/element-detection.sh`
