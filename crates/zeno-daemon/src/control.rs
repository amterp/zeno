//! A control connection: requests in, answers and events out.
//!
//! Everything a connection sends goes through its [`Outbox`], a bounded queue drained by a
//! writer thread of its own. Queuing never blocks, so the session lock is never held waiting on
//! a slow client's socket; a client too slow to keep a queue this deep is dropped instead, and
//! subscribes again when it reconnects.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prost::Message;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::connection;
use zeno_daemon_proto::messaging::STARTING;
use zeno_daemon_proto::{self as proto, pane_request, request::Service, session_request};

use crate::attribution;
use crate::clock;
use crate::copies::Copies;
use crate::ready_line;
use crate::restart::Restarting;
use crate::session::{Handled, Reply, Session, Shared, Starting, Stop};
use crate::{handoff, list_find, messages, pane_files};

/// How many messages a control connection may have waiting before the daemon gives up on it.
///
/// A client reading at all keeps this near empty: events are a few hundred bytes and arrive
/// at the rate panes change. Filling it means the client has stopped reading, and holding more
/// for it would only grow the daemon.
const QUEUE_DEPTH: usize = 4096;

/// How long a `stop` waits for its answer to be written before the daemon exits anyway.
const STOP_FLUSH: Duration = Duration::from_secs(2);
/// How long a request waits for a starting daemon's manifests before it is answered without
/// them. They take tens of milliseconds to compile in a release build, and longer in a debug
/// build on a loaded machine. Half of `zeno-daemon report`'s own patience, which covers dialing
/// and the answer too: a wait as long as the reporter's would time the reporter out instead.
pub(crate) const MANIFESTS_PATIENCE: Duration = Duration::from_secs(1);

/// Why a request was refused before the manifests loaded.
const STILL_STARTING: &str = "this machine's zeno-daemon is still starting, and cannot yet tell \
                              an agent's request from the person's, so nothing was done. Ask \
                              again in a moment";

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

/// How much a connection may have waiting before the daemon gives up on it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    pub(crate) messages: usize,
    pub(crate) bytes: usize,
}

impl Budget {
    /// A control connection's, which counts messages alone: what it carries is small and the
    /// app reads it.
    pub(crate) const CONTROL: Budget =
        Budget { messages: QUEUE_DEPTH, bytes: 2 * connection::LARGEST_MESSAGE as usize };
}

impl std::fmt::Display for Budget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.bytes == usize::MAX {
            write!(formatter, "{} messages", self.messages)
        } else {
            write!(formatter, "{} messages or {} bytes", self.messages, self.bytes)
        }
    }
}

/// Where a frame stands in its connection's numbered stream: the subscription's epoch, and the
/// number of the last event sent once the frame is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) epoch: u64,
    pub(crate) number: u64,
}

/// What a connection that fell behind is told before it is hung up: a frame built from the last
/// position written, written after the frame the writer was on.
pub(crate) struct Farewell {
    pub(crate) words: Box<dyn Fn(Position) -> Vec<u8> + Send>,
    /// How long the client has to read again before it is hung up on without them.
    pub(crate) patience: Duration,
}

/// What a connection has to send, in order.
#[derive(Debug, Clone)]
pub(crate) struct Outbox {
    pub(crate) id: u64,
    pub(crate) protocol_minor: u32,
    sender: SyncSender<Outbound>,
    stream: Arc<UnixStream>,
    budget: Budget,
    queued: Arc<Queued>,
}

/// What the pushing threads and the writer share about a connection's queue.
#[derive(Debug)]
struct Queued {
    bytes: AtomicUsize,
    /// Frames queued and not yet written, which the channel holds and cannot say.
    messages: AtomicUsize,
    /// The connection fell behind: nothing more is queued, and its writer stops at the next
    /// frame.
    overrun: AtomicBool,
    /// Disconnected once the writer has ended, which a farewell's patience waits for.
    writer_ended: Mutex<Option<mpsc::Receiver<()>>>,
    patience: Option<Duration>,
}

#[derive(Debug)]
enum Outbound {
    Frame(Arc<[u8]>, Option<Position>),
    /// A request's answer, and how it came about, logged once it is written.
    Answer(Arc<[u8]>, Answered),
    /// Answered once everything queued before it has been written.
    Flushed(mpsc::Sender<()>),
    /// Wakes a writer waiting for frames, to say its connection fell behind.
    Overrun,
}

impl Outbox {
    /// A control connection's outbox: [`Budget::CONTROL`], hung up on the moment it falls
    /// behind.
    pub(crate) fn open(stream: &UnixStream) -> std::io::Result<Outbox> {
        Outbox::open_with(stream, Budget::CONTROL, None)
    }

    pub(crate) fn open_with(
        stream: &UnixStream,
        budget: Budget,
        farewell: Option<Farewell>,
    ) -> std::io::Result<Outbox> {
        let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::sync_channel(budget.messages);
        let (ending, writer_ended) = mpsc::channel::<()>();
        let queued = Arc::new(Queued {
            bytes: AtomicUsize::new(0),
            messages: AtomicUsize::new(0),
            overrun: AtomicBool::new(false),
            writer_ended: Mutex::new(Some(writer_ended)),
            patience: farewell.as_ref().map(|farewell| farewell.patience),
        });
        let mut writing = stream.try_clone()?;
        let written = Arc::clone(&queued);
        std::thread::Builder::new().name(format!("write {id}")).spawn(move || {
            let _ending = ending;
            let mut reached = Position::default();
            for outbound in receiver {
                if written.overrun.load(Ordering::Acquire) {
                    break;
                }
                match outbound {
                    Outbound::Frame(frame, position) => {
                        if zeno_frame::write_frame(&mut writing, &frame).is_err() {
                            let _ = writing.shutdown(Shutdown::Both);
                            return;
                        }
                        written.bytes.fetch_sub(frame.len(), Ordering::AcqRel);
                        written.messages.fetch_sub(1, Ordering::AcqRel);
                        if let Some(position) = position {
                            reached = position;
                        }
                    }
                    Outbound::Answer(frame, answered) => {
                        if zeno_frame::write_frame(&mut writing, &frame).is_err() {
                            let _ = writing.shutdown(Shutdown::Both);
                            return;
                        }
                        written.bytes.fetch_sub(frame.len(), Ordering::AcqRel);
                        written.messages.fetch_sub(1, Ordering::AcqRel);
                        answered.log(id);
                    }
                    Outbound::Flushed(done) => {
                        let _ = done.send(());
                    }
                    Outbound::Overrun => break,
                }
            }
            if written.overrun.load(Ordering::Acquire) {
                if let Some(farewell) = farewell {
                    let _ = zeno_frame::write_frame(&mut writing, &(farewell.words)(reached));
                }
                let _ = writing.shutdown(Shutdown::Both);
            }
        })?;
        Ok(Outbox {
            id,
            protocol_minor: proto::version::PROTOCOL.minor,
            sender,
            stream: Arc::new(stream.try_clone()?),
            budget,
            queued,
        })
    }

