use prost::Message;
use zeno_api as api;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;

use super::super::{Caller, done_by_a_window, refused};
use super::{Operation, begun, made_answer, unknown};
use crate::api::Cause;
use crate::canvas::{self, Failure, FailureKind};
use crate::operations;
use crate::persist::Made;
use crate::session::Shared;

const UNCERTAIN_CREATE: &str = "a request with this operation id was in progress when the daemon stopped. Its result is \
     unknown. Asking with this id returns the same outcome while the daemon remembers it";
const URL_REFUSAL: &str = "open_urls is set to deny in config.toml";

fn url_refused(session: &crate::session::Session, document: Option<&api::CanvasDocument>) -> bool {
    !session.open_urls_allowed() && document.is_some_and(|doc| doc.kind() == api::CanvasKind::Url)
}

pub(in crate::api) fn new(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::NewCanvas,
) {
    let fingerprint = {
        let mut bytes = b"pane.new_canvas\0".to_vec();
        asked.encode(&mut bytes).expect("encoding a canvas request into a Vec");
        operations::fingerprint(&bytes)
    };
    let _canvas = shared.canvases.operation();
    let answer =
        made(shared, caller, correlation, asked, fingerprint).unwrap_or_else(|answer| *answer);
    let _session = shared.lock();
    shared.api.answer(caller.connection, answer);
}

fn made(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::NewCanvas,
    fingerprint: u64,
) -> Result<api::Answer, Box<api::Answer>> {
    let api::NewCanvas { operation: id, name, document, opened_by, placement, show_in_sidebar } =
        asked;
    let operation = Operation {
        client: &caller.client,
        id: &id,
        cause: Cause { connection: caller.connection, correlation },
    };
    operation.check_id("a new canvas", "nothing was made")?;
    {
        let mut session = shared.lock();
        begun(&mut session, &operation, fingerprint, "nothing was made", UNCERTAIN_CREATE)?;
        if url_refused(&session, document.as_ref()) {
            operation.forget(&mut session);
            return Err(Box::new(operation.refused(api::Refusal::Policy, URL_REFUSAL.into())));
        }
    }

    let mut drawn = Minter::new(Mint::Drawn);
    let pane = drawn.pane().to_string();
    let placement = placement.map(|placement| proto::Placement {
        r#where: Some(match placement {
            api::new_canvas::Placement::NewTab(_) => {
                proto::placement::Where::NewTab(proto::placement::NewTab {
                    floating: None,
                    tab: drawn.tab().to_string(),
                    ..Default::default()
                })
            }
            api::new_canvas::Placement::Beside(beside) => {
                let side = match beside.side() {
                    api::new_canvas::Side::Left => proto::Side::Left,
                    api::new_canvas::Side::Right => proto::Side::Right,
                    api::new_canvas::Side::Up => proto::Side::Up,
                    api::new_canvas::Side::Down => proto::Side::Down,
                    api::new_canvas::Side::Unspecified => proto::Side::Unspecified,
                };
                proto::placement::Where::Beside(proto::placement::Beside {
                    floating: None,
                    pane: beside.pane,
                    side: side.into(),
                    ratio: beside.ratio,
                    join_zoom: false,
                })
            }
        }),
    });
    let create = proto::pane_request::CreateCanvas {
        pane: pane.clone(),
        placement,
        name: name.filter(|name| !name.is_empty()),
        document: document.map(internal_document),
        opened_by,
        show_in_sidebar,
        ..Default::default()
    };
    canvas::create(shared, create, Some(&operation.cause), |session, response| {
        let correlation = operation.cause.correlation.clone();
        let answer = match response {
            Ok(reply) => {
                let Some(proto::answer::Detail::Created(created)) =
                    reply.detail.map(|detail| *detail)
                else {
                    unreachable!("a successful canvas create carries Created");
                };
                let made = Made { pane, callsign: created.callsign };
                session.pane_operations.done(operation.client, operation.id, made.clone());
                made_answer(correlation, api::Outcome::Done, made)
            }
            Err(mut failure) => {
                operation.forget(session);
                if matches!(failure.kind, FailureKind::DurabilityUnknown) {
                    // A failed create never publishes a pane, even if it left a file to collect.
                    failure.kind = FailureKind::Io;
                }
                failed(correlation, failure)
            }
        };
        session.state_changed();
        Ok(answer)
    })
}

