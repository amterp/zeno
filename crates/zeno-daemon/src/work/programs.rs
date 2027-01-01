//! Programs that run here until they end or their asker ends them, as `zeno.spawn` with a file as
//! its directory asks.
//!
//! Such a program outlives the stream it was asked for on. Its asker numbers it, and names it again
//! on a new connection with how much of its output has arrived. What has not is kept here, and
//! while that is [`UNTAKEN_BYTES`] the program waits on its pipe. One whose asker has not come back
//! in [`UNCLAIMED_AFTER`] is ended.
//!
//! One thread keeps each program. Whatever else has to do with it leaves word in its [`Mail`] and
//! wakes that thread.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::work_answer::{Answer, ProgramExited, ProgramStarted};
use zeno_daemon_proto::work_request::SpawnProgram;
use zeno_daemon_proto::{WorkAnswer, WorkHello};
use zeno_lua::host::{IoFailure, OutputStream};

use super::output;
use super::streams::{Cancel, Closed, Heard, Listener, Next, Stream};
use super::{PROGRAMS_END_WITHIN, failure, serve};
use crate::clock;
use crate::programs::{self, Group, POLL_INTERVAL, fd_of, nonblocking, wait_pipes};
use crate::session::Shared;

/// How much output is kept for an asker that is behind.
const UNTAKEN_BYTES: usize = 256 << 10;
const UNCLAIMED_AFTER: Duration = Duration::from_mins(1);
/// How many programs one asker may have here.
const MOST: usize = 32;
/// How many ended programs of one asker are remembered, so that none starts a second time.
const OVER: usize = 4096;
const READ_BYTES: usize = 8192;

/// The programs that run here for other daemons, and for this one.
#[derive(Debug, Default)]
pub(super) struct Programs {
    state: Mutex<State>,
    ended: Condvar,
}

#[derive(Debug, Default)]
struct State {
    running: HashMap<Key, Arc<Running>>,
    askers: HashMap<Arc<str>, Asker>,
    /// This daemon is going, so nothing more starts.
    is_ending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    /// The identity of the daemon that asked, and its lifetime, in which it uses a number once.
    asker: Arc<str>,
    instance: u64,
    number: u64,
}

#[derive(Debug, Default)]
struct Asker {
    instance: u64,
    /// The numbers of its programs that have ended, in this lifetime.
    over: BTreeSet<u64>,
    /// Every number up to this one is over too, unless its program runs.
    over_through: u64,
}

impl Asker {
    fn is_over(&self, number: u64) -> bool {
        number <= self.over_through || self.over.contains(&number)
    }

    fn end(&mut self, number: u64) {
        self.over.insert(number);
        if self.over.len() > OVER {
            let lowest = self.over.pop_first().unwrap_or_default();
            self.over_through = self.over_through.max(lowest);
        }
    }
}

/// What other threads have of a program.
#[derive(Debug)]
struct Running {
    mail: Mutex<Mail>,
    wake: UnixStream,
}

#[derive(Debug, Default)]
struct Mail {
    /// A stream that takes the output from here on, and how much of it had arrived before.
    stream: Option<(Stream, u64)>,
    unwanted: bool,
}

impl Running {
    fn tell(&self, say: impl FnOnce(&mut Mail)) {
        say(&mut poison::lock(&self.mail, "work.program"));
        self.wake();
    }

    fn wake(&self) {
        let _ = (&self.wake).write(&[1]);
    }
}

