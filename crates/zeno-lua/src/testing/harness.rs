//! One test case's world: a `Runtime` holding the plugin under test, a fake clock, a store in
//! memory and a recording host, with a method for each fixture `zeno.test` offers. Every
//! fixture changes the host's world and delivers what a daemon would send for that change.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use zeno_core::composition::DaemonId;
use zeno_core::file_ref::FileRef;
use zeno_core::intent::PluginLinkClick;
use zeno_core::mirror::backend::PaneId;
use zeno_core::pane_filter::PaneFilter;
use zeno_core::plugin_prompt::{PluginAsks, PluginReply};
use zeno_verbs::{Detail, Ending, GuardWord, Reason, Step};

use super::group_log::GivenLog;
use super::host::RecordingHost;
use super::typed::TypedPane;
use super::{FixtureGroup as Group, FixturePane as Pane, SpawnFixtureEvent};
use crate::command::ActionSpec;
use crate::declaration::check_message;
use crate::host::{
    Activity, BannerAnswer, Busy, Clock, Episode, Exec, ExecId, ExecResult, FakeClock, Holding,
    Intent, Json, JsonMap, Kind, Machine, Observation, Orphan, PaneState, Person, ProcessId,
    Settings, Spawn, StateSource, Subject, Turn, Work, msg_answered,
};
use crate::loader::PluginSource;
use crate::plugin::{Captured, Limits, Logged};
use crate::runtime::{Call, Caller, Health, LoadOutcome, Ran, Runtime};
use crate::store::MemoryStore;

/// What a test has the person do with a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Dismissed,
    /// The option picked, or the text typed.
    Text(String),
    /// The options ticked in a pick that takes several.
    Picked(Vec<String>),
    /// Yes to a confirm, with nothing typed.
    Yes,
}

/// Which try `t.finish` ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finishing {
    /// The one in flight under this operation.
    Operation(String),
    /// The one with this number, as the call that began it returned in `submission`.
    Submission(u64),
}

#[derive(Default)]
pub(super) struct EndingFields<'a> {
    pub reason: Option<&'a str>,
    pub guard: Option<&'a str>,
    pub step: Option<&'a str>,
    pub pane: Option<&'a str>,
    pub callsign: Option<&'a str>,
    pub revision: Option<u64>,
    pub window: Option<&'a str>,
    pub tab: Option<&'a str>,
    pub id: Option<&'a str>,
    pub listen: Option<&'a str>,
    pub url: Option<&'a str>,
    pub message: Option<&'a str>,
    pub helpers: Option<Vec<String>>,
    /// What a method returned, and the pane's revision once it had.
    pub returned: Option<(Json, &'a str)>,
}

/// An ending as a test writes it: the outcome, whichever of the reason, the guard that failed and
/// the step it gives, and optional detail fields (`pane`, `callsign`, `revision`, `window`, `tab`,
/// `helpers`) on a `done` ending. A guard alone is refused for the reason `guard`.
pub(super) fn ending(outcome: &str, fields: &EndingFields<'_>) -> Result<Ending, String> {
    fn word<T: Copy>(
        what: &str,
        given: Option<&str>,
        parse: fn(&str) -> Option<T>,
        all: &[T],
        name: fn(T) -> &'static str,
    ) -> Result<Option<T>, String> {
        let Some(given) = given else { return Ok(None) };
        parse(given).map(Some).ok_or_else(|| {
            let known = all.iter().map(|one| name(*one)).collect::<Vec<_>>().join(", ");
            format!("t.finish: `{given}` is not {what}. They are {known}")
        })
    }
    use zeno_verbs::Outcome as Ended;
    let outcome = word("an outcome", Some(outcome), Ended::parse, Ended::ALL, Ended::as_str)?
        .unwrap_or(Ended::Done);
    let guard = word("a guard", fields.guard, GuardWord::parse, GuardWord::ALL, GuardWord::as_str)?;
    let reason = word("a reason", fields.reason, Reason::parse, Reason::ALL, Reason::as_str)?
        .or(guard.map(|_| Reason::Guard));
    let step =
        word("a step", fields.step, Step::parse, Step::ALL, Step::as_str)?.unwrap_or(Step::Line);
    let detail = ending_detail(outcome, fields)?;
    Ok(Ending { outcome, reason, guard, step, already: false, detail })
}

fn ending_detail(
    outcome: zeno_verbs::Outcome,
    fields: &EndingFields<'_>,
) -> Result<Option<Detail>, String> {
    use zeno_verbs::Outcome as Ended;
    let made = (fields.pane, fields.callsign, fields.revision, fields.window, fields.tab);
    let forwarded_fields = (fields.id, fields.listen, fields.url);
    let is_done_with_no_other = outcome == Ended::Done
        && made == (None, None, None, None, None)
        && forwarded_fields == (None, None, None)
        && fields.message.is_none();
    if let Some(helpers) = &fields.helpers {
        if !is_done_with_no_other || fields.returned.is_some() {
            return Err("t.finish: `helpers` is only valid on a `done` ending, with no other \
                        detail field"
                .to_string());
        }
        return Ok(Some(Detail::Adopted { helpers: helpers.clone() }));
    }
    if let Some((result, revision)) = &fields.returned {
        if !is_done_with_no_other {
            return Err("t.finish: a call's `result` and `revision` are only valid on a `done` \
                        ending, with no other detail field"
                .to_string());
        }
        check_message("t.finish: `result`", result)?;
        return Ok(Some(Detail::Returned {
            result: result.clone(),
            revision: (*revision).to_string(),
        }));
    }
    let detail = match made {
        (None, None, None, None, None) => None,
        _ if outcome != Ended::Done => {
            return Err(
                "t.finish: `pane`, `callsign`, `revision`, `window` and `tab` are only valid on a \
                 `done` ending"
                    .to_string(),
            );
        }
        (None, None, None, Some(window), None) => {
            Some(Detail::MadeWindow { window: window.to_string() })
        }
        (Some(pane), Some(callsign), None, None, Some(tab)) => Some(Detail::MadeTab {
            tab: tab.to_string(),
            pane: pane.to_string(),
            callsign: callsign.to_string(),
        }),
        (Some(pane), Some(callsign), Some(revision), None, None) => Some(Detail::MadeCanvas {
            pane: pane.to_string(),
            callsign: callsign.to_string(),
            revision,
        }),
        (Some(pane), Some(callsign), None, None, None) => {
            Some(Detail::Made { pane: pane.to_string(), callsign: callsign.to_string() })
        }
        (None, None, Some(revision), None, None) => Some(Detail::CanvasWritten { revision }),
        (None, None, None, Some(_), Some(_)) | (_, _, _, Some(_), _) => {
            return Err(
                "t.finish: `window` cannot be combined with other detail fields".to_string()
            );
        }
        (_, _, Some(_), _, Some(_)) | (None, _, _, _, Some(_)) | (_, None, _, _, Some(_)) => {
            return Err("t.finish: `tab` requires `pane` and `callsign`".to_string());
        }
        (Some(_), None, _, _, _) | (None, Some(_), _, _, _) => {
            return Err("t.finish: `pane` and `callsign` must be given together".to_string());
        }
    };
    let forwarded = match forwarded_fields {
        (None, None, None) => None,
        _ if outcome != Ended::Done => {
            return Err(
                "t.finish: `id`, `listen` and `url` are only valid on a `done` ending".to_string()
            );
        }
        (Some(id), Some(listen), url) => Some(Detail::Forwarded {
            id: id.to_string(),
            listen: listen.to_string(),
            url: url.map(str::to_string),
        }),
        (None, None, Some(url)) => Some(Detail::Reached { url: url.to_string() }),
        _ => return Err("t.finish: `id` and `listen` must be given together".to_string()),
    };
    let detail = match (detail, forwarded) {
        (Some(_), Some(_)) => {
            return Err(
                "t.finish: `id`, `listen` and `url` cannot be combined with other detail fields"
                    .to_string(),
            );
        }
        (detail, forwarded) => detail.or(forwarded),
    };
    match (detail, fields.message) {
        (Some(_), Some(_)) => {
            Err("t.finish: `message` cannot be combined with other detail fields".into())
        }
        (None, Some(message)) => Ok(Some(Detail::Explanation { message: message.to_string() })),
        (detail, None) => Ok(detail),
    }
}

#[derive(Debug)]
pub struct Harness {
    pub(super) source: PluginSource,
    pub(super) runtime: Runtime,
    pub(super) clock: Arc<FakeClock>,
    store: MemoryStore,
    pub(super) host: RecordingHost,
    settings: Settings,
    captured: Captured,
    /// What earlier runtimes of this case logged, before a restart or a handoff replaced them.
    logged: Vec<Logged>,
    /// How many more observations to lose, and how many have been.
    dropping: Option<(u64, u64)>,
    daemon_instance: u64,
    next_pane: u64,
    next_group: u64,
    last_seq: HashMap<String, u64>,
    /// What a mirrored pane showed before its link went down.
    before_down: HashMap<String, (PaneState, StateSource)>,
    numbers: Numbers,
    /// How handlers that waited on an intent went on, oldest first.
    resumed: VecDeque<Ran>,
    /// The panes opened from the plugin's own types, by their ids.
    pub(super) typed: BTreeMap<String, TypedPane>,
    /// The number of the last call made to one of them.
    pub(super) last_call: u64,
}

