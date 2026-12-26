use zeno_api::workspace_request as api;
use zeno_api::workspace_snapshot as api_ws;
use zeno_daemon_proto::FloatingBounds;
use zeno_daemon_proto::workspace_verb as peer;
use zeno_lua::host::NewPlacement;
use zeno_lua::workspace::{Change, FontSize, Rect};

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

/// A size a request left out, which validation refuses.
fn missing_size() -> FontSize {
    FontSize::Step(String::new())
}

pub(crate) fn from_api(request: api::change::Request) -> Change {
    use api::change::Request;
    match request {
        Request::WindowNew(api::WindowNew { tab, machine }) => Change::WindowNew { tab, machine },
        Request::WindowClose(api::WindowTarget { window }) => Change::WindowClose { window },
        Request::WindowForget(api::WindowTarget { window }) => Change::WindowForget { window },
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
            frame: zeno_lua::workspace::Frame { x_points, y_points, width_points, height_points },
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
        Request::TabHide(api::TabTarget { tab }) => Change::TabHide { tab },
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
            onto,
            new_tab,
            name,
        }) => Change::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect: rect.map(rect_from_api),
            minimized,
            onto,
            new_tab,
            name,
        },
        Request::PaneSetRect(api::PaneSetRect { pane, rect }) => {
            Change::PaneSetRect { pane, rect: rect.map_or_else(missing_rect, rect_from_api) }
        }
        Request::PaneResize(api::PaneResize { pane, direction, by_fraction, equalize }) => {
            Change::PaneResize {
                pane,
                direction,
                by_fraction: by_fraction.map(f64::from),
                equalize,
            }
        }
        Request::PaneSetFontSize(api::PaneSetFontSize { pane, size }) => {
            let size = size.map_or_else(missing_size, |size| match size {
                api::pane_set_font_size::Size::OffsetPoints(offset) => {
                    FontSize::OffsetPoints(offset)
                }
                api::pane_set_font_size::Size::Step(step) => FontSize::Step(step),
            });
            Change::PaneSetFontSize { pane, size }
        }
        Request::MsgOpen(open) => msg_open_from_api(open),
        Request::MsgClose(api::MsgClose { group, pane }) => Change::MsgClose { group, pane },
    }
}

fn msg_open_from_api(open: api::MsgOpen) -> Change {
    Change::MsgOpen {
        group: open.group,
        hidden: open.hidden,
        placement: NewPlacement {
            tab: open.tab,
            window: open.window,
            split: open.split,
            floating: open.floating,
            scope: open.scope,
            rect: open.rect.map(rect_from_api),
            minimized: open.minimized,
            beside: None,
            ratio_percent: None,
        },
    }
}

pub(crate) fn from_peer(request: peer::Change) -> Change {
    use peer::Change as Request;
    match request {
        Request::WindowNew(peer::WindowNew { tab, machine }) => Change::WindowNew { tab, machine },
        Request::WindowClose(peer::WindowTarget { window }) => Change::WindowClose { window },
        Request::WindowForget(peer::WindowTarget { window }) => Change::WindowForget { window },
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
            frame: zeno_lua::workspace::Frame { x_points, y_points, width_points, height_points },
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
        Request::TabHide(peer::TabTarget { tab }) => Change::TabHide { tab },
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
            onto,
            new_tab,
            name,
        }) => Change::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect: rect.map(rect_from_wire),
            minimized,
            onto,
            new_tab,
            name,
        },
        Request::PaneSetRect(peer::PaneSetRect { pane, rect }) => {
            Change::PaneSetRect { pane, rect: rect.map_or_else(missing_rect, rect_from_wire) }
        }
        Request::PaneResize(peer::PaneResize { pane, direction, by_fraction, equalize }) => {
            Change::PaneResize {
                pane,
                direction,
                by_fraction: by_fraction.map(f64::from),
                equalize,
            }
        }
        Request::PaneSetFontSize(peer::PaneSetFontSize { pane, size }) => {
            let size = size.map_or_else(missing_size, |size| match size {
                peer::pane_set_font_size::Size::OffsetPoints(offset) => {
                    FontSize::OffsetPoints(offset)
                }
                peer::pane_set_font_size::Size::Step(step) => FontSize::Step(step),
            });
            Change::PaneSetFontSize { pane, size }
        }
        Request::MsgOpen(open) => msg_open_from_peer(open),
        Request::MsgClose(peer::MsgClose { group, pane }) => Change::MsgClose { group, pane },
        Request::WindowSetSidebar(peer::WindowSetSidebar { window, shown, width_points }) => {
            Change::WindowSetSidebar { window, shown, width_points }
        }
        // A change this daemon cannot read stays in the batch as an empty batch, which no batch
        // may hold, so the batch is refused whole rather than carried out without it.
        Request::Batch(peer::WorkspaceBatch { changes }) => Change::Batch {
            changes: changes
                .into_iter()
                .map(|verb| {
                    verb.change.map_or_else(|| Change::Batch { changes: Vec::new() }, from_peer)
                })
                .collect(),
        },
    }
}

fn msg_open_from_peer(open: peer::MsgOpen) -> Change {
    Change::MsgOpen {
        group: open.group,
        hidden: open.hidden,
        placement: NewPlacement {
            tab: open.tab,
            window: open.window,
            split: open.split,
            floating: open.floating,
            scope: open.scope,
            rect: open.rect.map(rect_from_wire),
            minimized: open.minimized,
            beside: None,
            ratio_percent: None,
        },
    }
}

