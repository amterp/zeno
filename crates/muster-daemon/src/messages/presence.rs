//! Who is there, for the message service: an agent in a pane as this daemon's detection reads
//! the pane, and anyone else by whether their inbox still answers (MIP-4, section 7).
//!
//! The panes are read once per request, with the session held and then let go, before the
//! message service's own lock is taken: the two locks are never held together.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use muster_adapters::inbox;
use muster_daemon_proto as proto;
use muster_detect::Agent;
use muster_msg::{Activity, Participant, Presence, Ringable};

use crate::compaction::Step;
use crate::pane::PaneIo;
use crate::session::{Session, Shared};

/// A pane with an agent in it, as it was when it was read.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    /// Its agent's state, or nothing when detection has not settled on one.
    pub(crate) activity: Option<Activity>,
    /// Its agent, as detection names it.
    pub(crate) agent: String,
    /// Whether its agent's manifest can read its prompt, without which it is never rung.
    pub(crate) rings: bool,
    /// Whether its agent's harness says which prompts it accepted, without which a wake never
    /// carries a message's text.
    pub(crate) confirms_prompts: bool,
    /// The pane's name, still to be given to its agent's session, and the line its manifest
    /// says to type for it.
    pub(crate) rename: Option<Rename>,
    /// The line its manifest says compacts its agent, or the prompt owed once that has run, still
    /// to be typed.
    pub(crate) compact: Option<Step>,
    /// A line a plugin asked to have typed once its prompt is ready, still to be typed.
    pub(crate) ready: Option<crate::ready_line::Step>,
    /// The id its agent reported for its session, when its manifest names a command that wakes
    /// the session by it (`super::command`).
    pub(crate) session: Option<String>,
    /// The pane's program, when it has stopped reading its input, and what it left unread.
    pub(crate) stopped: Option<(String, u32)>,
    /// What the wait its agent declared was on, when that ran out and it has not worked since.
    pub(crate) ran_out: Option<String>,
    pub(crate) waiting: Option<super::makers::Waiting>,
    pub(crate) maker_told: Option<super::makers::Need>,
    /// Whether the pane was made quiet, which promises no notice of it.
    pub(crate) quiet: bool,
    /// When its agent started reading blocked, while it does: a dialog a key left unchanged
    /// keeps the time it first drew at.
    pub(crate) blocked_since_ms: Option<u64>,
    pub(crate) state_since_ms: Option<u64>,
    pub(crate) idle_since_ms: Option<u64>,
    pub(crate) io: Arc<PaneIo>,
}

/// A pane's name to be typed into its agent's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rename {
    pub(crate) name: String,
    pub(crate) line: String,
}

impl Seen {
    /// When anything was last typed or sent into the pane.
    pub(crate) fn input_at(&self) -> Option<Instant> {
        self.io.input_at()
    }

    /// When the pane's program last drew anything.
    pub(crate) fn drawn_at(&self) -> Option<Instant> {
        self.io.drawn_at()
    }
}

/// How long after a pane is made, or its agent's resume typed by a restart, an agent is still
/// expected in it: `muster pane new --run claude` and then a post to it come before detection
/// has found the agent (MIP-4, section 14). A pane that has had no agent for longer has none
/// coming.
const AGENT_TO_COME: Duration = Duration::from_secs(30);

/// A debug build's [`AGENT_TO_COME`] in milliseconds, when set, so a test need not wait for it.
const AGENT_TO_COME_SAID: &str = "MUSTER_DAEMON_AGENT_TO_COME_MS";

pub(crate) fn agent_to_come() -> Duration {
    if cfg!(debug_assertions)
        && let Ok(said) = std::env::var(AGENT_TO_COME_SAID)
        && let Ok(millis) = said.trim().parse::<u64>()
    {
        return Duration::from_millis(millis);
    }
    AGENT_TO_COME
}

