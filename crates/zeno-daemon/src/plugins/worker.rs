//! The `plugins` thread: the one place any plugin's Lua runs (`docs/lua-plugins.md`, section
//! 4.3).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::plugin_prompt::PluginReply;
use zeno_core::sentence::ended;
use zeno_core::telemetry::event::{ErrorCode, Subsystem};
use zeno_daemon_proto as proto;
use zeno_lua::command::RunsOn;
use zeno_lua::host::{
    ExecId, ExecResult, Kind, Machine, Observation, PidExit, PluginId, PluginIdentity,
    ProcessEvent, ProcessId, Settings, Subject,
};
use zeno_lua::loader::{Layer, Manifest, PluginSource};
use zeno_lua::runtime::{Ephemeral, Health, LoadOutcome, PluginStatus, Stopped};
use zeno_lua::{Limits, Runtime};

use super::host::{DaemonHost, PluginClock};
use super::pool::{self, Pool};
use super::pushed::{Code, Push, Rejected};
use super::store::FilePluginStore;
use super::usage::Used;
use super::{Asked, AskedBy, Feed, Started, WorkerSender};
use crate::clock::{self, Moment};
use crate::programs::Login;
use crate::session::{Reply, Shared};
use crate::settle::Round;
use crate::test_hold;
use crate::verbs::Verbs;

/// How many observations are delivered between looks at the requests waiting, which go first.
const BATCH: usize = 64;

/// How often closed panes past their time are let go, which tells the plugins `pane.forgotten`.
const SWEEP: Duration = Duration::from_mins(1);

/// How often what a handoff carried and could not write is tried again.
const REWRITE: Duration = Duration::from_mins(1);

/// How long a worker whose state went to a successor waits for it to say whether to resume or
/// stop, before looking again; it does nothing else meanwhile.
const QUIESCED_WAIT: Duration = Duration::from_mins(1);

/// How often a daemon still bringing its saved panes back is asked whether it has finished, which
/// no timer fires before: a timer for a pane not back yet would take that pane as gone.
const RESTORING_POLL: Duration = Duration::from_millis(100);

pub(crate) enum ToWorker {
    /// An observation was queued on an empty feed.
    Wake,
    Ask {
        asked: Asked,
        reply: Sender<Reply>,
        /// The plugins the asker stopped, which the worker releases once it has answered.
        interrupting: super::Interrupting,
        waits_exec: Arc<AtomicBool>,
    },
    /// Loads a push that has been written as the generation that runs.
    Load {
        push: Arc<Push>,
        rejected: Vec<Rejected>,
        reply: Sender<Reply>,
        interrupting: super::Interrupting,
        environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    },
    CommandTarget {
        argv: Vec<String>,
        caller_pane: Option<String>,
        reply: Sender<RunsOn>,
    },
    Quiesce {
        reply: Sender<Vec<(PluginIdentity, Vec<u8>)>>,
    },
    Resume,
    Stop {
        save: bool,
    },
    /// An intent's `intent.done`, for the one plugin that submitted it.
    Completed(Observation),
    ExecFinished {
        id: ExecId,
        result: ExecResult,
    },
    SpawnReady(ProcessId),
    PidExited(ProcessId, PidExit),
    /// A plugin has done what waited for it when the question with this number was asked.
    CaughtUp(u64),
    /// Answers to banners plugins here raised in groups `home`, another machine, keeps. `all`
    /// says these are every answer `home` holds for this machine's plugins.
    BannerAnswers {
        home: String,
        answers: Vec<(PluginIdentity, zeno_lua::host::BannerAnswer)>,
        all: bool,
    },
    /// The person answered a banner a plugin on another machine raised in a group kept here.
    /// Sent here because the messaging service, which sees the answer, has no way to the links.
    CarryBannerAnswer(Box<zeno_msg::BannerAnswer>),
    /// A control connection closed, by its id.
    ConnectionClosed(u64),
}

impl std::fmt::Debug for ToWorker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            ToWorker::Wake => "Wake",
            ToWorker::Ask { .. } => "Ask",
            ToWorker::Load { .. } => "Load",
            ToWorker::CommandTarget { .. } => "CommandTarget",
            ToWorker::Quiesce { .. } => "Quiesce",
            ToWorker::Resume => "Resume",
            ToWorker::Stop { .. } => "Stop",
            ToWorker::Completed(_) => "Completed",
            ToWorker::ExecFinished { .. } => "ExecFinished",
            ToWorker::SpawnReady(_) => "SpawnReady",
            ToWorker::PidExited(..) => "PidExited",
            ToWorker::CaughtUp(_) => "CaughtUp",
            ToWorker::BannerAnswers { .. } => "BannerAnswers",
            ToWorker::CarryBannerAnswer(_) => "CarryBannerAnswer",
            ToWorker::ConnectionClosed(_) => "ConnectionClosed",
        })
    }
}

pub(super) struct Starting {
    pub(super) shared: Weak<Shared>,
    pub(super) sender: WorkerSender,
    pub(super) feed: Arc<Feed>,
    pub(super) state: PathBuf,
    pub(super) builtin: PathBuf,
    pub(super) code: Code,
    pub(super) no_scripts: bool,
    pub(super) how: Started,
    pub(super) carried: Vec<(PluginIdentity, Vec<u8>)>,
    pub(super) verbs: Arc<Verbs>,
    pub(super) interrupts: Arc<zeno_lua::Interrupts>,
    pub(super) round: Round,
    pub(super) login: Arc<Login>,
}

/// A built-in plugin that is installed and could not be loaded.
struct Unreadable {
    /// Its directory's name, which is what it is listed as.
    directory: String,
    /// The name its manifest gives, when that much of it could be read.
    named: Option<PluginId>,
    error: String,
}

impl Unreadable {
    fn is(&self, plugin: &PluginId) -> bool {
        self.named.as_ref() == Some(plugin) || self.directory == plugin.as_str()
    }
}

/// How long an answer about one plugin waits for it to catch up. Past that it tells what the
/// plugin was last known to be.
const CATCHING_UP: Duration = Duration::from_secs(2);

/// Who asked how a plugin stands.
struct AskedStatus {
    name: String,
    reply: Sender<Reply>,
    until: Instant,
}

/// Tells the worker, once it is dropped, that a plugin has caught up.
struct CaughtUp(u64, WorkerSender);

impl Drop for CaughtUp {
    fn drop(&mut self) {
        let _ = self.1.send(ToWorker::CaughtUp(self.0));
    }
}

/// Who asked for a run of an action or a command.
struct Asker {
    reply: Sender<Reply>,
    waits_exec: Arc<AtomicBool>,
    /// The control connection that shows the person a question, if one asked. A script's is
    /// the one whose closing ends it.
    connection: Option<AskedBy>,
    /// What was run, which says the detail it answers under.
    ran: Asking,
    /// What to record once the run ends.
    used: Option<Used>,
}

/// What an [`Asker`] asked to run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asking {
    Action,
    Command,
    /// A `RunLua` chunk, ended if it still waits at `until`.
    Script {
        until: Instant,
    },
    /// A link rule's preview, given up on if it still waits at `until`.
    LinkPreview {
        until: Instant,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Serving,
    /// Its state was exported for a handoff: nothing is delivered until it resumes or stops.
    Quiesced,
    Stopping,
}

struct Worker {
    runtime: Runtime,
    /// None where a test runs the plugins on its own thread.
    pool: Option<pool::Handle>,
    exec: Option<Arc<super::exec::Pool>>,
    spawns: Option<Arc<super::spawn::Spawns>>,
    sender: WorkerSender,
    /// Who asked how a plugin stands and waits for it to catch up, by the question's number.
    asked_status: BTreeMap<u64, AskedStatus>,
    last_status: u64,
    /// This machine's home directory.
    home: String,
    action_revision: u64,
    group_defaults_revision: u64,
    listening_revision: u64,
    /// Which of the plugins' pane types the session has. None until it was told any.
    types_revision: Option<u64>,
    feed: Arc<Feed>,
    shared: Weak<Shared>,
    builtin: PathBuf,
    /// The built-in plugins as the first load read them, and every load after it runs. They ship
    /// in the install beside the daemon, which an upgrade replaces under a daemon still running:
    /// read again, they would be the next version's, written for a Lua API this one may lack.
    builtins: Option<Vec<PluginSource>>,
    /// Built-in plugins whose directory could not be read.
    unreadable: Vec<Unreadable>,
    interrupts: Arc<zeno_lua::Interrupts>,
    /// The plugins the last push held that the daemon would not take. Kept only in memory: a
    /// daemon started with no app reports none of them until the next push.
    rejected: Vec<Rejected>,
    phase: Phase,
    user_disabled: bool,
    /// Set once the daemon has finished bringing back its saved panes, which it never starts
    /// again.
    restored: bool,
    /// The questions handlers are suspended on, with the connection showing each and its use.
    prompts: HashMap<u64, (u64, Option<Used>)>,
    /// The questions to end once handlers may run again.
    abandoned_while_quiesced: Vec<u64>,
    /// Who asked for each run whose handler waits on an intent, answered once the run goes on.
    waiting: HashMap<u64, Asker>,
    /// The `resync` put off while restoring, with how many observations were dropped: it forgets
    /// every pane it does not know, which a pane not back yet would be.
    owed_resync: Option<u64>,
    enabled_during_restore: BTreeSet<PluginId>,
    /// The runtime's store, for what a handoff carried and could not write.
    store: FilePluginStore,
    sweep_at: Moment,
    rewrite_at: Instant,
    /// Completions that arrived while quiesced, delivered if it resumes.
    held: Vec<Observation>,
    /// The generations of pushed code.
    code: Code,
    /// What an app last pushed, which runs after the built-in plugins.
    pushed: Option<Arc<Push>>,
    /// Pushed plugins left out so that the built-in one of the same name runs, while every
    /// plugin but the built-in ones is off.
    left_out: Vec<String>,
    /// Those whose last load failed, so that each is recorded once for as long as it keeps failing.
    failing: BTreeSet<PluginId>,
}

/// Beside the plugins' state: the plugins a disable the worker did not answer asked to turn off,
/// one a line, for the next daemon to start turned off. [`ALL_USER`] stands for every plugin that
/// is not built in.
pub(super) const TURNED_OFF: &str = "turned-off";
pub(super) const ALL_USER: &str = "*";

