//! The machines linked to this daemon, as its API shows them (MIP-10, section 6; Fencil:
//! public-api-local-socket-and-cluster-relay, public-api-reads-every-linked-group): each one's
//! daemon, its state, its panes, and the groups kept there, as that daemon last said them over
//! the link.
//!
//! A group kept on a linked machine is followed rather than joined: this daemon keeps the far
//! daemon's account of it and passes on its events, and holds none of its posts, which a client
//! pages from the far daemon through `msg.history`. So a link that was down for however long
//! leaves nothing to fetch again here: the machine's catch-up says how far each group has got,
//! and a client pages what it lacks. A group this daemon holds a replica of, because a member
//! here joined it, is shown as that replica, by the messages topic, and not again here.
//!
//! A machine is learned from the far daemon's own API, which this daemon reads over the link
//! (`super::over_link`). Each read of it is a feed, and one feed at a time is taken for a
//! machine: a second link to it, from a second window, waits until the first ends, and anything
//! an ended feed still delivers is dropped, so traffic from an older link never reaches a client.
//!
//! Everything here is published under this module's own lock, which is taken before the hub's,
//! after the messages lock when both are held, and never while holding the session's lock.
//! Nothing here takes the messages lock.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use zeno_api as api;
use zeno_lua::host::{Kind, Observation, PanePlacement, PluginId, PluginIdentity, Subject};
use zeno_msg::Peer;

use super::followed;
use super::hub::{Api, Cause, Feed, Joining, Reach};
use crate::counted::{Counted, Counting};

/// Carries a request to a linked machine's daemon, and brings back its answer.
pub(crate) trait Carrier: Send + Sync + fmt::Debug {
    /// Sends `request` and waits for its answer. Every event the request caused there has been
    /// taken into this daemon's view before this returns.
    /// `carried` says who called an action or a command, which its request cannot.
    fn carry(
        &self,
        request: api::Request,
        cause: Cause,
        carried: Option<zeno_daemon_proto::CarriedAction>,
    ) -> Result<api::Answer, Lost>;
}

/// Why a carried request has no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Lost {
    /// It never left this daemon, so nothing happened there.
    NotSent(String),
    /// It was sent and its answer is lost, so it may have happened.
    Unknown(String),
}

/// A feed taken for a machine: which one, and the number that tells it from every other feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Feeding {
    pub(crate) machine: String,
    id: u64,
}

