//! Verbs: what a plugin, a program or a person asks this daemon to do to a pane or a group
//! (`docs/contracts.md`, section 4), and how each ends exactly once.
//!
//! The daemon that is asked binds the operation's name to a use and counts the tries under it
//! ([`zeno_verbs::asked`]). The daemon that acts keeps a record of each use, so that a try sent
//! again does nothing twice ([`zeno_verbs::acting`]). Here both are one daemon unless the verb
//! is for a pane or a group another machine runs, and then a try crosses the link ([`far`]).
//!
//! A try is bound before it is sent, queued before its work is, and started before it acts.
//! For local Lua workspace and canvas work, one journal entry can keep both the binding and
//! its started record. Recovering that entry prevents a second try if the ending was lost.
//!
//! One thread, `verbs`, carries everything out, so no caller waits on a link. It never holds the
//! lock on [`State`] while it takes the session's, and the session never waits on it: what the
//! session has to say goes through a channel.
//!
//! The journals have a lock of their own, taken before the one on [`State`]. A step that writes
//! holds it throughout ([`Verbs::step`]), and the lock on [`State`] only to make its change, so
//! that a thread holding the session's lock can take that one and never wait on a disk.

pub(crate) mod calling;
pub(crate) mod canvas;
mod carry;
mod far;
pub(crate) mod forward;
mod group;
pub(crate) mod group_log;
pub(crate) mod open_url;
pub(crate) mod opens_on;
pub(crate) mod pane_text;
pub(crate) mod pane_type;
mod program;
mod reading;
mod reopen;
mod send;
pub(crate) mod store;
pub(crate) mod workspace;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeno_core::call_rate::CallRate;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::PendingPluginIntent;
use zeno_lua::host::{self, Intent, PluginId, PluginIdentity};
use zeno_verbs::acting::{Arrival, Cancelled, Record, Records, Told, Tried};
use zeno_verbs::asked::{self, Binding, Bindings, Call, Caller, Change, Effect, Work};
use zeno_verbs::{Ending, Expect, GuardWord, Reason, Rules, UseId, Verb};

pub(crate) use far::{guards_for, received, record_for};
pub(crate) use program::PostReply;

use self::store::{Journal, Kept, Unwritten};
use crate::api::Cause;
use crate::clock::{self, Moment};
use crate::plugins::{ToWorker, WorkerSender};
use crate::session::{Bound, Shared};
use crate::settle::{self, Round};

/// The name a person's request binds its operation under: one made from the command line, which
/// names no program. It is outside the client name grammar, so no program shares them.
const PERSON: &str = "@person";

/// The daemon that acts, as a binding names it, when it is this one.
const HERE: &str = "";
const WAITING_FOR_HOME: &str = "waiting_for_conversation_home";
const WAITING_FOR_DAEMON: &str = "waiting_for_daemon";

/// How many intents that type into one pane a plugin may call each minute.
const TYPING_PER_MINUTE: usize = 4;
const MINUTE: Duration = Duration::from_mins(1);

/// How long past its deadline a try this daemon acts on itself is left for its own work to end,
/// before it ends `unknown` with `no_answer`.
const OWN_WORK_GRACE_MS: u64 = 2_000;

/// How long after it was first sent a post whose answer was lost is asked for again: an hour less
/// than its home remembers it.
const ASKED_AGAIN_FOR_MS: u64 = zeno_msg::OPERATION_RETENTION_MS - 60 * 60 * 1000;

/// How long the thread sleeps when nothing is in flight, before it looks for what to forget.
const IDLE: Duration = Duration::from_mins(10);
const ENDING_SYNC_DELAY: Duration = Duration::from_millis(100);

/// Test-only: milliseconds added to the clock bindings and records are kept by, so that a test
/// can put two daemons' clocks hours apart. Debug builds only.
const CLOCK_OFFSET: &str = "ZENO_DAEMON_CLOCK_OFFSET_MS";

/// The time bindings and records are kept by.
fn now_ms() -> u64 {
    static OFFSET_MS: OnceLock<i64> = OnceLock::new();
    let offset_ms = *OFFSET_MS.get_or_init(|| {
        let said = cfg!(debug_assertions).then(|| std::env::var(CLOCK_OFFSET).ok()).flatten();
        said.and_then(|said| said.parse().ok()).unwrap_or(0)
    });
    clock::now_ms().saturating_add_signed(offset_ms)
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
        "recipient_busy" | "parent_busy" => Ending::guard(GuardWord::OutOfReach),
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
                        "check" => "this is a bug in Zeno: the word needs a reason in \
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

/// Confirms that a linked pane still has the state its daemon last published.
pub(crate) fn remote_pane_state_holds(
    shared: &Shared,
    machine: &str,
    record: &zeno_api::Pane,
) -> Option<bool> {
    let pane = crate::plugins::mirrored_pane(record, machine);
    let state = host::pane_facts(&pane).state?;
    let expect = Expect { state: Some(zeno_verbs::Want::Is(state)), ..Expect::default() };
    match far::check_guards(shared, machine, &record.pane, &expect, &[]) {
        far::Checked::Holds => Some(true),
        far::Checked::Ended(ending) if ending.guard == Some(GuardWord::State) => Some(false),
        _ => None,
    }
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
    /// What became of a program's post, before its ending if it has one yet.
    Replied(Replied),
    Ended(Ending),
}

/// A [`PostReply`], handed to every connection that waits on it.
#[derive(Debug, Clone)]
pub(crate) struct Replied(pub(crate) Arc<PostReply>);

impl PartialEq for Replied {
    fn eq(&self, other: &Replied) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Replied {}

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
    pub(crate) standing: zeno_verbs::acting::Standing,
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
    /// The try was in flight before the call.
    pub(crate) joined: bool,
}

/// A binding as its journal keeps it: with what the try asks for, so that a try can be sent
/// again after a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Asked {
    binding: Binding,
    intent: Intent,
    /// The group and number of a program's post, once it is posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    landed: Option<(String, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_record: Option<Record>,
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
    /// `lost` is how to ask again, once its answer is known never to come.
    AtHome { first_sent_at_ms: u64, lost: Option<Lost> },
    /// Being carried out on a thread of its own, which ends it.
    Working,
    /// A method that the code of a pane's type runs.
    Calling(calling::Running),
}

impl Underway {
    fn resend_until_ms(&self) -> Option<u64> {
        match self {
            Underway::AtHome { first_sent_at_ms, lost: Some(_) } => {
                Some(first_sent_at_ms.saturating_add(ASKED_AGAIN_FOR_MS))
            }
            _ => None,
        }
    }

    /// How to ask the post's home again, once: none while its answer may still come, nor once the
    /// home may have forgotten the post and would make it a second time.
    fn ask_again(&mut self, now_ms: u64) -> Option<Lost> {
        if now_ms >= self.resend_until_ms()? {
            return None;
        }
        match self {
            Underway::AtHome { lost, .. } => lost.take(),
            _ => None,
        }
    }
}

/// A post whose answer never came.
#[derive(Debug, Clone)]
enum Lost {
    /// A plugin's, as it was sent.
    Sent(Box<zeno_msg::Away>),
    /// A program's, which the message store keeps where it sent.
    ByProgram,
}

/// The files [`State`] is written to.
struct Journals {
    asked: Journal<Asked>,
    acting: Journal<Record>,
    sync_at: Option<std::time::Instant>,
}

impl Journals {
    /// The bindings first, so that a record is never on the disk without the binding it answers.
    fn append(&mut self, mut lines: Lines) -> Written {
        let asked = if !lines.asked.is_empty() {
            lines.buffered.append(&mut lines.asked);
            let asked = self.asked.append(lines.buffered).is_ok();
            self.sync_at = None;
            asked
        } else if !lines.buffered.is_empty() {
            let asked = self.asked.append_buffered(lines.buffered).is_ok();
            self.sync_at.get_or_insert_with(|| clock::machine_now() + ENDING_SYNC_DELAY);
            asked
        } else {
            true
        };
        Written { asked, acting: asked && self.acting.append(lines.acting).is_ok() }
    }

    fn rewrite(&mut self, whole: &Whole) -> Written {
        self.asked.rewrite(&whole.asked, whole.next_submission);
        self.acting.rewrite(&whole.acting, 0);
        self.sync_at = None;
        Written { asked: !self.asked.is_behind(), acting: !self.is_behind() }
    }

    fn sync_endings(&mut self) -> bool {
        self.sync_at.take().is_none() || self.asked.sync()
    }

    fn is_behind(&self) -> bool {
        self.asked.is_behind() || self.acting.is_behind()
    }

    fn needs_rewrite(&self) -> bool {
        self.asked.needs_rewrite() || self.acting.needs_rewrite()
    }
}

/// What of a write to the journals reached the disk: the bindings, and the records with them.
#[derive(Clone, Copy)]
struct Written {
    asked: bool,
    acting: bool,
}

/// Lines waiting to be written to the journals.
#[derive(Default)]
struct Lines {
    asked: Vec<Unwritten>,
    acting: Vec<Unwritten>,
    buffered: Vec<Unwritten>,
}

impl Lines {
    fn is_empty(&self) -> bool {
        self.asked.is_empty() && self.acting.is_empty() && self.buffered.is_empty()
    }
}

/// Everything the journals keep.
struct Whole {
    asked: Vec<Asked>,
    next_submission: u64,
    acting: Vec<Record>,
}

struct State {
    bindings: Bindings,
    records: Records,
    local: HashSet<UseId>,
    /// A local first try whose queue and binding can share its start write.
    batched: HashSet<UseId>,
    /// The changes not yet written.
    unwritten: Lines,
    /// What each binding's try asks for.
    intents: HashMap<UseId, Intent>,
    underway: HashMap<UseId, Underway>,
    /// The group and number of each program's post, once it is posted.
    landed: HashMap<UseId, (String, u64)>,
    /// The request each program's post is made for, until it is carried out.
    causes: HashMap<UseId, Cause>,
    /// The uses whose work a try later than the one it was taken up for has found in flight.
    joined: HashSet<UseId>,
    hearing: HashMap<UseId, Vec<(u32, Sender<Heard>)>>,
}

