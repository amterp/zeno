//! Pane keyboard and image input, send/read/capture, canvas read/write, font sizing, plugin
//! actions, `muster open` URL context, and SSH port forwards.

use std::collections::BTreeSet;
use std::sync::Arc;

use muster_core::canvas::{self, CanvasDocument, CanvasRead};
use muster_core::composition::{DaemonId, FontSizeChange, PaneKey};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::input::{ImageInput, InputEvent, PaneInputSettings};
use muster_core::intent::{ActionCaller, BackendIntent, PluginActionStep, PluginAnswer, Refusal};
use muster_core::mirror::Health;
use muster_core::mirror::backend::PaneId;
use muster_core::pane_text::{PaneText, Scope};

use super::{
    AttachedPane, SESSION, SETTINGS, WindowId, channel, first_local_daemon, machine_links, publish,
    set_pane_input, submit_on,
};

/// The pane a window's keyboard feeds, if it has one.
pub(crate) fn keyboard_pane(window: WindowId) -> Result<Option<Arc<AttachedPane>>, String> {
    let session = poison::lock(&SESSION, "session");
    if let Some(pane) = session.keyboard_pane(window) {
        return Ok(Some(pane));
    }
    if let Some(key) = session.keyboard_key(window) {
        session.require_terminal(&key.daemon, &key.pane)?;
    }
    Ok(None)
}

pub(crate) fn require_terminal(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    poison::lock(&SESSION, "session").require_terminal(daemon, pane)
}

pub(crate) fn canvas_has_keyboard(window: WindowId, daemon: &DaemonId, pane: &PaneId) -> bool {
    let session = poison::lock(&SESSION, "session");
    let focused =
        session.keyboard_key(window).is_some_and(|key| &key.daemon == daemon && &key.pane == pane);
    focused
        && session.backends.get(daemon).is_some_and(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.pane(pane).is_some_and(|record| record.kind.canvas().is_some())
        })
}

pub(crate) struct ImageDestination {
    pub(crate) key: PaneKey,
    pub(crate) input: Arc<ImageInput>,
    pub(crate) socket: String,
    pub(crate) remote: bool,
    pub(crate) ready: bool,
    /// The run of the daemon that typing now goes to, while there is one.
    pub(crate) instance: Option<u64>,
}

pub(crate) fn image_destination(
    window: WindowId,
    named: Option<PaneKey>,
) -> Result<Option<ImageDestination>, String> {
    let session = poison::lock(&SESSION, "session");
    let Some(key) = named.or_else(|| session.keyboard_key(window)) else { return Ok(None) };
    session.require_terminal(&key.daemon, &key.pane)?;
    let Some(backend) = session.backends.get(&key.daemon) else { return Ok(None) };
    let mirror = poison::lock(&backend.mirror, "mirror");
    let Some(pane) = mirror.pane(&key.pane) else { return Ok(None) };
    let connection = backend.follower.connection();
    Ok(Some(ImageDestination {
        ready: pane.image_paste,
        key,
        input: backend.images.clone(),
        socket: backend.socket_path.clone(),
        remote: backend.remote_host.is_some(),
        instance: connection
            .control()
            .filter(|_| connection.input_ready())
            .map(|control| control.welcome().instance),
    }))
}

pub(crate) fn cancel_image(daemon: &DaemonId, pane: &PaneId) {
    let input = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.images.clone());
    if let Some(input) = input {
        input.forget(pane);
    }
}

pub(super) fn cancel_all_images(daemon: &DaemonId) {
    let input = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.images.clone());
    if let Some(input) = input {
        input.forget_all();
    }
}

/// A pane this window is drawing, by name: the one under the pointer, or the one a held paste
/// came from.
pub(crate) fn attached_pane(daemon: &DaemonId, pane: &PaneId) -> Option<Arc<AttachedPane>> {
    poison::lock(&SESSION, "session").panes.get(daemon)?.get(pane).map(Arc::clone)
}

/// Whether the config lets a program in a pane set the clipboard.
pub(super) fn clipboard_writes_allowed() -> bool {
    poison::lock(&SETTINGS, "daemon-settings")
        .as_ref()
        .is_none_or(|settings| settings.clipboard_write.allowed())
}

/// Target window and optional calling pane metadata for `muster open`.
#[derive(Debug, Clone)]
pub(crate) struct OpenUrlContext {
    pub window: String,
    pub daemon_id: String,
    pub pane_id: String,
    pub source: String,
}

