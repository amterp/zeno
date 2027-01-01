//! The input connection: keystrokes, clicks, pastes and sends for every pane on one daemon.
//!
//! Events never hold up their caller (MIP-3, section 9; Fencil:
//! daemon-protocol-and-versioning). They queue for
//! a writer thread, and when the queue is full an event is dropped rather than waited for: the
//! daemon drains this connection into each pane's own queue, so a full one here means the daemon
//! itself is stalled, and a window that froze with it would be worse than lost keystrokes.

use std::collections::HashMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use prost::Message;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::input::NotSent;
use zeno_daemon_proto::connection::{self, HandshakeError, LARGEST_MESSAGE};
use zeno_daemon_proto::{self as proto, ConnectionKind, input_event};

/// Events waiting for the writer. Far more than a person types or a program sends between two
/// writes, so a full queue means the daemon stopped reading.
const QUEUE: usize = 1024;

/// Bytes waiting for the writer, since a thousand queued pastes could otherwise hold a great
/// deal of memory. An event that finds the queue empty is taken whatever its size, so this
/// bounds what piles up behind a stalled daemon, never how large one paste may be.
const QUEUED_BYTES: usize = 4 << 20;

/// How long the writer has to send what is queued for a daemon that has ended its side.
const LAST_WRITES: Duration = Duration::from_secs(1);

/// Called once when a reader or writer discovers that the daemon closed the input connection.
pub type OnClosed = Box<dyn Fn() + Send + Sync>;
pub(crate) type OnWritten = Box<dyn Fn(proto::InputWritten) + Send>;

type PendingAnswers = Arc<Mutex<Option<HashMap<u64, SyncSender<proto::Answer>>>>>;

/// A send already queued for the daemon. Dropping it stops waiting for its answer.
#[derive(Debug)]
pub struct PendingSend {
    request_id: u64,
    receiver: Receiver<proto::Answer>,
    answers: PendingAnswers,
}

impl PendingSend {
    pub fn wait(self, within: Duration) -> Result<proto::Answer, mpsc::RecvTimeoutError> {
        self.receiver.recv_timeout(within)
    }
}

impl Drop for PendingSend {
    fn drop(&mut self) {
        if let Some(answers) = poison::lock(&self.answers, "input answers").as_mut() {
            answers.remove(&self.request_id);
        }
    }
}

/// An open input connection. Dropping it hangs up at once, dropping whatever is still queued, unless
/// the daemon ended its side first: then what is queued is sent.
pub struct Input {
    /// Nothing once the daemon ended its side: the writer sends what was taken before, and ends.
    events: Arc<Mutex<Option<SyncSender<proto::InputEvent>>>>,
    /// Disconnected once the writer has ended. Gone once somebody waits for that.
    writer_ended: Option<Receiver<()>>,
    /// Set while events are being dropped, so a stall is reported once rather than per event.
    dropping: AtomicBool,
    /// Cleared by the first thread to observe the connection closing.
    open: Arc<AtomicBool>,
    on_closed: Arc<OnClosed>,
    /// The encoded size of what is queued, which the writer lowers as it writes.
    queued: Arc<AtomicUsize>,
    /// Set when the daemon ended its side, and the writer is left to send what is queued.
    finishing: Arc<AtomicBool>,
    /// Shut down on drop, so a writer blocked on a daemon that stopped reading ends too.
    socket: UnixStream,
    instance: u64,
    legacy_receipts: Option<OnWritten>,
    next_request: AtomicU64,
    answers: PendingAnswers,
}

impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input").field("instance", &self.instance).finish_non_exhaustive()
    }
}

impl Input {
    /// Dials `socket` and opens an input connection. `client` says who is asking.
    pub fn open(socket: &Path, client: &str, on_closed: OnClosed) -> Result<Input, HandshakeError> {
        Self::connect(socket, client, on_closed, None)
    }

    pub(crate) fn open_watched(
        socket: &Path,
        client: &str,
        on_closed: OnClosed,
        on_written: OnWritten,
    ) -> Result<Input, HandshakeError> {
        Self::connect(socket, client, on_closed, Some(on_written))
    }