/// A linked machine's daemon, with the panes it last published and the pane its own groups say
/// each of its participants is, by the far daemon's names for them.
#[derive(Debug, Clone, Default)]
pub(crate) struct FarParticipants {
    pub(crate) daemon: String,
    pub(crate) panes: BTreeSet<String>,
    pub(crate) participant_panes: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub(crate) struct Linked {
    view: Counted<View>,
    next_feed: AtomicU64,
    #[cfg(test)]
    pub(crate) whereabouts_copied: AtomicU64,
}

#[derive(Debug, Default)]
struct View {
    /// By the daemon's identity.
    machines: BTreeMap<String, Known>,
    /// The groups this daemon holds replicas of, by the names it gives them, which the messages
    /// topic shows in place of a followed copy.
    replicated: BTreeSet<String>,
    links: BTreeMap<String, api::MachineLink>,
    unidentified_too_old: BTreeSet<String>,
}

/// A machine linked to this daemon, as last heard.
#[derive(Debug)]
struct Known {
    machine: api::Machine,
    /// The link it was last read over, which turns its names into this daemon's.
    peer: Peer,
    /// The groups kept there, by the far daemon's names for them, as it last said them.
    groups: BTreeMap<String, api::Group>,
    plugin_holdings: BTreeMap<String, Vec<api::PluginHolding>>,
    state: api::SourceState,
    unreachable_since_ms: Option<u64>,
    panes: BTreeMap<String, api::Pane>,
    /// Reopenable panes, newest last.
    closed: VecDeque<api::ReopenablePane>,
    /// Panes that its snapshot lacked while its daemon was bringing back those it had. One is closed
    /// if it is still missing once that is over.
    not_restored: BTreeSet<String>,
    /// Whether the far daemon reports pane lifecycle (`reopenable_panes` / `pane_forgotten`, API
    /// 0.11+). When false, plugins cannot learn when a closed pane is forgotten later.
    reports_lifecycle: bool,
    /// The feed whose news is taken, while one is.
    feed: Option<Taken>,
}

/// A feed taken for a machine.
#[derive(Debug)]
struct Taken {
    id: u64,
    carrier: Arc<dyn Carrier>,
    /// Its snapshot has been taken in. Until it has, no request is carried: the far daemon would
    /// answer one before this daemon had subscribed to the events it caused, and a client here
    /// would hear the answer first.
    caught_up: bool,
}

/// How many closed panes are remembered for each machine. Its own daemon remembers 64 for an
/// hour, and a reopen of one forgotten here is refused NOT_FOUND by this daemon.
const CLOSED_REMEMBERED: usize = zeno_daemon_proto::CLOSED_PANES_KEPT;

impl Known {
    fn tell_plugin_holdings(
        &self,
        hub: &Api,
        group: &str,
        before: &[api::PluginHolding],
        now: &[api::PluginHolding],
    ) {
        let Some(feed) = hub.plugin_feed() else { return };
        let group = self.peer.inward(group);
        let indexed = |rows: &[api::PluginHolding]| {
            rows.iter()
                .map(|row| ((row.plugin.clone(), row.member.clone()), row.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let before = indexed(before);
        let now = indexed(now);
        for (plugin, member) in before.keys().chain(now.keys()).collect::<BTreeSet<_>>() {
            let key = (plugin.clone(), member.clone());
            let after = now.get(&key);
            if before.get(&key) == after {
                continue;
            }
            let Ok(plugin) = PluginId::new(plugin) else { continue };
            let holding = after.map(|row| self.plugin_holding(&group, row));
            let holding = serde_json::to_value(holding).unwrap_or_default();
            let mut observation = Observation::new(
                Kind::MsgHolding,
                Subject::Group(group.clone()),
                crate::clock::now_ms(),
            )
            .with("member", self.peer.inward(member))
            .with("holding", holding)
            .only_for(&PluginIdentity::named(plugin));
            observation.owned = false;
            observation.own_holding = true;
            feed.push(observation);
        }
    }

    fn plugin_holding(&self, group: &str, row: &api::PluginHolding) -> zeno_lua::host::Holding {
        let mut holding = super::messages::plugin_holding(group, row);
        holding.member = self.peer.inward(&row.member);
        holding.authors = vec![self.peer.inward(&row.author)];
        holding.stale = self.state != api::SourceState::Current;
        holding
    }

    fn status(&self) -> api::SourceStatus {
        api::SourceStatus {
            source: self.machine.source.clone(),
            state: self.state.into(),
            unreachable_since_ms: self.unreachable_since_ms,
        }
    }

    fn source(&self) -> api::Source {
        self.machine.source.clone().unwrap_or_default()
    }

    fn set_state(&mut self, hub: &Api, state: api::SourceState, now_ms: u64) {
        let since = (state == api::SourceState::Unreachable)
            .then(|| self.unreachable_since_ms.unwrap_or(now_ms));
        if self.state == state && self.unreachable_since_ms == since {
            return;
        }
        let changed = self.state != state;
        self.state = state;
        self.unreachable_since_ms = since;
        if state == api::SourceState::Current {
            for pane in std::mem::take(&mut self.not_restored) {
                hub.type_waits.closed(&pane);
            }
        }
        if changed {
            say_machine_changed(
                hub,
                self.machine.source.as_ref().map(|source| source.daemon.as_str()),
                state,
                now_ms,
            );
        }
        hub.linked_source_changed(self.status());
    }

    /// Takes `now` as what the machine says of one of its panes, telling the hub when that is
    /// news.
    fn take(&mut self, hub: &Api, mut now: api::Pane, cause: Option<&Cause>) {
        if now.display_state() == api::DisplayState::Unspecified {
            now.set_display_state(super::panes::display_state(now.state()));
        }
        let source = now.source.clone().unwrap_or_else(|| self.source());
        let before = self.panes.insert(now.pane.clone(), now.clone());
        if self.not_restored.remove(&now.pane) {
            hub.type_waits.look_again(&now.pane);
        }
        if before
            .as_ref()
            .is_none_or(|before| before.harness != now.harness || before.directory != now.directory)
        {
            self.closed.retain(|closed| closed.pane != now.pane);
            if let Some(feed) = hub.plugin_feed() {
                feed.settings_changed();
            }
        }
        let news = before.as_ref().is_none_or(|before| super::panes::news(before, &now));
        if news
            && let Some(feed) = hub.plugin_feed()
            && crate::plugins::wants_pane_observation(feed, before.as_ref())
        {
            feed.push_batch(crate::plugins::pane_deltas::linked_change(
                before.as_ref(),
                crate::plugins::mirrored_pane(&now, &self.peer.name),
                crate::clock::now_ms(),
            ));
        }
        match before {
            None => hub.publish_from(&source, Feed::Linked, cause, || {
                api::event::Event::PaneAppeared(api::PaneAppeared { pane: Some(Box::new(now)) })
            }),
            Some(_) if news => {
                hub.publish_from(&source, Feed::Linked, cause, || {
                    api::event::Event::PaneChanged(api::PaneChanged { pane: Some(Box::new(now)) })
                });
            }
            Some(_) => {}
        }
    }

    /// The far daemon's account of one of its groups, made or changed, telling the hub when that
    /// is news and the group is not shown as a replica.
    fn take_group(
        &mut self,
        hub: &Api,
        replicated: &BTreeSet<String>,
        group: api::Group,
        cause: Option<&Cause>,
    ) {
        let before = self.groups.get(&group.group);
        let (made, news) = (before.is_none(), before != Some(&group));
        let replaced = before.is_some_and(|before| super::messages::replaced(before, &group));
        let shown = followed::group(&self.peer, &self.source().daemon, &group);
        self.groups.insert(group.group.clone(), group);
        if replicated.contains(&shown.group) || !news {
            return;
        }
        let source = self.source();
        if replaced {
            // Deleted and made again while the link was down: its log is another's.
            let name = shown.group.clone();
            hub.publish_from(&source, Feed::LinkedGroups, cause, || {
                api::event::Event::GroupDeleted(api::GroupDeleted { group: name })
            });
        }
        let event = if made || replaced {
            api::event::Event::GroupMade(api::GroupMade { group: Some(shown) })
        } else {
            api::event::Event::GroupChanged(api::GroupChanged { group: Some(shown) })
        };
        hub.publish_from(&source, Feed::LinkedGroups, cause, || event);
    }

    fn drop_group(
        &mut self,
        hub: &Api,
        replicated: &BTreeSet<String>,
        group: &str,
        cause: Option<&Cause>,
    ) {
        if self.groups.remove(group).is_none() {
            return;
        }
        let name = followed::name(&self.peer, group);
        if !replicated.contains(&name) {
            hub.publish_from(&self.source(), Feed::LinkedGroups, cause, || {
                api::event::Event::GroupDeleted(api::GroupDeleted { group: name })
            });
        }
    }

    /// An entry of one of its groups. The far daemon says nothing else when an entry moves a
    /// group's latest, so the group's account here moves with it.
    fn logged(
        &mut self,
        hub: &Api,
        replicated: &BTreeSet<String>,
        group: &str,
        entry: api::Entry,
        cause: Option<&Cause>,
    ) {
        let Some(kept) = self.groups.get_mut(group) else { return };
        kept.latest = kept.latest.max(entry.number);
        let name = followed::name(&self.peer, group);
        if replicated.contains(&name) {
            return;
        }
        let entry = followed::entry(&self.peer, entry);
        if let Some(feed) = hub.plugin_feed() {
            crate::plugins::message_posted(feed, &name, &entry, false, crate::clock::now_ms());
        }
        hub.publish_from(&self.source(), Feed::LinkedGroups, cause, || {
            api::event::Event::Logged(api::Logged { group: name, entry: Some(entry) })
        });
    }

    /// Every group the machine keeps, from its snapshot: what changed since it was last heard is
    /// told, and a group made meanwhile arrives with how far it has got, for a client to page.
    fn caught_up_groups(
        &mut self,
        hub: &Api,
        replicated: &BTreeSet<String>,
        groups: Vec<api::Group>,
    ) {
        let daemon = self.source().daemon;
        let groups: BTreeMap<String, api::Group> = groups
            .into_iter()
            .filter(|group| group.home.as_ref().is_some_and(|home| home.daemon == daemon))
            .map(|group| (group.group.clone(), group))
            .collect();
        let gone: Vec<String> =
            self.groups.keys().filter(|name| !groups.contains_key(*name)).cloned().collect();
        for group in gone {
            self.drop_group(hub, replicated, &group, None);
        }
        for group in groups.into_values() {
            self.take_group(hub, replicated, group, None);
        }
    }

    fn drop_pane(&mut self, hub: &Api, close: api::PaneClosed, cause: Option<&Cause>) {
        if let Some(gone) = self.panes.remove(&close.pane) {
            if let Some(feed) = hub.plugin_feed()
                && feed.wants(Kind::PaneClosed)
            {
                let closed = crate::plugins::pane_deltas::linked_close(
                    crate::plugins::mirrored_pane(&gone, &self.peer.name),
                    crate::clock::now_ms(),
                    close.reason.as_deref(),
                    close.by.as_deref(),
                );
                feed.push(Observation { forgetting_unreported: !self.reports_lifecycle, ..closed });
            }
            if close.reopenable != Some(false) {
                if self.closed.len() == CLOSED_REMEMBERED {
                    self.closed.pop_front();
                    if let Some(feed) = hub.plugin_feed() {
                        feed.settings_changed();
                    }
                }
                self.closed.push_back(
                    close
                        .reopenable_pane
                        .clone()
                        .unwrap_or_else(|| zeno_lua::host::reopenable(&gone, None, None)),
                );
            }
            let source = gone.source.unwrap_or_else(|| self.source());
            hub.publish_from(&source, Feed::Linked, cause, || api::event::Event::PaneClosed(close));
        }
    }

    fn report_forgotten(&self, hub: &Api, pane: String, now_ms: u64, cause: Option<&Cause>) {
        use zeno_lua::host::{Kind, Observation, Subject};

        if let Some(feed) = hub.plugin_feed() {
            feed.settings_changed();
            if feed.wants(Kind::PaneForgotten) {
                let observation =
                    Observation::new(Kind::PaneForgotten, Subject::Pane(pane.clone()), now_ms);
                feed.push(Observation { owned: false, ..observation });
            }
        }
        hub.publish_from(&self.source(), Feed::Linked, cause, || {
            api::event::Event::PaneForgotten(api::PaneForgotten { pane })
        });
    }
}

impl Known {
    /// Has whoever waits on one of the machine's panes look again.
    fn wake_waits(&self, hub: &Api) {
        for pane in self.panes.keys().chain(&self.not_restored) {
            hub.type_waits.look_again(pane);
        }
    }
}

impl Linked {
    fn view(&self) -> Counting<'_, View> {
        self.view.lock("daemon.api.linked")
    }

    /// How often what the linked machines said may have changed ([`Counted::changes`]).
    pub(crate) fn changes(&self) -> u64 {
        self.view.changes()
    }

    pub(crate) fn set_link(&self, hub: &Api, mut link: api::MachineLink) {
        let mut view = self.view();
        if let Some(before) = view.links.get(&link.name) {
            link.source.clone_from(&before.source);
            if *before == link {
                return;
            }
        }
        view.links.insert(link.name.clone(), link.clone());
        link_changed(hub, link, false);
    }

    pub(crate) fn remove_link(&self, hub: &Api, name: &str) {
        let mut view = self.view();
        view.unidentified_too_old.remove(name);
        let Some(link) = view.links.remove(name) else { return };
        if let Some(source) = &link.source
            && !view
                .links
                .values()
                .any(|link| link.source.as_ref().is_some_and(|other| other.daemon == source.daemon))
            && let Some(held) = view.machines.remove(&source.daemon)
        {
            held.wake_waits(hub);
            if let Some(feed) = hub.plugin_feed() {
                feed.settings_changed();
            }
            hub.publish_from(source, Feed::LinkedSources, None, || {
                api::event::Event::MachineRemoved(api::MachineRemoved {
                    source: Some(source.clone()),
                })
            });
        }
        link_changed(hub, link, true);
    }

    /// A link's read of a machine was welcomed by its daemon, `machine`. The feed it starts, or
    /// `None` while another feed of that machine is taken. `own` is this daemon's identity, which
    /// is never taken as another machine's.
    pub(crate) fn claim(
        &self,
        hub: &Api,
        machine: api::Machine,
        carrier: Arc<dyn Carrier>,
        peer: Peer,
        now_ms: u64,
        configured: Option<(&str, &AtomicBool)>,
    ) -> Option<Feeding> {
        let source = machine.source.as_ref()?;
        let identity = source.daemon.clone();
        if identity.is_empty() || identity == hub.source().daemon {
            return None;
        }
        let mut view = self.view();
        if let Some((name, stopped)) = configured {
            if stopped.load(Ordering::Acquire) {
                return None;
            }
            let link = view.links.get_mut(name)?;
            if link.source.as_ref() != Some(source) {
                link.source = Some(source.clone());
                link_changed(hub, link.clone(), false);
            }
        }
        view.unidentified_too_old.remove(&peer.name);
        let id = self.next_feed.fetch_add(1, Ordering::Relaxed) + 1;
        // Unspecified until the claim below says it is catching up, which tells the hub.
        let held = view.machines.entry(identity.clone()).or_insert_with(|| Known {
            machine: api::Machine::default(),
            peer: peer.clone(),
            groups: BTreeMap::new(),
            plugin_holdings: BTreeMap::new(),
            state: api::SourceState::Unspecified,
            unreachable_since_ms: None,
            panes: BTreeMap::new(),
            closed: VecDeque::new(),
            not_restored: BTreeSet::new(),
            reports_lifecycle: false,
            feed: None,
        });
        if held.feed.is_some() {
            return None;
        }
        held.feed = Some(Taken { id, carrier, caught_up: false });
        if held.peer != peer {
            // Linked under another name: its groups go under the old names, and its catch-up
            // makes them again under the new ones.
            let View { machines, replicated, .. } = &mut *view;
            let held = machines.get_mut(&identity).expect("inserted above");
            for group in std::mem::take(&mut held.groups).into_keys() {
                let name = followed::name(&held.peer, &group);
                if !replicated.contains(&name) {
                    hub.publish_from(&held.source(), Feed::LinkedGroups, None, || {
                        api::event::Event::GroupDeleted(api::GroupDeleted { group: name })
                    });
                }
            }
            held.peer = peer;
        }
        let held = view.machines.get_mut(&identity).expect("inserted above");
        if held.machine != machine {
            held.machine = machine.clone();
            let source = held.source();
            hub.publish_from(&source, api::Topic::Machines, None, || {
                api::event::Event::MachineChanged(api::MachineChanged { machine: Some(machine) })
            });
        }
        held.set_state(hub, api::SourceState::CatchingUp, now_ms);
        Some(Feeding { machine: identity, id })
    }

    /// The machine fed by `feeding`, while that feed is the one taken.
    fn fed<'a>(
        machines: &'a mut BTreeMap<String, Known>,
        feeding: &Feeding,
    ) -> Option<&'a mut Known> {
        machines
            .get_mut(&feeding.machine)
            .filter(|held| held.feed.as_ref().is_some_and(|taken| taken.id == feeding.id))
    }

