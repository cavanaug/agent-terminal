//! Screen grid abstraction for element detection segmentation.
//!
//! Defines the `ScreenGrid` trait for uniform access to terminal screen content.

use crate::elements::style::CellStyle;

/// A single terminal cell with its grapheme text and visual style.
///
/// `text` holds the full grapheme drawn in the cell, including any combining
/// marks (`"e\u{301}"`). Empty cells hold a single space. The right half of a
/// double-width character is a *continuation* cell with empty `text`; it
/// carries no content of its own and is skipped by renderers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenCell {
    /// Grapheme text of this cell (`" "` for blank, `""` for a wide continuation).
    pub text: String,
    /// Visual style attributes.
    pub style: CellStyle,
}

impl ScreenCell {
    /// Create a new screen cell.
    #[must_use]
    pub fn new(text: impl Into<String>, style: CellStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }

    /// Create the continuation cell for the right half of a wide character.
    #[must_use]
    pub fn continuation(style: CellStyle) -> Self {
        Self {
            text: String::new(),
            style,
        }
    }

    /// True for the right half of a double-width character.
    #[must_use]
    pub fn is_wide_continuation(&self) -> bool {
        self.text.is_empty()
    }
}

/// Trait for accessing terminal screen content.
///
/// This abstraction allows element detection to work with any terminal backend.
/// Uses 0-based coordinates matching the cursor API convention.
pub trait ScreenGrid {
    /// Number of rows in the grid.
    fn rows(&self) -> u16;

    /// Number of columns in the grid.
    fn cols(&self) -> u16;

    /// Get cell at the given position. Returns `None` if out of bounds.
    fn cell(&self, row: u16, col: u16) -> Option<ScreenCell>;
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// A simple in-memory grid for testing.
    #[derive(Debug, Clone)]
    pub struct SimpleGrid {
        cells: Vec<ScreenCell>,
        rows: u16,
        cols: u16,
    }

    impl SimpleGrid {
        /// Create a new grid filled with empty cells.
        #[must_use]
        pub fn new(rows: u16, cols: u16) -> Self {
            let cell_count = rows as usize * cols as usize;
            Self {
                cells: vec![ScreenCell::new(" ", CellStyle::default()); cell_count],
                rows,
                cols,
            }
        }

        /// Create a grid from text lines.
        ///
        /// Mimics a terminal: double-width characters occupy two cells (the
        /// second is a continuation) and zero-width characters combine with
        /// the previous cell.
        #[must_use]
        pub fn from_text(lines: &[&str], cols: u16) -> Self {
            use unicode_width::UnicodeWidthChar;

            let rows = lines.len() as u16;
            let mut grid = Self::new(rows, cols);

            for (row_idx, line) in lines.iter().enumerate() {
                let row = row_idx as u16;
                let mut col: u16 = 0;
                for ch in line.chars() {
                    let width = ch.width().unwrap_or(0) as u16;
                    if width == 0 {
                        if col > 0 {
                            if let Some(idx) = grid.index(row, col - 1) {
                                grid.cells[idx].text.push(ch);
                            }
                        }
                        continue;
                    }
                    if col + width > cols {
                        break;
                    }
                    if let Some(idx) = grid.index(row, col) {
                        grid.cells[idx] = ScreenCell::new(ch.to_string(), CellStyle::default());
                    }
                    if width == 2 {
                        if let Some(idx) = grid.index(row, col + 1) {
                            grid.cells[idx] = ScreenCell::continuation(CellStyle::default());
                        }
                    }
                    col += width;
                }
            }

            grid
        }

        /// Apply a style to a range of cells in a row.
        pub fn style_range(&mut self, row: u16, start_col: u16, end_col: u16, style: CellStyle) {
            for col in start_col..end_col {
                if let Some(idx) = self.index(row, col) {
                    self.cells[idx].style = style;
                }
            }
        }

        fn index(&self, row: u16, col: u16) -> Option<usize> {
            if row < self.rows && col < self.cols {
                Some(row as usize * self.cols as usize + col as usize)
            } else {
                None
            }
        }
    }

    impl ScreenGrid for SimpleGrid {
        fn rows(&self) -> u16 {
            self.rows
        }

        fn cols(&self) -> u16 {
            self.cols
        }

        fn cell(&self, row: u16, col: u16) -> Option<ScreenCell> {
            self.index(row, col).map(|i| self.cells[i].clone())
        }
    }
}

// Re-export for tests in other modules
#[cfg(test)]
pub(crate) use test_support::SimpleGrid;

