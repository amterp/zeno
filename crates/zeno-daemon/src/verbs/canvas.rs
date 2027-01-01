//! The canvas verbs, carried out through the functions the daemon's own canvas requests reach,
//! so a verb and a request cannot come to differ.

use std::sync::{Arc, OnceLock, mpsc};

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto::{self as proto, pane_request};
use zeno_lua::host::{
    Beside, CanvasDocument, CanvasDocumentKind, CanvasRead, CanvasScreenshot, CanvasScrolled, Side,
};
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
use crate::canvas::{self, Failure, FailureKind};
use crate::core_actions::{CORE_ACTION_WAIT, Heard};
use crate::session::Shared;

/// The refusal of a URL document that `open_urls` denies, as the public API refuses one. Asked
/// when the verb's turn comes, since the setting can change while it waits for one.
fn denied(shared: &Shared, verb: &str, url: bool) -> Option<Ending> {
    if !url || shared.lock().open_urls_allowed() {
        return None;
    }
    log::info(
        "verb.refused",
        fields! {
            "verb" => verb,
            "reason" => Reason::Policy.as_str(),
            "why" => "open_urls is set to deny in config.toml",
        },
    );
    Some(Ending::refused(Reason::Policy))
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
    show_in_sidebar: Option<bool>,
) -> Carried {
    let mut drawn = Minter::new(Mint::Drawn);
    let pane = drawn.pane().to_string();
    let placement = match beside {
        Some(beside) => proto::placement::Where::Beside(proto::placement::Beside {
            floating: None,
            pane: beside.pane.clone(),
            // A split needs a side, and `zeno canvas open` puts a canvas on the right.
            side: side(beside.side.or(Some(Side::Right))).into(),
            ratio: beside.ratio_percent.map(|percent| f32::from(percent) / 100.0),
            join_zoom: false,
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
        document: Some(proto::canvas::encode(content.clone())),
        show_in_sidebar,
        ..Default::default()
    };
    let (verbs, shared, use_id) = (Arc::clone(verbs), Arc::clone(shared), use_id.clone());
    let url = content.kind == CanvasDocumentKind::Url;
    carried(in_turn("canvas_open", move || {
        let _canvas = shared.canvases.operation();
        if let Some(refused) = denied(&shared, "canvas_open", url) {
            return verbs.ended(use_id, refused);
        }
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
    }))
}

/// Replaces a canvas's document for a verb.
pub(super) fn write(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    use_id: &UseId,
    pane: &str,
    content: &CanvasDocument,
) -> Carried {
    let (verbs, use_id) = (Arc::clone(verbs), use_id.clone());
    carried(replace_document(shared, pane, content, move |ending| verbs.ended(use_id, ending)))
}

/// Replaces the document of the canvas `pane` after every canvas verb taken up before it, and
/// hands `ended` how that went, from the thread that carries the canvas verbs out. A write
/// refused before its turn is the error instead, and `ended` is never called.
pub(crate) fn replace_document(
    shared: &Arc<Shared>,
    pane: &str,
    content: &CanvasDocument,
    ended: impl FnOnce(Ending) + Send + 'static,
) -> Result<(), Ending> {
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
        return Err(Ending::refused(reason));
    }
    let write = pane_request::WriteCanvas {
        pane: pane.to_string(),
        document: Some(proto::canvas::encode(content.clone())),
    };
    let shared = Arc::clone(shared);
    let pane = pane.to_string();
    let url = content.kind == CanvasDocumentKind::Url;
    in_turn("canvas_write", move || {
        if let Some(refused) = denied(&shared, "canvas_write", url) {
            return ended(refused);
        }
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
        ended(ending);
    })
}

/// A picture of the canvas `pane` as its window draws it, or of its whole page, taken by the app this daemon hands
/// `core.` actions to. Only a canvas this daemon runs: the app knows each pane by its daemon,
/// and an ask carried over a link would need the far daemon's app to draw the canvas anyway.
pub(crate) fn screenshot(
    shared: &Shared,
    pane: &str,
    full_page: bool,
) -> Result<CanvasScreenshot, (Reason, String)> {
    let handed = shared.lock().hand_canvas_screenshot(pane, full_page)?;
    match handed.wait() {
        Heard::Screenshot(taken) if taken.refusal.is_empty() => {
            zeno_core::canvas::check_screenshot(&taken.png).map_err(|why| (Reason::Cannot, why))?;
            Ok(CanvasScreenshot {
                png: taken.png,
                width_px: taken.width_px,
                height_px: taken.height_px,
            })
        }
        Heard::Screenshot(taken) => Err((Reason::Cannot, taken.refusal)),
        Heard::Ran(_)
        | Heard::Window(_)
        | Heard::WindowScreenshot(_)
        | Heard::Scrolled(_)
        | Heard::RunnerLeft => Err((
            Reason::NoAnswer,
            "the Zeno window taking the picture closed its connection before sending it; \
             nothing was taken"
                .to_string(),
        )),
        Heard::TimedOut => Err((
            Reason::NoAnswer,
            format!(
                "the Zeno window taking the picture did not send it within {} ms; the window \
                 may be stuck, and nothing was taken",
                CORE_ACTION_WAIT.as_millis()
            ),
        )),
    }
}

/// Scrolls the page of the canvas `pane`, through the app [`screenshot`] asks and for the same
/// canvases.
pub(crate) fn scroll(
    shared: &Shared,
    pane: &str,
    to: &str,
    by_pages: Option<f64>,
) -> Result<CanvasScrolled, (Reason, String)> {
    zeno_core::canvas::CanvasScroll::parse(to, by_pages).map_err(|why| (Reason::Invalid, why))?;
    let ask =
        proto::ScrollCanvas { asked: 0, pane: pane.to_string(), to: to.to_string(), by_pages };
    let handed = shared.lock().hand_canvas_scroll(ask)?;
    match handed.wait() {
        Heard::Scrolled(scrolled) if scrolled.refusal.is_empty() => Ok(CanvasScrolled {
            y_css_px: scrolled.y_css_px,
            height_css_px: scrolled.height_css_px,
            visible_css_px: scrolled.visible_css_px,
        }),
        Heard::Scrolled(scrolled) => Err((Reason::Cannot, scrolled.refusal)),
        Heard::Ran(_)
        | Heard::Window(_)
        | Heard::Screenshot(_)
        | Heard::WindowScreenshot(_)
        | Heard::RunnerLeft => Err((
            Reason::NoAnswer,
            "the Zeno window scrolling the canvas closed its connection before saying so; the page \
             may have moved"
                .to_string(),
        )),
        Heard::TimedOut => Err((
            Reason::NoAnswer,
            format!(
                "the Zeno window scrolling the canvas did not answer within {} ms, so the page may \
                 have moved; the window may be stuck",
                CORE_ACTION_WAIT.as_millis()
            ),
        )),
    }
}

/// Moves the page of a URL canvas, through the app attached to the daemon that runs the canvas.
pub(crate) fn navigate(
    shared: &Shared,
    asked: proto::NavigateCanvas,
) -> Result<(), (Reason, String)> {
    if shared.lock().runs(&asked.pane) {
        return navigate_local(shared, asked);
    }
    let Some(reaching) = shared.api.linked.holding(&asked.pane) else {
        return Err((Reason::NoPane, format!("no pane {} on this daemon", asked.pane)));
    };
    crate::messages::peer::navigate_canvas(shared, &reaching.peer.name, asked)
}

/// Answers a linked daemon's `PeerCall.navigate_canvas` for canvases this daemon runs. Never
/// forwards across links.
pub(crate) fn step_for(shared: &Shared, asked: proto::NavigateCanvas) -> proto::peer_reply::Reply {
    match navigate_local(shared, asked) {
        Ok(()) => proto::peer_reply::Reply::CanvasNavigated(true),
        Err((reason, words)) => proto::peer_reply::Reply::Refused(proto::peer_reply::Refused {
            code: reason.as_str().to_string(),
            words,
            ..Default::default()
        }),
    }
}

pub(crate) fn navigate_local(
    shared: &Shared,
    asked: proto::NavigateCanvas,
) -> Result<(), (Reason, String)> {
    let handed = shared.lock().hand_canvas_navigation(asked)?;
    super::open_url::answered(handed, "moving the canvas's page")
}

/// Sends to the daemon that owns the canvas, with no operation or retry.
pub(crate) fn emit(shared: &Shared, asked: proto::EmitCanvas) -> Result<(), Reason> {
    if shared.lock().runs(&asked.pane) {
        return emit_local(shared, asked);
    }
    let Some(reaching) = shared.api.linked.holding(&asked.pane) else {
        return Err(Reason::NoPane);
    };
    crate::messages::peer::emit_canvas(shared, &reaching.peer.name, asked)
}

pub(crate) fn emit_for(shared: &Shared, asked: proto::EmitCanvas) -> proto::peer_reply::Reply {
    match emit_local(shared, asked) {
        Ok(()) => proto::peer_reply::Reply::CanvasEmitted(true),
        Err(reason) => proto::peer_reply::Reply::Refused(proto::peer_reply::Refused {
            code: reason.as_str().to_string(),
            ..Default::default()
        }),
    }
}

fn emit_local(shared: &Shared, asked: proto::EmitCanvas) -> Result<(), Reason> {
    match shared.lock().emit_canvas(asked).outcome {
        proto::Outcome::Done => Ok(()),
        proto::Outcome::NotThere => Err(Reason::NoPane),
        _ => Err(Reason::Cannot),
    }
}

/// A canvas's document for a plugin of this daemon: read directly when this daemon runs the
/// canvas, or fetched over the peer link from the daemon that does.
pub(crate) fn read(shared: &Shared, pane: &str) -> Result<CanvasRead, Reason> {
    if shared.lock().runs(pane) {
        return from_proto(read_local(shared, pane)?);
    }
    let Some(reaching) = shared.api.linked.holding(pane) else {
        return Err(Reason::NoPane);
    };
    let read = crate::messages::read_canvas(shared, &reaching.peer.name, pane)?;
    from_proto(read)
}

/// Answers a linked daemon's `PeerCall.read_canvas` from canvases this daemon runs. Never
/// forwards across links.
pub(crate) fn read_for(
    shared: &Shared,
    asked: &proto::peer_call::ReadCanvas,
) -> proto::peer_reply::Reply {
    match read_local(shared, &asked.pane) {
        Ok(read) => proto::peer_reply::Reply::CanvasRead(Box::new(read)),
        Err(reason) => proto::peer_reply::Reply::Refused(proto::peer_reply::Refused {
            code: reason.as_str().to_string(),
            ..Default::default()
        }),
    }
}

fn read_local(shared: &Shared, pane: &str) -> Result<proto::CanvasRead, Reason> {
    if !shared.lock().runs(pane) {
        return Err(Reason::NoPane);
    }
    let mut read = Err(Reason::Cannot);
    let asked = pane_request::ReadCanvas { pane: pane.to_string() };
    canvas::serve(shared, pane_request::Request::ReadCanvas(asked), None, |answer| {
        read = match answer {
            Ok(reply) => match reply.detail.map(|detail| *detail) {
                Some(proto::answer::Detail::CanvasRead(canvas)) => Ok(canvas),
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

fn from_proto(read: proto::CanvasRead) -> Result<CanvasRead, Reason> {
    let Some(document) = read.document else {
        return Err(Reason::Cannot);
    };
    let kind = match document.kind() {
        proto::CanvasKind::Html => "html",
        proto::CanvasKind::Image => "image",
        proto::CanvasKind::Url => "url",
        proto::CanvasKind::Markdown | proto::CanvasKind::Unspecified => "markdown",
    };
    Ok(CanvasRead {
        revision: read.revision,
        kind,
        body: document.body,
        image_type: document.image_type,
        title: document.title,
        daemon: document.daemon,
        script_errors: read.script_errors.map(proto::canvas::decode_script_errors),
    })
}

type Work = Box<dyn FnOnce() + Send>;

fn carried(begun: Result<(), Ending>) -> Carried {
    match begun {
        Ok(()) => Carried::Working,
        Err(ending) => Carried::Ended(ending),
    }
}

/// Hands `work` to the one thread that carries the canvas verbs out. Each syncs a file, which
/// the thread that serves every other verb should not wait on, and one thread takes them in the
/// order they were taken up, so two writes to a canvas in a row leave the later document.
fn in_turn(verb: &str, work: impl FnOnce() + Send + 'static) -> Result<(), Ending> {
    static TURNS: OnceLock<Option<mpsc::Sender<Work>>> = OnceLock::new();
    let turns = TURNS.get_or_init(|| {
        let (turns, taken) = mpsc::channel::<Work>();
        let carrying = move || {
            for work in taken {
                work();
            }
        };
        std::thread::Builder::new().name("verb canvas".to_string()).spawn(carrying).ok()?;
        Some(turns)
    });
    if turns.as_ref().is_some_and(|turns| turns.send(Box::new(work)).is_ok()) {
        return Ok(());
    }
    log::warn(
        "verb.canvas.no_thread",
        fields! {
            "verb" => verb,
            "impact" => "the canvas verb was refused `cannot` and nothing was written, as every \
                         later one will be until the daemon restarts",
            "solution" => "the daemon could not start its canvas thread, or the thread ended; \
                           check its thread and memory limits and its log for a panic",
        },
    );
    Err(Ending::refused(Reason::Cannot))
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
