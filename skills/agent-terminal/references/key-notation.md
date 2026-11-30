# Key notation reference

Two commands take keys:

- `send STR...` — **vim notation**: literal text mixed with `<…>` key tokens.
- `press KEY...` — one **key token** per word, in several spellings.

`type TEXT` takes no notation at all: every character is sent literally.

Always single-quote notation in the shell: `send ':wq<CR>'`. Unquoted `<` and
`>` are redirections.

## Vim notation (`send`)

```bash
agent-terminal send 'ihello<Esc>'          # i, h, e, l, l, o, then Escape
agent-terminal send ':%s/foo/bar/g<CR>'
agent-terminal send '<C-w>v'               # Ctrl+W, then v
agent-terminal send 'ls<CR>'
agent-terminal send $'line one\nline two'  # a newline in the text is sent as Enter
```

- Several arguments are concatenated with no separator:
  `send 'ls -la' '<CR>'` is `send 'ls -la<CR>'`.
- Characters outside `<…>` are typed as text. A newline in the text (`\n` or
  `\r\n`) is sent as Enter (`\r`).
- `<` starts a key token only if the text up to the next `>` has the form
  `<(MOD-)*NAME>`, contains no whitespace and is at most 32 characters long.
  Otherwise the `<` is plain text: `a < b`, `<`, `<<`, `<foo bar>`, `<br/>`.
- A well-formed token with an unknown name is an **error**, never typed:
  `<Foo>`, `<C-Foo>`, `<Esx>` → `UNKNOWN_KEY`. The hint names the closest
  known key (``Did you mean `Esc`?``) and reminds you that `<lt>` writes a
  literal `<`.
- Modifiers followed by something that isn't a key name are an error too:
  `<C-12>`, `<C->`, `<C-S->`. `<C->>` is Ctrl + `>`.

### Modifiers

| Prefix | Modifier |
|---|---|
| `C-` | Ctrl |
| `S-` | Shift |
| `M-` or `A-` | Alt / Meta |
| `D-` | Super (Cmd, Win) |

Case-insensitive, any order, combinable: `<C-S-Up>`, `<s-c-up>`, `<M-C-x>`.

### Names

All names are case-insensitive.

