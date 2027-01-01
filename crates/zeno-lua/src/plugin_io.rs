use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use mlua::{Function, Lua, MultiValue, Table, Value};
use serde::Deserialize;
use zeno_core::file_ref::FileRef;

use crate::convert::{json_to_lua, lua_to_json};
use crate::crew::Lane;
use crate::given::GivenTable;
use crate::host::{
    DEFAULT_EXEC_CONCURRENCY, DEFAULT_EXEC_OUTPUT_BYTES, DEFAULT_EXEC_TIMEOUT, Exec, ExecId,
    ExecResult, FileAnswer, FileCall, FileList, FilesCopied, IoFailure, MAX_EXEC_OUTPUT_BYTES,
    MAX_EXEC_STDIN_BYTES, MAX_EXEC_TIMEOUT, PANE_EXEC_CONCURRENCY, expand_home,
};
use crate::instance::Task;
use crate::pane_source;
use crate::plugin::{Shared, located};
use crate::prompt::MOST_WAITING;

const EXEC: &str = "zeno.exec";

const FS: &str = "zeno.fs";

pub(crate) struct ExecCallback {
    pub(crate) function: Function,
    pub(crate) at: String,
}

pub(crate) fn register_exec(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let shared = Arc::clone(shared);
    raw.set(
        "exec",
        located(lua, move |lua, (argv, opts): (Value, Option<GivenTable>)| {
            shared.check_may_start(EXEC)?;
            let argv = argv_of(EXEC, argv)?;
            let opts = match opts {
                Some(opts) => opts,
                None => GivenTable::of(&lua.create_table()?),
            };
            let (timeout, concurrency) = exec_settings(shared.state().settings.for_pane(None));
            let (mut exec, callback) = exec_of(argv, &opts, timeout, concurrency)?;
            exec.state_concurrency = shared.pane().map(|_| PANE_EXEC_CONCURRENCY);
            if let Some(directory) = shared.taken_if_here(&mut exec.directory) {
                exec.cwd = Some(directory.path);
            }
            let waits = callback.is_none();
            let callback =
                callback.map(|function| ExecCallback { function, at: crate::plugin::caller(lua) });
            let disabled = callback.as_ref().is_some_and(|callback| {
                shared
                    .state()
                    .exec_breakers
                    .get(&callback.at)
                    .is_some_and(crate::breaker::Breaker::is_disabled)
            });
            if disabled {
                return Ok((exec_refusal(lua, &IoFailure::new("callback_disabled"))?, false));
            }
            if waits {
                let state = shared.state();
                let suspending = state.suspending.as_ref().filter(|suspending| {
                    suspending.thread == lua.current_thread().to_pointer().addr()
                });
                let Some(suspending) = suspending else {
                    return Err(exec_error(if shared.pane().is_some() {
                        "it waits for the program, so call it in a load, a task or a method, or pass \
                         on_exit"
                    } else {
                        "pass on_exit outside an action, command or link preview handler"
                    }));
                };
                if !suspending.room {
                    return Err(exec_error(format!(
                        "{MOST_WAITING} of this plugin's handlers are already waiting"
                    )));
                }
            }
            // A failed Lua allocation after submission could leave a child without an owner.
            let accepted = lua.create_table_with_capacity(0, 1)?;
            accepted.raw_set("ok", true)?;
            let id = ExecId::next(shared.state_id());
            if waits && shared.pane().is_some() {
                if let Some(suspending) = &mut shared.state().suspending {
                    suspending.exec = Some(id);
                }
                shared.send(move |shared| start_awaited(shared, id, exec))?;
                return Ok((accepted, true));
            }
            // Before the program starts: it can end before the call that starts it returns.
            shared.state().execs.insert(id, callback);
            if let Err(failure) = shared.env.host().exec(shared.identity(), id, exec) {
                shared.state().execs.remove(&id);
                return Ok((exec_refusal(lua, &failure)?, false));
            }
            if let Some(pane) = shared.pane() {
                pane.started_program();
            }
            let mut state = shared.state();
            state.counters.exec_total += 1;
            if let Some(suspending) = state.suspending.as_mut().filter(|_| waits) {
                suspending.exec = Some(id);
            }
            Ok((accepted, waits))
        })?,
    )
}