    /// The machine's snapshot: `panes`, every one it runs, the groups it keeps when it said them,
    /// and its own `state`. Replaces what was held of it, telling the hub what changed.
    pub(crate) fn caught_up(
        &self,
        hub: &Api,
        feeding: &Feeding,
        snapshot: api::Snapshot,
        state: api::SourceState,
        now_ms: u64,
    ) {
        let mut view = self.view();
        let View { machines, replicated, .. } = &mut *view;
        let Some(held) = Self::fed(machines, feeding) else { return };
        // Read without its groups, it is followed for its panes alone, and shows none.
        held.caught_up_groups(hub, replicated, snapshot.groups);
        let old_holdings = std::mem::take(&mut held.plugin_holdings);
        held.plugin_holdings = snapshot
            .plugin_holdings
            .into_iter()
            .map(|group| (group.group, group.holdings))
            .collect();
        let panes: BTreeMap<String, api::Pane> = snapshot
            .panes
            .into_iter()
            .filter(|pane| pane.source.as_ref().is_some_and(|s| s.daemon == feeding.machine))
            .map(|pane| (pane.pane.clone(), pane))
            .collect();
        let gone: Vec<String> =
            held.panes.keys().filter(|pane| !panes.contains_key(*pane)).cloned().collect();
        held.reports_lifecycle = snapshot.reopenable_panes.is_some();
        let reopenable = snapshot.reopenable_panes.map(|list| {
            let excess = list.panes.len().saturating_sub(CLOSED_REMEMBERED);
            list.panes
                .into_iter()
                .skip(excess)
                .filter(|closed| !panes.contains_key(&closed.pane))
                .map(|closed| api::ReopenablePane {
                    source: closed.source.or_else(|| Some(held.source())),
                    ..closed
                })
                .collect::<VecDeque<_>>()
        });
        let previously_closed = reopenable.as_ref().map(|_| std::mem::take(&mut held.closed));
        let mut closes: BTreeMap<_, _> = snapshot
            .recent_pane_closes
            .into_iter()
            .map(|close| (close.pane.clone(), close))
            .collect();
        for pane in &gone {
            let can_reopen =
                reopenable.as_ref().map(|closed| closed.iter().any(|closed| closed.pane == *pane));
            let mut close = closes.remove(pane).unwrap_or_else(|| api::PaneClosed {
                pane: pane.clone(),
                ..api::PaneClosed::default()
            });
            close.reopenable = can_reopen;
            held.drop_pane(hub, close, None);
            if state == api::SourceState::Restoring {
                held.not_restored.insert(pane.clone());
            } else {
                hub.type_waits.closed(pane);
            }
        }
        for pane in panes.into_values() {
            held.take(hub, pane, None);
        }
        if let (Some(reopenable), Some(previously_closed)) = (reopenable, previously_closed) {
            held.closed = reopenable;
            if previously_closed != held.closed
                && let Some(feed) = hub.plugin_feed()
            {
                feed.settings_changed();
            }
            let lost_open_panes =
                (state == api::SourceState::Current).then_some(gone).into_iter().flatten();
            for pane in
                previously_closed.into_iter().map(|closed| closed.pane).chain(lost_open_panes)
            {
                if !held.panes.contains_key(&pane)
                    && !held.closed.iter().any(|closed| closed.pane == pane)
                {
                    held.report_forgotten(hub, pane, now_ms, None);
                }
            }
        }
        held.set_state(hub, state, now_ms);
        for group in old_holdings.keys().chain(held.plugin_holdings.keys()).collect::<BTreeSet<_>>()
        {
            let before = old_holdings.get(group).map_or(&[][..], Vec::as_slice);
            let now = held.plugin_holdings.get(group).map_or(&[][..], Vec::as_slice);
            held.tell_plugin_holdings(hub, group, before, now);
        }
        if let Some(taken) = held.feed.as_mut() {
            taken.caught_up = true;
            for pane in held.panes.keys() {
                hub.type_waits.look_again(pane);
            }
        }
    }

    /// One of the machine's events, as its daemon sent it, which `cause` here caused. Anything
    /// from a feed no longer taken, or about another source, is dropped.
    pub(crate) fn heard(
        &self,
        hub: &Api,
        feeding: &Feeding,
        event: api::Event,
        cause: Option<&Cause>,
        now_ms: u64,
    ) {
        let mut view = self.view();
        let View { machines, replicated, .. } = &mut *view;
        let Some(held) = Self::fed(machines, feeding) else { return };
        let from_it = event.source.as_ref().is_some_and(|source| source.daemon == feeding.machine);
        if !from_it {
            return;
        }
        match event.event {
            Some(
                api::event::Event::PaneAppeared(api::PaneAppeared { pane: Some(pane) })
                | api::event::Event::PaneChanged(api::PaneChanged { pane: Some(pane) }),
            ) => {
                if pane.source.as_ref().is_some_and(|source| source.daemon == feeding.machine) {
                    held.take(hub, *pane, cause);
                }
            }
            Some(api::event::Event::PaneClosed(closed)) => {
                hub.type_waits.closed(&closed.pane);
                held.drop_pane(hub, closed, cause);
            }
            Some(api::event::Event::PaneForgotten(forgotten)) => {
                held.closed.retain(|closed| closed.pane != forgotten.pane);
                held.report_forgotten(hub, forgotten.pane, now_ms, cause);
            }
            Some(api::event::Event::SourceChanged(api::SourceChanged { status: Some(status) }))
                if status.source.as_ref().is_some_and(|s| s.daemon == feeding.machine) =>
            {
                held.set_state(hub, status.state(), now_ms);
            }
            Some(
                api::event::Event::GroupMade(api::GroupMade { group: Some(group) })
                | api::event::Event::GroupChanged(api::GroupChanged { group: Some(group) }),
            ) if group.home.as_ref().is_some_and(|home| home.daemon == feeding.machine) => {
                held.take_group(hub, replicated, group, cause);
            }
            Some(api::event::Event::GroupDeleted(deleted)) => {
                held.drop_group(hub, replicated, &deleted.group, cause);
            }
            Some(api::event::Event::Logged(api::Logged { group, entry: Some(entry) })) => {
                held.logged(hub, replicated, &group, entry, cause);
            }
            Some(api::event::Event::PluginHoldings(api::PluginHoldings { group, holdings })) => {
                let old = held.plugin_holdings.remove(&group).unwrap_or_default();
                if !holdings.is_empty() {
                    held.plugin_holdings.insert(group.clone(), holdings);
                }
                let now = held.plugin_holdings.get(&group).map_or(&[][..], Vec::as_slice);
                held.tell_plugin_holdings(hub, &group, &old, now);
            }
            Some(api::event::Event::PaneTypeEvent(event))
                if held.panes.contains_key(&event.pane) =>
            {
                super::type_events::tell(hub, &event, false);
                hub.publish_from(&held.source(), Feed::Linked, cause, || {
                    api::event::Event::PaneTypeEvent(event)
                });
            }
            // Published only by the daemon the verb was asked of, so each subscriber on either
            // machine hears it once: from its own daemon, or passed on here.
            Some(api::event::Event::IntentEnded(ended)) => {
                hub.publish_from(&held.source(), Feed::Linked, cause, || {
                    api::event::Event::IntentEnded(ended)
                });
            }
            _ => {}
        }
    }

    /// The link to `machine` is up and its daemon is too old to be read. A machine read before,
    /// from a newer daemon since replaced, says so in place of `unreachable`; one never read has
    /// no source here, so the plugin event has no daemon ID.
    pub(crate) fn too_old(&self, hub: &Api, machine: &str, now_ms: u64) {
        let mut view = self.view();
        if let Some(held) = view.machines.values_mut().find(|held| held.peer.name == machine) {
            held.set_state(hub, api::SourceState::TooOld, now_ms);
            held.wake_waits(hub);
        } else if view.unidentified_too_old.insert(machine.to_owned()) {
            say_machine_changed(hub, None, api::SourceState::TooOld, now_ms);
        }
    }

    /// The feed has ended: the machine reads as unreachable, and each of its panes with it, with
    /// what it was last doing, until another feed catches it up.
    pub(crate) fn lost(&self, hub: &Api, feeding: &Feeding, now_ms: u64) {
        let mut view = self.view();
        let Some(held) = Self::fed(&mut view.machines, feeding) else { return };
        held.feed = None;
        let panes: Vec<api::Pane> = held.panes.values().cloned().collect();
        for mut pane in panes {
            if pane.state() == api::PaneState::Unreachable {
                continue;
            }
            pane.last_state = pane.state;
            pane.set_state(api::PaneState::Unreachable);
            pane.state_since_ms = Some(now_ms);
            pane.set_state_source(api::StateSource::Link);
            pane.set_display_state(api::DisplayState::Unreachable);
            pane.set_display_state_source(api::StateSource::Link);
            pane.display_program_status_id = None;
            pane.in_reach = Some(false);
            pane.rest = None;
            pane.block = None;
            pane.wait = None;
            pane.unread_input = None;
            pane.asks = None;
            pane.pending.clear();
            held.take(hub, pane, None);
        }
        held.set_state(hub, api::SourceState::Unreachable, now_ms);
    }

    /// The linked machines' part of a subscription's snapshot, for a connection that hears
    /// `reach`, joining their feeds. One of these locks is held for the whole of it, so no change
    /// falls between a part and its feed.
    pub(crate) fn join(
        &self,
        hub: &Api,
        joining: &Joining,
        reach: Reach,
        topics: &BTreeSet<api::Topic>,
        snapshot: &mut api::Snapshot,
    ) {
        let view = self.view();
        let linked = reach == Reach::Linked;
        if topics.contains(&api::Topic::Machines) {
            snapshot.machines.push(hub.machine());
            if linked {
                snapshot.machines.extend(view.machines.values().map(|held| held.machine.clone()));
                snapshot.machine_links.extend(view.links.values().cloned());
                hub.join(joining, Feed::MachineLinks);
            }
            hub.join(joining, api::Topic::Machines);
        }
        if !linked {
            return;
        }
        snapshot.sources.extend(view.machines.values().map(Known::status));
        hub.join(joining, Feed::LinkedSources);
        if topics.contains(&api::Topic::Panes) {
            for held in view.machines.values() {
                snapshot.panes.extend(held.panes.values().cloned());
            }
            hub.join(joining, Feed::Linked);
        }
    }