    pub(crate) fn disconnect(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// Queues a frame. False when the connection is gone or has fallen too far behind, in which
    /// case it is hung up.
    pub(crate) fn push(&self, frame: Arc<[u8]>) -> bool {
        self.queue(Outbound::Frame(frame, None), false)
    }

    /// Drops ephemeral frames under pressure, leaving room for numbered events and answers.
    pub(crate) fn try_push(&self, frame: Arc<[u8]>) -> bool {
        if self.queued.overrun.load(Ordering::Acquire) {
            return false;
        }
        let size_bytes = frame.len();
        let reserve = |queued_bytes| {
            let total_bytes = queued_bytes + size_bytes;
            (total_bytes <= self.budget.bytes / 2).then_some(total_bytes)
        };
        if self.queued.bytes.fetch_update(Ordering::AcqRel, Ordering::Acquire, reserve).is_err() {
            return false;
        }
        let messages = self.queued.messages.fetch_add(1, Ordering::AcqRel) + 1;
        if messages <= self.budget.messages / 2
            && self.sender.try_send(Outbound::Frame(frame, None)).is_ok()
        {
            return true;
        }
        self.queued.bytes.fetch_sub(size_bytes, Ordering::AcqRel);
        self.queued.messages.fetch_sub(1, Ordering::AcqRel);
        false
    }

    /// Queues a frame that stands at `position` in the connection's numbered stream, which is
    /// what its farewell says was reached once the frame is written.
    pub(crate) fn push_at(&self, frame: Arc<[u8]>, position: Position) -> bool {
        self.queue(Outbound::Frame(frame, Some(position)), false)
    }

    /// Whether `bytes` in `messages` more, on top of what is queued now, would pass the budget.
    pub(crate) fn would_overrun(&self, bytes: usize, messages: usize) -> bool {
        self.queued.bytes.load(Ordering::Acquire) + bytes > self.budget.bytes
            || self.queued.messages.load(Ordering::Acquire) + messages > self.budget.messages
    }

    /// Gives up on the connection as a push past its budget would, with `waiting` bytes not
    /// yet queued.
    pub(crate) fn fall_behind(&self, waiting: usize) {
        self.fell_behind(self.queued.bytes.load(Ordering::Acquire) + waiting, false);
    }

    fn queue(&self, outbound: Outbound, quiet: bool) -> bool {
        if self.queued.overrun.load(Ordering::Acquire) {
            return false;
        }
        let (bytes, frames) = match &outbound {
            Outbound::Frame(frame, _) | Outbound::Answer(frame, _) => (frame.len(), 1),
            Outbound::Flushed(_) | Outbound::Overrun => (0, 0),
        };
        let queued = self.queued.bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        self.queued.messages.fetch_add(frames, Ordering::AcqRel);
        if queued <= self.budget.bytes {
            match self.sender.try_send(outbound) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(_)) => {}
            }
        }
        self.fell_behind(queued, quiet);
        false
    }

    /// Gives up on a connection that has more waiting than its budget: hung up on now, or once
    /// its farewell is written.
    fn fell_behind(&self, queued: usize, quiet: bool) {
        if self.queued.overrun.swap(true, Ordering::AcqRel) {
            return;
        }
        if !quiet {
            log::warn(
                "daemon.connection.overrun",
                fields! {
                    "connection" => self.id,
                    "budget" => self.budget,
                    "bytes" => queued,
                    "impact" => "the connection is dropped; its client misses nothing it \
                                 cannot recover by subscribing again",
                    "check" => "whether the client stopped reading its socket",
                },
            );
        }
        let Some(patience) = self.queued.patience else {
            let _ = self.stream.shutdown(Shutdown::Both);
            return;
        };
        let _ = self.sender.try_send(Outbound::Overrun);
        let ended =
            poison::lock(&self.queued.writer_ended, "daemon.connection.writer_ended").take();
        let stream = Arc::clone(&self.stream);
        // A writer blocked on a client that never reads again is unblocked only by this.
        let _ = std::thread::Builder::new().name(format!("hang up {}", self.id)).spawn(move || {
            if let Some(ended) = ended
                && ended.recv_timeout(patience) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                let _ = stream.shutdown(Shutdown::Both);
            }
        });
    }

    /// Queues a frame as [`Outbox::push`] does, and says nothing when it cannot: the daemon's
    /// log uses this to hand on its own records, and a warning from here would come straight
    /// back into the log. A connection that far behind is still hung up, and its closing is
    /// logged by the thread serving it.
    pub(crate) fn offer(&self, frame: Arc<[u8]>) -> bool {
        self.queue(Outbound::Frame(frame, None), true)
    }

    /// Waits until everything queued so far has been written, or `within` has passed.
    pub(crate) fn flush(&self, within: Duration) {
        let (done, flushed) = mpsc::channel();
        if self.sender.try_send(Outbound::Flushed(done)).is_ok() {
            let _ = flushed.recv_timeout(within);
        }
    }
}

/// Where one request's time went, from reading it to writing its answer.
///
/// Logged by the writer, once the answer is on the socket, because that is the moment its client
/// can have it: an answer queued behind a slow client's backlog has not been given yet.
#[derive(Debug, Clone, Copy)]
struct Answered {
    id: u64,
    request: &'static str,
    received: Instant,
    /// Waiting for the session lock, which every request takes and anything holding it delays.
    lock: Duration,
    queued: Instant,
}

impl Answered {
    fn after(id: u64, request: &'static str, received: Instant, lock: Duration) -> Answered {
        Answered { id, request, received, lock, queued: received }
    }

    fn log(&self, connection: u64) {
        let ms = |elapsed: Duration| format!("{:.1}", elapsed.as_secs_f64() * 1000.0);
        log::debug(
            "daemon.request.answered",
            fields! {
                "connection" => connection,
                "id" => self.id,
                "request" => self.request,
                "ms" => ms(self.received.elapsed()),
                "lock_ms" => ms(self.lock),
                "queued_ms" => ms(self.queued.elapsed()),
            },
        );
    }
}

