//! The daemon's Lua plugins (`docs/lua-plugins.md`, section 4): one thread, `plugins`, runs
//! every plugin's handlers in a [`zeno_lua::Runtime`], fed by what the session and the
//! messaging service accept.
//!
//! Two rules keep it from deadlocking. The worker holds no lock while Lua runs: reading the
//! world takes a lock, copies and lets go. And no thread waits on the worker while holding the
//! session or the messages lock: a request that needs the worker's answer is carried out once
//! the session is let go ([`crate::session::Handled::Plugin`] and
//! [`crate::session::Handled::PushPlugins`]).

pub(crate) mod actions;
pub(crate) mod commands;
mod exec;
pub(crate) mod files;
mod host;
pub(crate) mod lua;
pub(crate) use host::{PluginClock, banner_answer};
mod observe;
mod pid;
mod pool;
pub(crate) use zeno_lua::pane_events as pane_deltas;
mod pushed;
mod schedule;
mod settings;
mod shared_copy;
mod spawn;
mod store;
pub(crate) mod usage;
mod worker;
pub(crate) mod workspace;
mod world;
mod write_turns;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::plugin_prompt::PluginReply;
use zeno_lua::command::RunsOn;
use zeno_lua::host::{Kind, Observation, PluginId, PluginIdentity, Wanted};

pub(crate) use observe::{MessageObserver, PaneObserver, message_posted, wants_pane_observation};
pub(crate) use settings::{
    COMPACTION, DEFAULT_MAX_TYPED_PANES, PaneAt as PluginSettingsPane,
    Placed as PlacedPluginSettings, Pushed as PushedPluginSettings, settings_harness,
};
pub(crate) use world::{mirrored as mirrored_pane, pane as plugin_pane};

use crate::clock;
use crate::programs::Login;
use crate::session::{Reply, Shared};
use crate::settle::{self, Round};
use crate::verbs::Verbs;
pub(crate) use worker::ToWorker;

/// How many observations wait for the worker before one more is dropped (section 4.4).
const QUEUE: usize = 4096;

/// How long a request waits for the worker's answer. A handler runs to its own budget, so this
/// is reached only by a worker stuck in native code or a long queue of timers.
const ASKING: Duration = Duration::from_secs(30);
const ASKING_EXEC: Duration = zeno_lua::host::MAX_EXEC_TIMEOUT.saturating_add(ASKING);

/// How long a handoff waits for the worker to stop and hand over every plugin's state. Longer than
/// the worker waits for the plugins to finish what they run.
const QUIESCING: Duration = Duration::from_secs(10);

/// How long a handoff waits for the intent being carried out when it freezes them.
const FREEZING: Duration = Duration::from_secs(5);

/// How long a stopping daemon waits for the worker to save every store.
const STOPPING: Duration = Duration::from_secs(5);

/// How a daemon came to be serving, which `daemon.started` tells every plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Started {
    /// With nothing saved.
    Fresh,
    /// With the tabs a previous run saved coming back.
    Restored,
    /// With the panes another daemon handed over.
    Handoff,
}

impl Started {
    fn as_str(self) -> &'static str {
        match self {
            Started::Fresh => "fresh",
            Started::Restored => "restored",
            Started::Handoff => "handoff",
        }
    }
}

/// The commands the built-in plugins register, each with its plugin, claimed before any has loaded:
/// one turned off, replaced or failed from the start registers nothing, its commands must still not
/// be a package's to take without `replaces`, and running one says which plugin is off. A test holds
/// this to the plugins in the repository.
pub(crate) const BUILTIN_COMMANDS: &[(&str, &str)] = &[("watch", "watch")];

pub(crate) const ASK_TIMED_OUT: &str =
    "this daemon's plugins did not answer within 30 s; the queued request's outcome is unknown";

const EXEC_TIMED_OUT: &str =
    "this daemon's plugin did not finish its handler after waiting on exec; its outcome is unknown";

pub(crate) fn answer_timed_out(reason: &str) -> bool {
    matches!(reason, ASK_TIMED_OUT | EXEC_TIMED_OUT)
}

pub(crate) const NOT_STARTED: &str = "this daemon has not started its plugins yet, which it does \
    as it begins to serve; ask again in a moment";

const STOPPED: &str = "this daemon's plugins have stopped";

/// The control connection that asked for something, and the protocol minor it speaks, which says
/// which questions its window can show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AskedBy {
    pub(crate) id: u64,
    pub(crate) protocol_minor: u32,
}

