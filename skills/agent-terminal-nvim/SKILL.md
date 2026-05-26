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

When using `agent-terminal`:

- use `press` for `:`, `Escape`, `Enter`, motions, arrows, and mode changes
- use `type` for literal Ex command text

Example:

```bash
agent-terminal press -s nvim :
agent-terminal type -s nvim "checkhealth my-plugin"
agent-terminal press -s nvim Enter
```

Do not try to send `":checkhealth my-plugin Enter"` as a single `press` command.

## Prefer Row Inspection Over Statusline Reading

Themes and statusline plugins can make mode/state inference unreliable.

When verifying behavior, inspect the specific rows around the area of interest.

```bash
agent-terminal snapshot -s nvim --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
```

This is often more trustworthy than reading the bottom status line.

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
agent-terminal spawn --name nvim \
  nvim -n --clean \
  --cmd "set rtp^=/path/to/local/plugin,/path/to/dependency" \
  "+set number" \
  "+edit /path/to/file" \
  "+lua require('my-plugin').setup({ ... })"

agent-terminal resize -s nvim 180 50
agent-terminal snapshot -s nvim --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
```

## Example: Verify Cursor-Inside Fallback

```bash
agent-terminal press -s nvim "2 4 G"
agent-terminal snapshot -s nvim --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
agent-terminal press -s nvim i
agent-terminal snapshot -s nvim --format json | jq -r '.rows[20:35][] | "\(.r):\(.t)"'
```

## Use The Generic Skill Too

This skill assumes you already know the generic `agent-terminal` mechanics.
Use `agent-terminal` for:

- session management
- `type` vs `press`
- snapshot formats
- `content_hash` synchronization
- generic TUI patterns
