//! Panes that float over whichever tab their window shows.
//!
//! Two daemons each keep one fact about such a pane. The workstation's keeps its place in the
//! window, which reaches the windows here with the rest of the workspace ([`workspace_sync`]):
//! a person's move, resize, minimize or restack changes the window's own copy at once and is
//! sent after. The pane's own daemon keeps that the pane floats over a window at all, and a
//! pane is drawn floating only once it says so.
//!
//! The two can disagree: a request reached one daemon and not the other, or one of them
//! changed while this app was away. This app hears both, so it carries the correction
//! ([`settle`]), by the rules both daemons share (`zeno_core::window_float`). It does so
//! only from what each daemon has said since it last connected. A mirror kept while a machine
//! is away is a guess, and acting on one would hide or forget a pane that is only unreachable.

use std::collections::BTreeMap;
use std::sync::{Arc, MutexGuard};

use zeno_core::composition::workspace::WindowFloat;
use zeno_core::composition::{DaemonId, PaneKey, WindowName};
use zeno_core::diagnostics::poison;
use zeno_core::floating::{Bounds, Change};
use zeno_core::intent::{BackendChannel, BackendIntent, Outcome, Refusal, Side};
use zeno_core::mirror::Mirror;
use zeno_core::mirror::backend::{Health, Pane, TabId};
use zeno_core::window_float::{Claim, Entry, Owner, OwnerAsk, Verdict, reconcile};

use super::intents::submit_on;
use super::{SESSION, Session, WindowId, publish, workspace_sync};

impl Session {
    /// The open window whose floating panes include `pane`.
    pub(super) fn window_floating(&self, pane: &PaneKey) -> Option<WindowId> {
        self.windows
            .opened()
            .into_iter()
            .find(|window| self.windows[*window].window_float(pane).is_some())
    }

