//! The canvas verbs, carried out through the functions the daemon's own canvas requests reach,
//! so a verb and a request cannot come to differ.

use std::sync::Arc;

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_core::names::{Mint, Minter};
use muster_daemon_proto::{self as proto, pane_request};
use muster_lua::host::{Beside, CanvasDocument, CanvasRead, CanvasText, Side};
use muster_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
use crate::canvas::{self, Failure, FailureKind};
use crate::session::Shared;

fn document(document: &CanvasDocument) -> proto::CanvasDocument {
    let kind = match document.kind {
        CanvasText::Markdown => proto::CanvasKind::Markdown,
        CanvasText::Html => proto::CanvasKind::Html,
    };
    proto::CanvasDocument {
        kind: kind.into(),
        body: document.body.clone().into_bytes(),
        image_type: String::new(),
        title: document.title.clone(),
    }
}

fn side(side: Option<Side>) -> proto::Side {
    match side {
        Some(Side::Left) => proto::Side::Left,
        Some(Side::Right) => proto::Side::Right,
        Some(Side::Up) => proto::Side::Up,
        Some(Side::Down) => proto::Side::Down,
        None => proto::Side::Unspecified,
    }
}

/// Makes a canvas pane. Writing its document syncs a file, so that runs on a thread of its own.
pub(super) fn open(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    name: Option<&str>,
    content: &CanvasDocument,
    beside: Option<&Beside>,
) -> Carried {
    let mut drawn = Minter::new(Mint::Drawn);
    let pane = drawn.pane().to_string();
    let placement = match beside {
        Some(beside) => proto::placement::Where::Beside(proto::placement::Beside {
            floating: None,
            pane: beside.pane.clone(),
            // A split needs a side, and `muster canvas open` puts a canvas on the right.
            side: side(beside.side.or(Some(Side::Right))).into(),
            ratio: beside.ratio_percent.map(|percent| f32::from(percent) / 100.0),
        }),
        None => proto::placement::Where::NewTab(proto::placement::NewTab {
            floating: None,
            tab: drawn.tab().to_string(),
            ..Default::default()
        }),
    };
    let create = pane_request::CreateCanvas {
        pane: pane.clone(),
        placement: Some(proto::Placement { r#where: Some(placement) }),
        name: name.filter(|name| !name.is_empty()).map(str::to_string),
        document: Some(document(content)),
        ..Default::default()
    };
    let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
    on_a_thread("verb canvas_open", move || {
        let _canvas = shared.canvases.operation();
        let ending = canvas::create(&shared, create, None, |session, answer| {
            let ending = match answer {
                Ok(reply) => {
                    let callsign = match reply.detail.as_deref() {
                        Some(proto::answer::Detail::Created(created)) => created.callsign.clone(),
                        _ => String::new(),
                    };
                    let revision = session
                        .canvas_target(&pane)
                        .ok()
                        .and_then(|(serial, _)| session.canvas_record(&pane, serial).ok())
                        .map_or(1, |record| record.revision);
                    Ending::done().with(Detail::MadeCanvas { pane, callsign, revision })
                }
                // A failed create never publishes a pane, even if it left a file to collect, so
                // none of its failures leaves anything a repeat could double.
                Err(mut failure) => {
                    if matches!(failure.kind, FailureKind::DurabilityUnknown) {
                        failure.kind = FailureKind::Io;
                    }
                    refusal("canvas_open", &pane, &failure)
                }
            };
            session.state_changed();
            ending
        });
        verbs.ended(use_id, ending);
    })
}

/// Replaces a canvas's document, on a thread of its own for the same reason.
pub(super) fn write(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    pane: &str,
    content: &CanvasDocument,
) -> Carried {
    // Checked here so that a pane with no canvas is told apart from a document the daemon will
    // not hold, which the write itself refuses.
    if let Err(failure) = shared.lock().canvas_target(pane) {
        let reason = match failure.reply.outcome {
            proto::Outcome::NotThere => Reason::NoPane,
            _ => Reason::Cannot,
        };
        log::info(
            "verb.refused",
            fields! {
                "verb" => "canvas_write",
                "pane" => pane,
                "reason" => reason.as_str(),
                "why" => failure.reply.reason,
            },
        );
        return Carried::Ended(Ending::refused(reason));
    }
    let write =
        pane_request::WriteCanvas { pane: pane.to_string(), document: Some(document(content)) };
    let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
    let pane = pane.to_string();
    on_a_thread("verb canvas_write", move || {
        let mut ending = Ending::unknown(Reason::Interrupted);
        canvas::serve(&shared, pane_request::Request::WriteCanvas(write), None, |answer| {
            ending = match answer {
                Ok(reply) => match reply.detail.as_deref() {
                    Some(proto::answer::Detail::CanvasWritten(written)) => {
                        Ending::done().with(Detail::CanvasWritten { revision: written.revision })
                    }
                    _ => Ending::done(),
                },
                Err(failure) => refusal("canvas_write", &pane, &failure),
            };
        });
        verbs.ended(use_id, ending);
    })
}

/// A canvas's document for a plugin of this daemon, which reads only the canvases it runs.
pub(crate) fn read(shared: &Shared, pane: &str) -> Result<CanvasRead, Reason> {
    if !shared.lock().runs(pane) {
        let elsewhere = shared.api.linked.holding(pane).is_some();
        return Err(if elsewhere { Reason::Unreachable } else { Reason::NoPane });
    }
    let mut read = Err(Reason::Cannot);
    let asked = pane_request::ReadCanvas { pane: pane.to_string() };
    canvas::serve(shared, pane_request::Request::ReadCanvas(asked), None, |answer| {
        read = match answer {
            Ok(reply) => match reply.detail.map(|detail| *detail) {
                Some(proto::answer::Detail::CanvasRead(proto::CanvasRead {
                    revision,
                    document: Some(document),
                })) => Ok(CanvasRead {
                    revision,
                    kind: match document.kind() {
                        proto::CanvasKind::Html => "html",
                        proto::CanvasKind::Image => "image",
                        proto::CanvasKind::Markdown | proto::CanvasKind::Unspecified => "markdown",
                    },
                    body: document.body,
                    image_type: document.image_type,
                    title: document.title,
                }),
                _ => Err(Reason::Cannot),
            },
            Err(failure) if failure.reply.outcome == proto::Outcome::NotThere => {
                Err(Reason::NoPane)
            }
            Err(_) => Err(Reason::Cannot),
        };
    });
    read
}

fn on_a_thread(name: &str, work: impl FnOnce() + Send + 'static) -> Carried {
    match std::thread::Builder::new().name(name.to_string()).spawn(work) {
        Ok(_) => Carried::Working,
        Err(error) => {
            log::info(
                "verb.refused",
                fields! { "thread" => name, "reason" => "cannot", "why" => error.to_string() },
            );
            Carried::Ended(Ending::refused(Reason::Cannot))
        }
    }
}

/// The ending of a canvas verb the daemon's canvas code failed. Only a write whose file was
/// replaced and not synced may have happened.
fn refusal(verb: &str, pane: &str, failure: &Failure) -> Ending {
    let ending = match failure.kind {
        FailureKind::Request if failure.reply.outcome == proto::Outcome::NotThere => {
            Ending::refused(Reason::NoPane)
        }
        FailureKind::Request => Ending::refused(Reason::Invalid),
        FailureKind::Unavailable | FailureKind::Io => Ending::refused(Reason::Cannot),
        FailureKind::DurabilityUnknown => Ending::unknown(Reason::Interrupted),
    };
    log::info(
        "verb.refused",
        fields! {
            "verb" => verb,
            "pane" => pane,
            "reason" => ending.reason.map(Reason::as_str).unwrap_or_default(),
            "why" => failure.reply.reason.clone(),
        },
    );
    ending
}
