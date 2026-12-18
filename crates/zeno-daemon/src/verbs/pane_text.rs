//! A pane's text for a plugin of this daemon, read by the same `pane.read` and `pane.find` the
//! CLI and the API ask for.

use zeno_api as api;
use zeno_daemon_proto::{self as proto, pane_request, peer_call, peer_reply};
use zeno_lua::host::PaneRead;
use zeno_verbs::Reason;

use crate::api::reading;
use crate::session::{Reply, Shared};

/// Read directly when this daemon runs the pane, or over the peer link from the daemon that does.
pub(crate) fn read(shared: &Shared, asked: &api::ReadPane) -> Result<PaneRead, Reason> {
    let read = match &asked.rows {
        Some(api::read_pane::Rows::Find(text)) => {
            peer_call::read_pane::Read::Find(pane_request::Find {
                pane: asked.pane.clone(),
                text: text.clone(),
            })
        }
        _ => peer_call::read_pane::Read::Page(reading::asked(asked)),
    };
    let replied = if shared.lock().runs(&asked.pane) {
        read_local(shared, read)?
    } else {
        let Some(reaching) = shared.api.linked.holding(&asked.pane) else {
            return Err(Reason::NoPane);
        };
        let call = peer_call::ReadPane { read: Some(read) };
        crate::messages::read_pane(shared, &reaching.peer.name, call)?
    };
    match replied {
        peer_reply::Reply::PaneText(text) => Ok(PaneRead::Text(reading::page(text))),
        peer_reply::Reply::PaneMatches(matches) => Ok(PaneRead::Matches(api::PaneMatches {
            rows: matches.rows,
            alternate: matches.alternate,
        })),
        _ => Err(Reason::Cannot),
    }
}

/// Answers a linked daemon's `PeerCall.read_pane` from panes this daemon runs. Never forwards
/// across links.
pub(crate) fn read_for(shared: &Shared, asked: peer_call::ReadPane) -> peer_reply::Reply {
    let replied = match asked.read {
        Some(read) => read_local(shared, read),
        None => Err(Reason::Cannot),
    };
    replied.unwrap_or_else(|reason| {
        peer_reply::Reply::Refused(peer_reply::Refused {
            code: reason.as_str().to_string(),
            ..Default::default()
        })
    })
}

fn read_local(
    shared: &Shared,
    read: peer_call::read_pane::Read,
) -> Result<peer_reply::Reply, Reason> {
    // The session's lock is let go before any row is read.
    match read {
        peer_call::read_pane::Read::Page(page) => {
            let page = pane_request::Read { prompt: false, ..page };
            let reading = shared.lock().reading(&page);
            let text = reading.map_err(|refused| unreadable(&refused))?.page();
            text.map(peer_reply::Reply::PaneText).ok_or(Reason::Cannot)
        }
        peer_call::read_pane::Read::Find(find) => {
            let finding = shared.lock().finding(find);
            let matches = finding.map_err(|refused| unreadable(&refused))?.matches();
            matches.map(peer_reply::Reply::PaneMatches).map_err(|_| Reason::Cannot)
        }
    }
}

fn unreadable(refused: &Reply) -> Reason {
    if refused.outcome == proto::Outcome::NotThere { Reason::NoPane } else { Reason::Invalid }
}
