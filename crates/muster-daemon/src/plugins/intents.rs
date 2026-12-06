//! The intents plugins submit, and the `plugin-intents` thread that carries them out
//! (`docs/lua-plugins.md`, section 4.5; `docs/contracts.md`, sections 4 and 5.4).
//!
//! A handler's call only queues: [`Intents::submit`] checks the plugin's limits, gives the
//! submission its id and returns. The thread takes the session lock to carry each one out, and
//! what ends it, then or later, sends the plugin an `intent.done` on the worker's channel.
//!
//! Locks are taken in one order: the session's, then the table's, then the queue's. The thread
//! holds neither of the last two while it carries an intent out, since that takes the session's.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use muster_api as api;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto::{self as proto, pane_request};
use muster_lua::host::{
    Expect, Guards, HoldingGuard, Intent, Kind, Observation, OpKey, PluginId, Refused as Declined,
    Subject, TypedAs, caps,
};

use super::worker::ToWorker;
use crate::api::Cause;
use crate::api::linked::{Lost, Reaching};
use crate::compaction::{self, ExpectSession};
use crate::messages::{self, Answered, PluginPost, PostEnded, Said, TellPerson};
use crate::ready_line;
use crate::session::{Asking, Refused, Shared};

/// How long the outcome of a submission is remembered, for `muster.retry`.
const REMEMBERED: Duration = Duration::from_mins(10);

/// Each plugin's intents a second, and how many it may submit at once past that rate.
const PER_SECOND: f64 = 20.0;
const BURST: f64 = 40.0;

/// How many intents that type may go to one pane from one plugin in a minute.
const TYPING_PER_MINUTE: usize = 4;

/// Which of an intent's completions this is: its line, or the prompt it was to be followed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Line,
    Then,
}

impl Step {
    fn of(word: &str) -> Option<Step> {
        match word {
            "line" => Some(Step::Line),
            "then" => Some(Step::Then),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Step::Line => "line",
            Step::Then => "then",
        }
    }
}

/// The subject pane as it stood when the intent was submitted, which `intent.done` repeats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Subjected {
    pub(crate) session: Option<String>,
    pub(crate) context: u64,
}

/// Who asked for an intent another daemon or a program sent this one, which chose its
/// submission's id: ids from two origins never meet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Origin {
    /// Another machine's daemon, by the name this daemon's link calls it.
    Machine(String),
    /// A program, by the name its Hello gave.
    Program(String),
}

/// One step of a submission that has ended, as `intent.done` says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepEnded {
    pub(crate) step: String,
    pub(crate) outcome: String,
    pub(crate) reason: String,
}

impl StepEnded {
    fn of(done: &Observation) -> StepEnded {
        let word = |name: &str| {
            done.body.get(name).and_then(|value| value.as_str()).unwrap_or_default().to_string()
        };
        StepEnded { step: word("step"), outcome: word("outcome"), reason: word("reason") }
    }
}

/// What a submission has come to so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Progress {
    pub(crate) steps: Vec<StepEnded>,
    /// A step is still to end.
    pub(crate) pending: bool,
}

/// What [`Intents::take_carried`] did with a submission.
#[derive(Debug)]
pub(crate) enum Taken {
    /// It was known already: what it has come to.
    Known(Progress),
    /// It is queued, and the thread answers with what it came to at once.
    Queued(Receiver<Progress>),
}

/// An intent waiting for the thread.
#[derive(Debug)]
struct Submitted {
    id: u64,
    plugin: PluginId,
    key: OpKey,
    intent: Intent,
    /// Where to send what a carried submission came to at once.
    answer: Option<Sender<Progress>>,
    /// How many times it was carried out before; see [`Open::attempt`].
    attempt: u32,
    /// Where a retried submission ended `lost`.
    lost_to: Option<LostTo>,
}

/// The machine a submission ended `lost` to, and how it was asked there, which its retry
/// repeats: that machine knows it only under the path it came by.
#[derive(Debug, Clone)]
struct LostTo {
    machine: String,
    /// Asked as an API request, rather than as a message posted to a group's home there.
    requested: bool,
}

/// A submission not yet ended.
#[derive(Debug)]
struct Open {
    plugin: PluginId,
    key: OpKey,
    intent: &'static str,
    pane: Option<String>,
    subjected: Subjected,
    /// Whether it ends with a `then` step after its `line` step.
    follows: bool,
    /// Its `line` step's `intent.done`, once sent, which a retry sends again with the last.
    line_done: Option<Observation>,
    /// Who asked, and under which submission, for one this daemon's plugins did not submit.
    carried: Option<(Origin, u64)>,
    /// The linked machine it was carried to, whose daemon ends its steps.
    awaiting: Option<String>,
    /// Whether it was carried there as an API request.
    requested: bool,
    /// What to carry out again on a retry, for one of this daemon's plugins' own.
    again: Option<Again>,
    /// 0, or how many times a retry has carried it out again: an answer to an earlier attempt,
    /// still queued when the retry began, is not this attempt's.
    attempt: u32,
    /// Where a retried submission ended `lost`. Once it is retried, an outcome that means that
    /// machine was not asked leaves it `lost`: it may still have run there.
    lost_to: Option<LostTo>,
    at: Instant,
}

/// A plugin's submission as it was made, which a retry of one that ended `lost` makes again
/// under its id.
#[derive(Debug, Clone)]
struct Again {
    key: OpKey,
    intent: Intent,
    subjected: Subjected,
}

/// What a submission ended as, kept for a retry.
#[derive(Debug)]
struct Remembered {
    plugin: PluginId,
    /// Each step's `intent.done`, in order.
    done: Vec<Observation>,
    /// It ended `lost`: whether it was carried out is not known here.
    lost: bool,
    carried: Option<(Origin, u64)>,
    /// The linked machine it was carried to.
    machine: Option<String>,
    requested: bool,
    /// What to carry out again, for one that ended `lost`.
    again: Option<Again>,
    attempt: u32,
    at: Instant,
}

impl Remembered {
    fn lost_to(&self) -> Option<LostTo> {
        let machine = self.machine.clone()?;
        Some(LostTo { machine, requested: self.requested })
    }
}

/// How often each plugin has submitted lately.
#[derive(Debug, Default)]
struct Rates {
    /// Each plugin's tokens and when they were last topped up.
    buckets: HashMap<PluginId, (f64, Instant)>,
    /// When each plugin last sent an intent that types to each pane.
    typed: HashMap<(PluginId, String), VecDeque<Instant>>,
}

impl Rates {
    /// Takes one submission's room, unless the plugin is past its rate or past what one pane may
    /// be sent.
    fn admit(&mut self, plugin: &PluginId, typing_to: Option<&str>, now: Instant) -> bool {
        let (tokens, topped) = self.buckets.entry(plugin.clone()).or_insert((BURST, now));
        let refill = now.saturating_duration_since(*topped).as_secs_f64() * PER_SECOND;
        *tokens = (*tokens + refill).min(BURST);
        *topped = now;
        if *tokens < 1.0 {
            return false;
        }
        if let Some(pane) = typing_to {
            let sent = self.typed.entry((plugin.clone(), pane.to_string())).or_default();
            while sent.front().is_some_and(|at| now.saturating_duration_since(*at) >= MINUTE) {
                sent.pop_front();
            }
            if sent.len() >= TYPING_PER_MINUTE {
                return false;
            }
            sent.push_back(now);
        }
        *tokens -= 1.0;
        true
    }
}

const MINUTE: Duration = Duration::from_mins(1);

/// Where this daemon's submission ids start: from the clock, so that ids only rise across a
/// restart or a successor, and a daemon that remembers another's by its id never takes a new
/// one for an old one.
fn first_id() -> u64 {
    crate::state_since::now_ms().saturating_mul(1000)
}

#[derive(Debug, Default)]
struct Table {
    next_id: u64,
    open: BTreeMap<u64, Open>,
    in_flight: HashMap<(PluginId, OpKey), u64>,
    remembered: HashMap<u64, Remembered>,
    /// Each carried submission's id here, by who asked and their id for it.
    carried: HashMap<(Origin, u64), u64>,
    rates: Rates,
}

