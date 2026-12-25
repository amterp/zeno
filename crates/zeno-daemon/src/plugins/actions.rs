//! Action calls from the control protocol and the public API.

use prost::Message;
use zeno_api as api;
use zeno_core::composition::DaemonId;
use zeno_core::intent::PluginLinkClick;
use zeno_core::link_rules::MAX_ACTION_ARGS_BYTES;
use zeno_core::mirror::backend::PaneId;
use zeno_core::overlay::{self, DraftCard, Limits};
use zeno_core::plugin_action::{ActionTab, ActionWindow, MOST_SELECTION_BYTES};
use zeno_core::plugin_prompt::{Pick, PluginAsks, PluginReply};
use zeno_daemon_proto as proto;
use zeno_lua::command::{ActionSpec, PaneUse, Param};
use zeno_lua::loader::Layer;
use zeno_lua::runtime::{Call, Caller, Outcome};

use super::{Asked, AskedBy};
use crate::api::Cause;
use crate::session::{Reply, Shared};

const ACTION_BYTES: usize = 1024 * 1024;
/// The most arguments a canvas's page may hand an action.
const CANVAS_ARGS_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Invocation {
    pub(crate) action: String,
    pub(crate) args_json: String,
    pub(crate) pane: Option<String>,
    pub(crate) caller_pane: Option<String>,
    pub(crate) tab: Option<ActionTab>,
    pub(crate) window: Option<Box<ActionWindow>>,
    pub(crate) link: Option<Box<proto::PluginLinkClick>>,
    pub(crate) selection: Option<String>,
    pub(crate) caller: Caller,
    /// A person at a window asked, so the handler may ask them.
    pub(crate) interactive: bool,
    pub(crate) cause: Option<Cause>,
    /// The control connection that asked, which is shown what the handler asks the person. An
    /// action run for anything else cannot ask.
    pub(crate) connection: Option<AskedBy>,
}

impl From<proto::RunPluginAction> for Invocation {
    fn from(asked: proto::RunPluginAction) -> Self {
        let caller = caller(asked.caller());
        Self {
            action: asked.action,
            args_json: asked.args_json,
            pane: asked.pane,
            caller_pane: asked.caller_pane,
            tab: asked.tab.map(Into::into),
            window: asked.window.map(|window| Box::new(window.into())),
            link: asked.link.map(Box::new),
            selection: asked.selection,
            caller,
            interactive: person_at_window(caller),
            cause: None,
            connection: None,
        }
    }
}

/// Who called, as the daemon protocol says it.
pub(crate) fn caller(said: proto::PluginCaller) -> Caller {
    match said {
        proto::PluginCaller::Omni => Caller::Omni,
        proto::PluginCaller::Key => Caller::Key,
        proto::PluginCaller::Api => Caller::Api,
        proto::PluginCaller::Plugin => Caller::Plugin,
        proto::PluginCaller::Canvas => Caller::Canvas,
        proto::PluginCaller::Link => Caller::Link,
        proto::PluginCaller::Cli | proto::PluginCaller::Unspecified => Caller::Cli,
    }
}

pub(crate) fn said(caller: Caller) -> proto::PluginCaller {
    match caller {
        Caller::Omni => proto::PluginCaller::Omni,
        Caller::Key => proto::PluginCaller::Key,
        Caller::Cli => proto::PluginCaller::Cli,
        Caller::Api => proto::PluginCaller::Api,
        Caller::Plugin => proto::PluginCaller::Plugin,
        Caller::Canvas => proto::PluginCaller::Canvas,
        Caller::Link => proto::PluginCaller::Link,
        // Never carried to another machine, which is all this names a caller for.
        Caller::Hover => proto::PluginCaller::Unspecified,
    }
}

/// Whether a person at a window is there to answer for `caller`: the omni bar, a key, or a
/// canvas, whose page only runs while a window draws it.
pub(crate) fn person_at_window(caller: Caller) -> bool {
    matches!(caller, Caller::Omni | Caller::Key | Caller::Canvas | Caller::Link)
}

