//! A convergent picture of what a daemon holds.
//!
//! The core owns a mirror: a derived, disposable cache of daemon structure, bootstrapped
//! from an authoritative snapshot plus the events after it, rebuilt after any gap, never
//! patched across one (`docs/architecture.md`, ownership of truth).
//!
//! Pure by construction - no sockets, no threads, no clock. That is not tidiness: it is
//! what lets the whole of this behavior be judged by cases rather than by staging a daemon
//! into each state (`docs/testing.md`).

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use crate::AgentState;
use crate::attention::HumanNotice;
use crate::composition::workspace::Workspace;
use crate::input::TypeKeys;
use crate::link_rules::PluginLinkRules;
use crate::mirror::backend::{
    CLOSED_PANES_KEPT, ClosedPane, Health, LayoutNode, Pane, PaneId, PluginAction, Progress,
    Snapshot, Tab, TabId,
};
use crate::mirror::event::{BackendEvent, Change};
use crate::mirror::ordered::Ordered;
use crate::mirror::restart::Restart;
use crate::pane_type::TypeFacts;

/// What the daemon says is true, as far as this mirror knows.
///
/// Maps rather than vectors, ordered by arrival rather than hashed: iteration order is part of
/// what the log and the corpus compare, and a picture that reorders itself between runs is one
/// nobody can diff.
#[derive(Debug, Default)]
pub struct Mirror {
    tabs: Ordered<TabId, Tab>,
    /// Every pane a tree names, each with the tab whose tree that is.
    panes: Ordered<PaneId, Pane>,
    /// The pane of each tab that closed with only that pane in it, until somebody asks
    /// ([`Mirror::take_lone_panes`]).
    lone_panes: BTreeMap<TabId, Pane>,
    /// Panes the daemon has opened and no tree names yet.
    ///
    /// A pane is opened before the tree that places it changes, so for a moment it belongs to
    /// no tab. Held here rather than shown, because everything that draws or lists a pane
    /// does so by its tab; it is added when a tree names it.
    unplaced: BTreeMap<PaneId, Pane>,
    /// What each pane's program last said of its progress. Not on the daemon's record: it
    /// arrives as an effect, which no snapshot repeats, so a new connection starts without.
    progress: BTreeMap<PaneId, Progress>,
    /// Where the input path into each pane somebody types into reads the keys its type takes
    /// ([`Mirror::keep_type_keys`]).
    type_keys: BTreeMap<PaneId, Weak<TypeKeys>>,
    /// The daemon is still bringing back its saved tabs.
    restoring: bool,
    /// The daemon said it is stopping, so the tabs and panes it closes since are coming back.
    stopping: bool,
    /// What waits for the human, by group, as the daemon last said.
    human: BTreeMap<String, HumanNotice>,
    /// The closed panes the daemon remembers for a reopen, newest first. One stays here past its
    /// time; [`Mirror::closed`] leaves it out.
    closed: Closed,
    plugin_actions: Vec<PluginAction>,
    plugin_link_rules: Option<PluginLinkRules>,
    /// What the windows hold, as this daemon last said, if it is the one that keeps that.
    workspace: Option<Workspace>,
    home: Option<String>,
    health: Health,
    /// Why the health is what it is, for anyone who has to say so out loud. Empty when
    /// connected, because a live connection needs no excuse.
    ///
    /// Kept beside the health rather than only logged, because it is asked for outside the
    /// moment it happened: an event carries it to a shell that was listening, and a `Window`
    /// read has to answer a caller that was not. "stale" alone tells somebody their picture
    /// might be wrong and nothing about whether to wait or go looking.
    health_detail: String,
    /// Which run of the daemon the mirror holds, once it has held one.
    instance: Option<u64>,
    /// The panes a previous run held, kept while a new run is still restoring: what came back
    /// can only be told once it has finished.
    before_restart: Option<Vec<Pane>>,
    /// What the daemon's last restart cost, kept for anybody who asks later.
    last_restart: Option<Restart>,
    /// Whether that restart still needs somebody ([`Restart::outstanding`]).
    restart_outstanding: bool,
}

impl Mirror {
    pub fn new() -> Mirror {
        Mirror::default()
    }

