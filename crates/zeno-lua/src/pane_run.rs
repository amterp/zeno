//! A pane's type at work, in a Lua state of the pane's own (`docs/pane-types.md`, sections 4 and
//! 10).
//!
//! **Each handler is a transaction** ([`Instance::transact`]). While it runs, the fields it sets
//! are its own, and what it sends is only noted. `changed` then runs for the fields that moved.
//! When all of that went well, the pane gets the fields and what was noted goes out. When any of
//! it failed, the fields, the focus and the entries of `scratch` go back to what they were, and
//! nothing has left the state.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use mlua::{Function, Lua, MultiValue, Table, Value};
use zeno_core::diagnostics::{LogLevel, poison};
use zeno_core::file_ref::FileRef;
use zeno_core::names::{Mint, Minter};
use zeno_rows::{Board, Dropped, Frame, Item, List, MOST_FRAME_BYTES, Outcome, Piece, Room, Size};

use crate::breaker::Breaker;
use crate::convert::{json_to_lua, lua_to_json, map_to_lua};
use crate::crew::{Lane, Seat};
use crate::declaration::Declaration;
use crate::given::GivenTable;
use crate::host::{Json, JsonMap};
use crate::instance::{Fault, Handler, Instance, Task};
use crate::kept_inputs::{Came, KeptInputs};
use crate::pane_code::{
    Answer, Behavior, Call, CallEnd, CameAt, Emitted, KeySteps, Queued, Sink, Told, Update,
};
use crate::pane_jobs::{CANCELED, JobChange, Jobs, MOST_JOBS, Stretch, Waits};
use crate::pane_source::{KeptLists, Lists};
use crate::pane_type::{self, Functions};
use crate::pane_ui::{self, Made};
use crate::plugin::{self, Role, Shared, Ticker, located};
use crate::plugin_io::files_value;
use crate::runtime::{describe, is_memory_error};

/// How often `changed` may set fields that `changed` then runs for again.
const MOST_ROUNDS: usize = 8;

/// What the handlers of a pane that only say something of it are called. `row` counts as `draw`,
/// since a pane shows neither without the other.
const TITLE: &str = "title";
const DRAW: &str = "draw";
const DROP: &str = "drop";

/// Of a pane that nothing shows yet.
const NO_SIZE: Size = Size { cols: 80, rows: 24 };

/// Has the pane's code show what its lists have now. While it has not looked, one is enough.
pub(crate) fn source_changed(state: &Shared) {
    let Some(pane) = state.pane() else { return };
    if !pane.source_moved.swap(true, Ordering::SeqCst) {
        state.env.post(state.state_id(), Lane::Event, Task::Pane(Told::SourceChanged));
    }
}

/// What a `draw` left.
struct Drew {
    /// A list moved, or found another item in the place of its own.
    moved_a_field: bool,
    /// Why the piece that the handler gave the keys to cannot have them.
    lost_focus: Option<String>,
    /// It read `view.focus`, and the keys went to another piece of what it gave.
    for_another_focus: bool,
}

impl Functions {
    /// The handler that `draw` and every `row` count as.
    fn draws(&self) -> Option<Handler> {
        self.draw.as_ref().map(|draw| Handler::of_pane(DRAW.to_string(), Some(draw)))
    }
}

/// The code of a pane type: what starts it in a pane.
pub struct TypeCode {
    plugin: Arc<Shared>,
    /// With its plugin's: `files.browser`.
    name: String,
    path: String,
    declaration: Arc<Declaration>,
}

impl std::fmt::Debug for TypeCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("TypeCode").field("name", &self.name).finish_non_exhaustive()
    }
}

impl TypeCode {
    pub(crate) fn new(plugin: &Arc<Shared>, name: &str, declaration: Declaration) -> TypeCode {
        TypeCode {
            plugin: Arc::clone(plugin),
            name: format!("{}.{name}", plugin.id()),
            path: format!("panes/{name}.lua"),
            declaration: Arc::new(declaration),
        }
    }

    /// The first command that the type's `run` gives a pane made with `args`. It runs on this
    /// thread, in a Lua state of its own, and cannot wait.
    pub fn first_command(&self, args: &JsonMap) -> Result<String, String> {
        let shared = Arc::new(self.plugin.beside(self.plugin.env.next_state(), Role::Types));
        let lua = plugin::new_state(&shared).map_err(|error| describe(&error))?;
        let interrupts = shared.env.interrupts();
        interrupts.runs(shared.born(), shared.id());
        let line = pane_type::first_command(&lua, &shared, &self.path, args);
        interrupts.ran(shared.born());
        line
    }

    /// Starts the code for `pane`. Its Lua state is made by the crew, so this returns at once and
    /// may be called with a lock held.
    pub fn start(&self, pane: &str, sink: Arc<dyn Sink>) -> PaneCode {
        let env = &self.plugin.env;
        let id = env.next_state();
        let pane = PaneShared {
            pane: pane.to_string(),
            type_name: self.name.clone(),
            path: self.path.clone(),
            declaration: Arc::clone(&self.declaration),
            sink,
            held: Mutex::default(),
            waits: Mutex::default(),
            lists: Mutex::default(),
            room: Room::new(self.plugin.env.limits().pane_lists_bytes),
            source_moved: AtomicBool::new(false),
            new_size: Mutex::default(),
        };
        let shared = Arc::new(self.plugin.beside(id, Role::Pane(Arc::new(pane))));
        let made = Arc::clone(&shared);
        // Before the look at the gate: a plugin that makes way closes its gate and then goes
        // through its panes, so one of the two stops this one.
        env.add_pane(&shared);
        if self.plugin.gate.is_left_behind() {
            // The plugin is loading again, and the pane is given the new code once it is read.
            shared.gate.leave_behind();
            return PaneCode { shared };
        }
        env.add(id, Seat::ToMake(Box::new(move || make(&made))));
        PaneCode { shared }
    }
}

/// The code running in one pane.
pub struct PaneCode {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PaneCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PaneCode").field("id", &self.shared.state_id()).finish()
    }
}

impl Behavior for PaneCode {
    fn tell(&self, told: Told) {
        let lane = match &told {
            Told::Open { .. }
            | Told::Key { .. }
            | Told::Drop { .. }
            | Told::Input(_)
            | Told::Focused => Lane::Input,
            Told::Call { .. } => Lane::Call,
            Told::SourceChanged => return source_changed(&self.shared),
            Told::OnScreen(_) => Lane::Event,
            Told::Resized(size) => {
                let Some(pane) = self.shared.pane() else { return };
                // While a divider is dragged only the newest size counts.
                if pane.new_size().replace(*size).is_some() {
                    return;
                }
                Lane::Event
            }
            Told::CancelCall { id } => {
                // Known at once, so that a call whose turn has not come does not begin.
                if let Some(pane) = self.shared.pane() {
                    pane.waits().canceled.insert(*id);
                }
                Lane::Call
            }
            Told::Closing { .. } => {
                // At once, whatever the state is doing and whatever waits before this.
                self.shared.gate.leave_behind();
                Lane::Input
            }
        };
        self.shared.env.post(self.shared.state_id(), lane, Task::Pane(told));
    }
}

