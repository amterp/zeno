//! Work on files and programs of any machine this daemon is linked with, its own included
//! (`docs/pane-types.md`, section 11).
//!
//! Each call names the run of code it is for and a file that names its machine, returns at once,
//! and answers later. What another machine is asked for goes over one connection to its daemon
//! ([`connections`]), on a stream of its own ([`streams`]), and is done there by [`serve`].
//!
//! One rule decides what a lost connection means. The other machine does nothing until the last
//! frame of a request has arrived, so a request cut off before that frame was written is
//! `unreachable`, which promises that nothing happened. After it, a write is `unknown`. What only
//! reads is asked for again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use prost::Message;
use zeno_core::diagnostics::poison;
use zeno_core::file_ref::FileRef;
use zeno_daemon_proto::work_request::{ReadFile, Request, StatFile};
use zeno_daemon_proto::{WorkAnswer, WorkRequest, work_answer, work_request};
use zeno_lua::crew::StateId;
use zeno_lua::host::{FileAnswer, FileCall, FileStat, IoFailure, PluginIdentity, WriteFile};

use crate::clock;
use crate::plugins::files;
use crate::session::Shared;

mod bell;
mod connections;
mod copy;
mod exec;
mod failure;
mod lists;
mod output;
mod programs;
mod serve;
mod spawn;
mod streams;

pub(crate) use exec::Ended;
pub(crate) use spawn::Program;

use connections::Connections;
use streams::{Cancel, Closed, Heard, Next, Stream};

/// How long a call on a file of another machine may take.
const FILE_CALL_WITHIN: Duration = Duration::from_secs(30);
/// How long after a connection was lost a read is still asked for again.
const REPEATS_WITHIN: Duration = Duration::from_secs(10);
const REPEATS_EVERY: Duration = Duration::from_millis(100);
/// How long after a program's own time limit its result is waited for.
const RESULT_WITHIN: Duration = Duration::from_secs(10);
/// How long the programs that run here for a daemon may take to end once they are told to.
const PROGRAMS_END_WITHIN: Duration = Duration::from_secs(4);
/// How many ended runs are remembered, so that code still on its way into a call is refused.
const ENDED_RUNS: usize = 4096;
/// How long a request may be without its content. It crosses in one piece, and everything else on
/// the connection waits for it. Linux takes this much for a program's arguments and environment.
const MOST_REQUEST_BYTES: usize = 2 << 20;
/// How many canceled file calls and copies of one plugin may still wait for a disk. Each has a
/// thread, which nothing can end before the disk answers.
const MOST_GIVEN_UP: usize = 16;

/// One run of a pane's code, or of a plugin. All that was started for it ends with
/// [`Work::end_run`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Run {
    /// The plugin whose code it is. What it gives up counts against it, whatever run it was for.
    pub(crate) plugin: PluginIdentity,
    /// The pane or the plugin.
    pub(crate) owner: String,
    pub(crate) number: u64,
}

impl Run {
    /// The run of a Lua state, which cancels by itself what it no longer waits for.
    pub(crate) fn of_state(plugin: &PluginIdentity, state: StateId) -> Run {
        Run { plugin: plugin.clone(), owner: "lua".to_string(), number: state.number() }
    }
}

/// Told what a call came to, on a thread that every answer shares, so it must only pass it on.
pub(crate) type Done<T> = Box<dyn FnOnce(Result<T, IoFailure>) + Send>;

#[derive(Debug)]
pub(crate) struct Work {
    shared: Weak<Shared>,
    connections: Connections,
    limits: Arc<serve::Limits>,
    /// What runs here until its call is over, for this machine's code or another's.
    execs: exec::Execs,
    /// What runs here for other machines, and what this daemon has running on each.
    programs: programs::Programs,
    followed: spawn::Followed,
    lists: lists::Lists,
    /// Whether this daemon took over from an older one.
    took_over: AtomicBool,
    runs: Arc<Mutex<Runs>>,
    answers: Arc<Answers>,
}

#[derive(Debug, Default)]
struct Runs {
    /// What was started for each run and has not ended, also once it was canceled.
    under_way: HashMap<Run, HashMap<u64, UnderWay>>,
    ended: HashSet<Run>,
    /// The ended runs, oldest first.
    ended_in_order: VecDeque<Run>,
}

