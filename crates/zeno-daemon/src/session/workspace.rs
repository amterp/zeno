//! The workspace's requests, and the copy of it the session's snapshots carry
//! (`crate::workspace`).
//!
//! A change is made with the session's lock held, so that the copy a new subscriber's snapshot
//! reads and the events sent after it are in one order. The file is written once the lock is
//! let go.

use std::sync::Arc;

use proto::answer::Detail;
use proto::workspace_request::Ask;
use zeno_core::composition::{DaemonId, WindowName};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::mirror::backend::PaneId;
use zeno_core::window_float::{Claim, Entry, Owner, OwnerAsk, Verdict, reconcile};
use zeno_daemon_proto as proto;

use super::{HANDING_OVER, Payload, Reply, Session, Shared, valid_name};
use crate::clock;
use crate::workspace::{self, NotChanged, Refused, WorkspaceState};

pub(crate) const KEEPS_NONE: &str = "this daemon keeps no workspace: no app has given it its SSH \
                          configuration, which is what makes a daemon the workstation's";

const RESTORING: &str = "the daemon is still restoring its panes";

impl Session {
    pub(crate) fn follow_tabs(&mut self, link: &Arc<crate::messages::peer::Link>) {
        for tab in &self.tabs {
            link.tell_tab(tab_metadata(&tab.record()));
        }
        self.tab_peers.push(Arc::downgrade(link));
    }

    pub(super) fn tell_tab_peers(&mut self, payload: &Payload) {
        if self.tab_peers.is_empty() {
            return;
        }
        let tab = match payload {
            Payload::TabOpened(proto::TabOpened { tab: Some(tab) })
            | Payload::TabChanged(proto::TabChanged { tab: Some(tab) }) => tab_metadata(tab),
            Payload::TabClosed(closed) => proto::TabPartMetadata {
                tab: closed.tab.clone(),
                closed: true,
                ..Default::default()
            },
            _ => return,
        };
        self.tab_peers.retain(|peer| {
            let Some(link) = peer.upgrade().filter(|link| !link.is_closed()) else { return false };
            link.tell_tab(tab.clone());
            true
        });
    }

    /// The workspace as it was last said to be, or nothing while this daemon keeps none.
    pub(crate) fn workspace(&self) -> Option<&proto::WorkspaceSnapshot> {
        self.workspace.as_ref()
    }

    /// Takes the workspace as it is now, and tells both protocols' subscribers when that is
    /// news.
    fn workspace_is(&mut self, state: &WorkspaceState) {
        let workspace = self.snapshot_of(state);
        if self.workspace.as_ref() == Some(&workspace) {
            return;
        }
        let api = Arc::clone(&self.api);
        if let (Some(feed), Some(before)) = (api.plugin_feed(), self.workspace.as_ref()) {
            crate::plugins::workspace::changed(feed, before, &workspace, |pane| {
                let window_float = workspace
                    .windows
                    .iter()
                    .any(|window| window.floating.iter().any(|float| float.pane_id == pane));
                self.api_panes.get(pane).is_some_and(|pane| !pane.hidden || window_float)
                    || api.linked.pane(pane).is_some_and(|(pane, _)| !pane.hidden || window_float)
            });
        }
        if let Some(before) = &self.workspace {
            for window in &before.windows {
                if window.open
                    && !workspace
                        .windows
                        .iter()
                        .any(|now| now.window_id == window.window_id && now.open)
                {
                    zeno_core::diagnostics::poison::lock(&self.overlays, "daemon.overlays")
                        .close_window(&window.window_id);
                }
            }
        }
        api.workspace_changed(&workspace);
        self.workspace = Some(workspace.clone());
        self.emit_volatile(Payload::WorkspaceChanged(proto::WorkspaceEvent {
            workspace: Some(workspace),
        }));
    }

    fn snapshot_of(&self, state: &WorkspaceState) -> proto::WorkspaceSnapshot {
        proto::WorkspaceSnapshot {
            daemon_identity: self.identity.clone(),
            ..workspace::snapshot(state)
        }
    }