/// What a request asks of the plugins (`SessionRequest.ListPlugins` and the rest).
#[derive(Debug, Clone)]
pub(crate) enum Asked {
    List,
    ListActions,
    ListCommands,
    PublicationsReady,
    RunAction(Box<actions::Invocation>),
    /// The person's answer to a question an action asked, from control connection `connection`.
    AnswerPrompt {
        id: u64,
        reply: Option<PluginReply>,
        /// The window that showed it is gone, so the handler may ask nothing more.
        window_closed: bool,
        connection: AskedBy,
    },
    RunCommand(commands::Invocation),
    Status(String),
    Show(String),
    Disable {
        name: String,
        all_user: bool,
    },
    Enable(String),
    Forget(String),
    RunLua(lua::Script),
    LoadLinkPreview(zeno_daemon_proto::LoadLinkPreview),
    WatchLua(lua::Watch),
    StopPlugin {
        name: String,
        all_ephemeral: bool,
    },
}

impl Asked {
    /// The same question, as asked over control connection `connection`.
    pub(crate) fn over(mut self, connection: AskedBy) -> Asked {
        match &mut self {
            Asked::RunAction(asked) => asked.connection = Some(connection),
            Asked::AnswerPrompt { connection: over, .. } => *over = connection,
            Asked::RunLua(script) => script.connection = Some(connection),
            _ => {}
        }
        self
    }

    /// The question a session request puts to the plugins, if it puts one.
    pub(crate) fn of(request: zeno_daemon_proto::session_request::Request) -> Option<Asked> {
        use zeno_daemon_proto::session_request::Request as S;
        Some(match request {
            S::ListPlugins(_) => Asked::List,
            S::ListPluginActions(_) => Asked::ListActions,
            S::RunPluginAction(asked) => Asked::RunAction(Box::new(asked.into())),
            S::AnswerPluginPrompt(asked) => Asked::AnswerPrompt {
                id: asked.id,
                reply: actions::reply(&asked),
                window_closed: asked.window_closed,
                connection: AskedBy::default(),
            },
            S::ListPluginCommands(_) => Asked::ListCommands,
            S::RunPluginCommand(asked) => Asked::RunCommand(asked.into()),
            S::PluginStatus(asked) => Asked::Status(asked.name),
            S::ShowPlugin(asked) => Asked::Show(asked.name),
            S::DisablePlugin(asked) => {
                Asked::Disable { name: asked.name, all_user: asked.all_user }
            }
            S::EnablePlugin(asked) => Asked::Enable(asked.name),
            S::ForgetPlugin(asked) => Asked::Forget(asked.name),
            S::RunLua(asked) => Asked::RunLua(asked.into()),
            S::LoadLinkPreview(asked) => Asked::LoadLinkPreview(asked),
            S::WatchLua(asked) => Asked::WatchLua(asked.into()),
            S::StopPlugin(asked) => {
                Asked::StopPlugin { name: asked.name, all_ephemeral: asked.all_ephemeral }
            }
            _ => return None,
        })
    }
}

/// The observations waiting for the worker, and which kinds any plugin wants. Shared by the
/// session and the messaging service, which push under their own locks: a push takes this lock
/// only to append, and never waits on Lua.
#[derive(Debug)]
pub(crate) struct Feed {
    wanted: AtomicU64,
    queue: Mutex<VecDeque<Observation>>,
    next_batch: AtomicU64,
    /// Set when an observation was dropped, until the worker has told every plugin to judge
    /// again.
    gap: AtomicBool,
    dropped: AtomicU64,
    /// Set when a pane's resolved settings may have changed, until the worker has read them
    /// again. Read before each batch, so a batch is judged on settings at least as new as it.
    settings_stale: AtomicBool,
    /// How often the settings may have changed, and how many of those changes the plugins have.
    settings_changes: AtomicU64,
    settings_in_force: AtomicU64,
    wake: WorkerSender,
}

/// The way to the worker.
#[derive(Debug, Clone)]
pub(crate) struct WorkerSender(Sender<ToWorker>);

impl WorkerSender {
    pub(crate) fn channel() -> (WorkerSender, Receiver<ToWorker>) {
        let (sender, receiver) = mpsc::channel();
        (WorkerSender(sender), receiver)
    }

