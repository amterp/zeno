//! A real zeno-daemon, owned by one test.
//!
//! Built from the same commit as the test, never downloaded or pinned. The daemon's own tests
//! pass `CARGO_BIN_EXE_zeno-daemon`, which cargo builds fresh for them; a test in any other
//! package gets it from [`built_daemon`]. Isolated by giving it a scratch root: its own socket,
//! its own HOME, its own log. Nothing here can reach a daemon somebody is working in.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use zeno_daemon_launch::responsibility::{AsOwn, main_of};
use zeno_daemon_proto::{self as proto, request::Service, session_request};

use crate::agents::Layout;
use crate::api_client::Api;
use crate::clock::{Clock, TEST_CLOCK};
use crate::control::Control;
use crate::relay::{Holding, Relay};
use crate::relay_daemon::DaemonPump;
use crate::scratch::{ROOT, copy_program, scratch_home, sweep_once};
use crate::until::{PATIENCE, until, until_within, wait_over};

/// How long a spawned daemon may take to answer its first request.
///
/// herdr's figure when the suite chose to run a real daemon per test (`docs/testing.md`).
/// `./dev --perf` checks this budget on a quiet machine.
pub const FIRST_ANSWER_BUDGET: Duration = Duration::from_millis(25);

/// The adapters this checkout ships, whose `harnesses/` a test daemon detects Zeno's own
/// harness directories from, as an installed daemon does from the ones beside it.
pub const EXTRAS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras");

/// The daemon's variable that gives it types made for tests (`zeno-daemon`'s `test_type.rs`). A
/// daemon started by a test that has it too gets the test's.
pub const TEST_TYPES: &str = "ZENO_DAEMON_TEST_TYPES";

/// Given as [`TEST_TYPES`], makes every shell one of this type, which a plugin beside the built-in
/// ones has: the built-in terminal over again, written as a person would write it.
pub const LUA_TERMINAL: &str = "copy.terminal";

/// As [`LUA_TERMINAL`], for every canvas that something is opened in.
pub const LUA_CANVAS: &str = "copy.canvas";

const COPIES_PLUGIN: (&str, &[(&str, &str)]) = (
    "copy",
    &[
        ("plugin.toml", "name = \"copy\"\nversion = \"1.0.0\"\napi = \"0.14\"\n"),
        ("init.lua", ""),
        ("panes/terminal.lua", "return { content = 'shell', open = function() end }\n"),
        ("panes/canvas.lua", "return { content = 'web', open = function() end }\n"),
    ],
);

/// What every daemon here gives its shells, the terminfo entry and the shell integration, and
/// its built-in plugins: the directory `./dev` assembles in this checkout. Reached through
/// [`daemon_data`], which checks the plugins in it.
const STAGED_DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deps/zeno-daemon-data");

/// The built-in plugins as this checkout has them, which `./dev` copies into [`STAGED_DATA`].
const REPO_PLUGINS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../plugins");

/// Links what is in `from` into `to`, all but `except`.
fn link_entries(from: &Path, to: &Path, except: &str) {
    let entries = std::fs::read_dir(from).unwrap_or_else(|error| {
        panic!("{} could not be read: {error}. Run ./dev -b, which assembles it.", from.display())
    });
    for entry in entries.map(|entry| entry.expect("the data directory lists")) {
        if entry.file_name() != except {
            std::os::unix::fs::symlink(entry.path(), to.join(entry.file_name()))
                .expect("the test root is writable");
        }
    }
}

/// The data directory `./dev` assembled, once its built-in plugins are known to be this
/// checkout's.
///
/// Only `./dev` copies `plugins/` into it, so `cargo test` alone after a change there would run
/// every daemon on the old copies and fail far from the cause. Checked once per test process,
/// and every test that asks for the directory fails the same way until it is assembled again.
pub fn daemon_data() -> &'static str {
    static STALE: OnceLock<Option<String>> = OnceLock::new();
    let stale = STALE.get_or_init(|| {
        plugins_differ(Path::new(REPO_PLUGINS), &Path::new(STAGED_DATA).join("plugins"))
    });
    if let Some(difference) = stale {
        panic!(
            "Run ./dev -b: the daemon data directory holds built-in plugins other than this \
             checkout's ({difference}).\n  Impact: every daemon a test starts would run the old \
             plugins, so this test cannot say anything about the code in this checkout.\n  \
             Cause: plugins/ changed since ./dev last assembled {STAGED_DATA}; cargo test alone \
             does not copy it."
        );
    }
    STAGED_DATA
}

/// The first way the files under `staged` differ from those under `repo`, by path and bytes.
fn plugins_differ(repo: &Path, staged: &Path) -> Option<String> {
    let wanted = files_under(repo);
    let held = files_under(staged);
    for (path, bytes) in &wanted {
        match held.get(path) {
            None => return Some(format!("{} is missing", path.display())),
            Some(copy) if copy != bytes => return Some(format!("{} differs", path.display())),
            Some(_) => {}
        }
    }
    held.keys()
        .find(|path| !wanted.contains_key(*path))
        .map(|path| format!("{} is no longer in plugins/", path.display()))
}

/// Every file under `root`, by its path relative to `root`. Empty when `root` does not exist.
fn files_under(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                directories.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let relative =
                    path.strip_prefix(root).expect("a file under its root").to_path_buf();
                files.insert(relative, bytes);
            }
        }
    }
    files
}

/// What a pane runs unless a test sets a shell: a `/bin/sh`, so nobody's dotfiles play a part.
const SHELL: &str = "/bin/sh";

/// The daemon's variable naming the process it stops with (`zeno-daemon`'s `ends_with.rs`).
const ENDS_WITH: &str = "ZENO_DAEMON_ENDS_WITH";

