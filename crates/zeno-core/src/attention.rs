//! Which agents have been seen, and which are still waiting to be.
//!
//! Four of the eight agent states are the daemon's word and arrive as themselves. `done` is
//! `idle` on a pane nobody has looked at since its agent finished, and the two halves of that
//! have different owners. The daemon knows when an agent finished, and holds it on the pane's
//! record as `finished_unseen` for as long as it runs, so a window opened after the finish still
//! hears it. Only a window knows whether somebody looked, because only the shell can see its own
//! focus. A focused window reports a finish when its keyboard is on that pane. Its daemon
//! clears the fact with `Seen`, and every window then paints the pane `idle`.
//!
//! This module decides when a window has seen a pane, and paints it seen at once rather than
//! after the daemon's answer: a pane somebody is looking at that stayed `done` for a round trip
//! would be the border contradicting the person reading it.
//!
//! **And which of them are worth interrupting somebody for.** Glanceable states are the
//! floor rather than the ceiling: a pane no region is showing is exactly the pane most
//! likely to be waiting, and a border it is not drawing tells nobody. So this also holds
//! the set of panes currently asking for a person, and decides when one joins or leaves it.
//! That is the split `architecture.md` draws, where the core owns the unread set and the
//! shell only delivers: what a banner says and how it is posted is an OS question, and is
//! not here.
//!
//! **And messages for the human** (MIP-4, section 10; Fencil:
//! messaging-human-participant-and-home). A message addressed to the person, or
//! rung to them by its group, asks for them the way a blocked agent does, but no pane asks it:
//! its daemon says what waits for the human in a group, and it asks by that group until the
//! human reads it there, which the daemon then says too.
//!
//! Pure - no clock, no window, no socket. It is a fold over what each pane's daemon says and
//! what the window was showing at the time, which is exactly what a recorded case can drive.

use std::collections::{BTreeMap, BTreeSet};

use crate::AgentState;
use crate::composition::{DaemonId, PaneKey};

/// What a pane is asking of the person, when it is asking anything.
///
/// Three of the states ask. Two ask the same question from opposite ends: `blocked` is an agent
/// that has stopped and wants an answer, and `done` is an agent that has stopped and nobody has
/// noticed. `stuck` is an agent that cannot go on until somebody does something about its
/// program, which has stopped reading. Neither `working`, `waiting` nor `idle` asks for anybody,
/// and `unknown` is the absence of an answer rather than one. The rest are not states: a program
/// in the pane asked for a notification, in words of its own, or a message waits for the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Alert {
    /// An agent waiting on somebody. First, because it is the one somebody is holding up.
    Blocked,
    /// An agent whose program has stopped reading its input. Next, because it is held up too,
    /// and nothing but somebody can free it; after `blocked`, whose answer is one keystroke.
    Stuck,
    /// A message for the human. Next, because addressing the human is the one interruption an
    /// agent chooses to make, where a program's notification is one it makes by habit.
    Message,
    /// A program asked to tell somebody something, and said what ([`Note`]).
    Notified,
    /// An agent that finished while nobody was looking.
    Done,
}

impl Alert {
    /// What an agent in `state` asks for by being in it, whoever is watching: `blocked` and
    /// `stuck`. A window adds what only it can know, such as `done` - a finish nobody has seen -
    /// and a program's notification; a daemon keeps these two alone (MIP-10, section 4; Fencil:
    /// public-api-subscription-events-and-budgets).
    #[must_use]
    pub fn asked_by(state: AgentState) -> Option<Alert> {
        match state {
            AgentState::Blocked => Some(Alert::Blocked),
            AgentState::Stuck => Some(Alert::Stuck),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Alert::Blocked => "blocked",
            Alert::Stuck => "stuck",
            Alert::Message => "message",
            Alert::Notified => "notified",
            Alert::Done => "done",
        }
    }

    /// Whether the pane goes on asking once somebody has looked at it. A dialog still waits for
    /// its answer after a look; a finish and a program's notification were only news.
    fn outlasts_a_look(self) -> bool {
        matches!(self, Alert::Blocked | Alert::Stuck)
    }
}

/// What asks for somebody: a pane, or a group where a message waits for the human.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Asker {
    Pane(PaneKey),
    Group(GroupKey),
}

impl std::fmt::Display for Asker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Asker::Pane(pane) => pane.fmt(f),
            Asker::Group(group) => group.fmt(f),
        }
    }
}

/// A group of messages, on the daemon that told the window about it. The name is the one that
/// daemon gives the group, `review@devenv` for one it holds a copy of.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupKey {
    pub daemon: DaemonId,
    pub group: String,
}

impl std::fmt::Display for GroupKey {
    /// `local/review`, as a pane is `local/p1w3r07bsd`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.daemon, self.group)
    }
}

