//! What a URL canvas's page is asked to do from outside it: a step through what it has shown,
//! and the forwards that carry a page on an SSH machine's loopback to this one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use zeno_core::canvas::{self, CanvasKind};
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::diagnostics::poison;
use zeno_core::input::{Action, KeyAction, KeyEvent, Modifiers};
use zeno_core::mirror::PaneId;

use super::{SESSION, machine_links};

/// Refuses unless `pane` is a URL canvas whose page `canvas_policy` lets load: any other pane
/// has no page to move, and a URL canvas kept off the network shows a refusal in its place.
/// Why `pane` cannot have its page pictured, if it cannot: it is not open, or not a canvas.
pub(crate) fn require_canvas(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    let session = poison::lock(&SESSION, "session");
    let held = session.backends.get(daemon).and_then(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).map(|held| {
            let name = held.callsign.clone().filter(|callsign| !callsign.is_empty());
            (name, held.kind.canvas().is_some())
        })
    });
    match held {
        None => Err(session.why_no_pane(pane, "there is no page to picture")),
        Some((name, false)) => Err(format!(
            "pane {} is not a canvas; only a canvas's page can be pictured",
            name.unwrap_or_else(|| pane.to_string())
        )),
        Some((_, true)) => Ok(()),
    }
}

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
        return Err(session.why_no_pane(pane, "there is no page to move"));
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
            || bindings.argument_bindings().iter().any(|binding| {
                binding.chord.key == key.key
                    && binding.chord.modifiers == held
                    && Action::parse_catalog(&binding.action) == Some(*action)
            })
    })
}

/// The identity of the daemon whose machine this window calls `machine`. Empty for no name.
pub(crate) fn named_machine(machine: &str) -> Result<String, String> {
    if machine.is_empty() {
        return Ok(String::new());
    }
    super::identity(&DaemonId::new(machine)).ok_or_else(|| {
        format!(
            "this window is not connected to a machine called {machine}; `zeno window` names them"
        )
    })
}

/// The SSH machine that a loopback address means in `pane`, or None when that is this machine: the
/// one its document names, else the pane's own.
pub(crate) fn ssh_machine_of_page(
    daemon: &DaemonId,
    pane: &PaneId,
) -> Result<Option<DaemonId>, String> {
    let held = poison::lock(&SESSION, "session").backends.get(daemon).and_then(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane)?.kind.canvas().map(|canvas| canvas.daemon.clone())
    });
    // Asked with the session let go of: the overlays are locked before it elsewhere.
    let machine = match held.filter(|identity| !identity.is_empty()) {
        Some(identity) => super::attached_as(&identity),
        None => Some(daemon.clone()),
    };
    // Looked up once, so that a machine which detaches meanwhile is never taken for this one.
    let session = poison::lock(&SESSION, "session");
    machine
        .and_then(|machine| {
            let is_ssh = session.backends.get(&machine)?.remote_host.is_some();
            Some(is_ssh.then_some(machine))
        })
        .ok_or_else(|| "the page is on a machine that this window is not connected to".to_string())
}

/// What the page of a canvas has asked to have forwarded, and where from.
///
/// A release runs on a thread of its own, so a page that leaves its machine's loopback and comes
/// straight back, as one signing in somewhere does, can ask before the release has run. Asking
/// shares the forward that is still there, so the release must by then leave it alone.
#[derive(Default)]
struct PageForwardTrack {
    asks: u64,
    /// The machine of the forwards that the page holds now.
    from: Option<DaemonId>,
    /// The machines besides the canvas's own that a forward was made from, for its page or for a
    /// link in it.
    elsewhere: BTreeSet<DaemonId>,
}

static PAGE_ASKS: Mutex<BTreeMap<PaneKey, PageForwardTrack>> = Mutex::new(BTreeMap::new());

/// Notes that `canvas` wants its page's port on `machine` forwarded, which calls off a release
/// asked for before this. Called before the forward is made or shared.
pub(crate) fn page_forward_asked(canvas: &PaneKey, machine: &DaemonId) {
    let mut asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
    let entry = asks.entry(canvas.clone()).or_default();
    entry.asks += 1;
    entry.from = Some(machine.clone());
}

