//! A socket through which a test asks a daemon for work on files and programs, as a pane's code
//! does from inside it.
//!
//! Only in a debug build started with [`WANTED`] set.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use serde_json::{Value as Json, json};
use zeno_core::file_ref::{FileKind, FileRef};
use zeno_lua::host::{
    Exec, ExecResult, FileList, FilesCopied, IoFailure, PluginId, PluginIdentity, Spawn, SpawnExit,
    SpawnStreams, WriteFile,
};
use zeno_rows::{Asked, From, Item, Key, ListSource, Page, State};

use crate::programs::Reported;
use crate::session::Shared;
use crate::work::{Program, Run, Ticket};

/// Set in the environment of a debug build's daemon that is to listen beside its own socket, at
/// that path with the ending `work`. A line written there is one call as JSON, and each line read
/// one answer. A program that was spawned has a line for each time it had something to tell, and a
/// list one for each time it shows something else.
const WANTED: &str = "ZENO_DAEMON_TEST_WORK";
/// How long a call on another machine may take, how long the result of a program there is waited
/// for, and how long a program is kept for an asker that is away, in milliseconds.
const PATIENCE: &str = "ZENO_DAEMON_TEST_WORK_PATIENCE_MS";

pub(crate) fn start(shared: &Arc<Shared>) {
    if !cfg!(debug_assertions) || std::env::var_os(WANTED).is_none() {
        return;
    }
    let path = shared.socket.path.with_extension("work");
    // A daemon that takes over from another finds the other's.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(path).expect("a test's socket for work");
    let shared = Arc::clone(shared);
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || serve(&client, &shared));
        }
    });
}

pub(crate) fn patience() -> Option<Duration> {
    let said = cfg!(debug_assertions).then(|| std::env::var(PATIENCE).ok()).flatten()?;
    said.parse().ok().map(Duration::from_millis)
}

fn serve(client: &UnixStream, shared: &Arc<Shared>) {
    let answers = Arc::new(Mutex::new(client.try_clone().expect("the test's socket")));
    let mut tickets = HashMap::new();
    let mut programs: HashMap<u64, Arc<Program>> = HashMap::new();
    let mut lists: HashMap<u64, Arc<dyn ListSource>> = HashMap::new();
    let mut pages = HashMap::new();
    for line in BufReader::new(client).lines().map_while(Result::ok) {
        let asked: Json = serde_json::from_str(&line).expect("a call as JSON");
        let id = asked["id"].as_u64().unwrap_or_default();
        match asked["call"].as_str() {
            Some("drop") => {
                drop((tickets.remove(&id), programs.remove(&id)));
                drop((lists.remove(&id), pages.remove(&id)));
            }
            Some("stop") => programs.get(&id).into_iter().for_each(|program| program.stop()),
            Some("spawn") => {
                programs.extend(spawn(shared, id, &asked, &answers).map(|program| (id, program)));
            }
            Some("open_list") => {
                lists.extend(open_list(shared, id, &asked, &answers).map(|list| (id, list)));
            }
            Some("list_ask") => lists[&id].ask(items_asked(&asked)),
            Some("list_reload") => lists[&id].reload(),
            Some("list_on_screen") => lists[&id].on_screen(asked["is_on_screen"] == true),
            Some("list_page") => {
                let answers = Arc::clone(&answers);
                let done = move |page: Result<Page, String>| {
                    let page = page.map_or_else(|why| json!({ "why": why }), |page| paged(&page));
                    say(&answers, id, page);
                };
                let list = asked["list"].as_u64().unwrap_or_default();
                pages.insert(id, lists[&list].page(items_asked(&asked), Box::new(done)));
            }
            Some("end_run") => shared.work.end_run(&run(&asked)),
            _ => {
                tickets.insert(id, begin(shared, id, &asked, &answers));
            }
        }
    }
}

fn run(asked: &Json) -> Run {
    let plugin = PluginId::new(asked["plugin"].as_str().unwrap_or("test"));
    Run {
        plugin: PluginIdentity::named(plugin.expect("a plugin's name")),
        owner: "test".into(),
        number: asked["run"].as_u64().unwrap_or_default(),
    }
}

fn file_of(asked: &Json) -> FileRef {
    let text = |name: &str| asked[name].as_str().unwrap_or_default().to_string();
    FileRef {
        daemon: text("daemon"),
        machine: text("machine"),
        path: text("path"),
        ..FileRef::default()
    }
}

fn argv(asked: &Json) -> Vec<String> {
    let words = asked["argv"].as_array().into_iter().flatten();
    words.filter_map(|word| word.as_str().map(str::to_string)).collect()
}

