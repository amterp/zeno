//! One loaded plugin's side of the API: what its Lua state holds, and the Rust functions the
//! prelude builds `zeno` from (`docs/contracts.md`, section 5).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::debug::Debug as LuaDebug;
use mlua::{
    Function, HookTriggers, IntoLuaMulti, Lua, MultiValue, Table, Thread, Value, Variadic, VmState,
};
use zeno_api::pane_request::Request as PaneTypeAsked;
use zeno_core::diagnostics::LogLevel;
use zeno_core::diagnostics::poison;
use zeno_core::diagnostics::sink::RECORD_KEYS;
use zeno_core::overlay::{Rejection, RejectionCode};
use zeno_core::pane_filter::PaneFilter;
use zeno_msg::{GroupDefaults, PolicyFields};
use zeno_verbs::{
    Episode, EpisodeWant, Expect, Field, Holding, PaneFacts, Scalar, Unless, Verb, Want, admits,
};

use crate::PLUGIN_API;
use crate::breaker::Breaker;
use crate::command::{ActionSpec, CommandSpec};
use crate::convert::{json_to_lua, lua_to_json, lua_to_json_beside, map_to_lua, mark_array};
use crate::crew::{Crew, Lane, Seat, StateId};
use crate::duration;
use crate::filter::Seen;
use crate::forward::ForwardChange;
use crate::given::{GivenTable, readonly_source};
use crate::group_change::GroupChange;
use crate::host::{
    Adoptees, Beside, CanvasDocument, CanvasDocumentKind, CanvasImageType, CanvasMove, Cause,
    Clock, Decoration, DecorationKind, Delivery, ExecId, Guards, HistoryAsked, Host, Intent, Json,
    JsonMap, Kind, NewPaneType, Observation, Pane, PaneAnswer, PanePlacement, PaneRead, PluginId,
    PluginIdentity, PluginStore, ProcessId, Publication, Raise, Refused, Settings, Side, StillRuns,
    Subject, Tone, TurnBy, Wanted, World, caps, pane_facts,
};
use crate::instance::{Outbox, Task, Work};
use crate::loader::PluginSource;
use crate::operations::{self, Calling, Operation, Retry, WatchRun};
use crate::pane_jobs::AwaitedVerb;
use crate::pane_run::{self, PaneBreakers, PaneShared};
use crate::plugin_process::{ProcessCallback, ProcessCallbackKind, SpawnHandlers};
use crate::prompt::{self, Asking, Asks, MOST_WAITING, Prompt};
use crate::sandbox;
use crate::store::{Kept, SharedStore, StoredTimer};
use crate::watch::Watch;
use crate::{pane_source, pane_type, pane_ui};

/// How often the instruction hook runs.
const HOOK_EVERY: u32 = 10_000;
const BUDGET_EXHAUSTED: &str = "Lua budget exhausted";

/// What a handler stopped because its plugin was turned off meanwhile raises.
pub(crate) const TURNED_OFF: &str = "the plugin was turned off while this handler ran";

/// The budgets every plugin runs under (section 7.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_spawns: u32,
    pub memory_bytes: usize,
    /// What each pane's Lua may hold.
    pub pane_memory_bytes: usize,
    /// What the fields of one pane may take as JSON.
    pub pane_fields_bytes: usize,
    /// What the lists of one pane may hold outside Lua.
    pub pane_lists_bytes: usize,
    pub handler_instructions: u64,
    pub init_instructions: u64,
    /// CPU time, measured, and a handler found past it is interrupted at the next hook.
    pub handler_cpu: Duration,
    /// CPU time for one call of an action or a command across every step of it: its start, and
    /// each resume after a question or an awaited intent.
    pub call_cpu: Duration,
    /// CPU time for `init.lua`, measured the same way.
    pub load_cpu: Duration,
    /// Listeners and watches together.
    pub listeners: usize,
    pub timers: usize,
    pub actions: usize,
    pub commands: usize,
    /// The text in a card a link rule's function returns.
    pub loaded_card_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_spawns: crate::host::DEFAULT_MAX_SPAWNS,
            memory_bytes: 16 * 1024 * 1024,
            pane_memory_bytes: 16 * 1024 * 1024,
            pane_fields_bytes: 64 * 1024,
            pane_lists_bytes: zeno_rows::Room::DEFAULT_BYTES,
            handler_instructions: 10_000_000,
            init_instructions: 50_000_000,
            handler_cpu: Duration::from_millis(250),
            call_cpu: Duration::from_secs(1),
            load_cpu: Duration::from_secs(2),
            listeners: 256,
            timers: 1024,
            actions: 64,
            commands: 32,
            loaded_card_bytes: zeno_core::overlay::Limits::default().max_card_bytes,
        }
    }
}

/// One record the runtime wrote, as a test reads it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Logged {
    pub level: LogLevel,
    pub event: String,
    pub fields: BTreeMap<String, String>,
}

/// Where the runtime's records go when a test wants to read them instead of the run log.
pub type Captured = Arc<Mutex<Vec<Logged>>>;

/// What every plugin in one runtime shares.
pub(crate) struct Env {
    host: Box<dyn Host>,
    pub(crate) store: Box<dyn PluginStore>,
    pub(crate) clock: Arc<dyn Clock>,
    /// What the instances leave for the runtime to carry on.
    pub(crate) outbox: Outbox,
    /// Who runs the states. The runtime keeps it, since its states keep this.
    crew: Weak<dyn Crew>,
    /// The number the last Lua state was given.
    last_state: AtomicU64,
    /// Moved each time a plugin's actions or its defaults for groups may have changed.
    pub(crate) action_revision: AtomicU64,
    pub(crate) group_defaults_revision: AtomicU64,
    /// Moved when a pane's code begins to listen for events.
    pub(crate) listening_revision: AtomicU64,
    /// The states that run a type in a pane.
    panes: Mutex<BTreeMap<StateId, Weak<Shared>>>,
    /// Every store in memory, for the limit on all of them together.
    stores: Mutex<Vec<Weak<SharedStore>>>,
    limits: Mutex<Limits>,
    /// The settings in force, for what a piece of work reads as it begins.
    settings: Mutex<Arc<Settings>>,
    captured: Mutex<Option<Captured>>,
    interrupts: Mutex<Arc<Interrupts>>,
}

/// Plugins another thread turned off while one of their handlers may be running. The instruction
/// hook stops a running handler of one at its next hook, and no more of its handlers run, so a
/// disable or a push takes effect while a handler runs rather than once the queue in front of it
/// is done.
///
/// Each mark stops only the Lua states made before it. The code a push brings runs while the code
/// it replaces is stopped.
#[derive(Debug, Default)]
pub struct Interrupts {
    /// How many Lua states were ever made, which numbers them.
    states: AtomicU64,
    marks: Mutex<Marks>,
    loading: AtomicBool,
    /// The plugins whose handlers run now by the number of their state, to say what keeps them
    /// busy.
    running: Mutex<BTreeMap<u64, PluginId>>,
    /// Set while a handoff waits for the plugins to stop: due timers wait, between one handler
    /// and the next, so the thread answers it.
    yielding: AtomicBool,
}

/// Each mark is how many states had been made when it was set.
#[derive(Debug, Default)]
struct Marks {
    plugins: HashMap<PluginId, u64>,
    /// One for each push not yet loaded that replaces the plugin or takes it away.
    replaced: HashMap<PluginId, Vec<u64>>,
    /// One for each `disable --all-user` not yet carried out.
    not_built_in: Vec<u64>,
}

impl Interrupts {
    fn marks(&self) -> MutexGuard<'_, Marks> {
        poison::lock(&self.marks, "plugin.interrupts")
    }

    pub(crate) fn number_state(&self) -> u64 {
        self.states.fetch_add(1, Ordering::SeqCst)
    }

    fn states(&self) -> u64 {
        self.states.load(Ordering::SeqCst)
    }

    pub fn ask_to_yield(&self, yielding: bool) {
        self.yielding.store(yielding, Ordering::SeqCst);
    }

    pub(crate) fn yielding(&self) -> bool {
        self.yielding.load(Ordering::SeqCst)
    }

    /// What the plugins are busy with, when it is a load or a handler, in words for a log.
    pub fn busy(&self) -> Option<String> {
        if let Some(plugin) = poison::lock(&self.running, "plugin.interrupts").values().next() {
            return Some(format!("a handler of the plugin `{plugin}` was running"));
        }
        self.loading.load(Ordering::SeqCst).then(|| "plugins were being loaded".to_string())
    }

    pub fn set_loading(&self, loading: bool) {
        self.loading.store(loading, Ordering::SeqCst);
    }

    pub(crate) fn runs(&self, state: u64, plugin: &PluginId) {
        poison::lock(&self.running, "plugin.interrupts").insert(state, plugin.clone());
    }

    pub(crate) fn ran(&self, state: u64) {
        poison::lock(&self.running, "plugin.interrupts").remove(&state);
    }

    /// Stops `plugin`'s handlers until [`Interrupts::release`].
    pub fn stop(&self, plugin: &PluginId) {
        self.marks().plugins.insert(plugin.clone(), self.states());
    }

    pub fn release(&self, plugin: &PluginId) {
        self.marks().plugins.remove(plugin);
    }

    /// Stops the handlers of `plugin` unless the copy that runs is built in, which no push
    /// replaces, until as many [`Interrupts::release_replaced`] calls.
    pub fn stop_replaced(&self, plugin: &PluginId) {
        self.marks().replaced.entry(plugin.clone()).or_default().push(self.states());
    }

    pub fn release_replaced(&self, plugin: &PluginId) {
        let mut marks = self.marks();
        if let Some(pushes) = marks.replaced.get_mut(plugin) {
            pushes.pop();
            // The pushes left replace what this one loaded too.
            pushes.fill(self.states());
            if pushes.is_empty() {
                marks.replaced.remove(plugin);
            }
        }
    }

    /// Stops the handlers of every plugin that is not built in, until as many
    /// [`Interrupts::release_not_built_in`] calls.
    pub fn stop_not_built_in(&self) {
        self.marks().not_built_in.push(self.states());
    }

    pub fn release_not_built_in(&self) {
        let mut marks = self.marks();
        marks.not_built_in.pop();
        marks.not_built_in.fill(self.states());
    }

    /// Whether the state numbered `state`, which runs `plugin` from `layer`, is stopped.
    pub(crate) fn stops(&self, plugin: &PluginId, layer: crate::loader::Layer, state: u64) -> bool {
        let marks = self.marks();
        let stops = |mark: &u64| state < *mark;
        (layer != crate::loader::Layer::Builtin
            && (marks.not_built_in.iter().any(stops)
                || marks.replaced.get(plugin).is_some_and(|pushes| pushes.iter().any(stops))))
            || marks.plugins.get(plugin).is_some_and(stops)
    }
}

impl Env {
    pub(crate) fn new(
        host: Box<dyn Host>,
        store: Box<dyn PluginStore>,
        clock: Arc<dyn Clock>,
        limits: Limits,
        crew: Weak<dyn Crew>,
    ) -> Env {
        Env {
            host,
            store,
            clock,
            outbox: Outbox::default(),
            crew,
            last_state: AtomicU64::new(0),
            action_revision: AtomicU64::new(0),
            group_defaults_revision: AtomicU64::new(0),
            listening_revision: AtomicU64::new(0),
            panes: Mutex::default(),
            stores: Mutex::default(),
            limits: Mutex::new(limits),
            settings: Mutex::default(),
            captured: Mutex::new(None),
            interrupts: Mutex::default(),
        }
    }

    pub(crate) fn next_state(&self) -> StateId {
        StateId(self.last_state.fetch_add(1, Ordering::Relaxed) + 1)
    }

    pub(crate) fn add(&self, id: StateId, seat: Seat) {
        if let Some(crew) = self.crew.upgrade() {
            crew.add(id, seat);
        }
    }

    /// The number of a new question or of anything else that a handler waits for.
    pub(crate) fn next_wait(&self) -> u64 {
        prompt::next_id(self.clock.now_ms())
    }

    /// Counts `shared` among the states that run a type in a pane, for as long as it runs.
    pub(crate) fn add_pane(&self, shared: &Arc<Shared>) {
        let mut panes = poison::lock(&self.panes, "plugin.panes");
        panes.insert(shared.state_id(), Arc::downgrade(shared));
    }

    /// The states that run a type in a pane now.
    pub(crate) fn panes(&self) -> Vec<Arc<Shared>> {
        let mut panes = poison::lock(&self.panes, "plugin.panes");
        let mut running = Vec::with_capacity(panes.len());
        panes.retain(|_, shared| {
            let shared = shared.upgrade().filter(|shared| !shared.gate.is_left_behind());
            running.extend(shared.clone());
            shared.is_some()
        });
        running
    }

    pub(crate) fn pane_state(&self, id: StateId) -> Option<Arc<Shared>> {
        poison::lock(&self.panes, "plugin.panes").get(&id)?.upgrade()
    }

    /// Has a state do `task`, unless the runtime is gone.
    pub(crate) fn post(&self, id: StateId, lane: Lane, task: Task) {
        if let Some(crew) = self.crew.upgrade() {
            crew.post(id, lane, Work(task));
        }
    }

    /// Holds what a plugin keeps where every state of the plugin reaches it, and counts it
    /// against what all plugins may keep together.
    pub(crate) fn hold_store(&self, kept: Kept) -> Arc<SharedStore> {
        let store = Arc::new(SharedStore::new(kept));
        let mut stores = poison::lock(&self.stores, "plugin.stores");
        stores.retain(|store| store.strong_count() > 0);
        stores.push(Arc::downgrade(&store));
        store
    }

