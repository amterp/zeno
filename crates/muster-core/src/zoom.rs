use std::borrow::Borrow;
use std::collections::HashSet;
use std::hash::Hash;

use crate::mirror::backend::{PaneId, TabId};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ZoomSelection {
    tab: Option<TabId>,
    anchor: Option<PaneId>,
    panes: Vec<PaneId>,
    escape_held: bool,
}

impl ZoomSelection {
    pub fn contains(&self, pane: &PaneId) -> bool {
        self.panes.contains(pane)
    }

    pub fn tab(&self) -> Option<&TabId> {
        self.tab.as_ref()
    }

    pub fn panes(&self) -> &[PaneId] {
        &self.panes
    }

    pub fn clear(&mut self) -> bool {
        let changed = !self.panes.is_empty();
        self.panes.clear();
        self.tab = None;
        self.anchor = None;
        changed
    }

    pub fn escape(&mut self, pressed: bool, repeated: bool) -> bool {
        if !pressed {
            return std::mem::take(&mut self.escape_held);
        }
        if self.clear() {
            self.escape_held = true;
        } else if !repeated {
            self.escape_held = false;
        }
        self.escape_held
    }

    pub fn retain(&mut self, live: impl Fn(&PaneId) -> bool) {
        self.panes.retain(&live);
        self.anchor = self.anchor.take().filter(live);
    }

