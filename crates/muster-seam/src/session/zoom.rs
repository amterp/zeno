use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use muster_core::composition::{DaemonId, PaneKey, View};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::intent::{BackendIntent, Refusal};
use muster_core::mirror::backend::{LayoutNode, PaneId, TabId};
use muster_core::spanning;
use muster_core::zoom::{ZoomFocus, normalize_zoom};

use crate::proto::{ZoomMode, zoom_selection};

use super::{Keyboard, SESSION, Session, WindowId, publish, raise, submit};

struct Tiles {
    keys: Vec<PaneKey>,
    recorded: Vec<PaneId>,
}

fn tiles(session: &Session, window: WindowId, tab: &TabId) -> Option<Tiles> {
    let composition = &session.windows[window].composition;
    let held = composition.tab(tab)?;
    let mirrors = session.mirrors();
    let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
    if spanning::spans(held, mirror) {
        let (parts, settled) = spanning::parts_of(held, mirror, |_| false, |_| false, |_| false);
        let merged = spanning::merge(&parts, &settled)?;
        return Some(Tiles {
            keys: merged
                .tree
                .iter()
                .flat_map(spanning::SpanNode::leaves)
                .map(|(pane, daemon)| PaneKey::new(daemon, pane))
                .collect(),
            recorded: merged.zoomed,
        });
    }
    let daemon = &held.regions().next()?.daemon;
    let layout = mirror(daemon)?.tab(tab)?;
    Some(Tiles {
        keys: layout
            .root
            .iter()
            .flat_map(LayoutNode::panes)
            .map(|pane| PaneKey::new(daemon, pane))
            .collect(),
        recorded: layout.zoomed.clone(),
    })
}