pub(in crate::api) fn write(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::WriteCanvas,
) {
    if url_refused(&shared.lock(), asked.document.as_ref()) {
        shared
            .api
            .answer(caller.connection, refused(correlation, api::Refusal::Policy, URL_REFUSAL));
        return;
    }
    let write = proto::pane_request::WriteCanvas {
        pane: asked.pane,
        document: asked.document.map(internal_document),
    };
    access(shared, caller, correlation, proto::pane_request::Request::WriteCanvas(write));
}

pub(in crate::api) fn read(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::ReadCanvas,
) {
    let read = proto::pane_request::ReadCanvas { pane: asked.pane };
    access(shared, caller, correlation, proto::pane_request::Request::ReadCanvas(read));
}

/// A picture of a canvas this daemon runs, from the window drawing it. A read, so a window that
/// never answered changed nothing, and the request is refused rather than left unknown.
pub(in crate::api) fn screenshot(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::ScreenshotCanvas,
) {
    use zeno_verbs::Reason;

    let answer = match crate::verbs::canvas::screenshot(shared, &asked.pane, asked.full_page) {
        Ok(taken) => api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::CanvasScreenshot(api::CanvasScreenshot {
                png: taken.png,
                width_px: taken.width_px,
                height_px: taken.height_px,
            })),
            ..Default::default()
        },
        Err((reason, why)) => {
            let refusal = match reason {
                Reason::NoPane => api::Refusal::NotFound,
                Reason::Invalid => api::Refusal::Invalid,
                Reason::NeedsWindow => api::Refusal::NeedsWindow,
                Reason::Unreachable | Reason::NoAnswer => api::Refusal::Unavailable,
                _ => api::Refusal::Unspecified,
            };
            refused(correlation, refusal, why)
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// Scrolls the page of a canvas this daemon runs.
pub(in crate::api) fn scroll(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: &api::ScrollCanvas,
) {
    let scrolled = crate::verbs::canvas::scroll(shared, &asked.pane, &asked.to, asked.by_pages);
    let answer = match scrolled {
        Ok(scrolled) => api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::CanvasScrolled(api::CanvasScrolled {
                y_css_px: scrolled.y_css_px,
                height_css_px: scrolled.height_css_px,
                visible_css_px: scrolled.visible_css_px,
            })),
            ..Default::default()
        },
        Err(refused) => done_by_a_window(correlation, Err(refused)),
    };
    shared.api.answer(caller.connection, answer);
}

/// Moves the page of a URL canvas this daemon runs.
pub(in crate::api) fn navigate(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::NavigateCanvas,
) {
    use api::navigate_canvas::Step;

    let r#move = match asked.step() {
        Step::Reload => proto::CanvasMove::Reload,
        Step::Back => proto::CanvasMove::Back,
        Step::Forward => proto::CanvasMove::Forward,
        Step::Unspecified => {
            let reason = "a canvas's page moves by STEP_RELOAD, STEP_BACK or STEP_FORWARD";
            let answer = refused(correlation, api::Refusal::Invalid, reason);
            return shared.api.answer(caller.connection, answer);
        }
    };
    let moved = {
        let url = shared.lock().is_url_canvas(&asked.pane);
        if url == Some(false) {
            Err((zeno_verbs::Reason::Invalid, format!("pane {} is not a URL canvas", asked.pane)))
        } else {
            let asked = proto::NavigateCanvas { asked: 0, pane: asked.pane, r#move: r#move.into() };
            crate::verbs::canvas::navigate_local(shared, asked)
        }
    };
    shared.api.answer(caller.connection, done_by_a_window(correlation, moved));
}