    /// Settles the panes floating over this workstation's windows that this daemon runs
    /// itself, where it holds both halves (`zeno_core::window_float`), and writes the
    /// workspace's file if that changed it. For a change made outside a workspace request,
    /// which writes the file itself.
    pub(super) fn settle_window_floats_and_save(&mut self) {
        if self.settle_window_floats() {
            self.save_workspace_later();
        }
    }

    /// Writes the workspace's file off this thread: the session's lock is held, and nothing
    /// waits on a disk under it.
    fn save_workspace_later(&self) {
        let store = Arc::clone(&self.workspace_store);
        let spawned =
            std::thread::Builder::new().name("zeno-workspace-save".to_string()).spawn(move || {
                store.save();
            });
        if let Err(error) = spawned {
            log::warn(
                "workspace.save_not_started",
                fields! {
                    "error" => error,
                    "impact" => "a floating pane's place was dropped in memory and the file still \
                                 holds it until the next change to the workspace",
                    "check" => "whether this machine is out of threads or memory",
                },
            );
        }
    }

    /// Drops the place of a pane of this daemon's that closed while floating over one of its
    /// own windows.
    pub(super) fn window_float_closed(&mut self, closed: &proto::Pane) {
        let ours = closed
            .window_float
            .as_ref()
            .is_some_and(|float| float.workstation_daemon == self.identity);
        if !ours || self.workspace.is_none() {
            return;
        }
        let Ok(state) = self.workspace_store.now() else { return };
        let pane = PaneId::new(closed.pane.clone());
        let Some((daemon, rev)) =
            state.float(None, &pane).map(|(_, entry)| (entry.daemon.clone(), entry.rev))
        else {
            return;
        };
        let dropped = self.workspace_store.change(|state| state.drop_float(&daemon, &pane, rev));
        if let Ok(Some(state)) = dropped {
            self.workspace_is(&state);
            self.save_workspace_later();
        }
    }

    /// True when the workspace changed. A pane on another machine is settled by whoever hears
    /// both daemons.
    fn settle_window_floats(&mut self) -> bool {
        if self.workspace.is_none()
            || self.settling_window_floats
            || self.stopping
            || self.replacing.is_frozen()
        {
            return false;
        }
        self.settling_window_floats = true;
        let mut changed = false;
        // A verdict can make the next one: an entry dropped leaves a pane to hide.
        for _ in 0..3 {
            let Ok(state) = self.workspace_store.now() else { break };
            let verdicts = self.window_float_verdicts(&state);
            if verdicts.is_empty() {
                break;
            }
            for settled in verdicts {
                changed |= self.carry_out(settled);
            }
        }
        self.settling_window_floats = false;
        if changed && let Ok(state) = self.workspace_store.now() {
            self.workspace_is(&state);
        }
        changed
    }

    fn window_float_verdicts(&self, state: &WorkspaceState) -> Vec<Settled> {
        let socket = self.reachable.socket.to_string_lossy();
        let owner = |pane: &str| {
            self.pane_index(pane).map(|index| {
                let record = &self.panes[index].record;
                Owner::Held {
                    floats_over: record.window_float.as_ref().map(|float| Claim {
                        workstation: &float.workstation_daemon,
                        window: &float.window_id,
                    }),
                    rev: record.window_float_rev,
                }
            })
        };
        let mut settled = Vec::new();
        let mut entered = std::collections::HashSet::new();
        for (window, entry) in state.floats() {
            let mine = state.daemon_matches_socket(&entry.daemon, &socket);
            if mine == Some(false) {
                continue;
            }
            // A pane that is not here is gone only if it was certainly this daemon's, and
            // every pane a restart brings back is back.
            let gone = (mine == Some(true) && !self.restoring).then_some(Owner::Gone);
            let Some(owner) = owner(entry.pane_id.as_str()).or(gone) else { continue };
            entered.insert(entry.pane_id.as_str());
            let said = Entry {
                window: window.window_id.as_str(),
                rev: entry.rev,
                window_open: window.open,
            };
            let verdict = reconcile(&self.identity, owner, Some(said));
            if verdict != Verdict::default() {
                settled.push(Settled {
                    pane: entry.pane_id.to_string(),
                    entry: Some((entry.daemon.clone(), entry.rev)),
                    verdict,
                });
            }
        }
        for pane in &self.panes {
            let name = pane.record.pane.as_str();
            if entered.contains(name) {
                continue;
            }
            let verdict = owner(name).map(|owner| reconcile(&self.identity, owner, None));
            if let Some(verdict) = verdict.filter(|verdict| *verdict != Verdict::default()) {
                settled.push(Settled { pane: name.to_string(), entry: None, verdict });
            }
        }
        settled
    }

