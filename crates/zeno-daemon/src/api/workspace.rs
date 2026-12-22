//! The WORKSPACE topic and `workspace.get`: what the workstation's windows hold, as the session
//! last heard it from `crate::workspace`.

use proto::workspace_snapshot as kept;
use zeno_api as api;
use zeno_daemon_proto as proto;

use api::workspace_snapshot as told;

use super::hub::Reach;
use super::{Api, Caller};
use crate::session::Shared;
use crate::session::workspace::KEEPS_NONE;

impl Api {
    /// Tells the topic's subscribers the workspace as it is now. Called with the session's lock
    /// held, as a subscription joins under it, so no subscriber misses or repeats a change.
    pub(crate) fn workspace_changed(&self, workspace: &proto::WorkspaceSnapshot) {
        self.publish(api::Topic::Workspace, None, || {
            api::event::Event::WorkspaceChanged(api::WorkspaceEvent {
                workspace: Some(snapshot(workspace)),
            })
        });
    }
}

pub(super) fn handle(
    shared: &Shared,
    caller: &Caller,
    correlation: String,
    asked: api::WorkspaceRequest,
) {
    match asked.request {
        Some(api::workspace_request::Request::Get(_)) => get(shared, caller, correlation),
        Some(api::workspace_request::Request::Change(change)) if caller.reach == Reach::Linked => {
            if let Some(request) = change.request {
                super::intents::workspace(
                    shared,
                    caller,
                    correlation,
                    change.guards.as_ref(),
                    crate::verbs::workspace::wire::from_api(request),
                );
            } else {
                shared.api.answer(
                    caller.connection,
                    super::refused(correlation, api::Refusal::Invalid, "specify a workspace verb"),
                );
            }
        }
        Some(api::workspace_request::Request::ScreenshotWindow(asked))
            if caller.reach == Reach::Linked =>
        {
            screenshot(shared, caller, correlation, &asked.window);
        }
        Some(
            api::workspace_request::Request::Change(_)
            | api::workspace_request::Request::ScreenshotWindow(_),
        )
        | None => shared.api.answer(
            caller.connection,
            super::refused(correlation, api::Refusal::Unsupported, super::NO_SUCH_REQUEST),
        ),
    }
}

/// A picture of one of the workstation's windows. A read, so a window that never answered changed
/// nothing, and the request is refused rather than left unknown.
fn screenshot(shared: &Shared, caller: &Caller, correlation: String, window: &str) {
    use zeno_verbs::Reason;

    let answer = match crate::verbs::workspace::window::screenshot(shared, window) {
        Ok(taken) => api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::WindowScreenshot(api::WindowScreenshot {
                png: taken.png,
                width_px: taken.width_px,
                height_px: taken.height_px,
                width_points: taken.width_points,
                height_points: taken.height_points,
            })),
            ..api::Answer::default()
        },
        Err((reason, why)) => {
            let refusal = match reason {
                Reason::NoWindow => api::Refusal::NotFound,
                Reason::NeedsWindow => api::Refusal::NeedsWindow,
                Reason::Unreachable | Reason::NoAnswer => api::Refusal::Unavailable,
                _ => api::Refusal::Unspecified,
            };
            super::refused(correlation, refusal, why)
        }
    };
    shared.api.answer(caller.connection, answer);
}

fn get(shared: &Shared, caller: &Caller, correlation: String) {
    let workspace = match caller.reach {
        Reach::Linked => shared.lock().workspace().map(snapshot),
        // Another machine's daemon is never told what this workstation's windows hold.
        Reach::OwnOnly => None,
    };
    let answer = if let Some(workspace) = workspace {
        api::Answer {
            correlation,
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::Workspace(workspace)),
            ..api::Answer::default()
        }
    } else {
        let why = match caller.reach {
            Reach::Linked => shared.workspace.now().err(),
            Reach::OwnOnly => None,
        };
        let why = why.unwrap_or_else(|| KEEPS_NONE.to_string());
        super::refused(correlation, api::Refusal::Unavailable, why)
    };
    shared.api.answer(caller.connection, answer);
}

