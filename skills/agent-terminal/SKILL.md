---
name: agent-terminal
description: Automates terminal TUI applications through managed PTY sessions. Use when the user needs to interact with a terminal app, drive an interactive CLI, inspect a live terminal screen, fill a TUI form, navigate menus, or automate keyboard-driven workflows in tools like vim, htop, lazygit, dialog, database shells, REPLs, or other curses-style apps.
allowed-tools: Bash(agent-terminal:*)
---

# Terminal automation with agent-terminal

agent-terminal runs programs in PTYs owned by a background daemon (auto-started)
and lets you send input, wait for the screen, and read it back. If something
here disagrees with `agent-terminal <command> --help`, trust the help.

## Core loop

```bash
agent-terminal spawn --name app -- htop          # 1. start (command after --)
agent-terminal wait -s app 'Load average'        # 2. wait until ready
agent-terminal press -s app F6 --until-change --settle 100   # 3. act + observe
agent-terminal snapshot -s app --format text     # 4. read the screen
agent-terminal close app                         # 5. clean up
```

- `spawn` prints the session name. Without `--name`: `default`, then `s1`, `s2`, …
- `--` before the program is required for `spawn` (and only there). Options
  of agent-terminal itself can go before or after positionals elsewhere:
  `press Enter -s app` and `press -s app Enter` are the same.
- Without `-s`, commands target the session named `default`, else the only
  session; with several sessions and no `default` you get `AMBIGUOUS_SESSION`.
  Name your sessions and pass `-s` when running more than one.

## Quoting rule

**Always single-quote vim notation.** Unquoted `<` and `>` are shell
redirections: `send <CR>` tries to read a file named `CR`.

```bash
agent-terminal send -s app ':wq<CR>'       # right
agent-terminal send -s app :wq<CR>         # WRONG: shell redirection
```

Single quotes also stop the shell from expanding `$`, `!`, and `*`.

## send vs type vs press