/// What the Lua functions of a pane's state reach of the pane.
pub(crate) struct PaneShared {
    pub(crate) pane: String,
    type_name: String,
    path: String,
    pub(crate) declaration: Arc<Declaration>,
    pub(crate) sink: Arc<dyn Sink>,
    held: Mutex<Held>,
    waits: Mutex<Waits>,
    lists: Mutex<Lists>,
    /// What the lists that the type fills may hold between them.
    pub(crate) room: Room,
    /// A list has something newer to show, and the code has yet to look.
    source_moved: AtomicBool,
    /// The size the pane was given last, until the code has taken it.
    new_size: Mutex<Option<Size>>,
}

/// What the handler that runs has made of the pane so far.
#[derive(Default)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts, one each")]
struct Held {
    fields: JsonMap,
    focus: Option<String>,
    size: Option<Size>,
    events: Vec<Emitted>,
    /// What else goes out once the handler is kept, in order.
    notes: Vec<Note>,
    /// Set while `open` runs.
    opening: bool,
    /// The panes that this handler opens.
    opened: Vec<String>,
    /// The loads and tasks that this handler begins and cancels.
    jobs: Vec<JobChange>,
    /// The names of the pane's loads and tasks when the handler began, each as often as it has one.
    job_names: Vec<String>,
    /// Whether this stretch of a job started a program that it does not wait for.
    started_program: bool,
    /// Whether a person's key began what runs now.
    may_ask: bool,
    /// The call whose method runs now, with its id.
    call: Option<(u64, Arc<Call>)>,
    /// The name of the function that runs, while it is one that only says something of the pane
    /// and may not change it.
    only_reads: Option<&'static str>,
    /// The pieces and lists of a pane that holds rows.
    board: Option<Board>,
    /// Set while `focus` is what this handler gave the keys to, which it may do before `draw` has
    /// the piece. None there gives them to the first list.
    asked_focus: bool,
    /// `view.focus` was read since `draw` began.
    read_focus: bool,
    /// How much the pieces take that the function that runs has made.
    made_bytes: usize,
}

type Note = Box<dyn FnOnce(&Arc<Shared>) + Send>;

impl Held {
    /// How many loads and tasks there are once this handler's changes are made.
    fn jobs_after(&self) -> usize {
        let mut names: Vec<&str> = self.job_names.iter().map(String::as_str).collect();
        for change in &self.jobs {
            if let JobChange::Load(name, _) | JobChange::Cancel(name) = change {
                names.retain(|each| each != name);
            }
            if let JobChange::Load(name, _) | JobChange::Task(name, _) = change {
                names.push(name);
            }
        }
        names.len()
    }
}

impl PaneShared {
    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "plugin.pane")
    }

    fn new_size(&self) -> MutexGuard<'_, Option<Size>> {
        poison::lock(&self.new_size, "plugin.pane.new_size")
    }

    pub(crate) fn waits(&self) -> MutexGuard<'_, Waits> {
        poison::lock(&self.waits, "plugin.pane.waits")
    }

    pub(crate) fn lists(&self) -> MutexGuard<'_, Lists> {
        poison::lock(&self.lists, "plugin.pane.lists")
    }

    pub(crate) fn set_job_names(&self, names: Vec<String>) {
        self.held().job_names = names;
    }

    pub(crate) fn started_program(&self) {
        self.held().started_program = true;
    }

    pub(crate) fn begin_stretch(&self, call: Option<(u64, Arc<Call>)>, may_ask: bool) {
        let mut held = self.held();
        held.call = call;
        held.may_ask = may_ask;
        held.started_program = false;
    }

    /// The panes whose methods lead to a call this pane makes now, the first one first.
    pub(crate) fn leads_through(&self) -> Vec<String> {
        let held = self.held();
        let Some((_, call)) = &held.call else { return Vec::new() };
        call.through.iter().chain([&self.pane]).cloned().collect()
    }

    pub(crate) fn call_id(&self) -> Option<u64> {
        self.held().call.as_ref().map(|(id, _)| *id)
    }

    /// Says whether the stretch started a program that it does not wait for.
    pub(crate) fn end_stretch(&self) -> bool {
        let started = self.held().started_program;
        self.begin_stretch(None, false);
        started
    }

    fn change_job(&self, change: JobChange) -> Result<(), String> {
        let mut held = self.changing()?;
        let begins = !matches!(change, JobChange::Cancel(_));
        held.jobs.push(change);
        if begins && held.jobs_after() > MOST_JOBS {
            held.jobs.pop();
            return Err(format!("the pane has {MOST_JOBS} loads and tasks already"));
        }
        Ok(())
    }

    /// Has `note` done once the handler that runs is kept.
    pub(crate) fn note(&self, note: Note) -> Result<(), String> {
        self.changing()?.notes.push(note);
        Ok(())
    }

    /// Draws the id of a pane that the handler opens.
    fn draw_pane(&self) -> Result<String, String> {
        let pane = Minter::new(Mint::Drawn).pane().to_string();
        self.changing()?.opened.push(pane.clone());
        Ok(pane)
    }

    pub(crate) fn is_opening(&self) -> bool {
        self.held().opening
    }

    /// Whether the handler that runs has opened `pane`.
    pub(crate) fn has_opened(&self, pane: &str) -> bool {
        self.held().opened.iter().any(|opened| opened == pane)
    }

    fn set_field(&self, name: &str, value: &Json) -> Result<(), String> {
        let field = self.declaration.field(name)?;
        let value = match value {
            Json::Null => field.default.clone(),
            value => Some(field.fits(value)?),
        };
        let mut held = self.changing()?;
        match value {
            Some(value) => drop(held.fields.insert(name.to_string(), value)),
            None => drop(held.fields.remove(name)),
        }
        Ok(())
    }

    fn changing(&self) -> Result<MutexGuard<'_, Held>, String> {
        let held = self.held();
        match held.only_reads {
            None => Ok(held),
            Some(TITLE) => {
                Err("`title` only says what to call the pane, and may not change it".into())
            }
            Some(name) => {
                Err(format!("`{name}` only says what the pane shows, and may not change it"))
            }
        }
    }

    /// A function of the type begins, and may make as much as any other.
    pub(crate) fn begins_step(&self) {
        self.held().made_bytes = 0;
    }

    /// Counts a piece that the code has just made. Lua sees next to nothing of what it takes.
    pub(crate) fn make_piece(&self, size_bytes: usize) -> Result<(), String> {
        let mut held = self.held();
        held.made_bytes += size_bytes;
        if held.made_bytes > pane_ui::MOST_DRAWN_BYTES {
            return Err("all that this made takes more than 16 MiB".to_string());
        }
        Ok(())
    }

    /// Err when what runs only says something of the pane.
    pub(crate) fn check_may_change(&self) -> Result<(), String> {
        self.changing().map(drop)
    }

    fn emit(&self, name: &str, value: &Json) -> Result<(), String> {
        let value = match value {
            Json::Null => JsonMap::new(),
            Json::Object(value) => value.clone(),
            _ => return Err(format!("view:emit: the value of `{name}` is a table of names")),
        };
        let event = self.declaration.event(name, value);
        let event = event.map_err(|wrong| format!("view:emit: {wrong}"))?;
        self.changing()?.events.push(event);
        Ok(())
    }

    /// Refuses a key that a list has put in a field that cannot hold it.
    fn check_keys(&self, list: &List, fields: &JsonMap) -> Result<(), String> {
        for name in [&list.selected, &list.top].into_iter().flatten() {
            if let Some(key) = fields.get(name) {
                self.declaration.field(name)?.fits(key).map_err(|wrong| {
                    format!("the list `{}` puts the key of an item in a field: {wrong}", list.id)
                })?;
            }
        }
        Ok(())
    }

    /// What is wrong with the fields a handler left.
    fn check(&self, handler: &str, most_bytes: usize) -> Result<(), String> {
        let held = self.held();
        if let Some(field) = self.declaration.missing(&held.fields) {
            return Err(format!(
                "the field `{field}` has no value after `{handler}`: set it, give it a `default`, \
                 or make it `optional`"
            ));
        }
        let bytes = Json::Object(held.fields.clone()).to_string().len();
        if bytes > most_bytes {
            return Err(format!(
                "the pane's fields are {bytes} bytes as JSON after `{handler}`, and the most is \
                 {most_bytes}: keep in `view.scratch` what can be made again"
            ));
        }
        Ok(())
    }
}

