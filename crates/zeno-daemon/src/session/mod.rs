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

mod attention;
mod attribution;
mod events;
mod handoff;
mod helpers;
mod layout;
mod lifecycle;
mod panes;
mod plugins;
mod questions;
mod reopen;
mod reports;
mod restore;
mod resume;
mod schedules;
mod settings;
mod verbs;
mod window_float;
pub(crate) mod workspace;

use events::{live_record, pending_work, replaced, sync_episodes, sync_last_input};
pub(crate) use handoff::SavedResumeLeft;
pub(crate) use handoff::{HANDING_OVER, HandedPane, Handing, Replacement, Resuming};
use handoff::{PREDECESSOR_STAYS, Replacing, changes_anything};
pub(crate) use helpers::Orphans;
use layout::{Target, place_in, put_back};
pub(crate) use layout::{grid, node_from_record, node_record, side, valid_name, valid_ratio};
use panes::given_name;
pub(crate) use panes::{Close, Programless, Starting};
pub(crate) use plugins::OwnWorkspace;
use plugins::applying;
use reopen::{REOPEN_CLOSED_MINUTES, Reopening, StartedPane};
pub(crate) use reopen::{ReopeningProgramless, asking_back, carry_out, reopen_here};
pub(crate) use reports::{PromptReport, Turn};
use reports::{is_waiting, silence};
use restore::{Launched, ProgramLaunch, Started, flag_names, saved_pane};
pub(crate) use restore::{restore, saved_document};
pub(crate) use resume::shares_sessions;
pub(crate) use schedules::{PaneStanding, RunPlaces};
pub(crate) use settings::Loading;
use settings::harness_has_resume;
use verbs::close_facts;
pub(crate) use verbs::{Asking, Bound, Queueing, Refused, compact_lines, then_prompt};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};

use proto::answer::Detail;
use zeno_core::diagnostics::log::LogLevel;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::version::FLOATING_PANES;
use zeno_daemon_proto::{self as proto, making};

use crate::pane_program::PanePrograms;
use crate::restart::Restarting;
use proto::event::Event as Payload;
use proto::request::Service;
use proto::{Outcome, pane_request, session_request, tab_request};