/// Serves requests on a connection that has already been welcomed, until it hangs up.
#[expect(clippy::too_many_lines, reason = "one arm per way a request is answered")]
pub(crate) fn serve(
    mut stream: UnixStream,
    shared: &Arc<Shared>,
    client: &str,
    protocol_minor: u32,
) {
    let outbox = match Outbox::open(&stream) {
        Ok(mut outbox) => {
            outbox.protocol_minor = protocol_minor;
            outbox
        }
        Err(error) => {
            log::error(
                "daemon.connection.not_served",
                fields! {
                    "client" => client,
                    "error" => error,
                    "impact" => "this client's connection is closed unanswered",
                    "check" => "whether the daemon is out of threads or descriptors",
                },
            );
            return;
        }
    };
    log::info(
        "daemon.connection.opened",
        fields! { "connection" => outbox.id, "client" => client },
    );
    let peer = attribution::peer_pid(&stream);
    let reader_ended = Arc::new(AtomicBool::new(false));
    let mut forward_lease = None;

    loop {
        let mut request = match connection::receive::<proto::Request>(&mut stream) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(error) => {
                log::warn(
                    "daemon.connection.unreadable",
                    fields! {
                        "connection" => outbox.id,
                        "error" => error,
                        "impact" => "the connection is closed; its client has to reconnect",
                        "check" => "whether the client speaks this daemon's protocol version",
                    },
                );
                break;
            }
        };
        let received = clock::machine_now();
        let name = request.service.as_ref().map_or("none", zeno_daemon_proto::service_name);
        let mut lock = Duration::ZERO;
        let mut locked = || {
            let asked = clock::machine_now();
            let session = shared.lock();
            lock += asked.elapsed();
            session
        };
        let asked_to_stop = matches!(
            &request.service,
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Stop(_))
            }))
        );
        let mut stop = None;
        // The events a request produces are queued under this lock. Its answer is queued under
        // the next, once letting go of this one has done the work it left on panes' terminals,
        // so an answer still means the request has taken effect. A snapshot leaves no such work,
        // and its answer goes under this lock, beside the state it describes.
        if resumes_a_session(request.service.as_ref()) {
            shared.await_manifests_to_resume();
        }
        let SentFrom { sender, left_by } =
            match attribute(&stream, peer, request.service.as_mut(), shared) {
                Ok(from) => from,
                Err(reply) => {
                    let session = locked();
                    answer(
                        &session,
                        &outbox,
                        reply,
                        Answered::after(request.id, name, received, lock),
                    );
                    continue;
                }
            };
        let peer_ancestors = if has_token(request.service.as_ref()) {
            peer.map(attribution::ancestors).unwrap_or_default()
        } else {
            Vec::new()
        };
        // Answered only once the message the accepted prompt's wake carried is read: the agent's
        // next tool call may post a reply, which leaving it unread would refuse.
        let reads_accepted = matches!(
            &request.service,
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::Report(report)),
            })) if report.accepted_prompt_id.is_some()
        );
        if let Some(Service::Overlay(overlay)) = request.service {
            let session = locked();
            let mut store = poison::lock(&shared.overlays, "daemon.overlays");
            let reply = if let Some(reason) = session.unavailable() {
                Reply::refused(reason)
            } else {
                store.control(&outbox, client, overlay, &session, clock::now_ms())
            };
            answer(&session, &outbox, reply, Answered::after(request.id, name, received, lock));
            drop(store);
            shared.plugins.feed().overlays_changed();
            continue;
        }
        let handled = match request.service {
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::StoreImage(image)),
            })) => {
                let terminal = locked().pane_io(&image.pane).map(drop);
                let reply = match terminal {
                    Ok(()) => shared.images.store(&image.png),
                    Err(refused) => Reply::refused(refused.reason),
                };
                Handled::Reply(reply)
            }
            // Outside the session's lock, as the API's send is: queueing never waits on a pane.
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::Send(send)),
            })) => Handled::Reply(sent(shared, &send)),
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::ListenPorts(asked)),
            })) => {
                let io = locked().pane_io(&asked.pane);
                Handled::Reply(io.map_or_else(
                    |reply| reply,
                    |io| crate::pane_ports::read(shared, &asked.pane, &io),
                ))
            }
            Some(Service::Pane(proto::PaneRequest {
                request:
                    Some(
                        canvas @ (pane_request::Request::CreateCanvas(_)
                        | pane_request::Request::WriteCanvas(_)
                        | pane_request::Request::ReadCanvas(_)),
                    ),
            })) => {
                crate::canvas::serve(shared, canvas, None, |reply| {
                    let before_lock = clock::machine_now();
                    let session = shared.lock();
                    answer(
                        &session,
                        &outbox,
                        reply.unwrap_or_else(|failure| failure.reply),
                        Answered::after(request.id, name, received, before_lock.elapsed()),
                    );
                });
                continue;
            }
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::SetMachineLinks(links)),
            })) => Handled::Reply(crate::machine_links::MachineLinks::configure(shared, links)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::GetMachineLink(asked)),
            })) => Handled::Reply(shared.machine_links.get(&asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::ListMachineLinks(_)),
            })) => Handled::Reply(shared.machine_links.list()),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::RunCopy(asked)),
            })) => {
                let answered = Answered::after(request.id, name, received, lock);
                let work = move |shared: &Shared, gone: &(dyn Fn() -> bool + Sync)| {
                    Copies::answer(shared, asked, &|| !gone())
                };
                run_later(shared, &outbox, "copy", work, &reader_ended, answered);
                continue;
            }
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::FindInList(asked)),
            })) => {
                let answered = Answered::after(request.id, name, received, lock);
                let work = move |shared: &Shared, gone: &(dyn Fn() -> bool + Sync)| {
                    list_find::find(shared, &asked, gone)
                };
                run_later(shared, &outbox, "find", work, &reader_ended, answered);
                continue;
            }
            // Outside the session's lock, since it lays out all that the pane shows.
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::FileAt(asked)),
            })) => Handled::Reply(pane_files::file_at(shared, &asked)),
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::DropFiles(asked)),
            })) => Handled::Reply(pane_files::drop_files(shared, asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::CancelCopy(asked)),
            })) => Handled::Reply(shared.copies.cancel(&asked.id)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::TypeOpensOn(asked)),
            })) => Handled::Reply(crate::verbs::opens_on::answer(shared, asked)),
            // Outside the session's lock, as every post is: messages have their own.
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::PostFromCanvas(asked)),
            })) => Handled::Reply(messages::post_from_canvas(shared, &asked)),
            // Outside the session's lock too: it holds it only to find the canvas.
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::ReportCanvasScriptErrors(asked)),
            })) => Handled::Reply(crate::canvas::report_script_errors(shared, asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::ReconnectMachineLink(asked)),
            })) => {
                Handled::Reply(crate::machine_links::MachineLinks::reconnect(shared, &asked.name))
            }
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::StopLinkedDaemon(asked)),
            })) => Handled::Reply(shared.machine_links.stop_linked_daemon(&asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::PullTelemetry(asked)),
            })) => Handled::Reply(crate::telemetry::pull::serve(shared, &asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Forward(asked)),
            })) => Handled::Reply(shared.machine_links.forward(asked)),
            Some(Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::ForwardLease(asked)),
            })) => {
                let reply = if forward_lease.is_some() {
                    Reply::refused("this connection already holds a reverse listener")
                } else {
                    match shared.machine_links.hold_reverse_listener(&asked, &stream) {
                        Ok(lease) => {
                            let reply = lease.answer();
                            forward_lease = Some(lease);
                            reply
                        }
                        Err(why) => Reply::refused(why),
                    }
                };
                Handled::Reply(reply)
            }
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::Delegate(req)),
            })) => {
                let (reply, revoked) = locked().mint_delegation(&req, sender.as_ref());
                if !revoked.is_empty() {
                    shared.messages().cancel_delegated_waits(&revoked);
                }
                Handled::Reply(reply)
            }
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::RevokeDelegation(req)),
            })) => {
                let (reply, revoked) =
                    locked().revoke_delegation(&req, sender.as_ref(), &peer_ancestors);
                if !revoked.is_empty() {
                    shared.messages().cancel_delegated_waits(&revoked);
                }
                Handled::Reply(reply)
            }
            // Outside the session's lock: messages have their own (crate::messages).
            Some(Service::Msg(mut message)) => {
                let conn = Some(outbox.id);
                let handled = if let Some(token) =
                    message.caller.as_mut().and_then(|caller| caller.token.take())
                {
                    let auth = {
                        let mut session = shared.lock();
                        let actual_pane =
                            session.pane_of_ancestors(&peer_ancestors).map(str::to_string);
                        match session.authenticate_delegation(&token) {
                            Ok(auth)
                                if actual_pane.as_deref().is_some_and(|pane| pane != auth.pane) =>
                            {
                                let pane = actual_pane.unwrap_or_default();
                                Err(format!(
                                    "this process is running inside pane {pane}, so a \
                                     ZENO_PANE_TOKEN for another pane is not accepted; process \
                                     ancestry identifies the pane"
                                ))
                            }
                            other => other,
                        }
                    };
                    match auth {
                        Ok(auth) => {
                            if let Some(caller) = message.caller.as_mut() {
                                caller.pane = Some(auth.pane.clone());
                                // Drop any inherited messaging wake socket so a delegated
                                // request can only act as the token's pane, never hijack another
                                // participant's wake socket.
                                caller.wake_socket = None;
                            }
                            messages::handle_delegated(shared, message, &auth, conn, &|| {
                                hung_up(&stream)
                            })
                        }
                        Err(why) => messages::Handled::Reply(messages::refused_as(
                            "",
                            "invalid_token",
                            &why,
                        )),
                    }
                } else {
                    match &sender {
                        // One naming no pane does not claim to be any session's, which a server
                        // cannot contradict.
                        Some(attribution::Sender::Server(server)) if names_a_session(&message) => {
                            messages::Handled::Reply(messages::through_server(&message, server))
                        }
                        Some(attribution::Sender::Server(_)) => {
                            messages::handle_from_agent(shared, message, conn, &|| hung_up(&stream))
                        }
                        Some(attribution::Sender::Agent(nearest)) => {
                            match from_agent(shared, message, nearest) {
                                Ok(message) => {
                                    messages::handle_from_agent(shared, message, conn, &|| {
                                        hung_up(&stream)
                                    })
                                }
                                Err(refused) => messages::Handled::Reply(refused),
                            }
                        }
                        None => match &left_by {
                            Some(marker) => messages::handle_left_running(
                                shared,
                                message,
                                marker,
                                conn,
                                &|| hung_up(&stream),
                            ),
                            None => messages::handle(shared, message, conn, &|| hung_up(&stream)),
                        },
                    }
                };
                match handled {
                    messages::Handled::Reply(reply) => Handled::Reply(reply),
                    messages::Handled::Carrying(carrying) => {
                        let answered = Answered::after(request.id, name, received, lock);
                        let work = move |shared: &Shared, gone: &(dyn Fn() -> bool + Sync)| {
                            carrying.run(shared, gone)
                        };
                        run_later(shared, &outbox, "carry", work, &reader_ended, answered);
                        continue;
                    }
                }
            }
            Some(Service::Pane(proto::PaneRequest {
                request: Some(pane_request::Request::ParentClosed(closed)),
            })) => {
                let last_reopen = if closed.number.unwrap_or(0) == 0 {
                    shared.api.linked.pane(&closed.parent).and_then(|(pane, _)| pane.reopened_after)
                } else {
                    None
                };
                let now_ms = clock::now_ms();
                Handled::Reply(locked().parent_closed(&closed, last_reopen, now_ms))
            }
            Some(
                ref service @ Service::Pane(proto::PaneRequest {
                    request: Some(pane_request::Request::Close(ref close)),
                }),
            ) => {
                let author = messages::linked_closer(shared, &close.by);
                let (_canvas, mut session) = shared
                    .lock_canvas_change(&mut locked, |session| session.changes_canvas(service));
                let reply = session.close_requested(close, author);
                if close.after_turn && reply.outcome == proto::Outcome::Done {
                    shared.doorbell.nudge();
                }
                Handled::Reply(reply)
            }
            Some(mut service) => {
                // Authenticate any delegated token on a report before pane resolution so the
                // token overrides `ZENO_PANE` and an invalid token is refused immediately.
                let delegated =
                    match authenticate_report_token(shared, &mut service, &peer_ancestors) {
                        Ok(delegated) => delegated,
                        Err(reply) => {
                            let session = locked();
                            answer(
                                &session,
                                &outbox,
                                reply,
                                Answered::after(request.id, name, received, lock),
                            );
                            continue;
                        }
                    };
                // The report's own pane first, so the wait's sender is compared with its id. The
                // lock is let go before the sender is resolved, which takes it again.
                let resolved = locked().resolve_report_pane(&mut service);
                let resolved =
                    resolved.and_then(|()| messages::resolve_wait_sender(shared, &mut service));
                if let Err(reply) = resolved {
                    let session = locked();
                    answer(
                        &session,
                        &outbox,
                        reply,
                        Answered::after(request.id, name, received, lock),
                    );
                    continue;
                }
                let (_canvas, mut session) = shared
                    .lock_canvas_change(&mut locked, |session| session.changes_canvas(&service));
                match handle(
                    &mut session,
                    service,
                    sender.as_ref(),
                    delegated.as_ref(),
                    &outbox,
                    shared,
                ) {
                    Handled::Snapshot(reply) => {
                        let timing = Answered::after(request.id, name, received, lock);
                        answer(&session, &outbox, reply, timing);
                        continue;
                    }
                    handled => handled,
                }
            }
            None => Handled::Reply(Reply::unsupported()),
        };
        let mut handoff_rolled_back = false;
        let reply = match handled {
            Handled::Reply(reply) | Handled::Snapshot(reply) => reply,
            // Off this connection's thread, as a restart is: a reopen waits seconds on what the
            // pane ran to end.
            Handled::Start(starting) if starting.waits() => {
                let answered = Answered::after(request.id, name, received, lock);
                start_later(shared, &outbox, starting, answered);
                continue;
            }
            // Outside the lock: starting a process waits for it to change directory and exec,
            // and a directory on a hung mount would otherwise stall every connection with it.
            Handled::Start(mut starting) => {
                let started = starting.start();
                locked().started(*starting, started)
            }
            Handled::Reopen(starting) => {
                let _operation = shared.canvases.operation();
                let document = starting.read(&shared.canvases);
                locked().reopen_programless(*starting, document)
            }
            Handled::Read(reading) => reading.read(),
            Handled::Find(finding) => finding.find(),
            Handled::Capture(capturing) => capturing.capture(),
            Handled::Plugin(asked)
                if matches!(
                    asked,
                    crate::plugins::Asked::RunAction(_)
                        | crate::plugins::Asked::RunCommand(_)
                        | crate::plugins::Asked::AnswerPrompt { .. }
                        | crate::plugins::Asked::RunLua(_)
                        | crate::plugins::Asked::LoadLinkPreview(_)
                ) =>
            {
                let answered = Answered::after(request.id, name, received, lock);
                let asked_by = crate::plugins::AskedBy {
                    id: outbox.id,
                    protocol_minor: outbox.protocol_minor,
                };
                run_plugin_later(shared, &outbox, asked.over(asked_by), &reader_ended, answered);
                continue;
            }
            Handled::Plugin(crate::plugins::Asked::WatchLua(watch)) => {
                crate::plugins::lua::watch(shared, watch)
            }
            Handled::Plugin(asked) => shared.plugins.ask(asked),
            Handled::PushPlugins(set) => shared.plugins.push(*set),
            Handled::PluginLog(reading) => reading.read(),
            Handled::Schedule(asked) => shared.schedules.ask(shared, *asked),
            Handled::ConfigSchedules(set) => shared.schedules.set_config(shared, *set),
            Handled::Workspace(asked) => crate::session::workspace::ask(shared, *asked),
            // Outside the lock too: compiling reads the override directory, which can hang.
            Handled::Manifests(loading) => {
                let loaded = loading.load();
                locked().manifests_loaded(*loading, loaded)
            }
            // Off this connection's thread as well as outside the lock: it waits seconds on a
            // program to end, and the connection's next request should not wait with it. An
            // answer carries its request's id, so this one may follow later requests' answers.
            Handled::Restart(restarting) => {
                let answered = Answered::after(request.id, name, received, lock);
                answer_later(shared, &outbox, *restarting, answered);
                continue;
            }
            // Outside the lock: it waits on another daemon, step by step.
            Handled::Replace(replacement) => match handoff::hand_over(shared, &replacement) {
                handoff::Handoff::Done => {
                    stop = Some(Stop::HandedOff);
                    Reply::done()
                }
                handoff::Handoff::Refused(reply) => reply,
                handoff::Handoff::RolledBack(reply) => {
                    handoff_rolled_back = true;
                    reply
                }
            },
        };
        if asked_to_stop && reply.outcome == proto::Outcome::Done {
            stop = Some(Stop::Asked);
        }
        if reads_accepted && reply.outcome == proto::Outcome::Done {
            messages::read_accepted(shared);
            shared.doorbell.nudge();
        }
        let session = locked();
        answer(&session, &outbox, reply, Answered::after(request.id, name, received, lock));
        drop(session);
        if handoff_rolled_back {
            // Let the requester read the refusal before a deferred stop closes its socket.
            outbox.flush(STOP_FLUSH);
            let stop_deferred = shared.lock().handoff_refusal_sent();
            if stop_deferred {
                stop = Some(Stop::Asked);
            }
        }
        if let Some(stop) = stop {
            reader_ended.store(true, Ordering::Release);
            if !handoff_rolled_back {
                outbox.flush(STOP_FLUSH);
            }
            let _ = shared.stopping.send(stop);
            return;
        }
    }

    reader_ended.store(true, Ordering::Release);
    messages::connection_closed(shared, outbox.id);
    shared.plugins.connection_closed(outbox.id);
    shared.lock().unsubscribe(outbox.id);
    poison::lock(&shared.overlays, "daemon.overlays").disconnect(&outbox);
    let _ = stream.shutdown(Shutdown::Both);
    log::info("daemon.connection.closed", fields! { "connection" => outbox.id });
}

