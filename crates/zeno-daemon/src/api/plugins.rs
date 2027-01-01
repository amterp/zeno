//! Plugin publications and the PLUGINS subscription topic.

use std::collections::BTreeMap;
use std::time::Duration;

use zeno_api as api;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::telemetry::TelemetryEvent;
use zeno_core::telemetry::event::{ActionRef, CoreAction, Outcome};
use zeno_lua::host::{Clock, PluginId, Publication, RecordPane, Refused, World, caps};

use super::hub::Joining;
use super::{Api, Cause};

#[derive(Debug, Default)]
pub(super) struct Publications {
    plugins: BTreeMap<PluginId, Published>,
    size_bytes: usize,
}

#[derive(Debug, Default)]
struct Published {
    records: BTreeMap<RecordKey, Held>,
    size_bytes: usize,
    rate: caps::PublicationRate,
    last_refusal: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    namespace: String,
    key: String,
    pane: Option<String>,
}

#[derive(Debug)]
struct Held {
    record: api::PluginRecord,
    size_bytes: usize,
    visible: bool,
}

impl Api {
    pub(super) fn join_plugins(&self, joining: &Joining, snapshot: &mut api::Snapshot) {
        let published = poison::lock(&self.publications, "daemon.api.plugins");
        snapshot.plugin_records = published
            .plugins
            .values()
            .flat_map(|plugin| plugin.records.values())
            .filter(|held| held.visible)
            .map(|held| held.record.clone())
            .collect();
        self.join(joining, api::Topic::Plugins);
    }

    pub(crate) fn plugin_publication(
        &self,
        plugin: &PluginId,
        publication: Publication,
        clock: &dyn Clock,
        restore: bool,
        visible: bool,
        cause: Option<&Cause>,
    ) -> Result<(), Refused> {
        caps::check(&publication)?;
        let mut book = poison::lock(&self.publications, "daemon.api.plugins");
        let mut total_bytes = book.size_bytes;
        let published = book.plugins.entry(plugin.clone()).or_default();
        let now = clock.monotonic();
        let result = match publication {
            Publication::Decoration { .. } | Publication::Tag { .. } => Ok(None),
            Publication::Event { namespace, name, pane, value, at_ms } => {
                let value = api_value(&value)?;
                published.rate.take(true, now).map(|()| {
                    Some(api::event::Event::PluginEvent(api::PluginEvent {
                        source: Some(self.source()),
                        plugin: plugin.to_string(),
                        namespace,
                        name,
                        pane,
                        value: Some(value),
                        at_ms,
                    }))
                })
            }
            Publication::Record { namespace, key, pane, value, durable, set_at_ms } => {
                let key = RecordKey { namespace, key, pane };
                let record = value
                    .as_ref()
                    .map(|value| Held::new(self, plugin, &key, value, durable, visible, set_at_ms))
                    .transpose()?;
                let rate = if restore { Ok(()) } else { published.rate.take(false, now) };
                rate.and_then(|()| published.set(key, record, &mut total_bytes, set_at_ms))
            }
        };
        match result {
            Ok(event) => {
                book.size_bytes = total_bytes;
                if let Some(event) = event {
                    self.publish(api::Topic::Plugins, cause, || event);
                }
                Ok(())
            }
            Err(reason) => {
                if published
                    .last_refusal
                    .is_none_or(|last| now.saturating_sub(last) >= Duration::from_mins(1))
                {
                    published.last_refusal = Some(now);
                    log::warn(
                        "plugin.rate_limited",
                        fields! {
                            "plugin" => plugin.as_str(),
                            "reason" => reason.reason,
                            "impact" => "the plugin's publication was refused",
                            "check" => "the plugin's record and event sizes and publication rate",
                        },
                    );
                }
                Err(reason)
            }
        }
    }

    pub(crate) fn remove_plugin_records(&self, plugin: &PluginId, at_ms: u64) {
        let mut book = poison::lock(&self.publications, "daemon.api.plugins");
        if let Some(published) = book.plugins.remove(plugin) {
            book.size_bytes -= published.size_bytes;
            for held in published.records.into_values().filter(|held| held.visible) {
                self.publish(api::Topic::Plugins, None, || held.removed(at_ms));
            }
        }
    }