/// Resolves an open window and the calling pane's human-readable label for `muster open`.
pub(crate) fn open_url_context(
    window: WindowId,
    from_pane: &str,
) -> Result<OpenUrlContext, String> {
    let session = poison::lock(&SESSION, "session");
    let target = if !session.windows[window].is_closed() {
        window
    } else if !session.windows[session.front].is_closed() {
        session.front
    } else {
        let Some(open) =
            session.windows.iter().find_map(|(id, state)| (!state.is_closed()).then_some(id))
        else {
            return Err("no Muster window is open to handle `muster open`".to_string());
        };
        open
    };
    let window_name = session.windows[target].name.to_string();
    let (daemon_id, pane_id, source) = if from_pane.is_empty() {
        (String::new(), String::new(), String::new())
    } else {
        let pane_key = PaneId::new(from_pane);
        match session.locate(&pane_key) {
            Some((daemon, _)) => {
                let remote = session.remote(&daemon);
                let label = session
                    .backends
                    .get(&daemon)
                    .and_then(|backend| {
                        let mirror = poison::lock(&backend.mirror, "mirror");
                        mirror.pane(&pane_key).map(|pane| {
                            pane.name
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .or_else(|| pane.callsign.as_deref().filter(|s| !s.is_empty()))
                                .unwrap_or(from_pane)
                                .to_string()
                        })
                    })
                    .unwrap_or_else(|| from_pane.to_string());
                let source = if remote { format!("{label}@{daemon}") } else { label };
                (daemon.to_string(), from_pane.to_string(), source)
            }
            // Never echo an unrecognized caller-supplied `MUSTER_PANE` string into the UI notice.
            None => (String::new(), String::new(), String::new()),
        }
    };
    Ok(OpenUrlContext { window: window_name, daemon_id, pane_id, source })
}

pub(crate) fn plugin_actions(window: WindowId) -> Vec<crate::proto::OmniBarPluginAction> {
    let session = poison::lock(&SESSION, "session");
    let mut actions = Vec::new();
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        actions.extend(mirror.plugin_actions().iter().map(|action| {
            crate::proto::OmniBarPluginAction {
                id: action.id.clone(),
                title: if action.title.is_empty() {
                    action.id.clone()
                } else {
                    action.title.clone()
                },
                daemon_id: daemon.id.to_string(),
                source_title: backend.remote_host.clone().unwrap_or_else(|| daemon.id.to_string()),
            }
        }));
    }
    actions
}

/// The unified action catalog for a window: built-in `core.<binding>` actions followed by every
/// attached daemon's Lua `<plugin>.<id>` actions.
pub(crate) fn catalog_actions(window: WindowId) -> Vec<crate::proto::CatalogAction> {
    use muster_core::input::Action;
    use muster_core::mirror::backend::PluginPaneUse;

    let mut actions: Vec<crate::proto::CatalogAction> = Action::catalog()
        .into_iter()
        .map(|action| crate::proto::CatalogAction {
            id: action.id,
            title: action.title,
            daemon_id: String::new(),
            source_title: "core".to_string(),
            takes_pane: action.takes_pane,
            needs_window: action.needs_window,
        })
        .collect();
    let session = poison::lock(&SESSION, "session");
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        let source_title = backend.remote_host.clone().unwrap_or_else(|| daemon.id.to_string());
        actions.extend(mirror.plugin_actions().iter().map(|action| {
            let listed = muster_core::input::CatalogAction::plugin(
                &action.id,
                &action.title,
                &daemon.id.to_string(),
                action.pane != PluginPaneUse::None,
                action.interactive,
            );
            crate::proto::CatalogAction {
                id: listed.id,
                title: listed.title,
                daemon_id: listed.daemon_id,
                source_title: source_title.clone(),
                takes_pane: listed.takes_pane,
                needs_window: listed.needs_window,
            }
        }));
    }
    actions
}

