use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use mlua::{Function, Lua, Table, Value};
use zeno_rows::{MemoryList, line_text};

use crate::crew::Lane;
use crate::given::GivenTable;
use crate::host::{
    DEFAULT_SPAWN_BATCH_BYTES, DEFAULT_SPAWN_COALESCE, DEFAULT_SPAWN_LINE_BYTES, JsonMap,
    MAX_SPAWN_BATCH_BYTES, MAX_SPAWN_COALESCE, MAX_SPAWN_LINE_BYTES, OutputStream, PidExit,
    PidWatch, ProcessEvent, ProcessId, Spawn, SpawnBatch, SpawnExit, SpawnStreams,
};
use crate::instance::Task;
use crate::pane_source::lines_list;
use crate::plugin::{Shared, Suspending, caller, located};
use crate::plugin_io::{argv_of, byte_limit, env_of, failure_table, file_table, io_error, text_of};

const SPAWN: &str = "zeno.spawn";
const WATCH_PID: &str = "zeno.proc.watch_pid";

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum ProcessCallbackKind {
    Lines,
    SpawnExit,
    PidExit,
}

impl ProcessCallbackKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Lines => "zeno.spawn on_lines",
            Self::SpawnExit => "zeno.spawn on_exit",
            Self::PidExit => "zeno.proc.watch_pid on_exit",
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProcessCallback {
    pub(crate) function: Function,
    pub(crate) at: String,
    pub(crate) kind: ProcessCallbackKind,
    pub(crate) pane: Option<String>,
}

pub(crate) struct SpawnHandlers {
    pub(crate) pane: Option<String>,
    pub(crate) lines: Option<ProcessCallback>,
    /// The list of the pane's that the lines go to, in place of a callback.
    pub(crate) into: Option<Arc<MemoryList>>,
    pub(crate) exit: Option<ProcessCallback>,
    pub(crate) start_handle: Option<Table>,
}

pub(crate) fn register_spawn(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let shared = Arc::clone(shared);
    raw.set(
        "spawn",
        located(lua, move |lua, (argv, opts): (Value, Option<GivenTable>)| {
            shared.check_may_start(SPAWN)?;
            let argv = argv_of(SPAWN, argv)?;
            let SpawnOptions { mut request, lines, exit, into } = spawn_of(argv, opts)?;
            let waits = request.await_start;
            if waits
                && let Some(reason) = Suspending::refuses_await(
                    shared.state().suspending.as_ref(),
                    lua,
                    if shared.pane().is_some() {
                        "`await` works in a load, a task or a method; anywhere else, use `on_exit` to hear of a launch failure"
                    } else {
                        "`await` works in an action's or a command's handler; anywhere else, use `on_exit` to hear of a launch failure"
                    },
                )
            {
                return Err(io_error(SPAWN, reason));
            }
            if let Some(directory) = shared.taken_if_here(&mut request.directory) {
                request.cwd = Some(directory.path);
            }
            let world = shared.world();
            let pane = shared
                .state()
                .process_pane
                .as_deref()
                .and_then(|name| world.pane(name))
                .filter(|pane| pane.owned);
            let cwd = pane
                .map(|pane| pane.record.directory.as_str())
                .filter(|path| !path.is_empty())
                .unwrap_or(&world.machine.home);
            let runs_here = request.directory.is_none();
            if runs_here && request.cwd.is_none() && !cwd.is_empty() {
                request.cwd = Some(cwd.to_owned());
            }
            let pane = pane.map(|pane| pane.record.pane.clone());
            if let Some(pane) = pane.as_ref().filter(|_| runs_here) {
                request.env.entry("ZENO_PANE".into()).or_insert_with(|| pane.clone());
            }

            let id = ProcessId::next(shared.state_id());
            let owner = Arc::clone(&shared);
            let handle = handle(lua, move || owner.stop_spawn(id, "stopped"))?;
            let at = caller(lua);
            let callback = |function: Function, kind| ProcessCallback {
                function,
                kind,
                at: at.clone(),
                pane: pane.clone(),
            };
            let lines = lines.map(|function| callback(function, ProcessCallbackKind::Lines));
            let exit = exit.map(|function| callback(function, ProcessCallbackKind::SpawnExit));

            // Before the process starts: it can end before the call that starts it returns.
            let start_handle = waits.then(|| handle.clone());
            let handlers = SpawnHandlers { pane, lines, into, exit, start_handle };
            if waits && shared.pane().is_some() {
                if let Some(suspending) = &mut shared.state().suspending {
                    suspending.spawn = Some(id);
                }
                shared.send(move |shared| start_awaited(shared, id, handlers, request))?;
                return Ok((Some(handle), None, true));
            }
            shared.state().spawns.insert(id, handlers);
            if let Err(failure) = shared.env.host().spawn(shared.identity(), id, request) {
                shared.state().spawns.remove(&id);
                return Ok((None, Some(failure_table(lua, &failure)?), false));
            }
            if let Some(pane) = shared.pane() {
                pane.started_program();
            }
            {
                let mut state = shared.state();
                state.spawn_total = state.spawn_total.saturating_add(1);
                if let Some(suspending) = state.suspending.as_mut().filter(|_| waits) {
                    suspending.spawn = Some(id);
                }
            }
            shared.log_spawn("plugin.spawn.started", id, BTreeMap::new());
            Ok((Some(handle), None, waits))
        })?,
    )
}