    /// Replaces everything with what the daemon just said, and reports what moved.
    ///
    /// Used for the first connection and for every reconnection. Reporting the difference
    /// rather than "everything changed" is what lets a reconnect update the view without
    /// repainting panes that were never affected.
    pub fn bootstrap(&mut self, snapshot: Snapshot) -> Vec<Change> {
        let previous_panes = std::mem::take(&mut self.panes);
        let previous_tabs = std::mem::take(&mut self.tabs);
        self.unplaced.clear();
        self.lone_panes.clear();
        let previous_progress = std::mem::take(&mut self.progress);
        let previous_human = std::mem::replace(&mut self.human, snapshot.human);
        self.workspace = snapshot.workspace;
        self.home = snapshot.home;
        self.closed = Closed { panes: snapshot.closed, trimmed: false };
        let new_run = self.instance.is_some_and(|held| held != snapshot.instance);
        self.instance = Some(snapshot.instance);
        let restored_from_file = snapshot.restored_from_file;
        self.restoring = snapshot.restoring;
        self.stopping = false;
        self.health = Health::Connected;
        self.health_detail.clear();

        self.tabs = snapshot.tabs.into_iter().map(|tab| (tab.id.clone(), tab)).collect();
        let placed = self.placements();
        for mut pane in snapshot.panes {
            match placed.get(&pane.id) {
                Some(tab) => {
                    pane.tab = tab.clone();
                    self.panes.insert(pane.id.clone(), pane);
                }
                None => {
                    self.unplaced.insert(pane.id.clone(), pane);
                }
            }
        }

        self.declare_type_keys();

        let mut changes =
            self.set_plugin_actions(snapshot.plugin_actions, snapshot.plugin_link_rules);
        for id in self.tabs.keys() {
            if !previous_tabs.contains_key(id) {
                changes.push(Change::TabAdded(id.clone()));
            }
        }
        for id in previous_tabs.keys() {
            if !self.tabs.contains_key(id) {
                changes.push(Change::TabRemoved(id.clone()));
            }
        }
        for (id, pane) in self.panes.iter() {
            match previous_panes.get(id) {
                None => changes.push(Change::PaneAdded(id.clone())),
                Some(before) => {
                    if before.state() != pane.state() {
                        changes.push(Change::AgentStateChanged {
                            pane: id.clone(),
                            from: before.state(),
                            to: pane.state(),
                        });
                    }
                    if before.finished_unseen != pane.finished_unseen {
                        changes.push(Change::FinishedUnseen {
                            pane: id.clone(),
                            unseen: pane.finished_unseen,
                        });
                    }
                    if before.asks != pane.asks {
                        changes.push(Change::PaneAsks(id.clone()));
                    }
                    changes.extend(label_change(before, pane));
                    if before.color != pane.color {
                        changes.push(Change::PaneRecolored);
                    }
                    changes.extend(canvas_changed(before, pane, new_run));
                    if described(before, pane) {
                        changes.push(Change::AgentDescribed(id.clone()));
                    }
                    if previous_progress.contains_key(id) {
                        changes.push(Change::ProgressChanged(id.clone()));
                    }
                }
            }
        }
        changes.extend(self.removed_panes(&previous_panes));
        changes.extend(self.judge_restart(new_run, &previous_panes, restored_from_file));
        // After the panes, because a tree names them: a reader told the arrangement first
        // would be handed a tree referring to a pane it has not been told exists. A tab that
        // went away is a TabRemoved and needs no second announcement about its tree.
        changes.extend(self.changed_tabs(&previous_tabs));
        let groups: std::collections::BTreeSet<&String> =
            previous_human.keys().chain(self.human.keys()).collect();
        for group in groups {
            if previous_human.get(group) != self.human.get(group) {
                changes.push(Change::HumanNoticed(group.clone()));
            }
        }
        changes.extend(self.restart_settled());
        changes
    }

    /// What moved in the tabs there are now, a new one's tree among it.
    fn changed_tabs(&self, previous: &Ordered<TabId, Tab>) -> Vec<Change> {
        let mut changes = Vec::new();
        for (id, tab) in self.tabs.iter() {
            if let Some(before) = previous.get(id) {
                if before.label != tab.label || before.generation != tab.generation {
                    changes.push(Change::TabRelabelled(id.clone()));
                }
                if before.color != tab.color {
                    changes.push(Change::TabRecolored(id.clone()));
                }
                if arrangement_moved(before, tab) {
                    changes.push(Change::LayoutChanged(id.clone()));
                }
            } else {
                changes.push(Change::LayoutChanged(id.clone()));
            }
        }
        changes
    }

