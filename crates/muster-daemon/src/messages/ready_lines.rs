//! A line a plugin asked to have typed at an agent's prompt once it is ready (`TypeWhenReady`,
//! `docs/contracts.md`, sections 4 and 5.4), typed as [`super::typist`] types any line, after any
//! rename or compaction the pane has waiting.
//!
//! It is taken once the prompt is empty again or the agent has gone to work on it, and ends
//! `gave_up` when the typist gives it up. Given up, it is not typed again: the plugin hears so and
//! asks again if it still wants it.

use std::collections::HashSet;
use std::time::Instant;

use muster_core::diagnostics::log;
use muster_core::fields;

use super::doorbell::{self, Moving};
use super::presence::{Panes, Seen};
use super::typist::{self, Dispatched, Line};
use crate::ready_line::Step;
use crate::session::Shared;

/// A ready line typed and not yet seen taken, by pane.
pub(crate) type Readying = typist::Typing<Step>;

struct ReadyLine;

impl Line for ReadyLine {
    type What = Step;
    const NOUN: &'static str = "line";
    const TYPED: &'static str = "plugin.line.typed";
    const TAKEN_AT_WORK: bool = true;
    // Ended `gave_up` for its plugin, which may ask again: sent late, it would be typed twice.
    const SENT_LATE: bool = false;

    fn chore(step: &Step) -> bool {
        step.chore
    }

    /// Waits behind a rename or a compaction still to be typed.
    fn wanted(seen: &Seen) -> Option<(Step, &str)> {
        if seen.rename.is_some() || seen.compact.is_some() {
            return None;
        }
        seen.ready.as_ref().map(|step| (step.clone(), step.text.as_str()))
    }

    fn still_wanted(_: &Seen) -> bool {
        true
    }

    fn dispatch(
        shared: &Shared,
        pane: &str,
        step: &Step,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        let Some(starting) = shared.lock().ready_line_starting(pane, step.serial) else {
            return Dispatched::NotWanted;
        };
        if let Err(word) = crate::verbs::pane_is(shared, pane, &starting.expect) {
            shared.lock().ready_line_failed(pane, step.serial, word);
            return Dispatched::NotWanted;
        }
        let begun =
            starting.use_id.is_none_or(|use_id| shared.plugins.verbs().started(&use_id, false));
        if !begun {
            return Dispatched::NotWanted;
        }
        // An episode is read under other locks than the session's, so the session's own check as
        // it types cannot see one. Syncing the record took time: look once more.
        if !starting.expect.episodes.is_empty()
            && let Err(word) = crate::verbs::pane_is(shared, pane, &starting.expect)
        {
            shared.lock().ready_line_failed(pane, step.serial, word);
            return Dispatched::NotWanted;
        }
        shared.lock().ready_line_dispatching(pane, step.serial, type_it)
    }

    fn press(shared: &Shared, pane: &str, step: &Step) -> bool {
        let expect = shared.lock().ready_line_expect(pane, step.serial);
        let held = expect.is_none_or(|expect| crate::verbs::pane_is(shared, pane, &expect).is_ok());
        shared.lock().ready_line_may_press(pane, step.serial, held)
    }

    fn taken(shared: &Shared, pane: &str, step: &Step) {
        log::info("plugin.line.taken", fields! { "pane" => pane });
        shared.lock().ready_line_taken(pane, step.serial);
    }

    fn given_up(shared: &Shared, pane: &str, step: &Step, why: &str) {
        log::warn(
            "plugin.line.given_up",
            fields! {
                "pane" => pane,
                "why" => why,
                "impact" => "the line a plugin asked to have typed is not typed; the plugin hears \
                             gave_up and may ask again",
                "check" => "what the pane shows: the line may sit in the agent's prompt beside \
                            something typed after it, or a dialog may have opened over it",
            },
        );
        shared.lock().ready_line_given_up(pane, step.serial);
    }
}

/// Gives up the lines past their time, then types each pane's ready line still wanted into its
/// agent's prompt and looks again at each typed earlier ([`typist::look`]).
pub(crate) fn look(
    shared: &Shared,
    panes: &Panes,
    busy: &HashSet<String>,
    now: Instant,
    readying: &mut Readying,
    moving: &mut Moving,
    next: &mut Option<Instant>,
) {
    let typing: HashSet<String> = readying.keys().cloned().collect();
    if let Some(due) = shared.lock().give_up_ready_lines(now, &typing) {
        doorbell::sooner(next, due);
    }
    typist::look::<ReadyLine>(shared, panes, busy, now, readying, moving, next);
}
