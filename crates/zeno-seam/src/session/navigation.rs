//! Window request routing, surfacing and focusing panes and tabs, focus history, numbered chords,
//! window open/reopen/raise, and pane addressing.

use std::collections::BTreeMap;
use std::sync::MutexGuard;

use zeno_core::composition::{DaemonId, PaneKey, RegionId, Step, WindowName};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::intent::Refusal;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::pane_address::{self, Address, Candidate};
use zeno_core::roster::{Numbering, Roster, RosterTab, TabStep};

use crate::ffi;
use crate::proto::{Event, Names, RaiseWindow, ReopenWindow, Request, event, request};

use super::window::LeavingConversation;
use super::{
    Mirror, SESSION, Session, Window, WindowId, announce_roster, bring_back_tab_of,
    daemon_holding_tab, is_attaching, is_hidden, publish, set_floating, window_name,
};

impl Session {
    /// Puts a region onto the tab holding this pane, so that something can show it.
    ///
    /// The mirror is what knows which tab a pane is in, so the lookup is here and the policy
    /// - which region, or a new one - is in the composition record where the rest of it is.
    ///
    /// Refuses by name rather than silently doing nothing. A pane the daemon has never heard
    /// of and a pane that closed while a click was in flight look identical from a sidebar
    /// row, and both leave the keyboard where it was.
    /// The refusal carries its kind, and one of the three is `NotThere` on purpose: a mirror
    /// with no such pane is the same fact a daemon would answer with, reached without a round
    /// trip. Saying so is what lets the caller reword it - a request naming a pane no machine
    /// holds is answered about no machine (`handler::placed`), rather than blaming whichever
    /// one happened to have the keyboard.
    pub(super) fn surface(
        &mut self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
    ) -> Result<RegionId, Refusal> {
        let tab = {
            let backend = self.backends.get(daemon).ok_or_else(|| {
                Refusal::Declined(format!(
                    "this window is not following a daemon called {daemon}, so there is \
                     nothing to show {pane} in and the keyboard stayed where it was."
                ))
            })?;
            let mirror = poison::lock(&backend.mirror, "mirror");
            let held = mirror.pane(pane).ok_or_else(|| {
                Refusal::NotThere(format!(
                    "{daemon} holds no pane called {pane}, so the keyboard stayed where it \
                     was. Most likely it closed while this was in flight, which an entry in a \
                     list outlives by a moment."
                ))
            })?;
            // `focus` shows a hidden pane before it gets here, so this is a caller that went
            // around it. A region onto a hidden tab would be drawn once and closed by the next
            // reconcile.
            if mirror.tab(&held.tab).is_some_and(|tab| tab.hidden) {
                return Err(Refusal::Declined(format!(
                    "{pane} is hidden, so no window shows it and the keyboard stayed where it \
                     was. `zeno pane show --pane {pane} --focus` brings it back."
                )));
            }
            held.tab.clone()
        };
        // Another window's tab stays in that window. Surfacing it here would take its terminals
        // from the window showing them, which is the failure kan a_2Mhi0EZlv was raised for.
        let me = &self.windows[window].name;
        if !self.holding.holds(me, &tab) {
            if let Some(holder) = self.holding.elsewhere(me, &tab) {
                return Err(taken_elsewhere(pane, &tab, &holder.name));
            }
            // Kept under the hold, which reads the record afresh: this window's copy may be a
            // moment behind another window taking the tab.
            self.holding.keep(me, std::slice::from_ref(&tab));
            if let Some(holder) = self.holding.elsewhere(me, &tab) {
                return Err(taken_elsewhere(pane, &tab, &holder.name));
            }
        }
        self.windows[window].composition.surface(daemon, &tab).ok_or_else(|| {
            Refusal::Declined(format!(
                "{daemon} is followed but not attached to this window's composition, so no \
                 region could be opened onto {pane}."
            ))
        })
    }
}

/// The windows a request is about: the one it came from, and the one that answers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// The window the request names, else the one holding the tab of the pane it was sent from,
    /// else the one in front.
    pub(crate) from: WindowId,
    /// The window holding the tab or pane the request is about, when an open one here does, and
    /// `from` otherwise.
    pub(crate) to: WindowId,
}

