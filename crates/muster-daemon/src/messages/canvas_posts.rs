//! A canvas's page posting through `window.muster` (`PostFromCanvas`).
//!
//! The request names only the canvas. Who it posts as, and the pane whose conversations bound
//! where the post may go, are read from the canvas's own record here, so nothing a page sends
//! chooses either.

use std::sync::Arc;

use muster_api as api;
use muster_daemon_proto as proto;
use muster_msg::{CanvasPost, Delivery, LARGEST_BODY, Peer, Presence, Refusal};
use proto::answer::Detail;

use super::{Panes, delivering_checked, now_ms, refused, told, words};
use crate::session::{Reply, Shared};

/// What an HTML canvas's record says of it, for a call its page makes.
pub(crate) struct HtmlCanvas {
    pub(crate) callsign: Option<String>,
    pub(crate) opened_by: Option<String>,
}

/// The HTML canvas open on this daemon under the id `pane`, or why a page's call naming it is
/// refused. Only an HTML canvas has a page that can call.
pub(crate) fn html_canvas(shared: &Shared, pane: &str) -> Result<HtmlCanvas, Reply> {
    let found = shared.lock().each_pane(|open| {
        (open.record.pane == pane).then(|| {
            open.record.canvas().filter(|canvas| canvas.kind() == proto::CanvasKind::Html).map(
                |canvas| HtmlCanvas {
                    callsign: open.record.callsign.clone().filter(|callsign| !callsign.is_empty()),
                    opened_by: canvas.opened_by.clone().filter(|opener| !opener.is_empty()),
                },
            )
        })
    });
    let Some(canvas) = found.into_iter().flatten().next() else {
        return Err(Reply::not_there(format!("no pane called {pane}")));
    };
    canvas.ok_or_else(|| Reply::refused(format!("pane {pane} is not an HTML canvas")))
}

pub(crate) fn post_from_canvas(shared: &Arc<Shared>, asked: &proto::PostFromCanvas) -> Reply {
    let canvas = match html_canvas(shared, &asked.pane) {
        Ok(canvas) => canvas,
        Err(reason) => return reason,
    };
    let Some(opener) = canvas.opened_by else {
        return Reply::refused("canvas has no opening pane");
    };
    let panes = Panes::of(shared);
    let posted = if panes.has_pane(&opener) {
        keep(shared, &panes, asked, &opener, &asked.pane, canvas.callsign.as_deref(), None)
    } else if let Some(there) = shared.api.linked.holding(&opener) {
        let mut post = asked.clone();
        if let Some((base, machine)) = post.group.as_deref().and_then(muster_msg::split_machine)
            && machine == there.peer.name
        {
            post.group = Some(base.to_string());
        }
        super::peer::post_from_canvas(
            shared,
            &there.peer.name,
            proto::PeerCanvasPost { post: Some(post), opener },
        )
    } else {
        Err(Reply::refused(format!("opening pane {opener} is closed")))
    };
    match posted {
        Ok(posted) => {
            Reply { detail: Some(Box::new(Detail::CanvasPosted(posted))), ..Reply::done() }
        }
        Err(reason) => reason,
    }
}

pub(crate) fn linked_html_canvas(shared: &Shared, pane: &str) -> Option<(HtmlCanvas, Peer)> {
    let (record, peer) = shared.api.linked.connected_pane(pane)?;
    let Some(api::pane::Kind::Canvas(canvas)) = record.kind else { return None };
    (canvas.kind() == api::CanvasKind::Html).then_some((
        HtmlCanvas {
            callsign: record.callsign.filter(|callsign| !callsign.is_empty()),
            opened_by: canvas.opened_by,
        },
        peer,
    ))
}

pub(super) fn receive(
    shared: &Arc<Shared>,
    peer: &Peer,
    asked: &proto::PeerCanvasPost,
) -> Result<proto::CanvasPosted, Reply> {
    let Some(post) = &asked.post else {
        return Err(Reply::refused("the canvas's post was empty"));
    };
    let verified = linked_html_canvas(shared, &post.pane).filter(|(canvas, owner)| {
        owner == peer && canvas.opened_by.as_deref() == Some(asked.opener.as_str())
    });
    let Some((canvas, _)) = verified else {
        return Err(Reply::refused(format!(
            "cannot confirm an HTML canvas {} on {} opened by {}",
            post.pane, peer.name, asked.opener
        )));
    };
    let panes = Panes::of(shared);
    if !panes.has_pane(&asked.opener) {
        return Err(Reply::refused(format!("opening pane {} is closed", asked.opener)));
    }
    keep(
        shared,
        &panes,
        post,
        &asked.opener,
        &peer.inward(&post.pane),
        canvas.callsign.as_deref(),
        Some(peer),
    )
}

fn keep(
    shared: &Shared,
    panes: &Panes,
    asked: &proto::PostFromCanvas,
    opener: &str,
    author: &str,
    callsign: Option<&str>,
    peer: Option<&Peer>,
) -> Result<proto::CanvasPosted, Reply> {
    let delivery = match asked.delivery.as_deref() {
        None => None,
        Some("now") => Some(Delivery::Now),
        Some("when_idle") => Some(Delivery::WhenIdle),
        Some(_) => return Err(Reply::refused("delivery is \"now\" or \"when_idle\"")),
    };
    let opener_called = panes.name_of(opener).unwrap_or_else(|| opener.to_string());
    let post = CanvasPost {
        canvas: author,
        callsign,
        opener,
        group: asked.group.as_deref(),
        body: &asked.body,
        delivery,
    };
    let delivered = delivering_checked(shared, panes, None, |messages| {
        let posted = messages
            .service
            .post_from_canvas(&post, panes, now_ms())
            .map_err(|refusal| refused_for_a_page(&refusal, &opener_called))?;
        if let (Some(peer), Some(callsign)) = (peer, callsign) {
            messages.service.heard_callsigns(peer, [(asked.pane.clone(), callsign.to_string())]);
        }
        Ok(posted)
    })?;
    let posted = told("msg.canvas.posted", Some(asked.body.len()), &delivered);
    Ok(proto::CanvasPosted { group: posted.group, seq: posted.seq })
}

/// A messaging refusal as a page reads it. The words messaging has for a caller at a shell name
/// commands to run next, which a page cannot run.
fn refused_for_a_page(refusal: &Refusal, opener: &str) -> Reply {
    let reason = match refusal {
        Refusal::NotAMember { group, .. } => format!("{group} is not a group {opener} is in"),
        Refusal::Unreachable { group, machine } | Refusal::KeptElsewhere { group, machine } => {
            format!("{group} is kept on {machine}, where a canvas cannot post for this opener")
        }
        Refusal::Policy { group, .. } => format!(
            "{group} delivers its posts once idle, and does not let a canvas deliver one at \
             once; leave delivery out"
        ),
        Refusal::BodyTooLarge { bytes } => {
            format!("the message is {bytes} bytes, over the {LARGEST_BODY} a message may be")
        }
        Refusal::AddressedCanvas { name } => {
            format!("opening pane {name} is a canvas, which reads no messages")
        }
        Refusal::Store { .. } => return Reply::refused(refused("", refusal).reason),
        other => words(other),
    };
    Reply::refused(reason)
}