impl Table {
    fn forget_old(&mut self, now: Instant) {
        self.remembered
            .retain(|_, remembered| now.saturating_duration_since(remembered.at) < REMEMBERED);
        let (open, remembered) = (&self.open, &self.remembered);
        self.carried.retain(|_, id| open.contains_key(id) || remembered.contains_key(id));
    }

    /// How many of its own submissions a plugin here has open.
    fn waiting(&self, plugin: &PluginId) -> usize {
        self.open.values().filter(|open| open.plugin == *plugin && open.carried.is_none()).count()
    }

    fn progress(&self, id: u64) -> Option<Progress> {
        if let Some(open) = self.open.get(&id) {
            let steps = open.line_done.iter().map(StepEnded::of).collect();
            return Some(Progress { steps, pending: true });
        }
        let remembered = self.remembered.get(&id)?;
        Some(Progress {
            steps: remembered.done.iter().map(StepEnded::of).collect(),
            pending: false,
        })
    }

    /// Ends `open`'s hold on its operation, which only a plugin's own submission has.
    fn release(&mut self, id: u64, open: &Open) {
        let key = (open.plugin.clone(), open.key.clone());
        if self.in_flight.get(&key) == Some(&id) {
            self.in_flight.remove(&key);
        }
    }
}

#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<Submitted>,
    stopping: bool,
    /// The thread takes nothing more from `waiting`, as for a handoff.
    frozen: bool,
    /// The thread is carrying an intent out.
    carrying: bool,
}

/// Where the ends of submissions go: a plugin here hears its own, and another machine's daemon
/// is sent the steps of one it asked for.
#[derive(Debug)]
struct Out {
    worker: Sender<ToWorker>,
    shared: OnceLock<Weak<Shared>>,
}

/// The table of intents in flight and the queue the `plugin-intents` thread serves.
#[derive(Debug)]
pub(crate) struct Intents {
    table: Mutex<Table>,
    queue: Mutex<Queue>,
    ready: Condvar,
    out: Out,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Intents {
    pub(super) fn new(worker: Sender<ToWorker>) -> Intents {
        Intents {
            table: Mutex::new(Table { next_id: first_id(), ..Table::default() }),
            queue: Mutex::default(),
            ready: Condvar::new(),
            out: Out { worker, shared: OnceLock::new() },
            thread: Mutex::new(None),
        }
    }

    /// Starts the thread. A second call does nothing.
    pub(super) fn start(self: &Arc<Self>, shared: Weak<Shared>) {
        let mut thread = poison::lock(&self.thread, "daemon.plugins.intents.thread");
        if thread.is_some() {
            return;
        }
        let _ = self.out.shared.set(shared.clone());
        let intents = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("plugin-intents".to_string())
            .spawn(move || intents.serve(&shared));
        match spawned {
            Ok(handle) => *thread = Some(handle),
            Err(error) => log::error(
                "plugin.intents.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "no plugin's intent is carried out on this daemon; each one \
                                 submitted waits until the daemon restarts",
                    "check" => "whether the daemon is out of threads",
                },
            ),
        }
    }

    /// Queues an intent and returns its submission's id, or the id of the same operation still
    /// in flight, which is not submitted again. Refused with `queue_full` past 256 waiting; past
    /// a rate limit the intent is taken and ends `refused` with `rate_limited`.
    pub(crate) fn submit(
        &self,
        plugin: &PluginId,
        key: OpKey,
        intent: Intent,
        subjected: Subjected,
    ) -> Result<u64, Declined> {
        let now = Instant::now();
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        let in_flight = (plugin.clone(), key.clone());
        if let Some(id) = table.in_flight.get(&in_flight) {
            return Ok(*id);
        }
        if table.waiting(plugin) >= caps::INTENTS_WAITING_PER_PLUGIN {
            return Err(Declined::because("queue_full"));
        }
        table.next_id += 1;
        let id = table.next_id;
        let typing_to = types(&intent).then(|| intent.pane()).flatten();
        let admitted = table.rates.admit(plugin, typing_to, now);
        table.open.insert(
            id,
            Open {
                plugin: plugin.clone(),
                key: key.clone(),
                intent: intent.name(),
                pane: intent.pane().map(str::to_string),
                subjected: subjected.clone(),
                follows: intent.follows(),
                line_done: None,
                carried: None,
                awaiting: None,
                requested: false,
                again: Some(Again { key: key.clone(), intent: intent.clone(), subjected }),
                attempt: 0,
                lost_to: None,
                at: now,
            },
        );
        table.in_flight.insert(in_flight, id);
        if !admitted {
            log::warn(
                "plugin.rate_limited",
                fields! {
                    "plugin" => plugin,
                    "id" => id,
                    "intent" => intent.name(),
                    "impact" => "the intent ends refused with rate_limited, and nothing is done",
                    "check" => "the plugin's handlers: one that submits on every observation \
                                rather than on a change is the usual cause",
                },
            );
            Self::close(&mut table, &self.out, id, "refused", Some("rate_limited"));
            return Ok(id);
        }
        drop(table);
        let mut queue = poison::lock(&self.queue, "daemon.plugins.intents.queue");
        queue.waiting.push_back(Submitted {
            id,
            plugin: plugin.clone(),
            key,
            intent,
            answer: None,
            attempt: 0,
            lost_to: None,
        });
        drop(queue);
        // All, since a freeze waits on the same condition as the thread.
        self.ready.notify_all();
        Ok(id)
    }

    /// Queues an intent another daemon or a program asked for under `submission`, or answers
    /// with what it has come to when that submission is known already. One known to have ended
    /// `lost` here runs again under its id, so a message it posts at a home elsewhere keeps its
    /// operation and is posted once. The plugin's own daemon applied its rates and its cap, and
    /// a program is held to none.
    pub(crate) fn take_carried(
        &self,
        origin: Origin,
        submission: u64,
        plugin: &PluginId,
        key: OpKey,
        intent: Intent,
    ) -> Taken {
        let now = Instant::now();
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        table.forget_old(now);
        let carried = (origin, submission);
        let known = table.carried.get(&carried).copied();
        let lost = known.filter(|id| table.remembered.get(id).is_some_and(|ended| ended.lost));
        if lost.is_none()
            && let Some(progress) = known.and_then(|id| table.progress(id))
        {
            return Taken::Known(progress);
        }
        let (id, attempt, lost_to) =
            if let Some(ended) = lost.and_then(|id| Some((id, table.remembered.remove(&id)?))) {
                (ended.0, ended.1.attempt + 1, ended.1.lost_to())
            } else {
                table.next_id += 1;
                (table.next_id, 0, None)
            };
        table.open.insert(
            id,
            Open {
                plugin: plugin.clone(),
                key: key.clone(),
                intent: intent.name(),
                pane: intent.pane().map(str::to_string),
                subjected: Subjected::default(),
                follows: intent.follows(),
                line_done: None,
                carried: Some(carried.clone()),
                awaiting: None,
                requested: false,
                again: None,
                attempt,
                lost_to: lost_to.clone(),
                at: now,
            },
        );
        table.carried.insert(carried, id);
        drop(table);
        let (answer, answered) = mpsc::channel();
        let submitted = Submitted {
            id,
            plugin: plugin.clone(),
            key,
            intent,
            answer: Some(answer),
            attempt,
            lost_to,
        };
        poison::lock(&self.queue, "daemon.plugins.intents.queue").waiting.push_back(submitted);
        self.ready.notify_all();
        Taken::Queued(answered)
    }

