//! Classification: converting clusters into interactive elements.
//!
//! The classifier merges style clusters into per-row *segments*, then applies
//! priority-ordered rules to each segment. Only interactive elements (Button,
//! Input, Toggle) are returned; everything else stays in the row text.
//!
//! # Segments and highlights
//!
//! Adjacent clusters on a row that are all inverse video, or that all share the
//! same non-default background colour, are merged into one segment. Such a
//! segment is a *highlight* when its trimmed text is non-empty and not only
//! box-drawing/block characters, and the whole (untrimmed) run is at most
//! [`MAX_HIGHLIGHT_WIDTH`] columns wide and narrower than the full screen.
//! A background-colour segment is additionally rejected when the rows
//! directly above or below carry the same background at both of its edges
//! (a panel, not a highlight).
//!
//! # Rule priority (highest to lowest), per segment
//!
//! The segment is trimmed first; `col`/`width`/`text` describe the trimmed text.
//!
//! 1. Whole segment is a checkbox (`[x]`, `[ ]`, `☑`, …) → Toggle (1.0)
//! 2. Whole segment is one bracket button (`[OK]`, `<Cancel>`) → Button
//! 3. Whole segment is an underscore run (`____`) → Input
//! 4. Tokens inside the segment (bracketed tokens; if none, underscore runs) →
//!    one element per token, classified with rules 1–3 plus empty bracket
//!    fields (`[      ]`) → Input
//! 5. Highlight segment with no tokens → Button, focused (inverse 1.0,
//!    background colour 0.7), unless its text is or contains a
//!    non-interactive bracket (below)
//!
//! Confidence: toggles 1.0; bracket buttons 0.8; underscore/empty-field
//! inputs 0.6. An element under the cursor, or a token inside a highlight,
//! is focused and its confidence is raised to the highlight's confidence
//! (cursor: 1.0).
//!
//! Bracketed tokens are never elements when they are status tags (`[INFO]`,
//! `[warn]`, …, case-insensitive), numeric tags (`[1]`, `[2/5]`, `[50%]`,
//! `[2026-11-29]`), URLs (`<https://…>`), progress bars (`[=====>   ]`) or
//! contain box-drawing/block characters. `(…)`/`<…>` labels with more than
//! two words are not buttons.

use crate::elements::segment::{display_width, Cluster};
use crate::elements::style::{CellStyle, Color};
use crate::elements::{Element, ElementKind};

// ============================================================================
// Constants
// ============================================================================

/// Maximum cluster text length to process for tokenization.
/// Protects against memory exhaustion from malicious terminal output.
const MAX_CLUSTER_TEXT_LEN: usize = 4096;

/// Widest run (in columns) that can count as an inverse/background highlight.
pub const MAX_HIGHLIGHT_WIDTH: u16 = 40;

/// Confidence for toggles (checkbox patterns).
const CONF_TOGGLE: f32 = 1.0;
/// Confidence for inverse-video highlights.
const CONF_INVERSE: f32 = 1.0;
/// Confidence for background-colour highlights.
const CONF_BACKGROUND: f32 = 0.7;
/// Confidence for bracket buttons.
const CONF_BRACKET: f32 = 0.8;
/// Confidence for underscore / empty-bracket inputs.
const CONF_UNDERSCORE: f32 = 0.6;
/// Confidence for an element under the cursor.
const CONF_CURSOR: f32 = 1.0;

/// Bracket contents that are log/status tags, not buttons (case-insensitive).
const STATUS_TAGS: &[&str] = &[
    "INFO", "WARN", "WARNING", "ERROR", "ERR", "DEBUG", "TRACE", "FATAL", "CRIT", "CRITICAL",
    "NOTICE", "NOTE", "PASS", "PASSED", "FAIL", "FAILED", "SKIP", "SKIPPED", "DONE", "TODO",
];

// ============================================================================
// Context
// ============================================================================

/// Context for classification decisions that depend on screen position.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClassifyContext {
    /// Optional cursor row (if known). Elements under the cursor are focused.
    pub cursor_row: Option<u16>,
    /// Optional cursor column (if known).
    pub cursor_col: Option<u16>,
    /// Screen width in columns (if known). Highlights spanning the full width
    /// (status bars) are not buttons. [`detect`] fills this from the grid.
    pub screen_cols: Option<u16>,
}

impl ClassifyContext {
    /// Create a new context with no cursor information.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set cursor position.
    #[must_use]
    pub fn with_cursor(mut self, row: u16, col: u16) -> Self {
        self.cursor_row = Some(row);
        self.cursor_col = Some(col);
        self
    }

