# 1. Vim key notation for input

Date: 2026-11-29
Status: accepted

## Context

Input used to be split between `type` (text, with backslash-escape
processing such as `\n`) and `press` (space-separated key names like
`Ctrl+X m`). A simple action such as "type `:wq` and press Enter" needed two
calls, `press ":wq Enter"` failed confusingly, `type 'C:\new'` silently became
`C:` + newline + `ew`, and modifier combinations the terminal couldn't express
(`Ctrl+Shift+C`) were sent as plain `Ctrl+C`. Agents already know one key
notation very well: vim's (`<CR>`, `<Esc>`, `<C-w>`).

## Decision

- New command `send` takes vim notation: text outside `<…>` is literal,
  `<…>` is a key. `<` that doesn't form a valid token is text; a well-formed
  token with an unknown name is an error with a suggestion; `<lt>` escapes.
- `type` sends text exactly as given — no notation and no escape processing —
  with bracketed paste when the program enabled it.
- `press` takes one key per argument in the same notation, with the angle
  brackets optional (`press Enter C-c S-Tab`). There is one spelling for every
  key; other tools' spellings (`Ctrl+C`, `ArrowUp`) are rejected with the
  notation form in the error, rather than accepted as aliases.
- One encoder (`agent_terminal_core::keys`) maps keys to bytes for the
  program's current keyboard mode: legacy xterm, modifyOtherKeys, or kitty
  "disambiguate". A key the mode cannot express fails with `UNSUPPORTED_KEY`;
  modifiers are never dropped.

## Consequences

- Most interactions are one call: `send ':wq<CR>'`.
- Notation must be single-quoted in shells (`<`/`>` are redirections); every
  doc and example says so.
- Scripts that relied on `type "a\nb"` must use `send 'a<CR>b'` or
  `type $'a\nb'`.
- Some combinations (`C-S-c`, `S-Enter`, `C-Tab`) are refused for programs that
  haven't enabled an extended keyboard protocol. This is visible and correct:
  a real terminal couldn't send them either.
- The daemon must track keyboard modes (kitty flag stack, modifyOtherKeys
  level, application cursor keys) from the program's output.