/// Handles a request under the session's lock. One that renames a pane, reports a session's
/// name or its context, asks for a compaction, or turns naming sessions or compacting on may
/// leave a line to type into an agent's prompt, which the doorbell's thread does - but only if
/// it changed something: a statusline repeats its report every few seconds. A presence report
/// wakes it too, which lets the report go when it runs out. A report whose `sender` is another
/// agent than the pane's own is refused before any of it is taken, and so is one naming another
/// agent than the pane's own or a harness its manifest extends.
pub(crate) fn handle(
    session: &mut Session,
    mut service: Service,
    sender: Option<&attribution::Sender>,
    delegated: Option<&crate::delegation::Authenticated>,
    outbox: &Outbox,
    shared: &Shared,
) -> Handled {
    if let Some(auth) = delegated
        && !session.is_delegation_active(auth)
    {
        return Handled::Reply(Reply::refused(
            "delegated attachment token was revoked or expired before this report applied",
        ));
    }
    if let Some(refused) = session.attribute_report(&mut service) {
        return Handled::Reply(refused);
    }
    if delegated.is_none()
        && let Some(refused) = sender.and_then(|sender| session.foreign_report(&service, sender))
    {
        return Handled::Reply(refused);
    }
    if let Service::Pane(proto::PaneRequest {
        request: Some(pane_request::Request::Report(report)),
    }) = &mut service
        && (report.session_transcript.is_some()
            || report.submitted_prompt.is_some()
            || report.submitted_prompt_id.is_some()
            || report.accepted_prompt_id.is_some())
        && !session.is_from_its_harness(report, sender, delegated)
    {
        report.session_transcript = None;
        report.submitted_prompt = None;
        report.submitted_prompt_id = None;
        report.accepted_prompt_id = None;
    }
    let wakes_doorbell = matches!(
        &service,
        Service::Pane(proto::PaneRequest {
            request: Some(
                pane_request::Request::Rename(_)
                    | pane_request::Request::Report(_)
                    | pane_request::Request::Compact(_)
                    | pane_request::Request::Clear(_)
                    | pane_request::Request::SetPluginSettings(_)
            )
        }) | Service::Session(proto::SessionRequest {
            request: Some(
                session_request::Request::SetNameSessions(_)
                    | session_request::Request::SetPlugins(_)
                    | session_request::Request::ReportPresence(_)
            )
        })
    );
    let defers_doorbell = matches!(
        &service,
        Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) if report.accepted_prompt_id.is_some()
    );
    let handled = session.handle(service, outbox);
    if wakes_doorbell
        && !defers_doorbell
        && matches!(&handled, Handled::Reply(reply) if reply.outcome == proto::Outcome::Done)
    {
        shared.doorbell.nudge();
    }
    handled
}