    /// Set the screen width in columns.
    #[must_use]
    pub fn with_screen_cols(mut self, cols: u16) -> Self {
        self.screen_cols = Some(cols);
        self
    }
}

/// Check if the cursor is within `[col, col + width)` on `row`.
///
/// Uses saturating arithmetic to prevent overflow when col + width exceeds u16::MAX.
fn cursor_in_range(ctx: &ClassifyContext, row: u16, col: u16, width: u16) -> bool {
    if let (Some(cursor_row), Some(cursor_col)) = (ctx.cursor_row, ctx.cursor_col) {
        cursor_row == row && cursor_col >= col && cursor_col < col.saturating_add(width)
    } else {
        false
    }
}

// ============================================================================
// Token extraction
// ============================================================================

/// A token extracted from a segment's text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    /// Text content of the token.
    text: String,
    /// Byte offset from start of the segment text.
    byte_offset: usize,
}

/// Extract bracketed tokens (`[OK]`, `<Cancel>`, `(Submit)`, `[ ]`, `[x]`).
///
/// Overlapping candidates are dropped in favour of the earliest one.
/// Returns empty if text exceeds `MAX_CLUSTER_TEXT_LEN`.
fn extract_bracketed_tokens(text: &str) -> Vec<Token> {
    if text.len() > MAX_CLUSTER_TEXT_LEN {
        return Vec::new();
    }

    let mut result: Vec<Token> = Vec::new();
    let mut last_end = 0;

    for (start, ch) in text.char_indices() {
        if start < last_end {
            continue;
        }
        let closer = match ch {
            '[' => ']',
            '<' => '>',
            '(' => ')',
            '【' => '】',
            '「' => '」',
            _ => continue,
        };
        let body_start = start + ch.len_utf8();
        let Some(end_rel) = text[body_start..].find(closer) else {
            continue;
        };
        let end = body_start + end_rel + closer.len_utf8();
        let token_text = &text[start..end];
        if token_text.chars().count() >= 3 {
            result.push(Token {
                text: token_text.to_string(),
                byte_offset: start,
            });
            last_end = end;
        }
    }

    result
}

/// Extract runs of 3+ underscores.
///
/// Returns empty if text exceeds `MAX_CLUSTER_TEXT_LEN`.
fn extract_underscore_runs(text: &str) -> Vec<Token> {
    if text.len() > MAX_CLUSTER_TEXT_LEN {
        return Vec::new();
    }

    let mut tokens = Vec::new();
    let mut run_start: Option<usize> = None;

    let flush = |start: usize, end: usize, tokens: &mut Vec<Token>| {
        if end - start >= 3 {
            tokens.push(Token {
                text: text[start..end].to_string(),
                byte_offset: start,
            });
        }
    };

    for (idx, ch) in text.char_indices() {
        match (ch == '_', run_start) {
            (true, None) => run_start = Some(idx),
            (false, Some(start)) => {
                flush(start, idx, &mut tokens);
                run_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = run_start {
        flush(start, text.len(), &mut tokens);
    }

    tokens
}

// ============================================================================
// Pattern helpers
// ============================================================================

/// Split a bracketed text into (opener, interior, closer), if it is one pair.
fn bracket_parts(text: &str) -> Option<(char, &str, char)> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let last = chars.next_back()?;
    let expected = match first {
        '[' => ']',
        '<' => '>',
        '(' => ')',
        '【' => '】',
        '「' => '」',
        _ => return None,
    };
    if last != expected {
        return None;
    }
    let interior = &text[first.len_utf8()..text.len() - last.len_utf8()];
    Some((first, interior, last))
}

/// Box-drawing (U+2500–U+257F) or block element (U+2580–U+259F) character.
fn is_box_drawing(c: char) -> bool {
    ('\u{2500}'..='\u{259F}').contains(&c)
}

/// Bracket interior is a status tag such as `INFO` or `warn` (case-insensitive).
fn is_status_tag(interior: &str) -> bool {
    let label = interior.trim();
    STATUS_TAGS
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(label))
}

/// Bracket interior is numeric (`1`, `2/5`, `50%`, `12:30`, `2026-11-29`).
fn is_numeric_tag(interior: &str) -> bool {
    let trimmed = interior.trim();
    trimmed.chars().any(|c| c.is_ascii_digit())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '/' | ',' | '.' | ':' | '%' | '-' | ' '))
}

/// Text looks like a URL.
fn is_url(text: &str) -> bool {
    text.contains("://") || text.contains("www.")
}