/// Beside the plugins' state: the plugin a load is under way for, so that one whose load stopped
/// the daemon is not loaded again by the next on its own.
const LOADING: &str = "loading";
/// Leaves off the plugin the last daemon was loading when it stopped, and from now on keeps the
/// name of the plugin being loaded at `mark` for the next daemon to read.
fn mark_loading(runtime: &mut Runtime, mark: &Path) {
    let unfinished = std::fs::read_to_string(mark).ok();
    if let Some(plugin) = unfinished.and_then(|name| PluginId::new(name.trim()).ok()) {
        log::warn(
            "plugin.load_unfinished",
            fields! {
                "plugin" => plugin,
                "path" => mark.display(),
                "impact" => "the plugin starts turned off: its load had not finished when the \
                             last daemon stopped, which may be what stopped it",
                "check" => format!(
                    "whether the plugin hangs or crashes as it loads; `zeno plugin enable \
                     {plugin}` loads it again"
                ),
            },
        );
        runtime.leave_unfinished_off(plugin);
    }
    let mark = mark.to_path_buf();
    runtime.set_loading_mark(Box::new(move |plugin| {
        // Unsynced: the mark has to outlive this process, which the page cache does, not a power
        // loss, and it is written on every load.
        let marked = match plugin {
            Some(plugin) => mark
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&mark, plugin.as_str())),
            None => std::fs::remove_file(&mark),
        };
        if let Err(error) = marked
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn(
                "plugin.load_mark_failed",
                fields! {
                    "path" => mark.display(),
                    "error" => error,
                    "impact" => "if a plugin's load stops this daemon, the next one loads \
                                 it again rather than starting it turned off",
                    "check" => "the disk the daemon's state is on: is it full or read-only?",
                },
            );
        }
    }));
}

fn recover_store(state: &Path, carried: Vec<(PluginIdentity, Vec<u8>)>) -> FilePluginStore {
    let store = FilePluginStore::in_directory(state.to_owned());
    if !carried.is_empty() {
        let plugins = carried.len();
        if let Err(error) = store.import(carried) {
            log::warn(
                "plugin.store.write_failed",
                fields! {
                    "path" => state.display(),
                    "error" => error,
                    "plugins" => plugins,
                    "impact" => "each plugin named runs on the state the handing daemon carried, \
                                 held in memory until a save of it succeeds; if this daemon ends \
                                 first, that plugin starts again from what its file last held",
                    "check" => "the disk the daemon's state is on: is it full or read-only?",
                },
            );
        }
    }
    store
}

fn pool_for(clock: Arc<PluginClock>, sender: WorkerSender, feed: Arc<Feed>) -> Pool {
    let wake = move || drop(sender.send(ToWorker::Wake));
    let may_start = move || feed.settings_are_in_force();
    Pool::new(pool::default_places(), pool::seed(), clock, wake, may_start)
}

fn runtime_of(
    host: DaemonHost,
    clock: Arc<PluginClock>,
    store: &FilePluginStore,
    pool: Pool,
) -> Runtime {
    let mut runtime = Runtime::with_crew(
        Box::new(host),
        clock,
        Box::new(store.clone()),
        Limits::default(),
        Arc::new(pool),
    );
    runtime.claim_builtin_commands(super::BUILTIN_COMMANDS.iter().map(|(command, plugin)| {
        (command.to_string(), PluginId::new(plugin).expect("a built-in plugin's name"))
    }));
    runtime
}

pub(super) fn run(receiver: &Receiver<ToWorker>, starting: Starting) {
    let Starting {
        shared,
        sender,
        feed,
        state,
        builtin,
        code,
        no_scripts,
        how,
        carried,
        verbs,
        interrupts,
        round,
        login,
    } = starting;
    let store = recover_store(&state, carried);
    let clock = Arc::new(PluginClock::new());
    let exec = Arc::new(super::exec::Pool::start(&sender, login));
    let spawns = Arc::new(super::spawn::Spawns::new(&sender));
    let pid_watches = super::pid::PidWatches::new(&sender)
        .map_err(|error| {
            log::warn(
                "plugin.pid_watch.unavailable",
                fields! {
                    "error" => error,
                    "impact" => "plugins cannot watch local process exits",
                },
            );
        })
        .ok();
    let machine = machine_of(&shared);
    let home = machine.home.clone();
    let host = DaemonHost {
        exec: Arc::clone(&exec),
        spawns: Arc::clone(&spawns),
        pid_watches,
        shared: shared.clone(),
        machine,
        verbs,
        clock: clock.clone(),
        copy: super::shared_copy::SharedCopy::default(),
    };
    let pool = pool_for(clock.clone(), sender.clone(), Arc::clone(&feed));
    let pool_handle = pool.handle();
    let mut runtime = runtime_of(host, clock, &store, pool);
    runtime.use_interrupts(Arc::clone(&interrupts));
    mark_loading(&mut runtime, &state.with_file_name(LOADING));
    let mut worker = Worker {
        runtime,
        pool: Some(pool_handle),
        exec: Some(exec),
        spawns: Some(spawns),
        sender,
        asked_status: BTreeMap::new(),
        last_status: 0,
        home,
        action_revision: 0,
        group_defaults_revision: 0,
        listening_revision: 0,
        types_revision: None,
        feed,
        shared,
        builtin,
        builtins: None,
        unreadable: Vec::new(),
        interrupts,
        rejected: Vec::new(),
        phase: Phase::Serving,
        user_disabled: false,
        restored: false,
        prompts: HashMap::new(),
        abandoned_while_quiesced: Vec::new(),
        waiting: HashMap::new(),
        owed_resync: None,
        enabled_during_restore: BTreeSet::new(),
        store,
        sweep_at: clock::now() + SWEEP,
        rewrite_at: clock::machine_now() + REWRITE,
        held: Vec::new(),
        code,
        pushed: None,
        left_out: Vec::new(),
        failing: BTreeSet::new(),
    };
    worker.leave_turned_off(&state.with_file_name(TURNED_OFF), no_scripts);
    test_hold::mark_and_wait(&state.with_file_name("reading-code.hold"));
    worker.pushed = worker.last_pushed();
    worker.load();
    worker.publish(true);
    worker.tell_telemetry();
    let now_ms = clock::now_ms();
    worker.runtime.deliver(
        Observation::new(Kind::DaemonStarted, Subject::None, now_ms).with("how", how.as_str()),
    );
    if let Some(shared) = worker.shared.upgrade() {
        shared.plugins.finish_publication_startup();
    }
    worker.serve(receiver, &round);
}

/// Hands the session `pushed` placed on this machine. Placing follows each `[[directory]]`'s
/// symbolic links, so it runs with the session unlocked: a mount that does not answer would
/// otherwise stall every request the daemon serves.
fn place_pushed_settings(
    shared: &Shared,
    pushed: &super::PushedPluginSettings,
    physical: impl Fn(PathBuf) -> PathBuf,
) {
    let home = shared.lock().home().to_path_buf();
    let placed = pushed.placed(&home, physical);
    shared.lock().set_pushed_plugin_settings(placed);
    poison::lock(&shared.overlays, "daemon.overlays").configure(pushed.overlay_limits());
}

fn machine_of(shared: &Weak<Shared>) -> Machine {
    let Some(shared) = shared.upgrade() else { return Machine::default() };
    let machine = shared.api.machine();
    Machine {
        daemon: machine.source.map_or_else(String::new, |source| source.daemon),
        name: machine.name,
        version: machine.version,
        home: std::env::var("HOME").unwrap_or_default(),
    }
}

/// The built-in plugins: each directory in `builtin`, in name order. A directory that cannot be
/// read is answered for by name.
fn builtin_sources(builtin: &Path) -> (Vec<PluginSource>, Vec<Unreadable>) {
    let listed = std::fs::read_dir(builtin)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .inspect_err(|error| {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::error(
                    "plugin.builtins_unreadable",
                    fields! {
                        "path" => builtin.display(),
                        "error" => error,
                        "impact" => "no built-in plugin runs until this daemon is started again",
                        "check" => "the daemon's data directory, and whether the machine had run \
                                    out of open files",
                    },
                );
            }
        });
    let mut directories: Vec<PathBuf> = listed
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();
    let mut sources = Vec::new();
    let mut unreadable = Vec::new();
    for directory in directories {
        match PluginSource::from_dir(&directory, Layer::Builtin) {
            Ok(source) => sources.push(source),
            Err(error) => {
                let name = directory.file_name().unwrap_or_default().to_string_lossy().into_owned();
                log::error(
                    "plugin.load_failed",
                    fields! {
                        "plugin" => name,
                        "source" => Layer::Builtin.as_str(),
                        "error" => error,
                        "impact" => "this built-in plugin does not run on this machine",
                        "check" => "the daemon's data directory; it ships with the daemon, so a \
                                    broken one is a broken install",
                    },
                );
                unreadable.push(Unreadable {
                    directory: name,
                    named: Manifest::name_in(&directory),
                    error: error.to_string(),
                });
            }
        }
    }
    (sources, unreadable)
}

/// The `plugin.toml` of each built-in plugin that reads, by name. [`builtin_sources`] says why
/// one does not, once the worker loads them.
pub(super) fn builtin_manifests(builtin: &Path) -> BTreeMap<String, Manifest> {
    let Ok(entries) = std::fs::read_dir(builtin) else { return BTreeMap::new() };
    entries
        .flatten()
        .filter_map(|entry| PluginSource::from_dir(&entry.path(), Layer::Builtin).ok())
        .map(|source| (source.id().to_string(), source.manifest))
        .collect()
}

/// The copy of each plugin that takes the place of any other: the latest layer's that may.
fn leading(sources: &[PluginSource]) -> Vec<&PluginSource> {
    let replaces_every = |source: &&PluginSource| {
        sources.iter().all(|kept| kept.id() != source.id() || source.may_replace(kept))
    };
    let mut by_layer: Vec<&PluginSource> = sources.iter().filter(replaces_every).collect();
    by_layer.sort_by_key(|source| source.layer);
    let by_name: BTreeMap<&PluginId, &PluginSource> =
        by_layer.into_iter().map(|source| (source.id(), source)).collect();
    by_name.into_values().collect()
}