/// Notes that a port of `machine` is forwarded for `pane`, which has to be let go of on that
/// machine when the pane closes. Called before the forward is made.
pub(super) fn forwarded_from(pane: &PaneKey, machine: &DaemonId) {
    if pane.daemon != *machine {
        let mut asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
        asks.entry(pane.clone()).or_default().elsewhere.insert(machine.clone());
    }
}

/// Whether `pane`, of another machine, has forwards from `machine`.
pub(super) fn is_forwarded_elsewhere(machine: &DaemonId, pane: &PaneId) -> bool {
    poison::lock(&PAGE_ASKS, "page forwards asked for")
        .iter()
        .any(|(key, entry)| key.pane == *pane && entry.elsewhere.contains(machine))
}

/// The other machines that panes of `daemon` which `closed` names had forwards from. Asked once
/// for each pane, as its forwards are let go of.
pub(super) fn take_forwarded_elsewhere(
    daemon: &DaemonId,
    closed: impl Fn(&PaneId) -> bool,
) -> Vec<(DaemonId, PaneId)> {
    let mut asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
    let closed = asks.iter_mut().filter(|(key, _)| key.daemon == *daemon && closed(&key.pane));
    closed
        .flat_map(|(key, entry)| {
            let machines = std::mem::take(&mut entry.elsewhere);
            machines.into_iter().map(|machine| (machine, key.pane.clone()))
        })
        .collect()
}

fn page_asks(canvas: &PaneKey) -> (u64, Option<DaemonId>) {
    let asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
    asks.get(canvas).map_or((0, None), |entry| (entry.asks, entry.from.clone()))
}

/// Whether the page of `canvas` still wants a forward from `machine`.
pub(super) fn still_wants(canvas: &PaneKey, machine: &DaemonId) -> bool {
    page_asks(canvas).1.as_ref() == Some(machine)
}

/// Lets go of a forward from `machine` that came up after the page of `canvas` had left it: the
/// release that went with leaving may have run before there was anything to let go of.
pub(super) fn release_late_forward(canvas: &PaneKey, machine: &DaemonId) {
    machine_links::release_page_forwards(machine, left_its_page(canvas.clone(), machine.clone()));
}

/// Lets go of the forwards that canvases of `daemon` have from other machines, once this window no
/// longer follows it and so never hears that they close.
pub(super) fn detached(daemon: &DaemonId) {
    for (machine, pane) in forget_forwards_of(daemon) {
        machine_links::release_forwards(&machine, move |closed| *closed == pane);
    }
}

fn forget_forwards_of(daemon: &DaemonId) -> Vec<(DaemonId, PaneId)> {
    let mut asks = poison::lock(&PAGE_ASKS, "page forwards asked for");
    for (_, entry) in asks.iter_mut().filter(|(key, _)| key.daemon == *daemon) {
        entry.from = None;
    }
    drop(asks);
    take_forwarded_elsewhere(daemon, |_| true)
}

/// Forgets the forwards that `canvas` holds for its page, and returns their machine.
fn take_active_page_forward(canvas: &PaneKey) -> Option<DaemonId> {
    poison::lock(&PAGE_ASKS, "page forwards asked for").get_mut(canvas)?.from.take()
}

/// Whether a canvas that changed still wants the forwards it holds: its page is still one of the
/// web, and on the same machine.
pub(super) fn keeps_its_forwards(daemon: &DaemonId, pane: &PaneId, is_url: bool) -> bool {
    let from = page_asks(&PaneKey::new(daemon, pane)).1;
    is_url && from.is_none_or(|from| ssh_machine_of_page(daemon, pane) == Ok(Some(from)))
}

/// Lets go of the forwards made for the page of the canvas `pane`, which no longer shows one on
/// that machine's loopback. One a link from the canvas opened in the browser stays until the
/// canvas closes, and so does another pane's.
pub(crate) fn release_page_forwards(daemon: &DaemonId, pane: &PaneId) {
    let key = PaneKey::new(daemon, pane);
    if let Some(machine) = take_active_page_forward(&key) {
        machine_links::release_page_forwards(&machine, left_its_page(key, machine.clone()));
    }
}