| You want to… | Use | Example |
|---|---|---|
| Type text and keys together | `send` (vim notation) | `send 'ihello<Esc>:wq<CR>'` |
| Run a shell command | `send` | `send 'ls -la<CR>'` |
| Paste arbitrary text exactly (code, `<`, `\`) | `type` | `type 'if a < b { x = "C:\new" }'` |
| Paste multi-line text | `type` (bracketed paste if enabled) | `type "$(cat snippet.py)"` |
| Press one or more keys | `press` | `press Enter`, `press C-c`, `press Tab Tab Enter` |
| Repeat a key | `press --repeat` | `press Down --repeat 5` |

- `send`: text outside `<…>` is literal; `<…>` is a key. A newline in the
  text is sent as Enter. Several arguments are concatenated with no
  separator: `send 'ls -la' '<CR>'` = `send 'ls -la<CR>'`.
- `type`: nothing is interpreted — no `<…>`, no backslash escapes. Several
  arguments are joined with one space. `--paste auto|always|never` controls
  bracketed paste (default `auto`: only when the program enabled it and the
  text has a newline or control character).
- `press`: each argument (split on spaces) is one key; multi-character text
  like `:wq` is an error. Accepts `<C-x>`, `C-x`, `Ctrl+x`, `Control+X`,
  `Ctrl-x`, `ArrowUp`, `Up`, `PgDn`, `F5`, `Space`, `Plus`, `q`, `:`.
- `--delay MS` on `send`/`press` paces the input (slow TUIs).

Common keys: `<CR>` `<Esc>` `<Tab>` `<S-Tab>` `<BS>` `<Del>` `<Space>`
`<Up>` `<Down>` `<Left>` `<Right>` `<Home>` `<End>` `<PageUp>` `<PageDown>`
`<F1>`…`<F12>`, modifiers `C-` (Ctrl) `M-`/`A-` (Alt) `S-` (Shift) `D-`
(Super). `<lt>` is a literal `<`. Full reference:
`agent-terminal skill agent-terminal/references/key-notation`.

## Observe flags: act and wait in one call

`send`, `type`, `press`, `click`, `scroll`, `resize` accept:

| Flag | Waits until |
|---|---|
| `--until TEXT` | TEXT is on screen |
| `--until-regex RE` | RE matches the screen |
| `--until-change` | the screen differs from right before the input |
| `--settle MS` | no change for MS (after the condition, if any) |
| `-t, --timeout MS` | total budget (default 30000) |
| `--snapshot` | then print the screen |

```bash
agent-terminal send -s sh 'cargo build<CR>' --until-regex 'Finished|error' -t 300000
agent-terminal press -s app Enter --until-change --settle 100 --snapshot
agent-terminal send -s ai 'summarize the repo<CR>' --until-change --settle 3000 -t 120000
```

`--until`/`--until-regex` (like `wait`) match the untrimmed screen — rows
joined by `\n`, trailing spaces kept — so `--until '$ '` can match a prompt.

Choose the condition carefully: `--until` matches anywhere on the screen,
including the command you just typed (`send 'echo done<CR>' --until done`
returns immediately). Wait for output only the program prints, or use
`--until-change --settle`.

Timeout exits 4 (`TIMEOUT`), but the input **was** sent — don't resend
blindly; take a snapshot first.

## wait recipes

```bash
agent-terminal wait -s app 'Ready'                 # text appears
agent-terminal wait -s app --regex 'error|warning' # regex matches (-r RE; not with TEXT)
agent-terminal wait -s sh '$ '                     # prompt, trailing space included
agent-terminal wait -s app 'Loading…' --gone       # spinner/text disappears
agent-terminal wait -s app -r '[0-9]+%' --gone     # regex no longer matches
agent-terminal wait -s app --change                # screen changed since last input
agent-terminal wait -s app --stable 500            # quiet for 500 ms
agent-terminal wait -s app 'Done' --stable 200     # appears, then quiet
agent-terminal wait -s job --exit -t 600000        # program exits (exit 0 whatever its status)
agent-terminal wait -s app 'Ready' --snapshot      # and print the screen
```

`wait` prints nothing on success; use the exit code. For `--exit`, the
program's own status is in `--json` output (`data.exit_code` or
`data.signal`) and in the snapshot header (`status=exited(1)`). Prefer `wait`/observe
flags over `sleep`.

## Snapshot recipes

```bash
agent-terminal snapshot -s app --format text            # header + rows (default when piped)
agent-terminal snapshot -s app --format text -n         # numbered rows: "12│…"
agent-terminal snapshot -s app --format text --rows 20:35   # a region (half-open)
agent-terminal snapshot -s app --format text --rows -3:     # last three rows
agent-terminal snapshot -s app --format json --rows 0:5 --render text   # structured, no styles
agent-terminal snapshot -s app --format ansi            # colours, for a human
```

Text header: `# session=app size=80x24 cursor=6,0 visible hash=0123456789abcdef status=running`
(`status=exited(0)` after exit). Trailing blank rows are dropped.

JSON (schema 1): `rows[]` of `{"r":row,"t":text,"spans":[…]}` (blank rows
omitted), `cursor`, `hash`, `status` (`running`/`exited` + `exit_code` or
`signal`). Pull fields with jq:

```bash
agent-terminal snapshot -s app --format json | jq -r '.rows[] | "\(.r): \(.t)"'
agent-terminal snapshot -s app --format json | jq -r '.hash'
```

Read the rows around what you changed rather than trusting status bars.

### Elements and click

```bash
agent-terminal snapshot -s app --format text --elements
# … screen rows …
# @e1 toggle 3,4 w=3 "[x]" checked
# @e2 button 9,8 w=8 "[Cancel]"
# @e3 button 9,20 w=6 "[Save]" focused
agent-terminal click -s app @e2                    # click that element
agent-terminal click -s app --text 'Save'          # or the first 'Save' on screen
agent-terminal click -s app 9 12                   # or row 9, column 12 (0-indexed)
```

- Refs come from the session's last `--elements` snapshot; after the screen
  changes take a new one (`STALE_REF` otherwise).
- `click` only works if the program enabled mouse reporting; otherwise
  `MOUSE_NOT_ENABLED` (exit 7) and nothing is sent — use keys (`Tab`, arrows,
  `Enter`, `Space`).
- Elements are heuristics (see `references/element-detection.md`); row text is
  the ground truth.

## diff

```bash
agent-terminal snapshot -s app --format text > /dev/null   # baseline = last snapshot
agent-terminal press -s app Tab --until-change
agent-terminal diff -s app                                 # what changed (rows, cursor, styles)
agent-terminal snapshot -s app --save=/tmp/before.json     # keep a baseline on disk
agent-terminal diff -s app --against /tmp/before.json
```

## Exit codes for control flow

| Exit | Meaning | Typical reaction |
|---|---|---|
| 0 | success | continue |
| 1 | spawn/write/internal failure | read stderr |
| 2 | bad input: `INVALID_INPUT`, `UNKNOWN_KEY`, `UNSUPPORTED_KEY`, usage | fix the command |
| 3 | not found: session, element ref, `--text` | `ls`, new `snapshot --elements` |
| 4 | `TIMEOUT` | snapshot and decide |
| 5 | `SESSION_EXITED` | program ended; snapshot shows the final screen |
| 6 | daemon unavailable / `PROTOCOL_MISMATCH` | see Troubleshooting |
| 7 | `MOUSE_NOT_ENABLED`, `NOT_SUPPORTED` | use keys |

```bash
if agent-terminal wait -s sh 'PASS' -t 60000; then echo ok
else case $? in 4) echo "timed out";; 5) echo "exited";; *) exit 1;; esac; fi
```

Errors are on stderr as `error[CODE]: message` plus `hint: …`. With `--json`
every command prints one line: `{"ok":true,"data":{…}}` or
`{"ok":false,"error":{"code","message","hint"}}`.

## batch

Several steps over one connection; stops at the first failure
(`--keep-going` to continue), exit code of the first failing step:

```bash
agent-terminal -s sh batch "send 'ls<CR>' --settle 200" "snapshot --format text"
```

Steps can also come from stdin, one per line, as command lines or JSON argv
arrays: `["press","Down","--repeat","3"]`.

## Sessions

```bash
agent-terminal spawn --name ed --size 120x40 -- vim notes.md
agent-terminal spawn --name t --cwd /srv/app --env DEBUG=1 -- ./run.sh
agent-terminal ls                    # NAME STATUS PID SIZE AGE COMMAND
agent-terminal resize -s ed 160x50
agent-terminal close ed              # kill + remove
agent-terminal stop                  # daemon and all sessions
```

The program gets your environment and current directory. Exited sessions
keep their final screen (`snapshot`, `wait --exit`, `diff` still work) until
`close`, or 10 minutes. More: `references/session-management.md`.

## Troubleshooting

- **`UNKNOWN_KEY`** — a `<Name>` that isn't a key (`<Foo>`); the error suggests
  the closest name. For a literal `<Foo>` use `type '<Foo>'` or `send '<lt>Foo>'`.
- **`UNSUPPORTED_KEY`** — the key exists but the program's terminal mode
  can't express it (e.g. `C-S-c`, `S-Enter`, `C-Tab`, `C-1`, Super). Classic
  terminals send the same bytes for `C-S-c` and `C-c`; agent-terminal refuses
  instead of silently dropping a modifier. It works once the program enables
  the kitty keyboard protocol or modifyOtherKeys. Otherwise pick a different
  binding.
- **`MOUSE_NOT_ENABLED`** — the program didn't turn on mouse reporting; use keys.
- **`SESSION_EXITED`** — the program has ended. `snapshot` shows the final
  screen and status; `close` it and `spawn` again.
- **`PROTOCOL_MISMATCH`** — a daemon from another agent-terminal version is
  running sessions (a 0.2 daemon reports it even with none).
  `agent-terminal stop` (kills them), then retry.
- **`AMBIGUOUS_SESSION` / `NO_SESSION`** — pass `-s NAME`; `ls` lists sessions.
- **Nothing happens after input** — check the screen (`snapshot`), check you
  targeted the right session, try `--delay 20` for slow apps.
- **Daemon log** — `{runtime dir}/{instance}.log`; client logs: `AGENT_TERMINAL_LOG=debug`.

## Good habits

- Start with a deterministic program (`bash --noprofile --norc -i`,
  `nvim --clean`) when debugging; confirm in the realistic setup after.
- Prove which binary/config you launched before trusting a result.
- Isolate a strange behaviour in a tiny session before blaming the app.
- Use separate `--instance NAME` daemons for parallel, independent runs.

## Bundled docs

`agent-terminal skill --list` shows everything; `agent-terminal skill NAME`
prints one:

- `agent-terminal/references/key-notation` — full key reference and encodings
- `agent-terminal/references/session-management` — sessions, instances, lifecycle
- `agent-terminal/references/element-detection` — element heuristics
- `agent-terminal-nvim` — Neovim-specific verification
- Templates: `agent-terminal/templates/*.sh` (vim, dialog, multi-session,
  elements), e.g. `agent-terminal skill agent-terminal/templates/vim-workflow.sh`