/// Every pane with an agent in it, by name, and the names of the rest, each with whether an
/// agent may still be coming to it.
#[derive(Debug, Default)]
pub(crate) struct Panes {
    agents: HashMap<String, Seen>,
    open: HashMap<String, bool>,
    /// Each open pane's callsign, by the pane.
    callsigns: HashMap<String, String>,
    /// The name somebody gave each open pane that has one, by the pane.
    given: HashMap<String, String>,
    /// The names each open pane was given before its present one, by the pane.
    former: HashMap<String, Vec<String>>,
    /// What each open pane with a title shows in its title bar, by its name.
    titles: HashMap<String, String>,
    /// Whether a window is attending, which wakes the human.
    attended: bool,
    /// Whether a restore is still bringing panes back: a pane not open yet may be one of them,
    /// with its agent resuming in it.
    restoring: bool,
    /// The pane each pane a zoom hides is behind, by the hidden pane.
    zoomed: HashMap<String, String>,
    /// The pane each helper was made by, by the helper (MIP-7), while that has not closed: the
    /// maker may be on another machine.
    makers: HashMap<String, String>,
    /// The helpers whose maker has closed and that nobody has taken over, which close once idle.
    closing: HashMap<String, String>,
}

/// The declared waits the maker watch tells of once they run long, by pane: every wait but a
/// limited one that nothing but its limit ends.
fn long_waits(session: &Session) -> HashMap<String, super::makers::Waiting> {
    session
        .declared_waits()
        .into_iter()
        .filter(|wait| {
            !wait.limited
                || wait.carried
                || wait.until_exits.is_some()
                || wait.until_message_from.is_some()
        })
        .filter_map(|wait| {
            Some((
                wait.pane,
                super::makers::Waiting {
                    reason: wait.waiting,
                    since_ms: wait.started_ms?,
                    noticed: wait.noticed,
                },
            ))
        })
        .collect()
}

impl Panes {
    pub(super) fn attending(attended: bool) -> Panes {
        Panes { attended, ..Panes::default() }
    }