/// A message group's name at the daemon that keeps its log, keyed by that daemon's identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConversationTarget {
    pub daemon: String,
    pub group: String,
}

/// What waits for the human in one group, as its daemon says it: the unread messages that
/// would wake the human, the last of them, how many were addressed to them, and who wrote them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HumanNotice {
    /// The first message waiting, where a conversation opened now marks the unread ones as
    /// beginning.
    pub first: u64,
    pub last: u64,
    pub count: u64,
    pub to_you: u64,
    pub from: Vec<String>,
    /// Whether the human is in the group: one they read to the end is still theirs, one they
    /// left is not.
    pub member: bool,
    /// The words of the one message waiting, when it is Zeno's own, for a banner to say:
    /// empty otherwise.
    pub said: String,
    /// The closed parent whose helpers the notice's lone message brings forward.
    pub helpers_of: Option<String>,
    /// The questions waiting that have their answer already, given away from the window.
    pub answered: Vec<u64>,
    pub target: Option<ConversationTarget>,
}

impl HumanNotice {
    /// Whether a window keeps the group listed: the human is in it, or something in it waits
    /// for them - which a daemon too old to say `member` still says.
    #[must_use]
    pub fn listed(&self) -> bool {
        self.member || self.count > 0
    }
}

/// What a program's notification said (OSC 9 or OSC 777).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub title: String,
    pub body: String,
}

/// Which of those are worth interrupting somebody for.
///
/// Both on by default, because both are a person being waited on and a state that never
/// notifies is a state you have to go and look for. The mute is the answer for fifteen
/// agents at once, and it is a third key rather than "set both to false" so that turning
/// the noise off for an afternoon does not cost you the two answers underneath it.
///
/// A program's own notification is on by default for the same reason: a program that asks to
/// notify somebody has said it is worth it, which a bell never has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "one answer per key of `[notifications]`")]
pub struct Notifications {
    pub blocked: bool,
    pub stuck: bool,
    pub programs: bool,
    /// Messages for the human. On, because a message only notifies when an agent chose to
    /// address the person, or a group was convened to ring them.
    pub messages: bool,
    pub done: bool,
    pub muted: bool,
}

impl Default for Notifications {
    fn default() -> Notifications {
        Notifications {
            blocked: true,
            stuck: true,
            programs: true,
            messages: true,
            done: true,
            muted: false,
        }
    }
}

impl Notifications {
    pub fn allows(self, alert: Alert) -> bool {
        !self.muted
            && match alert {
                Alert::Blocked => self.blocked,
                Alert::Stuck => self.stuck,
                Alert::Message => self.messages,
                Alert::Notified => self.programs,
                Alert::Done => self.done,
            }
    }
}

/// How a pane's request for somebody changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attend {
    /// This pane is asking for somebody and was not a moment ago.
    Raised(Alert),
    /// Anything already delivered about this pane is stale: it has stopped asking, or somebody
    /// has looked at it since.
    Withdrawn,
}

/// What looking at the window changed.
///
/// Three lists rather than one, because they answer different questions and overlap only by
/// coincidence. A finished pane looked at is a pane whose *state* is now `idle`, which the
/// border and the roster have to be told, and whose daemon has to be told too. A `blocked` pane
/// looked at has the same state it had a moment ago and goes on asking, but its notification has
/// done its work.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Noticed {
    /// Panes whose presented state changed, to be re-announced.
    pub settled: Vec<PaneKey>,
    /// Finished panes this look has seen, each to be reported to its daemon with `Seen`.
    pub reported: Vec<PaneKey>,
    /// Panes whose delivered notification is to be taken down.
    pub withdrawn: Vec<PaneKey>,
}

/// What one pane's record changed here.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub attend: Option<Attend>,
    /// The pane finished in front of somebody, so its daemon is to be told it was seen.
    pub reported: bool,
}

/// What a pane is asking for, and when it started asking for it.
#[derive(Debug, Clone, Copy)]
struct Raised {
    alert: Alert,
    since_ms: i64,
    /// When, as a count of raises: a pane's wait restarts when what it asks for changes.
    order: u64,
    /// Whether a banner stands for it. A pane asks whether or not one does: the file decides
    /// what is worth interrupting for, and a pane already asking when the window met it was
    /// never news to announce.
    announced: bool,
    /// Whether the pane has been on screen in the focused window since it started asking.
    looked_at: bool,
}

impl Raised {
    /// What sorts one ask before another, ahead of how long each has waited.
    fn urgency(&self) -> (bool, Alert) {
        (self.looked_at, self.alert)
    }
}

/// What this window has seen, and what is still waiting for somebody.
#[derive(Debug, Default)]
pub struct Attention {
    /// Whether this window has the OS's focus. Starts false: a window that has not yet been
    /// told it is focused has not been seen through, and guessing the friendlier answer
    /// would mark agents seen that nobody looked at.
    focused: bool,