    /// Sends again the outcome of a submission that has ended, or does nothing for one still in
    /// flight. One that ended `lost` is carried out again under its id instead, and the machine
    /// that may have carried it out answers from what it remembers; declined `unreachable` while
    /// no link to that machine is up. A submission is known for 10 minutes after it ends.
    pub(crate) fn retry(&self, plugin: &PluginId, id: u64) -> Result<(), Declined> {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        table.forget_old(Instant::now());
        if table.open.get(&id).is_some_and(|open| open.plugin == *plugin && open.carried.is_none())
        {
            return Ok(());
        }
        let Some(remembered) = table
            .remembered
            .get(&id)
            .filter(|remembered| remembered.carried.is_none() && remembered.plugin == *plugin)
        else {
            return Err(Declined::because("unknown_submission"));
        };
        if !remembered.lost {
            for done in &remembered.done {
                let _ = self.out.worker.send(ToWorker::Completed(done.clone()));
            }
            return Ok(());
        }
        let Some(again) = remembered.again.clone() else {
            return Err(Declined::because("unknown_submission"));
        };
        // Declined rather than ended `lost` again, so a handler that retries on `lost` cannot
        // spin while the machine cannot be asked.
        if remembered.machine.as_deref().is_some_and(|machine| !self.linked(machine)) {
            return Err(Declined::because("unreachable"));
        }
        let Some(lost) = table.remembered.remove(&id) else { return Ok(()) };
        let (attempt, lost_to) = (lost.attempt + 1, lost.lost_to());
        let Again { key, intent, subjected } = again.clone();
        table.open.insert(
            id,
            Open {
                plugin: plugin.clone(),
                key: key.clone(),
                intent: intent.name(),
                pane: intent.pane().map(str::to_string),
                subjected,
                follows: intent.follows(),
                line_done: None,
                carried: None,
                awaiting: None,
                again: Some(again),
                requested: lost_to.as_ref().is_some_and(|lost| lost.requested),
                attempt,
                lost_to: lost_to.clone(),
                at: Instant::now(),
            },
        );
        table.in_flight.entry((plugin.clone(), key.clone())).or_insert(id);
        drop(table);
        log::info(
            "plugin.intent.retried",
            fields! { "plugin" => plugin, "id" => id, "intent" => intent.name() },
        );
        let submitted =
            Submitted { id, plugin: plugin.clone(), key, intent, answer: None, attempt, lost_to };
        poison::lock(&self.queue, "daemon.plugins.intents.queue").waiting.push_back(submitted);
        self.ready.notify_all();
        Ok(())
    }

    /// Whether a request can be carried to the machine the link calls `machine`: its link is up
    /// and this daemon has caught up with its panes.
    fn linked(&self, machine: &str) -> bool {
        let shared = self.out.shared.get().and_then(Weak::upgrade);
        shared.is_some_and(|shared| {
            shared.api.linked.named(machine).is_some_and(|reaching| reaching.carrier.is_some())
        })
    }

    /// One step of submission `id` ended. Its last step closes it.
    pub(crate) fn ended(&self, id: u64, step: Step, outcome: &str, reason: Option<&str>) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        Self::step_ended(&mut table, &self.out, id, step, outcome, reason);
    }

    /// [`Intents::ended`] for attempt `attempt` of submission `id`, ignored once another began.
    fn attempt_ended(&self, id: u64, attempt: u32, outcome: &str, reason: Option<&str>) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        let Some(open) = table.open.get(&id).filter(|open| open.attempt == attempt) else {
            return;
        };
        let (outcome, reason) = unasked_stays_lost(open, outcome, reason);
        Self::step_ended(&mut table, &self.out, id, Step::Line, outcome, reason);
    }

    /// [`Intents::ended`] under the table's lock. A `line` step that has ended already is not
    /// ended again, as when a machine's push and its answer both carry it.
    fn step_ended(
        table: &mut Table,
        out: &Out,
        id: u64,
        step: Step,
        outcome: &str,
        reason: Option<&str>,
    ) {
        let Some(open) = table.open.get_mut(&id) else { return };
        if step == Step::Line && open.line_done.is_some() {
            return;
        }
        let last = step == Step::Then || !open.follows;
        if !last {
            let done = completion(id, open, step, outcome, reason);
            open.line_done = Some(done.clone());
            tell(out, open, done);
            return;
        }
        Self::finish(table, out, id, step, outcome, reason);
    }

    /// Marks submission `id` as carried to `machine`, whose daemon ends its steps: as an API
    /// request when `requested`, or else as a message to a group's home there.
    fn await_machine(&self, id: u64, machine: &str, requested: bool) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        if let Some(open) = table.open.get_mut(&id) {
            open.awaiting = Some(machine.to_string());
            open.requested = requested;
        }
    }

    /// What `machine`'s daemon answered to attempt `attempt` of submission `id` carried there:
    /// the steps it ended at once, or why it has no answer.
    fn carried_answered(
        &self,
        id: u64,
        attempt: u32,
        machine: &str,
        answered: Result<api::Answer, Lost>,
    ) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        let current = table.open.get(&id).is_some_and(|open| open.attempt == attempt);
        if !current || !awaits(&table, id, machine) {
            return;
        }
        let answer = match answered {
            Err(Lost::NotSent(_)) => {
                return Self::close(&mut table, &self.out, id, "refused", Some("unreachable"));
            }
            Err(Lost::Unknown(_)) => return Self::close(&mut table, &self.out, id, "lost", None),
            Ok(answer) => answer,
        };
        if let Some(api::answer::Detail::IntentOutcome(outcome)) = &answer.detail {
            for ended in &outcome.steps {
                let Some(step) = Step::of(&ended.step) else { continue };
                let reason = (!ended.reason.is_empty()).then_some(ended.reason.as_str());
                Self::step_ended(&mut table, &self.out, id, step, &ended.outcome, reason);
            }
            return;
        }
        let (outcome, reason) = match (answer.outcome(), answer.refusal()) {
            (api::Outcome::Done | api::Outcome::AlreadySo, _) => ("done", None),
            (api::Outcome::Unknown, _) => ("lost", None),
            (_, api::Refusal::NotFound) => ("refused", Some("no_pane")),
            (_, api::Refusal::Invalid) => ("refused", Some("invalid")),
            (api::Outcome::NotSent, _)
            | (_, api::Refusal::Unsupported | api::Refusal::Unavailable) => {
                ("refused", Some("unreachable"))
            }
            _ => ("refused", Some("cannot")),
        };
        Self::close(&mut table, &self.out, id, outcome, reason);
    }

    /// A step of submission `submission`, carried to `machine`, ended there after it answered.
    /// Ignored unless the submission is open and awaits that machine.
    pub(crate) fn carried_ended(&self, machine: &str, ended: &proto::IntentEnded) {
        let Some(step) = Step::of(&ended.step) else { return };
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        if !awaits(&table, ended.submission, machine) {
            return;
        }
        let reason = (!ended.reason.is_empty()).then_some(ended.reason.as_str());
        Self::step_ended(&mut table, &self.out, ended.submission, step, &ended.outcome, reason);
    }

    /// Ends `lost` every submission carried to `machine`, once no link to it is left: whether
    /// its daemon carried each out is not known here. A retry learns it once the link is back.
    pub(crate) fn unlinked(&self, machine: &str) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        let lost: Vec<u64> = table
            .open
            .iter()
            .filter(|(_, open)| open.awaiting.as_deref() == Some(machine))
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            Self::close(&mut table, &self.out, id, "lost", None);
        }
    }

    /// Ends every step of submission `id` not yet ended with one outcome.
    fn close(table: &mut Table, out: &Out, id: u64, outcome: &str, reason: Option<&str>) {
        let Some(open) = table.open.get_mut(&id) else { return };
        let (outcome, reason) = unasked_stays_lost(open, outcome, reason);
        if open.follows && open.line_done.is_none() {
            let done = completion(id, open, Step::Line, outcome, reason);
            open.line_done = Some(done.clone());
            tell(out, open, done);
        }
        let step = if open.follows { Step::Then } else { Step::Line };
        Self::finish(table, out, id, step, outcome, reason);
    }

    fn finish(
        table: &mut Table,
        out: &Out,
        id: u64,
        step: Step,
        outcome: &str,
        reason: Option<&str>,
    ) {
        let Some(open) = table.open.remove(&id) else { return };
        table.release(id, &open);
        let done = completion(id, &open, step, outcome, reason);
        log::info(
            "plugin.intent.done",
            fields! {
                "plugin" => &open.plugin,
                "id" => id,
                "intent" => open.intent,
                "op" => &open.key.op,
                "outcome" => outcome,
                "reason" => reason.unwrap_or_default(),
                "took_ms" => open.at.elapsed().as_millis(),
            },
        );
        let now = Instant::now();
        tell(out, &open, done.clone());
        let steps = open.line_done.into_iter().chain([done]).collect();
        let lost = outcome == "lost";
        let remembered = Remembered {
            plugin: open.plugin,
            done: steps,
            lost,
            carried: open.carried,
            machine: open.awaiting.or(open.lost_to.map(|lost| lost.machine)),
            requested: open.requested,
            again: open.again.filter(|_| lost),
            attempt: open.attempt,
            at: now,
        };
        table.remembered.insert(id, remembered);
        table.forget_old(now);
    }

    /// Drops every intent not yet started, telling nobody: the plugins hear `daemon.started` on
    /// the daemon that runs next, or `resync` here if it carries on.
    pub(super) fn drop_waiting(&self, why: &str) {
        let dropped: Vec<Submitted> =
            poison::lock(&self.queue, "daemon.plugins.intents.queue").waiting.drain(..).collect();
        if dropped.is_empty() {
            return;
        }
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        for submitted in dropped {
            if let Some(open) = table.open.remove(&submitted.id) {
                table.release(submitted.id, &open);
                if let Some(carried) = &open.carried {
                    table.carried.remove(carried);
                }
            }
            log::info(
                "plugin.intent.dropped",
                fields! {
                    "plugin" => &submitted.plugin,
                    "id" => submitted.id,
                    "intent" => submitted.intent.name(),
                    "why" => why,
                },
            );
        }
    }

    /// Stops carrying intents out, and waits up to `within` for the one being carried out to
    /// return. Answers whether it did. Submissions are still taken, and wait for
    /// [`Intents::thaw`] or are dropped.
    ///
    /// For a handoff: what a plugin asks while its state is exported must not act on panes
    /// the export no longer describes. What was carried out before the freeze and waits on
    /// something later, such as a line the typist holds, is not ended here; the plugin hears
    /// `daemon.started` on the daemon that runs next.
    pub(super) fn freeze(&self, within: Duration) -> bool {
        let mut queue = poison::lock(&self.queue, "daemon.plugins.intents.queue");
        queue.frozen = true;
        let (queue, waited) = self
            .ready
            .wait_timeout_while(queue, within, |queue| queue.carrying)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        log::info(
            "plugin.intents.frozen",
            fields! { "waiting" => queue.waiting.len(), "settled" => !waited.timed_out() },
        );
        !waited.timed_out()
    }

    /// Carries intents out again, those submitted while frozen first.
    pub(super) fn thaw(&self) {
        let mut queue = poison::lock(&self.queue, "daemon.plugins.intents.queue");
        if !queue.frozen {
            return;
        }
        queue.frozen = false;
        log::info("plugin.intents.thawed", fields! { "waiting" => queue.waiting.len() });
        drop(queue);
        self.ready.notify_all();
    }

    /// Drops what waits and ends the thread.
    pub(super) fn stop(&self, why: &str) {
        self.drop_waiting(why);
        poison::lock(&self.queue, "daemon.plugins.intents.queue").stopping = true;
        self.ready.notify_all();
        if let Some(thread) = poison::lock(&self.thread, "daemon.plugins.intents.thread").take() {
            let _ = thread.join();
        }
    }

    fn serve(self: &Arc<Self>, shared: &Weak<Shared>) {
        loop {
            let submitted = {
                let mut queue = poison::lock(&self.queue, "daemon.plugins.intents.queue");
                loop {
                    if queue.stopping {
                        return;
                    }
                    if !queue.frozen
                        && let Some(submitted) = queue.waiting.pop_front()
                    {
                        queue.carrying = true;
                        break submitted;
                    }
                    queue =
                        self.ready.wait(queue).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };
            let Some(shared) = shared.upgrade() else { return };
            let carried = carry(&shared, self, &submitted);
            let mut table = poison::lock(&self.table, "daemon.plugins.intents");
            if let Carried::Ended { outcome, reason } = carried {
                Self::close(&mut table, &self.out, submitted.id, outcome, reason);
            }
            if let Some(answer) = &submitted.answer
                && let Some(progress) = table.progress(submitted.id)
            {
                let _ = answer.send(progress);
            }
            drop(table);
            poison::lock(&self.queue, "daemon.plugins.intents.queue").carrying = false;
            self.ready.notify_all();
        }
    }
}

