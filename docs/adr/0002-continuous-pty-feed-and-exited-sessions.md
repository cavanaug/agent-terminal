# 2. Continuous PTY feed and exited sessions

Date: 2026-11-29
Status: accepted

## Context

PTY output used to reach the terminal emulator only when a client asked for a
snapshot ("drain" with a short timeout) through a bounded channel. A program
that wrote a lot of output while nobody was polling blocked on a full PTY;
terminal queries (cursor position, device attributes, colour queries) went
unanswered so some programs stalled at start-up; and when a program exited,
its session was removed within ~500 ms — the final screen, often the most
interesting one (test summary, error message), was lost.

## Decision

- Each session has a reader thread that continuously reads the PTY and feeds
  the emulator. Snapshots read emulator state directly. A generation counter
  (watch channel) and a last-change time drive `wait` and observe flags
  without polling.
- The reader answers terminal queries from the real emulator state (DSR, DA1,
  DA2, OSC 10/11 colours, kitty keyboard query) and tracks keyboard modes,
  handling sequences split across reads.
- On EOF the session becomes `Exited { code | signal }` and keeps its final
  screen. It can still be snapshotted, diffed and waited on (`wait --exit`).
  Input to it fails with `SESSION_EXITED`. It is removed by `close`, or 10
  minutes after exit.
- Kills go to the process group (SIGHUP, SIGTERM after 100 ms, SIGKILL after
  another 400 ms) and always reap the child, off the async runtime.

## Consequences

- Programs behave as in a real terminal: no stalls on output or queries.
- Agents can read results after a command-line program finishes.
- Exited sessions keep their names until closed or expired, so re-spawning
  with the same name requires `close` first.
- The daemon's idle shutdown counts only running sessions, so exited
  sessions never keep it alive.
- A per-session mutex guards the emulator; it is never held across `.await`.
