# 3. In-memory diff baseline, opt-in saved snapshots

Date: 2026-11-29
Status: accepted

## Context

Every `snapshot` used to be auto-saved as JSON under a "workspace" directory
(`.agent-terminal/snapshots/<session>/`), resolved at spawn time from the
caller's directory and promoted to the git root. `diff snapshot` compared
against the newest saved file. This wrote files into users' repositories
without being asked, needed the workspace concept (and a `--workspace`
override) just to find a baseline, and grew without bound.

## Decision

- The daemon keeps, per session, the last snapshot it returned (any format)
  in memory. A plain `diff` compares the current screen against it and then
  makes the current screen the new baseline. Without a baseline, `diff`
  records one and says so (`changed: null`).
- Saving is opt-in: `snapshot --save[=PATH]` writes the JSON snapshot to PATH
  or to `$XDG_STATE_HOME/agent-terminal/snapshots/{session}/` (mode 0600,
  50 most recent kept). Saved files are compared only when named:
  `diff --against FILE` (does not move the live baseline) or
  `diff --before A --after B` (offline, no daemon).
- The workspace concept, automatic history and `--workspace` are removed.

## Consequences

- Nothing is written to disk unless asked; nothing is written into project
  directories by default.
- Baselines don't survive a daemon restart; save explicitly when they must.
- The baseline is shared by all clients of a session: another client's
  snapshot moves it. Agents that need a fixed reference use `--save` +
  `--against`.
- `wait --change` / `--until-change` cover the common "did it change?" case
  without any snapshot bookkeeping.