/// What carrying an intent out came to at once.
enum Carried {
    /// It waits for something that ends it later, such as the typist.
    Pending,
    Ended {
        outcome: &'static str,
        reason: Option<&'static str>,
    },
}

impl Carried {
    fn refused(reason: &'static str) -> Carried {
        Carried::Ended { outcome: "refused", reason: Some(reason) }
    }
}

fn carry(shared: &Arc<Shared>, intents: &Arc<Intents>, submitted: &Submitted) -> Carried {
    let Submitted { id, plugin, key, intent, answer, .. } = submitted;
    // A retry asks the machine it was lost to as it asked first, since that machine remembers
    // it only under that path: a request again even once the pane is no longer seen here, and a
    // message posted again under its operation. While that machine cannot be asked it stays
    // `lost`.
    if let Some(lost) = &submitted.lost_to {
        let reaching = shared.api.linked.named(&lost.machine).filter(|held| held.carrier.is_some());
        let Some(reaching) = reaching else {
            return Carried::Ended { outcome: "lost", reason: None };
        };
        if lost.requested {
            return carry_elsewhere(shared, intents, submitted, &reaching);
        }
    }
    // One carried here for another machine is about this daemon's panes alone, and is never
    // carried on: a pane held elsewhere ends it `no_pane`, as a pane gone would.
    if answer.is_none() {
        match elsewhere(shared, intent) {
            Elsewhere::Here => {}
            Elsewhere::There(reaching) => {
                return carry_elsewhere(shared, intents, submitted, &reaching);
            }
            Elsewhere::Unreachable(why) => {
                log::info(
                    "plugin.intent.elsewhere",
                    fields! { "plugin" => plugin, "id" => id, "why" => why },
                );
                return Carried::refused("unreachable");
            }
        }
    }
    // A line queued to type wakes the doorbell, which may be asleep with nothing else to do.
    let queued = |asked: Result<bool, Refused>| match asked {
        Ok(_) => {
            shared.doorbell.nudge();
            Carried::Pending
        }
        Err(refused) => Carried::refused(refused.word),
    };
    let asked = |asking: &Asking<'_>| {
        queued(shared.lock().ask_compaction(asking, Some((plugin.as_str(), *id))))
    };
    match intent {
        Intent::Compact { pane, focus, then, guards } => {
            let compact = pane_request::Compact {
                pane: pane.clone(),
                focus: focus.clone(),
                then: then.clone(),
                guards: Some(guarded(guards, &key.op)),
            };
            asked(&Asking::Compact(&compact))
        }
        Intent::Clear { pane, then, guards } => {
            let clear = pane_request::Clear {
                pane: pane.clone(),
                then: then.clone(),
                guards: Some(guarded(guards, &key.op)),
            };
            asked(&Asking::Clear(&clear))
        }
        Intent::Cancel { pane, op } => {
            let cancel = pane_request::Compact {
                pane: pane.clone(),
                guards: Some(pane_request::Guards {
                    operation: Some(op.clone()),
                    cancel: true,
                    ..pane_request::Guards::default()
                }),
                ..pane_request::Compact::default()
            };
            match asked(&Asking::Compact(&cancel)) {
                Carried::Pending => Carried::Ended { outcome: "done", reason: None },
                ended @ Carried::Ended { .. } => ended,
            }
        }
        Intent::TypeWhenReady { pane, text, typed_as, guards, give_up_after } => {
            let text = match crate::session::then_line(Some(text)) {
                Ok(Some(text)) => text.to_string(),
                Ok(None) | Err(_) => return Carried::refused("invalid"),
            };
            let asked = ready_line::Asked {
                text,
                chore: *typed_as == TypedAs::Chore,
                plugin: plugin.to_string(),
                operation: key.op.clone(),
                submission: *id,
                guards: compaction_guards(guards),
                give_up_at: Instant::now() + *give_up_after,
            };
            queued(shared.lock().ask_ready_line(pane, asked).map(|()| true))
        }
        Intent::CloseOrphan { pane, expect_rest_since_ms } => {
            close_orphan(shared, pane, *expect_rest_since_ms)
        }
        Intent::Post { .. }
        | Intent::TellMaker { .. }
        | Intent::TellPerson { .. }
        | Intent::WakeAgain { .. } => {
            said(intents, submitted.id, carry_message(shared, intents, submitted))
        }
    }
}