    /// The followed groups' part of a subscription's snapshot, joining their feed: each group kept
    /// on a linked machine that this daemon holds no replica of. Called holding the messages lock,
    /// once the snapshot holds this daemon's own groups, so that a replica made or let go meanwhile
    /// is in one part or the other, and never both or neither.
    pub(crate) fn join_groups(&self, hub: &Api, joining: &Joining, snapshot: &mut api::Snapshot) {
        let view = self.view();
        for held in view.machines.values() {
            let daemon = held.source().daemon;
            let shown =
                held.groups.values().map(|group| followed::group(&held.peer, &daemon, group));
            snapshot.groups.extend(shown.filter(|group| !view.replicated.contains(&group.group)));
        }
        hub.join(joining, Feed::LinkedGroups);
    }

    /// The groups this daemon holds replicas of, `names`, before the messages topic tells of any
    /// replica made: a followed group that gained one is told gone first, and is never told of
    /// again while the replica lasts. Called holding the messages lock.
    pub(crate) fn replicas_gained(&self, hub: &Api, names: &BTreeSet<String>) {
        let mut view = self.view();
        let View { machines, replicated, .. } = &mut *view;
        let gained: BTreeSet<&String> = names.difference(replicated).collect();
        if gained.is_empty() {
            return;
        }
        for held in machines.values() {
            let source = held.source();
            for group in held.groups.keys() {
                let name = followed::name(&held.peer, group);
                if gained.contains(&name) {
                    hub.publish_from(&source, Feed::LinkedGroups, None, || {
                        api::event::Event::GroupDeleted(api::GroupDeleted { group: name.clone() })
                    });
                }
            }
        }
        replicated.extend(names.iter().cloned());
    }

    /// The groups this daemon holds replicas of, `names`, once the messages topic has told of
    /// every replica gone: a followed group whose replica went is told of again. Called holding
    /// the messages lock.
    pub(crate) fn replicas_lost(&self, hub: &Api, names: BTreeSet<String>) {
        let mut view = self.view();
        let View { machines, replicated, .. } = &mut *view;
        let lost: BTreeSet<&String> = replicated.difference(&names).collect();
        if lost.is_empty() {
            return;
        }
        for held in machines.values() {
            let source = held.source();
            for (group, kept) in &held.groups {
                if lost.contains(&followed::name(&held.peer, group)) {
                    let shown = followed::group(&held.peer, &source.daemon, kept);
                    hub.publish_from(&source, Feed::LinkedGroups, None, || {
                        api::event::Event::GroupMade(api::GroupMade { group: Some(shown) })
                    });
                }
            }
        }
        *replicated = names;
    }

    /// Where `msg.history` of `group`, as this daemon names it, is carried: the machine keeping
    /// it, and its name there. `None` for a group no linked machine keeps.
    pub(crate) fn group(&self, group: &str) -> Option<(Reaching, String)> {
        let view = self.view();
        view.machines.values().find_map(|held| {
            let kept = held.groups.keys().find(|name| followed::name(&held.peer, name) == group)?;
            Some((Reaching::of(held), kept.clone()))
        })
    }

    /// What the linked machine holding `pane` calls it.
    pub(crate) fn callsign(&self, pane: &str) -> Option<String> {
        self.view().machines.values().find_map(|held| held.panes.get(pane)?.callsign.clone())
    }

    /// Where a request about `pane` is carried: the machine holding it, and how to reach it while
    /// a feed of it is taken. `None` when no linked machine holds it.
    pub(crate) fn holding(&self, pane: &str) -> Option<Reaching> {
        let view = self.view();
        view.machines.values().find(|held| held.panes.contains_key(pane)).map(Reaching::of)
    }

    /// Where a `pane.reopen` of `pane`, by its id, is carried: the machine holding it, or the one
    /// it last closed on. A pane already reopened is still sent there, where a repeat of the
    /// reopen is answered from its operation id. `None` when no linked machine knows it.
    pub(crate) fn owner(&self, pane: &str) -> Option<Reaching> {
        let view = self.view();
        view.machines
            .values()
            .find(|held| {
                held.panes.contains_key(pane)
                    || held.closed.iter().any(|closed| closed.pane == pane)
            })
            .map(Reaching::of)
    }

    /// The machine, by its link's name, that a pane whose callsign was `callsign` closed on last.
    pub(crate) fn closed_as(&self, callsign: &str) -> Option<String> {
        let view = self.view();
        view.machines
            .values()
            .flat_map(|held| held.closed.iter().map(move |closed| (closed, held)))
            .filter(|(closed, _)| closed.callsign.as_deref() == Some(callsign))
            .max_by_key(|(closed, _)| closed.closed_at_ms)
            .map(|(_, held)| held.peer.name.clone())
    }

    /// Every closed pane a linked machine can still reopen, as last heard.
    pub(crate) fn reopenable(&self) -> Vec<api::ReopenablePane> {
        self.view().machines.values().flat_map(|held| held.closed.iter().cloned()).collect()
    }

    /// Whether the machine a link calls `name` is known to have closed `pane`, its id or its
    /// callsign as it closed.
    pub(crate) fn remembers_closed(&self, name: &str, pane: &str) -> bool {
        self.view()
            .machines
            .values()
            .filter(|held| held.peer.name == name)
            .flat_map(|held| &held.closed)
            .any(|closed| closed.pane == pane || closed.callsign.as_deref() == Some(pane))
    }

    /// What the linked machines last said of their panes and groups, as a plugin reads them, and
    /// how often that had changed by then. A group this daemon holds a copy of is in it too.
    pub(crate) fn plugin_world(&self) -> (u64, zeno_lua::host::World) {
        use zeno_lua::host::{Group, MachineStatus, World};

        let view = self.view();
        let mut world = World::default();
        let mut named = BTreeSet::new();
        for held in view.machines.values() {
            world.panes.extend(
                held.panes
                    .values()
                    .map(|pane| Arc::new(crate::plugins::mirrored_pane(pane, &held.peer.name))),
            );
            world.closed.extend(
                held.closed.iter().map(|closed| zeno_lua::host::ClosedPane {
                    record: closed.clone(),
                    owned: false,
                }),
            );
            for (group, rows) in &held.plugin_holdings {
                let group = held.peer.inward(group);
                for row in rows {
                    world
                        .plugin_holdings
                        .entry(row.plugin.clone())
                        .or_default()
                        .push(held.plugin_holding(&group, row));
                }
            }
            let daemon = held.source().daemon;
            for group in held.groups.values() {
                if named.insert(followed::name(&held.peer, &group.group)) {
                    let record = followed::group(&held.peer, &daemon, group);
                    world.groups.push(Arc::new(Group { record, owned: false }));
                }
            }
            world.machines.push(MachineStatus {
                daemon,
                name: held.peer.name.clone(),
                version: held.machine.version.clone(),
                state: held
                    .state
                    .as_str_name()
                    .trim_start_matches("SOURCE_STATE_")
                    .to_ascii_lowercase(),
            });
        }
        (view.changes(), world)
    }

    pub(crate) fn plugin_placements(&self) -> Vec<PanePlacement> {
        self.view()
            .machines
            .values()
            .flat_map(|known| {
                let closed = known.closed.iter().map(PanePlacement::from);
                known.panes.values().map(PanePlacement::from).chain(closed)
            })
            .collect()
    }

    pub(crate) fn pane_records(&self) -> Vec<(api::Pane, String)> {
        self.view()
            .machines
            .values()
            .flat_map(|held| held.panes.values().map(|pane| (pane.clone(), held.peer.name.clone())))
            .collect()
    }

    /// A linked machine's pane as its daemon last published it, and that machine's name.
    pub(crate) fn pane(&self, pane: &str) -> Option<(api::Pane, String)> {
        let view = self.view();
        view.machines
            .values()
            .find_map(|held| Some((held.panes.get(pane)?.clone(), held.peer.name.clone())))
    }

    /// The name of each linked machine whose panes are not known as they are now.
    pub(crate) fn out_of_reach(&self) -> Vec<String> {
        let view = self.view();
        let stale = view.machines.values().filter(|held| held.state != api::SourceState::Current);
        stale.map(|held| held.peer.name.clone()).collect()
    }

    /// The pane on a linked machine showing the conversation the daemon `daemon` keeps as `group`.
    pub(crate) fn conversation_pane(&self, daemon: &str, group: &str) -> Option<String> {
        let shows = |pane: &&api::Pane| {
            pane.conversation().is_some_and(|shown| shown.daemon == daemon && shown.group == group)
        };
        let view = self.view();
        let found = view.machines.values().find_map(|held| held.panes.values().find(shows));
        found.map(|pane| pane.pane.clone())
    }
    pub(crate) fn connected_pane(&self, pane: &str) -> Option<(api::Pane, Peer)> {
        self.view()
            .machines
            .values()
            .filter(|held| held.state == api::SourceState::Current)
            .find_map(|held| Some((held.panes.get(pane)?.clone(), held.peer.clone())))
    }

    /// What this daemon knows of where each linked machine's participants run, by the name the
    /// link gives the machine.
    pub(crate) fn whereabouts(&self) -> BTreeMap<String, FarParticipants> {
        #[cfg(test)]
        self.whereabouts_copied.fetch_add(1, Ordering::Relaxed);
        let view = self.view();
        let far = |(daemon, held): (&String, &Known)| {
            let panes = held.panes.keys().cloned().collect();
            let mut participant_panes = BTreeMap::new();
            for participant in held.groups.values().flat_map(|group| &group.participants) {
                if let Some(pane) = &participant.pane {
                    participant_panes.insert(participant.name.clone(), pane.clone());
                }
            }
            let known = FarParticipants { daemon: daemon.clone(), panes, participant_panes };
            (held.peer.name.clone(), known)
        };
        view.machines.iter().map(far).collect()
    }

    /// How to reach the linked machine the link calls `name`. `None` when none is linked.
    pub(crate) fn named(&self, name: &str) -> Option<Reaching> {
        self.view().machines.values().find(|held| held.peer.name == name).map(Reaching::of)
    }

