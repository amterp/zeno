//! The workspace as the daemon protocol says it.

use muster_core::composition::{
    Daemon, DaemonId, Endpoint, FontSizes, Frame, PaneKey, Presentation, SavedRegion, SavedTab,
    WindowName,
};
use muster_core::mirror::backend::{PaneId, TabId};
use muster_daemon_proto as proto;
use proto::workspace_snapshot as wire;

use super::state::{
    DisplayInfo, FloatingBounds, Parts, WindowFloatingEntry, WindowRecord, WorkspaceState,
};

pub(crate) fn snapshot(state: &WorkspaceState) -> proto::WorkspaceSnapshot {
    let parts = state.parts();
    proto::WorkspaceSnapshot {
        // The state does not know whose it is: the session says, as it sends one.
        daemon_identity: String::new(),
        workspace_rev: parts.workspace_rev,
        daemons: parts.daemons.iter().map(daemon).collect(),
        windows: parts.windows.iter().map(window).collect(),
        focused_window: parts.focused_window.as_ref().map(ToString::to_string),
        font_sizes: parts
            .font_sizes
            .entries()
            .map(|(pane, offset_points)| wire::FontSize {
                daemon: pane.daemon.to_string(),
                pane: pane.pane.to_string(),
                offset_points,
            })
            .collect(),
        removed: parts
            .removed
            .iter()
            .map(|(tab, pane)| wire::RemovedPane { tab: tab.to_string(), pane: pane.to_string() })
            .collect(),
        departed_parts: parts
            .departed_parts
            .iter()
            .map(|(tab, daemon)| wire::DepartedPart {
                tab: tab.to_string(),
                daemon: daemon.to_string(),
            })
            .collect(),
        displays: parts
            .displays
            .iter()
            .map(|display| wire::Display {
                display_id: display.display_id.clone(),
                name: display.name.clone(),
                frame: Some(frame(display.frame)),
                visible_frame: Some(frame(display.visible_frame)),
                scale: display.scale,
                primary: display.primary,
            })
            .collect(),
    }
}

fn daemon(daemon: &Daemon) -> wire::Daemon {
    let endpoint = match &daemon.endpoint {
        Endpoint::Local { socket_path } => {
            wire::daemon::Endpoint::Local(wire::daemon::Local { socket_path: socket_path.clone() })
        }
        Endpoint::Ssh { host, options, socket_path } => {
            wire::daemon::Endpoint::Ssh(wire::daemon::Ssh {
                host: host.clone(),
                options: options.clone(),
                socket_path: socket_path.clone(),
            })
        }
    };
    wire::Daemon { id: daemon.id.to_string(), endpoint: Some(endpoint) }
}

fn frame(frame: Frame) -> wire::Frame {
    wire::Frame {
        x_points: frame.x,
        y_points: frame.y,
        width_points: frame.width,
        height_points: frame.height,
    }
}

pub(crate) fn window(record: &WindowRecord) -> wire::Window {
    let presentation = &record.presentation;
    wire::Window {
        window_id: record.window_id.to_string(),
        title: record.title.clone(),
        tabs: record.tabs.iter().map(tab).collect(),
        active_tab: record.active_tab.as_ref().map(ToString::to_string),
        presentation: Some(wire::Presentation {
            sidebar: presentation.sidebar,
            sidebar_width_points: presentation.sidebar_width,
            frame: presentation.frame.map(frame),
            full_screen: presentation.full_screen,
            hidden_collapsed: presentation.hidden_collapsed,
            folded_tabs: presentation.folded_tabs.iter().map(ToString::to_string).collect(),
            needs_you_folded: presentation.needs_you_folded,
        }),
        display_id: record.display_id.clone(),
        last_focused_at_ms: record.last_focused_at_ms,
        floating: record
            .floating
            .iter()
            .map(|entry| wire::Float {
                pane_id: entry.pane_id.to_string(),
                daemon: entry.daemon.to_string(),
                bounds: Some(proto::FloatingBounds {
                    x_fraction: entry.bounds.x_fraction,
                    y_fraction: entry.bounds.y_fraction,
                    width_fraction: entry.bounds.width_fraction,
                    height_fraction: entry.bounds.height_fraction,
                }),
                minimized: entry.minimized,
                z_order: entry.z_order,
                rev: entry.rev,
            })
            .collect(),
        open: record.open,
        focused_float: record.focused_float.as_ref().map(ToString::to_string),
    }
}