fn exec_error(message: impl std::fmt::Display) -> mlua::Error {
    io_error(EXEC, message)
}

pub(crate) fn io_error(what: &str, message: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(format!("{what}: {message}"))
}

pub(crate) fn argv_of(what: &str, argv: Value) -> mlua::Result<Vec<String>> {
    let invalid = || io_error(what, "argv must be a non-empty list of strings");
    let Value::Table(argv) = argv else { return Err(invalid()) };
    let argv = GivenTable::of(&argv);
    let len = argv.len();
    if len == 0 {
        return Err(invalid());
    }
    for pair in argv.pairs::<Value, Value>() {
        let (key, _) = pair?;
        if !matches!(key, Value::Integer(i) if usize::try_from(i).is_ok_and(|index| (1..=len).contains(&index)))
        {
            return Err(invalid());
        }
    }
    let argv: Vec<_> = (1..=len)
        .map(|index| {
            let Value::String(value) = argv.get::<Value>(index)? else {
                return Err(invalid());
            };
            text_of(what, &value, "argv")
        })
        .collect::<mlua::Result<_>>()?;
    if argv[0].is_empty() {
        return Err(io_error(what, "argv[1] must name a program"));
    }
    Ok(argv)
}

pub(crate) fn text_of(what: &str, value: &mlua::LuaString, field: &str) -> mlua::Result<String> {
    let bytes = value.as_bytes();
    if bytes.contains(&0) {
        return Err(io_error(what, format!("{field} contains a NUL byte")));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| io_error(what, format!("{field} must be UTF-8")))
}

/// Starts the program that a job of a pane waits for, or answers it with why it does not run.
fn start_awaited(shared: &Arc<Shared>, id: ExecId, exec: Exec) {
    shared.state().execs.insert(id, None);
    match shared.env.host().exec(shared.identity(), id, exec) {
        Ok(()) => shared.state().counters.exec_total += 1,
        Err(failure) => {
            let result = ExecResult { failure: Some(failure), ..ExecResult::default() };
            shared.env.post(shared.state_id(), Lane::Call, Task::ExecFinished(id, result));
        }
    }
}

fn exec_settings(config: &crate::host::JsonMap) -> (Duration, usize) {
    let timeout = config
        .get("exec_timeout_ms")
        .and_then(crate::host::Json::as_u64)
        .and_then(exec_timeout)
        .unwrap_or(DEFAULT_EXEC_TIMEOUT);
    let concurrency = config
        .get("exec_concurrency")
        .and_then(crate::host::Json::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| (1..=DEFAULT_EXEC_CONCURRENCY).contains(value))
        .unwrap_or(DEFAULT_EXEC_CONCURRENCY);
    (timeout, concurrency)
}

fn exec_timeout(timeout_ms: u64) -> Option<Duration> {
    let timeout = Duration::from_millis(timeout_ms);
    (!timeout.is_zero() && timeout <= MAX_EXEC_TIMEOUT).then_some(timeout)
}

pub(crate) fn byte_limit(value: &Value, max_bytes: usize) -> Option<usize> {
    let Value::Integer(bytes) = value else { return None };
    usize::try_from(*bytes).ok().filter(|bytes| *bytes <= max_bytes)
}