impl Worker {
    /// Loads the built-in plugins and what an app last pushed. A plugin that is not built in
    /// stays off while `disable --all-user` or `--no-scripts` is in force.
    fn load(&mut self) {
        if self.builtins.is_none() {
            let (sources, unreadable) = builtin_sources(&self.builtin);
            self.builtins = Some(sources);
            self.unreadable = unreadable;
        }
        let mut sources = self.builtins.clone().unwrap_or_default();
        let pushed = self.pushed.as_ref().map(|push| push.sources()).unwrap_or_default();
        // Told before any is left out below: a plugin that is off has been the one to write the
        // state kept under its name, and the built-in one that runs meanwhile must not take it.
        let all: Vec<_> = sources.iter().chain(&pushed).cloned().collect();
        let heirs: Vec<_> = leading(&all).into_iter().map(PluginSource::identity).collect();
        // With every plugin but the built-in ones off, a pushed one must not take a built-in one's
        // place, or neither would run.
        let (left_out, kept): (Vec<_>, Vec<_>) = pushed.into_iter().partition(|source| {
            self.user_disabled
                && !self.runtime.keeps_on(source.id())
                && sources.iter().any(|builtin| builtin.id() == source.id())
        });
        self.left_out = left_out.iter().map(|source| source.id().to_string()).collect();
        sources.extend(kept);
        if let Some(shared) = self.shared.upgrade() {
            let manifests = leading(&sources)
                .into_iter()
                .map(|source| (source.id().to_string(), source.manifest.clone()))
                .collect();
            shared.lock().set_plugin_manifests(manifests);
        }
        let settings = self.settings();
        let limits = self.pushed.as_ref().map(|push| push.settings.limits()).unwrap_or_default();
        self.runtime.set_workstation(
            self.pushed.as_ref().is_some_and(|push| !push.link_rules_generation.is_empty()),
        );
        if let Some(spawns) = &self.spawns {
            spawns.set_limit(limits.max_spawns);
        }
        if let Some(shared) = self.shared.upgrade() {
            let most = self.pushed.as_ref().map(|push| push.settings.max_typed_panes());
            shared
                .lock()
                .set_max_typed_panes(most.unwrap_or(super::settings::DEFAULT_MAX_TYPED_PANES));
            shared.pane_programs.set_limits(limits.clone());
        }
        if let Some(pool) = &self.pool {
            let threads = self.pushed.as_ref().and_then(|push| push.settings.threads());
            pool.set_places(threads.unwrap_or_else(pool::default_places));
        }
        self.runtime.set_limits(limits);
        self.runtime.adopt(&heirs);
        let failing: BTreeSet<PluginId> = self
            .runtime
            .load(&sources, &settings)
            .into_iter()
            .filter(|report| matches!(report.outcome, LoadOutcome::Failed { .. }))
            .map(|report| report.plugin)
            .collect();
        if let Some(shared) = self.shared.upgrade() {
            for _ in failing.difference(&self.failing) {
                shared.telemetry.failed(Subsystem::PluginLoad, ErrorCode::Failed);
            }
        }
        self.failing = failing;
        self.listened();
    }

    /// What `code/current` names, read at start: a daemon with no app attached runs it too.
    fn last_pushed(&self) -> Option<Arc<Push>> {
        let mut code = self.code.hold();
        code.sweep_at_start();
        match code.current()? {
            Ok(push) => {
                let push = Arc::new(push);
                code.run(Arc::clone(&push));
                drop(code);
                self.pushed_settings(&push);
                Some(push)
            }
            Err(error) => {
                log::error(
                    "plugin.pushed.unreadable",
                    fields! {
                        "error" => error,
                        "impact" => "only the built-in plugins run until an app pushes its \
                                     plugins again, which it does when it attaches",
                        "check" => "the disk the daemon's state is on",
                    },
                );
                None
            }
        }
    }

    fn pushed_settings(&self, push: &Push) {
        if let Some(shared) = self.shared.upgrade() {
            place_pushed_settings(&shared, &push.settings, super::settings::physical);
        }
    }

    fn load_push(&mut self, push: Arc<Push>, rejected: Vec<Rejected>) -> Reply {
        self.pushed_settings(&push);
        self.pushed = Some(push);
        for turned_away in &rejected {
            if let Ok(id) = PluginId::new(&turned_away.name) {
                let layer = turned_away.layer.unwrap_or(Layer::User);
                self.runtime.note_rejected(&id, layer, &turned_away.problem);
            }
        }
        self.rejected = rejected;
        self.load();
        self.plugins()
    }

    /// Every plugin's settings, as the session resolves them for each pane.
    fn settings(&self) -> Settings {
        let mut settings = self
            .shared
            .upgrade()
            .map(|shared| {
                let linked = shared.api.linked.plugin_placements();
                shared.lock().plugin_settings(&linked)
            })
            .unwrap_or_default();
        // The settings pushed for a plugin left out are its own, which the built-in one of the
        // same name may not declare; only `enabled` is for both.
        for name in &self.left_out {
            settings.keep_only_enablement(name);
        }
        settings
    }

    /// Reads every plugin's settings again if the session said they may have changed, which
    /// tells each plugin whose settings did `config.changed`.
    fn reconfigure(&mut self) {
        let Some(change) = self.feed.take_settings_change() else { return };
        let settings = self.settings();
        let (feed, pool) = (&self.feed, &self.pool);
        self.runtime.put_in_force(&settings, || {
            feed.put_in_force(change);
            if let Some(pool) = pool {
                pool.look_again();
            }
        });
    }

    /// Tells the session and the messaging service which kinds to build, and has them take what
    /// they hold now as what the plugins know.
    fn listened(&self) {
        self.feed.set_wanted(self.runtime.wanted());
        if let Some(shared) = self.shared.upgrade() {
            shared.messages().seed_plugins();
            shared.doorbell.nudge();
        }
    }

