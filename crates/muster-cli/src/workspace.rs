use std::collections::BTreeMap;
use std::io;
use std::os::unix::net::UnixStream;

use muster_api::{self as api, connection, workspace_request as wire};
use muster_core::pane_address::{self, Address, Candidate};
use muster_proto::{Request, Response, request::Payload, response};

use crate::{Trouble, daemon, events};

type Verb = wire::change::Request;

fn nonempty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

pub(crate) fn verb(request: &Request, headless: bool) -> Option<(&'static str, Verb)> {
    let window = nonempty(&request.window);
    Some(match request.payload.as_ref()? {
        Payload::CreateTab(create) if !create.hidden && (headless || window.is_some()) => (
            "tab.new",
            Verb::TabNew(wire::TabNew {
                window,
                machine: nonempty(&create.daemon_id),
                pane: nonempty(&create.pane_id),
                directory: nonempty(&create.cwd),
                run: nonempty(&create.run),
                name: nonempty(&create.name),
                focus: create.take_focus,
            }),
        ),
        Payload::FocusTab(focus) if !focus.tab_id.is_empty() && focus.daemon_id.is_empty() => {
            ("tab.focus", Verb::TabFocus(wire::TabTarget { tab: focus.tab_id.clone() }))
        }
        Payload::CloseTab(close)
            if close.daemon_id.is_empty() && (headless || !close.tab_id.is_empty()) =>
        {
            ("tab.close", Verb::TabClose(wire::TabTarget { tab: close.tab_id.clone() }))
        }
        Payload::RenameTab(rename)
            if rename.daemon_id.is_empty() && (headless || !rename.tab_id.is_empty()) =>
        {
            (
                "tab.rename",
                Verb::TabRename(wire::TabRename {
                    tab: rename.tab_id.clone(),
                    name: nonempty(&rename.name),
                }),
            )
        }
        Payload::SetTabColor(color)
            if color.daemon_id.is_empty() && (headless || !color.tab_id.is_empty()) =>
        {
            (
                "tab.color",
                Verb::TabColor(wire::TabColor {
                    tab: color.tab_id.clone(),
                    color: nonempty(&color.color),
                }),
            )
        }
        Payload::MoveTab(moved) if !moved.window.is_empty() => (
            "tab.reorder",
            Verb::TabReorder(wire::TabReorder {
                tab: moved.tab_id.clone(),
                window: nonempty(&moved.window),
                before: nonempty(&moved.before),
                after: nonempty(&moved.after),
                index: None,
            }),
        ),
        Payload::FocusPane(focus) if focus.daemon_id.is_empty() && !focus.pane_id.is_empty() => {
            ("pane.focus", Verb::PaneFocus(wire::PaneFocus { pane: focus.pane_id.clone() }))
        }
        Payload::ArrangePane(moved)
            if !moved.pane_id.is_empty()
                && !moved.tab_id.is_empty()
                && moved.daemon_id.is_empty() =>
        {
            (
                "pane.move",
                Verb::PaneMove(wire::PaneMove {
                    pane: moved.pane_id.clone(),
                    tab: Some(moved.tab_id.clone()),
                    window,
                    split: None,
                }),
            )
        }
        _ => return None,
    })
}

pub(crate) fn ask(
    environment: &BTreeMap<String, String>,
    name: &str,
    mut verb: Verb,
    window: &str,
    fallback: bool,
) -> Option<Result<Response, Trouble>> {
    let (mut stream, welcome) =
        match daemon::socket_or_refusal(environment).and_then(|socket| events::connect(&socket)) {
            Ok(connected) => connected,
            Err(_) if fallback => return None,
            Err(error) => return Some(Err(error)),
        };
    let supported = welcome.machine.and_then(|machine| machine.features).is_some_and(|features| {
        features.requests.iter().any(|request| request == "workspace.change")
    });
    if !supported {
        return if fallback {
            None
        } else {
            Some(Err(Trouble::Refused(format!("this daemon does not offer {name}"))))
        };
    }
    Some((|| {
        resolve(&mut stream, &mut verb, window)?;
        let closing = match &verb {
            Verb::WindowClose(close) => Some(close.window.clone()),
            _ => None,
        };
        let change = wire::Change { request: Some(verb), guards: None };
        let request = api::request::Request::Workspace(api::WorkspaceRequest {
            request: Some(wire::Request::Change(change)),
        });
        let reply = exchange(&mut stream, "workspace-change", request, true)?;
        match reply.outcome() {
            api::Outcome::Done | api::Outcome::AlreadySo => {
                if let Some(api::answer::Detail::MadeTab(made)) = reply.detail {
                    Ok(Response {
                        payload: Some(response::Payload::Made(muster_proto::Made {
                            pane_id: made.pane,
                            callsign: made.callsign,
                            note: String::new(),
                        })),
                    })
                } else if let Some(api::answer::Detail::MadeWindow(made)) = reply.detail {
                    Ok(named_window(made.window))
                } else {
                    Ok(closing.map_or_else(Response::ok, named_window))
                }
            }
            api::Outcome::Unknown => Err(Trouble::Unanswered(reply.reason)),
            _ => Err(Trouble::Refused(reply.reason)),
        }
    })())
}

