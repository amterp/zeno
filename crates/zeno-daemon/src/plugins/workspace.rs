use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::json;
use zeno_daemon_proto::{
    self as proto, FloatingBounds, TabPartMetadata, WorkspaceSnapshot, floating_pane,
    workspace_snapshot as wire,
};
use zeno_lua::host::{Kind, Observation, Subject, World};
use zeno_lua::workspace::{
    Axis, Display, FloatScope, Frame, Layout, PaneFloat, Rect, Tab, Window, WindowFloat, Workspace,
};

use super::Feed;
use crate::workspace::same_socket;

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

/// A tab's part on one machine, with what the windows call that machine. This daemon's own part
/// has no name: a linked machine is not told what the windows call it.
type NamedPart = (Option<String>, TabPartMetadata);

/// `socket` is the socket this daemon serves, which says what the windows call it.
pub(crate) fn project(
    snapshot: &WorkspaceSnapshot,
    socket: &str,
    tab_parts: impl Fn(&wire::Tab) -> Vec<NamedPart>,
) -> Workspace {
    let workstation = listed_name(snapshot, socket);
    Workspace {
        windows: snapshot
            .windows
            .iter()
            .map(|record| window(record, workstation, &tab_parts))
            .collect(),
        focused_window: focused_window(snapshot).map(|window| window.window_id.clone()),
        focused_pane: focused_pane(snapshot).map(|focus| focus.pane.to_string()),
        displays: snapshot.displays.iter().map(display).collect(),
        font_size_offsets: Some(
            snapshot
                .font_sizes
                .iter()
                .map(|size| (size.pane.clone(), size.offset_points))
                .collect(),
        ),
    }
}

fn window(
    window: &wire::Window,
    workstation: &str,
    tab_parts: &impl Fn(&wire::Tab) -> Vec<NamedPart>,
) -> Window {
    let mut floating: Vec<WindowFloat> = window
        .floating
        .iter()
        .map(|entry| WindowFloat {
            pane: entry.pane_id.clone(),
            daemon: entry.daemon.clone(),
            rect: entry.bounds.map_or(DEFAULT_RECT, rect),
            minimized: entry.minimized,
            order: entry.z_order,
        })
        .collect();
    floating.sort_by_key(|entry| entry.order);
    Window {
        id: window.window_id.clone(),
        title: window.title.clone(),
        open: window.open,
        active_tab: window.active_tab.clone(),
        frame: recorded_frame(window).map(frame),
        display: window.display_id.clone(),
        full_screen: window.presentation.as_ref().is_some_and(|p| p.full_screen),
        sidebar: window.presentation.as_ref().is_some_and(|p| p.sidebar),
        sidebar_width_points: window
            .presentation
            .as_ref()
            .map(|p| p.sidebar_width_points)
            .filter(|width| *width > 0.0),
        floating,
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
                        .filter_map(|(_, part)| part.label.as_ref())
                        .max_by_key(|label| label.generation)
                        .and_then(|label| label.text.clone()),
                    color: parts
                        .iter()
                        .filter_map(|(_, part)| part.color.as_ref())
                        .max_by_key(|color| color.generation)
                        .and_then(|color| color.value.clone()),
                    layout: newest_layout(tab, &parts, workstation),
                    zoomed: parts
                        .into_iter()
                        .max_by_key(|(_, part)| part.layout_generation)
                        .map_or_else(Vec::new, |(_, part)| part.zoomed),
                }
            })
            .collect(),
    }
}

/// The tab's tree as its newest part has it. A part of a tab that spans machines keeps the whole
/// tree, with the other machines' panes in their places, so the newest part's copy is the tab's
/// layout. The first of two equally new parts is this daemon's own. A linked machine's part
/// with no tree is passed over, since a daemon older than the field sends none either way.
fn newest_layout(tab: &wire::Tab, parts: &[NamedPart], workstation: &str) -> Option<Layout> {
    let mut newest: Option<&NamedPart> = None;
    for part in parts {
        let (daemon, held) = part;
        if daemon.is_some() && held.root.is_none() {
            continue;
        }
        if newest.is_none_or(|(_, newest)| held.layout_generation > newest.layout_generation) {
            newest = Some(part);
        }
    }
    let (daemon, part) = newest?;
    let root = part.root.as_ref()?;
    layout(root, daemon.as_deref().unwrap_or_else(|| own_name(tab, root, workstation)))
}

