//! Screen state capture and change detection.
//!
//! This module provides types for capturing terminal screen state, including
//! text content, cursor position, and detected UI elements.
//!
//! # Snapshot Formats
//!
//! | `--format` | Content |
//! |------------|---------|
//! | **text** | header line + plain rows (default when piped) |
//! | **ansi** | header line + SGR-minimized rows (default on a TTY) |
//! | **json** | [`ScreenSnapshot`], schema 1 |
//!
//! The `--render` flag controls which data is included. It accepts a
//! comma-separated list of features: `text`, `style`, `color`.
//! Default is `text,style,color` (all features enabled).
//!
//! # JSON Format (`--format json`)
//!
//! Each row is a self-contained object with its text and optional style spans:
//!
//! ```json
//! {
//!   "rows": [
//!     { "r": 0, "t": "hello world", "spans": [
//!       { "c": 6, "l": 5, "s": { "fg": "#ff0000", "b": true } }
//!     ]},
//!     { "r": 1, "t": "plain text" }
//!   ]
//! }
//! ```
//!
//! JQ example — extract rows 10–20:
//! ```bash
//! agent-terminal snapshot --format json | jq '.rows[] | select(.r >= 10 and .r <= 20)'
//! ```
//!
//! # Change Detection
//!
//! [`screen_hash`] returns a canonical 16-hex-char hash over size, cursor and
//! every cell's text and style; any visible change (including style-only
//! changes and cursor moves) changes it.

use serde::{Deserialize, Serialize};

use crate::elements::grid::ScreenGrid;
use crate::elements::style::Color;
use crate::elements::Element;

/// Terminal dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

/// Largest accepted terminal dimension (columns or rows).
pub const MAX_TERM_DIM: u16 = 500;

/// Check one terminal dimension (`what` is `columns` or `rows`): 1..=500.
pub fn validate_term_dim(value: u16, what: &str) -> Result<u16, String> {
    if value == 0 || value > MAX_TERM_DIM {
        Err(format!(
            "{what} must be between 1 and {MAX_TERM_DIM}, got {value}"
        ))
    } else {
        Ok(value)
    }
}

impl TerminalSize {
    /// A size whose dimensions are both within 1..=[`MAX_TERM_DIM`].
    pub fn checked(cols: u16, rows: u16) -> Result<Self, String> {
        Ok(Self {
            cols: validate_term_dim(cols, "columns")?,
            rows: validate_term_dim(rows, "rows")?,
        })
    }
}

/// Cursor position and visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorState {
    pub row: u16,
    pub col: u16,
    pub visible: bool,
}

/// Style attributes for a span in the `json` format.
///
/// All fields are optional; only non-default attributes are serialized.
/// This struct is intentionally extensible — future terminal capabilities
/// (double underline, squiggle underline, hyperlinks, etc.) will be added
/// as new optional fields here without breaking existing consumers.
///
/// Short key names minimize token usage for LLM/agent consumers:
/// - `fg` / `bg` — foreground / background color (hex `"#rrggbb"` or indexed `N`)
/// - `b` — bold
/// - `i` — italic
/// - `d` — dim
/// - `u` — underline
/// - `v` — inverse (reverse video)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SpanStyle {
    /// Foreground color: `"#rrggbb"` (RGB) or integer index (256-color).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fg: Option<serde_json::Value>,
    /// Background color: `"#rrggbb"` (RGB) or integer index (256-color).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg: Option<serde_json::Value>,
    /// Bold text attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<bool>,
    /// Italic text attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub i: Option<bool>,
    /// Dim (faint) text attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d: Option<bool>,
    /// Underline text attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u: Option<bool>,
    /// Inverse (reverse video) text attribute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v: Option<bool>,
    // Future extensibility (add here without breaking change):
    // pub u2: Option<bool>,   // double underline
    // pub sq: Option<bool>,   // squiggle underline
    // pub href: Option<String>, // hyperlink URL
}

impl SpanStyle {
    /// Returns true if this style has no non-default attributes set.
    pub fn is_empty(&self) -> bool {
        self.fg.is_none()
            && self.bg.is_none()
            && self.b.is_none()
            && self.i.is_none()
            && self.d.is_none()
            && self.u.is_none()
            && self.v.is_none()
    }
}