/// Why a canvas's page may not make this call, if it may not. The page chose the action, its
/// arguments and the pane acted on, so each is held to what a canvas is allowed here, whatever
/// the window that drew the page already checked.
fn refused_for_a_canvas(shared: &Shared, asked: &Invocation) -> Option<Reply> {
    if asked.action.starts_with("core.") {
        return Some(Reply::refused(format!(
            "{} is one of Zeno's own actions, and a canvas runs plugin actions only",
            asked.action
        )));
    }
    if asked.args_json.len() > CANVAS_ARGS_BYTES {
        return Some(Reply::refused(format!(
            "the action's arguments are {} bytes, over the {CANVAS_ARGS_BYTES} a canvas may pass",
            asked.args_json.len()
        )));
    }
    if asked.tab.is_some() {
        return Some(Reply::refused("a canvas cannot run a tab action"));
    }
    let Some(canvas) = &asked.caller_pane else {
        return Some(Reply::refused("an action run for a canvas names the canvas"));
    };
    if let Err(reason) = crate::messages::html_canvas(shared, canvas)
        && !crate::messages::linked_html_canvas(shared, canvas).is_some_and(|(canvas, _)| {
            canvas.opened_by.is_some_and(|opener| shared.lock().runs(&opener))
        })
    {
        return Some(reason);
    }
    let pane = asked.pane.as_ref()?;
    let resolved = {
        let session = shared.lock();
        session.resolve_pane_name(pane).map(|name| (session.runs(&name), name))
    };
    match resolved {
        Ok((true, _)) => None,
        Ok((false, name)) if shared.api.linked.holding(&name).is_some() => {
            Some(Reply::refused(format!("pane {pane} is on another machine than this canvas")))
        }
        Ok((false, _)) => Some(Reply::not_there(format!("no pane called {pane}"))),
        Err(reason) => Some(reason),
    }
}

fn matched_link(link: Option<&proto::PluginLinkClick>) -> Result<PluginLinkClick, Reply> {
    let Some(link) = link.filter(|link| !link.pane.is_empty() && !link.daemon.is_empty()) else {
        return Err(Reply::refused("a link action needs the clicked pane and its daemon"));
    };
    let Some(matched) = &link.matched else {
        return Err(Reply::refused("a link action needs its terminal match"));
    };
    if matched.encoded_len() > MAX_ACTION_ARGS_BYTES {
        return Err(Reply::refused("a link action's arguments exceed 64 KiB"));
    }
    Ok(PluginLinkClick {
        pane: PaneId::new(&link.pane),
        daemon: DaemonId::new(&link.daemon),
        text: matched.text.clone(),
        captures: matched.captures.iter().map(|capture| capture.value.clone()).collect(),
    })
}

/// The call that loads a link rule's preview.
pub(super) fn hover(asked: &proto::LoadLinkPreview) -> Result<Call, Reply> {
    Ok(Call { link: Some(matched_link(asked.link.as_ref())?), ..Call::from(Caller::Hover) })
}

/// The card a finished preview run answered with. The runtime has checked it already, its size
/// included; it is checked again as it becomes the wire's.
pub(super) fn loaded_preview(outcome: Outcome) -> Reply {
    if outcome.exit != 0 {
        return Reply::refused(outcome.stderr);
    }
    let card = outcome.json.map(|json| {
        let draft: DraftCard = serde_json::from_value(json).ok()?;
        overlay::validate_loaded_card(&draft, Limits::MOST_CARD_BYTES as usize).ok()
    });
    if let Some(None) = card {
        return Reply::refused("the plugin's card does not fit the protocol");
    }
    let card = card.flatten().as_ref().map(proto::overlay::card_to_wire);
    let loaded = proto::LinkPreviewLoaded { card };
    Reply {
        detail: Some(Box::new(proto::answer::Detail::LinkPreviewLoaded(loaded))),
        ..Reply::done()
    }
}

