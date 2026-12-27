//! The doorbell (MIP-4, section 6; Fencil: doorbell-empty-prompt-guard): a wake typed into the pane
//! an agent runs in, as one line
//! and a Return, for an agent nothing else can wake - which, since a session that bypasses
//! permission prompts holds what its wake socket is sent, is every agent in a pane.
//!
//! What it types is read as an answer by whatever the screen shows, so it types only into what
//! it has seen: the agent at its own prompt, and the prompt empty ([`super::prompt`]). A screen
//! detection does not recognize, a menu, a dialog opened while the agent was idle, a draft half
//! typed - none of these is an empty prompt, so none is rung. Before it looks it waits for the
//! agent to be idle or waiting and for nothing to have been typed into the pane for a few
//! seconds, since a keystroke may not have reached the screen yet. What cannot be rung at once
//! waits here, and this thread rings it when the pane allows. The same thread wakes an agent
//! once more when it goes idle with what it was woken for still unread (section 5).
//!
//! The doorbell thread types wakes and queued commands such as renames. A pane holds one
//! wake at a time, even if its writer has yet to write the ring and the screen still looks
//! empty ([`ring_due`]).
//!
//! A wake for messages any of which was posted urgently may also ring an agent at work, at a
//! prompt read as empty while it works ([`super::prompt`]): Claude Code queues what is typed
//! there and takes it into the turn it is running. Everything else above holds for it. An agent
//! at work can open a dialog at any moment, after the prompt was read and before what was typed
//! reaches it, and a Return there answers the dialog: Claude Code's permission dialog takes it
//! as its highlighted option, "Yes", while it ignores the line itself, pasted or typed
//! (docs/observations/claude-code-2.1.288.md). So a ring at work is typed without its Return,
//! and the Return follows only once a second look finds the prompt holding the ring and nothing
//! else. A dialog covering it is waited out however long it stays open, since the ring sits in
//! the prompt meanwhile and nothing else would send it. What is left is a dialog drawn between
//! that look and the Return, which this daemon's copy of the screen shows a moment late.
//!
//! Claude Code keeps what is typed while it starts as its prompt and drops the Return, so a
//! ring can sit unsent. Return is pressed again for it, a few times, but only while nobody has
//! typed into the pane since and the prompt holds the ring's own text and nothing else: that
//! Return can send nothing but the ring. The first is what the daemon saw written, since the
//! screen can lag it. A ring given up, or one its agent went to work after without being seen to
//! take it, is left: once its agent is idle, Return is pressed for it while the prompt holds
//! exactly its text, up to the same few presses in all, and those again each time a later wake
//! finds it there, so a prompt the doorbell filled never reads as somebody's draft for good. A
//! ring let go as sent, at a prompt that read empty before its screen showed the text, gets
//! a short period of further checks without waiting for a later wake to find it. An unsent ring
//! typed at work is meant for the turn it went into, so its Return is pressed
//! while that turn runs too, ever further apart, its prompt read before each press as before its
//! first. A session's name the doorbell's thread typed and gave up is left the same way. A ring
//! whose message its agent reads while its text may still be in the prompt is erased instead:
//! sent, it would wake the agent for nothing, and left, it would be sent with whatever is typed
//! next. That is a ring typed at work before its Return, one returned to an agent that never took
//! the Return, or one left.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::Thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::messaging;
use zeno_detect::Agent;
use zeno_msg::{Activity, Presence, Ringable, Via, Wake};

use super::compacts::{self, Compacting};
use super::parents::{self, Parents};
use super::presence::{Panes, Seen};
use super::prompt::{self, AtPrompt, Judged, Unseen};
use super::ready_lines::{self, Readying};
use super::renames::{self, Typing};
use super::waits::{self, Waits};
use super::{Messages, notice_of};
use crate::clock::{self, Moment};
use crate::session::{PromptReport, Shared};
use crate::settle::{self, Round};
use crate::test_hold;
use crate::writer::Input;

/// How long a pane must have gone without input before it is rung: long enough that a person
/// who is typing into it has paused, not left.
pub(crate) const QUIET: Duration = Duration::from_secs(3);

/// How long an idle agent's screen must have been still before it is rung. A harness that has
/// just drawn its prompt may not yet read what is typed as it will: Codex 0.154 takes a ring
/// pasted the moment its composer first appears as keys, opens its file search on the wake's
/// `@`, and never submits it (docs/observations/codex-0.154.0.md). An agent at work animates, so
/// a ring at work does not wait for this.
const STILL: Duration = Duration::from_millis(500);

/// How long an idle agent's screen may keep moving, never still for [`STILL`], before it is rung
/// regardless: an animated statusline or a clock never stops, and waiting for it would wait
/// forever. Well past a harness drawing its prompt for the first time, which is what [`STILL`]
/// waits out; the prompt, read as empty just before the ring, is the guard from then on.
const MOVING: Duration = Duration::from_secs(5);

/// When the doorbell first found each pane it would ring with its screen still moving, and when it
/// last did, by pane.
pub(crate) type Moving = HashMap<String, Noted>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Noted {
    since: Moment,
    last: Moment,
}

/// How long the thread sleeps while something is pending that no change will announce - a
/// pane whose agent is not yet found, or whose prompt holds a draft.
pub(crate) const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// How long the thread sleeps with nothing to ring, where only a post or a change in a pane,
/// which wake it, can make a difference. Bounded only so that a daemon that is stopping ends the
/// thread.
pub(super) const IDLE: Duration = Duration::from_mins(1);

/// How long a rung agent has to take the ring - go to work, or read what it was rung for -
/// before Return is pressed again.
pub(crate) const ANSWER: Duration = Duration::from_secs(5);

/// How many times Return is pressed again for one ring: enough to outlast Claude Code's start,
/// which reads what is typed only once its prompt is up.
pub(crate) const PRESSES: u8 = 6;

/// How long after a ring is typed into the prompt of an agent at work its prompt is looked at
/// again, before its Return: long enough for the screen to show what was typed.
pub(crate) const SETTLE: Duration = Duration::from_secs(1);

/// How many times Return is pressed for a ring left in the prompt of an agent at work, while it
/// works. Spaced by [`at_work_spacing`], they cover a turn of about half an hour: a ring typed at
/// work is meant for the turn it was typed into, and one left after its first Returns would
/// otherwise wait for the whole turn to end.
const AT_WORK_PRESSES: u8 = 20;

/// The longest wait between two of those Returns.
const AT_WORK_SPACING_AT_MOST: Duration = Duration::from_mins(2);

/// How long after its `pressed`th Return at work a left ring is pressed again: [`ANSWER`],
/// doubling each time up to [`AT_WORK_SPACING_AT_MOST`]. Whatever swallowed the first Returns is
/// given longer to pass each time, and each Return is one more chance of answering a dialog drawn
/// in the instant after the prompt was read.
fn at_work_spacing(pressed: u8) -> Duration {
    ANSWER.saturating_mul(1_u32 << pressed.min(8)).min(AT_WORK_SPACING_AT_MOST)
}

/// A ring its agent has not yet taken.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Rung {
    wake: Wake,
    /// The line typed, which its prompt is compared with.
    text: String,
    #[serde(skip)]
    wait: Option<waits::MessageWait>,
    /// When its text was typed, after which anything else typed into the pane sits beside it.
    #[serde(rename = "typed_at_ns", with = "clock::handoff_time")]
    typed: Moment,
    agent_pid: Option<u32>,
    /// When it was rung, or Return last pressed for it, or its prompt last looked at.
    #[serde(rename = "checked_at_ns", with = "clock::handoff_time")]
    at: Moment,
    presses: u8,
    /// Typed while its agent worked, which takes what it is typed as part of the running turn
    /// and may stop to ask a person at any moment.
    at_work: bool,
    /// Whether its Return has been pressed. A ring typed at work waits for a second look first.
    returned: bool,
    /// A ring typed at work and not yet returned, whose prompt something covered when it was
    /// looked at again: looked at every few seconds rather than every second, for as long as its
    /// agent stays in the pane, since a dialog can stay open for as long as its person is away.
    covered: bool,
    /// How many times a ring typed at work and not yet returned found its prompt empty: a screen
    /// that has not shown what was typed yet, until it has been looked at too often for that.
    blank: u8,
    /// How many times a returned ring found its prompt empty with input still unread in its
    /// terminal: not taken, only not yet read, until it has waited too long for that.
    unread: u8,
}

impl Rung {
    pub(super) fn wake(&self) -> &Wake {
        &self.wake
    }

    /// Whether this is a ring for `name` about `group`.
    pub(crate) fn is_for(&self, name: &str, group: &str) -> bool {
        self.wake.name == name && self.wake.notice.group == group
    }

    /// A ring for `wake` typed just now with its Return.
    #[cfg(test)]
    pub(crate) fn typed_now(wake: Wake) -> Rung {
        let at = clock::now();
        Rung {
            text: String::new(),
            wake,
            wait: None,
            typed: at,
            agent_pid: None,
            at,
            presses: 0,
            at_work: false,
            returned: true,
            covered: false,
            blank: 0,
            unread: 0,
        }
    }
}

/// A line the doorbell's thread typed with its Return, possibly left unsent in its prompt: a ring
/// given up, one its agent went to work after without being seen to take it, or a session's name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Left {
    text: String,
    /// When it was typed: anything typed into the pane after it sits beside it.
    #[serde(rename = "typed_at_ns", with = "clock::handoff_time")]
    typed: Moment,
    agent_pid: Option<u32>,
    of: LeftOf,
    /// How many times Return has been pressed for it since it was left.
    presses: u8,
    /// The last press or the look that left the ring, used to space the next check.
    #[serde(rename = "pressed_ns", with = "clock::handoff_time::optional")]
    pressed: Option<Moment>,
    /// The wakes that gave it its Returns again, as each group's newest message when it did: the
    /// same wake looked at again while it waits gives none, so they stay bounded per post, however
    /// many groups have a wake waiting behind it.
    rearmed_by: HashMap<String, u64>,
    /// Typed into the prompt of an agent at work, which takes it into the running turn: so its
    /// Return is pressed again while that agent works too, [`AT_WORK_PRESSES`] times at most,
    /// counted apart from the presses once it is idle.
    at_work: bool,
    presses_at_work: u8,
    /// The last prompt check without a Return. This spaces checks independently of presses.
    #[serde(rename = "looked_ns", with = "clock::handoff_time::optional")]
    looked: Option<Moment>,
    /// How long to keep checking for a returned wake after its prompt first reads empty.
    #[serde(rename = "check_paint_until_ns", with = "clock::handoff_time::deadline")]
    check_paint_until: Option<Moment>,
    /// Whether it has been said that the Returns pressed for it while its agent works ran out.
    unsent_said: bool,
    /// Whether it is known to sit unsent: found alone in its prompt after a Return pressed for it,
    /// before it was left or since. Not once Return is pressed for it at idle, which may start a
    /// turn that nothing looks at its prompt during, until a look finds it there again; nor when
    /// it was left as its agent went to work, which it most likely started.
    known_unsent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum LeftOf {
    /// A wake for `name` about `group`: sent while what it was for is unread, taken back after.
    Ring(Wake),
    /// A line typed on Zeno's own behalf, sent whenever it is found alone in an idle prompt.
    Line,
}

