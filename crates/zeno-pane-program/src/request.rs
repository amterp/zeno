//! What a program asks Zeno to do for it.

#![expect(clippy::needless_pass_by_value, reason = "what reads a part is given the part")]

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value as Json;
use zeno_core::file_ref::{FileRef, normalized};
use zeno_lua::host::{
    DEFAULT_EXEC_CONCURRENCY, DEFAULT_EXEC_OUTPUT_BYTES, DEFAULT_EXEC_TIMEOUT, Exec, FileCall,
    FileList, Guards, Intent, MAX_EXEC_OUTPUT_BYTES, MAX_EXEC_STDIN_BYTES, MAX_EXEC_TIMEOUT,
    MAX_FILE_BYTES, MAX_SPAWN_BATCH_BYTES, MAX_SPAWN_LINE_BYTES, NewPaneType, NewPlacement, Spawn,
    SpawnStreams, WriteFile, expand_home,
};
use zeno_lua::pane_code::Call;
use zeno_lua::prompt::{Asking, Asks};
use zeno_rows::{Asked, From, JsonMap};

use crate::driver::Machine;
use crate::message::{file, key};
use crate::read::{At, Parts, count, flag, many, map, seq, text, whole, word};

/// How long the output of a command may wait for more, so that a fast one is told of in few
/// messages.
const LINES_WITHIN: Duration = Duration::from_millis(20);

/// Something for Zeno to do, which has an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    OpenPane(Box<Intent>),
    /// Runs a method of `pane`. With `latest` it only has to be sent.
    Call {
        pane: String,
        call: Call,
        latest: bool,
    },
    /// A question for the person.
    Ask(Asks),
    Exec(Box<Exec>),
    Spawn(Box<Spawn>),
    File(FileCall),
    Copy {
        files: Vec<FileRef>,
        directory: FileRef,
    },
    OpenList {
        file: FileRef,
        of: FileList,
    },
    /// Reads a list that an earlier request opened.
    ReadList {
        list: u64,
        asked: Asked,
        /// The program shows these, so it is to hear when they are others.
        is_for_screen: bool,
        /// What the items are made from is to be read again.
        reloads: bool,
    },
}

#[derive(Debug)]
pub(crate) struct Request {
    pub(crate) id: u64,
    /// The message that it is made for.
    pub(crate) during: Option<u64>,
    /// Err when a part of it is not right, with what is wrong.
    pub(crate) work: Result<Work, String>,
}

/// The pane that asks.
#[derive(Debug, Clone)]
pub(crate) struct Asker {
    pub(crate) pane: String,
    machine: Machine,
}

impl Asker {
    pub(crate) fn new(pane: String, machine: Machine) -> Asker {
        Asker { pane, machine }
    }

    fn file(&self, path: String) -> FileRef {
        let Machine { daemon, name, .. } = &self.machine;
        FileRef { daemon: daemon.clone(), machine: name.clone(), path, ..FileRef::default() }
    }
}

/// Reads what is left of a request. None when `kind` is not one.
pub(crate) fn read(
    kind: &str,
    mut parts: Parts<'_>,
    asker: &Asker,
) -> Option<Result<Request, String>> {
    let read = match kind {
        "open_pane" => open_pane,
        "call" => call,
        "pick" | "input" | "confirm" => question,
        "exec" => exec,
        "spawn" => spawn,
        "read" | "write" | "stat" => file_call,
        "copy" => copy,
        "open_list" | "open_lines" => open_list,
        "read_list" => read_list,
        _ => return None,
    };
    let id = match parts.must("id", whole) {
        Ok(id) => id,
        Err(wrong) => return Some(Err(wrong)),
    };
    let during = parts.may("during", seq);
    let made = during.clone().and_then(|during| {
        if during.is_none() && matches!(kind, "pick" | "input" | "confirm") {
            return Err("`during` is missing: it names what the person did that the question is \
                        for"
            .to_string());
        }
        read(kind, &mut parts, asker)
    });
    if made.is_ok() {
        parts.end();
    }
    Some(Ok(Request { id, during: during.ok().flatten(), work: made }))
}