/// A control connection's send, typed by the step the API's `pane.send` types by.
fn sent(shared: &Shared, send: &pane_request::Send) -> Reply {
    if send.when_idle {
        return held_until_idle(shared, send);
    }
    let typing = proto::input_event::Send {
        text: send.text.clone(),
        keys: send.keys.clone(),
        enter: send.enter,
    };
    crate::input::send_answered(shared, &send.pane, &typing, send.check_canonical)
}

/// A send held until the pane's agent is idle at an empty prompt, answered once it is held.
fn held_until_idle(shared: &Shared, send: &pane_request::Send) -> Reply {
    if !send.keys.is_empty() {
        return Reply::refused(
            "a send held until the agent is idle types a prompt and presses Return, and presses \
             no other keys; nothing was queued",
        );
    }
    let held = shared.lock().hold_prompt(&send.pane, send.text.clone(), ready_line::Asker::Send);
    match held {
        Ok(()) => {
            shared.doorbell.nudge();
            Reply::done()
        }
        Err(refused) => refused.reply,
    }
}

/// Who a request that turns on who sent it is from.
#[derive(Default)]
struct SentFrom {
    /// The nearest agent or server above the process that sent it.
    sender: Option<attribution::Sender>,
    /// The variable that marks the process as left running by an agent ([`left_running`]).
    left_by: Option<String>,
}

/// Whether `service` can run a saved resume ([`Shared::await_manifests_to_resume`]).
fn resumes_a_session(service: Option<&Service>) -> bool {
    use pane_request::Request as Pane;
    use session_request::Request as Session;
    matches!(
        service,
        Some(
            Service::Pane(proto::PaneRequest { request: Some(Pane::Reopen(_) | Pane::Restart(_)) })
                | Service::Session(proto::SessionRequest { request: Some(Session::ReopenAt(_)) })
        )
    )
}