/// Numbers a test pane's episodes as a daemon does: an episode that begins takes a number no
/// episode before it had, and the helpers of one closing of a parent share that closing's number.
#[derive(Debug, Default)]
struct Numbers {
    last: u64,
    closings: HashMap<(String, u64), u64>,
}

impl Numbers {
    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Gives a number to each episode of `pane` that a test began by its time alone.
    fn number(&mut self, pane: &mut Pane) {
        if let Some(number) = pane.turn.number {
            self.last = self.last.max(number);
        }
        if let Some(since_ms) = pane.rest_since_ms
            && pane.rest.is_none_or(|rest| rest.since_ms != since_ms)
        {
            pane.rest = Some(Episode { number: self.next(), since_ms });
        }
        if let Some(since_ms) = pane.block_since_ms
            && pane.block.is_none_or(|block| block.since_ms != since_ms)
        {
            pane.block = Some(Episode { number: self.next(), since_ms });
        }
        if let Some(since_ms) = pane.work_since_ms
            && pane.work.is_none_or(|work| work.since_ms != since_ms)
        {
            pane.work = Some(Work { number: self.next(), since_ms, reported: false });
        }
        if pane.turn.number.is_none() && pane.turn.since_ms.is_some() {
            pane.turn.number = Some(self.next());
        }
        if let Some(wait) = &mut pane.wait
            && wait.number.is_none()
        {
            wait.number = Some(self.next());
        }
        if let Some(crash) = &mut pane.crash
            && crash.number.is_none()
        {
            crash.number = Some(self.next());
        }
        if let Some(orphan) = &mut pane.orphan {
            if orphan.number.is_none() {
                orphan.number = Some(self.next());
            }
            if orphan.parent_closing.is_none() {
                let closing = (orphan.parent.clone(), orphan.since_ms);
                let known = self.closings.get(&closing).copied();
                let number = known.unwrap_or_else(|| self.next());
                self.closings.insert(closing, number);
                orphan.parent_closing = Some(number);
            }
        }
    }
}

/// A value of `T` with the given fields laid over its defaults. A field `T` does not have is a
/// mistake in the test, and is named.
fn overlay<T: Default + Serialize + DeserializeOwned>(
    what: &str,
    given: &JsonMap,
) -> Result<T, String> {
    let Ok(Json::Object(mut fields)) = serde_json::to_value(T::default()) else {
        return Err(format!("{what}: could not be built"));
    };
    for (key, value) in given {
        if !fields.contains_key(key) {
            let known = fields.keys().cloned().collect::<Vec<_>>().join(", ");
            return Err(format!("{what}: `{key}` is not a field. The fields are {known}"));
        }
        fields.insert(key.clone(), value.clone());
    }
    serde_json::from_value(Json::Object(fields)).map_err(|error| format!("{what}: {error}"))
}

fn activity_of(state: PaneState) -> Option<Activity> {
    match state {
        PaneState::Done => Some(Activity::Idle),
        PaneState::Unreachable => None,
        other => Activity::parse(other.as_str()),
    }
}

impl Harness {
    /// Loads the plugin into a fresh runtime and tells it the daemon started fresh.
    pub fn new(source: &PluginSource) -> Result<Harness, String> {
        let clock = Arc::new(FakeClock::new());
        let store = MemoryStore::new();
        let host = RecordingHost::with_clock(Arc::clone(&clock));
        {
            let mut recorded = host.recorded();
            recorded.world.machine = Machine {
                daemon: "local".to_string(),
                name: "local".to_string(),
                home: "/home/test".to_string(),
                version: "test".into(),
            };
            recorded.world.person = Person { in_reach: true };
            recorded.now_ms = clock.now_ms();
        }
        let (runtime, captured) = Harness::runtime(&host, &clock, &store);
        let mut harness = Harness {
            source: source.clone(),
            runtime,
            clock,
            store,
            host,
            settings: Settings::default(),
            captured,
            logged: Vec::new(),
            dropping: None,
            daemon_instance: 1,
            next_pane: 0,
            next_group: 0,
            last_seq: HashMap::new(),
            before_down: HashMap::new(),
            numbers: Numbers::default(),
            resumed: VecDeque::new(),
            typed: BTreeMap::new(),
            last_call: 0,
        };
        harness.start("fresh")?;
        Ok(harness)
    }

    fn runtime(
        host: &RecordingHost,
        clock: &Arc<FakeClock>,
        store: &MemoryStore,
    ) -> (Runtime, Captured) {
        let reads: Arc<dyn Clock> = clock.clone();
        let mut runtime =
            Runtime::new(Box::new(host.clone()), reads, Box::new(store.clone()), Limits::default());
        runtime.set_workstation(true);
        let captured = runtime.capture_log();
        (runtime, captured)
    }

    fn start(&mut self, how: &str) -> Result<(), String> {
        let reports = self.runtime.load(std::slice::from_ref(&self.source), &self.settings);
        // A case that ran with the plugin not loaded would pass every "it asked for nothing".
        match reports.into_iter().map(|report| report.outcome).next() {
            Some(LoadOutcome::Loaded { .. }) => {}
            Some(LoadOutcome::Failed { error }) => {
                return Err(format!("the plugin did not load: {error}"));
            }
            Some(LoadOutcome::NotLoaded(reason)) => {
                return Err(format!(
                    "the plugin was not loaded: {}. {}",
                    reason.as_str(),
                    reason.explained(self.source.id())
                ));
            }
            None => return Err("the plugin was not loaded".to_string()),
        }
        let started = Observation::new(Kind::DaemonStarted, Subject::None, self.clock.now_ms())
            .with("how", how);
        self.runtime.deliver(started);
        self.settle();
        Ok(())
    }

    /// Replaces the runtime with a new one over `store`, as a daemon that starts does.
    fn replace_runtime(&mut self, store: MemoryStore, how: &str) -> Result<(), String> {
        self.end_types();
        self.runtime.stop_io();
        self.logged.append(&mut zeno_core::diagnostics::poison::lock(&self.captured, "plugin.log"));
        self.daemon_instance += 1;
        {
            // What a plugin drew, and a record it did not ask to keep, go when it is unloaded.
            // The records it kept come back when the successor loads its store.
            let mut recorded = self.host.recorded();
            recorded.now_ms = self.clock.now_ms();
            for pane in recorded.world.panes.iter_mut().filter(|pane| pane.owned) {
                pane.source_instance = self.daemon_instance;
                pane.tags.clear();
            }
            recorded.restart_acting();
            recorded.decorations.clear();
            recorded.records.clear();
            recorded.overlays = super::overlays::Overlays::default();
        }
        self.store = store;
        (self.runtime, self.captured) = Harness::runtime(&self.host, &self.clock, &self.store);
        self.start(how)
    }

    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn send(&mut self, observation: Observation) {
        if let Some((remaining, dropped)) = &mut self.dropping {
            *remaining -= 1;
            *dropped += 1;
            if *remaining == 0 {
                let resync = Observation::new(Kind::Resync, Subject::None, self.clock.now_ms())
                    .with("dropped", *dropped);
                self.dropping = None;
                self.runtime.deliver(resync);
            }
            return;
        }
        self.runtime.deliver(observation);
    }

    /// Delivers every `intent.ended` that is ready, a try whose deadline has passed among them.
    /// An ending is never dropped.
    pub(super) fn settle(&mut self) {
        self.start_types_again();
        loop {
            let next = {
                let mut recorded = self.host.recorded();
                recorded.now_ms = self.clock.now_ms();
                recorded.deadlines();
                recorded.completions.pop_front()
            };
            let notice = self.host.recorded().overlays.take(self.clock.now_ms());
            let had_notice = notice.is_some();
            if let Some((owner, notice)) = notice {
                self.runtime.overlay_notice(&owner, notice);
            }
            if let Some(done) = next {
                self.runtime.deliver(done);
            } else if let Some((id, result)) = self.host.take_exec() {
                self.runtime.exec_finished(id, &result);
            } else if let Some(event) = self.host.take_process() {
                self.runtime.process_event(event);
            } else if !had_notice {
                break;
            }
        }
        self.resumed.extend(self.runtime.take_finished().into_iter().map(|(_, ran)| ran));
    }

    pub fn expect_exec(&self, delay: Duration, result: ExecResult) {
        self.host.expect_exec(delay, result);
    }

    pub fn exec_requests(&self) -> Vec<(ExecId, Exec)> {
        self.host.exec_requests()
    }

