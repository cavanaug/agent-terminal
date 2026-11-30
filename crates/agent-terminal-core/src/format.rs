//! Snapshot renderers.
//!
//! - [`build_rows`]: structured rows for the `json` format (and the input to
//!   [`render_text`]).
//! - [`render_text`]: the `text` format (header line, trimmed rows, optional
//!   line numbers, `--rows` filtering).
//! - [`render_ansi`]: the `ansi` format (same header, SGR-minimized rows).
//!
//! No renderer inserts an in-band cursor marker; the cursor is reported in
//! the header ([`SnapshotHeader`]) and JSON.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::elements::grid::ScreenGrid;
use crate::elements::segment::Cluster;
use crate::elements::style::{CellStyle, Color};
use crate::snapshot::{CursorState, RowEntry, SpanEntry, SpanStyle, TerminalSize};

/// Feature flags controlling which style data is included in snapshots.
///
/// Accepted by `--render` as a comma-separated list: `text`, `style`, `color`.
/// Default is all three enabled.
///
/// | Flags | JSON `rows` output | ANSI output |
/// |---|---|---|
/// | `text` only | `rows[].t`, no spans | plain text, no escape codes |
/// | `text,style` | `rows[].t` + spans with bold/italic/etc | text + text-attr SGR |
/// | `text,color` | `rows[].t` + spans with fg/bg | text + color SGR |
/// | `text,style,color` | `rows[].t` + spans with all attrs | full ANSI output |
///
/// Token budget: use `--render text` for pure text extraction, omitting all
/// style/color data to minimize tokens for LLM agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderFeatures {
    /// Include plain text content. Always true in practice; present for completeness.
    pub text: bool,
    /// Include text attributes (bold, italic, dim, underline, inverse).
    pub style: bool,
    /// Include color data (foreground and background colors).
    pub color: bool,
}

impl Default for RenderFeatures {
    /// Default: all features enabled (text + style + color).
    fn default() -> Self {
        Self {
            text: true,
            style: true,
            color: true,
        }
    }
}

impl RenderFeatures {
    /// All features enabled (text + style + color).
    pub fn full() -> Self {
        Self {
            text: true,
            style: true,
            color: true,
        }
    }

    /// Text only — no style or color data.
    pub fn text_only() -> Self {
        Self {
            text: true,
            style: false,
            color: false,
        }
    }

    /// Text + style attributes, no color.
    pub fn text_and_style() -> Self {
        Self {
            text: true,
            style: true,
            color: false,
        }
    }

    /// Text + color, no style attributes.
    pub fn text_and_color() -> Self {
        Self {
            text: true,
            style: false,
            color: true,
        }
    }

    /// Parse from a comma-separated feature string (e.g. "text,style,color").
    ///
    /// Valid tokens: `text`, `style`, `color`.
    /// Returns an error string for unknown tokens or if no valid tokens were found.
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut features = Self {
            text: false,
            style: false,
            color: false,
        };
        let mut any = false;
        for token in s.split(',').map(str::trim) {
            match token {
                "text" => {
                    features.text = true;
                    any = true;
                }
                "style" => {
                    features.style = true;
                    any = true;
                }
                "color" => {
                    features.color = true;
                    any = true;
                }
                other => {
                    return Err(format!(
                        "unknown render feature: '{other}' (valid: text, style, color)"
                    ))
                }
            }
        }
        if !any {
            return Err("--render requires at least one feature: text, style, color".into());
        }
        // text is always implicitly enabled
        features.text = true;
        Ok(features)
    }

    /// Serialize as a comma-separated feature string for display/protocol use.
    pub fn to_feature_string(self) -> String {
        let mut parts = vec!["text"]; // text is always present
        if self.style {
            parts.push("style");
        }
        if self.color {
            parts.push("color");
        }
        parts.join(",")
    }
}

/// One `--render` feature (`--render text,style,color`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum RenderFeature {
    /// Plain text (always included)
    Text,
    /// Text attributes: bold, italic, dim, underline, inverse
    Style,
    /// Foreground and background colours
    Color,
}

impl FromIterator<RenderFeature> for RenderFeatures {
    /// Collect features; `text` is always enabled.
    fn from_iter<I: IntoIterator<Item = RenderFeature>>(iter: I) -> Self {
        let mut features = Self::text_only();
        for feature in iter {
            match feature {
                RenderFeature::Text => {}
                RenderFeature::Style => features.style = true,
                RenderFeature::Color => features.color = true,
            }
        }
        features
    }
}

// ── Colours ───────────────────────────────────────────────────────────────────

/// JSON form of a colour for `rows[].spans[].s.fg/bg`: index or `"#rrggbb"`.
fn color_to_json(color: &Color) -> Option<Value> {
    match color {
        Color::Default => None,
        Color::Indexed { index } => Some(Value::Number((*index).into())),
        Color::Rgb { r, g, b } => Some(Value::String(format!("#{r:02x}{g:02x}{b:02x}"))),
    }
}