/// Bracket interior looks like progress bar content (≥80% progress characters).
fn is_progress_bar_content(content: &str) -> bool {
    let total = content.chars().count();
    if total == 0 {
        return false;
    }
    let progress = content
        .chars()
        .filter(|&c| matches!(c, '=' | '>' | '-' | '#' | ' ' | '█' | '░' | '▓' | '▒'))
        .count();
    progress * 10 >= total * 8
}

/// Bracketed text that is never interactive (status tag, number, URL, …).
fn is_non_interactive_bracket(text: &str) -> bool {
    let Some((_, interior, _)) = bracket_parts(text) else {
        return false;
    };
    is_status_tag(interior)
        || is_numeric_tag(interior)
        || is_url(interior)
        || interior.chars().any(is_box_drawing)
}

/// Checkbox patterns; returns the checked state.
///
/// - `[x]`, `[X]`, `[*]`, `[✓]`, `[✔]` (and `(…)` variants) → checked
/// - `[ ]`, `[.]`, `[-]` (and `(…)` variants) → unchecked
/// - `☑`, `☒`, `✓`, `✔` → checked; `☐`, `□` → unchecked (whole text only)
fn is_checkbox_pattern(text: &str) -> Option<bool> {
    match text {
        "☑" | "✓" | "✔" | "☒" => return Some(true),
        "☐" | "□" => return Some(false),
        _ => {}
    }

    let chars: Vec<char> = text.chars().collect();
    if chars.len() == 3
        && ((chars[0] == '[' && chars[2] == ']') || (chars[0] == '(' && chars[2] == ')'))
    {
        return match chars[1] {
            'x' | 'X' | '*' | '✓' | '✔' => Some(true),
            ' ' | '.' | '-' => Some(false),
            _ => None,
        };
    }

    None
}

/// Maximum words in a `(…)` / `<…>` button label; longer runs are prose or
/// comparisons (`(see the docs)`, `a < b and c > d`).
const MAX_PAREN_ANGLE_WORDS: usize = 2;

/// Single bracket button: `[OK]`, `<Cancel>`, `(Confirm)`, `【确认】`.
///
/// Requires exactly one pair of matching brackets with a non-blank label that
/// is not checkbox or progress-bar content and not a non-interactive tag.
/// `(…)` and `<…>` labels must have at most [`MAX_PAREN_ANGLE_WORDS`] words.
fn is_button_pattern(text: &str) -> bool {
    let Some((opener, interior, closer)) = bracket_parts(text) else {
        return false;
    };
    if interior.contains(opener) || interior.contains(closer) {
        return false;
    }
    if matches!(opener, '(' | '<') && interior.split_whitespace().count() > MAX_PAREN_ANGLE_WORDS {
        return false;
    }
    if is_checkbox_pattern(text).is_some() || is_progress_bar_content(interior) {
        return false;
    }
    if is_non_interactive_bracket(text) {
        return false;
    }
    !interior.trim().is_empty()
}

/// Run of 3+ underscores.
fn is_underscore_run(text: &str) -> bool {
    text.chars().count() >= 3 && text.chars().all(|c| c == '_')
}

/// Empty bracketed field with 2+ blank columns: `[      ]`.
fn is_empty_bracket_field(text: &str) -> bool {
    match bracket_parts(text) {
        Some(('[', interior, ']')) => {
            interior.chars().count() >= 2 && interior.chars().all(|c| c == ' ')
        }
        _ => false,
    }
}

// ============================================================================
// Segments
// ============================================================================

/// How a segment is highlighted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Highlight {
    None,
    Inverse,
    Background,
}

impl Highlight {
    fn confidence(self) -> Option<f32> {
        match self {
            Highlight::None => None,
            Highlight::Inverse => Some(CONF_INVERSE),
            Highlight::Background => Some(CONF_BACKGROUND),
        }
    }
}

/// Merge key: inverse runs and same-background runs merge across clusters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeKey {
    Plain,
    Inverse,
    Background(Color),
}

fn merge_key(style: &CellStyle) -> MergeKey {
    if style.inverse {
        MergeKey::Inverse
    } else if style.bg_color != Color::Default {
        MergeKey::Background(style.bg_color)
    } else {
        MergeKey::Plain
    }
}

/// A run of one or more clusters on a single row.
#[derive(Debug, Clone)]
struct Segment {
    row: u16,
    col: u16,
    text: String,
    highlight: Highlight,
}

/// Background colour at (row, col) according to the clusters of that row.
fn bg_at(rows: &[Vec<&Cluster>], row: u16, col: u16) -> Option<Color> {
    rows.get(row as usize)?
        .iter()
        .find(|c| col >= c.col && col < c.col.saturating_add(c.width))
        .map(|c| c.style.bg_color)
}