fn named_window(name: String) -> Response {
    Response {
        payload: Some(response::Payload::Window(muster_proto::Window {
            name,
            ..Default::default()
        })),
    }
}

fn resolve(stream: &mut UnixStream, verb: &mut Verb, window: &str) -> Result<(), Trouble> {
    if let Verb::WindowClose(close) = verb
        && close.window.is_empty()
    {
        close.window = snapshot(stream)?.focused_window.ok_or_else(|| {
            Trouble::Refused("no window is focused. Name a window explicitly".into())
        })?;
    }
    let target = match verb {
        Verb::TabClose(tab) => Some(&mut tab.tab),
        Verb::TabRename(tab) => Some(&mut tab.tab),
        Verb::TabColor(tab) => Some(&mut tab.tab),
        Verb::TabReorder(tab) => Some(&mut tab.tab),
        _ => None,
    };
    if let Some(tab) = target.filter(|tab| tab.is_empty()) {
        *tab = active_tab(stream, window)?;
    }

    let reference = match verb {
        Verb::TabNew(create) => create.pane.as_mut(),
        Verb::PaneFocus(focus) => Some(&mut focus.pane),
        Verb::PaneMove(moved) => Some(&mut moved.pane),
        _ => None,
    };
    if let Some(reference) = reference {
        let asked = api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Subscribe(api::Subscribe {
                topics: vec![api::Topic::Panes.into(), api::Topic::Machines.into()],
            })),
        });
        let got = exchange(stream, "workspace-pane", asked, false)?;
        let Some(api::answer::Detail::Snapshot(snapshot)) = got.detail else {
            return Err(Trouble::Refused(got.reason));
        };
        let candidates: Vec<_> = snapshot
            .panes
            .iter()
            .map(|pane| {
                let source = pane.source.as_ref();
                let machine =
                    snapshot.machines.iter().find(|machine| machine.source.as_ref() == source);
                Candidate {
                    pane: &pane.pane,
                    name: pane.name.as_deref(),
                    callsign: pane.callsign.as_deref(),
                    machine: machine.map_or("", |machine| machine.name.as_str()),
                    former: &[],
                }
            })
            .collect();
        match pane_address::resolve(reference, &candidates) {
            Address::Pane(id) => *reference = id,
            Address::AsTyped => {}
            Address::Ambiguous(why) | Address::Renamed(why) => return Err(Trouble::Refused(why)),
        }
    }
    Ok(())
}

fn snapshot(stream: &mut UnixStream) -> Result<api::WorkspaceSnapshot, Trouble> {
    let asked = api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(wire::Request::Get(wire::Get {})),
    });
    let got = exchange(stream, "workspace-read", asked, false)?;
    let Some(api::answer::Detail::Workspace(snapshot)) = got.detail else {
        return Err(Trouble::Refused(got.reason));
    };
    Ok(snapshot)
}

fn active_tab(stream: &mut UnixStream, window: &str) -> Result<String, Trouble> {
    let snapshot = snapshot(stream).map_err(|error| {
        Trouble::Refused(format!("name the tab explicitly. {}", error.detail()))
    })?;
    let window = if window.is_empty() {
        snapshot.focused_window.as_deref().unwrap_or_default()
    } else {
        window
    };
    snapshot
        .windows
        .into_iter()
        .find(|record| record.window_id == window)
        .and_then(|record| record.active_tab)
        .ok_or_else(|| Trouble::Refused("no tab is selected. Name one explicitly".into()))
}

fn exchange(
    stream: &mut UnixStream,
    correlation: &str,
    request: api::request::Request,
    writes: bool,
) -> Result<api::Answer, Trouble> {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(65);
    let _ = stream.set_read_timeout(Some(WAIT));
    connection::send(
        stream,
        &api::Request { correlation: correlation.to_string(), request: Some(request) },
    )
    .map_err(|why| Trouble::Unreachable(why.to_string()))?;
    loop {
        match connection::receive::<api::DaemonMessage>(stream) {
            Ok(Some(message)) => {
                if let Some(api::daemon_message::Message::Answer(answer)) = message.message
                    && answer.correlation == correlation
                {
                    return Ok(answer);
                }
            }
            other => {
                let why = other.err().unwrap_or_else(|| io::ErrorKind::UnexpectedEof.to_string());
                return Err(if writes {
                    Trouble::Unanswered(format!(
                        "the daemon did not answer the workspace verb: {why}"
                    ))
                } else {
                    Trouble::Unreachable(format!(
                        "the daemon did not answer the workspace read: {why}"
                    ))
                });
            }
        }
    }
}
