//! What a canvas's page asks for through `window.muster`: a post as the canvas, or a plugin's
//! action run for it.
//!
//! The page is a document a model wrote, so nothing it sends is taken on trust. Whether the
//! pane is a canvas with a bridge at all is read from the mirror and the `canvas_policy`
//! setting here, whatever the shell that forwarded the call believed, and so is the pane that
//! opened it. The daemon repeats the checks that are its own to make.

use std::sync::Arc;

use muster_core::canvas::{CanvasDocumentKind, CanvasKind, CanvasPolicy};
use muster_core::composition::DaemonId;
use muster_core::diagnostics::poison;
use muster_core::intent::{ActionCaller, BackendChannel, CanvasPosted, PluginActionStep, Refusal};
use muster_core::mirror::backend::{Pane, PaneId, PluginPaneUse};
use muster_core::mirror::{Health, Mirror};
use muster_core::pane_address::{self, Address, Candidate};

use super::SESSION;

/// The most a post may say, which is the daemon's limit on any message.
const LARGEST_BODY_BYTES: usize = 1024 * 1024;
/// The most arguments a page may hand an action.
const LARGEST_ARGS_BYTES: usize = 64 * 1024;

fn declined(why: impl Into<String>) -> Refusal {
    Refusal::Declined(why.into())
}

/// What a page is shown of the canvas it is drawn in.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) callsign: String,
    /// The opening pane's callsign, its id once it has closed, or nothing when no pane opened
    /// the canvas.
    pub(crate) opener: String,
}

/// Whether `pane` is a canvas whose page has `window.muster` under the setting in force.
fn bridged(pane: &Pane, mode: muster_core::canvas::CanvasPolicyMode) -> bool {
    pane.kind.canvas().is_some_and(|canvas| {
        canvas.info.kind == CanvasKind::Html
            && CanvasPolicy::for_document(CanvasDocumentKind::Html, mode).bridge_enabled
    })
}

fn shown(mirror: &Mirror, pane: &PaneId) -> String {
    mirror
        .pane(pane)
        .and_then(|pane| pane.callsign.clone().filter(|callsign| !callsign.is_empty()))
        .unwrap_or_else(|| pane.to_string())
}

/// The canvas `pane` on `daemon` as its page may know it, or nothing for a pane with no bridge.
pub(crate) fn identity(daemon: &DaemonId, pane: &PaneId) -> Option<Identity> {
    let session = poison::lock(&SESSION, "session");
    let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
    let canvas = mirror.pane(pane).filter(|pane| bridged(pane, session.canvas_policy))?;
    let opener = canvas.kind.canvas()?.opened_by.as_ref();
    Some(Identity {
        callsign: canvas.callsign.clone().unwrap_or_default(),
        opener: opener.map(|opener| shown(&mirror, opener)).unwrap_or_default(),
    })
}

/// Refuses a call for a pane whose page has no bridge: a terminal, a Markdown or image canvas,
/// and an HTML one while `canvas_policy` withholds it.
fn check_bridged(
    mirror: &Mirror,
    pane: &PaneId,
    mode: muster_core::canvas::CanvasPolicyMode,
) -> Result<(), Refusal> {
    let Some(found) = mirror.pane(pane) else {
        return Err(declined(format!("no pane called {pane}")));
    };
    if bridged(found, mode) {
        return Ok(());
    }
    Err(declined(format!(
        "pane {} has no window.muster: only an HTML canvas has one, and only while \
         canvas_policy is \"unrestricted\"",
        shown(mirror, pane)
    )))
}

/// Posts `body` as the canvas `pane`.
pub(crate) fn post(
    daemon: &DaemonId,
    pane: &PaneId,
    body: &str,
    group: Option<&str>,
    delivery: Option<&str>,
) -> Result<CanvasPosted, Refusal> {
    if body.len() > LARGEST_BODY_BYTES {
        return Err(declined(format!(
            "the message is {} bytes, over the {LARGEST_BODY_BYTES} a message may be",
            body.len()
        )));
    }
    let channel = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(declined(format!("{daemon} is no longer attached")));
        };
        check_bridged(&poison::lock(&backend.mirror, "mirror"), pane, session.canvas_policy)?;
        Arc::clone(&backend.channel)
    };
    channel.post_from_canvas(pane, body, group, delivery)
}