/// A background segment whose colour continues vertically is a panel.
fn is_panel(rows: &[Vec<&Cluster>], row: u16, col: u16, width: u16, bg: Color) -> bool {
    let last = col + width.saturating_sub(1);
    let same = |r: u16| bg_at(rows, r, col) == Some(bg) && bg_at(rows, r, last) == Some(bg);
    (row > 0 && same(row - 1)) || same(row + 1)
}

/// Build segments for every row from clusters sorted in reading order.
fn build_segments(clusters: &[Cluster], ctx: &ClassifyContext) -> Vec<Segment> {
    let max_row = clusters.iter().map(|c| c.row).max().unwrap_or(0) as usize;
    let mut rows: Vec<Vec<&Cluster>> = vec![Vec::new(); max_row + 1];
    for cluster in clusters {
        rows[cluster.row as usize].push(cluster);
    }
    for row in &mut rows {
        row.sort_by_key(|c| c.col);
    }

    let mut segments = Vec::new();
    for row_clusters in &rows {
        let mut i = 0;
        while i < row_clusters.len() {
            let first = row_clusters[i];
            let key = merge_key(&first.style);
            let mut text = first.text.clone();
            let mut end = first.col + first.width;
            let mut j = i + 1;
            if key != MergeKey::Plain {
                while j < row_clusters.len()
                    && row_clusters[j].col == end
                    && merge_key(&row_clusters[j].style) == key
                {
                    text.push_str(&row_clusters[j].text);
                    end = row_clusters[j].col + row_clusters[j].width;
                    j += 1;
                }
            }
            i = j;

            let (row, col, width) = (first.row, first.col, end - first.col);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let qualifies = key != MergeKey::Plain
                && width <= MAX_HIGHLIGHT_WIDTH
                && ctx.screen_cols.is_none_or(|cols| width < cols)
                && !trimmed
                    .chars()
                    .all(|c| is_box_drawing(c) || c.is_whitespace());
            let highlight = match key {
                MergeKey::Inverse if qualifies => Highlight::Inverse,
                MergeKey::Background(bg) if qualifies && !is_panel(&rows, row, col, width, bg) => {
                    Highlight::Background
                }
                _ => Highlight::None,
            };
            segments.push(Segment {
                row,
                col,
                text,
                highlight,
            });
        }
    }
    segments
}

// ============================================================================
// Classification
// ============================================================================

/// Element under construction.
fn element(
    kind: ElementKind,
    row: u16,
    col: u16,
    text: &str,
    confidence: f32,
    focused: bool,
    checked: Option<bool>,
) -> Element {
    let mut elem = Element::new(
        kind,
        row,
        col,
        display_width(text),
        text.to_string(),
        confidence,
    )
    .with_focused(focused);
    elem.checked = checked;
    elem
}

/// Classify a single trimmed token/segment text by pattern alone.
fn classify_pattern(text: &str) -> Option<(ElementKind, f32, Option<bool>)> {
    if let Some(checked) = is_checkbox_pattern(text) {
        return Some((ElementKind::Toggle, CONF_TOGGLE, Some(checked)));
    }
    if is_button_pattern(text) {
        return Some((ElementKind::Button, CONF_BRACKET, None));
    }
    if is_underscore_run(text) || is_empty_bracket_field(text) {
        return Some((ElementKind::Input, CONF_UNDERSCORE, None));
    }
    None
}

/// Build an element for a pattern match, applying highlight/cursor focus.
fn pattern_element(
    text: &str,
    row: u16,
    col: u16,
    highlight: Highlight,
    ctx: &ClassifyContext,
) -> Option<Element> {
    let (kind, mut confidence, checked) = classify_pattern(text)?;
    let mut focused = false;
    if let Some(conf) = highlight.confidence() {
        focused = true;
        confidence = confidence.max(conf);
    }
    if cursor_in_range(ctx, row, col, display_width(text)) {
        focused = true;
        confidence = CONF_CURSOR;
    }
    Some(element(kind, row, col, text, confidence, focused, checked))
}

