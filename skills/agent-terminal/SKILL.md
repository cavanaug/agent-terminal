---
name: agent-terminal
description: Automates terminal TUI applications (vim, htop, lazygit, dialog) through managed PTY sessions. Use when the user needs to interact with terminal apps, edit files in vim/nano, navigate TUI menus, click terminal buttons/checkboxes, or automate CLI workflows with interactive prompts.
allowed-tools: Bash(agent-terminal:*)
---

# Terminal Automation with agent-terminal

## CRITICAL: Argument Positioning

**All flags (`--name`, `-s`, `--format`, etc.) MUST come BEFORE positional arguments:**

```bash
# CORRECT - flags before command/arguments
agent-terminal spawn --name myapp vim file.txt
agent-terminal press -s myapp Enter
agent-terminal snapshot -s myapp --format json --render text

# WRONG - flags after command (they get passed to the app, not agent-terminal!)
agent-terminal spawn vim file.txt --name myapp   # FAILS: --name goes to vim
agent-terminal key Enter -s myapp                # FAILS: -s goes nowhere useful
```

This is the #1 cause of agent failures. When in doubt: **flags first, then command/args**.

---

## Quick start

```bash
agent-terminal spawn --name shell env PS1='agent-terminal> ' bash --noprofile --norc -i
agent-terminal wait -s shell "agent-terminal> "
HASH=$(agent-terminal snapshot -s shell --format json | jq -r '.content_hash')
agent-terminal type -s shell "printf 'Hello, World!\n'"
agent-terminal press -s shell Enter
agent-terminal snapshot -s shell --await-change "$HASH" --settle 100
agent-terminal diff snapshot -s shell
agent-terminal kill -s shell
```

## Core workflow

1. **Spawn**: `agent-terminal spawn <command>` starts the app in a background PTY
2. **Wait**: `agent-terminal wait <text>` ensures the app is ready
3. **Snapshot**: `agent-terminal snapshot` returns screen state with detected UI elements and auto-saves it into workspace history
4. **Understand**: Parse `elements[]` to identify buttons, inputs, toggles
5. **Interact**: Use keyboard commands (`press`, `type`) to navigate and interact
6. **Diff**: Use `agent-terminal diff snapshot` to compare current terminal state against the prior saved snapshot for the same session

## Commands

### Session management

```bash
agent-terminal spawn <command>           # Start TUI app (e.g., agent-terminal spawn htop)
agent-terminal spawn --name myapp <cmd>  # Start with custom session name (--name before command)
agent-terminal kill                      # Kill default session
agent-terminal kill -s myapp             # Kill specific session
agent-terminal list-sessions             # List all active sessions
agent-terminal daemon                    # Manually start daemon (usually auto-starts)
agent-terminal stop                      # Stop the daemon and all sessions
agent-terminal examples                  # Show end-to-end workflow example
```

### Screen capture

```bash
agent-terminal snapshot                                  # ANSI output (default)
agent-terminal snapshot --format json                    # JSON rows for agent/LLM consumption
agent-terminal snapshot --format json --render text      # Minimal tokens: text only
agent-terminal snapshot --format json --render text,color  # Text + colors, no style attrs
agent-terminal snapshot -s myapp                         # Snapshot specific session

# Auto-saved snapshot history lives under the resolved workspace
# <workspace>/.agent-terminal/snapshots/<session>/...

# Compare current state against the previous saved snapshot
agent-terminal diff snapshot -s myapp

# Compare current state against an explicit saved baseline file
agent-terminal diff snapshot -s myapp --baseline /tmp/base.json

# Compare two saved snapshots without a live session
agent-terminal diff snapshot --before /tmp/before.json --after /tmp/after.json

# Wait for screen to change (eliminates need for sleep!)
HASH=$(agent-terminal snapshot --format json | jq '.content_hash')
agent-terminal press Enter
agent-terminal snapshot --await-change $HASH           # Block until screen changes
agent-terminal snapshot --await-change $HASH --settle 50  # Wait for 50ms stability
```

### Input

```bash
agent-terminal type "hello"              # Type text at cursor
agent-terminal type -s myapp "text"      # Type in specific session

agent-terminal press Enter               # Press Enter
agent-terminal press Control+C           # Send interrupt
agent-terminal press Escape              # Send Escape
agent-terminal press Tab                 # Send Tab
agent-terminal press F1                  # Function key
agent-terminal press Meta+F              # Meta combination
agent-terminal press ArrowUp             # Arrow key
agent-terminal press -s myapp Control+S  # Key in specific session

# Key sequences (space-separated, sent in order)
agent-terminal press "Control+X m"        # Emacs chord: Control+X then m
agent-terminal press "Escape : w q Enter" # vim :wq sequence
agent-terminal press "a b c" --delay 50   # Send a, b, c with 50ms delay
agent-terminal press -s myapp "Tab Tab Enter"  # Sequence in specific session
```