fn close_orphan(shared: &Shared, pane: &str, expect_rest_since_ms: Option<u64>) -> Carried {
    let expected = match expect_rest_since_ms {
        Some(since_ms) => {
            let witness = shared.messages().helper_facts.rest_witness(pane, since_ms);
            let Some(witness) = witness else { return Carried::refused("pane_changed") };
            Some(witness)
        }
        None => None,
    };
    match shared.lock().close_with_maker(pane, expected) {
        Ok(()) => Carried::Ended { outcome: "done", reason: None },
        Err(reason) => Carried::refused(reason),
    }
}

/// Which machine carries an intent out.
enum Elsewhere {
    Here,
    /// The linked machine that owns its subject.
    There(Box<Reaching>),
    /// Another machine owns its subject, and the intent cannot reach it: why.
    Unreachable(&'static str),
}

fn elsewhere(shared: &Shared, intent: &Intent) -> Elsewhere {
    let linked = |machine: &str| {
        shared.api.linked.named(machine).map_or(
            Elsewhere::Unreachable("no link to the machine it is about is known here"),
            |reaching| Elsewhere::There(Box::new(reaching)),
        )
    };
    // Statements of their own, so each lock is let go before the next is taken.
    let far = |pane: &str| {
        let here = shared.lock().intent_subject(pane).is_some();
        if here { None } else { shared.api.linked.holding(pane) }
    };
    match intent {
        Intent::TellPerson { expect_holding: Some(guard), .. } if guard.stale => {
            Elsewhere::Unreachable("a holding must be current to tell the person")
        }
        Intent::WakeAgain { member, .. } => match muster_msg::split_machine(member) {
            Some((_, machine)) => linked(machine),
            None => Elsewhere::Here,
        },
        Intent::TellPerson { about: None, .. } => {
            let home = messages::human_home_elsewhere(shared);
            home.map_or(Elsewhere::Here, |machine| linked(&machine))
        }
        // A post to a group kept elsewhere goes to the group's home as messages do; the home
        // checks no guard and makes no group for one recipient on its machine.
        Intent::Post { pane: Some(pane), group, guards, .. } => {
            if far(pane).is_some() && (group.is_none() || *guards != Guards::default()) {
                Elsewhere::Unreachable("a post naming no group, or guarded, to a pane elsewhere")
            } else {
                Elsewhere::Here
            }
        }
        // A maker elsewhere is found by `messages::tell_maker`; a helper elsewhere is not.
        Intent::TellMaker { helper, .. } => {
            if far(helper).is_some() {
                Elsewhere::Unreachable("a helper on another machine tells its maker from there")
            } else {
                Elsewhere::Here
            }
        }
        Intent::CloseOrphan { pane, expect_rest_since_ms: Some(_) } if far(pane).is_some() => {
            Elsewhere::Unreachable("a guarded orphan close must run on the pane's daemon")
        }
        Intent::TellPerson { about: Some(pane), orphaned_at_ms: Some(_), .. }
            if far(pane).is_some() =>
        {
            Elsewhere::Unreachable("an orphan notice must run on the pane's daemon")
        }
        _ => intent
            .pane()
            .and_then(far)
            .map_or(Elsewhere::Here, |reaching| Elsewhere::There(Box::new(reaching))),
    }
}

/// The request that asks another machine's daemon for `intent`, as the API names it, with the
/// option and guards it needs that daemon to serve.
struct FarRequest {
    name: &'static str,
    option: Option<&'static str>,
    guarded: bool,
    request: api::request::Request,
}

fn far_request(
    intent: &Intent,
    op: &str,
    submission: api::Submission,
    reaching: &Reaching,
) -> Option<FarRequest> {
    use api::pane_request::Request as Pane;
    let pane = |request| api::request::Request::Pane(api::PaneRequest { request: Some(request) });
    let msg = |request| api::request::Request::Msg(api::MsgRequest { request: Some(request) });
    let submission = Some(submission);
    let said = |text: &Option<String>| text.clone().unwrap_or_default();
    Some(match intent {
        Intent::Compact { pane: id, focus, then, guards } => FarRequest {
            name: "pane.compact",
            option: Some("pane.compact.submission"),
            guarded: *guards != Guards::default(),
            request: pane(Pane::Compact(api::CompactAgent {
                pane: id.clone(),
                focus: said(focus),
                then: said(then),
                guards: Some(api_guards(guards, op, false)),
                submission,
            })),
        },
        Intent::Clear { pane: id, then, guards } => FarRequest {
            name: "pane.clear",
            option: Some("pane.clear.submission"),
            guarded: *guards != Guards::default(),
            request: pane(Pane::Clear(api::ClearAgent {
                pane: id.clone(),
                then: said(then),
                guards: Some(api_guards(guards, op, false)),
                submission,
            })),
        },
        Intent::Cancel { pane: id, op } => FarRequest {
            name: "pane.compact",
            option: Some("pane.compact.submission"),
            guarded: true,
            request: pane(Pane::Compact(api::CompactAgent {
                pane: id.clone(),
                guards: Some(api_guards(&Guards::default(), op, true)),
                submission,
                ..api::CompactAgent::default()
            })),
        },
        Intent::TypeWhenReady { pane: id, text, typed_as, guards, give_up_after } => FarRequest {
            name: "pane.type_when_ready",
            option: None,
            guarded: *guards != Guards::default(),
            request: pane(Pane::TypeWhenReady(api::TypeWhenReady {
                pane: id.clone(),
                text: text.clone(),
                typed_as: match typed_as {
                    TypedAs::Ring => api::TypedAs::Ring,
                    TypedAs::Chore => api::TypedAs::Chore,
                }
                .into(),
                give_up_after_ms: u64::try_from(give_up_after.as_millis()).unwrap_or(u64::MAX),
                guards: Some(api_guards(guards, op, false)),
                submission,
            })),
        },
        Intent::CloseOrphan { pane: id, .. } => FarRequest {
            name: "pane.close_orphan",
            option: None,
            guarded: false,
            request: pane(Pane::CloseOrphan(api::CloseOrphan { pane: id.clone(), submission })),
        },
        Intent::TellPerson {
            body,
            about,
            options,
            block,
            delivery_key,
            expect_holding,
            unless_holding,
            ..
        } => FarRequest {
            name: "msg.tell_person",
            option: None,
            guarded: false,
            request: msg(api::msg_request::Request::TellPerson(api::TellPerson {
                body: body.clone(),
                about: about.clone(),
                options: options.clone(),
                block_since_ms: *block,
                submission,
                expect_holding: expect_holding.as_ref().map(|guard| far_holding(guard, reaching)),
                unless_holding: *unless_holding,
                delivery_key: delivery_key.clone(),
            })),
        },
        // Named as that machine names them.
        Intent::WakeAgain { member, group, expect_first } => FarRequest {
            name: "msg.wake_again",
            option: None,
            guarded: false,
            request: msg(api::msg_request::Request::WakeAgain(api::WakeAgain {
                group: reaching.peer.outward(group),
                member: reaching.peer.outward(member),
                expect_first: *expect_first,
                submission,
            })),
        },
        Intent::Post { .. } | Intent::TellMaker { .. } => return None,
    })
}

fn far_holding(guard: &HoldingGuard, reaching: &Reaching) -> api::tell_person::HoldingGuard {
    api::tell_person::HoldingGuard {
        group: reaching.peer.outward(&guard.group),
        member: reaching.peer.outward(&guard.member),
        first: guard.first,
        revision: guard.revision,
        epoch: guard.epoch,
    }
}

/// A plugin's guards as the API's request carries them, queued under `op`.
fn api_guards(guards: &Guards, op: &str, cancel: bool) -> api::Guards {
    api::Guards {
        expect_session: match &guards.expect_session {
            Expect::Is(session) => Some(session.clone()),
            Expect::Any | Expect::NoSession => None,
        },
        expect_no_session: guards.expect_session == Expect::NoSession,
        expect_context: guards.expect_context,
        unless_pending: guards.unless_pending,
        operation: (!op.is_empty()).then(|| op.to_string()),
        cancel,
    }
}

/// Carries `submitted` to the daemon of the linked machine that owns its subject, on that
/// machine's own thread, so the `plugin-intents` thread never waits on a link. What that daemon
/// answers, and the steps it sends later, end the submission; a link that ends first ends it
/// `lost` (`Intents::unlinked`).
fn carry_elsewhere(
    shared: &Arc<Shared>,
    intents: &Arc<Intents>,
    submitted: &Submitted,
    reaching: &Reaching,
) -> Carried {
    let Submitted { id, plugin, key, intent, .. } = submitted;
    let machine = reaching.peer.name.clone();
    let submission = api::Submission { id: *id, plugin: plugin.to_string() };
    let Some(asked) = far_request(intent, &key.op, submission, reaching) else {
        return Carried::refused("unreachable");
    };
    let lacks = if !reaching.serves(asked.name) {
        Some(asked.name)
    } else if asked.guarded && !reaching.serves("pane.guards") {
        Some("pane.guards")
    } else {
        asked.option.filter(|option| !reaching.serves_option(option))
    };
    if let Some(lacks) = lacks {
        log::warn(
            "plugin.intent.older_machine",
            fields! {
                "plugin" => plugin,
                "id" => id,
                "machine" => machine,
                "lacks" => lacks,
                "impact" => "the intent ends refused with unreachable, and nothing is done there",
                "check" => "the Muster version on that machine: it needs one that serves a \
                            plugin's intents as requests",
            },
        );
        return Carried::refused("unreachable");
    }
    let Some(carrier) = reaching.carrier.clone() else { return Carried::refused("unreachable") };
    intents.await_machine(*id, &machine, true);
    let request = api::Request { correlation: String::new(), request: Some(asked.request) };
    let (waiting, id, there, attempt) =
        (Arc::clone(intents), *id, machine.clone(), submitted.attempt);
    let job = Box::new(move |_: &Arc<Shared>| {
        let cause = Cause { connection: 0, correlation: String::new() };
        waiting.carried_answered(id, attempt, &there, carrier.carry(request, cause));
    });
    if !shared.plugins.carriers().queue(shared, &machine, job) {
        return Carried::refused("unreachable");
    }
    log::info(
        "plugin.intent.carried",
        fields! { "plugin" => plugin, "id" => id, "machine" => machine },
    );
    Carried::Pending
}

/// Carries out an intent that has Muster post a message or wake a member.
fn carry_message(shared: &Arc<Shared>, intents: &Arc<Intents>, submitted: &Submitted) -> Said {
    let Submitted { id, plugin, intent, attempt, .. } = submitted;
    // Ends the intent once the group's home on another machine has answered.
    let ended = || -> PostEnded {
        let (intents, id, attempt) = (Arc::clone(intents), *id, *attempt);
        Box::new(move |answered| {
            let (outcome, reason) = match answered {
                Answered::Posted => ("done", None),
                Answered::Refused(reason) => ("refused", Some(reason)),
                Answered::Lost => ("lost", None),
            };
            intents.attempt_ended(id, attempt, outcome, reason);
        })
    };
    match intent {
        Intent::Post {
            to,
            group,
            body,
            delivery,
            alone,
            options,
            guards,
            expect_holding,
            delivery_key,
            unless_busy,
            ..
        } => {
            let post = PluginPost {
                plugin: plugin.as_str(),
                submission: *id,
                to,
                group: group.as_deref(),
                body,
                delivery: delivery.map(|delivery| match delivery {
                    muster_lua::host::Delivery::Now => muster_msg::Delivery::Now,
                    muster_lua::host::Delivery::WhenIdle => muster_msg::Delivery::WhenIdle,
                }),
                alone: *alone,
                options,
                expect_holding: expect_holding.as_ref(),
                delivery_key: delivery_key.as_deref(),
                unless_busy: *unless_busy,
                guards: &compaction_guards(guards),
                retry: submitted.lost_to.is_some(),
            };
            messages::plugin_post(shared, shared.plugins.carriers(), &post, ended())
        }
        Intent::TellMaker { helper, body, expect_lifecycle_revision, delivery_key } => {
            let tell = messages::TellMaker {
                plugin: plugin.as_str(),
                submission: *id,
                helper,
                body,
                expect_lifecycle_revision: *expect_lifecycle_revision,
                delivery_key: delivery_key.as_deref(),
            };
            messages::tell_maker(shared, shared.plugins.carriers(), &tell, ended())
        }
        Intent::TellPerson {
            body,
            about,
            options,
            key,
            block,
            orphaned_at_ms,
            delivery_key,
            expect_holding,
            unless_holding,
        } => {
            if let Some(key) = key {
                log::info("plugin.tell_person.key", fields! { "plugin" => plugin, "key" => key });
            }
            let tell = TellPerson {
                plugin: plugin.as_str(),
                submission: *id,
                body,
                about: about.as_deref(),
                options,
                block: *block,
                orphaned_at_ms: *orphaned_at_ms,
                delivery_key: delivery_key.as_deref(),
                expect_holding: expect_holding.as_ref(),
                unless_holding: *unless_holding,
                retry: submitted.lost_to.is_some(),
            };
            messages::tell_person(shared, shared.plugins.carriers(), &tell, ended())
        }
        Intent::WakeAgain { member, group, expect_first } => {
            messages::wake_again(shared, member, group, *expect_first)
        }
        // `carry` sends only the intents above.
        _ => Said::Refused("unsupported"),
    }
}

/// What a message came to at once. One asked of another machine awaits it, so that the link
/// ending first ends it `lost`, and a retry while no link is up is declined.
fn said(intents: &Intents, id: u64, said: Said) -> Carried {
    match said {
        Said::Done => Carried::Ended { outcome: "done", reason: None },
        Said::Asked { machine } => {
            intents.await_machine(id, &machine, false);
            Carried::Pending
        }
        Said::Refused(reason) => Carried::refused(reason),
    }
}

/// The guards a plugin set, as the daemon checks them against a pane.
fn compaction_guards(guards: &Guards) -> compaction::Guards {
    compaction::Guards {
        session: match &guards.expect_session {
            Expect::Any => None,
            Expect::NoSession => Some(ExpectSession::NoSession),
            Expect::Is(session) => Some(ExpectSession::Is(session.clone())),
        },
        context: guards.expect_context,
        unless_pending: guards.unless_pending,
    }
}

/// A plugin's guards as the daemon's request carries them, queued under the operation's name.
fn guarded(guards: &Guards, op: &str) -> pane_request::Guards {
    pane_request::Guards {
        expect_session: match &guards.expect_session {
            Expect::Is(session) => Some(session.clone()),
            Expect::Any | Expect::NoSession => None,
        },
        expect_no_session: guards.expect_session == Expect::NoSession,
        expect_context: guards.expect_context,
        unless_pending: guards.unless_pending,
        operation: Some(op.to_string()),
        cancel: false,
    }
}

/// Whether an intent types into its pane, which the per-pane limit counts.
fn types(intent: &Intent) -> bool {
    matches!(intent, Intent::Compact { .. } | Intent::Clear { .. } | Intent::TypeWhenReady { .. })
}

/// What a retry of a `lost` submission ends as when this daemon could not ask the machine: still
/// `lost`, since it may have run there. Any other outcome stands.
fn unasked_stays_lost<'a>(
    open: &Open,
    outcome: &'a str,
    reason: Option<&'a str>,
) -> (&'a str, Option<&'a str>) {
    let unasked = outcome == "refused" && reason == Some("unreachable");
    if unasked && open.lost_to.is_some() { ("lost", None) } else { (outcome, reason) }
}

