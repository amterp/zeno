//! What a pane type says about itself (`docs/pane-types.md`, sections 3 and 4).

use zeno_core::pane_type::Content;

use crate::command::Param;

/// Everything about a type but its code, so that it can be read while the code is stopped, broken
/// or in another language.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub content: Content,
    /// What a pane of the type is made with.
    pub args: Vec<Param>,
    /// The data the type makes public and Zeno saves. A list is a [`Param::repeatable`] of what it
    /// holds, and a field that may be nil is not [`Param::required`].
    pub fields: Vec<Param>,
    pub methods: Vec<Method>,
    pub events: Vec<Event>,
    /// The chords the type takes, as a keymap writes them.
    pub keys: Vec<String>,
}

/// What another pane can call.
#[derive(Clone, Debug, PartialEq)]
pub struct Method {
    pub name: String,
    pub args: Vec<Param>,
}

/// What another pane can wait for.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub name: String,
    pub fields: Vec<Param>,
}

impl Declaration {
    /// A type that only picks what its panes hold.
    pub fn plain(content: Content) -> Declaration {
        Declaration {
            content,
            args: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            events: Vec::new(),
            keys: Vec::new(),
        }
    }
}
