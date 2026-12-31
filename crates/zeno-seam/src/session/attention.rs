//! Agent state presentation, attention and asking tracking, seen-ness, window focus, daemon
//! health and reachability, helper quiet rules, and as-human messaging requests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use zeno_core::AgentState;
use zeno_core::attention::{
    Alert, Asker, Attend, GroupKey, HumanNotice, Note, Noticed, Notifications,
};
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::diagnostics::{clock, log, poison};
use zeno_core::fields;
use zeno_core::helpers::{ParentHearing, quiet_in_effect};
use zeno_core::intent::Refusal;
use zeno_core::message_groups::{self, MessageGroup};
use zeno_core::mirror::backend::{AgentFacts, PaneId, Progress};
use zeno_core::mirror::{Change, Health};
use zeno_core::telemetry::event::{ErrorCode, Subsystem};
use zeno_daemon_proto::msg_request::{Ack, Request as Asked};

use crate::proto::{
    AskingChanged, AttentionChanged, Event, GroupsChanged, MessageGroup as GroupMessage, event,
};
use crate::watch::{self, Seen};
use crate::{convert, ffi, watchdog};

use super::patience::patience;
use super::{
    ATTACHES, AttachedPane, SESSION, Session, WindowId, attaching, banners, conversation, publish,
    starting_again, take_what_nobody_holds, workspace_sync,
};

/// Takes the file's answer about which agent states are worth interrupting somebody for.
///
/// Held on `Attention` rather than beside the other settings, because it is not a value
/// anything reads back - it decides what joins the unread set, and the unread set is there.
///
/// Anything the new answer silences is taken down, which is what makes a mute mean quiet
/// rather than "no new ones". Nothing is raised the other way: see `Attention::notifying`.
pub(crate) fn set_notifications(notifications: Notifications) {
    let stale = {
        let mut session = poison::lock(&SESSION, "session");
        session.banners.notifying(notifications.allows(Alert::Message));
        session.attention.notifying(notifications)
    };
    banners::announce();
    for asker in &stale {
        match asker {
            Asker::Pane(pane) => announce_attention(pane, Attend::Withdrawn),
            Asker::Group(group) => announce_message(group, Attend::Withdrawn),
        }
    }
}