impl Programs {
    fn lock(&self) -> MutexGuard<'_, State> {
        poison::lock(&self.state, "work.programs")
    }

    /// Ends the programs of a daemon that says on a new connection which it still wants, and does
    /// not name them.
    pub(super) fn claimed(&self, asker: &Arc<str>, theirs: &WorkHello) {
        let mut state = self.lock();
        let unwanted: Vec<_> = state
            .running
            .iter()
            .filter(|(key, _)| key.asker == *asker)
            .filter(|(key, _)| {
                key.instance != theirs.instance
                    || (key.number <= theirs.programs_through
                        && !theirs.programs.contains(&key.number))
            })
            .map(|(_, running)| Arc::clone(running))
            .collect();
        let of = state.askers.entry(Arc::clone(asker)).or_default();
        if of.instance != theirs.instance {
            *of = Asker { instance: theirs.instance, ..Asker::default() };
        }
        drop(state);
        for running in unwanted {
            running.tell(|mail| mail.unwanted = true);
        }
    }

    /// Has every program end, and no other start.
    pub(super) fn end(&self) {
        let mut state = self.lock();
        state.is_ending = true;
        for running in state.running.values() {
            running.tell(|mail| mail.unwanted = true);
        }
        drop(state);
        self.ended.notify_all();
    }

    /// Waits until no program is left, for up to `patience`.
    pub(super) fn ended(&self, patience: Duration) {
        let gone =
            self.ended.wait_timeout_while(self.lock(), patience, |state| !state.running.is_empty());
        drop(gone.unwrap_or_else(PoisonError::into_inner));
    }

    /// Waits until the programs of the asker's earlier lifetimes are gone, which may hold a port or
    /// a file that this one needs. Err when this one does not run and must not start.
    fn admit(&self, key: &Key) -> Result<MutexGuard<'_, State>, IoFailure> {
        let is_earlier = |other: &Key| other.asker == key.asker && other.instance != key.instance;
        let waits = |state: &mut State| !state.is_ending && state.running.keys().any(is_earlier);
        let state = self
            .ended
            .wait_timeout_while(self.lock(), PROGRAMS_END_WITHIN, waits)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        if state.running.contains_key(key) {
            return Ok(state);
        }
        let of = state.askers.get(&key.asker).filter(|of| of.instance == key.instance);
        if state.is_ending || of.is_none_or(|of| of.is_over(key.number)) {
            return Err(failure::cancelled());
        }
        if state.running.keys().filter(|other| other.asker == key.asker).count() >= MOST {
            return Err(IoFailure::new("far_limit"));
        }
        Ok(state)
    }

    /// Starts the program that `stream` asks for and keeps it until it is over, or gives the
    /// stream to one that runs already.
    pub(super) fn serve(
        &self,
        shared: &Shared,
        asker: &Arc<str>,
        instance: u64,
        program: &SpawnProgram,
        stream: Stream,
    ) {
        let key = Key { asker: Arc::clone(asker), instance, number: program.number };
        let refused = |stream, why| serve::answer(stream, &serve::failed(why));
        let (running, woken) = {
            let mut state = match self.admit(&key) {
                Ok(state) => state,
                Err(why) => return refused(stream, why),
            };
            if let Some(running) = state.running.get(&key) {
                return running.tell(|mail| mail.stream = Some((stream, program.taken_bytes)));
            }
            let (wake, woken) = match woken_pair() {
                Ok(pair) => pair,
                Err(error) => {
                    drop(state);
                    return refused(stream, error.into());
                }
            };
            let mail = Mail { stream: Some((stream, program.taken_bytes)), unwanted: false };
            let running = Arc::new(Running { mail: Mutex::new(mail), wake });
            state.running.insert(key.clone(), Arc::clone(&running));
            (running, woken)
        };
        log::info("work.program.started", fields! { "number" => key.number });
        let reason = Keeper::new(running, woken).keep(shared, program);
        log::info(
            "work.program.ended",
            fields! { "number" => key.number, "reason" => reason.unwrap_or_default() },
        );
        let mut state = self.lock();
        state.running.remove(&key);
        // A later lifetime of the asker has numbers of its own.
        if let Some(of) = state.askers.get_mut(asker).filter(|of| of.instance == instance) {
            of.end(key.number);
        }
        drop(state);
        self.ended.notify_all();
    }
}

/// How long a program that no connection leads to is kept for its asker.
pub(super) fn unclaimed_after() -> Duration {
    crate::test_work::patience().unwrap_or(UNCLAIMED_AFTER)
}

fn woken_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (wake, woken) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    woken.set_nonblocking(true)?;
    Ok((wake, woken))
}

/// Who wants a program to go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    Yes,
    /// Its asker wants it to end, and to hear how it did.
    Stopped,
    No,
}

/// The thread that keeps one program.
struct Keeper {
    running: Arc<Running>,
    woken: UnixStream,
    started: Option<ProgramStarted>,
    exited: Option<ProgramExited>,
    kept: Kept,
    to: Option<Taker>,
    /// When the last stream that took the output was lost.
    alone_since: Instant,
}

/// The stream that takes a program's output.
struct Taker {
    stream: Stream,
    /// How much of the output had arrived before this stream.
    had_bytes: u64,
    sent_bytes: u64,
    knows_start: bool,
    knows_exit: bool,
}

/// The end of a program's output, from `from_bytes` on.
#[derive(Debug, Default)]
struct Kept {
    bytes: VecDeque<u8>,
    from_bytes: u64,
}

impl Kept {
    fn through_bytes(&self) -> u64 {
        self.from_bytes + self.bytes.len() as u64
    }

