//! Reading a pane type from its file (`docs/pane-types.md`, section 4).
//!
//! The file gives back one table. What it says about the type becomes a [`Declaration`], which the
//! daemon keeps without the code, and the rest is functions.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mlua::chunk::ChunkMode;
use mlua::{Function, Lua, MultiValue, Table, Value};
use zeno_core::diagnostics::LogLevel;
use zeno_core::input::Chord;
use zeno_core::pane_type::Content;
use zeno_core::plugin_action::ActionRunOn;
use zeno_rows::{Bindings, Bound, check_command};

use crate::command::{Param, ParamType, valid_name};
use crate::convert::{lua_to_json, map_to_lua};
use crate::crew::StateId;
use crate::declaration::{Declaration, Event, Method};
use crate::duration;
use crate::given::GivenTable;
use crate::host::{Json, JsonMap, PluginId};
use crate::loader::PluginSource;
use crate::pane_ui::{named, refuse_unknown};
use crate::plugin::{self, HandlerWorld, Phase, Role, Shared, located};
use crate::program_type::{self, ProgramFile};
use crate::runtime::describe;

/// What a type's table may hold.
pub(crate) const TAKES: [&str; 14] = [
    "content", "title", "args", "run", "fields", "open", "changed", "resized", "methods", "events",
    "keys", "draw", "drop", "run_on",
];

/// What Lua may ask of Zeno while a type's file runs. The file runs again for each pane and once
/// more to read what the type declares, so it may do nothing that somebody would notice.
const WHILE_READ: [&str; 13] = [
    "array",
    "config",
    "duration_ms",
    "log",
    "machine",
    "message",
    "now_ms",
    "out_of_memory",
    "person",
    "print",
    "require",
    "spent",
    "thread",
];

/// What a type says about itself, and whether its panes run any code.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeRead {
    pub declaration: Declaration,
    pub runs_code: bool,
    pub run: Option<Run>,
    /// Set for a type whose code is a program.
    pub program: Option<Arc<ProgramFile>>,
}

/// The first command of a type's shells, as its `run` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    Line(String),
    /// A function of the pane's arguments returns it.
    Function,
}

/// A type's table, taken apart.
pub(crate) struct TypeTable {
    pub(crate) declaration: Declaration,
    pub(crate) functions: Functions,
    run: Option<Run>,
}

#[derive(Default)]
pub(crate) struct Functions {
    /// Called for each new pane before it has any code, so it is none of what makes a pane run some.
    run: Option<Function>,
    pub(crate) title: Option<Function>,
    pub(crate) open: Option<Function>,
    /// By the field each is for.
    pub(crate) changed: BTreeMap<String, Function>,
    pub(crate) resized: Option<Function>,
    pub(crate) methods: BTreeMap<String, Function>,
    /// By the chord as the file spells it.
    pub(crate) keys: BTreeMap<String, Function>,
    /// In a type that holds rows, what each of its keys does, a function of `keys` or a command.
    pub(crate) bindings: Bindings,
    /// A type that holds rows has one, and no other does.
    pub(crate) draw: Option<Function>,
    /// Takes the files that are dropped on the pane.
    pub(crate) drop: Option<Function>,
}

impl Functions {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.open.is_none()
            && self.changed.is_empty()
            && self.resized.is_none()
            && self.methods.is_empty()
            && self.keys.is_empty()
            && self.draw.is_none()
            && self.drop.is_none()
    }
}

impl TypeTable {
    pub(crate) fn said(&self) -> TypeRead {
        TypeRead {
            declaration: self.declaration.clone(),
            // A field needs the code that sets it, if only to check that one without a default
            // has a value once the pane is open.
            runs_code: !self.functions.is_empty() || !self.declaration.fields.is_empty(),
            run: self.run.clone(),
            program: None,
        }
    }
}

