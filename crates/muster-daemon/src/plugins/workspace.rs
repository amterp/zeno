use std::collections::BTreeMap;

use muster_daemon_proto::{WorkspaceSnapshot, workspace_snapshot as wire};
use muster_lua::host::{Kind, Observation, Subject};
use muster_lua::workspace::{Display, Frame, Tab, Window, Workspace};
use serde_json::json;

use super::Feed;

const KINDS: &[Kind] = &[
    Kind::WindowOpened,
    Kind::WindowClosed,
    Kind::WindowFocused,
    Kind::WindowFrameChanged,
    Kind::DisplaysChanged,
    Kind::TabOpened,
    Kind::TabClosed,
    Kind::TabFocused,
    Kind::TabReordered,
    Kind::PaneFocused,
];

pub(crate) fn project(
    snapshot: &WorkspaceSnapshot,
    tab_parts: impl Fn(&wire::Tab) -> Vec<muster_daemon_proto::TabPartMetadata>,
) -> Workspace {
    Workspace {
        windows: snapshot.windows.iter().map(|record| window(record, &tab_parts)).collect(),
        focused_window: focused_window(snapshot).map(|window| window.window_id.clone()),
        focused_pane: focused_pane(snapshot).map(|focus| focus.pane.to_string()),
        displays: snapshot.displays.iter().map(display).collect(),
    }
}

fn window(
    window: &wire::Window,
    tab_parts: &impl Fn(&wire::Tab) -> Vec<muster_daemon_proto::TabPartMetadata>,
) -> Window {
    Window {
        id: window.window_id.clone(),
        title: window.title.clone(),
        open: window.open,
        active_tab: window.active_tab.clone(),
        frame: recorded_frame(window).map(frame),
        display: window.display_id.clone(),
        full_screen: window.presentation.as_ref().is_some_and(|p| p.full_screen),
        tabs: window
            .tabs
            .iter()
            .map(|tab| {
                let parts = tab_parts(tab);
                Tab {
                    id: tab.id.clone(),
                    window: window.window_id.clone(),
                    name: parts
                        .iter()
                        .filter_map(|part| part.label.as_ref())
                        .max_by_key(|label| label.generation)
                        .and_then(|label| label.text.clone()),
                    color: parts
                        .iter()
                        .filter_map(|part| part.color.as_ref())
                        .max_by_key(|color| color.generation)
                        .and_then(|color| color.value.clone()),
                    zoomed: parts
                        .into_iter()
                        .max_by_key(|part| part.layout_generation)
                        .map_or_else(Vec::new, |part| part.zoomed),
                }
            })
            .collect(),
    }
}

fn frame(frame: wire::Frame) -> Frame {
    Frame {
        x_points: frame.x_points,
        y_points: frame.y_points,
        width_points: frame.width_points,
        height_points: frame.height_points,
    }
}

fn recorded_frame(window: &wire::Window) -> Option<wire::Frame> {
    window.presentation.as_ref()?.frame
}

fn display(display: &wire::Display) -> Display {
    Display {
        id: display.display_id.clone(),
        name: display.name.clone(),
        frame: display.frame.map(frame),
        visible_frame: display.visible_frame.map(frame),
        scale: display.scale,
        primary: display.primary,
    }
}

fn focused_window(snapshot: &WorkspaceSnapshot) -> Option<&wire::Window> {
    let id = snapshot.focused_window.as_deref()?;
    snapshot.windows.iter().find(|window| window.window_id == id && window.open)
}

struct Focus<'a> {
    window: &'a str,
    tab: &'a str,
    daemon: &'a str,
    pane: &'a str,
}

fn focused_pane(snapshot: &WorkspaceSnapshot) -> Option<Focus<'_>> {
    let window = focused_window(snapshot)?;
    let tab = window.active_tab.as_deref()?;
    let held = window.tabs.iter().find(|held| held.id == tab)?;
    let region = held.regions.iter().find(|region| region.keyboard)?;
    Some(Focus {
        window: &window.window_id,
        tab,
        daemon: &region.daemon,
        pane: region.pane.as_deref()?,
    })
}

pub(crate) fn changed(
    feed: &Feed,
    before: &WorkspaceSnapshot,
    after: &WorkspaceSnapshot,
    pane_exists: impl FnOnce(&str) -> bool,
) {
    if feed.wants_any(KINDS) {
        feed.push_batch(observations(before, after, crate::clock::now_ms(), pane_exists));
    }
}

