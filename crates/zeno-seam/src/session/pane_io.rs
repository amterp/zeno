//! Pane keyboard and image input, send/read/capture, canvas read/write, font sizing, plugin
//! actions, `zeno open` URL context, and SSH port forwards.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, mpsc};

use zeno_core::canvas::{self, CanvasDocument, CanvasInfo, CanvasKind, CanvasRead};
use zeno_core::composition::{DaemonId, FontSizeChange, PaneKey};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::file_ref::FileRef;
use zeno_core::input::{ImageInput, InputEvent, InputSink, NotSent, PaneInput, PaneInputSettings};
use zeno_core::intent::{
    ActionCaller, BackendIntent, ListFound, PluginActionStep, PluginAnswer, Refusal,
};
use zeno_core::mirror::backend::{PaneId, PluginAction, PluginPaneUse, TabId};
use zeno_core::mirror::{Health, Mirror};
use zeno_core::open_url::LoopbackHost;
use zeno_core::pane_filter::PaneFilter;
use zeno_core::pane_text::{MIN_CANONICAL_LINE_BYTES, PaneText, Scope};
use zeno_core::plugin_action::{
    ActionMenu, ActionMenuContext, ActionRun, ActionRunOn, ActionTab, ActionWindow,
    MOST_SELECTION_BYTES,
};
use zeno_daemon_client::control::{Control, Pending};
use zeno_daemon_client::follow::Connection;
use zeno_daemon_proto::window_answered::Refusal as ProgramRefusal;

use crate::ffi;
use crate::proto::{
    CanvasChanged, ContextMenuAction, ContextMenuKind, Event, ReadContextMenuActions, RunAction,
    event,
};

use super::machine_links::ForwardUse;
use super::{
    AttachedPane, SESSION, SETTINGS, Session, WindowId, canvas_navigation, channel,
    first_local_daemon, machine_links, publish, set_pane_input, submit_on, workspace_sync,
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

pub(crate) fn require_state(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    poison::lock(&SESSION, "session").require_state(daemon, pane)
}

pub(crate) fn require_grid(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    poison::lock(&SESSION, "session").require_grid(daemon, pane)
}

/// Refuses a pane that shows no links of its own to open: anything but a terminal or a canvas.
pub(crate) fn require_links(daemon: &DaemonId, pane: &PaneId) -> Result<(), String> {
    let session = poison::lock(&SESSION, "session");
    let is_canvas = session.backends.get(daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).is_some_and(|record| record.kind.canvas().is_some())
    });
    if is_canvas { Ok(()) } else { session.require_terminal(daemon, pane) }
}

/// Where the keys of a canvas go before its page, while the canvas has the keyboard.
pub(crate) fn canvas_with_keyboard(
    window: WindowId,
    daemon: &DaemonId,
    pane: &PaneId,
) -> Option<Arc<PaneInput>> {
    let mut session = poison::lock(&SESSION, "session");
    let focused =
        session.keyboard_key(window).is_some_and(|key| &key.daemon == daemon && &key.pane == pane);
    focused.then(|| session.canvas_input(daemon, pane)).flatten()
}

pub(crate) struct ImageDestination {
    pub(crate) key: PaneKey,
    pub(crate) input: Arc<ImageInput>,
    pub(crate) socket: String,
    pub(crate) remote: bool,
    pub(crate) ready: bool,
    /// The run of the daemon that typing now goes to, while there is one.
    pub(crate) instance: Option<u64>,
    /// The close the pane was last reopened after, which tells it from the pane that closed.
    pub(crate) reopened_after: Option<u64>,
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
        reopened_after: pane.episodes.reopened_after,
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

/// Whether this window's record of `daemon` holds `pane` open, reopened after close
/// `reopened_after`, or never reopened when that is `None`.
pub(crate) fn is_open_as(daemon: &DaemonId, pane: &PaneId, reopened_after: Option<u64>) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.get(daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(pane).is_some_and(|pane| pane.episodes.reopened_after == reopened_after)
    })
}

pub(crate) fn image_held(daemon: &DaemonId, pane: &PaneId) -> bool {
    poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .is_some_and(|backend| backend.images.holds(pane))
}

pub(crate) fn image_queued_inputs(daemon: &DaemonId, pane: &PaneId) -> usize {
    poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map_or(0, |backend| backend.images.queued_inputs(pane))
}

