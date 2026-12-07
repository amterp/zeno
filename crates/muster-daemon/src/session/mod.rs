//! Everything the daemon holds, and every control request's effect on it.
//!
//! One lock over all of it. A request takes the lock, changes what it changes, and emits its
//! events to every subscriber's queue while still holding it; the connection then queues the
//! answer, once any deferred work is done. That is the whole of the ordering the protocol promises: events
//! before the answer that names the last of them, and a subscription's snapshot before any event
//! after it. Nothing on a pane's output path takes this lock.
//!
//! Nothing holding this lock waits on a pane's lock, which attaching holds while it formats a
//! replay of a pane's whole history. Work on a pane's terminal that a request causes - hanging
//! it up, applying new settings - is left on the session as [`Deferred`] and done by the
//! [`Locked`] guard once the lock is let go, before the connection answers.
//!
//! Three requests let go of the lock part way, because each waits on something slow that would
//! otherwise stall every connection and every exit with it. A pane create waits for its process
//! to change directory and exec, and a directory can be on a hung mount: the create is checked
//! and its names reserved under the lock, the process starts without it, and the pane is
//! placed, its events emitted and its answer queued, under the lock again. `send_manifests` compiles
//! manifests and reads the override directory without it, and `pane.read` formats its page
//! without it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, RwLockWriteGuard, Weak};

use muster_core::color::parse_color;
use muster_core::compaction::{Resolved, Source, Withheld};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::helpers::MakerHearing;
use muster_daemon_proto::version::FLOATING_PANES;
use muster_daemon_proto::{self as proto, compaction as thresholds, making};
use prost::Message;
use proto::answer::Detail;

use crate::restart::{self, Restarting, Unrestartable};
use proto::event::Event as Payload;
use proto::request::Service;
use proto::{Outcome, pane_request, session_request, tab_request};

use crate::api::{Api, Cause};
use crate::attention::{self, Attention};
use crate::canvas::{self, Canvas, Document, Failure as CanvasFailure, Store};
use crate::compaction::{self, Asked, Compaction, NotQueued, Pending, Rank, Ticket};
use crate::control::Outbox;
use crate::daemon_log::DaemonLog;
use crate::data::Data;
use crate::detect::{self, Detecting, Loaded};
use crate::effects::{self, Report, Reported, Reports};
use crate::facts;
use crate::messages::{
    Block, BlockNotice, BlockNoticeClaim, Declared, Dispatched, Doorbell, Messages, Over, Peers,
    agent_to_come,
};
use crate::operations::{Operations, Record};
use crate::pane::{Ended, Pane, PaneBody, PaneIo, Process, TerminalPane, Turns, TypedBy, Watching};
use crate::persist::{self, Persister, Tab};
use crate::program_resume;
use crate::pty::{self, Grid, Launch};
use crate::ready_line;
use crate::screen::{self, Appearance, Screen, Settled};
use crate::server::Socket;
use crate::spawn;
use crate::state_since;
use crate::tab_layout::{self, Layout};
use crate::tree::{self, Node, Resized};
use muster_core::floating::Bounds;
use muster_detect::Manifests;
use muster_verbs::{Expect, GuardWord, PaneFacts, UseId, Want};

/// Where the daemon finds and is found.
#[derive(Debug)]
pub(crate) struct Places {
    /// Where a pane starts when nothing says where.
    pub(crate) home: PathBuf,
    /// Where detection reads harness directories and a person's overrides from.
    pub(crate) detection: detect::Directories,
    pub(crate) resume_rules: Option<PathBuf>,
    pub(crate) reachable: spawn::Reachable,
    /// The daemon's own executable, which a `replace` starts unless told otherwise.
    pub(crate) executable: Option<PathBuf>,
    /// What the daemon gives its shells: the terminfo entry and the shell integration.
    pub(crate) data: Data,
    /// The daemon's own log, which a client can follow. None when logging is off.
    pub(crate) log: Option<Arc<DaemonLog>>,
}

/// What a daemon starts from besides its places: what it writes its state with, and the
/// settings the state it found held.
#[derive(Debug)]
pub(crate) struct Saved {
    pub(crate) persister: Arc<Persister>,
    pub(crate) settings: Option<proto::Settings>,
    /// The panes the API made, by operation id. Loaded with the settings, before the socket is
    /// served, so that a program's first request after a restart already finds them; [`restore`]
    /// runs once serving has begun.
    pub(crate) pane_operations: Vec<Record<persist::Made>>,
    /// The closed panes a reopen can still bring back, loaded with the settings for the same
    /// reason.
    pub(crate) closed_panes: Vec<persist::ClosedPane>,
    /// Whether saved tabs are to come back ([`restore`]).
    pub(crate) restoring: bool,
}

/// Why the daemon exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    /// A `stop` answered, or a signal: every pane is closed first.
    Asked,
    /// Every pane was handed to a new daemon, which serves the socket now: nothing is closed,
    /// and nothing of the socket's is removed.
    HandedOff,
}

/// What every thread of the daemon shares.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) session: Mutex<Session>,
    pub(crate) images: crate::images::Images,
    pub(crate) canvases: Store,
    /// Messages between agents, under a lock of their own (see [`crate::messages`]).
    pub(crate) messages: Mutex<Messages>,
    /// Held while prompt reports are taken from the session and applied to the messages, so two
    /// threads apply them in the order they were made, and a thread finding none left knows the
    /// one before it has applied its own. Taken before either lock above.
    pub(crate) applying_prompt_reports: Mutex<()>,
    /// Rings agents in panes once they can be rung.
    pub(crate) doorbell: Doorbell,
    /// Links to other machines' daemons, which groups span machines over.
    pub(crate) peers: Peers,
    pub(crate) machine_links: crate::machine_links::MachineLinks,
    /// The manifests panes are detected by, which the doorbell reads a prompt with too.
    pub(crate) detecting: Arc<Detecting>,
    /// Told when the daemon should exit, and why.
    pub(crate) stopping: Sender<Stop>,
    pub(crate) instance: u64,
    pub(crate) socket: Socket,
    /// Every API connection and its subscription, which code holding either lock above publishes
    /// to (MIP-10).
    pub(crate) api: Arc<Api>,
    /// The Lua plugins, which both locks above tell what they accepted.
    pub(crate) plugins: crate::plugins::Plugins,
}

impl Shared {
    #[expect(clippy::too_many_lines, reason = "one field for each thing the daemon holds")]
    pub(crate) fn new(
        instance: u64,
        stopping: Sender<Stop>,
        inherited: Vec<(OsString, OsString)>,
        places: Places,
        saved: Saved,
        socket: Socket,
    ) -> Arc<Shared> {
        let Places { home, detection, resume_rules, reachable, executable, data, log } = places;
        let resume_policy = program_resume::Policy::new(resume_rules, home.clone());
        resume_policy.validate();
        let Saved { persister, settings, pane_operations, closed_panes, restoring } = saved;
        let plugins = crate::plugins::Plugins::new(&socket.path, data.plugins());
        let built = Arc::new_cyclic(|shared: &Weak<Shared>| {
            let (reports, received) = Reports::channel();
            let publishing = shared.clone();
            let publisher = std::thread::Builder::new()
                .name("publish".to_string())
                .spawn(move || effects::publish(&received, &publishing));
            if let Err(error) = publisher {
                log::error(
                    "daemon.publisher.no_thread",
                    fields! {
                        "error" => error,
                        "impact" => "no pane's title, directory, agent state, bell or \
                                     notification will be published by this daemon",
                        "check" => "whether the daemon is out of threads",
                    },
                );
            }
            persister.start(shared.clone());
            let shared = shared.clone();
            let ended: Ended = Arc::new(move |serial, status| {
                if let Some(shared) = shared.upgrade() {
                    shared.lock().ended(serial, status);
                }
            });
            let mut settings = settings.unwrap_or_default();
            settings.shell.get_or_insert_default();
            let settled = Arc::new(Settled {
                generation: 0,
                appearance: Appearance::of(&settings),
                scrollback: scrollback(&settings),
                scroll_multiplier: settings.scroll_multiplier.unwrap_or(1.0),
            });
            let detecting = Detecting::start(detection);
            let api = crate::api::of_daemon(&socket.path, instance);
            api.set_plugin_feed(plugins.feed());
            let mut messages = Messages::load(&socket.path, Arc::clone(&api));
            messages.tell_plugins(crate::plugins::MessageObserver::new(plugins.feed()));
            let human = messages.human();
            let joined = messages.joined();
            Shared {
                images: crate::images::Images::beside(&socket.path),
                canvases: Store::beside(&socket.path),
                messages: Mutex::new(messages),
                applying_prompt_reports: Mutex::new(()),
                doorbell: Doorbell::default(),
                peers: Peers::beside(&socket.path),
                machine_links: crate::machine_links::MachineLinks::beside(&socket.path),
                detecting: Arc::clone(&detecting),
                session: Mutex::new(Session {
                    instance,
                    seq: 0,
                    tabs: Vec::new(),
                    panes: Vec::new(),
                    settings,
                    settled,
                    deferred: Vec::new(),
                    orphaned_helpers: false,
                    presence_changed: false,
                    linked_reopens_before_orphan: HashMap::new(),
                    last_unnumbered_close_ms: 0,
                    reopens: Vec::new(),
                    prompt_reports: Vec::new(),
                    detecting,
                    app_manifests: Vec::new(),
                    manifest_loads: 0,
                    manifests_adopted: 0,
                    subscribers: Vec::new(),
                    attending: HashSet::new(),
                    runs_core_actions: Vec::new(),
                    core_actions: Arc::default(),
                    attention: Attention::default(),
                    human: human
                        .into_iter()
                        .map(|notice| (notice.group.clone(), (0, notice)))
                        .collect(),
                    joined,
                    inherited,
                    home,
                    resume_policy,
                    pushed_plugin_settings: crate::plugins::PlacedPluginSettings::default(),
                    plugin_placements: HashMap::new(),
                    plugin_manifests: BTreeMap::new(),
                    data,
                    reachable,
                    executable,
                    next_serial: 0,
                    ended,
                    reports,
                    host: effects::host_name(),
                    reserved: HashSet::new(),
                    naming: HashMap::new(),
                    released: VecDeque::new(),
                    callsigns_elsewhere: Vec::new(),
                    closes: VecDeque::new(),
                    closing_by: None,
                    closed_by: None,
                    closed: closed_panes,
                    persister,
                    log,
                    stopping: false,
                    restoring,
                    restored_from_file: false,
                    replacing: Replacing::No,
                    stop_deferred: false,
                    deferred_verb_endings: Vec::new(),
                    api: Arc::clone(&api),
                    api_panes: BTreeMap::new(),
                    cause: None,
                    pane_operations: Operations::from_saved(pane_operations),
                    delegations: crate::delegation::Delegations::default(),
                    plugins: crate::plugins::PaneObserver::new(plugins.feed()),
                    plugin_actions: proto::PluginActions::default(),
                    plugin_order: Vec::new(),
                    verbs: plugins.verbs(),
                }),
                stopping,
                instance,
                socket,
                api,
                plugins,
            }
        });
        // Not from inside `new_cyclic`: until it returns, the weak handle cannot be upgraded, and
        // the watcher would read that as the daemon having stopped and end for good.
        let (stopping, reloading) = (Arc::downgrade(&built), Arc::downgrade(&built));
        detect::watch_directories(
            Arc::clone(&built.detecting),
            move || stopping.upgrade().is_none_or(|shared| shared.lock().stopping),
            move || {
                if let Some(shared) = reloading.upgrade() {
                    shared.reload_overrides();
                }
            },
        );
        built
    }

    /// Starts the doorbell, once the panes this daemon begins with are in: its first look rings
    /// the wakes it loaded, and drops those whose pane it cannot find and no restore under way
    /// may bring back.
    pub(crate) fn start_doorbell(self: &Arc<Self>) {
        self.doorbell.start(Arc::downgrade(self));
    }

    pub(crate) fn lock(&self) -> Locked<'_> {
        Locked {
            session: Some(poison::lock(&self.session, "daemon.session")),
            doorbell: &self.doorbell,
        }
    }

    pub(crate) fn lock_canvas_change<'a>(
        &'a self,
        mut lock: impl FnMut() -> Locked<'a>,
        affects_canvas: impl FnOnce(&Session) -> bool,
    ) -> (Option<RwLockWriteGuard<'a, ()>>, Locked<'a>) {
        let session = lock();
        if !affects_canvas(&session) {
            return (None, session);
        }
        drop(session);
        let exclusive = self.canvases.exclusive();
        (Some(exclusive), lock())
    }

    pub(crate) fn collect_canvas_files(&self, state: &persist::State, durable: bool) {
        self.canvases.saved_state(state.canvas_names(), durable);
        if !durable || !self.canvases.can_collect() {
            return;
        }
        let _exclusive = self.canvases.exclusive();
        let names = {
            let session = self.lock();
            if session.unavailable().is_some() || session.restoring() {
                return;
            }
            session.retained_canvas_names()
        };
        self.canvases.sweep(names.iter().map(String::as_str));
    }

    pub(crate) fn messages(&self) -> MutexGuard<'_, Messages> {
        poison::lock(&self.messages, "daemon.messages")
    }

    /// Points the link beside the socket at this daemon, and tells panes started from now the
    /// link. The link is written with the session unlocked.
    pub(crate) fn point_link(&self) {
        let (socket, executable) = {
            let session = self.lock();
            (session.reachable.socket.clone(), session.executable.clone())
        };
        let Some(executable) = executable else { return };
        let daemon = crate::server::point_link(&socket, &executable);
        self.lock().reachable.daemon = Some(daemon);
    }

    /// Compiles the manifests again with the app's last ones, after a person's override directory
    /// changed: the same path the app's own send takes, so only the panes whose agent is detected
    /// differently now start over.
    pub(crate) fn reload_overrides(&self) {
        let manifests = self
            .lock()
            .app_manifests
            .iter()
            .map(|(agent, toml)| proto::Manifest { agent: agent.clone(), toml: toml.clone() })
            .collect();
        self.adopt_manifests(manifests);
    }

    /// Puts in use the manifests the app sent the daemon this one replaced.
    pub(crate) fn adopt_manifests(&self, manifests: Vec<proto::Manifest>) {
        let sent = proto::SendManifests { engine: 0, manifests };
        let Handled::Manifests(loading) = self.lock().send_manifests(sent) else { return };
        let loaded = loading.load();
        self.lock().manifests_loaded(*loading, loaded);
    }
}

impl Places {
    /// Where this process's daemon finds everything, besides the data directory and the log it
    /// was given.
    pub(crate) fn of_this_process(
        socket: &Path,
        data: Data,
        log: Option<Arc<DaemonLog>>,
    ) -> Places {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let muster_home =
            muster_daemon_proto::install::muster_home(|name| std::env::var(name).ok());
        let resume_rules = muster_home.as_ref().map(|home| home.join("resume.toml"));
        let executable = std::env::current_exe().ok();
        let detection = detect::Directories {
            shipped: detect::shipped_harnesses(executable.as_deref()),
            synced: muster_home.as_deref().map(muster_daemon_proto::install::synced_harnesses),
            harnesses: muster_home.as_ref().map(|home| home.join("harnesses")),
            packages: muster_home.as_deref().map(muster_core::packages::root),
            synced_packages: muster_home
                .as_deref()
                .map(muster_daemon_proto::install::synced_packages),
            overrides: muster_home.map(|home| home.join("agent-detection")),
        };
        let reachable =
            spawn::Reachable { daemon: executable.clone(), socket: socket.to_path_buf() };
        Places { home, detection, resume_rules, reachable, executable, data, log }
    }
}

/// The session, locked. Letting go of it does whatever work on panes' terminals the holder
/// left deferred, once the lock is released.
pub(crate) struct Locked<'a> {
    session: Option<MutexGuard<'a, Session>>,
    /// Woken after changes to panes that the doorbell needs to record or act on.
    doorbell: &'a Doorbell,
}

impl Deref for Locked<'_> {
    type Target = Session;

    fn deref(&self) -> &Session {
        self.session.as_ref().expect("held until dropped")
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Session {
        self.session.as_mut().expect("held until dropped")
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        let Some(mut session) = self.session.take() else { return };
        let deferred = std::mem::take(&mut session.deferred);
        let presence_changed = std::mem::take(&mut session.presence_changed);
        let wake_doorbell = std::mem::take(&mut session.orphaned_helpers)
            || presence_changed
            || !session.reopens.is_empty()
            || !session.closes.is_empty();
        drop(session);
        for work in deferred {
            work.run();
        }
        if wake_doorbell {
            self.doorbell.nudge();
        }
    }
}

/// The most prompt reports kept for the doorbell's thread between its looks.
const PROMPT_REPORTS_KEPT: usize = 64;

/// What a pane's harness said about one of its prompts, by the harness's id for it. Held only
/// until the doorbell's thread matches it with the wake it typed there, and never written down or
/// logged: a submitted prompt is what was typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PromptReport {
    /// Handed to the harness's prompt hooks, any of which may still block it.
    Submitted { pane: String, id: String, prompt: String },
    /// Acted on: a hook later in the turn it started reported it.
    Accepted { pane: String, id: String },
}

/// Work on a pane's terminal that a request caused, done once the session is unlocked.
enum Deferred {
    HangUp(Box<Pane>, proto::DetachReason),
    Settle(Arc<PaneIo>, Arc<Settled>),
}

impl Deferred {
    fn run(self) {
        match self {
            Deferred::HangUp(pane, reason) => pane.hang_up(reason),
            Deferred::Settle(io, settled) => io.settle(&settled),
        }
    }
}

#[expect(clippy::struct_excessive_bools, reason = "independent facts about one daemon run")]
pub(crate) struct Session {
    instance: u64,
    /// The last event's sequence number.
    seq: u64,
    /// In the order they were opened.
    tabs: Vec<Tab>,
    /// In the order they were opened. Every pane is in exactly one tab's tree.
    panes: Vec<Pane>,
    settings: proto::Settings,
    /// What `settings` means for a pane's terminal, numbered: every pane has it or is about to.
    settled: Arc<Settled>,
    /// Work on panes' terminals to do once the lock is let go ([`Locked`]).
    deferred: Vec<Deferred>,
    /// Wake the doorbell when helpers become orphans.
    orphaned_helpers: bool,
    /// The human's presence changed under this lock, which the doorbell's thread tells the linked
    /// machines of.
    presence_changed: bool,
    /// Reopen numbers already present in the live mirror when an unnumbered close arrived.
    /// A successor starts with a fresh mirror and needs no earlier numbers.
    linked_reopens_before_orphan: HashMap<String, u64>,
    /// When the last maker's close reported without its number was taken to happen.
    last_unnumbered_close_ms: u64,
    /// The helpers that closed with a maker reopened since, for the doorbell's thread to reopen
    /// after it ([`Session::take_reopens`]).
    reopens: Vec<String>,
    /// What panes' harnesses said about their prompts, in the order they said it, for the
    /// doorbell's thread to match with the wakes it typed ([`Session::take_prompt_reports`]).
    prompt_reports: Vec<PromptReport>,
    /// The manifests every pane's agent is detected by, which each pane's reader reads.
    detecting: Arc<Detecting>,
    /// The manifests the app last sent, by name, which every reload layers in.
    app_manifests: Vec<(String, String)>,
    /// How many `send_manifests` have been asked for, and which of them last put its manifests
    /// in use.
    manifest_loads: u64,
    manifests_adopted: u64,
    subscribers: Vec<Outbox>,
    /// The API's connections, told when this daemon's state as a source changes and when a
    /// pane does.
    api: Arc<Api>,
    /// Each pane as the API last described it, which the snapshot holds and a change is weighed
    /// against (`api::panes::news`).
    api_panes: BTreeMap<String, muster_api::Pane>,
    /// The API request being carried out under this lock, whose events carry its correlation id
    /// to the connection that sent it.
    pub(crate) cause: Option<Cause>,
    /// The panes the API made, by operation id.
    pub(crate) pane_operations: Operations<persist::Made>,
    /// The subscribers that are windows telling the human what waits for them, by connection.
    attending: HashSet<u64>,
    /// The subscribers that are apps running the `core.` actions programs ask for, by
    /// connection, the latest to subscribe last.
    runs_core_actions: Vec<u64>,
    /// The `core.` actions handed to those apps and not yet ended.
    pub(crate) core_actions: Arc<crate::core_actions::CoreActions>,
    /// What waits for the human, per group, as last told to the windows, with the order the
    /// message service decided it in: two posts decided one after the other can reach here the
    /// other way round, and the older must not overwrite the newer.
    human: BTreeMap<String, (u64, proto::msg_answer::Notice)>,
    /// The panes asking for the human, and their presence (MIP-10, section 4).
    attention: Attention,
    /// The agents that joined messaging by names of their own, which no pane is drawn, nor given
    /// while they are live, as messaging keeps them.
    joined: crate::messages::Joined,
    /// The daemon's own environment, which every pane's starts from.
    inherited: Vec<(OsString, OsString)>,
    resume_policy: program_resume::Policy,
    /// Where a pane starts when nothing says where.
    home: PathBuf,
    /// The plugin settings an app last pushed, with their directories placed on this machine.
    pushed_plugin_settings: crate::plugins::PlacedPluginSettings,
    /// The harness and directory each pane's plugin settings were last worked out for, while
    /// the pushed settings depend on them.
    plugin_placements: HashMap<String, (Option<String>, String)>,
    /// The `plugin.toml` of each plugin the worker last loaded, by name, which a pane's own
    /// settings are checked against.
    plugin_manifests: BTreeMap<String, muster_lua::loader::Manifest>,
    /// What the daemon gives its shells: the terminfo entry and the shell integration.
    data: Data,
    /// How a pane's programs reach this daemon, which every pane's environment says.
    reachable: spawn::Reachable,
    executable: Option<PathBuf>,
    next_serial: u64,
    ended: Ended,
    /// Where panes send what their programs asked for, for the publisher to apply here.
    reports: Reports,
    /// This machine's name, which OSC 7 URLs from a shell here carry.
    host: String,
    /// Pane and tab names a create has claimed while its process starts, so a second create
    /// cannot claim them too.
    reserved: HashSet<String>,
    /// Pane names a create or a restore has claimed while its process starts, and the pane each
    /// is for, so that no other pane can be called the same meanwhile.
    naming: HashMap<String, String>,
    /// The words of the panes that closed most recently, oldest first, which a draw passes over
    /// while it can.
    released: VecDeque<String>,
    /// The callsigns a window last said its other machines hold, which a draw passes over for
    /// every pane made here, one asked for with no list of its own included.
    callsigns_elsewhere: Vec<String>,
    /// The panes closed since the stall watch last took them, oldest first, which it records
    /// with each pane's participants.
    closes: VecDeque<Close>,
    /// The pane `close_pane` is closing, with the pane whose agent asked.
    closing_by: Option<(String, String)>,
    /// Who closed the pane whose `PaneClosed` is emitted next, for the plugins' `pane.closed`.
    closed_by: Option<String>,
    /// The closed panes a reopen can still bring back, oldest first, at most
    /// [`muster_daemon_proto::CLOSED_PANES_KEPT`].
    /// One past its time is dropped whenever the list is next looked at.
    closed: Vec<persist::ClosedPane>,
    /// Writes down what a restart needs, whenever it changes.
    persister: Arc<Persister>,
    /// The daemon's own log, which a connection can follow. None when logging is off.
    log: Option<Arc<DaemonLog>>,
    /// Set once the daemon has begun to stop, after which no pane starts.
    stopping: bool,
    /// Set while the tabs a previous run saved are coming back.
    restoring: bool,
    /// Whether a pane this run holds came back from the file a previous run wrote, so that
    /// every process in it was started by this run ([`proto::Snapshot::restored_from_file`]).
    restored_from_file: bool,
    replacing: Replacing,
    /// Set when a stop was asked for while a handoff ran, to be carried out if it fails.
    stop_deferred: bool,
    /// Verb endings from panes that exited while a handoff was under way: flushed if the handoff
    /// fails (`not_replaced`), and discarded if it succeeds (`replaced`).
    deferred_verb_endings: Vec<(String, Vec<compaction::Event>, Vec<ready_line::Ended>)>,
    /// Active delegated attachment tokens (`MUSTER_PANE_TOKEN`), bound to live terminal clients.
    delegations: crate::delegation::Delegations,
    /// What the Lua plugins were last told of each pane.
    plugins: crate::plugins::PaneObserver,
    plugin_actions: proto::PluginActions,
    plugin_order: Vec<String>,
    /// The plugins' intents in flight, which learn here how the typing they asked for ended.
    verbs: Arc<crate::verbs::Verbs>,
}

/// What a stop asked for does, given where a handoff stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopping {
    /// Every pane has been closed; the daemon goes on to stop.
    Now,
    /// A handoff is under way, and the stop waits for it to end.
    Deferred,
    /// Another daemon serves every pane, and this one exits touching none of them.
    HandedOff,
}

/// Where the daemon stands in handing its panes to a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replacing {
    No,
    /// Only a request that changes nothing is served.
    Underway,
    /// The new daemon serves: nothing here acts on a pane again.
    HandedOff,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("seq", &self.seq)
            .field("tabs", &self.tabs.len())
            .field("panes", &self.panes.len())
            .finish_non_exhaustive()
    }
}

impl Tab {
    fn record(&self) -> proto::Tab {
        proto::Tab {
            tab: self.name.clone(),
            label: Some(self.label.clone()),
            color: self.color.clone(),
            root: self.layout.root_record(),
            floating: self.layout.floating_record(),
            zoomed: self.zoomed.clone(),
            hidden: self.hidden,
            layout_generation: self.layout_generation,
            local_float_revision: self.local_float_revision,
        }
    }
}

/// What a request comes to, before the connection gives it an id and a sequence number.
#[derive(Debug)]
pub(crate) struct Reply {
    pub(crate) outcome: Outcome,
    pub(crate) reason: String,
    pub(crate) detail: Option<Box<Detail>>,
}

impl Reply {
    pub(crate) fn done() -> Reply {
        Reply { outcome: Outcome::Done, reason: String::new(), detail: None }
    }

    fn already() -> Reply {
        Reply { outcome: Outcome::AlreadySo, reason: String::new(), detail: None }
    }

    pub(crate) fn not_there(what: impl Into<String>) -> Reply {
        Reply { outcome: Outcome::NotThere, reason: what.into(), detail: None }
    }

    pub(crate) fn refused(why: impl Into<String>) -> Reply {
        Reply { outcome: Outcome::Refused, reason: why.into(), detail: None }
    }

    pub(crate) fn unsupported() -> Reply {
        Reply::refused(
            "this daemon does not know that request: it is empty, or newer than the protocol \
             this daemon speaks",
        )
    }
}

/// What handling a request came to.
#[derive(Debug)]
pub(crate) enum Handled {
    Reply(Reply),
    /// A pane to start with the session unlocked, then finish with [`Session::started`].
    Start(Box<Starting>),
    ReopenCanvas(Box<ReopeningDocument>),
    ReopenConversation(Box<ReopeningDocument>),
    /// A pane's text to read with the session unlocked, since a long page takes a while to
    /// format. It holds the pane's lock a batch of rows at a time.
    Read(Box<Reading>),
    /// A pane's screen to capture with the session unlocked: it lists the pane's foreground
    /// processes.
    Capture(Box<crate::capture::Capturing>),
    /// Manifests to compile with the session unlocked, then put in use with
    /// [`Session::manifests_loaded`].
    Manifests(Box<Loading>),
    /// An answer carrying a snapshot, queued before the session is let go: an event queued
    /// between the two would reach a subscriber ahead of a snapshot older than it.
    Snapshot(Reply),
    /// A handoff to run with the session unlocked ([`crate::handoff::hand_over`]).
    Replace(Box<Replacement>),
    /// A restart to run with the session unlocked, and answered when it is done.
    Restart(Box<Restarting>),
    /// A question for the plugins' thread, asked with the session unlocked: Lua never runs
    /// under this lock.
    Plugin(crate::plugins::Asked),
    /// Plugins an app pushed, taken with the session unlocked: they are written to the disk.
    PushPlugins(Box<session_request::SetPlugins>),
}

/// A `replace` that has been checked: the daemon to hand every pane to.
#[derive(Debug)]
pub(crate) struct Replacement {
    pub(crate) program: PathBuf,
    pub(crate) data: Option<PathBuf>,
}

/// What a handoff sends, taken out of the session in one hold of its lock so that the state and
/// the panes agree.
pub(crate) struct Handing {
    pub(crate) state: persist::State,
    pub(crate) app_manifests: Vec<(String, String)>,
    pub(crate) panes: Vec<HandedPane>,
    pub(crate) canvases: Vec<HandedCanvas>,
    pub(crate) conversations: Vec<proto::Pane>,
    pub(crate) persister: Arc<Persister>,
    pub(crate) log: Option<Arc<DaemonLog>>,
}

/// Where a pane handed over had got to with its agent, beyond what its record says.
pub(crate) struct Resuming<'a> {
    pub(crate) detection: Option<&'a proto::handoff::Detection>,
    pub(crate) program_status_group: Option<i32>,
    pub(crate) program_resume: Option<&'a proto::handoff::ProgramResume>,
    pub(crate) pending_resume: Option<program_resume::Pending>,
    pub(crate) turns: Turns,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) resume: Option<&'a persist::Resume>,
    /// The number of the oldest row the replay holds.
    pub(crate) oldest_row: u64,
    pub(crate) block: Option<Block>,
    /// Who typed what started the agent's turn, and when it started.
    pub(crate) turn: (Option<TypedBy>, Option<std::time::Instant>),
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    pub(crate) quiet_before_orphaned: Option<bool>,
    pub(crate) kept_after_maker_closed: bool,
    pub(crate) hidden_from: Option<&'a persist::ClosedTab>,
    pub(crate) episodes: &'a crate::episodes::Saved,
    pub(crate) delegations: &'a [proto::handoff::DelegatedAttachment],
}

pub(crate) struct HandedCanvas {
    pub(crate) record: proto::Pane,
    pub(crate) canvas: Arc<Canvas>,
}

pub(crate) struct HandedPane {
    pub(crate) record: proto::Pane,
    pub(crate) process: Option<i32>,
    pub(crate) io: Arc<PaneIo>,
    pub(crate) turns: Turns,
    pub(crate) session_id: Option<String>,
    pub(crate) block: Option<Block>,
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    pub(crate) delegations: Vec<proto::handoff::DelegatedAttachment>,
}

/// Why a daemon being replaced refuses a request that changes anything. A caller that means to
/// ask again once the new daemon serves knows the refusal by it.
pub(crate) const HANDING_OVER: &str =
    "the daemon is handing its panes to a new one; ask the new one once it serves";

/// Whether a request changes anything, which a daemon being replaced refuses: what it holds
/// has been, or is being, handed over as it stands.
fn changes_anything(service: &Service) -> bool {
    use pane_request::Request as P;
    use session_request::Request as S;
    !matches!(
        service,
        Service::Session(proto::SessionRequest {
            request: Some(
                S::Snapshot(_)
                    | S::Subscribe(_)
                    | S::FollowLog(_)
                    | S::ReadGrids(_)
                    | S::ReadHarnesses(_)
                    | S::ListPlugins(_)
                    | S::ListPluginActions(_)
                    | S::ListPluginCommands(_)
                    | S::PluginStatus(_)
            )
        }) | Service::Pane(proto::PaneRequest { request: Some(P::Read(_)) })
    )
}

/// A `send_manifests` whose manifests have yet to be compiled.
#[derive(Debug)]
pub(crate) struct Loading {
    detecting: Arc<Detecting>,
    app: Vec<(String, String)>,
    /// Which `send_manifests` this is, so one that finishes loading after a later one does not
    /// replace what the later one put in use.
    load: u64,
}

impl Loading {
    pub(crate) fn load(&self) -> Loaded {
        self.detecting.load(&self.app)
    }
}

/// A `pane.read` whose pane has been found.
#[derive(Debug)]
pub(crate) struct Reading {
    io: Arc<PaneIo>,
    first_row: u64,
    rows: u32,
    /// The last rows asked for instead, when not zero.
    last: u32,
    /// What the pane's agent printed in its last turn asked for instead.
    turn: bool,
    /// The pane's agent, and what reads its prompt, when what the prompt holds was asked for too.
    prompt: Option<(String, Arc<Detecting>)>,
}

impl Reading {
    pub(crate) fn read(&self) -> Reply {
        let Some(text) = self.page() else {
            return Reply::refused(
                "no turn has started in this pane since this daemon began watching it, so there \
                 is no last turn to read; read its newest rows with --rows instead",
            );
        };
        Reply { detail: Some(Box::new(Detail::Text(text))), ..Reply::done() }
    }

    /// The page asked for, or None for a turn when none has started since this daemon began
    /// watching the pane.
    pub(crate) fn page(&self) -> Option<proto::PaneText> {
        let rows = |first, count| self.io.screen().rows(first, count);
        let text = if self.turn {
            let start = self.io.turn_start()?;
            proto::PaneText {
                turn: Some(start.row),
                turn_moved: start.moved,
                ..screen::since(start.row, screen::PAGE_BYTES, rows)
            }
        } else if self.last > 0 && self.last <= screen::HELD_TAIL {
            let held = self.io.screen();
            screen::last_page(self.last, screen::PAGE_BYTES, |first, count| held.rows(first, count))
        } else if self.last > 0 {
            screen::last_page(self.last, screen::PAGE_BYTES, rows)
        } else {
            screen::page(self.first_row, self.rows, screen::PAGE_BYTES, rows)
        };
        let prompt = self.prompt.as_ref().and_then(|(agent, detecting)| {
            crate::messages::prompt_holds(&self.io, agent, detecting)
        });
        Some(proto::PaneText { prompt, ..text })
    }
}

/// A process started for a pane, or why it did not.
type Started = std::io::Result<pty::Started>;

/// What a pane's process starts as: its argv and environment.
type Launched = (Vec<String>, Vec<(OsString, OsString)>);

/// A saved tab whose names are reserved, and whose panes' shells have yet to start.
#[derive(Debug)]
struct Restoring {
    tab: Tab,
    panes: Vec<RestoringPane>,
    /// Where a pane starts when its saved directory is gone.
    home: PathBuf,
}

#[derive(Debug)]
struct RestoringPane {
    saved: persist::Pane,
    terminal: Option<RestoringTerminal>,
}

#[derive(Debug)]
struct RestoringTerminal {
    /// What starts its agent's session again, when it starts with that rather than a shell.
    resume: Option<persist::Resume>,
    program_resume: Option<ProgramLaunch>,
    /// The configured shell, running the resume when there is one.
    launch: Launched,
    /// The configured shell running nothing, for a resume whose directory is gone.
    plain: Launched,
    /// The default shell, for when the configured one will not start.
    fallback: Launched,
}

#[derive(Debug)]
struct ProgramLaunch {
    record: program_resume::Record,
    policy: program_resume::Policy,
    daemon: PathBuf,
    shell: String,
    login: bool,
    scripts: PathBuf,
    environment: Vec<(OsString, OsString)>,
}

impl ProgramLaunch {
    fn start(&self, name: &str, grid: Grid, prechecked_cwd: Option<&Path>) -> Option<Restarted> {
        let started = self.launch(grid, prechecked_cwd);
        if started.is_none() {
            log::warn("daemon.program_resume.skipped", fields! { "pane" => name });
        }
        started
    }

    fn launch(&self, grid: Grid, prechecked_cwd: Option<&Path>) -> Option<Restarted> {
        let (cwd, channel, pending) = self.policy.prepare(&self.record, prechecked_cwd)?;
        let command =
            spawn::ResumeCommand { daemon: self.daemon.to_str()?, channel: channel.as_raw_fd() };
        let argv =
            spawn::resume(&self.shell, self.login, &self.environment, &self.scripts, command);
        let launch = Launch { argv: &argv, environment: &self.environment, cwd: &cwd, grid };
        let mut started = pty::start_with_resume(&launch, Some(channel.as_fd())).ok()?;
        started.pending_resume = Some(pending);
        Some(Restarted { cwd, program: self.shell.clone(), started: Ok(started), resumed: false })
    }
}

/// A saved pane's shell once it has started, or failed to: where, and which program.
#[derive(Debug)]
struct Restarted {
    cwd: PathBuf,
    program: String,
    started: Started,
    /// Whether what started is the pane's agent session resumed, rather than a shell.
    resumed: bool,
}

#[derive(Debug)]
enum RestoredBody {
    Canvas(std::io::Result<Document>),
    Conversation,
    Terminal(Restarted),
}

impl Restoring {
    /// Starts each pane's shell in its saved directory, or at home when that is gone. A shell
    /// and never the command a pane was made with: an agent started afresh in every pane is not
    /// what anybody asked for. A pane whose agent reported its session starts that session
    /// again instead, through the shell it drops back to when the agent exits.
    ///
    /// A shell that will not start there - a configured shell since uninstalled, a directory it
    /// may not enter - is tried again as the default shell, in the same directory and then at
    /// home, so a setting that went bad between runs costs neither the panes nor where they
    /// start, and a directory that did costs only where they start.
    fn start(
        &self,
        directories: &HashMap<PathBuf, Option<bool>>,
        resume_directories: &HashMap<String, PathBuf>,
        canvases: &Store,
    ) -> Vec<RestoredBody> {
        self.panes
            .iter()
            .map(|pane| match &pane.terminal {
                None if pane.saved.conversation.is_some() => RestoredBody::Conversation,
                None => RestoredBody::Canvas(canvases.read(&pane.saved.name)),
                Some(terminal) => RestoredBody::Terminal(self.start_terminal(
                    &pane.saved,
                    terminal,
                    directories,
                    resume_directories,
                )),
            })
            .collect()
    }

    fn start_terminal(
        &self,
        pane: &persist::Pane,
        terminal: &RestoringTerminal,
        directories: &HashMap<PathBuf, Option<bool>>,
        resume_directories: &HashMap<String, PathBuf>,
    ) -> Restarted {
        let grid = pane.grid.expect("the state file checked this terminal's grid");
        if let Some(launch) = &terminal.program_resume {
            if let Some(cwd) = resume_directories.get(&pane.name) {
                if let Some(first) = launch.start(&pane.name, grid, Some(cwd)) {
                    return first;
                }
            } else {
                log::warn("daemon.program_resume.skipped", fields! { "pane" => pane.name });
            }
        }
        let saved = &pane.cwd;
        let cwd = match directories.get(saved).copied().flatten() {
            Some(true) => saved.clone(),
            Some(false) => {
                log::warn(
                    "daemon.state.cwd_gone",
                    fields! {
                        "pane" => pane.name,
                        "cwd" => saved.display(),
                        "impact" => "the pane's shell starts in the home directory instead",
                        "check" => "whether the directory was removed or its mount is gone",
                    },
                );
                self.home.clone()
            }
            None => {
                log::warn(
                    "daemon.state.cwd_unanswered",
                    fields! {
                        "pane" => pane.name,
                        "cwd" => saved.display(),
                        "seconds" => DIRECTORY_PATIENCE.as_secs(),
                        "impact" => "the pane's shell starts in the home directory \
                                     instead, and a thread still waiting on the directory \
                                     is left until it answers",
                        "check" => "whether the directory is on a network mount that has \
                                    hung",
                    },
                );
                self.home.clone()
            }
        };
        // A session resumed anywhere but where it ran finds no conversation to resume, so a
        // pane whose directory is gone comes back as a shell, and its agent as stopped.
        let resumes = terminal.resume.is_some() && cwd == *saved;
        if terminal.resume.is_some() && !resumes {
            log::warn(
                "daemon.state.resume_skipped",
                fields! {
                    "pane" => pane.name,
                    "impact" => "the pane comes back as a shell rather than running its \
                                 agent's session, which would not find its conversation \
                                 from another directory",
                    "check" => "the daemon.state.cwd line above says why the directory \
                                could not be used; restore it and start the session \
                                again by hand",
                },
            );
        }
        let launch = if resumes { &terminal.launch } else { &terminal.plain };
        let mut first = start_launched(launch, &cwd, grid);
        first.resumed = resumes;
        let Err(error) = first.started else { return first };
        log::warn(
            "daemon.state.fallback",
            fields! {
                "pane" => pane.name,
                "program" => first.program,
                "cwd" => cwd.display(),
                "error" => error,
                "impact" => "the default shell is tried instead, in this directory and \
                             then at home",
                "check" => "whether the configured shell still exists, and whether the \
                            directory can be entered",
            },
        );
        let fallback = start_launched(&terminal.fallback, &cwd, grid);
        if fallback.started.is_ok() || cwd == self.home {
            return fallback;
        }
        start_launched(&terminal.fallback, &self.home, grid)
    }
}

/// The names of the flags among `arguments`, space-separated: `--model --settings`. A flag's
/// value, whether after `=` or as the next word, is left out.
fn flag_names(arguments: &[String]) -> String {
    arguments
        .iter()
        .filter(|word| word.starts_with('-'))
        .map(|flag| flag.split('=').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

/// How long a closed pane is remembered for a reopen when no setting says, in minutes.
const REOPEN_CLOSED_MINUTES: u32 = 60;

/// How many closed panes' words a draw passes over, newest first. Under half the list, so a
/// machine with a few dozen panes open still has most words to draw from.
const RELEASED_CALLSIGNS: usize = 128;

/// How many closes are kept for the stall watch to take, newest first: it takes them every few
/// seconds, so only a watch that has stopped looking leaves this many.
const CLOSES_KEPT: usize = 256;

/// A pane closing, for the stall watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Close {
    pub(crate) pane: String,
    /// The pane whose agent asked for it to close: the one that said so, else a helper's maker.
    pub(crate) by: Option<String>,
    pub(crate) at_ms: u64,
}

/// How long restoring waits to learn whether a pane's saved directory is there. A directory on a
/// mount that has hung never answers, and would otherwise hold every tab after it back.
const DIRECTORY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// The longest focus typed after an agent's compact command: a line for the summary to keep,
/// not a brief.
const FOCUS_BYTES: usize = 512;

/// Whether each of `paths` is a directory, asked by `probe` on a thread per path, all at once
/// and given `within` between them: N panes on a hung mount cost `within`, not N times it. None
/// for a path that did not answer in time; its thread is left waiting, one per such directory.
fn probe_directories(
    paths: impl IntoIterator<Item = PathBuf>,
    within: std::time::Duration,
    probe: fn(&Path) -> bool,
) -> HashMap<PathBuf, Option<bool>> {
    let deadline = std::time::Instant::now() + within;
    let (answer, answered) = std::sync::mpsc::channel();
    let mut found = HashMap::new();
    let mut waiting = 0;
    for path in paths {
        if found.contains_key(&path) {
            continue;
        }
        found.insert(path.clone(), None);
        let answer = answer.clone();
        let spawned =
            std::thread::Builder::new().name("probe directory".to_string()).spawn(move || {
                let is_dir = probe(&path);
                let _ = answer.send((path, is_dir));
            });
        waiting += usize::from(spawned.is_ok());
    }
    while waiting > 0 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok((path, is_dir)) = answered.recv_timeout(left) else { break };
        found.insert(path, Some(is_dir));
        waiting -= 1;
    }
    found
}

fn start_launched((argv, environment): &Launched, cwd: &Path, grid: Grid) -> Restarted {
    let launch = Launch { argv, environment, cwd, grid };
    Restarted {
        cwd: cwd.to_path_buf(),
        program: argv[0].clone(),
        started: pty::start(&launch),
        resumed: false,
    }
}

fn put_back(layout: &mut Layout, pane: &str, place: Option<&persist::ClosedTab>) -> u64 {
    if let Some(floating) = place.and_then(|place| place.floating.as_ref()) {
        layout.restore_float(pane, floating);
    } else {
        layout.tile(pane, place.and_then(|place| place.neighbours.as_ref()));
    }
    restore_float_edit(layout, pane, place)
}

fn restore_float_edit(layout: &mut Layout, pane: &str, place: Option<&persist::ClosedTab>) -> u64 {
    let revision = place.and_then(|place| place.float_edit);
    if let Some(revision) = revision {
        layout.float_edits.insert(pane.to_string(), revision);
    }
    revision.unwrap_or_default()
}

/// Where `pane` is in `tab`, as a close or a hide remembers it, to put it back there.
fn place_in(tab: &Tab, pane: &str) -> persist::ClosedTab {
    persist::ClosedTab {
        name: tab.name.clone(),
        label: tab.label.clone(),
        color: tab.color.clone(),
        hidden: tab.hidden,
        helpers_of: tab.helpers_of.clone(),
        neighbours: tab.layout.neighbours(pane),
        floating: tab.layout.float_location(pane),
        float_edit: tab.layout.float_edits.get(pane).copied(),
    }
}

/// A pane as the state file keeps it.
fn saved_pane(pane: &Pane, keep_post_history: bool) -> persist::Pane {
    let terminal = pane.body.terminal();
    let mut episodes = pane.episodes.saved(&pane.record, keep_post_history);
    if let Some((terminal, facts)) = terminal.zip(pane.record.facts.as_ref())
        && episodes.wait.is_some()
    {
        episodes.wait_end = crate::episodes::WaitEnd {
            pid: facts.waiting_until_exits,
            process_started: terminal.turns.wait_process_started,
            sender: facts.waiting_until_message_from.clone(),
            carried: terminal.turns.wait_carried,
        };
    }
    persist::Pane {
        name: pane.record.pane.clone(),
        label: pane.record.name.clone(),
        color: pane.record.color.clone(),
        label_from_session: pane.record.name_from_session,
        callsign: pane.record.callsign.clone(),
        cwd: PathBuf::from(&pane.record.directory),
        grid: terminal.map(|terminal| terminal.io.grid()),
        canvas: pane
            .record
            .canvas()
            .map(|canvas| persist::Canvas { opened_by: canvas.opened_by.clone() }),
        conversation: pane.record.conversation().cloned(),
        resume: terminal.and_then(|terminal| terminal.resume.clone()),
        program_resume: terminal.and_then(|terminal| terminal.io.program_resume(false)),
        quiet: pane.record.quiet,
        maker: pane.record.maker.clone(),
        maker_closed: pane.record.maker_closed,
        quiet_before_orphaned: pane.quiet_before_orphaned,
        plugin_settings: persist::plugin_settings(&pane.record.plugin_settings),
        kept_after_maker_closed: pane.kept_after_maker_closed,
        hidden_from: pane.hidden_from.clone(),
        context_generation: pane.record.context_generation,
        episodes,
    }
}

fn saved_canvas_record(saved: &persist::Pane, document: &Document) -> proto::Pane {
    let canvas = saved.canvas.as_ref().expect("the saved pane is a canvas");
    proto::Pane {
        pane: saved.name.clone(),
        name: saved.label.clone(),
        color: saved.color.clone(),
        callsign: saved.callsign.clone(),
        quiet: saved.quiet,
        state_since_ms: saved.episodes.state_since_ms,
        reopened_after: saved.episodes.reopened_after(),
        kind: Some(proto::pane::Kind::Canvas(document.metadata(canvas.opened_by.clone()))),
        plugin_settings: persist::plugin_settings_record(&saved.plugin_settings),
        ..proto::Pane::default()
    }
}

pub(crate) fn saved_conversation_record(saved: &persist::Pane) -> proto::Pane {
    let conversation = saved.conversation.as_ref().expect("a saved conversation");
    proto::Pane {
        pane: saved.name.clone(),
        name: saved.label.clone(),
        color: saved.color.clone(),
        callsign: saved.callsign.clone(),
        quiet: saved.quiet,
        state_since_ms: saved.episodes.state_since_ms,
        reopened_after: saved.episodes.reopened_after(),
        title: conversation.group.clone(),
        kind: Some(proto::pane::Kind::Conversation(conversation.clone())),
        plugin_settings: persist::plugin_settings_record(&saved.plugin_settings),
        ..proto::Pane::default()
    }
}

/// What a restore could not bring back, as [`proto::Restored`] names it.
#[derive(Debug, Default)]
struct Lost {
    tabs: Vec<String>,
    /// Every saved pane not brought back, a lost tab's among them.
    panes: Vec<String>,
}

impl Lost {
    fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.panes.is_empty()
    }
}

/// Brings back the tabs a previous run saved, one at a time, each pane's shell starting with
/// the session unlocked. Only then may the persister write: until every saved tab is back, the
/// session holds less than the file, and a write would lose the difference. What could not be
/// brought back is kept in a copy of the file, since the next write leaves it out.
pub(crate) fn restore(shared: &Shared, state: persist::State) {
    let started = std::time::Instant::now();
    shared.lock().released = state.released_callsigns.into();
    let saved: HashMap<String, persist::Pane> =
        state.panes.into_iter().map(|pane| (pane.name.clone(), pane)).collect();
    let names: Vec<(String, Vec<String>)> = state
        .tabs
        .iter()
        .map(|tab| {
            (tab.name.clone(), tab.layout.local_members().into_iter().map(str::to_string).collect())
        })
        .collect();
    // Every directory asked about up front, together: a hung mount then costs the restore one
    // wait rather than one per pane in it.
    let directories = probe_directories(
        saved.values().filter(|pane| pane.grid.is_some()).map(|pane| pane.cwd.clone()),
        DIRECTORY_PATIENCE,
        Path::is_dir,
    );
    let resume_policy = shared.lock().resume_policy.clone();
    let resume_directories = resume_policy.restore_directories(saved.values().filter_map(|pane| {
        state.settings.resume_agents.unwrap_or(true).then_some(())?;
        if pane.resume.is_some() {
            return None;
        }
        Some((pane.name.as_str(), pane.program_resume.as_ref()?))
    }));
    let mut lost = Lost::default();
    let mut done = 0;
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for tab in state.tabs {
            let restoring = shared.lock().prepare_restore(tab, &saved, &mut lost);
            if let Some(restoring) = restoring {
                let started = restoring.start(&directories, &resume_directories, &shared.canvases);
                shared.lock().restored(restoring, started, &mut lost);
            }
            done += 1;
        }
    }));
    let failed = finished.err().map(|panic| {
        let session = shared.lock();
        for (tab, panes) in &names[done..] {
            if session.tab_index(tab).is_none() && !lost.tabs.contains(tab) {
                lost.tabs.push(tab.clone());
            }
            let gone = |pane: &&String| session.pane_index(pane).is_none();
            for pane in panes.iter().filter(gone) {
                if !lost.panes.contains(pane) {
                    lost.panes.push(pane.clone());
                }
            }
        }
        panic
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic with no message".to_string())
    });
    {
        let mut session = shared.lock();
        let open: HashSet<String> =
            session.panes.iter().map(|pane| pane.record.pane.clone()).collect();
        session.closed.retain(|closed| !open.contains(&closed.pane.name));
    }
    {
        // Taken apart from the session's lock, which is never held with it. Wakes for panes
        // brought back waited for them, and wait now for their agents.
        let wakes = shared.messages().waiting();
        let session = shared.lock();
        log::info(
            "daemon.state.restored",
            fields! {
                "tabs" => session.tabs.len(),
                "saved_tabs" => names.len(),
                "panes" => session.panes.len(),
                "saved_panes" => saved.len(),
                "wakes" => wakes,
                "ms" => started.elapsed().as_millis(),
            },
        );
    }
    finish_restore(shared, lost, failed.as_deref());
}

/// Ends a restore, however it went: a client waits for [`proto::Restored`] before deciding
/// a saved tab is gone, so it is sent even when restoring failed. `failed` is a panic's message.
fn finish_restore(shared: &Shared, lost: Lost, failed: Option<&str>) {
    if let Some(panic) = failed {
        log::error(
            "daemon.state.restore_failed",
            fields! {
                "panic" => panic,
                "impact" => "the saved tabs are not all back, and nothing is saved for the rest of \
                             this daemon's run; the file keeps what the last run saved",
                "check" => "this is a bug: the panic, here and on the daemon's stderr, says where \
                            restoring stopped",
            },
        );
    }
    let persister = {
        let mut session = shared.lock();
        if session.stopping {
            session.restoring = false;
            return;
        }
        Arc::clone(&session.persister)
    };
    // Outside the lock, as every other disk operation is: a hung disk must not stall every
    // connection.
    let saving = failed.is_none()
        && (lost.is_empty() || keep_what_was_lost(persister.path(), &shared.canvases, &lost));
    let mut session = shared.lock();
    session.restoring = false;
    if session.stopping {
        return;
    }
    let Lost { tabs, panes } = lost;
    session.emit(Payload::Restored(proto::Restored {
        lost_tabs: tabs,
        lost_panes: panes,
        saving_stopped: !saving,
    }));
    session.api.source_changed(muster_api::SourceState::Current);
    if saving {
        persister.arm();
    } else {
        persister.off();
    }
}

/// Copies the state file aside before the persister's first write leaves out the saved tabs
/// and panes that did not come back. False when the copy failed, and nothing may be written
/// this run: the file is then the only record of them.
fn keep_what_was_lost(path: &Path, canvases: &Store, lost: &Lost) -> bool {
    match persist::keep_aside(path) {
        Ok(kept) => {
            canvases.keep_recovery(&kept);
            log::warn(
                "daemon.state.unrestored",
                fields! {
                    "lost_tabs" => lost.tabs.join(" "),
                    "lost_panes" => lost.panes.join(" "),
                    "kept" => kept.display(),
                    "impact" => "these saved tabs and panes did not come back, and the next write \
                                 leaves them out of the state file; the file as it was is kept \
                                 aside",
                    "check" => "the daemon.state.* and daemon.pane.not_started records before \
                                this one say why each did not come back",
                },
            );
            true
        }
        Err(error) => {
            log::error(
                "daemon.state.unrestored",
                fields! {
                    "lost_tabs" => lost.tabs.join(" "),
                    "lost_panes" => lost.panes.join(" "),
                    "error" => error,
                    "impact" => "these saved tabs and panes did not come back, and the file \
                                 holding them could not be copied aside, so nothing is saved for \
                                 the rest of this daemon's run",
                    "check" => "the permissions on the state file's directory, and free space",
                },
            );
            false
        }
    }
}

/// A create that has been checked, with its names reserved, and whose process has yet to start.
#[derive(Debug)]
pub(crate) struct Starting {
    pane: String,
    label: Option<String>,
    label_from_session: bool,
    /// The word drawn for it, and claimed in `naming` with the name it was given, if any.
    callsign: String,
    command: Option<String>,
    quiet: bool,
    maker: Option<String>,
    target: Target,
    grid: Grid,
    cwd: PathBuf,
    /// Where the pane starts instead when `cwd` was found rather than named and cannot be
    /// entered: the daemon's home. `None` for a directory somebody named, which is refused.
    home_instead: Option<PathBuf>,
    argv: Vec<String>,
    environment: Vec<(OsString, OsString)>,
    /// What a reopen brings back beyond what a create does.
    reopening: Option<Box<Reopening>>,
}

#[derive(Debug)]
pub(crate) struct ReopeningDocument {
    closed: persist::ClosedPane,
    target: Target,
    label: Option<String>,
    callsign: String,
    callsign_taken: Option<String>,
    name_taken: Option<String>,
}

impl ReopeningDocument {
    pub(crate) fn name(&self) -> &str {
        &self.closed.pane.name
    }
}

/// A closed pane being brought back ([`Session::prepare_reopen`]).
#[derive(Debug)]
struct Reopening {
    /// What was remembered of it, kept again if it does not start.
    closed: persist::ClosedPane,
    /// The history still needed if this close expires while its process is starting.
    _work_log: Option<Arc<crate::post_history::Snapshot>>,
    /// The shell running nothing, for when its directory is gone: its agent's session, resumed
    /// anywhere else, would find no conversation.
    plain: Launched,
    home: PathBuf,
    /// What starts its agent's session again, when it starts with that.
    resume: Option<persist::Resume>,
    program_resume: Option<ProgramLaunch>,
    /// Its callsign and its given name as it closed, when an open pane holds either now.
    callsign_taken: Option<String>,
    name_taken: Option<String>,
    /// The daemon is reopening it after its maker, which nobody asked for by itself.
    with_maker: bool,
}

/// What of a create a reopened pane's placing needs once its process has started.
struct StartedPane<'a> {
    grid: Grid,
    program: &'a str,
    target: Target,
}

impl Reopening {
    /// Waits for what ran in the pane when it closed to end, as its hang-up makes it within
    /// [`crate::pane::KILL_GRACE`], so that its agent's session is never resumed beside the agent
    /// still writing to it. A second past the grace it goes ahead, and says so.
    fn wait_for_closing(&self, pane: &str) {
        let deadline =
            std::time::Instant::now() + crate::pane::KILL_GRACE + std::time::Duration::from_secs(1);
        let running = || self.closed.groups.iter().any(|&group| pty::group_exists(group));
        while running() {
            if std::time::Instant::now() >= deadline {
                log::warn(
                    "daemon.pane.reopen_overlaps",
                    fields! {
                        "pane" => pane,
                        "impact" => "a process the pane ran when it closed is still running, \
                                     after it was killed, as the pane starts again",
                        "check" => "whether that process is stuck in the kernel; `ps -g` with \
                                    the group shows it",
                    },
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl Starting {
    /// Whether starting it can take seconds: a reopen first waits for what the pane ran to end.
    pub(crate) fn waits(&self) -> bool {
        self.reopening.is_some()
    }

    /// Opens the pane's PTY and starts its process. Waits for the process to change directory
    /// and exec, which is why the session is not locked while this runs.
    ///
    /// A directory nobody named that is gone - a neighbour's, or the one a new tab took from the
    /// pane it was made beside - is the case a restored pane already meets, and is met the same
    /// way: the pane starts at home, and `cwd` says so. Asked only once a start has failed, so a
    /// directory on a hung mount costs no more than the start that found it.
    ///
    /// Once started, `cwd` is the directory resolved, as the pane's shell will report it: `/tmp`
    /// on macOS is `/private/tmp`, and recording the path as given would change the pane's
    /// directory a moment after it starts, with nobody moving it. Resolving it touches the
    /// filesystem, so it happens here, outside the lock, and only after the process has already
    /// changed into it.
    pub(crate) fn start(&mut self) -> Started {
        let started = self.start_somewhere();
        if started.is_ok()
            && let Ok(resolved) = std::fs::canonicalize(&self.cwd)
        {
            self.cwd = resolved;
        }
        started
    }

    fn start_somewhere(&mut self) -> Started {
        if let Some(reopening) = self.reopening.as_deref_mut() {
            reopening.wait_for_closing(&self.pane);
            if let Some(first) = reopening
                .program_resume
                .take()
                .and_then(|launch| launch.start(&self.pane, self.grid, None))
            {
                self.cwd = first.cwd;
                return first.started;
            }
            if !self.cwd.is_dir() {
                log::warn(
                    "daemon.pane.reopened_elsewhere",
                    fields! {
                        "pane" => self.pane,
                        "cwd" => self.cwd.display(),
                        "impact" => "the reopened pane starts as a shell in the home directory, \
                                     and its agent's session is not resumed, since it would find \
                                     no conversation anywhere else",
                        "check" => "whether the directory was removed or its mount is gone",
                    },
                );
                self.cwd.clone_from(&reopening.home);
                (self.argv, self.environment) = reopening.plain.clone();
                self.command = None;
                reopening.resume = None;
            }
        }
        let started = self.start_in_cwd();
        let Err(error) = &started else { return started };
        let Some(home) = self.home_instead.take().filter(|home| *home != self.cwd) else {
            return started;
        };
        if self.cwd.is_dir() {
            return started;
        }
        log::warn(
            "daemon.pane.cwd_gone",
            fields! {
                "pane" => self.pane,
                "cwd" => self.cwd.display(),
                "error" => error,
                "impact" => "the pane starts in the home directory instead; nobody named the \
                             directory, the pane took it from the one it was made beside",
                "check" => "whether the directory was removed or its mount is gone",
            },
        );
        self.cwd = home;
        self.start_in_cwd()
    }

    fn start_in_cwd(&self) -> Started {
        let launch = Launch {
            argv: &self.argv,
            environment: &self.environment,
            cwd: &self.cwd,
            grid: self.grid,
        };
        pty::start(&launch)
    }
}

pub(crate) struct StartingCanvas {
    record: proto::Pane,
    target: Target,
    opened_by: Option<String>,
    pub(crate) document: Document,
}

impl StartingCanvas {
    pub(crate) fn name(&self) -> &str {
        &self.record.pane
    }
}

/// Where a create or a move puts a pane, once checked against what is here.
#[derive(Debug)]
enum Target {
    Beside {
        pane: String,
        side: tree::Side,
        ratio: f32,
    },
    Over {
        pane: String,
        bounds: Bounds,
    },
    NewTab {
        name: String,
        label: proto::Label,
        hidden: bool,
        floating: Option<Bounds>,
    },
    /// Among `maker`'s helpers, which is decided as the pane is placed: two helpers started at
    /// once would otherwise each find no tab of helpers and make one. `name` and `label` are for
    /// the hidden tab made when no tab holds any of them yet.
    Helpers {
        maker: String,
        name: String,
        label: proto::Label,
    },
    /// At its leaf of `root`, a tree a window worked out over every machine the tab spans
    /// (MIP-8). `makes` when this daemon holds no part of `tab` yet, which `label` and `hidden`
    /// are for.
    InTree {
        tab: String,
        layout: Layout,
        complete: bool,
        generation: u64,
        based_on: u64,
        based_on_local_float_revision: u64,
        makes: bool,
        label: proto::Label,
        color: Option<proto::TabColor>,
        hidden: bool,
    },
    /// Where a reopened pane was, decided as it is placed ([`Session::place_reopened`]): the tab
    /// it closed out of may have changed or closed while it started. `fresh` names the tab it
    /// gets when it needs one.
    Reopened {
        tab: persist::ClosedTab,
        fresh: String,
    },
}

impl Target {
    /// The name of the tab this may make, reserved from when it is checked until it is placed.
    fn new_tab(&self) -> Option<&str> {
        match self {
            Target::NewTab { name, .. }
            | Target::Helpers { name, .. }
            | Target::Reopened { fresh: name, .. } => Some(name),
            Target::InTree { tab, makes: true, .. } => Some(tab),
            Target::Beside { .. } | Target::Over { .. } | Target::InTree { .. } => None,
        }
    }
}

impl Session {
    /// The last event's sequence number, which an answer carries.
    pub(crate) fn seq(&self) -> u64 {
        self.seq
    }

    pub(crate) fn handle(&mut self, service: Service, asker: &Outbox) -> Handled {
        use session_request::Request as S;
        use tab_request::Request as T;
        if self.replacing != Replacing::No && changes_anything(&service) {
            return Handled::Reply(Reply::refused(HANDING_OVER));
        }
        if asker.protocol_minor < FLOATING_PANES && self.requires_floating_layout(&service) {
            return Handled::Reply(Reply::refused(
                "this client cannot see the daemon's floating panes; use a current Muster",
            ));
        }
        let reply = match service {
            Service::Session(proto::SessionRequest { request: Some(request) }) => match request {
                S::Snapshot(_) => {
                    return Handled::Snapshot(Reply {
                        detail: Some(Box::new(Detail::Snapshot(self.snapshot()))),
                        ..Reply::done()
                    });
                }
                S::Subscribe(subscribe) => {
                    return Handled::Snapshot(self.subscribe(asker, subscribe));
                }
                S::ReportPresence(report) => self.report_presence(asker.id, &report),
                S::CoreActionRan(ran) => match self.core_actions.ran(asker.id, ran) {
                    Ok(()) => Reply::done(),
                    Err(why) => Reply::refused(why),
                },
                S::Shown(shown) => self.shown(shown),
                S::SetShell(set) => self.set_shell(set),
                S::SetScrollback(set) => self.set_scrollback(set),
                S::SetPalette(set) => self.set_palette(set),
                S::SendManifests(manifests) => return self.send_manifests(manifests),
                S::SetClipboardWrite(set) => self.set_clipboard_write(set),
                S::SetCursor(set) => self.set_cursor(set),
                S::SetScrollMultiplier(set) => self.set_scroll_multiplier(set.multiplier),
                S::SetNameSessions(set) => self.set_name_sessions(set.name),
                S::SetResumeAgents(set) => self.set_resume_agents(set.resume),
                S::SetReopenClosed(set) => self.set_reopen_closed(set.minutes),
                S::SetHumanName(set) => self.set_human_name(set.name),
                S::SetCallsignsElsewhere(set) => {
                    self.callsigns_elsewhere = set.callsigns;
                    Reply::done()
                }
                S::SetMachineLinks(_)
                | S::GetMachineLink(_)
                | S::StopLinkedDaemon(_)
                | S::Forward(_)
                | S::ForwardLease(_) => Reply::unsupported(),
                S::ReadGrids(_) => self.grids(),
                S::ReadHarnesses(_) => Reply {
                    detail: Some(Box::new(Detail::Harnesses(self.detecting.harnesses()))),
                    ..Reply::done()
                },
                request @ (S::ListPlugins(_)
                | S::ListPluginActions(_)
                | S::RunPluginAction(_)
                | S::AnswerPluginPrompt(_)
                | S::ListPluginCommands(_)
                | S::RunPluginCommand(_)
                | S::PluginStatus(_)
                | S::DisablePlugin(_)
                | S::EnablePlugin(_)
                | S::ForgetPlugin(_)) => {
                    return crate::plugins::Asked::of(request)
                        .map_or_else(|| Handled::Reply(Reply::unsupported()), Handled::Plugin);
                }
                S::SetPlugins(set) => return Handled::PushPlugins(Box::new(set)),
                S::FollowLog(follow) => self.follow_log(asker, follow.after),
                S::Replace(replace) => return self.replace(replace),
                S::Stop(_) => {
                    self.close_everything();
                    Reply::done()
                }
            },
            Service::Tab(proto::TabRequest { request: Some(request) }) => match request {
                T::Close(close) => self.close_tab(&close.tab),
                T::Rename(rename) => self.rename_tab(rename),
                T::SetColor(set) => self.set_tab_color(set),
                T::SetSplitRatio(set) => self.set_split_ratio(&set),
                T::SetHidden(set) => self.set_tab_hidden(set),
                T::SetTree(set) => self.set_tree(set),
            },
            Service::Pane(proto::PaneRequest { request: Some(request) }) => {
                return self.handle_pane(request);
            }
            _ => Reply::unsupported(),
        };
        Handled::Reply(reply)
    }

    fn requires_floating_layout(&self, service: &Service) -> bool {
        use session_request::Request as S;
        use tab_request::Request as T;
        let has_floats = |tab: &Tab| !tab.layout.floating.is_empty();
        match service {
            Service::Session(proto::SessionRequest {
                request: Some(S::Snapshot(_) | S::Subscribe(_)),
            }) => self.tabs.iter().any(has_floats),
            Service::Tab(proto::TabRequest { request: Some(T::Close(close)) }) => {
                self.tab_index(&close.tab).is_some_and(|index| has_floats(&self.tabs[index]))
            }
            Service::Tab(proto::TabRequest { request: Some(T::SetHidden(set)) }) => {
                self.tab_index(&set.tab).is_some_and(|index| has_floats(&self.tabs[index]))
            }
            _ => false,
        }
    }

    fn handle_pane(&mut self, request: pane_request::Request) -> Handled {
        use pane_request::Request as P;
        let reply = match request {
            P::Create(create) => return self.create(create),
            P::CreateConversation(create) => self.create_conversation(create),
            P::Reopen(reopen) => return self.reopen(reopen),
            P::Close(close) => self.close_pane(&close.pane, &close.by),
            P::Resize(resize) => self.resize(&resize),
            P::Zoom(zoom) => self.zoom(&zoom),
            P::Swap(swap) => self.swap(&swap),
            P::Move(moved) => self.move_pane(moved),
            P::SetFloating(set) => self.set_floating(&set),
            P::Rename(rename) => self.rename_pane(rename),
            P::SetColor(set) => self.set_pane_color(&set),
            P::Report(report) => self.report(report),
            P::Seen(seen) => self.seen(&seen.panes),
            P::Compact(compact) => self.compact(&compact),
            P::Clear(clear) => self.clear(&clear),
            P::Unseen(unseen) => self.unseen(&unseen.pane),
            P::Quiet(quiet) => self.quiet(&quiet),
            P::SetPluginSettings(set) => self.set_plugin_settings(&set),
            P::Restart(restart) => match self.restart(&restart) {
                Ok(restarting) => return Handled::Restart(Box::new(restarting)),
                Err(refused) => refused,
            },
            P::Read(read) => match self.reading(&read) {
                Ok(reading) => return Handled::Read(Box::new(reading)),
                Err(refused) => refused,
            },
            P::Capture(capture) => match self.capturing(&capture.pane, capture.base) {
                Ok(capturing) => return Handled::Capture(Box::new(capturing)),
                Err(refused) => refused,
            },
            P::ListenPorts(_)
            | P::CreateCanvas(_)
            | P::WriteCanvas(_)
            | P::ReadCanvas(_)
            | P::StoreImage(_)
            | P::Send(_)
            | P::MakerClosed(_)
            | P::Delegate(_)
            | P::RevokeDelegation(_) => Reply::unsupported(),
        };
        Handled::Reply(reply)
    }

    /// Stops listening to a connection that has gone.
    pub(crate) fn unsubscribe(&mut self, connection: u64) {
        self.subscribers.retain(|subscriber| subscriber.id != connection);
        self.attending.remove(&connection);
        self.runs_core_actions.retain(|runner| *runner != connection);
        self.core_actions.runner_left(connection);
        self.attention.left(connection);
        self.tell_presence();
        if let Some(log) = &self.log {
            log.unfollow(connection);
        }
    }

    /// How big every pane's terminal is now, by name.
    fn grids(&self) -> Reply {
        let panes = self
            .panes
            .iter()
            .filter_map(|pane| {
                let grid = pane.body.terminal()?.io.grid();
                let size = proto::Grid {
                    cols: u32::from(grid.cols),
                    rows: u32::from(grid.rows),
                    width_px: u32::from(grid.width_px),
                    height_px: u32::from(grid.height_px),
                };
                Some((pane.record.pane.clone(), size))
            })
            .collect();
        Reply { detail: Some(Box::new(Detail::Grids(proto::Grids { panes }))), ..Reply::done() }
    }

    /// Hands a connection the daemon's recent log, and every record after it.
    fn follow_log(&self, asker: &Outbox, after: Option<u64>) -> Reply {
        let Some(log) = &self.log else {
            return Reply::refused("this daemon's log is off: it was started with MUSTER_LOG=0");
        };
        let (oldest, newest) = log.follow(asker, after);
        Reply {
            detail: Some(Box::new(Detail::Followed(proto::LogFollowed { oldest, newest }))),
            ..Reply::done()
        }
    }

    /// Closes every tab, and so every pane, in the order they were opened, and starts no more.
    /// What the daemon held before is what it leaves written down: a daemon that stops is not
    /// one told to forget its tabs.
    pub(crate) fn close_everything(&mut self) {
        if !self.stopping {
            self.persister.stopping(self.saved());
            self.emit(Payload::Stopping(proto::Stopping {}));
            self.api.end_all(muster_api::ended::Reason::Stopping);
        }
        self.stopping = true;
        while let Some(tab) = self.tabs.first() {
            let name = tab.name.clone();
            self.close_tab(&name);
        }
    }

    pub(crate) fn set_plugin_order(&mut self, plugins: Vec<String>) {
        self.plugin_order = plugins;
    }

    pub(crate) fn set_plugin_decoration(
        &mut self,
        plugin: &muster_lua::host::PluginId,
        pane: &str,
        key: String,
        value: Option<muster_lua::host::Decoration>,
        cause: Option<Cause>,
    ) -> Result<(), muster_lua::host::Refused> {
        use muster_lua::host::{DecorationKind, Refused, Tone, caps};
        use proto::pane_decoration::{Kind, Tone as WireTone};

        let index = self.pane_index(pane).ok_or_else(|| Refused::because("no_pane"))?;
        let record = &mut self.panes[index].record;
        let before = record
            .decorations
            .iter()
            .position(|held| held.plugin == plugin.as_str() && held.key == key);
        if let Some(value) = value {
            let new = proto::PaneDecoration {
                plugin: plugin.to_string(),
                key,
                kind: match value.kind {
                    DecorationKind::Badge => Kind::Badge,
                    DecorationKind::Subtitle => Kind::Subtitle,
                    DecorationKind::Status => Kind::Status,
                }
                .into(),
                text: value.text,
                tone: match value.tone {
                    Tone::Neutral => WireTone::Neutral,
                    Tone::Info => WireTone::Info,
                    Tone::Ok => WireTone::Ok,
                    Tone::Warn => WireTone::Warn,
                    Tone::Error => WireTone::Error,
                }
                .into(),
                progress_percent: value.progress_percent.map(u32::from),
            };
            if let Some(at) = before {
                if record.decorations[at] == new {
                    return Ok(());
                }
                record.decorations[at] = new;
            } else {
                if record.decorations.len() >= caps::DECORATIONS_PER_PANE
                    || record.decorations.iter().filter(|held| held.plugin == new.plugin).count()
                        >= caps::DECORATIONS_PER_PLUGIN_PER_PANE
                {
                    return Err(Refused::because("too_many_decorations"));
                }
                record.decorations.push(new);
                record.decorations.sort_by_key(|decoration| {
                    self.plugin_order
                        .iter()
                        .position(|id| id == &decoration.plugin)
                        .unwrap_or(usize::MAX)
                });
            }
        } else if let Some(at) = before {
            record.decorations.remove(at);
        } else {
            return Ok(());
        }

        let record = record.clone();
        let previous_cause = std::mem::replace(&mut self.cause, cause);
        self.emit_volatile(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.cause = previous_cause;
        Ok(())
    }

    pub(crate) fn remove_plugin_decorations(&mut self, plugin: &str) {
        let changed: Vec<_> = self
            .panes
            .iter_mut()
            .filter_map(|pane| {
                let old = pane.record.decorations.len();
                pane.record.decorations.retain(|held| held.plugin != plugin);
                (pane.record.decorations.len() != old).then(|| pane.record.clone())
            })
            .collect();
        for record in changed {
            self.emit_volatile(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    pub(crate) fn set_plugin_actions(&mut self, actions: proto::PluginActions) {
        if self.plugin_actions != actions {
            self.plugin_actions = actions.clone();
            self.emit_volatile(Payload::PluginActionsChanged(actions));
        }
    }

    fn snapshot(&self) -> proto::Snapshot {
        let (asking, presence) = self.attention_now();
        proto::Snapshot {
            seq: self.seq,
            instance: self.instance,
            tabs: self.tabs.iter().map(Tab::record).collect(),
            panes: self.panes.iter().map(live_record).collect(),
            settings: Some(self.settings.clone()),
            restoring: self.restoring,
            restored_from_file: self.restored_from_file,
            plugin_actions: (!self.plugin_actions.actions.is_empty())
                .then(|| self.plugin_actions.clone()),
            asking,
            presence: Some(presence),
            human: self
                .human
                .values()
                .filter(|(_, notice)| notice.count > 0 || notice.member)
                .map(|(_, notice)| notice.clone())
                .collect(),
            closed: self
                .remembered(state_since::now_ms())
                .rev()
                .map(persist::ClosedPane::record)
                .collect(),
        }
    }

    fn subscribe(&mut self, asker: &Outbox, subscribe: session_request::Subscribe) -> Reply {
        if subscribe.runs_core_actions && !self.runs_core_actions.contains(&asker.id) {
            self.runs_core_actions.push(asker.id);
        }
        if subscribe.attends {
            self.attending.insert(asker.id);
            // Told to the subscribers already here before this one joins them: its snapshot says
            // it, and nothing reaches a subscription before its snapshot.
            self.tell_presence_as(true);
        }
        if !self.subscribers.iter().any(|subscriber| subscriber.id == asker.id) {
            self.subscribers.push(asker.clone());
        }
        Reply { detail: Some(Box::new(Detail::Snapshot(self.snapshot()))), ..Reply::done() }
    }

    /// The app to run a program's `core.` action: one on this machine, which attends, before
    /// one over ssh, and the latest to subscribe of either.
    pub(crate) fn core_action_runner(&self) -> Option<Outbox> {
        let runner = |id: &u64| self.subscribers.iter().find(|subscriber| subscriber.id == *id);
        let latest = |attending: bool| {
            self.runs_core_actions
                .iter()
                .rev()
                .filter(|id| self.attending.contains(id) == attending)
                .find_map(runner)
        };
        latest(true).or_else(|| latest(false)).cloned()
    }

    /// Takes what a window attending this daemon says of the person at the desk.
    fn report_presence(&mut self, connection: u64, report: &proto::ReportPresence) -> Reply {
        if !self.attending.contains(&connection) {
            return Reply::refused(
                "only a window attending this daemon reports the human's presence, and this \
                 connection did not subscribe as attending, so the report was not taken: \
                 subscribe with `attends` first",
            );
        }
        self.attention.report(connection, report, std::time::Instant::now());
        self.tell_presence();
        Reply::done()
    }

    fn shown(&mut self, shown: proto::Shown) -> Reply {
        if shown.about.is_none() {
            return Reply::refused("a Shown names neither a pane nor a group, so it says nothing");
        }
        self.emit(Payload::Shown(shown));
        Reply::done()
    }

    /// Lets go of presence reports that have run out by `now`, telling the subscribers if that
    /// changed anything, and says when the next one will.
    pub(crate) fn expire_presence(
        &mut self,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        let next = self.attention.expire(now);
        self.tell_presence();
        next
    }

    /// Tells the subscribers the human's presence, when it changed.
    fn tell_presence(&mut self) {
        self.tell_presence_as(self.attended());
    }

    fn tell_presence_as(&mut self, attended: bool) {
        if let Some(presence) = self.attention.presence_changed(attended, std::time::Instant::now())
        {
            self.presence_changed = true;
            self.emit(Payload::Presence(presence));
        }
    }

    /// Works out again what `pane` asks of the human, and each helper it made, since a maker's
    /// agent coming or going decides whether they ask; and tells the subscribers what changed.
    fn reconsider_asking(&mut self, pane: &str) {
        let helpers = self
            .panes
            .iter()
            .filter(|helper| helper.record.maker.as_deref() == Some(pane))
            .map(|helper| helper.record.pane.clone());
        let panes: Vec<String> = std::iter::once(pane.to_string()).chain(helpers).collect();
        self.reconsider_each(panes);
    }

    /// Works out again what each of `panes` asks of the human, and tells the subscribers what
    /// changed.
    fn reconsider_each(&mut self, panes: Vec<String>) {
        for pane in panes {
            let (now, answering) = self.pane_index(&pane).map_or((None, false), |index| {
                let held = &self.panes[index];
                (
                    attention::asking(&held.record, self.maker_hearing(&held.record)),
                    held.body.terminal().is_some_and(|terminal| terminal.answering),
                )
            });
            // A key typed at a dialog may not have answered it, and a dialog that ignored it is
            // still the one that asked: it goes on asking, as one spell, until the screen shows
            // what came of the key.
            if now.is_none() && answering {
                continue;
            }
            if let Some(changed) = self.attention.ask(&pane, now) {
                self.emit(Payload::Asking(changed));
            }
        }
    }

    /// Whether the maker of `record`'s pane can hear from it: a maker here while it holds an
    /// agent. A maker on another machine is taken not to, since this daemon cannot see whether its
    /// pane holds an agent; of the two ways to be wrong, a helper asking needlessly only asks the
    /// person to look.
    fn maker_hearing(&self, record: &proto::Pane) -> MakerHearing {
        let Some(maker) = record.maker.as_deref().filter(|_| !record.maker_closed) else {
            return MakerHearing::None;
        };
        let heard = self.pane_index(maker).is_some_and(|index| {
            self.panes[index].record.harness.as_deref().is_some_and(|agent| !agent.is_empty())
        });
        if heard { MakerHearing::Hears } else { MakerHearing::CannotHear }
    }

    /// Whether a window is attending, which is what wakes the human (MIP-4, section 10).
    pub(crate) fn attended(&self) -> bool {
        self.subscribers.iter().any(|subscriber| self.attending.contains(&subscriber.id))
    }

    /// The panes asking for the human, and the human's presence, now.
    pub(crate) fn attention_now(&self) -> (Vec<proto::Asking>, proto::Presence) {
        let now = std::time::Instant::now();
        (self.attention.asking(), self.attention.presence(self.attended(), now))
    }

    /// Whether a restore is still bringing back the panes a previous run saved.
    pub(crate) fn restoring(&self) -> bool {
        self.restoring
    }

    /// Why the session takes no change now, if it does not: it is stopping, or handing its panes
    /// to a newer daemon.
    pub(crate) fn unavailable(&self) -> Option<&'static str> {
        if self.stopping {
            Some("the daemon is stopping")
        } else if self.replacing != Replacing::No {
            Some(HANDING_OVER)
        } else {
            None
        }
    }

    /// Saves what the session holds, soon: for a change the session's own requests do not save.
    pub(crate) fn state_changed(&self) {
        self.persister.changed();
    }

    /// What a pane to make from `pane` needs to know of it, if this daemon holds it.
    pub(crate) fn held(&self, pane: &str) -> Option<making::Held> {
        let record = &self.panes[self.pane_index(pane)?].record;
        Some(making::Held {
            name: record.name_or_callsign().unwrap_or(pane).to_string(),
            cwd: record.directory.clone(),
        })
    }

    /// Sends what `event` builds to the API's subscriptions to `topic`, carrying the correlation
    /// id of the API request being carried out under this lock to the connection that sent it.
    pub(crate) fn publish(
        &self,
        topic: muster_api::Topic,
        event: impl FnOnce() -> muster_api::event::Event,
    ) {
        self.api.publish(topic, self.cause.as_ref(), event);
    }

    /// Each pane a tab's zoom hides, with the pane its tab is zoomed on.
    pub(crate) fn zoomed_away(&self) -> Vec<(String, String)> {
        let mut hidden = Vec::new();
        for tab in &self.tabs {
            let Some(zoomed) = &tab.zoomed else { continue };
            for pane in tab.layout.local_tiles().into_iter().filter(|pane| pane != zoomed) {
                hidden.push((pane.to_string(), zoomed.clone()));
            }
        }
        hidden
    }

    /// Tells the windows what now waits for the human, as the message service decided it at
    /// `order`. A group whose count is 0 has nothing waiting any more.
    pub(crate) fn tell_human(&mut self, order: u64, notices: Vec<proto::msg_answer::Notice>) {
        for notice in notices {
            let told = self.human.get(&notice.group);
            let unchanged = match told {
                Some((at, told)) => *at > order || *told == notice,
                // A group the human just joined is news with nothing waiting in it; one they
                // were never heard of in is not.
                None => notice.count == 0 && !notice.member,
            };
            if unchanged {
                continue;
            }
            // A group with nothing waiting stays, with its order, so that an older notice
            // arriving late is still known to be older.
            self.human.insert(notice.group.clone(), (order, notice.clone()));
            self.emit(Payload::HumanNotice(notice));
        }
    }

    /// Numbers an event and queues it for every subscriber. One that cannot take it has fallen
    /// too far behind to catch up from here, so it is dropped and resubscribes.
    pub(crate) fn emit(&mut self, payload: Payload) {
        self.emit_inner(payload, true);
    }

    fn emit_volatile(&mut self, payload: Payload) {
        self.emit_inner(payload, false);
    }

    fn emit_inner(&mut self, mut payload: Payload, persist: bool) {
        self.sync_emitted_last_input(&mut payload);
        self.sync_emitted_episodes(&mut payload);
        let closed_by = match &payload {
            Payload::PaneClosed(_) => self.closed_by.take(),
            _ => None,
        };
        if let Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) = &payload
            && (self.pushed_plugin_settings.is_scoped() || !record.plugin_settings.is_empty())
        {
            let placement = (record.pane.clone(), record.harness.clone(), record.directory.clone());
            self.place_for_plugins(placement);
        }
        self.tell_api(&payload, closed_by.as_deref());
        if persist
            && !matches!(
                payload,
                Payload::PaneEffect(_)
                    | Payload::PasteHeld(_)
                    | Payload::HumanNotice(_)
                    | Payload::Stopping(_)
                    | Payload::Asking(_)
                    | Payload::Presence(_)
                    | Payload::Shown(_)
                    | Payload::MessagingChanged(_)
            )
        {
            self.persister.changed();
        }
        let pane = match &payload {
            Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
            | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) => {
                Some(record.pane.clone())
            }
            Payload::PaneClosed(closed) => Some(closed.pane.clone()),
            _ => None,
        };
        let attention = crate::api::attention_event(&payload);
        if let Payload::TabOpened(proto::TabOpened { tab: Some(tab) })
        | Payload::TabChanged(proto::TabChanged { tab: Some(tab) }) = &payload
            && tab.floating.as_ref().is_some_and(|floats| !floats.panes.is_empty())
        {
            self.subscribers.retain(|subscriber| {
                if subscriber.protocol_minor >= FLOATING_PANES {
                    return true;
                }
                subscriber.disconnect();
                false
            });
        }
        if let Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }) = &payload {
            self.hand_on_ended(&record.pane.clone());
        }
        self.seq += 1;
        let message = proto::ControlMessage {
            message: Some(proto::control_message::Message::Event(proto::Event {
                seq: self.seq,
                event: Some(payload),
            })),
        };
        let frame: Arc<[u8]> = message.encode_to_vec().into();
        self.subscribers.retain(|subscriber| subscriber.push(Arc::clone(&frame)));
        if let Some(event) = attention {
            self.publish(muster_api::Topic::Attention, || event);
        }
        if let Some(pane) = pane {
            self.reconsider_asking(&pane);
        }
    }

    /// Hands on what ended of the work queued for `pane` without a request: an agent leaving
    /// ends it, and that is told as the pane's record changing.
    fn hand_on_ended(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let changed = &mut self.panes[index];
        let Some(terminal) = changed.body.terminal_mut() else { return };
        let events = terminal.compaction.take_events();
        let ready = terminal.ready.take_ended();
        self.verb_events(pane, events);
        self.ready_lines_ended(pane, ready);
    }

    /// Tells the API's subscribers what `payload` changed about a pane as they read it.
    fn tell_api(&mut self, payload: &Payload, closed_by: Option<&str>) {
        match payload {
            // A pane opens before it is placed, and whether it is hidden is its tab's to say, so
            // a client hears of it from the tab event that places it.
            Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })
                if let Some(tab) = self.tab_of(&record.pane) =>
            {
                let hidden = self.tabs[tab].hidden;
                api_pane(
                    &mut self.api_panes,
                    &mut self.plugins,
                    &self.api,
                    self.cause.as_ref(),
                    record,
                    hidden,
                );
            }
            Payload::PaneClosed(closed) => {
                if let Some(last) = self.api_panes.remove(&closed.pane) {
                    let reason = match closed.reason() {
                        proto::CloseReason::Exited => "exited",
                        proto::CloseReason::Requested | proto::CloseReason::Unspecified => {
                            "requested"
                        }
                    };
                    self.plugins.closed(&last, reason, closed_by);
                    let pane = closed.pane.clone();
                    self.publish(muster_api::Topic::Panes, || {
                        muster_api::event::Event::PaneClosed(muster_api::PaneClosed { pane })
                    });
                }
            }
            Payload::TabOpened(proto::TabOpened { tab: Some(tab) })
            | Payload::TabChanged(proto::TabChanged { tab: Some(tab) }) => {
                let panes: Vec<String> = self
                    .tabs
                    .iter()
                    .find(|held| held.name == tab.tab)
                    .map(|held| {
                        held.layout.local_members().into_iter().map(str::to_string).collect()
                    })
                    .unwrap_or_default();
                self.api_panes_changed(&panes);
            }
            _ => {}
        }
    }

    /// Refreshes a pane change from the writer's clock so it can follow a fresh snapshot without
    /// rolling the input timestamp back.
    fn sync_emitted_last_input(&mut self, payload: &mut Payload) {
        let (Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })) = payload
        else {
            return;
        };
        let Some(pane) = self.panes.iter_mut().find(|pane| pane.record.pane == record.pane) else {
            return;
        };
        if let Some(terminal) = pane.body.terminal() {
            sync_last_input(&mut pane.record, &terminal.io);
        }
        if let Some(live) = pane.record.last_input_at_ms
            && record.last_input_at_ms.is_none_or(|emitted| live > emitted)
        {
            record.last_input_at_ms = Some(live);
        }
    }

    fn sync_emitted_episodes(&mut self, payload: &mut Payload) {
        let (Payload::PaneOpened(proto::PaneOpened { pane: Some(record) })
        | Payload::PaneChanged(proto::PaneChanged { pane: Some(record) })) = payload
        else {
            return;
        };
        let Some(index) = self.pane_index(&record.pane) else { return };
        let manifests = self.detecting.manifests();
        let held = &mut self.panes[index];
        sync_episodes(held, manifests.as_deref(), state_since::now_ms());
        let live = &held.record;
        record.state_since_ms = live.state_since_ms;
        record.turn = live.turn;
        record.work = live.work;
        record.rest = live.rest;
        record.block = live.block;
        record.wait.clone_from(&live.wait);
        record.orphan.clone_from(&live.orphan);
        record.in_reach = live.in_reach;
        record.compacting_itself = live.compacting_itself;
        record.pending.clone_from(&live.pending);
        record.can = live.can;
    }

    pub(crate) fn refresh_pane_episodes(
        &mut self,
        now_ms: u64,
        hooks: &HashMap<String, u64>,
    ) -> std::time::Duration {
        let manifests = self.detecting.manifests();
        let mut changed = Vec::new();
        let mut delay = std::time::Duration::MAX;
        for pane in &mut self.panes {
            let live_until_ms =
                hooks.get(&pane.record.pane).copied().filter(|end_ms| *end_ms > now_ms);
            pane.episodes.hooks_live = live_until_ms.is_some();
            if let Some(end_ms) = live_until_ms {
                delay = delay.min(std::time::Duration::from_millis(end_ms - now_ms));
            }
            if let Some(terminal) = pane.body.terminal()
                && pane.record.harness.is_none()
                && let Some(remaining) =
                    agent_to_come().checked_sub(terminal.io.since_agent_started())
            {
                delay = delay.min(remaining);
            }
            let before = pane.record.episodes();
            let state_since_ms = pane.record.state_since_ms;
            sync_episodes(pane, manifests.as_deref(), now_ms);
            if pane.record.episodes() != before || pane.record.state_since_ms != state_since_ms {
                changed.push(pane.record.clone());
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        delay
    }

    /// Weighs each of `panes` that this daemon runs against what the API last said of it.
    fn api_panes_changed(&mut self, panes: &[String]) {
        for name in panes {
            let hidden = self.hidden(name);
            if let Some(pane) = self.panes.iter_mut().find(|pane| pane.record.pane == *name) {
                if let Some(terminal) = pane.body.terminal() {
                    sync_last_input(&mut pane.record, &terminal.io);
                }
                api_pane(
                    &mut self.api_panes,
                    &mut self.plugins,
                    &self.api,
                    self.cause.as_ref(),
                    &pane.record,
                    hidden,
                );
            }
        }
    }

    /// Every pane as the API describes it, for a subscription's snapshot.
    pub(crate) fn api_panes(&self) -> Vec<muster_api::Pane> {
        self.api_panes
            .values()
            .cloned()
            .map(|mut pane| {
                if let Some(live) = self
                    .panes
                    .iter()
                    .find(|held| held.record.pane == pane.pane)
                    .and_then(|held| held.body.terminal())
                    .and_then(|terminal| terminal.io.last_input_at_ms())
                    && pane.last_input_at_ms.is_none_or(|recorded| live > recorded)
                {
                    pane.last_input_at_ms = Some(live);
                }
                pane
            })
            .collect()
    }

    fn hidden(&self, pane: &str) -> bool {
        self.tab_of(pane).is_some_and(|index| self.tabs[index].hidden)
    }

    // -----------------------------------------------------------------------------------------
    // Panes

    /// Checks a create and reserves its names. The pane is started outside the lock
    /// ([`Starting::start`]) and finished by [`Session::started`].
    fn create(&mut self, create: pane_request::Create) -> Handled {
        match self.prepare(create) {
            Ok(starting) => Handled::Start(Box::new(starting)),
            Err(reply) => Handled::Reply(reply),
        }
    }

    fn prepare(&mut self, create: pane_request::Create) -> Result<Starting, Reply> {
        self.check_new_pane(&create.pane)?;
        if create.command.as_deref() == Some("") {
            return Err(Reply::refused("the command is empty; leave it out to start a shell"));
        }
        let given = self.check_label(&create.pane, create.name.as_deref())?;
        let maker = create.maker.filter(|maker| !maker.is_empty());
        if let Some(maker) = &maker {
            valid_name("maker", maker).map_err(Reply::refused)?;
            if *maker == create.pane {
                return Err(Reply::refused("a pane cannot be its own helper"));
            }
        }
        let target = self.target(create.placement, &create.pane, maker.as_deref())?;
        let neighbour = match &target {
            Target::Beside { pane, .. } | Target::Over { pane, .. } => {
                self.pane_index(pane).map(|index| &self.panes[index])
            }
            Target::NewTab { .. }
            | Target::Helpers { .. }
            | Target::InTree { .. }
            | Target::Reopened { .. } => None,
        };
        let grid = match create.grid.map(grid) {
            Some(grid) => grid.map_err(Reply::refused)?,
            None => neighbour
                .and_then(|pane| pane.body.terminal())
                .map_or(Grid::FALLBACK, |terminal| terminal.io.grid()),
        };
        let (cwd, named) = match create.directory.filter(|cwd| !cwd.is_empty()) {
            Some(cwd) => (PathBuf::from(cwd), !create.directory_inherited),
            None => {
                (neighbour.and_then(Pane::live_cwd).unwrap_or_else(|| self.home.clone()), false)
            }
        };

        let callsign = self.draw_callsign(given, Some(&cwd), &create.callsigns_elsewhere);
        let name = given.unwrap_or(&callsign);
        let which = spawn::Which { pane: &create.pane, name, callsign: &callsign };
        let (argv, environment) = self.launch(which, create.command.as_deref(), &create.env);

        self.reserve_pane(&create.pane, &target, &callsign);
        Ok(Starting {
            pane: create.pane,
            label: create.name,
            label_from_session: false,
            callsign,
            command: create.command,
            quiet: create.quiet,
            maker,
            target,
            grid,
            cwd,
            home_instead: (!named).then(|| self.home.clone()),
            argv,
            environment,
            reopening: None,
        })
    }

    pub(crate) fn prepare_canvas(
        &mut self,
        create: pane_request::CreateCanvas,
    ) -> Result<StartingCanvas, CanvasFailure> {
        self.check_new_pane(&create.pane).map_err(CanvasFailure::request)?;
        if let Some(why) = self.unavailable() {
            return Err(CanvasFailure::unavailable(why));
        }
        let given = self
            .check_label(&create.pane, create.name.as_deref())
            .map_err(CanvasFailure::request)?;
        let target =
            self.target(create.placement, &create.pane, None).map_err(CanvasFailure::request)?;
        if let Some(opened_by) = &create.opened_by {
            valid_name("opening pane", opened_by).map_err(CanvasFailure::invalid)?;
        }
        let content = create
            .document
            .ok_or_else(|| CanvasFailure::invalid("the request carries no canvas document"))?;
        let callsign = self.draw_callsign(given, None, &create.callsigns_elsewhere);
        self.reserve_pane(&create.pane, &target, &callsign);
        let document = Document { revision: 1, content };
        let record = proto::Pane {
            pane: create.pane,
            name: create.name,
            callsign: Some(callsign),
            quiet: create.quiet,
            ..proto::Pane::default()
        };
        Ok(StartingCanvas { record, target, opened_by: create.opened_by, document })
    }

    pub(crate) fn canvas_started(
        &mut self,
        starting: StartingCanvas,
        stored: Result<(), CanvasFailure>,
    ) -> canvas::Answer {
        let StartingCanvas { mut record, target, opened_by, document } = starting;
        let name = record.pane.clone();
        self.release_pane(&name, &target);
        if let Err(refused) = stored {
            self.state_changed();
            return Err(refused);
        }
        if let Some(refused) = self.placement_refusal(&name, &target) {
            self.state_changed();
            return Err(CanvasFailure::request(refused));
        }
        record.kind = Some(proto::pane::Kind::Canvas(document.metadata(opened_by)));
        let created = proto::Created { callsign: record.callsign.clone().unwrap_or_default() };
        self.open_document(record, None);
        self.place(&name, target);
        Ok(Reply { detail: Some(Box::new(Detail::Created(created))), ..Reply::done() })
    }

    fn create_conversation(&mut self, create: pane_request::CreateConversation) -> Reply {
        let prepare = || -> Result<_, Reply> {
            self.check_new_pane(&create.pane)?;
            if let Some(why) = self.unavailable() {
                return Err(Reply::refused(why));
            }
            let conversation = create
                .conversation
                .ok_or_else(|| Reply::refused("the request carries no conversation target"))?;
            persist::validate_conversation(&conversation).map_err(Reply::refused)?;
            self.check_conversation_available(&conversation)?;
            let target = self.target(create.placement, &create.pane, None)?;
            Ok((conversation, target))
        };
        let (conversation, target) = match prepare() {
            Ok(prepared) => prepared,
            Err(refused) => return refused,
        };
        let callsign = self.draw_callsign(None, None, &create.callsigns_elsewhere);
        let pane = create.pane;
        let record = proto::Pane {
            pane: pane.clone(),
            title: conversation.group.clone(),
            callsign: Some(callsign.clone()),
            kind: Some(proto::pane::Kind::Conversation(conversation)),
            ..proto::Pane::default()
        };
        self.open_document(record, None);
        self.place(&pane, target);
        Reply {
            detail: Some(Box::new(Detail::Created(proto::Created { callsign }))),
            ..Reply::done()
        }
    }

    fn open_document(&mut self, record: proto::Pane, hidden_from: Option<persist::ClosedTab>) {
        self.adopt_document(record, hidden_from);
        let record = self.panes.last().expect("the pane just opened").record.clone();
        self.emit(Payload::PaneOpened(proto::PaneOpened { pane: Some(record) }));
    }

    fn check_conversation_available(
        &self,
        target: &proto::ConversationTarget,
    ) -> Result<(), Reply> {
        if self.panes.iter().any(|pane| pane.record.conversation() == Some(target))
            || self
                .closed
                .iter()
                .any(|closed| closed.reopening && closed.pane.conversation.as_ref() == Some(target))
        {
            return Err(Reply::refused(format!(
                "a pane for {} is already open or being reopened on this daemon",
                target.group
            )));
        }
        Ok(())
    }

    pub(crate) fn adopt_document(
        &mut self,
        mut record: proto::Pane,
        hidden_from: Option<persist::ClosedTab>,
    ) {
        self.next_serial += 1;
        let body = if record.conversation().is_some() {
            PaneBody::Conversation
        } else {
            PaneBody::Canvas(Arc::new(Canvas::default()))
        };
        let mut saved = crate::episodes::Saved::default();
        if let Some(number) = record.reopened_after {
            saved.closed(number);
        }
        let now_ms = state_since::now_ms();
        record.state_since_ms.get_or_insert(now_ms);
        let episodes = crate::episodes::Episodes::handoff(&saved, &mut record, 0, None, now_ms);
        self.panes.push(Pane {
            record,
            episodes,
            serial: self.next_serial,
            body,
            quiet_before_orphaned: None,
            kept_after_maker_closed: false,
            hidden_from,
        });
    }

    fn check_new_pane(&self, pane: &str) -> Result<(), Reply> {
        valid_name("pane", pane).map_err(Reply::refused)?;
        if self.pane_index(pane).is_some() {
            return Err(Reply::already());
        }
        if self.reserved.contains(pane) {
            return Err(Reply::refused(format!(
                "a pane {pane} is being started by another request"
            )));
        }
        if self.stopping {
            return Err(Reply::refused("the daemon is stopping"));
        }
        Ok(())
    }

    fn check_label<'a>(
        &self,
        pane: &str,
        label: Option<&'a str>,
    ) -> Result<Option<&'a str>, Reply> {
        let given = given_name(label);
        if let Some(given) = given
            && let Some(taken) = self.name_taken(given, pane)
        {
            return Err(taken);
        }
        Ok(given)
    }

    fn reserve_pane(&mut self, pane: &str, target: &Target, callsign: &str) {
        self.reserved.insert(pane.to_string());
        if let Some(name) = target.new_tab() {
            self.reserved.insert(name.to_string());
        }
        self.naming.insert(callsign.to_string(), pane.to_string());
    }

    fn release_pane(&mut self, pane: &str, target: &Target) {
        self.reserved.remove(pane);
        if let Some(name) = target.new_tab() {
            self.reserved.remove(name);
        }
        self.naming.retain(|_, reserved| reserved != pane);
    }

    fn starting_refusal(&self, pane: &str, target: &Target) -> Option<Reply> {
        match target {
            _ if self.stopping => Some(Reply::refused("the daemon stopped while the pane started")),
            _ if self.replacing != Replacing::No => Some(Reply::refused(
                "the daemon began handing its panes to a new one while the pane started; ask again",
            )),
            _ => self.placement_refusal(pane, target),
        }
    }

    fn placement_refusal(&self, pane: &str, target: &Target) -> Option<Reply> {
        match target {
            Target::Beside { pane, .. } | Target::Over { pane, .. } => {
                let Some(index) = self.tab_of(pane) else {
                    return Some(Reply::not_there(format!("{pane} closed while the pane was starting")));
                };
                if matches!(target, Target::Over { .. }) {
                    return self.local_float_refusal(index);
                }
                if !self.tabs[index].layout.has_local_tile(pane) {
                    return Some(Reply::refused(format!("{pane} is floating; split beside a tiled pane")));
                }
                None
            }
            Target::InTree {
                tab, layout, complete, generation, based_on, based_on_local_float_revision, ..
            } => self.check_layout(
                tab, layout, *complete, (*generation, *based_on, *based_on_local_float_revision), Some(pane),
            )
                .err()
                .map(|refused| {
                    Reply::refused(format!(
                        "the tab changed while the pane was starting, and the layout no longer fits: {}",
                        refused.reason
                    ))
                }),
            _ => None,
        }
    }

    /// Checks a reopen and reserves its names, as [`Session::prepare`] does a create's. The pane
    /// starts outside the lock once what ran in it has ended ([`Starting::start`]), and
    /// [`Session::started`] places it.
    fn reopen(&mut self, reopen: pane_request::Reopen) -> Handled {
        match self.prepare_reopen(reopen, false) {
            Ok(starting) => starting,
            Err(reply) => Handled::Reply(reply),
        }
    }

    /// `with_maker` when the daemon reopens a helper because its maker was reopened, rather than
    /// somebody asking for the helper.
    pub(crate) fn prepare_reopen(
        &mut self,
        reopen: pane_request::Reopen,
        with_maker: bool,
    ) -> Result<Handled, Reply> {
        if self.stopping {
            return Err(Reply::refused("the daemon is stopping"));
        }
        valid_name("tab", &reopen.tab).map_err(Reply::refused)?;
        let now_ms = state_since::now_ms();
        self.forget_expired_closed();
        let asked = reopen.pane.as_str();
        let Some(index) = self.closed.iter().rposition(|closed| {
            closed.until_ms > now_ms
                && (closed.pane.name == asked || closed.pane.callsign.as_deref() == Some(asked))
        }) else {
            return Err(Reply::not_there(format!(
                "no pane closed on this daemon is remembered as {asked}: it was not closed here, \
                 its time to be reopened is up, or it was reopened already"
            )));
        };
        self.check_reopenable(&self.closed[index], with_maker)?;
        self.free_tab(&reopen.tab)?;
        self.closed[index].reopening = true;
        let closed = self.closed[index].clone();
        let saved = closed.pane.clone();
        let pane = saved.name.clone();

        let name_taken = given_name(saved.label.as_deref())
            .filter(|given| self.name_taken(given, &pane).is_some())
            .map(str::to_string);
        let label = if name_taken.is_some() { None } else { saved.label.clone() };
        let callsign_taken =
            saved.callsign.clone().filter(|callsign| self.callsign_clashes(callsign, &pane));
        let callsign = match saved.callsign.clone().filter(|_| callsign_taken.is_none()) {
            Some(callsign) => callsign,
            None => self.draw_callsign(
                given_name(label.as_deref()),
                saved.grid.is_some().then_some(saved.cwd.as_path()),
                &[],
            ),
        };
        let target = Target::Reopened { tab: closed.tab.clone(), fresh: reopen.tab };
        self.reserve_pane(&pane, &target, &callsign);
        if saved.grid.is_none() {
            let reopening =
                ReopeningDocument { closed, target, label, callsign, callsign_taken, name_taken };
            return Ok(if saved.conversation.is_some() {
                Handled::ReopenConversation(Box::new(reopening))
            } else {
                Handled::ReopenCanvas(Box::new(reopening))
            });
        }

        let called = given_name(label.as_deref()).unwrap_or(&callsign).to_string();
        let which = spawn::Which { pane: &pane, name: &called, callsign: &callsign };
        let shell = self.settings.shell.clone().unwrap_or_default();
        let resume = saved.resume.as_ref().map(|resume| resume.runnable(&pane, &saved.cwd));
        let line = resume
            .as_ref()
            .map(|resume| resume.line(&pty::shell(shell.command.as_deref(), &self.inherited)));
        let (argv, environment) = self.launch_with(&shell, which, line.as_deref(), &HashMap::new());
        let plain = self.launch_with(&shell, which, None, &HashMap::new());
        let program_resume = saved
            .resume
            .is_none()
            .then(|| self.program_launch(&shell, which, saved.program_resume.as_ref()))
            .flatten();

        Ok(Handled::Start(Box::new(Starting {
            pane,
            label_from_session: saved.label_from_session && label.is_some(),
            label,
            callsign,
            command: resume.as_ref().map(|resume| resume.command.join(" ")),
            quiet: saved.quiet,
            maker: saved.maker.clone(),
            target,
            grid: saved.grid.expect("the state file checked this terminal's grid"),
            cwd: saved.cwd.clone(),
            home_instead: None,
            argv,
            environment,
            reopening: Some(Box::new(Reopening {
                _work_log: self.persister.pin_reopening_log(&saved.episodes),
                closed,
                plain,
                home: self.home.clone(),
                resume,
                program_resume,
                callsign_taken,
                name_taken,
                with_maker,
            })),
        })))
    }

    fn check_reopenable(
        &self,
        closed: &persist::ClosedPane,
        with_maker: bool,
    ) -> Result<(), Reply> {
        let pane = &closed.pane.name;
        if closed.reopening || self.pane_index(pane).is_some() || self.reserved.contains(pane) {
            return Err(Reply::refused(format!(
                "pane {pane} is open, or being started, so there is nothing to reopen"
            )));
        }
        if with_maker && closed.pane.grid.is_none() {
            return Err(Reply::refused(format!("pane {pane} has no maker")));
        }
        if let Some(target) = &closed.pane.conversation {
            self.check_conversation_available(target)?;
        }
        Ok(())
    }

    pub(crate) fn reopen_conversation(&mut self, starting: ReopeningDocument) -> Reply {
        let record = saved_conversation_record(&starting.closed.pane);
        self.reopen_document(starting, record)
    }

    pub(crate) fn reopen_canvas(
        &mut self,
        starting: ReopeningDocument,
        document: std::io::Result<Document>,
    ) -> Reply {
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                let name = &starting.closed.pane.name;
                self.release_pane(name, &starting.target);
                self.reopen_failed(&starting.closed);
                return Reply::refused(format!("could not reopen canvas {name}: {error}"));
            }
        };
        let record = saved_canvas_record(&starting.closed.pane, &document);
        self.reopen_document(starting, record)
    }

    fn reopen_document(&mut self, starting: ReopeningDocument, mut record: proto::Pane) -> Reply {
        let ReopeningDocument { closed, target, label, callsign, callsign_taken, name_taken } =
            starting;
        let name = closed.pane.name.clone();
        self.release_pane(&name, &target);
        if let Some(refused) = self.starting_refusal(&name, &target) {
            self.reopen_failed(&closed);
            return refused;
        }
        record.name = label;
        record.callsign = Some(callsign.clone());
        record.reopened_after = closed.pane.episodes.reopened_after();
        let reopened_after = record.reopened_after;
        self.open_document(record, closed.pane.hidden_from);
        self.closed.retain(|closed| closed.pane.name != name);
        self.adopt_helpers(&name, reopened_after);
        let Target::Reopened { tab, fresh } = target else {
            unreachable!("a pane is reopened where it was placed")
        };
        let (tab, made_tab) = self.place_reopened(&name, &tab, fresh);
        let reopened = proto::Reopened {
            pane: name,
            callsign,
            tab,
            made_tab,
            resumed: false,
            callsign_taken,
            name_taken,
        };
        Reply { detail: Some(Box::new(Detail::Reopened(reopened))), ..Reply::done() }
    }

    /// Whether `callsign`, a closed pane's, would now mean another pane too: one open here, or
    /// starting, holds it as its callsign or its name, or an agent joined messaging by it.
    fn callsign_clashes(&self, callsign: &str, pane: &str) -> bool {
        self.callsign_holder(callsign, pane).is_some()
            || self
                .panes
                .iter()
                .any(|open| given_name(open.record.name.as_deref()) == Some(callsign))
            || self.closed.iter().any(|closed| {
                closed.reopening
                    && closed.pane.name != pane
                    && given_name(closed.pane.label.as_deref()) == Some(callsign)
            })
            || poison::lock(&self.joined, "daemon.messages.joined").contains_key(callsign)
    }

    /// Leaves a pane a reopen did not bring back to be reopened again.
    fn reopen_failed(&mut self, closed: &persist::ClosedPane) {
        match self.closed.iter_mut().find(|kept| kept.pane.name == closed.pane.name) {
            Some(kept) => kept.reopening = false,
            None => self.closed.push(persist::ClosedPane { reopening: false, ..closed.clone() }),
        }
    }

    /// The program a pane starts, and its environment: the configured shell, running `command`
    /// first when there is one.
    fn launch(
        &self,
        which: spawn::Which<'_>,
        command: Option<&str>,
        requested: &HashMap<String, String>,
    ) -> Launched {
        let shell = self.settings.shell.clone().unwrap_or_default();
        self.launch_with(&shell, which, command, requested)
    }

    /// As [`Session::launch`], under `shell` rather than the configured one.
    fn launch_with(
        &self,
        shell: &proto::Shell,
        which: spawn::Which<'_>,
        command: Option<&str>,
        requested: &HashMap<String, String>,
    ) -> Launched {
        let login = shell.mode() != proto::ShellMode::NonLogin;
        let environment = spawn::environment(
            &self.inherited,
            requested,
            which,
            command,
            &self.data,
            &self.reachable,
            spawn::Settings { shell, cursor: self.settings.cursor.as_ref() },
        );
        if shell.sudo.unwrap_or(false) {
            spawn::put_entry_in_home(&environment, &self.data);
        }
        spawn::start(
            &pty::shell(shell.command.as_deref(), &self.inherited),
            login,
            command.is_some(),
            environment,
            &self.data.shell_integration(),
        )
    }

    fn program_launch(
        &self,
        shell: &proto::Shell,
        which: spawn::Which<'_>,
        record: Option<&program_resume::Record>,
    ) -> Option<ProgramLaunch> {
        Some(ProgramLaunch {
            record: record?.clone(),
            policy: self.resume_policy.clone(),
            daemon: self.reachable.daemon.clone()?,
            shell: pty::shell(shell.command.as_deref(), &self.inherited),
            login: shell.mode() != proto::ShellMode::NonLogin,
            scripts: self.data.shell_integration(),
            environment: spawn::environment(
                &self.inherited,
                &HashMap::new(),
                which,
                None,
                &self.data,
                &self.reachable,
                spawn::Settings { shell, cursor: self.settings.cursor.as_ref() },
            ),
        })
    }

    /// Finishes a create once its process has started, or failed to. The names it reserved are
    /// released either way, and a pane whose place went away while it started is ended again.
    pub(crate) fn started(&mut self, mut starting: Starting, started: Started) -> Reply {
        self.release_pane(&starting.pane, &starting.target);
        let reopening = starting.reopening.take();
        // A reopen that does not come to a pane leaves the pane to be reopened again.
        let unopened = |session: &mut Session, reply: Reply| {
            if let Some(reopening) = &reopening {
                session.reopen_failed(&reopening.closed);
            }
            reply
        };
        let program = &starting.argv[0];
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                let reply = Self::could_not_start(&starting.pane, program, &starting.cwd, &error);
                return unopened(self, reply);
            }
        };
        if let Some(reply) = self.starting_refusal(&starting.pane, &starting.target) {
            drop(started.master);
            pty::abandon(started.child.id().cast_signed());
            return unopened(self, reply);
        }

        let created = proto::Created { callsign: starting.callsign.clone() };
        let record = proto::Pane {
            pane: starting.pane.clone(),
            name: starting.label,
            name_from_session: starting.label_from_session,
            callsign: Some(starting.callsign),
            directory: starting.cwd.display().to_string(),
            command: starting.command,
            quiet: starting.quiet,
            maker: starting.maker,
            // It starts with no agent in it, which this daemon sees, and which detection's first
            // look reports as the process's word. Said now, so the pane's announcement already
            // has it and that first look changes nothing a subscriber hears.
            state_since_ms: Some(state_since::now_ms()),
            state_source: proto::StateSource::Process.into(),
            ..proto::Pane::default()
        };
        let Some(reopening) = reopening else {
            if let Err(reply) = self.open(record, starting.grid, started, program, None) {
                return reply;
            }
            self.place(&starting.pane, starting.target);
            return Reply { detail: Some(Box::new(Detail::Created(created))), ..Reply::done() };
        };

        let placement = StartedPane { grid: starting.grid, program, target: starting.target };
        self.finish_reopen(record, placement, *reopening, started)
    }

    /// Opens and places a reopened pane once its process has started: joined with its maker again
    /// when that is open here, and running its agent's session when it resumes one, as a restored
    /// pane is.
    fn finish_reopen(
        &mut self,
        mut record: proto::Pane,
        started: StartedPane<'_>,
        reopening: Reopening,
        process: pty::Started,
    ) -> Reply {
        let StartedPane { grid, program, target } = started;
        let saved = &reopening.closed.pane;
        record.color.clone_from(&saved.color);
        let maker = saved.maker.as_deref();
        let maker_open = maker.is_some_and(|maker| self.pane_index(maker).is_some());
        // A helper can close before its maker, as when a client closes a maker's helpers deepest
        // first, and come back before it: it comes back as its maker's close would have left it,
        // asking for the person, until its maker is reopened and takes it back.
        let maker_closed_here = maker.filter(|_| !maker_open).and_then(|maker| {
            self.closed
                .iter()
                .find(|closed| closed.pane.name == maker)
                .map(persist::ClosedPane::record)
        });
        let reunited = maker_open || (reopening.with_maker && maker_closed_here.is_none());
        let mut quiet_before_orphaned = saved.quiet_before_orphaned;
        // Somebody asked for this helper while its maker is closed, so it is theirs to close. Not
        // one coming back with a maker that closed again while it started.
        let kept = maker.is_some() && !maker_open && !reopening.with_maker;
        if reunited {
            if saved.maker_closed {
                record.quiet = saved.quiet_before_orphaned.unwrap_or(saved.quiet);
            }
            record.maker_closed = false;
            quiet_before_orphaned = None;
        } else if maker_closed_here.is_some() && !saved.maker_closed {
            record.maker_closed = true;
            quiet_before_orphaned = Some(saved.quiet);
            record.quiet = false;
        } else {
            record.maker_closed = saved.maker_closed;
        }
        if let Some(resume) = &reopening.resume {
            record.session = Some(resume.session.clone());
            record.resume = Some(resume.record());
            // In its state before it closed, which this run of the agent did not see begin.
            record.state_since_ms = None;
        }
        record.plugin_settings = persist::plugin_settings_record(&saved.plugin_settings);
        record.context_generation = saved.context_generation + 1;
        let mut episodes = saved.episodes.clone();
        if let Some(orphan) = &mut episodes.orphan {
            orphan.kept |= kept;
        }
        if let Err(reply) = self.open(record.clone(), grid, process, program, Some(episodes)) {
            self.reopen_failed(&reopening.closed);
            return reply;
        }
        self.closed.retain(|closed| closed.pane.name != record.pane);
        let index = self.pane_index(&record.pane).expect("the pane just opened");
        let reopened = &mut self.panes[index];
        reopened.hidden_from.clone_from(&saved.hidden_from);
        reopened.quiet_before_orphaned = quiet_before_orphaned;
        reopened.kept_after_maker_closed = kept && record.maker_closed;
        if let Some(maker) = maker_closed_here.filter(|_| !saved.maker_closed) {
            reopened.episodes.orphan_after(&mut reopened.record, &maker);
            let record = reopened.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        if let Some(resume) = &reopening.resume {
            let terminal =
                self.panes[index].body.terminal_mut().expect("just opened a terminal pane");
            terminal.session_id = Some(resume.session.clone());
            terminal.restart_env.clone_from(&resume.env);
            terminal.resume = Some(resume.clone());
        }
        let Target::Reopened { tab, fresh } = target else {
            unreachable!("a reopen is placed where the pane was")
        };
        let (tab, made_tab) = self.place_reopened(&record.pane, &tab, fresh);
        self.adopt_helpers(&record.pane, saved.episodes.reopened_after());
        let resumed = reopening.resume.is_some();
        log::info(
            "daemon.pane.reopened",
            fields! {
                "pane" => record.pane,
                "tab" => tab,
                "made_tab" => made_tab,
                "agent" => reopening.closed.agent.as_deref().unwrap_or_default(),
                "resumed" => resumed,
                "flags" => reopening.resume.as_ref().map(|resume| {
                    flag_names(resume.command.get(1..).unwrap_or_default())
                }).unwrap_or_default(),
                "callsign_taken" => reopening.callsign_taken.is_some(),
                "name_taken" => reopening.name_taken.is_some(),
            },
        );
        let reopened = proto::Reopened {
            pane: record.pane,
            callsign: record.callsign.clone().unwrap_or_default(),
            tab,
            made_tab,
            resumed,
            callsign_taken: reopening.callsign_taken,
            name_taken: reopening.name_taken,
        };
        Reply { detail: Some(Box::new(Detail::Reopened(reopened))), ..Reply::done() }
    }

    /// Puts a reopened pane back in the tab it closed out of: where it was when that is
    /// unchanged, else beside a pane it was beside, else at the tab's end. A tab spanning
    /// machines is the window's to arrange, so it goes elsewhere. With that tab gone, a helper
    /// joins its maker's helpers; anything else gets a tab of its own, `fresh`, named and hidden
    /// as the old one was. Says which tab it went into, and whether it made it.
    fn place_reopened(
        &mut self,
        pane: &str,
        closed: &persist::ClosedTab,
        fresh: String,
    ) -> (String, bool) {
        let in_old_tab =
            self.tab_index(&closed.name).filter(|&index| !self.tabs[index].layout.has_foreign());
        let among_helpers =
            || closed.helpers_of.as_deref().and_then(|maker| self.helpers_tab(maker));
        if let Some(index) = in_old_tab.or_else(among_helpers) {
            let place = in_old_tab.is_some().then_some(closed);
            return (self.put_back_into(index, pane, place), false);
        }
        let mut layout = Layout::default();
        let local_float_revision = put_back(&mut layout, pane, Some(closed));
        let tab = Tab {
            name: fresh.clone(),
            label: closed.label.clone(),
            color: closed.color.clone(),
            layout,
            zoomed: None,
            hidden: closed.hidden,
            helpers_of: closed.helpers_of.clone(),
            layout_generation: 0,
            local_float_revision,
        };
        let record = tab.record();
        self.tabs.push(tab);
        self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
        (fresh, true)
    }

    /// Puts `pane` into tab `index`: between `beside` as it was when that part of the tab is
    /// unchanged, else beside one of them, else at the tab's end. Says the tab's name.
    fn put_back_into(
        &mut self,
        index: usize,
        pane: &str,
        place: Option<&persist::ClosedTab>,
    ) -> String {
        let tab = &mut self.tabs[index];
        tab.local_float_revision =
            tab.local_float_revision.max(put_back(&mut tab.layout, pane, place));
        let (name, record) = (tab.name.clone(), tab.record());
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        name
    }

    /// Joins `maker`, open here again, with its helpers here that its close left marked: each
    /// is its helper again, with the quiet it had, and the person is not told of a close that has
    /// been undone.
    fn adopt_helpers(&mut self, maker: &str, reopened_after: Option<u64>) {
        self.linked_reopens_before_orphan.remove(maker);
        self.adopt_helpers_where(maker, |_, orphan| match maker_closing(orphan) {
            None => true,
            Some(closing) => reopened_after.is_some_and(|after| closing <= after),
        });
    }

    /// [`Self::adopt_helpers`] for a maker on a linked machine, of exactly `orphans`.
    pub(crate) fn adopt_orphans(&mut self, maker: &str, orphans: &Orphans) {
        self.adopt_helpers_where(maker, |helper, orphan| {
            orphans.contains(&orphan_key(helper, orphan))
        });
    }

    /// The helpers of `maker` whose close `reopened_after`, shown in the linked mirror, may have
    /// undone. The mirror lags, so the maker may have closed again since that reopening.
    pub(crate) fn orphans_before(&self, maker: &str, reopened_after: u64) -> Orphans {
        let shown = self.linked_reopens_before_orphan.get(maker);
        let is_new = shown.is_none_or(|shown| reopened_after > *shown);
        let open = self
            .panes
            .iter()
            .filter(|helper| {
                helper.record.maker.as_deref() == Some(maker) && helper.record.maker_closed
            })
            .map(|helper| (&helper.record.pane, helper.record.orphan.as_ref()));
        let closed = self
            .closed
            .iter()
            .filter(|closed| closed.with_maker && closed.pane.maker.as_deref() == Some(maker))
            .map(|closed| (&closed.pane.name, closed.pane.episodes.orphan.as_ref()));
        open.chain(closed)
            .filter(|(_, orphan)| {
                maker_closing(*orphan).map_or(is_new, |closing| closing <= reopened_after)
            })
            .map(|(helper, orphan)| orphan_key(helper, orphan))
            .collect()
    }

    fn adopt_helpers_where(
        &mut self,
        maker: &str,
        reopened: impl Fn(&str, Option<&proto::PaneOrphan>) -> bool,
    ) {
        let mut adopted = Vec::new();
        for helper in &mut self.panes {
            if helper.record.maker.as_deref() != Some(maker)
                || !helper.record.maker_closed
                || !reopened(&helper.record.pane, helper.record.orphan.as_ref())
            {
                continue;
            }
            helper.record.maker_closed = false;
            helper.kept_after_maker_closed = false;
            if let Some(quiet) = helper.quiet_before_orphaned.take() {
                helper.record.quiet = quiet;
            }
            adopted.push(helper.record.clone());
        }
        for record in adopted {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        let with_it = self.closed.iter().filter(|closed| {
            closed.with_maker
                && !closed.reopening
                && closed.pane.maker.as_deref() == Some(maker)
                && reopened(&closed.pane.name, closed.pane.episodes.orphan.as_ref())
        });
        self.reopens.extend(with_it.map(|closed| closed.pane.name.clone()));
    }

    pub(crate) fn orphaned_by(&mut self) -> BTreeSet<&str> {
        let makers: BTreeSet<_> = self
            .panes
            .iter()
            .filter_map(|pane| pane.record.orphan.as_ref().map(|orphan| orphan.maker.as_str()))
            .chain(
                self.closed
                    .iter()
                    .filter(|closed| closed.with_maker && !closed.reopening)
                    .filter_map(|closed| closed.pane.episodes.orphan.as_ref())
                    .map(|orphan| orphan.maker.as_str()),
            )
            .collect();
        self.linked_reopens_before_orphan.retain(|maker, _| makers.contains(maker.as_str()));
        makers
    }

    /// Watches a pane whose process has started, and announces it. It is in no tab yet.
    fn open(
        &mut self,
        mut record: proto::Pane,
        grid: Grid,
        started: pty::Started,
        program: &str,
        episodes: Option<crate::episodes::Saved>,
    ) -> Result<(), Reply> {
        let pty::Started { master, child, resume_token, pending_resume } = started;
        record.kind = Some(proto::pane::Kind::Terminal(proto::Terminal {}));
        let own = self.usable_own(&record).0;
        let (effective, withheld) = applying(
            &self.pushed_plugin_settings,
            &record,
            &own,
            self.detecting.manifests().as_deref(),
        );
        record.compaction = Some(thresholds::applied(&effective, withheld));
        let name = record.pane.clone();
        let cwd = PathBuf::from(&record.directory);
        let screen = match Screen::new(grid, &self.settled) {
            Ok(screen) => screen,
            Err(error) => {
                pty::abandon(child.id().cast_signed());
                let error = std::io::Error::other(error.to_string());
                return Err(Self::could_not_start(&name, program, &cwd, &error));
            }
        };
        self.next_serial += 1;
        let serial = self.next_serial;
        let watching = Watching {
            ended: &self.ended,
            reports: &self.reports,
            host: &self.host,
            detecting: &self.detecting,
            persister: &self.persister,
            held: false,
            detection: None,
            turns: Turns::default(),
            resume_policy: &self.resume_policy,
            program_resume: program_resume::Live::new(resume_token),
            pending_resume,
            osc_framing: muster_detect::OscFraming::default(),
        };
        let mut pane = Pane::start(
            record,
            serial,
            master,
            screen,
            grid,
            Some(Process::Child(child)),
            watching,
        )
        .map_err(|error| Self::could_not_start(&name, program, &cwd, &error))?;
        if let Some(saved) = episodes {
            pane.kept_after_maker_closed = saved.orphan.as_ref().is_some_and(|orphan| orphan.kept);
            if let Some(wait) = saved.wait.as_ref().filter(|wait| !wait.ran_out)
                && let Some(terminal) = pane.body.terminal_mut()
            {
                let facts = pane.record.facts.get_or_insert_with(proto::AgentFacts::default);
                facts.waiting = Some(wait.reason.clone());
                facts.waiting_until_exits = saved.wait_end.pid;
                facts.waiting_until_message_from.clone_from(&saved.wait_end.sender);
                terminal.turns.wait_carried = saved.wait_end.carried;
                terminal.turns.wait_process_started = saved.wait_end.process_started;
                terminal.turns.wait_on_screen = wait.source() == proto::pane_wait::Source::Screen;
                terminal.turns.wait_started_ms = Some(wait.since_ms);
            }
            pane.episodes = crate::episodes::Episodes::restore(saved, &mut pane.record);
        }
        sync_episodes(&mut pane, self.detecting.manifests().as_deref(), state_since::now_ms());
        log::info("daemon.pane.started", fields! { "pane" => name, "serial" => serial });
        self.emit(Payload::PaneOpened(proto::PaneOpened { pane: Some(pane.record.clone()) }));
        self.panes.push(pane);
        Ok(())
    }

    fn could_not_start(pane: &str, program: &str, cwd: &Path, error: &std::io::Error) -> Reply {
        log::warn(
            "daemon.pane.not_started",
            fields! {
                "pane" => pane,
                "program" => program,
                "cwd" => cwd.display(),
                "error" => error,
                "impact" => "no pane was made, and the create was refused",
                "check" => "that the directory exists and the shell is executable",
            },
        );
        Reply::refused(format!("could not start {program} in {}: {error}", cwd.display()))
    }

    /// Checks a placement against what is here. `moving` is the pane being placed, which a
    /// placement may not name as its own neighbour, and `maker` the pane it is a helper of.
    fn target(
        &self,
        placement: Option<proto::Placement>,
        moving: &str,
        maker: Option<&str>,
    ) -> Result<Target, Reply> {
        let Some(placement) = placement.and_then(|placement| placement.r#where) else {
            return Err(Reply::refused("the request does not say where the pane goes"));
        };
        match placement {
            proto::placement::Where::Beside(beside) => {
                let index = self.tab_of(&beside.pane).ok_or_else(|| {
                    Reply::not_there(format!("no pane {} on this daemon", beside.pane))
                })?;
                if beside.pane == moving {
                    return Err(Reply::refused("a pane cannot be placed beside itself"));
                }
                if let Some(floating) = beside.floating {
                    if beside.side != 0 || beside.ratio.is_some() {
                        return Err(Reply::refused(
                            "floating placement has no split side or ratio",
                        ));
                    }
                    if let Some(refused) = self.local_float_refusal(index) {
                        return Err(refused);
                    }
                    let bounds = tab_layout::bounds(floating).map_err(Reply::refused)?;
                    return Ok(Target::Over { pane: beside.pane, bounds });
                }
                if !self.tabs[index].layout.has_local_tile(&beside.pane) {
                    return Err(Reply::refused("split beside a tiled pane"));
                }
                let side = side(beside.side).ok_or_else(|| {
                    Reply::refused("the side is not one of left, right, up or down")
                })?;
                let ratio = beside.ratio.map_or(Ok(0.5), valid_ratio).map_err(Reply::refused)?;
                Ok(Target::Beside { pane: beside.pane, side, ratio })
            }
            proto::placement::Where::NewTab(new_tab) => {
                self.free_tab(&new_tab.tab)?;
                let floating =
                    new_tab.floating.map(tab_layout::bounds).transpose().map_err(Reply::refused)?;
                if new_tab.hidden && floating.is_some() {
                    return Err(Reply::refused("a new pane cannot be both floating and hidden"));
                }
                Ok(Target::NewTab {
                    name: new_tab.tab,
                    label: new_tab.label.unwrap_or_default(),
                    hidden: new_tab.hidden,
                    floating,
                })
            }
            proto::placement::Where::Helpers(helpers) => {
                let Some(maker) = maker else {
                    return Err(Reply::refused(
                        "a pane placed among a maker's helpers needs a maker; say which pane it \
                         is a helper of",
                    ));
                };
                self.free_tab(&helpers.tab)?;
                Ok(Target::Helpers {
                    maker: maker.to_string(),
                    name: helpers.tab,
                    label: helpers.label.unwrap_or_default(),
                })
            }
            proto::placement::Where::InTree(in_tree) => {
                let complete = in_tree.floating.is_some();
                let layout = Layout::from_record(in_tree.root.as_ref(), in_tree.floating)
                    .map_err(Reply::refused)?;
                self.check_layout(
                    &in_tree.tab,
                    &layout,
                    complete,
                    (in_tree.generation, in_tree.based_on, in_tree.based_on_local_float_revision),
                    Some(moving),
                )?;
                let new_part = self.tab_index(&in_tree.tab).is_none();
                let color = if new_part {
                    self.free_tab(&in_tree.tab)?;
                    in_tree.color.map(canonical_tab_color).transpose()?
                } else {
                    None
                };
                Ok(Target::InTree {
                    tab: in_tree.tab,
                    layout,
                    complete,
                    generation: in_tree.generation,
                    based_on: in_tree.based_on,
                    based_on_local_float_revision: in_tree.based_on_local_float_revision,
                    makes: new_part,
                    label: in_tree.label.unwrap_or_default(),
                    color,
                    hidden: in_tree.hidden,
                })
            }
        }
    }

    /// Refuses a tree a window wrote for `tab` that would lose or invent one of this daemon's
    /// panes, or was worked out from an older tree than this daemon holds (MIP-8, section 4).
    /// `joining` is a pane being placed by the same request, which the tree names as this
    /// daemon's although it is in no tab here yet, or in another one.
    ///
    /// The checks on panes are what keep a window's write from undoing this daemon's own
    /// changes: a pane that opened or closed here after the window read the tree makes the tree
    /// name one too few or one too many.
    fn check_layout(
        &self,
        tab: &str,
        layout: &Layout,
        complete: bool,
        (generation, based_on, based_on_local_float_revision): (u64, u64, u64),
        joining: Option<&str>,
    ) -> Result<(), Reply> {
        layout.validate_floating().map_err(Reply::refused)?;
        let mut seen = HashSet::new();
        if let Some(twice) = layout.members().into_iter().find(|leaf| !seen.insert(*leaf)) {
            return Err(Reply::refused(format!("the tree names {twice} twice")));
        }
        if generation <= based_on {
            return Err(Reply::refused(format!(
                "the tree's generation {generation} is not above the {based_on} it was worked \
                 out from"
            )));
        }
        if let Some(index) = self.tab_index(tab) {
            let held = &self.tabs[index];
            if !complete && !held.layout.floating.is_empty() {
                return Err(Reply::refused(
                    "a layout write must account for the tab's floating panes",
                ));
            }
            if complete && based_on_local_float_revision != held.local_float_revision {
                return Err(Reply::refused(format!(
                    "the floating panes in tab {tab} changed after this layout was read"
                )));
            }
            if complete
                && held.layout.float_edits.iter().any(|(pane, revision)| {
                    held.layout.holds(pane) && layout.float_edits.get(pane) != Some(revision)
                })
            {
                return Err(Reply::refused(
                    "the layout does not include the latest local floating edits",
                ));
            }
            if based_on < held.layout_generation {
                return Err(Reply::refused(format!(
                    "tab {tab} is at layout generation {}, newer than the {based_on} this tree \
                     was worked out from; merge again from the newer tree",
                    held.layout_generation
                )));
            }
            if let Some(left_out) =
                held.layout.local_members().into_iter().find(|pane| !layout.holds(pane))
            {
                return Err(Reply::refused(format!(
                    "the tree leaves out {left_out}, which this daemon holds in tab {tab}"
                )));
            }
        }
        for pane in layout.local_members() {
            if Some(pane) == joining {
                continue;
            }
            match self.tab_of(pane) {
                None => {
                    return Err(Reply::refused(format!(
                        "the tree names {pane} as this daemon's, and it holds no such pane"
                    )));
                }
                Some(index) if self.tabs[index].name != tab => {
                    return Err(Reply::refused(format!(
                        "the tree names {pane}, which this daemon holds in tab {}",
                        self.tabs[index].name
                    )));
                }
                Some(_) => {}
            }
        }
        for pane in layout.members() {
            if !layout.holds(pane) && self.tab_of(pane).is_some() {
                return Err(Reply::refused(format!(
                    "the layout names local pane {pane} as foreign"
                )));
            }
        }
        if let Some(joining) = joining
            && !layout.holds(joining)
        {
            return Err(Reply::refused(format!(
                "the tree does not name {joining}, the pane it is to place, as this daemon's"
            )));
        }
        if layout.local_members().is_empty() {
            return Err(Reply::refused("the tree names none of this daemon's panes"));
        }
        Ok(())
    }

    /// Refuses a name for a new tab that is not one, or is already here or being made.
    fn free_tab(&self, tab: &str) -> Result<(), Reply> {
        valid_name("tab", tab).map_err(Reply::refused)?;
        if self.tab_index(tab).is_some() || self.reserved.contains(tab) {
            return Err(Reply::refused(format!(
                "a tab {tab} is already on this daemon; place the pane beside one of its panes"
            )));
        }
        Ok(())
    }

    /// The tab a new helper of `maker` joins: the tab made for its helpers while it is hidden, or
    /// while Show Helpers has it on screen holding nothing but them. Else any hidden tab holding
    /// one of its helpers, as a tab made before tabs said whom they were made for does. Never a
    /// tab on screen that a person made, even of helpers alone.
    fn helpers_tab(&self, maker: &str) -> Option<usize> {
        let helps = |pane: &str| {
            self.pane_index(pane)
                .is_some_and(|index| self.panes[index].record.maker.as_deref() == Some(maker))
        };
        let made_for = |tab: &Tab| tab.helpers_of.as_deref() == Some(maker);
        self.tabs
            .iter()
            .position(|tab| made_for(tab) && tab.hidden)
            .or_else(|| {
                self.tabs.iter().position(|tab| {
                    made_for(tab) && tab.layout.local_members().into_iter().all(helps)
                })
            })
            .or_else(|| {
                self.tabs
                    .iter()
                    .position(|tab| tab.hidden && tab.layout.local_members().into_iter().any(helps))
            })
    }

    /// Puts a pane that is in no tab where `target` says, and announces the tab.
    fn place(&mut self, pane: &str, target: Target) {
        match target {
            Target::Beside { pane: beside, side, ratio } => {
                let index = self.tab_of(&beside).expect("a checked neighbour is in a tab");
                self.tabs[index]
                    .layout
                    .root
                    .as_mut()
                    .expect("a checked tile has a split tree")
                    .insert(&beside, pane, side, ratio);
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
            }
            Target::Over { pane: anchor, bounds } => {
                let index = self.tab_of(&anchor).expect("a checked anchor is in a tab");
                self.tabs[index].layout.float(pane, bounds, None);
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
            }
            Target::NewTab { name, label, hidden, floating } => {
                let mut layout = Layout::default();
                if let Some(bounds) = floating {
                    layout.float(pane, bounds, None);
                } else {
                    layout.tile(pane, None);
                }
                let tab = Tab {
                    name,
                    label,
                    color: None,
                    layout,
                    zoomed: None,
                    hidden,
                    helpers_of: None,
                    layout_generation: 0,
                    local_float_revision: 0,
                };
                let record = tab.record();
                self.tabs.push(tab);
                self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
            }
            Target::Helpers { maker, name, label } => {
                if let Some(index) = self.helpers_tab(&maker) {
                    self.tabs[index].layout.tile(pane, None);
                    let record = self.tabs[index].record();
                    self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                } else {
                    self.place(pane, Target::NewTab { name, label, hidden: true, floating: None });
                    self.tabs.last_mut().expect("a tab was just made").helpers_of = Some(maker);
                }
            }
            Target::Reopened { tab, fresh } => {
                self.place_reopened(pane, &tab, fresh);
            }
            Target::InTree { tab: name, layout, generation, label, color, hidden, .. } => {
                if let Some(index) = self.tab_index(&name) {
                    let tab = &mut self.tabs[index];
                    tab.layout = layout;
                    tab.layout_generation = generation;
                    if tab.zoomed.as_ref().is_some_and(|zoomed| !tab.layout.has_tile(zoomed)) {
                        tab.zoomed = None;
                    }
                    let record = tab.record();
                    self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                } else {
                    let tab = Tab {
                        name,
                        label,
                        color,
                        layout,
                        zoomed: None,
                        hidden,
                        helpers_of: None,
                        layout_generation: generation,
                        local_float_revision: 0,
                    };
                    let record = tab.record();
                    self.tabs.push(tab);
                    self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
                }
            }
        }
    }

    /// Takes a pane out of its tab's tree, closing the tab if that left none of this daemon's
    /// panes in it: a part holding only other machines' panes has nothing here to run, and their
    /// own machines keep the tab (MIP-8). Returns the tab's event, for the caller to emit when
    /// its own changes are done.
    fn lift(&mut self, pane: &str) -> Payload {
        let index = self.tab_of(pane).expect("every pane is in a tab");
        let tab = &mut self.tabs[index];
        tab.layout.remove(pane);
        if tab.zoomed.as_deref() == Some(pane) {
            tab.zoomed = None;
        }
        if !tab.layout.local_members().is_empty() {
            return Payload::TabChanged(proto::TabChanged { tab: Some(tab.record()) });
        }
        let closed = self.tabs.remove(index);
        Payload::TabClosed(proto::TabClosed { tab: closed.name })
    }

    /// A refusal for a report whose sender's nearest agent is not the pane's own: one running
    /// outside the process group the pane's agent was found in. And for any report that came
    /// through a harness's shared server, whatever pane it names, since the pane it names is the
    /// one whose session started the server ([`crate::attribution`]). None - take the report - for
    /// anything else, including a pane with no agent identified or no group known for it.
    pub(crate) fn foreign_report(
        &self,
        service: &Service,
        sender: &crate::attribution::Sender,
    ) -> Option<Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return None;
        };
        let sender = match sender {
            crate::attribution::Sender::Server(server) => {
                crate::attribution::refused_through_server(&report.pane, server);
                return Some(Reply::refused(server.refusal(crate::attribution::Asked::Report)));
            }
            crate::attribution::Sender::Agent(nearest) => nearest,
        };
        let own = self.nested_in(&report.pane, sender)?;
        crate::attribution::refused(&report.pane, own, sender);
        Some(Reply::refused(format!(
            "pane {} runs {own}, and this report came from another {} (pid {}), outside the \
             process group the pane's own agent runs in; it inherited the pane's environment, \
             and its reports are not the pane's",
            report.pane, sender.agent, sender.pid
        )))
    }

    /// Takes a report as from the pane's own agent when it names that agent or a harness the
    /// agent's manifest extends, whose hooks a variant runs, renaming it for the pane's agent; and
    /// refuses one naming any other agent, all of it, before any field is taken. A report naming
    /// no agent, and any report into a pane with no agent detected, are left as they are, for each
    /// field's own rule ([`Session::report`]). None when the report is to be taken.
    pub(crate) fn attribute_report(&self, service: &mut Service) -> Option<Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return None;
        };
        if report.harness.is_empty() {
            return None;
        }
        let pane = &self.panes[self.pane_index(&report.pane)?];
        let own = pane.record.harness.as_deref().filter(|own| !own.is_empty())?;
        if own == report.harness {
            return None;
        }
        let speaks = self.detecting.manifests().is_some_and(|manifests| {
            manifests.speaks_for(&muster_detect::Agent::new(own), &report.harness)
        });
        if speaks {
            report.harness = own.to_string();
            return None;
        }
        log::info(
            "daemon.report.other_agent",
            fields! { "pane" => report.pane, "runs" => own, "named" => report.harness },
        );
        Some(Reply::refused(format!(
            "pane {} runs {own}, and this report is from {}, which is neither that agent nor a \
             harness its manifest extends; none of it is taken. A harness's hooks still running \
             after it left send this, and are right to be ignored; a variant harness's hooks \
             report as it once its manifest says `extends = '{}'`",
            report.pane, report.harness, report.harness
        )))
    }

    /// The pane whose identified agent runs in `sender`'s process group: where a request that
    /// names no pane came from, when its sender is that agent or a process it started.
    pub(crate) fn pane_of_agent(&self, sender: &crate::attribution::Nearest) -> Option<String> {
        self.panes
            .iter()
            .filter(|pane| pane.record.harness.is_some())
            .find(|pane| {
                pane.body.terminal().and_then(|terminal| terminal.io.agent_group())
                    == Some(sender.group)
            })
            .map(|pane| pane.record.pane.clone())
    }

    /// The agent `pane` runs, when `sender` is another agent than it: one running outside the
    /// process group the pane's agent was found in, which the pane's environment passed on to.
    /// None for the pane's own agent, and for a pane that is not here, has no agent identified,
    /// or has no group known for it.
    pub(crate) fn nested_in(
        &self,
        pane: &str,
        sender: &crate::attribution::Nearest,
    ) -> Option<&str> {
        let pane = &self.panes[self.pane_index(pane)?];
        let own = pane.record.harness.as_deref()?;
        (pane.body.terminal()?.io.agent_group()? != sender.group).then_some(own)
    }

    /// Whether `report` comes from the agent it names, running in the process group of the
    /// pane's agent while that group is in the foreground: its harness's own hook, which alone may
    /// say where its transcript is or which prompt it took.
    pub(crate) fn is_from_its_harness(
        &self,
        report: &pane_request::Report,
        sender: Option<&crate::attribution::Sender>,
        delegated: Option<&crate::delegation::Authenticated>,
    ) -> bool {
        if let Some(auth) = delegated {
            let speaks = report.harness == auth.agent
                || self.detecting.manifests().is_some_and(|manifests| {
                    manifests.speaks_for(&muster_detect::Agent::new(&report.harness), &auth.agent)
                });
            return report.pane == auth.pane && speaks;
        }
        let Some(crate::attribution::Sender::Agent(sender)) = sender else { return false };
        let Some(index) = self.pane_index(&report.pane) else { return false };
        let pane = &self.panes[index];
        // The walk names the binary it found, which for a variant run by a wrapper is its base's.
        let sender_speaks = sender.agent == report.harness
            || self.detecting.manifests().is_some_and(|manifests| {
                manifests.speaks_for(&muster_detect::Agent::new(&report.harness), &sender.agent)
            });
        sender_speaks
            && pane.record.harness.as_deref() == Some(report.harness.as_str())
            && pane.body.terminal().is_some_and(|terminal| {
                terminal.io.agent_group() == Some(sender.group)
                    && terminal.io.foreground_group().and_then(|group| u32::try_from(group).ok())
                        == Some(sender.group)
            })
    }

    /// Returns the pane id of any live terminal pane whose root child process appears in
    /// `ancestors`, so process ancestry always takes precedence over `MUSTER_PANE_TOKEN`.
    pub(crate) fn pane_of_ancestors(&self, ancestors: &[u32]) -> Option<&str> {
        if ancestors.is_empty() {
            return None;
        }
        self.panes.iter().find_map(|pane| {
            let terminal = pane.body.terminal()?;
            let pid = terminal.process_pid()?;
            ancestors.contains(&pid).then_some(pane.record.pane.as_str())
        })
    }

    /// Authenticates a delegated attachment token against active panes and live client processes.
    pub(crate) fn authenticate_delegation(
        &mut self,
        token: &str,
    ) -> Result<crate::delegation::Authenticated, String> {
        let panes: HashSet<String> = self
            .panes
            .iter()
            .filter(|pane| pane.body.terminal().is_some())
            .map(|pane| pane.record.pane.clone())
            .collect();
        self.delegations.authenticate(token, |id| panes.contains(id), pty::process_started)
    }

    /// Re-checks whether a previously authenticated delegated attachment is still active.
    pub(crate) fn is_delegation_active(&mut self, auth: &crate::delegation::Authenticated) -> bool {
        let panes: HashSet<String> = self
            .panes
            .iter()
            .filter(|pane| pane.body.terminal().is_some())
            .map(|pane| pane.record.pane.clone())
            .collect();
        self.delegations.is_active(auth, |id| panes.contains(id), pty::process_started)
    }

    /// Positively attributes `sender` to `pane_name`'s live foreground agent, returning the
    /// canonical pane id, agent id, and bound terminal client `(pid, started)`.
    fn verify_foreground_agent(
        &self,
        pane_name: &str,
        sender: Option<&crate::attribution::Sender>,
    ) -> Result<(String, String, i32, u64), Reply> {
        let pane_id = self.resolve_pane_name(pane_name)?;
        let Some(sender) = sender else {
            return Err(Reply::refused(
                "cannot attribute this request to a pane's foreground agent; delegated \
                 attachments can only be managed by the pane's own agent process",
            ));
        };
        let nearest = match sender {
            crate::attribution::Sender::Server(server) => {
                return Err(Reply::refused(server.refusal(crate::attribution::Asked::Request)));
            }
            crate::attribution::Sender::Agent(nearest) => nearest,
        };
        let index = self.terminal_index(&pane_id)?;
        let pane = &self.panes[index];
        let Some(own_agent) = pane.record.harness.as_deref() else {
            return Err(Reply::refused(format!(
                "pane {pane_id} has no identified foreground agent to delegate for"
            )));
        };
        let terminal = pane.body.terminal().expect("terminal_index checked terminal");
        let fg_group = terminal.io.foreground_group().and_then(|group| u32::try_from(group).ok());
        // Require the exact foreground agent pid as well as its process group so a nested
        // same-harness agent sharing the foreground process group cannot mint or revoke.
        if own_agent != nearest.agent
            || terminal.io.agent_pid() != Some(nearest.pid)
            || terminal.io.agent_group() != Some(nearest.group)
            || fg_group != Some(nearest.group)
        {
            return Err(Reply::refused(format!(
                "pane {pane_id} runs {own_agent}, and this request came from {} (pid {}) rather \
                 than the pane's foreground agent process",
                nearest.agent, nearest.pid
            )));
        }
        let Ok(client_pid) = i32::try_from(nearest.pid) else {
            return Err(Reply::refused("foreground agent process id is out of range"));
        };
        let Some(client_process_start_stamp) = pty::process_started(client_pid) else {
            return Err(Reply::refused(format!(
                "foreground agent process {} is no longer running",
                nearest.pid
            )));
        };
        Ok((pane_id, own_agent.to_string(), client_pid, client_process_start_stamp))
    }

    /// Mints a delegated attachment token bound to the calling pane's foreground agent process,
    /// returning the reply alongside any grant IDs replaced or pruned so pending waits can be
    /// cancelled outside the session lock.
    pub(crate) fn mint_delegation(
        &mut self,
        request: &pane_request::Delegate,
        sender: Option<&crate::attribution::Sender>,
    ) -> (Reply, Vec<u64>) {
        if self.replacing != Replacing::No {
            return (Reply::refused(HANDING_OVER), Vec::new());
        }
        let (pane, agent, client_pid, client_process_start_stamp) =
            match self.verify_foreground_agent(&request.pane, sender) {
                Ok(verified) => verified,
                Err(refused) => return (refused, Vec::new()),
            };
        match self.delegations.mint(
            pane.clone(),
            agent,
            request.attachment.clone(),
            client_pid,
            client_process_start_stamp,
            pty::process_started,
        ) {
            Ok((token, revoked)) => (
                Reply {
                    outcome: Outcome::Done,
                    reason: String::new(),
                    detail: Some(Box::new(Detail::Delegated(proto::Delegated { token, pane }))),
                },
                revoked,
            ),
            Err(why) => (Reply::refused(why), Vec::new()),
        }
    }

    /// Revokes a delegated attachment, either by self-presenting a valid token or through
    /// positive attribution to the pane's foreground agent. Returns any revoked grant IDs so
    /// pending waits can be cancelled outside the session lock.
    pub(crate) fn revoke_delegation(
        &mut self,
        request: &pane_request::RevokeDelegation,
        sender: Option<&crate::attribution::Sender>,
        peer_ancestors: &[u32],
    ) -> (Reply, Vec<u64>) {
        if self.replacing != Replacing::No {
            return (Reply::refused(HANDING_OVER), Vec::new());
        }
        if let Some(token) = request.token.as_deref() {
            let panes: HashSet<String> = self
                .panes
                .iter()
                .filter(|pane| pane.body.terminal().is_some())
                .map(|pane| pane.record.pane.clone())
                .collect();
            if let Some(actual_pane) = self.pane_of_ancestors(peer_ancestors).map(str::to_string) {
                match self.delegations.authenticate(
                    token,
                    |id| panes.contains(id),
                    pty::process_started,
                ) {
                    Ok(auth) if auth.pane != actual_pane => {
                        return (
                            Reply::refused(format!(
                                "this process is running inside pane {actual_pane}, so a \
                                 MUSTER_PANE_TOKEN for another pane is not accepted; process \
                                 ancestry identifies the pane"
                            )),
                            Vec::new(),
                        );
                    }
                    Err(why) => return (Reply::refused(why), Vec::new()),
                    Ok(_) => {}
                }
            }
            let (result, revoked) = self.delegations.revoke_by_token(
                token,
                |id| panes.contains(id),
                pty::process_started,
            );
            let reply = match result {
                Ok(_) => Reply::done(),
                Err(why) => Reply::refused(why),
            };
            return (reply, revoked);
        }
        let (pane, _, _, _) = match self.verify_foreground_agent(&request.pane, sender) {
            Ok(verified) => verified,
            Err(refused) => return (refused, Vec::new()),
        };
        match self.delegations.revoke_for_pane(
            &pane,
            &request.attachment,
            request.all,
            pty::process_started,
        ) {
            Ok((0, revoked)) => (Reply::already(), revoked),
            Ok((_, revoked)) => (Reply::done(), revoked),
            Err(why) => (Reply::refused(why), Vec::new()),
        }
    }

    /// Facts the agent in a pane states about itself, which the plugins hear as one change.
    fn report(&mut self, report: pane_request::Report) -> Reply {
        self.plugins.hold();
        let reply = self.take_report(report);
        self.plugins.release();
        reply
    }

    #[expect(clippy::too_many_lines, reason = "one report, applied in the order its parts need")]
    fn take_report(&mut self, mut report: pane_request::Report) -> Reply {
        let index = match self.terminal_index(&report.pane) {
            Ok(index) => index,
            Err(refused) => return refused,
        };
        let own_state = match own_state(&mut report) {
            Ok(state) => state,
            Err(refused) => return refused,
        };
        if let Some(refused) = gone_process(&report).or_else(|| unattributed_prompt(&report)) {
            return refused;
        }
        let agent = std::mem::take(&mut report.harness);
        let mut session_name = report.session_name.take();
        if session_name.is_some() && agent.is_empty() {
            return Reply::refused("a session's name needs the name of the agent reporting it");
        }
        // Left out rather than refused: a statusline sends the context, model and cost beside it,
        // and a refusal would drop them all, every time it runs.
        if let Some(why) = session_name.as_deref().and_then(|name| facts::session_name(name).err())
        {
            log::debug(
                "daemon.report.session_name_ignored",
                fields! { "pane" => report.pane, "why" => why },
            );
            session_name = None;
        }
        let session_id = report.session.take();
        let transcript = report.session_transcript.take();
        if session_id.is_some() && agent.is_empty() {
            return Reply::refused("a session's id needs the name of the agent reporting it");
        }
        if let Some(why) = session_id.as_deref().and_then(|id| facts::session_id(id).err()) {
            return Reply::refused(why);
        }
        let change = ContextReport::taken_from(&mut report);
        let names_a_change = change.kind != proto::ContextChangeKind::None;
        if (report.compacting || names_a_change) && agent.is_empty() {
            return Reply::refused("a compaction or a change of context needs its agent's name");
        }
        let compacting_fact =
            report.facts.get("compacting").map(|fact| !matches!(fact.as_str(), "" | "false" | "0"));
        let harness_compacts = (report.compacting || compacting_fact == Some(true))
            && self.harness_compacting(index, &agent);
        let ended_compaction = !harness_compacts
            && compacting_fact == Some(false)
            && std::mem::take(&mut self.panes[index].record.compacting_itself);
        let session_before = self.session_held(index);
        let cleared = report.clear;
        let new_session =
            self.context_session(index, &agent, cleared, report.context_session.take());
        let context_used = report.context_used;
        let measured = Measured {
            used: context_used.is_some(),
            tokens: matches!(
                report.context_tokens_update,
                Some(pane_request::report::ContextTokensUpdate::ContextTokens(_))
            ),
        };
        let prompt_reported = self.prompt_reported(index, &agent, &mut report);
        let from_adapter = own_state.is_some()
            || prompt_reported
            || session_id.is_some()
            || cleared
            || names_a_change
            || report.subagent() != proto::SubagentChange::None;
        let kept = keeps_wait(&self.panes[index], own_state.is_some(), &report);
        if kept != Kept::No {
            report.waiting = None;
        }
        {
            let pane = &self.panes[index];
            pane.body
                .terminal()
                .expect("report checked terminal")
                .drop_answered_wait(&pane.record.pane, &mut report);
        }
        let says_waiting = report.waiting.as_deref().is_some_and(|waiting| !waiting.is_empty());
        let speaks_of_waiting = report.waiting.is_some();
        let record = &mut self.panes[index].record;
        let before_shown = record.shown_state();
        let mut current = record.facts.clone();
        reset_stale_context(current.as_mut(), new_session, change.kind);
        let facts = match facts::apply(current.as_ref(), report) {
            Ok(facts) => facts,
            Err(why) => return Reply::refused(why),
        };
        let facts_changed = record.facts != facts;
        let heard = from_adapter && adapter_heard(record, &agent);
        if facts_changed {
            take_facts(record, facts, &agent);
            state_since::date_idle(before_shown, record, state_since::now_ms());
        }
        let pane = &mut self.panes[index];
        heard_of_waiting(pane, says_waiting, speaks_of_waiting, kept);
        if says_waiting {
            pane.record.wait = None;
        }
        if facts_changed || heard || says_waiting || harness_compacts || ended_compaction {
            let record = live_record(&self.panes[index]);
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        self.adapter_resume_precedence(index, &agent, from_adapter);
        let renamed = self.session_named(index, cleared, &agent, session_name.as_deref());
        // Before any recheck of what is queued, which would otherwise see one clear as two changes of context:
        // the new generation, and then the new session.
        if cleared && let Some(terminal) = self.panes[index].body.terminal_mut() {
            terminal.compaction.session_began();
        }
        let (identified, context_changed) =
            self.session_and_context(index, &agent, session_id, transcript, change);
        if self.started_over(
            index,
            &agent,
            cleared || new_session || context_changed,
            session_before.as_deref(),
        ) {
            self.context_started_over(index, measured);
        }
        self.refresh_compaction(index);
        self.pending_changed(index);
        // Detection decides what the state comes to, and publishes it as any other change.
        if let Some(state) = own_state {
            self.agent_reported_state(index, agent, state);
            return Reply::done();
        }
        let session_changed =
            renamed || identified || harness_compacts || ended_compaction || prompt_reported;
        // Said again, a wait outlasts one more turn, which is a change even in the same words.
        if facts_changed || heard || says_waiting || session_changed {
            Reply::done()
        } else {
            Reply::already()
        }
    }

    /// Takes what `report` says of a prompt of the agent in pane `index`, for the doorbell to
    /// match with a wake it typed there, when `agent` is that pane's agent: a prompt submitted,
    /// with its id, and the id of one accepted. A harness that has reported an accepted prompt is
    /// one a wake may carry a message's text to. False when it took nothing.
    fn prompt_reported(
        &mut self,
        index: usize,
        agent: &str,
        report: &mut pane_request::Report,
    ) -> bool {
        let submitted = report.submitted_prompt.take().zip(report.submitted_prompt_id.take());
        let accepted = report.accepted_prompt_id.take();
        let pane = &mut self.panes[index];
        if pane.record.harness.as_deref() != Some(agent)
            || (submitted.is_none() && accepted.is_none())
        {
            return false;
        }
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        if accepted.is_some() {
            terminal.confirms_prompts = true;
        }
        let pane = pane.record.pane.clone();
        let reports = submitted
            .map(|(prompt, id)| PromptReport::Submitted { pane: pane.clone(), id, prompt })
            .into_iter()
            .chain(accepted.map(|id| PromptReport::Accepted { pane, id }));
        for report in reports {
            // Taken on the doorbell's next look; bounded in case that thread never runs.
            if self.prompt_reports.len() >= PROMPT_REPORTS_KEPT {
                self.prompt_reports.remove(0);
            }
            self.prompt_reports.push(report);
        }
        true
    }

    fn adapter_resume_precedence(&self, index: usize, agent: &str, from_adapter: bool) {
        if from_adapter
            && harness_has_resume(self.detecting.manifests().as_deref(), Some(agent))
            && let Some(terminal) = self.panes[index].body.terminal()
        {
            terminal.io.harness_resume(true);
        }
    }
    /// What the agent in pane `index` reported of its own state: its turns end when it says idle,
    /// and what it was given in the turn goes with them.
    fn agent_reported_state(&mut self, index: usize, agent: String, state: muster_detect::State) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let io = Arc::clone(&terminal.io);
        if pane.record.harness.as_deref() == Some(agent.as_str()) {
            terminal.turns.reports_turns = true;
            if state == muster_detect::State::Idle {
                terminal.heard_from.clear();
            }
            let before_shown = pane.record.shown_state();
            if state == muster_detect::State::Idle
                && settle_wait(&mut pane.record, &mut terminal.turns, "reported turn end")
            {
                // The turn that ended the wait has finished. Detection marks a finish when it
                // sees the agent stop, and a pane it already reads idle shows it no stop.
                if pane.record.agent_state() == proto::AgentState::Idle {
                    pane.record.finished_unseen = true;
                }
                state_since::date_idle(before_shown, &mut pane.record, state_since::now_ms());
                let record = live_record(pane);
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
        }
        io.report_state(agent, state);
    }

    /// Notes that the agent's harness began compacting its context by itself, when `agent` is the
    /// one detection finds in the pane, and says whether it did.
    fn harness_compacting(&mut self, index: usize, agent: &str) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal() else { return false };
        let ours = pane.record.harness.as_deref() == Some(agent);
        if ours {
            terminal.io.compacting_by_itself(std::time::Instant::now());
            pane.record.compacting_itself = true;
        }
        ours
    }

    fn session_held(&self, index: usize) -> Option<String> {
        self.panes[index].body.terminal().and_then(|terminal| terminal.session_id.clone())
    }

    /// Whether a report from `agent` started the context of pane `index`'s agent over: it cleared
    /// it, named another of its sessions or said it changed (`forgot`), or replaced the session
    /// it held. An agent's first session is the context it arrived with, which detection
    /// numbered.
    fn started_over(
        &self,
        index: usize,
        agent: &str,
        forgot: bool,
        session_before: Option<&str>,
    ) -> bool {
        if self.panes[index].record.harness.as_deref() != Some(agent) {
            return false;
        }
        forgot
            || (session_before.is_some() && self.session_held(index).as_deref() != session_before)
    }

    /// Starts pane `index`'s next context generation ([`new_context`]) and publishes it.
    fn context_started_over(&mut self, index: usize, measured: Measured) {
        let pane = &mut self.panes[index];
        new_context(&mut pane.record, measured);
        let record = live_record(pane);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        // A line queued for the context that ended is not typed into the next.
        self.pending_changed(index);
    }

    /// Keeps the session id a report says and the change it says the context went through, and
    /// says whether either moved, and whether the context changed. The change comes second because a session starting is judged
    /// against the session the pane held before this report.
    fn session_and_context(
        &mut self,
        index: usize,
        agent: &str,
        session_id: Option<String>,
        transcript: Option<proto::SessionTranscript>,
        change: ContextReport,
    ) -> (bool, bool) {
        let before =
            self.panes[index].body.terminal().and_then(|terminal| terminal.session_id.clone());
        let pane = &self.panes[index].record;
        let current_agent = pane.harness.as_deref() == Some(agent);
        let cleared = current_agent
            && change.kind == proto::ContextChangeKind::Cleared
            && (change.id.is_none()
                || change.id.as_ref()
                    != pane.context_change.as_ref().and_then(|held| held.id.as_ref()));
        let transcript = transcript.filter(|_| current_agent).and_then(|said| {
            facts::session_transcript(said, session_id.as_deref(), &pane.directory)
        });
        let identified = self.session_identified(index, agent, session_id);
        let held = &mut self.panes[index].record.session_transcript;
        let transcript_changed = if let Some(transcript) = transcript {
            replaced(held, Some(transcript))
        } else if identified == Some(true) || cleared {
            held.take().is_some()
        } else {
            false
        };
        if identified.is_some() || transcript_changed {
            self.session_described(index, transcript_changed);
        }
        let context_changed = self.context_changed(index, agent, change, before.as_deref());
        (context_changed || identified == Some(true) || transcript_changed, context_changed)
    }

    /// Dates the change a report says its agent's context went through and publishes it, when
    /// `agent` is the one detection finds in the pane, saying whether it did. On the record rather
    /// than among the facts, since `report --clear` forgets those and a harness may send that
    /// report and this one at once. `session_before` is the session the pane's agent held before
    /// this report, which a session's start is judged by: an agent leaving the pane forgets its
    /// session, so a held one that was replaced means the same agent went on running.
    fn context_changed(
        &mut self,
        index: usize,
        agent: &str,
        change: ContextReport,
        session_before: Option<&str>,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        let held = pane.record.context_change.as_ref().and_then(|held| held.id.as_deref());
        let repeated = change.id.is_some() && change.id.as_deref() == held;
        if pane.record.harness.as_deref() != Some(agent) || repeated {
            return false;
        }
        let kind = match change.kind {
            proto::ContextChangeKind::None => return false,
            proto::ContextChangeKind::SessionStarted => {
                let replaced =
                    session_before.is_some() && session_before != terminal.session_id.as_deref();
                if !replaced {
                    return false;
                }
                proto::ContextChangeKind::Cleared
            }
            said => said,
        };
        let id = change.id;
        let mut change = proto::ContextChange { at_ms: state_since::now_ms(), id, kind: 0 };
        change.set_kind(kind);
        pane.record.context_change = Some(change);
        log::info(
            "session.context.changed",
            fields! { "pane" => pane.record.pane, "agent" => agent, "kind" => kind.as_str_name() },
        );
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Notes the session a report says its context belongs to, saying whether that is another
    /// session than the last report named: a new one after `/clear`, or another resumed. Its
    /// compaction starts over then, as after a clear. Counts while its agent is the pane's or
    /// before detection has found one, as a session's id does. A clear forgets it first.
    fn context_session(
        &mut self,
        index: usize,
        agent: &str,
        cleared: bool,
        said: Option<String>,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        if cleared {
            terminal.context_session = None;
        }
        let Some(said) = said.filter(|said| !said.is_empty()) else { return false };
        if pane.record.harness.as_deref().is_some_and(|found| !agent.is_empty() && found != agent) {
            return false;
        }
        let before = terminal.context_session.replace(said);
        let switched =
            before.is_some_and(|before| Some(&before) != terminal.context_session.as_ref());
        if switched {
            log::debug(
                "daemon.report.context_session_changed",
                fields! { "pane" => pane.record.pane },
            );
            terminal.compaction.session_began();
        }
        switched
    }

    /// Every wait an agent here declared and holds, for the watch that ends one whose process
    /// exits or that runs out (`messages/waits.rs`). Not one its screen shows, which detection
    /// limits. A wait runs out when it was carried through a turn Muster typed, or when nothing
    /// is known to wake its agent: its manifest does not say that the agent's own jobs do. While
    /// the manifests have not loaded, or no agent is found, that is not known either way.
    pub(crate) fn declared_waits(&self) -> Vec<Declared> {
        let manifests = self.detecting.manifests();
        let woken = |agent: Option<&str>| {
            let known = manifests.as_ref().zip(agent);
            known.is_none_or(|(manifests, agent)| {
                manifests.wakes_when_jobs_end(&muster_detect::Agent::new(agent))
            })
        };
        self.panes
            .iter()
            .filter_map(|pane| {
                let terminal = pane.body.terminal()?;
                if !terminal.holds_declared_wait(&pane.record) {
                    return None;
                }
                let waiting = pane.record.facts.as_ref()?.waiting.clone()?;
                Some((pane, terminal, waiting))
            })
            .map(|(pane, terminal, waiting)| Declared {
                pane: pane.record.pane.clone(),
                waiting,
                serial: terminal.turns.wait_serial,
                until_exits: pane.record.facts.as_ref().and_then(|facts| facts.waiting_until_exits),
                process_started: terminal.turns.wait_process_started,
                until_message_from: pane
                    .record
                    .facts
                    .as_ref()
                    .and_then(|facts| facts.waiting_until_message_from.clone()),
                limited: terminal.turns.wait_carried || !woken(pane.record.harness.as_deref()),
            })
            .collect()
    }

    /// Whether `pane`'s agent still holds the wait it declared numbered `serial`.
    pub(crate) fn holds_wait(&self, pane: &str, serial: u64) -> bool {
        self.pane_index(pane).is_some_and(|index| {
            let pane = &self.panes[index];
            pane.body.terminal().is_some_and(|terminal| {
                terminal.holds_declared_wait(&pane.record) && terminal.turns.wait_serial == serial
            })
        })
    }

    /// Notes that `pane`'s agent has been given messages from the panes `authors` (`TerminalPane::heard_from`).
    pub(crate) fn heard_from(&mut self, pane: &str, authors: Vec<String>) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.heard_from.extend(authors);
        }
    }

    pub(crate) fn turn_and_posts(&self, pane: &str) -> Option<(u64, u64)> {
        self.pane_index(pane).map(|index| self.panes[index].episodes.turn_and_posts())
    }

    pub(crate) fn woken_for(
        &mut self,
        pane: &str,
        before: (u64, u64),
        posts: Vec<crate::episodes::Post>,
    ) {
        if posts.is_empty() {
            return;
        }
        let Some(index) = self.pane_index(pane) else { return };
        let held = &mut self.panes[index];
        match held.episodes.woken_for(&mut held.record, before, posts) {
            crate::episodes::WakeResult::BeganWork => {
                let record = held.record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
            crate::episodes::WakeResult::CountedPosts => self.persister.changed(),
            crate::episodes::WakeResult::Unchanged => {}
        }
    }

    pub(crate) fn reported_work(&mut self, pane: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let held = &mut self.panes[index];
        let Some(terminal) = held.body.terminal() else { return };
        let turn_serial = terminal.io.turn_serial();
        if held.episodes.reported_work(&mut held.record, turn_serial) {
            let record = held.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Forgets that `pane`'s agent was given messages from the panes `others`, because it has
    /// since posted to them (`TerminalPane::heard_from`).
    pub(crate) fn forget_heard_from(&mut self, pane: &str, others: &[String]) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.heard_from.retain(|heard| !others.contains(heard));
        }
    }

    /// Ends each wait an agent here declared on a message from `sender`, a pane that has just
    /// closed: no message is coming. The agent is not woken for it. It may long since have
    /// reported and gone idle, and a wake would start a turn for nothing. One whose sender died
    /// before answering reads idle in the window instead.
    fn end_waits_on_closed(&mut self, sender: &str) {
        let held: Vec<(String, u64)> = self
            .declared_waits()
            .into_iter()
            .filter(|wait| wait.until_message_from.as_deref() == Some(sender))
            .map(|wait| (wait.pane, wait.serial))
            .collect();
        for (pane, serial) in held {
            if self.wait_over(&pane, serial, Over::SenderClosed) {
                log::info(
                    "daemon.wait.over",
                    fields! { "pane" => pane, "by" => Over::SenderClosed.as_str(), "sender" => sender },
                );
            }
        }
    }

    /// Ends the wait `pane`'s agent declared, if it still holds the one numbered `serial`, and
    /// says whether it did. A wait that ran out leaves the turn it held back finished, as a wait
    /// the screen showed does.
    pub(crate) fn wait_over(&mut self, pane: &str, serial: u64, over: Over) -> bool {
        if !self.holds_wait(pane, serial) {
            return false;
        }
        let Some(index) = self.pane_index(pane) else { return false };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        terminal.turns.wait_carried = false;
        if over == Over::RanOut
            && let Some(wait) = &mut pane.record.wait
        {
            wait.ran_out = true;
        }
        let before_shown = pane.record.shown_state();
        forget_wait(&mut pane.record, over.as_str());
        if over == Over::RanOut && pane.record.agent_state() == proto::AgentState::Idle {
            pane.record.finished_unseen = true;
        }
        state_since::date_idle(before_shown, &mut pane.record, state_since::now_ms());
        let record = live_record(pane);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Publishes the pane's record when its session or how it resumes has moved on it.
    fn session_described(&mut self, index: usize, transcript_changed: bool) {
        let pane = &mut self.panes[index];
        if pane.body.terminal().is_some_and(|terminal| terminal.describe_session(&mut pane.record))
            || transcript_changed
        {
            let record = self.panes[index].record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Keeps the session id a report says, while its agent is the pane's or before detection has
    /// found one, as a session's name counts; true when it changed. Not forgotten by `--clear`,
    /// which a harness sends as a session starts, perhaps after the new session's id.
    fn session_identified(
        &mut self,
        index: usize,
        agent: &str,
        said: Option<String>,
    ) -> Option<bool> {
        let pane = &mut self.panes[index];
        let terminal = pane.body.terminal_mut()?;
        let said = said?;
        if pane.record.harness.as_deref().is_some_and(|found| found != agent) {
            return None;
        }
        let id = Some(said).filter(|id| !id.is_empty());
        // An empty id asks for the session to be forgotten, and the one a pane shows for a
        // restarted agent is held apart from `session_id`.
        let shown_for_restart = |left: &mut crate::pane::ResumeLeft| {
            id.is_none() && left.restarted && left.resume.agent == agent
        };
        let forgotten = terminal.resume_left.take_if(shown_for_restart);
        if let Some(left) = &forgotten {
            resume_dropped(&pane.record.pane, &left.resume, RESUME_FORGOTTEN);
        }
        let changed = terminal.session_id != id || forgotten.is_some();
        // The same session again is worth another try at its resume when the last one could not
        // be built: the job was between processes, or its arguments would not read.
        if !changed && (id.is_none() || terminal.resume.is_some()) {
            return None;
        }
        if changed {
            log::debug(
                "session.id.reported",
                fields! { "pane" => pane.record.pane, "agent" => agent, "known" => id.is_some() },
            );
            terminal.session_id.clone_from(&id);
            // Whether or not a resume can be built for the session reported: the one kept is
            // another session's.
            if let Some(left) =
                terminal.resume_left.take_if(|left| Some(&left.resume.session) != id.as_ref())
            {
                resume_dropped(&pane.record.pane, &left.resume, RESUME_SESSION_CHANGED);
                self.persister.changed();
            }
        }
        let resume = id.as_deref().and_then(|session| self.resume_of(index, agent, session));
        if let Some(session) = id.as_deref().filter(|_| resume.is_none()) {
            self.resume_missed(index, agent, session);
        }
        if resume.is_some() || changed {
            self.resume_changed(index, resume);
        }
        Some(changed)
    }

    /// Says once per session that its resume could not be built, which otherwise leaves a pane
    /// that will come back after a restart as a shell with nothing to say why.
    fn resume_missed(&mut self, index: usize, agent: &str, session: &str) {
        // A harness whose manifest says no way to resume has nothing to have missed.
        let resumable = self.detecting.manifests().is_some_and(|manifests| {
            manifests
                .session_resume(&muster_detect::Agent::new(agent), session, &[], None)
                .is_some()
        });
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if !resumable || terminal.resume_missed.as_deref() == Some(session) {
            return;
        }
        terminal.resume_missed = Some(session.to_string());
        log::warn(
            "session.resume.unbuilt",
            fields! {
                "pane" => pane.record.pane,
                "agent" => agent,
                "impact" => "after a daemon restart this pane comes back as a shell, not running \
                             its agent's session; tried again at the agent's next report",
                "check" => "whether the agent's manifest says how to resume, and whether its \
                            process was in the pane's foreground with readable arguments when \
                            it reported",
            },
        );
    }

    /// The command that starts the session `session` of the pane's agent again after a restart:
    /// its manifest's resume, or the one a wrapper named in the agent's `MUSTER_RESUME`, with
    /// the arguments the agent process is running with now, read off the pane's foreground job.
    /// Read now because a session is reported from inside the agent, so it is running; after a
    /// restart there is nothing left to read. None when the manifest does not say how, or the
    /// agent's process will not say what it was started with.
    fn resume_of(&self, index: usize, agent: &str, session: &str) -> Option<persist::Resume> {
        use muster_detect::Processes as _;
        let manifests = self.detecting.manifests()?;
        let terminal = self.panes[index].body.terminal()?;
        let io = &terminal.io;
        let group = u32::try_from(io.foreground_group()?).ok()?;
        let shell = io.shell().and_then(|shell| u32::try_from(shell).ok()).unwrap_or(group);
        let job = muster_detect::System.job(shell, group)?;
        let (found, arguments) = muster_detect::agent_arguments(&job, &manifests)?;
        // A wrapper that names a variant in MUSTER_AGENT runs its base's binary, which is what the
        // job shows; the variant's manifest, with the base's [session] laid under it, resumes it.
        let agent_in_pane = muster_detect::Agent::new(agent);
        if !manifests.speaks_for(&agent_in_pane, found.id()) {
            return None;
        }
        let named = muster_detect::agent_process(&job, &manifests)
            .and_then(|(_, process)| muster_detect::System.resume_hint(process.pid));
        let mut resume =
            manifests.session_resume(&agent_in_pane, session, &arguments, named.as_deref())?;
        if let Some(why) = &resume.ignored {
            log::warn(
                "session.resume.named_unusable",
                fields! {
                    "pane" => self.panes[index].record.pane,
                    "agent" => agent,
                    "why" => why,
                    "impact" => "after a daemon restart this pane resumes its session through \
                                 the agent's manifest rather than the command its wrapper \
                                 named, so whatever the wrapper sets up is not set up again",
                    "check" => "the MUSTER_RESUME the wrapper exports: one program and its \
                                arguments, separated by spaces, with {session} as a word of \
                                its own",
                },
            );
        }
        // The agent's own executable where it was started from a path, so an agent an alias runs
        // from outside `PATH` is the one resumed, rather than whichever the name finds there.
        if let Some(program) = muster_detect::agent_program(&job, &manifests)
            && let Some(first) = resume.command.first_mut()
            && Path::new(&program).file_name() == Some(std::ffi::OsStr::new(first.as_str()))
        {
            *first = program;
        }
        Some(persist::Resume {
            agent: agent.to_string(),
            session: session.to_string(),
            command: resume.command,
            uncarried: resume.uncarried,
            env: terminal.restart_env.clone(),
            files: resume.files,
        })
    }

    /// A restart ended the agent that ran `session` in `pane` and then could not type its
    /// resume, so no agent is coming back in the session. The pane stops showing it now, and an
    /// agent that starts there is not taken for a resumed one.
    ///
    /// Detection can go on naming the ended agent for some time, when the shell started another
    /// job as it ended, so this does not wait to be told the agent left. The state file keeps
    /// the resume for its wait, as for any agent that left. A session reported since by another
    /// agent is not this one's and stays.
    pub(crate) fn restart_untyped(&mut self, pane: &str, session: &str) {
        let Some(index) = self.pane_index(pane) else { return };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        terminal.io.discards().set_ended_by_restart(false);
        if let Some(resume) = terminal.resume.take_if(|resume| resume.session == session) {
            let kept = resume_kept_after_agent_left();
            log::info(
                "session.resume.kept",
                fields! {
                    "pane" => pane.record.pane,
                    "agent" => resume.agent,
                    "session" => resume.session,
                    "for_ms" => kept.as_millis(),
                    "why" => "a restart ended its agent and could not type its resume; a daemon \
                              that dies before the time is up brings the pane back in this session",
                },
            );
            let until = std::time::Instant::now() + kept;
            terminal.resume_left =
                Some(crate::pane::ResumeLeft { resume, until, restarted: false });
        } else if let Some(left) = &mut terminal.resume_left {
            left.restarted = false;
        }
        if terminal.session_id.as_deref() == Some(session) {
            terminal.session_id = None;
        }
        if terminal.describe_session(&mut pane.record) {
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        // The persister learns when the wait ends as it copies the session.
        self.persister.changed();
    }

    /// The agent in `pane` was restarted with `env`: it runs with those variables now, so each
    /// resume built for it sets them again.
    pub(crate) fn restarted_with(&mut self, pane: &str, env: persist::Environment) {
        let Some(index) = self.pane_index(pane) else { return };
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        // The resume is the agent's again once it has started, and until then is the one kept
        // for it.
        let kept = terminal.resume_left.as_mut().filter(|left| left.restarted);
        if let Some(resume) = terminal.resume.as_mut().or(kept.map(|left| &mut left.resume)) {
            resume.env.clone_from(&env);
            self.persister.changed();
        }
        terminal.restart_env = env;
    }

    /// Says on each pane's record why the wake waiting for its agent is held, by pane.
    pub(crate) fn wakes_held(&mut self, held: &HashMap<String, String>) {
        for index in 0..self.panes.len() {
            let pane = &mut self.panes[index];
            if pane.body.terminal().is_none() {
                continue;
            }
            let said = held.get(&pane.record.pane).cloned();
            if pane.record.wake_held != said {
                pane.record.wake_held = said;
                let record = pane.record.clone();
                self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            }
        }
    }

    /// Keeps what starts the pane's agent session again, saving it when it changed.
    fn resume_changed(&mut self, index: usize, resume: Option<persist::Resume>) {
        let pane = &mut self.panes[index];
        if let Some(terminal) = pane.body.terminal_mut()
            && terminal.resume != resume
        {
            let session = resume.as_ref().map(|resume| resume.session.as_str());
            if let Some(old) = terminal.resume.as_ref().filter(|old| Some(&*old.session) != session)
            {
                resume_dropped(&pane.record.pane, old, RESUME_SESSION_CHANGED);
            }
            // The session kept for a restarted agent, reported before detection found it.
            if resume.is_some() {
                terminal.resume_left = None;
            }
            terminal.resume = resume;
            self.persister.changed();
        }
    }

    /// What a report says of the session's name, kept in step with the pane's
    /// ([`crate::session_name`]); true when the pane took the session's name, or a name is now to
    /// be typed into the session that was not before - both are what the doorbell is told of. A name counts while
    /// its agent is the pane's, or before detection has found one: a statusline can report before
    /// the first probe lands.
    fn session_named(
        &mut self,
        index: usize,
        cleared: bool,
        agent: &str,
        said: Option<&str>,
    ) -> bool {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return false };
        let label = pane.record.name.clone();
        let wanted = terminal.session_name.wanted().map(str::to_string);
        if cleared {
            terminal.session_name.cleared(&pane.record.pane, label.as_deref());
        }
        let ours = pane.record.harness.as_deref().is_none_or(|found| found == agent);
        let taken = said.filter(|_| ours).and_then(|said| {
            terminal.session_name.heard(&pane.record.pane, said, label.as_deref())
        });
        let Some(taken) = taken else {
            return terminal.session_name.wanted() != wanted.as_deref();
        };
        let changed = terminal.session_name.wanted() != wanted.as_deref();
        let name = pane.record.pane.clone();
        if let Some(holder) =
            given_name(Some(&taken)).and_then(|taken| self.callsign_holder(taken, &name))
        {
            log::info(
                "session.name.held",
                fields! {
                    "pane" => name,
                    "agent" => agent,
                    "holder" => holder,
                    "impact" => "the pane keeps its name, since its agent's session is called \
                                 what another pane here has as its callsign",
                },
            );
            return changed;
        }
        let pane = &mut self.panes[index];
        log::info("session.name.taken", fields! { "pane" => pane.record.pane, "agent" => agent });
        relabel(&mut pane.record, Some(taken), LabelFrom::Session);
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        true
    }

    /// Clears the finish nobody had seen on each named pane there is. A pane named that is not
    /// there, as one a window showed can close while it asks, is said in the answer and does not
    /// stop the others being seen; only a request naming no pane there is refused.
    fn seen(&mut self, panes: &[String]) -> Reply {
        let missing: Vec<&str> = panes
            .iter()
            .filter(|pane| self.pane_index(pane).is_none())
            .map(String::as_str)
            .collect();
        if !panes.is_empty() && missing.len() == panes.len() {
            return Reply::not_there(format!("no pane {} on this daemon", missing.join(", ")));
        }
        let mut cleared = Vec::new();
        let now_ms = state_since::now_ms();
        for pane in &mut self.panes {
            if pane.record.finished_unseen && panes.contains(&pane.record.pane) {
                let before_shown = pane.record.shown_state();
                pane.record.finished_unseen = false;
                state_since::date_idle(before_shown, &mut pane.record, now_ms);
                cleared.push(live_record(pane));
            }
        }
        let mut reply = if cleared.is_empty() { Reply::already() } else { Reply::done() };
        if !missing.is_empty() {
            reply.reason = format!("no pane {} on this daemon", missing.join(", "));
        }
        for record in cleared {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        reply
    }

    /// Marks a pane unread: its idle agent reads as finished and unseen, as one that finished
    /// out of sight does, until somebody sees it again.
    fn unseen(&mut self, pane: &str) -> Reply {
        let Some(index) = self.pane_index(pane) else {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        };
        let record = &mut self.panes[index].record;
        if record.harness.is_none() {
            return Reply::refused(format!(
                "pane {pane} runs no agent Muster recognizes, so there is no finish to mark unread"
            ));
        }
        if record.agent_state() != proto::AgentState::Idle {
            return Reply::refused(format!(
                "pane {pane}'s agent is not idle, so there is no finish to mark unread; it asks for \
                 somebody when it next finishes or blocks"
            ));
        }
        if record.finished_unseen {
            return Reply::already();
        }
        let before_shown = record.shown_state();
        record.finished_unseen = true;
        state_since::date_idle(before_shown, record, state_since::now_ms());
        let record = live_record(&self.panes[index]);
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    fn close_pane(&mut self, pane: &str, by: &str) -> Reply {
        if self.pane_index(pane).is_none() {
            return Reply::not_there(format!("no pane {pane} on this daemon"));
        }
        self.closing_by = (!by.is_empty()).then(|| (pane.to_string(), by.to_string()));
        self.remember_closing(pane, false);
        self.remove(pane, proto::CloseReason::Requested, None);
        self.closing_by = None;
        Reply::done()
    }

    /// Closes `pane` as a person's close would, unless a field of its record that `expect` names
    /// has changed: checked here, under the lock the pane closes with. The episodes a guard
    /// names are the caller's to check first.
    pub(crate) fn close_expecting(
        &mut self,
        pane: &str,
        expect: &Expect,
    ) -> Result<(), Result<GuardWord, &'static str>> {
        let Some(index) = self.pane_index(pane) else { return Err(Err("no_pane")) };
        let facts = close_facts(&self.panes[index].record);
        expect.check(&facts).map_err(Ok)?;
        self.close_pane(pane, "");
        Ok(())
    }

    /// Keeps `pane`, about to close because a client asked, for a reopen to bring back
    /// ([`persist::ClosedPane`]), for as long as the setting says. Not while the daemon stops or
    /// hands over, whose panes are saved or handed over whole. `with_maker` when the daemon closes
    /// it for its closed maker, rather than somebody asking.
    fn remember_closing(&mut self, pane: &str, with_maker: bool) {
        let minutes = self.settings.reopen_closed_minutes.unwrap_or(REOPEN_CLOSED_MINUTES);
        if minutes == 0 || self.stopping || self.replacing != Replacing::No {
            return;
        }
        let (Some(index), Some(tab)) = (self.pane_index(pane), self.tab_of(pane)) else { return };
        let (held, tab) = (&self.panes[index], &self.tabs[tab]);
        let closed_at_ms = state_since::now_ms();
        let mut saved = saved_pane(held, true);
        saved.program_resume =
            held.body.terminal().and_then(|terminal| terminal.io.program_resume(true));
        // A restart ended its agent to resume this session, which the pane still showed.
        let restarted = held.body.terminal().and_then(|terminal| terminal.resume_left.as_ref());
        if let Some(left) = restarted.filter(|left| left.restarted && saved.resume.is_none()) {
            saved.resume = Some(left.resume.clone());
        }
        if saved.resume.is_some() {
            saved.program_resume = None;
        }
        let closed = persist::ClosedPane {
            pane: saved,
            agent: held.record.harness.clone(),
            closed_at_ms,
            until_ms: closed_at_ms.saturating_add(u64::from(minutes) * 60_000),
            tab: place_in(tab, pane),
            groups: held.body.terminal().map_or_else(Vec::new, TerminalPane::groups),
            reopening: false,
            with_maker,
        };
        self.forget_expired_closed();
        self.closed.retain(|kept| kept.pane.name != pane);
        self.closed.push(closed);
        let excess = self.closed.len().saturating_sub(muster_daemon_proto::CLOSED_PANES_KEPT);
        let forgotten: Vec<persist::ClosedPane> = self.closed.drain(..excess).collect();
        for gone in forgotten {
            self.plugins.forgotten(&gone.pane.name);
        }
        log::info("daemon.pane.remembered", fields! { "pane" => pane, "minutes" => minutes });
    }

    /// Lets go of the closed panes past their time, telling the plugins each can no longer be
    /// reopened.
    pub(crate) fn forget_expired_closed(&mut self) {
        let now_ms = state_since::now_ms();
        let (kept, expired) = std::mem::take(&mut self.closed)
            .into_iter()
            .partition(|closed| closed.reopening || closed.until_ms > now_ms);
        self.closed = kept;
        for gone in expired {
            self.plugins.forgotten(&gone.pane.name);
        }
    }

    /// Each pane's plugin settings, using this daemon's pushed configuration.
    pub(crate) fn plugin_settings(
        &self,
        linked: &[muster_lua::host::PanePlacement],
    ) -> muster_lua::host::Settings {
        use crate::plugins::PluginSettingsPane;

        let owns: Vec<HashMap<String, String>> =
            self.panes.iter().map(|pane| self.usable_own(&pane.record).0).collect();
        let local = self
            .panes
            .iter()
            .zip(&owns)
            .map(|(pane, own)| PluginSettingsPane { own, ..PluginSettingsPane::of(&pane.record) });
        let local_ids: HashSet<&str> = self
            .panes
            .iter()
            .map(|pane| pane.record.pane.as_str())
            .chain(self.closed.iter().map(|closed| closed.pane.name.as_str()))
            .collect();
        let no_own = HashMap::new();
        let linked =
            linked.iter().filter(|pane| !local_ids.contains(pane.pane.as_str())).map(|pane| {
                PluginSettingsPane {
                    id: &pane.pane,
                    harness: pane.harness.as_deref(),
                    cwd: Path::new(&pane.directory),
                    own: &no_own,
                }
            });
        self.pushed_plugin_settings
            .resolve(local.chain(linked), self.detecting.manifests().as_deref())
    }

    pub(crate) fn linked_pane_settings(
        &self,
        placement: &muster_lua::host::PanePlacement,
    ) -> Option<BTreeMap<String, muster_lua::host::JsonMap>> {
        if self.pane_index(&placement.pane).is_some()
            || self.closed.iter().any(|closed| closed.pane.name == placement.pane)
        {
            return None;
        }
        Some(
            self.pushed_plugin_settings
                .for_linked_pane(placement, self.detecting.manifests().as_deref()),
        )
    }

    /// A pane's own plugin settings that the plugin now running takes, and each it does not,
    /// with why. One kept when another plugin of that name ran, or before an update renamed its
    /// key, would otherwise fail the plugin for every pane; it is kept on the record, so a plugin
    /// that declares it again takes it again.
    fn usable_own(&self, record: &proto::Pane) -> (HashMap<String, String>, Vec<UnusedSetting>) {
        let mut usable = HashMap::new();
        let mut unusable = Vec::new();
        for (plugin, json) in &record.plugin_settings {
            let Some(manifest) = self.plugin_manifests.get(plugin) else {
                usable.insert(plugin.clone(), json.clone());
                continue;
            };
            let Ok(serde_json::Value::Object(mut table)) = serde_json::from_str(json) else {
                continue;
            };
            table.retain(|key, value| match manifest.check_pane_setting(key, value) {
                Ok(()) => true,
                Err(why) => {
                    unusable.push((plugin.clone(), key.clone(), why));
                    false
                }
            });
            if !table.is_empty() {
                usable.insert(plugin.clone(), serde_json::Value::Object(table).to_string());
            }
        }
        (usable, unusable)
    }

    /// Takes the plugin settings an app pushed. The worker loads with them next, so it is not
    /// told.
    pub(crate) fn set_pushed_plugin_settings(
        &mut self,
        pushed: &crate::plugins::PushedPluginSettings,
    ) {
        self.pushed_plugin_settings = pushed.placed(&self.home, physical);
        self.plugin_placements.clear();
        for index in 0..self.panes.len() {
            self.refresh_compaction(index);
        }
    }

    /// Tells the plugins their settings may have changed when a pane opened, or moved to
    /// another harness or directory, while the pushed settings depend on those or the pane has
    /// settings of its own, as one brought back by a restart does. Called as the record is
    /// published and before the plugins are told of it, so that they take the settings before
    /// they hear of the change.
    fn place_for_plugins(&mut self, (pane, agent, cwd): (String, Option<String>, String)) {
        let placement = (agent, cwd);
        if self.plugin_placements.get(&pane) != Some(&placement) {
            self.plugin_placements.insert(pane, placement);
            self.plugins.settings_changed();
        }
    }

    /// Every pane this daemon runs, and every closed one it can still reopen, as a plugin reads
    /// them; `machine` is this daemon's id.
    pub(crate) fn plugin_world(
        &self,
        source: &muster_api::Source,
        machine: &str,
    ) -> muster_lua::host::World {
        let now_ms = state_since::now_ms();
        let panes =
            self.panes
                .iter()
                .map(|pane| {
                    let record = &pane.record;
                    let hidden = self.tab_of(&record.pane).is_some_and(|tab| self.tabs[tab].hidden);
                    let mut observed = crate::plugins::plugin_pane(record, source, machine, hidden);
                    observed.record.last_input_at_ms = observed.record.last_input_at_ms.max(
                        pane.body.terminal().and_then(|terminal| terminal.io.last_input_at_ms()),
                    );
                    observed
                })
                .collect();
        let closed = self
            .closed
            .iter()
            .filter(|closed| closed.until_ms > now_ms)
            .map(|closed| closed.pane.name.clone())
            .collect();
        muster_lua::host::World { panes, closed, ..muster_lua::host::World::default() }
    }

    /// The panes closed since this was last asked, oldest first.
    pub(crate) fn take_closes(&mut self) -> Vec<Close> {
        self.closes.drain(..).collect()
    }

    /// Puts back `closes`, taken by [`Session::take_closes`] and not recorded, ahead of any since.
    pub(crate) fn requeue_closes(&mut self, closes: Vec<Close>) {
        for close in closes.into_iter().rev() {
            self.closes.push_front(close);
        }
        self.closes.truncate(CLOSES_KEPT);
    }

    /// The latest a reopen can bring `pane` back, while it is remembered.
    pub(crate) fn reopen_until(&self, pane: &str) -> Option<u64> {
        self.remembered(state_since::now_ms())
            .find(|closed| closed.pane.name == pane)
            .map(|closed| closed.until_ms)
    }

    /// The closed panes a reopen can still bring back at `now_ms`, oldest first.
    fn remembered(&self, now_ms: u64) -> impl DoubleEndedIterator<Item = &persist::ClosedPane> {
        self.closed.iter().filter(move |closed| closed.until_ms > now_ms)
    }

    /// Something a pane's program asked for, from the publisher. Nothing to do if the pane has
    /// closed since.
    pub(crate) fn reported(&mut self, report: Report) {
        let serial = report.serial;
        // A pane's agent and its directory decide which compaction thresholds apply to it.
        let placed = |session: &Session| {
            let pane = session.panes.iter().find(|pane| pane.serial == serial)?;
            Some((pane.record.harness.clone(), pane.record.directory.clone()))
        };
        let before = placed(self);
        self.apply_report(report);
        if before.is_some()
            && placed(self) != before
            && let Some(index) = self.panes.iter().position(|pane| pane.serial == serial)
        {
            self.refresh_compaction(index);
        }
    }

    fn emit_field_change(&mut self, index: usize, before_shown: proto::PaneState) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let now_ms = state_since::now_ms();
        state_since::date_idle(before_shown, &mut pane.record, now_ms);
        sync_last_input(&mut pane.record, &terminal.io);
        let record = pane.record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
    }

    #[expect(clippy::too_many_lines, reason = "reports share pane lookup, dating, and publication")]
    fn apply_report(&mut self, report: Report) {
        let Some(index) = self.panes.iter().position(|pane| pane.serial == report.serial) else {
            return;
        };
        let name = self.panes[index].record.pane.clone();
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        let record = &mut pane.record;
        let before_shown = record.shown_state();
        let mut what = report.what;
        if let Reported::UnreadInput(Some(unread)) = &mut what {
            pane.episodes.unread(record, unread);
        }
        let what = match set_reported_field(record, what) {
            Ok(true) => {
                self.emit_field_change(index, before_shown);
                return;
            }
            Ok(false) => return,
            Err(what) => what,
        };
        match what {
            // Set above; and a settle is answered by the publisher, never applied here.
            Reported::Title(_)
            | Reported::Cwd(_)
            | Reported::ShiftCapture(_)
            | Reported::UnreadInput(_)
            | Reported::ImagePaste(_)
            | Reported::ProgramStatus(_)
            | Reported::Settled(_) => {}
            Reported::ShellForegroundChanged => {
                if pane.record.harness.is_none() {
                    let before = pane.record.rest;
                    sync_episodes(
                        pane,
                        self.detecting.manifests().as_deref(),
                        state_since::now_ms(),
                    );
                    if pane.record.rest != before {
                        let record = pane.record.clone();
                        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
                    }
                }
            }
            Reported::Shown(effect) => {
                self.emit(Payload::PaneEffect(proto::PaneEffect {
                    pane: name,
                    effect: Some(effect),
                }));
            }
            Reported::PasteHeld(text) => {
                self.emit(Payload::PasteHeld(proto::PasteHeld { pane: name, text }));
            }
            Reported::Agent {
                agent,
                state,
                source,
                reported,
                unreadable,
                waiting: on_screen,
                screen_wait_ran_out,
                prompt_covered_by,
                again,
                answering,
            } => {
                // Accepted input alone publishes no change: it rides on the next one.
                sync_last_input(record, &terminal.io);
                let before = record.clone();
                let answered = std::mem::replace(&mut terminal.answering, answering) && !answering;
                let manifests = self.detecting.manifests();
                terminal.io.detected_harness_resume(harness_has_resume(
                    manifests.as_deref(),
                    agent.as_deref(),
                ));
                let resumed = resumed_by_restart(terminal, manifests.as_deref(), agent.as_deref());
                if agent_changing(record, terminal, &name, agent.as_deref(), resumed) {
                    self.persister.changed();
                }
                let turn = Turn::between(record.agent_state(), state);
                if turn == Turn::Started && record.harness == agent {
                    carry_through_musters_turn(record, &mut terminal.turns, &terminal.io);
                }
                // An agent that reports its own state ends its own turns: a sub-agent's tool
                // call can read as a turn here after the agent's turn has ended.
                if turn == Turn::Ended && !terminal.turns.reports_turns {
                    settle_wait(record, &mut terminal.turns, "detected turn end");
                    terminal.heard_from.clear();
                }
                // Before a finish is weighed: a turn that ends waiting on its own work has not
                // finished. One that ends with the agent still idle, run out or scrolled away,
                // leaves the turn it held back finished after all.
                let screen_wait_ended = wait_on_screen(record, &mut terminal.turns, on_screen)
                    && state == proto::AgentState::Idle
                    && record.harness == agent;
                if screen_wait_ended
                    && screen_wait_ran_out
                    && let Some(wait) = &mut record.wait
                {
                    wait.ran_out = true;
                }
                let waiting = is_waiting(record.facts.as_ref());
                if turn == Turn::Ended && record.harness == agent {
                    adapter_silent_unless_heard(record, manifests.as_deref());
                    turn_ended(&name, agent.as_deref(), waiting);
                }
                if !waiting {
                    record.finished_unseen = screen_wait_ended
                        || finished_unseen(
                            (record.harness.as_deref(), record.agent_state()),
                            (agent.as_deref(), state),
                            record.finished_unseen,
                        );
                }
                record.agent_compacts = agent_compacts(manifests.as_deref(), agent.as_deref());
                record.agent_clears = agent_clears(manifests.as_deref(), agent.as_deref());
                if record.harness != agent {
                    new_context(record, Measured::default());
                }
                record.trust_osc_7501 =
                    agent_trusts_osc_7501(manifests.as_deref(), agent.as_deref());
                record.harness = agent;
                record.set_agent_state(state);
                record.set_state_source(source);
                record.state_reported = reported;
                record.screen_unreadable = unreadable;
                record.prompt_covered_by = prompt_covered_by;
                let new_dialog = record.agent_state() == proto::AgentState::Blocked
                    && !again
                    && record.block.is_some()
                    && (before.agent_state() != proto::AgentState::Blocked
                        || before.prompt_covered_by != record.prompt_covered_by);
                date_state(before_shown, record, &mut terminal.blocked_since_ms, again);
                if record.agent_state() == proto::AgentState::Blocked
                    && (terminal.block.is_none()
                        || new_dialog
                        || (!again && before.agent_state() != proto::AgentState::Blocked))
                {
                    pane.episodes.block(record, true, new_dialog, state_since::now_ms());
                    terminal.block = record.block.map(|block| Block {
                        since_ms: block.since_ms,
                        notice: BlockNotice::Unsent,
                    });
                }
                if record.screen_unreadable && !before.screen_unreadable {
                    unreadable_warning(&name, record.harness.as_deref());
                }
                if *record != before {
                    let record = record.clone();
                    self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
                } else if answered {
                    // Working before and after: the screen showed the key closed the dialog.
                    self.reconsider_asking(&name);
                }
            }
        }
    }

    /// A pane's process ended. Nothing to do if the pane was already closed.
    fn ended(&mut self, serial: u64, status: Option<i32>) {
        // The pane is the new daemon's now, and so is saying it ended.
        if self.replacing == Replacing::HandedOff {
            return;
        }
        let Some(index) = self.panes.iter().position(|pane| pane.serial == serial) else { return };
        let name = self.panes[index].record.pane.clone();
        log::info(
            "daemon.pane.exited",
            fields! { "pane" => name, "status" => format!("{status:?}") },
        );
        self.remove(&name, proto::CloseReason::Exited, status);
    }

    fn remove(&mut self, pane: &str, reason: proto::CloseReason, exit_status: Option<i32>) {
        let tab_event = self.lift(pane);
        self.emit(tab_event);
        self.forget(pane, reason, exit_status);
    }

    /// Drops a pane that is in no tree any more, and hangs it up.
    fn forget(&mut self, pane: &str, reason: proto::CloseReason, exit_status: Option<i32>) {
        let Some(index) = self.pane_index(pane) else { return };
        let mut removed = self.panes.remove(index);
        self.plugin_placements.remove(pane);
        // A pane closed by a daemon that stops or hands over comes back, so what it has queued
        // is not ended `no_pane`: the record of each stays as it is, for the next daemon to end
        // as a restart does. If a pane exits while a handoff is still under way, hold its closed
        // endings until the handoff is decided so a failed handoff still ends its verbs.
        if !self.stopping
            && self.replacing != Replacing::HandedOff
            && let Some(terminal) = removed.body.terminal_mut()
        {
            terminal.compaction.pane_closed();
            terminal.ready.pane_closed();
            let events = terminal.compaction.take_events();
            let ready = terminal.ready.take_ended();
            if self.replacing == Replacing::No {
                self.verb_events(pane, events);
                self.ready_lines_ended(pane, ready);
            } else if !events.is_empty() || !ready.is_empty() {
                self.deferred_verb_endings.push((pane.to_string(), events, ready));
            }
        }
        self.delegations.remove_pane(pane);
        // A daemon that stops or hands over closes its panes without ending anything: they come
        // back, with their waits, from what it wrote or hands on.
        if !self.stopping && self.replacing == Replacing::No {
            self.end_waits_on_closed(pane);
        }
        if let Some(callsign) = removed.record.callsign.clone() {
            self.released.push_back(callsign);
            if self.released.len() > RELEASED_CALLSIGNS {
                self.released.pop_front();
            }
        }
        let ending = !self.stopping && self.replacing == Replacing::No;
        let at_ms = state_since::now_ms();
        let closing = ending.then(|| removed.episodes.closing());
        if ending {
            let asked = self.closing_by.take_if(|(closing, _)| *closing == pane).map(|(_, by)| by);
            // A helper closed with no agent saying it asked is taken as its maker's close.
            let by = asked.or_else(|| {
                removed.record.maker.clone().filter(|_| reason == proto::CloseReason::Requested)
            });
            self.closed_by.clone_from(&by);
            self.closes.push_back(Close { pane: pane.to_string(), by, at_ms });
            if self.closes.len() > CLOSES_KEPT {
                self.closes.pop_front();
            }
        }
        let maker = &removed.record;
        if let Some(number) = closing {
            if let Some(closed) = self.closed.iter_mut().find(|closed| closed.pane.name == pane) {
                closed.pane.episodes.closed(number);
            }
            let called = maker.name_or_callsign();
            self.orphan(&maker.pane, called, Some(number), at_ms);
        }
        if let Some(terminal) = removed.body.terminal() {
            terminal.io.mark_closed();
            sync_last_input(&mut removed.record, &terminal.io);
            if let Some(cached) = self.api_panes.get_mut(pane) {
                cached.last_input_at_ms = removed.record.last_input_at_ms;
            }
        }
        let remembered = self
            .closed
            .iter()
            .find(|closed| closed.pane.name == pane)
            .map(persist::ClosedPane::record);
        let reopenable = remembered.is_some();
        self.emit(Payload::PaneClosed(proto::PaneClosed {
            pane: pane.to_string(),
            reason: reason.into(),
            exit_status,
            remembered,
            closing,
            at_ms: ending.then_some(at_ms),
        }));
        // Nothing can bring it back, so what the plugins keep for it goes now rather than when a
        // reopen runs out. A daemon stopping or handing over brings its panes back.
        if ending && !reopenable {
            self.plugins.forgotten(pane);
        }
        let reason = match reason {
            proto::CloseReason::Exited => proto::DetachReason::Exited,
            _ => proto::DetachReason::Closed,
        };
        self.deferred.push(Deferred::HangUp(Box::new(removed), reason));
    }

    /// When `maker`, called `called` as it closed, was the maker of helpers still open here that
    /// are not yet marked, marks each and lets it ask for the person again, and keeps the maker
    /// for the person to be told of (MIP-7, section 6): they go on running, and nobody is left
    /// to hear from them. Says whether there were any.
    ///
    /// A daemon that is stopping orphans nothing: its helpers close with their maker, and both
    /// come back from the state file it wrote as it began to stop.
    fn orphan(
        &mut self,
        maker: &str,
        called: Option<&str>,
        closing: Option<u64>,
        at_ms: u64,
    ) -> bool {
        if self.stopping {
            return false;
        }
        let mut helpers = Vec::new();
        for index in 0..self.panes.len() {
            let helper = &mut self.panes[index];
            if helper.record.maker.as_deref() != Some(maker) || helper.record.maker_closed {
                continue;
            }
            helper.quiet_before_orphaned = Some(helper.record.quiet);
            let record = &mut helper.record;
            let callsign = record.callsign.as_deref().unwrap_or(&record.pane).to_string();
            helpers.push(callsign);
            record.maker_closed = true;
            record.orphan = Some(helper.episodes.orphan(
                maker.to_string(),
                called.map(str::to_string),
                closing.unwrap_or(0),
                at_ms,
                helper.kept_after_maker_closed,
            ));
            record.quiet = false;
            let record = record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        if helpers.is_empty() {
            return false;
        }
        log::info(
            "daemon.maker.closed",
            fields! { "maker" => maker, "helpers" => helpers.join(",") },
        );
        self.orphaned_helpers = true;
        true
    }

    /// A maker on another machine has closed, as a window saw ([`Self::orphan`]).
    pub(crate) fn maker_closed(
        &mut self,
        closed: &pane_request::MakerClosed,
        last_reopen: Option<u64>,
        now_ms: u64,
    ) -> Reply {
        if self.replacing != Replacing::No {
            return Reply::refused(HANDING_OVER);
        }
        if self.pane_index(&closed.maker).is_some() {
            return Reply::refused(format!(
                "pane {} is open on this daemon, so it has not closed",
                closed.maker
            ));
        }
        let number = closed.number.filter(|number| *number != 0);
        // Its time is all that tells an unnumbered close from another.
        let at_ms = match number {
            Some(_) => closed.at_ms.unwrap_or(now_ms),
            None => now_ms.max(self.last_unnumbered_close_ms + 1),
        };
        if self.orphan(&closed.maker, closed.called.as_deref(), number, at_ms) {
            if number.is_none() {
                self.last_unnumbered_close_ms = at_ms;
            }
            if let Some(number) = last_reopen {
                self.linked_reopens_before_orphan.insert(closed.maker.clone(), number);
            }
            Reply::done()
        } else {
            Reply::already()
        }
    }

    /// The helpers to reopen after their maker, reopened since this was last asked.
    pub(crate) fn take_reopens(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reopens)
    }

    /// Keeps each helper in the tab at `index` whose maker has closed: somebody brought it on
    /// screen, so it is theirs to close, and it no longer closes once idle.
    fn keep_shown_helpers(&mut self, index: usize) {
        let shown: HashSet<&str> = self.tabs[index].layout.local_members().into_iter().collect();
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            if pane.record.maker_closed
                && !pane.kept_after_maker_closed
                && shown.contains(pane.record.pane.as_str())
            {
                pane.kept_after_maker_closed = true;
                if let Some(orphan) = &mut pane.record.orphan {
                    orphan.kept = true;
                    changed.push(pane.record.clone());
                }
                log::info("daemon.helper.kept", fields! { "pane" => pane.record.pane });
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Whether `pane` is a helper whose maker has closed and that nobody has taken over, so it
    /// closes once idle.
    pub(crate) fn closes_once_idle(pane: &Pane) -> bool {
        pane.record.maker.is_some() && pane.record.maker_closed && !pane.kept_after_maker_closed
    }

    /// Closes `pane`, a helper the maker watch saw idle since its maker closed, as a person's
    /// close would, so that a reopen brings it back. Checked again here, under the lock the pane
    /// closes with, since the caller checked with the session unlocked: not when a guarded field
    /// of its record has changed, or when it has gone to work, been taken over or adopted
    /// meanwhile. Refused with a guard word, or with the reason `no_pane`, `not_orphan`,
    /// `not_at_rest` or `pane_changed`.
    pub(crate) fn close_with_maker(
        &mut self,
        pane: &str,
        expect: &Expect,
        expected: Option<crate::messages::RestWitness>,
    ) -> Result<(), Result<GuardWord, &'static str>> {
        if self.stopping || self.replacing != Replacing::No {
            return Err(Err("not_at_rest"));
        }
        let Some(index) = self.pane_index(pane) else { return Err(Err("no_pane")) };
        let facts = close_facts(&self.panes[index].record);
        expect.check(&facts).map_err(Ok)?;
        let helper = &self.panes[index];
        let Some(terminal) = helper.body.terminal() else { return Err(Err("no_pane")) };
        let record = &helper.record;
        let at_rest = record.unread_input.is_none()
            && !is_waiting(record.facts.as_ref())
            && !terminal.io.discards().is_restarting()
            && match record.harness {
                Some(_) => record.agent_state() == proto::AgentState::Idle,
                None => terminal.io.since_agent_started() >= agent_to_come(),
            };
        if !Self::closes_once_idle(helper) {
            return Err(Err("not_orphan"));
        }
        if !at_rest {
            return Err(Err("not_at_rest"));
        }
        if let Some(expected) = expected {
            let turn = record.harness.as_ref().map(|_| terminal.io.turn_serial());
            let idle_since_ms = record.harness.as_ref().and(record.idle_since_ms);
            if (idle_since_ms, turn) != (expected.idle_since_ms, expected.turn) {
                return Err(Err("pane_changed"));
            }
        }
        log::info(
            "daemon.helper.closed_with_maker",
            fields! {
                "pane" => pane,
                "maker" => record.maker.as_deref().unwrap_or_default(),
                "agent" => record.harness.as_deref().unwrap_or_default(),
            },
        );
        self.remember_closing(pane, true);
        self.remove(pane, proto::CloseReason::Requested, None);
        Ok(())
    }

    /// What panes' harnesses said about their prompts since this was last asked.
    pub(crate) fn take_prompt_reports(&mut self) -> Vec<PromptReport> {
        std::mem::take(&mut self.prompt_reports)
    }

    fn resize(&mut self, resize: &pane_request::Resize) -> Reply {
        let Some(index) = self.tab_of(&resize.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", resize.pane));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let Some(direction) = side(resize.direction) else {
            return Reply::refused("the direction is not one of left, right, up or down");
        };
        let Some(root) =
            self.tabs[index].layout.root.as_mut().filter(|root| root.contains(&resize.pane))
        else {
            return Reply::refused("this pane is floating; change its floating bounds");
        };
        match root.resize(&resize.pane, direction, resize.fraction) {
            Resized::Moved => {
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                Reply::done()
            }
            Resized::AtLimit => Reply::already(),
            Resized::NoDivider => Reply::refused(format!(
                "no split on that axis holds {}, so there is no divider to move",
                resize.pane
            )),
            Resized::Absent => unreachable!("the pane's tab was just found"),
        }
    }

    fn zoom(&mut self, zoom: &pane_request::Zoom) -> Reply {
        let Some(index) = self.tab_of(&zoom.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", zoom.pane));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let tab = &mut self.tabs[index];
        if !tab.layout.has_local_tile(&zoom.pane) {
            return Reply::refused("split zoom applies to tiled panes");
        }
        let is_zoomed = tab.zoomed.as_deref() == Some(zoom.pane.as_str());
        if is_zoomed == zoom.zoomed {
            return Reply::already();
        }
        tab.zoomed = zoom.zoomed.then(|| zoom.pane.clone());
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    fn swap(&mut self, swap: &pane_request::Swap) -> Reply {
        let (Some(index), Some(other)) = (self.tab_of(&swap.pane), self.tab_of(&swap.with)) else {
            return Reply::not_there(format!(
                "{} and {} are not both on this daemon",
                swap.pane, swap.with
            ));
        };
        if swap.pane == swap.with {
            return Reply::already();
        }
        if index != other {
            return Reply::refused("the two panes are in different tabs; move one instead");
        }
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let Some(root) = self.tabs[index]
            .layout
            .root
            .as_mut()
            .filter(|root| root.contains(&swap.pane) && root.contains(&swap.with))
        else {
            return Reply::refused("only tiled panes can swap split positions");
        };
        root.swap(&swap.pane, &swap.with);
        let record = self.tabs[index].record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    fn set_floating(&mut self, set: &pane_request::SetFloating) -> Reply {
        use pane_request::set_floating::Change;

        let Some(index) = self.tab_of(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        if set.tab.as_ref().is_some_and(|tab| *tab != self.tabs[index].name) {
            return Reply::refused("the pane has moved to another tab");
        }
        if let Some(refused) = self.local_float_refusal(index) {
            return refused;
        }
        let Some(change) = set.change else {
            return Reply::refused("the request carries no floating change");
        };
        let tab = &mut self.tabs[index];
        let layout = &mut tab.layout;
        let floating = layout.float_index(&set.pane);
        match change {
            Change::Float(bounds) => {
                let bounds = match tab_layout::bounds(bounds) {
                    Ok(bounds) => bounds,
                    Err(why) => return Reply::refused(why),
                };
                if floating.is_some() {
                    return Reply::already();
                }
                let tiled = layout.neighbours(&set.pane);
                layout.remove(&set.pane);
                layout.float(&set.pane, bounds, tiled);
                if tab.zoomed.as_deref() == Some(&set.pane) {
                    tab.zoomed = None;
                }
            }
            Change::Tile(_) => {
                let Some(floating) = floating else { return Reply::already() };
                let entry = layout.floating.remove(floating);
                layout.tile(&set.pane, entry.placement.tiled.as_ref());
            }
            update => {
                let Some(floating) = floating else {
                    return Reply::refused("this pane is tiled; float it first");
                };
                let placement = &mut layout.floating[floating].placement;
                match update {
                    Change::Bounds(bounds) => {
                        let bounds = match tab_layout::bounds(bounds) {
                            Ok(bounds) => bounds,
                            Err(why) => return Reply::refused(why),
                        };
                        if placement.bounds == bounds {
                            return Reply::already();
                        }
                        placement.bounds = bounds;
                    }
                    Change::Minimized(minimized) => {
                        if placement.minimized == minimized {
                            return Reply::already();
                        }
                        placement.minimized = minimized;
                    }
                    Change::StackPosition(position) => {
                        use muster_core::floating::StackPosition;
                        let position = match proto::StackPosition::try_from(position) {
                            Ok(proto::StackPosition::Front) => StackPosition::Front,
                            Ok(proto::StackPosition::Back) => StackPosition::Back,
                            _ => return Reply::refused("choose the front or back of the stack"),
                        };
                        let at = position.index(layout.floating.len());
                        if floating == at {
                            return Reply::already();
                        }
                        let entry = layout.floating.remove(floating);
                        layout.floating.insert(at, entry);
                    }
                    Change::Float(_) | Change::Tile(_) => unreachable!("handled before updates"),
                }
            }
        }
        tab.local_float_revision += 1;
        tab.layout.float_edits.insert(set.pane.clone(), tab.local_float_revision);
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    fn local_float_refusal(&self, index: usize) -> Option<Reply> {
        if self.tabs[index].hidden {
            return Some(Reply::refused(
                "show the hidden pane before changing its floating placement",
            ));
        }
        self.spans_machines(index)
    }

    fn move_pane(&mut self, moved: pane_request::Move) -> Reply {
        let Some(source) = self.tab_of(&moved.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", moved.pane));
        };
        if matches!(
            moved.placement.as_ref().and_then(|placement| placement.r#where.as_ref()),
            Some(proto::placement::Where::Helpers(_))
        ) {
            return Reply::refused(
                "only a pane being made is placed among a maker's helpers; move this one beside \
                 one of them instead",
            );
        }
        let target = match self.target(moved.placement, &moved.pane, None) {
            Ok(target) => target,
            Err(reply) => return reply,
        };
        if let Target::Over { pane: anchor, bounds } = &target
            && self.tab_of(anchor) == Some(source)
        {
            use pane_request::set_floating::Change;
            let bounds = proto::floating::bounds_record(*bounds);
            let change = if self.tabs[source].layout.float_index(&moved.pane).is_some() {
                Change::Bounds(bounds)
            } else {
                Change::Float(bounds)
            };
            return self.set_floating(&pane_request::SetFloating {
                pane: moved.pane,
                tab: None,
                change: Some(change),
            });
        }
        let source_name = self.tabs[source].name.clone();
        if matches!(&target, Target::InTree { tab, .. } if *tab == source_name) {
            // The tree already says where the pane goes in the tab it is in, and lifting it
            // first could close this daemon's part of the tab only to open it again.
            self.place(&moved.pane, target);
            log::info("daemon.pane.moved", fields! { "pane" => moved.pane, "from" => source_name });
            return Reply::done();
        }
        let staying = matches!(&target, Target::Beside { pane, .. }
            if self.tab_of(pane) == Some(source));
        let from_float = staying && self.tabs[source].layout.float_index(&moved.pane).is_some();
        let hiding = matches!(&target, Target::NewTab { hidden: true, .. });
        let hidden_from = (hiding && !self.tabs[source].hidden)
            .then(|| place_in(&self.tabs[source], &moved.pane));
        let source_event = self.lift(&moved.pane);
        if !staying {
            self.emit(source_event);
        }
        if from_float {
            let tab = &mut self.tabs[source];
            tab.local_float_revision += 1;
            tab.layout.float_edits.insert(moved.pane.clone(), tab.local_float_revision);
        }
        self.place(&moved.pane, target);
        if let Some(index) = self.pane_index(&moved.pane) {
            self.panes[index].hidden_from = hidden_from;
            self.persister.changed();
        }
        log::info("daemon.pane.moved", fields! { "pane" => moved.pane, "from" => source_name });
        Reply::done()
    }

    fn rename_pane(&mut self, rename: pane_request::Rename) -> Reply {
        let Some(index) = self.pane_index(&rename.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", rename.pane));
        };
        let record = &self.panes[index].record;
        if record.name == rename.name && !record.name_from_session {
            return Reply::already();
        }
        let given = given_name(rename.name.as_deref());
        if let Some(given) = given
            && let Some(taken) = self.name_taken(given, &rename.pane)
        {
            return taken;
        }
        let record = &mut self.panes[index].record;
        relabel(record, rename.name, LabelFrom::Given);
        let record = record.clone();
        let pane = &mut self.panes[index];
        if let Some(terminal) = pane.body.terminal_mut() {
            terminal.session_name.named(&record.pane, record.name.as_deref());
        }
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    fn quiet(&mut self, quiet: &pane_request::Quiet) -> Reply {
        let Some(index) = self.pane_index(&quiet.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", quiet.pane));
        };
        let record = &mut self.panes[index].record;
        if record.quiet == quiet.quiet {
            return Reply::already();
        }
        record.quiet = quiet.quiet;
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    fn set_pane_color(&mut self, set: &pane_request::SetColor) -> Reply {
        let Some(index) = self.pane_index(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        let color = match parse_color(set.color.as_deref().unwrap_or("none")) {
            Ok(color) => color,
            Err(why) => return Reply::refused(why),
        };
        let record = &mut self.panes[index].record;
        if record.color == color {
            return Reply::already();
        }
        record.color = color;
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        Reply::done()
    }

    // -----------------------------------------------------------------------------------------
    // Tabs

    fn close_tab(&mut self, name: &str) -> Reply {
        let Some(index) = self.tab_index(name) else {
            return Reply::not_there(format!("no tab {name} on this daemon"));
        };
        for pane in self.tabs[index]
            .layout
            .local_members()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            self.remember_closing(&pane, false);
        }
        let tab = self.tabs.remove(index);
        self.emit(Payload::TabClosed(proto::TabClosed { tab: tab.name.clone() }));
        for pane in tab.layout.local_members() {
            self.forget(pane, proto::CloseReason::Requested, None);
        }
        Reply::done()
    }

    fn set_tab_hidden(&mut self, set: tab_request::SetHidden) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        if self.tabs[index].hidden && !set.hidden {
            if let Some(reply) = self.show_where_hidden_from(index) {
                return reply;
            }
            self.forget_hidden_from(index);
        }
        let tab = &mut self.tabs[index];
        let label = set
            .label
            .filter(|label| label.generation >= tab.label.generation && *label != tab.label);
        if tab.hidden == set.hidden && label.is_none() {
            return Reply::already();
        }
        let brought_forward = tab.hidden && !set.hidden;
        tab.hidden = set.hidden;
        if let Some(label) = label {
            tab.label = label;
        }
        let record = tab.record();
        if brought_forward {
            self.keep_shown_helpers(index);
        }
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    /// Shows the pane alone in hidden tab `index` back where somebody hid it from: the tab it
    /// left, as Reopen Pane puts a closed pane back. None, to show the tab as it is, when the
    /// tab holds more than that pane, the pane was hidden as it was made, or the tab it left
    /// cannot take it back. In the last case a float still gets its bounds in the current tab.
    fn show_where_hidden_from(&mut self, index: usize) -> Option<Reply> {
        let pane = match self.tabs[index].layout.members().as_slice() {
            [pane] => (*pane).to_string(),
            _ => return None,
        };
        let held = self.pane_index(&pane)?;
        let mut from = self.panes[held].hidden_from.clone()?;
        let back = self.tab_index(&from.name).filter(|&old| {
            let old = &self.tabs[old];
            !old.hidden && !old.layout.has_foreign()
        });
        if let Some(floating) = &mut from.floating {
            floating.placement.minimized = false;
            if back.is_none() {
                let tab = &mut self.tabs[index];
                tab.layout.remove(&pane);
                tab.layout.restore_float(&pane, floating);
            }
        }
        if back.is_none() {
            let tab = &mut self.tabs[index];
            let revision = restore_float_edit(&mut tab.layout, &pane, Some(&from));
            tab.local_float_revision = tab.local_float_revision.max(revision);
        }
        let back = back?;
        let lifted = self.lift(&pane);
        self.emit(lifted);
        // The lift closed the hidden tab, which may have come before the one going back.
        let back = self.tab_index(&from.name).unwrap_or(back);
        let tab = self.put_back_into(back, &pane, Some(&from));
        self.panes[held].hidden_from = None;
        self.persister.changed();
        log::info("daemon.pane.shown_back", fields! { "pane" => pane, "tab" => tab });
        Some(Reply::done())
    }

    /// Forgets where the panes of tab `index` were hidden from, as it is shown whole.
    fn forget_hidden_from(&mut self, index: usize) {
        let held: Vec<String> =
            self.tabs[index].layout.local_members().into_iter().map(str::to_string).collect();
        for pane in &mut self.panes {
            if pane.hidden_from.is_some() && held.contains(&pane.record.pane) {
                pane.hidden_from = None;
                self.persister.changed();
            }
        }
    }

    fn rename_tab(&mut self, rename: tab_request::Rename) -> Reply {
        let Some(index) = self.tab_index(&rename.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", rename.tab));
        };
        let Some(label) = rename.label else {
            return Reply::refused("the rename carries no label");
        };
        let tab = &mut self.tabs[index];
        if label.generation < tab.label.generation {
            return Reply::refused(format!(
                "this tab's name is at generation {}, newer than the {} this rename carries",
                tab.label.generation, label.generation
            ));
        }
        if label == tab.label {
            return Reply::already();
        }
        tab.label = label;
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    fn set_tab_color(&mut self, set: tab_request::SetColor) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        let Some(color) = set.color else {
            return Reply::refused("the request carries no tab color generation");
        };
        let color = match canonical_tab_color(color) {
            Ok(color) => color,
            Err(refusal) => return refusal,
        };
        let tab = &mut self.tabs[index];
        let current = tab
            .color
            .as_ref()
            .map_or((0, None), |color| (color.generation, color.value.as_deref()));
        match (color.generation, color.value.as_deref()).cmp(&current) {
            std::cmp::Ordering::Less => {
                return Reply::refused("this tab already holds a newer color");
            }
            std::cmp::Ordering::Equal => return Reply::already(),
            std::cmp::Ordering::Greater => {}
        }
        tab.color = Some(color);
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    fn set_split_ratio(&mut self, set: &tab_request::SetSplitRatio) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        if let Some(refused) = self.spans_machines(index) {
            return refused;
        }
        let path: Option<Vec<tree::Branch>> = set.path.iter().map(|&step| branch(step)).collect();
        let Some(path) = path else {
            return Reply::refused("a step in the path is neither first nor second");
        };
        let Some(root) = self.tabs[index].layout.root.as_mut() else {
            return Reply::refused("the tab has no split tree");
        };
        match root.set_ratio(&path, set.ratio) {
            Ok(true) => {
                let record = self.tabs[index].record();
                self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
                Reply::done()
            }
            Ok(false) => Reply::already(),
            Err(why) => Reply::refused(why),
        }
    }

    fn set_tree(&mut self, set: tab_request::SetTree) -> Reply {
        let Some(index) = self.tab_index(&set.tab) else {
            return Reply::not_there(format!("no tab {} on this daemon", set.tab));
        };
        let complete = set.floating.is_some();
        let layout = match Layout::from_record(set.root.as_ref(), set.floating) {
            Ok(layout) => layout,
            Err(why) => return Reply::refused(why),
        };
        let held = &self.tabs[index];
        if held.layout == layout
            && held.zoomed == set.zoomed
            && held.layout_generation == set.generation
        {
            return Reply::already();
        }
        if let Err(refused) = self.check_layout(
            &set.tab,
            &layout,
            complete,
            (set.generation, set.based_on, set.based_on_local_float_revision),
            None,
        ) {
            return refused;
        }
        if let Some(zoomed) = &set.zoomed
            && !layout.has_tile(zoomed)
        {
            return Reply::refused(format!(
                "the tree is zoomed on {zoomed}, which it does not name"
            ));
        }
        let tab = &mut self.tabs[index];
        tab.layout = layout;
        tab.zoomed = set.zoomed;
        tab.layout_generation = set.generation;
        let record = tab.record();
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        Reply::done()
    }

    /// The refusal for a change to the arrangement of a tab whose tree holds another machine's
    /// panes. A window writes that tab's tree whole (`SetTree`); a change made here would race
    /// the window's next write and could be lost to it (MIP-8, section 3).
    fn spans_machines(&self, index: usize) -> Option<Reply> {
        let tab = &self.tabs[index];
        tab.layout.has_foreign().then(|| {
            Reply::refused(format!(
                "tab {} spans machines, so its arrangement is the window's to write as a whole \
                 tree; ask the window, which sends it to every machine the tab is on",
                tab.name
            ))
        })
    }

    // -----------------------------------------------------------------------------------------
    // Settings

    fn set_shell(&mut self, set: proto::SetShell) -> Reply {
        let Some(shell) = set.shell else {
            return Reply::refused("the request carries no shell");
        };
        if shell.command.as_deref() == Some("") {
            return Reply::refused("the shell is empty; leave it out for the account's own");
        }
        if self.settings.shell.as_ref() == Some(&shell) {
            return Reply::already();
        }
        self.settings.shell = Some(shell);
        self.settings_changed()
    }

    fn set_scrollback(&mut self, set: proto::SetScrollback) -> Reply {
        if self.settings.scrollback_bytes == set.bytes {
            return Reply::already();
        }
        self.settings.scrollback_bytes = set.bytes;
        self.resettle();
        self.settings_changed()
    }

    /// Numbers what the settings now mean for a pane's terminal, and has every pane apply it
    /// once the lock is let go.
    fn resettle(&mut self) {
        self.settled = Arc::new(Settled {
            generation: self.settled.generation + 1,
            appearance: Appearance::of(&self.settings),
            scrollback: scrollback(&self.settings),
            scroll_multiplier: self.settings.scroll_multiplier.unwrap_or(1.0),
        });
        for terminal in self.panes.iter().filter_map(|pane| pane.body.terminal()) {
            self.deferred
                .push(Deferred::Settle(Arc::clone(&terminal.io), Arc::clone(&self.settled)));
        }
    }

    fn set_palette(&mut self, set: proto::SetPalette) -> Reply {
        let Some(palette) = set.palette else {
            return Reply::refused("the request carries no palette");
        };
        if palette.entries.len() > 256 {
            return Reply::refused(format!(
                "a palette has at most 256 entries, and this one has {}",
                palette.entries.len()
            ));
        }
        if self.settings.palette.as_ref() == Some(&palette) {
            return Reply::already();
        }
        self.settings.palette = Some(palette);
        self.resettle();
        self.settings_changed()
    }

    fn set_clipboard_write(&mut self, set: proto::SetClipboardWrite) -> Reply {
        if self.settings.clipboard_write.unwrap_or(true) == set.allowed {
            return Reply::already();
        }
        self.settings.clipboard_write = Some(set.allowed);
        self.resettle();
        self.settings_changed()
    }

    fn set_resume_agents(&mut self, resume: bool) -> Reply {
        if self.resumes_agents() == resume {
            return Reply::already();
        }
        self.settings.resume_agents = Some(resume);
        self.settings_changed()
    }

    fn set_reopen_closed(&mut self, minutes: u32) -> Reply {
        if self.settings.reopen_closed_minutes.unwrap_or(REOPEN_CLOSED_MINUTES) == minutes {
            return Reply::already();
        }
        self.settings.reopen_closed_minutes = Some(minutes);
        self.settings_changed()
    }

    /// Whether a restart brings a pane back running its agent's session (`SetResumeAgents`).
    pub(crate) fn resumes_agents(&self) -> bool {
        self.settings.resume_agents.unwrap_or(true)
    }

    fn set_name_sessions(&mut self, name: bool) -> Reply {
        if self.names_sessions() == name {
            return Reply::already();
        }
        self.settings.name_sessions = Some(name);
        self.settings_changed()
    }

    /// Sets or removes the settings a plugin has for one pane alone, each checked against the
    /// plugin's `plugin.toml` before any is kept.
    fn set_plugin_settings(&mut self, set: &pane_request::SetPluginSettings) -> Reply {
        let Some(index) = self.pane_index(&set.pane) else {
            return Reply::not_there(format!("no pane {} on this daemon", set.pane));
        };
        let Some(manifest) = self.plugin_manifests.get(&set.plugin) else {
            let mut running: Vec<&str> = self.plugin_manifests.keys().map(String::as_str).collect();
            if running.is_empty() {
                running.push("none yet");
            }
            return Reply::refused(format!(
                "no plugin called `{}` runs on this daemon, so nothing would read a setting for \
                 it. Running: {}.",
                set.plugin,
                running.join(", ")
            ));
        };
        if let Some(both) = set.unset.iter().find(|key| set.set_json.contains_key(*key)) {
            return Reply::refused(format!(
                "`{both}` is both set and removed, so nothing was changed. Say one of them."
            ));
        }
        let held = self.panes[index].record.plugin_settings.get(&set.plugin);
        let mut table: muster_lua::host::JsonMap =
            held.and_then(|json| serde_json::from_str(json).ok()).unwrap_or_default();
        for (key, text) in &set.set_json {
            let value = match serde_json::from_str(text) {
                Ok(value) => value,
                Err(error) => {
                    return Reply::refused(format!(
                        "the value given for `{}.{key}` is not JSON ({error}), so nothing was \
                         changed",
                        set.plugin
                    ));
                }
            };
            if let Err(why) = manifest.check_pane_setting(key, &value) {
                return Reply::refused(format!("{why}, so nothing was changed"));
            }
            table.insert(key.clone(), value);
        }
        for key in &set.unset {
            table.remove(key);
        }
        let changed = if table.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(table).to_string())
        };
        let record = &mut self.panes[index].record;
        if record.plugin_settings.get(&set.plugin) == changed.as_ref() {
            return Reply::already();
        }
        match changed {
            Some(json) => record.plugin_settings.insert(set.plugin.clone(), json),
            None => record.plugin_settings.remove(&set.plugin),
        };
        let record = record.clone();
        self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        self.plugins.settings_changed();
        if set.plugin == crate::plugins::COMPACTION {
            self.refresh_compaction(index);
        }
        self.persister.changed();
        Reply::done()
    }

    /// Takes the built-in plugins' `plugin.toml` before the worker has loaded any plugin, so a
    /// pane's setting for a built-in plugin is checked and kept from the daemon's first request.
    /// What the worker loads replaces them.
    pub(crate) fn seed_plugin_manifests(
        &mut self,
        manifests: BTreeMap<String, muster_lua::loader::Manifest>,
    ) {
        if self.plugin_manifests.is_empty() {
            self.plugin_manifests = manifests;
        }
    }

    /// Takes the `plugin.toml` of each plugin the worker loaded.
    pub(crate) fn set_plugin_manifests(
        &mut self,
        manifests: BTreeMap<String, muster_lua::loader::Manifest>,
    ) {
        if self.plugin_manifests == manifests {
            return;
        }
        self.plugin_manifests = manifests;
        for index in 0..self.panes.len() {
            for (plugin, key, why) in self.usable_own(&self.panes[index].record).1 {
                log::warn(
                    "plugin.pane_setting.unused",
                    fields! {
                        "pane" => self.panes[index].record.pane.clone(),
                        "plugin" => plugin,
                        "key" => key,
                        "why" => why,
                        "impact" => "the plugin runs as if this pane did not set the key; the \
                                     value is kept, and taken again by a plugin that declares it",
                        "check" => "whether a local plugin or a package replaced the one the \
                                    setting was made for; `muster plugin set --unset` drops it",
                    },
                );
            }
            self.refresh_compaction(index);
        }
    }

    /// Works out again which thresholds apply to pane `index`: after the pushed settings, its
    /// own, its agent or its directory changed, and on each report of its context.
    fn refresh_compaction(&mut self, index: usize) {
        let own = self.usable_own(&self.panes[index].record).0;
        let (effective, withheld) = applying(
            &self.pushed_plugin_settings,
            &self.panes[index].record,
            &own,
            self.detecting.manifests().as_deref(),
        );
        let pane = &mut self.panes[index];
        // Only a terminal holds an agent to compact.
        if pane.body.terminal().is_none() {
            return;
        }
        let record = &mut pane.record;
        let applied = Some(thresholds::applied(&effective, withheld));
        if record.compaction != applied {
            if let Some(why) = withheld {
                log::info(
                    "daemon.compact.nudge_suppressed",
                    fields! {
                        "pane" => record.pane,
                        "agent" => record.harness.clone().unwrap_or_default(),
                        "nudge_at" => effective.nudge_at.percent.unwrap_or_default(),
                        "compact_at" => effective.compact_at.percent.unwrap_or_default(),
                        "why" => match why {
                            Withheld::AtOrAboveCompactAt => {
                                "the pane is compacted at that percent or a lower one"
                            }
                            Withheld::HarnessCannotCompact => {
                                "its manifest says no way to compact it"
                            }
                        },
                    },
                );
            }
            record.compaction = applied;
            let record = record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
            self.plugins.settings_changed();
        }
        self.pending_changed(index);
    }

    /// An empty name is none: the human is shown by the address alone.
    fn set_human_name(&mut self, name: Option<String>) -> Reply {
        let name = name.filter(|name| !name.is_empty());
        if self.settings.human_name == name {
            return Reply::already();
        }
        self.settings.human_name = name;
        self.settings_changed()
    }

    /// What messages call the human (`SetHumanName`), if anything does.
    pub(crate) fn human_name(&self) -> Option<&str> {
        self.settings.human_name.as_deref()
    }

    /// Asks for the agent in a pane to be compacted, at its next idle, empty prompt.
    fn compact(&mut self, compact: &pane_request::Compact) -> Reply {
        self.asked_by_request(&Asking::Compact(compact), compact.guards.as_ref())
    }

    /// Asks for the agent in a pane to have its context cleared, at its next idle, empty prompt.
    /// It takes the compaction's place in the queue, since both are a line typed there and a
    /// later ask is the one its asker means.
    fn clear(&mut self, clear: &pane_request::Clear) -> Reply {
        self.asked_by_request(&Asking::Clear(clear), clear.guards.as_ref())
    }

    /// Queues a compaction or a clear a request asked for, as a person's. One that names an
    /// operation is a verb: bound to the name, so that asking again under it does not queue it
    /// twice, and taken back by a cancel under the same name.
    fn asked_by_request(
        &mut self,
        asked: &Asking<'_>,
        guards: Option<&pane_request::Guards>,
    ) -> Reply {
        let guarded = guards.map_or_else(Guarded::default, Guarded::from);
        let queueing = |ticket| Queueing {
            ticket,
            expect: guarded.expect.clone(),
            unless_pending: guarded.unless_pending,
            give_up_at: None,
        };
        let Some(operation) = guarded.operation.as_deref() else {
            if guarded.cancel {
                return Reply::refused("a cancel names the operation it takes back");
            }
            return self
                .ask_compaction(asked, queueing(None))
                .map_or_else(|refused| refused.reply, |()| Reply::done());
        };
        if guarded.cancel {
            match self.verbs.cancel_for_person(operation) {
                crate::verbs::PersonCancel::TakenBack => {}
                crate::verbs::PersonCancel::NothingQueued => return Reply::already(),
                crate::verbs::PersonCancel::AlreadyTyped => {
                    return Reply {
                        reason: proto::CANCEL_ALREADY_TYPED.to_string(),
                        ..Reply::already()
                    };
                }
            }
            log::info(
                "daemon.compact.cancelled",
                fields! { "pane" => asked.pane(), "operation" => operation },
            );
            return Reply::done();
        }
        let verb = match asked {
            Asking::Compact(_) => muster_verbs::Verb::Compact,
            Asking::Clear(_) => muster_verbs::Verb::Clear,
        };
        match self.verbs.bind_for_person(operation, verb, asked.pane()) {
            Bound::Began(use_id) => {
                let ticket = Ticket { use_id: use_id.clone(), rank: Rank::Person };
                match self.ask_compaction(asked, queueing(Some(ticket))) {
                    Ok(()) => Reply::done(),
                    Err(refused) => {
                        self.verbs.ended(use_id, refused.ending());
                        refused.reply
                    }
                }
            }
            Bound::InFlight => Reply::already(),
            Bound::Ended(ending) if ending.outcome == muster_verbs::Outcome::Done => {
                Reply::already()
            }
            Bound::Ended(ending) => Reply::refused(format!(
                "operation {operation} already ended {}, and nothing was queued; a new name asks \
                 again",
                ending.outcome.as_str()
            )),
            Bound::Reused => Reply::refused(format!(
                "operation_reused: {operation} names other work, and nothing was queued"
            )),
            Bound::Unavailable => Reply::refused(
                "this daemon is starting or handing over, and nothing was queued; ask again \
                 shortly",
            ),
        }
    }

    /// Queues a compaction or a clear as `queueing` says. Every guard about the pane's own
    /// record is checked here, under the session lock, against the pane as it is now.
    pub(crate) fn ask_compaction(
        &mut self,
        asked: &Asking<'_>,
        queueing: Queueing,
    ) -> Result<(), Refused> {
        let pane = asked.pane();
        let index = self.typed_index(pane)?;
        let what = asked.what();
        let Some(agent) = self.panes[index].record.harness.clone() else {
            return Err(Refused::said(
                "no_agent",
                format!(
                    "pane {pane} runs no agent Muster recognizes, so there is no context to {what}"
                ),
            ));
        };
        let (line, then) = self.compaction_line(asked, &agent)?;
        expect_holds(&self.panes[index].record, &queueing.expect)?;
        let named = queueing.ticket.as_ref().map(|ticket| ticket.use_id.0.clone());
        let queued = Asked {
            line,
            then,
            clears: matches!(asked, Asking::Clear(_)),
            ticket: queueing.ticket,
            expect: queueing.expect,
            unless_pending: queueing.unless_pending,
            give_up_at: queueing.give_up_at,
        };
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        if queued.unless_pending && terminal.ready.holds() {
            return Err(Refused::guard(
                GuardWord::Pending,
                format!("pane {pane} already has a line waiting to be typed"),
            ));
        }
        match terminal.compaction.ask(queued) {
            Ok(()) => {}
            Err(NotQueued::UnlessPending) => {
                return Err(Refused::guard(
                    GuardWord::Pending,
                    format!(
                        "pane {pane} already has a compaction, a clear or the prompt after one \
                         queued"
                    ),
                ));
            }
            Err(NotQueued::Pending) => {
                return Err(Refused::said(
                    "pending",
                    format!(
                        "pending: pane {pane} already has a compaction, a clear or the prompt \
                         after one queued, which a plugin's request never replaces"
                    ),
                ));
            }
        }
        log::info(
            if matches!(asked, Asking::Clear(_)) {
                "daemon.clear.asked"
            } else {
                "daemon.compact.asked"
            },
            fields! {
                "pane" => pane,
                "agent" => agent,
                "then" => asked.then().is_some(),
                "use" => named.unwrap_or_default(),
            },
        );
        self.pending_changed(index);
        Ok(())
    }

    /// Takes back what the use has queued for `pane` and not typed. True when there was some.
    pub(crate) fn cancel_use(&mut self, pane: &str, use_id: &UseId) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let Some(terminal) = self.panes[index].body.terminal_mut() else { return false };
        let cancelled = terminal.compaction.cancel(use_id) | terminal.ready.cancel(use_id);
        self.pending_changed(index);
        cancelled
    }

    /// The line the agent's manifest types to compact or clear it, and the prompt to follow.
    fn compaction_line(
        &self,
        asked: &Asking<'_>,
        agent: &str,
    ) -> Result<(String, Option<String>), Refused> {
        let pane = asked.pane();
        let (focus, then) = match asked {
            Asking::Compact(compact) => compact_lines(compact),
            Asking::Clear(clear) => then_line(clear.then.as_deref()).map(|then| (None, then)),
        }
        .map_err(|reply| Refused::of("invalid", reply))?;
        let Some(manifests) = self.detecting.manifests() else {
            return Err(Refused::said(
                "cannot",
                format!(
                    "this daemon has not loaded its agents' manifests yet, so it cannot say how \
                     to {} one; ask again in a moment",
                    asked.what()
                ),
            ));
        };
        let agent_named = muster_detect::Agent::new(agent);
        let line = match asked {
            Asking::Compact(_) => manifests.session_compact(&agent_named, focus),
            Asking::Clear(_) => {
                manifests.session_clear(&agent_named).map(|line| Ok(line.to_string()))
            }
        };
        match line {
            None => Err(Refused::said(
                "cannot",
                format!(
                    "{agent} gives Muster no way to {} it from its prompt, so pane {pane} is left \
                     as it is; `muster docs harnesses` says which harnesses can be",
                    asked.what()
                ),
            )),
            Some(Err(why)) => Err(Refused::said("invalid", why)),
            Some(Ok(line)) => Ok((line, then.map(str::to_string))),
        }
    }

    /// Puts what pane `index` has queued to type at its agent's prompt on its record, and tells
    /// the subscribers when that changed. What is queued is first held to the pane as it is now.
    fn pending_changed(&mut self, index: usize) {
        let pane = &mut self.panes[index];
        let Some(terminal) = pane.body.terminal_mut() else { return };
        if terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds() {
            let facts = record_facts(&pane.record);
            terminal.compaction.recheck(&facts, pane.record.context_generation);
            terminal.ready.recheck(&facts);
        }
        if pane.record.pending == pending_work(terminal) {
            let name = pane.record.pane.clone();
            self.hand_on_ended(&name);
        } else {
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    /// Checks a restart of a pane's agent, and hands back what runs it.
    fn restart(&self, restart: &pane_request::Restart) -> Result<Restarting, Reply> {
        let pane = self.find_pane(&restart.pane)?;
        let terminal = Self::need_terminal(pane)?;
        let name = &restart.pane;
        let Some(session) = terminal
            .session_id
            .clone()
            .or_else(|| terminal.resume.as_ref().map(|resume| resume.session.clone()))
        else {
            return Err(Reply::refused(Unrestartable::NoSession.said(name, "its agent")));
        };
        let agent = pane.record.harness.clone().unwrap_or_else(|| "its agent".to_string());
        let Some(resume) = &terminal.resume else {
            return Err(Reply::refused(Unrestartable::NoResume.said(name, &agent)));
        };
        let (Some(group), Some(shell)) = (terminal.io.agent_group(), terminal.io.shell()) else {
            return Err(Reply::refused(Unrestartable::GroupUnknown.said(name, &agent)));
        };
        let group = group.cast_signed();
        if group == shell {
            return Err(Reply::refused(Unrestartable::PanesOwn.said(name, &agent)));
        }
        if terminal.io.discards().is_restarting() {
            return Err(Reply::refused(format!("pane {name}'s agent is already restarting")));
        }
        let mut variables: Vec<(&str, &str)> =
            restart.env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        variables.sort_unstable();
        if let Some(fault) =
            variables.iter().find_map(|&(name, value)| restart::variable_fault(name, value))
        {
            return Err(Reply::refused(fault));
        }
        let shell_path = self.settings.shell.as_ref().and_then(|shell| shell.command.as_deref());
        let shell_path = pty::shell(shell_path, &self.inherited);
        let env = persist::Environment(restart.env.clone().into_iter().collect());
        let runnable = resume.runnable(name, Path::new(&pane.record.directory));
        let line = persist::Resume { env: env.clone(), ..runnable }.line(&shell_path);
        log::info(
            "daemon.pane.restarting",
            fields! {
                "pane" => name,
                "agent" => agent,
                "session" => session,
                "flags" => flag_names(resume.command.get(1..).unwrap_or_default()),
                "env" => variables.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(","),
            },
        );
        Ok(Restarting {
            pane: name.clone(),
            program: agent,
            session,
            line,
            env,
            target: restart::Live { io: Arc::clone(&terminal.io), group, shell },
        })
    }

    /// Whether any line is still to be typed at an agent's prompt - a pane's name for its
    /// session, or a compaction - which keeps the doorbell's thread looking.
    pub(crate) fn wants_typing(&self) -> bool {
        self.wants_session_names()
            || self.panes.iter().filter_map(|pane| pane.body.terminal()).any(|terminal| {
                terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds()
            })
    }

    /// The compaction line numbered `serial`, if it is still wanted of `pane` as the pane's
    /// record now stands: the first of the three steps a line is typed in. The caller then
    /// records the line as started, with no lock held, and types it with
    /// [`Self::compaction_dispatching`].
    pub(crate) fn compaction_starting(
        &mut self,
        pane: &str,
        serial: u64,
    ) -> Option<compaction::Starting> {
        let index = self.pane_index(pane)?;
        self.pending_changed(index);
        let terminal = self.panes[index].body.terminal()?;
        terminal.compaction.starting(serial, std::time::Instant::now())
    }

    /// Types the compaction line numbered `serial` with `type_it` while it is still wanted, the
    /// pane's record held to what it expects once more, and marks it typed once the pane has
    /// taken it.
    pub(crate) fn compaction_dispatching(
        &mut self,
        pane: &str,
        serial: u64,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        if self.compaction_starting(pane, serial).is_none() {
            return Dispatched::NotWanted;
        }
        let Some(index) = self.pane_index(pane) else { return Dispatched::NotWanted };
        let expect = self.compaction_expect(pane, serial).unwrap_or_default();
        if let Err(word) = self.episodes_hold(index, &expect) {
            self.compaction_failed(pane, serial, word);
            return Dispatched::NotWanted;
        }
        let generation = self.panes[index].record.context_generation;
        let Some(terminal) = self.panes[index].body.terminal_mut() else {
            return Dispatched::NotWanted;
        };
        let typed = Dispatched::typed_if(type_it());
        if typed == Dispatched::Typed {
            terminal.compaction.dispatched(serial, generation);
        }
        typed
    }

    /// Whether pane `index` is in each episode `expect` names by number and in none it expects
    /// absent, by the pane's record brought up to date first. The caller holds the lock it types
    /// under, so an episode cannot change between this check and the write.
    fn episodes_hold(&mut self, index: usize, expect: &Expect) -> Result<(), GuardWord> {
        let numbered = expect.of_the_numbered_episodes();
        if numbered.episodes.is_empty() {
            return Ok(());
        }
        let manifests = self.detecting.manifests();
        let pane = &mut self.panes[index];
        let before = (pane.record.episodes(), pane.record.state_since_ms);
        sync_episodes(pane, manifests.as_deref(), state_since::now_ms());
        let record = pane.record.clone();
        if (record.episodes(), record.state_since_ms) != before {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record.clone()) }));
        }
        let seen = crate::plugins::plugin_pane(&record, &self.api.source(), "", false);
        numbered.check(&muster_lua::host::pane_facts(&seen))
    }

    /// The compaction line numbered `serial` is not typed: its pane stopped being as it expected
    /// in `word`, a fact the pane's record does not hold.
    pub(crate) fn compaction_failed(&mut self, pane: &str, serial: u64, word: GuardWord) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.compaction.fail(serial, word);
            self.pending_changed(index);
        }
    }

    /// What the compaction line numbered `serial` expects of `pane`, if it is still queued.
    pub(crate) fn compaction_expect(&self, pane: &str, serial: u64) -> Option<Expect> {
        self.find_terminal(pane)?.compaction.expect_of(serial)
    }

    /// Whether Return may be pressed again for the compaction line numbered `serial`, left in
    /// `pane`'s prompt. `held` says whether the facts the pane's record does not hold are still
    /// as the line expected. A line that may not be pressed is ended here.
    pub(crate) fn compaction_may_press(&mut self, pane: &str, serial: u64, held: bool) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let changed = &mut self.panes[index];
        let facts = record_facts(&changed.record);
        let generation = changed.record.context_generation;
        let Some(terminal) = changed.body.terminal_mut() else { return false };
        let may = terminal.compaction.may_press(serial, &facts, generation, held);
        self.pending_changed(index);
        may
    }

    /// The line numbered `serial` of the compaction in `pane` was typed into its agent and taken.
    pub(crate) fn compaction_taken(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.compaction.taken(serial);
            self.pending_changed(index);
        }
    }

    /// Typing the line numbered `serial` of the compaction in `pane` was given up; says the
    /// prompt that went with it, if a compaction given up had one.
    pub(crate) fn compaction_given_up(&mut self, pane: &str, serial: u64) -> Option<String> {
        let index = self.pane_index(pane)?;
        let dropped = self.panes[index].body.terminal_mut()?.compaction.given_up(serial);
        self.pending_changed(index);
        dropped
    }

    /// Gives up each compaction, clear and prompt past its time that the typist does not hold
    /// already, and says when the next of those left runs out.
    pub(crate) fn give_up_compactions(
        &mut self,
        now: std::time::Instant,
        typing: &HashSet<String>,
    ) -> Option<std::time::Instant> {
        let mut next: Option<std::time::Instant> = None;
        let mut ended = Vec::new();
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let typed = typing.contains(&pane.record.pane);
            let Some(terminal) = pane.body.terminal_mut() else { continue };
            if terminal.compaction.pending() == Pending::Nothing {
                continue;
            }
            let due = terminal.compaction.expire(now, typed);
            if terminal.compaction.pending() == Pending::Nothing {
                ended.push(index);
            }
            next = match (next, due) {
                (Some(next), Some(due)) => Some(next.min(due)),
                (next, due) => next.or(due),
            };
        }
        for index in ended {
            self.pending_changed(index);
        }
        next
    }

    /// Hands on what became of the compactions and clears asked of `pane` as verbs: to the
    /// record of each verb, and to the log.
    fn verb_events(&self, pane: &str, events: Vec<compaction::Event>) {
        for event in events {
            match event {
                compaction::Event::LineTaken(use_id) => self.verbs.line_taken(use_id),
                compaction::Event::Ended(use_id, ending) => {
                    log::info(
                        "daemon.compact.ended",
                        fields! {
                            "pane" => pane,
                            "use" => use_id.0,
                            "step" => ending.step.as_str(),
                            "outcome" => ending.outcome.as_str(),
                            "reason" => ending.reason.map(muster_verbs::Reason::as_str).unwrap_or_default(),
                        },
                    );
                    self.verbs.ended(use_id, ending);
                }
            }
        }
    }

    /// Queues a line asked to be typed at `pane`'s agent's prompt once it is ready, checking
    /// every guard about the pane's own record against the pane as it is now.
    pub(crate) fn ask_ready_line(
        &mut self,
        pane: &str,
        asked: ready_line::Asked,
        unless_pending: bool,
    ) -> Result<(), Refused> {
        let index = self.typed_index(pane)?;
        let record = &self.panes[index].record;
        let Some(agent) = record.harness.clone() else {
            return Err(Refused::said(
                "no_agent",
                format!(
                    "pane {pane} runs no agent Muster recognizes, so nothing reads a line there"
                ),
            ));
        };
        let reads = self
            .detecting
            .manifests()
            .is_some_and(|manifests| manifests.reads_prompt(&muster_detect::Agent::new(&agent)));
        if !reads {
            return Err(Refused::said(
                "cannot",
                format!(
                    "{agent}'s manifest cannot read its prompt, so Muster cannot tell when to type \
                     into pane {pane}"
                ),
            ));
        }
        expect_holds(record, &asked.expect)?;
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        if unless_pending
            && (terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds())
        {
            return Err(Refused::guard(
                GuardWord::Pending,
                format!("pane {pane} already has a line, or a compaction, waiting to be typed"),
            ));
        }
        if !terminal.ready.ask(asked) {
            return Err(Refused::said(
                "pending",
                format!("pending: pane {pane} already has a line waiting to be typed"),
            ));
        }
        log::info("plugin.line.asked", fields! { "pane" => pane, "agent" => agent });
        self.pending_changed(index);
        Ok(())
    }

    /// Whether `pane` has a compaction, a clear, the prompt after one or a line waiting to be
    /// typed, which `unless = pending` refuses a verb for.
    pub(crate) fn has_pending(&self, pane: &str) -> bool {
        self.find_terminal(pane).is_some_and(|terminal| {
            terminal.compaction.pending() != Pending::Nothing || terminal.ready.holds()
        })
    }

    /// Whether this daemon runs `pane`.
    pub(crate) fn runs(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some()
    }

    /// The guard facts and episodes of an open pane.
    pub(crate) fn guard_facts(&self, pane: &str) -> Option<PaneFacts> {
        Some(close_facts(&self.panes[self.pane_index(pane)?].record))
    }

    /// Whether nothing about `pane` may interrupt the person: it is quiet, and no helper, whose
    /// notices the person still gets.
    pub(crate) fn keeps_from_person(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some_and(|index| {
            let record = &self.panes[index].record;
            record.quiet && record.maker.is_none()
        })
    }

    /// Claims a dialog's notice until the post answers.
    pub(crate) fn claim_person_notice(
        &mut self,
        pane: &str,
        block: Option<u64>,
    ) -> Result<Option<BlockNoticeClaim>, Refused> {
        let index = self.terminal_index(pane).map_err(|reply| Refused::of("no_pane", reply))?;
        let record = &self.panes[index].record;
        if self.keeps_from_person(pane) {
            return Err(Refused::said(
                "quiet",
                format!("quiet: pane {pane} is quiet, so nothing about it interrupts the person"),
            ));
        }
        let Some(number) = block else { return Ok(None) };
        let at_block = record.block.is_some_and(|block| block.number == number);
        let Some(dialog) = self.panes[index].dialog().filter(|_| at_block) else {
            return Err(Refused::said(
                "block_changed",
                format!("block_changed: pane {pane} is no longer at the dialog it reached then"),
            ));
        };
        let pane_serial = self.panes[index].serial;
        let terminal = self.panes[index].body.terminal_mut().expect("request checked terminal");
        match dialog.notice {
            BlockNotice::Posted => Err(Refused::said(
                "already_told",
                format!("already_told: the person was told of pane {pane}'s dialog already"),
            )),
            BlockNotice::Pending(_) => Err(Refused::said(
                "busy",
                format!("busy: pane {pane}'s dialog notice is waiting for its group's home"),
            )),
            BlockNotice::Unsent => {
                let claim = BlockNoticeClaim { pane_serial, block_number: number };
                terminal.block = Some(Block { notice: BlockNotice::Pending(claim), ..dialog });
                Ok(Some(claim))
            }
        }
    }

    /// Records the answer to the post that claimed this dialog.
    pub(crate) fn finish_person_notice(
        &mut self,
        pane: &str,
        claim: BlockNoticeClaim,
        posted: bool,
    ) {
        if let Some(terminal) = self.terminal_mut(pane)
            && let Some(block) = &mut terminal.block
            && block.notice == BlockNotice::Pending(claim)
        {
            block.notice = if posted { BlockNotice::Posted } else { BlockNotice::Unsent };
        }
    }

    /// The ready line numbered `serial`, if it still waits for `pane` as the pane's record now
    /// stands and is in time: the first of the three steps a line is typed in, as
    /// [`Self::compaction_starting`] is.
    pub(crate) fn ready_line_starting(
        &mut self,
        pane: &str,
        serial: u64,
    ) -> Option<compaction::Starting> {
        let index = self.pane_index(pane)?;
        self.pending_changed(index);
        let terminal = self.panes[index].body.terminal()?;
        terminal.ready.starting(serial, std::time::Instant::now())
    }

    /// Types the ready line numbered `serial` with `type_it` while it is still wanted and in
    /// time, the pane's record held to what it expects once more, and marks it typed once the
    /// pane has taken it.
    pub(crate) fn ready_line_dispatching(
        &mut self,
        pane: &str,
        serial: u64,
        type_it: &mut dyn FnMut() -> bool,
    ) -> Dispatched {
        if self.ready_line_starting(pane, serial).is_none() {
            return Dispatched::NotWanted;
        }
        let expect = self.ready_line_expect(pane, serial).unwrap_or_default();
        if let Some(index) = self.pane_index(pane)
            && let Err(word) = self.episodes_hold(index, &expect)
        {
            self.ready_line_failed(pane, serial, word);
            return Dispatched::NotWanted;
        }
        let Some(terminal) = self.terminal_mut(pane) else { return Dispatched::NotWanted };
        let typed = Dispatched::typed_if(type_it());
        if typed == Dispatched::Typed {
            terminal.ready.dispatched(serial);
        }
        typed
    }

    /// The ready line numbered `serial` is not typed: its pane stopped being as it expected in
    /// `word`, a fact the pane's record does not hold.
    pub(crate) fn ready_line_failed(&mut self, pane: &str, serial: u64, word: GuardWord) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.fail(serial, word);
            self.pending_changed(index);
        }
    }

    /// What the ready line numbered `serial` expects of `pane`, if it is still queued.
    pub(crate) fn ready_line_expect(&self, pane: &str, serial: u64) -> Option<Expect> {
        self.find_terminal(pane)?.ready.expect_of(serial)
    }

    /// Whether Return may be pressed again for the ready line numbered `serial`, left in
    /// `pane`'s prompt, as [`Self::compaction_may_press`] says for a compaction.
    pub(crate) fn ready_line_may_press(&mut self, pane: &str, serial: u64, held: bool) -> bool {
        let Some(index) = self.pane_index(pane) else { return false };
        let facts = record_facts(&self.panes[index].record);
        let Some(terminal) = self.panes[index].body.terminal_mut() else { return false };
        let may = terminal.ready.may_press(serial, &facts, held);
        self.pending_changed(index);
        may
    }

    /// The ready line numbered `serial` was typed into `pane`'s agent and taken.
    pub(crate) fn ready_line_taken(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.taken(serial);
            self.pending_changed(index);
        }
    }

    /// Typing the ready line numbered `serial` into `pane` was given up.
    pub(crate) fn ready_line_given_up(&mut self, pane: &str, serial: u64) {
        if let Some(index) = self.pane_index(pane)
            && let Some(terminal) = self.panes[index].body.terminal_mut()
        {
            terminal.ready.given_up(serial);
            self.pending_changed(index);
        }
    }

    /// Gives up each ready line past its time that the typist does not hold already, and says
    /// when the next of those left runs out.
    pub(crate) fn give_up_ready_lines(
        &mut self,
        now: std::time::Instant,
        typing: &HashSet<String>,
    ) -> Option<std::time::Instant> {
        let mut changed = Vec::new();
        let mut next = None;
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let typed = typing.contains(&pane.record.pane);
            if let Some(terminal) = pane.body.terminal_mut() {
                if terminal.ready.expire(now, typed) {
                    changed.push(index);
                }
                if let Some(due) = terminal.ready.give_up_at().filter(|_| !typed) {
                    next = Some(next.map_or(due, |next: std::time::Instant| next.min(due)));
                }
            }
        }
        for index in changed {
            self.pending_changed(index);
        }
        next
    }

    fn ready_lines_ended(&self, pane: &str, ended: Vec<ready_line::Ended>) {
        for ended in ended {
            log::info(
                "plugin.line.ended",
                fields! {
                    "pane" => pane,
                    "use" => ended.use_id.0,
                    "outcome" => ended.ending.outcome.as_str(),
                    "reason" => ended.ending.reason.map(muster_verbs::Reason::as_str).unwrap_or_default(),
                },
            );
            self.verbs.ended(ended.use_id, ended.ending);
        }
    }

    /// Whether a pane's name is typed into its agent's session (`SetNameSessions`).
    pub(crate) fn names_sessions(&self) -> bool {
        self.settings.name_sessions.unwrap_or(true)
    }

    fn set_scroll_multiplier(&mut self, multiplier: f64) -> Reply {
        if !multiplier.is_finite() || multiplier <= 0.0 {
            return Reply::refused(format!(
                "a scroll multiplier is finite and above zero, and this one is {multiplier}"
            ));
        }
        if self.settings.scroll_multiplier.unwrap_or(1.0).to_bits() == multiplier.to_bits() {
            return Reply::already();
        }
        self.settings.scroll_multiplier = Some(multiplier);
        self.resettle();
        self.settings_changed()
    }

    fn set_cursor(&mut self, set: proto::SetCursor) -> Reply {
        let Some(cursor) = set.cursor else {
            return Reply::refused("the request carries no cursor");
        };
        if self.settings.cursor.as_ref() == Some(&cursor) {
            return Reply::already();
        }
        self.settings.cursor = Some(cursor);
        self.settings_changed()
    }

    fn settings_changed(&mut self) -> Reply {
        let settings = self.settings.clone();
        self.emit(Payload::SettingsChanged(proto::SettingsChanged { settings: Some(settings) }));
        Reply::done()
    }

    /// Has the manifests loaded again with the app's, with the session unlocked
    /// ([`Loading::load`]), then finished by [`Session::manifests_loaded`].
    pub(crate) fn send_manifests(&mut self, sent: proto::SendManifests) -> Handled {
        self.manifest_loads += 1;
        Handled::Manifests(Box::new(Loading {
            detecting: Arc::clone(&self.detecting),
            app: sent
                .manifests
                .into_iter()
                .map(|manifest| (manifest.agent, manifest.toml))
                .collect(),
            load: self.manifest_loads,
        }))
    }

    /// Puts loaded manifests in use, and starts detection over in the panes whose agent is
    /// detected differently now. A pane whose agent's manifest is unchanged keeps its state:
    /// the app sends its manifests on every connect, and starting every pane over would publish
    /// each working agent unknown through a startup grace, then working again.
    pub(crate) fn manifests_loaded(&mut self, loading: Loading, loaded: Loaded) -> Reply {
        if loading.load < self.manifests_adopted {
            // A later send already put its manifests in use, and they supersede these: nothing
            // this send asked for was put in use.
            return Reply::already();
        }
        self.manifests_adopted = loading.load;
        let changed = self.detecting.adopt(loaded);
        self.refresh_manifest_capabilities();
        self.say_whose_silence_has_an_adapter();
        self.plugins.settings_changed();
        let unchanged = changed.is_empty() && loading.app == self.app_manifests;
        self.app_manifests = loading.app;
        if unchanged {
            return Reply::already();
        }
        for pane in &self.panes {
            // A pane with no agent may be running one that only a new manifest names, and its
            // foreground may never change to prompt another probe. Starting it over costs it
            // nothing, since it publishes only what differs.
            let reset = match &pane.record.harness {
                Some(agent) => changed.iter().any(|changed| changed.id() == agent),
                None => !changed.is_empty(),
            };
            if reset && let Some(terminal) = pane.body.terminal() {
                terminal.io.reset_detection();
            }
        }
        Reply::done()
    }

    /// A manifest can change a capability even when detection publishes the same agent state.
    fn refresh_manifest_capabilities(&mut self) {
        let manifests = self.detecting.manifests();
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            let agent = pane.record.harness.as_deref();
            if let Some(terminal) = pane.body.terminal() {
                terminal.io.harness_resume(harness_has_resume(manifests.as_deref(), agent));
            }
            let compacts = agent_compacts(manifests.as_deref(), agent);
            let clears = agent_clears(manifests.as_deref(), agent);
            let trusts = agent_trusts_osc_7501(manifests.as_deref(), agent);
            if (pane.record.agent_compacts, pane.record.agent_clears, pane.record.trust_osc_7501)
                != (compacts, clears, trusts)
            {
                pane.record.agent_compacts = compacts;
                pane.record.agent_clears = clears;
                pane.record.trust_osc_7501 = trusts;
                changed.push(pane.record.clone());
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        for index in 0..self.panes.len() {
            self.refresh_compaction(index);
        }
    }

    /// Says again of every pane whose agent ended a turn without reporting whether its harness
    /// has an adapter: a harness directory saved or removed can give it one or take it away, and
    /// a pane taken over from an older daemon arrives with that daemon's word for it. Nothing
    /// changes before the first manifests are in use, which would say no harness has one.
    pub(crate) fn say_whose_silence_has_an_adapter(&mut self) {
        let Some(manifests) = self.detecting.manifests() else { return };
        let mut changed = Vec::new();
        for pane in &mut self.panes {
            let said = pane.record.adapter();
            if matches!(said, proto::Adapter::Silent | proto::Adapter::None) {
                let now = silence(pane.record.harness.as_deref(), Some(&*manifests));
                if now != said {
                    pane.record.set_adapter(now);
                    changed.push(pane.record.clone());
                }
            }
        }
        for record in changed {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
    }

    // -----------------------------------------------------------------------------------------
    // Persistence

    /// What a restart needs of the session now, unless the daemon has begun to stop: then the
    /// session is being closed, and what it held was handed to the persister first
    /// ([`Session::close_everything`]).
    pub(crate) fn saved_unless_stopping(&self) -> Option<persist::State> {
        (!self.stopping).then(|| self.saved())
    }

    /// What the state file holds of the session now: [`Session::persisted`], and for a pane whose
    /// agent has just left, the resume it had ([`RESUME_KEPT_AFTER_AGENT_LEFT`]).
    fn saved(&self) -> persist::State {
        let mut state = self.persisted();
        for (saved, pane) in state.panes.iter_mut().zip(&self.panes) {
            let left = pane.body.terminal().and_then(|terminal| terminal.resume_left.as_ref());
            if let Some(left) =
                left.filter(|_| saved.resume.is_none() && saved.program_resume.is_none())
            {
                saved.resume = Some(left.resume.clone());
            }
            if saved.resume.is_some() {
                saved.program_resume = None;
            }
        }
        state
    }

    /// Drops each resume kept for an agent that left its pane, once its time is up at `now`, and
    /// says when the next one's is. Not while the daemon stops, which has already handed over
    /// what it leaves written down.
    pub(crate) fn drop_resumes_left(
        &mut self,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        if self.stopping {
            return None;
        }
        let mut next = None;
        let mut shown = Vec::new();
        for pane in &mut self.panes {
            let Some(terminal) = pane.body.terminal_mut() else { continue };
            if let Some(left) = terminal.resume_left.take_if(|left| left.until <= now) {
                let reason = if left.restarted { RESUME_NOT_BACK } else { RESUME_AGENT_LEFT };
                resume_dropped(&pane.record.pane, &left.resume, reason);
                if terminal.describe_session(&mut pane.record) {
                    shown.push(pane.record.clone());
                }
            } else {
                let until = terminal.resume_left.as_ref().map(|left| left.until);
                next = next.into_iter().chain(until).min();
            }
        }
        for record in shown {
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        next
    }

    /// What a restart needs of the session now.
    pub(crate) fn persisted(&self) -> persist::State {
        self.pane_state(false)
    }

    fn pane_state(&self, handoff: bool) -> persist::State {
        let mut state = persist::State {
            work_history_unreadable: false,
            reopening_work_logs: self.persister.reopening_work_logs(),
            version: 1,
            daemon: env!("CARGO_PKG_VERSION").to_string(),
            settings: self.settings.clone(),
            tabs: self.tabs.clone(),
            panes: self.panes.iter().map(|pane| saved_pane(pane, handoff)).collect(),
            released_callsigns: self.released.iter().cloned().collect(),
            pane_operations: self.pane_operations.saved(),
            closed_panes: self.remembered(state_since::now_ms()).cloned().collect(),
        };
        if handoff {
            for (saved, pane) in state.panes.iter_mut().zip(&self.panes) {
                pane.episodes.carry_posts(&mut saved.episodes);
            }
            for closed in &mut state.closed_panes {
                closed.pane.episodes.carry_posts();
            }
        }
        state.version = state.version_for_contents();
        state
    }

    fn retained_canvas_names(&self) -> Vec<String> {
        self.panes
            .iter()
            .filter(|pane| pane.body.canvas().is_some())
            .map(|pane| pane.record.pane.clone())
            .chain(
                self.remembered(state_since::now_ms())
                    .filter(|closed| closed.pane.canvas.is_some())
                    .map(|closed| closed.pane.name.clone()),
            )
            .chain(self.reserved.iter().cloned())
            .collect()
    }

    /// Checks a saved tab against what is here and reserves its names, for its panes' shells to
    /// start with the session unlocked ([`Restoring::start`]) and [`Session::restored`] to
    /// finish. A tab or pane whose name is already here - a client was quicker - is skipped.
    fn prepare_restore(
        &mut self,
        tab: Tab,
        saved: &HashMap<String, persist::Pane>,
        lost: &mut Lost,
    ) -> Option<Restoring> {
        if self.stopping {
            return None;
        }
        let taken = |session: &Session, name: &str| {
            session.reserved.contains(name)
                || session.pane_index(name).is_some()
                || session.tab_index(name).is_some()
        };
        if taken(self, &tab.name) {
            log::warn(
                "daemon.state.tab_taken",
                fields! {
                    "tab" => tab.name,
                    "impact" => "the saved tab is not brought back, since a client made one \
                                 of that name first",
                },
            );
            let panes = tab.layout.local_members();
            lost.panes.extend(
                panes.into_iter().filter(|pane| saved.contains_key(*pane)).map(str::to_string),
            );
            lost.tabs.push(tab.name);
            return None;
        }
        let mut panes = Vec::new();
        for name in tab.layout.local_members() {
            let Some(pane) = saved.get(name) else { continue };
            if taken(self, name) {
                log::warn(
                    "daemon.state.pane_taken",
                    fields! {
                        "pane" => name,
                        "impact" => "the saved pane is not brought back, since a client made \
                                     one of that name first",
                    },
                );
                lost.panes.push(name.to_string());
                continue;
            }
            // The callsign it had, unless a client's pane took it first; a state file from before
            // callsigns has none, and gets one now.
            let mut pane = pane.clone();
            let callsign = pane
                .callsign
                .take()
                .filter(|callsign| self.callsign_holder(callsign, name).is_none())
                .unwrap_or_else(|| {
                    self.draw_callsign(
                        given_name(pane.label.as_deref()),
                        pane.grid.is_some().then_some(pane.cwd.as_path()),
                        &[],
                    )
                });
            self.naming.insert(callsign.clone(), name.to_string());
            pane.callsign = Some(callsign.clone());
            if pane.grid.is_none() {
                panes.push(RestoringPane { saved: pane, terminal: None });
                continue;
            }
            let called = given_name(pane.label.as_deref()).unwrap_or(&callsign).to_string();
            let which = spawn::Which { pane: name, name: &called, callsign: &callsign };
            let shell = self.settings.shell.clone().unwrap_or_default();
            let resume = pane
                .resume
                .as_ref()
                .filter(|_| self.resumes_agents())
                .map(|resume| resume.runnable(name, &pane.cwd));
            let command = resume
                .as_ref()
                .map(|resume| resume.line(&pty::shell(shell.command.as_deref(), &self.inherited)));
            let launch = self.launch_with(&shell, which, command.as_deref(), &HashMap::new());
            let plain = self.launch_with(&shell, which, None, &HashMap::new());
            let program_resume = (pane.resume.is_none() && self.resumes_agents())
                .then(|| self.program_launch(&shell, which, pane.program_resume.as_ref()))
                .flatten();
            let fallback = proto::Shell { command: None, ..shell };
            let fallback = self.launch_with(&fallback, which, None, &HashMap::new());
            panes.push(RestoringPane {
                saved: pane,
                terminal: Some(RestoringTerminal {
                    resume,
                    program_resume,
                    launch,
                    plain,
                    fallback,
                }),
            });
        }
        self.reserved.insert(tab.name.clone());
        for pane in &panes {
            self.reserved.insert(pane.saved.name.clone());
        }
        Some(Restoring { tab, panes, home: self.home.clone() })
    }

    fn restore_canvas(
        &mut self,
        saved: &persist::Pane,
        document: std::io::Result<Document>,
    ) -> bool {
        if self.stopping {
            return false;
        }
        match document {
            Ok(document) => {
                self.open_document(
                    saved_canvas_record(saved, &document),
                    saved.hidden_from.clone(),
                );
                self.restored_from_file = true;
                true
            }
            Err(error) => {
                log::warn(
                    "daemon.canvas.not_restored",
                    fields! { "pane" => saved.name, "error" => error },
                );
                false
            }
        }
    }

    fn restore_terminal(&mut self, pane: RestoringPane, restarted: Restarted) -> bool {
        let Restarted { cwd, program, started, resumed } = restarted;
        let program = &program;
        let RestoringPane { saved, terminal } = pane;
        let name = saved.name;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                Self::could_not_start(&name, program, &cwd, &error);
                return false;
            }
        };
        if self.stopping {
            drop(started.master);
            pty::abandon(started.child.id().cast_signed());
            return false;
        }
        let resume = terminal.expect("a terminal was started").resume.filter(|_| resumed);
        let record = proto::Pane {
            pane: name.clone(),
            name: saved.label,
            color: saved.color,
            name_from_session: saved.label_from_session,
            callsign: saved.callsign,
            directory: cwd.display().to_string(),
            command: resume.as_ref().map(|resume| resume.command.join(" ")),
            quiet: saved.quiet,
            maker: saved.maker,
            maker_closed: saved.maker_closed,
            plugin_settings: persist::plugin_settings_record(&saved.plugin_settings),
            // Whatever agent comes back starts a context no plugin has judged.
            context_generation: saved.context_generation + 1,
            session: resume.as_ref().map(|resume| resume.session.clone()),
            resume: resume.as_ref().map(persist::Resume::record),
            // A resumed agent was in its state before the restart, which this daemon did not
            // see; a shell it started, it did.
            state_since_ms: resume.is_none().then(state_since::now_ms),
            // As for a new pane: what detection's first look says of a shell.
            state_source: proto::StateSource::Process.into(),
            ..proto::Pane::default()
        };
        if self
            .open(
                record,
                saved.grid.expect("the state file checked this terminal's grid"),
                started,
                program,
                Some(saved.episodes),
            )
            .is_err()
        {
            return false;
        }
        let index = self.pane_index(&name).expect("the pane just opened");
        self.panes[index].quiet_before_orphaned = saved.quiet_before_orphaned;
        self.panes[index].kept_after_maker_closed = saved.kept_after_maker_closed;
        self.panes[index].hidden_from.clone_from(&saved.hidden_from);
        if let Some(resume) = resume {
            Self::resumed(&name, &resume);
            let index = self.pane_index(&name).expect("the pane just opened");
            let terminal =
                self.panes[index].body.terminal_mut().expect("just opened a terminal pane");
            terminal.session_id = Some(resume.session.clone());
            terminal.restart_env.clone_from(&resume.env);
            terminal.resume = Some(resume);
        }
        self.restored_from_file = true;
        true
    }

    /// Finishes restoring a tab once its panes' shells have started, or failed to. The tab
    /// comes back with the panes that did.
    fn restored(&mut self, restoring: Restoring, started: Vec<RestoredBody>, lost: &mut Lost) {
        let Restoring { tab, panes, .. } = restoring;
        self.reserved.remove(&tab.name);
        for pane in &panes {
            self.reserved.remove(&pane.saved.name);
            self.naming.retain(|_, restoring| *restoring != pane.saved.name);
        }
        let mut back = HashSet::new();
        for (pane, started) in panes.into_iter().zip(started) {
            let name = pane.saved.name.clone();
            let restored = match started {
                RestoredBody::Canvas(document) => self.restore_canvas(&pane.saved, document),
                RestoredBody::Conversation => {
                    if self.stopping {
                        false
                    } else {
                        self.open_document(
                            saved_conversation_record(&pane.saved),
                            pane.saved.hidden_from,
                        );
                        self.restored_from_file = true;
                        true
                    }
                }
                RestoredBody::Terminal(restarted) => self.restore_terminal(pane, restarted),
            };
            if restored {
                back.insert(name);
            } else {
                lost.panes.push(name);
            }
        }
        if self.stopping {
            return;
        }
        let mut tab = tab;
        let gone: Vec<String> = tab
            .layout
            .local_members()
            .into_iter()
            .filter(|pane| !back.contains(*pane))
            .map(str::to_string)
            .collect();
        for pane in &gone {
            tab.layout.remove(pane);
        }
        if tab.layout.local_members().is_empty() {
            log::warn(
                "daemon.state.tab_lost",
                fields! {
                    "tab" => tab.name,
                    "impact" => "none of the saved tab's panes started, so it is not brought back",
                    "check" => "the daemon.pane.not_started records before this one",
                },
            );
            lost.tabs.push(tab.name);
            return;
        }
        tab.zoomed = tab.zoomed.filter(|pane| tab.layout.has_tile(pane));
        let record = tab.record();
        self.tabs.push(tab);
        self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
    }

    /// Says which pane came back running its agent's session: the program, the session, and
    /// which flags went along by name. Never a flag's value or the command as typed - a carried
    /// `--settings` or `--append-system-prompt` can hold a secret, and what somebody typed stays
    /// out of the run log. The pane's own record carries the whole command, for its owner.
    fn resumed(pane: &str, resume: &persist::Resume) {
        let (program, arguments) = resume.command.split_first().unzip();
        let arguments = arguments.unwrap_or_default();
        log::info(
            "daemon.state.resumed",
            fields! {
                "pane" => pane,
                "agent" => resume.agent,
                "session" => resume.session,
                "program" => program.map(String::as_str).unwrap_or_default(),
                "arguments" => arguments.len(),
                "flags" => flag_names(arguments),
                "carried" => resume.uncarried.is_none(),
            },
        );
    }

    // -----------------------------------------------------------------------------------------
    // Handoff (MIP-3 section 10)

    /// Checks the daemon can be replaced now, and names the program to replace it with. The
    /// handoff runs with the session unlocked ([`crate::handoff::hand_over`]), and marks the
    /// session with [`Session::begin_replacing`] once the program has answered.
    fn replace(&mut self, replace: session_request::Replace) -> Handled {
        if let Some(why) = self.cannot_replace() {
            return Handled::Reply(Reply::refused(why));
        }
        let Some(program) = replace.program.map(PathBuf::from).or_else(|| self.executable.clone())
        else {
            return Handled::Reply(Reply::refused(
                "this daemon could not find its own executable; name the program to replace it with",
            ));
        };
        Handled::Replace(Box::new(Replacement { program, data: replace.data.map(PathBuf::from) }))
    }

    /// Checks again that the daemon can be replaced, since the session was unlocked while the
    /// program was asked its version, and marks it as being replaced: from here a request that
    /// changes anything is refused, so what is handed over is what the session holds.
    pub(crate) fn begin_replacing(&mut self) -> Result<(), &'static str> {
        if let Some(why) = self.cannot_replace() {
            return Err(why);
        }
        self.replacing = Replacing::Underway;
        Ok(())
    }

    fn cannot_replace(&self) -> Option<&'static str> {
        if self.stopping {
            Some("the daemon is stopping")
        } else if self.restoring {
            Some("the daemon is still bringing back its saved tabs; ask again once it has")
        } else if self.replacing != Replacing::No {
            Some("the daemon is already being replaced")
        } else {
            None
        }
    }

    pub(crate) fn log(&self) -> Option<Arc<DaemonLog>> {
        self.log.clone()
    }

    /// What a handoff sends.
    pub(crate) fn handing(&self) -> Handing {
        Handing {
            state: self.persisted(),
            app_manifests: self.app_manifests.clone(),
            panes: self
                .panes
                .iter()
                .filter_map(|pane| {
                    let terminal = pane.body.terminal()?;
                    Some(HandedPane {
                        record: live_record(pane),
                        process: terminal.process(),
                        io: Arc::clone(&terminal.io),
                        turns: terminal.turns,
                        session_id: terminal.session_id.clone(),
                        block: pane.dialog(),
                        work_before_turn: pane.episodes.work_before_turn,
                        delegations: self.delegations.export_pane(&pane.record.pane),
                    })
                })
                .collect(),
            canvases: self
                .panes
                .iter()
                .filter_map(|pane| {
                    pane.body.canvas().map(|canvas| HandedCanvas {
                        record: pane.record.clone(),
                        canvas: Arc::clone(canvas),
                    })
                })
                .collect(),
            conversations: self
                .panes
                .iter()
                .filter(|pane| matches!(pane.body, PaneBody::Conversation))
                .map(|pane| pane.record.clone())
                .collect(),
            persister: Arc::clone(&self.persister),
            log: self.log.clone(),
        }
    }

    /// Takes what [`Session::handing`] captured again, once every pane's reader is held and
    /// what they reported before is applied: nothing about a pane changes after this. Fails
    /// when the panes are no longer the ones captured: a pane that ended since is in no tab of
    /// the state, and one made since was never held.
    pub(crate) fn recapture(&self, handing: &mut Handing) -> Result<(), String> {
        for handed in &mut handing.panes {
            let Some(pane) = self.panes.iter().find(|pane| {
                pane.body.terminal().is_some_and(|terminal| Arc::ptr_eq(&terminal.io, &handed.io))
            }) else {
                return Err(format!("pane {} ended during the handoff", handed.record.pane));
            };
            handed.record = live_record(pane);
            handed.work_before_turn = pane.episodes.work_before_turn;
            handed.delegations = self.delegations.export_pane(&pane.record.pane);
        }
        for handed in &mut handing.canvases {
            let Some(pane) = self.panes.iter().find(|pane| {
                pane.body.canvas().is_some_and(|canvas| Arc::ptr_eq(canvas, &handed.canvas))
            }) else {
                return Err(format!("canvas {} closed during the handoff", handed.record.pane));
            };
            handed.record = pane.record.clone();
        }
        if let Some(made) = self.panes.iter().find(|pane| match &pane.body {
            PaneBody::Terminal(terminal) => {
                !handing.panes.iter().any(|handed| Arc::ptr_eq(&terminal.io, &handed.io))
            }
            PaneBody::Canvas(canvas) => {
                !handing.canvases.iter().any(|handed| Arc::ptr_eq(canvas, &handed.canvas))
            }
            PaneBody::Conversation => !handing.conversations.contains(&pane.record),
        }) {
            return Err(format!("pane {} was made during the handoff", made.record.pane));
        }
        handing.state = self.pane_state(true);
        Ok(())
    }

    pub(crate) fn reports(&self) -> Reports {
        self.reports.clone()
    }

    /// The new daemon serves: subscribers are told, and are handed back to have what they were
    /// sent written before the daemon exits.
    pub(crate) fn replaced(&mut self, pid: u32, daemon_version: String) -> Vec<Outbox> {
        self.replacing = Replacing::HandedOff;
        self.deferred_verb_endings.clear();
        self.emit(Payload::Replaced(proto::Replaced { pid, daemon_version }));
        self.subscribers.clone()
    }

    /// The handoff failed, and this daemon goes on as it was. True when a stop was asked for
    /// while it ran, which is the caller's to carry out now.
    pub(crate) fn not_replaced(&mut self) -> bool {
        self.replacing = Replacing::No;
        for (pane, events, ready) in std::mem::take(&mut self.deferred_verb_endings) {
            self.verb_events(&pane, events);
            self.ready_lines_ended(&pane, ready);
        }
        std::mem::take(&mut self.stop_deferred)
    }

    /// Stops the daemon unless a handoff has begun. Checked and done in one hold, so a handoff
    /// cannot begin in between: it is refused once the daemon is stopping. While one is under
    /// way, closing a pane would end a process the new daemon may already hold.
    pub(crate) fn stop_unless_replacing(&mut self) -> Stopping {
        match self.replacing {
            Replacing::No => {
                self.close_everything();
                Stopping::Now
            }
            Replacing::Underway => {
                if !self.stop_deferred {
                    log::info(
                        "daemon.stop.deferred",
                        fields! {
                            "why" => "a handoff is under way",
                            "impact" => "if it succeeds this daemon exits and the new one serves \
                                         every pane; if it fails this daemon stops as asked",
                        },
                    );
                }
                self.stop_deferred = true;
                Stopping::Deferred
            }
            Replacing::HandedOff => Stopping::HandedOff,
        }
    }

    /// Takes over a pane from the daemon this one replaces. Its terminal is rebuilt from
    /// `replay` with whatever parsing it asked for thrown away: a replay can provoke a reply of
    /// its own, and none of that belongs on the pane's input. Its reader starts held, and reads
    /// nothing until [`Session::release_readers`].
    pub(crate) fn adopt(
        &mut self,
        mut record: proto::Pane,
        grid: Grid,
        master: OwnedFd,
        process: Option<i32>,
        replay: &[u8],
        resuming: Resuming<'_>,
    ) -> Result<(), String> {
        record.kind = Some(proto::pane::Kind::Terminal(proto::Terminal {}));
        let mut screen = Screen::new(grid, &self.settled).map_err(|error| error.to_string())?;
        drop(screen.output(replay));
        screen.replayed_from(resuming.oldest_row);
        screen.program_status = crate::program_status::Statuses::restore(
            &record.program_status,
            resuming.program_status_group,
        );
        record.prompt_covered_by = None;
        record.session_transcript =
            record.session_transcript.take().filter(|_| record.harness.is_some()).and_then(
                |said| facts::session_transcript(said, resuming.session_id, &record.directory),
            );
        // A daemon from before words hands its panes over with none.
        if record.callsign.is_none() {
            let besides = given_name(record.name.as_deref());
            record.callsign =
                Some(self.draw_callsign(besides, Some(Path::new(&record.directory)), &[]));
        }
        self.next_serial += 1;
        let (program_resume, osc_framing) = match resuming.program_resume {
            Some(carried) => {
                let live = carried
                    .live
                    .as_ref()
                    .and_then(program_resume::Live::adopted)
                    .ok_or("a pane's live program resume is invalid")?;
                let framing = carried
                    .framing
                    .as_ref()
                    .and_then(|framing| {
                        u8::try_from(framing.state).ok().and_then(|state| {
                            muster_detect::OscFraming::from_parts(state, framing.body.clone())
                        })
                    })
                    .ok_or("a pane's program resume framing is invalid")?;
                (live, framing)
            }
            None => (program_resume::Live::default(), muster_detect::OscFraming::default()),
        };
        let watching = Watching {
            ended: &self.ended,
            reports: &self.reports,
            host: &self.host,
            detecting: &self.detecting,
            persister: &self.persister,
            held: true,
            detection: resuming.detection,
            turns: resuming.turns,
            resume_policy: &self.resume_policy,
            program_resume,
            pending_resume: resuming.pending_resume,
            osc_framing,
        };
        let name = record.pane.clone();
        let mut pane = Pane::start(
            record,
            self.next_serial,
            master,
            screen,
            grid,
            process.map(Process::Adopted),
            watching,
        )
        .map_err(|error| format!("pane {name}: {error}"))?;
        let terminal = pane.body.terminal_mut().expect("just adopted a terminal pane");
        if resuming.resume.is_some()
            || harness_has_resume(
                self.detecting.manifests().as_deref(),
                pane.record.harness.as_deref(),
            )
        {
            terminal.io.harness_resume(true);
        }
        terminal.session_id = resuming.session_id.map(str::to_string);
        terminal.resume = resuming.resume.cloned();
        if let Some(resume) = resuming.resume {
            terminal.restart_env.clone_from(&resume.env);
        }
        pane.quiet_before_orphaned = resuming.quiet_before_orphaned;
        pane.kept_after_maker_closed = resuming.kept_after_maker_closed;
        pane.hidden_from = resuming.hidden_from.cloned();
        let (by, at) = resuming.turn;
        terminal.io.resume_turn(by, at);
        pane.episodes = crate::episodes::Episodes::handoff(
            resuming.episodes,
            &mut pane.record,
            terminal.io.turn_serial(),
            resuming.work_before_turn,
            state_since::now_ms(),
        );
        terminal.block = resumed_dialog(&pane.record, resuming.block);
        terminal.blocked_since_ms = terminal.block.and(pane.record.state_since_ms);
        self.delegations.adopt_pane(&name, resuming.delegations.to_vec(), pty::process_started);
        terminal.describe_session(&mut pane.record);
        self.panes.push(pane);
        Ok(())
    }

    pub(crate) fn order_handed_panes(&mut self, saved: &[persist::Pane]) {
        let by_name: HashMap<&str, usize> =
            saved.iter().enumerate().map(|(index, pane)| (pane.name.as_str(), index)).collect();
        self.panes.sort_by_key(|pane| by_name[&pane.record.pane.as_str()]);
    }

    /// The tabs of a handed-over state, every pane in them already adopted and every adopted
    /// pane in one of them: a pane in no tab could never be closed or saved.
    pub(crate) fn adopt_tabs(&mut self, tabs: Vec<Tab>) -> Result<(), String> {
        if let Some(stray) =
            in_no_tab(self.panes.iter().map(|pane| pane.record.pane.as_str()), &tabs)
        {
            return Err(format!("pane {stray} was handed over in no tab"));
        }
        for tab in tabs {
            if let Some(missing) =
                tab.layout.local_members().into_iter().find(|pane| self.pane_index(pane).is_none())
            {
                return Err(format!(
                    "tab {} holds pane {missing}, which was not handed over",
                    tab.name
                ));
            }
            self.tabs.push(tab);
        }
        // Adopted panes arrive with no event, which is where asking is otherwise worked out and
        // where the API learns of a pane, so both happen here, every tab now in place.
        let panes: Vec<String> = self.panes.iter().map(|pane| pane.record.pane.clone()).collect();
        self.api_panes_changed(&panes);
        self.reconsider_each(panes);
        Ok(())
    }

    /// Lets every adopted pane's reader go on, once the handoff has committed.
    pub(crate) fn release_readers(&self) {
        for terminal in self.panes.iter().filter_map(|pane| pane.body.terminal()) {
            terminal.io.release_reader();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Lookups

    pub(crate) fn changes_canvas(&self, service: &Service) -> bool {
        match service {
            Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::Close(close)),
            }) => self.find_pane(&close.pane).is_ok_and(|pane| pane.body.canvas().is_some()),
            Service::Tab(proto::TabRequest {
                request: Some(tab_request::Request::Close(close)),
            }) => {
                self.tab_index(&close.tab).is_some_and(|index| {
                    self.tabs[index].layout.local_members().into_iter().any(|pane| {
                        self.find_pane(pane).is_ok_and(|pane| pane.body.canvas().is_some())
                    })
                })
            }
            Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Stop(_)),
            }) => true,
            _ => false,
        }
    }

    pub(crate) fn canvas_target(&self, name: &str) -> Result<(u64, Arc<Canvas>), CanvasFailure> {
        if let Some(why) = self.unavailable() {
            return Err(CanvasFailure::unavailable(why));
        }
        let pane = self.find_pane(name).map_err(CanvasFailure::request)?;
        let canvas = pane
            .body
            .canvas()
            .ok_or_else(|| CanvasFailure::invalid(format!("pane {name} does not hold a canvas")))?;
        Ok((pane.serial, Arc::clone(canvas)))
    }

    pub(crate) fn canvas_record(&self, name: &str, serial: u64) -> Result<&proto::Canvas, Reply> {
        self.find_pane(name)
            .ok()
            .filter(|pane| pane.serial == serial)
            .and_then(|pane| pane.record.canvas())
            .ok_or_else(|| {
                Reply::not_there(format!("canvas {name} closed while the request waited"))
            })
    }

    pub(crate) fn canvas_changed(
        &mut self,
        name: &str,
        serial: u64,
        document: &Document,
    ) -> Result<(), Reply> {
        let before = self.canvas_record(name, serial)?;
        let metadata = document.metadata(before.opened_by.clone());
        if *before != metadata {
            let index = self.pane_index(name).expect("found this canvas");
            let pane = &mut self.panes[index];
            pane.record.kind = Some(proto::pane::Kind::Canvas(metadata));
            let record = pane.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        Ok(())
    }

    fn find_pane(&self, name: &str) -> Result<&Pane, Reply> {
        let index = self
            .pane_index(name)
            .ok_or_else(|| Reply::not_there(format!("no pane {name} on this daemon")))?;
        Ok(&self.panes[index])
    }

    fn need_terminal(pane: &Pane) -> Result<&TerminalPane, Reply> {
        use proto::pane::Kind;
        let name = &pane.record.pane;
        match pane.record.kind {
            Some(Kind::Terminal(_)) => pane
                .body
                .terminal()
                .ok_or_else(|| Reply::refused(format!("pane {name} has no terminal"))),
            Some(Kind::Canvas(_)) => {
                Err(Reply::refused(format!("pane {name} is a canvas and has no terminal")))
            }
            Some(Kind::Conversation(_)) => {
                Err(Reply::refused(format!("pane {name} is a conversation and has no terminal")))
            }
            None => Err(Reply::refused(format!("pane {name} has an unknown kind"))),
        }
    }

    fn terminal_index(&self, name: &str) -> Result<usize, Reply> {
        let index = self
            .pane_index(name)
            .ok_or_else(|| Reply::not_there(format!("no pane {name} on this daemon")))?;
        Self::need_terminal(&self.panes[index])?;
        Ok(index)
    }

    /// The terminal pane a verb that types names. A canvas or a conversation is a pane, and one
    /// nothing can be typed at.
    fn typed_index(&self, pane: &str) -> Result<usize, Refused> {
        let word = if self.pane_index(pane).is_some() { "cannot" } else { "no_pane" };
        self.terminal_index(pane).map_err(|reply| Refused::of(word, reply))
    }

    fn terminal_mut(&mut self, name: &str) -> Option<&mut TerminalPane> {
        let index = self.pane_index(name)?;
        self.panes[index].body.terminal_mut()
    }

    fn find_terminal(&self, name: &str) -> Option<&TerminalPane> {
        self.panes[self.pane_index(name)?].body.terminal()
    }

    /// What a stream or input connection needs of a terminal pane.
    pub(crate) fn pane_io(&self, name: &str) -> Result<Arc<PaneIo>, Reply> {
        let terminal = Self::need_terminal(self.find_pane(name)?)?;
        Ok(Arc::clone(&terminal.io))
    }

    /// Something of every pane, read with the session held, for work that goes on without it -
    /// the message service's presence (MIP-4, section 7).
    pub(crate) fn each_pane<T>(&self, view: impl Fn(&Pane) -> T) -> Vec<T> {
        self.panes.iter().map(view).collect()
    }

    pub(crate) fn has_helpers(&self) -> bool {
        self.panes.iter().any(|pane| pane.record.maker.is_some())
    }

    /// Whether any pane's name is still to be typed into its agent's session: one wanted, for an
    /// agent whose manifest says how. A named pane whose agent's harness cannot be renamed keeps
    /// its name wanted, and must not keep the doorbell's thread looking.
    pub(crate) fn wants_session_names(&self) -> bool {
        if !self.names_sessions() {
            return false;
        }
        let Some(manifests) = self.detecting.manifests() else { return false };
        self.panes.iter().any(|pane| {
            let Some(terminal) = pane.body.terminal() else { return false };
            let (Some(name), Some(agent)) =
                (terminal.session_name.wanted(), pane.record.harness.as_deref())
            else {
                return false;
            };
            manifests.session_rename(&muster_detect::Agent::new(agent), name).is_some()
        })
    }

    /// `name` was typed into the session of the agent in `pane`, or typing it was given up.
    pub(crate) fn session_name_typed(&mut self, pane: &str, name: &str) {
        if let Some(terminal) = self.terminal_mut(pane) {
            terminal.session_name.typed(name);
        }
    }

    /// What reads the page `read` asks for, outside the lock.
    pub(crate) fn capturing(
        &self,
        pane: &str,
        base: Option<String>,
    ) -> Result<crate::capture::Capturing, Reply> {
        let pane = self.find_pane(pane)?;
        let terminal = Self::need_terminal(pane)?;
        Ok(crate::capture::Capturing {
            io: Arc::clone(&terminal.io),
            detecting: Arc::clone(&self.detecting),
            agent: pane.record.harness.clone(),
            agent_state: pane.record.agent_state(),
            state_source: pane.record.state_source(),
            program_status: pane.record.program_status.clone(),
            base,
        })
    }

    pub(crate) fn reading(&self, read: &pane_request::Read) -> Result<Reading, Reply> {
        let pane = self.find_pane(&read.pane)?;
        let terminal = Self::need_terminal(pane).map_err(|mut refused| {
            if pane.record.canvas().is_some() {
                refused.reason.push_str(". Use `muster canvas read`.");
            }
            refused
        })?;
        Ok(Reading {
            io: Arc::clone(&terminal.io),
            first_row: read.first_row,
            rows: read.rows,
            last: read.last,
            turn: read.turn,
            prompt: read
                .prompt
                .then(|| pane.record.harness.clone())
                .flatten()
                .map(|agent| (agent, Arc::clone(&self.detecting))),
        })
    }

    /// Puts the id of the pane a report names in place of the callsign or given name it names
    /// it by, as the CLI reads a typed pane (`muster_core::pane_address`), so a reporter can say
    /// `--pane otter`. A name no pane answers to is left as it is, and the report is then refused
    /// NOT_THERE; one several answer to, or one a renamed pane gave up, is refused saying so.
    pub(crate) fn resolve_report_pane(&self, service: &mut Service) -> Result<(), Reply> {
        let Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) = service
        else {
            return Ok(());
        };
        report.pane = self.resolve_pane_name(&report.pane)?;
        Ok(())
    }

    pub(crate) fn resolve_pane_name(&self, name: &str) -> Result<String, Reply> {
        use muster_core::pane_address::{self, Address, Candidate};
        if self.pane_index(name).is_some() {
            return Ok(name.to_string());
        }
        // No machine: a report goes to the daemon holding the pane, so `otter@machine` asks
        // nothing a callsign alone does not.
        let candidates: Vec<Candidate<'_>> = self
            .panes
            .iter()
            .map(|pane| Candidate {
                pane: &pane.record.pane,
                name: pane.record.name_or_callsign(),
                callsign: pane.record.callsign.as_deref().filter(|word| !word.is_empty()),
                machine: "",
                former: &pane.record.former_names,
            })
            .collect();
        match pane_address::resolve(name, &candidates) {
            Address::Pane(id) => Ok(id),
            Address::AsTyped => Ok(name.to_string()),
            Address::Ambiguous(why) | Address::Renamed(why) => Err(Reply::refused(why)),
        }
    }

    pub(crate) fn resolve_plugin_pane(
        &self,
        name: &str,
        linked: &[(muster_api::Pane, String)],
    ) -> Result<String, Reply> {
        use muster_core::pane_address::{self, Address, Candidate};

        let local = self.panes.iter().map(|pane| Candidate {
            pane: &pane.record.pane,
            name: pane.record.name_or_callsign(),
            callsign: pane.record.callsign.as_deref(),
            machine: "local",
            former: &pane.record.former_names,
        });
        let remote = linked.iter().map(|(pane, machine)| Candidate {
            pane: &pane.pane,
            name: pane.name.as_deref(),
            callsign: pane.callsign.as_deref(),
            machine,
            former: &[],
        });
        let candidates: Vec<_> = local.chain(remote).collect();
        match pane_address::resolve(name, &candidates) {
            Address::Pane(id) => Ok(id),
            Address::AsTyped => Ok(name.to_owned()),
            Address::Ambiguous(why) | Address::Renamed(why) => Err(Reply::refused(why)),
        }
    }

    fn pane_index(&self, pane: &str) -> Option<usize> {
        self.panes.iter().position(|candidate| candidate.record.pane == pane)
    }

    /// The pane other than `except` whose callsign is `callsign` here: one open, or one starting.
    fn callsign_holder(&self, callsign: &str, except: &str) -> Option<&str> {
        self.panes
            .iter()
            .map(|pane| &pane.record)
            .find(|record| record.pane != except && record.callsign.as_deref() == Some(callsign))
            .map(|record| record.pane.as_str())
            .or_else(|| {
                self.naming.get(callsign).filter(|pane| *pane != except).map(String::as_str)
            })
    }

    /// Why a pane cannot be given `name`: another pane here has it as its callsign, which an
    /// address is matched to before any given name, so the name would never reach this pane.
    /// Given names may repeat.
    fn name_taken(&self, name: &str, except: &str) -> Option<Reply> {
        self.callsign_holder(name, except).map(|holder| callsign_held(name, holder))
    }

    /// A callsign no pane here holds or is named, nor `besides`, the name the pane is being given,
    /// nor an agent here joined messaging by: a post to it would mean both.
    ///
    /// Passed over while another is free: a word found in the pane's directory or its name, or
    /// in what any pane or tab here is called, runs in or shows, since `swan` would read as the
    /// project in a project called swan; the callsign of a pane closed recently, which a message
    /// or a person may still use for that pane; and one `elsewhere` says a pane on another of
    /// the window's machines holds, which would make the callsign mean two panes.
    fn draw_callsign(
        &self,
        besides: Option<&str>,
        cwd: Option<&Path>,
        elsewhere: &[String],
    ) -> String {
        let joined = poison::lock(&self.joined, "daemon.messages.joined");
        let mut around: Vec<String> = Vec::new();
        around.extend(besides.map(str::to_string));
        around.extend(cwd.map(|cwd| cwd.display().to_string()));
        for pane in &self.panes {
            let record = &pane.record;
            around.extend([record.directory.clone(), record.title.clone()]);
            around.extend(record.name.clone());
        }
        around.extend(self.tabs.iter().filter_map(|tab| tab.label.text.clone()));
        let around = around.join("\n").to_lowercase();
        muster_core::callsigns::draw(
            |word| {
                besides == Some(word)
                    || self.callsign_holder(word, "").is_some()
                    || self.panes.iter().any(|pane| pane.record.name.as_deref() == Some(word))
                    || joined.contains_key(word)
                    || self.closed.iter().any(|closed| {
                        closed.pane.callsign.as_deref() == Some(word)
                            || given_name(closed.pane.label.as_deref()) == Some(word)
                    })
            },
            |word| {
                around.contains(word)
                    || self.released.iter().any(|released| released == word)
                    || elsewhere.iter().any(|held| held == word)
                    || self.callsigns_elsewhere.iter().any(|held| held == word)
            },
        )
    }

    fn tab_index(&self, tab: &str) -> Option<usize> {
        self.tabs.iter().position(|candidate| candidate.name == tab)
    }

    fn tab_of(&self, pane: &str) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.layout.holds(pane))
    }
}

/// The history each pane keeps, in bytes.
fn scrollback(settings: &proto::Settings) -> usize {
    settings
        .scrollback_bytes
        .map_or(screen::DEFAULT_SCROLLBACK, |bytes| usize::try_from(bytes).unwrap_or(usize::MAX))
}

fn canonical_tab_color(mut color: proto::TabColor) -> Result<proto::TabColor, Reply> {
    color.value = parse_color(color.value.as_deref().unwrap_or("none")).map_err(Reply::refused)?;
    Ok(color)
}

/// The name somebody gave a pane, as its record reads it (`proto::Pane::name`): blank is none.
fn given_name(label: Option<&str>) -> Option<&str> {
    label.map(str::trim).filter(|label| !label.is_empty())
}

/// How many names a pane's record remembers it was given before (`Pane.former_names`).
const FORMER_LABELS: usize = 8;

/// What a report says happened to its agent's context, and what its harness calls that.
struct ContextReport {
    kind: proto::ContextChangeKind,
    id: Option<String>,
}

impl ContextReport {
    fn taken_from(report: &mut pane_request::Report) -> ContextReport {
        ContextReport { kind: report.context_change(), id: report.context_change_id.take() }
    }
}

/// Where a pane's label came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LabelFrom {
    Given,
    Session,
}

/// Gives a pane a new label, remembering the name it had before for whoever still uses it.
fn relabel(record: &mut proto::Pane, label: Option<String>, from: LabelFrom) {
    let before = given_name(record.name.as_deref()).map(str::to_string);
    record.name = label;
    let now = given_name(record.name.as_deref()).map(str::to_string);
    record.name_from_session = from == LabelFrom::Session && now.is_some();
    record.former_names.retain(|former| Some(former) != now.as_ref());
    if let Some(before) = before.filter(|before| Some(before) != now.as_ref()) {
        record.former_names.retain(|former| *former != before);
        record.former_names.push(before);
    }
    let excess = record.former_names.len().saturating_sub(FORMER_LABELS);
    record.former_names.drain(..excess);
}

/// A pane cannot be named another pane's callsign, which `--pane` and `--to` would reach first.
fn callsign_held(callsign: &str, holder: &str) -> Reply {
    Reply::refused(format!(
        "{callsign:?} is the callsign of pane {holder} on this daemon, so a pane named it could \
         never be reached by that name; choose another"
    ))
}

/// Muster's names are minted as short ASCII words (`p1w3r07bsd`). The daemon holds any name to
/// that shape, since it becomes an environment variable's value and, later, a line in a file.
pub(crate) fn valid_name(what: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!(
            "{name:?} is not a {what} name: one to 64 printable ASCII characters, no spaces"
        ));
    }
    Ok(())
}

pub(crate) fn valid_ratio(ratio: f32) -> Result<f32, String> {
    if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
        Ok(ratio)
    } else {
        Err(format!("a ratio is strictly between 0 and 1, and {ratio} is not"))
    }
}

pub(crate) fn grid(grid: proto::Grid) -> Result<Grid, String> {
    let cells = |count: u32| u16::try_from(count).ok().filter(|&count| count > 0);
    let pixels = |count: u32| u16::try_from(count).ok();
    match (cells(grid.cols), cells(grid.rows), pixels(grid.width_px), pixels(grid.height_px)) {
        (Some(cols), Some(rows), Some(width_px), Some(height_px)) => {
            Ok(Grid { cols, rows, width_px, height_px })
        }
        _ => Err(format!(
            "a grid of {}x{} cells over {}x{} pixels is not one a terminal can have",
            grid.cols, grid.rows, grid.width_px, grid.height_px
        )),
    }
}

pub(crate) fn side(side: i32) -> Option<tree::Side> {
    match proto::Side::try_from(side).ok()? {
        proto::Side::Left => Some(tree::Side::Left),
        proto::Side::Right => Some(tree::Side::Right),
        proto::Side::Up => Some(tree::Side::Up),
        proto::Side::Down => Some(tree::Side::Down),
        proto::Side::Unspecified => None,
    }
}

fn branch(branch: i32) -> Option<tree::Branch> {
    match proto::Branch::try_from(branch).ok()? {
        proto::Branch::First => Some(tree::Branch::First),
        proto::Branch::Second => Some(tree::Branch::Second),
        proto::Branch::Unspecified => None,
    }
}

pub(crate) fn node_record(node: &Node) -> proto::Node {
    let node = match node {
        Node::Pane(name) => proto::node::Node::Pane(name.clone()),
        Node::Foreign { pane, daemon } => proto::node::Node::Foreign(proto::Foreign {
            pane: pane.clone(),
            daemon: daemon.clone(),
        }),
        Node::Split { axis, ratio, first, second } => {
            proto::node::Node::Split(Box::new(proto::Split {
                axis: match axis {
                    tree::Axis::Columns => proto::Axis::Columns,
                    tree::Axis::Rows => proto::Axis::Rows,
                }
                .into(),
                ratio: *ratio,
                first: Some(Box::new(node_record(first))),
                second: Some(Box::new(node_record(second))),
            }))
        }
    };
    proto::Node { node: Some(node) }
}

/// A tree a window sent, refused when it is not one: a split with a child missing, an axis or
/// ratio no split has, or a leaf with no name.
pub(crate) fn node_from_record(node: &proto::Node) -> Result<Node, String> {
    match &node.node {
        Some(proto::node::Node::Pane(name)) => {
            valid_name("pane", name)?;
            Ok(Node::Pane(name.clone()))
        }
        Some(proto::node::Node::Foreign(foreign)) => {
            valid_name("pane", &foreign.pane)?;
            Ok(Node::Foreign { pane: foreign.pane.clone(), daemon: foreign.daemon.clone() })
        }
        Some(proto::node::Node::Split(split)) => {
            let axis = match proto::Axis::try_from(split.axis) {
                Ok(proto::Axis::Columns) => tree::Axis::Columns,
                Ok(proto::Axis::Rows) => tree::Axis::Rows,
                _ => return Err("a split's axis is neither columns nor rows".to_string()),
            };
            let ratio = valid_ratio(split.ratio)?;
            Ok(Node::Split {
                axis,
                ratio,
                first: Box::new(node_from_record(split_child(split.first.as_deref())?)?),
                second: Box::new(node_from_record(split_child(split.second.as_deref())?)?),
            })
        }
        None => Err("a node in the tree is empty".to_string()),
    }
}

fn split_child(child: Option<&proto::Node>) -> Result<&proto::Node, String> {
    child.ok_or_else(|| "a split is missing a child".to_string())
}

/// The thresholds the `compaction` plugin's settings give the pane `record` describes, and why
/// its nudge is withheld. Each is a percent, or `"none"` for off.
fn applying(
    placed: &crate::plugins::PlacedPluginSettings,
    record: &proto::Pane,
    own: &HashMap<String, String>,
    manifests: Option<&Manifests>,
) -> (muster_core::compaction::Effective, Option<Withheld>) {
    let pane = crate::plugins::PluginSettingsPane {
        own,
        ..crate::plugins::PluginSettingsPane::of(record)
    };
    let resolve =
        |key: &str| match placed.resolve_key(crate::plugins::COMPACTION, key, pane, manifests) {
            Some((value, source)) => Resolved { percent: whole_percent(&value), source },
            None => Resolved { percent: None, source: Source::Unset },
        };
    let effective = muster_core::compaction::Effective {
        compact_at: resolve("compact_at"),
        nudge_at: resolve("nudge_at"),
    };
    // A pane with no agent has nobody to nudge, which is not its harness's doing.
    let withheld = effective.nudge_withheld(record.harness.is_none() || record.agent_compacts);
    (effective, withheld)
}

/// A threshold's value as the percent it sets, or none for `"none"` and anything the plugin
/// would refuse.
/// A pane's own plugin setting the plugin running does not take: the plugin, the key, and why.
type UnusedSetting = (String, String, String);

fn whole_percent(value: &serde_json::Value) -> Option<u8> {
    // Rounded before the range is checked, as the `compaction` plugin reads it, so the two agree
    // on 0.6 and on 0.
    let percent = value.as_f64()?.round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "between 1 and 100"
    )]
    (1.0..=100.0).contains(&percent).then_some(percent as u8)
}

/// `path` as this machine names it, with its symbolic links followed. A directory that does not
/// exist yet has the part of its path that does followed, so a rule for `/tmp/scratch` written
/// before anybody makes `scratch` still holds the pane later started in `/private/tmp/scratch`.
fn physical(path: PathBuf) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path.as_path();
    let found = loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            break Some(real);
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            break None;
        };
        missing.push(name.to_owned());
        existing = parent;
    };
    match found {
        Some(real) => missing.iter().rev().fold(real, |path, name| path.join(name)),
        None => path,
    }
}

/// Whether `agent` can be compacted from its prompt, by the manifests in use.
fn agent_compacts(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests
        .zip(agent)
        .is_some_and(|(manifests, agent)| manifests.compacts(&muster_detect::Agent::new(agent)))
}

fn agent_clears(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.session_clear(&muster_detect::Agent::new(agent)).is_some()
    })
}

fn harness_has_resume(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.has_session_resume(&muster_detect::Agent::new(agent))
    })
}

fn agent_trusts_osc_7501(manifests: Option<&Manifests>, agent: Option<&str>) -> bool {
    manifests.zip(agent).is_some_and(|(manifests, agent)| {
        manifests.trusts_osc_7501(&muster_detect::Agent::new(agent))
    })
}

fn turn_ended(pane: &str, agent: Option<&str>, waiting: bool) {
    log::debug(
        "daemon.agent.turn_ended",
        fields! { "pane" => pane, "agent" => agent.unwrap_or_default(), "waiting" => waiting },
    );
}

fn set_reported_field(record: &mut proto::Pane, what: Reported) -> Result<bool, Reported> {
    match what {
        Reported::Title(title) => Ok(replaced(&mut record.title, title)),
        Reported::Cwd(directory) => {
            let directory = directory.display().to_string();
            let transcript_cleared = record
                .session_transcript
                .take_if(|said| !facts::transcript_directory_matches(&said.directory, &directory))
                .is_some();
            Ok(replaced(&mut record.directory, directory) || transcript_cleared)
        }
        Reported::ShiftCapture(capture) => Ok(replaced(&mut record.shift_capture, capture)),
        Reported::UnreadInput(unread) => Ok(replaced(&mut record.unread_input, unread)),
        Reported::ImagePaste(ready) => Ok(replaced(&mut record.image_paste, ready)),
        Reported::ProgramStatus(records) => Ok(replaced(&mut record.program_status, records)),
        what => Err(what),
    }
}

/// Says once, when it starts, that detection's rules have stopped reading a pane's agent.
fn unreadable_warning(pane: &str, agent: Option<&str>) {
    log::warn(
        "daemon.detection.unreadable",
        fields! {
            "pane" => pane,
            "agent" => agent.unwrap_or_default(),
            "why" => "for a minute the screen kept changing while no rule read it, or the rules \
                      read idle while the agent reported working",
            "impact" => "the pane's state comes only from the agent's own reports; without them \
                         it reads idle while the agent may be working",
            "check" => "whether the harness was updated past what its manifest knows (compare its \
                        version with the manifest's), the manifest in \
                        ~/.muster/agent-detection/, and whether the harness's hooks are installed",
        },
    );
}

/// A compaction or a clear, as a request asked for it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Asking<'a> {
    Compact(&'a pane_request::Compact),
    Clear(&'a pane_request::Clear),
}

impl Asking<'_> {
    fn pane(&self) -> &str {
        match self {
            Asking::Compact(compact) => &compact.pane,
            Asking::Clear(clear) => &clear.pane,
        }
    }

    fn then(&self) -> Option<&str> {
        match self {
            Asking::Compact(compact) => compact.then.as_deref(),
            Asking::Clear(clear) => clear.then.as_deref(),
        }
    }

    fn what(&self) -> &'static str {
        match self {
            Asking::Compact(_) => "compact",
            Asking::Clear(_) => "clear",
        }
    }
}

/// How a compaction or a clear is queued: for which use of a verb, and what must hold.
#[derive(Debug, Clone, Default)]
pub(crate) struct Queueing {
    /// None for a person's request that named no operation.
    pub(crate) ticket: Option<Ticket>,
    pub(crate) expect: Expect,
    pub(crate) unless_pending: bool,
    pub(crate) give_up_at: Option<std::time::Instant>,
}

/// How a person's request under an operation's name stands once the name is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bound {
    /// A try began under this use, which the request's work is to be queued for.
    Began(UseId),
    /// The operation's try is still in flight.
    InFlight,
    /// The operation ended this way before, and nothing more is done under its name.
    Ended(muster_verbs::Ending),
    /// The name is bound to other work.
    Reused,
    /// The daemon keeps no bindings just now.
    Unavailable,
}

/// A request's guards, as the session checks them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Guarded {
    expect: Expect,
    unless_pending: bool,
    operation: Option<String>,
    cancel: bool,
}

impl From<&pane_request::Guards> for Guarded {
    fn from(guards: &pane_request::Guards) -> Guarded {
        let session = if guards.expect_no_session {
            Some(Want::Absent)
        } else {
            guards.expect_session.clone().map(Want::Is)
        };
        Guarded {
            expect: Expect {
                session,
                context_generation: guards.expect_context.map(Want::Is),
                ..Expect::default()
            },
            unless_pending: guards.unless_pending,
            operation: guards.operation.clone().filter(|operation| !operation.is_empty()),
            cancel: guards.cancel,
        }
    }
}

/// A request refused: the reason its verb ends with, and the answer a person's request gets.
#[derive(Debug)]
pub(crate) struct Refused {
    pub(crate) word: &'static str,
    /// The guard that failed, when `word` is `guard`.
    pub(crate) guard: Option<GuardWord>,
    pub(crate) reply: Reply,
}

impl Refused {
    fn of(word: &'static str, reply: Reply) -> Refused {
        Refused { word, guard: None, reply }
    }

    fn said(word: &'static str, why: impl Into<String>) -> Refused {
        Refused { word, guard: None, reply: Reply::refused(why) }
    }

    /// Refused because the guard `word` failed. The answer begins with the word.
    fn guard(word: GuardWord, why: impl Into<String>) -> Refused {
        let reply = Reply::refused(format!("guard {word}: {}", why.into()));
        Refused { word: "guard", guard: Some(word), reply }
    }

    /// How a verb refused this way ends.
    pub(crate) fn ending(&self) -> muster_verbs::Ending {
        crate::verbs::ending_for(self.word, self.guard)
    }
}

/// Refuses with the first fact of `record` that is no longer as `expect` says. Only the facts
/// the record itself holds are compared.
fn expect_holds(record: &proto::Pane, expect: &Expect) -> Result<(), Refused> {
    let pane = &record.pane;
    expect.of_the_record().check(&record_facts(record)).map_err(|word| {
        Refused::guard(word, format!("pane {pane}'s {word} is not what the request expected"))
    })
}

fn record_facts(record: &proto::Pane) -> PaneFacts {
    PaneFacts { episodes: BTreeMap::new(), ..close_facts(record) }
}

/// Guard facts and episodes kept on the pane's own record.
fn close_facts(record: &proto::Pane) -> PaneFacts {
    let pane = crate::plugins::plugin_pane(record, &muster_api::Source::default(), "", false);
    muster_lua::host::pane_facts(&pane)
}

/// A compaction's focus and the prompt to carry on with, each typed as one line, or why one
/// cannot be.
pub(crate) fn compact_lines(
    compact: &pane_request::Compact,
) -> Result<(Option<&str>, Option<&str>), Reply> {
    let focus = typed_line(
        compact.focus.as_deref(),
        "a focus",
        "a longer brief belongs in a message (`muster msg post`)",
    )?;
    Ok((focus, then_line(compact.then.as_deref())?))
}

/// The prompt to carry on with once a compaction or a clear has run, typed as one line, or why
/// it cannot be.
pub(crate) fn then_line(then: Option<&str>) -> Result<Option<&str>, Reply> {
    typed_line(
        then,
        "a prompt to carry on with",
        "a longer brief belongs in a file the prompt names",
    )
}

/// `text` trimmed, or none when it is blank, when it can be typed at an agent's prompt as one
/// line; refused otherwise, `what` naming it and `longer` saying where a longer one belongs.
fn typed_line<'a>(
    text: Option<&'a str>,
    what: &str,
    longer: &str,
) -> Result<Option<&'a str>, Reply> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().any(char::is_control) {
        return Err(Reply::refused(format!(
            "{what} is typed at the agent's prompt as one line, so it cannot hold a newline or \
             any other control character"
        )));
    }
    if text.len() > FOCUS_BYTES {
        return Err(Reply::refused(format!(
            "{what} is at most {FOCUS_BYTES} bytes, and this one is {}; {longer}",
            text.len()
        )));
    }
    Ok(Some(text))
}

/// Keeps `record` as the API describes it, and tells subscribers when it appears, or changes in
/// something they read.
fn api_pane(
    held: &mut BTreeMap<String, muster_api::Pane>,
    plugins: &mut crate::plugins::PaneObserver,
    api: &Api,
    cause: Option<&Cause>,
    record: &proto::Pane,
    hidden: bool,
) {
    let now = crate::api::panes::pane(record, hidden, &api.source());
    let before = held.insert(record.pane.clone(), now.clone());
    let news = before.as_ref().is_none_or(|before| crate::api::panes::news(before, &now));
    let appeared = before.is_none();
    if news {
        plugins.take(before, &now);
    }
    match (appeared, news) {
        (true, _) => api.publish(muster_api::Topic::Panes, cause, || {
            muster_api::event::Event::PaneAppeared(muster_api::PaneAppeared {
                pane: Some(Box::new(now)),
            })
        }),
        (false, true) => {
            api.publish(muster_api::Topic::Panes, cause, || {
                muster_api::event::Event::PaneChanged(muster_api::PaneChanged {
                    pane: Some(Box::new(now)),
                })
            });
        }
        (false, false) => {}
    }
}

/// Sets `field` to `value`, saying whether that changed it.
fn replaced<T: PartialEq>(field: &mut T, value: T) -> bool {
    if *field == value {
        return false;
    }
    *field = value;
    true
}

/// Whether a pane's agent has finished something nobody has seen, once its detection goes from
/// `before` to `after`. An agent that was working or waiting on you has finished when it goes
/// idle or leaves the pane, which is how a crash or a one-shot run ends; working or waiting
/// again is new work, which a view shows as that instead. An idle agent leaving changes nothing.
fn finished_unseen(
    before: (Option<&str>, proto::AgentState),
    after: (Option<&str>, proto::AgentState),
    was: bool,
) -> bool {
    use proto::AgentState::{Blocked, Idle, Working};
    let busy = |state| matches!(state, Working | Blocked);
    if after.0.is_some() && busy(after.1) {
        return false;
    }
    let stopped = after.1 == Idle || after.0 != before.0;
    was || (before.0.is_some() && busy(before.1) && stopped)
}

/// Where a change of agent state leaves the agent's turn: working or waiting on you after not
/// doing either is a turn started, and idle after either is one ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    Started,
    Ended,
    Neither,
}

impl Turn {
    pub(crate) fn between(before: proto::AgentState, after: proto::AgentState) -> Turn {
        use proto::AgentState::{Blocked, Idle, Working};
        let busy = |state| matches!(state, Working | Blocked);
        match (busy(before), busy(after)) {
            (false, true) => Turn::Started,
            (true, false) if after == Idle => Turn::Ended,
            _ => Turn::Neither,
        }
    }
}

/// Marks the pane's agent as reporting through its adapter, saying whether that is news. Called
/// only for what an adapter alone says - a state, a session id, a sub-agent, a new session's
/// clear - since Claude Code runs a statusline that reports its context with no adapter
/// installed. Only once detection has named the agent: a report from no agent - a statusline's last run after its agent
/// left - would otherwise pass to whichever agent comes next. One naming another agent than the
/// detected one is not this agent's adapter either.
fn adapter_heard(record: &mut proto::Pane, agent: &str) -> bool {
    let own =
        record.harness.as_deref().is_some_and(|detected| agent.is_empty() || detected == agent);
    let heard = own && record.adapter() != proto::Adapter::Reporting;
    if heard {
        record.set_adapter(proto::Adapter::Reporting);
    }
    heard
}

/// Every adapter reports by the end of a turn, so one that has not by then is not installed, or
/// not running - or its harness has none.
fn adapter_silent_unless_heard(record: &mut proto::Pane, manifests: Option<&Manifests>) {
    if record.adapter() == proto::Adapter::Unsaid {
        record.set_adapter(silence(record.harness.as_deref(), manifests));
    }
}

/// What an agent that ended a turn without reporting is: silent when its harness has an adapter
/// this daemon knows of, which installing would make it report through, and otherwise none.
fn silence(agent: Option<&str>, manifests: Option<&Manifests>) -> proto::Adapter {
    match agent.zip(manifests) {
        Some((agent, manifests))
            if manifests.adapter_for(agent).is_some_and(|a| a.adapter.reports) =>
        {
            proto::Adapter::Silent
        }
        _ => proto::Adapter::None,
    }
}

/// Takes facts a report changed into the pane's record, noting a wait declared or withdrawn.
fn take_facts(record: &mut proto::Pane, facts: Option<proto::AgentFacts>, agent: &str) {
    let declared = is_waiting(facts.as_ref()) && !is_waiting(record.facts.as_ref());
    let withdrawn = !is_waiting(facts.as_ref()) && is_waiting(record.facts.as_ref());
    record.facts = facts;
    if withdrawn {
        log::debug(
            "daemon.report.waiting_cleared",
            fields! { "pane" => record.pane, "by" => "report" },
        );
    }
    if declared {
        // An agent waiting on its own work has not finished.
        record.finished_unseen = false;
        log::debug("daemon.report.waiting", fields! { "pane" => record.pane, "agent" => agent });
    }
}

fn is_waiting(facts: Option<&proto::AgentFacts>) -> bool {
    facts.is_some_and(|facts| facts.waiting.is_some())
}

/// Forgets what was to be typed for an agent that has left its pane, saying so when anything was.
fn forget_compaction(compaction: &mut Compaction, pane: &str, agent: &str, restarting: bool) {
    let pending = compaction.pending();
    if pending != Pending::Nothing {
        log::warn(
            "daemon.compact.dropped",
            fields! {
                "pane" => pane,
                "agent" => agent,
                "follow_up" => pending == Pending::FollowUp,
                "restarting" => restarting,
                "impact" => "the compaction, or the prompt it was to be followed by, is not typed \
                             into the agent that comes next, even one resuming the same session",
                "check" => "whether the next agent still needs it; `muster pane compact` asks \
                            again",
            },
        );
    }
    compaction.agent_left();
}

/// Whether `agent`, which detection has just found in the pane, is the one a restart resumed in
/// the session the pane kept for it ([`crate::pane::ResumeLeft::restarted`]): the same harness,
/// started with that session among its arguments, as the resume the restart typed starts it.
///
/// The harness's name alone is not enough. The resume can fail and somebody start the harness
/// afresh inside the wait, and a pane that claimed the old session for it would have a restart
/// end the fresh session to resume the old one. So an agent whose arguments cannot be read, or
/// that a wrapper started without passing the session on, is not taken for the resumed one, and
/// its pane shows no session until it reports.
fn resumed_by_restart(
    terminal: &TerminalPane,
    manifests: Option<&Manifests>,
    agent: Option<&str>,
) -> bool {
    use muster_detect::Processes as _;
    let (Some(left), Some(manifests), Some(agent)) =
        (terminal.resume_left.as_ref().filter(|left| left.restarted), manifests, agent)
    else {
        return false;
    };
    let io = &terminal.io;
    let Some(group) = io.foreground_group().and_then(|group| u32::try_from(group).ok()) else {
        return false;
    };
    let shell = io.shell().and_then(|shell| u32::try_from(shell).ok()).unwrap_or(group);
    muster_detect::System
        .job(shell, group)
        .and_then(|job| muster_detect::agent_arguments(&job, manifests))
        .is_some_and(|(found, arguments)| {
            agent == left.resume.agent
                && manifests.speaks_for(&muster_detect::Agent::new(agent), found.id())
                && arguments.contains(&left.resume.session)
        })
}

/// Detection found `agent` in `pane`, whose record still names the one found before. When they
/// differ, says so in the log and forgets what the old one said about itself; true when that
/// changed what a restart brings back. `resumed` is [`resumed_by_restart`]'s answer for it.
fn agent_changing(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    pane: &str,
    agent: Option<&str>,
    resumed: bool,
) -> bool {
    if record.harness.as_deref() == agent {
        return false;
    }
    log::info(
        "daemon.agent.changed",
        fields! {
            "pane" => pane,
            "from" => record.harness.as_deref().unwrap_or_default(),
            "to" => agent.unwrap_or_default(),
        },
    );
    // What an agent said about itself leaves with it. Not when a pane with no agent is first
    // recognised: its statusline can report before the first probe lands, and that report is
    // the new agent's.
    let replaced = record.harness.is_some();
    let mut unsaved = replaced && agent_left(record, terminal, pane, agent);
    if let Some(left) = terminal.resume_left.take_if(|_| agent.is_some()) {
        if resumed {
            // The agent a restart resumed. A harness that reports its session only at its first
            // prompt, as Codex does, runs this session unreported until then.
            terminal.session_id = Some(left.resume.session.clone());
            terminal.resume = Some(left.resume);
        } else {
            resume_dropped(pane, &left.resume, RESUME_AGENT_STARTED);
            terminal.describe_session(record);
        }
        unsaved = true;
    }
    terminal.session_name.agent_changed(pane, replaced, record.name.as_deref());
    unsaved
}

/// How long the state file holds a pane's resume after detection sees its agent leave the pane.
///
/// A machine shutting down ends every agent and can then kill the daemon with no signal for it to
/// act on, so for a few seconds the daemon sees each agent leave exactly as one that quit. The
/// daemon cannot tell the two apart as they happen: the agent is its shell's child, and its exit
/// status never reaches the daemon. So the saved resume outlives the agent this long. A daemon
/// that dies inside the window brings the pane back in its session, and one that lives through
/// it drops the resume, as it did at once before. Thirty seconds because the wait costs only
/// that a daemon restarted this soon after a `/exit` resumes the session that was quit, while
/// too short a wait loses the session of every agent on the machine.
pub(crate) const RESUME_KEPT_AFTER_AGENT_LEFT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// A debug build's [`RESUME_KEPT_AFTER_AGENT_LEFT`] in milliseconds, when set, so a test need
/// not wait for it, or can be sure it does not run out.
const RESUME_KEPT_SAID: &str = "MUSTER_DAEMON_RESUME_KEPT_MS";

fn resume_kept_after_agent_left() -> std::time::Duration {
    if cfg!(debug_assertions)
        && let Ok(said) = std::env::var(RESUME_KEPT_SAID)
        && let Ok(millis) = said.trim().parse::<u64>()
    {
        return std::time::Duration::from_millis(millis);
    }
    RESUME_KEPT_AFTER_AGENT_LEFT
}

const RESUME_AGENT_LEFT: &str = "its agent left the pane";
const RESUME_AGENT_REPLACED: &str = "another agent replaced its agent";
const RESUME_SESSION_CHANGED: &str = "its agent reported another session";
const RESUME_AGENT_STARTED: &str = "an agent started in the pane after its agent left";
const RESUME_FORGOTTEN: &str = "its agent asked for the session to be forgotten";
const RESUME_NOT_BACK: &str = "its agent was restarted and did not come back";

/// Says that `pane` no longer comes back in `resume`'s session after a restart, and why. A pane
/// that comes back as a shell has otherwise nothing in the log to say when its resume went.
fn resume_dropped(pane: &str, resume: &persist::Resume, reason: &str) {
    log::info(
        "session.resume.dropped",
        fields! {
            "pane" => pane,
            "agent" => resume.agent,
            "session" => resume.session,
            "reason" => reason,
            "impact" => "a restart stops bringing this pane back in the session once the state \
                         file is next saved, within seconds; a daemon.state.not_written after \
                         this record means the file still holds it",
        },
    );
}

/// Forgets what the agent that has left `pane` said about itself, saying whether it had a resume,
/// which the state file now loses: at once when `replaced_by`, the agent detected in its place,
/// is one, and otherwise once [`RESUME_KEPT_AFTER_AGENT_LEFT`] has passed. An agent a restart
/// ended is coming back in its session, so until then the pane's record goes on showing it.
fn agent_left(
    record: &mut proto::Pane,
    terminal: &mut TerminalPane,
    name: &str,
    replaced_by: Option<&str>,
) -> bool {
    record.facts = None;
    record.session_transcript = None;
    record.set_adapter(proto::Adapter::Unsaid);
    terminal.turns.reports_turns = false;
    terminal.session_id = None;
    terminal.confirms_prompts = false;
    terminal.context_session = None;
    let ended_by_restart = terminal.io.discards().take_ended_by_restart();
    let restarting = ended_by_restart || terminal.io.discards().is_restarting();
    let resume = terminal.resume.take();
    let resumed = resume.is_some();
    match resume {
        Some(resume) if replaced_by.is_some() => {
            resume_dropped(name, &resume, RESUME_AGENT_REPLACED);
        }
        Some(resume) => {
            let kept = resume_kept_after_agent_left();
            let why = if restarting {
                "a restart ended its agent to resume this session, which the pane still shows \
                 until the resumed agent starts or the time is up"
            } else {
                "its agent left the pane, which a machine shutting down also causes; a daemon \
                 that dies before the time is up brings the pane back in this session"
            };
            log::info(
                "session.resume.kept",
                fields! {
                    "pane" => name,
                    "agent" => resume.agent,
                    "session" => resume.session,
                    "for_ms" => kept.as_millis(),
                    "why" => why,
                },
            );
            terminal.resume_left = Some(crate::pane::ResumeLeft {
                resume,
                until: std::time::Instant::now() + kept,
                restarted: restarting,
            });
        }
        None => {}
    }
    terminal.describe_session(record);
    let left = record.harness.as_deref().unwrap_or_default();
    if !restarting {
        terminal.restart_env = persist::Environment::default();
    }
    forget_compaction(&mut terminal.compaction, name, left, restarting);
    terminal.ready.agent_left();
    record.pending.clear();
    resumed
}

/// The state a report says its agent is in, taken out of it, or a refusal.
fn own_state(report: &mut pane_request::Report) -> Result<Option<muster_detect::State>, Reply> {
    match report.state.take().map(proto::AgentState::try_from) {
        None => Ok(None),
        Some(_) if report.harness.is_empty() => {
            Err(Reply::refused("a state needs the name of the agent reporting it"))
        }
        Some(Ok(
            state @ (proto::AgentState::Working
            | proto::AgentState::Blocked
            | proto::AgentState::Idle),
        )) => Ok(Some(detect::state_of(state))),
        Some(_) => Err(Reply::refused("an agent reports itself working, blocked or idle")),
    }
}

/// Helpers whose maker has closed, each with its orphan episode's number.
pub(crate) type Orphans = BTreeSet<(String, u64)>;

fn orphan_key(helper: &str, orphan: Option<&proto::PaneOrphan>) -> (String, u64) {
    (helper.to_string(), orphan.map_or(0, |orphan| orphan.number))
}

/// The number of the maker's closing that began `orphan`, when it was reported with one.
fn maker_closing(orphan: Option<&proto::PaneOrphan>) -> Option<u64> {
    orphan.map(|orphan| orphan.maker_closing).filter(|closing| *closing != 0)
}

/// Clones `pane.record` with `last_input_at_ms` refreshed from its terminal's atomic so snapshots,
/// handoffs, and state-change events always carry the latest accepted input timestamp.
fn live_record(pane: &Pane) -> proto::Pane {
    let mut record = pane.record.clone();
    if let Some(terminal) = pane.body.terminal() {
        sync_last_input(&mut record, &terminal.io);
    }
    record
}

fn sync_episodes(pane: &mut Pane, manifests: Option<&Manifests>, now_ms: u64) {
    let record = &mut pane.record;
    if !record.maker_closed {
        record.orphan = None;
    } else if let Some(orphan) = &mut record.orphan {
        orphan.kept = pane.kept_after_maker_closed;
    }
    let Some(terminal) = pane.body.terminal() else { return };
    let state = record.shown_state();
    let has_agent = record.harness.is_some();
    let starting = terminal.io.discards().is_restarting()
        || (!has_agent && terminal.io.since_agent_started() < agent_to_come());
    if !starting && (!has_agent || state != proto::PaneState::Unknown) {
        pane.episodes.established(record, terminal.io.turn_serial());
    }
    let was_at_rest = record.rest.is_some();
    let at_rest = !starting
        && record.unread_input.is_none()
        && if has_agent {
            matches!(state, proto::PaneState::Idle | proto::PaneState::Done)
        } else {
            terminal.has_shell_in_foreground()
        };
    pane.episodes.rest(record, at_rest, now_ms);
    if at_rest && !was_at_rest {
        record.compacting_itself = false;
    }
    pane.episodes.block(
        record,
        state == proto::PaneState::Blocked || terminal.answering,
        false,
        now_ms,
    );
    let turn_changed = has_agent
        && pane.episodes.turn(
            record,
            terminal.io.turn_serial(),
            terminal.io.turn_typed_by(),
            now_ms,
        );
    if turn_changed && record.wait.as_ref().is_some_and(|wait| wait.ran_out) {
        record.wait = None;
    }
    sync_wait(terminal, &mut pane.episodes, record, manifests, now_ms);
    let agent = record.harness.as_deref().map(muster_detect::Agent::new);
    record.in_reach = agent.as_ref().map(|_| {
        !matches!(
            state,
            proto::PaneState::Working | proto::PaneState::Blocked | proto::PaneState::Stuck
        ) || pane.episodes.hooks_live
    });
    record.can = agent.as_ref().map(|agent| proto::PaneCan {
        compact: record.agent_compacts,
        compact_focus: record.agent_compacts
            && manifests.is_some_and(|manifests| manifests.compaction_takes_focus(agent)),
        clear: record.agent_clears,
        r#type: manifests.is_some_and(|manifests| manifests.reads_prompt(agent)),
    });
    record.pending = pending_work(terminal);
}

fn pending_work(terminal: &TerminalPane) -> Vec<i32> {
    let mut pending = Vec::new();
    match terminal.compaction.pending() {
        Pending::Compaction => pending.push(proto::PanePending::Compaction.into()),
        Pending::FollowUp => pending.push(proto::PanePending::FollowUp.into()),
        Pending::Nothing => {}
    }
    if terminal.ready.holds() {
        pending.push(proto::PanePending::Line.into());
    }
    pending
}

fn sync_wait(
    terminal: &TerminalPane,
    episodes: &mut crate::episodes::Episodes,
    pane: &mut proto::Pane,
    manifests: Option<&Manifests>,
    now_ms: u64,
) {
    use proto::pane_wait::{EndsOn, Source};

    let Some(facts) = pane.facts.as_ref().filter(|facts| facts.waiting.is_some()) else {
        if pane.wait.as_ref().is_some_and(|wait| !wait.ran_out) {
            pane.wait = None;
        }
        return;
    };
    let reason = facts.waiting.as_deref().expect("checked");
    let source = if terminal.turns.wait_on_screen { Source::Screen } else { Source::Declared };
    let ends_on = if facts.waiting_until_exits.is_some() {
        Some(EndsOn::Exit.into())
    } else {
        facts.waiting_until_message_from.as_ref().map(|_| EndsOn::Message.into())
    };
    let wakes_on_exit = manifests.zip(pane.harness.as_deref()).is_none_or(|(manifests, agent)| {
        manifests.wakes_when_jobs_end(&muster_detect::Agent::new(agent))
    });
    let limited = source == Source::Declared
        && ends_on != Some(EndsOn::Exit.into())
        && (terminal.turns.wait_carried || !wakes_on_exit);
    let limit = if source == Source::Screen {
        Some(detect::screen_wait())
    } else {
        limited.then(crate::messages::wait_limit)
    };
    let limit_ms = limit.map(|limit| u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
    if let Some(wait) = &mut pane.wait
        && !wait.ran_out
        && wait.source() == source
        && wait.reason == reason
        && wait.ends_on == ends_on
    {
        if wait.limit_ms.is_none() {
            wait.limit_ms = limit_ms;
        }
        return;
    }
    let since_ms = if source == Source::Declared {
        terminal.turns.wait_started_ms.unwrap_or(now_ms)
    } else {
        now_ms
    };
    pane.wait = Some(episodes.wait(proto::PaneWait {
        number: 0,
        since_ms,
        reason: reason.to_string(),
        source: source.into(),
        ends_on,
        limit_ms,
        ran_out: false,
    }));
}

/// Which measures of how full its context is a report carried.
#[derive(Debug, Clone, Copy, Default)]
struct Measured {
    used: bool,
    tokens: bool,
}

/// Raises `record`'s context generation, which a plugin guards an intent with, and forgets each
/// measure of how full the context was that the report beginning it did not give: a plugin
/// judging the new generation must not see the old context's numbers under it and compact an
/// agent that has just been compacted.
fn new_context(record: &mut proto::Pane, measured: Measured) {
    record.compacting_itself = false;
    record.context_generation += 1;
    let Some(facts) = record.facts.as_mut() else { return };
    if !measured.used {
        facts.context_used = None;
    }
    if !measured.tokens {
        facts.context_tokens = None;
    }
}

fn reset_stale_context(
    facts: Option<&mut proto::AgentFacts>,
    new_session: bool,
    change: proto::ContextChangeKind,
) {
    let Some(facts) = facts else { return };
    if new_session {
        (facts.context_used, facts.context_tokens, facts.cost_usd) = (None, None, None);
    } else if change == proto::ContextChangeKind::Compacted {
        facts.context_tokens = None;
    }
}

fn sync_last_input(record: &mut proto::Pane, io: &PaneIo) {
    if let Some(live) = io.last_input_at_ms()
        && record.last_input_at_ms.is_none_or(|recorded| live > recorded)
    {
        record.last_input_at_ms = Some(live);
    }
}

fn resumed_dialog(record: &proto::Pane, carried: Option<Block>) -> Option<Block> {
    if record.agent_state() != proto::AgentState::Blocked {
        return None;
    }
    let since_ms = record
        .block
        .map(|block| block.since_ms)
        .or(carried.map(|block| block.since_ms))
        .or(record.state_since_ms)
        .unwrap_or_else(state_since::now_ms);
    let posted = carried
        .is_some_and(|block| block.since_ms == since_ms && block.notice == BlockNotice::Posted);
    let notice = if posted { BlockNotice::Posted } else { BlockNotice::Unsent };
    Some(Block { since_ms, notice })
}

/// A key that leaves the same dialog open keeps its original date for notification timing.
fn date_state(
    before_shown: proto::PaneState,
    record: &mut proto::Pane,
    blocked_since_ms: &mut Option<u64>,
    again: bool,
) {
    let now_ms = state_since::now_ms();
    state_since::date_idle(before_shown, record, now_ms);
    if record.agent_state() != proto::AgentState::Blocked {
        return;
    }
    if !again || blocked_since_ms.is_none() {
        *blocked_since_ms = Some(now_ms);
    }
}

/// A refusal for a report declaring a wait until a process exits that has exited already: the
/// wait would never end.
fn gone_process(report: &pane_request::Report) -> Option<Reply> {
    let pid = report.waiting_until_exits?;
    (!crate::messages::process_exists(pid, None)).then(|| {
        Reply::refused(format!(
            "no process {pid}: it has already exited, or never ran, so a wait on it would never \
             end; no wait is declared"
        ))
    })
}

/// A refusal for a report of a submitted or accepted prompt that does not name the agent whose
/// harness took it, which is the agent a carried message is read by.
fn unattributed_prompt(report: &pane_request::Report) -> Option<Reply> {
    let of_a_prompt = report.submitted_prompt.is_some()
        || report.submitted_prompt_id.is_some()
        || report.accepted_prompt_id.is_some();
    (of_a_prompt && report.harness.is_empty())
        .then(|| Reply::refused("a prompt's report needs the name of the agent reporting it"))
}

/// Whether a report that says no wait leaves standing the one the agent declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    No,
    /// A process or sender condition, which only that condition or the agent ends.
    OnCondition,
    /// The adapter's prompt hook, for a prompt Muster typed: a wake or a compaction. That is
    /// nobody moving the agent on, and the turn it starts is not the agent's work waking it.
    ThroughPrompt,
}

/// Whether a report leaves standing the wait the agent declared, although it says no wait: one
/// with a state, from the adapter's prompt hook. The agent saying no wait itself ends any.
fn keeps_wait(pane: &Pane, states: bool, report: &pane_request::Report) -> Kept {
    let Some(terminal) = pane.body.terminal() else { return Kept::No };
    if !states
        || report.waiting.as_deref() != Some("")
        || !terminal.holds_declared_wait(&pane.record)
    {
        return Kept::No;
    }
    if pane.record.facts.as_ref().is_some_and(wait_has_condition) {
        return Kept::OnCondition;
    }
    let typed = terminal.io.prompted_by(std::time::Instant::now());
    if typed.is_some_and(TypedBy::is_musters) { Kept::ThroughPrompt } else { Kept::No }
}

/// What a report said of the agent's wait, for when its turn ends: said, which keeps it as the
/// agent's own; kept through a prompt Muster typed ([`keeps_wait`]); or spoken of at all, which
/// makes it the agent's word rather than the screen's.
fn heard_of_waiting(pane: &mut Pane, said: bool, spoken: bool, kept: Kept) {
    let Some(terminal) = pane.body.terminal_mut() else { return };
    let turns = &mut terminal.turns;
    if said {
        turns.wait_declared = true;
        turns.wait_carried = false;
        turns.wait_serial += 1;
        turns.wait_started_ms = Some(crate::messages::now_ms());
        let pid = pane.record.facts.as_ref().and_then(|facts| facts.waiting_until_exits);
        turns.wait_process_started =
            pid.and_then(|pid| i32::try_from(pid).ok()).and_then(pty::process_started);
    }
    if kept == Kept::ThroughPrompt {
        carry_wait(&pane.record.pane, turns, "prompt");
    }
    if spoken {
        turns.wait_on_screen = false;
    }
}

/// A turn starting with the agent holding a wait it declared: kept through it when Muster typed
/// what started it. For an agent with no hooks, the turn's start is all that says a prompt came.
fn carry_through_musters_turn(record: &proto::Pane, turns: &mut Turns, io: &PaneIo) {
    let facts = record.facts.as_ref();
    // Carrying would renumber the wait under a delivery or process watch about to end it.
    let on_condition = facts.is_some_and(wait_has_condition);
    if is_waiting(facts)
        && !on_condition
        && !turns.wait_on_screen
        && io.turn_typed_by().is_some_and(TypedBy::is_musters)
    {
        carry_wait(&record.pane, turns, "turn");
    }
}

/// Keeps the wait the agent declared through a turn Muster typed, past that turn's end.
fn carry_wait(pane: &str, turns: &mut Turns, by: &str) {
    turns.wait_declared = true;
    turns.wait_carried = true;
    turns.wait_serial += 1;
    log::debug("daemon.report.waiting_carried", fields! { "pane" => pane, "by" => by });
}

/// At the end of an agent's turn, forgets what it was waiting on unless it said so again during
/// that turn: its work has woken it and it has finished, or the person moved it on. A wait its
/// screen shows is the screen's to end. Says whether the wait was forgotten.
fn settle_wait(record: &mut proto::Pane, turns: &mut Turns, by: &str) -> bool {
    if std::mem::replace(&mut turns.wait_declared, false) || turns.wait_on_screen {
        return false;
    }
    // A turn says nothing about whether its explicit condition was met.
    if record.facts.as_ref().is_some_and(wait_has_condition) {
        return false;
    }
    forget_wait(record, by)
}

/// Forgets what the agent declared it waits on, saying whether it had declared anything.
fn forget_wait(record: &mut proto::Pane, by: &str) -> bool {
    let Some(facts) = record.facts.as_mut() else { return false };
    facts.waiting_until_exits = None;
    facts.waiting_until_message_from = None;
    if facts.waiting.take().is_none() {
        return false;
    }
    if *facts == proto::AgentFacts::default() {
        record.facts = None;
    }
    log::debug("daemon.report.waiting_cleared", fields! { "pane" => record.pane, "by" => by });
    true
}

fn wait_has_condition(facts: &proto::AgentFacts) -> bool {
    facts.waiting_until_exits.is_some() || facts.waiting_until_message_from.is_some()
}

/// Takes what the agent's screen says it waits on while idle (`on_screen`), from a rule such as
/// Claude Code's done line counting background shells still running: the wait the agent would
/// have said itself, ended when the screen stops saying it. A wait the agent said is its own,
/// and the screen does not replace it. Says whether a wait the screen showed has ended.
fn wait_on_screen(record: &mut proto::Pane, turns: &mut Turns, on_screen: Option<String>) -> bool {
    let said = record.facts.as_ref().and_then(|facts| facts.waiting.as_ref());
    if said.is_some() && !turns.wait_on_screen {
        return false;
    }
    if said == on_screen.as_ref() {
        return false;
    }
    turns.wait_on_screen = on_screen.is_some();
    let facts = record.facts.get_or_insert_with(proto::AgentFacts::default);
    if let Some(on) = on_screen {
        log::debug("daemon.detect.waiting", fields! { "pane" => record.pane, "on" => on });
        facts.waiting = Some(on);
        return false;
    }
    facts.waiting = None;
    if *facts == proto::AgentFacts::default() {
        record.facts = None;
    }
    log::debug(
        "daemon.report.waiting_cleared",
        fields! { "pane" => record.pane, "by" => "screen" },
    );
    true
}

/// The first of `panes` that none of `tabs` holds.
fn in_no_tab<'a>(mut panes: impl Iterator<Item = &'a str>, tabs: &[Tab]) -> Option<&'a str> {
    panes.find(|pane| !tabs.iter().any(|tab| tab.layout.local_members().contains(pane)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use muster_daemon_proto::connection;

    use super::*;

    /// A conversation pane brought back by a restart or a reopen keeps the plugin settings given
    /// to it alone, as a terminal does.
    #[test]
    fn a_restored_conversation_keeps_its_own_plugin_settings() {
        let mut saved: persist::Pane =
            serde_json::from_value(serde_json::json!({ "pane": "c1" })).unwrap();
        saved.conversation = Some(proto::ConversationTarget::default());
        saved.plugin_settings = persist::plugin_settings(&HashMap::from([(
            "tidy".to_string(),
            r#"{"after":"1m"}"#.to_string(),
        )]));
        let record = saved_conversation_record(&saved);
        assert_eq!(record.plugin_settings["tidy"], r#"{"after":"1m"}"#);
    }

    /// A turn Muster typed carries a plain declared wait, renumbering it, and leaves a wait on a
    /// process alone: the waits watch about to end that one by its number would miss it.
    #[test]
    fn a_turn_muster_typed_carries_a_plain_wait_and_not_one_on_a_process() {
        let io = PaneIo::idle(1);
        let now = std::time::Instant::now();
        io.wrote_input(now, false, Some(TypedBy::Doorbell));
        io.turn_started(now);
        let waiting = |until_exits| proto::Pane {
            pane: "p1".to_string(),
            facts: Some(proto::AgentFacts {
                waiting: Some("the full gate".to_string()),
                waiting_until_exits: until_exits,
                ..Default::default()
            }),
            ..Default::default()
        };

        let mut plain = Turns::default();
        carry_through_musters_turn(&waiting(None), &mut plain, &io);
        assert!(plain.wait_carried && plain.wait_serial == 1, "{plain:?}");

        let mut on_process = Turns::default();
        carry_through_musters_turn(&waiting(Some(4242)), &mut on_process, &io);
        assert_eq!(on_process, Turns::default());
    }

    #[test]
    fn a_new_context_keeps_only_the_measures_its_report_gave() {
        let full = |used, tokens| proto::Pane {
            facts: Some(proto::AgentFacts {
                context_used: used,
                context_tokens: tokens,
                ..Default::default()
            }),
            ..Default::default()
        };
        let measures = |record: &proto::Pane| {
            let facts = record.facts.as_ref().unwrap();
            (facts.context_used, facts.context_tokens)
        };

        let mut tokens_only = full(Some(0.9), Some(4_000));
        new_context(&mut tokens_only, Measured { used: false, tokens: true });
        assert_eq!(measures(&tokens_only), (None, Some(4_000)));
        assert_eq!(tokens_only.context_generation, 1);

        let mut used_only = full(Some(0.05), Some(180_000));
        new_context(&mut used_only, Measured { used: true, tokens: false });
        assert_eq!(measures(&used_only), (Some(0.05), None));

        let mut neither = full(Some(0.9), Some(180_000));
        new_context(&mut neither, Measured::default());
        assert_eq!(measures(&neither), (None, None));
    }

    #[test]
    fn a_directory_not_made_yet_is_named_through_the_part_of_its_path_that_exists() {
        let scratch = std::env::temp_dir();
        let real = std::fs::canonicalize(&scratch).expect("the temporary directory exists");
        let later = Path::new("muster-not-made-yet").join("inside");
        assert_eq!(physical(scratch.join(&later)), real.join(&later));
        assert_eq!(physical(scratch), real);
    }

    /// A session with no panes, persisting to `file`, whose events reach the returned stream.
    fn session(file: &Path) -> (Arc<Shared>, UnixStream) {
        let places = Places {
            home: PathBuf::from("/"),
            detection: detect::Directories::default(),
            resume_rules: None,
            reachable: spawn::Reachable { daemon: None, socket: file.with_extension("sock") },
            executable: None,
            data: Data::unchecked(PathBuf::from("/nonexistent")),
            log: None,
        };
        let persister = Persister::new(file.to_path_buf(), false);
        let saved = Saved {
            persister,
            settings: None,
            pane_operations: Vec::new(),
            closed_panes: Vec::new(),
            restoring: true,
        };
        let (stopping, _) = std::sync::mpsc::channel();
        let path = file.with_extension("sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let lock = std::fs::File::create(file.with_extension("lock")).unwrap();
        let socket = Socket::new(path, listener, lock, false).unwrap();
        let shared = Shared::new(1, stopping, Vec::new(), places, saved, socket);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        shared.lock().subscribers.push(outbox);
        (shared, theirs)
    }

    fn next_event(stream: &mut UnixStream) -> Payload {
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let message = connection::receive::<proto::ControlMessage>(stream).unwrap().unwrap();
        match message.message {
            Some(proto::control_message::Message::Event(event)) => event.event.unwrap(),
            other => panic!("not an event: {other:?}"),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("muster-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_save_keeps_the_work_log_of_a_reopen_that_outlasts_expiry() {
        let dir = scratch("log-reopen");
        let path = dir.join("daemon.state.json");
        let log = crate::post_history::Log::default();
        log.changed(crate::episodes::Post { group: "pair".into(), number: 3 }, true);
        let staged = log.snapshot().unwrap().stage(&path).unwrap();
        let history =
            crate::post_history::directory(&path).join(format!("{}.jsonl", staged.after.id));
        let now_ms = state_since::now_ms();
        let mut closed: persist::ClosedPane = serde_json::from_value(serde_json::json!({
            "pane": {"pane": "p1", "cwd": dir, "grid": Grid::FALLBACK,
                     "episodes": {"post_log": staged.after}},
            "closed_at_ms": now_ms, "until_ms": now_ms + 60_000,
            "tab": {"tab": "t1", "label": proto::Label::default()}
        }))
        .unwrap();
        staged.confirm();
        closed.pane.episodes.read_posts(&path).unwrap();

        let (shared, _events) = session(&path);
        let mut held = shared.lock();
        held.restoring = false;
        held.closed.push(closed);
        let reopening = held
            .prepare_reopen(pane_request::Reopen { pane: "p1".into(), tab: "t2".into() }, false)
            .unwrap();
        let Handled::Start(mut reopening) = reopening else {
            panic!("a terminal pane should start outside the session lock");
        };
        held.closed[0].until_ms = 0;
        let state = held.persisted();
        assert!(state.closed_panes.is_empty());
        let persister = Arc::clone(&held.persister);
        drop(held);

        let started = reopening.start();
        assert_eq!(shared.lock().started(*reopening, started).outcome, Outcome::Done);
        persister.arm();
        persister.stopping(state);
        persister.wait_until_stopped(std::time::Duration::from_secs(5));
        assert!(path.exists(), "the intervening save completed");
        assert!(history.exists(), "a reopen still needs this log");
        shared.lock().close_everything();
        drop(shared);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn mixed_tab(dir: &Path) -> (Arc<Shared>, UnixStream, i32) {
        let (shared, events) = session(&dir.join("daemon.state.json"));
        let argv = [
            "/bin/sh".into(),
            "-c".into(),
            "while IFS= read -r line; do printf 'received: %s\\n' \"$line\"; done".into(),
        ];
        let grid = Grid::FALLBACK;
        let started =
            pty::start(&Launch { argv: &argv, environment: &[], cwd: dir, grid }).unwrap();
        let pid = started.child.id().cast_signed();
        let mut session = shared.lock();
        session.restoring = false;
        session
            .open(
                proto::Pane {
                    pane: "terminal".into(),
                    directory: dir.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                grid,
                started,
                "/bin/sh",
                None,
            )
            .unwrap();
        session.place(
            "terminal",
            Target::NewTab {
                name: "t1".into(),
                label: proto::Label::default(),
                hidden: false,
                floating: None,
            },
        );
        session.next_serial += 1;
        let serial = session.next_serial;
        session.panes.push(Pane {
            record: proto::Pane {
                pane: "canvas".into(),
                callsign: Some("paper".into()),
                kind: Some(proto::pane::Kind::Canvas(proto::Canvas {
                    revision: 1,
                    ..Default::default()
                })),
                ..Default::default()
            },
            serial,
            body: PaneBody::Canvas(Arc::new(Canvas::default())),
            episodes: crate::episodes::Episodes::default(),
            quiet_before_orphaned: None,
            kept_after_maker_closed: false,
            hidden_from: None,
        });
        session.place(
            "canvas",
            Target::Beside { pane: "terminal".into(), side: tree::Side::Right, ratio: 0.5 },
        );
        drop(session);
        (shared, events, pid)
    }

    #[test]
    fn a_canvas_refuses_terminal_connections_without_interrupting_its_neighbour() {
        use proto::{input_event, stream_message, stream_request};

        let dir = scratch("canvas-input");
        let (shared, _events, _pid) = mixed_tab(&dir);
        let (mut bridge, daemon) = UnixStream::pair().unwrap();
        bridge.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        daemon.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        connection::send(
            &mut bridge,
            &proto::StreamRequest {
                request: Some(stream_request::Request::Attach(stream_request::Attach {
                    pane: "canvas".into(),
                    ..Default::default()
                })),
            },
        )
        .unwrap();
        crate::stream::serve(daemon, &shared);
        let message = connection::receive::<proto::StreamMessage>(&mut bridge).unwrap().unwrap();
        let Some(stream_message::Message::Refused(refused)) = message.message else {
            panic!("expected attach refusal, got {message:?}");
        };
        assert!(refused.reason.contains("canvas"), "{refused:?}");

        let (mut input, daemon) = UnixStream::pair().unwrap();
        for (pane, text) in [("canvas", "ignored"), ("terminal", "still running")] {
            connection::send(
                &mut input,
                &proto::InputEvent {
                    pane: pane.into(),
                    input: Some(input_event::Input::Send(input_event::Send {
                        text: text.into(),
                        enter: true,
                        ..Default::default()
                    })),
                },
            )
            .unwrap();
        }
        input.shutdown(std::net::Shutdown::Write).unwrap();
        crate::input::serve(daemon, &shared, "test");
        let reading = shared
            .lock()
            .reading(&pane_request::Read {
                pane: "terminal".into(),
                last: 10,
                ..Default::default()
            })
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let text = reading.page().unwrap().text;
            if text.contains("received: still running") {
                assert!(!text.contains("ignored"), "{text}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{text}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        shared.lock().close_everything();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_canvas_is_open_to_watches_without_terminal_state() {
        let dir = scratch("cv-life");
        let (shared, events, pid) = mixed_tab(&dir);
        let presence = crate::messages::TestPresence::of(&shared);
        assert!(presence.exists("canvas"));
        assert!(presence.get("canvas").is_none());
        let mut session = shared.lock();
        assert!(session.declared_waits().is_empty());
        assert!(!session.wants_typing());
        let state = session.persisted();
        assert_eq!(state.tabs[0].layout.local_members(), ["terminal", "canvas"]);
        assert_eq!(state.canvas_names().collect::<Vec<_>>(), ["canvas"]);
        assert_eq!(state.version, persist::CANVAS_VERSION);
        let asker = Outbox::open(&events).unwrap();
        assert!(matches!(session.handle(replace_request(), &asker), Handled::Replace(_)));
        assert_eq!(session.begin_replacing(), Ok(()));
        let mut handing = session.handing();
        session.recapture(&mut handing).unwrap();
        assert_eq!(handing.canvases.len(), 1);
        assert_eq!(handing.canvases[0].record.pane, "canvas");
        assert!(!session.not_replaced());

        assert_eq!(session.close_pane("canvas", "").outcome, Outcome::Done);
        assert_eq!(session.tabs[0].layout.local_members(), ["terminal"]);
        assert!(session.reopen_until("canvas").is_some());
        assert_eq!(session.begin_replacing(), Ok(()));
        let mut handing = session.handing();
        session.recapture(&mut handing).unwrap();
        assert_eq!(handing.panes.len(), 1);
        assert_eq!(handing.panes[0].process, Some(pid));
        assert!(!session.not_replaced());
        session.close_everything();
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_finishes_when_it_stops_working_or_waiting_by_going_idle_or_leaving() {
        use proto::AgentState::{Blocked, Idle, Unknown, Working};
        let claude = Some("claude");
        let finished = |before, after| finished_unseen(before, after, false);
        assert!(finished((claude, Working), (claude, Idle)), "a turn ends");
        assert!(finished((claude, Blocked), (claude, Idle)), "a prompt answered, then idle");
        assert!(finished((claude, Working), (None, Unknown)), "it ended while working");
        assert!(finished((claude, Blocked), (None, Unknown)), "it ended waiting on you");
        assert!(!finished((claude, Idle), (None, Unknown)), "an idle agent quit");
        assert!(!finished((claude, Working), (claude, Blocked)), "waiting on you is not done");
        assert!(!finished((None, Unknown), (claude, Idle)), "an agent appearing");
        assert!(!finished((claude, Idle), (claude, Working)));

        assert!(finished_unseen((claude, Idle), (None, Unknown), true), "kept until seen");
        assert!(!finished_unseen((claude, Idle), (claude, Working), true), "new work clears it");
        assert!(!finished_unseen((claude, Idle), (claude, Blocked), true), "so does a prompt");
        assert!(!finished_unseen((claude, Idle), (Some("codex"), Working), true));
    }

    /// What an idle agent's screen says it waits on is its wait until the screen stops saying
    /// it, whichever way the turn's end is heard; and a wait the agent said is its own.
    #[test]
    fn a_wait_its_screen_shows_lasts_as_long_as_the_screen_says_it() {
        let shells = || Some("its background shells".to_string());
        let waits = |record: &proto::Pane| record.facts.as_ref().and_then(|f| f.waiting.clone());
        let mut record = proto::Pane::default();
        let mut turns = Turns { wait_declared: false, ..Turns::default() };

        wait_on_screen(&mut record, &mut turns, shells());
        assert_eq!(waits(&record), shells());
        assert!(!settle_wait(&mut record, &mut turns, "reported turn end"), "the screen's to end");
        assert_eq!(waits(&record), shells());
        assert!(wait_on_screen(&mut record, &mut turns, None), "the screen's wait ended");
        assert_eq!(record.facts, None, "nothing else was said, so nothing is left");
        assert!(!wait_on_screen(&mut record, &mut turns, None), "and ends once");

        let said = Some("the full gate".to_string());
        record.facts = Some(proto::AgentFacts { waiting: said.clone(), ..Default::default() });
        turns.wait_on_screen = false;
        wait_on_screen(&mut record, &mut turns, shells());
        assert_eq!(waits(&record), said, "the agent's own word stands");
        assert!(!wait_on_screen(&mut record, &mut turns, None));
        assert_eq!(waits(&record), said, "and the screen does not end it");
    }

    #[test]
    fn a_taken_over_pane_does_not_keep_an_unverified_prompt_cover() {
        use std::os::fd::FromRawFd;

        let dir = scratch("cover");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both pointers are writable; null arguments select the PTY defaults.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors owned only by this test.
        let (master, _slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let record = proto::Pane {
            pane: "p1".into(),
            harness: Some("claude".into()),
            agent_state: proto::AgentState::Idle.into(),
            prompt_covered_by: Some("a menu that was dismissed during handoff".into()),
            ..Default::default()
        };
        let mut session = shared.lock();
        session
            .adopt(
                record,
                Grid::FALLBACK,
                master,
                None,
                b"",
                Resuming {
                    detection: None,
                    program_status_group: None,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: None,
                    resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_maker_closed: false,
                    hidden_from: None,
                    delegations: &[],
                    episodes: &crate::episodes::Saved::default(),
                },
            )
            .unwrap();
        assert_eq!(session.snapshot().panes[0].prompt_covered_by, None);
        session.close_everything();
    }

    #[test]
    fn a_pane_handed_over_in_no_tab_is_found() {
        let tab = |name: &str, panes: [&str; 2]| Tab {
            name: name.to_string(),
            label: proto::Label::default(),
            color: None,
            zoomed: None,
            layout: Layout {
                root: Some(Node::Split {
                    axis: tree::Axis::Columns,
                    ratio: 0.5,
                    first: Box::new(Node::Pane(panes[0].to_string())),
                    second: Box::new(Node::Pane(panes[1].to_string())),
                }),
                ..Layout::default()
            },
            hidden: false,
            helpers_of: None,
            layout_generation: 0,
            local_float_revision: 0,
        };
        let tabs = [tab("t1", ["p1", "p2"]), tab("t2", ["p3", "p4"])];
        assert_eq!(in_no_tab(["p1", "p4"].into_iter(), &tabs), None);
        assert_eq!(in_no_tab(["p1", "p5", "p2"].into_iter(), &tabs), Some("p5"));
    }

    /// A client waits for `restored` before deciding a saved tab is gone, so it arrives even
    /// when the file holding what was lost cannot be kept aside, and says nothing is saved.
    #[test]
    fn restored_arrives_when_what_was_lost_cannot_be_kept_aside() {
        let dir = scratch("unkept");
        // No file there to copy.
        let (shared, mut events) = session(&dir.join("daemon.state.json"));
        let lost = Lost { tabs: vec!["t1".to_string()], panes: vec!["p1".to_string()] };
        finish_restore(&shared, lost, None);
        let expected = proto::Restored {
            lost_tabs: vec!["t1".to_string()],
            lost_panes: vec!["p1".to_string()],
            saving_stopped: true,
        };
        assert_eq!(next_event(&mut events), Payload::Restored(expected));
        assert!(!shared.lock().restoring);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restored_arrives_when_restoring_failed_partway() {
        let dir = scratch("failed");
        let (shared, mut events) = session(&dir.join("daemon.state.json"));
        finish_restore(&shared, Lost::default(), Some("a bug"));
        let expected = proto::Restored { saving_stopped: true, ..proto::Restored::default() };
        assert_eq!(next_event(&mut events), Payload::Restored(expected));
        assert!(!shared.lock().restoring);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A directory on a hung mount never answers whether it is there, and restoring must not
    /// wait on it: the pane starts at home instead. Several of them cost one wait, not one each.
    #[test]
    fn directories_that_do_not_answer_are_given_up_on_together() {
        let hung = |_: &Path| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            true
        };
        let asked = std::time::Instant::now();
        let patience = std::time::Duration::from_millis(500);
        let paths = (0..5).map(|n| PathBuf::from(format!("/hung/{n}")));
        let found = probe_directories(paths, patience, hung);
        assert_eq!(found.len(), 5);
        assert!(found.values().all(Option::is_none));
        assert!(asked.elapsed() < patience * 2, "{:?} for five", asked.elapsed());

        let gone = PathBuf::from("/nonexistent/directory");
        let found = probe_directories(
            [PathBuf::from("/"), gone.clone(), PathBuf::from("/")],
            DIRECTORY_PATIENCE,
            Path::is_dir,
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[Path::new("/")], Some(true));
        assert_eq!(found[&gone], Some(false));
    }

    fn replace_request() -> Service {
        Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::Replace(session_request::Replace {
                program: Some("/bin/false".to_string()),
                data: None,
            })),
        })
    }

    fn outcome(handled: Handled) -> Outcome {
        match handled {
            Handled::Reply(reply) | Handled::Snapshot(reply) => reply.outcome,
            _ => Outcome::Done,
        }
    }

    /// Until every saved tab is back, the session holds less than it will, and a handoff would
    /// hand over less. And one handoff at a time: two asked at once both get as far as the
    /// program's launch, and the second is refused when it would mark the session.
    #[test]
    fn a_daemon_restoring_or_already_being_replaced_is_not_replaced() {
        let dir = scratch("replace");
        let (shared, events) = session(&dir.join("daemon.state.json"));
        let asker = Outbox::open(&events).unwrap();
        assert_eq!(outcome(shared.lock().handle(replace_request(), &asker)), Outcome::Refused);
        shared.lock().restoring = false;
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert_eq!(shared.lock().begin_replacing(), Ok(()));
        assert!(shared.lock().begin_replacing().is_err(), "the second is refused once marked");
        assert_eq!(outcome(shared.lock().handle(replace_request(), &asker)), Outcome::Refused);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What is handed over is what the session held when the handoff began, so while it runs a
    /// request that would change that is refused, and one that only reads is served.
    #[test]
    fn a_daemon_being_replaced_serves_only_what_changes_nothing() {
        let dir = scratch("replacing");
        let (shared, events) = session(&dir.join("daemon.state.json"));
        let asker = Outbox::open(&events).unwrap();
        shared.lock().restoring = false;
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert_eq!(shared.lock().begin_replacing(), Ok(()));
        let close = Service::Tab(proto::TabRequest {
            request: Some(tab_request::Request::Close(tab_request::Close {
                tab: "t1".to_string(),
            })),
        });
        let snapshot = Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::Snapshot(session_request::Snapshot {})),
        });
        assert_eq!(outcome(shared.lock().handle(close.clone(), &asker)), Outcome::Refused);
        assert_eq!(outcome(shared.lock().handle(snapshot, &asker)), Outcome::Done);
        shared.lock().not_replaced();
        assert_eq!(outcome(shared.lock().handle(close, &asker)), Outcome::NotThere);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The persist thread's copy and the stop's hand-over happen in holds of one lock, so a
    /// copy after the stop's must see that it has begun, never the closed session.
    #[test]
    fn a_stopping_session_hands_over_what_it_held_and_offers_nothing_after() {
        let dir = scratch("stopping");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        assert!(shared.lock().saved_unless_stopping().is_some());
        shared.lock().close_everything();
        assert_eq!(shared.lock().saved_unless_stopping(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn silence_stays_none_when_adapter_does_not_declare_reports() {
        let dir = scratch("silence-reports");
        let manifest = "id = \"__ID__\"\n[[rules]]\nid = \"idle\"\nstate = \"idle\"\n\
                        priority = 10\nregion = \"whole_recent\"\ncontains = [\"$\"]\n";
        let inbox_only = dir.join("inbox-only");
        std::fs::create_dir_all(&inbox_only).unwrap();
        std::fs::write(inbox_only.join("manifest.toml"), manifest.replace("__ID__", "inbox-only"))
            .unwrap();
        std::fs::write(
            inbox_only.join("adapter.toml"),
            "contract = 1\nname = \"Inbox Only\"\n[inbox]\ntransport = \"unix-line\"\n\
             environment = \"INBOX_ONLY\"\nwake = '{\"t\":{text:json}}'\n",
        )
        .unwrap();
        let reporting = dir.join("reporting");
        std::fs::create_dir_all(&reporting).unwrap();
        std::fs::write(reporting.join("manifest.toml"), manifest.replace("__ID__", "reporting"))
            .unwrap();
        std::fs::write(
            reporting.join("adapter.toml"),
            "contract = 1\nname = \"Reporting\"\nreports = true\n",
        )
        .unwrap();
        let (manifests, warnings) = Manifests::load(&muster_detect::Sources {
            harnesses: Some(&dir),
            ..muster_detect::Sources::default()
        });
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(silence(Some("inbox-only"), Some(&manifests)), proto::Adapter::None);
        assert_eq!(silence(Some("reporting"), Some(&manifests)), proto::Adapter::Silent);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_with_maker_checks_expect_guards_under_the_session_lock() {
        use std::os::fd::FromRawFd;

        let dir = scratch("cwm");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both pointers are writable; null arguments select the PTY defaults.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors owned only by this test.
        let (master, _slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let record = proto::Pane {
            pane: "h1".into(),
            maker: Some("m1".into()),
            maker_closed: true,
            harness: Some("claude".into()),
            session: Some("s2".into()),
            agent_state: proto::AgentState::Idle.into(),
            orphan: Some(proto::PaneOrphan {
                maker: "m1".into(),
                number: 2,
                since_ms: 100,
                maker_label: None,
                maker_closing: 2,
                kept: false,
            }),
            ..Default::default()
        };
        let mut session = shared.lock();
        session
            .adopt(
                record,
                Grid::FALLBACK,
                master,
                None,
                b"",
                Resuming {
                    detection: None,
                    program_status_group: None,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: Some("s2"),
                    resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_maker_closed: false,
                    hidden_from: None,
                    delegations: &[],
                    episodes: &crate::episodes::Saved::default(),
                },
            )
            .unwrap();
        session.tabs.push(Tab {
            name: "t1".into(),
            label: proto::Label::default(),
            color: None,
            zoomed: None,
            layout: Layout { root: Some(Node::Pane("h1".into())), ..Layout::default() },
            hidden: false,
            helpers_of: Some("m1".into()),
            layout_generation: 0,
            local_float_revision: 0,
        });
        let stale = Expect { session: Some(Want::Is("s1".into())), ..Expect::default() };
        assert_eq!(session.close_with_maker("h1", &stale, None), Err(Ok(GuardWord::Session)));
        assert!(session.runs("h1"), "stale session guard must leave the orphan open");

        let mut stale_orphan = Expect::default();
        stale_orphan
            .episodes
            .insert(muster_verbs::Episode::Orphan, muster_verbs::EpisodeWant::Number(1));
        assert_eq!(session.close_with_maker("h1", &stale_orphan, None), Err(Ok(GuardWord::Orphan)));
        assert!(session.runs("h1"), "stale orphan episode guard must leave the orphan open");

        let mut current = Expect { session: Some(Want::Is("s2".into())), ..Expect::default() };
        current
            .episodes
            .insert(muster_verbs::Episode::Orphan, muster_verbs::EpisodeWant::Number(2));
        assert_eq!(session.close_with_maker("h1", &current, None), Ok(()));
        assert!(!session.runs("h1"), "matching guards close the orphan");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn adopt_test_pane(session: &mut Session, pane: &str, tab: &str) -> OwnedFd {
        use std::os::fd::FromRawFd;

        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both pointers are writable; null arguments select the PTY defaults.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors owned only by this test.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let record = proto::Pane {
            pane: pane.into(),
            harness: Some("claude".into()),
            agent_state: proto::AgentState::Idle.into(),
            ..Default::default()
        };
        session
            .adopt(
                record,
                Grid::FALLBACK,
                master,
                None,
                b"",
                Resuming {
                    detection: None,
                    program_status_group: None,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: None,
                    resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_maker_closed: false,
                    hidden_from: None,
                    delegations: &[],
                    episodes: &crate::episodes::Saved::default(),
                },
            )
            .unwrap();
        session.tabs.push(Tab {
            name: tab.into(),
            label: proto::Label::default(),
            color: None,
            zoomed: None,
            layout: Layout { root: Some(Node::Pane(pane.into())), ..Layout::default() },
            hidden: false,
            helpers_of: None,
            layout_generation: 0,
            local_float_revision: 0,
        });
        slave
    }

    fn report_unnumbered_close(session: &mut Session, now_ms: u64) {
        let closed = pane_request::MakerClosed { maker: "m1".into(), ..Default::default() };
        assert_eq!(session.maker_closed(&closed, None, now_ms).outcome, Outcome::Done);
    }

    fn adopt_test_helper(session: &mut Session, pane: &str, tab: &str) -> OwnedFd {
        let slave = adopt_test_pane(session, pane, tab);
        session.panes.last_mut().unwrap().record.maker = Some("m1".into());
        slave
    }

    #[test]
    fn unnumbered_closes_of_a_maker_in_one_millisecond_have_times_of_their_own() {
        let dir = scratch("uclose");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slaves = ["h1", "h2"].map(|pane| adopt_test_helper(&mut session, pane, pane));
        let closed_at_ms = |session: &Session| {
            let orphans = session.panes.iter().map(|pane| pane.record.orphan.as_ref().unwrap());
            let times: BTreeSet<u64> = orphans.map(|orphan| orphan.since_ms).collect();
            assert_eq!(times.len(), 1, "one close has one time: {times:?}");
            times.into_iter().next().unwrap()
        };

        report_unnumbered_close(&mut session, 1_000);
        let first_ms = closed_at_ms(&session);
        session.adopt_helpers("m1", None);
        report_unnumbered_close(&mut session, 1_000);
        assert_ne!(first_ms, closed_at_ms(&session));
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reopening_reclaims_only_the_orphans_it_was_asked_about() {
        let dir = scratch("uorphan");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _before = adopt_test_helper(&mut session, "h1", "t1");
        report_unnumbered_close(&mut session, 1_000);
        let asked = session.orphans_before("m1", 1);
        let _after = adopt_test_helper(&mut session, "h2", "t2");
        report_unnumbered_close(&mut session, 2_000);

        session.adopt_orphans("m1", &asked);
        let orphans: Vec<bool> =
            session.panes.iter().map(|pane| pane.record.maker_closed).collect();
        assert_eq!(orphans, [false, true], "h2's maker closed after the ask");
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dialog_reply_cannot_settle_a_new_pane_with_the_same_id() {
        let dir = scratch("dialog-notice");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let open_at_dialog = |session: &mut Session, tab| {
            let slave = adopt_test_pane(session, "p1", tab);
            let pane = session.panes.last_mut().unwrap();
            pane.record.agent_state = proto::AgentState::Blocked.into();
            pane.episodes.block(&mut pane.record, true, true, 1_000);
            pane.body.terminal_mut().unwrap().block =
                Some(Block { since_ms: 1_000, notice: BlockNotice::Unsent });
            assert_eq!(pane.record.block.unwrap().number, 1);
            slave
        };
        let _first_pane = open_at_dialog(&mut session, "t1");
        let first = session.claim_person_notice("p1", Some(1)).unwrap().unwrap();
        session.remove("p1", proto::CloseReason::Requested, None);
        let _next_pane = open_at_dialog(&mut session, "t2");
        let next = session.claim_person_notice("p1", Some(1)).unwrap().unwrap();

        session.finish_person_notice("p1", first, true);
        assert_eq!(session.claim_person_notice("p1", Some(1)).unwrap_err().word, "busy");
        session.finish_person_notice("p1", next, false);
        assert!(session.claim_person_notice("p1", Some(1)).unwrap().is_some());
    }

    #[test]
    fn a_pane_exiting_during_a_failed_handoff_flushes_its_closed_verb_endings() {
        use std::time::{Duration, Instant};

        let dir = scratch("ho-exit");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slave1 = adopt_test_pane(&mut session, "p1", "t1");
        let asked = ready_line::Asked {
            text: "hi".into(),
            chore: false,
            use_id: UseId("u-handoff-1".into()),
            expect: Expect::default(),
            give_up_at: Instant::now() + Duration::from_mins(1),
        };
        assert!(session.panes[0].body.terminal_mut().unwrap().ready.ask(asked));

        session.replacing = Replacing::Underway;
        session.remove("p1", proto::CloseReason::Exited, Some(0));
        assert_eq!(session.deferred_verb_endings.len(), 1);
        assert_eq!(session.deferred_verb_endings[0].0, "p1");
        assert_eq!(session.deferred_verb_endings[0].2.len(), 1);
        assert_eq!(
            session.deferred_verb_endings[0].2[0].ending,
            muster_verbs::Ending::refused(muster_verbs::Reason::NoPane)
        );
        assert!(!session.not_replaced());
        assert!(session.deferred_verb_endings.is_empty());
        assert_eq!(
            session.verbs.drain_ended_for_test(),
            vec![(
                UseId("u-handoff-1".into()),
                muster_verbs::Ending::refused(muster_verbs::Reason::NoPane),
            )]
        );

        // A succeeded handoff discards deferred endings instead of flushing them.
        let _slave2 = adopt_test_pane(&mut session, "p2", "t2");
        let asked2 = ready_line::Asked {
            text: "hi".into(),
            chore: false,
            use_id: UseId("u-handoff-2".into()),
            expect: Expect::default(),
            give_up_at: Instant::now() + Duration::from_mins(1),
        };
        assert!(session.panes[0].body.terminal_mut().unwrap().ready.ask(asked2));
        session.replacing = Replacing::Underway;
        session.remove("p2", proto::CloseReason::Exited, Some(0));
        assert_eq!(session.deferred_verb_endings.len(), 1);
        let _ = session.replaced(99, "0.30.0".into());
        assert!(session.deferred_verb_endings.is_empty());
        assert!(session.verbs.drain_ended_for_test().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
