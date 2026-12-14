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

use super::{HANDING_OVER, Payload, Reply, Session, Shared};
use crate::api::Api;
use crate::clock;
use crate::workspace::{self, NotChanged, Refused};

pub(crate) const KEEPS_NONE: &str = "this daemon keeps no workspace: no app has given it its SSH \
                          configuration, which is what makes a daemon the workstation's";

impl Session {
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