/// The path of a file that defines a type.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TypeFile<'a> {
    Lua(&'a str),
    /// What a program powers.
    Program(&'a str),
    /// A file of each kind has the type's name. This is the first.
    Both(&'a str),
}

impl<'a> TypeFile<'a> {
    pub(crate) fn path(self) -> &'a str {
        match self {
            TypeFile::Lua(path) | TypeFile::Program(path) | TypeFile::Both(path) => path,
        }
    }
}

/// The files of `source` that each define a type, by the type's name within the plugin.
pub(crate) fn files(source: &PluginSource) -> BTreeMap<&str, TypeFile<'_>> {
    let mut files = BTreeMap::new();
    for path in source.files.keys() {
        let Some((name, suffix)) = type_path(path) else { continue };
        let file = if suffix == "lua" { TypeFile::Lua(path) } else { TypeFile::Program(path) };
        files
            .entry(name)
            .and_modify(|first: &mut TypeFile<'_>| {
                *first = TypeFile::Both(first.path());
            })
            .or_insert(file);
    }
    files
}

/// The type's name and the suffix, if a file at `path` in a plugin defines one.
pub(crate) fn type_path(path: &str) -> Option<(&str, &str)> {
    let (name, suffix) = path.strip_prefix("panes/")?.rsplit_once('.')?;
    (!name.contains('/') && ["lua", "toml"].contains(&suffix)).then_some((name, suffix))
}

impl From<(Declaration, ProgramFile)> for TypeRead {
    fn from((declaration, program): (Declaration, ProgramFile)) -> TypeRead {
        TypeRead { declaration, runs_code: true, run: None, program: Some(Arc::new(program)) }
    }
}

/// The whole name of a type that `plugin` calls `name`: `.viewer` is its own type `viewer`.
pub(crate) fn whole_name(plugin: &PluginId, name: &str) -> String {
    match name.strip_prefix('.') {
        Some(own) => format!("{plugin}.{own}"),
        None => name.to_string(),
    }
}

/// Reads every pane type of the plugin that `plugin` runs, each in a state of its own, so that one
/// file cannot spoil another.
pub(crate) fn read_all(plugin: &Shared, id: StateId) -> BTreeMap<String, Result<TypeRead, String>> {
    let read_one = |path: &str| {
        let shared = Arc::new(plugin.beside(id, Role::Types));
        let lua = plugin::new_state(&shared).map_err(|error| describe(&error))?;
        let interrupts = shared.env.interrupts();
        interrupts.runs(shared.born(), shared.id());
        let read = read_within_budget(&lua, &shared, path);
        interrupts.ran(shared.born());
        read.map(|table| table.said())
    };
    let mut types = BTreeMap::new();
    for (name, file) in files(&plugin.source) {
        let path = file.path();
        let read = match file {
            TypeFile::Lua(path) => read_one(path),
            TypeFile::Program(path) => {
                program_type::read(path, &plugin.source.files[path]).map(TypeRead::from)
            }
            TypeFile::Both(_) => Err(format!(
                "panes/{name}.lua and panes/{name}.toml both define the type `{name}`: remove one"
            )),
        };
        if let Err(error) = &read {
            plugin.state().counters.error(plugin.env.clock.now_ms(), path, error, None);
            plugin.env.log(
                LogLevel::Warn,
                "plugin.pane_type.refused",
                BTreeMap::from([
                    ("plugin".to_string(), plugin.id().to_string()),
                    ("type".to_string(), format!("{}.{name}", plugin.id())),
                    ("error".to_string(), error.clone()),
                    (
                        "impact".to_string(),
                        "no pane of this type can be made, and those there are keep what they hold \
                         and run no code"
                            .to_string(),
                    ),
                    ("check".to_string(), format!("{path} in the plugin")),
                ]),
            );
        }
        types.insert(name.to_string(), read);
    }
    types
}

/// Runs the file at `path` as a plugin's `init.lua` runs, with a load's budget.
pub(crate) fn read_within_budget(
    lua: &Lua,
    shared: &Shared,
    path: &str,
) -> Result<TypeTable, String> {
    within_budget(shared, path, || read(lua, &shared.source, path))
}