fn observations(
    before: &WorkspaceSnapshot,
    after: &WorkspaceSnapshot,
    at_ms: u64,
    pane_exists: impl FnOnce(&str) -> bool,
) -> Vec<Observation> {
    let mut events = Vec::new();
    observe_windows(before, after, at_ms, &mut events);
    observe_tabs(before, after, at_ms, &mut events);
    if before.displays != after.displays {
        let displays: Vec<_> = after.displays.iter().map(display).collect();
        events.push(
            Observation::new(Kind::DisplaysChanged, Subject::None, at_ms)
                .with("displays", json!(displays)),
        );
    }
    if let Some(window) = focused_window(after)
        && focused_window(before).is_none_or(|old| old.window_id != window.window_id)
    {
        events.push(
            Observation::new(Kind::WindowFocused, Subject::None, at_ms)
                .with("window", window.window_id.as_str()),
        );
    }
    if let Some(focus) = focused_pane(after)
        && focused_pane(before).is_none_or(|old| old.pane != focus.pane)
        && pane_exists(focus.pane)
    {
        events.push(
            Observation::new(Kind::PaneFocused, Subject::Pane(focus.pane.to_string()), at_ms)
                .with("window", focus.window)
                .with("tab", focus.tab)
                .with("daemon", focus.daemon),
        );
    }
    events
}

fn observe_windows(
    before: &WorkspaceSnapshot,
    after: &WorkspaceSnapshot,
    at_ms: u64,
    events: &mut Vec<Observation>,
) {
    for window in before.windows.iter().filter(|window| window.open) {
        if after.windows.iter().all(|after| after.window_id != window.window_id || !after.open) {
            events.push(
                Observation::new(Kind::WindowClosed, Subject::None, at_ms)
                    .with("window", window.window_id.as_str()),
            );
        }
    }
    for window in &after.windows {
        let old = before.windows.iter().find(|old| old.window_id == window.window_id);
        if window.open && old.is_none_or(|old| !old.open) {
            events.push(
                Observation::new(Kind::WindowOpened, Subject::None, at_ms)
                    .with("window", window.window_id.as_str()),
            );
        }
        let recorded = recorded_frame(window);
        let previous_frame = old.and_then(recorded_frame);
        let previous_display = old.and_then(|old| old.display_id.as_ref());
        if previous_frame != recorded || previous_display != window.display_id.as_ref() {
            events.push(
                Observation::new(Kind::WindowFrameChanged, Subject::None, at_ms)
                    .with("window", window.window_id.as_str())
                    .with("frame", json!(recorded.map(frame)))
                    .with("display", json!(window.display_id)),
            );
        }
    }
}

fn tab_holders(snapshot: &WorkspaceSnapshot) -> BTreeMap<&str, &str> {
    snapshot
        .windows
        .iter()
        .flat_map(|window| {
            window.tabs.iter().map(|tab| (tab.id.as_str(), window.window_id.as_str()))
        })
        .collect()
}

fn observe_tabs(
    before: &WorkspaceSnapshot,
    after: &WorkspaceSnapshot,
    at_ms: u64,
    events: &mut Vec<Observation>,
) {
    let old_holders = tab_holders(before);
    let new_holders = tab_holders(after);
    for (&tab, &window) in &old_holders {
        if !new_holders.contains_key(tab) {
            events.push(
                Observation::new(Kind::TabClosed, Subject::None, at_ms)
                    .with("window", window)
                    .with("tab", tab),
            );
        }
    }
    for window in &after.windows {
        for tab in &window.tabs {
            if !old_holders.contains_key(tab.id.as_str()) {
                events.push(
                    Observation::new(Kind::TabOpened, Subject::None, at_ms)
                        .with("window", window.window_id.as_str())
                        .with("tab", tab.id.as_str()),
                );
            }
        }
        let old = before.windows.iter().find(|old| old.window_id == window.window_id);
        if reordered(old, window, &old_holders, &new_holders) {
            let tabs: Vec<_> = window.tabs.iter().map(|tab| tab.id.as_str()).collect();
            events.push(
                Observation::new(Kind::TabReordered, Subject::None, at_ms)
                    .with("window", window.window_id.as_str())
                    .with("tabs", json!(tabs)),
            );
        }
        let shown = old.filter(|old| old.open).and_then(|old| old.active_tab.as_ref());
        if window.open
            && let Some(tab) = &window.active_tab
            && Some(tab) != shown
        {
            events.push(
                Observation::new(Kind::TabFocused, Subject::None, at_ms)
                    .with("window", window.window_id.as_str())
                    .with("tab", tab.as_str()),
            );
        }
    }
}

fn reordered(
    old: Option<&wire::Window>,
    window: &wire::Window,
    old_holders: &BTreeMap<&str, &str>,
    new_holders: &BTreeMap<&str, &str>,
) -> bool {
    let id = window.window_id.as_str();
    if window.tabs.iter().any(|tab| old_holders.get(tab.id.as_str()).is_some_and(|&old| old != id))
    {
        return true;
    }
    old.is_some_and(|old| {
        let previous = old.tabs.iter().filter(|tab| new_holders.get(tab.id.as_str()) == Some(&id));
        let current =
            window.tabs.iter().filter(|tab| old_holders.get(tab.id.as_str()) == Some(&id));
        previous.map(|tab| &tab.id).ne(current.map(|tab| &tab.id))
    })
}