impl Invocation {
    fn link_click(&self) -> Result<Option<PluginLinkClick>, Reply> {
        if self.caller != Caller::Link {
            return if self.link.is_some() {
                Err(Reply::refused("link input needs a link caller"))
            } else {
                Ok(None)
            };
        }
        if self.action.starts_with("core.") {
            return Err(Reply::refused("terminal link rules run plugin actions only"));
        }
        if self.pane.is_some()
            || self.caller_pane.is_some()
            || self.tab.is_some()
            || !self.args_json.is_empty()
        {
            return Err(Reply::refused("a link supplies its clicked pane and match as input"));
        }
        matched_link(self.link.as_deref()).map(Some)
    }

    pub(crate) fn call(&self) -> Result<Call, Reply> {
        if self.action.is_empty() || self.action.len() > 128 {
            return Err(Reply::refused("an action name must be 1 to 128 bytes"));
        }
        if self.args_json.len() > ACTION_BYTES {
            return Err(Reply::refused("action arguments exceed 1 MiB"));
        }
        if self.selection.as_ref().is_some_and(|text| text.len() > MOST_SELECTION_BYTES) {
            return Err(Reply::refused("the selected text is over 256 KiB"));
        }
        let mut call = Call::from(self.caller);
        call.selection.clone_from(&self.selection);
        call.link = self.link_click()?;
        if !self.args_json.is_empty() {
            call.args = serde_json::from_str(&self.args_json).map_err(|error| {
                Reply::refused(format!("action arguments need a JSON object: {error}"))
            })?;
        }
        call.pane.clone_from(&self.pane);
        call.caller_pane.clone_from(&self.caller_pane);
        call.tab.clone_from(&self.tab);
        call.window = self.window.as_deref().cloned();
        call.interactive = self.interactive;
        Ok(call)
    }
}

fn checked_workspace_action(
    shared: &Shared,
    asked: &Invocation,
    window: &ActionWindow,
) -> Result<(), Reply> {
    if !matches!(asked.caller, Caller::Key | Caller::Omni)
        || asked.pane.is_some()
        || asked.caller_pane.is_some()
        || asked.tab.is_some()
        || asked.link.is_some()
        || shared.lock().workspace().is_none()
    {
        return Err(Reply::refused("the workstation action needs a window on its workstation"));
    }
    crate::session::valid_name("window", window.id.as_str()).map_err(Reply::refused)?;
    if let Some(pane) = &window.pane {
        crate::session::valid_name("pane", pane.as_str()).map_err(Reply::refused)?;
        if window.tab.is_none() {
            return Err(Reply::refused("a workstation action's pane needs its tab and daemon"));
        }
    }
    if let Some(tab) = &window.tab {
        crate::session::valid_name("tab", tab.id.as_str()).map_err(Reply::refused)?;
        crate::session::valid_name("daemon", tab.daemon.as_str()).map_err(Reply::refused)?;
    }
    Ok(())
}