    #[expect(clippy::result_large_err, reason = "what the channel's own send returns")]
    pub(crate) fn send(&self, message: ToWorker) -> Result<(), mpsc::SendError<ToWorker>> {
        settle::handed_off();
        self.0.send(message)
    }
}

impl Feed {
    #[cfg(test)]
    pub(crate) fn new() -> Feed {
        Feed::waking(WorkerSender::channel().0)
    }

    fn waking(wake: WorkerSender) -> Feed {
        Feed {
            wanted: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            next_batch: AtomicU64::new(1),
            gap: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            settings_stale: AtomicBool::new(false),
            settings_changes: AtomicU64::new(0),
            settings_in_force: AtomicU64::new(0),
            wake,
        }
    }

    pub(crate) fn wants(&self, kind: Kind) -> bool {
        Wanted::from_bits(self.wanted.load(Ordering::Relaxed)).wants(kind)
    }

    pub(crate) fn wants_any(&self, kinds: &[Kind]) -> bool {
        let wanted = Wanted::from_bits(self.wanted.load(Ordering::Relaxed));
        kinds.iter().any(|&kind| wanted.wants(kind))
    }

    /// Whether any plugin runs: each running plugin wants at least the pane kinds the runtime
    /// acts on itself.
    pub(crate) fn any_wanted(&self) -> bool {
        self.wanted.load(Ordering::Relaxed) != 0
    }

    pub(crate) fn set_wanted(&self, wanted: Wanted) {
        self.wanted.store(wanted.bits(), Ordering::Relaxed);
    }

    /// Queues an observation some plugin wants. A full queue drops it, and the worker tells every
    /// plugin to judge again once it has caught up.
    pub(crate) fn push(&self, observation: Observation) {
        if !self.wants(observation.kind) {
            return;
        }
        self.append(std::iter::once(observation));
    }

    pub(crate) fn push_batch(&self, mut observations: Vec<Observation>) {
        let wanted = Wanted::from_bits(self.wanted.load(Ordering::Relaxed));
        observations.retain(|observation| wanted.wants(observation.kind));
        self.append(observations.into_iter());
    }

    fn append(&self, observations: impl ExactSizeIterator<Item = Observation>) {
        let count = observations.len();
        if count == 0 {
            return;
        }
        let mut queue = poison::lock(&self.queue, "daemon.plugins.queue");
        if count > QUEUE.saturating_sub(queue.len()) {
            drop(queue);
            self.dropped.fetch_add(u64::try_from(count).unwrap_or(u64::MAX), Ordering::Relaxed);
            if !self.gap.swap(true, Ordering::AcqRel) {
                log::warn(
                    "plugin.observations.dropped",
                    fields! {
                        "queued" => QUEUE,
                        "impact" => "plugins miss what changed until they are told to judge \
                                     every pane and group again, which follows once they catch \
                                     up",
                        "check" => "plugin.handler.timeout records just before this: a slow \
                                    handler is what lets the queue fill",
                    },
                );
            }
            return;
        }
        settle::handed_off();
        let woke = queue.is_empty();
        let batch_id = if count > 1 { self.next_batch.fetch_add(1, Ordering::Relaxed) } else { 0 };
        queue.extend(observations.map(|mut observation| {
            observation.batch_id = batch_id;
            observation
        }));
        drop(queue);
        if woke {
            let _ = self.wake.send(ToWorker::Wake);
        }
    }

    pub(crate) fn overlays_changed(&self) {
        let _ = self.wake.send(ToWorker::Wake);
    }

    fn tell_worker(&self, message: ToWorker) {
        let _ = self.wake.send(message);
    }

    /// Has the worker read every plugin's settings again before its next batch. No plugin begins
    /// anything until it has them. Never waits.
    pub(crate) fn settings_changed(&self) {
        self.settings_changes.fetch_add(1, Ordering::AcqRel);
        if !self.settings_stale.swap(true, Ordering::AcqRel) {
            let _ = self.wake.send(ToWorker::Wake);
        }
    }

    /// The number of the last change of settings when the plugins do not have it yet, for
    /// [`Self::put_in_force`] once they do.
    fn take_settings_change(&self) -> Option<u64> {
        let stale = self.settings_stale.swap(false, Ordering::AcqRel);
        stale.then(|| self.settings_changes.load(Ordering::Acquire))
    }

    fn put_in_force(&self, change: u64) {
        self.settings_in_force.store(change, Ordering::Release);
    }