/// Cancels the uploads into panes of `daemon` that have closed, reopened in their place or not.
pub(super) fn cancel_closed_images(daemon: &DaemonId) {
    let input = poison::lock(&SESSION, "session")
        .backends
        .get(daemon)
        .map(|backend| backend.images.clone());
    if let Some(input) = input {
        input.forget_closed();
    }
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

/// The window that opens a URL for a program, and who asked: a pane, or with no pane a plugin or
/// an API client of a daemon.
#[derive(Debug, Clone)]
pub(crate) struct OpenUrlContext {
    pub window: String,
    pub daemon_id: String,
    pub pane_id: String,
    pub source: String,
    /// Whose opens count together toward the rate limit.
    pub rate_key: String,
    /// The SSH machine a loopback URL is on, and the pane a forward to it closes with.
    pub remote: Option<(DaemonId, Option<PaneId>)>,
}

/// The name of `window`, or of another open one when it has closed.
fn open_window_name(session: &Session, window: WindowId) -> Option<String> {
    let open = |id: WindowId| !session.windows[id].is_closed();
    let target = [window, session.front]
        .into_iter()
        .find(|id| open(*id))
        .or_else(|| session.windows.iter().map(|(id, _)| id).find(|id| open(*id)))?;
    Some(session.windows[target].name.to_string())
}

/// The context of a URL `asker`, a plugin or an API client of `daemon`, wants opened.
///
/// Refused once the daemon has detached: nothing says then which machine a `localhost` URL is
/// about, and opening it here could hand it to a server on this one.
pub(crate) fn program_url_context(
    daemon: &DaemonId,
    asker: &str,
) -> Result<OpenUrlContext, (ProgramRefusal, String)> {
    let session = poison::lock(&SESSION, "session");
    if !session.backends.contains_key(daemon) {
        let reason = format!("{daemon} detached before the URL was opened; nothing was done");
        return Err((ProgramRefusal::Unspecified, reason));
    }
    let window = open_window_name(&session, session.front).ok_or_else(|| {
        let reason = "this Zeno has no window open; nothing was done".to_string();
        (ProgramRefusal::NeedsWindow, reason)
    })?;
    let remote = session.remote(daemon);
    let label = zeno_core::open_url::asker_label(asker);
    Ok(OpenUrlContext {
        window,
        daemon_id: daemon.to_string(),
        pane_id: String::new(),
        rate_key: format!("{daemon}/{asker}"),
        source: if remote { format!("{label}@{daemon}") } else { label },
        remote: remote.then(|| (daemon.clone(), None)),
    })
}

/// Resolves an open window and the calling pane's human-readable label for `zeno open`.
pub(crate) fn open_url_context(
    window: WindowId,
    from_pane: &str,
) -> Result<OpenUrlContext, String> {
    let session = poison::lock(&SESSION, "session");
    let window_name =
        open_window_name(&session, window).ok_or("no Zeno window is open to handle `zeno open`")?;
    let (daemon_id, pane_id, source, remote) = if from_pane.is_empty() {
        (String::new(), String::new(), String::new(), None)
    } else {
        let pane_key = PaneId::new(from_pane);
        match session.locate(&pane_key) {
            Some((daemon, _)) => {
                let is_remote = session.remote(&daemon);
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
                let source = if is_remote { format!("{label}@{daemon}") } else { label };
                let remote = is_remote.then(|| (daemon.clone(), Some(pane_key)));
                (daemon.to_string(), from_pane.to_string(), source, remote)
            }
            // Never echo an unrecognized caller-supplied `ZENO_PANE` string into the UI notice.
            None => (String::new(), String::new(), String::new(), None),
        }
    };
    let rate_key = if pane_id.is_empty() {
        "unattributed".to_string()
    } else {
        format!("{daemon_id}:{pane_id}")
    };
    Ok(OpenUrlContext { window: window_name, daemon_id, pane_id, source, rate_key, remote })
}

fn workstation_actions(session: &Session) -> Option<(&DaemonId, Vec<PluginAction>)> {
    let daemon = workspace_sync::owner(session)?;
    let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
    if mirror.health() != Health::Connected {
        return None;
    }
    let actions = mirror
        .plugin_actions()
        .iter()
        .filter(|action| action.run_on == ActionRunOn::Workstation)
        .cloned()
        .collect();
    Some((daemon, actions))
}

pub(crate) fn plugin_actions(
    window: WindowId,
    has_selection: bool,
) -> Vec<crate::proto::OmniBarPluginAction> {
    let session = poison::lock(&SESSION, "session");
    let focused = session.keyboard_key(window);
    let workstation = workstation_actions(&session);
    let mut actions = Vec::new();
    for daemon in session.windows[window].composition.daemons() {
        let Some(backend) = session.backends.get(&daemon.id) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        let target = focused.as_ref().filter(|key| key.daemon == daemon.id);
        let context = pane_menu_context(&session, &mirror, &daemon.id, target, has_selection);
        actions.extend(
            mirror
                .plugin_actions()
                .iter()
                .filter(|action| {
                    action.run_on == ActionRunOn::Pane
                        && action.appears_in(ActionMenu::Omni, context)
                })
                .map(|action| crate::proto::OmniBarPluginAction {
                    id: action.id.clone(),
                    title: if action.title.is_empty() {
                        action.id.clone()
                    } else {
                        action.title.clone()
                    },
                    daemon_id: daemon.id.to_string(),
                    source_title: backend
                        .remote_host
                        .clone()
                        .unwrap_or_else(|| daemon.id.to_string()),
                }),
        );
    }
    if let Some((owner, specs)) = workstation {
        let target = focused.as_ref().map_or(owner, |key| &key.daemon);
        if let Some(backend) = session.backends.get(target) {
            let mirror = poison::lock(&backend.mirror, "mirror");
            if mirror.health() == Health::Connected {
                let context = ActionMenuContext {
                    owned: owner == target,
                    ..pane_menu_context(&session, &mirror, target, focused.as_ref(), has_selection)
                };
                actions.extend(
                    specs
                        .into_iter()
                        .filter(|action| action.appears_in(ActionMenu::Omni, context))
                        .map(|action| crate::proto::OmniBarPluginAction {
                            title: if action.title.is_empty() {
                                action.id.clone()
                            } else {
                                action.title
                            },
                            id: action.id,
                            daemon_id: owner.to_string(),
                            source_title: owner.to_string(),
                        }),
                );
            }
        }
    }
    actions
}

/// Over a pane, for the actions of the daemon that runs it.
fn pane_menu_context<'a>(
    session: &Session,
    mirror: &'a Mirror,
    daemon: &'a DaemonId,
    target: Option<&PaneKey>,
    has_selection: bool,
) -> ActionMenuContext<'a> {
    let pane = target.and_then(|key| mirror.pane(&key.pane));
    let state = pane
        .zip(target)
        .filter(|(pane, _)| pane.has_terminal())
        .map(|(pane, key)| session.attention.presented(key, pane.presented_state()));
    ActionMenuContext {
        daemon,
        remote: session.remote(daemon),
        owned: true,
        pane,
        tab: pane.and_then(|pane| mirror.tab(&pane.tab)),
        state,
        selection: has_selection,
    }
}

