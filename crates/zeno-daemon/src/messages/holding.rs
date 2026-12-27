//! What each member of a group holds unread, as a plugin reads it in `zeno.holding()` and hears
//! of in `msg.holding` (`docs/lua-plugins.md`, section 9; `docs/contracts.md`, section 5.3).
//!
//! Worked out on the doorbell's thread after its parents look, since whether a member's parent
//! will hear of it is that thread's to know. A member's own daemon is the only one that can work
//! it out, so it also sends each entry for a group kept on another machine to that machine, as
//! `MemberHolding` frames on the plugins' thread for it: on a link coming up, every entry under a
//! new epoch and then `MemberHoldingsEnd`, and after that each change. The group's home keeps
//! them beside its own members' and marks them stale while no link to their machine is up. All
//! of it runs only while something reads it: a plugin here, or a linked machine whose daemon
//! runs plugins.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};

use proto::member_holding::{
    PaneClosed, PaneFacts, PromptDiagnosis as WireDiagnosis, PromptRead as WirePrompt,
    WakeState as WireWake,
};
use proto::peer_frame::Frame;
use proto::{MemberHolding, MemberHoldingsEnd};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::version;
use zeno_lua::host::{
    Activity, Closed, HeldGrid, Holding, HoldingDelivery, Kind, Observation, PromptDiagnosis,
    PromptRead, Subject, WakeState,
};
use zeno_msg::{Peer, Presence, Ringable};
use zeno_verbs::{Holding as HoldingGuard, HoldingRevision};

use super::doorbell::{self, Held};
use super::parents::{self, Parents};
use super::peer::Link;
use super::presence::{Panes, Seen};
use super::prompt::Unseen;
use super::{Messages, words};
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
    pending: bool,
    /// Of those, a ring typed into its prompt that it has not yet taken.
    rung: bool,
    /// A ring for it the doorbell gave up on sits in its prompt, typed and not sent.
    unsent: bool,
    /// What held the doorbell's last look to ring its pane, if anything did.
    held: Option<Held>,
    pub(super) compaction: Option<&'static str>,
    /// Whether it may ring its agent at work, rather than once it is idle.
    pub(super) at_work: bool,
}

impl Waking {
    pub(super) fn of(
        messages: &Messages,
        holding: &zeno_msg::Holding,
        seen: Option<&Seen>,
    ) -> Waking {
        let (name, group) = (&holding.name, &holding.group);
        Waking {
            pending: messages.wakes_for(name, group),
            rung: messages.rung.iter().any(|rung| rung.is_for(name, group)),
            unsent: messages
                .left
                .get(&holding.pane)
                .is_some_and(|left| left.is_unsent_ring_for(name, group)),
            held: messages.held.get(&holding.pane).cloned(),
            compaction: seen.and_then(doorbell::compaction_before_wake),
            at_work: messages.rings_at_work(name, group),
        }
    }

    pub(super) fn state(&self) -> WakeState {
        if self.unsent {
            WakeState::Unsent
        } else if self.rung {
            WakeState::Rung
        } else if self.pending && (self.held.is_some() || self.compaction.is_some()) {
            WakeState::Held
        } else if self.pending {
            WakeState::Pending
        } else {
            WakeState::None
        }
    }

    pub(super) fn held_reason(&self, seen: Option<&Seen>) -> Option<String> {
        if self.state() != WakeState::Held {
            return None;
        }
        let prompt = self.held.as_ref().map(|held| {
            super::stalls::held_reason(
                held,
                seen.map(|seen| {
                    let grid = seen.io.grid();
                    (grid.cols, grid.rows)
                }),
            )
        });
        match (self.compaction, prompt) {
            (Some(queued), Some(prompt)) => {
                Some(format!("{queued}. The agent cannot take it while {prompt}"))
            }
            (Some(queued), None) => Some(queued.to_string()),
            (None, prompt) => prompt,
        }
    }
}

/// What members hold, as the plugins here were last told: this daemon's own, and those other
/// machines sent of groups kept here.
#[derive(Debug, Default)]
pub(super) struct Holdings {
    here: BTreeMap<Key, Holding>,
    /// Each close a machine sent, by its own stamp for the close, with the time this daemon
    /// placed it at.
    placed_closes: BTreeMap<(String, Key), (u64, u64)>,
    revision: u64,
    sent_epochs: HashMap<String, u64>,
    /// By machine, as this daemon calls it.
    from: BTreeMap<String, FromMachine>,
}