    pub(crate) fn plugin_pane_records(
        &self,
        plugin: &PluginId,
        pane: &str,
        state: RecordPane,
        at_ms: u64,
    ) {
        let mut book = poison::lock(&self.publications, "daemon.api.plugins");
        let Some(published) = book.plugins.get_mut(plugin) else { return };
        let released_bytes =
            self.update_panes(published, at_ms, |id| (id == pane).then_some(state));
        book.size_bytes -= released_bytes;
    }

    pub(crate) fn reconcile_plugin_records(&self, world: &World, at_ms: u64) {
        let state = |pane: &str| {
            Some(if world.panes.iter().any(|open| open.record.pane == pane && open.owned) {
                RecordPane::Open
            } else if world.closed.iter().any(|closed| closed.record.pane == pane) {
                RecordPane::Closed
            } else {
                RecordPane::Forgotten
            })
        };
        let mut book = poison::lock(&self.publications, "daemon.api.plugins");
        let released_bytes: usize = book
            .plugins
            .values_mut()
            .map(|published| self.update_panes(published, at_ms, state))
            .sum();
        book.size_bytes -= released_bytes;
    }

    /// Shows, hides or drops a plugin's records by what became of their panes. Answers how many
    /// bytes were dropped.
    fn update_panes(
        &self,
        published: &mut Published,
        at_ms: u64,
        state: impl Fn(&str) -> Option<RecordPane>,
    ) -> usize {
        let mut released_bytes = 0;
        published.records.retain(|key, held| {
            let Some(state) = key.pane.as_deref().and_then(&state) else { return true };
            let visible = state == RecordPane::Open;
            if held.visible != visible {
                self.publish(api::Topic::Plugins, None, || {
                    if visible {
                        api::event::Event::PluginRecordSet(held.record.clone())
                    } else {
                        held.removed(at_ms)
                    }
                });
                held.visible = visible;
            }
            let keep = visible || (held.record.durable && state == RecordPane::Closed);
            if !keep {
                released_bytes += held.size_bytes;
            }
            keep
        });
        published.size_bytes -= released_bytes;
        released_bytes
    }
}

impl Published {
    fn set(
        &mut self,
        key: RecordKey,
        record: Option<Held>,
        total_bytes: &mut usize,
        at_ms: u64,
    ) -> Result<Option<api::event::Event>, Refused> {
        let before = self.records.get(&key);
        let count =
            self.records.len() - usize::from(before.is_some()) + usize::from(record.is_some());
        let released_bytes = before.map_or(0, |held| held.size_bytes);
        let added_bytes = record.as_ref().map_or(0, |held| held.size_bytes);
        let own_bytes = self.size_bytes - released_bytes + added_bytes;
        let all_bytes = *total_bytes - released_bytes + added_bytes;
        caps::check_record_usage(count, own_bytes)?;
        if all_bytes > caps::RECORD_BYTES_PER_DAEMON {
            return Err(Refused::because("records_full"));
        }
        self.size_bytes = own_bytes;
        *total_bytes = all_bytes;
        let event = match &record {
            Some(held) if held.visible => {
                Some(api::event::Event::PluginRecordSet(held.record.clone()))
            }
            _ => before.filter(|held| held.visible).map(|held| held.removed(at_ms)),
        };
        if let Some(held) = record {
            self.records.insert(key, held);
        } else {
            self.records.remove(&key);
        }
        Ok(event)
    }
}

impl Held {
    fn new(
        api: &Api,
        plugin: &PluginId,
        key: &RecordKey,
        value: &serde_json::Value,
        durable: bool,
        visible: bool,
        set_at_ms: u64,
    ) -> Result<Held, Refused> {
        let size_bytes = caps::record_bytes(
            plugin.as_str(),
            &key.namespace,
            &key.key,
            key.pane.as_deref(),
            caps::bytes(value),
        );
        Ok(Held {
            record: api::PluginRecord {
                source: Some(api.source()),
                plugin: plugin.to_string(),
                namespace: key.namespace.clone(),
                key: key.key.clone(),
                pane: key.pane.clone(),
                value: Some(api_value(value)?),
                durable,
                set_at_ms,
            },
            size_bytes,
            visible,
        })
    }

    fn removed(&self, at_ms: u64) -> api::event::Event {
        api::event::Event::PluginRecordRemoved(api::PluginRecordRemoved {
            source: self.record.source.clone(),
            plugin: self.record.plugin.clone(),
            namespace: self.record.namespace.clone(),
            key: self.record.key.clone(),
            pane: self.record.pane.clone(),
            at_ms,
        })
    }
}

fn api_value(value: &serde_json::Value) -> Result<api::Value, Refused> {
    api::Value::try_from(value).map_err(|_| Refused::because("invalid_value"))
}