/// Whether submission `id` is open and was carried to `machine`.
fn awaits(table: &Table, id: u64, machine: &str) -> bool {
    table.open.get(&id).is_some_and(|open| open.awaiting.as_deref() == Some(machine))
}

/// Sends a plugin here the `intent.done` of one of its own submissions, and another machine's
/// daemon the step of one it asked for, on that machine's thread. A program asks again to learn
/// a step that ended after its answer.
fn tell(out: &Out, open: &Open, done: Observation) {
    match &open.carried {
        None => {
            let _ = out.worker.send(ToWorker::Completed(done));
        }
        Some((Origin::Machine(machine), submission)) => {
            let Some(shared) = out.shared.get().and_then(Weak::upgrade) else { return };
            let ended = StepEnded::of(&done);
            let frame = proto::IntentEnded {
                submission: *submission,
                step: ended.step,
                outcome: ended.outcome,
                reason: ended.reason,
            };
            let to = machine.clone();
            let sent = shared.plugins.carriers().queue(
                &shared,
                machine,
                Box::new(move |shared| {
                    if let Some(link) = shared.peers.to(&to) {
                        let frame = proto::peer_frame::Frame::IntentEnded(frame);
                        let _ = link.send_frames(vec![frame]);
                    }
                }),
            );
            if !sent {
                log::warn(
                    "plugin.intent.unpushed",
                    fields! {
                        "machine" => machine,
                        "submission" => submission,
                        "impact" => "that machine's plugin hears this step only when it asks \
                                     again, or never, and judges again after `lost`",
                        "check" => "whether the daemon is out of threads",
                    },
                );
            }
        }
        Some((Origin::Program(_), _)) => {}
    }
}