/// Check if a CellStyle has any non-default text attributes.
fn has_style_attrs(style: &CellStyle) -> bool {
    style.bold || style.italic || style.dim || style.underline || style.inverse
}

/// Check if a CellStyle has any non-default color attributes.
fn has_color_attrs(style: &CellStyle) -> bool {
    style.fg_color != Color::Default || style.bg_color != Color::Default
}

/// Drop the parts of `style` that `features` excludes.
fn mask_style(style: &CellStyle, features: RenderFeatures) -> CellStyle {
    let mut masked = *style;
    if !features.style {
        masked.bold = false;
        masked.italic = false;
        masked.dim = false;
        masked.underline = false;
        masked.inverse = false;
    }
    if !features.color {
        masked.fg_color = Color::Default;
        masked.bg_color = Color::Default;
    }
    masked
}

// ── Grid segmentation ─────────────────────────────────────────────────────────

/// Re-export of the single segmenter (all clusters, including whitespace).
pub use crate::elements::segment::segment_grid;

// ── json-format rows ──────────────────────────────────────────────────────────

/// Build a `rows` array for the `json` output format.
///
/// Each `RowEntry` contains the row index, right-trimmed plain text, and any
/// style spans (governed by `features`). Span `c`/`l` are display columns.
/// Every grid row is included (blank rows with empty `t`); use
/// [`filter_rows`] to drop blank rows or apply a `--rows` range.
#[must_use]
pub fn build_rows<G: ScreenGrid + ?Sized>(grid: &G, features: RenderFeatures) -> Vec<RowEntry> {
    let mut rows: Vec<RowEntry> = (0..grid.rows())
        .map(|r| RowEntry {
            r,
            t: String::new(),
            spans: Vec::new(),
        })
        .collect();

    for cluster in segment_grid(grid) {
        let row = &mut rows[cluster.row as usize];
        row.t.push_str(&cluster.text);

        let needs_span = (features.style && has_style_attrs(&cluster.style))
            || (features.color && has_color_attrs(&cluster.style));
        if !needs_span {
            continue;
        }
        let style = mask_style(&cluster.style, features);
        let flag = |on: bool| on.then_some(true);
        let span_style = SpanStyle {
            fg: color_to_json(&style.fg_color),
            bg: color_to_json(&style.bg_color),
            b: flag(style.bold),
            i: flag(style.italic),
            d: flag(style.dim),
            u: flag(style.underline),
            v: flag(style.inverse),
        };
        if !span_style.is_empty() {
            row.spans.push(SpanEntry {
                c: cluster.col,
                l: cluster.width,
                s: span_style,
            });
        }
    }

    for row in &mut rows {
        let trimmed_len = row.t.trim_end().len();
        row.t.truncate(trimmed_len);
    }

    rows
}

/// Select rows for output: apply an optional `--rows` range and optionally
/// drop blank rows (empty text and no spans).
#[must_use]
pub fn filter_rows(
    rows: Vec<RowEntry>,
    range: Option<RowRange>,
    total_rows: u16,
    omit_blank: bool,
) -> Vec<RowEntry> {
    let range = range.map_or(0..total_rows, |r| r.resolve(total_rows));
    rows.into_iter()
        .filter(|row| range.contains(&row.r))
        .filter(|row| !omit_blank || !row.t.is_empty() || !row.spans.is_empty())
        .collect()
}

// ── Row ranges (`--rows A:B`) ─────────────────────────────────────────────────

/// A Python-style half-open row slice `A:B` (negatives count from the end).
///
/// Accepted forms: `A:B`, `A:`, `:B`, `:`, and a single index `N` (meaning
/// `N:N+1`; `-1` is the last row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RowRange {
    /// Inclusive start (None = 0).
    pub start: Option<i32>,
    /// Exclusive end (None = number of rows).
    pub end: Option<i32>,
}

impl RowRange {
    /// Parse `A:B`, `A:`, `:B`, `:` or `N`.
    pub fn parse(s: &str) -> Result<Self, String> {
        let parse_bound = |part: &str| -> Result<Option<i32>, String> {
            let part = part.trim();
            if part.is_empty() {
                Ok(None)
            } else {
                part.parse::<i32>().map(Some).map_err(|_| {
                    format!("invalid row range '{s}' (expected A:B, e.g. 0:10 or -5:)")
                })
            }
        };
        match s.split_once(':') {
            Some((a, b)) => Ok(Self {
                start: parse_bound(a)?,
                end: parse_bound(b)?,
            }),
            None => {
                let n = parse_bound(s)?.ok_or_else(|| {
                    format!("invalid row range '{s}' (expected A:B, e.g. 0:10 or -5:)")
                })?;
                Ok(Self {
                    start: Some(n),
                    end: if n == -1 { None } else { Some(n + 1) },
                })
            }
        }
    }

