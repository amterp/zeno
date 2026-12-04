//! The doorbell (MIP-4, section 6): a wake typed into the pane an agent runs in, as one line
//! and a Return, for an agent nothing else can wake - which, since a session that bypasses
//! permission prompts holds what its inbox is sent, is every agent in a pane.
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
//! ring typed at work and left is meant for the turn it went into, so its Return is pressed
//! while that turn runs too, ever further apart, its prompt read before each press as before its
//! first. A session's name the doorbell's thread typed and gave up is left the same way. A ring
//! whose message its agent reads while its text may still be in the prompt is erased instead:
//! sent, it would wake the agent for nothing, and left, it would be sent with whatever is typed
//! next. That is a ring typed at work before its Return, one returned to an agent that never took
//! the Return, or one left.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto::messaging;
use muster_detect::Agent;
use muster_msg::{Activity, Presence, Ringable, Via, Wake};

use super::command;
use super::compact_nudges;
use super::compacts::{self, Compacting};
use super::makers::{self, Makers};
use super::presence::{Panes, Seen};
use super::prompt::{self, AtPrompt, Judged, Unseen};
use super::ready_lines::{self, Readying};
use super::renames::{self, Typing};
use super::stalls::{self, Stalls};
use super::waits::{self, Waits};
use super::{Messages, notice_of};
use crate::session::{PromptReport, Shared};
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
    since: Instant,
    last: Instant,
}

/// How long the thread sleeps while something is pending that no change will announce - a
/// pane whose agent is not yet found, or whose prompt holds a draft.
pub(crate) const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// How long the thread sleeps with nothing to ring, where only a post or a change in a pane,
/// which wake it, can make a difference. Bounded only so that a daemon that is stopping ends the
/// thread.
const IDLE: Duration = Duration::from_mins(1);

/// How long a rung agent has to take the ring - go to work, or read what it was rung for -
/// before Return is pressed again.
pub(crate) const ANSWER: Duration = Duration::from_secs(5);

/// How long an agent woken by command has to take the wake before it is typed instead. This
/// allowed two queue polls when Codex used the route: typing sooner started a second turn for
/// the same message (docs/observations/codex-0.163.0.md).
const COMMAND_ANSWER: Duration = Duration::from_secs(20);

/// How long an agent whose hooks fetch its messages is left once it is seen idle with nothing
/// fetching, before it is rung: its `Stop` hook starts as the turn ends, and its wait may connect
/// just after, which is then told instead.
const HOOK_GRACE: Duration = Duration::from_secs(2);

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
#[derive(Debug)]
pub(crate) struct Rung {
    wake: Wake,
    /// The line typed, which its prompt is compared with.
    text: String,
    wait: Option<waits::MessageWait>,
    /// When its text was typed, after which anything else typed into the pane sits beside it.
    typed: Instant,
    /// When it was rung, or Return last pressed for it, or its prompt last looked at.
    at: Instant,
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
    /// Whether this is a ring for `name` about `group`.
    pub(crate) fn is_for(&self, name: &str, group: &str) -> bool {
        self.wake.name == name && self.wake.notice.group == group
    }
}

/// A line the doorbell's thread typed with its Return, possibly left unsent in its prompt: a ring
/// given up, one its agent went to work after without being seen to take it, or a session's name.
#[derive(Debug, Clone)]
pub(crate) struct Left {
    text: String,
    /// When it was typed: anything typed into the pane after it sits beside it.
    typed: Instant,
    of: LeftOf,
    /// How many times Return has been pressed for it since it was left, and when last.
    presses: u8,
    pressed: Option<Instant>,
    /// The wake that last gave it its Returns again, by group and newest message: the same wake
    /// looked at again while it waits gives none, so they stay bounded per post.
    rearmed_by: Option<(String, u64)>,
    /// Typed into the prompt of an agent at work, which takes it into the running turn: so its
    /// Return is pressed again while that agent works too, [`AT_WORK_PRESSES`] times at most,
    /// counted apart from the presses once it is idle.
    at_work: bool,
    presses_at_work: u8,
    /// When its prompt was last looked at while its agent works without a Return pressed: a press
    /// is looked after [`ANSWER`] later, to forget a ring that was taken, while the next press
    /// waits for [`at_work_spacing`].
    looked: Option<Instant>,
    /// Whether it has been said that the Returns pressed for it while its agent works ran out.
    unsent_said: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LeftOf {
    /// A wake for `name` about `group`: sent while what it was for is unread, taken back after.
    Ring { name: String, group: String },
    /// A line typed on Muster's own behalf, sent whenever it is found alone in an idle prompt.
    Line,
}

impl Left {
    /// `presses` counts the Returns already pressed again for it before it was left: one bound
    /// covers them and the sweep's.
    pub(crate) fn line(text: &str, typed: Instant, presses: u8) -> Left {
        Left {
            text: text.to_string(),
            typed,
            of: LeftOf::Line,
            presses,
            pressed: None,
            rearmed_by: None,
            at_work: false,
            presses_at_work: 0,
            looked: None,
            unsent_said: false,
        }
    }

    fn ring(rung: &Rung) -> Left {
        let wake = &rung.wake;
        Left {
            text: rung.text.clone(),
            typed: rung.typed,
            of: LeftOf::Ring { name: wake.name.clone(), group: wake.notice.group.clone() },
            presses: rung.presses,
            // At work, where its last Return was just pressed or its prompt just looked at; idle,
            // where Return is due at the first look.
            pressed: rung.at_work.then(Instant::now),
            rearmed_by: None,
            at_work: rung.at_work,
            presses_at_work: 0,
            looked: None,
            unsent_said: false,
        }
    }

    /// Whether this is a ring left for `name` about `group`.
    pub(crate) fn is_ring_for(&self, name: &str, group: &str) -> bool {
        matches!(&self.of, LeftOf::Ring { name: left_name, group: left_group }
            if left_name == name && left_group == group)
    }

    /// Whether its Return may still be pressed while its agent works.
    fn presses_at_work(&self) -> bool {
        self.at_work && self.presses_at_work < AT_WORK_PRESSES
    }