impl Left {
    /// `presses` counts the Returns already pressed again for it before it was left: one bound
    /// covers them and the sweep's.
    pub(crate) fn line(text: &str, typed: Moment, presses: u8) -> Left {
        Left {
            text: text.to_string(),
            typed,
            agent_pid: None,
            of: LeftOf::Line,
            presses,
            pressed: None,
            rearmed_by: HashMap::new(),
            at_work: false,
            presses_at_work: 0,
            looked: None,
            check_paint_until: None,
            unsent_said: false,
            known_unsent: false,
        }
    }

    fn ring(rung: &Rung, known_unsent: bool) -> Left {
        let wake = &rung.wake;
        Left {
            text: rung.text.clone(),
            typed: rung.typed,
            agent_pid: rung.agent_pid,
            of: LeftOf::Ring(wake.clone()),
            presses: rung.presses,
            // At work, where its last Return was just pressed or its prompt just looked at; idle,
            // where Return is due at the first look.
            pressed: rung.at_work.then(clock::now),
            rearmed_by: HashMap::new(),
            at_work: rung.at_work,
            presses_at_work: 0,
            looked: None,
            check_paint_until: None,
            unsent_said: false,
            known_unsent,
        }
    }

    /// Whether this is a ring left for `name` about `group`.
    fn is_ring_for(&self, name: &str, group: &str) -> bool {
        matches!(&self.of, LeftOf::Ring(wake)
            if wake.name == name && wake.notice.group == group)
    }

    /// Whether this is a ring for `name` about `group` known to sit unsent in its prompt.
    pub(crate) fn is_unsent_ring_for(&self, name: &str, group: &str) -> bool {
        self.known_unsent && self.is_ring_for(name, group)
    }

    /// Whether its Return may still be pressed while its agent works.
    fn presses_at_work(&self) -> bool {
        self.at_work && self.presses_at_work < AT_WORK_PRESSES
    }

    /// A Return for it, typed as what it is.
    fn press(&self) -> Input {
        match self.of {
            LeftOf::Ring(_) => Input::RingReturn { ring_typed_at: self.typed },
            LeftOf::Line => Input::Chore { text: String::new(), enter: true },
        }
    }

    /// Whether its prompt is still looked at while its agent works: after the last press too, so
    /// a ring that press sent is forgotten rather than read as unsent for the rest of the turn.
    /// Not once its Returns ran out at idle as well.
    fn looks_at_work(&self) -> bool {
        self.at_work && self.presses_at_work <= AT_WORK_PRESSES
    }

    /// A ring whose messages have been read since, or whose group was paused: to be taken back.
    fn read(&self, messages: &Messages) -> bool {
        match &self.of {
            LeftOf::Ring(wake) => batch_changed(messages, wake),
            LeftOf::Line => false,
        }
    }

    fn unmodified_in(&self, seen: &Seen) -> bool {
        seen.io.someone_typed_at().is_none_or(|at| at < self.typed)
            && self.agent_pid.is_none_or(|pid| seen.io.matches_prompt_agent(pid))
    }

    fn redrawn_since_look(&self, seen: &Seen) -> bool {
        self.looked.is_none_or(|looked| seen.drawn_at().is_some_and(|drawn| drawn > looked))
    }

    /// Whether the doorbell still has something to do with it: take it back, or press its Return.
    fn wants_look(&self, messages: &Messages) -> bool {
        self.read(messages) || self.presses <= PRESSES || self.looks_at_work()
    }
}

/// What held the last wake the doorbell looked to ring in a pane, by what its prompt showed: what
/// a stall notice says, in place of a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Held {
    /// Its prompt holds something typed and not sent.
    Draft,
    /// Its prompt is not on its screen, and what the rules made of that screen.
    Unseen(Unseen, Judged),
}

impl Held {
    /// What held it, as a clause: "its prompt holds something typed and not sent".
    pub(crate) fn why(&self) -> Cow<'static, str> {
        match self {
            Held::Draft => "its prompt holds something typed and not sent".into(),
            Held::Unseen(unseen, _) => unseen.why(),
        }
    }

    /// A word for a log line.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Held::Draft => "draft",
            Held::Unseen(Unseen::Covered(_), _) => "covered",
            Held::Unseen(Unseen::AtWork, _) => "at_work",
            Held::Unseen(Unseen::NoPrompt, _) => "no_prompt",
            Held::Unseen(Unseen::NotForeground, _) => "not_foreground",
            Held::Unseen(Unseen::NoManifests | Unseen::Unreadable, _) => "unreadable",
        }
    }
}

/// Whether a pane may be rung now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Now {
    Ring,
    /// Not until its agent is idle.
    AtIdle,
    /// Not until its agent is out of the dialog it is at: an urgent wake, which may ring an
    /// agent at work.
    Unblocked,
    /// Not until this moment, when the pane will have settled by the rule named.
    At(Moment, Settle),
    /// Not until its program reads its input again: anything typed now would wait in the
    /// terminal unread, urgent or not.
    Reading,
}

/// What a pane that is otherwise ready still has to do before it is rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settle {
    /// Go without anything typed into it for [`QUIET`].
    Typing,
    /// Go without drawing for [`STILL`], or keep drawing for [`MOVING`].
    Drawing,
}

impl Settle {
    /// What held a wake, for a log line.
    fn why(self) -> &'static str {
        match self {
            Settle::Typing => "something was typed into its pane a moment ago",
            Settle::Drawing => "its pane's screen was still being redrawn",
        }
    }
}

/// Wakes held only until their pane settles, by participant and group.
pub(crate) type Settling = HashMap<(String, String), Hold>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hold {
    pane: String,
    rule: Settle,
    since: Moment,
}

/// Whether a pane may be rung now; `urgent` for a wake that may ring its agent at work, and
/// `moving` when the doorbell first found the pane's screen moving as it looked to ring it.
pub(crate) fn may_ring(seen: &Seen, now: Moment, urgent: bool, moving: Option<Moment>) -> Now {
    if let Some(until) = waits_for(seen.activity, urgent) {
        return until;
    }
    let typed = seen.typed_at().map(|at| (at + QUIET, Settle::Typing));
    let restless = moving.is_some_and(|since| now >= since + MOVING);
    let drawn = (seen.activity != Some(Activity::Working) && !restless)
        .then(|| seen.drawn_at().map(|at| (at + STILL, Settle::Drawing)))
        .flatten();
    match typed.into_iter().chain(drawn).max_by_key(|(settled, _)| *settled) {
        Some((settled, rule)) if settled > now => Now::At(settled, rule),
        _ => Now::Ring,
    }
}

/// Since when the pane's screen has been found moving as the doorbell looked to ring its idle
/// agent, noted the first time, and forgotten once it is found still or its agent at work: a
/// spinner moving through a turn says nothing about the prompt drawn as the turn ends.
pub(crate) fn moving_since(
    moving: &mut Moving,
    pane: &str,
    seen: &Seen,
    now: Moment,
) -> Option<Moment> {
    let idle = matches!(seen.activity, Some(Activity::Idle | Activity::Waiting));
    let drawing = idle && seen.drawn_at().is_some_and(|at| at + STILL > now);
    if let Some(noted) = noted(moving.get(pane).copied(), drawing, now) {
        moving.insert(pane.to_string(), noted);
        Some(noted.since)
    } else {
        moving.remove(pane);
        None
    }
}

/// A pane's screen found `drawing` now, after `before`. A note the doorbell has not renewed within
/// [`LOOK_AGAIN`] - nothing was waiting to ring the pane meanwhile, so nobody looked - says nothing
/// about now, and starts again: an old one would ring a screen drawn a moment ago at once.
fn noted(before: Option<Noted>, drawing: bool, now: Moment) -> Option<Noted> {
    if !drawing {
        return None;
    }
    let since =
        before.filter(|before| now <= before.last + LOOK_AGAIN).map_or(now, |before| before.since);
    Some(Noted { since, last: now })
}

/// What a wake waits for while its agent is doing this, or nothing when it may be rung. An agent
/// in a state nobody can read is not called blocked: what it is waiting for is to be idle.
fn waits_for(activity: Option<Activity>, urgent: bool) -> Option<Now> {
    match activity {
        Some(Activity::Stuck) => Some(Now::Reading),
        Some(Activity::Idle | Activity::Waiting) => None,
        Some(Activity::Working) if urgent => None,
        Some(Activity::Blocked) if urgent => Some(Now::Unblocked),
        Some(Activity::Working | Activity::Blocked) | None => Some(Now::AtIdle),
    }
}

/// Whether a wake is for messages any of which was posted urgently, and so may ring its agent at
/// work. A wake "still unread" never may: an agent back at work before it is rung is most often
/// running the turn its first ring started, after a harness that queues what is typed at work
/// (Antigravity, or Claude Code once a turn ends) held that ring back. A second ring typed then
/// joins the same queue, where it cannot be taken back, and reaches the agent after it has read.
pub(crate) fn is_urgent(wake: &Wake) -> bool {
    wake.notice.now_count > 0 && !wake.notice.again
}

/// What came of ringing one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Came {
    Rang,
    /// Its agent is not at an empty prompt, for the reason its prompt gave when one did; the wake
    /// waits with the others.
    Waits(Option<Held>),
    /// Its messages were read or its group paused before typing began.
    Dropped,
    /// The pane would not take what was typed.
    Refused,
}

/// Rings an agent at an empty prompt, or puts its wake back to try again.
fn ring_due(shared: &Shared, wake: Wake, seen: &Seen) -> Came {
    let pane = pane_of(&wake).to_string();
    if !claim(&mut shared.messages(), &pane) {
        waits(&wake, "a ring typed into its pane is not yet taken");
        put_back(&mut shared.messages().pending, vec![wake]);
        return Came::Waits(None);
    }
    let tried = ring_one(shared, wake, seen);
    let mut messages = shared.messages();
    messages.ringing.remove(&pane);
    match tried {
        Tried::Rang(rung) => {
            messages.rung.push(rung);
            Came::Rang
        }
        Tried::Waits(wake, held) => {
            put_back(&mut messages.pending, vec![wake]);
            messages.held.insert(pane, held.clone());
            Came::Waits(Some(held))
        }
        Tried::Changed(wake) => {
            put_back(&mut messages.pending, vec![wake]);
            shared.doorbell.nudge();
            Came::Waits(None)
        }
        Tried::Dropped => Came::Dropped,
        Tried::Refused(wake) => {
            if !messages.handing_over
                && let Some(error) = messages.service.unwake(&wake.name, &wake.notice.group)
            {
                super::kept_nothing(&zeno_msg::Refusal::Store { error });
            }
            Came::Refused
        }
    }
}

/// Whether a ring may be typed into `pane` now, which marks the pane as being rung: not while it
/// holds a ring not yet taken, for any group, nor while another caller is ringing it.
pub(super) fn claim(messages: &mut Messages, pane: &str) -> bool {
    !holds_a_ring(messages, pane) && messages.ringing.insert(pane.to_string())
}

/// Whether `pane` holds a ring not yet taken: one kept in `rung`, or one a look has out of it.
fn holds_a_ring(messages: &Messages, pane: &str) -> bool {
    messages.pressing.contains(pane) || messages.rung.iter().any(|rung| pane_of(&rung.wake) == pane)
}

/// What came of ringing one pane, with what is to be kept of it.
enum Tried {
    Rang(Rung),
    Waits(Wake, Held),
    Changed(Wake),
    Dropped,
    Refused(Wake),
}

