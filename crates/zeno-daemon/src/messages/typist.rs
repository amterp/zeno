//! A line typed at an agent's idle, empty prompt on Zeno's behalf - a pane's name for its
//! session ([`super::renames`]), a compaction ([`super::compacts`]) - and seen through until the
//! agent takes it. Typed by the doorbell's thread, the one thread that types into prompts, so
//! such a line and a ring never land in a prompt together.
//!
//! It is typed as a ring at an idle prompt is, under the same guards ([`super::doorbell`]): the
//! agent idle or waiting, nothing typed into the pane for a few seconds nor drawn there for half
//! a second, and its prompt read as empty just before, the text and its Return in one write. It
//! is never typed at work, and never into a pane something else is reaching meanwhile: a line can
//! wait for the turn to end, and a Return typed at work can answer a dialog that opened meanwhile.
//!
//! It is taken once the prompt is empty again. One left unsent in the prompt, as Claude Code
//! leaves what is typed while it starts, has Return pressed again while the prompt holds it and
//! nothing else, or a paste placeholder that preserves what the harness needs to submit it.
//! Anything else gives it up. Retyping a line into a screen that would not take it once can loop.

use std::collections::{HashMap, HashSet};

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_msg::Activity;

use super::doorbell::{self, Moving, Now};
use super::presence::{Panes, Seen};
use super::prompt::{self, AtPrompt, Unseen};
use crate::clock::{self, Moment};
use crate::session::Shared;
use crate::test_hold;
use crate::writer::Input;

/// One kind of line, and what becomes of it.
pub(crate) trait Line {
    /// What the line is for, kept until it is taken or given up: a name, the line itself.
    type What: Clone;

    /// What a give-up reason calls the line: "its prompt holds more than the rename".
    const NOUN: &'static str;

    /// The log event for the line typed.
    const TYPED: &'static str;

    /// Whether the agent going to work after the line counts as taking it, as it does for a line
    /// that starts a turn of its own.
    const TAKEN_AT_WORK: bool;

    /// Whether a line given up is still sent if it is later found alone in its agent's idle
    /// prompt ([`super::doorbell`]): one that still means what it meant when it was typed.
    const SENT_LATE: bool;

    /// Whether the line is a chore of Zeno's own, a rename or a compaction, rather than a line
    /// for somebody's work, such as the prompt a compaction is followed by: the turn a chore
    /// starts is not the agent going to work.
    fn chore(_what: &Self::What) -> bool {
        true
    }

    fn compaction_pair(_what: &Self::What) -> bool {
        false
    }

    fn needs_bracketed_paste(_what: &Self::What, _text: &str) -> bool {
        false
    }

    fn input(
        _shared: &Shared,
        _pane: &str,
        _seen: &Seen,
        what: &Self::What,
        text: String,
    ) -> Result<Input, String>
    where
        Self: Sized,
    {
        Ok(input_for::<Self>(what, text))
    }

    /// Whether a folded placeholder in the composer still holds the line we meant to submit.
    fn retry_folded(
        _shared: &Shared,
        _seen: &Seen,
        _what: &Self::What,
        held: &str,
        line: &str,
    ) -> Result<bool, &'static str> {
        Ok(prompt::is_folded(held, line))
    }

    /// The line still to be typed into the pane's agent, if one is, and what it is for.
    fn wanted(seen: &Seen) -> Option<(Self::What, &str)>;

    /// Which line of its kind `what` is, for a log line, where a kind has more than one.
    fn which(_what: &Self::What) -> &'static str {
        Self::NOUN
    }

    /// Whether a line typed earlier still matters. One that no longer does is let go without a
    /// word: it was seen through some other way.
    fn still_wanted(seen: &Seen, what: &Self::What) -> bool;

    /// Types the line with `type_it` if it is still wanted as the snapshot the typist read said,
    /// and marks it typed where its kind keeps that. A kind that keeps it checks and types under
    /// one hold of the session lock, so nothing can end the line between the two.
    fn dispatch(
        _shared: &Shared,
        _pane: &str,
        _what: &Self::What,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        Dispatched::typed_if(type_it())
    }

    /// Whether Return may be pressed again for the line, typed and left unsent in the prompt.
    /// A kind that holds its lines to what they expected of the pane checks that again here, and
    /// ends a line it says no for: nothing more is said of it.
    fn press(_shared: &Shared, _pane: &str, _what: &Self::What) -> bool {
        true
    }

    /// The agent took it.
    fn taken(shared: &Shared, pane: &str, what: &Self::What);

    /// Typing it was given up, for `why`.
    fn given_up(shared: &Shared, pane: &str, what: &Self::What, why: &str);
}

