//! Many streams over one connection between two daemons (`WorkFrame` in `zeno_daemon.proto`).
//!
//! Each piece of work has a stream of its own, and a slow one holds up no other: the writer takes
//! the streams in turn, a page at a time, and a stream whose reader is behind runs out of credit.
//! Credit for the whole connection comes back as soon as a page has arrived, so it limits what is
//! under way on the link and nothing else.
//!
//! One lock covers a connection. It is held to move frames between queues, never across a read, a
//! write or a call into anything else.

use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::net::Shutdown;
use std::ops::Bound::{Excluded, Included};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;
use zeno_daemon_proto::work_frame::Frame;
use zeno_daemon_proto::{
    WorkAnswer, WorkClose, WorkEnd, WorkFrame, WorkGoodbye, WorkListAsk, WorkRequest, connection,
};

use crate::clock;

/// The most data in one frame.
pub(crate) const PAGE_BYTES: usize = 32 << 10;
/// How much data a stream may send before its reader has taken any.
const STREAM_WINDOW_BYTES: usize = 256 << 10;
/// How many streams the other daemon may have open here.
const MAX_STREAMS: usize = 256;

/// One end of a connection.
#[derive(Debug, Clone)]
pub(crate) struct Connection {
    inner: Arc<Inner>,
}

/// How a connection is set up.
#[derive(Debug, Clone)]
pub(crate) struct Terms {
    /// Whether this end dialed.
    pub(crate) dialed: bool,
    /// How much data may be under way each way, on all streams together.
    pub(crate) window_bytes: usize,
    /// How long without a stream before this end closes it. None leaves that to the other.
    pub(crate) idle_after: Option<Duration>,
    pub(crate) theirs: Lifetime,
}

/// One lifetime of the daemon at the other end.
#[derive(Debug, Clone, Default)]
pub(crate) struct Lifetime {
    /// Its identity, whatever the one that this daemon expected there.
    pub(crate) daemon: Arc<str>,
    pub(crate) instance: u64,
    /// Whether it took over from an older daemon.
    pub(crate) took_over: bool,
}

/// Called when there may be something new, on a thread that must not be kept and with no lock
/// held.
#[derive(Clone)]
pub(crate) struct Listener(Arc<dyn Fn() + Send + Sync>);

impl Listener {
    pub(crate) fn new(listener: impl Fn() + Send + Sync + 'static) -> Listener {
        Listener(Arc::new(listener))
    }
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Listener")
    }
}

#[derive(Debug)]
struct Inner {
    terms: Terms,
    state: Mutex<State>,
    /// There may be something to write.
    to_write: Condvar,
    /// Something happened to a stream.
    changed: Condvar,
    shutter: UnixStream,
}

#[derive(Debug)]
struct State {
    streams: BTreeMap<u64, Held>,
    next: u64,
    /// The stream last written from, so that the next one has its turn.
    turn: u64,
    /// Written before anything of a stream's, in this order.
    first: VecDeque<WorkFrame>,
    /// A frame was taken to be written and has not been yet.
    writing: bool,
    window_bytes: usize,
    /// The last stream of this round. Those opened since have their turn in the next, so that new
    /// ones do not keep an earlier one waiting.
    round_through: u64,
    /// The last of the other end's streams taken here.
    taken_through: u64,
    /// Neither end opens another stream.
    leaving: bool,
    ended: Option<String>,
    used_at: Instant,
}

#[derive(Debug)]
struct Held {
    heard: VecDeque<Heard>,
    /// What has arrived and earned no credit yet.
    unread_bytes: usize,
    closed: Option<Closed>,
    sent: Sent,
    out: VecDeque<Frame>,
    out_bytes: usize,
    window_bytes: usize,
    /// How much of what was sent the other end has taken.
    taken_bytes: u64,
    /// The work goes on when the connection does not, so neither end waits for it to finish.
    outlives_connection: bool,
    listener: Option<Listener>,
    /// Nobody here holds the stream, and it goes once `out` is written.
    leaving: bool,
}

/// A socket whose reads wait in `poll`. On macOS a `recv` that begins just as either end shuts the
/// socket down can sleep for good (`docs/observations/macos-27.2.1.md`, section 8).
struct Woken(UnixStream);

impl Read for Woken {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let mut readable =
            libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd, valid for the call; -1 waits for as long as it takes.
        if unsafe { libc::poll(&raw mut readable, 1, -1) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        self.0.read(into)
    }
}

/// How much of what opens a stream was given to the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Nothing,
    /// The other end knows of the stream.
    Open,
    /// The other end may have acted on the request.
    WholeRequest,
}

#[derive(Debug)]
pub(crate) enum Heard {
    Data(Vec<u8>),
    End,
    Answer(WorkAnswer),
    ListAsk(WorkListAsk),
}

/// Why nothing more comes from a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Closed {
    /// The other end was leaving and never took it. It can be sent again on another connection.
    NotTaken,
    /// The other end closed it. `never_ran` when the request was not begun.
    Stopped { never_ran: bool },
    /// The connection ended. `never_ran` when the request cannot have been begun.
    Lost { never_ran: bool, why: String },
}

/// What [`Stream::next`] gives.
#[derive(Debug)]
pub(crate) enum Next {
    Heard(Heard),
    Closed(Closed),
    TimedOut,
    Cancelled,
}