    fn serve(&mut self, receiver: &Receiver<ToWorker>, round: &Round) {
        // Waits for nothing at first, and takes the requests there are before any timer: a push
        // that came while the plugins were starting may be what `last_pushed` read and loaded, and
        // its answer must not wait for the timers that load left due.
        let mut sleep = Some(Duration::ZERO);
        while self.phase != Phase::Stopping {
            let now = clock::both();
            let upkeep = self.sweep_at.saturating_duration_since(now.daemon);
            let wait = match self.phase {
                // Its state is the successor's now: nothing here writes it until it resumes.
                Phase::Quiesced => round.nap(QUIESCED_WAIT),
                _ => round
                    .nap(sleep.map_or(upkeep, |sleep| sleep.min(upkeep)))
                    .min(self.rewrite_at.saturating_duration_since(now.machine)),
            };
            match receiver.recv_timeout(wait) {
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.save_everything();
                    return;
                }
            }
            let begun = round.begin();
            self.handle_waiting(receiver);
            self.deliver_queued(receiver);
            if self.phase == Phase::Serving {
                sleep = self.maintain();
                self.publish(false);
                self.tell_stopped();
            }
            if self.phase == Phase::Quiesced || sleep != Some(Duration::ZERO) {
                round.end(begun);
            }
        }
    }

    fn restoring(&mut self) -> bool {
        if !self.restored {
            if self.shared.upgrade().is_some_and(|shared| shared.lock().restoring()) {
                return true;
            }
            self.restored = true;
            // Drain any PaneOpened pushed before restoring cleared so every restored pane is
            // known to plugins before records reconcile or overdue timers fire.
            let queued = self.feed.take(usize::MAX);
            if !queued.is_empty() {
                self.reconfigure();
                self.runtime.deliver_all(queued);
            }
            self.runtime.reconcile_records();
            // Restore can finish after the worker took its batch. Deliver the remaining openings
            // before the first overdue timer runs.
            self.drain();
            // The plugins loaded before the panes were back, and an answer about a pane the
            // daemon did not know yet was passed over.
            self.runtime.ask_banner_answers();
        }
        false
    }

    /// What is due whatever the feed holds: the `resync` put off while restoring, the sweep of
    /// closed panes past their time with another try at writing what a handoff carried, and the
    /// timers with the saves they put off. None of it runs while the daemon is restoring. Says
    /// how long until the next timer.
    fn maintain(&mut self) -> Option<Duration> {
        if self.restoring() {
            return Some(RESTORING_POLL);
        }
        if let Some(dropped) = self.owed_resync.take() {
            self.resync(dropped, None);
        }
        for plugin in std::mem::take(&mut self.enabled_during_restore) {
            self.resync(0, Some(&plugin));
        }
        if clock::now() >= self.sweep_at {
            if let Some(shared) = self.shared.upgrade() {
                shared.lock().forget_expired_closed();
            }
            self.sweep_at = clock::now() + SWEEP;
        }
        if clock::machine_now() >= self.rewrite_at {
            self.retry_unwritten();
            self.rewrite_at = clock::machine_now() + REWRITE;
        }
        let overlay_deadline = if let Some(shared) = self.shared.upgrade() {
            let (notices, deadline) = {
                let mut overlays = poison::lock(&shared.overlays, "daemon.overlays");
                overlays.expire(clock::now_ms());
                (overlays.take_notices(), overlays.next_deadline_ms())
            };
            for (owner, notices) in notices {
                for notice in notices {
                    self.runtime.overlay_notice(&owner, notice);
                }
            }
            deadline.map(|deadline| Duration::from_millis(deadline.saturating_sub(clock::now_ms())))
        } else {
            None
        };
        let next = [self.runtime.run_timers(), overlay_deadline].into_iter().flatten().min();
        self.answer_waiting();
        let next = self.end_overdue_runs(next);
        self.answer_overdue_status(next)
    }

    fn retry_unwritten(&self) {
        if let Err(error) = self.store.retry_unwritten() {
            log::warn(
                "plugin.store.write_failed",
                fields! {
                    "error" => error,
                    "impact" => "a plugin's state carried by a handoff is still held only in \
                                 memory; if this daemon ends first, that plugin starts again \
                                 from what its file last held",
                    "check" => "the disk the daemon's state is on: is it full or read-only?",
                },
            );
        }
    }

    fn save_everything(&mut self) {
        self.retry_unwritten();
        self.runtime.flush();
    }

    /// `resync` now, or once the restore has finished.
    fn resync_after_gap(&mut self, dropped: u64) {
        if self.restoring() {
            self.owed_resync = Some(self.owed_resync.unwrap_or(0) + dropped);
        } else {
            self.resync(dropped, None);
        }
    }

    /// Delivers everything the feed holds, as the moment the plugins' state is exported is the
    /// last they hear on this daemon.
    fn drain(&mut self) {
        if let Some(dropped) = self.feed.closed_gap() {
            let queued = self.feed.take(usize::MAX);
            self.reconfigure();
            self.runtime.deliver_all(queued);
            self.resync_after_gap(dropped);
        }
        let queued = self.feed.take(usize::MAX);
        self.reconfigure();
        self.runtime.deliver_all(queued);
    }

    fn handle_waiting(&mut self, receiver: &Receiver<ToWorker>) {
        while self.phase != Phase::Stopping {
            let Ok(message) = receiver.try_recv() else { return };
            let streamed = matches!(message, ToWorker::SpawnReady(_));
            self.handle(message);
            if streamed {
                return;
            }
        }
    }

    /// Delivers what the feed holds, a batch at a time with requests and due timers between.
    /// After a gap, what was queued at that moment goes first, then `resync`, so that a feed kept
    /// full cannot put `resync` off.
    fn deliver_queued(&mut self, receiver: &Receiver<ToWorker>) {
        while self.phase == Phase::Serving {
            self.reconfigure();
            if let Some(dropped) = self.feed.closed_gap() {
                let queued = self.feed.take(usize::MAX);
                self.reconfigure();
                self.runtime.deliver_all(queued);
                self.resync_after_gap(dropped);
            }
            let batch = self.feed.take(BATCH);
            if batch.is_empty() {
                return;
            }
            // The session marks settings stale before it queues what they apply to, so taking
            // them after the batch delivers each observation against settings that cover it.
            self.reconfigure();
            self.runtime.deliver_all(batch);
            self.handle_waiting(receiver);
            if self.phase == Phase::Serving {
                self.maintain();
            }
        }
    }

    fn resync(&mut self, dropped: u64, plugin: Option<&PluginId>) {
        match plugin {
            Some(plugin) => {
                self.enabled_during_restore.remove(plugin);
            }
            None => self.enabled_during_restore.clear(),
        }
        self.reconfigure();
        if dropped > 0 {
            log::warn(
                "plugin.resync",
                fields! {
                    "dropped" => dropped,
                    "queued" => self.feed.queued(),
                    "impact" => "every plugin judges every pane and group again from how they \
                                 stand, rather than from what changed",
                    "check" => "plugin.observations.dropped just before this, and what slowed \
                                the plugins down",
                },
            );
        }
        let now_ms = clock::now_ms();
        let observation =
            Observation::new(Kind::Resync, Subject::None, now_ms).with("dropped", dropped);
        self.runtime.deliver(match plugin {
            Some(plugin) => observation.only_for(&PluginIdentity::named(plugin.clone())),
            None => observation,
        });
    }

    fn handle(&mut self, message: ToWorker) {
        self.take(message);
        self.answer_waiting();
    }

    /// Answers each caller whose handler waited on an intent and has gone on since.
    fn answer_waiting(&mut self) {
        if !self.waiting.is_empty() {
            for run in self.runtime.waiting_process_runs() {
                if let Some(asker) = self.waiting.get(&run) {
                    asker.waits_exec.store(true, Ordering::Release);
                }
            }
        }
        for (run, ran) in self.runtime.take_finished() {
            let Some(asker) = self.waiting.remove(&run) else {
                if let zeno_lua::runtime::Ran::Asks(prompt) = ran {
                    self.abandon_prompt(prompt.id);
                }
                continue;
            };
            let question = match &ran {
                zeno_lua::runtime::Ran::Asks(prompt) => Some(prompt.id),
                _ => None,
            };
            let reply = asker.reply.clone();
            // The caller stops waiting for its answer long before an intent has to end, and a
            // question it never hears of would hold its handler for good.
            if let Some(answer) = self.ran(ran, asker)
                && reply.send(answer).is_err()
                && let Some(prompt) = question
            {
                self.abandon_prompt(prompt);
            }
        }
    }

    fn command_runs_on(&self, argv: &[String], caller_pane: Option<&str>) -> RunsOn {
        let (name, words) = argv.split_first().expect("command_target has a name");
        self.runtime
            .commands()
            .into_iter()
            .find(|spec| spec.name == *name)
            .and_then(|spec| spec.runs_on(words, caller_pane).ok())
            .unwrap_or(RunsOn::Receiver)
    }

    fn leave_turned_off(&mut self, turned_off: &Path, no_scripts: bool) {
        for plugin in std::fs::read_to_string(turned_off).unwrap_or_default().lines() {
            if plugin == ALL_USER {
                self.runtime.disable_all_user();
                self.user_disabled = true;
            } else if let Ok(plugin) = PluginId::new(plugin) {
                self.runtime.leave_turned_off(plugin);
            }
        }
        let _ = std::fs::remove_file(turned_off);
        if no_scripts {
            self.runtime.disable_all_user();
            self.user_disabled = true;
        }
    }

    fn take(&mut self, message: ToWorker) {
        match message {
            ToWorker::Wake => {}
            ToWorker::Ask { asked, reply, interrupting, waits_exec } => {
                let loads = matches!(asked, Asked::Enable(_) | Asked::Disable { .. });
                let answer = |worker: &mut Worker| worker.answer(asked, &reply, waits_exec);
                self.carry_out(&reply, &interrupting, loads, answer);
            }
            ToWorker::Load { push, rejected, reply, interrupting, environment } => {
                let load = |worker: &mut Worker| {
                    if let Some(exec) = &worker.exec {
                        exec.set_environment(environment);
                    }
                    Some(worker.load_push(push, rejected))
                };
                self.carry_out(&reply, &interrupting, true, load);
            }
            ToWorker::CommandTarget { argv, caller_pane, reply } => {
                let _ = reply.send(self.command_runs_on(&argv, caller_pane.as_deref()));
            }
            ToWorker::Quiesce { reply } => {
                self.drain();
                self.runtime.quiesce();
                if let Some(shared) = self.shared.upgrade() {
                    poison::lock(&shared.overlays, "daemon.overlays").handoff();
                }
                self.phase = Phase::Quiesced;
                let mut states = self.runtime.export();
                for (plugin, bytes) in self.store.unwritten_states() {
                    if !states.iter().any(|(exported, _)| *exported == plugin) {
                        states.push((plugin, bytes));
                    }
                }
                let _ = reply.send(states);
            }
            ToWorker::Resume => {
                if self.phase == Phase::Quiesced {
                    self.phase = Phase::Serving;
                    self.runtime.resume();
                    for done in std::mem::take(&mut self.held) {
                        self.runtime.deliver(done);
                    }
                    for prompt in std::mem::take(&mut self.abandoned_while_quiesced) {
                        self.abandon_prompt(prompt);
                    }
                    self.resync(0, None);
                }
            }
            ToWorker::ExecFinished { id, result } => {
                if self.phase == Phase::Serving {
                    self.runtime.exec_finished(id, &result);
                    self.publish(false);
                }
            }
            ToWorker::SpawnReady(id) => self.spawn_ready(id),
            ToWorker::PidExited(id, exit) => self.pid_exited(id, exit),
            ToWorker::CaughtUp(asked) => {
                if let Some(asked) = self.asked_status.remove(&asked) {
                    let _ = asked.reply.send(self.status(&asked.name));
                }
            }
            ToWorker::Completed(done) => match self.phase {
                Phase::Serving => self.runtime.deliver(done),
                Phase::Quiesced => self.held.push(done),
                Phase::Stopping => {}
            },
            ToWorker::BannerAnswers { home, answers, all } => {
                // A plugin that resumes asks every home again.
                if self.phase == Phase::Serving {
                    // A plugin turned off for the pane since must not hear the answer.
                    self.reconfigure();
                    self.runtime.banner_answers_from(Some(&home), &answers, all);
                }
            }
            ToWorker::CarryBannerAnswer(answer) => {
                if let Some(shared) = self.shared.upgrade() {
                    crate::messages::carry_banner_answer(&shared, *answer);
                }
            }
            ToWorker::ConnectionClosed(connection) => self.connection_closed(connection),
            ToWorker::Stop { save } => {
                // What waits for a plugin still runs, so by the settings as they are now.
                if self.phase == Phase::Serving {
                    self.reconfigure();
                }
                self.runtime.stop_io();
                if save {
                    self.save_everything();
                }
                self.phase = Phase::Stopping;
            }
        }
    }

    fn spawn_ready(&mut self, id: ProcessId) {
        if self.phase == Phase::Serving {
            self.reconfigure();
        }
        self.runtime.process_ready(id);
    }

    fn pid_exited(&mut self, id: ProcessId, exit: PidExit) {
        if self.phase == Phase::Serving {
            self.reconfigure();
        }
        self.runtime.process_event(ProcessEvent::PidExited(id, exit));
    }

    /// Answers a request, and releases the plugins its asker stopped. `loads` says whether it
    /// loads plugins. A request with no answer yet is answered once its handler has gone on.
    fn carry_out(
        &mut self,
        reply: &Sender<Reply>,
        interrupting: &super::Interrupting,
        loads: bool,
        answer: impl FnOnce(&mut Worker) -> Option<Reply>,
    ) {
        self.interrupts.set_loading(loads);
        let answer = answer(self);
        self.interrupts.set_loading(false);
        interrupting.release(&self.interrupts);
        self.publish(loads);
        self.tell_telemetry();
        if let Some(answer) = answer {
            let _ = reply.send(answer);
        }
    }

    /// How a run stands, as its answer: the outcome, or the question the connection that asked
    /// is to show, which is remembered as shown to it. None for a run that waits on an intent,
    /// whose asker is kept to answer later.
    fn ran(&mut self, ran: zeno_lua::runtime::Ran, mut asker: Asker) -> Option<Reply> {
        use zeno_lua::runtime::Ran;
        let detail = match (ran, asker.connection) {
            (Ran::Done(outcome), _) => {
                self.record(asker.used.take(), outcome.exit);
                if matches!(asker.ran, Asking::LinkPreview { .. }) {
                    return Some(super::actions::loaded_preview(outcome));
                }
                let outcome = super::actions::outcome(outcome);
                match asker.ran {
                    Asking::Action => proto::answer::Detail::PluginActionOutcome(outcome),
                    Asking::Command => proto::answer::Detail::PluginCommandOutcome(outcome),
                    Asking::Script { .. } | Asking::LinkPreview { .. } => {
                        proto::answer::Detail::LuaRan(outcome)
                    }
                }
            }
            (Ran::Asks(prompt), Some(connection))
                if connection.protocol_minor < super::actions::shown_since(&prompt.asks.kind) =>
            {
                let _ = self.runtime.abandon_prompt(prompt.id);
                self.record(asker.used.take(), 1);
                return Some(Reply::refused(
                    "the action asked a question this version of Zeno cannot show; update Zeno \
                     and run it again",
                ));
            }
            (Ran::Asks(prompt), Some(connection)) => {
                self.prompts.insert(prompt.id, (connection.id, asker.used.take()));
                proto::answer::Detail::PluginPrompt(super::actions::prompt(prompt))
            }
            (Ran::Asks(prompt), None) => {
                let _ = self.runtime.abandon_prompt(prompt.id);
                self.record(asker.used.take(), 1);
                return Some(Reply::refused("the action asked a caller that cannot be asked"));
            }
            (Ran::Waits(run), _) => {
                self.waiting.insert(run, asker);
                return None;
            }
        };
        Some(Reply { detail: Some(Box::new(detail)), ..Reply::done() })
    }

    fn record(&self, used: Option<Used>, exit: i32) {
        if let Some(used) = used
            && let Some(shared) = self.shared.upgrade()
        {
            shared.telemetry.record(used.ended(exit));
        }
    }

    /// Ends a question that no window shows any more, once handlers may run.
    fn abandon_prompt(&mut self, prompt: u64) {
        self.prompts.remove(&prompt);
        if self.phase == Phase::Quiesced {
            self.abandoned_while_quiesced.push(prompt);
        } else {
            let _ = self.runtime.abandon_prompt(prompt);
        }
    }

    /// The person's answer to question `id`, from the connection it was shown to.
    fn answer_prompt(
        &mut self,
        id: u64,
        said: Option<PluginReply>,
        window_closed: bool,
        connection: AskedBy,
        reply: &Sender<Reply>,
        waits_exec: Arc<AtomicBool>,
    ) -> Option<Reply> {
        let is_shown_here = self.prompts.get(&id).is_some_and(|(over, _)| *over == connection.id);
        if is_shown_here && !window_closed && !self.runtime.awaits_answer(id) {
            self.prompts.remove(&id);
        }
        if self.prompts.get(&id).is_none_or(|(over, _)| *over != connection.id) {
            return Some(Reply::refused(
                "The plugin that asked this has stopped or reloaded, so it did not get your \
                 answer. Run its action again.",
            ));
        }
        if self.phase != Phase::Serving {
            // The window took the question down to answer it.
            self.abandon_prompt(id);
            return Some(Reply::refused(
                "Zeno is handing its panes to a newer version, so the plugin did not get your \
                 answer. Run its action again in a moment.",
            ));
        }
        let used = self.prompts.remove(&id).and_then(|(_, used)| used);
        let ran = if window_closed {
            self.runtime.abandon_prompt(id)
        } else {
            self.runtime.answer_prompt(id, said)
        };
        self.ran(
            ran,
            Asker {
                reply: reply.clone(),
                waits_exec,
                connection: Some(connection),
                ran: Asking::Action,
                used,
            },
        )
    }

    /// The answer to a request, or none for one whose handler waits on an intent: its asker is
    /// kept, and answered once the handler has gone on.
    fn answer(
        &mut self,
        asked: Asked,
        reply: &Sender<Reply>,
        waits_exec: Arc<AtomicBool>,
    ) -> Option<Reply> {
        match asked {
            Asked::RunAction(asked) => {
                let mut call = match asked.call() {
                    Ok(call) => call,
                    Err(reply) => return Some(reply),
                };
                let used = Used::action(&self.runtime, &asked.action, asked.caller);
                call.cause = asked.cause;
                let ran = match asked.connection {
                    Some(_) => self.runtime.start_action(&asked.action, &call),
                    None => self.runtime.start_action_without_window(&asked.action, &call),
                };
                let connection = asked.connection;
                self.ran(
                    ran,
                    Asker {
                        reply: reply.clone(),
                        waits_exec,
                        connection,
                        ran: Asking::Action,
                        used,
                    },
                )
            }
            Asked::AnswerPrompt { id, reply: said, window_closed, connection } => {
                self.answer_prompt(id, said, window_closed, connection, reply, waits_exec)
            }
            Asked::RunCommand(asked) => {
                let mut call = asked.call();
                let used = Used::command(&self.runtime, &asked, |pane| {
                    self.shared.upgrade().is_some_and(|shared| shared.lock().runs(pane))
                });
                call.cause = asked.cause;
                let ran = self.runtime.start_command(&asked.argv, &call);
                self.ran(
                    ran,
                    Asker {
                        reply: reply.clone(),
                        waits_exec,
                        connection: None,
                        ran: Asking::Command,
                        used,
                    },
                )
            }
            Asked::RunLua(script) => {
                let ran = self.runtime.start_eval(&script.eval());
                let until = clock::machine_now() + script.timeout();
                let (connection, ran_as) = (script.connection, Asking::Script { until });
                let waiting =
                    Asker { reply: reply.clone(), waits_exec, connection, ran: ran_as, used: None };
                self.ran(ran, waiting)
            }
            Asked::LoadLinkPreview(asked) => {
                let generation = self.pushed.as_ref().map(|push| &push.link_rules_generation);
                if generation != Some(&asked.generation) {
                    return Some(Reply::refused("the plugins changed since this link was matched"));
                }
                let call = match super::actions::hover(&asked) {
                    Ok(call) => call,
                    Err(reply) => return Some(reply),
                };
                let until = clock::machine_now() + proto::LINK_PREVIEW_TIMEOUT;
                let ran = self.runtime.start_link_preview(&asked.plugin, &asked.rule, &call);
                self.ran(
                    ran,
                    Asker {
                        reply: reply.clone(),
                        waits_exec,
                        connection: None,
                        ran: Asking::LinkPreview { until },
                        used: None,
                    },
                )
            }
            Asked::Status(name) => self.ask_status(name, reply),
            other => Some(self.answer_now(other)),
        }
    }

    /// Answers how a plugin stands once it has caught up: everything queued before the question is
    /// handled before it is answered, so a status read after an observation was queued says what
    /// that observation did.
    fn ask_status(&mut self, name: String, reply: &Sender<Reply>) -> Option<Reply> {
        let id = PluginId::new(&name).ok().filter(|_| self.phase == Phase::Serving);
        let Some(id) = id else { return Some(self.status(&name)) };
        self.drain();
        self.last_status += 1;
        let until = clock::machine_now() + CATCHING_UP;
        let asked = AskedStatus { name, reply: reply.clone(), until };
        self.asked_status.insert(self.last_status, asked);
        self.runtime.pass(&id, CaughtUp(self.last_status, self.sender.clone()));
        None
    }

    fn status(&self, name: &str) -> Reply {
        match self.reports().into_iter().rev().find(|report| report.name == name) {
            Some(report) => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginStatus(report))),
                ..Reply::done()
            },
            None => no_plugin(name),
        }
    }

    /// Answers how each plugin stands that has not caught up in time, and says how long until
    /// the next would be, or `next` when that is sooner.
    fn answer_overdue_status(&mut self, next: Option<Duration>) -> Option<Duration> {
        let now = clock::machine_now();
        let overdue: Vec<u64> = self
            .asked_status
            .iter()
            .filter(|(_, asked)| asked.until <= now)
            .map(|(number, _)| *number)
            .collect();
        for number in overdue {
            if let Some(asked) = self.asked_status.remove(&number) {
                let _ = asked.reply.send(self.status(&asked.name));
            }
        }
        let soonest = self.asked_status.values().map(|asked| asked.until).min();
        let soonest = soonest.map(|until| until.saturating_duration_since(now));
        next.into_iter().chain(soonest).min()
    }

    /// Answers a request that runs no action and no command.
    fn answer_now(&mut self, asked: Asked) -> Reply {
        let named = |name: &str| PluginId::new(name).map_err(Reply::refused);
        if let Some(refused) = self.refused_for_ephemeral(&asked) {
            return refused;
        }
        match asked {
            Asked::WatchLua(watch) => self.watch_lua(watch),
            Asked::StopPlugin { name, all_ephemeral } => self.stop_plugin(&name, all_ephemeral),
            Asked::List => self.plugins(),
            Asked::PublicationsReady => Reply::done(),
            Asked::ListActions => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginActions(self.actions()))),
                ..Reply::done()
            },
            Asked::RunAction(_)
            | Asked::AnswerPrompt { .. }
            | Asked::RunCommand(_)
            | Asked::RunLua(_)
            | Asked::LoadLinkPreview(_) => {
                Reply::refused("a request that runs a handler was answered as one that runs none")
            }

            Asked::ListCommands => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginCommands(
                    proto::PluginCommands {
                        commands: self
                            .runtime
                            .commands()
                            .into_iter()
                            .map(super::commands::describe)
                            .collect(),
                    },
                ))),
                ..Reply::done()
            },

            Asked::Status(name) => self.status(&name),
            Asked::Show(name) => match named(&name) {
                Ok(id) => self.show(&id),
                Err(refused) => refused,
            },
            Asked::Disable { all_user: true, .. } => {
                self.runtime.disable_all_user();
                self.user_disabled = true;
                // Loaded again so that a built-in plugin a pushed one replaced runs in its place.
                self.load();
                self.plugins()
            }
            Asked::Disable { name, all_user: false } => {
                let id = match named(&name) {
                    Ok(id) => id,
                    Err(refused) => return refused,
                };
                if self.runtime.disable(&id).is_none() {
                    return no_plugin(&name);
                }
                self.feed.set_wanted(self.runtime.wanted());
                self.plugins()
            }
            Asked::Enable(name) => match named(&name) {
                Ok(id) => self.enable(&id),
                Err(refused) => refused,
            },
            Asked::Forget(name) => {
                let id = match named(&name) {
                    Ok(id) => id,
                    Err(refused) => return refused,
                };
                if self.unreadable.iter().any(|unreadable| unreadable.is(&id))
                    || self.rejected.iter().any(|rejected| rejected.name == id.as_str())
                {
                    return Reply::refused(format!(
                        "the plugin `{id}` is installed and could not be loaded, and its state \
                         is what it will run on once it is fixed; `zeno plugin status {id}` \
                         says what is wrong with it"
                    ));
                }
                let pushed = self.pushed.as_ref().map(|push| push.sources()).unwrap_or_default();
                let pushed: Vec<_> = pushed.iter().map(PluginSource::identity).collect();
                match self.runtime.forget(&id, &pushed) {
                    Ok(()) => Reply::done(),
                    Err(why) => Reply::refused(why),
                }
            }
        }
    }

    /// Why a request that turns a plugin off or on, or forgets its state, is not carried out
    /// for an ephemeral one: it is not kept, so it has nothing to turn back on or to forget.
    fn refused_for_ephemeral(&self, asked: &Asked) -> Option<Reply> {
        let (Asked::Disable { name, all_user: false } | Asked::Enable(name) | Asked::Forget(name)) =
            asked
        else {
            return None;
        };
        let id = PluginId::new(name).ok()?;
        self.runtime.is_ephemeral(&id).then(|| {
            Reply::refused(format!(
                "`{id}` is an ephemeral plugin, which is stopped rather than turned off or \
                 forgotten: stop it with `zeno plugin stop {id}`"
            ))
        })
    }

    /// Loads an ephemeral plugin, and answers with its report.
    fn watch_lua(&mut self, watch: super::lua::Watch) -> Reply {
        let id = match PluginId::new(&watch.name) {
            Ok(id) => id,
            Err(why) => return Reply::refused(why),
        };
        if self.phase != Phase::Serving {
            return Reply::refused(crate::session::HANDING_OVER);
        }
        if self.unreadable.iter().any(|unreadable| unreadable.is(&id))
            || self.rejected.iter().any(|rejected| rejected.name == id.as_str())
        {
            return Reply::refused(format!(
                "A plugin named `{id}` was pushed here and not taken, and an ephemeral plugin \
                 takes no other's name. Give it another name."
            ));
        }
        let manifest = format!("name = \"{id}\"\napi = \"{}\"\n", zeno_lua::PLUGIN_API);
        let files = [("init.lua", watch.source.as_str())];
        let source = match PluginSource::in_memory(&manifest, &files, Layer::Ephemeral) {
            Ok(source) => source,
            Err(why) => return Reply::refused(why.to_string()),
        };
        self.reconfigure();
        let loaded = self.runtime.load_ephemeral(Ephemeral {
            source,
            owner_pane: watch.owner_pane,
            expires_at_ms: watch.ttl_ms.map(|ttl_ms| clock::now_ms().saturating_add(ttl_ms)),
        });
        if let Err(refused) = loaded {
            return Reply::refused(refused.explained(&id));
        }
        self.listened();
        if self.restoring() {
            self.enabled_during_restore.insert(id.clone());
        } else {
            self.resync(0, Some(&id));
        }
        match self.reports().into_iter().rev().find(|report| report.name == id.as_str()) {
            Some(report) => Reply {
                detail: Some(Box::new(proto::answer::Detail::PluginStatus(report))),
                ..Reply::done()
            },
            None => no_plugin(id.as_str()),
        }
    }

    /// Stops one ephemeral plugin, or all of them.
    fn stop_plugin(&mut self, name: &str, all_ephemeral: bool) -> Reply {
        if all_ephemeral {
            self.runtime.stop_all_ephemeral();
        } else {
            let id = match PluginId::new(name) {
                Ok(id) => id,
                Err(why) => return Reply::refused(why),
            };
            if !self.runtime.stop_ephemeral(&id) {
                let listed = self.reports().iter().any(|report| report.name == id.as_str());
                return if listed {
                    Reply::refused(format!(
                        "`{id}` is not an ephemeral plugin, so it is not stopped: \
                         `zeno plugin disable {id}` turns it off"
                    ))
                } else {
                    no_plugin(name)
                };
            }
        }
        self.feed.set_wanted(self.runtime.wanted());
        self.plugins()
    }

    /// Ends each script and link preview that still waits past its time, and says how long until the next would
    /// be, or `next` when that is sooner.
    fn end_overdue_runs(&mut self, next: Option<Duration>) -> Option<Duration> {
        let now = clock::machine_now();
        let due = |asker: &Asker| match asker.ran {
            Asking::Script { until } | Asking::LinkPreview { until } => Some(until),
            _ => None,
        };
        let overdue: Vec<u64> = self
            .waiting
            .iter()
            .filter(|(_, asker)| due(asker).is_some_and(|until| until <= now))
            .map(|(run, _)| *run)
            .collect();
        for run in overdue {
            match self.waiting.get(&run).map(|asker| asker.ran) {
                Some(Asking::LinkPreview { .. }) => self.end_link_preview(run),
                _ => self.end_script(run, proto::LUA_TIMED_OUT_EXIT, "The script timed out."),
            }
        }
        let soonest = self
            .waiting
            .values()
            .filter_map(due)
            .min()
            .map(|until| until.saturating_duration_since(now));
        match (next, soonest) {
            (Some(next), Some(soonest)) => Some(next.min(soonest)),
            (next, soonest) => next.or(soonest),
        }
    }

    /// Ends a script that waits, and answers whoever asked for it with what it printed.
    fn end_script(&mut self, run: u64, exit: i32, why: &str) {
        let Some(asker) = self.waiting.remove(&run) else { return };
        if let Some(mut outcome) = self.runtime.cancel_run(run, why) {
            outcome.exit = exit;
            let detail = proto::answer::Detail::LuaRan(super::actions::script_outcome(outcome));
            let _ = asker.reply.send(Reply { detail: Some(Box::new(detail)), ..Reply::done() });
        }
    }

    fn end_link_preview(&mut self, run: u64) {
        let Some(asker) = self.waiting.remove(&run) else { return };
        let why = format!(
            "the link preview took longer than {} s",
            proto::LINK_PREVIEW_TIMEOUT.as_secs()
        );
        self.runtime.give_up(run, &why);
        let _ = asker.reply.send(Reply::refused(why));
    }

    /// Control connection `connection` closed: its questions are abandoned and its scripts ended.
    fn connection_closed(&mut self, connection: u64) {
        let shown: Vec<u64> = self
            .prompts
            .iter()
            .filter(|(_, (shown_to, _))| *shown_to == connection)
            .map(|(prompt, _)| *prompt)
            .collect();
        for prompt in shown {
            self.abandon_prompt(prompt);
        }
        let scripts: Vec<u64> = self
            .waiting
            .iter()
            .filter(|(_, asker)| {
                asker.connection.is_some_and(|over| over.id == connection)
                    && matches!(asker.ran, Asking::Script { .. })
            })
            .map(|(run, _)| *run)
            .collect();
        for run in scripts {
            self.end_script(run, 1, "The script's caller went away.");
        }
        // Nobody is left to show a question from a handler this connection waits on.
        for asker in self.waiting.values_mut() {
            if asker.connection.is_some_and(|over| over.id == connection) {
                asker.connection = None;
            }
        }
    }

    fn enable(&mut self, id: &PluginId) -> Reply {
        if let Some(rejected) = self.rejected.iter().find(|rejected| rejected.name == id.as_str()) {
            return Reply::refused(format!("plugin {id}: {}", rejected.problem));
        }
        if let Some(unreadable) = self.unreadable.iter().find(|unreadable| unreadable.is(id)) {
            return Reply::refused(format!("plugin {id}: {}", unreadable.error));
        }
        self.reconfigure();
        let left_out = self.left_out.iter().any(|name| name == id.as_str());
        if left_out {
            // Its own copy was kept from the runtime, so that the built-in one ran in its place.
            self.runtime.keep_on(id);
            self.load();
        }
        let was_loaded = !left_out && self.runtime.is_loaded(id);
        let Some(report) = self.runtime.enable(id) else {
            return no_plugin(id.as_str());
        };
        self.listened();
        if !was_loaded
            && matches!(report.outcome, LoadOutcome::Loaded { .. })
            && self.phase == Phase::Serving
        {
            if self.restoring() {
                self.enabled_during_restore.insert(id.clone());
            } else {
                self.resync(0, Some(id));
            }
        }
        if let LoadOutcome::Failed { error } = report.outcome {
            return Reply::refused(format!("plugin {id} did not load: {error}"));
        }
        if matches!(
            report.outcome,
            LoadOutcome::NotLoaded(
                zeno_lua::runtime::NotLoaded::NeedsApi(_)
                    | zeno_lua::runtime::NotLoaded::StoreNewer
            )
        ) && let Some(failed) = self.reports().into_iter().find(|failed| {
            failed.name == id.as_str() && failed.source() == source_kind(report.layer)
        }) {
            return Reply::refused(format!("plugin {id}: {}", failed.problem));
        }
        self.plugins()
    }

    fn actions(&self) -> proto::PluginActions {
        proto::PluginActions {
            actions: self
                .runtime
                .actions()
                .into_iter()
                .map(|spec| super::actions::describe(spec, &self.home))
                .collect(),
            link_rules: None,
        }
    }

    /// Hands the session the pane types the plugins define, once all of them have been read.
    fn publish_types(&mut self) {
        let revision = self.runtime.types_revision();
        if self.types_revision == Some(revision) {
            return;
        }
        let Some(types) = self.runtime.pane_types() else { return };
        self.types_revision = Some(revision);
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().set_plugin_types(types);
        }
    }

    fn publish(&mut self, loaded_plugins: bool) {
        self.publish_types();
        let listening = self.runtime.listening_revision();
        if self.listening_revision != listening {
            self.listening_revision = listening;
            self.listened();
        }
        let actions = self.runtime.action_revision();
        let defaults = self.runtime.group_defaults_revision();
        let publish_actions = loaded_plugins || self.action_revision != actions;
        if !publish_actions && self.group_defaults_revision == defaults {
            return;
        }
        let Some(shared) = self.shared.upgrade() else { return };
        if publish_actions {
            self.action_revision = actions;
            let mut actions = self.actions();
            actions.link_rules = self.link_rules().map(Box::new);
            shared.lock().set_plugin_actions(actions);
        }
        if self.group_defaults_revision != defaults {
            self.group_defaults_revision = defaults;
            let defaults = self.runtime.group_defaults();
            shared.messages().set_group_defaults(defaults);
        }
    }

    fn link_rules(&self) -> Option<proto::PluginLinkRules> {
        use zeno_core::link_rules::MAX_RULES;

        let push = self.pushed.as_ref().filter(|push| !push.link_rules_generation.is_empty())?;
        let mut rules: Vec<_> = self.runtime.link_rules().take(MAX_RULES + 1).collect();
        let over_limit = rules.len() > MAX_RULES;
        if over_limit {
            rules.clear();
        }
        let rules = rules.into_iter().map(link_rule).collect();
        let failures = self
            .runtime
            .link_rule_failures()
            .map(|(plugin, detail)| proto::PluginLinkFailure {
                plugin: plugin.to_string(),
                detail: detail.unwrap_or_default().to_string(),
            })
            .chain(self.rejected.iter().filter_map(|rejected| {
                let plugin = PluginId::new(&rejected.name).ok()?;
                Some(proto::PluginLinkFailure { plugin: plugin.to_string(), detail: String::new() })
            }))
            .collect();
        Some(proto::PluginLinkRules {
            generation: push.link_rules_generation.clone(),
            rules,
            failures,
            over_limit,
        })
    }

    /// Says which plugins are turned on and which off. One that failed is still turned on.
    fn tell_telemetry(&self) {
        let Some(shared) = self.shared.upgrade() else { return };
        let statuses = self.runtime.status();
        // The copies a later layer replaced come before the one that runs.
        let by_name: BTreeMap<&str, Health> =
            statuses.iter().map(|status| (status.plugin.as_str(), status.health)).collect();
        let (disabled, enabled): (Vec<_>, Vec<_>) =
            by_name.into_iter().partition(|(_, health)| *health == Health::Disabled);
        let names = |plugins: Vec<(&str, Health)>| {
            plugins.into_iter().map(|(name, _)| name.to_string()).collect()
        };
        shared.telemetry.plugins_are(names(enabled), names(disabled));
    }

    fn plugins(&self) -> Reply {
        let plugins = proto::Plugins {
            running: true,
            plugins: self.reports(),
            builtin: self.builtin.display().to_string(),
            user_disabled: self.user_disabled,
            pushed_by: self.pushed.as_ref().map(|push| push.pushed_by.clone()).unwrap_or_default(),
        };
        Reply { detail: Some(Box::new(proto::answer::Detail::Plugins(plugins))), ..Reply::done() }
    }

    fn show(&self, id: &PluginId) -> Reply {
        let statuses = self.runtime.status();
        let Some(status) = statuses.iter().rev().find(|status| &status.plugin == id) else {
            return no_plugin(id.as_str());
        };
        if !matches!(status.health, Health::Ok | Health::Degraded | Health::Stopped) {
            return Reply::refused(format!(
                "plugin {id} is not loaded: {}",
                status.problem.as_deref().unwrap_or_default()
            ));
        }
        let Some(source) = self.runtime.source_in_layer(id, status.layer) else {
            return no_plugin(id.as_str());
        };
        let listed = self.reports().into_iter().find(|report| {
            report.name == id.as_str() && report.source() == source_kind(status.layer)
        });
        let registrations = [
            ("listener", &status.listeners),
            ("timer", &status.timers),
            ("action", &status.actions),
            ("command", &status.commands),
        ]
        .into_iter()
        .flat_map(|(kind, registrations)| {
            registrations.iter().map(move |registered| proto::PluginRegistration {
                kind: kind.to_string(),
                name: registered.handler.clone(),
                at: registered.at.clone(),
            })
        })
        .collect();
        let found = proto::PluginDescription {
            report: listed,
            manifest_toml: source.manifest_toml.clone(),
            api: source.manifest.api.to_string(),
            repository: source.repository.clone(),
            registrations,
            link_rules: self
                .runtime
                .link_rules()
                .filter(|rule| rule.plugin == id.as_str())
                .map(link_rule)
                .collect(),
            files: source
                .files
                .iter()
                .map(|(path, source)| proto::PluginSourceFile {
                    path: path.clone(),
                    source: source.clone(),
                })
                .collect(),
        };
        Reply {
            detail: Some(Box::new(proto::answer::Detail::PluginDescription(found))),
            ..Reply::done()
        }
    }

    /// Tells the person of each plugin that stopped doing some or all of its work
    /// (`docs/lua-plugins.md`, section 7.3), once per plugin per load.
    fn tell_stopped(&mut self) {
        let stopped = self.runtime.take_stopped();
        let Some(shared) = self.shared.upgrade() else { return };
        for stopped in stopped {
            let body = stopped_notice(&stopped);
            if let Err(why) = crate::messages::tell_person_as_zeno(&shared, &body) {
                log::warn(
                    "plugin.stopped.untold",
                    fields! {
                        "plugin" => stopped.plugin,
                        "why" => why,
                        "impact" => "the person is not told that the plugin stopped; \
                                     `zeno window` and `zeno plugin list` still say so",
                        "check" => "whether the message store could not write, or this daemon was \
                                    handing its panes over",
                    },
                );
            }
        }
    }

    /// Every plugin the runtime holds or passed over, and every built-in one it could not read.
    fn reports(&self) -> Vec<proto::PluginReport> {
        let statuses = self.runtime.status();
        let mut pending = self
            .shared
            .upgrade()
            .map(|shared| shared.plugins.verbs().pending_plugin_intents())
            .unwrap_or_default();
        let mut reports: Vec<proto::PluginReport> = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| {
                // The runtime lists the copies a later layer replaced before the one that runs.
                let replaced =
                    statuses[index + 1..].iter().any(|later| later.plugin == status.plugin);
                let mut report = report(status, replaced);
                if let Some(source) = self.runtime.source_in_layer(&status.plugin, status.layer) {
                    report.summary.clone_from(&source.manifest.summary);
                    if !replaced {
                        report.pending_intents =
                            pending.remove(&source.identity()).unwrap_or_default();
                    }
                }
                if status.layer == Layer::Package
                    && let Some(package) = self
                        .pushed
                        .as_ref()
                        .and_then(|push| push.package_of(status.plugin.as_str()))
                {
                    package.clone_into(&mut report.package);
                }
                if !replaced && matches!(status.health, Health::Ok | Health::Degraded) {
                    report.shadowed_commands = self.runtime.shadowed_commands(&status.plugin);
                }
                report
            })
            .collect();
        reports.extend(self.unreadable.iter().map(|unreadable| proto::PluginReport {
            name: unreadable.directory.clone(),
            source: proto::PluginSourceKind::Builtin.into(),
            health: proto::PluginHealth::Failed.into(),
            problem: format!("It could not be read: {}", unreadable.error),
            ..proto::PluginReport::default()
        }));
        reports.extend(self.rejected.iter().map(|rejected| proto::PluginReport {
            name: rejected.name.clone(),
            source: rejected.layer.map_or(proto::PluginSourceKind::Unspecified, source_kind).into(),
            health: proto::PluginHealth::Failed.into(),
            problem: format!(
                "The push held it, and this daemon would not take it: {}",
                rejected.problem
            ),
            ..proto::PluginReport::default()
        }));
        reports
    }
}