/// The first command that the type at `path` gives a pane made with `args`.
pub(crate) fn first_command(
    lua: &Lua,
    shared: &Shared,
    path: &str,
    args: &JsonMap,
) -> Result<String, String> {
    let table = read_within_budget(lua, shared, path)?;
    let run = table.functions.run.ok_or_else(|| format!("{path} has no function `run` now"))?;
    within_budget(shared, path, || {
        let args = map_to_lua(lua, args).map_err(|error| describe(&error))?;
        let line = match run.call::<Value>(args).map_err(|error| describe(&error))? {
            Value::String(line) => line.to_string_lossy(),
            other => {
                return Err(format!("`run` returns the line to run, and not {}", named(&other)));
            }
        };
        check_line(&line)?;
        Ok(line)
    })
}

fn check_line(line: &str) -> Result<(), String> {
    if line.trim().is_empty() || line.contains('\0') {
        return Err("`run` gives the shell a line, so it is not empty".to_string());
    }
    Ok(())
}

/// Does `work` with a load's budget, and allows it what a type's file may do.
fn within_budget<T>(
    shared: &Shared,
    path: &str,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let limits = shared.env.limits();
    shared.begin(
        Phase::Declaring,
        limits.init_instructions,
        limits.load_cpu,
        HandlerWorld::Unread,
        None,
    );
    let done = work();
    let mut state = shared.state();
    state.phase = Phase::Idle;
    if let Some((_, detail)) = state.budget.failure(|| path.to_string()) {
        return Err(detail);
    }
    if std::mem::take(&mut state.out_of_memory) {
        return Err(format!("{path} ran out of memory"));
    }
    done
}

/// Runs the file at `path` and takes its table apart. The caller has begun a budget for it.
fn read(lua: &Lua, source: &PluginSource, path: &str) -> Result<TypeTable, String> {
    let name = path.trim_start_matches("panes/").trim_end_matches(".lua");
    check_type_name(path, name)?;
    let text = source.files.get(path).map(String::as_str).unwrap_or_default();
    let given = lua
        .load(text)
        .set_name(format!("@{path}"))
        .set_mode(ChunkMode::Text)
        .call::<Value>(())
        .map_err(|error| describe(&error))?;
    let Value::Table(table) = given else {
        return Err(format!(
            "{path}: a pane type's file returns the type's table, and this one returned {}",
            named(&given)
        ));
    };
    take_apart(&table).map_err(|wrong| format!("{path}: {wrong}"))
}

pub(crate) fn check_type_name(path: &str, name: &str) -> Result<(), String> {
    PluginId::new(name).map(drop).map_err(|_| {
        format!(
            "{path}: a pane type is named by its file, which starts with a lowercase letter and \
             holds at most 32 lowercase letters, digits and underscores"
        )
    })
}