/// What `view:fail` raises: the handler could not do its work, and there is no fault in the type.
#[derive(Clone, Debug)]
pub(crate) struct Meant {
    pub(crate) message: String,
    /// Said of a method in which a program or a write may or may not have done its work.
    pub(crate) nothing_happened: bool,
}

impl std::fmt::Display for Meant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Meant {}

/// What the handler said with `view:fail`, if that is what `error` is.
pub(crate) fn meant(error: &mlua::Error) -> Option<Meant> {
    match error {
        mlua::Error::CallbackError { cause, .. } | mlua::Error::WithContext { cause, .. } => {
            meant(cause)
        }
        mlua::Error::ExternalError(raised) => raised.downcast_ref::<Meant>().cloned(),
        _ => None,
    }
}

/// Puts what `pane_view.lua` is built on into `raw.view`.
pub(crate) fn register_view(lua: &Lua, raw: &Table, pane: &Arc<PaneShared>) -> mlua::Result<()> {
    let view = lua.create_table()?;
    let wrong = mlua::Error::runtime::<String>;

    let this = Arc::clone(pane);
    let id = pane.pane.clone();
    view.set("pane", lua.create_function(move |_, ()| Ok(id.clone()))?)?;
    view.set(
        "field",
        located(lua, move |lua, name: String| {
            this.declaration.field(&name).map_err(wrong)?;
            let value = this.held().fields.get(&name).cloned();
            value.map_or(Ok(Value::Nil), |value| json_to_lua(lua, &value))
        })?,
    )?;
    let this = Arc::clone(pane);
    view.set(
        "set_field",
        located(lua, move |_, (name, value): (String, Value)| {
            let value = lua_to_json(&value)
                .map_err(|held| wrong(format!("the value for `{name}` holds {held}")))?;
            this.set_field(&name, &value).map_err(wrong)
        })?,
    )?;
    let this = Arc::clone(pane);
    view.set(
        "field_names",
        lua.create_function(move |_, ()| {
            Ok(this.held().fields.keys().cloned().collect::<Vec<_>>())
        })?,
    )?;
    view.set(
        "answer",
        located(lua, |_, answer: MultiValue| match answer.front() {
            Some(Value::Error(error)) => Err(error.as_ref().clone()),
            _ => Ok(answer),
        })?,
    )?;
    let this = Arc::clone(pane);
    view.set("draw_pane", located(lua, move |_, ()| this.draw_pane().map_err(wrong))?)?;
    let this = Arc::clone(pane);
    view.set(
        "emit",
        located(lua, move |_, (name, value): (String, Value)| {
            let value = lua_to_json(&value)
                .map_err(|held| wrong(format!("view:emit: the value holds {held}")))?;
            this.emit(&name, &value).map_err(wrong)
        })?,
    )?;
    register_work(lua, &view, pane)?;
    let this = Arc::clone(pane);
    view.set(
        "get",
        located(lua, move |lua, name: String| {
            let mut held = this.held();
            let text = |text: Option<&String>| match text {
                Some(text) => lua.create_string(text).map(Value::String),
                None => Ok(Value::Nil),
            };
            Ok(match name.as_str() {
                "pane" => Value::String(lua.create_string(&this.pane)?),
                "focus" => {
                    held.read_focus = true;
                    text(held.focus.as_ref())?
                }
                "caller" => text(held.call.as_ref().and_then(|(_, call)| call.caller.as_ref()))?,
                "size" => match held.size {
                    Some(size) => {
                        let table = lua.create_table()?;
                        table.set("cols", size.cols)?;
                        table.set("rows", size.rows)?;
                        Value::Table(table)
                    }
                    None => Value::Nil,
                },
                _ => return Err(wrong(format!("`view` has no `{name}`"))),
            })
        })?,
    )?;
    let this = Arc::clone(pane);
    view.set(
        "set",
        located(lua, move |_, (name, value): (String, Value)| {
            if name != "focus" {
                return Err(wrong(format!(
                    "`view.{name}` cannot be set: `view.fields` holds what the pane saves, and \
                     `view.scratch` anything else"
                )));
            }
            let focus = match value {
                Value::Nil => None,
                Value::String(id) => Some(id.to_string_lossy()).filter(|id| !id.is_empty()),
                _ => return Err(wrong("`view.focus` is the id of a list or an input".into())),
            };
            let mut held = this.changing().map_err(wrong)?;
            held.focus = focus;
            held.asked_focus = true;
            Ok(())
        })?,
    )?;
    register_act(lua, &view, pane)?;
    raw.set("view", view)
}

fn register_act(lua: &Lua, view: &Table, pane: &Arc<PaneShared>) -> mlua::Result<()> {
    let wrong = mlua::Error::runtime::<String>;
    let this = Arc::clone(pane);
    view.set(
        "act",
        located(lua, move |_, command: Value| {
            let Value::String(command) = command else {
                return Err(wrong("view:act: it takes a list's command, such as \"down\"".into()));
            };
            let at = |why: String| wrong(format!("view:act: {why}"));
            let mut held = this.changing().map_err(at)?;
            let Held { board: Some(board), fields, .. } = &mut *held else {
                return Err(at("it moves a list, and this pane holds none".into()));
            };
            board.command(&command.to_string_lossy(), fields).map_err(at)
        })?,
    )
}

/// What begins and ends the work of a pane that may wait, and ends a handler that cannot go on.
fn register_work(lua: &Lua, view: &Table, pane: &Arc<PaneShared>) -> mlua::Result<()> {
    let wrong = mlua::Error::runtime::<String>;
    view.set(
        "fail",
        located(lua, move |_, (message, opts): (Value, Option<GivenTable>)| {
            let Value::String(message) = message else {
                return Err::<(), _>(wrong("view:fail: say in words what went wrong".into()));
            };
            let mut nothing_happened = false;
            for option in opts.iter().flat_map(GivenTable::pairs::<String, Value>) {
                match option? {
                    (name, Value::Boolean(said)) if name == "nothing_happened" => {
                        nothing_happened = said;
                    }
                    (name, _) => {
                        return Err(wrong(format!(
                            "view:fail: `{name}` is not `nothing_happened = true`"
                        )));
                    }
                }
            }
            let message = message.to_string_lossy();
            Err(mlua::Error::external(Meant { message, nothing_happened }))
        })?,
    )?;
    for name in ["load", "task"] {
        let this = Arc::clone(pane);
        view.set(
            name,
            located(lua, move |_, (job, function): (Value, Value)| {
                let (Value::String(job), Value::Function(function)) = (job, function) else {
                    return Err(wrong(format!("view:{name}: it takes a name and a function")));
                };
                let change = if name == "load" { JobChange::Load } else { JobChange::Task };
                this.change_job(change(job.to_string_lossy(), function))
                    .map_err(|why| wrong(format!("view:{name}: {why}")))
            })?,
        )?;
    }
    let this = Arc::clone(pane);
    view.set(
        "cancel",
        located(lua, move |_, name: Value| {
            let Value::String(name) = name else {
                return Err(wrong("view:cancel: it takes the name of a load or a task".into()));
            };
            this.change_job(JobChange::Cancel(name.to_string_lossy())).map_err(wrong)
        })?,
    )?;
    Ok(())
}