    fn settings_are_in_force(&self) -> bool {
        self.settings_in_force.load(Ordering::Acquire)
            == self.settings_changes.load(Ordering::Acquire)
    }

    /// Takes up to `most` observations, oldest first, plus the rest of the last batch.
    pub(crate) fn take(&self, most: usize) -> Vec<Observation> {
        let mut queue = poison::lock(&self.queue, "daemon.plugins.queue");
        let mut count = most.min(queue.len());
        if let Some(last) = count.checked_sub(1).and_then(|last| queue.get(last))
            && last.batch_id != 0
        {
            count +=
                queue.iter().skip(count).take_while(|next| next.batch_id == last.batch_id).count();
        }
        queue.drain(..count).collect()
    }

    /// When an observation was dropped: how many, with the gap closed.
    fn closed_gap(&self) -> Option<u64> {
        self.gap.swap(false, Ordering::AcqRel).then(|| self.dropped.swap(0, Ordering::Relaxed))
    }

    fn queued(&self) -> usize {
        poison::lock(&self.queue, "daemon.plugins.queue").len()
    }
}

/// What [`Shared`] holds of the plugins: the feed, and the worker once it has started.
#[derive(Debug)]
pub(crate) struct Plugins {
    feed: Arc<Feed>,
    verbs: Arc<Verbs>,
    /// The thread per linked machine the plugins' traffic for it runs on.
    carriers: crate::messages::Carriers,
    sender: WorkerSender,
    round: Round,
    receiver: Mutex<Option<Receiver<ToWorker>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    publications_ready: AtomicBool,
    /// Where each plugin's store is kept.
    state: PathBuf,
    /// Where the built-in plugins are read from.
    builtin: PathBuf,
    /// Where the plugins an app pushed are kept.
    code: pushed::Code,
    /// Set here, on the thread a request arrives on, so a disable or a push stops the plugins it
    /// turns off or replaces while one of their handlers runs on the worker.
    interrupts: Arc<zeno_lua::Interrupts>,
    /// The control connections that ran an action whose handler may ask the person.
    asked_over: Mutex<std::collections::BTreeSet<u64>>,
    login: Arc<Login>,
}

/// Set by `zeno-daemon --no-scripts`: only the built-in plugins run, as they do with
/// `ZENO_NO_SCRIPTS=1`, so that a broken `init.lua` is out of the way.
pub(crate) static NO_SCRIPTS: AtomicBool = AtomicBool::new(false);

fn no_scripts() -> bool {
    NO_SCRIPTS.load(Ordering::Relaxed) || std::env::var("ZENO_NO_SCRIPTS").is_ok_and(|on| on == "1")
}

impl Plugins {
    /// The plugins of the daemon on `socket`, reading built-in plugins from `builtin`. Nothing
    /// runs until [`Plugins::start`].
    pub(crate) fn new(socket: &Path, builtin: PathBuf) -> Plugins {
        let (sender, receiver) = WorkerSender::channel();
        Plugins {
            feed: Arc::new(Feed::waking(sender.clone())),
            verbs: Arc::new(Verbs::new(sender.clone(), socket)),
            carriers: crate::messages::Carriers::default(),
            sender,
            round: Round::default(),
            receiver: Mutex::new(Some(receiver)),
            worker: Mutex::new(None),
            publications_ready: AtomicBool::new(false),
            state: socket.with_extension("plugins").join("state"),
            code: pushed::Code::new(socket.with_extension("plugins").join("code")),
            builtin,
            interrupts: Arc::default(),
            asked_over: Mutex::default(),
            login: Arc::new(Login::new(std::env::vars_os().collect())),
        }
    }

    /// The environment that programs run with here.
    pub(crate) fn login(&self) -> Arc<Login> {
        Arc::clone(&self.login)
    }

    pub(crate) fn feed(&self) -> Arc<Feed> {
        Arc::clone(&self.feed)
    }

    /// Whether a plugin runs on this daemon, or the plugins are still loading.
    pub(crate) fn any_running(&self) -> bool {
        self.started() && self.feed.any_wanted()
    }

    /// The thread per linked machine the plugins' traffic for it runs on.
    pub(crate) fn carriers(&self) -> &crate::messages::Carriers {
        &self.carriers
    }

    pub(crate) fn verbs(&self) -> Arc<Verbs> {
        Arc::clone(&self.verbs)
    }

