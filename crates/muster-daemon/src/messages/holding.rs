//! What each member of a group holds unread, as a plugin reads it in `muster.holding()` and hears
//! of in `msg.holding` (`docs/lua-plugins.md`, section 9; `docs/contracts.md`, section 5.3).
//!
//! Worked out on the doorbell's thread after its makers look, since whether a member's maker
//! will hear of it is that thread's to know. A member's own daemon is the only one that can work
//! it out, so it also sends each entry for a group kept on another machine to that machine, as
//! `MemberHolding` frames on the plugins' thread for it: on a link coming up, every entry under a
//! new epoch and then `MemberHoldingsEnd`, and after that each change. The group's home keeps
//! them beside its own members' and marks them stale while no link to their machine is up. All
//! of it runs only while something reads it: a plugin here, or a linked machine whose daemon
//! runs plugins.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto as proto;
use muster_daemon_proto::version;
use muster_lua::host::{
    Activity, Closed, HeldGrid, HeldInput, Holding, HoldingPane, Kind, Observation,
    PromptDiagnosis, PromptRead, Subject, WakeState,
};
use muster_msg::{Peer, Presence, Ringable};
use muster_verbs::Holding as HoldingGuard;
use proto::member_holding::{
    PaneClosed, PaneFacts, PromptDiagnosis as WireDiagnosis, PromptRead as WirePrompt,
    WakeState as WireWake,
};
use proto::peer_frame::Frame;
use proto::{MemberHolding, MemberHoldingsEnd};

use super::doorbell::Held;
use super::makers::{self, Makers};
use super::peer::Link;
use super::presence::Panes;
use super::prompt::Unseen;
use super::{Messages, StallTold, words};
use crate::session::Shared;

/// A (group, member) whose entry changed, and the entry, or nothing once it holds nothing.
type Change = (String, String, Option<Holding>);

type Key = (String, String);

fn key_of(holding: &Holding) -> Key {
    (holding.group.clone(), holding.member.clone())
}

/// Where a member's wake stands, as the doorbell left it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Waking {
    /// A wake for it is queued, rung and not yet taken, or handed to a command.
    pub(super) pending: bool,
    /// Of those, a ring typed into its prompt that it has not yet taken.
    pub(super) rung: bool,
    /// A ring for it the doorbell gave up on sits in its prompt, typed and not sent.
    pub(super) unsent: bool,
    /// What held the doorbell's last look to ring its pane, if anything did.
    pub(super) held: Option<Held>,
}

impl Waking {
    pub(super) fn of(messages: &Messages, holding: &muster_msg::Holding) -> Waking {
        let (name, group) = (&holding.name, &holding.group);
        Waking {
            pending: messages.wakes_for(name, group),
            rung: messages.rung.iter().any(|rung| rung.is_for(name, group)),
            unsent: messages
                .left
                .get(&holding.pane)
                .is_some_and(|left| left.is_ring_for(name, group)),
            held: messages.held.get(&holding.pane).cloned(),
        }
    }

    fn state(&self) -> WakeState {
        if self.unsent {
            WakeState::Unsent
        } else if self.rung {
            WakeState::Rung
        } else if self.pending && self.held.is_some() {
            WakeState::Held
        } else if self.pending {
            WakeState::Pending
        } else {
            WakeState::None
        }
    }
}

/// What members hold, as the plugins here were last told: this daemon's own, and those other
/// machines sent of groups kept here.
#[derive(Debug, Default)]
pub(super) struct Holdings {
    here: BTreeMap<Key, Holding>,
    revision: u64,
    carried: Vec<StallTold>,
    sent_epochs: HashMap<String, u64>,
    /// By machine, as this daemon calls it.
    from: BTreeMap<String, FromMachine>,
}

/// What one machine sent of its members, in this daemon's names.
#[derive(Debug, Default)]
struct FromMachine {
    /// The newest completed snapshot. Deltas use its epoch until the link reconnects.
    epoch: u64,
    entries: BTreeMap<Key, Holding>,
    replacement: Option<Replacement>,
}

#[derive(Debug)]
struct Replacement {
    epoch: u64,
    entries: BTreeMap<Key, Holding>,
}