/// What a pane's state has beyond any other.
pub(crate) struct PaneRun {
    pub(crate) shared: Arc<PaneShared>,
    pub(crate) functions: Functions,
    pub(crate) view: Table,
    scratch: Table,
    /// What the pane was last given.
    fields: JsonMap,
    focus: Option<String>,
    title: Option<String>,
    /// What `draw` last gave, by the id of each piece that has one.
    made: Arc<BTreeMap<String, Made>>,
    pub(crate) jobs: Jobs,
    kept_inputs: KeptInputs,
    /// How far the key that the code is at has come.
    key: Option<KeyAt>,
}

/// When the code came to each step of a key. A step it has not come to has none.
#[derive(Debug)]
struct KeyAt {
    came: Instant,
    started: Instant,
    handled: Option<Instant>,
    drawn: Option<Instant>,
}

impl KeyAt {
    fn ended(self) -> KeySteps {
        let done = Instant::now();
        let drawn = self.drawn.unwrap_or(done);
        let handled = self.handled.unwrap_or(drawn);
        KeySteps::between([self.came, self.started, handled, drawn, done])
    }
}

/// Makes the state of one pane, and runs its type's file in it.
fn make(shared: &Arc<Shared>) -> Option<Instance> {
    let pane = Arc::clone(shared.pane()?);
    if shared.gate.is_left_behind() {
        return None;
    }
    let make = || {
        let lua = plugin::new_state(shared).map_err(|error| describe(&error))?;
        let interrupts = shared.env.interrupts();
        interrupts.runs(shared.born(), shared.id());
        let read = pane_type::read_within_budget(&lua, shared, &pane.path);
        interrupts.ran(shared.born());
        let functions = read?.functions;
        let (view, scratch) = plugin::view_of(&lua).map_err(|error| describe(&error))?;
        let run = PaneRun {
            shared: Arc::clone(&pane),
            functions,
            view,
            scratch,
            fields: JsonMap::new(),
            focus: None,
            title: None,
            made: Arc::default(),
            jobs: Jobs::default(),
            kept_inputs: KeptInputs::default(),
            key: None,
        };
        Ok::<_, String>(Instance::of_pane(lua, Arc::clone(shared), run))
    };
    make()
        .inspect_err(|why| {
            pane.sink.failed(why.clone());
        })
        .ok()
}

/// The handler that failed, and how.
type AtFault = Box<(Handler, Fault)>;

/// What a handler that fails is undone to.
struct Before {
    fields: JsonMap,
    focus: Option<String>,
    scratch: Vec<(Value, Value)>,
    timers: Vec<Ticker>,
    board: Option<Board>,
    made: Arc<BTreeMap<String, Made>>,
    lists: KeptLists,
}

impl Before {
    fn remember(run: &PaneRun, shared: &Shared) -> mlua::Result<Before> {
        let held = run.shared.held();
        Ok(Before {
            fields: held.fields.clone(),
            focus: held.focus.clone(),
            scratch: GivenTable::of(&run.scratch).pairs().collect::<mlua::Result<_>>()?,
            timers: shared.state().tickers.clone(),
            board: held.board.clone(),
            made: Arc::clone(&run.made),
            lists: run.shared.lists().kept(),
        })
    }

    fn undo(self, run: &mut PaneRun, shared: &Shared) -> mlua::Result<()> {
        {
            let mut held = run.shared.held();
            held.fields = self.fields;
            held.focus = self.focus;
            held.asked_focus = false;
            held.board = self.board;
            held.events.clear();
            held.notes.clear();
            held.opened.clear();
            held.jobs.clear();
        }
        run.made = self.made;
        self.lists.put_back();
        if let Some(board) = &run.shared.held().board {
            board.ask_again();
        }
        shared.state().tickers = self.timers;
        let now: Vec<(Value, Value)> =
            GivenTable::of(&run.scratch).pairs().collect::<mlua::Result<_>>()?;
        for (key, _) in now {
            run.scratch.raw_set(key, Value::Nil)?;
        }
        for (key, value) in self.scratch {
            run.scratch.raw_set(key, value)?;
        }
        Ok(())
    }
}

/// What a transaction is of, beside any handler.
pub(crate) enum Doing<'a> {
    Handler,
    /// The type's `open`.
    Opening,
    /// One stretch of a load, a task or a method.
    Stretch(&'a mut Stretch),
}

/// What a handler that an input runs gets besides the view.
enum Given {
    Nothing,
    Text(String),
    Files(Vec<FileRef>, Option<Item>),
}

/// How a transaction went once its handler had run.
struct Settled {
    values: MultiValue,
    title: Option<String>,
    frame: Option<Frame>,
    /// The handlers that ran, all of them without a fault.
    ran: Vec<Handler>,
}

impl Handler {
    pub(crate) fn of_pane(label: String, function: Option<&Function>) -> Handler {
        let at = function.map(Function::info).and_then(|info| {
            Some(format!("{}:{}", info.short_src?, info.line_defined.unwrap_or_default()))
        });
        Handler::Pane { label, at: at.unwrap_or_else(|| "?".to_string()) }
    }
}

impl Instance {
    pub(crate) fn pane_told(&mut self, told: Told) {
        let Some(pane) = self.pane.as_ref().map(|run| Arc::clone(&run.shared)) else { return };
        let stopped = self.shared.state().stopped.clone();
        match told {
            Told::Open { args, fields, focus, size, .. } => {
                self.open_pane(&args, fields, focus, size);
            }
            Told::Resized(_) => self.pane_resized(stopped.is_none()),
            Told::Call { id, call } => {
                let Some(why) = stopped else { return self.pane_call(id, call) };
                let answers = vec![Answer { id, end: CallEnd::Refused(why) }];
                pane.sink.update(Update { answers, ..Update::default() });
            }
            Told::CancelCall { id } => self.cancel_call(id),
            Told::Key { chord, came, place: _until_done } if stopped.is_none() => {
                self.time_key(Some(came), |it| it.pane_key(&chord));
            }
            Told::Drop { files, place: _until_done } if stopped.is_none() => self.pane_drop(&files),
            Told::Input(queued) if stopped.is_none() => self.pane_input(queued),
            Told::Focused => {
                if let Some(board) = pane.held().board.as_ref().filter(|_| stopped.is_none()) {
                    board.reload();
                }
            }
            Told::SourceChanged => {
                pane.source_moved.store(false, Ordering::SeqCst);
                if stopped.is_none() {
                    self.redraw();
                }
            }
            Told::Key { .. }
            | Told::Drop { .. }
            | Told::Input(_)
            | Told::OnScreen(_)
            | Told::Closing { .. } => {}
        }
    }