pub(super) fn snapshot(workspace: &proto::WorkspaceSnapshot) -> api::WorkspaceSnapshot {
    api::WorkspaceSnapshot {
        workspace_rev: workspace.workspace_rev,
        daemons: workspace.daemons.iter().map(daemon).collect(),
        windows: workspace.windows.iter().map(window).collect(),
        focused_window: workspace.focused_window.clone(),
        font_sizes: workspace
            .font_sizes
            .iter()
            .map(|size| told::FontSize {
                daemon: size.daemon.clone(),
                pane: size.pane.clone(),
                offset_points: size.offset_points,
            })
            .collect(),
        removed: workspace
            .removed
            .iter()
            .map(|removed| told::RemovedPane {
                tab: removed.tab.clone(),
                pane: removed.pane.clone(),
            })
            .collect(),
        departed_parts: workspace
            .departed_parts
            .iter()
            .map(|departed| told::DepartedPart {
                tab: departed.tab.clone(),
                daemon: departed.daemon.clone(),
            })
            .collect(),
        displays: workspace
            .displays
            .iter()
            .map(|display| told::Display {
                display_id: display.display_id.clone(),
                name: display.name.clone(),
                frame: display.frame.map(frame),
                visible_frame: display.visible_frame.map(frame),
                scale: display.scale,
                primary: display.primary,
            })
            .collect(),
    }
}

fn daemon(daemon: &kept::Daemon) -> told::Daemon {
    let endpoint = daemon.endpoint.as_ref().map(|endpoint| match endpoint {
        kept::daemon::Endpoint::Local(local) => {
            told::daemon::Endpoint::Local(told::daemon::Local {
                socket_path: local.socket_path.clone(),
            })
        }
        kept::daemon::Endpoint::Ssh(ssh) => told::daemon::Endpoint::Ssh(told::daemon::Ssh {
            host: ssh.host.clone(),
            options: ssh.options.clone(),
            socket_path: ssh.socket_path.clone(),
        }),
    });
    told::Daemon { id: daemon.id.clone(), endpoint }
}

fn frame(frame: kept::Frame) -> told::Frame {
    told::Frame {
        x_points: frame.x_points,
        y_points: frame.y_points,
        width_points: frame.width_points,
        height_points: frame.height_points,
    }
}

fn window(window: &kept::Window) -> told::Window {
    told::Window {
        window_id: window.window_id.clone(),
        title: window.title.clone(),
        tabs: window
            .tabs
            .iter()
            .map(|tab| told::Tab {
                id: tab.id.clone(),
                regions: tab
                    .regions
                    .iter()
                    .map(|region| told::Region {
                        daemon: region.daemon.clone(),
                        weight: region.weight,
                        pane: region.pane.clone(),
                        keyboard: region.keyboard,
                    })
                    .collect(),
            })
            .collect(),
        active_tab: window.active_tab.clone(),
        presentation: window.presentation.as_ref().map(|presentation| told::Presentation {
            sidebar: presentation.sidebar,
            sidebar_width_points: presentation.sidebar_width_points,
            frame: presentation.frame.map(frame),
            full_screen: presentation.full_screen,
            hidden_collapsed: presentation.hidden_collapsed,
            folded_tabs: presentation.folded_tabs.clone(),
            needs_you_folded: presentation.needs_you_folded,
        }),
        display_id: window.display_id.clone(),
        last_focused_at_ms: window.last_focused_at_ms,
        floating: window
            .floating
            .iter()
            .map(|entry| told::Float {
                pane_id: entry.pane_id.clone(),
                daemon: entry.daemon.clone(),
                bounds: entry.bounds.map(|bounds| told::Bounds {
                    x_fraction: bounds.x_fraction,
                    y_fraction: bounds.y_fraction,
                    width_fraction: bounds.width_fraction,
                    height_fraction: bounds.height_fraction,
                }),
                minimized: entry.minimized,
                z_order: entry.z_order,
                rev: entry.rev,
            })
            .collect(),
        open: window.open,
        focused_float: window.focused_float.clone(),
    }
}