    /// Lets go of all before `arrived_bytes`.
    fn arrived(&mut self, arrived_bytes: u64) {
        let known = arrived_bytes.saturating_sub(self.from_bytes);
        let known = usize::try_from(known).unwrap_or(usize::MAX).min(self.bytes.len());
        self.bytes.drain(..known);
        self.from_bytes += known as u64;
    }

    fn after(&mut self, sent_bytes: u64) -> &[u8] {
        let sent =
            usize::try_from(sent_bytes.saturating_sub(self.from_bytes)).unwrap_or(usize::MAX);
        let bytes = self.bytes.make_contiguous();
        &bytes[sent.min(bytes.len())..]
    }
}

impl Keeper {
    fn new(running: Arc<Running>, woken: UnixStream) -> Keeper {
        Keeper {
            running,
            woken,
            started: None,
            exited: None,
            kept: Kept::default(),
            to: None,
            alone_since: clock::machine_now(),
        }
    }

    /// Runs the program, and stays until its asker has heard everything or nobody wants to.
    /// Gives the reason it ended for, if it had one.
    fn keep(mut self, shared: &Shared, asked: &SpawnProgram) -> Option<String> {
        let ended = self.run(shared, asked);
        let wanted = !matches!(ended, Ok((_, Wanted::No)));
        let exited = match ended {
            Ok((status, wanted)) => ProgramExited {
                exit_code: status.code(),
                signal: status.signal(),
                reason: if wanted == Wanted::Yes { "" } else { "killed" }.to_string(),
                error: String::new(),
            },
            Err(error) => ProgramExited {
                reason: "error".to_string(),
                error: error.to_string(),
                ..ProgramExited::default()
            },
        };
        let reason = Some(exited.reason.clone()).filter(|reason| !reason.is_empty());
        self.exited = Some(exited);
        while wanted && self.exchange() != Wanted::No && self.wait([-1, -1], None).is_ok() {}
        reason
    }