    /// The panes floating over a window that their own daemons say float over it, from the
    /// back of its stack to the front.
    pub(super) fn window_floats_drawn(
        &self,
        window: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Vec<WindowFloat> {
        let held = &self.windows[window];
        let Some(workstation) = workspace_sync::identity(self) else { return Vec::new() };
        held.floating
            .iter()
            .filter(|float| {
                mirrors
                    .get(&float.pane.daemon)
                    .and_then(|mirror| Some((mirror, mirror.pane(&float.pane.pane)?)))
                    .is_some_and(|(mirror, pane)| {
                        says_it_floats_over(pane, &workstation, &held.name)
                            && !still_in_a_shown_tab(mirror, pane)
                    })
            })
            .cloned()
            .collect()
    }

    /// The panes a window lists as floating over it: every one it draws, and as minimized, each
    /// one whose own daemon says it floats here before its place in the window has been heard.
    ///
    /// The two are said by separate messages, in no order. The shell takes a pane left out of the
    /// list for closed and ends its bridge, and the one it starts when the place arrives can find
    /// the first still attached and be refused.
    pub(super) fn window_floats_listed(
        &self,
        window: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Vec<WindowFloat> {
        let held = &self.windows[window];
        let Some(workstation) = workspace_sync::identity(self) else { return Vec::new() };
        let unplaced = mirrors.iter().flat_map(|(daemon, mirror)| {
            mirror
                .panes()
                .filter(|pane| {
                    says_it_floats_over(pane, &workstation, &held.name)
                        && !still_in_a_shown_tab(mirror, pane)
                })
                .map(|pane| WindowFloat {
                    pane: PaneKey::new(daemon, &pane.id),
                    bounds: Bounds::CENTERED,
                    minimized: true,
                    rev: pane.window_float_rev,
                })
                .filter(|float| held.window_float(&float.pane).is_none())
        });
        unplaced.chain(self.window_floats_drawn(window, mirrors)).collect()
    }

    /// Where a pane floats now, over a window or in the tab its own daemon holds it in.
    fn own_float_place(&self, pane: &PaneKey) -> Option<Bounds> {
        if let Some(window) = self.window_floating(pane) {
            return self.windows[window].window_float(pane).map(|float| float.bounds);
        }
        let mirror = poison::lock(&self.backends.get(&pane.daemon)?.mirror, "mirror");
        let tab = mirror.tab(&mirror.pane(&pane.pane)?.tab)?;
        tab.float(&pane.pane).map(|float| float.bounds)
    }
}

fn says_it_floats_over(pane: &Pane, workstation: &str, window: &WindowName) -> bool {
    pane.window_float
        .as_ref()
        .is_some_and(|over| over.workstation == workstation && over.window == window.as_str())
}

/// Whether a pane's tab, one a window can show, still draws it. A daemon says that a pane floats
/// before it takes the pane out of its tab, and until it has, the pane is a tile there.
fn still_in_a_shown_tab(mirror: &Mirror, pane: &Pane) -> bool {
    mirror.tab(&pane.tab).is_some_and(|tab| !tab.hidden && tab.local_members().contains(&&pane.id))
}

/// Where a pane floated with no place asked for goes: over `tab`, or with none over the window
/// `asked` itself. One that floats already, over any tab or window, keeps its place. Another gets
/// the next one free of the panes floating there, minimized or not, on whichever machine.
pub(crate) fn float_place(asked: WindowId, tab: Option<&TabId>, pane: Option<&PaneKey>) -> Bounds {
    let session = poison::lock(&SESSION, "session");
    if let Some(own) = pane.and_then(|pane| session.own_float_place(pane)) {
        return own;
    }
    let window = tab.and_then(|tab| session.window_holding(tab)).unwrap_or(asked);
    let held = &session.windows[window];
    let over_window = held.floating.iter().map(|float| float.bounds);
    let over_tab = tab.or(held.composition.showing()).into_iter().flat_map(|tab| {
        session.backends.values().flat_map(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let floats = mirror.tab(tab).map(|tab| &tab.copy.floating);
            floats.into_iter().flatten().map(|float| float.bounds).collect::<Vec<_>>()
        })
    });
    Bounds::for_new(over_window.chain(over_tab))
}

/// Whether a pane floats over a window open here.
pub(crate) fn floats(pane: &PaneKey) -> bool {
    poison::lock(&SESSION, "session").window_floating(pane).is_some()
}

pub(super) fn resize(pane: &PaneKey, side: Side, fraction: Option<f32>) -> Option<Outcome> {
    let moved = edit(pane, |floats, at| {
        let bounds = &mut floats[at].bounds;
        let resized = bounds.resized(side, fraction);
        let moved = resized != *bounds;
        *bounds = resized;
        moved
    })
    .ok()?;
    if moved {
        publish("window_float");
    }
    Some(Outcome { unchanged: !moved, ..Outcome::default() })
}

/// Changes how a pane floats over a window: `Float` puts it over `asked`, out of whatever tab
/// or window holds it, and every other change is to a pane already floating over one.
pub(crate) fn change(asked: WindowId, pane: &PaneKey, change: Change) -> Result<(), Refusal> {
    match change {
        Change::Float(bounds) => float(asked, pane, bounds)?,
        Change::Tile => tile(pane)?,
        Change::Bounds(bounds) => {
            inside(bounds)?;
            edit(pane, |floats, at| floats[at].bounds = bounds)?;
        }
        Change::Minimized(minimized) => edit(pane, |floats, at| floats[at].minimized = minimized)?,
        Change::StackPosition(position) => edit(pane, |floats, at| {
            let float = floats.remove(at);
            floats.insert(position.index(floats.len() + 1), float);
        })?,
    }
    publish("window_float");
    Ok(())
}

fn inside(bounds: Bounds) -> Result<(), Refusal> {
    if bounds.is_inside_tab() {
        Ok(())
    } else {
        Err(Refusal::Declined("a floating pane stays inside its window".into()))
    }
}

fn not_floating(pane: &PaneKey) -> Refusal {
    Refusal::NotThere(format!("pane {} floats over no window here", pane.pane))
}

fn edit<T>(
    pane: &PaneKey,
    apply: impl FnOnce(&mut Vec<WindowFloat>, usize) -> T,
) -> Result<T, Refusal> {
    let mut session = poison::lock(&SESSION, "session");
    let window = session.window_floating(pane).ok_or_else(|| not_floating(pane))?;
    let floats = &mut session.windows[window].floating;
    let at =
        floats.iter().position(|float| &float.pane == pane).ok_or_else(|| not_floating(pane))?;
    Ok(apply(floats, at))
}

fn float(asked: WindowId, pane: &PaneKey, bounds: Bounds) -> Result<(), Refusal> {
    inside(bounds)?;
    let mut guard = poison::lock(&SESSION, "session");
    let session = &mut *guard;
    let speaks = |daemon: &DaemonId| {
        session.backends.get(daemon).is_some_and(|backend| backend.follower.speaks_window_floats())
    };
    let Some(workstation) = workspace_sync::workstation(session).filter(|daemon| speaks(daemon))
    else {
        return Err(Refusal::Declined(
            "no daemon on this machine keeps a place for a pane floating over a window".into(),
        ));
    };
    let Some(owner) = session.backends.get(&pane.daemon) else {
        return Err(Refusal::NotThere(format!("no machine {} here", pane.daemon)));
    };
    if !speaks(&pane.daemon) {
        return Err(Refusal::Declined(format!(
            "the daemon on {} is unreachable or too old to float a pane over a window",
            pane.daemon
        )));
    }
    let rev = {
        let mirror = poison::lock(&owner.mirror, "mirror");
        let Some(held) = mirror.pane(&pane.pane) else {
            return Err(Refusal::NotThere(format!("no pane {} on {}", pane.pane, pane.daemon)));
        };
        if held.quick_terminal {
            return Err(Refusal::Declined("the quick terminal stays in its own panel".into()));
        }
        held.window_float_rev
    };
    log_floated(&workstation, &session.windows[asked].name);
    for window in session.windows.values_mut() {
        window.floating.retain(|float| &float.pane != pane);
    }
    let window = &mut session.windows[asked];
    // The pane's own count, which the workstation's daemon gives the place a count above.
    window.floating.push(WindowFloat { pane: pane.clone(), bounds, minimized: false, rev });
    window.float_keyboard = Some(pane.clone());
    Ok(())
}

fn log_floated(workstation: &DaemonId, window: &WindowName) {
    zeno_core::diagnostics::log::info(
        "window_float.asked",
        zeno_core::fields! {
            "workstation" => workstation.to_string(),
            "window" => window.to_string(),
        },
    );
}

/// Puts a floating pane back where it was before it floated. Its own daemon is asked first:
/// an unreachable one refuses, and the pane stays floating rather than going hidden.
fn tile(pane: &PaneKey) -> Result<(), Refusal> {
    let (channel, rev) = {
        let session = poison::lock(&SESSION, "session");
        session.window_floating(pane).ok_or_else(|| not_floating(pane))?;
        let owner = session
            .backends
            .get(&pane.daemon)
            .ok_or_else(|| Refusal::NotThere(format!("no machine {} here", pane.daemon)))?;
        let mirror = poison::lock(&owner.mirror, "mirror");
        let held = mirror
            .pane(&pane.pane)
            .ok_or_else(|| Refusal::NotThere(format!("no pane {}", pane.pane)))?;
        (Arc::clone(&owner.channel), held.window_float_rev)
    };
    let intent = BackendIntent::LeaveWindowFloat { pane: pane.pane.clone(), rev, show: true };
    submit_on(&*channel, &intent)?;
    let mut session = poison::lock(&SESSION, "session");
    for window in session.windows.values_mut() {
        window.floating.retain(|float| &float.pane != pane);
    }
    Ok(())
}

/// Puts the keyboard on a pane floating over a window open here, restored and in front, and
/// answers which window that is and whether it moved: not when a request has moved the keyboard
/// by hand since `since` (`super::focus_unless_moved`). `None` when the pane floats over none.
pub(super) fn focus(pane: &PaneKey, since: Option<u64>) -> Option<(WindowId, bool)> {
    let mut session = poison::lock(&SESSION, "session");
    let window = session.window_floating(pane)?;
    if !session.keyboard_unmoved_since(since) {
        return Some((window, false));
    }
    let held = &mut session.windows[window];
    let at = held.floating.iter().position(|float| &float.pane == pane)?;
    let mut float = held.floating.remove(at);
    float.minimized = false;
    held.floating.push(float);
    held.float_keyboard = Some(pane.clone());
    Some((window, true))
}

/// What each daemon is owed for the two accounts of every floating pane to agree, with whom
/// to ask. Nothing while a request to the workstation's daemon is unanswered, since its account
/// is then about to change, and nothing about a pane whose daemon has not been heard since it
/// connected, or on a machine the workspace does not list yet: its place may be recorded under
/// another name for that machine, which the daemon changes once it is told this one.
fn verdicts(session: &Session) -> Vec<(PaneKey, Verdict)> {
    let connected = |daemon: &DaemonId| {
        session.backends.get(daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.health() == Health::Connected && !mirror.restoring()
        })
    };
    let Some(workspace) = workspace_sync::settled(session) else { return Vec::new() };
    let identity = workspace.daemon_identity.as_str();
    let Some(workstation) = workspace_sync::workstation(session).filter(&connected) else {
        return Vec::new();
    };
    if identity.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut placed: Vec<&PaneKey> = Vec::new();
    for window in &workspace.windows {
        for float in &window.floating {
            placed.push(&float.pane);
            let owner = match session.backends.get(&float.pane.daemon) {
                Some(backend) if connected(&float.pane.daemon) => {
                    let mirror = poison::lock(&backend.mirror, "mirror");
                    match mirror.pane(&float.pane.pane) {
                        None => OwnerSaid::Gone,
                        Some(pane) => {
                            OwnerSaid::Held(pane.window_float.clone(), pane.window_float_rev)
                        }
                    }
                }
                _ => OwnerSaid::Unheard,
            };
            let entry =
                Entry { window: window.name.as_str(), rev: float.rev, window_open: window.open };
            found.push((float.pane.clone(), reconcile(identity, owner.as_owner(), Some(entry))));
        }
    }
    for (daemon, backend) in &session.backends {
        // The workstation's daemon holds both accounts of its own panes and hides one with no place
        // itself. Here the mark can arrive before the place it already has.
        if daemon == &workstation {
            continue;
        }
        let listed = workspace.shared.daemons.iter().any(|listed| &listed.id == daemon);
        if !listed || !connected(daemon) {
            continue;
        }
        let mirror = poison::lock(&backend.mirror, "mirror");
        for pane in mirror.panes() {
            let key = PaneKey::new(daemon, &pane.id);
            if pane.window_float.is_none() || placed.contains(&&key) {
                continue;
            }
            let owner = OwnerSaid::Held(pane.window_float.clone(), pane.window_float_rev);
            found.push((key, reconcile(identity, owner.as_owner(), None)));
        }
    }
    found.retain(|(_, verdict)| *verdict != Verdict::default());
    found
}

