//! The rule that wraps text between graphemes, as a terminal wraps it.

use ratatui::layout::Position;

/// Where the next grapheme goes when text wraps between graphemes onto rows of a fixed width.
///
/// A grapheme goes on the current row if it fits there, and otherwise starts the next row. A
/// grapheme that is too wide for any row takes a row of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapCursor {
    width: u16,
    at: Position,
}

impl WrapCursor {
    pub const fn new(width: u16) -> Self {
        Self {
            width,
            at: Position::new(0, 0),
        }
    }

    /// Places a grapheme that takes up `columns` and returns the position of its first column.
    pub const fn place(&mut self, columns: u16) -> Position {
        if self.at.x > 0 && self.at.x.saturating_add(columns) > self.width {
            self.next_row();
        }
        let placed = self.at;
        self.at.x = self.at.x.saturating_add(columns);
        placed
    }

    /// Moves to the start of the next row.
    pub const fn next_row(&mut self) {
        self.at = Position::new(0, self.at.y.saturating_add(1));
    }

    /// The row that the next grapheme goes on, unless it breaks to the next row.
    pub const fn row(self) -> u16 {
        self.at.y
    }

    /// The columns that the current row has taken up.
    pub const fn used(self) -> u16 {
        self.at.x
    }
}