#[derive(Debug)]
struct UnderWay {
    cancel: Arc<Cancel>,
    may_wait_for_a_disk: bool,
}

impl Runs {
    /// How many file calls and copies of `plugin` were canceled and have not ended.
    fn given_up(&self, plugin: &PluginIdentity) -> usize {
        let of_plugin = self.under_way.iter().filter(|(run, _)| run.plugin == *plugin);
        let each = of_plugin.flat_map(|(_, under_way)| under_way.values());
        each.filter(|each| each.may_wait_for_a_disk && each.cancel.is_cancelled()).count()
    }
}

/// A call under way. Dropping it cancels the call and does not wait: its answer may still come
/// if it had already begun to.
#[derive(Debug)]
#[must_use = "dropping it cancels the call"]
pub(crate) struct Ticket {
    cancel: Arc<Cancel>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Work {
    pub(crate) fn new(shared: Weak<Shared>) -> Work {
        Work {
            shared,
            connections: Connections::default(),
            limits: Arc::default(),
            execs: exec::Execs::default(),
            programs: programs::Programs::default(),
            followed: spawn::Followed::default(),
            lists: lists::Lists::default(),
            took_over: AtomicBool::new(false),
            runs: Arc::default(),
            answers: Answers::start(),
        }
    }

    /// Reads a whole file of at most `max_bytes`, as `zeno.fs.read` does.
    pub(crate) fn read(
        &self,
        run: &Run,
        file: &FileRef,
        max_bytes: usize,
        done: Done<Vec<u8>>,
    ) -> Ticket {
        let path = file.path.clone();
        let asked = Asked {
            request: Request::ReadFile(ReadFile {
                path: path.clone(),
                max_bytes: max_bytes as u64,
            }),
            content: Vec::new(),
            repeats: true,
            lasts: Lasts::Briefly,
        };
        self.begin(
            run,
            on_machine_of(file),
            asked,
            move |_| files::read(&path, &serve::home(), max_bytes),
            |content, answer| matches!(answer, work_answer::Answer::Done(_)).then_some(content),
            done,
        )
    }

    /// Writes a whole file, as `zeno.fs.write` does. It is asked for once, so when the connection
    /// is lost at the wrong moment, whether it was written is `unknown`.
    pub(crate) fn write(
        &self,
        run: &Run,
        file: &FileRef,
        content: Vec<u8>,
        options: WriteFile,
        done: Done<()>,
    ) -> Ticket {
        let path = file.path.clone();
        let asked = Asked {
            request: Request::WriteFile(work_request::WriteFile {
                path: path.clone(),
                atomic: options.atomic,
                append: options.append,
                create_parents: options.create_parents,
            }),
            content,
            repeats: false,
            lasts: Lasts::Briefly,
        };
        self.begin(
            run,
            on_machine_of(file),
            asked,
            move |here| {
                let still_wanted = || !here.cancel.is_cancelled();
                files::write(&path, &serve::home(), here.content, options, &still_wanted)
            },
            |_, answer| matches!(answer, work_answer::Answer::Done(_)).then_some(()),
            done,
        )
    }

    /// Says what is at a path, as `zeno.fs.stat` does: None when nothing is.
    pub(crate) fn stat(&self, run: &Run, file: &FileRef, done: Done<Option<FileStat>>) -> Ticket {
        let path = file.path.clone();
        let asked = Asked {
            request: Request::StatFile(StatFile { path: path.clone() }),
            content: Vec::new(),
            repeats: true,
            lasts: Lasts::Briefly,
        };
        self.begin(
            run,
            on_machine_of(file),
            asked,
            move |_| files::stat(&path, &serve::home()),
            |_, answer| match answer {
                work_answer::Answer::FileStatus(status) => {
                    Some(status.found.as_ref().map(from_wire))
                }
                _ => None,
            },
            done,
        )
    }

    pub(crate) fn file_call(
        &self,
        run: &Run,
        call: FileCall,
        done: impl FnOnce(Result<FileAnswer, IoFailure>) + Send + 'static,
    ) -> Ticket {
        match call {
            FileCall::Read { file, max_bytes } => {
                let done = move |read: Result<_, _>| done(read.map(FileAnswer::Read));
                self.read(run, &file, max_bytes, Box::new(done))
            }
            FileCall::Write { file, content, options } => {
                let bytes = content.len();
                let done =
                    move |wrote: Result<(), _>| done(wrote.map(|()| FileAnswer::Written(bytes)));
                self.write(run, &file, content, options, Box::new(done))
            }
            FileCall::Stat { file } => {
                let done = move |stat: Result<_, _>| done(stat.map(FileAnswer::Stat));
                self.stat(run, &file, Box::new(done))
            }
        }
    }

    /// Cancels everything started for `run` and refuses whatever is still asked for it. Never
    /// waits.
    pub(crate) fn end_run(&self, run: &Run) {
        let mut runs = self.runs();
        if runs.ended.insert(run.clone()) {
            runs.ended_in_order.push_back(run.clone());
            if runs.ended_in_order.len() > ENDED_RUNS
                && let Some(oldest) = runs.ended_in_order.pop_front()
            {
                runs.ended.remove(&oldest);
            }
        }
        let under_way = runs.under_way.get(run).into_iter().flat_map(HashMap::values);
        let cancels: Vec<_> = under_way.map(|each| Arc::clone(&each.cancel)).collect();
        drop(runs);
        for cancel in cancels {
            cancel.cancel();
        }
    }

    /// Ends every connection to another machine, once what has begun there and here has had a
    /// moment to finish. No answer is given from here on, so that no code hears of the loss.
    pub(crate) fn stop(&self) {
        self.answers.hold(true);
        self.connections.pause();
    }

    /// Goes on after [`stop`](Self::stop): what was under way is asked for again where that is
    /// safe, and the answers held back are given.
    pub(crate) fn resume(&self) {
        self.connections.resume();
        self.answers.hold(false);
    }

    /// Says that this daemon took over from an older one, before anything connects to it.
    pub(crate) fn took_over(&self) {
        self.took_over.store(true, Ordering::Relaxed);
    }

    /// Ends the programs that run here and has no more start, once it is certain that this daemon
    /// goes. [`programs_ended`] waits for that.
    ///
    /// [`programs_ended`]: Self::programs_ended
    pub(crate) fn end_programs(&self) {
        self.execs.end();
        self.programs.end();
    }

    pub(crate) fn programs_ended(&self) {
        let until = clock::machine_now() + PROGRAMS_END_WITHIN;
        self.programs.ended(PROGRAMS_END_WITHIN);
        self.execs.ended(until.saturating_duration_since(clock::machine_now()));
    }

    pub(crate) fn unlinked(&self, machine: &str) {
        self.connections.unlinked(machine);
    }

    /// Connects to `machine` because its daemon asked, having no way to connect itself.
    pub(crate) fn open_for(&self, shared: &Arc<Shared>, machine: &str) -> Result<(), String> {
        let until = clock::machine_now() + FILE_CALL_WITHIN;
        if !shared.machine_links.has(machine) {
            return Err(format!("{machine} is not one of this machine's SSH machines"));
        }
        let opened = self.connections.to(shared, machine, until, &Cancel::default());
        opened.map(drop).map_err(|why| why.error.unwrap_or_default())
    }

    fn runs(&self) -> MutexGuard<'_, Runs> {
        poison::lock(&self.runs, "work.runs")
    }