fn exec_of(
    argv: Vec<String>,
    opts: &GivenTable,
    timeout: Duration,
    concurrency: usize,
) -> mlua::Result<(Exec, Option<Function>)> {
    let mut exec = Exec {
        argv,
        cwd: None,
        directory: None,
        env: BTreeMap::new(),
        stdin: Vec::new(),
        pattern: None,
        timeout,
        max_output_bytes: DEFAULT_EXEC_OUTPUT_BYTES,
        concurrency,
        state_concurrency: None,
    };
    let mut callback = None;
    for pair in opts.pairs::<Value, Value>() {
        let (key, value) = pair?;
        let Value::String(key) = key else {
            return Err(exec_error("options keys must be strings"));
        };
        let key = key.to_str()?;
        match (&*key, value) {
            ("cwd", Value::String(value)) => exec.cwd = Some(text_of(EXEC, &value, "cwd")?),
            ("cwd", Value::Table(value)) => exec.directory = Some(file_table(EXEC, value)?),
            ("cwd", _) => return Err(exec_error("cwd must be a string or a file")),
            ("env", Value::Table(value)) => exec.env = env_of(EXEC, &value)?,
            ("env", _) => return Err(exec_error("env must be a table of strings")),
            ("stdin", Value::String(value)) if value.as_bytes().len() <= MAX_EXEC_STDIN_BYTES => {
                exec.stdin = value.as_bytes().to_vec();
            }
            ("stdin", _) => return Err(exec_error("stdin must be a string of at most 1 MiB")),
            ("match", Value::String(value)) => exec.pattern = Some(text_of(EXEC, &value, "match")?),
            ("match", _) => return Err(exec_error("match must be a string")),
            ("timeout_ms", value) => {
                let timeout = match value {
                    Value::Integer(value) => u64::try_from(value).ok().and_then(exec_timeout),
                    _ => None,
                };
                exec.timeout = timeout.ok_or_else(|| {
                    exec_error(format!(
                        "timeout_ms must be an integer from 1 to {}",
                        MAX_EXEC_TIMEOUT.as_millis()
                    ))
                })?;
            }
            ("max_output_bytes", value) => {
                exec.max_output_bytes =
                    byte_limit(&value, MAX_EXEC_OUTPUT_BYTES).ok_or_else(|| {
                        exec_error(format!(
                            "max_output_bytes must be an integer from 0 to {MAX_EXEC_OUTPUT_BYTES}"
                        ))
                    })?;
            }
            ("on_exit", Value::Function(value)) => callback = Some(value),
            ("on_exit", _) => return Err(exec_error("on_exit must be a function")),
            _ => return Err(exec_error(format!("unknown option {key}"))),
        }
    }
    Ok((exec, callback))
}

pub(crate) fn env_of(what: &str, env: &Table) -> mlua::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for entry in GivenTable::of(env).pairs::<Value, Value>() {
        let (key, value) = entry?;
        let (Value::String(key), Value::String(value)) = (key, value) else {
            return Err(io_error(what, "env must be a table of strings"));
        };
        let key = text_of(what, &key, "env key")?;
        if key.is_empty() || key.contains('=') {
            return Err(io_error(what, "env keys must be non-empty and contain no '='"));
        }
        result.insert(key, text_of(what, &value, "env value")?);
    }
    Ok(result)
}

pub(crate) fn failure_table(lua: &Lua, failure: &IoFailure) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 3)?;
    set_failure(&table, failure)?;
    Ok(table)
}

fn set_failure(table: &Table, failure: &IoFailure) -> mlua::Result<()> {
    table.raw_set("ok", false)?;
    table.raw_set("reason", failure.reason)?;
    table.raw_set("error", failure.clone().worded().error)
}

pub(crate) fn exec_table(lua: &Lua, result: &ExecResult) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 12)?;
    table.raw_set("ok", result.ok())?;
    table.raw_set("matched", result.matched.unwrap_or(false))?;
    table.raw_set("exit_code", result.exit_code)?;
    table.raw_set("signal", result.signal)?;
    table.raw_set("stdout", lua.create_string(&result.stdout)?)?;
    table.raw_set("stderr", lua.create_string(&result.stderr)?)?;
    table.raw_set("stdout_truncated", result.stdout_truncated)?;
    table.raw_set("stderr_truncated", result.stderr_truncated)?;
    table.raw_set("timed_out", result.timed_out)?;
    table.raw_set("duration_ms", result.duration_ms)?;
    if let Some(failure) = &result.failure {
        set_failure(&table, failure)?;
    }
    table.raw_set("error", result.error())?;
    Ok(table)
}

fn exec_refusal(lua: &Lua, failure: &IoFailure) -> mlua::Result<Table> {
    let table = failure_table(lua, failure)?;
    table.raw_set("matched", false)?;
    Ok(table)
}