/// Which windows a request is for, in MIP-6's order (Fencil:
/// window-routing-in-protobuf-and-one-socket).
///
/// What a request is about comes first, because a tab is in exactly one window and acting on it
/// from any other is refused: a notification clicked in one window, or a `zeno` command run in
/// a pane of one, about a pane in another, is answered by the window holding it. Then the window
/// the request names, then the window holding the pane it was sent from (`$ZENO_PANE`), then
/// the one in front.
///
/// A window name this process has none by is refused even when the request's pane decides,
/// rather than read as some other window: a caller that named one meant it, and is better told
/// it was wrong than left believing it was right.
pub(crate) fn resolve(request: &Request) -> Result<Resolved, String> {
    let session = poison::lock(&SESSION, "session");
    let named = if request.window.is_empty() {
        None
    } else {
        let named = session.windows.named(&request.window).ok_or_else(|| {
            let here: Vec<String> =
                session.windows.values().map(|window| window.name.to_string()).collect();
            format!(
                "this Zeno has no window called {}, so nothing was done. Its windows are: {}. \
                 `zeno window list` names every window there is.",
                request.window,
                here.join(", ")
            )
        })?;
        if session.windows[named].is_closed()
            && !request.payload.as_ref().is_some_and(asks_a_closed_window)
        {
            return Err(format!(
                "the window {} is closed, so nothing was done in it. Its tabs are still its own: \
                 `zeno window reopen {}` opens it again, and going to one of its tabs does too.",
                request.window, request.window
            ));
        }
        Some(named)
    };
    let tab_of = |pane: &str| {
        let pane = PaneId::new(pane);
        session.locate(&pane).map(|(_, tab)| tab).or_else(|| session.keeping_a_place_for(&pane))
    };
    let from = named
        .or_else(|| {
            let tab = (!request.from_pane.is_empty()).then(|| tab_of(&request.from_pane))??;
            session.window_holding(&tab)
        })
        .unwrap_or(session.front);
    let about =
        request.payload.as_ref().and_then(zeno_proto::names).and_then(|names| match names {
            Names::Tab(tab) => Some(TabId::new(tab)),
            Names::Pane(pane) => tab_of(pane),
        });
    let to = about.and_then(|tab| session.window_holding(&tab)).unwrap_or(from);
    Ok(Resolved { from, to })
}

/// Whether a request may name a window somebody has closed: opening it again, closing it once
/// more, asking about it, and the shell saying it lost the keyboard on the way out.
fn asks_a_closed_window(payload: &request::Payload) -> bool {
    matches!(
        payload,
        request::Payload::OpenWindow(_)
            | request::Payload::CloseWindow(_)
            | request::Payload::AskToCloseWindow(_)
            | request::Payload::ReadWindow(_)
            | request::Payload::WindowFocus(_)
    )
}

/// Points a window's keyboard at a pane: this window's, or the window here holding the pane's tab.
///
/// No daemon is told. Which pane has the keyboard is Zeno's own cursor, and a daemon serving
/// several windows has no single answer to hold (MIP-3, section 14).
///
/// A pane in a tab another open window here holds is gone to in that window, which comes
/// forward: ⌘⇧A and a pane's banner pick a pane wherever it is, and showing it here would take
/// its terminals from the window showing them.
pub(crate) fn focus(asked: WindowId, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
    focus_unless_moved(asked, daemon, pane, None)
}

/// [`focus`], for a request answered late: what reaching the pane asks of its daemon is done
/// either way, and the keyboard moves only if no request has moved it by hand since `since`, the
/// count read at the press. That check and the move are one hold of the session, so no click
/// can fall between them.
pub(crate) fn focus_unless_moved(
    asked: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
    since: Option<u64>,
) -> Result<(), Refusal> {
    go_to(asked, &PaneKey::new(daemon, pane), since, true).map(drop)
}

/// [`focus`], unless reaching the pane would wait on its daemon: to bring its hidden tab back,
/// to restore it from minimized, or to raise it above another float. Answers whether it would,
/// in which case nothing has changed. The shell sends a focus from the main thread this way and
/// sends one that waits through the window's lane.
pub(crate) fn focus_without_waiting(
    asked: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
) -> Result<bool, Refusal> {
    go_to(asked, &PaneKey::new(daemon, pane), None, false)
}

/// Whether a request carrying `since` may still move the keyboard: no request has moved it by
/// hand since that count was read. A request carrying none always may.
pub(crate) fn keyboard_unmoved_since(since: Option<u64>) -> bool {
    poison::lock(&SESSION, "session").keyboard_unmoved_since(since)
}

/// Reaches a pane and points the keyboard at it, answering whether it stopped because reaching
/// it would wait on its daemon and `may_wait` is false. Each decision to ask the daemon reads the
/// state that decides whether it is needed, so a pane hidden or minimized since the shell asked
/// is not reached from the main thread.
fn go_to(
    asked: WindowId,
    key: &PaneKey,
    since: Option<u64>,
    may_wait: bool,
) -> Result<bool, Refusal> {
    let PaneKey { daemon, pane } = key;
    if let Some((over, moved)) = super::window_floats::focus(key, since) {
        if moved {
            publish("focus");
            if over != asked {
                raise(over, since);
            }
        }
        return Ok(false);
    }
    // Going to a hidden pane brings it back first, into the window that asked: a banner about
    // it, the chord to whatever asks, and a click on its row all mean "show me this".
    if is_hidden(daemon, pane) {
        if !may_wait {
            return Ok(true);
        }
        bring_back_tab_of(asked, daemon, pane)?;
    }
    let Reaching { tab, window, minimized, lowered } = reaching(asked, key);
    if (minimized || lowered) && !may_wait {
        return Ok(true);
    }
    if minimized {
        set_floating(window, key, tab.as_ref(), zeno_core::floating::Change::Minimized(false))?;
    }
    if lowered {
        use zeno_core::floating::{Change, StackPosition};
        set_floating(window, key, tab.as_ref(), Change::StackPosition(StackPosition::Front))?;
    }
    if !keyboard_unmoved_since(since) {
        return Ok(false);
    }
    if let Some(tab) = tab
        && reopened_for(window, &tab, pane.as_str(), since)
    {
        return Ok(false);
    }
    {
        let mut session = poison::lock(&SESSION, "session");
        if !session.keyboard_unmoved_since(since) {
            return Ok(false);
        }
        session.point_keyboard_at(window, daemon, pane)?;
    }
    publish("focus");
    if window != asked {
        raise(window, since);
    }
    Ok(false)
}

