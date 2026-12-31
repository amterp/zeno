use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_lua::host::{EXEC_WORKERS, Exec, ExecId, ExecResult, IoFailure, PluginIdentity};
use zeno_lua::spawn_output::StdoutMatch;

use super::{ToWorker, WorkerSender};
use crate::kill::kill_groups;
use crate::{clock, pty};

/// How many of the workers are kept for plugins that have no program running, so that one plugin's
/// stuck programs leave the others room.
const KEPT_FOR_IDLE: usize = 2;
/// How many programs of one plugin may wait their turn.
const MAX_WAITING: usize = 256;

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(25);
const TERM_GRACE: Duration = Duration::from_secs(2);
const KILL_WITHIN: Duration = Duration::from_secs(1);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Where the programs a person runs from a terminal often live when launchd's PATH, or a login
/// profile that sets PATH only in an interactive shell, leaves them out. `~` is the daemon's home.
const USUAL_BINS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "~/.local/bin"];
const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const LOGIN_CAPTURE_BYTES: usize = 1024 * 1024;
const LOGIN_MARKER: &[u8] = b"\0zeno-login-environment\0";
const LOGIN_CAPTURE: &str = "printf '\\000zeno-login-environment\\000'; exec /usr/bin/env -0";

pub(super) type Environment = Vec<(OsString, OsString)>;

pub(super) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
    login: Arc<Login>,
    probe: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
}

/// The environment programs run with. Until the login probe a daemon starts with has answered,
/// a program waits for it rather than starting with a PATH that may lack it, which the probe
/// bounds by `LOGIN_TIMEOUT`.
pub(super) struct Login {
    settled: Mutex<Settled>,
    answered: Condvar,
}

struct Settled {
    environment: Arc<Environment>,
    probing: bool,
    /// Whether a probe has replaced the fallback, so the startup probe yields to a reload's,
    /// which read the profile later.
    probed: bool,
}

impl Login {
    pub(super) fn environment(&self) -> Arc<Environment> {
        let settled = poison::lock(&self.settled, "plugin.exec.environment");
        let settled = self
            .answered
            .wait_while(settled, |settled| settled.probing)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&settled.environment)
    }

    fn answer(&self, resolved: Option<Environment>, from_reload: bool) {
        let mut settled = poison::lock(&self.settled, "plugin.exec.environment");
        if let Some(resolved) = resolved.filter(|_| from_reload || !settled.probed) {
            settled.environment = Arc::new(resolved);
            settled.probed = true;
        }
        settled.probing = false;
        self.answered.notify_all();
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    /// What waits its turn, oldest first.
    waiting: VecDeque<(PluginIdentity, Job)>,
    running: HashMap<ExecId, Running>,
    workers: usize,
    stopping: bool,
}

struct Running {
    plugin: PluginIdentity,
    cancelled: Arc<AtomicBool>,
}

struct Job {
    id: ExecId,
    request: Exec,
    matcher: Option<StdoutMatch>,
    environment: Arc<Environment>,
    started: Instant,
    cancelled: Arc<AtomicBool>,
}

