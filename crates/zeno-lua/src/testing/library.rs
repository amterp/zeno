//! `require("zeno.test")`: the Lua side of the harness, and the state a test file runs in.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::{Function, HookTriggers, Lua, Table, Value, Variadic, VmState};
use zeno_core::diagnostics::poison;
use zeno_core::file_ref::FileRef;
use zeno_core::plugin_prompt::{Pick, PluginAsks};
use zeno_rows::{LaidRow, Placed};

use super::harness::{Answer, EndingFields, Finishing, Harness, ending};
use super::typed::Called;
use super::{CaseReport, SpawnFixtureEvent};
use crate::convert::{json_to_lua, json_to_lua_with_null, lua_to_json, map_to_lua};
use crate::duration;
use crate::given::GivenTable;
use crate::host::{Clock, ExecResult, FakeClock, Json, JsonMap, OutputStream, SpawnExit};
use crate::loader::PluginSource;
use crate::pane_code::CallEnd;
use crate::plugin::caller;
use crate::runtime::{Outcome, Ran, describe};
use crate::sandbox;

/// A test is the plugin author's own code, so its limits only stop a runaway.
const MEMORY_BYTES: usize = 256 * 1024 * 1024;
const CASE_INSTRUCTIONS: u64 = 2_000_000_000;
const HOOK_EVERY: u32 = 100_000;

/// What one test file's state shares with the functions it calls.
pub(super) struct Session {
    source: PluginSource,
    harness: Option<Harness>,
    pub(super) cases: Vec<CaseReport>,
    output: Vec<String>,
    instructions: u64,
}

type Shared = Arc<Mutex<Session>>;

fn session(shared: &Shared) -> MutexGuard<'_, Session> {
    poison::lock(shared, "plugin.test")
}

/// The clock of the case that is running, for the test file's own `os.time`.
struct CaseClock(Shared);

impl Clock for CaseClock {
    fn now_ms(&self) -> u64 {
        session(&self.0).harness.as_ref().map_or(FakeClock::START_MS, Harness::now)
    }

    fn monotonic(&self) -> Duration {
        Duration::from_millis(self.now_ms().saturating_sub(FakeClock::START_MS))
    }
}

/// An error at the line of the test that made the call.
fn failed(lua: &Lua, message: impl std::fmt::Display) -> mlua::Error {
    match caller(lua).as_str() {
        "?" => mlua::Error::runtime(message),
        at => mlua::Error::runtime(format!("{at}: {message}")),
    }
}

/// Runs one fixture against the case's harness.
fn with<R>(
    lua: &Lua,
    shared: &Shared,
    run: impl FnOnce(&mut Harness) -> Result<R, String>,
) -> mlua::Result<R> {
    let mut session = session(shared);
    let Some(harness) = session.harness.as_mut() else {
        return Err(failed(
            lua,
            "this is called inside a t.case, which gives it a plugin to act on",
        ));
    };
    run(harness).map_err(|error| failed(lua, error))
}

/// A pane where a test names one: the table `t.pane` returned, or an id or callsign.
fn reference(lua: &Lua, what: &str, value: &Value) -> mlua::Result<String> {
    match value {
        Value::String(text) => Ok(text.to_string_lossy()),
        Value::Table(table) => match table.get::<Option<String>>("id")? {
            Some(id) => Ok(id),
            None => Err(failed(lua, format!("{what}: expected a pane, and the table has no `id`"))),
        },
        other => Err(failed(
            lua,
            format!("{what}: expected a pane, and was given a {}", other.type_name()),
        )),
    }
}

fn optional_reference(lua: &Lua, what: &str, value: &Value) -> mlua::Result<Option<String>> {
    match value {
        Value::Nil | Value::Boolean(false) => Ok(None),
        other => reference(lua, what, other).map(Some),
    }
}

fn group_reference(lua: &Lua, what: &str, value: &Value) -> mlua::Result<String> {
    match value {
        Value::String(text) => Ok(text.to_string_lossy()),
        Value::Table(table) => table.get("group"),
        other => Err(failed(
            lua,
            format!("{what}: expected a group, and was given a {}", other.type_name()),
        )),
    }
}

/// A member where a test names one: a name, or a pane, which goes by its callsign.
fn member(lua: &Lua, what: &str, value: &Value) -> mlua::Result<String> {
    match value {
        Value::Table(table) => match table.get::<Option<String>>("callsign")? {
            Some(callsign) => Ok(callsign),
            None => reference(lua, what, value),
        },
        other => reference(lua, what, other),
    }
}

/// A pane the test passed where its id is meant, as in `parent = otter`.
fn pane_to_id(value: Json) -> Json {
    match value {
        Json::Object(fields) if fields.contains_key("id") && fields.contains_key("callsign") => {
            fields.get("id").cloned().unwrap_or(Json::Null)
        }
        Json::Array(items) => Json::Array(items.into_iter().map(pane_to_id).collect()),
        other => other,
    }
}

fn fields(lua: &Lua, what: &str, value: &Value) -> mlua::Result<JsonMap> {
    let given = fields_as_given(lua, what, value)?;
    Ok(given.into_iter().map(|(key, value)| (key, pane_to_id(value))).collect())
}

fn fields_as_given(lua: &Lua, what: &str, value: &Value) -> mlua::Result<JsonMap> {
    let json = match value {
        Value::Nil => return Ok(JsonMap::new()),
        Value::Table(_) => lua_to_json(value)
            .map_err(|error| failed(lua, format!("{what}: the table holds {error}")))?,
        other => {
            return Err(failed(
                lua,
                format!("{what}: expected a table, and was given a {}", other.type_name()),
            ));
        }
    };
    match json {
        Json::Object(fields) => Ok(fields),
        Json::Array(items) if items.is_empty() => Ok(JsonMap::new()),
        _ => Err(failed(
            lua,
            format!("{what}: expected a table of named fields, and was given a list"),
        )),
    }
}