/// Counts a request that moves a window's keyboard by hand, for a late answer to compare with
/// the count at its own press ([`focus_unless_moved`]). Answers the count with this one.
pub(crate) fn note_keyboard_moved_by_hand() -> u64 {
    let mut session = poison::lock(&SESSION, "session");
    session.keyboard_moves_by_hand += 1;
    session.keyboard_moves_by_hand
}

pub(crate) fn keyboard_moves_by_hand() -> u64 {
    poison::lock(&SESSION, "session").keyboard_moves_by_hand
}

/// Where a pane is shown, and what its daemon must change for the keyboard to reach it there.
struct Reaching {
    tab: Option<TabId>,
    /// The window holding the pane's tab, or the one that asked when none does.
    window: WindowId,
    minimized: bool,
    /// Whether it floats under a float that is not minimized.
    lowered: bool,
}

fn reaching(asked: WindowId, key: &PaneKey) -> Reaching {
    let PaneKey { daemon, pane } = key;
    let session = poison::lock(&SESSION, "session");
    let tab = session.locate(pane).map(|(_, tab)| tab);
    let window = tab.as_ref().and_then(|tab| session.window_holding(tab)).unwrap_or(asked);
    let view = session.view(window);
    let (minimized, lowered) = if let Some(active) =
        view.floating.iter().position(|float| &float.key == key)
    {
        let float = &view.floating[active];
        (float.minimized, view.floating[active + 1..].iter().any(|above| !above.minimized))
    } else {
        let parked = session.backends.get(daemon).and_then(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            let tab = mirror.tab(tab.as_ref()?)?;
            tab.float(pane).map(|float| {
                (float.minimized, tab.copy.floating.last().is_some_and(|last| last.pane != *pane))
            })
        });
        parked.unwrap_or_default()
    };
    Reaching { tab, window, minimized, lowered }
}

/// Puts the keyboard back on the pane it was on before, or forward again after going back.
///
/// `None` is nowhere to go, which is no failure: the first pane a window showed has nothing
/// before it. A pane that has gone since is passed over, and so is one hidden since and one whose
/// tab another window holds now, open or closed: back is somewhere this window can go, not a
/// reason to bring back a pane somebody hid, take a tab from another window or ask for a closed
/// one back.
///
/// The step and the keyboard's move are one, under one hold of the session. Let go between them,
/// a publish could record the pane the keyboard was still on as somewhere it went, and a refusal
/// would leave the history on a pane the keyboard never reached - so the next publish would cut
/// the history there, and every press after would try the same pane again. A refusal, from a
/// record changed under this window, leaves the history as it was and without that pane.
pub(crate) fn walk_focus(window: WindowId, forward: bool) -> Result<Option<PaneKey>, Refusal> {
    let went = {
        let mut guard = poison::lock(&SESSION, "session");
        let session = &mut *guard;
        let mut history = std::mem::take(&mut session.windows[window].focus_history);
        let before = history.clone();
        let reachable = |pane: &PaneKey| session.reachable(window, pane);
        let went = if forward { history.forward(reachable) } else { history.back(reachable) };
        let pointed = match &went {
            Some(pane) => session.point_keyboard_at(window, &pane.daemon, &pane.pane),
            None => Ok(()),
        };
        if let (Err(_), Some(pane)) = (&pointed, &went) {
            history = before;
            history.forget(pane);
        }
        session.windows[window].focus_history = history;
        pointed.map(|()| went)
    }?;
    if went.is_some() {
        publish("focus");
    }
    Ok(went)
}

/// Gives the keyboard of each of a window's tabs back once its pane has left the tab, to the pane
/// it was last on there, before the composition would hand it to the first pane.
///
/// `mirrors` has to be the hold the composition is then reconciled under: a close heard between
/// two holds would be missed.
pub(super) fn give_the_keyboard_back(
    window: &mut Window,
    mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    daemon: &DaemonId,
) {
    let Some(mirror) = mirrors.get(daemon).filter(|mirror| mirror.is_complete()) else { return };
    let float_closed = window
        .float_with_keyboard()
        .is_some_and(|float| &float.daemon == daemon && mirror.pane(&float.pane).is_none());
    if float_closed {
        window.float_keyboard = None;
    }
    let back: Vec<_> = window
        .composition
        .tabs()
        .filter(|tab| {
            tab.focused_region().is_some_and(|region| {
                &region.daemon == daemon
                    && region.pane.as_ref().is_some_and(|pane| !is_in(mirror, pane, &tab.id))
            })
        })
        .filter_map(|tab| {
            window.focus_history.latest_first().find_map(|last| {
                let mirror = mirrors.get(&last.daemon).filter(|mirror| mirror.is_complete())?;
                // A tile, because a float may be minimized or behind another one.
                if !is_in(mirror, &last.pane, &tab.id)
                    || mirror.tab(&tab.id)?.float(&last.pane).is_some()
                {
                    return None;
                }
                let region = tab.regions().find(|region| region.daemon == last.daemon)?;
                Some((region.id, last.pane.clone()))
            })
        })
        .collect();
    for (region, pane) in back {
        window.composition.focus_in_tab(region, pane);
    }
}