    fn connect(
        socket: &Path,
        client: &str,
        on_closed: OnClosed,
        on_written: Option<OnWritten>,
    ) -> Result<Input, HandshakeError> {
        let (stream, welcome) = crate::dial(socket, ConnectionKind::Input, client)?;
        let connect = || {
            let mut input = Input::over(stream, welcome.instance, on_closed)?;
            if let Some(on_written) = on_written {
                let minor = welcome.protocol.unwrap_or_default().minor;
                if minor >= proto::version::INPUT_WRITTEN {
                    if minor >= proto::version::INPUT_SEND_ANSWERS {
                        *poison::lock(&input.answers, "input answers") = Some(HashMap::new());
                    }
                    input.hear_written(on_written)?;
                } else {
                    input.legacy_receipts = Some(on_written);
                }
            }
            Ok(input)
        };
        connect().map_err(|error: std::io::Error| HandshakeError::Unreachable(error.to_string()))
    }

    /// Reads what the daemon says of the input, until it ends its side. A daemon that has handed
    /// its panes over does, and reads on until this hangs up too.
    fn hear_written(&mut self, on_written: OnWritten) -> std::io::Result<()> {
        let answers = Arc::clone(&self.answers);
        let open = Arc::clone(&self.open);
        let on_closed = Arc::clone(&self.on_closed);
        let finishing = Arc::clone(&self.finishing);
        let events = Arc::clone(&self.events);
        let writer_ended = self.writer_ended.take();
        let mut stream = self.socket.try_clone()?;
        std::thread::Builder::new().name("zeno-daemon-input-receipts".into()).spawn(move || {
            let ended = loop {
                let written = match connection::receive::<proto::InputWritten>(&mut stream) {
                    Ok(Some(written)) => written,
                    Ok(None) => break true,
                    Err(_) => break false,
                };
                if let Some(answer) = written.send_answer {
                    let waiting = poison::lock(&answers, "input answers")
                        .as_mut()
                        .and_then(|pending| pending.remove(&answer.id));
                    if let Some(waiting) = waiting {
                        let _ = waiting.try_send(answer);
                    }
                } else {
                    on_written(written);
                }
            };
            poison::lock(&answers, "input answers").take();
            let was_open = open.swap(false, Ordering::Relaxed);
            let finishes = was_open && ended;
            if finishes {
                finishing.store(true, Ordering::Relaxed);
                poison::lock(&events, "daemon.input.events").take();
            } else {
                hang_up(&stream);
            }
            if was_open {
                on_closed();
            }
            if finishes {
                if let Some(writer_ended) = writer_ended {
                    let _ = writer_ended.recv_timeout(LAST_WRITES);
                }
                hang_up(&stream);
            }
        })?;
        Ok(())
    }

    fn over(stream: UnixStream, instance: u64, on_closed: OnClosed) -> std::io::Result<Input> {
        let (events, waiting) = mpsc::sync_channel(QUEUE);
        let open = Arc::new(AtomicBool::new(true));
        let on_closed = Arc::new(on_closed);
        let queued = Arc::new(AtomicUsize::new(0));
        let socket = stream.try_clone()?;
        let finishing = Arc::new(AtomicBool::new(false));
        let (until_writer_ends, writer_ended) = mpsc::channel();
        let writer = Writer {
            _until_it_ends: until_writer_ends,
            open: Arc::clone(&open),
            finishing: Arc::clone(&finishing),
            queued: Arc::clone(&queued),
            on_closed: Arc::clone(&on_closed),
        };
        std::thread::Builder::new()
            .name("zeno-daemon-input-writer".into())
            .spawn(move || writer.write(stream, &waiting))?;
        Ok(Input {
            events: Arc::new(Mutex::new(Some(events))),
            writer_ended: Some(writer_ended),
            dropping: AtomicBool::new(false),
            open,
            on_closed,
            queued,
            finishing,
            socket,
            instance,
            legacy_receipts: None,
            next_request: AtomicU64::new(1),
            answers: Arc::default(),
        })
    }

    /// The daemon run this is open to.
    pub(crate) fn instance(&self) -> u64 {
        self.instance
    }

