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

#[cfg(test)]
mod tests {
    use super::*;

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
