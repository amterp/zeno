//! The runtime: every loaded plugin's state, in layering order, and what runs their handlers
//! (`docs/lua-plugins.md`, sections 4.2, 4.3, 5.3, 7 and 8).

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::thread::ThreadStatus;
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, Thread, Value};

use crate::plugin::Suspending;
use crate::prompt::{MOST_WAITING, Prompt};
use zeno_core::diagnostics::LogLevel;
use zeno_core::intent::PluginLinkClick;
use zeno_core::plugin_action::{ActionRunOn, ActionTab, ActionWindow, run_with_arguments};
use zeno_core::plugin_prompt::PluginReply;
use zeno_msg::GroupDefaults;

use crate::breaker::{self, Breaker};
use crate::command::{ActionSpec, CommandSpec, PaneUse, Parsed};
use crate::convert::{lua_to_json, map_to_lua};
pub use crate::diagnostics::RecentError;
use crate::diagnostics::{just_changed_threshold, slow_handler_threshold};
use crate::host::{
    BannerAnswer, Clock, ExecId, ExecResult, Host, Json, JsonMap, Kind, Observation, Pane,
    PanePlacement, PidExit, PluginId, PluginIdentity, PluginStore, ProcessEvent, ProcessId,
    Publication, Settings, SpawnExit, Subject, Wanted, World, ending_of,
};
use crate::loader::{Layer, PluginSource};
use crate::operations::{HeldEnding, Operation, WatchRun};
use crate::plugin::{
    self, Captured, Env, HandlerWorld, Interrupts, Limits, Phase, Settled, Shared,
};
use crate::plugin_io;
use crate::plugin_process::{self, ProcessCallback, ProcessCallbackKind};
use crate::store::{Kept, StoreError, Stored};
use crate::watch::Watch;
use crate::{ApiVersion, PLUGIN_API, PLUGIN_API_MINIMUM};

/// How long a dirty store waits before it is saved, so that a handler writing many keys
/// writes the file once.
const SAVE_AFTER: Duration = Duration::from_secs(1);
/// How long after each failure a durable timer's handler is tried again. Past the last, the
/// timer is dropped.
const TIMER_RETRIES: [Duration; 3] =
    [Duration::from_secs(1), Duration::from_secs(10), Duration::from_mins(1)];
/// How many events plugins may emit at each other in answer to one observation. Two plugins
/// that each answer the other's event would otherwise never stop.
const EVENTS_PER_DELIVERY: usize = 256;
/// How many runs of watches one delivery may lead to. A watch that asks for its own run each
/// time it runs would otherwise never stop.
const WATCH_RUNS_PER_DELIVERY: usize = 1024;

/// What became of one plugin when the runtime was asked to load it.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadReport {
    pub plugin: PluginId,
    pub layer: Layer,
    pub version: String,
    pub outcome: LoadOutcome,
    /// The layer whose plugin of the same name this one replaced.
    pub shadows: Option<Layer>,
}

/// A chunk of Lua to run once (`zeno lua`), with what it prints and returns given back.
#[derive(Clone, Debug, PartialEq)]
pub struct Eval {
    pub source: String,
    /// What the chunk is called in an error: a file's name, or what `-e` and stdin are called.
    pub chunk_name: String,
    pub call: Call,
}

/// A script that is running, and the plugin it runs as.
struct Evaluating {
    source: PluginSource,
    /// Set while the script waits.
    run: Option<u64>,
}

/// How long the person is not told again that a plugin failed to load with the same error:
/// each save of a file that is still broken loads it again, and one notice says it.
pub const LOAD_ERROR_RETELL: Duration = Duration::from_mins(10);

/// How many plugins of [`Layer::Ephemeral`] run at once.
pub const MOST_EPHEMERAL: usize = 16;

/// A plugin to run for a while: until its owner pane closes for good, until a time, both, or
/// until it is stopped.
#[derive(Clone, Debug, PartialEq)]
pub struct Ephemeral {
    pub source: PluginSource,
    pub owner_pane: Option<String>,
    /// On the wall clock.
    pub expires_at_ms: Option<u64>,
}

/// Why [`Runtime::load_ephemeral`] loaded nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum EphemeralRefused {
    /// The source is of another layer.
    NotEphemeral,
    /// A plugin of this layer has the name.
    NameTaken(Layer),
    Full,
    UnknownPane(String),
    /// Every plugin that is not built in is turned off.
    UserOff,
    NotLoaded(LoadOutcome),
}

/// Why Lua given to a daemon does not run while its plugins that are not built in are off.
const USER_OFF: &str = "Plugins that are not built in are turned off on this daemon, by `zeno \
                        plugin disable --all-user` or --no-scripts, and Lua given to it runs as \
                        one. They stay off until the daemon restarts.";

impl EphemeralRefused {
    /// Why `plugin` was not loaded, in sentences for whoever asked.
    pub fn explained(&self, plugin: &PluginId) -> String {
        match self {
            EphemeralRefused::NotEphemeral => {
                format!("`{plugin}` is not an ephemeral plugin, so it is not loaded this way.")
            }
            EphemeralRefused::NameTaken(layer) => format!(
                "A plugin named `{plugin}` is already here ({}), and an ephemeral plugin takes \
                 no other's name. Give it another name.",
                layer.as_str()
            ),
            EphemeralRefused::Full => format!(
                "{MOST_EPHEMERAL} ephemeral plugins run already, which is the most. Stop one \
                 with `zeno plugin stop <name>`; `zeno plugin list` names them."
            ),
            EphemeralRefused::UserOff => USER_OFF.to_string(),
            EphemeralRefused::UnknownPane(pane) => {
                format!(
                    "No pane {pane} is open or can be reopened here, so nothing can end with it."
                )
            }
            EphemeralRefused::NotLoaded(LoadOutcome::Failed { error }) => {
                format!("It did not load: {error}")
            }
            EphemeralRefused::NotLoaded(LoadOutcome::NotLoaded(reason)) => reason.explained(plugin),
            EphemeralRefused::NotLoaded(LoadOutcome::Loaded { .. }) => String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadOutcome {
    Loaded { listeners: usize, timers: usize, actions: usize, commands: usize },
    NotLoaded(NotLoaded),
    Failed { error: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotLoaded {
    /// Its `api` is outside the range this build serves.
    NeedsApi(ApiVersion),
    /// A later layer has a plugin of the same name.
    Shadowed,
    /// `enabled = false` at the root.
    Disabled,
    /// Its stored state was written by a newer build.
    StoreNewer,
    /// `zeno plugin disable` turned it off until the daemon restarts.
    TurnedOff,
    /// Its load had not finished when the daemon before this one stopped, which may be what
    /// stopped it; off until `zeno plugin enable`.
    Unfinished,
    /// A package plugin named like a built-in plugin, whose package's `replaces` in
    /// config.toml does not list that name. The built-in plugin runs in its place.
    NotReplacing,
}

impl NotLoaded {
    pub fn as_str(self) -> &'static str {
        match self {
            NotLoaded::NeedsApi(_) => "needs_api",
            NotLoaded::Shadowed => "shadowed",
            NotLoaded::Disabled => "disabled",
            NotLoaded::StoreNewer => "store_newer",
            NotLoaded::TurnedOff => "turned_off",
            NotLoaded::Unfinished => "unfinished",
            NotLoaded::NotReplacing => "not_replacing",
        }
    }

    /// Why `plugin` is not running, in sentences for a person.
    pub(crate) fn explained(self, plugin: &PluginId) -> String {
        match self {
            NotLoaded::NeedsApi(api) => {
                format!(
                    "It declares API {api}. This Zeno serves {PLUGIN_API_MINIMUM} through \
                     {PLUGIN_API}."
                )
            }
            NotLoaded::Shadowed => "A later layer has a plugin of the same name.".to_string(),
            NotLoaded::Disabled => {
                format!("`enabled = false` under `[plugins.{plugin}]` in config.toml turns it off.")
            }
            NotLoaded::StoreNewer => {
                "A newer Zeno wrote its stored state, and this one leaves it alone.".to_string()
            }
            NotLoaded::TurnedOff => format!(
                "It is turned off until the daemon restarts. `zeno plugin enable {plugin}` \
                 turns it back on."
            ),
            NotLoaded::Unfinished => format!(
                "Its load had not finished when the last daemon stopped, which may be what \
                 stopped it, so it starts off. `zeno plugin enable {plugin}` loads it again."
            ),
            NotLoaded::NotReplacing => format!(
                "It would replace the built-in plugin of its name, and the built-in one runs \
                 instead: {}.",
                not_replacing(plugin)
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Ok,
    /// Loaded, with at least one handler the breaker disabled.
    Degraded,
    /// Stopped for memory.
    Stopped,
    Failed,
    NotLoaded,
    /// Turned off in `config.toml`, or until the daemon restarts.
    Disabled,
}

impl Health {
    pub fn as_str(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded => "degraded",
            Health::Stopped => "stopped",
            Health::Failed => "failed",
            Health::NotLoaded => "not_loaded",
            Health::Disabled => "disabled",
        }
    }
}

/// A handler the breaker disabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisabledHandler {
    pub handler: String,
    pub at: String,
    pub failures: u64,
    pub last_error: String,
}

/// A handler a plugin registered, as `zeno plugin check` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub handler: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginStatus {
    pub plugin: PluginId,
    pub layer: Layer,
    pub version: String,
    pub health: Health,
    /// What is wrong, in a sentence a person can act on.
    pub problem: Option<String>,
    pub listeners: Vec<Registered>,
    pub timers: Vec<Registered>,
    pub actions: Vec<Registered>,
    pub commands: Vec<Registered>,
    pub disabled: Vec<DisabledHandler>,
    pub memory_bytes: usize,
    pub store_bytes: usize,
    /// How many operations the plugin remembers, and how many it lost to make room.
    pub operations: usize,
    pub operations_forgotten: u64,
    pub spawn_active: u32,
    pub spawn_total: u64,
    pub spawn_lines_delivered: u64,
    pub spawn_lines_dropped: u64,
    pub invocations_total: u64,
    pub errors_total: u64,
    pub breaker_trips_total: u64,
    pub slow_handlers_total: u64,
    pub cpu_us_total: u64,
    pub cpu_us_max: u64,
    pub memory_peak_bytes: u64,
    pub exec_active: u32,
    pub exec_total: u64,
    pub exec_failed: u64,
    pub exec_timed_out: u64,
    pub exec_slowest_ms: u64,
    pub intents_called: u64,
    pub intents_refused: u64,
    pub recent_errors: Vec<RecentError>,
    pub shadows: Option<Layer>,
    /// For an ephemeral plugin, the pane it ends with and when it ends, on the wall clock.
    pub owner_pane: Option<String>,
    pub expires_at_ms: Option<u64>,
}

/// Who asked for an action or a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    Omni,
    Key,
    Cli,
    Api,
    Plugin,
    /// A canvas's page, which the person looking at it can answer for.
    Canvas,
    Link,
    /// The pointer resting on a terminal link, which asks for nothing by itself.
    Hover,
}

impl Caller {
    pub fn as_str(self) -> &'static str {
        match self {
            Caller::Omni => "omni",
            Caller::Key => "key",
            Caller::Cli => "cli",
            Caller::Api => "api",
            Caller::Plugin => "plugin",
            Caller::Canvas => "canvas",
            Caller::Link => "link",
            Caller::Hover => "hover",
        }
    }

    /// Whether the call is a person's own gesture at a window: a key, the omni bar or a
    /// clicked link. A canvas's page can call an action with nobody touching anything.
    pub fn is_gesture(self) -> bool {
        matches!(self, Caller::Omni | Caller::Key | Caller::Link)
    }
}

/// How a run of an action or a command stands: finished, or suspended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ran {
    Done(Outcome),
    /// The handler waits for [`Runtime::answer_prompt`] with this prompt's id.
    Asks(Prompt),
    /// The handler waits for the ending of a verb it called with `await`. How the run with
    /// this id goes on is in [`Runtime::take_finished`] once that ending is delivered.
    Waits(u64),
}

impl Ran {
    fn failed(exit: i32, message: impl Into<String>) -> Ran {
        Ran::Done(Outcome::failed(exit, message))
    }
}

/// One invocation of an action or a command.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// An action's arguments by name. A command's come from its argv.
    pub args: JsonMap,
    pub pane: Option<String>,
    /// The pane the caller sits in, by its id.
    pub caller_pane: Option<String>,
    pub tab: Option<ActionTab>,
    pub window: Option<ActionWindow>,
    pub link: Option<PluginLinkClick>,
    /// The text selected in the pane.
    pub selection: Option<String>,
    pub interactive: bool,
    pub caller: Caller,
    pub cwd: Option<String>,
    pub command_pane: Option<String>,
    pub json: bool,
}

impl Call {
    pub fn from(caller: Caller) -> Call {
        Call {
            args: JsonMap::new(),
            pane: None,
            caller_pane: None,
            tab: None,
            window: None,
            link: None,
            selection: None,
            interactive: false,
            caller,
            cwd: None,
            command_pane: None,
            json: false,
        }
    }
}

/// What an action or a command answered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub exit: i32,
    pub json: Option<Json>,
}

impl Outcome {
    fn failed(exit: i32, message: impl Into<String>) -> Outcome {
        Outcome { stderr: message.into(), exit, ..Outcome::default() }
    }

    /// What a script returned: its first value, whatever JSON can say, where a handler's
    /// return is one of the shapes [`Outcome::from_lua`] takes.
    fn of_script(values: &MultiValue) -> Outcome {
        match values.front() {
            None | Some(Value::Nil) => Outcome::default(),
            Some(value) => match lua_to_json(value) {
                Ok(json) => Outcome { json: Some(json), ..Outcome::default() },
                Err(wrong) => {
                    Outcome::failed(1, format!("The script returned what JSON cannot say: {wrong}"))
                }
            },
        }
    }

    fn process_cancelled(reason: &'static str, waiting_for: &str) -> Outcome {
        let (exit, stderr) = if reason == "handoff" {
            (75, HANDING_OVER.to_string())
        } else {
            (1, format!("The plugin stopped while its handler waited for {waiting_for}."))
        };
        Outcome {
            exit,
            stderr,
            json: Some(serde_json::json!({"ok": false, "reason": reason})),
            ..Outcome::default()
        }
    }

    fn from_lua(values: &MultiValue) -> Result<Outcome, String> {
        match values.front() {
            None | Some(Value::Nil) => Ok(Outcome::default()),
            Some(Value::String(text)) => {
                Ok(Outcome { stdout: text.to_string_lossy(), ..Outcome::default() })
            }
            Some(table @ Value::Table(_)) => {
                let Json::Object(mut answer) = lua_to_json(table)? else {
                    return Err(
                        "a list, where { text, stderr, json, exit } was expected".to_string()
                    );
                };
                let exit = match answer.remove("exit") {
                    Some(exit) => exit
                        .as_i64()
                        .and_then(|exit| i32::try_from(exit).ok())
                        .ok_or("an `exit` that is not a whole number")?,
                    None => 0,
                };
                let stdout = match answer.remove("text") {
                    Some(Json::String(text)) => text,
                    Some(_) => return Err("a `text` that is not a string".to_string()),
                    None => String::new(),
                };
                let stderr = match answer.remove("stderr") {
                    Some(Json::String(text)) => text,
                    Some(_) => return Err("a `stderr` that is not a string".to_string()),
                    None => String::new(),
                };
                let json = answer.remove("json");
                if let Some(unknown) = answer.keys().next() {
                    return Err(format!(
                        "`{unknown}`, where only text, stderr, json and exit are read"
                    ));
                }
                Ok(Outcome { stdout, stderr, exit, json })
            }
            Some(other) => Err(format!("a {}", other.type_name())),
        }
    }
}

struct Firing {
    /// The `schedule` call whose timer this is about. One that replaced it starts afresh.
    generation: Option<u64>,
    attempt: u32,
    /// When the handler is tried again after failing, in wall milliseconds.
    retry_at_ms: Option<u64>,
}

struct Loaded {
    lua: Lua,
    shared: Arc<Shared>,
    /// Where the plugin's state is read from and saved to: under its own identity, or under its
    /// name alone while it has yet to take what is kept there.
    kept_as: PluginIdentity,
    /// Why the plugin was stopped while running, if it was.
    stopped: Option<String>,
    /// When the store first became dirty since its last save, on the monotonic clock.
    dirty_since: Option<Duration>,
    /// Durable timers whose handler has failed and is being tried again.
    firing: HashMap<String, Firing>,
    /// Durable timers that are due and cannot be delivered yet: their pane is closed, or the
    /// plugin is turned off for it. Each with the `schedule` call it came from.
    waiting: HashMap<String, Option<u64>>,
    /// Handlers suspended on a prompt or on an intent's ending, oldest first.
    parked: Vec<Parked>,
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

const HANDING_OVER: &str = "Zeno is handing its panes to a newer version. Try again in a moment.";

struct Slot {
    source: PluginSource,
    report: LoadReport,
    loaded: Option<Loaded>,
    link_rule_problem: Option<String>,
}

impl Slot {
    fn is(&self, plugin: &PluginIdentity) -> bool {
        self.source.identity() == *plugin
    }

    fn keeps_under(&self, plugin: &PluginIdentity) -> bool {
        self.loaded.as_ref().is_some_and(|loaded| loaded.kept_as == *plugin)
    }

    /// Whether something addressed to `plugin` is for the copy in this slot.
    fn hears(&self, plugin: &PluginIdentity) -> bool {
        plugin.is_for(&self.source.identity())
    }
}

/// Which of a plugin's handlers a call is, to find its breaker and to name it in the log.
#[derive(Clone)]
enum Handler {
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
}

impl Handler {
    fn breaker<'a>(&self, state: &'a mut plugin::State) -> Option<&'a mut Breaker> {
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
            Self::Ticker { label, at } => (label.clone(), at.clone()),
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

enum Due {
    Ticker {
        slot: usize,
        id: u64,
    },
    Durable {
        slot: usize,
        key: String,
    },
    /// A run of one of the plugin's watches has come due by the clock.
    Watches {
        slot: usize,
    },
    Save {
        slot: usize,
    },
    /// An ephemeral plugin's time is up.
    Expire {
        plugin: PluginId,
    },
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

struct LinkedBatch {
    pane: Arc<Pane>,
    closed: bool,
    settings: Option<Vec<Option<Arc<JsonMap>>>>,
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
                pane.record.last_input_at_ms = live.last_input_at_ms;
            }
            world.panes[position] = Arc::new(pane);
        } else {
            world.panes.push(Arc::new(pane));
        }
    }

    fn settings_for(&self, index: usize) -> Option<&Arc<JsonMap>> {
        self.settings.as_ref()?.get(index)?.as_ref()
    }

    fn is_about(&self, pane: Option<&str>) -> bool {
        pane == Some(self.pane.record.pane.as_str())
    }
}

/// Told the plugin about to load, and none once its load is over.
pub type LoadingMark = Box<dyn FnMut(Option<&PluginId>) + Send>;