    /// Queues `event` for the daemon. Never blocks: an event that finds the queue full, or the
    /// connection gone, is dropped, and so is one the daemon could not read in one message.
    pub fn send(&self, mut event: proto::InputEvent) -> Result<(), NotSent> {
        let queued_for_legacy_daemon = self.legacy_receipts.as_ref().and_then(|_| {
            event.sent_at_ns.take().map(|sent_at_ns| proto::InputWritten {
                pane: event.pane.clone(),
                sent_at_ns,
                send_answer: None,
            })
        });
        let size = event.encoded_len();
        let limit = LARGEST_MESSAGE as usize;
        if size > limit {
            return Err(NotSent::TooLarge { bytes: size, limit });
        }
        let events = poison::lock(&self.events, "daemon.input.events");
        let Some(events) = events.as_ref() else { return Err(NotSent::NotConnected) };
        let before = self.queued.fetch_add(size, Ordering::Relaxed);
        let sent = if before > 0 && before + size > QUEUED_BYTES {
            Err(TrySendError::Full(event))
        } else {
            events.try_send(event)
        };
        if sent.is_err() {
            self.queued.fetch_sub(size, Ordering::Relaxed);
        }
        match sent {
            Ok(()) => {
                self.dropping.store(false, Ordering::Relaxed);
                if let (Some(notify), Some(queued)) =
                    (&self.legacy_receipts, queued_for_legacy_daemon)
                {
                    notify(queued);
                }
                Ok(())
            }
            Err(TrySendError::Full(event)) => {
                if !self.dropping.swap(true, Ordering::Relaxed) {
                    log::warn(
                        "daemon.input.dropped",
                        fields! {
                            "pane" => event.pane,
                            "queued" => QUEUE,
                            "queued_bytes" => before,
                            "impact" => "keystrokes and pastes are being lost until the daemon \
                                         reads its input again; this is said once per stall",
                            "check" => "whether the daemon is alive and responsive (its log, \
                                        and a snapshot); on a remote machine, whether the ssh \
                                        connection is stalled",
                        },
                    );
                }
                Err(NotSent::Full)
            }
            // The writer said why when it stopped, and the follower is opening another.
            Err(TrySendError::Disconnected(_)) => Err(NotSent::NotConnected),
        }
    }

    pub(crate) fn ask_send(
        &self,
        pane: &str,
        send: input_event::Send,
        check_canonical: bool,
    ) -> Result<PendingSend, NotSent> {
        let request_id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (answer, receiver) = mpsc::sync_channel(1);
        poison::lock(&self.answers, "input answers")
            .as_mut()
            .ok_or(NotSent::NotConnected)?
            .insert(request_id, answer);
        let pending = PendingSend { request_id, receiver, answers: Arc::clone(&self.answers) };
        self.send(proto::InputEvent {
            pane: pane.into(),
            input: Some(input_event::Input::AnsweredSend(input_event::AnsweredSend {
                request_id,
                send: Some(send),
                check_canonical,
            })),
            sent_at_ns: None,
        })?;
        Ok(pending)
    }

    /// Whether the connection is still usable. The caller opens a new one when it closes.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
impl Input {
    /// Ends the connection underneath the writer, as a daemon that could not read it does.
    pub(crate) fn break_underneath(&self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Relaxed);
        poison::lock(&self.answers, "input answers").take();
        if !self.finishing.load(Ordering::Relaxed) {
            hang_up(&self.socket);
        }
    }
}

/// Ends both sides, and with them a write under way. One at a time: macOS refuses to shut both once
/// the daemon has ended its side.
fn hang_up(socket: &UnixStream) {
    let _ = socket.shutdown(Shutdown::Write);
    let _ = socket.shutdown(Shutdown::Read);
}

struct Writer {
    _until_it_ends: mpsc::Sender<()>,
    open: Arc<AtomicBool>,
    finishing: Arc<AtomicBool>,
    queued: Arc<AtomicUsize>,
    on_closed: Arc<OnClosed>,
}