fn say(answers: &Mutex<UnixStream>, id: u64, mut answer: Json) {
    answer["id"] = id.into();
    let mut answers = answers.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = writeln!(answers, "{answer}");
}

fn failed(why: &IoFailure) -> Json {
    json!({ "reason": why.reason, "error": why.error })
}

fn spawn(
    shared: &Arc<Shared>,
    id: u64,
    asked: &Json,
    answers: &Arc<Mutex<UnixStream>>,
) -> Option<Arc<Program>> {
    let spawn = Spawn {
        argv: argv(asked),
        cwd: None,
        directory: None,
        env: BTreeMap::from([("GIVEN".to_string(), "by the test".to_string())]),
        await_start: true,
        streams: SpawnStreams::Both,
        pattern: asked["pattern"].as_str().map(str::to_string),
        coalesce: Duration::from_millis(5),
        max_batch_bytes: asked["max_batch_bytes"]
            .as_u64()
            .and_then(|most| usize::try_from(most).ok())
            .unwrap_or(65_536),
        max_line_bytes: 65_536,
        keeps_all: asked["keeps_all"].as_bool().unwrap_or_default(),
    };
    let (woken, wakes) = mpsc::channel();
    let wake = Box::new(move || {
        let _ = woken.send(());
    });
    let program = match shared.work.spawn(&run(asked), &file_of(asked), &spawn, wake) {
        Ok(program) => Arc::new(program),
        Err(why) => {
            say(answers, id, failed(&why));
            return None;
        }
    };
    let (taking, answers) = (Arc::downgrade(&program), Arc::clone(answers));
    let takes_after = Duration::from_millis(asked["takes_after_ms"].as_u64().unwrap_or_default());
    std::thread::spawn(move || {
        while let Ok(()) = wakes.recv()
            && let Some(program) = taking.upgrade()
        {
            std::thread::sleep(takes_after);
            say(&answers, id, told(program.take()));
        }
    });
    Some(program)
}

fn open_list(
    shared: &Arc<Shared>,
    id: u64,
    asked: &Json,
    answers: &Arc<Mutex<UnixStream>>,
) -> Option<Arc<dyn ListSource>> {
    let of = if asked["lines"] == true {
        FileList::Lines { follow: asked["follow"] == true }
    } else {
        FileList::Entries
    };
    let (woken, wakes) = mpsc::channel();
    let wake = Box::new(move || {
        let _ = woken.send(());
    });
    let list = match shared.work.open_list(&run(asked), &file_of(asked), of, wake) {
        Ok(list) => list,
        Err(why) => {
            say(answers, id, failed(&why));
            return None;
        }
    };
    let (seeing, answers) = (Arc::downgrade(&list), Arc::clone(answers));
    std::thread::spawn(move || {
        while let Ok(()) = wakes.recv()
            && let Some(list) = seeing.upgrade()
        {
            let shown = list.shown();
            let mut answer = paged(&shown.page);
            let (state, why) = match &shown.state {
                State::Loading => ("loading", None),
                State::Ready => ("ready", None),
                State::NotConnected(machine) => ("not_connected", Some(machine)),
                State::Failed(why) => ("failed", Some(why)),
            };
            (answer["state"], answer["why"]) = (state.into(), json!(why));
            answer["filter"] = shown.asked.filter.as_str().into();
            answer["count"] = shown.asked.count.into();
            answer["generation"] = shown.generation.into();
            say(&answers, id, answer);
        }
    });
    Some(list)
}

fn items_asked(asked: &Json) -> Asked {
    let size = |name: &str| asked[name].as_u64().and_then(|size| usize::try_from(size).ok());
    let from = if asked["end"] == true {
        From::End
    } else if let Some(line) = asked["line"].as_i64() {
        From::Around(Key::Number(line))
    } else if let Some(path) = asked["entry"].as_str() {
        let kind = Some(FileKind::File);
        From::Around(Key::File(FileRef { path: path.into(), kind, ..FileRef::default() }))
    } else {
        From::Index(size("index").unwrap_or_default())
    };
    let filter = asked["filter"].as_str().unwrap_or_default().to_string();
    let find = asked["find"].as_str().unwrap_or_default().to_string();
    Asked { filter, find, from, count: size("count").unwrap_or(10) }
}

fn paged(page: &Page) -> Json {
    json!({
        "total": page.total,
        "matching": page.matching,
        "from": page.from,
        "items": page.items.iter().map(Item::to_json).collect::<Vec<_>>(),
        "at": page.at.map(|at| (at.index, at.exact)),
    })
}