/// Ends a wait on a stream from another thread.
#[derive(Debug, Default)]
pub(crate) struct Cancel {
    cancelled: AtomicBool,
    waiting_on: Mutex<Weak<Inner>>,
    listener: Option<Listener>,
}

impl Cancel {
    /// One that also tells `listener`.
    pub(crate) fn telling(listener: Listener) -> Cancel {
        Cancel { listener: Some(listener), ..Cancel::default() }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let waiting_on = poison::lock(&self.waiting_on, "work.cancel").upgrade();
        if let Some(inner) = waiting_on {
            // Between a waiter's look at the flag and its wait, only the lock keeps this from
            // being missed.
            drop(inner.lock());
            inner.changed.notify_all();
        }
        if let Some(Listener(tell)) = &self.listener {
            tell();
        }
    }
}

/// One piece of work, at either end. Dropping it has both ends forget it.
#[derive(Debug)]
pub(crate) struct Stream {
    id: u64,
    inner: Arc<Inner>,
}

impl Connection {
    /// Takes over a socket on which both ends have said hello, and starts writing to it. Nothing
    /// is read until [`read`](Self::read).
    pub(crate) fn over(socket: &UnixStream, terms: Terms) -> std::io::Result<Connection> {
        let writing = socket.try_clone()?;
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                streams: BTreeMap::new(),
                next: if terms.dialed { 1 } else { 2 },
                turn: 0,
                round_through: 0,
                first: VecDeque::new(),
                writing: false,
                window_bytes: terms.window_bytes,
                taken_through: 0,
                leaving: false,
                ended: None,
                used_at: clock::machine_now(),
            }),
            terms,
            to_write: Condvar::new(),
            changed: Condvar::new(),
            shutter: socket.try_clone()?,
        });
        let writer = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("work-write".into())
            .spawn(move || writer.write(writing))?;
        Ok(Connection { inner })
    }

    /// Reads until the connection ends, and says why it did. `serve` is given each stream the
    /// other end opens, on this thread, and must not wait.
    pub(crate) fn read(&self, socket: UnixStream, serve: &dyn Fn(Stream, WorkRequest)) -> String {
        let mut socket = Woken(socket);
        let why = loop {
            match connection::receive::<WorkFrame>(&mut socket) {
                Ok(Some(WorkFrame { stream, frame: Some(frame) })) => {
                    if let Err(why) = self.inner.received(stream, frame, serve) {
                        break why;
                    }
                }
                // A frame of a kind this daemon does not know.
                Ok(Some(WorkFrame { frame: None, .. })) => {}
                Ok(None) => break "the other daemon hung up".to_string(),
                Err(why) => break why,
            }
        };
        self.inner.end(&why);
        self.inner.lock().ended.clone().unwrap_or(why)
    }

    /// Opens a stream for `request`. None when the connection takes no more.
    pub(crate) fn open(&self, request: WorkRequest) -> Option<Stream> {
        let mut state = self.inner.lock();
        if state.leaving || state.ended.is_some() {
            return None;
        }
        let id = state.next;
        state.next += 2;
        let mut held = Held::new(Sent::Nothing);
        held.out.push_back(Frame::Open(request));
        state.streams.insert(id, held);
        drop(state);
        self.inner.to_write.notify_one();
        Some(Stream { id, inner: Arc::clone(&self.inner) })
    }

    pub(crate) fn takes_more(&self) -> bool {
        let state = self.inner.lock();
        !state.leaving && state.ended.is_none()
    }

    pub(crate) fn theirs(&self) -> &Lifetime {
        &self.inner.terms.theirs
    }

    pub(crate) fn is(&self, other: &Connection) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Opens and takes no more streams. What is under way goes on.
    pub(crate) fn say_goodbye(&self) {
        self.inner.lock().say_goodbye();
        self.inner.changed.notify_all();
        self.inner.to_write.notify_one();
    }

    /// Opens and takes no more streams, gives what either end may have begun `patience` to finish,
    /// and ends the connection.
    pub(crate) fn leave(&self, why: &str, patience: Duration) {
        let mut state = self.inner.lock();
        state.say_goodbye();
        self.inner.changed.notify_all();
        self.inner.to_write.notify_one();
        let begun = |(id, held): (&u64, &Held)| {
            held.closed.is_none()
                && !held.outlives_connection
                && (held.sent == Sent::WholeRequest || !self.inner.is_ours(*id))
        };
        let (state, _) = self
            .inner
            .changed
            .wait_timeout_while(state, patience, |state| {
                state.ended.is_none()
                    && (state.writing || !state.first.is_empty() || state.streams.iter().any(begun))
            })
            .unwrap_or_else(PoisonError::into_inner);
        drop(state);
        self.inner.end(why);
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        poison::lock(&self.state, "work.connection")
    }

    fn is_ours(&self, id: u64) -> bool {
        (id % 2 == 1) == self.terms.dialed
    }

    fn end(&self, why: &str) {
        let mut state = self.lock();
        if state.ended.is_some() {
            return;
        }
        state.ended = Some(why.to_string());
        for held in state.streams.values_mut() {
            held.out.clear();
            let never_ran = held.sent != Sent::WholeRequest;
            held.closed.get_or_insert_with(|| Closed::Lost { never_ran, why: why.to_string() });
        }
        state.streams.retain(|_, held| !held.leaving);
        let listeners = state.listeners();
        drop(state);
        let _ = self.shutter.shutdown(Shutdown::Both);
        self.changed.notify_all();
        self.to_write.notify_all();
        for Listener(tell) in listeners {
            tell();
        }
    }

    fn write(&self, mut socket: UnixStream) {
        while let Some(frame) = self.next_frame() {
            if let Err(error) = connection::send(&mut socket, &frame) {
                if let Some(Frame::End(_)) = frame.frame {
                    self.lock().did_not_commit(frame.stream);
                }
                self.end(&format!("the connection could not be written to: {error}"));
                return;
            }
            self.lock().writing = false;
            // Whoever waits for room, or for everything to have been written.
            self.changed.notify_all();
        }
    }

    /// Waits for the next frame to write. None once the connection has ended.
    fn next_frame(&self) -> Option<WorkFrame> {
        let mut state = self.lock();
        loop {
            if state.ended.is_some() {
                return None;
            }
            if let Some(frame) = state.take() {
                state.writing = true;
                return Some(frame);
            }
            let idle_for = state.used_at.elapsed();
            state = match self.terms.idle_after {
                Some(_) if !state.streams.is_empty() => self.wait_to_write(state, None),
                Some(_) if state.leaving => {
                    drop(state);
                    self.end("it was not used");
                    return None;
                }
                Some(after) if idle_for >= after => {
                    state.say_goodbye();
                    state
                }
                Some(after) => self.wait_to_write(state, Some(after.saturating_sub(idle_for))),
                None => self.wait_to_write(state, None),
            };
        }
    }

    fn wait_to_write<'a>(
        &self,
        state: MutexGuard<'a, State>,
        most: Option<Duration>,
    ) -> MutexGuard<'a, State> {
        match most {
            Some(most) => {
                self.to_write.wait_timeout(state, most).unwrap_or_else(PoisonError::into_inner).0
            }
            None => self.to_write.wait(state).unwrap_or_else(PoisonError::into_inner),
        }
    }

    fn received(
        self: &Arc<Self>,
        id: u64,
        frame: Frame,
        serve: &dyn Fn(Stream, WorkRequest),
    ) -> Result<(), String> {
        let mut state = self.lock();
        let mut listeners = Vec::new();
        match frame {
            Frame::Open(request) => {
                if self.is_ours(id) || id <= state.taken_through {
                    return Err(format!("the other daemon opened stream {id} out of turn"));
                }
                if state.leaving {
                    return Ok(());
                }
                state.taken_through = id;
                let theirs = state.streams.keys().filter(|id| !self.is_ours(**id)).count();
                if theirs >= MAX_STREAMS {
                    state.close(id, true);
                } else {
                    state.streams.insert(id, Held::new(Sent::Open));
                    drop(state);
                    serve(Stream { id, inner: Arc::clone(self) }, request);
                    state = self.lock();
                }
            }
            Frame::Data(data) => {
                state.credit(0, data.len());
                if let Some(held) = state.streams.get_mut(&id) {
                    held.unread_bytes += data.len();
                    if held.unread_bytes > STREAM_WINDOW_BYTES {
                        return Err(format!("the other daemon sent too much on stream {id}"));
                    }
                    held.heard.push_back(Heard::Data(data));
                }
            }
            Frame::CreditBytes(bytes) => {
                let window_bytes = if id == 0 {
                    Some(&mut state.window_bytes)
                } else {
                    state.streams.get_mut(&id).map(|held| {
                        held.taken_bytes += u64::from(bytes);
                        &mut held.window_bytes
                    })
                };
                if let Some(window_bytes) = window_bytes {
                    *window_bytes = window_bytes.saturating_add(bytes as usize);
                }
            }
            Frame::End(WorkEnd {}) => state.hear(id, Heard::End),
            Frame::Answer(answer) => state.hear(id, Heard::Answer(answer)),
            Frame::ListAsk(ask) => state.hear_ask(id, ask),
            Frame::Close(WorkClose { never_ran }) => {
                if let Some(held) = state.streams.get_mut(&id) {
                    held.out.clear();
                    held.closed.get_or_insert(Closed::Stopped { never_ran });
                    if held.leaving {
                        state.streams.remove(&id);
                    }
                }
            }
            Frame::Goodbye(WorkGoodbye { taken_through }) => {
                state.leaving = true;
                let not_taken = state
                    .streams
                    .iter_mut()
                    .filter(|(id, _)| self.is_ours(**id) && **id > taken_through);
                for (_, held) in not_taken {
                    held.out.clear();
                    held.closed.get_or_insert(Closed::NotTaken);
                }
                listeners = state.listeners();
            }
            Frame::Hello(_) => {}
        }
        if let Some(listener) = state.streams.get(&id).and_then(|held| held.listener.clone()) {
            listeners.push(listener);
        }
        drop(state);
        self.changed.notify_all();
        self.to_write.notify_one();
        for Listener(tell) in listeners {
            tell();
        }
        Ok(())
    }
}

