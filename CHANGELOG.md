# Changelog

## 0.3.0 — 2026-11-29

A redesign of the CLI and runtime. Breaking: scripts written for 0.2 need
the migration table below. The agent guide is now built into the binary:
`agent-terminal skill`.

### Highlights

- **Real-terminal behaviour.** PTY output is consumed continuously (no stalls
  when nobody polls), terminal queries (cursor position, device attributes,
  colours, kitty keyboard) are answered, and the final screen of an exited
  program stays readable for 10 minutes (`status=exited(0)`).
- **`send` with vim key notation**: `send 'ihello<Esc>:wq<CR>'`. `type` is now
  strictly literal (bracketed paste when enabled); `press` takes one key per
  argument in the same notation (brackets optional: `press Enter C-c S-Tab`)
  and `--repeat N`.
- **Honest key encoding** for the program's keyboard mode (legacy,
  modifyOtherKeys, kitty). Combinations that can't be expressed fail with
  `UNSUPPORTED_KEY` instead of silently losing a modifier.
- **Observe flags** on every input command: `--until`, `--until-regex`,
  `--until-change`, `--settle`, `-t`, `--snapshot`.
- **Unified `wait`**: text, `--regex`, `--gone`, `--change [HASH]`,
  `--stable MS`, `--exit`.
- **Snapshots**: `--format text|json|ansi`, JSON schema 1 with a hex `hash`,
  `--rows A:B`, `-n`, `--no-header`, `--elements` with refs and
  `click @eN` / `click --text`.
- **`diff`** against an in-memory baseline, a saved file, or two files.
- **`batch`** runs many steps over one connection.
- **Clean output**: `--json` envelope, `error[CODE]` messages with hints,
  meaningful exit codes (2 input, 3 not found, 4 timeout, 5 exited, 6 daemon,
  7 unsupported).
- **Runtime**: daemon instances (`--instance`), private runtime dir under
  `$XDG_RUNTIME_DIR`, race-free start-up, logs in `{runtime}/{instance}.log`,
  protocol version check (a still-running 0.2 daemon is reported as
  `PROTOCOL_MISMATCH` and never stopped automatically, even when idle: run
  `agent-terminal stop`). Spawned programs inherit the caller's environment
  and working directory (`--env`, `--clean-env`, `--cwd`).

### Breaking changes

- `spawn` requires `--` before the program.
- `type` no longer processes backslash escapes.
- Output: text by default and quiet on success; JSON only with `--json` and
  always wrapped in `{"ok":…}`. Exit codes changed (see README).
- Snapshot JSON is schema 1: `content_hash` (integer) → `hash` (16 hex chars,
  also covers style and cursor); added `schema`, `session`, `status`,
  `exit_code`/`signal`; blank rows are omitted; `elements` only with
  `--elements`, each with a `ref`; the legacy `text`, `style_map`, `color_map`
  fields are gone.
- `snapshot` defaults to `ansi` on a terminal and `text` when piped (`json` with
  `--json`).
- No automatic snapshot history and no workspace: use `snapshot --save` and
  `diff --against`.
- `AGENT_TERMINAL_SESSION` now selects the default **PTY session** (same as
  `-s`). The daemon is selected with `AGENT_TERMINAL_INSTANCE`.
- Runtime dir: `~/.agent-terminal` and `/tmp/agent-terminal` are no longer
  used; the fallback is `$TMPDIR/agent-terminal-$UID`.
- Exited sessions are kept (until `close` or 10 minutes), so their names stay
  taken.
- Removed: `examples` (use `skill`), `key` (use `press`), `wait-for` (use
  `wait`), `list-sessions` (use `ls`), `kill` (use `close`),
  `snapshot --await-change/--settle/--workspace`, `diff snapshot`,
  `spawn --workspace`. There are no aliases for the old names.

### Migration

| 0.2 | 0.3 |
|---|---|
| `spawn --name x vim f` | `spawn --name x -- vim f` |
| `spawn -n x …` | `spawn --name x -- …` |
| `spawn --geometry 120x40 …` | `spawn --size 120x40 -- …` |
| `spawn --xterm direct …` | `spawn --term direct -- …` |
| `press "Ctrl+C"` | `press C-c` or `send '<C-c>'` |
| `press ArrowUp` | `press Up` |
| `press "Tab Tab Enter"` | `press Tab Tab Enter` |
| `press "Escape : w q Enter"` | `send '<Esc>:wq<CR>'` |
| `type ":wq"` + `press Enter` | `send ':wq<CR>'` |
| `type "a\nb"` (escape processing) | `send 'a<CR>b'` or `type $'a\nb'` |
| `HASH=$(snapshot … \| jq .content_hash)`; `press Enter`; `snapshot --await-change $HASH --settle 100` | `press Enter --until-change --settle 100` |
| `snapshot --await-change H --settle 100` | `wait --change H --stable 100` |
| `wait-for "Ready"` | `wait 'Ready'` |
| `wait "err" --regex` | `wait --regex 'err'` |
| `list-sessions` | `ls` |
| `kill -s x` | `close x` |
| `resize 120 40` | unchanged, or `resize 120x40` |
| `diff snapshot -s x` | `diff -s x` |
| `diff snapshot --baseline F` | `diff --against F` |
| `diff snapshot --before A --after B` | `diff --before A --after B` |
| `--workspace DIR` + automatic history | `snapshot --save[=PATH]` + in-memory baseline for `diff` |
| `snapshot --format json` for screen text | `snapshot --format text` (or `--format json --render text`) |
| `.content_hash` (u64) | `.hash` (hex string) |
| `.elements` (always present) | `snapshot --elements`, `.elements[].ref` |
| `AGENT_TERMINAL_SESSION` (daemon selector) | `AGENT_TERMINAL_INSTANCE`; `AGENT_TERMINAL_SESSION` is now the default `-s` |
| `RUST_LOG` for the client | `AGENT_TERMINAL_LOG` (falls back to `RUST_LOG`) |
| `examples` | `skill` |
| JSON responses tagged `type: "session_created"`, `"screen_state"`, … | `--json` envelope `{"ok":true,"data":…}` |
| most failures → exit 1 | exit codes 1–7 by category |

After upgrading, run `agent-terminal stop` once if a 0.2 daemon is still
running (`PROTOCOL_MISMATCH`, with or without sessions); it kills that
daemon's sessions.