### Interaction

```bash
agent-terminal click 5 10                # Click at row 5, col 10
agent-terminal click -s myapp 10 20      # Click in specific session
agent-terminal scroll up                 # Scroll up 1 line
agent-terminal scroll down 5             # Scroll down 5 lines
agent-terminal scroll up 10 -s myapp     # Scroll in specific session
```

### Terminal control

```bash
agent-terminal resize 120 40             # Resize terminal to 120 cols x 40 rows
agent-terminal resize 80 24 -s myapp     # Resize specific session

agent-terminal wait "Ready"              # Wait for text to appear (30s default)
agent-terminal wait "Error" --regex      # Wait for regex pattern
agent-terminal wait "Done" -t 5000       # Wait with 5s timeout
agent-terminal wait "~" -s editor        # Wait in specific session
```

## Global options

| Option | Description |
|--------|-------------|
| `-s, --session <name>` | Target specific session (default: "default") |
| `--format <fmt>` | Snapshot format: ansi or json |
| `--render <features>` | Render features: text, style, color |
| `--workspace <dir>` | Override the workspace used for snapshot history or diff |
| `-t, --timeout <ms>` | Timeout for wait and await-change (default: 30000) |
| `-r, --regex` | Treat wait pattern as regex |
| `--name <name>` | Session name for spawn command |
| `--delay <ms>` | Delay between keys in a sequence (default: 0, max: 10000) |
| `--await-change <hash>` | Block snapshot until content_hash differs |
| `--settle <ms>` | Wait for screen to be stable for this many ms (default: 0) |

### Environment variables

```bash
AGENT_TERMINAL_SESSION="mysession"       # Default session name
AGENT_TERMINAL_SOCKET_DIR="/tmp/agent-terminal" # Override socket directory
RUST_LOG="debug"                  # Enable debug logging
```

## Snapshot Output

The `snapshot --format json` command returns structured JSON with detected UI elements:

```json
{
  "snapshot_id": 42,
  "size": { "cols": 80, "rows": 24 },
  "cursor": { "row": 5, "col": 10, "visible": true },
  "rows": [
    { "r": 0, "t": "Settings:" },
    { "r": 1, "t": "  [x] Notifications  [ ] Dark mode" },
    { "r": 2, "t": "  [Save]  [Cancel]" }
  ],
  "elements": [
    { "kind": "toggle", "row": 1, "col": 2, "width": 3, "text": "[x]", "confidence": 1.0, "checked": true },
    { "kind": "toggle", "row": 1, "col": 20, "width": 3, "text": "[ ]", "confidence": 1.0, "checked": false },
    { "kind": "button", "row": 2, "col": 2, "width": 6, "text": "[Save]", "confidence": 0.8 },
    { "kind": "button", "row": 2, "col": 10, "width": 8, "text": "[Cancel]", "confidence": 0.8 }
  ],
  "content_hash": 12345678901234567890
}
```

JSON rows can include optional style spans when `--render` includes `style` and/or `color`.

Use default `snapshot` output for an ANSI text view with cursor indicator:

```
--- Terminal 80x24 | Cursor: (5, 10) ---
bash-3.2$ [_]
```

The `[_]` shows cursor position. Use the text content to understand screen state and navigate with keyboard commands.

---

## Element Detection

agent-terminal automatically detects interactive UI elements in terminal applications. Elements provide **read-only context** to help understand UI structure.

### Element Kinds

| Kind | Detection Patterns | Confidence | Fields |
|------|-------------------|------------|--------|
| **toggle** | `[x]`, `[ ]`, `[*]`, `☑`, `☐` | 1.0 | `checked: bool` |
| **button** | Inverse video, `[OK]`, `<Cancel>`, `(Submit)` | 1.0 / 0.8 | `focused: bool` (if true) |
| **input** | Cursor position, `____` underscores | 1.0 / 0.6 | `focused: bool` (if true) |

### Element Fields

