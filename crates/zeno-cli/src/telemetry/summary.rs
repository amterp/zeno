//! What a set of usage records adds up to.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use zeno_core::input::Action;
use zeno_core::telemetry::event::{
    ActionRef, Caller, CommandRef, CommandWord, ConfigSnapshot, HarnessName, MintedPaneId, Outcome,
    PaneEvent,
};
use zeno_core::telemetry::{Envelope, Role, Skipped, TelemetryEvent};

/// When each harness was seen in each pane, on every machine: a pane's id is its own across all
/// of them.
#[derive(Debug, Default)]
pub(super) struct Detections(BTreeMap<String, BTreeMap<u64, HarnessName>>);

impl Detections {
    pub(super) fn take(&mut self, envelope: Envelope) {
        if let TelemetryEvent::PaneLifecycle {
            event: PaneEvent::HarnessDetected,
            pane_id,
            harness: Some(harness),
            ..
        } = envelope.event
        {
            self.0.entry(pane_id.to_string()).or_default().insert(envelope.ts_ms, harness);
        }
    }

    /// The harness last seen in `pane` by `ts_ms`.
    fn harness_in(&self, pane: &MintedPaneId, ts_ms: u64) -> Option<&HarnessName> {
        Some(self.0.get(pane.as_str())?.range(..=ts_ms).next_back()?.1)
    }
}