fn tab(tab: &SavedTab) -> wire::Tab {
    wire::Tab {
        id: tab.id.to_string(),
        regions: tab
            .regions
            .iter()
            .map(|region| wire::Region {
                daemon: region.daemon.to_string(),
                weight: region.weight,
                pane: region.pane.as_ref().map(ToString::to_string),
                keyboard: region.keyboard,
            })
            .collect(),
    }
}

/// Reads a whole state another daemon sent, refusing one that leaves out what a state needs or
/// breaks one of its rules.
pub(crate) fn state(snapshot: proto::WorkspaceSnapshot) -> Result<WorkspaceState, String> {
    let parts = Parts {
        workspace_rev: snapshot.workspace_rev,
        daemons: snapshot.daemons.into_iter().map(read_daemon).collect::<Result<_, _>>()?,
        windows: snapshot.windows.into_iter().map(read_window).collect::<Result<_, _>>()?,
        focused_window: snapshot.focused_window.map(WindowName::new),
        font_sizes: read_font_sizes(snapshot.font_sizes),
        removed: read_removed(snapshot.removed),
        departed_parts: read_departed(snapshot.departed_parts),
        displays: snapshot.displays.into_iter().map(read_display).collect::<Result<_, _>>()?,
    };
    WorkspaceState::from_parts(parts).map_err(|refused| refused.to_string())
}

pub(crate) fn read_font_sizes(sizes: Vec<wire::FontSize>) -> FontSizes {
    sizes
        .into_iter()
        .map(|size| {
            let pane = PaneKey::new(&DaemonId::new(size.daemon), &PaneId::new(size.pane));
            (pane, size.offset_points)
        })
        .collect()
}

pub(crate) fn read_removed(removed: Vec<wire::RemovedPane>) -> Vec<(TabId, PaneId)> {
    removed
        .into_iter()
        .map(|removed| (TabId::new(removed.tab), PaneId::new(removed.pane)))
        .collect()
}

pub(crate) fn read_departed(departed: Vec<wire::DepartedPart>) -> Vec<(TabId, DaemonId)> {
    departed
        .into_iter()
        .map(|departed| (TabId::new(departed.tab), DaemonId::new(departed.daemon)))
        .collect()
}

pub(crate) fn read_daemon(daemon: wire::Daemon) -> Result<Daemon, String> {
    let endpoint = match daemon.endpoint {
        Some(wire::daemon::Endpoint::Local(local)) => {
            Endpoint::Local { socket_path: local.socket_path }
        }
        Some(wire::daemon::Endpoint::Ssh(ssh)) => {
            Endpoint::Ssh { host: ssh.host, options: ssh.options, socket_path: ssh.socket_path }
        }
        None => return Err(format!("daemon {} has no endpoint", daemon.id)),
    };
    Ok(Daemon { id: DaemonId::new(daemon.id), endpoint })
}

pub(crate) fn read_frame(frame: wire::Frame) -> Frame {
    Frame {
        x: frame.x_points,
        y: frame.y_points,
        width: frame.width_points,
        height: frame.height_points,
    }
}