    /// What every store in memory but `own` holds.
    fn others_bytes(&self, own: &Arc<SharedStore>) -> usize {
        let others: Vec<_> = poison::lock(&self.stores, "plugin.stores")
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|store| !Arc::ptr_eq(store, own))
            .collect();
        others.iter().map(|store| store.kept().bytes()).sum()
    }

    /// The budgets as they stand. A state's memory limit is set as it is made, so a change to it
    /// reaches a plugin only when the plugin loads again.
    pub(crate) fn limits(&self) -> Limits {
        poison::lock(&self.limits, "plugin.limits").clone()
    }

    pub(crate) fn interrupts(&self) -> Arc<Interrupts> {
        Arc::clone(&poison::lock(&self.interrupts, "plugin.interrupts"))
    }

    pub(crate) fn set_interrupts(&self, interrupts: Arc<Interrupts>) {
        *poison::lock(&self.interrupts, "plugin.interrupts") = interrupts;
    }

    pub(crate) fn set_limits(&self, limits: Limits) {
        *poison::lock(&self.limits, "plugin.limits") = limits;
    }

    pub(crate) fn settings(&self) -> Arc<Settings> {
        Arc::clone(&poison::lock(&self.settings, "plugin.settings_in_force"))
    }

    pub(crate) fn set_settings(&self, settings: Settings) {
        *poison::lock(&self.settings, "plugin.settings_in_force") = Arc::new(settings);
    }

    pub(crate) fn host(&self) -> &dyn Host {
        &*self.host
    }

    pub(crate) fn capture(&self) -> Captured {
        let captured = Captured::default();
        *poison::lock(&self.captured, "plugin.log") = Some(Arc::clone(&captured));
        captured
    }

    pub(crate) fn log(&self, level: LogLevel, event: &str, fields: BTreeMap<String, String>) {
        let captured = poison::lock(&self.captured, "plugin.log").clone();
        match captured {
            Some(captured) => poison::lock(&captured, "plugin.log").push(Logged {
                level,
                event: event.to_string(),
                fields,
            }),
            None => zeno_core::diagnostics::log::emit(level, event, fields),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// `init.lua` is running, which is when a plugin registers.
    Loading,
    /// The file of a pane type is running, which gives back the type's table and does nothing else.
    Declaring,
    Idle,
    Handling,
    /// A `config.changed` listener is running, the one handler that may declare again what
    /// it declared at load.
    Reconfiguring,
}

#[derive(Debug)]
enum Spent {
    Instructions,
    Cpu,
}

#[derive(Debug)]
struct BudgetOverrun {
    spent: Spent,
    location: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Budget {
    limit: u64,
    used: u64,
    /// The thread's CPU time when the handler began.
    started: Duration,
    cpu: Duration,
    overrun: Option<BudgetOverrun>,
}

impl Budget {
    /// Counts `instructions` more, marks the budget spent once they or the CPU time (`now`, the
    /// thread's) run past it, and captures the location before Lua unwinds.
    fn charge(
        &mut self,
        instructions: u64,
        now: Duration,
        locate: impl FnOnce() -> Option<String>,
    ) -> bool {
        self.used += instructions;
        if self.overrun.is_none() {
            let spent = if self.used > self.limit {
                Some(Spent::Instructions)
            } else if now.saturating_sub(self.started) > self.cpu {
                Some(Spent::Cpu)
            } else {
                None
            };
            self.overrun = spent.map(|spent| BudgetOverrun { spent, location: locate() });
        }
        self.overrun.is_some()
    }

    pub(crate) fn failure(
        &self,
        subject: impl FnOnce() -> String,
    ) -> Option<(&'static str, String)> {
        let overrun = self.overrun.as_ref()?;
        let (kind, allowance) = match overrun.spent {
            Spent::Instructions => ("instructions", format!("{} instructions", self.limit)),
            Spent::Cpu => ("cpu", format!("{} ms of CPU time", self.cpu.as_millis())),
        };
        let detail = format!("{} ran past its budget of {allowance}", subject());
        let detail = match &overrun.location {
            Some(location) => format!("{location}: {detail}"),
            None => detail,
        };
        Some((kind, detail))
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Pattern {
    Exact(String),
    /// `pane.*`, kept as `pane.`.
    Prefix(String),
    Any(Vec<Pattern>),
}

impl Pattern {
    pub(crate) fn matches(&self, kind: &str) -> bool {
        match self {
            Pattern::Exact(name) => name == kind,
            Pattern::Prefix(prefix) => kind.starts_with(prefix.as_str()),
            Pattern::Any(patterns) => patterns.iter().any(|pattern| pattern.matches(kind)),
        }
    }

    pub(crate) fn hears_plugins(&self) -> bool {
        match self {
            Pattern::Exact(name) | Pattern::Prefix(name) => name.starts_with("plugin."),
            Pattern::Any(patterns) => patterns.iter().any(Self::hears_plugins),
        }
    }
}

pub(crate) struct Listener {
    pub(crate) pattern: Pattern,
    /// Whether it hears about panes and groups this daemon only mirrors.
    pub(crate) scope_all: bool,
    pub(crate) pane: Option<String>,
    pub(crate) harness: Option<String>,
    pub(crate) group: Option<String>,
    pub(crate) label: String,
    pub(crate) at: String,
    pub(crate) func: Function,
    pub(crate) breaker: Breaker,
}

impl Listener {
    /// Adds the kinds of events the listener hears.
    pub(crate) fn wants(&self, wanted: &mut Wanted) {
        for kind in Kind::NAMED {
            if self.pattern.matches(kind.name()) {
                wanted.add(*kind);
            }
        }
        if self.pattern.hears_plugins() {
            wanted.add(Kind::Plugin);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Ticker {
    pub(crate) id: u64,
    /// When it is next due, on the monotonic clock.
    pub(crate) due: Duration,
    pub(crate) every: Option<Duration>,
    pub(crate) label: String,
    pub(crate) at: String,
    pub(crate) func: Function,
}

pub(crate) struct Action {
    pub(crate) spec: ActionSpec,
    pub(crate) at: String,
    pub(crate) func: Function,
    pub(crate) breaker: Breaker,
}

pub(crate) struct Command {
    pub(crate) spec: CommandSpec,
    pub(crate) at: String,
    /// Each `run`, under the subcommand words that reach it. The command's own is under `""`.
    pub(crate) runs: BTreeMap<String, Function>,
    pub(crate) breaker: Breaker,
}

/// Settings a state has yet to take.
pub(crate) enum Newest {
    /// The plugin's own settings changed, which its `config.changed` listeners are told.
    Settings(Settled),
    /// Only where the panes are changed.
    Placements(Placements),
}

type Placements = Option<Arc<BTreeMap<String, PanePlacement>>>;

/// A plugin's settings after its manifest's defaults and checks.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Settled {
    pub(crate) root: JsonMap,
    /// Whole tables, for the panes whose settings differ from the root's.
    pub(crate) panes: BTreeMap<String, JsonMap>,
    pub(crate) pane_placements: Option<Arc<BTreeMap<String, PanePlacement>>>,
}

impl Settled {
    pub(crate) fn for_pane(&self, pane: Option<&str>) -> &JsonMap {
        pane.and_then(|pane| self.panes.get(pane)).unwrap_or(&self.root)
    }

    pub(crate) fn enabled_for(&self, pane: Option<&str>) -> bool {
        enabled(self.for_pane(pane))
    }

    pub(crate) fn covers_placement(&self, pane: Option<&str>, world: &World) -> bool {
        self.pane_placements.as_ref().is_none_or(|placements| {
            pane.and_then(|id| world.panes.iter().find(|pane| pane.record.pane == id)).is_none_or(
                |pane| {
                    placements.get(&pane.record.pane).is_some_and(|held| {
                        held.harness == pane.record.harness
                            && held.directory == pane.record.directory
                    })
                },
            )
        })
    }
}

pub(crate) fn enabled(settings: &JsonMap) -> bool {
    settings.get("enabled").and_then(Json::as_bool).unwrap_or(true)
}

pub(crate) enum HandlerWorld {
    Unread,
    Report(Arc<zeno_api::Pane>),
    Read(Arc<World>),
}

pub(crate) struct OverlaySubmission {
    pub(crate) key: String,
    pub(crate) generation: u64,
    pub(crate) id: String,
}

/// Who caused what a plugin's listeners are hearing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hearing {
    /// The person, through one of the plugin's cards: a button they pressed, an answer they
    /// sent, or an effect they produced.
    Person,
    Other,
}

/// Everything one plugin holds that its Lua functions reach.
pub(crate) struct State {
    pub(crate) phase: Phase,
    /// Why the plugin was stopped while running, if it was.
    pub(crate) stopped: Option<String>,
    /// What the Lua state held when its last handler returned. Asking Lua itself waits for the
    /// handler that runs.
    pub(crate) memory_bytes: usize,
    pub(crate) overlay_submission: Option<OverlaySubmission>,
    /// The last refusal logged for each overlay key, so a repeated one is logged once.
    overlay_refusals: BTreeMap<String, String>,
    pub(crate) listeners: Vec<Listener>,
    pub(crate) watches: Vec<Watch>,
    /// The run of a watch that is running now, which `zeno.again` asks for and whose calls
    /// are its own to hear the ending of.
    pub(crate) running_watch: Option<WatchRun>,
    pub(crate) tickers: Vec<Ticker>,
    pub(crate) actions: Vec<Action>,
    pub(crate) link_rules: Vec<zeno_core::link_rules::PluginLinkRule>,
    pub(crate) link_loaders: Vec<crate::link_rule::Loader>,
    pub(crate) link_rule_problem: Option<String>,
    pub(crate) commands: Vec<Command>,
    pub(crate) group_defaults: Option<GroupDefaults>,
    /// Set when `zeno.group_defaults` declared, for the runtime to republish.
    pub(crate) defaults_declared: bool,
    /// One breaker for the `after` timers armed at each place in the source, since each of
    /// them runs once and a chain that keeps failing must still stop.
    pub(crate) after_breakers: HashMap<String, Breaker>,
    pub(crate) exec_breakers: HashMap<String, Breaker>,
    pub(crate) pane_breakers: PaneBreakers,
    pub(crate) execs: HashMap<ExecId, Option<crate::plugin_io::ExecCallback>>,
    pub(crate) counters: crate::diagnostics::Counters,
    pub(crate) process_pane: Option<String>,
    /// The request that started the run whose step runs now.
    pub(crate) cause: Option<Cause>,
    pub(crate) process_breakers: HashMap<(ProcessCallbackKind, String), Breaker>,
    pub(crate) spawns: HashMap<ProcessId, SpawnHandlers>,
    pub(crate) handed_off_spawns: Vec<ProcessCallback>,
    pub(crate) spawn_total: u64,
    pub(crate) spawn_lines_delivered: u64,
    pub(crate) spawn_lines_dropped: u64,
    pub(crate) pid_watches: HashMap<ProcessId, ProcessCallback>,
    next_ticker: u64,
    /// What every other plugin's store holds, for the limit on all of them together.
    pub(crate) others_bytes: usize,
    /// Set by `schedule` and `unschedule`, whose change is saved when the handler returns.
    pub(crate) save_now: bool,
    /// The durable timers as they were before this handler changed them, to put back if the
    /// save fails.
    pub(crate) timers_before: Option<(Vec<StoredTimer>, HashMap<String, u64>)>,
    /// Which `schedule` call each durable timer's entry came from.
    pub(crate) generations: HashMap<String, u64>,
    next_generation: u64,
    world: HandlerWorld,
    linked_settings: Option<(String, Arc<JsonMap>)>,
    pub(crate) settings: Settled,
    pub(crate) budget: Budget,
    pub(crate) out_of_memory: bool,
    /// Answers to banners told to every listener but one its breaker stopped, by group and
    /// entry. They stay unmarked so that a load, which starts that listener again, tells it;
    /// until then this keeps each from being told again to the listeners that heard it.
    pub(crate) told_but_for_stopped: Vec<(String, u64)>,
    /// Set while a handler that may ask the person runs.
    pub(crate) suspending: Option<Suspending>,
    /// Who caused what the listeners running now are hearing.
    pub(crate) hearing: Hearing,
    /// What `zeno.emit` queued for the other plugins.
    pub(crate) emitted: Vec<Observation>,
}

/// What a Lua state runs of its plugin.
pub(crate) enum Role {
    /// Its `init.lua`, and what that registers.
    Plugin,
    /// The file of a pane type, once, to read what the type declares.
    Types,
    /// A pane type in one pane.
    Pane(Arc<PaneShared>),
}

/// What every state of one plugin is made with.
pub(crate) struct PluginParts {
    pub(crate) source: Arc<PluginSource>,
    pub(crate) store: Arc<SharedStore>,
    pub(crate) kept_as: PluginIdentity,
    pub(crate) settings: Settled,
    pub(crate) workstation: bool,
}

pub(crate) struct Shared {
    id: StateId,
    pub(crate) role: Role,
    pub(crate) env: Arc<Env>,
    /// The state's number among all that were ever made, by [`Interrupts`].
    born: u64,
    pub(crate) source: Arc<PluginSource>,
    workstation: bool,
    pub(crate) reads_own_holdings: AtomicBool,
    identity: PluginIdentity,
    pub(crate) overlay_owner: zeno_core::overlay::Owner,
    /// What the plugin keeps in its store. A thread that needs both locks takes the state's
    /// first, and neither is held while the store is written to disk.
    store: Arc<SharedStore>,
    /// Where the store is read from and saved to: under the plugin's own identity, or under its
    /// name alone while it has yet to take what is kept there.
    pub(crate) kept_as: PluginIdentity,
    pub(crate) gate: Arc<Gate>,
    /// Settings the state has yet to take.
    newest: Mutex<Option<Newest>>,
    /// Runs whose callers were told they failed while the state was stuck. It goes on with none.
    given_up: Mutex<HashSet<u64>>,
    state: Mutex<State>,
    /// What the plugin printed, when its prints are collected for a caller and not logged.
    printed: Mutex<Option<String>>,
}

/// Whether a state that is stuck in a call may go on once the call returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Standing {
    #[default]
    GoesOn,
    /// Its store has been read for a handoff, so it changes nothing until the handoff has failed.
    Waits,
    /// Another state has taken its place.
    LeftBehind,
}

/// What a state may not do now, looked at before each call of the API.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    /// The function given to `store:update` runs, with every other writer of the store waiting.
    updating: AtomicBool,
    standing: Mutex<Standing>,
    /// Told when `standing` changes.
    changed: Condvar,
}

impl Gate {
    fn check(&self) -> Result<(), &'static str> {
        if self.updating.load(Ordering::Relaxed) {
            return Err("the function given to `store:update` may not call Zeno: read what it \
                        needs before, and act on what it changed after");
        }
        if self.goes_on() { Ok(()) } else { Err(TURNED_OFF) }
    }

    /// Whether the state goes on, once that is known.
    pub(crate) fn goes_on(&self) -> bool {
        let mut standing = self.standing();
        while *standing == Standing::Waits {
            standing = poison::recover(self.changed.wait(standing), "plugin.gate");
        }
        *standing == Standing::GoesOn
    }

    /// Ends the piece of work in hand when another state has taken this one's place. It unwinds out
    /// of [`crate::instance::Instance::perform`], since nothing that would follow is this state's
    /// to do any more: what its handler emitted, what its panes' ends change, its next listener.
    pub(crate) fn go_on_or_unwind(&self) {
        if !self.goes_on() {
            std::panic::resume_unwind(Box::new(TURNED_OFF));
        }
    }

    /// Whether the state goes on now, without waiting to know.
    pub(crate) fn is_going_on(&self) -> bool {
        *self.standing() == Standing::GoesOn
    }

    pub(crate) fn is_left_behind(&self) -> bool {
        *self.standing() == Standing::LeftBehind
    }

    pub(crate) fn hold(&self) {
        *self.standing() = Standing::Waits;
    }

    pub(crate) fn let_go_on(&self) {
        *self.standing() = Standing::GoesOn;
        self.changed.notify_all();
    }

    pub(crate) fn leave_behind(&self) {
        *self.standing() = Standing::LeftBehind;
        self.changed.notify_all();
    }

    fn standing(&self) -> MutexGuard<'_, Standing> {
        poison::lock(&self.standing, "plugin.gate")
    }

    /// Runs `change`, the function given to `store:update`.
    fn updating<T>(&self, change: impl FnOnce() -> T) -> T {
        self.updating.store(true, Ordering::Relaxed);
        let changed = change();
        self.updating.store(false, Ordering::Relaxed);
        changed
    }
}

static OVERLAY_EPOCH: AtomicU64 = AtomicU64::new(1);

/// How much of what a script printed is kept for its caller.
pub(crate) const PRINTED_BYTES: usize = 1024 * 1024;

impl Shared {
    pub(crate) fn new(id: StateId, role: Role, env: Arc<Env>, plugin: PluginParts) -> Shared {
        let PluginParts { source, store, kept_as, settings, workstation } = plugin;
        let state = State {
            phase: Phase::Idle,
            stopped: None,
            memory_bytes: 0,
            overlay_submission: None,
            overlay_refusals: BTreeMap::new(),
            hearing: Hearing::Other,
            listeners: Vec::new(),
            watches: Vec::new(),
            running_watch: None,
            tickers: Vec::new(),
            actions: Vec::new(),
            link_rules: Vec::new(),
            link_loaders: Vec::new(),
            link_rule_problem: None,
            commands: Vec::new(),
            group_defaults: None,
            defaults_declared: false,
            after_breakers: HashMap::new(),
            exec_breakers: HashMap::new(),
            pane_breakers: PaneBreakers::new(),
            execs: HashMap::new(),
            counters: crate::diagnostics::Counters::default(),
            process_pane: None,
            cause: None,
            process_breakers: HashMap::new(),
            spawns: HashMap::new(),
            handed_off_spawns: Vec::new(),
            spawn_total: 0,
            spawn_lines_delivered: 0,
            spawn_lines_dropped: 0,
            pid_watches: HashMap::new(),
            next_ticker: 0,
            others_bytes: 0,
            save_now: false,
            timers_before: None,
            generations: HashMap::new(),
            next_generation: 0,
            world: HandlerWorld::Unread,
            linked_settings: None,
            settings,
            budget: Budget {
                limit: 0,
                used: 0,
                started: Duration::ZERO,
                cpu: env.limits().handler_cpu,
                overrun: None,
            },
            out_of_memory: false,
            told_but_for_stopped: Vec::new(),
            suspending: None,
            emitted: Vec::new(),
        };
        let identity = source.identity();
        let overlay_owner = zeno_core::overlay::Owner {
            identity: zeno_core::overlay::Identity::Plugin {
                name: identity.name.to_string(),
                source: identity.source.clone(),
            },
            epoch: OVERLAY_EPOCH.fetch_add(1, Ordering::Relaxed),
        };
        let born = env.interrupts().number_state();
        Shared {
            id,
            role,
            env,
            born,
            source,
            workstation,
            reads_own_holdings: AtomicBool::new(false),
            identity,
            overlay_owner,
            store,
            gate: Arc::default(),
            kept_as,
            newest: Mutex::default(),
            given_up: Mutex::default(),
            state: Mutex::new(state),
            printed: Mutex::new(None),
        }
    }

    /// Another state of the same plugin, which has the plugin's store and its settings as they
    /// stand.
    pub(crate) fn beside(&self, id: StateId, role: Role) -> Shared {
        Shared::new(
            id,
            role,
            Arc::clone(&self.env),
            PluginParts {
                source: Arc::clone(&self.source),
                store: Arc::clone(&self.store),
                kept_as: self.kept_as.clone(),
                settings: self.state().settings.clone(),
                workstation: self.workstation,
            },
        )
    }

    pub(crate) fn id(&self) -> &PluginId {
        self.source.id()
    }

    /// What this state's Lua may hold.
    pub(crate) fn most_memory_bytes(&self) -> usize {
        let limits = self.env.limits();
        if self.pane().is_some() { limits.pane_memory_bytes } else { limits.memory_bytes }
    }

    pub(crate) fn state_id(&self) -> StateId {
        self.id
    }

    /// The pane this state runs a type in.
    pub(crate) fn pane(&self) -> Option<&Arc<PaneShared>> {
        match &self.role {
            Role::Pane(pane) => Some(pane),
            Role::Plugin | Role::Types => None,
        }
    }

    /// Does what others would notice. A pane has it done once its handler is kept, so nothing can
    /// be said of it yet.
    pub(crate) fn send<T>(
        self: &Arc<Self>,
        act: impl FnOnce(&Arc<Shared>) -> T + Send + 'static,
    ) -> mlua::Result<Option<T>> {
        match self.pane() {
            Some(pane) => {
                pane.note(Box::new(move |shared| drop(act(shared)))).map_err(wrong)?;
                Ok(None)
            }
            None => Ok(Some(act(self))),
        }
    }

    /// Refuses what goes on afterwards, such as a program or a timer, while the code that runs only
    /// says what the pane shows.
    pub(crate) fn check_may_start(&self, what: &str) -> mlua::Result<()> {
        let may = self.pane().map_or(Ok(()), |pane| pane.check_may_change());
        may.map_err(|why| wrong(format!("{what}: {why}")))
    }

    /// Whether `pane` is one that is being made, also one whose call has not gone out yet.
    fn is_opening(&self, pane: &str) -> bool {
        self.pane().is_some_and(|own| own.has_opened(pane)) || self.env.host().is_opening(pane)
    }

    /// The name the daemon knows an operation by. Each pane has names of its own, so that two
    /// panes of a type may call theirs the same.
    pub(crate) fn operation(&self, name: &str) -> String {
        self.pane().map_or_else(|| name.to_string(), |pane| format!("view:{}/{name}", pane.pane))
    }

    /// Whether the end of `operation` is for this state to take in: a pane's own, and for the
    /// plugin's `init.lua` any that no pane's code is left to hear of.
    pub(crate) fn takes_in(&self, operation: &str) -> bool {
        let caller = pane_of_operation(operation);
        match (self.pane(), caller) {
            (Some(own), Some(caller)) => own.pane == caller,
            (Some(_), None) => false,
            (None, None) => true,
            (None, Some(caller)) => !self.env.panes().iter().any(|state| {
                state.identity == self.identity
                    && state.pane().is_some_and(|pane| pane.pane == caller)
            }),
        }
    }

    /// Takes back what the plugin shows for as long as its `init.lua` runs: its cards and its
    /// records.
    pub(crate) fn withdraw(&self) {
        self.env.host().retire_overlays(&self.overlay_owner);
        self.env.host().remove_plugin_records(self.id());
    }

    /// Has what the plugin prints from now on kept for [`Shared::take_printed`].
    pub(crate) fn collect_prints(&self) {
        *self.printed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(String::new());
    }

    pub(crate) fn take_printed(&self) -> String {
        let mut printed = self.printed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        printed.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Keeps a printed line for the caller. False when prints are not collected.
    fn collect_print(&self, line: &str) -> bool {
        let mut printed = self.printed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(text) = printed.as_mut() else { return false };
        if text.len() < PRINTED_BYTES {
            let room = PRINTED_BYTES - text.len();
            if line.len() < room {
                text.push_str(line);
                text.push('\n');
            } else {
                let mut cut = room.min(line.len());
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.push_str(&line[..cut]);
                text.push_str("\n[the rest of what was printed is cut: it passed 1 MiB]\n");
            }
        }
        true
    }

    pub(crate) fn identity(&self) -> &PluginIdentity {
        &self.identity
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        poison::lock(&self.state, "plugin.state")
    }

    pub(crate) fn kept(&self) -> MutexGuard<'_, Kept> {
        self.store.kept()
    }

    pub(crate) fn store(&self) -> &SharedStore {
        &self.store
    }

    pub(crate) fn publish(&self, publication: Publication) -> Result<(), Refused> {
        let cause = self.state().cause.clone();
        self.env.host().publish(self.id(), publication, cause.as_ref())
    }

    /// Whether another thread stopped what this state runs: its plugin was turned off or
    /// replaced meanwhile.
    pub(crate) fn is_interrupted(&self) -> bool {
        self.env.interrupts().stops(self.id(), self.source.layer, self.born)
    }

    pub(crate) fn born(&self) -> u64 {
        self.born
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stopped.is_some()
    }

    /// Leaves settings for the state to take before its next piece of work. Settings it has yet
    /// to take are replaced.
    pub(crate) fn give_settings(&self, settings: Settled) {
        *poison::lock(&self.newest, "plugin.settings") = Some(Newest::Settings(settings));
    }

    /// Leaves where the panes are, by which the state knows whether settings it holds for a pane
    /// are current.
    pub(crate) fn give_placements(&self, placements: Placements) {
        let mut newest = poison::lock(&self.newest, "plugin.settings");
        match &mut *newest {
            Some(Newest::Settings(settings)) => settings.pane_placements = placements,
            _ => *newest = Some(Newest::Placements(placements)),
        }
    }

    pub(crate) fn give_up(&self, run: u64) {
        self.given_up().insert(run);
    }

    pub(crate) fn given_up(&self) -> MutexGuard<'_, HashSet<u64>> {
        poison::lock(&self.given_up, "plugin.given_up")
    }

    pub(crate) fn take_newest(&self) -> Option<Newest> {
        poison::lock(&self.newest, "plugin.settings").take()
    }

    /// Whether the plugin listens for answers to the banners it raises.
    pub(crate) fn hears_answers(&self) -> bool {
        let state = self.state();
        state.listeners.iter().any(|each| each.pattern.matches(Kind::MsgAnswered.name()))
    }

    /// Whether `observation` is for the plugin at all, whatever it listens for.
    pub(crate) fn is_told(&self, observation: &Observation) -> bool {
        observation.to.as_ref().is_none_or(|to| to.is_for(&self.identity))
            && (!observation.own_holding || self.reads_own_holdings.load(Ordering::Relaxed))
    }

    /// Whether anything the state holds has a use for `observation`, so that a plugin which hears
    /// nothing of an event is not given it.
    pub(crate) fn has_use_for(&self, observation: &Observation) -> bool {
        if !observation.to.as_ref().is_none_or(|to| to.is_for(&self.identity)) {
            return false;
        }
        if observation.kind == Kind::IntentEnded {
            let operation = observation.body.get("operation").and_then(Json::as_str);
            return operation.is_some_and(|operation| self.takes_in(operation));
        }
        // What the plugin keeps for a pane, and what waits for an ending, follow these.
        let kept_by = [Kind::PaneOpened, Kind::PaneClosed, Kind::PaneForgotten, Kind::Resync];
        let state = self.state();
        (self.pane().is_none() && kept_by.contains(&observation.kind))
            || !state.watches.is_empty()
            || state.listeners.iter().any(|each| each.pattern.matches(observation.kind_name()))
    }

    pub(crate) fn cancel_exec(&self, id: ExecId) {
        if self.state().execs.remove(&id).is_some() {
            self.env.host().cancel_execs(&[id]);
        }
    }

    pub(crate) fn cancel_execs(&self) {
        let jobs = std::mem::take(&mut self.state().execs);
        if !jobs.is_empty() {
            self.env.host().cancel_execs(&jobs.into_keys().collect::<Vec<_>>());
        }
    }

    pub(crate) fn stop_spawn(&self, id: ProcessId, reason: &'static str) {
        if self.state().spawns.remove(&id).is_some() {
            self.env.host().stop_spawn(id, reason);
            self.log_spawn(
                "plugin.spawn.stopped",
                id,
                BTreeMap::from([("reason".into(), reason.into())]),
            );
        }
    }

    pub(crate) fn cancel_spawns(&self, reason: &'static str) {
        let spawns = std::mem::take(&mut self.state().spawns);
        for (id, spawn) in spawns {
            self.env.host().stop_spawn(id, reason);
            self.log_spawn(
                "plugin.spawn.stopped",
                id,
                BTreeMap::from([("reason".into(), reason.into())]),
            );
            if reason == "handoff"
                && spawn.start_handle.is_none()
                && let Some(callback) = spawn.exit
            {
                self.state().handed_off_spawns.push(callback);
            }
        }
    }

    pub(crate) fn log_spawn(
        &self,
        event: &'static str,
        id: ProcessId,
        mut fields: BTreeMap<String, String>,
    ) {
        fields.insert("spawn_id".to_string(), id.to_string());
        self.log(LogLevel::Info, event, fields);
    }

    pub(crate) fn stop_watching_pid(&self, id: ProcessId) {
        if self.state().pid_watches.remove(&id).is_some() {
            self.env.host().stop_watching_pid(id);
        }
    }

    /// Cancels every process the plugin started and, unless a handoff may still fail, every PID it
    /// watches.
    pub(crate) fn cancel_io(&self, reason: &'static str) {
        self.cancel_execs();
        self.cancel_spawns(reason);
        if reason != "handoff" {
            self.cancel_pid_watches();
        }
    }

    pub(crate) fn cancel_pid_watches(&self) {
        let watches = std::mem::take(&mut self.state().pid_watches);
        for id in watches.into_keys() {
            self.env.host().stop_watching_pid(id);
        }
    }

    /// Starts a handler's budget and forgets the last handler's snapshot.
    pub(crate) fn begin(
        &self,
        phase: Phase,
        instructions: u64,
        cpu: Duration,
        world: HandlerWorld,
        linked_settings: Option<(String, Arc<JsonMap>)>,
    ) {
        let others_bytes = self.env.others_bytes(&self.store);
        let mut state = self.state();
        state.phase = phase;
        state.world = world;
        state.linked_settings = linked_settings;
        state.others_bytes = others_bytes;
        state.budget.limit = instructions;
        state.budget.used = 0;
        state.budget.started = self.env.clock.thread_cpu();
        state.budget.cpu = cpu;
        state.budget.overrun = None;
    }

    pub(crate) fn world(&self) -> Arc<World> {
        let report = match &self.state().world {
            HandlerWorld::Read(world) => return Arc::clone(world),
            HandlerWorld::Report(report) => Some(Arc::clone(report)),
            HandlerWorld::Unread => None,
        };
        let mut world = self.env.host().world();
        if let Some(report) = report {
            Arc::make_mut(&mut world).apply_local_facts(&report);
        }
        self.state().world = HandlerWorld::Read(Arc::clone(&world));
        world
    }

    fn log(&self, level: LogLevel, event: &str, mut fields: BTreeMap<String, String>) {
        fields.insert("plugin".to_string(), self.id().to_string());
        fields.insert("source".to_string(), self.source.layer.as_str().to_string());
        self.env.log(level, event, fields);
    }
}

/// Whether a verb waits for its ending when the call does not say, in a handler that can wait.
const AWAIT_BY_DEFAULT: bool = false;

