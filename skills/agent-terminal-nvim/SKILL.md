---
name: agent-terminal-nvim
description: Uses agent-terminal specifically for Neovim verification, debugging, and automation. Use when the user needs to drive a real Neovim TUI, verify plugin behavior on screen, test Normal/Insert mode transitions, debug Neovim UI rendering, confirm which plugin copy is loaded, or compare clean-session behavior against the user's normal config.
allowed-tools: Bash(agent-terminal:*), Read, Glob, Grep
---

# Neovim Automation With agent-terminal

Use this skill when terminal automation is specifically about Neovim rather than generic TUI work.

## Two Harnesses

Choose the right verification harness first.

### Clean Harness

Use a clean harness when you need deterministic behavior.

```bash
nvim -n --clean \
  --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency" \
  "+edit /path/to/file"
```

Use this for:

- minimal reproductions
- runtimepath control
- plugin debugging
- rendering primitive tests

### Realistic Harness

Use normal `nvim` when you need the user's real environment.

```bash
nvim -n "+edit /path/to/file"
```

Use this for:

- confirming behavior in the user's actual setup
- plugin interactions with themes, statuslines, or other plugins
- realistic editing flows

## Verify The Loaded Plugin Copy

Do not assume Neovim is using the workspace copy of a plugin.
Plugin managers can load installed copies first.

Verify the loaded module path explicitly before trusting a session.

```bash
nvim --headless -n --clean \
  --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency" \
  +"lua local m=require('my-plugin'); print(debug.getinfo(m.setup).source)" \
  +qall!
```

For runtime file resolution order:

```bash
nvim --headless -n --clean \
  --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency" \
  +"lua for i, p in ipairs(vim.api.nvim_get_runtime_file('lua/my-plugin/init.lua', true)) do print(i, p) end" \
  +qall!
```

If the path is wrong, the TUI session is not testing what you think it is testing.

## Prefer `--cmd` For Runtimepath Setup

If you need the local plugin copy to win, modify `runtimepath` before startup finishes.

Prefer:

```bash
nvim --clean --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency"
```

Be careful with late `:set rtp^=...` commands after user config has already loaded plugins.

## Drive Neovim Commands Correctly

Use `send` with vim notation — it is the same notation Neovim mappings use.
Always single-quote it (unquoted `<` and `>` are shell redirections).

```bash
agent-terminal send -s nvim ':checkhealth my-plugin<CR>' --until-change --settle 300
agent-terminal send -s nvim '24G'                         # motions are plain text
agent-terminal send -s nvim 'ifoo<Esc>' --settle 100      # insert, then back to Normal
agent-terminal send -s nvim '<C-w>v'                      # window commands
agent-terminal press -s nvim Escape                       # a single key
```

- Use `type` only for literal text that might contain `<`: `type '<div>'` in
  insert mode. Multi-line `type` text is sent as a bracketed paste when
  Neovim enabled it, so it is inserted verbatim (no auto-indent).
- Keys such as `<C-S-x>`, `<S-CR>` or `<C-Tab>` fail with `UNSUPPORTED_KEY`
  unless Neovim enabled the kitty keyboard protocol or modifyOtherKeys; the
  error is the truth — a real terminal could not send them either.

## Prefer Row Inspection Over Statusline Reading

Themes and statusline plugins can make mode/state inference unreliable.

When verifying behavior, inspect the specific rows around the area of interest.

```bash
agent-terminal snapshot -s nvim --format text --rows 20:35 -n
```

`--rows A:B` is half-open (rows 20–34) and `-n` numbers them. This is often
more trustworthy than reading the bottom status line.

## Headless Vs Real TUI

Neovim headless checks are useful, but they are not enough for visual behavior.

Use headless mode for:

- inspecting extmarks
- checking loaded paths
- verifying parser availability
- confirming API state

Use a real TUI session for:

- visual replacement behavior
- conceal/fold/extmark rendering
- interactions with numbers, status columns, themes, or plugin UI
- insert-mode and cursor-position fallbacks

If headless and TUI disagree, trust the TUI for visual behavior.

## Test Rendering Primitives In Isolation

If a Neovim UI behavior is surprising, build the smallest possible repro in `nvim --clean` before changing plugin code.

Good primitive tests:

- extmarks
- virtual lines
- conceal and conceal_lines
- folds
- buffer-local and window-local options

This helps distinguish:

- Neovim primitive behavior
- plugin logic bugs
- automation mistakes

## Common Verification Flow

1. Prove which plugin copy is loaded.
2. Reproduce in a clean harness if possible.
3. Verify in a real TUI session.
4. Inspect exact screen rows, not just the statusline.
5. Check both outside-block and inside-block behavior when cursor-sensitive rendering is involved.
6. Check insert-mode fallback separately.

## Example: Verify A Local Plugin In A Clean TUI

```bash
agent-terminal spawn --name nvim --size 180x50 -- \
  nvim -n --clean \
  --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency" \
  "+set number" \
  "+edit /path/to/file" \
  "+lua require('my-plugin').setup({ ... })"

agent-terminal wait -s nvim --stable 300
agent-terminal snapshot -s nvim --format text --rows 20:35 -n
```

## Example: Verify Cursor-Inside Fallback

```bash
agent-terminal send -s nvim '24G' --until-change --settle 100
agent-terminal snapshot -s nvim --format text --rows 20:35 -n   # also the diff baseline
agent-terminal send -s nvim 'i' --until-change --settle 100
agent-terminal diff -s nvim            # exactly what entering Insert mode changed
agent-terminal snapshot -s nvim --format text --rows 20:35 -n
agent-terminal press -s nvim Escape
```

## Clean Up

```bash
agent-terminal send -s nvim ':qa!<CR>'
agent-terminal wait -s nvim --exit -t 5000
agent-terminal close nvim
```

## Use The Generic Skill Too

This skill assumes you already know the generic `agent-terminal` mechanics.
Use `agent-terminal` for:

- session management
- `send` vs `type` vs `press` and key notation
- observe flags (`--until`, `--until-change`, `--settle`) and `wait`
- snapshot formats and `diff`
- exit codes and troubleshooting

Run `agent-terminal skill` to print it.
