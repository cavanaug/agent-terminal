# Element Detection

agent-terminal automatically detects interactive UI elements in terminal applications. Elements provide **read-only context** to help agents understand UI structure.

Prefer `--format json` and inspect `rows[]` alongside `elements[]`. Elements are useful, but row text is often the ground truth.

## Overview

agent-terminal analyzes terminal screen content and detects:
- **Toggles**: Checkboxes like `[x]`, `[ ]`, `[*]`, `[✓]`, `☑`, `☐`
- **Buttons**: Action elements like `[OK]`, `<Cancel>`, `(Submit)`, and short
  inverse-video or background-colour highlights (selected menu items, tabs)
- **Inputs**: Text fields marked by underscores `____` or empty brackets `[      ]`

Each detected element includes:
- A per-snapshot `ref` (`e1`, `e2`, … in reading order)
- Kind, position (row, col), width, text content
- Confidence score (0.0-1.0)
- State information (`checked` for toggles, `focused` when highlighted or under the cursor)

## Detection Rules

### Segments

The screen is split into runs of identical style. Adjacent runs on a row are
merged when they are all inverse video, or all share the same non-default
background colour. Each merged run (a *segment*) is trimmed: `col`, `width`
and `text` always describe the trimmed text, never surrounding padding.

A segment is a **highlight** when:
- its trimmed text is non-empty and not made only of box-drawing/block characters,
- the whole run, including padding, is at most **40 columns** wide, and
- the run is narrower than the full screen width (full-width bars such as
  status lines are never highlights).

A background-colour segment is additionally **not** a highlight when the rows
directly above or below have the same background at both of its edges (a
panel or dialog body, not a selection).

### Priority Order (per segment, highest to lowest)

1. **Checkbox** - whole segment is a checkbox pattern → Toggle (confidence 1.0)
2. **Bracket button** - whole segment is one bracket pattern → Button (confidence 0.8)
3. **Underscore field** - whole segment is 3+ underscores → Input (confidence 0.6)
4. **Tokens** - bracketed tokens inside the segment (or, if there are none,
   underscore runs) become one element each, using rules 1–3 plus empty
   bracket fields `[      ]` → Input (confidence 0.6)
5. **Highlight** - a highlight segment with no tokens → Button, focused
   (inverse video: confidence 1.0; background colour: confidence 0.7) —
   unless its text is, or contains, a non-interactive bracket (see below),
   in which case the segment yields nothing

Focus and confidence adjustments:
- A token inside a highlight is `focused` and its confidence is raised to the
  highlight's confidence (1.0 inverse, 0.7 background) if that is higher.
- An element under the cursor is `focused` with confidence 1.0.
- The cursor alone never creates an element (plain text under the cursor,
  such as a shell prompt, is not an input).

### Toggle Detection

| Pattern | State | Notes |
|---------|-------|-------|
| `[x]`, `[X]`, `[*]`, `[✓]`, `[✔]` | checked: true | Also `(x)`, `(*)`, … |
| `[ ]`, `[.]`, `[-]` | checked: false | Also `( )`; `[-]` (indeterminate) is unchecked |
| `☑`, `☒`, `✓`, `✔` | checked: true | Only when the whole segment is the symbol |
| `☐`, `□` | checked: false | Only when the whole segment is the symbol |

Example detection:
```json
{
  "ref": "e1",
  "kind": "toggle",
  "row": 5,
  "col": 2,
  "width": 3,
  "text": "[x]",
  "confidence": 1.0,
  "checked": true
}
```

### Button Detection

1. **Bracket patterns** (confidence 0.8)
   - Exactly one bracket pair with a non-blank label and no nested brackets
   - Square `[Save]`, angle `<Yes>`, parentheses `(Submit)`, CJK `【确认】` `「OK」`
   - `(…)` and `<…>` labels may have at most two words (`<Go Back>` yes,
     `(see the docs)` no)