fn told(reported: Reported) -> Json {
    let Reported { start, batches, exit } = reported;
    let mut told = json!({});
    if let Some(start) = start {
        told["started"] = start.map_or_else(|why| failed(&why), |()| Json::Null);
    }
    let lines = batches.iter().flat_map(|batch| {
        let stream = batch.stream.map(|stream| format!("{stream:?}")).unwrap_or_default();
        let named = move |line| format!("{stream}: {}", String::from_utf8_lossy(line));
        batch.lines.iter().map(move |line| named(line))
    });
    told["lines"] = lines.collect::<Vec<_>>().into();
    told["dropped"] = batches.iter().map(|batch| batch.dropped).sum::<u64>().into();
    if let Some(SpawnExit { exit_code, signal, reason, error }) = exit {
        told["exit"] =
            json!({ "code": exit_code, "signal": signal, "reason": reason, "error": error });
    }
    told
}

fn exec(asked: &Json) -> Exec {
    Exec {
        argv: argv(asked),
        cwd: None,
        directory: None,
        env: BTreeMap::from([("GIVEN".to_string(), "by the test".to_string())]),
        stdin: asked["stdin"].as_str().unwrap_or_default().into(),
        pattern: asked["pattern"].as_str().map(str::to_string),
        timeout: Duration::from_millis(asked["timeout_ms"].as_u64().unwrap_or(30_000)),
        max_output_bytes: asked["max_output_bytes"]
            .as_u64()
            .and_then(|most| usize::try_from(most).ok())
            .unwrap_or(1 << 20),
        concurrency: 1,
        state_concurrency: None,
    }
}

fn ended(result: &ExecResult) -> Json {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if let Some(why) = &result.failure {
        return failed(why);
    }
    json!({ "done": {
        "code": result.exit_code,
        "signal": result.signal,
        "stdout": text(&result.stdout),
        "stderr": text(&result.stderr),
        "truncated": [result.stdout_truncated, result.stderr_truncated],
        "timed_out": result.timed_out,
        "matched": result.matched,
    } })
}

fn begin(shared: &Arc<Shared>, id: u64, asked: &Json, answers: &Arc<Mutex<UnixStream>>) -> Ticket {
    let text = |name: &str| asked[name].as_str().unwrap_or_default().to_string();
    let flag = |name: &str| asked[name].as_bool().unwrap_or_default();
    let file = file_of(asked);
    let (answers, told) = (Arc::clone(answers), Arc::clone(answers));
    let tell = move |result: Result<Json, IoFailure>| {
        let answer = result.map_or_else(|why| failed(&why), |done| json!({ "done": done }));
        say(&answers, id, answer);
    };
    let run = run(asked);
    match asked["call"].as_str() {
        Some("exec") => {
            let done = move |result| say(&told, id, ended(&result));
            shared.work.exec(&run, &file, exec(asked), Box::new(done))
        }
        Some("read") => {
            let most = asked["max_bytes"].as_u64().and_then(|most| usize::try_from(most).ok());
            let max_bytes = most.unwrap_or(usize::MAX);
            let done = move |read: Result<Vec<u8>, _>| {
                tell(read.map(|content| String::from_utf8_lossy(&content).into()));
            };
            shared.work.read(&run, &file, max_bytes, Box::new(done))
        }
        Some("write") => {
            let options = WriteFile {
                atomic: !flag("in_place"),
                append: flag("append"),
                create_parents: flag("create_parents"),
            };
            let done = move |written: Result<(), _>| tell(written.map(|()| Json::Null));
            let content = text("content").into_bytes();
            shared.work.write(&run, &file, content, options, Box::new(done))
        }
        Some("copy") => {
            let files = asked["files"].as_array().into_iter().flatten().map(file_of).collect();
            let done = move |copied: FilesCopied| {
                let mut answer = copied.failure.as_ref().map_or_else(|| json!({}), failed);
                let place = |file: &FileRef| json!({ "daemon": file.daemon, "path": file.path });
                answer["files"] = copied.files.iter().map(place).collect();
                say(&told, id, answer);
            };
            shared.work.copy(&run, files, file, Box::new(done))
        }
        Some("stat") => {
            let done = move |found: Result<Option<_>, _>| {
                tell(found.map(|found: Option<zeno_lua::host::FileStat>| {
                    found.map_or(Json::Null, |found| {
                        json!({
                            "kind": found.kind,
                            "size_bytes": found.size_bytes,
                            "modified_at_ms": found.modified_at_ms,
                        })
                    })
                }));
            };
            shared.work.stat(&run, &file, Box::new(done))
        }
        call => panic!("no such call: {call:?}"),
    }
}