/// Tells the shell the human's groups on every daemon, if they changed since it was last told.
///
/// Settled and sent under one lock of its own, as [`PUBLISHING`] does for a view: daemon threads
/// and the handler's call this, and one that settled first and sent second would leave the shell
/// on the older list.
pub(super) fn announce_groups() {
    static TELLING: Mutex<()> = Mutex::new(());
    let _telling = poison::lock(&TELLING, "groups");
    let groups = {
        let mut session = poison::lock(&SESSION, "session");
        let held: Vec<(DaemonId, String, HumanNotice)> = session
            .backends
            .iter()
            .flat_map(|(daemon, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let notices = mirror.human_notices();
                notices
                    .map(|(group, notice)| (daemon.clone(), group.clone(), notice.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut groups = message_groups::listed(
            held.iter().map(|(daemon, group, notice)| (daemon, group, notice)),
        );
        for group in &mut groups {
            let key = GroupKey { daemon: group.daemon.clone(), group: group.group.clone() };
            group.set_members(
                session.partners.get(&key).and_then(|partner| partner.pane.clone()),
                session
                    .member_panes
                    .get(&key)
                    .into_iter()
                    .flat_map(|panes| panes.values())
                    .cloned(),
            );
        }
        if groups == session.groups_sent {
            return;
        }
        session.groups_sent.clone_from(&groups);
        groups
    };
    ffi::emit(&Event::new(event::Payload::GroupsChanged(GroupsChanged {
        groups: groups.into_iter().map(group_message).collect(),
    })));
}

pub(super) fn group_message(group: MessageGroup) -> GroupMessage {
    let pane_message = |pane: PaneKey| crate::proto::MessageGroupPane {
        daemon_id: pane.daemon.to_string(),
        pane_id: pane.pane.to_string(),
    };
    GroupMessage {
        daemon_id: group.daemon.to_string(),
        group: group.group,
        unread: group.unread,
        to_you: group.to_you,
        partner_pane: group.partner_pane.map(pane_message),
        member_panes: group.member_panes.into_iter().map(pane_message).collect(),
    }
}

impl Session {
    /// What one daemon's mirror says a pane asks attention for: what its agent is doing, or
    /// blocked while its type asks the person.
    ///
    /// Scoped to the daemon the key names rather than searched, like every other lookup here.
    fn agent_state(&self, pane: &PaneKey) -> Option<AgentState> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let record = mirror.pane(&pane.pane)?;
        Some(if record.asks.is_some() { AgentState::Blocked } else { record.state() })
    }

    /// When its daemon says the pane entered the state [`Session::agent_state`] reads.
    fn state_since(&self, pane: &PaneKey) -> Option<u64> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let record = mirror.pane(&pane.pane)?;
        record.asks.as_ref().map(|asks| asks.since_ms).or(record.state_since_ms)
    }

    /// One pane's agent as this window paints it, if its daemon holds the pane. A pane with no
    /// terminal has a state only while its type asks, or when that `has_changed`.
    fn agent(&self, key: &PaneKey, has_changed: bool) -> Option<PaneAgent> {
        let mirror = poison::lock(&self.backends.get(&key.daemon)?.mirror, "mirror");
        mirror
            .pane(&key.pane)
            .filter(|pane| has_changed || pane.has_terminal() || pane.asks.is_some())
            .map(|pane| self.presented(key, pane, mirror.progress(&pane.id)))
    }

    /// The program a pane's daemon says has stopped reading its input, if one has.
    pub(super) fn not_reading(&self, pane: &PaneKey) -> Option<zeno_core::painting::Reader> {
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let record = mirror.pane(&pane.pane)?;
        let unread = record.unread_input.as_ref()?;
        Some(zeno_core::painting::Reader {
            program: unread.program.clone(),
            pid: unread.pid,
            bytes: unread.bytes,
            resumes: record.resume.is_some(),
        })
    }

    /// Whether the person is told nothing about a pane: its daemon says it is quiet, and, for a
    /// helper, its parent can be reached to hear from it instead. A helper whose parent's machine
    /// is not answering asks the person as if it were not quiet (MIP-7, section 4; Fencil:
    /// helper-notices-to-parent-and-escalation).
    fn quiet(&self, pane: &PaneKey) -> bool {
        let Some(backend) = self.backends.get(&pane.daemon) else { return false };
        let (quiet, parent) = {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let Some(record) = mirror.pane(&pane.pane) else { return false };
            (record.quiet, record.parent.clone().filter(|_| !record.parent_closed))
        };
        let parent = match parent {
            None => ParentHearing::None,
            Some(parent) if self.out_of_reach(&parent) || self.agentless(&parent) => {
                ParentHearing::CannotHear
            }
            Some(_) => ParentHearing::Hears,
        };
        quiet_in_effect(quiet, parent)
    }

    /// Whether a pane this window can see holds no agent, so nothing there hears what its
    /// helpers need. A pane in no mirror may hold one.
    fn agentless(&self, pane: &PaneId) -> bool {
        self.backends.values().any(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror
                .pane(pane)
                .is_some_and(|record| record.agent.as_deref().is_none_or(str::is_empty))
        })
    }

    /// Whether a pane is on a machine that is not answering: one that holds it, or, when none this
    /// window can see does, any machine that cannot say all it holds, since it may be there.
    fn out_of_reach(&self, pane: &PaneId) -> bool {
        let holder = self
            .backends
            .iter()
            .find(|(_, backend)| poison::lock(&backend.mirror, "mirror").pane(pane).is_some());
        match holder {
            Some((daemon, _)) => self.unreachable_since.contains_key(daemon),
            None => {
                !self.unreachable_since.is_empty()
                    || !self.attaching().is_empty()
                    || self.mirrors().values().any(|held| !held.is_complete())
            }
        }
    }

    /// Every helper on any machine whose parent is one `made_by` picks out.
    fn helpers(&self, made_by: impl Fn(&PaneId) -> bool) -> Vec<PaneKey> {
        let mut helpers = Vec::new();
        for (daemon, backend) in &self.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            helpers.extend(
                mirror
                    .panes()
                    .filter(|pane| pane.parent.as_ref().is_some_and(&made_by))
                    .map(|pane| PaneKey::new(daemon, &pane.id)),
            );
        }
        helpers
    }

    /// Whether a pane's daemon says its agent finished and nobody has seen it since.
    fn finished_unseen(&self, pane: &PaneKey) -> bool {
        self.backends.get(&pane.daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(&pane.pane).is_some_and(|record| record.finished_unseen)
        })
    }

    /// The attached panes to tell they gained or lost focus, held so that telling them can wait
    /// until this lock is let go. A pane no longer attached has nobody left to tell.
    pub(super) fn focus_reports(
        &self,
        told: Vec<(PaneKey, bool)>,
    ) -> Vec<(Arc<AttachedPane>, bool)> {
        told.into_iter()
            .filter_map(|(pane, focused)| {
                Some((Arc::clone(self.panes.get(&pane.daemon)?.get(&pane.pane)?), focused))
            })
            .collect()
    }

    /// Hands attention a pane's record as its daemon now has it, and tells the daemon when the
    /// pane finished in front of somebody.
    fn observe(&mut self, pane: &PaneKey) -> Option<Attend> {
        let state = self.agent_state(pane)?;
        let since_ms = self.state_since(pane);
        let observed = self.attention.observed(pane, state, self.finished_unseen(pane), since_ms);
        if observed.reported {
            self.report_seen(std::slice::from_ref(pane));
        }
        observed.attend
    }

    /// Tells each daemon which of its finished panes this window has just shown somebody, so
    /// that it clears them for every window (`zeno_core::attention`).
    ///
    /// Queued to each connection's writer rather than waited on, so it is safe under the
    /// session's lock. One that finds its daemon disconnected is not held: the window reports
    /// what it is showing again when the daemon comes back.
    pub(super) fn report_seen(&self, panes: &[PaneKey]) {
        let mut by_daemon: BTreeMap<&DaemonId, Vec<PaneId>> = BTreeMap::new();
        for pane in panes {
            by_daemon.entry(&pane.daemon).or_default().push(pane.pane.clone());
        }
        for (daemon, panes) in by_daemon {
            let keys: Vec<PaneKey> = panes.iter().map(|pane| PaneKey::new(daemon, pane)).collect();
            let sent = self
                .backends
                .get(daemon)
                .is_some_and(|backend| backend.follower.seen(&panes, move || seen_refused(&keys)));
            log::info(
                "attention.seen",
                fields! {
                    "daemon" => daemon.to_string(),
                    "panes" => panes.iter().map(PaneId::as_str).collect::<Vec<&str>>().join(","),
                    "sent" => sent,
                },
            );
        }
    }

    /// Tells the group's daemon the human has read it as far as they have had on screen, `through`,
    /// and says whether that is all that waits there. Queued rather than waited on, so it is
    /// safe under the session's lock, like [`Session::report_seen`]; one that finds its daemon
    /// disconnected is not held, since what waits is said again when it comes back.
    fn read_through(&self, group: &GroupKey, waiting: &HumanNotice, through: u64) -> bool {
        if through < waiting.first {
            return false;
        }
        let ack = Ack { group: group.group.clone(), through, ..Default::default() };
        let sent = self
            .backends
            .get(&group.daemon)
            .is_some_and(|backend| backend.follower.as_human(Asked::Ack(ack)).is_some());
        log::info(
            "attention.message.read",
            fields! {
                "daemon" => group.daemon.to_string(),
                "group" => group.group.clone(),
                "through" => through,
                "sent" => sent,
            },
        );
        through >= waiting.last
    }

    /// One pane's agent as this window paints it, from what its daemon said: `waiting` for an
    /// idle agent waiting on its own work, and `done` laid over a finish nobody has seen.
    ///
    /// And `unreachable` over all of it while its daemon does not answer, with what it would
    /// otherwise read kept as `last_state`: a guess about the present is labeled as one, so a
    /// rebooted devenv's agents do not go on reading `idle` and `blocked` for days.
    fn presented(
        &self,
        key: &PaneKey,
        pane: &zeno_core::mirror::Pane,
        progress: Option<Progress>,
    ) -> PaneAgent {
        let reachable = !self.unreachable_since.contains_key(&key.daemon);
        let agents_own = self.attention.presented(key, pane.presented_state());
        let asks = pane.asks.as_ref().filter(|_| reachable);
        let activity = if asks.is_some() { AgentState::Blocked } else { pane.presented_state() };
        let state = if asks.is_some() { AgentState::Blocked } else { agents_own };
        let since_ms = asks
            .map(|asks| asks.since_ms)
            .or(pane.state_since_ms)
            .map(|since| i64::try_from(since).unwrap_or(i64::MAX))
            .or_else(|| self.state_since.get(key).copied())
            .unwrap_or_default();
        let (state, since_ms, last_state) = match self.unreachable_since.get(&key.daemon) {
            Some(since) => (AgentState::Unreachable, *since, Some(state)),
            None => (state, since_ms, None),
        };
        let watch_state = if state == AgentState::Unreachable {
            state
        } else if pane.finished_unseen && matches!(activity, AgentState::Idle | AgentState::Unknown)
        {
            AgentState::Done
        } else {
            activity
        };
        let mut episodes = pane.episodes.clone();
        if state == AgentState::Unreachable {
            episodes.in_reach = Some(false);
            episodes.pending.clear();
            episodes.closes_after_turn = false;
            episodes.rest = None;
            episodes.block = None;
            episodes.wait = None;
        }
        PaneAgent {
            episodes,
            pane: key.clone(),
            has_agent: pane.agent.is_some(),
            state,
            watch_state,
            last_state,
            since_ms,
            state_source: if state == AgentState::Unreachable { "link" } else { pane.state_source },
            program_status: zeno_core::mirror::ProgramStatuses {
                display_id: pane.program_status.display_id.clone().filter(|_| asks.is_none()),
                ..pane.program_status.clone()
            },
            decorations: pane.decorations.clone(),
            reported: pane.reported,
            unreadable: pane.unreadable,
            prompt_covered_by: if state == AgentState::Unreachable {
                None
            } else {
                pane.prompt_covered_by.clone()
            },
            wake_held: pane.wake_held.clone().filter(|_| state != AgentState::Unreachable),
            facts: pane.facts.clone(),
            progress,
            rang: self.attention.has_rung(key),
            adapter: pane.adapter,
            asks: asks.map(|asks| Box::new(PaneAsks { asks: asks.clone(), agents_own })),
            unread_input: pane
                .unread_input
                .clone()
                .filter(|_| state != AgentState::Unreachable)
                .map(Box::new),
            session: pane
                .session
                .clone()
                .map(|id| Box::new(AgentSession { id, resume: pane.resume.clone() })),
            compaction: pane.compaction,
            thresholds: pane.thresholds.clone().map(Box::new),
            clearable: pane.clearable,
            markable_unread: pane.agent.is_some() && state == AgentState::Idle,
            idle_since_ms: (state == AgentState::Idle).then_some(pane.idle_since_ms).flatten(),
            last_input_at_ms: (state != AgentState::Unreachable)
                .then_some(pane.last_input_at_ms)
                .flatten(),
            context_generation: pane.context_generation,
        }
    }

    /// Every pane every followed daemon holds, as this window paints it, daemon by daemon.
    pub(super) fn agents(&self) -> Vec<PaneAgent> {
        let mut agents = Vec::new();
        for (id, backend) in &self.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            for pane in mirror.panes().filter(|pane| pane.has_terminal() || pane.asks.is_some()) {
                agents.push(self.presented(
                    &PaneKey::new(id, &pane.id),
                    pane,
                    mirror.progress(&pane.id),
                ));
            }
        }
        agents
    }

    /// What the roster calls `pane`, for an entry in the asking list: its callsign, if it has one,
    /// its label, and what it says it is doing. All empty when no followed daemon holds the pane.
    ///
    /// The subtitle is read only for a pane that is blocked: that is the one card that draws it, and
    /// a title that changed under a pane that is merely done would send the list again for nothing.
    fn names_of(&self, pane: &PaneKey, alert: Alert) -> (String, String, String) {
        let Some(backend) = self.backends.get(&pane.daemon) else { return Default::default() };
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(&pane.pane).map_or_else(Default::default, |held| {
            let label = zeno_core::roster::pane_label(held);
            let subtitle = (alert == Alert::Blocked)
                .then(|| zeno_core::roster::pane_subtitle(held, &label))
                .flatten()
                .unwrap_or_default();
            (
                held.callsign.clone().filter(|word| !word.is_empty()).unwrap_or_default(),
                label,
                subtitle,
            )
        })
    }

    pub(super) fn asking_entries(&self, agents: &[PaneAgent]) -> Vec<crate::proto::AskingEntry> {
        self.attention
            .asking()
            .into_iter()
            .map(|(asker, alert)| {
                let raised_at = self.attention.raised_at(&asker).unwrap_or_default();
                match asker {
                    Asker::Pane(pane) => {
                        let (callsign, label, subtitle) = self.names_of(&pane, alert);
                        crate::proto::AskingEntry {
                            daemon_id: pane.daemon.to_string(),
                            pane_id: pane.pane.to_string(),
                            callsign,
                            label,
                            subtitle,
                            alert: alert.as_str().to_string(),
                            since_ms: if alert == Alert::Notified {
                                raised_at
                            } else {
                                agents
                                    .iter()
                                    .find(|agent| agent.pane == pane)
                                    .map_or(0, |agent| agent.since_ms)
                            },
                            ..Default::default()
                        }
                    }
                    Asker::Group(group) => {
                        let preview = self
                            .attention
                            .human_notice(&group)
                            .and_then(|notice| {
                                self.asking_previews
                                    .get(&group)
                                    .filter(|(seq, _)| *seq == notice.last)
                            })
                            .map_or_else(String::new, |(_, text)| text.clone());
                        crate::proto::AskingEntry {
                            daemon_id: group.daemon.to_string(),
                            group: group.group,
                            alert: alert.as_str().to_string(),
                            since_ms: raised_at,
                            preview,
                            ..Default::default()
                        }
                    }
                }
            })
            .collect()
    }
}