    /// How to reach the linked machine whose daemon is `machine`, by its identity. `None` when
    /// none is linked.
    pub(crate) fn machine(&self, machine: &str) -> Option<Reaching> {
        self.view().machines.get(machine).map(Reaching::of)
    }
}

fn say_machine_changed(hub: &Api, daemon: Option<&str>, state: api::SourceState, at_ms: u64) {
    use zeno_lua::host::{Kind, Observation, Subject};
    let Some(feed) = hub.plugin_feed() else { return };
    if !feed.wants(Kind::MachineChanged) {
        return;
    }
    let state = state.as_str_name().trim_start_matches("SOURCE_STATE_").to_ascii_lowercase();
    let subject = daemon.map_or(Subject::None, |id| Subject::Machine(id.to_owned()));
    let mut observation =
        Observation::new(Kind::MachineChanged, subject, at_ms).with("state", state);
    if let Some(daemon) = daemon {
        observation = observation.with("daemon", daemon);
    }
    feed.push(Observation { owned: false, ..observation });
}

fn link_changed(hub: &Api, link: api::MachineLink, removed: bool) {
    hub.publish(Feed::MachineLinks, None, || {
        api::event::Event::MachineLinkChanged(api::MachineLinkChanged { link: Some(link), removed })
    });
}

/// A linked machine a request is for.
#[derive(Debug, Clone)]
pub(crate) struct Reaching {
    pub(crate) machine: api::Machine,
    /// Absent while its link is down, or its panes are still being caught up.
    pub(crate) carrier: Option<Arc<dyn Carrier>>,
    /// The link it was last read over, which turns its names into this daemon's.
    pub(crate) peer: Peer,
}

impl Reaching {
    fn of(held: &Known) -> Reaching {
        Reaching {
            machine: held.machine.clone(),
            peer: held.peer.clone(),
            carrier: held
                .feed
                .as_ref()
                .filter(|taken| taken.caught_up)
                .map(|taken| Arc::clone(&taken.carrier)),
        }
    }

    /// What to call the machine in a reason: its name, and its identity beside it.
    pub(crate) fn called(&self) -> String {
        let identity = self.machine.source.as_ref().map_or("", |s| s.daemon.as_str());
        if self.machine.name.is_empty() {
            identity.to_string()
        } else {
            format!("{} ({identity})", self.machine.name)
        }
    }

    /// Whether its daemon serves `request`, by its Welcome's features.
    pub(crate) fn serves(&self, request: &str) -> bool {
        self.machine
            .features
            .as_ref()
            .is_some_and(|features| features.requests.iter().any(|served| served == request))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use prost::Message;

    use super::*;
    use crate::clock;
    use crate::control::Outbox;

    #[derive(Debug)]
    struct Nowhere;

    impl Carrier for Nowhere {
        fn carry(
            &self,
            _: api::Request,
            _: Cause,
            _: Option<zeno_daemon_proto::CarriedAction>,
        ) -> Result<api::Answer, Lost> {
            Err(Lost::NotSent("nowhere".to_string()))
        }
    }

    fn hub() -> Arc<Api> {
        Api::new(api::Machine {
            source: Some(api::Source { daemon: "dnear".to_string(), instance: 1 }),
            name: "laptop".to_string(),
            ..api::Machine::default()
        })
    }

    fn far(instance: u64) -> api::Machine {
        api::Machine {
            source: Some(far_source(instance)),
            name: "devenv".to_string(),
            version: "0.31.0".to_string(),
            features: Some(api::Features {
                requests: vec!["pane.send".to_string()],
                ..api::Features::default()
            }),
        }
    }

    fn peer() -> Peer {
        Peer { name: "devenv".to_string(), calls_us: "laptop".to_string() }
    }

    fn caught_up(
        linked: &Linked,
        hub: &Api,
        feeding: &Feeding,
        panes: Vec<api::Pane>,
        groups: Option<Vec<api::Group>>,
        state: api::SourceState,
        now_ms: u64,
    ) {
        let snapshot =
            api::Snapshot { panes, groups: groups.unwrap_or_default(), ..api::Snapshot::default() };
        linked.caught_up(hub, feeding, snapshot, state, now_ms);
    }

    fn far_source(instance: u64) -> api::Source {
        api::Source { daemon: "dfar".to_string(), instance }
    }

    fn pane(id: &str, state: api::PaneState) -> api::Pane {
        let mut pane =
            api::Pane { pane: id.to_string(), source: Some(far_source(1)), ..api::Pane::default() };
        pane.set_state(state);
        pane
    }

    /// A client subscribed to `topics` on `hub`, whose snapshot has been read.
    fn subscribed(
        hub: &Api,
        linked: &Linked,
        topics: &[api::Topic],
    ) -> (UnixStream, api::Snapshot) {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        let connection = outbox.id;
        hub.open(outbox, Reach::Linked);
        theirs.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let joining = hub.begin(connection).unwrap();
        let topics: BTreeSet<api::Topic> = topics.iter().copied().collect();
        let mut snapshot = api::Snapshot::default();
        linked.join(hub, &joining, Reach::Linked, &topics, &mut snapshot);
        hub.go_live(&joining, String::new(), snapshot);
        let snapshot = match next(&mut theirs) {
            api::daemon_message::Message::Answer(api::Answer {
                detail: Some(api::answer::Detail::Snapshot(snapshot)),
                ..
            }) => snapshot,
            other => panic!("expected a snapshot, got {other:?}"),
        };
        (theirs, snapshot)
    }

    /// A client subscribed to the linked machines' panes and groups, whose snapshot has been read.
    fn following(hub: &Api, linked: &Linked) -> UnixStream {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        let connection = outbox.id;
        hub.open(outbox, Reach::Linked);
        theirs.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let joining = hub.begin(connection).unwrap();
        let topics: BTreeSet<api::Topic> = [api::Topic::Panes].into_iter().collect();
        let mut snapshot = api::Snapshot::default();
        linked.join(hub, &joining, Reach::Linked, &topics, &mut snapshot);
        linked.join_groups(hub, &joining, &mut snapshot);
        hub.go_live(&joining, String::new(), snapshot);
        next(&mut theirs);
        theirs
    }

    /// The next event about a group, past every other.
    fn next_about_groups(client: &mut UnixStream) -> api::event::Event {
        loop {
            let event = next_event(client);
            if matches!(
                event,
                api::event::Event::GroupMade(_)
                    | api::event::Event::GroupChanged(_)
                    | api::event::Event::GroupDeleted(_)
                    | api::event::Event::Logged(_)
            ) {
                return event;
            }
        }
    }

    fn kept(name: &str, held_after: u64, latest: u64) -> api::Group {
        api::Group {
            group: name.to_string(),
            home: Some(api::Home { daemon: "dfar".to_string(), machine: "far-host".to_string() }),
            held_after,
            latest,
            ..api::Group::default()
        }
    }

    fn named_in(event: &api::event::Event) -> (&'static str, String, u64) {
        match event {
            api::event::Event::GroupMade(api::GroupMade { group: Some(group) }) => {
                ("made", group.group.clone(), group.latest)
            }
            api::event::Event::GroupChanged(api::GroupChanged { group: Some(group) }) => {
                ("changed", group.group.clone(), group.latest)
            }
            api::event::Event::GroupDeleted(deleted) => ("deleted", deleted.group.clone(), 0),
            other => panic!("expected an event about a group, got {other:?}"),
        }
    }

    #[test]
    fn whoever_waits_on_a_pane_looks_again_once_its_machine_is_removed_or_too_old() {
        use crate::api::type_events::Woken;

        let (hub, linked) = (hub(), Linked::default());
        linked.set_link(
            &hub,
            api::MachineLink {
                name: "devenv".into(),
                state: api::MachineLinkState::Connected.into(),
                source: Some(far_source(1)),
                ..Default::default()
            },
        );
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 1_000, None).unwrap();
        let panes = vec![pane("there", api::PaneState::Idle)];
        caught_up(&linked, &hub, &feeding, panes, None, api::SourceState::Current, 1_000);
        let wait = hub.type_waits.on("there");
        linked.too_old(&hub, "devenv", 2_000);
        assert_eq!(wait.woken(clock::machine_now()), Some(Woken::LookAgain));
        linked.remove_link(&hub, "devenv");
        assert_eq!(wait.woken(clock::machine_now()), Some(Woken::LookAgain));
        assert!(linked.holding("there").is_none());
    }

    #[test]
    fn a_pane_its_daemon_is_still_restoring_is_closed_only_if_it_does_not_come_back() {
        use api::SourceState::{Current, Restoring};
        use api::event::Event;

        use crate::api::type_events::Woken;

        let (hub, linked) = (hub(), Linked::default());
        let claim = |instance| {
            linked.claim(&hub, far(instance), Arc::new(Nowhere), peer(), 1_000, None).unwrap()
        };
        let feeding = claim(1);
        let idle = |id: &str| pane(id, api::PaneState::Idle);
        caught_up(&linked, &hub, &feeding, vec![idle("back"), idle("lost")], None, Current, 1_000);
        let [back, lost] = ["back", "lost"].map(|pane| hub.type_waits.on(pane));
        let heard = |wait: &crate::api::type_events::Wait<'_>| wait.woken(clock::machine_now());
        linked.lost(&hub, &feeding, 2_000);

        let feeding = claim(2);
        caught_up(&linked, &hub, &feeding, Vec::new(), None, Restoring, 3_000);
        assert_eq!((heard(&back), heard(&lost)), (None, None));

        let source = Some(far_source(2));
        let says = |event| {
            let event =
                api::Event { source: source.clone(), event: Some(event), ..Default::default() };
            linked.heard(&hub, &feeding, event, None, 4_000);
        };
        let pane = Some(Box::new(api::Pane { source: source.clone(), ..idle("back") }));
        says(Event::PaneAppeared(api::PaneAppeared { pane }));
        assert_eq!((heard(&back), heard(&lost)), (Some(Woken::LookAgain), None));

        let status = api::SourceStatus {
            source: source.clone(),
            state: Current.into(),
            unreachable_since_ms: None,
        };
        says(Event::SourceChanged(api::SourceChanged { status: Some(status) }));
        assert_eq!((heard(&back), heard(&lost)), (None, Some(Woken::Closed)));
    }

