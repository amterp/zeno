//! The verb `send`: raw text and keys typed into any pane with a terminal or rows, through the function the
//! API's `pane.send` types through.

use std::sync::Arc;

use zeno_api as api;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::pane_text::Unconfirmed;
use zeno_verbs::{Detail, Ending, Expect, Reason, UseId};

use super::carry::Carried;
use super::{Verbs, pane_is};
use crate::clock::{self, Moment};
use crate::sending::{self, Typed, Unsent};
use crate::session::Shared;

/// Types on the calling thread, so sends are typed in the order they were taken up, and reads
/// the pane back on a thread of its own, since that can take seconds.
pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    asked: &api::SendToPane,
    expect: &Expect,
    give_up_at: Moment,
) -> Carried {
    let still_allowed = || {
        if clock::now() >= give_up_at {
            return Err(Unsent::Late);
        }
        pane_is(shared, &asked.pane, expect).map_err(Unsent::Guard)
    };
    let typed = match sending::begin(shared, asked, still_allowed) {
        Ok(typed) => typed,
        Err(unsent) => return Carried::Ended(refused(&asked.pane, unsent)),
    };
    if !typed.is_waited_for() {
        return Carried::Ended(Ending::done());
    }
    let work = {
        let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
        let pane = asked.pane.clone();
        move || verbs.ended(use_id, read_back(&pane, &typed, &shared))
    };
    match std::thread::Builder::new().name("verb send".to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            log::warn(
                "verb.send.unconfirmed",
                fields! {
                    "pane" => asked.pane,
                    "error" => error,
                    "impact" => "the send was typed, and its caller is told that whether the \
                                 pane took it is unknown",
                    "solution" => "the daemon could not start a thread; check its thread and \
                                   memory limits",
                },
            );
            Carried::Ended(unknown(format!(
                "the send was typed into pane {}, and the daemon could not read the pane back",
                asked.pane
            )))
        }
    }
}

fn read_back(pane: &str, typed: &Typed, shared: &Shared) -> Ending {
    match typed.finish(shared) {
        Ok(()) => Ending::done(),
        Err(Unconfirmed::Refused(why)) if typed.refused_did_nothing() => {
            refused(pane, Unsent::Cannot(why))
        }
        // A refused verb may be tried again, and this send was typed: the pane may yet read it.
        Err(Unconfirmed::Refused(why) | Unconfirmed::Unknown(why)) => unknown(why),
    }
}

fn unknown(why: String) -> Ending {
    Ending::unknown(Reason::Interrupted).with(Detail::Explanation { message: why })
}

fn refused(pane: &str, unsent: Unsent) -> Ending {
    let (reason, why) = match unsent {
        Unsent::Guard(word) => return Ending::guard(word),
        Unsent::Late => return Ending::gave_up(Reason::NotReady),
        Unsent::NoPane(why) => (Reason::NoPane, why),
        Unsent::Invalid(why) | Unsent::LineTooLong(why) => (Reason::Invalid, why),
        // An ending is kept on disk, so it does not quote the draft as the API's answer does.
        Unsent::PromptHeld(_) => (
            Reason::NotReady,
            format!(
                "the prompt in pane {pane} holds a draft, and the text would be added to it; \
                 nothing was sent. Set `append` to add to it."
            ),
        ),
        Unsent::Cannot(why) => (Reason::Cannot, why),
    };
    log::info(
        "verb.refused",
        fields! { "verb" => "send", "pane" => pane, "reason" => reason.as_str() },
    );
    Ending::refused(reason).with(Detail::Explanation { message: why })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reason_nothing_was_typed_is_a_word_a_caller_acts_on_and_allows_another_try() {
        let why = String::new;
        for (unsent, reason) in [
            (Unsent::NoPane(why()), Reason::NoPane),
            (Unsent::Invalid(why()), Reason::Invalid),
            (Unsent::LineTooLong(why()), Reason::Invalid),
            (Unsent::PromptHeld(why()), Reason::NotReady),
            (Unsent::Cannot(why()), Reason::Cannot),
            (Unsent::Guard(zeno_verbs::GuardWord::Session), Reason::Guard),
        ] {
            let ending = refused("p1", unsent);
            assert_eq!(ending.reason, Some(reason));
            assert!(ending.did_nothing() && !ending.is_last());
        }
        assert!(unknown(why()).is_last(), "a send that was typed is never typed again");
    }
}