    /// True when the workspace changed.
    fn carry_out(&mut self, settled: Settled) -> bool {
        let Settled { pane, entry, verdict } = settled;
        let mut drop_entry = verdict.drop_entry;
        match verdict.owner {
            Some(OwnerAsk::Hide { .. }) => self.leave_window_float(&pane),
            Some(OwnerAsk::Float { window, rev }) => {
                let floated = self.float_over_window(proto::window_float_request::Float {
                    pane: pane.clone(),
                    workstation_daemon: self.identity.clone(),
                    window_id: window,
                    rev,
                });
                // A pane that cannot float keeps no place to float in.
                drop_entry |= floated.outcome == proto::Outcome::Refused;
            }
            None => {}
        }
        let Some((daemon, rev)) = entry.filter(|_| drop_entry) else { return false };
        let pane_id = PaneId::new(pane);
        matches!(
            self.workspace_store.change(|state| state.drop_float(&daemon, &pane_id, rev)),
            Ok(Some(_))
        )
    }
}

/// One pane's verdict, and the entry it was reached for: the machine the windows say the pane
/// runs on, and the entry's rev.
struct Settled {
    pane: String,
    entry: Option<(DaemonId, u64)>,
    verdict: Verdict,
}

pub(super) fn tab_metadata(tab: &proto::Tab) -> proto::TabPartMetadata {
    proto::TabPartMetadata {
        tab: tab.tab.clone(),
        label: tab.label.clone(),
        color: tab.color.clone(),
        zoomed: tab.zoomed.iter().chain(&tab.zoomed_panes).cloned().collect(),
        layout_generation: tab.layout_generation,
        closed: false,
        floating: tab.floating.clone(),
        local_float_revision: tab.local_float_revision,
        root: tab.root.clone(),
    }
}

/// Reads the workspace's file, or keeps what the daemon this one replaced sent, and gives the
/// session its copy.
pub(crate) fn start(shared: &Arc<Shared>) {
    shared.workspace.start();
    publish(shared);
}

/// Gives the session the workspace as it is, if this daemon keeps one. Called when it may have
/// begun to: at start, and when an app gives this daemon its SSH configuration.
pub(crate) fn publish(shared: &Arc<Shared>) {
    // Before the session's lock: the links take theirs before the session's elsewhere.
    if !shared.machine_links.configured() {
        return;
    }
    let mut session = shared.lock();
    if let Ok(state) = shared.workspace.now() {
        session.workspace_is(&state);
        session.settle_window_floats_and_save();
    }
}

pub(crate) fn ask(shared: &Arc<Shared>, asked: proto::WorkspaceRequest) -> Reply {
    let Some(ask) = asked.ask else {
        return Reply::unsupported();
    };
    let (reply, changed) = answer(shared, asked.base_rev, ask);
    if changed {
        shared.workspace.save();
    }
    reply
}

pub(crate) fn change(
    shared: &Shared,
    update: impl FnOnce(&Session, &mut WorkspaceState) -> Result<bool, Refused>,
) -> Result<bool, NotChanged> {
    let mut session = shared.lock();
    if session.workspace.is_none() {
        return Err(NotChanged::Off(KEEPS_NONE.to_string()));
    }
    let socket = session.socket_path().to_string_lossy().into_owned();
    let state = shared.workspace.change(|state| {
        let changed = update(&session, state)?;
        Ok(state.correct_own_name(&socket)? || changed)
    })?;
    if let Some(state) = state {
        let closed_with_floats = session.workspace.as_ref().is_some_and(|before| {
            before.windows.iter().any(|window| {
                !window.floating.is_empty()
                    && state
                        .window(&WindowName::new(&window.window_id))
                        .is_none_or(|after| !after.open)
            })
        });
        session.workspace_is(&state);
        if closed_with_floats {
            // A headless close has no shell to finish hiding the panes.
            session.settle_window_floats();
        }
        drop(session);
        shared.workspace.save();
        Ok(true)
    } else {
        Ok(false)
    }
}