    #[cfg(debug_assertions)]
    pub(crate) fn visit(&self) -> settle::Came<'_> {
        let asked = self.round.ask(false);
        let _ = self.sender.0.send(ToWorker::Wake);
        Box::new(move || self.round.came_round(asked))
    }

    /// A control connection closed: the questions it was shown are answered with nothing, and
    /// the scripts it waits on are ended.
    pub(crate) fn connection_closed(&self, connection: u64) {
        // Most connections ran neither, and the plugins' thread is not woken for those.
        let shown = poison::lock(&self.asked_over, "daemon.plugins.asked_over").remove(&connection);
        if shown {
            let _ = self.sender.send(ToWorker::ConnectionClosed(connection));
        }
    }

    /// Control connection `connection` is about to run an action whose handler may ask, or a
    /// script. Said before the run is sent rather than once a question is shown: a run can
    /// outlast the connection that waited on it, and its question would then wait forever.
    pub(super) fn may_ask_over(&self, connection: u64) {
        poison::lock(&self.asked_over, "daemon.plugins.asked_over").insert(connection);
    }

    /// Tells the plugins answers to their banners that `home`, another machine, keeps. `all` says
    /// these are every answer `home` holds for this machine's plugins.
    pub(crate) fn banner_answers(
        &self,
        home: String,
        answers: Vec<(PluginIdentity, zeno_lua::host::BannerAnswer)>,
        all: bool,
    ) {
        let (from, count) = (home.clone(), answers.len());
        let _ = self.sender.send(ToWorker::BannerAnswers { home, answers, all });
        log::debug(
            "plugin.banner_answers_queued",
            fields! { "machine" => from, "answers" => count },
        );
    }

    /// Starts the worker, which writes `carried` over the store files, loads the built-in
    /// plugins and tells them how the daemon started. Called once, when the daemon serves; a
    /// second call does nothing.
    pub(crate) fn start(
        &self,
        shared: Weak<Shared>,
        how: Started,
        carried: Vec<(PluginIdentity, Vec<u8>)>,
    ) {
        let Some(receiver) = poison::lock(&self.receiver, "daemon.plugins.receiver").take() else {
            return;
        };
        // Until the plugins have loaded and said what they listen for, everything is kept, so a
        // pane the restore brings back meanwhile is still told as opened.
        self.feed.set_wanted(Wanted::ALL);
        // Before the daemon serves: a pane's setting for a built-in plugin, given right after a
        // start, is checked against its manifest rather than refused as for no plugin.
        if let Some(shared) = shared.upgrade() {
            shared.lock().seed_plugin_manifests(worker::builtin_manifests(&self.builtin));
        }
        self.verbs.start(shared.clone());
        let starting = worker::Starting {
            shared,
            verbs: Arc::clone(&self.verbs),
            feed: Arc::clone(&self.feed),
            state: self.state.clone(),
            builtin: self.builtin.clone(),
            code: self.code.clone(),
            no_scripts: no_scripts(),
            how,
            carried,
            interrupts: Arc::clone(&self.interrupts),
            round: self.round.clone(),
            sender: self.sender.clone(),
            login: self.login(),
        };
        self.login.await_probe();
        let entry = self.round.start();
        let spawned = std::thread::Builder::new().name("plugins".to_string()).spawn(move || {
            entry.here();
            worker::run(&receiver, starting);
        });
        match spawned {
            Ok(handle) => *poison::lock(&self.worker, "daemon.plugins.worker") = Some(handle),
            Err(error) => {
                self.login.answer(None, false);
                log::error(
                    "plugin.worker.no_thread",
                    fields! {
                        "error" => error,
                        "impact" => "no plugin runs on this daemon; panes and messaging work as \
                                     they do without plugins",
                        "check" => "whether the daemon is out of threads",
                    },
                );
            }
        }
    }

    pub(crate) fn started(&self) -> bool {
        poison::lock(&self.worker, "daemon.plugins.worker").is_some()
    }

    pub(crate) fn finish_publication_startup(&self) {
        self.publications_ready.store(true, Ordering::Release);
    }

    pub(crate) fn wait_for_publications(&self) -> Result<(), String> {
        if self.publications_ready.load(Ordering::Acquire) || !self.started() {
            return Ok(());
        }
        let ready = self.ask(Asked::PublicationsReady);
        if ready.outcome == zeno_daemon_proto::Outcome::Done { Ok(()) } else { Err(ready.reason) }
    }

    /// Asks the worker and waits for its answer. Never called with the session or messages lock
    /// held.
    pub(crate) fn ask(&self, asked: Asked) -> Reply {
        if !self.started() {
            return worker::not_running(&asked, &self.builtin);
        }
        let turning_off = match &asked {
            Asked::Disable { name, all_user } => {
                Some(if *all_user { worker::ALL_USER.to_string() } else { name.clone() })
            }
            _ => None,
        };
        let interrupting = Interrupting::of(&asked);
        interrupting.stop(&self.interrupts);
        // The worker ends a script at its own time, so the wait for its answer outlasts that.
        let patience = match &asked {
            Asked::RunLua(script) => ASKING.saturating_add(script.timeout()),
            _ => ASKING,
        };
        let (reply, answer) = mpsc::channel();
        let waits_exec = Arc::new(AtomicBool::new(false));
        if let Err(unsent) = self.sender.send(ToWorker::Ask {
            asked,
            reply,
            interrupting,
            waits_exec: Arc::clone(&waits_exec),
        }) {
            if let ToWorker::Ask { interrupting, .. } = unsent.0 {
                interrupting.release(&self.interrupts);
            }
            return Reply::refused(STOPPED);
        }
        match answer.recv_timeout(patience) {
            Ok(answer) => answer,
            Err(mpsc::RecvTimeoutError::Timeout) if waits_exec.load(Ordering::Acquire) => answer
                .recv_timeout(ASKING_EXEC.saturating_sub(ASKING))
                .unwrap_or_else(|_| Reply::refused(EXEC_TIMED_OUT)),
            Err(_) => turning_off.as_deref().map_or_else(
                || Reply::refused(ASK_TIMED_OUT),
                |plugin| self.turn_off_at_next_start(plugin),
            ),
        }
    }

    /// Takes what an app pushed: checks it and writes it as the generation that runs, on this
    /// thread, then has the worker load it and waits for its answer. Never called with the
    /// session or messages lock held.
    pub(crate) fn push(&self, set: zeno_daemon_proto::session_request::SetPlugins) -> Reply {
        if !self.started() {
            return Reply::refused(NOT_STARTED);
        }
        let keep_link_rules_generation = set.keep_link_rules_generation;
        if keep_link_rules_generation && let Err(why) = self.wait_for_publications() {
            return Reply::refused(why);
        }
        let (push, rejected) = match pushed::check(set) {
            Ok(checked) => checked,
            Err(why) => return Reply::refused(why),
        };
        for one in &rejected {
            log::warn(
                "plugin.pushed.rejected",
                fields! {
                    "plugin" => one.name,
                    "problem" => one.problem,
                    "impact" => "this plugin does not run here, and a built-in plugin of its name \
                                 runs in its place; the rest of the push runs",
                    "check" => "`zeno plugin list` names it with its problem; fix the plugin \
                                and save, which pushes again",
                },
            );
        }
        match self.write_and_send(push, rejected, keep_link_rules_generation) {
            Ok(answer) => {
                answer.recv_timeout(ASKING).unwrap_or_else(|_| Reply::refused(ASK_TIMED_OUT))
            }
            Err(why) => Reply::refused(why),
        }
    }

    /// Writes `push` and gives it to the worker, with the pushed code held for both, so that the
    /// worker loads pushes in the order they were written.
    fn write_and_send(
        &self,
        mut push: pushed::Push,
        rejected: Vec<pushed::Rejected>,
        keep_link_rules_generation: bool,
    ) -> Result<Receiver<Reply>, String> {
        let mut code = self.code.hold_open();
        // Stopped while this waited, perhaps for a daemon that has read the code by now.
        if !self.started() {
            return Err(STOPPED.to_string());
        }
        if keep_link_rules_generation {
            push.link_rules_generation = code.link_rules_generation().to_string();
        }
        if let Err(error) = code.install(&push) {
            log::error(
                "plugin.pushed.unwritten",
                fields! {
                    "error" => error,
                    "impact" => "the plugins pushed before go on running; the ones just pushed \
                                 do not",
                    "check" => "the disk the daemon's state is on: is it full or read-only?",
                },
            );
            return Err(format!("the pushed plugins could not be written: {error}"));
        }
        let environment = crate::programs::login_environment();
        let push = Arc::new(push);
        let interrupting = Interrupting::Replaced(code.run(Arc::clone(&push)));
        interrupting.stop(&self.interrupts);
        let (reply, answer) = mpsc::channel();
        let load = ToWorker::Load {
            push,
            rejected,
            reply,
            interrupting: interrupting.clone(),
            environment,
        };
        if self.sender.send(load).is_err() {
            interrupting.release(&self.interrupts);
            return Err(STOPPED.to_string());
        }
        Ok(answer)
    }

    /// What a disable does when the worker it waits on does not answer, perhaps because the
    /// plugin to turn off is what holds it: the next daemon to start here starts the plugin
    /// turned off.
    fn turn_off_at_next_start(&self, plugin: &str) -> Reply {
        let file = self.state.with_file_name(worker::TURNED_OFF);
        let mut listed = std::fs::read_to_string(&file).unwrap_or_default();
        listed.push_str(plugin);
        listed.push('\n');
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| crate::persist::write(&file, listed.as_bytes()));
        match written {
            Ok(()) => Reply::refused(format!(
                "{ASK_TIMED_OUT}. The next time this daemon starts, it starts {} turned off",
                if plugin == worker::ALL_USER {
                    "every plugin that is not built in"
                } else {
                    plugin
                }
            )),
            Err(error) => Reply::refused(format!(
                "{ASK_TIMED_OUT}, and recording the plugin to start turned off failed too: {error}"
            )),
        }
    }

    pub(crate) fn command_target(
        &self,
        argv: &[String],
        caller_pane: Option<&str>,
    ) -> Result<RunsOn, Reply> {
        if argv.is_empty() || !self.started() {
            return Ok(RunsOn::Receiver);
        }
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(ToWorker::CommandTarget {
                argv: argv.to_vec(),
                caller_pane: caller_pane.map(str::to_owned),
                reply,
            })
            .map_err(|_| Reply::refused(STOPPED))?;
        answer
            .recv_timeout(ASKING)
            .map_err(|_| Reply::refused("this daemon could not look up the plugin command"))
    }

    /// Stops carrying plugins' intents out, for a handoff, and waits for the one being carried
    /// out. Handlers still run and their intents wait, to be dropped if the handoff succeeds
    /// and carried out by [`Plugins::resume`] if it does not. A push waits too, once the one being
    /// written is done.
    pub(crate) fn freeze(&self) -> Result<(), String> {
        if self.verbs.freeze(FREEZING) {
            if self.code.close(FREEZING) {
                return Ok(());
            }
            return Err(format!(
                "pushed plugins being written were not done within {} s",
                FREEZING.as_secs()
            ));
        }
        Err(format!(
            "a verb being carried out did not finish within {} s, or its journal could not be \
             written (the log's verbs.store.write_failed says why)",
            FREEZING.as_secs()
        ))
    }

    /// Stops every handler and timer, saves every store and answers with every plugin's state
    /// as held in memory, for a handoff, once [`Plugins::freeze`] has stopped their intents.
    /// What arrives meanwhile waits for [`Plugins::resume`].
    pub(crate) fn quiesce(&self) -> Result<Vec<(PluginIdentity, Vec<u8>)>, String> {
        if !self.started() {
            return Ok(Vec::new());
        }
        let (reply, answer) = mpsc::channel();
        self.sender.send(ToWorker::Quiesce { reply }).map_err(|_| STOPPED.to_string())?;
        self.interrupts.ask_to_yield(true);
        let answered = answer.recv_timeout(QUIESCING);
        self.interrupts.ask_to_yield(false);
        answered.map_err(|_| {
            let busy = self.interrupts.busy().map(|busy| format!(": {busy}")).unwrap_or_default();
            format!(
                "this daemon's plugins did not stop within {} s to hand their state over{busy}",
                QUIESCING.as_secs()
            )
        })
    }

    /// Runs handlers, timers and intents again after a handoff that failed.
    pub(crate) fn resume(&self) {
        self.verbs.thaw();
        self.code.open();
        let _ = self.sender.send(ToWorker::Resume);
    }

    /// Ends the worker. `save` says whether it writes every store first: not when another
    /// daemon has been handed the files, and the intents still waiting are dropped for it.
    pub(crate) fn stop(&self, save: bool) {
        self.verbs.stop();
        self.carriers.stop();
        let Some(worker) = poison::lock(&self.worker, "daemon.plugins.worker").take() else {
            return;
        };
        // A push that waited out a handoff finds no worker, and is refused.
        self.code.open();
        let _ = self.sender.send(ToWorker::Stop { save });
        let deadline = clock::machine_now() + STOPPING;
        while !worker.is_finished() && clock::machine_now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if worker.is_finished() {
            let _ = worker.join();
        } else {
            log::warn(
                "plugin.worker.unstopped",
                fields! {
                    "impact" => "what a plugin wrote in its last second may not be saved",
                    "check" => "plugin.handler.timeout records just before this",
                },
            );
        }
    }
}