    fn removed_panes<'a>(
        &'a self,
        previous: &'a Ordered<PaneId, Pane>,
    ) -> impl Iterator<Item = Change> + 'a {
        previous.iter().filter(|(id, _)| !self.panes.contains_key(id)).map(|(id, before)| {
            let closing = self
                .closed
                .panes
                .iter()
                .find(|closed| closed.id == *id)
                .and_then(ClosedPane::closing);
            Change::PaneRemoved { pane: id.clone(), called: before.called(), closing }
        })
    }

    /// The closed panes the daemon remembers for a reopen at `now_ms`, on its clock: newest
    /// first.
    pub fn closed(&self, now_ms: u64) -> impl Iterator<Item = &ClosedPane> {
        self.closed.panes.iter().filter(move |closed| closed.until_ms > now_ms)
    }

    /// What waits for the human in `group`, as the daemon last said: a count of 0 once they read
    /// it, and nothing once they leave it.
    pub fn human_notice(&self, group: &str) -> Option<&HumanNotice> {
        self.human.get(group)
    }

    /// Every group the human is in, with what waits for them there.
    pub fn human_notices(&self) -> impl Iterator<Item = (&String, &HumanNotice)> {
        self.human.iter()
    }

    /// Applies one event, and reports what it actually changed.
    pub fn apply(&mut self, event: BackendEvent) -> Vec<Change> {
        let mut changes = self.apply_event(event);
        changes.extend(self.restart_settled());
        changes
    }

    /// The pane of each tab that has closed since this was last asked and held no other pane, on
    /// any machine, as it was when the tab closed.
    ///
    /// The panes left in the mirror cannot say that afterwards: a daemon closes a tab's panes one
    /// at a time after the tab, so the last of them looks alone.
    pub fn take_lone_panes(&mut self) -> BTreeMap<TabId, Pane> {
        std::mem::take(&mut self.lone_panes)
    }

    pub fn plugin_actions(&self) -> &[PluginAction] {
        &self.plugin_actions
    }

    /// What every window of the install holds, if this daemon is the one that keeps it. Kept
    /// while the daemon is away, as the rest of the mirror is.
    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspace.as_ref()
    }

    /// The home directory on the daemon's machine, once a snapshot has said.
    pub fn home(&self) -> Option<&str> {
        self.home.as_deref()
    }

    pub fn plugin_link_rules(&self) -> Option<&PluginLinkRules> {
        self.plugin_link_rules.as_ref()
    }

    fn set_plugin_actions(
        &mut self,
        actions: Vec<PluginAction>,
        link_rules: Option<PluginLinkRules>,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        if self.plugin_actions != actions {
            self.plugin_actions = actions;
            changes.push(Change::PluginActionsChanged);
        }
        if self.plugin_link_rules != link_rules {
            self.plugin_link_rules = link_rules;
            changes.push(Change::PluginLinkRulesChanged);
        }
        changes
    }

    fn apply_event(&mut self, event: BackendEvent) -> Vec<Change> {
        match event {
            BackendEvent::PaneOpened(pane) => {
                self.closed.panes.retain(|closed| closed.id != pane.id);
                self.upsert_pane(pane)
            }
            BackendEvent::PaneChanged(pane) => self.upsert_pane(pane),
            BackendEvent::PaneClosed(id, remembered, closing) => {
                self.closed.panes.retain(|closed| closed.id != id);
                if let Some(remembered) = remembered {
                    self.closed.remember(remembered);
                }
                self.unplaced.remove(&id);
                self.progress.remove(&id);
                match self.panes.remove(&id) {
                    Some(before) => {
                        vec![Change::PaneRemoved { called: before.called(), pane: id, closing }]
                    }
                    None => Vec::new(),
                }
            }
            BackendEvent::TabOpened(tab) | BackendEvent::TabChanged(tab) => self.upsert_tab(tab),
            BackendEvent::TabClosed(id) => match self.tabs.remove(&id) {
                Some(tab) => {
                    if let [pane] = tab.local_members()[..]
                        && !tab.copy.has_foreign()
                        && let Some(pane) = self.panes.get(pane)
                    {
                        self.lone_panes.insert(id.clone(), pane.clone());
                    }
                    vec![Change::TabRemoved(id)]
                }
                None => Vec::new(),
            },
            BackendEvent::Restored(restored) => {
                self.restoring = false;
                let mut changes = vec![Change::Restored(restored)];
                // Only a restore says it has finished, so the panes came back from the file.
                if let Some(before) = self.before_restart.take() {
                    changes.extend(self.restarted(&before, true));
                }
                changes
            }
            BackendEvent::Stopping => {
                self.stopping = true;
                Vec::new()
            }
            BackendEvent::WorkspaceChanged(workspace) => {
                if self.workspace.as_ref() == Some(&*workspace) {
                    return Vec::new();
                }
                self.workspace = Some(*workspace);
                vec![Change::WorkspaceChanged]
            }
            BackendEvent::PasteHeld { pane, text } => vec![Change::PasteHeld { pane, text }],
            BackendEvent::ClipboardWrite { pane, text } => {
                vec![Change::ClipboardWrite { pane, text }]
            }
            BackendEvent::Bell { pane } if self.panes.contains_key(&pane) => {
                vec![Change::Rang(pane)]
            }
            BackendEvent::Notified { pane, title, body } if self.panes.contains_key(&pane) => {
                let agent = self.panes.get(&pane).and_then(|record| record.agent.clone());
                vec![Change::Notified { pane, title, body, agent }]
            }
            BackendEvent::Progress { pane, progress } if self.panes.contains_key(&pane) => {
                let before = match progress {
                    Some(progress) => self.progress.insert(pane.clone(), progress),
                    None => self.progress.remove(&pane),
                };
                if before == progress { Vec::new() } else { vec![Change::ProgressChanged(pane)] }
            }
            BackendEvent::MessagingChanged => vec![Change::MessagingChanged],
            BackendEvent::PluginActionsChanged { actions, link_rules } => {
                self.set_plugin_actions(actions, link_rules)
            }
            BackendEvent::HumanNotice { group, notice } => {
                let before = if notice.listed() {
                    self.human.insert(group.clone(), notice.clone())
                } else {
                    self.human.remove(&group)
                };
                let after = notice.listed().then_some(notice);
                if before == after {
                    return Vec::new();
                }
                let mut changes = vec![Change::HumanNoticed(group)];
                if before.as_ref().and_then(|notice| notice.target.as_ref())
                    != after.as_ref().and_then(|notice| notice.target.as_ref())
                {
                    changes.push(Change::ConversationRouteChanged);
                }
                changes
            }
            // For a pane no tree names yet, which draws nowhere.
            BackendEvent::Bell { .. }
            | BackendEvent::Notified { .. }
            | BackendEvent::Progress { .. } => Vec::new(),
        }
    }

    /// Keeps `keys` at what the type of `pane` declares, from now until nobody else holds them.
    /// They follow the daemon as the mirror hears it, ahead of anything told of the change.
    pub fn keep_type_keys(&mut self, pane: &PaneId, keys: &Arc<TypeKeys>) {
        self.declare(pane, keys);
        self.type_keys.retain(|_, kept| kept.strong_count() > 0);
        self.type_keys.insert(pane.clone(), Arc::downgrade(keys));
    }

    /// Whether the type of `pane` takes `keys`, or `all` there are, as this mirror last heard.
    pub fn declares(&self, pane: &PaneId, keys: &[String], all: bool) -> bool {
        self.declared_keys(pane) == (keys, all)
    }

    fn declare(&self, pane: &PaneId, to: &TypeKeys) {
        let record = self.panes.get(pane).or_else(|| self.unplaced.get(pane));
        let none = TypeFacts::default();
        let facts = record.map_or(&none, |pane| &pane.type_facts);
        declare(pane, facts, to);
    }

    fn declare_type_keys(&self) {
        for (id, keys) in &self.type_keys {
            if let Some(keys) = keys.upgrade() {
                self.declare(id, &keys);
            }
        }
    }

    fn declared_keys(&self, pane: &PaneId) -> (&[String], bool) {
        let pane = self.panes.get(pane).or_else(|| self.unplaced.get(pane));
        pane.map_or((&[], false), |pane| (&pane.type_facts.keys, pane.type_facts.takes_all_keys))
    }

    fn keys_in_rows(&self, pane: &PaneId) -> &[String] {
        let pane = self.panes.get(pane).or_else(|| self.unplaced.get(pane));
        pane.map_or(&[], |pane| &pane.type_facts.keys_in_rows)
    }

    fn upsert_pane(&mut self, mut pane: Pane) -> Vec<Change> {
        let id = pane.id.clone();
        let facts = &pane.type_facts;
        if let Some(keys) = self.type_keys.get(&id).and_then(Weak::upgrade)
            && !(self.declares(&id, &facts.keys, facts.takes_all_keys)
                && self.keys_in_rows(&id) == facts.keys_in_rows)
        {
            declare(&id, facts, &keys);
        }
        let Some(before) = self.panes.get(&id) else {
            // Placed only once a tree names it; until then it waits here, and a later record
            // replaces the one waiting.
            self.unplaced.insert(id, pane);
            return Vec::new();
        };
        pane.tab = before.tab.clone();
        let mut changes = Vec::new();
        if before.state() != pane.state() {
            changes.push(Change::AgentStateChanged {
                pane: id.clone(),
                from: before.state(),
                to: pane.state(),
            });
        }
        if before.finished_unseen != pane.finished_unseen {
            changes.push(Change::FinishedUnseen { pane: id.clone(), unseen: pane.finished_unseen });
        }
        if before.asks != pane.asks {
            changes.push(Change::PaneAsks(id.clone()));
        }
        changes.extend(label_change(before, &pane));
        if before.color != pane.color {
            changes.push(Change::PaneRecolored);
        }
        changes.extend(canvas_changed(before, &pane, false));
        if described(before, &pane) {
            changes.push(Change::AgentDescribed(id.clone()));
        }
        self.panes.insert(id, pane);
        changes
    }

    fn upsert_tab(&mut self, tab: Tab) -> Vec<Change> {
        let id = tab.id.clone();
        let mut changes = Vec::new();
        let moved = match self.tabs.get(&id) {
            None => {
                changes.push(Change::TabAdded(id.clone()));
                true
            }
            Some(before) => {
                if before.label != tab.label || before.generation != tab.generation {
                    changes.push(Change::TabRelabelled(id.clone()));
                }
                if before.color != tab.color {
                    changes.push(Change::TabRecolored(id.clone()));
                }
                arrangement_moved(before, &tab)
            }
        };
        let named: Vec<PaneId> = tab.local_members().into_iter().cloned().collect();
        self.tabs.insert(id.clone(), tab);
        // Panes this tree names, placed before the tree is reported, so that nothing hears of
        // an arrangement holding a pane it has not been told exists. A pane already held
        // elsewhere has moved here, and takes this tab.
        for pane in named {
            if let Some(mut waiting) = self.unplaced.remove(&pane) {
                waiting.tab = id.clone();
                self.panes.insert(pane.clone(), waiting);
                changes.push(Change::PaneAdded(pane));
            } else if let Some(held) = self.panes.get_mut(&pane) {
                held.tab = id.clone();
            }
        }
        if moved {
            changes.push(Change::LayoutChanged(id));
        }
        changes
    }

    /// Which tab's tree names each pane.
    fn placements(&self) -> BTreeMap<PaneId, TabId> {
        let mut placed = BTreeMap::new();
        for tab in self.tabs.values() {
            for pane in tab.local_members() {
                placed.insert(pane.clone(), tab.id.clone());
            }
        }
        placed
    }

    pub fn mark_stale(&mut self, detail: &str) {
        self.health = Health::Stale;
        self.health_detail = detail.to_string();
    }

    pub fn mark_disconnected(&mut self, detail: &str) {
        self.health = Health::Disconnected;
        self.health_detail = detail.to_string();
    }

    pub fn health(&self) -> Health {
        self.health
    }

    pub fn health_detail(&self) -> &str {
        &self.health_detail
    }

    /// Whether the daemon is still bringing back its saved tabs, so that holding nothing does
    /// not yet mean it is empty.
    pub fn restoring(&self) -> bool {
        self.restoring
    }

    /// Whether the daemon has said it is stopping. What it closes since is written down for its
    /// next run rather than gone, so its holding nothing says nothing about what it will hold.
    pub fn stopping(&self) -> bool {
        self.stopping
    }

    /// Whether the mirror holds all its daemon does, so that a pane or tab it does not hold is
    /// gone. A daemon that has not answered, is bringing back its saved tabs or is stopping may
    /// yet hold one that is missing here.
    pub fn is_complete(&self) -> bool {
        self.health == Health::Connected && !self.restoring && !self.stopping
    }

    pub fn pane(&self, id: &PaneId) -> Option<&Pane> {
        self.panes.get(id)
    }

    /// The callsign of a pane open on this daemon, or of one it can still reopen at `now_ms`.
    pub fn callsign(&self, id: &PaneId, now_ms: u64) -> Option<&str> {
        let open = self.panes.get(id).and_then(|pane| pane.callsign.as_deref());
        let closed = || self.closed(now_ms).find(|closed| closed.id == *id);
        open.or_else(|| closed().map(|closed| closed.callsign.as_str()))
            .filter(|callsign| !callsign.is_empty())
    }

    /// Whether the daemon may still reopen this closed pane: it is on the daemon's own list, as
    /// sent, with no clock of this machine's applied, since the deadline is on the daemon's clock;
    /// or the list has been trimmed since the last snapshot, so its absence proves nothing. A
    /// snapshot lists only what the daemon can still reopen, so an expired one goes at the next.
    pub fn may_reopen_closed(&self, id: &PaneId) -> bool {
        self.closed.trimmed || self.closed.panes.iter().any(|closed| closed.id == *id)
    }

    /// Whether the daemon holds this pane, whether or not a tab has placed it yet.
    pub fn holds_pane(&self, id: &PaneId) -> bool {
        self.panes.contains_key(id) || self.unplaced.contains_key(id)
    }

    pub fn panes(&self) -> impl Iterator<Item = &Pane> {
        self.panes.values()
    }

    pub(crate) fn panes_by_id(&self) -> impl ExactSizeIterator<Item = &Pane> {
        self.panes.values_by_key()
    }

    pub fn tab(&self, id: &TabId) -> Option<&Tab> {
        self.tabs.get(id)
    }

    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.values()
    }

    pub fn panes_in_tab<'a, 't>(&'a self, tab: &'t TabId) -> impl Iterator<Item = &'a Pane> + 't
    where
        'a: 't,
    {
        self.panes.values().filter(move |pane| &pane.tab == tab)
    }

    /// How a tab arranges its panes, if the mirror holds the tab.
    pub fn tree(&self, tab: &TabId) -> Option<&LayoutNode> {
        self.tabs.get(tab)?.root.as_ref()
    }

    /// What a pane's program last said of its progress, if it is still saying anything.
    pub fn progress(&self, id: &PaneId) -> Option<Progress> {
        self.progress.get(id).copied()
    }

    /// What the daemon's last restart cost, if the mirror has seen one.
    pub fn last_restart(&self) -> Option<&Restart> {
        self.last_restart.as_ref()
    }

    /// Works out what a restart cost against the panes held before it, and keeps it.
    /// After a bootstrap, works out what a different run cost, or holds the panes of the run before
    /// until a run still restoring has finished.
    fn judge_restart(
        &mut self,
        new_run: bool,
        previous_panes: &Ordered<PaneId, Pane>,
        restored_from_file: bool,
    ) -> Option<Change> {
        if new_run {
            let before: Vec<Pane> = previous_panes.values().cloned().collect();
            if self.restoring {
                self.before_restart = Some(before);
                return None;
            }
            self.before_restart = None;
            return self.restarted(&before, restored_from_file);
        }
        if self.restoring {
            return None;
        }
        // The run finished restoring while the connection was down, so its `restored` never
        // reached this mirror: the snapshot is the run as restored.
        let before = self.before_restart.take()?;
        self.restarted(&before, restored_from_file)
    }

    /// Whether the daemon's last restart still needs somebody.
    pub fn restart_outstanding(&self) -> bool {
        self.restart_outstanding
    }

    /// Works out what a restart cost against the panes held before it, and keeps it. Said
    /// only when it needs somebody; otherwise it is kept for `zeno window` alone.
    fn restarted(&mut self, before: &[Pane], from_file: bool) -> Option<Change> {
        let restart = Restart::between(
            before,
            |pane| self.panes.get(pane).or_else(|| self.unplaced.get(pane)),
            from_file,
        )?;
        self.last_restart = Some(restart.clone());
        self.restart_outstanding = self.restart_needs_somebody();
        self.restart_outstanding.then_some(Change::Restarted(restart))
    }

    fn restart_needs_somebody(&self) -> bool {
        let Some(restart) = &self.last_restart else { return false };
        let pane = |id: &PaneId| self.panes.get(id).or_else(|| self.unplaced.get(id));
        restart.outstanding(
            |id| pane(id).map(|held| held.agent.as_deref().filter(|agent| !agent.is_empty())),
            !self.panes.is_empty() || !self.unplaced.is_empty(),
        )
    }

    /// Says once that an outstanding restart no longer needs anybody.
    fn restart_settled(&mut self) -> Option<Change> {
        if !self.restart_outstanding || self.restart_needs_somebody() {
            return None;
        }
        self.restart_outstanding = false;
        Some(Change::RestartSettled)
    }

    pub fn agent_state(&self, id: &PaneId) -> Option<AgentState> {
        self.panes.get(id).map(Pane::state)
    }
}

