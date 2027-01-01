//! The work of a pane's type that may wait: its loads, its tasks and its methods
//! (`docs/pane-types.md`, section 4.3).
//!
//! Each runs in a Lua thread of its own. What it does from one wait to the next is one handler,
//! kept or undone by itself, and the pane's other handlers run while it waits.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Duration;

use mlua::thread::ThreadStatus;
use mlua::{Function, Lua, MultiValue, Thread, Value};
use zeno_core::file_ref::FileRef;
use zeno_rows::Ticket;

use crate::convert::{lua_to_json, map_to_lua};
use crate::crew::Lane;
use crate::declaration::check_message;
use crate::host::{
    ExecId, ExecResult, FileAnswer, FileCall, FilesCopied, IoFailure, Json, Observation, ProcessId,
};
use crate::instance::{Fault, Handler, Instance, Task};
use crate::operations::Operation;
use crate::pane_code::{Answer, Call, CallEnd, Update};
use crate::pane_run::Doing;
use crate::plugin::{self, Shared, Suspending};
use crate::plugin_io;
use crate::prompt::MOST_WAITING;

/// How many loads and tasks a pane may have at once, waiting ones included.
pub(crate) const MOST_JOBS: usize = 100;

/// How long a file call takes before the pane says what it waits for.
const TELLS_OF_A_WAIT_AFTER: Duration = Duration::from_secs(5);

const ENDED_WITH_ITS_CODE: &str = "the pane's code was stopped or started again";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JobKind {
    Load(String),
    Task(String),
    /// A method, by the id of the call.
    Call(u64),
}

impl JobKind {
    fn is_named(&self, wanted: &str) -> bool {
        matches!(self, JobKind::Load(name) | JobKind::Task(name) if name == wanted)
    }
}

/// What a handler wants of the pane's loads and tasks.
pub(crate) enum JobChange {
    Load(String, Function),
    Task(String, Function),
    Cancel(String),
}

/// What a job is resumed by.
pub(crate) enum Wait {
    Exec(ExecId),
    Spawn(ProcessId),
    /// Anything else, by the number that [`Task::Answered`] gives.
    Answer(u64),
}

/// An answer that a job waits for.
pub(crate) struct Answered {
    pub(crate) wait: u64,
    pub(crate) values: GivesValues,
    /// Why it is not known whether what was asked for has happened.
    pub(crate) unknown: Option<String>,
}

pub(crate) type GivesValues = Box<dyn FnOnce(&Lua) -> mlua::Result<MultiValue> + Send>;

/// A verb whose ending a job waits for.
pub(crate) struct AwaitedVerb {
    pub(crate) wait: u64,
    pub(crate) operation: String,
    pub(crate) submission: u64,
}

/// What a pane's jobs wait for that is not a program, and what the pane has been told of its calls.
#[derive(Default)]
pub(crate) struct Waits {
    verbs: Vec<AwaitedVerb>,
    /// File calls are made one at a time.
    files: VecDeque<FileInLine>,
    file: Option<FileUnderWay>,
    /// What ends each copy under way when it is dropped, once the copy has begun.
    copies: BTreeMap<u64, Option<Box<dyn Any + Send>>>,
    /// Reads of a list's items, each with what stops it when it is dropped.
    pages: Vec<(u64, Ticket)>,
    /// Calls that were canceled and whose turn has not come yet.
    pub(crate) canceled: BTreeSet<u64>,
    /// Whether the pane says which file it waits for.
    tells_of_a_wait: bool,
}

struct FileInLine {
    wait: u64,
    /// The call whose method asked for it.
    asked_by: Option<u64>,
    call: FileCall,
}

struct FileUnderWay {
    wait: u64,
    writes: bool,
    /// False once whoever asked was canceled.
    is_wanted: bool,
    /// What the pane says when this takes long.
    waits_to: String,
    began_at: Duration,
    /// Cancels the call when it is dropped.
    ticket: Option<Box<dyn Any + Send>>,
}