pub(crate) fn context_menu_actions(
    window: WindowId,
    asked: &ReadContextMenuActions,
) -> Vec<ContextMenuAction> {
    let session = poison::lock(&SESSION, "session");
    let pane =
        PaneKey { daemon: DaemonId::new(&asked.daemon_id), pane: PaneId::new(&asked.pane_id) };
    let tab_id = TabId::new(&asked.tab_id);
    let (menu, daemons) = match asked.menu() {
        ContextMenuKind::Pane => (ActionMenu::Pane, vec![&pane.daemon]),
        ContextMenuKind::AgentRow => (ActionMenu::AgentRow, vec![&pane.daemon]),
        ContextMenuKind::Tab => {
            let Some(tab) = session.windows[window].composition.tab(&tab_id) else {
                return Vec::new();
            };
            (ActionMenu::Tab, tab.daemons().collect())
        }
        ContextMenuKind::Unspecified => return Vec::new(),
    };
    let workstation = workstation_actions(&session);
    let mut offered = BTreeSet::new();
    let mut items = Vec::new();
    for daemon in daemons {
        let Some(backend) = session.backends.get(daemon) else { continue };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            continue;
        }
        let context = if menu == ActionMenu::Tab {
            let Some(tab) = mirror.tab(&tab_id) else { continue };
            ActionMenuContext {
                daemon,
                remote: session.remote(daemon),
                owned: true,
                pane: None,
                tab: Some(tab),
                state: None,
                selection: false,
            }
        } else {
            let context =
                pane_menu_context(&session, &mirror, daemon, Some(&pane), asked.has_selection);
            if context.pane.is_none() {
                continue;
            }
            context
        };
        let pane_actions =
            mirror.plugin_actions().iter().filter(|action| action.run_on == ActionRunOn::Pane);
        let on_workstation = workstation.iter().flat_map(|(owner, actions)| {
            let context = ActionMenuContext { owned: *owner == daemon, ..context };
            actions.iter().map(move |action| (action, context))
        });
        items.extend(
            pane_actions
                .map(|action| (action, context))
                .chain(on_workstation)
                .filter(|(action, context)| {
                    action.appears_in(menu, *context)
                        && (action.run_on == ActionRunOn::Pane || offered.insert(action.id.clone()))
                })
                .map(|(action, context)| {
                    let title = if action.title.is_empty() { &action.id } else { &action.title };
                    (
                        title.clone(),
                        daemon,
                        RunAction {
                            action: action.id.clone(),
                            daemon_id: daemon.to_string(),
                            pane: context.pane.map(|pane| pane.id.to_string()).unwrap_or_default(),
                            tab: if menu == ActionMenu::Tab {
                                tab_id.to_string()
                            } else {
                                String::new()
                            },
                            ..RunAction::default()
                        },
                    )
                }),
        );
    }
    let mut titles = BTreeMap::new();
    for (title, _, _) in &items {
        *titles.entry(title.clone()).or_insert(0) += 1;
    }
    items
        .into_iter()
        .map(|(title, daemon, run)| ContextMenuAction {
            title: if titles[&title] > 1 { format!("{title} ({daemon})") } else { title },
            run: Some(run),
        })
        .collect()
}

/// The unified action catalog for a window: built-in `core.<binding>` actions followed by every
/// attached daemon's Lua `<plugin>.<id>` actions.
pub(crate) fn catalog_actions(window: WindowId) -> Vec<crate::proto::CatalogAction> {
    use zeno_core::input::Action;
    use zeno_core::mirror::backend::PluginPaneUse;

    let mut actions: Vec<crate::proto::CatalogAction> = Action::catalog()
        .into_iter()
        .map(|action| crate::proto::CatalogAction {
            id: action.id,
            title: action.title,
            daemon_id: String::new(),
            source_title: "core".to_string(),
            takes_pane: action.takes_pane,
            needs_window: action.needs_window,
            ..crate::proto::CatalogAction::default()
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
            let listed = zeno_core::input::CatalogAction::plugin(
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
                menus: Some(crate::proto::PluginActionStrings {
                    values: action.menus.iter().map(|menu| menu.as_str().to_owned()).collect(),
                }),
                when: action.when.as_ref().map(when_message),
                run_on: Some(action.run_on.as_str().to_owned()),
            }
        }));
    }
    actions
}

fn when_message(filter: &PaneFilter) -> crate::proto::PluginActionWhen {
    use crate::proto::{PluginActionStrings, PluginActionWhen};

    let mut tests = filter.tests().iter().cloned().map(|test| PluginActionWhen {
        r#type: test.types.map(|values| PluginActionStrings { values }),
        content: test.content.map(|content| content.as_str().to_owned()),
        harness: test.harness.map(|values| PluginActionStrings { values }),
        state: test.state.map(|states| PluginActionStrings {
            values: states.iter().map(|state| state.as_str().to_owned()).collect(),
        }),
        floating: test.floating,
        hidden: test.hidden,
        quiet: test.quiet,
        daemon: test.daemon,
        has_decoration: test.has_decoration,
        owned: test.owned,
        directory: test.directory,
        parent: test.parent,
        helper: test.helper,
        tag: test.tag,
        selection: test.selection,
        alternatives: Vec::new(),
    });
    let first = tests.next().unwrap_or_default();
    PluginActionWhen { alternatives: tests.collect(), ..first }
}

/// Whether a plugin on any attached daemon registers the action `id`.
pub(crate) fn registers_plugin_action(id: &str) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.values().any(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.plugin_actions().iter().any(|action| action.id == id)
    })
}

