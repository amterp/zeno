//! Verbs: what a plugin, a program or a person asks this daemon to do to a pane or a group
//! (`docs/contracts.md`, section 4), and how each ends exactly once.
//!
//! The daemon that is asked binds the operation's name to a use and counts the tries under it
//! ([`muster_verbs::asked`]). The daemon that acts keeps a record of each use, so that a try sent
//! again does nothing twice ([`muster_verbs::acting`]). Here both are one daemon unless the verb
//! is for a pane or a group another machine runs, and then a try crosses the link ([`far`]).
//!
//! Every change to a binding or a record is written to its journal ([`store`]) before the step
//! it covers: a try is bound before it is sent, queued before its work is, and started before
//! its line is typed. A daemon that stops between the two finds the line when it starts again,
//! and ends what it finds as the design says a restart does.
//!
//! One thread, `verbs`, carries everything out, so no caller waits on a journal or a link. It
//! never holds the lock on [`State`] while it takes the session's, and the session never waits on
//! it: what the session has to say goes through a channel.

mod carry;
mod far;
pub(crate) mod store;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{self, Intent, PluginId};
use muster_verbs::acting::{Arrival, Cancelled, Record, Records, Told, Tried};
use muster_verbs::asked::{self, Binding, Bindings, Call, Caller, Change, Effect, Work};
use muster_verbs::{Ending, Expect, GuardWord, Reason, Rules, UseId, Verb};
use serde::{Deserialize, Serialize};

pub(crate) use far::{received, record_for};

use self::store::{Journal, Kept};
use crate::plugins::ToWorker;
use crate::session::{Bound, Shared};

/// The name a person's request binds its operation under: one made from the command line, which
/// names no program. It is outside the client name grammar, so no program shares them.
const PERSON: &str = "@person";

/// The daemon that acts, as a binding names it, when it is this one.
const HERE: &str = "";

/// How many intents a plugin may call each second once its burst is spent.
const PER_SECOND: f64 = 20.0;
const BURST: f64 = 40.0;
/// How many intents that type into one pane a plugin may call each minute.
const TYPING_PER_MINUTE: usize = 4;
const MINUTE: Duration = Duration::from_mins(1);

/// How long past its deadline a try this daemon acts on itself is left for its own work to end,
/// before it ends `unknown` with `no_answer`.
const OWN_WORK_GRACE_MS: u64 = 2_000;

/// How long the thread sleeps when nothing is in flight, before it looks for what to forget.
const IDLE: Duration = Duration::from_mins(10);

/// Test-only: milliseconds added to the clock bindings and records are kept by, so that a test
/// can put two daemons' clocks hours apart. Debug builds only.
const CLOCK_OFFSET: &str = "MUSTER_DAEMON_CLOCK_OFFSET_MS";

/// The time bindings and records are kept by.
fn now_ms() -> u64 {
    static OFFSET_MS: OnceLock<i64> = OnceLock::new();
    let offset_ms = *OFFSET_MS.get_or_init(|| {
        let said = cfg!(debug_assertions).then(|| std::env::var(CLOCK_OFFSET).ok()).flatten();
        said.and_then(|said| said.parse().ok()).unwrap_or(0)
    });
    crate::state_since::now_ms().saturating_add_signed(offset_ms)
}

/// A use id no other use will have, on this daemon or another: 128 random bits.
fn fresh_use() -> UseId {
    use std::hash::{BuildHasher, Hasher};
    let random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    UseId(format!("{:016x}{:016x}", random(), random()))
}

/// A name for the operation of a request that named none, which no other request will have.
pub(crate) fn fresh_operation() -> String {
    format!("#{}", fresh_use().0)
}

/// How a verb ends that the session or the message store refused with `word`: the design's
/// reason for it, or the guard that failed.
pub(crate) fn ending_for(word: &str, guard: Option<GuardWord>) -> Ending {
    if let Some(guard) = guard {
        return Ending::guard(guard);
    }
    match word {
        "holding_changed" | "first_changed" | "holding" | "kept_elsewhere" => {
            Ending::guard(GuardWord::Holding)
        }
        "recipient_busy" | "maker_busy" => Ending::guard(GuardWord::OutOfReach),
        "block_changed" => Ending::guard(GuardWord::Block),
        "pane_changed" => Ending::guard(GuardWord::Rest),
        "already_told" => Ending::done().again(),
        "not_at_rest" | "not_orphan" => Ending::refused(Reason::Busy),
        "unreachable" => Ending::gave_up(Reason::Unreachable),
        word => match (Reason::parse(word), GuardWord::parse(word)) {
            (Some(reason), _) => Ending::refused(reason),
            (None, Some(guard)) => Ending::guard(guard),
            (None, None) => {
                log::warn(
                    "verb.reason.unknown",
                    fields! {
                        "word" => word,
                        "impact" => "a verb ended refused with the reason `cannot` in place of \
                                     a word the daemon has no reason for; its caller cannot tell \
                                     why",
                        "check" => "this is a bug in Muster: the word needs a reason in \
                                    `verbs::ending_for`",
                    },
                );
                Ending::refused(Reason::Cannot)
            }
        },
    }
}

/// Checks a pane's guards against its record. A verb that types or closes checks again under
/// the lock it acts with.
pub(crate) fn pane_is(shared: &Shared, pane: &str, expect: &Expect) -> Result<(), GuardWord> {
    let Some(first) = expect.pane_words().first().copied() else { return Ok(()) };
    shared.lock().guard_facts(pane).map_or(Err(first), |facts| expect.check(&facts))
}

/// Who called a verb, as the daemon that acts needs to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct By {
    /// The plugin or program, which a post is made in the name of.
    pub(crate) name: String,
    /// A plugin's request never replaces what a pane has queued.
    pub(crate) plugin: bool,
    /// The linked machine the try came from, whose copy of a holding its guard was read from.
    pub(crate) from: Option<String>,
}

impl By {
    fn of(caller: &Caller) -> By {
        match caller {
            Caller::Plugin { name, .. } => By { name: name.clone(), plugin: true, from: None },
            Caller::Program { name } => By { name: name.clone(), plugin: false, from: None },
        }
    }
}

/// What a caller that waits on a use hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Heard {
    Admitted(Admitted),
    Ended(Ending),
}

/// What the daemon that acts made of a try it did not end at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admitted {
    /// The try was taken up, and its work is queued.
    TakenUp,
    /// An earlier try's work was in flight, and this one began none.
    InFlight { started: bool },
}

/// What a person's cancel of an operation found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersonCancel {
    /// Work was queued under it, and is taken back.
    TakenBack,
    /// Its work was typed before the cancel came.
    AlreadyTyped,
    /// Nothing was ever queued under it, or what was ended without typing.
    NothingQueued,
}

/// How an operation stands at the daemon that was asked (`api.operation`).
pub(crate) struct Read {
    /// The number of the last try.
    pub(crate) submission: u64,
    /// What the caller was told of the last try; none while it is in flight.
    pub(crate) ending: Option<Ending>,
    /// What the daemon that acts holds for the use.
    pub(crate) record: Option<Held>,
}

/// A use as the daemon that acts holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Held {
    /// The highest try seen under the use.
    pub(crate) try_number: u32,
    pub(crate) standing: muster_verbs::acting::Standing,
}

impl Held {
    fn of(record: &Record) -> Held {
        Held { try_number: record.try_number, standing: record.standing.clone() }
    }
}

/// The pane a queued verb is on and the verb's word, for its `IntentEnded`: a compaction, a
/// clear or a line to type. Nothing for a verb that is answered when it ends.
fn queued_on(intent: &Intent) -> Option<(&str, &'static str)> {
    match intent {
        Intent::Compact { pane, .. } => Some((pane, "compact")),
        Intent::Clear { pane, .. } => Some((pane, "clear")),
        Intent::Type { pane, .. } => Some((pane, "type")),
        _ => None,
    }
}

/// How a call stands as it returns, for a caller that may wait for more.
pub(crate) struct Calling {
    pub(crate) called: host::Called,
    /// What becomes of the try the call began or joined. None when no try is in flight, or when
    /// a queued verb repeats work already in flight.
    pub(crate) hearing: Option<Receiver<Heard>>,
}

/// A binding as its journal keeps it: with what the try asks for, so that a try can be sent
/// again after a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Asked {
    binding: Binding,
    intent: Intent,
}

impl Kept for Asked {
    fn use_id(&self) -> &UseId {
        &self.binding.use_id
    }
}

impl Kept for Record {
    fn use_id(&self) -> &UseId {
        &self.use_id
    }
}

/// The work a live record is for, which a cancel drops and a repeat may have to ask for again.
#[derive(Debug, Clone)]
enum Underway {
    /// Queued to be typed at this pane's prompt.
    Pane(String),
    /// A post asked of the home of its group, on another machine, whose answer has not come.
    AtHome { answered: bool },
}

/// Whether a journal line is synced before the step it covers, or left for the next synced line.
#[derive(Clone, Copy)]
enum Flush {
    Now,
    /// Only for a step that takes no action: the first step that does syncs it first.
    Later,
}