/// Rings one pane if its agent is at an empty prompt.
fn ring_one(shared: &Shared, mut wake: Wake, seen: &Seen) -> Tried {
    let fresh = shared.messages().service.refresh_notice(&wake.name, &wake.notice);
    let Some(fresh) = fresh else {
        ring_dropped(&wake, pane_of(&wake), "its batch no longer holds unread messages");
        return Tried::Dropped;
    };
    wake.notice = fresh;
    if waits_for(seen.activity, is_urgent(&wake)).is_some() {
        return Tried::Changed(wake);
    }
    let typed = clock::now();
    let agent_pid = seen.io.agent_pid();
    match prompt::look(&seen.io, &seen.agent, &shared.detecting, is_urgent(&wake)) {
        AtPrompt::Empty { at_work } => {
            let wait = waits::MessageWait::for_notice(
                shared,
                &wake.name,
                &wake.notice.group,
                wake.notice.first,
                wake.notice.last,
            );
            let (line, took) = {
                // Keep cursor validation and enqueue under the same lock so a hook ack
                // cannot retire the batch between the two.
                let mut messages = shared.messages();
                if messages.handing_over {
                    return Tried::Dropped;
                }
                let Some(fresh) = messages.service.refresh_notice(&wake.name, &wake.notice) else {
                    ring_dropped(
                        &wake,
                        pane_of(&wake),
                        "its batch no longer holds unread messages",
                    );
                    return Tried::Dropped;
                };
                if fresh != wake.notice {
                    wake.notice = fresh;
                    return Tried::Changed(wake);
                }
                let (mut line, carried) = ring_line(&messages, &wake, seen, at_work);
                if !at_work {
                    let other =
                        messages.service.other_unread_groups(&wake.name, &wake.notice.group);
                    if !other.is_empty() {
                        line.push_str(". Also unread in ");
                        line.push_str(&other.join(", "));
                        line.push_str(". Read all: zeno msg read");
                    }
                }
                // An at-work wake may be going into an earlier carried wake's own turn.
                if !at_work {
                    record_carried(&mut messages, &wake, carried, &line);
                }
                let took =
                    seen.io.queue(Input::Ring { text: prompt::as_typed(&line), enter: !at_work });
                (line, took)
            };
            rang(&wake, took);
            if !took {
                forget_carried(shared, &wake, &line);
                return Tried::Refused(wake);
            }
            let at = clock::now();
            let rung = Rung {
                wake,
                text: line,
                wait: Some(wait),
                typed,
                agent_pid,
                at,
                presses: 0,
                at_work,
                returned: !at_work,
                covered: false,
                blank: 0,
                unread: 0,
            };
            let pane = pane_of(&rung.wake);
            let mut messages = shared.messages();
            messages.left.remove(pane);
            messages.held.remove(pane);
            messages.last_rung.insert(pane.to_string(), Left::ring(&rung, false));
            drop(messages);
            Tried::Rang(rung)
        }
        AtPrompt::Holds(draft) => {
            rearm_left(shared, &wake, seen, &draft);
            waits(&wake, "its prompt is not empty");
            Tried::Waits(wake, Held::Draft)
        }
        AtPrompt::Not(unseen, judged) => {
            waits_unseen(&wake, &unseen, &judged);
            Tried::Waits(wake, Held::Unseen(unseen, judged))
        }
    }
}

/// Puts wakes that were to be rung and were not back among those `pending`, where a post may have
/// put another meanwhile. The newer of two for the same group is kept, since its notice covers the
/// other's.
pub(super) fn put_back(pending: &mut Vec<Wake>, wakes: Vec<Wake>) {
    for wake in wakes {
        let same =
            |other: &Wake| other.name == wake.name && other.notice.group == wake.notice.group;
        if pending.iter().any(|other| same(other) && other.notice.last >= wake.notice.last) {
            continue;
        }
        pending.retain(|other| !same(other));
        pending.push(wake);
    }
}

/// A ring due its Return, or a Return pressed again, with the pane its agent was seen in.
struct Pressing {
    rung: Rung,
    seen: Seen,
    /// Its agent has read what it was rung for, or its group was paused, while its text may
    /// still sit in the prompt: typed at work with its Return still to come, or returned to an
    /// agent that never took the Return. To be taken back rather than sent.
    unneeded: bool,
}

/// Wakes to reach now, each with the pane its agent was seen in.
type Reaching = Vec<(Wake, Seen)>;

/// Settles each line left in a prompt, before anything is rung in the same look, so a wake finds
/// the prompt as this leaves it. Called with no lock held; says through `next` when to look again,
/// and returns the panes it typed into.
///
/// A ring whose messages its agent has read since, or whose group was paused, is taken back: sent,
/// it would wake the agent for nothing, and left, the next Return anybody presses sends it. Any
/// other is sent: once its agent is idle and the pane quiet, as a ring is rung, Return is pressed
/// for it again, a few times at most, without typing it again; and one typed at work, while its
/// agent works as well, at [`at_work_spacing`]. Either is done only at a prompt
/// holding that line and nothing else, with nobody having typed into the pane since it was typed,
/// so neither can erase or send anything else. One whose prompt is empty was sent or cleared, and
/// one that can be neither sent nor taken back any more - something typed after it, its agent
/// gone - is forgotten. A doorbell with nothing else to do still looks while one is due
/// ([`standing`]).
fn settle_left(
    shared: &Shared,
    panes: &Panes,
    moving: &mut Moving,
    next: &mut Option<Moment>,
) -> HashSet<String> {
    let mut typed_into = HashSet::new();
    let due = claim_left_due(shared, next);
    if due.is_empty() {
        return typed_into;
    }
    let claims = due.iter().map(|(pane, _, _)| pane.clone()).collect();
    let now = clock::now();
    let mut kept = false;
    let mut settled: Vec<(String, Moment, Option<Left>)> = Vec::new();
    for (pane, mut left, read) in due {
        let Some(seen) = panes.get(&pane).filter(|seen| left.unmodified_in(seen)) else {
            settled.push((pane, left.typed, None));
            continue;
        };
        if read {
            match take_back_left(shared, &pane, seen, &left) {
                TakenBack::Typed => {
                    typed_into.insert(pane.clone());
                    settled.push((pane, left.typed, None));
                }
                TakenBack::Gone => settled.push((pane, left.typed, None)),
                TakenBack::NotYet => kept = true,
            }
            continue;
        }
        // Not at work, where a Return can answer a dialog drawn a moment ago - unless it was typed
        // into the turn, whose prompt is read as its first Return's was, just before each press;
        // and as a ring is rung, once nobody has typed into the pane for a while and its screen
        // has settled.
        let at_work = seen.activity == Some(Activity::Working) && left.looks_at_work();
        // A waiting harness can redraw its composer long after the usual window. Keep the
        // wake eligible during that wait, and read the screen again only after it changes.
        let watch_redraw =
            seen.activity == Some(Activity::Waiting) && left.check_paint_until.is_some();
        if watch_redraw && !left.redrawn_since_look(seen) {
            kept = true;
            continue;
        }
        let paint_expired =
            !watch_redraw && left.check_paint_until.is_some_and(|until| now >= until);
        if !at_work && waits_for(seen.activity, false).is_some() {
            if paint_expired {
                settled.push((pane, left.typed, None));
            } else {
                kept = true;
            }
            continue;
        }
        let looked = if at_work || left.check_paint_until.is_some() {
            left.pressed.max(left.looked)
        } else {
            left.pressed
        };
        if let Some(due) = looked.map(|at| at + ANSWER).filter(|due| *due > now) {
            sooner(next, due);
            continue;
        }
        match may_ring(seen, now, at_work, moving_since(moving, &pane, seen, now)) {
            Now::Ring => {}
            Now::At(at, _) => {
                sooner(next, at);
                continue;
            }
            Now::AtIdle | Now::Unblocked | Now::Reading => {
                kept = true;
                continue;
            }
        }
        match prompt::look(&seen.io, &seen.agent, &shared.detecting, at_work) {
            AtPrompt::Holds(held) if prompt::is_only(&held, &left.text) => {
                let messages = shared.messages();
                if left.read(&messages) {
                    drop(messages);
                    kept = true;
                    shared.doorbell.nudge();
                    continue;
                }
                let typed = left.typed;
                let (left, pressed) = press_left(&pane, seen, left, at_work, now, next);
                drop(messages);
                if pressed {
                    typed_into.insert(pane.clone());
                }
                settled.push((pane, typed, left));
            }
            AtPrompt::Empty { .. } | AtPrompt::Not(..)
                if left.check_paint_until.is_some() && !paint_expired =>
            {
                left.known_unsent = false;
                left.looked = Some(now);
                sooner(next, now + ANSWER);
                settled.push((pane, left.typed, Some(left)));
            }
            AtPrompt::Not(..) if !paint_expired => kept = true,
            AtPrompt::Holds(_) | AtPrompt::Empty { .. } | AtPrompt::Not(..) => {
                settled.push((pane, left.typed, None));
            }
        }
    }
    keep_settled(shared, settled, claims);
    if kept {
        sooner(next, clock::now() + LOOK_AGAIN);
    }
    typed_into
}

/// The prompt holds the line alone. Keep it for another check if needed, and say whether
/// a Return was queued so a later wake waits for the Return to reach the agent.
fn press_left(
    pane: &str,
    seen: &Seen,
    mut left: Left,
    at_work: bool,
    now: Moment,
    next: &mut Option<Moment>,
) -> (Option<Left>, bool) {
    left.check_paint_until = None;
    left.known_unsent = true;
    if at_work {
        let spaced = left
            .pressed
            .map(|at| at + at_work_spacing(left.presses_at_work))
            .filter(|due| *due > now);
        if !left.presses_at_work() || spaced.is_some() {
            return (Some(looked_at_work(pane, left, spaced, next)), false);
        }
    } else if left.presses >= PRESSES {
        left_unsent(pane, &left);
        left.presses = PRESSES + 1;
        left.presses_at_work = AT_WORK_PRESSES + 1;
        return (Some(left), false);
    }
    if !seen.io.queue(left.press()) {
        return (None, false);
    }
    if at_work {
        left.presses_at_work += 1;
    } else {
        left.presses += 1;
        left.known_unsent = false;
    }
    left.pressed = Some(clock::now());
    left_return_queued(pane, &left, at_work);
    sooner(next, clock::now() + ANSWER);
    (Some(left), true)
}

/// Claims panes with leftover lines due a check, with whether their messages were read.
fn claim_left_due(shared: &Shared, next: &mut Option<Moment>) -> Vec<(String, Left, bool)> {
    let mut messages = shared.messages();
    let mut due: Vec<_> = messages
        .left
        .iter()
        .filter(|(_, left)| left.wants_look(&messages))
        .map(|(pane, left)| (pane.clone(), left.clone(), left.read(&messages)))
        .collect();
    let count = due.len();
    due.retain(|(pane, _, _)| claim(&mut messages, pane));
    if due.len() < count {
        sooner(next, clock::now() + LOOK_AGAIN);
    }
    due
}

/// Puts back each line left in a prompt as a look settled it, by its pane and when it was typed,
/// or forgets it. Release the pane after the decision so a post cannot ring it during the check.
fn keep_settled(
    shared: &Shared,
    settled: Vec<(String, Moment, Option<Left>)>,
    claims: Vec<String>,
) {
    let mut messages = shared.messages();
    for (pane, typed, keep) in settled {
        if messages.left.get(&pane).is_some_and(|left| left.typed == typed) {
            match keep {
                Some(left) => messages.left.insert(pane, left),
                None => messages.left.remove(&pane),
            };
        }
    }
    for pane in claims {
        messages.ringing.remove(&pane);
    }
}