pub(crate) fn register_fs(lua: &Lua, raw: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    use crate::host::{MAX_FILE_BYTES, WriteFile};

    let fs = lua.create_table()?;
    let this = Arc::clone(shared);
    fs.raw_set(
        "read",
        located(lua, move |lua, (file, opts): (Value, Option<GivenTable>)| {
            let file = file_of(&this, file)?;
            let mut max_bytes = MAX_FILE_BYTES;
            if let Some(opts) = opts {
                for entry in opts.pairs::<Value, Value>() {
                    let (key, value) = entry?;
                    match (option_name(key)?.as_str(), value) {
                        ("max_bytes", value) => {
                            max_bytes = byte_limit(&value, MAX_FILE_BYTES).ok_or_else(|| {
                                fs_error(format!(
                                    "max_bytes must be an integer from 0 to {MAX_FILE_BYTES}"
                                ))
                            })?;
                        }
                        (unknown, _) => {
                            return Err(fs_error(format!("unknown read option {unknown}")));
                        }
                    }
                }
            }
            call_on_file(lua, &this, "zeno.fs.read", FileCall::Read { file, max_bytes })
        })?,
    )?;

    let this = Arc::clone(shared);
    fs.raw_set(
        "write",
        located(lua, move |lua, (file, content, opts): (Value, Value, Option<GivenTable>)| {
            let file = file_of(&this, file)?;
            let Value::String(content) = content else {
                return Err(fs_error("content must be a string"));
            };
            let content = content.as_bytes();
            let mut write = WriteFile::default();
            if let Some(opts) = opts {
                for entry in opts.pairs::<Value, Value>() {
                    let (key, value) = entry?;
                    let key = option_name(key)?;
                    let Value::Boolean(value) = value else {
                        return Err(fs_error(format!("{key} must be a boolean")));
                    };
                    match key.as_str() {
                        "atomic" => write.atomic = value,
                        "append" => write.append = value,
                        "create_parents" => write.create_parents = value,
                        _ => return Err(fs_error(format!("unknown write option {key}"))),
                    }
                }
            }
            if content.len() > MAX_FILE_BYTES {
                return Ok(Value::Table(failure_table(lua, &IoFailure::new("too_large"))?));
            }
            let call = FileCall::Write { file, content: content.to_vec(), options: write };
            call_on_file(lua, &this, "zeno.fs.write", call)
        })?,
    )?;

    let this = Arc::clone(shared);
    fs.raw_set(
        "stat",
        located(lua, move |lua, file: Value| {
            let file = file_of(&this, file)?;
            call_on_file(lua, &this, "zeno.fs.stat", FileCall::Stat { file })
        })?,
    )?;
    register_copy(lua, &fs, shared)?;
    register_file_names(lua, &fs, shared)?;
    register_lists(lua, &fs, shared)?;
    #[cfg(test)]
    lua.set_named_registry_value("reference.fs", fs.clone())?;
    raw.raw_set("fs", fs)
}

fn register_copy(lua: &Lua, fs: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    const COPY: &str = "zeno.fs.copy";
    let this = Arc::clone(shared);
    fs.raw_set(
        "copy",
        located(lua, move |lua, (files, directory): (Value, Value)| {
            let Some(pane) = this.pane() else {
                let instead = "only a pane's type copies files; elsewhere, run `zeno cp`";
                return Err(io_error(COPY, instead));
            };
            let asked_by = pane.call_id();
            let sources = match files {
                Value::Table(files) => GivenTable::of(&files)
                    .items::<Value>()
                    .map(|file| file_or_here(&this, file?))
                    .collect::<mlua::Result<Vec<_>>>()?,
                _ => Vec::new(),
            };
            if sources.is_empty() {
                return Err(io_error(COPY, "pass a list with at least one file"));
            }
            let directory = file_or_here(&this, directory)?;
            let wait = this.begin_wait(lua, COPY)?;
            this.send(move |shared| shared.make_copy(wait, asked_by, sources, directory))?;
            Ok(true)
        })?,
    )
}

