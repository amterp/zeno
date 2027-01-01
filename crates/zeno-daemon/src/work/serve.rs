//! Work this daemon does on its own machine for another daemon.
//!
//! Each piece has a thread of its own, which takes the whole request before it touches anything.
//! A request cut off on the way was therefore never begun.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use zeno_core::diagnostics::poison;
use zeno_daemon_proto::work_answer::{self, FileStatus, Found};
use zeno_daemon_proto::work_request::Request;
use zeno_daemon_proto::{WorkAnswer, WorkDone, WorkHello, WorkRequest};
use zeno_lua::host::{
    EXEC_WORKERS, FileStat, IoFailure, MAX_EXEC_STDIN_BYTES, MAX_FILE_BYTES, WriteFile,
};

use super::streams::{Cancel, Heard, Listener, Next, Stream};
use super::{copy, exec, failure};
use crate::plugins::files;
use crate::session::Shared;

/// How many more calls of each kind one daemon may have waiting than run.
const WAITING: usize = 64;

/// The calls that share one limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    File,
    Program,
    Copy,
}

impl Kind {
    /// How many run at once for one daemon.
    fn running(self) -> usize {
        match self {
            Kind::File | Kind::Copy => 4,
            Kind::Program => EXEC_WORKERS,
        }
    }

    fn largest_request_bytes(self) -> usize {
        match self {
            Kind::File => MAX_FILE_BYTES,
            Kind::Program => MAX_EXEC_STDIN_BYTES,
            Kind::Copy => 0,
        }
    }
}

/// Takes what one daemon asks for over one connection.
#[derive(Debug)]
pub(super) struct Desk {
    shared: Weak<Shared>,
    limits: Arc<Limits>,
    /// The identity of the daemon that asks.
    asker: Arc<str>,
    instance: u64,
}

impl Desk {
    pub(super) fn new(shared: &Arc<Shared>, machine: &str, theirs: &WorkHello) -> Desk {
        // Its identity rather than its connection, so that connecting again gains it nothing.
        let asker = if theirs.daemon.is_empty() { machine } else { &theirs.daemon };
        let asker = Arc::from(asker);
        shared.work.programs.claimed(&asker, theirs);
        Desk {
            shared: Arc::downgrade(shared),
            limits: Arc::clone(&shared.work.limits),
            asker,
            instance: theirs.instance,
        }
    }

    pub(super) fn serve(&self, stream: Stream, request: WorkRequest) {
        let Some(shared) = self.shared.upgrade() else { return stream.refuse() };
        let kind = match request.request {
            Some(Request::SpawnProgram(asked)) => {
                let instance = self.instance;
                return self.keep("work-program", stream, move |asker, stream| {
                    shared.work.programs.serve(&shared, asker, instance, &asked, stream);
                });
            }
            Some(Request::OpenList(asked)) => {
                return self.keep("work-list", stream, move |asker, stream| {
                    shared.work.lists.serve(asker, asked, stream);
                });
            }
            Some(Request::RunProgram(_)) => Kind::Program,
            Some(Request::CopyFiles(_)) => {
                // A connection that is to end would wait for all of the copy.
                stream.outlives_connection();
                Kind::Copy
            }
            _ => Kind::File,
        };
        let Some(place) = Place::take(&self.limits, &self.asker, kind) else {
            return answer(stream, &failed(IoFailure::new("far_limit")));
        };
        let thread = std::thread::Builder::new().name("work-serve".into());
        let started = super::start(thread, stream, move |stream| {
            carry_out(&shared, stream, request, &place);
        });
        if let Err((stream, _)) = started {
            stream.refuse();
        }
    }

    /// Does what goes on until its asker has had enough, so no connection waits for it to finish.
    fn keep(
        &self,
        name: &str,
        stream: Stream,
        serve: impl FnOnce(&Arc<str>, Stream) + Send + 'static,
    ) {
        stream.outlives_connection();
        let asker = Arc::clone(&self.asker);
        let thread = std::thread::Builder::new().name(name.into());
        let started = super::start(thread, stream, move |stream| {
            if let Ok(Some(_)) = request_of(&stream, 0) {
                serve(&asker, stream);
            }
        });
        if let Err((stream, _)) = started {
            stream.refuse();
        }
    }
}

/// Everything that came with a request, once the whole of it has arrived. None when it was cut
/// off.
fn request_of(stream: &Stream, most_bytes: usize) -> Result<Option<Vec<u8>>, IoFailure> {
    let nobody = Cancel::default();
    let mut content = Vec::new();
    loop {
        match stream.next(None, &nobody) {
            Next::Heard(Heard::Data(data)) if content.len() + data.len() > most_bytes => {
                return Err(IoFailure::new("too_large"));
            }
            Next::Heard(Heard::Data(data)) => content.extend(data),
            Next::Heard(Heard::End) => return Ok(Some(content)),
            _ => return Ok(None),
        }
    }
}

fn carry_out(shared: &Shared, stream: Stream, request: WorkRequest, place: &Place) {
    let content = match request_of(&stream, place.kind.largest_request_bytes()) {
        Ok(Some(content)) => content,
        Ok(None) => return,
        Err(why) => return answer(stream, &failed(why)),
    };
    let limits = Arc::clone(&place.limits);
    stream.tell(Listener::new(move || {
        // Between a waiter's look at its stream and its wait, only the lock keeps this from being
        // missed.
        drop(limits.lock());
        limits.freed.notify_all();
    }));
    let running = place.run(&|| stream.is_closed());
    // The one that asked may have stopped waiting while this did.
    if stream.is_closed() {
        return stream.refuse();
    }
    let (content, answered) = match request.request {
        Some(Request::RunProgram(asked)) => exec::serve(shared, &stream, asked, content)
            .unwrap_or_else(|why| (Vec::new(), failed(why))),
        Some(Request::CopyFiles(asked)) => {
            (Vec::new(), copy::serve(shared, &asked, &|| !stream.is_closed()))
        }
        request => done(request, &content, &|| !stream.is_closed()),
    };
    drop(running);
    if stream.send(&content, None, &Cancel::default()).is_ok() {
        answer(stream, &answered);
    }
}