fn link_rule(rule: zeno_core::link_rules::PluginLinkRule) -> proto::PluginLinkRule {
    use zeno_core::link_rules::{PluginLayer, Target};

    proto::PluginLinkRule {
        plugin: rule.plugin,
        layer: match rule.layer {
            PluginLayer::Package => proto::PluginSourceKind::Package,
            PluginLayer::Local => proto::PluginSourceKind::Local,
            PluginLayer::User => proto::PluginSourceKind::User,
        }
        .into(),
        id: rule.id,
        priority: rule.priority,
        pattern: rule.rule.pattern,
        preview: rule.rule.preview.map(|preview| preview.source().to_string()),
        target: Some(match rule.rule.target {
            Target::Url(url) => proto::plugin_link_rule::Target::Url(url.source().to_string()),
            Target::Action(action) => proto::plugin_link_rule::Target::Action(action),
        }),
        overlay_preview: rule
            .rule
            .overlay
            .as_ref()
            .map(zeno_daemon_proto::overlay::link_preview_to_wire),
    }
}

/// What the person is told when a plugin stops: what stopped and how, what they lose, and the
/// two commands that answer it.
fn stopped_notice(stopped: &Stopped) -> String {
    let name = &stopped.plugin;
    let detail = ended(&stopped.detail);
    if let Some(remedy) = &stopped.remedy {
        return format!(
            "**Plugin `{name}`: {what}.** {detail} {impact}. {remedy}",
            what = stopped.what,
            impact = stopped.impact.trim_end_matches('.'),
        );
    }
    let built_in = if stopped.layer == Layer::Builtin {
        " It ships with Zeno, so this is likely a bug in Zeno itself."
    } else {
        ""
    };
    format!(
        "**Plugin `{name}`: {what}.** {detail} {impact} until it is reloaded.{built_in}\n\n\
         `zeno plugin enable {name}` loads it again once it is fixed, and \
         `zeno plugin disable {name}` turns it off.",
        what = stopped.what,
        impact = stopped.impact.trim_end_matches('.'),
    )
}

