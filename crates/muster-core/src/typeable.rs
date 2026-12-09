//! Panes waiting for a bridge, and which of them have waited too long.
//!
//! A pane becomes typeable when its bridge says, on the socket Muster bound for it, that it has
//! attached to the pane. Until then the pane shows what it last drew and nothing typed into it
//! appears - and three separate bugs in this repo's history all ended in exactly that state:
//! the bridge failed to dial, the socket path had moved, the channel could not be opened. One
//! symptom, three causes, and nothing said so until somebody typed.
//!
//! What makes it reportable is that both ends of the wait are already known. The core binds
//! the socket, so it knows when the wait started, and it runs the callback the bridge's
//! report fires, so it knows when the wait ended. The only thing missing was a deadline between them.
//!
//! And a third thing, which the deadline alone got wrong: whether anybody is looking. The
//! accusation is that a pane looks alive and shows nothing of what is typed into it, and a pane
//! nothing is drawing shows nothing - so a wait is only counted while the window is showing that pane,
//! and a pane that comes back waits again from the moment it is drawn.
//!
//! **What waits here also asks.** Saying so was the whole of this at first, and saying so was
//! not enough: a pane whose bridge was decided on and never started has nothing that can ask
//! for another, because everything that asks is driven by a bridge ending and this one never
//! began. Two agents sat unreachable for ninety minutes that way (kan a_2KIPfvt7L). The
//! condition was already computed here, exactly - socket bound, nothing dialed, the window
//! drawing it, the deadline passed - so this says which panes to ask for as well as which to
//! report, and `respawn` decides whether asking is the right answer for each.
//!
//! Pure - no clock, no thread, no socket. Time arrives as a number, so every rule here is
//! driven by a recorded case: whose deadline has passed, what to say about it, which to ask a
//! bridge for, and what to take back when one turns up late.

use std::collections::{BTreeMap, BTreeSet};

use crate::composition::{DaemonId, PaneKey};
use crate::diagnostics::clock::describe;
use crate::problems::{Problem, Remedy, Severity};
use crate::respawn::{self, Ended, Ending};

/// How many deadlines a pane waits before a bridge is asked for, rather than only reported.
///
/// Three, and not one, because saying something and doing something cost different amounts of
/// being wrong. A sentence about a pane that turns out to be fine is withdrawn a moment later
/// and costs a row in a list. An ask tears down the surface a bridge is the command of - so an
/// ask aimed at a bridge that was merely slow kills one that was about to work, and replaces it
/// with one that is just as slow on a machine that is just as busy. That is a recovery that
/// prevents recovery, and a loaded machine is exactly the condition this was written for.
///
/// The deadline is already 2.5x the budget a launch known to work fits inside. Three of them is
/// past anything measured here, so a bridge that has not dialed by then is absent rather than
/// late. Expressed as a multiple so that a run which shortens the deadline shortens both.
pub const ASK_AFTER_DEADLINES: u64 = 3;

/// What the problem list should be told, having compared the waiting panes against the clock.
///
/// A diff on both halves, because the caller's job is to raise and clear and those are the two
/// things it can do. Working it out here is what keeps the thread holding the clock down to
/// three lines, and it puts the rule that matters under a case: the watch asks repeatedly about
/// a condition that stays true, so a reading that reported every overdue pane every time would
/// republish the roster for as long as a pane stayed quiet.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reported {
    /// Problems for panes that have just fallen overdue, or whose sentence has changed.
    pub raise: Vec<Problem>,

    /// Keys that were raised and are no longer true, and why each stopped being true.
    ///
    /// The why is for the run log. A clear that only says the problem went away cannot tell a
    /// bridge that dialed from a pane nobody is drawing any more, and reconstructing which it
    /// was took somebody the surrounding events and a guess (kan a_2LMpvavhA).
    pub clear: Vec<(String, Cleared)>,

    /// Panes that should be asked for a bridge, because nothing has dialed them.
    ///
    /// Every overdue pane whose last ask is [`ASK_AFTER_DEADLINES`] deadlines old, not only the
    /// ones that have just fallen overdue - which is the difference between this and `raise`.
    /// Saying a thing twice is nagging; asking twice is the recovery, because the first ask is
    /// exactly what may have produced nothing.
    pub stalled: Vec<PaneKey>,
}