#[cfg(test)]
mod builtin_commands {
    use zeno_lua::loader::{Layer, PluginSource};
    use zeno_lua::testing::Harness;

    /// Every command a built-in plugin registers is one the daemon claims for it, and no other.
    #[test]
    fn the_claimed_commands_are_those_the_built_in_plugins_register() {
        let plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut registered = Vec::new();
        for entry in std::fs::read_dir(&plugins).expect("the repository's plugins/") {
            let directory = entry.unwrap().path();
            if !directory.join("plugin.toml").is_file() {
                continue;
            }
            let source = PluginSource::from_dir(&directory, Layer::Builtin)
                .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
            let harness = Harness::new(&source)
                .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
            let plugin = source.id().to_string();
            registered
                .extend(harness.command_names().into_iter().map(|name| (name, plugin.clone())));
        }
        let mut claimed: Vec<(String, String)> = super::BUILTIN_COMMANDS
            .iter()
            .map(|(command, plugin)| (command.to_string(), plugin.to_string()))
            .collect();
        registered.sort();
        claimed.sort();
        assert_eq!(claimed, registered, "BUILTIN_COMMANDS is not what the plugins register");
    }
}

/// Which plugins a request stops while it waits for the worker: the one a disable names, every
/// plugin that is not built in for `disable --all-user`, and those a push replaces or takes away.
/// The worker releases them once it has carried the request out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Interrupting {
    Nothing,
    Plugin(PluginId),
    Replaced(Vec<PluginId>),
    NotBuiltIn,
}

