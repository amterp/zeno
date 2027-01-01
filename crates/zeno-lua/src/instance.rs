//! One Lua state of a plugin, and everything that runs in it.
//!
//! An instance runs one piece of [`Work`] at a time and knows of no other plugin. What it makes
//! for others, such as an event another plugin hears or the end of a run somebody asked for, it
//! puts in the [`Outbox`], and [`crate::runtime::Runtime`] carries it on. So an instance can run
//! on any thread, and one that is stuck holds up no other.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::thread::ThreadStatus;
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, Thread, Value};
use zeno_core::diagnostics::{LogLevel, poison};
use zeno_core::plugin_prompt::PluginReply;

use crate::breaker::{self, Breaker};
use crate::convert::map_to_lua;
use crate::crew::StateId;
use crate::diagnostics::slow_handler_threshold;
use crate::host::{
    BannerAnswer, ExecId, ExecResult, JsonMap, Kind, Observation, PanePlacement, PluginIdentity,
    ProcessEvent, ProcessId, Publication, SpawnBatch, SpawnExit, Subject, World, ending_of,
};
use crate::loader::{Layer, PluginSource};
use crate::operations::{HeldEnding, Operation, WatchRun};
use crate::pane_code::Told;
use crate::pane_jobs::Answered;
use crate::pane_run::{self, Doing, Meant, PaneRun, source_changed};
use crate::pane_type::TypeRead;
use crate::plugin::{
    self, Env, HandlerWorld, Newest, Phase, PluginParts, Role, Settled, Shared, Suspending,
};
use crate::plugin_io;
use crate::plugin_process::{self, ProcessCallback, ProcessCallbackKind, SpawnHandlers};
use crate::prompt::{MOST_WAITING, Prompt};
use crate::runtime::{
    Call, HANDING_OVER, Outcome, Ran, describe, fields, impact_of, is_memory_error, settle_pane,
};
use crate::store::SharedStore;
use crate::watch::Watch;
use serde_json::Value as Json;

/// How long a dirty store waits before it is saved, so that a handler writing many keys
/// writes the file once.
const SAVE_AFTER: Duration = Duration::from_secs(1);

/// How long after each failure a durable timer's handler is tried again. Past the last, the
/// timer is dropped.
const TIMER_RETRIES: [Duration; 3] =
    [Duration::from_secs(1), Duration::from_secs(10), Duration::from_mins(1)];

/// The most events one piece of work may emit.
const EVENTS_PER_WORK: usize = 256;

/// How many events in a row may each be emitted in answer to the one before.
const LONGEST_CHAIN: u32 = 256;

/// How many runs of watches one delivery may lead to. A watch that asks for its own run each
/// time it runs would otherwise never stop.
const WATCH_RUNS_PER_DELIVERY: usize = 1024;

pub(crate) const GONE_WHILE_WAITING: &str =
    "The plugin was reloaded or stopped while its handler waited.";

/// One piece of work for an instance. Each is done whole before the next begins, except that a
/// run which waits, on the person or on a process, lets others go meanwhile.
pub struct Work(pub(crate) Task);

impl Work {
    /// Runs the timer or save that is due first, if one still is.
    #[must_use]
    pub fn due() -> Work {
        Work(Task::Due)
    }

    /// Whether the state can do without this once [`Instance::lost`] told it so: news of the
    /// workspace, and nothing addressed to it alone.
    #[must_use]
    pub fn may_drop(&self) -> bool {
        match &self.0 {
            Task::Emitted { .. } => true,
            Task::Batch { observations, .. } => {
                observations.iter().all(|observation| observation.to.is_none())
            }
            _ => false,
        }
    }
}

/// When a state next has something to run by the clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dues {
    monotonic: Option<Duration>,
    wall_ms: Option<u64>,
}

impl Dues {
    fn note(&mut self, at: At) {
        match at {
            At::Monotonic(at) => {
                self.monotonic = Some(self.monotonic.map_or(at, |soonest| soonest.min(at)));
            }
            At::Wall(at_ms) => {
                self.wall_ms = Some(self.wall_ms.map_or(at_ms, |soonest| soonest.min(at_ms)));
            }
        }
    }

    /// How long until then in nanoseconds, below zero once it is overdue.
    #[must_use]
    pub fn wait_ns(self, monotonic: Duration, now_ms: u64) -> Option<i128> {
        let on_monotonic = self.monotonic.map(|at| At::Monotonic(at).wait_ns(monotonic, now_ms));
        let on_wall = self.wall_ms.map(|at_ms| At::Wall(at_ms).wait_ns(monotonic, now_ms));
        on_monotonic.into_iter().chain(on_wall).min()
    }
}

/// A time by one of the two clocks timers run on.
#[derive(Clone, Copy)]
enum At {
    Monotonic(Duration),
    Wall(u64),
}

impl At {
    fn wait_ns(self, monotonic: Duration, now_ms: u64) -> i128 {
        match self {
            At::Monotonic(at) => signed(at.as_nanos()) - signed(monotonic.as_nanos()),
            At::Wall(at_ms) => (i128::from(at_ms) - i128::from(now_ms)) * 1_000_000,
        }
    }
}

impl Work {
    /// Whether it is about the workspace rather than about what one state holds, such as a
    /// handler that waits, so that the state its plugin loads next can do it.
    pub(crate) fn is_for_any_state(&self) -> bool {
        matches!(self.0, Task::Batch { .. } | Task::Emitted { .. } | Task::Answers { .. })
    }
}

impl Work {
    /// Whether it is [`Work::due`].
    #[must_use]
    pub fn is_due(&self) -> bool {
        matches!(self.0, Task::Due)
    }
}

impl std::fmt::Debug for Work {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Work").finish_non_exhaustive()
    }
}

pub(crate) enum Task {
    /// What one change produced: the listeners of each observation run in order, and then each
    /// watch once for each pane any of them called for.
    Batch {
        observations: Arc<[Observation]>,
        linked: Option<LinkedBatch>,
    },
    /// An event another plugin emitted, at the end of a chain of `chain` events that each
    /// answered the one before.
    Emitted {
        observation: Observation,
        chain: u32,
        linked: Option<LinkedBatch>,
    },
    /// Answers to the plugin's banners from the machine `home`, or from this one. `all` says they
    /// are every answer it holds.
    Answers {
        home: Option<String>,
        answers: Arc<[(PluginIdentity, BannerAnswer)]>,
        all: bool,
    },
    /// The endings held for panes the plugin is on for now, its banners' answers, and the runs its
    /// watches are owed: what follows a load, a change of settings and a handoff that failed.
    CatchUp,
    /// Takes back what is in flight for panes the plugin is turned off for.
    CancelTurnedOff,
    Overlay(zeno_core::overlay::Notice),
    ExecFinished(ExecId, ExecResult),
    Process(ProcessEvent),
    /// A process has produced something for the host to be asked for.
    ProcessReady(ProcessId),
    /// A timer or a save has come due.
    Due,
    /// Dropped once the work before it is done, or when the state is let go of.
    Passed(Box<dyn std::any::Any + Send>),
    Start(Box<Start>),
    /// The person's reply to a prompt, or none when nobody answers it.
    Answer {
        prompt: u64,
        run: u64,
        reply: Option<PluginReply>,
        may_ask: bool,
        can_wait: bool,
    },
    /// Ends a run nobody waits for any more.
    Drop {
        run: u64,
    },
    /// Ends a run that waited past its caller's limit, which counts as a failure of its handler.
    GiveUp {
        run: u64,
        why: String,
    },
    /// Goes on after a handoff that failed.
    Resume,
    /// Has the runtime end this ephemeral plugin, once the work before this is done.
    End,
    /// Something happened to the pane this state runs a type in.
    Pane(Told),
    /// The turn has come of a load or a task of the pane.
    BeginJob(u64),
    /// What a job of the pane waited for has come.
    Answered(Answered),
}

/// A run of an action, a command, a link preview or a script, which its instance tells the end
/// of as [`Outgoing::Finished`].
pub(crate) struct Start {
    pub(crate) run: u64,
    pub(crate) begin: Begin,
    pub(crate) call: Call,
    pub(crate) may_ask: bool,
    /// Whether the caller hears the end of a run that waits on an intent or a process. The run
    /// ends as failed where it would wait if not.
    pub(crate) can_wait: bool,
}

/// What a run runs. A handler is named by its place among those registered: taking its Lua
/// function would wait for the state, which may be busy.
pub(crate) enum Begin {
    Action { at: usize, name: String, args: JsonMap },
    Command { at: usize, path: String, name: String, flags: JsonMap, json: bool, args: JsonMap },
    Preview { at: usize, rule: String },
    Eval { source: String, chunk_name: String },
}

/// What an instance leaves for the runtime to carry on.
pub(crate) enum Outgoing {
    Emitted {
        from: StateId,
        observation: Observation,
        chain: u32,
        /// The linked machine's pane whose change it was emitted in answer to, and whether that
        /// closed it. Whoever hears the event finds the pane as it was then.
        linked: Option<(Arc<crate::host::Pane>, bool)>,
    },
    /// A run ended, or asks the person.
    Finished {
        run: u64,
        ran: Ran,
    },
    /// A run waits on a process.
    WaitsOnProcess {
        run: u64,
    },
    /// The plugin stopped doing some or all of its work.
    Stopped {
        state: StateId,
        what: String,
        detail: String,
    },
    /// Runs of the state ended with nobody to say how.
    LostRuns {
        state: StateId,
    },
    /// Events for the state were dropped because it was too far behind.
    Lost {
        state: StateId,
        dropped: u64,
    },
    End {
        state: StateId,
    },
    /// What the pane types of the plugin that `state` runs say about themselves, by name.
    Types {
        state: StateId,
        types: TypesRead,
    },
}

/// Each pane type of a plugin by its name there, or why it is none.
pub(crate) type TypesRead = BTreeMap<String, Result<TypeRead, String>>;

/// What instances leave for the runtime, in the order they left it.
#[derive(Default)]
pub(crate) struct Outbox(Mutex<VecDeque<Outgoing>>);

impl Outbox {
    pub(crate) fn put(&self, outgoing: Outgoing) {
        poison::lock(&self.0, "plugin.outbox").push_back(outgoing);
    }

    pub(crate) fn is_empty(&self) -> bool {
        poison::lock(&self.0, "plugin.outbox").is_empty()
    }

    pub(crate) fn take(&self) -> Option<Outgoing> {
        poison::lock(&self.0, "plugin.outbox").pop_front()
    }
}

struct Firing {
    /// The `schedule` call whose timer this is about. One that replaced it starts afresh.
    generation: Option<u64>,
    attempt: u32,
    /// When the handler is tried again after failing, in wall milliseconds.
    retry_at_ms: Option<u64>,
}

/// An action's or a command's handler running in a thread of its own, so that it can be
/// suspended.
struct Running {
    thread: Thread,
    handler: Handler,
    /// The action's id or the command's name, for the log.
    name: String,
    call: Call,
    started: Duration,
    /// What tells this run from every other, for a caller waiting on it.
    run: u64,
    /// Whether a window is there to show the person a question the handler asks.
    may_ask: bool,
    can_wait: bool,
    /// The CPU time every step so far took together.
    cpu: Duration,
}

impl Running {
    /// What to say in place of its own error, when it was given text off a terminal.
    fn withholds_error(&self) -> Option<&'static str> {
        if self.call.link.is_some() {
            return Some(match self.handler {
                Handler::LinkLoader(_) => "The link preview failed.",
                _ => "The link action failed.",
            });
        }
        self.call.selection.as_ref().map(|_| "The action on the selected text failed.")
    }
}

/// What a suspended handler is resumed by.
enum Waits {
    Prompt(Prompt),
    Intent { operation: String, submission: u64 },
    Exec(ExecId),
    Spawn(ProcessId),
}

struct Parked {
    waits: Waits,
    running: Running,
}

impl Parked {
    fn prompt(&self) -> Option<&Prompt> {
        match &self.waits {
            Waits::Prompt(prompt) => Some(prompt),
            Waits::Intent { .. } | Waits::Exec(_) | Waits::Spawn(_) => None,
        }
    }
}

/// Which of a plugin's handlers a call is, to find its breaker and to name it in the log.
#[derive(Clone)]
pub(crate) enum Handler {
    Listener(usize, Option<Arc<zeno_api::Pane>>, Option<String>),
    Watch(usize),
    Ticker {
        label: String,
        at: String,
    },
    Exec {
        at: String,
    },
    Process {
        kind: ProcessCallbackKind,
        at: String,
        pane: Option<String>,
    },
    Action(usize),
    Command(usize),
    LinkLoader(usize),
    /// A chunk run once by [`Runtime::start_eval`].
    Eval,
    /// A function of a pane's type, named as its file names it.
    Pane {
        label: String,
        at: String,
    },
}

/// Why a step of a handler did not go through.
pub(crate) enum Fault {
    /// The handler said that it could not do its work, with `view:fail`.
    Meant(Meant),
    Raised {
        /// Which limit it passed, or `error`.
        limit: &'static str,
        error: String,
        raised: Option<mlua::Error>,
    },
    /// The state does no more work, and whoever has to know has been told.
    Over(String),
}