    #[test]
    fn a_link_back_tells_what_changed_in_each_group_meanwhile() {
        let (hub, linked) = (hub(), Linked::default());
        let mut client = following(&hub, &linked);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let groups = vec![kept("busy", 0, 2), kept("redo", 0, 4), kept("quiet", 0, 1)];
        caught_up(&linked, &hub, &feeding, vec![], Some(groups), api::SourceState::Current, 6);
        for name in ["busy@devenv", "quiet@devenv", "redo@devenv"] {
            assert_eq!(named_in(&next_about_groups(&mut client)).1, name);
        }
        linked.lost(&hub, &feeding, 7);

        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 8, None).unwrap();
        let groups = vec![kept("busy", 0, 5), kept("redo", 4, 6), kept("quiet", 0, 1)];
        caught_up(&linked, &hub, &feeding, vec![], Some(groups), api::SourceState::Current, 9);
        let told: Vec<_> = (0..3).map(|_| named_in(&next_about_groups(&mut client))).collect();
        assert_eq!(
            told,
            [
                ("changed", "busy@devenv".to_string(), 5),
                ("deleted", "redo@devenv".to_string(), 0),
                ("made", "redo@devenv".to_string(), 6),
            ],
            "posts made meanwhile move latest, and a group made again is another group"
        );
    }