    /// The panes on screen right now. A pane hidden behind its tab's zoom is not among them,
    /// because the published tree holds only the zoomed pane when a tab is zoomed.
    visible: BTreeSet<PaneKey>,

    keyboard: Option<PaneKey>,

    /// Panes whose daemon says their agent finished and nobody has seen it since: the
    /// daemon's `finished_unseen`, as last heard.
    finished: BTreeSet<PaneKey>,

    /// Finished panes this window has reported seen, and whose daemon has not yet said so
    /// back. Painted `idle` meanwhile, and let go of when the daemon clears the fact.
    reported: BTreeSet<PaneKey>,

    /// Panes somebody marked unread while looking at them, which do not count as seen until
    /// the keyboard has left the pane or its window. This keeps marking the current pane
    /// unread from clearing the mark in the same publish.
    marked: BTreeSet<PaneKey>,

    /// The panes asking for somebody right now, and what each is asking - the unread set
    /// `architecture.md` says the core owns, and what going to the pane that asked walks.
    ///
    /// Every pane blocked or stuck, and every pane finished or with a program's request standing
    /// that nobody has looked at: what the sidebar shows as asking. Whether each has a banner is
    /// [`Raised::announced`], and not whether it is here. A muted window still paints `done`
    /// on its borders and still lists it in the roster; what mute takes away is the
    /// interruption, and a chord somebody presses is not one.
    ///
    /// Deliberately not the same thing as `finished`, which decides what a pane *is*. Folding
    /// the two together would make a preference about banners silently change the state
    /// vocabulary this product is built on.
    raised: BTreeMap<PaneKey, Raised>,
    /// When each pane's last announced blocked spell began, as its daemon dated it: a pane
    /// blocked again with the same date is the dialog a Return or Esc left unchanged, which asks
    /// again without a second banner.
    blocked_since: BTreeMap<PaneKey, u64>,

    /// How many times a pane has started asking, which numbers each [`Raised`].
    raises: u64,

    /// What each pane raised as [`Alert::Notified`] said.
    notes: BTreeMap<PaneKey, Note>,

    /// Groups where a message waits for the human, each asking as [`Alert::Message`], numbered
    /// among the panes' raises so that going to what asked walks both in one order.
    messages: BTreeMap<GroupKey, (Raised, HumanNotice)>,

    /// Panes whose program rang the bell since somebody last looked at them. A mark on the
    /// pane and never a banner: shells ring for a completion that found nothing, and a banner
    /// for each would teach somebody to mute everything.
    rang: BTreeSet<PaneKey>,

    /// Panes whose daemon says they are quiet, which ask for nobody: no banner, and nothing for
    /// going to what asks to go to. Their state still paints, `done` included, because that is
    /// what a pane is rather than what Zeno does about it. Unlike a mute, which keeps every
    /// pane asking without a banner, a quiet pane is one the person has said is somebody
    /// else's to watch - the agent that made it - so a chord to the most urgent ask must not
    /// land there either.
    quiet: BTreeSet<PaneKey>,

    /// Daemons this window cannot reach, whose panes and groups ask for nobody while it cannot.
    /// What they raised is kept rather than withdrawn: a dropped VPN that comes straight back
    /// must not post every banner again, and an agent that was blocked before the drop is
    /// asking again the moment its daemon says so. What goes is the ask itself - a chord to
    /// the most urgent ask, or a window saying something waits, on a pane whose agent may be
    /// long gone.
    away: BTreeSet<DaemonId>,

    notifications: Notifications,
}

impl Attention {
    pub fn new() -> Attention {
        Attention::default()
    }

    /// Takes a new answer about what is worth interrupting somebody for.
    ///
    /// Returns the panes whose delivered notifications the change has made stale. Nothing is
    /// raised retroactively when a state is switched back on: a notification is about the
    /// moment a pane started asking, and an agent that has been waiting ten minutes is
    /// already on its own border and in the roster. Answering a save with a banner for
    /// something already on screen would be the config file shouting about itself.
    ///
    /// A silenced pane goes on asking: only its banner goes.
    pub fn notifying(&mut self, notifications: Notifications) -> Vec<Asker> {
        self.notifications = notifications;
        let panes =
            self.raised.iter_mut().map(|(pane, raised)| (Asker::Pane(pane.clone()), raised));
        let groups = self
            .messages
            .iter_mut()
            .map(|(group, (raised, _))| (Asker::Group(group.clone()), raised));
        panes
            .chain(groups)
            .filter(|(_, raised)| raised.announced && !notifications.allows(raised.alert))
            .map(|(asker, raised)| {
                raised.announced = false;
                asker
            })
            .collect()
    }

    /// Whether anything is asking at all: what [`Attention::asking`] would say is not empty,
    /// without sorting anything to say it.
    pub fn anything_asking(&self) -> bool {
        self.raised.keys().any(|pane| !self.away.contains(&pane.daemon))
            || self.messages.keys().any(|group| !self.away.contains(&group.daemon))
    }