impl State {
    fn listeners(&self) -> Vec<Listener> {
        self.streams.values().filter_map(|held| held.listener.clone()).collect()
    }

    /// The next frame that may be written, from each stream in turn.
    fn take(&mut self) -> Option<WorkFrame> {
        if let Some(frame) = self.first.pop_front() {
            return Some(frame);
        }
        let connection_window_bytes = self.window_bytes;
        // The other end takes streams in the order of their numbers.
        let opens_next =
            self.streams.iter().find(|(_, held)| held.sent == Sent::Nothing).map(|(id, _)| *id);
        let ready = |(id, held): &(&u64, &Held)| match held.out.front() {
            Some(Frame::Open(_)) => opens_next == Some(**id),
            Some(Frame::Data(_)) => held.window_bytes.min(connection_window_bytes) > 0,
            Some(_) => true,
            None => false,
        };
        let mut round = self.streams.range((Excluded(self.turn), Included(self.round_through)));
        let id = if let Some((id, _)) = round.find(ready) {
            *id
        } else {
            let id = *self.streams.iter().find(ready)?.0;
            self.round_through = *self.streams.last_key_value()?.0;
            id
        };
        self.turn = id;
        let held = self.streams.get_mut(&id)?;
        let mut frame = held.out.pop_front()?;
        match &mut frame {
            Frame::Data(data) => {
                let allowed = held.window_bytes.min(connection_window_bytes);
                if data.len() > allowed {
                    held.out.push_front(Frame::Data(data.split_off(allowed)));
                }
                held.out_bytes -= data.len();
                held.window_bytes -= data.len();
                self.window_bytes -= data.len();
            }
            Frame::Open(_) => held.sent = Sent::Open,
            Frame::End(_) => held.sent = Sent::WholeRequest,
            _ => {}
        }
        if held.leaving && held.out.is_empty() {
            self.forget(id);
        }
        Some(WorkFrame { stream: id, frame: Some(frame) })
    }

