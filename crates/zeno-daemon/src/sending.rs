//! Typing text, keys and Return into any pane that takes them, as `zeno pane send` does with no
//! window open. The API's `pane.send` and the verb `send` both type through here, so the two cannot
//! come to differ.
//!
//! It has two steps. [`begin`] checks the pane and types, and returns at once. [`Typed::finish`]
//! reads the pane back, or hears from the type of a pane that holds rows, which can take seconds.

use zeno_api as api;
use zeno_core::pane_text::{self, Readback, Unconfirmed};
use zeno_daemon_proto::{self as proto, pane_request};
use zeno_verbs::GuardWord;

use crate::pane::OnGrid;
use crate::rows_input::{NotDone, Sent};
use crate::session::{Reply, Shared};

/// Why a send typed nothing. Each sentence says so to a person.
#[derive(Debug)]
pub(crate) enum Unsent {
    NoPane(String),
    /// Nothing to type, a key that does not read, or a pane with no terminal.
    Invalid(String),
    /// A line is longer than the terminal takes. `force` sends it anyway.
    LineTooLong(String),
    /// The prompt of the pane's agent holds a draft. `append` adds to it.
    PromptHeld(String),
    /// The caller's last check before typing failed.
    Guard(GuardWord),
    /// The caller's deadline passed first.
    Late,
    Cannot(String),
}

/// A send handed to its pane.
#[derive(Debug)]
pub(crate) enum Typed {
    ToProgram {
        pane: String,
        text: String,
        readback: Readback,
        /// What the pane showed before it, for a send that is read back.
        before: Option<String>,
    },
    /// The type of a pane that holds rows says what became of it.
    ToType(Sent),
}

/// Types `asked`, or says why nothing was typed. `still_allowed` runs last, once the pane has
/// been read and just before anything is typed.
pub(crate) fn begin(
    shared: &Shared,
    asked: &api::SendToPane,
    still_allowed: impl FnOnce() -> Result<(), Unsent>,
) -> Result<Typed, Unsent> {
    let pane = asked.pane.as_str();
    if asked.text.is_empty() && asked.keys.is_empty() && !asked.enter {
        let why = "a send needs text, keys or Return; nothing was sent";
        return Err(Unsent::Invalid(why.to_string()));
    }
    let send = proto::input_event::Send {
        text: asked.text.clone(),
        keys: asked.keys.clone(),
        enter: asked.enter,
    };
    let input = crate::input::sent_input(&send)
        .map_err(|refusal| Unsent::Invalid(format!("nothing was sent: {refusal}")))?;
    let shown = shared.lock().on_grid(pane).map_err(|refused| no_terminal(&refused))?;
    let io = match shown {
        OnGrid::Program(io) => io,
        OnGrid::Rows { view, .. } => {
            still_allowed()?;
            let queued = crate::input::send_to_type(shared, pane, &view, send);
            return queued.map(Typed::ToType).map_err(Unsent::Cannot);
        }
    };
    let readback = Readback::for_send(asked.confirm, asked.keys.len(), asked.enter);
    let before = pane_text::before_sending(
        pane,
        &asked.text,
        asked.append,
        readback,
        || prompt(shared, pane),
        |rows| read(shared, pane, rows),
    )
    .map_err(Unsent::PromptHeld)?;
    if !asked.force {
        crate::input::check_canonical_send(pane, &io, &asked.text).map_err(|why| {
            Unsent::LineTooLong(format!("{why} Set `force` to send without checking."))
        })?;
    }
    still_allowed()?;
    // Reading the prompt takes a while, and the writer of a closed pane drops what it is given.
    if io.is_closed() {
        return Err(Unsent::NoPane(format!("pane {pane} closed; nothing was sent")));
    }
    crate::input::typed_into(shared, pane, &io, input).map_err(Unsent::Cannot)?;
    Ok(Typed::ToProgram { pane: pane.to_string(), text: asked.text.clone(), readback, before })
}

impl Typed {
    /// Whether [`Self::finish`] waits on the pane.
    pub(crate) fn is_waited_for(&self) -> bool {
        !matches!(self, Typed::ToProgram { before: None, .. })
    }

    /// Whether a send that [`Self::finish`] calls refused did nothing at all, rather than being
    /// typed at a program that may still read it.
    pub(crate) fn refused_did_nothing(&self) -> bool {
        matches!(self, Typed::ToType(_))
    }

    /// Waits for the pane to take the send, when it has keys, asked to be confirmed, or went to a
    /// pane that holds rows.
    pub(crate) fn finish(&self, shared: &Shared) -> Result<(), Unconfirmed> {
        match self {
            Typed::ToProgram { before: None, .. } => Ok(()),
            Typed::ToProgram { pane, text, readback, before: Some(before) } => {
                pane_text::after_sending(
                    *readback,
                    pane,
                    text,
                    before,
                    |rows| read(shared, pane, rows),
                    || prompt(shared, pane),
                )
            }
            Typed::ToType(sent) => sent.wait().map_err(|why| match why {
                NotDone::Refused(why) => Unconfirmed::Refused(why),
                NotDone::Queued(why) => Unconfirmed::Unknown(why),
            }),
        }
    }
}

fn no_terminal(refused: &Reply) -> Unsent {
    let why = format!("{}; nothing was sent", refused.reason);
    match refused.outcome {
        proto::Outcome::NotThere => Unsent::NoPane(why),
        _ => Unsent::Invalid(why),
    }
}

fn page(shared: &Shared, read: &pane_request::Read) -> Option<proto::PaneText> {
    let reading = shared.lock().reading(read).ok()?;
    reading.page()
}

fn prompt(shared: &Shared, pane: &str) -> Option<String> {
    let read =
        pane_request::Read { pane: pane.to_string(), last: 1, prompt: true, ..Default::default() };
    page(shared, &read)?.prompt
}

/// The pane's last `rows` rows, or as many as a page holds for zero, as the CLI reads them.
fn read(shared: &Shared, pane: &str, rows: u32) -> Result<String, String> {
    let last = if rows == 0 { u32::MAX } else { rows };
    let read = pane_request::Read { pane: pane.to_string(), last, ..Default::default() };
    let text = page(shared, &read).ok_or_else(|| format!("pane {pane} closed"))?.text;
    Ok(pane_text::PaneText { text, ..Default::default() }.tail(rows).text)
}