/// A line typed and not yet seen taken, by pane.
pub(crate) type Typing<W> = HashMap<String, Typed<W>>;

#[derive(Debug)]
pub(crate) struct Typed<W> {
    what: W,
    line: String,
    /// When it was typed: anything typed into the pane after it sits beside it.
    written: Moment,
    /// When it was typed, or Return last pressed for it.
    at: Moment,
    output_seq: u64,
    queued_at_work: bool,
    presses: u8,
}

/// Types each pane's line still wanted into its agent's prompt where the pane allows, and looks
/// again at each typed earlier, leaving alone the panes `busy` names, where something else is
/// handing the agent a line. Says through `next` when it wants to look again. Called with no lock
/// held.
pub(crate) fn look<L: Line>(
    shared: &Shared,
    panes: &Panes,
    busy: &HashSet<String>,
    now: Moment,
    typing: &mut Typing<L::What>,
    moving: &mut Moving,
    next: &mut Option<Moment>,
) {
    let ended = second_looks::<L>(shared, panes, now, typing, next);
    for (pane, seen) in panes.iter() {
        let Some((what, line)) = L::wanted(seen) else { continue };
        // One that ended just now is wanted still by `panes`, read before it did.
        if typing.contains_key(pane) || busy.contains(pane) || ended.contains(pane) {
            continue;
        }
        let queued_at_work = L::compaction_pair(&what)
            && !L::chore(&what)
            && seen.io.someone_typed_at().is_none_or(|at| now >= at + doorbell::QUIET)
            && matches!(compaction_prompt(shared, seen), Some(AtPrompt::Empty { at_work: true }));
        if !queued_at_work {
            let since = doorbell::moving_since(moving, pane, seen, now);
            match doorbell::may_ring(seen, now, false, since) {
                Now::Ring => {}
                Now::At(at, _) => {
                    doorbell::sooner(next, at);
                    continue;
                }
                Now::AtIdle | Now::Unblocked | Now::Reading => continue,
            }
            match prompt::look(&seen.io, &seen.agent, &shared.detecting, false) {
                AtPrompt::Empty { .. } => {}
                AtPrompt::Holds(_) | AtPrompt::Not(..) => {
                    doorbell::sooner(next, clock::now() + doorbell::LOOK_AGAIN);
                    continue;
                }
            }
        }
        let input = match L::input(shared, pane, seen, &what, prompt::as_typed(line)) {
            Ok(input) => input,
            Err(why) => {
                L::given_up(shared, pane, &what, &why);
                continue;
            }
        };
        if matches!(&input, Input::BracketedPrompt(_)) && !seen.io.bracketed_paste() {
            L::given_up(shared, pane, &what, "its prompt did not enable bracketed paste");
            continue;
        }
        if cfg!(debug_assertions)
            && let Some(hold) = std::env::var_os(test_hold::TYPING)
        {
            test_hold::mark_and_wait(std::path::Path::new(&hold));
        }
        let output_seq = seen.io.screen().content_seq();
        let mut input = Some(input);
        let mut type_it = || input.take().is_some_and(|input| seen.io.queue(input));
        match L::dispatch(shared, pane, &what, &mut type_it) {
            Dispatched::Typed => {}
            Dispatched::NotWanted => continue,
            Dispatched::Refused => {
                L::given_up(shared, pane, &what, "its pane would not take what was typed");
                continue;
            }
        }
        log::info(
            L::TYPED,
            fields! { "pane" => pane, "agent" => seen.agent, "line" => L::which(&what) },
        );
        let at = clock::now();
        let line = line.to_string();
        typing.insert(
            pane.clone(),
            Typed { what, line, written: at, at, output_seq, queued_at_work, presses: 0 },
        );
        doorbell::sooner(next, at + doorbell::SETTLE);
    }
}