struct State {
    bindings: Bindings,
    records: Records,
    asked: Journal<Asked>,
    acting: Journal<Record>,
    /// What each binding's try asks for.
    intents: HashMap<UseId, Intent>,
    underway: HashMap<UseId, Underway>,
    /// The uses whose work a try later than the one it was taken up for has found in flight.
    joined: HashSet<UseId>,
    hearing: HashMap<UseId, Vec<(u32, Sender<Heard>)>>,
}

impl State {
    fn open(directory: &Path) -> (State, Vec<Told>) {
        let (asked, found) = Journal::<Asked>::open(directory.join("asked.log"));
        let mut intents = HashMap::new();
        let mut bindings = Vec::new();
        for kept in found.kept {
            intents.insert(kept.binding.use_id.clone(), kept.intent);
            bindings.push(kept.binding);
        }
        // Submission numbers start from the clock, so that one a plugin kept from before a
        // restart is never given to another try even when the journal is gone.
        let next = found.mark.max(crate::state_since::now_ms().saturating_mul(1000));
        let next = bindings.iter().map(|binding| binding.submission + 1).fold(next, u64::max);
        let (acting, found) = Journal::<Record>::open(directory.join("acting.log"));
        let mut state = State {
            bindings: Bindings::restored(Rules::DESIGN, bindings, next),
            records: Records::restored(Rules::DESIGN, found.kept),
            asked,
            acting,
            intents,
            underway: HashMap::new(),
            joined: HashSet::new(),
            hearing: HashMap::new(),
        };
        // Nothing queued in memory outlived the daemon that queued it, and a line it had begun
        // may or may not have been taken.
        let told = state.records.restarted();
        let now_ms = now_ms();
        state.records.expire(now_ms);
        let over = state.bindings.expire(now_ms);
        for use_id in &over.touched {
            state.intents.remove(use_id);
        }
        state.rewrite();
        (state, told)
    }

    fn rewrite(&mut self) {
        let asked: Vec<Asked> = self
            .bindings
            .iter()
            .filter_map(|binding| {
                let intent = self.intents.get(&binding.use_id)?.clone();
                Some(Asked { binding: binding.clone(), intent })
            })
            .collect();
        self.asked.rewrite(&asked, self.bindings.next_submission());
        let records: Vec<Record> = self.records.iter().cloned().collect();
        self.acting.rewrite(&records, 0);
    }

    /// Rewrites both journals with what is kept once either has grown enough, so that a daemon
    /// that runs for weeks does not append without end, or is behind what is kept because a
    /// write failed.
    fn rewrite_if_needed(&mut self) {
        if self.asked.needs_rewrite() || self.acting.needs_rewrite() {
            self.rewrite();
        }
    }

    /// A person's request is bound, sent and recorded in one step (`bind_for_person`), and its
    /// binding keeps a stand-in for what was asked. One the last daemon bound and stopped before
    /// recording queued nothing, and sending it again would carry the stand-in out, with no
    /// guard. It ends here, given up for the restart. So does a later try under a use whose
    /// record is of an earlier one.
    fn end_unrecorded_person_requests(&mut self) {
        let person = Caller::Program { name: PERSON.to_string() };
        let unrecorded: Vec<UseId> = self
            .bindings
            .iter()
            .filter(|binding| binding.in_flight() && binding.caller == person)
            .filter(|binding| {
                let record = self.records.get(&binding.use_id);
                record.is_none_or(|record| record.try_number < binding.try_number)
            })
            .map(|binding| binding.use_id.clone())
            .collect();
        let now_ms = now_ms();
        for use_id in unrecorded {
            let ending = Ending::gave_up(Reason::Restarted);
            let ended = self.bindings.ended_here(&use_id, ending, now_ms);
            let _ = self.keep_asked(&ended, "ending");
        }
    }

    /// Writes each binding a change touched as it now stands, before the change's effects are
    /// carried out. `record` names the kind of change, for a fault. False when a line could not
    /// be written, and the step it covers must not be taken.
    #[must_use]
    fn keep_asked(&mut self, change: &Change, record: &str) -> bool {
        self.keep_asked_as(&change.touched, record, Flush::Now)
    }

    #[must_use]
    fn keep_asked_as(&mut self, touched: &[UseId], record: &str, flush: Flush) -> bool {
        let mut written = true;
        for use_id in touched {
            let kept = match (self.bindings.get(use_id), self.intents.get(use_id)) {
                (Some(binding), Some(intent)) => {
                    let kept = Asked { binding: binding.clone(), intent: intent.clone() };
                    match flush {
                        Flush::Now => self.asked.put(record, &kept),
                        Flush::Later => self.asked.put_unsynced(record, &kept),
                    }
                }
                (None, _) => {
                    self.intents.remove(use_id);
                    self.hearing.remove(use_id);
                    self.asked.dropped(use_id)
                }
                (Some(_), None) => Ok(()),
            };
            written &= kept.is_ok();
        }
        written
    }

    /// Writes the record of `use_id` as it now stands, before the step it covers. False when it
    /// could not be written, and the step must not be taken.
    #[must_use]
    fn keep_record(&mut self, use_id: &UseId, record: &str) -> bool {
        self.keep_record_as(use_id, record, Flush::Now)
    }

    /// As [`State::keep_record`]. A record synced now first syncs any binding written unsynced,
    /// so a record is never on the disk without the binding it answers.
    #[must_use]
    fn keep_record_as(&mut self, use_id: &UseId, record: &str, flush: Flush) -> bool {
        if matches!(flush, Flush::Now) && self.asked.sync_pending().is_err() {
            return false;
        }
        match (self.records.get(use_id), flush) {
            (Some(kept), Flush::Now) => self.acting.put(record, &kept.clone()).is_ok(),
            (Some(kept), Flush::Later) => self.acting.put_unsynced(record, &kept.clone()).is_ok(),
            (None, _) => self.acting.dropped(use_id).is_ok(),
        }
    }

    /// Ends each use in `touched` that is still in flight `gave_up` with `cannot`, because the
    /// line its next step needed could not be written, and hands back what tells its caller.
    fn give_up_unrecorded(&mut self, touched: &[UseId]) -> Vec<Effect> {
        let now_ms = now_ms();
        let mut effects = Vec::new();
        for use_id in touched {
            if self.bindings.get(use_id).is_some_and(Binding::in_flight) {
                let ended = self.bindings.ended_unsent(use_id, unrecorded(), now_ms);
                // Told whether or not this line is written: a caller never waits on a disk.
                let _ = self.keep_asked(&ended, "ending");
                effects.extend(ended.effects);
            }
        }
        effects
    }

    fn tell(&mut self, use_id: &UseId, try_number: u32, heard: &Heard) {
        let ended = matches!(heard, Heard::Ended(_));
        if let Some(hearing) = self.hearing.get_mut(use_id) {
            hearing.retain(|(for_try, waiting)| {
                if *for_try != try_number {
                    return true;
                }
                let ok = waiting.send(heard.clone()).is_ok();
                ok && !ended
            });
            if hearing.is_empty() {
                self.hearing.remove(use_id);
            }
        }
    }
}

enum Job {
    /// A write to a journal failed off this thread: wakes it to rewrite the journal.
    CatchUp,
    /// Sends what the use has in flight: its try, or its cancel.
    Send(UseId),
    /// Cancels `use_id` only if its binding is still on `try_number`.
    CancelTry {
        use_id: UseId,
        try_number: u32,
    },
    /// The work of a record here ended.
    Ended {
        use_id: UseId,
        ending: Ending,
    },
    /// The line of a record here was taken, and its prompt is still to be typed.
    LineTaken(UseId),
    /// The home of a post's group, on another machine, answered or never will.
    HomeAnswered {
        use_id: UseId,
        ending: Option<Ending>,
    },
    Try(Box<far::Arrived>),
    CancelArrived(Arrival),
    /// What a change made on the caller's thread asks for.
    Effects(Vec<Effect>),
    /// The record of a step could not be written, so the step was not taken: the use ends as
    /// having done nothing at it, and its queued work is dropped.
    Unrecorded {
        use_id: UseId,
        step: muster_verbs::Step,
    },
    /// The machine that acts admitted a try sent to it.
    Admitted {
        use_id: UseId,
        try_number: u32,
        admitted: Admitted,
    },
    /// The machine that acts said how a try sent to it ended.
    HeardFrom {
        use_id: UseId,
        try_number: u32,
        ending: Ending,
    },
    Linked(String),
    Stop,
}

/// How often each plugin has called lately.
#[derive(Debug, Default)]
struct Rates {
    /// Each plugin's tokens and when they were last topped up.
    buckets: HashMap<PluginId, (f64, Instant)>,
    /// When each plugin last called an intent that types to each pane.
    typed: HashMap<(PluginId, String), VecDeque<Instant>>,
}

impl Rates {
    /// Takes one call's room, unless the plugin is past its rate or past what one pane may be
    /// sent.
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

pub(crate) struct Verbs {
    /// None until the daemon serves, and so has the journals to itself.
    state: Mutex<Option<State>>,
    jobs: Mutex<Sender<Job>>,
    inbox: Mutex<Option<Receiver<Job>>>,
    worker: Mutex<Sender<ToWorker>>,
    directory: PathBuf,
    shared: OnceLock<Weak<Shared>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    rates: Mutex<Rates>,
    /// The thread carries nothing out, as for a handoff.
    frozen: AtomicBool,
    /// Stopped after a handoff succeeded, so the thread carries out nothing more.
    handed_over: AtomicBool,
    outbox: far::Outbox,
    /// Held by the thread while it carries one job out, so a freeze can wait for it.
    carrying: Mutex<()>,
}

impl std::fmt::Debug for Verbs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Verbs").field("directory", &self.directory).finish_non_exhaustive()
    }
}

