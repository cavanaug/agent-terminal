# Key Input Reference

Complete reference for key combinations supported by `agent-terminal press`.

## Basic Usage

```bash
agent-terminal press <key>                 # Send single key to default session
agent-terminal press -s myapp <key>        # Send to specific session
agent-terminal press "key1 key2 key3"      # Send key sequence (space-separated)
agent-terminal press "key1 key2" --delay 50  # Sequence with 50ms delay between keys
```

`agent-terminal key` remains supported as a compatibility alias, but prefer `press` in new instructions.

## Critical: Text Is Not A Key

Use `type` for literal text and `press` for special keys.

```bash
agent-terminal type ":wq"
agent-terminal press Enter
```

Do not try to send arbitrary strings with `press`.

## Named Keys

| Key | Aliases | Description |
|-----|---------|-------------|
| `Enter` | `Return` | Enter/Return key |
| `Tab` | | Tab key |
| `Escape` | `Esc` | Escape key |
| `Space` | | Space bar |
| `Backspace` | | Backspace key |
| `Delete` | `Del` | Delete key |
| `Insert` | `Ins` | Insert key |

## Arrow Keys

| Key | Aliases | Description |
|-----|---------|-------------|
| `Up` | `ArrowUp` | Up arrow |
| `Down` | `ArrowDown` | Down arrow |
| `Left` | `ArrowLeft` | Left arrow |
| `Right` | `ArrowRight` | Right arrow |

## Navigation Keys

| Key | Aliases | Description |
|-----|---------|-------------|
| `Home` | | Home key |
| `End` | | End key |
| `PageUp` | `PgUp` | Page up |
| `PageDown` | `PgDn` | Page down |

## Function Keys

| Key | Description |
|-----|-------------|
| `F1` | Function key 1 |
| `F2` | Function key 2 |
| `F3` | Function key 3 |
| `F4` | Function key 4 |
| `F5` | Function key 5 |
| `F6` | Function key 6 |
| `F7` | Function key 7 |
| `F8` | Function key 8 |
| `F9` | Function key 9 |
| `F10` | Function key 10 |
| `F11` | Function key 11 |
| `F12` | Function key 12 |

## Modifier Combinations

### Ctrl Combinations

| Key | Aliases | Common Use |
|-----|---------|------------|
| `Ctrl+C` | `Control+C` | Interrupt/cancel |
| `Ctrl+D` | | EOF/exit |
| `Ctrl+Z` | | Suspend process |
| `Ctrl+L` | | Clear screen |
| `Ctrl+A` | | Beginning of line (bash, emacs) |
| `Ctrl+E` | | End of line (bash, emacs) |
| `Ctrl+K` | | Kill to end of line |
| `Ctrl+U` | | Kill to beginning of line |
| `Ctrl+W` | | Kill word backward |
| `Ctrl+R` | | Reverse search (bash) |
| `Ctrl+S` | | Save (many apps) |
| `Ctrl+Q` | | Quit (some apps) |
| `Ctrl+X` | | Cut / prefix key |
| `Ctrl+V` | | Paste / literal next |
| `Ctrl+G` | | Cancel (emacs) |
| `Ctrl+O` | | Open (many apps) |
| `Ctrl+N` | | Next / new |
| `Ctrl+P` | | Previous |
| `Ctrl+F` | | Forward / find |
| `Ctrl+B` | | Backward |

### Alt Combinations

| Key | Aliases | Common Use |
|-----|---------|------------|
| `Alt+F` | `Meta+F`, `Option+F` | Forward word / File menu |
| `Alt+B` | | Backward word |
| `Alt+D` | | Delete word forward |
| `Alt+Backspace` | | Delete word backward |
| `Alt+.` | | Last argument (bash) |
| `Alt+Tab` | | (Usually handled by window manager) |

### Shift Combinations

| Key | Description |
|-----|-------------|
| `Shift+Tab` | Reverse tab (previous field) |
| `Shift+Enter` | Shift+Enter (app-specific) |
| `Shift+Up` | Select up (some apps) |
| `Shift+Down` | Select down (some apps) |

### Combined Modifiers

| Key | Description |
|-----|-------------|
| `Ctrl+Alt+C` | Ctrl+Alt+C |
| `Ctrl+Shift+C` | Copy (some terminals) |
| `Ctrl+Shift+V` | Paste (some terminals) |

## Special Characters

| Key | Description |
|-----|-------------|
| `Plus` | Literal `+` character |

## Key Sequences

Send multiple keys in order with a single command. Keys are space-separated:

```bash
# Emacs-style chords
agent-terminal press "Control+X Control+S"       # Save file
agent-terminal press "Control+X Control+C"       # Exit Emacs
agent-terminal press "Control+X m"               # Compose mail

# vim command sequences
agent-terminal press "Escape : w q Enter"  # Save and quit
agent-terminal press "Escape : q ! Enter"  # Quit without saving
agent-terminal press "g g d G"             # Delete entire file

# Navigation sequences
agent-terminal press "Tab Tab Enter"       # Tab twice then Enter
agent-terminal press "ArrowDown ArrowDown Space"     # Move down twice and select
```

### Inter-key Delay

Use `--delay` for TUIs that need time between keys:

```bash
agent-terminal press "Tab Tab Enter" --delay 100   # 100ms between each key
agent-terminal press "F9 ArrowDown Enter" --delay 50    # htop kill menu navigation
```

| Option | Description |
|--------|-------------|
| `--delay <ms>` | Milliseconds between keys (default: 0, max: 10000) |

### When to Use Sequences vs Individual Keys

**Use sequences** for:
- Emacs/vim chords that must be sent together
- Predictable navigation patterns
- Reducing command overhead

**Use individual keys** when:
- You need to check screen state between keys
- Timing is unpredictable
- Different paths based on UI state

## Common TUI Patterns

### Dialog/Whiptail

```bash
agent-terminal press Tab       # Move between buttons
agent-terminal press Enter     # Activate button
agent-terminal press Space     # Toggle checkbox
agent-terminal press Escape    # Cancel dialog
```

### Vim

```bash
agent-terminal press i         # Insert mode (use agent-terminal type for text)
agent-terminal press Escape    # Normal mode
agent-terminal press Control+C    # Also exits insert mode
agent-terminal type ":wq"    # Command (then Enter)
agent-terminal press Enter

# Using sequences for common operations
agent-terminal press "Escape : w q Enter"     # Save and quit
agent-terminal press "Escape : q ! Enter"     # Force quit
agent-terminal press "Escape d d"             # Delete line
agent-terminal press "Escape g g"             # Go to top
```

### Htop

```bash
agent-terminal press F1        # Help
agent-terminal press F2        # Setup
agent-terminal press F5        # Tree view
agent-terminal press F9        # Kill process
agent-terminal press F10       # Quit
agent-terminal press q         # Also quit
```

### Less/More

```bash
agent-terminal press Space     # Page down
agent-terminal press b         # Page up
agent-terminal press q         # Quit
agent-terminal press /         # Search (then type pattern)
agent-terminal press n         # Next match
agent-terminal press N         # Previous match
```

### Nano

```bash
agent-terminal press Control+O    # Save
agent-terminal press Control+X    # Exit
agent-terminal press Control+K    # Cut line
agent-terminal press Control+U    # Paste
agent-terminal press Control+W    # Search

# Using sequences
agent-terminal press "Control+O Enter"    # Save with default filename
agent-terminal press "Control+X n"        # Exit without saving (answer 'n' to save prompt)
```

### Tmux (default prefix)

```bash
agent-terminal press Control+B    # Prefix key
# Then send the command key:
agent-terminal press c         # New window
agent-terminal press n         # Next window
agent-terminal press p         # Previous window
agent-terminal press d         # Detach

# Using sequences for tmux commands
agent-terminal press "Control+B c"    # Prefix + new window
agent-terminal press "Control+B n"    # Prefix + next window
agent-terminal press "Control+B d"    # Prefix + detach
```

### Readline/Bash

```bash
agent-terminal press Control+A    # Beginning of line
agent-terminal press Control+E    # End of line
agent-terminal press Control+U    # Clear line
agent-terminal press Control+R    # Reverse search
agent-terminal press Control+L    # Clear screen
agent-terminal press ArrowUp      # Previous history
agent-terminal press ArrowDown    # Next history
```

## Case Sensitivity

- Named keys are case-insensitive: `Enter`, `ENTER`, `enter` all work
- Letter keys with Ctrl/Alt are case-insensitive: `Ctrl+c` = `Ctrl+C`
- Plain letters: Use `agent-terminal type` for text when you mean literal input, not `agent-terminal press`

## Escaping

The `+` character is the modifier separator. To type a literal `+`:

```bash
agent-terminal press Plus      # Sends the + character
# Or use type for text:
agent-terminal type "2+2"    # Types "2+2"
```

## Troubleshooting

### Key Not Recognized

```bash
# Check if it's a named key or text
agent-terminal press Enter     # Named key
agent-terminal type "hello"  # Text input
```

### Modifier Not Working

Some apps intercept modifiers before the terminal sees them. Try:

```bash
# Check raw terminal behavior
agent-terminal spawn cat
agent-terminal press Control+C    # Should show ^C or exit
```

### Timing Issues

Some TUIs need time to process input:

```bash
agent-terminal press F9        # Opens menu
agent-terminal wait "SIGTERM"  # Wait for menu
agent-terminal press Enter     # Then select
```