/// Runs a plugin's action for the person at `window`, or for a `program`, and says which daemon
/// ran it: the one that answers to what it asks.
pub(crate) fn run_plugin_action(
    window: WindowId,
    asked: &crate::proto::RunAction,
    program: bool,
    caller_pane: Option<&PaneId>,
) -> Result<(DaemonId, PluginActionStep), Refusal> {
    use muster_core::mirror::backend::PluginPaneUse;

    let keybinding = asked.daemon_id.is_empty();
    let selected = (!asked.pane.is_empty()).then(|| PaneId::new(&asked.pane));
    let fallback = if keybinding && selected.is_none() { first_local_daemon(window) } else { None };
    let (daemon, channel, pane) = {
        let session = poison::lock(&SESSION, "session");
        let daemon = if !keybinding {
            Some(DaemonId::new(&asked.daemon_id))
        } else if let Some(pane) = &selected {
            session.locate(pane).map(|(daemon, _)| daemon)
        } else {
            fallback
        };
        let Some(daemon) = daemon else {
            return Err(Refusal::Declined("no daemon holds the pane for this action".to_string()));
        };
        let Some(backend) = session.backends.get(&daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        let action = mirror.plugin_actions().iter().find(|action| action.id == asked.action);
        let Some(action) = action.filter(|_| mirror.health() == Health::Connected) else {
            return Err(Refusal::Declined(format!(
                "action {} is unavailable on {daemon}; `muster action list` lists available actions",
                asked.action
            )));
        };
        let pane = selected.clone().filter(|_| action.pane != PluginPaneUse::None);
        if action.pane == PluginPaneUse::Required && pane.is_none() {
            return Err(Refusal::Declined(format!(
                "action {} needs a focused pane on {daemon}",
                asked.action,
            )));
        }
        let channel = Arc::clone(&backend.channel);
        (daemon, channel, pane)
    };
    // For window invocations (keybinding or omni bar), the focused pane is the caller's, whether
    // or not the action acts on it. Over the command socket, the caller sits in `from_pane`.
    let caller_pane = if program { caller_pane } else { selected.as_ref() };
    let caller = match (program, keybinding) {
        (true, _) => ActionCaller::Program,
        (false, true) => ActionCaller::Key,
        (false, false) => ActionCaller::OmniBar,
    };
    let step = channel.run_plugin_action(
        &asked.action,
        &asked.args_json,
        pane.as_ref(),
        caller_pane,
        caller,
    )?;
    Ok((daemon, step))
}

/// Gives a plugin's action on `daemon` the person's answer to what it asked.
pub(crate) fn answer_plugin_prompt(
    daemon: &DaemonId,
    id: u64,
    answer: PluginAnswer,
) -> Result<PluginActionStep, Refusal> {
    let channel = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        Arc::clone(&backend.channel)
    };
    channel.answer_plugin_prompt(id, answer)
}

/// Types text into a pane by name, whether or not a region is showing it.
///
/// By the daemon's answered send, the step a send with no window and the API's `pane.send` type
/// by: refused, saying why, when the daemon could not queue it, and unanswered when the answer
/// was lost. The round trip is made with the session let go, as a read's is. A daemon older than
/// that send, or a pane whose typing waits behind an image being pasted, gets it on the input
/// connection instead, which answers nothing, so there a send nothing could type is lost without
/// a word.
pub(crate) fn send_to_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    text: String,
    keys: Vec<String>,
    enter: bool,
) -> Result<(), Refusal> {
    let (channel, input, answers_sends) = {
        let session = poison::lock(&SESSION, "session");
        let backend = session.backends.get(daemon).ok_or_else(|| {
            Refusal::Declined(format!(
                "this window is not following a daemon called {daemon}, so nothing was sent."
            ))
        })?;
        if poison::lock(&backend.mirror, "mirror").pane(pane).is_none() {
            return Err(Refusal::NotThere(format!(
                "{daemon} holds no pane called {pane}, so nothing was sent. Most likely it \
                 closed while this was in flight."
            )));
        }
        let speaks =
            backend.follower.connection().control().map(|control| control.welcome().protocol);
        let older_than = |since: u32, what: &str| {
            speaks.as_ref().and_then(|protocol| {
                muster_daemon_proto::version::too_old(
                    &format!("the daemon {daemon}"),
                    protocol.as_ref(),
                    since,
                    what,
                    "sent",
                )
            })
        };
        // An older daemon would ignore the keys and press the Return alone, which can take a
        // dialog's other answer. A window hands an older daemon over to this build's when it can,
        // so this is a daemon that refused the handover.
        if let Some((what, since)) = muster_daemon_proto::version::send_needs(!keys.is_empty())
            && let Some(refused) = older_than(since, what)
        {
            return Err(Refusal::Declined(refused));
        }
        // Typing held behind an image being pasted is queued and sent once the image lands, so a
        // send then joins the queue, unanswered, rather than overtaking the image.
        let answers_sends = speaks.is_some()
            && older_than(muster_daemon_proto::version::SENDS_ANSWERED, "answer a send").is_none()
            && !backend.images.holds(pane);
        (Arc::clone(&backend.channel), Arc::clone(&backend.input), answers_sends)
    };
    if answers_sends {
        return channel.send(pane, text, keys, enter);
    }
    input.send(pane, InputEvent::Send { text, keys, enter }).map_err(|not_sent| {
        Refusal::Declined(format!(
            "nothing was sent to {pane}: {not_sent}. The window reconnects to a daemon on its \
             own; `muster window` says whether {daemon} is connected, and sending again once it \
             is sends it once."
        ))
    })
}