    pub fn expect_spawn(&self, events: Vec<(Duration, SpawnFixtureEvent)>) {
        self.host.expect_spawn(events);
    }

    pub fn spawn_requests(&self) -> Vec<(ProcessId, Spawn)> {
        self.host.spawn_requests()
    }

    pub fn spawn_stops(&self) -> Vec<(ProcessId, &'static str)> {
        self.host.spawn_stops()
    }

    pub fn fixture_pid(&self, pid: i32, start_time_ns: u64, exit_after: Option<Duration>) {
        self.host.fixture_pid(pid, start_time_ns, exit_after);
    }

    pub(super) fn fixture_file(
        &self,
        file: &FileRef,
        content: Option<&[u8]>,
    ) -> Result<(), String> {
        self.host
            .fixture_file(&self.host.fixture_path(file), content)
            .map_err(|failure| failure.reason.to_owned())
    }

    /// How the handler that has waited longest went on, once it has.
    pub fn resumed(&mut self) -> Option<Ran> {
        self.resumed.pop_front()
    }

    pub(super) fn pane_id(&self, reference: &str) -> Result<String, String> {
        let recorded = self.host.recorded();
        match recorded.world.pane(reference) {
            Some(pane) => Ok(pane.id.clone()),
            None if recorded.world.closed(reference).is_some() => Ok(reference.to_string()),
            None => Err(format!("there is no pane `{reference}`")),
        }
    }

    /// Changes one open pane and returns it as it now is.
    fn change(
        &mut self,
        reference: &str,
        change: impl FnOnce(&mut Pane),
    ) -> Result<(Pane, Pane), String> {
        let mut recorded = self.host.recorded();
        let Some(pane) = recorded
            .world
            .panes
            .iter_mut()
            .find(|pane| pane.id == reference || pane.callsign == reference)
        else {
            return Err(format!("there is no open pane `{reference}`"));
        };
        let before = pane.clone();
        change(pane);
        self.numbers.number(pane);
        Ok((before, pane.clone()))
    }

    fn about(&self, kind: Kind, pane: &Pane) -> Observation {
        Observation::about(kind, &pane.project().expect("valid fixture pane"), self.now_ms())
    }

    fn send_change(&mut self, before: &Pane, after: &Pane) -> Result<(), String> {
        let (before, after) = (before.project()?, after.project()?);
        let now_ms = self.now_ms();
        let observations = if after.owned {
            crate::pane_events::changed(&before.record, &after.record, true, now_ms)
        } else {
            crate::pane_events::linked_change(Some(&before.record), after, now_ms)
        };
        if self.dropping.is_some() {
            for observation in observations {
                self.send(observation);
            }
        } else {
            self.runtime.deliver_batch(observations);
        }
        Ok(())
    }

    pub fn pane(&mut self, given: &JsonMap) -> Result<Pane, String> {
        let mut pane: Pane = overlay("t.pane", given)?;
        if pane.id.is_empty() {
            self.next_pane += 1;
            pane.id = format!("p{}", self.next_pane);
        }
        if pane.callsign.is_empty() {
            pane.callsign.clone_from(&pane.id);
        }
        if pane.owned {
            pane.source_instance = self.daemon_instance;
        }
        if !given.contains_key("activity")
            && let Some(activity) = activity_of(pane.state)
        {
            pane.activity = activity;
        }
        if !given.contains_key("state_since_ms") {
            pane.state_since_ms = Some(self.now_ms());
        }
        self.numbers.number(&mut pane);
        pane.can = pane.harness_can();
        {
            let mut recorded = self.host.recorded();
            if pane.machine.is_empty() {
                pane.machine.clone_from(&recorded.world.machine.daemon);
            }
            let projected = pane.project().map_err(|error| format!("t.pane: {error}"))?;
            let is_shell = projected.record.content() == zeno_api::PaneContent::Shell;
            if is_shell && !given.contains_key("directory") {
                pane.directory = format!("{}/project", recorded.world.machine.home);
            }
            let taken = recorded
                .world
                .panes
                .iter()
                .any(|open| open.id == pane.id || open.callsign == pane.callsign);
            if taken {
                return Err(format!("t.pane: `{}` is already open", pane.callsign));
            }
            pane.project().map_err(|error| format!("t.pane: {error}"))?;
            recorded.remember_machine(&pane.machine);
            recorded.world.forget_closed(&pane.id);
            recorded.world.panes.push(pane.clone());
        }
        let opened = pane.project()?;
        let at_ms = self.now_ms();
        if opened.owned {
            self.send(crate::pane_events::opened(&opened.record, true, at_ms));
        } else {
            for event in crate::pane_events::linked_change(None, opened, at_ms) {
                self.send(event);
            }
        }
        self.settle();
        Ok(pane)
    }

    pub(super) fn group_default(&self, name: Option<&str>) -> zeno_msg::Policy {
        self.runtime.group_defaults().resolve(name)
    }

    pub fn group(&mut self, given: &JsonMap) -> Result<Group, String> {
        let mut group: Group = overlay("t.group", given)?;
        if group.group.is_empty() {
            self.next_group += 1;
            group.group = format!("g{}", self.next_group);
        }
        if !given.contains_key("owned") {
            group.owned = true;
        }
        let mut recorded = self.host.recorded();
        if group.home.machine.is_empty() {
            group.home.machine.clone_from(&recorded.world.machine.name);
        }
        if group.home.daemon.is_empty() && group.owned {
            group.home.daemon.clone_from(&recorded.world.machine.daemon);
        }
        for member in &mut group.members {
            member.pane = recorded.world.pane(&member.name).map(|pane| pane.id.clone());
        }
        group.project().map_err(|error| format!("t.group: {error}"))?;
        recorded.world.groups.retain(|earlier| earlier.group != group.group);
        recorded.world.groups.push(group.clone());
        Ok(group)
    }

    fn group_id(&self, reference: &str) -> Result<(String, bool), String> {
        self.host
            .recorded()
            .world
            .groups
            .iter()
            .find(|group| group.group == reference)
            .map(|group| (group.group.clone(), group.owned))
            .ok_or_else(|| format!("there is no group `{reference}`. Make it with t.group"))
    }

    /// Sets the log `zeno.msg.history` finds for a group, in place of what it held.
    pub fn group_log(&mut self, reference: &str, given: &JsonMap) -> Result<(), String> {
        let wrong = |error: String| format!("t.group_log: {error}");
        let mut given = given.clone();
        // An empty Lua list arrives as an empty object.
        given.retain(|key, value| {
            key != "entries" || value.as_object().is_none_or(|it| !it.is_empty())
        });
        let log: GivenLog = overlay("t.group_log", &given)?;
        let log = log.project().map_err(wrong)?;
        let group = if log.deleted {
            reference.to_string()
        } else {
            self.group_id(reference).map_err(wrong)?.0
        };
        let newest = log.entries.last().map_or(log.held_after, |entry| entry.number);
        self.last_seq.insert(group.clone(), newest);
        let mut recorded = self.host.recorded();
        if log.deleted {
            recorded.world.groups.retain(|kept| kept.group != group);
        }
        recorded.group_logs.insert(group, log);
        Ok(())
    }

    /// Sets the SSH forwards `zeno.forward.list` finds. None makes the daemon one that holds no
    /// SSH links.
    pub fn forwards(&mut self, given: Option<&[Json]>) -> Result<(), String> {
        let forwards = given.map(super::forwards::project).transpose();
        self.host.recorded().forwards = forwards.map_err(|error| format!("t.forwards: {error}"))?;
        Ok(())
    }

    /// Sets every row `zeno.pane.read` finds in a pane, in place of what it held.
    pub fn pane_text(&mut self, reference: &str, given: &JsonMap) -> Result<(), String> {
        let mut given = given.clone();
        // An empty Lua list arrives as an empty object.
        given.retain(|key, value| {
            key != "rows" || value.as_object().is_none_or(|it| !it.is_empty())
        });
        let rows = overlay("t.pane_text", &given)?;
        let mut recorded = self.host.recorded();
        let named = |pane: &&Pane| pane.id == reference || pane.callsign == reference;
        let Some(pane) = recorded.world.panes.iter().find(named).map(|pane| pane.id.clone()) else {
            return Err(format!("t.pane_text: there is no open pane `{reference}`"));
        };
        recorded.pane_rows.insert(pane, rows);
        Ok(())
    }

    /// What `zeno.pane.call_latest` was asked for, oldest first.
    pub fn latest_calls(&self) -> Json {
        serde_json::to_value(&self.host.recorded().latest_calls).unwrap_or_default()
    }

    /// Sets what `zeno.pane.describe`, `zeno.pane.get` and `zeno.pane.items` find in a pane.
    pub fn pane_type(&mut self, reference: &str, given: &JsonMap) -> Result<(), String> {
        let found = overlay("t.pane_type", given)?;
        let mut recorded = self.host.recorded();
        let named = |pane: &&Pane| pane.id == reference || pane.callsign == reference;
        let Some(pane) = recorded.world.panes.iter().find(named).map(|pane| pane.id.clone()) else {
            return Err(format!("t.pane_type: there is no open pane `{reference}`"));
        };
        recorded.pane_types.insert(pane, found);
        Ok(())
    }

