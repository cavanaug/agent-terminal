# agent-terminal

Terminal automation for AI agents: a daemon manages PTY-backed terminal sessions and exposes them to a CLI for capturing screen state and driving keyboard/mouse input. This glossary fixes the names for the concepts the codebase is built around.

## Language

### Sessions

**Session**:
A single PTY-backed terminal application managed by the daemon, addressable by name and holding its own emulated screen.
_Avoid_: Process, terminal, instance.

**Daemon**:
The long-lived background process that owns all sessions and serves CLI requests over a Unix socket.
_Avoid_: Server (when you mean the daemon as a whole), service.

**Workspace**:
The directory anchor a session is bound to, used to locate that session's saved snapshot history.
_Avoid_: Project root, cwd (the workspace is derived from the anchor, not identical to it).

### Snapshots

**Snapshot**:
A captured state of a session's screen at a point in time.
_Avoid_: Screenshot (reserved for a future visual-capture feature), capture, frame.

**Snapshot diff**:
The computed difference between two snapshots of the same session.
_Avoid_: Delta, change set.

### Input

**Input intent**:
A single agent-issued action that drives a session: typing text, sending keys, clicking, scrolling, or resizing. The unit the daemon turns into terminal bytes and writes to a session.
_Avoid_: Command (reserved for the CLI/daemon request envelope), event, action.

**Input dispatch**:
Turning an input intent into encoded terminal bytes and writing them to the resolved session.
_Avoid_: Input handling, key handling, sending.