/// Why a problem this watch raised was taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleared {
    /// A bridge dialed in, so the pane can be typed into.
    Dialed,

    /// The pane is gone, or its daemon said it is.
    Closed,

    /// The window stopped drawing the pane, and a pane nothing draws is not accused.
    Hidden,

    /// The wait started over - a bridge ended, a socket was opened again, or the pane was drawn
    /// again - so it is counted from now and is said again if it runs out.
    Restarted,
}

impl Cleared {
    /// The word for the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Cleared::Dialed => "dialed",
            Cleared::Closed => "closed",
            Cleared::Hidden => "hidden",
            Cleared::Restarted => "restarted",
        }
    }
}

/// Who is asking for a bridge, which decides whether an ask the shell has not started yet holds
/// this one back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Somebody ran `muster pane reattach`, or its menu item. Always made: it is the way back for
    /// a pane whose shell got an ask and never started a bridge, which nothing automatic will
    /// ask about again.
    Person,

    /// A bridge ended and the replacement policy started another. Always made, because a bridge
    /// ending means the shell started one, whether or not its report has arrived yet.
    Replacement,

    /// Muster asking on its own because nothing has dialed: a daemon that came back. Not made
    /// while the last ask has not been started, for the reason [`Waiting::ask`] gives.
    Unprompted,
}

/// One pane's wait, and what is known about why it is waiting.
#[derive(Debug, Clone)]
struct Wait {
    /// When this wait started, on whatever monotonic scale the caller counts in.
    since: u64,

    /// When the shell last started a bridge for this pane, or failing that when the wait began.
    ///
    /// Separate from `since` because the two answer different questions and must not move
    /// together. How long the pane has been deaf is what the sentence is about, and it has to
    /// keep climbing or a problem raised would clear itself and be raised again every
    /// deadline - the nagging that keying a problem by its condition exists to end. How long a
    /// started bridge has had to dial is what paces the asking.
    ///
    /// From the start rather than from the ask, because a loaded machine puts minutes between
    /// the two: the watch counted nine asks in two minutes that a shell running behind never
    /// reached, and replaced bridges that were only slow to spawn (kan a_2YBZU4Ujx).
    started: u64,

    /// How the last bridge for this pane ended, when there was one.
    ///
    /// The difference between a sentence somebody can act on and a sentence pointing at a log
    /// file. `None` is a pane whose first bridge has not arrived, which is the launch case and
    /// has nothing to explain beyond the wait itself.
    last: Option<Ended>,
}

/// Every pane whose socket is bound and whose bridge has not dialed.
#[derive(Debug, Default)]
pub struct Waiting {
    waits: BTreeMap<PaneKey, Wait>,

    /// Panes asked for whose shell has not said it started the bridge yet.
    ///
    /// Kept apart from the waits because it outlives them: an ask can be made for a pane that
    /// has a bridge, and the report of its start can arrive after that bridge dialed.
    pending: BTreeSet<PaneKey>,

    /// Which panes have already been reported, so that clearing knows what to take back.
    ///
    /// Held here rather than by the caller because it is the other half of the same rule: a
    /// pane is reported once and cleared once, and splitting the two across a lock boundary
    /// is how a stale error outlives the pane it was about.
    reported: BTreeSet<PaneKey>,

    /// What each reported pane was last said to be, so a pane still waiting whose sentence has
    /// changed is said again, and one whose sentence has not is left alone.
    said: BTreeMap<PaneKey, Problem>,

    /// Why a reported pane stopped waiting since the last reading, for the clear that takes its
    /// problem back. Only the two ways a wait ends are written here; the others are still
    /// visible in the wait itself when the reading comes.
    settled: BTreeMap<PaneKey, Cleared>,

    /// Which panes the window is drawing, or `None` while nothing has said.
    ///
    /// `None` is not "no panes". It is the state before a window has published anything, and
    /// filtering on it would be filtering on ignorance - so it means every waiting pane
    /// counts, which is also the only safe direction to be wrong in here.
    visible: Option<BTreeSet<PaneKey>>,
}

impl Waiting {
    pub const fn new() -> Waiting {
        Waiting {
            waits: BTreeMap::new(),
            pending: BTreeSet::new(),
            reported: BTreeSet::new(),
            said: BTreeMap::new(),
            settled: BTreeMap::new(),
            visible: None,
        }
    }