/// What came of typing a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dispatched {
    Typed,
    /// It was no longer wanted, and nothing was typed.
    NotWanted,
    /// The pane would not take it.
    Refused,
}

impl Dispatched {
    pub(crate) fn typed_if(typed: bool) -> Self {
        if typed { Self::Typed } else { Self::Refused }
    }
}

/// Looks again at each line typed, once the screen has had time to show what came of it. Returns
/// the panes whose line ended.
fn second_looks<L: Line>(
    shared: &Shared,
    panes: &Panes,
    now: Moment,
    typing: &mut Typing<L::What>,
    next: &mut Option<Moment>,
) -> HashSet<String> {
    let mut over: HashSet<String> = typing.keys().cloned().collect();
    let mut ended = Vec::new();
    typing.retain(|pane, typed| {
        // An earlier line can still sit unsent in the prompt. Finish it before typing another
        // unless its kind has withdrawn it, as a rename does when its context ends.
        let Some(seen) = panes.get(pane) else { return false };
        if !L::still_wanted(seen, &typed.what) {
            return false;
        }
        let due = typed.at + doorbell::SETTLE;
        if due > now {
            if L::compaction_pair(&typed.what)
                && L::chore(&typed.what)
                && seen.io.someone_typed_at().is_none_or(|at| at <= typed.at)
                && seen.io.screen().content_seq() != typed.output_seq
                && matches!(
                    compaction_prompt(shared, seen),
                    Some(AtPrompt::Empty { at_work: true })
                )
            {
                ended.push((pane.clone(), typed.what.clone(), None));
                return false;
            }
            doorbell::sooner(next, due);
            return true;
        }
        match second_look::<L>(shared, pane, seen, typed, now) {
            Second::Dropped => false,
            Second::Taken => {
                ended.push((pane.clone(), typed.what.clone(), None));
                false
            }
            Second::Pressed => {
                doorbell::sooner(next, typed.at + doorbell::ANSWER);
                true
            }
            Second::Pending => {
                doorbell::sooner(next, now + doorbell::SETTLE);
                true
            }
            Second::Ended(why) => {
                // A Return it never took, or one pressed into a turn that started without it,
                // can leave it unsent in the prompt, where it would hold every later wake.
                if L::SENT_LATE {
                    let left = doorbell::Left::line(
                        &prompt::as_typed(&typed.line),
                        typed.written,
                        typed.presses,
                    );
                    shared.messages().left.insert(pane.clone(), left);
                }
                ended.push((pane.clone(), typed.what.clone(), Some(why)));
                false
            }
        }
    });
    for (pane, what, why) in ended {
        match why {
            None => L::taken(shared, &pane, &what),
            Some(why) => L::given_up(shared, &pane, &what, &why),
        }
    }
    over.retain(|pane| !typing.contains_key(pane));
    // For whatever waited on one of them: a line of another kind, which this look may have passed
    // over already, or one left unsent. Nothing else may wake the doorbell for it, since an idle
    // pane announces nothing.
    if !over.is_empty() {
        doorbell::sooner(next, clock::now());
    }
    over
}

