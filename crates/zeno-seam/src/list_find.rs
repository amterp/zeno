//! What the find bar over a pane of rows asks: how many items of its list hold a text, and to go
//! to the next one. A long list takes a while to search, so an event answers.

use zeno_core::composition::DaemonId;
use zeno_core::mirror::backend::PaneId;

use crate::ffi;
use crate::proto::{self, Event, Response, event};
use crate::session::{self, WindowId};

pub(crate) fn find(window: WindowId, asked: proto::FindInList) -> Response {
    let window = session::window_name(window);
    let started = std::thread::Builder::new().name("find in list".into()).spawn(move || {
        let request_id = asked.request_id;
        let found = search(asked).unwrap_or_else(|error| proto::ListSearched {
            error,
            ..proto::ListSearched::default()
        });
        let searched = proto::ListSearched { request_id, ..found };
        ffi::emit(&Event::new(event::Payload::ListSearched(searched)).for_window(&window));
    });
    started.map_or_else(
        |error| Response::failure(format!("could not search the list: {error}")),
        |_| Response::ok(),
    )
}

fn search(asked: proto::FindInList) -> Result<proto::ListSearched, String> {
    let proto::FindInList { daemon_id, pane_id, text, forward, from, .. } = asked;
    let (daemon, pane) = (DaemonId::new(&daemon_id), PaneId::new(&pane_id));
    let found = session::find_in_list(&daemon, &pane, &text, forward, from)?;
    Ok(proto::ListSearched {
        has_list: found.list.is_some(),
        matching: found.matching,
        at: found.at,
        ..proto::ListSearched::default()
    })
}