fn take_apart(table: &Table) -> Result<TypeTable, String> {
    let mut given = entries(table, "the type")?;
    refuse_unknown(&given, &TAKES, "the type")?;
    let content = content_of(given.remove("content"))?;
    let run_on = run_on(given.remove("run_on").as_ref())?;
    let mut functions = Functions {
        title: function(given.remove("title"), "`title`")?,
        open: function(given.remove("open"), "`open`")?,
        resized: function(given.remove("resized"), "`resized`")?,
        draw: function(given.remove("draw"), "`draw`")?,
        drop: function(given.remove("drop"), "`drop`")?,
        ..Functions::default()
    };
    let holds_rows = content == Content::Rows;
    if holds_rows && functions.draw.is_none() {
        return Err("a type that holds rows has a function `draw`, which returns them".into());
    }
    if !holds_rows && functions.draw.is_some() {
        return Err(
            "`draw` gives rows, and only a type with `content = \"rows\"` holds them".into()
        );
    }
    if holds_rows && given.contains_key("run") {
        return Err(
            "`run` is the first command of a shell, and a type that holds rows has none".into()
        );
    }
    let run = match given.remove("run") {
        None => None,
        Some(Value::String(line)) => {
            let line = line.to_string_lossy();
            check_line(&line)?;
            Some(Run::Line(line))
        }
        Some(Value::Function(run)) => {
            functions.run = Some(run);
            Some(Run::Function)
        }
        Some(other) => {
            let other = named(&other);
            return Err(format!("`run` is a line or a function that returns one, and not {other}"));
        }
    };
    let args = params(given.remove("args"), "args")?;
    let fields = params(given.remove("fields"), "fields")?;
    for (name, run) in table_entries(given.remove("changed"), "`changed`")? {
        if !fields.iter().any(|field| field.name == name) {
            return Err(format!("`changed.{name}` is for a field, and `fields` has no `{name}`"));
        }
        functions.changed.insert(name.clone(), function_of(&run, &format!("`changed.{name}`"))?);
    }
    let mut methods = Vec::new();
    for (name, spec) in table_entries(given.remove("methods"), "`methods`")? {
        let what = format!("`methods.{name}`");
        check_name(&name, "a method")?;
        let mut spec = table_entries(Some(spec), &what)?;
        refuse_unknown(&spec, &["args", "run"], &what)?;
        let args = params(spec.remove("args"), &format!("methods.{name}.args"))?;
        let run = spec.remove("run").unwrap_or(Value::Nil);
        functions.methods.insert(name.clone(), function_of(&run, &format!("{what}: `run`"))?);
        methods.push(Method { name, args });
    }
    let mut events = Vec::new();
    for (name, spec) in table_entries(given.remove("events"), "`events`")? {
        check_name(&name, "an event")?;
        if fields.iter().any(|field| field.name == name) {
            return Err(format!(
                "`{name}` is both a field and an event, and whoever waits for one waits for it by \
                 its name alone"
            ));
        }
        events.push(Event { fields: params(Some(spec), &format!("events.{name}"))?, name });
    }
    let keys = table_entries(given.remove("keys"), "`keys`")?;
    let names = keys.keys().cloned().collect();
    if holds_rows {
        bind(keys, &mut functions)?;
    } else {
        functions.keys = key_functions(keys)?;
    }
    Ok(TypeTable {
        declaration: Declaration {
            content,
            run_on,
            args,
            fields,
            methods,
            events,
            keys: names,
            takes_drops: functions.drop.is_some(),
        },
        functions,
        run,
    })
}

/// The keys of a type whose panes hold no rows.
fn key_functions(keys: BTreeMap<String, Value>) -> Result<BTreeMap<String, Function>, String> {
    let mut chords = BTreeSet::new();
    let mut functions = BTreeMap::new();
    for (key, run) in keys {
        let chord = Chord::parse(&key).map_err(|wrong| format!("`keys[\"{key}\"]`: {wrong}"))?;
        if !chords.insert(chord) {
            return Err(format!("`keys[\"{key}\"]` is there under another spelling too"));
        }
        if matches!(run, Value::String(_)) {
            return Err(format!(
                "`keys[\"{key}\"]` names a list's command, and only a pane that holds rows has \
                 lists: give it a function"
            ));
        }
        let function = function_of(&run, &format!("`keys[\"{key}\"]`"))?;
        functions.insert(key, function);
    }
    Ok(functions)
}

/// The keys of a type that holds rows: each runs a function, or stands for a list's command.
fn bind(keys: BTreeMap<String, Value>, functions: &mut Functions) -> Result<(), String> {
    let mut bound = Vec::new();
    for (key, does) in keys {
        let what = format!("`keys[\"{key}\"]`");
        let does = match does {
            Value::Function(function) => {
                functions.keys.insert(key.clone(), function);
                Bound::Function
            }
            Value::String(command) => {
                let command = command.to_string_lossy();
                check_command(&command).map_err(|wrong| format!("{what}: {wrong}"))?;
                Bound::Command(command)
            }
            other => {
                return Err(format!(
                    "{what} is a function or a list's command, such as \"down\" or \"files.down\", \
                     and was given {}",
                    named(&other)
                ));
            }
        };
        bound.push((key, does));
    }
    let (bindings, refused) = Bindings::read(bound);
    if let Some(wrong) = refused.first() {
        return Err(format!("`keys`: {wrong}"));
    }
    functions.bindings = bindings;
    Ok(())
}