/// Runs a plugin's action for the person at `window`, or for a `program`, and says which daemon
/// ran it: the one that answers to what it asks.
pub(crate) fn run_plugin_action(
    window: WindowId,
    asked: &RunAction,
    program: bool,
    caller_pane: Option<&PaneId>,
) -> Result<(DaemonId, PluginActionStep), Refusal> {
    if !program && let Some(found) = workstation_invocation(window, asked)? {
        let WorkstationInvocation { daemon, channel, context, reads_selection } = found;
        let caller =
            if asked.daemon_id.is_empty() { ActionCaller::Key } else { ActionCaller::OmniBar };
        workspace_sync::caught_up();
        let run = ActionRun {
            action: &asked.action,
            args_json: &asked.args_json,
            selection: selection_for(asked, reads_selection)?,
            caller,
        };
        let step = channel.run_workstation_action(run, &context)?;
        return Ok((daemon, step));
    }
    let keybinding = asked.daemon_id.is_empty();
    let selected = (!asked.pane.is_empty()).then(|| PaneId::new(&asked.pane));
    let tab = (!asked.tab.is_empty())
        .then(|| ActionTab { id: TabId::new(&asked.tab), daemon: DaemonId::new(&asked.daemon_id) });
    if tab.is_some() && (program || keybinding || selected.is_some()) {
        return Err(Refusal::Declined(
            "a tab action needs a window and a tab with a daemon".into(),
        ));
    }
    let fallback = if keybinding && selected.is_none() { first_local_daemon(window) } else { None };
    let (daemon, channel, pane, reads_selection) = {
        let session = poison::lock(&SESSION, "session");
        let daemon = if !keybinding {
            Some(DaemonId::new(&asked.daemon_id))
        } else if let Some(pane) = &selected {
            session.locate(pane).map(|(daemon, _)| daemon)
        } else {
            fallback
        };
        let Some(daemon) = daemon else {
            return Err(Refusal::Declined(match &selected {
                Some(pane) => session.why_no_pane(pane, "the action was not run"),
                None => "this window is following no daemon, so the action was not run".to_string(),
            }));
        };
        let Some(backend) = session.backends.get(&daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if let Some(tab) = &tab
            && mirror.tab(&tab.id).is_none()
        {
            return Err(Refusal::Declined(format!("no tab {} on {daemon}", tab.id)));
        }
        if mirror.health() != Health::Connected {
            return Err(Refusal::Declined(format!(
                "{daemon} is not connected, so the action was not run. Zeno reconnects on its own."
            )));
        }
        let action = mirror.plugin_actions().iter().find(|action| action.id == asked.action);
        let Some(action) = action else {
            return Err(Refusal::Declined(format!(
                "action {} is unavailable on {daemon}; `zeno action list` lists available actions",
                asked.action
            )));
        };
        if !program && action.run_on == ActionRunOn::Workstation {
            return Err(Refusal::Declined(format!(
                "action {} is unavailable on the workstation",
                asked.action
            )));
        }
        let pane = selected.clone().filter(|_| action.pane != PluginPaneUse::None);
        if action.pane == PluginPaneUse::Required && pane.is_none() {
            return Err(Refusal::Declined(format!(
                "action {} needs a focused pane on {daemon}",
                asked.action,
            )));
        }
        let channel = Arc::clone(&backend.channel);
        (daemon, channel, pane, action.reads_selection() && !program && selected.is_some())
    };
    // For window invocations (keybinding or omni bar), the focused pane is the caller's, whether
    // or not the action acts on it. Over the command socket, the caller sits in `from_pane`.
    let caller_pane = if program { caller_pane } else { selected.as_ref() };
    let caller = match (program, keybinding) {
        (true, _) => ActionCaller::Program,
        (false, true) => ActionCaller::Key,
        (false, false) => ActionCaller::OmniBar,
    };
    workspace_sync::caught_up();
    let run = ActionRun {
        action: &asked.action,
        args_json: &asked.args_json,
        selection: selection_for(asked, reads_selection)?,
        caller,
    };
    let step = channel.run_plugin_action(run, pane.as_ref(), caller_pane, tab.as_ref())?;
    Ok((daemon, step))
}

/// The selected text an action is given: none unless it asked, and all of it or a refusal.
fn selection_for(asked: &RunAction, reads_selection: bool) -> Result<Option<&str>, Refusal> {
    if !reads_selection || asked.selection.is_empty() {
        return Ok(None);
    }
    if asked.selection.len() > MOST_SELECTION_BYTES {
        return Err(Refusal::Declined(format!(
            "action {} reads the selected text, which is over the 256 KiB an action may be given; \
             select less and run it again",
            asked.action
        )));
    }
    Ok(Some(&asked.selection))
}

struct WorkstationInvocation {
    daemon: DaemonId,
    channel: Arc<dyn zeno_core::intent::BackendChannel>,
    context: ActionWindow,
    reads_selection: bool,
}

fn workstation_invocation(
    window: WindowId,
    asked: &RunAction,
) -> Result<Option<WorkstationInvocation>, Refusal> {
    let session = poison::lock(&SESSION, "session");
    let owner = workspace_sync::owner(&session);
    let advertised = |id: &DaemonId| {
        let backend = session.backends.get(id)?;
        let mirror = poison::lock(&backend.mirror, "mirror");
        let action = mirror.plugin_actions().iter().find(|action| {
            action.id == asked.action && action.run_on == ActionRunOn::Workstation
        })?;
        Some((action.pane, action.reads_selection(), mirror.health() == Health::Connected))
    };
    let unavailable =
        || Refusal::Declined(format!("action {} is unavailable on the workstation", asked.action));
    let Some((owner, (pane_use, reads_selection, connected))) =
        owner.and_then(|owner| Some((owner, advertised(owner)?)))
    else {
        let target = if asked.daemon_id.is_empty() {
            session.keyboard_key(window).map(|key| key.daemon)
        } else {
            Some(DaemonId::new(&asked.daemon_id))
        };
        if target.as_ref().and_then(advertised).is_some() {
            return Err(unavailable());
        }
        return Ok(None);
    };
    if !connected {
        return Err(unavailable());
    }
    let context = workstation_context(&session, window, asked)?;
    if pane_use == PluginPaneUse::Required && context.pane.is_none() {
        return Err(Refusal::Declined(format!("action {} needs a focused pane", asked.action)));
    }
    let channel = session.backends.get(owner).ok_or_else(unavailable)?.channel.clone();
    Ok(Some(WorkstationInvocation { daemon: owner.clone(), channel, context, reads_selection }))
}

fn workstation_context(
    session: &Session,
    window: WindowId,
    asked: &RunAction,
) -> Result<ActionWindow, Refusal> {
    let held = &session.windows[window];
    let mut context = ActionWindow { id: held.name.clone(), tab: None, pane: None };
    let key = if !asked.tab.is_empty() {
        if !asked.pane.is_empty() || asked.daemon_id.is_empty() {
            return Err(Refusal::Declined("a tab action needs a tab and its daemon".into()));
        }
        let tab = TabId::new(&asked.tab);
        let daemon = DaemonId::new(&asked.daemon_id);
        if held.composition.tab(&tab).is_none() {
            return Err(Refusal::Declined(format!("no tab {tab} in {}", held.name)));
        }
        let target = session
            .backends
            .get(&daemon)
            .ok_or_else(|| Refusal::Declined(format!("{daemon} is no longer attached")))?;
        let mirror = poison::lock(&target.mirror, "mirror");
        if mirror.health() != Health::Connected || mirror.tab(&tab).is_none() {
            return Err(Refusal::Declined(format!("no reachable tab {tab} on {daemon}")));
        }
        context.tab = Some(ActionTab { id: tab, daemon });
        return Ok(context);
    } else if asked.pane.is_empty() {
        session.keyboard_key(window)
    } else {
        let pane = PaneId::new(&asked.pane);
        let daemon = if asked.daemon_id.is_empty() {
            session
                .locate(&pane)
                .map(|(daemon, _)| daemon)
                .ok_or_else(|| Refusal::Declined(format!("no daemon holds pane {pane}")))?
        } else {
            DaemonId::new(&asked.daemon_id)
        };
        Some(PaneKey { pane, daemon })
    };
    if let Some(key) = key {
        let target = session
            .backends
            .get(&key.daemon)
            .ok_or_else(|| Refusal::Declined(format!("{} is no longer attached", key.daemon)))?;
        let mirror = poison::lock(&target.mirror, "mirror");
        let tab =
            mirror.pane(&key.pane).filter(|_| mirror.health() == Health::Connected).ok_or_else(
                || Refusal::Declined(format!("no reachable pane {} on {}", key.pane, key.daemon)),
            )?;
        context.tab = Some(ActionTab { id: tab.tab.clone(), daemon: key.daemon });
        context.pane = Some(key.pane);
    }
    Ok(context)
}

/// The daemon Lua is run on for a program that names `daemon_id`, or for one that names none
/// the first on the window's own machine, with the way to ask it.
pub(crate) fn lua_backend(
    window: WindowId,
    daemon_id: &str,
) -> Result<(DaemonId, Arc<dyn zeno_core::intent::BackendChannel>), Refusal> {
    let daemon = if daemon_id.is_empty() {
        first_local_daemon(window).ok_or_else(|| {
            Refusal::Declined(
                "this window is attached to no daemon on its own machine to run the Lua on"
                    .to_string(),
            )
        })?
    } else {
        DaemonId::new(daemon_id)
    };
    let session = poison::lock(&SESSION, "session");
    let Some(backend) = session.backends.get(&daemon) else {
        return Err(Refusal::Declined(format!(
            "this window is attached to no daemon called {daemon}; `zeno window` lists them"
        )));
    };
    Ok((daemon, Arc::clone(&backend.channel)))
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
    force: bool,
) -> Result<(), Refusal> {
    let (channel, images, connection, ordered, answers_sends, check_canonical) = {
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
        let connection = backend.follower.connection();
        let speaks = connection.control().map(|control| control.welcome().protocol);
        let older_than = |since: u32, what: &str| {
            speaks.as_ref().and_then(|protocol| {
                zeno_daemon_proto::version::too_old(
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
        if let Some((what, since)) = zeno_daemon_proto::version::send_needs(!keys.is_empty())
            && let Some(refused) = older_than(since, what)
        {
            return Err(Refusal::Declined(refused));
        }
        let ordered = speaks.is_some()
            && older_than(zeno_daemon_proto::version::INPUT_SEND_ANSWERS, "answer ordered input")
                .is_none();
        let holds_image = !ordered && backend.images.holds(pane);
        let answers_sends = speaks.is_some()
            && older_than(zeno_daemon_proto::version::SENDS_ANSWERED, "answer a send").is_none()
            && !holds_image;
        let unguarded =
            older_than(zeno_daemon_proto::version::GUARDED_SENDS, "check canonical input");
        if !force && text.len() >= MIN_CANONICAL_LINE_BYTES {
            if let Some(refused) = &unguarded {
                return Err(Refusal::Declined(format!(
                    "{refused} Use --force to send without checking."
                )));
            }
            if !answers_sends {
                let retry = if holds_image {
                    "the pane's image paste finishes"
                } else {
                    "the daemon reconnects"
                };
                return Err(Refusal::Declined(format!(
                    "cannot check canonical input for pane {pane} yet. Nothing was sent. \
                     Retry after {retry}, or use --force to send without checking."
                )));
            }
        }
        (
            Arc::clone(&backend.channel),
            Arc::clone(&backend.images),
            connection,
            ordered,
            answers_sends,
            !force && unguarded.is_none(),
        )
    };
    if ordered {
        return send_ordered(
            daemon,
            pane,
            &images,
            connection,
            InputEvent::Send { text, keys, enter },
            check_canonical,
        );
    }
    if answers_sends {
        return channel.send(pane, text, keys, enter, check_canonical);
    }
    images
        .send(pane, InputEvent::Send { text, keys, enter })
        .map_err(|why| input_not_sent(daemon, pane, why))
}

fn send_ordered(
    daemon: &DaemonId,
    pane: &PaneId,
    images: &ImageInput,
    connection: Arc<Connection>,
    input: InputEvent,
    check_canonical: bool,
) -> Result<(), Refusal> {
    let within = connection.patience();
    let (queued, dispatched) = mpsc::sync_channel(1);
    let not_sent = |why| input_not_sent(daemon, pane, why);
    images
        .send_answered(pane, input, move |pane, event| {
            let InputEvent::Send { text, keys, enter } = event else {
                unreachable!("only a send needs an answer")
            };
            let typing = zeno_daemon_proto::input_event::Send { text, keys, enter };
            let _ = queued.try_send(connection.ask_input_send(pane, typing, check_canonical));
            Ok(())
        })
        .map_err(not_sent)?;
    let pending = dispatched
        .recv_timeout(within)
        .map_err(|why| match why {
            mpsc::RecvTimeoutError::Disconnected => Refusal::Declined(format!(
                "the input held behind a paste into pane {pane} was discarded; nothing was sent"
            )),
            mpsc::RecvTimeoutError::Timeout => Refusal::Unanswered {
                detail: format!(
                    "the send to pane {pane} was held behind a paste and may still be typed"
                ),
                made: None,
            },
        })?
        .map_err(not_sent)?;
    let answer = pending.wait(within).map_err(|_| Refusal::Unanswered {
        detail: format!(
            "the daemon {daemon} did not answer the send to pane {pane}; it may have been sent"
        ),
        made: None,
    })?;
    match answer.outcome() {
        zeno_daemon_proto::Outcome::Done | zeno_daemon_proto::Outcome::AlreadySo => Ok(()),
        zeno_daemon_proto::Outcome::NotThere => Err(Refusal::NotThere(answer.reason)),
        zeno_daemon_proto::Outcome::Queued => {
            Err(Refusal::Unanswered { detail: answer.reason, made: None })
        }
        _ => Err(Refusal::Declined(answer.reason)),
    }
}

fn input_not_sent(daemon: &DaemonId, pane: &PaneId, why: NotSent) -> Refusal {
    Refusal::Declined(format!(
        "nothing was sent to {pane}: {why}. The window reconnects to a daemon on its \
         own; `zeno window` says whether {daemon} is connected, and sending again once it \
         is sends it once."
    ))
}

/// Has the daemon holding `pane` hold `text` until its agent is idle at an empty prompt, and then
/// type it there and press Return.
pub(crate) fn send_when_idle(
    daemon: &DaemonId,
    pane: &PaneId,
    text: String,
) -> Result<(), Refusal> {
    let channel = poison::lock(&SESSION, "session").channel_of(daemon).ok_or_else(|| {
        Refusal::Declined(format!(
            "this window is not following a daemon called {daemon}, so nothing was sent."
        ))
    })?;
    channel.send_when_idle(pane, text)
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

/// Has the shell fetch again the page of every open canvas whose page depends on
/// `canvas_policy`, an HTML or URL canvas, so that each runs under the setting just read rather
/// than the one its page was rendered with. A Markdown or image page renders the same either
/// way, so it is left alone. A URL canvas the setting now keeps off the network has no page to
/// forward for.
pub(crate) fn refetch_policy_canvases() {
    let (canvases, refuses_urls) = {
        let session = poison::lock(&SESSION, "session");
        let canvases: Vec<(DaemonId, PaneId, CanvasInfo)> = session
            .backends
            .iter()
            .flat_map(|(daemon, backend)| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                mirror
                    .panes()
                    .filter_map(|pane| {
                        let canvas = pane.kind.canvas()?;
                        matches!(canvas.info.kind, CanvasKind::Html | CanvasKind::Url)
                            .then(|| (daemon.clone(), pane.id.clone(), canvas.info.clone()))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        (canvases, canvas::url_refusal(session.canvas_policy).is_some())
    };
    log::info("config.reload.canvases", fields! { "refetched" => canvases.len().to_string() });
    for (daemon, pane, info) in canvases {
        if refuses_urls && info.kind == CanvasKind::Url {
            canvas_navigation::release_page_forwards(&daemon, &pane);
        }
        ffi::emit(&Event::new(event::Payload::CanvasChanged(CanvasChanged {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            revision: info.revision,
            reset: true,
        })));
    }
}

pub(crate) fn read_canvas(daemon: &DaemonId, pane: &PaneId) -> Result<CanvasRead, Refusal> {
    channel(daemon).map_err(Refusal::Declined)?.read_canvas(pane)
}

pub(crate) fn emit_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
    name: String,
    data_json: String,
) -> Result<(), Refusal> {
    channel(daemon).map_err(Refusal::Declined)?.emit_canvas(pane, name, data_json)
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

pub(crate) fn find_pane(
    daemon: &DaemonId,
    pane: &PaneId,
    text: &str,
) -> Result<zeno_core::pane_text::PaneMatches, Refusal> {
    channel(daemon).map_err(Refusal::Declined)?.find(pane, text)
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

/// Has the daemon look for a text in the list that `pane` shows, and waits for it.
pub(crate) fn find_in_list(
    daemon: &DaemonId,
    pane: &PaneId,
    text: &str,
    forward: Option<bool>,
    from: Option<u64>,
) -> Result<ListFound, String> {
    let found = channel(daemon)?.find_in_list(pane, text, forward, from);
    found.map_err(|refusal| refusal.detail().to_string())
}

/// Which file a row of `pane` stands for, counted from 0.
pub(crate) fn file_at(
    daemon: &DaemonId,
    pane: &PaneId,
    row: u16,
) -> Result<Option<FileRef>, String> {
    channel(daemon)?.file_at(pane, row).map_err(|refusal| refusal.detail().to_string())
}

/// Whether files dropped on `pane` are for its type.
pub(crate) fn takes_drops(pane: &PaneKey) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.get(&pane.daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.pane(&pane.pane).is_some_and(|record| record.type_facts.takes_drops)
    })
}

/// Hands files that were dropped on `pane` to its type. `cell` is the row and the column under the
/// pointer, counted from 0.
pub(crate) fn drop_files(
    pane: &PaneKey,
    files: Vec<FileRef>,
    cell: Option<(u16, u16)>,
) -> Result<(), String> {
    channel(&pane.daemon)?
        .drop_files(&pane.pane, files, cell)
        .map_err(|refusal| refusal.detail().to_string())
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
    let forward = machine_links::prepare_forward(daemon, Some(pane), socket, port, 0)?;
    let forward = kept_while_pane_open(daemon, pane, forward)?;
    Ok(PanePort {
        address: std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, forward.local_port)),
        made: forward.made,
        reachable_from_asker: !asker_remote,
    })
}

/// Forwards a link's port on the SSH pane's machine and returns the port that reaches it here.
///
/// The forward is the one `forward_pane_port` makes, named for the pane, so a second click
/// shares it and it goes when the pane does. With no pane, for a plugin or an API client, it is
/// shared by every such ask for the port, and stays until the machine detaches or somebody
/// removes it. It listens on the same port here when nothing
/// answers there on either loopback, since a server's origin checks often name its port, and on
/// one the system picks otherwise.
pub(crate) fn forward_link_port(
    machine: &DaemonId,
    pane: Option<&PaneKey>,
    host: LoopbackHost,
    port: u16,
    used_by: ForwardUse,
) -> Result<u16, String> {
    let socket = {
        let state = poison::lock(&SESSION, "session");
        if !state.remote(machine) {
            return Err("the machine's SSH link is no longer attached".into());
        }
        state.daemon_socket(machine).ok_or("the machine's SSH link is no longer attached")?
    };
    let on_it = pane.filter(|key| key.daemon == *machine).map(|key| &key.pane);
    let target = link_target(machine, on_it, host, port);
    if let Some(key) = pane {
        canvas_navigation::forwarded_from(key, machine);
    }
    let named = pane.map(|key| &key.pane);
    let prepare = || {
        if answered_here(port) {
            return machine_links::prepare_forward(machine, named, socket, target, 0);
        }
        machine_links::prepare_forward(machine, named, socket.clone(), target, port)
            .or_else(|_| machine_links::prepare_forward(machine, named, socket, target, 0))
    };
    let forward = machine_links::for_a_link(used_by, prepare)?;
    let Some(canvas @ PaneKey { daemon, pane }) = pane else { return Ok(forward.local_port) };
    let forward = kept_while_pane_open(daemon, pane, forward)?;
    if used_by == ForwardUse::Page {
        // `canvas_policy` can turn URL canvases off while the forward is made, and the release
        // that goes with that finds only the forwards there by then.
        canvas_navigation::require_url_canvas(daemon, pane).inspect_err(|_| {
            if let Some(made) = &forward.made {
                remove_forward(made);
            }
        })?;
        if !canvas_navigation::still_wants(canvas, machine) {
            canvas_navigation::release_late_forward(canvas, machine);
            return Err("the page went elsewhere while its port was being forwarded".into());
        }
    }
    Ok(forward.local_port)
}

/// `forward`, made for `pane`, if the pane is still open. Its close releases the forwards made
/// for it, and one still being made then was not among them, so it is removed here instead: by
/// its own id, since a pane reopened under the name may have forwards of its own by now.
fn kept_while_pane_open(
    daemon: &DaemonId,
    pane: &PaneId,
    forward: machine_links::PanePortForward,
) -> Result<machine_links::PanePortForward, String> {
    kept_while_open(forward, || pane_closed(daemon, pane), remove_forward)
}

fn kept_while_open(
    forward: machine_links::PanePortForward,
    closed: impl FnOnce() -> bool,
    remove: impl FnOnce(&str),
) -> Result<machine_links::PanePortForward, String> {
    if closed() {
        // One this ask did not make was there before it, and is the close's to release.
        if let Some(made) = &forward.made {
            remove(made);
        }
        return Err("the pane closed while its port was being forwarded".into());
    }
    Ok(forward)
}

fn pane_closed(daemon: &DaemonId, pane: &PaneId) -> bool {
    let state = poison::lock(&SESSION, "session");
    state.backends.get(daemon).is_none_or(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror.is_complete() && !mirror.holds_pane(pane)
    })
}

/// Where on its machine's loopback a link's port is reached. `localhost` is IPv4 unless the pane
/// listens on the port over IPv6 alone, which a Linux server binding `localhost` can.
fn link_target(
    daemon: &DaemonId,
    pane: Option<&PaneId>,
    host: LoopbackHost,
    port: u16,
) -> std::net::SocketAddr {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let ipv4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let ipv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    match host {
        LoopbackHost::Ipv4 => ipv4,
        LoopbackHost::Ipv6 => ipv6,
        LoopbackHost::Localhost => {
            let listening = pane
                .and_then(|pane| channel(daemon).ok()?.listen_ports(pane).ok())
                .unwrap_or_default();
            localhost_target(&listening, port)
        }
    }
}

fn localhost_target(listening: &[std::net::SocketAddr], port: u16) -> std::net::SocketAddr {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let on_port = |ipv6: bool| {
        listening.iter().any(|address| address.port() == port && address.is_ipv6() == ipv6)
    };
    if on_port(true) && !on_port(false) {
        SocketAddr::from((Ipv6Addr::LOCALHOST, port))
    } else {
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }
}

/// Whether something on this machine answers at `port` on either loopback. Asked by connecting
/// rather than binding: a listener here on the wildcard address does not stop a bind to
/// `127.0.0.1` on macOS, and a forward bound there would then hide that server from the browser.
fn answered_here(port: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    const PATIENCE: std::time::Duration = std::time::Duration::from_millis(200);
    [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), SocketAddr::from((Ipv6Addr::LOCALHOST, port))]
        .iter()
        .any(|address| TcpStream::connect_timeout(address, PATIENCE).is_ok())
}

/// Asks `daemon` something and waits for its answer.
fn asked_of(
    daemon: &DaemonId,
    ask: impl FnOnce(&Control) -> Pending,
) -> Result<zeno_daemon_proto::Answer, String> {
    let connection = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).map(|backend| backend.follower.connection())
    };
    let control = connection.as_ref().and_then(|connection| connection.control());
    let patience = connection.as_ref().map(|connection| connection.patience()).unwrap_or_default();
    let control = control.ok_or_else(|| format!("{daemon} is not connected"))?;
    ask(&control).wait(patience).map_err(|_| format!("{daemon} did not answer"))
}

/// Whether `daemon` is connected and knows pane types.
fn knows_types(daemon: &DaemonId) -> bool {
    let connection = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).map(|backend| backend.follower.connection())
    };
    connection.and_then(|connection| connection.control()).is_some_and(|control| {
        control.welcome().protocol.unwrap_or_default().minor
            >= zeno_daemon_proto::version::PANE_TYPES
    })
}