pub(super) fn answer(stream: Stream, answered: &WorkAnswer) {
    stream.answer(answered.clone());
    stream.finish();
}

pub(super) fn failed(why: IoFailure) -> WorkAnswer {
    WorkAnswer { answer: Some(work_answer::Answer::Failure(failure::to_wire(why))) }
}

/// Does what was asked. Gives the content to send back and the answer that follows it.
fn done(
    request: Option<Request>,
    content: &[u8],
    still_wanted: &dyn Fn() -> bool,
) -> (Vec<u8>, WorkAnswer) {
    let home = home();
    let nothing = Vec::new;
    let done = || WorkAnswer { answer: Some(work_answer::Answer::Done(WorkDone {})) };
    let result = match request {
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
            files::write(&asked.path, &home, content, options, still_wanted)
                .map(|()| (nothing(), done()))
        }
        Some(Request::StatFile(asked)) => files::stat(&asked.path, &home).map(|found| {
            let status =
                work_answer::Answer::FileStatus(FileStatus { found: found.as_ref().map(to_wire) });
            (nothing(), WorkAnswer { answer: Some(status) })
        }),
        // The first four were taken out before.
        Some(
            Request::RunProgram(_)
            | Request::SpawnProgram(_)
            | Request::OpenList(_)
            | Request::CopyFiles(_),
        )
        | None => {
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
    askers: Mutex<HashMap<(Arc<str>, Kind), Load>>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct Load {
    /// Every call that has a place, the running ones included.
    taken: usize,
    running: usize,
    /// The number of the place taken last.
    last: u64,
    /// The places of those that wait for their turn, which comes in the order they were taken.
    waiting: BTreeSet<u64>,
}

impl Limits {
    fn lock(&self) -> MutexGuard<'_, HashMap<(Arc<str>, Kind), Load>> {
        poison::lock(&self.askers, "work.limits")
    }
}

/// A call's place among those of its kind for the daemon that asked.
#[derive(Debug)]
struct Place {
    limits: Arc<Limits>,
    asker: Arc<str>,
    kind: Kind,
    number: u64,
}

impl Place {
    fn take(limits: &Arc<Limits>, asker: &Arc<str>, kind: Kind) -> Option<Place> {
        let mut askers = limits.lock();
        let load = askers.entry((Arc::clone(asker), kind)).or_default();
        if load.taken >= kind.running() + WAITING {
            return None;
        }
        load.taken += 1;
        load.last += 1;
        let number = load.last;
        Some(Place { limits: Arc::clone(limits), asker: Arc::clone(asker), kind, number })
    }

    fn key(&self) -> (Arc<str>, Kind) {
        (Arc::clone(&self.asker), self.kind)
    }

    /// Waits for its turn to run, or until `given_up`, which `Limits::freed` has to be told of.
    fn run(&self, given_up: &dyn Fn() -> bool) -> Turn<'_> {
        let key = self.key();
        let mut askers = self.limits.lock();
        askers.entry(key.clone()).or_default().waiting.insert(self.number);
        let waits = |askers: &mut HashMap<_, Load>| {
            let load = askers.entry(key.clone()).or_default();
            let is_next = load.waiting.first() == Some(&self.number);
            let has_turn = is_next && load.running < self.kind.running();
            !has_turn && !given_up()
        };
        let mut askers =
            self.limits.freed.wait_while(askers, waits).unwrap_or_else(PoisonError::into_inner);
        let load = askers.entry(key).or_default();
        load.waiting.remove(&self.number);
        load.running += 1;
        drop(askers);
        // The one behind it may have room too.
        self.limits.freed.notify_all();
        Turn(self)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut askers = self.limits.lock();
        let key = self.key();
        if let Some(load) = askers.get_mut(&key) {
            load.taken -= 1;
            if load.taken == 0 {
                askers.remove(&key);
            }
        }
    }
}

struct Turn<'a>(&'a Place);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Some(load) = self.0.limits.lock().get_mut(&self.0.key()) {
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
    fn a_daemon_runs_four_file_calls_at_once_and_has_64_more_waiting() {
        let limits = Arc::new(Limits::default());
        let (one, other) = (Arc::from("one"), Arc::from("other"));
        let mut places: Vec<_> =
            std::iter::from_fn(|| Place::take(&limits, &one, Kind::File)).take(100).collect();
        assert_eq!(places.len(), 4 + WAITING);
        for (asker, kind) in [(&other, Kind::File), (&one, Kind::Program)] {
            assert!(Place::take(&limits, asker, kind).is_some(), "{asker} has none for {kind:?}");
        }

        let waiting = places.pop().unwrap();
        let given_up = places.pop().unwrap();
        let running: Vec<_> = places[..4].iter().map(|place| place.run(&|| false)).collect();
        let (began, begins) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            drop(waiting.run(&|| false));
            began.send(()).unwrap();
        });
        assert!(begins.recv_timeout(Duration::from_millis(100)).is_err(), "a fifth call ran");
        drop(given_up.run(&|| true));
        drop(running);
        begins.recv_timeout(Duration::from_secs(10)).expect("the waiting call to run");
        waiter.join().unwrap();
        drop((places, given_up));
        assert!(limits.lock().is_empty());
    }
}
