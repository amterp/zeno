use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mlua::{Function, Lua, Table, Value};

use crate::host::{
    DEFAULT_SPAWN_BATCH_BYTES, DEFAULT_SPAWN_COALESCE, DEFAULT_SPAWN_LINE_BYTES,
    MAX_SPAWN_BATCH_BYTES, MAX_SPAWN_COALESCE, MAX_SPAWN_LINE_BYTES, OutputStream, Spawn,
    SpawnBatch, SpawnExit, SpawnStreams,
};
use crate::plugin::{Shared, caller, located};
use crate::plugin_io::{argv_of, byte_limit, env_of, failure_table, io_error, text_of};

static LAST_PROCESS: AtomicU64 = AtomicU64::new(0);
const SPAWN: &str = "muster.spawn";

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum ProcessCallbackKind {
    Lines,
    SpawnExit,
}

impl ProcessCallbackKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Lines => "muster.spawn on_lines",
            Self::SpawnExit => "muster.spawn on_exit",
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
    pub(crate) exit: Option<ProcessCallback>,
}

pub(crate) fn register_spawn(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let shared = Arc::clone(shared);
    raw.set(
        "spawn",
        located(lua, move |lua, (argv, opts): (Value, Option<Table>)| {
            let argv = argv_of(SPAWN, argv)?;
            let (mut request, lines, exit) = spawn_of(argv, opts)?;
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
            if request.cwd.is_none() && !cwd.is_empty() {
                request.cwd = Some(cwd.to_owned());
            }
            let pane = pane.map(|pane| pane.record.pane.clone());
            if let Some(pane) = &pane {
                request.env.entry("MUSTER_PANE".into()).or_insert_with(|| pane.clone());
            }

            let id = LAST_PROCESS.fetch_add(1, Ordering::Relaxed) + 1;
            let handle = lua.create_table_with_capacity(0, 1)?;
            let owner = Arc::clone(&shared);
            handle.raw_set(
                "stop",
                lua.create_function(move |_, ()| {
                    owner.stop_spawn(id, "stopped");
                    Ok(())
                })?,
            )?;
            let at = caller(lua);
            let callback = |function: Function, kind| ProcessCallback {
                function,
                kind,
                at: at.clone(),
                pane: pane.clone(),
            };
            let lines = lines.map(|function| callback(function, ProcessCallbackKind::Lines));
            let exit = exit.map(|function| callback(function, ProcessCallbackKind::SpawnExit));

            if let Err(failure) = shared.env.host().spawn(shared.identity(), id, request) {
                return Ok((None, Some(failure_table(lua, &failure)?)));
            }
            shared.state().spawns.insert(id, SpawnHandlers { pane, lines, exit });
            Ok((Some(handle), None))
        })?,
    )
}

fn spawn_of(
    argv: Vec<String>,
    opts: Option<Table>,
) -> mlua::Result<(Spawn, Option<Function>, Option<Function>)> {
    let mut request = Spawn {
        argv,
        cwd: None,
        env: BTreeMap::new(),
        streams: SpawnStreams::default(),
        pattern: None,
        coalesce: DEFAULT_SPAWN_COALESCE,
        max_batch_bytes: DEFAULT_SPAWN_BATCH_BYTES,
        max_line_bytes: DEFAULT_SPAWN_LINE_BYTES,
    };
    let mut lines = None;
    let mut exit = None;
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
                ("cwd", _) => return Err(io_error(SPAWN, "cwd must be a non-empty string")),
                ("env", Value::Table(value)) => request.env = env_of(SPAWN, &value)?,
                ("env", _) => return Err(io_error(SPAWN, "env must be a table of strings")),
                ("streams", value) => request.streams = streams(&value)?,
                ("match", Value::String(value)) => {
                    request.pattern = Some(text_of(SPAWN, &value, "match")?)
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
                ("on_lines", Value::Function(function)) => lines = Some(function),
                ("on_exit", Value::Function(function)) => exit = Some(function),
                ("on_lines" | "on_exit", _) => {
                    return Err(io_error(SPAWN, format!("{key} must be a function")));
                }
                _ => return Err(io_error(SPAWN, format!("unknown option {key}"))),
            }
        }
    }
    Ok((request, lines, exit))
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

pub(crate) fn exit_table(lua: &Lua, exit: SpawnExit) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 3)?;
    table.raw_set("exit_code", exit.exit_code)?;
    table.raw_set("signal", exit.signal)?;
    table.raw_set("reason", exit.reason)?;
    Ok(table)
}