/// Starts the program whose start a job of a pane waits for.
fn start_awaited(shared: &Arc<Shared>, id: ProcessId, handlers: SpawnHandlers, request: Spawn) {
    shared.state().spawns.insert(id, handlers);
    match shared.env.host().spawn(shared.identity(), id, request) {
        Ok(()) => {
            let mut state = shared.state();
            state.spawn_total = state.spawn_total.saturating_add(1);
            drop(state);
            shared.log_spawn("plugin.spawn.started", id, BTreeMap::new());
        }
        Err(failure) => {
            let failed = ProcessEvent::SpawnStarted(id, Err(failure));
            shared.env.post(shared.state_id(), Lane::Call, Task::Process(failed));
        }
    }
}

fn handle(lua: &Lua, stop: impl Fn() + Send + 'static) -> mlua::Result<Table> {
    let handle = lua.create_table_with_capacity(0, 1)?;
    handle.raw_set(
        "stop",
        located(lua, move |_, ()| {
            stop();
            Ok(())
        })?,
    )?;
    Ok(handle)
}

pub(crate) fn register_proc(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let proc = lua.create_table_with_capacity(0, 1)?;
    let shared = Arc::clone(shared);
    proc.raw_set(
        "watch_pid",
        located(lua, move |lua, (pid, opts): (Value, GivenTable)| {
            shared.check_may_start("zeno.proc.watch_pid")?;
            let (watch, function) = pid_watch(&pid, &opts)?;
            let id = ProcessId::next(shared.state_id());
            let owner = Arc::clone(&shared);
            let handle = handle(lua, move || owner.stop_watching_pid(id))?;
            let info = lua.create_table_with_capacity(0, 2)?;
            info.raw_set("pid", watch.pid)?;
            let callback = ProcessCallback {
                function,
                at: caller(lua),
                kind: ProcessCallbackKind::PidExit,
                pane: shared.state().process_pane.clone(),
            };
            // Before the watch begins: the process may be gone already.
            shared.state().pid_watches.insert(id, callback);
            let observed = match shared.env.host().watch_pid(id, watch) {
                Ok(observed) => observed,
                Err(failure) => {
                    shared.state().pid_watches.remove(&id);
                    return Ok((None, failure_table(lua, &failure)?));
                }
            };
            if let Err(error) = info.raw_set("start_time_ns", observed.start_time_ns) {
                shared.stop_watching_pid(id);
                return Err(error);
            }
            Ok((Some(handle), info))
        })?,
    )?;
    #[cfg(test)]
    lua.set_named_registry_value("reference.proc", proc.clone())?;
    raw.set("proc", proc)
}