/// Who called an action or a command a connection asks for: a program, unless the connection is
/// another machine's daemon carrying a call it said the caller of.
fn called_by(
    caller: &super::Caller,
    correlation: &str,
    caller_pane: Option<String>,
) -> (zeno_lua::runtime::Caller, Option<String>, bool) {
    use crate::plugins::actions;
    match caller.carried.as_ref().and_then(|carried| carried.take(correlation)) {
        Some(carried) => {
            (actions::caller(carried.caller()), carried.caller_pane, carried.interactive)
        }
        None => (zeno_lua::runtime::Caller::Api, caller_pane, false),
    }
}

/// Why a plugin's `action` cannot run for a caller that is a person at a window or not, if it
/// cannot: no such action in the catalog, or one only a person at a window may run.
fn unrunnable(
    shared: &crate::session::Shared,
    action: &str,
    interactive: bool,
) -> Option<(api::Refusal, String)> {
    let needs_window = || {
        (
            api::Refusal::NeedsWindow,
            format!(
                "{action} asks the person at a window, so only they can run it, from the omni \
                 bar or a key; nothing was run"
            ),
        )
    };
    let listed = match plugin_actions(shared) {
        Ok(listed) => listed,
        Err(why) => return Some((api::Refusal::Unavailable, format!("{why}; nothing was run"))),
    };
    match listed.into_iter().find(|listed| listed.id == action) {
        None => Some((
            api::Refusal::NoAction,
            format!("no action in the catalog is {action}; plugin.list_actions names them"),
        )),
        Some(listed) if listed.interactive && !interactive => Some(needs_window()),
        Some(_) => None,
    }
}

/// This daemon's plugins' actions, as its worker has them, or why they cannot be read now:
/// plugins not yet started, or a worker too busy to answer. Either passes, so asking again is
/// safe, and neither means an action does not exist.
fn plugin_actions(
    shared: &crate::session::Shared,
) -> Result<Vec<zeno_daemon_proto::PluginActionSpec>, String> {
    if !shared.plugins.started() {
        return Err("this daemon's plugins have not started yet; ask again in a moment".into());
    }
    let reply = shared.plugins.ask(crate::plugins::Asked::ListActions);
    match reply.detail.map(|detail| *detail) {
        Some(zeno_daemon_proto::answer::Detail::PluginActions(listed)) => Ok(listed.actions),
        _ => Err(format!("this daemon's plugins did not list their actions: {}", reply.reason)),
    }
}

/// The catalog: Zeno's own actions, which a window runs, then this daemon's plugins'.
pub(super) fn list_actions(
    shared: &crate::session::Shared,
    caller: &super::Caller,
    correlation: String,
) {
    let core = zeno_core::input::Action::catalog().into_iter().map(|action| api::PluginAction {
        id: action.id,
        title: action.title,
        arguments: Vec::new(),
        takes_pane: action.takes_pane,
        needs_window: action.needs_window,
        ..api::PluginAction::default()
    });
    let listed = match plugin_actions(shared) {
        Ok(listed) => listed,
        Err(why) => {
            let refused = super::refused(correlation, api::Refusal::Unavailable, why);
            return shared.api.answer(caller.connection, refused);
        }
    };
    let plugins = listed.into_iter().map(|spec| {
        let takes_pane = spec.pane() != zeno_daemon_proto::PluginPaneUse::None;
        let listed = zeno_core::input::CatalogAction::plugin(
            &spec.id,
            &spec.title,
            "",
            takes_pane,
            spec.interactive,
        );
        api::PluginAction {
            id: listed.id,
            title: listed.title,
            arguments: spec
                .args
                .into_iter()
                .map(|param| api::PluginActionArgument {
                    name: param.name,
                    r#type: param.r#type,
                    values: param.values,
                    required: param.required,
                    help: param.help,
                })
                .collect(),
            takes_pane: listed.takes_pane,
            needs_window: listed.needs_window,
            menus: spec.menus.map(|list| api::PluginActionStrings { values: list.values }),
            when: spec.when.map(when),
            run_on: spec.run_on,
        }
    });
    let answer = api::Answer {
        correlation,
        outcome: api::Outcome::Done.into(),
        detail: Some(api::answer::Detail::PluginActions(api::PluginActions {
            actions: core.chain(plugins).collect(),
        })),
        ..api::Answer::default()
    };
    shared.api.answer(caller.connection, answer);
}