    pub fn close(&mut self, reference: &str) -> Result<(), String> {
        let at_ms = self.now_ms();
        let pane = {
            let mut recorded = self.host.recorded();
            let Some(at) = recorded
                .world
                .panes
                .iter()
                .position(|pane| pane.id == reference || pane.callsign == reference)
            else {
                return Err(format!("t.close: there is no open pane `{reference}`"));
            };
            recorded.world.close(at, at_ms)?
        };
        self.close_type(&pane.id);
        let closed = pane.project()?;
        let event = if closed.owned {
            crate::pane_events::closed(
                &closed.record,
                true,
                at_ms,
                Some("requested"),
                Some("person"),
            )
        } else {
            crate::pane_events::linked_close(closed, at_ms, Some("requested"), Some("person"))
        };
        self.send(event);
        self.settle();
        Ok(())
    }

    pub fn forget(&mut self, reference: &str) -> Result<(), String> {
        let id = self.pane_id(reference).map_err(|error| format!("t.forget: {error}"))?;
        let owned = {
            let mut recorded = self.host.recorded();
            let open = recorded.world.panes.iter().position(|pane| pane.id == id);
            let owned = open.is_none_or(|at| recorded.world.panes.remove(at).owned);
            recorded.world.forget_closed(&id);
            owned
        };
        let mut forgotten = Observation::new(Kind::PaneForgotten, Subject::Pane(id), self.now_ms());
        forgotten.owned = owned;
        self.send(forgotten);
        self.settle();
        Ok(())
    }

    pub fn state(&mut self, reference: &str, to: &str, source: Option<&str>) -> Result<(), String> {
        let to = PaneState::parse(to).ok_or_else(|| format!("t.state: `{to}` is not a state"))?;
        let source = match source {
            Some(word) => StateSource::parse(word)
                .ok_or_else(|| format!("t.state: `{word}` is not a source of a state"))?,
            None => StateSource::Hook,
        };
        let now_ms = self.now_ms();
        let (before, pane) = self.change(reference, |pane| {
            if (pane.state, pane.state_source) == (to, source) {
                return;
            }
            pane.state = to;
            pane.state_source = source;
            pane.state_since_ms = Some(now_ms);
            if let Some(activity) = activity_of(to) {
                pane.activity = activity;
            }
            pane.block_since_ms = (to == PaneState::Blocked).then_some(now_ms);
            pane.work_since_ms = (to == PaneState::Working).then_some(now_ms);
            pane.block = pane.block.filter(|_| to == PaneState::Blocked);
            pane.work = pane.work.filter(|_| to == PaneState::Working);
        })?;
        self.send_change(&before, &pane)?;
        self.settle();
        Ok(())
    }

    pub fn facts(&mut self, reference: &str, facts: &JsonMap) -> Result<(), String> {
        let (before, pane) = self.change(reference, |pane| pane.facts.extend(facts.clone()))?;
        if before.facts == pane.facts {
            self.send(self.about(Kind::PaneFacts, &pane).with("changed", Json::Array(Vec::new())));
        } else {
            self.send_change(&before, &pane)?;
        }
        self.settle();
        Ok(())
    }

    pub fn session(
        &mut self,
        reference: &str,
        to: Option<&str>,
        change: Option<&str>,
    ) -> Result<(), String> {
        let at_ms = self.now_ms();
        let (before, pane) = self.change(reference, |pane| {
            pane.session = to.map(str::to_string);
            pane.context_generation += 1;
            if let Some(kind) = change.filter(|kind| ["cleared", "compacted"].contains(kind)) {
                pane.body_fields.insert(
                    "context_change".into(),
                    serde_json::json!({ "kind": kind, "at_ms": at_ms }),
                );
            }
        })?;
        self.send_change(&before, &pane)?;
        self.settle();
        Ok(())
    }

    pub fn turn(&mut self, reference: &str, given: &JsonMap) -> Result<(), String> {
        let mut turn: Turn = overlay("t.turn", given)?;
        turn.since_ms.get_or_insert(self.now_ms());
        turn.by.get_or_insert_with(|| "typed".into());
        let turn = serde_json::to_value(turn).map_err(|error| error.to_string())?;
        self.update_pane(reference, &JsonMap::from_iter([("turn".into(), turn)]))
    }

    pub fn update_pane(&mut self, reference: &str, fields: &JsonMap) -> Result<(), String> {
        for field in ["id", "machine", "owned"] {
            if fields.contains_key(field) {
                return Err(format!("t.update_pane: the pane's `{field}` identifies it"));
            }
        }
        let current = self
            .host
            .recorded()
            .world
            .pane(reference)
            .cloned()
            .ok_or_else(|| format!("t.update_pane: no open pane `{reference}`"))?;
        let Json::Object(mut snapshot) =
            serde_json::to_value(&current).map_err(|error| error.to_string())?
        else {
            unreachable!("a pane serializes as an object");
        };
        snapshot.extend(fields.clone());
        let mut updated: Pane = overlay("t.update_pane", &snapshot)?;
        updated.can = updated.harness_can();
        if updated.state != current.state && !fields.contains_key("state_since_ms") {
            updated.state_since_ms = Some(self.now_ms());
        }
        updated.project()?;
        let (before, pane) = self.change(&current.id, |pane| *pane = updated)?;
        self.send_change(&before, &pane)?;
        self.settle();
        Ok(())
    }

    pub fn orphan(&mut self, reference: &str, parent: Option<&str>) -> Result<(), String> {
        let now_ms = self.now_ms();
        let (before, pane) = self.change(reference, |pane| {
            pane.orphan = parent.map(|parent| Orphan {
                parent: parent.to_string(),
                since_ms: now_ms,
                ..Orphan::default()
            });
        })?;
        self.send_change(&before, &pane)?;
        self.settle();
        Ok(())
    }

    /// Stores a message in a group and returns its sequence number.
    pub fn post(&mut self, given: &JsonMap) -> Result<u64, String> {
        let mut given = given.clone();
        let Some(Json::String(group)) = given.remove("group") else {
            return Err("t.post: `group` is required".to_string());
        };
        let (group, owned) = self.group_id(&group).map_err(|error| format!("t.post: {error}"))?;
        let seq = self.last_seq.entry(group.clone()).or_insert(0);
        *seq += 1;
        let seq = *seq;
        let now_ms = self.now_ms();
        let author = given.remove("author").unwrap_or_else(|| Json::from("person"));
        let to = given.remove("to").unwrap_or_else(|| Json::Array(Vec::new()));
        let via_plugin = given.remove("via_plugin");
        let post = serde_json::json!({
            "number": seq,
            "at_ms": now_ms,
            "what": "post",
            "post": {
                "author": author,
                "to": to,
                "via_plugin": via_plugin,
                "delivery": given.remove("delivery"),
                "override": given.remove("override"),
                "body": given.remove("body").unwrap_or_else(|| Json::from("")),
            },
        });
        let logged = super::group_log::entry(&post).map_err(|error| format!("t.post: {error}"))?;
        let mut posted = Observation::new(Kind::MsgPosted, Subject::Group(group.clone()), now_ms)
            .with("entry", post);
        posted.owned = owned;
        if let Some(unknown) = given.keys().next() {
            return Err(format!(
                "t.post: `{unknown}` is not a field. The fields are group, author, to, via_plugin, delivery, override and body"
            ));
        }
        self.host.recorded().group_logs.entry(group.clone()).or_default().entries.push(logged);
        if let Some(via_plugin) = &via_plugin {
            let Some(plugin) = via_plugin.as_str() else {
                return Err("t.post: `via_plugin` must be a plugin name".into());
            };
            let Some(author) = author.as_str().filter(|author| zeno_msg::is_zeno(author)) else {
                return Err("t.post: `via_plugin` requires a Zeno author".into());
            };
            let mut recorded = self.host.recorded();
            let recipients: Vec<_> = recorded
                .world
                .groups
                .iter()
                .find(|kept| kept.group == group)
                .into_iter()
                .flat_map(|kept| &kept.members)
                .filter(|member| {
                    to.as_array().is_some_and(|to| {
                        to.iter().any(|name| name.as_str() == Some(member.name.as_str()))
                    })
                })
                .filter_map(|member| Some((member.name.clone(), member.pane.clone()?)))
                .collect();
            for (member, pane) in recipients {
                recorded.unread_plugin_posts.push((
                    plugin.to_string(),
                    Holding {
                        member,
                        pane: Some(pane),
                        group: group.clone(),
                        first: seq,
                        first_at_ms: now_ms,
                        authors: vec![author.to_string()],
                        can_ring: false,
                        ..Holding::default()
                    },
                ));
            }
        }
        self.send(posted);
        self.settle();
        Ok(seq)
    }

