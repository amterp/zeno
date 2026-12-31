use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;
use zeno_lua::host::{
    DEFAULT_MAX_SPAWNS, IoFailure, OutputStream, PluginIdentity, ProcessEvent, ProcessId, Spawn,
    SpawnBatch, SpawnExit,
};
use zeno_lua::spawn_output::SpawnOutput;

use super::{ToWorker, WorkerSender};
use crate::clock;
use crate::programs::{self, Environment, Group, POLL_INTERVAL, fd_of, nonblocking, wait_pipes};

pub(super) struct Spawns {
    state: Mutex<State>,
    sender: WorkerSender,
}

struct State {
    jobs: HashMap<ProcessId, Job>,
    max_spawns: u32,
}

struct Job {
    plugin: PluginIdentity,
    cancelled: Arc<AtomicBool>,
    pending: Arc<Mutex<Pending>>,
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

struct Pending {
    output: SpawnOutput,
    start: Option<Result<(), IoFailure>>,
    batches: Vec<SpawnBatch>,
    exit: Option<SpawnExit>,
    notified: bool,
}

struct Reader {
    id: ProcessId,
    cancelled: Arc<AtomicBool>,
    pending: Arc<Mutex<Pending>>,
    wake: UnixStream,
    sender: WorkerSender,
    started: Instant,
}

impl Spawns {
    pub(super) fn new(sender: &WorkerSender) -> Self {
        Self {
            state: Mutex::new(State { jobs: HashMap::new(), max_spawns: DEFAULT_MAX_SPAWNS }),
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
        let (active, stopping) = state.jobs.values().filter(|job| &job.plugin == plugin).fold(
            (0, 0),
            |(active, stopping), job| {
                if job.cancelled.load(Ordering::Acquire) {
                    (active, stopping + 1)
                } else {
                    (active + 1, stopping)
                }
            },
        );
        let limit = state.max_spawns as usize;
        let stopping_limit = limit.max(DEFAULT_MAX_SPAWNS as usize);
        if active >= limit || active + stopping >= limit + stopping_limit {
            return Err(IoFailure::new("spawn_limit"));
        }

        let output = SpawnOutput::new(&request)?;
        let pending = Arc::new(Mutex::new(Pending {
            output,
            start: None,
            batches: Vec::new(),
            exit: None,
            notified: false,
        }));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (wake, read_wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        read_wake.set_nonblocking(true)?;
        let reader = Reader {
            id,
            cancelled: Arc::clone(&cancelled),
            pending: Arc::clone(&pending),
            wake: read_wake,
            sender: self.sender.clone(),
            started: clock::machine_now(),
        };
        let thread = thread::Builder::new().name("plugin-spawn".into()).spawn(move || {
            let exit = reader.run(&request, &login.environment());
            reader.finished(exit);
        })?;
        state.jobs.insert(id, Job { plugin: plugin.clone(), cancelled, pending, wake, thread });
        Ok(())
    }

    pub(super) fn stop(&self, id: ProcessId) {
        if let Some(job) = poison::lock(&self.state, "plugin.spawn").jobs.get(&id) {
            job.cancel();
        }
    }

    pub(super) fn set_limit(&self, max_spawns: u32) {
        poison::lock(&self.state, "plugin.spawn").max_spawns = max_spawns;
    }

    pub(super) fn take(&self, id: ProcessId) -> Vec<ProcessEvent> {
        let mut state = poison::lock(&self.state, "plugin.spawn");
        let Some(job) = state.jobs.get(&id) else { return Vec::new() };
        let (start, batches, exit) = {
            let mut pending = poison::lock(&job.pending, "plugin.spawn.output");
            pending.notified = false;
            (pending.start.take(), std::mem::take(&mut pending.batches), pending.exit.take())
        };
        let mut events = Vec::with_capacity(3);
        if let Some(start) = start {
            events.push(ProcessEvent::SpawnStarted(id, start));
        }
        if !batches.is_empty() {
            events.push(ProcessEvent::Lines(id, batches));
        }
        if let Some(exit) = exit {
            let job = state.jobs.remove(&id).expect("the finished job was just read");
            let _ = job.thread.join();
            events.push(ProcessEvent::SpawnExited(id, exit));
        } else {
            job.wake();
        }
        events
    }
}

impl Drop for Spawns {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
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
                self.started(Err(IoFailure::new("cancelled")));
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
            self.started(child.as_ref().map(|_| ()).map_err(IoFailure::from_error));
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
            let mut wait = self.deliver_ready();
            if stdout.is_none() && stderr.is_none() {
                if let Some(status) = group.try_wait()? {
                    return Ok(result(status, None));
                }
                wait = Some(wait.map_or(POLL_INTERVAL, |wait| wait.min(POLL_INTERVAL)));
            }
            let readable = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut pipes = [
                readable(self.wake.as_raw_fd()),
                readable(fd_of(stdout.as_ref())),
                readable(fd_of(stderr.as_ref())),
            ];
            wait_pipes(&mut pipes, wait)?;
            if pipes[0].revents != 0 {
                while (&self.wake).read(&mut bytes).is_ok_and(|read| read > 0) {}
                if self.cancelled.load(Ordering::Acquire) {
                    continue;
                }
            }
            self.deliver_ready();
            if pipes[1].revents != 0 {
                self.read(&mut stdout, OutputStream::Stdout, &mut bytes)?;
            }
            if pipes[2].revents != 0 {
                self.read(&mut stderr, OutputStream::Stderr, &mut bytes)?;
            }
        }
    }

    fn started(&self, start: Result<(), IoFailure>) {
        let mut pending = poison::lock(&self.pending, "plugin.spawn.output");
        pending.start = Some(start);
        self.notify(&mut pending);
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
        let now = clock::machine_now().saturating_duration_since(self.started);
        let mut pending = poison::lock(&self.pending, "plugin.spawn.output");
        if read == 0 {
            pending.output.close(stream, now);
            *pipe = None;
        } else {
            pending.output.read(stream, &bytes[..read], now);
        }
        Ok(())
    }

    fn deliver_ready(&self) -> Option<Duration> {
        let mut pending = poison::lock(&self.pending, "plugin.spawn.output");
        if pending.notified {
            return None;
        }
        let now = clock::machine_now().saturating_duration_since(self.started);
        pending.batches = pending.output.take_ready(now, false);
        if pending.batches.is_empty() {
            pending.output.next().map(|due| due.saturating_sub(now))
        } else {
            self.notify(&mut pending);
            None
        }
    }

    fn finished(&self, exit: io::Result<SpawnExit>) {
        let mut pending = poison::lock(&self.pending, "plugin.spawn.output");
        let now = clock::machine_now().saturating_duration_since(self.started);
        let batches = pending.output.take_ready(now, true);
        pending.batches.extend(batches);
        pending.exit = Some(exit.unwrap_or_else(|error| SpawnExit {
            reason: Some("error"),
            error: Some(error.to_string()),
            ..SpawnExit::default()
        }));
        self.notify(&mut pending);
    }

    fn notify(&self, pending: &mut Pending) {
        if !pending.notified {
            pending.notified = true;
            let _ = self.sender.send(ToWorker::SpawnReady(self.id));
        }
    }
}

fn result(status: ExitStatus, reason: Option<&'static str>) -> SpawnExit {
    SpawnExit { exit_code: status.code(), signal: status.signal(), reason, error: None }
}