/// A ring left in the prompt of an agent at work, found still there and not due a press: its next
/// press waits for its spacing, `spaced`, or there is none, which is said once. Looked at again
/// after [`ANSWER`] either way, so it is forgotten soon after whatever sends it.
fn looked_at_work(
    pane: &str,
    mut left: Left,
    spaced: Option<Moment>,
    next: &mut Option<Moment>,
) -> Left {
    if !left.presses_at_work() && !left.unsent_said {
        left_unsent_at_work(pane, &left);
        left.unsent_said = true;
    }
    left.looked = Some(clock::now());
    if let Some(due) = spaced {
        sooner(next, due);
    }
    sooner(next, clock::now() + ANSWER);
    left
}

/// Gives a line left in a prompt, whose Returns ran out, its Returns again when a wake newer than
/// the last one that did finds the prompt holding it and nothing else: whatever swallowed them may
/// have gone since, and a prompt the doorbell filled must not hold every later wake for good. A
/// wake held behind it is looked at again every few seconds, and only a new post re-arms it.
///
/// A pane with no line left gets its last ring back as one when the prompt holds that ring and
/// nothing else ([`find_left`]).
fn rearm_left(shared: &Shared, wake: &Wake, seen: &Seen, held: &str) {
    let by = (wake.notice.group.as_str(), wake.notice.last);
    let pane = pane_of(wake);
    let mut messages = shared.messages();
    if !messages.left.contains_key(pane) {
        find_left(&mut messages, pane, seen, held, by);
        return;
    }
    let Some(left) = messages.left.get_mut(pane) else { return };
    if left.presses > PRESSES
        && left.rearmed_by.get(by.0) != Some(&by.1)
        && prompt::is_only(held, &left.text)
    {
        left.presses = 0;
        left.pressed = None;
        left.rearmed_by.insert(by.0.to_string(), by.1);
        log::info("msg.ring.left_rearmed", fields! { "pane" => pane });
    }
}

/// Leaves the last ring typed into `pane` there again, with its Returns to be pressed, when the
/// doorbell has let it go and a wake, `by`, finds the prompt holding it and nothing else.
///
/// A ring is let go as sent when its prompt reads empty, and a screen can lag what was typed:
/// the text can show up afterwards, unsent. Nothing would press Return for it then, and every
/// later wake would wait behind it as behind somebody's draft. Not while the ring is still
/// looked after, nor once anybody has typed into the pane since it was typed, when the prompt
/// may hold more than the screen shows; and once for each wake, as a line is re-armed.
fn find_left(messages: &mut Messages, pane: &str, seen: &Seen, held: &str, by: (&str, u64)) {
    if holds_a_ring(messages, pane) {
        return;
    }
    let Some(last) = messages.last_rung.get_mut(pane) else { return };
    let typed_since = seen.io.someone_typed_at().is_some_and(|at| at >= last.typed);
    let replaced = last.agent_pid.is_some_and(|pid| !seen.io.matches_prompt_agent(pid));
    let found_by = last.rearmed_by.get(by.0) == Some(&by.1);
    if typed_since || replaced || found_by || !prompt::is_only(held, &last.text) {
        return;
    }
    last.rearmed_by.insert(by.0.to_string(), by.1);
    let left = Left { presses: 0, pressed: None, known_unsent: true, ..last.clone() };
    messages.left.insert(pane.to_string(), left);
    log::info("msg.ring.left_found", fields! { "pane" => pane });
}

/// Takes back a ring left in a prompt whose messages were read, at a prompt holding it and nothing
/// else.
fn take_back_left(shared: &Shared, pane: &str, seen: &Seen, left: &Left) -> TakenBack {
    match prompt::look(&seen.io, &seen.agent, &shared.detecting, true) {
        AtPrompt::Holds(held) if prompt::is_only(&held, &left.text) => {
            let chars = prompt::as_typed(&left.text).chars().count();
            if !seen.io.queue(Input::TakeBack { chars, ring_typed_at: left.typed }) {
                return TakenBack::NotYet;
            }
            if let LeftOf::Ring(wake) = &left.of {
                retry_unread(shared, wake);
                log::info(
                    "msg.ring.erase_queued",
                    fields! {
                        "pane" => pane, "name" => wake.name, "group" => wake.notice.group,
                        "chars" => chars, "left" => true,
                    },
                );
            }
            TakenBack::Typed
        }
        AtPrompt::Empty { .. } => TakenBack::Gone,
        AtPrompt::Holds(_) | AtPrompt::Not(..) => TakenBack::NotYet,
    }
}

/// What came of taking a line left in a prompt back out of it.
enum TakenBack {
    /// It was erased, as if by Backspace.
    Typed,
    /// It was not there any more.
    Gone,
    /// The prompt holds something more, or does not show.
    NotYet,
}

/// A wake typed carrying a message's text, which marks the message read once its pane's harness
/// says a prompt holding [`Carried::line`] was submitted, and then that the same prompt was
/// accepted: never before, since a line typed and sent can still be blocked by a hook or dropped
/// by a restart, and a prompt hook sees a prompt before the other hooks may block it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Carried {
    name: String,
    group: String,
    seq: u64,
    line: String,
    /// The harness's id for the submitted prompt that held the line.
    submitted: Option<String>,
    /// True once the harness accepts some other prompt than `submitted` (for example, after
    /// another prompt hook blocked the carried prompt and a new turn started).
    other_accepted: bool,
}

impl Carried {
    pub(super) fn awaits_acceptance(&self, name: &str, notice: &zeno_msg::Notice) -> bool {
        self.name == name
            && self.group == notice.group
            && (notice.first..=notice.last).contains(&self.seq)
    }

    pub(super) fn awaits_at_work(&self, name: &str, notice: &zeno_msg::Notice) -> bool {
        !self.other_accepted && self.awaits_acceptance(name, notice)
    }
}

/// The line a ring types for `wake`, and the message it carries, by number. Where the harness of
/// `seen`'s agent says which prompts it accepted, a short message goes in the line itself
/// ([`messaging::inlined`]), and a person's answer to a question is shown with the read command
/// left in, since the answer is read with its question; anywhere else, and for anything else,
/// the line names the command that reads it, and asks for the read at once only `at_work`. A wake
/// typed `at_work`, into a running turn, carries nothing: Claude Code reports a prompt typed mid-turn under the running turn's id, so a hook
/// that blocked it could not be told from the turn going on.
fn ring_line(
    messages: &Messages,
    wake: &Wake,
    seen: &Seen,
    at_work: bool,
) -> (String, Option<u64>) {
    let mut notice = notice_of(&wake.notice);
    // "Read it now, before you go on" is for a line taken into a running turn. Said to an agent
    // between turns, where nearly every post now reaches at once, it reads as "read, and do
    // nothing more": a model rung with a brief that way read it and asked before acting on it.
    if !at_work {
        notice.now_count = 0;
    }
    let plain = || (messaging::wake_text(&notice), None);
    if !seen.confirms_prompts {
        return plain();
    }
    let Some(sole) = messages.service.sole_message(&wake.name, &wake.notice) else {
        return plain();
    };
    match sole.answering {
        None if at_work => plain(),
        None => match messaging::inlined(sole.body) {
            Some(body) => {
                let author = match sole.via {
                    Some(via) => format!("{} via {via}", sole.author),
                    None => sole.author.to_string(),
                };
                (messaging::wake_text_carrying(&notice, &author, body), Some(wake.notice.first))
            }
            None => plain(),
        },
        // Only the person's own answer, and only one that is the whole reply: a note under it,
        // which may hold a condition on it, is read with it or not shown at all. One an agent
        // posted as the person is read with its question, where it says which pane posted it.
        Some(question) if sole.is_the_persons() => {
            let answer = messaging::inlined(sole.body).filter(|body| body.starts_with("Answer: "));
            match answer {
                Some(answer) => (
                    messaging::wake_text_previewing_answer(&notice, sole.author, question, answer),
                    None,
                ),
                None => plain(),
            }
        }
        Some(_) => plain(),
    }
}

/// Keeps `carried`, the message the line typed for `wake` carries, as the one its pane's harness
/// may report taking; a line carrying nothing forgets any kept for that pane before.
fn record_carried(messages: &mut Messages, wake: &Wake, carried: Option<u64>, line: &str) {
    let pane = pane_of(wake).to_string();
    match carried {
        Some(seq) => {
            let (name, group) = (wake.name.clone(), wake.notice.group.clone());
            let line = line.to_string();
            messages.carried.insert(
                pane,
                Carried { name, group, seq, line, submitted: None, other_accepted: false },
            );
        }
        None => {
            messages.carried.remove(&pane);
        }
    }
}

/// Forgets the message the line typed for `wake` carries, which its pane refused, unless a later
/// wake there has been kept since: another ring may have reached the pane in between.
fn forget_carried(shared: &Shared, wake: &Wake, line: &str) {
    let mut messages = shared.messages();
    let pane = pane_of(wake);
    if messages.carried.get(pane).is_some_and(|carried| carried.line == line) {
        messages.carried.remove(pane);
    }
}

/// Marks read each message carried by a wake whose prompt its pane's harness has since said it
/// accepted: a submitted prompt holding the line typed, and then that prompt's id accepted. A
/// prompt holding anything else marks nothing, and leaves the wake waiting for its own.
/// Called with no lock held; takes the session's and then the messages' lock, never both.
pub(crate) fn read_accepted(shared: &Shared) {
    let _applying =
        shared.applying_prompt_reports.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let reported = shared.lock().take_prompt_reports();
    if reported.is_empty() {
        return;
    }
    let mut messages = shared.messages();
    // A daemon handing its panes over writes no more messages: the next one has read the store.
    // What it was told is dropped, which leaves the messages unread.
    if messages.handing_over {
        return;
    }
    for report in reported {
        match report {
            PromptReport::Submitted { pane, id, prompt } => {
                if let Some(carried) = messages.carried.get_mut(&pane)
                    && prompt.contains(carried.line.trim())
                {
                    carried.submitted = Some(id);
                    carried.other_accepted = false;
                }
            }
            PromptReport::Accepted { pane, id } => {
                let Some(carried) = messages.carried.get_mut(&pane) else {
                    continue;
                };
                if carried.submitted.as_deref() != Some(id.as_str()) {
                    carried.other_accepted = true;
                    continue;
                }
                let Carried { name, group, seq, .. } =
                    messages.carried.remove(&pane).expect("found above");
                match messages.service.read_carried(&name, &group, seq) {
                    Ok(read) => log::info(
                        "msg.ring.carried_accepted",
                        fields! {
                            "pane" => pane, "name" => name, "group" => group, "seq" => seq,
                            "read" => read,
                        },
                    ),
                    Err(error) => super::kept_nothing(&error),
                }
            }
        }
    }
}

fn left_return_queued(pane: &str, left: &Left, at_work: bool) {
    match &left.of {
        LeftOf::Ring(wake) => log::info(
            "msg.ring.left_return_queued",
            fields! {
                "name" => wake.name,
                "group" => wake.notice.group,
                "pane" => pane,
                "presses" => if at_work { left.presses_at_work } else { left.presses },
                "at_work" => at_work,
            },
        ),
        LeftOf::Line => log::info(
            "msg.line.left_return_queued",
            fields! { "pane" => pane, "presses" => left.presses },
        ),
    }
}