fn pid_watch(pid: &Value, opts: &GivenTable) -> mlua::Result<(PidWatch, Function)> {
    let pid = match pid {
        Value::Integer(pid) => i32::try_from(*pid).ok().filter(|pid| *pid > 0),
        _ => None,
    }
    .ok_or_else(|| io_error(WATCH_PID, "pid must be a positive process ID"))?;
    let mut expected_start_time_ns = None;
    let mut callback = None;
    for pair in opts.pairs::<Value, Value>() {
        let (key, value) = pair?;
        let Value::String(key) = key else {
            return Err(io_error(WATCH_PID, "options keys must be strings"));
        };
        let key = key.to_str()?;
        match (&*key, value) {
            ("expected_start_time_ns", Value::Integer(value)) if value >= 0 => {
                expected_start_time_ns = Some(value.cast_unsigned());
            }
            ("expected_start_time_ns", _) => {
                return Err(io_error(
                    WATCH_PID,
                    "expected_start_time_ns must be a non-negative integer",
                ));
            }
            ("on_exit", Value::Function(function)) => callback = Some(function),
            ("on_exit", _) => return Err(io_error(WATCH_PID, "on_exit must be a function")),
            _ => return Err(io_error(WATCH_PID, format!("unknown option {key}"))),
        }
    }
    let callback = callback.ok_or_else(|| io_error(WATCH_PID, "on_exit is required"))?;
    Ok((PidWatch { pid, expected_start_time_ns }, callback))
}

pub(crate) fn pid_exit_table(lua: &Lua, exit: PidExit) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 3)?;
    table.raw_set("pid", exit.pid)?;
    table.raw_set("already_gone", exit.already_gone)?;
    table.raw_set("reason", exit.reason)?;
    Ok(table)
}

struct SpawnOptions {
    request: Spawn,
    lines: Option<Function>,
    exit: Option<Function>,
    into: Option<Arc<MemoryList>>,
}

/// How long the lines for a list are collected: a person sees nothing of it, and a program that
/// prints line after line has the pane drawn at most so often.
const INTO_LIST_COALESCE: Duration = Duration::from_millis(50);

fn spawn_of(argv: Vec<String>, opts: Option<GivenTable>) -> mlua::Result<SpawnOptions> {
    let mut request = Spawn {
        argv,
        cwd: None,
        directory: None,
        env: BTreeMap::new(),
        await_start: false,
        streams: SpawnStreams::default(),
        pattern: None,
        coalesce: DEFAULT_SPAWN_COALESCE,
        max_batch_bytes: DEFAULT_SPAWN_BATCH_BYTES,
        max_line_bytes: DEFAULT_SPAWN_LINE_BYTES,
        keeps_all: false,
    };
    let mut lines = None;
    let mut exit = None;
    let into = match opts.as_ref().map(|opts| opts.get::<Value>("into")).transpose()? {
        None | Some(Value::Nil) => None,
        Some(list) => Some(lines_list(&list).map_err(|why| io_error(SPAWN, why))?),
    };
    if into.is_some() {
        request.keeps_all = true;
        request.coalesce = INTO_LIST_COALESCE;
        request.max_batch_bytes = MAX_SPAWN_BATCH_BYTES;
    }
    if let Some(opts) = opts {
        for pair in opts.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let Value::String(key) = key else {
                return Err(io_error(SPAWN, "options keys must be strings"));
            };
            let key = key.to_str()?;
            match (&*key, value) {
                ("cwd", Value::String(value)) if !value.as_bytes().is_empty() => {
                    request.cwd = Some(text_of(SPAWN, &value, "cwd")?);
                }
                ("cwd", Value::Table(value)) => {
                    request.directory = Some(file_table(SPAWN, value)?);
                }
                ("cwd", _) => {
                    return Err(io_error(SPAWN, "cwd must be a non-empty string or a file"));
                }
                ("env", Value::Table(value)) => request.env = env_of(SPAWN, &value)?,
                ("env", _) => return Err(io_error(SPAWN, "env must be a table of strings")),
                ("await", Value::Boolean(value)) => request.await_start = value,
                ("await", _) => return Err(io_error(SPAWN, "await must be a boolean")),
                ("streams", value) => request.streams = streams(&value)?,
                ("match", Value::String(value)) => {
                    request.pattern = Some(text_of(SPAWN, &value, "match")?);
                }
                ("match", _) => return Err(io_error(SPAWN, "match must be a string")),
                ("coalesce_ms", value) => request.coalesce = coalesce(&value)?,
                ("max_batch_bytes", value) => {
                    request.max_batch_bytes =
                        output_limit("max_batch_bytes", &value, MAX_SPAWN_BATCH_BYTES)?;
                }
                ("max_line_bytes", value) => {
                    request.max_line_bytes =
                        output_limit("max_line_bytes", &value, MAX_SPAWN_LINE_BYTES)?;
                }
                ("into", _) => {}
                ("on_lines", _) if into.is_some() => {
                    return Err(io_error(SPAWN, "lines go `into` a list or to on_lines, not both"));
                }
                ("on_lines", Value::Function(function)) => lines = Some(function),
                ("on_exit", Value::Function(function)) => exit = Some(function),
                ("on_lines" | "on_exit", _) => {
                    return Err(io_error(SPAWN, format!("{key} must be a function")));
                }
                _ => return Err(io_error(SPAWN, format!("unknown option {key}"))),
            }
        }
    }
    Ok(SpawnOptions { request, lines, exit, into })
}