/// The machine a new pane of a type opens on when nobody named one and it is made from a pane of
/// `from`. `None` is wherever a pane of no type would open.
pub(crate) fn type_opens_on(
    window: WindowId,
    from: &DaemonId,
    asked: &zeno_daemon_proto::TypeOpensOn,
) -> Result<Option<DaemonId>, String> {
    // This machine's daemon has a link to every other, which an SSH machine's may not.
    let here = is_remote(from).then(|| first_local_daemon(window)).flatten();
    let mut refused = None;
    for daemon in here.iter().chain([from]).filter(|daemon| knows_types(daemon)) {
        let answer = asked_of(daemon, |control| control.type_opens_on(asked.clone()))?;
        if let Some(zeno_daemon_proto::answer::Detail::OpensOn(opens_on)) = answer.detail {
            return attached_for(&asked.r#type, daemon, &opens_on);
        }
        refused.get_or_insert(answer.reason);
    }
    refused.map_or(Ok(None), |why| Err(format!("{why}; nothing was made")))
}

/// The machine `opens_on` names, as this window knows it. `said_by` is the daemon that named it.
fn attached_for(
    pane_type: &str,
    said_by: &DaemonId,
    opens_on: &zeno_daemon_proto::OpensOn,
) -> Result<Option<DaemonId>, String> {
    if opens_on.daemon.is_empty() {
        return Ok(None);
    }
    if opens_on.is_this {
        return Ok(Some(said_by.clone()));
    }
    super::overlays::attached_as(&opens_on.daemon).map(Some).ok_or_else(|| {
        format!(
            "a pane of the type {pane_type} opens on {}, which this window is not attached to, so \
             nothing was made. `--daemon` names another machine for it.",
            opens_on.machine
        )
    })
}

/// Has an SSH machine's daemon end a copy that it runs.
pub(crate) fn cancel_copy_on(daemon: &DaemonId, id: String) -> Result<(), String> {
    let answer = asked_of(daemon, |control| control.cancel_copy(id))?;
    match answer.outcome() {
        // A copy that is gone has ended by itself.
        zeno_daemon_proto::Outcome::Done | zeno_daemon_proto::Outcome::NotThere => Ok(()),
        _ => Err(answer.reason),
    }
}

/// Whether `daemon` runs on an SSH machine.
pub(crate) fn is_remote(daemon: &DaemonId) -> bool {
    poison::lock(&SESSION, "session").remote(daemon)
}

/// Removes a forward this window made for a pane's port and could not use.
pub(crate) fn remove_forward(id: &str) {
    if let Err(why) = machine_links::remove_forward(id) {
        log::warn(
            "forward.release_failed",
            fields! {
                "forward" => id.to_string(),
                "why" => why,
                "impact" => "a forward made for a browser that could not be opened is still \
                             listening on this machine",
                "check" => "`zeno forward list`, and `zeno forward remove ID`",
            },
        );
    }
}

/// Lets go of the forwards opened for panes of `daemon` that have closed: `closed`, or with none
/// named, every one the daemon's mirror no longer holds. Only from a mirror that holds all of its
/// panes.
pub(super) fn release_closed_forwards(daemon: &DaemonId, closed: Option<&PaneId>) {
    let (live, is_remote): (BTreeSet<PaneId>, bool) = {
        let state = poison::lock(&SESSION, "session");
        let Some(backend) = state.backends.get(daemon) else { return };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if !mirror.is_complete() {
            return;
        }
        (mirror.panes().map(|pane| pane.id.clone()).collect(), state.remote(daemon))
    };
    let gone = |pane: &PaneId| closed.map_or(!live.contains(pane), |closed| pane == closed);
    for (machine, pane) in canvas_navigation::take_forwarded_elsewhere(daemon, gone) {
        machine_links::release_forwards(&machine, move |closed| *closed == pane);
    }
    // A forward is only made from an SSH machine.
    if !is_remote {
        return;
    }
    if let Some(closed) = closed.cloned() {
        machine_links::release_forwards(daemon, move |pane| *pane == closed);
    } else {
        let machine = daemon.clone();
        machine_links::release_forwards(daemon, move |pane| {
            !live.contains(pane) && !canvas_navigation::is_forwarded_elsewhere(&machine, pane)
        });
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

    let (panes, canvases): (Vec<Arc<AttachedPane>>, Vec<Arc<PaneInput>>) = {
        let session = poison::lock(&SESSION, "session");
        (
            session.panes.values().flat_map(|panes| panes.values().map(Arc::clone)).collect(),
            session.canvas_inputs.values().flat_map(|held| held.values().map(Arc::clone)).collect(),
        )
    };
    for input in panes.iter().map(|held| &held.input).chain(canvases.iter().map(Arc::as_ref)) {
        input.resettle(settings);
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
        let Some(pane) = session.keyboard_key(window) else { return Err(no_pane_to_size()) };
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

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};

    use super::{answered_here, kept_while_open, localhost_target, program_url_context};
    use crate::session::machine_links::PanePortForward;

    fn made() -> PanePortForward {
        PanePortForward { id: "f1".into(), local_port: 4100, made: Some("f1".into()) }
    }

    #[test]
    fn a_forward_made_while_its_pane_closed_is_removed_by_its_own_id_and_refused() {
        let mut removed = Vec::new();
        let kept = kept_while_open(made(), || true, |id| removed.push(id.to_string()));
        assert!(kept.is_err());
        assert_eq!(removed, ["f1"], "the forward made for a closed pane was left listening");

        let mut removed = Vec::new();
        let shared = PanePortForward { id: "f1".into(), local_port: 4100, made: None };
        assert!(kept_while_open(shared, || true, |id| removed.push(id.to_string())).is_err());
        assert!(removed.is_empty(), "a forward this ask did not make was removed");
    }

    #[test]
    fn a_forward_for_a_pane_still_open_is_kept() {
        let mut removed = false;
        let kept = kept_while_open(made(), || false, |_| removed = true).unwrap();
        assert_eq!(kept.local_port, 4100);
        assert!(!removed);
    }

    #[test]
    fn localhost_reaches_ipv6_only_when_the_pane_listens_there_alone() {
        let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, 3000));
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, 3000));
        let other = SocketAddr::from((Ipv6Addr::LOCALHOST, 4000));
        assert_eq!(localhost_target(&[], 3000), v4);
        assert_eq!(localhost_target(&[v6], 3000), v6);
        assert_eq!(localhost_target(&[v6, v4], 3000), v4);
        assert_eq!(localhost_target(&[other], 3000), v4);
    }

    #[test]
    fn a_port_with_a_listener_here_is_answered_and_a_closed_one_is_not() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(answered_here(port));
        drop(listener);
        assert!(!answered_here(port));
    }

    #[test]
    fn a_program_whose_daemon_detached_opens_nothing_here() {
        let gone = super::DaemonId::new("detached-machine");
        let (_, why) = program_url_context(&gone, "browser").expect_err("its daemon is gone");
        assert!(why.contains("detached"), "{why}");
    }
}