/// Every list is in the order it is printed, the most used first.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Summary {
    /// The events counted are this old at most. Absent when every one held was.
    pub since_ms: Option<u64>,
    pub first_event_ms: Option<u64>,
    pub last_event_ms: Option<u64>,
    pub event_count: u64,
    pub machines: Vec<String>,
    pub actions: Vec<ActionUse>,
    pub unused_actions: Vec<String>,
    pub callers: Callers,
    pub commands: Vec<CommandUse>,
    pub features: Vec<FeatureUse>,
    pub failures: Vec<Failure>,
    pub harnesses: Vec<HarnessUse>,
    pub snapshots: Vec<Snapshot>,
    /// Lines this build could not read, which nothing above counts.
    pub skipped_lines: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct ActionUse {
    /// As `zeno action list` spells it: `core.split_right`, `scratchpad.toggle`.
    pub action: String,
    pub count: u64,
    pub by_source: BTreeMap<String, u64>,
    pub refused_count: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[expect(clippy::struct_field_names, reason = "the JSON's keys, which sit among other counts")]
pub(super) struct Callers {
    pub agent_count: u64,
    pub human_count: u64,
    pub unknown_count: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct CommandUse {
    pub command: String,
    pub count: u64,
    #[serde(flatten)]
    pub callers: Callers,
    /// Exited with anything but 0, the usage errors among them.
    pub failed_count: u64,
    pub usage_error_count: u64,
    pub flags: BTreeMap<String, u64>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct FeatureUse {
    pub kind: FeatureKind,
    pub name: String,
    pub count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FeatureKind {
    /// Something that happened to a pane.
    PaneEvent,
    /// A type of pane, by the panes made with it.
    PaneType,
    /// The first word of a `zeno` command.
    CommandGroup,
    /// A plugin's actions and commands together.
    Plugin,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Failure {
    pub subsystem: String,
    pub code: String,
    pub count: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct HarnessUse {
    /// Absent for commands an agent ran in a pane no harness was seen in.
    pub harness: Option<String>,
    pub pane_count: usize,
    pub command_count: u64,
}

/// The last one a program recorded.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Snapshot {
    pub machine: String,
    pub role: Role,
    pub ts_ms: u64,
    #[serde(flatten)]
    pub config: ConfigSnapshot,
}

/// Adds up events, in any order.
#[derive(Debug)]
pub(super) struct Tally<'a> {
    detections: &'a Detections,
    since_ms: Option<u64>,
    first_and_last_ms: Option<(u64, u64)>,
    event_count: u64,
    actions: BTreeMap<String, Uses>,
    callers: Callers,
    commands: BTreeMap<String, Runs>,
    features: BTreeMap<(FeatureKind, String), u64>,
    failures: BTreeMap<(String, String), u64>,
    harnesses: BTreeMap<Option<String>, (BTreeSet<String>, u64)>,
    snapshots: BTreeMap<(String, Role), (u64, ConfigSnapshot)>,
    skipped: Skipped,
}

#[derive(Debug, Default)]
struct Uses {
    by_source: BTreeMap<String, u64>,
    refused: u64,
}

#[derive(Debug, Default)]
struct Runs {
    callers: Callers,
    failed: u64,
    usage_errors: u64,
    flags: BTreeMap<String, u64>,
}

impl<'a> Tally<'a> {
    pub(super) fn new(detections: &'a Detections, since_ms: Option<u64>) -> Tally<'a> {
        Tally {
            detections,
            since_ms,
            first_and_last_ms: None,
            event_count: 0,
            actions: BTreeMap::new(),
            callers: Callers::default(),
            commands: BTreeMap::new(),
            features: BTreeMap::new(),
            failures: BTreeMap::new(),
            harnesses: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            skipped: Skipped::default(),
        }
    }

    pub(super) fn skip(&mut self, skipped: Skipped) {
        self.skipped += skipped;
    }

    pub(super) fn take(&mut self, machine: &str, role: Role, envelope: Envelope) {
        let ts_ms = envelope.ts_ms;
        if self.since_ms.is_some_and(|since_ms| ts_ms < since_ms) {
            return;
        }
        self.event_count += 1;
        let (first, last) = self.first_and_last_ms.unwrap_or((ts_ms, ts_ms));
        self.first_and_last_ms = Some((first.min(ts_ms), last.max(ts_ms)));
        match envelope.event {
            TelemetryEvent::Action { action, source, outcome, .. } => {
                let name = match action {
                    ActionRef::Core(action) => action.0.catalog_id(),
                    ActionRef::Plugin { plugin, name } => {
                        self.feature(FeatureKind::Plugin, plugin.as_str());
                        format!("{plugin}.{name}")
                    }
                };
                let uses = self.actions.entry(name).or_default();
                *uses.by_source.entry(word(&source)).or_default() += 1;
                uses.refused += u64::from(outcome == Some(Outcome::Refused));
            }
            TelemetryEvent::CliCommand {
                command,
                flag_names,
                usage_error,
                pane_id,
                caller,
                harness,
                exit_code,
                ..
            } => {
                let harness = harness
                    .or_else(|| self.detections.harness_in(pane_id.as_ref()?, ts_ms).cloned());
                let caller = match caller {
                    Caller::Unknown if harness.is_some() => Caller::Agent,
                    // A command outside every pane may as well be a script's.
                    Caller::Unknown if pane_id.is_some() => Caller::Human,
                    caller => caller,
                };
                if caller == Caller::Agent {
                    let harness = harness.map(|harness| harness.to_string());
                    self.harnesses.entry(harness).or_default().1 += 1;
                }
                let name = self.command(command);
                self.callers.count(caller);
                let runs = self.commands.entry(name).or_default();
                runs.callers.count(caller);
                runs.failed += u64::from(exit_code != 0);
                runs.usage_errors += u64::from(usage_error);
                for flag in flag_names {
                    *runs.flags.entry(flag.to_string()).or_default() += 1;
                }
            }
            TelemetryEvent::ConfigSnapshot(snapshot) => {
                let held = self.snapshots.entry((machine.to_string(), role));
                let held = held.or_insert_with(|| (ts_ms, snapshot.clone()));
                if held.0 <= ts_ms {
                    *held = (ts_ms, snapshot);
                }
            }
            TelemetryEvent::PaneLifecycle { event, pane_id, pane_type, harness, .. } => {
                if event == PaneEvent::HarnessDetected
                    && let Some(harness) = harness
                {
                    let seen = self.harnesses.entry(Some(harness.to_string())).or_default();
                    seen.0.insert(pane_id.to_string());
                }
                if event == PaneEvent::Created
                    && let Some(pane_type) = pane_type
                {
                    self.feature(FeatureKind::PaneType, pane_type.as_str());
                }
                self.feature(FeatureKind::PaneEvent, &word(&event));
            }
            TelemetryEvent::FeatureError { subsystem, code } => {
                *self.failures.entry((word(&subsystem), word(&code))).or_default() += 1;
            }
        }
    }

    /// What a command is called, having counted the feature it is one of.
    fn command(&mut self, command: CommandRef) -> String {
        match command {
            CommandRef::Core { path } => {
                if let Some(first) = path.first() {
                    self.feature(FeatureKind::CommandGroup, first.as_str());
                }
                path.iter().map(CommandWord::as_str).collect::<Vec<_>>().join(" ")
            }
            CommandRef::Plugin { plugin, command } => {
                self.feature(FeatureKind::Plugin, plugin.as_str());
                command.to_string()
            }
            CommandRef::Unknown => "(unreadable)".to_string(),
        }
    }

    fn feature(&mut self, kind: FeatureKind, name: &str) {
        *self.features.entry((kind, name.to_string())).or_default() += 1;
    }

    pub(super) fn finish(self, machines: Vec<String>) -> Summary {
        let unused_actions = Action::ALL
            .into_iter()
            .map(Action::catalog_id)
            .filter(|action| !self.actions.contains_key(action))
            .collect();
        let actions = self.actions.into_iter().map(|(action, uses)| ActionUse {
            action,
            count: uses.by_source.values().sum(),
            by_source: uses.by_source,
            refused_count: uses.refused,
        });
        let commands = self.commands.into_iter().map(|(command, runs)| CommandUse {
            command,
            count: runs.callers.total(),
            callers: runs.callers,
            failed_count: runs.failed,
            usage_error_count: runs.usage_errors,
            flags: runs.flags,
        });
        let features =
            self.features.into_iter().map(|((kind, name), count)| FeatureUse { kind, name, count });
        let failures = self.failures.into_iter().map(|((subsystem, code), count)| Failure {
            subsystem,
            code,
            count,
        });
        let harnesses = self.harnesses.into_iter().map(|(harness, (panes, command_count))| {
            HarnessUse { harness, pane_count: panes.len(), command_count }
        });
        let snapshots = self
            .snapshots
            .into_iter()
            .map(|((machine, role), (ts_ms, config))| Snapshot { machine, role, ts_ms, config });
        Summary {
            since_ms: self.since_ms,
            first_event_ms: self.first_and_last_ms.map(|(first, _)| first),
            last_event_ms: self.first_and_last_ms.map(|(_, last)| last),
            event_count: self.event_count,
            machines,
            actions: most_first(actions, |used| used.count),
            unused_actions,
            callers: self.callers,
            commands: most_first(commands, |used| used.count),
            features: most_first(features, |used| used.count),
            failures: most_first(failures, |failure| failure.count),
            harnesses: most_first(harnesses, |used| used.command_count),
            snapshots: snapshots.collect(),
            skipped_lines: self.skipped.total(),
        }
    }
}

impl Callers {
    fn count(&mut self, caller: Caller) {
        match caller {
            Caller::Agent => self.agent_count += 1,
            Caller::Human => self.human_count += 1,
            Caller::Unknown => self.unknown_count += 1,
        }
    }

    pub(super) fn total(&self) -> u64 {
        self.agent_count + self.human_count + self.unknown_count
    }
}

/// Equal counts keep the order they came in, which is by name.
fn most_first<T>(rows: impl Iterator<Item = T>, count: impl Fn(&T) -> u64) -> Vec<T> {
    let mut rows: Vec<T> = rows.collect();
    rows.sort_by_key(|row| std::cmp::Reverse(count(row)));
    rows
}

/// A fixed answer as its record spells it.
fn word(answer: &impl Serialize) -> String {
    match serde_json::to_value(answer) {
        Ok(serde_json::Value::String(word)) => word,
        other => unreachable!("not a fixed answer: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(ts_ms: u64, event: &str) -> Envelope {
        serde_json::from_str(&format!(r#"{{"v":1,"ts_ms":{ts_ms},"event":{event}}}"#)).unwrap()
    }

    fn detected(ts_ms: u64, pane: &str, harness: &str) -> Envelope {
        event(
            ts_ms,
            &format!(
                r#"{{"kind":"pane_lifecycle","event":"harness_detected","pane_id":"{pane}","pane_kind":"terminal","harness":"{harness}"}}"#
            ),
        )
    }

    /// A command, with whatever else of it is said in `more`.
    fn ran(ts_ms: u64, path: &str, exit: i32, more: &str) -> Envelope {
        event(
            ts_ms,
            &format!(
                r#"{{"kind":"cli_command","command":{{"core":{{"path":{path}}}}},"flag_names":[],"usage_error":false,"blocking":false,"in_pane":true,"exit_code":{exit},"duration_ms":1,{more}}}"#
            ),
        )
    }

    const A: &str = "p1w3r07bsd";
    const B: &str = "p1w3r07bse";

    fn summed(detections: &[Envelope], since_ms: Option<u64>, events: Vec<Envelope>) -> Summary {
        let mut seen = Detections::default();
        for envelope in detections {
            seen.take(envelope.clone());
        }
        let mut tally = Tally::new(&seen, since_ms);
        for envelope in events {
            tally.take("local", Role::Cli, envelope);
        }
        tally.finish(vec!["local".to_string()])
    }

    #[test]
    fn a_command_is_an_agents_once_a_harness_was_seen_in_its_pane() {
        let unknown = |pane: &str| format!(r#""pane_id":"{pane}","caller":"unknown""#);
        let detections =
            [detected(10, A, "claude"), detected(30, A, "codex"), detected(40, B, "claude")];
        let summary = summed(
            &detections,
            None,
            vec![
                ran(9, r#"["window"]"#, 0, &unknown(A)),
                ran(10, r#"["window"]"#, 0, &unknown(A)),
                ran(35, r#"["window"]"#, 0, &unknown(A)),
                ran(39, r#"["window"]"#, 0, &unknown(B)),
                ran(50, r#"["window"]"#, 0, r#""caller":"unknown""#),
                ran(50, r#"["window"]"#, 0, r#""caller":"agent""#),
            ],
        );
        let callers = Callers { agent_count: 3, human_count: 2, unknown_count: 1 };
        assert_eq!(summary.callers, callers);
        assert_eq!(summary.commands[0].callers, callers);
        let harnesses =
            summary.harnesses.iter().map(|used| (used.harness.as_deref(), used.command_count));
        assert_eq!(
            harnesses.collect::<Vec<_>>(),
            [(None, 1), (Some("claude"), 1), (Some("codex"), 1)]
        );
    }

    /// An agent that has run since before the period asked about is still an agent in it.
    #[test]
    fn a_detection_before_the_period_still_says_who_ran_a_command_in_it() {
        let early = detected(10, A, "claude");
        let command =
            ran(100, r#"["window"]"#, 0, &format!(r#""pane_id":"{A}","caller":"unknown""#));
        let summary = summed(std::slice::from_ref(&early), Some(50), vec![early.clone(), command]);
        assert_eq!((summary.event_count, summary.callers.agent_count), (1, 1));
        assert_eq!(summary.harnesses[0].pane_count, 0, "it was not detected in the period");
    }

    #[test]
    fn actions_are_counted_by_how_they_were_run_and_the_rest_are_listed_as_unused() {
        let summary = summed(
            &[],
            None,
            vec![
                event(1, r#"{"kind":"action","action":{"core":"split_right"},"source":"chord"}"#),
                event(
                    2,
                    r#"{"kind":"action","action":{"core":"split_right"},"source":"api","outcome":"refused"}"#,
                ),
                event(
                    3,
                    r#"{"kind":"action","action":{"plugin":{"plugin":"scratchpad","name":"toggle"}},"source":"menu"}"#,
                ),
            ],
        );
        let split = &summary.actions[0];
        assert_eq!((split.action.as_str(), split.count), ("core.split_right", 2));
        assert_eq!(split.refused_count, 1);
        assert_eq!(split.by_source, BTreeMap::from([("api".into(), 1), ("chord".into(), 1)]));
        assert_eq!(summary.actions[1].action, "scratchpad.toggle");
        assert_eq!(summary.unused_actions.len(), Action::ALL.len() - 1);
        assert!(!summary.unused_actions.contains(&"core.split_right".to_string()));
        assert_eq!(summary.features[0].name, "scratchpad");
    }

    #[test]
    fn a_type_counts_once_for_each_pane_made_with_it() {
        let pane = |ts_ms, happened: &str, pane_type: &str| {
            event(
                ts_ms,
                &format!(
                    r#"{{"kind":"pane_lifecycle","event":"{happened}","pane_id":"{A}","pane_kind":"rows"{pane_type}}}"#
                ),
            )
        };
        let summary = summed(
            &[],
            None,
            vec![
                pane(1, "created", r#","pane_type":"files.browser""#),
                pane(2, "hidden", r#","pane_type":"files.browser""#),
                pane(3, "created", r#","pane_type":"files.browser""#),
                pane(4, "created", r#","pane_type":"other""#),
                pane(5, "created", ""),
            ],
        );
        let types: Vec<_> = summary
            .features
            .iter()
            .filter(|used| used.kind == FeatureKind::PaneType)
            .map(|used| (used.name.as_str(), used.count))
            .collect();
        assert_eq!(types, [("files.browser", 2), ("other", 1)]);
    }

    #[test]
    fn a_failed_command_is_counted_with_its_usage_errors_among_the_failures() {
        let human = format!(r#""pane_id":"{A}","caller":"unknown""#);
        let summary = summed(
            &[],
            None,
            vec![
                ran(1, r#"["pane","new"]"#, 0, &human),
                ran(2, r#"["pane","new"]"#, 1, &human),
                event(
                    3,
                    r#"{"kind":"cli_command","command":"unknown","flag_names":[],"usage_error":true,"blocking":false,"in_pane":false,"caller":"unknown","exit_code":2,"duration_ms":1}"#,
                ),
                event(4, r#"{"kind":"feature_error","subsystem":"canvas","code":"failed"}"#),
            ],
        );
        let said: Vec<_> = summary
            .commands
            .iter()
            .map(|used| {
                (used.command.as_str(), used.count, used.failed_count, used.usage_error_count)
            })
            .collect();
        assert_eq!(said, [("pane new", 2, 1, 0), ("(unreadable)", 1, 1, 1)]);
        assert_eq!(summary.failures[0].subsystem, "canvas");
    }

    #[test]
    fn the_last_setup_each_program_recorded_is_kept_whatever_order_they_come_in() {
        let setup = |ts_ms, count| {
            event(
                ts_ms,
                &format!(
                    r#"{{"kind":"config_snapshot","trigger":"launch","include_count":{count}}}"#
                ),
            )
        };
        let nothing = Detections::default();
        let mut tally = Tally::new(&nothing, None);
        tally.take("local", Role::App, setup(5, 2));
        tally.take("local", Role::App, setup(3, 1));
        tally.take("local", Role::Daemon, setup(1, 7));
        let kept: Vec<_> = tally
            .finish(Vec::new())
            .snapshots
            .into_iter()
            .map(|held| (held.role, held.config.setup.include_count))
            .collect();
        assert_eq!(kept, [(Role::Daemon, Some(7)), (Role::App, Some(2))]);
    }
}