    /// Has `run` hold what each of `cancels` ends, until the result is dropped. Err when it has
    /// ended, or when its plugin may not wait for one more disk.
    fn hold<const COUNT: usize>(
        &self,
        run: &Run,
        cancels: [Arc<Cancel>; COUNT],
        may_wait_for_a_disk: bool,
    ) -> Result<Held, IoFailure> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut runs = self.runs();
        if runs.ended.contains(run) {
            return Err(failure::cancelled());
        }
        if may_wait_for_a_disk && runs.given_up(&run.plugin) >= MOST_GIVEN_UP {
            return Err(IoFailure::new("file_limit").worded());
        }
        let under_way = runs.under_way.entry(run.clone()).or_default();
        let mut numbers = Vec::with_capacity(COUNT);
        for cancel in cancels {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            under_way.insert(number, UnderWay { cancel, may_wait_for_a_disk });
            numbers.push(number);
        }
        Ok(Held { runs: Arc::clone(&self.runs), run: run.clone(), numbers })
    }

    /// Starts a call on a thread of its own, for the machine that `on` gives. `here` does it on this
    /// machine, and `read` makes the result of what another machine sent: its content and its
    /// answer.
    fn begin<T: Send + 'static>(
        &self,
        run: &Run,
        on: impl FnOnce(&Shared) -> Result<Machine, IoFailure> + Send + 'static,
        asked: Asked,
        here: impl FnOnce(&Here) -> Result<T, IoFailure> + Send + 'static,
        read: impl FnOnce(Vec<u8>, work_answer::Answer) -> Option<T> + Send + 'static,
        done: Done<T>,
    ) -> Ticket {
        let cancel = Arc::new(Cancel::default());
        let ticket = Ticket { cancel: Arc::clone(&cancel) };
        let answers = Arc::clone(&self.answers);
        let may_wait_for_a_disk = !matches!(asked.lasts, Lasts::ProgramOf(_));
        let held = match self.hold(run, [Arc::clone(&cancel)], may_wait_for_a_disk) {
            Ok(held) => held,
            Err(why) => {
                answers.give(cancel, move || done(Err(why)));
                return ticket;
            }
        };
        let call = {
            let shared = self.shared.clone();
            move |answering: Answering<T>| {
                let cancel = Arc::clone(&answering.cancel);
                let result = shared.upgrade().ok_or_else(failure::cancelled).and_then(|shared| {
                    let machine = on(&shared)?;
                    if machine.is_this() {
                        let content = &asked.content;
                        return here(&Here { shared: &shared, content, cancel: &cancel });
                    }
                    let (content, answer) = asked.of(&shared, &machine.link, &cancel)?;
                    read(content, answer).ok_or_else(|| {
                        let error = format!("{} gave an answer that does not fit.", machine.name);
                        failure::said("io_error", error)
                    })
                });
                answering.with(result);
            }
        };
        let answering = Answering { held, cancel, answers, done };
        let thread = std::thread::Builder::new().name("work".into());
        if let Err((answering, error)) = start(thread, answering, call) {
            let error = format!("This machine could not start a thread for it: {error}.");
            answering.with(Err(failure::said("io_error", error)));
        }
        ticket
    }
}