/// What one machine sent of its members, in this daemon's names.
#[derive(Debug, Default)]
struct FromMachine {
    newest_link: u64,
    instance: u64,
    /// The newest completed snapshot. Deltas use its epoch until the link reconnects.
    epoch: u64,
    entries: BTreeMap<Key, Holding>,
    replacement: Option<Replacement>,
}

#[derive(Debug)]
struct Replacement {
    instance: u64,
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
        let Some((_, machine)) = zeno_msg::split_machine(&guard.member) else {
            return self.local_matches(guard, None);
        };
        let from = self.from.get(machine)?;
        let entry = from.entries.get(&(guard.group.clone(), guard.member.clone()))?;
        let revision = entry.revision?;
        (guard.first == entry.first
            && guard.revision == revision.change
            && guard.epoch == revision.link_generation
            && guard.member_instance == revision.member_instance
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
        let revision = entry.revision?;
        (!guard.stale
            && guard.epoch == epoch
            && guard.first == entry.first
            && guard.member_instance == revision.member_instance
            && guard.revision == revision.change)
            .then_some(entry)
    }

    fn stamp(&mut self, entries: &mut [Holding], instance: u64) {
        for entry in entries {
            let before = self.here.get(&key_of(entry));
            let mut revision = before.and_then(|held| held.revision).unwrap_or(HoldingRevision {
                member_instance: instance,
                ..HoldingRevision::default()
            });
            entry.revision = Some(revision);
            if before != Some(entry) {
                self.revision += 1;
                revision.change = self.revision;
                entry.revision = Some(revision);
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

    /// Two links may reach the same daemon. Only a new daemon can retire an unfinished snapshot
    /// regardless of its epoch.
    fn accepts_link(&mut self, machine: &str, link: u64, instance: u64) -> bool {
        let from = self.from.entry(machine.to_string()).or_default();
        let expected = from.replacement.as_ref().map_or(from.instance, |next| next.instance);
        if link < from.newest_link && instance != expected {
            return false;
        }
        if link > from.newest_link {
            from.newest_link = link;
            if instance != expected {
                from.replacement = None;
            }
        }
        true
    }

    /// Only deltas to a completed snapshot are visible immediately.
    fn entry(
        &mut self,
        machine: &str,
        instance: u64,
        epoch: u64,
        key: Key,
        entry: Option<Holding>,
    ) -> Option<Change> {
        let from = self.from.entry(machine.to_string()).or_default();
        if (instance == from.instance && epoch < from.epoch)
            || from
                .replacement
                .as_ref()
                .is_some_and(|next| instance == next.instance && epoch < next.epoch)
        {
            return None;
        }
        if instance != from.instance || epoch > from.epoch {
            if from
                .replacement
                .as_ref()
                .is_none_or(|next| next.instance != instance || next.epoch < epoch)
            {
                from.replacement = Some(Replacement { instance, epoch, entries: BTreeMap::new() });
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
    fn ended(&mut self, machine: &str, instance: u64, epoch: u64, count: u32) -> Vec<Change> {
        let from = self.from.entry(machine.to_string()).or_default();
        if instance == from.instance && epoch <= from.epoch {
            return Vec::new();
        }
        let entries = match &from.replacement {
            Some(next)
                if next.instance == instance
                    && next.epoch == epoch
                    && next.entries.len() == count as usize =>
            {
                from.replacement.take().expect("the replacement matched").entries
            }
            Some(next) if next.instance != instance || next.epoch >= epoch => return Vec::new(),
            _ if count == 0 => {
                from.replacement = None;
                BTreeMap::new()
            }
            _ => return Vec::new(),
        };
        let changed = holding_changes(&from.entries, &entries);
        from.instance = instance;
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

    /// Gives a close `entry` reports the time this daemon first placed it at, when `machine`
    /// already sent that close, which its own stamp for it, `sent_at_ms`, tells from another:
    /// each frame places it afresh, and would move it by however long the frame took to arrive.
    fn keep_known_close(
        &mut self,
        machine: &str,
        key: &Key,
        sent_at_ms: Option<u64>,
        entry: &mut Holding,
    ) {
        let slot = (machine.to_string(), key.clone());
        let (Some(closed), Some(sent_at_ms)) = (&mut entry.closed, sent_at_ms) else {
            self.placed_closes.remove(&slot);
            return;
        };
        match self.placed_closes.get(&slot) {
            Some(&(sent, placed)) if sent == sent_at_ms => closed.at_ms = placed,
            _ => {
                self.placed_closes.insert(slot, (sent_at_ms, closed.at_ms));
            }
        }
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
                (
                    told.epoch,
                    changes(&told.entries, &entries, told.epoch, shared.api.source().instance),
                )
            } else {
                let last = self.epochs.get(machine).copied().unwrap_or(0);
                let epoch = crate::clock::now_ms().max(last + 1);
                self.epochs.insert(machine.clone(), epoch);
                shared.messages().holdings.sent_epochs.insert(machine.clone(), epoch);
                let mut frames: Vec<Frame> = entries
                    .values()
                    .map(|entry| Frame::MemberHolding(wire(entry, epoch)))
                    .collect();
                let count = u32::try_from(frames.len()).unwrap_or(u32::MAX);
                frames.push(Frame::MemberHoldingsEnd(MemberHoldingsEnd {
                    epoch,
                    count,
                    member_instance: shared.api.source().instance,
                }));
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
    member_instance: u64,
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
            member_instance,
            ..MemberHolding::default()
        }));
    }
    frames
}

fn wire(entry: &Holding, epoch: u64) -> MemberHolding {
    let revision = entry.revision.expect("local holdings have a revision");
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
        parent_will_hear: !entry.delivery.parents.is_empty(),
        closed: entry.closed.as_ref().map(|closed| PaneClosed {
            by: closed.by.join(", "),
            at_ms: closed.at_ms,
            ms_ago: Some(crate::clock::now_ms().saturating_sub(closed.at_ms)),
        }),
        epoch,
        pane_facts: Some(wire_pane(&entry.delivery, revision.change)),
        held_kind: entry.delivery.held_kind.clone(),
        member_instance: revision.member_instance,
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

fn wire_pane(pane: &HoldingDelivery, revision: u64) -> PaneFacts {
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
        parents: pane.parents.clone(),
        grid: pane.grid.as_ref().map(|grid| proto::Grid {
            cols: grid.cols,
            rows: grid.rows,
            ..proto::Grid::default()
        }),
        zoomed_on: pane.zoomed_on.clone(),
        zoomed_more: pane.zoomed_more,
        prompt_diagnosis: pane.prompt_diagnosis.as_ref().map(|diagnosis| WireDiagnosis {
            rule: diagnosis.rule.clone(),
            shape: diagnosis.shape.clone(),
            title_shape: diagnosis.title_shape.clone(),
        }),
        revision,
        ..PaneFacts::default()
    }
}

fn read_pane(peer: &Peer, pane: &PaneFacts) -> HoldingDelivery {
    use proto::msg_answer::Activity as WireActivity;
    let activity = match pane.activity() {
        WireActivity::Unspecified => None,
        WireActivity::Working => Some(Activity::Working),
        WireActivity::Blocked => Some(Activity::Blocked),
        WireActivity::Idle => Some(Activity::Idle),
        WireActivity::Waiting => Some(Activity::Waiting),
        WireActivity::Stuck => Some(Activity::Stuck),
    };
    HoldingDelivery {
        activity,
        state_since_ms: pane.state_since_ms,
        agent_starting: pane.agent_starting,
        parents: pane.parents.iter().map(|name| peer.inward(name)).collect(),
        grid: pane.grid.as_ref().map(|grid| HeldGrid { cols: grid.cols, rows: grid.rows }),
        zoomed_on: pane.zoomed_on.clone(),
        zoomed_more: pane.zoomed_more,
        prompt_diagnosis: pane.prompt_diagnosis.as_ref().map(|diagnosis| PromptDiagnosis {
            rule: diagnosis.rule.clone(),
            shape: diagnosis.shape.clone(),
            title_shape: diagnosis.title_shape.clone(),
        }),
        drawn_ms_ago: None,
        held_kind: None,
    }
}

/// An entry `peer` sent, in this daemon's names, and with the time its pane closed on this
/// daemon's clock at `now_ms`.
fn read(peer: &Peer, frame: &MemberHolding, now_ms: u64) -> Holding {
    Holding {
        member: peer.inward(&frame.member),
        pane: Some(frame.pane.clone()).filter(|pane| !pane.is_empty()),
        group: peer.inward(&frame.group),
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
        closed: frame.closed.as_ref().map(|closed| Closed {
            by: closed
                .by
                .split(", ")
                .filter(|by| !by.is_empty())
                .map(|by| peer.inward(by))
                .collect(),
            // A daemon that sends no age is older. Its clock may be ahead of this one, and a
            // close placed after now would never be old enough to settle the holding.
            at_ms: closed.ms_ago.map_or(closed.at_ms.min(now_ms), |ago| now_ms.saturating_sub(ago)),
            callsign: None,
        }),
        revision: frame.pane_facts.as_ref().map(|pane| HoldingRevision {
            member_instance: frame.member_instance,
            link_generation: frame.epoch,
            change: pane.revision,
        }),
        delivery: HoldingDelivery {
            held_kind: frame.held_kind.clone(),
            ..frame
                .pane_facts
                .as_ref()
                .map_or_else(HoldingDelivery::default, |pane| read_pane(peer, pane))
        },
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
        let by = match (&close.by, &close.linked_author, close.asked) {
            (_, Some(author), true) => zeno_msg::Closer::AskedBy(author),
            (Some(by), _, true) => zeno_msg::Closer::Asked(by),
            (Some(by), _, false) => zeno_msg::Closer::TakenAs(by),
            (None, _, _) => zeno_msg::Closer::Nobody,
        };
        let saved = messages.service.pane_closed(&close.pane, by, close.at_ms);
        if let Some(by) = close.by.as_deref().filter(|_| close.asked) {
            bring_wakes_up_to_date(messages, by);
        }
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

/// Brings each wake queued for the agent in pane `by` up to date with what still wakes it, and
/// drops one that nothing does: a wake queued before the agent closed a pane may count only
/// Zeno's word about that pane, which no longer wakes it.
fn bring_wakes_up_to_date(messages: &mut Messages, by: &str) {
    let Messages { service, pending, .. } = messages;
    let closers = service.in_pane(by);
    pending.retain_mut(|wake| {
        if !closers.contains(&wake.name.as_str()) {
            return true;
        }
        let now = service.brought_up_to_date(wake);
        now.map(|now| *wake = now).is_some()
    });
}

/// Every member of a group this daemon holds a pane for, and what it holds unread.
fn here(messages: &Messages, panes: &Panes, parents: &Parents) -> Vec<Holding> {
    super::stalls::holding_members(messages, panes)
        .into_iter()
        .map(|holding| {
            let seen = panes.get(&holding.pane);
            let waking = Waking::of(messages, &holding, seen);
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
                .map(|closed| Closed {
                    by: closed.by.clone(),
                    at_ms: closed.at_ms,
                    callsign: messages.service.callsign_of(&holding.name).map(str::to_string),
                });
            let parents = parents::tells(&messages.service, panes, parents, &holding.pane);
            let (zoomed_on, zoomed_more) = panes.zoomed_on(&holding.pane);
            let delivery = HoldingDelivery {
                activity: seen.and_then(|seen| seen.activity).map(|activity| match activity {
                    zeno_msg::Activity::Working => Activity::Working,
                    zeno_msg::Activity::Blocked => Activity::Blocked,
                    zeno_msg::Activity::Idle => Activity::Idle,
                    zeno_msg::Activity::Waiting => Activity::Waiting,
                    zeno_msg::Activity::Stuck => Activity::Stuck,
                }),
                state_since_ms: seen.and_then(|seen| seen.blocked_since_ms.or(seen.state_since_ms)),
                agent_starting: doorbell == Ringable::AgentToCome,
                grid: seen.map(|seen| {
                    let grid = seen.io.grid();
                    HeldGrid { cols: u32::from(grid.cols), rows: u32::from(grid.rows) }
                }),
                zoomed_on: zoomed_on.map(str::to_string),
                zoomed_more,
                prompt_diagnosis: match &waking.held {
                    Some(Held::Unseen(_, diagnosis)) => Some(PromptDiagnosis {
                        rule: diagnosis.rule.clone(),
                        shape: diagnosis.shape.clone(),
                        title_shape: diagnosis.title.clone(),
                    }),
                    _ => None,
                },
                held_kind: if wake == WakeState::Held && waking.compaction.is_some() {
                    Some("compaction".to_string())
                } else {
                    waking.held.as_ref().map(|held| held.word().to_string())
                },
                parents,
                ..HoldingDelivery::default()
            };
            Holding {
                held_reason: if let Some(seen) = seen
                    && seen.activity == Some(zeno_msg::Activity::Blocked)
                {
                    seen.covered_by
                        .as_deref()
                        .map(|covered_by| super::stalls::at_a_dialog(Some(covered_by)))
                } else {
                    waking.held_reason(seen)
                },
                can_ring: matches!(doorbell, Ringable::Rings | Ringable::AgentToCome),
                member: holding.name,
                pane: Some(holding.pane),
                group: holding.group,
                first: holding.first,
                first_at_ms: holding.first_at_ms,
                authors: holding.authors,
                woken: holding.woken,
                wake,
                prompt,
                closed,
                delivery,
                revision: None,
                stale: false,
            }
        })
        .collect()
}

/// Works out what each member here holds, while something reads it: tells the plugins here
/// each change, and each machine keeping a group with members here what changed there. Returns
/// `true` when holdings were populated for running plugins.
pub(super) fn look(shared: &Arc<Shared>, parents: &Parents, telling: &mut Telling) -> bool {
    let plugins = shared.plugins.any_running();
    let links = shared.peers.speaking(version::GROUP_HOME_STALLS);
    if !plugins && links.is_empty() {
        shared.messages().holdings.here.clear();
        *telling = Telling { epochs: std::mem::take(&mut telling.epochs), ..Telling::default() };
        return false;
    }
    let panes = Panes::of(shared);
    let homed = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return false;
        }
        let mut now = here(&messages, &panes, parents);
        messages.holdings.stamp(&mut now, shared.api.source().instance);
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
    plugins
}

/// Whether anything reads what members here hold: a plugin here, or a linked machine whose
/// daemon runs plugins. Takes the links' lock, so never called with the messages' held.
pub(super) fn wanted(shared: &Shared) -> bool {
    shared.plugins.any_running() || !shared.peers.speaking(version::GROUP_HOME_STALLS).is_empty()
}

/// Takes in an entry, or the end of a replacement, that the machine at the other end of `peer`
/// sent of its members.
pub(super) fn received(shared: &Shared, link: &Link, frame: Frame) {
    let mut messages = shared.messages();
    let machine = link.peer.name.as_str();
    let changed = match frame {
        Frame::MemberHolding(frame)
            if messages.holdings.accepts_link(machine, link.number, frame.member_instance) =>
        {
            let mut entry = read(&link.peer, &frame, crate::clock::now_ms());
            let key = key_of(&entry);
            let sent_at_ms = frame.closed.as_ref().map(|closed| closed.at_ms);
            messages.holdings.keep_known_close(machine, &key, sent_at_ms, &mut entry);
            if let Some(closed) = &mut entry.closed {
                closed.callsign = messages.service.callsign_of(&entry.member).map(str::to_string);
            }
            let entry = frame.holding.then_some(entry);
            messages
                .holdings
                .entry(machine, frame.member_instance, frame.epoch, key, entry)
                .into_iter()
                .collect()
        }
        Frame::MemberHoldingsEnd(end)
            if messages.holdings.accepts_link(machine, link.number, end.member_instance) =>
        {
            messages.holdings.ended(machine, end.member_instance, end.epoch, end.count)
        }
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
        let mut observation =
            Observation::new(Kind::MsgHolding, Subject::Group(group), crate::clock::now_ms())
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
        let waking = |pending, rung, unsent, held| Waking {
            pending,
            rung,
            unsent,
            held,
            compaction: None,
            at_work: false,
        };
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
            member_instance: 1,
            stale: false,
        };
        let entry = Holding {
            revision: Some(HoldingRevision { member_instance: 1, link_generation: 0, change: 5 }),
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
    fn a_member_restart_invalidates_the_previous_runs_guard() {
        let mut holdings = Holdings::default();
        let mut guard = HoldingGuard {
            group: "g".into(),
            member: "a@far".into(),
            first: 1,
            revision: 5,
            epoch: 10,
            member_instance: 7,
            stale: false,
        };
        let mut entry = held("a@far", 1);
        for instance in [7, 8] {
            entry.revision =
                Some(HoldingRevision { member_instance: instance, link_generation: 10, change: 5 });
            holdings.entry("far", instance, 10, key_of(&entry), Some(entry.clone()));
            assert_eq!(holdings.ended("far", instance, 10, 1).len(), 1);
            assert_eq!(holdings.expected(&guard).is_some(), instance == 7);
        }
        guard.member_instance = 8;
        assert_eq!(holdings.expected(&guard), Some(&entry));
    }

    #[test]
    fn a_holding_revision_changes_only_with_the_facts() {
        let mut holdings = Holdings::default();
        let mut entries = [held("a", 1)];
        holdings.stamp(&mut entries, 1);
        assert_eq!(holdings.replace(entries.to_vec()).len(), 1);
        holdings.stamp(&mut entries, 1);
        assert!(holdings.replace(entries.to_vec()).is_empty());
        entries[0].delivery.agent_starting = true;
        holdings.stamp(&mut entries, 1);
        assert_eq!(entries[0].revision.unwrap().change, 2);
        assert_eq!(holdings.replace(entries.to_vec()).len(), 1);
    }

    fn closed_at(peer: &Peer, at_ms: u64, ms_ago: Option<u64>, now_ms: u64) -> u64 {
        let frame = MemberHolding {
            member: "a".into(),
            group: "g".into(),
            closed: Some(PaneClosed { by: "a".into(), at_ms, ms_ago }),
            ..MemberHolding::default()
        };
        read(peer, &frame, now_ms).closed.expect("a close").at_ms
    }

    /// A far machine's clock can be hours off this one's, so a close is placed by its age.
    #[test]
    fn a_close_from_another_machine_is_placed_on_this_daemons_clock() {
        let peer = Peer { name: "far".into(), calls_us: "near".into() };
        let now_ms = 10_000_000;
        let hour_ms = 3_600_000;
        assert_eq!(closed_at(&peer, now_ms + hour_ms, Some(5_000), now_ms), now_ms - 5_000);
        assert_eq!(closed_at(&peer, now_ms - hour_ms, Some(5_000), now_ms), now_ms - 5_000);
        // From a daemon that sends no age, a close ahead of this clock is taken as now, so it
        // ages from here, and one behind it as sent.
        assert_eq!(closed_at(&peer, now_ms + hour_ms, None, now_ms), now_ms);
        assert_eq!(closed_at(&peer, now_ms - hour_ms, None, now_ms), now_ms - hour_ms);
    }

    #[test]
    fn a_close_sent_again_keeps_the_time_it_was_first_placed_at() {
        let mut holdings = Holdings::default();
        let key = || ("g".to_string(), "a".to_string());
        let closed = |by: &str, at_ms| Holding {
            closed: Some(Closed { by: vec![by.to_string()], at_ms, callsign: None }),
            ..held("a", 1)
        };
        let mut first = closed("a", 100);
        holdings.keep_known_close("far", &key(), Some(7_000), &mut first);
        assert_eq!(first.closed.unwrap().at_ms, 100);

        let mut again = closed("a", 160);
        holdings.keep_known_close("far", &key(), Some(7_000), &mut again);
        assert_eq!(again.closed.unwrap().at_ms, 100, "the same close keeps its place");
        // Closed again by the same closer, later by the far machine's clock: a new close.
        let mut later = closed("a", 900);
        holdings.keep_known_close("far", &key(), Some(9_000), &mut later);
        assert_eq!(later.closed.unwrap().at_ms, 900, "a different close is placed afresh");
    }

    #[test]
    fn a_partial_reconnect_cannot_replace_a_confirmed_holding() {
        let mut holdings = Holdings::default();
        let key = || ("g".to_string(), "a".to_string());
        holdings.entry("far", 1, 10, key(), Some(held("a", 1)));
        holdings.ended("far", 1, 10, 1);
        holdings.unlinked("far");

        assert!(holdings.entry("far", 1, 20, key(), Some(held("a", 2))).is_none());
        assert_eq!(members(&holdings), [("a".to_string(), 1, true)]);
        assert!(holdings.ended("far", 1, 20, 2).is_empty(), "one entry of two arrived");
        assert_eq!(members(&holdings), [("a".to_string(), 1, true)]);

        holdings.unlinked("far");
        holdings.entry("far", 1, 30, key(), Some(held("a", 3)));
        assert_eq!(
            holdings.ended("far", 1, 30, 1),
            [("g".to_string(), "a".to_string(), Some(held("a", 3)))]
        );
        assert_eq!(members(&holdings), [("a".to_string(), 3, false)]);
        assert_eq!(
            holdings.entry("far", 1, 30, key(), Some(held("a", 4))),
            Some(("g".to_string(), "a".to_string(), Some(held("a", 4))))
        );
    }

    #[test]
    fn a_machines_replacement_drops_what_it_no_longer_sent_once_it_ends() {
        let mut holdings = Holdings::default();
        let key = |member: &str| ("g".to_string(), member.to_string());
        holdings.entry("far", 1, 10, key("a"), Some(held("a", 1)));
        holdings.entry("far", 1, 10, key("b"), Some(held("b", 1)));
        assert_eq!(holdings.ended("far", 1, 10, 2).len(), 2);

        // The link came up again: only `a` still holds.
        assert!(holdings.entry("far", 1, 20, key("a"), Some(held("a", 1))).is_none(), "unchanged");
        assert_eq!(holdings.ended("far", 1, 20, 1), [("g".to_string(), "b".to_string(), None)]);
        assert_eq!(members(&holdings), [("a".to_string(), 1, false)]);

        // Left over from the replacement before.
        assert!(holdings.entry("far", 1, 10, key("c"), Some(held("c", 1))).is_none());
        let removed = holdings.entry("far", 1, 20, key("a"), None);
        assert_eq!(removed, Some(("g".to_string(), "a".to_string(), None)));
        assert!(members(&holdings).is_empty());
    }

    #[test]
    fn a_replacement_cut_short_replaces_nothing_and_an_unlinked_machines_entries_go_stale() {
        let mut holdings = Holdings::default();
        let key = |member: &str| ("g".to_string(), member.to_string());
        holdings.entry("far", 1, 10, key("a"), Some(held("a", 1)));
        holdings.ended("far", 1, 10, 1);
        // A replacement begun and cut short, then another begun.
        holdings.entry("far", 1, 20, key("b"), Some(held("b", 1)));
        holdings.entry("far", 1, 30, key("b"), Some(held("b", 2)));
        assert!(holdings.ended("far", 1, 20, 1).is_empty(), "superseded");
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
        holdings.entry("far", 1, 10, key("a"), Some(held("a", 1)));
        holdings.ended("far", 1, 10, 1);
        holdings.unlinked("far");

        // The member read while the link was down, so the next link sends only the end.
        assert_eq!(holdings.ended("far", 1, 20, 0), [("g".to_string(), "a".to_string(), None)]);
        assert!(members(&holdings).is_empty());
        assert!(holdings.ended("far", 1, 15, 0).is_empty(), "older");
    }

    #[test]
    fn an_empty_snapshot_from_a_restarted_member_retires_an_interrupted_snapshot() {
        let mut holdings = Holdings::default();
        let key = || ("g".to_string(), "a".to_string());
        assert!(holdings.accepts_link("far", 1, 1));
        holdings.entry("far", 1, 10, key(), Some(held("a", 1)));
        holdings.ended("far", 1, 10, 1);
        holdings.entry("far", 1, 20, key(), Some(held("a", 2)));
        assert_eq!(members(&holdings), [("a".to_string(), 1, false)]);

        assert!(holdings.accepts_link("far", 2, 2));
        assert_eq!(holdings.ended("far", 2, 1, 0), [("g".to_string(), "a".to_string(), None)]);
        assert!(!holdings.accepts_link("far", 1, 1), "the earlier reader is still open");
        assert!(members(&holdings).is_empty());
    }
}