    fn send_holding(&mut self, group: &str, owned: bool, member: &str, holding: Option<&Holding>) {
        let holding = holding
            .map_or(Json::Null, |holding| serde_json::to_value(holding).unwrap_or(Json::Null));
        let mut changed =
            Observation::new(Kind::MsgHolding, Subject::Group(group.to_string()), self.now_ms())
                .with("member", member)
                .with("holding", holding);
        changed.owned = owned;
        self.send(changed);
    }

    pub fn read(&mut self, member: &str, group: &str, through: u64) -> Result<(), String> {
        let (group, owned) = self.group_id(group).map_err(|error| format!("t.read: {error}"))?;
        let mut read =
            Observation::new(Kind::MsgRead, Subject::Group(group.clone()), self.now_ms())
                .with("member", member)
                .with("place", through);
        read.owned = owned;

        let last = self.last_seq.get(&group).copied().unwrap_or(0);
        let held = {
            let mut recorded = self.host.recorded();
            recorded.unread_plugin_posts.retain(|(_, post)| {
                post.member != member || post.group != group || post.first > through
            });
            let at = recorded
                .holdings
                .iter()
                .position(|holding| holding.member == member && holding.group == group);
            at.map(|at| {
                if through >= last.max(recorded.holdings[at].first) {
                    recorded.holdings.remove(at);
                    None
                } else {
                    recorded.holdings[at].first = recorded.holdings[at].first.max(through + 1);
                    Some(recorded.holdings[at].clone())
                }
            })
        };
        self.send(read);
        if let Some(holding) = held {
            self.send_holding(&group, owned, member, holding.as_ref());
        }
        self.settle();
        Ok(())
    }

    pub fn holding(
        &mut self,
        member: &str,
        group: &str,
        given: Option<&JsonMap>,
    ) -> Result<(), String> {
        let (group, owned) = self.group_id(group).map_err(|error| format!("t.holding: {error}"))?;
        let holding = match given {
            Some(given) => {
                let mut holding: Holding = overlay("t.holding", given)?;
                if holding.authors.iter().any(|author| zeno_msg::is_zeno(author)) {
                    return Err(
                        "t.holding: use t.post with via_plugin for a plugin's unread post".into()
                    );
                }
                holding.member = member.to_string();
                holding.group.clone_from(&group);
                if holding.first_at_ms == 0 {
                    holding.first_at_ms = self.now_ms();
                }
                Some(holding)
            }
            None => None,
        };
        {
            let mut recorded = self.host.recorded();
            recorded.holdings.retain(|held| !(held.member == member && held.group == group));
            if let Some(mut holding) = holding.clone() {
                if holding.pane.is_none() {
                    holding.pane = recorded.world.pane(member).map(|pane| pane.id.clone());
                }
                recorded.holdings.push(holding);
            }
        }
        let held = self
            .host
            .recorded()
            .holdings
            .iter()
            .find(|held| held.member == member && held.group == group)
            .cloned();
        self.send_holding(&group, owned, member, held.as_ref());
        self.settle();
        Ok(())
    }

    pub fn busy(&mut self, participant: &str, answer: &str) -> Result<(), String> {
        let busy = Busy::parse(answer)
            .ok_or_else(|| format!("t.busy: `{answer}` is not busy, free or unknown"))?;
        let in_reach = match busy {
            Busy::Busy => Some(false),
            Busy::Free => Some(true),
            Busy::Unknown => None,
        };
        let (before, pane) = self.change(participant, |pane| pane.in_reach = in_reach)?;
        self.send_change(&before, &pane)?;
        self.settle();
        Ok(())
    }

    pub fn reach(&mut self, in_reach: bool) {
        self.host.recorded().world.person.in_reach = in_reach;
        let changed = Observation::new(Kind::PersonReach, Subject::None, self.now_ms())
            .with("in_reach", in_reach);
        self.send(changed);
        self.settle();
    }

    pub fn link(&mut self, machine: &str, up: bool) {
        let (mirrored, held) = {
            let mut recorded = self.host.recorded();
            recorded.remember_machine(machine);
            if up {
                recorded.down.remove(machine);
                recorded.link_returned(machine);
            } else {
                recorded.down.insert(machine.to_string());
            }
            let mirrored: Vec<String> = recorded
                .world
                .panes
                .iter()
                .filter(|pane| !pane.owned && pane.machine == machine)
                .map(|pane| pane.id.clone())
                .collect();
            let mut held = Vec::new();
            for holding in &mut recorded.holdings {
                let there = holding.pane.as_ref().is_some_and(|pane| mirrored.contains(pane));
                if there && holding.stale == up {
                    holding.stale = !up;
                    held.push(holding.clone());
                }
            }
            (mirrored, held)
        };
        self.host.lists.machine_changed(machine);
        let machine_event = Observation::new(
            Kind::MachineChanged,
            Subject::Machine(machine.to_string()),
            self.now_ms(),
        )
        .with("daemon", machine)
        .with("state", if up { "current" } else { "unreachable" });
        let mut mirrored_updates = Vec::new();
        let now_ms = self.now_ms();
        for id in mirrored {
            let restored = self.before_down.remove(&id);
            let mut before = (PaneState::Unknown, StateSource::Link);
            let updated = self.change(&id, |pane| {
                before = (pane.state, pane.state_source);
                (pane.state, pane.state_source) = match (up, restored) {
                    (false, _) => (PaneState::Unreachable, StateSource::Link),
                    (true, Some(restored)) => restored,
                    (true, None) => before,
                };
                pane.state_since_ms = Some(now_ms);
            });
            let Ok((earlier, pane)) = updated else { continue };
            if !up {
                self.before_down.insert(id, before);
            }
            mirrored_updates.push((earlier, pane));
        }
        self.send(Observation { owned: false, ..machine_event });
        for (before, pane) in mirrored_updates {
            self.send_change(&before, &pane).expect("valid fixture panes");
        }
        for holding in held {
            let owned = self.group_id(&holding.group).is_ok_and(|(_, owned)| owned);
            self.send_holding(
                &holding.group.clone(),
                owned,
                &holding.member.clone(),
                Some(&holding),
            );
        }
        self.settle();
    }

    pub fn emit(&mut self, name: &str, value: Json) -> Result<(), String> {
        let Some([plugin, namespace, event]) = crate::plugin::plugin_event_parts(name) else {
            return Err(format!(
                "t.emit: `{name}` is not another plugin's event, which is named plugin.<id>.<namespace>.<name>"
            ));
        };
        let emitted = Observation::new(Kind::Plugin, Subject::None, self.now_ms())
            .plugin_event(plugin, namespace, event, value);
        self.send(emitted);
        self.settle();
        Ok(())
    }

    pub fn drop_observations(&mut self, count: u64) {
        if count > 0 {
            self.dropping = Some((count, 0));
        }
    }

    pub fn advance(&mut self, by: Duration) {
        let mut remaining = by;
        // Bounded, so that a timer which keeps arming itself for now cannot hang a test.
        for _ in 0..100_000 {
            self.settle();
            let timer = self.runtime.run_timers();
            // A try's deadline is no timer of the plugin's, and it ends the try at its own time.
            let deadline = self
                .host
                .recorded()
                .next_deadline_at_ms()
                .map(|at_ms| Duration::from_millis(at_ms.saturating_sub(self.clock.now_ms())));
            let exec = self.host.next_exec();
            let next =
                [timer, deadline, exec, self.host.next_process()].into_iter().flatten().min();
            match next {
                Some(wait) if wait <= remaining => {
                    self.clock.advance(wait);
                    remaining -= wait;
                }
                _ => break,
            }
        }
        self.clock.advance(remaining);
        self.runtime.run_timers();
        self.settle();
    }

    fn configured(&mut self) -> Result<(), String> {
        self.runtime.configure(&self.settings);
        self.settle();
        let failed =
            self.runtime.status().into_iter().find(|status| {
                status.plugin == *self.source.id() && status.health == Health::Failed
            });
        match failed {
            Some(status) => {
                Err(status.problem.unwrap_or_else(|| "the plugin did not load".to_string()))
            }
            None => Ok(()),
        }
    }

    pub fn config(&mut self, root: JsonMap) -> Result<(), String> {
        self.settings.plugins.entry(self.source.id().to_string()).or_default().root = root;
        self.configured().map_err(|error| format!("t.config: {error}"))
    }

    pub fn pane_config(&mut self, reference: &str, differs: JsonMap) -> Result<(), String> {
        let pane = self.pane_id(reference).map_err(|error| format!("t.pane_config: {error}"))?;
        self.settings
            .plugins
            .entry(self.source.id().to_string())
            .or_default()
            .panes
            .insert(pane, differs);
        self.configured().map_err(|error| format!("t.pane_config: {error}"))
    }