| Names | Key |
|---|---|
| `CR`, `Enter`, `Return`, `NL` | Enter |
| `Esc`, `Escape` | Escape |
| `Tab` | Tab (`<S-Tab>` = back-tab) |
| `BS`, `Backspace` | Backspace |
| `Del`, `Delete` | Delete |
| `Ins`, `Insert` | Insert |
| `Home`, `End` | Home, End |
| `PageUp`, `PgUp`, `PageDown`, `PgDn` | Page Up / Down |
| `Up`, `Down`, `Left`, `Right` | Arrows |
| `F1` … `F12` | Function keys |
| `Space` | Space |
| `lt`, `gt`, `Bslash`, `Bar` | `<`, `>`, `\`, `\|` |
| `Nul` | Ctrl+@ (NUL byte) |
| any single character | that character: `<C-a>`, `<M-.>`, `<C-]>` |

### Case rules

These match vim and the bytes real terminals send:

- `<C-a>` and `<C-A>` are the same key (Ctrl+letter ignores case). Use
  `<C-S-a>` for Ctrl+Shift+A.
- `<M-a>` and `<M-A>` differ: `<M-A>` is Alt+Shift+A (sends `ESC A`).
- `<S-a>` is `A`. A single-character name otherwise keeps its case.

### Escaping

| To send | Write |
|---|---|
| a literal `<` before something that looks like a token | `<lt>` — e.g. `'<lt>Esc>'` types `<Esc>` |
| a literal `<` elsewhere | just `<` (`'if a < b'`) |
| text with many `<`, `>` or `\` | use `type` instead |

## Key tokens (`press`)

```bash
agent-terminal press Enter
agent-terminal press Tab Tab Enter          # several keys
agent-terminal press 'Tab Tab Enter'        # same: each argument is split on spaces
agent-terminal press C-c                    # tmux style
agent-terminal press '<C-c>'                # vim style
agent-terminal press Ctrl+c                 # Playwright style
agent-terminal press Control+Shift+ArrowUp
agent-terminal press Shift-Tab              # dash-word style
agent-terminal press Down --repeat 10 --delay 30
```

Every token is one key. Accepted forms:

| Form | Examples |
|---|---|
| vim token | `<C-x>`, `<S-Tab>`, `<lt>`, `<ArrowUp>` |
| tmux (single-letter modifiers `C M A S D` + `-`) | `C-x`, `M-x`, `S-Tab`, `C-M-x`, `C--` (Ctrl + `-`) |
| Playwright (`+`-joined words) | `Control+X`, `Ctrl+c`, `Alt+f`, `Option+f`, `Meta+f`, `Shift+Tab`, `Super+k`, `Cmd+k`, `Command+k`, `Win+k` |
| dash-word | `Ctrl-c`, `Shift-Tab`, `Control-Alt-Delete` |
| bare name | every name in the table above, plus `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Plus` |
| single character | `q`, `:`, `/`, `+`, `?` |

- The `+` key: `Plus`, `+`, or a trailing `++` (`Control++` = Ctrl and `+`).
- Errors, never guesses: unknown modifier (`Hyper+x`), two keys in one token
  (`a+b`) and missing key (`Control+`, `C-`) are `INVALID_INPUT`; unknown
  names and multi-character text (`:wq`) are `UNKNOWN_KEY` — the hint
  suggests `send ':wq'` or `type ':wq'`.
- `--repeat N` repeats the whole list; at most 256 keys after expansion.
- `ArrowUp`…`ArrowRight` and `Plus` are `press`-only names; in `send` use
  `<Up>`…`<Right>` and `+`.

## How keys are encoded

agent-terminal tracks the keyboard mode the program asked for and encodes each
key accordingly. `m` below is the xterm modifier parameter
`1 + Shift + 2·Alt + 4·Ctrl + 8·Super`.

### Legacy encoding (the default)

| Key | Bytes |
|---|---|
| character | its UTF-8 |
| Shift+letter | the uppercase letter |
| Ctrl+letter | 0x01–0x1A |
| Ctrl+`@` / `2` / Space | 0x00 |
| Ctrl+`[` / `3` | 0x1B; Ctrl+`\` / `4` → 0x1C; Ctrl+`]` / `5` → 0x1D |
| Ctrl+`^` / `6` / `~` | 0x1E; Ctrl+`_` / `7` / `/` / `-` → 0x1F; Ctrl+`?` / `8` → 0x7F |
| Alt+X | ESC followed by the encoding of X |
| Enter / Tab / Escape / Backspace | `\r` / `\t` / `\e` / 0x7F; Ctrl+Backspace → 0x08 |
| Shift+Tab | `\e[Z` |
| Up/Down/Right/Left, Home, End | `\e[A`…`\e[D`, `\e[H`, `\e[F`; `\eOA`… when the program enabled application cursor keys |
| … with modifiers | `\e[1;{m}A`, `\e[1;{m}H`, … (Alt is part of `m` here, not an ESC prefix) |
| Insert, Delete, PageUp, PageDown | `\e[2~`, `\e[3~`, `\e[5~`, `\e[6~`; with modifiers `\e[{n};{m}~` |
| F1–F4 | `\eOP`…`\eOS`; with modifiers `\e[1;{m}P`…`S` |
| F5–F12 | `\e[15~ 17~ 18~ 19~ 20~ 21~ 23~ 24~`; with modifiers `\e[{n};{m}~` |

### What legacy cannot express

Legacy terminals send the same bytes for some different keys. agent-terminal
refuses those combinations with `UNSUPPORTED_KEY` (exit 2) instead of silently
sending the wrong key:

| Key | Why |
|---|---|
| `C-S-c` (Ctrl+Shift+letter) | same byte as `C-c` |
| `S-Enter`, `C-Enter` | same as Enter |
| `C-Tab`, `C-S-Tab` | same as Tab / back-tab |
| `S-BS`, `S-Esc`, `C-Esc` | same as the unmodified key |
| `C-1`, `C-9`, `C-é`, … | no control code for that character |
| `S-1`, `S-Space`, `S-;` | shift on a character with no uppercase form |
| anything with Super (`D-x`) | no legacy encoding for Super on text keys |

Arrows, Home/End, PageUp/Down, Insert/Delete and F-keys accept any
modifiers (they use the `m` parameter).

If you hit `UNSUPPORTED_KEY`: the program can't receive that key in its current
mode, in a real terminal either. Use a different binding, or a program/config
that enables one of the protocols below.

### xterm modifyOtherKeys

When the program enables modifyOtherKeys (`CSI > 4 ; 1 m` or `; 2 m`), keys
legacy rejects that involve a character, Enter, Tab, Backspace or Escape are
sent as `\e[27;{m};{codepoint}~` (Enter 13, Tab 9, Backspace 127, Escape 27;
characters as typed, so `C-S-c` → `\e[27;6;67~`). Level 1 does not report
Ctrl+Shift+letter (as in xterm); level 2 does. Plain Ctrl+letter stays legacy.

### kitty keyboard protocol

When the program enables the kitty protocol's "disambiguate" flag
(`CSI > 1 u`):

- Escape → `\e[27u`.
- A character with Ctrl, Alt or Super (with or without Shift) →
  `\e[{lowercase codepoint};{m}u`, e.g. `C-S-c` → `\e[99;6u`.
- Enter, Tab, Backspace with any modifier → `\e[13;{m}u`, `\e[9;{m}u`,
  `\e[127;{m}u`; unmodified they stay `\r`, `\t`, 0x7F.
- Plain and shifted characters stay text; arrows, navigation and function keys
  use the legacy forms above.

Only the "disambiguate" flag is implemented; the other kitty enhancement flags
are ignored. The program's push/pop/set of kitty flags and its kitty flags
query are tracked and answered.

## Text (`type`)

- Sent exactly as given: no `<…>` notation, no backslash escapes
  (`type 'C:\new'` sends a backslash and an `n`). Several arguments are joined
  with one space.
- `\n` and `\r\n` become `\r`, like pressing Enter.
- Bracketed paste (`\e[200~ … \e[201~`) when the program enabled it:
  `--paste auto` (default) wraps only text containing a newline or control
  character, `--paste always` wraps everything, `--paste never` never wraps.
  An embedded `\e[201~` is removed so the text can't end the paste early.
- Use your shell for escapes: `type $'a\tb'`.