/// The handler running now is in a thread the runtime can suspend: an action's or a command's.
/// `ui.pick`, `ui.input` and `ui.confirm` suspend it on the person, and a verb called with `await` on its
/// ending.
pub(crate) struct Suspending {
    /// What a failure says in place of the handler's own error, for one given text off a terminal.
    /// A handler can repeat its input in an error, and the log must never hold that text.
    pub(crate) withholds_error: Option<&'static str>,
    /// The Lua thread the handler runs in, by its address: suspending is a yield of that
    /// thread, so one asked for from a coroutine the plugin made would suspend the wrong one.
    pub(crate) thread: usize,
    /// Whether the plugin is under its limit of waiting handlers.
    pub(crate) room: bool,
    /// Whether a window is there to show the person a question.
    pub(crate) may_ask: bool,
    pub(crate) caller: crate::runtime::Caller,
    pub(crate) pane: Option<String>,
    pub(crate) asked: Option<Asks>,
    /// The operation and the submission whose ending the handler waits for.
    pub(crate) awaited: Option<(String, u64)>,
    pub(crate) exec: Option<ExecId>,
    pub(crate) spawn: Option<ProcessId>,
    /// What else a job of a pane waits for, by the number its answer comes with.
    pub(crate) answer: Option<u64>,
}

impl Suspending {
    /// For one stretch of a load, a task or a method of `pane`.
    pub(crate) fn of_a_pane(thread: &Thread, room: bool, may_ask: bool, pane: String) -> Self {
        Suspending {
            withholds_error: None,
            thread: thread.to_pointer().addr(),
            room,
            may_ask,
            caller: crate::runtime::Caller::Plugin,
            pane: Some(pane),
            asked: None,
            awaited: None,
            exec: None,
            spawn: None,
            answer: None,
        }
    }

    /// Refuses a verb that waits for the app without suspending the handler. Every plugin of the
    /// daemon waits with it, which a hover nobody clicked is not worth.
    fn refuse_in_a_hover(suspending: Option<&Suspending>, verb: &str) -> mlua::Result<()> {
        match suspending {
            Some(running) if running.caller == crate::runtime::Caller::Hover => {
                Err(wrong(format!("{verb}: a link preview cannot wait for a window")))
            }
            _ => Ok(()),
        }
    }

    /// Why a verb cannot wait for its ending here, if it cannot.
    pub(crate) fn refuses_await(
        suspending: Option<&Suspending>,
        lua: &Lua,
        outside: &str,
    ) -> Option<String> {
        let Some(suspending) = suspending else {
            return Some(outside.to_string());
        };
        if suspending.thread != lua.current_thread().to_pointer().addr() {
            return Some("a call waits in the handler itself, not in a coroutine".to_string());
        }
        (!suspending.room)
            .then(|| format!("{MOST_WAITING} of this plugin's handlers are already waiting"))
    }
}

fn wrong(message: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(message)
}

/// What a call returns when a cap refused it: `nil` and the reason.
fn refused(lua: &Lua, refused: Refused) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(refused.reason)?)]))
}

/// What a call returns that sent something, for what became of it.
fn sent(lua: &Lua, sent: Option<Result<(), Refused>>) -> mlua::Result<MultiValue> {
    match sent {
        Some(Err(reason)) => refused(lua, reason),
        Some(Ok(())) | None => Ok(done(Value::Boolean(true))),
    }
}

fn done(value: Value) -> MultiValue {
    MultiValue::from_vec(vec![value])
}

/// The intent a call of a verb returns, and a read by name: how that piece of work stands
/// (`docs/contracts.md`, section 5.4). `repeat` says nothing was submitted for it now, which is
/// what marks a remembered `done` as `already`.
pub(crate) fn intent_table(
    lua: &Lua,
    operation: &str,
    known: &Operation,
    repeat: bool,
) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("operation", operation)?;
    table.set("intent", known.work.verb.as_str())?;
    table.set("pane", known.pane.as_deref())?;
    table.set("submission", known.submission)?;
    if let Some(ending) = &known.ending {
        table.set("outcome", ending.outcome.as_str())?;
        table.set("step", ending.step.as_str())?;
        table.set("reason", ending.reason.map(zeno_verbs::Reason::as_str))?;
        table.set("guard", ending.guard.map(zeno_verbs::GuardWord::as_str))?;
        if ending.already || (repeat && ending.outcome == zeno_verbs::Outcome::Done) {
            table.set("already", true)?;
        }
        for (name, value) in ending.detail.iter().flat_map(zeno_verbs::Detail::fields) {
            match value {
                Field::Text(text) => table.set(name, text)?,
                Field::Bool(flag) => table.set(name, flag)?,
                Field::Int(number) => table.set(name, number)?,
                Field::Names(names) => table.set(name, names)?,
                Field::Json(Json::Null) => {}
                Field::Json(value) => table.set(name, json_to_lua(lua, &value)?)?,
            }
        }
    }
    table.set("attempt", known.attempt)?;
    table.set("retry_at_ms", known.retry_at_ms)?;
    if !known.data.is_null() {
        table.set("data", json_to_lua(lua, &known.data)?)?;
    }
    Ok(table)
}

/// A name for a call that gave none, which no other call will ever have: a counter would start
/// over at a reload and name work that is still in flight.
fn unnamed_operation(now_ms: u64) -> String {
    format!("#{:016x}", RandomState::new().hash_one(now_ms))
}

/// The name a plugin gives an operation, which is none that a pane's could have.
fn own_name(what: &str, operation: String) -> mlua::Result<String> {
    if pane_of_operation(&operation).is_some() {
        return Err(wrong(format!(
            "{what}: Zeno names the operations of a pane's code like {operation:?}, so begin yours \
             with something else than `view:`"
        )));
    }
    Ok(operation)
}

fn operation_arg(what: &str, operation: &Value) -> mlua::Result<String> {
    match operation {
        Value::String(operation) => own_name(what, operation.to_string_lossy()),
        other => Err(wrong(format!(
            "{what}: expected the operation's name, and was given a {}",
            other.type_name()
        ))),
    }
}

/// The fields of a pane `expect` can name, in the order a message lists them.
fn expect_fields() -> String {
    let episodes = Episode::ALL.iter().map(|episode| episode.word().as_str());
    ["session", "harness", "parent", "state", "compacting_itself", "context_generation"]
        .into_iter()
        .chain(episodes)
        .collect::<Vec<_>>()
        .join(", ")
}

fn scalar_from(value: &Json) -> Option<Scalar> {
    match value {
        Json::Bool(flag) => Some(Scalar::Bool(*flag)),
        Json::String(text) => Some(Scalar::Text(text.clone())),
        Json::Number(number) => number.as_i64().map(Scalar::Int),
        _ => None,
    }
}

fn scalar_to_json(scalar: &Scalar) -> Json {
    match scalar {
        Scalar::Bool(flag) => Json::Bool(*flag),
        Scalar::Int(number) => Json::from(*number),
        Scalar::Text(text) => Json::String(text.clone()),
    }
}

/// Reads the identity and revision from a holding or a copy of its guard fields.
fn holding_from(what: &str, fields: &JsonMap) -> mlua::Result<Holding> {
    let missing = |key: &str| {
        wrong(format!(
            "{what}: `expect.holding` has no `{key}`: it takes a holding `zeno.holding()` returned"
        ))
    };
    let text = |key: &str| {
        fields.get(key).and_then(Json::as_str).map(str::to_string).ok_or_else(|| missing(key))
    };
    let group = text("group")?;
    let member = text("member")?;
    let first = fields.get("first").and_then(Json::as_u64).ok_or_else(|| missing("first"))?;
    let revision = zeno_verbs::HoldingRevision::parse(&text("revision")?).ok_or_else(|| {
        wrong(format!("{what}: `expect.holding.revision` must come from a holding"))
    })?;
    Ok(Holding {
        group,
        member,
        first,
        revision: revision.change,
        member_instance: revision.member_instance,
        epoch: revision.link_generation,
        stale: fields.get("stale").and_then(Json::as_bool).unwrap_or(false),
    })
}

/// The `expect` guard a plugin wrote as a table: a value for a field, `false` for one that is
/// absent, and for an episode its number or a table of its fields.
fn expect_from(what: &str, value: Json) -> mlua::Result<Expect> {
    let Json::Object(fields) = value else {
        return Err(wrong(format!(
            "{what}: `expect` must be a table of the fields expected, as `pane:expect` builds, \
             and is {value}"
        )));
    };
    let mut expect = Expect::default();
    for (name, value) in fields {
        let must_be = |wanted: &str| {
            wrong(format!("{what}: `expect.{name}` must be {wanted}, and is {value}"))
        };
        let text = || match &value {
            Json::String(text) => Ok(Want::Is(text.clone())),
            Json::Bool(false) => Ok(Want::Absent),
            _ => Err(must_be("a string, or false for none")),
        };
        match name.as_str() {
            "session" => expect.session = Some(text()?),
            "harness" => expect.harness = Some(text()?),
            "parent" => expect.parent = Some(text()?),
            "state" => expect.state = Some(text()?),
            "compacting_itself" => {
                let flag = value.as_bool().ok_or_else(|| must_be("true or false"))?;
                expect.compacting_itself = Some(flag);
            }
            "context_generation" => {
                expect.context_generation = Some(match (&value, value.as_u64()) {
                    (_, Some(generation)) => Want::Is(generation),
                    (Json::Bool(false), _) => Want::Absent,
                    _ => return Err(must_be("a whole number, or false for none")),
                });
            }
            "holding" => {
                expect.holding = Some(match &value {
                    Json::Bool(false) => Want::Absent,
                    Json::Object(holding) => Want::Is(holding_from(what, holding)?),
                    _ => return Err(must_be("a holding, or false for none")),
                });
            }
            other => {
                let Some(episode) = Episode::parse(other) else {
                    return Err(wrong(format!(
                        "{what}: `expect.{name}` is not a field a guard names. The fields are {}, \
                         and holding",
                        expect_fields()
                    )));
                };
                let wanted = match (&value, value.as_u64()) {
                    (_, Some(number)) => EpisodeWant::Number(number),
                    (Json::Bool(false), _) => EpisodeWant::Absent,
                    (Json::Object(fields), _) => {
                        let mut wanted = BTreeMap::new();
                        for (field, value) in fields {
                            let scalar = scalar_from(value).ok_or_else(|| {
                                wrong(format!(
                                    "{what}: `expect.{name}.{field}` must be a string, a whole \
                                     number, true or false, and is {value}"
                                ))
                            })?;
                            wanted.insert(field.clone(), scalar);
                        }
                        EpisodeWant::Fields(wanted)
                    }
                    _ => {
                        return Err(must_be(
                            "the episode's number, a table of its fields, or false for none",
                        ));
                    }
                };
                expect.episodes.insert(episode, wanted);
            }
        }
    }
    Ok(expect)
}

/// An `expect` guard as the table a plugin writes, which [`expect_from`] reads back.
pub(crate) fn expect_to_json(expect: &Expect) -> Json {
    fn text(want: &Want<String>) -> Json {
        match want {
            Want::Is(text) => Json::String(text.clone()),
            Want::Absent => Json::Bool(false),
        }
    }
    let mut fields = JsonMap::new();
    let named = [
        ("session", &expect.session),
        ("harness", &expect.harness),
        ("parent", &expect.parent),
        ("state", &expect.state),
    ];
    for (name, want) in named {
        if let Some(want) = want {
            fields.insert(name.to_string(), text(want));
        }
    }
    if let Some(flag) = expect.compacting_itself {
        fields.insert("compacting_itself".to_string(), Json::Bool(flag));
    }
    match &expect.context_generation {
        Some(Want::Is(generation)) => {
            fields.insert("context_generation".to_string(), Json::from(*generation));
        }
        Some(Want::Absent) => {
            fields.insert("context_generation".to_string(), Json::Bool(false));
        }
        None => {}
    }
    for (episode, wanted) in &expect.episodes {
        let wanted = match wanted {
            EpisodeWant::Absent => Json::Bool(false),
            EpisodeWant::Number(number) => Json::from(*number),
            EpisodeWant::Fields(wanted) => Json::Object(
                wanted.iter().map(|(name, value)| (name.clone(), scalar_to_json(value))).collect(),
            ),
        };
        fields.insert(episode.word().as_str().to_string(), wanted);
    }
    match &expect.holding {
        Some(Want::Is(holding)) => {
            let revision = zeno_verbs::HoldingRevision {
                member_instance: holding.member_instance,
                link_generation: holding.epoch,
                change: holding.revision,
            };
            let holding = serde_json::json!({
                "group": holding.group, "member": holding.member, "first": holding.first,
                "revision": revision, "stale": holding.stale,
            });
            fields.insert("holding".to_string(), holding);
        }
        Some(Want::Absent) => {
            fields.insert("holding".to_string(), Json::Bool(false));
        }
        None => {}
    }
    Json::Object(fields)
}

/// The guard `pane:expect(...)` builds: each named field as the pane's record has it now.
fn expect_of(facts: &PaneFacts, names: &[String]) -> mlua::Result<Expect> {
    let text = |now: &Option<String>| Some(now.clone().map_or(Want::Absent, Want::Is));
    let mut expect = Expect::default();
    for name in names {
        match name.as_str() {
            "session" => expect.session = text(&facts.session),
            "harness" => expect.harness = text(&facts.harness),
            "parent" => expect.parent = text(&facts.parent),
            "state" => expect.state = text(&facts.state),
            "compacting_itself" => expect.compacting_itself = Some(facts.compacting_itself),
            "context_generation" => {
                expect.context_generation =
                    Some(facts.context_generation.map_or(Want::Absent, Want::Is));
            }
            other => {
                let Some(episode) = Episode::parse(other) else {
                    return Err(wrong(format!(
                        "pane:expect: `{name}` is not a field of a pane a guard names. The \
                         fields are {}",
                        expect_fields()
                    )));
                };
                let wanted = facts.episodes.get(&episode).map_or(EpisodeWant::Absent, |now| {
                    let mut fields = now.fields.clone();
                    if let Some(number) = now.number.and_then(|number| i64::try_from(number).ok()) {
                        fields.insert("number".to_string(), Scalar::Int(number));
                    }
                    EpisodeWant::Fields(fields)
                });
                expect.episodes.insert(episode, wanted);
            }
        }
    }
    Ok(expect)
}

/// Where in the plugin's source the running call was made, as `init.lua:41`.
pub(crate) fn caller(lua: &Lua) -> String {
    caller_location(lua).unwrap_or_else(|| "?".to_string())
}

fn caller_location(lua: &Lua) -> Option<String> {
    for level in 1..12 {
        let Some(location) = lua.inspect_stack(level, source_location) else { break };
        if location.is_some() {
            return location;
        }
    }
    None
}

fn source_location(debug: &LuaDebug<'_>) -> Option<String> {
    let source = debug.source();
    let file = source.short_src?;
    if source.what == "C" || file == "zeno" {
        return None;
    }
    let file = file.into_owned();
    Some(match debug.current_line() {
        Some(line) => format!("{file}:{line}"),
        None => file,
    })
}

/// A table of named options, taken apart key by key. A key nobody took is a mistake in the
/// plugin, and `done` says which.
struct Opts {
    what: String,
    fields: JsonMap,
    /// A canvas document's `body`, which JSON cannot hold when it is an image.
    body: Option<Vec<u8>>,
}

impl Opts {
    fn new(what: &str, value: &Value) -> mlua::Result<Opts> {
        Opts::beside(what, value, None)
    }

    /// The options of a call that takes a canvas document, with its `body` taken out of them.
    fn with_body(what: &str, value: &Value) -> mlua::Result<Opts> {
        let body = match value {
            Value::Table(table) => match GivenTable::of(table).get("body")? {
                Value::String(body) => {
                    table.raw_set("body", Value::Nil)?;
                    Some(body.as_bytes().to_vec())
                }
                _ => None,
            },
            _ => None,
        };
        Opts::beside(what, value, body)
    }

    fn beside(what: &str, value: &Value, body: Option<Vec<u8>>) -> mlua::Result<Opts> {
        let fields = match value {
            Value::Nil => JsonMap::new(),
            Value::Table(_) => match lua_to_json_beside(value, body.as_ref().map_or(0, Vec::len)) {
                Ok(Json::Object(fields)) => fields,
                Ok(_) => return Err(wrong(format!("{what}: expected a table of named options"))),
                Err(error) => return Err(wrong(format!("{what}: the options hold {error}"))),
            },
            other => {
                return Err(wrong(format!(
                    "{what}: expected a table of options, and was given a {}",
                    other.type_name()
                )));
            }
        };
        Ok(Opts { what: what.to_string(), fields, body })
    }

    fn take(&mut self, key: &str) -> Option<Json> {
        self.fields.remove(key).filter(|value| !value.is_null())
    }

    fn string(&mut self, key: &str) -> mlua::Result<Option<String>> {
        match self.take(key) {
            Some(Json::String(text)) => Ok(Some(text)),
            Some(other) => {
                Err(wrong(format!("{}: `{key}` must be a string, and is {other}", self.what)))
            }
            None => Ok(None),
        }
    }

    fn required(&mut self, key: &str) -> mlua::Result<String> {
        self.string(key)?.ok_or_else(|| wrong(format!("{}: `{key}` is required", self.what)))
    }

    fn flag(&mut self, key: &str) -> mlua::Result<bool> {
        Ok(self.said(key)?.unwrap_or(false))
    }

    /// A flag, or none when the call does not say.
    fn said(&mut self, key: &str) -> mlua::Result<Option<bool>> {
        match self.take(key) {
            Some(Json::Bool(flag)) => Ok(Some(flag)),
            Some(other) => {
                Err(wrong(format!("{}: `{key}` must be true or false, and is {other}", self.what)))
            }
            None => Ok(None),
        }
    }

    /// How many of something, which is at least one.
    fn count(&mut self, key: &str) -> mlua::Result<Option<u32>> {
        let Some(given) = self.take(key) else { return Ok(None) };
        let count = given.as_u64().and_then(|count| u32::try_from(count).ok());
        count.filter(|&count| count > 0).map(Some).ok_or_else(|| {
            wrong(format!("{}: `{key}` must be a whole number above 0, and is {given}", self.what))
        })
    }

    /// An entry's number in a group's log.
    fn entry_number(&mut self, key: &str) -> mlua::Result<Option<u64>> {
        let Some(given) = self.take(key) else { return Ok(None) };
        given.as_u64().map(Some).ok_or_else(|| {
            wrong(format!("{}: `{key}` must be an entry's number, and is {given}", self.what))
        })
    }

    /// One end of an SSH forward: a port, or the path of a Unix socket.
    fn forward_end(&mut self, key: &str) -> mlua::Result<String> {
        match self.take(key) {
            Some(Json::String(text)) => Ok(text),
            Some(Json::Number(port)) if port.is_u64() => Ok(port.to_string()),
            Some(other) => Err(wrong(format!(
                "{}: `{key}` must be a port or the path of a Unix socket, and is {other}",
                self.what
            ))),
            None => Err(wrong(format!("{}: `{key}` is required", self.what))),
        }
    }

    /// The document a canvas call names: its `kind`, `title`, and `body`, or `url` for a page on
    /// the web. An address a canvas does not load ends the intent rather than raising, since it
    /// is as often data as a mistake in the plugin.
    fn canvas_document(&mut self) -> mlua::Result<CanvasDocument> {
        let kind = match self.required("kind")?.as_str() {
            "markdown" => CanvasDocumentKind::Markdown,
            "html" => CanvasDocumentKind::Html,
            "url" => CanvasDocumentKind::Url,
            "image" => CanvasDocumentKind::Image(self.image_type()?),
            other => {
                return Err(wrong(format!(
                    "{}: `kind` must be \"markdown\", \"html\", \"image\" or \"url\", and is \
                     \"{other}\"",
                    self.what
                )));
            }
        };
        // The options of a call hold at most 4 MiB, under the daemon's limit on a document, so a
        // body over that limit never gets this far.
        let bytes = if kind == CanvasDocumentKind::Url {
            if self.body.is_some() || self.fields.contains_key("body") {
                return Err(wrong(format!(
                    "{}: a canvas of kind \"url\" takes its address as `url`, and no `body`",
                    self.what
                )));
            }
            self.required("url")?.into_bytes()
        } else if let Some(body) = self.body.take() {
            body
        } else {
            self.required("body")?.into_bytes()
        };
        if !matches!(kind, CanvasDocumentKind::Image(_)) && std::str::from_utf8(&bytes).is_err() {
            return Err(wrong(format!("{}: `body` must be UTF-8 text", self.what)));
        }
        let daemon = self.string("daemon")?.unwrap_or_default();
        if kind != CanvasDocumentKind::Url && !daemon.is_empty() {
            return Err(wrong(format!(
                "{}: `daemon` says which machine a `url` is on, so only a canvas of kind \"url\" \
                 takes it",
                self.what
            )));
        }
        let title = self.string("title")?.unwrap_or_default();
        Ok(CanvasDocument { kind, bytes, title, daemon })
    }

    fn image_type(&mut self) -> mlua::Result<CanvasImageType> {
        let named = self.required("image_type")?;
        CanvasImageType::from_media_type(&named).ok_or_else(|| {
            wrong(format!(
                "{}: `image_type` must be \"image/png\", \"image/jpeg\", \"image/gif\", \
                 \"image/webp\" or \"image/svg+xml\", and is \"{named}\"",
                self.what
            ))
        })
    }

    fn side(&mut self) -> mlua::Result<Option<Side>> {
        match self.string("side")? {
            None => Ok(None),
            Some(word) => Side::parse(&word).map(Some).ok_or_else(|| {
                wrong(format!(
                    "{}: `side` must be \"left\", \"right\", \"up\" or \"down\", and is \"{word}\"",
                    self.what
                ))
            }),
        }
    }

    /// `ratio`, the share of the split the existing pane keeps, as a whole percentage.
    fn ratio_percent(&mut self) -> mlua::Result<Option<u8>> {
        let Some(value) = self.take("ratio") else { return Ok(None) };
        match value.as_f64() {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(ratio) if ratio > 0.0 && ratio < 1.0 => {
                Ok(Some(((ratio * 100.0).round() as u8).clamp(1, 99)))
            }
            _ => Err(wrong(format!(
                "{}: `ratio` must be a number between 0 and 1, and is {value}",
                self.what
            ))),
        }
    }

    fn whole(&mut self, key: &str) -> mlua::Result<Option<u64>> {
        match self.take(key) {
            Some(value) => value.as_u64().map(Some).ok_or_else(|| {
                wrong(format!("{}: `{key}` must be a whole number, and is {value}", self.what))
            }),
            None => Ok(None),
        }
    }