#[expect(clippy::struct_excessive_bools, reason = "independent facts about the runtime, one each")]
pub struct Runtime {
    env: Arc<Env>,
    store: Box<dyn PluginStore>,
    slots: Vec<Slot>,
    action_revision: u64,
    /// The id the last prompt was given.
    last_prompt: u64,
    /// The id the last run of an action or a command was given.
    last_run: u64,
    /// Runs a caller was told wait on an intent, until [`Runtime::take_finished`] says how each
    /// went on.
    awaited: BTreeSet<u64>,
    /// How runs that waited on an intent went on, for [`Runtime::take_finished`].
    finished: Vec<(u64, Ran)>,
    group_defaults_revision: u64,
    /// Set while a `config.changed` listener runs.
    reconfiguring: bool,
    shadowed: Vec<LoadReport>,
    /// What [`Runtime::load`] was last given, which every choice of copies is made from.
    sources: Vec<PluginSource>,
    /// The plugins [`Runtime::load_ephemeral`] loaded, which no load replaces or removes.
    ephemeral: Vec<Ephemeral>,
    /// Scripts [`Runtime::start_eval`] started that have yet to end, each a plugin of its own.
    evaluating: Vec<Evaluating>,
    /// The number the last script's plugin was named with.
    last_eval: u64,
    /// When this runtime was made, by its clock.
    started_ms: u64,
    /// A plugin was unloaded outside a load, which the next load brings back.
    place_again: bool,
    /// The budgets in force at the last [`Runtime::load`].
    loaded_under: Limits,
    workstation: bool,
    loaded_as_workstation: bool,
    settings: Settings,
    quiesced: bool,
    /// What arrived while quiesced.
    held: VecDeque<Vec<Observation>>,
    held_pid_exits: Vec<(ProcessId, PidExit)>,
    /// Events plugins emitted, waiting for the handler that is running to return.
    emitted: VecDeque<(PluginId, Observation)>,
    /// The world as watches compare it within one delivery, read when first wanted.
    world: OnceCell<Arc<World>>,
    linked_batch: Option<LinkedBatch>,
    local_fact_reports: Vec<Arc<zeno_api::Pane>>,
    /// What a plugin held when it was unloaded and its save failed, for its next load.
    unsaved: HashMap<PluginIdentity, Stored>,
    /// Heirs that could not yet take what is kept under their name alone, as on a read-only
    /// disk. Each runs on that state and saves it there until a later load takes it, so what it
    /// does meanwhile is what it takes, and the older state there never wins over it.
    taking: HashSet<PluginIdentity>,
    /// Plugins [`Runtime::disable`] turned off, which no load runs until [`Runtime::enable`].
    turned_off: BTreeSet<PluginId>,
    /// Set by [`Runtime::disable_all_user`]: every plugin that is not built in stays off, save
    /// those [`Runtime::enable`] named since.
    user_off: bool,
    user_kept_on: BTreeSet<PluginId>,
    /// Plugins whose load the daemon before this one never finished, off until enabled.
    unfinished: BTreeSet<PluginId>,
    /// Every command a built-in plugin has registered in this runtime, by name, kept after that
    /// plugin is turned off or replaced, so a package still needs `replaces` to take one, and
    /// those the daemon claims for its built-in plugins before any has loaded.
    builtin_commands: BTreeMap<String, PluginId>,
    /// Told the plugin about to load, and none once it has, so a daemon can keep that on disk.
    loading_mark: Option<LoadingMark>,
    /// Plugins that stopped doing some or all of their work since the daemon last asked.
    stopped: Vec<Stopped>,
    /// What each plugin was last told stopped about, until it next loads: a load error, or
    /// empty for something that stopped while it ran. Each is told once per plugin per load.
    told_stopped: HashMap<PluginId, String>,
    /// When the person was last told of each load error, by plugin and error, on the wall clock.
    told_load_errors: HashMap<(PluginId, String), u64>,
}

/// A plugin that stopped doing some or all of its work (`docs/lua-plugins.md`, section 7.3), for
/// the daemon to tell the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub plugin: PluginId,
    pub layer: Layer,
    /// What stopped, as a heading: "a listener stopped", "it did not load".
    pub what: String,
    /// Which handler and how it failed, or the error.
    pub detail: String,
    /// What the person loses, the manifest's `impact` line.
    pub impact: String,
    /// What the person can do about it, where that is not to fix the plugin and reload it.
    pub remedy: Option<String>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("plugins", &self.slots.iter().map(|slot| slot.source.id()).collect::<Vec<_>>())
            .field("quiesced", &self.quiesced)
            .finish_non_exhaustive()
    }
}

