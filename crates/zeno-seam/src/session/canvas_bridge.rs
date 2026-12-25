//! What a canvas's page asks for through `window.zeno`: a post as the canvas, or a plugin's
//! action run for it.
//!
//! The page is a document a model wrote, so nothing it sends is taken on trust. Whether the
//! pane is a canvas with a bridge at all is read from the mirror and the `canvas_policy`
//! setting here, whatever the shell that forwarded the call believed, and so is the pane that
//! opened it. The daemon repeats the checks that are its own to make.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use zeno_core::call_rate::CallRate;
use zeno_core::canvas::{CanvasDocumentKind, CanvasKind, CanvasPolicy};
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::diagnostics::poison;
use zeno_core::intent::{ActionCaller, BackendChannel, CanvasPosted, PluginActionStep, Refusal};
use zeno_core::mirror::backend::{Pane, PaneId, PluginPaneUse};
use zeno_core::mirror::{Health, Mirror};
use zeno_core::pane_address::{self, Address, Candidate};
use zeno_core::plugin_action::ActionRun;

use super::{SESSION, workspace_sync};

/// The most a post may say, which is the daemon's limit on any message.
const LARGEST_BODY_BYTES: usize = 1024 * 1024;
/// The most arguments a page may hand an action.
const LARGEST_ARGS_BYTES: usize = 64 * 1024;

#[derive(Debug, Default)]
pub(super) struct CallRates {
    buckets: HashMap<PaneKey, CallRate<Instant>>,
    time_for_test: Option<Instant>,
}

impl CallRates {
    fn admit(&mut self, daemon: &DaemonId, pane: &PaneId) -> Result<(), Refusal> {
        let now = self.time_for_test.unwrap_or_else(Instant::now);
        let key = PaneKey::new(daemon, pane);
        if !self.buckets.contains_key(&key) {
            let refill = CallRate::<Instant>::refill_time();
            self.buckets.retain(|_, rate| now.saturating_duration_since(rate.last_call()) < refill);
        }
        let rate = self.buckets.entry(key).or_insert_with(|| CallRate::new(now));
        if !rate.admit(now, |now, last| now.saturating_duration_since(last), || true) {
            return Err(declined("canvas bridge rate limit exceeded. Try again later."));
        }
        Ok(())
    }
}

pub(crate) fn hold_rate_time_for_test(now: Instant) {
    poison::lock(&SESSION, "session").canvas_call_rates.time_for_test = Some(now);
}

fn declined(why: impl Into<String>) -> Refusal {
    Refusal::Declined(why.into())
}

/// What a page is shown of the canvas it is drawn in.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) callsign: String,
    /// The opening pane's callsign, its id once it has closed, or nothing when no pane opened
    /// the canvas.
    pub(crate) opener: String,
}

/// Whether `pane` is a canvas whose page has `window.zeno` under the setting in force.
fn bridged(pane: &Pane, mode: zeno_core::canvas::CanvasPolicyMode) -> bool {
    pane.kind.canvas().is_some_and(|canvas| {
        canvas.info.kind == CanvasKind::Html
            && CanvasPolicy::for_document(CanvasDocumentKind::Html, mode).bridge_enabled
    })
}

fn shown(mirror: &Mirror, pane: &PaneId) -> String {
    mirror
        .pane(pane)
        .and_then(|pane| pane.callsign.clone().filter(|callsign| !callsign.is_empty()))
        .unwrap_or_else(|| pane.to_string())
}

/// The canvas `pane` on `daemon` as its page may know it, or nothing for a pane with no bridge.
pub(crate) fn identity(daemon: &DaemonId, pane: &PaneId) -> Option<Identity> {
    let session = poison::lock(&SESSION, "session");
    let (callsign, opener) = {
        let mirror = poison::lock(&session.backends.get(daemon)?.mirror, "mirror");
        let canvas = mirror.pane(pane).filter(|pane| bridged(pane, session.canvas_policy))?;
        (canvas.callsign.clone().unwrap_or_default(), canvas.kind.canvas()?.opened_by.clone())
    };
    Some(Identity {
        callsign,
        opener: opener
            .map(|opener| {
                session
                    .backends
                    .values()
                    .find_map(|backend| {
                        let mirror = poison::lock(&backend.mirror, "mirror");
                        mirror.pane(&opener).map(|_| shown(&mirror, &opener))
                    })
                    .unwrap_or_else(|| opener.to_string())
            })
            .unwrap_or_default(),
    })
}

/// Refuses a call for a pane whose page has no bridge: a terminal, a Markdown or image canvas,
/// and an HTML one while `canvas_policy` withholds it.
fn check_bridged(
    mirror: &Mirror,
    pane: &PaneId,
    mode: zeno_core::canvas::CanvasPolicyMode,
) -> Result<(), Refusal> {
    let Some(found) = mirror.pane(pane) else {
        return Err(declined(format!("no pane called {pane}")));
    };
    if bridged(found, mode) {
        return Ok(());
    }
    Err(declined(format!(
        "pane {} has no window.zeno: only an HTML canvas has one, and only while \
         canvas_policy is \"unrestricted\"",
        shown(mirror, pane)
    )))
}

/// Posts `body` as the canvas `pane`.
pub(crate) fn post(
    daemon: &DaemonId,
    pane: &PaneId,
    body: &str,
    group: Option<&str>,
    delivery: Option<&str>,
) -> Result<CanvasPosted, Refusal> {
    if body.len() > LARGEST_BODY_BYTES {
        return Err(declined(format!(
            "the message is {} bytes, over the {LARGEST_BODY_BYTES} a message may be",
            body.len()
        )));
    }
    let channel = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(declined(format!("{daemon} is no longer attached")));
        };
        check_bridged(&poison::lock(&backend.mirror, "mirror"), pane, session.canvas_policy)?;
        let channel = Arc::clone(&backend.channel);
        session.canvas_call_rates.admit(daemon, pane)?;
        channel
    };
    channel.post_from_canvas(pane, body, group, delivery)
}