    /// The next intent the plugin asked for that no assertion has looked at.
    pub fn expect_intent(&mut self, want: &JsonMap) -> Result<JsonMap, String> {
        let mut recorded = self.host.recorded();
        let Some(next) = recorded.submissions.get(recorded.asserted) else {
            return Err(format!(
                "expected the intent {}, and the plugin asked for nothing",
                Json::Object(want.clone())
            ));
        };
        let got = next.described();
        recorded.asserted += 1;
        match want.iter().find(|(key, value)| got.get(*key) != Some(*value)) {
            Some((key, _)) => Err(format!(
                "expected the intent {}, and the plugin asked for {}, which differs in `{key}`",
                Json::Object(want.clone()),
                Json::Object(got)
            )),
            None => Ok(got),
        }
    }

    /// Every intent no assertion has looked at, which this call looks at.
    pub fn intents(&mut self) -> Vec<JsonMap> {
        let mut recorded = self.host.recorded();
        let unseen = recorded.submissions[recorded.asserted..]
            .iter()
            .map(super::host::Submission::described)
            .collect();
        recorded.asserted = recorded.submissions.len();
        unseen
    }

    /// Every operation the plugin cancelled that no assertion has looked at, which this call
    /// looks at.
    pub fn cancels(&mut self) -> Vec<String> {
        let mut recorded = self.host.recorded();
        let unseen = recorded.cancelled[recorded.cancels_seen..].to_vec();
        recorded.cancels_seen = recorded.cancelled.len();
        unseen
    }

    /// The next cancel no assertion has looked at.
    pub fn expect_cancel(&mut self, operation: &str) -> Result<(), String> {
        let mut recorded = self.host.recorded();
        let Some(next) = recorded.cancelled.get(recorded.cancels_seen).cloned() else {
            return Err(format!(
                "expected the plugin to cancel `{operation}`, and it cancelled nothing"
            ));
        };
        recorded.cancels_seen += 1;
        if next == operation {
            Ok(())
        } else {
            Err(format!("expected the plugin to cancel `{operation}`, and it cancelled `{next}`"))
        }
    }

    /// Fails when the plugin asked for anything no assertion has looked at, a cancel included.
    pub fn expect_no_intent(&mut self) -> Result<(), String> {
        if let Some(asked) = self.intents().first() {
            return Err(format!(
                "expected no intent, and the plugin asked for {}",
                Json::Object(asked.clone())
            ));
        }
        match self.cancels().first() {
            Some(cancelled) => {
                Err(format!("expected no intent, and the plugin cancelled `{cancelled}`"))
            }
            None => Ok(()),
        }
    }

    /// Ends the try `which` names, as the daemon that acts on it would.
    pub fn finish(&mut self, which: &Finishing, ending: Ending) -> Result<(), String> {
        {
            let mut recorded = self.host.recorded();
            let id = match which {
                Finishing::Operation(operation) => {
                    let unanswered = || recorded.unanswered(operation);
                    recorded.in_flight(operation).or_else(unanswered).ok_or_else(|| {
                        format!("t.finish: no try is in flight under the operation `{operation}`")
                    })?
                }
                Finishing::Submission(id)
                    if recorded.is_in_flight(*id) || recorded.is_unanswered(*id) =>
                {
                    *id
                }
                Finishing::Submission(id) => {
                    return Err(format!("t.finish: no submission {id} is in flight"));
                }
            };
            if !recorded.was_sent(id) {
                return Err(format!(
                    "t.finish: submission {id} was never sent, since the link to its machine is \
                     down, so no daemon there can end it. It ends at its deadline, or once \
                     t.link brings the machine back"
                ));
            }
            let of_call = recorded
                .submissions
                .iter()
                .any(|sent| sent.id == id && matches!(sent.intent, Intent::Call { .. }));
            match &ending.detail {
                Some(Detail::Returned { .. }) if !of_call => {
                    return Err("t.finish: only a `zeno.pane.call` ends with a `result` and a \
                                `revision` that is text"
                        .to_string());
                }
                Some(Detail::CanvasWritten { .. }) if of_call => {
                    return Err("t.finish: the `revision` of a `zeno.pane.call` is text, such as \
                                \"a.4\""
                        .to_string());
                }
                _ => {}
            }
            recorded.finish(id, ending);
        }
        self.settle();
        Ok(())
    }

    /// The person answers the tracked post the plugin made under `operation`.
    pub fn answer_post(
        &mut self,
        operation: &str,
        answer: Option<String>,
        reply: Option<String>,
    ) -> Result<(), String> {
        let (plugin, answer) = {
            let mut recorded = self.host.recorded();
            let raised = recorded.submissions.iter().rev().find_map(|submission| match &submission
                .intent
            {
                Intent::Post { raised: Some(raised), about, options, group, .. }
                    if raised.operation == operation =>
                {
                    Some((submission.plugin.clone(), raised.clone(), about.clone(), options, group))
                }
                _ => None,
            });
            let Some((plugin, raised, pane, options, group)) = raised else {
                return Err(format!("no tracked post under `{operation}`"));
            };
            if let Some(answer) = &answer
                && !options.contains(answer)
            {
                return Err(format!(
                    "`{answer}` is not an option of the post, which offers {options:?}"
                ));
            }
            let entry = 2 * (recorded.banner_answers.len() as u64 + 1);
            let answer = BannerAnswer {
                operation: raised.operation,
                pane,
                data: raised.data,
                group: group.clone().unwrap_or_else(|| "banners".to_string()),
                question: entry - 1,
                entry,
                answer,
                reply,
            };
            recorded.banner_answers.push((plugin.clone(), answer.clone()));
            (plugin, answer)
        };
        self.runtime.deliver(msg_answered(&plugin, &answer, self.now_ms()));
        self.settle();
        Ok(())
    }

    /// The names of the commands the plugin registered.
    pub fn command_names(&self) -> Vec<String> {
        self.runtime.commands().into_iter().map(|command| command.name).collect()
    }

    /// Every message the plugin asked to have posted, in order.
    pub fn posted(&self) -> Vec<JsonMap> {
        self.host
            .recorded()
            .submissions
            .iter()
            .filter(|submission| submission.intent.name() == "post")
            .map(super::host::Submission::described)
            .collect()
    }

    pub fn overlays(&self) -> Vec<Json> {
        self.host.recorded().overlays.current()
    }

    pub fn overlay_action(&mut self, key: &str, button: &str) -> Result<(), String> {
        self.host.recorded().overlays.action(key, button)?;
        self.settle();
        Ok(())
    }

    pub fn overlay_feedback(&mut self, key: &str, fields: &JsonMap) -> Result<(), String> {
        self.host.recorded().overlays.feedback(key, fields)?;
        self.settle();
        Ok(())
    }

    pub fn overlay_applied(&mut self, key: &str, fields: &JsonMap) -> Result<(), String> {
        self.host.recorded().overlays.applied(key, fields)?;
        self.settle();
        Ok(())
    }

    pub fn workspace(&mut self, given: &JsonMap) -> Result<(), String> {
        for key in given.keys() {
            if !["windows", "focused_window", "focused_pane", "font_sizes"].contains(&key.as_str())
            {
                return Err(format!(
                    "t.workspace: `{key}` is not a field. The fields are windows, focused_window, \
                     focused_pane and font_sizes"
                ));
            }
        }
        let windows_update = given.get("windows").map(parse_fixture_windows).transpose()?;
        let focused_window_update = match given.get("focused_window") {
            None => None,
            Some(Json::Null) => Some(None),
            Some(Json::String(id)) => Some(Some(id.clone())),
            Some(_) => {
                return Err("t.workspace: `focused_window` must be a string or t.null".into());
            }
        };
        let focused_pane_update = match given.get("focused_pane") {
            None => None,
            Some(Json::Null) => Some(None),
            Some(Json::String(reference)) => {
                Some(Some(self.pane_id(reference).map_err(|e| format!("t.workspace: {e}"))?))
            }
            Some(_) => return Err("t.workspace: `focused_pane` must be a pane or t.null".into()),
        };
        let font_sizes_update = match given.get("font_sizes") {
            None => None,
            Some(Json::Object(sizes)) => {
                let mut offsets = BTreeMap::new();
                for (reference, offset) in sizes {
                    let pane = self.pane_id(reference).map_err(|e| format!("t.workspace: {e}"))?;
                    let offset = offset.as_i64().and_then(|offset| i32::try_from(offset).ok());
                    let offset = offset.ok_or("t.workspace: a font size is a whole number")?;
                    offsets.insert(pane, offset);
                }
                Some(offsets)
            }
            Some(_) => return Err("t.workspace: `font_sizes` must be a table by pane".into()),
        };
        let mut recorded = self.host.recorded();
        if let Some(offsets) = font_sizes_update {
            recorded.world.workspace.font_size_offsets = Some(offsets);
        }
        if let Some(windows) = windows_update {
            recorded.world.workspace.windows = windows;
        }
        if let Some(focused_window) = focused_window_update {
            recorded.world.workspace.focused_window = focused_window;
        }
        if let Some(focused_pane) = focused_pane_update {
            recorded.world.workspace.focused_pane = focused_pane;
        }
        Ok(())
    }