fn fields<const N: usize>(pairs: [(&str, String); N]) -> BTreeMap<String, String> {
    pairs.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

/// An error as one line a person can read: Lua's own message, without the traceback `mlua`
/// appends and without its wrapping.
pub(crate) fn describe(error: &mlua::Error) -> String {
    match error {
        mlua::Error::CallbackError { cause, .. } => describe(cause),
        mlua::Error::MemoryError(_) => "not enough memory".to_string(),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        other => {
            let text = other.to_string();
            let text = text.strip_prefix("runtime error: ").unwrap_or(&text);
            let text = text.split("\nstack traceback:").next().unwrap_or(text).trim_end();
            if text.ends_with("(method 'type')") {
                return format!("{text}: the method that types a line is `pane:type_line`");
            }
            text.to_string()
        }
    }
}

fn is_memory_error(error: &mlua::Error) -> bool {
    match error {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::CallbackError { cause, .. } => is_memory_error(cause),
        other => other.to_string().contains("not enough memory"),
    }
}

impl Runtime {
    pub fn new(
        host: Box<dyn Host>,
        clock: Arc<dyn Clock>,
        store: Box<dyn PluginStore>,
        limits: Limits,
    ) -> Runtime {
        // Here, or the first handler to look at a pane is charged for it and can be reported as slow.
        zeno_api::json::load_schema();
        // A window can still show a question from before a restart, so the ids go on from where
        // any earlier runtime's could have got to rather than starting again.
        let last_prompt = clock.now_ms() << 12;
        let started_ms = clock.now_ms();
        Runtime {
            loaded_under: limits.clone(),
            workstation: true,
            loaded_as_workstation: true,
            env: Arc::new(Env::new(host, clock, limits)),
            store,
            slots: Vec::new(),
            action_revision: 0,
            last_prompt,
            last_run: 0,
            awaited: BTreeSet::new(),
            finished: Vec::new(),
            group_defaults_revision: 0,
            reconfiguring: false,
            shadowed: Vec::new(),
            sources: Vec::new(),
            ephemeral: Vec::new(),
            evaluating: Vec::new(),
            last_eval: 0,
            started_ms,
            place_again: false,
            settings: Settings::default(),
            quiesced: false,
            held: VecDeque::new(),
            held_pid_exits: Vec::new(),
            emitted: VecDeque::new(),
            world: OnceCell::new(),
            linked_batch: None,
            local_fact_reports: Vec::new(),
            unsaved: HashMap::new(),
            taking: HashSet::new(),
            turned_off: BTreeSet::new(),
            user_off: false,
            user_kept_on: BTreeSet::new(),
            unfinished: BTreeSet::new(),
            builtin_commands: BTreeMap::new(),
            loading_mark: None,
            stopped: Vec::new(),
            told_stopped: HashMap::new(),
            told_load_errors: HashMap::new(),
        }
    }

    /// Has `mark` told the plugin about to load, and none once its load is over, so that a
    /// plugin whose load kills the process can be named by the next one.
    pub fn set_loading_mark(&mut self, mark: LoadingMark) {
        self.loading_mark = Some(mark);
    }

    /// Claims commands for the built-in plugins named with them, as if each had registered its
    /// own: a built-in plugin that never loads registers nothing, and its commands are still not a
    /// package's to take without `replaces`.
    pub fn claim_builtin_commands(
        &mut self,
        commands: impl IntoIterator<Item = (String, PluginId)>,
    ) {
        self.builtin_commands.extend(commands);
    }

    /// Keeps `plugin` from loading until [`Runtime::enable`], as [`Runtime::disable`] does for a
    /// plugin this runtime has not loaded yet.
    pub fn leave_turned_off(&mut self, plugin: PluginId) {
        self.turned_off.insert(plugin);
    }

    /// Keeps `plugin` from loading until [`Runtime::enable`]: its load did not finish in the
    /// process before this one.
    pub fn leave_unfinished_off(&mut self, plugin: PluginId) {
        self.unfinished.insert(plugin);
    }

    /// Replaces the budgets every plugin runs under. Instruction budgets apply from the next
    /// handler. A Lua state's memory limit is set as it is made, so the next [`Runtime::load`]
    /// loads every plugin again.
    pub fn set_limits(&mut self, limits: Limits) {
        self.env.set_limits(limits);
    }

    pub fn limits(&self) -> Limits {
        self.env.limits()
    }

    /// Sends every record the runtime writes to a list a test reads, instead of the run log.
    pub fn capture_log(&mut self) -> Captured {
        self.env.capture()
    }

    #[cfg(test)]
    pub(crate) fn reference_lua(&self) -> Option<&Lua> {
        self.slots.first()?.loaded.as_ref().map(|plugin| &plugin.lua)
    }

    /// Replaces the loaded set with `sources`, in layering order. A plugin that runs and whose
    /// files are the same is left running, and takes its settings as [`Runtime::configure`] gives
    /// them. Each other plugin loads or is reported; one that fails leaves the others loaded.
    pub fn load(&mut self, sources: &[PluginSource], settings: &Settings) -> Vec<LoadReport> {
        let limits = self.env.limits();
        let role_changed = std::mem::replace(&mut self.loaded_as_workstation, self.workstation)
            != self.workstation;
        let load_all =
            std::mem::replace(&mut self.loaded_under, limits.clone()) != limits || role_changed;
        if load_all
            || std::mem::take(&mut self.place_again)
            || self.sources != sources
            || self
                .slots
                .iter()
                .any(|slot| matches!(slot.report.outcome, LoadOutcome::Failed { .. }))
        {
            self.place_new(sources, settings, load_all);
        }
        self.configure(settings);
        let listed = self.slots.iter().filter(|slot| !self.evaluates(&slot.source));
        self.shadowed.iter().cloned().chain(listed.map(|slot| slot.report.clone())).collect()
    }

    /// Loads what of `sources` does not run yet, or all of it, with `settings`. A plugin left
    /// running keeps the settings it had, for [`Runtime::configure`] to compare.
    fn place_new(&mut self, sources: &[PluginSource], settings: &Settings, load_all: bool) {
        if load_all {
            for index in 0..self.slots.len() {
                self.unload(index);
            }
        }
        // One that failed is tried again: what made it fail may be what changed.
        self.slots.retain(|slot| slot.loaded.is_some());
        self.sources = sources.to_vec();
        // A plugin that arrives under an ephemeral one's name takes it: an ephemeral plugin
        // stands in for no other.
        let taken: Vec<PluginId> = self
            .ephemeral
            .iter()
            .map(|ephemeral| ephemeral.source.id().clone())
            .filter(|id| sources.iter().any(|source| source.id() == id))
            .collect();
        for plugin in taken {
            self.end_ephemeral(&plugin, "plugin.ephemeral.stopped", "shadowed");
        }
        let (chosen, _) = self.choose();
        for (source, _) in &chosen {
            if !self.slots.iter().any(|slot| slot.source == *source) {
                let name = source.id().as_str();
                match settings.plugins.get(name) {
                    Some(new) => self.settings.plugins.insert(name.to_string(), new.clone()),
                    None => self.settings.plugins.remove(name),
                };
            }
        }
        self.settings.pane_placements.clone_from(&settings.pane_placements);
        for slot in &self.slots {
            if let Some(loaded) = &slot.loaded {
                let mut state = loaded.shared.state();
                state.settings.pane_placements.clone_from(&settings.pane_placements);
            }
        }
        self.place();
        for report in &self.shadowed {
            let (reason, check) = match report.outcome {
                LoadOutcome::NotLoaded(NotLoaded::NotReplacing) => {
                    (NotLoaded::NotReplacing, not_replacing(&report.plugin))
                }
                LoadOutcome::NotLoaded(NotLoaded::TurnedOff) => (
                    NotLoaded::TurnedOff,
                    "every plugin that is not built in is off; the built-in one runs".to_string(),
                ),
                _ => (
                    NotLoaded::Shadowed,
                    "a later layer holds a plugin of the same name, which replaced it".to_string(),
                ),
            };
            self.env.log(
                LogLevel::Warn,
                "plugin.not_loaded",
                fields([
                    ("plugin", report.plugin.to_string()),
                    ("source", report.layer.as_str().to_string()),
                    ("reason", reason.as_str().to_string()),
                    ("impact", "this copy of the plugin does not run".to_string()),
                    ("check", check),
                ]),
            );
        }
    }

    /// Which copy of each plugin runs: the latest layer's that may replace the one before it.
    /// A copy turned off because every plugin that is not built in is off replaces nothing, so
    /// a built-in plugin it would shadow runs; one turned off by name turns off every copy.
    fn choose(&self) -> (Vec<(PluginSource, Option<Layer>)>, Vec<LoadReport>) {
        let mut ordered: Vec<&PluginSource> = self.sources.iter().collect();
        ordered.sort_by_key(|source| source.layer);
        let report = |source: &PluginSource, why, shadows| LoadReport {
            plugin: source.id().clone(),
            layer: source.layer,
            version: source.manifest.version.clone(),
            outcome: LoadOutcome::NotLoaded(why),
            shadows,
        };
        let mut shadowed = Vec::new();
        let mut chosen: Vec<(&PluginSource, Option<Layer>)> = Vec::new();
        for source in ordered {
            let user_off = self.user_off
                && source.layer != Layer::Builtin
                && !self.user_kept_on.contains(source.id());
            match chosen.iter_mut().find(|(earlier, _)| earlier.id() == source.id()) {
                Some(_) if user_off => shadowed.push(report(source, NotLoaded::TurnedOff, None)),
                Some(kept) if !source.may_replace(kept.0) => {
                    shadowed.push(report(source, NotLoaded::NotReplacing, None));
                }
                Some(replaced) => {
                    shadowed.push(report(replaced.0, NotLoaded::Shadowed, replaced.1));
                    *replaced = (source, Some(replaced.0.layer));
                }
                None => chosen.push((source, None)),
            }
        }
        // A later layer's plugin takes the place of the one it replaced, so it is put where
        // its own layer runs.
        chosen.sort_by_key(|(source, _)| source.layer);
        let ephemeral = self
            .ephemeral
            .iter()
            .map(|ephemeral| &ephemeral.source)
            .chain(self.evaluating.iter().map(|evaluating| &evaluating.source))
            .map(|source| (source, None));
        let chosen = chosen
            .into_iter()
            .chain(ephemeral)
            .map(|(source, shadows)| (source.clone(), shadows))
            .collect();
        (chosen, shadowed)
    }

    /// Puts the chosen copy of each plugin in its slot. A slot that holds the copy chosen, file
    /// for file, is kept as it runs; any other is unloaded before the copy that replaces it loads,
    /// since an edited plugin's two copies share a store.
    fn place(&mut self) {
        let (chosen, shadowed) = self.choose();
        self.shadowed = shadowed;
        let place_of = |slot: &Slot| chosen.iter().position(|(source, _)| *source == slot.source);
        for index in 0..self.slots.len() {
            if place_of(&self.slots[index]).is_none() {
                self.unload(index);
            }
        }
        self.slots.retain(|slot| place_of(slot).is_some());
        let order: Vec<_> = chosen.iter().map(|(source, _)| source.id().clone()).collect();
        self.env.host().set_plugin_order(&order);
        // Those kept stay in their slots meanwhile, since what they store counts against what one
        // that loads may.
        for (source, shadows) in &chosen {
            if let Some(slot) = self.slots.iter_mut().find(|slot| slot.source == *source) {
                slot.report.shadows = *shadows;
            } else {
                let slot = self.load_one(source.clone(), *shadows);
                self.slots.push(slot);
            }
        }
        self.slots.sort_by_key(place_of);
        self.deliver_deferred_endings();
        self.settle();
    }

    /// Loads a plugin for a while, beside what [`Runtime::load`] was given and untouched by it.
    /// It is kept in memory only: nothing of it is saved, exported or loaded again by a later
    /// runtime.
    pub fn load_ephemeral(&mut self, ephemeral: Ephemeral) -> Result<LoadReport, EphemeralRefused> {
        let id = ephemeral.source.id().clone();
        if ephemeral.source.layer != Layer::Ephemeral {
            return Err(EphemeralRefused::NotEphemeral);
        }
        let named = |source: &PluginSource| (source.id() == &id).then_some(source.layer);
        let taken = self
            .sources
            .iter()
            .find_map(named)
            .or_else(|| self.slots.iter().find_map(|slot| named(&slot.source)));
        if let Some(layer) = taken {
            return Err(EphemeralRefused::NameTaken(layer));
        }
        if self.user_off {
            return Err(EphemeralRefused::UserOff);
        }
        if self.ephemeral.len() >= MOST_EPHEMERAL {
            return Err(EphemeralRefused::Full);
        }
        if let Some(pane) = &ephemeral.owner_pane {
            let world = self.env.host().world();
            if !world.knows_pane(pane) {
                return Err(EphemeralRefused::UnknownPane(pane.clone()));
            }
        }
        let (owner_pane, expires_at_ms) = (ephemeral.owner_pane.clone(), ephemeral.expires_at_ms);
        self.ephemeral.push(ephemeral);
        self.place();
        let report = self
            .slots
            .iter()
            .find(|slot| slot.source.layer == Layer::Ephemeral && slot.source.id() == &id)
            .map(|slot| slot.report.clone());
        match report {
            Some(report) if matches!(report.outcome, LoadOutcome::Loaded { .. }) => {
                self.env.log(
                    LogLevel::Info,
                    "plugin.ephemeral.loaded",
                    fields([
                        ("plugin", id.to_string()),
                        ("owner_pane", owner_pane.unwrap_or_default()),
                        (
                            "expires_at_ms",
                            expires_at_ms.map(|at| at.to_string()).unwrap_or_default(),
                        ),
                    ]),
                );
                Ok(report)
            }
            report => {
                self.ephemeral.retain(|ephemeral| ephemeral.source.id() != &id);
                self.place();
                let outcome = report.map_or(
                    LoadOutcome::Failed { error: "the runtime kept no place for it".to_string() },
                    |report| report.outcome,
                );
                Err(EphemeralRefused::NotLoaded(outcome))
            }
        }
    }

    /// Runs a chunk once, as a plugin of its own that no list shows and that is gone when the
    /// chunk ends. The chunk may wait as an action's handler may: [`Ran::Waits`] names the run
    /// [`Runtime::take_finished`] tells the end of, and [`Runtime::cancel_run`] ends it sooner.
    /// What it printed is the outcome's `stdout`, and what it returned the outcome's `json`.
    pub fn start_eval(&mut self, eval: &Eval) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        if self.user_off {
            return Ran::failed(1, USER_OFF);
        }
        let Some(source) = self.eval_plugin() else {
            return Ran::failed(1, "No plugin could be made to run the script as.");
        };
        let id = source.id().clone();
        self.evaluating.push(Evaluating { source: source.clone(), run: None });
        self.place();
        let index = self.slots.iter().position(|slot| slot.source == source);
        let chunk = index.and_then(|index| self.slots[index].loaded.as_ref()).map(|loaded| {
            loaded.shared.collect_prints();
            let name = format!("@{}", eval.chunk_name);
            loaded.lua.load(&eval.source).set_name(name).into_function()
        });
        let mut ran = match (index, chunk) {
            (Some(index), Some(Ok(chunk))) => {
                let name = eval.chunk_name.clone();
                let args = JsonMap::new();
                let ran =
                    self.start(index, Handler::Eval, &chunk, &name, &eval.call, &args, None, false);
                self.settle();
                ran
            }
            (_, Some(Err(error))) => Ran::failed(1, describe(&error)),
            _ => Ran::failed(1, "The plugin the script runs as did not load."),
        };
        match &mut ran {
            Ran::Waits(run) => {
                if let Some(evaluating) =
                    self.evaluating.iter_mut().find(|evaluating| evaluating.source.id() == &id)
                {
                    evaluating.run = Some(*run);
                }
            }
            Ran::Done(outcome) => self.end_evaluating(&id, outcome),
            Ran::Asks(_) => {}
        }
        ran
    }

    /// Ends a script that waits, killing the process it waits on. None when no script has the
    /// run, as when it ended meanwhile.
    pub fn cancel_run(&mut self, run: u64, why: &str) -> Option<Outcome> {
        let evaluating = self.evaluating.iter().find(|evaluating| evaluating.run == Some(run))?;
        let id = evaluating.source.id().clone();
        self.drop_waiting(run);
        self.finished.retain(|(finished, _)| *finished != run);
        let mut outcome = Outcome::failed(1, why);
        self.end_evaluating(&id, &mut outcome);
        Some(outcome)
    }

    /// The plugin the next script runs as: of the ephemeral layer, with nothing in it.
    fn eval_plugin(&mut self) -> Option<PluginSource> {
        loop {
            self.last_eval += 1;
            // The start time keeps a name from repeating in the next daemon, where an operation
            // a script named would otherwise meet one an earlier script left.
            let name = format!("lua_eval_{}_{}", self.started_ms, self.last_eval);
            let taken = self.sources.iter().any(|source| source.id().as_str() == name)
                || self.slots.iter().any(|slot| slot.source.id().as_str() == name);
            if !taken {
                let manifest = format!("name = \"{name}\"\napi = \"{PLUGIN_API}\"\n");
                return PluginSource::in_memory(&manifest, &[("init.lua", "")], Layer::Ephemeral)
                    .ok();
            }
        }
    }

    fn evaluates(&self, source: &PluginSource) -> bool {
        self.evaluating.iter().any(|evaluating| evaluating.source == *source)
    }

    fn end_eval(&mut self, run: u64, outcome: &mut Outcome) {
        let ended = self.evaluating.iter().find(|evaluating| evaluating.run == Some(run));
        if let Some(id) = ended.map(|evaluating| evaluating.source.id().clone()) {
            self.end_evaluating(&id, outcome);
        }
    }

    /// Gives a script's outcome what it printed, and unloads the plugin it ran as.
    fn end_evaluating(&mut self, plugin: &PluginId, outcome: &mut Outcome) {
        let Some(at) = self.evaluating.iter().position(|kept| kept.source.id() == plugin) else {
            return;
        };
        let source = self.evaluating.remove(at).source;
        if let Some(index) = self.slots.iter().position(|slot| slot.source == source) {
            if let Some(loaded) = &self.slots[index].loaded {
                outcome.stdout = loaded.shared.take_printed();
            }
            self.unload(index);
            self.slots.remove(index);
            let order: Vec<_> = self.slots.iter().map(|slot| slot.source.id().clone()).collect();
            self.env.host().set_plugin_order(&order);
        }
    }

    pub fn is_ephemeral(&self, plugin: &PluginId) -> bool {
        self.ephemeral.iter().any(|ephemeral| ephemeral.source.id() == plugin)
    }

    /// Unloads an ephemeral plugin because somebody asked. False when none has the name.
    pub fn stop_ephemeral(&mut self, plugin: &PluginId) -> bool {
        self.end_ephemeral(plugin, "plugin.ephemeral.stopped", "asked")
    }

    /// Unloads every ephemeral plugin, and names them.
    pub fn stop_all_ephemeral(&mut self) -> Vec<PluginId> {
        let all: Vec<PluginId> =
            self.ephemeral.iter().map(|ephemeral| ephemeral.source.id().clone()).collect();
        for plugin in &all {
            self.stop_ephemeral(plugin);
        }
        all
    }

    fn end_ephemeral_of(&mut self, gone: impl Fn(&str) -> bool) {
        let ended: Vec<PluginId> = self
            .ephemeral
            .iter()
            .filter(|ephemeral| ephemeral.owner_pane.as_deref().is_some_and(&gone))
            .map(|ephemeral| ephemeral.source.id().clone())
            .collect();
        for plugin in ended {
            self.end_ephemeral(&plugin, "plugin.ephemeral.expired", "pane_closed");
        }
    }

    /// Unloads an ephemeral plugin and forgets it. This leaves the other plugins where they
    /// are, so that it can end one while an event is being delivered.
    fn end_ephemeral(&mut self, plugin: &PluginId, event: &str, why: &str) -> bool {
        let Some(at) = self.ephemeral.iter().position(|kept| kept.source.id() == plugin) else {
            return false;
        };
        self.ephemeral.remove(at);
        let slot = self
            .slots
            .iter()
            .position(|slot| slot.source.layer == Layer::Ephemeral && slot.source.id() == plugin);
        if let Some(index) = slot {
            self.unload(index);
            self.slots.remove(index);
            let order: Vec<_> = self.slots.iter().map(|slot| slot.source.id().clone()).collect();
            self.env.host().set_plugin_order(&order);
        }
        self.env.log(
            LogLevel::Info,
            event,
            fields([("plugin", plugin.to_string()), ("why", why.to_string())]),
        );
        true
    }

    /// Unloads one plugin and loads it again from the same source. Its store survives, and
    /// its breakers, in-memory timers and registrations do not.
    pub fn reload(&mut self, plugin: &PluginId) -> Option<LoadReport> {
        let index = self.slots.iter().position(|slot| slot.source.id() == plugin)?;
        self.unload(index);
        let (source, shadows) =
            (self.slots[index].source.clone(), self.slots[index].report.shadows);
        self.slots[index] = self.load_one(source, shadows);
        self.deliver_deferred_endings();
        self.settle();
        Some(self.slots[index].report.clone())
    }

    /// Turns a plugin off until this runtime ends: it is unloaded, its store saved, and no load
    /// or reload runs it until [`Runtime::enable`]. None when no plugin has the name.
    pub fn disable(&mut self, plugin: &PluginId) -> Option<LoadReport> {
        let index = self.slots.iter().position(|slot| slot.source.id() == plugin)?;
        self.turned_off.insert(plugin.clone());
        self.user_kept_on.remove(plugin);
        Some(self.turn_off(index))
    }

    /// Turns off every plugin that is not built in, as [`Runtime::disable`] does, and every one
    /// a later load brings: what keeps a broken `init.lua` out of the way while the shipped
    /// behavior goes on.
    pub fn disable_all_user(&mut self) -> Vec<LoadReport> {
        self.user_off = true;
        self.user_kept_on.clear();
        self.stop_all_ephemeral();
        let users: Vec<usize> = (0..self.slots.len())
            .filter(|index| self.slots[*index].source.layer != Layer::Builtin)
            .collect();
        let reports = users.into_iter().map(|index| self.turn_off(index)).collect();
        // A built-in plugin a turned-off copy shadowed runs in its place.
        self.place();
        reports
    }

    pub fn is_loaded(&self, plugin: &PluginId) -> bool {
        self.slots.iter().any(|slot| slot.source.id() == plugin && slot.loaded.is_some())
    }

    /// Whether a plugin that is not built in runs although every other one is off.
    pub fn keeps_on(&self, plugin: &PluginId) -> bool {
        self.user_kept_on.contains(plugin)
    }

    /// Has the next load run `plugin` from its own layer although every plugin that is not built
    /// in is off.
    pub fn keep_on(&mut self, plugin: &PluginId) {
        self.user_kept_on.insert(plugin.clone());
    }

    /// Turns a plugin back on and loads it. None when no plugin has the name.
    pub fn enable(&mut self, plugin: &PluginId) -> Option<LoadReport> {
        if !self.slots.iter().any(|slot| slot.source.id() == plugin) {
            return None;
        }
        self.turned_off.remove(plugin);
        self.unfinished.remove(plugin);
        if self.user_off
            && self
                .sources
                .iter()
                .any(|source| source.id() == plugin && source.layer != Layer::Builtin)
        {
            self.user_kept_on.insert(plugin.clone());
            // Its own copy takes back the place a built-in one held while it was off.
            self.place();
        }
        let index = self.slots.iter().position(|slot| slot.source.id() == plugin)?;
        if self.slots[index].loaded.is_none() {
            let (source, shadows) =
                (self.slots[index].source.clone(), self.slots[index].report.shadows);
            self.slots[index] = self.load_one(source, shadows);
            self.deliver_deferred_endings();
            self.settle();
        } else if self.is_degraded(index) {
            // What the notice of a stopped plugin tells the person to run: a reload clears the
            // breaker and brings back what stopped.
            return self.reload(plugin);
        }
        Some(self.slots[index].report.clone())
    }

    /// Deletes the stored state of every plugin named `plugin` that is not installed, as a
    /// person does once they have removed a plugin for good, or once a package's copy replaced
    /// another. The installed copies are those given to this runtime, running or not, and
    /// `also_installed`. Refused when one is installed and no other has state to delete.
    pub fn forget(
        &mut self,
        plugin: &PluginId,
        also_installed: &[PluginIdentity],
    ) -> Result<(), String> {
        let mut installed: Vec<PluginIdentity> = (self.sources.iter().map(PluginSource::identity))
            .chain(also_installed.iter().cloned())
            .filter(|identity| identity.name == *plugin)
            .collect();
        // State kept under the name alone goes to an installed copy at its next load (`adopt`),
        // which may not have managed it yet, unless a copy that is no longer installed claimed it.
        let by_name = PluginIdentity::named(plugin.clone());
        let for_installed = self.claim_on(&by_name).is_some_and(|claim| {
            claim.is_empty() || installed.iter().any(|copy| copy.source == claim)
        });
        if for_installed && !installed.is_empty() {
            installed.push(by_name);
        }
        let held = self.unsaved.len();
        self.unsaved.retain(|held, _| held.name != *plugin || installed.contains(held));
        let unsaved_removed = self.unsaved.len() < held;
        let removed = self.store.remove_all_but(plugin, &installed);
        let removed = removed.map_err(|error| error.to_string())? || unsaved_removed;
        if removed || installed.is_empty() {
            return Ok(());
        }
        Err(format!(
            "the plugin `{plugin}` is installed, and its state is what it runs on; remove the \
             plugin first, or turn it off with `zeno plugin disable {plugin}`"
        ))
    }

    /// Gives each of `heirs` what is kept under its name alone, from before Zeno recorded where
    /// a plugin came from: its stored state, with its durable timers, and its operations. Called
    /// before every load, and does nothing for a name that keeps nothing so.
    ///
    /// State there that a copy has run on, because its own taking failed, names that copy in its
    /// `source`, and only that copy takes it. Another heir is a plugin replacing that copy, and
    /// runs on its own store.
    pub fn adopt(&mut self, heirs: &[PluginIdentity]) {
        self.taking.retain(|heir| heirs.contains(heir));
        for heir in heirs.iter().filter(|heir| !heir.source.is_empty()) {
            let by_name = PluginIdentity::named(heir.name.clone());
            self.env.host().adopt(heir);
            let claim = self.claim_on(&by_name);
            if !claim.is_some_and(|claim| claim.is_empty() || claim == heir.source) {
                self.taking.remove(heir);
                continue;
            }
            // Both save first: a copy that ran on the state kept under the name alone saves what
            // it has to be taken, and the heir saves what it had, which the taken state replaces.
            // Each loads again on what it has then.
            for index in 0..self.slots.len() {
                let slot = &self.slots[index];
                if slot.keeps_under(&by_name) || (slot.loaded.is_some() && slot.is(heir)) {
                    self.unload(index);
                    self.place_again = true;
                }
            }
            let carried = self.unsaved.remove(&by_name);
            let adopted = self.store.adopt(heir);
            match (carried, &adopted) {
                (Some(stored), Ok(_)) => drop(self.unsaved.insert(heir.clone(), stored)),
                (Some(stored), Err(_)) => drop(self.unsaved.insert(by_name, stored)),
                (None, Ok(true)) => drop(self.unsaved.remove(heir)),
                (None, _) => {}
            }
            let Err(error) = adopted else {
                self.taking.remove(heir);
                continue;
            };
            // Saved anywhere else, what the heir does would be replaced by the older state once
            // a later load takes it.
            self.taking.insert(heir.clone());
            self.env.log(
                LogLevel::Warn,
                "plugin.store.adopt_failed",
                fields([
                    ("plugin", heir.name.to_string()),
                    ("source", heir.source.clone()),
                    ("error", error.to_string()),
                    (
                        "impact",
                        "the plugin runs on what it stored under an older Zeno, its timers \
                         included, and keeps saving it there, under its name alone, until a later \
                         load can make it the plugin's own"
                            .to_string(),
                    ),
                    (
                        "check",
                        "the disk the daemon's state is on: is it full or read-only?".to_string(),
                    ),
                ]),
            );
        }
    }

    /// The `source` of the copy whose state is kept under `by_name`, empty when no copy has
    /// claimed it, or `None` when nothing is kept there.
    fn claim_on(&self, by_name: &PluginIdentity) -> Option<String> {
        if let Some(slot) = self.slots.iter().find(|slot| slot.keeps_under(by_name)) {
            return Some(slot.source.identity().source);
        }
        if let Some(stored) = self.unsaved.get(by_name) {
            return Some(stored.source.clone());
        }
        match self.store.load(by_name) {
            Ok(found) => found.map(|stored| stored.source),
            Err(error) => {
                self.env.log(
                    LogLevel::Warn,
                    "plugin.store.corrupt",
                    fields([
                        ("plugin", by_name.name.to_string()),
                        ("error", error.to_string()),
                        ("impact", "what an older Zeno kept for the plugin is not taken, unless the heir can read it".to_string()),
                        ("check", "the stored state could not be read; a daemon keeps the unreadable file beside it".to_string()),
                    ]),
                );
                // Left for the heir to try, as a file written before any copy claimed one is.
                Some(String::new())
            }
        }
    }

    /// Whether the plugin in `index` is loaded and stopped, or runs with a handler disabled.
    fn is_degraded(&self, index: usize) -> bool {
        let Some(loaded) = &self.slots[index].loaded else { return false };
        if loaded.stopped.is_some() {
            return true;
        }
        let state = loaded.shared.state();
        state
            .listeners
            .iter()
            .map(|listener| &listener.breaker)
            .chain(state.watches.iter().map(|watch| &watch.breaker))
            .chain(state.actions.iter().map(|action| &action.breaker))
            .chain(state.commands.iter().map(|command| &command.breaker))
            .chain(state.link_loaders.iter().map(|loader| &loader.breaker))
            .chain(state.after_breakers.values())
            .any(Breaker::is_disabled)
    }

    fn is_turned_off(&self, source: &PluginSource) -> bool {
        let id = source.id();
        self.turned_off.contains(id)
            || (self.user_off && source.layer != Layer::Builtin && !self.user_kept_on.contains(id))
    }

    fn turn_off(&mut self, index: usize) -> LoadReport {
        let running = self.slots[index].loaded.is_some();
        self.unload(index);
        let slot = &mut self.slots[index];
        slot.report.outcome = LoadOutcome::NotLoaded(NotLoaded::TurnedOff);
        if running {
            self.env.log(
                LogLevel::Info,
                "plugin.unloaded",
                fields([
                    ("plugin", slot.source.id().to_string()),
                    ("source", slot.source.layer.as_str().to_string()),
                    ("why", "disabled".to_string()),
                ]),
            );
        }
        slot.report.clone()
    }

    /// Takes new settings. Plugins with config listeners, watches or subprocess callbacks
    /// take valid settings in place.
    pub fn configure(&mut self, settings: &Settings) {
        let before = std::mem::replace(&mut self.settings, settings.clone());
        for index in 0..self.slots.len() {
            let id = self.slots[index].source.id().clone();
            let previous = before.plugins.get(id.as_str());
            let current = settings.plugins.get(id.as_str());
            if previous == current {
                if let Some(loaded) = &self.slots[index].loaded {
                    loaded
                        .shared
                        .state()
                        .settings
                        .pane_placements
                        .clone_from(&settings.pane_placements);
                }
                continue;
            }
            let settled = settle(&self.slots[index].source, settings);
            // A watch runs again for a change of settings, so a plugin with one is told.
            let reconfigure = self.slots[index].loaded.as_ref().is_some_and(|loaded| {
                let state = loaded.shared.state();
                let hears = |listener: &plugin::Listener| {
                    listener.pattern.matches(Kind::ConfigChanged.name())
                };
                loaded.stopped.is_none()
                    && (!state.watches.is_empty()
                        || state.listeners.iter().any(hears)
                        || !state.spawns.is_empty()
                        || !state.pid_watches.is_empty()
                        || just_changed_threshold(previous, current))
            });
            match (settled, reconfigure) {
                (Ok(settled), true) if settled.enabled_for(None) => {
                    if let Some(loaded) = &mut self.slots[index].loaded {
                        loaded.shared.state().settings = settled;
                        loaded.waiting.clear();
                    }
                    self.cancel_for_panes_turned_off(index);
                    let now_ms = self.env.clock.now_ms();
                    self.deliver(
                        Observation::new(Kind::ConfigChanged, Subject::None, now_ms)
                            .only_for(&self.slots[index].source.identity()),
                    );
                }
                _ => {
                    self.reload(&id);
                    self.cancel_for_panes_turned_off(index);
                    self.settle();
                }
            }
        }
        self.deliver_deferred_endings();
        if before.pane_placements != settings.pane_placements {
            self.settle();
        }
    }

    /// Tells each plugin the endings its store holds for panes it is now turned on for.
    fn deliver_deferred_endings(&mut self) {
        if self.quiesced {
            return;
        }
        let mut endings = Vec::new();
        for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
            let held = {
                let mut state = loaded.shared.state();
                let state = &mut *state;
                let on = |pane: &str| state.settings.enabled_for(Some(pane));
                if !state.kept.operations().holds_ending_for(on) {
                    continue;
                }
                state.kept.operations_mut().take_held_endings(on)
            };
            // An ending is told at most once (`docs/contracts.md`, section 5.4), so it leaves
            // the file before its listener runs: a daemon killed after the listener must not
            // find it there. One that cannot be saved stays held for the next occasion.
            if !save_now(&self.env, self.store.as_ref(), loaded) {
                let mut state = loaded.shared.state();
                for ending in held {
                    state.kept.operations_mut().hold_ending(ending);
                }
                continue;
            }
            for held in held {
                let mut ending =
                    Observation::new(Kind::IntentEnded, Subject::Pane(held.pane), held.at_ms)
                        .only_for(loaded.shared.identity());
                ending.body = held.body;
                endings.push(ending);
            }
        }
        if !endings.is_empty() {
            self.world.take();
            for ending in endings {
                self.deliver_except(&ending, None, false);
            }
            self.settle();
        }
        self.deliver_banner_answers();
    }

    /// Retries pending answers to tracked posts after a load, restart or settings change.
    /// Linked machines return their answers later (`docs/contracts.md`, section 5.9).
    fn deliver_banner_answers(&mut self) {
        let listening = self.reply_listeners();
        if listening.is_empty() {
            return;
        }
        let mut answers = Vec::new();
        for id in listening {
            let theirs = self.env.host().banner_answers(&id);
            answers.extend(theirs.into_iter().map(|answer| (id.clone(), answer)));
        }
        self.banner_answers_from(None, &answers, true);
        self.env.host().ask_linked_banner_answers();
    }

    /// Retries pending answers after the host restores panes that were unknown at plugin load.
    pub fn ask_banner_answers(&mut self) {
        if !self.quiesced {
            self.world.take();
            self.deliver_banner_answers();
        }
    }

    /// The loaded plugins with a listener for tracked answers.
    fn reply_listeners(&self) -> Vec<PluginIdentity> {
        let loaded = self.slots.iter().filter_map(|slot| slot.loaded.as_ref());
        let listening = loaded.filter(|loaded| {
            let state = loaded.shared.state();
            state.listeners.iter().any(|each| each.pattern.matches(Kind::MsgAnswered.name()))
        });
        listening.map(|loaded| loaded.shared.identity().clone()).collect()
    }

    /// Delivers pending answers to each plugin's tracked posts. A linked machine's answers
    /// carry its name as `home`. This machine's answers use `None`.
    /// `all` says they are every answer `home` holds for these plugins, and then a plugin's marks
    /// for answers `home` no longer holds are dropped. Marks for other homes are left alone.
    pub fn banner_answers_from(
        &mut self,
        home: Option<&str>,
        answers: &[(PluginIdentity, BannerAnswer)],
        all: bool,
    ) {
        let listening = self.reply_listeners();
        let mut waiting = Vec::new();
        for loaded in self.slots.iter().filter_map(|slot| slot.loaded.as_ref()) {
            let id = loaded.shared.identity();
            if !listening.contains(id) {
                continue;
            }
            let mut state = loaded.shared.state();
            let theirs = || {
                let raised = answers.iter().filter(|(plugin, _)| plugin.is_for(id));
                raised.map(|(_, answer)| answer)
            };
            if all {
                let held: Vec<Json> = theirs()
                    .map(|answer| crate::store::banner_mark(&answer.group, answer.entry))
                    .collect();
                state.kept.keep_banner_answers(|mark| {
                    crate::store::banner_mark_home(mark) != home || held.contains(mark)
                });
            }
            let untold = theirs()
                .filter(|answer| !state.kept.banner_answer_told(&answer.group, answer.entry));
            waiting.extend(untold.map(|answer| (id.clone(), answer.clone())));
        }
        if waiting.is_empty() {
            return;
        }
        let now_ms = self.env.clock.now_ms();
        for (id, answer) in waiting {
            self.deliver_except(&crate::host::msg_answered(&id, &answer, now_ms), None, false);
        }
        self.settle();
    }

    /// After a plugin's settings changed: takes back what it has in flight for each pane it is
    /// now turned off for.
    fn cancel_for_panes_turned_off(&mut self, index: usize) {
        let Some(loaded) = &self.slots[index].loaded else { return };
        let id = loaded.shared.identity().clone();
        let (cancelled, spawns, pid_watches): (Vec<_>, Vec<_>, Vec<_>) = {
            let state = loaded.shared.state();
            let off = |pane: Option<&str>| pane.is_some() && !state.settings.enabled_for(pane);
            let in_flight =
                state.kept.operations().iter().filter(|(_, operation)| {
                    operation.in_flight() && off(operation.pane.as_deref())
                });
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
            self.env.host().cancel(&id, &operation);
        }
        for spawn in spawns {
            loaded.shared.stop_spawn(spawn, "disabled");
        }
        for watch in pid_watches {
            loaded.shared.stop_watching_pid(watch);
        }
    }

    /// Drops a plugin's state, saving its store first. A store that cannot be saved is kept
    /// for the plugin's next load, so a reload during a full disk loses nothing.
    fn unload(&mut self, index: usize) {
        self.cancel_plugin_io(index, "cancelled");
        let Some(mut loaded) = self.slots[index].loaded.take() else { return };
        self.env.host().retire_overlays(&loaded.shared.overlay_owner);
        self.env.host().remove_plugin_records(loaded.shared.id());
        {
            let state = loaded.shared.state();
            if !state.actions.is_empty() {
                self.action_revision += 1;
            }
            if state.group_defaults.is_some() {
                self.group_defaults_revision += 1;
            }
        }
        if !loaded.shared.state().kept.is_dirty() {
            return;
        }
        if !save_now(&self.env, self.store.as_ref(), &mut loaded) {
            let state = loaded.shared.state();
            self.unsaved.insert(loaded.kept_as.clone(), state.kept.stored().clone());
        }
    }

    /// Each plugin's state as it is in memory, encoded as its store file is. A handoff sends
    /// this, so that what a failed save left out of the file reaches the successor.
    pub fn export(&self) -> Vec<(PluginIdentity, Vec<u8>)> {
        let unloaded = self.unsaved.iter().map(|(id, stored)| (id.clone(), stored.encode()));
        let kept = self.slots.iter().filter(|slot| slot.source.layer != Layer::Ephemeral);
        let loaded = kept
            .filter_map(|slot| slot.loaded.as_ref())
            .map(|loaded| (loaded.kept_as.clone(), loaded.shared.state().kept.stored().encode()));
        unloaded.chain(loaded).collect()
    }

    fn others_bytes(&self, except: usize) -> usize {
        self.slots
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != except)
            .filter_map(|(_, slot)| slot.loaded.as_ref())
            .map(|loaded| loaded.shared.state().kept.bytes())
            .sum()
    }

    fn load_one(&mut self, source: PluginSource, shadows: Option<Layer>) -> Slot {
        let id = source.id().clone();
        let layer = source.layer;
        let started = self.env.clock.monotonic();
        if let Some(mark) = self.loading_mark.as_mut() {
            mark(Some(&id));
        }
        let mut link_rule_problem = None;
        let outcome = self.try_load(&source, &mut link_rule_problem);
        if let Some(mark) = self.loading_mark.as_mut() {
            mark(None);
        }
        let (outcome, loaded) = match outcome {
            Ok(loaded) => {
                let state = loaded.shared.state();
                if layer == Layer::Builtin {
                    self.builtin_commands.extend(
                        state
                            .commands
                            .iter()
                            .map(|command| (command.spec.name.clone(), id.clone())),
                    );
                }
                if !state.actions.is_empty() {
                    self.action_revision += 1;
                }
                if state.group_defaults.is_some() {
                    self.group_defaults_revision += 1;
                }
                let counts = LoadOutcome::Loaded {
                    listeners: state.listeners.len() + state.watches.len(),
                    timers: state.tickers.len(),
                    actions: state.actions.len(),
                    commands: state.commands.len(),
                };
                self.env.log(
                    LogLevel::Info,
                    "plugin.loaded",
                    fields([
                        ("plugin", id.to_string()),
                        ("source", layer.as_str().to_string()),
                        ("version", source.manifest.version.clone()),
                        ("listeners", state.listeners.len().to_string()),
                        ("timers", state.tickers.len().to_string()),
                        ("actions", state.actions.len().to_string()),
                        ("commands", state.commands.len().to_string()),
                        (
                            "took_ms",
                            self.env
                                .clock
                                .monotonic()
                                .saturating_sub(started)
                                .as_millis()
                                .to_string(),
                        ),
                    ]),
                );
                drop(state);
                self.env.host().begin_overlays(&loaded.shared.overlay_owner);
                self.told_stopped.remove(&id);
                (counts, Some(loaded))
            }
            Err(LoadOutcome::NotLoaded(reason)) => {
                let (impact, check) = not_loaded_because(reason, &source);
                if let NotLoaded::NeedsApi(api) = reason {
                    self.note_needs_api(&source, api);
                }
                self.env.log(
                    if matches!(reason, NotLoaded::Disabled | NotLoaded::TurnedOff) {
                        LogLevel::Info
                    } else {
                        LogLevel::Warn
                    },
                    "plugin.not_loaded",
                    fields([
                        ("plugin", id.to_string()),
                        ("source", layer.as_str().to_string()),
                        ("reason", reason.as_str().to_string()),
                        ("impact", impact.to_string()),
                        ("check", check),
                    ]),
                );
                (LoadOutcome::NotLoaded(reason), None)
            }
            Err(failed) => {
                self.load_failed(&source, &failed);
                (failed, None)
            }
        };
        let report = LoadReport {
            plugin: id,
            layer,
            version: source.manifest.version.clone(),
            outcome,
            shadows,
        };
        Slot { source, report, loaded, link_rule_problem }
    }

    /// The state `plugin` loads on, and where it is kept.
    fn kept_for(&self, plugin: &PluginIdentity) -> Result<(PluginIdentity, Kept), LoadOutcome> {
        if plugin.source == Layer::Ephemeral.as_str() {
            return Ok((plugin.clone(), Kept::new(Stored::empty(plugin))));
        }
        let kept_as = if self.taking.contains(plugin) {
            PluginIdentity::named(plugin.name.clone())
        } else {
            plugin.clone()
        };
        // Left in place until the load succeeds, so that a failed load does not lose it.
        let carried = self.unsaved.get(&kept_as).cloned();
        let unsaved = carried.is_some();
        let found = carried.map_or_else(|| self.store.load(&kept_as), |stored| Ok(Some(stored)));
        let mut stored = match found {
            Ok(Some(stored)) => stored,
            Ok(None) => Stored::empty(plugin),
            Err(StoreError::Newer { .. }) => {
                return Err(LoadOutcome::NotLoaded(NotLoaded::StoreNewer));
            }
            Err(error) => {
                self.env.log(
                    LogLevel::Warn,
                    "plugin.store.corrupt",
                    fields([
                        ("plugin", plugin.name.to_string()),
                        ("error", error.to_string()),
                        ("impact", "the plugin starts with nothing remembered".to_string()),
                        ("check", "the stored state could not be read; a daemon keeps the unreadable file beside it".to_string()),
                    ]),
                );
                Stored::empty(plugin)
            }
        };
        let adopted = stored.source != plugin.source;
        stored.source.clone_from(&plugin.source);
        let mut kept = Kept::new(stored);
        if unsaved || adopted {
            kept.mark_dirty();
        }
        Ok((kept_as, kept))
    }

    fn try_load(
        &mut self,
        source: &PluginSource,
        link_rule_problem: &mut Option<String>,
    ) -> Result<Loaded, LoadOutcome> {
        let failed = |error: String| LoadOutcome::Failed { error };
        let id = source.id();
        if self.is_turned_off(source) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::TurnedOff));
        }
        if self.unfinished.contains(id) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::Unfinished));
        }
        let settled = settle(source, &self.settings).map_err(failed)?;
        if !settled.enabled_for(None) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::Disabled));
        }
        let api = source.manifest.api;
        if !(PLUGIN_API_MINIMUM..=PLUGIN_API).contains(&api) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::NeedsApi(api)));
        }
        let identity = source.identity();
        let (kept_as, kept) = self.kept_for(&identity)?;
        let restored_at_ms = self.env.clock.now_ms();
        let persisted = kept.stored().records.clone();
        let shared = Arc::new(Shared::new(
            Arc::clone(&self.env),
            source.clone(),
            kept,
            settled,
            self.workstation,
        ));
        let lua = plugin::new_state(&shared).map_err(|error| failed(describe(&error)))?;
        for record in persisted {
            // Published again before any of the plugin's code runs, so a client that joins
            // after a restart sees the records an earlier one did.
            let _ = self.env.host().restore_record(
                id,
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

        let (limits, others_bytes) = (self.env.limits(), self.others_bytes(usize::MAX));
        let (instructions, cpu) = (limits.init_instructions, limits.load_cpu);
        shared.begin(Phase::Loading, instructions, cpu, others_bytes, HandlerWorld::Unread, None);
        let init = source.files.get("init.lua").map(String::as_str).unwrap_or_default();
        let ran = lua.load(init).set_name("@init.lua").set_mode(ChunkMode::Text).exec();
        let checked = {
            let mut state = shared.state();
            state.counters.observe_memory(lua.used_memory());
            state.phase = Phase::Idle;
            state.emitted.clear();
            let overrun = state.budget.failure(|| "init.lua".to_string());
            match (ran, overrun) {
                (_, Some((_, detail))) => Err(detail),
                (Err(error), None) => {
                    let detail = describe(&error);
                    *link_rule_problem =
                        state.link_rule_problem.take().filter(|problem| detail.contains(problem));
                    Err(detail)
                }
                (Ok(()), None) if state.out_of_memory => {
                    Err("init.lua ran past its budget".to_string())
                }
                (Ok(()), None) => {
                    crate::link_rule::resolve_actions(&mut state).inspect_err(|problem| {
                        *link_rule_problem = Some(problem.clone());
                    })
                }
            }
        };
        if let Err(problem) = checked {
            shared.cancel_execs();
            shared.cancel_spawns("load_failed");
            shared.cancel_pid_watches();
            self.env.host().remove_plugin_records(id);
            return Err(failed(problem));
        }
        self.unsaved.remove(&kept_as);
        let mut loaded = Loaded {
            lua,
            shared,
            kept_as,
            stopped: None,
            dirty_since: None,
            firing: HashMap::new(),
            waiting: HashMap::new(),
            parked: Vec::new(),
        };
        self.read_back_in_flight(&identity, &loaded);
        if std::mem::take(&mut loaded.shared.state().save_now) {
            save_now(&self.env, self.store.as_ref(), &mut loaded);
        }
        // What init.lua wrote, or what was carried over unsaved, is saved within the second.
        if loaded.shared.state().kept.is_dirty() {
            loaded.dirty_since = Some(self.env.clock.monotonic());
        }
        Ok(loaded)
    }

    /// What a load does about the tries its plugin remembers in flight: each is read back from
    /// the daemon, and one that ended while nothing was running is recorded with no
    /// `intent.ended`. Then every watch is owed a run for everything it is for.
    fn read_back_in_flight(&self, id: &PluginIdentity, loaded: &Loaded) {
        let in_flight = loaded.shared.state().kept.operations().in_flight();
        let now_ms = self.env.clock.now_ms();
        for operation in in_flight {
            let bound = self.env.host().read(id, &operation);
            let mut state = loaded.shared.state();
            state.kept.operations_mut().reconcile(&operation, bound.as_ref(), now_ms);
        }
        if loaded.shared.state().watches.is_empty() {
            return;
        }
        let world = self.env.host().world();
        for watch in &mut loaded.shared.state().watches {
            watch.mark_all(&world);
        }
    }

    pub fn overlay_notice(
        &mut self,
        identity: &zeno_core::overlay::Identity,
        notice: zeno_core::overlay::Notice,
    ) {
        use zeno_core::overlay::{Feedback, Notice, Signal};

        let Some(shared) = self
            .slots
            .iter()
            .filter_map(|slot| slot.loaded.as_ref())
            .find(|loaded| {
                loaded.stopped.is_none() && &loaded.shared.overlay_owner.identity == identity
            })
            .map(|loaded| Arc::clone(&loaded.shared))
        else {
            return;
        };
        let now_ms = self.env.clock.now_ms();
        let mut observation = match &notice {
            Notice::Overlay(_) => Observation::new(Kind::UiFeedback, Subject::None, now_ms),
            Notice::Resync => Observation::new(Kind::Resync, Subject::None, now_ms),
        }
        .only_for(shared.identity());
        observation.body = notice.to_json().as_object().cloned().unwrap_or_default();
        shared.state().hearing = match &notice {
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
            let resynced = self.run_listeners(vec![observation]);
            shared.state().hearing = plugin::Hearing::Other;
            if let Some(resynced) = resynced {
                self.finish_delivery(resynced);
            }
            return;
        };

        shared.state().overlay_submission =
            Some(plugin::OverlaySubmission { key, generation, id: submission });
        self.world.take();
        let delivered = self.deliver_now(&observation);
        shared.state().hearing = plugin::Hearing::Other;
        let pending = shared.state().overlay_submission.take();
        if let Some(submission) = pending {
            let refused =
                (delivered.ran == 0).then(|| "no listener received the submission".to_string());
            self.env.host().acknowledge_overlay(
                &shared.overlay_owner,
                submission.generation,
                &submission.id,
                refused,
            );
        }
        self.settle();
    }

    /// Runs every listener the observation is for, in layering order then registration order,
    /// and then the watches it calls for.
    pub fn deliver(&mut self, observation: Observation) {
        self.deliver_batch(vec![observation]);
    }

    /// Takes what one change produced as one delivery: the listeners of each observation run in
    /// order, and then each watch runs once for each pane any of them called for.
    pub fn deliver_batch(&mut self, observations: Vec<Observation>) {
        if let Some(resynced) = self.run_listeners(observations) {
            self.finish_delivery(resynced);
        }
    }

    /// Runs the listeners of each observation, and says whether one was a resync. None when
    /// the runtime is quiesced and holds them for later.
    fn run_listeners(&mut self, observations: Vec<Observation>) -> Option<bool> {
        if self.quiesced {
            self.held.push_back(observations);
            return None;
        }
        self.world.take();
        self.linked_batch = self.prepare_linked_batch(&observations);
        for report in observations.iter().filter_map(|event| event.pane_after.as_ref()) {
            if !self.local_fact_reports.last().is_some_and(|last| Arc::ptr_eq(last, report)) {
                self.local_fact_reports.push(Arc::clone(report));
            }
        }
        let mut resynced = false;
        for mut observation in observations {
            let ended = self.take_in(&mut observation);
            self.deliver_now(&observation);
            self.resume_awaiting(&observation, ended.as_ref());
            resynced |= observation.kind == Kind::Resync;
        }
        Some(resynced)
    }

    /// What follows the listeners of one delivery: the watches they called for.
    fn finish_delivery(&mut self, resynced: bool) {
        // What a feed dropped may have held an answer, which nothing else would tell again
        // before the next load.
        if resynced {
            self.deliver_banner_answers();
        }
        self.settle();
        if self.linked_batch.take().is_some() || !self.local_fact_reports.is_empty() {
            self.world.take();
            self.local_fact_reports.clear();
        }
    }

    fn prepare_linked_batch(&self, observations: &[Observation]) -> Option<LinkedBatch> {
        let (pane, closed) = observations.iter().find_map(|event| {
            event.linked_pane.as_ref().map(|pane| (pane, event.kind == Kind::PaneClosed))
        })?;
        let placement_changed = self.settings.pane_placements.as_ref().is_some_and(|placements| {
            placements.get(&pane.record.pane).is_none_or(|live| {
                live.harness != pane.record.harness || live.directory != pane.record.directory
            })
        });
        let settings = if closed || placement_changed {
            self.env.host().linked_pane_settings(&PanePlacement::from(&pane.record)).map(
                |mut tables| {
                    self.settings.filter_linked_settings(&mut tables);
                    let empty = JsonMap::new();
                    self.slots
                        .iter()
                        .map(|slot| {
                            let id = slot.source.id().as_str();
                            let root = self
                                .settings
                                .plugins
                                .get(id)
                                .map_or(&empty, |settings| &settings.root);
                            let table = tables.get(id).unwrap_or(&empty);
                            settle_pane(&slot.source, root, table).ok().map(Arc::new)
                        })
                        .collect()
                },
            )
        } else {
            None
        };
        Some(LinkedBatch { pane: Arc::clone(pane), closed, settings })
    }

    fn batch_settings(&self, pane: Option<&str>) -> Option<&LinkedBatch> {
        self.linked_batch.as_ref().filter(|batch| batch.settings.is_some() && batch.is_about(pane))
    }

    fn enabled_for(&self, index: usize, pane: Option<&str>, settings: &Settled) -> bool {
        self.batch_settings(pane).map_or_else(
            || settings.enabled_for(pane),
            |batch| batch.settings_for(index).is_some_and(|settings| plugin::enabled(settings)),
        )
    }

    /// Delivers observations in order, settling each batch once.
    pub fn deliver_all(&mut self, observations: Vec<Observation>) {
        let same_change = |one: &Observation, next: &Observation| {
            one.batch_id != 0 && one.batch_id == next.batch_id
        };
        let mut batch: Vec<Observation> = Vec::new();
        for observation in observations {
            if batch.last().is_some_and(|last| !same_change(last, &observation)) {
                self.deliver_batch(std::mem::take(&mut batch));
            }
            batch.push(observation);
        }
        if !batch.is_empty() {
            self.deliver_batch(batch);
        }
    }

    /// Records the ending an `intent.ended` tells of in its plugin's memory, and adds to the
    /// event what the memory holds. Answers the operation as it ended, which the memory may not
    /// keep: one that was given no name is forgotten as it ends.
    fn take_in(&mut self, observation: &mut Observation) -> Option<Operation> {
        if observation.kind != Kind::IntentEnded {
            return None;
        }
        let to = observation.to.as_ref()?;
        let slot = self.slots.iter().find(|slot| slot.hears(to))?;
        let loaded = slot.loaded.as_ref()?;
        let operation = observation.body.get("operation").and_then(Json::as_str);
        let submission = observation.body.get("submission").and_then(Json::as_u64);
        let ending = ending_of(observation);
        let now_ms = self.env.clock.now_ms();
        let mut state = loaded.shared.state();
        // An ending a load already read back is told as the memory has it.
        let read_back = |state: &plugin::State, operation: &str, submission: u64| {
            let known = state.kept.operations().get(operation)?;
            (known.submission == Some(submission) && !known.in_flight()).then(|| known.clone())
        };
        if let (Some(operation), Some(submission), Some(ending)) = (operation, submission, ending)
            && state.kept.operations().get(operation).is_some()
            && let Some(ended) = state
                .kept
                .operations_mut()
                .ended(operation, submission, ending, now_ms)
                .or_else(|| read_back(&state, operation, submission))
        {
            observation.body.insert("attempt".to_string(), ended.attempt.into());
            if let Some(retry_at_ms) = ended.retry_at_ms {
                observation.body.insert("retry_at_ms".to_string(), retry_at_ms.into());
            }
            if !ended.data.is_null() {
                observation.body.insert("data".to_string(), ended.data.clone());
            }
            if let Some(run) = &ended.watch
                && let Some(watch) = state.watches.get_mut(run.watch)
            {
                watch.intent_ended(run.pane.clone(), ended.retry_at_ms);
            }
            return Some(ended);
        }
        None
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

    /// Delivers what plugins emitted and runs the watches that are owed a run, until neither
    /// leaves more to do.
    fn settle(&mut self) {
        let mut runs = 0;
        loop {
            self.drain_emitted();
            if !self.run_marked_watches(&mut runs) {
                return;
            }
        }
    }

    /// Runs each watch once for each pane it is owed a run for: plugins in layering order, a
    /// plugin's watches in the order it registered them, and a watch's panes by id. True when
    /// any ran.
    fn run_marked_watches(&mut self, runs: &mut usize) -> bool {
        self.world.take();
        let mut ran = false;
        for index in 0..self.slots.len() {
            let Some(loaded) = &self.slots[index].loaded else { continue };
            if loaded.stopped.is_some() {
                continue;
            }
            let owed: Vec<(usize, Option<String>)> = {
                let mut state = loaded.shared.state();
                let watches = state.watches.iter_mut().enumerate();
                watches
                    .flat_map(|(at, watch)| {
                        watch.take_marked().into_iter().map(move |run| (at, run))
                    })
                    .collect()
            };
            if owed.is_empty() {
                continue;
            }
            let world = Arc::clone(self.world_now());
            for (at, run) in owed {
                let Some(loaded) = &self.slots[index].loaded else { break };
                if loaded.stopped.is_some() {
                    break;
                }
                let func = {
                    let mut state = loaded.shared.state();
                    let enabled = self.enabled_for(index, run.as_deref(), &state.settings);
                    let placement_is_current = self.batch_settings(run.as_deref()).is_some()
                        || state.settings.covers_placement(run.as_deref(), &world);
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
                    loaded.shared.state().running_watch = None;
                    self.env.log(
                        LogLevel::Warn,
                        "plugin.rate_limited",
                        fields([
                            ("plugin", self.slots[index].source.id().to_string()),
                            ("what", "watch runs".to_string()),
                            ("limit", WATCH_RUNS_PER_DELIVERY.to_string()),
                            (
                                "impact",
                                "the runs of watches owed past the limit were not made".to_string(),
                            ),
                            (
                                "check",
                                "a watch that calls its own `run`, or two that each run the other, \
                                 never stops"
                                    .to_string(),
                            ),
                        ]),
                    );
                    return false;
                }
                *runs += 1;
                ran = true;
                let _ = self.run(index, &Handler::Watch(at), &func, run);
                if let Some(loaded) = &self.slots[index].loaded {
                    loaded.shared.state().running_watch = None;
                }
            }
        }
        ran
    }

    fn drain_emitted(&mut self) {
        let mut delivered = 0;
        while let Some((from, observation)) = self.emitted.pop_front() {
            delivered += 1;
            if delivered > EVENTS_PER_DELIVERY {
                self.emitted.clear();
                self.env.log(
                    LogLevel::Warn,
                    "plugin.rate_limited",
                    fields([
                        ("plugin", from.to_string()),
                        ("what", "events".to_string()),
                        ("limit", EVENTS_PER_DELIVERY.to_string()),
                        (
                            "impact",
                            "the events plugins emitted past the limit reached no other plugin"
                                .to_string(),
                        ),
                        (
                            "check",
                            "two plugins that each emit in answer to the other's event never stop"
                                .to_string(),
                        ),
                    ]),
                );
                return;
            }
            self.deliver_except(&observation, Some(&from), true);
        }
    }

    fn deliver_now(&mut self, observation: &Observation) -> Delivered {
        self.deliver_except(observation, None, true)
    }

    fn deliver_except(
        &mut self,
        observation: &Observation,
        except: Option<&PluginId>,
        notify_watches: bool,
    ) -> Delivered {
        let Some((to, group, entry)) = banner_answer_of(observation) else {
            return self.deliver_observation(observation, except, notify_watches);
        };
        // A closed pane can still reopen. A forgotten pane's answers no longer apply.
        if self.banner_answer_told(to, group, entry)
            || matches!(&observation.subject, Subject::Pane(pane) if !self.world_now().knows_pane(pane))
        {
            return Delivered::default();
        }

        let delivered = self.deliver_observation(observation, except, notify_watches);
        self.mark_banner_answer(to, group, entry, &delivered);
        self.mark_dirty_stores();
        delivered
    }

    fn deliver_observation(
        &mut self,
        observation: &Observation,
        except: Option<&PluginId>,
        notify_watches: bool,
    ) -> Delivered {
        let is_answer = observation.kind == Kind::MsgAnswered;
        let subject_pane = match &observation.subject {
            Subject::Pane(pane) => Some(pane.as_str()),
            _ => None,
        };
        self.before_delivering(observation.kind, subject_pane);

        let mut world: Option<Arc<World>> = None;
        let mut total = Delivered::default();
        let mut defer_ending = false;
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if observation.to.as_ref().is_some_and(|to| !slot.hears(to))
                || except == Some(slot.source.id())
            {
                continue;
            }
            let Some(loaded) = &self.slots[index].loaded else { continue };
            if loaded.stopped.is_some()
                || (observation.own_holding
                    && !loaded.shared.reads_own_holdings.load(std::sync::atomic::Ordering::Relaxed))
            {
                continue;
            }
            if notify_watches && !loaded.shared.state().watches.is_empty() {
                let world = self.world_now();
                let Some(loaded) = &self.slots[index].loaded else { continue };
                for watch in &mut loaded.shared.state().watches {
                    watch.observe(observation, world);
                }
            }
            let Some(loaded) = &self.slots[index].loaded else { continue };
            let matching: Vec<(usize, Function)> = {
                let state = loaded.shared.state();
                let turned_off = subject_pane.is_some()
                    && !self.enabled_for(index, subject_pane, &state.settings);
                let mut matching = Vec::new();
                for (at, listener) in state.listeners.iter().enumerate() {
                    if !self.listener_hears(listener, observation, subject_pane, &mut world) {
                        continue;
                    }
                    if listener.breaker.is_disabled() {
                        total.breaker_open |= is_answer;
                        continue;
                    }
                    if turned_off {
                        total.turned_off = true;
                        defer_ending |=
                            observation.kind == Kind::IntentEnded && observation.to.is_some();
                        continue;
                    }
                    matching.push((at, listener.func.clone()));
                }
                matching
            };
            for (at, func) in matching {
                let event = match event_table(&self.slots[index], observation) {
                    Ok(event) => event,
                    Err(error) => {
                        total.failed += usize::from(is_answer);
                        self.failed_outside_a_handler(index, &error);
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
                let failed = self.run(index, &handler, &func, event).is_err();
                self.reconfiguring = false;
                if failed {
                    total.failed += 1;
                }
            }
        }

        if defer_ending {
            self.hold_ending(observation, subject_pane);
        }
        self.finish_pane_event(observation.kind, subject_pane);
        if observation.forgetting_unreported {
            self.end_ephemeral_of(|owner| Some(owner) == subject_pane);
        }
        self.mark_dirty_stores();
        total
    }

    /// Marks an answer told once every listener has run for it and none failed; until then the
    /// home is asked for it again. A listener its breaker stopped has not run, and a reload
    /// starts it again.
    fn mark_banner_answer(&self, to: &PluginIdentity, group: &str, entry: u64, told: &Delivered) {
        if told.ran == 0 || told.failed > 0 || told.turned_off {
            return;
        }
        if told.breaker_open {
            if let Some(state) = self.state_of(to) {
                let mut state = state.state();
                if state.told_but_for_stopped.len() == crate::store::BANNER_MARKS {
                    state.told_but_for_stopped.remove(0);
                }
                state.told_but_for_stopped.push((group.to_string(), entry));
            }
            return;
        }
        let Some(Some(dropped)) = self.kept_of(to, |kept| kept.tell_banner_answer(group, entry))
        else {
            return;
        };
        self.env.log(
            LogLevel::Warn,
            "plugin.banner.mark_dropped",
            fields([
                ("plugin", to.name.to_string()),
                ("mark", dropped.to_string()),
                ("kept", crate::store::BANNER_MARKS.to_string()),
                ("impact", "the plugin hears that answer again the next time it is asked for, if its group still holds it".to_string()),
                ("check", "whether the plugin sends tracked posts in a loop, or its groups keep answered questions it no longer needs".to_string()),
            ]),
        );
    }

    /// Whether nothing is left to tell of an answer until the plugin is loaded again.
    fn banner_answer_told(&self, to: &PluginIdentity, group: &str, entry: u64) -> bool {
        let Some(shared) = self.state_of(to) else { return false };
        let state = shared.state();
        state.kept.banner_answer_told(group, entry)
            || state.told_but_for_stopped.iter().any(|told| told.0 == group && told.1 == entry)
    }

    fn state_of(&self, plugin: &PluginIdentity) -> Option<&Arc<Shared>> {
        let slot = self.slots.iter().find(|slot| slot.hears(plugin))?;
        Some(&slot.loaded.as_ref()?.shared)
    }

    fn kept_of<T>(&self, plugin: &PluginIdentity, read: impl FnOnce(&mut Kept) -> T) -> Option<T> {
        Some(read(&mut self.state_of(plugin)?.state().kept))
    }

    /// Keeps an ending meant for one plugin in that plugin's store, until the plugin is turned
    /// on for the pane.
    fn hold_ending(&self, ending: &Observation, pane: Option<&str>) {
        let (Some(to), Some(pane)) = (&ending.to, pane) else { return };
        self.kept_of(to, |kept| {
            kept.operations_mut().hold_ending(HeldEnding {
                pane: pane.to_string(),
                at_ms: ending.at_ms,
                body: ending.body.clone(),
            });
        });
    }

    /// What the runtime itself does about a change before any plugin hears of it.
    fn before_delivering(&mut self, kind: Kind, pane: Option<&str>) {
        match (kind, pane) {
            (Kind::PaneOpened, Some(pane)) => {
                self.env.host().pane_records(pane, crate::host::RecordPane::Open);
                for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
                    loaded.shared.state().kept.reopen_pane(pane);
                    loaded.waiting.clear();
                }
            }
            (Kind::Resync, _) => self.forget_unknown_panes(),
            _ => {}
        }
    }

    /// Whether `observation` is one `listener` asked for, whatever the state of its breaker.
    fn listener_hears(
        &self,
        listener: &plugin::Listener,
        observation: &Observation,
        subject_pane: Option<&str>,
        world: &mut Option<Arc<World>>,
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
        if listener.pane.is_some() || listener.harness.is_some() {
            let (callsign, harness) = if let Some(pane) = &observation.linked_pane {
                (pane.record.callsign.as_deref(), pane.record.harness.as_deref())
            } else {
                let world: &World = if self.linked_batch.is_some() {
                    self.world_now()
                } else {
                    world.get_or_insert_with(|| self.env.host().world())
                };
                let pane = subject_pane.and_then(|id| world.pane(id));
                (
                    pane.and_then(|pane| pane.record.callsign.as_deref()),
                    pane.and_then(|pane| pane.record.harness.as_deref()),
                )
            };
            let named = listener
                .pane
                .as_deref()
                .is_none_or(|wanted| subject_pane == Some(wanted) || callsign == Some(wanted));
            let harness_matches =
                listener.harness.as_deref().is_none_or(|wanted| harness == Some(wanted));
            if !named || !harness_matches {
                return false;
            }
        }
        listener.group.as_deref().is_none_or(|wanted| {
            let group = match &observation.subject {
                Subject::Group(group) => Some(group.as_str()),
                _ => observation.body.get("group").and_then(Json::as_str),
            };
            group == Some(wanted)
        })
    }

    fn finish_pane_event(&mut self, kind: Kind, pane: Option<&str>) {
        let now_ms = self.env.clock.now_ms();
        match (kind, pane) {
            (Kind::PaneClosed, Some(pane)) => {
                self.env.host().pane_records(pane, crate::host::RecordPane::Closed);
                for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
                    loaded.shared.state().kept.close_pane(pane);
                }
            }
            (Kind::PaneForgotten, Some(pane)) => {
                self.env.host().pane_records(pane, crate::host::RecordPane::Forgotten);
                for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
                    let mut state = loaded.shared.state();
                    state.kept.forget_panes(|kept| kept != pane);
                    if !state.kept.operations().is_empty() {
                        state.kept.operations_mut().sweep(now_ms, |kept| kept != pane);
                    }
                }
                self.end_ephemeral_of(|owner| owner == pane);
            }
            _ => {}
        }
    }

    /// Drops what plugins keep for panes that are neither open nor reopenable, which is what
    /// a `pane.forgotten` that never arrived would have done.
    pub fn reconcile_records(&self) {
        let world = self.env.host().world();
        self.env.host().reconcile_records(&world);
    }

    fn forget_unknown_panes(&mut self) {
        let world = self.env.host().world();
        self.env.host().reconcile_records(&world);
        let now_ms = self.env.clock.now_ms();
        for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
            let mut state = loaded.shared.state();
            state.kept.forget_panes(|pane| world.knows_pane(pane));
            if !state.kept.operations().is_empty() {
                state.kept.operations_mut().sweep(now_ms, |pane| world.knows_pane(pane));
            }
        }
        self.end_ephemeral_of(|owner| !world.knows_pane(owner));
    }

    fn mark_dirty_stores(&mut self) {
        let now = self.env.clock.monotonic();
        for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
            if loaded.dirty_since.is_none() && loaded.shared.state().kept.is_dirty() {
                loaded.dirty_since = Some(now);
            }
        }
    }

    /// A failure with no handler to charge it to: building a handler's arguments ran the
    /// state out of memory.
    fn failed_outside_a_handler(&mut self, index: usize, error: &mlua::Error) {
        if is_memory_error(error) {
            self.stop_for_memory(index);
        }
    }

    fn stop_for_memory(&mut self, index: usize) {
        self.cancel_plugin_io(index, "cancelled");
        let limit = self.env.limits().memory_bytes;
        let slot = &mut self.slots[index];
        let Some(loaded) = &mut slot.loaded else { return };
        if loaded.stopped.is_some() {
            return;
        }
        loaded.stopped = Some(format!("it ran out of its {} MiB of memory", limit / 1024 / 1024));
        self.env.host().retire_overlays(&loaded.shared.overlay_owner);
        self.env.host().remove_plugin_records(loaded.shared.id());
        {
            let mut state = loaded.shared.state();
            state.listeners.clear();
            state.watches.clear();
            state.tickers.clear();
            if !state.actions.is_empty() {
                self.action_revision += 1;
                state.actions.clear();
            }
            state.commands.clear();
            if state.group_defaults.take().is_some() {
                self.group_defaults_revision += 1;
            }
            state.emitted.clear();
        }
        self.env.log(
            LogLevel::Error,
            "plugin.memory_exceeded",
            fields([
                ("plugin", slot.source.id().to_string()),
                ("source", slot.source.layer.as_str().to_string()),
                ("limit_bytes", limit.to_string()),
                ("impact", impact_of(&slot.source)),
                (
                    "check",
                    "the plugin holds more than its limit; it is stopped until it is reloaded"
                        .to_string(),
                ),
            ]),
        );
        let source = slot.source.clone();
        let detail = format!("It used all {} MiB of memory a plugin may.", limit / 1024 / 1024);
        self.note_stopped(&source, "it ran out of memory", detail, String::new(), None);
    }

    fn load_failed(&mut self, source: &PluginSource, failed: &LoadOutcome) {
        let error = match failed {
            LoadOutcome::Failed { error } => error.clone(),
            _ => String::new(),
        };
        self.env.log(
            LogLevel::Error,
            "plugin.load_failed",
            fields([
                ("plugin", source.id().to_string()),
                ("source", source.layer.as_str().to_string()),
                ("error", error.clone()),
                ("impact", impact_of(source)),
                ("check", "fix the error and reload the plugin; `zeno plugin check` runs it with no daemon".to_string()),
            ]),
        );
        if self.tells_load_error(source.id(), &error)
            && self.note_stopped(source, "it did not load", error.clone(), error.clone(), None)
        {
            self.told_load_error(source.id(), &error);
        }
    }

    /// Whether the person is to be told that `plugin` failed to load with `error`, which they
    /// are once in [`LOAD_ERROR_RETELL`] however often it fails that way, and whatever it did
    /// in between: loading after a fix, or failing another way.
    fn tells_load_error(&mut self, plugin: &PluginId, error: &str) -> bool {
        let now_ms = self.env.clock.now_ms();
        let window_ms = u64::try_from(LOAD_ERROR_RETELL.as_millis()).unwrap_or(u64::MAX);
        self.told_load_errors.retain(|_, told_ms| now_ms.saturating_sub(*told_ms) < window_ms);
        !self.told_load_errors.contains_key(&(plugin.clone(), error.to_string()))
    }

    fn told_load_error(&mut self, plugin: &PluginId, error: &str) {
        let now_ms = self.env.clock.now_ms();
        self.told_load_errors.insert((plugin.clone(), error.to_string()), now_ms);
    }

    /// Queues for the person that a plugin given to the host was turned away before the runtime
    /// saw it, with `problem` as the reason. Told as a load error is, once in
    /// [`LOAD_ERROR_RETELL`].
    pub fn note_rejected(&mut self, plugin: &PluginId, layer: Layer, problem: &str) {
        if self.tells_load_error(plugin, problem) {
            self.told_load_error(plugin, problem);
            self.stopped.push(Stopped {
                plugin: plugin.clone(),
                layer,
                what: "it was not taken".to_string(),
                detail: problem.to_string(),
                impact: format!("What the `{plugin}` plugin does is off"),
                remedy: None,
            });
        }
    }

    /// Queues for the person that `source` was written for a Lua API this Zeno does not serve.
    /// A built-in plugin is the install's own, so one that asks for more is from a newer install
    /// than the daemon running it.
    fn note_needs_api(&mut self, source: &PluginSource, api: ApiVersion) {
        let remedy = if api < PLUGIN_API_MINIMUM {
            "Its newer version, written for this Zeno, would run.".to_string()
        } else if source.layer == Layer::Builtin {
            "It ships with a newer Zeno than the daemon running it: Zeno was upgraded while \
             this daemon ran on, likely because it could not hand its panes to the new one. \
             Quitting and reopening Zeno replaces it."
                .to_string()
        } else {
            "It needs a newer Zeno than the one running it here.".to_string()
        };
        let detail = NotLoaded::NeedsApi(api).explained(source.id());
        let key = format!("needs_api {api}");
        self.note_stopped(source, "it was not loaded", detail, key, Some(remedy));
    }

    /// Queues `what` stopped in `source` for the person, unless the plugin was told already
    /// since it last loaded: of anything that stopped while it ran, or of this same load error.
    fn note_stopped(
        &mut self,
        source: &PluginSource,
        what: &str,
        detail: String,
        key: String,
        remedy: Option<String>,
    ) -> bool {
        let id = source.id();
        // Whoever loaded an ephemeral plugin reads how it does from the plugin's status.
        if source.layer == Layer::Ephemeral {
            return false;
        }
        if self.told_stopped.get(id).is_some_and(|told| told.is_empty() || *told == key) {
            return false;
        }
        self.told_stopped.insert(id.clone(), key);
        self.stopped.push(Stopped {
            plugin: id.clone(),
            layer: source.layer,
            what: what.to_string(),
            detail,
            impact: impact_of(source),
            remedy,
        });
        true
    }

    /// The plugins that stopped since the last call, each told once per load.
    pub fn take_stopped(&mut self) -> Vec<Stopped> {
        std::mem::take(&mut self.stopped)
    }

    /// Runs one handler under its budget, and settles what it left: its breaker, its store,
    /// the events it emitted.
    fn run(
        &mut self,
        index: usize,
        handler: &Handler,
        func: &Function,
        args: impl IntoLuaMulti,
    ) -> Result<MultiValue, String> {
        self.run_budgeted(index, handler, None, || func.call::<MultiValue>(args))
    }

    /// One step of a handler that may ask the person: its start, or its resume once they
    /// answered, each under a budget of its own. Also says what the step asked.
    fn run_suspending(
        &mut self,
        index: usize,
        handler: &Handler,
        suspending: Suspending,
        step: impl FnOnce() -> mlua::Result<MultiValue>,
    ) -> (Result<MultiValue, String>, Option<Suspending>) {
        let result = self.run_budgeted(index, handler, Some(suspending), step);
        let left = self.slots[index]
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.shared.state().suspending.take());
        (result, left)
    }

    fn begin_handler(
        &mut self,
        index: usize,
        shared: &Shared,
        handler: &Handler,
        suspending: Option<Suspending>,
    ) {
        let phase = if self.reconfiguring { Phase::Reconfiguring } else { Phase::Handling };
        let linked_settings = self.linked_batch.as_ref().and_then(|batch| {
            Some((batch.pane.record.pane.clone(), Arc::clone(batch.settings_for(index)?)))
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
        shared.begin(
            phase,
            limits.handler_instructions,
            limits.handler_cpu,
            self.others_bytes(index),
            world,
            linked_settings,
        );
        let mut state = shared.state();
        state.process_pane =
            handler.process_pane(suspending.as_ref(), state.running_watch.as_ref());
        state.suspending = suspending;
    }

    fn run_budgeted(
        &mut self,
        index: usize,
        handler: &Handler,
        suspending: Option<Suspending>,
        step: impl FnOnce() -> mlua::Result<MultiValue>,
    ) -> Result<MultiValue, String> {
        let Some(loaded) = &self.slots[index].loaded else {
            return Err("the plugin is not loaded".to_string());
        };
        let shared = Arc::clone(&loaded.shared);
        let interrupts = self.env.interrupts();
        if interrupts.stops(shared.id(), shared.source.layer) {
            return Err(plugin::TURNED_OFF.to_string());
        }
        let withheld = suspending.as_ref().and_then(|run| run.withholds_error);
        self.begin_handler(index, &shared, handler, suspending);
        interrupts.set_running(Some(shared.id()));
        let started_cpu = self.env.clock.thread_cpu();
        let result = step();
        let cpu = self.env.clock.thread_cpu().saturating_sub(started_cpu);
        interrupts.set_running(None);
        let now = self.env.clock.monotonic();

        let loaded = self.slots[index].loaded.as_ref().expect("the handler's plugin is loaded");
        self.note_handler_step(&shared, handler, cpu, loaded.lua.used_memory());
        let (budget_failure, out_of_memory, save, emitted, declared) = {
            let mut state = shared.state();
            state.phase = Phase::Idle;
            state.process_pane = None;
            (
                state.budget.failure(|| handler.budget_subject(&state)),
                std::mem::take(&mut state.out_of_memory),
                std::mem::take(&mut state.save_now),
                std::mem::take(&mut state.emitted),
                std::mem::take(&mut state.defaults_declared),
            )
        };
        if declared {
            self.group_defaults_revision += 1;
        }
        let id = shared.id().clone();
        self.emitted.extend(emitted.into_iter().map(|observation| (id.clone(), observation)));
        // Turned off, not broken: the handler is not charged a failure.
        if interrupts.stops(&id, shared.source.layer) {
            return Err(plugin::TURNED_OFF.to_string());
        }

        let lua_error = result.as_ref().err().filter(|_| withheld.is_none());
        if out_of_memory || result.as_ref().is_err_and(is_memory_error) {
            let mut state = shared.state();
            let label = handler.named(&state).map_or_else(|| handler.kind().to_owned(), |n| n.0);
            state.counters.error(self.env.clock.now_ms(), &label, "not enough memory", lua_error);
            drop(state);
            self.stop_for_memory(index);
            return Err("not enough memory".to_string());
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
        // Its breaker hears of a success once the run has ended.
        if failure.is_some() || !matches!(handler, Handler::LinkLoader(_)) {
            self.settle_breaker(index, handler, failure.as_ref(), lua_error, now);
        }

        let mut schedule_lost = false;
        if save && let Some(loaded) = &mut self.slots[index].loaded {
            schedule_lost = !save_now(&self.env, self.store.as_ref(), loaded);
        } else {
            shared.state().timers_before = None;
        }
        self.mark_dirty_stores();

        match (failure, result) {
            (Some((_, error)), _) => Err(error),
            (None, Err(error)) => Err(describe(&error)),
            (None, Ok(_)) if schedule_lost => Err("could not save the schedule".to_string()),
            (None, Ok(values)) => Ok(values),
        }
    }

    fn note_handler_step(
        &self,
        shared: &Shared,
        handler: &Handler,
        cpu: Duration,
        memory_bytes: usize,
    ) {
        let mut state = shared.state();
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
                    ("impact", "the handler kept other plugins waiting".into()),
                    ("check", "the handler's work and its slow_handler_ms setting".into()),
                ]),
            );
        }
    }

    fn settle_breaker(
        &mut self,
        index: usize,
        handler: &Handler,
        failure: Option<&(&str, String)>,
        lua_error: Option<&mlua::Error>,
        now: Duration,
    ) {
        let slot = &self.slots[index];
        let Some(loaded) = &slot.loaded else { return };
        let mut state = loaded.shared.state();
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
            self.action_revision += 1;
        }
        drop(state);
        let common = |extra: Vec<(&str, String)>| {
            let mut record = fields([
                ("plugin", slot.source.id().to_string()),
                ("source", slot.source.layer.as_str().to_string()),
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
            self.env.host().retire_overlays(&loaded.shared.overlay_owner);
            self.env.log(
                LogLevel::Error,
                "plugin.handler.disabled",
                common(vec![
                    ("last_error", error.clone()),
                    ("impact", impact_of(&slot.source)),
                    ("check", "the handler is off until the plugin is reloaded; fix the error it names first".to_string()),
                ]),
            );
            let source = slot.source.clone();
            let kind = handler.kind();
            let detail =
                format!("`{label}` at `{at}` failed {failures} times. Last error: `{error}`.");
            self.note_stopped(&source, &format!("{kind} stopped"), detail, String::new(), None);
        }
    }

    fn next_due(&self) -> Option<(Duration, Due)> {
        let mono = self.env.clock.monotonic();
        let now_ms = self.env.clock.now_ms();
        // How long until each is due, negative once it is overdue, so that after a jump of
        // the clock the one that was due first runs first.
        let mut next: Option<(i128, Due)> = None;
        let mut consider = |wait_ns: i128, due: Due| {
            if next.as_ref().is_none_or(|(soonest, _)| wait_ns < *soonest) {
                next = Some((wait_ns, due));
            }
        };
        let until = |at: Duration| signed(at.as_nanos()) - signed(mono.as_nanos());
        for (slot, loaded) in
            self.slots.iter().enumerate().filter_map(|(at, slot)| Some((at, slot.loaded.as_ref()?)))
        {
            if let Some(since) = loaded.dirty_since {
                consider(until(since + SAVE_AFTER), Due::Save { slot });
            }
            if loaded.stopped.is_some() {
                continue;
            }
            let state = loaded.shared.state();
            for ticker in &state.tickers {
                consider(until(ticker.due), Due::Ticker { slot, id: ticker.id });
            }
            if let Some(at_ms) = state.watches.iter().filter_map(Watch::next_due_at_ms).min() {
                consider(
                    (i128::from(at_ms) - i128::from(now_ms)) * 1_000_000,
                    Due::Watches { slot },
                );
            }
            for timer in state.kept.timers() {
                let generation = state.generations.get(&timer.key).copied();
                if loaded.waiting.get(&timer.key) == Some(&generation) {
                    continue;
                }
                let at_ms = loaded
                    .firing
                    .get(&timer.key)
                    .filter(|firing| firing.generation == generation)
                    .and_then(|firing| firing.retry_at_ms)
                    .unwrap_or(timer.at_ms);
                consider(
                    (i128::from(at_ms) - i128::from(now_ms)) * 1_000_000,
                    Due::Durable { slot, key: timer.key.clone() },
                );
            }
        }
        for ephemeral in &self.ephemeral {
            if let Some(at_ms) = ephemeral.expires_at_ms {
                consider(
                    (i128::from(at_ms) - i128::from(now_ms)) * 1_000_000,
                    Due::Expire { plugin: ephemeral.source.id().clone() },
                );
            }
        }
        next.map(|(wait_ns, due)| {
            (Duration::from_nanos(u64::try_from(wait_ns.max(0)).unwrap_or(u64::MAX)), due)
        })
    }

    /// Runs timers that are due, in the order they came due, and saves stores that have
    /// waited their second. Returns how long until the next one.
    pub fn run_timers(&mut self) -> Option<Duration> {
        if self.quiesced {
            return None;
        }
        // Bounded, so that a timer which re-arms itself for "now" cannot hold the thread.
        for _ in 0..10_000 {
            match self.next_due() {
                Some((wait, due)) if wait.is_zero() => match due {
                    Due::Save { slot } => self.save(slot),
                    Due::Ticker { slot, id } => self.run_ticker(slot, id),
                    Due::Durable { slot, key } => self.fire_durable(slot, &key),
                    Due::Watches { slot } => self.watches_come_due(slot),
                    Due::Expire { plugin } => {
                        self.end_ephemeral(&plugin, "plugin.ephemeral.expired", "ttl");
                    }
                },
                Some((wait, _)) => return Some(wait),
                None => return None,
            }
            self.settle();
            if self.env.interrupts().yielding() {
                return Some(Duration::ZERO);
            }
        }
        Some(Duration::ZERO)
    }

    fn watches_come_due(&mut self, index: usize) {
        let now_ms = self.env.clock.now_ms();
        let Some(loaded) = &self.slots[index].loaded else { return };
        for watch in &mut loaded.shared.state().watches {
            watch.come_due(now_ms);
        }
    }

    fn run_ticker(&mut self, index: usize, id: u64) {
        let now = self.env.clock.monotonic();
        let Some(loaded) = &self.slots[index].loaded else { return };
        let (handler, func) = {
            let mut state = loaded.shared.state();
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
        let _ = self.run(index, &handler, &func, ());
    }

    fn fire_durable(&mut self, index: usize, key: &str) {
        let now_ms = self.env.clock.now_ms();
        let Some(loaded) = &mut self.slots[index].loaded else { return };
        let id = loaded.shared.identity().clone();
        let (timer, generation) = {
            let state = loaded.shared.state();
            let Some(timer) = state.kept.timers().iter().find(|timer| timer.key == key) else {
                return;
            };
            (timer.clone(), state.generations.get(key).copied())
        };
        let attempt = loaded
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
                    loaded.waiting.insert(key.to_string(), generation);
                    return;
                }
                None => {
                    loaded.shared.state().kept.unschedule(key);
                    return;
                }
            }
        }

        let delivered = self.deliver_now(&observation);
        let Some(loaded) = &mut self.slots[index].loaded else { return };
        // A handler that scheduled the key again made a new timer, which owes nothing to how
        // this one went.
        let replaced = loaded.shared.state().generations.get(key).copied() != generation;
        if !replaced && delivered.turned_off && delivered.ran == 0 {
            loaded.waiting.insert(key.to_string(), generation);
            return;
        }
        if !replaced && delivered.failed > 0 {
            let failures = usize::try_from(attempt).unwrap_or(usize::MAX);
            if let Some(wait) = TIMER_RETRIES.get(failures - 1) {
                let retry_at_ms = now_ms + u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                loaded.firing.insert(
                    key.to_string(),
                    Firing { generation, attempt: attempt + 1, retry_at_ms: Some(retry_at_ms) },
                );
                return;
            }
        }
        let dropped = !replaced && (delivered.failed > 0 || delivered.ran == 0);
        loaded.firing.remove(key);
        {
            let mut state = loaded.shared.state();
            if !replaced {
                state.kept.unschedule(key);
                state.generations.remove(key);
            }
        }
        save_now(&self.env, self.store.as_ref(), loaded);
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

    fn save(&mut self, index: usize) {
        if let Some(loaded) = &mut self.slots[index].loaded {
            save_now(&self.env, self.store.as_ref(), loaded);
        }
    }

    /// Writes every dirty store now.
    pub fn flush(&mut self) {
        for index in 0..self.slots.len() {
            let dirty = self.slots[index]
                .loaded
                .as_ref()
                .is_some_and(|loaded| loaded.shared.state().kept.is_dirty());
            if dirty {
                self.save(index);
            }
        }
    }

    /// Stops running handlers and timers until `resume`. What arrives meanwhile is kept, and
    /// timers that come due fire at `resume`.
    pub fn quiesce(&mut self) {
        self.quiesced = true;
        for index in 0..self.slots.len() {
            self.cancel_plugin_io(index, "handoff");
        }
        // A handler waiting on an intent would be resumed by the successor's runtime, which does
        // not have it. The intent itself is untouched and ends as any other.
        for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
            loaded.parked.retain(|parked| parked.prompt().is_some());
        }
        for run in std::mem::take(&mut self.awaited) {
            self.finished.push((run, Ran::failed(75, HANDING_OVER)));
        }
        self.flush();
    }

    /// Cancels subprocesses and PID watches before the runtime's host is shut down.
    pub fn stop_io(&mut self) {
        for index in 0..self.slots.len() {
            self.cancel_plugin_io(index, "cancelled");
        }
    }

    fn cancel_plugin_io(&mut self, index: usize, reason: &'static str) {
        let Some(loaded) = self.slots[index].loaded.as_mut() else { return };
        loaded.shared.cancel_execs();
        loaded.shared.cancel_spawns(reason);
        if reason != "handoff" {
            loaded.shared.cancel_pid_watches();
        }
        loaded.parked.retain(|parked| {
            let waiting_for = match parked.waits {
                Waits::Exec(_) => "zeno.exec",
                Waits::Spawn(_) => "zeno.spawn",
                _ => return true,
            };
            let run = parked.running.run;
            self.awaited.remove(&run);
            self.finished.push((run, Ran::Done(Outcome::process_cancelled(reason, waiting_for))));
            false
        });
    }

    /// How each run that answered [`Ran::Waits`] went on since the last call: finished, or
    /// asking the person. A run whose plugin was reloaded or stopped while it waited is
    /// finished as failed.
    pub fn take_finished(&mut self) -> Vec<(u64, Ran)> {
        let waiting: BTreeSet<u64> = self
            .slots
            .iter()
            .filter_map(|slot| slot.loaded.as_ref())
            .filter(|loaded| loaded.stopped.is_none())
            .flat_map(|loaded| &loaded.parked)
            .filter(|parked| parked.prompt().is_none())
            .map(|parked| parked.running.run)
            .collect();
        let mut finished = std::mem::take(&mut self.finished);
        let gone: Vec<u64> = self.awaited.difference(&waiting).copied().collect();
        for run in gone {
            self.awaited.remove(&run);
            finished.push((
                run,
                Ran::failed(1, "The plugin was reloaded or stopped while its handler waited."),
            ));
        }
        for (run, ran) in &mut finished {
            if let Ran::Done(outcome) = ran {
                self.end_eval(*run, outcome);
            }
        }
        finished
    }

    pub fn waiting_process_runs(&self) -> impl Iterator<Item = u64> + '_ {
        self.running().flat_map(|loaded| {
            loaded.parked.iter().filter_map(|parked| {
                matches!(parked.waits, Waits::Exec(_) | Waits::Spawn(_))
                    .then_some(parked.running.run)
            })
        })
    }

    /// Resumes each handler waiting on the ending an `intent.ended` tells of, with the intent as
    /// it ended. Two runs that called one operation while its try was in flight wait on the one
    /// ending.
    fn resume_awaiting(&mut self, observation: &Observation, ended: Option<&Operation>) {
        if observation.kind != Kind::IntentEnded {
            return;
        }
        while self.resume_one_awaiting(observation, ended) {}
    }

    /// Resumes one such handler. False when none waits on that ending.
    fn resume_one_awaiting(
        &mut self,
        observation: &Observation,
        ended: Option<&Operation>,
    ) -> bool {
        let Some(to) = &observation.to else { return false };
        let named = observation
            .body
            .get("operation")
            .and_then(Json::as_str)
            .zip(observation.body.get("submission").and_then(Json::as_u64));
        let Some((ended_operation, ended_submission)) = named else { return false };
        let Some(index) = self.slots.iter().position(|slot| slot.hears(to)) else { return false };
        let Some(loaded) = self.slots[index].loaded.as_mut().filter(|l| l.stopped.is_none()) else {
            return false;
        };
        let Some(at) = loaded.parked.iter().position(|parked| {
            matches!(&parked.waits, Waits::Intent { operation, submission }
                if operation == ended_operation && *submission == ended_submission)
        }) else {
            return false;
        };
        let running = loaded.parked.remove(at).running;
        let intent = ended
            .filter(|ended| ended.submission == Some(ended_submission))
            .map(|ended| plugin::intent_table(&loaded.lua, ended_operation, ended, false));
        let result = match intent {
            Some(intent) => intent.map_err(|error| describe(&error)),
            None => Err(format!(
                "The operation `{ended_operation}` was forgotten while its handler \
                 waited for it to end. Forget an operation once nothing waits on it."
            )),
        };
        self.resume_waiting(index, running, result);
        true
    }

    pub fn exec_finished(&mut self, id: ExecId, result: &ExecResult) {
        if self.quiesced {
            return;
        }
        let found = self.slots.iter().enumerate().find_map(|(index, slot)| {
            let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
            let mut state = loaded.shared.state();
            let callback = state.execs.remove(&id)?;
            state.counters.exec_finished(result);
            Some((index, callback))
        });
        let Some((index, callback)) = found else { return };
        let loaded = self.slots[index].loaded.as_mut().expect("the exec's plugin is loaded");
        if let Some(callback) = callback {
            let disabled = loaded
                .shared
                .state()
                .exec_breakers
                .get(&callback.at)
                .is_some_and(Breaker::is_disabled);
            if !disabled {
                match plugin_io::exec_table(&loaded.lua, result) {
                    Ok(table) => {
                        let handler = Handler::Exec { at: callback.at };
                        let _ = self.run(index, &handler, &callback.function, table);
                    }
                    Err(error) => self.failed_outside_a_handler(index, &error),
                }
            }
        } else if let Some(at) = loaded
            .parked
            .iter()
            .position(|parked| matches!(parked.waits, Waits::Exec(job) if job == id))
        {
            let running = loaded.parked.remove(at).running;
            let result = plugin_io::exec_table(&loaded.lua, result);
            if let Err(error) = &result {
                self.failed_outside_a_handler(index, error);
            }
            self.resume_waiting(index, running, result.map_err(|error| describe(&error)));
        }
        self.settle();
    }

    pub fn process_event(&mut self, event: ProcessEvent) {
        if self.quiesced {
            if let ProcessEvent::PidExited(id, exit) = event {
                self.held_pid_exits.push((id, exit));
            }
            return;
        }
        match event {
            ProcessEvent::SpawnStarted(id, result) => self.spawn_started(id, result),
            ProcessEvent::Lines(id, batches) => {
                for batch in batches {
                    let Some((index, callback)) = self.spawn_lines(id, batch.dropped) else {
                        break;
                    };
                    if let Some(callback) = callback {
                        self.call_process(index, callback, batch.lines.len() as u64, |lua| {
                            plugin_process::batch_table(lua, &batch)
                        });
                    }
                }
            }
            ProcessEvent::SpawnExited(id, exit) => {
                let found = self.slots.iter().enumerate().find_map(|(index, slot)| {
                    let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
                    let spawn = loaded.shared.state().spawns.remove(&id)?;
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
                    loaded.shared.log_spawn("plugin.spawn.exited", id, record);
                    Some((index, spawn.exit))
                });
                if let Some((index, Some(callback))) = found {
                    self.call_process(index, callback, 0, |lua| {
                        plugin_process::exit_table(lua, &exit)
                    });
                }
            }
            ProcessEvent::PidExited(id, exit) => {
                let found = self.slots.iter().enumerate().find_map(|(index, slot)| {
                    let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
                    Some((index, loaded.shared.state().pid_watches.remove(&id)?))
                });
                if let Some((index, callback)) = found {
                    self.call_process(index, callback, 0, |lua| {
                        plugin_process::pid_exit_table(lua, exit)
                    });
                }
            }
        }
        self.settle();
    }

    fn spawn_started(&mut self, id: ProcessId, result: Result<(), crate::host::IoFailure>) {
        let Some((index, loaded, handle)) =
            self.slots.iter_mut().enumerate().find_map(|(index, slot)| {
                let loaded = slot.loaded.as_mut().filter(|loaded| loaded.stopped.is_none())?;
                let handle = {
                    let mut state = loaded.shared.state();
                    let spawn = state.spawns.get_mut(&id)?;
                    if result.is_err() {
                        spawn.exit = None;
                    }
                    spawn.start_handle.take()?
                };
                Some((index, loaded, handle))
            })
        else {
            return;
        };
        let Some(at) = loaded
            .parked
            .iter()
            .position(|parked| matches!(parked.waits, Waits::Spawn(job) if job == id))
        else {
            loaded.shared.stop_spawn(id, "cancelled");
            return;
        };
        let running = loaded.parked.remove(at).running;
        let answer = match result {
            Ok(()) => Ok((Some(handle), None)),
            Err(failure) => {
                plugin_io::failure_table(&loaded.lua, &failure).map(|error| (None, Some(error)))
            }
        };
        if let Err(error) = &answer {
            self.failed_outside_a_handler(index, error);
        }
        self.resume_waiting(index, running, answer.map_err(|error| describe(&error)));
    }

    fn spawn_lines(&self, id: ProcessId, dropped: u64) -> Option<(usize, Option<ProcessCallback>)> {
        self.slots.iter().enumerate().find_map(|(index, slot)| {
            let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
            let mut state = loaded.shared.state();
            let callback = state.spawns.get(&id)?.lines.clone();
            state.spawn_lines_dropped = state.spawn_lines_dropped.saturating_add(dropped);
            Some((index, callback))
        })
    }

    fn call_process(
        &mut self,
        index: usize,
        callback: ProcessCallback,
        delivered_lines: u64,
        table: impl FnOnce(&Lua) -> mlua::Result<Table>,
    ) {
        let Some(loaded) = &self.slots[index].loaded else { return };
        {
            let state = loaded.shared.state();
            if !state.settings.enabled_for(callback.pane.as_deref())
                || state
                    .process_breakers
                    .get(&(callback.kind, callback.at.clone()))
                    .is_some_and(Breaker::is_disabled)
            {
                return;
            }
        }
        match table(&loaded.lua) {
            Ok(args) => {
                if delivered_lines > 0 {
                    let mut state = loaded.shared.state();
                    state.spawn_lines_delivered =
                        state.spawn_lines_delivered.saturating_add(delivered_lines);
                }
                let handler =
                    Handler::Process { kind: callback.kind, at: callback.at, pane: callback.pane };
                let _ = self.run(index, &handler, &callback.function, args);
            }
            Err(error) => self.failed_outside_a_handler(index, &error),
        }
    }

    fn resume_waiting(
        &mut self,
        index: usize,
        running: Running,
        result: Result<impl IntoLuaMulti, String>,
    ) {
        let run = running.run;
        let ran = match result {
            Ok(table) => {
                let may_ask = running.may_ask;
                self.step(index, running, table, may_ask)
            }
            Err(error) => self.ended(index, &running, Outcome::failed(1, error)),
        };
        if ran != Ran::Waits(run) {
            self.awaited.remove(&run);
            self.finished.push((run, ran));
        }
    }

    pub fn resume(&mut self) {
        self.quiesced = false;
        for index in 0..self.slots.len() {
            let Some(loaded) = &self.slots[index].loaded else { continue };
            let spawns = std::mem::take(&mut loaded.shared.state().handed_off_spawns);
            for callback in spawns {
                let exit = SpawnExit { reason: Some("handoff"), ..SpawnExit::default() };
                self.call_process(index, callback, 0, |lua| plugin_process::exit_table(lua, &exit));
            }
        }
        for (id, exit) in std::mem::take(&mut self.held_pid_exits) {
            self.process_event(ProcessEvent::PidExited(id, exit));
        }
        while let Some(batch) = self.held.pop_front() {
            self.deliver_batch(batch);
        }
        self.deliver_deferred_endings();
    }

    pub fn action_revision(&self) -> u64 {
        self.action_revision
    }

    pub fn set_workstation(&mut self, workstation: bool) {
        self.workstation = workstation;
    }

    pub fn link_rules(&self) -> impl Iterator<Item = zeno_core::link_rules::PluginLinkRule> + '_ {
        self.running().flat_map(|loaded| loaded.shared.state().link_rules.clone())
    }

    pub fn link_rule_failures(&self) -> impl Iterator<Item = (&PluginId, Option<&str>)> + '_ {
        self.slots.iter().filter_map(|slot| {
            crate::link_rule::layer(slot.source.layer)?;
            matches!(slot.report.outcome, LoadOutcome::Failed { .. })
                .then(|| (slot.source.id(), slot.link_rule_problem.as_deref()))
        })
    }

    /// What another thread sets to stop plugins' handlers while this runtime runs them.
    pub fn use_interrupts(&mut self, interrupts: Arc<Interrupts>) {
        self.env.set_interrupts(interrupts);
    }

    pub fn group_defaults_revision(&self) -> u64 {
        self.group_defaults_revision
    }

    /// Every running plugin's declaration, merged field by field: built-in plugins first, then
    /// pushed, then the user's, and by plugin name within a layer, so a later one's field wins.
    pub fn group_defaults(&self) -> GroupDefaults {
        let mut running: Vec<&Loaded> = self.running().collect();
        running.sort_by_key(|loaded| (loaded.shared.source.layer, loaded.shared.id().as_str()));
        let mut combined = GroupDefaults::default();
        for loaded in running {
            if let Some(defaults) = &loaded.shared.state().group_defaults {
                combined.overlay(defaults);
            }
        }
        combined
    }

    pub fn actions(&self) -> Vec<ActionSpec> {
        self.running()
            .flat_map(|loaded| {
                loaded
                    .shared
                    .state()
                    .actions
                    .iter()
                    .filter(|action| !action.breaker.is_disabled())
                    .map(|action| action.spec.clone())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Every command a person can run. Where two plugins register one name, the later in
    /// layering order has it.
    ///
    /// A package plugin does not take a command name a built-in plugin registers unless its
    /// package's `replaces` lists that name.
    pub fn commands(&self) -> Vec<CommandSpec> {
        let mut names: Vec<String> = Vec::new();
        for loaded in self.running() {
            for command in &loaded.shared.state().commands {
                if !names.contains(&command.spec.name) {
                    names.push(command.spec.name.clone());
                }
            }
        }
        names
            .into_iter()
            .filter_map(|name| {
                let (index, at) = self.command_owner(&name)?;
                let loaded = self.slots[index].loaded.as_ref()?;
                Some(loaded.shared.state().commands[at].spec.clone())
            })
            .collect()
    }

    /// The plugin, by its slot, and the registration in it that `zeno <name>` runs: the last in
    /// layering order to register the name, except that a package plugin does not take a name a
    /// built-in plugin registers unless its package's `replaces` lists it. Listing and running
    /// both ask this, so they never disagree.
    fn command_owner(&self, name: &str) -> Option<(usize, usize)> {
        if crate::command::CORE_CLI_COMMANDS.contains(&name) {
            return None;
        }
        let mut owner = None;
        let mut built_in = self.builtin_commands.contains_key(name);
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(loaded) = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())
            else {
                continue;
            };
            let state = loaded.shared.state();
            let Some(at) = state.commands.iter().position(|command| command.spec.name == name)
            else {
                continue;
            };
            let refused = built_in
                && slot.source.layer == Layer::Package
                && !slot.source.replaces.iter().any(|listed| listed == name);
            if !refused {
                owner = Some((index, at));
            }
            built_in |= slot.source.layer == Layer::Builtin;
        }
        owner
    }

    pub fn shadowed_commands(&self, plugin: &PluginId) -> Vec<String> {
        let Some(loaded) = self.running().find(|loaded| loaded.shared.id() == plugin) else {
            return Vec::new();
        };
        let winners = self.commands();
        loaded
            .shared
            .state()
            .commands
            .iter()
            .filter(|command| {
                !winners
                    .iter()
                    .any(|winner| winner.name == command.spec.name && &winner.plugin == plugin)
            })
            .map(|command| command.spec.name.clone())
            .collect()
    }

    fn running(&self) -> impl Iterator<Item = &Loaded> {
        self.slots
            .iter()
            .filter_map(|slot| slot.loaded.as_ref())
            .filter(|loaded| loaded.stopped.is_none())
    }

    /// Which observation kinds any loaded listener wants, so the daemon builds no others.
    pub fn wanted(&self) -> Wanted {
        let mut wanted = Wanted::NONE;
        for loaded in self.running() {
            // The runtime acts on these itself, whatever the plugin listens for: they move
            // and delete a pane's stored entries and let its timers run again.
            for kind in [Kind::PaneOpened, Kind::PaneClosed, Kind::PaneForgotten, Kind::Resync] {
                wanted.add(kind);
            }
            let state = loaded.shared.state();
            for watch in &state.watches {
                // A watch follows which panes its filter matches, and a pane's machine going.
                wanted.add(Kind::PaneChanged);
                wanted.add(Kind::MachineChanged);
                for kind in Kind::NAMED {
                    if watch.hears(kind.name()) {
                        wanted.add(*kind);
                    }
                }
            }
            for listener in &state.listeners {
                for kind in Kind::NAMED {
                    if listener.pattern.matches(kind.name()) {
                        wanted.add(*kind);
                    }
                }
                if listener.pattern.hears_plugins() {
                    wanted.add(Kind::Plugin);
                }
            }
        }
        wanted
    }

    /// Runs an action for a caller that cannot show the person a question, so asking one raises
    /// in its handler.
    pub fn run_action(&mut self, action: &str, call: &Call) -> Outcome {
        match self.begin_action(action, call, false) {
            Ran::Done(outcome) => outcome,
            Ran::Asks(prompt) => {
                self.take_prompt(prompt.id);
                Outcome::failed(1, "The action asked a caller that cannot be asked.")
            }
            Ran::Waits(run) => self.drop_waiting(run),
        }
    }

    /// Loads the card of `plugin`'s link rule `rule` for the match in `call`. A finished run's
    /// `json` is the card, or none when the function had nothing to show.
    pub fn start_link_preview(&mut self, plugin: &str, rule: &str, call: &Call) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let found = self.slots.iter().enumerate().find_map(|(index, slot)| {
            let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
            if slot.source.id().as_str() != plugin {
                return None;
            }
            let state = loaded.shared.state();
            let at = state.link_loaders.iter().position(|loader| loader.rule == rule)?;
            let preview = &state.link_loaders[at];
            Some((index, at, preview.func.clone(), preview.breaker.is_disabled()))
        });
        let Some((index, at, func, disabled)) = found else {
            return Ran::failed(2, format!("`{plugin}` has no link rule `{rule}` that loads."));
        };
        if disabled {
            return Ran::failed(
                1,
                format!(
                    "The preview of `{rule}` kept failing and is off until its plugin is reloaded."
                ),
            );
        }
        let args = JsonMap::new();
        let ran = self.start(index, Handler::LinkLoader(at), &func, rule, call, &args, None, false);
        self.settle();
        ran
    }

    /// Ends a preview that waited past its caller's limit, and cancels the subprocess it waits
    /// on. Its rule is charged a failure.
    pub fn give_up(&mut self, run: u64, why: &str) {
        let waiting = self.slots.iter().enumerate().find_map(|(index, slot)| {
            let parked = &slot.loaded.as_ref()?.parked;
            let parked = parked.iter().find(|parked| parked.running.run == run)?;
            Some((index, parked.running.handler.clone()))
        });
        self.drop_waiting(run);
        self.finished.retain(|(finished, _)| *finished != run);
        if let Some((index, handler)) = waiting {
            let now = self.env.clock.monotonic();
            self.settle_breaker(index, &handler, Some(&("wall", why.to_string())), None, now);
        }
    }

    /// Ends a run that waits on an intent, for a caller that cannot wait for it.
    fn drop_waiting(&mut self, run: u64) -> Outcome {
        self.awaited.remove(&run);
        for loaded in self.slots.iter_mut().filter_map(|slot| slot.loaded.as_mut()) {
            loaded.parked.retain(|parked| {
                if parked.running.run != run {
                    return true;
                }
                match parked.waits {
                    Waits::Exec(id) => loaded.shared.cancel_exec(id),
                    Waits::Spawn(id) => loaded.shared.stop_spawn(id, "cancelled"),
                    _ => {}
                }
                false
            });
        }
        Outcome::failed(1, "The handler waited on an intent for a caller that cannot wait.")
    }

    /// Runs an action until it finishes or asks the person, for a caller that shows the
    /// question and answers with [`Runtime::answer_prompt`]. Only a call that is `interactive`
    /// is asked anything.
    pub fn start_action(&mut self, action: &str, call: &Call) -> Ran {
        self.begin_action(action, call, call.interactive)
    }

    /// Runs an action until it finishes or waits on an intent, for a caller with no window to
    /// show a question at, so asking one raises in its handler.
    pub fn start_action_without_window(&mut self, action: &str, call: &Call) -> Ran {
        self.begin_action(action, call, false)
    }

    fn begin_action(&mut self, action: &str, call: &Call, may_ask: bool) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let found = self.slots.iter().enumerate().find_map(|(index, slot)| {
            let loaded = slot.loaded.as_ref().filter(|loaded| loaded.stopped.is_none())?;
            let state = loaded.shared.state();
            let at = state.actions.iter().position(|registered| registered.spec.id == action)?;
            let registered = &state.actions[at];
            Some((
                index,
                at,
                registered.spec.clone(),
                registered.func.clone(),
                registered.breaker.is_disabled(),
            ))
        });
        let Some((index, at, spec, func, disabled)) = found else {
            return Ran::failed(
                2,
                format!("There is no action `{action}`. `zeno action list` names them."),
            );
        };
        if disabled {
            return Ran::failed(
                1,
                format!(
                    "The action `{action}` kept failing and is off until its plugin is reloaded."
                ),
            );
        }
        if spec.interactive && !call.interactive {
            return Ran::failed(
                2,
                format!(
                    "needs_window: the action `{action}` asks the person at a window, and was \
                     asked for by the {}; run it from the omni bar or a key.",
                    call.caller.as_str()
                ),
            );
        }
        if call.window.is_some() && spec.run_on != ActionRunOn::Workstation {
            return Ran::failed(
                2,
                format!("The action `{action}` is unavailable on the workstation."),
            );
        }
        let window_pane = call.window.as_ref().and_then(|window| window.pane.as_ref());
        match (spec.pane, &call.pane, &call.link) {
            (PaneUse::Required, None, None) if window_pane.is_none() => {
                return Ran::failed(
                    2,
                    format!("The action `{action}` needs a pane. Pass `--pane`."),
                );
            }
            (PaneUse::None, Some(_), None) => {
                return Ran::failed(2, format!("The action `{action}` takes no pane."));
            }
            _ => {}
        }
        let args = match call.link.as_ref().map_or_else(
            || spec.read_args(&call.args, self.env.clock.as_ref()),
            |_| Ok(JsonMap::new()),
        ) {
            Ok(args) => args,
            Err(error)
                if call.caller.is_gesture()
                    && !spec.interactive
                    && !(spec.args.is_empty() && call.args.is_empty()) =>
            {
                return Ran::failed(2, error + &run_with_arguments(action));
            }
            Err(error) => return Ran::failed(2, error),
        };
        let ran = self.start(index, Handler::Action(at), &func, action, call, &args, None, may_ask);
        self.settle();
        ran
    }

    /// Starts an action's or a command's handler in a thread of its own, so that it can be
    /// suspended.
    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        index: usize,
        handler: Handler,
        func: &Function,
        name: &str,
        call: &Call,
        args: &JsonMap,
        command: Option<&(JsonMap, bool)>,
        may_ask: bool,
    ) -> Ran {
        let started = self.env.clock.monotonic();
        let begun = self.context(index, call, args, command).and_then(|context| {
            let Some(loaded) = &self.slots[index].loaded else {
                return Err("the plugin is not loaded".to_string());
            };
            let thread =
                loaded.lua.create_thread(func.clone()).map_err(|error| describe(&error))?;
            Ok((context, thread))
        });
        match begun {
            Ok((context, thread)) => {
                self.last_run += 1;
                let running = Running {
                    thread,
                    handler,
                    name: name.to_string(),
                    call: call.clone(),
                    started,
                    run: self.last_run,
                    may_ask,
                    cpu: Duration::ZERO,
                };
                self.step(index, running, context, may_ask)
            }
            Err(error) => {
                let outcome = Outcome::failed(1, error);
                let (event, what) = handler.logged_as();
                self.log_invocation(event, index, what, name, call, &outcome, started);
                Ran::Done(outcome)
            }
        }
    }

    /// The prompts handlers are suspended on, oldest first.
    pub fn prompts(&self) -> Vec<Prompt> {
        let mut prompts: Vec<Prompt> = self
            .slots
            .iter()
            .filter_map(|slot| slot.loaded.as_ref())
            .flat_map(|loaded| loaded.parked.iter().filter_map(Parked::prompt).cloned())
            .collect();
        prompts.sort_by_key(|prompt| prompt.id);
        prompts
    }

    /// Resumes the handler suspended on prompt `id` with the person's reply, or none when they
    /// dismissed it. A prompt that is gone, because its plugin was reloaded since, answers as a
    /// failed action.
    pub fn answer_prompt(&mut self, id: u64, reply: Option<PluginReply>) -> Ran {
        self.resume_prompt(id, reply, true)
    }

    /// Resumes the handler suspended on prompt `id` with no answer, when nobody is left to show
    /// another question to: asking again raises in it, as asking does wherever no window can
    /// show a question. Dismissing each in turn would never end for a handler that asks until
    /// it is answered.
    pub fn abandon_prompt(&mut self, id: u64) -> Outcome {
        match self.resume_prompt(id, None, false) {
            Ran::Done(outcome) => outcome,
            Ran::Asks(prompt) => {
                self.take_prompt(prompt.id);
                Outcome::failed(1, "The action asked with nobody left to answer.")
            }
            Ran::Waits(run) => self.drop_waiting(run),
        }
    }

    fn resume_prompt(&mut self, id: u64, reply: Option<PluginReply>, may_ask: bool) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let Some((index, prompt, running)) = self.take_prompt(id) else {
            return Ran::failed(
                1,
                "That question is no longer open: its plugin was reloaded or stopped after asking.",
            );
        };
        if self.slots[index].loaded.as_ref().is_none_or(|loaded| loaded.stopped.is_some()) {
            return Ran::failed(1, "The plugin that asked has stopped.");
        }
        let answer = prompt.asks.accepts(reply);
        let ran = self.step(index, running, answer, may_ask);
        self.settle();
        ran
    }

    /// Whether a running plugin waits on prompt `id`: one that stopped or reloaded does not.
    pub fn awaits_answer(&self, id: u64) -> bool {
        self.slots.iter().filter_map(|slot| slot.loaded.as_ref()).any(|loaded| {
            loaded.stopped.is_none()
                && loaded.parked.iter().any(|parked| parked.prompt().is_some_and(|p| p.id == id))
        })
    }

    fn take_prompt(&mut self, id: u64) -> Option<(usize, Prompt, Running)> {
        self.slots.iter_mut().enumerate().find_map(|(index, slot)| {
            let loaded = slot.loaded.as_mut()?;
            let at = loaded
                .parked
                .iter()
                .position(|parked| parked.prompt().is_some_and(|prompt| prompt.id == id))?;
            match loaded.parked.remove(at) {
                Parked { waits: Waits::Prompt(prompt), running } => Some((index, prompt, running)),
                Parked {
                    waits: Waits::Intent { .. } | Waits::Exec(_) | Waits::Spawn(_), ..
                } => None,
            }
        })
    }

    /// Starts or resumes a handler's thread, and parks it if it asked the person or waits on
    /// an intent.
    fn step(
        &mut self,
        index: usize,
        mut running: Running,
        args: impl IntoLuaMulti,
        may_ask: bool,
    ) -> Ran {
        let room = self.slots[index]
            .loaded
            .as_ref()
            .is_some_and(|loaded| loaded.parked.len() < MOST_WAITING);
        let suspending = Suspending {
            thread: running.thread.to_pointer().addr(),
            room,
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
        };
        running.may_ask = may_ask;
        let thread = running.thread.clone();
        let before = self.env.clock.thread_cpu();
        let (result, left) = self.run_suspending(index, &running.handler, suspending, || {
            thread.resume::<MultiValue>(args)
        });
        running.cpu += self.env.clock.thread_cpu().saturating_sub(before);
        let suspended = matches!(thread.status(), ThreadStatus::Resumable);
        let (asked, awaited, exec, spawn) = left.map_or((None, None, None, None), |left| {
            (left.asked, left.awaited, left.exec, left.spawn)
        });
        let call_cpu = self.env.limits().call_cpu;
        let step_failed = result.is_err();
        let waits = match (&result, asked, awaited, exec, spawn) {
            (Ok(_), Some(asks), _, _, _) if suspended => {
                self.last_prompt += 1;
                Some(Waits::Prompt(Prompt {
                    id: self.last_prompt,
                    plugin: self.slots[index].source.id().clone(),
                    layer: self.slots[index].source.layer,
                    asks,
                }))
            }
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
            (Ok(_), Some(waits)) => {
                let ran = match &waits {
                    Waits::Prompt(prompt) => Ran::Asks(prompt.clone()),
                    Waits::Intent { .. } | Waits::Exec(_) | Waits::Spawn(_) => {
                        self.awaited.insert(running.run);
                        Ran::Waits(running.run)
                    }
                };
                if let Some(loaded) = &mut self.slots[index].loaded {
                    loaded.parked.push(Parked { waits, running });
                }
                return ran;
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
        if let Some(id) = exec
            && let Some(loaded) = &self.slots[index].loaded
        {
            loaded.shared.cancel_exec(id);
        }
        if !step_failed {
            self.settle_preview(index, &running.handler, &outcome);
        }
        self.ended(index, &running, outcome)
    }

    fn loaded_card(&self, returned: &MultiValue) -> Outcome {
        let most = self.env.limits().loaded_card_bytes;
        match crate::link_rule::returned_card(returned, most) {
            Ok(json) => Outcome { json, ..Outcome::default() },
            Err(wrong) => Outcome::failed(1, wrong),
        }
    }

    /// Tells a preview's breaker how a run ended whose last step raised nothing.
    fn settle_preview(&mut self, index: usize, handler: &Handler, outcome: &Outcome) {
        if matches!(handler, Handler::LinkLoader(_)) {
            let failure = (outcome.exit != 0).then(|| ("error", outcome.stderr.clone()));
            let now = self.env.clock.monotonic();
            self.settle_breaker(index, handler, failure.as_ref(), None, now);
        }
    }

    fn ended(&self, index: usize, running: &Running, outcome: Outcome) -> Ran {
        let (event, what) = running.handler.logged_as();
        self.log_invocation(
            event,
            index,
            what,
            &running.name,
            &running.call,
            &outcome,
            running.started,
        );
        Ran::Done(outcome)
    }

    /// Runs a command for a caller that cannot wait on an intent with it.
    pub fn run_command(&mut self, argv: &[String], call: &Call) -> Outcome {
        match self.start_command(argv, call) {
            Ran::Done(outcome) => outcome,
            // Unreachable while a command's step is never let ask; the prompt is not left parked.
            Ran::Asks(prompt) => {
                self.take_prompt(prompt.id);
                Outcome::failed(1, "The command asked a caller that cannot be asked.")
            }
            Ran::Waits(run) => self.drop_waiting(run),
        }
    }

    /// Runs a command until it finishes or waits on an intent, for a caller that reads how it
    /// went on from [`Runtime::take_finished`].
    pub fn start_command(&mut self, argv: &[String], call: &Call) -> Ran {
        self.begin_command(argv, call).unwrap_or_else(Ran::Done)
    }

    /// What `zeno <name>` answers when no running plugin has the command.
    fn no_command(&self, name: &str) -> Outcome {
        let not_running = self.builtin_commands.get(name).and_then(|plugin| {
            let slot = self.slots.iter().find(|slot| slot.source.id() == plugin)?;
            let why = match (&slot.report.outcome, &slot.loaded) {
                (LoadOutcome::NotLoaded(reason), _) => reason.explained(plugin),
                (LoadOutcome::Failed { error }, _) => format!("It did not load: {error}"),
                (LoadOutcome::Loaded { .. }, Some(loaded)) => {
                    format!("It stopped: {}.", loaded.stopped.as_ref()?)
                }
                (LoadOutcome::Loaded { .. }, None) => return None,
            };
            Some(format!(
                "`zeno {name}` comes from the `{plugin}` plugin, which is not running. {why}"
            ))
        });
        match not_running {
            Some(why) => Outcome::failed(1, why),
            None => Outcome::failed(2, format!("zeno has no command `{name}`. Try `zeno --help`.")),
        }
    }

    fn begin_command(&mut self, argv: &[String], call: &Call) -> Result<Ran, Outcome> {
        if self.quiesced {
            return Err(Outcome::failed(75, HANDING_OVER));
        }
        let Some((name, words)) = argv.split_first() else {
            return Err(Outcome::failed(2, "No command was named."));
        };
        if crate::command::CORE_CLI_COMMANDS.contains(&name.as_str()) {
            return Err(Outcome::failed(2, format!("`zeno {name}` is a core command.")));
        }
        let found = self.command_owner(name).and_then(|(index, at)| {
            let loaded = self.slots[index].loaded.as_ref()?;
            let state = loaded.shared.state();
            let registered = &state.commands[at];
            Some((
                index,
                at,
                registered.spec.clone(),
                registered.runs.clone(),
                registered.breaker.is_disabled(),
            ))
        });
        let Some((index, at, spec, runs, disabled)) = found else {
            return Err(self.no_command(name));
        };
        if disabled {
            return Err(Outcome::failed(
                1,
                format!("`zeno {name}` kept failing and is off until its plugin is reloaded."),
            ));
        }
        let (path, mut flags, positional, json) = match spec.read(
            words,
            call.command_pane.as_deref().or(call.pane.as_deref()),
            self.env.clock.as_ref(),
        ) {
            Ok(Parsed::Run { path, flags, args: positional, json }) => {
                (path, flags, positional, json)
            }
            Ok(Parsed::Help(help)) => return Err(Outcome { stdout: help, ..Outcome::default() }),
            Err(error) => return Err(Outcome::failed(2, error)),
        };
        if let Some(pane) = &call.command_pane {
            if !spec.accepts_pane(words) {
                return Err(Outcome::failed(2, "the command does not take a target pane"));
            }
            flags.insert("pane".to_string(), Json::String(pane.clone()));
        }
        let Some(func) = runs.get(&path) else {
            let called = if path.is_empty() { name.clone() } else { format!("{name} {path}") };
            return Err(Outcome::failed(
                2,
                format!("`zeno {called}` does nothing by itself. Try `zeno {called} --help`."),
            ));
        };
        let command = (flags, json || call.json);
        let ran = self.start(
            index,
            Handler::Command(at),
            func,
            name,
            call,
            &positional,
            Some(&command),
            false,
        );
        self.settle();
        Ok(ran)
    }

    /// The `ctx` an action's or a command's handler is given.
    fn context(
        &self,
        index: usize,
        call: &Call,
        args: &JsonMap,
        command: Option<&(JsonMap, bool)>,
    ) -> Result<Table, String> {
        let Some(loaded) = &self.slots[index].loaded else {
            return Err("the plugin is not loaded".to_string());
        };
        let lua = &loaded.lua;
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

    #[allow(clippy::too_many_arguments)]
    fn log_invocation(
        &self,
        event: &str,
        index: usize,
        what: &str,
        name: &str,
        call: &Call,
        outcome: &Outcome,
        started: Duration,
    ) {
        // Never the arguments: a prompt typed to a command is text the run log promises not
        // to hold.
        let mut record = fields([
            ("plugin", self.slots[index].source.id().to_string()),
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

    pub fn source_in_layer(&self, id: &PluginId, layer: Layer) -> Option<&PluginSource> {
        let matches = |source: &&PluginSource| source.id() == id && source.layer == layer;
        self.slots
            .iter()
            .map(|slot| &slot.source)
            .find(matches)
            .or_else(|| self.sources.iter().find(matches))
    }

    pub fn status(&self) -> Vec<PluginStatus> {
        let mut statuses: Vec<PluginStatus> = self.shadowed.iter().map(not_running).collect();
        for slot in self.slots.iter().filter(|slot| !self.evaluates(&slot.source)) {
            let Some(loaded) = &slot.loaded else {
                statuses.push(not_running(&slot.report));
                continue;
            };
            let state = loaded.shared.state();
            let kept = (slot.source.layer == Layer::Ephemeral)
                .then(|| self.ephemeral.iter().find(|kept| kept.source == slot.source))
                .flatten();
            let disabled = disabled_handlers(&state);
            let impact = impact_of(&slot.source);
            let (health, problem) = match (&loaded.stopped, disabled.first()) {
                (Some(why), _) => (
                    Health::Stopped,
                    Some(format!("It was stopped: {why}. {impact} until the plugin is reloaded.")),
                ),
                (None, Some(first)) => (
                    Health::Degraded,
                    Some(format!(
                        "`{}` at `{}` failed {} times and was stopped. Last error: `{}`. {impact} \
                         until the plugin is reloaded.",
                        first.handler, first.at, first.failures, first.last_error
                    )),
                ),
                (None, None) => (Health::Ok, None),
            };
            let registered = |handler: String, at: &str| Registered { handler, at: at.to_string() };
            let counters = &state.counters;
            let memory_bytes = loaded.lua.used_memory();
            statuses.push(PluginStatus {
                plugin: slot.source.id().clone(),
                layer: slot.source.layer,
                version: slot.source.manifest.version.clone(),
                health,
                problem,
                listeners: state
                    .listeners
                    .iter()
                    .map(|l| registered(l.label.clone(), &l.at))
                    .chain(state.watches.iter().map(|w| registered(w.label.clone(), &w.at)))
                    .collect(),
                timers: state.tickers.iter().map(|t| registered(t.label.clone(), &t.at)).collect(),
                actions: state
                    .actions
                    .iter()
                    .map(|a| registered(a.spec.id.clone(), &a.at))
                    .collect(),
                commands: state
                    .commands
                    .iter()
                    .map(|c| registered(c.spec.name.clone(), &c.at))
                    .collect(),
                disabled,
                memory_bytes,
                store_bytes: state.kept.bytes(),
                operations: state.kept.operations().len(),
                operations_forgotten: state.kept.operations().forgotten(),
                spawn_active: u32::try_from(state.spawns.len()).unwrap_or(u32::MAX),
                spawn_total: state.spawn_total,
                spawn_lines_delivered: state.spawn_lines_delivered,
                spawn_lines_dropped: state.spawn_lines_dropped,
                invocations_total: counters.invocations_total,
                errors_total: counters.errors_total,
                breaker_trips_total: counters.breaker_trips_total,
                slow_handlers_total: counters.slow_handlers_total,
                cpu_us_total: counters.cpu_us_total,
                cpu_us_max: counters.cpu_us_max,
                memory_peak_bytes: counters.memory_peak_bytes.max(memory_bytes as u64),
                exec_active: u32::try_from(state.execs.len()).unwrap_or(u32::MAX),
                exec_total: counters.exec_total,
                exec_failed: counters.exec_failed,
                exec_timed_out: counters.exec_timed_out,
                exec_slowest_ms: counters.exec_slowest_ms,
                intents_called: counters.intents_called,
                intents_refused: counters.intents_refused,
                recent_errors: counters.recent_errors.iter().cloned().collect(),
                shadows: slot.report.shadows,
                owner_pane: kept.and_then(|kept| kept.owner_pane.clone()),
                expires_at_ms: kept.and_then(|kept| kept.expires_at_ms),
            });
        }
        statuses
    }
}

fn disabled_handlers(state: &plugin::State) -> Vec<DisabledHandler> {
    let mut disabled = Vec::new();
    let mut note = |handler: String, at: &str, breaker: &Breaker| {
        if breaker.is_disabled() {
            disabled.push(DisabledHandler {
                handler,
                at: at.to_string(),
                failures: breaker.failures(),
                last_error: breaker.last_error().unwrap_or_default().to_string(),
            });
        }
    };
    for listener in &state.listeners {
        note(listener.label.clone(), &listener.at, &listener.breaker);
    }
    for watch in &state.watches {
        note(watch.label.clone(), &watch.at, &watch.breaker);
    }
    for action in &state.actions {
        note(format!("action \"{}\"", action.spec.name), &action.at, &action.breaker);
    }
    for command in &state.commands {
        note(format!("command \"{}\"", command.spec.name), &command.at, &command.breaker);
    }
    for loader in &state.link_loaders {
        note(format!("link rule \"{}\" preview", loader.rule), &loader.at, &loader.breaker);
    }
    for (at, breaker) in &state.after_breakers {
        note("a timer".to_string(), at, breaker);
    }
    for ((kind, at), breaker) in &state.process_breakers {
        note(kind.label().to_string(), at, breaker);
    }
    disabled
}

/// What a plugin not loaded costs the person, and what to check, for its log record.
fn not_loaded_because(reason: NotLoaded, source: &PluginSource) -> (&'static str, String) {
    match reason {
        NotLoaded::NeedsApi(api) => (
            "nothing this plugin does happens on this machine",
            format!(
                "the plugin declares API {api}. This Zeno serves {PLUGIN_API_MINIMUM} through \
                 {PLUGIN_API}"
            ),
        ),
        NotLoaded::StoreNewer => (
            "nothing this plugin does happens on this machine",
            "a newer Zeno wrote its stored state, which this one leaves alone: update Zeno \
             here"
                .to_string(),
        ),
        NotLoaded::Disabled | NotLoaded::Shadowed => {
            ("the plugin does not run", "it is turned off in config.toml".to_string())
        }
        NotLoaded::NotReplacing => {
            ("the package's copy of the plugin does not run", not_replacing(source.id()))
        }
        NotLoaded::TurnedOff => (
            "the plugin does not run until the daemon restarts",
            format!("`zeno plugin enable {}` turns it back on", source.id()),
        ),
        NotLoaded::Unfinished => (
            "the plugin does not run until it is turned back on",
            format!(
                "its load had not finished when the last daemon stopped, which may be what \
                 stopped it; `zeno plugin enable {}` loads it again",
                source.id()
            ),
        ),
    }
}

/// What lets a package's plugin `plugin` replace the built-in plugin of its name.
fn not_replacing(plugin: &PluginId) -> String {
    format!(
        "its package may replace the built-in plugin only when config.toml lists it, with \
         `replaces = [\"{plugin}\"]` in the package's [packages.<name>], and `zeno pkg \
         fetch` has run since"
    )
}

/// The status of a plugin that is not running, from why it is not.
fn not_running(report: &LoadReport) -> PluginStatus {
    PluginStatus {
        plugin: report.plugin.clone(),
        layer: report.layer,
        version: report.version.clone(),
        health: match report.outcome {
            LoadOutcome::Failed { .. } => Health::Failed,
            LoadOutcome::NotLoaded(
                NotLoaded::Disabled | NotLoaded::TurnedOff | NotLoaded::Unfinished,
            ) => Health::Disabled,
            _ => Health::NotLoaded,
        },
        problem: match &report.outcome {
            LoadOutcome::Failed { error } => Some(format!("It did not load: {error}")),
            LoadOutcome::NotLoaded(reason) => Some(reason.explained(&report.plugin)),
            LoadOutcome::Loaded { .. } => None,
        },
        listeners: Vec::new(),
        timers: Vec::new(),
        actions: Vec::new(),
        commands: Vec::new(),
        disabled: Vec::new(),
        memory_bytes: 0,
        store_bytes: 0,
        operations: 0,
        operations_forgotten: 0,
        spawn_active: 0,
        spawn_total: 0,
        spawn_lines_delivered: 0,
        spawn_lines_dropped: 0,
        invocations_total: 0,
        errors_total: 0,
        breaker_trips_total: 0,
        slow_handlers_total: 0,
        cpu_us_total: 0,
        cpu_us_max: 0,
        memory_peak_bytes: 0,
        exec_active: 0,
        exec_total: 0,
        exec_failed: 0,
        exec_timed_out: 0,
        exec_slowest_ms: 0,
        intents_called: 0,
        intents_refused: 0,
        recent_errors: Vec::new(),
        shadows: report.shadows,
        owner_pane: None,
        expires_at_ms: None,
    }
}

/// What the person loses while this plugin is broken, as a sentence without its full stop.
fn impact_of(source: &PluginSource) -> String {
    source
        .manifest
        .impact
        .clone()
        .unwrap_or_else(|| format!("What the `{}` plugin does is off", source.id()))
}

/// A plugin's settings from what the host gave and what its manifest declares.
fn settle(source: &PluginSource, settings: &Settings) -> Result<Settled, String> {
    let given = settings.plugins.get(source.id().as_str()).cloned().unwrap_or_default();
    let root = source.manifest.settle(&given.root)?;
    let mut panes = BTreeMap::new();
    for (pane, differs) in &given.panes {
        panes.insert(pane.clone(), settle_pane(source, &given.root, differs)?);
    }
    Ok(Settled { root, panes, pane_placements: settings.pane_placements.clone() })
}

fn settle_pane(
    source: &PluginSource,
    root: &JsonMap,
    differs: &JsonMap,
) -> Result<JsonMap, String> {
    for (key, value) in differs {
        source.manifest.check_pane_setting(key, value)?;
    }
    let mut merged = root.clone();
    merged.extend(differs.clone());
    source.manifest.settle(&merged)
}

/// The table a listener is given: the event's own fields, and what every event carries.
/// The plugin, group and entry of a tracked answer.
fn banner_answer_of(observation: &Observation) -> Option<(&PluginIdentity, &str, u64)> {
    if observation.kind != Kind::MsgAnswered {
        return None;
    }
    let group = observation.body.get("group").and_then(Json::as_str)?;
    let entry = observation.body.get("entry").and_then(Json::as_u64)?;
    Some((observation.to.as_ref()?, group, entry))
}

fn event_table(slot: &Slot, observation: &Observation) -> mlua::Result<Table> {
    let Some(loaded) = &slot.loaded else {
        return Err(mlua::Error::runtime("the plugin is not loaded"));
    };
    let lua = &loaded.lua;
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

/// Saves a plugin's store. On failure a schedule made since the last save is taken back out,
/// because a schedule that is not on disk has not happened.
fn signed(nanos: u128) -> i128 {
    i128::try_from(nanos).unwrap_or(i128::MAX)
}

fn save_now(env: &Env, store: &dyn PluginStore, loaded: &mut Loaded) -> bool {
    let mut state = loaded.shared.state();
    let before = state.timers_before.take();
    state.save_now = false;
    if loaded.shared.source.layer == Layer::Ephemeral {
        state.kept.saved();
        loaded.dirty_since = None;
        return true;
    }
    match store.save(&loaded.kept_as, state.kept.stored()) {
        Ok(()) => {
            state.kept.saved();
            loaded.dirty_since = None;
            true
        }
        Err(error) => {
            if let Some((timers, generations)) = before {
                state.kept.restore_timers(timers);
                state.generations = generations;
            }
            state.kept.mark_dirty();
            // Retried at the next write, which marks the store dirty again.
            loaded.dirty_since = None;
            env.log(
                LogLevel::Warn,
                "plugin.store.write_failed",
                fields([
                    ("plugin", loaded.shared.id().to_string()),
                    ("error", error.to_string()),
                    ("impact", "what the plugin remembered since its last save is lost if the daemon stops now".to_string()),
                    ("check", "the disk the daemon's state is on: is it full or read-only?".to_string()),
                ]),
            );
            false
        }
    }
}