/// A new daemon run can reuse a revision for a different document.
fn canvas_changed(before: &Pane, now: &Pane, new_run: bool) -> Option<Change> {
    let revision = now.kind.canvas()?.info.revision;
    let previous = before.kind.canvas().map(|canvas| canvas.info.revision);
    let reset = previous.is_some_and(|previous| new_run || revision < previous);
    (reset || previous != Some(revision)).then(|| Change::CanvasChanged {
        pane: now.id.clone(),
        revision,
        reset,
    })
}

/// Whether a change affects a pane's labels in the roster, its menu actions or its type's keys.
fn label_change(before: &Pane, now: &Pane) -> Option<Change> {
    fn canvas_caption(pane: &Pane) -> Option<(crate::canvas::CanvasKind, &str)> {
        pane.kind.canvas().map(|canvas| (canvas.info.kind, canvas.info.title.as_str()))
    }
    if before.cwd != now.cwd
        || canvas_caption(before) != canvas_caption(now)
        || before.parent != now.parent
        || before.parent_closed != now.parent_closed
        || before.agent != now.agent
        || before.compactable != now.compactable
        || before.clearable != now.clearable
        || before.quiet != now.quiet
        || before.window_float != now.window_float
        || before.window_float_rev != now.window_float_rev
        || before.name != now.name
        || before.callsign != now.callsign
        || before.type_facts != now.type_facts
    {
        Some(Change::PaneRelabelled(now.id.clone()))
    } else if before.title != now.title && now.agent.is_some() {
        Some(Change::PaneTitleChanged)
    } else {
        None
    }
}

