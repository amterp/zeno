use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{EXEC_WORKERS, Exec, ExecId, ExecResult, IoFailure, PluginIdentity};

use super::{ToWorker, WorkerSender};

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const TERM_GRACE: Duration = Duration::from_secs(2);

pub(super) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    queued: VecDeque<Job>,
    active: HashMap<ExecId, Active>,
    stopping: bool,
}

struct Active {
    plugin: PluginIdentity,
    cancelled: Arc<AtomicBool>,
}

struct Job {
    id: ExecId,
    request: Exec,
    accepted: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Pool {
    pub(super) fn start(sender: WorkerSender) -> Self {
        let shared = Arc::new(Shared::default());
        let mut workers = Vec::with_capacity(EXEC_WORKERS);
        for worker in 0..EXEC_WORKERS {
            let shared = Arc::clone(&shared);
            let sender = sender.clone();
            match thread::Builder::new().name(format!("plugin-exec-{worker}")).spawn(move || {
                while let Some(job) = shared.next() {
                    let result = execute(&job);
                    let _ = sender.send(ToWorker::ExecFinished { id: job.id, result });
                }
            }) {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    log::warn("plugin.exec.no_worker", fields! { "error" => error });
                    break;
                }
            }
        }
        Self { shared, workers }
    }

    pub(super) fn submit(
        &self,
        plugin: &PluginIdentity,
        id: ExecId,
        request: Exec,
    ) -> Result<(), IoFailure> {
        if self.workers.is_empty() {
            return Err(IoFailure::new("exec_unavailable"));
        }
        let mut state = poison::lock(&self.shared.state, "plugin.exec");
        let active = state.active.values().filter(|job| &job.plugin == plugin).count();
        if active >= request.concurrency || state.active.len() >= self.workers.len() {
            return Err(IoFailure::new("exec_limit"));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        state
            .active
            .insert(id, Active { plugin: plugin.clone(), cancelled: Arc::clone(&cancelled) });
        state.queued.push_back(Job { id, request, accepted: Instant::now(), cancelled });
        self.shared.ready.notify_one();
        Ok(())
    }

    pub(super) fn cancel(&self, id: ExecId) {
        let state = poison::lock(&self.shared.state, "plugin.exec");
        if let Some(job) = state.active.get(&id) {
            job.cancelled.store(true, Ordering::Release);
        }
    }

    pub(super) fn finished(&self, id: ExecId) {
        poison::lock(&self.shared.state, "plugin.exec").active.remove(&id);
    }
}

impl Shared {
    fn next(&self) -> Option<Job> {
        let state = poison::lock(&self.state, "plugin.exec");
        let mut state = self
            .ready
            .wait_while(state, |state| state.queued.is_empty() && !state.stopping)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.queued.pop_front()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut state = poison::lock(&self.shared.state, "plugin.exec");
            state.stopping = true;
            state.queued.clear();
            for job in state.active.values() {
                job.cancelled.store(true, Ordering::Release);
            }
        }
        self.shared.ready.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn execute(job: &Job) -> ExecResult {
    let mut result = ExecResult::default();
    match run(job, &mut result) {
        Ok(Some(status)) => {
            result.exit_code = status.code();
            result.signal = status.signal();
            result.ok = status.success() && !result.timed_out && result.failure.is_none();
        }
        Ok(None) => {}
        Err(error) => result.failure = Some(IoFailure::from_io(error)),
    }
    result.duration_ms = u64::try_from(job.accepted.elapsed().as_millis()).unwrap_or(u64::MAX);
    result
}

fn run(job: &Job, result: &mut ExecResult) -> io::Result<Option<ExitStatus>> {
    if job.cancelled.load(Ordering::Acquire) {
        result.failure = Some(IoFailure::new("cancelled"));
        return Ok(None);
    }
    let deadline = job.accepted + job.request.timeout;
    if Instant::now() >= deadline {
        result.timed_out = true;
        return Ok(None);
    }

    let request = &job.request;
    let mut command = Command::new(&request.argv[0]);
    command
        .args(&request.argv[1..])
        .envs(&request.env)
        .process_group(0)
        .stdin(if request.stdin.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &request.cwd {
        command.current_dir(cwd);
    }
    let mut group = Group::new(command.spawn()?);
    let mut stdin = group.child.stdin.take();
    let mut stdout = group.child.stdout.take();
    let mut stderr = group.child.stderr.take();
    for fd in [fd_of(&stdin), fd_of(&stdout), fd_of(&stderr)].into_iter().filter(|fd| *fd >= 0) {
        nonblocking(fd)?;
    }
    let mut input = request.stdin.as_slice();
    let mut buffer = [0; 8192];
    loop {
        if job.cancelled.load(Ordering::Acquire) {
            group.signal(libc::SIGTERM);
            thread::sleep(TERM_GRACE);
            group.signal(libc::SIGKILL);
            result.failure = Some(IoFailure::new("cancelled"));
            break;
        }
        if Instant::now() >= deadline {
            group.signal(libc::SIGKILL);
            result.timed_out = true;
            break;
        }
        send_input(&mut stdin, &mut input)?;
        recv_output(
            &mut stdout,
            &mut buffer,
            request.max_output_bytes,
            &mut result.stdout,
            &mut result.stdout_truncated,
        )?;
        recv_output(
            &mut stderr,
            &mut buffer,
            request.max_output_bytes,
            &mut result.stderr,
            &mut result.stderr_truncated,
        )?;
        if stdout.is_none()
            && stderr.is_none()
            && stdin.is_none()
            && let Some(status) = group.try_wait()?
        {
            return Ok(Some(status));
        }
        let mut pipes = [
            libc::pollfd { fd: fd_of(&stdin), events: libc::POLLOUT, revents: 0 },
            libc::pollfd { fd: fd_of(&stdout), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd_of(&stderr), events: libc::POLLIN, revents: 0 },
        ];
        wait_pipes(
            &mut pipes,
            POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
        )?;
    }
    drop((stdin, stdout, stderr));
    group.wait().map(Some)
}

fn fd_of(pipe: &Option<impl AsRawFd>) -> libc::c_int {
    pipe.as_ref().map_or(-1, AsRawFd::as_raw_fd)
}

fn nonblocking(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: the caller holds the pipe descriptor open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn wait_pipes(pipes: &mut [libc::pollfd; 3], wait: Duration) -> io::Result<()> {
    // SAFETY: poll receives the whole array, and -1 entries are ignored.
    let result =
        unsafe { libc::poll(pipes.as_mut_ptr(), 3, wait.as_millis().max(1) as libc::c_int) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

fn send_input(pipe: &mut Option<impl Write>, input: &mut &[u8]) -> io::Result<()> {
    let Some(writes) = pipe else { return Ok(()) };
    match writes.write(input) {
        Ok(count) if count > 0 && count < input.len() => *input = &input[count..],
        Ok(_) => *pipe = None,
        Err(error) => match error.kind() {
            io::ErrorKind::BrokenPipe => *pipe = None,
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => {}
            _ => return Err(error),
        },
    }
    Ok(())
}

fn recv_output(
    pipe: &mut Option<impl Read>,
    buffer: &mut [u8],
    max_bytes: usize,
    output: &mut Vec<u8>,
    truncated: &mut bool,
) -> io::Result<()> {
    let Some(reads) = pipe else { return Ok(()) };
    match reads.read(buffer) {
        Ok(0) => *pipe = None,
        Ok(count) => {
            let kept_bytes = count.min(max_bytes.saturating_sub(output.len()));
            output.extend_from_slice(&buffer[..kept_bytes]);
            *truncated |= kept_bytes < count;
        }
        Err(error)
            if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

struct Group {
    child: Child,
    reaped: bool,
}

impl Group {
    fn new(child: Child) -> Self {
        Self { child, reaped: false }
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: process_group(0) made this group. Its leader is held until the last signal.
        unsafe { libc::killpg(self.child.id() as libc::pid_t, signal) };
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        self.reaped = status.is_some();
        Ok(status)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.reaped {
            self.signal(libc::SIGKILL);
            let _ = self.wait();
        }
    }
}