/// A styled span within a row in the `json` format.
///
/// Describes a contiguous run of characters sharing the same style.
/// Column offsets are 0-based; length is in display columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanEntry {
    /// Column start (0-based).
    pub c: u16,
    /// Length in display columns.
    pub l: u16,
    /// Style attributes for this span.
    pub s: SpanStyle,
}

/// A single terminal row in the `json` format.
///
/// Contains the full plain text of the row and any styled spans.
/// An agent can extract plain text with `.t` and correlate styling
/// with `.spans` — all within a single self-contained object.
///
/// Rows with no styling omit the `spans` field entirely.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowEntry {
    /// Row index (0-based).
    pub r: u16,
    /// Right-trimmed plain text content of this row.
    pub t: String,
    /// Style spans for this row. Omitted when empty (no styling).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub spans: Vec<SpanEntry>,
}

/// Version of the JSON snapshot schema ([`ScreenSnapshot::schema`]).
pub const SNAPSHOT_SCHEMA: u32 = 1;

/// A JSON snapshot (`snapshot --format json`), schema 1.
///
/// ```json
/// {"schema":1,"session":"sh","snapshot_id":7,"size":{"cols":80,"rows":24},
///  "term":"xterm-256color","status":"running",
///  "cursor":{"row":6,"col":0,"visible":true},"hash":"0123456789abcdef",
///  "rows":[{"r":0,"t":"P>"}]}
/// ```
///
/// Blank rows (no text, no spans) are omitted; `size.rows` is authoritative.
/// `exit_code`/`signal` are present only once the process has exited, and
/// `elements` only when requested (`--elements`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenSnapshot {
    /// Schema version ([`SNAPSHOT_SCHEMA`]).
    pub schema: u32,
    /// Session name.
    pub session: String,
    /// Daemon-wide snapshot counter.
    pub snapshot_id: u64,
    pub size: TerminalSize,
    /// TERM value for this session (e.g. "xterm-256color").
    pub term: String,
    /// `running` or `exited`.
    pub status: String,
    /// Exit code once the process has exited normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Signal name once the process was killed by a signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    pub cursor: CursorState,
    /// Screen hash: 16 lowercase hex chars (see [`screen_hash`]).
    pub hash: String,
    /// Non-blank rows in order.
    pub rows: Vec<RowEntry>,
    /// Detected interactive elements (only with `--elements`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elements: Option<Vec<Element>>,
}

impl ScreenSnapshot {
    /// Text of every row `0..size.rows` (missing rows are blank).
    #[must_use]
    pub fn row_texts(&self) -> Vec<&str> {
        let mut texts = vec![""; self.size.rows as usize];
        for row in &self.rows {
            if let Some(slot) = texts.get_mut(row.r as usize) {
                *slot = row.t.as_str();
            }
        }
        texts
    }

    /// Style spans of every row `0..size.rows` (missing rows have none).
    #[must_use]
    pub fn row_spans(&self) -> Vec<&[SpanEntry]> {
        let mut spans: Vec<&[SpanEntry]> = vec![&[]; self.size.rows as usize];
        for row in &self.rows {
            if let Some(slot) = spans.get_mut(row.r as usize) {
                *slot = row.spans.as_slice();
            }
        }
        spans
    }
}

/// Incremental 64-bit FNV-1a hasher.
struct Fnv1a(u64);

impl Fnv1a {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x00000100000001B3;

    fn new() -> Self {
        Self(Self::OFFSET)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }

    fn write_u16(&mut self, v: u16) {
        self.write(&v.to_le_bytes());
    }

    fn write_color(&mut self, color: Color) {
        match color {
            Color::Default => self.write(&[0]),
            Color::Indexed { index } => self.write(&[1, index]),
            Color::Rgb { r, g, b } => self.write(&[2, r, g, b]),
        }
    }
}

