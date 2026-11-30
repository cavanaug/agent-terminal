<p align="center">
  <img src="assets/agent-terminal.png" alt="agent-terminal - Terminal automation CLI enabling AI agents to control TUI applications" width="400">
</p>

<h1 align="center">agent-terminal</h1>

<p align="center">
  <sub>The terminal equivalent of <a href="https://github.com/vercel-labs/agent-browser">agent-browser</a></sub>
</p>

<p align="center">
  <strong>Drive TUI programs in real PTYs — built for AI agents</strong><br>
  <em>vim, htop, lazygit, dialog, REPLs, database shells, AI TUIs…</em>
</p>

---

agent-terminal runs terminal programs in pseudo-terminals owned by a small
background daemon, and gives you a CLI to type into them, press keys, click,
wait for the screen to change, and read the screen back as text, ANSI or JSON.

- **Behaves like a real terminal.** Output is consumed continuously (programs
  never stall), terminal queries are answered, and the final screen stays
  readable after the program exits.
- **One honest key model.** Vim-style key notation (`'ihello<Esc>:wq<CR>'`).
  Every key is encoded for the program's current keyboard mode or rejected
  with an error — modifiers are never silently dropped.
- **Act and observe in one call.** `send … --until 'Saved' --settle 100`.
- **Clean machine output.** Results on stdout, errors on stderr, a stable
  `--json` envelope and meaningful exit codes.
- **Docs ship in the binary.** `agent-terminal skill` prints the agent guide.

## Install

**Homebrew** (macOS and Linux):

```bash
brew install cavanaug/tap/agent-terminal
```