fn left_unsent(pane: &str, left: &Left) {
    let (event, impact) = match &left.of {
        LeftOf::Ring(_) => (
            "msg.ring.left_unsent",
            "its text stays in the agent's prompt, so every later wake for the pane is held; it \
             is taken back once its messages are read",
        ),
        LeftOf::Line => (
            "msg.line.left_unsent",
            "its text stays in the agent's prompt, so every later wake for the pane is held",
        ),
    };
    log::warn(
        event,
        fields! {
            "pane" => pane,
            "presses" => left.presses,
            "impact" => impact,
            "check" => "what the pane shows: whether its harness takes a Return at its prompt at \
                        all, or something drawn over the prompt swallows it; a Return pressed in \
                        the pane sends the line",
        },
    );
}

/// The last of the Returns pressed for a ring left in the prompt of an agent at work, while it
/// works, has been pressed.
fn left_unsent_at_work(pane: &str, left: &Left) {
    let LeftOf::Ring(wake) = &left.of else { return };
    log::warn(
        "msg.ring.left_unsent_at_work",
        fields! {
            "name" => wake.name,
            "group" => wake.notice.group,
            "pane" => pane,
            "presses" => left.presses_at_work,
            "impact" => "the turn it was typed into does not take it unless somebody presses \
                         Return in the pane; Return is pressed for it again once its agent is \
                         idle, and a stall notice says it sits unsent",
            "check" => "what the pane shows: whether its harness takes a Return at its prompt \
                        while it works, or something drawn over the prompt swallows it",
        },
    );
}

/// Says how long a pane that had yet to settle held a wake, once the rule that did no longer does.
fn settled(name: &str, group: &str, hold: &Hold, now: Moment) {
    log::info(
        "msg.ring.settled",
        fields! {
            "name" => name,
            "pane" => hold.pane,
            "group" => group,
            "why" => hold.rule.why(),
            "held_ms" => now.saturating_duration_since(hold.since).as_millis(),
        },
    );
}

fn waits(wake: &Wake, why: &str) {
    // Debug: a draft left in a prompt is looked at again every few seconds.
    log::debug("msg.ring.waits", fields! { "name" => wake.name, "why" => why });
}

/// [`waits`], for a prompt the screen does not show, with what the rules made of the screen:
/// which of its causes held the wake is otherwise lost once the screen is redrawn.
fn waits_unseen(wake: &Wake, unseen: &Unseen, judged: &Judged) {
    log::debug(
        "msg.ring.waits",
        fields! {
            "name" => wake.name,
            "why" => unseen.why(),
            "rule" => judged.rule.as_deref().unwrap_or_default(),
            "shape" => judged.shape,
            "title" => judged.title,
        },
    );
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedDoorbell {
    pending: Vec<Wake>,
    untried: BTreeSet<(String, String)>,
    rung: Vec<Rung>,
    left: HashMap<String, Left>,
    last_rung: HashMap<String, Left>,
    carried: HashMap<String, Carried>,
    before: HashMap<String, Option<Activity>>,
    /// The panes whose next agent is owed a wake. `None` from a daemon too old to send it, which
    /// is not the same as owing nobody.
    #[serde(default)]
    pub(crate) missed: Option<BTreeSet<String>>,
}

impl SavedDoorbell {
    pub(crate) fn restore_waits(&mut self, shared: &Shared) {
        for rung in &mut self.rung {
            let notice = &rung.wake.notice;
            rung.wait = Some(waits::MessageWait::for_notice(
                shared,
                &rung.wake.name,
                &notice.group,
                notice.first,
                notice.last,
            ));
        }
    }
}

impl Messages {
    pub(crate) fn save_doorbell(&self) -> SavedDoorbell {
        SavedDoorbell {
            pending: self.pending.clone(),
            untried: self.untried.clone(),
            rung: self.rung.clone(),
            left: self.left.clone(),
            last_rung: self.last_rung.clone(),
            carried: self.carried.clone(),
            before: self.before.clone(),
            missed: Some(self.service.missed().clone()),
        }
    }

    pub(crate) fn adopt_doorbell(&mut self, saved: SavedDoorbell) {
        self.pending = saved.pending;
        self.untried = saved.untried;
        self.rung = saved.rung;
        self.left = saved.left;
        self.last_rung = saved.last_rung;
        self.carried = saved.carried;
        self.before = saved.before;
    }

    /// Takes up the panes whose next agent is owed a wake, `open` being the panes handed over.
    pub(crate) fn adopt_missed(
        &mut self,
        missed: Option<BTreeSet<String>>,
        open: &BTreeSet<String>,
    ) {
        self.service.adopt_missed(missed, |pane| open.contains(pane));
    }

    pub(crate) fn owns_prompt_input(&self, pane: &str) -> bool {
        holds_a_ring(self, pane)
            || self.left.contains_key(pane)
            || self.last_rung.contains_key(pane)
    }
}

/// A post's first attempt to ring, with the channel for its routing outcome.
#[derive(Debug)]
pub(super) struct RingRequest {
    pub(super) wakes: Vec<Wake>,
    pub(super) reply: Sender<Vec<Came>>,
}

/// The thread's handle, so a post or a change in a pane's agent can wake it.
#[derive(Debug, Default)]
pub(crate) struct Doorbell {
    thread: OnceLock<Thread>,
    round: Round,
    typing: Mutex<()>,
}

impl Doorbell {
    /// Starts the thread. Once, after the shared state is whole, since the thread reads it.
    pub(crate) fn start(&self, shared: Weak<Shared>) {
        let (round, entry) = (self.round.clone(), self.round.start());
        let started = std::thread::Builder::new().name("doorbell".to_string()).spawn(move || {
            entry.here();
            run(&shared, &round);
        });
        match started {
            Ok(handle) => {
                let _ = self.thread.set(handle.thread().clone());
            }
            Err(error) => log::error(
                "msg.doorbell.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "an agent in a pane that was busy when a message came for it is \
                                 not rung once it is idle, and is not woken again after going \
                                 idle with messages unread",
                    "check" => "whether the daemon is out of threads",
                },
            ),
        }
    }

    /// Lets a pass put back the rings it was checking before the handoff captures them.
    pub(crate) fn freeze(&self, shared: &Shared, within: Duration) -> bool {
        let deadline = clock::machine_now() + within;
        loop {
            match self.typing.try_lock() {
                Ok(_pass) => {
                    shared.messages().handing_over(true);
                    return true;
                }
                Err(std::sync::TryLockError::WouldBlock) if clock::machine_now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return false,
            }
        }
    }

    /// Something may be ready to ring.
    pub(crate) fn nudge(&self) {
        settle::handed_off();
        self.unpark();
    }

    pub(super) fn initial_outcomes(&self, reply: &Receiver<Vec<Came>>) -> Option<Vec<Came>> {
        let thread = self.thread.get()?;
        if thread.id() == std::thread::current().id() {
            return None;
        }
        // If this pass is busy, the post can answer deferred and leave the wake queued.
        let _away = settle::away();
        reply.recv_timeout(SETTLE).ok()
    }

    fn unpark(&self) {
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn visit(&self) -> settle::Came<'_> {
        let asked = self.round.ask(false);
        self.unpark();
        Box::new(move || self.round.came_round(asked))
    }
}

fn run(shared: &Weak<Shared>, round: &Round) {
    let mut lines = Lines::default();
    let mut moving = Moving::new();
    let mut parents = Parents::default();
    let mut waits = Waits::new();
    let mut telling = super::holding::Telling::default();
    // The first look is at once: a daemon that starts may already hold wakes to ring again.
    let mut sleep = Duration::ZERO;
    loop {
        std::thread::park_timeout(round.nap(sleep));
        let begun = round.begin();
        let Some(shared) = shared.upgrade() else { return };
        // Before the look, which may return early: a prompt accepted once all is quiet still
        // counts its carried message read.
        read_accepted(&shared);
        super::peer::tell_attended(&shared);
        // Give a close queued for this rest the pane before another wake starts a turn.
        let next_close = shared.lock().close_at_rest();
        // Before the look, so a ring it would make about a pane its agent has just closed is
        // dropped rather than typed.
        super::holding::record_pane_closes(&shared);
        {
            let _pass = poison::lock(&shared.doorbell.typing, "daemon.doorbell.typing");
            sleep = look(&shared, &mut lines, &mut moving);
        }
        sleep = sleep.min(super::wake_untried(&shared));
        // On every wake rather than a clock of its own: every change in an agent wakes it.
        sleep = sleep.min(parents::look(&shared, &mut parents));
        // After the parents look, which says whose parent would hear of a stall.
        let holdings_for_plugins = super::holding::look(&shared, &parents, &mut telling);
        // After holdings are populated for running plugins, so a plugin woken by `person.reach` or
        // by its initial watch pass on startup, handoff, or re-enable never observes
        // `person.in_reach == true` with an empty holdings table.
        if holdings_for_plugins {
            let panes = Panes::attending(shared.lock().attended());
            let feed = shared.plugins.feed();
            let now = clock::now_ms();
            let mut messages = shared.messages();
            let Messages { service, helper_facts, .. } = &mut *messages;
            helper_facts.observe_person_reach(&panes, service, &feed, now);
        } else {
            shared.messages().helper_facts.person_in_reach = false;
        }
        // Before the next look, so a wait it ends wakes its agent on the same pass.
        sleep = sleep.min(waits::look(&shared, &mut waits));
        super::lost_prompts::look(&shared, &parents);
        sleep = sleep.min(crate::attention::look(&shared));
        if let Some(wait) = next_close {
            sleep = sleep.min(wait);
        }
        if !sleep.is_zero() {
            round.end(begun);
        }
    }
}

/// Types the panes' names wanted in their agents' sessions, rings what may be rung, and says how
/// long to sleep before looking again.
fn look(shared: &Arc<Shared>, lines: &mut Lines, moving: &mut Moving) -> Duration {
    let (quiet, handing_over) = standing(shared);
    if handing_over {
        return LOOK_AGAIN;
    }
    if quiet && lines.is_empty() && !shared.lock().wants_typing() {
        shared.messages().before.clear();
        return IDLE;
    }
    let mut next = None;
    let panes = Panes::of(shared);
    if !panes.awaiting_manifests().is_empty() {
        note_agentless(&mut shared.messages(), &panes);
        return crate::control::MANIFESTS_PATIENCE;
    }
    // Apply any prompt acceptance recorded before or with the pane states `panes` just observed,
    // so `went_idle` never re-rings a carried message accepted in the same Stop report.
    read_accepted(shared);
    // First, so that a ring looking at the same pane sees the rename's write and waits it out.
    moving.retain(|pane, _| panes.exists(pane));
    // Before and after: one that has just ended may have kept a line of another kind waiting, which
    // is typed before a ring.
    let mut with_a_line = lines.panes();
    let rung_panes =
        shared.messages().rung.iter().map(|rung| pane_of(&rung.wake).to_string()).collect();
    type_lines(shared, &panes, lines, moving, &mut next, &rung_panes);
    with_a_line.extend(lines.panes());
    if quiet {
        shared.messages().before.clear();
        return until(next, false);
    }
    let mut taken = Vec::new();
    let (due, behind, unfound) = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return LOOK_AGAIN;
        }
        forget_gone(&mut messages, &panes);
        agents_found(&mut messages, &panes);
        went_idle(&mut messages, &panes);
        let (ringing, behind, unfound) = ready_wakes(&mut messages, &panes, moving, &mut next);
        let initial = std::mem::take(&mut messages.initial_rings);
        take_in_hand(&mut messages, ringing.iter().map(|(wake, _)| wake));
        take_in_hand(&mut messages, initial.iter().flat_map(|request| &request.wakes));
        let pressing =
            unanswered_rings(&mut messages, &panes, clock::now(), moving, &mut next, &mut taken);
        (Due { ringing, initial, pressing }, behind, unfound)
    };
    for wait in taken {
        wait.finish(shared);
    }
    check_compaction_holds(shared, behind);
    deliver(shared, &panes, moving, with_a_line, due, &mut next);
    tell_held(shared);
    until(next, unfound)
}