impl Fault {
    pub(crate) fn raised(error: mlua::Error) -> Fault {
        Fault::Raised { limit: "error", error: describe(&error), raised: Some(error) }
    }

    pub(crate) fn wrong(error: String) -> Fault {
        Fault::Raised { limit: "error", error, raised: None }
    }

    /// What to tell the person of it.
    pub(crate) fn said(&self) -> Option<String> {
        match self {
            Fault::Meant(meant) => Some(meant.message.clone()),
            Fault::Raised { error, .. } => Some(error.clone()),
            Fault::Over(_) => None,
        }
    }

    pub(crate) fn into_text(self) -> String {
        match self {
            Fault::Meant(meant) => meant.message,
            Fault::Over(text) | Fault::Raised { error: text, .. } => text,
        }
    }
}

impl Handler {
    pub(crate) fn breaker<'a>(&self, state: &'a mut plugin::State) -> Option<&'a mut Breaker> {
        Some(match self {
            Self::Listener(i, ..) => &mut state.listeners.get_mut(*i)?.breaker,
            Self::Watch(i) => &mut state.watches.get_mut(*i)?.breaker,
            Self::Action(i) => &mut state.actions.get_mut(*i)?.breaker,
            Self::Command(i) => &mut state.commands.get_mut(*i)?.breaker,
            Self::LinkLoader(i) => &mut state.link_loaders.get_mut(*i)?.breaker,
            Self::Ticker { at, .. } => state.after_breakers.entry(at.clone()).or_default(),
            Self::Exec { at } => state.exec_breakers.entry(at.clone()).or_default(),
            Self::Process { kind, at, .. } => {
                state.process_breakers.entry((*kind, at.clone())).or_default()
            }
            Self::Pane { label, .. } => state.pane_breakers.entry(label.clone()).or_default(),
            // Run once, so there is nothing to stop running.
            Self::Eval => return None,
        })
    }

    fn named(&self, state: &plugin::State) -> Option<(String, String)> {
        Some(match self {
            Self::Listener(i, ..) => {
                let listener = state.listeners.get(*i)?;
                (listener.label.clone(), listener.at.clone())
            }
            Self::Watch(i) => {
                let watch = state.watches.get(*i)?;
                (watch.label.clone(), watch.at.clone())
            }
            Self::Action(i) => {
                let action = state.actions.get(*i)?;
                (format!("action \"{}\"", action.spec.name), action.at.clone())
            }
            Self::Command(i) => {
                let command = state.commands.get(*i)?;
                (format!("command \"{}\"", command.spec.name), command.at.clone())
            }
            Self::LinkLoader(i) => {
                let loader = state.link_loaders.get(*i)?;
                (format!("link rule \"{}\" preview", loader.rule), loader.at.clone())
            }
            Self::Ticker { label, at } | Self::Pane { label, at } => (label.clone(), at.clone()),
            Self::Exec { at } => ("zeno.exec on_exit".to_owned(), at.clone()),
            Self::Process { kind, at, .. } => (kind.label().to_owned(), at.clone()),
            Self::Eval => return None,
        })
    }

    fn process_pane(
        &self,
        suspending: Option<&Suspending>,
        watch: Option<&WatchRun>,
    ) -> Option<String> {
        match self {
            Self::Listener(_, _, pane) | Self::Process { pane, .. } => pane.clone(),
            Self::Watch(_) => watch.and_then(|run| run.pane.clone()),
            _ => suspending.and_then(|call| call.pane.clone()),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Listener(..) | Self::Watch(_) => "a listener",
            Self::Action(_) => "an action",
            Self::Command(_) => "a command",
            Self::LinkLoader(_) => "a link preview",
            Self::Eval => "a script",
            Self::Ticker { .. } => "a timer",
            Self::Exec { .. } => "an exec callback",
            Self::Process { .. } => "a process callback",
            Self::Pane { .. } => "a function of the pane's type",
        }
    }

    pub(crate) fn label(&self) -> Option<&str> {
        match self {
            Self::Ticker { label, .. } | Self::Pane { label, .. } => Some(label),
            _ => None,
        }
    }

    fn budget_subject(&self, state: &plugin::State) -> String {
        if let Self::Action(index) = self
            && let Some(action) = state.actions.get(*index)
        {
            return format!("the action `{}`", action.spec.id);
        }
        "the handler".to_string()
    }

    /// The run log's event for a call of this handler, and the field that names it.
    fn logged_as(&self) -> (&'static str, &'static str) {
        match self {
            Handler::Command(_) => ("plugin.command", "command"),
            Handler::Eval => ("plugin.eval", "script"),
            Handler::LinkLoader(_) => ("plugin.link_preview", "rule"),
            _ => ("plugin.action", "action"),
        }
    }
}

#[derive(Debug)]
enum Due {
    Ticker(u64),
    Durable(String),
    /// A run of one of the plugin's watches has come due by the clock.
    Watches,
    Save,
    /// The pane has waited long enough for a file to say so.
    TellOfAWait,
}

#[derive(Default)]
struct Delivered {
    ran: usize,
    failed: usize,
    /// Listeners that would have run, had the plugin not been turned off for the pane.
    turned_off: bool,
    /// An answer listener was passed over because its breaker is open.
    breaker_open: bool,
}

/// A linked machine's pane as one batch of observations tells of it, which the copy of the
/// workspace may be ahead of or behind.
pub(crate) struct LinkedBatch {
    pub(crate) pane: Arc<crate::host::Pane>,
    pub(crate) closed: bool,
    pub(crate) settings: LinkedSettings,
}

/// The plugin's settings for the pane of a [`LinkedBatch`].
pub(crate) enum LinkedSettings {
    /// As the plugin's own settings have them.
    AsHeld,
    /// To be read as the batch begins, since they may change while it waits for the plugin.
    ToRead,
    Now(Arc<JsonMap>),
    /// They do not pass the plugin's checks, so it is off for the pane.
    Refused,
}

impl LinkedBatch {
    fn world(&self, world: &mut World) {
        let observed = &self.pane;
        let position = world.panes.iter().position(|pane| {
            !pane.owned
                && pane.record.pane == observed.record.pane
                && pane.record.source.as_ref().zip(observed.record.source.as_ref()).map_or_else(
                    || pane.machine == observed.machine,
                    |(live, source)| live.daemon == source.daemon,
                )
        });
        if self.closed {
            if let Some(position) = position {
                world.panes.remove(position);
            }
            return;
        }
        let mut pane = (**observed).clone();
        if let Some(position) = position {
            let live = &world.panes[position].record;
            if live.source == pane.record.source
                && live.reopened_after == pane.record.reopened_after
            {
                pane.record.title.clone_from(&live.title);
                pane.record.type_title.clone_from(&live.type_title);
                pane.record.last_input_at_ms = live.last_input_at_ms;
            }
            world.panes[position] = Arc::new(pane);
        } else {
            world.panes.push(Arc::new(pane));
        }
    }

    /// Reads the settings for where the pane is now, by those in force now.
    fn read_settings(&mut self, env: &Env, source: &PluginSource) {
        if !matches!(self.settings, LinkedSettings::ToRead) {
            return;
        }
        let placement = PanePlacement::from(&self.pane.record);
        let Some(mut tables) = env.host().linked_pane_settings(&placement) else {
            self.settings = LinkedSettings::AsHeld;
            return;
        };
        let in_force = env.settings();
        in_force.filter_linked_settings(&mut tables);
        let empty = JsonMap::new();
        let id = source.id().as_str();
        let root = in_force.plugins.get(id).map_or(&empty, |settings| &settings.root);
        self.settings = settle_pane(source, root, tables.get(id).unwrap_or(&empty))
            .map_or(LinkedSettings::Refused, |settings| LinkedSettings::Now(Arc::new(settings)));
    }

    /// The settings read for this batch, when they were and `pane` is the one it is about.
    fn settings_of(&self, pane: Option<&str>) -> Option<&LinkedSettings> {
        let is_its_own = pane == Some(self.pane.record.pane.as_str());
        (is_its_own && !matches!(self.settings, LinkedSettings::AsHeld)).then_some(&self.settings)
    }
}

/// What an instance is made from.
pub(crate) struct Loading {
    pub(crate) id: StateId,
    pub(crate) env: Arc<Env>,
    pub(crate) source: PluginSource,
    pub(crate) store: Arc<SharedStore>,
    pub(crate) kept_as: PluginIdentity,
    pub(crate) settings: Settled,
    pub(crate) workstation: bool,
}

/// Why an instance could not be made.
pub(crate) struct LoadFailed {
    pub(crate) error: String,
    /// The link rule at fault, when one was.
    pub(crate) link_rule_problem: Option<String>,
}

pub struct Instance {
    pub(crate) env: Arc<Env>,
    pub(crate) lua: Lua,
    pub(crate) shared: Arc<Shared>,
    /// The type at work, in a state that runs one in a pane.
    pub(crate) pane: Option<PaneRun>,
    /// Durable timers whose handler has failed and is being tried again.
    firing: HashMap<String, Firing>,
    /// Durable timers that are due and cannot be delivered yet: their pane is closed, or the
    /// plugin is turned off for it. Each with the `schedule` call it came from.
    waiting: HashMap<String, Option<u64>>,
    /// Handlers suspended on a prompt or on an intent's ending, oldest first.
    parked: Vec<Parked>,
    /// Set while a `config.changed` listener runs.
    reconfiguring: bool,
    /// How many events the work under way has emitted, and how long the chain it is part of is.
    emitted: usize,
    chain: u32,
    /// The world as watches compare it within one delivery, read when first wanted.
    world: OnceCell<Arc<World>>,
    linked_batch: Option<LinkedBatch>,
    /// The piece of work in hand declared defaults for groups, which the runtime's owner publishes.
    pub(crate) declared: bool,
    local_fact_reports: Vec<Arc<zeno_api::Pane>>,
}

impl std::fmt::Debug for Instance {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Instance")
            .field("id", &self.shared.state_id())
            .field("plugin", self.shared.id())
            .finish_non_exhaustive()
    }
}

impl Instance {
    /// A state with nothing of its own yet.
    fn new(lua: Lua, shared: Arc<Shared>) -> Instance {
        Instance {
            env: Arc::clone(&shared.env),
            lua,
            shared,
            pane: None,
            firing: HashMap::new(),
            waiting: HashMap::new(),
            parked: Vec::new(),
            declared: false,
            reconfiguring: false,
            emitted: 0,
            chain: 0,
            world: OnceCell::new(),
            linked_batch: None,
            local_fact_reports: Vec::new(),
        }
    }

    /// The state of one pane, whose type's file has run in `lua`.
    pub(crate) fn of_pane(lua: Lua, shared: Arc<Shared>, run: PaneRun) -> Instance {
        Instance { pane: Some(run), ..Instance::new(lua, shared) }
    }