pub(crate) fn copy_answer(lua: &Lua, copied: FilesCopied) -> mlua::Result<MultiValue> {
    let FilesCopied { files, failure } = copied;
    let table = lua.create_table()?;
    table.raw_set("ok", true)?;
    if let Some(failure) = &failure {
        set_failure(&table, failure)?;
    }
    let files = files.iter().map(|file| file_value(lua, file)).collect::<mlua::Result<Vec<_>>>()?;
    table.raw_set("files", files)?;
    Ok(MultiValue::from_iter([Value::Table(table)]))
}

/// The functions that only name a file.
fn register_file_names(lua: &Lua, fs: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let this = Arc::clone(shared);
    fs.raw_set(
        "file",
        located(lua, move |lua, path: Value| file_value(lua, &file_here(&this, path)?))?,
    )?;
    fs.raw_set(
        "parent",
        located(lua, move |lua, file: Value| {
            let Value::Table(file) = file else {
                return Err(fs_error("parent takes a file, as `zeno.fs.file` gives"));
            };
            let file = file_table(FS, file)?;
            if file.path == "/" {
                return Ok(Value::Nil);
            }
            let above = file.path.rsplit_once('/').map_or("", |(above, _)| above);
            let path = if above.is_empty() { "/" } else { above }.to_string();
            let FileRef { daemon, machine, .. } = file;
            file_value(lua, &FileRef { daemon, machine, path, ..FileRef::default() })
        })?,
    )
}

fn register_lists(lua: &Lua, fs: &Table, shared: &Arc<Shared>) -> mlua::Result<()> {
    let this = Arc::clone(shared);
    fs.raw_set(
        "open_list",
        located(lua, move |lua, directory: Value| {
            let directory = file_or_here(&this, directory)?;
            let what = "zeno.fs.open_list";
            pane_source::open_list(lua, &this, what, &directory, FileList::Entries)
        })?,
    )?;
    let this = Arc::clone(shared);
    fs.raw_set(
        "open_lines",
        located(lua, move |lua, (file, opts): (Value, Option<GivenTable>)| {
            let file = file_or_here(&this, file)?;
            let mut follow = false;
            for entry in opts.iter().flat_map(GivenTable::pairs::<Value, Value>) {
                let (key, value) = entry?;
                match (option_name(key)?.as_str(), value) {
                    ("follow", Value::Boolean(value)) => follow = value,
                    ("follow", _) => return Err(fs_error("follow must be a boolean")),
                    (unknown, _) => {
                        return Err(fs_error(format!("unknown open_lines option {unknown}")));
                    }
                }
            }
            let what = "zeno.fs.open_lines";
            pane_source::open_list(lua, &this, what, &file, FileList::Lines { follow })
        })?,
    )
}

/// A file, or a path of this machine.
fn file_or_here(shared: &Shared, file: Value) -> mlua::Result<FileRef> {
    match file {
        Value::Table(file) => file_table(FS, file),
        path => file_here(shared, path),
    }
}

/// Makes a call on a file. A job of a pane waits for it, and so does a plugin's state, which has
/// files of its own machine only.
fn call_on_file(
    lua: &Lua,
    shared: &Arc<Shared>,
    what: &str,
    call: FileCall,
) -> mlua::Result<Value> {
    if shared.pane().is_some() {
        let wait = shared.begin_wait(lua, what)?;
        let asked_by = shared.pane().and_then(|pane| pane.call_id());
        shared.send(move |shared| {
            if let Some(pane) = shared.pane() {
                pane.waits().add_file_call(wait, asked_by, call);
            }
            shared.make_file_call();
        })?;
        return Ok(Value::Boolean(true));
    }
    let answer = if call.file().daemon == shared.world().machine.daemon {
        call.make_here(shared.env.host())
    } else {
        Err(IoFailure {
            reason: "not_supported",
            error: Some(format!(
                "init.lua reaches only files of this machine, not {}'s",
                call.file().machine
            )),
        })
    };
    file_table_of(lua, answer).map(Value::Table)
}