    /// Every pane asking for somebody, the one being waited on first.
    ///
    /// What nobody has looked at comes before every pane somebody has, so going to what asks
    /// moves on from a dialog left for later. Within each half, the ordering is the urgency
    /// ordering rather than an incidental one: `blocked` is somebody held up right now and `done`
    /// is somebody who was held up at some point, so a reader working down this list works down it
    /// in the order that costs least. Within one alert, the pane that started asking first comes
    /// first, having waited longest.
    pub fn asking(&self) -> Vec<(Asker, Alert)> {
        self.by_urgency().into_iter().map(|(asker, raised)| (asker, raised.alert)).collect()
    }

    fn by_urgency(&self) -> Vec<(Asker, &Raised)> {
        let panes = self
            .raised
            .iter()
            .filter(|(pane, _)| !self.away.contains(&pane.daemon))
            .map(|(pane, raised)| (Asker::Pane(pane.clone()), raised));
        let groups = self
            .messages
            .iter()
            .filter(|(group, _)| !self.away.contains(&group.daemon))
            .map(|(group, (raised, _))| (Asker::Group(group.clone()), raised));
        let mut asking: Vec<(Asker, &Raised)> = panes.chain(groups).collect();
        asking.sort_by_key(|(_, raised)| (raised.urgency(), raised.order));
        asking
    }

    /// What the chord for what asks goes to: the most urgent, or, from `here`, which goes on
    /// asking while the human is in it, the next in turn unless something more urgent asks.
    pub fn next_asking(&self, here: impl Fn(&Asker) -> bool) -> Option<Asker> {
        let mut asking = self.by_urgency();
        let at = asking.iter().position(|(asker, _)| here(asker));
        let next = match at {
            Some(at) if asking[0].1.urgency() == asking[at].1.urgency() => (at + 1) % asking.len(),
            _ => 0,
        };
        (next < asking.len()).then(|| asking.swap_remove(next).0)
    }

    pub fn raised_at(&self, asker: &Asker) -> Option<i64> {
        match asker {
            Asker::Pane(pane) => self.raised.get(pane).map(|raised| raised.since_ms),
            Asker::Group(group) => self.messages.get(group).map(|(raised, _)| raised.since_ms),
        }
    }

    /// Whether this window can reach `daemon`. While it cannot, nothing on it asks
    /// ([`Attention::asking`]); what it raised waits, unannounced, for it to answer again.
    pub fn reachable(&mut self, daemon: &DaemonId, reachable: bool) {
        if reachable {
            self.away.remove(daemon);
        } else {
            self.away.insert(daemon.clone());
        }
    }

    /// What a group's daemon now says waits for the human there: nothing, once the human has
    /// read it. `looking` is the group's conversation shown in the focused window in front, which
    /// is the human reading it, so it asks nothing and the caller reads it for them.
    ///
    /// Each message that waits announces again, as a program's notification does not, because
    /// every one of them is an agent that chose to address the person (MIP-4, Decision 1a; Fencil:
    /// messaging-human-participant-and-home). A
    /// word that is not news - the same last message, from a daemon the window reconnected to -
    /// announces nothing, and the group keeps its place in the list, having waited since the
    /// first.
    ///
    /// Unlike a pane met on the way up, a group met on the way up announces: messages to the
    /// human wait unread while no window is open and notify at the next launch, since nobody
    /// was there to hear them arrive.
    pub fn messaged(
        &mut self,
        group: &GroupKey,
        notice: Option<HumanNotice>,
        looking: bool,
        now_ms: i64,
    ) -> Option<Attend> {
        let Some(notice) = notice.filter(|notice| notice.count > 0 && !looking) else {
            let (raised, _) = self.messages.remove(group)?;
            return raised.announced.then_some(Attend::Withdrawn);
        };
        let announced = self.notifications.allows(Alert::Message);
        match self.messages.get_mut(group) {
            Some((_, held)) if held.last == notice.last => {
                *held = notice;
                None
            }
            Some((raised, held)) => {
                *held = notice;
                let had_banner = raised.announced;
                raised.announced = announced;
                if announced {
                    Some(Attend::Raised(Alert::Message))
                } else {
                    had_banner.then_some(Attend::Withdrawn)
                }
            }
            None => {
                self.raises += 1;
                let raised = Raised {
                    alert: Alert::Message,
                    order: self.raises,
                    announced,
                    since_ms: now_ms,
                    looked_at: false,
                };
                self.messages.insert(group.clone(), (raised, notice));
                announced.then_some(Attend::Raised(Alert::Message))
            }
        }
    }

    /// What waits for the human in a group, while it asks.
    pub fn human_notice(&self, group: &GroupKey) -> Option<&HumanNotice> {
        self.messages.get(group).map(|(_, notice)| notice)
    }

