//! A list on any machine, for the code here that shows it.
//!
//! One thread follows each. When the machine goes away the list keeps the page it has and says so,
//! and asks for it again once the machine is back.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use prost::Message;
use zeno_core::diagnostics::poison;
use zeno_core::file_ref::{FileKind, FileRef};
use zeno_daemon_proto::work_answer::{Answer, ListShown};
use zeno_daemon_proto::work_request::{OpenList, Request};
use zeno_daemon_proto::{WorkAnswer, WorkList, WorkListAsk, WorkRequest, work_list, work_list_ask};
use zeno_lua::host::{FileList, IoFailure, Wake};
use zeno_rows::{Asked, At, From, Item, Key, ListSource, Page, Paged, Shown, State, Ticket};

use crate::clock;
use crate::session::Shared;
use crate::work::bell::Bell;
use crate::work::streams::{Cancel, Heard, Next, Stream};
use crate::work::{Held, Machine, REPEATS_WITHIN, Run, Work, call_within, failure, resolve};

/// How often a machine that is away is looked for.
const LOOKS_EVERY: Duration = Duration::from_secs(1);
/// The longest that a list waits before it tries a machine again that is linked and cannot be
/// connected to.
const TRIES_WITHIN: Duration = Duration::from_secs(30);
/// How often a directory of this machine is looked at while a window shows its list, and a file whose
/// lines are followed.
const DIRECTORY_EVERY: Duration = Duration::from_secs(1);
const FOLLOWED_EVERY: Duration = Duration::from_millis(250);
/// How many asks of the screen's are remembered until an answer says which of them it is to.
const SCREEN_ASKS: usize = 16;
/// How many reads beside the screen may wait at the other machine. The others wait here.
const READS_THERE: usize = 4;

impl Work {
    /// Lists a directory's entries or a file's lines, on its machine. `wake` is called when there
    /// is a newer [`Shown`], on a thread that must not be kept and with no lock held.
    ///
    /// A directory of this machine, and a file here whose lines are followed, are looked at on a
    /// clock. Any other list reads again only when it is told to [`reload`](ListSource::reload), or
    /// when its machine was away and is back. Err when it cannot even be asked for.
    pub(crate) fn open_list(
        &self,
        run: &Run,
        file: &FileRef,
        of: FileList,
        wake: Wake,
    ) -> Result<Arc<dyn ListSource>, IoFailure> {
        let bell = Arc::new(Bell::default());
        let closed = Arc::new(Cancel::telling(bell.ringer()));
        let held = self.hold(run, [Arc::clone(&closed)]).ok_or_else(failure::cancelled)?;
        let wanted = Arc::new(Wanted { state: Mutex::new(Asking::new()), bell, wake });
        let list = FarList { wanted: Arc::clone(&wanted), closed: Arc::clone(&closed) };
        let follower = Follower {
            shared: self.shared.clone(),
            file: file.clone(),
            of,
            wanted,
            closed,
            mark: Vec::new(),
            items: Vec::new(),
            daemon: Arc::default(),
            sent: Sent::default(),
            lost_at: None,
            _held: held,
        };
        std::thread::Builder::new()
            .name("work-list".into())
            .spawn(move || follower.follow())
            .map_err(IoFailure::from)?;
        Ok(Arc::new(list))
    }
}

#[derive(Debug)]
struct FarList {
    wanted: Arc<Wanted>,
    closed: Arc<Cancel>,
}

/// What the list's thread has to ask for, and what it heard.
struct Wanted {
    state: Mutex<Asking>,
    bell: Arc<Bell>,
    wake: Wake,
}

struct Asking {
    /// The number given last.
    last: u64,
    /// What the screen asked and has no answer to, oldest first, and last what it asked last.
    screen: VecDeque<(u64, Asked)>,
    reads: BTreeMap<u64, Read>,
    is_to_reload: bool,
    is_on_screen: bool,
    /// When it was last to be looked at. None for at once.
    looked_at: Option<Instant>,
    shown: Arc<Shown>,
}

struct Read {
    asked: Asked,
    done: Paged,
}

/// A read beside the screen. Dropping it stops the read.
struct Reading {
    wanted: Arc<Wanted>,
    number: u64,
}

impl Drop for Reading {
    fn drop(&mut self) {
        let read = self.wanted.lock().reads.remove(&self.number);
        drop(read);
    }
}

impl std::fmt::Debug for Wanted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Wanted").finish_non_exhaustive()
    }
}

impl Asking {
    fn new() -> Asking {
        let asked = Asked { filter: String::new(), from: From::Index(0), count: 0 };
        let shown = Shown { asked, state: State::Loading, page: Page::default(), generation: 0 };
        Asking {
            last: 0,
            screen: VecDeque::new(),
            reads: BTreeMap::new(),
            is_to_reload: false,
            is_on_screen: true,
            looked_at: None,
            shown: Arc::new(shown),
        }
    }