    fn strings(&mut self, key: &str) -> mlua::Result<Vec<String>> {
        let not_a_list = |what: &str| wrong(format!("{what}: `{key}` must be a list of strings"));
        match self.take(key) {
            Some(Json::Array(items)) => items
                .into_iter()
                .map(|item| match item {
                    Json::String(text) => Ok(text),
                    _ => Err(not_a_list(&self.what)),
                })
                .collect(),
            Some(Json::Object(empty)) if empty.is_empty() => Ok(Vec::new()),
            Some(_) => Err(not_a_list(&self.what)),
            None => Ok(Vec::new()),
        }
    }

    /// A table of strings by name, such as the variables of an environment.
    fn pane_type(&mut self) -> mlua::Result<NewPaneType> {
        let name = self.string("type")?;
        let args = match self.take("args") {
            None => JsonMap::new(),
            Some(Json::Object(args)) => args,
            // An empty Lua table reads as an empty list.
            Some(Json::Array(empty)) if empty.is_empty() => JsonMap::new(),
            Some(other) => {
                return Err(wrong(format!(
                    "{}: `args` must be a table of the type's arguments by name, and is {other}",
                    self.what
                )));
            }
        };
        Ok(NewPaneType { name, args })
    }

    fn strings_by_name(&mut self, key: &str) -> mlua::Result<BTreeMap<String, String>> {
        let not_a_table =
            |what: &str| wrong(format!("{what}: `{key}` must be a table of strings by name"));
        match self.take(key) {
            Some(Json::Object(fields)) => fields
                .into_iter()
                .map(|(name, value)| match value {
                    Json::String(text) => Ok((name, text)),
                    _ => Err(not_a_table(&self.what)),
                })
                .collect(),
            Some(Json::Array(empty)) if empty.is_empty() => Ok(BTreeMap::new()),
            Some(_) => Err(not_a_table(&self.what)),
            None => Ok(BTreeMap::new()),
        }
    }

    fn duration(&mut self, key: &str) -> mlua::Result<Option<Duration>> {
        match self.take(key) {
            Some(Json::String(text)) => duration::parse(&text)
                .map(Some)
                .map_err(|error| wrong(format!("{}: `{key}`: {error}", self.what))),
            Some(other) => Err(wrong(format!(
                "{}: `{key}` is {other}, and a duration is a string with a unit, as in \"10s\"",
                self.what
            ))),
            None => Ok(None),
        }
    }

    /// The guards and the deadline every intent takes. `now_ms` turns a deadline given as a
    /// point in time into the length a try is carried with.
    fn guards(&mut self, now_ms: u64) -> mlua::Result<Guards> {
        let expect = match self.take("expect") {
            Some(value) => expect_from(&self.what, value)?,
            None => Expect::default(),
        };
        let mut unless = Vec::new();
        for word in self.strings("unless")? {
            let Some(parsed) = Unless::parse(&word) else {
                return Err(wrong(format!(
                    "{}: `unless` takes pending, out_of_reach and holding, and was given \
                     \"{word}\"",
                    self.what
                )));
            };
            if !unless.contains(&parsed) {
                unless.push(parsed);
            }
        }
        let after = self.duration("give_up_after")?;
        let give_up_after_ms = match (after, self.whole("give_up_at_ms")?) {
            (Some(_), Some(_)) => {
                return Err(wrong(format!(
                    "{}: give `give_up_after`, a duration, or `give_up_at_ms`, a time, and not \
                     both",
                    self.what
                )));
            }
            (Some(after), None) => Some(u64::try_from(after.as_millis()).unwrap_or(u64::MAX)),
            (None, Some(at_ms)) => Some(at_ms.saturating_sub(now_ms)),
            (None, None) => None,
        };
        Ok(Guards { expect, unless, give_up_after_ms })
    }

    /// When a repeat may submit the next try: `retry_after`, a duration or `false` for never, or
    /// `retry_at_ms`, a time.
    fn retry(&mut self) -> mlua::Result<Retry> {
        let after = match self.take("retry_after") {
            None => None,
            Some(Json::Bool(false)) => Some(Retry::Never),
            Some(Json::String(text)) => {
                let length = duration::parse(&text)
                    .map_err(|error| wrong(format!("{}: `retry_after`: {error}", self.what)))?;
                Some(Retry::AfterMs(u64::try_from(length.as_millis()).unwrap_or(u64::MAX)))
            }
            Some(other) => {
                return Err(wrong(format!(
                    "{}: `retry_after` is {other}, and it is a duration such as \"1m\", or false \
                     for never",
                    self.what
                )));
            }
        };
        match (after, self.whole("retry_at_ms")?) {
            (Some(_), Some(_)) => Err(wrong(format!(
                "{}: give `retry_after`, a duration, or `retry_at_ms`, a time, and not both",
                self.what
            ))),
            (Some(retry), None) => Ok(retry),
            (None, Some(at_ms)) => Ok(Retry::AtMs(at_ms)),
            (None, None) => Ok(Retry::Backoff),
        }
    }

    /// What the call wants handed back with the intent, within its limit.
    fn data(&mut self) -> mlua::Result<Json> {
        let data = self.take("data").unwrap_or(Json::Null);
        let size_bytes = serde_json::to_vec(&data).map_or(usize::MAX, |encoded| encoded.len());
        if size_bytes > operations::DATA_BYTES {
            return Err(wrong(format!(
                "{}: `data` is {size_bytes} bytes as JSON, and an intent carries at most {}",
                self.what,
                operations::DATA_BYTES
            )));
        }
        Ok(data)
    }

    fn done(self) -> mlua::Result<()> {
        match self.fields.keys().next() {
            Some(unknown) => {
                Err(wrong(format!("{}: `{unknown}` is not an option it takes", self.what)))
            }
            None => Ok(()),
        }
    }
}

fn duration_arg(what: &str, value: &Value) -> mlua::Result<Duration> {
    match value {
        Value::String(text) => duration::parse(&text.to_string_lossy())
            .map_err(|error| wrong(format!("{what}: {error}"))),
        Value::Integer(_) | Value::Number(_) => Err(wrong(format!(
            "{what}: a duration is a string with a unit, as in \"30s\": a bare number does not \
             say whether it means seconds"
        ))),
        other => Err(wrong(format!(
            "{what}: expected a duration such as \"30s\", and was given a {}",
            other.type_name()
        ))),
    }
}

fn function_arg(what: &str, value: Value) -> mlua::Result<Function> {
    match value {
        Value::Function(function) => Ok(function),
        other => Err(wrong(format!(
            "{what}: expected a function, and was given a {}",
            other.type_name()
        ))),
    }
}

fn overlay_handler(shared: &Shared) -> mlua::Result<()> {
    shared.check_may_start("zeno.ui.overlay")?;
    if matches!(shared.state().phase, Phase::Handling | Phase::Reconfiguring) {
        Ok(())
    } else {
        Err(wrong("publish and respond to overlays from a handler"))
    }
}

fn json_arg(what: &str, value: &Value) -> mlua::Result<Json> {
    lua_to_json(value).map_err(|error| wrong(format!("{what}: the value holds {error}")))
}

fn is_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(|first| first.is_ascii_lowercase())
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && name.len() <= 64
}

pub(crate) fn plugin_event_parts(name: &str) -> Option<[&str; 3]> {
    let mut parts = name.strip_prefix("plugin.")?.split('.');
    let names = [parts.next()?, parts.next()?, parts.next()?];
    (parts.next().is_none() && names.into_iter().all(is_name)).then_some(names)
}

fn listener_pattern(what: &str, kind: &str) -> mlua::Result<Pattern> {
    let known = || Kind::NAMED.iter().map(|kind| kind.name()).collect::<Vec<_>>().join(", ");
    if let Some(prefix) = kind.strip_suffix('*') {
        let plugin = prefix.strip_suffix('.').is_some_and(|name| {
            let parts: Vec<_> = name.split('.').collect();
            (1..=3).contains(&parts.len()) && parts[0] == "plugin" && parts.into_iter().all(is_name)
        });
        let matches_any = plugin
            || Kind::NAMED
                .iter()
                .any(|kind| kind.name().starts_with(prefix) && prefix.ends_with('.'));
        return if matches_any {
            Ok(Pattern::Prefix(prefix.to_string()))
        } else {
            Err(wrong(format!(
                "{what}: no kind of event matches `{kind}`. The kinds are {}",
                known()
            )))
        };
    }
    let well_formed = match Kind::parse(kind) {
        Some(Kind::Plugin) => plugin_event_parts(kind).is_some(),
        Some(_) => true,
        None => false,
    };
    if well_formed {
        Ok(Pattern::Exact(kind.to_string()))
    } else {
        Err(wrong(format!(
            "{what}: `{kind}` is not a kind of event. The kinds are {}, and \
             plugin.<id>.<namespace>.<name> for another plugin's",
            known()
        )))
    }
}

/// The pane whose code gave an operation its name, unless a plugin's `init.lua` did
/// ([`Shared::operation`]).
pub(crate) fn pane_of_operation(operation: &str) -> Option<&str> {
    Some(operation.strip_prefix("view:")?.split_once('/')?.0)
}

/// What only a plugin's `init.lua` may do, since it holds for as long as the plugin runs and a
/// pane may close at any time.
const ONLY_IN_INIT: [(&str, &str); 13] = [
    ("action", "zeno.action"),
    ("again", "zeno.again"),
    ("command", "zeno.command"),
    ("group_defaults", "zeno.group_defaults"),
    ("link_rule", "zeno.link_rule"),
    ("put_overlay", "zeno.ui.overlay"),
    ("remove_overlay", "zeno.ui.remove_overlay"),
    ("respond_overlay", "zeno.ui.respond"),
    ("schedule", "zeno.schedule"),
    ("scheduled", "zeno.scheduled"),
    ("unschedule", "zeno.unschedule"),
    ("watch", "zeno.watch"),
    ("watch_run", "zeno.watch"),
];

fn refuse_in_a_pane(lua: &Lua, raw: &Table) -> mlua::Result<()> {
    for (name, what) in ONLY_IN_INIT {
        let refusing = located(lua, move |_, _: MultiValue| {
            Err::<(), _>(wrong(format!(
                "{what} belongs to init.lua, which runs once for the plugin: a pane that wants it \
                 done can `zeno.emit` an event that init.lua listens for"
            )))
        })?;
        raw.set(name, refusing)?;
    }
    Ok(())
}

fn registering(shared: &Shared, what: &str) -> mlua::Result<()> {
    if let Some(pane) = shared.pane() {
        return if pane.is_opening() {
            Ok(())
        } else {
            Err(wrong(format!("{what} is called in the type's `open`, and nowhere else")))
        };
    }
    if shared.state().phase == Phase::Loading {
        Ok(())
    } else {
        Err(wrong(format!(
            "{what} is called from init.lua as the plugin loads, and not from a handler"
        )))
    }
}

fn new_pane(pane: Option<String>, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let command = opts.strings("command")?;
    let run = opts.string("run")?;
    if run.is_some() && !command.is_empty() {
        return Err(wrong(format!(
            "{}: `run` is a shell line and `command` a list of words to quote into one, so give \
             one of them",
            opts.what
        )));
    }
    let mut placement = new_placement(opts)?;
    placement.beside = opts.string("beside")?;
    placement.ratio_percent = opts.ratio_percent()?;
    if placement.beside.is_some() && placement.split.is_none() {
        return Err(wrong(format!(
            "{}: `beside` names the pane to split, so say which side with `split`",
            opts.what
        )));
    }
    if placement.ratio_percent.is_some() && placement.split.is_none() {
        return Err(wrong(format!(
            "{}: `ratio` is the share the split pane keeps, so say which side with `split`",
            opts.what
        )));
    }
    Ok(Intent::New {
        pane,
        machine: opts.string("machine")?,
        run: run.or_else(|| (!command.is_empty()).then(|| shell_line(&command))),
        directory: opts.string("directory")?,
        env: opts.strings_by_name("env")?,
        name: opts.string("name")?,
        helper_of: opts.string("helper_of")?,
        hidden: opts.flag("hidden")?,
        quiet: opts.said("quiet")?,
        show_in_sidebar: opts.said("show_in_sidebar")?,
        typed: opts.pane_type()?,
        placement: (!placement.is_empty()).then_some(placement),
        guards: opts.guards(now_ms)?,
    })
}

fn new_placement(opts: &mut Opts) -> mlua::Result<crate::host::NewPlacement> {
    Ok(crate::host::NewPlacement {
        tab: opts.string("tab")?,
        window: opts.string("window")?,
        split: opts.string("split")?,
        floating: opts.said("floating")?,
        scope: opts.string("scope")?,
        rect: optional_rect(opts)?,
        minimized: opts.said("minimized")?,
        beside: None,
        ratio_percent: None,
    })
}

fn optional_rect(opts: &mut Opts) -> mlua::Result<Option<crate::workspace::Rect>> {
    match opts.take("rect") {
        None | Some(Json::Null) => Ok(None),
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| wrong(format!("{}: invalid rect ({error})", opts.what))),
    }
}

fn canvas_open(opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let beside = if let Some(pane) = opts.string("beside")? {
        Some(Beside { pane, side: opts.side()?, ratio_percent: opts.ratio_percent()? })
    } else if opts.fields.contains_key("side") || opts.fields.contains_key("ratio") {
        return Err(wrong(format!(
            "{}: `side` and `ratio` say how to split `beside`, which is not given",
            opts.what
        )));
    } else {
        None
    };
    Ok(Intent::CanvasOpen {
        name: opts.string("name")?,
        document: opts.canvas_document()?,
        beside,
        show_in_sidebar: opts.said("show_in_sidebar")?,
        guards: opts.guards(now_ms)?,
    })
}

/// The read `zeno.pane.read` asks for. Its options name at most one way of choosing rows.
fn pane_read(pane: String, opts: &Value) -> mlua::Result<zeno_api::ReadPane> {
    use zeno_api::read_pane::Rows;

    let mut opts = Opts::new("zeno.pane.read", opts)?;
    let count = opts.count("count")?;
    let mut chosen = Vec::new();
    for key in ["rows", "newest"] {
        if let Some(rows) = opts.count(key)? {
            chosen.push(Rows::Newest(rows));
        }
    }
    match opts.take("from") {
        None if count.is_some() => {
            return Err(wrong(format!("{}: `count` needs `from`", opts.what)));
        }
        None => {}
        Some(from) => {
            let row = from.as_u64().ok_or_else(|| {
                wrong(format!("{}: `from` must be a row number, and is {from}", opts.what))
            })?;
            let count = count.unwrap_or_default();
            chosen.push(Rows::From(zeno_api::RowsFrom { row, count }));
        }
    }
    if opts.flag("turn")? {
        chosen.push(Rows::Turn(zeno_api::LastTurn {}));
    }
    if let Some(text) = opts.string("find")? {
        if text.is_empty() {
            return Err(wrong(format!("{}: `find` must not be empty", opts.what)));
        }
        chosen.push(Rows::Find(text));
    }
    if chosen.len() > 1 {
        return Err(wrong(format!(
            "{}: give one of `rows`, `newest`, `from`, `turn` and `find`",
            opts.what
        )));
    }
    opts.done()?;
    Ok(zeno_api::ReadPane { pane, rows: chosen.pop() })
}

/// How many entries `zeno.msg.history` reads when the call does not say, and the most it may ask
/// for, which keeps turning them into tables well inside a handler's CPU budget.
const HISTORY_ENTRIES: u32 = 100;
const MOST_HISTORY_ENTRIES: u32 = 1000;

fn history_asked(group: String, opts: &Value) -> mlua::Result<HistoryAsked> {
    let mut opts = Opts::new("zeno.msg.history", opts)?;
    let limit = opts.count("limit")?.unwrap_or(HISTORY_ENTRIES);
    if limit > MOST_HISTORY_ENTRIES {
        return Err(wrong(format!(
            "{}: `limit` is at most {MOST_HISTORY_ENTRIES}, and is {limit}",
            opts.what
        )));
    }
    let mut after = opts.entry_number("after")?.unwrap_or(0);
    let through = match opts.entry_number("before")? {
        // A `through` of 0 is up to the newest, so a range that ends before the first entry is
        // written as one that begins past its end.
        Some(0 | 1) => {
            after = after.max(1);
            1
        }
        Some(before) => before - 1,
        None => 0,
    };
    opts.done()?;
    Ok(HistoryAsked { group, after, through, limit })
}

/// About how much memory `json` takes once it is Lua tables and strings.
fn lua_bytes(json: &Json) -> usize {
    const TABLE: usize = 64;
    // A table may have grown to twice what it holds.
    const ITEM: usize = 32;
    const FIELD: usize = 80;
    match json {
        Json::String(text) => text.len() + 32,
        Json::Array(items) => {
            TABLE + items.iter().map(|item| ITEM + lua_bytes(item)).sum::<usize>()
        }
        Json::Object(fields) => {
            TABLE + fields.values().map(|value| FIELD + lua_bytes(value)).sum::<usize>()
        }
        _ => 0,
    }
}

fn pane_read_table(lua: &Lua, read: &PaneRead) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    match read {
        PaneRead::Text(text) => {
            table.set("text", text.text.as_str())?;
            table.set("first_row", text.first_row)?;
            table.set("rows", text.rows)?;
            table.set("oldest_row", text.oldest_row)?;
            table.set("end_row", text.end_row)?;
            table.set("turn_row", text.turn_row)?;
            table.set("turn_moved", text.turn_moved)?;
        }
        PaneRead::Matches(matches) => {
            table.set("rows", lua.create_sequence_from(matches.rows.iter().copied())?)?;
            table.set("alternate", matches.alternate)?;
        }
    }
    Ok(table)
}

fn send_intent(pane: String, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    Ok(Intent::Send {
        pane,
        text: opts.string("text")?.unwrap_or_default(),
        keys: opts.strings("keys")?,
        enter: opts.flag("enter")?,
        append: opts.flag("append")?,
        confirm: opts.flag("confirm")?,
        force: opts.flag("force")?,
        guards: opts.guards(now_ms)?,
    })
}

/// The arguments a method is given by name.
fn method_args(what: &str, given: Option<Json>) -> mlua::Result<JsonMap> {
    if let Some(given) = &given {
        crate::declaration::check_message(&format!("{what}: what the method is given"), given)
            .map_err(wrong)?;
    }
    match given {
        None | Some(Json::Null) => Ok(JsonMap::new()),
        Some(Json::Object(args)) => Ok(args),
        Some(_) => {
            Err(wrong(format!("{what}: the arguments are a table with their names as keys")))
        }
    }
}

fn call_intent(pane: String, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let args = opts.take("args");
    let args = method_args(&opts.what, args)?;
    Ok(Intent::Call {
        pane,
        method: opts.required("method")?,
        args,
        caller: None,
        through: Vec::new(),
        guards: opts.guards(now_ms)?,
    })
}

fn reopen(pane: String, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    Ok(Intent::Reopen {
        pane,
        machine: opts.string("machine")?,
        focus: opts.flag("focus")?,
        guards: opts.guards(now_ms)?,
    })
}

fn adopt(helper: Option<String>, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let old = opts.string("helpers_of")?;
    let parent = opts.string("parent")?;
    let whom = old.map(Adoptees::HelpersOf).or(helper.map(Adoptees::Pane));
    let (Some(whom), Some(parent)) = (whom, parent) else {
        return Err(wrong(format!("{}: a helper and its new parent are needed", opts.what)));
    };
    Ok(Intent::Adopt { whom, parent, guards: opts.guards(now_ms)? })
}
fn intent_from(
    name: &str,
    pane: Option<String>,
    opts: &mut Opts,
    now_ms: u64,
) -> mlua::Result<Intent> {
    let needs_pane = |pane: Option<String>| {
        pane.ok_or_else(|| wrong(format!("{}: there is no pane to act on", opts.what)))
    };
    let intent = match name {
        "compact" => Intent::Compact {
            pane: needs_pane(pane)?,
            focus: opts.string("focus")?,
            then: opts.string("then_prompt")?,
            guards: opts.guards(now_ms)?,
        },
        "clear" => Intent::Clear {
            pane: needs_pane(pane)?,
            then: opts.string("then_prompt")?,
            guards: opts.guards(now_ms)?,
        },
        "type" => type_intent(needs_pane(pane)?, opts, now_ms)?,
        "send" => send_intent(needs_pane(pane)?, opts, now_ms)?,
        "call" => call_intent(needs_pane(pane)?, opts, now_ms)?,
        "close" => Intent::Close {
            pane: needs_pane(pane)?,
            with_parent: opts.flag("with_parent")?,
            after_turn: opts.flag("after_turn")?,
            by_own: None,
            guards: opts.guards(now_ms)?,
        },
        "post" => post_intent(pane, opts, now_ms)?,
        "ring" => Intent::Ring {
            member: opts.required("member")?,
            group: opts.required("group")?,
            guards: opts.guards(now_ms)?,
        },
        name if name.starts_with("msg.") => msg_intent(name, opts, now_ms)?,
        name if name.starts_with("forward.") => {
            Intent::Forward { change: forward_change(name, opts)?, guards: opts.guards(now_ms)? }
        }
        "rename" => Intent::Rename {
            pane: needs_pane(pane)?,
            name: opts.string("name")?,
            guards: opts.guards(now_ms)?,
        },
        "color" => Intent::Color {
            pane: needs_pane(pane)?,
            color: opts.string("color")?,
            guards: opts.guards(now_ms)?,
        },
        "restart_type" => Intent::RestartType {
            pane: needs_pane(pane)?,
            start_over: opts.said("start_over")?.unwrap_or_default(),
            guards: opts.guards(now_ms)?,
        },
        "quiet" => Intent::Quiet {
            pane: needs_pane(pane)?,
            quiet: opts
                .said("quiet")?
                .ok_or_else(|| wrong(format!("{}: say true or false after the pane", opts.what)))?,
            guards: opts.guards(now_ms)?,
        },
        "mark_seen" | "mark_unread" => Intent::Seen {
            pane: needs_pane(pane)?,
            seen: name == "mark_seen",
            guards: opts.guards(now_ms)?,
        },
        "hide" | "show" => Intent::Hidden {
            pane: needs_pane(pane)?,
            hidden: name == "hide",
            guards: opts.guards(now_ms)?,
        },
        "restart" => Intent::Restart {
            pane: needs_pane(pane)?,
            env: opts.strings_by_name("env")?,
            guards: opts.guards(now_ms)?,
        },
        "new" => new_pane(None, opts, now_ms)?,
        "open_pane" => new_pane(pane, opts, now_ms)?,
        "reopen" => reopen(needs_pane(pane)?, opts, now_ms)?,
        "adopt" => adopt(pane, opts, now_ms)?,
        "canvas_open" => canvas_open(opts, now_ms)?,
        "canvas_write" => Intent::CanvasWrite {
            pane: needs_pane(pane)?,
            document: opts.canvas_document()?,
            guards: opts.guards(now_ms)?,
        },
        name if name.starts_with("tab.")
            || name.starts_with("pane.")
            || name.starts_with("window.")
            || name == "workspace.batch" =>
        {
            Intent::Workspace {
                change: workspace_change(name, pane, opts)?,
                guards: opts.guards(now_ms)?,
            }
        }
        other => return Err(wrong(format!("`{other}` is not an intent"))),
    };
    check_intent_guards(name, &intent, &opts.what)?;
    Ok(intent)
}