    /// A pane this window is meeting for the first time, as its daemon already had it.
    ///
    /// Announces nothing, whatever it says. Zeno witnessed no transition here, and quitting
    /// and coming back is the ordinary case, so a banner would be Zeno announcing history at
    /// launch. A pane blocked, or carrying a finish, is still asking, though - `blocked` or
    /// `done` on the border and in the roster until a look finds it - and asking ahead of every
    /// pane that starts later, having waited since before this window was open.
    ///
    /// Returns whether the window's keyboard is already on the finished pane, in which case it is
    /// reported seen: a daemon's panes are published before they are met.
    pub fn met(&mut self, pane: &PaneKey, state: AgentState, finished: bool) -> bool {
        if finished {
            self.finished.insert(pane.clone());
        }
        self.ask_silently_for(pane, state, finished);
        self.seen(pane) && finished && self.reported.insert(pane.clone())
    }

    /// Takes a pane's record after its agent moved or its finish was set or cleared: whether
    /// that changes what the pane is asking of the person, and whether it finished in front of
    /// somebody.
    ///
    /// `blocked` asks whenever the agent is in it, and a repeat of the same answer is not news.
    /// A finish asks once, when the daemon first says it, so a pane already `done` whose agent
    /// then quits does not ask again. Anything else takes a request back: an agent that went
    /// back to work, and a finish another window saw and cleared, are no longer waiting on
    /// anybody.
    ///
    /// A finish on the pane with the keyboard is reported seen. Blocked and stuck panes
    /// ask without a banner while visible in the focused window.
    ///
    /// `since_ms` is when its daemon says the pane entered `state`. A blocked spell already
    /// announced asks again silently: the daemon keeps a dialog's date when a key typed at it
    /// left it unchanged, and that dialog was on somebody's screen a moment ago.
    pub fn observed(
        &mut self,
        pane: &PaneKey,
        state: AgentState,
        finished: bool,
        since_ms: Option<u64>,
    ) -> Observed {
        let newly_finished = finished && self.finished.insert(pane.clone());
        let busy = matches!(
            state,
            AgentState::Working
                | AgentState::Blocked
                | AgentState::Waiting
                | AgentState::Stuck
                | AgentState::Crashed
        );
        // A pane marked unread keeps its finish through a record its daemon sent before it took
        // the mark; new work is what ends it, and the reason not to count a look as seeing it.
        if !finished && (busy || !self.marked.contains(pane)) {
            self.finished.remove(pane);
            self.reported.remove(pane);
            self.marked.remove(pane);
        }
        let finish_stands = finished || self.marked.contains(pane);
        let seen = self.seen(pane);
        let alert = Alert::asked_by(state);
        if seen || (alert.is_some() && self.in_view(pane)) {
            let reported = seen && finished && self.reported.insert(pane.clone());
            let attend = match alert {
                Some(alert) => self.ask_in_view(pane, alert),
                None => self.withdraw(pane),
            };
            return Observed { attend, reported };
        }
        let announced_already =
            since_ms.is_some() && self.blocked_since.get(pane) == since_ms.as_ref();
        let attend = if state == AgentState::Blocked && announced_already {
            self.ask_silently(pane, Alert::Blocked);
            None
        } else if let Some(alert) = alert {
            let attend = self.raise(pane, alert);
            if let (Alert::Blocked, Some(since)) = (alert, since_ms) {
                self.blocked_since.insert(pane.clone(), since);
            }
            attend
        } else if self.alert(pane) == Some(Alert::Notified) {
            // A program's request stands until somebody looks, whatever its agent does next.
            None
        } else if newly_finished && (busy || self.in_view(pane)) {
            // A chore can restore a finish that already asked. A visible split has its border
            // to show the finish while it waits for the keyboard.
            self.ask_silently(pane, Alert::Done);
            None
        } else if newly_finished {
            self.raise(pane, Alert::Done)
        } else if finish_stands && self.alert(pane) == Some(Alert::Done) {
            None
        } else if finish_stands && self.alert(pane) == Some(Alert::Blocked) {
            // What the pane's type asked over the finish has ended, and nobody has seen the finish.
            let withdrawn = self.withdraw(pane);
            self.ask_silently(pane, Alert::Done);
            withdrawn
        } else {
            self.withdraw(pane)
        };
        Observed { attend, reported: false }
    }

    /// Takes the daemon's word on whether a pane is quiet, with what the pane is now.
    ///
    /// A pane made quiet stops asking, and says so when a banner stood for what it asked. One
    /// made to ask again asks silently for what it is in, as a pane met for the first time
    /// does ([`Attention::met`]): its blocking or finishing happened while it was quiet, and a
    /// banner now would be news from before.
    pub fn quiet(
        &mut self,
        pane: &PaneKey,
        quiet: bool,
        state: AgentState,
        finished: bool,
    ) -> Option<Attend> {
        if quiet {
            return self.quiet.insert(pane.clone()).then(|| self.withdraw(pane)).flatten();
        }
        if self.quiet.remove(pane) {
            self.ask_silently_for(pane, state, finished);
        }
        None
    }

