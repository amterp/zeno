//! What a pane type says about itself (`docs/pane-types.md`, sections 3 and 4).

use serde_json::Value as Json;
use zeno_core::pane_type::Content;
use zeno_core::plugin_action::ActionRunOn;

use crate::command::Param;

/// Everything about a type but its code, so that it can be read while the code is stopped, broken
/// or in another language.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub content: Content,
    /// Where a pane of the type opens when nobody names a machine. [`ActionRunOn::Pane`] is where
    /// the files it is made with are.
    pub run_on: ActionRunOn,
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

/// The most that the value of one event, or the result of one call, may take as JSON.
pub const MESSAGE_MAX_BYTES: usize = 64 * 1024;

/// Refuses a `value` that cannot be an event's or a result. `what` names it.
pub fn check_message(what: &str, value: &Json) -> Result<(), String> {
    zeno_api::Value::try_from(value).map_err(|why| format!("{what} cannot be sent: {why}."))?;
    let size_bytes = value.to_string().len();
    if size_bytes <= MESSAGE_MAX_BYTES {
        return Ok(());
    }
    Err(format!(
        "{what} is {size_bytes} bytes as JSON, and the most is {MESSAGE_MAX_BYTES}. Send a file or \
         an id in its place, and let whoever wants the rest read it."
    ))
}

impl Declaration {
    /// A type that only picks what its panes hold.
    pub fn plain(content: Content) -> Declaration {
        Declaration {
            content,
            run_on: ActionRunOn::Pane,
            args: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            events: Vec::new(),
            keys: Vec::new(),
        }
    }
}