impl Waits {
    pub(crate) fn add_verb(&mut self, verb: AwaitedVerb) {
        self.verbs.push(verb);
    }

    pub(crate) fn add_file_call(&mut self, wait: u64, asked_by: Option<u64>, call: FileCall) {
        self.files.push_back(FileInLine { wait, asked_by, call });
    }

    pub(crate) fn add_page(&mut self, wait: u64, ticket: Ticket) {
        self.pages.push((wait, ticket));
    }

    fn take_verb(&mut self, operation: &str, submission: u64) -> Option<u64> {
        let at = self
            .verbs
            .iter()
            .position(|verb| verb.operation == operation && verb.submission == submission)?;
        Some(self.verbs.remove(at).wait)
    }

    fn next_file_call(&mut self, now: Duration) -> Option<(u64, FileCall)> {
        if self.file.is_some() {
            return None;
        }
        let canceled = &self.canceled;
        self.files.retain(|each| each.asked_by.is_none_or(|id| !canceled.contains(&id)));
        let FileInLine { wait, call, .. } = self.files.pop_front()?;
        let does = match call {
            FileCall::Read { .. } => "read",
            FileCall::Write { .. } => "write",
            FileCall::Stat { .. } => "look at",
        };
        self.file = Some(FileUnderWay {
            wait,
            writes: matches!(call, FileCall::Write { .. }),
            is_wanted: true,
            waits_to: format!("Still waiting to {does} {}.", call.file().path),
            began_at: now,
            ticket: None,
        });
        Some((wait, call))
    }

    /// The file call that somebody waits for, for itself or for its turn.
    fn waited_for(&self) -> Option<&FileUnderWay> {
        self.file.as_ref().filter(|under_way| under_way.is_wanted || !self.files.is_empty())
    }

    /// When the pane is to say what it waits for, unless it does.
    pub(crate) fn tells_at(&self) -> Option<Duration> {
        let waited_for = self.waited_for().filter(|_| !self.tells_of_a_wait)?;
        Some(waited_for.began_at + TELLS_OF_A_WAIT_AFTER)
    }

    /// What the pane is to say that it waits for now, if that has changed. Empty for nothing.
    fn news_of_a_wait(&mut self, now: Duration) -> Option<String> {
        let late = self.waited_for().filter(|file| now >= file.began_at + TELLS_OF_A_WAIT_AFTER);
        let waits_to = late.map(|file| file.waits_to.clone());
        let told = std::mem::replace(&mut self.tells_of_a_wait, waits_to.is_some());
        (told != waits_to.is_some()).then(|| waits_to.unwrap_or_default())
    }

    /// Forgets that anybody waits for `wait`. What is returned cancels its file call when it is
    /// dropped.
    fn forget(&mut self, wait: u64) -> Option<Box<dyn Any + Send>> {
        self.verbs.retain(|verb| verb.wait != wait);
        self.files.retain(|each| each.wait != wait);
        self.copies.remove(&wait);
        self.pages.retain(|(of, _)| *of != wait);
        // It keeps its turn until the disk has answered: no thread that waits for a disk can be
        // ended, so each call that took its place could hold one more.
        let under_way = self.file.as_mut().filter(|under_way| under_way.wait == wait)?;
        under_way.is_wanted = false;
        // A write goes on without whoever asked for it.
        if under_way.writes { None } else { under_way.ticket.take() }
    }

    fn answered(&mut self, wait: u64) {
        self.pages.retain(|(of, _)| *of != wait);
        self.file.take_if(|under_way| under_way.wait == wait);
        self.copies.remove(&wait);
    }
}

struct Job {
    kind: JobKind,
    handler: Handler,
    body: Body,
    /// Whether its turn has come: a task waits for the one of its name before it.
    begun: bool,
    wait: Option<Wait>,
    waited: bool,
    /// The last program or write that may or may not have done its work.
    unknown: Option<String>,
    /// Whether the person who pressed a key is there to be asked.
    may_ask: bool,
    call: Option<Arc<Call>>,
    cpu: Duration,
}