fn ready_wakes(
    messages: &mut Messages,
    panes: &Panes,
    moving: &mut Moving,
    next: &mut Option<Moment>,
) -> (Reaching, Reaching, bool) {
    let now = clock::now();
    let mut ringing = Reaching::new();
    let mut behind = Vec::new();
    let mut unfound = false;
    let mut held_before = std::mem::take(&mut messages.settling);
    for mut wake in std::mem::take(&mut messages.pending) {
        let Via::Pane(pane) = &wake.via else { continue };
        // Forgotten since: its group was paused, its pane closed, or it read. Resuming the group
        // or reopening the pane wakes it afresh.
        let why = if !messages.service.woken_for(&wake.name, &wake.notice.group) {
            let closed = !panes.exists(pane) && panes.doorbell(pane) == Ringable::NoAgent;
            Some(if closed { "the pane closed" } else { "no longer woken" })
        } else if let Some(notice) = messages.service.refresh_notice(&wake.name, &wake.notice) {
            wake.notice = notice;
            None
        } else {
            Some("its batch no longer holds unread messages")
        };
        if let Some(why) = why {
            ring_dropped(&wake, pane, why);
            continue;
        }
        if messages.service.hooked(&wake.name, clock::now_ms(), panes) {
            if let Some(answered) = messages.service.hand_to_wait(&wake.name, &wake.notice) {
                log::info(
                    "msg.ring.handed_to_wait",
                    fields! { "name" => wake.name, "group" => wake.notice.group },
                );
                messages.end_waits(&[answered]);
                continue;
            }
            // What its hooks do not read at work is rung once the agent is idle, as new.
            messages.service.left_to_hooks(&wake.name, &wake.notice.group);
            ring_dropped(&wake, pane, "its hooks fetch it");
            continue;
        }
        let dropped = match (panes.get(pane), panes.doorbell(pane)) {
            (Some(seen), Ringable::Rings) if compaction_before_wake(seen).is_some() => {
                behind.push((wake.clone(), seen.clone()));
                waits(&wake, "a compaction, or the prompt it is to be followed by, goes first");
                sooner(next, now + LOOK_AGAIN);
                messages.pending.push(wake);
                continue;
            }
            (Some(seen), Ringable::Rings) => {
                let since = moving_since(moving, pane, seen, now);
                match may_ring(seen, now, is_urgent(&wake), since) {
                    Now::Ring => ringing.push((wake, seen.clone())),
                    Now::At(at, rule) => {
                        let key = (wake.name.clone(), wake.notice.group.clone());
                        let hold = held_before
                            .remove(&key)
                            .filter(|before| before.rule == rule)
                            .unwrap_or_else(|| Hold { pane: pane.clone(), rule, since: now });
                        messages.settling.insert(key, hold);
                        sooner(next, at);
                        messages.pending.push(wake);
                    }
                    Now::AtIdle | Now::Unblocked | Now::Reading => {
                        messages.pending.push(wake);
                    }
                }
                continue;
            }
            (_, Ringable::AgentToCome) => {
                unfound = true;
                messages.pending.push(wake);
                continue;
            }
            (_, Ringable::NoPrompt) => "its agent's prompt cannot be read",
            (_, Ringable::Rings | Ringable::NoAgent) if panes.exists(pane) => {
                "no agent is in its pane, and none is coming"
            }
            _ => "the pane closed",
        };
        ring_dropped(&wake, pane, dropped);
    }
    for ((name, group), hold) in held_before {
        settled(&name, &group, &hold, now);
    }
    (ringing, behind, unfound)
}

/// The queued compaction step that must be typed before a wake, as a clause for the notice.
///
/// The typist types those only at an idle agent's empty prompt, while an urgent wake may be
/// typed as soon as the agent reads idle and its screen still shows work, and a harness that
/// queues what is typed at work sends it as the turn ends: either way the message would reach the
/// agent before the prompt it was told to carry on with after compacting. A compaction not yet
/// typed into an agent at work holds nothing, since an urgent wake is for the turn running now.
pub(super) fn compaction_before_wake(seen: &Seen) -> Option<&'static str> {
    let step = seen.compact.as_ref()?;
    if step.follow_up {
        Some("the prompt after compaction is queued ahead of it")
    } else if seen.activity != Some(Activity::Working) {
        Some("a compaction is queued ahead of it")
    } else {
        None
    }
}

/// Records what holds a compaction's prompt and lets a waiting wake re-arm a line left there.
fn check_compaction_holds(shared: &Shared, behind: Vec<(Wake, Seen)>) {
    for (wake, seen) in behind {
        let pane = pane_of(&wake);
        let held = match prompt::look(&seen.io, &seen.agent, &shared.detecting, false) {
            AtPrompt::Empty { .. } => None,
            AtPrompt::Holds(draft) => {
                rearm_left(shared, &wake, &seen, &draft);
                Some(Held::Draft)
            }
            AtPrompt::Not(unseen, judged) => Some(Held::Unseen(unseen, judged)),
        };
        let mut messages = shared.messages();
        if let Some(held) = held {
            messages.held.insert(pane.to_string(), held);
        } else {
            messages.held.remove(pane);
        }
    }
}

/// Puts on each pane's record why the wake waiting for its agent is held, while one waits, so
/// that `zeno window` says it as `zeno msg who` does.
fn tell_held(shared: &Shared) {
    let held: HashMap<String, String> = {
        let messages = shared.messages();
        messages
            .held
            .iter()
            .filter(|(pane, _)| messages.pending.iter().any(|wake| pane_of(wake) == pane.as_str()))
            .map(|(pane, held)| (pane.clone(), held.why().into_owned()))
            .collect()
    };
    shared.lock().wakes_held(&held);
}

fn ring_dropped(wake: &Wake, pane: &str, why: &str) {
    log::info("msg.ring.dropped", fields! { "name" => wake.name, "pane" => pane, "why" => why });
}

/// Notes each pane with no agent, all a look may do while an agent handed over waits for the
/// manifests. Read as gone, that agent would lose the ring it has yet to take, and be rung again
/// for the same messages once found. One that starts meanwhile in a pane noted here is found by
/// [`agents_found`], so a pane stays noted if its agent is named as the manifests load.
fn note_agentless(messages: &mut Messages, panes: &Panes) {
    let awaiting = panes.awaiting_manifests();
    for pane in panes.open().filter(|pane| !awaiting.contains(*pane)) {
        messages.ringable.insert(pane.clone(), panes.doorbell(pane));
    }
}

/// Wakes the participants of each pane whose agent could not be rung at the last look, or when a
/// post last looked for it, and can now, for what they still have unread: a wake for them while no
/// agent was there was dropped or never made, and nothing else would ring the agent started or
/// found since (MIP-4, section 14; Fencil:
/// messaging-participant-identity-and-panes).
fn agents_found(messages: &mut Messages, panes: &Panes) {
    let now: HashMap<String, Ringable> =
        panes.open().map(|pane| (pane.clone(), panes.doorbell(pane))).collect();
    let found: Vec<String> = now
        .iter()
        .filter(|(pane, ringable)| {
            **ringable == Ringable::Rings
                && (messages.ringable.get(*pane).is_some_and(|was| *was != Ringable::Rings)
                    || messages.service.missed().contains(*pane))
        })
        .map(|(pane, _)| pane.clone())
        .collect();
    messages.ringable = now;
    for pane in found {
        let wakes = messages.service.agent_found(&pane, panes);
        for wake in wakes {
            if !messages.wakes_for(&wake.name, &wake.notice.group) {
                log::info(
                    "msg.ring.agent_found",
                    fields! { "name" => wake.name, "pane" => pane, "group" => wake.notice.group },
                );
                messages.pending.push(wake);
            }
        }
    }
}

/// Records the wakes a look is about to ring without the lock, which no other list holds
/// meanwhile, as still on their way; [`deliver`] lets them go.
fn take_in_hand<'a>(messages: &mut Messages, ringing: impl Iterator<Item = &'a Wake>) {
    messages.in_hand.extend(ringing.map(|wake| (wake.name.clone(), wake.notice.group.clone())));
}

/// Forgets the rings left in panes that have closed, and what held a pane's wake last look once
/// no wake waits there.
fn forget_gone(messages: &mut Messages, panes: &Panes) {
    messages.left.retain(|pane, _| panes.exists(pane));
    messages.last_rung.retain(|pane, _| panes.exists(pane));
    messages.carried.retain(|pane, _| panes.exists(pane));
    let Messages { held, pending, .. } = messages;
    held.retain(|pane, _| pending.iter().any(|wake| pane_of(wake) == pane));
}

/// Types the panes' names wanted in their sessions and the compactions wanted of their agents.
///
/// A pane is typed one line at a time: one that the other kind of line was typed into and not yet
/// seen through waits. `queue` writes later, so a line typed this look is not yet input another
/// look at the same pane could see.
fn type_lines(
    shared: &Shared,
    panes: &Panes,
    lines: &mut Lines,
    moving: &mut Moving,
    next: &mut Option<Moment>,
    rung: &HashSet<String>,
) {
    let Lines { renaming, compacting, readying } = lines;
    let busy: HashSet<String> =
        compacting.keys().chain(readying.keys()).chain(rung).cloned().collect();
    renames::look(shared, panes, &busy, clock::now(), renaming, moving, next);
    let busy: HashSet<String> =
        renaming.keys().chain(readying.keys()).chain(rung).cloned().collect();
    compacts::look(shared, panes, &busy, clock::now(), compacting, moving, next);
    let busy: HashSet<String> =
        renaming.keys().chain(compacting.keys()).chain(rung).cloned().collect();
    ready_lines::look(shared, panes, &busy, clock::now(), readying, moving, next);
}

/// The lines typed into prompts and not yet seen through, by kind and then by pane.
#[derive(Default)]
struct Lines {
    renaming: Typing,
    compacting: Compacting,
    readying: Readying,
}

impl Lines {
    fn is_empty(&self) -> bool {
        self.renaming.is_empty() && self.compacting.is_empty() && self.readying.is_empty()
    }

    fn panes(&self) -> HashSet<String> {
        let Self { renaming, compacting, readying } = self;
        renaming.keys().chain(compacting.keys()).chain(readying.keys()).cloned().collect()
    }
}

struct Due {
    ringing: Reaching,
    initial: Vec<RingRequest>,
    pressing: Vec<Pressing>,
}

