# Skills Index

## `agent-terminal`

Use this for general terminal TUI automation.

Choose it when the task is about:

- driving any interactive terminal app
- sending keys or typed text
- waiting for screen updates
- inspecting `rows[]`, `elements[]`, and `content_hash`
- automating forms, menus, shells, REPLs, or curses-style tools

Examples:

- `vim`, `nano`, `htop`, `lazygit`, `dialog`, database shells, package managers, REPLs

## `agent-terminal-nvim`

Use this when the terminal automation is specifically about Neovim.

Choose it when the task is about:

- verifying plugin behavior in a real Neovim TUI
- comparing `--clean` behavior against the user's normal config
- proving which plugin copy Neovim actually loaded
- debugging rendering, conceal, extmarks, folds, or cursor-sensitive behavior
- checking Normal/Insert mode fallbacks on screen

## Rule Of Thumb

- Start with `agent-terminal` for generic terminal mechanics.
- Use `agent-terminal-nvim` when Neovim-specific startup, runtimepath, rendering, or verification details matter.
