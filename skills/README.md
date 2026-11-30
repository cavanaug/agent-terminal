# Skills index

These skills are bundled in the binary — `agent-terminal skill --list` lists
them and `agent-terminal skill NAME` prints one — and `install.sh` copies them
to `~/.agents/skills/`.

## `agent-terminal`

General terminal TUI automation. Choose it when the task is about:

- driving any interactive terminal program (shells, REPLs, editors, curses UIs)
- sending text and keys (`send` with vim notation, `type`, `press`)
- waiting for the screen (`wait`, `--until`, `--until-change`, `--settle`)
- reading the screen (`snapshot` text/JSON, `--rows`, `--elements`) and `diff`
- scripting with exit codes and `batch`

Examples: `vim`, `nano`, `htop`, `lazygit`, `dialog`, database shells,
package managers, AI TUIs.

References:

- `agent-terminal/references/key-notation` — key names, modifiers, encodings
- `agent-terminal/references/session-management` — sessions, instances, lifecycle
- `agent-terminal/references/element-detection` — element heuristics

Templates: `agent-terminal/templates/*.sh` (vim, dialog, multi-session, elements).

## `agent-terminal-nvim`

Neovim-specific verification. Choose it when the task is about:

- verifying plugin behavior in a real Neovim TUI
- comparing `--clean` behavior against the user's normal config
- proving which plugin copy Neovim actually loaded
- debugging rendering, conceal, extmarks, folds, or cursor-sensitive behavior
- checking Normal/Insert mode fallbacks on screen

## Rule of thumb

- Start with `agent-terminal` for generic terminal mechanics.
- Add `agent-terminal-nvim` when Neovim startup, runtimepath, rendering, or
  verification details matter.