/// The daemon's variable naming a file that keeps a load of its manifests from finishing while it
/// exists (`zeno-daemon`'s `detect.rs`).
const DETECT_HOLD: &str = "ZENO_DAEMON_DETECT_HOLD";

/// How long a dropped daemon is given to stop by itself before it is killed. Past the most its
/// own stop waits - a second telling API connections, five for its last state write, and four
/// for the panes that ignore their hang-up to be killed - so that on a stalled machine it is
/// not killed before it has killed them. A daemon that stops sooner is waited for no longer.
const STOP_GRACE: Duration = Duration::from_secs(12);

/// What every pane's login shell reads last: a prompt that is the same on every machine. The
/// system's names the host - macOS's is `host:dir user$` - and a long hostname pushes typed text
/// past a pane's 80 columns, where it wraps and reads back as two rows. A test that writes its
/// own `.profile` replaces this one.
const PROFILE: &str = "PS1='$ '\n";

static NEXT: AtomicU32 = AtomicU32::new(0);

/// The `zeno-daemon` built into the same target directory as the running test.
///
/// Cargo hands `CARGO_BIN_EXE_*` only to tests in the binary's own package, so a test anywhere
/// else finds the daemon where cargo put it: beside the `deps/` directory the test executable
/// runs from, which is `target/<profile>/`, or `target/<triple>/<profile>/` for a cross build.
/// `./dev` builds the whole workspace before any test runs, so this is the daemon from the same
/// commit. A narrowed `cargo test -p` builds only its own package, and gets whichever daemon was
/// built last.
pub fn built_daemon() -> PathBuf {
    let test = std::env::current_exe().expect("a test knows its own executable");
    let profile = test
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| panic!("{} is not inside a target directory", test.display()));
    let daemon = profile.join("zeno-daemon");
    assert!(
        daemon.is_file(),
        "no zeno-daemon at {}.\n  Impact: this test needs a real daemon and cannot run.\n  \
         Fix: run ./dev -t, which builds the workspace first, or cargo build -p zeno-daemon.",
        daemon.display()
    );
    daemon
}

/// The Linux daemons this checkout cross-built, laid out as an app carries them: a directory
/// holding `linux-x86_64/zeno-daemon` and `linux-aarch64/zeno-daemon`, each a link to
/// `target/<triple>/<profile>/zeno-daemon`, with the `zeno` CLI built for the same machine
/// linked beside it. The gate builds all four, so a remote install in a test sends the daemon
/// and CLI from the same commit as the test.
pub fn built_linux_daemons() -> PathBuf {
    static CARRIED: OnceLock<PathBuf> = OnceLock::new();
    CARRIED
        .get_or_init(|| {
            let native = built_daemon();
            let profile = native.parent().expect("a daemon is in a profile directory");
            let target = profile.parent().expect("a profile directory is in a target directory");
            let name = profile.file_name().expect("a profile directory has a name");
            let carried = scratch_home("linux-daemons");
            for (build, triple) in [
                ("linux-x86_64", "x86_64-unknown-linux-musl"),
                ("linux-aarch64", "aarch64-unknown-linux-musl"),
            ] {
                let daemon = target.join(triple).join(name).join("zeno-daemon");
                assert!(
                    daemon.is_file(),
                    "no zeno-daemon at {}.\n  Impact: a remote install has nothing to send.\n  \
                     Fix: run ./dev -b, which cross-builds both Linux daemons.",
                    daemon.display()
                );
                let directory = carried.join(build);
                std::fs::create_dir_all(&directory).expect("the test root is writable");
                for (built, name) in
                    [(daemon, "zeno-daemon"), (target.join(triple).join(name).join("zeno"), "zeno")]
                {
                    let link = directory.join(name);
                    std::os::unix::fs::symlink(&built, &link).expect("the test root is writable");
                }
            }
            carried
        })
        .clone()
}

/// One daemon, one test. Stopped on drop, including when the test panics, and its root removed;
/// stopped too once the test process exits, however it exits.
#[derive(Debug)]
pub struct Daemon {
    binary: PathBuf,
    root: PathBuf,
    socket_path: PathBuf,
    /// What was added to the daemon's environment, which a restart starts it with again.
    environment: Vec<(String, String)>,
    /// Arguments beyond the socket and the data directory, which a restart passes again.
    arguments: Vec<String>,
    /// What `--data` names, here and to a successor.
    data: PathBuf,
    /// Whether macOS charges it to the app its binary is in, rather than to whatever the test run
    /// is charged to.
    as_own_app: bool,
    process: Option<Child>,
    /// The daemon a handoff started, which serves the socket once `process` has exited. Not the
    /// harness's child, so it is known by its pid.
    successor: Option<i32>,
    /// The last daemon a handoff paused in, killed on drop too: a test that fails mid-handoff
    /// never learns which daemon ended up serving.
    paused: Option<i32>,
    /// Each replace request in flight, with the daemon's answer once it comes.
    replacing: Mutex<Vec<Arc<OnceLock<proto::Answer>>>>,
    started_in: Duration,
    /// The id the fake agent runs under in this daemon's home ([`Daemon::start_detecting_as`]).
    fake_agent: String,
    /// What the daemon is told the time by, when its test holds its clock.
    clock: Option<Clock>,
}

impl Daemon {
    /// Starts the daemon cargo built beside this test ([`built_daemon`]).
    pub fn start_built() -> Daemon {
        Daemon::start(built_daemon())
    }

    /// Starts the daemon at `binary` and waits for it to answer a snapshot.
    pub fn start(binary: impl AsRef<Path>) -> Daemon {
        Daemon::start_with(binary, &[])
    }