pub(crate) fn to_peer(change: &Change) -> peer::Change {
    use peer::Change as Request;
    match change.clone() {
        Change::WindowNew { tab, machine } => Request::WindowNew(peer::WindowNew { tab, machine }),
        Change::WindowClose { window } => Request::WindowClose(peer::WindowTarget { window }),
        Change::WindowForget { window } => Request::WindowForget(peer::WindowTarget { window }),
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
        Change::TabHide { tab } => Request::TabHide(peer::TabTarget { tab }),
        Change::TabZoom { tab, panes } => Request::TabZoom(peer::TabZoom { tab, panes }),
        Change::TabUnzoom { tab } => Request::TabUnzoom(peer::TabTarget { tab }),
        Change::PaneFocus { pane } => Request::PaneFocus(peer::PaneFocus { pane }),
        Change::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect,
            minimized,
            onto,
            new_tab,
            name,
        } => Request::PaneMove(peer::PaneMove {
            pane,
            tab,
            window,
            split,
            floating,
            scope,
            rect: rect.map(rect_to_wire),
            minimized,
            onto,
            new_tab,
            name,
        }),
        #[expect(clippy::cast_possible_truncation, reason = "fractions are f32 on the wire")]
        Change::PaneResize { pane, direction, by_fraction, equalize } => {
            Request::PaneResize(peer::PaneResize {
                pane,
                direction,
                by_fraction: by_fraction.map(|by| by as f32),
                equalize,
            })
        }
        Change::PaneSetRect { pane, rect } => {
            Request::PaneSetRect(peer::PaneSetRect { pane, rect: Some(rect_to_wire(rect)) })
        }
        Change::PaneSetFontSize { pane, size } => {
            let size = match size {
                FontSize::OffsetPoints(offset) => {
                    peer::pane_set_font_size::Size::OffsetPoints(offset)
                }
                FontSize::Step(step) => peer::pane_set_font_size::Size::Step(step),
            };
            Request::PaneSetFontSize(peer::PaneSetFontSize { pane, size: Some(size) })
        }
        Change::MsgOpen { group, hidden, placement } => Request::MsgOpen(peer::MsgOpen {
            group,
            hidden,
            tab: placement.tab,
            window: placement.window,
            split: placement.split,
            floating: placement.floating,
            scope: placement.scope,
            rect: placement.rect.map(rect_to_wire),
            minimized: placement.minimized,
        }),
        Change::MsgClose { group, pane } => Request::MsgClose(peer::MsgClose { group, pane }),
        Change::WindowSetSidebar { window, shown, width_points } => {
            Request::WindowSetSidebar(peer::WindowSetSidebar { window, shown, width_points })
        }
        Change::Batch { changes } => Request::Batch(peer::WorkspaceBatch {
            changes: changes
                .iter()
                .map(|change| zeno_daemon_proto::WorkspaceVerb { change: Some(to_peer(change)) })
                .collect(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_and_a_sidebar_cross_a_link_unchanged() {
        let batch = Change::Batch {
            changes: vec![
                Change::TabZoom { tab: "one".into(), panes: vec!["a".into()] },
                Change::TabHide { tab: "two".into() },
                Change::PaneSetFontSize { pane: "a".into(), size: FontSize::OffsetPoints(-3) },
                Change::PaneSetFontSize { pane: "a".into(), size: FontSize::Step("reset".into()) },
                Change::WindowSetSidebar {
                    window: "window-1".into(),
                    shown: false,
                    width_points: Some(300.0),
                },
                Change::WindowSetSidebar {
                    window: "window-1".into(),
                    shown: true,
                    width_points: None,
                },
            ],
        };
        assert_eq!(from_peer(to_peer(&batch)), batch);
    }

    #[test]
    fn a_resize_and_a_placed_move_cross_a_link_unchanged() {
        let changes = [
            Change::PaneResize {
                pane: "a".into(),
                direction: Some("right".into()),
                by_fraction: Some(0.25),
                equalize: None,
            },
            Change::PaneResize {
                pane: "a".into(),
                direction: None,
                by_fraction: None,
                equalize: Some("row".into()),
            },
            Change::PaneMove {
                pane: "a".into(),
                tab: None,
                window: None,
                split: Some("left".into()),
                floating: None,
                scope: None,
                rect: None,
                minimized: None,
                onto: Some("b".into()),
                new_tab: false,
                name: None,
            },
            Change::PaneMove {
                pane: "a".into(),
                tab: None,
                window: None,
                split: None,
                floating: None,
                scope: None,
                rect: None,
                minimized: None,
                onto: None,
                new_tab: true,
                name: Some("notes".into()),
            },
        ];
        for change in changes {
            assert_eq!(from_peer(to_peer(&change)), change);
        }
    }

    #[test]
    fn a_conversation_crosses_a_link_unchanged() {
        let placement = NewPlacement {
            tab: Some("t1".into()),
            window: Some("window-1".into()),
            split: Some("down".into()),
            floating: Some(true),
            scope: Some("tab".into()),
            rect: Some(Rect {
                x_fraction: 0.25,
                y_fraction: 0.25,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
            minimized: Some(false),
            beside: None,
            ratio_percent: None,
        };
        for change in [
            Change::MsgOpen { group: "g".into(), hidden: true, placement },
            Change::MsgClose { group: Some("g".into()), pane: None },
            Change::MsgClose { group: None, pane: Some("p1".into()) },
        ] {
            assert_eq!(from_peer(to_peer(&change)), change);
        }
    }

    #[test]
    fn a_change_a_daemon_cannot_read_leaves_a_batch_it_refuses() {
        let unread = peer::Change::Batch(peer::WorkspaceBatch {
            changes: vec![zeno_daemon_proto::WorkspaceVerb { change: None }],
        });
        let Change::Batch { changes } = from_peer(unread) else { panic!("not a batch") };
        assert_eq!(changes, [Change::Batch { changes: Vec::new() }]);
    }
}