pub(super) fn split_tab(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> Option<TabId> {
    let session = poison::lock(&SESSION, "session");
    let (holder, tab) = session.locate(pane)?;
    if holder != *daemon || session.tree_cannot_place(window, &tab, daemon).is_some() {
        return None;
    }
    let view = session.view(window);
    let joins = if view.tab.as_ref() == Some(&tab) {
        view.zoomed_panes.contains(pane)
    } else {
        tiles(&session, window, &tab).is_some_and(|tiles| tiles.recorded.contains(pane))
    };
    joins.then_some(tab)
}

pub(super) struct SwapFocus {
    before: PaneKey,
    after: PaneKey,
}

impl SwapFocus {
    pub(super) fn before(view: &View, one: &PaneKey, other: &PaneKey) -> Option<Self> {
        let keyboard = view.keyboard.as_ref()?;
        let replacement = if keyboard == one {
            other
        } else if keyboard == other {
            one
        } else {
            return None;
        };
        (view.zoomed_panes.contains(&keyboard.pane)
            && !view.zoomed_panes.contains(&replacement.pane))
        .then(|| Self { before: keyboard.clone(), after: replacement.clone() })
    }

    pub(super) fn apply(self, window: WindowId) {
        let mut session = poison::lock(&SESSION, "session");
        if session.keyboard_key(window).as_ref() != Some(&self.before)
            || !session.view(window).recorded_zoom.contains(&self.after.pane)
        {
            return;
        }
        let focused = session.point_keyboard_at(window, &self.after.daemon, &self.after.pane);
        drop(session);
        if focused.is_ok() {
            publish("zoom swap");
        }
    }
}

pub(crate) fn select(
    window: WindowId,
    key: &PaneKey,
    mode: zoom_selection::Mode,
) -> Result<(), Refusal> {
    let mut session = poison::lock(&SESSION, "session");
    let (_, tab) = session.locate(&key.pane).ok_or_else(|| Refusal::NotThere(key.to_string()))?;
    let tiles = tiles(&session, window, &tab).ok_or_else(|| Refusal::NotThere(tab.to_string()))?;
    if !tiles.keys.contains(key) {
        return Err(Refusal::Declined("zoom selection applies to tiled panes".into()));
    }
    let view = session.view(window);
    let roster = session.roster(window, &view);
    let order: Vec<_> = roster
        .tabs
        .iter()
        .find(|row| row.id == tab)
        .into_iter()
        .flat_map(|row| &row.panes)
        .filter(|pane| tiles.keys.contains(&pane.key))
        .map(|pane| pane.key.pane.clone())
        .collect();
    session.windows[window].composition.zoom_selection.select(
        &tab,
        &key.pane,
        mode == zoom_selection::Mode::Range,
        &order,
    );
    drop(session);
    publish("zoom selection");
    Ok(())
}

pub(crate) fn selection(window: WindowId) -> Vec<PaneId> {
    let session = poison::lock(&SESSION, "session");
    let composition = &session.windows[window].composition;
    let selection = &composition.zoom_selection;
    let Some(tab) = selection.tab() else { return Vec::new() };
    let Some(tiles) = tiles(&session, window, tab) else { return Vec::new() };
    let selected: Vec<_> = selection
        .panes()
        .iter()
        .filter(|pane| tiles.keys.iter().any(|tile| &tile.pane == *pane))
        .cloned()
        .collect();
    if selected.len() < 2 {
        return Vec::new();
    }
    selected
}

pub(crate) fn clear_selection(window: WindowId) -> bool {
    let changed =
        poison::lock(&SESSION, "session").windows[window].composition.zoom_selection.clear();
    if changed {
        publish("zoom selection");
    }
    changed
}

pub(crate) fn escape(window: WindowId, pressed: bool, repeated: bool) -> bool {
    let (handled, changed) = {
        let mut session = poison::lock(&SESSION, "session");
        let selection = &mut session.windows[window].composition.zoom_selection;
        let changed = pressed && !selection.panes().is_empty();
        (selection.escape(pressed, repeated), changed)
    };
    if changed {
        publish("zoom selection");
    }
    handled
}

pub(super) struct Write {
    window: WindowId,
    tab: TabId,
    anchor: PaneKey,
    panes: Vec<PaneId>,
}

pub(super) fn prune_selection(session: &mut Session, window: WindowId) {
    let composition = &session.windows[window].composition;
    let selection = &composition.zoom_selection;
    let Some(tab) = selection.tab() else { return };
    if composition.tab(tab).is_none() {
        session.windows[window].composition.zoom_selection.clear();
        return;
    }
    let Some(tiles) = tiles(session, window, tab) else { return };
    session.windows[window]
        .composition
        .zoom_selection
        .retain(|pane| tiles.keys.iter().any(|key| &key.pane == pane));
}

impl Write {
    fn send(&self) -> Result<(), Refusal> {
        let lock = write_lock(&self.tab);
        let _write = poison::lock(&lock, "tab zoom write");
        {
            let mut session = poison::lock(&SESSION, "session");
            let Some(focus) = self.focus(&mut session).filter(|focus| focus.wants(&self.panes))
            else {
                return Ok(());
            };
            focus.begin_write(&self.panes);
        }
        let result = submit(
            self.window,
            &self.anchor.daemon,
            &BackendIntent::SetZoom { pane: self.anchor.pane.clone(), panes: self.panes.clone() },
            Keyboard::StaysPut,
        )
        .map(drop);
        if let Some(focus) = self.focus(&mut poison::lock(&SESSION, "session")) {
            focus.end_write(result.is_ok());
        }
        result
    }

    fn focus<'a>(&self, session: &'a mut Session) -> Option<&'a mut ZoomFocus> {
        if !session.windows.iter().any(|(id, window)| id == self.window && window.is_open()) {
            return None;
        }
        session.windows[self.window].composition.tab_mut(&self.tab).map(|tab| &mut tab.zoom_focus)
    }

    fn restore_focus(&self, previous: Option<&PaneKey>) {
        let mut session = poison::lock(&SESSION, "session");
        if let Some(focus) = self.focus(&mut session).filter(|focus| focus.wants(&self.panes)) {
            focus.clear();
            if let Some(previous) = previous {
                let _ = session.point_keyboard_at(self.window, &previous.daemon, &previous.pane);
            }
        }
        drop(session);
        publish("zoom refused");
    }
}