/// What a call that is for this machine has to go on.
struct Here<'a> {
    shared: &'a Shared,
    content: &'a [u8],
    cancel: &'a Cancel,
}

/// A run's hold on something started for it.
struct Held {
    runs: Arc<Mutex<Runs>>,
    run: Run,
    numbers: Vec<u64>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut runs = poison::lock(&self.runs, "work.runs");
        if let Some(under_way) = runs.under_way.get_mut(&self.run) {
            for number in &self.numbers {
                under_way.remove(number);
            }
            if under_way.is_empty() {
                runs.under_way.remove(&self.run);
            }
        }
    }
}

/// What a call under way needs to end it and give its answer.
struct Answering<T> {
    held: Held,
    cancel: Arc<Cancel>,
    answers: Arc<Answers>,
    done: Done<T>,
}

impl<T: Send + 'static> Answering<T> {
    fn with(self, result: Result<T, IoFailure>) {
        let Answering { held, cancel, answers, done } = self;
        answers.give(cancel, move || {
            // Until here the end of its run still cancels it.
            drop(held);
            done(result.map_err(IoFailure::worded));
        });
    }
}

/// Runs `run` with `held` on a thread of its own. When the thread cannot be started, gives `held`
/// back, so that whoever waits for it can be told.
fn start<T: Send + 'static>(
    thread: std::thread::Builder,
    held: T,
    run: impl FnOnce(T) + Send + 'static,
) -> Result<(), (T, std::io::Error)> {
    let slot = Arc::new(Mutex::new(Some(held)));
    let taking = Arc::clone(&slot);
    let started = thread.spawn(move || {
        let held = poison::lock(&taking, "work.start").take();
        if let Some(held) = held {
            run(held);
        }
    });
    let Err(error) = started else { return Ok(()) };
    let held = poison::lock(&slot, "work.start").take();
    held.map_or(Ok(()), |held| Err((held, error)))
}

/// Serves a connection of the WORK kind that another daemon dialed.
pub(crate) fn accept(stream: UnixStream, shared: &Arc<Shared>) {
    shared.work.connections.accept(shared, stream);
}

/// The machine a file is on.
#[derive(Clone)]
struct Machine {
    /// What the link to it is called. Empty for this one.
    link: String,
    name: String,
}

impl Machine {
    fn this(shared: &Shared) -> Machine {
        Machine { link: String::new(), name: shared.api.machine().name.clone() }
    }