fn holding_changes(before: &BTreeMap<Key, Holding>, now: &BTreeMap<Key, Holding>) -> Vec<Change> {
    let mut changed = Vec::new();
    for (key, old) in before {
        match now.get(key) {
            Some(entry) if entry == old => {}
            entry => changed.push((key.0.clone(), key.1.clone(), entry.cloned())),
        }
    }
    for (key, entry) in now {
        if !before.contains_key(key) {
            changed.push((key.0.clone(), key.1.clone(), Some(entry.clone())));
        }
    }
    changed
}

impl Holdings {
    pub(super) fn expected(&self, guard: &HoldingGuard) -> Option<&Holding> {
        let Some((_, machine)) = muster_msg::split_machine(&guard.member) else {
            return self.local_matches(guard, None);
        };
        let from = self.from.get(machine)?;
        let entry = from.entries.get(&(guard.group.clone(), guard.member.clone()))?;
        let pane = entry.pane_facts.as_ref()?;
        (guard.first == entry.first
            && guard.revision == pane.revision
            && guard.epoch == pane.epoch
            && guard.stale == entry.stale)
            .then_some(entry)
    }

    pub(super) fn local_matches(
        &self,
        guard: &HoldingGuard,
        home: Option<&str>,
    ) -> Option<&Holding> {
        let epoch = home.map_or(Some(0), |home| self.sent_epochs.get(home).copied())?;
        let entry = self.here.get(&(guard.group.clone(), guard.member.clone()))?;
        let pane = entry.pane_facts.as_ref()?;
        (!guard.stale
            && guard.epoch == epoch
            && guard.first == entry.first
            && guard.revision == pane.revision)
            .then_some(entry)
    }

    fn stamp(&mut self, entries: &mut [Holding]) {
        for entry in entries {
            let before = self.here.get(&key_of(entry));
            let revision =
                before.and_then(|held| held.pane_facts.as_ref()).map(|pane| pane.revision);
            if let Some(pane) = &mut entry.pane_facts {
                pane.revision = revision.unwrap_or(0);
                if let Some(prior) = before
                    .filter(|before| before.first == entry.first)
                    .and_then(|before| before.pane_facts.as_ref())
                {
                    pane.previously_told = prior.previously_told;
                    pane.previously_escalated = prior.previously_escalated;
                }
                self.carried.retain(|carried| {
                    if carried.group != entry.group || carried.name != entry.member {
                        return true;
                    }
                    if carried.first == entry.first {
                        pane.previously_told = true;
                        pane.previously_escalated |= carried.escalated;
                    }
                    false
                });
            }
            if before != Some(entry)
                && let Some(pane) = &mut entry.pane_facts
            {
                self.revision += 1;
                pane.revision = self.revision;
            }
        }
    }

    /// Takes `now` as what this daemon's members hold, and answers each entry that changed.
    fn replace(&mut self, now: Vec<Holding>) -> Vec<Change> {
        let now: BTreeMap<Key, Holding> =
            now.into_iter().map(|holding| (key_of(&holding), holding)).collect();
        let changed = holding_changes(&self.here, &now);
        self.here = now;
        changed
    }

    /// Only deltas to a completed snapshot are visible immediately.
    fn entry(
        &mut self,
        machine: &str,
        epoch: u64,
        key: Key,
        entry: Option<Holding>,
    ) -> Option<Change> {
        let from = self.from.entry(machine.to_string()).or_default();
        if epoch < from.epoch || from.replacement.as_ref().is_some_and(|next| epoch < next.epoch) {
            return None;
        }
        if epoch > from.epoch {
            if from.replacement.as_ref().is_none_or(|next| next.epoch < epoch) {
                from.replacement = Some(Replacement { epoch, entries: BTreeMap::new() });
            }
            if let (Some(next), Some(entry)) = (&mut from.replacement, entry) {
                next.entries.insert(key, entry);
            }
            return None;
        }
        let change = match entry {
            Some(entry) => {
                let before = from.entries.insert(key.clone(), entry.clone());
                (before.as_ref() != Some(&entry)).then_some(Some(entry))
            }
            None => from.entries.remove(&key).map(|_| None),
        };
        change.map(|entry| (key.0, key.1, entry))
    }