/// What the windows call the daemon whose own copy of `tab`'s tree is `root`: the one machine
/// the tab has a part on that the tree names for none of its panes, else `workstation`. The
/// tree names no machine that holds only floating panes of the tab.
fn own_name<'a>(tab: &'a wire::Tab, root: &proto::Node, workstation: &'a str) -> &'a str {
    fn foreign<'a>(node: &'a proto::Node, found: &mut HashSet<&'a str>) {
        match &node.node {
            Some(proto::node::Node::Foreign(leaf)) => {
                found.insert(&leaf.daemon);
            }
            Some(proto::node::Node::Split(split)) => {
                for child in [&split.first, &split.second].into_iter().flatten() {
                    foreign(child, found);
                }
            }
            _ => {}
        }
    }
    let mut named = HashSet::new();
    foreign(root, &mut named);
    let mut own = tab
        .regions
        .iter()
        .map(|region| region.daemon.as_str())
        .filter(|daemon| !named.contains(daemon));
    match (own.next(), own.next()) {
        (Some(one), None) => one,
        _ => workstation,
    }
}

/// What the windows call the daemon serving `socket`, as the workspace's own state reads it:
/// the local daemon listed at that path, else the one listed at none, else the first, else
/// `local`.
fn listed_name<'a>(snapshot: &'a WorkspaceSnapshot, socket: &str) -> &'a str {
    use wire::daemon::Endpoint;
    let local = || {
        snapshot.daemons.iter().filter_map(|daemon| match &daemon.endpoint {
            Some(Endpoint::Local(local)) => {
                Some((daemon.id.as_str(), local.socket_path.as_deref()))
            }
            _ => None,
        })
    };
    local()
        .find(|(_, path)| *path == Some(socket))
        .or_else(|| local().find(|(_, path)| path.is_some_and(|path| same_socket(path, socket))))
        .or_else(|| local().find(|(_, path)| path.is_none()))
        .or_else(|| local().next())
        .map_or("local", |(id, _)| id)
}

fn layout(node: &proto::Node, own: &str) -> Option<Layout> {
    use proto::node::Node;
    Some(match node.node.as_ref()? {
        Node::Pane(pane) => Layout::Pane { pane: pane.clone(), daemon: own.to_string() },
        Node::Foreign(foreign) => {
            Layout::Pane { pane: foreign.pane.clone(), daemon: foreign.daemon.clone() }
        }
        Node::Split(split) => Layout::Split {
            axis: match split.axis() {
                proto::Axis::Columns => Axis::Columns,
                proto::Axis::Rows => Axis::Rows,
                proto::Axis::Unspecified => return None,
            },
            // To six places, so a ratio written as 0.3 reads back as 0.3 and not as the nearest
            // 32-bit number widened.
            ratio: (f64::from(split.ratio) * 1e6).round() / 1e6,
            first: Box::new(layout(split.first.as_deref()?, own)?),
            second: Box::new(layout(split.second.as_deref()?, own)?),
        },
    })
}

const DEFAULT_RECT: Rect =
    Rect { x_fraction: 0.1, y_fraction: 0.1, width_fraction: 0.8, height_fraction: 0.8 };

fn rect(bounds: FloatingBounds) -> Rect {
    Rect {
        x_fraction: f64::from(bounds.x_fraction),
        y_fraction: f64::from(bounds.y_fraction),
        width_fraction: f64::from(bounds.width_fraction),
        height_fraction: f64::from(bounds.height_fraction),
    }
}

pub(crate) fn collect_tab_floats(
    workspace: Option<&WorkspaceSnapshot>,
    parts: Vec<TabPartMetadata>,
) -> BTreeMap<String, PaneFloat> {
    let holders = workspace.map(tab_holders).unwrap_or_default();
    let mut by_tab: BTreeMap<String, Vec<TabPartMetadata>> = BTreeMap::new();
    for part in parts {
        if !part.closed {
            by_tab.entry(part.tab.clone()).or_default().push(part);
        }
    }
    let mut out = BTreeMap::new();
    for (tab_id, tab_parts) in by_tab {
        let window = holders.get(tab_id.as_str()).map(|id| (*id).to_string());
        for (order, (pane_id, bounds, minimized)) in
            merged_tab_floats(&tab_parts).into_iter().enumerate()
        {
            out.insert(
                pane_id,
                PaneFloat {
                    scope: FloatScope::Tab,
                    window: window.clone(),
                    tab: Some(tab_id.clone()),
                    rect: bounds.map(rect),
                    minimized: Some(minimized),
                    order: Some(u32::try_from(order).unwrap_or(u32::MAX)),
                },
            );
        }
    }
    out
}