    /// Asks, without a banner, for whatever a pane that Zeno did not watch get there is in.
    fn ask_silently_for(&mut self, pane: &PaneKey, state: AgentState, finished: bool) {
        let Some(alert) = Alert::asked_by(state).or(finished.then_some(Alert::Done)) else {
            return;
        };
        if !self.sees_alert(pane, alert) {
            self.ask_silently(pane, alert);
        } else if alert.outlasts_a_look() {
            self.ask_in_view(pane, alert);
        }
    }

    /// A program in the pane rang the bell. Returns whether that marked the pane, which it does
    /// unless somebody is looking at it or it is marked already. A quiet pane is marked too: the
    /// mark is seen only by looking, and the shell leaves a quiet pane's bell off the Dock.
    pub fn bell(&mut self, pane: &PaneKey) -> bool {
        !self.in_view(pane) && self.rang.insert(pane.clone())
    }

    /// Whether a bell in this pane has gone unseen.
    pub fn has_rung(&self, pane: &PaneKey) -> bool {
        self.rang.contains(pane)
    }

    /// A program in the pane asked to notify somebody. `agent` is the harness the pane's daemon
    /// recognized in it, if any.
    ///
    /// Asks unless somebody is looking at the pane, the file says programs are not worth
    /// interrupting for, or the pane is already blocked, which is the more urgent ask. Nor does
    /// it ask again while the pane is still asking with a notification of its own: a program that
    /// notifies in a loop would otherwise post a banner and a sound each time, and the first has
    /// already said the pane wants somebody. So the banner keeps the first one's words.
    ///
    /// Nor does a pane running an agent Zeno recognizes. An agent notifies at the moments its
    /// state already asks about - Claude Code when it has sat idle, and at a permission prompt -
    /// so a banner of its own is `done` or `blocked` asked twice, and one that ignores what the
    /// file says about them. Its shell's programs ask again once it has gone.
    pub fn notified(
        &mut self,
        pane: &PaneKey,
        note: Note,
        agent: Option<&str>,
        now_ms: i64,
    ) -> Option<Attend> {
        if agent.is_some()
            || self.in_view(pane)
            || self.quiet.contains(pane)
            || matches!(self.alert(pane), Some(Alert::Blocked | Alert::Stuck | Alert::Notified))
        {
            return None;
        }
        if !self.notifications.allows(Alert::Notified) {
            // Silenced, so it asks without a banner - unless the pane already asks, whose own
            // banner, if it has one, is the one to leave standing.
            if self.alert(pane).is_none() {
                self.notes.insert(pane.clone(), note);
                self.stamp(pane, Alert::Notified, false, now_ms);
            }
            return None;
        }
        self.notes.insert(pane.clone(), note);
        self.stamp(pane, Alert::Notified, true, now_ms);
        Some(Attend::Raised(Alert::Notified))
    }

    /// What the pane's program said, while the pane is asking with it.
    pub fn note(&self, pane: &PaneKey) -> Option<&Note> {
        if self.alert(pane) == Some(Alert::Notified) { self.notes.get(pane) } else { None }
    }

    /// What the window should show for a pane, given what its daemon says the agent is doing.
    ///
    /// A finish is `done` whether the agent is idle or has left the pane, which is how a crash
    /// or a one-shot run ends. The daemon clears it when the agent works or waits on somebody
    /// again, so a busy state should never arrive carrying one; if it does, the busy state wins.
    /// So does `waiting`, which the daemon sets no finish under and clears one for, and `stuck`:
    /// an agent that finished and then stopped reading needs somebody for the second, not the
    /// first. A crash the daemon knows of is shown as `crashed`, not as a finish.
    pub fn presented(&self, pane: &PaneKey, state: AgentState) -> AgentState {
        // Crashed is no finish either: the agent stopped mid-work.
        let busy = matches!(
            state,
            AgentState::Working
                | AgentState::Blocked
                | AgentState::Waiting
                | AgentState::Stuck
                | AgentState::Crashed
        );
        if !busy && self.finished.contains(pane) && !self.reported.contains(pane) {
            AgentState::Done
        } else {
            state
        }
    }

    /// Whether the window in front is focused: what a pane on screen, and a conversation shown,
    /// need to count as seen.
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// The window gained or lost the OS's focus.
    ///
    /// Returns the panes whose presentation this changed, so a caller can re-announce those
    /// and nothing else - an agent-state change costs that change rather than a walk of
    /// every pane (`architecture.md`, fast is a feature).
    ///
    /// Losing focus changes nothing, and that asymmetry is the point: looking away from a
    /// pane you already looked at does not un-see it.
    pub fn window_focused(&mut self, focused: bool) -> Noticed {
        self.focused = focused;
        if !focused {
            self.marked.clear();
        }
        if focused { self.noticed() } else { Noticed::default() }
    }

