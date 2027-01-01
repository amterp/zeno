//! The runtime: every loaded plugin's state, in layering order, and what runs their handlers
//! (`docs/lua-plugins.md`, sections 4.2, 4.3, 5.3, 7 and 8).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[cfg(test)]
use mlua::Lua;
use mlua::{MultiValue, Value};
use zeno_core::diagnostics::LogLevel;
use zeno_core::intent::PluginLinkClick;
use zeno_core::plugin_action::{ActionRunOn, ActionTab, ActionWindow, run_with_arguments};
use zeno_core::plugin_prompt::PluginReply;
use zeno_msg::GroupDefaults;

use crate::breaker::Breaker;
use crate::command::{ActionSpec, CommandSpec, PaneUse, Parsed};
use crate::convert::lua_to_json;
use crate::crew::{Crew, Inline, Lane, Seat, StateId, Taken};
pub use crate::diagnostics::RecentError;
use crate::diagnostics::just_changed_threshold;
use crate::host::{
    BannerAnswer, Cause, Clock, ExecId, ExecResult, Host, Json, JsonMap, Kind, Observation, Pane,
    PidExit, PluginId, PluginIdentity, PluginStore, ProcessEvent, ProcessId, ProgramId, Settings,
    Subject, Wanted,
};
use crate::instance::{
    Begin, GONE_WHILE_WAITING, Instance, LinkedBatch, LinkedSettings, Loading, Outgoing, Start,
    Task, TypesRead, Work, save_now,
};
use crate::loader::{Layer, PluginSource};
use crate::pane_code::Told;
use crate::pane_run::TypeCode;
use crate::pane_type::{self, TypeRead};
use crate::plugin::{self, Captured, Env, Interrupts, Limits, Settled, Shared};
use crate::prompt::Prompt;
use crate::store::{Kept, StoreError, Stored};
use crate::{ApiVersion, PLUGIN_API, PLUGIN_API_MINIMUM};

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
    pub(crate) fn failed(exit: i32, message: impl Into<String>) -> Ran {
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
    /// The request that asked for the run, which what it publishes at once is told as from.
    pub cause: Option<Cause>,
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
            cause: None,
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
    pub(crate) fn failed(exit: i32, message: impl Into<String>) -> Outcome {
        Outcome { stderr: message.into(), exit, ..Outcome::default() }
    }

    /// What a script returned: its first value, whatever JSON can say, where a handler's
    /// return is one of the shapes [`Outcome::from_lua`] takes.
    pub(crate) fn of_script(values: &MultiValue) -> Outcome {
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

    pub(crate) fn process_cancelled(reason: &'static str, waiting_for: &str) -> Outcome {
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

    pub(crate) fn from_lua(values: &MultiValue) -> Result<Outcome, String> {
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

struct Loaded {
    id: StateId,
    shared: Arc<Shared>,
}

pub(crate) const HANDING_OVER: &str =
    "Zeno is handing its panes to a newer version. Try again in a moment.";

/// How long a plugin's handler may still run once its state is wanted back.
const TAKE_WITHIN: Duration = Duration::from_millis(250);

/// How long a handoff waits for the plugins to finish what they have begun.
const PAUSE_WITHIN: Duration = Duration::from_secs(5);

/// The same for a daemon that stops, which has every store to save afterwards.
const STOP_WITHIN: Duration = Duration::from_secs(2);

/// A pane type that a file in a plugin's `panes/` defines.
#[derive(Clone, Debug)]
pub struct PluginType {
    /// The plugin's name and the type's: `files.browser`.
    pub name: String,
    pub plugin: PluginIdentity,
    /// What it says about itself, or why no pane can run it.
    pub read: Result<TypeRead, String>,
    /// What runs in each of its panes. The same one until its plugin is loaded again.
    pub code: Option<Arc<TypeCode>>,
    pub first_command: Option<FirstCommand>,
    /// Whether the plugin runs, so that a type which cannot be read has a mistake in its own file.
    pub plugin_runs: bool,
    /// The plugin's own directory, where this machine has it.
    pub directory: Option<PathBuf>,
}

/// What the shell of a new pane runs first, for its type.
#[derive(Clone, Debug)]
pub enum FirstCommand {
    Line(String),
    /// [`TypeCode::first_command`] gives it.
    From(Arc<TypeCode>),
}

/// A run of an action, a command, a link preview or a script.
struct Run {
    state: StateId,
    waits_on_process: bool,
}

/// A question the person has yet to answer, and the run that asked it.
struct Asked {
    run: u64,
    state: StateId,
    prompt: Prompt,
}

/// What arrived while the runtime was quiesced.
enum Held {
    Batch(Vec<Observation>),
    PidExited(ProcessId, PidExit),
    Overlay(zeno_core::overlay::Identity, zeno_core::overlay::Notice),
}

/// A change to a linked machine's pane, before each plugin is told.
struct LinkedChange {
    pane: Arc<Pane>,
    closed: bool,
    /// Whether the settings the plugins hold may not be those for where the pane is now.
    placement_changed: bool,
}

struct Slot {
    source: PluginSource,
    report: LoadReport,
    loaded: Option<Loaded>,
    /// What its pane types say about themselves. None until they have been read.
    types: Option<TypesRead>,
    /// The code of those that have some.
    codes: BTreeMap<String, Arc<TypeCode>>,
    link_rule_problem: Option<String>,
}

impl Slot {
    fn is(&self, plugin: &PluginIdentity) -> bool {
        self.source.identity() == *plugin
    }

    fn first_command(&self, name: &str) -> Option<FirstCommand> {
        let read = self.types.as_ref()?.get(name)?.as_ref().ok()?;
        match read.run.clone()? {
            pane_type::Run::Line(line) => Some(FirstCommand::Line(line)),
            pane_type::Run::Function => {
                let shared = &self.loaded.as_ref()?.shared;
                let code = TypeCode::new(shared, name, read.declaration.clone());
                Some(FirstCommand::From(Arc::new(code)))
            }
        }
    }

    fn keeps_under(&self, plugin: &PluginIdentity) -> bool {
        self.loaded.as_ref().is_some_and(|loaded| loaded.shared.kept_as == *plugin)
    }
}

/// What runs in the panes of those of `types` that have code.
fn codes_of(plugin: Option<&Loaded>, types: &TypesRead) -> BTreeMap<String, Arc<TypeCode>> {
    let Some(Loaded { shared, .. }) = plugin else { return BTreeMap::new() };
    let runs = types.iter().filter_map(|(name, read)| {
        let read = read.as_ref().ok().filter(|read| read.runs_code && read.program.is_none())?;
        let code = TypeCode::new(shared, name, read.declaration.clone());
        Some((name.clone(), Arc::new(code)))
    });
    runs.collect()
}

/// Told the plugin about to load, and none once its load is over.
pub type LoadingMark = Box<dyn FnMut(Option<&PluginId>) + Send>;

#[expect(clippy::struct_excessive_bools, reason = "independent facts about the runtime, one each")]
pub struct Runtime {
    env: Arc<Env>,
    /// Who runs what the plugins do.
    crew: Arc<dyn Crew>,
    slots: Vec<Slot>,
    /// The id the last run of an action or a command was given.
    last_run: u64,
    /// Runs that have neither ended nor asked the person since they last went on.
    runs: BTreeMap<u64, Run>,
    /// What the person was asked and has not answered, by prompt.
    asked: BTreeMap<u64, Asked>,
    /// How runs went on that their callers were told wait, for [`Runtime::take_finished`].
    finished: Vec<(u64, Ran)>,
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
    /// Moved each time what [`Runtime::pane_types`] gives may have changed.
    types_revision: u64,
    workstation: bool,
    loaded_as_workstation: bool,
    settings: Settings,
    quiesced: bool,
    /// What arrived while quiesced.
    held: VecDeque<Held>,
    /// What a plugin held when it was unloaded and its save failed, for its next load.
    unsaved: HashMap<PluginIdentity, Stored>,
    /// What plugins that are to load again had not heard yet.
    unheard: HashMap<PluginId, Vec<Work>>,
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

pub(crate) fn fields<const N: usize>(pairs: [(&str, String); N]) -> BTreeMap<String, String> {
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

pub(crate) fn is_memory_error(error: &mlua::Error) -> bool {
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
        Runtime::with_crew(host, clock, store, limits, Arc::new(Inline::default()))
    }

    /// A runtime whose plugins `crew` runs. One with threads finishes what it is given later:
    /// a run then answers [`Ran::Waits`], and [`Runtime::tend`] is called as the crew says.
    pub fn with_crew(
        host: Box<dyn Host>,
        clock: Arc<dyn Clock>,
        store: Box<dyn PluginStore>,
        limits: Limits,
        crew: Arc<dyn Crew>,
    ) -> Runtime {
        // Here, or the first handler to look at a pane is charged for it and can be reported as slow.
        zeno_api::json::load_schema();
        let started_ms = clock.now_ms();
        Runtime {
            loaded_under: limits.clone(),
            workstation: true,
            loaded_as_workstation: true,
            env: Arc::new(Env::new(host, store, clock, limits, Arc::downgrade(&crew))),
            crew,
            slots: Vec::new(),
            last_run: 0,
            runs: BTreeMap::new(),
            asked: BTreeMap::new(),
            finished: Vec::new(),
            shadowed: Vec::new(),
            sources: Vec::new(),
            ephemeral: Vec::new(),
            evaluating: Vec::new(),
            last_eval: 0,
            started_ms,
            types_revision: 0,
            place_again: false,
            settings: Settings::default(),
            quiesced: false,
            held: VecDeque::new(),
            unsaved: HashMap::new(),
            unheard: HashMap::new(),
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
    pub(crate) fn reference_lua(&mut self) -> Option<Lua> {
        let mut lua = None;
        self.crew.each_at_rest(&mut |_, instance| lua = Some(instance.lua().clone()));
        lua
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
                self.make_way(index);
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
                self.make_way(index);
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
        self.unheard.clear();
        self.slots.sort_by_key(place_of);
        self.catch_up();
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
        let loaded = self
            .slots
            .iter()
            .find(|slot| slot.source == source)
            .and_then(|slot| slot.loaded.as_ref())
            .map(|loaded| (loaded.id, Arc::clone(&loaded.shared)));
        let mut ran = if let Some((state, shared)) = loaded {
            shared.collect_prints();
            let begin =
                Begin::Eval { source: eval.source.clone(), chunk_name: eval.chunk_name.clone() };
            self.begin_run(state, begin, &eval.call, false, true)
        } else {
            Ran::failed(1, "The plugin the script runs as did not load.")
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
        self.load_again(index);
        self.catch_up();
        Some(self.slots[index].report.clone())
    }

    fn load_again(&mut self, index: usize) {
        self.make_way(index);
        let (source, shadows) =
            (self.slots[index].source.clone(), self.slots[index].report.shadows);
        self.slots[index] = self.load_one(source, shadows);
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
            self.catch_up();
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
        let removed = self.env.store.remove_all_but(plugin, &installed);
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
                    self.make_way(index);
                    self.place_again = true;
                }
            }
            let carried = self.unsaved.remove(&by_name);
            let adopted = self.env.store.adopt(heir);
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
        match self.env.store.load(by_name) {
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
        let state = loaded.shared.state();
        if state.stopped.is_some() {
            return true;
        }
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
        self.put_in_force(settings, || {});
    }

    /// As [`Runtime::configure`], and calls `in_force` once no plugin begins anything more under
    /// the settings before. That is soon, however long those that load again take.
    pub fn put_in_force(&mut self, settings: &Settings, in_force: impl FnOnce()) {
        let mut to_load_again = Vec::new();
        let before = std::mem::replace(&mut self.settings, settings.clone());
        self.env.set_settings(settings.clone());
        for index in 0..self.slots.len() {
            let id = self.slots[index].source.id().clone();
            let previous = before.plugins.get(id.as_str());
            let current = settings.plugins.get(id.as_str());
            if previous == current {
                let states = self.panes_of(index).chain(self.state_of(index));
                for shared in states {
                    shared.give_placements(settings.pane_placements.clone());
                }
                continue;
            }
            let settled = settle(&self.slots[index].source, settings);
            // A watch runs again for a change of settings, so a plugin with one is told.
            let told = self.slots[index].loaded.as_ref().filter(|loaded| {
                let state = loaded.shared.state();
                let hears = |listener: &plugin::Listener| {
                    listener.pattern.matches(Kind::ConfigChanged.name())
                };
                state.stopped.is_none()
                    && (!state.watches.is_empty()
                        || state.listeners.iter().any(hears)
                        || !state.spawns.is_empty()
                        || !state.pid_watches.is_empty()
                        || just_changed_threshold(previous, current))
            });
            match (settled, told) {
                (Ok(settled), Some(loaded)) if settled.enabled_for(None) => {
                    loaded.shared.give_settings(settled.clone());
                    for shared in self.panes_of(index) {
                        shared.give_settings(settled.clone());
                        self.post(shared.state_id(), Lane::Event, Task::CatchUp);
                    }
                }
                _ => {
                    if let Some(loaded) = &self.slots[index].loaded {
                        self.crew.hold(loaded.id);
                    }
                    to_load_again.push(index);
                }
            }
        }
        in_force();
        for index in to_load_again {
            self.load_again(index);
            if let Some(id) = self.slots[index].loaded.as_ref().map(|loaded| loaded.id) {
                self.post(id, Lane::Event, Task::CancelTurnedOff);
            }
        }
        self.catch_up();
    }

    fn state_of(&self, index: usize) -> Option<Arc<Shared>> {
        self.slots[index].loaded.as_ref().map(|loaded| Arc::clone(&loaded.shared))
    }

    /// The states that run a type of the plugin at `index` in a pane.
    fn panes_of(&self, index: usize) -> impl Iterator<Item = Arc<Shared>> {
        let plugin = self.slots[index].source.identity();
        self.env.panes().into_iter().filter(move |shared| *shared.identity() == plugin)
    }

    /// Has every plugin hear what waited for it: endings held for panes it is on for now, answers
    /// to its banners, and the runs its watches are owed. Linked machines return their answers
    /// later (`docs/contracts.md`, section 5.9).
    fn catch_up(&mut self) {
        if self.quiesced {
            return;
        }
        self.post_to_each(|_, _| Some((Lane::Event, Task::CatchUp)));
        if self
            .slots
            .iter()
            .filter_map(|slot| slot.loaded.as_ref())
            .any(|l| l.shared.hears_answers())
        {
            self.env.host().ask_linked_banner_answers();
        }
        self.tend();
    }

    fn post(&self, id: StateId, lane: Lane, task: Task) {
        self.env.post(id, lane, task);
    }

    /// Gives each loaded plugin the work `task` makes for it, in layering order.
    fn post_to_each(&mut self, task: impl Fn(&Runtime, &Slot) -> Option<(Lane, Task)>) {
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            let Some(id) = slot.loaded.as_ref().map(|loaded| loaded.id) else { continue };
            if let Some((lane, task)) = task(self, slot) {
                self.post(id, lane, task);
            }
        }
    }

    /// Gives each pane whose type runs the work `task` makes for it.
    fn post_to_panes(&self, task: impl Fn(&Shared) -> Option<(Lane, Task)>) {
        for shared in self.env.panes() {
            if let Some((lane, task)) = task(&shared) {
                self.post(shared.state_id(), lane, task);
            }
        }
    }

    /// Carries on what the plugins left for others, until they leave nothing more. A crew with
    /// threads says when there is something to carry on.
    pub fn tend(&mut self) {
        while let Some(outgoing) = self.env.outbox.take() {
            match outgoing {
                Outgoing::Emitted { from, observation, chain, linked } => {
                    let change = linked.map(|(pane, closed)| self.linked_change(pane, closed));
                    let emitted = || {
                        let observation = observation.clone();
                        let linked = change.as_ref().map(Self::linked_batch);
                        (Lane::Event, Task::Emitted { observation, chain, linked })
                    };
                    self.post_to_each(|_, slot| {
                        let shared = &slot.loaded.as_ref()?.shared;
                        (shared.state_id() != from && shared.has_use_for(&observation))
                            .then(emitted)
                    });
                    self.post_to_panes(|shared| {
                        (shared.state_id() != from && shared.has_use_for(&observation))
                            .then(emitted)
                    });
                }
                Outgoing::Finished { run, ran } => self.run_finished(run, ran),
                Outgoing::WaitsOnProcess { run } => {
                    if let Some(kept) = self.runs.get_mut(&run) {
                        kept.waits_on_process = true;
                    }
                }
                Outgoing::Stopped { state, what, detail } => {
                    let holds = |slot: &&Slot| slot.loaded.as_ref().is_some_and(|l| l.id == state);
                    if let Some(source) = self.slots.iter().find(holds).map(|s| s.source.clone()) {
                        self.note_stopped(&source, &what, detail, String::new(), None);
                    }
                }
                Outgoing::LostRuns { state } => {
                    let lost: Vec<u64> = self
                        .runs
                        .iter()
                        .filter(|(_, kept)| kept.state == state)
                        .map(|(run, _)| *run)
                        .collect();
                    for run in lost {
                        self.run_finished(run, Ran::failed(1, GONE_WHILE_WAITING));
                    }
                }
                Outgoing::Lost { state, dropped } => self.resync_one(state, dropped),
                Outgoing::Types { state, types } => {
                    let holds = |slot: &&mut Slot| {
                        slot.loaded.as_ref().is_some_and(|loaded| loaded.id == state)
                    };
                    if let Some(slot) = self.slots.iter_mut().find(holds) {
                        slot.codes = codes_of(slot.loaded.as_ref(), &types);
                        slot.types = Some(types);
                        self.types_revision += 1;
                    }
                }
                Outgoing::End { state } => {
                    let holds = |slot: &&Slot| slot.loaded.as_ref().is_some_and(|l| l.id == state);
                    if let Some(id) = self.slots.iter().find(holds).map(|s| s.source.id().clone()) {
                        self.end_ephemeral(&id, "plugin.ephemeral.expired", "pane_closed");
                    }
                }
            }
        }
    }

    /// Has the pane types of a plugin read, in Lua states of their own that end with it: a file
    /// that takes long holds up neither the plugin nor the runtime.
    fn read_types(&self, plugin: &Arc<Shared>) {
        if pane_type::files(&plugin.source).is_empty() {
            return;
        }
        let id = self.env.next_state();
        let plugin = Arc::clone(plugin);
        let read = move || {
            let types = pane_type::read_all(&plugin, id);
            plugin.env.outbox.put(Outgoing::Types { state: plugin.state_id(), types });
            None
        };
        self.crew.add(id, Seat::ToMake(Box::new(read)));
        self.crew.post(id, Lane::Event, Work::due());
    }

    fn types_moved(&mut self, source: &PluginSource) {
        if !pane_type::files(source).is_empty() {
            self.types_revision += 1;
        }
    }

    pub fn types_revision(&self) -> u64 {
        self.types_revision
    }

    /// Every pane type the plugins define, or none while the types of one that just loaded are
    /// still being read.
    pub fn pane_types(&self) -> Option<Vec<PluginType>> {
        let mut types = Vec::new();
        for slot in &self.slots {
            let plugin = slot.source.id();
            for name in pane_type::files(&slot.source).into_keys() {
                let read = match (&slot.report.outcome, &slot.types) {
                    (LoadOutcome::Loaded { .. }, None) => return None,
                    (LoadOutcome::Loaded { .. }, Some(types)) => types.get(name)?.clone(),
                    (LoadOutcome::NotLoaded(reason), _) => Err(format!(
                        "The plugin `{plugin}` does not run. {}",
                        reason.explained(plugin)
                    )),
                    (LoadOutcome::Failed { error }, _) => {
                        Err(format!("The plugin `{plugin}` did not load: {error}"))
                    }
                };
                types.push(PluginType {
                    name: format!("{plugin}.{name}"),
                    plugin: slot.source.identity(),
                    code: slot.codes.get(name).filter(|_| read.is_ok()).cloned(),
                    first_command: slot.first_command(name).filter(|_| read.is_ok()),
                    read,
                    plugin_runs: matches!(slot.report.outcome, LoadOutcome::Loaded { .. }),
                    directory: slot.source.directory.clone(),
                });
            }
        }
        Some(types)
    }

    /// Has one plugin that missed events judge everything again.
    fn resync_one(&mut self, state: StateId, dropped: u64) {
        let holds = |slot: &&Slot| slot.loaded.as_ref().is_some_and(|l| l.id == state);
        let plugin = self.slots.iter().find(holds).map(|slot| slot.source.identity());
        let of_pane = || self.env.pane_state(state).map(|shared| shared.identity().clone());
        let Some(identity) = plugin.or_else(of_pane) else { return };
        self.env.log(
            LogLevel::Warn,
            "plugin.events.dropped",
            fields([
                ("plugin", identity.name.to_string()),
                ("dropped", dropped.to_string()),
                ("impact", "the plugin judges every pane and group again from how they stand, rather than from what changed".to_string()),
                ("check", "what kept the plugin from its queue: a handler that waits on a slow disk or a window, or that takes long".to_string()),
            ]),
        );
        let observation = Observation::new(Kind::Resync, Subject::None, self.env.clock.now_ms())
            .with("dropped", dropped)
            .only_for(&identity);
        let observations = Arc::from([observation]);
        self.post(state, Lane::Event, Task::Batch { observations, linked: None });
    }

    /// Gives `token` to the plugin `id` behind what waits for it, to be dropped once the plugin
    /// has done that. Dropped at once when no such plugin runs.
    pub fn pass(&mut self, id: &PluginId, token: impl Send + 'static) {
        let of = |slot: &&Slot| slot.source.id() == id;
        let state = self.slots.iter().rev().find(of).and_then(|slot| slot.loaded.as_ref());
        if let Some(state) = state.map(|loaded| loaded.id) {
            self.post(state, Lane::Event, Task::Passed(Box::new(token)));
        }
    }

    fn run_finished(&mut self, run: u64, ran: Ran) {
        // One nobody waits for any more was told so, which also ends it if it asks.
        let Some(kept) = self.runs.remove(&run) else { return };
        if let Ran::Asks(prompt) = &ran {
            // It asked and was then unloaded, so an answer would reach nobody.
            if !self.running().any(|loaded| loaded.id == kept.state) {
                self.finished.push((run, Ran::failed(1, GONE_WHILE_WAITING)));
                return;
            }
            self.asked.insert(prompt.id, Asked { run, state: kept.state, prompt: prompt.clone() });
        }
        self.finished.push((run, ran));
    }

    /// Retries pending answers after the host restores panes that were unknown at plugin load.
    pub fn ask_banner_answers(&mut self) {
        self.catch_up();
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
        let answers: Arc<[_]> = answers.into();
        self.post_to_each(|_, slot| {
            slot.loaded.as_ref().filter(|loaded| loaded.shared.hears_answers())?;
            let (home, answers) = (home.map(str::to_owned), Arc::clone(&answers));
            Some((Lane::Event, Task::Answers { home, answers, all }))
        });
        self.tend();
    }

    /// Drops a plugin's state, saving its store first. A store that cannot be saved is kept
    /// for the plugin's next load, so a reload during a full disk loses nothing.
    fn unload(&mut self, index: usize) {
        self.make_way(index);
        self.unheard.remove(self.slots[index].source.id());
    }

    /// Unloads a plugin that is to load again, which then hears what this copy had not.
    fn make_way(&mut self, index: usize) {
        let Some(Loaded { id, shared }) = self.slots[index].loaded.take() else { return };
        self.slots[index].types = None;
        self.slots[index].codes.clear();
        self.types_moved(&shared.source);
        let Taken { instance, mut events } = self.crew.take(id, TAKE_WITHIN);
        if let Some(mut instance) = instance {
            instance.cancel_io("cancelled");
        } else {
            self.leave_behind(&shared);
        }
        self.retire_panes(&shared);
        // What a pane has begun to save or publish is done before the store is read for what comes
        // next.
        drop(shared.store().publishing());
        drop(shared.store().saving());
        events.retain(Work::is_for_any_state);
        self.unheard.insert(shared.id().clone(), events);
        self.asked.retain(|_, asked| asked.state != id);
        shared.withdraw();
        {
            let state = shared.state();
            if !state.actions.is_empty() {
                self.env.action_revision.fetch_add(1, Ordering::SeqCst);
            }
            if state.group_defaults.is_some() {
                self.env.group_defaults_revision.fetch_add(1, Ordering::SeqCst);
            }
        }
        if shared.kept().is_dirty() && !save_now(&shared) {
            self.unsaved.insert(shared.kept_as.clone(), shared.kept().stored().clone());
        }
    }

    /// Ends the code that runs in panes for a plugin that is making way. The session starts theirs
    /// again once the types of what comes next are read, and until then no old code may run on the
    /// old store.
    fn retire_panes(&self, plugin: &Shared) {
        let of_it = |pane: &Arc<Shared>| pane.identity() == plugin.identity();
        let panes: Vec<_> = self.env.panes().into_iter().filter(of_it).collect();
        let ids = panes.iter().filter_map(|state| Some(state.pane()?.pane.clone()));
        // Before their code stops, or a key pressed in between would reach nobody.
        self.env.host().pause_panes(&ids.collect::<Vec<_>>());
        plugin.gate.leave_behind();
        // Read again: a pane may have started its code meanwhile.
        for pane in self.env.panes().into_iter().filter(of_it) {
            pane.gate.leave_behind();
            self.post(pane.state_id(), Lane::Input, Task::Pane(Told::Closing { restarts: true }));
        }
    }

    /// Cuts off a state that is stuck in a call, so that the plugin can be loaded again beside it.
    fn leave_behind(&self, shared: &Shared) {
        shared.gate.leave_behind();
        // A save it has begun lands before the store is read for its successor.
        drop(shared.store().saving());
        shared.cancel_io("cancelled");
        self.env.log(
            LogLevel::Warn,
            "plugin.left_behind",
            fields([
                ("plugin", shared.id().to_string()),
                (
                    "impact",
                    "its handler was stuck and does nothing more; its thread is held until the \
                     call it is in returns"
                        .to_string(),
                ),
                ("check", "a file the plugin reads or writes on a disk that hangs".to_string()),
            ]),
        );
    }

    /// Each plugin's state as it is in memory, encoded as its store file is. A handoff sends
    /// this, so that what a failed save left out of the file reaches the successor.
    pub fn export(&self) -> Vec<(PluginIdentity, Vec<u8>)> {
        let unloaded = self.unsaved.iter().map(|(id, stored)| (id.clone(), stored.encode()));
        let kept = self.slots.iter().filter(|slot| slot.source.layer != Layer::Ephemeral);
        let loaded = kept
            .filter_map(|slot| slot.loaded.as_ref())
            .map(|loaded| (loaded.shared.kept_as.clone(), loaded.shared.kept().stored().encode()));
        unloaded.chain(loaded).collect()
    }

    fn load_one(&mut self, source: PluginSource, shadows: Option<Layer>) -> Slot {
        let id = source.id().clone();
        let layer = source.layer;
        let unheard = self.unheard.remove(&id).unwrap_or_default();
        let started = self.env.clock.monotonic();
        if let Some(mark) = self.loading_mark.as_mut() {
            mark(Some(&id));
        }
        let mut link_rule_problem = None;
        let outcome = self.try_load(&source, &mut link_rule_problem);
        if let Some(mark) = self.loading_mark.as_mut() {
            mark(None);
        }
        self.types_moved(&source);
        let (outcome, loaded) = match outcome {
            Ok(loaded) => {
                self.read_types(&loaded.shared);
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
                    self.env.action_revision.fetch_add(1, Ordering::SeqCst);
                }
                if state.group_defaults.is_some() {
                    self.env.group_defaults_revision.fetch_add(1, Ordering::SeqCst);
                }
                let counts = LoadOutcome::Loaded {
                    listeners: state.listeners.len() + state.watches.len(),
                    timers: state.tickers.len(),
                    actions: state.actions.len(),
                    commands: state.commands.len(),
                };
                self.log_loaded(&source, &counts, started);
                drop(state);
                self.env.host().begin_overlays(&loaded.shared.overlay_owner);
                self.told_stopped.remove(&id);
                for work in unheard {
                    self.crew.post(loaded.id, Lane::Event, work);
                }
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
        Slot { source, report, loaded, types: None, codes: BTreeMap::new(), link_rule_problem }
    }

    fn log_loaded(&self, source: &PluginSource, counts: &LoadOutcome, started: Duration) {
        let LoadOutcome::Loaded { listeners, timers, actions, commands } = counts else { return };
        let took = self.env.clock.monotonic().saturating_sub(started);
        self.env.log(
            LogLevel::Info,
            "plugin.loaded",
            fields([
                ("plugin", source.id().to_string()),
                ("source", source.layer.as_str().to_string()),
                ("version", source.manifest.version.clone()),
                ("listeners", listeners.to_string()),
                ("timers", timers.to_string()),
                ("actions", actions.to_string()),
                ("commands", commands.to_string()),
                ("took_ms", took.as_millis().to_string()),
            ]),
        );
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
        let found =
            carried.map_or_else(|| self.env.store.load(&kept_as), |stored| Ok(Some(stored)));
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
        let settings = settle(source, &self.settings).map_err(failed)?;
        if !settings.enabled_for(None) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::Disabled));
        }
        let api = source.manifest.api;
        if !(PLUGIN_API_MINIMUM..=PLUGIN_API).contains(&api) {
            return Err(LoadOutcome::NotLoaded(NotLoaded::NeedsApi(api)));
        }
        let (kept_as, kept) = self.kept_for(&source.identity())?;
        let id = self.env.next_state();
        let instance = Instance::load(Loading {
            id,
            env: Arc::clone(&self.env),
            source: source.clone(),
            store: self.env.hold_store(kept),
            kept_as: kept_as.clone(),
            settings,
            workstation: self.workstation,
        })
        .map_err(|problem| {
            *link_rule_problem = problem.link_rule_problem;
            failed(problem.error)
        })?;
        self.unsaved.remove(&kept_as);
        let shared = Arc::clone(instance.shared());
        self.crew.add(id, Seat::Made(Box::new(instance)));
        Ok(Loaded { id, shared })
    }

    /// Tells the plugin that owns a card what the person did with it.
    pub fn overlay_notice(
        &mut self,
        identity: &zeno_core::overlay::Identity,
        notice: zeno_core::overlay::Notice,
    ) {
        if self.quiesced {
            self.held.push_back(Held::Overlay(identity.clone(), notice));
            return;
        }
        let owner = self.running().find(|loaded| &loaded.shared.overlay_owner.identity == identity);
        if let Some(id) = owner.map(|loaded| loaded.id) {
            self.post(id, Lane::Input, Task::Overlay(notice));
            self.tend();
        }
    }

    /// Runs every listener the observation is for, in layering order then registration order,
    /// and then the watches it calls for.
    pub fn deliver(&mut self, observation: Observation) {
        self.deliver_batch(vec![observation]);
    }

    /// Takes what one change produced as one delivery: in each plugin the listeners of each
    /// observation run in order, and then each watch runs once for each pane any of them called
    /// for.
    pub fn deliver_batch(&mut self, observations: Vec<Observation>) {
        if self.quiesced {
            self.held.push_back(Held::Batch(observations));
            return;
        }
        let resynced = observations.iter().any(|event| event.kind == Kind::Resync);
        if resynced {
            self.reconcile_records();
        }
        let linked = observations.iter().find_map(|event| {
            let pane = Arc::clone(event.linked_pane.as_ref()?);
            Some(self.linked_change(pane, event.kind == Kind::PaneClosed))
        });
        let observations: Arc<[Observation]> = observations.into();
        let batch_for = |shared: &Shared| {
            observations.iter().any(|event| shared.has_use_for(event)).then(|| {
                let linked = linked.as_ref().map(Self::linked_batch);
                (Lane::Event, Task::Batch { observations: Arc::clone(&observations), linked })
            })
        };
        self.post_to_each(|_, slot| batch_for(&slot.loaded.as_ref()?.shared));
        self.post_to_panes(batch_for);
        self.end_ephemeral_after(&observations);
        if resynced
            && self
                .slots
                .iter()
                .filter_map(|slot| slot.loaded.as_ref())
                .any(|loaded| loaded.shared.hears_answers())
        {
            self.env.host().ask_linked_banner_answers();
        }
        self.tend();
    }

    /// Ends the ephemeral plugins whose pane is gone, each once it has heard so.
    fn end_ephemeral_after(&mut self, observations: &[Observation]) {
        let mut gone: Vec<PluginId> = Vec::new();
        for event in observations {
            let pane = match &event.subject {
                Subject::Pane(pane)
                    if event.kind == Kind::PaneForgotten || event.forgetting_unreported =>
                {
                    Some(pane.as_str())
                }
                _ => None,
            };
            let world = (event.kind == Kind::Resync).then(|| self.env.host().world());
            for ephemeral in &self.ephemeral {
                let Some(owner) = ephemeral.owner_pane.as_deref() else { continue };
                if pane == Some(owner) || world.as_ref().is_some_and(|w| !w.knows_pane(owner)) {
                    gone.push(ephemeral.source.id().clone());
                }
            }
        }
        self.post_to_each(|_, slot| {
            (slot.source.layer == Layer::Ephemeral && gone.contains(slot.source.id()))
                .then_some((Lane::Event, Task::End))
        });
    }

    /// A change to a linked machine's pane.
    fn linked_change(&self, pane: Arc<Pane>, closed: bool) -> LinkedChange {
        let placement_changed = self.settings.pane_placements.as_ref().is_some_and(|placements| {
            placements.get(&pane.record.pane).is_none_or(|live| {
                live.harness != pane.record.harness || live.directory != pane.record.directory
            })
        });
        LinkedChange { pane, closed, placement_changed: closed || placement_changed }
    }

    fn linked_batch(change: &LinkedChange) -> LinkedBatch {
        let settings =
            if change.placement_changed { LinkedSettings::ToRead } else { LinkedSettings::AsHeld };
        LinkedBatch { pane: Arc::clone(&change.pane), closed: change.closed, settings }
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

    /// Drops what plugins keep for panes that are neither open nor reopenable, which is what
    /// a `pane.forgotten` that never arrived would have done.
    pub fn reconcile_records(&self) {
        let world = self.env.host().world();
        self.env.host().reconcile_records(&world);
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

    /// Runs timers that are due, in the order they came due, and saves stores that have
    /// waited their second. Returns how long until the next one.
    pub fn run_timers(&mut self) -> Option<Duration> {
        if self.quiesced {
            return None;
        }
        // Bounded, so that a timer which re-arms itself for "now" cannot hold the thread.
        for _ in 0..10_000 {
            let timer = self.crew.next_due_ns();
            let expiry = self.next_expiry();
            let next = timer.into_iter().chain(expiry.as_ref().map(|(wait_ns, _)| *wait_ns)).min();
            match (next?, expiry) {
                (wait_ns @ 1.., _) => {
                    return Some(Duration::from_nanos(u64::try_from(wait_ns).unwrap_or(u64::MAX)));
                }
                (_, Some((wait_ns, plugin))) if timer.is_none_or(|timer| wait_ns < timer) => {
                    self.end_ephemeral(&plugin, "plugin.ephemeral.expired", "ttl");
                }
                _ => self.crew.run_due(),
            }
            self.tend();
            if self.env.interrupts().yielding() {
                return Some(Duration::ZERO);
            }
        }
        Some(Duration::ZERO)
    }

    /// How long until an ephemeral plugin's time is up, in nanoseconds, and which one's.
    fn next_expiry(&self) -> Option<(i128, PluginId)> {
        let now_ms = i128::from(self.env.clock.now_ms());
        let expiring = self.ephemeral.iter().filter_map(|ephemeral| {
            let wait_ms = i128::from(ephemeral.expires_at_ms?) - now_ms;
            Some((wait_ms * 1_000_000, ephemeral.source.id().clone()))
        });
        expiring.min_by_key(|(wait_ns, _)| *wait_ns)
    }

    /// Writes every dirty store now.
    pub fn flush(&mut self) {
        for loaded in self.slots.iter().filter_map(|slot| slot.loaded.as_ref()) {
            if loaded.shared.kept().is_dirty() {
                save_now(&loaded.shared);
            }
        }
    }

    /// Stops running handlers and timers until `resume`. What arrives meanwhile is kept, and
    /// timers that come due fire at `resume`.
    pub fn quiesce(&mut self) {
        let deadline = std::time::Instant::now() + PAUSE_WITHIN;
        // What one plugin does may give another more to do, which it does here too.
        let stuck = loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let busy = self.crew.pause(left);
            if self.env.outbox.is_empty() || !busy.is_empty() {
                break busy;
            }
            self.tend();
            self.crew.resume();
        };
        self.quiesced = true;
        self.hold(&stuck, "handoff");
        self.tend();
        self.crew.each_at_rest(&mut |_, instance| instance.quiesce());
        self.tend();
        for (run, kept) in std::mem::take(&mut self.runs) {
            // Should the handoff fail, a stuck plugin would go on with it.
            let holder = self.slots.iter().filter_map(|slot| slot.loaded.as_ref());
            if stuck.contains(&kept.state)
                && let Some(loaded) = holder.into_iter().find(|loaded| loaded.id == kept.state)
            {
                loaded.shared.give_up(run);
            }
            self.finished.push((run, Ran::failed(75, HANDING_OVER)));
        }
        self.flush();
    }

    /// Cancels subprocesses and PID watches before the runtime's host is shut down.
    pub fn stop_io(&mut self) {
        // One that a handoff did not wait for is not waited for again.
        let within = if self.quiesced { Duration::ZERO } else { STOP_WITHIN };
        let stuck = self.crew.pause(within);
        self.hold(&stuck, "cancelled");
        self.crew.each_at_rest(&mut |_, instance| instance.cancel_io("cancelled"));
    }

    /// Has the states that are stuck change nothing more until [`Runtime::resume`].
    fn hold(&self, stuck: &[StateId], reason: &'static str) {
        let plugins = self.slots.iter().filter_map(|slot| slot.loaded.as_ref());
        let plugins = plugins.map(|loaded| Arc::clone(&loaded.shared));
        for shared in plugins.chain(self.env.panes()) {
            if !stuck.contains(&shared.state_id()) {
                continue;
            }
            shared.gate.hold();
            shared.cancel_io(reason);
            self.env.log(
                LogLevel::Warn,
                "plugin.stuck",
                fields([
                    ("plugin", shared.id().to_string()),
                    (
                        "impact",
                        "the daemon stops or hands over without waiting for its handler, and \
                         keeps what its store held"
                            .to_string(),
                    ),
                    ("check", "a file the plugin reads or writes on a disk that hangs".to_string()),
                ]),
            );
        }
    }

    /// How each run that answered [`Ran::Waits`] went on since the last call: finished, or
    /// asking the person. A run whose plugin was reloaded or stopped while it waited is
    /// finished as failed.
    pub fn take_finished(&mut self) -> Vec<(u64, Ran)> {
        self.tend();
        let slots = &self.slots;
        let holds = |state: StateId| {
            slots.iter().filter_map(|slot| slot.loaded.as_ref()).any(|loaded| loaded.id == state)
        };
        let gone: Vec<u64> =
            self.runs.iter().filter(|(_, kept)| !holds(kept.state)).map(|(run, _)| *run).collect();
        for run in gone {
            self.runs.remove(&run);
            self.finished.push((run, Ran::failed(1, GONE_WHILE_WAITING)));
        }
        let mut finished = std::mem::take(&mut self.finished);
        for (run, ran) in &mut finished {
            if let Ran::Done(outcome) = ran {
                self.end_eval(*run, outcome);
            }
        }
        finished
    }

    fn starter_of(&self, id: ProgramId) -> Option<Arc<Shared>> {
        let plugin = self.running().find(|loaded| loaded.id == id.state);
        plugin.map(|loaded| Arc::clone(&loaded.shared)).or_else(|| self.env.pane_state(id.state))
    }

    pub fn waiting_process_runs(&self) -> impl Iterator<Item = u64> + '_ {
        self.runs.iter().filter(|(_, kept)| kept.waits_on_process).map(|(run, _)| *run)
    }

    pub fn exec_finished(&mut self, id: ExecId, result: &ExecResult) {
        if self.quiesced {
            return;
        }
        let Some(starter) = self.starter_of(id) else { return };
        // One with no callback is awaited by a run.
        let awaited = match starter.state().execs.get(&id) {
            Some(callback) => callback.is_none(),
            None => return,
        };
        let lane = if awaited { Lane::Call } else { Lane::Event };
        self.post(id.state, lane, Task::ExecFinished(id, result.clone()));
        self.tend();
    }

    pub fn process_event(&mut self, event: ProcessEvent) {
        if self.quiesced {
            if let ProcessEvent::PidExited(id, exit) = event {
                self.held.push_back(Held::PidExited(id, exit));
            }
            return;
        }
        let id = event.id();
        let known = self.starter_of(id).is_some_and(|starter| {
            let state = starter.state();
            match &event {
                ProcessEvent::PidExited(..) => state.pid_watches.contains_key(&id),
                ProcessEvent::SpawnStarted(..)
                | ProcessEvent::Lines(..)
                | ProcessEvent::SpawnExited(..) => state.spawns.contains_key(&id),
            }
        });
        if known {
            // A run waits for the start, which goes before the process's lines in any case.
            let started = matches!(event, ProcessEvent::SpawnStarted(..));
            let lane = if started { Lane::Call } else { Lane::Event };
            self.post(id.state, lane, Task::Process(event));
            self.tend();
        }
    }

    /// Has the plugin that started the process `id` take what the host holds of it.
    pub fn process_ready(&mut self, id: ProcessId) {
        let starter = if self.quiesced { None } else { self.starter_of(id) };
        let awaited = starter.and_then(|starter| {
            starter.state().spawns.get(&id).map(|spawn| spawn.start_handle.is_some())
        });
        match awaited {
            Some(awaited) => {
                let lane = if awaited { Lane::Call } else { Lane::Event };
                self.post(id.state, lane, Task::ProcessReady(id));
                self.tend();
            }
            // Asked for all the same, or the host would keep it.
            None => drop(self.env.host().process_events(id)),
        }
    }

    pub fn resume(&mut self) {
        self.quiesced = false;
        for loaded in self.slots.iter().filter_map(|slot| slot.loaded.as_ref()) {
            loaded.shared.gate.let_go_on();
        }
        for shared in self.env.panes() {
            shared.gate.let_go_on();
        }
        self.crew.resume();
        self.post_to_each(|_, _| Some((Lane::Event, Task::Resume)));
        self.tend();
        for held in std::mem::take(&mut self.held) {
            match held {
                Held::PidExited(id, exit) => {
                    self.process_event(ProcessEvent::PidExited(id, exit));
                }
                Held::Batch(batch) => self.deliver_batch(batch),
                Held::Overlay(owner, notice) => self.overlay_notice(&owner, notice),
            }
        }
        self.catch_up();
    }

    pub fn action_revision(&self) -> u64 {
        self.env.action_revision.load(Ordering::SeqCst)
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

    pub fn listening_revision(&self) -> u64 {
        self.env.listening_revision.load(Ordering::SeqCst)
    }

    pub fn group_defaults_revision(&self) -> u64 {
        self.env.group_defaults_revision.load(Ordering::SeqCst)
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
            let Some(loaded) = slot.loaded.as_ref().filter(|each| !each.shared.is_stopped()) else {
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
            .filter(|loaded| !loaded.shared.is_stopped())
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
            state.listeners.iter().for_each(|listener| listener.wants(&mut wanted));
        }
        for shared in self.env.panes() {
            shared.state().listeners.iter().for_each(|listener| listener.wants(&mut wanted));
        }
        wanted
    }

    /// Runs an action for a caller that cannot show the person a question, so asking one raises
    /// in its handler.
    pub fn run_action(&mut self, action: &str, call: &Call) -> Outcome {
        let ran = self.begin_action(action, call, false, false);
        self.settled(ran, "The action asked a caller that cannot be asked.")
    }

    /// How a run went for a caller that can neither wait nor be asked. Only a crew that runs work
    /// as it is given has finished it.
    fn settled(&mut self, ran: Ran, asked: &str) -> Outcome {
        match ran {
            Ran::Done(outcome) => outcome,
            Ran::Asks(prompt) => {
                self.forget_prompt(prompt.id);
                Outcome::failed(1, asked)
            }
            Ran::Waits(run) => self.drop_waiting(run),
        }
    }

    fn next_run(&mut self) -> u64 {
        self.last_run += 1;
        self.last_run
    }

    /// Has a state run `begin`, and answers how that went as far as it got.
    fn begin_run(
        &mut self,
        state: StateId,
        begin: Begin,
        call: &Call,
        may_ask: bool,
        can_wait: bool,
    ) -> Ran {
        let run = self.next_run();
        let lane = if call.caller.is_gesture() || matches!(begin, Begin::Preview { .. }) {
            Lane::Input
        } else {
            Lane::Call
        };
        let start = Start { run, begin, call: call.clone(), may_ask, can_wait };
        self.follow(run, state, lane, Task::Start(Box::new(start)))
    }

    /// Gives a state a step of a run, and answers how the run went on: at once from a crew that
    /// runs work as it is given, and otherwise that it waits, for [`Runtime::take_finished`] to
    /// tell the rest.
    fn follow(&mut self, run: u64, state: StateId, lane: Lane, step: Task) -> Ran {
        self.runs.insert(run, Run { state, waits_on_process: false });
        self.post(state, lane, step);
        self.tend();
        let at = self.finished.iter().position(|(finished, _)| *finished == run);
        at.map_or(Ran::Waits(run), |at| self.finished.remove(at).1)
    }

    /// Lets go of a prompt nobody will answer, and of the handler that asked.
    fn forget_prompt(&mut self, id: u64) {
        if let Some(Asked { run, state, .. }) = self.asked.remove(&id) {
            self.post(state, Lane::Call, Task::Drop { run });
        }
    }

    /// Loads the card of `plugin`'s link rule `rule` for the match in `call`. A finished run's
    /// `json` is the card, or none when the function had nothing to show.
    pub fn start_link_preview(&mut self, plugin: &str, rule: &str, call: &Call) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let found =
            self.running().filter(|each| each.shared.id().as_str() == plugin).find_map(|loaded| {
                let state = loaded.shared.state();
                let at = state.link_loaders.iter().position(|loader| loader.rule == rule)?;
                Some((loaded.id, at, state.link_loaders[at].breaker.is_disabled()))
            });
        let Some((state, at, disabled)) = found else {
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
        self.begin_run(state, Begin::Preview { at, rule: rule.to_string() }, call, false, true)
    }

    /// Ends a preview that waited past its caller's limit, and cancels the subprocess it waits
    /// on. Its rule is charged a failure.
    pub fn give_up(&mut self, run: u64, why: &str) {
        self.finished.retain(|(finished, _)| *finished != run);
        if let Some(kept) = self.runs.remove(&run) {
            self.post(kept.state, Lane::Call, Task::GiveUp { run, why: why.to_string() });
            self.tend();
        }
    }

    /// Ends a run that waits on an intent, for a caller that cannot wait for it.
    fn drop_waiting(&mut self, run: u64) -> Outcome {
        self.finished.retain(|(finished, _)| *finished != run);
        if let Some(kept) = self.runs.remove(&run) {
            self.post(kept.state, Lane::Call, Task::Drop { run });
        }
        Outcome::failed(1, "The handler waited on an intent for a caller that cannot wait.")
    }

    /// Runs an action until it finishes or asks the person, for a caller that shows the
    /// question and answers with [`Runtime::answer_prompt`]. Only a call that is `interactive`
    /// is asked anything.
    pub fn start_action(&mut self, action: &str, call: &Call) -> Ran {
        self.begin_action(action, call, call.interactive, true)
    }

    /// Runs an action until it finishes or waits on an intent, for a caller with no window to
    /// show a question at, so asking one raises in its handler.
    pub fn start_action_without_window(&mut self, action: &str, call: &Call) -> Ran {
        self.begin_action(action, call, false, true)
    }

    fn begin_action(&mut self, action: &str, call: &Call, may_ask: bool, can_wait: bool) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let found = self.running().find_map(|loaded| {
            let state = loaded.shared.state();
            let at = state.actions.iter().position(|registered| registered.spec.id == action)?;
            let registered = &state.actions[at];
            Some((loaded.id, at, registered.spec.clone(), registered.breaker.is_disabled()))
        });
        let Some((state, at, spec, disabled)) = found else {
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
        self.begin_run(
            state,
            Begin::Action { at, name: action.to_string(), args },
            call,
            may_ask,
            can_wait,
        )
    }

    /// The prompts handlers are suspended on, oldest first.
    pub fn prompts(&self) -> Vec<Prompt> {
        self.asked.values().map(|asked| asked.prompt.clone()).collect()
    }

    /// Resumes the handler suspended on prompt `id` with the person's reply, or none when they
    /// dismissed it. A prompt that is gone, because its plugin was reloaded since, answers as a
    /// failed action.
    pub fn answer_prompt(&mut self, id: u64, reply: Option<PluginReply>) -> Ran {
        self.resume_prompt(id, reply, true, true)
    }

    /// Resumes the handler suspended on prompt `id` with no answer, when nobody is left to show
    /// another question to: asking again raises in it, as asking does wherever no window can
    /// show a question. Dismissing each in turn would never end for a handler that asks until
    /// it is answered. A handler that would wait on an intent then fails instead.
    pub fn abandon_prompt(&mut self, id: u64) -> Ran {
        self.resume_prompt(id, None, false, false)
    }

    fn resume_prompt(
        &mut self,
        id: u64,
        reply: Option<PluginReply>,
        may_ask: bool,
        can_wait: bool,
    ) -> Ran {
        if self.quiesced {
            return Ran::failed(75, HANDING_OVER);
        }
        let Some(Asked { run, state, .. }) = self.asked.remove(&id) else {
            return Ran::failed(
                1,
                "That question is no longer open: its plugin was reloaded or stopped after asking.",
            );
        };
        if !self.running().any(|loaded| loaded.id == state) {
            return Ran::failed(1, "The plugin that asked has stopped.");
        }
        let step = Task::Answer { prompt: id, run, reply, may_ask, can_wait };
        self.follow(run, state, Lane::Input, step)
    }

    /// Whether a running plugin waits on prompt `id`: one that stopped or reloaded does not.
    pub fn awaits_answer(&self, id: u64) -> bool {
        self.asked
            .get(&id)
            .is_some_and(|asked| self.running().any(|loaded| loaded.id == asked.state))
    }

    /// Runs a command for a caller that cannot wait on an intent with it.
    pub fn run_command(&mut self, argv: &[String], call: &Call) -> Outcome {
        let ran = self.begin_command(argv, call, false).unwrap_or_else(Ran::Done);
        self.settled(ran, "The command asked a caller that cannot be asked.")
    }

    /// Runs a command until it finishes or waits on an intent, for a caller that reads how it
    /// went on from [`Runtime::take_finished`].
    pub fn start_command(&mut self, argv: &[String], call: &Call) -> Ran {
        self.begin_command(argv, call, true).unwrap_or_else(Ran::Done)
    }

    /// What `zeno <name>` answers when no running plugin has the command.
    fn no_command(&self, name: &str) -> Outcome {
        let not_running = self.builtin_commands.get(name).and_then(|plugin| {
            let slot = self.slots.iter().find(|slot| slot.source.id() == plugin)?;
            let why = match (&slot.report.outcome, &slot.loaded) {
                (LoadOutcome::NotLoaded(reason), _) => reason.explained(plugin),
                (LoadOutcome::Failed { error }, _) => format!("It did not load: {error}"),
                (LoadOutcome::Loaded { .. }, Some(loaded)) => {
                    format!("It stopped: {}.", loaded.shared.state().stopped.as_ref()?)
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

    fn begin_command(
        &mut self,
        argv: &[String],
        call: &Call,
        can_wait: bool,
    ) -> Result<Ran, Outcome> {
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
            let runs: Vec<String> = registered.runs.keys().cloned().collect();
            let disabled = registered.breaker.is_disabled();
            Some((loaded.id, at, registered.spec.clone(), runs, disabled))
        });
        let Some((state, at, spec, runs, disabled)) = found else {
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
            Ok(Parsed::Run { path, flags, args, json }) => (path, flags, args, json),
            Ok(Parsed::Help(help)) => return Err(Outcome { stdout: help, ..Outcome::default() }),
            Err(error) => return Err(Outcome::failed(2, error)),
        };
        if let Some(pane) = &call.command_pane {
            if !spec.accepts_pane(words) {
                return Err(Outcome::failed(2, "the command does not take a target pane"));
            }
            flags.insert("pane".to_string(), Json::String(pane.clone()));
        }
        if !runs.contains(&path) {
            let called = if path.is_empty() { name.clone() } else { format!("{name} {path}") };
            return Err(Outcome::failed(
                2,
                format!("`zeno {called}` does nothing by itself. Try `zeno {called} --help`."),
            ));
        }
        let json = json || call.json;
        let name = name.clone();
        let begin = Begin::Command { at, path, name, flags, json, args: positional };
        Ok(self.begin_run(state, begin, call, false, can_wait))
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
            let kept = loaded.shared.kept();
            let ephemeral = (slot.source.layer == Layer::Ephemeral)
                .then(|| self.ephemeral.iter().find(|kept| kept.source == slot.source))
                .flatten();
            let disabled = disabled_handlers(&state);
            let impact = impact_of(&slot.source);
            let (health, problem) = match (&state.stopped, disabled.first()) {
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
            let memory_bytes = state.memory_bytes;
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
                store_bytes: kept.bytes(),
                operations: kept.operations().len(),
                operations_forgotten: kept.operations().forgotten(),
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
                owner_pane: ephemeral.and_then(|kept| kept.owner_pane.clone()),
                expires_at_ms: ephemeral.and_then(|kept| kept.expires_at_ms),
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
pub(crate) fn impact_of(source: &PluginSource) -> String {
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

pub(crate) fn settle_pane(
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