fn type_intent(pane: String, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let turn_by = match opts.string("turn_by")?.as_deref() {
        None | Some("message") => TurnBy::Message,
        Some("chore") => TurnBy::Chore,
        Some(other) => {
            return Err(wrong(format!(
                "{}: `turn_by` must be \"message\" or \"chore\", and is \"{other}\"",
                opts.what
            )));
        }
    };
    Ok(Intent::Type { pane, text: opts.required("text")?, turn_by, guards: opts.guards(now_ms)? })
}

fn msg_intent(name: &str, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    use crate::workspace::Change;
    let conversation = match name {
        "msg.open" => Some(Change::MsgOpen {
            group: opts.required("group")?,
            hidden: opts.flag("hidden")?,
            placement: new_placement(opts)?,
        }),
        "msg.close" => {
            Some(Change::MsgClose { group: opts.string("group")?, pane: opts.string("pane")? })
        }
        _ => None,
    };
    if let Some(change) = conversation {
        return Ok(Intent::Workspace { change, guards: opts.guards(now_ms)? });
    }
    Ok(Intent::Group {
        group: opts.required("group")?,
        change: group_change(name, opts)?,
        program: None,
        guards: opts.guards(now_ms)?,
    })
}

fn forward_change(name: &str, opts: &mut Opts) -> mlua::Result<ForwardChange> {
    Ok(match name {
        "forward.add" => ForwardChange::Add {
            machine: opts.required("machine")?,
            reverse: opts.flag("reverse")?,
            listen: opts.forward_end("listen")?,
            to: opts.forward_end("to")?,
        },
        "forward.remove" => ForwardChange::Remove { id: opts.required("id")? },
        "forward.open" => {
            let port = opts.count("port")?.map(|port| {
                u16::try_from(port)
                    .map_err(|_| wrong(format!("{}: `port` is at most 65535", opts.what)))
            });
            ForwardChange::Open { pane: opts.required("pane")?, port: port.transpose()? }
        }
        other => return Err(wrong(format!("`{other}` is not an intent"))),
    })
}

fn group_change(name: &str, opts: &mut Opts) -> mlua::Result<GroupChange> {
    let what = opts.what.clone();
    let policy = |opts: &mut Opts| match opts.take("policy") {
        None => Ok(PolicyFields::default()),
        Some(policy) => crate::group_defaults::fields(policy)
            .map_err(|error| wrong(format!("{what}: `policy`: {error}"))),
    };
    let members = |opts: &mut Opts| {
        let members = opts.strings("members")?;
        if members.is_empty() {
            return Err(wrong(format!("{what}: name at least one member")));
        }
        Ok(members)
    };
    Ok(match name {
        "msg.group_new" => GroupChange::New { members: members(opts)?, policy: policy(opts)? },
        "msg.group_set" => {
            let policy = policy(opts)?;
            if policy.paused.is_some() {
                return Err(wrong(format!(
                    "{what}: `zeno.msg.pause` and `zeno.msg.resume` change whether a group is \
                     paused, and `policy` does not"
                )));
            }
            if policy == PolicyFields::default() {
                return Err(wrong(format!("{what}: `policy` gives no field to change")));
            }
            GroupChange::Set { policy }
        }
        "msg.group_add" => GroupChange::Add { members: members(opts)? },
        "msg.group_remove" => GroupChange::Remove { members: members(opts)? },
        "msg.group_delete" => GroupChange::Delete,
        "msg.pause" => GroupChange::Pause,
        "msg.resume" => GroupChange::Resume,
        other => return Err(wrong(format!("`{other}` is not an intent"))),
    })
}

fn check_intent_guards(name: &str, intent: &Intent, what: &str) -> mlua::Result<()> {
    let guards = intent.guards();
    if let Err(guard) = admits(intent.verb(), &guards.expect, &guards.unless) {
        return Err(wrong(format!("{what}: it takes no `{guard}` guard")));
    }
    // A guard on a pane's fields, or on what the pane has queued or holds, needs a pane to be
    // checked against, and a post or a notice may be about none.
    let about_pane = !guards.expect.pane_words().is_empty()
        || guards.unless.iter().any(|unless| *unless != Unless::OutOfReach);
    // The workstation finds the pane a workspace change or a placed pane starts from.
    let finds_its_own =
        matches!(intent, Intent::Workspace { .. } | Intent::New { placement: Some(_), .. });
    if about_pane && intent.pane().is_none() && !finds_its_own {
        let how = match name {
            "post" => "`about`, or `to` to be one pane",
            _ => "a pane",
        };
        return Err(wrong(format!(
            "{what}: a guard on a pane needs {how}, the pane the guard is about"
        )));
    }
    Ok(())
}

fn workspace_change(
    name: &str,
    target: Option<String>,
    opts: &mut Opts,
) -> mlua::Result<crate::workspace::Change> {
    use crate::workspace::Change;
    let what = opts.what.clone();
    let target = || {
        target
            .filter(|id| !id.is_empty())
            .ok_or_else(|| wrong(format!("{what}: a target ID is required")))
    };
    Ok(match name {
        "window.new" => {
            Change::WindowNew { tab: opts.string("tab")?, machine: opts.string("machine")? }
        }
        "window.close" => Change::WindowClose { window: target()? },
        "window.forget" => Change::WindowForget { window: target()? },
        "window.focus" => Change::WindowFocus { window: target()? },
        "window.set_frame" => Change::WindowSetFrame {
            window: target()?,
            frame: serde_json::from_value(opts.take("frame").unwrap_or(Json::Null))
                .map_err(|error| wrong(format!("{what}: invalid frame ({error})")))?,
            display: opts.string("display")?,
        },
        "window.set_sidebar" => Change::WindowSetSidebar {
            window: target()?,
            shown: opts
                .said("shown")?
                .ok_or_else(|| wrong(format!("{what}: say true or false after the window")))?,
            width_points: sidebar_width(opts)?,
        },
        "workspace.batch" => workspace_batch(opts)?,
        "tab.new" => Change::TabNew {
            window: opts.string("window")?,
            machine: opts.string("machine")?,
            run: opts.string("run")?,
            directory: opts.string("directory")?,
            name: opts.string("name")?,
            focus: opts.flag("focus")?,
            pane: opts.string("pane")?,
        },
        "tab.focus" => Change::TabFocus { tab: target()? },
        "tab.reorder" => {
            let tab = target()?;
            let fields = match opts.take("placement") {
                None => JsonMap::new(),
                Some(Json::Object(fields)) => fields,
                _ => return Err(wrong("zeno.tab.reorder: placement must be a table")),
            };
            let mut placement =
                Opts { what: "zeno.tab.reorder placement".to_string(), fields, body: None };
            let index = match placement.take("index") {
                None => None,
                Some(index) => Some(
                    index
                        .as_u64()
                        .and_then(|index| u32::try_from(index).ok())
                        .filter(|&index| index != 0)
                        .ok_or_else(|| {
                            wrong("zeno.tab.reorder: index must be a positive integer")
                        })?,
                ),
            };
            let change = Change::TabReorder {
                tab,
                window: placement.string("window")?,
                before: placement.string("before")?,
                after: placement.string("after")?,
                index,
            };
            placement.done()?;
            change
        }
        "tab.rename" => Change::TabRename { tab: target()?, name: opts.string("name")? },
        "tab.color" => Change::TabColor { tab: target()?, color: opts.string("color")? },
        "tab.close" => Change::TabClose { tab: target()? },
        "tab.hide" => Change::TabHide { tab: target()? },
        "tab.zoom" => Change::TabZoom { tab: target()?, panes: opts.strings("panes")? },
        "tab.unzoom" => Change::TabUnzoom { tab: target()? },
        "pane.focus" => Change::PaneFocus { pane: target()? },
        "pane.move" => Change::PaneMove {
            pane: target()?,
            tab: opts.string("tab")?,
            window: opts.string("window")?,
            split: opts.string("split")?,
            floating: opts.said("floating")?,
            scope: opts.string("scope")?,
            rect: optional_rect(opts)?,
            minimized: opts.said("minimized")?,
            onto: opts.string("onto")?,
            new_tab: opts.flag("new_tab")?,
            name: opts.string("name")?,
        },
        "pane.resize" => pane_resize(target()?, opts)?,
        "pane.set_rect" => Change::PaneSetRect {
            pane: target()?,
            rect: serde_json::from_value(opts.take("rect").unwrap_or(Json::Null))
                .map_err(|error| wrong(format!("{what}: invalid rect ({error})")))?,
        },
        "pane.set_font_size" => Change::PaneSetFontSize { pane: target()?, size: font_size(opts)? },
        other => return Err(wrong(format!("`{other}` is not an intent"))),
    })
}

/// `zeno.pane.resize`: a `direction` with an optional `by`, or `equalize`, which is a scope or
/// `true` for the whole tab.
fn pane_resize(pane: String, opts: &mut Opts) -> mlua::Result<crate::workspace::Change> {
    let what = opts.what.clone();
    let direction = opts.string("direction")?;
    if let Some(word) = &direction
        && Side::parse(word).is_none()
    {
        return Err(wrong(format!(
            "{what}: `direction` must be \"left\", \"right\", \"up\" or \"down\", and is \
             \"{word}\""
        )));
    }
    let by_fraction = match opts.take("by") {
        None => None,
        Some(by) => Some(by.as_f64().filter(|by| *by > 0.0 && *by < 1.0).ok_or_else(|| {
            wrong(format!("{what}: `by` must be a number between 0 and 1, and is {by}"))
        })?),
    };
    let equalize = match opts.take("equalize") {
        None | Some(Json::Null | Json::Bool(false)) => None,
        Some(Json::Bool(true)) => Some("tab".to_string()),
        Some(Json::String(scope)) if matches!(scope.as_str(), "tab" | "row" | "column") => {
            Some(scope)
        }
        Some(other) => {
            return Err(wrong(format!(
                "{what}: `equalize` must be true, \"tab\", \"row\" or \"column\", and is {other}"
            )));
        }
    };
    match (&direction, &equalize) {
        (Some(_), Some(_)) => {
            return Err(wrong(format!("{what}: give `direction` or `equalize`, not both")));
        }
        (None, None) => {
            return Err(wrong(format!("{what}: `direction` or `equalize` is required")));
        }
        (None, Some(_)) if by_fraction.is_some() => {
            return Err(wrong(format!(
                "{what}: `by` says how far `direction` moves a divider, and `equalize` takes none"
            )));
        }
        _ => {}
    }
    Ok(crate::workspace::Change::PaneResize { pane, direction, by_fraction, equalize })
}

fn font_size(opts: &mut Opts) -> mlua::Result<crate::workspace::FontSize> {
    use crate::workspace::FontSize;
    use zeno_core::composition::{FontSizeChange, FontSizes};
    let size = opts.take("size").unwrap_or(Json::Null);
    match &size {
        Json::String(step) if FontSizeChange::parse(step).is_some() => {
            return Ok(FontSize::Step(step.clone()));
        }
        _ => {}
    }
    let offset = size
        .as_i64()
        .map(|offset| offset.clamp(i64::from(-FontSizes::LIMIT), i64::from(FontSizes::LIMIT)));
    offset.and_then(|offset| i32::try_from(offset).ok()).map(FontSize::OffsetPoints).ok_or_else(
        || {
            wrong(format!(
                "{}: the size is a whole number of points from the configured size, or {}, and is \
                 {size}",
                opts.what,
                FontSizeChange::READABLE.join(", ")
            ))
        },
    )
}
fn sidebar_width(opts: &mut Opts) -> mlua::Result<Option<f64>> {
    let Some(width) = opts.take("width_points") else { return Ok(None) };
    width.as_f64().filter(|width| width.is_finite() && *width > 0.0).map(Some).ok_or_else(|| {
        wrong(format!("{}: `width_points` must be a positive number, and is {width}", opts.what))
    })
}

/// The most changes one `zeno.workspace.batch` carries.
pub(crate) const BATCH_CHANGES: usize = 64;

/// What a batch may hold: the changes to what windows show and where. Making and closing
/// windows and tabs stay single calls, since each makes or ends something a later change would
/// have to name before it exists.
const BATCHABLE: &[&str] = &[
    "window.focus",
    "window.set_frame",
    "window.set_sidebar",
    "tab.focus",
    "tab.reorder",
    "tab.rename",
    "tab.color",
    "tab.hide",
    "tab.zoom",
    "tab.unzoom",
    "pane.focus",
    "pane.move",
    "pane.resize",
    "pane.set_rect",
    "pane.set_font_size",
];

fn workspace_batch(opts: &mut Opts) -> mlua::Result<crate::workspace::Change> {
    let what = opts.what.clone();
    let entries = match opts.take("changes") {
        Some(Json::Array(entries)) => entries,
        Some(Json::Object(empty)) if empty.is_empty() => Vec::new(),
        _ => return Err(wrong(format!("{what}: expected a list of changes"))),
    };
    if entries.is_empty() {
        return Err(wrong(format!("{what}: a batch needs at least one change")));
    }
    if entries.len() > BATCH_CHANGES {
        return Err(wrong(format!(
            "{what}: a batch holds at most {BATCH_CHANGES} changes, and this one has {}",
            entries.len()
        )));
    }
    let changes = entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let number = index + 1;
            let Json::Object(mut fields) = entry else {
                return Err(wrong(format!("{what}: change {number} must be a table")));
            };
            let Some(Json::String(verb)) = fields.remove("verb") else {
                return Err(wrong(format!(
                    "{what}: change {number} must start with its verb, such as \"tab.zoom\""
                )));
            };
            if !BATCHABLE.contains(&verb.as_str()) {
                return Err(wrong(format!(
                    "{what}: change {number}: `{verb}` cannot be batched. A batch takes {}",
                    BATCHABLE.join(", ")
                )));
            }
            let target = match fields.remove("target") {
                Some(Json::String(target)) => Some(target),
                None | Some(Json::Null) => None,
                Some(other) => {
                    return Err(wrong(format!(
                        "{what}: change {number}: the target must be an ID, and is {other}"
                    )));
                }
            };
            let mut inner =
                Opts { what: format!("{what}: change {number} ({verb})"), fields, body: None };
            let change = workspace_change(&verb, target, &mut inner)?;
            inner.done()?;
            if matches!(change, crate::workspace::Change::PaneMove { new_tab: true, .. }) {
                return Err(wrong(format!(
                    "{what}: change {number}: a `pane.move` with `new_tab` makes a tab, so it \
                     stays a call of its own"
                )));
            }
            Ok(change)
        })
        .collect::<mlua::Result<Vec<_>>>()?;
    Ok(crate::workspace::Change::Batch { changes })
}

/// The words of a command as one line a POSIX shell reads back as those words: each in single
/// quotes, with a quote inside one written as `'\''`. A word of safe characters stays bare, so
/// the line reads as a person would type it.
pub(crate) fn shell_line(words: &[String]) -> String {
    let bare = |word: &str| {
        !word.is_empty()
            && word
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || "_-./:=@%+,".contains(letter))
    };
    let quoted = |word: &String| {
        if bare(word) { word.clone() } else { format!("'{}'", word.replace('\'', "'\\''")) }
    };
    words.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// The `post` verb: `to` is one pane, a name or a list of names. `about` is the pane it is
/// about, which the prelude found.
fn post_intent(about: Option<String>, opts: &mut Opts, now_ms: u64) -> mlua::Result<Intent> {
    let to = match opts.take("to") {
        Some(Json::String(one)) => vec![one],
        Some(many) => {
            opts.fields.insert("to".to_string(), many);
            opts.strings("to")?
        }
        None => Vec::new(),
    };
    let group = opts.string("group")?;
    let between = opts.strings("between")?;
    if opts.take("answering").is_some() {
        return Err(wrong(format!(
            "{}: a plugin's post takes no `answering`. It is posted as Zeno, whom nobody asks",
            opts.what
        )));
    }
    if group.is_some() && !between.is_empty() {
        return Err(wrong(format!("{}: `group` and `between` name two conversations", opts.what)));
    }
    if to.is_empty() && group.is_none() && between.is_empty() {
        return Err(wrong(format!("{}: `to`, `group` or `between` is required", opts.what)));
    }
    if between.len() == 1 {
        return Err(wrong(format!("{}: `between` names two participants or more", opts.what)));
    }
    let options = opts.strings("options")?;
    let recommended = opts.string("recommended")?;
    if let Some(recommended) = &recommended
        && !options.contains(recommended)
    {
        return Err(wrong(format!(
            "{}: `recommended` is one of `options`, and is '{recommended}'",
            opts.what
        )));
    }
    Ok(Intent::Post {
        about,
        to,
        group,
        between,
        body: opts.required("body")?,
        delivery: match opts.string("delivery")?.as_deref() {
            None => None,
            Some("now") => Some(Delivery::Now),
            Some("when_idle") => Some(Delivery::WhenIdle),
            Some(other) => {
                return Err(wrong(format!(
                    "{}: `delivery` is 'now' or 'when_idle', and is '{other}'",
                    opts.what
                )));
            }
        },
        options,
        recommended,
        no_reply: opts.flag("no_reply")?,
        raised: None,
        program: None,
        guards: opts.guards(now_ms)?,
    })
}

/// What `ui.overlay` returns for a refusal, which goes to the plugin's log too unless it passes
/// on its own: a card that is taking an answer, or a publisher that was just replaced.
fn overlay_refused(
    shared: &Shared,
    key: &str,
    refused: Rejection,
) -> (Option<u64>, String, Option<String>) {
    /// A plugin that makes up a key per overlay would otherwise grow the record without end.
    const KEYS_REMEMBERED: usize = 64;
    let reason = refused.code.name();
    if !matches!(refused.code, RejectionCode::Busy | RejectionCode::Stale) {
        let said = refused.to_string();
        let repeated = {
            let mut state = shared.state();
            if state.overlay_refusals.len() >= KEYS_REMEMBERED
                && !state.overlay_refusals.contains_key(key)
            {
                state.overlay_refusals.clear();
            }
            state.overlay_refusals.insert(key.to_string(), said.clone()) == Some(said)
        };
        if !repeated {
            shared.log(
                LogLevel::Warn,
                "plugin.overlay_refused",
                BTreeMap::from([
                    ("key".to_string(), key.to_string()),
                    ("reason".to_string(), reason.to_string()),
                    ("detail".to_string(), refused.reason.clone()),
                    (
                        "impact".to_string(),
                        "the overlay is not shown; an earlier one under this key stays".to_string(),
                    ),
                ]),
            );
        }
    }
    (None, reason.to_string(), Some(refused.reason))
}

fn decoration_from(opts: &mut Opts) -> mlua::Result<Decoration> {
    let word = opts.required("kind")?;
    let kind = DecorationKind::parse(&word).ok_or_else(|| {
        wrong(format!("{}: `kind` must be badge, subtitle or status, and is \"{word}\"", opts.what))
    })?;
    let text = opts.required("text")?;
    let tone = match opts.string("tone")? {
        Some(word) => Tone::parse(&word).ok_or_else(|| {
            wrong(format!(
                "{}: `tone` must be neutral, info, ok, warn or error, and is \"{word}\"",
                opts.what
            ))
        })?,
        None => Tone::Neutral,
    };
    let color = match opts.string("color")? {
        Some(word) => match zeno_core::color::parse_color(&word) {
            Ok(Some(color)) => Some(color),
            Ok(None) | Err(_) => {
                return Err(wrong(format!(
                    "{}: `color` must be red, green, yellow, blue, magenta, cyan or #rrggbb, and \
                     is \"{word}\"",
                    opts.what
                )));
            }
        },
        None => None,
    };
    let progress_percent = match opts.whole("progress_percent")? {
        Some(percent) if kind == DecorationKind::Status && percent <= 100 => {
            Some(u8::try_from(percent).unwrap_or(100))
        }
        Some(_) => {
            return Err(wrong(format!(
                "{}: `progress_percent` goes with a status and runs from 0 to 100",
                opts.what
            )));
        }
        None => None,
    };
    Ok(Decoration { kind, text, tone, color, progress_percent })
}

/// A function of the API. An error it raises, a wrong argument among them, is given the place
/// in the plugin's source that made the call, as an error raised in Lua has.
pub(crate) fn located<A, R, F>(lua: &Lua, function: F) -> mlua::Result<Function>
where
    A: mlua::FromLuaMulti,
    R: IntoLuaMulti,
    F: Fn(&Lua, A) -> mlua::Result<R> + Send + 'static,
{
    lua.create_function(move |lua, given: MultiValue| {
        let at = |message: String| match caller(lua).as_str() {
            "?" => mlua::Error::runtime(message),
            place => mlua::Error::runtime(format!("{place}: {message}")),
        };
        if let Some(gate) = lua.app_data_ref::<Arc<Gate>>() {
            gate.check().map_err(|refused| at(refused.to_string()))?;
        }
        let given = A::from_lua_multi(given, lua)
            .map_err(|error| at(format!("wrong argument: {}", crate::runtime::describe(&error))))?;
        function(lua, given).map_err(|error| match error {
            mlua::Error::RuntimeError(message) => at(message),
            other => other,
        })
    })
}

