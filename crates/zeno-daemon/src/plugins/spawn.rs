use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use zeno_core::diagnostics::poison;
use zeno_core::file_ref::FileRef;
use zeno_lua::host::{
    DEFAULT_MAX_SPAWNS, IoFailure, OutputStream, PluginIdentity, ProcessEvent, ProcessId, Spawn,
    SpawnExit,
};

use super::{ToWorker, WorkerSender};
use crate::programs::{
    self, Environment, Group, POLL_INTERVAL, Reported, Reports, fd_of, nonblocking, wait_pipes,
};
use crate::work::{Program, Run, Work};

pub(super) struct Spawns {
    state: Mutex<State>,
    sender: WorkerSender,
}

struct State {
    jobs: HashMap<ProcessId, Job>,
    /// The programs on other machines, which count toward the same limit.
    elsewhere: HashMap<ProcessId, Elsewhere>,
    max_spawns: u32,
}

struct Job {
    plugin: PluginIdentity,
    cancelled: Arc<AtomicBool>,
    reports: Arc<Reports>,
    wake: UnixStream,
    thread: JoinHandle<()>,
}

impl Job {
    fn wake(&self) {
        let _ = (&self.wake).write(&[1]);
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.wake();
    }
}

struct Reader {
    cancelled: Arc<AtomicBool>,
    reports: Arc<Reports>,
    wake: UnixStream,
}

impl Spawns {
    pub(super) fn new(sender: &WorkerSender) -> Self {
        Self {
            state: Mutex::new(State {
                jobs: HashMap::new(),
                elsewhere: HashMap::new(),
                max_spawns: DEFAULT_MAX_SPAWNS,
            }),
            sender: sender.clone(),
        }
    }