**Release tarball** (Linux x86_64/arm64 as static musl binaries; macOS
x86_64/arm64): download `agent-terminal-<target>.tar.gz` from the
[latest release](https://github.com/cavanaug/agent-terminal/releases/latest),
then

```bash
target=x86_64-unknown-linux-musl   # or aarch64-unknown-linux-musl, aarch64-apple-darwin, x86_64-apple-darwin
curl -fsSLO "https://github.com/cavanaug/agent-terminal/releases/latest/download/agent-terminal-$target.tar.gz"
curl -fsSLO "https://github.com/cavanaug/agent-terminal/releases/latest/download/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS          # macOS: shasum -a 256 --ignore-missing -c SHA256SUMS
tar -xzf "agent-terminal-$target.tar.gz"
install -m 0755 "agent-terminal-$target/agent-terminal" ~/.local/bin/agent-terminal
```

The tarball also contains shell completions, `LICENSE`, `README.md` and
`CHANGELOG.md`. Each release asset has a build-provenance attestation:
`gh attestation verify agent-terminal-$target.tar.gz -R cavanaug/agent-terminal`.

**From source** (stable Rust):

```bash
git clone https://github.com/cavanaug/agent-terminal
cd agent-terminal
./install.sh      # cargo install + copies the skills to ~/.agents/skills/
```

**Shell completions:**

```bash
agent-terminal completions bash > ~/.local/share/bash-completion/completions/agent-terminal
agent-terminal completions zsh  > ~/.zfunc/_agent-terminal
agent-terminal completions fish > ~/.config/fish/completions/agent-terminal.fish
```

Windows is not supported (the runtime needs Unix sockets and POSIX PTYs).

## Quick start

```bash
# Start a shell with a predictable prompt (the command always goes after --)
agent-terminal spawn --name sh --env PS1='$ ' -- bash --noprofile --norc -i

# Wait until the prompt is on screen
agent-terminal wait -s sh '$ '

# Run a command and wait for its output, then for the screen to settle
agent-terminal send -s sh 'echo $((6*7))<CR>' --until 42 --settle 100

# Read the screen
agent-terminal snapshot -s sh
# session=sh size=80x24 cursor=2,2 visible hash=5f0c1d9e2a7b4c83 status=running
$ echo $((6*7))
42
$

# Clean up
agent-terminal close sh
```

Always single-quote arguments that contain key notation: unquoted `<` and `>`
are shell redirections.

## Commands

Global options work with every command: `-s, --session NAME|ID`,
`--instance NAME`, `--json`, `--pretty`.

When `-s` is omitted, the target is the session named `default` if it exists,
else the only session; otherwise the command fails with `NO_SESSION` or
`AMBIGUOUS_SESSION`.

### Sessions

```bash
agent-terminal spawn -- htop                         # name: default (then s1, s2, …)
agent-terminal spawn --name ed --size 120x40 -- vim notes.md
agent-terminal spawn --name t --cwd /srv/app --env RUST_LOG=debug -- cargo run
agent-terminal spawn --name clean --clean-env --term 16color -- bash
agent-terminal ls                                    # NAME STATUS PID SIZE AGE COMMAND
agent-terminal close ed                              # kill if running, then remove
agent-terminal stop                                  # stop the daemon and every session
```

| `spawn` option | Meaning |
|---|---|
| `--name N` | Session name (`[A-Za-z0-9_-]`, 1–64 chars, not starting with `-`) |
| `--cwd DIR` | Working directory (default: your current directory) |
| `--env K=V` | Set a variable (repeatable); the rest of your environment is inherited |
| `--clean-env` | Inherit only `PATH`, `HOME`, `USER`, `LANG`, `LC_*`, `SHELL` |
| `--size COLSxROWS` | Terminal size, default `80x24`, max `500x500` |
| `--term mono\|basic\|16color\|256color\|direct` | Sets `TERM`/`COLORTERM`, default `256color` |

`spawn` prints the session name. Exited sessions keep their final screen and
stay listed (`exited(0)`, `exited(SIGKILL)`, …) until `close`, or for 10
minutes.

### Input

| Command | Sends | Use it for |
|---|---|---|
| `send STR...` | Text **and** keys in vim notation (arguments are concatenated) | Most input: `'ihello<Esc>:wq<CR>'` |
| `type TEXT` | Literal text, nothing interpreted (bracketed paste when the program enabled it) | Pasting arbitrary text, code, paths with `<` or `\` |
| `press KEY...` | Individual keys | `Enter`, `C-c`, `Down --repeat 5` |

```bash
agent-terminal send ':wq<CR>'
agent-terminal send 'ihello<Esc>' --delay 20          # one key/char every 20 ms
agent-terminal send 'ls -la' '<CR>'                   # = send 'ls -la<CR>' (no separator added)
agent-terminal type 'if a < b { x = "C:\new" }'       # arrives exactly as written
agent-terminal press Enter
agent-terminal press C-c
agent-terminal press Tab Tab Enter                    # one key per argument
agent-terminal press Down --repeat 5 --delay 50
agent-terminal click 10 4                             # row 10, column 4 (0-indexed)
agent-terminal click @e3                              # element ref from snapshot --elements
agent-terminal click --text 'Save' --nth 2 --button left --double
agent-terminal scroll up 5
agent-terminal resize 120x40                          # or: resize 120 40
```

`click` needs a program with mouse reporting enabled (otherwise
`MOUSE_NOT_ENABLED`). `scroll` sends wheel events if mouse reporting is on,
arrow keys on the alternate screen, and fails with `NOT_SUPPORTED` otherwise.

## Key notation

`send` uses vim notation: text outside `<…>` is typed literally, `<…>` is a
key. Names and modifiers are case-insensitive.

| Notation | Key |
|---|---|
| `<CR>` `<Enter>` `<Esc>` `<Tab>` `<BS>` `<Del>` `<Space>` | Named keys |
| `<Up>` `<Down>` `<Left>` `<Right>` `<Home>` `<End>` `<PageUp>` `<PageDown>` `<Insert>` `<F1>`…`<F12>` | Navigation and function keys |
| `<C-x>` `<M-x>` / `<A-x>` `<S-x>` `<D-x>` | Ctrl, Alt/Meta, Shift, Super; combinable: `<C-S-Up>` |
| `<lt>` | A literal `<` |

- A `<` that doesn't form a token (`a < b`) is plain text; a well-formed token
  with an unknown name (`<Foo>`) is an error (`UNKNOWN_KEY`) with a suggestion.
- `<C-a>` equals `<C-A>`; `<M-a>` differs from `<M-A>` (Alt+Shift+a).
- `press` takes one key per argument in the same notation, with the brackets
  optional: `press Enter C-c S-Tab '<C-S-Up>' q`. Other spellings such as
  `Ctrl+c` or `ArrowUp` are rejected with the notation form as the hint.
- Combinations a classic terminal can't distinguish — `C-S-c`, `S-Enter`,
  `C-Enter`, `C-Tab`, `C-1`, `S-1`, `S-Space`, anything with Super — fail with
  `UNSUPPORTED_KEY` unless the program enabled the kitty keyboard protocol or
  xterm modifyOtherKeys, in which case they are encoded in that protocol.

Full reference: `agent-terminal skill agent-terminal/references/key-notation`.

## Observe flags

`send`, `type`, `press`, `click`, `scroll` and `resize` can wait for the
result in the same call:

| Flag | Waits until |
|---|---|
| `--until TEXT` | `TEXT` appears on screen |
| `--until-regex RE` | `RE` matches the screen |
| `--until-change` | the screen differs from just before the input was written |
| `--settle MS` | the screen has been quiet for `MS` (after the condition above, if any) |
| `-t, --timeout MS` | total budget, default 30000 |
| `--snapshot` | then print a snapshot (under `data.snapshot` with `--json`) |

```bash
agent-terminal press Enter --until-change --settle 100 --snapshot
agent-terminal send 'make test<CR>' --until-regex 'passed|failed' -t 120000
```

On timeout the command exits 4 (`TIMEOUT`); the input **was** sent.

## wait

```bash
agent-terminal wait 'Ready'                 # text appears
agent-terminal wait --regex 'error|warning' # regex matches (or: -r 'error|warning')
agent-terminal wait 'Loading' --gone        # text disappears
agent-terminal wait -r '[0-9]+%' --gone     # regex no longer matches
agent-terminal wait --change                # screen changes after the last input
agent-terminal wait --change 5f0c1d9e2a7b4c83   # screen hash differs from this one
agent-terminal wait --stable 500            # unchanged for 500 ms
agent-terminal wait 'Done' --stable 200     # condition first, then stable
agent-terminal wait --exit -t 60000         # program exits (exit 0 whatever its status)
agent-terminal wait 'Ready' --snapshot      # print the screen when done
```

One primary condition (TEXT, `--regex RE`, `--change` or `--exit`), or
`--stable` alone; `--gone` works with TEXT or `--regex`. Default timeout
30000 ms. Waits are event-driven, not polled.

- TEXT, `--regex` and the observe flags `--until`/`--until-regex` match the
  **untrimmed** screen: rows joined by `\n`, trailing spaces kept, so
  `wait '$ '` matches a prompt.
- `wait --exit` succeeds once the program has exited, whatever its exit
  status; read it from `data.exit_code` / `data.signal` with `--json`, or
  from `ls` / the snapshot header (`status=exited(1)`). Waiting for text on an exited session checks the final screen once
and fails with `SESSION_EXITED` if it isn't there.

## snapshot

```bash
agent-terminal snapshot                          # ansi on a terminal, text when piped
agent-terminal snapshot --format text -n         # numbered rows: " 4│…"
agent-terminal snapshot --format json --rows -5: # last five rows, structured
agent-terminal snapshot --format json --render text   # no style spans
agent-terminal snapshot --elements               # detect buttons/inputs/toggles
agent-terminal snapshot --no-header
agent-terminal snapshot --save                   # also write the JSON snapshot to disk
agent-terminal snapshot --save=/tmp/before.json
```

- `--format text|json|ansi` (`json` by default with `--json`).
- `--render text,style,color` selects style data for `ansi`/`json`.
- `--rows A:B` is half-open and Python-like (`0:5`, `20:35`, `-5:`).
- Text and ANSI start with a header line, e.g.
  `# session=sh size=80x24 cursor=6,0 visible hash=0123456789abcdef status=running`
  (`status=exited(0)` after exit). With `--elements`, lines like
  `# @e2 button 0,8 w=8 "[Cancel]"` are appended (followed by `focused`,
  `checked` or `unchecked` when they apply).
- `--save` writes the full JSON snapshot to `PATH`, or to
  `$XDG_STATE_HOME/agent-terminal/snapshots/{session}/{timestamp}.json`
  (50 most recent kept). The path goes to stderr (`data.saved` with `--json`).

### JSON schema 1

```json
{"schema":1,"session":"sh","snapshot_id":7,"size":{"cols":80,"rows":24},
 "term":"xterm-256color","status":"running",
 "cursor":{"row":6,"col":0,"visible":true},"hash":"0123456789abcdef",
 "rows":[{"r":0,"t":"P>"},{"r":1,"t":"x","spans":[{"c":0,"l":1,"s":{"b":true}}]}],
 "elements":[{"ref":"e1","kind":"button","row":1,"col":9,"width":4,"text":"[OK]","confidence":0.8}]}
```

- Blank rows are omitted; `size.rows` is authoritative.
- `status` is `running` or `exited`; exited snapshots add `exit_code` (normal
  exit) or `signal` (e.g. `"SIGKILL"`).
- `hash`: 16 hex chars over size, cursor, and every cell's text, style and
  colours — style-only and cursor-only changes change it.
- Spans: `c` column, `l` length (display columns), `s` style: `fg`/`bg`
  (index or `"#rrggbb"`), `b` bold, `i` italic, `d` dim, `u` underline,
  `v` inverse.
- `elements` only with `--elements`. Refs (`e1`, `e2`, …) are per snapshot;
  `click @eN` uses the last `--elements` snapshot of that session.

## diff

```bash
agent-terminal diff                                  # vs the last snapshot returned
agent-terminal diff --against /tmp/before.json       # vs a saved snapshot
agent-terminal diff --before a.json --after b.json   # two files, no daemon needed
agent-terminal diff --format json
```

The daemon remembers the last snapshot it returned for each session (any
format); a plain `diff` compares against it and then makes the current screen
the new baseline. The first `diff` reports "no previous snapshot; baseline
recorded". `--against` leaves the baseline alone. Text output is a unified
diff over row text (0-based row numbers) plus `# cursor 6,0 -> 7,2` and
`# style changed rows: 3,4` lines; nothing when the screen is unchanged.

```
@@ -0,3 +0,3 @@
+$ ls
+Cargo.toml  README.md  crates
 $
-
-
# cursor 0,2 -> 2,2
```

Both screens are compared over the same number of rows (blank rows included),
so blank rows can show up as removed or added lines.

## batch

Run several steps over one daemon connection:

```bash
agent-terminal -s sh batch "send 'ls<CR>' --settle 200" "snapshot --format text"

printf '%s\n' '["send","ls<CR>","--settle","200"]' 'snapshot' | agent-terminal -s sh batch
```

Each argument (or stdin line) is a command line split with shell rules, or a
JSON array of argv strings; on stdin, blank lines and lines starting with `#`
are skipped. Global flags given to `batch` (`-s`, `--json`, `--pretty`) apply
to every step unless a step overrides them; `batch`, `completions` and `skill`
cannot be steps. It stops at the first failure (`--keep-going`
to continue); the exit code is the first failing step's code. Text mode
prints each step's output in order and failures on stderr as
`step N: error[CODE]: …`. With `--json` the output is one line:
`{"ok":…,"data":{"steps":[envelope,…]}}`.

## Output and exit codes

Text mode: input and `wait` commands print nothing on success (unless
`--snapshot`), `spawn` prints the session name, `ls` prints a table. Errors go
to stderr:

```
error[CODE]: what went wrong
hint: what to do about it        (when there is one)
```

`--json` (or `AGENT_TERMINAL_JSON=1`) prints exactly one line on stdout:
`{"ok":true,"data":{…}}` or
`{"ok":false,"error":{"code":"…","message":"…","hint":"…"}}`.
Add `--pretty` to indent it.

| Exit | Codes |
|---|---|
| 0 | success |
| 1 | `SPAWN_FAILED`, `WRITE_FAILED`, `INTERNAL` |
| 2 | `INVALID_INPUT`, `UNKNOWN_KEY`, `UNSUPPORTED_KEY`, usage errors |
| 3 | `SESSION_NOT_FOUND`, `NO_SESSION`, `AMBIGUOUS_SESSION`, `DUPLICATE_SESSION`, `STALE_REF`, `NOT_FOUND` |
| 4 | `TIMEOUT` |
| 5 | `SESSION_EXITED` |
| 6 | `DAEMON_UNAVAILABLE`, `PROTOCOL_MISMATCH` |
| 7 | `MOUSE_NOT_ENABLED`, `NOT_SUPPORTED` |

## Runtime

```
agent-terminal (CLI) ── Unix socket ──▶ daemon (auto-started)
                                          ├── session "sh"  (bash)
                                          └── session "ed"  (vim)
```

- The daemon starts on first use and exits after 5 minutes with no running
  sessions and no connections. `stop` ends it (and every session) now.
- **Instance**: each daemon is an instance (`--instance NAME`, default
  `default`). Separate instances are fully independent — useful for parallel
  test runs.
- **Runtime dir**: `$AGENT_TERMINAL_SOCKET_DIR`, else
  `$XDG_RUNTIME_DIR/agent-terminal`, else `$TMPDIR/agent-terminal-$UID`
  (`/tmp/agent-terminal-$UID`). It holds `{instance}.sock`, `.lock`, `.pid`
  and the daemon log `{instance}.log`.
- Spawned programs get your environment and current directory (minus
  `AGENT_TERMINAL_*` variables), not the daemon's.
- After an upgrade, a daemon from another version is replaced automatically
  when it has no running sessions; otherwise you get `PROTOCOL_MISMATCH` —
  run `agent-terminal stop` (this kills its sessions). A 0.2 daemon is never
  replaced automatically, even when idle: it always reports
  `PROTOCOL_MISMATCH` until you run `agent-terminal stop`.

| Variable | Meaning |
|---|---|
| `AGENT_TERMINAL_SESSION` | Default for `-s` (the PTY session) |
| `AGENT_TERMINAL_INSTANCE` | Default for `--instance` (the daemon) |
| `AGENT_TERMINAL_JSON` | `1` = same as `--json` |
| `AGENT_TERMINAL_SOCKET_DIR` | Runtime directory override |
| `AGENT_TERMINAL_LOG` | Client log filter (`EnvFilter` syntax, to stderr; default `warn`), falls back to `RUST_LOG` |

## Usage with AI agents

The agent guide is built in:

```bash
agent-terminal skill                 # the main guide (SKILL.md)
agent-terminal skill --list          # all bundled docs
agent-terminal skill agent-terminal-nvim
```

`./install.sh` also copies the skills to `~/.agents/skills/`. Or add a line to
your `AGENTS.md` / `CLAUDE.md`:

```markdown
Use `agent-terminal` to drive terminal UIs. Run `agent-terminal skill` once before the first use.
```

## Upgrading from 0.2

v0.3 is a breaking redesign of the CLI. See [CHANGELOG.md](./CHANGELOG.md)
for the old → new command table.

## Origin

agent-terminal is derived from [pilotty](https://github.com/msmps/pilotty) by
Matt Simpson; the mascot artwork comes from pilotty too. Inspired by
[agent-browser](https://github.com/vercel-labs/agent-browser). Built on
[vt100](https://crates.io/crates/vt100) and
[portable-pty](https://crates.io/crates/portable-pty).

## License

MIT — see [LICENSE](./LICENSE).