    /// How long until a list that is looked at so often is to be looked at next. None while nobody
    /// sees it.
    fn looks_in(&self, every: Duration) -> Option<Duration> {
        let is_seen = self.is_on_screen && !self.screen.is_empty();
        let since = self.looked_at.map_or(every, |at| at.elapsed());
        is_seen.then(|| every.saturating_sub(since))
    }

    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }
}

impl Wanted {
    fn lock(&self) -> MutexGuard<'_, Asking> {
        poison::lock(&self.state, "work.list")
    }

    /// Shows this instead, if it is anything else.
    fn show(&self, change: impl FnOnce(&Shown) -> Shown) {
        let shown = change(&self.lock().shown);
        if *self.lock().shown != shown {
            self.set(shown);
        }
    }

    fn set(&self, shown: Shown) {
        self.lock().shown = Arc::new(shown);
        (self.wake)();
    }

    fn fail_reads(&self, why: &str) {
        let reads = std::mem::take(&mut self.lock().reads);
        for read in reads.into_values() {
            (read.done)(Err(why.to_string()));
        }
    }
}

impl Drop for FarList {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

impl ListSource for FarList {
    fn ask(&self, asked: Asked) {
        let mut state = self.wanted.lock();
        if state.screen.back().is_some_and(|(_, last)| *last == asked) {
            return;
        }
        let number = state.next();
        state.screen.push_back((number, asked));
        if state.screen.len() > SCREEN_ASKS {
            state.screen.pop_front();
        }
        drop(state);
        self.wanted.bell.ring();
    }

    fn shown(&self) -> Arc<Shown> {
        Arc::clone(&self.wanted.lock().shown)
    }

    fn reload(&self) {
        self.wanted.lock().is_to_reload = true;
        self.wanted.bell.ring();
    }

    fn on_screen(&self, is_on_screen: bool) {
        let mut state = self.wanted.lock();
        if !std::mem::replace(&mut state.is_on_screen, is_on_screen) && is_on_screen {
            state.looked_at = None;
        }
        drop(state);
        self.wanted.bell.ring();
    }

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        let mut state = self.wanted.lock();
        let number = state.next();
        state.reads.insert(number, Read { asked, done });
        drop(state);
        self.wanted.bell.ring();
        Box::new(Reading { wanted: Arc::clone(&self.wanted), number })
    }
}

/// The thread that follows one list.
struct Follower {
    shared: Weak<Shared>,
    file: FileRef,
    of: FileList,
    wanted: Arc<Wanted>,
    closed: Arc<Cancel>,
    /// What tells the other daemon whether the lines are still the ones shown.
    mark: Vec<u8>,
    /// The items of the next answer, as far as they have come.
    items: Vec<u8>,
    /// The identity of the daemon that answers.
    daemon: Arc<str>,
    sent: Sent,
    lost_at: Option<Instant>,
    _held: Held,
}

/// What was asked on the stream there is now.
#[derive(Default)]
struct Sent {
    /// The last number that the screen asked with.
    screen: u64,
    /// The last number of a read beside it.
    read: u64,
    /// The reads that have no answer yet, those that nobody waits for any more among them.
    unanswered: BTreeSet<u64>,
}

/// Why a list has no stream any more.
enum Ended {
    /// The machine is away, for this reason, or its connection was lost.
    Away {
        machine: String,
        was_linked: bool,
    },
    Failed(String),
}

impl Follower {
    fn follow(mut self) {
        let mut tries = 0;
        while !self.closed.is_cancelled() {
            let Some(shared) = self.shared.upgrade() else { return };
            let connections = &shared.work.connections;
            let resumed_at = connections.resumed_at(&self.closed);
            let began = clock::machine_now();
            // A new stream reads anew, and a machine that is away is not asked again at once.
            self.wanted.lock().is_to_reload = false;
            let ended = self.once(&shared);
            if self.closed.is_cancelled() {
                break;
            }
            if connections.paused_since(resumed_at) {
                continue;
            }
            drop(shared);
            match ended {
                Ended::Failed(why) => {
                    let asked = self.asked_last();
                    self.wanted.show(|was| Shown {
                        asked: asked.unwrap_or_else(|| was.asked.clone()),
                        state: State::Failed(why.clone()),
                        page: Page::default(),
                        generation: was.generation,
                    });
                    self.wait(None, Some(&why));
                    (self.lost_at, tries) = (None, 0);
                }
                Ended::Away { machine, was_linked } => {
                    let had_stream = self.lost_at.is_none();
                    let lost_at = *self.lost_at.get_or_insert_with(clock::machine_now);
                    if had_stream {
                        tries = 0;
                    }
                    if had_stream && was_linked && began.elapsed() >= LOOKS_EVERY {
                        // The connection alone may be gone, and the next try makes another.
                        continue;
                    }
                    let error = format!("{machine} is not connected.");
                    self.wanted
                        .show(|was| Shown { state: State::NotConnected(machine), ..was.clone() });
                    let why = (lost_at.elapsed() >= REPEATS_WITHIN).then_some(error.as_str());
                    let backs_off = if was_linked { 1 << tries.min(5) } else { 1 };
                    tries += u32::from(was_linked);
                    self.wait(Some((LOOKS_EVERY * backs_off).min(TRIES_WITHIN)), why);
                }
            }
        }
        self.wanted.fail_reads("It was closed.");
    }

