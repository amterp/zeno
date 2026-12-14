//! The workspace's requests, and the copy of it the session's snapshots carry
//! (`crate::workspace`).
//!
//! A change is made with the session's lock held, so that the copy a new subscriber's snapshot
//! reads and the events sent after it are in one order. The file is written once the lock is
//! let go.

use std::sync::Arc;

use muster_daemon_proto as proto;
use proto::answer::Detail;
use proto::workspace_request::Ask;

use super::{HANDING_OVER, Payload, Reply, Session, Shared, valid_name};
use crate::api::Api;
use crate::clock;
use crate::workspace::{self, NotChanged, Refused};

pub(crate) const KEEPS_NONE: &str = "this daemon keeps no workspace: no app has given it its SSH \
                          configuration, which is what makes a daemon the workstation's";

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
    fn workspace_is(&mut self, workspace: proto::WorkspaceSnapshot, api: &Api) {
        if self.workspace.as_ref() == Some(&workspace) {
            return;
        }
        if let (Some(feed), Some(before)) = (api.plugin_feed(), self.workspace.as_ref()) {
            crate::plugins::workspace::changed(feed, before, &workspace, |pane| {
                self.api_panes.get(pane).is_some_and(|pane| !pane.hidden)
                    || api.linked.pane(pane).is_some_and(|(pane, _)| !pane.hidden)
            });
        }
        api.workspace_changed(&workspace);
        self.workspace = Some(workspace.clone());
        self.emit_volatile(Payload::WorkspaceChanged(proto::WorkspaceEvent {
            workspace: Some(workspace),
        }));
    }
}

pub(super) fn tab_metadata(tab: &proto::Tab) -> proto::TabPartMetadata {
    proto::TabPartMetadata {
        tab: tab.tab.clone(),
        label: tab.label.clone(),
        color: tab.color.clone(),
        zoomed: tab.zoomed.iter().chain(&tab.zoomed_panes).cloned().collect(),
        layout_generation: tab.layout_generation,
        closed: false,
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
        session.workspace_is(workspace::snapshot(&state), &shared.api);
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
    update: impl FnOnce(&Session, &mut workspace::WorkspaceState) -> Result<bool, Refused>,
) -> Result<bool, NotChanged> {
    let mut session = shared.lock();
    if session.workspace.is_none() {
        return Err(NotChanged::Off(KEEPS_NONE.to_string()));
    }
    let state = shared.workspace.change(|state| update(&session, state))?;
    if let Some(state) = state {
        session.workspace_is(workspace::snapshot(&state), &shared.api);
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

    pub(crate) fn tab_part(&mut self, asked: proto::TabPartRequest) -> proto::TabPartReply {
        use proto::{tab_part_request::Request, tab_request::Request as Tab};

        let Some(request) = asked.request else { return tab_part_reply(Reply::unsupported()) };
        if let Some(why) = self.unavailable() {
            return tab_part_reply(Reply::refused(why));
        }
        if self.restoring {
            return tab_part_reply(Reply::refused("the daemon is still restoring its panes"));
        }
        let read = match &request {
            Request::Tab(tab) => Some((tab, "tab", self.tab_record(tab))),
            Request::Pane(pane) => Some((pane, "pane", self.pane_tab_record(pane))),
            _ => None,
        };
        if let Some((id, kind, tab)) = read {
            if let Err(why) = valid_name(kind, id) {
                return tab_part_reply(Reply::refused(why));
            }
            return match tab {
                Some(tab) => proto::TabPartReply {
                    outcome: proto::Outcome::Done.into(),
                    tab: Some(tab),
                    ..Default::default()
                },
                None => tab_part_reply(Reply::not_there(format!("no {kind} {id} on this daemon"))),
            };
        }
        if let Some(expected) = asked.expected
            && self.tab_record(&expected.tab).as_ref() != Some(&expected)
        {
            return tab_part_reply(Reply::refused(format!(
                "tab {} changed during the request",
                expected.tab
            )));
        }
        let reply = match request {
            Request::TabWrite(write) => match write.request {
                Some(Tab::Close(close)) => self.close_tab(&close.tab),
                Some(Tab::Rename(rename)) => self.rename_tab(rename),
                Some(Tab::SetColor(color)) => self.set_tab_color(color),
                Some(Tab::SetTree(tree)) => self.set_tree(tree),
                _ => Reply::unsupported(),
            },
            Request::Move(moved) => self.move_pane(moved),
            Request::Zoom(zoom) => self.zoom(&zoom),
            _ => Reply::unsupported(),
        };
        self.state_changed();
        tab_part_reply(reply)
    }
}

pub(crate) fn tab_part_reply(reply: Reply) -> proto::TabPartReply {
    let created = match reply.detail.as_deref() {
        Some(Detail::Created(created)) => Some(created.clone()),
        _ => None,
    };
    proto::TabPartReply { outcome: reply.outcome.into(), reason: reply.reason, created, tab: None }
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
    let carrying = |reply: Reply, state: &workspace::WorkspaceState| Reply {
        detail: Some(Box::new(Detail::Workspace(workspace::snapshot(state)))),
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
    let at_ms = i64::try_from(clock::now_ms()).unwrap_or(i64::MAX);
    match shared.workspace.apply(ask, at_ms) {
        Ok(Some(state)) => {
            session.workspace_is(workspace::snapshot(&state), &shared.api);
            (carrying(Reply::done(), &state), true)
        }
        Ok(None) => (carrying(Reply::already(), &now), false),
        Err(NotChanged::Off(off)) => (Reply::refused(off), false),
        Err(NotChanged::HandingOver) => (Reply::refused(HANDING_OVER), false),
        Err(NotChanged::Malformed(why)) => (Reply::refused(why), false),
        Err(NotChanged::Refused(refused @ (Refused::NoSuchWindow(_) | Refused::NoSuchTab(_)))) => {
            (carrying(Reply::not_there(refused.to_string()), &now), false)
        }
        Err(NotChanged::Refused(refused)) => {
            (carrying(Reply::refused(refused.to_string()), &now), false)
        }
    }
}
