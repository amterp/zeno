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
mod handoff;
mod helpers;
mod layout;
mod panes;
mod plugins;
mod reopen;
mod reports;
mod restore;
mod resume;
mod settings;
mod verbs;

pub(crate) use handoff::{HANDING_OVER, HandedPane, Handing, Replacement, Resuming};
use handoff::{Replacing, changes_anything};
pub(crate) use helpers::Orphans;
use layout::{Target, place_in, put_back};
pub(crate) use layout::{grid, node_from_record, node_record, side, valid_name, valid_ratio};
use panes::given_name;
pub(crate) use panes::{Close, Starting};
use plugins::applying;
pub(crate) use reopen::ReopeningDocument;
use reopen::{REOPEN_CLOSED_MINUTES, Reopening, StartedPane};
pub(crate) use reports::{PromptReport, Turn};
use reports::{is_waiting, silence};
use restore::{Launched, ProgramLaunch, Started, flag_names, saved_canvas_record, saved_pane};
pub(crate) use restore::{restore, saved_conversation_record};
pub(crate) use settings::Loading;
use settings::{harness_has_resume, scrollback};
use verbs::close_facts;
pub(crate) use verbs::{Asking, Bound, Queueing, Refused, compact_lines, then_line};

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto::version::FLOATING_PANES;
use muster_daemon_proto::{self as proto, making};
use prost::Message;
use proto::answer::Detail;

use crate::restart::Restarting;
use proto::event::Event as Payload;
use proto::request::Service;
use proto::{Outcome, pane_request, session_request, tab_request};

use crate::api::{Api, Cause};
use crate::attention::Attention;
use crate::canvas::Store;
use crate::compaction::{self, Pending};
use crate::control::Outbox;
use crate::daemon_log::DaemonLog;
use crate::data::Data;
use crate::detect::{self, Detecting};
use crate::effects::{self, Reports};
use crate::messages::{Doorbell, Messages, Peers, agent_to_come};
use crate::operations::{Operations, Record};
use crate::pane::{Ended, Pane, PaneIo, TerminalPane};
use crate::persist::{self, Persister, Tab};
use crate::program_resume;
use crate::ready_line;
use crate::screen::{self, Appearance, Settled};
use crate::server::Socket;
use crate::spawn;
use crate::state_since;
use muster_detect::Manifests;
use muster_verbs::PaneFacts;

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

    // -----------------------------------------------------------------------------------------
    // Lookups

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

fn sync_last_input(record: &mut proto::Pane, io: &PaneIo) {
    if let Some(live) = io.last_input_at_ms()
        && record.last_input_at_ms.is_none_or(|recorded| live > recorded)
    {
        record.last_input_at_ms = Some(live);
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use crate::canvas::Canvas;
    use crate::pane::{PaneBody, Turns};
    use crate::pty::{self, Grid, Launch};
    use crate::tab_layout::Layout;
    use crate::tree::{self, Node};
    use muster_daemon_proto::connection;

    use super::*;

    /// A session with no panes, persisting to `file`, whose events reach the returned stream.
    pub(super) fn session(file: &Path) -> (Arc<Shared>, UnixStream) {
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

    pub(super) fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("muster-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
}