    /// Makes the state and runs its `init.lua`.
    pub(crate) fn load(loading: Loading) -> Result<Instance, LoadFailed> {
        let Loading { id, env, source, store, kept_as, settings, workstation } = loading;
        let failed = |error: String| LoadFailed { error, link_rule_problem: None };
        let restored_at_ms = env.clock.now_ms();
        let persisted = store.kept().stored().records.clone();
        let shared = Arc::new(Shared::new(
            id,
            Role::Plugin,
            Arc::clone(&env),
            PluginParts { source: Arc::new(source), store, kept_as, settings, workstation },
        ));
        let lua = plugin::new_state(&shared).map_err(|error| failed(describe(&error)))?;
        for record in persisted {
            // Published again before any of the plugin's code runs, so a client that joins
            // after a restart sees the records an earlier one did.
            let _ = env.host().restore_record(
                shared.id(),
                Publication::Record {
                    namespace: record.namespace,
                    key: record.key,
                    pane: record.pane,
                    value: Some(record.value),
                    durable: true,
                    set_at_ms: record.set_at_ms.unwrap_or(restored_at_ms),
                },
            );
        }

        let limits = env.limits();
        shared.begin(
            Phase::Loading,
            limits.init_instructions,
            limits.load_cpu,
            HandlerWorld::Unread,
            None,
        );
        let init = shared.source.files.get("init.lua").map(String::as_str).unwrap_or_default();
        let ran = lua.load(init).set_name("@init.lua").set_mode(ChunkMode::Text).exec();
        let mut link_rule_problem = None;
        let checked = {
            let mut state = shared.state();
            state.memory_bytes = lua.used_memory();
            let memory_bytes = state.memory_bytes;
            state.counters.observe_memory(memory_bytes);
            state.phase = Phase::Idle;
            state.emitted.clear();
            let overrun = state.budget.failure(|| "init.lua".to_string());
            match (ran, overrun) {
                (_, Some((_, detail))) => Err(detail),
                (Err(error), None) => {
                    let detail = describe(&error);
                    link_rule_problem =
                        state.link_rule_problem.take().filter(|problem| detail.contains(problem));
                    Err(detail)
                }
                (Ok(()), None) if state.out_of_memory => {
                    Err("init.lua ran past its budget".to_string())
                }
                (Ok(()), None) => crate::link_rule::resolve_actions(&mut state)
                    .inspect_err(|problem| link_rule_problem = Some(problem.clone())),
            }
        };
        if let Err(error) = checked {
            shared.cancel_execs();
            shared.cancel_spawns("load_failed");
            shared.cancel_pid_watches();
            shared.withdraw();
            return Err(LoadFailed { error, link_rule_problem });
        }
        let instance = Instance::new(lua, shared);
        instance.read_back_in_flight();
        if std::mem::take(&mut instance.shared.state().save_now) {
            save_now(&instance.shared);
        }
        // What init.lua wrote, or what was carried over unsaved, is saved within the second.
        instance.mark_dirty();
        Ok(instance)
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    #[cfg(test)]
    pub(crate) fn lua(&self) -> &Lua {
        &self.lua
    }

    /// What a load does about the tries its plugin remembers in flight: each is read back from
    /// the daemon, and one that ended while nothing was running is recorded with no
    /// `intent.ended`. Then every watch is owed a run for everything it is for.
    fn read_back_in_flight(&self) {
        let in_flight = self.shared.kept().operations().in_flight();
        let now_ms = self.env.clock.now_ms();
        for operation in in_flight {
            let bound = self.env.host().read(self.shared.identity(), &operation);
            let mut kept = self.shared.kept();
            kept.operations_mut().reconcile(&operation, bound.as_ref(), now_ms);
        }
        if self.shared.state().watches.is_empty() {
            return;
        }
        let world = self.env.host().world();
        for watch in &mut self.shared.state().watches {
            watch.mark_all(&world);
        }
    }

    /// Does one piece of work, with the newest settings.
    pub fn perform(&mut self, work: Work) {
        if self.is_over() {
            return self.end_pane();
        }
        self.emitted = 0;
        self.chain = 0;
        self.declared = false;
        self.take_newest_settings();
        match work.0 {
            Task::Batch { observations, linked } => self.hear(&observations, linked),
            Task::Emitted { observation, chain, linked } => {
                self.chain = chain;
                self.hear(std::slice::from_ref(&observation), linked);
            }
            Task::Answers { home, answers, all } => {
                self.world.take();
                self.hear_answers(home.as_deref(), &answers, all);
                self.settle();
            }
            // A pane has none of these, and has taken its settings by now.
            Task::CatchUp if self.pane.is_some() => {}
            Task::CatchUp => {
                self.world.take();
                self.deliver_held_endings();
                self.ask_answers();
                self.settle();
            }
            Task::CancelTurnedOff => self.cancel_for_panes_turned_off(),
            Task::Overlay(notice) => self.overlay_notice(notice),
            Task::ExecFinished(id, result) => self.exec_finished(id, &result),
            Task::Process(event) => self.process_event(event),
            Task::ProcessReady(id) => {
                for event in self.env.host().process_events(id) {
                    self.process_event(event);
                }
            }
            Task::Due => self.run_due(),
            Task::Passed(token) => drop(token),
            Task::Start(start) => {
                if !self.shared.given_up().contains(&start.run) {
                    self.start(*start);
                }
            }
            Task::Answer { prompt, run, reply, may_ask, can_wait } => {
                self.answer(prompt, run, reply, may_ask, can_wait);
            }
            Task::Drop { run } => drop(self.unpark(run)),
            Task::GiveUp { run, why } => {
                if let Some(running) = self.unpark(run) {
                    let now = self.env.clock.monotonic();
                    self.settle_breaker(&running.handler, Some(&("wall", why)), None, now);
                }
            }
            Task::Resume => self.resume(),
            Task::End => self.env.outbox.put(Outgoing::End { state: self.shared.state_id() }),
            Task::Pane(told) => self.pane_told(told),
            Task::BeginJob(id) => self.begin_job(id),
            Task::Answered(answered) => self.job_answered(answered),
        }
        self.take_kept_inputs();
    }

    /// Ends what a pane's code left running, once the pane has no use for it. A plugin's is ended
    /// by the runtime. A crew calls it as it lets go of a state that is over.
    pub fn end_pane(&mut self) {
        if self.pane.is_some() {
            self.cancel_io("cancelled");
        }
        if let Some(pane) = self.shared.pane() {
            let waits = std::mem::take(&mut *pane.waits());
            // Outside the lock: this cancels the file call that is under way.
            drop(waits);
        }
    }

    /// When the state next has something to run by the clock.
    #[must_use]
    pub fn dues(&self) -> Dues {
        let mut dues = Dues::default();
        self.each_due(|at, _| dues.note(at));
        dues
    }

    /// Whether another state has taken this one's place, or nobody wants one any more.
    #[must_use]
    pub fn is_over(&self) -> bool {
        self.shared.gate.is_left_behind()
    }

    /// Whether what the instances made for others waits for the runtime to carry it on.
    #[must_use]
    pub fn left_something(&self) -> bool {
        self.declared || !self.env.outbox.is_empty()
    }

    /// Has the runtime tell the plugin that `dropped` events never reached it.
    pub fn lost(&self, dropped: u64) {
        self.env.outbox.put(Outgoing::Lost { state: self.shared.state_id(), dropped });
    }

    /// Stops the plugin after a panic while it ran, which leaves its state in no known order.
    pub fn panicked(&mut self) {
        // Not a panic: the state ended its work by unwinding, and another stands in its place.
        if self.shared.gate.is_left_behind() {
            return self.end_pane();
        }
        self.env.interrupts().ran(self.shared.born());
        if self.stop_all_work("Zeno failed while running it".to_string()) {
            let source = &self.shared.source;
            self.env.log(
                LogLevel::Error,
                "plugin.panicked",
                fields([
                    ("plugin", source.id().to_string()),
                    ("source", source.layer.as_str().to_string()),
                    ("impact", impact_of(source)),
                    ("check", "a bug in Zeno: the panic is logged just before this. The plugin is stopped until it is reloaded".to_string()),
                ]),
            );
            self.say_stopped(
                "it stopped".to_string(),
                "Zeno failed while running it, which is a bug in Zeno.".to_string(),
            );
        }
        self.env.outbox.put(Outgoing::LostRuns { state: self.shared.state_id() });
    }

    fn take_newest_settings(&mut self) {
        match self.shared.take_newest() {
            None => return,
            Some(Newest::Placements(placements)) => {
                self.shared.state().settings.pane_placements = placements;
                return;
            }
            Some(Newest::Settings(settings)) => self.shared.state().settings = settings,
        }
        self.waiting.clear();
        self.cancel_for_panes_turned_off();
        let changed = Observation::new(Kind::ConfigChanged, Subject::None, self.env.clock.now_ms())
            .only_for(self.shared.identity());
        self.hear(&[changed], None);
    }

    fn finished(&self, run: u64, ran: Ran) {
        self.env.outbox.put(Outgoing::Finished { run, ran });
    }

    /// Runs the listeners of each observation, and then the watches they called for.
    fn hear(&mut self, observations: &[Observation], linked: Option<LinkedBatch>) {
        let resynced = self.run_listeners(observations, linked);
        self.finish_delivery(resynced);
    }

    /// Runs the listeners of each observation, and says whether one was a resync.
    fn run_listeners(&mut self, observations: &[Observation], linked: Option<LinkedBatch>) -> bool {
        self.world.take();
        self.linked_batch = linked.map(|mut batch| {
            batch.read_settings(&self.env, &self.shared.source);
            batch
        });
        for report in observations.iter().filter_map(|event| event.pane_after.as_ref()) {
            if !self.local_fact_reports.last().is_some_and(|last| Arc::ptr_eq(last, report)) {
                self.local_fact_reports.push(Arc::clone(report));
            }
        }
        let mut resynced = false;
        for observation in observations {
            if observation.kind == Kind::IntentEnded {
                self.hear_ending(observation.clone());
            } else {
                self.deliver_now(observation);
            }
            resynced |= observation.kind == Kind::Resync;
        }
        resynced
    }

    fn hear_ending(&mut self, mut observation: Observation) {
        let operation = observation.body.get("operation").and_then(Json::as_str);
        let Some(operation) = operation.map(str::to_string) else { return };
        // The pane may have closed, or its code started, since the ending was sent here.
        if !self.shared.takes_in(&operation) {
            return;
        }
        let ended = self.take_in(&mut observation);
        let told = match plugin::pane_of_operation(&operation) {
            None => observation.clone(),
            // The pane is gone, and nobody else gave the operation its name.
            Some(_) if self.pane.is_none() => return,
            Some(_) => {
                let name = operation.split_once('/').map(|(_, name)| name).unwrap_or_default();
                observation.clone().with("operation", name)
            }
        };
        self.deliver_now(&told);
        while self.resume_one_awaiting(&observation, ended.as_ref()) {}
    }

    /// What follows the listeners of one delivery: the watches they called for.
    fn finish_delivery(&mut self, resynced: bool) {
        // What a feed dropped may have held an answer, which nothing else would tell again
        // before the next load.
        if resynced {
            self.ask_answers();
        }
        self.settle();
        if self.linked_batch.take().is_some() || !self.local_fact_reports.is_empty() {
            self.world.take();
            self.local_fact_reports.clear();
        }
    }

    /// Tells the plugin the endings its store holds for panes it is now turned on for.
    fn deliver_held_endings(&mut self) {
        let held = self.take_held_endings();
        self.shared.gate.go_on_or_unwind();
        for held in held {
            let mut ending =
                Observation::new(Kind::IntentEnded, Subject::Pane(held.pane), held.at_ms)
                    .only_for(self.shared.identity());
            ending.body = held.body;
            self.deliver_except_told(&ending, false);
        }
    }

    /// Takes the endings that can be told now out of the plugin's store.
    ///
    /// An ending is told at most once (`docs/contracts.md`, section 5.4), so it leaves the file
    /// before its listener runs: a daemon killed after the listener must not find it there. One
    /// that cannot be saved stays held for the next occasion, and so do those of a state that is
    /// not to go on, for the state or the daemon that takes its place.
    fn take_held_endings(&self) -> Vec<HeldEnding> {
        let shared = &self.shared;
        let saving = shared.store().saving();
        let held = {
            let state = shared.state();
            let mut kept = shared.kept();
            let on = |pane: &str| state.settings.enabled_for(Some(pane));
            if !shared.gate.is_going_on() || !kept.operations().holds_ending_for(on) {
                return Vec::new();
            }
            kept.operations_mut().take_held_endings(on)
        };
        if write_store(shared, &saving) && shared.gate.is_going_on() {
            return held;
        }
        let mut kept = shared.kept();
        for ending in held {
            kept.operations_mut().hold_ending(ending);
        }
        Vec::new()
    }

    /// Tells the plugin again the answers this machine holds to its banners, those it has marked
    /// told aside.
    fn ask_answers(&mut self) {
        if !self.shared.hears_answers() {
            return;
        }
        let id = self.shared.identity().clone();
        let answers: Vec<_> = self
            .env
            .host()
            .banner_answers(&id)
            .into_iter()
            .map(|answer| (id.clone(), answer))
            .collect();
        self.hear_answers(None, &answers, true);
    }

    /// Tells the plugin those of `answers` that are for its banners and that it has not heard.
    /// With `all`, its marks for answers `home` no longer holds are dropped. Marks for other homes
    /// are left alone.
    fn hear_answers(
        &mut self,
        home: Option<&str>,
        answers: &[(PluginIdentity, BannerAnswer)],
        all: bool,
    ) {
        if !self.shared.hears_answers() {
            return;
        }
        let id = self.shared.identity().clone();
        let theirs =
            || answers.iter().filter(|(plugin, _)| plugin.is_for(&id)).map(|(_, answer)| answer);
        let untold: Vec<BannerAnswer> = {
            let mut kept = self.shared.kept();
            if all {
                let held: Vec<Json> = theirs()
                    .map(|answer| crate::store::banner_mark(&answer.group, answer.entry))
                    .collect();
                kept.keep_banner_answers(|mark| {
                    crate::store::banner_mark_home(mark) != home || held.contains(mark)
                });
            }
            theirs()
                .filter(|answer| !kept.banner_answer_told(&answer.group, answer.entry))
                .cloned()
                .collect()
        };
        let now_ms = self.env.clock.now_ms();
        for answer in untold {
            self.deliver_except_told(&crate::host::msg_answered(&id, &answer, now_ms), false);
        }
    }

    /// After the plugin's settings changed: takes back what it has in flight for each pane it is
    /// now turned off for.
    fn cancel_for_panes_turned_off(&self) {
        let (cancelled, spawns, pid_watches): (Vec<_>, Vec<_>, Vec<_>) = {
            let state = self.shared.state();
            let kept = self.shared.kept();
            let off = |pane: Option<&str>| pane.is_some() && !state.settings.enabled_for(pane);
            let in_flight = kept
                .operations()
                .iter()
                .filter(|(_, operation)| operation.in_flight() && off(operation.pane.as_deref()));
            let spawns = state
                .spawns
                .iter()
                .filter_map(|(id, spawn)| off(spawn.pane.as_deref()).then_some(*id));
            let pid_watches = state
                .pid_watches
                .iter()
                .filter_map(|(id, watch)| off(watch.pane.as_deref()).then_some(*id));
            (
                in_flight.map(|(name, _)| name.to_string()).collect(),
                spawns.collect(),
                pid_watches.collect(),
            )
        };
        for operation in cancelled {
            self.env.host().cancel(self.shared.identity(), &operation);
        }
        for spawn in spawns {
            self.shared.stop_spawn(spawn, "disabled");
        }
        for watch in pid_watches {
            self.shared.stop_watching_pid(watch);
        }
    }

    /// Tells a card's owner what the person did with it, and answers a submission that no
    /// listener received.
    fn overlay_notice(&mut self, notice: zeno_core::overlay::Notice) {
        use zeno_core::overlay::{Feedback, Notice, Signal};

        if self.shared.is_stopped() {
            return;
        }
        let now_ms = self.env.clock.now_ms();
        let mut observation = match &notice {
            Notice::Overlay(_) => Observation::new(Kind::UiFeedback, Subject::None, now_ms),
            Notice::Resync => Observation::new(Kind::Resync, Subject::None, now_ms),
        }
        .only_for(self.shared.identity());
        observation.body = notice.to_json().as_object().cloned().unwrap_or_default();
        self.shared.state().hearing = match &notice {
            Notice::Overlay(feedback) if feedback.signal.is_by_person() => plugin::Hearing::Person,
            _ => plugin::Hearing::Other,
        };
        let Notice::Overlay(Feedback {
            key,
            generation,
            signal: Signal::Submitted { submission, .. },
        }) = notice
        else {
            // Only the listeners answer the person: a watch one of them calls for runs after.
            let resynced = self.run_listeners(&[observation], None);
            self.shared.state().hearing = plugin::Hearing::Other;
            self.finish_delivery(resynced);
            return;
        };

        self.shared.state().overlay_submission =
            Some(plugin::OverlaySubmission { key, generation, id: submission });
        self.world.take();
        let delivered = self.deliver_now(&observation);
        self.shared.state().hearing = plugin::Hearing::Other;
        let pending = self.shared.state().overlay_submission.take();
        if let Some(submission) = pending {
            let refused =
                (delivered.ran == 0).then(|| "no listener received the submission".to_string());
            self.env.host().acknowledge_overlay(
                &self.shared.overlay_owner,
                submission.generation,
                &submission.id,
                refused,
            );
        }
        self.settle();
    }

    /// Whether the plugin is on for `pane`, by the settings read for this batch when they were.
    fn enabled_for(&self, pane: Option<&str>, settings: &Settled) -> bool {
        match self.linked_batch.as_ref().and_then(|batch| batch.settings_of(pane)) {
            Some(LinkedSettings::Now(settings)) => plugin::enabled(settings),
            Some(LinkedSettings::Refused) => false,
            Some(LinkedSettings::AsHeld | LinkedSettings::ToRead) | None => {
                settings.enabled_for(pane)
            }
        }
    }

    /// Records the ending an `intent.ended` tells of in the plugin's memory, and adds to the
    /// event what the memory holds. Answers the operation as it ended, which the memory may not
    /// keep: one that was given no name is forgotten as it ends.
    fn take_in(&self, observation: &mut Observation) -> Option<Operation> {
        if !observation.to.as_ref()?.is_for(self.shared.identity()) {
            return None;
        }
        let operation = observation.body.get("operation").and_then(Json::as_str)?;
        let submission = observation.body.get("submission").and_then(Json::as_u64)?;
        let ending = ending_of(observation)?;
        let now_ms = self.env.clock.now_ms();
        let ended = {
            let mut kept = self.shared.kept();
            let known = kept.operations().get(operation)?.clone();
            // An ending a load already read back is told as the memory has it.
            let read_back = known.submission == Some(submission) && !known.in_flight();
            kept.operations_mut()
                .ended(operation, submission, ending, now_ms)
                .or_else(|| read_back.then_some(known))?
        };
        observation.body.insert("attempt".to_string(), ended.attempt.into());
        if let Some(retry_at_ms) = ended.retry_at_ms {
            observation.body.insert("retry_at_ms".to_string(), retry_at_ms.into());
        }
        if !ended.data.is_null() {
            observation.body.insert("data".to_string(), ended.data.clone());
        }
        if let Some(run) = &ended.watch
            && let Some(watch) = self.shared.state().watches.get_mut(run.watch)
        {
            watch.intent_ended(run.pane.clone(), ended.retry_at_ms);
        }
        Some(ended)
    }

    /// The world as it stands in this delivery, read from the host once.
    fn world_now(&self) -> &Arc<World> {
        self.world.get_or_init(|| {
            let mut current = self.env.host().world();
            for report in &self.local_fact_reports {
                Arc::make_mut(&mut current).apply_local_facts(report);
            }
            if let Some(batch) = &self.linked_batch {
                batch.world(Arc::make_mut(&mut current));
            }
            current
        })
    }

    /// Runs the watches that are owed a run, until none is.
    fn settle(&mut self) {
        let mut runs = 0;
        while self.run_marked_watches(&mut runs) {}
    }

    /// Runs each watch once for each pane it is owed a run for: the watches in the order the
    /// plugin registered them, and a watch's panes by id. True when any ran.
    fn run_marked_watches(&mut self, runs: &mut usize) -> bool {
        self.world.take();
        let owed: Vec<(usize, Option<String>)> = {
            let mut state = self.shared.state();
            if state.stopped.is_some() {
                return false;
            }
            let watches = state.watches.iter_mut().enumerate();
            watches
                .flat_map(|(at, watch)| watch.take_marked().into_iter().map(move |run| (at, run)))
                .collect()
        };
        if owed.is_empty() {
            return false;
        }
        let mut ran = false;
        let world = Arc::clone(self.world_now());
        for (at, run) in owed {
            let func = {
                let mut state = self.shared.state();
                if state.stopped.is_some() {
                    break;
                }
                let batch_has_settings = self
                    .linked_batch
                    .as_ref()
                    .is_some_and(|batch| batch.settings_of(run.as_deref()).is_some());
                let enabled = self.enabled_for(run.as_deref(), &state.settings);
                let placement_is_current =
                    batch_has_settings || state.settings.covers_placement(run.as_deref(), &world);
                let Some(watch) = state.watches.get_mut(at) else { continue };
                if watch.breaker.is_disabled() || !watch.runs_for(run.as_deref(), &world) {
                    continue;
                }
                if !placement_is_current {
                    watch.mark(run);
                    continue;
                }
                if !enabled {
                    continue;
                }
                watch.begin(&run);
                let func = watch.func.clone();
                state.running_watch = Some(WatchRun { watch: at, pane: run.clone() });
                func
            };
            if *runs >= WATCH_RUNS_PER_DELIVERY {
                self.shared.state().running_watch = None;
                self.rate_limited(
                    "watch runs",
                    WATCH_RUNS_PER_DELIVERY,
                    "the runs of watches owed past the limit were not made",
                    "a watch that calls its own `run`, or two that each run the other, never stops",
                );
                return false;
            }
            *runs += 1;
            ran = true;
            let _ = self.run(&Handler::Watch(at), &func, run);
            self.shared.state().running_watch = None;
        }
        ran
    }

    fn rate_limited(&self, what: &str, limit: usize, impact: &str, check: &str) {
        self.env.log(
            LogLevel::Warn,
            "plugin.rate_limited",
            fields([
                ("plugin", self.shared.id().to_string()),
                ("what", what.to_string()),
                ("limit", limit.to_string()),
                ("impact", impact.to_string()),
                ("check", check.to_string()),
            ]),
        );
    }

    /// Leaves what a handler emitted for the other plugins.
    pub(crate) fn emit(&mut self, events: Vec<Observation>) {
        for observation in events {
            if self.chain >= LONGEST_CHAIN || self.emitted >= EVENTS_PER_WORK {
                self.rate_limited(
                    "events",
                    EVENTS_PER_WORK,
                    "the events the plugin emitted past the limit reached no other plugin",
                    "two plugins that each emit in answer to the other's event never stop",
                );
                return;
            }
            self.emitted += 1;
            self.env.outbox.put(Outgoing::Emitted {
                from: self.shared.state_id(),
                observation,
                chain: self.chain + 1,
                linked: self
                    .linked_batch
                    .as_ref()
                    .map(|batch| (Arc::clone(&batch.pane), batch.closed)),
            });
        }
    }

    fn deliver_now(&mut self, observation: &Observation) -> Delivered {
        self.deliver_except_told(observation, true)
    }

    /// Delivers one observation, unless it is an answer the plugin has heard.
    fn deliver_except_told(
        &mut self,
        observation: &Observation,
        notify_watches: bool,
    ) -> Delivered {
        let answer =
            banner_answer_of(observation).filter(|(to, ..)| to.is_for(self.shared.identity()));
        let Some((_, group, entry)) = answer else {
            return self.deliver_observation(observation, notify_watches);
        };
        // A closed pane can still reopen. A forgotten pane's answers no longer apply.
        if self.banner_answer_told(group, entry)
            || matches!(&observation.subject, Subject::Pane(pane) if !self.world_now().knows_pane(pane))
        {
            return Delivered::default();
        }

        let delivered = self.deliver_observation(observation, notify_watches);
        self.mark_banner_answer(group, entry, &delivered);
        self.mark_dirty();
        delivered
    }

    fn deliver_observation(
        &mut self,
        observation: &Observation,
        notify_watches: bool,
    ) -> Delivered {
        let is_answer = observation.kind == Kind::MsgAnswered;
        let subject_pane = match &observation.subject {
            Subject::Pane(pane) => Some(pane.as_str()),
            _ => None,
        };
        self.before_delivering(observation.kind, subject_pane);

        let mut total = Delivered::default();
        let mut defer_ending = false;
        for (at, func) in self.listeners_for(
            observation,
            subject_pane,
            notify_watches,
            &mut total,
            &mut defer_ending,
        ) {
            let event = match event_table(&self.lua, observation) {
                Ok(event) => event,
                Err(error) => {
                    total.failed += usize::from(is_answer);
                    self.failed_outside_a_handler(&error);
                    break;
                }
            };
            total.ran += 1;
            self.reconfiguring = observation.kind == Kind::ConfigChanged;
            let handler = Handler::Listener(
                at,
                observation.pane_after.clone(),
                subject_pane.map(str::to_owned),
            );
            let failed = self.run(&handler, &func, event).is_err();
            self.reconfiguring = false;
            total.failed += usize::from(failed);
        }

        if defer_ending && let Some(pane) = subject_pane {
            self.shared.kept().operations_mut().hold_ending(HeldEnding {
                pane: pane.to_string(),
                at_ms: observation.at_ms,
                body: observation.body.clone(),
            });
        }
        self.finish_pane_event(observation.kind, subject_pane);
        self.mark_dirty();
        total
    }

    /// Shows an observation to the plugin's watches, and says which of its listeners hear it.
    fn listeners_for(
        &self,
        observation: &Observation,
        subject_pane: Option<&str>,
        notify_watches: bool,
        total: &mut Delivered,
        defer_ending: &mut bool,
    ) -> Vec<(usize, Function)> {
        if !self.shared.is_told(observation) {
            return Vec::new();
        }
        let (watched, filtered) = {
            let state = self.shared.state();
            if state.stopped.is_some() {
                return Vec::new();
            }
            let filters =
                |listener: &plugin::Listener| listener.pane.is_some() || listener.harness.is_some();
            (!state.watches.is_empty(), state.listeners.iter().any(filters))
        };
        if notify_watches && watched {
            let world = self.world_now();
            for watch in &mut self.shared.state().watches {
                watch.observe(observation, world);
            }
        }
        // Read before the state is locked, which is never held while the host answers.
        let about = if filtered { self.about(observation, subject_pane) } else { About::default() };
        let state = self.shared.state();
        let is_own_ending = self.pane.is_some() && observation.kind == Kind::IntentEnded;
        let turned_off = subject_pane.is_some()
            && !is_own_ending
            && !self.enabled_for(subject_pane, &state.settings);
        let mut matching = Vec::new();
        for (at, listener) in state.listeners.iter().enumerate() {
            if !listener_hears(listener, observation, subject_pane, &about) {
                continue;
            }
            if listener.breaker.is_disabled() {
                total.breaker_open |= observation.kind == Kind::MsgAnswered;
                continue;
            }
            if turned_off {
                total.turned_off = true;
                *defer_ending |= observation.kind == Kind::IntentEnded && observation.to.is_some();
                continue;
            }
            matching.push((at, listener.func.clone()));
        }
        matching
    }

    /// What a listener's filters compare of the pane an observation is about.
    fn about(&self, observation: &Observation, subject_pane: Option<&str>) -> About {
        let of = |pane: &crate::host::Pane| About {
            callsign: pane.record.callsign.clone(),
            harness: pane.record.harness.clone(),
        };
        if let Some(pane) = &observation.linked_pane {
            return of(pane);
        }
        let world = if self.linked_batch.is_some() {
            Arc::clone(self.world_now())
        } else {
            self.env.host().world()
        };
        subject_pane.and_then(|id| world.pane(id)).map(of).unwrap_or_default()
    }

    /// Marks an answer told once every listener has run for it and none failed; until then the
    /// home is asked for it again. A listener its breaker stopped has not run, and a reload
    /// starts it again.
    fn mark_banner_answer(&self, group: &str, entry: u64, told: &Delivered) {
        if told.ran == 0 || told.failed > 0 || told.turned_off {
            return;
        }
        if told.breaker_open {
            let mut state = self.shared.state();
            if state.told_but_for_stopped.len() == crate::store::BANNER_MARKS {
                state.told_but_for_stopped.remove(0);
            }
            state.told_but_for_stopped.push((group.to_string(), entry));
            return;
        }
        let Some(dropped) = self.shared.kept().tell_banner_answer(group, entry) else { return };
        self.env.log(
            LogLevel::Warn,
            "plugin.banner.mark_dropped",
            fields([
                ("plugin", self.shared.id().to_string()),
                ("mark", dropped.to_string()),
                ("kept", crate::store::BANNER_MARKS.to_string()),
                ("impact", "the plugin hears that answer again the next time it is asked for, if its group still holds it".to_string()),
                ("check", "whether the plugin sends tracked posts in a loop, or its groups keep answered questions it no longer needs".to_string()),
            ]),
        );
    }

    /// Whether nothing is left to tell of an answer until the plugin is loaded again.
    fn banner_answer_told(&self, group: &str, entry: u64) -> bool {
        let state = self.shared.state();
        self.shared.kept().banner_answer_told(group, entry)
            || state.told_but_for_stopped.iter().any(|told| told.0 == group && told.1 == entry)
    }

    /// What happens to what the plugin keeps for a pane before its listeners hear of a change.
    fn before_delivering(&mut self, kind: Kind, pane: Option<&str>) {
        match (kind, pane) {
            (Kind::PaneOpened, Some(pane)) => {
                self.pane_records(pane, crate::host::RecordPane::Open);
                self.shared.kept().reopen_pane(pane);
                self.waiting.clear();
            }
            (Kind::Resync, _) => {
                let world = self.env.host().world();
                self.forget_panes(|pane| world.knows_pane(pane));
            }
            _ => {}
        }
    }

    fn finish_pane_event(&self, kind: Kind, pane: Option<&str>) {
        match (kind, pane) {
            (Kind::PaneClosed, Some(pane)) => {
                self.pane_records(pane, crate::host::RecordPane::Closed);
                self.shared.kept().close_pane(pane);
            }
            (Kind::PaneForgotten, Some(pane)) => {
                self.pane_records(pane, crate::host::RecordPane::Forgotten);
                self.forget_panes(|kept| kept != pane);
            }
            _ => {}
        }
    }

    fn pane_records(&self, pane: &str, state: crate::host::RecordPane) {
        self.env.host().pane_records(self.shared.id(), pane, state);
    }

    fn forget_panes(&self, known: impl Fn(&str) -> bool) {
        let now_ms = self.env.clock.now_ms();
        let mut kept = self.shared.kept();
        kept.forget_panes(&known);
        if !kept.operations().is_empty() {
            kept.operations_mut().sweep(now_ms, &known);
        }
    }

    pub(crate) fn mark_dirty(&self) {
        let mut kept = self.shared.kept();
        if kept.dirty_since.is_none() && kept.is_dirty() {
            kept.dirty_since = Some(self.env.clock.monotonic());
        }
    }

    /// A failure with no handler to charge it to: building a handler's arguments ran the
    /// state out of memory.
    fn failed_outside_a_handler(&mut self, error: &mlua::Error) {
        if is_memory_error(error) {
            self.stop_for_memory();
        }
    }

    /// Takes back all the plugin does because of `why`. False when it had stopped already.
    pub(crate) fn stop_all_work(&mut self, why: String) -> bool {
        self.cancel_io("cancelled");
        {
            let mut state = self.shared.state();
            if state.stopped.is_some() {
                return false;
            }
            state.stopped = Some(why);
            state.listeners.clear();
            state.watches.clear();
            state.tickers.clear();
            if !state.actions.is_empty() {
                self.env.action_revision.fetch_add(1, Ordering::SeqCst);
                state.actions.clear();
            }
            state.commands.clear();
            if state.group_defaults.take().is_some() {
                self.env.group_defaults_revision.fetch_add(1, Ordering::SeqCst);
            }
            state.emitted.clear();
        }
        if matches!(self.shared.role, Role::Plugin) {
            self.shared.withdraw();
        }
        for run in self.unpark_intents() {
            self.finished(run, Ran::failed(1, GONE_WHILE_WAITING));
        }
        self.end_jobs();
        true
    }

    fn stop_for_memory(&mut self) {
        let limit_bytes = self.shared.most_memory_bytes();
        let limit_mib = limit_bytes / 1024 / 1024;
        if !self.stop_all_work(format!("it ran out of its {limit_mib} MiB of memory")) {
            return;
        }
        let source = &self.shared.source;
        self.env.log(
            LogLevel::Error,
            "plugin.memory_exceeded",
            fields([
                ("plugin", source.id().to_string()),
                ("source", source.layer.as_str().to_string()),
                ("limit_bytes", limit_bytes.to_string()),
                ("impact", impact_of(source)),
                (
                    "check",
                    "the plugin holds more than its limit; it is stopped until it is reloaded"
                        .to_string(),
                ),
            ]),
        );
        self.say_stopped(
            "it ran out of memory".to_string(),
            format!("It used all {limit_mib} MiB of memory a plugin may."),
        );
    }

    /// Tells the person that some or all of the state's work has stopped: in its pane, or through
    /// the runtime.
    fn say_stopped(&self, what: String, detail: String) {
        match self.shared.pane() {
            Some(pane) => drop(pane.sink.failed(detail)),
            None => self.env.outbox.put(Outgoing::Stopped {
                state: self.shared.state_id(),
                what,
                detail,
            }),
        }
    }

    /// Runs one handler under its budget, and settles what it left: its breaker, its store,
    /// the events it emitted.
    fn run(
        &mut self,
        handler: &Handler,
        func: &Function,
        args: impl IntoLuaMulti,
    ) -> Result<MultiValue, String> {
        if self.pane.is_none() {
            return self.run_budgeted(handler, None, || func.call::<MultiValue>(args));
        }
        self.transact(handler, Doing::Handler, |_| func.call::<MultiValue>(args)).map_err(|fault| {
            self.say_in_pane(&fault);
            fault.into_text()
        })
    }

    fn begin_handler(&self, handler: &Handler, suspending: Option<Suspending>) {
        let phase = if self.reconfiguring { Phase::Reconfiguring } else { Phase::Handling };
        let linked_settings = self.linked_batch.as_ref().and_then(|batch| match &batch.settings {
            LinkedSettings::Now(settings) => {
                Some((batch.pane.record.pane.clone(), Arc::clone(settings)))
            }
            LinkedSettings::AsHeld | LinkedSettings::ToRead | LinkedSettings::Refused => None,
        });
        let world = match handler {
            Handler::Listener(..) if self.linked_batch.is_some() => {
                HandlerWorld::Read(Arc::clone(self.world_now()))
            }
            Handler::Listener(_, Some(report), _) => HandlerWorld::Report(Arc::clone(report)),
            Handler::Watch(_) => {
                self.world.get().cloned().map_or(HandlerWorld::Unread, HandlerWorld::Read)
            }
            _ => HandlerWorld::Unread,
        };
        let limits = self.env.limits();
        self.shared.begin(
            phase,
            limits.handler_instructions,
            limits.handler_cpu,
            world,
            linked_settings,
        );
        let mut state = self.shared.state();
        state.process_pane =
            handler.process_pane(suspending.as_ref(), state.running_watch.as_ref());
        state.suspending = suspending;
    }

    fn run_budgeted(
        &mut self,
        handler: &Handler,
        suspending: Option<Suspending>,
        step: impl FnOnce() -> mlua::Result<MultiValue>,
    ) -> Result<MultiValue, String> {
        self.run_step(handler, suspending, step).map_err(Fault::into_text)
    }

    pub(crate) fn run_step(
        &mut self,
        handler: &Handler,
        suspending: Option<Suspending>,
        step: impl FnOnce() -> mlua::Result<MultiValue>,
    ) -> Result<MultiValue, Fault> {
        let shared = Arc::clone(&self.shared);
        let interrupts = self.env.interrupts();
        if shared.is_interrupted() {
            return Err(Fault::Over(plugin::TURNED_OFF.to_string()));
        }
        let withheld = suspending.as_ref().and_then(|run| run.withholds_error);
        self.begin_handler(handler, suspending);
        interrupts.runs(shared.born(), shared.id());
        if let Some(pane) = shared.pane() {
            pane.begins_step();
        }
        let started_cpu = self.env.clock.thread_cpu();
        let result = step();
        let cpu = self.env.clock.thread_cpu().saturating_sub(started_cpu);
        interrupts.ran(shared.born());
        shared.gate.go_on_or_unwind();
        let now = self.env.clock.monotonic();

        self.note_handler_step(handler, cpu);
        let (budget_failure, out_of_memory, save, emitted, declared) = {
            let mut state = shared.state();
            state.phase = Phase::Idle;
            state.process_pane = None;
            state.cause = None;
            (
                state.budget.failure(|| handler.budget_subject(&state)),
                std::mem::take(&mut state.out_of_memory),
                std::mem::take(&mut state.save_now),
                std::mem::take(&mut state.emitted),
                std::mem::take(&mut state.defaults_declared),
            )
        };
        if declared {
            self.env.group_defaults_revision.fetch_add(1, Ordering::SeqCst);
            self.declared = true;
        }
        self.emit(emitted);
        // Turned off, not broken: the handler is not charged a failure.
        if shared.is_interrupted() {
            return Err(Fault::Over(plugin::TURNED_OFF.to_string()));
        }
        if let Some(said) = result.as_ref().err().and_then(pane_run::meant) {
            return Err(Fault::Meant(said));
        }

        let lua_error = result.as_ref().err().filter(|_| withheld.is_none());
        if out_of_memory || result.as_ref().is_err_and(is_memory_error) {
            let mut state = shared.state();
            let label = handler.named(&state).map_or_else(|| handler.kind().to_owned(), |n| n.0);
            state.counters.error(self.env.clock.now_ms(), &label, "not enough memory", lua_error);
            drop(state);
            self.stop_for_memory();
            return Err(Fault::Over("not enough memory".to_string()));
        }
        let limits = self.env.limits();
        let late = cpu > limits.handler_cpu;
        let failure = budget_failure.or_else(|| match (&result, late) {
            (Ok(_), true) => Some((
                "cpu",
                format!(
                    "{} ran past its budget of {} ms of CPU time",
                    handler.budget_subject(&shared.state()),
                    limits.handler_cpu.as_millis()
                ),
            )),
            (Err(error), _) => {
                Some(("error", withheld.map_or_else(|| describe(error), str::to_owned)))
            }
            (Ok(_), false) => None,
        });
        // A preview's step that ends well may only be waiting, or may have returned a bad card.
        // Its breaker hears of a success once the run has ended, and a pane's once all that
        // followed from the handler has.
        let settles_later = match handler {
            _ if self.pane.is_some() => true,
            Handler::LinkLoader(_) => failure.is_none(),
            _ => false,
        };
        if !settles_later {
            self.settle_breaker(handler, failure.as_ref(), lua_error, now);
        }

        let mut schedule_lost = false;
        if save {
            schedule_lost = !save_own(&shared);
        } else {
            shared.state().timers_before = None;
        }
        self.mark_dirty();

        match (failure, result) {
            (Some((limit, error)), result) => {
                Err(Fault::Raised { limit, error, raised: result.err() })
            }
            (None, Err(error)) => Err(Fault::raised(error)),
            (None, Ok(_)) if schedule_lost => {
                Err(Fault::wrong("could not save the schedule".to_string()))
            }
            (None, Ok(values)) => Ok(values),
        }
    }

    fn note_handler_step(&self, handler: &Handler, cpu: Duration) {
        let memory_bytes = self.lua.used_memory();
        let shared = &self.shared;
        let mut state = shared.state();
        state.memory_bytes = memory_bytes;
        let threshold = slow_handler_threshold(state.settings.for_pane(None));
        let slow = cpu > threshold;
        state.counters.handler_step(cpu, slow);
        state.counters.observe_memory(memory_bytes);
        if slow
            && handler.breaker(&mut state).is_some_and(Breaker::take_slow_warning)
            && let Some((label, at)) = handler.named(&state)
        {
            drop(state);
            self.env.log(
                LogLevel::Warn,
                "plugin.slow_handler",
                fields([
                    ("plugin", shared.id().to_string()),
                    ("source", shared.source.layer.as_str().to_string()),
                    ("handler", label),
                    ("at", at),
                    ("cpu_us", cpu.as_micros().to_string()),
                    ("slow_handler_ms", threshold.as_millis().to_string()),
                    ("impact", "the plugin's other work in this pane waited".into()),
                    ("check", "the handler's work and its slow_handler_ms setting".into()),
                ]),
            );
        }
    }

    pub(crate) fn settle_breaker(
        &mut self,
        handler: &Handler,
        failure: Option<&(&str, String)>,
        lua_error: Option<&mlua::Error>,
        now: Duration,
    ) {
        let mut state = self.shared.state();
        let Some((label, at)) = handler.named(&state) else { return };
        let Some(breaker) = handler.breaker(&mut state) else { return };
        let Some((limit, error)) = failure else {
            breaker.succeeded();
            return;
        };
        let newly_disabled = breaker.failed(now, error);
        let failures = breaker.failures();
        state.counters.breaker_trips_total += u64::from(newly_disabled);
        state.counters.error(self.env.clock.now_ms(), &label, error, lua_error);
        if newly_disabled && matches!(handler, Handler::Action(_)) {
            self.env.action_revision.fetch_add(1, Ordering::SeqCst);
        }
        drop(state);
        let common = |extra: Vec<(&str, String)>| {
            let mut record = fields([
                ("plugin", self.shared.source.id().to_string()),
                ("source", self.shared.source.layer.as_str().to_string()),
                ("handler", label.clone()),
                ("at", at.clone()),
                ("failures", failures.to_string()),
            ]);
            record.extend(extra.into_iter().map(|(key, value)| (key.to_string(), value)));
            record
        };
        // The first failure and the one that disables the handler, and none between: a
        // handler on a one-second timer would otherwise fill the log with the same line.
        if failures == 1 {
            let (event, extra) = if *limit == "error" {
                ("plugin.handler.error", vec![("error", error.clone())])
            } else {
                ("plugin.handler.timeout", vec![("limit", (*limit).to_string())])
            };
            let mut extra = extra;
            extra.push(("impact", "what this handler does did not happen this time".to_string()));
            extra.push((
                "check",
                format!(
                    "the handler stops being run after {} failures in a row, or {} in {} minutes",
                    breaker::IN_A_ROW,
                    breaker::IN_WINDOW,
                    breaker::WINDOW.as_secs() / 60
                ),
            ));
            self.env.log(LogLevel::Warn, event, common(extra));
        }
        if newly_disabled {
            if self.pane.is_none() {
                self.env.host().retire_overlays(&self.shared.overlay_owner);
            }
            self.env.log(
                LogLevel::Error,
                "plugin.handler.disabled",
                common(vec![
                    ("last_error", error.clone()),
                    ("impact", impact_of(&self.shared.source)),
                    ("check", "the handler is off until the plugin is reloaded; fix the error it names first".to_string()),
                ]),
            );
            self.say_stopped(
                format!("{} stopped", handler.kind()),
                format!("`{label}` at `{at}` failed {failures} times. Last error: `{error}`."),
            );
        }
    }

    /// How long until the soonest of the plugin's timers and saves is due, in nanoseconds, and
    /// below zero once it is overdue: after a jump of the clock the one that was due first runs
    /// first.
    #[must_use]
    pub fn next_due_ns(&self) -> Option<i128> {
        self.next_due().map(|(wait_ns, _)| wait_ns)
    }

    fn next_due(&self) -> Option<(i128, Due)> {
        let monotonic = self.env.clock.monotonic();
        let now_ms = self.env.clock.now_ms();
        let mut next: Option<(i128, Due)> = None;
        self.each_due(|at, due| {
            let wait_ns = at.wait_ns(monotonic, now_ms);
            if next.as_ref().is_none_or(|(soonest, _)| wait_ns < *soonest) {
                next = Some((wait_ns, due));
            }
        });
        next
    }

    /// Names everything the state has to run by the clock, with when.
    fn each_due(&self, mut consider: impl FnMut(At, Due)) {
        let state = self.shared.state();
        let kept = self.shared.kept();
        if let Some(since) = kept.dirty_since {
            consider(At::Monotonic(since + SAVE_AFTER), Due::Save);
        }
        if state.stopped.is_some() {
            return;
        }
        if let Some(at) = self.shared.pane().and_then(|pane| pane.waits().tells_at()) {
            consider(At::Monotonic(at), Due::TellOfAWait);
        }
        for ticker in &state.tickers {
            consider(At::Monotonic(ticker.due), Due::Ticker(ticker.id));
        }
        if let Some(at_ms) = state.watches.iter().filter_map(Watch::next_due_at_ms).min() {
            consider(At::Wall(at_ms), Due::Watches);
        }
        // The plugin's own state runs what `zeno.schedule` keeps.
        if self.pane.is_some() {
            return;
        }
        for timer in kept.timers() {
            let generation = state.generations.get(&timer.key).copied();
            if self.waiting.get(&timer.key) == Some(&generation) {
                continue;
            }
            let at_ms = self
                .firing
                .get(&timer.key)
                .filter(|firing| firing.generation == generation)
                .and_then(|firing| firing.retry_at_ms)
                .unwrap_or(timer.at_ms);
            consider(At::Wall(at_ms), Due::Durable(timer.key.clone()));
        }
    }

    /// Runs the soonest of the plugin's timers and saves, if it is due.
    pub fn run_due(&mut self) {
        self.take_newest_settings();
        let Some((..=0, due)) = self.next_due() else { return };
        self.emitted = 0;
        self.chain = 0;
        match due {
            Due::Save => drop(save_own(&self.shared)),
            Due::TellOfAWait => self.shared.tell_of_a_wait(),
            Due::Ticker(id) => self.run_ticker(id),
            Due::Durable(key) => self.fire_durable(&key),
            Due::Watches => {
                let now_ms = self.env.clock.now_ms();
                for watch in &mut self.shared.state().watches {
                    watch.come_due(now_ms);
                }
            }
        }
        self.settle();
        self.take_kept_inputs();
    }

    fn run_ticker(&mut self, id: u64) {
        let now = self.env.clock.monotonic();
        let (handler, func) = {
            let mut state = self.shared.state();
            let Some(at) = state.tickers.iter().position(|ticker| ticker.id == id) else { return };
            let disabled =
                state.after_breakers.get(&state.tickers[at].at).is_some_and(Breaker::is_disabled);
            let ticker = &mut state.tickers[at];
            let handler = Handler::Ticker { label: ticker.label.clone(), at: ticker.at.clone() };
            let func = ticker.func.clone();
            match ticker.every {
                Some(every) if !disabled => {
                    // A repeat that was missed is skipped, not run in a burst to catch up.
                    ticker.due += every;
                    if ticker.due <= now {
                        ticker.due = now + every;
                    }
                }
                _ => {
                    state.tickers.remove(at);
                }
            }
            if disabled {
                return;
            }
            (handler, func)
        };
        let _ = self.run(&handler, &func, ());
    }

    fn fire_durable(&mut self, key: &str) {
        let now_ms = self.env.clock.now_ms();
        let id = self.shared.identity().clone();
        let (timer, generation) = {
            let state = self.shared.state();
            let kept = self.shared.kept();
            let Some(timer) = kept.timers().iter().find(|timer| timer.key == key) else {
                return;
            };
            (timer.clone(), state.generations.get(key).copied())
        };
        let attempt = self
            .firing
            .get(key)
            .filter(|firing| firing.generation == generation)
            .map_or(1, |firing| firing.attempt);

        let mut observation = Observation::new(Kind::Timer, Subject::None, now_ms)
            .only_for(&id)
            .with("key", key)
            .with("data", timer.data.clone())
            .with("late_ms", now_ms.saturating_sub(timer.at_ms))
            .with("attempt", attempt);
        if let Some(pane) = &timer.pane {
            let world = self.env.host().world();
            match world.pane(pane) {
                Some(open) => {
                    observation = Observation {
                        body: observation.body,
                        to: Some(id.clone()),
                        ..Observation::about(Kind::Timer, open, now_ms)
                    };
                }
                // A closed pane's timer waits for the reopen.
                None if world.knows_pane(pane) => {
                    self.waiting.insert(key.to_string(), generation);
                    return;
                }
                None => {
                    self.shared.kept().unschedule(key);
                    return;
                }
            }
        }

        let delivered = self.deliver_now(&observation);
        // A handler that scheduled the key again made a new timer, which owes nothing to how
        // this one went.
        let replaced = self.shared.state().generations.get(key).copied() != generation;
        if !replaced && delivered.turned_off && delivered.ran == 0 {
            self.waiting.insert(key.to_string(), generation);
            return;
        }
        if !replaced && delivered.failed > 0 {
            let failures = usize::try_from(attempt).unwrap_or(usize::MAX);
            if let Some(wait) = TIMER_RETRIES.get(failures - 1) {
                let retry_at_ms = now_ms + u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                self.firing.insert(
                    key.to_string(),
                    Firing { generation, attempt: attempt + 1, retry_at_ms: Some(retry_at_ms) },
                );
                return;
            }
        }
        let dropped = !replaced && (delivered.failed > 0 || delivered.ran == 0);
        self.firing.remove(key);
        {
            let mut state = self.shared.state();
            if !replaced {
                self.shared.kept().unschedule(key);
                state.generations.remove(key);
            }
        }
        save_own(&self.shared);
        if dropped {
            let error = if delivered.ran == 0 {
                "the plugin has no listener for `timer`".to_string()
            } else {
                "its handler kept failing".to_string()
            };
            self.env.log(
                LogLevel::Warn,
                "plugin.timer.dropped",
                fields([
                    ("plugin", id.name.to_string()),
                    ("key", key.to_string()),
                    ("attempts", attempt.to_string()),
                    ("error", error),
                    ("impact", "what the timer was for did not happen and will not be tried again".to_string()),
                    ("check", "the plugin's `timer` listener, and `plugin.handler.error` just before this".to_string()),
                ]),
            );
        }
    }

    /// Cancels what the plugin has running for a handoff, and writes its store. A handler waiting
    /// on an intent would be resumed by the successor's runtime, which does not have it. The
    /// intent itself is untouched and ends as any other.
    pub(crate) fn quiesce(&mut self) {
        self.cancel_io("handoff");
        for run in self.unpark_intents() {
            self.finished(run, Ran::failed(75, HANDING_OVER));
        }
        // Not `save_own`, which would wait: a state with work it never came to counts as stuck.
        if self.shared.kept().is_dirty() {
            save_now(&self.shared);
        }
    }

    /// Cancels the plugin's subprocesses and PID watches, and ends the runs that wait on one.
    pub(crate) fn cancel_io(&mut self, reason: &'static str) {
        self.shared.cancel_io(reason);
        let env = &self.env;
        self.parked.retain(|parked| {
            let waiting_for = match parked.waits {
                Waits::Exec(_) => "zeno.exec",
                Waits::Spawn(_) => "zeno.spawn",
                Waits::Prompt(_) | Waits::Intent { .. } => return true,
            };
            env.outbox.put(Outgoing::Finished {
                run: parked.running.run,
                ran: Ran::Done(Outcome::process_cancelled(reason, waiting_for)),
            });
            false
        });
    }

    /// Lets go of every run that waits on an intent, and names them.
    fn unpark_intents(&mut self) -> Vec<u64> {
        let on_intent = |parked: &Parked| matches!(parked.waits, Waits::Intent { .. });
        let runs = self
            .parked
            .iter()
            .filter(|each| on_intent(each))
            .map(|each| each.running.run)
            .collect();
        self.parked.retain(|parked| !on_intent(parked));
        runs
    }

    /// Lets go of one run that waits, and cancels the process it waits on.
    fn unpark(&mut self, run: u64) -> Option<Running> {
        let at = self.parked.iter().position(|parked| parked.running.run == run)?;
        let Parked { waits, running } = self.parked.remove(at);
        match waits {
            Waits::Exec(id) => self.shared.cancel_exec(id),
            Waits::Spawn(id) => self.shared.stop_spawn(id, "cancelled"),
            Waits::Prompt(_) | Waits::Intent { .. } => {}
        }
        Some(running)
    }

    /// Resumes one handler waiting on the ending an `intent.ended` tells of, with the intent as
    /// it ended. False when none waits on it: two runs that called one operation while its try was
    /// in flight wait on the one ending.
    fn resume_one_awaiting(
        &mut self,
        observation: &Observation,
        ended: Option<&Operation>,
    ) -> bool {
        if self.pane.is_some() {
            return !self.shared.is_stopped() && self.job_verb_ended(observation, ended);
        }
        let named = observation
            .body
            .get("operation")
            .and_then(Json::as_str)
            .zip(observation.body.get("submission").and_then(Json::as_u64));
        let Some((ended_operation, ended_submission)) = named else { return false };
        let for_this = observation.to.as_ref().is_some_and(|to| to.is_for(self.shared.identity()));
        if !for_this || self.shared.is_stopped() {
            return false;
        }
        let Some(at) = self.parked.iter().position(|parked| {
            matches!(&parked.waits, Waits::Intent { operation, submission }
                if operation == ended_operation && *submission == ended_submission)
        }) else {
            return false;
        };
        let running = self.parked.remove(at).running;
        if self.shared.given_up().contains(&running.run) {
            return true;
        }
        let intent = ended
            .filter(|ended| ended.submission == Some(ended_submission))
            .map(|ended| plugin::intent_table(&self.lua, ended_operation, ended, false));
        let result = match intent {
            Some(intent) => intent.map_err(|error| describe(&error)),
            None => Err(format!(
                "The operation `{ended_operation}` was forgotten while its handler \
                 waited for it to end. Forget an operation once nothing waits on it."
            )),
        };
        self.resume_waiting(running, result);
        true
    }

    fn exec_finished(&mut self, id: ExecId, result: &ExecResult) {
        let callback = {
            let mut state = self.shared.state();
            if state.stopped.is_some() {
                return;
            }
            let Some(callback) = state.execs.remove(&id) else { return };
            state.counters.exec_finished(result);
            callback
        };
        if let Some(callback) = callback {
            let disabled = self
                .shared
                .state()
                .exec_breakers
                .get(&callback.at)
                .is_some_and(Breaker::is_disabled);
            if !disabled {
                match plugin_io::exec_table(&self.lua, result) {
                    Ok(table) => {
                        let handler = Handler::Exec { at: callback.at };
                        let _ = self.run(&handler, &callback.function, table);
                    }
                    Err(error) => self.failed_outside_a_handler(&error),
                }
            }
        } else if self.pane.is_some() {
            self.job_exec_finished(id, result);
        } else if let Some(at) = self
            .parked
            .iter()
            .position(|parked| matches!(parked.waits, Waits::Exec(job) if job == id))
        {
            let running = self.parked.remove(at).running;
            let result = plugin_io::exec_table(&self.lua, result);
            if let Err(error) = &result {
                self.failed_outside_a_handler(error);
            }
            self.resume_waiting(running, result.map_err(|error| describe(&error)));
        }
        self.settle();
    }

    fn process_event(&mut self, event: ProcessEvent) {
        if self.shared.is_stopped() {
            return;
        }
        match event {
            ProcessEvent::SpawnStarted(id, result) => self.spawn_started(id, result),
            ProcessEvent::Lines(id, batches) => {
                if self.lines_into_list(id, &batches) {
                    return;
                }
                for batch in batches {
                    let callback = {
                        let mut state = self.shared.state();
                        let Some(spawn) = state.spawns.get(&id) else { break };
                        let callback = spawn.lines.clone();
                        state.spawn_lines_dropped =
                            state.spawn_lines_dropped.saturating_add(batch.dropped);
                        callback
                    };
                    if let Some(callback) = callback {
                        self.call_process(callback, batch.lines.len() as u64, |lua| {
                            plugin_process::batch_table(lua, &batch)
                        });
                    }
                }
            }
            ProcessEvent::SpawnExited(id, exit) => {
                let Some(spawn) = self.shared.state().spawns.remove(&id) else { return };
                // `error` can name the program and the paths it was looked for on, which
                // stay out of the run log as a program's arguments do.
                let record = [
                    ("exit_code", exit.exit_code.map(|code| code.to_string())),
                    ("signal", exit.signal.map(|signal| signal.to_string())),
                    ("reason", exit.reason.map(str::to_string)),
                ]
                .into_iter()
                .filter_map(|(key, value)| Some((key.to_string(), value?)))
                .collect();
                self.shared.log_spawn("plugin.spawn.exited", id, record);
                if let Some(list) = &spawn.into {
                    // One that printed nothing leaves an empty list, and not one that loads.
                    let _ = list.append(Vec::new());
                    source_changed(&self.shared);
                }
                if let Some(callback) = spawn.exit {
                    self.call_process(callback, 0, |lua| plugin_process::exit_table(lua, &exit));
                }
            }
            ProcessEvent::PidExited(id, exit) => {
                let callback = self.shared.state().pid_watches.remove(&id);
                if let Some(callback) = callback {
                    self.call_process(callback, 0, |lua| plugin_process::pid_exit_table(lua, exit));
                }
            }
        }
        self.settle();
    }

    /// Adds a program's lines to the list that it was started for, if there is one. No handler runs
    /// meanwhile, so none that fails can take them back.
    fn lines_into_list(&mut self, id: ProcessId, batches: &[SpawnBatch]) -> bool {
        let into = |spawn: &SpawnHandlers| spawn.into.clone();
        let Some(list) = self.shared.state().spawns.get(&id).and_then(into) else { return false };
        for batch in batches {
            if let Err(why) = list.append(plugin_process::line_items(batch)) {
                self.shared.stop_spawn(id, "list_full");
                self.say_in_pane(&Fault::wrong(format!(
                    "zeno.spawn: the program was stopped, since the list it prints into is full: \
                     {why}. `max_items` in `zeno.list` has the oldest go"
                )));
                break;
            }
            let mut state = self.shared.state();
            state.spawn_lines_delivered =
                state.spawn_lines_delivered.saturating_add(batch.lines.len() as u64);
        }
        source_changed(&self.shared);
        true
    }

    fn spawn_started(&mut self, id: ProcessId, result: Result<(), crate::host::IoFailure>) {
        let handle = {
            let mut state = self.shared.state();
            let Some(spawn) = state.spawns.get_mut(&id) else { return };
            let handle = spawn.start_handle.take();
            if result.is_err() {
                // It never ran, so nobody hears of its end.
                state.spawns.remove(&id);
            }
            let Some(handle) = handle else { return };
            handle
        };
        if self.pane.is_some() {
            let given = match &result {
                Ok(()) => Ok(MultiValue::from_iter([Value::Table(handle)])),
                Err(failure) => plugin_io::failure_table(&self.lua, failure)
                    .map(|failed| MultiValue::from_iter([Value::Nil, Value::Table(failed)])),
            };
            if !self.job_spawn_started(id, result.as_ref().err(), given) {
                self.shared.stop_spawn(id, "cancelled");
            }
            return;
        }
        let Some(at) = self
            .parked
            .iter()
            .position(|parked| matches!(parked.waits, Waits::Spawn(job) if job == id))
        else {
            self.shared.stop_spawn(id, "cancelled");
            return;
        };
        let running = self.parked.remove(at).running;
        let answer = match result {
            Ok(()) => Ok((Some(handle), None)),
            Err(failure) => {
                plugin_io::failure_table(&self.lua, &failure).map(|error| (None, Some(error)))
            }
        };
        if let Err(error) = &answer {
            self.failed_outside_a_handler(error);
        }
        self.resume_waiting(running, answer.map_err(|error| describe(&error)));
    }

    fn call_process(
        &mut self,
        callback: ProcessCallback,
        delivered_lines: u64,
        table: impl FnOnce(&Lua) -> mlua::Result<Table>,
    ) {
        {
            let state = self.shared.state();
            if !state.settings.enabled_for(callback.pane.as_deref())
                || state
                    .process_breakers
                    .get(&(callback.kind, callback.at.clone()))
                    .is_some_and(Breaker::is_disabled)
            {
                return;
            }
        }
        match table(&self.lua) {
            Ok(args) => {
                if delivered_lines > 0 {
                    let mut state = self.shared.state();
                    state.spawn_lines_delivered =
                        state.spawn_lines_delivered.saturating_add(delivered_lines);
                }
                let handler =
                    Handler::Process { kind: callback.kind, at: callback.at, pane: callback.pane };
                let _ = self.run(&handler, &callback.function, args);
            }
            Err(error) => self.failed_outside_a_handler(&error),
        }
    }

    fn resume_waiting(&mut self, running: Running, result: Result<impl IntoLuaMulti, String>) {
        match result {
            Ok(table) => {
                let may_ask = running.may_ask;
                self.step(running, table, may_ask);
            }
            Err(error) => self.ended(&running, Outcome::failed(1, error)),
        }
    }

    fn resume(&mut self) {
        let given_up = std::mem::take(&mut *self.shared.given_up());
        for run in given_up {
            drop(self.unpark(run));
        }
        let spawns = std::mem::take(&mut self.shared.state().handed_off_spawns);
        for callback in spawns {
            let exit = SpawnExit { reason: Some("handoff"), ..SpawnExit::default() };
            self.call_process(callback, 0, |lua| plugin_process::exit_table(lua, &exit));
        }
        self.settle();
    }

    /// Starts a handler in a thread of its own, so that it can be suspended.
    fn start(&mut self, start: Start) {
        let Start { run, begin, call, may_ask, can_wait } = start;
        let started = self.env.clock.monotonic();
        let (handler, name, func, args, command) = match self.handler_of(begin) {
            Ok(found) => found,
            Err(error) => return self.finished(run, Ran::failed(1, error)),
        };
        let begun = self.context(&call, &args, command.as_ref()).and_then(|context| {
            let thread = self.lua.create_thread(func).map_err(|error| describe(&error))?;
            Ok((context, thread))
        });
        match begun {
            Ok((context, thread)) => {
                let running = Running {
                    thread,
                    handler,
                    name,
                    call,
                    started,
                    run,
                    may_ask,
                    can_wait,
                    cpu: Duration::ZERO,
                };
                self.step(running, context, may_ask);
            }
            Err(error) => {
                let outcome = Outcome::failed(1, error);
                let (event, what) = handler.logged_as();
                self.log_invocation(event, what, &name, &call, &outcome, started);
                self.finished(run, Ran::Done(outcome));
            }
        }
        self.settle();
    }

    /// The function `begin` names, with what it is called with.
    fn handler_of(&self, begin: Begin) -> Result<Beginning, String> {
        let gone = || GONE_WHILE_WAITING.to_string();
        let state = self.shared.state();
        Ok(match begin {
            Begin::Action { at, name, args } => {
                let func = state.actions.get(at).ok_or_else(gone)?.func.clone();
                (Handler::Action(at), name, func, args, None)
            }
            Begin::Command { at, path, name, flags, json, args } => {
                let command = state.commands.get(at).ok_or_else(gone)?;
                let func = command.runs.get(&path).ok_or_else(gone)?.clone();
                (Handler::Command(at), name, func, args, Some((flags, json)))
            }
            Begin::Preview { at, rule } => {
                let func = state.link_loaders.get(at).ok_or_else(gone)?.func.clone();
                (Handler::LinkLoader(at), rule, func, JsonMap::new(), None)
            }
            Begin::Eval { source, chunk_name } => {
                drop(state);
                let chunk = self.lua.load(source).set_name(format!("@{chunk_name}"));
                let func = chunk.into_function().map_err(|error| describe(&error))?;
                (Handler::Eval, chunk_name, func, JsonMap::new(), None)
            }
        })
    }

    /// Resumes the handler suspended on `prompt` with the person's reply.
    fn answer(
        &mut self,
        prompt: u64,
        run: u64,
        reply: Option<PluginReply>,
        may_ask: bool,
        can_wait: bool,
    ) {
        let at = self
            .parked
            .iter()
            .position(|parked| parked.prompt().is_some_and(|asked| asked.id == prompt));
        let Some(at) = at else { return self.finished(run, Ran::failed(1, GONE_WHILE_WAITING)) };
        let Parked { waits: Waits::Prompt(prompt), mut running } = self.parked.remove(at) else {
            return;
        };
        if self.shared.given_up().contains(&run) {
            return;
        }
        running.can_wait = can_wait;
        let answer = prompt.asks.accepts(reply);
        self.step(running, answer, may_ask);
        self.settle();
    }

    /// Starts or resumes a handler's thread, and parks it if it asked the person or waits on
    /// an intent. Tells the end of the run, or what it asks.
    fn step(&mut self, mut running: Running, args: impl IntoLuaMulti, may_ask: bool) {
        let suspending = Suspending {
            thread: running.thread.to_pointer().addr(),
            room: !self.shared.is_stopped() && self.parked.len() < MOST_WAITING,
            may_ask,
            pane: running.call.link.as_ref().map(|link| link.pane.to_string()).or_else(|| {
                running.call.command_pane.clone().or_else(|| running.call.pane.clone())
            }),
            withholds_error: running.withholds_error(),
            caller: running.call.caller,
            asked: None,
            awaited: None,
            exec: None,
            spawn: None,
            answer: None,
        };
        running.may_ask = may_ask;
        // What a run does after it waited is no longer the answer to the request.
        self.shared.state().cause = running.call.cause.take();
        let thread = running.thread.clone();
        let before = self.env.clock.thread_cpu();
        let result = self
            .run_budgeted(&running.handler, Some(suspending), || thread.resume::<MultiValue>(args));
        let left = self.shared.state().suspending.take();
        running.cpu += self.env.clock.thread_cpu().saturating_sub(before);
        let suspended = matches!(thread.status(), ThreadStatus::Resumable);
        let (asked, awaited, exec, spawn) = left.map_or((None, None, None, None), |left| {
            (left.asked, left.awaited, left.exec, left.spawn)
        });
        let call_cpu = self.env.limits().call_cpu;
        let step_failed = result.is_err();
        let waits = match (&result, asked, awaited, exec, spawn) {
            (Ok(_), Some(asks), _, _, _) if suspended => Some(Waits::Prompt(Prompt {
                id: self.env.next_wait(),
                plugin: self.shared.id().clone(),
                layer: self.shared.source.layer,
                asks,
            })),
            (Ok(_), None, Some((operation, submission)), _, _) if suspended => {
                Some(Waits::Intent { operation, submission })
            }
            (Ok(_), None, None, Some(id), _) if suspended => Some(Waits::Exec(id)),
            (Ok(_), None, None, None, Some(id)) if suspended => Some(Waits::Spawn(id)),
            _ => None,
        };
        let outcome = match (result, waits) {
            (Err(error), _) => Outcome::failed(1, error),
            (Ok(_), Some(_)) if running.cpu > call_cpu => Outcome::failed(
                1,
                format!(
                    "The handler used more than {} ms of CPU across its waits.",
                    call_cpu.as_millis()
                ),
            ),
            (Ok(_), Some(Waits::Intent { .. } | Waits::Exec(_) | Waits::Spawn(_)))
                if !running.can_wait =>
            {
                if let Some(id) = spawn {
                    self.shared.stop_spawn(id, "cancelled");
                }
                Outcome::failed(1, "The handler waited on an intent for a caller that cannot wait.")
            }
            (Ok(_), Some(waits)) => {
                let run = running.run;
                match &waits {
                    Waits::Prompt(prompt) => self.finished(run, Ran::Asks(prompt.clone())),
                    Waits::Exec(_) | Waits::Spawn(_) => {
                        self.env.outbox.put(Outgoing::WaitsOnProcess { run });
                    }
                    Waits::Intent { .. } => {}
                }
                self.parked.push(Parked { waits, running });
                return;
            }
            (Ok(_), None) if suspended => {
                Outcome::failed(1, "The handler yielded outside a coroutine of its own.")
            }
            (Ok(values), None) if matches!(running.handler, Handler::Eval) => {
                Outcome::of_script(&values)
            }
            (Ok(values), None) if matches!(running.handler, Handler::LinkLoader(_)) => {
                self.loaded_card(&values)
            }
            (Ok(values), None) => {
                let mut outcome = Outcome::from_lua(&values).unwrap_or_else(|wrong| {
                    Outcome::failed(1, format!("The handler returned {wrong}."))
                });
                if running.call.link.is_some() {
                    outcome.stderr.clear();
                }
                outcome
            }
        };
        if let Some(id) = exec {
            self.shared.cancel_exec(id);
        }
        if !step_failed {
            self.settle_preview(&running.handler, &outcome);
        }
        self.ended(&running, outcome);
    }

    fn loaded_card(&self, returned: &MultiValue) -> Outcome {
        let most = self.env.limits().loaded_card_bytes;
        match crate::link_rule::returned_card(returned, most) {
            Ok(json) => Outcome { json, ..Outcome::default() },
            Err(wrong) => Outcome::failed(1, wrong),
        }
    }

    /// Tells a preview's breaker how a run ended whose last step raised nothing.
    fn settle_preview(&mut self, handler: &Handler, outcome: &Outcome) {
        if matches!(handler, Handler::LinkLoader(_)) {
            let failure = (outcome.exit != 0).then(|| ("error", outcome.stderr.clone()));
            let now = self.env.clock.monotonic();
            self.settle_breaker(handler, failure.as_ref(), None, now);
        }
    }

    fn ended(&self, running: &Running, outcome: Outcome) {
        let (event, what) = running.handler.logged_as();
        self.log_invocation(event, what, &running.name, &running.call, &outcome, running.started);
        self.finished(running.run, Ran::Done(outcome));
    }

    /// The `ctx` an action's or a command's handler is given.
    fn context(
        &self,
        call: &Call,
        args: &JsonMap,
        command: Option<&(JsonMap, bool)>,
    ) -> Result<Table, String> {
        let lua = &self.lua;
        let build = || -> mlua::Result<Table> {
            let context = lua.create_table()?;
            if let Some(link) = &call.link {
                let args = lua.create_table()?;
                let captures = lua.create_table()?;
                for (index, value) in link.captures.iter().enumerate() {
                    if let Some(value) = value {
                        captures.raw_set(index + 1, lua.create_string(value)?)?;
                    }
                }
                args.set("match", lua.create_string(&link.text)?)?;
                args.set("captures", captures)?;
                context.set("args", args)?;
                context.set("pane", link.pane.as_str())?;
                context.set("daemon", link.daemon.as_str())?;
            } else {
                context.set("args", map_to_lua(lua, args)?)?;
                context.set("pane", call.command_pane.as_deref().or(call.pane.as_deref()))?;
            }
            let window = call.window.as_ref();
            let window_pane = window
                .and_then(|window| window.pane.as_ref())
                .map(zeno_core::mirror::backend::PaneId::as_str);
            if let Some(window) = window {
                context.set("window", window.id.as_str())?;
                context.set("pane", window_pane)?;
            }
            context.set("caller_pane", call.caller_pane.as_deref().or(window_pane))?;
            let tab = call.tab.as_ref().or_else(|| window.and_then(|window| window.tab.as_ref()));
            if let Some(tab) = tab {
                context.set("tab", tab.id.as_str())?;
                context.set("daemon", tab.daemon.as_str())?;
            }
            context.set("selection", call.selection.as_deref())?;
            context.set("interactive", call.interactive)?;
            context.set("caller", call.caller.as_str())?;
            if let Some((flags, json)) = command {
                context.set("flags", map_to_lua(lua, flags)?)?;
                context.set("json", *json)?;
                context.set("cwd", call.cwd.as_deref())?;
            }
            Ok(context)
        };
        build().map_err(|error| describe(&error))
    }

    fn log_invocation(
        &self,
        event: &str,
        what: &str,
        name: &str,
        call: &Call,
        outcome: &Outcome,
        started: Duration,
    ) {
        // Never the arguments: a prompt typed to a command is text the run log promises not
        // to hold.
        let mut record = fields([
            ("plugin", self.shared.id().to_string()),
            (what, name.to_string()),
            ("caller", call.caller.as_str().to_string()),
            ("exit", outcome.exit.to_string()),
            ("took_ms", self.env.clock.monotonic().saturating_sub(started).as_millis().to_string()),
        ]);
        if let Some(pane) = &call.pane {
            record.insert("pane".to_string(), pane.clone());
        }
        self.env.log(LogLevel::Info, event, record);
    }
}

/// A handler about to start: which it is, its name, its function, its arguments, and a command's
/// flags with whether it answers in JSON.
type Beginning = (Handler, String, Function, JsonMap, Option<(JsonMap, bool)>);

/// The pane an observation is about, as listeners' filters name one.
#[derive(Default)]
struct About {
    callsign: Option<String>,
    harness: Option<String>,
}

/// Whether `observation` is one `listener` asked for, whatever the state of its breaker.
fn listener_hears(
    listener: &plugin::Listener,
    observation: &Observation,
    subject_pane: Option<&str>,
    about: &About,
) -> bool {
    if !listener.pattern.matches(observation.kind_name()) {
        return false;
    }
    // A targeted observation answers something this plugin did on either daemon.
    if !listener.scope_all
        && !observation.owned
        && (observation.to.is_none() || observation.own_holding)
    {
        return false;
    }
    let named = listener.pane.as_deref().is_none_or(|wanted| {
        subject_pane == Some(wanted) || about.callsign.as_deref() == Some(wanted)
    });
    let harness_matches =
        listener.harness.as_deref().is_none_or(|wanted| about.harness.as_deref() == Some(wanted));
    if !named || !harness_matches {
        return false;
    }
    listener.group.as_deref().is_none_or(|wanted| {
        let group = match &observation.subject {
            Subject::Group(group) => Some(group.as_str()),
            _ => observation.body.get("group").and_then(Json::as_str),
        };
        group == Some(wanted)
    })
}

/// The plugin, group and entry of a tracked answer.
fn banner_answer_of(observation: &Observation) -> Option<(&PluginIdentity, &str, u64)> {
    if observation.kind != Kind::MsgAnswered {
        return None;
    }
    let group = observation.body.get("group").and_then(Json::as_str)?;
    let entry = observation.body.get("entry").and_then(Json::as_u64)?;
    Some((observation.to.as_ref()?, group, entry))
}

/// The table a listener is given: the event's own fields, and what every event carries.
fn event_table(lua: &Lua, observation: &Observation) -> mlua::Result<Table> {
    let event = map_to_lua(lua, &observation.body)?;
    event.set("kind", observation.kind_name())?;
    event.set("at_ms", observation.at_ms)?;
    match &observation.subject {
        Subject::Pane(pane) => {
            event.set("pane", pane.as_str())?;
        }
        Subject::Group(group) => {
            event.set("group", group.as_str())?;
        }
        Subject::Machine(_) | Subject::None => {}
    }
    Ok(event)
}

fn signed(nanos: u128) -> i128 {
    i128::try_from(nanos).unwrap_or(i128::MAX)
}

/// Saves a plugin's store for one of its own states. One that was left behind saves nothing, since
/// the file is another's now.
fn save_own(shared: &Shared) -> bool {
    loop {
        shared.gate.go_on_or_unwind();
        let saving = shared.store().saving();
        // Looked at again with the lock held, and waited for without it: whoever stops the state
        // takes the lock to read what it stored.
        if shared.gate.is_going_on() {
            let saved = write_store(shared, &saving);
            drop(saving);
            shared.gate.go_on_or_unwind();
            return saved;
        }
    }
}

/// Saves a plugin's store, and says whether it could. On failure a schedule made since the last
/// save is taken back out, because a schedule that is not on disk has not happened.
pub(crate) fn save_now(shared: &Shared) -> bool {
    write_store(shared, &shared.store().saving())
}

fn write_store(shared: &Shared, _saving: &MutexGuard<'_, ()>) -> bool {
    let before = {
        let mut state = shared.state();
        state.save_now = false;
        state.timers_before.take()
    };
    let stored = {
        let _published = shared.store().publishing();
        let mut kept = shared.kept();
        // Marked before the write, so that a change made during it is saved by the next one.
        kept.saved();
        if shared.source.layer == Layer::Ephemeral {
            return true;
        }
        kept.stored().clone()
    };
    let Err(error) = shared.env.store.save(&shared.kept_as, &stored) else { return true };
    {
        let mut state = shared.state();
        let mut kept = shared.kept();
        if let Some((timers, generations)) = before {
            kept.restore_timers(timers);
            state.generations = generations;
        }
        // Written again after the next change.
        kept.mark_dirty();
    }
    shared.env.log(
        LogLevel::Warn,
        "plugin.store.write_failed",
        fields([
            ("plugin", shared.id().to_string()),
            ("error", error.to_string()),
            (
                "impact",
                "what the plugin remembered since its last save is lost if the daemon stops now"
                    .to_string(),
            ),
            ("check", "the disk the daemon's state is on: is it full or read-only?".to_string()),
        ]),
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::SystemClock;
    use crate::plugin::Limits;
    use crate::store::{Kept, MemoryStore, Stored};
    use crate::testing::RecordingHost;

    /// A plugin can have states beside the one of its `init.lua`, and they are at work together.
    #[test]
    fn two_states_of_one_plugin_lose_none_of_what_each_adds_to_a_value() {
        const EACH: usize = 200;
        let env = Arc::new(Env::new(
            Box::new(RecordingHost::new()),
            Box::new(MemoryStore::new()),
            Arc::new(SystemClock::new()),
            Limits::default(),
            std::sync::Weak::<crate::crew::Inline>::new(),
        ));
        let source = PluginSource::in_memory(
            "name = \"subject\"\nversion = \"1.0.0\"\napi = \"0.5\"\n",
            &[(
                "init.lua",
                "zeno.on('resync', function() \
                   zeno.store:update('heard', function(heard) return (heard or 0) + 1 end) \
                 end)",
            )],
            Layer::Local,
        )
        .unwrap();
        let store = env.hold_store(Kept::new(Stored::empty(&source.identity())));
        let states = [1, 2].map(|id| {
            Instance::load(Loading {
                id: StateId(id),
                env: Arc::clone(&env),
                source: source.clone(),
                store: Arc::clone(&store),
                kept_as: source.identity(),
                settings: Settled::default(),
                workstation: true,
            })
            .unwrap_or_else(|failed| panic!("{}", failed.error))
        });

        let both_loaded = std::sync::Barrier::new(states.len());
        std::thread::scope(|scope| {
            for mut state in states {
                let both_loaded = &both_loaded;
                scope.spawn(move || {
                    both_loaded.wait();
                    for _ in 0..EACH {
                        let resync = Observation::new(Kind::Resync, Subject::None, 0);
                        state.perform(Work(Task::Batch {
                            observations: Arc::new([resync]),
                            linked: None,
                        }));
                    }
                });
            }
        });
        assert_eq!(store.kept().stored().global["heard"], 2 * EACH);
    }
}
