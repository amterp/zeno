//! What a type stacks in its pane, from top to bottom.

use std::sync::Arc;

use crate::frame::Height;
use crate::row::{Row, Span};
use crate::source::ListSource;

#[derive(Debug, Clone)]
pub enum Piece {
    Line(Row),
    Input(Input),
    List(List),
}

/// One line of text that can be edited, kept in a field.
#[derive(Debug, Clone, Default)]
pub struct Input {
    pub id: String,
    /// The name of a `string` field.
    pub field: String,
    pub prompt: Vec<Span>,
}

/// Rows made from the items of a source. `selected`, `filter`, `top` and `follow` are names of
/// fields.
#[derive(Debug, Clone)]
pub struct List {
    pub id: String,
    pub source: Arc<dyn ListSource>,
    /// Holds the key of the selected item. Without it the list only scrolls.
    pub selected: Option<String>,
    /// Holds the text that an item must have in it, which `/` edits.
    pub filter: Option<String>,
    /// Holds the key of the first item on screen.
    pub top: Option<String>,
    /// While it is true the list stays at its end.
    pub follow: Option<String>,
    /// How many rows it takes. Lists without one share what is left.
    pub height: Option<u16>,
    /// Whether a row too long for the pane goes on below. Otherwise it is cut.
    pub wrap: bool,
    /// Lines the rows up, a span to a column. Such rows do not wrap.
    pub columns: Arc<[Column]>,
    /// Shown when there is no item.
    pub empty: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Column {
    /// In cells. Columns without one share what the others leave.
    pub width: Option<u16>,
    /// The fewest cells that one without a width makes do with.
    pub min: u16,
    /// Leaves when another gets less than its `min`, the lowest number first.
    pub drop: Option<u16>,
    pub align: Align,
    pub cut: Cut,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Right,
}

/// Where text too long for its column or its row loses some.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cut {
    #[default]
    End,
    /// For a path, whose end says more.
    Start,
}

impl List {
    pub fn new(id: impl Into<String>, source: Arc<dyn ListSource>) -> List {
        List {
            id: id.into(),
            source,
            selected: None,
            filter: None,
            top: None,
            follow: None,
            height: None,
            wrap: false,
            columns: Arc::default(),
            empty: None,
        }
    }
}

impl Piece {
    /// The id of a piece that can have the keys.
    pub fn id(&self) -> Option<&str> {
        match self {
            Piece::Line(_) => None,
            Piece::Input(input) => Some(&input.id),
            Piece::List(list) => Some(&list.id),
        }
    }

    /// The id of a list that asks for both columns and wrapping.
    pub(crate) fn wraps_columns(&self) -> Option<&str> {
        match self {
            Piece::List(list) if list.wrap && !list.columns.is_empty() => Some(&list.id),
            _ => None,
        }
    }

    pub(crate) fn height(&self) -> Height {
        match self {
            Piece::Line(_) | Piece::Input(_) => Height::One,
            Piece::List(list) => list.height.map_or(Height::Share, Height::Rows),
        }
    }
}