/// What `focus_asking` goes to: the most urgent of what asks for somebody - a pane, or a group
/// where a message waits for the human - in whichever window it is. From a conversation with
/// messages still below what has been on screen, or a pane that asks and has the keyboard, it is
/// the next thing that asks.
pub(crate) fn most_urgent_asking() -> Option<Asker> {
    let session = poison::lock(&SESSION, "session");
    session.attention.next_asking(|asker| match asker {
        Asker::Group(group) => session.looking_at_conversation(group).is_some(),
        Asker::Pane(pane) => {
            session.attention.focused()
                && session.keyboard_key(session.front).as_ref() == Some(pane)
        }
    })
}

/// How long a daemon has to answer a request the window makes of its messaging as the human. A
/// delete of a group kept elsewhere waits on that machine as well.
const AS_HUMAN_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Asks `daemon`'s messaging something as the human, as their own shell would, and says what
/// came of it: refused in the daemon's own words, which name the command that gets past it.
pub(crate) fn ask_as_human(
    daemon: &DaemonId,
    request: zeno_daemon_proto::msg_request::Request,
) -> Result<(), Refusal> {
    answer_as_human(daemon, request).map(|_| ())
}

/// [`ask_as_human`], answered with what the daemon's messaging said: whom a post reached, the
/// entries a log holds.
pub(crate) fn answer_as_human(
    daemon: &DaemonId,
    request: zeno_daemon_proto::msg_request::Request,
) -> Result<zeno_daemon_proto::MsgAnswer, Refusal> {
    let doubt = doubt_when_unanswered(&request);
    let pending = send_as_human(daemon, request)?;
    // Waited on with the session let go: the daemon may be carrying it to another machine.
    let answer = pending.wait(patience(AS_HUMAN_PATIENCE)).map_err(|why| Refusal::Unanswered {
        detail: format!("{daemon} did not answer ({why}){doubt}"),
        made: None,
    })?;
    answered_as_human(answer)
}

