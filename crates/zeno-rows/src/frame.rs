//! What a pane of rows shows, before it is cut to the pane's size ([`Frame::laid_out`]).

use std::sync::Arc;

use zeno_core::file_ref::FileRef;

use crate::board::Dropped;
use crate::layout::Under;
use crate::piece::Column;
use crate::row::Row;
use crate::source::{Key, ListSource};

/// A pane's grid, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// The most that the rows of one frame may take. Zeno copies the same text for every row that shows
/// it, so a type could fill the memory of all panes with little of its own.
const MOST_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Says so when a frame that takes this much is too large.
pub fn check_frame_bytes(frame_bytes: usize) -> Result<(), String> {
    if frame_bytes > MOST_FRAME_BYTES {
        let mib = MOST_FRAME_BYTES / 1024 / 1024;
        return Err(format!("the rows on screen take more than {mib} MiB"));
    }
    Ok(())
}

/// Every part of a pane from the top. It holds enough to be laid out at another size at once,
/// before the type has drawn for that size. Only the text of a field is missing from a part that had
/// no row on the screen.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub parts: Vec<Part>,
    /// Where text goes in, while something takes it.
    pub cursor: Option<Cursor>,
}

/// What one piece shows.
#[derive(Debug, Clone, Default)]
pub struct Part {
    /// The id of the piece, when it can have the keys.
    pub id: Option<String>,
    pub height: Height,
    pub rows: Vec<FrameRow>,
    /// Set for a list.
    pub listed: Option<Listed>,
    /// What a list says below its items, on as many rows as it needs up to half of them.
    pub said: Option<Row>,
    /// The row of a list's filter, which is its last and shows however many others there are.
    pub filter: Option<Row>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Height {
    #[default]
    One,
    Rows(u16),
    /// What the others leave, shared by all that say so.
    Share,
}

/// How a list's rows are laid out, and where they come from.
#[derive(Debug, Clone)]
pub struct Listed {
    pub source: Arc<dyn ListSource>,
    pub wrap: bool,
    pub columns: Arc<[Column]>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameRow {
    pub row: Row,
    /// The row is of its list's selected item, and is highlighted across the pane.
    pub selected: bool,
    /// The item it is of.
    pub item: Option<Key>,
}

/// A place in the text of a row, which is the first of its part or that of its filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Which of the frame's parts, from 0.
    pub part: usize,
    pub in_filter: bool,
    /// How many bytes of the text of that row's spans come before it.
    pub at_byte: usize,
    /// How many of those stay when the text is too long for the pane and scrolls under them.
    pub prompt_bytes: usize,
}

impl Frame {
    /// `files` dropped on what is at a cell. None when the list has lost the item there since it was
    /// drawn.
    pub fn dropped(&self, files: Vec<FileRef>, under: Option<Under>) -> Option<Dropped> {
        let nowhere = Dropped { files, list: None, item: None };
        let Some(Under { piece, item: key, .. }) = under else { return Some(nowhere) };
        let part = self.parts.iter().find(|part| part.id.as_ref() == Some(&piece));
        let Some(listed) = part.and_then(|part| part.listed.as_ref()) else { return Some(nowhere) };
        let item = match key {
            Some(key) => {
                let shown = listed.source.shown();
                Some(shown.page.items.iter().find(|item| item.key() == key)?.clone())
            }
            None => None,
        };
        Some(Dropped { list: Some(piece), item, ..nowhere })
    }
}

impl From<Row> for FrameRow {
    fn from(row: Row) -> FrameRow {
        FrameRow { row, ..FrameRow::default() }
    }
}

impl From<Row> for Part {
    fn from(row: Row) -> Part {
        Part { rows: vec![row.into()], ..Part::default() }
    }
}

impl From<Vec<Row>> for Frame {
    fn from(rows: Vec<Row>) -> Frame {
        Frame { parts: rows.into_iter().map(Part::from).collect(), cursor: None }
    }
}

/// How many of a pane's rows each of these gets. The ones at the bottom get none when there is no
/// room.
pub(crate) fn shared_out(heights: impl Iterator<Item = Height> + Clone, rows: u16) -> Vec<usize> {
    let fixed = |height| match height {
        Height::One => Some(1),
        Height::Rows(rows) => Some(usize::from(rows)),
        Height::Share => None,
    };
    let mut left = usize::from(rows);
    let taken: usize = heights.clone().filter_map(fixed).sum();
    let sharing = heights.clone().filter(|height| *height == Height::Share).count();
    let to_share = left.saturating_sub(taken);
    let mut shared = 0;
    let given = heights.map(|height| {
        let wants = fixed(height).unwrap_or_else(|| {
            shared += 1;
            to_share / sharing + usize::from(shared <= to_share % sharing)
        });
        let gets = wants.min(left);
        left -= gets;
        gets
    });
    given.collect()
}