    /// A Return for it, typed as what it is.
    fn press(&self) -> Input {
        match self.of {
            LeftOf::Ring { .. } => Input::Ring { text: String::new(), enter: true },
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
            LeftOf::Ring { name, group } => !messages.service.unread_for(name, group),
            LeftOf::Line => false,
        }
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
    /// Not until this moment, when nothing will have been typed into it for [`QUIET`].
    At(Instant),
    /// Not until its program reads its input again: anything typed now would wait in the
    /// terminal unread, urgent or not.
    Reading,
}

/// Whether a pane may be rung now; `urgent` for a wake that may ring its agent at work, and
/// `moving` when the doorbell first found the pane's screen moving as it looked to ring it.
pub(crate) fn may_ring(seen: &Seen, now: Instant, urgent: bool, moving: Option<Instant>) -> Now {
    if let Some(until) = waits_for(seen.activity, urgent) {
        return until;
    }
    let typed = seen.input_at().map(|at| at + QUIET);
    let restless = moving.is_some_and(|since| now >= since + MOVING);
    let drawn = (seen.activity != Some(Activity::Working) && !restless)
        .then(|| seen.drawn_at().map(|at| at + STILL))
        .flatten();
    match typed.into_iter().chain(drawn).max() {
        Some(settled) if settled > now => Now::At(settled),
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
    now: Instant,
) -> Option<Instant> {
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
fn noted(before: Option<Noted>, drawing: bool, now: Instant) -> Option<Noted> {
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

/// Whether a wake is for messages any of which was posted urgently.
pub(crate) fn is_urgent(wake: &Wake) -> bool {
    wake.notice.urgent > 0
}

/// What came of ringing one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Came {
    Rang,
    /// Its agent is not at an empty prompt, for the reason its prompt gave when one did; the wake
    /// waits with the others.
    Waits(Option<Held>),
    /// The pane would not take what was typed.
    Refused,
}

/// Looks at each pane and rings those whose agent is at an empty prompt, one line and then
/// Return; keeps what it rang, to press Return for again if the ring is not taken, and puts
/// back what it could not ring yet. Called with no lock held. Says what came of each wake, in
/// the order given; the caller sees that the doorbell looks again when it should.
pub(crate) fn ring_all(shared: &Shared, ringing: Vec<(Wake, Seen)>) -> Vec<Came> {
    let mut rung = Vec::new();
    let mut waiting = Vec::new();
    let mut held = Vec::new();
    let mut came = Vec::new();
    for (wake, seen) in ringing {
        match prompt::look(&seen.io, &seen.agent, &shared.detecting, is_urgent(&wake)) {
            AtPrompt::Empty { at_work } => {
                let (line, carried) = ring_line(shared, &wake, &seen, at_work);
                let text = prompt::as_typed(&line);
                // Kept before the wake is typed: its harness can report taking it at once. A wake
                // typed into a running turn leaves an earlier wake's record alone, since that
                // turn may be the earlier wake's and not yet have reported it accepted.
                if !at_work {
                    expect_carried(shared, &wake, carried, &line);
                }
                let wait = waits::MessageWait::for_notice(
                    shared,
                    &wake.name,
                    &wake.notice.group,
                    wake.notice.first,
                    wake.notice.last,
                );
                let took = seen.io.queue(Input::Ring { text, enter: !at_work });
                rang(&wake, took);
                if took {
                    let at = Instant::now();
                    let mut messages = shared.messages();
                    messages.left.remove(pane_of(&wake));
                    messages.held.remove(pane_of(&wake));
                    messages.type_instead.remove(&(wake.name.clone(), wake.notice.group.clone()));
                    drop(messages);
                    rung.push(Rung {
                        wake,
                        text: line,
                        wait: Some(wait),
                        typed: at,
                        at,
                        presses: 0,
                        at_work,
                        returned: !at_work,
                        covered: false,
                        blank: 0,
                        unread: 0,
                    });
                    came.push(Came::Rang);
                } else {
                    forget_carried(shared, &wake, &line);
                    came.push(Came::Refused);
                }
            }
            AtPrompt::Holds(draft) => {
                rearm_left(shared, &wake, &draft);
                waits(&wake, "its prompt is not empty");
                held.push((pane_of(&wake).to_string(), Held::Draft));
                waiting.push(wake);
                came.push(Came::Waits(Some(Held::Draft)));
            }
            AtPrompt::Not(unseen, judged) => {
                waits_unseen(&wake, &unseen, &judged);
                let unseen = Held::Unseen(unseen, judged);
                held.push((pane_of(&wake).to_string(), unseen.clone()));
                waiting.push(wake);
                came.push(Came::Waits(Some(unseen)));
            }
        }
    }
    if rung.is_empty() && waiting.is_empty() {
        return came;
    }
    {
        let mut messages = shared.messages();
        // A later ring for the same group stands for any earlier one.
        messages.rung.retain(|earlier| {
            !rung.iter().any(|later| {
                later.wake.name == earlier.wake.name
                    && later.wake.notice.group == earlier.wake.notice.group
            })
        });
        messages.rung.extend(rung);
        messages.pending.extend(waiting);
        messages.held.extend(held);
    }
    came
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

/// How a wake reaches a pane's agent now.
pub(crate) enum By {
    /// The command its manifest names, given the session's id its agent reported ([`command`]).
    /// Typing nothing, it needs no empty prompt and no pause in anyone's typing, and it is used
    /// only where a ring would reach the agent idle.
    Command,
    Typing(Now),
}

/// `typed` for a wake whose command took too long once already.
pub(crate) fn reach(
    seen: &Seen,
    now: Instant,
    urgent: bool,
    moving: Option<Instant>,
    typed: bool,
) -> By {
    if !typed && seen.session.is_some() && waits_for(seen.activity, false).is_none() {
        By::Command
    } else {
        By::Typing(may_ring(seen, now, urgent, moving))
    }
}

/// A wake accepted by its session's command, kept until its agent goes to work or reads.
/// Success says it was accepted, not that the agent began a turn for it.
#[derive(Debug)]
pub(crate) struct Commanded {
    wake: Wake,
    wait: Option<waits::MessageWait>,
    session: String,
    at: Instant,
}

impl Commanded {
    /// Whether this is a wake for `name` about `group`.
    pub(crate) fn is_for(&self, name: &str, group: &str) -> bool {
        self.wake.name == name && self.wake.notice.group == group
    }
}

/// Hands each wake to its session through the command its agent's manifest names, once its
/// agent's prompt shows: a picker or a dialog over it may take the message, or keep it unsent.
/// Each command runs on a thread of its own, one pane at a time, so a slow one holds nobody else's
/// ring; what came of it is settled there and the doorbell nudged. Called with no lock held. Says
/// which wakes wait instead, in the order given; a wake handed to a command says nothing here.
fn command_all(shared: &Arc<Shared>, commanding: Reaching) -> Vec<Came> {
    let mut came = Vec::new();
    let mut waiting = Vec::new();
    let mut held = Vec::new();
    for (wake, seen) in commanding {
        let pane = pane_of(&wake).to_string();
        let Some(session) = seen.session.clone() else { continue };
        // One command per pane at a time: a participant in two groups can be due two wakes in
        // one look, and the second waits for the first's command to end.
        if shared.messages().commanding.contains(&pane) {
            waiting.push(wake);
            came.push(Came::Waits(None));
            continue;
        }
        if let AtPrompt::Not(unseen, judged) =
            prompt::look(&seen.io, &seen.agent, &shared.detecting, false)
        {
            waits_unseen(&wake, &unseen, &judged);
            held.push((pane.clone(), Held::Unseen(unseen, judged)));
            waiting.push(wake);
            came.push(Came::Waits(None));
            continue;
        }
        let text = messaging::wake_text(&notice_of(&wake.notice));
        let arguments = shared.detecting.manifests().and_then(|manifests| {
            manifests.session_wake(&Agent::new(&seen.agent), &session, &text)
        });
        let Some(arguments) = arguments else {
            let refused =
                command::Failed::Refused("its manifest no longer names a command".to_string());
            settle(
                shared,
                Ran { wake, pane, session, agent: seen.agent, wait: None },
                Err(refused),
            );
            continue;
        };
        {
            let mut messages = shared.messages();
            messages.commanding.insert(pane.clone());
            let handed = (wake.name.clone(), wake.notice.group.clone());
            messages.command_wakes.insert(pane.clone(), handed);
            messages.held.remove(&pane);
        }
        // A harness can start its turn before the command exits.
        seen.io.woke_by_command(Instant::now() + COMMAND_ANSWER);
        let wait = waits::MessageWait::for_notice(
            shared,
            &wake.name,
            &wake.notice.group,
            wake.notice.first,
            wake.notice.last,
        );
        let ran = Ran { wake, pane, session, agent: seen.agent, wait: Some(wait) };
        let unsettled_pane = ran.pane.clone();
        let mut unsettled = Unsettled { shared: Arc::downgrade(shared), ran: Some(ran) };
        let started =
            std::thread::Builder::new().name("wake-command".to_string()).spawn(move || {
                let outcome = command::run(&arguments);
                if let (Some(ran), Some(shared)) =
                    (unsettled.ran.take(), unsettled.shared.upgrade())
                {
                    settle(&shared, ran, outcome);
                }
            });
        // A thread that could not start dropped its closure, and the guard in it has settled the
        // wake as stalled already; settling here too would ring it twice.
        if let Err(error) = started {
            log::warn(
                "msg.ring.command_unstarted",
                fields! {
                    "pane" => unsettled_pane,
                    "error" => error,
                    "impact" => "the wake is typed into the pane instead, as for a command that \
                                 took too long",
                    "check" => "whether the daemon is out of threads or memory",
                },
            );
        }
    }
    let mut messages = shared.messages();
    messages.pending.extend(waiting);
    messages.held.extend(held);
    came
}

/// A wake command's thread's hold on its pane: a thread that ends without settling - a panic in
/// the command's handling - settles it as stalled, so its pane is not left `commanding` for good,
/// with nothing ever typed into it again.
struct Unsettled {
    shared: Weak<Shared>,
    ran: Option<Ran>,
}

impl Drop for Unsettled {
    fn drop(&mut self) {
        if let (Some(ran), Some(shared)) = (self.ran.take(), self.shared.upgrade()) {
            let ended = "its thread ended before saying what came of the command".to_string();
            settle(&shared, ran, Err(command::Failed::Stalled(ended)));
        }
    }
}

/// A wake whose command was started, with what settling it needs.
struct Ran {
    wake: Wake,
    pane: String,
    session: String,
    agent: String,
    wait: Option<waits::MessageWait>,
}

/// What came of a wake's command: one that handed it over is watched until its agent takes it,
/// and one that failed leaves it to be typed, a command that refused it, or took too long twice,
/// not run for that session again. Lets the pane run another, and nudges the doorbell.
fn settle(shared: &Shared, ran: Ran, outcome: Result<(), command::Failed>) {
    let Ran { wake, pane, session, agent, wait } = ran;
    match outcome {
        Ok(()) => {
            // The doorbell waits for the agent to take it from now, so a mark set as the command
            // started and not yet taken lasts as long, past however long the command took.
            if let Ok(io) = shared.lock().pane_io(&pane) {
                io.extend_command_wake(Instant::now() + COMMAND_ANSWER);
            }
            log::info(
                "msg.rang",
                fields! {
                    "name" => wake.name,
                    "pane" => pane,
                    "group" => wake.notice.group,
                    "again" => wake.notice.again,
                    "via" => "command",
                },
            );
            let mut messages = shared.messages();
            messages.stalled.remove(&pane);
            messages.commanding.remove(&pane);
            messages.command_wakes.remove(&pane);
            messages.commanded.push(Commanded { wake, session, at: Instant::now(), wait });
        }
        Err(failed) => {
            let refused = matches!(failed, command::Failed::Refused(_));
            log::warn(
                "msg.ring.command_failed",
                fields! {
                    "name" => wake.name,
                    "pane" => pane,
                    "agent" => agent,
                    "why" => failed.why(),
                    "refused" => refused,
                    "impact" => "the wake is typed into the pane instead, once its prompt is \
                                 empty; a command that refused it, or took too long twice, is \
                                 not tried again until the agent reports its session anew",
                    "check" => "whether the harness's command is on the PATH a login shell \
                                gives, and whether the session the agent reported is still \
                                running",
                },
            );
            let mut messages = shared.messages();
            let again = !refused && !messages.stalled.insert(pane.clone());
            messages.type_instead.insert((wake.name.clone(), wake.notice.group.clone()));
            if refused || again {
                messages.stalled.remove(&pane);
            }
            drop(messages);
            if refused || again {
                shared.lock().forget_session_id(&pane, &session);
            }
            // After the id is forgotten, so the doorbell's next look at the pane types the wake.
            let mut messages = shared.messages();
            messages.commanding.remove(&pane);
            messages.command_wakes.remove(&pane);
            messages.pending.push(wake);
        }
    }
    shared.doorbell.nudge();
}

/// Looks at each wake handed over by command, before anything is rung: one whose agent has gone
/// to work or read was taken. One that was not within [`COMMAND_ANSWER`] is typed instead, and
/// the session's id forgotten, so that it is; a message the harness kept may then arrive as well,
/// a wake too many rather than one lost. Says when to look again.
fn unanswered_commands(shared: &Shared) -> Option<Instant> {
    if shared.messages().commanded.is_empty() {
        return None;
    }
    let panes = Panes::of(shared);
    let now = Instant::now();
    let mut next = None;
    let mut fallen = Vec::new();
    let mut taken = Vec::new();
    {
        let mut messages = shared.messages();
        for commanded in std::mem::take(&mut messages.commanded) {
            let woken =
                messages.service.woken_for(&commanded.wake.name, &commanded.wake.notice.group);
            let idle = panes
                .get(pane_of(&commanded.wake))
                .is_some_and(|seen| waits_for(seen.activity, false).is_none());
            if !woken || !idle {
                if panes
                    .get(pane_of(&commanded.wake))
                    .is_some_and(|seen| seen.activity == Some(Activity::Working))
                    && let Some(wait) = commanded.wait
                {
                    taken.push(wait);
                }
                continue;
            }
            let due = commanded.at + COMMAND_ANSWER;
            if due > now {
                sooner(&mut next, due);
                messages.commanded.push(commanded);
            } else {
                fallen.push(commanded);
            }
        }
    }
    for wait in taken {
        wait.finish(shared);
    }
    if fallen.is_empty() {
        return next;
    }
    for commanded in &fallen {
        let pane = pane_of(&commanded.wake);
        log::warn(
            "msg.ring.command_untaken",
            fields! {
                "name" => commanded.wake.name,
                "pane" => pane,
                "impact" => "the wake is typed into the pane instead, and the command is not \
                             tried again until the agent reports its session anew",
                "check" => "whether a harness started from the agent's shell reported its own \
                            session into the pane and exited",
            },
        );
        shared.lock().forget_session_id(pane, &commanded.session);
    }
    shared.messages().pending.extend(fallen.into_iter().map(|commanded| commanded.wake));
    sooner(&mut next, now);
    next
}

/// Settles each line left in a prompt, before anything is rung in the same look, so a wake finds
/// the prompt as this leaves it. Called with no lock held; says through `next` when to look again.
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
fn settle_left(shared: &Shared, panes: &Panes, moving: &mut Moving, next: &mut Option<Instant>) {
    let due: Vec<(String, Left, bool)> = {
        let messages = shared.messages();
        messages
            .left
            .iter()
            .filter(|(_, left)| left.wants_look(&messages))
            .map(|(pane, left)| (pane.clone(), left.clone(), left.read(&messages)))
            .collect()
    };
    if due.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut kept = false;
    let mut settled: Vec<(String, Instant, Option<Left>)> = Vec::new();
    for (pane, mut left, read) in due {
        let typed_after =
            |seen: &Seen| seen.io.someone_typed_at().is_some_and(|at| at > left.typed);
        let Some(seen) = panes.get(&pane).filter(|seen| !typed_after(seen)) else {
            settled.push((pane, left.typed, None));
            continue;
        };
        if read {
            if took_back(shared, seen, &left) {
                settled.push((pane, left.typed, None));
            } else {
                kept = true;
            }
            continue;
        }
        // Not at work, where a Return can answer a dialog drawn a moment ago - unless it was typed
        // into the turn, whose prompt is read as its first Return's was, just before each press;
        // and as a ring is rung, once nobody has typed into the pane for a while and its screen
        // has settled.
        let at_work = seen.activity == Some(Activity::Working) && left.looks_at_work();
        if !at_work && waits_for(seen.activity, false).is_some() {
            kept = true;
            continue;
        }
        let looked = if at_work { left.pressed.max(left.looked) } else { left.pressed };
        if let Some(due) = looked.map(|at| at + ANSWER).filter(|due| *due > now) {
            sooner(next, due);
            continue;
        }
        let press_due = left.pressed.map(|at| at + at_work_spacing(left.presses_at_work));
        match may_ring(seen, now, at_work, moving_since(moving, &pane, seen, now)) {
            Now::Ring => {}
            Now::At(at) => {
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
                let spaced = press_due.filter(|due| *due > now);
                if at_work && (!left.presses_at_work() || spaced.is_some()) {
                    let typed = left.typed;
                    settled.push((
                        pane.clone(),
                        typed,
                        Some(looked_at_work(&pane, left, spaced, next)),
                    ));
                    continue;
                }
                if !at_work && left.presses >= PRESSES {
                    left_unsent(&pane, &left);
                    left.presses = PRESSES + 1;
                    left.presses_at_work = AT_WORK_PRESSES + 1;
                    settled.push((pane, left.typed, Some(left)));
                    continue;
                }
                if !seen.io.queue(left.press()) {
                    settled.push((pane, left.typed, None));
                    continue;
                }
                if at_work {
                    left.presses_at_work += 1;
                } else {
                    left.presses += 1;
                }
                left.pressed = Some(Instant::now());
                left_sent(&pane, &left, at_work);
                sooner(next, Instant::now() + ANSWER);
                settled.push((pane, left.typed, Some(left)));
            }
            AtPrompt::Holds(_) | AtPrompt::Empty { .. } => {
                settled.push((pane, left.typed, None));
            }
            AtPrompt::Not(..) => kept = true,
        }
    }
    keep_settled(shared, settled);
    if kept {
        sooner(next, Instant::now() + LOOK_AGAIN);
    }
}

/// Puts back each line left in a prompt as a look settled it, by its pane and when it was typed,
/// or forgets it; unless a later line has been left there meanwhile.
fn keep_settled(shared: &Shared, settled: Vec<(String, Instant, Option<Left>)>) {
    let mut messages = shared.messages();
    for (pane, typed, keep) in settled {
        if messages.left.get(&pane).is_some_and(|left| left.typed == typed) {
            match keep {
                Some(left) => messages.left.insert(pane, left),
                None => messages.left.remove(&pane),
            };
        }
    }
}

/// A ring left in the prompt of an agent at work, found still there and not due a press: its next
/// press waits for its spacing, `spaced`, or there is none, which is said once. Looked at again
/// after [`ANSWER`] either way, so it is forgotten soon after whatever sends it.
fn looked_at_work(
    pane: &str,
    mut left: Left,
    spaced: Option<Instant>,
    next: &mut Option<Instant>,
) -> Left {
    if !left.presses_at_work() && !left.unsent_said {
        left_unsent_at_work(pane, &left);
        left.unsent_said = true;
    }
    left.looked = Some(Instant::now());
    if let Some(due) = spaced {
        sooner(next, due);
    }
    sooner(next, Instant::now() + ANSWER);
    left
}

/// Gives a line left in a prompt, whose Returns ran out, its Returns again when a wake newer than
/// the last one that did finds the prompt holding it and nothing else: whatever swallowed them may
/// have gone since, and a prompt the doorbell filled must not hold every later wake for good. A
/// wake held behind it is looked at again every few seconds, and only a new post re-arms it.
fn rearm_left(shared: &Shared, wake: &Wake, held: &str) {
    let by = (wake.notice.group.clone(), wake.notice.last);
    let mut messages = shared.messages();
    let Some(left) = messages.left.get_mut(pane_of(wake)) else { return };
    if left.presses > PRESSES
        && left.rearmed_by.as_ref() != Some(&by)
        && prompt::is_only(held, &left.text)
    {
        left.presses = 0;
        left.pressed = None;
        left.rearmed_by = Some(by);
        log::info("msg.ring.left_rearmed", fields! { "pane" => pane_of(wake) });
    }
}

/// Takes back a ring left in a prompt whose messages were read, at a prompt holding it and nothing
/// else; true once it is done with, false while its prompt cannot say.
fn took_back(shared: &Shared, seen: &Seen, left: &Left) -> bool {
    match prompt::look(&seen.io, &seen.agent, &shared.detecting, true) {
        AtPrompt::Holds(held) if prompt::is_only(&held, &left.text) => {
            let chars = prompt::as_typed(&left.text).chars().count();
            if seen.io.queue(Input::TakeBack { chars })
                && let LeftOf::Ring { name, group } = &left.of
            {
                log::info(
                    "msg.ring.taken_back",
                    fields! { "name" => name, "group" => group, "chars" => chars, "left" => true },
                );
            }
            true
        }
        AtPrompt::Empty { .. } => true,
        AtPrompt::Holds(_) | AtPrompt::Not(..) => false,
    }
}

/// A wake typed carrying a message's text, which marks the message read once its pane's harness
/// says a prompt holding [`Carried::line`] was submitted, and then that the same prompt was
/// accepted: never before, since a line typed and sent can still be blocked by a hook or dropped
/// by a restart, and a prompt hook sees a prompt before the other hooks may block it.
#[derive(Debug, Clone)]
pub(crate) struct Carried {
    name: String,
    group: String,
    seq: u64,
    line: String,
    /// The harness's id for the submitted prompt that held the line.
    submitted: Option<String>,
}

/// The line a ring types for `wake`, and the message it carries, by number. Where the harness of
/// `seen`'s agent says which prompts it accepted, a short message goes in the line itself
/// ([`messaging::inlined`]), and a person's answer to a question is shown with the read command
/// left in, since the answer is read with its question; anywhere else, and for anything else,
/// the line names the command that reads it. A wake typed `at_work`, into a running turn, carries
/// nothing: Claude Code reports a prompt typed mid-turn under the running turn's id, so a hook
/// that blocked it could not be told from the turn going on.
fn ring_line(shared: &Shared, wake: &Wake, seen: &Seen, at_work: bool) -> (String, Option<u64>) {
    let notice = notice_of(&wake.notice);
    let plain = || (messaging::wake_text(&notice), None);
    if !seen.confirms_prompts {
        return plain();
    }
    let messages = shared.messages();
    let Some(sole) = messages.service.sole_message(&wake.name, &wake.notice) else {
        return plain();
    };
    match sole.answering {
        None if at_work => plain(),
        None => match messaging::inlined(sole.body) {
            Some(body) => {
                (messaging::wake_text_carrying(&notice, sole.author, body), Some(wake.notice.first))
            }
            None => plain(),
        },
        // Only an answer that is the whole reply: a note under it, which may hold a condition on
        // it, is read with it or not shown at all.
        Some(question) if muster_msg::is_human(sole.author) => {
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
fn expect_carried(shared: &Shared, wake: &Wake, carried: Option<u64>, line: &str) {
    let pane = pane_of(wake).to_string();
    let mut messages = shared.messages();
    match carried {
        Some(seq) => {
            let (name, group) = (wake.name.clone(), wake.notice.group.clone());
            let line = line.to_string();
            messages.carried.insert(pane, Carried { name, group, seq, line, submitted: None });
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
                }
            }
            PromptReport::Accepted { pane, id } => {
                let accepted = messages
                    .carried
                    .get(&pane)
                    .is_some_and(|carried| carried.submitted.as_deref() == Some(id.as_str()));
                if !accepted {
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

fn left_sent(pane: &str, left: &Left, at_work: bool) {
    match &left.of {
        LeftOf::Ring { name, group } => log::info(
            "msg.ring.left_sent",
            fields! {
                "name" => name,
                "group" => group,
                "pane" => pane,
                "presses" => if at_work { left.presses_at_work } else { left.presses },
                "at_work" => at_work,
            },
        ),
        LeftOf::Line => {
            log::info("msg.line.left_sent", fields! { "pane" => pane, "presses" => left.presses });
        }
    }
}

fn left_unsent(pane: &str, left: &Left) {
    let (event, impact) = match &left.of {
        LeftOf::Ring { .. } => (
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
    let LeftOf::Ring { name, group } = &left.of else { return };
    log::warn(
        "msg.ring.left_unsent_at_work",
        fields! {
            "name" => name,
            "group" => group,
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

/// The thread's handle, so a post or a change in a pane's agent can wake it.
#[derive(Debug, Default)]
pub(crate) struct Doorbell {
    thread: OnceLock<Thread>,
}

impl Doorbell {
    /// Starts the thread. Once, after the shared state is whole, since the thread reads it.
    pub(crate) fn start(&self, shared: Weak<Shared>) {
        let started =
            std::thread::Builder::new().name("doorbell".to_string()).spawn(move || run(&shared));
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

    /// Something may be ready to ring.
    pub(crate) fn nudge(&self) {
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }
}

fn run(shared: &Weak<Shared>) {
    // What each watched pane's agent was doing when last looked at, to see it go idle.
    let mut before: HashMap<String, Option<Activity>> = HashMap::new();
    let mut lines = Lines::default();
    let mut moving = Moving::new();
    let mut stalls = Stalls::new(Instant::now());
    let mut makers = Makers::new();
    let mut waits = Waits::new();
    let mut telling = super::holding::Telling::default();
    // The first look is at once: a daemon that starts may already hold wakes to ring again.
    let mut sleep = Duration::ZERO;
    loop {
        std::thread::park_timeout(sleep);
        let Some(shared) = shared.upgrade() else { return };
        // Before the look, which may return early: a prompt accepted once all is quiet still
        // counts its carried message read.
        read_accepted(&shared);
        // Before the look, so a nudge posted is rung on the same pass.
        compact_nudges::look(&shared);
        sleep = look(&shared, &mut before, &mut lines, &mut moving);
        // On its own clock rather than the doorbell's: a stall is a group nothing moves, which
        // is exactly when nothing would wake the doorbell to look.
        let (stalls_told, blocks) = shared.lock().take_carried_watches();
        stalls.carry(stalls_told, &blocks);
        makers.carry_blocks(&blocks);
        sleep = sleep.min(stalls::look(&shared, &mut stalls, &makers));
        // On every wake rather than a clock of its own: every change in an agent wakes it.
        sleep = sleep.min(makers::look(&shared, &mut makers));
        // After the makers look, which says whose maker would hear of a stall.
        super::holding::look(&shared, &makers, &mut telling);
        // Before the next look, so a wait it ends wakes its agent on the same pass.
        sleep = sleep.min(waits::look(&shared, &mut waits));
        sleep = sleep.min(crate::attention::look(&shared));
    }
}

/// Types the panes' names wanted in their agents' sessions, rings what may be rung, and says how
/// long to sleep before looking again.
fn look(
    shared: &Arc<Shared>,
    before: &mut HashMap<String, Option<Activity>>,
    lines: &mut Lines,
    moving: &mut Moving,
) -> Duration {
    let (quiet, handing_over) = standing(shared);
    if quiet && lines.is_empty() && !shared.lock().wants_typing() {
        before.clear();
        return IDLE;
    }
    if handing_over {
        return LOOK_AGAIN;
    }
    // First, so that a wake it types instead is seen with its session's id forgotten.
    let mut next = unanswered_commands(shared);
    let panes = Panes::of(shared);
    // First, so that a ring looking at the same pane sees the rename's write and waits it out.
    moving.retain(|pane, _| panes.exists(pane));
    type_lines(shared, &panes, lines, moving, &mut next);
    if quiet {
        before.clear();
        return until(next, false);
    }
    let now = Instant::now();
    let (mut ringing, mut commanding) = (Reaching::new(), Reaching::new());
    let mut unfound = false;
    let mut taken = Vec::new();
    let pressing = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return LOOK_AGAIN;
        }
        forget_gone(&mut messages, &panes);
        agents_found(&mut messages, &panes);
        went_idle(&mut messages, before, &panes, now, &mut next);
        for wake in std::mem::take(&mut messages.pending) {
            let Via::Pane(pane) = &wake.via else { continue };
            // Forgotten since: its group was paused, or it read. Resuming wakes it afresh.
            let why = if !messages.service.woken_for(&wake.name, &wake.notice.group) {
                Some("no longer woken")
            } else if messages.service.hooked(&wake.name, super::now_ms(), &panes) {
                if let Some(answered) = messages.service.hand_to_wait(&wake.name, &wake.notice) {
                    log::info(
                        "msg.ring.handed_to_wait",
                        fields! { "name" => wake.name, "group" => wake.notice.group },
                    );
                    messages.end_waits(&[answered]);
                    continue;
                }
                Some("its hooks fetch it")
            } else if let Some(until) =
                messages.hook_grace.get(&wake.name).copied().filter(|until| *until > now)
            {
                sooner(&mut next, until);
                messages.pending.push(wake);
                continue;
            } else {
                None
            };
            if let Some(why) = why {
                ring_dropped(&wake, pane, why);
                continue;
            }
            // Its pane's command, ending, nudges the doorbell to look again; a line typed there
            // is looked at again within a second.
            if messages.commanding.contains(pane) || lines.typing_into(pane) {
                messages.pending.push(wake);
                continue;
            }
            let dropped = match (panes.get(pane), panes.doorbell(pane)) {
                (Some(seen), Ringable::Rings) => {
                    let since = moving_since(moving, pane, seen, now);
                    match reach(seen, now, is_urgent(&wake), since, messages.types(&wake)) {
                        By::Command => commanding.push((wake, seen.clone())),
                        By::Typing(Now::Ring) => ringing.push((wake, seen.clone())),
                        By::Typing(Now::At(at)) => {
                            sooner(&mut next, at);
                            messages.pending.push(wake);
                        }
                        By::Typing(Now::AtIdle | Now::Unblocked | Now::Reading) => {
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
        take_in_hand(&mut messages, &commanding, &ringing);
        unanswered_rings(&mut messages, &panes, now, moving, &mut next, &mut taken)
    };
    for wait in taken {
        wait.finish(shared);
    }
    deliver(shared, &panes, moving, commanding, ringing, pressing, &mut next);
    tell_held(shared);
    until(next, unfound)
}

/// Puts on each pane's record why the wake waiting for its agent is held, while one waits, so
/// that `muster window` says it as `muster msg who` does.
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

/// Wakes the participants of each pane whose agent could not be rung at the last look and can
/// now, for what they still have unread: a wake for them while no agent was there was dropped,
/// and nothing else would ring the agent started or found since (MIP-4, section 14).
fn agents_found(messages: &mut Messages, panes: &Panes) {
    let now: HashMap<String, Ringable> =
        panes.open().map(|pane| (pane.clone(), panes.doorbell(pane))).collect();
    let found: Vec<String> = now
        .iter()
        .filter(|(pane, ringable)| {
            **ringable == Ringable::Rings
                && messages.ringable.get(*pane).is_some_and(|was| *was != Ringable::Rings)
        })
        .map(|(pane, _)| pane.clone())
        .collect();
    messages.ringable = now;
    for pane in found {
        let wakes = messages.service.agent_found(&pane, panes);
        for wake in wakes {
            let pending = messages
                .pending
                .iter()
                .any(|queued| queued.name == wake.name && queued.notice.group == wake.notice.group);
            if !pending {
                log::info(
                    "msg.ring.agent_found",
                    fields! { "name" => wake.name, "pane" => pane, "group" => wake.notice.group },
                );
                messages.pending.push(wake);
            }
        }
    }
}

/// Records the wakes a look is about to ring or hand to a command without the lock, which no
/// other list holds meanwhile, as still on their way; [`deliver`] lets them go.
fn take_in_hand(messages: &mut Messages, commanding: &Reaching, ringing: &Reaching) {
    let in_hand = commanding.iter().chain(ringing).map(|(wake, _)| wake);
    messages.in_hand.extend(in_hand.map(|wake| (wake.name.clone(), wake.notice.group.clone())));
}

/// Forgets the rings left in panes that have closed, and what held a pane's wake last look once
/// no wake waits there.
fn forget_gone(messages: &mut Messages, panes: &Panes) {
    messages.left.retain(|pane, _| panes.exists(pane));
    messages.carried.retain(|pane, _| panes.exists(pane));
    let Messages { held, pending, .. } = messages;
    held.retain(|pane, _| pending.iter().any(|wake| pane_of(wake) == pane));
}

/// Types the panes' names wanted in their sessions and the compactions wanted of their agents.
///
/// A pane is typed one line at a time: one whose wake command runs, or that the other kind of
/// line was typed into and not yet seen through, waits. `queue` writes later, so a line typed this
/// look is not yet input another look at the same pane could see.
fn type_lines(
    shared: &Shared,
    panes: &Panes,
    lines: &mut Lines,
    moving: &mut Moving,
    next: &mut Option<Instant>,
) {
    let Lines { renaming, compacting, readying } = lines;
    let commanding = shared.messages().commanding.clone();
    let busy = also(&commanding, compacting.keys().chain(readying.keys()));
    renames::look(shared, panes, &busy, Instant::now(), renaming, moving, next);
    let busy = also(&commanding, renaming.keys().chain(readying.keys()));
    compacts::look(shared, panes, &busy, Instant::now(), compacting, moving, next);
    let busy = also(&commanding, renaming.keys().chain(compacting.keys()));
    ready_lines::look(shared, panes, &busy, Instant::now(), readying, moving, next);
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

    fn typing_into(&self, pane: &str) -> bool {
        self.renaming.contains_key(pane)
            || self.compacting.contains_key(pane)
            || self.readying.contains_key(pane)
    }
}

/// `busy` and the panes `typed` names.
fn also<'a>(busy: &'a HashSet<String>, typed: impl Iterator<Item = &'a String>) -> HashSet<String> {
    busy.iter().chain(typed).cloned().collect()
}

/// Settles the lines left in prompts, then runs, rings and presses Return for what a look found
/// due, with no lock held, and says through `next` when to look again.
fn deliver(
    shared: &Arc<Shared>,
    panes: &Panes,
    moving: &mut Moving,
    commanding: Reaching,
    ringing: Reaching,
    pressing: Vec<Pressing>,
    next: &mut Option<Instant>,
) {
    settle_left(shared, panes, moving, next);
    let came = [command_all(shared, commanding), ring_all(shared, ringing)].concat();
    shared.messages().in_hand.clear();
    // A ring is looked at again once it is due its Return, or a Return pressed again; nothing
    // announces a draft being cleared, so a prompt that held one is looked at again too.
    if came.contains(&Came::Rang) {
        sooner(next, Instant::now() + SETTLE);
    }
    if came.iter().any(|came| matches!(came, Came::Waits(_))) {
        sooner(next, Instant::now() + LOOK_AGAIN);
    }
    if press_again(shared, pressing) {
        sooner(next, Instant::now() + ANSWER);
    }
}

/// Whether no wake is waiting to be rung, pressed again or woken once more, and whether a handoff
/// is under way.
fn standing(shared: &Shared) -> (bool, bool) {
    let messages = shared.messages();
    let quiet = messages.pending.is_empty()
        && messages.rung.is_empty()
        && messages.commanded.is_empty()
        && messages.commanding.is_empty()
        && messages.service.watched().is_empty()
        && !messages.left.values().any(|left| left.wants_look(&messages));
    (quiet, messages.handing_over)
}

/// How long to sleep before looking again at `next`, or with nothing due, at an agent
/// `unfound` that may yet come to a pane.
fn until(next: Option<Instant>, unfound: bool) -> Duration {
    match next {
        Some(next) => next.saturating_duration_since(Instant::now()).min(LOOK_AGAIN),
        None if unfound => LOOK_AGAIN,
        None => IDLE,
    }
}

/// Wakes once more each agent that went idle since the last look with what it was woken for
/// still unread, holding back one whose hooks fetch its messages for [`HOOK_GRACE`].
fn went_idle(
    messages: &mut Messages,
    before: &mut HashMap<String, Option<Activity>>,
    panes: &Panes,
    now: Instant,
    next: &mut Option<Instant>,
) {
    messages.hook_grace.retain(|_, until| *until > now);
    let watched = messages.service.watched();
    before.retain(|pane, _| watched.iter().any(|(_, watched)| watched == pane));
    for (name, pane) in watched {
        let activity = panes.get(&pane).and_then(|seen| seen.activity);
        let was = before.insert(pane, activity).flatten();
        let went_idle = matches!(was, Some(Activity::Working | Activity::Blocked))
            && activity == Some(Activity::Idle);
        // Idle after the wake, not before it: one still waiting to be rung is not late.
        let unrung = messages.pending.iter().any(|wake| wake.name == name);
        if !went_idle || unrung {
            continue;
        }
        let (wakes, unsaved) = messages.service.went_idle(&name, panes, super::now_ms());
        if let Some(error) = unsaved {
            super::kept_nothing(&muster_msg::Refusal::Store { error });
        }
        if !wakes.is_empty() && messages.service.fetches_with_hooks(&name) {
            messages.hook_grace.insert(name.clone(), now + HOOK_GRACE);
            sooner(next, now + HOOK_GRACE);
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
    now: Instant,
    moving: &mut Moving,
    next: &mut Option<Instant>,
    taken: &mut Vec<waits::MessageWait>,
) -> Vec<Pressing> {
    let mut pressing = Vec::new();
    for rung in std::mem::take(&mut messages.rung) {
        let Via::Pane(pane) = rung.wake.via.clone() else { continue };
        let Some(seen) = panes.get(&pane) else { continue };
        // What was typed waits in its terminal, unread, which is neither taken nor worth a
        // Return pressed again: the agent was rung for nothing until it reads.
        if seen.activity == Some(Activity::Stuck) {
            ended(messages, &rung, "its program has stopped reading its input");
            continue;
        }
        let urgent = is_urgent(&rung.wake);
        // Read, or its group paused. One still waiting for its Return is in the prompt, unsent,
        // whatever its agent read: forgotten there, the next thing anybody types is added to it.
        let read = !messages.service.woken_for(&rung.wake.name, &rung.wake.notice.group);
        // Gone to work, or to a dialog: taken, most likely. But a turn can start from something
        // other than the ring - a hook, a background task ending - and leave the ring in its
        // prompt, unsent, as Claude Code has been seen to; so it is left, for its Return to be
        // pressed again if it is still there once its agent is idle ([`settle_left`]).
        if rung.returned && waits_for(seen.activity, urgent).is_some() {
            messages.left.insert(pane.clone(), Left::ring(&rung));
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
            ended(messages, &rung, "Return was pressed for it as often as it may be");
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
        } else if let Now::At(quiet) = settled {
            quiet
        } else {
            pressing.push(Pressing { rung, seen: seen.clone(), unneeded: read });
            continue;
        };
        sooner(next, at);
        messages.rung.push(rung);
    }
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
    let mut ending: Vec<(Rung, Cow<'static, str>)> = Vec::new();
    for Pressing { mut rung, seen, unneeded } in pressing {
        // Before the screen, which can lag what was typed: an agent slow to paint, or this
        // daemon's copy behind, shows the ring alone over words that a Return would send.
        if seen.io.someone_typed_at().is_some_and(|typed| typed > rung.typed) {
            ending.push((rung, "something was typed into its pane after it was rung".into()));
            continue;
        }
        let text = rung.text.clone();
        let looked = prompt::look(&seen.io, &seen.agent, &shared.detecting, is_urgent(&rung.wake));
        if unneeded {
            take_back(rung, &seen, &text, looked, &mut pressed, &mut ending);
            continue;
        }
        match looked {
            AtPrompt::Holds(held) if prompt::is_only(&held, &text) => {
                if !seen.io.queue(Input::Ring { text: String::new(), enter: true }) {
                    ending.push((rung, "its pane would not take the Return".into()));
                    continue;
                }
                let event = if rung.returned {
                    rung.presses += 1;
                    "msg.ring.pressed_again"
                } else {
                    "msg.ring.returned"
                };
                rung.returned = true;
                rung.at = Instant::now();
                log::info(
                    event,
                    fields! {
                        "name" => rung.wake.name,
                        "group" => rung.wake.notice.group,
                        "presses" => rung.presses,
                    },
                );
                pressed.push(rung);
            }
            AtPrompt::Empty { .. } if !rung.returned && rung.blank < PRESSES => {
                rung.blank += 1;
                rung.at = Instant::now();
                pressed.push(rung);
            }
            AtPrompt::Empty { .. } if !rung.returned => {
                ending.push((
                    rung,
                    "its prompt stayed empty, and its Return was never pressed".into(),
                ));
            }
            // An empty prompt is a ring sent - unless what was typed still waits in the terminal,
            // which a program that has stopped reading shows as the empty prompt it painted
            // before it stopped. Kept, so the next look can say it stopped, or that it read.
            AtPrompt::Empty { .. } => {
                if seen.io.unread_bytes().is_none_or(|bytes| bytes == 0) {
                    if let Some(wait) = rung.wait {
                        wait.finish(shared);
                    }
                    continue;
                }
                if rung.unread >= PRESSES {
                    ending.push((rung, "it waited unread in its pane's terminal".into()));
                } else {
                    rung.unread += 1;
                    rung.at = Instant::now();
                    pressed.push(rung);
                }
            }
            AtPrompt::Holds(_) => ending.push((rung, "its prompt holds more than the ring".into())),
            AtPrompt::Not(unseen, judged) if !rung.returned => {
                pressed.push(covered(rung, &unseen, &judged));
            }
            AtPrompt::Not(unseen, _) => ending.push((rung, unseen.why())),
        }
    }
    if pressed.is_empty() && ending.is_empty() {
        return false;
    }
    let any = !pressed.is_empty();
    let mut messages = shared.messages();
    messages.rung.extend(pressed);
    for (rung, why) in &ending {
        ended(&mut messages, rung, why);
    }
    any
}

/// Takes back a ring nobody needs any more: Backspace once for each character it typed, only at
/// a prompt holding that ring and nothing else, so nothing else is erased. A prompt already
/// empty was sent or cleared, one holding more is left as it is, and one that cannot be read is
/// looked at again.
fn take_back(
    rung: Rung,
    seen: &Seen,
    text: &str,
    looked: AtPrompt,
    pressed: &mut Vec<Rung>,
    ending: &mut Vec<(Rung, Cow<'static, str>)>,
) {
    match looked {
        AtPrompt::Holds(held) if prompt::is_only(&held, text) => {
            let chars = prompt::as_typed(text).chars().count();
            if !seen.io.queue(Input::TakeBack { chars }) {
                ending.push((rung, "its pane would not take the Backspaces that erase it".into()));
                return;
            }
            log::info(
                "msg.ring.taken_back",
                fields! {
                    "name" => rung.wake.name,
                    "group" => rung.wake.notice.group,
                    "chars" => chars,
                },
            );
        }
        AtPrompt::Empty { .. } => {}
        AtPrompt::Holds(_) => ending.push((rung, "its prompt holds more than the ring".into())),
        AtPrompt::Not(unseen, judged) => pressed.push(covered(rung, &unseen, &judged)),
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
    rung.at = Instant::now();
    rung
}

/// Gives up a ring its agent never took, and forgets that the agent was woken for it, so the
/// next post there rings again rather than counting it woken. A ring typed at work is given up
/// and the agent still counted woken: whatever ended it - a person typing, a dialog, a screen
/// pushed aside - came while the agent works, and it is woken once more as it goes idle with the
/// message unread, which forgetting would lose.
fn ended(messages: &mut Messages, rung: &Rung, why: &str) {
    if let Via::Pane(pane) = &rung.wake.via {
        messages.left.insert(pane.clone(), Left::ring(rung));
    }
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
    if let Some(error) = messages.service.unwake(&rung.wake.name, &rung.wake.notice.group) {
        super::kept_nothing(&muster_msg::Refusal::Store { error });
    }
}

pub(crate) fn sooner(next: &mut Option<Instant>, at: Instant) {
    *next = Some(next.map_or(at, |next| next.min(at)));
}

fn pane_of(wake: &Wake) -> &str {
    match &wake.via {
        Via::Pane(pane) => pane.as_str(),
        Via::Inbox(inbox) => inbox.socket.as_str(),
        Via::Human => muster_msg::HUMAN,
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
        let start = Instant::now();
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