/// What a person is told may have happened when `request` was never answered: nothing for one
/// that only reads.
fn doubt_when_unanswered(request: &Asked) -> &'static str {
    match request {
        Asked::Leave(_) | Asked::GroupDelete(_) => {
            "; it may still have done it, in which case the group leaves the window's list of \
             the human's groups"
        }
        // `post_as_human` looks for the post in the group's log and says what it found.
        Asked::Post(_)
        | Asked::Log(_)
        | Asked::Who(_)
        | Asked::Groups(_)
        | Asked::Wait(_)
        | Asked::Peer(_) => "",
        Asked::Join(_)
        | Asked::Read(_)
        | Asked::GroupNew(_)
        | Asked::GroupSet(_)
        | Asked::GroupMembers(_)
        | Asked::Pause(_)
        | Asked::Resume(_)
        | Asked::Ack(_) => "; it may still have done it",
    }
}

/// Sends `daemon`'s messaging a request as the human, for the caller to wait on.
fn send_as_human(
    daemon: &DaemonId,
    request: zeno_daemon_proto::msg_request::Request,
) -> Result<zeno_daemon_client::control::Pending, Refusal> {
    let pending = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(Refusal::Declined(format!(
                "this window is attached to no daemon called {daemon}, so nothing was asked of \
                 its messages. The group came from a list that daemon sent; it may have \
                 detached since."
            )));
        };
        backend.follower.as_human(request)
    };
    pending.ok_or_else(|| {
        Refusal::Declined(format!(
            "{daemon} is not connected, so nothing was sent; it is reconnecting on its own"
        ))
    })
}

/// What the daemon's messaging answered a request made as the human: its answer, or its refusal
/// in its own words, which name the command that gets past it.
///
/// A daemon that carried the request to the machine keeping the group and heard nothing back
/// refuses it as `unanswered`: it may have been done there. That is the same doubt as this
/// window hearing nothing from its own daemon, so it is answered the same way, and a post is
/// settled from the group's log rather than offered to be sent again.
pub(crate) fn answered_as_human(
    answer: zeno_daemon_proto::Answer,
) -> Result<zeno_daemon_proto::MsgAnswer, Refusal> {
    match answer.outcome() {
        zeno_daemon_proto::Outcome::Done | zeno_daemon_proto::Outcome::AlreadySo => {
            Ok(match answer.detail {
                Some(zeno_daemon_proto::answer::Detail::Msg(msg)) => msg,
                _ => zeno_daemon_proto::MsgAnswer::default(),
            })
        }
        _ => match answer.detail {
            Some(zeno_daemon_proto::answer::Detail::Msg(msg)) if msg.refusal == "unanswered" => {
                Err(Refusal::Unanswered { detail: answer.reason, made: None })
            }
            // The window holds a group the human is no longer in: deleted, or left from
            // somewhere else.
            Some(zeno_daemon_proto::answer::Detail::Msg(msg))
                if msg.refusal == "no_such_group" || msg.refusal == "not_a_member" =>
            {
                Err(Refusal::NotThere(answer.reason))
            }
            _ => Err(Refusal::Declined(answer.reason)),
        },
    }
}

/// One pane's agent, as this window paints it.
#[derive(Debug, Clone, PartialEq)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts about an agent, one each")]
pub(crate) struct PaneAgent {
    pub episodes: Box<zeno_core::mirror::backend::PaneEpisodes>,
    pub pane: PaneKey,
    pub has_agent: bool,
    pub state: AgentState,
    /// The daemon's published state for `since_ms`, with link loss applied.
    pub watch_state: AgentState,
    pub state_source: &'static str,
    pub program_status: zeno_core::mirror::ProgramStatuses,
    pub decorations: Vec<zeno_core::mirror::backend::PaneDecoration>,
    /// What it read before its daemon stopped answering, while `state` is `Unreachable`.
    pub last_state: Option<AgentState>,
    /// When the agent last changed state, in milliseconds since the epoch: as its daemon saw
    /// it, or as this window did when the daemon cannot say. Zero for a pane nothing has
    /// stamped, which a window only holds between a daemon describing a pane and that change
    /// reaching `report`.
    pub since_ms: i64,
    /// Whether the state is the agent's own report.
    pub reported: bool,
    /// Whether the daemon's rules have stopped reading this agent's screen.
    pub unreadable: bool,
    pub prompt_covered_by: Option<String>,
    /// Why a wake for its agent is held at its prompt, in words, while one is.
    pub wake_held: Option<String>,
    pub facts: AgentFacts,
    /// What a program in the pane says of its progress.
    pub progress: Option<Progress>,
    /// A bell in the pane has gone unseen.
    pub rang: bool,
    pub adapter: zeno_core::mirror::Adapter,
    /// What the pane's program has left unread, while it has stopped reading. Boxed because it
    /// is rare, and this travels by value to every watch.
    pub unread_input: Option<Box<zeno_core::mirror::UnreadInput>>,
    /// What the pane's type asks the person, which is why it reads blocked.
    pub asks: Option<Box<PaneAsks>>,
    /// The session the pane's agent reported, boxed for the same reason: most panes have none.
    pub session: Option<Box<AgentSession>>,
    /// What its daemon holds to type at the agent's next idle, empty prompt.
    pub compaction: zeno_core::mirror::PendingCompaction,
    /// The compaction thresholds applying to the pane, boxed as the session is.
    pub thresholds: Option<Box<zeno_core::compaction::Applied>>,
    /// Whether its agent can be cleared, by the manifests its daemon holds.
    pub clearable: bool,
    /// Whether it can be marked unread: an agent this window paints idle, which has finished
    /// and been seen, as its daemon holds it.
    pub markable_unread: bool,
    /// When the agent entered shown state idle (after waiting and done overlays), in ms since
    /// Unix epoch by its daemon's clock. None when not shown idle or unknown.
    pub idle_since_ms: Option<u64>,
    /// When the pane last accepted input, in ms since Unix epoch by its daemon's clock.
    pub last_input_at_ms: Option<u64>,
    pub context_generation: u64,
}

/// A question of a pane's type, and the state the pane would read without it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PaneAsks {
    pub asks: zeno_core::mirror::PaneAsks,
    pub agents_own: AgentState,
}

/// The session a pane's agent runs, as it reported it, and how its daemon resumes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentSession {
    pub id: String,
    pub resume: Option<zeno_core::mirror::Resume>,
}

/// How much of one daemon's truth the window has, as the shell and a watch are told it.
#[derive(Debug, Clone)]
pub(crate) struct DaemonHealth {
    pub daemon: DaemonId,
    pub health: Health,
    /// Why, when it is not connected.
    pub detail: String,
}