    fn hear(&mut self, id: u64, heard: Heard) {
        if let Some(held) = self.streams.get_mut(&id) {
            held.heard.push_back(heard);
        }
    }

    fn hear_ask(&mut self, id: u64, ask: WorkListAsk) {
        let Some(held) = self.streams.get_mut(&id) else { return };
        let last = match held.heard.back_mut() {
            Some(Heard::ListAsk(last)) => Some(last),
            _ => None,
        };
        let follows = following(last, ask);
        held.heard.extend(follows.map(Heard::ListAsk));
    }

    fn credit(&mut self, id: u64, bytes: usize) {
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.first.push_back(WorkFrame { stream: id, frame: Some(Frame::CreditBytes(bytes)) });
    }

    fn close(&mut self, id: u64, never_ran: bool) {
        let close = Frame::Close(WorkClose { never_ran });
        self.first.push_back(WorkFrame { stream: id, frame: Some(close) });
    }

    fn forget(&mut self, id: u64) {
        self.streams.remove(&id);
        self.used_at = clock::machine_now();
    }

    /// The end of the request on stream `id` was never whole on the connection.
    fn did_not_commit(&mut self, id: u64) {
        if let Some(held) = self.streams.get_mut(&id) {
            held.sent = Sent::Open;
        }
    }

    fn say_goodbye(&mut self) {
        if !self.leaving {
            self.leaving = true;
            for held in self.streams.values_mut().filter(|held| held.sent == Sent::Nothing) {
                held.out.clear();
                held.closed.get_or_insert(Closed::NotTaken);
            }
            let goodbye = Frame::Goodbye(WorkGoodbye { taken_through: self.taken_through });
            self.first.push_back(WorkFrame { stream: 0, frame: Some(goodbye) });
        }
    }
}

/// Puts an ask of the screen's in the place of the last one, which nobody has looked at yet and
/// needs no answer any more. Gives back an ask that has to follow the last one.
fn following(last: Option<&mut WorkListAsk>, mut ask: WorkListAsk) -> Option<WorkListAsk> {
    let Some(last) = last.filter(|last| !last.beside_screen && !ask.beside_screen) else {
        return Some(ask);
    };
    if ask.number == 0 {
        last.reload |= ask.reload;
        last.on_clock |= ask.on_clock;
    } else {
        ask.reload |= last.reload;
        ask.on_clock |= last.on_clock;
        *last = ask;
    }
    None
}

impl Held {
    fn new(sent: Sent) -> Held {
        Held {
            heard: VecDeque::new(),
            unread_bytes: 0,
            closed: None,
            sent,
            out: VecDeque::new(),
            out_bytes: 0,
            window_bytes: STREAM_WINDOW_BYTES,
            taken_bytes: 0,
            outlives_connection: false,
            listener: None,
            leaving: false,
        }
    }

    /// Whether the other end may have begun what was asked of it.
    fn may_have_run(&self) -> bool {
        let ruled_out = match &self.closed {
            None => false,
            Some(Closed::NotTaken) => true,
            Some(Closed::Stopped { never_ran } | Closed::Lost { never_ran, .. }) => *never_ran,
        };
        self.sent == Sent::WholeRequest && !ruled_out
    }
}

impl Stream {
    /// Sends data, waiting while the other end is too far behind to take more. Err once the stream
    /// is closed or `cancel` is, and then nothing more need be sent.
    pub(crate) fn send(
        &self,
        data: &[u8],
        until: Option<Instant>,
        cancel: &Cancel,
    ) -> Result<(), Next> {
        for page in data.chunks(PAGE_BYTES) {
            let ready = |held: &Held| held.closed.is_some() || held.out_bytes < STREAM_WINDOW_BYTES;
            let mut state = self.wait(until, cancel, ready)?;
            if let Some(held) = state.streams.get_mut(&self.id) {
                if let Some(closed) = &held.closed {
                    return Err(Next::Closed(closed.clone()));
                }
                held.out_bytes += page.len();
                held.out.push_back(Frame::Data(page.to_vec()));
            }
            drop(state);
            self.inner.to_write.notify_one();
        }
        Ok(())
    }