fn when(when: zeno_daemon_proto::PluginActionWhen) -> api::PluginActionWhen {
    let strings = |list: zeno_daemon_proto::PluginActionStrings| api::PluginActionStrings {
        values: list.values,
    };
    api::PluginActionWhen {
        r#type: when.r#type.map(strings),
        content: when.content,
        harness: when.harness.map(strings),
        state: when.state.map(strings),
        floating: when.floating,
        hidden: when.hidden,
        quiet: when.quiet,
        daemon: when.daemon,
        has_decoration: when.has_decoration,
        owned: when.owned,
        directory: when.directory,
        parent: when.parent,
        helper: when.helper,
        tag: when.tag,
        selection: when.selection,
        alternatives: when.alternatives.into_iter().map(self::when).collect(),
    }
}

/// Why a program cannot have a window run the core `action`, if it cannot: one that opens a field
/// or a dialog for the person, or one about a pane that names none.
fn core_unrunnable(
    action: zeno_core::input::Action,
    id: &str,
    pane: Option<&str>,
) -> Option<(api::Refusal, String)> {
    if action.needs_window() {
        return Some((
            api::Refusal::NeedsWindow,
            format!(
                "{id} opens a field or a dialog for the person at a window, so only they can run \
                 it; nothing was run"
            ),
        ));
    }
    if action.takes_pane() && pane.is_none() {
        return Some((
            api::Refusal::Invalid,
            format!(
                "{id} acts on a pane and none was named, and a program's action never falls to \
                 the pane the person has in front of them; name it in `pane`. Nothing was run"
            ),
        ));
    }
    None
}

/// What a request to run an action runs: a core action, in a window, or a plugin's.
enum Run {
    Core { action: String, args_json: String, pane: Option<String> },
    Plugin(crate::plugins::actions::Invocation),
}

pub(super) fn run_action(
    shared: &crate::session::Shared,
    caller: &super::Caller,
    correlation: String,
    asked: api::RunPluginAction,
) {
    use crate::plugins::{Asked, actions::Invocation, answer_timed_out};
    use zeno_daemon_proto::RunCoreAction;

    let (who, caller_pane, interactive) =
        called_by(caller, &correlation, asked.caller_pane.clone());
    let reply = (|| {
        let pane = {
            let session = shared.lock();
            if let Some(why) = session.unavailable() {
                return Err((api::Refusal::Unavailable, why.to_string()));
            }
            if caller.reach == super::hub::Reach::OwnOnly
                && asked.pane.as_deref().is_none_or(str::is_empty)
            {
                return Err((
                    api::Refusal::Invalid,
                    "a linked daemon must name a pane owned here".to_string(),
                ));
            }
            asked
                .pane
                .as_deref()
                .map(|pane| session.resolve_pane_name(pane))
                .transpose()
                .map_err(|reply| (api::Refusal::NotFound, reply.reason))?
        };
        if let Some(core) = zeno_core::input::Action::parse_catalog(&asked.action) {
            // An empty pane is none here, or the window would act on the one in front of the
            // person. A plugin's runtime judges an empty pane itself.
            let pane = pane.filter(|pane| !pane.is_empty());
            if let Some(refused) = core_unrunnable(core, &asked.action, pane.as_deref()) {
                return Err(refused);
            }
            return Ok(Run::Core { action: asked.action, args_json: asked.args_json, pane });
        }
        if let Some(refused) = unrunnable(shared, &asked.action, interactive) {
            return Err(refused);
        }
        Ok(Run::Plugin(Invocation {
            action: asked.action,
            args_json: asked.args_json,
            pane,
            caller_pane,
            tab: None,
            window: None,
            link: None,
            selection: None,
            caller: who,
            interactive,
            connection: None,
            cause: Some(Cause { connection: caller.connection, correlation: correlation.clone() }),
        }))
    })();
    let answer = match reply {
        Err((refusal, reason)) => super::refused(correlation, refusal, reason),
        Ok(Run::Core { action, args_json, pane }) => {
            let ask = RunCoreAction { action, args_json, pane, ..Default::default() };
            let core = zeno_core::input::Action::parse_catalog(&ask.action);
            let answer = run_in_window(shared, correlation, ask);
            if let (Some(core), Some(source)) = (core, crate::plugins::usage::source(who)) {
                shared.telemetry.record(TelemetryEvent::Action {
                    action: ActionRef::Core(CoreAction(core)),
                    source,
                    outcome: match answer.outcome() {
                        api::Outcome::Unknown => None,
                        api::Outcome::Done => Some(Outcome::Ok),
                        _ => Some(Outcome::Refused),
                    },
                    pane_kind: None,
                });
            }
            answer
        }
        Ok(Run::Plugin(invocation)) => {
            let reply = shared.plugins.ask(Asked::RunAction(Box::new(invocation)));
            match reply.detail.map(|detail| *detail) {
                Some(zeno_daemon_proto::answer::Detail::PluginActionOutcome(outcome)) => {
                    api::Answer {
                        correlation,
                        outcome: api::Outcome::Done.into(),
                        detail: Some(api::answer::Detail::PluginActionOutcome(
                            api::PluginActionOutcome {
                                stdout: outcome.stdout,
                                stderr: outcome.stderr,
                                exit: outcome.exit,
                                json: outcome.json,
                            },
                        )),
                        ..api::Answer::default()
                    }
                }
                _ if answer_timed_out(&reply.reason) => api::Answer {
                    correlation,
                    outcome: api::Outcome::Unknown.into(),
                    reason: reply.reason,
                    ..api::Answer::default()
                },
                _ => super::refused(correlation, api::Refusal::Unspecified, reply.reason),
            }
        }
    };
    shared.api.answer(caller.connection, answer);
}