/// Every pane every followed daemon holds, as this window paints it.
///
/// The part of [`window`] a watch starts from, without building a view and a roster it would
/// throw away.
pub(crate) fn agents() -> Vec<PaneAgent> {
    poison::lock(&SESSION, "session").agents()
}

/// How much of each followed daemon's truth the window has, read off its mirror.
///
/// The mirror rather than the last health announced, because every change to a mirror's health
/// is announced after it is written - so a watch that reads this after registering hears any
/// change it missed here on its channel instead.
pub(crate) fn daemon_health() -> Vec<DaemonHealth> {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .iter()
        .map(|(daemon, backend)| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            DaemonHealth {
                daemon: daemon.clone(),
                health: mirror.health(),
                detail: mirror.health_detail().to_string(),
            }
        })
        .collect()
}

/// Tells panes they gained or lost the keyboard of a focused window./// Tells panes they gained or lost the keyboard of a focused window. The daemon writes the
/// report only to a program that asked (`zeno_core::pane_focus`).
pub(super) fn tell_focus(focus: Vec<(Arc<AttachedPane>, bool)>) {
    for (pane, focused) in focus {
        pane.input.focus(focused);
    }
}

/// A daemon came back, so the finishes this window reported seen to it may never have arrived.
/// Attention takes them back and reports again whatever is on screen now; the rest are `done`
/// again until somebody looks (`Attention::reconnected`). A focus report sent while it was away
/// was dropped too, so each of its panes is told again whether it has focus
/// (`PaneFocus::reconnected`).
pub(super) fn report_again(daemon: &DaemonId) {
    let (noticed, focus) = {
        let mut session = poison::lock(&SESSION, "session");
        let noticed = session.attention.reconnected(daemon);
        session.report_seen(&noticed.reported);
        let panes: Vec<PaneKey> = session.panes.get(daemon).map_or_else(Vec::new, |held| {
            held.keys().map(|pane| PaneKey::new(daemon, pane)).collect()
        });
        let told = session.pane_focus.reconnected(panes);
        (noticed, session.focus_reports(told))
    };
    tell_focus(focus);
    for pane in &noticed.settled {
        announce_state(pane);
    }
}

/// Somebody marked the pane unread (`Attention::marked_unread`). Before its daemon is told, so
/// that the finish it sends back is nothing new and raises no banner.
pub(crate) fn mark_unread(pane: &PaneKey) {
    let changed = poison::lock(&SESSION, "session").attention.marked_unread(pane);
    if changed {
        announce_state(pane);
    }
    announce_asking();
}

/// The pane's daemon refused to mark it unread, so it reads as its daemon has it again.
pub(crate) fn mark_unread_refused(pane: &PaneKey) {
    let changed = poison::lock(&SESSION, "session").attention.unmarked(pane);
    if changed {
        announce_state(pane);
    }
    announce_asking();
}

/// A daemon refused this window's report that it saw these panes, so they are `done` here again,
/// as they still are on the daemon (`Attention::refused`).
fn seen_refused(panes: &[PaneKey]) {
    let settled = poison::lock(&SESSION, "session").attention.refused(panes);
    log::warn(
        "attention.seen.refused",
        fields! {
            "panes" => panes.iter().map(ToString::to_string).collect::<Vec<String>>().join(","),
            "impact" => "these panes read done again in this window, as they do on their daemon \
                         and in every other window, until somebody looks at them again",
            "check" => "a daemon refuses changes while it hands its panes to another; its log \
                        says whether that handoff failed, and why",
        },
    );
    for pane in &settled {
        announce_state(pane);
    }
    announce_asking();
}

/// What a daemon's change does to attention: whether a finish landed on a pane somebody was
/// looking at, which is the difference between `idle` and `done`, and what the pane is now
/// asking of anybody.
///
/// `state_since` is kept beside attention and nowhere else, because these arms are the daemon's
/// own word. A look settling `done` to `idle` goes through attention alone, so it does not
/// restart how long the agent has been resting.
pub(super) fn attended(daemon: &DaemonId, change: &Change) -> Option<(PaneKey, Attend)> {
    match change {
        Change::AgentStateChanged { pane, from, to } => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            if from != to {
                session.state_since.insert(key.clone(), clock::wall_clock_millis());
            }
            session.observe(&key).map(|attend| (key, attend))
        }
        Change::FinishedUnseen { pane, .. } | Change::PaneAsks(pane) => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            session.observe(&key).map(|attend| (key, attend))
        }
        // A pane this window is meeting for the first time. Zeno saw no transition for it,
        // so nothing is asked of anybody: a banner would be Zeno announcing history at launch.
        Change::PaneAdded(pane) => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            if session.agent_state(&key).is_some() {
                session.state_since.entry(key.clone()).or_insert_with(clock::wall_clock_millis);
            }
            let finished = session.finished_unseen(&key);
            let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
            // Before it is met, so that a quiet pane met blocked does not ask.
            let quiet = session.quiet(&key);
            session.attention.quiet(&key, quiet, state, finished);
            if session.attention.met(&key, state, finished) {
                session.report_seen(std::slice::from_ref(&key));
            }
            None
        }
        // Whether a pane is quiet travels with what names it, so this is where it changes.
        Change::PaneRelabelled(pane) => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            let (quiet, finished) = (session.quiet(&key), session.finished_unseen(&key));
            let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
            session.attention.quiet(&key, quiet, state, finished).map(|attend| (key, attend))
        }
        Change::PaneRemoved { pane, .. } => {
            let key = PaneKey::new(daemon, pane);
            let mut session = poison::lock(&SESSION, "session");
            session.state_since.remove(&key);
            session.pane_focus.forget(&key);
            for window in session.windows.values_mut() {
                window.focus_history.forget(&key);
            }
            let attended = session.attention.forget(&key);
            attended.map(|attend| (key, attend))
        }
        Change::Notified { pane, title, body, agent } => {
            let key = PaneKey::new(daemon, pane);
            let note = Note { title: title.clone(), body: body.clone() };
            if let Some(agent) = agent {
                log::debug(
                    "attention.notification.agent",
                    fields! { "pane" => key.to_string(), "agent" => agent.as_str(), "title" => title.as_str() },
                );
            }
            let mut session = poison::lock(&SESSION, "session");
            let attended = session.attention.notified(
                &key,
                note,
                agent.as_deref(),
                clock::wall_clock_millis(),
            );
            attended.map(|attend| (key, attend))
        }
        _ => None,
    }
}