/// Canonical screen hash as a `u64` (see [`screen_hash`]).
#[must_use]
pub fn screen_hash_u64<G: ScreenGrid + ?Sized>(grid: &G, cursor: CursorState) -> u64 {
    let mut h = Fnv1a::new();
    h.write(b"at-screen-v1");
    h.write_u16(grid.cols());
    h.write_u16(grid.rows());
    h.write_u16(cursor.row);
    h.write_u16(cursor.col);
    h.write(&[u8::from(cursor.visible)]);
    for row in 0..grid.rows() {
        for col in 0..grid.cols() {
            let Some(cell) = grid.cell(row, col) else {
                h.write(&[0xff]);
                continue;
            };
            let text = cell.text.as_bytes();
            h.write(&(text.len() as u32).to_le_bytes());
            h.write(text);
            let s = cell.style;
            let flags = u8::from(s.bold)
                | u8::from(s.italic) << 1
                | u8::from(s.dim) << 2
                | u8::from(s.underline) << 3
                | u8::from(s.inverse) << 4;
            h.write(&[flags]);
            h.write_color(s.fg_color);
            h.write_color(s.bg_color);
        }
    }
    h.0
}

/// Canonical screen hash: 16 lowercase hex characters.
///
/// FNV-1a 64 over a canonical serialization of the grid size, the cursor
/// (row, col, visible) and every cell's text, attributes and colours, in
/// row-major order. Any visible change — including style-only changes and
/// cursor moves — changes the hash; identical screens hash identically.
#[must_use]
pub fn screen_hash<G: ScreenGrid + ?Sized>(grid: &G, cursor: CursorState) -> String {
    format!("{:016x}", screen_hash_u64(grid, cursor))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // screen_hash tests
    // ========================================================================

    use crate::elements::grid::SimpleGrid;
    use crate::elements::style::CellStyle;

    fn cursor(row: u16, col: u16, visible: bool) -> CursorState {
        CursorState { row, col, visible }
    }

    #[test]
    fn screen_hash_is_16_lowercase_hex() {
        let grid = SimpleGrid::from_text(&["hello"], 10);
        let h = screen_hash(&grid, cursor(0, 0, true));
        assert_eq!(h.len(), 16);
        assert!(h
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn screen_hash_identical_screens_match() {
        let a = SimpleGrid::from_text(&["hello", "world"], 10);
        let b = SimpleGrid::from_text(&["hello", "world"], 10);
        assert_eq!(
            screen_hash(&a, cursor(1, 2, true)),
            screen_hash(&b, cursor(1, 2, true))
        );
    }

    #[test]
    fn screen_hash_changes_on_style_only_change() {
        let a = SimpleGrid::from_text(&["hello"], 10);
        let mut b = a.clone();
        b.style_range(0, 0, 5, CellStyle::new().with_bold(true));
        assert_ne!(
            screen_hash(&a, cursor(0, 0, true)),
            screen_hash(&b, cursor(0, 0, true))
        );
    }

    #[test]
    fn screen_hash_changes_on_cursor_only_change() {
        let grid = SimpleGrid::from_text(&["hello"], 10);
        let base = screen_hash(&grid, cursor(0, 0, true));
        assert_ne!(base, screen_hash(&grid, cursor(0, 1, true)));
        assert_ne!(base, screen_hash(&grid, cursor(0, 0, false)));
    }

    #[test]
    fn screen_hash_changes_on_size_change() {
        let a = SimpleGrid::from_text(&["hello"], 10);
        let b = SimpleGrid::from_text(&["hello"], 11);
        assert_ne!(
            screen_hash(&a, cursor(0, 0, true)),
            screen_hash(&b, cursor(0, 0, true))
        );
    }

    // ========================================================================
    // SpanStyle tests
    // ========================================================================

    #[test]
    fn span_style_default_is_empty() {
        let s = SpanStyle::default();
        assert!(s.is_empty());
    }

    #[test]
    fn span_style_with_bold_not_empty() {
        let s = SpanStyle {
            b: Some(true),
            ..Default::default()
        };
        assert!(!s.is_empty());
    }

    #[test]
    fn span_style_serialize_skips_none_fields() {
        let s = SpanStyle {
            b: Some(true),
            ..Default::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"b\":true"));
        assert!(!json.contains("\"fg\""));
        assert!(!json.contains("\"i\""));
    }

    #[test]
    fn span_style_all_fields_serialize() {
        let s = SpanStyle {
            fg: Some(serde_json::Value::String("#ff0000".into())),
            bg: Some(serde_json::Value::Number(1.into())),
            b: Some(true),
            i: Some(true),
            d: Some(true),
            u: Some(true),
            v: Some(true),
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"fg\":\"#ff0000\""));
        assert!(json.contains("\"bg\":1"));
        assert!(json.contains("\"b\":true"));
        assert!(json.contains("\"i\":true"));
        assert!(json.contains("\"d\":true"));
        assert!(json.contains("\"u\":true"));
        assert!(json.contains("\"v\":true"));
    }

    #[test]
    fn span_style_roundtrip() {
        let s = SpanStyle {
            fg: Some(serde_json::Value::String("#aabbcc".into())),
            b: Some(true),
            ..Default::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        let s2: SpanStyle = serde_json::from_str(&json).unwrap();
        assert_eq!(s, s2);
    }

    // ========================================================================
    // RowEntry tests
    // ========================================================================

    #[test]
    fn row_entry_no_spans_omits_field() {
        let row = RowEntry {
            r: 0,
            t: "hello".into(),
            spans: vec![],
        };
        let json = serde_json::to_string(&row).unwrap();
        assert!(
            !json.contains("spans"),
            "empty spans should be omitted: {json}"
        );
    }

    #[test]
    fn row_entry_with_spans_serializes() {
        let row = RowEntry {
            r: 3,
            t: "hello world".into(),
            spans: vec![SpanEntry {
                c: 6,
                l: 5,
                s: SpanStyle {
                    fg: Some(serde_json::Value::String("#ff0000".into())),
                    ..Default::default()
                },
            }],
        };
        let json = serde_json::to_string(&row).unwrap();
        assert!(json.contains("\"r\":3"));
        assert!(json.contains("\"t\":\"hello world\""));
        assert!(json.contains("\"spans\""));
        assert!(json.contains("\"c\":6"));
        assert!(json.contains("\"l\":5"));
        assert!(json.contains("#ff0000"));
    }

    #[test]
    fn row_entry_roundtrip() {
        let row = RowEntry {
            r: 1,
            t: "test line".into(),
            spans: vec![
                SpanEntry {
                    c: 0,
                    l: 4,
                    s: SpanStyle {
                        b: Some(true),
                        ..Default::default()
                    },
                },
                SpanEntry {
                    c: 5,
                    l: 4,
                    s: SpanStyle {
                        fg: Some(serde_json::Value::Number(1.into())),
                        ..Default::default()
                    },
                },
            ],
        };
        let json = serde_json::to_string(&row).unwrap();
        let row2: RowEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(row, row2);
    }

    #[test]
    fn terminal_size_bounds() {
        assert_eq!(
            TerminalSize::checked(1, 500),
            Ok(TerminalSize { cols: 1, rows: 500 })
        );
        assert!(TerminalSize::checked(0, 10)
            .unwrap_err()
            .contains("columns"));
        assert!(TerminalSize::checked(10, 501).unwrap_err().contains("rows"));
    }

    #[test]
    fn screen_snapshot_serializes_schema_1_without_optional_fields() {
        let snap = ScreenSnapshot {
            schema: SNAPSHOT_SCHEMA,
            session: "sh".into(),
            snapshot_id: 7,
            size: TerminalSize { cols: 80, rows: 24 },
            term: "xterm-256color".into(),
            status: "running".into(),
            exit_code: None,
            signal: None,
            cursor: cursor(6, 0, true),
            hash: "0123456789abcdef".into(),
            rows: vec![RowEntry {
                r: 0,
                t: "P>".into(),
                spans: vec![],
            }],
            elements: None,
        };
        let json = serde_json::to_string(&snap).unwrap();
        assert_eq!(
            json,
            r#"{"schema":1,"session":"sh","snapshot_id":7,"size":{"cols":80,"rows":24},"term":"xterm-256color","status":"running","cursor":{"row":6,"col":0,"visible":true},"hash":"0123456789abcdef","rows":[{"r":0,"t":"P>"}]}"#
        );
        let back: ScreenSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back, snap);
        assert_eq!(back.row_texts()[0], "P>");
        assert_eq!(back.row_texts()[23], "");
    }
}