| Field | Type | Description |
|-------|------|-------------|
| `kind` | string | Element type: `button`, `input`, or `toggle` |
| `row` | number | Row position (0-based from top) |
| `col` | number | Column position (0-based from left) |
| `width` | number | Width in terminal cells (CJK chars = 2) |
| `text` | string | Text content of the element |
| `confidence` | number | Detection confidence (0.0-1.0) |
| `focused` | bool | Whether element has focus (only present if true) |
| `checked` | bool | Toggle state (only present for toggles) |

### Confidence Levels

| Confidence | Meaning |
|------------|---------|
| **1.0** | High confidence: Cursor position, inverse video, checkbox patterns |
| **0.8** | Medium confidence: Bracket patterns `[OK]`, `<Cancel>` |
| **0.6** | Lower confidence: Underscore input fields `____` |

### Wait for Screen Changes (Recommended)

**Stop guessing sleep durations!** Use `--await-change` to wait for the screen to actually update:

```bash
# Capture baseline hash
HASH=$(agent-terminal snapshot --format json | jq '.content_hash')

# Perform action
agent-terminal press Enter

# Wait for screen to change (blocks until hash differs)
agent-terminal snapshot --await-change $HASH

# Or wait for screen to stabilize (for apps that render progressively)
agent-terminal snapshot --await-change $HASH --settle 100
```

**Flags:**
| Flag | Description |
|------|-------------|
| `--await-change <HASH>` | Block until `content_hash` differs from this value |
| `--settle <MS>` | After change detected, wait for screen to be stable for MS |
| `-t, --timeout <MS>` | Maximum wait time (default: 30000) |

**Why this is better than sleep:**
- `sleep 1` is a guess - too short causes race conditions, too long slows automation
- `--await-change` waits exactly as long as needed - no more, no less
- `--settle` handles apps that render progressively (show partial, then complete)

### Waiting for Streaming AI Responses

When interacting with AI-powered TUIs (like opencode, etc.) that stream responses, you need a longer `--settle` time since the screen keeps updating as tokens arrive:

```bash
# 1. Capture hash before sending prompt
HASH=$(agent-terminal snapshot -s myapp | jq -r '.content_hash')

# 2. Type prompt and submit
agent-terminal type -s myapp "write me a poem about ai agents"
agent-terminal press -s myapp Enter

# 3. Wait for streaming response to complete
#    - Use longer settle (2-3s) since AI apps pause between chunks
#    - Extend timeout for long responses (60s+)
agent-terminal snapshot -s myapp --await-change "$HASH" --settle 3000 -t 60000

# 4. Response may be scrolled - scroll up if needed to see full output
agent-terminal scroll -s myapp up 10
agent-terminal snapshot -s myapp --format json --render text
```

**Key parameters for streaming:**
- `--settle 2000-3000`: AI responses have pauses between chunks; 2-3 seconds ensures streaming is truly done
- `-t 60000`: Extend timeout beyond the 30s default for longer generations
- The settle timer resets on each screen change, so it naturally waits until streaming stops

### Manual Change Detection

For manual polling (not recommended), use `content_hash` directly:

```bash
# Get initial state
SNAP1=$(agent-terminal snapshot --format json)
HASH1=$(echo "$SNAP1" | jq -r '.content_hash')

# Perform action
agent-terminal press Tab

# Check if screen changed
SNAP2=$(agent-terminal snapshot --format json)
HASH2=$(echo "$SNAP2" | jq -r '.content_hash')

if [ "$HASH1" != "$HASH2" ]; then
  echo "Screen changed - re-analyze elements"
fi
```

### Using Elements Effectively

Elements are **read-only context** for understanding the UI. Use **keyboard navigation** for reliable interaction:

```bash
# 1. Get snapshot to understand UI structure
agent-terminal snapshot | jq '.elements'
# Output shows toggles (checked/unchecked) and buttons with positions

# 2. Navigate and interact with keyboard (reliable approach)
agent-terminal press Tab        # Move to next element
agent-terminal press Space      # Toggle checkbox
agent-terminal press Enter      # Activate button

# 3. Verify state changed
agent-terminal snapshot | jq '.elements[] | select(.kind == "toggle")'
```

**Key insight**: Use elements to understand WHAT is on screen, use keyboard to interact with it.

---

## Navigation Approach

agent-terminal uses keyboard-first navigation, just like a human would:

```bash
# 1. Take snapshot to see the screen
agent-terminal snapshot --format json --render text

# 2. Navigate using keyboard
agent-terminal press Tab         # Move to next element
agent-terminal press Enter       # Activate/select
agent-terminal press Escape      # Cancel/back
agent-terminal press ArrowUp     # Move up in list/menu
agent-terminal press Space       # Toggle checkbox

# 3. Type text when needed
agent-terminal type "search term"
agent-terminal press Enter

# 4. Click at coordinates for mouse-enabled TUIs
agent-terminal click 5 10        # Click at row 5, col 10
```