    /// Publishes the whole replacement once the sender's end marker accounts for every entry.
    fn ended(&mut self, machine: &str, epoch: u64, count: u32) -> Vec<Change> {
        let from = self.from.entry(machine.to_string()).or_default();
        if epoch <= from.epoch {
            return Vec::new();
        }
        let entries = match &from.replacement {
            Some(next) if next.epoch == epoch && next.entries.len() == count as usize => {
                from.replacement.take().expect("the replacement matched").entries
            }
            Some(next) if next.epoch >= epoch => return Vec::new(),
            _ if count == 0 => {
                from.replacement = None;
                BTreeMap::new()
            }
            _ => return Vec::new(),
        };
        let changed = holding_changes(&from.entries, &entries);
        from.epoch = epoch;
        from.entries = entries;
        changed
    }

    /// No link to `machine` is up: what it sent stays, stale, until it sends again.
    fn unlinked(&mut self, machine: &str) -> Vec<Change> {
        let Some(from) = self.from.get_mut(machine) else { return Vec::new() };
        from.replacement = None;
        from.entries
            .iter_mut()
            .filter(|(_, entry)| !entry.stale)
            .map(|(key, entry)| {
                entry.stale = true;
                (key.0.clone(), key.1.clone(), Some(entry.clone()))
            })
            .collect()
    }

    pub(super) fn entries(&self) -> Vec<Holding> {
        let from = self.from.values().flat_map(|from| from.entries.values());
        self.here.values().chain(from).cloned().collect()
    }
}

/// What this daemon last sent each machine keeping a group with members here, kept on the
/// doorbell's thread.
#[derive(Debug, Default)]
pub(super) struct Telling {
    machines: HashMap<String, Told>,
    /// The last epoch begun with each machine, which the next exceeds.
    epochs: HashMap<String, u64>,
}

#[derive(Debug)]
struct Told {
    /// The link the entries went over: another is a new link, sent everything again.
    link: Weak<Link>,
    epoch: u64,
    entries: BTreeMap<Key, Holding>,
}

impl Telling {
    /// Queues for each linked machine what changed of the entries of groups it keeps: on a link
    /// it has not sent over, every entry under a new epoch and the end marker.
    fn tell(
        &mut self,
        shared: &Arc<Shared>,
        links: &[Arc<Link>],
        mut homed: HashMap<String, BTreeMap<Key, Holding>>,
    ) {
        self.machines.retain(|machine, _| links.iter().any(|link| link.peer.name == *machine));
        for link in links {
            let machine = &link.peer.name;
            let entries = homed.remove(machine).unwrap_or_default();
            let told = self
                .machines
                .get(machine)
                .filter(|told| told.link.upgrade().is_some_and(|held| Arc::ptr_eq(&held, link)));
            let (epoch, frames) = if let Some(told) = told {
                (told.epoch, changes(&told.entries, &entries, told.epoch))
            } else {
                let last = self.epochs.get(machine).copied().unwrap_or(0);
                let epoch = crate::state_since::now_ms().max(last + 1);
                self.epochs.insert(machine.clone(), epoch);
                shared.messages().holdings.sent_epochs.insert(machine.clone(), epoch);
                let mut frames: Vec<Frame> = entries
                    .values()
                    .map(|entry| Frame::MemberHolding(wire(entry, epoch)))
                    .collect();
                let count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
                frames.push(Frame::MemberHoldingsEnd(MemberHoldingsEnd { epoch, count }));
                (epoch, frames)
            };
            self.machines
                .insert(machine.clone(), Told { link: Arc::downgrade(link), epoch, entries });
            if frames.is_empty() {
                continue;
            }
            let sending = Arc::clone(link);
            shared.plugins.carriers().queue(
                shared,
                machine,
                Box::new(move |_| {
                    if !sending.is_closed() {
                        let _ = sending.send_frames(frames);
                    }
                }),
            );
        }
    }
}

/// The frames that take `before` to `after` under `epoch`.
fn changes(
    before: &BTreeMap<Key, Holding>,
    after: &BTreeMap<Key, Holding>,
    epoch: u64,
) -> Vec<Frame> {
    let mut frames = Vec::new();
    for (key, entry) in after {
        if before.get(key) != Some(entry) {
            frames.push(Frame::MemberHolding(wire(entry, epoch)));
        }
    }
    for (group, member) in before.keys().filter(|key| !after.contains_key(*key)) {
        frames.push(Frame::MemberHolding(MemberHolding {
            group: group.clone(),
            member: member.clone(),
            holding: false,
            epoch,
            ..MemberHolding::default()
        }));
    }
    frames
}