use crate::api::{Api, Cause};
use crate::attention::Attention;
use crate::canvas::Store;
use crate::clock;
use crate::compaction;
use crate::control::Outbox;
use crate::counted::{Counted, Counting};
use crate::daemon_log::DaemonLog;
use crate::data::Data;
use crate::detect::{self, Detecting};
use crate::effects::{self, Reports};
use crate::messages::{Doorbell, Messages, Peers};
use crate::operations::{Operations, Record};
use crate::pane::{Ended, OnGrid, Pane, PaneIo, TerminalPane};
use crate::pane_screen::PaneScreen;
use crate::pane_types::Types;
use crate::persist::{self, Persister, Tab};
use crate::program_resume;
use crate::ready_line;
use crate::screen::{self, Appearance, Settled};
use crate::scrollback::{self, Saver};
use crate::server::Socket;
use crate::spawn;
use crate::telemetry::{self, Telemetry};
use zeno_verbs::PaneFacts;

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
    pub(crate) session: Counted<Session>,
    pub(crate) images: crate::images::Images,
    pub(crate) canvases: Store,
    pub(crate) overlays: Arc<Mutex<crate::overlays::Overlays>>,
    /// The input connections that clients hold open.
    pub(crate) inputs: crate::input::Connections,
    /// In-flight agent restarts, drained before a daemon handoff freezes the session.
    pub(crate) restarts: Arc<crate::restart::Restarts>,
    /// Writes panes' scrollback to disk, and reads it back for a pane restored or reopened.
    pub(crate) scrollback: Arc<Saver>,
    /// Messages between agents, under a lock of their own (see [`crate::messages`]).
    pub(crate) messages: Counted<Messages>,
    /// Held while prompt reports are taken from the session and applied to the messages, so two
    /// threads apply them in the order they were made, and a thread finding none left knows the
    /// one before it has applied its own. Taken before either lock above.
    pub(crate) applying_prompt_reports: Mutex<()>,
    /// Rings agents in panes once they can be rung.
    pub(crate) doorbell: Doorbell,
    /// Links to other machines' daemons, which groups span machines over.
    pub(crate) peers: Arc<Peers>,
    pub(crate) machine_links: crate::machine_links::MachineLinks,
    pub(crate) copies: crate::copies::Copies,
    pub(crate) work: crate::work::Work,
    /// The programs that power panes.
    pub(crate) pane_programs: Arc<PanePrograms>,
    /// The manifests panes are detected by, which the doorbell reads a prompt with too.
    pub(crate) detecting: Arc<Detecting>,
    /// Told when the daemon should exit, and why.
    pub(crate) stopping: Sender<Stop>,
    pub(crate) instance: u64,
    pub(crate) socket: Socket,
    /// Every API connection and its subscription, which code holding either lock above publishes
    /// to (MIP-10, Fencil: public-api-own-schema-and-version).
    pub(crate) api: Arc<Api>,
    /// The Lua plugins, which both locks above tell what they accepted.
    pub(crate) plugins: crate::plugins::Plugins,
    /// The commands this daemon runs at set times, under a lock of their own.
    pub(crate) schedules: crate::schedules::Schedules,
    /// What this workstation's windows hold, under a lock of its own. Taken after the session's.
    pub(crate) workspace: Arc<crate::workspace::Workspace>,
    pub(crate) telemetry: Arc<Telemetry>,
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
        let scrollback = Arc::new(Saver::start(Arc::new(scrollback::Store::beside(&socket.path))));
        let schedules = crate::schedules::Schedules::new(&socket.path);
        let workspace = Arc::new(crate::workspace::Workspace::new(&socket.path));
        let identity = crate::api::identity::of(&socket.path);
        let restarts = Arc::new(crate::restart::Restarts::default());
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
            let work = crate::work::Work::new(shared.clone());
            let pane_programs = PanePrograms::new(shared.clone());
            let shared = shared.clone();
            let ended: Ended = Arc::new(move |serial, status| {
                if let Some(shared) = shared.upgrade() {
                    shared.lock().ended(serial, status);
                }
            });
            let mut settings = settings.unwrap_or_default();
            settings.shell.get_or_insert_default();
            // Before any pane comes back: with saving off, what an earlier run saved is deleted
            // and no pane is given it.
            scrollback.set_on(settings.persist_scrollback.unwrap_or(true));
            let settled = Arc::new(Settled {
                generation: 0,
                appearance: Appearance::of(&settings),
                scrollback: screen::scrollback_bytes(&settings),
                scroll_multiplier: settings.scroll_multiplier.unwrap_or(1.0),
                commands: crate::command_status::CommandSettings::of(&settings),
            });
            let telemetry =
                Arc::new(Telemetry::beside(&socket.path, telemetry::settings_of(&settings)));
            let detecting = Detecting::start(detection, Arc::clone(&telemetry));
            let api = crate::api::of_daemon(&socket.path, instance);
            api.set_plugin_feed(plugins.feed());
            let mut messages = Messages::load(&socket.path, Arc::clone(&api));
            messages.tell_plugins(crate::plugins::MessageObserver::new(plugins.feed()));
            let human = messages.human();
            let joined = messages.joined();
            let peers = Arc::new(Peers::beside(&socket.path));
            let overlays = Arc::new(Mutex::new(crate::overlays::Overlays::default()));
            Shared {
                overlays: Arc::clone(&overlays),
                inputs: crate::input::Connections::default(),
                images: crate::images::Images::beside(&socket.path),
                canvases: Store::beside(&socket.path),
                restarts: Arc::clone(&restarts),
                scrollback: Arc::clone(&scrollback),
                messages: Counted::new(messages),
                applying_prompt_reports: Mutex::new(()),
                doorbell: Doorbell::default(),
                peers: Arc::clone(&peers),
                machine_links: crate::machine_links::MachineLinks::beside(&socket.path),
                copies: crate::copies::Copies::default(),
                work,
                pane_programs: Arc::clone(&pane_programs),
                detecting: Arc::clone(&detecting),
                session: Counted::new(Session {
                    instance,
                    seq: 0,
                    tabs: Vec::new(),
                    panes: Vec::new(),
                    settings,
                    warned_missing_shell: Arc::default(),
                    types: Types::new(Arc::clone(&pane_programs)),
                    views_stopped: false,
                    predecessor_sends_keys: false,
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
                    overlay_features: HashMap::new(),
                    overlays,
                    canvas_subscribers: HashSet::new(),
                    attending: HashSet::new(),
                    runs_core_actions: Vec::new(),
                    panes_on_screen: HashMap::new(),
                    core_actions: Arc::default(),
                    questions: questions::PaneQuestions::default(),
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
                    starting_with_code: HashSet::new(),
                    starting_quick_terminal: false,
                    workspace_store: Arc::clone(&workspace),
                    identity,
                    settling_window_floats: false,
                    naming: HashMap::new(),
                    released: VecDeque::new(),
                    callsigns_elsewhere: Vec::new(),
                    closes: VecDeque::new(),
                    peers,
                    closing_by: None,
                    closed_by: None,
                    closed: closed_panes,
                    persister,
                    scrollback,
                    log,
                    stopping: false,
                    restoring,
                    restored_from_file: false,
                    replacing: Replacing::No,
                    restarts,
                    stop_deferred: false,
                    deferred_verb_endings: Vec::new(),
                    deferred_closes: Vec::new(),
                    api: Arc::clone(&api),
                    api_panes: BTreeMap::new(),
                    api_pane_closes: VecDeque::new(),
                    back_next_run: Vec::new(),
                    tab_peers: Vec::new(),
                    cause: None,
                    pane_operations: Operations::from_saved(pane_operations),
                    delegations: crate::delegation::Delegations::default(),
                    plugins: crate::plugins::PaneObserver::new(plugins.feed()),
                    schedules: schedules.observer(),
                    telemetry: Arc::clone(&telemetry),
                    plugin_actions: proto::PluginActions::default(),
                    plugin_order: Vec::new(),
                    workspace: None,
                    verbs: plugins.verbs(),
                }),
                stopping,
                instance,
                socket,
                api,
                plugins,
                schedules,
                workspace,
                telemetry,
            }
        });
        // Not from inside `new_cyclic`: until it returns, the weak handle cannot be upgraded, and
        // the watcher would read that as the daemon having stopped and end for good.
        let (stopping, reloading) = (Arc::downgrade(&built), Arc::downgrade(&built));
        let watching_sync = Arc::downgrade(&built);
        let mut harness_watch = crate::machine_links::HarnessWatch::default();
        detect::watch_directories(
            Arc::clone(&built.detecting),
            move || stopping.upgrade().is_none_or(|shared| shared.lock().stopping),
            move || {
                if let Some(shared) = reloading.upgrade() {
                    shared.reload_overrides();
                }
            },
            move || {
                if let Some(shared) = watching_sync.upgrade() {
                    crate::machine_links::MachineLinks::watch_harnesses(
                        &shared,
                        &mut harness_watch,
                    );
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
        Locked { session: Some(self.session.lock("daemon.session")), doorbell: &self.doorbell }
    }

    pub(crate) fn messages(&self) -> Counting<'_, Messages> {
        self.messages.lock("daemon.messages")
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
        let zeno_home = zeno_daemon_proto::install::zeno_home(|name| std::env::var(name).ok());
        let resume_rules = zeno_home.as_ref().map(|home| home.join("resume.toml"));
        let executable = zeno_daemon_client::responsibility::daemon_executable().ok();
        let detection = detect::Directories {
            shipped: detect::shipped_harnesses(executable.as_deref()),
            synced: zeno_home.as_deref().map(zeno_daemon_proto::install::synced_harnesses),
            harnesses: zeno_home.as_ref().map(|home| home.join("harnesses")),
            packages: zeno_home.as_deref().map(zeno_core::packages::root),
            synced_packages: zeno_home.as_deref().map(zeno_daemon_proto::install::synced_packages),
            overrides: zeno_home.map(|home| home.join("agent-detection")),
        };
        let reachable =
            spawn::Reachable { daemon: executable.clone(), socket: socket.to_path_buf() };
        Places { home, detection, resume_rules, reachable, executable, data, log }
    }
}

/// The session, locked. Letting go of it does whatever work on panes' terminals the holder
/// left deferred, once the lock is released.
pub(crate) struct Locked<'a> {
    session: Option<Counting<'a, Session>>,
    /// Woken after changes to panes that the doorbell needs to record or act on.
    doorbell: &'a Doorbell,
}

impl Locked<'_> {
    /// How often the session may have changed ([`Counted::changes`]).
    pub(crate) fn changes(&self) -> u64 {
        self.session.as_ref().expect("held until dropped").changes()
    }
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
        let Some(mut locked) = self.session.take() else { return };
        let session = locked.uncounted();
        let deferred = std::mem::take(&mut session.deferred);
        let presence_changed = std::mem::take(&mut session.presence_changed);
        let wake_doorbell = std::mem::take(&mut session.orphaned_helpers)
            || presence_changed
            || !session.reopens.is_empty()
            || !session.closes.is_empty();
        drop(locked);
        for work in deferred {
            work.run();
        }
        if wake_doorbell {
            self.doorbell.nudge();
        }
    }
}