    /// A pane's socket is bound and its bridge is expected.
    ///
    /// Also how a wait restarts. A pane keeps its channel while its surface is thrown away
    /// and built again, so a bridge that exited is a bridge whose replacement has to dial
    /// too - and that second wait is the one the seam's `bridge_link.rs` calls out as the exact
    /// failure the accept loop exists to prevent.
    ///
    /// A socket bound is the first ask for a bridge, so the pane is pending until the shell says
    /// it started one.
    pub fn opened(&mut self, pane: PaneKey, at: u64) {
        self.pending.insert(pane.clone());
        self.waits.insert(pane, Wait { since: at, started: at, last: None });
    }

    /// A surface was torn down to be built again, so its bridge has to dial again.
    ///
    /// Not an ask, unlike [`Waiting::opened`], and it leaves whether one is pending alone: the
    /// notice that the old surface went can arrive after the shell has reported starting the new
    /// one, and taking that start back would leave a pane nothing asks about again.
    pub fn restarted(&mut self, pane: PaneKey, at: u64) {
        let (since, last) = match self.still_said(&pane) {
            Some(wait) => (wait.since, wait.last.clone()),
            None => (at, None),
        };
        self.waits.insert(pane, Wait { since, started: at, last });
    }

    /// The wait of a pane already said to be untypeable, which a bridge ending or a surface
    /// rebuilt does not start over.
    ///
    /// The pane is no more typeable than it was, and starting the clock again took its problem
    /// back and raised it a deadline later - opening a roster somebody had closed, once per
    /// ending (kan a_2P5Y6Fy7L). What is known about why it is waiting still changes, and a
    /// changed sentence is said again by [`Waiting::reconcile`] without being taken back.
    fn still_said(&self, pane: &PaneKey) -> Option<&Wait> {
        self.waits.get(pane).filter(|_| self.reported.contains(pane))
    }

    /// Asks for a bridge for this pane, and says whether the ask is made.
    ///
    /// An [`Ask::Unprompted`] ask is not made while the last one is pending. The shell builds a
    /// bridge only when the number a view carries for the pane moves, so a second ask it has not
    /// reached yet changes nothing it will see sooner - it only replaces the bridge the shell is
    /// about to start. The other two are always made. Either way a made ask is pending until the
    /// shell reports starting it.
    pub fn ask(&mut self, pane: &PaneKey, ask: Ask) -> bool {
        if ask == Ask::Unprompted && self.pending.contains(pane) {
            return false;
        }
        self.pending.insert(pane.clone());
        true
    }

    /// The shell started a bridge for the latest ask, so the asking is timed from now.
    pub fn started(&mut self, pane: &PaneKey, at: u64) {
        self.pending.remove(pane);
        if let Some(wait) = self.waits.get_mut(pane) {
            wait.started = at;
        }
    }

    /// The daemon holding these panes answers again after it stopped, so every pane of its that
    /// no bridge has dialed starts waiting again, from now and with nothing known about why.
    ///
    /// Answers which of them to ask for, which is every one whose last ask has been started: a
    /// bridge started while the daemon was away has failed or will, and one not started yet
    /// will start against a daemon that answers.
    ///
    /// Starting over is what stops a pane accusing the connection once it is back. A wait
    /// carrying a lost connection says to check that the machine is reachable, and said it four
    /// seconds after it was (kan a_2YQD5xCFq); after this, the next reading says only that nothing
    /// has dialed. A pane already said keeps its clock, so that is an update to what it was told
    /// rather than a problem taken back and raised again.
    pub fn reconnected(&mut self, daemon: &DaemonId, at: u64) -> Vec<PaneKey> {
        let mut unstarted = Vec::new();
        for (pane, wait) in &mut self.waits {
            if &pane.daemon != daemon {
                continue;
            }
            let since = if self.reported.contains(pane) { wait.since } else { at };
            *wait = Wait { since, started: at, last: None };
            if !self.pending.contains(pane) {
                unstarted.push(pane.clone());
            }
        }
        unstarted
    }

    /// A bridge for this pane has ended, so the wait starts again knowing why.
    ///
    /// Separate from [`Waiting::opened`] only in what it carries. A pane keeps its channel
    /// while its surface is thrown away and built again, so the wait restarting is the same
    /// wait either way - what is different is that this one can say what happened to the last
    /// bridge, and a pane that stays dark for five seconds after a refused attach has a remedy
    /// where a pane at launch has only a deadline.
    ///
    /// Except when the daemon said the pane no longer exists. No bridge can dial in for that
    /// pane, so there is nothing to wait for - and a wait started here accused the network, five
    /// seconds later, about a pane somebody had just closed (kan a_2LMpvavhA).
    pub fn ended(&mut self, pane: PaneKey, at: u64, ended: Ended) {
        if ended.ending == Ending::Gone {
            self.closed(&pane);
            return;
        }
        let since = self.still_said(&pane).map_or(at, |wait| wait.since);
        self.waits.insert(pane, Wait { since, started: at, last: Some(ended) });
    }