/// Settles the lines left in prompts, then rings and presses Return for what a look found due,
/// with no lock held, and says through `next` when to look again.
///
/// No pane this look has typed into is rung until another look: those with a line, `typed_into`, or
/// with one settled here. Whether each may be rung was decided before that, and another thread
/// writes what is typed, so its pane may not show it yet.
fn deliver(
    shared: &Arc<Shared>,
    panes: &Panes,
    moving: &mut Moving,
    mut typed_into: HashSet<String>,
    due: Due,
    next: &mut Option<Moment>,
) {
    let Due { ringing, initial, pressing } = due;
    let settled = settle_left(shared, panes, moving, next);
    if !settled.is_empty() {
        test_hold::wait(test_hold::RING);
    }
    typed_into.extend(settled);
    let (later, ringing): (Reaching, Reaching) =
        ringing.into_iter().partition(|(wake, _)| typed_into.contains(pane_of(wake)));
    if !later.is_empty() {
        let later = later.into_iter().map(|(wake, _)| wake).collect();
        put_back(&mut shared.messages().pending, later);
        sooner(next, clock::now() + QUIET);
    }
    // Before anything is rung: a ring it keeps is back among those not yet taken, which hold
    // their panes' wakes, and one it finds taken no longer does.
    if press_again(shared, pressing) {
        sooner(next, clock::now() + ANSWER);
    }
    for RingRequest { wakes, reply } in initial {
        let came = wakes
            .into_iter()
            .map(|wake| {
                let pane = pane_of(&wake);
                if let Some(seen) = panes.get(pane)
                    && !typed_into.contains(pane)
                    && compaction_before_wake(seen).is_none()
                    && may_ring(seen, clock::now(), is_urgent(&wake), None) == Now::Ring
                {
                    return ring_due(shared, wake, seen);
                }
                put_back(&mut shared.messages().pending, vec![wake]);
                shared.doorbell.nudge();
                Came::Waits(None)
            })
            .collect::<Vec<_>>();
        after_ringing(&came, next);
        let _ = reply.send(came);
    }
    for (wake, seen) in ringing {
        after_ringing(&[ring_due(shared, wake, &seen)], next);
    }
    shared.messages().in_hand.clear();
}

fn after_ringing(came: &[Came], next: &mut Option<Moment>) {
    // A ring is looked at again once it is due its Return, or a Return pressed again; nothing
    // announces a draft being cleared, so a prompt that held one is looked at again too.
    if came.contains(&Came::Rang) {
        sooner(next, clock::now() + SETTLE);
    }
    if came.iter().any(|came| matches!(came, Came::Waits(_))) {
        sooner(next, clock::now() + LOOK_AGAIN);
    }
}

/// Whether no wake is waiting to be rung, pressed again or woken once more, and whether a handoff
/// is under way.
fn standing(shared: &Shared) -> (bool, bool) {
    let messages = shared.messages();
    let missed = messages.service.missed().clone();
    let quiet = messages.pending.is_empty()
        && messages.initial_rings.is_empty()
        && messages.rung.is_empty()
        && messages.service.watched().is_empty()
        && !messages.left.values().any(|left| left.wants_look(&messages));
    let handing_over = messages.handing_over;
    drop(messages);
    if missed.is_empty() {
        return (quiet, handing_over);
    }
    // A post that found no agent leaves nothing waiting to be rung, and its pane may have one now
    // that can be.
    let manifests = shared.detecting.manifests();
    let (found, gone) = {
        let session = shared.lock();
        let found = missed.iter().filter_map(|pane| session.agent_in(pane)).any(|agent| {
            manifests.as_ref().is_some_and(|known| known.reads_prompt(&Agent::new(agent)))
        });
        let gone: Vec<String> =
            missed.into_iter().filter(|pane| !session.is_open_or_reopenable(pane)).collect();
        (found, gone)
    };
    if !gone.is_empty() {
        shared.messages().service.forget_missed(&gone);
    }
    (quiet && !found, handing_over)
}

/// How long to sleep before looking again at `next`, or with nothing due, at an agent
/// `unfound` that may yet come to a pane.
fn until(next: Option<Moment>, unfound: bool) -> Duration {
    match next {
        Some(next) => next.saturating_duration_since(clock::now()).min(LOOK_AGAIN),
        None if unfound => LOOK_AGAIN,
        None => IDLE,
    }
}

/// Wakes once more each agent that went idle since the last look with what it was woken for
/// still unread, and rings what its hooks were left to hand over once they no longer will.
fn went_idle(messages: &mut Messages, panes: &Panes) {
    let watched = messages.service.watched();
    messages.before.retain(|name, _| watched.iter().any(|(watched, _)| watched == name));
    for (name, pane) in watched {
        let activity = panes.get(&pane).and_then(|seen| seen.activity);
        let was = messages.before.insert(name.clone(), activity).flatten();
        let went_idle = matches!(was, Some(Activity::Working | Activity::Blocked))
            && activity == Some(Activity::Idle);
        if !went_idle {
            let lapsed = messages.service.hooks_lapsed(&name, panes, clock::now_ms());
            put_back(&mut messages.pending, lapsed);
            continue;
        }
        // A wake still in the queue has its first ring ahead of it.
        let unrung = messages
            .pending
            .iter()
            .chain(messages.initial_rings.iter().flat_map(|request| &request.wakes));
        let (wakes, unsaved) = messages.service.went_idle(&name, panes, clock::now_ms(), |group| {
            !unrung.clone().any(|wake| wake.name == name && wake.notice.group == group)
        });
        // A handoff holds the store on purpose, and says so itself; nothing failed.
        if let Some(error) = unsaved.filter(|_| !messages.handing_over) {
            super::kept_nothing(&zeno_msg::Refusal::Store { error });
        }
        messages.pending.extend(wakes);
    }
}

/// Keeps the rings not yet taken, and takes out those due their Return, or a Return pressed
/// again. A ring whose agent went to work was taken; one pressed as often as it may be ends. One
/// read, whether before its Return or after one its agent never took, may still be in the prompt,
/// and is taken back. An urgent ring may have been typed at work, so going to work says nothing about it: its
/// agent's prompt is looked at once it is due, and an empty one means it was taken. One whose
/// Return is still to come is not taken by anything its agent does meanwhile, a dialog least of
/// all: only its prompt holding it can say what the Return would send.
fn unanswered_rings(
    messages: &mut Messages,
    panes: &Panes,
    now: Moment,
    moving: &mut Moving,
    next: &mut Option<Moment>,
    taken: &mut Vec<waits::MessageWait>,
) -> Vec<Pressing> {
    let mut pressing = Vec::new();
    for rung in std::mem::take(&mut messages.rung) {
        let Via::Pane(pane) = rung.wake.via.clone() else { continue };
        let Some(seen) = panes.get(&pane) else { continue };
        // What was typed waits in its terminal, unread, which is neither taken nor worth a
        // Return pressed again: the agent was rung for nothing until it reads.
        if seen.activity == Some(Activity::Stuck) {
            ended(messages, &rung, "its program has stopped reading its input", false);
            continue;
        }
        let urgent = is_urgent(&rung.wake);
        // Read, or its group paused. One still waiting for its Return is in the prompt, unsent,
        // whatever its agent read: forgotten there, the next thing anybody types is added to it.
        let read = batch_changed(messages, &rung.wake);
        // Gone to work, or to a dialog: taken, most likely. But a turn can start from something
        // other than the ring - a hook, a background task ending - and leave the ring in its
        // prompt, unsent, as Claude Code has been seen to; so it is left, for its Return to be
        // pressed again if it is still there once its agent is idle ([`settle_left`]).
        if rung.returned && waits_for(seen.activity, urgent).is_some() {
            messages.left.insert(pane.clone(), Left::ring(&rung, false));
            if seen.activity == Some(Activity::Working)
                && let Some(wait) = rung.wait
            {
                taken.push(wait);
            }
            continue;
        }
        // Read with its agent still where a ring finds it: its Return may never have reached the
        // agent, so its text may still be in the prompt, where the next Return anybody presses
        // would send it. Looked at now, not once due.
        if rung.returned && read {
            pressing.push(Pressing { rung, seen: seen.clone(), unneeded: true });
            continue;
        }
        let due = rung.at + if rung.returned || rung.covered { ANSWER } else { SETTLE };
        if rung.returned && rung.presses >= PRESSES && due <= now {
            let unsent = !read
                && !rung.at_work
                && seen.io.someone_typed_at().is_none_or(|typed| typed < rung.typed)
                && rung.agent_pid.is_none_or(|pid| seen.io.matches_prompt_agent(pid));
            ended(messages, &rung, "Return was pressed for it as often as it may be", unsent);
            continue;
        }
        // A ring's own typing starts the quiet period; before its Return, anybody else's ends it
        // ([`press_again`]), so it is not waited out.
        let settled = if rung.returned {
            may_ring(seen, now, urgent, moving_since(moving, &pane, seen, now))
        } else {
            Now::Ring
        };
        let at = if due > now {
            due
        } else if let Now::At(quiet, _) = settled {
            quiet
        } else {
            pressing.push(Pressing { rung, seen: seen.clone(), unneeded: read });
            continue;
        };
        sooner(next, at);
        messages.rung.push(rung);
    }
    messages.pressing = pressing.iter().map(|due| pane_of(&due.rung.wake).to_string()).collect();
    pressing
}