pub(crate) fn read_window(window: wire::Window) -> Result<WindowRecord, String> {
    let presentation = window
        .presentation
        .ok_or_else(|| format!("window {} has no presentation", window.window_id))?;
    let floating = window
        .floating
        .into_iter()
        .map(|entry| {
            let bounds = entry
                .bounds
                .ok_or_else(|| format!("floating pane {} has no bounds", entry.pane_id))?;
            Ok(WindowFloatingEntry {
                pane_id: PaneId::new(entry.pane_id),
                daemon: DaemonId::new(entry.daemon),
                bounds: read_bounds(bounds),
                minimized: entry.minimized,
                z_order: entry.z_order,
                rev: entry.rev,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(WindowRecord {
        window_id: WindowName::new(window.window_id),
        title: window.title,
        tabs: window.tabs.into_iter().map(read_tab).collect(),
        active_tab: window.active_tab.map(TabId::new),
        presentation: read_presentation(presentation),
        display_id: window.display_id,
        last_focused_at_ms: window.last_focused_at_ms,
        floating,
        open: window.open,
        focused_float: window.focused_float.map(PaneId::new),
    })
}

pub(crate) fn read_bounds(bounds: proto::FloatingBounds) -> FloatingBounds {
    FloatingBounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

pub(crate) fn read_presentation(presentation: wire::Presentation) -> Presentation {
    Presentation {
        sidebar: presentation.sidebar,
        sidebar_width: presentation.sidebar_width_points,
        frame: presentation.frame.map(read_frame),
        full_screen: presentation.full_screen,
        hidden_collapsed: presentation.hidden_collapsed,
        folded_tabs: presentation.folded_tabs.into_iter().map(TabId::new).collect(),
        needs_you_folded: presentation.needs_you_folded,
    }
}

pub(crate) fn read_tab(tab: wire::Tab) -> SavedTab {
    SavedTab {
        id: TabId::new(tab.id),
        regions: tab
            .regions
            .into_iter()
            .map(|region| SavedRegion {
                daemon: DaemonId::new(region.daemon),
                weight: region.weight,
                pane: region.pane.map(PaneId::new),
                keyboard: region.keyboard,
            })
            .collect(),
    }
}

pub(crate) fn read_display(display: wire::Display) -> Result<DisplayInfo, String> {
    let (Some(frame), Some(visible_frame)) = (display.frame, display.visible_frame) else {
        return Err(format!("display {} has no frame", display.display_id));
    };
    Ok(DisplayInfo {
        display_id: display.display_id,
        name: display.name,
        frame: read_frame(frame),
        visible_frame: read_frame(visible_frame),
        scale: display.scale,
        primary: display.primary,
    })
}

#[cfg(test)]
mod tests {
    use super::super::store::tests::full;
    use super::*;

    fn with_a_display() -> WorkspaceState {
        let mut state = full();
        let frame = Frame { x: 0.0, y: 0.0, width: 1728.0, height: 1117.0 };
        state
            .set_displays(vec![DisplayInfo {
                display_id: "display-1".to_string(),
                name: "Built-in Retina Display".to_string(),
                frame,
                visible_frame: Frame { y: 38.0, height: 1079.0, ..frame },
                scale: 2.0,
                primary: true,
            }])
            .expect("set displays");
        state
    }

    #[test]
    fn a_state_crosses_the_protocol_whole_with_its_displays() {
        let sent = with_a_display();

        let received = state(snapshot(&sent));

        assert_eq!(received, Ok(sent));
    }

    #[test]
    fn a_snapshot_that_breaks_a_rule_or_leaves_a_part_out_is_refused() {
        let mut two_windows = snapshot(&full());
        let tab = two_windows.windows[0].tabs[0].clone();
        two_windows.windows[1].tabs.push(tab);
        assert_eq!(state(two_windows), Err("tab t1w3r07bsd is in two windows".to_string()));

        let mut no_endpoint = snapshot(&full());
        no_endpoint.daemons[0].endpoint = None;
        assert_eq!(state(no_endpoint), Err("daemon local has no endpoint".to_string()));

        let mut no_presentation = snapshot(&full());
        no_presentation.windows[0].presentation = None;
        assert_eq!(state(no_presentation), Err("window window-1 has no presentation".to_string()));
    }
}