    pub(super) fn submit(
        &self,
        plugin: &PluginIdentity,
        id: ProcessId,
        request: Spawn,
        login: Arc<programs::Login>,
    ) -> Result<(), IoFailure> {
        let mut state = poison::lock(&self.state, "plugin.spawn");
        state.has_room(plugin)?;
        let reports = Arc::new(Reports::new(&request, self.ready(id))?);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (wake, read_wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        read_wake.set_nonblocking(true)?;
        let reader = Reader {
            cancelled: Arc::clone(&cancelled),
            reports: Arc::clone(&reports),
            wake: read_wake,
        };
        let thread = thread::Builder::new().name("plugin-spawn".into()).spawn(move || {
            let exit = reader.run(&request, &login.environment());
            reader.reports.finished(exit.unwrap_or_else(|error| SpawnExit {
                reason: Some("error"),
                error: Some(error.to_string()),
                ..SpawnExit::default()
            }));
        })?;
        state.jobs.insert(id, Job { plugin: plugin.clone(), cancelled, reports, wake, thread });
        Ok(())
    }

    /// Starts a program in `directory`, on another machine.
    pub(super) fn submit_elsewhere(
        &self,
        work: &Work,
        plugin: &PluginIdentity,
        id: ProcessId,
        directory: &FileRef,
        request: &Spawn,
    ) -> Result<(), IoFailure> {
        let mut state = poison::lock(&self.state, "plugin.spawn");
        state.has_room(plugin)?;
        let run = Run::of_state(plugin, id.state());
        let awaits_start = request.await_start;
        let program = work.spawn(&run, directory, request, self.ready(id))?;
        let elsewhere = Elsewhere { plugin: plugin.clone(), program, awaits_start };
        state.elsewhere.insert(id, elsewhere);
        Ok(())
    }

    /// Tells the worker that there is something to take from the program `id`.
    fn ready(&self, id: ProcessId) -> Box<dyn Fn() + Send + Sync> {
        let sender = self.sender.clone();
        Box::new(move || {
            let _ = sender.send(ToWorker::SpawnReady(id));
        })
    }

    pub(super) fn stop(&self, id: ProcessId) {
        let state = poison::lock(&self.state, "plugin.spawn");
        if let Some(job) = state.jobs.get(&id) {
            job.cancel();
        }
        if let Some(elsewhere) = state.elsewhere.get(&id) {
            elsewhere.program.stop();
        }
    }

    pub(super) fn set_limit(&self, max_spawns: u32) {
        poison::lock(&self.state, "plugin.spawn").max_spawns = max_spawns;
    }

    pub(super) fn take(&self, id: ProcessId) -> Vec<ProcessEvent> {
        let mut state = poison::lock(&self.state, "plugin.spawn");
        let reported = if let Some(job) = state.jobs.get(&id) {
            job.reports.take()
        } else if let Some(elsewhere) = state.elsewhere.get_mut(&id) {
            elsewhere.take()
        } else {
            return Vec::new();
        };
        let Reported { start, batches, exit } = reported;
        let mut events = Vec::with_capacity(3);
        if let Some(start) = start {
            events.push(ProcessEvent::SpawnStarted(id, start));
        }
        if !batches.is_empty() {
            events.push(ProcessEvent::Lines(id, batches));
        }
        if let Some(exit) = exit {
            state.elsewhere.remove(&id);
            if let Some(job) = state.jobs.remove(&id) {
                let _ = job.thread.join();
            }
            events.push(ProcessEvent::SpawnExited(id, exit));
        } else if let Some(job) = state.jobs.get(&id) {
            job.wake();
        }
        events
    }
}

/// A program on another machine.
struct Elsewhere {
    plugin: PluginIdentity,
    program: Program,
    /// Somebody waits to hear whether it started, and has not heard yet.
    awaits_start: bool,
}

impl Elsewhere {
    /// What the program has reported. One whose machine was lost may end without a word of its
    /// start.
    fn take(&mut self) -> Reported {
        let mut reported = self.program.take();
        if self.awaits_start {
            let exit = reported.exit.as_ref();
            reported.start = reported.start.or_else(|| exit.map(|exit| Err(never_started(exit))));
        }
        self.awaits_start &= reported.start.is_none();
        reported
    }
}

/// A program that surely never ran says so itself, so this one may have.
fn never_started(exit: &SpawnExit) -> IoFailure {
    IoFailure { error: exit.error.clone(), ..IoFailure::new("unknown") }
}

impl State {
    /// Whether `plugin` may start another program.
    fn has_room(&self, plugin: &PluginIdentity) -> Result<(), IoFailure> {
        let elsewhere = self.elsewhere.values().filter(|each| &each.plugin == plugin).count();
        let (active, stopping) = self.jobs.values().filter(|job| &job.plugin == plugin).fold(
            (elsewhere, 0),
            |(active, stopping), job| {
                if job.cancelled.load(Ordering::Acquire) {
                    (active, stopping + 1)
                } else {
                    (active + 1, stopping)
                }
            },
        );
        let limit = self.max_spawns as usize;
        let stopping_limit = limit.max(DEFAULT_MAX_SPAWNS as usize);
        if active >= limit || active + stopping >= limit + stopping_limit {
            return Err(IoFailure::new("spawn_limit"));
        }
        Ok(())
    }
}

impl Drop for Spawns {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.elsewhere.clear();
        for job in state.jobs.values() {
            job.cancel();
        }
        for (_, job) in state.jobs.drain() {
            let _ = job.thread.join();
        }
    }
}