/// What types `text` and its Return for a line of `what`'s.
pub(super) fn input_for<L: Line>(what: &L::What, text: String) -> Input {
    if L::needs_bracketed_paste(what, &text) {
        Input::BracketedPrompt(text)
    } else if L::chore(what) {
        Input::Chore { text, enter: true }
    } else {
        Input::Ring { text, enter: true }
    }
}

enum Second {
    /// Its kind ended it rather than have Return pressed again.
    Dropped,
    Taken,
    Pressed,
    Pending,
    Ended(String),
}

fn compaction_prompt(shared: &Shared, seen: &Seen) -> Option<AtPrompt> {
    if matches!(seen.activity, Some(Activity::Blocked | Activity::Stuck)) {
        return None;
    }
    let manifests = shared.detecting.manifests()?;
    manifests
        .queues_while_compacting(&zeno_detect::Agent::new(&seen.agent))
        .then(|| prompt::look_for_compaction(&seen.io, &seen.agent, &shared.detecting))
}

fn second_look<L: Line>(
    shared: &Shared,
    pane: &str,
    seen: &Seen,
    typed: &mut Typed<L::What>,
    now: Moment,
) -> Second {
    if seen.io.someone_typed_at().is_some_and(|at| at > typed.at) {
        return Second::Ended("something was typed into its pane after it".to_string());
    }
    let taken_at_work = L::TAKEN_AT_WORK && !typed.queued_at_work;
    if taken_at_work && seen.activity == Some(Activity::Working) {
        return Second::Taken;
    }
    let output_seq = seen.io.screen().content_seq();
    let pending = |why: &str| {
        if now < typed.at + doorbell::ANSWER {
            Second::Pending
        } else {
            Second::Ended(why.to_string())
        }
    };
    let prompt = if typed.queued_at_work {
        prompt::look_for_compaction(&seen.io, &seen.agent, &shared.detecting)
    } else {
        prompt::look(&seen.io, &seen.agent, &shared.detecting, false)
    };
    match prompt {
        AtPrompt::Empty { .. } if output_seq == typed.output_seq => {
            pending("its prompt did not redraw after typing")
        }
        AtPrompt::Empty { .. } => Second::Taken,
        AtPrompt::Holds(held) => {
            if !prompt::is_only(&held, &typed.line) {
                match L::retry_folded(shared, seen, &typed.what, &held, &typed.line) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Second::Ended(format!(
                            "its prompt holds more than the {}",
                            L::NOUN
                        ));
                    }
                    Err(why) => return Second::Ended(why.to_string()),
                }
            }
            if typed.presses >= doorbell::PRESSES {
                return Second::Ended("Return was pressed for it as often as it may be".into());
            }
            if !L::press(shared, pane, &typed.what) {
                return Second::Dropped;
            }
            if !seen.io.queue(input_for::<L>(&typed.what, String::new())) {
                return Second::Ended("its pane would not take the Return".to_string());
            }
            typed.presses += 1;
            typed.at = clock::now();
            typed.output_seq = output_seq;
            Second::Pressed
        }
        // Its screen at work while its state is not yet: an agent's idle report outranks its
        // screen until the screen has said otherwise for a moment longer than this look waits.
        AtPrompt::Not(Unseen::AtWork, _)
            if taken_at_work || (typed.queued_at_work && output_seq != typed.output_seq) =>
        {
            Second::Taken
        }
        AtPrompt::Not(Unseen::AtWork, _) if typed.queued_at_work => {
            pending("the compaction queue did not show whether it took the prompt")
        }
        AtPrompt::Not(Unseen::Covered(_), _)
            if taken_at_work
                && seen.activity == Some(Activity::Blocked)
                && output_seq != typed.output_seq =>
        {
            Second::Taken
        }
        AtPrompt::Not(unseen @ (Unseen::Covered(_) | Unseen::NoPrompt), _) => {
            pending(&unseen.why())
        }
        AtPrompt::Not(unseen, _) => Second::Ended(unseen.why().to_string()),
    }
}