    pub fn select(&mut self, tab: &TabId, pane: &PaneId, range: bool, order: &[PaneId]) {
        if self.tab.as_ref() != Some(tab) {
            self.clear();
            self.tab = Some(tab.clone());
        }
        if range {
            let start =
                self.anchor.as_ref().and_then(|anchor| order.iter().position(|p| p == anchor));
            let end = order.iter().position(|p| p == pane);
            if let (Some(start), Some(end)) = (start, end) {
                self.panes = order[start.min(end)..=start.max(end)].to_vec();
            } else {
                self.panes = vec![pane.clone()];
                self.anchor = Some(pane.clone());
            }
        } else {
            self.anchor = Some(pane.clone());
            if let Some(index) = self.panes.iter().position(|selected| selected == pane) {
                self.panes.remove(index);
            } else {
                self.panes.push(pane.clone());
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ZoomFocus {
    last: Option<PaneId>,
    keyboard: Option<PaneId>,
    pending: Option<PendingZoom>,
    writing: Option<Vec<PaneId>>,
}

#[derive(Debug, Clone, PartialEq)]
struct PendingZoom {
    before: Vec<PaneId>,
    wanted: Vec<PaneId>,
}

impl ZoomFocus {
    fn pending_for(&self, recorded: &[PaneId]) -> Option<&PendingZoom> {
        self.pending.as_ref().filter(|pending| {
            pending.before == recorded
                || pending.wanted == recorded
                || self.writing.as_deref() == Some(recorded)
        })
    }

    pub fn zoom_filling(
        &self,
        recorded: &[PaneId],
        keyboard: Option<&PaneId>,
        tiles: &[&PaneId],
    ) -> Vec<PaneId> {
        let wanted = self.pending_for(recorded).map_or(recorded, |pending| &pending.wanted);
        let mut shown = normalize_zoom(wanted.to_vec(), tiles.iter().copied());
        if let Some(keyboard) = keyboard
            && !shown.is_empty()
            && tiles.contains(&keyboard)
            && !shown.contains(keyboard)
        {
            let slot = self
                .last
                .as_ref()
                .and_then(|last| shown.iter().position(|pane| pane == last))
                .unwrap_or(0);
            shown[slot] = keyboard.clone();
        }
        shown
    }

    pub fn observe(
        &mut self,
        recorded: &[PaneId],
        shown: &[PaneId],
        keyboard: Option<&PaneId>,
    ) -> bool {
        // Two windows can show the same daemon tab. Only the one that moved its keyboard
        // writes its substitution, even if the windows show different tiles.
        let moved = self.keyboard.as_ref().is_some_and(|previous| Some(previous) != keyboard);
        if let Some(keyboard) = keyboard {
            self.keyboard = Some(keyboard.clone());
        }
        if let Some(keyboard) = keyboard.filter(|pane| shown.contains(pane)) {
            self.last = Some(keyboard.clone());
        }
        if self.pending_for(recorded).is_none() {
            self.pending = None;
        }
        if shown == recorded && self.writing.is_none() {
            self.pending = None;
            return false;
        }
        if !moved || keyboard.is_none() || self.wants(shown) {
            return false;
        }
        self.expect(recorded, shown.to_vec());
        true
    }

    pub fn expect(&mut self, recorded: &[PaneId], requested: Vec<PaneId>) {
        self.pending = Some(PendingZoom { before: recorded.to_vec(), wanted: requested });
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn wants(&self, requested: &[PaneId]) -> bool {
        self.pending.as_ref().is_some_and(|pending| pending.wanted == requested)
    }

    pub fn begin_write(&mut self, requested: &[PaneId]) {
        self.writing = Some(requested.to_vec());
    }

    pub fn end_write(&mut self, accepted: bool) {
        let written = self.writing.take();
        if accepted
            && let Some(pending) = &mut self.pending
            && let Some(written) = written
        {
            if pending.wanted == written {
                self.pending = None;
            } else {
                pending.before = written;
            }
        }
    }
}

pub fn normalize_zoom<'a, T, Id>(
    mut zoomed: Vec<T>,
    tiles: impl IntoIterator<Item = &'a Id>,
) -> Vec<T>
where
    T: Borrow<Id>,
    Id: Eq + Hash + ?Sized + 'a,
{
    if zoomed.is_empty() {
        return zoomed;
    }
    let mut remaining: HashSet<_> = tiles.into_iter().collect();
    zoomed.retain(|pane| remaining.remove(pane.borrow()));
    if remaining.is_empty() {
        zoomed.clear();
    }
    zoomed
}

pub fn swap_zoomed<T: Clone + Eq>(zoomed: &mut [T], first: &T, second: &T) {
    let at = zoomed.iter().position(|pane| pane == first);
    let with = zoomed.iter().position(|pane| pane == second);
    match (at, with) {
        (Some(at), None) => zoomed[at] = second.clone(),
        (None, Some(with)) => zoomed[with] = first.clone(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_only_holds_distinct_tiles_and_clears_when_every_tile_is_visible() {
        let tiles = ["a", "b", "c"];
        let zoomed =
            |panes: &[&str]| normalize_zoom(panes.iter().map(ToString::to_string).collect(), tiles);
        assert_eq!(zoomed(&["c", "missing", "a", "c"]), ["c", "a"]);
        assert!(zoomed(&["a", "c", "b", "a"]).is_empty());
        assert!(zoomed(&["missing"]).is_empty());
        assert!(zoomed(&[]).is_empty());
    }

    #[test]
    fn a_focus_substitution_outlasts_a_write_the_daemon_never_takes() {
        let [a, b, c] = ["a", "b", "c"].map(PaneId::new);
        let recorded = [a.clone(), b.clone()];
        let tiles = [&a, &b, &c];
        let mut focus = ZoomFocus::default();
        assert!(!focus.observe(&recorded, &recorded, Some(&b)));
        let shown = focus.zoom_filling(&recorded, Some(&c), &tiles);
        assert_eq!(shown, [a.clone(), c.clone()]);
        assert!(focus.observe(&recorded, &shown, Some(&c)));
        assert_eq!(focus.zoom_filling(&recorded, Some(&c), &tiles), shown);
        assert!(!focus.observe(&recorded, &shown, Some(&c)));
        assert!(!focus.observe(&shown, &shown, Some(&c)));
    }

    #[test]
    fn returning_to_the_previous_pane_keeps_its_zoom_slot_during_a_write() {
        let [a, b, c] = ["a", "b", "c"].map(PaneId::new);
        let original = [a.clone(), b.clone()];
        let away = [a.clone(), c.clone()];
        let tiles = [&a, &b, &c];
        let mut focus = ZoomFocus::default();
        assert!(!focus.observe(&original, &original, Some(&b)));
        assert!(focus.observe(&original, &away, Some(&c)));
        focus.begin_write(&away);
        assert_eq!(focus.zoom_filling(&original, Some(&b), &tiles), original);
        assert!(focus.observe(&original, &original, Some(&b)));
        assert_eq!(focus.zoom_filling(&away, Some(&b), &tiles), original);
        assert!(!focus.observe(&away, &original, Some(&b)));
        focus.end_write(true);
        assert!(focus.wants(&original));
    }

    #[test]
    fn an_external_zoom_does_not_move_this_windows_keyboard_or_start_a_write() {
        let [a, b, c] = ["a", "b", "c"].map(PaneId::new);
        let tiles = [&a, &b, &c];
        let mut focus = ZoomFocus::default();
        assert!(!focus.observe(&[], &[], Some(&b)));
        let elsewhere = [a.clone()];
        let shown = focus.zoom_filling(&elsewhere, Some(&b), &tiles);
        assert_eq!(shown, std::slice::from_ref(&b));
        assert!(!focus.observe(&elsewhere, &shown, Some(&b)));
        let shown = focus.zoom_filling(&elsewhere, Some(&c), &tiles);
        assert!(focus.observe(&elsewhere, &shown, Some(&c)));
    }

    #[test]
    fn a_range_uses_its_tabs_order_and_restarts_in_another_tab() {
        let mut selection = ZoomSelection::default();
        let [a, b, c] = ["a", "b", "c"].map(PaneId::new);
        let order = [a.clone(), b.clone(), c.clone()];
        let tab = TabId::new("t1");
        selection.select(&tab, &c, false, &order);
        selection.select(&tab, &a, true, &order);
        assert_eq!(selection.panes(), order);
        selection.select(&TabId::new("t2"), &b, true, &[b.clone(), c]);
        assert_eq!(selection.panes(), &[b]);
    }
}