fn completion(
    id: u64,
    open: &Open,
    step: Step,
    outcome: &str,
    reason: Option<&str>,
) -> Observation {
    let subject = open.pane.clone().map_or(Subject::None, Subject::Pane);
    let mut done = Observation::new(Kind::IntentDone, subject, crate::state_since::now_ms())
        .only_for(&open.plugin)
        .with("op", open.key.op.clone())
        .with("id", id)
        .with("intent", open.intent)
        .with("step", step.as_str())
        .with("outcome", outcome)
        .with("context_generation", open.subjected.context);
    if let Some(reason) = reason {
        done = done.with("reason", reason);
    }
    if let Some(session) = &open.subjected.session {
        done = done.with("session", session.clone());
    }
    done
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use super::*;

    fn plugin() -> PluginId {
        PluginId::new("compaction").unwrap()
    }

    fn key(op: &str) -> OpKey {
        OpKey { pane: Some("p1".to_string()), op: op.to_string() }
    }

    fn compact(then: Option<&str>) -> Intent {
        Intent::Compact {
            pane: "p1".to_string(),
            focus: None,
            then: then.map(str::to_string),
            guards: Guards::default(),
        }
    }

    /// Intents whose ids count from 1, which the tests name them by.
    fn intents() -> (Intents, Receiver<ToWorker>) {
        let (sender, receiver) = mpsc::channel();
        let intents = Intents::new(sender);
        poison::lock(&intents.table, "test").next_id = 0;
        (intents, receiver)
    }

    fn sent(receiver: &Receiver<ToWorker>) -> Vec<(String, String)> {
        receiver
            .try_iter()
            .filter_map(|message| match message {
                ToWorker::Completed(done) => Some((
                    done.body["step"].as_str().unwrap_or_default().to_string(),
                    done.body["outcome"].as_str().unwrap_or_default().to_string(),
                )),
                _ => None,
            })
            .collect()
    }

    fn submitted(intents: &Intents) -> Vec<u64> {
        poison::lock(&intents.queue, "test").waiting.iter().map(|submitted| submitted.id).collect()
    }

    #[test]
    fn an_operation_in_flight_is_submitted_once() {
        let (intents, _) = intents();
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        assert_eq!(submitted(&intents), vec![1]);

        intents.ended(1, Step::Line, "done", None);
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        assert_eq!(submitted(&intents), vec![1, 2], "a new call under an ended op runs");
    }

    #[test]
    fn a_compaction_with_a_prompt_after_it_completes_twice() {
        let (intents, done) = intents();
        intents
            .submit(&plugin(), key("threshold"), compact(Some("carry on")), Subjected::default())
            .unwrap();
        intents.ended(1, Step::Line, "done", None);
        assert!(
            poison::lock(&intents.table, "test")
                .in_flight
                .contains_key(&(plugin(), key("threshold")))
        );
        intents.ended(1, Step::Then, "done", None);
        let both = vec![("line".into(), "done".into()), ("then".into(), "done".into())];
        assert_eq!(sent(&done), both);
        assert!(poison::lock(&intents.table, "test").in_flight.is_empty());
        intents.retry(&plugin(), 1).unwrap();
        assert_eq!(sent(&done), both, "a retry answers both steps again");
    }

    #[test]
    fn a_refusal_before_the_line_ends_both_steps() {
        let (intents, done) = intents();
        intents
            .submit(&plugin(), key("threshold"), compact(Some("carry on")), Subjected::default())
            .unwrap();
        let mut table = poison::lock(&intents.table, "test");
        Intents::close(&mut table, &intents.out, 1, "refused", Some("pending"));
        drop(table);
        assert_eq!(
            sent(&done),
            vec![("line".into(), "refused".into()), ("then".into(), "refused".into())]
        );
    }

    #[test]
    fn past_256_waiting_the_next_is_refused() {
        let (intents, _) = intents();
        let mut table = poison::lock(&intents.table, "test");
        for id in 0..caps::INTENTS_WAITING_PER_PLUGIN as u64 {
            table.open.insert(
                id,
                Open {
                    plugin: plugin(),
                    key: key(&id.to_string()),
                    intent: "compact",
                    pane: None,
                    subjected: Subjected::default(),
                    follows: false,
                    line_done: None,
                    carried: None,
                    awaiting: None,
                    requested: false,
                    again: None,
                    attempt: 0,
                    lost_to: None,
                    at: Instant::now(),
                },
            );
        }
        drop(table);
        let refused =
            intents.submit(&plugin(), key("one more"), compact(None), Subjected::default());
        assert_eq!(refused, Err(Declined::because("queue_full")));
    }

    #[test]
    fn a_retry_answers_an_ended_submission_again_and_refuses_an_unknown_one() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        assert_eq!(intents.retry(&plugin(), 1), Ok(()), "in flight: nothing to send yet");
        assert!(sent(&done).is_empty());
        intents.ended(1, Step::Line, "gave_up", None);
        sent(&done);
        intents.retry(&plugin(), 1).unwrap();
        assert_eq!(sent(&done), vec![("line".into(), "gave_up".into())]);
        let other = PluginId::new("other").unwrap();
        assert_eq!(intents.retry(&other, 1), Err(Declined::because("unknown_submission")));
        assert_eq!(intents.retry(&plugin(), 9), Err(Declined::because("unknown_submission")));
    }

    #[test]
    fn a_retry_of_a_lost_submission_runs_it_again_under_its_id_unless_its_machine_is_unlinked() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("nudge"), compact(None), Subjected::default()).unwrap();
        intents.ended(1, Step::Line, "lost", None);
        sent(&done);
        poison::lock(&intents.queue, "test").waiting.clear();
        assert_eq!(intents.retry(&plugin(), 1), Ok(()));
        assert!(sent(&done).is_empty(), "nothing is answered from memory");
        assert_eq!(submitted(&intents), vec![1], "queued again under its id");
        let repeat =
            intents.submit(&plugin(), key("nudge"), compact(None), Subjected::default()).unwrap();
        assert_eq!(repeat, 1, "in flight again");

        intents.submit(&plugin(), key("far"), compact(None), Subjected::default()).unwrap();
        intents.await_machine(2, "devenv", true);
        intents.unlinked("devenv");
        assert_eq!(sent(&done), vec![("line".into(), "lost".into())]);
        assert_eq!(
            intents.retry(&plugin(), 2),
            Err(Declined::because("unreachable")),
            "no link to devenv is up, so a handler retrying on lost cannot spin"
        );
        assert!(sent(&done).is_empty());
    }

    #[test]
    fn a_far_answer_and_its_pushed_steps_end_a_submission_once_each() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("full"), compact(Some("go")), Subjected::default()).unwrap();
        intents.await_machine(1, "devenv", true);
        let step = |step: &str, outcome: &str| api::IntentStep {
            step: step.to_string(),
            outcome: outcome.to_string(),
            reason: String::new(),
        };
        let pending = api::Answer {
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::IntentOutcome(api::IntentOutcome {
                steps: vec![step("line", "done")],
                pending: true,
            })),
            ..api::Answer::default()
        };
        let pushed = |step: &str| proto::IntentEnded {
            submission: 1,
            step: step.to_string(),
            outcome: "done".to_string(),
            reason: String::new(),
        };
        intents.carried_ended("devenv", &pushed("line"));
        intents.carried_answered(1, 0, "devenv", Ok(pending));
        assert_eq!(sent(&done), vec![("line".into(), "done".into())], "the line ended once");
        intents.carried_ended("winbox", &pushed("then"));
        assert!(sent(&done).is_empty(), "only the machine it was carried to ends it");
        intents.carried_ended("devenv", &pushed("then"));
        assert_eq!(sent(&done), vec![("then".into(), "done".into())]);

        intents.submit(&plugin(), key("gone"), compact(None), Subjected::default()).unwrap();
        intents.await_machine(2, "devenv", true);
        let refused = api::Answer {
            outcome: api::Outcome::Refused.into(),
            refusal: api::Refusal::NotFound.into(),
            ..api::Answer::default()
        };
        intents.carried_answered(2, 0, "devenv", Ok(refused));
        assert_eq!(sent(&done), vec![("line".into(), "refused".into())]);
        intents.submit(&plugin(), key("cut"), compact(None), Subjected::default()).unwrap();
        intents.await_machine(3, "devenv", true);
        intents.carried_answered(3, 0, "devenv", Err(Lost::NotSent("down".to_string())));
        assert_eq!(sent(&done), vec![("line".into(), "refused".into())]);
    }

    #[test]
    fn a_retry_ignores_an_earlier_attempts_answer_and_stays_lost_when_its_machine_is_not_asked() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("far"), compact(None), Subjected::default()).unwrap();
        intents.ended(1, Step::Line, "lost", None);
        intents.retry(&plugin(), 1).unwrap();
        intents.await_machine(1, "devenv", true);
        poison::lock(&intents.table, "test").open.get_mut(&1).unwrap().lost_to =
            Some(LostTo { machine: "devenv".to_string(), requested: true });
        sent(&done);

        let not_sent = || Err(Lost::NotSent("the link closed".to_string()));
        intents.carried_answered(1, 0, "devenv", not_sent());
        assert!(sent(&done).is_empty(), "the first attempt's job answered late");
        intents.carried_answered(1, 1, "devenv", not_sent());
        assert_eq!(sent(&done), vec![("line".into(), "lost".into())], "not refused: never asked");

        // A retried post whose home could not be reached once taken.
        intents.submit(&plugin(), key("post"), compact(None), Subjected::default()).unwrap();
        intents.ended(2, Step::Line, "lost", None);
        intents.retry(&plugin(), 2).unwrap();
        poison::lock(&intents.table, "test").open.get_mut(&2).unwrap().lost_to =
            Some(LostTo { machine: "home".to_string(), requested: false });
        sent(&done);
        intents.attempt_ended(2, 1, "refused", Some("unreachable"));
        assert_eq!(sent(&done), vec![("line".into(), "lost".into())]);
    }

    #[test]
    fn a_carried_submission_that_ended_lost_here_runs_again_under_its_id_when_asked_again() {
        let (intents, _done) = intents();
        let far = || Origin::Machine("devenv".to_string());
        let first = intents.take_carried(far(), 77, &plugin(), key("tell"), compact(None));
        assert!(matches!(first, Taken::Queued(_)), "{first:?}");
        let id = submitted(&intents)[0];
        poison::lock(&intents.queue, "test").waiting.clear();
        intents.await_machine(id, "home", true);
        intents.unlinked("home");

        let again = intents.take_carried(far(), 77, &plugin(), key("tell"), compact(None));
        assert!(matches!(again, Taken::Queued(_)), "run again, not answered lost: {again:?}");
        assert_eq!(submitted(&intents), vec![id], "under the same id");
        let table = poison::lock(&intents.table, "test");
        let open = &table.open[&id];
        let lost_to = open.lost_to.as_ref().map(|lost| (lost.machine.as_str(), lost.requested));
        assert_eq!((open.attempt, lost_to), (1, Some(("home", true))), "lost to home");
    }

    #[test]
    fn a_plugin_past_its_burst_or_a_panes_typing_limit_is_held_back() {
        let mut rates = Rates::default();
        let start = Instant::now();
        let admitted = (0..60).filter(|_| rates.admit(&plugin(), None, start)).count();
        assert_eq!(admitted, 40, "the burst");
        assert!(
            rates.admit(&plugin(), None, start + Duration::from_millis(100)),
            "20 a second refill"
        );

        let mut rates = Rates::default();
        let typed = (0..6).filter(|_| rates.admit(&plugin(), Some("p1"), start)).count();
        assert_eq!(typed, TYPING_PER_MINUTE);
        assert!(rates.admit(&plugin(), Some("p2"), start), "another pane has its own");
        assert!(rates.admit(&plugin(), Some("p1"), start + MINUTE), "a minute later");
    }

    #[test]
    fn dropping_what_waits_frees_its_operation() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        intents.drop_waiting("handoff");
        assert!(sent(&done).is_empty(), "nobody is told");
        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        assert_eq!(submitted(&intents), vec![2]);
    }

    #[test]
    fn a_carried_submission_is_answered_from_memory_and_never_told_to_a_plugin_here() {
        let (intents, done) = intents();
        let far = || Origin::Machine("devenv".to_string());
        let taken = intents.take_carried(far(), 77, &plugin(), key("nudge"), compact(Some("go")));
        assert!(matches!(taken, Taken::Queued(_)));
        assert_eq!(submitted(&intents), vec![1]);

        let again = intents.take_carried(far(), 77, &plugin(), key("nudge"), compact(Some("go")));
        let Taken::Known(progress) = again else { panic!("{again:?}") };
        assert_eq!(progress, Progress { steps: Vec::new(), pending: true });
        assert_eq!(submitted(&intents), vec![1], "a repeat is not queued again");

        intents.ended(1, Step::Line, "done", None);
        let Taken::Known(progress) =
            intents.take_carried(far(), 77, &plugin(), key("nudge"), compact(Some("go")))
        else {
            panic!()
        };
        assert_eq!((progress.steps.len(), progress.steps[0].step.as_str()), (1, "line"));
        intents.ended(1, Step::Then, "gave_up", None);
        let Taken::Known(progress) =
            intents.take_carried(far(), 77, &plugin(), key("nudge"), compact(Some("go")))
        else {
            panic!()
        };
        assert!(!progress.pending);
        assert_eq!(progress.steps[1].outcome, "gave_up");
        assert!(sent(&done).is_empty(), "the plugin here of the same name hears nothing");

        let program = Origin::Program("lookout".to_string());
        let other = intents.take_carried(program, 77, &plugin(), key("nudge"), compact(None));
        assert!(matches!(other, Taken::Queued(_)), "another origin's 77 is its own");
        assert_eq!(intents.retry(&plugin(), 1), Err(Declined::because("unknown_submission")));
    }

    #[test]
    fn a_carried_submission_leaves_the_same_op_of_a_plugin_here_in_flight() {
        let (intents, _) = intents();
        intents.submit(&plugin(), key("nudge"), compact(None), Subjected::default()).unwrap();
        let far = Origin::Machine("devenv".to_string());
        let _ = intents.take_carried(far, 5, &plugin(), key("nudge"), compact(None));
        intents.ended(2, Step::Line, "done", None);
        let repeat =
            intents.submit(&plugin(), key("nudge"), compact(None), Subjected::default()).unwrap();
        assert_eq!(repeat, 1, "still in flight here");
    }

    #[test]
    fn a_freeze_waits_for_the_intent_being_carried_out_and_keeps_what_is_submitted() {
        let (intents, _done) = intents();
        let intents = Arc::new(intents);
        poison::lock(&intents.queue, "test").carrying = true;
        assert!(!intents.freeze(Duration::from_millis(20)), "still carrying one out");

        let carrier = Arc::clone(&intents);
        let finishing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            poison::lock(&carrier.queue, "test").carrying = false;
            carrier.ready.notify_all();
        });
        assert!(intents.freeze(Duration::from_secs(5)));
        finishing.join().unwrap();

        intents.submit(&plugin(), key("threshold"), compact(None), Subjected::default()).unwrap();
        assert_eq!(submitted(&intents), vec![1], "taken while frozen, and waiting");
        intents.thaw();
        assert!(!poison::lock(&intents.queue, "test").frozen);
    }
}