    fn asked_last(&self) -> Option<Asked> {
        self.wanted.lock().screen.back().map(|(_, asked)| asked.clone())
    }

    /// Waits for as long as this, or until the list is to be read again or closed. Reads fail with
    /// `why` meanwhile, if it is given.
    fn wait(&self, most: Option<Duration>, why: Option<&str>) {
        let since = clock::machine_now();
        let left = || most.map(|most| most.saturating_sub(since.elapsed()));
        loop {
            if let Some(why) = why {
                self.wanted.fail_reads(why);
            }
            if self.closed.is_cancelled()
                || self.wanted.lock().is_to_reload
                || left() == Some(Duration::ZERO)
            {
                return;
            }
            self.wanted.bell.wait(left());
        }
    }

    /// Follows the list on one connection.
    fn once(&mut self, shared: &Arc<Shared>) -> Ended {
        let away = |machine: &str, was_linked| Ended::Away { machine: machine.into(), was_linked };
        let Ok(machine) = resolve(shared, &self.file) else {
            return away(&self.file.machine, false);
        };
        let until = clock::machine_now() + call_within();
        let connections = &shared.work.connections;
        let connection = match connections.to(shared, &machine.link, until, &self.closed) {
            Ok(connection) => connection,
            Err(why) if why.reason == "unreachable" => {
                return away(&machine.name, shared.peers.minor_of(&machine.link).is_some());
            }
            Err(why) => return Ended::Failed(words(why)),
        };
        let asked = OpenList {
            path: self.file.path.clone(),
            lines: matches!(self.of, FileList::Lines { .. }),
            generation: self.wanted.lock().shown.generation,
            mark: self.mark.clone(),
        };
        let Some(stream) = connection.open(WorkRequest { request: Some(Request::OpenList(asked)) })
        else {
            return away(&machine.name, true);
        };
        stream.outlives_connection();
        stream.tell(self.wanted.bell.ringer());
        stream.end();
        self.daemon = Arc::clone(&connection.theirs().daemon);
        self.items.clear();
        self.sent = Sent::default();
        // A new stream begins with a look.
        self.wanted.lock().looked_at = Some(clock::machine_now());
        let looks_every = self.looks_every(&machine);
        loop {
            if let Some(ended) = self.hear(&stream, &machine) {
                return ended;
            }
            if self.closed.is_cancelled() {
                return away(&machine.name, true);
            }
            let looks_in = self.send(&stream, looks_every);
            self.wanted.bell.wait(looks_in);
        }
    }

    /// How often the file is looked at on a clock. None where the list waits to be told.
    fn looks_every(&self, machine: &Machine) -> Option<Duration> {
        let every = match self.of {
            FileList::Entries => DIRECTORY_EVERY,
            FileList::Lines { follow: true } => FOLLOWED_EVERY,
            FileList::Lines { follow: false } => return None,
        };
        machine.is_this().then_some(every)
    }

    /// Sends what was asked and has not been sent on this stream, and says how long until the file
    /// is to be looked at again.
    fn send(&mut self, stream: &Stream, looks_every: Option<Duration>) -> Option<Duration> {
        // Whoever reads a list that no window shows is to have what is there now.
        let reads_anew = !matches!(self.of, FileList::Lines { follow: false });
        let sent = &mut self.sent;
        let mut state = self.wanted.lock();
        let is_to_reload = std::mem::take(&mut state.is_to_reload);
        let looks_in = looks_every.and_then(|every| state.looks_in(every));
        let is_time = looks_in == Some(Duration::ZERO);
        if is_to_reload || is_time {
            state.looked_at = Some(clock::machine_now());
            let ask = WorkListAsk { reload: is_to_reload, on_clock: is_time, ..Default::default() };
            stream.ask(ask);
        }
        if let Some((number, asked)) =
            state.screen.back().filter(|(number, _)| *number > sent.screen)
        {
            stream.ask(to_wire(*number, asked, false));
            sent.screen = *number;
        }
        let more = READS_THERE - sent.unanswered.len();
        for (number, read) in state.reads.range(sent.read + 1..).take(more) {
            stream.ask(WorkListAsk { reload: reads_anew, ..to_wire(*number, &read.asked, true) });
            sent.read = *number;
            sent.unanswered.insert(*number);
        }
        looks_every.and_then(|every| state.looks_in(every))
    }

