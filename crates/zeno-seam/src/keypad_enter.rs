//! Whether the keypad's Enter is Return where it was pressed.

use std::sync::Arc;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::input::{Action, KeyEvent};
use zeno_core::mirror::PaneId;

use crate::proto::{self, Response, read_keypad_enter::Place, response};
use crate::session::{self, WindowId};

pub(crate) fn read(window: WindowId, ask: &proto::ReadKeypadEnter) -> Response {
    let key = match ask.key.as_ref().map(crate::convert::key) {
        Some(Ok(key)) => key,
        Some(Err(why)) => return Response::failure(why),
        None => return Response::failure("the keypad's key was missing"),
    };
    let is_return = stands_for_enter(window, &key, ask.place.as_ref());
    log::debug("input.keypad_enter", fields! { "is_return" => is_return });
    let read = proto::KeypadEnterRead { is_return };
    Response { payload: Some(response::Payload::KeypadEnterRead(read)) }
}

fn stands_for_enter(window: WindowId, key: &KeyEvent, place: Option<&Place>) -> bool {
    let bindings = session::startup::bindings();
    let in_pane = |pane: Option<Arc<session::AttachedPane>>| {
        key.stands_for_enter(&bindings, |_| false, pane.as_ref().map(|pane| &pane.input))
    };
    match place {
        Some(Place::Terminal(_)) => in_pane(session::keyboard_pane(window).ok().flatten()),
        Some(Place::QuickTerminal(presentation)) => {
            in_pane(session::quick_terminal::input_pane(*presentation))
        }
        Some(Place::Canvas(target)) => {
            let daemon = DaemonId::new(&target.daemon_id);
            let pane = PaneId::new(&target.pane_id);
            let is_url = session::canvas_navigation::require_url_canvas(&daemon, &pane).is_ok();
            let input = session::canvas_with_keyboard(window, &daemon, &pane)
                .filter(|_| !target.in_address_field);
            let read_here = |action: Action| is_url && action.in_url_canvas();
            key.stands_for_enter(&bindings, read_here, input.as_deref())
        }
        Some(Place::View(view)) => {
            let read_here =
                |action: Action| view.actions.iter().any(|name| name == action.as_str());
            key.stands_for_enter(&bindings, read_here, None)
        }
        None => key.stands_for_enter(&bindings, |_| false, None),
    }
}