pub(super) fn write_lock(tab: &TabId) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<BTreeMap<TabId, Weak<Mutex<()>>>>> =
        LazyLock::new(|| Mutex::new(BTreeMap::new()));
    let mut locks = poison::lock(&LOCKS, "tab zoom locks");
    if let Some(lock) = locks.get(tab).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, held| held.strong_count() > 0);
    let lock = Arc::new(Mutex::new(()));
    locks.insert(tab.clone(), Arc::downgrade(&lock));
    lock
}

fn missing_pane(key: &PaneKey) -> Refusal {
    Refusal::NotThere(format!(
        concat!(
            "no daemon this window is following holds a pane called {}, so nothing was zoomed. ",
            "Either it closed while this was in flight, or the name came from an older window. ",
            "`muster window` lists the panes this one has."
        ),
        key.pane
    ))
}

fn toggle_hidden(asked: WindowId, key: &PaneKey) -> Result<bool, Refusal> {
    if !super::is_hidden(&key.daemon, &key.pane) {
        return Ok(false);
    }
    let already_zoomed = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(&key.daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror
                .pane(&key.pane)
                .and_then(|record| mirror.tab(&record.tab))
                .is_some_and(|tab| tab.copy_zoomed.contains(&key.pane))
        })
    };
    super::focus(asked, &key.daemon, &key.pane)?;
    Ok(already_zoomed)
}

pub(crate) fn change(
    asked: WindowId,
    key: &PaneKey,
    refs: &[PaneKey],
    mode: ZoomMode,
) -> Result<(), Refusal> {
    if mode == ZoomMode::Toggle && toggle_hidden(asked, key)? {
        return Ok(());
    }
    let (write, previous) = {
        let mut session = poison::lock(&SESSION, "session");
        let (_, tab) = session.locate(&key.pane).ok_or_else(|| missing_pane(key))?;
        let window = session.window_holding(&tab).unwrap_or(asked);
        let held =
            tiles(&session, window, &tab).ok_or_else(|| Refusal::NotThere(tab.to_string()))?;
        let previous = session.keyboard_key(window);
        let composition = &session.windows[window].composition;
        let record = composition.tab(&tab).expect("tiles came from this tab");
        let tab_keyboard = record.focused_region().and_then(|region| region.pane.as_ref());
        let ids: Vec<_> = held.keys.iter().map(|key| &key.pane).collect();
        let mut next = record.zoom_focus.zoom_filling(&held.recorded, tab_keyboard, &ids);
        let keep_keyboard = mode == ZoomMode::ToggleMember;
        if refs.iter().any(|pane| !held.keys.contains(pane)) {
            return Err(Refusal::Declined("choose tiled panes in the same tab".into()));
        }
        if mode == ZoomMode::Toggle
            && !held.keys.contains(key)
            && (previous.as_ref() != Some(key) || next.is_empty())
        {
            return Err(Refusal::Declined("split zoom applies to tiled panes".into()));
        }

        let requested_focus = match mode {
            ZoomMode::Toggle => {
                if previous.as_ref() == Some(key) && !next.is_empty() {
                    next.clear();
                } else if !next.contains(&key.pane) {
                    next = vec![key.pane.clone()];
                }
                Some(key)
            }
            ZoomMode::Set => {
                next = refs.iter().map(|key| key.pane.clone()).collect();
                refs.first().filter(|_| !previous.as_ref().is_some_and(|at| refs.contains(at)))
            }
            ZoomMode::Add => {
                next.extend(refs.iter().map(|key| key.pane.clone()));
                None
            }
            ZoomMode::Remove => {
                next.retain(|pane| refs.iter().all(|key| &key.pane != pane));
                None
            }
            ZoomMode::Clear => {
                next.clear();
                None
            }
            ZoomMode::ToggleMember => {
                if window != asked
                    || composition.showing() != Some(&tab)
                    || next.is_empty()
                    || !held.keys.contains(key)
                {
                    return Ok(());
                }
                if let Some(at) = next.iter().position(|pane| pane == &key.pane) {
                    if next.len() > 1 && previous.as_ref() == Some(key) {
                        return Ok(());
                    }
                    next.remove(at);
                } else {
                    next.push(key.pane.clone());
                }
                None
            }
        };
        let next = normalize_zoom(next, ids);
        if next.len() > 1
            && let Some(refusal) = record.daemons().find_map(|daemon| {
                let backend = session.backends.get(daemon)?;
                backend.follower.connection().control()?;
                session.multi_zoom_refusal(daemon)
            })
        {
            return Err(refusal);
        }
        let focus = requested_focus.or_else(|| {
            if keep_keyboard {
                return None;
            }
            next.first()
                .filter(|_| !previous.as_ref().is_some_and(|at| next.contains(&at.pane)))
                .and_then(|first| held.keys.iter().find(|tile| &tile.pane == first))
        });
        if let Some(focus) = focus.filter(|focus| previous.as_ref() != Some(*focus)) {
            session.point_keyboard_at(window, &focus.daemon, &focus.pane)?;
        }
        let anchor = held
            .recorded
            .first()
            .and_then(|first| session.locate(first).map(|(daemon, _)| PaneKey::new(&daemon, first)))
            .or_else(|| focus.cloned())
            .or_else(|| held.keys.first().cloned());
        let Some(anchor) = anchor else { return Ok(()) };
        session.windows[window]
            .composition
            .tab_mut(&tab)
            .expect("this tab is held")
            .zoom_focus
            .expect(&held.recorded, next.clone());
        (Write { window, tab, anchor, panes: next }, previous.filter(|_| !keep_keyboard))
    };
    if let Err(refusal) = write.send() {
        write.restore_focus(previous.as_ref());
        return Err(refusal);
    }
    if write.window != asked {
        raise(write.window);
    }
    Ok(())
}

