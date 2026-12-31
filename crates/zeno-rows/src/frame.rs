//! What a pane of rows shows.

use crate::row::Row;
use crate::source::Key;

/// A pane's grid, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// Every row of a pane from the top, each as long as it wants to be. Whoever draws them cuts them
/// to the pane, so a pane that changes its size can show them again at once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub rows: Vec<FrameRow>,
    /// Where text goes in, while an input has the keys.
    pub cursor: Option<Cursor>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameRow {
    pub row: Row,
    /// The row is of its list's selected item, and is highlighted across the pane.
    pub selected: bool,
    /// The list it is of, and the item.
    pub item: Option<(String, Key)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Which of the frame's rows, from 0.
    pub row: usize,
    /// How many bytes of the text of that row's spans come before it.
    pub at_byte: usize,
}

impl From<Row> for FrameRow {
    fn from(row: Row) -> FrameRow {
        FrameRow { row, ..FrameRow::default() }
    }
}

impl From<Vec<Row>> for Frame {
    fn from(rows: Vec<Row>) -> Frame {
        Frame { rows: rows.into_iter().map(FrameRow::from).collect(), cursor: None }
    }
}
