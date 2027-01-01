//! What a pane of rows holds, and what a key does to it (`docs/pane-types.md`, sections 5 and 9.1).
//!
//! A type gives [`Piece`]s, and a [`Board`] keeps them with the places in their lists. It is a value
//! that whatever runs the type's code owns, and it knows nothing of a daemon, a terminal, a thread
//! or a language. A handler that fails is undone by putting back a copy.
//!
//! One handler goes like this, whoever runs the code:
//!
//! 1. The handler runs, or [`Board::input`] moves a list or edits an input. Either may set fields.
//! 2. The type draws, and [`Board::set_pieces`] takes what it gives.
//! 3. [`Board::settle`] moves each list to the item its field names, or sets the field. When that
//!    changed a field, this starts again at 2.
//! 4. The type makes a row for each item in [`Board::wanted`], and [`Board::frame`] puts them
//!    together for the daemon to show. [`Frame::laid_out`] fits them to the pane.

mod bindings;
mod board;
mod files;
mod frame;
mod layout;
mod memory;
mod piece;
mod row;
mod source;
mod text;

pub use bindings::{Bindings, Bound, with_shift};
pub use board::{Board, Dropped, Outcome, RowsInput, Wanted, check_command};
pub use files::{EntryName, Search, line_text};
pub use frame::{Cursor, Frame, FrameRow, Height, Listed, Part, Size, check_frame_bytes};
pub use layout::{Clusters, Laid, LaidRow, Placed, Under, one_cell_each, wrapped};
pub use memory::{Kept, ListOf, MemoryList, Room};
pub use piece::{Align, Column, Cut, Input, List, Piece};
pub use row::{Color, NamedColor, Row, Span, Style};
pub use source::{Asked, At, From, Item, Key, ListSource, Made, Page, Paged, Shown, State, Ticket};

/// A pane's fields, by name.
pub type JsonMap = serde_json::Map<String, serde_json::Value>;
