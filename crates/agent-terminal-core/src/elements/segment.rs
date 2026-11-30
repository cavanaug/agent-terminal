//! Segmentation: grouping adjacent cells by visual style.
//!
//! Scans the terminal grid row by row, grouping adjacent cells with identical
//! visual styles into clusters. This is the single segmenter used by both the
//! renderers and element detection.

use unicode_width::UnicodeWidthChar;

use crate::elements::grid::ScreenGrid;
use crate::elements::style::CellStyle;

/// Display width of `text` in terminal columns.
///
/// Sums per-character widths the way a terminal emulator places them
/// (zero-width/combining characters add nothing, East Asian wide characters
/// add two), so offsets computed here line up with grid columns.
#[must_use]
pub fn display_width(text: &str) -> u16 {
    let width: usize = text.chars().map(|c| c.width().unwrap_or(0)).sum();
    width.min(u16::MAX as usize) as u16
}

/// A cluster of adjacent cells with identical visual style.
///
/// Clusters are the intermediate representation between raw cells and
/// classified elements or rendered rows. Each cluster spans a contiguous
/// horizontal region of a single row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    /// Row index (0-based, from top).
    pub row: u16,
    /// Column index (0-based, from left).
    pub col: u16,
    /// Width in terminal cells (display columns).
    pub width: u16,
    /// Text content of the cluster (wide-character continuations omitted).
    pub text: String,
    /// Visual style shared by all cells in this cluster.
    pub style: CellStyle,
}

impl Cluster {
    /// Create a new cluster; `width` is the display width of `text`.
    #[must_use]
    pub fn new(row: u16, col: u16, text: String, style: CellStyle) -> Self {
        let width = display_width(&text);
        Self {
            row,
            col,
            width,
            text,
            style,
        }
    }

    /// Check if this cluster contains only whitespace.
    #[must_use]
    pub fn is_whitespace_only(&self) -> bool {
        self.text.chars().all(|c| c.is_whitespace())
    }
}

/// Segment a single row into clusters.
///
/// Wide-character continuation cells are skipped (they extend the cluster of
/// the character they belong to), so cluster `col`/`width` are grid columns.
fn segment_row<G: ScreenGrid + ?Sized>(grid: &G, row: u16) -> Vec<Cluster> {
    let mut clusters = Vec::new();
    let mut current: Option<Cluster> = None;

    for col in 0..grid.cols() {
        let Some(cell) = grid.cell(row, col) else {
            continue;
        };

        if cell.is_wide_continuation() {
            if let Some(cluster) = current.as_mut() {
                cluster.width = col + 1 - cluster.col;
            }
            continue;
        }

        match current.as_mut() {
            Some(cluster) if cluster.style == cell.style => {
                cluster.text.push_str(&cell.text);
                cluster.width = col + 1 - cluster.col;
            }
            _ => {
                clusters.extend(current.take());
                current = Some(Cluster {
                    row,
                    col,
                    width: 1,
                    text: cell.text,
                    style: cell.style,
                });
            }
        }
    }

    clusters.extend(current);
    clusters
}

/// Segment an entire grid into clusters, including whitespace-only clusters.
///
/// Clusters are returned in reading order (row, then col) and tile every
/// row completely.
#[must_use]
pub fn segment_grid<G: ScreenGrid + ?Sized>(grid: &G) -> Vec<Cluster> {
    (0..grid.rows())
        .flat_map(|row| segment_row(grid, row))
        .collect()
}

/// Segment a grid, dropping whitespace-only clusters.
#[must_use]
pub fn segment<G: ScreenGrid + ?Sized>(grid: &G) -> Vec<Cluster> {
    segment_grid(grid)
        .into_iter()
        .filter(|c| !c.is_whitespace_only())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::grid::test_support::SimpleGrid;

    #[test]
    fn cluster_creation() {
        let cluster = Cluster::new(5, 10, "Hello".to_string(), CellStyle::default());
        assert_eq!(cluster.row, 5);
        assert_eq!(cluster.col, 10);
        assert_eq!(cluster.width, 5);
        assert_eq!(cluster.text, "Hello");
        assert!(!cluster.is_whitespace_only());
    }

    #[test]
    fn segment_splits_by_style() {
        let mut grid = SimpleGrid::from_text(&["AABBBCC"], 7);
        let bold = CellStyle::new().with_bold(true);
        let inverse = CellStyle::new().with_inverse(true);

        grid.style_range(0, 2, 5, bold);
        grid.style_range(0, 5, 7, inverse);

        let clusters = segment_row(&grid, 0);

        assert_eq!(clusters.len(), 3);
        assert_eq!(clusters[0].text, "AA");
        assert_eq!(clusters[0].col, 0);
        assert_eq!(clusters[1].text, "BBB");
        assert!(clusters[1].style.bold);
        assert_eq!(clusters[2].text, "CC");
        assert!(clusters[2].style.inverse);
    }

    #[test]
    fn segment_filters_whitespace() {
        let mut grid = SimpleGrid::from_text(&["[OK]     [Cancel]"], 20);
        let inverse = CellStyle::new().with_inverse(true);

        grid.style_range(0, 0, 4, inverse);
        grid.style_range(0, 9, 17, inverse);

        let clusters = segment(&grid);

        assert!(clusters.iter().all(|c| !c.is_whitespace_only()));
        let texts: Vec<&str> = clusters.iter().map(|c| c.text.as_str()).collect();
        assert!(texts.contains(&"[OK]"));
        assert!(texts.contains(&"[Cancel]"));
    }

    // ========================================================================
    // Unicode Width Tests
    // ========================================================================

    #[test]
    fn cluster_width_cjk() {
        // CJK characters should have width 2 each
        let cluster = Cluster::new(0, 0, "你好".to_string(), CellStyle::default());
        assert_eq!(cluster.width, 4); // 2 + 2 = 4
    }

    #[test]
    fn cluster_width_ascii() {
        // ASCII characters should have width 1 each
        let cluster = Cluster::new(0, 0, "Hello".to_string(), CellStyle::default());
        assert_eq!(cluster.width, 5);
    }

    #[test]
    fn cluster_width_mixed() {
        // Mixed ASCII and CJK
        let cluster = Cluster::new(0, 0, "Hi你好".to_string(), CellStyle::default());
        // H=1 + i=1 + 你=2 + 好=2 = 6
        assert_eq!(cluster.width, 6);
    }

    #[test]
    fn segment_wide_chars_skip_continuations() {
        let mut grid = SimpleGrid::from_text(&["日本 [OK]"], 12);
        grid.style_range(0, 0, 4, CellStyle::new().with_bold(true));
        let clusters = segment_grid(&grid);
        assert_eq!(clusters[0].text, "日本");
        assert_eq!(clusters[0].col, 0);
        assert_eq!(clusters[0].width, 4);
        assert_eq!(clusters[1].text, " [OK]   ");
        assert_eq!(clusters[1].col, 4);
        assert_eq!(clusters[1].width, 8);
    }

    #[test]
    fn segment_keeps_combining_marks() {
        let grid = SimpleGrid::from_text(&["e\u{301}z"], 3);
        let clusters = segment_grid(&grid);
        assert_eq!(clusters[0].text, "e\u{301}z ");
        assert_eq!(clusters[0].width, 3);
    }

    #[test]
    fn display_width_sums_char_widths() {
        assert_eq!(display_width("日本"), 4);
        assert_eq!(display_width("e\u{301}"), 1);
        assert_eq!(display_width("abc"), 3);
    }
}