impl Session {
    pub(crate) fn tab_record(&self, tab: &str) -> Option<proto::Tab> {
        self.tab_index(tab).map(|index| self.tabs[index].record())
    }

    pub(crate) fn pane_tab_record(&self, pane: &str) -> Option<proto::Tab> {
        self.tab_of(pane).map(|index| self.tabs[index].record())
    }

    pub(crate) fn pane_window_float_rev(&self, pane: &str) -> u64 {
        self.pane_index(pane).map_or(0, |index| self.panes[index].record.window_float_rev)
    }

    pub(crate) fn socket_path(&self) -> &std::path::Path {
        &self.reachable.socket
    }

    pub(crate) fn tab_part(&mut self, asked: proto::TabPartRequest) -> proto::TabPartReply {
        use proto::{tab_part_request::Request, tab_request::Request as Tab};

        let Some(request) = asked.request else { return tab_part_reply(Reply::unsupported()) };
        if let Some(why) = self.unavailable() {
            return tab_part_reply(Reply::refused(why));
        }
        if self.restoring {
            return tab_part_reply(Reply::refused(RESTORING));
        }
        let read = match &request {
            Request::Tab(tab) => Some((tab, "tab", self.tab_record(tab), None)),
            Request::Pane(pane) => {
                let info = self.pane_index(pane).map(|index| {
                    let record = &self.panes[index].record;
                    (record.quick_terminal, record.window_float.clone(), record.window_float_rev)
                });
                Some((pane, "pane", self.pane_tab_record(pane), info))
            }
            _ => None,
        };
        if let Some((id, kind, tab, info)) = read {
            if let Err(why) = valid_name(kind, id) {
                return tab_part_reply(Reply::refused(why));
            }
            return match tab {
                Some(tab) => {
                    let (quick_terminal, window_float, window_float_rev) =
                        info.unwrap_or((false, None, 0));
                    proto::TabPartReply {
                        outcome: proto::Outcome::Done.into(),
                        tab: Some(tab),
                        quick_terminal,
                        window_float,
                        window_float_rev,
                        ..Default::default()
                    }
                }
                None => tab_part_reply(Reply::not_there(format!("no {kind} {id} on this daemon"))),
            };
        }
        if let Some(refused) = self.changed_since(asked.expected.as_ref()) {
            return tab_part_reply(refused);
        }
        let reply = match request {
            Request::TabWrite(write) => match write.request {
                Some(Tab::Close(close)) => self.close_tab(&close.tab),
                Some(Tab::Rename(rename)) => self.rename_tab(rename),
                Some(Tab::SetColor(color)) => self.set_tab_color(color),
                Some(Tab::SetTree(tree)) => self.set_tree(tree),
                Some(Tab::SetHidden(hidden)) => self.set_tab_hidden(hidden),
                _ => Reply::unsupported(),
            },
            Request::Move(moved) => self.move_pane(moved),
            Request::Zoom(zoom) => self.zoom(&zoom),
            Request::WindowFloat(ask) => self.window_float(ask),
            Request::SetFloating(set) => self.set_floating(&set),
            Request::Adopt(adopt) => self.adopt_helper(adopt),
            Request::ParentClosed(closed) => self.parent_closed(&closed, None, clock::now_ms()),
            Request::IdleTabs(ask) => self.idle_tabs(&ask),
            _ => Reply::unsupported(),
        };
        self.state_changed();
        tab_part_reply(reply)
    }

    fn idle_tabs(&mut self, ask: &proto::tab_part_request::IdleTabs) -> Reply {
        for expected in &ask.expected {
            if let Some(refused) = self.changed_since(Some(expected)) {
                return refused;
            }
            let Some(index) = self.tab_index(&expected.tab) else {
                return Reply::not_there(format!("no tab {} on this daemon", expected.tab));
            };
            for pane in self.tabs[index].layout.local_members() {
                if let Some(reason) = self.not_idle_shell(pane) {
                    return Reply::refused(reason);
                }
            }
        }
        if ask.close {
            for expected in &ask.expected {
                self.close_tab(&expected.tab);
            }
        }
        Reply::done()
    }