fn wire(entry: &Holding, epoch: u64) -> MemberHolding {
    let mut frame = MemberHolding {
        group: entry.group.clone(),
        member: entry.member.clone(),
        pane: entry.pane.clone().unwrap_or_default(),
        holding: true,
        first: entry.first,
        first_at_ms: entry.first_at_ms,
        authors: entry.authors.clone(),
        woken: entry.woken,
        wake: 0,
        held_reason: entry.held_reason.clone().unwrap_or_default(),
        can_ring: entry.can_ring,
        prompt: 0,
        maker_will_hear: entry.maker_will_hear,
        closed: entry
            .closed
            .as_ref()
            .map(|closed| PaneClosed { by: closed.by.clone(), at_ms: closed.at_ms }),
        epoch,
        pane_facts: entry.pane_facts.as_ref().map(wire_pane),
    };
    frame.set_wake(match entry.wake {
        WakeState::None => WireWake::None,
        WakeState::Pending => WireWake::Pending,
        WakeState::Rung => WireWake::Rung,
        WakeState::Unsent => WireWake::Unsent,
        WakeState::Held => WireWake::Held,
    });
    frame.set_prompt(match entry.prompt {
        PromptRead::Empty => WirePrompt::Empty,
        PromptRead::Covered => WirePrompt::Covered,
        PromptRead::Unreadable => WirePrompt::Unreadable,
    });
    frame
}

fn wire_pane(pane: &HoldingPane) -> PaneFacts {
    use proto::msg_answer::Activity as WireActivity;
    let activity = match pane.activity {
        Some(Activity::Working) => WireActivity::Working,
        Some(Activity::Blocked) => WireActivity::Blocked,
        Some(Activity::Idle) => WireActivity::Idle,
        Some(Activity::Waiting) => WireActivity::Waiting,
        Some(Activity::Stuck) => WireActivity::Stuck,
        Some(Activity::Unknown) | None => WireActivity::Unspecified,
    };
    PaneFacts {
        activity: activity.into(),
        state_since_ms: pane.state_since_ms,
        agent_starting: pane.agent_starting,
        makers: pane.makers.clone(),
        unread_input: pane.unread_input.as_ref().map(|input| proto::UnreadInput {
            bytes: input.bytes,
            program: input.program.clone(),
            ..proto::UnreadInput::default()
        }),
        grid: pane.grid.as_ref().map(|grid| proto::Grid {
            cols: grid.cols,
            rows: grid.rows,
            ..proto::Grid::default()
        }),
        zoomed_on: pane.zoomed_on.clone(),
        prompt_diagnosis: pane.prompt_diagnosis.as_ref().map(|diagnosis| WireDiagnosis {
            rule: diagnosis.rule.clone(),
            shape: diagnosis.shape.clone(),
            title_shape: diagnosis.title_shape.clone(),
        }),
        previously_told: pane.previously_told,
        previously_escalated: pane.previously_escalated,
        revision: pane.revision,
    }
}

fn read_pane(peer: &Peer, epoch: u64, pane: &PaneFacts) -> HoldingPane {
    use proto::msg_answer::Activity as WireActivity;
    let activity = match pane.activity() {
        WireActivity::Unspecified => None,
        WireActivity::Working => Some(Activity::Working),
        WireActivity::Blocked => Some(Activity::Blocked),
        WireActivity::Idle => Some(Activity::Idle),
        WireActivity::Waiting => Some(Activity::Waiting),
        WireActivity::Stuck => Some(Activity::Stuck),
    };
    HoldingPane {
        activity,
        state_since_ms: pane.state_since_ms,
        agent_starting: pane.agent_starting,
        makers: pane.makers.iter().map(|name| peer.inward(name)).collect(),
        unread_input: pane
            .unread_input
            .as_ref()
            .map(|input| HeldInput { program: input.program.clone(), bytes: input.bytes }),
        grid: pane.grid.as_ref().map(|grid| HeldGrid { cols: grid.cols, rows: grid.rows }),
        zoomed_on: pane.zoomed_on.clone(),
        prompt_diagnosis: pane.prompt_diagnosis.as_ref().map(|diagnosis| PromptDiagnosis {
            rule: diagnosis.rule.clone(),
            shape: diagnosis.shape.clone(),
            title_shape: diagnosis.title_shape.clone(),
        }),
        drawn_ms_ago: None,
        held_kind: None,
        previously_told: pane.previously_told,
        previously_escalated: pane.previously_escalated,
        epoch,
        revision: pane.revision,
    }
}