impl Session {
    /// The conversations the keyboard is on that had a tab to themselves which has closed. A daemon
    /// says that a tab closed before it says what became of the pane, and moving or hiding the pane
    /// begins the same way.
    pub(super) fn conversations_losing_their_tab(
        &self,
        daemon: &DaemonId,
    ) -> Vec<(WindowId, LeavingConversation)> {
        let Some(backend) = self.backends.get(daemon) else { return Vec::new() };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if !mirror.is_complete() {
            return Vec::new();
        }
        let left = |window: &Window| {
            let pane = window.keyboard().filter(|pane| &pane.daemon == daemon)?;
            let tab = window.composition.showing().filter(|tab| mirror.tab(tab).is_none())?;
            let is_conversation =
                mirror.pane(&pane.pane).is_some_and(|held| held.kind.conversation().is_some())
                    || window.conversations.values().any(|shown| shown.pane == pane);
            let is_alone =
                window.composition.tab(tab).is_some_and(|tab| tab.daemons().count() == 1)
                    && !mirror.panes().any(|held| &held.tab == tab && held.id != pane.pane);
            (is_conversation && is_alone).then(|| LeavingConversation {
                pane,
                tab: tab.clone(),
                history: window.focus_history.clone(),
                fell_to: None,
            })
        };
        self.windows.iter().filter_map(|(id, window)| Some((id, left(window)?))).collect()
    }

    /// Puts the keyboard back where it was before a conversation in a tab of its own, once the
    /// conversation has closed, unless somebody has moved the keyboard since.
    pub(super) fn return_from_conversations(&mut self, daemon: &DaemonId) {
        let windows: Vec<WindowId> = self.windows.iter().map(|(id, _)| id).collect();
        for window in windows {
            let Some(left) = &self.windows[window].leaving else { continue };
            if &left.pane.daemon != daemon {
                continue;
            }
            let Some(backend) = self.backends.get(daemon) else { continue };
            let still_in = poison::lock(&backend.mirror, "mirror")
                .pane(&left.pane.pane)
                .map(|held| held.tab.clone());
            if still_in.as_ref() == Some(&left.tab) {
                continue;
            }
            let Some(mut left) = self.windows[window].leaving.take() else { continue };
            if still_in.is_some() || self.keyboard_key(window) != left.fell_to {
                continue;
            }
            left.history.forget(&left.pane);
            let back =
                left.history.latest_first().find(|pane| self.reachable(window, pane)).cloned();
            let Some(back) = back else { continue };
            if self.windows[window].window_float(&back).is_some() {
                self.windows[window].float_keyboard = Some(back);
            } else if self.point_keyboard_at(window, &back.daemon, &back.pane).is_err() {
                continue;
            }
            self.windows[window].focus_history = left.history;
        }
    }
}

/// Whether a window can show `pane` in `tab`, as the daemon `mirror` follows has it.
fn is_in(mirror: &Mirror, pane: &PaneId, tab: &TabId) -> bool {
    mirror.tab(tab).is_some_and(|tab| !tab.hidden)
        && mirror.pane(pane).is_some_and(|pane| &pane.tab == tab)
}