    fn is_this(&self) -> bool {
        self.link.is_empty()
    }
}

fn on_machine_of(
    file: &FileRef,
) -> impl FnOnce(&Shared) -> Result<Machine, IoFailure> + Send + 'static {
    let file = file.clone();
    move |shared| resolve(shared, &file)
}

/// The machine a file is on: the one with that identity, or else the one with that name.
fn resolve(shared: &Shared, file: &FileRef) -> Result<Machine, IoFailure> {
    let this = shared.api.machine();
    let here = || Machine::this(shared);
    if this.source.as_ref().is_some_and(|source| source.daemon == file.daemon) {
        return Ok(here());
    }
    let linked = &shared.api.linked;
    if let Some(found) = linked.machine(&file.daemon).or_else(|| linked.named(&file.machine)) {
        return Ok(Machine { link: found.peer.name.clone(), name: found.peer.name });
    }
    // A daemon too old to share its panes is linked, and not among the machines above.
    if shared.peers.minor_of(&file.machine).is_some() {
        return Ok(Machine { link: file.machine.clone(), name: file.machine.clone() });
    }
    if !file.machine.is_empty() && file.machine == this.name {
        return Ok(here());
    }
    let named = if file.machine.is_empty() { "The file's machine" } else { &file.machine };
    Err(failure::unreachable(format!("{named} is not connected.")))
}

/// A machine by its daemon's identity, with its name for showing.
pub(crate) struct Place {
    pub(crate) daemon: String,
    pub(crate) name: String,
}

impl Place {
    pub(crate) fn this(shared: &Shared) -> Place {
        Place { daemon: shared.api.source().daemon, name: Machine::this(shared).name }
    }
}

/// Where a file is. A machine that is not connected is known only by what the file says of it.
pub(crate) fn place_of(shared: &Shared, file: &FileRef) -> Place {
    match resolve(shared, file) {
        Ok(machine) if machine.is_this() => Place::this(shared),
        Ok(machine) => place_of_link(shared, &machine.link),
        Err(_) => {
            let name = if file.machine.is_empty() { &file.daemon } else { &file.machine };
            Place { daemon: file.daemon.clone(), name: name.clone() }
        }
    }
}

/// The machine at the other end of a link. The link's name stands for the identity of a daemon too
/// old to say it.
pub(crate) fn place_of_link(shared: &Shared, link: &str) -> Place {
    let source = shared.api.linked.named(link).and_then(|found| found.machine.source);
    let daemon = source.map_or_else(|| link.to_string(), |source| source.daemon);
    Place { daemon, name: link.to_string() }
}

/// A request to another machine.
struct Asked {
    request: Request,
    content: Vec<u8>,
    /// Whether it changes nothing there, and so may be asked for again after it was cut off.
    repeats: bool,
    lasts: Lasts,
}

/// How long the other machine may take for a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lasts {
    /// [`FILE_CALL_WITHIN`], for all of it.
    Briefly,
    /// As long as the program may run, counted from when its turn there comes.
    ProgramOf(Duration),
    /// As long as it takes, once it was sent.
    AsItMay,
}

type Answered = (Vec<u8>, work_answer::Answer);

/// A try at a request that got no answer.
struct Miss {
    why: IoFailure,
    after: After,
}

/// What may follow a try that got no answer.
#[derive(Clone, Copy)]
enum After {
    Nothing,
    /// There was no connection. Another try makes sense only where there has just been one.
    NoConnection,
    /// It was cut off. `repeats` says that it may be asked for again whoever ended the
    /// connection, and `began` that the other machine may have acted on it.
    Cut {
        repeats: bool,
        began: bool,
    },
}