/// The one place that says which contents a type in Lua may have.
fn content_of(given: Option<Value>) -> Result<Content, String> {
    let wanted = "`content` says what the type's panes hold: \"shell\", \"rows\" or \"web\"";
    let Some(Value::String(word)) = given else { return Err(wanted.to_string()) };
    let word = word.to_string_lossy();
    match Content::parse(&word) {
        Some(content @ (Content::Shell | Content::Rows)) => Ok(content),
        Some(Content::Web) => Err(format!(
            "this version has no pane types that hold {word} yet: `content` can be \"shell\" or \
             \"rows\""
        )),
        Some(Content::Conversation) | None => Err(format!("{wanted}, and is {word:?}")),
    }
}

fn run_on(given: Option<&Value>) -> Result<ActionRunOn, String> {
    let word = match given {
        None => return Ok(ActionRunOn::Pane),
        Some(Value::String(word)) => ActionRunOn::parse(&word.to_string_lossy()),
        Some(_) => None,
    };
    word.ok_or_else(|| "`run_on` is \"pane\" or \"workstation\"".into())
}

fn params(given: Option<Value>, what: &str) -> Result<Vec<Param>, String> {
    let given = given.unwrap_or(Value::Nil);
    let specs = match lua_to_json(&given).map_err(|held| format!("`{what}` holds {held}"))? {
        Json::Null => return Ok(Vec::new()),
        Json::Object(specs) => specs,
        _ => return Err(format!("`{what}` is a table of named types")),
    };
    let mut params = specs
        .iter()
        .map(|(name, spec)| param(name, spec, &format!("`{what}.{name}`")))
        .collect::<Result<Vec<_>, _>>()?;
    params.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(params)
}

/// A field, an argument or a part of an event: a type's name, or a table with one.
pub(crate) fn param(name: &str, spec: &Json, what: &str) -> Result<Param, String> {
    check_name(name, what)?;
    let short;
    let spec = match spec {
        Json::String(word) => {
            short = JsonMap::from_iter([("type".to_string(), Json::from(word.as_str()))]);
            &short
        }
        Json::Object(spec) => spec,
        _ => return Err(format!("{what} is a type's name or a table with a `type`")),
    };
    let known = ["type", "of", "values", "default", "optional", "help"];
    if let Some(unknown) = spec.keys().find(|key| !known.contains(&key.as_str())) {
        return Err(format!("{what} has `{unknown}`, and it takes only {}", known.join(", ")));
    }
    let word = |key: &str| spec.get(key).and_then(Json::as_str);
    let list = word("type") == Some("list");
    if !list && spec.contains_key("of") {
        return Err(format!("{what}: `of` says what a list holds, and this is no list"));
    }
    let kind =
        word(if list { "of" } else { "type" }).and_then(ParamType::parse).ok_or_else(|| {
            let of = if list { "`of` for what the list holds" } else { "a `type`" };
            let or_list = if list { "" } else { " or list" };
            format!(
                "{what} needs {of}: string, int, number, bool, duration, time, pane, enum, \
             file{or_list}"
            )
        })?;
    let values = match spec.get("values") {
        None => Some(Vec::new()),
        Some(Json::Array(values)) => {
            values.iter().map(|value| value.as_str().map(str::to_string)).collect()
        }
        Some(_) => None,
    };
    let values = values.ok_or_else(|| format!("{what}: `values` is a list of strings"))?;
    if (kind == ParamType::Enum) == values.is_empty() {
        return Err(format!("{what}: an `enum` lists its `values`, and no other type does"));
    }
    let optional = match spec.get("optional") {
        None => false,
        Some(Json::Bool(optional)) => *optional,
        Some(_) => return Err(format!("{what}: `optional` is true or false")),
    };
    let help = match spec.get("help") {
        None => String::new(),
        Some(Json::String(help)) => help.clone(),
        Some(_) => return Err(format!("{what}: `help` is a string")),
    };
    let mut param = Param {
        name: name.to_string(),
        kind,
        values,
        required: !optional,
        default: None,
        help,
        repeatable: list,
        variadic: false,
    };
    if let Some(default) = spec.get("default") {
        let default = match default {
            Json::String(text) if kind == ParamType::Duration && !list => {
                let length = duration::parse(text).map_err(|wrong| format!("{what}: {wrong}"))?;
                Json::from(u64::try_from(length.as_millis()).unwrap_or(u64::MAX))
            }
            given => given.clone(),
        };
        let fitting = param.fits(&default).map_err(|wrong| format!("{what}: its default: {wrong}"));
        param.default = Some(fitting?);
    }
    Ok(param)
}