/// Tells the shell which entries ask, and whether any do. Serialize settlement and delivery so
/// concurrent updates cannot leave the shell with an older list.
pub(super) fn announce_asking() {
    static TELLING: Mutex<()> = Mutex::new(());
    let _telling = poison::lock(&TELLING, "asking");
    let (changed, lists) = {
        let mut session = poison::lock(&SESSION, "session");
        let asking = session.attention.anything_asking();
        let changed = (session.told_asking != Some(asking)).then_some(asking);
        session.told_asking = Some(asking);
        let entries = if asking { session.asking_entries(&session.agents()) } else { Vec::new() };
        let lists = session
            .windows
            .values_mut()
            .filter_map(|window| {
                if !window.is_open() || window.sent.asking.as_ref() == Some(&entries) {
                    return None;
                }
                window.sent.asking = Some(entries.clone());
                Some((window.name.clone(), entries.clone()))
            })
            .collect::<Vec<_>>();
        (changed, lists)
    };
    if let Some(asking) = changed {
        ffi::emit(&Event::new(event::Payload::AskingChanged(AskingChanged { asking })));
    }
    for (window, entries) in lists {
        ffi::emit(
            &Event::new(event::Payload::AskingListChanged(crate::proto::AskingListChanged {
                entries,
            }))
            .for_window(window.as_str()),
        );
    }
}

/// Tells the shell that a pane has started asking for somebody, or stopped.
///
/// The label travels with it rather than being looked up by the shell, because naming a pane
/// is the core's decision (`roster`) and a banner naming an agent differently from the row it
/// appears on is two names for one thing.
pub(super) fn announce_attention(pane: &PaneKey, attend: Attend) {
    let (state, label, subtitle) = match attend {
        Attend::Raised(alert) => {
            let (label, subtitle) = describe_pane(pane).unwrap_or_default();
            (alert.as_str().to_string(), label, subtitle)
        }
        // Nothing to describe for a withdrawal, and often nothing left to describe it from -
        // the commonest one is a pane that closed.
        Attend::Withdrawn => (String::new(), String::new(), String::new()),
    };
    let note = poison::lock(&SESSION, "session").attention.note(pane).cloned();
    let (note_title, note_body) = note.map(|note| (note.title, note.body)).unwrap_or_default();
    log::info(
        "attention.changed",
        fields! {
            "daemon" => pane.daemon.to_string(),
            "pane" => pane.pane.to_string(),
            "state" => if state.is_empty() { "(withdrawn)".to_string() } else { state.clone() },
        },
    );
    ffi::emit(&Event::new(event::Payload::AttentionChanged(AttentionChanged {
        daemon_id: pane.daemon.to_string(),
        pane_id: pane.pane.to_string(),
        state,
        label,
        subtitle,
        note_title,
        note_body,
        ..AttentionChanged::default()
    })));
}

/// What waits for the human in a group moved: a message arrived for them, or they read it
/// (MIP-4, section 10; Fencil: messaging-human-participant-and-home). In the group's conversation
/// nobody is interrupted: what has been on screen there is read, and a message still below it asks
/// from the list alone, with no banner over the thread that holds it.
pub(super) fn human_noticed(daemon: &DaemonId, group: &str) {
    let key = GroupKey { daemon: daemon.clone(), group: group.to_string() };
    let attend = {
        let mut session = poison::lock(&SESSION, "session");
        let notice = session.backends.get(daemon).and_then(|backend| {
            poison::lock(&backend.mirror, "mirror").human_notice(group).cloned()
        });
        let waiting = notice.as_ref().is_some_and(|notice| notice.count > 0);
        let looking = waiting && session.looking_at_conversation(&key).is_some();
        let read = looking
            && notice.as_ref().is_some_and(|notice| {
                let through = session.seen_as_it_arrives(&key, notice.first);
                session.read_through(&key, notice, through)
            });
        let previous = session.attention.human_notice(&key).map(|notice| notice.last);
        let latest = notice.as_ref().filter(|_| waiting && !read).map(|notice| notice.last);
        if latest.is_none() {
            session.asking_previews.remove(&key);
        }
        let fetch = session.banners.noticed(&key, notice.as_ref(), looking);
        (
            session.attention.messaged(&key, notice, read, clock::wall_clock_millis()),
            fetch,
            latest.filter(|seq| Some(*seq) != previous),
        )
    };
    let (attend, fetch, latest) = attend;
    if let Some(attend) = attend {
        announce_message(&key, attend);
    }
    if let Some(seq) = fetch {
        banners::fetch(&key, seq);
    }
    if let Some(seq) = latest.filter(|seq| Some(*seq) != fetch) {
        banners::fetch(&key, seq);
    }
    announce_asking();
    banners::announce();
}

/// Groups whose conversation the human has just come to look at, in a window that came to the
/// front or was focused, while a message there waits for them. What they have had on screen is
/// read, and a group with nothing else waiting stops asking now rather than once the daemon has
/// said so, as a pane somebody looks at does.
pub(super) fn read_what_is_looked_at() {
    let withdrawn: Vec<(GroupKey, Attend)> = {
        let mut session = poison::lock(&SESSION, "session");
        let asking: Vec<GroupKey> = session
            .attention
            .asking()
            .into_iter()
            .filter_map(|(asker, _)| match asker {
                Asker::Group(group) => Some(group),
                Asker::Pane(_) => None,
            })
            .collect();
        let mut withdrawn = Vec::new();
        for key in asking {
            let Some(sight) = session.looking_at_conversation(&key) else { continue };
            let notice = session.attention.human_notice(&key).cloned();
            session.banners.noticed(&key, notice.as_ref(), true);
            let read = session
                .attention
                .human_notice(&key)
                .is_some_and(|waiting| session.read_through(&key, waiting, sight.through));
            if !read {
                continue;
            }
            if let Some(attend) =
                session.attention.messaged(&key, None, true, clock::wall_clock_millis())
            {
                withdrawn.push((key, attend));
            }
        }
        withdrawn
    };
    for (key, attend) in withdrawn {
        announce_message(&key, attend);
    }
}

/// Tells the shell a group started or stopped asking for the human, on the terms
/// [`announce_attention`] tells it of a pane.
fn announce_message(group: &GroupKey, attend: Attend) {
    let state = match attend {
        Attend::Raised(alert) => alert.as_str().to_string(),
        Attend::Withdrawn => String::new(),
    };
    let notice = poison::lock(&SESSION, "session").attention.human_notice(group).cloned();
    let notice = notice.unwrap_or_default();
    log::info(
        "attention.changed",
        fields! {
            "daemon" => group.daemon.to_string(),
            "group" => group.group.clone(),
            "state" => if state.is_empty() { "(withdrawn)".to_string() } else { state.clone() },
            "count" => notice.count,
        },
    );
    ffi::emit(&Event::new(event::Payload::AttentionChanged(AttentionChanged {
        daemon_id: group.daemon.to_string(),
        state,
        label: group.group.clone(),
        group: group.group.clone(),
        count: notice.count,
        from: notice.from,
        said: notice.said,
        helpers_of: notice.helpers_of,
        message_seq: notice.last,
        ..AttentionChanged::default()
    })));
}