/// Work on a pane's terminal that a request caused, done once the session is unlocked.
enum Deferred {
    HangUp(Box<Pane>, proto::DetachReason),
    Settle(OnGrid, Arc<Settled>),
}

impl Deferred {
    fn run(self) {
        match self {
            Deferred::HangUp(pane, reason) => pane.hang_up(reason),
            Deferred::Settle(pane, settled) => pane.settle(&settled),
        }
    }
}

#[expect(clippy::struct_excessive_bools, reason = "independent facts about one daemon run")]
pub(crate) struct Session {
    overlay_features: HashMap<u64, zeno_core::overlay::Features>,
    overlays: Arc<Mutex<crate::overlays::Overlays>>,
    instance: u64,
    /// The last event's sequence number.
    seq: u64,
    /// In the order they were opened.
    tabs: Vec<Tab>,
    /// In the order they were opened. Every pane is in exactly one tab's tree.
    panes: Vec<Pane>,
    settings: proto::Settings,
    warned_missing_shell: Arc<AtomicBool>,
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
    /// When the last parent's close reported without its number was taken to happen.
    last_unnumbered_close_ms: u64,
    /// The helpers that closed with a parent reopened since, for the doorbell's thread to reopen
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
    canvas_subscribers: HashSet<u64>,
    /// The API's connections, told when this daemon's state as a source changes and when a
    /// pane does.
    api: Arc<Api>,
    /// Each pane as the API last described it, which the snapshot holds and a change is weighed
    /// against (`api::panes::news`).
    api_panes: BTreeMap<String, zeno_api::Pane>,
    api_pane_closes: VecDeque<zeno_api::PaneClosed>,
    /// The panes this daemon closed by stopping, which its next run brings back.
    back_next_run: Vec<zeno_api::ReopenablePane>,
    tab_peers: Vec<Weak<crate::messages::peer::Link>>,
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
    /// The panes each of those apps shows, by connection. One that has not said is not here.
    panes_on_screen: HashMap<u64, HashSet<String>>,
    /// The `core.` actions handed to those apps and not yet ended.
    pub(crate) core_actions: Arc<crate::core_actions::CoreActions>,
    questions: questions::PaneQuestions,
    /// What waits for the human, per group, as last told to the windows, with the order the
    /// message service decided it in: two posts decided one after the other can reach here the
    /// other way round, and the older must not overwrite the newer.
    human: BTreeMap<String, (u64, proto::msg_answer::Notice)>,
    /// The panes asking for the human, and their presence (MIP-10, section 4; Fencil:
    /// public-api-subscription-events-and-budgets).
    attention: Attention,
    /// The agents that joined messaging by names of their own, which no pane is drawn, nor given
    /// while they are live, as messaging keeps them.
    joined: crate::messages::Joined,
    /// The daemon's own environment, which every pane's starts from.
    inherited: Vec<(OsString, OsString)>,
    resume_policy: program_resume::Policy,
    types: Types,
    /// The panes' types were stopped for a handoff, and start again if it fails.
    views_stopped: bool,
    /// Whether the daemon this one replaced may still send keys for the panes' types.
    predecessor_sends_keys: bool,
    /// Where a pane starts when nothing says where.
    home: PathBuf,
    /// The plugin settings an app last pushed, with their directories placed on this machine.
    pushed_plugin_settings: crate::plugins::PlacedPluginSettings,
    /// The harness and directory each pane's plugin settings were last worked out for, while
    /// the pushed settings depend on them.
    plugin_placements: HashMap<String, (Option<String>, String)>,
    /// The `plugin.toml` of each plugin the worker last loaded, by name, which a pane's own
    /// settings are checked against.
    plugin_manifests: BTreeMap<String, zeno_lua::loader::Manifest>,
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
    /// The panes being started whose type runs code, which count toward `max_typed_panes`.
    starting_with_code: HashSet<String>,
    starting_quick_terminal: bool,
    /// Where this workstation's windows are kept, for settling the panes floating over them
    /// (`workspace::Session::settle_window_floats`). Its lock is taken after the session's.
    workspace_store: Arc<crate::workspace::Workspace>,
    /// This daemon's identity, which a pane floating over one of its windows names.
    identity: String,
    /// Set while the floats are being settled, so that a change made in settling them does not
    /// begin again.
    settling_window_floats: bool,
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
    peers: Arc<Peers>,
    /// The pane `close_pane` is closing, with the pane whose agent asked.
    closing_by: Option<panes::ClosingBy>,
    /// Who closed the pane whose `PaneClosed` is emitted next, for the plugins' `pane.closed`.
    closed_by: Option<String>,
    /// The closed panes a reopen can still bring back, oldest first, at most
    /// [`zeno_daemon_proto::CLOSED_PANES_KEPT`].
    /// One past its time is dropped whenever the list is next looked at.
    closed: Vec<persist::ClosedPane>,
    /// Writes down what a restart needs, whenever it changes.
    persister: Arc<Persister>,
    scrollback: Arc<Saver>,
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
    /// In-flight agent restarts shared with [`Shared::restarts`].
    restarts: Arc<crate::restart::Restarts>,
    /// Set when a stop was asked for while a handoff ran, to be carried out if it fails.
    stop_deferred: bool,
    /// Verb endings from panes that exited while a handoff was under way: flushed if the handoff
    /// fails (`not_replaced`), and discarded if it succeeds (`replaced`).
    deferred_verb_endings: Vec<(String, Vec<compaction::Event>, Vec<ready_line::Ended>)>,
    /// What to record of those panes, kept and discarded the same way.
    deferred_closes: Vec<zeno_core::telemetry::TelemetryEvent>,
    /// Active delegated attachment tokens (`ZENO_PANE_TOKEN`), bound to live terminal clients.
    delegations: crate::delegation::Delegations,
    /// What the Lua plugins were last told of each pane.
    plugins: crate::plugins::PaneObserver,
    /// Told of each pane nothing can bring back.
    schedules: crate::schedules::Observer,
    telemetry: Arc<Telemetry>,
    plugin_actions: proto::PluginActions,
    plugin_order: Vec<String>,
    /// What this workstation's windows hold, as `crate::workspace` last said it, for a
    /// snapshot to carry. None while this daemon keeps no workspace.
    workspace: Option<proto::WorkspaceSnapshot>,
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
            zoomed_panes: self.zoomed_panes.clone(),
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
    /// Why it was refused, in the word that a verb ends with. None when there is no better one than
    /// `cannot`.
    pub(crate) refused_as: Option<zeno_verbs::Reason>,
    pub(crate) detail: Option<Box<Detail>>,
}