2. **Inverse-video highlight** (confidence 1.0, focused)
   - Short inverse runs (≤ 40 columns including padding, not full width), e.g. a selected menu item
3. **Background-colour highlight** (confidence 0.7, focused)
   - Short runs with a non-default background that does not continue on the
     rows above/below

Example detection:
```json
{
  "ref": "e2",
  "kind": "button",
  "row": 10,
  "col": 5,
  "width": 6,
  "text": "[Save]",
  "confidence": 0.8
}
```

### Input Detection

- **Underscore runs**: 3+ consecutive underscores `___`, `__________` (confidence 0.6)
- **Empty bracket fields**: `[` + 2 or more spaces + `]` (confidence 0.6)
- Focused with confidence 1.0 when the cursor is inside the field

Example detection:
```json
{
  "ref": "e3",
  "kind": "input",
  "row": 8,
  "col": 12,
  "width": 10,
  "text": "__________",
  "confidence": 0.6
}
```

## Non-Interactive Patterns (Filtered)

Bracketed text matching any of these is never returned as an element:

| Pattern | Example | Rule |
|---------|---------|------|
| Status tags | `[INFO]`, `[warn]`, `[Error]`, `[DEBUG]`, `[FAIL]` | Label (case-insensitive) is one of: INFO, WARN, WARNING, ERROR, ERR, DEBUG, TRACE, FATAL, CRIT, CRITICAL, NOTICE, NOTE, PASS, PASSED, FAIL, FAILED, SKIP, SKIPPED, DONE, TODO |
| Numeric / date tags | `[1]`, `[12]`, `[2/5]`, `[50%]`, `(3)`, `[2026-11-29]` | Label has a digit and only digits, `/ , . : % -` and spaces |
| URLs | `<https://example.com>` | Label contains `://` or `www.` |
| Progress bars | `[=====>    ]`, `[████░░░░]` | ≥ 80% of the label is `= > - # █ ░ ▓ ▒` or space |
| Box drawing | `[──────]` | Label contains a box-drawing/block character (U+2500–U+259F) |

A highlight whose text is or contains one of these is not a button either.
`(…)`/`<…>` text with more than two words (`a < b and c > d`) is not a button.
Plain text (including bare URLs, `1)`/`a)` menu prefixes and full-width status
bars) is never an element. All of it remains readable in the snapshot rows.

## Element Fields Reference

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `ref` | string | Yes | Per-snapshot reference, `e1`, `e2`, … in reading order |
| `kind` | string | Yes | `button`, `input`, or `toggle` |
| `row` | number | Yes | Row position (0-based from top) |
| `col` | number | Yes | Column of the first non-blank cell (0-based from left) |
| `width` | number | Yes | Width in terminal cells (trimmed text) |
| `text` | string | Yes | Element text content (trimmed) |
| `confidence` | number | Yes | Detection confidence (0.0-1.0) |
| `focused` | bool | No | Present and true if highlighted or under the cursor |
| `checked` | bool | No | Present for toggles only |

### Width Calculation

Element width uses Unicode display width:
- ASCII characters: width 1
- CJK characters (Chinese, Japanese, Korean): width 2
- Emoji: width 2
- Zero-width characters: width 0

This matches terminal column alignment.

## Screen Hash

Every snapshot carries a `hash`: 16 lowercase hex characters (FNV-1a 64) over
the screen size, the cursor (row, col, visible) and every cell's text, style
attributes and colours. Identical screens hash identically; any visible change
changes it — including **style-only** changes (e.g. a highlight moving to a
different item with the same text) and **cursor-only** moves.

```json
{ "hash": "0123456789abcdef", ... }
```

You rarely need to compare hashes yourself: input commands can wait for the
screen to change and settle in the same call:

```bash
agent-terminal press -s app Tab --until-change --settle 100
```

## Best Practices

### 1. Elements for Understanding, Keyboard for Interaction

Elements tell you WHAT is on screen. Use keyboard to interact:

```bash
# See what's on screen
agent-terminal snapshot --format json --elements | jq '.elements[] | {ref, kind, text, row, col, checked}'

# Navigate with keyboard
agent-terminal press Tab --until-change --settle 100    # Move between elements
agent-terminal press Space --until-change --settle 100  # Toggle checkboxes
agent-terminal press Enter                              # Activate buttons
```

### 2. Check Confidence Levels

Higher confidence means more reliable detection:

```bash
# Filter to high-confidence elements only
agent-terminal snapshot --format json --elements | jq '.elements[] | select(.confidence >= 0.8)'
```

### 3. Find Elements by Content or Position

```bash
# Find element by text content
agent-terminal snapshot --format json --elements | jq '.elements[] | select(.text | contains("Save"))'

# Find element at specific position
agent-terminal snapshot --format json --elements | jq '.elements[] | select(.row == 5 and .col == 10)'

# Get first toggle
agent-terminal snapshot --format json --elements | jq '[.elements[] | select(.kind == "toggle")][0]'
```

## Limitations

### What Detection Does NOT Find

1. **Menu items without markers** - Plain text menus need keyboard navigation
2. **Custom widgets** - Non-standard UI patterns may not be recognized
3. **Wide or full-width highlights** - Inverse/background runs wider than 40 columns (measured including their padding, not just the label) or spanning the whole row (status bars) are ignored
4. **Long `(…)` / `<…>` labels** - Parenthesized or angle-bracketed text with more than two words (`(see the docs)`, `a < b and c > d`) is not a button; square-bracket labels have no word limit
5. **Status, numeric and date tags** - `[1]`, `[INFO]`, `[warn]`, `[2026-11-29]` are never buttons, even when highlighted
6. **Disabled elements** - No distinction between enabled/disabled

### What Detection Cannot Do

1. **Keep refs across screens** - `e1`, `e2`, … are per snapshot; take a new `snapshot --elements` before `click @eN` after the screen changes
2. **Track elements across screens** - Elements may move; use text content to re-find

## Troubleshooting

### No Elements Detected

1. Check if the app uses standard patterns:
   ```bash
   agent-terminal snapshot --format text -n  # View raw screen text rows
   ```

2. Look for highlighted (focused) elements:
   ```bash
   agent-terminal snapshot --format json --elements | jq '.elements[] | select(.focused)'
   ```

### Wrong Element Kind

The classifier uses heuristics. If `[x]` is detected as a button instead of toggle:
1. Check for surrounding context
2. Use `text` field to identify element purpose

### Elements Missing After Action

Element positions may change between snapshots. Track elements by:
- Text content (most reliable)
- Element kind
- Approximate row/column position

## Example: Complete Workflow

```bash
#!/bin/bash
# 1. Spawn application
agent-terminal spawn --name app -- dialog --checklist "Options:" 15 50 4 \
    "opt1" "Feature A" on \
    "opt2" "Feature B" off \
    "opt3" "Feature C" on \
    "opt4" "Feature D" off

# 2. Analyze initial state
SNAP=$(agent-terminal snapshot -s app --format json --elements)
echo "$SNAP" | jq '.elements[] | select(.kind == "toggle") | {ref, text, checked}'

# 3. Move to opt2 and toggle it, waiting for the screen to update each time
agent-terminal press -s app Down --until-change --settle 100
agent-terminal press -s app Space --until-change --settle 100

# 4. Check the new state (refs are renumbered per snapshot)
agent-terminal snapshot -s app --format json --elements \
    | jq '.elements[] | {ref, kind, text, checked, focused}'

# 5. Activate the OK button by its ref in a fresh snapshot (here `<  OK  >`);
#    if the program has no mouse support (exit 7), use keys instead (Enter)
REF=$(agent-terminal snapshot -s app --format json --elements \
    | jq -r 'first(.elements[] | select(.kind == "button" and (.text | test("OK")))) | .ref')
agent-terminal click -s app "@$REF"

# 6. Cleanup
agent-terminal close app
```