/// A pane's own daemon's account of it, held so that [`Owner`] can borrow from it.
enum OwnerSaid {
    Unheard,
    Gone,
    Held(Option<zeno_core::window_float::FloatsOver>, u64),
}

impl OwnerSaid {
    fn as_owner(&self) -> Owner<'_> {
        match self {
            OwnerSaid::Unheard => Owner::Unheard,
            OwnerSaid::Gone => Owner::Gone,
            OwnerSaid::Held(over, rev) => Owner::Held {
                floats_over: over
                    .as_ref()
                    .map(|over| Claim { workstation: &over.workstation, window: &over.window }),
                rev: *rev,
            },
        }
    }
}

/// Whether the two accounts of some floating pane disagree in a way not yet acted on, for a
/// caller on a thread that must not wait on a daemon to decide whether to have [`settle`] run.
pub(super) fn unsettled(session: &Session) -> bool {
    verdicts(session)
        .iter()
        .any(|(pane, verdict)| workspace_sync::asked(session).get(pane) != Some(verdict))
}

/// What a pass over the floating panes left to do once the session's lock is let go.
pub(super) type OwnerAsks = Vec<(Arc<dyn BackendChannel>, BackendIntent)>;

/// Carries out what the two accounts of each floating pane call for: a place the pane's daemon
/// disowns is dropped here and owed to the workstation's daemon, and what a pane's daemon is to
/// be asked is answered for [`ask`] to send. Each verdict is acted on once; the same one found
/// again was refused or is on its way, and asking again would repeat it at every change.
pub(super) fn settle(session: &mut Session) -> OwnerAsks {
    let found = verdicts(session);
    let mut asks = OwnerAsks::new();
    let mut dropped = false;
    workspace_sync::asked_mut(session).retain(|pane, _| found.iter().any(|(held, _)| held == pane));
    for (pane, verdict) in found {
        if workspace_sync::asked(session).get(&pane) == Some(&verdict) {
            continue;
        }
        if verdict.drop_entry {
            for window in session.windows.values_mut() {
                window.floating.retain(|float| float.pane != pane);
            }
            workspace_sync::drop_float(session, &pane);
            dropped = true;
        }
        let workstation = workspace_sync::identity(session).unwrap_or_default();
        let intent = verdict.owner.clone().map(|ask| match ask {
            OwnerAsk::Hide { rev } => {
                BackendIntent::LeaveWindowFloat { pane: pane.pane.clone(), rev, show: false }
            }
            OwnerAsk::Float { window, rev } => {
                BackendIntent::FloatOverWindow { pane: pane.pane.clone(), workstation, window, rev }
            }
        });
        if let Some(intent) = intent
            && let Some(channel) = session.channel_of(&pane.daemon)
        {
            asks.push((channel, intent));
        }
        workspace_sync::asked_mut(session).insert(pane, verdict);
    }
    if dropped {
        workspace_sync::follow(session);
    }
    asks
}

/// Sends what [`settle`] found for the panes' daemons. A refusal is one daemon saying the pane
/// was placed again since, which its next word corrects.
pub(super) fn ask(asks: OwnerAsks) {
    for (channel, intent) in asks {
        let _ = submit_on(&*channel, &intent);
    }
}