    /// Resolve against `total` rows to a clamped half-open range.
    #[must_use]
    pub fn resolve(&self, total: u16) -> Range<u16> {
        let total_i = i64::from(total);
        let clamp = |v: i32| -> u16 {
            let v = i64::from(v);
            let v = if v < 0 { total_i + v } else { v };
            v.clamp(0, total_i) as u16
        };
        let start = self.start.map_or(0, clamp);
        let end = self.end.map_or(total, clamp);
        start..end.max(start)
    }
}

// ── Header ────────────────────────────────────────────────────────────────────

/// Data for the snapshot header line shared by the `text` and `ansi` formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotHeader {
    /// Session name.
    pub session: String,
    /// Terminal size.
    pub size: TerminalSize,
    /// Cursor position and visibility.
    pub cursor: CursorState,
    /// Screen hash (16 lowercase hex chars, see `snapshot::screen_hash`).
    pub hash: String,
    /// Session status: `running` or `exited(CODE)`.
    pub status: String,
}

impl SnapshotHeader {
    /// Render the header line (no trailing newline):
    /// `# session=NAME size=80x24 cursor=6,0 visible hash=… status=running`.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "# session={} size={}x{} cursor={},{} {} hash={} status={}",
            self.session,
            self.size.cols,
            self.size.rows,
            self.cursor.row,
            self.cursor.col,
            if self.cursor.visible {
                "visible"
            } else {
                "hidden"
            },
            self.hash,
            self.status
        )
    }
}

/// Options shared by the `text` and `ansi` renderers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderOptions {
    /// Prefix each row with its index: `{r:>2}│` (`-n`).
    pub line_numbers: bool,
    /// Only render rows in this range (`--rows A:B`).
    pub rows: Option<RowRange>,
}