/// An entry `peer` sent, in this daemon's names.
fn read(peer: &Peer, frame: &MemberHolding) -> Holding {
    Holding {
        member: peer.inward(&frame.member),
        pane: Some(frame.pane.clone()).filter(|pane| !pane.is_empty()),
        group: peer.inward(&frame.group),
        member_callsign: None,
        first: frame.first,
        first_at_ms: frame.first_at_ms,
        authors: frame.authors.iter().map(|author| peer.inward(author)).collect(),
        woken: frame.woken,
        wake: match frame.wake() {
            WireWake::None => WakeState::None,
            WireWake::Pending => WakeState::Pending,
            WireWake::Rung => WakeState::Rung,
            WireWake::Unsent => WakeState::Unsent,
            WireWake::Held => WakeState::Held,
        },
        held_reason: Some(frame.held_reason.clone()).filter(|reason| !reason.is_empty()),
        can_ring: frame.can_ring,
        prompt: match frame.prompt() {
            WirePrompt::Empty => PromptRead::Empty,
            WirePrompt::Covered => PromptRead::Covered,
            WirePrompt::Unreadable => PromptRead::Unreadable,
        },
        maker_will_hear: frame.maker_will_hear,
        closed: frame.closed.as_ref().map(|closed| Closed {
            by: closed
                .by
                .split(", ")
                .filter(|by| !by.is_empty())
                .map(|by| peer.inward(by))
                .collect::<Vec<_>>()
                .join(", "),
            at_ms: closed.at_ms,
        }),
        pane_facts: frame.pane_facts.as_ref().map(|pane| read_pane(peer, frame.epoch, pane)),
        stale: false,
    }
}

/// Records pane closes regardless of which plugins read the resulting facts.
pub(super) fn record_pane_closes(shared: &Shared) {
    if shared.messages().handing_over {
        return;
    }
    let closes = shared.lock().take_closes();
    if closes.is_empty() {
        return;
    }
    let mut messages = shared.messages();
    if messages.handing_over {
        drop(messages);
        shared.lock().requeue_closes(closes);
        return;
    }
    record_closes(&mut messages, closes);
}

/// Records each of `closes` with the participants in its pane, where it outlives this daemon.
fn record_closes(messages: &mut Messages, closes: Vec<crate::session::Close>) {
    for close in closes {
        let saved = messages.service.pane_closed(&close.pane, close.by.as_deref(), close.at_ms);
        if let Err(refusal) = saved {
            log::warn(
                "msg.pane_closed.unsaved",
                fields! {
                    "pane" => close.pane,
                    "error" => words(&refusal),
                    "impact" => "a message left unread in this pane may be told as a stall to \
                                 whoever closed it, or after the daemon restarts",
                    "check" => "the messaging store's directory under the daemon's data \
                                directory: whether it is writable and the disk has room",
                },
            );
            continue;
        }
        log::info(
            "msg.pane.closed",
            fields! { "pane" => close.pane, "by" => close.by.unwrap_or_default() },
        );
    }
}

