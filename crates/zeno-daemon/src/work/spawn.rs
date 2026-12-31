//! Programs on another machine that code here started and goes on hearing from, as `zeno.spawn`
//! with a file as its directory asks.
//!
//! One thread follows each. When the connection is lost it asks again on the next one, with how
//! much of the output has arrived, and the code hears nothing of that. It gives up when the other
//! daemon is not the one that ran the program, or has not been back for as long as it keeps one.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;
use zeno_core::file_ref::FileRef;
use zeno_daemon_proto::work_answer::{Answer, ProgramExited, ProgramStarted};
use zeno_daemon_proto::work_request::{Request, SpawnProgram};
use zeno_daemon_proto::{WorkAnswer, WorkRequest};
use zeno_lua::host::{IoFailure, OutputStream, Spawn, SpawnExit};

use super::output::Pieces;
use super::programs::unclaimed_after;
use super::streams::{Cancel, Closed, Heard, Listener, Next, Stream};
use super::{Held, Machine, REPEATS_WITHIN, Run, Work, call_within, failure, resolve};
use crate::clock;
use crate::programs::{Reported, Reports};
use crate::session::Shared;

/// How often a connection that was lost is tried again.
const TRIES_EVERY: Duration = Duration::from_secs(1);
/// How long a program that was told to end may take to say that it did.
const STOPS_WITHIN: Duration = Duration::from_secs(10);

/// The programs of this daemon that run on each machine, which it names on every new connection.
#[derive(Debug, Default)]
pub(super) struct Followed {
    state: Mutex<Numbers>,
}

#[derive(Debug, Default)]
struct Numbers {
    /// The number given last.
    last: u64,
    by_machine: HashMap<String, BTreeSet<u64>>,
}

impl Followed {
    /// The programs still wanted on `machine`, and the last number that any had.
    pub(super) fn on(&self, machine: &str) -> (Vec<u64>, u64) {
        let numbers = poison::lock(&self.state, "work.followed");
        let wanted = numbers.by_machine.get(machine).into_iter().flatten().copied().collect();
        (wanted, numbers.last)
    }

    fn add(&self, machine: &str) -> u64 {
        let mut numbers = poison::lock(&self.state, "work.followed");
        numbers.last += 1;
        let number = numbers.last;
        numbers.by_machine.entry(machine.to_string()).or_default().insert(number);
        number
    }

    fn remove(&self, machine: &str, number: u64) {
        let mut numbers = poison::lock(&self.state, "work.followed");
        if let Some(wanted) = numbers.by_machine.get_mut(machine) {
            wanted.remove(&number);
            if wanted.is_empty() {
                numbers.by_machine.remove(machine);
            }
        }
    }
}

/// A program that code here started. Dropping it ends the program, and the code hears no more.
#[derive(Debug)]
#[must_use = "dropping it ends the program"]
pub(crate) struct Program {
    reports: Arc<Reports>,
    control: Arc<Control>,
}

impl Program {
    /// Takes what there is to hear since the last time. `wake` is called once for the next.
    pub(crate) fn take(&self) -> Reported {
        let reported = self.reports.take();
        self.control.bell.ring();
        reported
    }

    /// Ends the program. Its exit is still reported.
    pub(crate) fn stop(&self) {
        self.control.stopped.cancel();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.control.dropped.cancel();
        self.control.stopped.cancel();
    }
}

#[derive(Debug)]
struct Control {
    stopped: Arc<Cancel>,
    dropped: Arc<Cancel>,
    bell: Arc<Bell>,
}

/// Wakes the thread that follows a program.
#[derive(Debug, Default)]
struct Bell {
    rung: Mutex<bool>,
    rings: Condvar,
}

impl Bell {
    fn ring(&self) {
        *poison::lock(&self.rung, "work.bell") = true;
        self.rings.notify_all();
    }