**Key insight**: Parse the snapshot text and elements to understand what's on screen, then use keyboard commands to navigate. This works reliably across all TUI applications.

---

## Example: Edit file with vim

```bash
# 1. Spawn vim
agent-terminal spawn --name editor vim /tmp/hello.txt

# 2. Wait for vim to load and capture baseline hash
agent-terminal wait -s editor "hello.txt"
HASH=$(agent-terminal snapshot -s editor --format json | jq -r '.content_hash')

# 3. Enter insert mode
agent-terminal press -s editor i

# 4. Type content
agent-terminal type -s editor "Hello from agent-terminal!"

# 5. Wait for screen to update, then exit (no sleep needed!)
agent-terminal snapshot -s editor --await-change $HASH --settle 50
agent-terminal press -s editor "Escape : w q Enter"

# 6. Compare current state to the previous saved snapshot if you need a structured delta
agent-terminal diff snapshot -s editor

# 7. Verify session ended
agent-terminal list-sessions
```

Alternative using individual keys:
```bash
agent-terminal press -s editor Escape
agent-terminal type -s editor ":wq"
agent-terminal press -s editor Enter
```

## Example: Dialog checklist interaction

```bash
# 1. Spawn dialog checklist (--name before command)
agent-terminal spawn --name opts dialog --checklist "Select features:" 12 50 4 \
    "notifications" "Push notifications" on \
    "darkmode" "Dark mode theme" off \
    "autosave" "Auto-save documents" on \
    "telemetry" "Usage analytics" off

# 2. Wait for dialog to render
agent-terminal snapshot -s opts --format json --settle 200

# 3. Get snapshot and examine elements, capture hash
SNAP=$(agent-terminal snapshot -s opts --format json)
echo "$SNAP" | jq '.elements[] | select(.kind == "toggle")'
HASH=$(echo "$SNAP" | jq '.content_hash')

# 4. Navigate to "darkmode" and toggle it
agent-terminal press -s opts ArrowDown  # Move to second option
agent-terminal press -s opts Space      # Toggle it on

# 5. Wait for change and verify
agent-terminal snapshot -s opts --await-change $HASH | jq '.elements[] | select(.kind == "toggle") | {text, checked}'

# 6. Confirm selection
agent-terminal press -s opts Enter

# 7. Clean up
agent-terminal kill -s opts
```

## Example: Form filling with elements

```bash
# 1. Spawn a form application
agent-terminal spawn --name form my-form-app

# 2. Get snapshot to understand form structure
agent-terminal snapshot -s form | jq '.elements'
# Shows inputs, toggles, and buttons with positions for click command

# 3. Tab to first input (likely already focused)
agent-terminal type -s form "myusername"

# 4. Tab to password field
agent-terminal press -s form Tab
agent-terminal type -s form "mypassword"

# 5. Tab to remember me and toggle
agent-terminal press -s form Tab
agent-terminal press -s form Space

# 6. Tab to Login and activate
agent-terminal press -s form Tab
agent-terminal press -s form Enter

# 7. Check result
agent-terminal snapshot -s form --format json --render text
```

## Example: Monitor with htop

```bash
# 1. Spawn htop
agent-terminal spawn --name monitor htop

# 2. Wait for display
agent-terminal wait -s monitor "CPU"

# 3. Take snapshot to see current state
agent-terminal snapshot -s monitor --format json --render text

# 4. Send commands
agent-terminal press -s monitor F9  # Kill menu
agent-terminal press -s monitor q   # Quit

# 5. Kill session
agent-terminal kill -s monitor
```

## Example: Interact with AI TUI (opencode, etc.)

AI-powered TUIs stream responses, requiring special handling:

```bash
# 1. Spawn the AI app
agent-terminal spawn --name ai opencode

# 2. Wait for the prompt to be ready
agent-terminal wait -s ai "Ask anything" -t 15000

# 3. Capture baseline hash
HASH=$(agent-terminal snapshot -s ai --format json | jq -r '.content_hash')

# 4. Type prompt and submit
agent-terminal type -s ai "explain the architecture of this codebase"
agent-terminal press -s ai Enter

# 5. Wait for streaming response to complete
#    - settle=3000: Wait 3s of no changes to ensure streaming is done
#    - timeout=60000: Allow up to 60s for long responses
agent-terminal snapshot -s ai --await-change "$HASH" --settle 3000 -t 60000 --format json --render text

# 6. If response is long and scrolled, scroll up to see full output
agent-terminal scroll -s ai up 20
agent-terminal snapshot -s ai --format json --render text

# 7. Compare the latest response against the prior saved baseline if needed
agent-terminal diff snapshot -s ai

# 8. Clean up
agent-terminal kill -s ai
```