/// Every member of a group this daemon holds a pane for, and what it holds unread.
fn here(messages: &Messages, panes: &Panes, makers: &Makers) -> Vec<Holding> {
    super::stalls::holding_members(messages, panes)
        .into_iter()
        .map(|holding| {
            let waking = Waking::of(messages, &holding);
            let wake = waking.state();
            let doorbell = panes.doorbell(&holding.pane);
            let prompt = match (&waking.held, doorbell) {
                (Some(Held::Unseen(Unseen::Covered(_), _)), _) => PromptRead::Covered,
                (Some(Held::Unseen(Unseen::NoManifests | Unseen::Unreadable, _)), _)
                | (_, Ringable::NoPrompt) => PromptRead::Unreadable,
                _ => PromptRead::Empty,
            };
            let closed = messages
                .service
                .participant(&holding.name)
                .and_then(|participant| participant.pane_closed())
                .filter(|_| !panes.exists(&holding.pane))
                .map(|closed| Closed { by: closed.by.join(", "), at_ms: closed.at_ms });
            let makers = makers::tells(&messages.service, panes, makers, &holding.pane);
            let seen = panes.get(&holding.pane);
            let pane_facts = HoldingPane {
                activity: seen.and_then(|seen| seen.activity).map(|activity| match activity {
                    muster_msg::Activity::Working => Activity::Working,
                    muster_msg::Activity::Blocked => Activity::Blocked,
                    muster_msg::Activity::Idle => Activity::Idle,
                    muster_msg::Activity::Waiting => Activity::Waiting,
                    muster_msg::Activity::Stuck => Activity::Stuck,
                }),
                state_since_ms: seen.and_then(|seen| seen.blocked_since_ms.or(seen.state_since_ms)),
                agent_starting: doorbell == Ringable::AgentToCome,
                unread_input: seen
                    .and_then(|seen| seen.stopped.as_ref())
                    .map(|(program, bytes)| HeldInput { program: program.clone(), bytes: *bytes }),
                grid: seen.map(|seen| {
                    let grid = seen.io.grid();
                    HeldGrid { cols: u32::from(grid.cols), rows: u32::from(grid.rows) }
                }),
                zoomed_on: panes.zoomed_on(&holding.pane).map(str::to_string),
                prompt_diagnosis: match &waking.held {
                    Some(Held::Unseen(_, diagnosis)) => Some(PromptDiagnosis {
                        rule: diagnosis.rule.clone(),
                        shape: diagnosis.shape.clone(),
                        title_shape: diagnosis.title.clone(),
                    }),
                    _ => None,
                },
                held_kind: waking.held.as_ref().map(|held| held.word().to_string()),
                makers,
                ..HoldingPane::default()
            };
            Holding {
                maker_will_hear: !pane_facts.makers.is_empty(),
                held_reason: match (&waking.held, wake) {
                    (Some(held), WakeState::Held) => Some(held.why().into_owned()),
                    _ => None,
                },
                can_ring: matches!(doorbell, Ringable::Rings | Ringable::AgentToCome),
                member: holding.name,
                pane: Some(holding.pane),
                group: holding.group,
                member_callsign: None,
                first: holding.first,
                first_at_ms: holding.first_at_ms,
                authors: holding.authors,
                woken: holding.woken,
                wake,
                prompt,
                closed,
                pane_facts: Some(pane_facts),
                stale: false,
            }
        })
        .collect()
}

/// Works out what each member here holds, while something reads it: tells the plugins here
/// each change, and each machine keeping a group with members here what changed there.
pub(super) fn look(shared: &Arc<Shared>, makers: &Makers, telling: &mut Telling) {
    let plugins = shared.plugins.any_running();
    let links = shared.peers.speaking(version::GROUP_HOME_STALLS);
    if !plugins && links.is_empty() {
        shared.messages().holdings.here.clear();
        *telling = Telling { epochs: std::mem::take(&mut telling.epochs), ..Telling::default() };
        return;
    }
    let panes = Panes::of(shared);
    let carried = shared.lock().take_carried_stalls();
    let homed = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return;
        }
        messages.holdings.carried.extend(carried);
        let mut now = here(&messages, &panes, makers);
        messages.holdings.stamp(&mut now);
        let mut homed: HashMap<String, BTreeMap<Key, Holding>> = HashMap::new();
        for entry in &now {
            if let Some(home) = messages.service.home_of(&entry.group) {
                homed.entry(home).or_default().insert(key_of(entry), entry.clone());
            }
        }
        let changed = messages.holdings.replace(now);
        if plugins {
            tell_plugins(&messages, changed);
        }
        homed
    };
    telling.tell(shared, &links, homed);
}

/// Whether anything reads what members here hold: a plugin here, or a linked machine whose
/// daemon runs plugins. Takes the links' lock, so never called with the messages' held.
pub(super) fn wanted(shared: &Shared) -> bool {
    shared.plugins.any_running() || !shared.peers.speaking(version::GROUP_HOME_STALLS).is_empty()
}

/// Takes in an entry, or the end of a replacement, that the machine at the other end of `peer`
/// sent of its members.
pub(super) fn received(shared: &Shared, peer: &Peer, frame: Frame) {
    let mut messages = shared.messages();
    let machine = peer.name.as_str();
    let changed = match frame {
        Frame::MemberHolding(frame) => {
            let entry = read(peer, &frame);
            let key = key_of(&entry);
            let entry = frame.holding.then_some(entry);
            messages.holdings.entry(machine, frame.epoch, key, entry).into_iter().collect()
        }
        Frame::MemberHoldingsEnd(end) => messages.holdings.ended(machine, end.epoch, end.count),
        _ => return,
    };
    tell_plugins(&messages, changed);
}