/// Makes the plugin's state: the sandbox, the instruction hook, and `zeno`.
pub(crate) fn new_state(shared: &Arc<Shared>) -> mlua::Result<Lua> {
    let lua = sandbox::new_state(shared.most_memory_bytes())?;
    lua.set_app_data(Arc::clone(&shared.gate));
    lua.globals().set("os", sandbox::os_table(&lua, &shared.env.clock)?)?;

    let hooked = Arc::clone(shared);
    lua.set_global_hook(
        HookTriggers::new().every_nth_instruction(HOOK_EVERY),
        move |lua, debug| {
            let now = hooked.env.clock.thread_cpu();
            let spent = {
                let mut state = hooked.state();
                state.counters.observe_memory(lua.used_memory());
                state.budget.charge(u64::from(HOOK_EVERY), now, || {
                    source_location(debug).or_else(|| caller_location(lua))
                })
            };
            if spent {
                return Err(mlua::Error::runtime(BUDGET_EXHAUSTED));
            }
            if hooked.is_interrupted() || hooked.gate.is_left_behind() {
                return Err(mlua::Error::runtime(TURNED_OFF));
            }
            Ok(VmState::Continue)
        },
    )?;
    // Lua's pattern matcher is C, where the hook above never fires; this one charges the same
    // budget a step per position it tries.
    let charged = Arc::clone(shared);
    let context = lua.weak();
    let charge: crate::pattern::Charge = Arc::new(move |steps| {
        let now = charged.env.clock.thread_cpu();
        let spent =
            charged.state().budget.charge(steps, now, || caller_location(&context.try_upgrade()?));
        if spent { Err(BUDGET_EXHAUSTED.to_string()) } else { Ok(()) }
    });
    crate::pattern::install(&lua, &charge, shared.most_memory_bytes())?;

    let raw = raw_table(&lua, shared)?;
    if let Some(pane) = shared.pane() {
        pane_run::register_view(&lua, &raw, pane)?;
        pane_source::register(&lua, &raw, shared, pane)?;
        refuse_in_a_pane(&lua, &raw)?;
    }
    if !matches!(shared.role, Role::Plugin) {
        pane_type::refuse_while_read(&lua, &raw, shared)?;
    }
    let prelude = lua.load(include_str!("prelude.lua")).set_name("=zeno").set_mode(ChunkMode::Text);
    let (pane_methods, live, given) = prelude.call::<(Table, Table, Table)>(&raw)?;
    if cfg!(test) {
        lua.set_named_registry_value("reference.pane_methods", pane_methods)?;
        lua.set_named_registry_value("reference.live", live)?;
    }
    if shared.pane().is_some() {
        let view = lua.load(include_str!("pane_view.lua")).set_name("=zeno");
        let parts = (raw, given.get::<Function>("readonly")?, given.get::<Function>("call")?);
        let (view, scratch) = view.set_mode(ChunkMode::Text).call::<(Table, Table)>(parts)?;
        lua.set_named_registry_value(VIEW, view)?;
        lua.set_named_registry_value(SCRATCH, scratch)?;
    }
    Ok(lua)
}

const VIEW: &str = "pane.view";
const SCRATCH: &str = "pane.scratch";

/// The `view` a pane's state gives its type's functions, and the table behind `view.scratch`.
pub(crate) fn view_of(lua: &Lua) -> mlua::Result<(Table, Table)> {
    Ok((lua.named_registry_value(VIEW)?, lua.named_registry_value(SCRATCH)?))
}

#[allow(clippy::too_many_lines)]
/// `true`, or nil and the reason it was not done.
/// Refuses an option `what` does not take, which it would otherwise ignore.
fn only_options(what: &str, opts: &GivenTable, takes: &[&str]) -> mlua::Result<()> {
    for pair in opts.pairs::<Value, Value>() {
        let (key, _) = pair?;
        let known = key.as_string().is_some_and(|key| takes.iter().any(|taken| *key == **taken));
        if !known {
            let key = key.to_string()?;
            return Err(wrong(format!("{what}: no option {key}; it takes {}", takes.join(", "))));
        }
    }
    Ok(())
}

fn done_or_reason(lua: &Lua, done: Result<(), zeno_verbs::Reason>) -> mlua::Result<(Value, Value)> {
    match done {
        Ok(()) => Ok((Value::Boolean(true), Value::Nil)),
        Err(reason) => Ok((Value::Nil, Value::String(lua.create_string(reason.as_str())?))),
    }
}

/// What the plugin's store holds under `key`.
fn stored(lua: &Lua, shared: &Shared, pane: Option<&str>, key: &str) -> mlua::Result<Value> {
    match shared.kept().get(pane, key) {
        Some(Json::Null) => Ok(Value::NULL),
        Some(value) => json_to_lua(lua, value),
        None => Ok(Value::Nil),
    }
}

/// Puts `value` in the plugin's store, or takes out what is there for nil. The caller holds the
/// store's writers off.
fn store(
    lua: &Lua,
    shared: &Shared,
    what: &str,
    pane: Option<&str>,
    key: &str,
    value: &Value,
) -> mlua::Result<MultiValue> {
    if value.is_nil() {
        shared.kept().delete(pane, key);
        return Ok(done(Value::Boolean(true)));
    }
    let value = json_arg(what, value)?;
    let others_bytes = shared.state().others_bytes;
    match shared.kept().set(pane, key, value, others_bytes) {
        Ok(()) => Ok(done(Value::Boolean(true))),
        Err(reason) => refused(lua, reason),
    }
}

/// A call of a verb whose arguments have been read.
struct CallOut {
    intent: Intent,
    call: operations::Call,
    now_ms: u64,
    /// The call as the plugin wrote it.
    what: String,
    operation: String,
}

impl CallOut {
    /// Hands over the call and answers the job that waits for its end, which it calls `name`.
    fn submit_awaited(self, shared: &Arc<Shared>, wait: u64, name: String) {
        let operation = self.operation.clone();
        let (left, repeat) = match self.submit(shared) {
            Ok(submitted) => submitted,
            Err(why) => return shared.answer_wait(wait, Box::new(move |_| Err(wrong(why)))),
        };
        let under_way = left.submission.filter(|_| left.ending.is_none());
        match (under_way, shared.pane()) {
            (Some(submission), Some(pane)) => {
                pane.waits().add_verb(AwaitedVerb { wait, operation, submission });
            }
            _ => shared.answer_wait(
                wait,
                Box::new(move |lua| {
                    let intent = intent_table(lua, &name, &left, repeat)?;
                    Ok(MultiValue::from_iter([Value::Table(intent)]))
                }),
            ),
        }
    }

    /// Hands the call to the daemon, and says how the work stands and whether it was asked for
    /// before.
    fn submit(self, this: &Shared) -> Result<(Operation, bool), String> {
        let CallOut { intent, call, now_ms, what, operation } = self;
        let unnamed = call.unnamed;
        // The runtime answers a repeat itself: only a name that is new, or whose last try
        // allows another now, reaches the daemon (section 5.4).
        let calling = {
            this.state().counters.intents_called += 1;
            this.kept().operations().calling(&operation, &call.work, now_ms)
        };
        let (left, repeat) = match calling {
            Calling::Reused => {
                this.state().counters.intents_refused += 1;
                let refused = crate::host::Called::refused(zeno_verbs::Reason::OperationReused);
                let mut apart = operations::Operations::default();
                (apart.called(&operation, call, &refused, now_ms), false)
            }
            Calling::Remembered => {
                let mut kept = this.kept();
                kept.operations_mut().repeated_by(&operation, call.watch);
                let Some(known) = kept.operations().get(&operation) else {
                    return Err(format!("{what}: the operation was forgotten mid-call"));
                };
                (known.clone(), true)
            }
            Calling::Submit => {
                let called = this.env.host().call(this.identity(), &operation, intent);
                let mut fields = BTreeMap::from([
                    ("intent".to_string(), call.work.verb.as_str().to_string()),
                    ("operation".to_string(), operation.clone()),
                ]);
                if let Some(pane) = &call.pane {
                    fields.insert("pane".to_string(), pane.clone());
                }
                if let Some(submission) = called.submission {
                    fields.insert("submission".to_string(), submission.to_string());
                }
                if let Some(ending) = &called.ending {
                    fields.insert("outcome".to_string(), ending.outcome.as_str().to_string());
                }
                this.log(LogLevel::Info, "plugin.intent", fields);
                this.state().counters.intents_refused += u64::from(called.submission.is_none());
                let mut kept = this.kept();
                (kept.operations_mut().called(&operation, call, &called, now_ms), false)
            }
        };
        // A remembered retry or an immediate refusal may have no ending event to arm it.
        if calling != Calling::Reused
            && !unnamed
            && let Some(at_ms) = left.retry_at_ms.filter(|at_ms| *at_ms > now_ms)
            && let Some(run) = &left.watch
            && let Some(watch) = this.state().watches.get_mut(run.watch)
        {
            watch.retry_at(run.pane.clone(), at_ms);
        }
        Ok((left, repeat))
    }
}

/// Has a job of a pane wait for what the person at the pane answers.
fn ask_in_pane(lua: &Lua, shared: &Arc<Shared>, what: &str, asks: Asks) -> mlua::Result<()> {
    let id = shared.begin_wait(lua, what)?;
    if !shared.state().suspending.as_ref().is_some_and(|job| job.may_ask) {
        return Err(wrong(format!(
            "{what}: only a key pressed in the pane, or a load or a task it began, can ask the \
             person"
        )));
    }
    let prompt =
        Prompt { id, plugin: shared.id().clone(), layer: shared.source.layer, asks: asks.clone() };
    shared.send(move |shared| {
        let this = Arc::clone(shared);
        let answered = Box::new(move |answer: PaneAnswer| {
            this.answer_wait(
                id,
                Box::new(move |lua| match answer {
                    PaneAnswer::Given(reply) => asks.accepts(Some(reply)).into_lua_multi(lua),
                    PaneAnswer::Nothing => asks.accepts(None).into_lua_multi(lua),
                    PaneAnswer::NoWindow => {
                        Err(wrong("no window can ask the person here".to_string()))
                    }
                }),
            );
        });
        if let Some(pane) = shared.pane() {
            let host = shared.env.host();
            host.ask_in_pane(&pane.pane, prompt, answered, &|| !shared.gate.is_left_behind());
            // The host takes back this pane's questions once its next code starts, which can be long.
            if shared.gate.is_left_behind() {
                host.withdraw_question(id);
            }
        }
    })?;
    Ok(())
}

/// Asks the host for something that the app or another machine may have to answer. A plugin's
/// state waits for it here. A pane's job goes on with the answer, and other handlers run meanwhile.
fn ask_host<T: Send + 'static>(
    lua: &Lua,
    shared: &Arc<Shared>,
    what: &str,
    ask: impl FnOnce(&dyn Host) -> T + Send + 'static,
    answer: impl FnOnce(&Lua, &Shared, T) -> mlua::Result<(Value, Value)> + Send + 'static,
) -> mlua::Result<(Value, Value)> {
    if shared.pane().is_none() {
        return answer(lua, shared, ask(shared.env.host()));
    }
    let wait = shared.begin_wait(lua, what)?;
    shared.send(move |shared| {
        let this = Arc::clone(shared);
        shared.env.host().beside(Box::new(move || {
            let answered = ask(this.env.host());
            let of = Arc::clone(&this);
            this.answer_wait(
                wait,
                Box::new(move |lua| {
                    let (value, reason) = answer(lua, &of, answered)?;
                    Ok(MultiValue::from_iter([value, reason]))
                }),
            );
        }));
    })?;
    Ok((Value::Boolean(true), Value::Nil))
}

/// Reads a pane's type, its fields or its lists. Any of a pane's functions may read what this daemon
/// holds, and only one that may wait reads the rest.
fn read_pane_type(
    lua: &Lua,
    shared: &Arc<Shared>,
    what: &str,
    asked: PaneTypeAsked,
) -> mlua::Result<(Value, Value)> {
    if shared.pane().is_some()
        && let Some(read) = shared.env.host().read_pane_type_at_once(&asked)
    {
        return read_json(lua, shared, read);
    }
    let ask = move |host: &dyn Host| host.read_pane_type(&asked);
    ask_host(lua, shared, what, ask, read_json)
}

/// What a call returns that a reason stopped.
fn stopped_by(lua: &Lua, reason: zeno_verbs::Reason) -> mlua::Result<(Value, Value)> {
    Ok((Value::Nil, Value::String(lua.create_string(reason.as_str())?)))
}

