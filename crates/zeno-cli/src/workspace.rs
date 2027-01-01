use std::collections::BTreeMap;
use std::io;
use std::os::unix::net::UnixStream;

use zeno_api::{self as api, connection, workspace_request as wire};
use zeno_core::pane_address::{self, Address, Candidate};
use zeno_proto::{Request, Response, request::Payload, response};

use crate::{Trouble, daemon, events, windowless};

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
        // An open window is asked itself, since going to a hidden pane brings it back there.
        Payload::FocusPane(focus)
            if headless && focus.daemon_id.is_empty() && !focus.pane_id.is_empty() =>
        {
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
                    floating: None,
                    scope: None,
                    rect: None,
                    minimized: None,
                    ..Default::default()
                }),
            )
        }
        Payload::SetFloatingPane(set) if headless && !set.pane_id.is_empty() => {
            return floating_verb(set, window);
        }
        _ => return None,
    })
}

/// Answers `request` from the daemon that keeps the workspace, or `None` when that is not where
/// it is answered. `fallback` says another door can answer it, so a daemon that cannot be asked
/// is passed over rather than reported.
pub(crate) fn answer(
    environment: &BTreeMap<String, String>,
    request: &Request,
    headless: bool,
    fallback: bool,
) -> Option<Result<Response, Trouble>> {
    if headless
        && let Some(Payload::SetFloatingPane(set)) = &request.payload
        && let Some(answer) = restack_window_float(environment, set)
    {
        return Some(answer);
    }
    let (name, verb) = verb(request, headless)?;
    ask(environment, name, verb, &request.window, fallback)
}

/// Floats, raises or lowers a pane that already floats over a window, as that window would. `None`
/// for any other pane and any other change, which `floating_verb` has a verb for.
fn restack_window_float(
    environment: &BTreeMap<String, String>,
    set: &zeno_proto::SetFloatingPane,
) -> Option<Result<Response, Trouble>> {
    use zeno_proto::set_floating_pane::Change;
    let position = match set.change.as_ref()? {
        Change::Float(_) => None,
        Change::StackPosition(position) => Some(*position),
        _ => return None,
    };
    let socket = daemon::socket_or_refusal(environment).ok()?;
    let (mut stream, _) = events::connect(&socket).ok()?;
    let known = panes(&mut stream).ok()?;
    let pane = pane_id(&known, &set.pane_id).ok()?;
    let already = || Err(Trouble::Refused(windowless::FLOATS_OVER_ITS_WINDOW.into()));
    let Ok(workspace) = snapshot(&mut stream) else {
        // Another machine's daemon keeps the windows, and this one says only that its pane floats
        // over one.
        let floats = position.is_none() && windowless::floats_over_a_window(&socket, &pane).ok()?;
        return floats.then(already);
    };
    let mut floats = workspace.windows.iter().flat_map(|window| &window.floating);
    let float = floats.find(|float| float.pane_id == pane)?;
    Some(match position {
        None => already(),
        Some(position) => windowless::restack(&socket, &float.daemon, &pane, position),
    })
}