**Gotchas with AI apps:**
- Use `--settle 2000-3000` because AI responses pause between chunks
- Extend timeout with `-t 60000` for complex prompts
- Long responses may scroll the terminal; use `scroll up` to see the beginning
- The settle timer resets on each screen update, so it waits for true completion

---

## Sessions

Each session is isolated with its own:
- PTY (pseudo-terminal)
- Screen buffer
- Child process

```bash
# Run multiple apps (--name must come before the command)
agent-terminal spawn --name monitoring htop
agent-terminal spawn --name editor vim file.txt

# Target specific session
agent-terminal snapshot -s monitoring
agent-terminal press -s editor Control+S

# List all
agent-terminal list-sessions

# Kill specific
agent-terminal kill -s editor
```

The first session spawned without `--name` is automatically named `default`.

> **Important:** The `--name` flag must come **before** the command. Everything after the command is passed as arguments to that command.

## Daemon Architecture

agent-terminal uses a background daemon for session management:

- **Auto-start**: Daemon starts on first command
- **Auto-stop**: Shuts down after 5 minutes with no sessions
- **Session cleanup**: Sessions removed when process exits (within 500ms)
- **Shared state**: Multiple CLI calls share sessions

You rarely need to manage the daemon manually.

## Error Handling

Errors include actionable suggestions:

```json
{
  "code": "SESSION_NOT_FOUND",
  "message": "Session 'abc123' not found",
  "suggestion": "Run 'agent-terminal list-sessions' to see available sessions"
}
```

```json
{
  "code": "SPAWN_FAILED",
  "message": "Failed to spawn process: command not found",
  "suggestion": "Check that the command exists and is in PATH"
}
```

---

## Common Patterns

### Reliable action + wait (recommended)

```bash
# The pattern: capture hash, act, await change
HASH=$(agent-terminal snapshot --format json | jq '.content_hash')
agent-terminal press Enter
agent-terminal snapshot --await-change $HASH --settle 50

# This replaces fragile patterns like:
# agent-terminal press Enter && sleep 1 && agent-terminal snapshot  # BAD: guessing
```

### Wait then act

```bash
agent-terminal spawn my-app
agent-terminal wait "Ready"        # Ensure app is ready
agent-terminal snapshot            # Then snapshot
```

### Check state before action

```bash
agent-terminal snapshot --format json --render text | jq -r '.rows[]?.t' | grep "Error"  # Check for errors
agent-terminal press Enter                                                    # Then proceed
```

### Check for specific element

```bash
# Check if the first toggle is checked
agent-terminal snapshot | jq '.elements[] | select(.kind == "toggle") | {text, checked}' | head -1

# Find element at specific position
agent-terminal snapshot | jq '.elements[] | select(.row == 5 and .col == 10)'
```

### Retry on timeout

```bash
agent-terminal wait "Ready" -t 5000 || {
  agent-terminal snapshot --format json --render text   # Check what's on screen
  # Adjust approach based on actual state
}
```

---

## Deep-dive Documentation

For detailed patterns and edge cases, see:

| Reference | Description |
|-----------|-------------|
| [references/session-management.md](references/session-management.md) | Multi-session patterns, isolation, cleanup |
| [references/key-input.md](references/key-input.md) | Complete key combinations reference |
| [references/element-detection.md](references/element-detection.md) | Detection rules, confidence, patterns |

## Ready-to-use Templates

Executable workflow scripts:

| Template | Description |
|----------|-------------|
| [templates/vim-workflow.sh](templates/vim-workflow.sh) | Edit file with vim, save, exit |
| [templates/dialog-interaction.sh](templates/dialog-interaction.sh) | Handle dialog/whiptail prompts |
| [templates/multi-session.sh](templates/multi-session.sh) | Parallel TUI orchestration |
| [templates/element-detection.sh](templates/element-detection.sh) | Element detection demo |

Usage:
```bash
./templates/vim-workflow.sh /tmp/myfile.txt "File content here"
./templates/dialog-interaction.sh
./templates/multi-session.sh
./templates/element-detection.sh
```