enum Body {
    Function(Function),
    Thread(Thread),
}

#[derive(Default)]
pub(crate) struct Jobs {
    held: BTreeMap<u64, Job>,
    last: u64,
    /// The job whose stretch runs now, and whether that stretch replaced or canceled it.
    stepping: Option<(JobKind, bool)>,
}

impl Jobs {
    /// The number of a new job. They begin and are resumed in this order.
    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn waiting(&self) -> usize {
        self.held.values().filter(|job| job.wait.is_some()).count()
    }

    fn waits_on(&self, wanted: impl Fn(&Wait) -> bool) -> Option<u64> {
        let found = self.held.iter().find(|(_, job)| job.wait.as_ref().is_some_and(&wanted));
        found.map(|(id, _)| *id)
    }

    fn names(&self) -> Vec<String> {
        let names = self.held.values().filter_map(|job| match &job.kind {
            JobKind::Load(name) | JobKind::Task(name) => Some(name.clone()),
            JobKind::Call(_) => None,
        });
        names.collect()
    }

    fn named(&self, name: &str) -> Vec<u64> {
        let named = self.held.iter().filter(|(_, job)| job.kind.is_named(name));
        named.map(|(id, _)| *id).collect()
    }
}

/// One stretch of a job, as the transaction that runs it needs it.
pub(crate) struct Stretch {
    pub(crate) suspending: Option<Suspending>,
    thread: Thread,
    cpu: Duration,
    call: Option<u64>,
    /// What it waits for, when it has not ended.
    left: Option<Wait>,
    answer: Option<Answer>,
}

impl Stretch {
    pub(crate) fn waits(&self) -> bool {
        self.left.is_some()
    }

    /// The call whose method runs, when it is about to wait.
    pub(crate) fn waiting_call(&self) -> Option<u64> {
        self.call.filter(|_| self.waits())
    }

    pub(crate) fn take_answer(&mut self) -> Option<Answer> {
        self.answer.take()
    }

    /// Takes how the stretch left its thread, once it has run for `cpu`.
    pub(crate) fn ran(
        &mut self,
        left: Option<Suspending>,
        values: &MultiValue,
        cpu: Duration,
        most_cpu: Duration,
    ) -> Result<(), String> {
        self.cpu += cpu;
        if self.cpu > most_cpu {
            return Err(format!(
                "it used more than {} ms of CPU across its waits",
                most_cpu.as_millis()
            ));
        }
        if matches!(self.thread.status(), ThreadStatus::Resumable) {
            self.left = left.and_then(|left| {
                let exec = left.exec.map(Wait::Exec);
                exec.or(left.spawn.map(Wait::Spawn)).or(left.answer.map(Wait::Answer))
            });
            if self.left.is_none() {
                return Err("it yielded outside a coroutine of its own".to_string());
            }
            return Ok(());
        }
        if let Some(id) = self.call {
            let value = match values.front() {
                None => Json::Null,
                Some(value) => lua_to_json(value).map_err(|held| {
                    format!("a method returns plain data, and this holds {held}")
                })?,
            };
            check_message("the method's result", &value)?;
            self.answer = Some(Answer { id, end: CallEnd::Done(value) });
        }
        Ok(())
    }
}

/// Answers a file call once, if only when it is dropped: the next one waits for its turn to end.
struct FileAnswerer {
    // The call is held by the state it answers, so it may not hold the state.
    asked_by: Weak<Shared>,
    wait: u64,
    writes: bool,
    is_answered: bool,
}

impl FileAnswerer {
    fn answer(&mut self, answer: Result<FileAnswer, IoFailure>) {
        self.is_answered = true;
        let failure = answer.as_ref().err().filter(|_| self.writes);
        let unknown = failure.and_then(unknown_failure);
        let values: GivesValues = Box::new(move |lua| plugin_io::file_answer(lua, answer));
        if let Some(asked_by) = self.asked_by.upgrade() {
            asked_by.answered(Answered { wait: self.wait, values, unknown });
        }
    }
}