    /// What the window is showing now and which pane has its keyboard.
    ///
    /// Returns the panes whose presentation this changed, on the same terms as
    /// [`Attention::window_focused`].
    pub fn showing(&mut self, visible: BTreeSet<PaneKey>, keyboard: Option<PaneKey>) -> Noticed {
        let keyboard = keyboard.filter(|pane| visible.contains(pane));
        self.marked.retain(|pane| keyboard.as_ref() == Some(pane));
        self.visible = visible;
        self.keyboard = keyboard;
        if self.focused { self.noticed() } else { Noticed::default() }
    }

    /// Lets go of a pane the backend no longer holds.
    ///
    /// Called when a pane closes or exits. A name can come back: a daemon that restarts brings
    /// each pane back under its old name with a new shell in it, and what is held here about
    /// the old one must not be inherited by the new.
    ///
    /// Says so when the pane was asking for somebody, because a notification outliving its
    /// pane is one that answers a click by focusing nothing.
    pub fn forget(&mut self, pane: &PaneKey) -> Option<Attend> {
        self.rang.remove(pane);
        self.quiet.remove(pane);
        self.finished.remove(pane);
        self.reported.remove(pane);
        self.visible.remove(pane);
        self.blocked_since.remove(pane);
        self.marked.remove(pane);
        self.withdraw(pane)
    }

    /// A daemon's connection came back, so what this window reported to it may never have
    /// arrived.
    ///
    /// Its reports are taken back, and each of those panes is `done` again until a look finds
    /// it: a finish the daemon still holds may be one it never heard was seen, or a new one
    /// that arrived while the connection was down. Painting it `done` is the answer that can be
    /// wrong only by asking somebody to look. What is on screen in a focused window is reported
    /// again at once if it has the keyboard.
    pub fn reconnected(&mut self, daemon: &DaemonId) -> Noticed {
        let taken_back: Vec<PaneKey> =
            self.reported.iter().filter(|pane| &pane.daemon == daemon).cloned().collect();
        for pane in &taken_back {
            self.reported.remove(pane);
        }
        let mut noticed = if self.focused { self.noticed() } else { Noticed::default() };
        noticed.settled =
            taken_back.into_iter().filter(|pane| !noticed.reported.contains(pane)).collect();
        self.done_again(&noticed.settled);
        noticed
    }

    /// A daemon refused this window's report that it saw these panes, as one partway through
    /// handing its panes to another refuses every change.
    ///
    /// The reports are taken back, so each pane is `done` again, as the daemon and every other
    /// window still have it, and returns the ones whose presentation that changed. Nothing is
    /// reported again at once, since a daemon still refusing would refuse that too: the next
    /// look reports it, as [`Attention::reconnected`] does for a daemon that comes back.
    pub fn refused(&mut self, panes: &[PaneKey]) -> Vec<PaneKey> {
        let taken_back: Vec<PaneKey> =
            panes.iter().filter(|pane| self.reported.remove(*pane)).cloned().collect();
        self.done_again(&taken_back);
        taken_back
    }

    /// Reports a finish on the pane with the keyboard and withdraws alerts already in view.
    fn noticed(&mut self) -> Noticed {
        let reported: Vec<PaneKey> = self
            .keyboard
            .as_ref()
            .filter(|pane| {
                self.finished.contains(*pane) && !self.reported.contains(*pane) && self.seen(pane)
            })
            .cloned()
            .into_iter()
            .collect();
        self.reported.extend(reported.iter().cloned());
        let looked_at: Vec<PaneKey> = self
            .raised
            .iter()
            .filter(|(pane, raised)| self.sees_alert(pane, raised.alert))
            .map(|(pane, _)| pane.clone())
            .collect();
        let withdrawn: Vec<PaneKey> =
            looked_at.into_iter().filter(|pane| self.looked(pane).is_some()).collect();
        let heard: Vec<PaneKey> = self.rang.intersection(&self.visible).cloned().collect();
        for pane in &heard {
            self.rang.remove(pane);
        }
        // A pane that finished and rang is announced once, for both.
        let mut settled = reported.clone();
        settled.extend(heard.into_iter().filter(|pane| !reported.contains(pane)));
        Noticed { settled, reported, withdrawn }
    }