    fn open_pane(
        &mut self,
        args: &JsonMap,
        saved: JsonMap,
        focus: Option<String>,
        size: Option<Size>,
    ) {
        let Some(run) = &mut self.pane else { return };
        let (fields, dropped) = run.shared.declaration.starting_fields(&saved);
        let board = run
            .functions
            .draw
            .is_some()
            .then(|| Board::new(size.unwrap_or(NO_SIZE), self.env.host().clusters()));
        *run.shared.held() = Held { fields, focus: focus.clone(), size, board, ..Held::default() };
        run.fields = saved;
        run.focus = focus;
        let open = run.functions.open.clone();
        let pane = Arc::clone(&run.shared);
        if !dropped.is_empty() {
            self.log_dropped_fields(&dropped);
        }
        let handler = Handler::of_pane("open".to_string(), open.as_ref());
        let lua = self.lua.clone();
        let opened = self.transact(&handler, Doing::Opening, |view| match &open {
            Some(open) => {
                let args = map_to_lua(&lua, args)?;
                pane.held().opening = true;
                let opened = open.call((view, args));
                pane.held().opening = false;
                opened
            }
            None => Ok(MultiValue::new()),
        });
        // Its fields may be half set, and any other handler would save them so.
        if let Err(fault) = opened
            && let Some(why) = fault.said()
        {
            self.stop_pane(why);
        } else if !self.shared.state().listeners.is_empty() {
            self.env.listening_revision.fetch_add(1, Ordering::SeqCst);
            self.declared = true;
        }
    }

    fn log_dropped_fields(&self, dropped: &[String]) {
        let Some(run) = &self.pane else { return };
        self.env.log(
            LogLevel::Warn,
            "plugin.pane.fields_dropped",
            BTreeMap::from([
                ("type".to_string(), run.shared.type_name.clone()),
                ("pane".to_string(), run.shared.pane.clone()),
                ("fields".to_string(), dropped.join(", ")),
                (
                    "impact".to_string(),
                    "each is back at its default, or gone when the type no longer has it"
                        .to_string(),
                ),
                ("check".to_string(), format!("what {} declares in `fields` now", run.shared.path)),
            ]),
        );
    }

    fn pane_resized(&mut self, runs: bool) {
        let Some(run) = &self.pane else { return };
        let Some(size) = run.shared.new_size().take() else { return };
        let is_new = {
            let mut held = run.shared.held();
            if let Some(board) = &mut held.board {
                board.resize(size);
            }
            held.size.replace(size) != Some(size)
        };
        if !runs || !is_new {
            return;
        }
        match run.functions.resized.clone() {
            Some(resized) => self.run_in_pane("resized".to_string(), &resized),
            None => self.redraw(),
        }
    }

    /// Shows what the pane's lists have now, when it holds rows.
    fn redraw(&mut self) {
        let Some(handler) = self.pane.as_ref().and_then(|run| run.functions.draws()) else {
            return;
        };
        let drew = self.transact(&handler, Doing::Handler, |_| Ok(MultiValue::new()));
        if let Err(fault) = drew {
            self.say_in_pane(&fault);
        }
    }

    /// Does what an input asks. One that runs a function waits while a list moves, so that Down and
    /// then Return act on one row, and those after it wait in turn.
    fn pane_input(&mut self, queued: Queued) {
        let at = self.env.clock.monotonic();
        let Some(run) = &mut self.pane else { return };
        if run.kept_inputs.end_a_long_wait(at, queued.is_key())
            && let Some(board) = &mut run.shared.held().board
        {
            board.drop_moves();
        }
        let came = Came { queued, at };
        if run.kept_inputs.is_waiting() {
            run.kept_inputs.add(came);
        } else {
            self.time_key(came.queued.typed_at(), |it| it.take_input(came));
        }
    }

    /// Does a key that `came` then, and tells the pane how long it took. Any other input only does
    /// what it does.
    fn time_key(&mut self, came: Option<CameAt>, act: impl FnOnce(&mut Instance)) {
        let started = Instant::now();
        if let Some(run) = &mut self.pane {
            let key = |came: CameAt| KeyAt { came: came.at(), started, handled: None, drawn: None };
            run.key = came.map(key);
        }
        act(self);
        if let Some(run) = &mut self.pane
            && let Some(key) = run.key.take()
        {
            run.shared.sink.key_done(key.ended());
        }
    }

    /// Goes on with the inputs that wait, as far as the lists have come.
    pub(crate) fn take_kept_inputs(&mut self) {
        let Some(run) = self.pane.as_mut().filter(|run| run.kept_inputs.is_waiting()) else {
            return;
        };
        if let Some(board) = &run.shared.held().board {
            run.kept_inputs.see_where_keys_go(board);
            if board.is_moving() && self.shared.state().stopped.is_none() {
                return;
            }
        }
        if let Some((outcome, queued)) = self.next_kept(KeptInputs::take_first)
            && let Some(before) = self.remember()
        {
            self.time_key(queued.typed_at(), |it| it.do_outcome(before, Ok(outcome), &queued));
        }
        while let Some(came) = self.next_kept(KeptInputs::take_next) {
            self.time_key(came.queued.typed_at(), |it| it.take_input(came));
        }
    }

    /// Takes one of the inputs that waited, while the pane's code runs.
    fn next_kept<T>(&mut self, take: impl FnOnce(&mut KeptInputs) -> Option<T>) -> Option<T> {
        let run = self.pane.as_mut()?;
        if self.shared.state().stopped.is_some() {
            run.kept_inputs.clear();
        }
        take(&mut run.kept_inputs)
    }

    /// What an input is undone to. None once it has said in the pane why there is nothing.
    fn remember(&mut self) -> Option<Before> {
        let before = Before::remember(self.pane.as_ref()?, &self.shared);
        before.map_err(|error| self.say_in_pane(&Fault::raised(error))).ok()
    }

    fn forget_key(&mut self) {
        if let Some(run) = &mut self.pane {
            run.key = None;
        }
    }

    fn take_input(&mut self, came: Came) {
        let Some(input) = came.queued.input().cloned() else {
            self.forget_key();
            return;
        };
        // Before the board takes the input, which is undone with whatever follows from it.
        let Some(before) = self.remember() else { return };
        let Some(run) = &mut self.pane else { return };
        let outcome = {
            let mut held = run.shared.held();
            let Held { board: Some(board), fields, .. } = &mut *held else {
                return came.queued.ignored();
            };
            match board.input(input, &run.functions.bindings, fields) {
                Ok(outcome) if KeptInputs::has_to_wait(&outcome, board) => {
                    // It is timed once it is done.
                    run.key = None;
                    return run.kept_inputs.keep(outcome, came, board);
                }
                outcome => outcome,
            }
        };
        self.do_outcome(before, outcome, &came.queued);
    }