impl Asked {
    /// Asks `machine`, again if that is safe when the connection is lost.
    fn of(
        &self,
        shared: &Arc<Shared>,
        machine: &str,
        cancel: &Cancel,
    ) -> Result<Answered, IoFailure> {
        let connections = &shared.work.connections;
        let recently = |at: Option<Instant>| at.is_some_and(|at| at.elapsed() < REPEATS_WITHIN);
        let mut resumed_at = connections.resumed_at(cancel);
        let mut until = clock::machine_now() + call_within();
        let mut lost_at = None;
        loop {
            let Miss { why, after } = match self.once(shared, machine, until, cancel) {
                Ok(answered) => return Ok(answered),
                Err(miss) => miss,
            };
            // A connection that this daemon itself ended is not a loss, and uses up no time.
            let paused = connections.paused_since(resumed_at);
            let again = match after {
                After::Nothing => false,
                After::NoConnection => paused || recently(lost_at) || recently(resumed_at),
                After::Cut { repeats, began } => {
                    lost_at.get_or_insert_with(clock::machine_now);
                    (paused && !began) || (repeats && (paused || recently(lost_at)))
                }
            };
            if !again {
                return Err(why);
            }
            std::thread::sleep(REPEATS_EVERY);
            if paused {
                resumed_at = connections.resumed_at(cancel);
                until = clock::machine_now() + call_within();
                lost_at = None;
            }
        }
    }

    fn once(
        &self,
        shared: &Arc<Shared>,
        machine: &str,
        until: Instant,
        cancel: &Cancel,
    ) -> Result<Answered, Miss> {
        let miss = |after, why| Err(Miss { why, after });
        let connection = match shared.work.connections.to(shared, machine, until, cancel) {
            Ok(connection) => connection,
            Err(why) if why.reason == "unreachable" => return miss(After::NoConnection, why),
            Err(why) => return miss(After::Nothing, why),
        };
        let request = match whole(self.request.clone()) {
            Ok(request) => request,
            Err(why) => return miss(After::Nothing, why),
        };
        let (next, began) = match connection.open(request) {
            Some(stream) => match self.over(&stream, until, cancel) {
                Ok(Ok(answered)) => return Ok(answered),
                Ok(Err(why)) => return miss(After::Nothing, why),
                Err(next) => (next, stream.give_up()),
            },
            None => (Next::Closed(Closed::NotTaken), false),
        };
        match next {
            Next::Closed(Closed::NotTaken) => miss(
                After::Cut { repeats: true, began: false },
                failure::unreachable(format!("The daemon on {machine} is being replaced.")),
            ),
            Next::Closed(closed) => {
                let why = match closed {
                    Closed::Lost { why, .. } => why,
                    _ => "the other daemon stopped it".to_string(),
                };
                let why = if began {
                    unknown(machine, &why)
                } else {
                    failure::unreachable(format!("The connection to {machine} ended: {why}."))
                };
                miss(After::Cut { repeats: self.repeats, began }, why)
            }
            Next::TimedOut => miss(After::Nothing, self.timed_out(machine, began)),
            Next::Cancelled | Next::Heard(_) => miss(After::Nothing, failure::cancelled()),
        }
    }

    /// Sends the whole request over `stream` and takes what comes back. Err when nothing more
    /// comes and there is no answer.
    fn over(
        &self,
        stream: &Stream,
        until: Instant,
        cancel: &Cancel,
    ) -> Result<Result<Answered, IoFailure>, Next> {
        let mut until = Some(until);
        // When the other end closed the stream, it may have said why first.
        if stream.send(&self.content, until, cancel).is_ok() {
            stream.end();
            // It may wait there for others to finish, for as long as they take.
            until = until.filter(|_| self.lasts == Lasts::Briefly);
        }
        let mut content = Vec::new();
        loop {
            match stream.next(until, cancel) {
                Next::Heard(Heard::Data(data)) => content.extend(data),
                Next::Heard(Heard::Answer(WorkAnswer {
                    answer: Some(work_answer::Answer::ProgramStarted(_)),
                })) => {
                    if let Lasts::ProgramOf(runs_for) = self.lasts {
                        until = Some(clock::machine_now() + runs_for + result_within());
                    }
                }
                Next::Heard(Heard::Answer(WorkAnswer { answer: Some(answer) })) => {
                    return Ok(match answer {
                        work_answer::Answer::Failure(why) => Err(failure::from_wire(why)),
                        answer => Ok((content, answer)),
                    });
                }
                Next::Heard(_) => {}
                nothing => return Err(nothing),
            }
        }
    }

    fn timed_out(&self, machine: &str, committed: bool) -> IoFailure {
        let within = call_within().as_secs();
        if !committed {
            return failure::unreachable(format!("{machine} took nothing for {within} seconds."));
        }
        let error = if matches!(self.lasts, Lasts::ProgramOf(_)) {
            format!("{machine} did not say how the program ended once its time was up.")
        } else {
            format!("{machine} did not answer within {within} seconds.")
        };
        failure::said("timeout", error)
    }
}

