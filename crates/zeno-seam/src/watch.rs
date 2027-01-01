//! What a caller watching agent states is sent, as the window hears it.
//!
//! The shell is told every change to a pane's agent as it happens, which is how the sidebar
//! repaints. A caller outside the process had nothing like it: it polled `ReadWindow` and diffed
//! the answers, late by its polling interval and blind to a finish and a new turn between two
//! polls (kan a_2M9T8O6dL). A watch pairs the state and date from the same daemon update.
//!
//! Registered before anything is read. A watch registers, then takes its first picture of each
//! daemon's health and of the panes, so every change lands in that picture or in the channel after
//! it and none falls between the two. A change can land in both; [`Watch`] drops what it has
//! already sent.
//!
//! Daemon health is in it because nothing about a pane reaches the window while its daemon is
//! stale. A watch silent through that reads as agents that all went quiet at once, and a wait on
//! one of those panes could only run out its timeout as though the agent were still busy (kan
//! a_2P5njTPcm).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::poison;
use zeno_core::mirror::Health;
use zeno_core::{AgentState, PaneKey, Until};

use crate::convert;
use crate::proto::{self, Response, response};
use crate::session::{self, DaemonHealth, PaneAgent};

/// Something a watch may have to say.
#[derive(Debug, Clone)]
pub(crate) enum Seen {
    /// A pane's state as the window and daemon each have it.
    State(Box<PaneAgent>),
    /// A pane is gone.
    Closed(PaneKey),
    /// How much of a daemon's truth the window has. Said again on every attempt to reconnect and
    /// twice on the way back, so it is news only when the daemon starts or stops answering.
    Health(DaemonHealth),
    /// The window published, or was resized: something about the arrangement may have moved.
    Layout,
}

#[derive(Debug)]
struct Watcher {
    id: u64,
    changes: Sender<Seen>,
}

/// Every watch that is open, and how to reach it.
static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// What the lock above is called when it is reported recovered.
const WHAT: &str = "watchers";

/// Hands a change to every open watch.
///
/// A watch whose caller has gone is dropped here if it has not already dropped itself. Sending on
/// an unbounded channel never blocks, so a slow caller costs its own watch memory rather than
/// holding up the window that is publishing.
pub(crate) fn publish(seen: &Seen) {
    poison::lock(&WATCHERS, WHAT).retain(|watcher| watcher.changes.send(seen.clone()).is_ok());
}

/// Ends every watch, for a session being reset.
///
/// Each one hears its channel close and hangs up on its caller, which is what a caller of a
/// window that quit hears too.
pub(crate) fn forget_everyone() {
    poison::lock(&WATCHERS, WHAT).clear();
}

/// How many watches are open, for a test proving a caller that hangs up is let go.
pub(crate) fn count() -> usize {
    poison::lock(&WATCHERS, WHAT).len()
}

/// What a watch has to hand its caller next.
#[derive(Debug)]
pub(crate) enum Next {
    /// Send this, and keep watching.
    Answer(Response),
    /// Send this, and hang up: it is what the watch was waiting for, or why it never will be.
    Last(Response),
    /// Nothing happened for a while. Worth checking whether the caller is still there.
    Quiet,
    /// The window is going away, or this watch already sent its last answer.
    Over,
}

/// One caller's watch.
#[derive(Debug)]
pub(crate) struct Watch {
    id: u64,
    changes: Receiver<Seen>,
    /// The panes named, or `None` for every pane including ones that appear later.
    panes: Option<BTreeSet<PaneKey>>,
    until: Until,
    /// Whether the caller asked to hear [`Seen::Layout`].
    layout: bool,
    /// What was last sent about each pane, so a change heard twice is sent once.
    sent: BTreeMap<PaneKey, Said>,
    /// What was last sent about each daemon. One missing is connected, so a watch on a window
    /// whose daemons are all answering says nothing about daemons at all.
    health: BTreeMap<DaemonId, Health>,
    ready: VecDeque<Next>,
    ended: bool,
}

/// Starts a watch on `panes`, or on every pane, that ends when one meets `until`.
///
/// The names are already resolved: a pane nobody holds is refused before this is called.
pub(crate) fn start(panes: Option<BTreeSet<PaneKey>>, until: Until, layout: bool) -> Watch {
    let (sender, changes) = mpsc::channel();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    poison::lock(&WATCHERS, WHAT).push(Watcher { id, changes: sender });

    let mut watch = Watch {
        id,
        changes,
        panes,
        until,
        layout,
        sent: BTreeMap::new(),
        health: BTreeMap::new(),
        ready: VecDeque::new(),
        ended: false,
    };
    watch.begin(session::daemon_health(), session::agents());
    watch
}