/// A file as a test writes it: a path, or what is known of it.
fn file_given(lua: &Lua, what: &str, file: Value) -> mlua::Result<FileRef> {
    match file {
        Value::String(path) => Ok(FileRef { path: path.to_string_lossy(), ..FileRef::default() }),
        other => serde_json::from_value(Json::Object(fields(lua, what, &other)?))
            .map_err(|error| failed(lua, format!("{what}: {error}"))),
    }
}

fn list(lua: &Lua, items: impl IntoIterator<Item = Json>) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for item in items {
        table.raw_push(json_to_lua(lua, &item)?)?;
    }
    Ok(table)
}

/// How a call of a pane type's method ended, or `{ waits = true, call }`.
fn called_table(lua: &Lua, called: Called) -> mlua::Result<Value> {
    let said = match called {
        Called::Waits(call) => serde_json::json!({ "waits": true, "call": call }),
        Called::Ended(CallEnd::Done(value)) => {
            serde_json::json!({ "ended": "done", "value": value })
        }
        Called::Ended(CallEnd::Refused(error)) => {
            serde_json::json!({ "ended": "refused", "error": error })
        }
        Called::Ended(CallEnd::Unknown(error)) => {
            serde_json::json!({ "ended": "unknown", "error": error })
        }
    };
    json_to_lua(lua, &said)
}

/// A row that a pane shows. A part has its text by name, since `t.eq` compares no table that is
/// both a list and a set of names.
fn row_table(lua: &Lua, row: &LaidRow) -> mlua::Result<Table> {
    let stands_for = |table: &Table, file: &Option<FileRef>, link: &Option<String>| {
        if let Some(file) = file {
            let file = serde_json::to_value(file).map_err(mlua::Error::external)?;
            table.raw_set("file", json_to_lua(lua, &file)?)?;
        }
        table.raw_set("link", link.as_deref())
    };
    let parts = lua.create_table()?;
    for Placed { span, .. } in &row.spans {
        let part = lua.create_table()?;
        part.raw_set("text", span.text.as_str())?;
        part.raw_set("fg", span.style.fg.map(|color| color.to_string()))?;
        part.raw_set("bg", span.style.bg.map(|color| color.to_string()))?;
        part.raw_set("bold", span.style.bold.then_some(true))?;
        part.raw_set("dim", span.style.dim.then_some(true))?;
        stands_for(&part, &span.file, &span.link)?;
        parts.raw_push(part)?;
    }
    let table = lua.create_table()?;
    table.raw_set("text", row.text().trim_end())?;
    table.raw_set("selected", row.selected)?;
    table.raw_set("parts", parts)?;
    stands_for(&table, &row.file, &row.link)?;
    Ok(table)
}