fn open_pane(_: &str, parts: &mut Parts<'_>, asker: &Asker) -> Result<Work, String> {
    let sides = ["left", "right", "up", "down"].map(|side| (side, side));
    let typed = NewPaneType {
        name: parts.may("pane_type", text)?,
        args: parts.may("args", map)?.unwrap_or_default(),
    };
    let placement = NewPlacement {
        split: Some(parts.may("split", word(&sides))?.unwrap_or("right").to_string()),
        beside: Some(parts.may("beside", text)?.unwrap_or_else(|| asker.pane.clone())),
        ratio_percent: parts.may("ratio", ratio_percent)?,
        ..NewPlacement::default()
    };
    Ok(Work::OpenPane(Box::new(Intent::New {
        pane: None,
        machine: None,
        run: None,
        directory: None,
        env: BTreeMap::new(),
        name: None,
        helper_of: None,
        hidden: false,
        quiet: None,
        show_in_sidebar: None,
        typed,
        placement: Some(placement),
        guards: Guards::default(),
    })))
}

fn ratio_percent(at: &At<'_>, value: Json) -> Result<u8, String> {
    let Some(ratio) = value.as_f64().filter(|ratio| *ratio > 0.0 && *ratio < 1.0) else {
        return at.wants("a number between 0 and 1", &value);
    };
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "it is in range")]
    let percent = (ratio * 100.0).round() as u8;
    Ok(percent.clamp(1, 99))
}

/// The panes that led to it are for the driver to add.
fn call(_: &str, parts: &mut Parts<'_>, asker: &Asker) -> Result<Work, String> {
    Ok(Work::Call {
        pane: parts.must("pane", text)?,
        call: Call {
            method: parts.must("method", text)?,
            args: parts.may("args", map)?.unwrap_or_default(),
            caller: Some(asker.pane.clone()),
            through: Vec::new(),
        },
        latest: parts.may("latest", flag)?.unwrap_or_default(),
    })
}

/// Names that Zeno does not know are left out here, since [`Asks::read`] refuses them.
fn question(kind: &str, parts: &mut Parts<'_>, _: &Asker) -> Result<Work, String> {
    let mut given = JsonMap::new();
    let mut keep = |name: &str, value: Option<Json>| {
        given.extend(value.map(|value| (name.to_string(), value)));
    };
    let asking = match kind {
        "pick" => {
            keep("options", Some(parts.must("options", many(option))?.into()));
            keep("multiple", parts.may("multiple", flag)?.map(Json::from));
            Asking::Pick
        }
        "input" => {
            keep("placeholder", parts.may("placeholder", text)?.map(Json::from));
            Asking::Input
        }
        _ => {
            let body = parts.may("body", |at, value| {
                let mut parts = Parts::of(at, value)?;
                let markdown = parts.must("markdown", text)?;
                parts.end();
                Ok(JsonMap::from_iter([("markdown".to_string(), markdown.into())]))
            })?;
            keep("body", body.map(Json::from));
            for name in ["confirm", "tone", "type_to_confirm"] {
                keep(name, parts.may(name, text)?.map(Json::from));
            }
            Asking::Confirm
        }
    };
    keep("title", parts.may("title", text)?.map(Json::from));
    Asks::read(asking, &given.into()).map(Work::Ask)
}

fn option(at: &At<'_>, value: Json) -> Result<Json, String> {
    if value.is_string() {
        return Ok(value);
    }
    let mut parts = Parts::of(at, value)?;
    let mut option = JsonMap::from_iter([("id".to_string(), parts.must("id", text)?.into())]);
    for name in ["label", "detail", "section"] {
        // An empty one says the same as none.
        let said = parts.may(name, text)?.filter(|said| !said.is_empty());
        option.extend(said.map(|said| (name.to_string(), said.into())));
    }
    let selected = parts.may("selected", flag)?;
    option.extend(selected.map(|selected| ("selected".to_string(), selected.into())));
    parts.end();
    Ok(option.into())
}