impl Watch {
    /// The first picture: every followed daemon that is not answering, then every watched pane as
    /// it stands.
    ///
    /// Daemons first, because a state read off a stale mirror is a guess and a caller should know
    /// that before it reads one. A wait on a pane whose daemon is already gone ends there.
    ///
    /// A watch with nothing to wait for says all of it. A watch waiting for a state says only the
    /// panes already there, and ends at once if there are any - a condition that already holds
    /// is not waited past.
    fn begin(&mut self, daemons: Vec<DaemonHealth>, now: Vec<PaneAgent>) {
        for heard in daemons {
            match self.daemon(&heard) {
                Some(last @ Next::Last(_)) => {
                    self.ready.push_back(last);
                    return;
                }
                Some(next) => self.ready.push_back(next),
                None => {}
            }
        }

        let watched: Vec<PaneAgent> =
            now.into_iter().filter(|agent| self.watches(&agent.pane)).collect();
        for agent in &watched {
            self.sent.insert(agent.pane.clone(), watch_key(agent));
        }

        if self.until.is_wait() {
            let arrived: Vec<&PaneAgent> =
                watched.iter().filter(|agent| self.arrived(agent)).collect();
            if !arrived.is_empty() {
                for agent in arrived {
                    self.ready.push_back(Next::Answer(state_answer(agent, false)));
                }
                self.ready.push_back(Next::Last(Response::ok()));
                return;
            }
            if let Some(stranded) = watched.iter().find_map(|agent| self.stranded(agent)) {
                self.ready.push_back(stranded);
                return;
            }
        } else {
            for agent in &watched {
                self.ready.push_back(Next::Answer(state_answer(agent, true)));
            }
        }

        // A named pane that closed between being resolved and this picture being taken.
        let missing: Vec<PaneKey> = self
            .panes
            .iter()
            .flatten()
            .filter(|pane| !self.sent.contains_key(*pane))
            .cloned()
            .collect();
        for pane in missing {
            if let Some(next) = self.closed(&pane) {
                self.ready.push_back(next);
            }
        }
    }

    /// The next thing to send, waiting up to `quiet` for one.
    pub(crate) fn next(&mut self, quiet: Duration) -> Next {
        if let Some(next) = self.ready.pop_front() {
            return self.handed(next);
        }
        if self.ended {
            return Next::Over;
        }
        let heard = match self.changes.recv_timeout(quiet) {
            Ok(Seen::State(agent)) => self.state(&agent),
            Ok(Seen::Closed(pane)) => self.closed(&pane),
            Ok(Seen::Health(heard)) => self.daemon(&heard),
            Ok(Seen::Layout) => self.layout.then_some(Next::Answer(Response {
                payload: Some(response::Payload::LayoutMoved(proto::LayoutMoved {})),
            })),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Next::Over,
        };
        // A change that is not this watch's is as good a moment as a silence to check on the
        // caller.
        heard.map_or(Next::Quiet, |next| self.handed(next))
    }

    /// Notes a last answer on its way out, so nothing is sent after it.
    fn handed(&mut self, next: Next) -> Next {
        if matches!(next, Next::Last(_)) {
            self.ended = true;
            self.ready.clear();
        }
        next
    }

    fn state(&mut self, agent: &PaneAgent) -> Option<Next> {
        if !self.watches(&agent.pane) {
            return None;
        }
        let now = watch_key(agent);
        let again = self.sent.get(&agent.pane) == Some(&now);
        self.sent.insert(agent.pane.clone(), now);
        if !self.until.is_wait() {
            return (!again).then(|| Next::Answer(state_answer(agent, true)));
        }
        // Not deduplicated: a wait on context is met by a report that changes the agent's facts
        // and leaves its state where it was.
        if !self.arrived(agent) {
            return self.stranded(agent);
        }
        self.ready.push_back(Next::Last(Response::ok()));
        Some(Next::Answer(state_answer(agent, false)))
    }

    fn closed(&mut self, pane: &PaneKey) -> Option<Next> {
        let named = self.panes.as_ref().is_some_and(|panes| panes.contains(pane));
        let was_sent = self.sent.remove(pane).is_some();
        if !self.until.is_wait() {
            return (named || was_sent).then(|| {
                Next::Answer(Response {
                    payload: Some(response::Payload::PaneClosed(proto::PaneClosed {
                        daemon_id: pane.daemon.to_string(),
                        pane_id: pane.pane.to_string(),
                    })),
                })
            });
        }
        // Waiting on every pane, one closing is one fewer that could get there, and not a reason
        // to stop. Waiting on this one, it never will.
        named.then(|| {
            Next::Last(Response::failure(format!(
                "pane {} closed before it was {}, so there is nothing left to wait for. Whatever \
                 was running in it ended, or somebody closed it; `zeno window` lists what the \
                 window still holds.",
                pane.pane,
                self.until.spelled()
            )))
        })
    }