/// Whether a pane is `canvas`, with no forward from `machine` asked for its page since this was
/// called.
fn left_its_page(canvas: PaneKey, machine: DaemonId) -> impl Fn(&PaneId) -> bool + Send + 'static {
    let (asks, _) = page_asks(&canvas);
    move |pane| {
        let (now, from) = page_asks(&canvas);
        *pane == canvas.pane && (now == asks || from.as_ref() != Some(&machine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(name: &str) -> PaneKey {
        PaneKey::new(&DaemonId::new("devenv"), &PaneId::new(name))
    }

    #[test]
    fn a_page_that_comes_back_before_its_release_has_run_calls_it_off() {
        let (page, devenv) = (canvas("returning"), DaemonId::new("devenv"));
        page_forward_asked(&page, &devenv);
        let left = left_its_page(page.clone(), devenv.clone());
        assert!(left(&page.pane));
        assert!(!left(&PaneId::new("another")));
        page_forward_asked(&canvas("another"), &devenv);
        assert!(left(&page.pane), "another canvas's page is not this one's");
        page_forward_asked(&page, &devenv);
        assert!(!left(&page.pane));
        assert!(left_its_page(page.clone(), devenv)(&page.pane), "it can leave again");
    }

    #[test]
    fn a_page_that_went_to_another_machine_has_left_the_first_one() {
        let (page, devenv) = (canvas("moving"), DaemonId::new("devenv"));
        page_forward_asked(&page, &devenv);
        let left = left_its_page(page.clone(), devenv);
        page_forward_asked(&page, &DaemonId::new("second"));
        assert!(left(&page.pane));
        assert_eq!(take_active_page_forward(&page), Some(DaemonId::new("second")));
    }

    #[test]
    fn release_skips_panes_with_no_active_page_forward_ask() {
        assert_eq!(take_active_page_forward(&canvas("never-asked")), None);

        let (asked, devenv) = (canvas("asked-once"), DaemonId::new("devenv"));
        page_forward_asked(&asked, &devenv);
        assert_eq!(take_active_page_forward(&asked), Some(devenv));
        assert_eq!(take_active_page_forward(&asked), None, "a second release is a no-op");
    }

    #[test]
    fn a_page_wants_no_forward_from_a_machine_it_has_left() {
        let (page, devenv, second) =
            (canvas("leaving"), DaemonId::new("devenv"), DaemonId::new("second"));
        page_forward_asked(&page, &devenv);
        assert!(still_wants(&page, &devenv));
        page_forward_asked(&page, &second);
        assert!(!still_wants(&page, &devenv));
        take_active_page_forward(&page);
        assert!(!still_wants(&page, &second), "it went to a page that needs none");
    }

    #[test]
    fn the_canvases_of_a_machine_that_detaches_let_go_of_forwards_from_the_others() {
        let (gone, second) = (DaemonId::new("gone"), DaemonId::new("second"));
        let page = PaneKey::new(&gone, &PaneId::new("stranded"));
        page_forward_asked(&page, &second);
        forwarded_from(&page, &second);
        assert_eq!(forget_forwards_of(&gone), [(second.clone(), page.pane.clone())]);
        assert!(!is_forwarded_elsewhere(&second, &page.pane));
        assert!(!still_wants(&page, &second), "a forward still being made is let go of too");
        assert_eq!(forget_forwards_of(&gone), []);
    }

    #[test]
    fn a_forward_from_another_machine_is_let_go_of_there_when_its_pane_closes() {
        let (pane, second) = (canvas("closing"), DaemonId::new("second"));
        forwarded_from(&pane, &pane.daemon);
        assert!(!is_forwarded_elsewhere(&pane.daemon, &pane.pane));
        forwarded_from(&pane, &second);
        assert!(is_forwarded_elsewhere(&second, &pane.pane), "the pane is not of that machine");
        let closed = |name: &PaneId| *name == pane.pane;
        assert_eq!(take_forwarded_elsewhere(&second, closed), []);
        let let_go = take_forwarded_elsewhere(&pane.daemon, closed);
        assert_eq!(let_go, [(second.clone(), pane.pane.clone())]);
        assert!(!is_forwarded_elsewhere(&second, &pane.pane));
    }
}
