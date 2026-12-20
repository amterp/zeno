//! An agent's context compacted at its prompt (MIP-5, section 10; Fencil:
//! harness-session-prompt-commands): the line the agent's manifest
//! gives in `[session] compact`, typed as [`super::typist`] types any line. A compaction asked
//! for mid-turn waits for the turn to end, which is also when a harness could act on it.
//!
//! It is taken once the prompt is empty again or the agent has gone to work on it, which a
//! compaction does and a rename does not. One given up is not typed again until somebody asks
//! again or the context crosses the threshold again.
//!
//! A compaction asked to be followed by a prompt has the prompt typed the same way once it has
//! been taken, at the agent's next idle, empty prompt: after the compaction has run, since an
//! agent compacting reads as working.

use std::collections::HashSet;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_detect::Agent;

use super::doorbell::Moving;
use super::presence::{Panes, Seen};
use super::prompt;
use super::typist::{self, Dispatched, Line};
use crate::clock::Moment;
use crate::compaction::Step;
use crate::session::Shared;
use crate::writer::{COMPACT_PREFIX, Input};

/// A compaction, or the prompt owed after it, typed and not yet seen taken, by pane.
pub(crate) type Compacting = typist::Typing<Step>;

struct Compaction;

fn claude_focus<'a>(shared: &Shared, seen: &Seen, step: &Step, line: &'a str) -> Option<&'a str> {
    let focus = line.strip_prefix(COMPACT_PREFIX).filter(|focus| !focus.is_empty())?;
    if step.follow_up {
        return None;
    }
    let claude = seen.agent == "claude"
        || shared.detecting.manifests().is_some_and(|manifests| {
            manifests.bases(&Agent::new(&seen.agent)).iter().any(|base| base.id() == "claude")
        });
    claude.then_some(focus)
}

impl Line for Compaction {
    type What = Step;
    const NOUN: &'static str = "compaction";
    const TYPED: &'static str = "daemon.compact.typed";
    const TAKEN_AT_WORK: bool = true;
    // A compaction given up is dropped with the prompt it was to be followed by, and sent late it
    // would compact an agent that was told it had not been.
    const SENT_LATE: bool = false;

    /// The prompt it is followed by is somebody's work, which the agent goes to.
    fn chore(step: &Step) -> bool {
        !step.follow_up
    }

    fn compaction_pair(step: &Step) -> bool {
        step.compaction_pair
    }

    fn needs_bracketed_paste(step: &Step, text: &str) -> bool {
        step.follow_up && text.contains('\n')
    }

    fn input(
        shared: &Shared,
        pane: &str,
        seen: &Seen,
        step: &Step,
        text: String,
    ) -> Result<Input, String> {
        crate::input::check_canonical_send(pane, &seen.io, &text)?;
        if let Some(focus) = claude_focus(shared, seen, step, &text) {
            // Claude Code can fold a long paste into one token before parsing slash commands.
            return Ok(Input::CompactFocus(focus.to_string()));
        }
        Ok(typist::input_for::<Self>(step, text))
    }

    fn retry_folded(
        shared: &Shared,
        seen: &Seen,
        step: &Step,
        held: &str,
        line: &str,
    ) -> Result<bool, &'static str> {
        let Some(focus) = claude_focus(shared, seen, step, line) else {
            return Ok(prompt::is_folded(held, line));
        };
        if prompt::is_folded(held, line) {
            return Err("Claude Code folded the whole compaction command into a paste placeholder");
        }
        Ok(held.strip_prefix(COMPACT_PREFIX).is_some_and(|held| {
            held.starts_with("[Pasted text #") && prompt::is_folded(held, focus)
        }))
    }

    fn wanted(seen: &Seen) -> Option<(Step, &str)> {
        seen.compact.as_ref().map(|step| (step.clone(), step.line.as_str()))
    }

    fn which(step: &Step) -> &'static str {
        if step.follow_up { "follow_up" } else { "compaction" }
    }

    fn still_wanted(_: &Seen, _: &Step) -> bool {
        true
    }

    fn dispatch(
        shared: &Shared,
        pane: &str,
        step: &Step,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        let Some(starting) = shared.lock().compaction_starting(pane, step.serial) else {
            return Dispatched::NotWanted;
        };
        if let Err(word) = crate::verbs::pane_is(shared, pane, &starting.expect) {
            shared.lock().compaction_failed(pane, step.serial, word);
            return Dispatched::NotWanted;
        }
        let begun = starting
            .use_id
            .is_none_or(|use_id| shared.plugins.verbs().started(&use_id, step.follow_up));
        if !begun {
            return Dispatched::NotWanted;
        }
        // An episode is read under other locks than the session's, so the session's own check as
        // it types cannot see one. Syncing the record took time: look once more.
        if !starting.expect.episodes.is_empty()
            && let Err(word) = crate::verbs::pane_is(shared, pane, &starting.expect)
        {
            shared.lock().compaction_failed(pane, step.serial, word);
            return Dispatched::NotWanted;
        }
        shared.lock().compaction_dispatching(pane, step.serial, type_it)
    }

    fn press(shared: &Shared, pane: &str, step: &Step) -> bool {
        let expect = shared.lock().compaction_expect(pane, step.serial);
        let held = expect.is_none_or(|expect| crate::verbs::pane_is(shared, pane, &expect).is_ok());
        shared.lock().compaction_may_press(pane, step.serial, held)
    }

    fn taken(shared: &Shared, pane: &str, step: &Step) {
        log::info("daemon.compact.taken", fields! { "pane" => pane, "line" => Self::which(step) });
        shared.lock().compaction_taken(pane, step.serial);
    }

    fn given_up(shared: &Shared, pane: &str, step: &Step, why: &str) {
        if step.follow_up {
            log::warn(
                "daemon.compact.follow_up_given_up",
                fields! {
                    "pane" => pane,
                    "why" => why,
                    "impact" => "the agent was compacted and was not given the prompt it was to \
                                 carry on with, so it waits at its prompt",
                    "check" => "what the pane shows: the prompt may sit unsent beside something \
                                typed after it; `zeno pane send` can type it",
                },
            );
            shared.lock().compaction_given_up(pane, step.serial);
            return;
        }
        let dropped = shared.lock().compaction_given_up(pane, step.serial).is_some();
        log::warn(
            "daemon.compact.given_up",
            fields! {
                "pane" => pane,
                "why" => why,
                "follow_up_dropped" => dropped,
                "impact" => "the agent's context is not compacted, and a prompt it was to carry \
                             on with afterwards is dropped with it; nothing types the compaction \
                             again until somebody asks again or its context crosses compact_at \
                             again",
                "check" => "what the pane shows: the compaction may sit in the agent's prompt \
                            beside something typed after it, or a dialog may have opened over \
                            it; `zeno pane compact` asks again",
            },
        );
    }
}

/// Gives up the compactions past their time, then types each pane's compaction still wanted
/// into its agent's prompt and looks again at each typed earlier ([`typist::look`]).
pub(crate) fn look(
    shared: &Shared,
    panes: &Panes,
    busy: &HashSet<String>,
    now: Moment,
    compacting: &mut Compacting,
    moving: &mut Moving,
    next: &mut Option<Moment>,
) {
    let typing: HashSet<String> = compacting.keys().cloned().collect();
    if let Some(due) = shared.lock().give_up_compactions(now, &typing) {
        super::doorbell::sooner(next, due);
    }
    typist::look::<Compaction>(shared, panes, busy, now, compacting, moving, next);
}
