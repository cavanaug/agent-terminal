# Session management

A **session** is one program running in its own PTY, with its own emulated
screen, owned by the agent-terminal daemon. Sessions are addressed by name (or
id) with `-s NAME`.

## Spawning

```bash
agent-terminal spawn -- htop                              # named "default" (or s1, s2, … if taken)
agent-terminal spawn --name ed -- vim notes.md
agent-terminal spawn --name ed2 --size 160x50 --term direct -- nvim notes.md
agent-terminal spawn --name job --cwd /srv/app --env RUST_LOG=debug --env PORT=0 -- cargo run
agent-terminal spawn --name pure --clean-env -- bash --noprofile --norc -i
```

- Everything after `--` is the program and its arguments, passed as-is.
  Without `--` the command fails with a hint showing the corrected command.
  agent-terminal's own options go before `--`.
- `spawn` prints the session name (`{"ok":true,"data":{"session":"ed","id":"…"}}`
  with `--json`).

### Names

- Default: `default` if no session has that name, else `s1`, `s2`, …
- Allowed: `[A-Za-z0-9_-]`, 1–64 characters, not starting with `-`; a name
  can't equal another session's id. Taken names fail with `DUPLICATE_SESSION`.

### Environment and working directory

The program starts with **your** environment and **your** current directory
(the shell where you ran `spawn`), not the daemon's:

- `--cwd DIR` — start somewhere else (relative paths are resolved against
  your current directory).
- `--env K=V` — add or override a variable (repeatable).
- `--clean-env` — start from only `PATH`, `HOME`, `USER`, `LANG`, `LC_*`,
  `SHELL` (plus any `--env`). Useful for reproducible runs.
- `TERM`/`COLORTERM` always come from `--term`:
  `mono` (xterm-mono), `basic` (xterm), `16color` (xterm-16color),
  `256color` (xterm-256color, default), `direct` (xterm-direct +
  `COLORTERM=truecolor`).
- `AGENT_TERMINAL_*` variables are removed from the program's environment.

### Size

`--size COLSxROWS`, default `80x24`, each dimension 1–500. Change it later with
`resize`:

```bash
agent-terminal resize -s ed 120x40
agent-terminal resize -s ed 120 40 --until-change --settle 100
```

## Targeting

```bash
agent-terminal snapshot -s ed
AGENT_TERMINAL_SESSION=ed agent-terminal snapshot     # same, via the environment
```

Without `-s` (or `AGENT_TERMINAL_SESSION`):

1. the session named `default`, if it exists;
2. else the only session, if there is exactly one;
3. else `NO_SESSION` (none) or `AMBIGUOUS_SESSION` (several; the message lists
   them). Both exit 3.

An unknown name is `SESSION_NOT_FOUND` (exit 3).

## Listing

```bash
agent-terminal ls
```

```
NAME     STATUS     PID    SIZE    AGE  COMMAND
default  running    41872  80x24   5m   htop
ed       exited(0)  41901  120x40  2m   vim notes.md
```

With `--json`: `data.sessions[]` with `id`, `name`, `command` (argv array),
`created_at`, `status` (`running`/`exited`), `exit_code` or `signal` and
`exited_at` once exited, `pid`, `cols`, `rows`.

## Session status and exited sessions

A session is `running` until its program exits, then `exited` — with an exit
code (`exited(0)`, `exited(1)`) or a signal (`exited(SIGTERM)`).

An exited session is **kept**, with its final screen:

- `snapshot` shows the final screen; the header says `status=exited(0)` and
  JSON has `"status":"exited","exit_code":0`.
- `wait --exit` returns once the program has exited (immediately if it
  already has) and exits 0 whatever the program's status; with `--json`,
  `data.exit_code` (or `data.signal`) holds it.
- `wait TEXT` / `--regex` on an exited session checks the final screen once
  and fails with `SESSION_EXITED` (exit 5) if the text isn't there — it won't
  wait for output that can never come.
- `diff` still works.
- Input (`send`, `type`, `press`, `click`, `scroll`) and `resize` fail with
  `SESSION_EXITED` (exit 5).

Exited sessions are removed by `close`, or automatically **10 minutes** after
the exit.

```bash
agent-terminal spawn --name t -- cargo test
agent-terminal wait -s t --exit -t 600000
agent-terminal snapshot -s t --format text --rows -15:    # the summary
agent-terminal close t
```

## Closing

```bash
agent-terminal close ed        # by name
agent-terminal close -s ed     # same
agent-terminal close           # the implicit session (default / the only one)
agent-terminal stop            # every session and the daemon
```

`close` kills the program if it is still running and removes the session. A
kill sends SIGHUP to the program's process group, then SIGTERM after 100 ms,
then SIGKILL after another 400 ms. `stop` closes all sessions and shuts the
daemon down.

## The daemon and instances

The daemon starts automatically on the first command and exits after **5
minutes** with no running sessions and no client connections.

An **instance** is one daemon with its own socket and its own set of sessions,
selected with `--instance NAME` or `AGENT_TERMINAL_INSTANCE` (default
`default`). Instances never see each other's sessions, so independent jobs
(e.g. parallel test runs) can use the same session names safely:

```bash
agent-terminal --instance ci-1 spawn --name app -- ./app
agent-terminal --instance ci-1 stop
```

Instance names use the same rules as session names; invalid names are
`INVALID_INPUT`.

### Runtime directory

The first of:

1. `$AGENT_TERMINAL_SOCKET_DIR`
2. `$XDG_RUNTIME_DIR/agent-terminal`
3. `$TMPDIR/agent-terminal-$UID` (or `/tmp/agent-terminal-$UID`)

It contains `{instance}.sock`, `{instance}.lock`, `{instance}.pid` and the
daemon log `{instance}.log` (truncated at start-up when over 1 MiB). The
directory must belong to you and not be a symlink; directories agent-terminal
creates are mode 0700.

### Versions

Each client checks the daemon's protocol version. After an upgrade, an old
daemon with no running sessions is replaced automatically. If it still has
running sessions you get `PROTOCOL_MISMATCH` (exit 6); `agent-terminal stop`
kills them and the next command starts a fresh daemon. A 0.2 daemon (from
before the version check) is never replaced automatically, even with no
sessions: it reports `PROTOCOL_MISMATCH` until you run `agent-terminal stop`.

## Environment variables

| Variable | Meaning |
|---|---|
| `AGENT_TERMINAL_SESSION` | Default for `-s` |
| `AGENT_TERMINAL_INSTANCE` | Default for `--instance` |
| `AGENT_TERMINAL_JSON` | `1` = `--json` |
| `AGENT_TERMINAL_SOCKET_DIR` | Runtime directory |
| `AGENT_TERMINAL_LOG` | Client log filter (stderr, default `warn`); falls back to `RUST_LOG` |

## Patterns

Several sessions side by side — always name them and pass `-s`:

```bash
agent-terminal spawn --name ed -- vim main.py
agent-terminal spawn --name run --env PS1='$ ' -- bash --noprofile --norc -i
agent-terminal send -s ed 'iprint("hi")<Esc>:w<CR>'
agent-terminal wait -s run '$ '
agent-terminal send -s run 'python main.py<CR>' --until hi
agent-terminal close ed
agent-terminal close run
```

Clean up in scripts with a trap:

```bash
trap 'agent-terminal close app >/dev/null 2>&1 || true' EXIT
```