/// Presses Return for each ring whose text sits unsent in its agent's prompt, and nothing else
/// there, which is all such a Return can send: a ring typed at work, due its first, or one
/// whose Return was not taken. A prompt holding anything more, or not showing at all, ends the
/// ring; an empty one means the ring was sent, or cleared. A ring typed at work and not yet
/// returned is kept instead while its prompt does not show: a dialog that opened over it may
/// close again. Called with no lock held; true when any was pressed or kept.
fn press_again(shared: &Shared, pressing: Vec<Pressing>) -> bool {
    let mut pressed = Vec::new();
    let mut left_after_empty = Vec::new();
    let mut ending: Vec<(Rung, Cow<'static, str>)> = Vec::new();
    for Pressing { mut rung, seen, unneeded } in pressing {
        // Before the screen, which can lag what was typed: an agent slow to paint, or this
        // daemon's copy behind, shows the ring alone over words that a Return would send.
        if seen.io.someone_typed_at().is_some_and(|typed| typed >= rung.typed) {
            end_wake(
                &mut shared.messages(),
                &rung,
                "something was typed into its pane after it was rung",
                false,
            );
            continue;
        }
        if rung.agent_pid.is_some_and(|pid| !seen.io.matches_prompt_agent(pid)) {
            end_wake(&mut shared.messages(), &rung, "its pane is running a different agent", false);
            continue;
        }
        let text = rung.text.clone();
        let looked = prompt::look(&seen.io, &seen.agent, &shared.detecting, is_urgent(&rung.wake));
        if unneeded {
            take_back(shared, rung, &seen, looked, &mut pressed, &mut ending);
            continue;
        }
        match looked {
            AtPrompt::Holds(held) if prompt::is_only(&held, &text) => {
                let messages = shared.messages();
                if batch_changed(&messages, &rung.wake) {
                    drop(messages);
                    take_back(
                        shared,
                        rung,
                        &seen,
                        AtPrompt::Holds(held),
                        &mut pressed,
                        &mut ending,
                    );
                    continue;
                }
                let queued = seen.io.queue(Input::RingReturn { ring_typed_at: rung.typed });
                drop(messages);
                if !queued {
                    ending.push((rung, "its pane would not take the Return".into()));
                    continue;
                }
                record_return(&mut rung);
                pressed.push(rung);
            }
            AtPrompt::Empty { .. } if !rung.returned && rung.blank < PRESSES => {
                rung.blank += 1;
                rung.at = clock::now();
                pressed.push(rung);
            }
            AtPrompt::Empty { .. } if !rung.returned => {
                ending.push((
                    rung,
                    "its prompt stayed empty, and its Return was never pressed".into(),
                ));
            }
            // An empty prompt can mean the agent took the ring or has yet to paint it. Bytes
            // still waiting in the terminal keep the ring in flight. Otherwise let the next
            // wake through and check for a late draw during one retry window.
            AtPrompt::Empty { .. } => {
                if seen.io.unread_bytes().is_none_or(|bytes| bytes == 0) {
                    let now = clock::now();
                    let left = Left {
                        pressed: Some(now),
                        check_paint_until: Some(now + ANSWER * u32::from(PRESSES)),
                        ..Left::ring(&rung, false)
                    };
                    left_after_empty.push((pane_of(&rung.wake).to_string(), left));
                    if let Some(wait) = rung.wait {
                        wait.finish(shared);
                    }
                    continue;
                }
                if rung.unread >= PRESSES {
                    ending.push((rung, "it waited unread in its pane's terminal".into()));
                } else {
                    rung.unread += 1;
                    rung.at = clock::now();
                    pressed.push(rung);
                }
            }
            AtPrompt::Holds(_) => ending.push((rung, "its prompt holds more than the ring".into())),
            AtPrompt::Not(unseen, judged) if !rung.returned => {
                pressed.push(covered(rung, &unseen, &judged));
            }
            // Its Return was pressed and its agent is at work, on a screen that does not show
            // its prompt: taken, as far as anything can say.
            AtPrompt::Not(Unseen::AtWork, _) => went_to_work(shared, rung),
            AtPrompt::Not(unseen, _) => ending.push((rung, unseen.why())),
        }
    }
    let any = !pressed.is_empty() || !left_after_empty.is_empty();
    let mut messages = shared.messages();
    messages.pressing.clear();
    messages.rung.extend(pressed);
    messages.left.extend(left_after_empty);
    for (rung, why) in &ending {
        ended(&mut messages, rung, why, false);
    }
    any
}

fn record_return(rung: &mut Rung) {
    let event = if rung.returned {
        rung.presses += 1;
        "msg.ring.retry_return_queued"
    } else {
        "msg.ring.return_queued"
    };
    rung.returned = true;
    rung.at = clock::now();
    log::info(
        event,
        fields! {
            "pane" => pane_of(&rung.wake),
            "name" => rung.wake.name,
            "group" => rung.wake.notice.group,
            "presses" => rung.presses,
        },
    );
}

/// Lets go of a ring typed with its Return whose agent's screen reads at work when its prompt is
/// looked for, though its state did not say so: a turn begun since its state was read, or an
/// urgent ring, which an agent at work does not end. It is left as a ring whose agent's state
/// went to work is ([`unanswered_rings`]), with the agent still counted woken: a turn that
/// started from something else leaves the ring in the prompt, and its Return is pressed again
/// once the agent is idle. Called with no lock held.
fn went_to_work(shared: &Shared, rung: Rung) {
    log::info(
        "msg.ring.left",
        fields! {
            "name" => rung.wake.name,
            "group" => rung.wake.notice.group,
            "returned" => rung.returned,
            "why" => Unseen::AtWork.why(),
        },
    );
    if let Via::Pane(pane) = &rung.wake.via {
        shared.messages().left.insert(pane.clone(), Left::ring(&rung, false));
    }
    if let Some(wait) = rung.wait {
        wait.finish(shared);
    }
}

/// Takes back a ring nobody needs any more: Backspace once for each character it typed, only at
/// a prompt holding that ring and nothing else, so nothing else is erased. A prompt already
/// empty was sent or cleared, and one holding more is left as it is. A returned ring with a
/// hidden prompt moves to the leftover check so a later wake can check the pane for itself.
fn take_back(
    shared: &Shared,
    mut rung: Rung,
    seen: &Seen,
    looked: AtPrompt,
    pressed: &mut Vec<Rung>,
    ending: &mut Vec<(Rung, Cow<'static, str>)>,
) {
    match looked {
        AtPrompt::Holds(held) if prompt::is_only(&held, &rung.text) => {
            let chars = prompt::as_typed(&rung.text).chars().count();
            if !seen.io.queue(Input::TakeBack { chars, ring_typed_at: rung.typed }) {
                ending.push((rung, "its pane would not take the Backspaces that erase it".into()));
                return;
            }
            retry_unread(shared, &rung.wake);
            log::info(
                "msg.ring.erase_queued",
                fields! {
                    "pane" => pane_of(&rung.wake),
                    "name" => rung.wake.name,
                    "group" => rung.wake.notice.group,
                    "chars" => chars,
                },
            );
        }
        AtPrompt::Empty { .. } if !rung.returned && rung.blank < PRESSES => {
            rung.blank += 1;
            rung.at = clock::now();
            pressed.push(rung);
        }
        AtPrompt::Empty { .. } if !rung.returned => retry_unread(shared, &rung.wake),
        AtPrompt::Empty { .. } => {}
        AtPrompt::Holds(_) => ending.push((rung, "its prompt holds more than the ring".into())),
        AtPrompt::Not(..) if rung.returned => {
            shared
                .messages()
                .left
                .insert(pane_of(&rung.wake).to_string(), Left::ring(&rung, false));
        }
        AtPrompt::Not(unseen, judged) => pressed.push(covered(rung, &unseen, &judged)),
    }
}

fn batch_changed(messages: &Messages, wake: &Wake) -> bool {
    let notice = &wake.notice;
    messages.service.notice_posts(&wake.name, &notice.group, notice.first, notice.last).count()
        as u64
        != notice.count
}

fn retry_unread(shared: &Shared, wake: &Wake) {
    let mut messages = shared.messages();
    let group = &wake.notice.group;
    if messages.service.woken_for(&wake.name, group)
        && !messages.wakes_for(&wake.name, group)
        && let Some(notice) = messages.service.refresh_notice(&wake.name, &wake.notice)
    {
        put_back(&mut messages.pending, vec![Wake { notice, ..wake.clone() }]);
        shared.doorbell.nudge();
    }
}

/// Keeps a ring whose Return is still to come while something hides its prompt, saying once
/// what does: nothing else would send the ring, and the screen is not kept.
fn covered(mut rung: Rung, unseen: &Unseen, judged: &Judged) -> Rung {
    if !rung.covered {
        log::info(
            "msg.ring.covered",
            fields! {
                "name" => rung.wake.name,
                "group" => rung.wake.notice.group,
                "why" => unseen.why(),
                "rule" => judged.rule.as_deref().unwrap_or_default(),
                "shape" => judged.shape,
                "title" => judged.title,
            },
        );
    }
    rung.covered = true;
    rung.at = clock::now();
    rung
}

/// Gives up a ring its agent never took, and forgets that the agent was woken for it, so the
/// next post there rings again rather than counting it woken. A ring typed at work is given up
/// and the agent still counted woken: whatever ended it - a person typing, a dialog, a screen
/// pushed aside - came while the agent works, and it is woken once more as it goes idle with the
/// message unread, which forgetting would lose.
fn ended(messages: &mut Messages, rung: &Rung, why: &str, unsent: bool) {
    if let Via::Pane(pane) = &rung.wake.via {
        // Pressed again only once its prompt was found holding it alone after its Return.
        messages.left.insert(pane.clone(), Left::ring(rung, unsent));
    }
    end_wake(messages, rung, why, unsent);
}

fn end_wake(messages: &mut Messages, rung: &Rung, why: &str, unsent: bool) {
    if rung.at_work {
        log::info(
            "msg.ring.left",
            fields! {
                "name" => rung.wake.name,
                "group" => rung.wake.notice.group,
                "returned" => rung.returned,
                "why" => why,
            },
        );
        return;
    }
    log::warn(
        "msg.ring.ended",
        fields! {
            "name" => rung.wake.name,
            "group" => rung.wake.notice.group,
            "presses" => rung.presses,
            "why" => why,
            "impact" => "the agent was rung and has neither gone to work nor read; it is not \
                         rung again until another post comes for it",
            "check" => "what the pane shows: the wake may sit unsent in the agent's prompt \
                        beside something typed after it",
        },
    );
    let (name, group) = (&rung.wake.name, &rung.wake.notice.group);
    let unsaved = if unsent {
        messages.service.unsent_ring(name, group)
    } else {
        messages.service.unwake(name, group)
    };
    if let Some(error) = unsaved {
        super::kept_nothing(&zeno_msg::Refusal::Store { error });
    }
}

pub(crate) fn sooner(next: &mut Option<Moment>, at: Moment) {
    *next = Some(next.map_or(at, |next| next.min(at)));
}

fn pane_of(wake: &Wake) -> &str {
    match &wake.via {
        Via::Pane(pane) => pane.as_str(),
        Via::WakeSocket(wake_socket) => wake_socket.socket.as_str(),
        Via::Human => zeno_msg::HUMAN,
    }
}

/// Says what came of a ring.
pub(crate) fn rang(wake: &Wake, took: bool) {
    let pane = pane_of(wake);
    if took {
        log::info(
            "msg.rang",
            fields! {
                "name" => wake.name,
                "pane" => pane,
                "group" => wake.notice.group,
                "again" => wake.notice.again,
            },
        );
    } else {
        log::warn(
            "msg.ring.failed",
            fields! {
                "name" => wake.name,
                "pane" => pane,
                "impact" => "the agent is not woken for these messages until it reads or \
                             goes idle again",
                "check" => "whether the pane's program has stopped reading its terminal, \
                            with its input queue full",
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_urgent_wake_waits_for_a_blocked_agent_to_be_unblocked_and_for_an_unread_one_to_be_idle() {
        assert_eq!(waits_for(Some(Activity::Blocked), true), Some(Now::Unblocked));
        assert_eq!(waits_for(None, true), Some(Now::AtIdle));
        assert_eq!(waits_for(Some(Activity::Working), true), None);
    }

    /// A ring left in the prompt of an agent at work is pressed again at doubling intervals, up
    /// to two minutes apart, and its presses cover a turn of about half an hour.
    #[test]
    fn a_ring_left_at_work_is_pressed_again_further_apart_each_time() {
        let spacings: Vec<u64> = (0..5).map(|n| at_work_spacing(n).as_secs()).collect();
        assert_eq!(spacings, [5, 10, 20, 40, 80]);
        assert_eq!(at_work_spacing(6), AT_WORK_SPACING_AT_MOST);
        assert_eq!(at_work_spacing(u8::MAX), AT_WORK_SPACING_AT_MOST);
        let covered: Duration = (0..AT_WORK_PRESSES).map(at_work_spacing).sum();
        assert!(covered >= Duration::from_mins(30), "{covered:?}");
        assert!(covered <= Duration::from_mins(45), "{covered:?}");
    }

    #[test]
    fn a_screen_is_moving_since_it_was_first_found_so_and_a_stale_note_starts_again() {
        let start = clock::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let first = noted(None, true, at(0)).unwrap();
        let renewed = noted(Some(first), true, at(4)).unwrap();
        assert_eq!(renewed.since, at(0), "noted again within a look");
        assert_eq!(
            noted(Some(renewed), true, at(60)).unwrap().since,
            at(60),
            "nobody looked meanwhile"
        );
        assert_eq!(noted(Some(renewed), false, at(5)), None, "found still");
    }

    #[test]
    fn an_ordinary_wake_waits_for_idle_whatever_its_agent_is_doing() {
        for activity in [Some(Activity::Working), Some(Activity::Blocked), None] {
            assert_eq!(waits_for(activity, false), Some(Now::AtIdle), "{activity:?}");
        }
        assert_eq!(waits_for(Some(Activity::Idle), false), None);
        assert_eq!(waits_for(Some(Activity::Waiting), false), None);
    }
}