/// Who a request is from, or the refusal of one that came before anything could say. Read before
/// the session's lock is taken, since the walk reads the process table a process at a time.
///
/// Both the walk and the caller's wake socket need the manifests, so it waits briefly for a starting
/// daemon's: a hook can report the moment a restarted daemon listens.
fn attribute(
    stream: &UnixStream,
    peer: Option<u32>,
    service: Option<&mut Service>,
    shared: &Shared,
) -> Result<SentFrom, Reply> {
    let Some(service) = service else { return Ok(SentFrom::default()) };
    let Some(kind) = attributed(service) else { return Ok(SentFrom::default()) };
    let patience = if kind == Attributed::ForAnyone { Duration::ZERO } else { MANIFESTS_PATIENCE };
    let Some(manifests) = shared.detecting.manifests_within(patience) else {
        let unattributed = |asked| attribution::unattributed(peer, patience, asked);
        return match kind {
            Attributed::ForAnyone => Ok(SentFrom::default()),
            Attributed::Report => {
                unattributed(attribution::Asked::Report);
                Ok(SentFrom::default())
            }
            Attributed::Message => {
                unattributed(attribution::Asked::Request);
                Err(messages::refused_as("", STARTING, STILL_STARTING))
            }
            Attributed::Delegation => {
                unattributed(attribution::Asked::Request);
                Err(Reply::refused(STILL_STARTING))
            }
        };
    };
    if matches!(service, Service::Msg(message) if message.caller == Some(proto::msg_request::Caller::default()))
        && attribution::peer_is_native_window(stream)
    {
        return Ok(SentFrom::default());
    }
    let unfound = match service {
        Service::Msg(message) => messages::choose_wake_socket(shared, &manifests, message),
        _ => None,
    };
    // A token says whose request it is, with no walk.
    if has_token(Some(service)) {
        return Ok(SentFrom::default());
    }
    let Some(peer) = peer else { return Ok(SentFrom::default()) };
    let sender = attribution::sender(peer, &manifests);
    let left_by = match service {
        Service::Msg(message) if sender.is_none() && kind == Attributed::Message => {
            left_running(shared, peer, message, unfound, &manifests)
        }
        _ => None,
    };
    Ok(SentFrom { sender, left_by })
}

/// What can still be told of a msg request whose sender has no agent above it, because the
/// processes between them have gone. One that names no session, sent from the session of a
/// pane's shell, is made that pane's. A declared marker in the environment, or an agent's wake
/// socket with no session found by it, marks a process left running by an agent.
///
/// Neither holds below a pane's own process, which is the person's shell there: no agent is above
/// it, whatever its environment, and after a handoff nothing else is either.
fn left_running(
    shared: &Shared,
    peer: u32,
    request: &mut proto::MsgRequest,
    unfound: Option<String>,
    manifests: &zeno_detect::Manifests,
) -> Option<String> {
    let above = attribution::ancestors(peer);
    let session = shared.lock();
    if session.pane_of_ancestors(&above).is_some() {
        return None;
    }
    if !names_a_session(request)
        && let Some(pane) = session.pane_of_session(peer)
    {
        request.caller.get_or_insert_default().pane = Some(pane.to_string());
    }
    drop(session);
    unfound.or_else(|| {
        let names = manifests
            .adapters()
            .into_iter()
            .filter_map(|(_, adapter)| adapter.adapter.process_marker_environment.as_deref());
        zeno_detect::System::environment_marker(peer, names).map(str::to_string)
    })
}

fn authenticate_report_token(
    shared: &Shared,
    service: &mut Service,
    peer_ancestors: &[u32],
) -> Result<Option<crate::delegation::Authenticated>, Reply> {
    let Service::Pane(proto::PaneRequest { request: Some(pane_request::Request::Report(report)) }) =
        service
    else {
        return Ok(None);
    };
    let Some(token) = report.token.take() else {
        return Ok(None);
    };
    let mut session = shared.lock();
    let actual_pane = session.pane_of_ancestors(peer_ancestors).map(str::to_string);
    let auth = session.authenticate_delegation(&token).map_err(Reply::refused)?;
    if let Some(pane) = actual_pane.as_deref()
        && pane != auth.pane
    {
        return Err(Reply::refused(format!(
            "this process is running inside pane {pane}, so a ZENO_PANE_TOKEN for another pane \
             is not accepted; process ancestry identifies the pane"
        )));
    }
    report.pane.clone_from(&auth.pane);
    Ok(Some(auth))
}

fn has_token(service: Option<&Service>) -> bool {
    match service {
        Some(Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        })) => report.token.is_some(),
        Some(Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::RevokeDelegation(revoke)),
        })) => revoke.token.is_some(),
        Some(Service::Msg(request)) => {
            request.caller.as_ref().is_some_and(|caller| caller.token.is_some())
        }
        _ => false,
    }
}

/// A request that is walked, by what becomes of it before the manifests load, when no walk finds
/// an agent and no pane is known to hold one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attributed {
    /// Taken as from the pane it names, since a hook sends it only once.
    Report,
    /// Refused: taken, it would be the person's, whoever sent it.
    Message,
    /// Answered at once: a msg request answered the same whoever sent it.
    ForAnyone,
    /// Refused: only the agent in a pane may delegate it.
    Delegation,
}

/// Whether `service` names who it is from in a way a walk can contradict or supply. A msg
/// request naming neither a pane nor a wake socket is walked too: one sent from under a pane's agent
/// with `ZENO_PANE` taken out of its environment is that agent's, not the person's. So is one
/// with no caller at all. A peer daemon's link reaches no walk.
fn attributed(service: &Service) -> Option<Attributed> {
    use proto::msg_request::Request as Msg;
    match service {
        Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        }) if report.token.is_none() => Some(Attributed::Report),
        Service::Pane(proto::PaneRequest { request: Some(pane_request::Request::Delegate(_)) }) => {
            Some(Attributed::Delegation)
        }
        Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::RevokeDelegation(revoke)),
        }) if revoke.token.is_none() => Some(Attributed::Delegation),
        Service::Msg(message) => Some(match &message.request {
            None | Some(Msg::Who(_) | Msg::Log(_) | Msg::Groups(_) | Msg::Peer(_)) => {
                Attributed::ForAnyone
            }
            Some(_) => Attributed::Message,
        }),
        _ => None,
    }
}

/// Whether a msg request says which session it is from, by its pane or its wake socket.
fn names_a_session(request: &proto::MsgRequest) -> bool {
    request.caller.as_ref().is_some_and(|caller| {
        caller.pane.as_deref().is_some_and(|pane| !pane.is_empty()) || caller.wake_socket.is_some()
    })
}

/// A msg request from `nearest`, as the daemon takes it. Sent by an agent nested in the pane it
/// names, such as a `claude -p` the pane's agent started, a read or a wait as the pane is refused,
/// since the nested agent's messaging hooks would take the pane's agent's messages, and anything
/// else is narrowed to the addresses that are its to give ([`messages::as_nested`]). A nested
/// session whose own wake socket is a participant's, having joined under a name of its own, reads and
/// posts as that participant. Any other that names no participant is its own pane's, when it is in
/// one.
fn from_agent(
    shared: &Shared,
    request: proto::MsgRequest,
    nearest: &attribution::Nearest,
) -> Result<proto::MsgRequest, Reply> {
    use proto::msg_request::Request;
    let mut request = request;
    let names_itself = names_a_session(&request);
    let caller = request.caller.get_or_insert_default();
    if !names_itself {
        // The sender's own pane, which its environment no longer named.
        caller.pane = shared.lock().pane_of_agent(nearest);
        return Ok(request);
    }
    let named = caller.pane.clone().filter(|pane| !pane.is_empty());
    let nested = named.as_ref().and_then(|pane| {
        shared.lock().nested_in(pane, nearest).map(|own| (pane.clone(), own.to_string()))
    });
    // A post as the person is marked with the pane the walk found, not one the sender named for
    // itself, which could be any pane, or none.
    let as_name = request.caller.as_ref().and_then(|caller| caller.as_name.clone());
    if nested.is_none() && posts_as_the_person(&request) {
        let Some(own) = shared.lock().pane_of_agent(nearest) else {
            return Err(unmarked_as_the_person());
        };
        let caller = request.caller.get_or_insert_default();
        caller.pane = Some(own);
        return Ok(request);
    }
    // One that names a pane not the sender's own would be the person's, were no agent there.
    if nested.is_none() && as_name.is_none() {
        if let Some(own) = shared.lock().pane_of_agent(nearest) {
            request.caller.get_or_insert_default().pane = Some(own);
        }
        return Ok(request);
    }
    let Some((pane, own)) = nested else {
        return Ok(request);
    };
    let caller = request.caller.get_or_insert_default();
    let its_own = caller
        .wake_socket
        .as_ref()
        .is_some_and(|wake_socket| messages::wake_socket_of_its_own(shared, wake_socket, &pane));
    let receives = matches!(request.request, Some(Request::Read(_) | Request::Wait(_)));
    if receives && caller.as_name.is_none() && !its_own {
        return Err(messages::from_nested(&pane, &own, nearest));
    }
    // Kept with its pane, so the post is marked as made through that pane's agent.
    if posts_as_the_person(&request) {
        return Ok(request);
    }
    Ok(messages::as_nested(request, its_own))
}