    /// The same, with more in the daemon's environment - which every pane's starts from.
    pub fn start_with(binary: impl AsRef<Path>, environment: &[(&str, &str)]) -> Daemon {
        Daemon::launch(binary, environment, &[], None, &|_| {})
    }

    /// The same, started with `--launch token`, as a launcher that cannot see the daemon's pid
    /// starts it.
    pub fn start_launched(binary: impl AsRef<Path>, token: &str) -> Daemon {
        Daemon::launch(binary, &[], &["--launch", token], None, &|_| {})
    }

    /// The same, with the daemon holding `descriptor` open and inheritable, as a launcher that
    /// leaks one leaves it. For a test that nothing the daemon holds reaches a pane unasked.
    pub fn start_holding(binary: impl AsRef<Path>, descriptor: i32) -> Daemon {
        Daemon::launch(binary, &[], &[], Some(descriptor), &|_| {})
    }

    /// The built daemon, able to detect the fake agent a test runs with [`Daemon::run_agent`]
    /// and drives with [`Daemon::set_agent_state`].
    pub fn start_detecting() -> Daemon {
        Daemon::start_detecting_with(&[])
    }

    /// [`Daemon::start_detecting`], with more in the daemon's environment.
    pub fn start_detecting_with(environment: &[(&str, &str)]) -> Daemon {
        Daemon::start_detecting_as(crate::agents::DEFAULT_AGENT, environment)
    }

    /// [`Daemon::start_detecting_with`], with the fake agent and its manifest under `agent`
    /// rather than `claude`: a harness known to this daemon only by the files in its home.
    pub fn start_detecting_as(agent: &str, environment: &[(&str, &str)]) -> Daemon {
        Daemon::start_detecting_laid_out(agent, Layout::Override, environment)
    }

    /// [`Daemon::start_detecting_as`], with the fake agent's harness laid out as `layout` says:
    /// a harness directory of a person's, with or without an adapter, rather than an override.
    pub fn start_detecting_laid_out(
        agent: &str,
        layout: Layout,
        environment: &[(&str, &str)],
    ) -> Daemon {
        let mut daemon = Daemon::launch(built_daemon(), environment, &[], None, &|home| {
            crate::agents::install(home, agent, layout);
        });
        daemon.fake_agent = agent.to_string();
        daemon
    }

    /// The id the fake agent runs under in this daemon's home: `claude` unless
    /// [`Daemon::start_detecting_as`] chose another.
    pub fn fake_agent(&self) -> &str {
        &self.fake_agent
    }

    /// The built daemon, with `overrides` in its home's override directory before it starts:
    /// detection manifests by file name, as a person saves them in `~/.zeno/agent-detection/`.
    pub fn start_with_overrides(overrides: &[(&str, &str)]) -> Daemon {
        let files: Vec<(String, &str)> = overrides
            .iter()
            .map(|(file, text)| (format!("agent-detection/{file}"), *text))
            .collect();
        let files: Vec<(&str, &str)> =
            files.iter().map(|(path, text)| (path.as_str(), *text)).collect();
        Daemon::start_with_files(&files)
    }

    /// A daemon whose home holds `files`, each by its path under `~/.zeno/`: overrides in
    /// `agent-detection/`, harness directories in `harnesses/`.
    pub fn start_with_files(files: &[(&str, &str)]) -> Daemon {
        Daemon::launch(built_daemon(), &[], &[], None, &|home| {
            for (path, text) in files {
                let path = home.join(".zeno").join(path);
                let directory = path.parent().expect("a file is in a directory");
                std::fs::create_dir_all(directory).expect("the harness can make the directory");
                std::fs::write(&path, text).expect("the file is written");
            }
        })
    }

    /// The built daemon, with its home (`HOME`, holding `.zeno/`) prepared by `prepare` before
    /// it starts: for files a test needs written its own way, executable ones say.
    pub fn start_with_home(prepare: &dyn Fn(&Path)) -> Daemon {
        Daemon::launch(built_daemon(), &[], &[], None, prepare)
    }

    /// The daemon at `binary`, with `plugins` as its built-in Lua plugins: each a name and its
    /// files, in a data directory of its own that holds everything else the harness's does.
    pub fn start_with_plugins(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
    ) -> Daemon {
        Daemon::with_plugins(binary, plugins, &[], &|_| {})
    }

    /// [`Daemon::start_with_plugins`], with more in the daemon's environment.
    pub fn start_with_plugins_and_environment(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
        environment: &[(&str, &str)],
    ) -> Daemon {
        Daemon::with_plugins(binary, plugins, environment, &|_| {})
    }

    /// [`Daemon::start_with_plugins`], detecting the fake agent as [`Daemon::start_detecting`]
    /// does, so a plugin's intents have an agent to act on.
    pub fn start_detecting_with_plugins(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
    ) -> Daemon {
        Daemon::start_detecting_with_plugins_and_environment(binary, plugins, &[])
    }

    /// [`Daemon::start_detecting_with_plugins`], with more in the daemon's environment.
    pub fn start_detecting_with_plugins_and_environment(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
        environment: &[(&str, &str)],
    ) -> Daemon {
        let agent = crate::agents::DEFAULT_AGENT;
        let mut daemon = Daemon::with_plugins(binary, plugins, environment, &|home| {
            crate::agents::install(home, agent, Layout::Override);
        });
        daemon.fake_agent = agent.to_string();
        daemon
    }