/// What a test does with a pane whose type the plugin defines.
fn register_types(lua: &Lua, shared: &Shared, t: &Table) -> mlua::Result<()> {
    let this = Arc::clone(shared);
    t.set(
        "open_type",
        lua.create_function(move |lua, (name, given): (String, Value)| {
            let given = fields(lua, "t.open_type", &given)?;
            let pane = with(lua, &this, |harness| harness.open_type(&name, given))?;
            json_to_lua(lua, &serde_json::to_value(pane).map_err(mlua::Error::external)?)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "rows",
        lua.create_function(move |lua, pane: Value| {
            let pane = reference(lua, "t.rows", &pane)?;
            let rows = with(lua, &this, |harness| harness.rows_of_type("t.rows", &pane))?;
            let rows = rows.iter().map(|row| row_table(lua, row));
            lua.create_sequence_from(rows.collect::<mlua::Result<Vec<_>>>()?)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "call",
        lua.create_function(
            move |lua, (pane, method, args, opts): (Value, String, Value, Option<Table>)| {
                let pane = reference(lua, "t.call", &pane)?;
                let args = fields(lua, "t.call", &args)?;
                let caller = opts.map_or(Ok(Value::Nil), |opts| opts.get("caller"))?;
                let caller = optional_reference(lua, "t.call", &caller)?;
                let call = |harness: &mut Harness| harness.call_type(&pane, &method, &args, caller);
                called_table(lua, with(lua, &this, call)?)
            },
        )?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "call_ended",
        lua.create_function(move |lua, (pane, call): (Value, u64)| {
            let pane = reference(lua, "t.call_ended", &pane)?;
            called_table(lua, with(lua, &this, |harness| harness.call_of_type(&pane, call))?)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "cancel_call",
        lua.create_function(move |lua, (pane, call): (Value, u64)| {
            let pane = reference(lua, "t.cancel_call", &pane)?;
            with(lua, &this, |harness| harness.cancel_call_of_type(&pane, call))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "view",
        lua.create_function(move |lua, pane: Value| {
            let pane = reference(lua, "t.view", &pane)?;
            json_to_lua(lua, &with(lua, &this, |harness| harness.view_of_type(&pane))?)
        })?,
    )?;

    register_hands(lua, shared, t)
}

/// What a person does in a pane whose type the plugin defines.
fn register_hands(lua: &Lua, shared: &Shared, t: &Table) -> mlua::Result<()> {
    let this = Arc::clone(shared);
    t.set(
        "key",
        lua.create_function(move |lua, (pane, chord): (Value, String)| {
            let pane = reference(lua, "t.key", &pane)?;
            with(lua, &this, |harness| harness.type_key(&pane, &chord))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "type_text",
        lua.create_function(move |lua, (pane, text): (Value, String)| {
            let pane = reference(lua, "t.type_text", &pane)?;
            with(lua, &this, |harness| harness.type_text(&pane, text))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "click",
        lua.create_function(move |lua, (pane, at): (Value, Value)| {
            let pane = reference(lua, "t.click", &pane)?;
            let at = serde_json::from_value(Json::Object(fields(lua, "t.click", &at)?))
                .map_err(|error| failed(lua, format!("t.click: {error}")))?;
            with(lua, &this, |harness| harness.click(&pane, at))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "drop",
        lua.create_function(move |lua, (pane, files, at): (Value, Vec<Value>, Option<Value>)| {
            const WHAT: &str = "t.drop";
            let pane = reference(lua, WHAT, &pane)?;
            let files = files.into_iter().map(|file| file_given(lua, WHAT, file));
            let files = files.collect::<mlua::Result<_>>()?;
            let at = at.map(|at| {
                serde_json::from_value(Json::Object(fields(lua, WHAT, &at)?))
                    .map_err(|error| failed(lua, format!("{WHAT}: {error}")))
            });
            let at = at.transpose()?;
            with(lua, &this, |harness| harness.drop_files(&pane, files, at))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "resize",
        lua.create_function(move |lua, (pane, size): (Value, Value)| {
            let pane = reference(lua, "t.resize", &pane)?;
            let size = serde_json::from_value(Json::Object(fields(lua, "t.resize", &size)?))
                .map_err(|error| failed(lua, format!("t.resize: {error}")))?;
            with(lua, &this, |harness| harness.resize(&pane, size))
        })?,
    )?;

    Ok(())
}

/// `value` as Lua sees it, where a table with nothing in it may be either.
fn empty_lists_as_tables(value: &Json) -> Json {
    match value {
        Json::Array(items) if items.is_empty() => Json::Object(JsonMap::new()),
        Json::Array(items) => items.iter().map(empty_lists_as_tables).collect(),
        Json::Object(map) => {
            map.iter().map(|(name, held)| (name.clone(), empty_lists_as_tables(held))).collect()
        }
        other => other.clone(),
    }
}

fn outcome_table(lua: &Lua, outcome: &Outcome) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    table.set("stdout", outcome.stdout.as_str())?;
    table.set("stderr", outcome.stderr.as_str())?;
    table.set("exit", outcome.exit)?;
    if let Some(json) = &outcome.json {
        table.set("json", json_to_lua(lua, json)?)?;
    }
    Ok(table)
}

/// An outcome, `{ prompt = ... }` for a handler that waits on the person, or
/// `{ waits = true }` for one that waits on an intent.
fn ran_table(lua: &Lua, ran: &Ran) -> mlua::Result<Table> {
    let prompt = match ran {
        Ran::Done(outcome) => return outcome_table(lua, outcome),
        Ran::Asks(prompt) => prompt,
        Ran::Waits(_) => {
            let table = lua.create_table()?;
            table.set("waits", true)?;
            return Ok(table);
        }
    };
    let asked = lua.create_table()?;
    asked.set("id", prompt.id)?;
    asked.set("title", prompt.asks.title.as_str())?;
    match &prompt.asks.kind {
        PluginAsks::Pick(pick) => {
            asked.set("kind", "pick")?;
            asked.set("options", options_table(lua, pick)?)?;
            asked.set("multiple", pick.multiple.then_some(true))?;
        }
        PluginAsks::Input { placeholder } => {
            asked.set("kind", "input")?;
            asked.set("placeholder", placeholder.as_str())?;
        }
        PluginAsks::Confirm(confirm) => {
            asked.set("kind", "confirm")?;
            if let Some(markdown) = &confirm.markdown {
                let body = lua.create_table()?;
                body.set("markdown", markdown.as_str())?;
                asked.set("body", body)?;
            }
            asked.set("confirm", confirm.label.as_str())?;
            asked.set("tone", confirm.tone.name())?;
            asked.set("type_to_confirm", confirm.type_to_confirm.as_deref())?;
        }
    }
    let table = lua.create_table()?;
    table.set("prompt", asked)?;
    Ok(table)
}

/// A pick's options as a plugin may write them: names alone, or a table each.
fn options_table(lua: &Lua, pick: &Pick) -> mlua::Result<Table> {
    let listed = lua.create_table()?;
    for option in &pick.options {
        if pick.is_plain() {
            listed.raw_push(option.id.as_str())?;
            continue;
        }
        let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
        let table = lua.create_table()?;
        table.set("id", option.id.as_str())?;
        table.set("label", option.label.as_str())?;
        table.set("detail", said(&option.detail))?;
        table.set("section", said(&option.section))?;
        table.set("selected", option.selected.then_some(true))?;
        listed.raw_push(table)?;
    }
    Ok(listed)
}

/// The prompt a test names by the table `t.run_action` returned for it, or none for the newest.
fn prompt_id(lua: &Lua, what: &str, asked: &Value) -> mlua::Result<Option<u64>> {
    match asked {
        Value::Nil => Ok(None),
        Value::Table(asked) => match asked.get::<Option<Table>>("prompt")? {
            Some(prompt) => Ok(Some(prompt.get("id")?)),
            None => Err(failed(lua, format!("{what}: expected the table `t.run_action` returned"))),
        },
        other => Err(failed(
            lua,
            format!(
                "{what}: expected the table `t.run_action` returned, and was given a {}",
                other.type_name()
            ),
        )),
    }
}

/// A state for one test file, with `require("zeno.test")` in it.
pub(super) fn new_state(source: &PluginSource) -> mlua::Result<(Lua, Shared)> {
    let shared: Shared = Arc::new(Mutex::new(Session {
        source: source.clone(),
        harness: None,
        cases: Vec::new(),
        output: Vec::new(),
        instructions: 0,
    }));
    let lua = sandbox::new_state(MEMORY_BYTES)?;
    let clock: Arc<dyn Clock> = Arc::new(CaseClock(Arc::clone(&shared)));
    let globals = lua.globals();
    globals.set("os", sandbox::os_table(&lua, &clock)?)?;
    for unsafe_global in ["dofile", "loadfile", "load", "collectgarbage", "warn"] {
        globals.set(unsafe_global, Value::Nil)?;
    }

    let counted = Arc::clone(&shared);
    lua.set_global_hook(HookTriggers::new().every_nth_instruction(HOOK_EVERY), move |_, _| {
        let mut session = session(&counted);
        session.instructions += u64::from(HOOK_EVERY);
        if session.instructions > CASE_INSTRUCTIONS {
            return Err(mlua::Error::runtime("the test ran too long: is it in an endless loop?"));
        }
        Ok(VmState::Continue)
    })?;

    // An error a fixture raises is a userdata, and a test that catches one wants its text.
    globals.set("__error_text", lua.create_function(crate::plugin::error_text)?)?;
    lua.load(
        "local pcall_, text = pcall, __error_text\n\
         __error_text = nil\n\
         local function caught(ok, problem, ...)\n\
           if not ok then problem = text(problem) end\n\
           return ok, problem, ...\n\
         end\n\
         pcall = function(f, ...) return caught(pcall_(f, ...)) end",
    )
    .set_name("=zeno.test")
    .exec()?;

    let printed = Arc::clone(&shared);
    globals.set(
        "print",
        lua.create_function(move |_, values: Variadic<Value>| {
            let line = values
                .iter()
                .map(|value| value.to_string().unwrap_or_else(|_| value.type_name().to_string()))
                .collect::<Vec<_>>()
                .join("\t");
            session(&printed).output.push(line);
            Ok(())
        })?,
    )?;

    let library = library(&lua, &shared)?;
    let requires = Arc::clone(&shared);
    let loaded = lua.create_table()?;
    globals.set(
        "require",
        lua.create_function(move |lua, name: String| {
            if name == "zeno.test" {
                return Ok(Value::Table(library.clone()));
            }
            let already = loaded.get::<Value>(name.as_str())?;
            if !already.is_nil() {
                return Ok(already);
            }
            let (path, text) = {
                let session = session(&requires);
                let (path, text) = session.source.module(&name).map_err(mlua::Error::runtime)?;
                (path, text.to_string())
            };
            let module = lua
                .load(text)
                .set_name(format!("@{path}"))
                .set_mode(ChunkMode::Text)
                .call::<Value>(name.as_str())?;
            let module = if module.is_nil() { Value::Boolean(true) } else { module };
            loaded.raw_set(name.as_str(), &module)?;
            Ok(module)
        })?,
    )?;
    Ok((lua, shared))
}

#[allow(clippy::too_many_lines)]
fn library(lua: &Lua, shared: &Shared) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    register_types(lua, shared, &t)?;

    let this = Arc::clone(shared);
    t.set(
        "case",
        lua.create_function(move |lua, (name, body): (String, Function)| {
            let harness = {
                let mut session = session(&this);
                if session.harness.is_some() {
                    return Err(failed(lua, "t.case: a case cannot be declared inside another"));
                }
                session.instructions = 0;
                session.output.clear();
                Harness::new(&session.source)
            };
            let error = match harness {
                Ok(harness) => {
                    session(&this).harness = Some(harness);
                    let ran = body.call::<()>(());
                    session(&this).harness = None;
                    ran.err().map(|error| describe(&error))
                }
                Err(error) => Some(error),
            };
            let mut session = session(&this);
            let output = std::mem::take(&mut session.output);
            session.cases.push(CaseReport { name, error, output });
            Ok(())
        })?,
    )?;

    t.set(
        "eq",
        lua.create_function(|lua, (got, want, what): (Value, Value, Option<String>)| {
            let as_json = |value: &Value| {
                lua_to_json(value)
                    .map_err(|error| failed(lua, format!("t.eq: a value holds {error}")))
            };
            let (got, want) = (as_json(&got)?, as_json(&want)?);
            if got == want || empty_lists_as_tables(&got) == empty_lists_as_tables(&want) {
                return Ok(());
            }
            let what = what.map(|what| format!("{what}: ")).unwrap_or_default();
            Err(failed(lua, format!("{what}expected {want}, and got {got}")))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "pane",
        lua.create_function(move |lua, spec: Value| {
            let spec = fields(lua, "t.pane", &spec)?;
            let pane = with(lua, &this, |harness| harness.pane(&spec))?;
            json_to_lua(lua, &serde_json::to_value(pane).map_err(mlua::Error::external)?)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "group_log",
        lua.create_function(move |lua, (group, spec): (Value, Value)| {
            let group = group_reference(lua, "t.group_log", &group)?;
            let spec = fields(lua, "t.group_log", &spec)?;
            with(lua, &this, |harness| harness.group_log(&group, &spec))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "forwards",
        lua.create_function(move |lua, forwards: Value| {
            let rows = match &forwards {
                Value::Nil => None,
                Value::Table(_) => match lua_to_json(&forwards) {
                    Ok(Json::Array(rows)) => Some(rows),
                    Ok(Json::Object(empty)) if empty.is_empty() => Some(Vec::new()),
                    _ => return Err(failed(lua, "t.forwards: expected a list of forwards")),
                },
                _ => return Err(failed(lua, "t.forwards: expected a list of forwards")),
            };
            with(lua, &this, |harness| harness.forwards(rows.as_deref()))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "pane_text",
        lua.create_function(move |lua, (pane, spec): (Value, Value)| {
            let pane = reference(lua, "t.pane_text", &pane)?;
            let spec = fields(lua, "t.pane_text", &spec)?;
            with(lua, &this, |harness| harness.pane_text(&pane, &spec))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "latest_calls",
        lua.create_function(move |lua, ()| {
            let calls = with(lua, &this, |harness| Ok(harness.latest_calls()))?;
            json_to_lua(lua, &calls)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "pane_type",
        lua.create_function(move |lua, (pane, spec): (Value, Value)| {
            let pane = reference(lua, "t.pane_type", &pane)?;
            let spec = fields(lua, "t.pane_type", &spec)?;
            with(lua, &this, |harness| harness.pane_type(&pane, &spec))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "group_default",
        lua.create_function(move |lua, name: Option<String>| {
            let policy = with(lua, &this, |harness| Ok(harness.group_default(name.as_deref())))?;
            let mut value = serde_json::to_value(&policy).map_err(mlua::Error::external)?;
            value["delivery"] = policy.delivery.word().into();
            json_to_lua(lua, &value)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "group",
        lua.create_function(move |lua, spec: Value| {
            let spec = fields(lua, "t.group", &spec)?;
            let group = with(lua, &this, |harness| harness.group(&spec))?;
            json_to_lua(lua, &serde_json::to_value(group).map_err(mlua::Error::external)?)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "close",
        lua.create_function(move |lua, pane: Value| {
            let pane = reference(lua, "t.close", &pane)?;
            with(lua, &this, |harness| harness.close(&pane))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "forget",
        lua.create_function(move |lua, pane: Value| {
            let pane = reference(lua, "t.forget", &pane)?;
            with(lua, &this, |harness| harness.forget(&pane))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "state",
        lua.create_function(move |lua, (pane, to, source): (Value, String, Option<String>)| {
            let pane = reference(lua, "t.state", &pane)?;
            with(lua, &this, |harness| harness.state(&pane, &to, source.as_deref()))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "facts",
        lua.create_function(move |lua, (pane, facts): (Value, Value)| {
            let pane = reference(lua, "t.facts", &pane)?;
            let facts = fields(lua, "t.facts", &facts)?;
            with(lua, &this, |harness| harness.facts(&pane, &facts))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "session",
        lua.create_function(
            move |lua, (pane, id, change): (Value, Option<String>, Option<String>)| {
                let pane = reference(lua, "t.session", &pane)?;
                with(lua, &this, |harness| harness.session(&pane, id.as_deref(), change.as_deref()))
            },
        )?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "turn",
        lua.create_function(move |lua, (pane, turn): (Value, Value)| {
            let pane = reference(lua, "t.turn", &pane)?;
            let turn = fields(lua, "t.turn", &turn)?;
            with(lua, &this, |harness| harness.turn(&pane, &turn))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "update_pane",
        lua.create_function(move |lua, (pane, patch): (Value, Value)| {
            let pane = reference(lua, "t.update_pane", &pane)?;
            let patch = fields(lua, "t.update_pane", &patch)?;
            with(lua, &this, |harness| harness.update_pane(&pane, &patch))
        })?,
    )?;
    t.set("null", Value::NULL)?;

    let this = Arc::clone(shared);
    t.set(
        "orphan",
        lua.create_function(move |lua, (pane, parent): (Value, Value)| {
            let pane = reference(lua, "t.orphan", &pane)?;
            let parent = optional_reference(lua, "t.orphan", &parent)?;
            with(lua, &this, |harness| harness.orphan(&pane, parent.as_deref()))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "post",
        lua.create_function(move |lua, message: Value| {
            let message = fields(lua, "t.post", &message)?;
            with(lua, &this, |harness| harness.post(&message))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "read",
        lua.create_function(move |lua, (by, group, through): (Value, Value, u64)| {
            let by = member(lua, "t.read", &by)?;
            let group = group_reference(lua, "t.read", &group)?;
            with(lua, &this, |harness| harness.read(&by, &group, through))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "holding",
        lua.create_function(move |lua, (who, group, holding): (Value, Value, Value)| {
            let who = member(lua, "t.holding", &who)?;
            let group = group_reference(lua, "t.holding", &group)?;
            let holding = match holding {
                Value::Nil | Value::Boolean(false) => None,
                given => Some(fields(lua, "t.holding", &given)?),
            };
            with(lua, &this, |harness| harness.holding(&who, &group, holding.as_ref()))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "busy",
        lua.create_function(move |lua, (participant, answer): (Value, String)| {
            let participant = member(lua, "t.busy", &participant)?;
            with(lua, &this, |harness| harness.busy(&participant, &answer))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "reach",
        lua.create_function(move |lua, in_reach: bool| {
            with(lua, &this, |harness| {
                harness.reach(in_reach);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "link",
        lua.create_function(move |lua, (machine, up): (String, bool)| {
            with(lua, &this, |harness| {
                harness.link(&machine, up);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "emit",
        lua.create_function(move |lua, (name, value): (String, Value)| {
            let value =
                lua_to_json(&value).map_err(|error| failed(lua, format!("t.emit: {error}")))?;
            with(lua, &this, |harness| harness.emit(&name, value))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "drop_observations",
        lua.create_function(move |lua, count: u64| {
            with(lua, &this, |harness| {
                harness.drop_observations(count);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set("handoff", lua.create_function(move |lua, ()| with(lua, &this, Harness::handoff))?)?;

    let this = Arc::clone(shared);
    t.set(
        "handoff_refused",
        lua.create_function(move |lua, ()| with(lua, &this, Harness::handoff_refused))?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "restart",
        lua.create_function(move |lua, downtime: Option<String>| {
            let downtime = downtime
                .as_deref()
                .map(duration::parse)
                .transpose()
                .map_err(|error| failed(lua, format!("t.restart: {error}")))?
                .unwrap_or_default();
            with(lua, &this, |harness| harness.restart(downtime))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "calls",
        lua.create_function(move |lua, ()| with(lua, &this, |harness| Ok(harness.calls())))?,
    )?;

    let this = Arc::clone(shared);
    t.set("reload", lua.create_function(move |lua, ()| with(lua, &this, Harness::reload))?)?;

    let this = Arc::clone(shared);
    t.set(
        "answer_post",
        lua.create_function(move |lua, (operation, with_what): (String, Table)| {
            let answer: Option<String> = with_what.get("answer")?;
            let reply: Option<String> = with_what.get("reply")?;
            if answer.is_some() == reply.is_some() {
                return Err(failed(lua, "t.answer_post: give `answer` or `reply`, one of them"));
            }
            with(lua, &this, |harness| {
                harness
                    .answer_post(&operation, answer, reply)
                    .map_err(|why| format!("t.answer_post: {why}"))
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "refuse",
        lua.create_function(move |lua, reason: Option<String>| {
            let reason = match reason.as_deref() {
                None => None,
                Some(word) => Some(zeno_verbs::Reason::parse(word).ok_or_else(|| {
                    failed(lua, format!("t.refuse: `{word}` is not a reason a call is refused for"))
                })?),
            };
            with(lua, &this, |harness| {
                harness.refuse(reason);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "spawn_fixture",
        lua.create_function(move |lua, events: GivenTable| {
            let events = events
                .items::<GivenTable>()
                .map(|row| {
                    let row = row?;
                    let at = row.get::<Option<String>>("at")?.unwrap_or_else(|| "0s".into());
                    let delay = duration::parse(&at)
                        .map_err(|error| failed(lua, format!("t.spawn_fixture: {error}")))?;
                    let stdout = row.get::<Option<mlua::LuaString>>("stdout")?;
                    let stderr = row.get::<Option<mlua::LuaString>>("stderr")?;
                    let exit = row.get::<Option<i32>>("exit_code")?;
                    let event = match (stdout, stderr, exit) {
                        (Some(bytes), None, None) => SpawnFixtureEvent::Output(
                            OutputStream::Stdout,
                            bytes.as_bytes().to_vec(),
                        ),
                        (None, Some(bytes), None) => SpawnFixtureEvent::Output(
                            OutputStream::Stderr,
                            bytes.as_bytes().to_vec(),
                        ),
                        (None, None, Some(exit_code)) => SpawnFixtureEvent::Exit(SpawnExit {
                            exit_code: Some(exit_code),
                            ..SpawnExit::default()
                        }),
                        _ => {
                            return Err(failed(
                                lua,
                                "t.spawn_fixture: give stdout, stderr or exit_code",
                            ));
                        }
                    };
                    Ok((delay, event))
                })
                .collect::<mlua::Result<_>>()?;
            with(lua, &this, |harness| {
                harness.expect_spawn(events);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "pid_fixture",
        lua.create_function(
            move |lua, (pid, start_time_ns, exit_after): (i32, u64, Option<String>)| {
                let exit_after = exit_after
                    .as_deref()
                    .map(duration::parse)
                    .transpose()
                    .map_err(|error| failed(lua, format!("t.pid_fixture: {error}")))?;
                with(lua, &this, |harness| {
                    harness.fixture_pid(pid, start_time_ns, exit_after);
                    Ok(())
                })
            },
        )?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "file_fixture",
        lua.create_function(move |lua, (file, content): (Value, Option<mlua::LuaString>)| {
            let file = file_given(lua, "t.file_fixture", file)?;
            let content = content.as_ref().map(mlua::LuaString::as_bytes);
            with(lua, &this, |harness| {
                harness
                    .fixture_file(&file, content.as_deref())
                    .map_err(|reason| format!("t.file_fixture: {reason}"))
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "exec_fixture",
        lua.create_function(move |lua, result: GivenTable| {
            let at = result.get::<Option<String>>("at")?.unwrap_or_else(|| "0s".into());
            let delay = duration::parse(&at)
                .map_err(|error| failed(lua, format!("t.exec_fixture: {error}")))?;
            let stdout = result.get::<Option<mlua::LuaString>>("stdout")?;
            let stderr = result.get::<Option<mlua::LuaString>>("stderr")?;
            let signal = result.get::<Option<i32>>("signal")?;
            let timed_out = result.get::<Option<bool>>("timed_out")?.unwrap_or_default();
            let exit_code = result
                .get::<Option<i32>>("exit_code")?
                .or_else(|| (signal.is_none() && !timed_out).then_some(0));
            let result = ExecResult {
                exit_code,
                signal,
                timed_out,
                stdout: stdout.map_or_else(Vec::new, |bytes| bytes.as_bytes().to_vec()),
                stderr: stderr.map_or_else(Vec::new, |bytes| bytes.as_bytes().to_vec()),
                duration_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                ..ExecResult::default()
            };
            with(lua, &this, |harness| {
                harness.expect_exec(delay, result);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "exec_requests",
        lua.create_function(move |lua, ()| {
            let requests = with(lua, &this, |harness| Ok(harness.exec_requests()))?;
            let requests = requests
                .into_iter()
                .map(|(_, request)| {
                    serde_json::json!({
                        "argv": request.argv, "env": request.env,
                        "cwd": request.directory.map_or(serde_json::json!(request.cwd), |file| serde_json::json!(file)),
                        "timeout_ms": request.timeout.as_millis(),
                    })
                })
                .collect();
            json_to_lua(lua, &Json::Array(requests))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "advance",
        lua.create_function(move |lua, length: Value| {
            let length = match &length {
                Value::String(text) => duration::parse(&text.to_string_lossy())
                    .map_err(|error| failed(lua, format!("t.advance: {error}")))?,
                _ => {
                    return Err(failed(
                        lua,
                        "t.advance: a duration is a string with a unit, as in \"30s\"",
                    ));
                }
            };
            with(lua, &this, |harness| {
                harness.advance(length);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "config",
        lua.create_function(move |lua, settings: Value| {
            let settings = fields(lua, "t.config", &settings)?;
            with(lua, &this, |harness| harness.config(settings))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "pane_config",
        lua.create_function(move |lua, (pane, settings): (Value, Value)| {
            let pane = reference(lua, "t.pane_config", &pane)?;
            let settings = fields(lua, "t.pane_config", &settings)?;
            with(lua, &this, |harness| harness.pane_config(&pane, settings))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "overlays",
        lua.create_function(move |lua, ()| {
            let overlays = with(lua, &this, |harness| Ok(harness.overlays()))?;
            json_to_lua_with_null(lua, &Json::Array(overlays), &Value::NULL)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "overlay_action",
        lua.create_function(move |lua, (key, button): (String, String)| {
            with(lua, &this, |harness| harness.overlay_action(&key, &button))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "overlay_feedback",
        lua.create_function(move |lua, (key, feedback): (String, Value)| {
            let feedback = fields(lua, "t.overlay_feedback", &feedback)?;
            with(lua, &this, |harness| harness.overlay_feedback(&key, &feedback))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "overlay_applied",
        lua.create_function(move |lua, (key, opts): (String, Value)| {
            let opts = fields(lua, "t.overlay_applied", &opts)?;
            with(lua, &this, |harness| harness.overlay_applied(&key, &opts))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "workspace",
        lua.create_function(move |lua, spec: Value| {
            let spec = fields(lua, "t.workspace", &spec)?;
            with(lua, &this, |harness| harness.workspace(&spec))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "window_closed",
        lua.create_function(move |lua, window: String| {
            with(lua, &this, |harness| {
                harness.window_closed(&window);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "tab_reordered",
        lua.create_function(move |lua, (window, tabs): (String, GivenTable)| {
            let tabs: Vec<String> = tabs.items::<String>().collect::<mlua::Result<_>>()?;
            with(lua, &this, |harness| {
                harness.tab_reordered(&window, tabs);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "canvas_steps",
        lua.create_function(move |lua, ()| {
            let steps = with(lua, &this, |harness| Ok(harness.canvas_steps()))?;
            list(lua, steps)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "opened_urls",
        lua.create_function(move |lua, ()| {
            let opened = with(lua, &this, |harness| Ok(harness.opened_urls()))?;
            lua.create_sequence_from(opened)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "canvas_events",
        lua.create_function(move |lua, ()| {
            let events = with(lua, &this, |harness| Ok(harness.canvas_events()))?;
            json_to_lua_with_null(lua, &Json::Array(events), &Value::NULL)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "expect_intent",
        lua.create_function(move |lua, want: Value| {
            let want = fields(lua, "t.expect_intent", &want)?;
            let got = with(lua, &this, |harness| harness.expect_intent(&want))?;
            map_to_lua(lua, &got)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "expect_no_intent",
        lua.create_function(move |lua, ()| with(lua, &this, Harness::expect_no_intent))?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "intents",
        lua.create_function(move |lua, ()| {
            let intents = with(lua, &this, |harness| Ok(harness.intents()))?;
            list(lua, intents.into_iter().map(Json::Object))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "expect_cancel",
        lua.create_function(move |lua, operation: String| {
            with(lua, &this, |harness| harness.expect_cancel(&operation))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "cancels",
        lua.create_function(move |lua, ()| with(lua, &this, |harness| Ok(harness.cancels())))?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "finish",
        lua.create_function(move |lua, (which, outcome, why): (Value, String, Value)| {
            let which = match which {
                Value::String(operation) => Finishing::Operation(operation.to_str()?.to_string()),
                Value::Integer(id) => match u64::try_from(id) {
                    Ok(id) => Finishing::Submission(id),
                    Err(_) => return Err(failed(lua, "t.finish: no such submission")),
                },
                // The intent a call returned, which a test can only have been handed.
                Value::Table(intent) => match intent.get::<Option<u64>>("submission")? {
                    Some(id) => Finishing::Submission(id),
                    None => return Err(failed(lua, "t.finish: the intent has no submission")),
                },
                _ => {
                    return Err(failed(
                        lua,
                        "t.finish: name the try by its operation, or by its submission",
                    ));
                }
            };
            let why = match &why {
                Value::String(reason) => JsonMap::from_iter([(
                    "reason".to_string(),
                    Json::from(reason.to_str()?.to_string()),
                )]),
                other => {
                    let given = fields_as_given(lua, "t.finish", other)?;
                    // A method may return what reads like a pane.
                    let read = |(key, value): (String, Json)| match key.as_str() {
                        "result" => (key, value),
                        _ => (key, pane_to_id(value)),
                    };
                    given.into_iter().map(read).collect()
                }
            };
            if let Some(unknown) = why.keys().find(|key| {
                ![
                    "reason", "guard", "step", "pane", "callsign", "revision", "window", "tab",
                    "helpers", "id", "listen", "url", "message", "result",
                ]
                .contains(&key.as_str())
            }) {
                return Err(failed(
                    lua,
                    format!(
                        "t.finish: `{unknown}` is not a field. The fields are reason, guard, \
                         step, pane, callsign, revision, window, tab, helpers, id, listen, \
                         url, message and result"
                    ),
                ));
            }
            let word = |key: &str| why.get(key).and_then(Json::as_str);
            let text_field = |key: &str| -> mlua::Result<Option<&str>> {
                match why.get(key) {
                    None => Ok(None),
                    Some(Json::String(text)) => Ok(Some(text.as_str())),
                    Some(_) => Err(failed(lua, format!("t.finish: `{key}` must be a string"))),
                }
            };
            let pane = text_field("pane")?;
            let callsign = text_field("callsign")?;
            let window = text_field("window")?;
            let tab = text_field("tab")?;
            let (id, listen, url) = (text_field("id")?, text_field("listen")?, text_field("url")?);
            let message = text_field("message")?;
            let helpers = match why.get("helpers") {
                None => None,
                Some(Json::Array(ids)) => {
                    let id = |id: &Json| id.as_str().map(str::to_string);
                    let ids = ids.iter().map(id).collect::<Option<Vec<_>>>();
                    Some(ids.ok_or_else(|| {
                        failed(lua, "t.finish: `helpers` must be a list of pane ids")
                    })?)
                }
                Some(Json::Object(map)) if map.is_empty() => Some(Vec::new()),
                Some(_) => {
                    return Err(failed(lua, "t.finish: `helpers` must be a list of pane ids"));
                }
            };
            let returned = match (why.get("result"), why.get("revision")) {
                (result, Some(Json::String(revision))) => {
                    Some((result.cloned().unwrap_or_default(), revision.as_str()))
                }
                (Some(_), _) => {
                    return Err(failed(
                        lua,
                        "t.finish: a `result` takes a `revision` too, text such as \"a.4\"",
                    ));
                }
                (None, _) => None,
            };
            let revision = match why.get("revision") {
                None | Some(Json::String(_)) => None,
                Some(Json::Number(number)) => match number.as_u64() {
                    Some(revision) => Some(revision),
                    None => {
                        return Err(failed(
                            lua,
                            "t.finish: `revision` must be a non-negative integer",
                        ));
                    }
                },
                Some(_) => {
                    return Err(failed(lua, "t.finish: `revision` must be a non-negative integer"));
                }
            };
            let ending = ending(
                &outcome,
                &EndingFields {
                    reason: word("reason"),
                    guard: word("guard"),
                    step: word("step"),
                    pane,
                    callsign,
                    revision,
                    window,
                    tab,
                    id,
                    listen,
                    url,
                    message,
                    helpers,
                    returned,
                },
            )
            .map_err(|error| failed(lua, error))?;
            with(lua, &this, |harness| harness.finish(&which, ending))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "posted",
        lua.create_function(move |lua, ()| {
            let posted = with(lua, &this, |harness| Ok(harness.posted()))?;
            list(lua, posted.into_iter().map(Json::Object))
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "records",
        lua.create_function(move |lua, ()| {
            let records = with(lua, &this, |harness| Ok(harness.records()))?;
            list(lua, records)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "decorations",
        lua.create_function(move |lua, pane: Value| {
            let pane = reference(lua, "t.decorations", &pane)?;
            let decorations = with(lua, &this, |harness| harness.decorations(&pane))?;
            list(lua, decorations)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "emitted",
        lua.create_function(move |lua, ()| {
            let emitted = with(lua, &this, |harness| Ok(harness.emitted()))?;
            list(lua, emitted)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "logged",
        lua.create_function(move |lua, ()| {
            let logged = with(lua, &this, |harness| Ok(harness.logged()))?;
            list(
                lua,
                logged.into_iter().map(|record| {
                    serde_json::json!({
                        "level": record.level.as_str(),
                        "event": record.event,
                        "fields": record.fields,
                    })
                }),
            )
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "run_action",
        lua.create_function(move |lua, (name, args, opts): (String, Value, Value)| {
            let args = fields(lua, "t.run_action", &args)?;
            let opts = fields(lua, "t.run_action", &opts)?;
            let pane = opts.get("pane").and_then(Json::as_str);
            let selection = opts.get("selection").and_then(Json::as_str);
            let interactive = opts.get("interactive").and_then(Json::as_bool) == Some(true);
            let ran = with(lua, &this, |harness| {
                if interactive {
                    harness.start_action(&name, args, pane, selection)
                } else {
                    harness.run_action(&name, args, pane, selection)
                }
            })?;
            ran_table(lua, &ran)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "link_preview",
        lua.create_function(move |lua, (rule, given): (String, GivenTable)| {
            let text = given.get::<mlua::LuaString>("match")?.as_bytes().to_vec();
            let captures = match given.get::<Option<GivenTable>>("captures")? {
                // A group that did not match is a hole, which a sequence would end at.
                Some(captures) => {
                    let last = captures
                        .pairs::<usize, Value>()
                        .map(|pair| Ok(pair?.0))
                        .collect::<mlua::Result<Vec<_>>>()?
                        .into_iter()
                        .max()
                        .unwrap_or(0);
                    (1..=last)
                        .map(|index| {
                            let capture = captures.get::<Option<mlua::LuaString>>(index)?;
                            Ok(capture.map(|capture| capture.as_bytes().to_vec()))
                        })
                        .collect::<mlua::Result<Vec<_>>>()?
                }
                None => Vec::new(),
            };
            let pane = given.get::<Option<String>>("pane")?;
            let ran = with(lua, &this, |harness| {
                harness.link_preview(&rule, text, captures, pane.as_deref())
            })?;
            ran_table(lua, &ran)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "resumed",
        lua.create_function(move |lua, ()| {
            let resumed = with(lua, &this, |harness| Ok(harness.resumed()))?;
            resumed.map(|ran| ran_table(lua, &ran)).transpose()
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "answer_prompt",
        lua.create_function(move |lua, (answer, asked): (Value, Value)| {
            let id = prompt_id(lua, "t.answer_prompt", &asked)?;
            let answer = match &answer {
                Value::Boolean(true) => Answer::Yes,
                Value::String(text) => Answer::Text(text.to_string_lossy()),
                Value::Table(ids) => Answer::Picked(
                    GivenTable::of(ids).items::<String>().collect::<mlua::Result<_>>()?,
                ),
                _ => {
                    return Err(failed(
                        lua,
                        "t.answer_prompt: expected the option picked or the text typed, a list \
                         of ids for a `ui.pick` that takes several, or true for a `ui.confirm`; \
                         `t.dismiss_prompt` dismisses one",
                    ));
                }
            };
            let ran = with(lua, &this, |harness| harness.answer_prompt(id, answer))?;
            ran_table(lua, &ran)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "dismiss_prompt",
        lua.create_function(move |lua, asked: Value| {
            let id = prompt_id(lua, "t.dismiss_prompt", &asked)?;
            let ran = with(lua, &this, |harness| harness.answer_prompt(id, Answer::Dismissed))?;
            ran_table(lua, &ran)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "run_command",
        lua.create_function(move |lua, (argv, opts): (Value, Value)| {
            let argv: Vec<String> = match &argv {
                Value::String(line) => {
                    line.to_string_lossy().split_whitespace().map(str::to_string).collect()
                }
                Value::Table(words) => GivenTable::of(words).items::<String>().collect::<mlua::Result<_>>()?,
                other => {
                    return Err(failed(
                        lua,
                        format!("t.run_command: expected the words of a command line, and was given a {}", other.type_name()),
                    ));
                }
            };
            let opts = fields(lua, "t.run_command", &opts)?;
            let pane = opts.get("pane").and_then(Json::as_str).map(str::to_string);
            let cwd = opts.get("cwd").and_then(Json::as_str).map(str::to_string);
            let ran = with(lua, &this, |harness| harness.run_command(&argv, pane.as_deref(), cwd))?;
            ran_table(lua, &ran)
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "fail_saves",
        lua.create_function(move |lua, failing: bool| {
            with(lua, &this, |harness| {
                harness.fail_saves(failing);
                Ok(())
            })
        })?,
    )?;

    let this = Arc::clone(shared);
    t.set(
        "now_ms",
        lua.create_function(move |lua, ()| with(lua, &this, |harness| Ok(harness.now())))?,
    )?;

    Ok(t)
}
