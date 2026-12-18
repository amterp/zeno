//! A page of a group's log for a plugin of this daemon, the same one `msg.history` gives.

use prost::Message;
use zeno_api as api;
use zeno_daemon_proto::{peer_call, peer_reply};
use zeno_lua::host::HistoryAsked;
use zeno_verbs::Reason;

use crate::session::Shared;

/// Read here when this daemon holds the group or a copy of it, or over the peer link from the
/// daemon that keeps it.
pub(crate) fn read(shared: &Shared, asked: &HistoryAsked) -> Result<api::Page, Reason> {
    let range =
        api::History { group: asked.group.clone(), after: asked.after, through: asked.through };
    let most = usize::try_from(asked.limit).unwrap_or(usize::MAX);
    // A statement of its own, so the messages lock is let go before the other daemon is asked.
    let held = shared.messages().history(&range, most, false);
    if let Ok(page) = held {
        return Ok(page);
    }
    let (reaching, kept) = shared.api.linked.group(&asked.group).ok_or(Reason::NoGroup)?;
    let call = peer_call::History {
        group: kept,
        after: asked.after,
        through: asked.through,
        limit: asked.limit,
    };
    let page = crate::messages::read_group_log(shared, &reaching.peer.name, call)?;
    Ok(crate::api::followed::page(&reaching.peer, &asked.group, page))
}

/// Answers a linked daemon's `PeerCall.history` from the groups kept here.
pub(crate) fn read_for(shared: &Shared, asked: peer_call::History) -> peer_reply::Reply {
    let range = api::History { group: asked.group, after: asked.after, through: asked.through };
    let most = usize::try_from(asked.limit).unwrap_or(usize::MAX);
    match shared.messages().history(&range, most, true) {
        Ok(page) => peer_reply::Reply::HistoryPage(page.encode_to_vec()),
        Err(_) => peer_reply::Reply::Refused(peer_reply::Refused {
            code: Reason::NoGroup.as_str().to_string(),
            ..Default::default()
        }),
    }
}