    fn not_idle_shell(&self, pane: &str) -> Option<String> {
        let Some(index) = self.pane_index(pane) else {
            return Some(format!("pane {pane} disappeared during the request"));
        };
        let pane = &self.panes[index];
        let record = &pane.record;
        let name = record.name_or_callsign().unwrap_or(&record.pane);
        if record.harness.is_some() {
            return Some(format!("pane {name} holds an agent"));
        }
        let Some(terminal) = pane.body.terminal() else {
            return Some(format!("pane {name} is not a shell"));
        };
        if terminal.io.discards().is_restarting() || self.awaits_a_restarted_agent(&record.pane) {
            return Some(format!("an agent is restarting in pane {name}"));
        }
        if terminal.crash_resume.is_some() || terminal.gave_way.is_some() {
            return Some(format!(
                "pane {name} holds an agent's session that can still be brought back; restart \
                 its agent or close the pane first"
            ));
        }
        if !record.pending.is_empty() {
            return Some(format!("pane {name} has queued work"));
        }
        let blockers = self.active_descendants(&record.pane);
        if !blockers.is_empty() {
            let names: Vec<_> = blockers.iter().map(|helper| helper.name.as_str()).collect();
            return Some(format!("pane {name} has active helpers: {}", names.join(", ")));
        }
        if !terminal.has_shell_in_foreground()
            || terminal.io.screen().program_status.has_running_command()
        {
            return Some(format!("pane {name} has a running command or is still starting"));
        }
        let Some(shell) = terminal.process() else {
            return Some(format!("could not confirm that pane {name} holds an idle shell"));
        };
        match crate::pane_ports::descendants(shell) {
            Ok(pids) if pids.len() == 1 => None,
            Ok(_) => Some(format!("pane {name} has a running child process")),
            Err(error) => {
                Some(format!("could not check pane {name} for running commands: {error}"))
            }
        }
    }

    /// The refusal of a write worked out from `expected`, when the tab is no longer as it was.
    fn changed_since(&self, expected: Option<&proto::Tab>) -> Option<Reply> {
        let expected = expected?;
        (self.tab_record(&expected.tab).as_ref() != Some(expected))
            .then(|| Reply::refused(format!("tab {} changed during the request", expected.tab)))
    }

    /// Makes a conversation pane placed by a layout worked out from `expected`.
    pub(crate) fn create_conversation_against(
        &mut self,
        expected: Option<&proto::Tab>,
        create: proto::pane_request::CreateConversation,
    ) -> Reply {
        if self.restoring {
            return Reply::refused(RESTORING);
        }
        if let Some(refused) = self.changed_since(expected) {
            return refused;
        }
        let reply = self.create_conversation(create);
        self.state_changed();
        reply
    }

    pub(crate) fn pane_record(&self, pane: &str) -> Option<&proto::Pane> {
        Some(&self.panes[self.pane_index(pane)?].record)
    }

    /// The open pane showing `target`.
    pub(crate) fn conversation_pane(&self, target: &proto::ConversationTarget) -> Option<String> {
        let shown = self.panes.iter().find(|pane| pane.record.conversation() == Some(target))?;
        Some(shown.record.pane.clone())
    }
}

pub(crate) fn tab_part_reply(reply: Reply) -> proto::TabPartReply {
    let created = match reply.detail.as_deref() {
        Some(Detail::Created(created)) => Some(created.clone()),
        _ => None,
    };
    proto::TabPartReply {
        outcome: reply.outcome.into(),
        reason: reply.reason,
        created,
        tab: None,
        quick_terminal: false,
        window_float: None,
        window_float_rev: 0,
        reopened: None,
        refused_as: reply.refused_as.map(|why| why.as_str().to_string()).unwrap_or_default(),
    }
}