    pub fn window_closed(&mut self, window: &str) {
        {
            let mut recorded = self.host.recorded();
            if let Some(found) =
                recorded.world.workspace.windows.iter_mut().find(|entry| entry.id == window)
            {
                found.open = false;
            }
            if recorded.world.workspace.focused_window.as_deref() == Some(window) {
                recorded.world.workspace.focused_window = None;
                recorded.world.workspace.focused_pane = None;
            }
        }
        let event = Observation::new(Kind::WindowClosed, Subject::None, self.now_ms())
            .with("window", window);
        self.send(event);
        self.settle();
    }

    pub fn tab_reordered(&mut self, window: &str, tabs: Vec<String>) {
        let event = Observation::new(Kind::TabReordered, Subject::None, self.now_ms())
            .with("window", window)
            .with("tabs", tabs);
        self.send(event);
        self.settle();
    }

    pub fn canvas_steps(&self) -> Vec<Json> {
        self.host.recorded().canvas_steps.clone()
    }

    pub fn opened_urls(&self) -> Vec<String> {
        self.host.recorded().opened_urls.clone()
    }

    pub fn canvas_events(&self) -> Vec<Json> {
        self.host.recorded().canvas_events.clone()
    }

    pub fn records(&self) -> Vec<Json> {
        self.host
            .recorded()
            .records
            .iter()
            .filter(|record| record.visible)
            .map(|record| {
                serde_json::json!({
                    "namespace": record.namespace,
                    "key": record.key,
                    "pane": record.pane,
                    "value": record.value,
                    "durable": record.durable,
                    "set_at_ms": record.set_at_ms,
                })
            })
            .collect()
    }

    pub fn decorations(&self, reference: &str) -> Result<Vec<Json>, String> {
        let pane = self.pane_id(reference).map_err(|error| format!("t.decorations: {error}"))?;
        Ok(self
            .host
            .recorded()
            .decorations
            .iter()
            .filter(|drawn| drawn.pane == pane)
            .map(|drawn| {
                serde_json::json!({
                    "key": drawn.key,
                    "kind": drawn.decoration.kind.as_str(),
                    "text": drawn.decoration.text,
                    "tone": drawn.decoration.tone.as_str(),
                    "color": drawn.decoration.color,
                    "progress_percent": drawn.decoration.progress_percent,
                })
            })
            .collect())
    }

    pub fn emitted(&self) -> Vec<Json> {
        self.host.recorded().events.clone()
    }

    pub fn logged(&self) -> Vec<Logged> {
        let mut logged = self.logged.clone();
        logged.extend(
            zeno_core::diagnostics::poison::lock(&self.captured, "plugin.log").iter().cloned(),
        );
        logged
    }

    pub fn restart(&mut self, downtime: Duration) -> Result<(), String> {
        self.runtime.flush();
        self.clock.advance(downtime);
        // A restored pane's context is raised once, since whatever agent comes back starts one
        // no plugin has judged. A handoff keeps it.
        for pane in &mut self.host.recorded().world.panes {
            pane.context_generation += 1;
        }
        let store = self.store.clone();
        self.replace_runtime(store, "restored").map_err(|error| format!("t.restart: {error}"))
    }

    /// Loads the plugin again in the runtime it has, as `zeno plugin reload` does: its store
    /// and what the daemon has in flight stay, and its listeners, watches and timers start over.
    pub fn reload(&mut self) -> Result<(), String> {
        let id = self.source.id().clone();
        self.runtime.reload(&id).ok_or_else(|| "t.reload: the plugin is not loaded".to_string())?;
        self.settle();
        Ok(())
    }

    /// How many calls that act reached the daemon, whatever it answered.
    pub fn calls(&self) -> u64 {
        self.host.recorded().calls
    }

    /// Has the daemon refuse each call that would begin a try, for `reason`, until told none.
    pub fn refuse(&mut self, reason: Option<Reason>) {
        self.host.recorded().refuse_with = reason;
    }

    /// Hands the plugin's state to a successor, which loads it from what was exported.
    pub fn handoff(&mut self) -> Result<(), String> {
        self.runtime.quiesce();
        self.settle();
        let successor = MemoryStore::new();
        // The file first and then what is in memory, which is newer where a save has failed.
        successor.import(self.store.export());
        successor.import(self.runtime.export());
        self.replace_runtime(successor, "handoff").map_err(|error| format!("t.handoff: {error}"))
    }

    /// A handoff the successor refused: this runtime carries on and is told to judge again.
    pub fn handoff_refused(&mut self) -> Result<(), String> {
        self.runtime.quiesce();
        self.host.recorded().restart_acting();
        self.runtime.resume();
        let resync =
            Observation::new(Kind::Resync, Subject::None, self.now_ms()).with("dropped", 0);
        self.runtime.deliver(resync);
        self.runtime.run_timers();
        self.settle();
        Ok(())
    }

    /// A window sends a selection only to an action that asks for one, so a test may not either.
    fn selection_for(&self, id: &str, selection: Option<&str>) -> Result<Option<String>, String> {
        let asks = |action: &ActionSpec| {
            action.id != id || action.when.as_ref().is_some_and(PaneFilter::asks_for_selection)
        };
        if selection.is_some() && !self.runtime.actions().iter().all(asks) {
            return Err(format!(
                "t.run_action: `{id}` is never given a selection, since its `when` does not have \
                 `selection = true`"
            ));
        }
        Ok(selection.map(str::to_string))
    }

    pub fn run_action(
        &mut self,
        name: &str,
        args: JsonMap,
        pane: Option<&str>,
        selection: Option<&str>,
    ) -> Result<Ran, String> {
        let id = if name.contains('.') {
            name.to_string()
        } else {
            format!("{}.{name}", self.source.id())
        };
        let pane = match pane {
            Some(reference) => {
                Some(self.pane_id(reference).map_err(|error| format!("t.run_action: {error}"))?)
            }
            None => None,
        };
        let selection = self.selection_for(&id, selection)?;
        let call = Call { args, pane, selection, ..Call::from(Caller::Api) };
        let ran = self.runtime.start_action(&id, &call);
        self.settle();
        Ok(ran)
    }

    /// Loads the preview of one of the plugin's link rules, as a pointer resting on a match does.
    pub fn link_preview(
        &mut self,
        rule: &str,
        text: Vec<u8>,
        captures: Vec<Option<Vec<u8>>>,
        pane: Option<&str>,
    ) -> Result<Ran, String> {
        let pane = match pane {
            Some(reference) => {
                self.pane_id(reference).map_err(|error| format!("t.link_preview: {error}"))?
            }
            None => String::new(),
        };
        let link = PluginLinkClick {
            pane: PaneId::new(&pane),
            daemon: DaemonId::new("local"),
            text,
            captures,
        };
        let plugin = self.source.id().to_string();
        let call = Call { link: Some(link), ..Call::from(Caller::Hover) };
        let ran = self.runtime.start_link_preview(&plugin, rule, &call);
        self.settle();
        Ok(ran)
    }

    /// Runs an action as a person at a window does, so its handler may ask them.
    pub fn start_action(
        &mut self,
        name: &str,
        args: JsonMap,
        pane: Option<&str>,
        selection: Option<&str>,
    ) -> Result<Ran, String> {
        let id = if name.contains('.') {
            name.to_string()
        } else {
            format!("{}.{name}", self.source.id())
        };
        let pane = match pane {
            Some(reference) => {
                Some(self.pane_id(reference).map_err(|error| format!("t.run_action: {error}"))?)
            }
            None => None,
        };
        let selection = self.selection_for(&id, selection)?;
        let call = Call { args, pane, selection, interactive: true, ..Call::from(Caller::Omni) };
        let ran = self.runtime.start_action(&id, &call);
        self.settle();
        Ok(ran)
    }

    /// The person answers a prompt or dismisses it: the one named, or the newest still waiting.
    pub fn answer_prompt(&mut self, id: Option<u64>, answer: Answer) -> Result<Ran, String> {
        let prompts = self.runtime.prompts();
        let Some(id) = id.or_else(|| prompts.last().map(|prompt| prompt.id)) else {
            return Err("no handler is waiting on the person".to_string());
        };
        let asked = prompts.iter().find(|prompt| prompt.id == id).map(|prompt| &prompt.asks.kind);
        let takes_several = matches!(asked, Some(PluginAsks::Pick(pick)) if pick.multiple);
        let reply = match answer {
            Answer::Dismissed => None,
            Answer::Picked(ids) if takes_several => Some(PluginReply::Picked(ids)),
            Answer::Picked(_) => {
                return Err("t.answer_prompt: this prompt takes one answer, not a list".into());
            }
            Answer::Text(_) if takes_several => {
                return Err("t.answer_prompt: this pick takes a list of the ids ticked".into());
            }
            Answer::Text(typed) if matches!(asked, Some(PluginAsks::Confirm(_))) => {
                Some(PluginReply::Confirmed { typed })
            }
            Answer::Text(text) => Some(PluginReply::Text(text)),
            Answer::Yes => Some(PluginReply::Confirmed { typed: String::new() }),
        };
        let ran = self.runtime.answer_prompt(id, reply);
        self.settle();
        Ok(ran)
    }