impl State {
    fn open(directory: &Path) -> (State, Journals, Vec<Told>) {
        let (asked, found) = Journal::<Asked>::open(directory.join("asked.log"));
        let mut intents = HashMap::new();
        let mut bindings = Vec::new();
        let mut landed = HashMap::new();
        let mut local_records = HashMap::new();
        for kept in found.kept {
            if let Some(at) = kept.landed {
                landed.insert(kept.binding.use_id.clone(), at);
            }
            intents.insert(kept.binding.use_id.clone(), kept.intent);
            if let Some(record) = kept.local_record {
                local_records.insert(record.use_id.clone(), record);
            }
            bindings.push(kept.binding);
        }
        // Submission numbers start from the clock, so that one a plugin kept from before a
        // restart is never given to another try even when the journal is gone.
        let next = found.mark.max(clock::now_ms().saturating_mul(1000));
        let next = bindings.iter().map(|binding| binding.submission + 1).fold(next, u64::max);
        let (acting, found) = Journal::<Record>::open(directory.join("acting.log"));
        let local = local_records.keys().cloned().collect();
        for record in found.kept {
            if local_records
                .get(&record.use_id)
                .is_none_or(|here| here.try_number < record.try_number)
            {
                local_records.insert(record.use_id.clone(), record);
            }
        }
        let mut state = State {
            bindings: Bindings::restored(Rules::DESIGN, bindings, next),
            records: Records::restored(Rules::DESIGN, local_records.into_values()),
            local,
            batched: HashSet::new(),
            unwritten: Lines::default(),
            intents,
            underway: HashMap::new(),
            landed,
            causes: HashMap::new(),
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
            state.landed.remove(use_id);
        }
        let mut journals = Journals { asked, acting, sync_at: None };
        // A fresh store has nothing to recover. Its first append creates and syncs the journal.
        if !matches!(directory.try_exists(), Ok(false)) {
            journals.rewrite(&state.whole());
        }
        (state, journals, told)
    }

    /// What to rewrite the journals with, which covers every line that waits to be written.
    fn whole(&mut self) -> Whole {
        self.unwritten = Lines::default();
        Whole {
            asked: self.bindings.iter().filter_map(|binding| self.kept(&binding.use_id)).collect(),
            next_submission: self.bindings.next_submission(),
            acting: self
                .records
                .iter()
                .filter(|record| !self.local.contains(&record.use_id))
                .cloned()
                .collect(),
        }
    }

    fn kept(&self, use_id: &UseId) -> Option<Asked> {
        let binding = self.bindings.get(use_id)?;
        let intent = self.intents.get(use_id)?.clone();
        let local_record = self.local.contains(use_id).then(|| self.records.get(use_id)).flatten();
        Some(Asked {
            binding: binding.clone(),
            intent,
            landed: self.landed.get(use_id).cloned(),
            local_record: local_record.cloned(),
        })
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
            self.keep_asked(&ended.touched, "ending");
        }
    }

    /// Has each binding in `touched` written as it now stands. `record` names the kind of change,
    /// for a fault.
    fn keep_asked(&mut self, touched: &[UseId], record: &'static str) {
        for use_id in touched {
            if self.batched.contains(use_id) && matches!(record, "binding" | "sent") {
                continue;
            }
            // A repeat brings its own intent, so an ended try's is kept only to describe it.
            if self.bindings.get(use_id).is_some_and(|binding| binding.ending().is_some())
                && let Some(intent) = self.intents.get_mut(use_id)
            {
                intent.shed();
            }
            let line = match self.kept(use_id) {
                Some(kept) => Unwritten::put(record, &kept),
                None if self.bindings.get(use_id).is_none() => {
                    self.intents.remove(use_id);
                    self.landed.remove(use_id);
                    self.causes.remove(use_id);
                    self.hearing.remove(use_id);
                    self.local.remove(use_id);
                    self.batched.remove(use_id);
                    Unwritten::dropped(use_id)
                }
                None => continue,
            };
            if record == "ending" && self.batched.remove(use_id) {
                self.unwritten.buffered.push(line);
            } else {
                self.unwritten.asked.push(line);
            }
        }
    }

    /// Has the record of `use_id` written as it now stands.
    fn keep_record(&mut self, use_id: &UseId, record: &'static str) {
        if self.local.contains(use_id) {
            if !self.batched.contains(use_id) || !matches!(record, "queued" | "ended") {
                self.keep_asked(std::slice::from_ref(use_id), record);
            }
            return;
        }
        let line = match self.records.get(use_id) {
            Some(kept) => Unwritten::put(record, kept),
            None => Unwritten::dropped(use_id),
        };
        self.unwritten.acting.push(line);
    }

    /// Ends each use in `touched` that is still in flight `gave_up` with `cannot`, because the
    /// line its next step needed could not be written, and hands back what tells its caller.
    fn give_up_unrecorded(&mut self, touched: &[UseId]) -> Vec<Effect> {
        let now_ms = now_ms();
        let mut effects = Vec::new();
        for use_id in touched {
            if self.bindings.get(use_id).is_some_and(Binding::in_flight) {
                let ended = self.bindings.ended_unsent(use_id, unrecorded(), now_ms);
                self.keep_asked(&ended.touched, "ending");
                effects.extend(ended.effects);
            }
        }
        effects
    }

    /// Binds a call, and hands back the use it began a try of, if it began one.
    fn bind(
        &mut self,
        call: Call,
        intent: Intent,
        hear: bool,
        batch: bool,
    ) -> (Calling, Option<UseId>) {
        let refused = |reason| Calling {
            called: host::Called::refused(reason),
            hearing: None,
            joined: false,
        };
        if matches!(call.caller, Caller::Plugin { .. }) {
            let waiting = self
                .bindings
                .iter()
                .filter(|binding| binding.in_flight() && binding.caller == call.caller)
                .count();
            if waiting >= host::caps::INTENTS_WAITING_PER_PLUGIN {
                return (refused(Reason::QueueFull), None);
            }
        }
        let waits_for_ending = queued_on(&intent).is_none();
        let (bound, change) = self.bindings.call(call, now_ms());
        match bound {
            asked::Called::Reused => (refused(Reason::OperationReused), None),
            asked::Called::InFlight { use_id, submission } => {
                let try_number = self.bindings.get(&use_id).map_or(1, |binding| binding.try_number);
                let hearing =
                    (hear && waits_for_ending).then(|| hearing(self, &use_id, try_number));
                let called = host::Called { submission: Some(submission), ending: None };
                (Calling { called, hearing, joined: true }, None)
            }
            asked::Called::Answered { submission, ending, .. } => {
                let called = host::Called { submission: Some(submission), ending: Some(ending) };
                (Calling { called, hearing: None, joined: false }, None)
            }
            asked::Called::Began { use_id, submission, try_number, .. } => {
                if batch && try_number == 1 {
                    self.batched.insert(use_id.clone());
                    self.local.insert(use_id.clone());
                }
                self.intents.insert(use_id.clone(), intent);
                self.keep_asked(&change.touched, "binding");
                let hearing = hear.then(|| hearing(self, &use_id, try_number));
                let called = host::Called { submission: Some(submission), ending: None };
                (Calling { called, hearing, joined: false }, Some(use_id))
            }
        }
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
    /// Lines wait to be written that no step here queued.
    Write,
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
        ending: Result<Ending, Box<zeno_msg::Away>>,
    },
    /// A program's post was carried out, or its answer was lost.
    ProgramPosted {
        use_id: UseId,
        posted: Box<program::Posted>,
    },
    /// Asks the home of a post whose answer was lost for it again.
    AskHomeAgain(UseId),
    Try(Box<far::Arrived>),
    CancelArrived(Arrival),
    /// What a change made on the caller's thread asks for.
    Effects(Vec<Effect>),
    /// The record of a step could not be written, so the step was not taken: the use ends as
    /// having done nothing at it, and its queued work is dropped.
    Unrecorded {
        use_id: UseId,
        step: zeno_verbs::Step,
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
    buckets: HashMap<PluginId, CallRate<Moment>>,
    /// When each plugin last called an intent that types to each pane.
    typed: HashMap<(PluginId, String), VecDeque<Moment>>,
}

impl Rates {
    /// Takes one call's room, unless the plugin is past its rate or past what one pane may be
    /// sent.
    fn admit(&mut self, plugin: &PluginId, typing_to: Option<&str>, now: Moment) -> bool {
        let bucket = self.buckets.entry(plugin.clone()).or_insert_with(|| CallRate::new(now));
        bucket.admit(now, Moment::saturating_duration_since, || {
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
            true
        })
    }
}

pub(crate) struct Verbs {
    /// None until the daemon serves, and so has the journals to itself.
    state: Mutex<Option<State>>,
    /// Taken before `state`, and never with the session's lock held.
    journals: Mutex<Option<Journals>>,
    jobs: Mutex<Sender<Job>>,
    job_receiver: Mutex<Option<Receiver<Job>>>,
    worker: Mutex<WorkerSender>,
    directory: PathBuf,
    shared: OnceLock<Weak<Shared>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    rates: Mutex<Rates>,
    /// The thread carries nothing out, as for a handoff.
    frozen: AtomicBool,
    /// Stopped after a handoff succeeded, so the thread carries out nothing more.
    handed_over: AtomicBool,
    outbox: far::Outbox,
    latest: calling::LatestCalls,
    workspace: workspace::Worker,
    /// Held by the thread while it carries one job out, so a freeze can wait for it.
    carrying: Mutex<()>,
    round: Round,
}

impl std::fmt::Debug for Verbs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Verbs").field("directory", &self.directory).finish_non_exhaustive()
    }
}

