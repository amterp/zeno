//! Running a program: the environment it gets, its pipes, and the end of its process group.

use std::collections::BTreeMap;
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
use zeno_lua::host::{Exec, ExecResult, IoFailure};
use zeno_lua::spawn_output::StdoutMatch;

use crate::kill::kill_groups;
use crate::{clock, pty};

mod reports;

pub(crate) use reports::{Reported, Reports};

pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(25);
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

pub(crate) type Environment = Vec<(OsString, OsString)>;

/// The environment programs run with. Until the login probe a daemon starts with has answered,
/// a program waits for it rather than starting with a PATH that may lack it, which the probe
/// bounds by `LOGIN_TIMEOUT`.
pub(crate) struct Login {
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

/// Without the environment, which can hold secrets.
impl std::fmt::Debug for Login {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Login").finish_non_exhaustive()
    }
}

impl Login {
    pub(crate) fn new(inherited: Environment) -> Self {
        Self {
            settled: Mutex::new(Settled {
                environment: Arc::new(with_usual_bins(inherited)),
                probing: false,
                probed: false,
            }),
            answered: Condvar::new(),
        }
    }

    /// Has programs wait for a probe that is about to start.
    pub(crate) fn await_probe(&self) {
        poison::lock(&self.settled, "plugin.exec.environment").probing = true;
    }

    pub(crate) fn environment(&self) -> Arc<Environment> {
        let settled = poison::lock(&self.settled, "plugin.exec.environment");
        let settled = self
            .answered
            .wait_while(settled, |settled| settled.probing)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&settled.environment)
    }

    pub(crate) fn answer(&self, resolved: Option<Environment>, from_reload: bool) {
        let mut settled = poison::lock(&self.settled, "plugin.exec.environment");
        if let Some(resolved) = resolved.filter(|_| from_reload || !settled.probed) {
            settled.environment = Arc::new(resolved);
            settled.probed = true;
        }
        settled.probing = false;
        self.answered.notify_all();
    }
}

/// The login shell's environment, or the daemon's own when the shell fails or takes longer
/// than `LOGIN_TIMEOUT`, with `USUAL_BINS` and Zeno's `bin` at the end of its PATH.
pub(crate) fn login_environment() -> Environment {
    let inherited: Environment = std::env::vars_os().collect();
    with_usual_bins(resolve_login(&inherited, &|| false).unwrap_or(inherited))
}