    pub fn run_command(
        &mut self,
        argv: &[String],
        pane: Option<&str>,
        cwd: Option<String>,
    ) -> Result<Ran, String> {
        let pane = match pane {
            Some(reference) => {
                Some(self.pane_id(reference).map_err(|error| format!("t.run_command: {error}"))?)
            }
            None => None,
        };
        let ran = self
            .runtime
            .start_command(argv, &Call { pane, cwd, interactive: true, ..Call::from(Caller::Cli) });
        self.settle();
        Ok(ran)
    }

    /// The plugin's stored state as the bytes a daemon would write.
    pub fn stored(&mut self) -> Option<Vec<u8>> {
        self.runtime.flush();
        self.store.file(&self.source.identity())
    }

    pub fn fail_saves(&self, failing: bool) {
        self.store.fail_saves(failing);
    }

    pub fn now(&self) -> u64 {
        self.now_ms()
    }
}

fn parse_fixture_windows(raw_windows: &Json) -> Result<Vec<crate::workspace::Window>, String> {
    use crate::workspace::{Tab, Window};
    let list = match raw_windows {
        Json::Array(list) => list.as_slice(),
        Json::Object(empty) if empty.is_empty() => &[],
        _ => return Err("t.workspace: `windows` must be a list".into()),
    };
    let mut windows = Vec::with_capacity(list.len());
    for raw in list {
        let Some(obj) = raw.as_object() else {
            return Err("t.workspace: each window must be a table".into());
        };
        let id = obj
            .get("id")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("t.workspace: each window needs a non-empty `id`")?
            .to_string();
        let open = obj.get("open").and_then(Json::as_bool).unwrap_or(true);
        let title = obj.get("title").and_then(Json::as_str).map(str::to_string);
        let tabs = match obj.get("tabs") {
            None => Vec::new(),
            Some(raw_tabs) => {
                let tab_list = match raw_tabs {
                    Json::Array(list) => list.as_slice(),
                    Json::Object(empty) if empty.is_empty() => &[],
                    _ => return Err("t.workspace: window `tabs` must be a list".into()),
                };
                let mut parsed = Vec::with_capacity(tab_list.len());
                for raw_tab in tab_list {
                    let Some(tab_obj) = raw_tab.as_object() else {
                        return Err("t.workspace: each tab must be a table".into());
                    };
                    let tab_id = tab_obj
                        .get("id")
                        .and_then(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or("t.workspace: each tab needs a non-empty `id`")?
                        .to_string();
                    let zoomed = tab_obj
                        .get("zoomed")
                        .and_then(Json::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let layout = match tab_obj.get("layout") {
                        None | Some(Json::Null) => None,
                        Some(layout) => {
                            Some(serde_json::from_value(layout.clone()).map_err(|_| {
                                format!(
                                    "t.workspace: tab {tab_id}'s `layout` must be a tree of \
                                     {{ pane, daemon }} and {{ axis, ratio, first, second }}, \
                                     where axis is \"columns\" or \"rows\""
                                )
                            })?)
                        }
                    };
                    parsed.push(Tab {
                        id: tab_id,
                        window: id.clone(),
                        name: tab_obj.get("name").and_then(Json::as_str).map(str::to_string),
                        color: tab_obj.get("color").and_then(Json::as_str).map(str::to_string),
                        zoomed,
                        layout,
                    });
                }
                parsed
            }
        };
        let active_tab = match obj.get("active_tab") {
            Some(Json::Null) => None,
            Some(Json::String(tab_id)) => Some(tab_id.clone()),
            Some(_) => return Err("t.workspace: `active_tab` must be a string".into()),
            None => tabs.first().map(|tab| tab.id.clone()),
        };
        windows.push(Window {
            id,
            title,
            open,
            active_tab,
            frame: None,
            display: None,
            full_screen: false,
            sidebar: obj.get("sidebar").and_then(Json::as_bool).unwrap_or(true),
            sidebar_width_points: None,
            floating: Vec::new(),
            tabs,
        });
    }
    Ok(windows)
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use crate::loader::Layer;
    use zeno_core::overlay::{Delivery, Features};

    #[test]
    fn a_spotlight_is_kept_only_while_the_plugin_answers_a_persons_gesture() {
        let manifest = "name = \"subject\"\nversion = \"1.0.0\"\napi = \"0.8\"\n";
        let source = PluginSource::in_memory(
            manifest,
            &[(
                "init.lua",
                r#"
                local function spot(key)
                    assert(ui.overlay(key, {
                        window = "window-1", at = { role = "window", position = "top_right" },
                        emphasis = "spotlight",
                        card = { title = key, actions = { { id = "next", label = "Next" } } },
                    }))
                end
                local asked = false
                local later = zeno.watch({ "pane.state" }, function()
                    if asked then spot("from_watch") end
                end)
                local runs = 0
                zeno.action("guide", { title = "Guide" }, function()
                    runs = runs + 1
                    spot("run" .. runs)
                end)
                zeno.on("ui.feedback", function(e)
                    if e.button ~= "next" then return end
                    spot("next")
                    asked = true
                    later:run()
                end)
            "#,
            )],
            Layer::Local,
        )
        .unwrap();
        let mut harness = Harness::new(&source).unwrap();
        harness.host.recorded().overlays.features = Some(Features::all());
        let emphasis = |harness: &Harness, key: &str| {
            let cards = harness.overlays();
            let card = cards.iter().find(|card| card["key"] == key);
            card.map(|card| card["spec"]["emphasis"].clone())
        };
        let run = |harness: &mut Harness, caller: Caller| {
            let id = format!("{}.guide", harness.source.id());
            let call = Call { interactive: true, ..Call::from(caller) };
            let ran = harness.runtime.start_action(&id, &call);
            harness.settle();
            assert!(matches!(&ran, Ran::Done(outcome) if outcome.exit == 0), "{ran:?}");
        };

        run(&mut harness, Caller::Key);
        assert_eq!(emphasis(&harness, "run1"), Some("spotlight".into()));
        run(&mut harness, Caller::Canvas);
        assert_eq!(
            emphasis(&harness, "run2"),
            Some("ring".into()),
            "a canvas's page can run an action with nobody touching anything"
        );
        harness.run_action("guide", JsonMap::new(), None, None).unwrap();
        assert_eq!(emphasis(&harness, "run3"), Some("ring".into()));

        harness.overlay_action("run1", "next").unwrap();
        assert_eq!(emphasis(&harness, "next"), Some("spotlight".into()));
        assert_eq!(
            emphasis(&harness, "from_watch"),
            Some("ring".into()),
            "a watch the listener asked for runs after the listener, answering nobody"
        );
    }

    #[test]
    fn a_submitted_handler_that_removes_its_card_acknowledges_delivery_first() {
        let manifest = "name = \"subject\"\nversion = \"1.0.0\"\napi = \"0.8\"\n";
        let source = PluginSource::in_memory(
            manifest,
            &[(
                "init.lua",
                r#"
                local function publish(key, title)
                    assert(ui.overlay(key, {
                        window = "window-1", at = { role = "window", position = "center" },
                        card = { title = title }
                    }))
                end
                zeno.action("ask", { title = "Ask" }, function()
                    publish("status", "Waiting")
                    local generation, why = ui.overlay("reply", {
                        window = "window-1", at = { role = "window", position = "center" },
                        card = { title = "A note", composer = {} }
                    })
                    assert(generation, why)
                end)
                zeno.on("ui.feedback", function(e)
                    if e.signal ~= "submitted" then return end
                    ui.remove_overlay("status")
                    publish("status", "Received")
                    ui.remove_overlay(e.key)
                    publish(e.key, "Sent")
                end)
            "#,
            )],
            Layer::Local,
        )
        .unwrap();
        let mut harness = Harness::new(&source).unwrap();
        harness.host.recorded().overlays.features = Some(Features::all());
        let action = harness.run_action("ask", JsonMap::new(), None, None).unwrap();
        assert!(matches!(action, Ran::Done(outcome) if outcome.exit == 0));
        let watch =
            serde_json::json!({ "signal": "submitted", "submission": "one", "text": "Hello" });
        harness.overlay_feedback("reply", watch.as_object().unwrap()).unwrap();
        let cards = harness.overlays();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["spec"]["card"]["title"], "Received");
        assert_eq!(cards[1]["spec"]["card"]["title"], "Sent");
        let host = harness.host.recorded();
        assert_eq!(host.overlays.receipts.len(), 1);
        assert_eq!(host.overlays.receipts[0].delivery, Delivery::Delivered);
    }
}