impl Pool {
    pub(super) fn start(sender: &WorkerSender) -> Self {
        let inherited: Environment = std::env::vars_os().collect();
        let login = Arc::new(Login {
            settled: Mutex::new(Settled {
                environment: Arc::new(with_usual_bins(inherited.clone())),
                probing: true,
                probed: false,
            }),
            answered: Condvar::new(),
        });
        let probe = probe_login_in_background(inherited, &login);
        let shared = Arc::new(Shared::default());
        let mut workers = Vec::with_capacity(EXEC_WORKERS);
        for worker in 0..EXEC_WORKERS {
            let shared = Arc::clone(&shared);
            let sender = sender.clone();
            let login = Arc::clone(&login);
            match thread::Builder::new().name(format!("plugin-exec-{worker}")).spawn(move || {
                while let Some((plugin, mut job)) = shared.next() {
                    log::info("plugin.exec.started", exec_fields(&plugin, job.id));
                    job.environment = login.environment();
                    // Neither the wait for its turn nor the login shell's counts toward its limit.
                    job.started = clock::machine_now();
                    let result = execute(&mut job);
                    shared.ended(job.id);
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
        poison::lock(&shared.state, "plugin.exec").workers = workers.len();
        shared.ready.notify_all();
        Self { shared, workers, login, probe }
    }

    pub(super) fn set_environment(&self, environment: Environment) {
        self.login.answer(Some(environment), true);
    }

    pub(super) fn login(&self) -> Arc<Login> {
        Arc::clone(&self.login)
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
        let job = Job {
            id,
            request,
            matcher,
            // The worker fills it in, once the login probe has answered.
            environment: Arc::default(),
            started: clock::machine_now(),
            cancelled: Arc::default(),
        };
        poison::lock(&self.shared.state, "plugin.exec").add(plugin, job)?;
        self.shared.ready.notify_one();
        Ok(())
    }

    pub(super) fn cancel(&self, ids: &[ExecId]) {
        poison::lock(&self.shared.state, "plugin.exec").cancel(ids);
        // A plugin may run others at once, before those of its that were cancelled have ended.
        self.shared.ready.notify_all();
    }
}

impl State {
    fn add(&mut self, plugin: &PluginIdentity, job: Job) -> Result<(), IoFailure> {
        if self.waiting.iter().filter(|(waits, _)| waits == plugin).count() >= MAX_WAITING {
            return Err(IoFailure::new("exec_limit"));
        }
        self.waiting.push_back((plugin.clone(), job));
        Ok(())
    }

    /// Forgets those that wait and marks those that run, in one step: a plugin turned off must not
    /// have one that waits start in the place of one just cancelled.
    fn cancel(&mut self, ids: &[ExecId]) {
        self.waiting.retain(|(_, job)| !ids.contains(&job.id));
        for id in ids {
            if let Some(job) = self.running.get(id) {
                job.cancelled.store(true, Ordering::Release);
            }
        }
    }

    /// Whether a program of `plugin`, which may run `concurrency` at once, may start now.
    fn has_room(&self, plugin: &PluginIdentity, concurrency: usize) -> bool {
        let own = || self.running.values().filter(|job| &job.plugin == plugin);
        let not_cancelled = own().filter(|job| !job.cancelled.load(Ordering::Acquire)).count();
        let kept = if own().next().is_some() { KEPT_FOR_IDLE } else { 0 };
        self.running.len() + kept < self.workers && not_cancelled < concurrency
    }

    /// Starts the program that has waited longest among those with room.
    fn start(&mut self) -> Option<(PluginIdentity, Job)> {
        let at = self
            .waiting
            .iter()
            .position(|(plugin, job)| self.has_room(plugin, job.request.concurrency))?;
        let (plugin, job) = self.waiting.remove(at)?;
        let running = Running { plugin: plugin.clone(), cancelled: Arc::clone(&job.cancelled) };
        self.running.insert(job.id, running);
        Some((plugin, job))
    }
}

impl Shared {
    fn next(&self) -> Option<(PluginIdentity, Job)> {
        let mut state = poison::lock(&self.state, "plugin.exec");
        while !state.stopping {
            if let Some(started) = state.start() {
                return Some(started);
            }
            state = poison::recover(self.ready.wait(state), "plugin.exec");
        }
        None
    }

    fn ended(&self, id: ExecId) {
        poison::lock(&self.state, "plugin.exec").running.remove(&id);
        // Whichever worker is free may be asked for what waited behind this one.
        self.ready.notify_all();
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
            state.waiting.clear();
            for job in state.running.values() {
                job.cancelled.store(true, Ordering::Release);
            }
        }
        self.shared.ready.notify_all();
        // The login shell's process group would outlive a daemon that stopped without it, and
        // a worker waiting for its answer would hold up the stop.
        let probe = self.probe.take().map(|(probe, cancelled)| {
            cancelled.store(true, Ordering::Release);
            probe
        });
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        if let Some(probe) = probe {
            let _ = probe.join();
        }
    }
}

/// The login shell's environment, or the daemon's own when the shell fails or takes longer
/// than `LOGIN_TIMEOUT`, with `USUAL_BINS` and Zeno's `bin` at the end of its PATH.
pub(super) fn login_environment() -> Environment {
    let inherited: Environment = std::env::vars_os().collect();
    with_usual_bins(resolve_login(&inherited, Arc::default()).unwrap_or(inherited))
}

/// A daemon starting must not wait on a login profile, which can take seconds, before its
/// plugins load.
fn probe_login_in_background(
    inherited: Environment,
    login: &Arc<Login>,
) -> Option<(JoinHandle<()>, Arc<AtomicBool>)> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let probe = {
        let login = Arc::clone(login);
        let cancelled = Arc::clone(&cancelled);
        move || {
            let started = clock::machine_now();
            let resolved = resolve_login(&inherited, cancelled);
            let duration_ms = started.elapsed().as_millis().to_string();
            if resolved.is_some() {
                log::info("plugin.exec.login_resolved", fields! { "duration_ms" => duration_ms });
            } else {
                log::warn(
                    "plugin.exec.login_unresolved",
                    fields! {
                        "duration_ms" => duration_ms,
                        "impact" => "plugins run programs with the PATH the daemon was started \
                                     with, and the usual program directories added to it",
                        "check" => "that the login shell starts within two seconds and exits 0",
                    },
                );
            }
            login.answer(resolved.map(with_usual_bins), false);
        }
    };
    match thread::Builder::new().name("plugin-exec-login".into()).spawn(probe) {
        Ok(probe) => Some((probe, cancelled)),
        Err(error) => {
            log::warn(
                "plugin.exec.login_unprobed",
                fields! {
                    "error" => error,
                    "impact" => "plugins run programs with the PATH the daemon was started \
                                 with, and the usual program directories added to it",
                },
            );
            login.answer(None, false);
            None
        }
    }
}

/// Adds to the end of PATH each of `USUAL_BINS` and Zeno's own `bin` that exists and PATH
/// lacks, so a probe that failed, or a profile that sets PATH only for interactive shells,
/// still finds what a terminal pane would.
fn with_usual_bins(mut environment: Environment) -> Environment {
    let variable = |name: &str| {
        environment.iter().find(|(key, _)| key == name).and_then(|(_, value)| value.to_str())
    };
    let home = variable("HOME").map(str::to_owned);
    let zeno_bin = zeno_daemon_proto::install::zeno_home(|name| variable(name).map(str::to_owned))
        .map(|zeno_home| zeno_home.join("bin"));
    let path = environment.iter().find(|(key, _)| key == "PATH").map(|(_, path)| path.clone());
    // With no PATH a program is looked for where the OS would look for it.
    let path = path.unwrap_or_else(|| OsString::from(DEFAULT_PATH));
    let mut directories: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let usual = USUAL_BINS.iter().filter_map(|bin| match bin.strip_prefix("~/") {
        Some(rest) => home.as_deref().map(|home| Path::new(home).join(rest)),
        None => Some(PathBuf::from(bin)),
    });
    for bin in usual.chain(zeno_bin) {
        if !directories.contains(&bin) && bin.is_dir() {
            directories.push(bin);
        }
    }
    if let Ok(joined) = std::env::join_paths(directories) {
        environment.retain(|(key, _)| key != "PATH");
        environment.push((OsString::from("PATH"), joined));
    }
    environment
}

/// Says which program could not start and where the daemon looked for it, since the OS error
/// alone, such as "No such file or directory", names neither.
pub(super) fn launch_error(
    error: &io::Error,
    argv: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
    environment: &Environment,
) -> io::Error {
    let program = &argv[0];
    let cause = format!("could not start `{program}`: {error}");
    // A script whose #! interpreter is missing fails with NotFound, as if it were missing itself.
    let script = if error.kind() == io::ErrorKind::NotFound {
        "; if it is a script, the interpreter on its #! line may be missing"
    } else {
        ""
    };
    let explained = if let Some(cwd) = cwd.filter(|cwd| !Path::new(cwd).is_dir()) {
        format!("{cause}; the working directory {cwd} is not a directory")
    } else if !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) {
        cause
    } else if program.contains('/') {
        let exists = Path::new(cwd.unwrap_or_default()).join(program).is_file();
        if exists { format!("{cause}{script}") } else { cause }
    } else {
        let path = env.get("PATH").map(OsStr::new).or_else(|| {
            environment.iter().find(|(key, _)| key == "PATH").map(|(_, path)| path.as_os_str())
        });
        let searched = path.map_or_else(|| "unset".into(), OsStr::to_string_lossy);
        match path.and_then(|path| file_on_path(program, path, cwd)) {
            Some(found) => {
                format!("{cause}; it is {}{script}. PATH is {searched}", found.display())
            }
            None => format!("{cause}; no directory on PATH holds it. PATH is {searched}"),
        }
    };
    io::Error::new(error.kind(), explained)
}

/// Where the OS would find `program` on `path`, which looks in an empty or relative entry
/// from the program's working directory.
fn file_on_path(program: &str, path: &OsStr, cwd: Option<&str>) -> Option<PathBuf> {
    let base = Path::new(cwd.unwrap_or_default());
    std::env::split_paths(path)
        .map(|directory| base.join(directory).join(program))
        .find(|candidate| candidate.is_file())
}

fn resolve_login(
    inherited: &[(OsString, OsString)],
    cancelled: Arc<AtomicBool>,
) -> Option<Environment> {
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
        started: clock::machine_now(),
        cancelled,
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
    result.duration_ms = u64::try_from(job.started.elapsed().as_millis()).unwrap_or(u64::MAX);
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
    let deadline = job.started + job.request.timeout;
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
    let child = command.spawn().map_err(|error| {
        launch_error(&error, &request.argv, request.cwd.as_deref(), &request.env, &job.environment)
    })?;
    let mut group = Group::new(child);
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
    use zeno_lua::host::PluginId;

    fn job(id: ExecId) -> Job {
        Job {
            id,
            request: Exec {
                argv: vec!["/usr/bin/true".to_owned()],
                cwd: None,
                env: BTreeMap::new(),
                stdin: Vec::new(),
                pattern: None,
                timeout: Duration::from_secs(1),
                max_output_bytes: 64,
                concurrency: 2,
            },
            matcher: None,
            environment: Arc::default(),
            started: clock::machine_now(),
            cancelled: Arc::default(),
        }
    }

    #[test]
    fn a_command_that_runs_out_of_time_takes_a_child_its_first_kill_missed_with_it() {
        testing::first_kill_reaches_the_leader_alone();
        let mut job = job(0);
        job.request.argv = ["/bin/sh", "-c", testing::STUBBORN].map(str::to_owned).to_vec();
        job.environment = Arc::new(std::env::vars_os().collect());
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

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("zeno-exec-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn path_of(environment: &Environment) -> Vec<PathBuf> {
        let (_, path) = environment.iter().find(|(key, _)| key == "PATH").expect("a PATH");
        std::env::split_paths(path).collect()
    }

    #[test]
    fn the_usual_bins_that_exist_join_the_end_of_path_once() {
        let home = Scratch::new("home");
        std::fs::create_dir_all(home.0.join(".local/bin")).unwrap();
        std::fs::create_dir_all(home.0.join(".zeno/bin")).unwrap();
        let local = home.0.join(".local/bin");
        let zeno = home.0.join(".zeno/bin");
        let environment = |path: &OsStr| -> Environment {
            vec![("HOME".into(), home.0.clone().into()), ("PATH".into(), path.to_owned())]
        };

        let path = path_of(&with_usual_bins(environment(OsStr::new("/usr/bin:/bin"))));
        assert_eq!(path[..2], [PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        assert_eq!(path[path.len() - 2..], [local.clone(), zeno.clone()]);

        let already = std::env::join_paths([zeno.clone(), "/bin".into(), local.clone()]).unwrap();
        let unchanged = path_of(&with_usual_bins(environment(&already)));
        assert_eq!(unchanged[..3], [zeno, "/bin".into(), local]);
        assert_eq!(unchanged.iter().filter(|bin| bin.starts_with(&home.0)).count(), 2);

        let unset = path_of(&with_usual_bins(vec![("HOME".into(), home.0.clone().into())]));
        assert_eq!(unset[..2], [PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);

        let elsewhere = Scratch::new("bare-home");
        let bare = with_usual_bins(vec![
            ("HOME".into(), elsewhere.0.clone().into()),
            ("PATH".into(), "/bin".into()),
        ]);
        assert!(path_of(&bare).iter().all(|bin| !bin.starts_with(&elsewhere.0)));
    }

    fn launched(argv: &[&str], cwd: Option<&str>, path: &OsStr) -> String {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let environment: Environment = vec![("PATH".into(), path.to_owned())];
        let error = command(&argv, cwd, &BTreeMap::new(), &environment)
            .spawn()
            .expect_err("the program does not start");
        launch_error(&error, &argv, cwd, &BTreeMap::new(), &environment).to_string()
    }

    #[test]
    fn a_program_that_cannot_start_is_named_with_where_it_was_looked_for() {
        let scratch = Scratch::new("launch");
        let script = scratch.0.join("orphaned");
        std::fs::write(&script, "#!/nonexistent/interpreter\n").unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let path = std::env::join_paths(["/nonexistent".into(), scratch.0.clone()]).unwrap();
        let shown = path.to_string_lossy().into_owned();

        let missing = launched(&["zeno-no-such-program"], None, &path);
        assert!(missing.starts_with("could not start `zeno-no-such-program`: "), "{missing}");
        assert!(missing.ends_with(&format!("no directory on PATH holds it. PATH is {shown}")));

        let orphaned = launched(&["orphaned"], None, &path);
        assert!(orphaned.contains(&format!("it is {}", script.display())), "{orphaned}");
        assert!(orphaned.contains("the interpreter on its #! line may be missing"), "{orphaned}");

        let cwd = scratch.0.to_str().unwrap();
        let relative = launched(&["orphaned"], Some(cwd), OsStr::new("/nonexistent:."));
        assert!(relative.contains("the interpreter on its #! line"), "{relative}");

        let absent = launched(&["/nonexistent/tool"], None, &path);
        assert!(absent.starts_with("could not start `/nonexistent/tool`: "), "{absent}");
        assert!(!absent.contains("PATH is") && !absent.contains("#!"), "{absent}");

        let nowhere = launched(&["/bin/sh"], Some("/nonexistent/directory"), &path);
        assert!(
            nowhere.ends_with("the working directory /nonexistent/directory is not a directory"),
            "{nowhere}"
        );
    }

    /// The state of eight workers, with `running` programs of each plugin named.
    fn busy_with(running: &[(&str, usize)]) -> State {
        let mut state = State { workers: 8, ..State::default() };
        for (plugin, count) in running {
            for _ in 0..*count {
                let id = state.running.len() as ExecId;
                let running = Running { plugin: named(plugin), cancelled: Arc::default() };
                state.running.insert(id, running);
            }
        }
        state
    }

    fn named(plugin: &str) -> PluginIdentity {
        PluginIdentity::named(PluginId::new(plugin).unwrap())
    }

    #[test]
    fn exec_cancellation_releases_plugin_capacity_before_the_worker() {
        let state = busy_with(&[("subject", 1)]);
        assert!(!state.has_room(&named("subject"), 1));
        state.running[&0].cancelled.store(true, Ordering::Release);
        assert!(state.has_room(&named("subject"), 1));
        assert!(!busy_with(&[("other", 8)]).has_room(&named("subject"), 1));
    }

    #[test]
    fn two_exec_workers_are_kept_for_plugins_with_nothing_running() {
        assert!(busy_with(&[("greedy", 5)]).has_room(&named("greedy"), 8));
        let state = busy_with(&[("greedy", 6)]);
        assert!(!state.has_room(&named("greedy"), 8));
        assert!(state.has_room(&named("other"), 8));
        assert!(busy_with(&[("greedy", 6), ("other", 1)]).has_room(&named("third"), 8));
    }

    #[test]
    fn programs_start_in_the_order_they_were_asked_for_past_a_plugin_that_has_to_wait() {
        let mut state = State { workers: 8, ..State::default() };
        for (id, plugin) in (0..).zip(["busy", "busy", "busy", "busy", "other"]) {
            state.add(&named(plugin), job(id)).unwrap();
        }
        let started = |state: &mut State| state.start().map(|(_, job)| job.id);
        assert_eq!([(); 4].map(|()| started(&mut state)), [Some(0), Some(1), Some(4), None]);
        state.running.remove(&1);
        assert_eq!([(); 2].map(|()| started(&mut state)), [Some(2), None]);
    }

    #[test]
    fn a_program_cancelled_with_the_one_it_waits_for_never_starts() {
        let mut state = State { workers: 8, ..State::default() };
        for id in [0, 1] {
            let mut one_at_a_time = job(id);
            one_at_a_time.request.concurrency = 1;
            state.add(&named("off"), one_at_a_time).unwrap();
        }
        assert_eq!(state.start().map(|(_, job)| job.id), Some(0));
        state.cancel(&[0, 1]);
        assert!(state.running[&0].cancelled.load(Ordering::Acquire));
        assert!(state.start().is_none());
    }

    #[test]
    fn a_plugin_with_too_many_programs_waiting_is_refused_and_another_is_not() {
        let mut state = State::default();
        for id in 0..MAX_WAITING as ExecId {
            state.add(&named("endless"), job(id)).unwrap();
        }
        assert_eq!(state.add(&named("endless"), job(1_000)).unwrap_err().reason, "exec_limit");
        assert!(state.add(&named("other"), job(1_001)).is_ok());
    }
}