/// A daemon starting must not wait on a login profile, which can take seconds, before its
/// plugins load.
pub(crate) fn probe_login_in_background(
    inherited: Environment,
    login: &Arc<Login>,
) -> Option<(JoinHandle<()>, Arc<AtomicBool>)> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let probe = {
        let login = Arc::clone(login);
        let cancelled = Arc::clone(&cancelled);
        move || {
            let started = clock::machine_now();
            let resolved = resolve_login(&inherited, &|| cancelled.load(Ordering::Acquire));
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
pub(crate) fn launch_error(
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
    cancelled: &dyn Fn() -> bool,
) -> Option<Environment> {
    let shell = pty::default_shell(inherited);
    let mut capture = Run {
        request: Exec {
            argv: vec![shell, "-l".to_owned(), "-c".to_owned(), LOGIN_CAPTURE.to_owned()],
            cwd: None,
            directory: None,
            env: BTreeMap::new(),
            stdin: Vec::new(),
            pattern: None,
            timeout: LOGIN_TIMEOUT,
            max_output_bytes: LOGIN_CAPTURE_BYTES,
            concurrency: 1,
            state_concurrency: None,
        },
        matcher: None,
        environment: Arc::new(inherited.to_vec()),
        started: clock::machine_now(),
    };
    let result = execute(&mut capture, cancelled);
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

/// One program to run to its end.
pub(crate) struct Run {
    pub(crate) request: Exec,
    pub(crate) matcher: Option<StdoutMatch>,
    pub(crate) environment: Arc<Environment>,
    /// When its time limit began.
    pub(crate) started: Instant,
}

/// Runs a program and waits until it ends, runs out of time, or `cancelled` says that nobody
/// wants it any more.
pub(crate) fn execute(run: &mut Run, cancelled: &dyn Fn() -> bool) -> ExecResult {
    let mut result = ExecResult::default();
    match run_to_end(run, cancelled, &mut result) {
        Ok(Some(status)) => {
            result.exit_code = status.code();
            result.signal = status.signal();
        }
        Ok(None) => {}
        Err(error) => result.failure = Some(IoFailure::from(error)),
    }
    result.matched = run.matcher.as_ref().map(StdoutMatch::matched);
    result.duration_ms = u64::try_from(run.started.elapsed().as_millis()).unwrap_or(u64::MAX);
    result
}

pub(crate) fn command(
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
    // SAFETY: the closure runs in the child between fork and exec, and sigemptyset and sigprocmask
    // are async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            // The daemon blocks SIGTERM for the thread that waits on it (`main.rs`), and std passes
            // the block on. The program would never hear that it is asked to end.
            let mut unblocked = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(unblocked.as_mut_ptr());
            if libc::sigprocmask(libc::SIG_SETMASK, unblocked.as_ptr(), std::ptr::null_mut()) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

fn run_to_end(
    run: &mut Run,
    cancelled: &dyn Fn() -> bool,
    result: &mut ExecResult,
) -> io::Result<Option<ExitStatus>> {
    if cancelled() {
        result.failure = Some(IoFailure::new("cancelled"));
        return Ok(None);
    }
    let deadline = run.started + run.request.timeout;
    if clock::machine_now() >= deadline {
        result.timed_out = true;
        return Ok(None);
    }

    let request = &run.request;
    let mut command =
        command(&request.argv, request.cwd.as_deref(), &request.env, &run.environment);
    command
        .stdin(if request.stdin.is_empty() { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().map_err(|error| {
        launch_error(&error, &request.argv, request.cwd.as_deref(), &request.env, &run.environment)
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
        if cancelled() {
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
            run.matcher.as_mut(),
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

pub(crate) fn fd_of(pipe: Option<&impl AsRawFd>) -> libc::c_int {
    pipe.map_or(-1, AsRawFd::as_raw_fd)
}

pub(crate) fn nonblocking(fd: libc::c_int) -> io::Result<()> {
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

pub(crate) fn wait_pipes(pipes: &mut [libc::pollfd], wait: Option<Duration>) -> io::Result<()> {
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

pub(crate) struct Group {
    pub(crate) child: Child,
    reaped: bool,
}

impl Group {
    pub(crate) fn new(child: Child) -> Self {
        Self { child, reaped: false }
    }

    fn id(&self) -> i32 {
        i32::try_from(self.child.id()).expect("the OS supplied the PID")
    }

    /// Kills the group, whose leader is not reaped until this has sent its last signal.
    pub(crate) fn kill(&self) {
        kill_groups(&[self.id()], KILL_WITHIN, "a plugin's command");
    }

    pub(crate) fn terminate(&self) {
        pty::terminate_group(self.id());
        thread::sleep(TERM_GRACE);
        self.kill();
    }

    /// Whether the leader has exited. It is not reaped, so its group can still be killed.
    pub(crate) fn has_exited(&self) -> bool {
        // SAFETY: a zeroed siginfo is a valid one, and its pid stays 0 when nothing has exited.
        let mut exited = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: waitid fills the siginfo it is given, which outlives the call.
        let looked =
            unsafe { libc::waitid(libc::P_PID, self.child.id(), &raw mut exited, options) };
        // SAFETY: waitid has filled it, for a child.
        looked == 0 && unsafe { exited.si_pid() } != 0
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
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

    #[test]
    fn a_command_that_runs_out_of_time_takes_a_child_its_first_kill_missed_with_it() {
        testing::first_kill_reaches_the_leader_alone();
        let mut run = Run {
            request: Exec {
                argv: ["/bin/sh", "-c", testing::STUBBORN].map(str::to_owned).to_vec(),
                cwd: None,
                directory: None,
                env: BTreeMap::new(),
                stdin: Vec::new(),
                pattern: None,
                timeout: Duration::from_secs(1),
                max_output_bytes: 64,
                concurrency: 2,
                state_concurrency: None,
            },
            matcher: None,
            environment: Arc::new(std::env::vars_os().collect()),
            started: clock::machine_now(),
        };
        let result = execute(&mut run, &|| false);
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
}