    /// A bridge dialed in, so this pane can be typed into.
    ///
    /// Also settles any ask still pending: a bridge dialing is a bridge the shell started.
    pub fn typeable(&mut self, pane: &PaneKey) {
        self.waits.remove(pane);
        self.pending.remove(pane);
        self.settle(pane, Cleared::Dialed);
    }

    /// The pane is gone, so nothing is owed about it.
    ///
    /// Separate from [`Waiting::typeable`] even though both stop the wait, because a closed
    /// pane is the case that goes wrong when it is forgotten: its error would otherwise
    /// outlive it and sit in the roster naming a pane nobody can look at.
    pub fn closed(&mut self, pane: &PaneKey) {
        self.waits.remove(pane);
        self.pending.remove(pane);
        self.settle(pane, Cleared::Closed);
    }

    /// Which panes the window is drawing, as the view answered it.
    ///
    /// What this raises is that a pane shows nothing of what is typed into it. A pane
    /// nothing is drawing renders nothing, so the sentence is false about it however long its
    /// socket has been bound - and a watch that says it anyway is wrong on its own terms.
    /// That is the whole reason this exists; a zoomed tab is only where somebody noticed,
    /// three false alarms at a time on every launch onto one.
    ///
    /// The set is `View::showing`, which is the window's single answer to which panes are on
    /// screen and is what the roster and attention are already settled against. So this is
    /// that answer reaching one more reader rather than a second opinion about it.
    ///
    /// A pane that comes back waits again from here. Its clock ran while nobody could see it,
    /// so carrying that reading forward would accuse a bridge the moment its pane is drawn,
    /// for a silence nobody was in a position to notice - and a pane that is genuinely deaf
    /// still says so, one full deadline after it is drawn again. Getting this half wrong in
    /// the quiet direction would remove the alarm rather than correct it.
    pub fn showing(&mut self, visible: BTreeSet<PaneKey>, at: u64) {
        for (pane, wait) in &mut self.waits {
            let drawn = self.visible.as_ref().is_none_or(|held| held.contains(pane));
            if !drawn && visible.contains(pane) {
                wait.since = at;
                wait.started = at;
            }
        }
        self.visible = Some(visible);
    }

    /// Compares the waiting panes against the clock and says what the problem list owes.
    ///
    /// `deadline` is how long a pane may wait, in the caller's own units. Zero switches this
    /// off, which is the honest answer for a run that has no bridges to wait for.
    pub fn reconcile(&mut self, now: u64, deadline: u64) -> Reported {
        let overdue: BTreeSet<PaneKey> = if deadline == 0 {
            BTreeSet::new()
        } else {
            self.waits
                .iter()
                .filter(|(pane, _)| self.drawn(pane))
                .filter(|(_, wait)| now.saturating_sub(wait.since) >= deadline)
                .map(|(pane, _)| pane.clone())
                .collect()
        };

        // Every overdue pane whose started bridge has had three deadlines to dial, which is what
        // paces the asking. Separately from `raise`, because the two are opposite rules on
        // purpose: a condition that stays true is said once, and a bridge that never arrived is
        // asked for again. Never a pane whose last ask is pending, for the reason `ask` gives.
        let ask_after = deadline.saturating_mul(ASK_AFTER_DEADLINES);
        let stalled: Vec<PaneKey> = overdue
            .iter()
            .filter(|pane| !self.pending.contains(*pane))
            .filter(|pane| {
                self.waits
                    .get(*pane)
                    .is_some_and(|wait| now.saturating_sub(wait.started) >= ask_after)
            })
            .cloned()
            .collect();

        // Every overdue pane not yet said, and every one already said whose sentence has changed:
        // a condition that stays true is said once, and what is known about it is kept current.
        let raise: Vec<(PaneKey, Problem)> = overdue
            .iter()
            .map(|pane| {
                let last = self.waits.get(pane).and_then(|wait| wait.last.as_ref());
                let problem = Problem {
                    key: key(pane),
                    severity: severity(last),
                    detail: detail(pane, deadline, last),
                    remedy: remedy(pane, last),
                };
                (pane.clone(), problem)
            })
            .filter(|(pane, problem)| self.said.get(pane).is_none_or(|said| said != problem))
            .collect();
        for (pane, problem) in &raise {
            self.said.insert(pane.clone(), problem.clone());
        }
        self.said.retain(|pane, _| overdue.contains(pane));
        let reported = Reported {
            raise: raise.into_iter().map(|(_, problem)| problem).collect(),
            clear: self
                .reported
                .difference(&overdue)
                .map(|pane| (key(pane), self.cleared(pane)))
                .collect(),
            stalled: stalled.clone(),
        };
        for pane in &stalled {
            self.pending.insert(pane.clone());
        }
        self.reported = overdue;
        self.settled.clear();
        reported
    }