fn no_plugin(name: &str) -> Reply {
    Reply::not_there(format!(
        "this daemon has no plugin `{name}`; `zeno plugin list` names every plugin it found"
    ))
}

/// What the daemon answers before its plugins have started.
pub(super) fn not_running(asked: &Asked, builtin: &Path) -> Reply {
    match asked {
        Asked::ListActions => Reply {
            detail: Some(Box::new(proto::answer::Detail::PluginActions(
                proto::PluginActions::default(),
            ))),
            ..Reply::done()
        },
        Asked::ListCommands => Reply {
            detail: Some(Box::new(proto::answer::Detail::PluginCommands(
                proto::PluginCommands::default(),
            ))),
            ..Reply::done()
        },
        Asked::List => Reply {
            detail: Some(Box::new(proto::answer::Detail::Plugins(proto::Plugins {
                running: false,
                builtin: builtin.display().to_string(),
                ..proto::Plugins::default()
            }))),
            ..Reply::done()
        },
        _ => Reply::refused(super::NOT_STARTED),
    }
}

fn source_kind(layer: Layer) -> proto::PluginSourceKind {
    match layer {
        Layer::Builtin => proto::PluginSourceKind::Builtin,
        Layer::Package => proto::PluginSourceKind::Package,
        Layer::Local => proto::PluginSourceKind::Local,
        Layer::User => proto::PluginSourceKind::User,
        Layer::Ephemeral => proto::PluginSourceKind::Ephemeral,
    }
}