impl Verbs {
    pub(crate) fn new(worker: WorkerSender, socket: &Path) -> Verbs {
        let (jobs, job_receiver) = mpsc::channel();
        Verbs {
            state: Mutex::new(None),
            journals: Mutex::new(None),
            jobs: Mutex::new(jobs),
            job_receiver: Mutex::new(Some(job_receiver)),
            worker: Mutex::new(worker),
            directory: store::directory(socket),
            shared: OnceLock::new(),
            thread: Mutex::new(None),
            rates: Mutex::default(),
            frozen: AtomicBool::new(false),
            handed_over: AtomicBool::new(false),
            outbox: far::Outbox::default(),
            latest: calling::LatestCalls::default(),
            workspace: workspace::Worker::default(),
            carrying: Mutex::new(()),
            round: Round::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<State>> {
        poison::lock(&self.state, "daemon.verbs.state")
    }

    /// Makes a change, and has the lines it queued on the disk before this returns. When they
    /// could not be written, `unwritten` makes of the change what can be made of it without them.
    /// None when the daemon does not serve yet.
    fn step<T>(
        &self,
        change: impl FnOnce(&mut State) -> T,
        unwritten: impl FnOnce(&mut State, T) -> T,
    ) -> Option<T> {
        let mut journals = self.journals();
        let journals = journals.as_mut()?;
        let (changed, keeps_record) = {
            let mut state = self.state();
            let state = state.as_mut()?;
            let waiting = state.unwritten.acting.len();
            let changed = change(state);
            (changed, state.unwritten.acting.len() > waiting)
        };
        let written = self.write(journals);
        // A request that waits to be written goes in the same write, and a step that keeps no
        // record is not undone for that request's.
        let kept = if keeps_record { written.acting } else { written.asked };
        if kept {
            return Some(changed);
        }
        let changed = unwritten(self.state().as_mut()?, changed);
        // Told whether or not this is written: a caller never waits on a disk that fails.
        let _ = self.write(journals);
        Some(changed)
    }

    /// Writes what waits to be written. Where it could not be, the files are rewritten with
    /// everything that is kept before another line is written to them.
    fn write(&self, journals: &mut Journals) -> Written {
        let lines = match self.state().as_mut() {
            Some(state) if !state.unwritten.is_empty() => std::mem::take(&mut state.unwritten),
            _ => return Written { asked: true, acting: true },
        };
        if journals.is_behind() { self.rewrite(journals) } else { journals.append(lines) }
    }

    /// Writes what waits to be written and, once the journals have grown enough or are behind what
    /// is kept, rewrites them.
    fn catch_up(&self) {
        let mut journals = self.journals();
        let Some(journals) = journals.as_mut() else { return };
        let _ = self.write(journals);
        if journals.sync_at.is_some_and(|at| at <= clock::machine_now()) {
            journals.sync_endings();
        }
        if journals.needs_rewrite() {
            self.rewrite(journals);
        }
    }

    fn flush(&self, journals: &mut Journals) -> bool {
        if let Some(state) = self.state().as_mut() {
            let pending: Vec<_> = state.batched.iter().cloned().collect();
            state.keep_asked(&pending, "checkpoint");
        }
        let written =
            self.write(journals).acting && !journals.is_behind() && journals.sync_endings();
        written || self.rewrite(journals).acting
    }

    fn rewrite(&self, journals: &mut Journals) -> Written {
        let whole = self.state().as_mut().map(State::whole);
        whole.map_or(Written { asked: false, acting: false }, |whole| journals.rewrite(&whole))
    }

    fn journals(&self) -> std::sync::MutexGuard<'_, Option<Journals>> {
        poison::lock(&self.journals, "daemon.verbs.journals")
    }

    fn queue(&self, job: Job) {
        settle::handed_off();
        self.give(job);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn visit(self: &Arc<Self>) -> settle::Came<'static> {
        let asked = self.round.ask(false);
        self.give(Job::Write);
        let verbs = Arc::clone(self);
        Box::new(move || verbs.round.came_round(asked) || verbs.frozen.load(Ordering::SeqCst))
    }

    fn give(&self, job: Job) {
        let _ = poison::lock(&self.jobs, "daemon.verbs.jobs").send(job);
    }

    /// Reads the journals and starts the thread. Called once the daemon serves, when no other
    /// daemon writes them; a second call does nothing.
    pub(crate) fn start(self: &Arc<Self>, shared: Weak<Shared>) {
        let Some(job_receiver) =
            poison::lock(&self.job_receiver, "daemon.verbs.job_receiver").take()
        else {
            return;
        };
        let _ = self.shared.set(shared.clone());
        let (mut state, journals, told) = State::open(&self.directory);
        state.end_unrecorded_person_requests();
        let in_flight: Vec<UseId> = state
            .bindings
            .iter()
            .filter(|binding| binding.in_flight())
            .map(|binding| binding.use_id.clone())
            .collect();
        *self.state() = Some(state);
        *self.journals() = Some(journals);
        self.catch_up();
        let verbs = Arc::clone(self);
        let entry = self.round.start();
        let spawned = std::thread::Builder::new().name("verbs".to_string()).spawn(move || {
            entry.here();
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
                verbs.pass_time(&shared, now_ms());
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
            verbs.serve(&shared, &job_receiver);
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
        let deadline = clock::machine_now() + within;
        loop {
            if let Ok(_idle) = self.carrying.try_lock() {
                break;
            }
            if clock::machine_now() >= deadline {
                self.frozen.store(false, Ordering::SeqCst);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(journals) = self.journals().as_mut() {
            if !self.flush(journals) {
                // The daemon taking over would carry out what a caller here was told did nothing.
                self.frozen.store(false, Ordering::SeqCst);
                return false;
            }
            journals.asked.seal();
            journals.acting.seal();
        }
        true
    }

    /// Carries verbs out again after a handoff that failed, and writes down what was called
    /// meanwhile.
    pub(crate) fn thaw(&self) {
        if let Some(journals) = self.journals().as_mut() {
            journals.asked.unseal();
            journals.acting.unseal();
            self.rewrite(journals);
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
        let deadline = clock::machine_now() + Duration::from_secs(2);
        while !thread.is_finished() && clock::machine_now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }

    // ---- the daemon that is asked ---------------------------------------------------------

    /// A plugin calls a verb under an operation's name (`zeno_lua::host::Host::call`).
    pub(crate) fn call(
        &self,
        plugin: &PluginIdentity,
        operation: &str,
        intent: Intent,
    ) -> host::Called {
        let typing =
            matches!(intent, Intent::Compact { .. } | Intent::Clear { .. } | Intent::Type { .. });
        let typing_to = intent.pane().filter(|_| typing);
        let admitted = poison::lock(&self.rates, "daemon.verbs.rates").admit(
            &plugin.name,
            typing_to,
            clock::now(),
        );
        if !admitted {
            log::warn(
                "verb.rate_limited",
                fields! {
                    "plugin" => plugin.name,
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
        self.bind_opening(plugin.caller(), operation, intent, false).called
    }

    /// Binds a call. While it makes a pane whose id the caller drew, the newest call to that pane
    /// waits for it.
    fn bind_opening(&self, caller: Caller, operation: &str, intent: Intent, hear: bool) -> Calling {
        let shared = self.shared.get().and_then(Weak::upgrade);
        let opens = match (&intent, &shared) {
            (Intent::New { pane: Some(pane), machine, helper_of, typed, .. }, Some(shared)) => {
                let is_other =
                    |name: &String| !name.is_empty() && *name != shared.api.source().daemon;
                let machine =
                    opens_on::machine_for(shared, machine.as_ref(), helper_of.as_ref(), typed);
                let machine = machine.filter(is_other);
                self.latest.opens(pane, (caller.clone(), operation.to_string()), machine);
                Some((shared, pane.clone()))
            }
            _ => None,
        };
        let calling = self.bind(caller, operation, intent, hear, None);
        if let (Some((shared, pane)), Some(ending)) = (opens, &calling.called.ending) {
            calling::opened(shared, &pane, ending);
        }
        calling
    }

    /// Whether a call makes `pane` that is still under way, or that has just made it on another
    /// machine.
    pub(crate) fn is_opening(&self, pane: &str) -> bool {
        self.latest.is_opening(pane)
    }

    /// A program calls a verb under an operation's name, and may wait for what becomes of it.
    pub(crate) fn call_for_program(
        &self,
        program: &str,
        operation: &str,
        intent: Intent,
    ) -> Calling {
        let caller = Caller::Program { name: program.to_string() };
        self.bind_opening(caller, operation, intent, true)
    }

    /// [`Self::call_for_program`] for a post, made for the request `cause`. A repeat of one whose
    /// answer was lost has its home asked again.
    pub(crate) fn post_for_program(
        &self,
        program: &str,
        operation: &str,
        intent: Intent,
        cause: Cause,
    ) -> Calling {
        let caller = Caller::Program { name: program.to_string() };
        let calling = self.bind(caller.clone(), operation, intent, true, Some(cause));
        if calling.called.ending.is_none()
            && let Some(state) = self.state().as_ref()
            && let Some(binding) = state.bindings.named(&caller, operation)
        {
            self.queue(Job::AskHomeAgain(binding.use_id.clone()));
        }
        calling
    }

    /// The group and number of a program's post, when it was posted under `operation`.
    pub(crate) fn landed(&self, program: &str, operation: &str) -> Option<(String, u64)> {
        let caller = Caller::Program { name: program.to_string() };
        let state = self.state();
        let state = state.as_ref()?;
        let binding = state.bindings.named(&caller, operation)?;
        state.landed.get(&binding.use_id).cloned()
    }

    /// The request a program's post is first carried out for.
    fn cause_of(&self, use_id: &UseId) -> Option<Cause> {
        self.state().as_mut()?.causes.remove(use_id)
    }

    /// The daemon that a call's try goes to, or this one for a call that sends none.
    fn acting_for(
        &self,
        shared: &Shared,
        caller: &Caller,
        operation: &str,
        work: &Work,
        intent: &Intent,
    ) -> Result<String, &'static str> {
        let next = self.state().as_ref().map_or(asked::Next::Use, |state| {
            state.bindings.next(caller, operation, work, now_ms())
        });
        match next {
            asked::Next::Answer(_) => Ok(HERE.to_string()),
            asked::Next::Try { acting, .. } => Ok(acting),
            asked::Next::Use => carry::acting_daemon(shared, intent),
        }
    }

    fn bind(
        &self,
        caller: Caller,
        operation: &str,
        intent: Intent,
        hear: bool,
        cause: Option<Cause>,
    ) -> Calling {
        let refused = |reason| Calling {
            called: host::Called::refused(reason),
            hearing: None,
            joined: false,
        };
        let guards = intent.guards();
        if zeno_verbs::admits(intent.verb(), &guards.expect, &guards.unless).is_err() {
            return refused(Reason::Invalid);
        }
        let give_up_after_ms = guards.give_up_after_ms.unwrap_or(asked::GIVE_UP_AFTER_MS);
        let Some(shared) = self.shared.get().and_then(Weak::upgrade) else {
            return Calling { called: unavailable(), hearing: None, joined: false };
        };
        // What the caller asked for, so that a retry is known by it wherever the pane opens now.
        let work = intent.work();
        let intent = opens_on::placed(&shared, intent);
        let acting = match self.acting_for(&shared, &caller, operation, &work, &intent) {
            Ok(acting) => acting,
            Err(why) => {
                log::info(
                    "verb.unreachable",
                    fields! { "intent" => intent.name(), "why" => why, "operation" => operation },
                );
                let ending = Ending::gave_up(Reason::Unreachable);
                let ending = Some(if matches!(intent, Intent::Workspace { .. }) {
                    ending.with(zeno_verbs::Detail::Explanation { message: why.to_string() })
                } else {
                    ending
                });
                return Calling {
                    called: host::Called { submission: None, ending },
                    hearing: None,
                    joined: false,
                };
            }
        };
        // Refused before anything is bound: a daemon that would skip a field of the try is
        // never sent it in an older form (`docs/contracts.md`, section 4.6).
        if acting != HERE && far::too_old(&shared, &acting, &By::of(&caller), &intent) {
            return refused(Reason::PeerTooOld);
        }
        let call = Call {
            caller,
            operation: operation.to_string(),
            work,
            acting,
            give_up_after_ms,
            fresh: fresh_use(),
        };
        let batch = call.acting == HERE
            && matches!(call.caller, Caller::Plugin { .. })
            && !self.frozen.load(Ordering::SeqCst)
            && match &intent {
                Intent::CanvasOpen { .. } | Intent::CanvasWrite { .. } => true,
                // A workspace change can ask another daemon to change a tab or its panes.
                Intent::Workspace { .. } => shared.peers.machines().is_empty(),
                _ => false,
            };
        let bound = self.step(
            |state| state.bind(call, intent, hear, batch),
            |state, (calling, began)| match began {
                Some(use_id) => {
                    let ended = state.bindings.ended_here(&use_id, unrecorded(), now_ms());
                    state.keep_asked(&ended.touched, "ending");
                    let submission = calling.called.submission;
                    let ending = Some(unrecorded());
                    (
                        Calling {
                            called: host::Called { submission, ending },
                            hearing: None,
                            joined: false,
                        },
                        None,
                    )
                }
                None => (calling, None),
            },
        );
        let Some((calling, began)) = bound else {
            return Calling { called: unavailable(), hearing: None, joined: false };
        };
        if let Some(use_id) = began {
            if let (Some(cause), Some(state)) = (cause, self.state().as_mut()) {
                state.causes.insert(use_id.clone(), cause);
            }
            self.queue(Job::Send(use_id));
        }
        calling
    }

    /// A plugin takes back what an operation has queued and not typed.
    pub(crate) fn cancel(&self, plugin: &PluginIdentity, operation: &str) {
        let caller = plugin.caller();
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
    pub(crate) fn read(&self, plugin: &PluginIdentity, operation: &str) -> Option<host::Bound> {
        let caller = plugin.caller();
        let state = self.state();
        reading::for_plugin(state.as_ref()?, &caller, operation)
    }

    pub(crate) fn pending_plugin_intents(
        &self,
    ) -> HashMap<PluginIdentity, Vec<PendingPluginIntent>> {
        let mut pending: HashMap<_, Vec<_>> = HashMap::new();
        let guard = self.state();
        let Some(state) = guard.as_ref() else { return pending };
        for binding in state.bindings.iter().filter(|binding| binding.in_flight()) {
            let Some(plugin) = PluginIdentity::of_caller(&binding.caller) else { continue };
            let reason = match state.underway.get(&binding.use_id) {
                Some(Underway::Pane(_)) => "waiting_for_prompt",
                Some(Underway::AtHome { .. }) => WAITING_FOR_HOME,
                Some(Underway::Working | Underway::Calling(_)) => "running",
                None if binding.acting != HERE => WAITING_FOR_DAEMON,
                None => "queued",
            };
            let pane = state.intents.get(&binding.use_id).and_then(Intent::pane);
            pending.entry(plugin).or_default().push(PendingPluginIntent {
                operation: binding.operation.clone(),
                intent: binding.work.verb.as_str().to_string(),
                submission: binding.submission,
                pane: pane.map(str::to_string),
                reason: reason.to_string(),
                daemon: (binding.acting != HERE).then(|| binding.acting.clone()),
            });
        }
        for intents in pending.values_mut() {
            intents.sort_unstable_by_key(|intent| intent.submission);
        }
        pending
    }

    fn log_held_post(&self, use_id: &UseId, reason: &str) {
        let guard = self.state();
        let Some(state) = guard.as_ref() else { return };
        if let Some(binding) = state.bindings.get(use_id)
            && let Caller::Plugin { name, .. } = &binding.caller
            && binding.work.verb == Verb::Post
        {
            let pane = state.intents.get(use_id).and_then(Intent::pane);
            log::info(
                "plugin.intent.held",
                fields! {
                    "plugin" => name,
                    "intent" => "post",
                    "operation" => binding.operation,
                    "submission" => binding.submission,
                    "pane" => pane.unwrap_or_default(),
                    "reason" => reason,
                },
            );
        }
    }

    /// A plugin ends its use of a name. The name is free when this returns, so the plugin's next
    /// call under it begins a new use; what the cancel asks for is carried out after.
    pub(crate) fn forget(&self, plugin: &PluginIdentity, operation: &str) {
        let caller = plugin.caller();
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

    /// Gives `heir` the operations kept under its name alone (`zeno_lua::host::Host::adopt`).
    pub(crate) fn adopt(&self, heir: &PluginIdentity) {
        let by_name = PluginIdentity::named(heir.name.clone()).caller();
        let effects =
            self.changed("adopted", |state| state.bindings.adopt(&by_name, &heir.caller()));
        debug_assert!(effects.is_empty(), "adopting an operation sends and ends nothing");
    }

    /// A person takes back what an operation of theirs has queued and not typed. False when
    /// the operation has no try that could still have work queued.
    pub(crate) fn cancel_for_person(&self, operation: &str) -> PersonCancel {
        if self.cancel_for_program(PERSON, operation) {
            return PersonCancel::TakenBack;
        }
        let caller = Caller::Program { name: PERSON.to_string() };
        let typed = self.state().as_ref().is_some_and(|state| {
            let binding = state.bindings.named(&caller, operation);
            let record = binding.and_then(|binding| state.records.get(&binding.use_id));
            record.is_some_and(|record| record.standing.wrote_all_it_will())
        });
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
    /// has the name. This waits on another machine, so never on the verbs thread: the one a use was
    /// carried to, or the home of a post whose answer was lost, which is asked whether it has it.
    pub(crate) fn read_for_program(&self, program: &str, operation: &str) -> Option<Read> {
        let caller = Caller::Program { name: program.to_string() };
        let (acting, read_of, lost) = {
            let state = self.state();
            let state = state.as_ref()?;
            let binding = state.bindings.named(&caller, operation)?;
            let lost = state.underway.get(&binding.use_id).is_some_and(|underway| {
                matches!(underway, Underway::AtHome { lost: Some(Lost::ByProgram), .. })
            });
            (binding.acting.clone(), binding.use_id.clone(), lost)
        };
        if lost
            && let Some(shared) = self.shared.get().and_then(Weak::upgrade)
            && let Some((by, intent)) = self.asked_for(&read_of)
            && let Some(at) = program::find(&shared, &read_of, &by, &intent)
        {
            self.lost_post_found(&read_of, at);
        }
        let far = if acting == HERE {
            None
        } else {
            let shared = self.shared.get().and_then(Weak::upgrade);
            shared.and_then(|shared| far::record_of(&shared, &acting, &read_of))
        };
        let read = |state: &mut State| {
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
            let mut effects = Vec::new();
            if in_flight
                && let Some(record) = &record
                && record.try_number == try_number
                && let zeno_verbs::acting::Standing::Ended(ending) = &record.standing
            {
                let change = state.bindings.heard(&use_id, try_number, ending.clone(), now_ms());
                state.keep_asked(&change.touched, "ending");
                effects = change.effects;
            }
            let binding = state.bindings.named(&caller, operation)?;
            let (submission, ending) = (binding.submission, binding.ending().cloned());
            Some((Read { submission, ending, record }, effects))
        };
        let (read, effects) = self.step(read, |_, read| read)??;
        if !effects.is_empty() {
            self.queue(Job::Effects(effects));
        }
        Some(read)
    }

    /// A post whose answer was lost was made, as `at`.
    fn lost_post_found(&self, use_id: &UseId, at: (String, u64)) {
        self.keep_landed(use_id, at);
        let _ = self.end_record(use_id, Ending::done());
    }

    /// The record of a use that `asker`, another machine, sent here.
    fn held_for(&self, asker: &str, use_id: &UseId) -> Option<Held> {
        let state = self.state();
        let record = state.as_ref()?.records.get(use_id)?;
        (record.asker == asker).then(|| Held::of(record))
    }

    /// Binds a person's operation to work this daemon queues itself, under the session's lock:
    /// the try is bound, sent and taken up in one step, and the session then queues its work for
    /// the use this returns. Its binding and its record are left for the verbs thread to write,
    /// since every pane waits on the session's lock. The typist's `started` has both on the disk
    /// before anything is typed, and a daemon that stops before then had queued nothing that
    /// outlived it.
    pub(crate) fn bind_for_person(&self, operation: &str, verb: Verb, pane: &str) -> Bound {
        self.bind_person(operation, verb, pane, asked::GIVE_UP_AFTER_MS)
    }

    /// [`Self::bind_for_person`] for a line a person asked to have typed once the pane's agent is
    /// ready, under a name of its own, given up after `give_up_after_ms`.
    pub(crate) fn bind_line_for_person(&self, pane: &str, give_up_after_ms: u64) -> Bound {
        self.bind_person(&fresh_operation(), Verb::Type, pane, give_up_after_ms)
    }

    fn bind_person(&self, operation: &str, verb: Verb, pane: &str, give_up_after_ms: u64) -> Bound {
        let mut state = self.state();
        let Some(state) = state.as_mut() else { return Bound::Unavailable };
        let call = Call {
            caller: Caller::Program { name: PERSON.to_string() },
            operation: operation.to_string(),
            work: Work { verb, target: pane.to_string() },
            acting: HERE.to_string(),
            give_up_after_ms,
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
            Verb::Type => Intent::Type {
                pane: pane.to_string(),
                text: String::new(),
                turn_by: host::TurnBy::Message,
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
        state.keep_asked(&touched, "binding");
        self.queue(Job::Write);
        let arrival =
            Arrival { use_id: use_id.clone(), try_number, deadline_at_ms, asker: HERE.to_string() };
        match state.records.on_try(&arrival, now_ms) {
            Tried::TakeUp => {
                state.keep_record(&use_id, "queued");
                state.underway.insert(use_id.clone(), Underway::Pane(pane.to_string()));
                Bound::Began(use_id)
            }
            Tried::Answer(ending) => {
                let heard = state.bindings.heard(&use_id, try_number, ending.clone(), now_ms);
                state.keep_asked(&heard.touched, "ending");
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
        let (begun, unwritten) = self
            .step(
                |state| {
                    let begun = if then {
                        state.records.then_begun(use_id)
                    } else {
                        state.records.started(use_id)
                    };
                    if begun {
                        state.keep_record(use_id, if then { "then-begun" } else { "started" });
                    }
                    (begun, false)
                },
                |_, (begun, _)| (begun, true),
            )
            .unwrap_or_default();
        if begun && unwritten {
            // Nothing is typed: the step ends here, as one that wrote nothing.
            let step = if then { zeno_verbs::Step::Then } else { zeno_verbs::Step::Line };
            self.queue(Job::Unrecorded { use_id: use_id.clone(), step });
        }
        begun && !unwritten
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

    fn serve(self: &Arc<Self>, shared: &Weak<Shared>, job_receiver: &Receiver<Job>) {
        loop {
            let job = match job_receiver.recv_timeout(self.round.nap(self.until_next_deadline())) {
                Ok(Job::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    if let Some(journals) = self.journals().as_mut() {
                        self.flush(journals);
                    }
                    return;
                }
                Ok(job) => Some(job),
                Err(RecvTimeoutError::Timeout) => None,
            };
            let begun = self.round.begin();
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
            // endings from a failed handoff) before checking deadlines. A freeze ends the drain,
            // since it waits for this thread and jobs can arrive as fast as they are carried out.
            let drained = loop {
                if self.frozen.load(Ordering::SeqCst) {
                    break false;
                }
                match job_receiver.try_recv() {
                    Ok(Job::Stop) => {
                        if let Some(journals) = self.journals().as_mut() {
                            self.flush(journals);
                        }
                        return;
                    }
                    Ok(queued) => self.carry_out(&shared, queued),
                    Err(_) => break true,
                }
            };
            if !drained {
                continue;
            }
            self.pass_time(&shared, now_ms());
            drop(carrying);
            self.round.end(begun);
        }
    }

    fn until_next_deadline(&self) -> Duration {
        let (behind, sync_at) = self
            .journals()
            .as_ref()
            .map_or((false, None), |journals| (journals.is_behind(), journals.sync_at));
        let state = self.state();
        let Some(state) = state.as_ref() else { return IDLE };
        // A deadline already passed is one held for this daemon's own work to end.
        let next = state
            .bindings
            .next_deadline_at_ms()
            .into_iter()
            .chain(state.underway.values().filter_map(Underway::resend_until_ms))
            .min()
            .map_or(IDLE, |at_ms| Duration::from_millis(at_ms.saturating_sub(now_ms()).max(20)));
        let next = if behind { next.min(store::RETRY_AFTER) } else { next };
        sync_at.map_or(next, |at| next.min(at.saturating_duration_since(clock::machine_now())))
    }

    /// Takes back a try that waits for its link. One no copy of which left was never sent.
    fn withdraw(&self, state: &mut State, use_id: &UseId, try_number: u32) {
        if self.outbox.withdraw(use_id, try_number) {
            state.bindings.never_left(use_id, try_number);
        }
    }

    /// Ends lost posts past their resend window and tries past their deadlines.
    fn pass_time(self: &Arc<Self>, shared: &Arc<Shared>, now_ms: u64) {
        let lost_posts: Vec<_> = self
            .state()
            .as_ref()
            .into_iter()
            .flat_map(|state| &state.underway)
            .filter(|(_, underway)| underway.resend_until_ms().is_some_and(|until| now_ms >= until))
            .map(|(use_id, _)| use_id.clone())
            .collect();
        for use_id in lost_posts {
            self.work_ended(shared, &use_id, Ending::unknown(Reason::Interrupted));
        }

        let pass = |state: &mut State| {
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
            state.keep_asked(&due.touched, "ending");
            let over = state.bindings.expire(now_ms);
            state.keep_asked(&over.touched, "forgotten");
            for use_id in state.records.expire(now_ms) {
                state.underway.remove(&use_id);
                state.joined.remove(&use_id);
                state.keep_record(&use_id, "forgotten");
            }
            due.effects
        };
        let effects = self.step(pass, |_, effects| effects).unwrap_or_default();
        self.catch_up();
        self.effects(shared, effects);
    }

    fn carry_out(self: &Arc<Self>, shared: &Arc<Shared>, job: Job) {
        match job {
            Job::Stop | Job::Write => {}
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
                let taken = |state: &mut State| {
                    if state.records.line_taken(&use_id) {
                        state.keep_record(&use_id, "then");
                    }
                };
                self.step(taken, |_, ()| ());
            }
            Job::HomeAnswered { use_id, ending: Ok(ending) } => {
                self.work_ended(shared, &use_id, ending);
            }
            // Its answer never came, and the post may be at its home all the same. The record
            // stays begun, and the next try under the use asks that home again, which answers a
            // post it already has from its log.
            Job::HomeAnswered { use_id, ending: Err(sent) } => {
                if let Some(state) = self.state().as_mut()
                    && let Some(Underway::AtHome { lost, .. }) = state.underway.get_mut(&use_id)
                {
                    *lost = Some(Lost::Sent(sent));
                }
            }
            Job::ProgramPosted { use_id, posted } => self.program_posted(shared, &use_id, *posted),
            Job::AskHomeAgain(use_id) => self.ask_home_again(shared, &use_id),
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
                let effects = self
                    .changed("sent", |state| self.readied(state.bindings.link_returned(&machine)));
                self.effects(shared, effects);
                for use_id in self.posts_lost_to(&machine) {
                    self.ask_home_again(shared, &use_id);
                }
            }
        }
    }

    fn program_posted(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
        use_id: &UseId,
        posted: program::Posted,
    ) {
        if let Some(at) = posted.landed {
            self.keep_landed(use_id, at);
        }
        if let Some(state) = self.state().as_mut() {
            let try_number = state.bindings.get(use_id).map(|binding| binding.try_number);
            if let (Some(reply), Some(try_number)) = (posted.reply, try_number) {
                let replied = Heard::Replied(Replied(Arc::new(reply)));
                state.tell(use_id, try_number, &replied);
            }
            if posted.ending.is_none()
                && let Some(Underway::AtHome { lost, .. }) = state.underway.get_mut(use_id)
            {
                *lost = Some(Lost::ByProgram);
            }
        }
        if let Some(ending) = posted.ending {
            self.work_ended(shared, use_id, ending);
        }
    }

    /// Writes down where a post was made. Done before its record is `done`, for a daemon that stops
    /// between the two.
    fn keep_landed(&self, use_id: &UseId, at: (String, u64)) {
        let landed = |state: &mut State| {
            state.landed.insert(use_id.clone(), at);
            state.keep_asked(std::slice::from_ref(use_id), "landed");
        };
        let _ = self.step(landed, |_, ()| ());
    }

    /// The posts asked for here that `machine` may have, and did not answer.
    fn posts_lost_to(&self, machine: &str) -> Vec<UseId> {
        let state = self.state();
        let Some(state) = state.as_ref() else { return Vec::new() };
        let underway = state.underway.iter().filter(|(_, underway)| match underway {
            Underway::AtHome { lost: Some(Lost::Sent(away)), .. } => away.machine == machine,
            Underway::AtHome { lost: Some(Lost::ByProgram), .. } => true,
            _ => false,
        });
        underway.map(|(use_id, _)| use_id.clone()).collect()
    }

    /// Asks the home of a post whose answer was lost for it again, when the post was asked for
    /// here and its try is still in flight and not cancelled.
    fn ask_home_again(self: &Arc<Self>, shared: &Arc<Shared>, use_id: &UseId) {
        let Some((by, intent)) = self.asked_for(use_id) else { return };
        let lost = match self.state().as_mut() {
            Some(state)
                if state
                    .bindings
                    .get(use_id)
                    .is_some_and(|binding| binding.standing == asked::Standing::Sent) =>
            {
                state.underway.get_mut(use_id).and_then(|underway| underway.ask_again(now_ms()))
            }
            _ => None,
        };
        let Some(lost) = lost else { return };
        if let carry::Carried::Ended(ending) =
            carry::post_again(self, shared, use_id, &by, &intent, &lost)
        {
            self.work_ended(shared, use_id, ending);
        }
    }

    /// Makes a change to the bindings, writes it down, and hands back what to do about it.
    fn changed(
        &self,
        record: &'static str,
        change: impl FnOnce(&mut State) -> Change,
    ) -> Vec<Effect> {
        let made = self.step(
            |state| {
                let change = change(state);
                state.keep_asked(&change.touched, record);
                change
            },
            |state, change| match record {
                _ if change.touched.is_empty() => change,
                // A try or a cancel that is not written down is not sent: a try ends here, and a
                // cancel is not asked for, since its work may already be taken up.
                "sent" => Change {
                    effects: state.give_up_unrecorded(&change.touched),
                    touched: Vec::new(),
                },
                "cancel" => Change::default(),
                _ => change,
            },
        );
        made.map(|change| change.effects).unwrap_or_default()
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
        let effects =
            self.changed("sent", |state| self.readied(state.bindings.send_in_order(use_id)));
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
                        if by.plugin && intent.verb() == Verb::Post {
                            self.log_held_post(&use_id, WAITING_FOR_DAEMON);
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

    /// Readies each try `sent` marked sent for its link, under the lock it was marked under, so
    /// that a caller who takes one back finds it and it ends as one that never left.
    pub(super) fn readied(&self, sent: Change) -> Change {
        for effect in &sent.effects {
            if let Effect::SendTry { acting, use_id, try_number, .. } = effect
                && acting != HERE
            {
                self.outbox.sending(use_id, *try_number);
            }
        }
        sent
    }

    /// Whether a try is still to be sent: its caller may have taken it back since the send was
    /// decided.
    fn still_sends(&self, use_id: &UseId, try_number: u32) -> bool {
        let state = self.state();
        let binding = state.as_ref().and_then(|state| state.bindings.get(use_id));
        binding.is_some_and(|binding| {
            binding.standing == asked::Standing::Sent && binding.try_number == try_number
        })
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
        let mut fields = fields! {
                "caller" => By::of(caller).name,
                "operation" => operation,
                "use" => use_id.0,
                "submission" => submission,
                "intent" => described.get("intent").and_then(host::Json::as_str).unwrap_or_default(),
                "outcome" => ending.outcome.as_str(),
                "reason" => ending.reason.map(Reason::as_str).unwrap_or_default(),
                "guard" => ending.guard.map(GuardWord::as_str).unwrap_or_default(),
                "step" => ending.step.as_str(),
        };
        if let Caller::Plugin { name, .. } = caller {
            fields.insert("plugin".to_string(), name.clone());
        }
        log::info("verb.ended", fields);
        state.tell(use_id, try_number, &Heard::Ended(ending.clone()));
        let queued_on = state
            .intents
            .get(use_id)
            .and_then(queued_on)
            .map(|(pane, verb)| (pane.to_string(), verb));
        drop(guard);
        if let Some(pane) = self.latest.made_by(caller, operation)
            && let Some(shared) = self.shared.get().and_then(Weak::upgrade)
        {
            calling::opened(&shared, &pane, ending);
        }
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
            shared.api.publish(zeno_api::Topic::Panes, None, || {
                zeno_api::event::Event::IntentEnded(ended)
            });
        }
        if let Some(plugin) = PluginIdentity::of_caller(caller) {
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
        let take_up = |state: &mut State| {
            let seen = state.records.get(&arrival.use_id).map(|record| record.try_number);
            let tried = state.records.on_try(arrival, now_ms());
            match &tried {
                Tried::TakeUp => state.keep_record(&arrival.use_id, "queued"),
                // A later try raises the record's number and deadline even when it starts nothing.
                Tried::Underway | Tried::Answer(_) => state.keep_record(&arrival.use_id, "tried"),
                Tried::Nothing => {}
            }
            // A post whose home never answered is asked for again by the next try.
            let again = match (&tried, state.underway.get_mut(&arrival.use_id)) {
                (Tried::Underway, Some(underway)) => underway.ask_again(now_ms()),
                _ => None,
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
                let started = record
                    .is_some_and(|record| record.standing != zeno_verbs::acting::Standing::Queued);
                Admitted::InFlight { started }
            } else {
                Admitted::TakenUp
            };
            (tried, again, in_flight)
        };
        let answered = self.step(take_up, |state, (tried, again, in_flight)| {
            let tried = match tried {
                Tried::TakeUp => {
                    // Not written down, so not carried out: it ends as having done nothing.
                    let _ = state.records.ended(&arrival.use_id, unrecorded());
                    state.keep_record(&arrival.use_id, "ended");
                    Tried::Answer(unrecorded())
                }
                tried => tried,
            };
            (tried, again, in_flight)
        });
        let Some((tried, again, in_flight)) = answered else { return };
        let use_id = &arrival.use_id;
        if let Some(lost) = again {
            let carried = carry::post_again(self, shared, use_id, by, intent, &lost);
            self.carried(shared, arrival, carried);
            return;
        }
        match tried {
            Tried::Underway if arrival.asker != HERE => {
                far::send_admitted(shared, arrival, in_flight);
            }
            Tried::Underway => {
                if let Some(state) = self.state().as_mut() {
                    state.tell(use_id, arrival.try_number, &Heard::Admitted(in_flight));
                }
            }
            Tried::Nothing => {}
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

    fn first_sent_at_ms(&self, use_id: &UseId) -> u64 {
        match self.state().as_ref().and_then(|state| state.underway.get(use_id)) {
            Some(Underway::AtHome { first_sent_at_ms, .. }) => *first_sent_at_ms,
            _ => now_ms(),
        }
    }

    fn carried(self: &Arc<Self>, shared: &Arc<Shared>, arrival: &Arrival, carried: carry::Carried) {
        let underway = match carried {
            carry::Carried::Queued { pane } => Underway::Pane(pane),
            carry::Carried::AtHome => {
                let first_sent_at_ms = self.first_sent_at_ms(&arrival.use_id);
                self.log_held_post(&arrival.use_id, WAITING_FOR_HOME);
                Underway::AtHome { first_sent_at_ms, lost: None }
            }
            carry::Carried::Working => Underway::Working,
            carry::Carried::Calling(running) => Underway::Calling(running),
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
        let start = |state: &mut State| {
            if self.frozen.load(Ordering::SeqCst) {
                return Err(Ending::gave_up(Reason::Restarted));
            }
            if !state.records.started(use_id) {
                return Err(Ending::cancelled());
            }
            state.keep_record(use_id, "started");
            Ok(())
        };
        let begun = self.step(start, |_, begun| begun.and_then(|()| Err(unrecorded())));
        begun.unwrap_or_else(|| Err(Ending::cancelled()))
    }

    /// The work of a record ended: the record is written, and then whoever asked is told.
    fn work_ended(self: &Arc<Self>, shared: &Arc<Shared>, use_id: &UseId, ending: Ending) {
        if let Some(told) = self.end_record(use_id, ending) {
            self.tell_asker(shared, told);
        }
    }

    /// Writes down how the work of a record ended. None when it had ended already.
    fn end_record(&self, use_id: &UseId, ending: Ending) -> Option<Told> {
        let end = |state: &mut State| {
            let told = state.records.ended(use_id, ending);
            if told.is_some() {
                state.keep_record(use_id, "ended");
                state.underway.remove(use_id);
                state.joined.remove(use_id);
            }
            told
        };
        self.step(end, |_, told| told).flatten()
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
    /// has begun is left to end as it really ends. A method is asked to end early.
    fn cancel_here(self: &Arc<Self>, shared: &Arc<Shared>, arrival: &Arrival) {
        let cancel = |state: &mut State| {
            let cancelled = state.records.on_cancel(arrival);
            match cancelled {
                Cancelled::Nothing => {}
                Cancelled::Underway => {
                    state.keep_record(&arrival.use_id, "tried");
                }
                Cancelled::Drop(_) | Cancelled::Answer(_) => {
                    state.keep_record(&arrival.use_id, "ended");
                }
            }
            (cancelled, state.underway.get(&arrival.use_id).cloned())
        };
        let Some((cancelled, underway)) = self.step(cancel, |_, cancelled| cancelled) else {
            return;
        };
        let ending = match cancelled {
            Cancelled::Nothing => return,
            Cancelled::Underway => {
                if let Some(Underway::Calling(running)) = underway {
                    running.cancel();
                }
                return;
            }
            Cancelled::Drop(ending) => {
                if let Some(Underway::Pane(pane)) = underway {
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
        let Some(job_receiver) =
            poison::lock(&self.job_receiver, "daemon.verbs.job_receiver").take()
        else {
            return Vec::new();
        };
        let mut ended = Vec::new();
        while let Ok(job) = job_receiver.try_recv() {
            if let Job::Ended { use_id, ending } = job {
                ended.push((use_id, ending));
            }
        }
        *poison::lock(&self.job_receiver, "daemon.verbs.job_receiver") = Some(job_receiver);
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
    use zeno_harness::until;

    use super::*;
    use crate::session::tests::session;

    #[test]
    fn a_refusal_word_ends_a_verb_with_the_designs_reason_or_the_guard_that_failed() {
        assert_eq!(ending_for("no_pane", None), Ending::refused(Reason::NoPane));
        assert_eq!(
            ending_for("guard", Some(GuardWord::Session)),
            Ending::guard(GuardWord::Session)
        );
        assert_eq!(ending_for("holding_changed", None), Ending::guard(GuardWord::Holding));
        assert_eq!(ending_for("parent_busy", None), Ending::guard(GuardWord::OutOfReach));
        assert_eq!(ending_for("not_at_rest", None), Ending::refused(Reason::Busy));
        assert_eq!(ending_for("unreachable", None), Ending::gave_up(Reason::Unreachable));
        let told = ending_for("already_told", None);
        assert_eq!((told.outcome, told.already), (zeno_verbs::Outcome::Done, true));
    }

    #[test]
    fn a_lost_post_is_asked_for_again_only_while_its_home_surely_remembers_it() {
        let hour_ms = 60 * 60 * 1000;
        let sent_at_ms = 1_000;
        let lost =
            || Underway::AtHome { first_sent_at_ms: sent_at_ms, lost: Some(Lost::ByProgram) };
        assert!(lost().ask_again(sent_at_ms + 46 * hour_ms).is_some());
        assert!(lost().ask_again(sent_at_ms + 47 * hour_ms).is_none());

        let mut answering = Underway::AtHome { first_sent_at_ms: sent_at_ms, lost: None };
        assert!(answering.ask_again(sent_at_ms).is_none());
    }

    #[test]
    fn a_lost_linked_post_ends_at_the_resend_limit_even_with_the_largest_deadline() {
        let (verbs, directory) = serving("lost-post");
        let verbs = Arc::new(verbs);
        let (shared, _events) = session(&directory.join("s.json"));
        let intent = Intent::Post {
            about: None,
            to: Vec::new(),
            group: Some("g@far".into()),
            between: Vec::new(),
            body: "sent to the group's home".into(),
            delivery: None,
            options: Vec::new(),
            recommended: None,
            no_reply: false,
            raised: None,
            program: Some(Box::new(host::ProgramPost { author: "@human".into(), answering: None })),
            guards: host::Guards::default(),
        };
        let call = Call {
            caller: Caller::Program { name: "lookout".into() },
            operation: "lost".into(),
            work: intent.work(),
            acting: HERE.into(),
            give_up_after_ms: u64::MAX,
            fresh: fresh_use(),
        };
        let closes_at_ms = now_ms();
        let (hearing, arrival) = {
            let mut state = verbs.state();
            let state = state.as_mut().unwrap();
            let (calling, use_id) = state.bind(call.clone(), intent.clone(), true, false);
            let use_id = use_id.unwrap();
            let change = state.bindings.send(&use_id);
            let [Effect::SendTry { try_number, deadline_at_ms, .. }] = change.effects.as_slice()
            else {
                panic!("expected a sent try");
            };
            assert_eq!(*deadline_at_ms, u64::MAX);
            let arrival = Arrival {
                use_id,
                try_number: *try_number,
                deadline_at_ms: *deadline_at_ms,
                asker: HERE.into(),
            };
            assert_eq!(state.records.on_try(&arrival, closes_at_ms), Tried::TakeUp);
            assert!(state.records.started(&arrival.use_id));
            state.underway.insert(
                arrival.use_id.clone(),
                Underway::AtHome {
                    first_sent_at_ms: closes_at_ms - ASKED_AGAIN_FOR_MS,
                    lost: Some(Lost::ByProgram),
                },
            );
            (calling.hearing.unwrap(), arrival)
        };

        assert_eq!(verbs.until_next_deadline(), Duration::from_millis(20));
        verbs.pass_time(&shared, closes_at_ms - 1);
        assert_eq!(hearing.try_recv(), Err(mpsc::TryRecvError::Empty));

        verbs.pass_time(&shared, closes_at_ms);
        let ending = Ending::unknown(Reason::Interrupted);
        assert_eq!(hearing.try_recv(), Ok(Heard::Ended(ending.clone())));
        {
            let mut state = verbs.state();
            let state = state.as_mut().unwrap();
            assert!(!state.underway.contains_key(&arrival.use_id));
            assert_eq!(
                state.records.get(&arrival.use_id).unwrap().standing,
                zeno_verbs::acting::Standing::Ended(ending.clone()),
            );
            let retry = Call { give_up_after_ms: 100, ..call };
            let (repeated, new_use) = state.bind(retry, intent, true, false);
            assert!(!repeated.joined);
            assert!(new_use.is_none());
            assert_eq!(repeated.called.ending, Some(ending.again()));
        }
        drop(shared);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_plugin_is_held_to_its_rate_and_to_four_typed_lines_a_minute_for_each_pane() {
        let plugin = PluginId::new("compaction").unwrap();
        let mut rates = Rates::default();
        let now = clock::now();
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

    /// The verbs of a daemon whose files are in a directory of their own, with no thread.
    fn serving(name: &str) -> (Verbs, PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("zeno-verbs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let verbs = Verbs::new(WorkerSender::channel().0, &directory.join("daemon.sock"));
        let (state, journals, _) = State::open(&verbs.directory);
        *verbs.state() = Some(state);
        *verbs.journals() = Some(journals);
        (verbs, directory)
    }

    fn a_local_canvas_try(verbs: &Verbs) -> (Call, Intent, Arrival) {
        let intent = Intent::Workspace {
            change: zeno_lua::workspace::Change::PaneFocus { pane: "canvas".into() },
            guards: host::Guards::default(),
        };
        let call = Call {
            caller: Caller::Plugin { name: "fixture".into(), source: "user".into() },
            operation: "focus".into(),
            work: intent.work(),
            acting: HERE.into(),
            give_up_after_ms: asked::GIVE_UP_AFTER_MS,
            fresh: fresh_use(),
        };
        let (_, use_id) = verbs
            .step(
                |state| state.bind(call.clone(), intent.clone(), false, true),
                |_, _| panic!("binding a local try needs no write"),
            )
            .unwrap();
        let use_id = use_id.unwrap();
        let sent = verbs.changed("sent", |state| state.bindings.send(&use_id));
        let [Effect::SendTry { deadline_at_ms, try_number, .. }] = sent.as_slice() else {
            panic!("expected a local try: {sent:?}");
        };
        let arrival = Arrival {
            use_id,
            try_number: *try_number,
            deadline_at_ms: *deadline_at_ms,
            asker: HERE.into(),
        };
        verbs.step(
            |state| {
                assert_eq!(state.records.on_try(&arrival, now_ms()), Tried::TakeUp);
                state.keep_record(&arrival.use_id, "queued");
            },
            |_, ()| panic!("queueing a local try needs no write"),
        );
        (call, intent, arrival)
    }

    #[test]
    fn a_torn_local_ending_recovers_the_start_without_repeating_the_work() {
        let (verbs, directory) = serving("local-start");
        let asked = verbs.directory.join("asked.log");
        let acting = verbs.directory.join("acting.log");
        assert!(!verbs.directory.exists());
        let (call, intent, arrival) = a_local_canvas_try(&verbs);
        assert!(!asked.exists());
        assert!(verbs.begin(&arrival.use_id).is_ok());
        let started = std::fs::read_to_string(&asked).unwrap();
        assert_eq!(started.lines().count(), 1);
        assert!(!acting.exists());

        let told = verbs.end_record(&arrival.use_id, Ending::done()).unwrap();
        verbs.changed("ending", |state| {
            state.bindings.heard(&told.use_id, told.try_number, told.ending, now_ms())
        });
        let complete = std::fs::read_to_string(&asked).unwrap();
        let terminal = complete.strip_prefix(&started).unwrap();
        assert_eq!(terminal.lines().count(), 1);
        assert!(verbs.freeze(zeno_harness::PATIENCE));
        let (mut state, _, told) = State::open(&verbs.directory);
        assert!(told.is_empty());
        let (cached, began) = state.bind(call.clone(), intent.clone(), false, true);
        assert!(began.is_none());
        assert!(cached.called.ending.unwrap().already);

        std::fs::write(&asked, format!("{started}{}", terminal.trim_end())).unwrap();
        let (mut state, _, told) = State::open(&verbs.directory);
        let [interrupted] = told.as_slice() else {
            panic!("expected an interrupted try: {told:?}")
        };
        let ending = Ending::unknown(Reason::Interrupted);
        assert_eq!(interrupted.ending, ending);
        state.bindings.heard(&arrival.use_id, arrival.try_number, ending.clone(), now_ms());
        let (cached, began) = state.bind(call, intent, false, true);
        assert!(began.is_none());
        assert_eq!(cached.called.ending, Some(ending));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_local_try_waiting_to_start_is_saved_as_queued_at_handoff() {
        let (verbs, directory) = serving("local-handoff");
        let (_, _, arrival) = a_local_canvas_try(&verbs);
        assert!(verbs.freeze(zeno_harness::PATIENCE));
        let ending = Ending::gave_up(Reason::Restarted);
        assert_eq!(verbs.begin(&arrival.use_id), Err(ending.clone()));
        let (_, _, told) = State::open(&verbs.directory);
        let [stopped] = told.as_slice() else { panic!("expected a queued try: {told:?}") };
        assert_eq!(stopped.use_id, arrival.use_id);
        assert_eq!(stopped.ending, ending);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_running_daemons_journal_is_rewritten_to_what_it_keeps_once_it_has_grown() {
        let (verbs, directory) = serving("grown");
        verbs.journals().as_mut().unwrap().asked.rewrite_from(4096);
        let caller = Caller::Program { name: "dashboard".to_string() };
        let bind = |operation: &str| {
            let intent = Intent::Compact {
                pane: "p1".to_string(),
                focus: None,
                then: None,
                guards: host::Guards::default(),
            };
            let call = Call {
                caller: caller.clone(),
                operation: operation.to_string(),
                work: intent.work(),
                acting: HERE.to_string(),
                give_up_after_ms: asked::GIVE_UP_AFTER_MS,
                fresh: fresh_use(),
            };
            verbs
                .step(|state| state.bind(call, intent, false, false), |_, _| panic!())
                .unwrap()
                .1
                .unwrap()
        };
        let live = bind("kept");
        let mut largest = 0;
        for n in 0..300 {
            let use_id = bind(&format!("op-{n}"));
            verbs.changed("ending", |state| {
                state.bindings.ended_here(&use_id, unrecorded(), now_ms())
            });
            verbs.changed("forgotten", |state| {
                state.bindings.forget(&caller, &format!("op-{n}"), now_ms())
            });
            verbs.catch_up();
            largest = largest.max(verbs.journals().as_ref().unwrap().asked.bytes());
        }
        assert!(largest < 2 * 4096, "the journal grew to {largest} bytes");

        let (state, _, _) = State::open(&verbs.directory);
        let kept: Vec<&UseId> = state.bindings.iter().map(|binding| &binding.use_id).collect();
        assert_eq!(kept, vec![&live]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_freeze_leaves_what_is_queued_behind_the_verb_being_carried_out() {
        let (verbs, directory) = serving("frozen");
        let verbs = Arc::new(verbs);
        let (shared, _events) = session(&directory.join("daemon.state.json"));
        let [first, second, third] =
            ["first", "second", "third"].map(|name| UseId(name.to_string()));
        let (first_told, third_told) = {
            let mut state = verbs.state();
            let state = state.as_mut().unwrap();
            state.underway.insert(second.clone(), Underway::Pane("p1".to_string()));
            (hearing(state, &first, 1), hearing(state, &third, 1))
        };
        let admitted =
            |use_id| Job::Admitted { use_id, try_number: 1, admitted: Admitted::TakenUp };
        let told = Ok(Heard::Admitted(Admitted::TakenUp));
        verbs.queue(admitted(first));
        verbs.queue(Job::Unrecorded { use_id: second, step: zeno_verbs::Step::Line });
        verbs.queue(admitted(third));

        // The second job needs the session, so the third waits behind it until this lets go.
        let locked = shared.lock();
        let job_receiver = poison::lock(&verbs.job_receiver, "test").take().unwrap();
        let thread = std::thread::spawn({
            let (verbs, shared) = (Arc::clone(&verbs), Arc::downgrade(&shared));
            move || verbs.serve(&shared, &job_receiver)
        });
        assert_eq!(first_told.recv_timeout(zeno_harness::PATIENCE), told);
        let freezing = std::thread::spawn({
            let verbs = Arc::clone(&verbs);
            move || verbs.freeze(zeno_harness::PATIENCE)
        });
        until("the freeze to begin", || verbs.frozen.load(Ordering::SeqCst), ());
        drop(locked);
        assert!(freezing.join().unwrap());
        assert_eq!(
            third_told.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "carried out once frozen"
        );

        verbs.thaw();
        assert_eq!(third_told.recv_timeout(zeno_harness::PATIENCE), told);
        verbs.stop();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_pane_is_not_opening_once_the_call_that_makes_it_is_forgotten() {
        let (_, directory) = serving("opening");
        let (shared, _events) = session(&directory.join("daemon.state.json"));
        let verbs = shared.plugins.verbs();
        verbs.shared.set(Arc::downgrade(&shared)).unwrap();
        let (state, journals, _) = State::open(&verbs.directory);
        *verbs.state() = Some(state);
        *verbs.journals() = Some(journals);
        let plugin = PluginIdentity::named(PluginId::new("files").unwrap());
        let new = Intent::New {
            pane: Some("viewer".into()),
            typed: host::NewPaneType::default(),
            show_in_sidebar: None,
            machine: None,
            run: None,
            directory: None,
            env: std::collections::BTreeMap::new(),
            name: None,
            helper_of: None,
            hidden: false,
            quiet: None,
            placement: None,
            guards: host::Guards::default(),
        };
        assert_eq!(verbs.call(&plugin, "open_pane viewer", new).ending, None);
        assert!(verbs.is_opening("viewer"));

        verbs.forget(&plugin, "open_pane viewer");
        let jobs = poison::lock(&verbs.job_receiver, "test").take().unwrap();
        for job in jobs.try_iter() {
            if let Job::Effects(effects) = job {
                verbs.effects(&shared, effects);
            }
        }
        assert!(!verbs.is_opening("viewer"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A person's request is bound under the session's lock, so it waits for no journal, and is
    /// on the disk before anything is typed for it.
    #[test]
    fn a_persons_request_is_bound_while_a_journal_is_written_and_kept_before_it_is_typed() {
        let (verbs, directory) = serving("person");
        let writing = verbs.journals();
        let Bound::Began(use_id) = verbs.bind_for_person("tidy", Verb::Compact, "p1") else {
            panic!("the request began nothing");
        };
        assert_eq!(verbs.cancel_for_person("other"), PersonCancel::NothingQueued);
        drop(writing);

        assert!(verbs.started(&use_id, false));
        let (state, _, _) = State::open(&verbs.directory);
        assert!(state.bindings.get(&use_id).is_some() && state.records.get(&use_id).is_some());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A person's request waiting to be written goes with the next step's line, and its record
    /// failing to be written does not undo a step that keeps none.
    #[test]
    fn a_cancel_is_sent_though_another_requests_record_could_not_be_written() {
        let (verbs, directory) = serving("apart");
        let intent = Intent::Compact {
            pane: "p1".into(),
            focus: None,
            then: None,
            guards: host::Guards::default(),
        };
        let call = Call {
            caller: Caller::Program { name: "dashboard".into() },
            operation: "tidy".into(),
            work: intent.work(),
            acting: HERE.to_string(),
            give_up_after_ms: asked::GIVE_UP_AFTER_MS,
            fresh: fresh_use(),
        };
        let bound = verbs.step(|state| state.bind(call, intent, false, false), |_, bound| bound);
        let use_id = bound.unwrap().1.unwrap();
        assert_eq!(verbs.changed("sent", |state| state.bindings.send(&use_id)).len(), 1);

        let acting = verbs.directory.join("acting.log");
        std::fs::create_dir(&acting).unwrap();
        verbs.bind_for_person("other", Verb::Compact, "p2");
        let cancel = |state: &mut State| state.bindings.cancel_try(&use_id, 1, now_ms());
        let effects = verbs.changed("cancel", cancel);
        assert!(matches!(effects[..], [Effect::SendCancel { .. }]), "{effects:?}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A line that could not be written with a step's is in the files by the time the next is.
    #[test]
    fn a_request_whose_lines_could_not_be_written_is_written_whole_with_the_next() {
        let (verbs, directory) = serving("behind");
        std::fs::write(&verbs.directory, "").unwrap();
        let Bound::Began(lost) = verbs.bind_for_person("lost", Verb::Compact, "p1") else {
            panic!("the request began nothing");
        };
        verbs.catch_up();
        assert!(!verbs.started(&lost, false), "nothing is typed for what is not on the disk");
        std::fs::remove_file(&verbs.directory).unwrap();

        let Bound::Began(next) = verbs.bind_for_person("next", Verb::Compact, "p2") else {
            panic!("the request began nothing");
        };
        assert!(verbs.started(&next, false));
        let (state, _, _) = State::open(&verbs.directory);
        assert!(state.bindings.get(&lost).is_some() && state.bindings.get(&next).is_some());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn two_use_ids_differ() {
        assert_ne!(fresh_use(), fresh_use());
        assert_eq!(fresh_use().0.len(), 32);
    }

    #[test]
    fn repeating_an_in_flight_call_attaches_a_waiter_for_its_ending() {
        let dir = std::env::temp_dir().join(format!("zeno-verbs-repeat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = WorkerSender::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, journals, _) = State::open(&verbs.directory);
        *verbs.journals() = Some(journals);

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
        let first = state.bind(call1, intent1, true, false).0;
        let rx1 = first.hearing.expect("first call waits");

        let (call2, intent2) = make_call();
        let second = state.bind(call2, intent2, true, false).0;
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
        assert!(state.bind(c1, i1, true, false).0.hearing.is_some());
        let (c2, i2) = compact();
        assert!(state.bind(c2, i2, true, false).0.hearing.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deferred_tell_for_try_one_does_not_answer_try_two_s_waiter() {
        let dir = std::env::temp_dir().join(format!("zeno-verbs-tell-try-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = WorkerSender::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, journals, _) = State::open(&verbs.directory);
        *verbs.journals() = Some(journals);

        let make_call = || {
            let intent = Intent::Close {
                pane: "p1".into(),
                with_parent: false,
                after_turn: false,
                by_own: None,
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
        let rx1 = state.bind(call1, intent1, true, false).0.hearing.unwrap();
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
        let rx2 = state.bind(call2, intent2, true, false).0.hearing.unwrap();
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
        let dir = std::env::temp_dir().join(format!("zeno-verbs-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = WorkerSender::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, journals, _) = State::open(&verbs.directory);
        *verbs.journals() = Some(journals);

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
            Some(&zeno_verbs::acting::Standing::Ended(Ending::done()))
        );
        // The binding itself now holds the ending, so a late heard does nothing.
        let mut guard = verbs.state();
        let state = guard.as_mut().unwrap();
        assert_eq!(state.bindings.get(&use_id).unwrap().ending(), Some(&Ending::done()));
        assert!(state.bindings.heard(&use_id, try_number, Ending::done(), now).effects.is_empty());
        drop(guard);
        let job_receiver = poison::lock(&verbs.job_receiver, "test").take().unwrap();
        assert!(matches!(job_receiver.try_recv(), Ok(Job::Effects(effects)) if effects.len() == 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The caller was told `unknown` at the deadline, and reads what became of the post from the
    /// record (`docs/contracts.md`, section 6.1).
    #[test]
    fn a_lost_post_found_after_its_deadline_reads_unknown_with_a_done_record() {
        let dir = std::env::temp_dir().join(format!("zeno-verbs-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = WorkerSender::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, journals, _) = State::open(&verbs.directory);
        *verbs.journals() = Some(journals);
        let call = Call {
            caller: Caller::Program { name: "lookout".into() },
            operation: "op-1".into(),
            work: Work { verb: Verb::Post, target: "g".into() },
            acting: HERE.to_string(),
            give_up_after_ms: 100,
            fresh: fresh_use(),
        };
        let now = now_ms();
        let (asked::Called::Began { use_id, try_number, deadline_at_ms, .. }, _) =
            state.bindings.call(call.clone(), now)
        else {
            panic!("expected Began");
        };
        state.bindings.send(&use_id);
        let arrival =
            Arrival { use_id: use_id.clone(), try_number, deadline_at_ms, asker: HERE.to_string() };
        assert_eq!(state.records.on_try(&arrival, now), Tried::TakeUp);
        assert!(state.records.started(&use_id));
        let lost = Underway::AtHome { first_sent_at_ms: now, lost: Some(Lost::ByProgram) };
        state.underway.insert(use_id.clone(), lost);
        state.bindings.deadlines(deadline_at_ms);
        *verbs.state() = Some(state);

        verbs.lost_post_found(&use_id, ("g@far".to_string(), 4));
        let read = verbs.read_for_program("lookout", "op-1").expect("binding exists");
        assert_eq!(read.ending, Some(Ending::unknown(Reason::NoAnswer)));
        let done = zeno_verbs::acting::Standing::Ended(Ending::done());
        assert_eq!(read.record.map(|record| record.standing), Some(done));
        assert_eq!(verbs.landed("lookout", "op-1"), Some(("g@far".to_string(), 4)));

        let mut state = verbs.state();
        let state = state.as_mut().unwrap();
        state.bindings.call(call, now);
        let again = Arrival { try_number: try_number + 1, ..arrival };
        assert_eq!(state.records.on_try(&again, now), Tried::Answer(Ending::done().again()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_cancel_pinned_to_try_one_cannot_withdraw_try_two() {
        let dir = std::env::temp_dir().join(format!("zeno-verbs-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (worker_tx, _worker_rx) = WorkerSender::channel();
        let verbs = Verbs::new(worker_tx, &dir.join("daemon.sock"));
        let (mut state, journals, _) = State::open(&verbs.directory);
        *verbs.journals() = Some(journals);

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
        let job_receiver = poison::lock(&verbs.job_receiver, "test").take().unwrap();
        let Ok(Job::CancelTry { use_id: cancel_use, try_number: 1 }) = job_receiver.try_recv()
        else {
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
            zeno_verbs::acting::Standing::Queued
        );
        assert_eq!(state.records.get(&use_id).unwrap().try_number, 2);
        assert_eq!(state.bindings.get(&use_id).unwrap().try_number, 2);
        assert!(state.bindings.get(&use_id).unwrap().in_flight());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