/// What to call one pane, and what its agent says it is doing.
///
/// One mirror rather than a whole roster. `Roster::of` locks every attached daemon and walks
/// every pane in the window, which is right for a list and far more than a single banner
/// needs - but it is the same two decisions, taken from the same two functions, so the name
/// on a notification and the name on its row cannot come apart.
pub(crate) fn describe_pane(pane: &PaneKey) -> Option<(String, String)> {
    let session = poison::lock(&SESSION, "session");
    let mirror = poison::lock(&session.backends.get(&pane.daemon)?.mirror, "mirror");
    let held = mirror.pane(&pane.pane)?;
    let label = zeno_core::roster::pane_label(held);
    let subtitle = zeno_core::roster::pane_subtitle(held, &label).unwrap_or_default();
    Some((label, subtitle))
}

/// Tells the shell what to paint for one pane's agent.
pub(super) fn announce_state(pane: &PaneKey) {
    tell_state(pane, false);
}

/// [`announce_state`], for a pane whose type asks the person or has stopped.
pub(super) fn announce_question(pane: &PaneKey) {
    tell_state(pane, true);
}

fn tell_state(pane: &PaneKey, asks_changed: bool) {
    // Resolved before emitting, and with the lock let go in between. Emitting reaches the
    // shell, the shell reacts by dispatching, and a dispatch arriving while this held the
    // session would deadlock against it on the same thread.
    let Some(agent) = presented(pane, asks_changed) else { return };
    conversation::member_moved(pane);
    ffi::emit(&Event::new(event::Payload::PaneStateChanged(convert::pane_state(&agent))));
    watch::publish(&Seen::State(Box::new(agent)));
}

/// What the window should show for a pane, which is not always what the daemon said.
///
/// The mirror is read back rather than the change being taken at its word, because one of
/// the two changes that announce a pane carries no state at all - a pane that appears
/// already running is the case that needs this. For a transition the mirror was written
/// before this runs, so it holds exactly what the transition moved to.
///
/// Then `done` is laid over it: a finish the daemon holds that this window has not yet
/// reported seen (`attention`).
fn presented(pane: &PaneKey, asks_changed: bool) -> Option<PaneAgent> {
    let session = poison::lock(&SESSION, "session");
    session.agent(pane, asks_changed)
}

/// Reports the person at the desk to every daemon on this machine now, rather than at the next
/// heartbeat: Zeno coming forward or going behind, or somebody back at it, is soon acted on.
pub(crate) fn report_presence_now() {
    let session = poison::lock(&SESSION, "session");
    for backend in session.backends.values().filter(|backend| backend.remote_host.is_none()) {
        backend.follower.report_presence_now();
    }
}

/// Tells the daemon holding what asked that the shell showed the person it (MIP-10, section 4).
/// Information for the daemon's clients, so a daemon that is not there, or too old to keep it,
/// is told nothing and the shell is answered Ok all the same.
pub(crate) fn attention_shown(shown: &crate::proto::AttentionShown) {
    use zeno_daemon_proto::shown::About;
    let about = if shown.group.is_empty() {
        About::Pane(shown.pane_id.clone())
    } else {
        About::Group(shown.group.clone())
    };
    let shown_as = match shown.shown_as() {
        crate::proto::AttentionShownAs::Banner => zeno_daemon_proto::ShownAs::Banner,
        crate::proto::AttentionShownAs::Notification => zeno_daemon_proto::ShownAs::Notification,
        crate::proto::AttentionShownAs::Unspecified => zeno_daemon_proto::ShownAs::Unspecified,
    };
    let daemon = DaemonId::new(&shown.daemon_id);
    let session = poison::lock(&SESSION, "session");
    if let Some(backend) = session.backends.get(&daemon) {
        backend.follower.shown(zeno_daemon_proto::Shown {
            about: Some(about),
            shown_as: shown_as.into(),
            why: shown.why.clone(),
        });
    }
}

/// The window gained or lost the OS's focus.
///
/// The one thing about attention no daemon can tell the core and no core can observe. What
/// it changes is which finished agents this window has seen, so only those panes are
/// re-announced and reported to their daemons - an agent-state change costs that change
/// rather than a walk of every pane (`architecture.md`, fast is a feature).
pub(crate) fn window_focused(window: WindowId, focused: bool, by_workspace: bool) {
    let (noticed, focus, in_front) = {
        let mut session = poison::lock(&SESSION, "session");
        log::info(
            "window.focus",
            fields! { "focused" => focused, "window" => session.windows[window].name.to_string() },
        );
        // A window behind another losing focus says nothing about the one in front, and the
        // order the platform reports two windows trading places in is not one to rely on.
        if !focused && window != session.front {
            return;
        }
        let mut noticed = Noticed::default();
        let mut told = Vec::new();
        if focused {
            // Coming to the front is what makes this the window a tab nobody holds joins.
            let me = session.windows[window].name.clone();
            session.holding.focused(&me);
            workspace_sync::focused(&mut session, &me, by_workspace);
            // And the one whose panes count as seen, which attention and pane focus are told
            // before they hear it has focus, so what they notice is this window's panes.
            if session.front != window {
                session.front = window;
                let view = session.view(window);
                let showing = view.showing().clone();
                noticed = session.attention.showing(showing, view.keyboard);
                let keyboard = session.keyboard_key(window);
                told = session.pane_focus.keyboard(keyboard);
            }
        }
        let focusing = session.attention.window_focused(focused);
        noticed.settled.extend(focusing.settled);
        noticed.reported.extend(focusing.reported);
        noticed.withdrawn.extend(focusing.withdrawn);
        session.report_seen(&noticed.reported);
        told.extend(session.pane_focus.window_focused(focused));
        (noticed, session.focus_reports(told), session.attention.focused())
    };
    crate::presence::in_front(in_front);
    super::daemon_overlays::app_in_front(in_front);
    tell_focus(focus);
    for pane in &noticed.settled {
        announce_state(pane);
    }
    // A pane somebody has just looked at is not asking any more, whatever its state. That is
    // the same rule the border already follows and the reason a focused window showing a pane
    // never raised one in the first place.
    for pane in &noticed.withdrawn {
        announce_attention(pane, Attend::Withdrawn);
    }
    if focused {
        read_what_is_looked_at();
    }
    if focused && take_what_nobody_holds() {
        publish("holders");
    }
    announce_asking();
}