/// Extract elements from one segment (see module docs for the rules).
fn extract_elements(segment: &Segment, ctx: &ClassifyContext) -> Vec<Element> {
    let row = segment.row;
    let text = segment.text.as_str();
    let lead = text.len() - text.trim_start().len();
    let trimmed = text.trim();
    let col = segment.col + display_width(&text[..lead]);

    // Rules 1–3: whole segment is a tight pattern.
    let tight = is_checkbox_pattern(trimmed).is_some()
        || is_button_pattern(trimmed)
        || is_underscore_run(trimmed);
    if tight {
        return pattern_element(trimmed, row, col, segment.highlight, ctx)
            .into_iter()
            .collect();
    }

    // Rule 4: tokens inside the segment.
    let token_elements = |tokens: Vec<Token>| -> Vec<Element> {
        tokens
            .into_iter()
            .filter_map(|token| {
                let token_col = col + display_width(&trimmed[..token.byte_offset]);
                pattern_element(&token.text, row, token_col, segment.highlight, ctx)
            })
            .collect()
    };
    let mut elements = token_elements(extract_bracketed_tokens(trimmed));
    if elements.is_empty() {
        elements = token_elements(extract_underscore_runs(trimmed));
    }
    if !elements.is_empty() {
        return elements;
    }

    // Rule 5: highlight without tokens is a focused button, unless it is (or
    // contains) a non-interactive bracket such as a status tag.
    let has_non_interactive = is_non_interactive_bracket(trimmed)
        || extract_bracketed_tokens(trimmed)
            .iter()
            .any(|token| is_non_interactive_bracket(&token.text));
    if has_non_interactive {
        return Vec::new();
    }
    if let Some(confidence) = segment.highlight.confidence() {
        return vec![element(
            ElementKind::Button,
            row,
            col,
            trimmed,
            confidence,
            true,
            None,
        )];
    }

    Vec::new()
}

/// Classify clusters into interactive elements.
///
/// Accepts clusters in any order, with or without whitespace-only clusters
/// (passing all of them, as [`detect`] does, enables the panel check for
/// background highlights). Returns elements sorted in reading order (row,
/// then col) with `ref` set to `e1`, `e2`, ….
#[must_use]
pub fn classify(clusters: Vec<Cluster>, ctx: &ClassifyContext) -> Vec<Element> {
    let mut elements: Vec<Element> = build_segments(&clusters, ctx)
        .iter()
        .flat_map(|segment| extract_elements(segment, ctx))
        .collect();

    elements.sort_by_key(|e| (e.row, e.col));
    for (i, elem) in elements.iter_mut().enumerate() {
        elem.ref_id = format!("e{}", i + 1);
    }
    elements
}