pub(super) fn focus_changed(session: &mut Session, window: WindowId, view: &View) -> Option<Write> {
    let tab = view.tab.as_ref()?;
    view.tree.as_ref()?;
    let composition = &mut session.windows[window].composition;
    let keyboard = view.keyboard.as_ref();
    let zoom = &mut composition.tab_mut(tab)?.zoom_focus;
    let changed =
        zoom.observe(&view.recorded_zoom, &view.zoomed_panes, keyboard.map(|key| &key.pane));
    changed.then_some(())?;
    Some(Write {
        window,
        tab: tab.clone(),
        anchor: keyboard?.clone(),
        panes: view.zoomed_panes.clone(),
    })
}

static FOCUS_WRITES: LazyLock<Mutex<BTreeMap<TabId, Option<Write>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub(super) fn send_focus_changes(writes: Vec<Write>) {
    for write in writes {
        let tab = write.tab.clone();
        let running = poison::lock(&FOCUS_WRITES, "zoom writes").insert(tab.clone(), Some(write));
        if running.is_none() {
            let worker = tab.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("zoom-write".into())
                .spawn(move || send_focus_changes_for(&worker))
            {
                poison::lock(&FOCUS_WRITES, "zoom writes").remove(&tab);
                log::warn(
                    "tab.zoom.write_unavailable",
                    fields! { "tab" => tab.to_string(), "detail" => error.to_string() },
                );
            }
        }
    }
}

fn send_focus_changes_for(tab: &TabId) {
    loop {
        let write = {
            let mut writes = poison::lock(&FOCUS_WRITES, "zoom writes");
            let Some(write) = writes.get_mut(tab).and_then(Option::take) else {
                writes.remove(tab);
                return;
            };
            write
        };
        if let Err(refusal) = write.send() {
            log::warn(
                "tab.zoom.write_refused",
                fields! { "tab" => tab.to_string(), "detail" => refusal.to_string() },
            );
        }
    }
}