impl Writer {
    fn write(self, mut stream: UnixStream, events: &Receiver<proto::InputEvent>) {
        for event in events {
            let size = event.encoded_len();
            let written = connection::send(&mut stream, &event);
            self.queued.fetch_sub(size, Ordering::Relaxed);
            if let Err(error) = written {
                let was_open = self.open.swap(false, Ordering::Relaxed);
                // Else the caller hung up, which is no failure to report.
                if !was_open && !self.finishing.load(Ordering::Relaxed) {
                    return;
                }
                log::warn(
                    "daemon.input.ended",
                    fields! {
                        "error" => error,
                        "impact" => "what was queued for this daemon's panes is lost; input \
                                     resumes once a new input connection opens",
                        "check" => "the daemon's log for why it closed the connection; if it \
                                    is not running, its control connection ends too, and says why",
                    },
                );
                if was_open {
                    (self.on_closed)();
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{Duration, Instant};

    fn typed(text: &str) -> proto::InputEvent {
        proto::InputEvent {
            sent_at_ns: None,
            pane: "p1".into(),
            input: Some(input_event::Input::Send(input_event::Send {
                text: text.into(),
                enter: false,
                ..Default::default()
            })),
        }
    }

    #[test]
    fn an_older_daemon_keeps_the_queue_based_watchdog() {
        let (ours, mut daemon) = UnixStream::pair().unwrap();
        daemon.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (queued, watching) = mpsc::channel();
        let mut input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        input.legacy_receipts = Some(Box::new(move |event| queued.send(event).unwrap()));

        let event = proto::InputEvent { sent_at_ns: Some(42), ..typed("x") };
        input.send(event).unwrap();
        assert_eq!(watching.try_recv().unwrap().sent_at_ns, 42);
        assert_eq!(
            connection::receive::<proto::InputEvent>(&mut daemon).unwrap(),
            Some(typed("x"))
        );
    }

    /// A daemon that stopped reading fills the socket and then the queue, and the caller goes
    /// on at full speed, losing what does not fit.
    #[test]
    fn a_daemon_that_stops_reading_never_holds_the_caller() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        let text = "x".repeat(1024);
        let started = Instant::now();
        for _ in 0..20_000 {
            let _ = input.send(typed(&text));
        }
        assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
        assert!(input.dropping.load(Ordering::Relaxed), "what did not fit was dropped");
        assert!(input.is_open(), "a stalled daemon is not a closed one");
    }

    /// Dropping the connection while the daemon has stopped reading ends the writer blocked on
    /// it, rather than leaving a thread and a descriptor behind for the life of the app.
    #[test]
    fn dropping_it_ends_a_writer_stuck_on_a_stalled_daemon() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        let text = "x".repeat(64 * 1024);
        for _ in 0..16 {
            let _ = input.send(typed(&text));
        }
        let queued = Arc::clone(&input.queued);
        drop(input);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&queued) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&queued), 1, "the writer thread is gone");
    }

    /// A few large pastes behind a stalled daemon are bounded by their size, not only by their
    /// number, while one paste larger than the bound still goes when nothing is queued.
    #[test]
    fn pastes_piling_up_are_bounded_by_their_size() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        let paste = "x".repeat(3 << 20);
        assert_eq!(input.send(typed(&paste)), Ok(()), "the first goes, whatever its size");
        let _ = input.send(typed(&paste));
        assert_eq!(input.send(typed(&paste)), Err(NotSent::Full), "past the bound is dropped");
        assert!(input.queued.load(Ordering::Relaxed) <= 2 * (3 << 20) + 64);
    }

    /// The caller hears that the connection closed, which is its cue to open another.
    #[test]
    fn a_daemon_that_hung_up_closes_the_connection_and_says_so() {
        let (ours, daemon) = UnixStream::pair().unwrap();
        let (closed, heard) = mpsc::channel();
        let input = Input::over(ours, 1, Box::new(move || closed.send(()).unwrap())).unwrap();
        drop(daemon);
        let deadline = Instant::now() + Duration::from_secs(5);
        while input.is_open() && Instant::now() < deadline {
            let _ = input.send(typed("x"));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!input.is_open());
        heard.recv_timeout(Duration::from_secs(5)).expect("the close was reported");
    }

    /// A daemon that has handed its panes over ends its side and reads on, so that what was given
    /// to this connection comes before what goes to the new daemon.
    #[test]
    fn what_was_queued_still_goes_to_a_daemon_that_ended_its_side() {
        what_was_queued_goes_once_the_daemon_ends_its_side_after(&[]);
    }

    /// It ends its side without waiting for the thread that writes the receipts.
    #[test]
    fn what_was_queued_still_goes_to_a_daemon_that_ended_its_side_within_a_receipt() {
        let length = [0, 0, 0, 9];
        what_was_queued_goes_once_the_daemon_ends_its_side_after(&length);
    }

    fn what_was_queued_goes_once_the_daemon_ends_its_side_after(sent: &[u8]) {
        let (ours, mut daemon) = UnixStream::pair().unwrap();
        daemon.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (closed, heard) = mpsc::channel();
        let mut input = Input::over(ours, 1, Box::new(move || closed.send(()).unwrap())).unwrap();
        input.hear_written(Box::new(|_| {})).unwrap();
        // More than the socket holds, so the writer is within it when the daemon ends its side.
        let paste = typed(&"x".repeat(3 << 20));
        input.send(paste.clone()).unwrap();
        input.send(typed("after")).unwrap();
        daemon.write_all(sent).unwrap();
        daemon.shutdown(Shutdown::Write).unwrap();
        heard.recv_timeout(Duration::from_secs(5)).expect("the close was reported");
        let late = input.send(typed("late"));

        let mut read = || connection::receive::<proto::InputEvent>(&mut daemon);
        assert!(read() == Ok(Some(paste)), "the paste was cut off");
        assert_eq!(read(), Ok(Some(typed("after"))));
        assert_eq!(read(), Ok(None), "the daemon waits for this to end");
        assert_eq!(late, Err(NotSent::NotConnected));
        drop(input);
    }

    /// The daemon may end its side and then stall, with a write on its way.
    #[test]
    fn the_writer_does_not_wait_forever_for_a_daemon_that_ended_its_side() {
        let (ours, daemon) = UnixStream::pair().unwrap();
        let (closed, heard) = mpsc::channel();
        let mut input = Input::over(ours, 1, Box::new(move || closed.send(()).unwrap())).unwrap();
        input.hear_written(Box::new(|_| {})).unwrap();
        input.send(typed(&"x".repeat(3 << 20))).unwrap();
        // The writer has filled the socket by then.
        std::thread::sleep(Duration::from_millis(50));
        daemon.shutdown(Shutdown::Write).unwrap();
        heard.recv_timeout(Duration::from_secs(5)).expect("the close was reported");
        let queued = Arc::clone(&input.queued);
        drop(input);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&queued) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&queued), 1, "the writer thread is gone");
    }

    #[test]
    fn dropping_it_before_it_hears_that_the_daemon_ended_its_side_ends_the_writer() {
        let (ours, mut daemon) = UnixStream::pair().unwrap();
        let mut input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        let (told, telling) = mpsc::channel();
        let (go_on, waits) = mpsc::channel::<()>();
        let on_written = move |_| {
            told.send(()).unwrap();
            let _ = waits.recv();
        };
        input.hear_written(Box::new(on_written)).unwrap();
        input.send(typed(&"x".repeat(3 << 20))).unwrap();
        connection::send(&mut daemon, &proto::InputWritten::default()).unwrap();
        telling.recv_timeout(Duration::from_secs(5)).unwrap();
        daemon.shutdown(Shutdown::Write).unwrap();
        let queued = Arc::clone(&input.queued);
        drop(input);
        drop(go_on);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&queued) > 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&queued), 1, "the writer thread is gone");
    }

    /// Hanging up on purpose is not the daemon closing the connection, so nobody reopens it.
    #[test]
    fn dropping_it_is_not_reported_as_closed() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let (closed, heard) = mpsc::channel();
        let input = Input::over(ours, 1, Box::new(move || closed.send(()).unwrap())).unwrap();
        let _ = input.send(typed("x"));
        drop(input);
        assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
    }

    /// One message larger than the daemon reads would close the connection every pane on the
    /// daemon shares, so it is refused here and nothing of it is written.
    #[test]
    fn an_event_larger_than_one_message_is_refused() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let input = Input::over(ours, 1, Box::new(|| {})).unwrap();
        let limit = LARGEST_MESSAGE as usize;
        let refused = input.send(typed(&"x".repeat(limit)));
        assert!(matches!(refused, Err(NotSent::TooLarge { limit: l, .. }) if l == limit));
        assert_eq!(input.queued.load(Ordering::Relaxed), 0);
        assert!(input.is_open());
    }
}