    /// Does what the board made of an input.
    fn do_outcome(&mut self, before: Before, outcome: Result<Outcome, String>, queued: &Queued) {
        let Some(run) = &mut self.pane else { return };
        {
            let mut held = run.shared.held();
            let Held { board: Some(board), focus, .. } = &mut *held else { return };
            if focus.as_deref() != board.focus() {
                *focus = board.focus().map(str::to_string);
            }
        }
        let of_input = |id: &str| run.made.get(id).cloned();
        let nothing = || Ok(MultiValue::new());
        let (handler, function, given) = match outcome {
            Ok(Outcome::Ignored) => {
                // Nobody waits for a key that does nothing.
                run.key = None;
                return queued.ignored();
            }
            Ok(Outcome::Done) => {
                let Some(handler) = run.functions.draws() else { return };
                if let Err(fault) =
                    self.transact_from(before, &handler, Doing::Handler, |_| nothing())
                {
                    // So that a Return sent with a text that is undone is not done either.
                    queued.ignored();
                    self.say_in_pane(&fault);
                }
                return;
            }
            Ok(Outcome::Run { chord }) => {
                (format!("key {chord}"), run.functions.keys.get(&chord).cloned(), Given::Nothing)
            }
            Ok(Outcome::Submit { id, text }) => {
                let submit = of_input(&id).and_then(|made| made.submit);
                (format!("submit of {id}"), submit, Given::Text(text))
            }
            Ok(Outcome::Cancel { id }) => {
                let cancel = of_input(&id).and_then(|made| made.cancel);
                (format!("cancel of {id}"), cancel, Given::Nothing)
            }
            Ok(Outcome::Drop(Dropped { files, item, .. })) => {
                (DROP.to_string(), run.functions.drop.clone(), Given::Files(files, item))
            }
            Err(why) => {
                let handler = Handler::of_pane("keys".to_string(), None);
                let raise = |_: &Table| Err(mlua::Error::runtime(format!("`keys`: {why}")));
                if let Err(fault) = self.transact_from(before, &handler, Doing::Handler, raise) {
                    self.say_in_pane(&fault);
                }
                return;
            }
        };
        if let Some(function) = function {
            self.run_for_input(before, handler, &function, given);
        }
    }

    fn run_for_input(&mut self, before: Before, label: String, function: &Function, given: Given) {
        let handler = Handler::of_pane(label, Some(function));
        if self.is_off(&handler) {
            self.say_off(&handler);
            return;
        }
        let Some(pane) = self.pane.as_ref().map(|run| Arc::clone(&run.shared)) else { return };
        let lua = self.lua.clone();
        pane.begin_stretch(None, true);
        let ran = self.transact_from(before, &handler, Doing::Handler, |view| match given {
            Given::Nothing => function.call(view),
            Given::Text(text) => function.call((view, text)),
            Given::Files(files, item) => {
                let target = item.map(|item| pane_ui::item_value(&lua, &item)).transpose()?;
                function.call((view, files_value(&lua, &files)?, target))
            }
        });
        pane.end_stretch();
        if let Err(fault) = ran {
            self.say_in_pane(&fault);
        }
    }

    fn pane_key(&mut self, chord: &str) {
        let Some(run) = &self.pane else { return };
        // A reload may have taken the key away while the press was on its way.
        let Some(function) = run.functions.keys.get(chord).cloned() else { return };
        let pane = Arc::clone(&run.shared);
        pane.begin_stretch(None, true);
        self.run_in_pane(format!("key {chord}"), &function);
        pane.end_stretch();
    }

    /// Files were dropped on a pane that holds no rows.
    fn pane_drop(&mut self, files: &[FileRef]) {
        let Some(run) = &self.pane else { return };
        // A reload may have taken it away meanwhile.
        let Some(function) = run.functions.drop.clone() else { return };
        let (pane, lua) = (Arc::clone(&run.shared), self.lua.clone());
        pane.begin_stretch(None, true);
        self.run_in_pane_with(DROP.to_string(), &function, |view| {
            function.call((view, files_value(&lua, files)?))
        });
        pane.end_stretch();
    }

    fn run_in_pane(&mut self, label: String, function: &Function) {
        self.run_in_pane_with(label, function, |view| function.call(view));
    }

    /// Runs one handler of the pane, and says in the pane when it fails. Not one that is off.
    fn run_in_pane_with(
        &mut self,
        label: String,
        function: &Function,
        call: impl FnOnce(&Table) -> mlua::Result<MultiValue>,
    ) {
        let handler = Handler::of_pane(label, Some(function));
        if self.is_off(&handler) {
            self.say_off(&handler);
            return;
        }
        if let Err(fault) = self.transact(&handler, Doing::Handler, call) {
            self.say_in_pane(&fault);
        }
    }

    /// Why `handler` is not run any more, when it is off.
    pub(crate) fn why_off(&self, handler: &Handler) -> Option<String> {
        let label = handler.label().unwrap_or("this handler");
        self.is_off(handler).then(|| {
            format!("`{label}` is off since it kept failing, until the type's code starts again")
        })
    }

    /// Files that are dropped look taken, so the person is told when they were not.
    fn say_off(&self, handler: &Handler) {
        if handler.label() == Some(DROP)
            && let Some(why) = self.why_off(handler)
        {
            self.tell_person(why);
        }
    }

    fn is_off(&self, handler: &Handler) -> bool {
        handler.breaker(&mut self.shared.state()).is_some_and(|breaker| breaker.is_disabled())
    }

    pub(crate) fn say_in_pane(&self, fault: &Fault) {
        if let Some(said) = fault.said() {
            self.tell_person(said);
        }
    }

    fn tell_person(&self, said: String) {
        // The pane says already why it stopped, and how to start it again.
        if self.shared.state().stopped.is_some() {
            return;
        }
        if let Some(run) = &self.pane {
            run.shared.sink.update(Update { notice: Some(said), ..Update::default() });
        }
    }

    /// Ends all that the pane's code does and says why in the pane, until the code is started
    /// again.
    fn stop_pane(&mut self, why: String) {
        self.stop_all_work(why.clone());
        if let Some(run) = &self.pane {
            run.shared.sink.failed(why);
        }
    }

    /// Runs `step`, which is the work of `handler`, and everything that follows from it. All of
    /// it is kept, or all of it is undone.
    pub(crate) fn transact(
        &mut self,
        handler: &Handler,
        doing: Doing<'_>,
        step: impl FnOnce(&Table) -> mlua::Result<MultiValue>,
    ) -> Result<MultiValue, Fault> {
        let Some(run) = &self.pane else { return Err(Fault::Over("no pane".to_string())) };
        let before = Before::remember(run, &self.shared).map_err(Fault::raised)?;
        self.transact_from(before, handler, doing, step)
    }