impl Reader {
    fn run(&self, request: &Spawn, environment: &Environment) -> io::Result<SpawnExit> {
        if self.cancelled.load(Ordering::Acquire) {
            if request.await_start {
                self.reports.started(Err(IoFailure::new("cancelled")));
            }
            return Ok(SpawnExit { reason: Some("killed"), ..SpawnExit::default() });
        }
        let pipe =
            |stream| if request.streams.includes(stream) { Stdio::piped() } else { Stdio::null() };
        let mut command =
            programs::command(&request.argv, request.cwd.as_deref(), &request.env, environment);
        command
            .stdin(Stdio::null())
            .stdout(pipe(OutputStream::Stdout))
            .stderr(pipe(OutputStream::Stderr));
        let child = command.spawn().map_err(|error| {
            programs::launch_error(
                &error,
                &request.argv,
                request.cwd.as_deref(),
                &request.env,
                environment,
            )
        });
        if request.await_start {
            self.reports.started(child.as_ref().map(|_| ()).map_err(IoFailure::from_error));
        }
        let mut group = Group::new(child?);
        let mut stdout = group.child.stdout.take();
        let mut stderr = group.child.stderr.take();
        for fd in [fd_of(stdout.as_ref()), fd_of(stderr.as_ref())].into_iter().filter(|fd| *fd >= 0)
        {
            nonblocking(fd)?;
        }

        let mut bytes = [0; 8192];
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                group.terminate();
                return group.wait().map(|status| result(status, Some("killed")));
            }
            let mut wait = self.reports.deliver_ready();
            if stdout.is_none() && stderr.is_none() {
                if let Some(status) = group.try_wait()? {
                    return Ok(result(status, None));
                }
                wait = Some(wait.map_or(POLL_INTERVAL, |wait| wait.min(POLL_INTERVAL)));
            }
            let has_room = self.reports.has_room();
            let readable = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // What is left in a pipe has the program wait. No pipe is -1, which is not polled.
            let output = |fd| readable(if has_room { fd } else { -1 });
            let mut pipes = [
                readable(self.wake.as_raw_fd()),
                output(fd_of(stdout.as_ref())),
                output(fd_of(stderr.as_ref())),
            ];
            wait_pipes(&mut pipes, wait)?;
            if pipes[0].revents != 0 {
                while (&self.wake).read(&mut bytes).is_ok_and(|read| read > 0) {}
                if self.cancelled.load(Ordering::Acquire) {
                    continue;
                }
            }
            self.reports.deliver_ready();
            if pipes[1].revents != 0 {
                self.read(&mut stdout, OutputStream::Stdout, &mut bytes)?;
            }
            if pipes[2].revents != 0 {
                self.read(&mut stderr, OutputStream::Stderr, &mut bytes)?;
            }
        }
    }

    fn read(
        &self,
        pipe: &mut Option<impl Read>,
        stream: OutputStream,
        bytes: &mut [u8],
    ) -> io::Result<()> {
        let Some(reader) = pipe else { return Ok(()) };
        let read = match reader.read(bytes) {
            Ok(read) => read,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if read == 0 {
            self.reports.close(stream);
            *pipe = None;
        } else {
            self.reports.read(stream, &bytes[..read]);
        }
        Ok(())
    }
}

fn result(status: ExitStatus, reason: Option<&'static str>) -> SpawnExit {
    SpawnExit { exit_code: status.code(), signal: status.signal(), reason, error: None }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::mpsc;
    use std::time::Duration;

    use zeno_lua::host::SpawnStreams;

    use super::*;

    #[test]
    fn a_program_waits_while_lines_that_may_not_be_dropped_are_not_taken() {
        const LINES: usize = 50_000;
        const BATCH_BYTES: usize = 1024;
        let request = Spawn {
            argv: vec!["/usr/bin/seq".into(), LINES.to_string()],
            cwd: None,
            directory: None,
            env: BTreeMap::new(),
            await_start: false,
            streams: SpawnStreams::Both,
            pattern: None,
            coalesce: Duration::from_millis(1),
            max_batch_bytes: BATCH_BYTES,
            max_line_bytes: BATCH_BYTES,
            keeps_all: true,
        };
        let (ready, readies) = mpsc::channel();
        let ready = Box::new(move || ready.send(()).unwrap());
        let reports = Arc::new(Reports::new(&request, ready).unwrap());
        let (wake, read_wake) = UnixStream::pair().unwrap();
        read_wake.set_nonblocking(true).unwrap();
        let reader =
            Reader { cancelled: Arc::default(), reports: Arc::clone(&reports), wake: read_wake };
        thread::spawn(move || {
            let exit = reader.run(&request, &Environment::default()).unwrap();
            reader.reports.finished(exit);
        });
        let mut lines = Vec::new();
        loop {
            readies.recv_timeout(Duration::from_mins(1)).unwrap();
            thread::sleep(Duration::from_millis(5));
            let Reported { batches, exit, .. } = reports.take();
            let _ = (&wake).write(&[1]);
            for batch in batches {
                assert_eq!(batch.dropped, 0);
                let size_bytes: usize = batch.lines.iter().map(|line| line.len() + 1).sum();
                assert!(size_bytes < BATCH_BYTES + 3 * 8192, "{size_bytes} bytes were kept");
                lines.extend(batch.lines);
            }
            if exit.is_some() {
                break;
            }
        }
        let expected = (1..=LINES).map(|line| line.to_string().into_bytes());
        assert!(lines.iter().cloned().eq(expected), "{} lines came", lines.len());
    }

    #[test]
    fn a_program_that_ended_without_a_word_of_its_start_may_have_run() {
        let away = SpawnExit {
            reason: Some("unreachable"),
            error: Some("The machine was away.".to_string()),
            ..SpawnExit::default()
        };
        let failure = never_started(&away);
        assert_eq!(failure.reason, "unknown");
        assert_eq!(failure.error.as_deref(), Some("The machine was away."));
    }
}