    /// Waits until it has been rung since the last wait.
    fn wait(&self, most: Option<Duration>) {
        let rung = poison::lock(&self.rung, "work.bell");
        let mut rung = match most {
            Some(most) => {
                let waited = self.rings.wait_timeout_while(rung, most, |rung| !*rung);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
            None => {
                self.rings.wait_while(rung, |rung| !*rung).unwrap_or_else(PoisonError::into_inner)
            }
        };
        *rung = false;
    }
}

impl Work {
    /// Starts a program in `directory`, on its machine, as `zeno.spawn` does. `wake` is called
    /// when there is something to [`take`](Program::take), once until it is taken, on a thread
    /// that must not be kept.
    ///
    /// It goes on through a lost connection. Its exit has the reason `restarted` or `handoff` when
    /// that machine's daemon was replaced, and `unreachable` when the machine was away too long.
    /// Err when it cannot even be asked for.
    pub(crate) fn spawn(
        &self,
        run: &Run,
        directory: &FileRef,
        spawn: &Spawn,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Program, IoFailure> {
        let reports = Arc::new(Reports::new(spawn, wake)?);
        let bell = Arc::new(Bell::default());
        let ringing = || {
            let bell = Arc::clone(&bell);
            Arc::new(Cancel::telling(Listener::new(move || bell.ring())))
        };
        let control = Arc::new(Control { stopped: ringing(), dropped: ringing(), bell });
        let held = self
            .hold(run, [&control.stopped, &control.dropped].map(Arc::clone))
            .ok_or_else(failure::cancelled)?;
        let program = Program { reports: Arc::clone(&reports), control: Arc::clone(&control) };
        let follower = Follower {
            shared: self.shared.clone(),
            directory: directory.clone(),
            asked: to_wire(spawn, directory),
            awaits_start: spawn.await_start,
            reports,
            control,
            pieces: Pieces::default(),
            may_run_in: None,
            lost_at: None,
            heard_start: false,
            _held: held,
        };
        std::thread::Builder::new()
            .name("work-program".into())
            .spawn(move || follower.follow())
            .map_err(IoFailure::from)?;
        Ok(program)
    }
}

/// The thread that follows one program.
struct Follower {
    shared: Weak<Shared>,
    directory: FileRef,
    asked: SpawnProgram,
    awaits_start: bool,
    reports: Arc<Reports>,
    control: Arc<Control>,
    pieces: Pieces,
    /// The lifetime of the other daemon in which the program may have been started.
    may_run_in: Option<u64>,
    /// When the connection was lost over which something was heard last.
    lost_at: Option<Instant>,
    heard_start: bool,
    _held: Held,
}

/// What one connection came to.
enum Came {
    Exit(SpawnExit),
    /// To nothing, for this reason.
    Lost(IoFailure),
}

impl Follower {
    fn follow(mut self) {
        let exit = match self.shared.upgrade() {
            Some(shared) => match resolve(&shared, &self.directory) {
                Ok(machine) => {
                    let machine = match machine {
                        Machine::This => String::new(),
                        Machine::Linked(name) => name,
                    };
                    let followed = &shared.work.followed;
                    self.asked.number = followed.add(&machine);
                    let exit = self.exit_on(&shared, &machine);
                    followed.remove(&machine, self.asked.number);
                    exit
                }
                Err(why) => self.failed(why),
            },
            None => killed(),
        };
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            self.reports.close(stream);
        }
        if !self.control.dropped.is_cancelled() {
            self.reports.finished(exit);
        }
    }

    /// Follows the program on every connection to `machine` until it ends.
    fn exit_on(&mut self, shared: &Arc<Shared>, machine: &str) -> SpawnExit {
        let named = if machine.is_empty() { "This machine" } else { machine };
        let connections = &shared.work.connections;
        let mut resumed_at = connections.resumed_at(&self.control.stopped);
        loop {
            let tried_at = clock::machine_now();
            let why = match self.once(shared, machine, named) {
                Came::Exit(exit) => return exit,
                Came::Lost(why) => why,
            };
            if self.control.stopped.is_cancelled() {
                return self.stopped();
            }
            if connections.paused_since(resumed_at) {
                resumed_at = connections.resumed_at(&self.control.stopped);
                self.lost_at = Some(clock::machine_now());
                continue;
            }
            let returns_within =
                if self.may_run_in.is_some() { unclaimed_after() } else { REPEATS_WITHIN };
            let may_return = self.lost_at.is_some_and(|at| at.elapsed() < returns_within);
            if why.reason != "unreachable" || !may_return {
                return self.failed(why);
            }
            while !self.control.stopped.is_cancelled() && tried_at.elapsed() < TRIES_EVERY {
                self.control.bell.wait(Some(TRIES_EVERY.saturating_sub(tried_at.elapsed())));
            }
        }
    }

    fn once(&mut self, shared: &Arc<Shared>, machine: &str, named: &str) -> Came {
        let until = clock::machine_now() + call_within();
        let connections = &shared.work.connections;
        let connection = match connections.to(shared, machine, until, &self.control.stopped) {
            Ok(connection) => connection,
            Err(why) => return Came::Lost(why),
        };
        let theirs = connection.theirs();
        if self.may_run_in.is_some_and(|instance| instance != theirs.instance) {
            let (reason, how) = if theirs.took_over {
                ("handoff", "was replaced by a newer one")
            } else {
                ("restarted", "was restarted")
            };
            let error = Some(format!("{named}'s daemon {how}, which ended the program."));
            return Came::Exit(SpawnExit { reason: Some(reason), error, ..SpawnExit::default() });
        }
        let request = WorkRequest { request: Some(Request::SpawnProgram(self.asked.clone())) };
        let Some(stream) = connection.open(request) else {
            self.lost_at.get_or_insert_with(clock::machine_now);
            let error = format!("The daemon on {named} is being replaced.");
            return Came::Lost(failure::unreachable(error));
        };
        stream.outlives_connection();
        let bell = Arc::clone(&self.control.bell);
        stream.tell(Listener::new(move || bell.ring()));
        stream.end();
        let came = self.hear(&stream, named);
        if matches!(came, Came::Lost(_)) && stream.may_have_run() {
            self.may_run_in = Some(theirs.instance);
        }
        came
    }