    /// As [`Instance::transact`], and what has happened since `before` is part of it.
    fn transact_from(
        &mut self,
        before: Before,
        handler: &Handler,
        mut doing: Doing<'_>,
        step: impl FnOnce(&Table) -> mlua::Result<MultiValue>,
    ) -> Result<MultiValue, Fault> {
        let Some(run) = &self.pane else { return Err(Fault::Over("no pane".to_string())) };
        let (view, seen) = (run.view.clone(), before.fields.clone());
        let now = self.env.clock.monotonic();
        match self.run_through(handler, &mut doing, seen, || step(&view)) {
            Ok(Settled { values, title, frame, ran }) => {
                let (waits, answer) = match &mut doing {
                    Doing::Stretch(stretch) => (stretch.waits(), stretch.take_answer()),
                    Doing::Handler | Doing::Opening => (false, None),
                };
                // Work that only waits so far has not succeeded yet.
                for handler in ran.iter().skip(usize::from(waits)) {
                    self.settle_breaker(handler, None, None, now);
                }
                self.keep(title, frame, answer);
                Ok(values)
            }
            Err(failed) => {
                let (at_fault, fault) = *failed;
                let undone = self.pane.as_mut().map(|run| before.undo(run, &self.shared));
                if let Some(Err(error)) = undone {
                    // Only for want of memory, which leaves `scratch` neither old nor new.
                    self.stop_pane(describe(&error));
                }
                if let Fault::Raised { limit, error, raised } = &fault {
                    let failure = (*limit, error.clone());
                    self.settle_breaker(&at_fault, Some(&failure), raised.as_ref(), now);
                    // Without its rows the pane has nothing to go on with.
                    if at_fault.label() == Some(DRAW) && self.is_off(&at_fault) {
                        self.stop_pane(error.clone());
                    }
                }
                Err(fault)
            }
        }
    }

    /// Runs `step` and then `changed` until no field moves any more. An error comes with the
    /// handler at fault.
    fn run_through(
        &mut self,
        handler: &Handler,
        doing: &mut Doing<'_>,
        mut seen: JsonMap,
        step: impl FnOnce() -> mlua::Result<MultiValue>,
    ) -> Result<Settled, AtFault> {
        let at_fault = |fault| Box::new((handler.clone(), fault));
        let suspending = match doing {
            Doing::Stretch(stretch) => stretch.suspending.take(),
            Doing::Handler | Doing::Opening => None,
        };
        let before = self.env.clock.thread_cpu();
        let values = self.run_step(handler, suspending, step);
        // Taken now, since `changed` runs as a handler of its own.
        let left = self.shared.state().suspending.take();
        let values = values.map_err(at_fault)?;
        if let Doing::Stretch(stretch) = doing {
            let cpu = self.env.clock.thread_cpu().saturating_sub(before);
            let most_cpu = self.env.limits().call_cpu;
            stretch
                .ran(left, &values, cpu, most_cpu)
                .map_err(|error| at_fault(Fault::wrong(error)))?;
            // Before what it would wait for is started.
            let canceled =
                |call| self.shared.pane().is_some_and(|p| p.waits().canceled.contains(&call));
            if stretch.waiting_call().is_some_and(canceled) {
                return Err(at_fault(Fault::Over(CANCELED.to_string())));
            }
        }
        let mut ran = vec![handler.clone()];
        let Some(run) = &self.pane else { return Err(at_fault(Fault::Over("no pane".into()))) };
        let pane = Arc::clone(&run.shared);
        if matches!(doing, Doing::Opening) {
            // `open` sets up everything itself.
            seen.clone_from(&pane.held().fields);
        }
        let (mut last_to_change, mut round, mut lost_focus) = (None, 0, None);
        let mut drawn_for_focus = 0;
        let frame = loop {
            let now = pane.held().fields.clone();
            let names = pane.declaration.fields.iter().map(|field| field.name.as_str());
            let moved: Vec<_> = names.filter(|name| seen.get(*name) != now.get(*name)).collect();
            if moved.is_empty() {
                let Some(drew) = self.draw(&mut ran)? else { break None };
                lost_focus = drew.lost_focus;
                if drew.moved_a_field {
                    continue;
                }
                if lost_focus.is_some() {
                    break None;
                }
                if drew.for_another_focus {
                    if drawn_for_focus == MOST_ROUNDS {
                        let drew = self.pane.as_ref().and_then(|run| run.functions.draws());
                        let fault = Fault::wrong("the focus keeps changing".to_string());
                        return Err(Box::new((drew.unwrap_or_else(|| handler.clone()), fault)));
                    }
                    drawn_for_focus += 1;
                    continue;
                }
                let frame = self.frame()?;
                // The rows may say that a list ends elsewhere than it was moved to.
                if pane.held().fields != now {
                    continue;
                }
                break frame;
            }
            if round == MOST_ROUNDS {
                let error = format!("these fields keep changing: {}", moved.join(", "));
                let fault = Fault::wrong(error);
                return Err(Box::new((last_to_change.unwrap_or_else(|| handler.clone()), fault)));
            }
            for name in moved {
                // Looked at in the last round only, since it copies the fields.
                let is_last = round + 1 == MOST_ROUNDS;
                let fields = is_last.then(|| pane.held().fields.clone());
                self.run_changed(name, &mut ran)?;
                if fields.is_some_and(|fields| fields != pane.held().fields) {
                    last_to_change = ran.last().cloned();
                }
            }
            seen = now;
            round += 1;
        };
        if let Some(why) = lost_focus {
            return Err(at_fault(Fault::wrong(format!("`view.focus`: {why}"))));
        }
        let label = handler.label().unwrap_or("this handler");
        let most_bytes = self.env.limits().pane_fields_bytes;
        pane.check(label, most_bytes).map_err(|error| at_fault(Fault::wrong(error)))?;
        let title = self.work_out_title(&mut ran)?;
        Ok(Settled { values, title, frame, ran })
    }

    /// What runs when the field `name` has changed, unless it is turned off.
    fn changed_of(&self, name: &str) -> Option<(Handler, Function)> {
        let function = self.pane.as_ref()?.functions.changed.get(name)?.clone();
        let handler = Handler::of_pane(format!("changed.{name}"), Some(&function));
        (!self.is_off(&handler)).then_some((handler, function))
    }

    fn run_changed(&mut self, name: &str, ran: &mut Vec<Handler>) -> Result<(), AtFault> {
        let Some((handler, function)) = self.changed_of(name) else { return Ok(()) };
        let Some(run) = &self.pane else { return Ok(()) };
        let view = run.view.clone();
        self.run_step(&handler, None, || function.call(view))
            .map_err(|fault| Box::new((handler.clone(), fault)))?;
        ran.push(handler);
        Ok(())
    }

    /// What the pane is to be called, which is empty for a type with nothing to call it. None when
    /// the function that says it is off, and the pane keeps the title it has.
    fn work_out_title(&mut self, ran: &mut Vec<Handler>) -> Result<Option<String>, AtFault> {
        let Some(run) = &self.pane else { return Ok(None) };
        let Some(function) = run.functions.title.clone() else { return Ok(Some(String::new())) };
        let handler = Handler::of_pane(TITLE.to_string(), Some(&function));
        if self.is_off(&handler) {
            return Ok(None);
        }
        let (view, pane) = (run.view.clone(), Arc::clone(&run.shared));
        pane.held().only_reads = Some(TITLE);
        let said = self.run_step(&handler, None, || function.call(view));
        pane.held().only_reads = None;
        let title = match said.map(|values| values.into_iter().next()) {
            Ok(None | Some(Value::Nil)) => Some(String::new()),
            Ok(Some(Value::String(title))) => Some(title.to_string_lossy()),
            Ok(Some(other)) => {
                let error =
                    format!("`title` returns a string, and returned a {}", other.type_name());
                return Err(Box::new((handler, Fault::wrong(error))));
            }
            Err(fault) => return Err(Box::new((handler, fault))),
        };
        ran.push(handler);
        Ok(title)
    }