impl Drop for FileAnswerer {
    fn drop(&mut self) {
        if !self.is_answered {
            self.answer(Err(IoFailure::new("cancelled").worded()));
        }
    }
}

impl Shared {
    /// The number of a new wait of the job that runs, for a call that Zeno answers later. Refused
    /// where nothing may wait.
    pub(crate) fn begin_wait(&self, lua: &Lua, what: &str) -> mlua::Result<u64> {
        let mut state = self.state();
        let outside = format!(
            "{what} waits, so call it in a load, a task or a method: \
             `view:load(name, function() ... end)`"
        );
        if let Some(why) = Suspending::refuses_await(state.suspending.as_ref(), lua, &outside) {
            return Err(mlua::Error::runtime(why));
        }
        let wait = self.env.next_wait();
        if let Some(suspending) = &mut state.suspending {
            suspending.answer = Some(wait);
        }
        Ok(wait)
    }

    /// Answers the job of this pane that waits for `wait`.
    pub(crate) fn answer_wait(&self, wait: u64, values: GivesValues) {
        self.answered(Answered { wait, values, unknown: None });
    }

    fn answered(&self, answered: Answered) {
        self.env.post(self.state_id(), Lane::Call, Task::Answered(answered));
    }

    /// Makes the pane's next file call, when none is under way.
    pub(crate) fn make_file_call(self: &Arc<Shared>) {
        let Some(pane) = self.pane() else { return };
        let next = pane.waits().next_file_call(self.env.clock.monotonic());
        if let Some((wait, call)) = next {
            let writes = matches!(call, FileCall::Write { .. });
            let asked_by = Arc::downgrade(self);
            let mut answerer = FileAnswerer { asked_by, wait, writes, is_answered: false };
            let done = Box::new(move |answer| answerer.answer(answer));
            let ticket = self.env.host().on_file(self.identity(), self.state_id(), call, done);
            if let Some(under_way) = &mut pane.waits().file
                && under_way.wait == wait
            {
                under_way.ticket = Some(ticket);
            }
        }
        self.tell_of_a_wait();
    }

    /// Has the pane say which file it waits for once that takes long, and no longer than it does.
    pub(crate) fn tell_of_a_wait(&self) {
        let Some(pane) = self.pane() else { return };
        let news = pane.waits().news_of_a_wait(self.env.clock.monotonic());
        if news.is_some() {
            pane.sink.update(Update { waits_for: news, ..Update::default() });
        }
    }
}

impl Shared {
    /// Begins a copy that the job with `wait` waits for, unless the call that asked was canceled.
    pub(crate) fn make_copy(
        self: &Arc<Shared>,
        wait: u64,
        asked_by: Option<u64>,
        files: Vec<FileRef>,
        directory: FileRef,
    ) {
        let Some(pane) = self.pane() else { return };
        {
            let mut waits = pane.waits();
            if asked_by.is_some_and(|id| waits.canceled.contains(&id)) {
                return;
            }
            waits.copies.insert(wait, None);
        }
        // The copy is held by the state it answers, so it may not hold the state.
        let this = Arc::downgrade(self);
        let done = Box::new(move |copied: FilesCopied| {
            let unknown = copied.failure.as_ref().and_then(unknown_failure);
            let values: GivesValues = Box::new(move |lua| plugin_io::copy_answer(lua, copied));
            if let Some(this) = this.upgrade() {
                this.answered(Answered { wait, values, unknown });
            }
        });
        let ticket =
            self.env.host().copy_files(self.identity(), self.state_id(), files, directory, done);
        if let Some(under_way) = pane.waits().copies.get_mut(&wait) {
            *under_way = Some(ticket);
        }
    }
}

pub(crate) const CANCELED: &str =
    "it was canceled before it ended, and part of it may have happened";