    /// Sends data without waiting. The caller sees to it that not too much is unsent.
    pub(crate) fn queue(&self, data: &[u8]) {
        for page in data.chunks(PAGE_BYTES) {
            self.push(Frame::Data(page.to_vec()));
        }
    }

    /// How much of the data sent here the other end has taken.
    pub(crate) fn taken_bytes(&self) -> u64 {
        self.held(|held| held.taken_bytes).unwrap_or_default()
    }

    /// Has `listener` told whenever the other end did something, or the connection ended.
    pub(crate) fn tell(&self, listener: Listener) {
        self.held(|held| held.listener = Some(listener));
    }

    /// Says that the work goes on when the connection does not.
    pub(crate) fn outlives_connection(&self) {
        self.held(|held| held.outlives_connection = true);
    }

    fn held<T>(&self, of: impl FnOnce(&mut Held) -> T) -> Option<T> {
        self.inner.lock().streams.get_mut(&self.id).map(of)
    }

    /// Says that the request is whole. The other end may act on it from here on.
    pub(crate) fn end(&self) {
        self.push(Frame::End(WorkEnd {}));
    }

    pub(crate) fn answer(&self, answer: WorkAnswer) {
        self.push(Frame::Answer(answer));
    }

    pub(crate) fn ask(&self, ask: WorkListAsk) {
        self.held(|held| {
            if held.closed.is_some() {
                return;
            }
            let last = match held.out.back_mut() {
                Some(Frame::ListAsk(last)) => Some(last),
                _ => None,
            };
            let follows = following(last, ask);
            held.out.extend(follows.map(Frame::ListAsk));
        });
        self.inner.to_write.notify_one();
    }

    fn push(&self, frame: Frame) {
        let mut state = self.inner.lock();
        if let Some(held) = state.streams.get_mut(&self.id).filter(|held| held.closed.is_none()) {
            if let Frame::Data(data) = &frame {
                held.out_bytes += data.len();
            }
            held.out.push_back(frame);
        }
        drop(state);
        self.inner.to_write.notify_one();
    }

    /// Waits for the next thing the other end says.
    pub(crate) fn next(&self, until: Option<Instant>, cancel: &Cancel) -> Next {
        let ready = |held: &Held| !held.heard.is_empty();
        let mut state = match self.wait(until, cancel, ready) {
            Ok(state) => state,
            Err(next) => return next,
        };
        let held = state.streams.get_mut(&self.id).expect("a held stream is there");
        let heard = held.heard.pop_front().expect("something was heard");
        if let Heard::Data(data) = &heard {
            held.unread_bytes -= data.len();
            if held.closed.is_none() {
                state.credit(self.id, data.len());
                self.inner.to_write.notify_one();
            }
        }
        Next::Heard(heard)
    }