    /// Reports what the program does until it ends or `stream` does.
    fn hear(&mut self, stream: &Stream, named: &str) -> Came {
        let mut stops_by = None;
        loop {
            if self.control.dropped.is_cancelled() {
                return Came::Exit(killed());
            }
            let now = clock::machine_now();
            if self.control.stopped.is_cancelled() {
                let stops_by = *stops_by.get_or_insert_with(|| {
                    stream.queue(&[0]);
                    now + STOPS_WITHIN
                });
                if now >= stops_by {
                    return Came::Exit(killed());
                }
            }
            // What is not read here waits at the other end, and the program with it.
            while self.reports.has_room() {
                match stream.next(Some(now), &Cancel::default()) {
                    Next::Heard(heard) => {
                        if let Some(came) = self.heard(heard, named) {
                            return came;
                        }
                    }
                    Next::Closed(closed) => {
                        self.lost_at.get_or_insert_with(clock::machine_now);
                        let why = match closed {
                            Closed::Lost { why, .. } => why,
                            Closed::NotTaken => "the other daemon is being replaced".to_string(),
                            Closed::Stopped { .. } => "the other daemon let go of it".to_string(),
                        };
                        let error = format!("The connection to {named} ended: {why}.");
                        return Came::Lost(failure::unreachable(error));
                    }
                    Next::TimedOut | Next::Cancelled => break,
                }
            }
            let due = self.reports.deliver_ready();
            let stops_in = stops_by.map(|by: Instant| by.saturating_duration_since(now));
            self.control.bell.wait(due.into_iter().chain(stops_in).min());
        }
    }

    fn heard(&mut self, heard: Heard, named: &str) -> Option<Came> {
        self.lost_at = None;
        match heard {
            Heard::Data(data) => {
                self.asked.taken_bytes += data.len() as u64;
                let reports = &self.reports;
                let read = self.pieces.read(&data, |stream, piece| reports.read(stream, piece));
                read.is_err().then(|| {
                    let error = format!("{named} sent output that does not fit.");
                    Came::Exit(exit_for(failure::said("error", error)))
                })
            }
            Heard::Answer(WorkAnswer { answer: Some(answer) }) => match answer {
                Answer::ProgramStarted(ProgramStarted { failure }) => {
                    self.tell_start(failure.map_or(Ok(()), |why| Err(failure::from_wire(why))));
                    None
                }
                Answer::ProgramExited(exited) => Some(Came::Exit(from_wire(exited))),
                Answer::Failure(why) => {
                    let why = failure::from_wire(why);
                    Some(Came::Exit(self.failed(why)))
                }
                _ => None,
            },
            Heard::End | Heard::Answer(_) => None,
        }
    }

    fn tell_start(&mut self, start: Result<(), IoFailure>) {
        if self.awaits_start && !self.heard_start {
            self.reports.started(start);
        }
        self.heard_start = true;
    }

    /// The exit of a program that is not heard from any more, or that never ran.
    fn failed(&mut self, why: IoFailure) -> SpawnExit {
        if self.may_run_in.is_some() && matches!(why.reason, "unreachable" | "cancelled") {
            let error = "The machine was away for too long, which ended the program.".to_string();
            return exit_for(failure::unreachable(error));
        }
        self.tell_start(Err(why.clone()));
        exit_for(why)
    }

    fn stopped(&mut self) -> SpawnExit {
        self.tell_start(Err(failure::cancelled()));
        killed()
    }
}

fn exit_for(why: IoFailure) -> SpawnExit {
    SpawnExit { reason: Some(why.reason), error: why.error, ..SpawnExit::default() }
}

fn killed() -> SpawnExit {
    SpawnExit { reason: Some("killed"), ..SpawnExit::default() }
}

fn to_wire(spawn: &Spawn, directory: &FileRef) -> SpawnProgram {
    SpawnProgram {
        number: 0,
        argv: spawn.argv.clone(),
        cwd: directory.path.clone(),
        env: spawn.env.clone().into_iter().collect(),
        stdout: spawn.streams.includes(OutputStream::Stdout),
        stderr: spawn.streams.includes(OutputStream::Stderr),
        taken_bytes: 0,
    }
}

fn from_wire(exited: ProgramExited) -> SpawnExit {
    let ProgramExited { exit_code, signal, reason, error } = exited;
    let reason = match reason.as_str() {
        "" => None,
        "killed" => Some("killed"),
        _ => Some("error"),
    };
    SpawnExit { exit_code, signal, reason, error: Some(error).filter(|error| !error.is_empty()) }
}