    /// Takes everything the other daemon said. None when more may come.
    fn hear(&mut self, stream: &Stream, machine: &Machine) -> Option<Ended> {
        loop {
            match stream.next(Some(clock::machine_now()), &Cancel::default()) {
                Next::Heard(Heard::Data(data)) => self.items.extend(data),
                Next::Heard(Heard::Answer(WorkAnswer { answer: Some(answer) })) => match answer {
                    Answer::ListShown(shown) => {
                        self.lost_at = None;
                        self.heard(*shown, machine);
                    }
                    Answer::Failure(why) => {
                        return Some(Ended::Failed(words(failure::from_wire(why))));
                    }
                    _ => {}
                },
                Next::Heard(_) => {}
                Next::TimedOut | Next::Cancelled => return None,
                Next::Closed(_) => {
                    return Some(Ended::Away { machine: machine.name.clone(), was_linked: true });
                }
            }
        }
    }

    fn heard(&mut self, shown: ListShown, machine: &Machine) {
        let items = WorkList::decode(std::mem::take(&mut self.items).as_slice());
        let items = items.unwrap_or_default().items;
        let number = shown.number;
        self.sent.unanswered.remove(&number);
        let failed = shown.failure.map(|why| words(failure::from_wire(why)));
        let size = |size| usize::try_from(size).unwrap_or(usize::MAX);
        let page = Page {
            total: size(shown.total),
            matching: size(shown.matching),
            from: size(shown.from),
            items: items.into_iter().map(|item| self.item(item, machine)).collect(),
            at: shown.at.map(|index| At { index: size(index), exact: shown.at_is_exact }),
        };
        let mut state = self.wanted.lock();
        if let Some(read) = state.reads.remove(&number) {
            drop(state);
            return (read.done)(failed.map_or(Ok(page), Err));
        }
        // It may be to a read that nobody waits for any more.
        let Some(at) = state.screen.iter().position(|(asked, _)| *asked == number) else { return };
        // Whatever the screen asked before it is not answered any more.
        state.screen.drain(..at);
        let asked = state.screen[0].1.clone();
        drop(state);
        if !shown.mark.is_empty() {
            self.mark = shown.mark;
        }
        let ready = if shown.ready { State::Ready } else { State::Loading };
        let state = failed.map_or(ready, State::Failed);
        // The other end sends only what is new. An entry whose size alone is new equals the old one.
        self.wanted.set(Shown { asked, state, page, generation: shown.generation });
    }

    fn item(&self, item: work_list::Item, machine: &Machine) -> Item {
        let work_list::Item { text, kind, size_bytes, modified_at_ms, number, cut } = item;
        if matches!(self.of, FileList::Lines { .. }) {
            return Item::Line { number, text, cut };
        }
        let kind = match kind.as_str() {
            "file" => FileKind::File,
            "directory" => FileKind::Directory,
            "symlink" => FileKind::Symlink,
            _ => FileKind::Other,
        };
        let path = Path::new(&self.file.path).join(&text);
        let file = FileRef {
            daemon: self.daemon.to_string(),
            machine: machine.name.clone(),
            path: path.to_string_lossy().into_owned(),
            kind: Some(kind),
            size_bytes,
        };
        Item::Entry { file, name: text, modified_at_ms }
    }
}

fn words(why: IoFailure) -> String {
    why.worded().error.unwrap_or_default()
}

fn to_wire(number: u64, asked: &Asked, beside_screen: bool) -> WorkListAsk {
    let from = match &asked.from {
        From::Index(index) => work_list_ask::From::Index(*index as u64),
        From::End => work_list_ask::From::End(true),
        From::Around(key) => work_list_ask::From::Around(match key {
            Key::Number(line) => work_list_ask::Key { line: *line, ..Default::default() },
            Key::File(file) => work_list_ask::Key {
                path: file.path.clone(),
                is_directory: file.kind == Some(FileKind::Directory),
                ..Default::default()
            },
            Key::Text(_) => work_list_ask::Key::default(),
        }),
    };
    WorkListAsk {
        number,
        filter: asked.filter.clone(),
        count: u32::try_from(asked.count).unwrap_or(u32::MAX),
        from: Some(from),
        beside_screen,
        reload: false,
        on_clock: false,
    }
}
