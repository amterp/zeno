//! The windows' workspace, between the daemon protocol and `muster_core`'s account of it.

use muster_core::composition::workspace::{
    Display, FloatChange, WindowFloat, Workspace, WorkspaceChange, WorkspaceShared, WorkspaceWindow,
};
use muster_core::composition::{
    Daemon, DaemonId, Endpoint, Frame, PaneKey, Presentation, SavedRegion, SavedTab, WindowName,
};
use muster_core::floating::{Bounds, StackPosition};
use muster_core::mirror::backend::{PaneId, TabId};
use muster_daemon_proto as proto;
use proto::workspace_request::{self as request, Ask};
use proto::workspace_snapshot as wire;

/// A daemon's workspace. A window with no presentation, or a daemon or screen missing a part,
/// is read with that part at its default: the daemon refuses to keep one, so none arrives.
pub fn read(snapshot: proto::WorkspaceSnapshot) -> Workspace {
    Workspace {
        rev: snapshot.workspace_rev,
        daemon_identity: snapshot.daemon_identity,
        windows: snapshot.windows.into_iter().map(read_window).collect(),
        focused_window: snapshot.focused_window.map(WindowName::new),
        shared: WorkspaceShared {
            daemons: snapshot.daemons.into_iter().filter_map(read_daemon).collect(),
            font_sizes: snapshot
                .font_sizes
                .into_iter()
                .map(|size| {
                    let pane = PaneKey::new(&DaemonId::new(size.daemon), &PaneId::new(size.pane));
                    (pane, size.offset_points)
                })
                .collect(),
            removed: snapshot
                .removed
                .into_iter()
                .map(|removed| (TabId::new(removed.tab), PaneId::new(removed.pane)))
                .collect(),
            departed_parts: snapshot
                .departed_parts
                .into_iter()
                .map(|departed| (TabId::new(departed.tab), DaemonId::new(departed.daemon)))
                .collect(),
        },
        displays: snapshot
            .displays
            .into_iter()
            .map(|display| Display {
                id: display.display_id,
                name: display.name,
                frame: display.frame.map_or(NO_FRAME, read_frame),
                visible_frame: display.visible_frame.map_or(NO_FRAME, read_frame),
                scale: display.scale,
                primary: display.primary,
            })
            .collect(),
    }
}

const NO_FRAME: Frame = Frame { x: 0.0, y: 0.0, width: 0.0, height: 0.0 };

fn read_daemon(daemon: wire::Daemon) -> Option<Daemon> {
    let endpoint = match daemon.endpoint? {
        wire::daemon::Endpoint::Local(local) => Endpoint::Local { socket_path: local.socket_path },
        wire::daemon::Endpoint::Ssh(ssh) => {
            Endpoint::Ssh { host: ssh.host, options: ssh.options, socket_path: ssh.socket_path }
        }
    };
    Some(Daemon { id: DaemonId::new(daemon.id), endpoint })
}

fn read_frame(frame: wire::Frame) -> Frame {
    Frame {
        x: frame.x_points,
        y: frame.y_points,
        width: frame.width_points,
        height: frame.height_points,
    }
}

fn read_window(window: wire::Window) -> WorkspaceWindow {
    let presentation = window.presentation.unwrap_or_default();
    let mut floating = window.floating;
    floating.sort_by_key(|float| float.z_order);
    let floating: Vec<WindowFloat> = floating
        .into_iter()
        .map(|float| WindowFloat {
            pane: PaneKey::new(&DaemonId::new(float.daemon), &PaneId::new(float.pane_id)),
            bounds: float.bounds.map_or(Bounds::CENTERED, read_bounds),
            minimized: float.minimized,
            rev: float.rev,
        })
        .collect();
    let focused_float = window.focused_float.as_deref().and_then(|pane| {
        floating
            .iter()
            .find(|float| float.pane.pane.as_str() == pane && !float.minimized)
            .map(|float| float.pane.clone())
    });
    WorkspaceWindow {
        name: WindowName::new(window.window_id),
        tabs: window.tabs.into_iter().map(read_tab).collect(),
        showing: window.active_tab.map(TabId::new),
        presentation: Presentation {
            sidebar: presentation.sidebar,
            sidebar_width: presentation.sidebar_width_points,
            frame: presentation.frame.map(read_frame),
            full_screen: presentation.full_screen,
            hidden_collapsed: presentation.hidden_collapsed,
            folded_tabs: presentation.folded_tabs.into_iter().map(TabId::new).collect(),
            needs_you_folded: presentation.needs_you_folded,
        },
        display_id: window.display_id,
        open: window.open,
        floating,
        focused_float,
    }
}