/// What a program that ended this way leaves unknown, if anything.
fn unknown_after(result: &ExecResult) -> Option<String> {
    if result.timed_out {
        return Some("a program ran out of time, and part of its work may be done".to_string());
    }
    unknown_failure(result.failure.as_ref()?)
}

fn unknown_failure(failure: &IoFailure) -> Option<String> {
    matches!(failure.reason, "unknown" | "timeout" | "restarted" | "handoff")
        .then(|| failure.error.clone().unwrap_or_else(|| failure.reason.to_string()))
}

impl Instance {
    /// Begins and drops loads and tasks as a handler that was kept wants it.
    pub(crate) fn change_jobs(&mut self, changes: Vec<JobChange>, may_ask: bool) {
        for change in changes {
            match change {
                JobChange::Cancel(name) => self.drop_named(&name),
                JobChange::Load(name, function) => {
                    self.drop_named(&name);
                    let handler = Handler::of_pane(format!("load {name}"), Some(&function));
                    self.add_job(JobKind::Load(name), handler, function, may_ask);
                }
                JobChange::Task(name, function) => {
                    let handler = Handler::of_pane(format!("task {name}"), Some(&function));
                    self.add_job(JobKind::Task(name), handler, function, may_ask);
                }
            }
        }
        self.count_jobs();
    }

    fn add_job(&mut self, kind: JobKind, handler: Handler, function: Function, may_ask: bool) {
        let Some(run) = &mut self.pane else { return };
        let (JobKind::Load(name) | JobKind::Task(name)) = &kind else { return };
        let name = name.clone();
        let number = run.jobs.number();
        run.jobs.held.insert(
            number,
            Job {
                kind,
                handler,
                body: Body::Function(function),
                begun: false,
                wait: None,
                waited: false,
                unknown: None,
                may_ask,
                call: None,
                cpu: Duration::ZERO,
            },
        );
        self.begin_next(&name);
    }

    /// Has the first job named `name` begin, unless one of that name has begun already.
    fn begin_next(&mut self, name: &str) {
        let Some(run) = &mut self.pane else { return };
        let runs = matches!(&run.jobs.stepping, Some((kind, false)) if kind.is_named(name));
        let Some(first) = run.jobs.named(name).first().copied() else { return };
        let Some(job) = run.jobs.held.get_mut(&first).filter(|job| !job.begun && !runs) else {
            return;
        };
        job.begun = true;
        self.env.post(self.shared.state_id(), Lane::Call, Task::BeginJob(first));
    }

    fn drop_named(&mut self, name: &str) {
        let Some(run) = &mut self.pane else { return };
        if let Some((_, dropped)) =
            run.jobs.stepping.as_mut().filter(|(kind, _)| kind.is_named(name))
        {
            *dropped = true;
        }
        let dropped: Vec<_> =
            run.jobs.named(name).into_iter().filter_map(|id| run.jobs.held.remove(&id)).collect();
        for job in dropped {
            self.stop_waiting(job.wait.as_ref());
        }
    }

    /// Ends what a job waited for, which nobody will hear of.
    fn stop_waiting(&self, wait: Option<&Wait>) {
        match wait {
            Some(Wait::Exec(id)) => self.shared.cancel_exec(*id),
            Some(Wait::Spawn(id)) => self.shared.stop_spawn(*id, "cancelled"),
            Some(Wait::Answer(wait)) => {
                drop(self.shared.pane().and_then(|pane| pane.waits().forget(*wait)));
                self.env.host().withdraw_question(*wait);
                self.shared.make_file_call();
            }
            None => {}
        }
    }

    /// Tells the pane's functions which jobs there are, which they check before adding one.
    fn count_jobs(&self) {
        if let Some(run) = &self.pane {
            run.shared.set_job_names(run.jobs.names());
        }
    }

    pub(crate) fn begin_job(&mut self, id: u64) {
        let job = self.pane.as_mut().and_then(|run| run.jobs.held.remove(&id));
        if let Some(job) = job {
            self.step_job(id, job, Ok(MultiValue::new()));
        }
    }