/// Where literal text was found on screen (0-based, display columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextMatch {
    pub row: u16,
    pub col: u16,
    /// Width in display columns.
    pub width: u16,
}

impl TextMatch {
    /// The cell at the middle of the match (`col + width / 2`).
    pub fn center(&self) -> (u16, u16) {
        (self.row, self.col + self.width / 2)
    }
}

/// Find the `nth` (1-based) occurrence of `needle` on the grid, in reading
/// order. Occurrences do not overlap and never span rows; columns are display
/// columns (wide characters count two).
pub fn find_text<G: ScreenGrid + ?Sized>(grid: &G, needle: &str, nth: usize) -> Option<TextMatch> {
    if needle.is_empty() || nth == 0 {
        return None;
    }
    let mut seen = 0;
    for row in 0..grid.rows() {
        // Row text plus, per cell, (byte offset, column, width).
        let mut text = String::new();
        let mut cells: Vec<(usize, u16, u16)> = Vec::new();
        for col in 0..grid.cols() {
            let Some(cell) = grid.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                if let Some(last) = cells.last_mut() {
                    last.2 += 1;
                }
                continue;
            }
            cells.push((text.len(), col, 1));
            text.push_str(&cell.text);
        }
        let cell_at = |byte: usize| cells.iter().rposition(|c| c.0 <= byte);
        for (start, matched) in text.match_indices(needle) {
            seen += 1;
            if seen < nth {
                continue;
            }
            let first = cell_at(start)?;
            let last = cell_at(start + matched.len() - 1)?;
            let col = cells[first].1;
            let end = cells[last].1 + cells[last].2;
            return Some(TextMatch {
                row,
                col,
                width: end - col,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_text_counts_occurrences_in_reading_order() {
        let grid = SimpleGrid::from_text(&["  [OK] [OK]", "[OK]"], 12);
        let m = |n| find_text(&grid, "[OK]", n);
        assert_eq!(
            m(1),
            Some(TextMatch {
                row: 0,
                col: 2,
                width: 4
            })
        );
        assert_eq!(m(2).unwrap().col, 7);
        assert_eq!(m(3).unwrap().row, 1);
        assert_eq!(m(4), None);
        assert_eq!(m(0), None);
        assert_eq!(m(1).unwrap().center(), (0, 4));
        assert_eq!(find_text(&grid, "", 1), None);
        assert_eq!(find_text(&grid, "missing", 1), None);
    }

    #[test]
    fn find_text_uses_display_columns() {
        let grid = SimpleGrid::from_text(&["日本 OK"], 10);
        assert_eq!(
            find_text(&grid, "OK", 1),
            Some(TextMatch {
                row: 0,
                col: 5,
                width: 2
            })
        );
        assert_eq!(
            find_text(&grid, "本", 1),
            Some(TextMatch {
                row: 0,
                col: 2,
                width: 2
            })
        );
    }

    #[test]
    fn screen_cell_creation() {
        let cell = ScreenCell::new("A", CellStyle::default());
        assert_eq!(cell.text, "A");
        assert!(!cell.is_wide_continuation());
        assert!(ScreenCell::continuation(CellStyle::default()).is_wide_continuation());
    }

    #[test]
    fn simple_grid_from_text() {
        let grid = SimpleGrid::from_text(&["Hello", "World"], 10);
        assert_eq!(grid.rows(), 2);
        assert_eq!(grid.cols(), 10);
        assert_eq!(grid.cell(0, 0).unwrap().text, "H");
        assert_eq!(grid.cell(1, 0).unwrap().text, "W");
    }

    #[test]
    fn simple_grid_wide_and_combining() {
        let grid = SimpleGrid::from_text(&["日e\u{301}"], 5);
        assert_eq!(grid.cell(0, 0).unwrap().text, "日");
        assert!(grid.cell(0, 1).unwrap().is_wide_continuation());
        assert_eq!(grid.cell(0, 2).unwrap().text, "e\u{301}");
        assert_eq!(grid.cell(0, 3).unwrap().text, " ");
    }

    #[test]
    fn simple_grid_style_range() {
        let mut grid = SimpleGrid::from_text(&["[OK]"], 10);
        let inverse = CellStyle::new().with_inverse(true);

        grid.style_range(0, 0, 4, inverse);

        assert!(grid.cell(0, 0).unwrap().style.inverse);
        assert!(grid.cell(0, 3).unwrap().style.inverse);
        assert!(!grid.cell(0, 4).unwrap().style.inverse);
    }
}