/// No link to `machine` is up any more: what it sent stays, stale.
pub(super) fn unlinked(messages: &mut Messages, machine: &str) {
    let changed = messages.holdings.unlinked(machine);
    tell_plugins(messages, changed);
}

/// Tells the plugins here of each changed entry.
fn tell_plugins(messages: &Messages, changed: Vec<Change>) {
    let Some(observer) = &messages.plugins else { return };
    for (group, member, holding) in changed {
        let owned = messages.service.home_of(&group).is_none();
        let holding = match holding {
            Some(holding) => serde_json::to_value(holding).unwrap_or_default(),
            None => serde_json::Value::Null,
        };
        let mut observation = Observation::new(
            Kind::MsgHolding,
            Subject::Group(group.clone()),
            crate::state_since::now_ms(),
        )
        .with("group", group)
        .with("member", member)
        .with("holding", holding);
        observation.owned = owned;
        observer.push(observation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(member: &str, first: u64) -> Holding {
        Holding { member: member.to_string(), group: "g".to_string(), first, ..Holding::default() }
    }

    #[test]
    fn a_replacement_answers_what_began_changed_and_ended() {
        let mut holdings = Holdings::default();
        let began = holdings.replace(vec![held("a", 1), held("b", 1)]);
        assert_eq!(began.len(), 2);
        assert!(holdings.replace(vec![held("a", 1), held("b", 1)]).is_empty(), "nothing moved");

        let changed = holdings.replace(vec![held("a", 2)]);
        assert_eq!(
            changed,
            [
                ("g".to_string(), "a".to_string(), Some(held("a", 2))),
                ("g".to_string(), "b".to_string(), None),
            ]
        );
        assert_eq!(holdings.entries(), [held("a", 2)]);
    }

    #[test]
    fn a_wake_reads_as_the_furthest_it_got() {
        let waking = |pending, rung, unsent, held| Waking { pending, rung, unsent, held };
        assert_eq!(waking(false, false, false, None).state(), WakeState::None);
        assert_eq!(waking(true, false, false, None).state(), WakeState::Pending);
        assert_eq!(waking(true, false, false, Some(Held::Draft)).state(), WakeState::Held);
        assert_eq!(waking(false, false, false, Some(Held::Draft)).state(), WakeState::None);
        assert_eq!(waking(true, true, false, None).state(), WakeState::Rung);
        assert_eq!(waking(true, true, true, None).state(), WakeState::Unsent);
    }

    fn members(holdings: &Holdings) -> Vec<(String, u64, bool)> {
        let entries = holdings.entries();
        entries.into_iter().map(|entry| (entry.member, entry.first, entry.stale)).collect()
    }

    #[test]
    fn a_new_link_invalidates_a_guard_even_if_its_revision_matches() {
        let mut holdings = Holdings::default();
        let guard = HoldingGuard {
            group: "g".to_string(),
            member: "a".to_string(),
            first: 1,
            revision: 5,
            epoch: 10,
            stale: false,
        };
        let entry = Holding {
            pane_facts: Some(HoldingPane { revision: 5, ..HoldingPane::default() }),
            ..held("a", 1)
        };
        holdings.replace(vec![entry]);
        holdings.sent_epochs.insert("far".to_string(), 10);
        assert!(holdings.local_matches(&guard, Some("far")).is_some());

        holdings.sent_epochs.insert("far".to_string(), 20);
        assert!(holdings.local_matches(&guard, Some("far")).is_none());
        let current = HoldingGuard { epoch: 20, ..guard };
        assert!(holdings.local_matches(&current, Some("far")).is_some());
    }

    #[test]
    fn a_holding_revision_changes_only_with_the_facts() {
        let mut holdings = Holdings::default();
        let mut entries = [Holding { pane_facts: Some(HoldingPane::default()), ..held("a", 1) }];
        holdings.stamp(&mut entries);
        assert_eq!(holdings.replace(entries.to_vec()).len(), 1);
        holdings.stamp(&mut entries);
        assert!(holdings.replace(entries.to_vec()).is_empty());
        entries[0].pane_facts.as_mut().unwrap().activity = Some(Activity::Working);
        holdings.stamp(&mut entries);
        assert_eq!(entries[0].pane_facts.as_ref().unwrap().revision, 2);
        assert_eq!(holdings.replace(entries.to_vec()).len(), 1);
    }

    #[test]
    fn a_partial_reconnect_cannot_replace_a_confirmed_holding() {
        let mut holdings = Holdings::default();
        let key = || ("g".to_string(), "a".to_string());
        holdings.entry("far", 10, key(), Some(held("a", 1)));
        holdings.ended("far", 10, 1);
        holdings.unlinked("far");

        assert!(holdings.entry("far", 20, key(), Some(held("a", 2))).is_none());
        assert_eq!(members(&holdings), [("a".to_string(), 1, true)]);
        assert!(holdings.ended("far", 20, 2).is_empty(), "one entry of two arrived");
        assert_eq!(members(&holdings), [("a".to_string(), 1, true)]);

        holdings.unlinked("far");
        holdings.entry("far", 30, key(), Some(held("a", 3)));
        assert_eq!(
            holdings.ended("far", 30, 1),
            [("g".to_string(), "a".to_string(), Some(held("a", 3)))]
        );
        assert_eq!(members(&holdings), [("a".to_string(), 3, false)]);
        assert_eq!(
            holdings.entry("far", 30, key(), Some(held("a", 4))),
            Some(("g".to_string(), "a".to_string(), Some(held("a", 4))))
        );
    }

    #[test]
    fn a_machines_replacement_drops_what_it_no_longer_sent_once_it_ends() {
        let mut holdings = Holdings::default();
        let key = |member: &str| ("g".to_string(), member.to_string());
        holdings.entry("far", 10, key("a"), Some(held("a", 1)));
        holdings.entry("far", 10, key("b"), Some(held("b", 1)));
        assert_eq!(holdings.ended("far", 10, 2).len(), 2);

        // The link came up again: only `a` still holds.
        assert!(holdings.entry("far", 20, key("a"), Some(held("a", 1))).is_none(), "unchanged");
        assert_eq!(holdings.ended("far", 20, 1), [("g".to_string(), "b".to_string(), None)]);
        assert_eq!(members(&holdings), [("a".to_string(), 1, false)]);

        // Left over from the replacement before.
        assert!(holdings.entry("far", 10, key("c"), Some(held("c", 1))).is_none());
        let removed = holdings.entry("far", 20, key("a"), None);
        assert_eq!(removed, Some(("g".to_string(), "a".to_string(), None)));
        assert!(members(&holdings).is_empty());
    }

    #[test]
    fn a_replacement_cut_short_replaces_nothing_and_an_unlinked_machines_entries_go_stale() {
        let mut holdings = Holdings::default();
        let key = |member: &str| ("g".to_string(), member.to_string());
        holdings.entry("far", 10, key("a"), Some(held("a", 1)));
        holdings.ended("far", 10, 1);
        // A replacement begun and cut short, then another begun.
        holdings.entry("far", 20, key("b"), Some(held("b", 1)));
        holdings.entry("far", 30, key("b"), Some(held("b", 2)));
        assert!(holdings.ended("far", 20, 1).is_empty(), "superseded");
        assert_eq!(members(&holdings), [("a".to_string(), 1, false)]);

        let stale = holdings.unlinked("far");
        assert_eq!(stale.len(), 1);
        assert!(members(&holdings).iter().all(|(_, _, stale)| *stale));
        assert!(holdings.unlinked("far").is_empty(), "told once");
    }

    #[test]
    fn a_replacement_of_nothing_drops_everything_sent_before() {
        let mut holdings = Holdings::default();
        let key = |member: &str| ("g".to_string(), member.to_string());
        holdings.entry("far", 10, key("a"), Some(held("a", 1)));
        holdings.ended("far", 10, 1);
        holdings.unlinked("far");

        // The member read while the link was down, so the next link sends only the end.
        assert_eq!(holdings.ended("far", 20, 0), [("g".to_string(), "a".to_string(), None)]);
        assert!(members(&holdings).is_empty());
        assert!(holdings.ended("far", 15, 0).is_empty(), "older");
    }
}