impl Verbs {
    pub(crate) fn new(worker: Sender<ToWorker>, socket: &Path) -> Verbs {
        let (jobs, inbox) = mpsc::channel();
        Verbs {
            state: Mutex::new(None),
            jobs: Mutex::new(jobs),
            inbox: Mutex::new(Some(inbox)),
            worker: Mutex::new(worker),
            directory: store::directory(socket),
            shared: OnceLock::new(),
            thread: Mutex::new(None),
            rates: Mutex::default(),
            frozen: AtomicBool::new(false),
            handed_over: AtomicBool::new(false),
            outbox: far::Outbox::default(),
            carrying: Mutex::new(()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<State>> {
        poison::lock(&self.state, "daemon.verbs.state")
    }

    fn queue(&self, job: Job) {
        let _ = poison::lock(&self.jobs, "daemon.verbs.jobs").send(job);
    }

    /// Reads the journals and starts the thread. Called once the daemon serves, when no other
    /// daemon writes them; a second call does nothing.
    pub(crate) fn start(self: &Arc<Self>, shared: Weak<Shared>) {
        let Some(inbox) = poison::lock(&self.inbox, "daemon.verbs.inbox").take() else { return };
        let _ = self.shared.set(shared.clone());
        let (mut state, told) = State::open(&self.directory);
        state.end_unrecorded_person_requests();
        let in_flight: Vec<UseId> = state
            .bindings
            .iter()
            .filter(|binding| binding.in_flight())
            .map(|binding| binding.use_id.clone())
            .collect();
        *self.state() = Some(state);
        let verbs = Arc::clone(self);
        let spawned = std::thread::Builder::new().name("verbs".to_string()).spawn(move || {
            // What the last daemon left: each record it ended by stopping is told, and each try
            // still in flight is sent again, which its record answers.
            if let Some(shared) = shared.upgrade() {
                for told in told {
                    verbs.tell_asker(&shared, told);
                }
            }
            // The saved panes come back on a thread of their own. A try carried out before its
            // pane is back would end `no_pane` for a pane that is on its way, so nothing is
            // carried out until they are. Shift deadlines of tries that were still live when
            // restore began by the restore's duration so restoring does not spend their budget.
            let restore_started = now_ms();
            while shared.upgrade().is_some_and(|shared| shared.lock().restoring()) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let restore_elapsed = now_ms().saturating_sub(restore_started);
            if restore_elapsed > 0 {
                let _ = verbs.changed("deadline", |state| {
                    state.bindings.shift_deadlines(&in_flight, restore_started, restore_elapsed)
                });
            }
            // End any restored try that was already due before restore started so it cannot be
            // sent and acted on ahead of the first deadline sweep.
            if let Some(shared) = shared.upgrade() {
                verbs.pass_time(&shared);
            }
            for use_id in in_flight {
                if let Some(state) = verbs.state().as_ref()
                    && let Some(binding) = state.bindings.get(&use_id)
                    && binding.standing != asked::Standing::Unsent
                {
                    verbs.outbox.may_have_left(&use_id, binding.try_number);
                }
                verbs.queue(Job::Send(use_id));
            }
            verbs.serve(&shared, &inbox);
        });
        match spawned {
            Ok(handle) => *poison::lock(&self.thread, "daemon.verbs.thread") = Some(handle),
            Err(error) => log::error(
                "verb.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "nothing a plugin or a program asks this daemon to do is carried \
                                 out; each call is given up when its time runs out",
                    "check" => "whether the daemon is out of threads",
                },
            ),
        }
    }

    /// Stops carrying verbs out, for a handoff, and waits up to `within` for the one being
    /// carried out. The journals are written no more, since the daemon taking over reads them.
    /// False when the one being carried out did not finish in time, or a journal could not be
    /// brought up to date.
    pub(crate) fn freeze(&self, within: Duration) -> bool {
        self.frozen.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + within;
        loop {
            if let Ok(_idle) = self.carrying.try_lock() {
                break;
            }
            if Instant::now() >= deadline {
                self.frozen.store(false, Ordering::SeqCst);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(state) = self.state().as_mut() {
            if state.asked.is_behind() || state.acting.is_behind() {
                state.rewrite();
            }
            if state.asked.is_behind() || state.acting.is_behind() {
                // The daemon taking over would carry out what a caller here was told did nothing.
                self.frozen.store(false, Ordering::SeqCst);
                return false;
            }
            state.asked.seal();
            state.acting.seal();
        }
        true
    }

    /// Carries verbs out again after a handoff that failed, and writes down what was called
    /// meanwhile.
    pub(crate) fn thaw(&self) {
        if let Some(state) = self.state().as_mut() {
            state.asked.unseal();
            state.acting.unseal();
            state.rewrite();
        }
        self.frozen.store(false, Ordering::SeqCst);
    }

    /// Ends the thread. What is queued stays in the journals, for the daemon that starts next
    /// to end.
    pub(crate) fn stop(&self) {
        self.queue(Job::Stop);
        // Stopped while frozen is stopped after a handoff: the daemon that took over read the
        // journals and carries out what they hold, so a job this thread took before the freeze
        // is left to it.
        if self.frozen.load(Ordering::SeqCst) {
            self.handed_over.store(true, Ordering::SeqCst);
        }
        self.frozen.store(false, Ordering::SeqCst);
        let Some(thread) = poison::lock(&self.thread, "daemon.verbs.thread").take() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }

    // ---- the daemon that is asked ---------------------------------------------------------

    /// A plugin calls a verb under an operation's name (`muster_lua::host::Host::call`).
    pub(crate) fn call(&self, plugin: &PluginId, operation: &str, intent: Intent) -> host::Called {
        let typing =
            matches!(intent, Intent::Compact { .. } | Intent::Clear { .. } | Intent::Type { .. });
        let typing_to = intent.pane().filter(|_| typing);
        let admitted = poison::lock(&self.rates, "daemon.verbs.rates").admit(
            plugin,
            typing_to,
            Instant::now(),
        );
        if !admitted {
            log::warn(
                "verb.rate_limited",
                fields! {
                    "plugin" => plugin,
                    "intent" => intent.name(),
                    "pane" => intent.pane().unwrap_or_default(),
                    "impact" => "the call is refused with rate_limited and nothing is done; the \
                                 plugin may call again later",
                    "check" => "whether the plugin calls in a loop: a plugin gets 20 calls a \
                                second, and 4 a minute that type into one pane",
                },
            );
            return host::Called::refused(Reason::RateLimited);
        }
        let caller = Caller::Plugin { name: plugin.to_string(), source: String::new() };
        self.bind(caller, operation, intent, false).called
    }

    /// A program calls a verb under an operation's name, and may wait for what becomes of it.
    pub(crate) fn call_for_program(
        &self,
        program: &str,
        operation: &str,
        intent: Intent,
    ) -> Calling {
        self.bind(Caller::Program { name: program.to_string() }, operation, intent, true)
    }

    fn bind(&self, caller: Caller, operation: &str, intent: Intent, hear: bool) -> Calling {
        let refused = |reason| Calling { called: host::Called::refused(reason), hearing: None };
        let guards = intent.guards();
        if muster_verbs::admits(intent.verb(), &guards.expect, &guards.unless).is_err() {
            return refused(Reason::Invalid);
        }
        let Some(shared) = self.shared.get().and_then(Weak::upgrade) else {
            return Calling { called: unavailable(), hearing: None };
        };
        let acting = match carry::acting_daemon(&shared, &intent) {
            Ok(acting) => acting,
            Err(why) => {
                log::info(
                    "verb.unreachable",
                    fields! { "intent" => intent.name(), "why" => why, "operation" => operation },
                );
                let ending = Some(Ending::gave_up(Reason::Unreachable));
                return Calling {
                    called: host::Called { submission: None, ending },
                    hearing: None,
                };
            }
        };
        // Refused before anything is bound: a daemon that would skip a field of the try is
        // never sent it in an older form (`docs/contracts.md`, section 4.6).
        if acting != HERE && far::too_old(&shared, &acting, &By::of(&caller), &intent) {
            return refused(Reason::PeerTooOld);
        }
        let mut state = self.state();
        let Some(state) = state.as_mut() else {
            return Calling { called: unavailable(), hearing: None };
        };
        if let Caller::Plugin { name, .. } = &caller {
            let waiting = state
                .bindings
                .iter()
                .filter(|binding| binding.in_flight())
                .filter(|binding| matches!(&binding.caller, Caller::Plugin { name: other, .. } if other == name))
                .count();
            if waiting >= host::caps::INTENTS_WAITING_PER_PLUGIN {
                return refused(Reason::QueueFull);
            }
        }
        let call = Call {
            caller,
            operation: operation.to_string(),
            work: intent.work(),
            acting,
            give_up_after_ms: guards.give_up_after_ms.unwrap_or(asked::GIVE_UP_AFTER_MS),
            fresh: fresh_use(),
        };
        self.bind_in_state(state, call, intent, hear)
    }

    fn bind_in_state(&self, state: &mut State, call: Call, intent: Intent, hear: bool) -> Calling {
        let waits_for_ending = queued_on(&intent).is_none();
        let (bound, change) = state.bindings.call(call, now_ms());
        match bound {
            asked::Called::Reused => {
                Calling { called: host::Called::refused(Reason::OperationReused), hearing: None }
            }
            asked::Called::InFlight { use_id, submission } => {
                let try_number =
                    state.bindings.get(&use_id).map_or(1, |binding| binding.try_number);
                let hearing =
                    (hear && waits_for_ending).then(|| hearing(state, &use_id, try_number));
                Calling {
                    called: host::Called { submission: Some(submission), ending: None },
                    hearing,
                }
            }
            asked::Called::Answered { submission, ending, .. } => Calling {
                called: host::Called { submission: Some(submission), ending: Some(ending) },
                hearing: None,
            },
            asked::Called::Began { use_id, submission, try_number, .. } => {
                state.intents.insert(use_id.clone(), intent);
                if !state.keep_asked(&change, "binding") {
                    let ended = state.bindings.ended_here(&use_id, unrecorded(), now_ms());
                    let _ = state.keep_asked(&ended, "ending");
                    self.queue(Job::CatchUp);
                    return Calling {
                        called: host::Called {
                            submission: Some(submission),
                            ending: Some(unrecorded()),
                        },
                        hearing: None,
                    };
                }
                let hearing = hear.then(|| hearing(state, &use_id, try_number));
                self.queue(Job::Send(use_id));
                Calling {
                    called: host::Called { submission: Some(submission), ending: None },
                    hearing,
                }
            }
        }
    }

    /// A plugin takes back what an operation has queued and not typed.
    pub(crate) fn cancel(&self, plugin: &PluginId, operation: &str) {
        let caller = Caller::Plugin { name: plugin.to_string(), source: String::new() };
        let target = self.state().as_ref().and_then(|state| {
            let binding = state.bindings.named(&caller, operation)?;
            (binding.in_flight() || binding.owed())
                .then(|| (binding.use_id.clone(), binding.try_number))
        });
        if let Some((use_id, try_number)) = target {
            self.queue(Job::CancelTry { use_id, try_number });
        }
    }

    /// How a plugin's operation stands here, read without submitting anything.
    pub(crate) fn read(&self, plugin: &PluginId, operation: &str) -> Option<host::Bound> {
        let caller = Caller::Plugin { name: plugin.to_string(), source: String::new() };
        let state = self.state();
        state.as_ref()?.bindings.named(&caller, operation).map(host::Bound::of)
    }

    /// A plugin ends its use of a name. The name is free when this returns, so the plugin's next
    /// call under it begins a new use; what the cancel asks for is carried out after.
    pub(crate) fn forget(&self, plugin: &PluginId, operation: &str) {
        let caller = Caller::Plugin { name: plugin.to_string(), source: String::new() };
        let effects = self.changed("forget", |state| {
            let binding = state.bindings.named(&caller, operation);
            let current = binding.map(|binding| (binding.use_id.clone(), binding.try_number));
            if let Some((use_id, try_number)) = current {
                self.withdraw(state, &use_id, try_number);
            }
            state.bindings.forget(&caller, operation, now_ms())
        });
        if !effects.is_empty() {
            self.queue(Job::Effects(effects));
        }
    }

    /// A person takes back what an operation of theirs has queued and not typed. False when
    /// the operation has no try that could still have work queued.
    pub(crate) fn cancel_for_person(&self, operation: &str) -> PersonCancel {
        if self.cancel_for_program(PERSON, operation) {
            return PersonCancel::TakenBack;
        }
        let typed = self
            .read_for_program(PERSON, operation)
            .and_then(|read| read.record)
            .is_some_and(|record| record.standing.wrote_all_it_will());
        if typed { PersonCancel::AlreadyTyped } else { PersonCancel::NothingQueued }
    }

    /// A program takes back what an operation of its own has queued and not typed. False when
    /// the operation has no try that could still have work queued.
    pub(crate) fn cancel_for_program(&self, program: &str, operation: &str) -> bool {
        let caller = Caller::Program { name: program.to_string() };
        // A try that ran out of time unanswered may still have its work queued: a person's
        // compaction waits as long as the agent's turn does, and is taken back all the same.
        // Pin to the current `(use_id, try_number)` without doing journal I/O here, because
        // `cancel_for_person` can be called under the session lock.
        let target = self.state().as_ref().and_then(|state| {
            let binding = state.bindings.named(&caller, operation)?;
            (binding.in_flight() || binding.owed())
                .then(|| (binding.use_id.clone(), binding.try_number))
        });
        if let Some((use_id, try_number)) = target {
            self.queue(Job::CancelTry { use_id, try_number });
            true
        } else {
            false
        }
    }

    /// How a program's operation stands here, read without submitting anything: what its caller
    /// was told of the last try, and the record of the daemon that acts. `None` when no binding
    /// has the name. For a use carried to another machine this waits on that machine.
    pub(crate) fn read_for_program(&self, program: &str, operation: &str) -> Option<Read> {
        let caller = Caller::Program { name: program.to_string() };
        let (acting, read_of) = {
            let state = self.state();
            let binding = state.as_ref()?.bindings.named(&caller, operation)?;
            (binding.acting.clone(), binding.use_id.clone())
        };
        let far = if acting == HERE {
            None
        } else {
            let shared = self.shared.get().and_then(Weak::upgrade);
            shared.and_then(|shared| far::record_of(&shared, &acting, &read_of))
        };
        let mut state = self.state();
        let state = state.as_mut()?;
        let (use_id, in_flight, try_number) = {
            let binding = state.bindings.named(&caller, operation)?;
            (binding.use_id.clone(), binding.in_flight(), binding.try_number)
        };
        let record = if acting == HERE {
            state.records.get(&use_id).map(Held::of)
        } else {
            // The name may lead to another use by the time the other machine answers.
            far.filter(|_| use_id == read_of)
        };
        if in_flight
            && let Some(record) = &record
            && record.try_number == try_number
            && let muster_verbs::acting::Standing::Ended(ending) = &record.standing
        {
            let change = state.bindings.heard(&use_id, try_number, ending.clone(), now_ms());
            let _ = state.keep_asked(&change, "ending");
            if !change.effects.is_empty() {
                self.queue(Job::Effects(change.effects));
            }
        }
        let binding = state.bindings.named(&caller, operation)?;
        let (submission, ending) = (binding.submission, binding.ending().cloned());
        Some(Read { submission, ending, record })
    }

    /// The record of a use that `asker`, another machine, sent here.
    fn held_for(&self, asker: &str, use_id: &UseId) -> Option<Held> {
        let state = self.state();
        let record = state.as_ref()?.records.get(use_id)?;
        (record.asker == asker).then(|| Held::of(record))
    }

    /// Binds a person's operation to work this daemon queues itself, under the session's lock:
    /// the try is bound, sent and taken up in one step, and the session then queues its work for
    /// the use this returns. Its binding and its record are written without waiting for the
    /// disk, since every pane waits on the session's lock. It can still wait for a sync another
    /// verb is making, which holds this state's lock. The typist's `started` syncs
    /// both before anything is typed, and a daemon that loses them to a power loss before then
    /// had queued nothing that outlived it.
    pub(crate) fn bind_for_person(&self, operation: &str, verb: Verb, pane: &str) -> Bound {
        let mut state = self.state();
        let Some(state) = state.as_mut() else { return Bound::Unavailable };
        let call = Call {
            caller: Caller::Program { name: PERSON.to_string() },
            operation: operation.to_string(),
            work: Work { verb, target: pane.to_string() },
            acting: HERE.to_string(),
            give_up_after_ms: asked::GIVE_UP_AFTER_MS,
            fresh: fresh_use(),
        };
        let now_ms = now_ms();
        let (called, change) = state.bindings.call(call, now_ms);
        let (use_id, try_number, deadline_at_ms) = match called {
            asked::Called::Reused => return Bound::Reused,
            asked::Called::InFlight { .. } => return Bound::InFlight,
            asked::Called::Answered { ending, .. } => return Bound::Ended(ending),
            asked::Called::Began { use_id, try_number, deadline_at_ms, .. } => {
                (use_id, try_number, deadline_at_ms)
            }
        };
        // A person's request has no intent to send again: what it queues is gone with the
        // daemon, and its record ends it then.
        let placeholder = match verb {
            Verb::Clear => Intent::Clear {
                pane: pane.to_string(),
                then: None,
                guards: host::Guards::default(),
            },
            _ => Intent::Compact {
                pane: pane.to_string(),
                focus: None,
                then: None,
                guards: host::Guards::default(),
            },
        };
        state.intents.insert(use_id.clone(), placeholder);
        let sent = state.bindings.send(&use_id);
        let mut touched = change.touched;
        for use_id in sent.touched {
            if !touched.contains(&use_id) {
                touched.push(use_id);
            }
        }
        if !state.keep_asked_as(&touched, "binding", Flush::Later) {
            let ended = state.bindings.ended_unsent(&use_id, unrecorded(), now_ms);
            let _ = state.keep_asked(&ended, "ending");
            self.queue(Job::CatchUp);
            return Bound::Ended(unrecorded());
        }
        let arrival =
            Arrival { use_id: use_id.clone(), try_number, deadline_at_ms, asker: HERE.to_string() };
        match state.records.on_try(&arrival, now_ms) {
            Tried::TakeUp => {
                if !state.keep_record_as(&use_id, "queued", Flush::Later) {
                    let _ = state.records.ended(&use_id, unrecorded());
                    let heard = state.bindings.heard(&use_id, try_number, unrecorded(), now_ms);
                    let _ = state.keep_asked(&heard, "ending");
                    self.queue(Job::CatchUp);
                    return Bound::Ended(unrecorded());
                }
                state.underway.insert(use_id.clone(), Underway::Pane(pane.to_string()));
                Bound::Began(use_id)
            }
            Tried::Answer(ending) => {
                let heard = state.bindings.heard(&use_id, try_number, ending.clone(), now_ms);
                let _ = state.keep_asked_as(&heard.touched, "ending", Flush::Later);
                Bound::Ended(ending)
            }
            Tried::Underway | Tried::Nothing => Bound::InFlight,
        }
    }

    // ---- what the session and the typist say -----------------------------------------------

    /// The work queued for a use ended. Called under the session's lock, so it only queues.
    pub(crate) fn ended(&self, use_id: UseId, ending: Ending) {
        self.queue(Job::Ended { use_id, ending });
    }

    /// The line queued for a use was taken, and its prompt is still to be typed.
    pub(crate) fn line_taken(&self, use_id: UseId) {
        self.queue(Job::LineTaken(use_id));
    }

    /// Records that the line of a use, or with `then` its prompt, is about to be typed: the
    /// second of the three steps a line is typed in, taken with no lock held, and written down
    /// before this returns. False when the use has ended meanwhile, and nothing may be typed.
    pub(crate) fn started(&self, use_id: &UseId, then: bool) -> bool {
        let mut state = self.state();
        let Some(state) = state.as_mut() else { return false };
        let begun =
            if then { state.records.then_begun(use_id) } else { state.records.started(use_id) };
        if begun && !state.keep_record(use_id, if then { "then-begun" } else { "started" }) {
            // Nothing is typed: the step ends here, as one that wrote nothing.
            let step = if then { muster_verbs::Step::Then } else { muster_verbs::Step::Line };
            self.queue(Job::Unrecorded { use_id: use_id.clone(), step });
            return false;
        }
        begun
    }

    // ---- the link ----------------------------------------------------------------------------

    /// A link to `machine` came up: what is in flight for it is sent again.
    pub(crate) fn linked(&self, machine: &str) {
        self.queue(Job::Linked(machine.to_string()));
    }

    pub(crate) fn unlinked(&self, link: &Arc<crate::messages::peer::Link>) {
        self.outbox.unlinked(link);
    }

    // ---- the thread --------------------------------------------------------------------------

    fn serve(self: &Arc<Self>, shared: &Weak<Shared>, inbox: &Receiver<Job>) {
        loop {
            let job = match inbox.recv_timeout(self.until_next_deadline()) {
                Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(job) => Some(job),
                Err(RecvTimeoutError::Timeout) => None,
            };
            let carrying = loop {
                while self.frozen.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let carrying = poison::lock(&self.carrying, "daemon.verbs.carrying");
                if !self.frozen.load(Ordering::SeqCst) {
                    break carrying;
                }
            };
            if self.handed_over.load(Ordering::SeqCst) {
                return;
            }
            let Some(shared) = shared.upgrade() else { return };
            if let Some(job) = job {
                self.carry_out(&shared, job);
            }
            // Drain any jobs that arrived while frozen or waiting (such as deferred pane-exit
            // endings from a failed handoff) before checking deadlines.
            while let Ok(queued) = inbox.try_recv() {
                if matches!(queued, Job::Stop) {
                    return;
                }
                self.carry_out(&shared, queued);
            }
            self.pass_time(&shared);
            drop(carrying);
        }
    }

    fn until_next_deadline(&self) -> Duration {
        let state = self.state();
        let Some(state) = state.as_ref() else { return IDLE };
        // A deadline already passed is one held for this daemon's own work to end.
        let next = state
            .bindings
            .next_deadline_at_ms()
            .map_or(IDLE, |at_ms| Duration::from_millis(at_ms.saturating_sub(now_ms()).max(20)));
        if state.asked.is_behind() || state.acting.is_behind() {
            next.min(store::RETRY_AFTER)
        } else {
            next
        }
    }

    /// Takes back a try that waits for its link. One no copy of which left was never sent.
    fn withdraw(&self, state: &mut State, use_id: &UseId, try_number: u32) {
        if self.outbox.withdraw(use_id, try_number) {
            state.bindings.never_left(use_id, try_number);
        }
    }

    /// Ends each try whose deadline has passed, and forgets what has been kept long enough.
    fn pass_time(self: &Arc<Self>, shared: &Arc<Shared>) {
        let effects = {
            let mut state = self.state();
            let Some(state) = state.as_mut() else { return };
            let now_ms = now_ms();
            let sent_far: Vec<(UseId, u32)> = state
                .bindings
                .iter()
                .filter(|binding| binding.acting != HERE && binding.deadline_at_ms <= now_ms)
                .filter(|binding| binding.standing == asked::Standing::Sent)
                .map(|binding| (binding.use_id.clone(), binding.try_number))
                .collect();
            for (use_id, try_number) in sent_far {
                self.withdraw(state, &use_id, try_number);
            }
            let underway = &state.underway;
            let due = state.bindings.deadlines_unless(now_ms, |binding| {
                underway.contains_key(&binding.use_id)
                    && now_ms < binding.deadline_at_ms.saturating_add(OWN_WORK_GRACE_MS)
            });
            let _ = state.keep_asked(&due, "ending");
            let over = state.bindings.expire(now_ms);
            let _ = state.keep_asked(&over, "forgotten");
            for use_id in state.records.expire(now_ms) {
                state.underway.remove(&use_id);
                state.joined.remove(&use_id);
                let _ = state.acting.dropped(&use_id);
            }
            state.rewrite_if_needed();
            due.effects
        };
        self.effects(shared, effects);
    }

    fn carry_out(self: &Arc<Self>, shared: &Arc<Shared>, job: Job) {
        match job {
            Job::Stop | Job::CatchUp => {}
            Job::Send(use_id) => self.send(shared, &use_id),
            Job::CancelTry { use_id, try_number } => {
                let effects = self.changed("cancel", |state| {
                    self.withdraw(state, &use_id, try_number);
                    state.bindings.cancel_try(&use_id, try_number, now_ms())
                });
                self.effects(shared, effects);
            }
            Job::Ended { use_id, ending } => self.work_ended(shared, &use_id, ending),
            Job::LineTaken(use_id) => {
                if let Some(state) = self.state().as_mut()
                    && state.records.line_taken(&use_id)
                {
                    let _ = state.keep_record(&use_id, "then");
                }
            }
            Job::HomeAnswered { use_id, ending: Some(ending) } => {
                self.work_ended(shared, &use_id, ending);
            }
            // Its answer never came, and the post may be at its home all the same. The record
            // stays begun, and the next try under the use asks the home again, which answers a
            // post it already has from its log.
            Job::HomeAnswered { use_id, ending: None } => {
                if let Some(state) = self.state().as_mut()
                    && let Some(Underway::AtHome { answered }) = state.underway.get_mut(&use_id)
                {
                    *answered = true;
                }
            }
            Job::Try(arrived) => {
                let far::Arrived { arrival, by, intent, left_ms } = *arrived;
                self.take_up(shared, &arrival, &by, &intent, left_ms);
            }
            Job::CancelArrived(arrival) => self.cancel_here(shared, &arrival),
            Job::Effects(effects) => self.effects(shared, effects),
            Job::Unrecorded { use_id, step } => {
                let pane =
                    self.state().as_ref().and_then(|state| match state.underway.get(&use_id) {
                        Some(Underway::Pane(pane)) => Some(pane.clone()),
                        _ => None,
                    });
                if let Some(pane) = pane {
                    shared.lock().cancel_use(&pane, &use_id);
                }
                self.work_ended(shared, &use_id, unrecorded().at(step));
            }
            Job::Admitted { use_id, try_number, admitted } => {
                if let Some(state) = self.state().as_mut() {
                    state.tell(&use_id, try_number, &Heard::Admitted(admitted));
                }
            }
            Job::HeardFrom { use_id, try_number, ending } => {
                let effects = self.changed("ending", |state| {
                    state.bindings.heard(&use_id, try_number, ending, now_ms())
                });
                self.effects(shared, effects);
            }
            Job::Linked(machine) => {
                if !far::reaches(shared, &machine) {
                    return;
                }
                let effects = self.changed("sent", |state| state.bindings.link_returned(&machine));
                self.effects(shared, effects);
            }
        }
    }

    /// Makes a change to the bindings, writes it down, and hands back what to do about it.
    fn changed(&self, record: &str, change: impl FnOnce(&mut State) -> Change) -> Vec<Effect> {
        let mut state = self.state();
        let Some(state) = state.as_mut() else { return Vec::new() };
        let change = change(state);
        if state.keep_asked(&change, record) {
            return change.effects;
        }
        match record {
            // A try or a cancel that is not written down is not sent: a try ends here, and a
            // cancel is not asked for, since its work may already be taken up.
            "sent" => state.give_up_unrecorded(&change.touched),
            "cancel" => Vec::new(),
            _ => change.effects,
        }
    }

    /// Sends what a use has in flight. A try for another machine waits unsent while no link to
    /// it is up: one never sent is given up as `unreachable` when its time runs out, and one
    /// sent before is sent again when the link returns.
    fn send(self: &Arc<Self>, shared: &Arc<Shared>, use_id: &UseId) {
        let acting = {
            let state = self.state();
            let Some(binding) = state.as_ref().and_then(|state| state.bindings.get(use_id)) else {
                return;
            };
            binding.acting.clone()
        };
        if acting != HERE && !far::reaches(shared, &acting) {
            return;
        }
        let effects = self.changed("sent", |state| state.bindings.send(use_id));
        self.effects(shared, effects);
    }

    fn effects(self: &Arc<Self>, shared: &Arc<Shared>, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::SendTry { acting, use_id, try_number, deadline_at_ms } => {
                    let Some((by, intent)) = self.asked_for(&use_id) else { continue };
                    let left_ms = deadline_at_ms.saturating_sub(now_ms());
                    if acting == HERE {
                        let arrival =
                            Arrival { use_id, try_number, deadline_at_ms, asker: HERE.to_string() };
                        self.take_up(shared, &arrival, &by, &intent, left_ms);
                    } else {
                        if !self.still_sends(&use_id, try_number) {
                            continue;
                        }
                        let arrival = Arrival { use_id, try_number, deadline_at_ms, asker: acting };
                        far::send_try(self, shared, &arrival, &by, &intent, left_ms);
                    }
                }
                Effect::SendCancel { acting, use_id, try_number, deadline_at_ms } => {
                    if acting == HERE {
                        let arrival =
                            Arrival { use_id, try_number, deadline_at_ms, asker: HERE.to_string() };
                        self.cancel_here(shared, &arrival);
                    } else {
                        let left_ms = deadline_at_ms.saturating_sub(now_ms());
                        let arrival = Arrival { use_id, try_number, deadline_at_ms, asker: acting };
                        far::send_cancel(shared, &arrival, left_ms);
                    }
                }
                Effect::Tell { caller, operation, use_id, submission, try_number, ending } => {
                    self.outbox.withdraw(&use_id, try_number);
                    self.tell_caller(&caller, &operation, &use_id, submission, try_number, &ending);
                }
            }
        }
    }

    /// Readies a try for its link, unless its caller has taken it back since the send was decided.
    /// Both are settled under the lock a plugin's `forget` withdraws a try under.
    fn still_sends(&self, use_id: &UseId, try_number: u32) -> bool {
        let state = self.state();
        let binding = state.as_ref().and_then(|state| state.bindings.get(use_id));
        let sends = binding.is_some_and(|binding| {
            binding.standing == asked::Standing::Sent && binding.try_number == try_number
        });
        if sends {
            self.outbox.sending(use_id, try_number);
        }
        sends
    }

    /// Who called the use's try, and what it asks for.
    fn asked_for(&self, use_id: &UseId) -> Option<(By, Intent)> {
        let state = self.state();
        let state = state.as_ref()?;
        let binding = state.bindings.get(use_id)?;
        Some((By::of(&binding.caller), state.intents.get(use_id)?.clone()))
    }

    /// Tells whoever called a try how it ended: a plugin with `intent.ended`, once, and a
    /// program that still waits on its request.
    fn tell_caller(
        &self,
        caller: &Caller,
        operation: &str,
        use_id: &UseId,
        submission: u64,
        try_number: u32,
        ending: &Ending,
    ) {
        let mut guard = self.state();
        let Some(state) = guard.as_mut() else { return };
        let described = state.intents.get(use_id).map(Intent::described).unwrap_or_default();
        log::info(
            "verb.ended",
            fields! {
                "caller" => By::of(caller).name,
                "operation" => operation,
                "use" => use_id.0,
                "submission" => submission,
                "intent" => described.get("intent").and_then(host::Json::as_str).unwrap_or_default(),
                "outcome" => ending.outcome.as_str(),
                "reason" => ending.reason.map(Reason::as_str).unwrap_or_default(),
                "guard" => ending.guard.map(GuardWord::as_str).unwrap_or_default(),
                "step" => ending.step.as_str(),
            },
        );
        state.tell(use_id, try_number, &Heard::Ended(ending.clone()));
        let queued_on = state
            .intents
            .get(use_id)
            .and_then(queued_on)
            .map(|(pane, verb)| (pane.to_string(), verb));
        drop(guard);
        if let Some((pane, verb)) = queued_on
            && let Some(shared) = self.shared.get().and_then(Weak::upgrade)
        {
            let ended = crate::api::intent_ended(
                &pane,
                verb,
                operation,
                submission,
                &By::of(caller).name,
                ending,
            );
            // Pane events go out under the session's lock, in order with the pane's own.
            let _session = shared.lock();
            shared.api.publish(muster_api::Topic::Panes, None, || {
                muster_api::event::Event::IntentEnded(ended)
            });
        }
        if let Caller::Plugin { name, .. } = caller
            && let Ok(plugin) = PluginId::new(name)
        {
            let ended =
                host::intent_ended(&plugin, operation, submission, &described, ending, now_ms());
            let _ =
                poison::lock(&self.worker, "daemon.verbs.worker").send(ToWorker::Completed(ended));
        }
    }

    // ---- the daemon that acts ----------------------------------------------------------------

    /// A try arrived, from this daemon or over a link: the record of its use says whether it is
    /// carried out, answered from what an earlier try came to, or ignored.
    fn take_up(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
        arrival: &Arrival,
        by: &By,
        intent: &Intent,
        left_ms: u64,
    ) {
        let (tried, again, in_flight) = {
            let mut state = self.state();
            let Some(state) = state.as_mut() else { return };
            let seen = state.records.get(&arrival.use_id).map(|record| record.try_number);
            let tried = state.records.on_try(arrival, now_ms());
            // A later try raises the record's number and deadline even when it starts nothing.
            let tried = match tried {
                Tried::TakeUp if !state.keep_record(&arrival.use_id, "queued") => {
                    // Not written down, so not carried out: it ends as having done nothing.
                    let ending = unrecorded();
                    let _ = state.records.ended(&arrival.use_id, ending.clone());
                    let _ = state.keep_record(&arrival.use_id, "ended");
                    Tried::Answer(ending)
                }
                Tried::Underway | Tried::Answer(_) => {
                    let _ = state.keep_record(&arrival.use_id, "tried");
                    tried
                }
                Tried::Nothing | Tried::TakeUp => tried,
            };
            // A post whose home never answered is asked for again by the next try.
            let again = match (&tried, state.underway.get_mut(&arrival.use_id)) {
                (Tried::Underway, Some(Underway::AtHome { answered })) if *answered => {
                    *answered = false;
                    true
                }
                _ => false,
            };
            match tried {
                Tried::Underway if seen.is_some_and(|seen| arrival.try_number > seen) => {
                    state.joined.insert(arrival.use_id.clone());
                }
                Tried::TakeUp => {
                    state.joined.remove(&arrival.use_id);
                }
                _ => {}
            }
            let in_flight = if state.joined.contains(&arrival.use_id) {
                let record = state.records.get(&arrival.use_id);
                let started = record.is_some_and(|record| {
                    record.standing != muster_verbs::acting::Standing::Queued
                });
                Admitted::InFlight { started }
            } else {
                Admitted::TakenUp
            };
            (tried, again, in_flight)
        };
        let use_id = &arrival.use_id;
        match tried {
            Tried::Underway if again => {
                let carried = carry::post_again(self, shared, use_id, by, intent);
                self.carried(shared, arrival, carried);
            }
            Tried::Underway if arrival.asker != HERE => {
                far::send_admitted(shared, arrival, in_flight);
            }
            Tried::Nothing | Tried::Underway => {}
            Tried::Answer(ending) => {
                let told = Told {
                    use_id: use_id.clone(),
                    try_number: arrival.try_number,
                    asker: arrival.asker.clone(),
                    ending,
                };
                self.tell_asker(shared, told);
            }
            Tried::TakeUp => {
                let carried = carry::carry(self, shared, use_id, by, intent, left_ms);
                self.carried(shared, arrival, carried);
            }
        }
    }

    fn carried(self: &Arc<Self>, shared: &Arc<Shared>, arrival: &Arrival, carried: carry::Carried) {
        let underway = match carried {
            carry::Carried::Queued { pane } => Underway::Pane(pane),
            carry::Carried::AtHome => Underway::AtHome { answered: false },
            carry::Carried::Ended(ending) => {
                self.work_ended(shared, &arrival.use_id, ending);
                return;
            }
        };
        let typed_here = matches!(underway, Underway::Pane(_));
        if let Some(state) = self.state().as_mut() {
            state.underway.insert(arrival.use_id.clone(), underway);
            if arrival.asker == HERE {
                let heard = Heard::Admitted(Admitted::TakenUp);
                state.tell(&arrival.use_id, arrival.try_number, &heard);
            }
        }
        if arrival.asker != HERE {
            far::send_admitted(shared, arrival, Admitted::TakenUp);
        }
        if typed_here {
            shared.doorbell.nudge();
        }
    }

    /// Records that a verb with no line to type is about to act, and writes it down first.
    /// An error is how the use ends when nothing may be done: it ended meanwhile, or the start
    /// could not be written.
    fn begin(&self, use_id: &UseId) -> Result<(), Ending> {
        let mut state = self.state();
        let Some(state) = state.as_mut() else { return Err(Ending::cancelled()) };
        if !state.records.started(use_id) {
            return Err(Ending::cancelled());
        }
        if state.keep_record(use_id, "started") { Ok(()) } else { Err(unrecorded()) }
    }

    /// The work of a record ended: the record is written, and then whoever asked is told.
    fn work_ended(self: &Arc<Self>, shared: &Arc<Shared>, use_id: &UseId, ending: Ending) {
        let told = {
            let mut state = self.state();
            let Some(state) = state.as_mut() else { return };
            let told = state.records.ended(use_id, ending);
            if told.is_some() {
                let _ = state.keep_record(use_id, "ended");
                state.underway.remove(use_id);
                state.joined.remove(use_id);
            }
            told
        };
        if let Some(told) = told {
            self.tell_asker(shared, told);
        }
    }

    /// Tells the daemon that was asked how a try ended here: this one, or the one a link reaches.
    fn tell_asker(self: &Arc<Self>, shared: &Arc<Shared>, told: Told) {
        if told.asker == HERE {
            let effects = self.changed("ending", |state| {
                state.bindings.heard(&told.use_id, told.try_number, told.ending, now_ms())
            });
            self.effects(shared, effects);
        } else {
            far::send_ended(shared, &told);
        }
    }

    /// A cancel arrived for a use: what it has queued and not typed is dropped, and a try that
    /// has begun is left to end as it really ends.
    fn cancel_here(self: &Arc<Self>, shared: &Arc<Shared>, arrival: &Arrival) {
        let (cancelled, pane) = {
            let mut state = self.state();
            let Some(state) = state.as_mut() else { return };
            let cancelled = state.records.on_cancel(arrival);
            match cancelled {
                Cancelled::Nothing => {}
                Cancelled::Underway => {
                    let _ = state.keep_record(&arrival.use_id, "tried");
                }
                Cancelled::Drop(_) | Cancelled::Answer(_) => {
                    let _ = state.keep_record(&arrival.use_id, "ended");
                }
            }
            let pane = match state.underway.get(&arrival.use_id) {
                Some(Underway::Pane(pane)) => Some(pane.clone()),
                _ => None,
            };
            (cancelled, pane)
        };
        let ending = match cancelled {
            Cancelled::Nothing | Cancelled::Underway => return,
            Cancelled::Drop(ending) => {
                if let Some(pane) = pane {
                    shared.lock().cancel_use(&pane, &arrival.use_id);
                }
                if let Some(state) = self.state().as_mut() {
                    state.underway.remove(&arrival.use_id);
                }
                ending
            }
            Cancelled::Answer(ending) => ending,
        };
        let told = Told {
            use_id: arrival.use_id.clone(),
            try_number: arrival.try_number,
            asker: arrival.asker.clone(),
            ending,
        };
        self.tell_asker(shared, told);
    }
    #[cfg(test)]
    pub(crate) fn drain_ended_for_test(&self) -> Vec<(UseId, Ending)> {
        let Some(inbox) = poison::lock(&self.inbox, "daemon.verbs.inbox").take() else {
            return Vec::new();
        };
        let mut ended = Vec::new();
        while let Ok(job) = inbox.try_recv() {
            if let Job::Ended { use_id, ending } = job {
                ended.push((use_id, ending));
            }
        }
        *poison::lock(&self.inbox, "daemon.verbs.inbox") = Some(inbox);
        ended
    }
}

/// The ending of a step whose record could not be written, which was therefore not taken.
fn unrecorded() -> Ending {
    Ending::gave_up(Reason::Cannot)
}

fn unavailable() -> host::Called {
    host::Called { submission: None, ending: Some(Ending::gave_up(Reason::Restarted)) }
}

fn hearing(state: &mut State, use_id: &UseId, try_number: u32) -> Receiver<Heard> {
    let (heard, hearing) = mpsc::channel();
    state.hearing.entry(use_id.clone()).or_default().push((try_number, heard));
    hearing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_word_ends_a_verb_with_the_designs_reason_or_the_guard_that_failed() {
        assert_eq!(ending_for("no_pane", None), Ending::refused(Reason::NoPane));
        assert_eq!(
            ending_for("guard", Some(GuardWord::Session)),
            Ending::guard(GuardWord::Session)
        );
        assert_eq!(ending_for("holding_changed", None), Ending::guard(GuardWord::Holding));
        assert_eq!(ending_for("maker_busy", None), Ending::guard(GuardWord::OutOfReach));
        assert_eq!(ending_for("not_at_rest", None), Ending::refused(Reason::Busy));
        assert_eq!(ending_for("unreachable", None), Ending::gave_up(Reason::Unreachable));
        let told = ending_for("already_told", None);
        assert_eq!((told.outcome, told.already), (muster_verbs::Outcome::Done, true));
    }

    #[test]
    fn a_plugin_is_held_to_its_rate_and_to_four_typed_lines_a_minute_for_each_pane() {
        let plugin = PluginId::new("compaction").unwrap();
        let mut rates = Rates::default();
        let now = Instant::now();
        for _ in 0..TYPING_PER_MINUTE {
            assert!(rates.admit(&plugin, Some("p1"), now));
        }
        assert!(!rates.admit(&plugin, Some("p1"), now), "a fifth line for the pane");
        assert!(rates.admit(&plugin, Some("p2"), now), "another pane has its own count");
        assert!(rates.admit(&plugin, Some("p1"), now + MINUTE), "a minute on");

        let mut rates = Rates::default();
        let admitted = (0..100).filter(|_| rates.admit(&plugin, None, now)).count();
        assert_eq!(admitted, 40, "the burst");
    }

    #[test]
    fn a_running_daemons_journal_is_rewritten_to_what_it_keeps_once_it_has_grown() {
        let directory =
            std::env::temp_dir().join(format!("muster-verbs-{}-grown", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let (mut state, _) = State::open(&directory);
        state.asked.rewrite_from(4096);
        let caller = Caller::Program { name: "dashboard".to_string() };
        let bind = |state: &mut State, operation: &str| {
            let call = Call {
                caller: caller.clone(),
                operation: operation.to_string(),
                work: Work { verb: Verb::Compact, target: "p1".to_string() },
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            let (answer, change) = state.bindings.call(call, now_ms());
            let asked::Called::Began { use_id, .. } = answer else { panic!("{answer:?}") };
            let intent = Intent::Compact {
                pane: "p1".to_string(),
                focus: None,
                then: None,
                guards: host::Guards::default(),
            };
            state.intents.insert(use_id.clone(), intent);
            assert!(state.keep_asked(&change, "binding"));
            use_id
        };
        let live = bind(&mut state, "kept");
        let mut largest = 0;
        for n in 0..300 {
            let use_id = bind(&mut state, &format!("op-{n}"));
            let ended = state.bindings.ended_here(&use_id, unrecorded(), now_ms());
            assert!(state.keep_asked(&ended, "ending"));
            let forgotten = state.bindings.forget(&caller, &format!("op-{n}"), now_ms());
            assert!(state.keep_asked(&forgotten, "forgotten"));
            state.rewrite_if_needed();
            largest = largest.max(state.asked.bytes());
        }
        assert!(largest < 2 * 4096, "the journal grew to {largest} bytes");

        drop(state);
        let (state, _) = State::open(&directory);
        let kept: Vec<&UseId> = state.bindings.iter().map(|binding| &binding.use_id).collect();
        assert_eq!(kept, vec![&live]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_record_synced_now_first_syncs_a_binding_written_unsynced() {
        let directory =
            std::env::temp_dir().join(format!("muster-verbs-{}-flush", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let (mut state, _) = State::open(&directory);
        let call = Call {
            caller: Caller::Program { name: PERSON.to_string() },
            operation: "handover".to_string(),
            work: Work { verb: Verb::Compact, target: "p1".to_string() },
            acting: HERE.to_string(),
            give_up_after_ms: asked::GIVE_UP_AFTER_MS,
            fresh: fresh_use(),
        };
        let (answer, change) = state.bindings.call(call, now_ms());
        let asked::Called::Began { use_id, .. } = answer else { panic!("{answer:?}") };
        let intent = Intent::Compact {
            pane: "p1".to_string(),
            focus: None,
            then: None,
            guards: host::Guards::default(),
        };
        state.intents.insert(use_id.clone(), intent);
        assert!(state.keep_asked_as(&change.touched, "binding", Flush::Later));
        assert!(state.asked.has_unsynced());

        assert!(state.keep_record(&use_id, "queued"));
        assert!(!state.asked.has_unsynced(), "the binding reached the disk before the record");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn two_use_ids_differ() {
        assert_ne!(fresh_use(), fresh_use());
        assert_eq!(fresh_use().0.len(), 32);
    }

    #[test]
    fn repeating_an_in_flight_call_attaches_a_waiter_for_its_ending() {
        let dir = std::env::temp_dir().join(format!("muster-verbs-repeat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = mpsc::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, _) = State::open(&verbs.directory);

        let make_call = || {
            let intent = Intent::Ring {
                member: "otter".into(),
                group: "g".into(),
                guards: host::Guards::default(),
            };
            let call = Call {
                caller: Caller::Program { name: "lookout".into() },
                operation: "ring-1".into(),
                work: intent.work(),
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            (call, intent)
        };

        let (call1, intent1) = make_call();
        let first = verbs.bind_in_state(&mut state, call1, intent1, true);
        let rx1 = first.hearing.expect("first call waits");

        let (call2, intent2) = make_call();
        let second = verbs.bind_in_state(&mut state, call2, intent2, true);
        assert_eq!(second.called.submission, first.called.submission);
        let rx2 = second.hearing.expect("repeat while in flight also waits");

        let use_id = state
            .bindings
            .named(&Caller::Program { name: "lookout".into() }, "ring-1")
            .unwrap()
            .use_id
            .clone();
        state.tell(&use_id, 1, &Heard::Ended(Ending::done()));
        assert_eq!(rx1.try_recv(), Ok(Heard::Ended(Ending::done())));
        assert_eq!(rx2.try_recv(), Ok(Heard::Ended(Ending::done())));

        // A queued verb's repeat attaches no waiter (no dead sender retained).
        let compact = || {
            let intent = Intent::Compact {
                pane: "p1".into(),
                focus: None,
                then: None,
                guards: host::Guards::default(),
            };
            let call = Call {
                caller: Caller::Program { name: "lookout".into() },
                operation: "compact-1".into(),
                work: intent.work(),
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            (call, intent)
        };
        let (c1, i1) = compact();
        assert!(verbs.bind_in_state(&mut state, c1, i1, true).hearing.is_some());
        let (c2, i2) = compact();
        assert!(verbs.bind_in_state(&mut state, c2, i2, true).hearing.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deferred_tell_for_try_one_does_not_answer_try_two_s_waiter() {
        let dir =
            std::env::temp_dir().join(format!("muster-verbs-tell-try-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = mpsc::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, _) = State::open(&verbs.directory);

        let make_call = || {
            let intent = Intent::Close {
                pane: "p1".into(),
                with_maker: false,
                guards: host::Guards::default(),
            };
            let call = Call {
                caller: Caller::Program { name: "lookout".into() },
                operation: "close-retry".into(),
                work: intent.work(),
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            (call, intent)
        };
        let (call1, intent1) = make_call();
        let rx1 = verbs.bind_in_state(&mut state, call1, intent1, true).hearing.unwrap();
        let use_id = state
            .bindings
            .named(&Caller::Program { name: "lookout".into() }, "close-retry")
            .unwrap()
            .use_id
            .clone();
        // Cancel try 1 while unsent: binding ends `cancelled`, Tell for try 1 is deferred.
        let cancelled = state.bindings.cancel(
            &Caller::Program { name: "lookout".into() },
            "close-retry",
            now_ms(),
        );
        assert_eq!(cancelled.effects.len(), 1);
        // Caller immediately starts try 2 before try 1's Tell runs.
        let (call2, intent2) = make_call();
        let rx2 = verbs.bind_in_state(&mut state, call2, intent2, true).hearing.unwrap();
        // Delivering try 1's Tell answers rx1 and leaves rx2 waiting for try 2.
        state.tell(&use_id, 1, &Heard::Ended(Ending::cancelled()));
        assert_eq!(rx1.try_recv(), Ok(Heard::Ended(Ending::cancelled())));
        assert!(matches!(rx2.try_recv(), Err(mpsc::TryRecvError::Empty)));
        state.tell(&use_id, 2, &Heard::Ended(Ending::done()));
        assert_eq!(rx2.try_recv(), Ok(Heard::Ended(Ending::done())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_for_program_takes_an_in_flight_try_s_ended_record_so_binding_and_record_agree() {
        let dir = std::env::temp_dir().join(format!("muster-verbs-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = mpsc::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, _) = State::open(&verbs.directory);

        let intent = Intent::Compact {
            pane: "p1".into(),
            focus: None,
            then: None,
            guards: host::Guards::default(),
        };
        let call = Call {
            caller: Caller::Program { name: "lookout".into() },
            operation: "op-read".into(),
            work: intent.work(),
            acting: HERE.to_string(),
            give_up_after_ms: asked::GIVE_UP_AFTER_MS,
            fresh: fresh_use(),
        };
        let now = now_ms();
        let (asked::Called::Began { use_id, try_number, deadline_at_ms, .. }, _) =
            state.bindings.call(call, now)
        else {
            panic!("expected Began");
        };
        state.intents.insert(use_id.clone(), intent);
        state.bindings.send(&use_id);
        let arrival =
            Arrival { use_id: use_id.clone(), try_number, deadline_at_ms, asker: HERE.to_string() };
        assert_eq!(state.records.on_try(&arrival, now), Tried::TakeUp);
        // The acting record ends before the binding hears it.
        assert!(state.records.ended(&use_id, Ending::done()).is_some());
        assert!(state.bindings.get(&use_id).unwrap().in_flight());
        *verbs.state() = Some(state);

        let read = verbs.read_for_program("lookout", "op-read").expect("binding exists");
        assert_eq!(read.ending, Some(Ending::done()));
        assert_eq!(
            read.record.as_ref().map(|record| &record.standing),
            Some(&muster_verbs::acting::Standing::Ended(Ending::done()))
        );
        // The binding itself now holds the ending, so a late heard does nothing.
        let mut guard = verbs.state();
        let state = guard.as_mut().unwrap();
        assert_eq!(state.bindings.get(&use_id).unwrap().ending(), Some(&Ending::done()));
        assert!(state.bindings.heard(&use_id, try_number, Ending::done(), now).effects.is_empty());
        drop(guard);
        let inbox = poison::lock(&verbs.inbox, "test").take().unwrap();
        assert!(matches!(inbox.try_recv(), Ok(Job::Effects(effects)) if effects.len() == 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_cancel_pinned_to_try_one_cannot_withdraw_try_two() {
        let dir = std::env::temp_dir().join(format!("muster-verbs-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = mpsc::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, _) = State::open(&verbs.directory);

        let make_call = || {
            let intent = Intent::Compact {
                pane: "p1".into(),
                focus: None,
                then: None,
                guards: host::Guards::default(),
            };
            let call = Call {
                caller: Caller::Program { name: "lookout".into() },
                operation: "op-cancel".into(),
                work: intent.work(),
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            (call, intent)
        };
        let now = now_ms();
        let (call1, intent1) = make_call();
        let (asked::Called::Began { use_id, try_number: 1, deadline_at_ms: d1, .. }, _) =
            state.bindings.call(call1, now)
        else {
            panic!("expected try 1");
        };
        state.intents.insert(use_id.clone(), intent1);
        state.bindings.send(&use_id);
        let arrival1 = Arrival {
            use_id: use_id.clone(),
            try_number: 1,
            deadline_at_ms: d1,
            asker: HERE.to_string(),
        };
        assert_eq!(state.records.on_try(&arrival1, now), Tried::TakeUp);
        *verbs.state() = Some(state);

        // Cancel try 1: queued job is pinned to try_number 1 without doing journal I/O here.
        assert!(verbs.cancel_for_program("lookout", "op-cancel"));
        let inbox = poison::lock(&verbs.inbox, "test").take().unwrap();
        let Ok(Job::CancelTry { use_id: cancel_use, try_number: 1 }) = inbox.try_recv() else {
            panic!("expected queued CancelTry for try 1");
        };

        // Before that cancel runs, try 1 ends doing nothing and try 2 begins.
        let mut guard = verbs.state();
        let state = guard.as_mut().unwrap();
        assert!(state.records.ended(&use_id, Ending::refused(Reason::Pending)).is_some());
        state.bindings.heard(&use_id, 1, Ending::refused(Reason::Pending), now + 1);
        let (call2, intent2) = make_call();
        let (asked::Called::Began { try_number: 2, deadline_at_ms: d2, .. }, _) =
            state.bindings.call(call2, now + 2)
        else {
            panic!("expected try 2");
        };
        state.intents.insert(use_id.clone(), intent2);
        state.bindings.send(&use_id);
        let arrival2 = Arrival {
            use_id: use_id.clone(),
            try_number: 2,
            deadline_at_ms: d2,
            asker: HERE.to_string(),
        };
        assert_eq!(state.records.on_try(&arrival2, now + 2), Tried::TakeUp);

        // Now the late CancelTry for try 1 runs: binding ignores it and try 2 stays live.
        assert_eq!(state.bindings.cancel_try(&cancel_use, 1, now + 3), Change::default());
        assert_eq!(
            state.records.get(&use_id).unwrap().standing,
            muster_verbs::acting::Standing::Queued
        );
        assert_eq!(state.records.get(&use_id).unwrap().try_number, 2);
        assert_eq!(state.bindings.get(&use_id).unwrap().try_number, 2);
        assert!(state.bindings.get(&use_id).unwrap().in_flight());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