    #[test]
    fn a_machine_linked_again_under_another_name_renames_its_groups() {
        let (hub, linked) = (hub(), Linked::default());
        let mut client = following(&hub, &linked);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let groups = || Some(vec![kept("pair", 0, 2)]);
        caught_up(&linked, &hub, &feeding, vec![], groups(), api::SourceState::Current, 6);
        assert_eq!(named_in(&next_about_groups(&mut client)).1, "pair@devenv");
        linked.lost(&hub, &feeding, 7);

        let renamed = Peer { name: "box".to_string(), calls_us: "laptop".to_string() };
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), renamed, 8, None).unwrap();
        caught_up(&linked, &hub, &feeding, vec![], groups(), api::SourceState::Current, 9);
        assert_eq!(named_in(&next_about_groups(&mut client)), ("deleted", "pair@devenv".into(), 0));
        assert_eq!(named_in(&next_about_groups(&mut client)), ("made", "pair@box".into(), 2));
        assert!(linked.group("pair@devenv").is_none());
        assert_eq!(linked.group("pair@box").map(|(_, kept)| kept), Some("pair".to_string()));
    }

    #[test]
    fn a_machine_read_for_its_panes_alone_shows_no_groups() {
        let (hub, linked) = (hub(), Linked::default());
        let mut client = following(&hub, &linked);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let groups = Some(vec![kept("pair", 0, 2)]);
        caught_up(&linked, &hub, &feeding, vec![], groups, api::SourceState::Current, 6);
        assert_eq!(named_in(&next_about_groups(&mut client)).1, "pair@devenv");
        linked.lost(&hub, &feeding, 7);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 8, None).unwrap();
        caught_up(&linked, &hub, &feeding, vec![], None, api::SourceState::Current, 9);
        assert_eq!(named_in(&next_about_groups(&mut client)), ("deleted", "pair@devenv".into(), 0));
        assert!(linked.group("pair@devenv").is_none());
    }

    fn next(client: &mut UnixStream) -> api::daemon_message::Message {
        let frame = zeno_frame::read_frame_or_end(client, 1 << 24).unwrap().unwrap();
        api::DaemonMessage::decode(frame.as_slice()).unwrap().message.unwrap()
    }

    fn next_event(client: &mut UnixStream) -> api::event::Event {
        match next(client) {
            api::daemon_message::Message::Event(event) => event.event.unwrap(),
            other => panic!("expected an event, got {other:?}"),
        }
    }

    fn appeared(pane: api::Pane) -> api::Event {
        api::Event {
            source: pane.source.clone(),
            event: Some(api::event::Event::PaneAppeared(api::PaneAppeared {
                pane: Some(Box::new(pane)),
            })),
            ..api::Event::default()
        }
    }

    /// A machine read before, whose daemon was since replaced by one too old to be read, says
    /// so; a machine never read has no source to say it for.
    #[test]
    fn a_machine_read_before_says_its_daemon_is_now_too_old() {
        let (hub, linked) = (hub(), Linked::default());
        linked.too_old(&hub, "devenv", 4);
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Machines]);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        caught_up(&linked, &hub, &feeding, vec![], None, api::SourceState::Current, 6);
        linked.lost(&hub, &feeding, 7);
        linked.too_old(&hub, "devenv", 8);
        let last = std::iter::from_fn(|| match next_event(&mut client) {
            api::event::Event::SourceChanged(changed) => {
                let state = changed.status.unwrap().state();
                Some(state).filter(|state| *state != api::SourceState::TooOld)
            }
            _ => Some(api::SourceState::Unspecified),
        })
        .last();
        assert_eq!(last, Some(api::SourceState::Unreachable), "then too old, which ends the wait");
    }

    #[test]
    fn a_too_old_peer_is_told_even_before_its_source_is_known() {
        use zeno_lua::host::{Kind, Wanted};

        let (hub, linked) = (hub(), Linked::default());
        let feed = Arc::new(crate::plugins::Feed::new());
        let mut wanted = Wanted::NONE;
        wanted.add(Kind::MachineChanged);
        feed.set_wanted(wanted);
        hub.set_plugin_feed(Arc::clone(&feed));
        linked.too_old(&hub, "devenv", 4);
        linked.too_old(&hub, "devenv", 5);
        let events = feed.take(8);
        assert_eq!(events.len(), 1);
        let first = &events[0];
        assert_eq!(first.body["state"], "too_old");
        assert!(!first.body.contains_key("daemon"));
        assert!(!first.owned);

        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 6, None).unwrap();
        caught_up(&linked, &hub, &feeding, vec![], None, api::SourceState::Current, 7);
        linked.too_old(&hub, "devenv", 8);
        let events = feed.take(8);
        assert_eq!(events.last().unwrap().body["state"], "too_old");
        assert_eq!(events.last().unwrap().body["daemon"], far(1).source.unwrap().daemon);
    }

    #[test]
    fn a_machine_caught_up_shows_its_panes_and_reads_current() {
        let (hub, linked) = (hub(), Linked::default());
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Panes, api::Topic::Machines]);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        assert!(matches!(next_event(&mut client), api::event::Event::MachineChanged(_)));
        assert!(matches!(next_event(&mut client), api::event::Event::SourceChanged(_)));

        let working = pane("p1", api::PaneState::Working);
        caught_up(&linked, &hub, &feeding, vec![working], None, api::SourceState::Current, 6);
        match next_event(&mut client) {
            api::event::Event::PaneAppeared(appeared) => {
                let shown = appeared.pane.unwrap();
                assert_eq!(shown.pane, "p1");
                assert_eq!(shown.display_state(), api::DisplayState::Working);
            }
            other => panic!("expected the pane, got {other:?}"),
        }
        match next_event(&mut client) {
            api::event::Event::SourceChanged(changed) => {
                assert_eq!(changed.status.unwrap().state(), api::SourceState::Current);
            }
            other => panic!("expected the machine current, got {other:?}"),
        }

        let (_, snapshot) = subscribed(&hub, &linked, &[api::Topic::Panes, api::Topic::Machines]);
        assert_eq!(snapshot.machines.len(), 2, "this daemon and the linked one");
        assert_eq!(snapshot.panes.len(), 1);
        assert_eq!(snapshot.panes[0].display_state(), api::DisplayState::Working);
        let far_status = snapshot
            .sources
            .iter()
            .find(|status| status.source.as_ref().is_some_and(|source| source.daemon == "dfar"));
        assert_eq!(far_status.unwrap().state(), api::SourceState::Current);
    }

    #[test]
    fn a_linked_panes_queued_batch_keeps_the_record_it_announced() {
        use zeno_lua::host::{Kind, Wanted};

        let (hub, linked) = (hub(), Linked::default());
        let feed = Arc::new(crate::plugins::Feed::new());
        let mut wanted = Wanted::default();
        for kind in [Kind::PaneOpened, Kind::PaneChanged, Kind::PaneState] {
            wanted.add(kind);
        }
        feed.set_wanted(wanted);
        hub.set_plugin_feed(Arc::clone(&feed));
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let initial = pane("p1", api::PaneState::Idle);
        caught_up(&linked, &hub, &feeding, vec![initial], None, api::SourceState::Current, 6);
        assert_eq!(feed.take(1)[0].kind, Kind::PaneOpened);

        for (revision, state) in [(7, api::PaneState::Working), (8, api::PaneState::Blocked)] {
            let event = api::Event {
                source: Some(far_source(1)),
                event: Some(api::event::Event::PaneChanged(api::PaneChanged {
                    pane: Some(Box::new(pane("p1", state))),
                })),
                ..api::Event::default()
            };
            linked.heard(&hub, &feeding, event, None, revision);
        }
        let (live, _) = linked.pane("p1").unwrap();
        assert_eq!(live.state(), api::PaneState::Blocked);

        let first = feed.take(1);
        let [narrow, changed] = first.as_slice() else {
            panic!("expected the whole pane batch: {first:?}");
        };
        let record = narrow.linked_pane.as_ref().unwrap();
        assert!(Arc::ptr_eq(record, changed.linked_pane.as_ref().unwrap()));
        assert_eq!(record.record.state(), api::PaneState::Working);
        assert_eq!(record.record.source.as_ref(), Some(&far_source(1)));
        let second = feed.take(1);
        assert_eq!(second[0].linked_pane.as_ref().unwrap().record.state(), api::PaneState::Blocked);
    }

    #[test]
    fn a_lost_feed_leaves_each_pane_unreachable_with_what_it_was_doing() {
        let (hub, linked) = (hub(), Linked::default());
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let panes = vec![pane("p1", api::PaneState::Working), pane("p2", api::PaneState::Blocked)];
        caught_up(&linked, &hub, &feeding, panes, None, api::SourceState::Current, 6);

        linked.lost(&hub, &feeding, 7_000);
        let (_, snapshot) = subscribed(&hub, &linked, &[api::Topic::Panes]);
        let held: Vec<(api::PaneState, api::PaneState)> =
            snapshot.panes.iter().map(|pane| (pane.state(), pane.last_state())).collect();
        assert_eq!(
            held,
            [
                (api::PaneState::Unreachable, api::PaneState::Working),
                (api::PaneState::Unreachable, api::PaneState::Blocked),
            ]
        );
        let status = snapshot
            .sources
            .iter()
            .find(|status| status.source.as_ref().is_some_and(|source| source.daemon == "dfar"));
        let status = status.unwrap();
        assert_eq!(
            (status.state(), status.unreachable_since_ms),
            (api::SourceState::Unreachable, Some(7_000))
        );
        assert!(linked.holding("p1").unwrap().carrier.is_none(), "a request is not sent");
    }

    #[test]
    fn an_ended_feed_is_dropped_and_the_next_one_catches_the_machine_up() {
        let (hub, linked) = (hub(), Linked::default());
        let first = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        assert!(
            linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).is_none(),
            "a second link to the same machine waits while the first feeds it"
        );
        caught_up(
            &linked,
            &hub,
            &first,
            vec![pane("p1", api::PaneState::Idle)],
            None,
            api::SourceState::Current,
            6,
        );
        linked.lost(&hub, &first, 7);

        let second = linked.claim(&hub, far(2), Arc::new(Nowhere), peer(), 8, None).unwrap();
        let (mut client, snapshot) = subscribed(&hub, &linked, &[api::Topic::Panes]);
        assert_eq!(snapshot.panes.len(), 1);
        linked.heard(&hub, &first, appeared(pane("old", api::PaneState::Working)), None, 9);
        let mut replaced = pane("p1", api::PaneState::Working);
        replaced.source = Some(far_source(2));
        caught_up(&linked, &hub, &second, vec![replaced], None, api::SourceState::Current, 10);

        match next_event(&mut client) {
            api::event::Event::PaneChanged(changed) => {
                let pane = changed.pane.unwrap();
                assert_eq!((pane.pane.as_str(), pane.state()), ("p1", api::PaneState::Working));
                assert_eq!(pane.source, Some(far_source(2)), "from the daemon's new run");
            }
            other => panic!("the old feed's pane reached the client: {other:?}"),
        }
        assert!(linked.holding("old").is_none(), "the old feed's news was dropped");
    }

    #[test]
    fn a_pane_gone_while_the_link_was_down_closes_when_the_machine_catches_up() {
        let (hub, linked) = (hub(), Linked::default());
        let feed = Arc::new(crate::plugins::Feed::new());
        let mut wanted = zeno_lua::host::Wanted::NONE;
        wanted.add(Kind::PaneClosed);
        feed.set_wanted(wanted);
        hub.set_plugin_feed(Arc::clone(&feed));
        let first = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let panes = vec![pane("p1", api::PaneState::Idle), pane("p2", api::PaneState::Idle)];
        caught_up(&linked, &hub, &first, panes, None, api::SourceState::Current, 6);
        linked.lost(&hub, &first, 7);
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Panes]);

        let second = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 8, None).unwrap();
        let _ = next_event(&mut client);
        let close = api::PaneClosed {
            pane: "p1".into(),
            reason: Some("exited".into()),
            by: None,
            reopenable: Some(false),
            reopenable_pane: None,
        };
        linked.caught_up(
            &hub,
            &second,
            api::Snapshot {
                panes: vec![pane("p2", api::PaneState::Idle)],
                recent_pane_closes: vec![close.clone()],
                reopenable_panes: Some(api::ReopenablePanes::default()),
                ..api::Snapshot::default()
            },
            api::SourceState::Current,
            9,
        );
        match next_event(&mut client) {
            api::event::Event::PaneClosed(closed) => assert_eq!(closed, close),
            other => panic!("expected p1 closed, got {other:?}"),
        }
        let observations = feed.take(8);
        assert_eq!(observations[0].body["reason"], "exited");
        match next_event(&mut client) {
            api::event::Event::PaneChanged(changed) => {
                let pane = changed.pane.unwrap();
                assert_eq!((pane.pane.as_str(), pane.state()), ("p2", api::PaneState::Idle));
            }
            other => panic!("expected p2 reachable again, got {other:?}"),
        }
    }

    #[test]
    fn a_connection_from_a_peer_hears_this_daemon_alone() {
        let (hub, linked) = (hub(), Linked::default());
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        caught_up(
            &linked,
            &hub,
            &feeding,
            vec![pane("p1", api::PaneState::Idle)],
            None,
            api::SourceState::Current,
            6,
        );

        let (ours, _theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        let connection = outbox.id;
        hub.open(outbox, Reach::OwnOnly);
        let joining = hub.begin(connection).unwrap();
        let topics = [api::Topic::Panes, api::Topic::Machines].into_iter().collect();
        let mut snapshot = api::Snapshot::default();
        linked.join(&hub, &joining, Reach::OwnOnly, &topics, &mut snapshot);
        assert!(snapshot.panes.is_empty() && snapshot.sources.is_empty(), "{snapshot:?}");
        assert_eq!(snapshot.machines, [hub.machine()]);
    }

    #[test]
    fn a_closed_pane_is_remembered_on_its_machine_and_the_machine_named_by_its_own_source() {
        let (hub, linked) = (hub(), Linked::default());
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Machines]);
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        match next(&mut client) {
            api::daemon_message::Message::Event(event) => {
                assert!(matches!(event.event, Some(api::event::Event::MachineChanged(_))));
                assert_eq!(event.source, Some(far_source(1)), "from the machine it names");
            }
            other => panic!("expected the machine, got {other:?}"),
        }
        let mut opening = pane("p1", api::PaneState::Idle);
        opening.harness = Some("claude".into());
        opening.directory = "/first".into();
        caught_up(&linked, &hub, &feeding, vec![opening], None, api::SourceState::Current, 6);
        assert!(linked.owner("p9").is_none(), "a pane no machine knows stays here");
        let closed = api::Event {
            source: Some(far_source(1)),
            event: Some(api::event::Event::PaneClosed(api::PaneClosed {
                pane: "p1".to_string(),
                reopenable: None,
                ..api::PaneClosed::default()
            })),
            ..api::Event::default()
        };
        linked.heard(&hub, &feeding, closed, None, 7);
        assert_eq!(linked.owner("p1").unwrap().called(), "devenv (dfar)");
        assert!(linked.pane("p1").is_none(), "the pane has closed");
        let placements = linked.plugin_placements();
        let [placement] = placements.as_slice() else {
            panic!("expected one closed placement, got {placements:?}");
        };
        assert_eq!(placement.pane, "p1");
        assert_eq!(placement.harness.as_deref(), Some("claude"));
        assert_eq!(placement.directory, "/first");

        let mut reopened = pane("p1", api::PaneState::Idle);
        reopened.harness = Some("codex".into());
        reopened.directory = "/second".into();
        let appeared = api::Event {
            source: Some(far_source(1)),
            event: Some(api::event::Event::PaneAppeared(api::PaneAppeared {
                pane: Some(Box::new(reopened)),
            })),
            ..api::Event::default()
        };
        linked.heard(&hub, &feeding, appeared, None, 8);
        let placements = linked.plugin_placements();
        let [placement] = placements.as_slice() else {
            panic!("the reopen should replace the closed placement: {placements:?}");
        };
        assert_eq!(placement.pane, "p1");
        assert_eq!(placement.harness.as_deref(), Some("codex"));
        assert_eq!(placement.directory, "/second");
    }

    #[test]
    fn pane_lifecycle_forgets_linked_panes_from_events_and_fresh_snapshots() {
        use api::event::Event;

        let (hub, linked) = (hub(), Linked::default());
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let open = pane("open", api::PaneState::Idle);
        let closed = |id: &str| api::ReopenablePane {
            pane: id.to_string(),
            ..api::ReopenablePane::default()
        };
        let snapshot = api::Snapshot {
            panes: vec![open.clone()],
            reopenable_panes: Some(api::ReopenablePanes {
                panes: vec![closed("expires"), closed("reopens"), closed("forgotten")],
            }),
            ..api::Snapshot::default()
        };
        linked.caught_up(&hub, &feeding, snapshot, api::SourceState::Current, 6);
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Panes]);
        for id in ["open", "expires", "reopens", "forgotten"] {
            assert!(linked.owner(id).is_some(), "{id}");
        }

        linked.heard(
            &hub,
            &feeding,
            api::Event {
                source: Some(far_source(1)),
                event: Some(Event::PaneForgotten(api::PaneForgotten { pane: "forgotten".into() })),
                ..api::Event::default()
            },
            None,
            7,
        );
        assert!(matches!(next_event(&mut client),
            Event::PaneForgotten(event) if event.pane == "forgotten"));
        assert!(linked.owner("forgotten").is_none());

        let refresh = api::Snapshot {
            panes: vec![open, pane("reopens", api::PaneState::Idle)],
            reopenable_panes: Some(api::ReopenablePanes { panes: vec![] }),
            ..api::Snapshot::default()
        };
        linked.caught_up(&hub, &feeding, refresh, api::SourceState::Current, 8);
        assert!(matches!(next_event(&mut client),
            Event::PaneAppeared(event) if event.pane.as_ref().is_some_and(|pane| pane.pane == "reopens")));
        assert!(matches!(next_event(&mut client),
            Event::PaneForgotten(event) if event.pane == "expires"));
        let (_, world) = linked.plugin_world();
        assert!(world.pane("reopens").is_some());
        assert!(world.closed.is_empty());
    }

    #[test]
    fn a_live_close_is_remembered_as_its_daemon_says_or_from_the_pane_when_it_says_nothing() {
        use api::event::Event;

        let (hub, linked) = (hub(), Linked::default());
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        let called = |id: &str| api::Pane {
            callsign: Some("otter".into()),
            directory: "/open".into(),
            ..pane(id, api::PaneState::Idle)
        };
        let panes = vec![called("told"), called("untold")];
        caught_up(&linked, &hub, &feeding, panes, None, api::SourceState::Current, 6);
        let told = api::ReopenablePane {
            pane: "told".into(),
            callsign: Some("otter".into()),
            closed_at_ms: Some(1),
            reopen_until_ms: Some(9),
            source: Some(far_source(1)),
            ..api::ReopenablePane::default()
        };
        for (id, row) in [("told", Some(told.clone())), ("untold", None)] {
            let closed = api::PaneClosed {
                pane: id.into(),
                reopenable: Some(true),
                reopenable_pane: row,
                ..api::PaneClosed::default()
            };
            let event = api::Event {
                source: Some(far_source(1)),
                event: Some(Event::PaneClosed(closed)),
                ..api::Event::default()
            };
            linked.heard(&hub, &feeding, event, None, 7);
        }

        let rows = linked.reopenable();
        assert_eq!(rows[0], told);
        assert_eq!((rows[1].pane.as_str(), rows[1].directory.as_str()), ("untold", "/open"));
        assert!(rows[1].closed_at_ms.is_none() && rows[1].reopen_until_ms.is_none());
        let machine = peer().name;
        assert!(linked.remembers_closed(&machine, "otter"));
        assert!(linked.remembers_closed(&machine, "told"));
        assert_eq!(linked.closed_as("otter"), Some(machine));
        assert!(linked.closed_as("told").is_none());
        assert!(linked.owner("otter").is_none(), "a carried reopen names its pane by id");
    }

    #[test]
    fn removing_a_link_and_reconnecting_under_a_new_name_does_not_forget_its_panes() {
        use api::event::Event;

        let (hub, linked) = (hub(), Linked::default());
        let link = |name: &str| api::MachineLink {
            name: name.to_string(),
            state: api::MachineLinkState::Connected.into(),
            ..api::MachineLink::default()
        };
        let stopped = AtomicBool::new(false);
        linked.set_link(&hub, link("devenv"));
        let first = linked
            .claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, Some(("devenv", &stopped)))
            .unwrap();
        let closed = api::ReopenablePane { pane: "p1".into(), ..api::ReopenablePane::default() };
        linked.caught_up(
            &hub,
            &first,
            api::Snapshot {
                reopenable_panes: Some(api::ReopenablePanes { panes: vec![closed.clone()] }),
                ..api::Snapshot::default()
            },
            api::SourceState::Current,
            6,
        );
        let (mut client, _) = subscribed(&hub, &linked, &[api::Topic::Panes]);

        stopped.store(true, Ordering::Release);
        linked.lost(&hub, &first, 6);
        linked.remove_link(&hub, "devenv");

        let renamed = Peer { name: "box".to_string(), calls_us: "laptop".to_string() };
        let resumed = AtomicBool::new(false);
        linked.set_link(&hub, link("box"));
        let second = linked
            .claim(&hub, far(1), Arc::new(Nowhere), renamed, 7, Some(("box", &resumed)))
            .unwrap();
        linked.caught_up(
            &hub,
            &second,
            api::Snapshot {
                panes: vec![pane("sentinel", api::PaneState::Idle)],
                reopenable_panes: Some(api::ReopenablePanes { panes: vec![closed] }),
                ..api::Snapshot::default()
            },
            api::SourceState::Current,
            8,
        );
        loop {
            match next_event(&mut client) {
                Event::PaneAppeared(event)
                    if event.pane.as_ref().is_some_and(|pane| pane.pane == "sentinel") =>
                {
                    break;
                }
                Event::PaneForgotten(event) => {
                    panic!("removing and renaming a link must not forget panes: {event:?}");
                }
                _ => {}
            }
        }
        let (_, world) = linked.plugin_world();
        assert!(
            world.closed.iter().any(|closed| closed.record.pane == "p1"),
            "p1 is still reopenable after reconnect under new name"
        );

        linked.heard(
            &hub,
            &second,
            api::Event {
                source: Some(far_source(1)),
                event: Some(Event::PaneForgotten(api::PaneForgotten { pane: "p1".into() })),
                ..api::Event::default()
            },
            None,
            9,
        );
        loop {
            match next_event(&mut client) {
                Event::PaneForgotten(event) if event.pane == "p1" => break,
                Event::SourceChanged(_) => {}
                other => panic!("expected PaneForgotten(p1), got {other:?}"),
            }
        }
    }

    #[test]
    fn a_close_on_an_older_daemon_says_no_forgetting_will_follow_and_forgets_nothing() {
        use api::event::Event;
        use zeno_lua::host::{Kind, Wanted};

        let told = |events: &[Observation]| -> Vec<(Kind, bool)> {
            events.iter().map(|event| (event.kind, event.forgetting_unreported)).collect()
        };
        let (hub, linked) = (hub(), Linked::default());
        let feed = Arc::new(crate::plugins::Feed::new());
        let mut wanted = Wanted::NONE;
        wanted.add(Kind::PaneClosed);
        wanted.add(Kind::PaneForgotten);
        feed.set_wanted(wanted);
        hub.set_plugin_feed(Arc::clone(&feed));

        // Older daemon (pre-0.11): snapshot has no `reopenable_panes`.
        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        caught_up(
            &linked,
            &hub,
            &feeding,
            vec![pane("old", api::PaneState::Idle)],
            None,
            api::SourceState::Current,
            6,
        );
        linked.heard(
            &hub,
            &feeding,
            api::Event {
                source: Some(far_source(1)),
                event: Some(Event::PaneClosed(api::PaneClosed {
                    pane: "old".into(),
                    reopenable: None,
                    ..api::PaneClosed::default()
                })),
                ..api::Event::default()
            },
            None,
            7,
        );
        let events = feed.take(8);
        assert_eq!(told(&events), [(Kind::PaneClosed, true)], "0.33 can still reopen the pane");

        // Current daemon (API 0.11+): snapshot has `reopenable_panes`, so `reopenable: None`
        // (e.g. daemon stopping) leaves the pane to be forgotten later.
        linked.caught_up(
            &hub,
            &feeding,
            api::Snapshot {
                panes: vec![pane("cur", api::PaneState::Idle)],
                reopenable_panes: Some(api::ReopenablePanes { panes: vec![] }),
                ..api::Snapshot::default()
            },
            api::SourceState::Current,
            8,
        );
        let _ = feed.take(16);
        linked.heard(
            &hub,
            &feeding,
            api::Event {
                source: Some(far_source(1)),
                event: Some(Event::PaneClosed(api::PaneClosed {
                    pane: "cur".into(),
                    reopenable: None,
                    reason: Some("requested".into()),
                    by: Some("closer".into()),
                    reopenable_pane: None,
                })),
                ..api::Event::default()
            },
            None,
            9,
        );
        let events = feed.take(8);
        assert_eq!(told(&events), [(Kind::PaneClosed, false)]);
        assert_eq!(events[0].body["reason"], "requested");
        assert_eq!(events[0].body["by"], "closer");
    }

    #[test]
    fn no_request_is_carried_to_a_machine_until_its_snapshot_is_taken_in() {
        let (hub, linked) = (hub(), Linked::default());
        let first = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        caught_up(
            &linked,
            &hub,
            &first,
            vec![pane("p1", api::PaneState::Idle)],
            None,
            api::SourceState::Current,
            6,
        );
        assert!(linked.holding("p1").unwrap().carrier.is_some());
        linked.lost(&hub, &first, 7);

        let second = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 8, None).unwrap();
        assert!(
            linked.holding("p1").unwrap().carrier.is_none(),
            "the far daemon would answer before this one heard what the request did there"
        );
        assert!(linked.machine("dfar").unwrap().carrier.is_none());
        caught_up(
            &linked,
            &hub,
            &second,
            vec![pane("p1", api::PaneState::Idle)],
            None,
            api::SourceState::Current,
            9,
        );
        assert!(linked.holding("p1").unwrap().carrier.is_some());
    }

    /// A machine that catches up while a subscription is gathered is in its snapshot as it is
    /// then, and the changes that got it there are not sent after it as though they were new.
    #[test]
    fn a_snapshot_is_never_followed_by_a_linked_state_older_than_it() {
        let (hub, linked) = (hub(), Linked::default());
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        let connection = outbox.id;
        hub.open(outbox, Reach::Linked);
        theirs.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let joining = hub.begin(connection).unwrap();

        let feeding = linked.claim(&hub, far(1), Arc::new(Nowhere), peer(), 5, None).unwrap();
        caught_up(&linked, &hub, &feeding, Vec::new(), None, api::SourceState::Current, 6);
        let mut snapshot = api::Snapshot::default();
        linked.join(&hub, &joining, Reach::Linked, &BTreeSet::new(), &mut snapshot);
        hub.go_live(&joining, String::new(), snapshot);
        hub.answer(
            connection,
            api::Answer { correlation: "after".to_string(), ..api::Answer::default() },
        );

        let api::daemon_message::Message::Answer(answered) = next(&mut theirs) else {
            panic!("the snapshot comes first")
        };
        let Some(api::answer::Detail::Snapshot(snapshot)) = answered.detail else {
            panic!("{answered:?}")
        };
        assert_eq!(snapshot.sources[0].state(), api::SourceState::Current);
        match next(&mut theirs) {
            api::daemon_message::Message::Answer(answer) => assert_eq!(answer.correlation, "after"),
            other => panic!("a state the snapshot already held was sent after it: {other:?}"),
        }
    }

    #[test]
    fn this_daemon_is_never_taken_for_a_linked_machine() {
        let (hub, linked) = (hub(), Linked::default());
        assert!(linked.claim(&hub, hub.machine(), Arc::new(Nowhere), peer(), 5, None).is_none());
    }
}
