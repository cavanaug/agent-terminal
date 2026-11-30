# agent-terminal

Terminal automation for AI agents: a daemon manages PTY-backed terminal sessions and exposes them to a CLI for capturing screen state and driving keyboard/mouse input. This glossary fixes the names for the concepts the codebase is built around.

## Language

### Sessions

**Session**:
A single PTY-backed terminal program managed by the daemon, addressable by name (or id) and holding its own emulated screen.
_Avoid_: Process, terminal, instance.

**Session status**:
Whether a session's program is `running` or has `exited` (with an exit code or a signal). An exited session keeps its final screen until it is closed or its 10-minute TTL expires.
_Avoid_: Dead, zombie, tombstone, closed (closing removes the session).

**Daemon**:
The long-lived background process that owns all sessions of one instance and serves CLI requests over a Unix socket.
_Avoid_: Server (when you mean the daemon as a whole), service.

**Instance**:
One daemon and its socket, runtime files and sessions, selected by `--instance` / `AGENT_TERMINAL_INSTANCE` (default `default`). Instances are fully independent.
_Avoid_: Session (for the daemon selector), workspace, namespace.

### Snapshots

**Snapshot**:
A captured state of a session's screen at a point in time, rendered as text, ANSI or JSON (schema 1).
_Avoid_: Screenshot (reserved for a future visual-capture feature), capture, frame.

**Screen hash**:
The 16-hex-character fingerprint of a screen (size, cursor, every cell's text, style and colours); any visible change changes it.
_Avoid_: Content hash, checksum.

**Element ref**:
A per-snapshot handle (`e1`, `e2`, … in reading order) for an element detected by `snapshot --elements`, used as `click @eN` against the session's last `--elements` snapshot.
_Avoid_: Element id, selector, handle (unqualified).

**Baseline**:
The snapshot a live `diff` compares against: the last snapshot the daemon returned for the session, kept in memory. Saved snapshot files are only compared when named explicitly.
_Avoid_: History, previous snapshot (on disk), workspace snapshot.

**Snapshot diff**:
The computed difference between two snapshots of the same session.
_Avoid_: Delta, change set.

### Input

**Input intent**:
A single agent-issued action that drives a session: sending text and keys, typing literal text, pressing keys, clicking, scrolling, or resizing. The unit the daemon turns into terminal bytes and writes to a session.
_Avoid_: Command (reserved for the CLI/daemon request envelope), event, action.

**Key notation**:
The vim-style syntax `send` accepts: literal text mixed with `<…>` key tokens such as `<CR>`, `<Esc>`, `<C-x>`, `<lt>`. `press` takes one such key per argument, with the brackets optional (`C-x`, `S-Tab`).
_Avoid_: Key string, escape syntax, key codes.

**Observe flags**:
The options on input commands that wait for the result in the same call: `--until`, `--until-regex`, `--until-change`, `--settle`, `-t`, `--snapshot`.
_Avoid_: Await flags, wait options (reserved for the `wait` command).

**Input dispatch**:
Turning an input intent into encoded terminal bytes for the program's current keyboard mode and writing them to the resolved session.
_Avoid_: Input handling, key handling, sending.
