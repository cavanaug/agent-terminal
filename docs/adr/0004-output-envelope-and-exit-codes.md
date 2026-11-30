# 4. Output envelope and exit codes

Date: 2026-11-29
Status: accepted

## Context

Commands printed ad-hoc JSON (different shapes per command, some with a
`type` tag), the first call that auto-started the daemon could print log
lines to stdout, and nearly every failure exited 1. Agents had to parse
messages to tell a timeout from a typo from a missing session, and shell
scripts couldn't branch on outcomes.

## Decision

- stdout carries only the result. Logs go to stderr (client, default level
  `warn`, `AGENT_TERMINAL_LOG`) or the instance log file (daemon).
- Text mode is quiet: input and `wait` commands print nothing on success,
  `spawn` prints the session name, `ls` a table, `snapshot` the screen.
  Errors go to stderr as `error[CODE]: message` and an optional `hint: …`.
- `--json` (or `AGENT_TERMINAL_JSON=1`) prints exactly one line:
  `{"ok":true,"data":…}` or `{"ok":false,"error":{"code","message","hint"}}`;
  `--pretty` indents it. `batch` wraps step envelopes in `data.steps`.
- Error codes map to stable exit codes by category:

  | exit | codes |
  |---|---|
  | 1 | `SPAWN_FAILED`, `WRITE_FAILED`, `INTERNAL` |
  | 2 | `INVALID_INPUT`, `UNKNOWN_KEY`, `UNSUPPORTED_KEY`, usage errors |
  | 3 | `SESSION_NOT_FOUND`, `NO_SESSION`, `AMBIGUOUS_SESSION`, `DUPLICATE_SESSION`, `STALE_REF`, `NOT_FOUND` |
  | 4 | `TIMEOUT` |
  | 5 | `SESSION_EXITED` |
  | 6 | `DAEMON_UNAVAILABLE`, `PROTOCOL_MISMATCH` |
  | 7 | `MOUSE_NOT_ENABLED`, `NOT_SUPPORTED` |

## Consequences

- Scripts and agents branch on `$?` (e.g. retry on 4, re-spawn on 5, fall back
  to keys on 7) without parsing text.
- The envelope and the codes are a public contract; adding codes is fine,
  changing a code's exit category is a breaking change.
- Snapshot JSON (schema 1) is nested under `data` in `--json` mode, so plain
  `snapshot --format json` and `--json` output differ by the envelope only.