/// Whether `request` is a post made `--as @human`.
fn posts_as_the_person(request: &proto::MsgRequest) -> bool {
    let as_name = request.caller.as_ref().and_then(|caller| caller.as_name.as_deref());
    matches!(request.request, Some(proto::msg_request::Request::Post(_)))
        && as_name == Some(zeno_msg::HUMAN)
}

/// The refusal of a post as the person from under an agent in no pane this daemon has: there is
/// no pane to mark it with, and unmarked it would read as the person's own.
fn unmarked_as_the_person() -> Reply {
    messages::refused_as(
        "",
        "not_the_human",
        "this post as @human comes from under an agent this daemon has in no pane, so it could \
         not be marked as that agent's and would read as the person's own. Post it from the \
         agent's pane, or without --as @human",
    )
}

/// Whether the client has closed its end: a read that would not wait finds the end of the
/// stream. Peeked, so a request it sent meanwhile stays to be read, and without changing the
/// socket's blocking mode, which its writer thread shares.
fn hung_up(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = 0u8;
    // SAFETY: `byte` is a valid, writable one-byte buffer for the length given, and the
    // descriptor is the stream's, open for as long as `stream` is borrowed.
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    // A reset connection reads as an error rather than as the end; only "nothing yet" is not
    // a caller gone.
    read == 0
        || (read < 0
            && !matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EAGAIN | libc::EINTR)
            ))
}

/// Runs a restart on a thread of its own, and answers it once it is done.
fn answer_later(shared: &Arc<Shared>, outbox: &Outbox, restarting: Restarting, answered: Answered) {
    let (shared, outbox) = (Arc::clone(shared), outbox.clone());
    let name = format!("restart {}", restarting.pane);
    let (pane, helper) = (restarting.pane.clone(), restarting.helper);
    let started = std::thread::Builder::new().name(name).spawn({
        let outbox = outbox.clone();
        let shared = Arc::clone(&shared);
        move || {
            let (reply, _) = restarting.carried_out_for(&shared);
            answer(&shared.lock(), &outbox, reply, answered);
        }
    });
    if let Err(error) = started {
        let reply = Reply::refused(format!(
            "the daemon could not start a thread to restart the agent ({error}), so nothing was \
             done"
        ));
        let mut session = shared.lock();
        if let Some(group) = helper {
            session.helper_not_ended(&pane, group);
        }
        answer(&session, &outbox, reply, answered);
    }
}

/// Starts a pane on a thread of its own, and answers once it is placed. Without a thread the
/// start is refused, which leaves a reopened pane remembered as it was.
fn run_plugin_later(
    shared: &Arc<Shared>,
    outbox: &Outbox,
    asked: crate::plugins::Asked,
    reader_ended: &Arc<AtomicBool>,
    answered: Answered,
) {
    use crate::plugins::{Asked, actions, commands, lua};

    let started = std::thread::Builder::new().name("plugin-call".to_string()).spawn({
        let (shared, outbox) = (Arc::clone(shared), outbox.clone());
        let reader_ended = Arc::clone(reader_ended);
        move || {
            let reply = match asked {
                Asked::RunAction(asked) => actions::control(&shared, *asked),
                Asked::RunCommand(asked) => commands::control(&shared, asked),
                Asked::RunLua(script) => lua::run(&shared, script),
                asked => actions::ask(&shared, asked),
            };
            if reader_ended.load(Ordering::Acquire) {
                shared.plugins.connection_closed(outbox.id);
            }
            answer(&shared.lock(), &outbox, reply, answered);
        }
    });
    if let Err(error) = started {
        let reply = Reply::refused(format!("could not run the plugin request: {error}"));
        answer(&shared.lock(), outbox, reply, answered);
    }
}

fn start_later(shared: &Arc<Shared>, outbox: &Outbox, starting: Box<Starting>, answered: Answered) {
    let slot = Arc::new(Mutex::new(Some(starting)));
    let started = std::thread::Builder::new().name("start".to_string()).spawn({
        let (shared, outbox, slot) = (Arc::clone(shared), outbox.clone(), Arc::clone(&slot));
        move || {
            let Some(mut starting) = poison::lock(&slot, "start").take() else { return };
            let started = starting.start();
            let reply = shared.lock().started(*starting, started);
            answer(&shared.lock(), &outbox, reply, answered);
        }
    });
    if let Err(error) = started
        && let Some(starting) = poison::lock(&slot, "start").take()
    {
        let reply = shared.lock().started(*starting, Err(error));
        answer(&shared.lock(), outbox, reply, answered);
    }
}

/// Runs a request that can take long on a thread of its own, and answers it once it is done.
/// `work` is given a way to ask whether the asker has gone.
fn run_later(
    shared: &Arc<Shared>,
    outbox: &Outbox,
    kind: &str,
    work: impl FnOnce(&Shared, &(dyn Fn() -> bool + Sync)) -> Reply + Send + 'static,
    reader_ended: &Arc<AtomicBool>,
    answered: Answered,
) {
    let (shared, outbox) = (Arc::clone(shared), outbox.clone());
    let reader_ended = Arc::clone(reader_ended);
    let started = std::thread::Builder::new().name(format!("{kind} {}", answered.id)).spawn({
        let shared = Arc::clone(&shared);
        let outbox = outbox.clone();
        move || {
            let gone = || reader_ended.load(Ordering::Acquire) || hung_up(&outbox.stream);
            let reply = work(&shared, &gone);
            let waiting = clock::machine_now();
            let session = shared.lock();
            let answered = Answered { lock: answered.lock + waiting.elapsed(), ..answered };
            answer(&session, &outbox, reply, answered);
        }
    });
    if let Err(error) = started {
        let reply = Reply::refused(format!(
            "the daemon could not start a thread for this request ({error}), so nothing was done"
        ));
        let waiting = clock::machine_now();
        let session = shared.lock();
        let answered = Answered { lock: answered.lock + waiting.elapsed(), ..answered };
        answer(&session, &outbox, reply, answered);
    }
}