    fn run(&mut self, shared: &Shared, asked: &SpawnProgram) -> io::Result<(ExitStatus, Wanted)> {
        let environment = shared.plugins.login().environment();
        let env: BTreeMap<_, _> = asked.env.clone().into_iter().collect();
        let cwd = Some(asked.cwd.as_str());
        let piped = |wanted| if wanted { Stdio::piped() } else { Stdio::null() };
        let child = if asked.argv.is_empty() {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "it named no program"))
        } else {
            programs::command(&asked.argv, cwd, &env, &environment)
                .stdin(Stdio::null())
                .stdout(piped(asked.stdout))
                .stderr(piped(asked.stderr))
                .spawn()
                .map_err(|error| {
                    programs::launch_error(&error, &asked.argv, cwd, &env, &environment)
                })
        };
        let failure =
            child.as_ref().err().map(|error| failure::to_wire(IoFailure::from_error(error)));
        self.started = Some(ProgramStarted { failure });
        let mut group = Group::new(child?);
        let mut stdout = group.child.stdout.take();
        let mut stderr = group.child.stderr.take();
        for fd in [fd_of(stdout.as_ref()), fd_of(stderr.as_ref())] {
            if fd >= 0 {
                nonblocking(fd)?;
            }
        }
        loop {
            let wanted = self.exchange();
            if wanted != Wanted::Yes {
                group.terminate();
                return Ok((group.wait()?, wanted));
            }
            let mut most = None;
            if stdout.is_none() && stderr.is_none() {
                if let Some(status) = group.try_wait()? {
                    return Ok((status, wanted));
                }
                most = Some(POLL_INTERVAL);
            }
            let has_room = self.kept.bytes.len() < UNTAKEN_BYTES;
            let fds = [fd_of(stdout.as_ref()), fd_of(stderr.as_ref())];
            let [out, err] = self.wait(if has_room { fds } else { [-1, -1] }, most)?;
            if out {
                self.read(&mut stdout, OutputStream::Stdout)?;
            }
            if err {
                self.read(&mut stderr, OutputStream::Stderr)?;
            }
        }
    }

    /// Takes the word left by other threads, sends what there is to send, and says who still wants
    /// the program.
    fn exchange(&mut self) -> Wanted {
        let mail = std::mem::take(&mut *poison::lock(&self.running.mail, "work.program"));
        if mail.unwanted {
            return Wanted::No;
        }
        if let Some((stream, had_bytes)) = mail.stream {
            let running = Arc::clone(&self.running);
            stream.tell(Listener::new(move || running.wake()));
            self.to = Some(Taker {
                stream,
                had_bytes,
                sent_bytes: had_bytes,
                knows_start: false,
                knows_exit: false,
            });
        }
        let Some(to) = &mut self.to else {
            let given_up = self.alone_since.elapsed() >= unclaimed_after();
            return if given_up { Wanted::No } else { Wanted::Yes };
        };
        let mut wanted = Wanted::Yes;
        loop {
            match to.stream.next(Some(clock::machine_now()), &Cancel::default()) {
                Next::Heard(Heard::Data(_)) => wanted = Wanted::Stopped,
                Next::Heard(_) => {}
                Next::TimedOut | Next::Cancelled => break,
                Next::Closed(Closed::Stopped { .. }) => return Wanted::No,
                Next::Closed(Closed::NotTaken | Closed::Lost { .. }) => {
                    self.to = None;
                    self.alone_since = clock::machine_now();
                    return wanted;
                }
            }
        }
        if let Some(started) = self.started.as_ref().filter(|_| !to.knows_start) {
            to.knows_start = true;
            to.stream.answer(answer(Answer::ProgramStarted(started.clone())));
        }
        self.kept.arrived(to.had_bytes + to.stream.taken_bytes());
        to.stream.queue(self.kept.after(to.sent_bytes));
        to.sent_bytes = self.kept.through_bytes();
        if let Some(exited) = self.exited.as_ref().filter(|_| !to.knows_exit) {
            to.knows_exit = true;
            to.stream.answer(answer(Answer::ProgramExited(exited.clone())));
        }
        wanted
    }

    /// Waits for word from another thread or for output, and says which pipe has some.
    fn wait(&mut self, fds: [libc::c_int; 2], most: Option<Duration>) -> io::Result<[bool; 2]> {
        let alone =
            self.to.is_none().then(|| unclaimed_after().saturating_sub(self.alone_since.elapsed()));
        let most = most.into_iter().chain(alone).min();
        let readable = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut pipes = [readable(self.woken.as_raw_fd()), readable(fds[0]), readable(fds[1])];
        wait_pipes(&mut pipes, most)?;
        if pipes[0].revents != 0 {
            let mut bytes = [0; 64];
            while self.woken.read(&mut bytes).is_ok_and(|read| read > 0) {}
        }
        Ok([pipes[1].revents != 0, pipes[2].revents != 0])
    }

    fn read(&mut self, pipe: &mut Option<impl Read>, stream: OutputStream) -> io::Result<()> {
        let Some(reader) = pipe else { return Ok(()) };
        let mut bytes = [0; READ_BYTES];
        match reader.read(&mut bytes) {
            Ok(0) => *pipe = None,
            Ok(read) => output::write(&mut self.kept.bytes, stream, &bytes[..read]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

fn answer(answer: Answer) -> WorkAnswer {
    WorkAnswer { answer: Some(answer) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(instance: u64) -> WorkHello {
        WorkHello { instance, ..WorkHello::default() }
    }

    fn key(instance: u64, number: u64) -> Key {
        Key { asker: Arc::from("asker"), instance, number }
    }

    fn refusal(programs: &Programs, key: &Key) -> Option<&'static str> {
        programs.admit(key).err().map(|why| why.reason)
    }

    /// Those that ended last had the lowest numbers, so theirs are the first forgotten.
    #[test]
    fn a_program_that_ended_never_starts_again_however_many_ended_since() {
        let programs = Programs::default();
        programs.claimed(&Arc::from("asker"), &hello(1));
        let last = OVER as u64 + 2;
        for number in (3..=last).chain([2, 1]) {
            programs.lock().askers.get_mut("asker").unwrap().end(number);
        }
        for number in [1, 2, 3, last] {
            assert_eq!(refusal(&programs, &key(1, number)), Some("cancelled"), "{number}");
        }
        assert_eq!(refusal(&programs, &key(1, last + 1)), None);
    }

    #[test]
    fn a_program_that_waits_for_its_turn_does_not_start_in_a_daemon_that_goes() {
        let programs = Arc::new(Programs::default());
        let (wake, _woken) = woken_pair().unwrap();
        let earlier = Running { mail: Mutex::default(), wake };
        programs.lock().running.insert(key(1, 1), Arc::new(earlier));
        programs.claimed(&Arc::from("asker"), &hello(2));
        let waiting = Arc::clone(&programs);
        let waiter = std::thread::spawn(move || refusal(&waiting, &key(2, 1)));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "it did not wait for the earlier program");
        programs.end();
        assert_eq!(waiter.join().unwrap(), Some("cancelled"));
        assert_eq!(refusal(&programs, &key(2, 2)), Some("cancelled"));
    }
}