fn read_bounds(bounds: proto::FloatingBounds) -> Bounds {
    Bounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

fn bounds(bounds: Bounds) -> proto::FloatingBounds {
    proto::FloatingBounds {
        x_fraction: bounds.x_fraction,
        y_fraction: bounds.y_fraction,
        width_fraction: bounds.width_fraction,
        height_fraction: bounds.height_fraction,
    }
}

fn read_tab(tab: wire::Tab) -> SavedTab {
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

fn frame(frame: Frame) -> wire::Frame {
    wire::Frame {
        x_points: frame.x,
        y_points: frame.y,
        width_points: frame.width,
        height_points: frame.height,
    }
}

fn presentation(presentation: &Presentation) -> wire::Presentation {
    wire::Presentation {
        sidebar: presentation.sidebar,
        sidebar_width_points: presentation.sidebar_width,
        frame: presentation.frame.map(frame),
        full_screen: presentation.full_screen,
        hidden_collapsed: presentation.hidden_collapsed,
        folded_tabs: presentation.folded_tabs.iter().map(ToString::to_string).collect(),
        needs_you_folded: presentation.needs_you_folded,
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

/// The request that has the daemon make one step.
pub fn ask(change: &WorkspaceChange) -> Ask {
    match change {
        // Whole, which is right only because the daemon has no such window. Its floating
        // panes are put by steps of their own, which is what gives each one its rev.
        WorkspaceChange::AddWindow(window) => Ask::PutWindow(request::PutWindow {
            window: Some(wire::Window {
                window_id: window.name.to_string(),
                title: None,
                tabs: window.tabs.iter().map(tab).collect(),
                active_tab: window.showing.as_ref().map(ToString::to_string),
                presentation: Some(presentation(&window.presentation)),
                display_id: window.display_id.clone(),
                last_focused_at_ms: 0,
                floating: Vec::new(),
                open: window.open,
                focused_float: None,
            }),
        }),
        WorkspaceChange::ForgetWindow(window) => {
            Ask::RemoveWindow(request::RemoveWindow { window_id: window.to_string() })
        }
        WorkspaceChange::DropTabs(tabs) => Ask::DropTabs(request::DropTabs {
            tabs: tabs.iter().map(ToString::to_string).collect(),
        }),
        WorkspaceChange::ClaimTabs { window, tabs } => Ask::ClaimUnheld(request::ClaimUnheld {
            window_id: Some(window.to_string()),
            tabs: tabs.iter().map(tab).collect(),
        }),
        WorkspaceChange::MoveTab { tab, window, before } => Ask::MoveTab(request::MoveTab {
            tab: tab.to_string(),
            window_id: window.to_string(),
            before: before.as_ref().map(ToString::to_string),
        }),
        WorkspaceChange::PutTab(put) => Ask::PutTab(request::PutTab { tab: Some(tab(put)) }),
        WorkspaceChange::ShowTab { window, tab } => {
            Ask::ShowTab(request::ShowTab { window_id: window.to_string(), tab: tab.to_string() })
        }
        WorkspaceChange::SetFrame { window, frame: sits, full_screen, display_id } => {
            Ask::SetFrame(request::SetFrame {
                window_id: window.to_string(),
                frame: sits.map(frame),
                full_screen: *full_screen,
                display_id: display_id.clone(),
            })
        }
        WorkspaceChange::SetPresentation { window, presentation: chrome } => {
            Ask::SetPresentation(request::SetPresentation {
                window_id: window.to_string(),
                presentation: Some(presentation(chrome)),
            })
        }
        WorkspaceChange::SetOpen { window, open } => {
            Ask::SetOpen(request::SetOpen { window_id: window.to_string(), open: *open })
        }
        WorkspaceChange::PutFloat { window, float } => Ask::PutFloat(request::PutFloat {
            window_id: window.to_string(),
            daemon: float.pane.daemon.to_string(),
            pane_id: float.pane.pane.to_string(),
            bounds: Some(bounds(float.bounds)),
            minimized: float.minimized,
            above_rev: float.rev,
        }),
        WorkspaceChange::SetFloat { pane, change } => Ask::SetFloat(request::SetFloat {
            daemon: pane.daemon.to_string(),
            pane_id: pane.pane.to_string(),
            change: Some(match change {
                FloatChange::Bounds(to) => request::set_float::Change::Bounds(bounds(*to)),
                FloatChange::Minimized(minimized) => {
                    request::set_float::Change::Minimized(*minimized)
                }
                FloatChange::Stack(position) => request::set_float::Change::StackPosition(
                    match position {
                        StackPosition::Front => proto::StackPosition::Front,
                        StackPosition::Back => proto::StackPosition::Back,
                    }
                    .into(),
                ),
            }),
        }),
        WorkspaceChange::DropFloat { pane, rev } => Ask::DropFloat(request::DropFloat {
            daemon: pane.daemon.to_string(),
            pane_id: pane.pane.to_string(),
            rev: *rev,
        }),
        WorkspaceChange::SetFocusedFloat { window, pane } => {
            Ask::SetFocusedFloat(request::SetFocusedFloat {
                window_id: window.to_string(),
                pane_id: pane.as_ref().map(|pane| pane.pane.to_string()),
            })
        }
    }
}

pub fn focus_window(window: &WindowName) -> Ask {
    Ask::FocusWindow(request::FocusWindow { window_id: window.to_string() })
}

pub fn report_displays(displays: &[Display]) -> Ask {
    Ask::ReportDisplays(request::ReportDisplays {
        displays: displays
            .iter()
            .map(|display| wire::Display {
                display_id: display.id.clone(),
                name: display.name.clone(),
                frame: Some(frame(display.frame)),
                visible_frame: Some(frame(display.visible_frame)),
                scale: display.scale,
                primary: display.primary,
            })
            .collect(),
    })
}

pub fn put_shared(shared: &WorkspaceShared) -> Ask {
    Ask::PutShared(request::PutShared {
        daemons: shared
            .daemons
            .iter()
            .map(|daemon| wire::Daemon {
                id: daemon.id.to_string(),
                endpoint: Some(match &daemon.endpoint {
                    Endpoint::Local { socket_path } => {
                        wire::daemon::Endpoint::Local(wire::daemon::Local {
                            socket_path: socket_path.clone(),
                        })
                    }
                    Endpoint::Ssh { host, options, socket_path } => {
                        wire::daemon::Endpoint::Ssh(wire::daemon::Ssh {
                            host: host.clone(),
                            options: options.clone(),
                            socket_path: socket_path.clone(),
                        })
                    }
                }),
            })
            .collect(),
        font_sizes: shared
            .font_sizes
            .entries()
            .map(|(pane, offset_points)| wire::FontSize {
                daemon: pane.daemon.to_string(),
                pane: pane.pane.to_string(),
                offset_points,
            })
            .collect(),
        removed: shared
            .removed
            .iter()
            .map(|(tab, pane)| wire::RemovedPane { tab: tab.to_string(), pane: pane.to_string() })
            .collect(),
        departed_parts: shared
            .departed_parts
            .iter()
            .map(|(tab, daemon)| wire::DepartedPart {
                tab: tab.to_string(),
                daemon: daemon.to_string(),
            })
            .collect(),
    })
}