fn floating_verb(
    set: &zeno_proto::SetFloatingPane,
    window: Option<String>,
) -> Option<(&'static str, Verb)> {
    use zeno_proto::set_floating_pane::Change;
    let pane_move = |window, floating, minimized| {
        (
            "pane.move",
            Verb::PaneMove(wire::PaneMove {
                pane: set.pane_id.clone(),
                tab: None,
                window,
                split: None,
                floating,
                scope: None,
                rect: None,
                minimized,
                ..Default::default()
            }),
        )
    };
    Some(match set.change.as_ref()? {
        Change::Float(_) => pane_move(window, Some(true), None),
        Change::Tile(_) => pane_move(None, Some(false), None),
        Change::Minimized(minimized) => pane_move(None, None, Some(*minimized)),
        Change::Bounds(bounds) => (
            "pane.set_rect",
            Verb::PaneSetRect(wire::PaneSetRect {
                pane: set.pane_id.clone(),
                rect: Some(api::workspace_snapshot::Bounds {
                    x_fraction: bounds.x_fraction,
                    y_fraction: bounds.y_fraction,
                    width_fraction: bounds.width_fraction,
                    height_fraction: bounds.height_fraction,
                }),
            }),
        ),
        Change::StackPosition(_) => return None,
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
    let result = (|| {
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
                        payload: Some(response::Payload::Made(zeno_proto::Made {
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
    })();
    if fallback
        && matches!(&result, Err(Trouble::Refused(why)) if why.contains("keeps no workspace"))
    {
        return None;
    }
    Some(result)
}

pub(crate) fn new_pane(
    environment: &BTreeMap<String, String>,
    mut request: api::NewPane,
    focus: bool,
    from_pane: Option<&str>,
    explicit_pane: bool,
) -> Result<Response, Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let (mut stream, welcome) = events::connect(&socket)?;
    if let Some(reference) = from_pane {
        let mut refused = None;
        // First, since the daemon takes the machine of the pane `reference` for one that the
        // caller chose.
        if request.machine.is_empty()
            && let Some(r#type) = &request.r#type
        {
            match windowless::type_opens_on(&socket, r#type, &request.args_json) {
                Ok(Some(opens_on)) => request.machine = opens_on.daemon,
                Ok(None) => {}
                Err(Trouble::Refused(why)) => refused = Some(why),
                Err(trouble) => return Err(trouble),
            }
        }
        resolve_new_pane_context(&mut stream, &mut request, reference, explicit_pane)?;
        // The machine of the pane `reference` can have a type that this one lacks, and says so
        // itself when it has not.
        let here = welcome.machine.and_then(|machine| machine.source).map(|source| source.daemon);
        let is_here = request.machine.is_empty() || Some(&request.machine) == here.as_ref();
        if let Some(why) = refused.filter(|_| is_here) {
            return Err(Trouble::Refused(why));
        }
    }
    if request.operation.is_empty() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        request.operation = format!("cli-{}-{now}", std::process::id());
    }
    let asked = api::request::Request::Pane(api::PaneRequest {
        request: Some(api::pane_request::Request::New(request)),
    });
    let reply = exchange(&mut stream, "workspace-new-pane", asked, true)?;
    match reply.outcome() {
        api::Outcome::Done | api::Outcome::AlreadySo => {
            let Some(api::answer::Detail::Made(made)) = reply.detail else {
                return Err(Trouble::Unanswered("the daemon did not name the new pane".into()));
            };
            if focus {
                let focus_req = api::request::Request::Workspace(api::WorkspaceRequest {
                    request: Some(wire::Request::Change(wire::Change {
                        guards: None,
                        request: Some(Verb::PaneFocus(wire::PaneFocus { pane: made.pane.clone() })),
                    })),
                });
                let focused = exchange(&mut stream, "workspace-focus-new", focus_req, true)?;
                if !matches!(focused.outcome(), api::Outcome::Done | api::Outcome::AlreadySo) {
                    return Err(Trouble::Refused(focused.reason));
                }
            }
            Ok(Response {
                payload: Some(response::Payload::Made(zeno_proto::Made {
                    pane_id: made.pane,
                    callsign: made.callsign,
                    note: String::new(),
                })),
            })
        }
        api::Outcome::Unknown => Err(Trouble::Unanswered(reply.reason)),
        _ => Err(Trouble::Refused(reply.reason)),
    }
}

/// Starts the type of the pane `reference` names again, on whichever machine runs the pane.
pub(crate) fn restart_type(
    environment: &BTreeMap<String, String>,
    reference: &str,
    start_over: bool,
) -> Result<Response, Trouble> {
    if reference.is_empty() {
        return Err(Trouble::Refused("name the pane whose type to restart".into()));
    }
    let (mut stream, welcome) =
        daemon::socket_or_refusal(environment).and_then(|socket| events::connect(&socket))?;
    let serves = welcome.machine.and_then(|machine| machine.features).is_some_and(|features| {
        features.requests.iter().any(|request| request == "pane.restart_type")
    });
    if !serves {
        return Err(Trouble::Refused("this daemon cannot restart a pane's type".into()));
    }
    let pane = pane_id(&panes(&mut stream)?, reference)?;
    let restart = api::RestartType { pane, start_over, guards: None };
    let request = api::request::Request::Pane(api::PaneRequest {
        request: Some(api::pane_request::Request::RestartType(restart)),
    });
    let reply = exchange(&mut stream, "pane-restart-type", request, true)?;
    match reply.outcome() {
        api::Outcome::Done | api::Outcome::AlreadySo => Ok(Response::ok()),
        api::Outcome::Unknown => Err(Trouble::Unanswered(reply.reason)),
        _ => Err(Trouble::Refused(reply.reason)),
    }
}

/// Fills in what `request` takes from the pane it is made from: its machine, its directory, and
/// its place, which the daemon works out from the pane's id.
fn resolve_new_pane_context(
    stream: &mut UnixStream,
    request: &mut api::NewPane,
    reference: &str,
    explicit_pane: bool,
) -> Result<(), Trouble> {
    let snapshot = panes(stream)?;
    let source = pane_id(&snapshot, reference).and_then(|id| {
        let held = snapshot.panes.iter().find(|pane| pane.pane == id);
        held.ok_or_else(|| Trouble::Refused(format!("no pane called {reference}")))
    });
    let pane = match source {
        Ok(pane) => pane,
        Err(why) if explicit_pane => return Err(why),
        Err(_) => return Ok(()),
    };
    if request.machine.is_empty()
        && let Some(source) = &pane.source
    {
        request.machine.clone_from(&source.daemon);
    }
    // For a pane of a type the daemon works it out, since a type may run no program and so take no
    // directory.
    if request.r#type.is_none()
        && request.directory.is_empty()
        && std::path::Path::new(&pane.directory).is_absolute()
    {
        request.directory.clone_from(&pane.directory);
    }
    if request.tab.is_none() && request.window.is_none() {
        request.tab = Some(pane.pane.clone());
    }
    Ok(())
}

/// The panes this machine's daemon knows of, with the machines that hold them.
pub(crate) fn panes(stream: &mut UnixStream) -> Result<api::Snapshot, Trouble> {
    let asked = api::request::Request::Api(api::ApiRequest {
        request: Some(api::api_request::Request::Subscribe(api::Subscribe {
            topics: vec![api::Topic::Panes.into(), api::Topic::Machines.into()],
        })),
    });
    let got = exchange(stream, "workspace-panes", asked, false)?;
    let Some(api::answer::Detail::Snapshot(snapshot)) = got.detail else {
        return Err(Trouble::Refused(got.reason));
    };
    Ok(snapshot)
}

/// The id of the pane `reference` names, or `reference` itself when it names none of them.
pub(crate) fn pane_id(snapshot: &api::Snapshot, reference: &str) -> Result<String, Trouble> {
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
        Address::Pane(id) => Ok(id),
        Address::AsTyped => Ok(reference.to_string()),
        Address::Ambiguous(why) | Address::Renamed(why) => Err(Trouble::Refused(why)),
    }
}

fn named_window(name: String) -> Response {
    Response {
        payload: Some(response::Payload::Window(zeno_proto::Window { name, ..Default::default() })),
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
        Verb::PaneSetRect(set) => Some(&mut set.pane),
        _ => None,
    };
    if let Some(reference) = reference {
        *reference = pane_id(&panes(stream)?, reference)?;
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

pub(crate) fn exchange(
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
                    Trouble::Unanswered(format!("the daemon did not answer: {why}"))
                } else {
                    Trouble::Unreachable(format!("the daemon did not answer: {why}"))
                });
            }
        }
    }
}