/// Hands a program's core action to an app attached to this daemon and answers with what its
/// window did. With none attached it is refused NEEDS_WINDOW, as no window can run it.
fn run_in_window(
    shared: &crate::session::Shared,
    correlation: String,
    ask: zeno_daemon_proto::RunCoreAction,
) -> api::Answer {
    use crate::core_actions::{CoreActions, Heard};
    use zeno_daemon_proto::CoreActionEnding as Ending;

    let action = ask.action.clone();
    // Handed under the session lock, so a runner leaving is either seen here or ends the ask.
    let handed = {
        let session = shared.lock();
        let Some(runner) = session.core_action_runner() else {
            drop(session);
            let reason = format!(
                "{action} runs in a Zeno window, and none is attached to this daemon; nothing \
                 was run"
            );
            return super::refused(correlation, api::Refusal::NeedsWindow, reason);
        };
        CoreActions::hand(&session.core_actions, &runner, ask)
    };
    let Some(handed) = handed else {
        let reason = format!(
            "the Zeno window attached to this daemon could not be sent {action}, as its \
             connection had closed or fallen behind; nothing was run, and asking again is safe"
        );
        return super::refused(correlation, api::Refusal::Unavailable, reason);
    };
    let unknown = |reason: String| api::Answer {
        correlation: correlation.clone(),
        outcome: api::Outcome::Unknown.into(),
        reason,
        ..api::Answer::default()
    };
    match handed.wait() {
        Heard::Ran(ran) => match ran.ending() {
            Ending::Ran => api::Answer {
                correlation,
                outcome: api::Outcome::Done.into(),
                detail: Some(api::answer::Detail::PluginActionOutcome(api::PluginActionOutcome {
                    stdout: ran.stdout,
                    stderr: String::new(),
                    exit: 0,
                    json: None,
                })),
                ..api::Answer::default()
            },
            Ending::Refused => super::refused(correlation, api::Refusal::Unspecified, ran.reason),
            Ending::NoWindow => super::refused(correlation, api::Refusal::NeedsWindow, ran.reason),
            Ending::Unanswered => unknown(ran.reason),
            Ending::Unspecified => unknown(format!(
                "the window answered {action} with an ending this daemon does not know, so it may \
                 have run; a window newer than this daemon is the likely cause"
            )),
        },
        // A picture answers only a picture's ask, so this is the window having left.
        Heard::RunnerLeft
        | Heard::Screenshot(_)
        | Heard::WindowScreenshot(_)
        | Heard::Scrolled(_)
        | Heard::Window(_) => unknown(format!(
            "the Zeno window running {action} closed its connection before saying what it did, \
             so it may have run"
        )),
        Heard::TimedOut => unknown(format!(
            "the Zeno window running {action} did not say what it did within {} ms, so it may \
             have run; the window may be stuck",
            crate::core_actions::CORE_ACTION_WAIT.as_millis()
        )),
    }
}