    /// Records why a reported pane stopped waiting. A pane nobody was told about has nothing
    /// to take back, so nothing is kept for it.
    fn settle(&mut self, pane: &PaneKey, why: Cleared) {
        if self.reported.contains(pane) {
            self.settled.insert(pane.clone(), why);
        }
    }

    /// Why a pane that was reported is no longer overdue.
    ///
    /// A pane still waiting has one of two reasons, and the wait shows which: the window is not
    /// drawing it, or its clock started again.
    fn cleared(&self, pane: &PaneKey) -> Cleared {
        match self.settled.get(pane) {
            Some(why) => *why,
            None if self.drawn(pane) => Cleared::Restarted,
            None => Cleared::Hidden,
        }
    }

    /// How long until there is something new to say, or `None` when nothing more will change.
    ///
    /// So that a caller holding a real clock sleeps exactly as long as it has to, and an idle
    /// window costs no wakeups at all.
    ///
    /// Two answers are worth stating because they are the two ways a loop around this goes
    /// wrong. An overdue pane that has *already* been reported is not counted for the saying
    /// of it, or the answer would be zero forever and the loop would spin. An overdue pane
    /// that has *not* been reported answers zero, because a pane that fell overdue while the
    /// caller was busy elsewhere must not be slept through - and on a quiet window nothing
    /// else would ever wake it.
    ///
    /// The asking answers separately, and is why a stalled pane does not simply go quiet. A
    /// pane nothing has dialed is asked for again three deadlines after its last bridge started,
    /// whether or not anybody has been told about it - so the loop keeps waking for as long as
    /// the pane is dark, rather than sleeping forever the moment its problem is raised. A pane
    /// whose last ask has not been started adds nothing: only the shell's report ends that wait,
    /// and the report arrives as a call that knocks.
    pub fn next_wake(&self, now: u64, deadline: u64) -> Option<u64> {
        if deadline == 0 {
            return None;
        }
        self.waits
            .iter()
            .filter(|(pane, _)| self.drawn(pane))
            .filter_map(|(pane, wait)| {
                let waited = now.saturating_sub(wait.since);
                let to_say = if waited < deadline {
                    Some(deadline - waited)
                } else {
                    (!self.reported.contains(pane)).then_some(0)
                };
                let to_ask = (!self.pending.contains(pane)).then(|| {
                    deadline
                        .saturating_mul(ASK_AFTER_DEADLINES)
                        .saturating_sub(now.saturating_sub(wait.started))
                });
                match (to_say, to_ask) {
                    (Some(say), Some(ask)) => Some(say.min(ask)),
                    (say, ask) => say.or(ask),
                }
            })
            .min()
    }

    /// Whether the window is drawing this pane, and so whether anything is owed about it.
    fn drawn(&self, pane: &PaneKey) -> bool {
        self.visible.as_ref().is_none_or(|visible| visible.contains(pane))
    }
}

/// Names the condition: this one pane cannot be typed into.
///
/// One key per pane rather than one for the window, because that is the shape of the
/// condition - fourteen panes working and one deaf is the case worth reporting precisely, and
/// a window-wide answer would either accuse the working panes or say nothing while one of
/// them showed nothing of what was typed into it.
///
/// Public because two other things have to spell it the same way: the corpus, which names the
/// keys it expects, and the seam's own test, which reads them back off the wire.
pub fn key(pane: &PaneKey) -> String {
    format!("pane:{pane}")
}