fn exec(_: &str, parts: &mut Parts<'_>, asker: &Asker) -> Result<Work, String> {
    let (argv, directory, env) = command(parts, asker)?;
    let stdin = parts.may("stdin", text)?.unwrap_or_default().into_bytes();
    if stdin.len() > MAX_EXEC_STDIN_BYTES {
        return Err(format!("`stdin` is longer than {MAX_EXEC_STDIN_BYTES} bytes"));
    }
    Ok(Work::Exec(Box::new(Exec {
        argv,
        cwd: None,
        directory: Some(directory),
        env,
        stdin,
        pattern: None,
        timeout: parts.may("timeout_ms", timeout)?.unwrap_or(DEFAULT_EXEC_TIMEOUT),
        max_output_bytes: parts
            .may("max_output_bytes", at_most(MAX_EXEC_OUTPUT_BYTES))?
            .unwrap_or(DEFAULT_EXEC_OUTPUT_BYTES),
        concurrency: DEFAULT_EXEC_CONCURRENCY,
        state_concurrency: None,
    })))
}

fn spawn(_: &str, parts: &mut Parts<'_>, asker: &Asker) -> Result<Work, String> {
    let (argv, directory, env) = command(parts, asker)?;
    let streams = word(&[
        ("stdout", SpawnStreams::Stdout),
        ("stderr", SpawnStreams::Stderr),
        ("both", SpawnStreams::Both),
    ]);
    Ok(Work::Spawn(Box::new(Spawn {
        argv,
        cwd: None,
        directory: Some(directory),
        env,
        await_start: false,
        streams: parts.may("streams", streams)?.unwrap_or_default(),
        pattern: None,
        coalesce: LINES_WITHIN,
        max_batch_bytes: MAX_SPAWN_BATCH_BYTES,
        max_line_bytes: MAX_SPAWN_LINE_BYTES,
        keeps_all: true,
    })))
}

type Command = (Vec<String>, FileRef, BTreeMap<String, String>);

fn command(parts: &mut Parts<'_>, asker: &Asker) -> Result<Command, String> {
    let argv = parts.must("argv", many(text))?;
    if argv.is_empty() {
        return Err("`argv` is empty, and names a program first".to_string());
    }
    let directory = parts.may("cwd", |at, value| match value {
        Json::Object(_) => file(at, value),
        value => {
            let path = expand_home(&text(at, value)?, &asker.machine.home);
            if !path.starts_with('/') {
                return Err(format!(
                    "`{at}` is an absolute path, one that begins with `~/`, or a file"
                ));
            }
            Ok(asker.file(normalized(&path)))
        }
    })?;
    let home = || asker.file(asker.machine.home.clone());
    let env = parts.may("env", |at, value| {
        let named = map(at, value)?.into_iter();
        named.map(|(name, value)| Ok((name.clone(), text(&At::Part(at, &name), value)?))).collect()
    })?;
    Ok((argv, directory.unwrap_or_else(home), env.unwrap_or_default()))
}

fn timeout(at: &At<'_>, value: Json) -> Result<Duration, String> {
    let timeout = value.as_u64().filter(|timeout_ms| *timeout_ms > 0).map(Duration::from_millis);
    let most = MAX_EXEC_TIMEOUT;
    timeout.filter(|timeout| *timeout <= most).map_or_else(
        || at.wants(&format!("a whole number from 1 to {}", most.as_millis()), &value),
        Ok,
    )
}

