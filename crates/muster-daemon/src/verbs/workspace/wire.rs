use muster_api::workspace_request as api;
use muster_api::workspace_snapshot as api_ws;
use muster_daemon_proto::FloatingBounds;
use muster_daemon_proto::workspace_verb as peer;
use muster_lua::workspace::{Change, Rect};

fn rect_from_api(bounds: api_ws::Bounds) -> Rect {
    Rect {
        x_fraction: f64::from(bounds.x_fraction),
        y_fraction: f64::from(bounds.y_fraction),
        width_fraction: f64::from(bounds.width_fraction),
        height_fraction: f64::from(bounds.height_fraction),
    }
}

pub(crate) fn rect_from_wire(bounds: FloatingBounds) -> Rect {
    Rect {
        x_fraction: f64::from(bounds.x_fraction),
        y_fraction: f64::from(bounds.y_fraction),
        width_fraction: f64::from(bounds.width_fraction),
        height_fraction: f64::from(bounds.height_fraction),
    }
}

#[expect(clippy::cast_possible_truncation, reason = "fractions are f32 on the wire")]
pub(crate) fn rect_to_wire(rect: Rect) -> FloatingBounds {
    FloatingBounds {
        x_fraction: rect.x_fraction as f32,
        y_fraction: rect.y_fraction as f32,
        width_fraction: rect.width_fraction as f32,
        height_fraction: rect.height_fraction as f32,
    }
}

fn missing_rect() -> Rect {
    Rect {
        x_fraction: f64::NAN,
        y_fraction: f64::NAN,
        width_fraction: f64::NAN,
        height_fraction: f64::NAN,
    }
}

pub(crate) fn from_api(request: api::change::Request) -> Change {
    use api::change::Request;
    match request {
        Request::WindowNew(api::WindowNew { tab, machine }) => Change::WindowNew { tab, machine },
        Request::WindowClose(api::WindowTarget { window }) => Change::WindowClose { window },
        Request::WindowFocus(api::WindowTarget { window }) => Change::WindowFocus { window },
        Request::WindowSetFrame(api::WindowSetFrame {
            window,
            x_points,
            y_points,
            width_points,
            height_points,
            display,
        }) => Change::WindowSetFrame {
            window,
            frame: muster_lua::workspace::Frame { x_points, y_points, width_points, height_points },
            display,
        },
        Request::TabNew(api::TabNew { window, machine, run, directory, name, focus, pane }) => {
            Change::TabNew { window, machine, run, directory, name, focus, pane }
        }
        Request::TabFocus(api::TabTarget { tab }) => Change::TabFocus { tab },
        Request::TabReorder(api::TabReorder { tab, window, before, after, index }) => {
            Change::TabReorder { tab, window, before, after, index }
        }
        Request::TabRename(api::TabRename { tab, name }) => Change::TabRename { tab, name },
        Request::TabColor(api::TabColor { tab, color }) => Change::TabColor { tab, color },
        Request::TabClose(api::TabTarget { tab }) => Change::TabClose { tab },
        Request::TabZoom(api::TabZoom { tab, panes }) => Change::TabZoom { tab, panes },
        Request::TabUnzoom(api::TabTarget { tab }) => Change::TabUnzoom { tab },
        Request::PaneFocus(api::PaneFocus { pane }) => Change::PaneFocus { pane },
        Request::PaneMove(api::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect,
            minimized,
        }) => Change::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect: rect.map(rect_from_api),
            minimized,
        },
        Request::PaneSetRect(api::PaneSetRect { pane, rect }) => {
            Change::PaneSetRect { pane, rect: rect.map_or_else(missing_rect, rect_from_api) }
        }
    }
}