impl Interrupting {
    fn of(asked: &Asked) -> Interrupting {
        match asked {
            Asked::Disable { all_user: true, .. } => Interrupting::NotBuiltIn,
            Asked::Disable { name, all_user: false } => {
                PluginId::new(name).map_or(Interrupting::Nothing, Interrupting::Plugin)
            }
            _ => Interrupting::Nothing,
        }
    }

    fn stop(&self, interrupts: &zeno_lua::Interrupts) {
        match self {
            Interrupting::Nothing => {}
            Interrupting::Plugin(plugin) => interrupts.stop(plugin),
            Interrupting::Replaced(plugins) => {
                for plugin in plugins {
                    interrupts.stop_replaced(plugin);
                }
            }
            Interrupting::NotBuiltIn => interrupts.stop_not_built_in(),
        }
    }

    pub(crate) fn release(&self, interrupts: &zeno_lua::Interrupts) {
        match self {
            Interrupting::Nothing => {}
            Interrupting::Plugin(plugin) => interrupts.release(plugin),
            Interrupting::Replaced(plugins) => {
                for plugin in plugins {
                    interrupts.release_replaced(plugin);
                }
            }
            Interrupting::NotBuiltIn => interrupts.release_not_built_in(),
        }
    }
}

#[cfg(test)]
mod batches {
    use super::*;
    use zeno_lua::host::Subject;

    #[test]
    fn an_observation_batch_stays_whole_when_it_crosses_a_read_boundary() {
        let feed = Feed::new();
        let mut wanted = Wanted::NONE;
        wanted.add(Kind::PaneChanged);
        feed.set_wanted(wanted);

        let changed =
            |pane: &str| Observation::new(Kind::PaneChanged, Subject::Pane(pane.to_owned()), 0);
        feed.push(changed("first"));
        feed.push_batch(vec![changed("one"), changed("one")]);
        feed.push_batch(vec![changed("one"), changed("one")]);

        let taken = feed.take(2);
        assert_eq!(taken.len(), 3);
        assert_eq!(taken[0].batch_id, 0);
        assert_ne!(taken[1].batch_id, 0);
        assert_eq!(taken[1].batch_id, taken[2].batch_id);
        let later = feed.take(2);
        assert_eq!(later.len(), 2);
        assert_ne!(taken[1].batch_id, later[0].batch_id);
        assert_eq!(later[0].batch_id, later[1].batch_id);
        assert!(feed.take(2).is_empty());
    }
}