impl Reply {
    fn with(outcome: Outcome, reason: String) -> Reply {
        Reply { outcome, reason, refused_as: None, detail: None }
    }

    pub(crate) fn done() -> Reply {
        Reply::with(Outcome::Done, String::new())
    }

    fn already() -> Reply {
        Reply::with(Outcome::AlreadySo, String::new())
    }

    pub(crate) fn not_there(what: impl Into<String>) -> Reply {
        Reply::with(Outcome::NotThere, what.into())
    }

    pub(crate) fn refused(why: impl Into<String>) -> Reply {
        Reply::with(Outcome::Refused, why.into())
    }

    /// Taken, and `why` it is not done yet.
    pub(crate) fn queued(why: String) -> Reply {
        Reply::with(Outcome::Queued, why)
    }

    fn ended(result: Result<(), String>) -> Reply {
        result.map_or_else(Reply::refused, |()| Reply::done())
    }

    pub(crate) fn unsupported() -> Reply {
        Reply::refused(
            "this daemon does not know that request: it is empty, or newer than the protocol \
             this daemon speaks",
        )
    }
}

/// Why a request about the daemon's log is refused when there is none.
const LOG_OFF: &str = "this daemon's log is off: it was started with ZENO_LOG=0";

/// What handling a request came to.
#[derive(Debug)]
pub(crate) enum Handled {
    Reply(Reply),
    /// A pane to start with the session unlocked, then finish with [`Session::started`].
    Start(Box<Starting>),
    /// A closed pane with no program to bring back, once what it shows is read with the session
    /// unlocked ([`ReopeningProgramless::read`]).
    Reopen(Box<ReopeningProgramless>),
    /// A pane's text to read with the session unlocked, since a long page takes a while to
    /// format. It holds the pane's lock a batch of rows at a time.
    Read(Box<Reading>),
    Find(Finding),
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
    /// A plugin's records to read from the log's files with the session unlocked, since they
    /// hold up to 8 MiB.
    PluginLog(Box<ReadingPluginLog>),
    /// A question about the schedules, answered with the session unlocked: they have a lock of
    /// their own, and write a file.
    Schedule(Box<proto::ScheduleRequest>),
    ConfigSchedules(Box<proto::SetConfigSchedules>),
    /// A request about the workspace, which takes the session's lock itself and writes a file
    /// once it has let go.
    Workspace(Box<proto::WorkspaceRequest>),
}

/// A `ReadPluginLog` the daemon can answer: its log is on, and the level is one.
#[derive(Debug)]
pub(crate) struct ReadingPluginLog {
    log: PathBuf,
    name: String,
    level: Option<LogLevel>,
    last: u32,
}

impl ReadingPluginLog {
    pub(crate) fn read(&self) -> Reply {
        let last = usize::try_from(self.last).unwrap_or(usize::MAX);
        match crate::daemon_log::plugin_records(&self.log, &self.name, self.level, last) {
            Ok(lines) => Reply {
                detail: Some(Box::new(Detail::PluginLog(proto::PluginLog { lines }))),
                ..Reply::done()
            },
            Err(why) => Reply::refused(why),
        }
    }
}

/// A `pane.read` whose pane has been found.
#[derive(Debug)]
pub(crate) struct Reading {
    screen: Arc<PaneScreen>,
    first_row: u64,
    rows: u32,
    /// The last rows asked for instead, when not zero.
    last: u32,
    /// What the pane's agent printed in its last turn asked for instead.
    turn: bool,
    /// The pane's agent, and what reads its prompt, when what the prompt holds was asked for too.
    prompt: Option<(Arc<PaneIo>, String, Arc<Detecting>)>,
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
        let rows = |first, count| self.screen.screen().rows(first, count);
        let text = if self.turn {
            let start = self.screen.screen().turn_start()?;
            proto::PaneText {
                turn: Some(start.row),
                turn_moved: start.moved,
                ..screen::since(start.row, screen::PAGE_BYTES, rows)
            }
        } else if self.last > 0 && self.last <= screen::HELD_TAIL {
            let held = self.screen.screen();
            screen::last_page(self.last, screen::PAGE_BYTES, |first, count| held.rows(first, count))
        } else if self.last > 0 {
            screen::last_page(self.last, screen::PAGE_BYTES, rows)
        } else {
            screen::page(self.first_row, self.rows, screen::PAGE_BYTES, rows)
        };
        let prompt = self
            .prompt
            .as_ref()
            .and_then(|(io, agent, detecting)| crate::messages::prompt_holds(io, agent, detecting));
        Some(proto::PaneText { prompt, ..text })
    }
}

#[derive(Debug)]
pub(crate) struct Finding {
    screen: Arc<PaneScreen>,
    text: String,
}