/// How much of one daemon's truth the core currently has.
///
/// Per daemon, because health is per connection. A window showing a laptop and a devenv has
/// two answers, and one of them going stale says nothing about the other - so a single
/// window-wide state would let a dropped VPN read as though every session had gone.
pub(super) fn health(daemon: &DaemonId, health: Health, detail: &str) {
    // Here rather than at each call site, so that every path which tells the shell a machine
    // has gone tells the watchdog and every open watch too. A stale daemon takes its panes'
    // output with it and says so once, naming the machine; eight more rows saying each of its
    // panes stopped painting would bury the one that names the cause.
    watchdog::daemon_away(daemon, health == Health::Stale);
    let crossed = reachable(daemon, health == Health::Connected);
    if health == Health::Connected {
        super::telemetry_gather::connected(daemon);
    }
    let heard = DaemonHealth { daemon: daemon.clone(), health, detail: detail.to_string() };
    ffi::emit(&Event::new(event::Payload::BackendHealth(convert::backend_health(&heard))));
    watch::publish(&Seen::Health(heard));
    if let Some(panes) = crossed {
        // One that was never reached reads disconnected instead.
        if health == Health::Stale && super::pane_io::is_remote(daemon) {
            super::telemetry::failed(Subsystem::SshTunnel, ErrorCode::Unreachable);
        }
        for pane in &panes {
            announce_state(pane);
        }
        requiet_every_helper();
        announce_asking();
        if health != Health::Connected {
            starting_again::gone(daemon);
        }
    }
}

/// Tells attention again whether each helper is quiet, once a machine starts or stops answering
/// or has brought back its panes: a helper asks the person while its parent cannot be reached.
pub(super) fn requiet_every_helper() {
    requiet_helpers(|_| true);
}

/// Does that for the helpers the pane `change` is about made, whatever about it changed: a parent
/// with no agent hears nothing. Judged from what the window holds now rather than by noticing the
/// agent come or go, because a mirror can have moved on from a change by the time it is handled.
pub(super) fn requiet_helpers_of(change: &Change) {
    let (Change::PaneAdded(pane) | Change::PaneRelabelled(pane) | Change::PaneRemoved { pane, .. }) =
        change
    else {
        return;
    };
    requiet_helpers(|parent| parent == pane);
}

fn requiet_helpers(made_by: impl Fn(&PaneId) -> bool) {
    let mut attended = Vec::new();
    {
        let mut session = poison::lock(&SESSION, "session");
        for key in session.helpers(made_by) {
            let (quiet, finished) = (session.quiet(&key), session.finished_unseen(&key));
            let state = session.agent_state(&key).unwrap_or(AgentState::Unknown);
            if let Some(attend) = session.attention.quiet(&key, quiet, state, finished) {
                attended.push((key, attend));
            }
        }
    }
    for (pane, attend) in attended {
        announce_attention(&pane, attend);
    }
}

/// Records whether the window can reach `daemon` now, and when that changed, returns every pane
/// it holds: each reads `unreachable` from the moment it stopped answering, or its own state
/// again once it answers, and asks for somebody only while it can be reached.
///
/// Only a crossing between answering and not counts, the rule a watch follows: stale and
/// disconnected are one fact here, and a stale daemon is announced again on every reconnect it
/// tries.
fn reachable(daemon: &DaemonId, answering: bool) -> Option<Vec<PaneKey>> {
    let mut session = poison::lock(&SESSION, "session");
    let crossed = if answering {
        session.unreachable_since.remove(daemon).is_some()
    } else if session.unreachable_since.contains_key(daemon) {
        false
    } else {
        session.unreachable_since.insert(daemon.clone(), clock::wall_clock_millis());
        true
    };
    if !crossed {
        return None;
    }
    session.attention.reachable(daemon, answering);
    let backend = session.backends.get(daemon)?;
    let mirror = poison::lock(&backend.mirror, "mirror");
    Some(mirror.panes().map(|pane| PaneKey::new(daemon, &pane.id)).collect())
}

/// Tells a window that has just opened how each daemon's connection stands.
///
/// [`health`] announces a change once, to the windows open at the time, so a window opened after
/// the last change would hear nothing - and its title reads a daemon it has heard nothing about
/// as disconnected. This answers from each mirror, and sends while holding it: a change is
/// written to the mirror before it is announced, so one racing this is announced after it
/// rather than overtaken by a copy from before it.
///
/// A daemon still being attached is `connecting`, which is what a window open at the time was
/// told, unless its mirror already says it has connected.
pub(super) fn tell_window_each_health(window: WindowId) {
    let session = poison::lock(&SESSION, "session");
    let name = session.windows[window].name.to_string();
    let attaching = poison::lock(&ATTACHES, "attaches").under_way.clone();
    let tell = |health: crate::proto::BackendHealth| {
        ffi::emit(&Event::new(event::Payload::BackendHealth(health)).for_window(name.clone()));
    };
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected && attaching.contains(daemon) {
            tell(attaching::connecting_health(daemon));
        } else {
            tell(convert::backend_health(&DaemonHealth {
                daemon: daemon.clone(),
                health: mirror.health(),
                detail: mirror.health_detail().to_string(),
            }));
        }
    }
    for daemon in attaching.iter().filter(|daemon| !session.backends.contains_key(*daemon)) {
        tell(attaching::connecting_health(daemon));
    }
}

/// Tells a window that has just opened what each pane's agent is doing.
///
/// [`announce_state`] announces a state once, to the windows open at the time, and a window draws
/// a pane it has heard nothing about as unknown. Sent while holding the session, which every
/// announcement reads the state under, so a change racing this is announced after it.
pub(super) fn tell_window_each_state(window: WindowId) {
    let session = poison::lock(&SESSION, "session");
    let name = session.windows[window].name.to_string();
    for agent in session.agents() {
        let state = event::Payload::PaneStateChanged(convert::pane_state(&agent));
        ffi::emit(&Event::new(state).for_window(name.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused_as(refusal: &str) -> zeno_daemon_proto::Answer {
        let mut answer = zeno_daemon_proto::Answer {
            reason: format!("refused as {refusal}"),
            detail: Some(zeno_daemon_proto::answer::Detail::Msg(zeno_daemon_proto::MsgAnswer {
                refusal: refusal.to_string(),
                ..Default::default()
            })),
            ..Default::default()
        };
        answer.set_outcome(zeno_daemon_proto::Outcome::Refused);
        answer
    }

    #[test]
    fn a_request_the_keeping_machine_never_answered_is_unknown_not_refused() {
        assert!(
            matches!(answered_as_human(refused_as("unanswered")), Err(Refusal::Unanswered { .. })),
            "a post the group's machine may have kept was taken as refused, so the window would \
             offer to send it again and the group could get it twice"
        );
        assert!(matches!(answered_as_human(refused_as("not_allowed")), Err(Refusal::Declined(_))));
    }

    #[test]
    fn a_group_the_human_is_no_longer_in_is_the_windows_picture_gone_stale() {
        for refusal in ["no_such_group", "not_a_member"] {
            assert!(
                matches!(answered_as_human(refused_as(refusal)), Err(Refusal::NotThere(_))),
                "{refusal} would leave a conversation of a group that is gone asking after it"
            );
        }
    }
}
