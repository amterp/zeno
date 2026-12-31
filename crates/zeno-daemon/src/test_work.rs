//! A socket through which a test asks a daemon for work on files, as a pane's code does from
//! inside it.
//!
//! Only in a debug build started with [`WANTED`] set.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value as Json, json};
use zeno_core::file_ref::FileRef;
use zeno_lua::host::{IoFailure, WriteFile};

use crate::session::Shared;
use crate::work::{Run, Ticket};

/// Set in the environment of a debug build's daemon that is to listen beside its own socket, at
/// that path with the ending `work`. A line written there is one call as JSON, and each line read
/// one answer.
const WANTED: &str = "ZENO_DAEMON_TEST_WORK";
/// How long a call on another machine may take, in milliseconds.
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
    for line in BufReader::new(client).lines().map_while(Result::ok) {
        let asked: Json = serde_json::from_str(&line).expect("a call as JSON");
        let id = asked["id"].as_u64().unwrap_or_default();
        match asked["call"].as_str() {
            Some("drop") => drop(tickets.remove(&id)),
            Some("end_run") => shared.work.end_run(&run(&asked)),
            _ => {
                tickets.insert(id, begin(shared, id, &asked, &answers));
            }
        }
    }
}

fn run(asked: &Json) -> Run {
    Run { owner: "test".into(), number: asked["run"].as_u64().unwrap_or_default() }
}

fn begin(shared: &Arc<Shared>, id: u64, asked: &Json, answers: &Arc<Mutex<UnixStream>>) -> Ticket {
    let text = |name: &str| asked[name].as_str().unwrap_or_default().to_string();
    let flag = |name: &str| asked[name].as_bool().unwrap_or_default();
    let file = FileRef {
        daemon: text("daemon"),
        machine: text("machine"),
        path: text("path"),
        ..FileRef::default()
    };
    let answers = Arc::clone(answers);
    let tell = move |result: Result<Json, IoFailure>| {
        let mut answer = match result {
            Ok(done) => json!({ "done": done }),
            Err(why) => json!({ "reason": why.reason, "error": why.error }),
        };
        answer["id"] = id.into();
        let mut answers = answers.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(answers, "{answer}");
    };
    let run = run(asked);
    match asked["call"].as_str() {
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