    /// Runs a method, whose arguments have been checked.
    pub(crate) fn pane_call(&mut self, id: u64, call: Call) {
        let Some(run) = &mut self.pane else { return };
        let refused = |why: String| Answer { id, end: CallEnd::Refused(why) };
        if run.shared.waits().canceled.remove(&id) {
            let answer = refused("it was canceled before it began".to_string());
            return self.answer_call(answer);
        }
        let Some(function) = run.functions.methods.get(&call.method).cloned() else {
            let answer = refused(format!("the type has no method `{}` now", call.method));
            return self.answer_call(answer);
        };
        let handler = Handler::of_pane(format!("method {}", call.method), Some(&function));
        let given = map_to_lua(&self.lua, &call.args).map(|args| {
            MultiValue::from_iter([Value::Table(run.view.clone()), Value::Table(args)])
        });
        let job = Job {
            kind: JobKind::Call(id),
            handler,
            body: Body::Function(function),
            begun: true,
            wait: None,
            waited: false,
            unknown: None,
            may_ask: false,
            call: Some(Arc::new(call)),
            cpu: Duration::ZERO,
        };
        let number = run.jobs.number();
        self.step_job(number, job, given);
    }

    /// Ends a method that somebody canceled. One that has not begun is refused where it begins.
    pub(crate) fn cancel_call(&mut self, id: u64) {
        let Some(run) = &mut self.pane else { return };
        run.shared.waits().canceled.remove(&id);
        let held = run.jobs.held.iter().find(|(_, job)| job.kind == JobKind::Call(id));
        let Some(job) = held.map(|(at, _)| *at).and_then(|at| run.jobs.held.remove(&at)) else {
            return;
        };
        self.stop_waiting(job.wait.as_ref());
        self.answer_call(Answer { id, end: CallEnd::Unknown(CANCELED.to_string()) });
    }

    /// Ends the methods that were canceled and still wait, before one goes on. Word of a cancel
    /// comes behind what already stands in line. One that has not begun is left to
    /// [`pane_call`](Self::pane_call), which still has to find it canceled.
    fn end_canceled_calls(&mut self) {
        let Some(run) = &self.pane else { return };
        let canceled: Vec<_> = {
            let waits = run.shared.waits();
            let calls = run.jobs.held.values().filter_map(|job| match job.kind {
                JobKind::Call(id) => Some(id),
                JobKind::Load(_) | JobKind::Task(_) => None,
            });
            calls.filter(|id| waits.canceled.contains(id)).collect()
        };
        for id in canceled {
            self.cancel_call(id);
        }
    }

    fn answer_call(&self, answer: Answer) {
        if let Some(run) = &self.pane {
            run.shared.sink.update(Update { answers: vec![answer], ..Update::default() });
        }
    }

