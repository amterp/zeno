use muster_api::workspace_request as api;
use muster_daemon_proto::workspace_verb as peer;
use muster_lua::workspace::Change;

pub(crate) fn from_api(request: api::change::Request) -> Change {
    use api::change::Request;
    match request {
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
        Request::PaneMove(api::PaneMove { pane, tab, window, split }) => {
            Change::PaneMove { pane, tab, window, split }
        }
    }
}

pub(crate) fn from_peer(request: peer::Change) -> Change {
    use peer::Change as Request;
    match request {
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
        Request::PaneMove(peer::PaneMove { pane, tab, window, split }) => {
            Change::PaneMove { pane, tab, window, split }
        }
    }
}

pub(crate) fn to_peer(change: &Change) -> peer::Change {
    use peer::Change as Request;
    match change.clone() {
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
        Change::PaneMove { pane, tab, window, split } => {
            Request::PaneMove(peer::PaneMove { pane, tab, window, split })
        }
    }
}