pub(crate) fn file_answer(
    lua: &Lua,
    answer: Result<FileAnswer, IoFailure>,
) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_iter([Value::Table(file_table_of(lua, answer)?)]))
}

fn file_table_of(lua: &Lua, answer: Result<FileAnswer, IoFailure>) -> mlua::Result<Table> {
    let answer = match answer {
        Ok(answer) => answer,
        Err(failure) => return failure_table(lua, &failure),
    };
    let table = lua.create_table()?;
    table.raw_set("ok", true)?;
    match answer {
        FileAnswer::Read(content) => {
            table.raw_set("bytes", content.len())?;
            table.raw_set("content", lua.create_string(content)?)?;
        }
        FileAnswer::Written(bytes) => table.raw_set("bytes", bytes)?,
        FileAnswer::Stat(stat) => {
            table.raw_set("exists", stat.is_some())?;
            if let Some(stat) = stat {
                table.raw_set("kind", stat.kind)?;
                table.raw_set("size_bytes", stat.size_bytes)?;
                table.raw_set("modified_at_ms", stat.modified_at_ms)?;
            }
        }
    }
    Ok(table)
}

impl Shared {
    /// Takes `directory` when it is on this machine.
    pub(crate) fn taken_if_here(&self, directory: &mut Option<FileRef>) -> Option<FileRef> {
        let here = &self.world().machine.daemon;
        directory.take_if(|directory| directory.daemon == *here)
    }
}

/// The file at a path of this machine.
fn file_here(shared: &Shared, path: Value) -> mlua::Result<FileRef> {
    let machine = shared.world().machine.clone();
    let path = expand_home(&file_path(path)?, &machine.home);
    let Some(path) = normalized(&path) else {
        return Err(fs_error("a file has an absolute path, or one that begins with `~/`"));
    };
    let (daemon, machine) = (machine.daemon, machine.name);
    Ok(FileRef { daemon, machine, path, ..FileRef::default() })
}

/// A path on this machine, or a file, which names its own.
fn file_of(shared: &Shared, value: Value) -> mlua::Result<FileRef> {
    if let Value::Table(file) = value {
        return file_table(FS, file);
    }
    let path = file_path(value)?;
    let machine = &shared.world().machine;
    let (daemon, name) = (machine.daemon.clone(), machine.name.clone());
    Ok(FileRef { daemon, machine: name, path, ..FileRef::default() })
}

pub(crate) fn file_table(what: &str, file: Table) -> mlua::Result<FileRef> {
    let wrong = |why: String| io_error(what, format!("a file has a `daemon` and a `path`: {why}"));
    let file =
        lua_to_json(&Value::Table(file)).map_err(|held| wrong(format!("it holds {held}")))?;
    FileRef::deserialize(file).map_err(|error| wrong(error.to_string()))
}

fn file_value(lua: &Lua, file: &FileRef) -> mlua::Result<Value> {
    json_to_lua(lua, &serde_json::to_value(file).map_err(mlua::Error::external)?)
}

pub(crate) fn files_value(lua: &Lua, files: &[FileRef]) -> mlua::Result<Value> {
    json_to_lua(lua, &serde_json::to_value(files).map_err(mlua::Error::external)?)
}

/// An absolute path without its `.` and `..`, which does not read the disk.
fn normalized(path: &str) -> Option<String> {
    let mut kept = Vec::new();
    for part in path.strip_prefix('/')?.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(kept.pop()),
            part => kept.push(part),
        }
    }
    Some(format!("/{}", kept.join("/")))
}

fn fs_error(message: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(format!("zeno.fs: {message}"))
}

fn file_path(value: Value) -> mlua::Result<String> {
    let Value::String(path) = value else { return Err(fs_error("path must be a string")) };
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(fs_error("path must be non-empty and contain no NUL byte"));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| fs_error("path must be UTF-8"))
}

fn option_name(value: Value) -> mlua::Result<String> {
    let Value::String(value) = value else { return Err(fs_error("option names must be strings")) };
    Ok(value.to_str()?.to_owned())
}
