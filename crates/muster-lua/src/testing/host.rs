//! A `Host` that records what plugins ask for and answers as a daemon would, without one.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use muster_core::diagnostics::poison;

use crate::host::{
    Busy, Clock, Decoration, FakeClock, Holding, Host, Intent, Json, JsonMap, Kind, Observation,
    OpKey, PluginId, Publication, RecordPane, Refused, Subject, World, caps,
};

/// One call a plugin made that reached the host.
#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    /// Unique for good, and what `intent.done` carries as `id`.
    pub id: u64,
    pub plugin: PluginId,
    pub key: OpKey,
    pub intent: Intent,
    /// The subject pane's session and context generation when the intent was submitted.
    pub session: Option<String>,
    pub context: u64,
    /// How it ended, once it has: the outcome and the reason.
    pub outcome: Option<(String, Option<String>)>,
}

impl Submission {
    /// The intent as a test matches on it: the call's own fields, `intent` and `op`.
    pub fn described(&self) -> JsonMap {
        let mut fields = self.intent.described();
        fields.insert("op".to_string(), Json::String(self.key.op.clone()));
        fields
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub plugin: PluginId,
    pub namespace: String,
    pub key: String,
    pub pane: Option<String>,
    pub value: Json,
    pub persist: bool,
    pub visible: bool,
}

impl Record {
    fn size_bytes(&self) -> usize {
        caps::record_bytes(
            self.plugin.as_str(),
            &self.namespace,
            &self.key,
            self.pane.as_deref(),
            caps::bytes(&self.value),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub plugin: PluginId,
    pub pane: String,
    pub key: String,
    pub decoration: Decoration,
}

/// Everything the host knows and has been asked.
#[derive(Debug, Default)]
pub struct Recorded {
    pub world: World,
    pub holdings: Vec<Holding>,
    pub busy: HashMap<String, Busy>,
    pub submissions: Vec<Submission>,
    /// How many submissions a test has already asserted on.
    pub asserted: usize,
    pub events: Vec<(PluginId, String, String, Json)>,
    rates: BTreeMap<PluginId, caps::PublicationRate>,
    pub records: Vec<Record>,
    pub decorations: Vec<Drawn>,
    /// Machines whose link is down.
    pub down: HashSet<String>,
    /// Whether the next intent for a machine whose link is down ends `lost`, not `refused`.
    pub lose_next: bool,
    /// Refuses every intent, as `muster plugin check` wants.
    pub refuse_all: bool,
    /// `intent.done` observations that are ready and not yet delivered.
    pub completions: VecDeque<Observation>,
    in_flight: BTreeMap<(PluginId, OpKey), u64>,
    next_id: u64,
    pub now_ms: u64,
}

impl Recorded {
    fn unreachable(&self, intent: &Intent) -> bool {
        intent
            .pane()
            .and_then(|pane| self.world.pane(pane))
            .is_some_and(|pane| !pane.owned && self.down.contains(&pane.machine))
    }

    /// Ends a submission and queues its `intent.done`.
    pub fn finish(&mut self, id: u64, outcome: &str, reason: Option<&str>) {
        let Some(submission) = self.submissions.iter_mut().find(|submission| submission.id == id)
        else {
            return;
        };
        submission.outcome = Some((outcome.to_string(), reason.map(str::to_string)));
        let submission = submission.clone();
        self.in_flight.retain(|_, in_flight| *in_flight != id);
        // A compaction or clear with a prompt after it ends twice, as the daemon's does when
        // it ends before its line is typed: `line`, then `then`, with the one outcome.
        let steps: &[&str] =
            if submission.intent.follows() { &["line", "then"] } else { &["line"] };
        for step in steps {
            let done = self.completion(&submission, step, outcome, reason);
            self.completions.push_back(done);
        }
    }

    fn completion(
        &self,
        submission: &Submission,
        step: &str,
        outcome: &str,
        reason: Option<&str>,
    ) -> Observation {
        let subject = match submission.intent.pane() {
            Some(pane) => Subject::Pane(pane.to_string()),
            None => Subject::None,
        };
        let mut done = Observation::new(Kind::IntentDone, subject, self.now_ms)
            .only_for(&submission.plugin)
            .with("op", submission.key.op.clone())
            .with("id", submission.id)
            .with("intent", submission.intent.name())
            .with("step", step)
            .with("outcome", outcome)
            .with("context_generation", submission.context);
        if let Some(reason) = reason {
            done = done.with("reason", reason);
        }
        if let Some(session) = &submission.session {
            done = done.with("session", session.clone());
        }
        done.owned = submission
            .intent
            .pane()
            .and_then(|pane| self.world.pane(pane))
            .is_none_or(|pane| pane.owned);
        done
    }

    /// The submission still in flight under `op`, the oldest first.
    pub fn in_flight(&self, op: &str) -> Option<u64> {
        self.in_flight.iter().filter(|((_, key), _)| key.op == op).map(|(_, id)| *id).min()
    }

    pub fn is_in_flight(&self, id: u64) -> bool {
        self.in_flight.values().any(|in_flight| *in_flight == id)
    }

    /// Forgets what was in flight, as a daemon restart and a handoff do.
    pub fn forget_in_flight(&mut self) {
        self.in_flight.clear();
        self.completions.clear();
    }

    /// Ends every intent in flight for a machine whose link just went down.
    pub fn strand(&mut self, machine: &str) {
        let stranded: Vec<u64> = self
            .submissions
            .iter()
            .filter(|submission| submission.outcome.is_none())
            .filter(|submission| {
                submission
                    .intent
                    .pane()
                    .and_then(|pane| self.world.pane(pane))
                    .is_some_and(|pane| !pane.owned && pane.machine == machine)
            })
            .map(|submission| submission.id)
            .collect();
        for id in stranded {
            self.end_unreachable(id);
        }
    }

    fn end_unreachable(&mut self, id: u64) {
        if std::mem::take(&mut self.lose_next) {
            self.finish(id, "lost", None);
        } else {
            self.finish(id, "refused", Some("unreachable"));
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordingHost {
    recorded: Arc<Mutex<Recorded>>,
    clock: Arc<FakeClock>,
}

impl RecordingHost {
    pub fn new() -> RecordingHost {
        RecordingHost::default()
    }

    pub fn with_clock(clock: Arc<FakeClock>) -> RecordingHost {
        RecordingHost { clock, ..RecordingHost::default() }
    }

    /// A host that refuses every intent with `disabled`.
    pub fn refusing() -> RecordingHost {
        let host = RecordingHost::default();
        host.recorded().refuse_all = true;
        host
    }

    pub fn recorded(&self) -> MutexGuard<'_, Recorded> {
        poison::lock(&self.recorded, "plugin.test.host")
    }
}

impl Host for RecordingHost {
    fn world(&self) -> World {
        self.recorded().world.clone()
    }

    fn holding(&self) -> Vec<Holding> {
        self.recorded().holdings.clone()
    }

    fn busy(&self, participant: &str) -> Busy {
        self.recorded().busy.get(participant).copied().unwrap_or(Busy::Unknown)
    }

    fn submit(&self, plugin: &PluginId, op: OpKey, intent: Intent) -> Result<u64, Refused> {
        let mut recorded = self.recorded();
        if recorded.refuse_all {
            return Err(Refused::because("disabled"));
        }
        let in_flight = (plugin.clone(), op.clone());
        if let Some(id) = recorded.in_flight.get(&in_flight) {
            return Ok(*id);
        }
        let waiting = recorded.in_flight.keys().filter(|(waiting, _)| waiting == plugin).count();
        if waiting >= caps::INTENTS_WAITING_PER_PLUGIN {
            return Err(Refused::because("queue_full"));
        }
        recorded.next_id += 1;
        let id = recorded.next_id;
        let subject = intent.pane().and_then(|pane| recorded.world.pane(pane));
        let (session, context) =
            subject.map_or((None, 0), |pane| (pane.session.clone(), pane.context_generation));
        let unreachable = recorded.unreachable(&intent);
        recorded.submissions.push(Submission {
            id,
            plugin: plugin.clone(),
            key: op,
            intent,
            session,
            context,
            outcome: None,
        });
        recorded.in_flight.insert(in_flight, id);
        if unreachable {
            recorded.end_unreachable(id);
        }
        Ok(id)
    }

    fn retry(&self, plugin: &PluginId, id: u64) -> Result<(), Refused> {
        let mut recorded = self.recorded();
        if recorded.refuse_all {
            return Err(Refused::because("disabled"));
        }
        let Some(submission) = recorded
            .submissions
            .iter()
            .find(|submission| submission.id == id && submission.plugin == *plugin)
            .cloned()
        else {
            return Err(Refused::because("unknown_submission"));
        };
        match submission.outcome {
            None => {}
            // Asking again needs the machine that may have carried it out, and a handler that
            // retries on `lost` would otherwise be answered `lost` at once, again and again.
            Some((outcome, _)) if outcome == "lost" && recorded.unreachable(&submission.intent) => {
                return Err(Refused::because("unreachable"));
            }
            // What happened is not known, so the intent goes out again under the same id, and
            // the machine that carries it out answers from what it remembers.
            Some((outcome, _)) if outcome == "lost" => {
                if let Some(again) =
                    recorded.submissions.iter_mut().find(|submission| submission.id == id)
                {
                    again.outcome = None;
                }
                recorded.in_flight.insert((plugin.clone(), submission.key), id);
            }
            Some((outcome, reason)) => recorded.finish(id, &outcome, reason.as_deref()),
        }
        Ok(())
    }

    fn publish(&self, plugin: &PluginId, publication: Publication) -> Result<(), Refused> {
        self.publish_with_rate(plugin, publication, true)
    }

    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish_with_rate(plugin, record, false)
    }

    fn remove_plugin_records(&self, plugin: &PluginId) {
        let mut recorded = self.recorded();
        recorded.records.retain(|record| record.plugin != *plugin);
        recorded.rates.remove(plugin);
    }

    fn pane_records(&self, pane: &str, state: RecordPane) {
        self.recorded().records.retain_mut(|record| {
            if record.pane.as_deref() != Some(pane) {
                return true;
            }
            record.visible = state == RecordPane::Open;
            record.visible || (record.persist && state == RecordPane::Closed)
        });
    }

    fn reconcile_records(&self, world: &World) {
        self.recorded().records.retain_mut(|record| {
            let Some(pane) = &record.pane else { return true };
            record.visible = world.panes.iter().any(|open| open.id == *pane);
            record.visible || (record.persist && world.closed.contains(pane))
        });
    }
}

impl RecordingHost {
    fn publish_with_rate(
        &self,
        plugin: &PluginId,
        publication: Publication,
        rate: bool,
    ) -> Result<(), Refused> {
        caps::check(&publication)?;
        let mut recorded = self.recorded();
        let now = self.clock.monotonic();
        match publication {
            Publication::Event { namespace, name, payload } => {
                recorded.rates.entry(plugin.clone()).or_default().take(true, now)?;
                recorded.events.push((plugin.clone(), namespace, name, payload));
            }
            Publication::Record { namespace, key, pane, value, persist } => {
                if rate {
                    recorded.rates.entry(plugin.clone()).or_default().take(false, now)?;
                }
                let same = |record: &Record| {
                    record.plugin == *plugin
                        && record.namespace == namespace
                        && record.key == key
                        && record.pane == pane
                };
                let Some(value) = value else {
                    recorded.records.retain(|record| !same(record));
                    return Ok(());
                };
                let own = || {
                    recorded
                        .records
                        .iter()
                        .filter(|record| record.plugin == *plugin && !same(record))
                };
                let held_bytes = own().map(Record::size_bytes).sum::<usize>();
                let size_bytes = caps::record_bytes(
                    plugin.as_str(),
                    &namespace,
                    &key,
                    pane.as_deref(),
                    caps::bytes(&value),
                );
                caps::check_record_usage(own().count() + 1, held_bytes + size_bytes)?;
                let visible =
                    pane.as_ref().is_none_or(|pane| !recorded.world.closed.contains(pane));
                recorded.records.retain(|record| !same(record));
                recorded.records.push(Record {
                    plugin: plugin.clone(),
                    namespace,
                    key,
                    pane,
                    value,
                    persist,
                    visible,
                });
            }
            Publication::Decoration { pane, key, decoration } => {
                let replaced = recorded.decorations.iter().position(|drawn| {
                    drawn.plugin == *plugin && drawn.pane == pane && drawn.key == key
                });
                let Some(decoration) = decoration else {
                    if let Some(at) = replaced {
                        recorded.decorations.remove(at);
                    }
                    return Ok(());
                };
                if let Some(at) = replaced {
                    recorded.decorations[at].decoration = decoration;
                    return Ok(());
                }
                if recorded.world.pane(&pane).is_none() {
                    return Err(Refused::because("no_pane"));
                }
                let on_pane = || recorded.decorations.iter().filter(|drawn| drawn.pane == pane);
                if on_pane().filter(|drawn| drawn.plugin == *plugin).count()
                    >= caps::DECORATIONS_PER_PLUGIN_PER_PANE
                    || on_pane().count() >= caps::DECORATIONS_PER_PANE
                {
                    return Err(Refused::because("too_many_decorations"));
                }
                recorded.decorations.push(Drawn { plugin: plugin.clone(), pane, key, decoration });
            }
        }
        Ok(())
    }
}