    pub(crate) fn of(shared: &Shared) -> Panes {
        // Until the manifests load, nothing can say whether an agent's prompt is readable, so no
        // agent is found yet and one may still come to any pane.
        let manifests = shared.detecting.manifests();
        let loaded = manifests.is_some();
        let agent_to_come = agent_to_come();
        let session = shared.lock();
        let waits = long_waits(&session);
        let naming = session.names_sessions();
        let read = session.each_pane(|pane| {
            let record = &pane.record;
            let terminal = pane.body.terminal();
            // An agent being restarted is one to come: the pane refuses what would be typed for
            // it, and what waits for it is for the agent resuming in its place.
            let restarting =
                terminal.is_some_and(|terminal| terminal.io.discards().is_restarting());
            let seen = terminal
                .filter(|terminal| loaded && !terminal.io.is_closed() && !restarting)
                .zip(record.agent.as_ref())
                .map(|(terminal, agent)| {
                    let found = Agent::new(agent);
                    let rename =
                        terminal.session_name.wanted().filter(|_| naming).and_then(|name| {
                            let line = manifests.as_ref()?.session_rename(&found, name)?;
                            Some(Rename { name: name.to_string(), line })
                        });
                    let session = terminal.session_id.clone().filter(|id| {
                        manifests.as_ref().is_some_and(|manifests| {
                            manifests.session_wake(&found, id, "").is_some()
                        })
                    });
                    Seen {
                        activity: activity(record),
                        rings: manifests
                            .as_ref()
                            .is_some_and(|manifests| manifests.reads_prompt(&found)),
                        confirms_prompts: terminal.confirms_prompts,
                        rename,
                        compact: terminal.compaction.wanted(),
                        ready: terminal.ready.step(),
                        session,
                        stopped: record
                            .unread_input
                            .as_ref()
                            .map(|unread| (unread.program.clone(), unread.bytes)),
                        ran_out: terminal.ran_out.clone(),
                        quiet: record.quiet,
                        blocked_since_ms: record
                            .state_since_ms
                            .filter(|_| record.agent_state() == proto::AgentState::Blocked),
                        state_since_ms: record.state_since_ms,
                        idle_since_ms: record.idle_since_ms,
                        waiting: waits.get(&record.pane).cloned(),
                        maker_told: terminal.maker_told,
                        agent: agent.clone(),
                        io: terminal.io.clone(),
                    }
                });
            let given = record.label.as_deref().map(str::trim).filter(|given| !given.is_empty());
            let given = given.map(str::to_string);
            let callsign = record.callsign.clone().filter(|callsign| !callsign.is_empty());
            let title = Some(record.title.clone()).filter(|title| !title.trim().is_empty());
            let young = terminal.is_some_and(|terminal| {
                !loaded || restarting || terminal.io.since_agent_started() < agent_to_come
            });
            let maker = record.maker.clone().filter(|_| !record.maker_closed);
            let former = record.former_labels.clone();
            let closing = record.maker.clone().filter(|_| Session::closes_once_idle(pane));
            (record.pane.clone(), seen, young, given, callsign, title, maker, former, closing)
        });
        let mut panes = Panes {
            attended: session.attended(),
            restoring: session.restoring(),
            zoomed: session.zoomed_away().into_iter().collect(),
            ..Panes::default()
        };
        drop(session);
        for (pane, seen, young, given, callsign, title, maker, former, closing) in read {
            if let Some(maker) = closing {
                panes.closing.insert(pane.clone(), maker);
            }
            if let Some(maker) = maker {
                panes.makers.insert(pane.clone(), maker);
            }
            if let Some(seen) = seen {
                panes.agents.insert(pane.clone(), seen);
            }
            if let Some(given) = given {
                panes.given.insert(pane.clone(), given);
            }
            if let Some(callsign) = callsign {
                panes.callsigns.insert(pane.clone(), callsign);
            }
            if let Some(title) = title {
                panes.titles.insert(pane.clone(), title);
            }
            if !former.is_empty() {
                panes.former.insert(pane.clone(), former);
            }
            panes.open.insert(pane, young);
        }
        panes
    }

    pub(crate) fn get(&self, pane: &str) -> Option<&Seen> {
        self.agents.get(pane)
    }

    /// Every pane with an agent in it.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Seen)> {
        self.agents.iter()
    }

    /// Whether the pane is open, agent or not.
    /// Every pane open here, agent or none.
    pub(crate) fn open(&self) -> impl Iterator<Item = &String> {
        self.open.keys()
    }

    pub(crate) fn exists(&self, pane: &str) -> bool {
        self.open.contains_key(pane)
    }

    /// Every helper open here whose maker has not closed, with the pane that made it.
    pub(crate) fn makers(&self) -> impl Iterator<Item = (&String, &String)> {
        self.makers.iter()
    }

    /// Every helper open here that closes once idle, with whether it is at rest now: its agent
    /// idle and reading its input, or no agent in it and none still expected.
    pub(crate) fn closing(&self) -> impl Iterator<Item = (&String, bool)> {
        self.closing.keys().map(|pane| {
            let at_rest = match self.agents.get(pane) {
                Some(seen) => seen.activity == Some(Activity::Idle) && seen.stopped.is_none(),
                None => self.open.get(pane) == Some(&false),
            };
            (pane, at_rest && !self.restoring)
        })
    }

    pub(super) fn orphaned_maker(&self, pane: &str) -> Option<&str> {
        self.closing.get(pane).map(String::as_str)
    }

    /// The pane that made `pane`, when it is a helper open here whose maker has not closed.
    pub(crate) fn maker_of(&self, pane: &str) -> Option<&str> {
        self.makers.get(pane).map(String::as_str)
    }

    /// The pane `pane`'s tab is zoomed on, when the zoom hides `pane`.
    pub(crate) fn zoomed_on(&self, pane: &str) -> Option<&str> {
        self.zoomed.get(pane).map(String::as_str)
    }
}