fn raw_table(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<Table> {
    let raw = lua.create_table()?;
    raw.set("api_version", PLUGIN_API.to_string())?;
    raw.set("readonly_source", readonly_source())?;
    let plugin = lua.create_table()?;
    plugin.set("name", shared.id().as_str())?;
    plugin.set("version", shared.source.manifest.version.as_str())?;
    plugin.set("source", shared.source.layer.as_str())?;
    raw.set("plugin", plugin)?;
    crate::plugin_io::register_exec(lua, &raw, shared)?;
    crate::plugin_io::register_fs(lua, &raw, shared)?;
    crate::plugin_json::register(lua, &raw)?;
    crate::plugin_process::register_spawn(lua, &raw, shared)?;
    crate::plugin_process::register_proc(lua, &raw, shared)?;
    crate::workspace::register(lua, &raw, shared)?;

    let this = Arc::clone(shared);
    raw.set(
        "spent",
        lua.create_function(move |_, ()| {
            Ok(this.state().budget.overrun.as_ref().map(|_| BUDGET_EXHAUSTED))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "out_of_memory",
        lua.create_function(move |_, ()| {
            this.state().out_of_memory = true;
            Ok(())
        })?,
    )?;

    raw.set("message", lua.create_function(error_text)?)?;

    raw.set("thread", lua.create_function(|lua, function: Function| lua.create_thread(function))?)?;

    let this = Arc::clone(shared);
    raw.set(
        "prompt",
        lua.create_function(move |lua, (kind, opts): (String, Value)| {
            let asking = Asking::from_name(&kind)
                .ok_or_else(|| wrong(format!("ui: `{kind}` is not a question")))?;
            let what = asking.call();
            let opts = lua_to_json(&opts)
                .map_err(|error| wrong(format!("{what}: the table holds {error}")))?;
            let asks = Asks::read(asking, &opts).map_err(wrong)?;
            if this.pane().is_some() {
                return ask_in_pane(lua, &this, what, asks);
            }
            let mut state = this.state();
            let Some(asking) = state.suspending.as_mut().filter(|handler| handler.may_ask) else {
                return Err(wrong(format!(
                    "{what}: only an action run from a window, by the person at it, can ask them"
                )));
            };
            if asking.thread != lua.current_thread().to_pointer().addr() {
                return Err(wrong(format!(
                    "{what}: call it from the action's handler, not from a coroutine"
                )));
            }
            if !asking.room {
                return Err(wrong(format!(
                    "{what}: {MOST_WAITING} of this plugin's handlers are already waiting on \
                     the person"
                )));
            }
            asking.asked = Some(asks);
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "print",
        lua.create_function(move |_, values: Variadic<Value>| {
            let text = values
                .iter()
                .map(|value| value.to_string().unwrap_or_else(|_| value.type_name().to_string()))
                .collect::<Vec<_>>()
                .join("\t");
            if !this.collect_print(&text) {
                this.log(
                    LogLevel::Info,
                    "plugin.print",
                    BTreeMap::from([("text".to_string(), text)]),
                );
            }
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set("list", located(lua, move |lua, of: Value| pane_source::list(lua, &this, &of))?)?;

    let this = Arc::clone(shared);
    let loaded = lua.create_table()?;
    raw.set(
        "require",
        lua.create_function(move |lua, name: String| {
            if name == "zeno.test" {
                return Err(wrong(
                    "require(\"zeno.test\") is the test library, and it is there only in a \
                     plugin's tests/*.lua under `zeno plugin test`",
                ));
            }
            match loaded.get::<Value>(name.as_str())? {
                Value::Nil => {}
                Value::Boolean(false) => {
                    return Err(wrong(format!("module `{name}` requires itself")));
                }
                already => return Ok(already),
            }
            if name == pane_ui::MODULE {
                let ui = pane_ui::module(lua, &this)?;
                loaded.raw_set(name.as_str(), &ui)?;
                return Ok(Value::Table(ui));
            }
            let (path, text) = this.source.module(&name).map_err(wrong)?;
            loaded.raw_set(name.as_str(), false)?;
            let module = lua
                .load(text)
                .set_name(format!("@{path}"))
                .set_mode(ChunkMode::Text)
                .call::<Value>(name.as_str());
            let module = match module {
                Ok(Value::Nil) => Value::Boolean(true),
                Ok(module) => module,
                Err(error) => {
                    loaded.raw_set(name.as_str(), Value::Nil)?;
                    return Err(error);
                }
            };
            loaded.raw_set(name.as_str(), &module)?;
            Ok(module)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "log",
        located(lua, move |_, (level, event, fields): (String, String, Value)| {
            let well_formed = !event.is_empty()
                && event.len() <= 64
                && event.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
            if !well_formed {
                return Err(wrong(format!(
                    "zeno.log: `{event}` is not an event name: lowercase letters, digits, `_` and `.`"
                )));
            }
            let fields = match json_arg("zeno.log", &fields)? {
                Json::Object(fields) => fields,
                Json::Null => JsonMap::new(),
                _ => return Err(wrong("zeno.log: the fields must be a table of named values")),
            };
            if let Some(taken) = fields.keys().find(|key| {
                RECORD_KEYS.contains(&key.as_str()) || ["plugin", "source"].contains(&key.as_str())
            }) {
                return Err(wrong(format!(
                    "zeno.log: every record already has `{taken}`. Name the field for what it holds"
                )));
            }
            let fields = fields
                .into_iter()
                .map(|(key, value)| match value {
                    Json::String(text) => (key, text),
                    other => (key, other.to_string()),
                })
                .collect();
            let level = LogLevel::parse(&level).unwrap_or(LogLevel::Info);
            this.log(level, &format!("plugin.{}.{event}", this.id()), fields);
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "on",
        located(lua, move |lua, (kind, second, third): (Value, Value, Value)| {
            registering(&this, "zeno.on")?;
            let (opts, func) = match (&second, &third) {
                (Value::Function(_), Value::Nil) => (Value::Nil, second),
                _ => (second, third),
            };
            let func = function_arg("zeno.on", func)?;
            let (pattern, kind) = match json_arg("zeno.on", &kind)? {
                Json::String(kind) => (listener_pattern("zeno.on", &kind)?, kind),
                Json::Array(kinds) if !kinds.is_empty() => {
                    let kinds: Vec<_> = kinds
                        .iter()
                        .map(|kind| {
                            kind.as_str()
                                .ok_or_else(|| wrong("zeno.on: each kind must be a string"))
                        })
                        .collect::<Result<_, _>>()?;
                    let patterns = kinds
                        .iter()
                        .map(|kind| listener_pattern("zeno.on", kind))
                        .collect::<Result<_, _>>()?;
                    (Pattern::Any(patterns), kinds.join(", "))
                }
                _ => return Err(wrong("zeno.on: expected a kind or a nonempty list of kinds")),
            };
            let mut opts = Opts::new("zeno.on", &opts)?;
            let scope_all = match opts.string("scope")?.as_deref() {
                None | Some("local") => false,
                Some("all") => true,
                Some(other) => {
                    return Err(wrong(format!(
                        "zeno.on: `scope` must be \"local\" or \"all\", and is \"{other}\""
                    )));
                }
            };
            let listener = Listener {
                pattern,
                scope_all,
                pane: opts.string("pane")?,
                harness: opts.string("harness")?,
                group: opts.string("group")?,
                label: opts.string("name")?.unwrap_or_else(|| format!("on(\"{kind}\")")),
                at: caller(lua),
                func,
                breaker: Breaker::default(),
            };
            opts.done()?;
            let mut state = this.state();
            if state.listeners.len() + state.watches.len() >= this.env.limits().listeners {
                return Err(wrong(format!(
                    "zeno.on: a plugin may register {} listeners and watches together",
                    this.env.limits().listeners
                )));
            }
            state.listeners.push(listener);
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "watch",
        located(lua, move |lua, (kinds, with_panes, filter, func): (Value, bool, Value, Value)| {
            let what = if with_panes { "zeno.watch_panes" } else { "zeno.watch" };
            registering(&this, what)?;
            let kinds = match json_arg(what, &kinds)? {
                Json::String(kind) => vec![kind],
                Json::Array(kinds) => kinds
                    .into_iter()
                    .map(|kind| match kind {
                        Json::String(kind) => Ok(kind),
                        other => Err(wrong(format!("{what}: a kind is a string, and one is {other}"))),
                    })
                    .collect::<mlua::Result<_>>()?,
                Json::Object(none) if none.is_empty() => Vec::new(),
                other => {
                    return Err(wrong(format!(
                        "{what}: expected a kind of event or a list of them, and was given {other}"
                    )));
                }
            };
            let patterns = kinds
                .iter()
                .map(|kind| listener_pattern(what, kind))
                .collect::<mlua::Result<Vec<_>>>()?;
            let filter = if with_panes {
                Some(PaneFilter::parse_without_window(what, &json_arg(what, &filter)?).map_err(wrong)?)
            } else {
                None
            };
            let func = function_arg(what, func)?;
            let at = caller(lua);
            let label = format!("{}({})", what.trim_start_matches("zeno."), kinds.join(", "));
            let mut state = this.state();
            if state.listeners.len() + state.watches.len() >= this.env.limits().listeners {
                return Err(wrong(format!(
                    "{what}: a plugin may register {} listeners and watches together",
                    this.env.limits().listeners
                )));
            }
            state.watches.push(Watch::new(patterns, filter, label, at, func));
            Ok(state.watches.len() - 1)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "watch_run",
        located(lua, move |_, (index, pane): (usize, Option<String>)| {
            let mut state = this.state();
            let Some(watch) = state.watches.get_mut(index) else {
                return Err(wrong("watch:run: this is not a watch"));
            };
            match (watch.has_panes(), &pane) {
                (true, None) => {
                    return Err(wrong("watch:run: name the pane to run the watch for"));
                }
                (false, Some(_)) => {
                    return Err(wrong("watch:run: a `zeno.watch` watch runs for no pane"));
                }
                _ => {}
            }
            watch.mark(pane);
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "again",
        located(lua, move |_, opts: Value| {
            let what = "zeno.again";
            let Some(run) = this.state().running_watch.clone() else {
                return Err(wrong(
                    "zeno.again is called inside a watch, and asks for one more run of it",
                ));
            };
            let mut opts = Opts::new(what, &opts)?;
            let at_ms = match (opts.duration("after")?, opts.whole("at_ms")?) {
                (Some(_), Some(_)) => {
                    return Err(wrong(
                        "zeno.again: give `after`, a duration, or `at_ms`, a time, and not both",
                    ));
                }
                (Some(after), None) => Some(
                    this.env
                        .clock
                        .now_ms()
                        .saturating_add(u64::try_from(after.as_millis()).unwrap_or(u64::MAX)),
                ),
                (None, at_ms) => at_ms,
            };
            let pane = opts.string("pane")?;
            let filter = match opts.take("panes") {
                Some(filter) => {
                    Some(PaneFilter::parse_without_window(what, &filter).map_err(wrong)?)
                }
                None => None,
            };
            opts.done()?;
            if at_ms.is_none() && pane.is_none() && filter.is_none() {
                return Err(wrong("zeno.again: say when: `at_ms` or `after`, `pane`, or `panes`"));
            }
            let world = (pane.is_some() || filter.is_some()).then(|| this.world());
            let pane = match (pane, &world) {
                (Some(pane), Some(world)) => {
                    // A pane that is gone is still heard of when it reopens.
                    Some(world.pane(&pane).map_or(pane, |open| open.record.pane.clone()))
                }
                _ => None,
            };
            let mut state = this.state();
            let Some(watch) = state.watches.get_mut(run.watch) else { return Ok(()) };
            if let Some(at_ms) = at_ms {
                watch.again_at(&run.pane, at_ms);
            }
            if let Some(pane) = pane {
                watch.again_pane(&run.pane, pane).map_err(wrong)?;
            }
            if let (Some(filter), Some(world)) = (filter, &world) {
                watch.again_filter(&run.pane, filter, world).map_err(wrong)?;
            }
            Ok(())
        })?,
    )?;

    for repeating in [true, false] {
        let this = Arc::clone(shared);
        let name = if repeating { "every" } else { "after" };
        raw.set(
            name,
            located(lua, move |lua, (length, func): (Value, Value)| {
                let what = format!("zeno.{name}");
                this.check_may_start(&what)?;
                if repeating && this.pane().is_none() {
                    registering(&this, &what)?;
                }
                let length = duration_arg(&what, &length)?;
                if repeating && length.is_zero() {
                    return Err(wrong("zeno.every: a repeating timer needs a length above zero"));
                }
                let func = function_arg(&what, func)?;
                let at = caller(lua);
                let now = this.env.clock.monotonic();
                let mut state = this.state();
                if state.tickers.len() >= this.env.limits().timers {
                    return Err(wrong(format!(
                        "{what}: a plugin may hold {} timers at once",
                        this.env.limits().timers
                    )));
                }
                state.next_ticker += 1;
                let id = state.next_ticker;
                state.tickers.push(Ticker {
                    id,
                    due: now + length,
                    every: repeating.then_some(length),
                    label: format!("{name}(\"{}\")", humanize(length)),
                    at,
                    func,
                });
                Ok(id)
            })?,
        )?;
    }

    let this = Arc::clone(shared);
    raw.set(
        "at",
        located(lua, move |lua, (at_ms, func): (Value, Value)| {
            this.check_may_start("zeno.at")?;
            let at_ms = match at_ms {
                Value::Integer(at_ms) => u64::try_from(at_ms).ok(),
                // A time worked out in Lua may be a float that holds a whole number.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                Value::Number(at_ms) if at_ms >= 0.0 && at_ms.fract() == 0.0 => Some(at_ms as u64),
                _ => None,
            };
            let Some(at_ms) = at_ms else {
                return Err(wrong(
                    "zeno.at: expected a time in milliseconds, as `zeno.now_ms()` gives",
                ));
            };
            let func = function_arg("zeno.at", func)?;
            let at = caller(lua);
            let wait = Duration::from_millis(at_ms.saturating_sub(this.env.clock.now_ms()));
            let now = this.env.clock.monotonic();
            let mut state = this.state();
            if state.tickers.len() >= this.env.limits().timers {
                return Err(wrong(format!(
                    "zeno.at: a plugin may hold {} timers at once",
                    this.env.limits().timers
                )));
            }
            state.next_ticker += 1;
            let id = state.next_ticker;
            state.tickers.push(Ticker {
                id,
                due: now + wait,
                every: None,
                label: format!("at({at_ms})"),
                at,
                func,
            });
            Ok(id)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "cancel",
        located(lua, move |_, id: u64| {
            this.state().tickers.retain(|ticker| ticker.id != id);
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "action",
        located(lua, move |lua, (name, spec, func): (String, Value, Function)| {
            registering(&this, "zeno.action")?;
            let spec = json_arg("zeno.action", &spec)?;
            let spec = ActionSpec::parse(this.id(), &name, &spec).map_err(wrong)?;
            let mut state = this.state();
            if state.actions.iter().any(|action| action.spec.name == name) {
                return Err(wrong(format!("zeno.action: `{name}` is registered twice")));
            }
            if state.actions.len() >= this.env.limits().actions {
                return Err(wrong(format!(
                    "zeno.action: a plugin may register {} actions",
                    this.env.limits().actions
                )));
            }
            state.actions.push(Action { spec, at: caller(lua), func, breaker: Breaker::default() });
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "put_overlay",
        located(lua, move |_, (key, value): (String, Value)| {
            overlay_handler(&this)?;
            let spec = json_arg("ui.overlay", &value)?;
            let draft = match serde_json::from_value(spec) {
                Ok(draft) => draft,
                Err(error) => {
                    let refused = Rejection::new(RejectionCode::Invalid, error.to_string());
                    return Ok(overlay_refused(&this, &key, refused));
                }
            };
            let by_person = {
                let state = this.state();
                state.hearing == Hearing::Person
                    || state
                        .suspending
                        .as_ref()
                        .is_some_and(|handler| handler.may_ask && handler.caller.is_gesture())
            };
            Ok(
                match this.env.host().put_overlay(
                    &this.overlay_owner,
                    this.workstation,
                    &key,
                    draft,
                    by_person,
                ) {
                    Ok((generation, handle)) => {
                        this.state().overlay_refusals.remove(&key);
                        (Some(generation), handle, None)
                    }
                    Err(error) => overlay_refused(&this, &key, error),
                },
            )
        })?,
    )?;
    let this = Arc::clone(shared);
    raw.set(
        "remove_overlay",
        located(lua, move |_, key: String| {
            overlay_handler(&this)?;
            let submission = this.state().overlay_submission.take_if(|pending| pending.key == key);
            let host = this.env.host();
            if let Some(submission) = submission {
                // Reaching this call proves delivery, and removing the card ends its generation.
                host.acknowledge_overlay(
                    &this.overlay_owner,
                    submission.generation,
                    &submission.id,
                    None,
                );
            }
            host.remove_overlay(&this.overlay_owner, &key);
            Ok(true)
        })?,
    )?;
    let this = Arc::clone(shared);
    raw.set(
        "respond_overlay",
        located(lua, move |_, (handle, generation, button): (String, u64, String)| {
            overlay_handler(&this)?;
            Ok(
                match this.env.host().respond_overlay(
                    this.workstation,
                    &handle,
                    generation,
                    &button,
                ) {
                    Ok(()) => (Some(true), None, None),
                    Err(error) => (None, Some(error.code.name()), Some(error.reason)),
                },
            )
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "link_rule",
        located(lua, move |lua, spec: Value| {
            registering(&this, "zeno.link_rule")?;
            let parsed = crate::link_rule::parse(
                lua,
                this.id().as_str(),
                this.source.layer,
                this.workstation,
                spec,
            );
            let mut state = this.state();
            let result = parsed.and_then(|(rule, loader)| {
                if state.link_rules.iter().any(|held| held.id == rule.id) {
                    return Err(format!("link rule `{}` is registered twice", rule.id));
                }
                zeno_core::link_rules::check_count(state.link_rules.len() + 1)?;
                if let Some(func) = loader {
                    state.link_loaders.push(crate::link_rule::Loader {
                        rule: rule.id.clone(),
                        at: caller(lua),
                        func,
                        breaker: Breaker::default(),
                    });
                }
                state.link_rules.push(rule);
                Ok(())
            });
            if let Err(problem) = result {
                state.link_rule_problem = Some(problem.clone());
                return Err(wrong(problem));
            }
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "command",
        located(lua, move |lua, (name, spec, runs): (String, Value, GivenTable)| {
            registering(&this, "zeno.command")?;
            let spec = json_arg("zeno.command", &spec)?;
            let spec = CommandSpec::parse(this.id(), &name, &spec).map_err(wrong)?;
            let runs: BTreeMap<String, Function> =
                runs.pairs::<String, Function>().collect::<mlua::Result<_>>()?;
            if runs.is_empty() {
                return Err(wrong(format!(
                    "zeno.command(\"{name}\"): it has no `run`, here or in a subcommand"
                )));
            }
            let mut state = this.state();
            if state.commands.iter().any(|command| command.spec.name == name) {
                return Err(wrong(format!("zeno.command: `{name}` is registered twice")));
            }
            if state.commands.len() >= this.env.limits().commands {
                return Err(wrong(format!(
                    "zeno.command: a plugin may register {} commands",
                    this.env.limits().commands
                )));
            }
            state.commands.push(Command {
                spec,
                at: caller(lua),
                runs,
                breaker: Breaker::default(),
            });
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "group_defaults",
        located(lua, move |_, value: Value| {
            let what = "zeno.group_defaults";
            let allowed = { matches!(this.state().phase, Phase::Loading | Phase::Reconfiguring) };
            if !allowed {
                return Err(wrong(format!(
                    "{what} is called from init.lua as the plugin loads, or from a \
                     config.changed listener, and not from another handler"
                )));
            }
            let defaults = crate::group_defaults::parse(json_arg(what, &value)?)
                .map_err(|error| wrong(format!("{what}: {error}")))?;
            let mut state = this.state();
            state.group_defaults = Some(defaults);
            state.defaults_declared = true;
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "panes",
        located(lua, move |lua, filter: Value| {
            let what = "zeno.panes";
            let filter = match &filter {
                Value::Nil => PaneFilter::default(),
                Value::Table(_) => {
                    PaneFilter::parse_without_window(what, &json_arg(what, &filter)?)
                        .map_err(wrong)?
                }
                _ => return Err(wrong("zeno.panes: expected a table of filters")),
            };
            let world = this.world();
            let panes = lua.create_table()?;
            let seen = |pane: &&Arc<Pane>| filter.matches(&Seen { pane, world: &world });
            for pane in world.panes.iter().filter(seen) {
                let pane = serde_json::to_value(&**pane).map_err(mlua::Error::external)?;
                panes.raw_push(json_to_lua(lua, &pane)?)?;
            }
            Ok(panes)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "pane",
        located(lua, move |lua, reference: Option<String>| {
            let world = this.world();
            match reference.as_deref().and_then(|reference| world.pane(reference)) {
                Some(pane) => {
                    let pane = serde_json::to_value(pane).map_err(mlua::Error::external)?;
                    json_to_lua(lua, &pane)
                }
                None => match reference.filter(|reference| this.is_opening(reference)) {
                    Some(pane) => {
                        let opening = lua.create_table()?;
                        opening.set("pane", pane)?;
                        opening.set("opening", true)?;
                        Ok(Value::Table(opening))
                    }
                    None => Ok(Value::Nil),
                },
            }
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "pane_lifecycle",
        located(lua, move |_, id: String| {
            let world = this.world();
            if world.panes.iter().any(|pane| pane.record.pane == id) {
                Ok("open")
            } else if world.closed(&id).is_some() {
                Ok("closed")
            } else {
                Ok("unknown")
            }
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "reopenable",
        located(lua, move |lua, ()| {
            let rows = lua.create_table()?;
            for closed in this.world().reopenable() {
                rows.raw_push(json_to_lua(lua, &closed.json())?)?;
            }
            Ok(rows)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "groups",
        located(lua, move |lua, named: Option<String>| {
            let world = this.world();
            let groups: Vec<_> = world
                .groups
                .iter()
                .map(Arc::as_ref)
                .filter(|group| named.as_ref().is_none_or(|named| group.record.group == *named))
                .collect();
            let groups = serde_json::to_value(groups).map_err(mlua::Error::external)?;
            json_to_lua(lua, &groups)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "person",
        located(lua, move |lua, ()| {
            let person =
                serde_json::to_value(&this.world().person).map_err(mlua::Error::external)?;
            json_to_lua(lua, &person)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "machine",
        located(lua, move |lua, ()| {
            let machine =
                serde_json::to_value(&this.world().machine).map_err(mlua::Error::external)?;
            json_to_lua(lua, &machine)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "holding",
        located(lua, move |lua, own: bool| {
            if own {
                this.reads_own_holdings.store(true, Ordering::Relaxed);
            }
            let world = this.world();
            let mut holdings = world.holdings.clone();
            this.env.host().time_holdings(&mut holdings);
            if own {
                holdings = world.with_own_holdings(holdings, this.id().as_str());
            }
            let holding = serde_json::to_value(holdings).map_err(mlua::Error::external)?;
            json_to_lua(lua, &holding)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "machines",
        located(lua, move |lua, ()| {
            let machines =
                serde_json::to_value(&this.world().machines).map_err(mlua::Error::external)?;
            json_to_lua(lua, &machines)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set("now_ms", located(lua, move |_, ()| Ok(this.env.clock.now_ms()))?)?;
    raw.set(
        "duration_ms",
        located(lua, move |_, value: Value| {
            let duration = duration_arg("zeno.duration_ms", &value)?;
            u64::try_from(duration.as_millis()).map_err(|_| wrong("zeno.duration_ms: too long"))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "config",
        located(lua, move |lua, pane: Option<String>| {
            let state = this.state();
            let settings = state
                .linked_settings
                .as_ref()
                .filter(|(id, _)| pane.as_ref() == Some(id))
                .map_or_else(|| state.settings.for_pane(pane.as_deref()), |(_, settings)| settings);
            map_to_lua(lua, settings)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "call",
        located(lua, move |lua, (name, pane, opts): (String, Option<String>, Value)| {
            let what = match name.as_str() {
                "post" | "ring" => format!("zeno.{name}"),
                "compact" | "clear" | "close" => format!("pane:{name}"),
                    "type" => "pane:type_line".to_string(),
                "canvas_open" => "zeno.canvas.open".to_string(),
                "canvas_write" => "zeno.canvas.write".to_string(),
                "open_pane" => "view:open_pane".to_string(),
                name if name.contains('.') => format!("zeno.{name}"),
                _ => format!("zeno.pane.{name}"),
            };
            let mut opts = if matches!(name.as_str(), "canvas_open" | "canvas_write") {
                Opts::with_body(&what, &opts)?
            } else {
                Opts::new(&what, &opts)?
            };
            let operation = opts.string("operation")?;
            let operation = operation.map(|name| own_name(&what, name)).transpose()?;
            let awaits = {
                let said = opts.said("await")?;
                let state = this.state();
                let refusal = Suspending::refuses_await(
                    state.suspending.as_ref(),
                    lua,
                    if this.pane().is_some() {
                        "`await` works in a load, a task or a method: `view:load(name, function() ... end)`"
                    } else {
                        "`await` works in an action's or a command's handler; anywhere else, listen for `intent.ended`"
                    },
                );
                match (said, refusal) {
                    (Some(true), Some(refusal)) => return Err(wrong(format!("{what}: {refusal}"))),
                    (said, refusal) => said.unwrap_or(AWAIT_BY_DEFAULT) && refusal.is_none(),
                }
            };
            let retry = opts.retry()?;
            let data = opts.data()?;
            let track_reply = name == "post" && opts.flag("track_reply")?;
            if track_reply && this.pane().is_some() {
                return Err(wrong(format!(
                    "{what}: `track_reply` belongs to init.lua: the answer may come once the pane \
                     has closed"
                )));
            }
            let now_ms = this.env.clock.now_ms();
            let mut intent = intent_from(&name, pane, &mut opts, now_ms)?;
            opts.done()?;
            if let Intent::New { typed: NewPaneType { name: Some(name), .. }, .. } = &mut intent {
                *name = pane_type::whole_name(this.id(), name);
            }
            if let (Intent::Call { caller, through, .. }, Some(own)) = (&mut intent, this.pane()) {
                *caller = Some(own.pane.clone());
                *through = own.leads_through();
            }
            if let (Intent::Close { pane, by_own, .. }, Some(own)) = (&mut intent, this.pane())
                && *pane == own.pane
            {
                let gate = Arc::clone(&this.gate);
                *by_own = Some(StillRuns::new(move || !gate.is_left_behind()));
            }
            if operation.as_deref() == Some("") {
                return Err(wrong(format!("{what}: `operation` is a name, and is empty")));
            }
            // An unnamed call is a new use each time, so a reload would make a second one.
            let makes = matches!(
                intent.verb(),
                Verb::New
                    | Verb::CanvasOpen
                    | Verb::TabNew
                    | Verb::WindowNew
                    | Verb::GroupNew
            );
            if operation.is_none() && makes {
                return Err(wrong(format!(
                    "{what}: `operation` is required, so that calling again after a reload \
                     makes nothing twice"
                )));
            }
            let unnamed = operation.is_none();
            let operation = operation.unwrap_or_else(|| unnamed_operation(now_ms));
            if track_reply
                && let Intent::Post { to, raised, .. } = &mut intent
            {
                if !matches!(to.as_slice(), [person] if person == crate::host::PERSON) {
                    return Err(wrong(format!("{what}: `track_reply` requires `to = \"@human\"`")));
                }
                *raised = Some(Raise {
                    source: this.identity().source.clone(),
                    operation: operation.clone(),
                    data: data.clone(),
                });
            }
            let call = operations::Call {
                work: intent.work(),
                // A new pane's intent names the pane it made, once it has, and not the pane it
                // was made beside.
                pane: match intent {
                    Intent::New { .. } | Intent::CanvasOpen { .. } => None,
                    _ => intent.pane().map(str::to_string),
                },
                retry,
                data,
                unnamed,
                watch: this.state().running_watch.clone(),
            };
            let out =
                CallOut { intent, call, now_ms, what, operation: this.operation(&operation) };
            if awaits && this.pane().is_some() {
                let wait = this.begin_wait(lua, &out.what)?;
                this.send(move |this| out.submit_awaited(this, wait, operation))?;
                return Ok((lua.create_table()?, true, false));
            }
            let Some(submitted) = this.send(move |this| out.submit(this))? else {
                let intent = lua.create_table()?;
                intent.set("operation", operation)?;
                return Ok((intent, false, true));
            };
            let (left, repeat) = submitted.map_err(wrong)?;
            let awaited = left.submission.filter(|_| awaits && left.ending.is_none());
            if let Some(submission) = awaited
                && let Some(suspending) = &mut this.state().suspending
            {
                suspending.awaited = Some((operation.clone(), submission));
            }
            Ok((intent_table(lua, &operation, &left, repeat)?, awaited.is_some(), false))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "cancel_operation",
        located(lua, move |_, (what, operation): (String, Value)| {
            let operation = operation_arg(&what, &operation)?;
            let operation = this.operation(&operation);
            this.send(move |this| this.env.host().cancel(this.identity(), &operation))?;
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "emit_canvas",
        located(lua, move |lua, (pane, name, data): (String, Value, Value)| {
            let what = "zeno.canvas.emit";
            let Value::String(name) = name else {
                return Err(wrong(format!("{what}: expected an event name string")));
            };
            let name = name.to_str()?.to_string();
            let data_json = json_arg(what, &data)?.to_string();
            if name.is_empty()
                || name.len() > zeno_core::canvas::MAX_EVENT_NAME_BYTES
                || data_json.len() > zeno_core::canvas::MAX_EVENT_DATA_BYTES
            {
                return done_or_reason(lua, Err(zeno_verbs::Reason::Invalid));
            }
            let sent =
                this.send(move |this| this.env.host().emit_canvas(&pane, name, data_json))?;
            done_or_reason(lua, sent.unwrap_or(Ok(())))
        })?,
    )?;

    for step in [CanvasMove::Reload, CanvasMove::Back, CanvasMove::Forward] {
        let this = Arc::clone(shared);
        raw.set(
            format!("canvas_{}", step.as_str()),
            located(lua, move |lua, pane: String| {
                let sent = this.send(move |this| this.env.host().navigate_canvas(&pane, step))?;
                done_or_reason(lua, sent.unwrap_or(Ok(())))
            })?,
        )?;
    }

    let this = Arc::clone(shared);
    raw.set(
        "open_url",
        located(lua, move |lua, url: Value| {
            let Value::String(url) = url else {
                return Err(wrong("zeno.open_url: expected a URL string"));
            };
            let Ok(url) = url.to_str().map(|url| url.to_string()) else {
                return done_or_reason(lua, Err(zeno_verbs::Reason::Invalid));
            };
            let sent = this.send(move |this| this.env.host().open_url(this.identity(), &url))?;
            done_or_reason(lua, sent.unwrap_or(Ok(())))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "screenshot_canvas",
        located(lua, move |lua, (pane, opts): (String, GivenTable)| {
            let what = "zeno.canvas.screenshot";
            Suspending::refuse_in_a_hover(this.state().suspending.as_ref(), what)?;
            only_options(what, &opts, &["full_page"])?;
            let full_page = match opts.get("full_page")? {
                Value::Nil => false,
                Value::Boolean(full_page) => full_page,
                _ => return Err(wrong(format!("{what}: full_page is true or false"))),
            };
            let ask = move |host: &dyn Host| host.screenshot_canvas(&pane, full_page);
            ask_host(lua, &this, what, ask, |lua, this, shot| match shot {
                // A picture this plugin's memory cannot hold would stop the plugin, where a reason
                // lets it carry on.
                Ok(shot) if !fits_in_memory(lua, this.most_memory_bytes(), shot.png.len()) => Ok((
                    Value::Nil,
                    Value::String(lua.create_string(zeno_verbs::Reason::Cannot.as_str())?),
                )),
                Ok(shot) => {
                    let table = lua.create_table()?;
                    table.set("png", lua.create_string(&shot.png)?)?;
                    table.set("width_px", shot.width_px)?;
                    table.set("height_px", shot.height_px)?;
                    Ok((Value::Table(table), Value::Nil))
                }
                Err(reason) => stopped_by(lua, reason),
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "scroll_canvas",
        located(lua, move |lua, (pane, opts): (String, GivenTable)| {
            let what = "zeno.canvas.scroll";
            Suspending::refuse_in_a_hover(this.state().suspending.as_ref(), what)?;
            only_options(what, &opts, &["to", "by"])?;
            let to = match opts.get("to")? {
                Value::Nil => String::new(),
                Value::String(to) => to.to_str()?.to_string(),
                Value::Integer(y_css_px) => y_css_px.to_string(),
                Value::Number(y_css_px) => y_css_px.to_string(),
                _ => {
                    return Err(wrong(format!(
                        "{what}: to is \"top\", \"bottom\", a number of CSS pixels or a CSS selector"
                    )));
                }
            };
            let by_pages = match opts.get("by")? {
                Value::Nil => None,
                #[allow(clippy::cast_precision_loss)]
                Value::Integer(pages) => Some(pages as f64),
                Value::Number(pages) => Some(pages),
                _ => return Err(wrong(format!("{what}: by is a number of pages"))),
            };
            let ask = move |host: &dyn Host| match zeno_core::canvas::CanvasScroll::parse(&to, by_pages)
            {
                Ok(_) => host.scroll_canvas(&pane, &to, by_pages),
                Err(_) => Err(zeno_verbs::Reason::Invalid),
            };
            ask_host(lua, &this, what, ask, |lua, _, scrolled| match scrolled {
                Ok(at) => {
                    let table = lua.create_table()?;
                    table.set("y_css_px", at.y_css_px)?;
                    table.set("height_css_px", at.height_css_px)?;
                    table.set("visible_css_px", at.visible_css_px)?;
                    Ok((Value::Table(table), Value::Nil))
                }
                Err(reason) => stopped_by(lua, reason),
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "screenshot_window",
        located(lua, move |lua, window: String| {
            let what = "zeno.window.screenshot";
            Suspending::refuse_in_a_hover(this.state().suspending.as_ref(), what)?;
            let ask = move |host: &dyn Host| host.screenshot_window(&window);
            ask_host(lua, &this, what, ask, |lua, this, shot| match shot {
                Ok(shot) if !fits_in_memory(lua, this.most_memory_bytes(), shot.png.len()) => Ok((
                    Value::Nil,
                    Value::String(lua.create_string(zeno_verbs::Reason::Cannot.as_str())?),
                )),
                Ok(shot) => {
                    let table = lua.create_table()?;
                    table.set("png", lua.create_string(&shot.png)?)?;
                    table.set("width_px", shot.width_px)?;
                    table.set("height_px", shot.height_px)?;
                    table.set("width_points", shot.width_points)?;
                    table.set("height_points", shot.height_points)?;
                    Ok((Value::Table(table), Value::Nil))
                }
                Err(reason) => stopped_by(lua, reason),
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "read_pane",
        located(lua, move |lua, (pane, opts): (String, Value)| {
            let asked = pane_read(pane, &opts)?;
            let ask = move |host: &dyn Host| host.read_pane(&asked);
            ask_host(lua, &this, "zeno.pane.read", ask, |lua, this, read| {
                let read = read.and_then(|read| {
                    // A Lua array may have grown to twice what it holds, at 16 bytes a value.
                    let bytes = match &read {
                        PaneRead::Text(text) => text.text.len(),
                        PaneRead::Matches(matches) => matches.rows.len() * 32,
                    };
                    // Text past this plugin's memory would stop the plugin, where a reason lets it
                    // ask for fewer rows.
                    if fits_in_memory(lua, this.most_memory_bytes(), bytes) {
                        Ok(read)
                    } else {
                        Err(zeno_verbs::Reason::Cannot)
                    }
                });
                match read {
                    Ok(read) => Ok((Value::Table(pane_read_table(lua, &read)?), Value::Nil)),
                    Err(reason) => stopped_by(lua, reason),
                }
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "call_latest",
        located(lua, move |lua, (pane, method, args): (String, String, Value)| {
            let what = "zeno.pane.call_latest";
            let args = method_args(what, Some(json_arg(what, &args)?))?;
            let own = this.pane();
            let caller = own.map(|own| own.pane.clone());
            let through = own.map(|own| own.leads_through()).unwrap_or_default();
            let call = crate::host::LatestCall { pane, method, args, caller, through };
            let sent = this.send(move |this| {
                this.env.host().call_latest(call, &|| !this.gate.is_left_behind())
            })?;
            done_or_reason(lua, sent.unwrap_or(Ok(())))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "describe_pane",
        located(lua, move |lua, pane: String| {
            let asked = zeno_api::DescribePane { pane, r#type: None };
            read_pane_type(lua, &this, "zeno.pane.describe", PaneTypeAsked::Describe(asked))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "pane_fields",
        located(lua, move |lua, (pane, field): (String, Option<String>)| {
            let asked = zeno_api::GetPaneFields { pane, field };
            read_pane_type(lua, &this, "zeno.pane.get", PaneTypeAsked::Get(asked))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "pane_items",
        located(lua, move |lua, (pane, list, opts): (String, Option<String>, Value)| {
            let what = "zeno.pane.items";
            let mut opts = Opts::new(what, &opts)?;
            let from = opts.whole("from")?.unwrap_or_default();
            let limit = opts.count("limit")?.unwrap_or_default();
            opts.done()?;
            let asked = zeno_api::ListPaneItems { pane, list, from, limit };
            read_pane_type(lua, &this, what, PaneTypeAsked::Items(asked))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "history",
        located(lua, move |lua, (group, opts): (String, Value)| {
            let asked = history_asked(group, &opts)?;
            let ask = move |host: &dyn Host| host.history(&asked);
            ask_host(lua, &this, "zeno.msg.history", ask, |lua, this, page| {
                let page = page.map(|page| zeno_api::json::message_json("zeno.api.Page", &page));
                read_json(lua, this, page)
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "forwards",
        located(lua, move |lua, machine: Option<String>| {
            let ask = move |host: &dyn Host| host.forwards(machine.as_deref());
            ask_host(lua, &this, "zeno.forward.list", ask, |lua, _, forwards| match forwards {
                Ok(forwards) => {
                    let row = |row| zeno_api::json::message_json("zeno.api.Forward", row);
                    let rows = Json::Array(forwards.iter().map(row).collect());
                    Ok((json_to_lua(lua, &rows)?, Value::Nil))
                }
                Err(reason) => stopped_by(lua, reason),
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "read_canvas",
        located(lua, move |lua, pane: String| {
            let ask = move |host: &dyn Host| host.read_canvas(&pane);
            ask_host(lua, &this, "zeno.canvas.read", ask, |lua, _, read| match read {
                Ok(read) => {
                    let document = lua.create_table()?;
                    document.set("revision", read.revision)?;
                    document.set("kind", read.kind)?;
                    let body = lua.create_string(&read.body)?;
                    if read.kind == "url" {
                        document.set("url", body.clone())?;
                    }
                    if !read.daemon.is_empty() {
                        document.set("daemon", read.daemon)?;
                    }
                    document.set("body", body)?;
                    if !read.image_type.is_empty() {
                        document.set("image_type", read.image_type)?;
                    }
                    document.set("title", read.title)?;
                    if let Some(report) = read.script_errors {
                        use zeno_core::canvas::ScriptErrorKind;

                        let errors = lua.create_table_with_capacity(report.errors.len(), 0)?;
                        for (index, error) in report.errors.into_iter().enumerate() {
                            let entry = lua.create_table()?;
                            let kind = match error.kind {
                                ScriptErrorKind::Parse => "parse",
                                ScriptErrorKind::Exception => "exception",
                                ScriptErrorKind::Rejection => "rejection",
                                ScriptErrorKind::Load => "load",
                            };
                            entry.set("kind", kind)?;
                            entry.set("message", error.message)?;
                            entry.set("line", error.line)?;
                            entry.set("column", error.column)?;
                            entry.set("source", error.source)?;
                            errors.raw_set(index + 1, entry)?;
                        }
                        document.set("script_errors", errors)?;
                        document.set("script_errors_truncated", report.truncated)?;
                    }
                    Ok((Value::Table(document), Value::Nil))
                }
                Err(reason) => Ok((Value::Nil, Value::String(lua.create_string(reason.as_str())?))),
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "forget_operation",
        located(lua, move |_, (what, operation): (String, Value)| {
            let operation = operation_arg(&what, &operation)?;
            let operation = this.operation(&operation);
            this.send(move |this| {
                this.env.host().forget(this.identity(), &operation);
                let mut kept = this.kept();
                if kept.operations().get(&operation).is_some() {
                    kept.operations_mut().forget(&operation);
                }
            })?;
            Ok(())
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "intent",
        located(lua, move |lua, (what, operation): (String, Value)| {
            let name = operation_arg(&what, &operation)?;
            let operation = this.operation(&name);
            let remembered = this.kept().operations().get(&operation).cloned();
            let read = || this.env.host().read(this.identity(), &operation);
            let known = match remembered {
                Some(known)
                    if known.ending.as_ref().is_some_and(zeno_verbs::Ending::is_unanswered) =>
                {
                    let of_this_try = read()
                        .filter(|bound| Some(bound.submission) == known.submission)
                        .and_then(|bound| bound.recorded);
                    Some(match of_this_try {
                        Some(ending) => known.with_recorded(ending),
                        None => known,
                    })
                }
                Some(known) => Some(known),
                None => read().map(Operation::from_bound),
            };
            match known {
                Some(known) => Ok(Value::Table(intent_table(lua, &name, &known, true)?)),
                None => Ok(Value::Nil),
            }
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "expect",
        located(lua, move |lua, (pane, names): (String, Variadic<String>)| {
            if names.is_empty() {
                return Err(wrong(format!(
                    "pane:expect: name the fields to expect. The fields are {}",
                    expect_fields()
                )));
            }
            let world = this.world();
            let Some(pane) = world.pane(&pane) else {
                return Err(wrong(format!("pane:expect: there is no pane `{pane}` any more")));
            };
            let expect = expect_of(&pane_facts(pane), &names)?;
            json_to_lua(lua, &expect_to_json(&expect))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "store_get",
        located(lua, move |lua, (pane, key): (Option<String>, String)| {
            stored(lua, &this, pane.as_deref(), &key)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "store_set",
        located(lua, move |lua, (pane, key, value): (Option<String>, String, Value)| {
            let _writing = this.store.writing();
            store(lua, &this, "store:set", pane.as_deref(), &key, &value)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "store_update",
        located(lua, move |lua, (pane, key, change): (Option<String>, String, Value)| {
            let change = function_arg("store:update", change)?;
            let _writing = this.store.writing();
            let held = stored(lua, &this, pane.as_deref(), &key)?;
            // Wrapped, since what it says holds its own place in the source.
            let changed: Value = this.gate.updating(|| change.call(held)).map_err(|error| {
                mlua::Error::CallbackError { traceback: String::new(), cause: Arc::new(error) }
            })?;
            store(lua, &this, "store:update", pane.as_deref(), &key, &changed)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "store_delete",
        located(lua, move |_, (pane, key): (Option<String>, String)| {
            let _writing = this.store.writing();
            Ok(this.kept().delete(pane.as_deref(), &key))
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "store_keys",
        located(lua, move |_, pane: Option<String>| Ok(this.kept().keys(pane.as_deref())))?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "schedule",
        located(lua, move |lua, opts: Value| {
            let mut opts = Opts::new("zeno.schedule", &opts)?;
            let key = opts.required("key")?;
            let at_ms = match (opts.duration("after")?, opts.whole("at_ms")?) {
                (Some(after), None) => {
                    this.env.clock.now_ms() + u64::try_from(after.as_millis()).unwrap_or(u64::MAX)
                }
                (None, Some(at_ms)) => at_ms,
                _ => {
                    return Err(wrong(
                        "zeno.schedule: give `after`, a duration, or `at_ms`, a time, and not both",
                    ));
                }
            };
            let timer = StoredTimer {
                key: key.clone(),
                at_ms,
                pane: opts.string("pane")?,
                data: opts.take("data").unwrap_or(Json::Object(JsonMap::new())),
            };
            opts.done()?;
            let mut state = this.state();
            let mut kept = this.kept();
            let before = (kept.timers().to_vec(), state.generations.clone());
            match kept.schedule(timer, state.others_bytes) {
                Ok(_) => {
                    state.timers_before.get_or_insert(before);
                    state.save_now = true;
                    state.next_generation += 1;
                    let generation = state.next_generation;
                    state.generations.insert(key, generation);
                    Ok(done(Value::Boolean(true)))
                }
                Err(reason) => refused(lua, reason),
            }
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "unschedule",
        located(lua, move |_, key: String| {
            let mut state = this.state();
            let mut kept = this.kept();
            let before = (kept.timers().to_vec(), state.generations.clone());
            let removed = kept.unschedule(&key).is_some();
            if removed {
                state.timers_before.get_or_insert(before);
                state.save_now = true;
                state.generations.remove(&key);
            }
            Ok(removed)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "scheduled",
        located(lua, move |lua, ()| {
            let timers =
                serde_json::to_value(this.kept().timers()).map_err(mlua::Error::external)?;
            json_to_lua(lua, &timers)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "record",
        located(
            lua,
            move |lua,
                  (namespace, key, pane, value, opts, delete): (
                String,
                String,
                Option<String>,
                Value,
                Value,
                bool,
            )| {
                let what = if delete { "delete_record" } else { "set_record" };
                if !is_name(&namespace) || key.is_empty() || key.len() > 128 {
                    return Err(wrong(format!(
                        "{what}: a record has a namespace of lowercase letters, digits and `_`, \
                         and a key of 1 to 128 bytes"
                    )));
                }
                let mut opts = Opts::new(what, &opts)?;
                let durable = opts.flag("durable")?;
                opts.done()?;
                let value = if delete {
                    None
                } else {
                    if value.is_nil() {
                        return Err(wrong(format!("{what}: a record needs a value")));
                    }
                    Some(json_arg(what, &value)?)
                };
                let set_at_ms = this.env.clock.now_ms();
                let publication = Publication::Record {
                    namespace: namespace.clone(),
                    key: key.clone(),
                    pane: pane.clone(),
                    value: value.clone(),
                    durable,
                    set_at_ms,
                };
                if let Err(reason) = caps::check(&publication) {
                    return refused(lua, reason);
                }
                let published = this.send(move |this| {
                    let _publishing = this.store().publishing();
                    if this.gate.is_left_behind() {
                        // The store is another load's by now.
                        return Err(Refused::because("unavailable"));
                    }
                    let (before, after) = {
                        let others_bytes = this.state().others_bytes;
                        let mut kept = this.kept();
                        let before = kept.record(&namespace, &key, pane.as_deref()).cloned();
                        let value = if durable { value } else { None };
                        kept.keep_record(
                            &namespace,
                            &key,
                            pane.as_deref(),
                            value,
                            set_at_ms,
                            others_bytes,
                        )?;
                        (before, kept.record(&namespace, &key, pane.as_deref()).cloned())
                    };
                    this.publish(publication).inspect_err(|_| {
                        // A record the host refused is not one to publish again after a restart.
                        if before != after {
                            this.kept().undo_record(after.as_ref(), before);
                        }
                    })
                })?;
                sent(lua, published)
            },
        )?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "decorate",
        located(lua, move |lua, (pane, key, spec, remove): (String, String, Value, bool)| {
            let what = if remove { "pane:undecorate" } else { "pane:decorate" };
            if key.is_empty() || key.len() > 64 {
                return Err(wrong(format!("{what}: a decoration's key is 1 to 64 bytes")));
            }
            let decoration = if remove {
                None
            } else {
                let mut opts = Opts::new(what, &spec)?;
                let decoration = decoration_from(&mut opts)?;
                opts.done()?;
                Some(decoration)
            };
            let publication = Publication::Decoration { pane, key, decoration };
            if let Err(reason) = caps::check(&publication) {
                return refused(lua, reason);
            }
            sent(lua, this.send(move |this| this.publish(publication))?)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "tag",
        located(lua, move |lua, (pane, name, on): (String, String, bool)| {
            let what = if on { "pane:tag" } else { "pane:untag" };
            if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
                return Err(wrong(format!("{what}: a tag is one line of 1 to 64 bytes")));
            }
            let tag = Publication::Tag { pane, name, on };
            sent(lua, this.send(move |this| this.publish(tag))?)
        })?,
    )?;

    let this = Arc::clone(shared);
    raw.set(
        "emit",
        located(
            lua,
            move |lua, (namespace, name, pane, value): (String, String, Option<String>, Value)| {
                if !is_name(&namespace) {
                    return Err(wrong("zeno.emit: invalid namespace"));
                }
                if !is_name(&name) {
                    return Err(wrong(format!(
                        "zeno.emit: `{name}` is not an event name: lowercase letters, digits and \
                     `_`, starting with a letter"
                    )));
                }
                let value = json_arg("zeno.emit", &value)?;
                let at_ms = this.env.clock.now_ms();
                let observation = if let Some(pane) = pane.as_deref() {
                    let world = this.world();
                    let Some(pane) = world.pane(pane) else {
                        return refused(lua, Refused::because("no_pane"));
                    };
                    Observation::about(Kind::Plugin, pane, at_ms)
                } else {
                    Observation::new(Kind::Plugin, Subject::None, at_ms)
                };
                let publication = Publication::Event {
                    namespace: namespace.clone(),
                    name: name.clone(),
                    pane,
                    value: value.clone(),
                    at_ms,
                };
                if let Err(reason) = caps::check(&publication) {
                    return refused(lua, reason);
                }
                let event = observation.plugin_event(this.id().as_str(), &namespace, &name, value);
                let published = this.send(move |this| {
                    this.publish(publication)?;
                    this.state().emitted.push(event);
                    Ok(())
                })?;
                sent(lua, published)
            },
        )?,
    )?;

    raw.set("null", Value::NULL)?;
    raw.set("array", located(lua, mark_array)?)?;
    Ok(raw)
}

/// What `pcall` hands a handler for an error: the text of one Rust raised, and anything a
/// plugin raised itself as it was.
pub(crate) fn error_text(lua: &Lua, problem: Value) -> mlua::Result<Value> {
    match &problem {
        Value::Error(error) => {
            Ok(Value::String(lua.create_string(crate::runtime::describe(error))?))
        }
        _ => Ok(problem),
    }
}

/// A length as a plugin would write it, for a timer's name in the log.
fn humanize(length: Duration) -> String {
    let milliseconds = length.as_millis();
    match milliseconds {
        0 => "0s".to_string(),
        ms if ms % 3_600_000 == 0 => format!("{}h", ms / 3_600_000),
        ms if ms % 60_000 == 0 => format!("{}m", ms / 60_000),
        ms if ms % 1000 == 0 => format!("{}s", ms / 1000),
        ms => format!("{ms}ms"),
    }
}

/// What a read returns to Lua: the value, or nil and the reason. One that would not fit in the
/// plugin's memory is `cannot`.
fn read_json(
    lua: &Lua,
    shared: &Shared,
    read: Result<Json, zeno_verbs::Reason>,
) -> mlua::Result<(Value, Value)> {
    let read = read.and_then(|value| {
        let fits = fits_in_memory(lua, shared.most_memory_bytes(), lua_bytes(&value));
        if fits { Ok(value) } else { Err(zeno_verbs::Reason::Cannot) }
    });
    match read {
        Ok(value) => Ok((json_to_lua(lua, &value)?, Value::Nil)),
        Err(reason) => stopped_by(lua, reason),
    }
}

/// Whether `bytes` more fit under the memory limit, with room left for the call that receives them.
fn fits_in_memory(lua: &Lua, limit_bytes: usize, bytes: usize) -> bool {
    const LEFT_FOR_THE_CALLER_BYTES: usize = 256 * 1024;
    lua.used_memory().saturating_add(bytes).saturating_add(LEFT_FOR_THE_CALLER_BYTES) <= limit_bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_quoted_into_a_line_a_shell_reads_back_as_its_words() {
        let line = |words: &[&str]| {
            shell_line(&words.iter().map(|word| (*word).to_string()).collect::<Vec<_>>())
        };
        assert_eq!(line(&["cargo", "test", "-p", "zeno-lua"]), "cargo test -p zeno-lua");
        assert_eq!(line(&["echo", "a b", ""]), "echo 'a b' \'\'");
        assert_eq!(line(&["echo", "it's", "$HOME", "*"]), r"echo 'it'\''s' '$HOME' '*'");
        assert_eq!(line(&["a;b", "x\ny", "~"]), "'a;b' 'x\ny' '~'");
        // What sh makes of each line is the words it was given.
        for words in [vec!["a b", "it's", "", "$x", "\\", "`id`", "é"], vec!["-n", "x=1"]] {
            let script = format!("printf '%s\\n' {}", line(&words));
            let out = std::process::Command::new("sh").args(["-c", &script]).output().unwrap();
            let read: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
            let wanted: Vec<&str> = words.iter().map(|word| word.trim_end()).collect();
            assert_eq!(read, wanted, "{script}");
        }
    }

    /// A push stops the copies it replaces until it and every other push that does are loaded,
    /// and never a built-in one of the same name.
    #[test]
    fn each_push_keeps_what_it_replaces_stopped_until_it_is_loaded() {
        use crate::loader::Layer;
        let (interrupts, plugin) = (Interrupts::default(), PluginId::new("subject").unwrap());
        let old = interrupts.number_state();
        interrupts.stop_replaced(&plugin);
        interrupts.stop_replaced(&plugin);
        assert!(!interrupts.stops(&plugin, Layer::Builtin, old));
        assert!(interrupts.stops(&plugin, Layer::Local, old));

        let first_push = interrupts.number_state();
        assert!(!interrupts.stops(&plugin, Layer::Local, first_push), "it is being loaded");
        interrupts.release_replaced(&plugin);
        assert!(interrupts.stops(&plugin, Layer::Local, first_push), "the second replaces it");

        let second_push = interrupts.number_state();
        interrupts.release_replaced(&plugin);
        assert!(!interrupts.stops(&plugin, Layer::Local, second_push));
    }
}