/// Queues the answer to a request. Called with the session locked, after the request's events
/// were queued, so they reach a subscriber first.
fn answer(session: &Session, outbox: &Outbox, reply: Reply, answered: Answered) {
    let id = answered.id;
    let answer = proto::Answer {
        id,
        outcome: reply.outcome.into(),
        reason: reply.reason,
        seq: session.seq(),
        detail: reply.detail.map(|detail| *detail),
    };
    let wrap = |answer| proto::ControlMessage {
        message: Some(proto::control_message::Message::Answer(answer)),
    };
    let mut frame = wrap(answer.clone()).encode_to_vec();
    // The client would refuse the frame and drop the connection, and its subscription with it.
    if frame.len() > connection::LARGEST_MESSAGE as usize {
        let reason = format!(
            "the answer would be {} bytes, more than the {} a message may be",
            frame.len(),
            connection::LARGEST_MESSAGE
        );
        log::error(
            "daemon.connection.answer_too_large",
            fields! {
                "connection" => outbox.id,
                "request" => id,
                "bytes" => frame.len(),
                "impact" => "the request is answered refused instead",
                "check" => "this is a bug: whatever built the answer should have bounded it",
            },
        );
        frame = wrap(proto::Answer {
            outcome: proto::Outcome::Refused.into(),
            reason,
            detail: None,
            ..answer
        })
        .encode_to_vec();
    }
    outbox.queue(
        Outbound::Answer(frame.into(), Answered { queued: clock::machine_now(), ..answered }),
        false,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: usize = 1024;

    /// A frame of `FRAME` bytes saying which it was.
    fn numbered(number: u64) -> Arc<[u8]> {
        let mut frame = vec![0u8; FRAME];
        frame[..8].copy_from_slice(&number.to_le_bytes());
        frame.into()
    }

    fn number_of(frame: &[u8]) -> u64 {
        u64::from_le_bytes(frame[..8].try_into().unwrap())
    }

    fn farewell(patience: Duration) -> Farewell {
        Farewell {
            words: Box::new(|at: Position| format!("bye {} {}", at.epoch, at.number).into_bytes()),
            patience,
        }
    }

    /// Pushes numbered frames at epoch 7 until the outbox refuses one, which it has to within
    /// far more than any kernel buffers, and returns how many it took.
    fn push_until_refused(outbox: &Outbox) -> u64 {
        for number in 1..=100_000 {
            if !outbox.push_at(numbered(number), Position { epoch: 7, number }) {
                return number - 1;
            }
        }
        panic!("the outbox never refused a frame from a client that reads nothing");
    }

    /// Everything the client end reads until the daemon's end hangs up.
    fn read_to_end(client: &mut UnixStream) -> Vec<Vec<u8>> {
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut frames = Vec::new();
        while let Ok(Some(frame)) = zeno_frame::read_frame_or_end(client, 1 << 24) {
            frames.push(frame);
        }
        frames
    }

    /// The frames read before the farewell say where the client got to, and the farewell says
    /// the same: nothing, when the budget ran out before the writer wrote a frame.
    fn check_farewell(frames: &[Vec<u8>]) {
        let (last, numbered) = frames.split_last().expect("something was read");
        let numbers: Vec<u64> = numbered.iter().map(|frame| number_of(frame)).collect();
        let reached = numbers.last().copied().unwrap_or(0);
        assert_eq!(numbers, (1..=reached).collect::<Vec<_>>(), "the frames written, in order");
        let epoch = if reached == 0 { 0 } else { 7 };
        assert_eq!(String::from_utf8_lossy(last), format!("bye {epoch} {reached}"));
    }

    #[test]
    fn dropping_ephemeral_frames_keeps_room_for_numbered_events() {
        let read_limit_bytes = u32::try_from(4 * FRAME).unwrap();
        let (daemon_end, mut client) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let outbox =
            Outbox::open_with(&daemon_end, Budget { messages: 4, bytes: 4 * FRAME }, None).unwrap();
        assert!(!outbox.try_push(vec![0; 3 * FRAME].into()));
        assert!(outbox.push(vec![0; 4 * FRAME].into()));
        assert_eq!(
            zeno_frame::read_frame_or_end(&mut client, read_limit_bytes).unwrap().unwrap().len(),
            4 * FRAME
        );
        outbox.flush(Duration::from_secs(10));
        assert!(outbox.try_push(numbered(1)));
        let delivered =
            zeno_frame::read_frame_or_end(&mut client, read_limit_bytes).unwrap().unwrap();
        assert_eq!(number_of(&delivered), 1);
    }

    #[test]
    fn a_connection_past_its_byte_budget_is_told_where_it_got_to_and_hung_up_on() {
        let (daemon_end, mut client) = UnixStream::pair().unwrap();
        let budget = Budget { messages: 100_000, bytes: 8 * FRAME };
        let outbox =
            Outbox::open_with(&daemon_end, budget, Some(farewell(Duration::from_secs(10))))
                .unwrap();
        push_until_refused(&outbox);
        assert!(!outbox.push(numbered(0)), "nothing more is queued once it fell behind");
        check_farewell(&read_to_end(&mut client));
    }

    #[test]
    fn a_connection_past_its_message_budget_is_told_where_it_got_to_and_hung_up_on() {
        let (daemon_end, mut client) = UnixStream::pair().unwrap();
        let budget = Budget { messages: 4, bytes: usize::MAX };
        let outbox =
            Outbox::open_with(&daemon_end, budget, Some(farewell(Duration::from_secs(10))))
                .unwrap();
        push_until_refused(&outbox);
        check_farewell(&read_to_end(&mut client));
    }

    /// Whether bytes are waiting at `client`, peeked so that they stay there unread.
    fn unread_bytes_at(client: &UnixStream) -> bool {
        use std::os::fd::AsRawFd;
        let mut byte = 0u8;
        // SAFETY: `byte` is a valid, writable one-byte buffer for the length given, and the
        // descriptor is the stream's, open for as long as `client` is borrowed.
        let peeked = unsafe {
            libc::recv(
                client.as_raw_fd(),
                (&raw mut byte).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        peeked > 0
    }

    /// A client that never reads again cannot hold the writer forever: it is hung up on without
    /// its farewell once the patience has passed. A frame larger than any socket buffer is what
    /// holds the writer. The queue is filled only once the writer has started on one, because a
    /// writer that has not yet taken a frame when the queue fills finds the socket empty and
    /// rightly writes the farewell to it.
    #[test]
    fn a_connection_that_never_reads_again_is_hung_up_on_without_its_farewell() {
        let (daemon_end, mut client) = UnixStream::pair().unwrap();
        let budget = Budget { messages: 4, bytes: usize::MAX };
        let outbox =
            Outbox::open_with(&daemon_end, budget, Some(farewell(Duration::from_millis(100))))
                .unwrap();
        let larger_than_any_socket_buffer = || vec![0u8; 4 << 20].into();
        assert!(outbox.push(larger_than_any_socket_buffer()));
        zeno_harness::until(
            "the writer to start on the first frame",
            || unread_bytes_at(&client),
            (),
        );
        let mut number = 1;
        while outbox.push(larger_than_any_socket_buffer()) {
            number += 1;
            assert!(number < 100, "the outbox never refused a frame");
        }
        zeno_harness::until(
            "the writer to be hung up on",
            || Arc::strong_count(&outbox.queued) == 1,
            (),
        );
        let frames = read_to_end(&mut client);
        assert!(
            frames.iter().all(|frame| !frame.starts_with(b"bye")),
            "the farewell was written to a client that was not reading"
        );
    }

    #[test]
    fn a_control_connection_is_hung_up_on_at_once_and_told_nothing() {
        let (daemon_end, mut client) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&daemon_end).unwrap();
        push_until_refused(&outbox);
        let frames = read_to_end(&mut client);
        assert!(frames.iter().all(|frame| frame.len() == FRAME), "only the frames queued");
    }
}
