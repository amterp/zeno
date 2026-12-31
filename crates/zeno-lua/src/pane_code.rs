//! What a daemon and the code of a pane's type tell each other (`docs/pane-types.md`, section 14).
//!
//! The daemon tells the code what happened and never waits for it. The code answers when it likes,
//! from its own thread, with what the pane should now hold.

use std::fmt::Debug;

use zeno_rows::{Frame, Size};

use crate::host::{Json, JsonMap};

/// The code running for one pane.
pub trait Behavior: Debug + Send + Sync {
    /// Queues what happened for the code to act on. Never waits, for the code or for anything
    /// else: it is called with the session's lock held. Calls arrive in the order things happened.
    fn tell(&self, told: Told);
}

/// How the code reaches its pane. Each says false when the pane has closed, or its code was started
/// again or stopped since, and nothing was applied.
pub trait Sink: Send + Sync {
    /// Applies `update` whole.
    fn update(&self, update: Update) -> bool;

    /// Says in the pane that the code went wrong, until the code next gives rows, or in a pane that
    /// holds none until it is started again. The rows and the fields stay as they were.
    fn failed(&self, why: String) -> bool;
}

/// What the code of a type is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Told {
    /// First, at every start: the arguments the pane was made with and the fields as last saved,
    /// which are empty in a new pane.
    Open { args: JsonMap, fields: JsonMap, focus: Option<String>, size: Option<Size> },
    /// The pane's grid has a new size, and its last rows are already laid out in it.
    Resized(Size),
    /// A key the type declares was pressed in the pane, or repeated. Spelled as declared, by a
    /// declaration that a reload may have replaced since.
    Key { chord: String },
    /// A method of the type is to run, and its arguments have been checked. The code answers in
    /// an [`Answer`] with this id.
    Call { id: u64, call: Call },
    /// Somebody asked for this call to be canceled. A caller that only stops waiting for its
    /// answer does not ask. The call still needs an answer.
    CancelCall { id: u64 },
    /// Nothing the code sends from here on is used. The pane is closing, or this daemon is handing
    /// it over.
    Closing,
}

/// One call of a method of a pane's type.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: String,
    pub args: JsonMap,
    /// The pane it was called from.
    pub caller: Option<String>,
    /// The panes whose methods led to this call, the first one first. When this method calls
    /// another pane it passes them on with its own pane added, so that panes that would call each
    /// other for ever are stopped.
    pub through: Vec<String>,
}

/// What the code answers a call with.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The id [`Told::Call`] gave it.
    pub id: u64,
    pub end: CallEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallEnd {
    /// The method returned this.
    Done(Json),
    /// The method says that nothing happened, and why.
    Refused(String),
    /// Part of what the method does may have happened, and why nobody knows.
    Unknown(String),
}

/// Something that happened in the pane, for whoever waits for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Emitted {
    pub name: String,
    pub value: JsonMap,
}

/// What the code changes in its pane, all of it at once. What is left out stays as it was.
#[derive(Debug, Clone, Default)]
pub struct Update {
    /// Every field, replacing the ones there were.
    pub fields: Option<JsonMap>,
    /// The piece that has the keys.
    pub focus: Option<String>,
    /// Everything the pane shows. Ignored in a pane that holds no rows.
    pub frame: Option<Frame>,
    pub title: Option<String>,
    /// What happened, in order. Whoever hears of one reads the fields as this update leaves them.
    pub events: Vec<Emitted>,
    /// The calls that ended. A caller likewise reads the fields as this update leaves them.
    pub answers: Vec<Answer>,
    /// What the type tells the person, until the next key.
    pub notice: Option<String>,
}