/// What to offer beside that sentence as one click, if anything.
///
/// A pane that never had a bridge, or whose bridge lost its connection, is one Muster asks for
/// again on its own every few deadlines, and whatever last drew it was this window's - so the
/// click only asks sooner. A pane taken over is being shown in another window, and the click takes
/// it back, which that window can do in turn; the sentence beside the button says so. Without
/// the button, a pane with no way out read as dead, and somebody closed a live session over it
/// (kan a_3B5srHrMw).
///
/// A refused pane gets none. Nothing displaced this window there: something else already held
/// the pane when it asked, most often a window somebody is looking at, and taking it is a
/// decision the sentence describes rather than a click to make by accident (kan a_2IQsToWVW).
fn remedy(pane: &PaneKey, last: Option<&Ended>) -> Option<Remedy> {
    match last.map(|ended| ended.ending) {
        None | Some(Ending::Gone | Ending::Lost | Ending::TakenOver) => {
            Some(Remedy::Reattach(pane.clone()))
        }
        Some(Ending::Refused) => None,
    }
}

/// How loudly to say it. A pane taken over is working, and shown in another window, so it is a
/// warning: an error forces a closed sidebar open, which is for something broken.
fn severity(last: Option<&Ended>) -> Severity {
    match last.map(|ended| ended.ending) {
        Some(Ending::TakenOver) => Severity::Warning,
        None | Some(Ending::Gone | Ending::Lost | Ending::Refused) => Severity::Error,
    }
}

/// What to tell somebody whose pane is deaf, and what to do about it.
///
/// The deadline rather than how long it has actually been. An elapsed count would differ on
/// every reading, every reading would count as news to `Problems::raise`, and the roster
/// would republish and reopen itself for as long as the pane stayed quiet - which is exactly
/// the nagging that keying a problem by its condition was meant to end.
///
/// Four sentences rather than one, because the pane looks identical in all four cases and the
/// thing to do differs in every one. Until this, every one of them read as "look in the run
/// log", which is a file nobody has open at the moment their pane stops answering - and the
/// run log itself had the impact and the remedy on the same line all along.
fn detail(pane: &PaneKey, deadline: u64, last: Option<&Ended>) -> String {
    let waited = describe(deadline);
    let asking = describe(deadline.saturating_mul(ASK_AFTER_DEADLINES));
    let reattach = respawn::reattach_command(&pane.pane);
    match last.map(|ended| ended.ending) {
        // Never had a bridge. The launch case, and the three bugs this watch was written for:
        // the bridge failed to dial, the socket path had moved, the channel could not be
        // opened. Nothing has said anything about this pane, so the log is the only lead.
        //
        // `Gone` never waits, because `Waiting::ended` drops it, so it shares the sentence that
        // claims the least.
        None | Some(Ending::Gone) => format!(
            "The pane {pane} has had a socket open for over {waited}, and no bridge has \
             attached - the bridge that draws this pane either never started or cannot reach \
             the socket or its daemon. The pane shows what it last drew and nothing typed into \
             it appears, so it looks frozen rather than broken; every other pane in the window \
             is unaffected. Muster asks for another bridge every {asking} and keeps asking; \
             {reattach} asks now. The run log has the cause: look for `link.accept.failed`, \
             `bridge.exited.reported` and `pane.channel.unavailable`."
        ),

        // Somebody else has it, and Muster left it to them on purpose.
        Some(Ending::TakenOver) => respawn::yielded(pane),

        // Something else was drawing it when this window's bridge asked. Only one stream may
        // draw a pane, and a first bridge does not displace one, because the holder is most
        // often a window somebody is looking at. Every replacement does.
        Some(Ending::Refused) => format!(
            "The pane {pane} has been dark for over {waited}: something else was drawing it when \
             this window asked, and the daemon lets one bridge draw a pane at a time. The agent \
             behind it is untouched and every other pane in the window is unaffected. {reattach} \
             takes it over from whatever holds it."
        ),

        // The connection went, Muster started another bridge, and that one has not dialed
        // either. Naming the host is the remedy: this is what a dropped VPN looks like from a
        // pane, and it recovers on its own the moment the machine is reachable again.
        Some(Ending::Lost) => format!(
            "The pane {pane} lost the connection carrying it and has not got one back within \
             {waited}. It shows what it last painted and takes no keystrokes; the agent behind \
             it is untouched, and panes on other machines in this window are unaffected. Check \
             that the machine holding it is reachable - the run log says `tunnel.down` when the \
             connection is the reason, and Muster keeps asking for a bridge until one dials. \
             {reattach} asks now, once the machine is back."
        ),
    }
}
