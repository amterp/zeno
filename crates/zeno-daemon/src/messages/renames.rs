//! A pane's name typed into its agent's session (MIP-5, section 10; Fencil:
//! harness-session-prompt-commands): the line the agent's
//! manifest gives in `[session] rename`, typed as [`super::typist`] types any line.
//!
//! A rename is taken once the prompt is empty again, or once the harness reports the name, which
//! lets go of it unseen. One given up is not typed again until the pane is renamed.

use std::collections::HashSet;

use zeno_core::diagnostics::log;
use zeno_core::fields;

use super::doorbell::Moving;
use super::presence::{Panes, Rename as Requested, Seen};
use super::typist::{self, Dispatched, Line};
use crate::clock::Moment;
use crate::session::{Session, Shared};

/// A rename typed and not yet seen taken, by pane, with the name it gives.
pub(crate) type Typing = typist::Typing<Requested>;

struct Rename;

impl Line for Rename {
    type What = Requested;
    const NOUN: &'static str = "rename";
    const TYPED: &'static str = "session.name.typed";
    const TAKEN_AT_WORK: bool = false;
    const SENT_LATE: bool = true;

    fn wanted(seen: &Seen) -> Option<(Requested, &str)> {
        seen.rename.as_ref().map(|rename| (rename.clone(), rename.line.as_str()))
    }

    /// Nothing more to type once the harness has said the name.
    fn still_wanted(seen: &Seen, typed: &Requested) -> bool {
        seen.rename
            .as_ref()
            .is_some_and(|rename| rename.context_generation == typed.context_generation)
    }

    fn dispatch(
        shared: &Shared,
        pane: &str,
        rename: &Requested,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        let session = shared.lock();
        if !same_context(&session, pane, rename) {
            return Dispatched::NotWanted;
        }
        Dispatched::typed_if(type_it())
    }

    fn press(shared: &Shared, pane: &str, rename: &Requested) -> bool {
        same_context(&shared.lock(), pane, rename)
    }

    fn taken(shared: &Shared, pane: &str, rename: &Requested) {
        if record_typed(shared, pane, rename) {
            shared.lock().session_name_taken(pane);
            log::info("session.name.taken_by_session", fields! { "pane" => pane });
        }
    }

    /// Gives up typing a name, which is then not typed again until the pane is renamed.
    fn given_up(shared: &Shared, pane: &str, rename: &Requested, why: &str) {
        if !record_typed(shared, pane, rename) {
            return;
        }
        log::warn(
            "session.name.given_up",
            fields! {
                "pane" => pane,
                "why" => why,
                "impact" => "the agent's session keeps the name it had; the pane's name is not \
                             typed into it again until the pane is renamed",
                "check" => "what the pane shows: the rename may sit in the agent's prompt beside \
                            something typed after it, or a dialog may have opened over it",
            },
        );
    }
}

fn same_context(session: &Session, pane: &str, rename: &Requested) -> bool {
    session
        .pane_record(pane)
        .is_some_and(|record| record.context_generation == rename.context_generation)
}

fn record_typed(shared: &Shared, pane: &str, rename: &Requested) -> bool {
    let mut session = shared.lock();
    if !same_context(&session, pane, rename) {
        return false;
    }
    session.session_name_typed(pane, &rename.name);
    true
}

/// Types each pane's name still wanted into its agent's prompt, and looks again at each typed
/// earlier ([`typist::look`]).
pub(crate) fn look(
    shared: &Shared,
    panes: &Panes,
    busy: &HashSet<String>,
    now: Moment,
    typing: &mut Typing,
    moving: &mut Moving,
    next: &mut Option<Moment>,
) {
    typist::look::<Rename>(shared, panes, busy, now, typing, moving, next);
}