/// Carries an action the window or the CLI asked for to the daemon that runs its pane, saying
/// who called it.
pub(crate) fn carry_plugin_action(
    shared: &crate::session::Shared,
    asked: &crate::plugins::actions::Invocation,
) -> Option<api::Answer> {
    let pane = asked.pane.as_ref()?;
    let reaching = shared.api.linked.holding(pane)?;
    let request = api::Request {
        correlation: String::new(),
        request: Some(api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
                action: asked.action.clone(),
                args_json: asked.args_json.clone(),
                pane: Some(pane.clone()),
                caller_pane: asked.caller_pane.clone(),
            })),
        })),
    };
    let carried = carried(asked.caller, asked.caller_pane.clone(), asked.interactive);
    Some(super::carrying::carry_as(0, "", request, "plugin.run_action", &reaching, Some(carried)))
}

fn carried(
    caller: zeno_lua::runtime::Caller,
    caller_pane: Option<String>,
    interactive: bool,
) -> zeno_daemon_proto::CarriedAction {
    zeno_daemon_proto::CarriedAction {
        caller: crate::plugins::actions::said(caller).into(),
        caller_pane,
        interactive,
    }
}

pub(super) fn run_command(
    shared: &crate::session::Shared,
    caller: &super::Caller,
    correlation: String,
    asked: api::RunPluginCommand,
) {
    use crate::plugins::{Asked, answer_timed_out, commands};

    // Taken first, so a refusal leaves no carried call behind for the channel to hold.
    let (who, caller_pane, _) = called_by(caller, &correlation, asked.caller_pane.clone());
    if let Some(why) = shared.lock().unavailable() {
        let answer = super::refused(correlation, api::Refusal::Unavailable, why);
        return shared.api.answer(caller.connection, answer);
    }
    let own_only = caller.reach == super::hub::Reach::OwnOnly;
    let mut invocation = commands::Invocation {
        argv: asked.argv,
        cwd: asked.cwd,
        caller_pane,
        target: asked.pane,
        json: asked.json,
        caller: who,
        cause: Some(Cause { connection: caller.connection, correlation: correlation.clone() }),
    };
    let reply = commands::resolve(shared, &mut invocation, own_only);
    if reply.is_ok()
        && !own_only
        && let Some(answer) =
            forward_command(shared, &invocation, caller.connection, &caller.client, &correlation)
    {
        return shared.api.answer(caller.connection, answer);
    }
    let reply = reply.and_then(|()| commands::check_local_target(shared, &invocation));
    let answer = match reply {
        Ok(()) => {
            let reply = shared.plugins.ask(Asked::RunCommand(invocation));
            match reply.detail.map(|detail| *detail) {
                Some(zeno_daemon_proto::answer::Detail::PluginCommandOutcome(outcome)) => {
                    api::Answer {
                        correlation,
                        outcome: api::Outcome::Done.into(),
                        detail: Some(api::answer::Detail::PluginCommandOutcome(
                            api::PluginActionOutcome {
                                stdout: outcome.stdout,
                                stderr: outcome.stderr,
                                exit: outcome.exit,
                                json: outcome.json,
                            },
                        )),
                        ..api::Answer::default()
                    }
                }
                _ if answer_timed_out(&reply.reason) => api::Answer {
                    correlation,
                    outcome: api::Outcome::Unknown.into(),
                    reason: reply.reason,
                    ..api::Answer::default()
                },
                _ => super::refused(correlation, api::Refusal::Unspecified, reply.reason),
            }
        }
        Err(reply) => super::refused(correlation, api::Refusal::Invalid, reply.reason),
    };
    shared.api.answer(caller.connection, answer);
}

pub(crate) fn carry_plugin_command(
    shared: &crate::session::Shared,
    asked: &crate::plugins::commands::Invocation,
) -> Option<api::Answer> {
    forward_command(shared, asked, 0, "", "")
}

fn forward_command(
    shared: &crate::session::Shared,
    asked: &crate::plugins::commands::Invocation,
    connection: u64,
    client: &str,
    correlation: &str,
) -> Option<api::Answer> {
    let pane = asked.target.as_ref()?;
    let reaching = shared.api.linked.holding(pane)?;
    let request = api::Request {
        correlation: correlation.to_owned(),
        request: Some(api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
                argv: asked.argv.clone(),
                cwd: asked.cwd.clone(),
                pane: Some(pane.clone()),
                json: asked.json,
                caller_pane: asked.caller_pane.clone(),
            })),
        })),
    };
    let carried = carried(asked.caller, asked.caller_pane.clone(), false);
    Some(super::carrying::carry_as(
        connection,
        client,
        request,
        "plugin.run_command",
        &reaching,
        Some(carried),
    ))
}