/// Segment a grid and classify in one step.
///
/// This is the main entry point for element detection. Fills
/// `ctx.screen_cols` from the grid when unset.
#[must_use]
pub fn detect<G: crate::elements::grid::ScreenGrid + ?Sized>(
    grid: &G,
    ctx: &ClassifyContext,
) -> Vec<Element> {
    let mut ctx = *ctx;
    if ctx.screen_cols.is_none() {
        ctx.screen_cols = Some(grid.cols());
    }
    classify(crate::elements::segment::segment_grid(grid), &ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::grid::test_support::SimpleGrid;

    fn cluster(text: &str) -> Cluster {
        Cluster::new(0, 0, text.to_string(), CellStyle::default())
    }

    fn cluster_at(row: u16, col: u16, text: &str) -> Cluster {
        Cluster::new(row, col, text.to_string(), CellStyle::default())
    }

    fn inverse_cluster(text: &str) -> Cluster {
        Cluster::new(0, 0, text.to_string(), CellStyle::new().with_inverse(true))
    }

    fn first(cluster: Cluster, ctx: &ClassifyContext) -> Option<Element> {
        classify(vec![cluster], ctx).into_iter().next()
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < f32::EPSILON
    }

    #[test]
    fn button_bracket_patterns() {
        let ctx = ClassifyContext::new();

        let result = first(cluster("[OK]"), &ctx).unwrap();
        assert_eq!(result.kind, ElementKind::Button);
        assert!(approx(result.confidence, 0.8));

        assert_eq!(
            first(cluster("<Cancel>"), &ctx).unwrap().kind,
            ElementKind::Button
        );
        assert_eq!(
            first(cluster("(Submit)"), &ctx).unwrap().kind,
            ElementKind::Button
        );
    }

    #[test]
    fn toggle_checkbox_patterns() {
        let ctx = ClassifyContext::new();

        let checked = first(cluster("[x]"), &ctx).unwrap();
        assert_eq!(checked.kind, ElementKind::Toggle);
        assert_eq!(checked.checked, Some(true));

        let unchecked = first(cluster("[ ]"), &ctx).unwrap();
        assert_eq!(unchecked.kind, ElementKind::Toggle);
        assert_eq!(unchecked.checked, Some(false));
    }

    #[test]
    fn toggle_unicode_check_inside_brackets() {
        let ctx = ClassifyContext::new();
        let elem = first(cluster("[✓]"), &ctx).unwrap();
        assert_eq!(elem.kind, ElementKind::Toggle);
        assert_eq!(elem.checked, Some(true));
        assert_eq!(elem.width, 3);

        let elems = classify(vec![cluster("[✓] Enable feature")], &ctx);
        assert_eq!(elems.len(), 1);
        assert_eq!(elems[0].kind, ElementKind::Toggle);
        assert_eq!(elems[0].text, "[✓]");
    }

    #[test]
    fn input_patterns() {
        let ctx = ClassifyContext::new();

        let underscore = first(cluster("_____"), &ctx).unwrap();
        assert_eq!(underscore.kind, ElementKind::Input);
        assert!(approx(underscore.confidence, 0.6));

        let field = first(cluster("Name: [        ]"), &ctx).unwrap();
        assert_eq!(field.kind, ElementKind::Input);
        assert_eq!(field.col, 6);
    }

    #[test]
    fn cursor_on_plain_text_is_not_an_element() {
        let ctx = ClassifyContext::new().with_cursor(0, 5);
        assert!(first(cluster_at(0, 0, "some text"), &ctx).is_none());
    }

    #[test]
    fn cursor_focuses_underscore_input() {
        let ctx = ClassifyContext::new().with_cursor(0, 7);
        let elem = first(cluster_at(0, 0, "Name: ______"), &ctx).unwrap();
        assert_eq!(elem.kind, ElementKind::Input);
        assert!(elem.focused);
        assert!(approx(elem.confidence, 1.0));
    }

    #[test]
    fn inverse_video_creates_focused_button() {
        let ctx = ClassifyContext::new();
        let result = first(inverse_cluster("File"), &ctx).unwrap();
        assert_eq!(result.kind, ElementKind::Button);
        assert!(result.focused);
        assert!(approx(result.confidence, 1.0));
    }

    #[test]
    fn inverse_full_width_status_bar_is_not_button() {
        let mut grid = SimpleGrid::from_text(&["text", " NORMAL  main.rs  utf-8  1:1"], 30);
        grid.style_range(1, 0, 30, CellStyle::new().with_inverse(true));
        let elements = detect(&grid, &ClassifyContext::new());
        assert!(elements.is_empty(), "{elements:?}");
    }

    #[test]
    fn inverse_status_bar_split_into_clusters_is_not_button() {
        let mut grid = SimpleGrid::from_text(&[" NORMAL  main.rs  utf-8  1:1"], 30);
        grid.style_range(0, 0, 8, CellStyle::new().with_inverse(true).with_bold(true));
        grid.style_range(0, 8, 30, CellStyle::new().with_inverse(true));
        let elements = detect(&grid, &ClassifyContext::new());
        assert!(elements.is_empty(), "{elements:?}");
    }

    #[test]
    fn inverse_run_wider_than_limit_is_not_button() {
        let line = "x".repeat(45);
        let mut grid = SimpleGrid::from_text(&[&line], 80);
        grid.style_range(0, 0, 45, CellStyle::new().with_inverse(true));
        assert!(detect(&grid, &ClassifyContext::new()).is_empty());
    }

    #[test]
    fn inverse_menu_item_with_hotkey_is_one_button() {
        let mut grid = SimpleGrid::from_text(&["  Open   Save  "], 40);
        grid.style_range(0, 1, 2, CellStyle::new().with_inverse(true));
        grid.style_range(
            0,
            2,
            3,
            CellStyle::new()
                .with_inverse(true)
                .with_fg(Color::indexed(1)),
        );
        grid.style_range(0, 3, 7, CellStyle::new().with_inverse(true));
        let elements = detect(&grid, &ClassifyContext::new());
        assert_eq!(elements.len(), 1, "{elements:?}");
        assert_eq!(elements[0].text, "Open");
        assert_eq!(elements[0].col, 2);
        assert_eq!(elements[0].width, 4);
        assert!(elements[0].focused);
    }

    #[test]
    fn background_highlight_short_run_is_focused_button() {
        let mut grid = SimpleGrid::from_text(&["  Apple", "  Banana", "  Cherry"], 40);
        grid.style_range(1, 2, 8, CellStyle::new().with_bg(Color::indexed(4)));
        let elements = detect(&grid, &ClassifyContext::new());
        assert_eq!(elements.len(), 1, "{elements:?}");
        assert_eq!(elements[0].text, "Banana");
        assert!(elements[0].focused);
        assert!(approx(elements[0].confidence, 0.7));
    }

    #[test]
    fn background_panel_is_not_button() {
        let mut grid = SimpleGrid::from_text(&[" Title     ", " Body text ", "           "], 30);
        for row in 0..3 {
            grid.style_range(row, 0, 11, CellStyle::new().with_bg(Color::indexed(7)));
        }
        assert!(detect(&grid, &ClassifyContext::new()).is_empty());
    }

    #[test]
    fn status_tags_are_not_buttons() {
        let ctx = ClassifyContext::new();
        for text in [
            "[INFO]", "[WARN]", "[ERROR]", "[1]", "[12]", "[2/5]", "[50%]",
        ] {
            assert!(
                classify(vec![cluster(text)], &ctx).is_empty(),
                "{text} should not be an element"
            );
            let line = format!("{text} something happened");
            assert!(
                classify(vec![cluster(&line)], &ctx).is_empty(),
                "{line} should not be an element"
            );
        }
    }

    #[test]
    fn highlight_limit_uses_untrimmed_run_width() {
        // 79-col inverse bar on an 80-col screen.
        let bar = format!(" {:<78}", "main.rs");
        let mut grid = SimpleGrid::from_text(&[&bar], 80);
        grid.style_range(0, 0, 79, CellStyle::new().with_inverse(true));
        assert!(detect(&grid, &ClassifyContext::new()).is_empty());

        // 60-col inverse run with a centred short label.
        let centred = format!("{:^60}", "Save");
        let mut grid = SimpleGrid::from_text(&[&centred], 80);
        grid.style_range(0, 0, 60, CellStyle::new().with_inverse(true));
        assert!(detect(&grid, &ClassifyContext::new()).is_empty());
    }

    #[test]
    fn status_tags_in_highlights_are_not_buttons() {
        let mut grid = SimpleGrid::from_text(&["[INFO]", "", "[INFO] hi", "", "[1] x"], 40);
        grid.style_range(0, 0, 6, CellStyle::new().with_inverse(true));
        grid.style_range(2, 0, 9, CellStyle::new().with_bg(Color::indexed(4)));
        grid.style_range(4, 0, 5, CellStyle::new().with_inverse(true));
        let elements = detect(&grid, &ClassifyContext::new());
        assert!(elements.is_empty(), "{elements:?}");
    }

    #[test]
    fn status_tags_case_insensitive_and_dates() {
        let ctx = ClassifyContext::new();
        for text in ["[info]", "[Warn]", "[2026-11-29]", "(2026-11-29 12:30)"] {
            assert!(classify(vec![cluster(text)], &ctx).is_empty(), "{text}");
        }
        // A checkbox with '-' still works.
        assert_eq!(
            first(cluster("[-]"), &ctx).unwrap().kind,
            ElementKind::Toggle
        );
    }

    #[test]
    fn paren_and_angle_labels_limited_to_two_words() {
        let ctx = ClassifyContext::new();
        assert!(classify(vec![cluster("if a < b and c > d")], &ctx).is_empty());
        assert!(classify(vec![cluster("(see the docs)")], &ctx).is_empty());
        assert_eq!(classify(vec![cluster("<Go Back>")], &ctx).len(), 1);
        assert_eq!(classify(vec![cluster("(Submit)")], &ctx).len(), 1);
        // Square brackets are not limited.
        assert_eq!(classify(vec![cluster("[Save and exit]")], &ctx).len(), 1);
    }

    #[test]
    fn urls_and_box_drawing_are_not_buttons() {
        let ctx = ClassifyContext::new();
        assert!(classify(vec![cluster("<https://example.com>")], &ctx).is_empty());
        assert!(classify(vec![cluster("[──────]")], &ctx).is_empty());
        assert!(classify(vec![cluster("(see www.example.com)")], &ctx).is_empty());
    }

    #[test]
    fn progress_bar_is_not_button() {
        let ctx = ClassifyContext::new();
        assert!(classify(vec![cluster("[=====>    ]")], &ctx).is_empty());
        assert!(classify(vec![cluster("[████░░░░]")], &ctx).is_empty());
    }

    #[test]
    fn non_interactive_filtered() {
        let ctx = ClassifyContext::new();
        assert!(first(cluster("Hello World"), &ctx).is_none());
        assert!(first(cluster("https://example.com"), &ctx).is_none());
    }

    #[test]
    fn classify_returns_sorted_elements_with_refs() {
        let ctx = ClassifyContext::new();
        let clusters = vec![
            cluster_at(1, 0, "[ ]"),
            cluster_at(0, 10, "[Cancel]"),
            cluster_at(0, 0, "[OK]"),
        ];
        let elements = classify(clusters, &ctx);

        assert_eq!(elements.len(), 3);
        assert_eq!(elements[0].text, "[OK]");
        assert_eq!(elements[0].ref_id, "e1");
        assert_eq!(elements[1].text, "[Cancel]");
        assert_eq!(elements[1].ref_id, "e2");
        assert_eq!(elements[2].kind, ElementKind::Toggle);
        assert_eq!(elements[2].ref_id, "e3");
    }

    #[test]
    fn element_ref_serializes_as_ref() {
        let elements = classify(vec![cluster("[OK]")], &ClassifyContext::new());
        let json = serde_json::to_string(&elements[0]).unwrap();
        assert!(json.starts_with("{\"ref\":\"e1\""), "{json}");
    }

    #[test]
    fn detect_full_pipeline() {
        let mut grid = SimpleGrid::from_text(&["[OK] [Cancel] [ ]"], 20);
        grid.style_range(0, 0, 4, CellStyle::new().with_inverse(true));
        grid.style_range(0, 5, 13, CellStyle::new().with_bold(true));

        let elements = detect(&grid, &ClassifyContext::new());
        let summary: Vec<(ElementKind, &str, u16, bool)> = elements
            .iter()
            .map(|e| (e.kind, e.text.as_str(), e.col, e.focused))
            .collect();
        assert_eq!(
            summary,
            vec![
                (ElementKind::Button, "[OK]", 0, true),
                (ElementKind::Button, "[Cancel]", 5, false),
                (ElementKind::Toggle, "[ ]", 14, false),
            ]
        );
    }

    #[test]
    fn padded_cluster_is_trimmed() {
        let grid = SimpleGrid::from_text(&["  [OK]       "], 20);
        let elements = detect(&grid, &ClassifyContext::new());
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].text, "[OK]");
        assert_eq!(elements[0].col, 2);
        assert_eq!(elements[0].width, 4);
    }

    #[test]
    fn tokenizer_extracts_from_text() {
        let tokens = extract_bracketed_tokens("Save [OK] [Cancel]");
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].text, "[OK]");
        assert_eq!(tokens[1].text, "[Cancel]");
    }

    #[test]
    fn dedup_extracts_button_from_text() {
        let elements = classify(vec![cluster("Save [OK] Cancel")], &ClassifyContext::new());
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].text, "[OK]");
        assert_eq!(elements[0].col, 5);
    }

    #[test]
    fn extract_tokens_rejects_oversized_input() {
        let huge_text = "[".repeat(MAX_CLUSTER_TEXT_LEN + 1);
        assert!(extract_bracketed_tokens(&huge_text).is_empty());

        let huge_underscores = "_".repeat(MAX_CLUSTER_TEXT_LEN + 1);
        assert!(extract_underscore_runs(&huge_underscores).is_empty());
    }

    #[test]
    fn cursor_in_range_handles_overflow() {
        let ctx = ClassifyContext::new().with_cursor(0, u16::MAX);
        assert!(!cursor_in_range(&ctx, 0, u16::MAX - 10, 100));

        let ctx = ClassifyContext::new().with_cursor(0, u16::MAX - 5);
        assert!(cursor_in_range(&ctx, 0, u16::MAX - 10, 10));
    }

    #[test]
    fn element_width_cjk() {
        let elem = first(cluster("[确认]"), &ClassifyContext::new()).unwrap();
        assert_eq!(elem.width, 6);
    }

    #[test]
    fn element_width_ascii() {
        let elem = first(cluster("[OK]"), &ClassifyContext::new()).unwrap();
        assert_eq!(elem.width, 4);
    }

    #[test]
    fn element_width_mixed() {
        let elem = first(cluster("[OK确认]"), &ClassifyContext::new()).unwrap();
        assert_eq!(elem.width, 8);
    }

    #[test]
    fn token_col_with_cjk_prefix_bracketed() {
        let elements = classify(vec![cluster("确认[OK]")], &ClassifyContext::new());
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].text, "[OK]");
        assert_eq!(elements[0].col, 4);
    }

    #[test]
    fn token_col_with_cjk_prefix_underscore() {
        let elements = classify(vec![cluster("名前:____")], &ClassifyContext::new());
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].text, "____");
        assert_eq!(elements[0].col, 5);
    }

    #[test]
    fn token_col_ascii_unchanged() {
        let elements = classify(
            vec![cluster_at(0, 5, "Save [OK] Cancel")],
            &ClassifyContext::new(),
        );
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].text, "[OK]");
        assert_eq!(elements[0].col, 10);
    }
}