fn merged_tab_floats(parts: &[TabPartMetadata]) -> Vec<(String, Option<FloatingBounds>, bool)> {
    // Per-pane latest local edit: `Some((bounds, minimized))` if still floating on its owner, or
    // `None` if the owner tiled it locally.
    type LocalEdit = (u64, Option<(Option<FloatingBounds>, bool)>);
    let mut local_edits: BTreeMap<String, LocalEdit> = BTreeMap::new();
    for part in parts {
        let Some(floating) = &part.floating else { continue };
        let owned_entries: BTreeMap<&str, (Option<FloatingBounds>, bool)> = floating
            .panes
            .iter()
            .filter_map(|entry| match &entry.member {
                Some(floating_pane::Member::Pane(pane_id)) => {
                    Some((pane_id.as_str(), (entry.bounds, entry.minimized)))
                }
                _ => None,
            })
            .collect();
        for (pane_id, &rev) in &floating.local_edits {
            let state = owned_entries.get(pane_id.as_str()).copied();
            match local_edits.get(pane_id) {
                Some(&(seen_rev, _)) if seen_rev >= rev => {}
                _ => {
                    local_edits.insert(pane_id.clone(), (rev, state));
                }
            }
        }
        for (pane_id, state) in owned_entries {
            let rev = floating.local_edits.get(pane_id).copied().unwrap_or(0);
            local_edits.entry(pane_id.to_string()).or_insert((rev, Some(state)));
        }
    }

    let Some(base) = parts.iter().max_by_key(|part| part.layout_generation) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    if base.layout_generation > 0
        && let Some(floating) = &base.floating
    {
        for entry in &floating.panes {
            let pane_id = match &entry.member {
                Some(floating_pane::Member::Pane(id)) => id.clone(),
                Some(floating_pane::Member::Foreign(foreign)) => foreign.pane.clone(),
                None => continue,
            };
            if !seen.insert(pane_id.clone()) {
                continue;
            }
            let base_edit = floating.local_edits.get(&pane_id).copied().unwrap_or(0);
            match local_edits.get(&pane_id) {
                Some(&(rev, Some((bounds, minimized)))) if rev > base_edit => {
                    result.push((pane_id, bounds, minimized));
                }
                Some(&(rev, None)) if rev > base_edit => {
                    // Owner tiled this pane locally after the replicated layout was written.
                }
                _ => result.push((pane_id, entry.bounds, entry.minimized)),
            }
        }
    }
    for part in parts {
        let Some(floating) = &part.floating else { continue };
        for entry in &floating.panes {
            let Some(floating_pane::Member::Pane(pane_id)) = &entry.member else { continue };
            if !seen.insert(pane_id.clone()) {
                continue;
            }
            if matches!(local_edits.get(pane_id), Some(&(_, None))) {
                continue;
            }
            result.push((pane_id.clone(), entry.bounds, entry.minimized));
        }
    }
    result
}

pub(crate) fn attach_pane_floats(world: &mut World, tab_floats: &BTreeMap<String, PaneFloat>) {
    let mut window_floats: BTreeMap<&str, PaneFloat> = BTreeMap::new();
    for window in &world.workspace.windows {
        for float in &window.floating {
            window_floats.insert(
                float.pane.as_str(),
                PaneFloat {
                    scope: FloatScope::Window,
                    window: Some(window.id.clone()),
                    tab: None,
                    rect: Some(float.rect),
                    minimized: Some(float.minimized),
                    order: Some(float.order),
                },
            );
        }
    }
    for pane in &mut world.panes {
        if let Some(float) = window_floats.get(pane.record.pane.as_str()) {
            Arc::make_mut(pane).floating = Some(float.clone());
        } else if pane.floating.is_none()
            && let Some(float) = tab_floats.get(&pane.record.pane)
        {
            Arc::make_mut(pane).floating = Some(float.clone());
        }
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
    tab: Option<&'a str>,
    daemon: &'a str,
    pane: &'a str,
}

fn focused_pane(snapshot: &WorkspaceSnapshot) -> Option<Focus<'_>> {
    let window = focused_window(snapshot)?;
    if let Some(pane) = window.focused_float.as_deref()
        && let Some(entry) =
            window.floating.iter().find(|entry| entry.pane_id == pane && !entry.minimized)
    {
        return Some(Focus {
            window: &window.window_id,
            tab: None,
            daemon: &entry.daemon,
            pane: &entry.pane_id,
        });
    }
    let tab = window.active_tab.as_deref()?;
    let held = window.tabs.iter().find(|held| held.id == tab)?;
    let region = held.regions.iter().find(|region| region.keyboard)?;
    Some(Focus {
        window: &window.window_id,
        tab: Some(tab),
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
        let mut event =
            Observation::new(Kind::PaneFocused, Subject::Pane(focus.pane.to_string()), at_ms)
                .with("window", focus.window)
                .with("daemon", focus.daemon);
        if let Some(tab) = focus.tab {
            event = event.with("tab", tab);
        }
        events.push(event);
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