pub(crate) fn control(shared: &Shared, mut asked: Invocation) -> Reply {
    if let Some(window) = &asked.window
        && let Err(reason) = checked_workspace_action(shared, &asked, window)
    {
        return reason;
    }
    if asked.caller == Caller::Canvas
        && let Some(reason) = refused_for_a_canvas(shared, &asked)
    {
        return reason;
    }
    if let Some(tab) = &asked.tab {
        if !asked.interactive || asked.pane.is_some() || tab.daemon.as_str().is_empty() {
            return Reply::refused("a tab action needs a window and a tab with a daemon");
        }
        if !shared.lock().holds_tab(tab.id.as_str()) {
            return Reply::not_there(format!("no tab {} on this daemon", tab.id));
        }
    }
    // The pane in a link is context for the workstation handler, even if a peer runs it.
    if let Some(pane) = &asked.pane
        && asked.caller != Caller::Link
    {
        // A pane another machine runs is carried there, even where this daemon can name it.
        let name = {
            let session = shared.lock();
            session.resolve_pane_name(pane).and_then(|name| {
                if session.runs(&name) {
                    Ok(name)
                } else {
                    Err(Reply::not_there(format!("no pane {name} on this daemon")))
                }
            })
        };
        match name {
            Ok(name) => asked.pane = Some(name),
            Err(reason) => {
                let Some(answer) = crate::api::carry_plugin_action(shared, &asked) else {
                    return reason;
                };
                if answer.outcome() == api::Outcome::Unknown {
                    return Reply::refused(format!(
                        "{}{}",
                        proto::PLUGIN_ACTION_UNKNOWN,
                        answer.reason
                    ));
                }
                match answer.detail {
                    Some(api::answer::Detail::PluginActionOutcome(outcome)) => {
                        return Reply {
                            detail: Some(Box::new(proto::answer::Detail::PluginActionOutcome(
                                proto::PluginActionOutcome {
                                    stdout: outcome.stdout,
                                    stderr: outcome.stderr,
                                    exit: outcome.exit,
                                    json: outcome.json,
                                },
                            ))),
                            ..Reply::done()
                        };
                    }
                    _ => return Reply::refused(answer.reason),
                }
            }
        }
    }
    if asked.interactive
        && let Some(connection) = asked.connection
    {
        shared.plugins.may_ask_over(connection.id);
    }
    ask(shared, Asked::RunAction(Box::new(asked)))
}

/// Runs an action, or resumes one with the person's answer. One the plugins' thread does not
/// answer in time may still run, so it is reported as unknown rather than refused.
pub(crate) fn ask(shared: &Shared, asked: Asked) -> Reply {
    let answer = shared.plugins.ask(asked);
    if super::answer_timed_out(&answer.reason) {
        return Reply::refused(format!("{}{}", proto::PLUGIN_ACTION_UNKNOWN, answer.reason));
    }
    answer
}

pub(super) fn outcome(outcome: Outcome) -> proto::PluginActionOutcome {
    outcome_within(outcome, ACTION_BYTES, "the plugin action's output exceeds 1 MiB")
}

/// What a script given to the daemon ran to. The runtime cuts what a script prints at 1 MiB
/// and says so in a line after it, so the whole answer gets room for that and for what the
/// script returned.
pub(super) fn script_outcome(outcome: Outcome) -> proto::PluginActionOutcome {
    outcome_within(outcome, 4 * ACTION_BYTES, "what the script printed and returned exceeds 4 MiB")
}

fn outcome_within(
    outcome: Outcome,
    most_bytes: usize,
    too_much: &str,
) -> proto::PluginActionOutcome {
    let json = outcome.json.map(|json| json.to_string());
    if outcome.stdout.len() + outcome.stderr.len() + json.as_ref().map_or(0, String::len)
        > most_bytes
    {
        return proto::PluginActionOutcome {
            exit: 1,
            stderr: too_much.to_string(),
            ..Default::default()
        };
    }
    proto::PluginActionOutcome {
        stdout: outcome.stdout,
        stderr: outcome.stderr,
        exit: outcome.exit,
        json,
    }
}

pub(super) fn prompt(prompt: zeno_lua::prompt::Prompt) -> proto::PluginPrompt {
    use proto::plugin_prompt::Asks;
    proto::PluginPrompt {
        id: prompt.id,
        plugin: if prompt.layer == Layer::Builtin {
            String::new()
        } else {
            prompt.plugin.to_string()
        },
        title: prompt.asks.title,
        asks: Some(match prompt.asks.kind {
            PluginAsks::Pick(pick) => Asks::Pick(pick_to_wire(pick)),
            PluginAsks::Input { placeholder } => Asks::Input(proto::PluginInput { placeholder }),
            PluginAsks::Confirm(confirm) => Asks::Confirm(proto::PluginConfirm {
                markdown: confirm.markdown,
                label: confirm.label,
                tone: proto::overlay::tone_to_wire(confirm.tone).into(),
                type_to_confirm: confirm.type_to_confirm,
            }),
        }),
    }
}