    /// Runs a job from where it is to its next wait or its end.
    fn step_job(&mut self, number: u64, mut job: Job, given: mlua::Result<MultiValue>) {
        if let Some(why) = self.why_off(&job.handler) {
            return self.job_failed(&job, Fault::Over(why));
        }
        let thread = match &job.body {
            Body::Thread(thread) => Ok(thread.clone()),
            Body::Function(function) => self.lua.create_thread(function.clone()),
        };
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => return self.job_failed(&job, Fault::raised(error)),
        };
        job.body = Body::Thread(thread.clone());
        let Some(run) = &mut self.pane else { return };
        run.jobs.stepping = Some((job.kind.clone(), false));
        let call = match job.kind {
            JobKind::Call(id) => job.call.clone().map(|call| (id, call)),
            JobKind::Load(_) | JobKind::Task(_) => None,
        };
        run.shared.begin_stretch(call, job.may_ask);
        let call = match job.kind {
            JobKind::Call(id) => Some(id),
            JobKind::Load(_) | JobKind::Task(_) => None,
        };
        let room = !self.shared.is_stopped() && run.jobs.waiting() < MOST_WAITING;
        let suspending = Suspending::of_a_pane(&thread, room, job.may_ask, run.shared.pane.clone());
        let mut stretch = Stretch {
            suspending: Some(suspending),
            thread: thread.clone(),
            cpu: job.cpu,
            call,
            left: None,
            answer: None,
        };
        let handler = job.handler.clone();
        let ran = self.transact(&handler, Doing::Stretch(&mut stretch), |_| {
            thread.resume(
                given
                    .unwrap_or_else(|error| MultiValue::from_iter([Value::Error(Box::new(error))])),
            )
        });
        job.cpu = stretch.cpu;
        let Some(run) = &mut self.pane else { return };
        if run.shared.end_stretch() {
            job.unknown.get_or_insert_with(|| "it started a program that may go on".to_string());
        }
        let dropped = run.jobs.stepping.take().is_some_and(|(_, dropped)| dropped);
        match (ran, stretch.left) {
            (Err(fault), _) => return self.job_failed(&job, fault),
            (Ok(_), Some(wait)) if dropped => self.stop_waiting(Some(&wait)),
            (Ok(_), Some(wait)) => {
                job.wait = Some(wait);
                job.waited = true;
                run.jobs.held.insert(number, job);
                return self.count_jobs();
            }
            (Ok(_), None) => {}
        }
        self.job_ended(&job.kind);
    }

    fn job_ended(&mut self, kind: &JobKind) {
        if let JobKind::Load(name) | JobKind::Task(name) = kind {
            self.begin_next(name);
        }
        self.count_jobs();
    }

    /// Says how a job failed to whoever asked for it: a method's caller, or the person at the
    /// pane.
    fn job_failed(&mut self, job: &Job, fault: Fault) {
        if let JobKind::Call(id) = &job.kind {
            let end = failed_call(job.waited, job.unknown.is_some(), fault);
            self.answer_call(Answer { id: *id, end });
        } else {
            self.say_in_pane(&fault);
        }
        self.job_ended(&job.kind);
    }

    /// Goes on with the job that waits for `wanted`. False when none does.
    fn go_on_with(
        &mut self,
        wanted: impl Fn(&Wait) -> bool,
        unknown: Option<String>,
        given: impl FnOnce(&Lua) -> mlua::Result<MultiValue>,
    ) -> bool {
        self.end_canceled_calls();
        let Some(run) = &mut self.pane else { return false };
        let Some(id) = run.jobs.waits_on(wanted) else { return false };
        let Some(mut job) = run.jobs.held.remove(&id) else { return false };
        job.wait = None;
        job.unknown = unknown.or(job.unknown);
        let given = given(&self.lua);
        self.step_job(id, job, given);
        true
    }

    pub(crate) fn job_answered(&mut self, answered: Answered) {
        let Answered { wait, values, unknown } = answered;
        if let Some(pane) = self.shared.pane() {
            pane.waits().answered(wait);
        }
        self.go_on_with(
            |each| matches!(each, Wait::Answer(number) if *number == wait),
            unknown,
            values,
        );
        self.shared.make_file_call();
    }

    pub(crate) fn job_exec_finished(&mut self, id: ExecId, result: &ExecResult) {
        self.go_on_with(
            |each| matches!(each, Wait::Exec(job) if *job == id),
            unknown_after(result),
            |lua| Ok(MultiValue::from_iter([Value::Table(plugin_io::exec_table(lua, result)?)])),
        );
    }

    /// Goes on with the job that waits for the program `id` to have started. False when none does.
    pub(crate) fn job_spawn_started(
        &mut self,
        id: ProcessId,
        failure: Option<&IoFailure>,
        given: mlua::Result<MultiValue>,
    ) -> bool {
        let unknown = failure.and_then(unknown_failure);
        self.go_on_with(|each| matches!(each, Wait::Spawn(job) if *job == id), unknown, |_| given)
    }

    /// Goes on with one job that waits for the verb whose end `observation` tells of.
    pub(crate) fn job_verb_ended(
        &mut self,
        observation: &Observation,
        ended: Option<&Operation>,
    ) -> bool {
        let Some(pane) = self.shared.pane() else { return false };
        let named = observation.body.get("operation").and_then(Json::as_str);
        let submission = observation.body.get("submission").and_then(Json::as_u64);
        let Some((operation, submission)) = named.zip(submission) else { return false };
        let Some(wait) = pane.waits().take_verb(operation, submission) else { return false };
        let name = operation.split_once('/').map_or(operation, |(_, name)| name).to_string();
        let ended = ended.filter(|ended| ended.submission == Some(submission)).cloned();
        self.go_on_with(
            |each| matches!(each, Wait::Answer(number) if *number == wait),
            None,
            |lua| match ended {
                Some(ended) => Ok(MultiValue::from_iter([Value::Table(plugin::intent_table(
                    lua, &name, &ended, false,
                )?)])),
                None => Err(mlua::Error::runtime(format!(
                    "the operation `{name}` was forgotten while its call was waited for: forget one \
                     once nothing waits on it"
                ))),
            },
        );
        true
    }

    /// Ends every job, because the code that runs them ends.
    pub(crate) fn end_jobs(&mut self) {
        let Some(run) = &mut self.pane else { return };
        let jobs = std::mem::take(&mut run.jobs.held);
        *run.shared.waits() = Waits::default();
        let answers: Vec<_> = jobs
            .into_values()
            .filter_map(|job| match job.kind {
                JobKind::Call(id) => Some(Answer {
                    id,
                    end: failed_call(
                        job.waited,
                        job.unknown.is_some(),
                        Fault::Over(ENDED_WITH_ITS_CODE.to_string()),
                    ),
                }),
                JobKind::Load(_) | JobKind::Task(_) => None,
            })
            .collect();
        if !answers.is_empty() {
            run.shared.sink.update(Update { answers, ..Update::default() });
        }
        self.count_jobs();
    }
}

