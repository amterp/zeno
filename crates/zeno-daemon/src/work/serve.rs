//! Work this daemon does on its own machine for another daemon.
//!
//! Each piece has a thread of its own, which takes the whole request before it touches anything.
//! A request cut off on the way was therefore never begun.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use zeno_core::diagnostics::poison;
use zeno_daemon_proto::work_answer::{self, FileStatus, Found};
use zeno_daemon_proto::{WorkAnswer, WorkDone, WorkHello, WorkRequest, work_request};
use zeno_lua::host::{FileStat, IoFailure, MAX_FILE_BYTES, WriteFile};

use super::failure;
use super::streams::{Cancel, Heard, Next, Stream};
use crate::plugins::files;
use crate::session::Shared;

/// How many file calls run at once for one daemon.
const RUNNING: usize = 4;
/// How many more it may have waiting.
const WAITING: usize = 64;

/// Takes what one daemon asks for over one connection.
#[derive(Debug)]
pub(super) struct Desk {
    limits: Arc<Limits>,
    /// The identity of the daemon that asks.
    asker: Arc<str>,
}

impl Desk {
    pub(super) fn new(shared: &Shared, machine: &str, theirs: &WorkHello) -> Desk {
        // Its identity rather than its connection, so that connecting again gains it nothing.
        let asker = if theirs.daemon.is_empty() { machine } else { &theirs.daemon };
        Desk { limits: Arc::clone(&shared.work.limits), asker: Arc::from(asker) }
    }

    pub(super) fn serve(&self, stream: Stream, request: WorkRequest) {
        let Some(place) = Place::take(&self.limits, &self.asker) else {
            return answer(stream, &failed(IoFailure::new("far_limit")));
        };
        let thread = std::thread::Builder::new().name("work-serve".into());
        let started = super::start(thread, stream, move |stream| {
            carry_out(stream, request, &place);
        });
        if let Err((stream, _)) = started {
            stream.refuse();
        }
    }
}

fn carry_out(stream: Stream, request: WorkRequest, place: &Place) {
    let nobody = Cancel::default();
    let mut content = Vec::new();
    loop {
        match stream.next(None, &nobody) {
            Next::Heard(Heard::Data(data)) if content.len() + data.len() > MAX_FILE_BYTES => {
                return answer(stream, &failed(IoFailure::new("too_large")));
            }
            Next::Heard(Heard::Data(data)) => content.extend(data),
            Next::Heard(Heard::End) => break,
            _ => return,
        }
    }
    let running = place.run();
    // The one that asked may have stopped waiting while this did.
    if stream.is_closed() {
        return stream.refuse();
    }
    let (content, answered) = done(request, &content);
    drop(running);
    if stream.send(&content, None, &nobody).is_ok() {
        answer(stream, &answered);
    }
}

fn answer(stream: Stream, answered: &WorkAnswer) {
    stream.answer(answered.clone());
    stream.finish();
}

fn failed(why: IoFailure) -> WorkAnswer {
    WorkAnswer { answer: Some(work_answer::Answer::Failure(failure::to_wire(why))) }
}

/// Does what was asked. Gives the content to send back and the answer that follows it.
fn done(request: WorkRequest, content: &[u8]) -> (Vec<u8>, WorkAnswer) {
    use work_request::Request;

    let home = home();
    let nothing = Vec::new;
    let done = || WorkAnswer { answer: Some(work_answer::Answer::Done(WorkDone {})) };
    let result = match request.request {
        Some(Request::ReadFile(asked)) => {
            let max_bytes = usize::try_from(asked.max_bytes).unwrap_or(usize::MAX);
            files::read(&asked.path, &home, max_bytes).map(|content| (content, done()))
        }
        Some(Request::WriteFile(asked)) => {
            let options = WriteFile {
                atomic: asked.atomic,
                append: asked.append,
                create_parents: asked.create_parents,
            };
            files::write(&asked.path, &home, content, options).map(|()| (nothing(), done()))
        }
        Some(Request::StatFile(asked)) => files::stat(&asked.path, &home).map(|found| {
            let status =
                work_answer::Answer::FileStatus(FileStatus { found: found.as_ref().map(to_wire) });
            (nothing(), WorkAnswer { answer: Some(status) })
        }),
        None => {
            let error = "This Zeno is too old to do that.".to_string();
            Err(failure::said("io_error", error))
        }
    };
    result.unwrap_or_else(|why| (nothing(), failed(why)))
}

fn to_wire(found: &FileStat) -> Found {
    Found {
        kind: found.kind.to_string(),
        size_bytes: found.size_bytes,
        modified_at_ms: found.modified_at_ms,
    }
}

pub(super) fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// How much each daemon that asks has under way here.
#[derive(Debug, Default)]
pub(super) struct Limits {
    askers: Mutex<HashMap<Arc<str>, Load>>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct Load {
    /// Every call that has a place, the running ones included.
    taken: usize,
    running: usize,
}

impl Limits {
    fn lock(&self) -> MutexGuard<'_, HashMap<Arc<str>, Load>> {
        poison::lock(&self.askers, "work.limits")
    }
}

/// A file call's place among those of the daemon that asked for it.
#[derive(Debug)]
struct Place {
    limits: Arc<Limits>,
    asker: Arc<str>,
}

impl Place {
    fn take(limits: &Arc<Limits>, asker: &Arc<str>) -> Option<Place> {
        let mut askers = limits.lock();
        let load = askers.entry(Arc::clone(asker)).or_default();
        if load.taken >= RUNNING + WAITING {
            return None;
        }
        load.taken += 1;
        Some(Place { limits: Arc::clone(limits), asker: Arc::clone(asker) })
    }

    /// Waits for its turn to run.
    fn run(&self) -> Turn<'_> {
        let full = |askers: &mut HashMap<Arc<str>, Load>| {
            askers.get(&self.asker).is_some_and(|load| load.running >= RUNNING)
        };
        let mut askers = self
            .limits
            .freed
            .wait_while(self.limits.lock(), full)
            .unwrap_or_else(PoisonError::into_inner);
        askers.entry(Arc::clone(&self.asker)).or_default().running += 1;
        Turn(self)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut askers = self.limits.lock();
        if let Some(load) = askers.get_mut(&self.asker) {
            load.taken -= 1;
            if load.taken == 0 {
                askers.remove(&self.asker);
            }
        }
    }
}

struct Turn<'a>(&'a Place);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Some(load) = self.0.limits.lock().get_mut(&self.0.asker) {
            load.running -= 1;
        }
        self.0.limits.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_daemon_runs_four_calls_at_once_and_has_64_more_waiting() {
        let limits = Arc::new(Limits::default());
        let (one, other) = (Arc::from("one"), Arc::from("other"));
        let mut places: Vec<_> =
            std::iter::from_fn(|| Place::take(&limits, &one)).take(100).collect();
        assert_eq!(places.len(), RUNNING + WAITING);
        assert!(Place::take(&limits, &other).is_some(), "another daemon has places of its own");

        let waiting = places.pop().unwrap();
        let running: Vec<_> = places[..RUNNING].iter().map(Place::run).collect();
        let (began, begins) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            drop(waiting.run());
            began.send(()).unwrap();
        });
        assert!(begins.recv_timeout(Duration::from_millis(100)).is_err(), "a fifth call ran");
        drop(running);
        begins.recv_timeout(Duration::from_secs(10)).expect("the waiting call to run");
        waiter.join().unwrap();
        drop(places);
        assert!(limits.lock().is_empty());
    }
}
