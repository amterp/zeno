//! A canvas's page posting through `window.muster` (`PostFromCanvas`).
//!
//! The request names only the canvas. Who it posts as, and the pane whose conversations bound
//! where the post may go, are read from the canvas's own record here, so nothing a page sends
//! chooses either.

use std::sync::Arc;

use muster_daemon_proto as proto;
use muster_msg::{CanvasPost, Delivery, LARGEST_BODY, Presence, Refusal};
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
    let delivery = match asked.delivery.as_deref() {
        None => None,
        Some("now") => Some(Delivery::Now),
        Some("when_idle") => Some(Delivery::WhenIdle),
        Some(_) => return Reply::refused("delivery is \"now\" or \"when_idle\""),
    };
    let Some(opener) = canvas.opened_by else {
        return Reply::refused("canvas has no opening pane");
    };
    let panes = Panes::of(shared);
    let opener_called = panes.name_of(&opener).unwrap_or_else(|| opener.clone());
    // A pane that closed is gone to a page even while it could still be reopened: nothing in
    // it reads a message until it is.
    if !panes.has_pane(&opener) {
        return Reply::refused(format!("opening pane {opener_called} is closed"));
    }
    let post = CanvasPost {
        canvas: &asked.pane,
        callsign: canvas.callsign.as_deref(),
        opener: &opener,
        group: asked.group.as_deref(),
        body: &asked.body,
        delivery,
    };
    let delivered = delivering_checked(shared, &panes, None, |messages| {
        let posted = messages.service.post_from_canvas(&post, &panes, now_ms());
        posted.map_err(|refusal| refused_for_a_page(&refusal, &opener_called))
    });
    let delivered = match delivered {
        Ok(delivered) => delivered,
        Err(reply) => return reply,
    };
    let posted = told("msg.canvas.posted", Some(asked.body.len()), &delivered);
    Reply {
        detail: Some(Box::new(Detail::CanvasPosted(proto::CanvasPosted {
            group: posted.group,
            seq: posted.seq,
        }))),
        ..Reply::done()
    }
}

/// A messaging refusal as a page reads it. The words messaging has for a caller at a shell name
/// commands to run next, which a page cannot run.
fn refused_for_a_page(refusal: &Refusal, opener: &str) -> Reply {
    let reason = match refusal {
        Refusal::NotAMember { group, .. } => format!("{group} is not a group {opener} is in"),
        Refusal::Unreachable { group, machine } | Refusal::KeptElsewhere { group, machine } => {
            format!("{group} is kept on {machine}, where a canvas on this machine cannot post")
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