fn count(registered: usize) -> u32 {
    u32::try_from(registered).unwrap_or(u32::MAX)
}

fn report(status: &PluginStatus, replaced: bool) -> proto::PluginReport {
    let health = match status.health {
        _ if replaced => proto::PluginHealth::Shadowed,
        Health::Ok => proto::PluginHealth::Running,
        Health::Degraded => proto::PluginHealth::Degraded,
        Health::Stopped => proto::PluginHealth::Stopped,
        Health::Failed => proto::PluginHealth::Failed,
        Health::NotLoaded => proto::PluginHealth::NotLoaded,
        Health::Disabled => proto::PluginHealth::Disabled,
    };
    proto::PluginReport {
        name: status.plugin.to_string(),
        version: status.version.clone(),
        summary: String::new(),
        source: source_kind(status.layer).into(),
        health: health.into(),
        problem: status.problem.clone().unwrap_or_default(),
        listeners: count(status.listeners.len()),
        timers: count(status.timers.len()),
        actions: count(status.actions.len()),
        commands: count(status.commands.len()),
        shadowed_commands: Vec::new(),
        memory_bytes: status.memory_bytes as u64,
        shadows: status.shadows.map_or(proto::PluginSourceKind::Unspecified, source_kind).into(),
        store_bytes: status.store_bytes as u64,
        operations: count(status.operations),
        operations_forgotten: status.operations_forgotten,
        pending_intents: Vec::new(),
        spawn_active: status.spawn_active,
        spawn_total: status.spawn_total,
        spawn_lines_delivered: status.spawn_lines_delivered,
        spawn_lines_dropped: status.spawn_lines_dropped,
        invocations_total: status.invocations_total,
        errors_total: status.errors_total,
        breaker_trips_total: status.breaker_trips_total,
        slow_handlers_total: status.slow_handlers_total,
        cpu_us_total: status.cpu_us_total,
        cpu_us_max: status.cpu_us_max,
        memory_peak_bytes: status.memory_peak_bytes,
        exec_active: status.exec_active,
        exec_total: status.exec_total,
        exec_failed: status.exec_failed,
        exec_timed_out: status.exec_timed_out,
        exec_slowest_ms: status.exec_slowest_ms,
        intents_called: status.intents_called,
        intents_refused: status.intents_refused,
        recent_errors: status
            .recent_errors
            .iter()
            .map(|error| proto::PluginRecentError {
                at_ms: error.at_ms,
                handler: error.handler.clone(),
                message: error.message.clone(),
                traceback: error.traceback.clone(),
            })
            .collect(),
        owner_pane: status.owner_pane.clone().unwrap_or_default(),
        expires_at_ms: status.expires_at_ms,
        package: String::new(),
        disabled: status
            .disabled
            .iter()
            .map(|handler| proto::PluginHandler {
                handler: handler.handler.clone(),
                at: handler.at.clone(),
                failures: handler.failures,
                last_error: handler.last_error.clone(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use zeno_lua::host::{Called, Host, Intent, Pane, PluginStore, World};
    use zeno_lua::store::{Stored, StoredTimer};

    /// What went wrong and what it costs are two sentences, whether or not the first came with
    /// its full stop.
    #[test]
    fn a_stopped_plugins_notice_ends_what_went_wrong_before_what_it_costs() {
        for (detail, remedy, expected) in [
            (
                "module `init` requires itself",
                None,
                "module `init` requires itself. What the `user` plugin does is off until",
            ),
            ("It ran too long.", None, "It ran too long. What the `user` plugin does is off until"),
            (
                "It needs API 9",
                Some("Update Zeno."),
                "It needs API 9. What the `user` plugin does is off. Update Zeno.",
            ),
        ] {
            let said = stopped_notice(&Stopped {
                plugin: PluginId::new("user").unwrap(),
                layer: Layer::User,
                what: "it did not load".to_string(),
                detail: detail.to_string(),
                impact: "What the `user` plugin does is off".to_string(),
                remedy: remedy.map(str::to_string),
            });
            assert!(said.contains(expected), "{said}");
        }
    }

    fn built_in(name: &str) -> PluginIdentity {
        PluginIdentity { name: PluginId::new(name).unwrap(), source: "builtin".to_string() }
    }

    struct RestoredHost;

    impl Host for RestoredHost {
        fn world(&self) -> Arc<World> {
            Arc::new(World {
                panes: vec![Arc::new(Pane {
                    record: zeno_api::Pane {
                        pane: "late".to_string(),
                        ..zeno_api::Pane::default()
                    },
                    owned: true,
                    machine: String::new(),
                    floating: None,
                })],
                ..World::default()
            })
        }
        fn call(&self, _: &PluginIdentity, _: &str, _: Intent) -> Called {
            unreachable!("test plugin submits no intents")
        }
        fn cancel(&self, _: &PluginIdentity, _: &str) {}
        fn read(&self, _: &PluginIdentity, _: &str) -> Option<zeno_lua::host::Bound> {
            None
        }
        fn forget(&self, _: &PluginIdentity, _: &str) {}
        fn adopt(&self, _: &PluginIdentity) {}
        fn publish(
            &self,
            _: &PluginId,
            _: zeno_lua::host::Publication,
            _: Option<&zeno_lua::host::Cause>,
        ) -> Result<(), zeno_lua::host::Refused> {
            Ok(())
        }
    }

    /// A `[[directory]]` is placed with the session unlocked, since following its links can wait
    /// on a mount that does not answer, and the session takes the placed paths.
    #[test]
    fn pushed_directories_are_placed_with_the_session_unlocked() {
        let scratch =
            std::env::temp_dir().join(format!("zeno-placed-unlocked-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let (shared, _events) = crate::session::tests::session(&scratch.join("state.json"));
        let pushed = super::super::PushedPluginSettings::parse(
            r#"{ "directory": [ { "path": "/src/link", "plugins": { "tidy": { "after": "2m" } } } ] }"#,
        )
        .unwrap();
        let placed = std::cell::RefCell::new(Vec::new());
        place_pushed_settings(&shared, &pushed, |path| {
            assert!(!shared.session.is_locked(), "{path:?} was placed under the session lock");
            placed.borrow_mut().push(path);
            PathBuf::from("/src/real")
        });
        assert_eq!(placed.into_inner(), [PathBuf::from("/src/link")]);
        let pane = zeno_lua::host::PanePlacement {
            pane: "far".to_string(),
            harness: None,
            directory: "/src/real/x".to_string(),
        };
        let settings = shared.lock().linked_pane_settings(&pane).unwrap();
        assert_eq!(settings["tidy"]["after"], "2m");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn finish_restore_drains_queued_pane_openings_before_firing_timers() {
        let root = std::env::temp_dir().join(format!("zeno-worker-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let builtin = root.join("builtin");
        let plugin_dir = builtin.join("panes");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            "name = \"panes\"\nversion = \"1.0.0\"\napi = \"0.3\"\n",
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("init.lua"),
            r#"
zeno.on("pane.opened", function(ev)
  zeno.store:set("opened:" .. ev.pane, true)
end)
zeno.on("timer", function(ev)
  zeno.store:set("fired:" .. ev.key, ev.pane or "none")
  zeno.store:set("fired_after_open", zeno.store:get("opened:" .. (ev.pane or "")) == true)
end)
"#,
        )
        .unwrap();

        let state_dir = root.join("state");
        let code_dir = root.join("code");
        let store = FilePluginStore::in_directory(state_dir.clone());
        let id = built_in("panes");
        let mut stored = Stored::empty(&id);
        stored.timers.push(StoredTimer {
            key: "late".to_string(),
            at_ms: 1,
            pane: Some("late".to_string()),
            data: serde_json::Value::Null,
        });
        store.save(&id, &stored).unwrap();

        let feed = Arc::new(Feed::new());
        let clock = Arc::new(PluginClock::new());
        let runtime =
            Runtime::new(Box::new(RestoredHost), clock, Box::new(store.clone()), Limits::default());
        let mut worker = Worker {
            home: String::new(),
            exec: None,
            spawns: None,
            runtime,
            pool: None,
            sender: WorkerSender::channel().0,
            asked_status: BTreeMap::new(),
            last_status: 0,
            action_revision: 0,
            group_defaults_revision: 0,
            listening_revision: 0,
            types_revision: None,
            feed: Arc::clone(&feed),
            shared: Weak::new(),
            builtin,
            builtins: None,
            unreadable: Vec::new(),
            rejected: Vec::new(),
            phase: Phase::Serving,
            interrupts: Arc::new(zeno_lua::Interrupts::default()),
            user_disabled: false,
            restored: false,
            prompts: HashMap::new(),
            abandoned_while_quiesced: Vec::new(),
            waiting: HashMap::new(),
            owed_resync: None,
            enabled_during_restore: BTreeSet::new(),
            store: store.clone(),
            sweep_at: clock::now() + SWEEP,
            rewrite_at: clock::machine_now() + REWRITE,
            held: Vec::new(),
            code: Code::new(code_dir),
            pushed: None,
            left_out: Vec::new(),
            failing: BTreeSet::new(),
        };
        worker.load();
        // Stage the exact race: restore finished (shared is not restoring), while PaneOpened("late")
        // is still queued in the feed and maintain() runs next.
        feed.push(Observation::new(Kind::PaneOpened, Subject::Pane("late".to_string()), 10));
        worker.maintain();
        worker.save_everything();

        let after = store.load(&id).unwrap().unwrap();
        assert_eq!(after.global.get("fired:late"), Some(&serde_json::json!("late")));
        assert_eq!(after.global.get("opened:late"), Some(&serde_json::json!(true)));
        assert_eq!(after.global.get("fired_after_open"), Some(&serde_json::json!(true)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finish_restore_keeps_queued_observations_grouped_by_batch() {
        let root =
            std::env::temp_dir().join(format!("zeno-worker-restore-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let builtin = root.join("builtin");
        let plugin_dir = builtin.join("batching");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            "name = \"batching\"\nversion = \"1.0.0\"\napi = \"0.3\"\n",
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("init.lua"),
            r#"
local function record(step)
  local log = zeno.store:get("log") or {}
  log[#log + 1] = step
  zeno.store:set("log", log)
end
zeno.on("pane.facts", function() record("facts") end)
zeno.on("pane.session", function() record("session") end)
zeno.watch_panes({ "pane.facts", "pane.session" }, {}, function() record("watch") end)
"#,
        )
        .unwrap();

        let state_dir = root.join("state");
        let code_dir = root.join("code");
        let store = FilePluginStore::in_directory(state_dir);
        let id = built_in("batching");
        let feed = Arc::new(Feed::new());
        let clock = Arc::new(PluginClock::new());
        let runtime =
            Runtime::new(Box::new(RestoredHost), clock, Box::new(store.clone()), Limits::default());
        let mut worker = Worker {
            home: String::new(),
            exec: None,
            spawns: None,
            runtime,
            pool: None,
            sender: WorkerSender::channel().0,
            asked_status: BTreeMap::new(),
            last_status: 0,
            action_revision: 0,
            group_defaults_revision: 0,
            listening_revision: 0,
            types_revision: None,
            feed: Arc::clone(&feed),
            shared: Weak::new(),
            builtin,
            builtins: None,
            unreadable: Vec::new(),
            rejected: Vec::new(),
            phase: Phase::Serving,
            interrupts: Arc::new(zeno_lua::Interrupts::default()),
            user_disabled: false,
            restored: false,
            prompts: HashMap::new(),
            abandoned_while_quiesced: Vec::new(),
            waiting: HashMap::new(),
            owed_resync: None,
            enabled_during_restore: BTreeSet::new(),
            store: store.clone(),
            sweep_at: clock::now() + SWEEP,
            rewrite_at: clock::machine_now() + REWRITE,
            held: Vec::new(),
            code: Code::new(code_dir),
            pushed: None,
            left_out: Vec::new(),
            failing: BTreeSet::new(),
        };
        worker.load();
        feed.push_batch(vec![
            Observation::new(Kind::PaneFacts, Subject::Pane("late".to_string()), 10),
            Observation::new(Kind::PaneSession, Subject::Pane("late".to_string()), 10),
        ]);
        worker.maintain();
        worker.save_everything();

        let after = store.load(&id).unwrap().unwrap();
        assert_eq!(
            after.global.get("log"),
            Some(&serde_json::json!(["watch", "facts", "session", "watch"])),
            "both listeners in one batch should run before the watch runs once"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
