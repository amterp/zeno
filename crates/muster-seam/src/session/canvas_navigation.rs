//! What a URL canvas's page is asked to do from outside it: a step through what it has shown,
//! and the forwards that carry a page on an SSH machine's loopback to this one.

use muster_core::canvas::{self, CanvasKind};
use muster_core::composition::DaemonId;
use muster_core::diagnostics::poison;
use muster_core::input::{Action, KeyAction, KeyEvent, Modifiers};
use muster_core::mirror::PaneId;

use super::{SESSION, machine_links};

/// Refuses unless `pane` is a URL canvas whose page `canvas_policy` lets load: any other pane
/// has no page to move, and a URL canvas kept off the network shows a refusal in its place.
pub(crate) fn require_url_canvas(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    let session = poison::lock(&SESSION, "session");
    let held = session.backends.get(daemon).and_then(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).map(|held| {
            let name = held.callsign.clone().filter(|callsign| !callsign.is_empty());
            (name, held.kind.canvas().map(|canvas| canvas.info.kind))
        })
    });
    let Some((name, kind)) = held else {
        return Err(format!("no pane called {pane} is open"));
    };
    if kind != Some(CanvasKind::Url) {
        let name = name.unwrap_or_else(|| pane.to_string());
        return Err(format!("pane {name} is not a URL canvas"));
    }
    canvas::url_refusal(session.canvas_policy).map_or(Ok(()), Err)
}

/// The URL canvas action `key` is bound to, for a press the canvas with the keyboard handed
/// over. These chords are matched here and are in no menu, so in any other pane the key goes
/// where it went before.
pub(crate) fn action_for_key(key: &KeyEvent) -> Option<Action> {
    if key.action != KeyAction::Press {
        return None;
    }
    let held = key.modifiers.intersection(Modifiers::CHORD);
    let bindings = super::startup::bindings();
    Action::ALL.into_iter().filter(|action| action.in_url_canvas()).find(|action| {
        bindings.chord(*action).is_some_and(|chord| chord.key == key.key && chord.modifiers == held)
    })
}

/// Lets go of the forwards made for the page of the canvas `pane`, which no longer shows one on
/// its machine's loopback. One a link from the canvas opened in the browser stays until the
/// canvas closes, and so does another pane's.
pub(crate) fn release_page_forwards(daemon: &DaemonId, pane: &PaneId) {
    if !poison::lock(&SESSION, "session").remote(daemon) {
        return;
    }
    let canvas = pane.clone();
    machine_links::release_page_forwards(daemon, move |pane| *pane == canvas);
}