pub(crate) fn canvas_opened_by(from: &str, daemon: &str) -> Result<PaneKey, String> {
    let session = poison::lock(&SESSION, "session");
    let mut candidates = Vec::new();
    for (id, backend) in &session.backends {
        if !daemon.is_empty() && id.as_str() != daemon {
            continue;
        }
        let mirror = poison::lock(&backend.mirror, "mirror");
        candidates.extend(mirror.panes().filter_map(|pane| {
            let canvas = pane.kind.canvas()?;
            let name = pane.callsign.as_deref().unwrap_or(pane.id.as_str()).to_string();
            Some((
                PaneKey::new(id, &pane.id),
                name,
                canvas.opened_by.as_ref().map(ToString::to_string),
            ))
        }));
    }
    canvas::opened_by(from, candidates)
}

pub(crate) fn read_canvas(daemon: &DaemonId, pane: &PaneId) -> Result<CanvasRead, Refusal> {
    channel(daemon).map_err(Refusal::Declined)?.read_canvas(pane)
}

pub(crate) fn write_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
    document: CanvasDocument,
) -> Result<u64, Refusal> {
    let channel = channel(daemon).map_err(Refusal::Declined)?;
    let written =
        submit_on(channel.as_ref(), &BackendIntent::WriteCanvas { pane: pane.clone(), document })?;
    written.canvas_revision.ok_or_else(|| Refusal::Unanswered {
        detail: "the backend acknowledged the canvas write without a revision".into(),
        made: None,
    })
}

/// Reads a pane back, and changes nothing.
///
/// A round trip at the moment somebody asks: a pane's output never enters the core, so there is
/// nothing held here to answer from. The
/// channel is taken and the lock dropped before the request goes, because a read is a round
/// trip and holding the session across one stalls every event arriving from every other
/// daemon.
pub(crate) fn read_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    scope: Scope,
) -> Result<PaneText, String> {
    let channel = channel(daemon)?;
    // Counted here as well, so `rows` is the count `docs/cli/agents.md` promises whatever a
    // backend handed back: one that cannot read from the end sends everything.
    let rows = match scope {
        Scope::Newest(rows) => rows,
        Scope::Turn => 0,
    };
    channel
        .read(pane, scope)
        .map(|read| read.tail(rows))
        .map_err(|refusal| format!("the daemon {daemon} would not read pane {pane}: {refusal}"))
}

/// A pane's screen as its daemon captured it, encoded, and changes nothing. A round trip at the
/// moment somebody asks, with the session let go before it, as [`read_pane`] is.
pub(crate) fn capture_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    base: Option<&str>,
) -> Result<Vec<u8>, String> {
    channel(daemon)?
        .capture(pane, base)
        .map_err(|refusal| format!("the daemon {daemon} would not capture pane {pane}: {refusal}"))
}

/// A port a pane listens on, as this machine reaches it.
pub(crate) struct PanePort {
    pub(crate) address: std::net::SocketAddr,
    /// The forward made for this ask, which is the asker's to remove if it goes unused.
    pub(crate) made: Option<String>,
    /// Whether `address` reaches the port from the pane that asked, or this machine when none
    /// did: a pane on an SSH machine cannot reach this machine's end of a forward.
    pub(crate) reachable_from_asker: bool,
}

/// Finds the port `pane` listens on and, for a pane on an SSH machine, forwards it here for as
/// long as the pane is open.
pub(crate) fn forward_pane_port(
    daemon: &DaemonId,
    pane: &PaneId,
    requested: Option<u32>,
    from: &str,
) -> Result<PanePort, String> {
    let (remote_socket, asker_remote) = {
        let state = poison::lock(&SESSION, "session");
        let asker_remote = !from.is_empty()
            && state.locate(&PaneId::new(from)).is_some_and(|(origin, _)| state.remote(&origin));
        if asker_remote && from != pane.as_str() {
            return Err("an SSH pane can open a port only from its own process tree".into());
        }
        let remote_socket = if state.remote(daemon) {
            Some(state.daemon_socket(daemon).ok_or("the pane's SSH link is no longer attached")?)
        } else {
            None
        };
        (remote_socket, asker_remote)
    };
    let ports = channel(daemon)?.listen_ports(pane).map_err(|why| why.to_string())?;
    let port = choose_forward_port(&ports, requested)?;
    let Some(socket) = remote_socket else {
        return Ok(PanePort { address: port, made: None, reachable_from_asker: !asker_remote });
    };
    let forward = machine_links::prepare_forward(daemon, pane, socket, port)?;
    Ok(PanePort {
        address: std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, forward.local_port)),
        made: forward.made,
        reachable_from_asker: !asker_remote,
    })
}