/// How a call of a method that failed has ended. Its caller may ask again only when nothing
/// happened.
fn failed_call(waited: bool, is_unknown: bool, fault: Fault) -> CallEnd {
    let nothing_happened = match &fault {
        Fault::Meant(meant) => meant.nothing_happened || !is_unknown,
        Fault::Raised { .. } | Fault::Over(_) => !waited && !is_unknown,
    };
    let why = fault.into_text();
    if nothing_happened { CallEnd::Refused(why) } else { CallEnd::Unknown(why) }
}

#[cfg(test)]
mod tests {
    use zeno_core::file_ref::FileRef;

    use super::*;
    use crate::host::WriteFile;

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn a_write_that_nobody_waits_for_still_goes_before_the_next_file_call() {
        let write = || FileCall::Write {
            file: FileRef::default(),
            content: Vec::new(),
            options: WriteFile::default(),
        };
        let mut waits = Waits::default();
        waits.add_file_call(1, None, write());
        waits.add_file_call(2, None, write());
        assert_eq!(waits.next_file_call(NOW).map(|(wait, _)| wait), Some(1));
        assert!(waits.forget(1).is_none());
        assert!(waits.next_file_call(NOW).is_none(), "the first write is still under way");
        waits.answered(1);
        assert_eq!(waits.next_file_call(NOW).map(|(wait, _)| wait), Some(2));
    }

    #[test]
    fn a_file_call_of_a_canceled_method_is_never_made() {
        let stat = || FileCall::Stat { file: FileRef::default() };
        let mut waits = Waits::default();
        waits.add_file_call(1, Some(10), stat());
        waits.add_file_call(2, Some(20), stat());
        waits.add_file_call(3, None, stat());
        waits.canceled.extend([10, 20]);
        assert_eq!(waits.next_file_call(NOW).map(|(wait, _)| wait), Some(3));
    }
}