/// The request as it is sent. Err when it is too long.
fn whole(request: Request) -> Result<WorkRequest, IoFailure> {
    let request = WorkRequest { request: Some(request) };
    if request.encoded_len() > MOST_REQUEST_BYTES {
        let error = "The arguments and the environment are too long.".to_string();
        return Err(failure::said("too_large", error));
    }
    Ok(request)
}

fn call_within() -> Duration {
    crate::test_work::patience().unwrap_or(FILE_CALL_WITHIN)
}

fn result_within() -> Duration {
    crate::test_work::patience().unwrap_or(RESULT_WITHIN)
}

fn unknown(machine: &str, why: &str) -> IoFailure {
    let error =
        format!("The connection to {machine} ended before it said whether this was done: {why}.");
    failure::said("unknown", error)
}

fn from_wire(found: &work_answer::Found) -> FileStat {
    const KINDS: [&str; 7] =
        ["file", "directory", "symlink", "fifo", "socket", "block_device", "char_device"];
    let kind = KINDS.into_iter().find(|kind| *kind == found.kind).unwrap_or("other");
    FileStat { kind, size_bytes: found.size_bytes, modified_at_ms: found.modified_at_ms }
}

type Answer = Box<dyn FnOnce() + Send>;

/// Gives answers one at a time, on one thread, with no lock held.
#[derive(Default)]
struct Answers {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    answers: VecDeque<(Arc<Cancel>, Answer)>,
    held: bool,
}

impl std::fmt::Debug for Answers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Answers").finish_non_exhaustive()
    }
}

impl Answers {
    fn start() -> Arc<Answers> {
        let answers = Arc::new(Answers::default());
        let giving = Arc::clone(&answers);
        std::thread::Builder::new()
            .name("work-answers".into())
            .spawn(move || {
                loop {
                    giving.give_next();
                }
            })
            .expect("a daemon without this thread would do work and never say so");
        answers
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        poison::lock(&self.waiting, "work.answers")
    }

    fn give(&self, cancel: Arc<Cancel>, answer: impl FnOnce() + Send + 'static) {
        self.lock().answers.push_back((cancel, Box::new(answer)));
        self.changed.notify_all();
    }

    fn hold(&self, held: bool) {
        self.lock().held = held;
        self.changed.notify_all();
    }

    fn give_next(&self) {
        let mut waiting = self
            .changed
            .wait_while(self.lock(), |waiting| waiting.held || waiting.answers.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        let next = waiting.answers.pop_front();
        drop(waiting);
        if let Some((cancel, answer)) = next
            && !cancel.is_cancelled()
        {
            answer();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// An answer waits while a handoff is under way, and the run may end in the meantime.
    #[test]
    fn an_answer_that_waited_is_not_given_to_a_run_that_has_ended() {
        let work = Work::new(Weak::new());
        work.stop();
        let file = FileRef::default();
        let (tell, told) = mpsc::channel();
        let read = |owner: &str, answered: usize| {
            let tell = tell.clone();
            let plugin = PluginIdentity::for_test();
            let run = Run { plugin, owner: owner.to_string(), number: 1 };
            let to = owner.to_string();
            let ticket = work.read(&run, &file, 1, Box::new(move |_| tell.send(to).unwrap()));
            while work.answers.lock().answers.len() < answered {
                std::thread::sleep(Duration::from_millis(5));
            }
            (run, ticket)
        };
        let (ended, _one) = read("ended", 1);
        let _other = read("other", 2);
        work.end_run(&ended);
        work.resume();
        assert_eq!(told.recv_timeout(Duration::from_secs(10)).unwrap(), "other");
    }

    #[test]
    fn what_a_thread_was_to_have_comes_back_when_it_cannot_start() {
        let (ran, runs) = mpsc::channel();
        let impossible = std::thread::Builder::new().stack_size(usize::MAX / 4);
        let not_run = ran.clone();
        let started = start(impossible, "held", move |held| not_run.send(held).unwrap());
        assert_eq!(started.expect_err("a thread with that much stack").0, "held");
        assert!(runs.try_recv().is_err());

        start(std::thread::Builder::new(), "held", move |held| ran.send(held).unwrap()).unwrap();
        assert_eq!(runs.recv().unwrap(), "held");
    }
}