fn pick_to_wire(pick: Pick) -> proto::PluginPick {
    // A window from before 1.30 reads names alone.
    if pick.is_plain() {
        let options = pick.options.into_iter().map(|option| option.id).collect();
        return proto::PluginPick { options, ..Default::default() };
    }
    let choices = pick
        .options
        .into_iter()
        .map(|option| proto::PluginPickOption {
            id: option.id,
            label: option.label,
            detail: option.detail,
            section: option.section,
            selected: option.selected,
        })
        .collect();
    proto::PluginPick { options: Vec::new(), choices, multiple: pick.multiple }
}

/// The first protocol minor whose window can show a question.
pub(super) fn shown_since(asks: &PluginAsks) -> u32 {
    match asks {
        PluginAsks::Input { .. } => 0,
        PluginAsks::Pick(pick) if pick.is_plain() => 0,
        PluginAsks::Pick(_) => proto::version::PLUGIN_PICK_CHOICES,
        PluginAsks::Confirm(_) => proto::version::PLUGIN_CONFIRMS,
    }
}

/// Takes out of every menu each action whose `when` a window of protocol `minor` would read only
/// part of. It stays in the catalog, so that a key bound to it still runs it.
pub(crate) fn hide_unreadable(actions: &mut proto::PluginActions, minor: u32) {
    if minor >= proto::version::PANE_FILTERS {
        return;
    }
    for action in &mut actions.actions {
        if action.when.as_ref().is_some_and(|when| !when.is_whole_before_filters()) {
            action.menus = Some(proto::PluginActionStrings::default());
        }
    }
}

/// What the person said, or none when they dismissed the question.
pub(super) fn reply(asked: &proto::AnswerPluginPrompt) -> Option<PluginReply> {
    if asked.confirmed {
        return Some(PluginReply::Confirmed { typed: asked.answer.clone().unwrap_or_default() });
    }
    if let Some(picked) = &asked.picked {
        return Some(PluginReply::Picked(picked.ids.clone()));
    }
    asked.answer.clone().map(PluginReply::Text)
}

/// `home` is this machine's, which a window on another cannot know.
pub(super) fn describe(spec: ActionSpec, home: &str) -> proto::PluginActionSpec {
    let pane = match spec.pane {
        PaneUse::None => proto::PluginPaneUse::None,
        PaneUse::Optional => proto::PluginPaneUse::Optional,
        PaneUse::Required => proto::PluginPaneUse::Required,
    };
    let args = spec.args.into_iter().map(describe_param).collect();
    proto::PluginActionSpec {
        id: spec.id,
        title: spec.title,
        pane: pane.into(),
        args,
        interactive: spec.interactive,
        menus: Some(proto::PluginActionStrings {
            values: spec.menus.into_iter().map(|menu| menu.as_str().to_owned()).collect(),
        }),
        when: spec.when.map(|filter| filter.at_home(home).into()),
        run_on: Some(spec.run_on.as_str().to_owned()),
    }
}

pub(super) fn describe_param(param: Param) -> proto::PluginParam {
    proto::PluginParam {
        name: param.name,
        r#type: param.kind.as_str().to_string(),
        values: param.values,
        required: param.required,
        default_json: param.default.map(|json| json.to_string()),
        help: param.help,
        repeatable: param.repeatable,
        variadic: param.variadic,
    }
}

#[cfg(test)]
mod tests {
    use zeno_lua::host::PluginId;
    use zeno_lua::prompt::{Asks, Prompt};

    use super::*;

    #[test]
    fn a_question_names_its_plugin_unless_zeno_ships_it() {
        let asked = |layer| {
            prompt(Prompt {
                id: 1,
                plugin: PluginId::new("tour").expect("a plugin id"),
                layer,
                asks: Asks {
                    title: "Start again?".into(),
                    kind: PluginAsks::Pick(Pick::one_of(["yes".into()])),
                },
            })
            .plugin
        };
        assert_eq!(asked(Layer::Builtin), "");
        assert_eq!(asked(Layer::User), "tour");
    }
}