fn streams(value: &Value) -> mlua::Result<SpawnStreams> {
    let invalid = || io_error(SPAWN, "streams must be stdout, stderr or both");
    let Value::String(value) = value else { return Err(invalid()) };
    match value.as_bytes().as_ref() {
        b"stdout" => Ok(SpawnStreams::Stdout),
        b"stderr" => Ok(SpawnStreams::Stderr),
        b"both" => Ok(SpawnStreams::Both),
        _ => Err(invalid()),
    }
}

fn coalesce(value: &Value) -> mlua::Result<Duration> {
    let duration = match value {
        Value::Integer(value) => u64::try_from(*value).ok().map(Duration::from_millis),
        _ => None,
    };
    duration.filter(|duration| *duration <= MAX_SPAWN_COALESCE).ok_or_else(|| {
        io_error(
            SPAWN,
            format!("coalesce_ms must be an integer from 0 to {}", MAX_SPAWN_COALESCE.as_millis()),
        )
    })
}

fn output_limit(key: &str, value: &Value, max_bytes: usize) -> mlua::Result<usize> {
    byte_limit(value, max_bytes)
        .filter(|value| *value > 0)
        .ok_or_else(|| io_error(SPAWN, format!("{key} must be an integer from 1 to {max_bytes}")))
}

/// The items that a list gets for a program's lines, as `zeno.fs.open_lines` has a file's.
pub(crate) fn line_items(batch: &SpawnBatch) -> Vec<JsonMap> {
    let item =
        |line: &Vec<u8>| JsonMap::from_iter([("text".to_string(), line_text(line, false).into())]);
    batch.lines.iter().map(item).collect()
}

pub(crate) fn batch_table(lua: &Lua, batch: &SpawnBatch) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 4)?;
    let lines = lua.create_table_with_capacity(batch.lines.len(), 0)?;
    for (index, line) in batch.lines.iter().enumerate() {
        lines.raw_set(index + 1, lua.create_string(line)?)?;
    }
    table.raw_set("lines", lines)?;
    table.raw_set("dropped", batch.dropped)?;
    table.raw_set("truncated", batch.truncated)?;
    table.raw_set(
        "stream",
        match batch.stream {
            Some(OutputStream::Stdout) => "stdout",
            Some(OutputStream::Stderr) => "stderr",
            None => "mixed",
        },
    )?;
    Ok(table)
}

pub(crate) fn exit_table(lua: &Lua, exit: &SpawnExit) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 4)?;
    table.raw_set("exit_code", exit.exit_code)?;
    table.raw_set("signal", exit.signal)?;
    table.raw_set("reason", exit.reason)?;
    table.raw_set("error", exit.error.as_deref())?;
    Ok(table)
}