/// Assemble header + rows: trailing blank rows are dropped, optional line numbers.
fn assemble(
    lines: Vec<(u16, String)>,
    header: Option<&SnapshotHeader>,
    opts: RenderOptions,
) -> String {
    let mut lines = lines;
    while lines.last().is_some_and(|(_, line)| line.is_empty()) {
        lines.pop();
    }

    let mut out = String::new();
    if let Some(header) = header {
        out.push_str(&header.line());
        out.push('\n');
    }
    for (r, line) in lines {
        if opts.line_numbers {
            out.push_str(&format!("{r:>2}│"));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

// ── Text rendering ────────────────────────────────────────────────────────────

/// Render the `text` format from structured rows.
///
/// Rows missing from `rows` are blank. Each line is right-trimmed, trailing
/// blank rows are dropped, and there is no in-band cursor marker (the cursor
/// is reported in the header).
#[must_use]
pub fn render_text(
    rows: &[RowEntry],
    total_rows: u16,
    header: Option<&SnapshotHeader>,
    opts: RenderOptions,
) -> String {
    let mut texts: Vec<&str> = vec![""; total_rows as usize];
    for row in rows {
        if let Some(slot) = texts.get_mut(row.r as usize) {
            *slot = row.t.trim_end();
        }
    }
    let range = opts.rows.map_or(0..total_rows, |r| r.resolve(total_rows));
    let lines = range.map(|r| (r, texts[r as usize].to_string())).collect();
    assemble(lines, header, opts)
}

// ── ANSI rendering ────────────────────────────────────────────────────────────

fn fg_code(color: Color) -> String {
    match color {
        Color::Default => "39".into(),
        Color::Indexed { index } if index < 8 => format!("{}", 30 + index),
        Color::Indexed { index } if index < 16 => format!("{}", 90 + index - 8),
        Color::Indexed { index } => format!("38;5;{index}"),
        Color::Rgb { r, g, b } => format!("38;2;{r};{g};{b}"),
    }
}

fn bg_code(color: Color) -> String {
    match color {
        Color::Default => "49".into(),
        Color::Indexed { index } if index < 8 => format!("{}", 40 + index),
        Color::Indexed { index } if index < 16 => format!("{}", 100 + index - 8),
        Color::Indexed { index } => format!("48;5;{index}"),
        Color::Rgb { r, g, b } => format!("48;2;{r};{g};{b}"),
    }
}

/// SGR parameters that set `style` starting from the default pen.
fn style_codes(style: &CellStyle) -> Vec<String> {
    let mut codes: Vec<String> = Vec::new();
    for (on, code) in [
        (style.bold, "1"),
        (style.dim, "2"),
        (style.italic, "3"),
        (style.underline, "4"),
        (style.inverse, "7"),
    ] {
        if on {
            codes.push(code.into());
        }
    }
    if style.fg_color != Color::Default {
        codes.push(fg_code(style.fg_color));
    }
    if style.bg_color != Color::Default {
        codes.push(bg_code(style.bg_color));
    }
    codes
}

fn sgr(codes: &[String]) -> String {
    format!("\x1b[{}m", codes.join(";"))
}

/// Convert a `CellStyle` to an ANSI SGR escape sequence, respecting `RenderFeatures`.
///
/// Returns an empty string for the default style.
#[must_use]
pub fn style_to_sgr(style: &CellStyle, features: RenderFeatures) -> String {
    let codes = style_codes(&mask_style(style, features));
    if codes.is_empty() {
        String::new()
    } else {
        sgr(&codes)
    }
}

/// Shortest SGR sequence that changes the pen from `from` to `to`.
///
/// Emits only changed attributes (`22`/`23`/`24`/`27`/`39`/`49` to turn
/// things off), falling back to a reset (`0`) plus the full style when that
/// is shorter. Returns an empty string when nothing changes.
#[must_use]
pub fn sgr_transition(from: &CellStyle, to: &CellStyle) -> String {
    if from == to {
        return String::new();
    }

    let mut delta: Vec<String> = Vec::new();
    let intensity_off = (from.bold && !to.bold) || (from.dim && !to.dim);
    if intensity_off {
        delta.push("22".into());
    }
    if to.bold && (intensity_off || !from.bold) {
        delta.push("1".into());
    }
    if to.dim && (intensity_off || !from.dim) {
        delta.push("2".into());
    }
    for (was, now, on, off) in [
        (from.italic, to.italic, "3", "23"),
        (from.underline, to.underline, "4", "24"),
        (from.inverse, to.inverse, "7", "27"),
    ] {
        if was != now {
            delta.push(if now { on } else { off }.into());
        }
    }
    if from.fg_color != to.fg_color {
        delta.push(fg_code(to.fg_color));
    }
    if from.bg_color != to.bg_color {
        delta.push(bg_code(to.bg_color));
    }

    let mut reset = vec!["0".to_string()];
    reset.extend(style_codes(to));
    if delta.join(";").len() < reset.join(";").len() {
        sgr(&delta)
    } else {
        sgr(&reset)
    }
}

/// Render one row's clusters (sorted by column) as SGR-minimized text.
///
/// The pen starts at the default style; trailing default-style whitespace is
/// trimmed; a reset is appended only if the pen is not default at the end.
fn render_ansi_row(clusters: &[&Cluster], features: RenderFeatures) -> String {
    let default = CellStyle::default();
    let Some(last) = clusters
        .iter()
        .rposition(|c| !(c.is_whitespace_only() && mask_style(&c.style, features) == default))
    else {
        return String::new();
    };

    let mut out = String::new();
    let mut pen = default;
    for (i, cluster) in clusters[..=last].iter().enumerate() {
        let want = mask_style(&cluster.style, features);
        let text = if i == last && want == default {
            cluster.text.trim_end()
        } else {
            cluster.text.as_str()
        };
        out.push_str(&sgr_transition(&pen, &want));
        pen = want;
        out.push_str(text);
    }
    if pen != default {
        out.push_str("\x1b[0m");
    }
    out
}

/// Render the `ansi` format from clusters (as produced by [`segment_grid`]).
///
/// Clusters are grouped by row in a single pass. Each row starts from the
/// default pen and only changed attributes are emitted (16 colours use
/// 30–37/90–97 and 40–47/100–107, 256 colours `38;5;N`, RGB `38;2;r;g;b`).
/// Trailing default-style spaces and trailing blank rows are dropped. There is
/// no in-band cursor marker.
#[must_use]
pub fn render_ansi(
    clusters: &[Cluster],
    total_rows: u16,
    header: Option<&SnapshotHeader>,
    opts: RenderOptions,
    features: RenderFeatures,
) -> String {
    let mut by_row: Vec<Vec<&Cluster>> = vec![Vec::new(); total_rows as usize];
    for cluster in clusters {
        if let Some(row) = by_row.get_mut(cluster.row as usize) {
            row.push(cluster);
        }
    }
    let range = opts.rows.map_or(0..total_rows, |r| r.resolve(total_rows));
    let lines = range
        .map(|r| {
            let row = &mut by_row[r as usize];
            row.sort_by_key(|c| c.col);
            (r, render_ansi_row(row, features))
        })
        .collect();
    assemble(lines, header, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::grid::test_support::SimpleGrid;

    // ========================================================================
    // RenderFeatures tests
    // ========================================================================

    #[test]
    fn render_features_default_is_full() {
        let f = RenderFeatures::default();
        assert!(f.text);
        assert!(f.style);
        assert!(f.color);
    }

    #[test]
    fn render_features_text_only() {
        let f = RenderFeatures::text_only();
        assert!(f.text);
        assert!(!f.style);
        assert!(!f.color);
    }

    #[test]
    fn render_features_parse_single() {
        let f = RenderFeatures::parse("text").unwrap();
        assert!(f.text);
        assert!(!f.style);
        assert!(!f.color);
    }

    #[test]
    fn render_features_parse_two() {
        let f = RenderFeatures::parse("text,color").unwrap();
        assert!(f.text);
        assert!(!f.style);
        assert!(f.color);
    }

    #[test]
    fn render_features_parse_all() {
        let f = RenderFeatures::parse("text,style,color").unwrap();
        assert!(f.text && f.style && f.color);
    }

    #[test]
    fn render_features_parse_style_implies_text() {
        // style alone should enable text implicitly
        let f = RenderFeatures::parse("style").unwrap();
        assert!(f.text);
        assert!(f.style);
        assert!(!f.color);
    }

    #[test]
    fn render_features_parse_unknown_token_errors() {
        assert!(RenderFeatures::parse("text,bold").is_err());
    }

    #[test]
    fn render_features_parse_order_independent() {
        let a = RenderFeatures::parse("color,style,text").unwrap();
        let b = RenderFeatures::parse("text,style,color").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn render_features_to_feature_string_full() {
        let s = RenderFeatures::full().to_feature_string();
        assert_eq!(s, "text,style,color");
    }

    #[test]
    fn render_features_to_feature_string_text_only() {
        let s = RenderFeatures::text_only().to_feature_string();
        assert_eq!(s, "text");
    }

    #[test]
    fn render_features_roundtrip_via_string() {
        let original = RenderFeatures::text_and_color();
        let s = original.to_feature_string();
        let parsed = RenderFeatures::parse(&s).unwrap();
        assert_eq!(original, parsed);
    }

    // ========================================================================
    // build_rows tests
    // ========================================================================

    #[test]
    fn build_rows_text_only_no_spans() {
        let grid = SimpleGrid::from_text(&["hello", "world"], 5);
        let rows = build_rows(&grid, RenderFeatures::text_only());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].t, "hello");
        assert_eq!(rows[1].t, "world");
        assert!(rows[0].spans.is_empty());
        assert!(rows[1].spans.is_empty());
    }

    #[test]
    fn build_rows_with_bold_span() {
        let mut grid = SimpleGrid::from_text(&["Hello World"], 11);
        let bold = CellStyle::new().with_bold(true);
        grid.style_range(0, 0, 5, bold);

        let rows = build_rows(&grid, RenderFeatures::full());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].t, "Hello World");
        // Bold span covering "Hello"
        let bold_span = rows[0].spans.iter().find(|s| s.s.b == Some(true));
        assert!(bold_span.is_some(), "should have a bold span");
        let span = bold_span.unwrap();
        assert_eq!(span.c, 0);
        assert_eq!(span.l, 5);
    }

    #[test]
    fn build_rows_with_color_span() {
        let mut grid = SimpleGrid::from_text(&["RedText"], 7);
        grid.style_range(0, 0, 3, CellStyle::new().with_fg(Color::indexed(1)));

        let rows = build_rows(&grid, RenderFeatures::full());
        let color_span = rows[0].spans.iter().find(|s| s.s.fg.is_some());
        assert!(color_span.is_some());
        let span = color_span.unwrap();
        assert_eq!(span.c, 0);
        assert_eq!(span.l, 3);
        assert_eq!(span.s.fg, Some(Value::Number(1.into())));
    }

    #[test]
    fn build_rows_text_only_filters_color() {
        let mut grid = SimpleGrid::from_text(&["RedBold"], 7);
        grid.style_range(
            0,
            0,
            7,
            CellStyle::new().with_bold(true).with_fg(Color::indexed(1)),
        );

        let rows = build_rows(&grid, RenderFeatures::text_only());
        assert!(
            rows[0].spans.is_empty(),
            "text_only should produce no spans"
        );
    }

    #[test]
    fn build_rows_style_only_no_color_in_spans() {
        let mut grid = SimpleGrid::from_text(&["test"], 4);
        grid.style_range(
            0,
            0,
            4,
            CellStyle::new().with_bold(true).with_fg(Color::indexed(1)),
        );

        let rows = build_rows(&grid, RenderFeatures::text_and_style());
        assert!(!rows[0].spans.is_empty());
        let span = &rows[0].spans[0];
        assert_eq!(span.s.b, Some(true));
        assert!(span.s.fg.is_none(), "style-only should omit fg color");
    }

    #[test]
    fn build_rows_color_only_no_style_in_spans() {
        let mut grid = SimpleGrid::from_text(&["test"], 4);
        grid.style_range(
            0,
            0,
            4,
            CellStyle::new().with_bold(true).with_fg(Color::indexed(1)),
        );

        let rows = build_rows(&grid, RenderFeatures::text_and_color());
        assert!(!rows[0].spans.is_empty());
        let span = &rows[0].spans[0];
        assert!(span.s.b.is_none(), "color-only should omit bold");
        assert_eq!(span.s.fg, Some(Value::Number(1.into())));
    }

    #[test]
    fn build_rows_default_style_no_spans() {
        let grid = SimpleGrid::from_text(&["plain text"], 10);
        let rows = build_rows(&grid, RenderFeatures::full());
        assert!(
            rows[0].spans.is_empty(),
            "default-style text should have no spans"
        );
    }

    #[test]
    fn build_rows_row_count_matches_grid() {
        let grid = SimpleGrid::from_text(&["a", "b", "c"], 1);
        let rows = build_rows(&grid, RenderFeatures::full());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].r, 0);
        assert_eq!(rows[1].r, 1);
        assert_eq!(rows[2].r, 2);
    }

    #[test]
    fn build_rows_text_is_right_trimmed() {
        let grid = SimpleGrid::from_text(&["hi   "], 5);
        let rows = build_rows(&grid, RenderFeatures::full());
        assert_eq!(rows[0].t, "hi");
    }

    #[test]
    fn build_rows_multirow_mixed_styling() {
        let mut grid = SimpleGrid::from_text(&["bold line", "plain line"], 10);
        grid.style_range(0, 0, 9, CellStyle::new().with_bold(true));

        let rows = build_rows(&grid, RenderFeatures::full());
        assert!(!rows[0].spans.is_empty(), "row 0 should have spans");
        assert!(rows[1].spans.is_empty(), "row 1 should have no spans");
    }

    #[test]
    fn build_rows_rgb_color_hex_format() {
        let mut grid = SimpleGrid::from_text(&["test"], 4);
        grid.style_range(0, 0, 4, CellStyle::new().with_fg(Color::rgb(255, 128, 0)));

        let rows = build_rows(&grid, RenderFeatures::full());
        let span = &rows[0].spans[0];
        assert_eq!(span.s.fg, Some(Value::String("#ff8000".into())));
    }

    // ========================================================================
    // style_to_sgr tests (now uses RenderFeatures)
    // ========================================================================

    #[test]
    fn sgr_bold_only() {
        let style = CellStyle::new().with_bold(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[1m");
    }

    #[test]
    fn sgr_italic_only() {
        let style = CellStyle::new().with_italic(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[3m");
    }

    #[test]
    fn sgr_dim_only() {
        let style = CellStyle::new().with_dim(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[2m");
    }

    #[test]
    fn sgr_underline_only() {
        let style = CellStyle::new().with_underline(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[4m");
    }

    #[test]
    fn sgr_inverse_only() {
        let style = CellStyle::new().with_inverse(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[7m");
    }

    #[test]
    fn sgr_combined_attrs() {
        let style = CellStyle::new().with_bold(true).with_underline(true);
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[1;4m");
    }

    #[test]
    fn sgr_fg_indexed_standard() {
        let style = CellStyle::new().with_fg(Color::indexed(1));
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[31m");
    }

    #[test]
    fn sgr_fg_indexed_extended() {
        let style = CellStyle::new().with_fg(Color::indexed(100));
        assert_eq!(
            style_to_sgr(&style, RenderFeatures::full()),
            "\x1b[38;5;100m"
        );
    }

    #[test]
    fn sgr_fg_rgb() {
        let style = CellStyle::new().with_fg(Color::rgb(255, 0, 128));
        assert_eq!(
            style_to_sgr(&style, RenderFeatures::full()),
            "\x1b[38;2;255;0;128m"
        );
    }

    #[test]
    fn sgr_bg_indexed_standard() {
        let style = CellStyle::new().with_bg(Color::indexed(2));
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "\x1b[42m");
    }

    #[test]
    fn sgr_bg_rgb() {
        let style = CellStyle::new().with_bg(Color::rgb(10, 20, 30));
        assert_eq!(
            style_to_sgr(&style, RenderFeatures::full()),
            "\x1b[48;2;10;20;30m"
        );
    }

    #[test]
    fn sgr_style_only_features_no_colors() {
        let style = CellStyle::new().with_bold(true).with_fg(Color::indexed(1));
        assert_eq!(
            style_to_sgr(&style, RenderFeatures::text_and_style()),
            "\x1b[1m"
        );
    }

    #[test]
    fn sgr_color_only_features_no_attrs() {
        let style = CellStyle::new().with_bold(true).with_fg(Color::indexed(1));
        assert_eq!(
            style_to_sgr(&style, RenderFeatures::text_and_color()),
            "\x1b[31m"
        );
    }

    #[test]
    fn sgr_text_only_features_empty() {
        let style = CellStyle::new().with_bold(true).with_fg(Color::indexed(1));
        assert_eq!(style_to_sgr(&style, RenderFeatures::text_only()), "");
    }

    #[test]
    fn sgr_default_style_always_empty() {
        let style = CellStyle::default();
        assert_eq!(style_to_sgr(&style, RenderFeatures::full()), "");
        assert_eq!(style_to_sgr(&style, RenderFeatures::text_only()), "");
    }

    // ========================================================================
    // RowRange tests
    // ========================================================================

    #[test]
    fn row_range_parse_forms() {
        assert_eq!(
            RowRange::parse("2:5").unwrap(),
            RowRange {
                start: Some(2),
                end: Some(5)
            }
        );
        assert_eq!(
            RowRange::parse("-3:").unwrap(),
            RowRange {
                start: Some(-3),
                end: None
            }
        );
        assert_eq!(
            RowRange::parse(":4").unwrap(),
            RowRange {
                start: None,
                end: Some(4)
            }
        );
        assert_eq!(RowRange::parse(":").unwrap(), RowRange::default());
        assert_eq!(
            RowRange::parse("7").unwrap(),
            RowRange {
                start: Some(7),
                end: Some(8)
            }
        );
        assert!(RowRange::parse("a:b").is_err());
        assert!(RowRange::parse("").is_err());
    }

    #[test]
    fn row_range_resolve_python_like() {
        assert_eq!(RowRange::parse("2:5").unwrap().resolve(24), 2..5);
        assert_eq!(RowRange::parse("-3:").unwrap().resolve(24), 21..24);
        assert_eq!(RowRange::parse(":-20").unwrap().resolve(24), 0..4);
        assert_eq!(RowRange::parse("10:100").unwrap().resolve(24), 10..24);
        assert_eq!(RowRange::parse("5:2").unwrap().resolve(24), 5..5);
        assert_eq!(RowRange::parse("-1").unwrap().resolve(24), 23..24);
        assert_eq!(RowRange::parse("-100:").unwrap().resolve(24), 0..24);
    }

    #[test]
    fn filter_rows_range_and_blank() {
        let grid = SimpleGrid::from_text(&["a", "", "c", ""], 3);
        let rows = build_rows(&grid, RenderFeatures::full());
        let all = filter_rows(rows.clone(), None, 4, true);
        assert_eq!(all.iter().map(|r| r.r).collect::<Vec<_>>(), vec![0, 2]);
        let ranged = filter_rows(rows, Some(RowRange::parse("1:").unwrap()), 4, false);
        assert_eq!(
            ranged.iter().map(|r| r.r).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    // ========================================================================
    // Header and text renderer tests
    // ========================================================================

    fn header(visible: bool) -> SnapshotHeader {
        SnapshotHeader {
            session: "sh".into(),
            size: TerminalSize { cols: 80, rows: 24 },
            cursor: CursorState {
                row: 6,
                col: 0,
                visible,
            },
            hash: "0123456789abcdef".into(),
            status: "running".into(),
        }
    }

    #[test]
    fn header_line_format() {
        assert_eq!(
            header(true).line(),
            "# session=sh size=80x24 cursor=6,0 visible hash=0123456789abcdef status=running"
        );
        assert!(header(false).line().contains("cursor=6,0 hidden "));
    }

    #[test]
    fn text_trims_and_drops_trailing_blank_rows() {
        let grid = SimpleGrid::from_text(&["hello   ", "", "world", "", ""], 8);
        let rows = build_rows(&grid, RenderFeatures::text_only());
        let out = render_text(&rows, 5, None, RenderOptions::default());
        assert_eq!(out, "hello\n\nworld\n");
    }

    #[test]
    fn text_with_header_and_line_numbers() {
        let grid = SimpleGrid::from_text(&["a", "b"], 4);
        let rows = build_rows(&grid, RenderFeatures::text_only());
        let opts = RenderOptions {
            line_numbers: true,
            rows: None,
        };
        let out = render_text(&rows, 2, Some(&header(true)), opts);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("# session=sh "));
        assert_eq!(lines[1], " 0│a");
        assert_eq!(lines[2], " 1│b");
    }

    #[test]
    fn text_has_no_cursor_marker() {
        let grid = SimpleGrid::from_text(&["ABCD"], 4);
        let rows = build_rows(&grid, RenderFeatures::text_only());
        let out = render_text(&rows, 1, Some(&header(true)), RenderOptions::default());
        assert_eq!(out.lines().nth(1), Some("ABCD"));
        assert!(!out.contains('['));
    }

    #[test]
    fn text_row_range_filters_rows() {
        let grid = SimpleGrid::from_text(&["r0", "r1", "r2", "r3"], 4);
        let rows = build_rows(&grid, RenderFeatures::text_only());
        let opts = RenderOptions {
            line_numbers: true,
            rows: Some(RowRange::parse("-2:").unwrap()),
        };
        assert_eq!(render_text(&rows, 4, None, opts), " 2│r2\n 3│r3\n");
    }

    #[test]
    fn text_accepts_sparse_rows() {
        let rows = vec![RowEntry {
            r: 2,
            t: "x".into(),
            spans: vec![],
        }];
        assert_eq!(
            render_text(&rows, 24, None, RenderOptions::default()),
            "\n\nx\n"
        );
    }

    // ========================================================================
    // ANSI renderer tests
    // ========================================================================

    fn ansi(grid: &SimpleGrid, features: RenderFeatures) -> String {
        render_ansi(
            &segment_grid(grid),
            grid.rows(),
            None,
            RenderOptions::default(),
            features,
        )
    }

    #[test]
    fn ansi_plain_text_no_sgr() {
        let grid = SimpleGrid::from_text(&["hello"], 10);
        assert_eq!(ansi(&grid, RenderFeatures::full()), "hello\n");
    }

    #[test]
    fn ansi_no_leading_reset_from_default_state() {
        let mut grid = SimpleGrid::from_text(&["bold"], 10);
        grid.style_range(0, 0, 4, CellStyle::new().with_bold(true));
        assert_eq!(ansi(&grid, RenderFeatures::full()), "\x1b[1mbold\x1b[0m\n");
    }

    #[test]
    fn ansi_emits_only_deltas() {
        let mut grid = SimpleGrid::from_text(&["AABBCC"], 6);
        grid.style_range(0, 0, 2, CellStyle::new().with_bold(true));
        grid.style_range(
            0,
            2,
            4,
            CellStyle::new().with_bold(true).with_fg(Color::indexed(1)),
        );
        grid.style_range(0, 4, 6, CellStyle::new().with_fg(Color::indexed(1)));
        assert_eq!(
            ansi(&grid, RenderFeatures::full()),
            "\x1b[1mAA\x1b[31mBB\x1b[22mCC\x1b[0m\n"
        );
    }

    #[test]
    fn ansi_bright_colors_use_short_codes() {
        let mut grid = SimpleGrid::from_text(&["ab"], 2);
        grid.style_range(
            0,
            0,
            1,
            CellStyle::new()
                .with_fg(Color::indexed(9))
                .with_bg(Color::indexed(12)),
        );
        grid.style_range(0, 1, 2, CellStyle::new().with_fg(Color::indexed(200)));
        assert_eq!(
            ansi(&grid, RenderFeatures::full()),
            "\x1b[91;104ma\x1b[0;38;5;200mb\x1b[0m\n"
        );
    }

    #[test]
    fn ansi_trims_trailing_default_spaces_but_keeps_styled() {
        let grid = SimpleGrid::from_text(&["Hi   "], 5);
        assert_eq!(ansi(&grid, RenderFeatures::full()), "Hi\n");

        let mut grid = SimpleGrid::from_text(&["Hi   "], 5);
        grid.style_range(0, 2, 5, CellStyle::new().with_bg(Color::indexed(4)));
        assert_eq!(
            ansi(&grid, RenderFeatures::full()),
            "Hi\x1b[44m   \x1b[0m\n"
        );
    }

    #[test]
    fn ansi_style_features_filter() {
        let mut grid = SimpleGrid::from_text(&["test"], 4);
        grid.style_range(
            0,
            0,
            4,
            CellStyle::new().with_bold(true).with_fg(Color::indexed(1)),
        );
        assert_eq!(
            ansi(&grid, RenderFeatures::text_and_style()),
            "\x1b[1mtest\x1b[0m\n"
        );
        assert_eq!(
            ansi(&grid, RenderFeatures::text_and_color()),
            "\x1b[31mtest\x1b[0m\n"
        );
        assert_eq!(ansi(&grid, RenderFeatures::text_only()), "test\n");
    }

    #[test]
    fn ansi_header_is_plain_and_rows_filtered() {
        let mut grid = SimpleGrid::from_text(&["r0", "r1"], 4);
        grid.style_range(1, 0, 2, CellStyle::new().with_bold(true));
        let opts = RenderOptions {
            line_numbers: true,
            rows: Some(RowRange::parse("1:").unwrap()),
        };
        let out = render_ansi(
            &segment_grid(&grid),
            2,
            Some(&header(true)),
            opts,
            RenderFeatures::full(),
        );
        assert_eq!(
            out,
            format!("{}\n 1│\x1b[1mr1\x1b[0m\n", header(true).line())
        );
    }

    #[test]
    fn ansi_has_no_cursor_marker() {
        let grid = SimpleGrid::from_text(&["ABCD"], 4);
        assert_eq!(ansi(&grid, RenderFeatures::full()), "ABCD\n");
    }

    #[test]
    fn sgr_transition_cases() {
        let d = CellStyle::default();
        let bold = CellStyle::new().with_bold(true);
        let dim = CellStyle::new().with_dim(true);
        assert_eq!(sgr_transition(&d, &d), "");
        assert_eq!(sgr_transition(&d, &bold), "\x1b[1m");
        assert_eq!(sgr_transition(&bold, &d), "\x1b[0m");
        assert_eq!(sgr_transition(&bold, &dim), "\x1b[0;2m");
        let red_ul = CellStyle::new()
            .with_underline(true)
            .with_fg(Color::indexed(1));
        assert_eq!(
            sgr_transition(&red_ul, &CellStyle::new().with_fg(Color::indexed(1))),
            "\x1b[24m"
        );
    }
}
