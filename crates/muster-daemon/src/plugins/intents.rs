//! The intents plugins submit, and the `plugin-intents` thread that carries them out
//! (`docs/lua-plugins.md`, sections 4.5 and 6.2).
//!
//! A handler's call only queues: [`Intents::submit`] checks the plugin's limits, gives the
//! submission its id and returns. The thread takes the session lock to carry each one out, and
//! what ends it, then or later, sends the plugin an `intent.done` on the worker's channel.
//!
//! Locks are taken in one order: the session's, then the table's, then the queue's. The thread
//! holds neither of the last two while it carries an intent out, since that takes the session's.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto::pane_request;
use muster_lua::host::{
    Expect, Guards, Intent, Kind, Observation, OpKey, PluginId, Refused as Declined, Subject,
    TypedAs, caps,
};

use super::worker::ToWorker;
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
    at: Instant,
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
    at: Instant,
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

/// The table of intents in flight and the queue the `plugin-intents` thread serves.
#[derive(Debug)]
pub(crate) struct Intents {
    table: Mutex<Table>,
    queue: Mutex<Queue>,
    ready: Condvar,
    worker: Sender<ToWorker>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Intents {
    pub(super) fn new(worker: Sender<ToWorker>) -> Intents {
        Intents {
            table: Mutex::new(Table { next_id: first_id(), ..Table::default() }),
            queue: Mutex::default(),
            ready: Condvar::new(),
            worker,
            thread: Mutex::new(None),
        }
    }

    /// Starts the thread. A second call does nothing.
    pub(super) fn start(self: &Arc<Self>, shared: Weak<Shared>) {
        let mut thread = poison::lock(&self.thread, "daemon.plugins.intents.thread");
        if thread.is_some() {
            return;
        }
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
                subjected,
                follows: intent.follows(),
                line_done: None,
                carried: None,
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
            Self::close(&mut table, &self.worker, id, "refused", Some("rate_limited"));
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
        });
        drop(queue);
        // All, since a freeze waits on the same condition as the thread.
        self.ready.notify_all();
        Ok(id)
    }

    /// Queues an intent another daemon or a program asked for under `submission`, or answers
    /// with what it has come to when that submission is known already. The plugin's own daemon
    /// applied its rates and its cap, and a program is held to none.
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
        if let Some(progress) = table.carried.get(&carried).and_then(|id| table.progress(*id)) {
            return Taken::Known(progress);
        }
        table.next_id += 1;
        let id = table.next_id;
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
                at: now,
            },
        );
        table.carried.insert(carried, id);
        drop(table);
        let (answer, answered) = mpsc::channel();
        let submitted = Submitted { id, plugin: plugin.clone(), key, intent, answer: Some(answer) };
        poison::lock(&self.queue, "daemon.plugins.intents.queue").waiting.push_back(submitted);
        self.ready.notify_all();
        Taken::Queued(answered)
    }

    /// Sends again the outcome of a submission that has ended, or does nothing for one still in
    /// flight. A submission is known for 10 minutes after it ends.
    pub(crate) fn retry(&self, plugin: &PluginId, id: u64) -> Result<(), Declined> {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        table.forget_old(Instant::now());
        if table.open.get(&id).is_some_and(|open| open.plugin == *plugin && open.carried.is_none())
        {
            return Ok(());
        }
        match table.remembered.get(&id).filter(|remembered| remembered.carried.is_none()) {
            // Sending `lost` back would have a handler that retries on `lost` loop on it, and
            // nothing here can learn more until the machine asked remembers submissions.
            Some(remembered) if remembered.plugin == *plugin && remembered.lost => {
                Err(Declined::because("unresolved"))
            }
            Some(remembered) if remembered.plugin == *plugin => {
                for done in &remembered.done {
                    let _ = self.worker.send(ToWorker::Completed(done.clone()));
                }
                Ok(())
            }
            _ => Err(Declined::because("unknown_submission")),
        }
    }

    /// One step of submission `id` ended. Its last step closes it.
    pub(crate) fn ended(&self, id: u64, step: Step, outcome: &str, reason: Option<&str>) {
        let mut table = poison::lock(&self.table, "daemon.plugins.intents");
        let Some(open) = table.open.get_mut(&id) else { return };
        let last = step == Step::Then || !open.follows;
        if !last {
            let done = completion(id, open, step, outcome, reason);
            open.line_done = Some(done.clone());
            tell(&self.worker, open, done);
            return;
        }
        Self::finish(&mut table, &self.worker, id, step, outcome, reason);
    }

    /// Ends every step of submission `id` not yet ended with one outcome.
    fn close(
        table: &mut Table,
        worker: &Sender<ToWorker>,
        id: u64,
        outcome: &str,
        reason: Option<&str>,
    ) {
        let Some(open) = table.open.get_mut(&id) else { return };
        if open.follows && open.line_done.is_none() {
            let done = completion(id, open, Step::Line, outcome, reason);
            open.line_done = Some(done.clone());
            tell(worker, open, done);
        }
        let step = if open.follows { Step::Then } else { Step::Line };
        Self::finish(table, worker, id, step, outcome, reason);
    }

    fn finish(
        table: &mut Table,
        worker: &Sender<ToWorker>,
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
        tell(worker, &open, done.clone());
        let steps = open.line_done.into_iter().chain([done]).collect();
        let lost = outcome == "lost";
        let remembered =
            Remembered { plugin: open.plugin, done: steps, lost, carried: open.carried, at: now };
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
                Self::close(&mut table, &self.worker, submitted.id, outcome, reason);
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
    let Submitted { id, plugin, key, intent, answer } = submitted;
    // One carried here for another machine is about this daemon's panes alone, and is never
    // carried on: a pane held elsewhere ends it `no_pane`, as a pane gone would.
    if let Some(pane) = intent.pane()
        && answer.is_none()
        && shared.lock().intent_subject(pane).is_none()
        && shared.api.linked.holding(pane).is_some()
    {
        log::info(
            "plugin.intent.elsewhere",
            fields! {
                "plugin" => plugin,
                "id" => id,
                "pane" => pane,
                "why" => "an intent is not yet carried to the machine that owns its pane",
            },
        );
        return Carried::refused("unreachable");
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
        Intent::CloseOrphan { pane } => match shared.lock().close_with_maker(pane) {
            Ok(()) => Carried::Ended { outcome: "done", reason: None },
            Err(reason) => Carried::refused(reason),
        },
        Intent::Post { .. }
        | Intent::TellMaker { .. }
        | Intent::TellPerson { .. }
        | Intent::WakeAgain { .. } => said(carry_message(shared, intents, submitted)),
    }
}

