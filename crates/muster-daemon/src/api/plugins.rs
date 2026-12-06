//! Plugin publications and the PLUGINS subscription topic.

use std::collections::BTreeMap;
use std::time::Duration;

use muster_api as api;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{Clock, PluginId, Publication, RecordPane, Refused, World, caps};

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
            Publication::Decoration { .. } => Ok(None),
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

    pub(crate) fn plugin_pane_records(&self, pane: &str, state: RecordPane, at_ms: u64) {
        self.update_plugin_panes(at_ms, |id| (id == pane).then_some(state));
    }

    pub(crate) fn reconcile_plugin_records(&self, world: &World, at_ms: u64) {
        self.update_plugin_panes(at_ms, |pane| {
            Some(if world.panes.iter().any(|open| open.id == pane && open.owned) {
                RecordPane::Open
            } else if world.closed.iter().any(|closed| closed == pane) {
                RecordPane::Closed
            } else {
                RecordPane::Forgotten
            })
        });
    }

    fn update_plugin_panes(&self, at_ms: u64, state: impl Fn(&str) -> Option<RecordPane>) {
        let mut book = poison::lock(&self.publications, "daemon.api.plugins");
        let mut released_bytes = 0;
        for published in book.plugins.values_mut() {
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
                    published.size_bytes -= held.size_bytes;
                }
                keep
            });
        }
        book.size_bytes -= released_bytes;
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

pub(super) fn run_action(
    shared: &crate::session::Shared,
    caller: &super::Caller,
    correlation: String,
    asked: api::RunPluginAction,
) {
    use crate::plugins::{ASK_TIMED_OUT, Asked, actions::Invocation};

    let reply = (|| {
        let session = shared.lock();
        if let Some(why) = session.unavailable() {
            return Err((api::Refusal::Unavailable, why.to_string()));
        }
        if caller.reach == super::hub::Reach::OwnOnly && asked.pane.is_none() {
            return Err((
                api::Refusal::Invalid,
                "a linked daemon must name a pane owned here".to_string(),
            ));
        }
        let pane = asked
            .pane
            .as_deref()
            .map(|pane| session.resolve_pane_name(pane))
            .transpose()
            .map_err(|reply| (api::Refusal::NotFound, reply.reason))?;
        Ok(Invocation {
            action: asked.action,
            args_json: asked.args_json,
            pane,
            caller: muster_lua::runtime::Caller::Api,
            cause: Some(Cause { connection: caller.connection, correlation: correlation.clone() }),
        })
    })();
    let answer = match reply {
        Err((refusal, reason)) => super::refused(correlation, refusal, reason),
        Ok(invocation) => {
            let reply = shared.plugins.ask(Asked::RunAction(invocation));
            match reply.detail.map(|detail| *detail) {
                Some(muster_daemon_proto::answer::Detail::PluginActionOutcome(outcome)) => {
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
                _ if reply.reason == ASK_TIMED_OUT => api::Answer {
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
            })),
        })),
    };
    Some(super::carrying::carry(0, "", request, "plugin.run_action", &reaching))
}

pub(super) fn run_command(
    shared: &crate::session::Shared,
    caller: &super::Caller,
    correlation: String,
    asked: api::RunPluginCommand,
) {
    use crate::plugins::{ASK_TIMED_OUT, Asked, commands};

    if let Some(why) = shared.lock().unavailable() {
        let answer = super::refused(correlation, api::Refusal::Unavailable, why);
        return shared.api.answer(caller.connection, answer);
    }
    let own_only = caller.reach == super::hub::Reach::OwnOnly;
    let (caller_pane, target) = if own_only { (None, asked.pane) } else { (asked.pane, None) };
    let mut invocation = commands::Invocation {
        argv: asked.argv,
        cwd: asked.cwd,
        caller_pane,
        target,
        json: asked.json,
        caller: muster_lua::runtime::Caller::Api,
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
                Some(muster_daemon_proto::answer::Detail::PluginCommandOutcome(outcome)) => {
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
                _ if reply.reason == ASK_TIMED_OUT => api::Answer {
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
            })),
        })),
    };
    Some(super::carrying::carry(connection, client, request, "plugin.run_command", &reaching))
}