    /// Starts this pane asking, with a banner unless the file says that state is not worth
    /// interrupting for.
    ///
    /// A state that is muted takes down the banner the pane had for what it asked before,
    /// rather than leaving it: a pane that asked under the old setting is still on somebody's
    /// screen, and leaving it there would make a mute mean "no new ones" rather than "quiet".
    fn raise(&mut self, pane: &PaneKey, alert: Alert) -> Option<Attend> {
        // An unchanged answer is not news. A pane that blocks, is re-reported as blocked, and
        // blocks again should interrupt somebody once, and keeps its place in the list.
        if self.alert(pane) == Some(alert) {
            return None;
        }
        if self.quiet.contains(pane) {
            return self.withdraw(pane);
        }
        let had_banner = self.raised.get(pane).is_some_and(|raised| raised.announced);
        let announced = self.notifications.allows(alert);
        self.stamp(pane, alert, announced, 0);
        if announced {
            Some(Attend::Raised(alert))
        } else {
            had_banner.then_some(Attend::Withdrawn)
        }
    }

    /// Has a pane somebody is looking at ask for `alert`, which outlasts the look: listed, with no
    /// banner.
    fn ask_in_view(&mut self, pane: &PaneKey, alert: Alert) -> Option<Attend> {
        if self.quiet.contains(pane) {
            return self.withdraw(pane);
        }
        let took_down = self.looked(pane);
        self.ask_silently(pane, alert);
        self.looked(pane);
        took_down
    }

    /// Somebody looked at a pane that asks. That takes its banner down, and ends the ask unless
    /// what it asks for outlasts a look.
    fn looked(&mut self, pane: &PaneKey) -> Option<Attend> {
        match self.raised.get_mut(pane) {
            Some(raised) if raised.alert.outlasts_a_look() => {
                raised.looked_at = true;
                std::mem::take(&mut raised.announced).then_some(Attend::Withdrawn)
            }
            _ => self.withdraw(pane),
        }
    }

    /// Starts this pane asking with no banner, unless it already asks for the same.
    fn ask_silently(&mut self, pane: &PaneKey, alert: Alert) {
        if self.alert(pane) != Some(alert) && !self.quiet.contains(pane) {
            self.stamp(pane, alert, false, 0);
        }
    }

    /// Panes a daemon has `done` again after this window reported them seen, which ask again
    /// unless somebody is looking at them now. Nothing new finished, so nothing is announced.
    fn done_again(&mut self, panes: &[PaneKey]) {
        for pane in panes {
            if self.finished.contains(pane) && !self.seen(pane) {
                self.ask_silently(pane, Alert::Done);
            }
        }
    }

    /// What the pane is asking for, if anything.
    fn alert(&self, pane: &PaneKey) -> Option<Alert> {
        self.raised.get(pane).map(|raised| raised.alert)
    }

    /// Records that the pane has started asking for `alert`, after every pane that asked
    /// before it.
    fn stamp(&mut self, pane: &PaneKey, alert: Alert, announced: bool, since_ms: i64) {
        self.raises += 1;
        self.raised.insert(
            pane.clone(),
            Raised { alert, order: self.raises, announced, since_ms, looked_at: false },
        );
    }

    /// Stops the pane asking. Says so only when a banner stood for it, since that is what
    /// there is to take down.
    fn withdraw(&mut self, pane: &PaneKey) -> Option<Attend> {
        self.notes.remove(pane);
        self.raised.remove(pane).filter(|raised| raised.announced).map(|_| Attend::Withdrawn)
    }

    fn in_view(&self, pane: &PaneKey) -> bool {
        self.focused && self.visible.contains(pane)
    }

    fn seen(&self, pane: &PaneKey) -> bool {
        self.in_view(pane) && self.keyboard.as_ref() == Some(pane) && !self.marked.contains(pane)
    }

    fn sees_alert(&self, pane: &PaneKey, alert: Alert) -> bool {
        match alert {
            Alert::Done => self.seen(pane),
            _ => self.in_view(pane),
        }
    }

    /// Somebody marked the pane unread, as an email is: it reads `done` and asks, without a
    /// banner, until somebody sees it again - which, for a pane being looked at now, is the
    /// first look after it has been out of sight. Its daemon is told separately, and its
    /// finish arriving back from there is then nothing new.
    ///
    /// Returns whether that changed how the pane presents.
    pub fn marked_unread(&mut self, pane: &PaneKey) -> bool {
        if self.seen(pane) {
            self.marked.insert(pane.clone());
        }
        let changed = self.finished.insert(pane.clone()) | self.reported.remove(pane);
        if !self.alert(pane).is_some_and(Alert::outlasts_a_look) {
            self.ask_silently(pane, Alert::Done);
        }
        changed
    }

    /// The pane's daemon refused to mark it unread, so it is as its daemon has it again: not
    /// finished. Returns whether that changed how the pane presents.
    pub fn unmarked(&mut self, pane: &PaneKey) -> bool {
        self.marked.remove(pane);
        if self.alert(pane) == Some(Alert::Done) {
            self.withdraw(pane);
        }
        self.finished.remove(pane)
    }
}