/// The pane in `mirror` that a page called `typed`, by its id, callsign or name, if one is open
/// there.
fn named_pane(mirror: &Mirror, typed: &str) -> Result<Option<PaneId>, Refusal> {
    let candidates: Vec<Candidate<'_>> = mirror
        .panes()
        .map(|pane| Candidate {
            pane: pane.id.as_str(),
            name: zeno_core::roster::pane_name(pane),
            callsign: pane.callsign.as_deref().filter(|word| !word.is_empty()),
            machine: "",
            former: &pane.former_names,
        })
        .collect();
    match pane_address::resolve(typed, &candidates) {
        Address::Pane(id) => Ok(Some(PaneId::new(&id))),
        Address::Ambiguous(why) | Address::Renamed(why) => Err(declined(why)),
        Address::AsTyped => Ok(Some(PaneId::new(typed)).filter(|id| mirror.pane(id).is_some())),
    }
}

/// Why a pane a page named is not one its canvas may act on: another daemon holds it, or
/// nothing does.
fn not_here(session: &super::Session, daemon: &DaemonId, typed: &str) -> Refusal {
    let elsewhere = session.backends.iter().find(|(other, backend)| {
        *other != daemon
            && poison::lock(&backend.mirror, "mirror").panes().any(|pane| {
                pane.id.as_str() == typed
                    || pane.callsign.as_deref() == Some(typed)
                    || pane.name.as_deref() == Some(typed)
            })
    });
    declined(if let Some((machine, _)) = elsewhere {
        format!("pane {typed} is on {machine}, outside this canvas's reach")
    } else {
        format!("no pane called {typed}")
    })
}

/// Runs the plugin action `action` for the canvas `canvas`, about the pane the page named or
/// else the pane that opened the canvas.
pub(crate) fn run_action(
    daemon: &DaemonId,
    canvas: &PaneId,
    action: &str,
    args_json: &str,
    pane: Option<&str>,
) -> Result<PluginActionStep, Refusal> {
    if action.starts_with("core.") {
        return Err(declined(format!(
            "{action} is one of Zeno's own actions, and a canvas runs plugin actions only"
        )));
    }
    if args_json.len() > LARGEST_ARGS_BYTES {
        return Err(declined(format!(
            "the action's arguments are {} bytes, over the {LARGEST_ARGS_BYTES} a canvas may \
             pass",
            args_json.len()
        )));
    }
    let (channel, target): (Arc<dyn BackendChannel>, Option<PaneId>) = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(source) = session.backends.get(daemon) else {
            return Err(declined(format!("{daemon} is no longer attached")));
        };
        let (opener, local_named, local_without_pane) = {
            let mirror = poison::lock(&source.mirror, "mirror");
            check_bridged(&mirror, canvas, session.canvas_policy)?;
            let opener = mirror.pane(canvas).and_then(|pane| pane.kind.canvas()?.opened_by.clone());
            let named = pane.map(|typed| named_pane(&mirror, typed)).transpose()?.flatten();
            let without_pane = mirror
                .plugin_actions()
                .iter()
                .any(|listed| listed.id == action && listed.pane == PluginPaneUse::None);
            (opener, named, without_pane)
        };
        let opener_machine = opener.as_ref().and_then(|opener| {
            session
                .backends
                .iter()
                .find(|(_, backend)| poison::lock(&backend.mirror, "mirror").pane(opener).is_some())
        });
        let (machine, backend, named) = match (pane, local_named, opener_machine) {
            (_, Some(named), _) => (daemon, source, Some(named)),
            (None, _, _) if local_without_pane => (daemon, source, None),
            (None, _, Some((machine, backend))) => (machine, backend, None),
            (Some(typed), _, Some((machine, backend))) if machine != daemon => {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let named = named_pane(&mirror, typed)?;
                drop(mirror);
                let named = named.ok_or_else(|| not_here(&session, daemon, typed))?;
                (machine, backend, Some(named))
            }
            (Some(typed), _, _) => return Err(not_here(&session, daemon, typed)),
            (None, _, _) => (daemon, source, None),
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        if mirror.health() != Health::Connected {
            return Err(declined(format!("{machine} is unreachable")));
        }
        let listed = mirror.plugin_actions().iter().find(|listed| listed.id == action);
        let Some(listed) = listed else {
            return Err(declined(format!("no plugin action called {action} on {machine}")));
        };
        let target = match (listed.pane, named, opener) {
            (PluginPaneUse::None, _, _) => None,
            (_, Some(named), _) => Some(named),
            (_, None, Some(opener)) if mirror.pane(&opener).is_some() => Some(opener),
            (PluginPaneUse::Optional, None, _) => None,
            (PluginPaneUse::Required, None, Some(opener)) => {
                return Err(declined(format!("opening pane {opener} is closed")));
            }
            (PluginPaneUse::Required, None, None) => {
                return Err(declined("canvas has no opening pane"));
            }
        };
        let channel = Arc::clone(&backend.channel);
        drop(mirror);
        session.canvas_call_rates.admit(daemon, canvas)?;
        (channel, target)
    };
    workspace_sync::caught_up();
    let run = ActionRun { action, args_json, selection: None, caller: ActionCaller::Canvas };
    channel.run_plugin_action(run, target.as_ref(), Some(canvas), None)
}