/// Moves the keyboard one pane along, in the window's own reading order.
///
/// The order crosses machines, so a step can land on another daemon - which is the point of
/// showing two of them - and the pane comes back with its daemon rather than that being assumed
/// to be the one the keyboard just left.
pub(crate) fn step(window: WindowId, direction: Step) -> Result<(), String> {
    let stepped = poison::lock(&SESSION, "session").view(window).step(direction);
    let PaneKey { daemon, pane } = stepped.ok_or_else(|| {
        "this window is showing no panes to step through, so the keyboard stayed where it \
         was. A window with no daemon behind it looks like this, and so does one whose tabs \
         all closed."
            .to_string()
    })?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Moves the keyboard one tab along, in the order the roster lists them.
///
/// The other axis to [`step`]. That one walks the panes the window is *showing*; this walks
/// every tab every attached daemon holds, so it reaches the ones behind the regions - which
/// no chord could otherwise get to, and which the sidebar was the only door to.
///
/// Crosses daemons for the same reason stepping panes does, and one more: a window's tabs are
/// one list to the person reading them, and a walk that stopped at a machine boundary would
/// leave the other machine's tabs unreachable whenever no region was on it.
pub(crate) fn step_tab(window: WindowId, direction: TabStep) -> Result<(), String> {
    let stepped = {
        let session = poison::lock(&SESSION, "session");
        let from = session.windows[window].composition.showing().cloned();
        session.roster(window, &session.view(window)).step(from.as_ref(), direction).map(landing)
    };
    let (daemon, pane) = stepped.ok_or_else(|| {
        "this window is attached to no tabs to step through, so the keyboard stayed where it \
         was. A window whose daemons have not described a session yet looks like this, and so \
         does one whose tabs all closed."
            .to_string()
    })??;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Moves the keyboard one row along the agent list, across tabs, in the order the list draws.
///
/// Unlike [`step`], it reaches panes no region shows; unlike [`step_tab`], it lands on every pane
/// of a tab in turn. A helper whose tab is hidden comes back with it, as clicking its row brings
/// it.
///
/// A step carrying `since` waited its turn behind another and goes nowhere once the keyboard has
/// been moved by hand since its press: it would step from wherever that move put the keyboard.
pub(crate) fn step_in_roster(
    window: WindowId,
    direction: TabStep,
    without_waiting: bool,
    since: Option<u64>,
) -> Result<Option<PaneKey>, String> {
    let stepped = {
        let session = poison::lock(&SESSION, "session");
        if !session.keyboard_unmoved_since(since) {
            return Ok(None);
        }
        let from = session.keyboard_key(window);
        session
            .roster(window, &session.view(window))
            .step_in_list(from.as_ref(), direction)
            .map(|pane| pane.key.clone())
    };
    let PaneKey { daemon, pane } = stepped.ok_or_else(|| {
        "the agent list has no rows to step through, so the keyboard stayed where it was. A \
         window whose daemons have not described a session yet looks like this, and so does one \
         whose every tab is folded or hidden."
            .to_string()
    })?;
    let waits = if without_waiting {
        focus_without_waiting(window, &daemon, &pane)
    } else {
        go_to(window, &PaneKey::new(&daemon, &pane), since, true)
    };
    Ok(waits.map_err(|refusal| refusal.to_string())?.then_some(PaneKey { daemon, pane }))
}

/// Brings a named tab on screen, landing the keyboard on its first pane.
///
/// The mouse's half of what `next_tab` does with the keyboard, through the same [`landing`]
/// rule so that the two agree about where a tab is entered.
pub(crate) fn focus_tab(window: WindowId, tab: &TabId) -> Result<(), String> {
    if reopened_for(window, tab, tab.as_str(), None) {
        return Ok(());
    }
    let found = {
        let session = poison::lock(&SESSION, "session");
        match session.roster(window, &session.view(window)).tabs().find(|held| &held.id == tab) {
            Some(held) => landing(held),
            None => Err(format!(
                "this window holds no tab called {tab}, so the keyboard stayed where it was. \
                 Most likely it closed while the click was in flight."
            )),
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Why a pane in another window's tab was not shown here.
fn taken_elsewhere(pane: &PaneId, tab: &TabId, window: &WindowName) -> Refusal {
    Refusal::Declined(format!(
        "{pane} is in {tab}, which is in another window ({window}), so the keyboard stayed where \
         it was. Showing it here would take its terminals from that window."
    ))
}

/// Asks the shell for a window on behalf of somebody outside the app: a new one, or a closed one
/// by name, or the most recently closed when the name is empty.
pub(crate) fn ask_for_window(ask: &crate::proto::AskForWindow, gone_to: bool) {
    log::info(
        "window.asked_for",
        fields! {
            "window" => &ask.name,
            "show" => &ask.show,
            "fresh" => ask.fresh.to_string(),
            "any" => ask.any.to_string(),
            "daemon" => &ask.daemon,
            "tab" => &ask.tab,
        },
    );
    ffi::emit(&Event::new(event::Payload::ReopenWindow(ReopenWindow {
        name: ask.name.clone(),
        // Already gone to when a window was open (`handler::ask_for_window`); otherwise the
        // window the shell opens goes there.
        show: if gone_to { String::new() } else { ask.show.clone() },
        fresh: ask.fresh,
        any: ask.any,
        daemon: ask.daemon.clone(),
        tab: ask.tab.clone(),
        ..ReopenWindow::default()
    })));
}

/// Whether any window of this app has opened and not closed.
pub(crate) fn a_window_is_open() -> bool {
    !poison::lock(&SESSION, "session").windows.opened().is_empty()
}

/// Why a fresh window cannot be opened onto `daemon` or `tab`, if it cannot: the app follows no
/// machine by that name and is not attaching one, or no machine it follows holds that tab. A
/// machine still attaching is accepted: the window opens empty, and asks it for a tab once it
/// answers.
pub(crate) fn cannot_open_onto(daemon: &str, tab: &str) -> Option<String> {
    if !daemon.is_empty() {
        let followed: Vec<String> = {
            let session = poison::lock(&SESSION, "session");
            session.backends.keys().map(ToString::to_string).collect()
        };
        if !followed.iter().any(|id| id == daemon) && !is_attaching(&DaemonId::new(daemon)) {
            return Some(format!(
                "this Zeno follows no machine called {daemon}, so no window was opened. It \
                 follows: {}. `zeno window` lists them.",
                followed.join(", ")
            ));
        }
    }
    if !tab.is_empty() && daemon_holding_tab(&TabId::new(tab)).is_none() {
        return Some(format!(
            "no machine this Zeno follows holds a tab called {tab}, so no window was opened. \
             `zeno window` lists the tabs there are."
        ));
    }
    if !tab.is_empty() {
        let session = poison::lock(&SESSION, "session");
        let holder = session.window_holding(&TabId::new(tab));
        if let Some(holder) = holder
            && session.windows[holder].composition.tabs().count() == 1
        {
            let name = session.windows[holder].name.to_string();
            return Some(format!(
                "{tab} is the only tab {name} holds, so no window was opened: taking it would \
                 leave {name} showing nothing. It is already in a window of its own."
            ));
        }
    }
    None
}

/// The request that goes to a pane or a tab by name, whichever it names.
pub(crate) fn going_to(name: &str) -> request::Payload {
    let tab = TabId::new(name);
    if daemon_holding_tab(&tab).is_some() {
        request::Payload::FocusTab(crate::proto::FocusTab {
            tab_id: name.to_string(),
            ..crate::proto::FocusTab::default()
        })
    } else {
        request::Payload::FocusPane(crate::proto::FocusPane {
            pane_id: name.to_string(),
            ..crate::proto::FocusPane::default()
        })
    }
}

/// Asks for a closed window to be opened again when going somewhere means going into it.
///
/// A closed window keeps its tabs and their agents keep running, so a notification about one of
/// them, or `zeno tab focus` naming one, is somebody going to that window. Says whether it
/// asked. An open window's tab never reaches here from a caller - [`resolve`] sends it to that
/// window - and one that does is refused further on, since showing it here would take its
/// terminals.
///
/// `since` is the count of moves by hand the request carried, handed on for the shell to check
/// again when it would open the window (`ReopenWindow`).
fn reopened_for(window: WindowId, tab: &TabId, show: &str, since: Option<u64>) -> bool {
    let holder = {
        let session = poison::lock(&SESSION, "session");
        let Some(holder) = session.holding.elsewhere(&session.windows[window].name, tab).cloned()
        else {
            return false;
        };
        if session.holding.open_here().contains(&holder.name) {
            return false;
        }
        holder
    };
    let asked = {
        let mut session = poison::lock(&SESSION, "session");
        let moves = session.keyboard_moves_by_hand;
        let reask = crate::holding::Reask { show: show.to_string(), by_workspace: false };
        session.holding.ask_to_reopen(&holder.name, since, moves, reask)
    };
    let Some(asked) = asked else {
        log::info(
            "window.reopen.already_asked",
            fields! { "window" => holder.name.to_string(), "show" => show },
        );
        return true;
    };
    log::info(
        "window.reopen.asked",
        fields! { "window" => holder.name.to_string(), "show" => &asked.show },
    );
    ffi::emit(&Event::new(event::Payload::ReopenWindow(ReopenWindow {
        name: holder.name.to_string(),
        show: asked.show,
        keyboard_unless_moved_since: since,
        ..ReopenWindow::default()
    })));
    true
}

/// Puts the keyboard on the pane at `place` in the window's pane order.
///
/// What `zeno focus --place` asks for, with a number read off `zeno window`, so it is
/// resolved as that number was printed and never through what the chords are naming. Taking a
/// half-typed chord back is the handler's, as for any request that changes something: a script
/// moving the keyboard is not the second press of a chord somebody began.
pub(crate) fn focus_pane_at(window: WindowId, place: usize) -> Result<(), String> {
    let found = {
        let session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        match roster.at(place) {
            Some(pane) => Ok((pane.key.daemon.clone(), pane.key.pane.clone())),
            None => Err(nothing_numbered(&roster, &Numbering::Panes, place)),
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Puts the keyboard on whatever the numbered chord `press` names.
///
/// What ⌘1 to ⌘9 mean. A press past the last tab or pane is refused by name rather than clamped
/// to the last: a chord that lands somewhere different every time a pane opens is worse than a
/// chord that does nothing until there is something to do it to.
///
/// The same request means the second press as readily as the first, and which one it is
/// depends on what the press before it did. That state is paid for here rather than in the shell because on macOS a menu item cannot hold
/// two-stage state - the round trip into this side is the only place both presses meet.
///
/// **Reaching a tab acts immediately.** ⌘2 goes to the second tab there and then, landing
/// through the same [`landing`] rule a click on a caption and `next_tab` use, so three ways of
/// entering a tab agree about where you arrive. A chord that did nothing until the next one
/// arrived would be indistinguishable from a dead key, and if the tab was all that was wanted
/// you are already there.
///
/// No `landing` step for a pane, unlike a tab: a pane names itself, where a tab has to
/// nominate one of its own. Reaching a tab nothing is showing still works either way, because
/// [`focus`] surfaces the tab holding the pane.
pub(crate) fn press_numbered_chord(window: WindowId, press: usize) -> Result<(), String> {
    let found = {
        let mut session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        let numbering = session.numbering(window, &roster);
        if let Some(landing) = roster.numbered(&numbering, press) {
            let pane = landing.pane();
            let found = (pane.key.daemon.clone(), pane.key.pane.clone());
            // Set from the landing either way, so that a press onto a pane starts the next one
            // over: three ⌘2s are the second tab, its second pane, and the second tab again.
            session.windows[window].armed = landing.named();
            Ok(found)
        } else {
            session.windows[window].armed = None;
            Err(nothing_numbered(&roster, &numbering, press))
        }
    };
    let (daemon, pane) = found?;
    focus(window, &daemon, &pane).map_err(|refusal| refusal.to_string())
}

/// Why a numbered chord reached nothing, said in the terms of whatever it was counting.
///
/// One refusal per branch rather than one for all three, because "this window holds 2 panes"
/// in front of somebody whose ⌘9 was asking about tabs sends them looking in the wrong place.
fn nothing_numbered(roster: &Roster, numbering: &Numbering, place: usize) -> String {
    match numbering {
        Numbering::Panes => format!(
            "this window holds {} panes, so there is no pane {place} to go to and the keyboard \
             stayed where it was.",
            roster.panes().filter(|pane| pane.place != 0).count()
        ),
        Numbering::Tabs => format!(
            "this window holds {} tabs, so there is no tab {place} to go to and the keyboard \
             stayed where it was. ⌘1 to ⌘9 name tabs, and the press after one names a pane \
             inside it.",
            roster.numbered_tabs().count()
        ),
        Numbering::PanesIn(key) => {
            let held = roster.tabs().find(|tab| &tab.id == key).map_or(0, |tab| tab.panes.len());
            format!(
                "{key} holds {held} panes, so there is no pane {place} in it and the keyboard \
                 stayed where it was. This was the second press of a chord, so \
                 the number was counting inside that tab rather than down the whole window."
            )
        }
    }
}

/// Forgets a tab a numbered chord had named, and says so on the way out.
///
/// Called for every request that changes anything, so that the second half of a numbered
/// chord has to be the very next thing that happens. See [`crate::handler`] for the rule, and
/// why it is one line there rather than a list of callers here.
///
/// Announces rather than only forgetting, because forgetting moves the numbers back onto the
/// tabs and the sidebar is drawing them. Most of the requests that land here - a keystroke, a
/// close, a drag - never publish, so an arm dropped silently would leave a list of numbers
/// nothing can press. It runs at most once per armed chord: the second call finds nothing, and
/// answers false.
pub(crate) fn disarm(window: WindowId) -> bool {
    let held = {
        let mut session = poison::lock(&SESSION, "session");
        session.windows[window].armed.take().is_some()
    };
    if held {
        announce_roster(window);
    }
    held
}

/// Where the keyboard lands when a tab is shown.
///
/// The tab's first pane in the roster's own order, so that going to a tab and reading its
/// rows agree about which one comes first. The daemon keeps no focus to ask instead: where
/// this window's keyboard goes is this window's to decide.
///
/// Names the pane rather than focusing it, because [`focus`] takes the session lock and every
/// caller here is holding it.
fn landing(tab: &RosterTab) -> Result<(DaemonId, PaneId), String> {
    let pane = tab.panes.first().ok_or_else(|| {
        format!(
            "{} holds no panes, so there is nothing for the keyboard to land on. Most likely \
             they closed while this was in flight.",
            tab.id
        )
    })?;
    Ok((pane.key.daemon.clone(), pane.key.pane.clone()))
}

/// Puts each pane's id in place of a name somebody typed for it (`otter`, `otter@devenv`), among
/// every pane on every machine this app follows, before anything else reads the request.
///
/// Text that is already an id, or that no pane answers to, is left as it was, so every refusal
/// for an unknown pane still says what it did. Refused only when a name means more than one pane.
pub(crate) fn address_panes(payload: &mut request::Payload) -> Result<(), String> {
    address(&mut crate::proto::typed_panes(payload))
}

/// [`address_panes`], for panes typed anywhere else.
pub(crate) fn address(typed: &mut [&mut String]) -> Result<(), String> {
    // Copied out so the session is not held while every typed name is read against them.
    struct Held {
        pane: String,
        name: String,
        callsign: Option<String>,
        machine: String,
        former: Vec<String>,
    }
    if typed.iter().all(|pane| pane.is_empty()) {
        return Ok(());
    }
    let session = poison::lock(&SESSION, "session");
    let mut held: Vec<Held> = Vec::new();
    for (daemon, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        held.extend(mirror.panes().filter_map(|pane| {
            Some(Held {
                pane: pane.id.to_string(),
                name: zeno_core::roster::pane_name(pane)?.to_string(),
                callsign: pane.callsign.clone().filter(|word| !word.is_empty()),
                machine: daemon.to_string(),
                former: pane.former_names.clone(),
            })
        }));
    }
    drop(session);
    let candidates: Vec<Candidate<'_>> = held
        .iter()
        .map(|held| Candidate {
            pane: &held.pane,
            name: Some(&held.name),
            callsign: held.callsign.as_deref(),
            machine: &held.machine,
            former: &held.former,
        })
        .collect();
    for pane in typed.iter_mut() {
        match pane_address::resolve(pane, &candidates) {
            Address::Pane(id) => **pane = id,
            Address::AsTyped => {}
            Address::Ambiguous(why) | Address::Renamed(why) => return Err(why),
        }
    }
    Ok(())
}

/// Brings one of this process's windows to the front, because somebody went to one of its tabs
/// from somewhere else. `since` is the count of moves by hand the request carried, which the
/// shell checks again before raising: a click after the core's own check keeps the window where
/// it is.
pub(crate) fn raise(window: WindowId, since: Option<u64>) {
    let name = window_name(window);
    let raise = RaiseWindow { keyboard_unless_moved_since: since, ..RaiseWindow::default() };
    ffi::emit(&Event::new(event::Payload::RaiseWindow(raise)).for_window(name));
}

/// The shell did not reopen a window the core asked for ([`reopened_for`]), because the keyboard
/// moved after the core asked.
pub(crate) fn not_reopened(name: &str, since: u64) {
    log::info("window.reopen.not_reopened", fields! { "window" => name });
    let window = WindowName::new(name);
    let reask = {
        let mut session = poison::lock(&SESSION, "session");
        // The workspace may have closed the window since it asked for it.
        let keeps_open = super::workspace_sync::keeps_open(&session, &window);
        session.holding.not_reopening(&window, since, |reask| !reask.by_workspace || keeps_open)
    };
    // An ask carrying no count was held back by the one dropped, and still wants the window.
    if let Some(reask) = reask {
        log::info("window.reopen.asked", fields! { "window" => name, "show" => &reask.show });
        ffi::emit(&Event::new(event::Payload::ReopenWindow(ReopenWindow {
            name: name.to_string(),
            show: reask.show,
            by_workspace: reask.by_workspace,
            ..ReopenWindow::default()
        })));
    }
}

#[cfg(test)]
mod tests {
    use zeno_core::attention::ConversationTarget;
    use zeno_core::mirror::BackendEvent;
    use zeno_core::mirror::backend::PaneKind;
    use zeno_harness::Daemon as TestDaemon;
    use zeno_harness::requests::{beside, create, in_new_tab, make};

    use super::*;

    /// Closes tab t3 of four, with the keyboard in it on a conversation opened from p1, and says
    /// where the keyboard goes. `batches` is what the window's mirror hears of t3 between one look
    /// at it and the next, which is up to the machine's load.
    fn keyboard_after_closing(beside_it: &[&str], batches: &[&[BackendEvent]]) -> String {
        let _turn = crate::testing::fresh_session();
        let daemon = TestDaemon::start_built();
        let mut control = daemon.connect();
        for (pane, tab) in [("p1", "t1"), ("p2", "t2"), ("talk", "t3"), ("p4", "t4")] {
            make(&mut control, create(pane, in_new_tab(tab)));
        }
        for pane in beside_it {
            make(&mut control, create(pane, beside("talk", zeno_daemon_proto::Side::Left)));
        }
        crate::testing::open_window(&daemon.zeno_config());
        let (window, local) = (WindowId::default(), DaemonId::new("local"));
        zeno_harness::until(
            "the window to hold every pane",
            || {
                let session = poison::lock(&SESSION, "session");
                let mirror = poison::lock(&session.backends[&local].mirror, "mirror");
                mirror.panes().count() == 4 + beside_it.len()
                    && session.windows[window].composition.tabs().count() == 4
            },
            || "it does not".to_string(),
        );

        // Held throughout, so that nothing else looks at the mirror between two batches.
        let mut session = poison::lock(&SESSION, "session");
        let hear = |session: &Session, event: BackendEvent| {
            poison::lock(&session.backends[&local].mirror, "mirror").apply(event);
        };
        let mut talk = poison::lock(&session.backends[&local].mirror, "mirror")
            .pane(&PaneId::new("talk"))
            .expect("the daemon made it")
            .clone();
        talk.kind = PaneKind::Conversation(ConversationTarget {
            daemon: "local".into(),
            group: "g".into(),
        });
        hear(&session, BackendEvent::PaneChanged(talk));
        for pane in ["p1", "talk"] {
            session.point_keyboard_at(window, &local, &PaneId::new(pane)).expect("it is held");
            let at = session.keyboard_key(window).expect("the keyboard is on it");
            session.windows[window].focus_history.visited(at);
        }
        for batch in batches {
            for event in *batch {
                hear(&session, event.clone());
            }
            session.reconcile(&local);
        }
        session.keyboard_key(window).expect("the keyboard is somewhere").pane.to_string()
    }

    fn tab_closed() -> BackendEvent {
        BackendEvent::TabClosed(TabId::new("t3"))
    }

    fn closed(pane: &str) -> BackendEvent {
        BackendEvent::PaneClosed(PaneId::new(pane), None, None)
    }

    #[test]
    fn a_conversation_alone_in_its_tab_gives_the_keyboard_back_however_the_news_is_cut() {
        for batches in
            [&[&[tab_closed()][..], &[closed("talk")]][..], &[&[tab_closed(), closed("talk")]]]
        {
            assert_eq!(keyboard_after_closing(&[], batches), "p1", "{batches:?}");
        }
    }

    /// The daemon closes the tab, then its panes one at a time, so the conversation is the last
    /// one left for a moment.
    #[test]
    fn a_conversation_closed_with_its_whole_tab_does_not_however_the_news_is_cut() {
        for batches in [
            &[&[tab_closed()][..], &[closed("p3")], &[closed("talk")]][..],
            &[&[tab_closed(), closed("p3")], &[closed("talk")]],
            &[&[tab_closed(), closed("p3"), closed("talk")]],
        ] {
            assert_eq!(keyboard_after_closing(&["p3"], batches), "p4", "{batches:?}");
        }
    }
}