    fn daemon(&mut self, heard: &DaemonHealth) -> Option<Next> {
        if !self.follows(&heard.daemon) {
            return None;
        }
        let before =
            self.health.insert(heard.daemon.clone(), heard.health).unwrap_or(Health::Connected);
        // Stale and disconnected are one fact to a caller, that the daemon is not answering, and
        // the two can disagree about which word it is: a daemon that dies before its subscription
        // takes its own first snapshot leaves the mirror saying disconnected while the window
        // announces stale. So only crossing between answering and not is news.
        if (before == Health::Connected) == (heard.health == Health::Connected) {
            return None;
        }
        if !self.until.is_wait() {
            return Some(Next::Answer(Response {
                payload: Some(response::Payload::BackendHealth(convert::backend_health(heard))),
            }));
        }
        // Waiting on every pane, one daemon going quiet is fewer panes that could get there, the
        // way one pane closing is. Waiting on its panes, nothing about them can arrive.
        let waited_on: Vec<String> = self
            .panes
            .iter()
            .flatten()
            .filter(|pane| pane.daemon == heard.daemon)
            .map(|pane| pane.pane.to_string())
            .collect();
        if heard.health == Health::Connected || waited_on.is_empty() {
            return None;
        }
        let why =
            if heard.detail.is_empty() { String::new() } else { format!(" ({})", heard.detail) };
        let (panes, are) = match waited_on.as_slice() {
            [one] => (format!("pane {one}"), "is"),
            many => (format!("panes {}", many.join(", ")), "are"),
        };
        Some(Next::Last(Response::unanswered(format!(
            "daemon {daemon} stopped answering{why}, and nothing about its panes reaches the window \
             until it is back, so whether {panes} {are} {until} cannot be known. Waiting changed \
             nothing, so waiting again is harmless once `zeno window` shows {daemon} connected.",
            daemon = heard.daemon,
            until = self.until.spelled(),
        ))))
    }

    /// Whether this watch hears about a daemon: one holding a pane it names, or every daemon when
    /// it names none.
    fn follows(&self, daemon: &DaemonId) -> bool {
        self.panes.as_ref().is_none_or(|panes| panes.iter().any(|pane| pane.daemon == *daemon))
    }

    fn watches(&self, pane: &PaneKey) -> bool {
        self.panes.as_ref().is_none_or(|panes| panes.contains(pane))
    }

    fn arrived(&self, agent: &PaneAgent) -> bool {
        let displayed =
            (!agent.has_agent).then(|| agent.program_status.displayed_state()).flatten();
        self.until.met_displayed(
            agent.watch_state,
            displayed,
            agent.facts.context_used,
            agent.compaction,
        )
    }

    /// The refusal ending a wait on a pane that went stuck, which gets nowhere until its program
    /// reads again. Only a pane the wait names: waiting on every pane, one stuck is one fewer
    /// that could get there, as one closing is.
    fn stranded(&self, agent: &PaneAgent) -> Option<Next> {
        let named = self.panes.as_ref().is_some_and(|panes| panes.contains(&agent.pane));
        if !named || !self.until.stranded(agent.watch_state) {
            return None;
        }
        let program =
            agent.unread_input.as_ref().map(|unread| (unread.program.as_str(), unread.bytes));
        let why = self.until.stranded_because(agent.pane.pane.as_str(), program);
        Some(Next::Last(Response::failure(why)))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let id = self.id;
        poison::lock(&WATCHERS, WHAT).retain(|watcher| watcher.id != id);
    }
}

/// The state, since when, what covers the prompt, and what the pane's type asks.
type Said = (String, i64, Option<String>, Option<String>);

fn watch_key(agent: &PaneAgent) -> Said {
    let asks = agent.asks.as_ref().map(|asks| asks.asks.said());
    if !agent.has_agent
        && agent.watch_state != AgentState::Unreachable
        && let Some(program) = agent.program_status.displayed()
    {
        return (
            program.state.to_string(),
            i64::try_from(program.since_ms).unwrap_or(i64::MAX),
            agent.prompt_covered_by.clone(),
            asks,
        );
    }
    let state = agent.watch_state.as_str().to_string();
    (state, agent.since_ms, agent.prompt_covered_by.clone(), asks)
}

/// A pane's state, with its label when `labelled`: a watch is read by a person as often as by a
/// script, and a wait prints the pane that got there and nothing else.
///
/// On a pane running no recognized agent, a watch or wait follows the active OSC 7501 display
/// record, so its reported `state` and `state_since_ms` reflect that record rather than detector
/// `unknown`.
fn state_answer(agent: &PaneAgent, labelled: bool) -> Response {
    let mut state = convert::pane_state(agent);
    if !agent.has_agent
        && agent.watch_state != AgentState::Unreachable
        && let Some(program) = agent.program_status.displayed()
    {
        state.state = program.state.to_string();
        state.state_since_ms = i64::try_from(program.since_ms).unwrap_or(i64::MAX);
    } else {
        state.state = agent.watch_state.as_str().to_string();
    }
    if labelled {
        state.label =
            session::describe_pane(&agent.pane).map(|(label, _)| label).unwrap_or_default();
    }
    Response { payload: Some(response::Payload::PaneState(state)) }
}