    /// [`Daemon::start_detecting_with_plugins`], with the fake agent read by `manifest`.
    pub fn start_detecting_by_manifest_with_plugins(
        binary: impl AsRef<Path>,
        manifest: &str,
        plugins: &[(&str, &[(&str, &str)])],
    ) -> Daemon {
        let agent = crate::agents::DEFAULT_AGENT;
        let mut daemon = Daemon::with_plugins(binary, plugins, &[], &|home| {
            crate::agents::install(home, agent, Layout::Override);
            let installed = home.join(".zeno/agent-detection").join(format!("{agent}.toml"));
            std::fs::write(installed, manifest).expect("the manifest is written");
        });
        daemon.fake_agent = agent.to_string();
        daemon
    }

    fn with_plugins(
        binary: impl AsRef<Path>,
        plugins: &[(&str, &[(&str, &str)])],
        environment: &[(&str, &str)],
        prepare_home: &dyn Fn(&Path),
    ) -> Daemon {
        let mut daemon = Daemon::prepare(binary, environment, &[], prepare_home);
        daemon.with_own_data(plugins);
        daemon.spawn_and_wait(None);
        daemon
    }

    /// Gives the daemon a data directory of its own, whose built-in plugins are `plugins`.
    fn with_own_data(&mut self, plugins: &[(&str, &[(&str, &str)])]) {
        self.data = self.root.join("data");
        std::fs::create_dir_all(self.data.join("plugins")).expect("the test root is writable");
        link_entries(Path::new(STAGED_DATA), &self.data, "plugins");
        let copy = self.has_lua_copies().then_some(&COPIES_PLUGIN);
        for (name, files) in plugins.iter().chain(copy) {
            for (path, text) in *files {
                let file = self.data.join("plugins").join(name).join(path);
                std::fs::create_dir_all(file.parent().expect("a file is in a directory"))
                    .expect("the test root is writable");
                std::fs::write(&file, text).expect("a plugin's file is written");
            }
        }
    }

    fn has_lua_copies(&self) -> bool {
        let is_copy = |value: &str| [LUA_TERMINAL, LUA_CANVAS].contains(&value);
        self.environment.iter().any(|(name, value)| name == TEST_TYPES && is_copy(value))
    }

    /// The daemon at `binary`, charged by macOS to the app bundle it is in, as Launch Services
    /// charges an installed one, with no logged-in session needed to ask it.
    pub fn start_as_own_app(binary: impl AsRef<Path>, environment: &[(&str, &str)]) -> Daemon {
        let mut daemon = Daemon::prepare(binary, environment, &[], &|_| {});
        daemon.data = PathBuf::from(daemon_data());
        daemon.as_own_app = true;
        daemon.spawn_and_wait(None);
        daemon
    }

    /// The data directory the daemon was started with.
    pub fn data(&self) -> &Path {
        &self.data
    }

    fn launch(
        binary: impl AsRef<Path>,
        environment: &[(&str, &str)],
        arguments: &[&str],
        held: Option<i32>,
        prepare_home: &dyn Fn(&Path),
    ) -> Daemon {
        let mut daemon = Daemon::prepare(binary, environment, arguments, prepare_home);
        daemon.data = PathBuf::from(daemon_data());
        if daemon.has_lua_copies() {
            daemon.with_own_data(&[]);
            let builtin = Path::new(daemon_data()).join("plugins");
            link_entries(&builtin, &daemon.data.join("plugins"), "");
        }
        daemon.spawn_and_wait(held);
        daemon
    }

    /// A daemon on a fresh root, not yet started.
    fn prepare(
        binary: impl AsRef<Path>,
        environment: &[(&str, &str)],
        arguments: &[&str],
        prepare_home: &dyn Fn(&Path),
    ) -> Daemon {
        let root = PathBuf::from(ROOT).join(format!(
            "d{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        sweep_once();
        // A leftover root from a killed run would hand this test someone else's socket.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap_or_else(|error| {
            panic!("could not create the harness root at {}: {error}", root.display())
        });
        std::fs::write(root.join("home/.profile"), PROFILE).unwrap_or_else(|error| {
            panic!("could not write the harness home's .profile under {}: {error}", root.display())
        });
        prepare_home(&root.join("home"));
        let mut environment: Vec<(String, String)> = environment
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        if let Ok(types) = std::env::var(TEST_TYPES)
            && !environment.iter().any(|(name, _)| name == TEST_TYPES)
        {
            environment.push((TEST_TYPES.to_string(), types));
        }
        let clock =
            environment.iter_mut().find(|(name, _)| name == TEST_CLOCK).map(|(_, value)| {
                let clock = Clock::start(&root);
                *value = clock.socket().display().to_string();
                clock
            });
        Daemon {
            binary: binary.as_ref().to_path_buf(),
            socket_path: root.join("daemon.sock"),
            root,
            environment,
            arguments: arguments.iter().map(ToString::to_string).collect(),
            data: PathBuf::from(STAGED_DATA),
            as_own_app: false,
            process: None,
            successor: None,
            paused: None,
            replacing: Mutex::default(),
            started_in: Duration::ZERO,
            fake_agent: crate::agents::DEFAULT_AGENT.to_string(),
            clock,
        }
    }

    pub(crate) fn clock(&self) -> Option<&Clock> {
        self.clock.as_ref()
    }

    /// Starts another daemon process on this daemon's socket, and hands it back unwaited: the
    /// one a test about a second daemon on a claimed socket watches exit.
    pub fn spawn_another(&self) -> Child {
        self.spawn(None)
    }

    /// Changes what the daemon's next start has in its environment: `value` for `name`, or
    /// nothing for it. For a test that starts a daemon with a fault and restarts it without.
    pub fn set_environment(&mut self, name: &str, value: Option<&str>) {
        self.environment.retain(|(held, _)| held != name);
        if let Some(value) = value {
            self.environment.push((name.to_string(), value.to_string()));
        }
    }