/// The pane in `mirror` that a page called `typed`, by its id, callsign or name, if one is open
/// there.
fn named_pane(mirror: &Mirror, typed: &str) -> Result<Option<PaneId>, Refusal> {
    let candidates: Vec<Candidate<'_>> = mirror
        .panes()
        .map(|pane| Candidate {
            pane: pane.id.as_str(),
            name: muster_core::roster::pane_name(pane),
            callsign: pane.callsign.as_deref().filter(|word| !word.is_empty()),
            machine: "",
            former: &pane.former_names,
        })
        .collect();
    match pane_address::resolve(typed, &candidates) {
        Address::Pane(id) => Ok(Some(PaneId::new(&id))),
        Address::Ambiguous(why) | Address::Renamed(why) => Err(declined(why)),
        Address::AsTyped => Ok(Some(PaneId::new(typed)).filter(|id| mirror.pane(id).is_some())),
    }
}

/// Why a pane a page named is not one its canvas may act on: another daemon holds it, or
/// nothing does.
fn not_here(session: &super::Session, daemon: &DaemonId, typed: &str) -> Refusal {
    let elsewhere = session.backends.iter().any(|(other, backend)| {
        other != daemon
            && poison::lock(&backend.mirror, "mirror").panes().any(|pane| {
                pane.id.as_str() == typed
                    || pane.callsign.as_deref() == Some(typed)
                    || pane.name.as_deref() == Some(typed)
            })
    });
    declined(if elsewhere {
        format!("pane {typed} is on another machine than this canvas")
    } else {
        format!("no pane called {typed}")
    })
}

/// The pane that opened `canvas`, which is what its page acts on when it names no pane.
fn opener(mirror: &Mirror, canvas: &PaneId) -> Result<PaneId, Refusal> {
    let opener = mirror.pane(canvas).and_then(|pane| pane.kind.canvas()?.opened_by.clone());
    let Some(opener) = opener else {
        return Err(declined("canvas has no opening pane"));
    };
    if mirror.pane(&opener).is_none() {
        return Err(declined(format!("opening pane {opener} is closed")));
    }
    Ok(opener)
}

/// Runs the plugin action `action` for the canvas `canvas`, about the pane the page named or
/// else the pane that opened the canvas.
pub(crate) fn run_action(
    daemon: &DaemonId,
    canvas: &PaneId,
    action: &str,
    args_json: &str,
    pane: Option<&str>,
) -> Result<PluginActionStep, Refusal> {
    if action.starts_with("core.") {
        return Err(declined(format!(
            "{action} is one of Muster's own actions, and a canvas runs plugin actions only"
        )));
    }
    if args_json.len() > LARGEST_ARGS_BYTES {
        return Err(declined(format!(
            "the action's arguments are {} bytes, over the {LARGEST_ARGS_BYTES} a canvas may \
             pass",
            args_json.len()
        )));
    }
    let (channel, target): (Arc<dyn BackendChannel>, Option<PaneId>) = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(declined(format!("{daemon} is no longer attached")));
        };
        // A pane the page named is settled first, so what is said of it does not depend on
        // the action. One mirror is held at a time: the others are read once this one is let go.
        let named = {
            let mirror = poison::lock(&backend.mirror, "mirror");
            check_bridged(&mirror, canvas, session.canvas_policy)?;
            pane.map(|typed| named_pane(&mirror, typed)).transpose()?
        };
        if let (Some(None), Some(typed)) = (&named, pane) {
            return Err(not_here(&session, daemon, typed));
        }
        let mirror = poison::lock(&backend.mirror, "mirror");
        let listed = mirror.plugin_actions().iter().find(|listed| listed.id == action);
        let Some(listed) = listed.filter(|_| mirror.health() == Health::Connected) else {
            return Err(declined(format!("no plugin action called {action} on {daemon}")));
        };
        let takes_pane = listed.pane != PluginPaneUse::None;
        let target = match named.flatten() {
            Some(named) => takes_pane.then_some(named),
            None if takes_pane => Some(opener(&mirror, canvas)?),
            None => None,
        };
        (Arc::clone(&backend.channel), target)
    };
    channel.run_plugin_action(
        action,
        args_json,
        target.as_ref(),
        Some(canvas),
        ActionCaller::Canvas,
        None,
    )
}