    fn wait(
        &self,
        until: Option<Instant>,
        cancel: &Cancel,
        ready: impl Fn(&Held) -> bool,
    ) -> Result<MutexGuard<'_, State>, Next> {
        *poison::lock(&cancel.waiting_on, "work.cancel") = Arc::downgrade(&self.inner);
        let mut state = self.inner.lock();
        loop {
            if cancel.is_cancelled() {
                return Err(Next::Cancelled);
            }
            let held = &state.streams[&self.id];
            if ready(held) {
                return Ok(state);
            }
            if let Some(closed) = &held.closed {
                return Err(Next::Closed(closed.clone()));
            }
            let left = until.map(|until| until.saturating_duration_since(clock::machine_now()));
            state = match left {
                Some(Duration::ZERO) => return Err(Next::TimedOut),
                Some(left) => {
                    self.inner
                        .changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self.inner.changed.wait(state).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Has both ends forget the stream, and says whether the other end may have begun what was
    /// asked of it. When it says no, the other end never will.
    pub(crate) fn give_up(self) -> bool {
        self.forget(false)
    }

    /// How the stream was lost with its connection, unless `is_last` holds for the last thing heard
    /// on it, which may not have been taken yet.
    pub(crate) fn cut_short(&self, is_last: impl Fn(&Heard) -> bool) -> Option<Closed> {
        let cut_short = |held: &mut Held| {
            let closed =
                held.closed.clone().filter(|closed| !matches!(closed, Closed::Stopped { .. }));
            closed.filter(|_| !held.heard.back().is_some_and(is_last))
        };
        self.held(cut_short).flatten()
    }

    /// Whether something came that was not taken yet.
    pub(crate) fn has_unread(&self) -> bool {
        self.held(|held| !held.heard.is_empty()).unwrap_or_default()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.held(|held| held.closed.is_some()).unwrap_or(true)
    }

    /// Closes the stream once everything given to it has been written.
    pub(crate) fn finish(self) {
        let mut state = self.inner.lock();
        match state.streams.get_mut(&self.id) {
            Some(held) if held.closed.is_none() => {
                held.out.push_back(Frame::Close(WorkClose { never_ran: false }));
                held.leaving = true;
            }
            _ => state.forget(self.id),
        }
        drop(state);
        self.inner.changed.notify_all();
        self.inner.to_write.notify_one();
    }

    /// Closes the stream, saying that its request was not begun.
    pub(crate) fn refuse(self) {
        self.forget(true);
    }

    /// Whether the other end may have begun is found under the same lock as the end of the request
    /// is taken back, so that it cannot leave in between.
    fn forget(&self, never_ran: bool) -> bool {
        let mut state = self.inner.lock();
        let Some(held) = state.streams.get(&self.id).filter(|held| !held.leaving) else {
            return false;
        };
        let may_have_run = held.may_have_run();
        let says_so = held.sent != Sent::Nothing && held.closed.is_none();
        state.forget(self.id);
        if says_so {
            state.close(self.id, never_ran);
        }
        drop(state);
        self.inner.changed.notify_all();
        self.inner.to_write.notify_one();
        may_have_run
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.forget(false);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::thread;

    use zeno_daemon_proto::WorkDone;
    use zeno_daemon_proto::work_answer::Answer;
    use zeno_daemon_proto::work_request::{Request, RunProgram};

    use super::*;

    const SOON: Duration = Duration::from_secs(10);
    const LONG_BYTES: usize = 1 << 20;

    pub(in crate::work) struct End {
        connection: Connection,
        opened: Receiver<Stream>,
        ended: Receiver<String>,
    }

    fn end(socket: UnixStream, terms: Terms) -> End {
        let connection = Connection::over(&socket, terms).unwrap();
        let ((opens, opened), (ends, ended)) = (channel(), channel());
        let reading = connection.clone();
        thread::spawn(move || {
            let why = reading.read(socket, &|stream, _| opens.send(stream).unwrap());
            let _ = ends.send(why);
        });
        End { connection, opened, ended }
    }

    fn terms(dialed: bool, window_bytes: usize) -> Terms {
        Terms { dialed, window_bytes, idle_after: None, theirs: Lifetime::default() }
    }

    pub(in crate::work) fn ends(window_bytes: usize) -> (End, End) {
        let (near, far) = UnixStream::pair().unwrap();
        (end(near, terms(true, window_bytes)), end(far, terms(false, window_bytes)))
    }

    pub(in crate::work) fn soon() -> Instant {
        Instant::now() + SOON
    }

    pub(in crate::work) fn open(from: &End, to: &End) -> (Stream, Stream) {
        let asked = from.connection.open(WorkRequest::default()).expect("a stream");
        (asked, to.opened.recv_timeout(SOON).expect("the other end to take the stream"))
    }

    fn done() -> WorkAnswer {
        WorkAnswer { answer: Some(Answer::Done(WorkDone {})) }
    }

    /// Everything a stream says until its end or its answer.
    fn heard(stream: &Stream) -> Result<Vec<u8>, Next> {
        let mut data = Vec::new();
        loop {
            match stream.next(Some(soon()), &Cancel::default()) {
                Next::Heard(Heard::Data(page)) => data.extend(page),
                Next::Heard(Heard::End | Heard::Answer(_)) => return Ok(data),
                nothing => return Err(nothing),
            }
        }
    }

    fn closed(stream: &Stream) -> Closed {
        match heard(stream) {
            Err(Next::Closed(closed)) => closed,
            other => panic!("the stream went on: {other:?}"),
        }
    }

    fn long() -> Vec<u8> {
        (0..251).cycle().take(LONG_BYTES).collect()
    }

    #[test]
    fn more_than_either_window_crosses_whole_each_way_from_either_end() {
        let (near, far) = ends(PAGE_BYTES);
        for (from, to) in [(&near, &far), (&far, &near)] {
            let (asked, taken) = open(from, to);
            let doing = thread::spawn(move || {
                let request = heard(&taken).unwrap();
                taken.send(&request, Some(soon()), &Cancel::default()).unwrap();
                taken.answer(done());
                taken.finish();
            });
            asked.send(&long(), Some(soon()), &Cancel::default()).unwrap();
            asked.end();
            assert!(heard(&asked).unwrap() == long(), "what came back is not what was sent");
            assert!(asked.give_up());
            doing.join().unwrap();
        }
    }

    /// On the panes' own connection one page at a time is under way, so a stream that kept the
    /// connection's credit while nobody read it would stop every other.
    #[test]
    fn a_stream_that_nobody_reads_holds_up_no_other() {
        let (near, far) = ends(PAGE_BYTES);
        let (stalled, unread) = open(&near, &far);
        let cancel = Arc::new(Cancel::default());
        let cancelled = Arc::clone(&cancel);
        let sending = thread::spawn(move || stalled.send(&long(), None, &cancelled));
        for _ in 0..3 {
            let (asked, taken) = open(&near, &far);
            let asking = thread::spawn(move || {
                asked.send(&long(), Some(soon()), &Cancel::default()).unwrap();
                asked.end();
                asked
            });
            let request = heard(&taken).expect("the other stream's request");
            assert_eq!(request.len(), LONG_BYTES);
            asking.join().unwrap();
        }
        assert!(!sending.is_finished(), "the stalled stream sent past its window");
        cancel.cancel();
        assert!(matches!(sending.join().unwrap(), Err(Next::Cancelled)));
        drop(unread);
    }

    #[test]
    fn a_stream_closed_at_one_end_is_closed_at_the_other() {
        let (near, far) = ends(LONG_BYTES);
        let (asked, taken) = open(&near, &far);
        drop(taken);
        assert_eq!(closed(&asked), Closed::Stopped { never_ran: false });

        let (asked, taken) = open(&near, &far);
        taken.refuse();
        assert_eq!(closed(&asked), Closed::Stopped { never_ran: true });

        let (asked, taken) = open(&near, &far);
        drop(asked);
        assert_eq!(closed(&taken), Closed::Stopped { never_ran: false });
    }

    #[test]
    fn a_cut_says_whether_the_whole_request_had_left() {
        let (near, far) = ends(LONG_BYTES);
        let (partial, _first) = open(&near, &far);
        let (whole, second) = open(&near, &far);
        partial.send(b"some", Some(soon()), &Cancel::default()).unwrap();
        whole.end();
        heard(&second).expect("the end of the request");

        far.connection.leave("the test ended it", Duration::ZERO);
        assert!(matches!(closed(&partial), Closed::Lost { never_ran: true, .. }));
        assert!(!partial.give_up());
        assert!(matches!(closed(&whole), Closed::Lost { never_ran: false, .. }));
        assert!(whole.give_up());
        assert!(near.connection.open(WorkRequest::default()).is_none());
    }

    #[test]
    fn an_end_that_leaves_finishes_what_it_took_and_takes_no_more() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let taken = near.connection.open(WorkRequest::default()).unwrap();
        let not_taken = near.connection.open(WorkRequest::default()).unwrap();
        let mut say = |stream, frame| {
            connection::send(&mut far, &WorkFrame { stream, frame: Some(frame) }).unwrap();
        };
        say(0, Frame::Goodbye(WorkGoodbye { taken_through: 1 }));
        assert_eq!(closed(&not_taken), Closed::NotTaken);
        assert!(!near.connection.takes_more());

        say(1, Frame::Answer(done()));
        heard(&taken).expect("the answer of the stream it took");
    }

    /// Leaves a connection while the other end waits for an answer, which it then gets.
    fn leave_while_asked() -> (End, End) {
        let (near, far) = ends(LONG_BYTES);
        let (asked, taken) = open(&near, &far);
        asked.end();
        let leaving = far.connection.clone();
        let left = thread::spawn(move || leaving.leave("the test left", SOON));
        heard(&taken).unwrap();
        taken.answer(done());
        taken.finish();
        heard(&asked).expect("the answer, though the other end was leaving");
        left.join().unwrap();
        (near, far)
    }

    #[test]
    fn leaving_waits_for_what_the_other_end_asked() {
        let (near, _far) = leave_while_asked();
        near.ended.recv_timeout(SOON).expect("the connection to end");
    }

    /// The end comes just as each reader starts to wait again after a message.
    #[test]
    fn both_ends_hear_every_time_that_a_connection_ended() {
        for _ in 0..500 {
            let (near, far) = leave_while_asked();
            far.ended.recv_timeout(SOON).expect("the end that left to stop reading");
            near.ended.recv_timeout(SOON).expect("the other end to hear of it");
        }
    }

    #[test]
    fn a_connection_that_nobody_uses_is_closed_by_the_one_that_dialed() {
        let (near, far) = UnixStream::pair().unwrap();
        let idle_after = Some(Duration::from_millis(200));
        let near = end(near, Terms { idle_after, ..terms(true, LONG_BYTES) });
        let far = end(far, terms(false, LONG_BYTES));
        let (asked, taken) = open(&far, &near);
        assert!(near.ended.recv_timeout(Duration::from_millis(400)).is_err(), "it was in use");
        drop((asked, taken));
        assert_eq!(near.ended.recv_timeout(SOON).unwrap(), "it was not used");
        far.ended.recv_timeout(SOON).expect("the other end to hear of it");
    }

    #[test]
    fn a_wait_ends_when_it_is_cancelled_or_its_time_is_up() {
        let (near, far) = ends(LONG_BYTES);
        let (asked, _taken) = open(&near, &far);
        let at_once = Some(Instant::now() + Duration::from_millis(50));
        assert!(matches!(asked.next(at_once, &Cancel::default()), Next::TimedOut));

        let cancel = Arc::new(Cancel::default());
        let waiting = Arc::clone(&cancel);
        let waiter = thread::spawn(move || asked.next(Some(soon()), &waiting));
        thread::sleep(Duration::from_millis(50));
        cancel.cancel();
        assert!(matches!(waiter.join().unwrap(), Next::Cancelled));
    }

    /// A request too long for the socket to hold, so nothing after it is written until it is read.
    fn long_request() -> WorkRequest {
        let argv = vec!["x".repeat(8 << 20)];
        let program = RunProgram { argv, ..RunProgram::default() };
        WorkRequest { request: Some(Request::RunProgram(program)) }
    }

    /// Waits until the connection is busy writing the request on `stream`.
    fn is_being_sent(stream: &Stream) {
        while stream.held(|held| held.sent) == Some(Sent::Nothing) {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The streams and the kinds of the frames that arrive at `far`, until one is an end.
    fn frames_until_an_end(far: &mut UnixStream) -> Vec<(u64, &'static str)> {
        let mut frames = Vec::new();
        loop {
            let frame = connection::receive::<WorkFrame>(far).unwrap().expect("a frame");
            let kind = match frame.frame {
                Some(Frame::Open(_)) => "open",
                Some(Frame::End(_)) => "end",
                Some(Frame::Close(_)) => "close",
                other => panic!("unexpected: {other:?}"),
            };
            frames.push((frame.stream, kind));
            if kind == "end" {
                return frames;
            }
        }
    }

    #[test]
    fn a_request_dropped_before_it_was_sent_never_is() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let _sending = near.connection.open(long_request()).unwrap();
        for _ in 0..3 {
            let dropped = near.connection.open(long_request()).unwrap();
            dropped.end();
        }
        let wanted = near.connection.open(WorkRequest::default()).unwrap();
        wanted.end();
        assert_eq!(frames_until_an_end(&mut far), [(1, "open"), (9, "open"), (9, "end")]);
    }

    /// Code that types a filter asks faster than a slow link carries.
    #[test]
    fn of_the_asks_that_wait_only_the_last_is_kept_at_both_ends() {
        let ask = |number| {
            let is_look = number == 0;
            WorkListAsk { number, reload: is_look, on_clock: is_look, ..WorkListAsk::default() }
        };
        let asks = [1, 2, 0, 3, 4].map(ask);
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let list = near.connection.open(WorkRequest::default()).unwrap();
        connection::receive::<WorkFrame>(&mut far).unwrap().expect("the request");
        let sending = near.connection.open(long_request()).unwrap();
        is_being_sent(&sending);
        for ask in asks.clone() {
            list.ask(ask);
        }
        list.end();
        let sent = [(); 3].map(|()| connection::receive::<WorkFrame>(&mut far).unwrap().unwrap());
        let [Some(Frame::Open(_)), Some(Frame::ListAsk(sent)), Some(Frame::End(_))] =
            sent.map(|frame| frame.frame)
        else {
            panic!("something else was sent");
        };
        assert_eq!((sent.number, sent.reload, sent.on_clock), (4, true, true));

        for frame in asks.map(Frame::ListAsk).into_iter().chain([Frame::End(WorkEnd {})]) {
            connection::send(&mut far, &WorkFrame { stream: 1, frame: Some(frame) }).unwrap();
        }
        let has_all = |held: &mut Held| matches!(held.heard.back(), Some(Heard::End));
        while list.held(has_all) != Some(true) {
            thread::sleep(Duration::from_millis(5));
        }
        let Next::Heard(Heard::ListAsk(heard)) = list.next(Some(soon()), &Cancel::default()) else {
            panic!("no ask was heard");
        };
        assert_eq!((heard.number, heard.reload, heard.on_clock), (4, true, true));
        assert!(matches!(list.next(Some(soon()), &Cancel::default()), Next::Heard(Heard::End)));
    }

    #[test]
    fn a_request_has_its_turn_though_others_keep_coming() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let begun = near.connection.open(WorkRequest::default()).unwrap();
        connection::receive::<WorkFrame>(&mut far).unwrap().expect("the request");
        let sending = near.connection.open(long_request()).unwrap();
        is_being_sent(&sending);
        begun.end();
        let _next = near.connection.open(long_request()).unwrap();
        assert_eq!(frames_until_an_end(&mut far), [(3, "open"), (1, "end")]);
    }

    #[test]
    fn a_request_given_up_before_its_end_was_sent_never_runs() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let begun = near.connection.open(WorkRequest::default()).unwrap();
        connection::receive::<WorkFrame>(&mut far).unwrap().expect("the request");
        let sending = near.connection.open(long_request()).unwrap();
        is_being_sent(&sending);
        begun.end();
        sending.end();
        assert!(!begun.give_up());
        assert_eq!(frames_until_an_end(&mut far), [(3, "open"), (1, "close"), (3, "end")]);
        assert!(sending.give_up());
    }

    #[test]
    fn an_end_that_could_not_be_written_was_not_heard() {
        let (near, mut far) = UnixStream::pair().unwrap();
        // Nothing is read here, so that the failed write is what ends the connection.
        let near = Connection::over(&near, terms(true, LONG_BYTES)).unwrap();
        let asked = near.open(WorkRequest::default()).unwrap();
        connection::receive::<WorkFrame>(&mut far).unwrap().expect("the request");
        drop(far);
        asked.end();
        assert!(matches!(closed(&asked), Closed::Lost { .. }));
        assert!(!asked.give_up());
    }

    #[test]
    fn a_connection_is_unused_once_its_last_stream_is_finished() {
        let (near, far) = UnixStream::pair().unwrap();
        let idle_after = Some(Duration::from_millis(100));
        let near = end(near, Terms { idle_after, ..terms(true, LONG_BYTES) });
        let far = end(far, terms(false, LONG_BYTES));
        let (asked, taken) = open(&far, &near);
        drop(asked);
        closed(&taken);
        thread::sleep(Duration::from_millis(50));
        taken.answer(done());
        taken.finish();
        assert_eq!(near.ended.recv_timeout(SOON).unwrap(), "it was not used");
    }

    #[test]
    fn an_end_that_sends_past_its_credit_is_hung_up_on() {
        let (near, mut far) = UnixStream::pair().unwrap();
        let near = end(near, terms(true, LONG_BYTES));
        let _asked = near.connection.open(WorkRequest::default()).unwrap();
        for _ in 0..=STREAM_WINDOW_BYTES / PAGE_BYTES {
            let data = Some(Frame::Data(vec![0; PAGE_BYTES]));
            connection::send(&mut far, &WorkFrame { stream: 1, frame: data }).unwrap();
        }
        let why = near.ended.recv_timeout(SOON).expect("the connection to end");
        assert_eq!(why, "the other daemon sent too much on stream 1");
    }
}