    /// Has the type stack its pieces, and settles its lists in them. None for a pane that holds no
    /// rows.
    fn draw(&mut self, ran: &mut Vec<Handler>) -> Result<Option<Drew>, AtFault> {
        let Some(run) = &self.pane else { return Ok(None) };
        let (Some(function), Some(handler)) = (run.functions.draw.clone(), run.functions.draws())
        else {
            return Ok(None);
        };
        let (view, pane) = (run.view.clone(), Arc::clone(&run.shared));
        if let Some(key) = self.pane.as_mut().and_then(|run| run.key.as_mut()) {
            key.handled.get_or_insert_with(Instant::now);
        }
        let focus_seen = {
            let mut held = pane.held();
            held.only_reads = Some(DRAW);
            held.read_focus = false;
            held.focus.clone()
        };
        let gave = self.run_step(&handler, None, || function.call(view));
        pane.held().only_reads = None;
        let at_fault = |fault| Box::new((handler.clone(), fault));
        let wrong = |error| at_fault(Fault::wrong(error));
        let made = pane_ui::drawn(gave.map_err(at_fault)?.front()).map_err(wrong)?;
        let mut held = pane.held();
        let Held { board: Some(board), fields, focus, asked_focus, read_focus, .. } = &mut *held
        else {
            return Ok(None);
        };
        if *asked_focus && focus.is_none() {
            board.clear_focus();
        }
        // What the pane saved before its code was started, whose piece may be gone since.
        let saved = focus.clone().filter(|_| !*asked_focus && board.focus().is_none());
        board.set_pieces(made.iter().map(|made| made.piece.clone()).collect()).map_err(wrong)?;
        if let Some(saved) = saved {
            let _ = board.set_focus(&saved);
        }
        let asked = focus.as_deref().filter(|_| *asked_focus);
        let lost_focus = asked.and_then(|id| board.set_focus(id).err());
        let before = fields.clone();
        board.settle(fields);
        for made in &made {
            if let Piece::List(list) = &made.piece {
                pane.check_keys(list, fields).map_err(wrong)?;
            }
        }
        // A list that has no item leaves a field empty, and one with a default is never that.
        for field in &pane.declaration.fields {
            if let Some(default) = &field.default
                && !fields.contains_key(&field.name)
            {
                fields.insert(field.name.clone(), default.clone());
            }
        }
        if lost_focus.is_none() {
            *focus = board.focus().map(str::to_string);
            *asked_focus = false;
        }
        let moved_a_field = *fields != before;
        let for_another_focus = *read_focus && *focus != focus_seen;
        drop(held);
        if let Some(run) = &mut self.pane {
            let named = |made: Made| Some((made.piece.id()?.to_string(), made));
            run.made = Arc::new(made.into_iter().filter_map(named).collect());
        }
        if !ran.iter().any(|ran| ran.label() == Some(DRAW)) {
            ran.push(handler);
        }
        Ok(Some(Drew { moved_a_field, lost_focus, for_another_focus }))
    }

    /// Puts the rows together, with one from the type for each item on screen.
    fn frame(&mut self) -> Result<Option<Frame>, AtFault> {
        let Some(run) = &self.pane else { return Ok(None) };
        let Some(handler) = run.functions.draws() else { return Ok(None) };
        let (pane, made, lua) = (Arc::clone(&run.shared), Arc::clone(&run.made), self.lua.clone());
        let (wanted, mut rows_bytes) = {
            let held = pane.held();
            let Some(board) = &held.board else { return Ok(None) };
            (board.wanted(), board.field_text_bytes(&held.fields))
        };
        let mut rows = Vec::with_capacity(wanted.len());
        let fits = |rows_bytes| {
            if rows_bytes > MOST_FRAME_BYTES {
                return Err("the rows on screen take more than 16 MiB".to_string());
            }
            Ok(())
        };
        pane.held().only_reads = Some("row");
        let ran = self.run_step(&handler, None, || {
            fits(rows_bytes).map_err(mlua::Error::runtime)?;
            for wanted in &wanted {
                let Some(row) = made.get(&wanted.list).and_then(|made| made.row.as_ref()) else {
                    continue;
                };
                let gave = pane_ui::item_value(&lua, &wanted.item).and_then(|item| row.call(item));
                let gave: mlua::Result<Value> = gave;
                let read = match gave {
                    Ok(gave) => pane_ui::row(&gave),
                    Err(error) if is_memory_error(&error) => return Err(error),
                    Err(error) => Err(describe(&error)),
                };
                let read = read.and_then(|row| {
                    rows_bytes += row.size_bytes();
                    fits(rows_bytes).map(|()| row)
                });
                rows.push(read.map_err(|why| {
                    let key = wanted.item.key().to_json();
                    mlua::Error::runtime(format!(
                        "`row` of `{}` for the item {key}: {why}",
                        wanted.list
                    ))
                })?);
            }
            Ok(MultiValue::new())
        });
        pane.held().only_reads = None;
        ran.map_err(|fault| Box::new((handler, fault)))?;
        let mut held = pane.held();
        let Held { board: Some(board), fields, .. } = &mut *held else { return Ok(None) };
        Ok(Some(board.frame(fields, wanted, rows)))
    }

    /// Gives the pane what the handler made of it, and sends what the handler had to send.
    fn keep(&mut self, title: Option<String>, frame: Option<Frame>, answer: Option<Answer>) {
        let Some(run) = &mut self.pane else { return };
        if let Some(key) = &mut run.key {
            key.drawn = Some(Instant::now());
        }
        let (update, notes, jobs, may_ask) = {
            let mut held = run.shared.held();
            held.asked_focus = false;
            let update = Update {
                frame,
                fields: (held.fields != run.fields).then(|| held.fields.clone()),
                focus: (held.focus != run.focus).then(|| held.focus.clone().unwrap_or_default()),
                title: title.filter(|title| run.title.as_ref() != Some(title)),
                events: std::mem::take(&mut held.events),
                answers: answer.into_iter().collect(),
                ..Update::default()
            };
            let (notes, jobs) = (std::mem::take(&mut held.notes), std::mem::take(&mut held.jobs));
            (update, notes, jobs, held.may_ask)
        };
        if let Some(fields) = &update.fields {
            run.fields.clone_from(fields);
        }
        if let Some(focus) = &update.focus {
            run.focus = Some(focus.clone()).filter(|focus| !focus.is_empty());
        }
        if update.title.is_some() {
            run.title.clone_from(&update.title);
        }
        let says_something = update.frame.is_some()
            || update.fields.is_some()
            || update.focus.is_some()
            || update.title.is_some()
            || !update.events.is_empty()
            || !update.answers.is_empty();
        let does_something =
            !notes.is_empty() || !jobs.is_empty() || !self.shared.state().emitted.is_empty();
        if (says_something || does_something) && !run.shared.sink.update(update) {
            // The pane is gone, and nothing more is this state's to send.
            self.shared.gate.leave_behind();
            return;
        }
        for note in notes {
            note(&self.shared);
        }
        self.change_jobs(jobs, may_ask);
        if let Some(run) = &self.pane {
            run.shared.held().opened.clear();
        }
        let emitted = std::mem::take(&mut self.shared.state().emitted);
        self.emit(emitted);
        self.mark_dirty();
    }
}

/// The breakers of a pane's handlers, by what each is called in the log.
pub(crate) type PaneBreakers = BTreeMap<String, Breaker>;
