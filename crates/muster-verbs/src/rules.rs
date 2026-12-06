/// The rules of section 4.4 that the code here decides, each as the switch the model gives it
/// (`docs/models/verbs_rules.qnt`). A daemon runs [`Rules::DESIGN`]. A test turns one off to show
/// which property fails without it.
///
/// The model has three more switches, for rules that are not decided here: both daemons writing
/// a record before the step it covers, and `expect` checked again before a write. The tests of
/// this crate turn those off in their own stand-in for a disk and a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // One switch for each rule of the model, by its name there.
pub struct Rules {
    /// A cancel for a try that was sent is decided by the daemon that acts.
    pub cancel_waits: bool,
    /// The daemon that was asked ends a try by itself only while it is owed no answer under the
    /// use.
    pub owed_rule: bool,
    /// A try carries a number, and a lower number does nothing.
    pub try_numbers: bool,
    /// The record keeps an ending that did nothing, with its number.
    pub keep_nothing: bool,
    /// The record keeps every ending after which the use acted or may have.
    pub keep_sticky: bool,
    /// While an answer is owed, no try gets a deadline more than 24 hours past the first owed
    /// try's, so nothing is sent under a use by the time the daemon that acts forgets it.
    pub retire_first: bool,
    /// A try that would start work more than 12 hours after its deadline starts none.
    pub late_does_nothing: bool,
}

impl Rules {
    pub const DESIGN: Rules = Rules {
        cancel_waits: true,
        owed_rule: true,
        try_numbers: true,
        keep_nothing: true,
        keep_sticky: true,
        retire_first: true,
        late_does_nothing: true,
    };
}

impl Default for Rules {
    fn default() -> Rules {
        Rules::DESIGN
    }
}
