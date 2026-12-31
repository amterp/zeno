//! What a type stacks in its pane, from top to bottom.

use std::sync::Arc;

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
    /// Holds the text that an item must have in it.
    pub filter: Option<String>,
    /// Holds the key of the first item on screen.
    pub top: Option<String>,
    /// While it is true the list stays at its end.
    pub follow: Option<String>,
    /// How many rows it takes. Lists without one share what is left.
    pub height: Option<u16>,
    /// Shown when there is no item.
    pub empty: Option<String>,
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
}