fn access(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    request: proto::pane_request::Request,
) {
    let cause = Cause { connection: caller.connection, correlation };
    canvas::serve(shared, request, Some(&cause), |response| {
        let correlation = cause.correlation.clone();
        let answer = match response {
            Ok(reply) => api::Answer {
                correlation,
                outcome: api::Outcome::Done.into(),
                detail: reply.detail.map(|detail| match *detail {
                    proto::answer::Detail::CanvasWritten(written) => {
                        api::answer::Detail::CanvasWritten(api::CanvasWritten {
                            revision: written.revision,
                        })
                    }
                    proto::answer::Detail::CanvasRead(read) => {
                        let url = read
                            .document
                            .as_ref()
                            .filter(|document| document.kind() == proto::CanvasKind::Url)
                            .and_then(|document| std::str::from_utf8(&document.body).ok())
                            .map(str::to_owned);
                        api::answer::Detail::CanvasRead(api::CanvasRead {
                            revision: read.revision,
                            document: read.document.map(public_document),
                            script_errors: read.script_errors.map(public_script_errors),
                            url,
                        })
                    }
                    other => unreachable!("a canvas read or write cannot answer {other:?}"),
                }),
                ..Default::default()
            },
            Err(failure) => failed(correlation, failure),
        };
        shared.api.answer(caller.connection, answer);
    });
}

fn failed(correlation: String, failure: Failure) -> api::Answer {
    let reason = failure.reply.reason;
    let refusal = match failure.kind {
        FailureKind::Request => match failure.reply.outcome {
            proto::Outcome::NotThere => api::Refusal::NotFound,
            proto::Outcome::AlreadySo => {
                return refused(correlation, api::Refusal::Unavailable, "the canvas id is in use");
            }
            _ => api::Refusal::Invalid,
        },
        FailureKind::Unavailable => api::Refusal::Unavailable,
        FailureKind::Io => api::Refusal::Unspecified,
        FailureKind::DurabilityUnknown => return unknown(correlation, &reason),
    };
    refused(correlation, refusal, reason)
}

fn internal_document(document: api::CanvasDocument) -> proto::CanvasDocument {
    let kind = match document.kind() {
        api::CanvasKind::Unspecified => proto::CanvasKind::Unspecified,
        api::CanvasKind::Markdown => proto::CanvasKind::Markdown,
        api::CanvasKind::Html => proto::CanvasKind::Html,
        api::CanvasKind::Image => proto::CanvasKind::Image,
        api::CanvasKind::Url => proto::CanvasKind::Url,
    };
    proto::CanvasDocument {
        kind: kind.into(),
        body: document.body,
        image_type: document.image_type,
        title: document.title,
        daemon: document.daemon,
    }
}

fn public_document(document: proto::CanvasDocument) -> api::CanvasDocument {
    api::CanvasDocument {
        kind: public_kind(document.kind()).into(),
        body: document.body,
        image_type: document.image_type,
        title: document.title,
        daemon: document.daemon,
    }
}

fn public_script_errors(report: proto::CanvasScriptErrors) -> api::CanvasScriptErrors {
    use api::canvas_script_error::Kind as Public;
    use proto::canvas_script_error::Kind as Internal;

    api::CanvasScriptErrors {
        errors: report
            .errors
            .into_iter()
            .map(|error| {
                let kind = match error.kind() {
                    Internal::Unspecified => Public::Unspecified,
                    Internal::Parse => Public::Parse,
                    Internal::Exception => Public::Exception,
                    Internal::Rejection => Public::Rejection,
                    Internal::Load => Public::Load,
                };
                api::CanvasScriptError {
                    kind: kind.into(),
                    message: error.message,
                    line: error.line,
                    column: error.column,
                    source: error.source,
                }
            })
            .collect(),
        truncated: report.truncated,
    }
}

pub(in crate::api) fn public_kind(kind: proto::CanvasKind) -> api::CanvasKind {
    match kind {
        proto::CanvasKind::Unspecified => api::CanvasKind::Unspecified,
        proto::CanvasKind::Markdown => api::CanvasKind::Markdown,
        proto::CanvasKind::Html => api::CanvasKind::Html,
        proto::CanvasKind::Image => api::CanvasKind::Image,
        proto::CanvasKind::Url => api::CanvasKind::Url,
    }
}