fn at_most(most: usize) -> impl FnOnce(&At<'_>, Json) -> Result<usize, String> {
    move |at, value| {
        let given = value.as_u64().and_then(|given| usize::try_from(given).ok());
        given
            .filter(|given| *given <= most)
            .map_or_else(|| at.wants(&format!("a whole number from 0 to {most}"), &value), Ok)
    }
}

fn file_call(kind: &str, parts: &mut Parts<'_>, _: &Asker) -> Result<Work, String> {
    let file = parts.must("file", file)?;
    Ok(Work::File(match kind {
        "read" => FileCall::Read {
            file,
            max_bytes: parts.may("max_bytes", at_most(MAX_FILE_BYTES))?.unwrap_or(MAX_FILE_BYTES),
        },
        "write" => {
            parts.one_of(&["content", "content_base64"])?;
            let bytes = |at: &At<'_>, value| {
                let given = text(at, value)?;
                BASE64.decode(given).map_err(|wrong| format!("`{at}` is not base64: {wrong}"))
            };
            let content = match parts.may("content", text)? {
                Some(content) => content.into_bytes(),
                None => parts.must("content_base64", bytes)?,
            };
            if content.len() > MAX_FILE_BYTES {
                return Err(format!("the content is longer than {MAX_FILE_BYTES} bytes"));
            }
            let usual = WriteFile::default();
            let options = WriteFile {
                atomic: parts.may("atomic", flag)?.unwrap_or(usual.atomic),
                append: parts.may("append", flag)?.unwrap_or(usual.append),
                create_parents: parts.may("create_parents", flag)?.unwrap_or(usual.create_parents),
            };
            FileCall::Write { file, content, options }
        }
        _ => FileCall::Stat { file },
    }))
}

fn copy(_: &str, parts: &mut Parts<'_>, _: &Asker) -> Result<Work, String> {
    let files = parts.must("files", many(file))?;
    if files.is_empty() {
        return Err("`files` is empty, and there is nothing to copy".to_string());
    }
    Ok(Work::Copy { files, directory: parts.must("directory", file)? })
}

fn open_list(kind: &str, parts: &mut Parts<'_>, _: &Asker) -> Result<Work, String> {
    let file = parts.must("file", file)?;
    let of = if kind == "open_list" {
        FileList::Entries
    } else {
        FileList::Lines { follow: parts.may("follow", flag)?.unwrap_or_default() }
    };
    Ok(Work::OpenList { file, of })
}

fn read_list(_: &str, parts: &mut Parts<'_>, _: &Asker) -> Result<Work, String> {
    let mut asked = Asked {
        filter: parts.may("filter", text)?.unwrap_or_default(),
        find: parts.may("find", text)?.unwrap_or_default(),
        from: parts.must("from", from)?,
        count: parts.must("count", |at, value| {
            let wanted = value.as_u64().and_then(|count| usize::try_from(count).ok());
            wanted.filter(|count| (1..=Asked::MOST).contains(count)).map_or_else(
                || at.wants(&format!("a whole number from 1 to {}", Asked::MOST), &value),
                Ok,
            )
        })?,
    };
    if asked.filter.is_empty() {
        asked.filter = std::mem::take(&mut asked.find);
    }
    Ok(Work::ReadList {
        list: parts.must("list", whole)?,
        is_for_screen: parts.may("screen", flag)?.unwrap_or(true) && asked.find.is_empty(),
        reloads: parts.may("reload", flag)?.unwrap_or_default(),
        asked,
    })
}

fn from(at: &At<'_>, value: Json) -> Result<From, String> {
    let mut parts = Parts::of(at, value)?;
    parts.one_of(&["index", "around", "end"])?;
    let from = if let Some(index) = parts.may("index", count)? {
        From::Index(index)
    } else if let Some(key) = parts.may("around", key)? {
        From::Around(key)
    } else if parts.must("end", flag)? {
        From::End
    } else {
        return Err(format!("`{at}.end` is `true`"));
    };
    parts.end();
    Ok(from)
}