impl Finding {
    pub(crate) fn matches(&self) -> Result<proto::PaneMatches, &'static str> {
        // SAFETY: the same PaneScreen owns the terminal under its screen lock for the whole search.
        let matches = unsafe {
            zeno_vt::search::find(
                &self.text,
                || self.screen.screen(),
                |screen| (screen.terminal(), screen.oldest_row()),
            )
        }?;
        let mut rows = matches.rows;
        rows.sort_unstable();
        rows.dedup();
        Ok(proto::PaneMatches { rows, alternate: matches.alternate })
    }

    pub(crate) fn find(&self) -> Reply {
        match self.matches() {
            Ok(matches) => {
                Reply { detail: Some(Box::new(Detail::PaneMatches(matches))), ..Reply::done() }
            }
            Err(why) => Reply::refused(why),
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
        // Before the check for a handoff, which may yet fail: the window has taken the question
        // down to send this.
        if let Some(reply) = self.question_answered(asker.id, &service) {
            return Handled::Reply(reply);
        }
        if self.replacing.is_frozen() && changes_anything(&service) {
            return Handled::Reply(Reply::refused(HANDING_OVER));
        }
        if asker.protocol_minor < FLOATING_PANES && self.requires_floating_layout(&service) {
            return Handled::Reply(Reply::refused(
                "this client cannot see the daemon's floating panes; use a current Zeno",
            ));
        }
        let reply = match service {
            Service::Session(proto::SessionRequest { request: Some(request) }) => match request {
                S::ReopenAt(reopen) => return self.reopen_at(reopen),
                S::Snapshot(_) => return Handled::Snapshot(self.snapshot_for(asker)),
                S::Subscribe(subscribe) => {
                    return Handled::Snapshot(self.subscribe(asker, &subscribe));
                }
                S::ReportPresence(report) => self.report_presence(asker.id, &report),
                S::PanesOnScreen(shown) => self.panes_on_screen(asker.id, shown),
                answer @ (S::CoreActionRan(_)
                | S::CanvasScreenshotTaken(_)
                | S::WindowScreenshotTaken(_)
                | S::CanvasScrolled(_)
                | S::WindowAnswered(_)) => self.window_said(asker, answer),
                S::PaneQuestionTaken(taken) => self.question_taken(asker.id, &taken),
                S::Shown(shown) => self.shown(shown),
                S::EnsureQuickTerminal(ensure) => return self.ensure_quick_terminal(ensure),
                S::WindowFloat(float) => self.window_float(float),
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
                S::SetPersistScrollback(set) => self.set_persist_scrollback(set.persist),
                S::SetOpenUrls(set) => self.set_open_urls(set.allowed),
                S::SetCallsignPool(set) => self.set_callsign_pool(set),
                S::SetTelemetry(set) => self.set_telemetry(set),
                S::SetHumanName(set) => self.set_human_name(set.name),
                S::SetCallsignsElsewhere(set) => self.set_callsigns_elsewhere(set.callsigns),
                S::SetMachineLinks(_)
                | S::GetMachineLink(_)
                | S::ListMachineLinks(_)
                | S::PostFromCanvas(_)
                | S::ReportCanvasScriptErrors(_)
                | S::ReconnectMachineLink(_)
                | S::StopLinkedDaemon(_)
                | S::Forward(_)
                | S::ForwardLease(_)
                | S::RunCopy(_)
                | S::CancelCopy(_)
                | S::TypeOpensOn(_)
                | S::PullTelemetry(_) => Reply::unsupported(),
                S::ReadGrids(_) => self.grids(),
                S::ReadHarnesses(_) => self.harnesses(),
                request @ (S::ListPlugins(_)
                | S::ListPluginActions(_)
                | S::RunPluginAction(_)
                | S::AnswerPluginPrompt(_)
                | S::ListPluginCommands(_)
                | S::RunPluginCommand(_)
                | S::PluginStatus(_)
                | S::ShowPlugin(_)
                | S::DisablePlugin(_)
                | S::EnablePlugin(_)
                | S::ForgetPlugin(_)
                | S::RunLua(_)
                | S::WatchLua(_)
                | S::StopPlugin(_)
                | S::LoadLinkPreview(_)) => {
                    return crate::plugins::Asked::of(request)
                        .map_or_else(|| Handled::Reply(Reply::unsupported()), Handled::Plugin);
                }
                S::SetPlugins(set) => return Handled::PushPlugins(Box::new(set)),
                S::FollowLog(follow) => self.follow_log(asker, follow.after),
                S::ReadPluginLog(read) => return self.read_plugin_log(read),
                S::Schedule(schedule) => return Handled::Schedule(Box::new(schedule)),
                S::SetConfigSchedules(set) => return Handled::ConfigSchedules(Box::new(set)),
                S::Workspace(workspace) => return Handled::Workspace(Box::new(workspace)),
                S::Replace(replace) => return self.replace(replace),
                S::Stop(_) if self.replacing == Replacing::Refusing => Reply::refused(HANDING_OVER),
                S::Stop(_) => {
                    self.close_everything();
                    Reply::done()
                }
            },
            Service::Tab(proto::TabRequest { request: Some(request) }) => self.handle_tab(request),
            Service::Pane(proto::PaneRequest { request: Some(request) }) => {
                return self.handle_pane(request);
            }
            _ => Reply::unsupported(),
        };
        Handled::Reply(reply)
    }

    /// Passes a window's answer to whoever this daemon asked on behalf of.
    fn window_said(&mut self, asker: &Outbox, answer: session_request::Request) -> Reply {
        use session_request::Request as S;
        let actions = &mut self.core_actions;
        match answer {
            S::CoreActionRan(ran) => Reply::ended(actions.ran(asker.id, ran)),
            S::CanvasScreenshotTaken(taken) => {
                Reply::ended(actions.screenshot_taken(asker.id, taken))
            }
            S::WindowScreenshotTaken(taken) => {
                Reply::ended(actions.window_screenshot_taken(asker.id, taken))
            }
            S::CanvasScrolled(scrolled) => Reply::ended(actions.scrolled(asker.id, scrolled)),
            S::WindowAnswered(answered) => {
                Reply::ended(actions.window_answered(asker.id, answered))
            }
            _ => Reply::unsupported(),
        }
    }

    /// The daemon's state now, with only the plugin overlay rules `asker` can draw.
    fn snapshot_for(&self, asker: &Outbox) -> Reply {
        let mut snapshot = self.snapshot();
        if let Some(actions) = &mut snapshot.plugin_actions {
            crate::overlays::filter_rules(actions, self.overlay_features(asker.id));
            crate::plugins::actions::hide_unreadable(actions, asker.protocol_minor);
        }
        Reply { detail: Some(Box::new(Detail::Snapshot(snapshot))), ..Reply::done() }
    }

    fn handle_tab(&mut self, request: tab_request::Request) -> Reply {
        use tab_request::Request as T;
        match request {
            T::Close(close) => self.close_tab(&close.tab),
            T::Rename(rename) => self.rename_tab(rename),
            T::SetColor(set) => self.set_tab_color(set),
            T::SetSplitRatio(set) => self.set_split_ratio(&set),
            T::SetHidden(set) => self.set_tab_hidden(set),
            T::SetTree(set) => self.set_tree(set),
        }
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
            P::Close(close) => self.close_requested(&close, None),
            P::Resize(resize) => self.resize(&resize),
            P::Zoom(zoom) => self.zoom(&zoom),
            P::Swap(swap) => self.swap(&swap),
            P::Move(moved) => self.move_pane(moved),
            P::SetFloating(set) => self.set_floating(&set),
            P::Rename(rename) => self.rename_pane(rename),
            P::SetColor(set) => self.set_pane_color(&set),
            P::RestartType(restart) => self.restart_type(&restart.pane, restart.start_over),
            P::Report(report) => self.report(report),
            P::Seen(seen) => self.seen(&seen.panes),
            P::Compact(compact) => self.compact(&compact),
            P::Clear(clear) => self.clear(&clear),
            P::Unseen(unseen) => self.unseen(&unseen.pane),
            P::Quiet(quiet) => self.quiet(&quiet),
            P::Adopt(adopt) => self.adopt_helper(adopt),
            P::SetPluginSettings(set) => self.set_plugin_settings(&set),
            P::Restart(restart) => match self.restarting(&restart) {
                Ok(restarting) => return Handled::Restart(Box::new(restarting)),
                Err(refused) => refused,
            },
            P::Read(read) => match self.reading(&read) {
                Ok(reading) => return Handled::Read(Box::new(reading)),
                Err(refused) => refused,
            },
            P::Find(asked) => match self.finding(asked) {
                Ok(finding) => return Handled::Find(finding),
                Err(refused) => refused,
            },
            P::Capture(capture) => match self.capturing(&capture.pane, capture.base) {
                Ok(capturing) => return Handled::Capture(Box::new(capturing)),
                Err(refused) => refused,
            },
            P::EmitCanvas(asked) => self.emit_canvas(asked),
            P::ListenPorts(_)
            | P::CreateCanvas(_)
            | P::WriteCanvas(_)
            | P::ReadCanvas(_)
            | P::StoreImage(_)
            | P::Send(_)
            | P::ParentClosed(_)
            | P::Delegate(_)
            | P::RevokeDelegation(_)
            | P::FindInList(_)
            | P::FileAt(_)
            | P::DropFiles(_) => Reply::unsupported(),
        };
        Handled::Reply(reply)
    }

    /// Stops listening to a connection that has gone.
    pub(crate) fn unsubscribe(&mut self, connection: u64) {
        self.subscribers.retain(|subscriber| subscriber.id != connection);
        self.overlay_features.remove(&connection);
        self.attending.remove(&connection);
        self.canvas_subscribers.remove(&connection);
        self.runs_core_actions.retain(|runner| *runner != connection);
        self.panes_on_screen.remove(&connection);
        self.tell_on_screen();
        self.core_actions.runner_left(connection);
        self.question_app_left(connection);
        self.attention.left(connection);
        self.tell_presence();
        if let Some(log) = &self.log {
            log.unfollow(connection);
        }
    }

    fn harnesses(&self) -> Reply {
        let harnesses = self.detecting.harnesses();
        Reply { detail: Some(Box::new(Detail::Harnesses(harnesses))), ..Reply::done() }
    }

    /// How big every pane's terminal is now, by name.
    fn grids(&self) -> Reply {
        let panes = self
            .panes
            .iter()
            .filter_map(|pane| {
                let grid = pane.body.screen()?.grid();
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
            return Reply::refused(LOG_OFF);
        };
        let (oldest, newest) = log.follow(asker, after);
        Reply {
            detail: Some(Box::new(Detail::Followed(proto::LogFollowed { oldest, newest }))),
            ..Reply::done()
        }
    }

    /// A plugin's records from the log's files, read once the session is let go.
    fn read_plugin_log(&self, read: session_request::ReadPluginLog) -> Handled {
        let Some(log) = &self.log else {
            return Handled::Reply(Reply::refused(LOG_OFF));
        };
        let level = match read.level.as_str() {
            "" => None,
            name => match LogLevel::parse(name) {
                Some(level) => Some(level),
                None => {
                    return Handled::Reply(Reply::refused(format!(
                        "`{name}` is not a log level: it is trace, debug, info, warn or error"
                    )));
                }
            },
        };
        Handled::PluginLog(Box::new(ReadingPluginLog {
            log: log.path(),
            name: read.name,
            level,
            last: read.last,
        }))
    }

    /// Closes every tab, and so every pane, in the order they were opened, and starts no more.
    /// What the daemon held before is what it leaves written down: a daemon that stops is not
    /// one told to forget its tabs.
    pub(crate) fn close_everything(&mut self) {
        if !self.stopping {
            self.persister.stopping(self.saved());
            self.emit(Payload::Stopping(proto::Stopping {}));
            self.api.end_all(zeno_api::ended::Reason::Stopping);
        }
        self.stopping = true;
        // The next daemon starts these types again with the fields they have now.
        for view in self.panes.iter().filter_map(|pane| pane.view.as_ref()) {
            view.pause();
        }
        while let Some(tab) = self.tabs.first() {
            let name = tab.name.clone();
            self.close_tab(&name);
        }
    }

    fn snapshot(&self) -> proto::Snapshot {
        let (asking, presence) = self.attention_now();
        proto::Snapshot {
            seq: self.seq,
            instance: self.instance,
            tabs: self.tabs.iter().map(Tab::record).collect(),
            panes: self.panes.iter().map(live_record).collect(),
            settings: Some(Box::new(self.settings.clone())),
            restoring: self.restoring,
            restored_from_file: self.restored_from_file,
            plugin_actions: (!self.plugin_actions.actions.is_empty()
                || self.plugin_actions.link_rules.is_some())
            .then(|| self.plugin_actions.clone()),
            workspace: self.workspace.clone(),
            home: self.home.to_str().filter(|home| !matches!(*home, "" | "/")).map(Into::into),
            asking,
            presence: Some(presence),
            human: self
                .human
                .values()
                .filter(|(_, notice)| notice.count > 0 || notice.member)
                .map(|(_, notice)| notice.clone())
                .collect(),
            closed: self
                .remembered(clock::now_ms())
                .rev()
                .map(persist::ClosedPane::record)
                .collect(),
        }
    }

    fn subscribe(&mut self, asker: &Outbox, subscribe: &session_request::Subscribe) -> Reply {
        // It has closed its panes, which its next run brings back, so its snapshot would tell a
        // window that they have gone.
        if self.stopping {
            return Reply::refused("the daemon is stopping");
        }
        if subscribe.runs_core_actions && !self.runs_core_actions.contains(&asker.id) {
            self.runs_core_actions.push(asker.id);
            self.tell_on_screen();
        }
        if subscribe.receives_canvas_events && asker.protocol_minor >= proto::version::CANVAS_EVENTS
        {
            self.canvas_subscribers.insert(asker.id);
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
        let features = zeno_core::overlay::RUNTIME
            .negotiate(zeno_core::overlay::Features::from_wire(&subscribe.overlay_features));
        self.overlay_features.insert(asker.id, features);
        if subscribe.runs_core_actions {
            poison::lock(&self.overlays, "daemon.overlays").app_subscribed(asker.id, features);
        }
        let mut snapshot = self.snapshot();
        if let Some(actions) = &mut snapshot.plugin_actions {
            crate::overlays::filter_rules(actions, features);
            crate::plugins::actions::hide_unreadable(actions, asker.protocol_minor);
        }
        Reply { detail: Some(Box::new(Detail::Snapshot(snapshot))), ..Reply::done() }
    }

    pub(crate) fn overlay_features(&self, connection: u64) -> zeno_core::overlay::Features {
        self.overlay_features.get(&connection).copied().unwrap_or_default()
    }

    pub(crate) fn overlay_daemon(&self) -> &str {
        &self.identity
    }

    pub(crate) fn overlay_scope(&self) -> zeno_core::overlay::Scope<'_> {
        if self.workspace.is_some() || self.attended() {
            zeno_core::overlay::Scope::Workstation
        } else {
            zeno_core::overlay::Scope::Remote { daemon: &self.identity }
        }
    }

    pub(crate) fn resolve_overlay_pane(
        &self,
        draft: &mut zeno_core::overlay::Draft,
        scope: zeno_core::overlay::Scope<'_>,
    ) -> Result<(), zeno_core::overlay::Rejection> {
        use zeno_core::overlay::{Rejection, RejectionCode, Scope};
        let Some((pane, daemon)) = draft.at.pane.as_mut().zip(draft.at.daemon.as_mut()) else {
            if let Some(daemon) = draft.at.daemon.as_mut().filter(|daemon| *daemon == "local") {
                daemon.clone_from(&self.identity);
            }
            return Ok(());
        };
        let invalid = || {
            Rejection::new(RejectionCode::Invalid, "the overlay's pane is not open on that daemon")
        };
        if *daemon == self.identity || daemon == "local" {
            let id = self
                .resolve_pane_name(pane)
                .map_err(|reply| Rejection::new(RejectionCode::Invalid, reply.reason))?;
            if self.pane_index(&id).is_none() {
                return Err(invalid());
            }
            *pane = id;
            daemon.clone_from(&self.identity);
        } else if matches!(scope, Scope::Workstation) {
            let records = self.api.linked.pane_records();
            let mut matching = records.into_iter().filter(|(record, name)| {
                (daemon == name
                    || record.source.as_ref().is_some_and(|source| source.daemon == *daemon))
                    && (record.pane == *pane
                        || record.callsign.as_ref() == Some(pane)
                        || record.name.as_ref() == Some(pane))
            });
            let (held, _) = matching.next().ok_or_else(invalid)?;
            if matching.next().is_some() {
                return Err(Rejection::new(
                    RejectionCode::Invalid,
                    "the overlay's pane name is ambiguous",
                ));
            }
            *pane = held.pane;
            if let Some(source) = held.source {
                *daemon = source.daemon;
            }
        }
        Ok(())
    }

    /// The app to run a program's `core.` action: one on this machine, which attends, before
    /// one over ssh, and the latest to subscribe of either.
    pub(crate) fn core_action_runner(&self) -> Option<Outbox> {
        self.core_action_runner_on(false, 0)
    }

    /// The same choice among the apps that speak at least `minor` of the protocol, so that an
    /// older app attached beside a newer one does not hide it.
    pub(crate) fn core_action_runner_speaking(&self, minor: u32) -> Option<Outbox> {
        self.core_action_runner_on(false, minor)
    }

    pub(crate) fn workstation_runner(&self) -> Option<Outbox> {
        self.core_action_runner_on(true, 0)
    }

    pub(crate) fn core_action_runner_on(&self, local_only: bool, minor: u32) -> Option<Outbox> {
        let mut runners = self.core_action_runners(minor);
        runners.find(|runner| !local_only || self.attending.contains(&runner.id)).cloned()
    }

    /// The apps that run `core.` actions and speak at least `minor`, the one to ask first first.
    fn core_action_runners(&self, minor: u32) -> impl Iterator<Item = &Outbox> {
        let latest = move |attending: bool| {
            self.runs_core_actions
                .iter()
                .rev()
                .filter(move |id| self.attending.contains(id) == attending)
                .filter_map(move |id| {
                    self.subscribers.iter().find(|subscriber| {
                        subscriber.id == *id && subscriber.protocol_minor >= minor
                    })
                })
        };
        latest(true).chain(latest(false))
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
        } else if self.replacing.is_frozen() {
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

    pub(crate) fn callsign_of(&self, pane: &str) -> Option<String> {
        self.panes[self.pane_index(pane)?].record.callsign.clone()
    }

    /// Each pane a tab's zoom hides, with the pane its tab is zoomed on.
    pub(crate) fn zoomed_away(&self) -> Vec<(String, (String, u32))> {
        let mut hidden = Vec::new();
        for tab in &self.tabs {
            let Some((zoomed, more)) = tab.zoomed().split_first() else { continue };
            let more = u32::try_from(more.len()).unwrap_or(u32::MAX);
            for pane in tab
                .layout
                .local_tiles()
                .into_iter()
                .filter(|pane| tab.zoomed().iter().all(|zoomed| zoomed != pane))
            {
                hidden.push((pane.to_string(), (zoomed.clone(), more)));
            }
        }
        hidden
    }

    /// Whether `pane` is a hidden pane. One floating over a window is in a hidden tab and is
    /// not.
    fn hidden(&self, pane: &str) -> bool {
        self.tab_of(pane).is_some_and(|index| self.tabs[index].hidden)
            && !self.is_window_float(pane)
    }

    /// Whether this daemon runs `pane`.
    pub(crate) fn runs(&self, pane: &str) -> bool {
        self.pane_index(pane).is_some()
    }

    /// The guard facts and episodes of an open pane.
    pub(crate) fn guard_facts(&self, pane: &str) -> Option<PaneFacts> {
        Some(close_facts(&self.panes[self.pane_index(pane)?].record))
    }

    pub(crate) fn log(&self) -> Option<Arc<DaemonLog>> {
        self.log.clone()
    }

    pub(crate) fn reports(&self) -> Reports {
        self.reports.clone()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn persister(&self) -> Arc<Persister> {
        Arc::clone(&self.persister)
    }

    // -----------------------------------------------------------------------------------------
    // Lookups

    pub(crate) fn find_pane(&self, name: &str) -> Result<&Pane, Reply> {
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
            Some(Kind::Rows(_)) => Err(Reply::refused(format!(
                "pane {name} holds rows that its type draws, and no program runs in it"
            ))),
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

    /// What a stream connection needs of a pane drawn on the terminal grid.
    pub(crate) fn on_grid(&self, name: &str) -> Result<OnGrid, Reply> {
        let pane = self.find_pane(name)?;
        match pane.on_grid() {
            Some(on_grid) => Ok(on_grid),
            None => Err(Self::need_terminal(pane).expect_err("it is not on the grid")),
        }
    }

    /// The type of a pane that shows a page, which takes the chords it declares and no other input.
    pub(crate) fn type_of_page(&self, name: &str) -> Option<Arc<crate::pane_view::View>> {
        let pane = self.find_pane(name).ok()?;
        pane.body.canvas()?;
        pane.view.clone()
    }

    /// The screen a pane's text is read from.
    fn screen_of(pane: &Pane) -> Result<&Arc<PaneScreen>, Reply> {
        match pane.body.screen() {
            Some(screen) => Ok(screen),
            None => Err(Self::need_terminal(pane).expect_err("it has no screen")),
        }
    }

    /// Something of every pane, read with the session held, for work that goes on without it -
    /// the message service's presence (MIP-4, section 7).
    pub(crate) fn each_pane<T>(&self, view: impl Fn(&Pane) -> T) -> Vec<T> {
        self.panes.iter().map(view).collect()
    }

    pub(crate) fn has_helpers(&self) -> bool {
        self.panes.iter().any(|pane| pane.record.parent.is_some())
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
        let screen = Self::screen_of(pane).map_err(|mut refused| {
            if pane.record.canvas().is_some() {
                refused.reason.push_str(". Use `zeno canvas read`.");
            }
            refused
        })?;
        let agent = pane.record.harness.clone().filter(|_| read.prompt);
        Ok(Reading {
            screen: Arc::clone(screen),
            first_row: read.first_row,
            rows: read.rows,
            last: read.last,
            turn: read.turn,
            prompt: agent
                .zip(pane.body.terminal())
                .map(|(agent, held)| (Arc::clone(&held.io), agent, Arc::clone(&self.detecting))),
        })
    }

    pub(crate) fn finding(&self, asked: pane_request::Find) -> Result<Finding, Reply> {
        let screen = Self::screen_of(self.find_pane(&asked.pane)?)?;
        Ok(Finding { screen: Arc::clone(screen), text: asked.text })
    }

    pub(crate) fn open_panes(&self) -> BTreeSet<String> {
        self.panes.iter().map(|pane| pane.record.pane.clone()).collect()
    }

    fn pane_index(&self, pane: &str) -> Option<usize> {
        self.panes.iter().position(|candidate| candidate.record.pane == pane)
    }

    fn tab_index(&self, tab: &str) -> Option<usize> {
        self.tabs.iter().position(|candidate| candidate.name == tab)
    }

    fn tab_of(&self, pane: &str) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.layout.holds(pane))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use crate::canvas::Canvas;
    use crate::pane::{PaneBody, Turns};
    use crate::pty::{self, Grid, Launch};
    use crate::tab_layout::Layout;
    use crate::tree::{self, Node};
    use zeno_daemon_proto::connection;

    use super::*;

    /// A session with no panes, persisting to `file`, whose events reach the returned stream.
    pub(crate) fn session(file: &Path) -> (Arc<Shared>, UnixStream) {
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

    pub(super) fn next_event(stream: &mut UnixStream) -> Payload {
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let message = connection::receive::<proto::ControlMessage>(stream).unwrap().unwrap();
        match message.message {
            Some(proto::control_message::Message::Event(event)) => event.event.unwrap(),
            other => panic!("not an event: {other:?}"),
        }
    }

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zeno-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn mixed_tab(dir: &Path) -> (Arc<Shared>, UnixStream, i32) {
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
            view: None,
            episodes: crate::episodes::Episodes::default(),
            quiet_before_orphaned: None,
            kept_after_parent_closed: false,
            hidden_from: None,
        });
        session.place(
            "canvas",
            Target::Beside {
                pane: "terminal".into(),
                side: tree::Side::Right,
                ratio: 0.5,
                join_zoom: false,
            },
        );
        drop(session);
        (shared, events, pid)
    }

    #[test]
    fn only_the_code_that_a_pane_has_now_closes_it() {
        let dir = scratch("close-for-type");
        let (shared, _events, _pid) = mixed_tab(&dir);
        let mut session = shared.lock();
        session.close_for_type("terminal", || false);
        assert!(session.runs("terminal"));
        session.close_for_type("terminal", || true);
        assert!(!session.runs("terminal"));
        drop(session);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn code_that_has_ended_asks_nobody_and_calls_no_pane() {
        use zeno_core::plugin_prompt::PluginAsks;

        let dir = scratch("code-has-ended");
        let (shared, _events, _pid) = mixed_tab(&dir);
        let prompt = zeno_lua::prompt::Prompt {
            id: 1,
            plugin: zeno_lua::host::PluginId::new("test").unwrap(),
            layer: zeno_lua::loader::Layer::Local,
            asks: zeno_lua::prompt::Asks {
                title: "Name?".into(),
                kind: PluginAsks::Input { placeholder: String::new() },
            },
        };
        let answered = Box::new(|_| panic!("nobody was asked"));
        assert!(!shared.lock().ask_in_pane("terminal", prompt, answered, || false));

        let latest = |is_current: bool| {
            let call = crate::pane_view::Call {
                method: "show".into(),
                args: serde_json::Map::new(),
                caller: None,
                through: Vec::new(),
            };
            crate::verbs::calling::latest(&shared, "terminal", call, &|| is_current)
        };
        assert_eq!(latest(false), Err(zeno_verbs::Reason::Cannot));
        assert_eq!(latest(true), Err(zeno_verbs::Reason::NoMethod));
        std::fs::remove_dir_all(dir).unwrap();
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
                    sent_at_ns: None,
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
        session.resume_after_failed_handoff();
        assert!(!session.handoff_refusal_sent());

        assert_eq!(session.close_pane("canvas", "", None).outcome, Outcome::Done);
        assert_eq!(session.tabs[0].layout.local_members(), ["terminal"]);
        assert!(session.reopen_until("canvas").is_some());
        assert_eq!(session.begin_replacing(), Ok(()));
        let mut handing = session.handing();
        session.recapture(&mut handing).unwrap();
        assert_eq!(handing.panes.len(), 1);
        assert_eq!(handing.panes[0].process, Some(pid));
        session.resume_after_failed_handoff();
        assert!(!session.handoff_refusal_sent());
        session.close_everything();
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    pub(super) fn replace_request() -> Service {
        Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::Replace(session_request::Replace {
                program: Some("/bin/false".to_string()),
                data: None,
            })),
        })
    }

    pub(super) fn outcome(handled: Handled) -> Outcome {
        match handled {
            Handled::Reply(reply) | Handled::Snapshot(reply) => reply.outcome,
            _ => Outcome::Done,
        }
    }

    pub(super) fn adopt_test_pane(session: &mut Session, pane: &str, tab: &str) -> OwnedFd {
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
                    shell_integrated: false,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: None,
                    resume: None,
                    resume_left: None,
                    helper_group: None,
                    gave_way: None,
                    prompt_input: None,
                    crash_resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_parent_closed: false,
                    hidden_from: None,
                    typed: None,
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
            zoomed_panes: Vec::new(),
            layout: Layout { root: Some(Node::Pane(pane.into())), ..Layout::default() },
            hidden: false,
            helpers_of: None,
            layout_generation: 0,
            local_float_revision: 0,
        });
        slave
    }
}