/// Removes a forward this window made for a pane's port and could not use.
pub(crate) fn remove_forward(id: &str) {
    if let Err(why) = machine_links::remove_forward(id.to_string()) {
        log::warn(
            "forward.release_failed",
            fields! {
                "forward" => id.to_string(),
                "why" => why,
                "impact" => "a forward made for a browser that could not be opened is still \
                             listening on this machine",
                "check" => "`muster forward list`, and `muster forward remove ID`",
            },
        );
    }
}

/// Lets go of the forwards opened for panes of `daemon` that have closed: `closed`, or with none
/// named, every one the daemon's mirror no longer holds. Only for a daemon on an SSH machine,
/// the only kind a forward is made for, and only from a mirror that holds all of its panes.
pub(super) fn release_closed_forwards(daemon: &DaemonId, closed: Option<&PaneId>) {
    let live: BTreeSet<PaneId> = {
        let state = poison::lock(&SESSION, "session");
        if !state.remote(daemon) {
            return;
        }
        let Some(backend) = state.backends.get(daemon) else { return };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if !mirror.is_complete() {
            return;
        }
        mirror.panes().map(|pane| pane.id.clone()).collect()
    };
    match closed {
        Some(closed) => {
            let closed = closed.clone();
            machine_links::release_forwards(daemon, move |pane| *pane == closed);
        }
        None => machine_links::release_forwards(daemon, move |pane| !live.contains(pane)),
    }
}

fn choose_forward_port(
    ports: &[std::net::SocketAddr],
    requested: Option<u32>,
) -> Result<std::net::SocketAddr, String> {
    if let Some(requested) = requested {
        return ports
            .iter()
            .copied()
            .find(|address| u32::from(address.port()) == requested)
            .ok_or_else(|| format!("this pane is not listening on port {requested}"));
    }
    match ports {
        [port] => Ok(*port),
        [] => Err("this pane has no TCP listener on loopback".into()),
        _ => Err(format!(
            "this pane listens on ports {}. Choose one with --port.",
            ports.iter().map(|address| address.port().to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// What the prompt of a pane's agent holds, as its daemon reads it: nothing when it is empty,
/// cannot be read, or the daemon cannot be asked, since this only ever holds a send back.
pub(crate) fn prompt_of(daemon: &DaemonId, pane: &PaneId) -> Option<String> {
    channel(daemon).ok()?.prompt(pane).ok().flatten()
}

/// Points every attached pane at typing settings that have just been read again.
///
/// Every pane or none, which is the whole reason this exists rather than only setting the
/// static: a reload that reached the static alone would take effect on panes opened afterwards
/// and leave the rest as they were, so what `option_as_alt` meant would depend on when each
/// pane happened to be opened.
///
pub(crate) fn reset_pane_input(settings: &PaneInputSettings) {
    set_pane_input(settings.clone());

    let panes: Vec<Arc<AttachedPane>> = {
        let session = poison::lock(&SESSION, "session");
        session.panes.values().flat_map(|panes| panes.values().map(Arc::clone)).collect()
    };
    for held in &panes {
        held.input.resettle(settings);
    }
    log::info("config.reload.typing", fields! { "panes" => panes.len().to_string() });
}

/// One press of a font-size chord, on the pane the keyboard is on.
///
/// The offset is saturated by the setter rather than refused there. Somebody holding the key
/// down is asking to keep going, and the honest answer at the end of the range is text that
/// stops growing - not a refusal for a keystroke they cannot see the result of anyway.
///
/// Nothing is announced on its own. The size rides on the pane in the view, so the publish
/// below is what tells the shell - and it is the same publish that would have told it about
/// the pane appearing in the first place.
pub(crate) fn adjust_font_size(window: WindowId, change: FontSizeChange) -> Result<(), String> {
    let (pane, offset) = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(region) = session.windows[window].composition.focused_region() else {
            return Err(no_pane_to_size());
        };
        let Some(pane) = region.pane.clone() else { return Err(no_pane_to_size()) };
        let pane = PaneKey::new(&region.daemon, &pane);
        let offset = session.font_sizes.adjust(&pane, change);
        (pane, offset)
    };
    log::info(
        "pane.font_size",
        fields! { "pane" => pane.to_string(), "offset" => offset.to_string() },
    );
    publish("font_size");
    Ok(())
}

fn no_pane_to_size() -> String {
    "no pane has this window's keyboard, so there was no text to size. Text size is per pane \
     now, and this chord means the pane in front of you - the attach failed earlier, or the \
     pane it succeeded on exited."
        .to_string()
}