/// Whether what is known of a pane's agent beyond its state has moved.
fn described(before: &Pane, now: &Pane) -> bool {
    before.facts != now.facts
        || before.state_source != now.state_source
        || before.program_status != now.program_status
        || before.decorations != now.decorations
        || before.reported != now.reported
        || before.unreadable != now.unreadable
        || before.prompt_covered_by != now.prompt_covered_by
        || before.wake_held != now.wake_held
        || before.adapter != now.adapter
        || before.unread_input != now.unread_input
        || before.session != now.session
        || before.resume != now.resume
        || before.compaction != now.compaction
        || before.thresholds != now.thresholds
        || before.episodes.closes_after_turn != now.episodes.closes_after_turn
}

fn declare(pane: &PaneId, facts: &TypeFacts, to: &TypeKeys) {
    to.declare(pane, &facts.keys);
    to.declare_in_rows(&facts.keys_in_rows);
    to.take_all(facts.takes_all_keys);
}

/// Whether a tab's tree, its zoom or whether it is hidden has moved.
fn arrangement_moved(before: &Tab, now: &Tab) -> bool {
    before.root != now.root
        || before.zoomed != now.zoomed
        || before.hidden != now.hidden
        || before.copy != now.copy
        || before.copy_zoomed != now.copy_zoomed
        || before.layout_generation != now.layout_generation
        || before.local_float_revision != now.local_float_revision
}

/// The closed panes the daemon last said it can reopen, newest first.
#[derive(Debug, Default)]
struct Closed {
    panes: Vec<ClosedPane>,
    /// The list dropped its oldest since the last snapshot. The daemon makes room by forgetting
    /// what has expired first, which it does not announce, so a pane missing from the list since
    /// then may still be one it can reopen.
    trimmed: bool,
}

impl Closed {
    /// Puts a pane that just closed first, keeping as many as a daemon remembers.
    fn remember(&mut self, closed: ClosedPane) {
        self.panes.insert(0, closed);
        self.trimmed |= self.panes.len() > CLOSED_PANES_KEPT;
        self.panes.truncate(CLOSED_PANES_KEPT);
    }
}