fn activity(record: &proto::Pane) -> Option<Activity> {
    // Whatever detection read: the screen shows what it showed before the program stopped.
    if record.unread_input.is_some() {
        return Some(Activity::Stuck);
    }
    let waiting = record.facts.as_ref().is_some_and(|facts| facts.waiting.is_some());
    match record.agent_state() {
        proto::AgentState::Working => Some(Activity::Working),
        proto::AgentState::Blocked => Some(Activity::Blocked),
        proto::AgentState::Idle if waiting => Some(Activity::Waiting),
        proto::AgentState::Idle => Some(Activity::Idle),
        proto::AgentState::Unknown => None,
    }
}

impl Presence for Panes {
    fn attended(&self) -> bool {
        self.attended
    }

    /// An agent in a pane is there while its pane has an agent in it, whatever its inbox says:
    /// the session in it exits with it. Anyone else is there while its inbox answers.
    fn alive(&self, participant: &Participant) -> bool {
        match &participant.pane {
            Some(pane) => self.agents.contains_key(pane),
            None => participant
                .inbox
                .as_ref()
                .is_some_and(|inbox| inbox::alive(&inbox.socket, inbox.inode)),
        }
    }

    fn activity(&self, participant: &Participant) -> Option<Activity> {
        participant.pane.as_ref().and_then(|pane| self.agents.get(pane)?.activity)
    }

    fn agent_in(&self, pane: &str) -> bool {
        self.agents.contains_key(pane)
    }

    fn has_pane(&self, pane: &str) -> bool {
        self.open.contains_key(pane)
    }

    fn name_of(&self, pane: &str) -> Option<String> {
        self.callsigns.get(pane).cloned()
    }

    /// A callsign first, since the daemon gives no two live panes one; then a given name, only
    /// when one pane has it.
    fn pane_named(&self, name: &str) -> Option<String> {
        let only = |held: &HashMap<String, String>| {
            let mut called = held.iter().filter(|(_, called)| *called == name);
            match (called.next(), called.next()) {
                (Some((pane, _)), None) => Some(pane.clone()),
                _ => None,
            }
        };
        only(&self.callsigns).or_else(|| only(&self.given))
    }

    fn panes_named(&self, name: &str) -> Vec<String> {
        let mut named: Vec<String> = self
            .given
            .iter()
            .filter(|(_, given)| *given == name)
            .map(|(pane, _)| pane.clone())
            .collect();
        named.sort();
        named
    }

    fn given_name(&self, pane: &str) -> Option<String> {
        self.given.get(pane).cloned()
    }

    fn panes_once_named(&self, name: &str) -> Vec<String> {
        let mut once: Vec<String> = self
            .former
            .iter()
            .filter(|(_, former)| former.iter().any(|former| former == name))
            .map(|(pane, _)| pane.clone())
            .collect();
        once.sort();
        once
    }

    fn titles(&self) -> Vec<(String, String)> {
        self.titles.iter().map(|(pane, title)| (pane.clone(), title.clone())).collect()
    }

    fn doorbell(&self, pane: &str) -> Ringable {
        match (self.agents.get(pane), self.open.get(pane)) {
            (Some(seen), _) if seen.rings || seen.session.is_some() => Ringable::Rings,
            (Some(_), _) => Ringable::NoPrompt,
            (None, Some(true)) => Ringable::AgentToCome,
            (None, None) if self.restoring => Ringable::AgentToCome,
            (None, _) => Ringable::NoAgent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_participant_nothing_can_reach_is_not_alive() {
        let participant = Participant {
            name: "critic".to_string(),
            inbox: None,
            pane: None,
            called: None,
            gone: false,
            cursors: std::collections::BTreeMap::default(),
            woken: std::collections::BTreeSet::default(),
            rewoken: std::collections::BTreeSet::default(),
            removed: std::collections::BTreeMap::default(),
            folds_owed: std::collections::BTreeMap::default(),
            closed: None,
        };
        assert!(!Panes::default().alive(&participant));
    }
}