/// Carries out an intent that has Muster post a message or wake a member.
fn carry_message(shared: &Arc<Shared>, intents: &Arc<Intents>, submitted: &Submitted) -> Said {
    let Submitted { id, plugin, intent, .. } = submitted;
    // Ends the intent once the group's home on another machine has answered.
    let ended = || -> PostEnded {
        let (intents, id) = (Arc::clone(intents), *id);
        Box::new(move |answered| {
            let (outcome, reason) = match answered {
                Answered::Posted => ("done", None),
                Answered::Refused(reason) => ("refused", Some(reason)),
                Answered::Lost => ("lost", None),
            };
            intents.ended(id, Step::Line, outcome, reason);
        })
    };
    match intent {
        Intent::Post { to, group, body, urgent, alone, options, guards, .. } => {
            let post = PluginPost {
                plugin: plugin.as_str(),
                to,
                group: group.as_deref(),
                body,
                urgent: *urgent,
                alone: *alone,
                options,
                guards: &compaction_guards(guards),
            };
            messages::plugin_post(shared, shared.plugins.carriers(), &post, ended())
        }
        Intent::TellMaker { helper, body } => messages::tell_maker(
            shared,
            shared.plugins.carriers(),
            plugin.as_str(),
            helper,
            body,
            ended(),
        ),
        Intent::TellPerson { body, about, options, key, block } => {
            if let Some(key) = key {
                log::info("plugin.tell_person.key", fields! { "plugin" => plugin, "key" => key });
            }
            let tell = TellPerson {
                plugin: plugin.as_str(),
                body,
                about: about.as_deref(),
                options,
                block: *block,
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

fn said(said: Said) -> Carried {
    match said {
        Said::Done => Carried::Ended { outcome: "done", reason: None },
        Said::Asked => Carried::Pending,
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

/// Sends a plugin here the `intent.done` of one of its own submissions. One carried for
/// another daemon or a program is not this daemon's plugins' to hear.
fn tell(worker: &Sender<ToWorker>, open: &Open, done: Observation) {
    if open.carried.is_none() {
        let _ = worker.send(ToWorker::Completed(done));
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
        .with("context", open.subjected.context);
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
        Intents::close(&mut table, &intents.worker, 1, "refused", Some("pending"));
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
    fn a_retry_of_a_lost_submission_is_refused_rather_than_answered_lost_again() {
        let (intents, done) = intents();
        intents.submit(&plugin(), key("nudge"), compact(None), Subjected::default()).unwrap();
        intents.ended(1, Step::Line, "lost", None);
        sent(&done);
        assert_eq!(intents.retry(&plugin(), 1), Err(Declined::because("unresolved")));
        assert!(sent(&done).is_empty());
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