pub(crate) fn check_name(name: &str, what: &str) -> Result<(), String> {
    if valid_name(name) {
        return Ok(());
    }
    Err(format!(
        "{what} is named `{name}`, and a name holds at most 32 lowercase letters, digits, `_` and \
         `-` and starts with a letter"
    ))
}

fn entries(table: &Table, what: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut entries = BTreeMap::new();
    for pair in GivenTable::of(table).pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|error| describe(&error))?;
        let Value::String(key) = key else {
            return Err(format!("{what} has {}, and it takes only names", named(&key)));
        };
        entries.insert(key.to_string_lossy(), value);
    }
    Ok(entries)
}

fn table_entries(given: Option<Value>, what: &str) -> Result<BTreeMap<String, Value>, String> {
    match given {
        None => Ok(BTreeMap::new()),
        Some(Value::Table(table)) => entries(&table, what),
        Some(other) => Err(format!("{what} is a table, and was given {}", named(&other))),
    }
}

fn function(given: Option<Value>, what: &str) -> Result<Option<Function>, String> {
    given.map(|given| function_of(&given, what)).transpose()
}

fn function_of(given: &Value, what: &str) -> Result<Function, String> {
    match given {
        Value::Function(function) => Ok(function.clone()),
        other => Err(format!("{what} is a function, and was given {}", named(other))),
    }
}

/// Has every function of `raw` that does more than [`WHILE_READ`] allows raise while the state
/// runs a type's file.
pub(crate) fn refuse_while_read(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let refusing = |function: Function| {
        let shared = Arc::clone(shared);
        located(lua, move |_, given: MultiValue| {
            if shared.state().phase == Phase::Declaring {
                return Err(mlua::Error::runtime(
                    "a pane type's file only returns the type's table, and `run` only a line: do \
                     this in `open` or in another function that is given the `view`",
                ));
            }
            function.call::<MultiValue>(given)
        })
    };
    let mut held = Vec::new();
    for pair in GivenTable::of(raw).pairs::<Value, Value>() {
        let (key, value) = pair?;
        let allowed =
            key.as_string().is_some_and(|key| WHILE_READ.iter().any(|name| *key == **name));
        match value {
            Value::Function(function) if !allowed => held.push((raw.clone(), key, function)),
            // `zeno.json` only turns text into tables and back, and the file is not given the view.
            Value::Table(table)
                if key.as_string().is_none_or(|key| *key != *"json" && *key != *"view") =>
            {
                for pair in GivenTable::of(&table).pairs::<Value, Value>() {
                    if let (key, Value::Function(function)) = pair? {
                        held.push((table.clone(), key, function));
                    }
                }
            }
            _ => {}
        }
    }
    for (table, key, function) in held {
        table.raw_set(key, refusing(function)?)?;
    }
    Ok(())
}