pub(crate) fn from_peer(request: peer::Change) -> Change {
    use peer::Change as Request;
    match request {
        Request::WindowNew(peer::WindowNew { tab, machine }) => Change::WindowNew { tab, machine },
        Request::WindowClose(peer::WindowTarget { window }) => Change::WindowClose { window },
        Request::WindowFocus(peer::WindowTarget { window }) => Change::WindowFocus { window },
        Request::WindowSetFrame(peer::WindowSetFrame {
            window,
            x_points,
            y_points,
            width_points,
            height_points,
            display,
        }) => Change::WindowSetFrame {
            window,
            frame: muster_lua::workspace::Frame { x_points, y_points, width_points, height_points },
            display,
        },
        Request::TabNew(peer::TabNew { window, machine, run, directory, name, focus, pane }) => {
            Change::TabNew { window, machine, run, directory, name, focus, pane }
        }
        Request::TabFocus(peer::TabTarget { tab }) => Change::TabFocus { tab },
        Request::TabReorder(peer::TabReorder { tab, window, before, after, index }) => {
            Change::TabReorder { tab, window, before, after, index }
        }
        Request::TabRename(peer::TabRename { tab, name }) => Change::TabRename { tab, name },
        Request::TabColor(peer::TabColor { tab, color }) => Change::TabColor { tab, color },
        Request::TabClose(peer::TabTarget { tab }) => Change::TabClose { tab },
        Request::TabZoom(peer::TabZoom { tab, panes }) => Change::TabZoom { tab, panes },
        Request::TabUnzoom(peer::TabTarget { tab }) => Change::TabUnzoom { tab },
        Request::PaneFocus(peer::PaneFocus { pane }) => Change::PaneFocus { pane },
        Request::PaneMove(peer::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect,
            minimized,
        }) => Change::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect: rect.map(rect_from_wire),
            minimized,
        },
        Request::PaneSetRect(peer::PaneSetRect { pane, rect }) => {
            Change::PaneSetRect { pane, rect: rect.map_or_else(missing_rect, rect_from_wire) }
        }
    }
}

pub(crate) fn to_peer(change: &Change) -> peer::Change {
    use peer::Change as Request;
    match change.clone() {
        Change::WindowNew { tab, machine } => Request::WindowNew(peer::WindowNew { tab, machine }),
        Change::WindowClose { window } => Request::WindowClose(peer::WindowTarget { window }),
        Change::WindowFocus { window } => Request::WindowFocus(peer::WindowTarget { window }),
        Change::WindowSetFrame { window, frame, display } => {
            Request::WindowSetFrame(peer::WindowSetFrame {
                window,
                x_points: frame.x_points,
                y_points: frame.y_points,
                width_points: frame.width_points,
                height_points: frame.height_points,
                display,
            })
        }
        Change::TabNew { window, machine, run, directory, name, focus, pane } => {
            Request::TabNew(peer::TabNew { window, machine, run, directory, name, focus, pane })
        }
        Change::TabFocus { tab } => Request::TabFocus(peer::TabTarget { tab }),
        Change::TabReorder { tab, window, before, after, index } => {
            Request::TabReorder(peer::TabReorder { tab, window, before, after, index })
        }
        Change::TabRename { tab, name } => Request::TabRename(peer::TabRename { tab, name }),
        Change::TabColor { tab, color } => Request::TabColor(peer::TabColor { tab, color }),
        Change::TabClose { tab } => Request::TabClose(peer::TabTarget { tab }),
        Change::TabZoom { tab, panes } => Request::TabZoom(peer::TabZoom { tab, panes }),
        Change::TabUnzoom { tab } => Request::TabUnzoom(peer::TabTarget { tab }),
        Change::PaneFocus { pane } => Request::PaneFocus(peer::PaneFocus { pane }),
        Change::PaneMove { pane, tab, window, split, floating, scope, rect, minimized } => {
            Request::PaneMove(peer::PaneMove {
                pane,
                tab,
                window,
                split,
                floating,
                scope,
                rect: rect.map(rect_to_wire),
                minimized,
            })
        }
        Change::PaneSetRect { pane, rect } => {
            Request::PaneSetRect(peer::PaneSetRect { pane, rect: Some(rect_to_wire(rect)) })
        }
    }
}