fn answer(shared: &Arc<Shared>, base_rev: Option<u64>, ask: Ask) -> (Reply, bool) {
    let mut session = shared.lock();
    let now = match shared.workspace.now() {
        Ok(now) => now,
        Err(off) => return (Reply::refused(off), false),
    };
    if session.workspace.is_none() {
        return (Reply::refused(KEEPS_NONE), false);
    }
    let identity = session.identity.clone();
    let carrying = |reply: Reply, state: &WorkspaceState| Reply {
        detail: Some(Box::new(Detail::Workspace(proto::WorkspaceSnapshot {
            daemon_identity: identity.clone(),
            ..workspace::snapshot(state)
        }))),
        ..reply
    };
    if let Some(base_rev) = base_rev
        && base_rev != now.workspace_rev()
    {
        let why = format!(
            "the workspace is at revision {}, and the request was made against {base_rev}",
            now.workspace_rev()
        );
        return (carrying(Reply::refused(why), &now), false);
    }
    if matches!(ask, Ask::Get(_)) {
        return (carrying(Reply::done(), &now), false);
    }
    if let Ask::PutFloat(put) = &ask
        && session.is_quick_terminal(&put.pane_id)
    {
        return (Reply::refused("the quick terminal has its own panel"), false);
    }
    let at_ms = i64::try_from(clock::now_ms()).unwrap_or(i64::MAX);
    let socket = session.socket_path().to_string_lossy().into_owned();
    match shared.workspace.apply(ask, at_ms, &socket) {
        Ok(Some(state)) => {
            session.workspace_is(&state);
            // A pane this daemon runs itself is told of its new place, or its lost one, now.
            let state = if session.settle_window_floats() {
                shared.workspace.now().unwrap_or(state)
            } else {
                state
            };
            (carrying(Reply::done(), &state), true)
        }
        Ok(None) => (carrying(Reply::already(), &now), false),
        Err(NotChanged::Off(off)) => (Reply::refused(off), false),
        Err(NotChanged::HandingOver) => (Reply::refused(HANDING_OVER), false),
        Err(NotChanged::Malformed(why)) => (Reply::refused(why), false),
        Err(NotChanged::Refused(
            refused @ (Refused::NoSuchWindow(_) | Refused::NoSuchTab(_) | Refused::NoSuchFloat(_)),
        )) => (carrying(Reply::not_there(refused.to_string()), &now), false),
        Err(NotChanged::Refused(refused)) => {
            (carrying(Reply::refused(refused.to_string()), &now), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use zeno_core::composition::{Daemon, Endpoint, FontSizes};

    use super::super::tests::{scratch, session};
    use super::*;
    use crate::workspace::{FloatingBounds, WindowFloatingEntry, WindowRecord};

    /// A verb reads what the windows call this daemon, starts a pane, and only then records
    /// the pane's place. The windows can name the daemon in between.
    #[test]
    fn a_place_recorded_under_a_name_the_windows_have_replaced_is_kept_under_the_new_one() {
        let dir = scratch("own-name");
        let (shared, _events) = session(&dir.join("state.json"));
        shared.lock().restoring = false;
        let links = crate::machine_links::MachineLinks::configure(
            &shared,
            proto::SetMachineLinks::default(),
        );
        assert_eq!(links.outcome, proto::Outcome::Done, "{}", links.reason);
        let socket = shared.lock().socket_path().to_string_lossy().into_owned();
        let window = WindowName::new("window-1");
        let pane = PaneId::new("p1");

        let read_before = shared.workspace.now().expect("a workspace").own_name(&socket);
        let laptop = Daemon {
            id: DaemonId::new("laptop"),
            endpoint: Endpoint::Local { socket_path: Some(socket.clone()) },
        };
        change(&shared, |_, state| {
            state.put_window(WindowRecord::new(window.clone()))?;
            state.put_shared(&socket, vec![laptop], FontSizes::default(), vec![], vec![])
        })
        .expect("the windows name this daemon");
        let entry = WindowFloatingEntry {
            pane_id: pane.clone(),
            daemon: read_before,
            bounds: FloatingBounds {
                x_fraction: 0.1,
                y_fraction: 0.1,
                width_fraction: 0.5,
                height_fraction: 0.5,
            },
            minimized: false,
            z_order: 0,
            rev: 0,
        };
        change(&shared, |_, state| state.put_float(&window, entry, 0)).expect("the pane's place");

        let state = shared.workspace.now().expect("a workspace");
        let held = state.float(None, &pane).map(|(_, entry)| entry.daemon.to_string());
        assert_eq!(held.as_deref(), Some("laptop"));
    }
}
