use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_lua::host::{EXEC_WORKERS, Exec, ExecId, ExecResult, IoFailure, PluginIdentity};
use muster_lua::spawn_output::StdoutMatch;

use super::{ToWorker, WorkerSender};
use crate::kill::kill_groups;
use crate::{clock, pty};

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(25);
const TERM_GRACE: Duration = Duration::from_secs(2);
const KILL_WITHIN: Duration = Duration::from_secs(1);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(2);
const LOGIN_CAPTURE_BYTES: usize = 1024 * 1024;
const LOGIN_MARKER: &[u8] = b"\0muster-login-environment\0";
const LOGIN_CAPTURE: &str = "printf '\\000muster-login-environment\\000'; exec /usr/bin/env -0";

pub(super) type Environment = Vec<(OsString, OsString)>;

pub(super) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    environment: Mutex<Arc<Environment>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    queued: VecDeque<(PluginIdentity, Job)>,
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
    matcher: Option<StdoutMatch>,
    environment: Arc<Environment>,
    accepted: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Pool {
    pub(super) fn start(sender: &WorkerSender) -> Self {
        let shared = Arc::new(Shared::default());
        let mut workers = Vec::with_capacity(EXEC_WORKERS);
        for worker in 0..EXEC_WORKERS {
            let shared = Arc::clone(&shared);
            let sender = sender.clone();
            match thread::Builder::new().name(format!("plugin-exec-{worker}")).spawn(move || {
                while let Some((plugin, mut job)) = shared.next() {
                    log::info("plugin.exec.started", exec_fields(&plugin, job.id));
                    let result = execute(&mut job);
                    log_exec_ended(&plugin, job.id, &result);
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
        Self { shared, workers, environment: Mutex::new(Arc::new(login_environment())) }
    }

    pub(super) fn set_environment(&self, environment: Environment) {
        *poison::lock(&self.environment, "plugin.exec.environment") = Arc::new(environment);
    }

    pub(super) fn environment(&self) -> Arc<Environment> {
        Arc::clone(&poison::lock(&self.environment, "plugin.exec.environment"))
    }

    pub(super) fn submit(
        &self,
        plugin: &PluginIdentity,
        id: ExecId,
        request: Exec,
    ) -> Result<(), IoFailure> {
        let matcher = request.pattern.as_deref().map(StdoutMatch::new).transpose()?;
        if self.workers.is_empty() {
            return Err(IoFailure::new("exec_unavailable"));
        }
        let environment = self.environment();
        let mut state = poison::lock(&self.shared.state, "plugin.exec");
        if !state.has_room(plugin, request.concurrency, self.workers.len()) {
            return Err(IoFailure::new("exec_limit"));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        state
            .active
            .insert(id, Active { plugin: plugin.clone(), cancelled: Arc::clone(&cancelled) });
        state.queued.push_back((
            plugin.clone(),
            Job { id, request, matcher, environment, accepted: clock::machine_now(), cancelled },
        ));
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

impl State {
    fn has_room(&self, plugin: &PluginIdentity, concurrency: usize, workers: usize) -> bool {
        self.active.len() < workers
            && self
                .active
                .values()
                .filter(|job| &job.plugin == plugin && !job.cancelled.load(Ordering::Acquire))
                .count()
                < concurrency
    }
}

impl Shared {
    fn next(&self) -> Option<(PluginIdentity, Job)> {
        let state = poison::lock(&self.state, "plugin.exec");
        let mut state = self
            .ready
            .wait_while(state, |state| state.queued.is_empty() && !state.stopping)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.queued.pop_front()
    }
}

fn exec_fields(plugin: &PluginIdentity, id: ExecId) -> BTreeMap<String, String> {
    let source = plugin.source.split(':').next().unwrap_or_default();
    fields! { "plugin" => plugin.name, "source" => source, "exec_id" => id }
}

fn log_exec_ended(plugin: &PluginIdentity, id: ExecId, result: &ExecResult) {
    let mut record = exec_fields(plugin, id);
    record.insert("duration_ms".into(), result.duration_ms.to_string());
    if result.timed_out {
        let mut timeout = record.clone();
        timeout.extend(fields! {
            "impact" => "the exec could not finish before its deadline",
            "check" => "the program's runtime and the exec timeout",
        });
        log::warn("plugin.exec.timeout", timeout);
    }
    record.insert("ok".into(), result.ok().to_string());
    if let Some(exit_code) = result.exit_code {
        record.insert("exit_code".into(), exit_code.to_string());
    }
    if let Some(signal) = result.signal {
        record.insert("signal".into(), signal.to_string());
    }
    if let Some(failure) = &result.failure {
        record.insert("reason".into(), failure.reason.into());
    }
    log::info("plugin.exec.ended", record);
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

pub(super) fn login_environment() -> Environment {
    let inherited: Environment = std::env::vars_os().collect();
    resolve_login(&inherited).unwrap_or(inherited)
}

fn resolve_login(inherited: &[(OsString, OsString)]) -> Option<Environment> {
    let shell = pty::default_shell(inherited);
    let mut capture = Job {
        id: 0,
        request: Exec {
            argv: vec![shell, "-l".to_owned(), "-c".to_owned(), LOGIN_CAPTURE.to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            stdin: Vec::new(),
            pattern: None,
            timeout: LOGIN_TIMEOUT,
            max_output_bytes: LOGIN_CAPTURE_BYTES,
            concurrency: 1,
        },
        matcher: None,
        environment: Arc::new(inherited.to_vec()),
        accepted: clock::machine_now(),
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let result = execute(&mut capture);
    if !result.ok() || result.stdout_truncated {
        return None;
    }
    parse_environment(&result.stdout)
}

fn parse_environment(stdout: &[u8]) -> Option<Environment> {
    // Login profiles sometimes print notices. Read only the NUL-framed env output.
    let start = stdout.windows(LOGIN_MARKER.len()).rposition(|part| part == LOGIN_MARKER)?;
    let entries = stdout[start + LOGIN_MARKER.len()..].strip_suffix(b"\0")?;
    entries
        .split(|byte| *byte == 0)
        .map(|entry| {
            let split = entry.iter().position(|byte| *byte == b'=').filter(|split| *split > 0)?;
            let key = OsString::from_vec(entry[..split].to_vec());
            let value = OsString::from_vec(entry[split + 1..].to_vec());
            Some((key, value))
        })
        .collect()
}

fn execute(job: &mut Job) -> ExecResult {
    let mut result = ExecResult::default();
    match run(job, &mut result) {
        Ok(Some(status)) => {
            result.exit_code = status.code();
            result.signal = status.signal();
        }
        Ok(None) => {}
        Err(error) => result.failure = Some(IoFailure::from(error)),
    }
    result.matched = job.matcher.as_ref().map(StdoutMatch::matched);
    result.duration_ms = u64::try_from(job.accepted.elapsed().as_millis()).unwrap_or(u64::MAX);
    result
}

pub(super) fn command(
    argv: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
    environment: &Environment,
) -> Command {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .env_clear()
        .envs(environment.iter().map(|(key, value)| (key, value)))
        .envs(env)
        .process_group(0);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
}

fn run(job: &mut Job, result: &mut ExecResult) -> io::Result<Option<ExitStatus>> {
    if job.cancelled.load(Ordering::Acquire) {
        result.failure = Some(IoFailure::new("cancelled"));
        return Ok(None);
    }
    let deadline = job.accepted + job.request.timeout;
    if clock::machine_now() >= deadline {
        result.timed_out = true;
        return Ok(None);
    }

    let request = &job.request;
    let mut command =
        command(&request.argv, request.cwd.as_deref(), &request.env, &job.environment);
    command
        .stdin(if request.stdin.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = Group::new(command.spawn()?);
    let mut stdin = group.child.stdin.take();
    let mut stdout = group.child.stdout.take();
    let mut stderr = group.child.stderr.take();
    for fd in [fd_of(stdin.as_ref()), fd_of(stdout.as_ref()), fd_of(stderr.as_ref())]
        .into_iter()
        .filter(|fd| *fd >= 0)
    {
        nonblocking(fd)?;
    }
    let mut input = request.stdin.as_slice();
    let mut buffer = [0; 8192];
    loop {
        if job.cancelled.load(Ordering::Acquire) {
            group.terminate();
            result.failure = Some(IoFailure::new("cancelled"));
            break;
        }
        if clock::machine_now() >= deadline {
            group.kill();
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
            job.matcher.as_mut(),
        )?;
        recv_output(
            &mut stderr,
            &mut buffer,
            request.max_output_bytes,
            &mut result.stderr,
            &mut result.stderr_truncated,
            None,
        )?;
        if stdout.is_none()
            && stderr.is_none()
            && stdin.is_none()
            && let Some(status) = group.try_wait()?
        {
            return Ok(Some(status));
        }
        let mut pipes = [
            libc::pollfd { fd: fd_of(stdin.as_ref()), events: libc::POLLOUT, revents: 0 },
            libc::pollfd { fd: fd_of(stdout.as_ref()), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: fd_of(stderr.as_ref()), events: libc::POLLIN, revents: 0 },
        ];
        wait_pipes(
            &mut pipes,
            Some(POLL_INTERVAL.min(deadline.saturating_duration_since(clock::machine_now()))),
        )?;
    }
    drop((stdin, stdout, stderr));
    group.wait().map(Some)
}

pub(super) fn fd_of(pipe: Option<&impl AsRawFd>) -> libc::c_int {
    pipe.map_or(-1, AsRawFd::as_raw_fd)
}

pub(super) fn nonblocking(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: the caller holds the pipe descriptor open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is still open and the flags came from F_GETFL.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn wait_pipes(pipes: &mut [libc::pollfd], wait: Option<Duration>) -> io::Result<()> {
    let wait_ms = wait.map_or(-1, |wait| {
        libc::c_int::try_from(wait.as_millis().max(1)).unwrap_or(libc::c_int::MAX)
    });
    let count = libc::nfds_t::try_from(pipes.len()).expect("a short array of pollfds");
    // SAFETY: poll receives the whole array, and -1 entries are ignored.
    let result = unsafe { libc::poll(pipes.as_mut_ptr(), count, wait_ms) };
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
    matcher: Option<&mut StdoutMatch>,
) -> io::Result<()> {
    let Some(reads) = pipe else { return Ok(()) };
    match reads.read(buffer) {
        Ok(0) => {
            if let Some(matcher) = matcher {
                matcher.close();
            }
            *pipe = None;
        }
        Ok(count) => {
            if let Some(matcher) = matcher {
                matcher.read(&buffer[..count]);
            }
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

pub(super) struct Group {
    pub(super) child: Child,
    reaped: bool,
}

impl Group {
    pub(super) fn new(child: Child) -> Self {
        Self { child, reaped: false }
    }

    fn id(&self) -> i32 {
        i32::try_from(self.child.id()).expect("the OS supplied the PID")
    }

    /// Kills the group, whose leader is not reaped until this has sent its last signal.
    fn kill(&self) {
        kill_groups(&[self.id()], KILL_WITHIN, "a plugin's command");
    }

    pub(super) fn terminate(&self) {
        pty::terminate_group(self.id());
        thread::sleep(TERM_GRACE);
        self.kill();
    }

    pub(super) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        self.reaped = status.is_some();
        Ok(status)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.reaped {
            self.kill();
            let _ = self.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kill::testing;
    use muster_lua::host::PluginId;

    #[test]
    fn a_command_that_runs_out_of_time_takes_a_child_its_first_kill_missed_with_it() {
        testing::first_kill_reaches_the_leader_alone();
        let mut job = Job {
            id: 0,
            request: Exec {
                argv: ["/bin/sh", "-c", testing::STUBBORN].map(str::to_owned).to_vec(),
                cwd: None,
                env: BTreeMap::new(),
                stdin: Vec::new(),
                pattern: None,
                timeout: Duration::from_secs(1),
                max_output_bytes: 64,
                concurrency: 1,
            },
            matcher: None,
            environment: Arc::new(std::env::vars_os().collect()),
            accepted: clock::machine_now(),
            cancelled: Arc::default(),
        };
        let result = execute(&mut job);
        assert!(result.timed_out);
        let child = String::from_utf8(result.stdout).expect("a pid").trim().parse();
        testing::assert_gone(child.expect("the command said its child's pid in time"));
    }

    #[test]
    fn a_canceled_command_takes_a_child_its_first_kill_missed_with_it() {
        testing::first_kill_reaches_the_leader_alone();
        let (leader, child) = testing::stubborn();
        let mut group = Group::new(leader);
        group.terminate();
        testing::assert_gone(child);
        group.wait().expect("the leader is reaped");
    }

    #[test]
    fn a_command_given_up_on_takes_a_child_its_first_kill_missed_with_it() {
        testing::first_kill_reaches_the_leader_alone();
        let (leader, child) = testing::stubborn();
        drop(Group::new(leader));
        testing::assert_gone(child);
    }

    #[test]
    fn exec_cancellation_releases_plugin_capacity_before_the_worker() {
        let plugin = PluginIdentity::named(PluginId::new("subject").unwrap());
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut state = State::default();
        state
            .active
            .insert(0, Active { plugin: plugin.clone(), cancelled: Arc::clone(&cancelled) });
        assert!(!state.has_room(&plugin, 1, 2));
        cancelled.store(true, Ordering::Release);
        assert!(state.has_room(&plugin, 1, 2));
        assert!(!state.has_room(&plugin, 1, 1));
    }
}