    /// Starts the daemon again on the same root, socket and home, once it has stopped or been
    /// killed, and waits for it to answer: what a machine does when its daemon comes back.
    pub fn restart(&mut self) {
        let control = self.restart_restoring();
        self.wait_until_detecting(control);
    }

    /// [`Daemon::restart`], back with a connection as soon as the daemon answers: for a test of
    /// what it does while it brings back the panes it saved, which it can finish before its
    /// manifests load.
    pub fn restart_restoring(&mut self) -> Control {
        if let Some(process) = &mut self.process {
            assert!(
                process.try_wait().ok().flatten().is_some(),
                "restarting a daemon that is still running; stop or kill it first"
            );
        }
        self.spawn_answering(None)
    }

    fn spawn_and_wait(&mut self, held: Option<i32>) {
        let control = self.spawn_answering(held);
        self.wait_until_detecting(control);
    }

    fn spawn_answering(&mut self, held: Option<i32>) -> Control {
        let spawned = Instant::now();
        self.process = Some(self.spawn(held));
        let (took, control) = self.wait_until_answering(spawned);
        self.started_in = took;
        control
    }

    fn spawn(&self, held: Option<i32>) -> Child {
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.root.join("stderr.log"))
            .expect("could not open the harness's stderr log");
        let mut command = Command::new(&self.binary);
        // Before the dup2 below, which leaks its descriptor on purpose. Without this, a socket
        // or pipe another test in this process opened a moment before stays open in the daemon,
        // and that test's peer never sees it close.
        zeno_descriptors::seal_on_exec(&mut command);
        if let Some(descriptor) = held {
            let null = std::fs::File::open("/dev/null").expect("/dev/null opens");
            // SAFETY: dup2 in the child between fork and exec is async-signal-safe, and the
            // descriptor it copies from is open for the closure's whole life. dup2 leaves the
            // copy without close-on-exec, which is the point.
            unsafe {
                command.pre_exec(move || {
                    if libc::dup2(null.as_raw_fd(), descriptor) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        command
            .arg("--socket")
            .arg(&self.socket_path)
            .arg("--data")
            .arg(&self.data)
            .arg("--extras")
            .arg(EXTRAS)
            .args(&self.arguments)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("SHELL", SHELL)
            // So the daemon stops, ending its panes, however this test process ends: a killed
            // test never reaches `Drop`. A test's own environment comes after, and may name
            // another process.
            .env(ENDS_WITH, std::process::id().to_string())
            // Which plugin runs next, chosen by chance: see docs/testing.md.
            .envs(std::env::var("ZENO_PLUGIN_SEED").map(|seed| ("ZENO_PLUGIN_SEED", seed)))
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            // Out of the test's process group, so a group kill of the test leaves the daemon to
            // end its panes rather than killing it first: each pane leads a session of its
            // own, and one that ignores SIGHUP outlives a daemon killed under it.
            .process_group(0);
        if self.as_own_app {
            run_as_own_app(&mut command);
        }
        command.spawn().unwrap_or_else(|error| {
            panic!(
                "could not run zeno-daemon at {}: {error}\n  Impact: this test has no \
                     daemon.\n  Fix: pass env!(\"CARGO_BIN_EXE_zeno-daemon\") from a test in \
                     the zeno-daemon package, or built_daemon() from any other.",
                self.binary.display()
            )
        })
    }

    /// Dials until the daemon answers a snapshot, and says how long that took from the spawn, with
    /// the connection it answered on.
    fn wait_until_answering(&mut self, spawned: Instant) -> (Duration, Control) {
        let deadline = Instant::now() + PATIENCE;
        while Instant::now() < deadline {
            if let Ok(mut control) = Control::try_connect(&self.socket_path) {
                control.ask(Service::Session(proto::SessionRequest {
                    request: Some(session_request::Request::Snapshot(session_request::Snapshot {})),
                }));
                let took = spawned.elapsed();
                wait_over("zeno-daemon to answer", took, PATIENCE);
                return (took, control);
            }
            if let Some(process) = &mut self.process
                && let Ok(Some(status)) = process.try_wait()
            {
                panic!(
                    "zeno-daemon exited with {status} before answering.\n  Impact: this test \
                     has no daemon.\n  Its stderr ended:\n{}  Its log ended:\n{}",
                    tail(&self.root.join("stderr.log")),
                    tail(&self.root.join("daemon.log"))
                );
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "zeno-daemon did not answer on {} within {PATIENCE:?}.\n  Impact: this test has no \
             daemon.\n  Its log ended:\n{}",
            self.socket_path.display(),
            tail(&self.root.join("daemon.log"))
        );
    }

    /// Asks on `control` until the daemon has loaded its detection manifests, which it does in the
    /// background once it answers. Until then it finds no agent, and refuses a msg request. A test
    /// of that time holds the load, and its daemon is not waited for.
    fn wait_until_detecting(&self, mut control: Control) {
        let held =
            |(name, path): &(String, String)| name == DETECT_HOLD && Path::new(path).exists();
        if self.environment.iter().any(held) {
            return;
        }
        let ask = session_request::Request::ReadHarnesses(session_request::ReadHarnesses {});
        let service = Service::Session(proto::SessionRequest { request: Some(ask) });
        until(
            "zeno-daemon to load its detection manifests",
            || match control.ask(service.clone()).answer.detail {
                Some(proto::answer::Detail::Harnesses(harnesses)) => harnesses.loaded,
                other => panic!("ReadHarnesses answered {other:?}"),
            },
            || format!("its log ended:\n{}", tail(&self.root.join("daemon.log"))),
        );
    }

    /// From spawning the process to the answer to its first request.
    pub fn started_in(&self) -> Duration {
        self.started_in
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// This daemon's scratch directory, removed with it.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A Zeno config naming this daemon `local`, which is how a window is pointed at it.
    pub fn zeno_config(&self) -> PathBuf {
        self.zeno_config_with("")
    }

    /// The same file with more in it, for a test about a setting rather than about a daemon.
    ///
    /// Written as text rather than built from a config type, because what is under test is
    /// what a person types. The extra goes first: in TOML every bare key after a table header
    /// belongs to that table, so a setting written below `[[daemon]]` becomes a key of the
    /// daemon block and the file is refused.
    pub fn zeno_config_with(&self, extra: &str) -> PathBuf {
        let preamble = if extra.is_empty() { String::new() } else { format!("{extra}\n") };
        let contents = format!("{preamble}{}", daemon_block("local", &self.socket_path));
        write_config(&self.root.join("zeno.toml"), &contents)
    }

    /// A config naming this daemon and others beside it, for a window showing two machines.
    ///
    /// Every daemon named is a local socket, so this stages the two-machine shape without
    /// ssh: what separates the machines in the code under test is the id and the socket, and
    /// both are real here.
    pub fn zeno_config_naming(&self, id: &str, others: &[(&str, &Daemon)]) -> PathBuf {
        let mut contents = daemon_block(id, &self.socket_path);
        for (id, daemon) in others {
            contents.push('\n');
            contents.push_str(&daemon_block(id, &daemon.socket_path));
        }
        write_config(&self.root.join("zeno-machines.toml"), &contents)
    }

    /// A new control connection, welcomed.
    pub fn connect(&self) -> Control {
        Control::connect(&self.socket_path)
    }

    /// A new API connection, welcomed.
    pub fn api(&self) -> Api {
        Api::connect(&self.socket_path)
    }

    /// Relays this daemon run with a different protocol minor in its welcome.
    pub fn saying_protocol_minor(&self, minor: u32) -> Relay {
        let instance = self.connect().welcome().instance;
        let pump = DaemonPump::saying_protocol_minor(instance, minor);
        Relay::start(&self.root, &self.socket_path, Arc::new(pump))
    }

    /// A relay in front of this daemon that never delivers the answer to any request `withheld`
    /// picks out. The daemon still does the work, and every event still arrives.
    pub fn withholding_answers_where(
        &self,
        withheld: impl Fn(&proto::Request) -> bool + Send + Sync + 'static,
    ) -> Relay {
        let pump = DaemonPump::new(Arc::new(withheld), Holding::Forever);
        Relay::start(&self.root, &self.socket_path, Arc::new(pump))
    }

    /// The same, closing the caller's connection in place of each such answer.
    pub fn hanging_up_before_answers_where(
        &self,
        withheld: impl Fn(&proto::Request) -> bool + Send + Sync + 'static,
    ) -> Relay {
        let pump = DaemonPump::new(Arc::new(withheld), Holding::HangUp);
        Relay::start(&self.root, &self.socket_path, Arc::new(pump))
    }

    /// The same, delivering those answers `delay` late.
    pub fn delaying_answers_where(
        &self,
        withheld: impl Fn(&proto::Request) -> bool + Send + Sync + 'static,
        delay: Duration,
    ) -> Relay {
        let pump = DaemonPump::new(Arc::new(withheld), Holding::For(delay));
        Relay::start(&self.root, &self.socket_path, Arc::new(pump))
    }

    /// Holds chosen answers until the returned gate releases them; events continue through.
    pub fn holding_answers_where(
        &self,
        withheld: impl Fn(&proto::Request) -> bool + Send + Sync + 'static,
    ) -> (Relay, Arc<crate::relay::AnswerGate>) {
        let gate = Arc::new(crate::relay::AnswerGate::default());
        let pump = DaemonPump::new(Arc::new(withheld), Holding::Until(Arc::clone(&gate)));
        (Relay::start(&self.root, &self.socket_path, Arc::new(pump)), gate)
    }

    /// Holds chosen requests on their way to the daemon until the returned gate releases them,
    /// so the daemon neither acts on them nor answers; everything else continues through.
    pub fn holding_requests_where(
        &self,
        withheld: impl Fn(&proto::Request) -> bool + Send + Sync + 'static,
    ) -> (Relay, Arc<crate::relay::AnswerGate>) {
        let gate = Arc::new(crate::relay::AnswerGate::default());
        let pump = DaemonPump::new(Arc::new(withheld), Holding::RequestsUntil(Arc::clone(&gate)));
        (Relay::start(&self.root, &self.socket_path, Arc::new(pump)), gate)
    }

    /// Asks the daemon to hand every pane to `program` (the same binary when `None`), with
    /// this harness's data directory, and returns the answer. Once it is done and the daemon
    /// handing over has exited, this handle is the new daemon: `pid`, `kill` and the cleanup on
    /// drop reach it.
    pub fn replace(&mut self, program: Option<&Path>) -> proto::Answer {
        let replacing = self.start_replacing(program);
        self.finish_replacing(replacing)
    }

    /// The same request, answered on a thread of its own, for a test that acts while the
    /// handoff runs; [`Daemon::finish_replacing`] takes the answer.
    pub fn start_replacing(&self, program: Option<&Path>) -> Replacing {
        let program = program.unwrap_or(&self.binary).display().to_string();
        let replace = session_request::Replace {
            program: Some(program),
            data: Some(self.data.display().to_string()),
        };
        let mut control = self.connect();
        let answered = Arc::new(OnceLock::new());
        self.replacing.lock().expect("no test panics holding this").push(Arc::clone(&answered));
        let answering = Arc::clone(&answered);
        let thread = std::thread::spawn(move || {
            let service = Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Replace(replace)),
            });
            let mut id = control.send(service.clone());
            let asked = Instant::now();
            // A daemon killed mid-handoff hangs up rather than answering, which a test of that
            // expects.
            loop {
                match control.next_message(PATIENCE) {
                    // A daemon that has only just taken over hears that the last one has gone a
                    // moment after that one's process ends.
                    Some(proto::control_message::Message::Answer(answer))
                        if answer.id == id
                            && answer.reason.contains("ask again in a moment")
                            && asked.elapsed() < PATIENCE =>
                    {
                        std::thread::sleep(Duration::from_millis(20));
                        id = control.send(service.clone());
                    }
                    Some(proto::control_message::Message::Answer(answer)) if answer.id == id => {
                        return answering.get_or_init(|| answer).clone();
                    }
                    Some(_) => {}
                    None => {
                        return proto::Answer {
                            reason: "the daemon hung up without answering".to_string(),
                            ..proto::Answer::default()
                        };
                    }
                }
            }
        });
        Replacing { thread, answered }
    }

    pub fn finish_replacing(&mut self, replacing: Replacing) -> proto::Answer {
        let answer = replacing.thread.join().expect("the replace request's thread panicked");
        let in_flight = self.replacing.get_mut().expect("no test panics holding this");
        in_flight.retain(|answered| !Arc::ptr_eq(answered, &replacing.answered));
        // The handoff is over, so whichever daemon paused is served, reaped or tracked from here;
        // its pid may be reused by the time this handle drops.
        self.paused = None;
        if answer.outcome() == proto::Outcome::Done {
            self.wait_for_exit();
            let control = self.connect();
            self.successor = Some(control.welcome().pid.cast_signed());
            self.wait_until_detecting(control);
        }
        answer
    }

    /// Where a daemon started with a `pause-<step>` handoff fault writes its pid while it waits.
    fn paused_marker(&self) -> PathBuf {
        let mut marker = self.socket_path.as_os_str().to_owned();
        marker.push(".handoff-paused");
        PathBuf::from(marker)
    }

    /// Waits until a daemon in a handoff pauses at the step its fault names, and returns the pid
    /// of the one that paused. Fails at once if every handoff the test began has ended.
    pub fn paused(&mut self) -> i32 {
        let marker = self.paused_marker();
        let log = || format!("its log ended:\n{}", tail(&self.root.join("daemon.log")));
        let mut pid = 0;
        until_within(
            "the handoff to pause",
            PATIENCE,
            || {
                // Asked before the marker is read, since a handoff pauses before it ends.
                let ended = self.handoffs_ended();
                pid = std::fs::read_to_string(&marker)
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
                    .unwrap_or(0);
                if let (0, Some(ended)) = (pid, ended) {
                    panic!("the handoff ended without pausing: {ended}\n  {}", log());
                }
                pid != 0
            },
            log,
        );
        self.paused = Some(pid);
        pid
    }

    /// What the daemon answered each replace request in flight, once it has answered them all.
    /// One it hung up on is never answered: its successor may still be at work.
    fn handoffs_ended(&self) -> Option<String> {
        let in_flight = self.replacing.lock().expect("no test panics holding this");
        let answers: Option<Vec<_>> = in_flight.iter().map(|answered| answered.get()).collect();
        let answers = answers.filter(|answers| !answers.is_empty())?;
        let said = |answer: &&proto::Answer| format!("{:?}: {}", answer.outcome(), answer.reason);
        Some(answers.iter().map(said).collect::<Vec<_>>().join("; "))
    }

    /// Waits until another handoff, which `ask` asks for, pauses beside the one that has.
    pub fn paused_beside<T>(&mut self, ask: impl FnOnce(&Daemon) -> T) -> T {
        // Emptied, for the second to write itself into. Removing it would let the first go on.
        std::fs::write(self.paused_marker(), "").expect("the handoff was paused");
        let asked = ask(self);
        self.paused();
        asked
    }

    /// Lets the paused handoff go on.
    pub fn resume(&self) {
        std::fs::remove_file(self.paused_marker()).expect("the handoff was paused");
    }

    /// The daemon at `pid` serves now, as after a handoff whose old daemon ended without
    /// answering: this handle reaches it from here, and reaps the old one.
    pub fn served_by(&mut self, pid: i32) {
        self.paused = None;
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
        }
        self.successor = Some(pid);
    }

    /// Waits for the daemon to exit by itself, as a `stop` or a signal asks it to.
    pub fn wait_for_exit(&mut self) -> ExitStatus {
        if let Some(pid) = self.successor.take() {
            // SAFETY: kill with signal 0 only asks whether the process exists.
            until_within(
                "the daemon to exit",
                PATIENCE,
                || unsafe { libc::kill(pid, 0) } == -1,
                (),
            );
            return std::os::unix::process::ExitStatusExt::from_raw(0);
        }
        let process = self.process.as_mut().expect("the daemon is running");
        let mut status = None;
        until_within(
            "the daemon to exit",
            PATIENCE,
            || {
                status = process.try_wait().ok().flatten();
                status.is_some()
            },
            (),
        );
        self.process = None;
        status.expect("the wait ended with a status")
    }

    /// The daemon's process id, for a test that signals it.
    pub fn pid(&self) -> u32 {
        match self.successor {
            Some(pid) => pid.cast_unsigned(),
            None => self.process.as_ref().expect("the daemon is running").id(),
        }
    }

    /// Ends the daemon the way SIGTERM asks it to, closing every pane and killing what ignores
    /// the hang-up, and kills it only if it has not exited within [`STOP_GRACE`]. A daemon killed
    /// outright leaves such a pane running for good.
    fn end(&mut self) {
        if let Some(pid) = self.successor.take() {
            // SAFETY: kill signals the one process this handle's handoff started.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = Instant::now() + STOP_GRACE;
            while exists(pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Only while it is still there: once it has exited, launchd reaps it and the pid is
            // free for anybody's process.
            if exists(pid) {
                // SAFETY: as above.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if let Some(mut process) = self.process.take() {
            // SAFETY: kill signals this handle's own child, which is not reaped yet, so the pid
            // is still its.
            unsafe { libc::kill(process.id().cast_signed(), libc::SIGTERM) };
            let deadline = Instant::now() + STOP_GRACE;
            while matches!(process.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = process.kill();
            let _ = process.wait();
        }
    }

    /// Ends the daemon abruptly, the way a crash does.
    pub fn kill(&mut self) {
        if let Some(pid) = self.successor.take() {
            // SAFETY: kill signals that one process. Whoever adopted it reaps it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            // Until it is gone it holds the socket's lock, and a restart would find it serving.
            let deadline = Instant::now() + STOP_GRACE;
            while exists(pid) {
                assert!(Instant::now() < deadline, "killed daemon {pid} is still running");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

fn exists(pid: i32) -> bool {
    // SAFETY: kill with signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A replace request in flight.
#[derive(Debug)]
pub struct Replacing {
    thread: std::thread::JoinHandle<proto::Answer>,
    answered: Arc<OnceLock<proto::Answer>>,
}

/// The last lines of a log under a test's root, indented for a panic message. The root goes
/// when the test unwinds, so a message that only named the file would point at nothing - and on
/// CI there is no machine left to look on either.
pub(crate) fn tail(path: &Path) -> String {
    const LINES: usize = 15;
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => return format!("    (could not read {}: {error})\n", path.display()),
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return "    (nothing)\n".to_owned();
    }
    let mut tail = String::new();
    for line in &lines[lines.len().saturating_sub(LINES)..] {
        tail.push_str("    ");
        tail.push_str(line);
        tail.push('\n');
    }
    tail
}

fn daemon_block(id: &str, socket: &Path) -> String {
    format!("[[daemon]]\nid = {id:?}\nsocket = {:?}\n", socket.to_string_lossy())
}

fn write_config(path: &Path, contents: &str) -> PathBuf {
    std::fs::write(path, contents).unwrap_or_else(|error| {
        panic!("could not write the harness's Zeno config at {}: {error}", path.display())
    });
    path.to_path_buf()
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.end();
        if let Some(pid) = self.paused.take() {
            // SAFETY: kill signals the one process this handle's handoff paused in, which this
            // test started; if it has exited, nothing is signaled.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        // Its thread is woken through a socket in the root.
        self.clock = None;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Copies the daemon at `binary` into an app bundle at `app`, and says where its executable is, as
/// macOS names it.
pub fn daemon_in_app(binary: impl AsRef<Path>, app: &Path) -> PathBuf {
    let executables = app.join("Contents/MacOS");
    std::fs::create_dir_all(&executables).expect("the app's parent is writable");
    let executable = executables.canonicalize().expect("just made").join("zeno-daemon");
    copy_program(binary.as_ref(), &executable);
    executable
}

/// Copies the daemon at `binary` into an app bundle at `app` laid out as an installed Zeno: in the
/// helper application, whose executable this returns, and as the bundle's own second executable,
/// which the helper becomes.
pub fn daemon_in_bundle(binary: impl AsRef<Path>, app: &Path) -> PathBuf {
    let helper = daemon_in_app(&binary, &app.join("Contents/Library/ZenoDaemon.app"));
    let main = main_of(&helper).expect("the helper is where a bundle keeps it");
    std::fs::create_dir_all(main.parent().expect("it is in a directory"))
        .expect("the app's parent is writable");
    copy_program(binary.as_ref(), &main);
    helper
}

/// Makes `command`, complete but for this, start its program as that program's own app.
fn run_as_own_app(command: &mut Command) {
    let environment = command.get_envs().filter_map(|(name, value)| Some((name, value?)));
    let own = AsOwn::prepare(Path::new(command.get_program()), command.get_args(), environment)
        .expect("macOS starts a program as its own app");
    // SAFETY: `exec` only spawns in place, with nothing left to allocate.
    unsafe { command.pre_exec(move || Err(own.exec())) };
}

#[cfg(test)]
mod tests {
    use super::plugins_differ;
    use std::path::{Path, PathBuf};

    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("zeno-harness-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        root
    }

    fn differ(name: &str, repo: &[(&str, &str)], staged: &[(&str, &str)]) -> Option<String> {
        let repo = tree(&format!("{name}-repo"), repo);
        let staged = tree(&format!("{name}-staged"), staged);
        let found = plugins_differ(&repo, &staged);
        let _ = std::fs::remove_dir_all(repo);
        let _ = std::fs::remove_dir_all(staged);
        found
    }

    #[test]
    fn staged_plugins_match_only_the_same_files_with_the_same_bytes() {
        let plugin = [("wake/init.lua", "return 1"), ("wake/lib/a.lua", "a")];
        assert_eq!(differ("same", &plugin, &plugin), None);
        let changed = differ("changed", &plugin, &[("wake/init.lua", "return 2"), plugin[1]]);
        assert_eq!(changed.as_deref(), Some("wake/init.lua differs"));
        let missing = differ("missing", &plugin, &plugin[..1]);
        assert_eq!(missing.as_deref(), Some("wake/lib/a.lua is missing"));
        let extra = differ("extra", &plugin[..1], &plugin);
        assert_eq!(extra.as_deref(), Some("wake/lib/a.lua is no longer in plugins/"));
        let repo = tree("absent", &plugin);
        let none = plugins_differ(&repo, Path::new("/nonexistent/plugins"));
        let _ = std::fs::remove_dir_all(repo);
        assert!(none.is_some_and(|found| found.ends_with("is missing")));
    }
}
