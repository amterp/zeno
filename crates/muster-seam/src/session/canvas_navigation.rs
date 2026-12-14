//! What a URL canvas's page is asked to do from outside it: a step through what it has shown,
//! and the forwards that carry a page on an SSH machine's loopback to this one.

use std::collections::BTreeMap;
use std::sync::Mutex;

use muster_core::canvas::{self, CanvasKind};
use muster_core::composition::{DaemonId, PaneKey};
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

/// How many times each canvas has asked for a forward for its page.
///
/// A release runs on a thread of its own, so a page that leaves its machine's loopback and comes
/// straight back, as one signing in somewhere does, can ask before the release has run. Asking
/// shares the forward that is still there, so the release must by then leave it alone.
static PAGE_ASKS: Mutex<BTreeMap<PaneKey, u64>> = Mutex::new(BTreeMap::new());

/// Notes that the canvas `pane` wants its page's port forwarded, which calls off a release asked
/// for before this. Called before the forward is made or shared.
pub(crate) fn page_forward_asked(daemon: &DaemonId, pane: &PaneId) {
    let mut asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
    *asks.entry(PaneKey::new(daemon, pane)).or_default() += 1;
}

fn page_asks(canvas: &PaneKey) -> u64 {
    poison::lock(&PAGE_ASKS, "page forwards asked for").get(canvas).copied().unwrap_or_default()
}

/// Lets go of the forwards made for the page of the canvas `pane`, which no longer shows one on
/// its machine's loopback. One a link from the canvas opened in the browser stays until the
/// canvas closes, and so does another pane's.
pub(crate) fn release_page_forwards(daemon: &DaemonId, pane: &PaneId) {
    if !poison::lock(&SESSION, "session").remote(daemon) {
        return;
    }
    machine_links::release_page_forwards(daemon, left_its_page(PaneKey::new(daemon, pane)));
}

/// Whether a pane is `canvas`, with no forward asked for its page since this was called.
fn left_its_page(canvas: PaneKey) -> impl Fn(&PaneId) -> bool + Send + 'static {
    let asks = page_asks(&canvas);
    move |pane| *pane == canvas.pane && page_asks(&canvas) == asks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_that_comes_back_before_its_release_has_run_calls_it_off() {
        let daemon = DaemonId::new("devenv");
        let canvas = PaneKey::new(&daemon, &PaneId::new("returning"));
        page_forward_asked(&daemon, &canvas.pane);
        let left = left_its_page(canvas.clone());
        assert!(left(&canvas.pane));
        assert!(!left(&PaneId::new("another")));
        page_forward_asked(&daemon, &PaneId::new("another"));
        assert!(left(&canvas.pane), "another canvas's page is not this one's");
        page_forward_asked(&daemon, &canvas.pane);
        assert!(!left(&canvas.pane));
        assert!(left_its_page(canvas.clone())(&canvas.pane), "it can leave again");
    }
}
