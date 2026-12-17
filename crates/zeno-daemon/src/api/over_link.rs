//! The API carried over a link between daemons (MIP-10, section 6; Fencil:
//! public-api-local-socket-and-cluster-relay), which is how each daemon
//! learns the other's panes and acts on them.
//!
//! Each side reads the other through the other's own API, as any program would: it opens a
//! channel over the link (`PeerFrame.api`), says the API's Hello on it, subscribes to the other's
//! panes and sends it pane requests. The side asked serves the channel as an API connection of
//! its own, over a socket pair, so the API's rules hold across machines as they do on one: a
//! snapshot joins its events without a gap, an answer follows the events its request caused, and
//! an operation id is remembered by the daemon that carries the operation out. That connection
//! hears its own daemon alone ([`Reach::OwnOnly`]), so no machine is sent back what it sent, and
//! a machine linked to two others shows neither to the other.
//!
//! The channel is under the daemon protocol's version rule and not the API's. Only a daemon that
//! speaks [`API_OVER_LINK`] is sent a channel, since an older one drops the frames unread: its
//! machine is shown as too old until a newer app replaces its daemon. Neither side judges the
//! API version the other says, so a breaking API minor on one daemon costs the link nothing, and
//! `crates/zeno-api/tests/feed.rs` holds the messages the channel feeds to the baseline.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use prost::Message;
use zeno_api as api;
use zeno_api::connection::LARGEST_MESSAGE;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::version::API_OVER_LINK;

use super::hub::{Cause, Reach};
use super::linked::{Carrier, Feeding, Lost};
use crate::clock::now_ms;
use crate::messages::peer::Link;
use crate::session::Shared;

/// How long a channel waits for the other daemon's Welcome.
const WELCOMING: Duration = Duration::from_secs(10);

/// How long a carried request waits for its answer. A restart takes several seconds and a page
/// of a pane up to 4 MiB crosses ssh, so this is generous; past it the answer is unknown.
const CARRYING: Duration = Duration::from_mins(1);

/// How long a read of the other machine that ended waits before reading it again, while the link
/// is still up: long enough that a daemon refusing every channel is not asked in a loop.
const REFOLLOWING: Duration = Duration::from_secs(2);

/// How often a read waiting on another link's read of the same machine looks again.
const STANDING_BY: Duration = Duration::from_millis(250);

/// The correlation id of a read's own subscribe, which no carried request takes.
const SUBSCRIBING: &str = "subscribe";

/// How many bytes a channel this daemon serves may have waiting for its connection. A daemon
/// reading this one sends one request at a time, the largest a canvas's document, so only a peer
/// misbehaving comes near it.
const SERVED_BYTES: usize = 2 * LARGEST_MESSAGE as usize;

/// How many bytes a channel this daemon reads may have waiting for its reader: the API's own
/// budget for a client, which the daemon serving the channel holds its side to as well.
const READ_BYTES: usize = 2 * LARGEST_MESSAGE as usize;

/// What a frame waiting on a channel is charged on top of its bytes, so that a flood of empty
/// frames is bounded too.
const FRAME_CHARGE: usize = 64;

/// How many channels the other daemon may have this one serving on a link, counting each until
/// its last worker has finished. It needs one, and a second for a moment while it reads again.
const SERVED_AT_MOST: usize = 4;

/// The channels open on one link, both those this daemon opened and those the other did.
#[derive(Debug, Default)]
pub(crate) struct Channels {
    open: Mutex<Open>,
    next: AtomicU64,
    /// Channels the other daemon opened whose workers have not all finished, open or not.
    serving: Arc<AtomicUsize>,
}

/// Each open channel's inlet, by who opened the channel, this daemon (`true`) or the other, and
/// its number.
type Open = HashMap<(bool, u64), Inlet>;

/// Who called each action or command the other daemon carried here on one channel, by the
/// correlation id of its request, until the request is handled (`docs/contracts.md`, section
/// 6.5). The public request has no field for it.
#[derive(Debug, Default)]
pub(crate) struct CarriedCalls(Mutex<HashMap<String, proto::CarriedAction>>);

impl CarriedCalls {
    /// The most held at once: a daemon carries one request at a time on a channel, so more is a
    /// daemon misbehaving, and what is past this is dropped and the request runs as `api`'s.
    const AT_MOST: usize = 64;

    fn note(&self, frame: &[u8], carried: proto::CarriedAction) {
        let Ok(request) = api::Request::decode(frame) else { return };
        let mut held = poison::lock(&self.0, "daemon.api.carried_calls");
        if held.len() < Self::AT_MOST {
            held.insert(request.correlation, carried);
        }
    }

    pub(crate) fn take(&self, correlation: &str) -> Option<proto::CarriedAction> {
        poison::lock(&self.0, "daemon.api.carried_calls").remove(correlation)
    }
}

/// Where one channel's frames go, as the link's reader hands them over.
#[derive(Debug)]
struct Inlet {
    sender: Sender<Vec<u8>>,
    /// Bytes handed over and not yet taken, which the reader never lets pass `budget`.
    queued: Arc<AtomicUsize>,
    budget: usize,
    /// For a channel this daemon serves, its connection's socket, shut down to end the channel
    /// at once whatever its workers are waiting on.
    socket: Option<UnixStream>,
    /// For a channel this daemon serves, who called what the other daemon carries on it.
    carried: Option<Arc<CarriedCalls>>,
}

impl Inlet {
    /// Hands `frame` over, or says it would pass the channel's budget. Never waits: the link's
    /// reader carries every channel and every message.
    fn pass(&self, frame: Vec<u8>) -> bool {
        let size = charge(&frame);
        if self.queued.fetch_add(size, Ordering::AcqRel) + size > self.budget {
            self.queued.fetch_sub(size, Ordering::AcqRel);
            return false;
        }
        if self.sender.send(frame).is_err() {
            self.queued.fetch_sub(size, Ordering::AcqRel);
        }
        true
    }

    fn close(&self) {
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// What a channel's inlet hands over, taken off its budget as it is taken.
#[derive(Debug)]
struct Outlet {
    received: Receiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
}

impl Outlet {
    fn recv_timeout(&self, within: Duration) -> Result<Vec<u8>, RecvTimeoutError> {
        self.received.recv_timeout(within).inspect(|frame| self.took(frame))
    }

    fn recv(&self) -> Result<Vec<u8>, mpsc::RecvError> {
        self.received.recv().inspect(|frame| self.took(frame))
    }

    fn took(&self, frame: &[u8]) {
        self.queued.fetch_sub(charge(frame), Ordering::AcqRel);
    }
}

fn charge(frame: &[u8]) -> usize {
    frame.len() + FRAME_CHARGE
}

fn channel(budget: usize, socket: Option<UnixStream>) -> (Inlet, Outlet) {
    let (sender, received) = mpsc::channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let inlet = Inlet { sender, queued: Arc::clone(&queued), budget, socket, carried: None };
    (inlet, Outlet { received, queued })
}

/// Holds one of the channels the other daemon has this one serving, until every worker that
/// holds a clone of it has finished.
#[derive(Debug)]
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Channels {
    fn open(&self) -> MutexGuard<'_, Open> {
        poison::lock(&self.open, "daemon.peer.channels")
    }

    /// A channel of this daemon's, and what the other daemon sends on it.
    fn ours(&self) -> (u64, Outlet) {
        let channel = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (inlet, outlet) = self::channel(READ_BYTES, None);
        self.open().insert((true, channel), inlet);
        (channel, outlet)
    }

    /// Ends one channel at once.
    fn end(&self, key: (bool, u64)) {
        if let Some(inlet) = self.open().remove(&key) {
            inlet.close();
        }
    }

    /// Ends every channel, as a link that has gone must.
    pub(crate) fn close_all(&self) {
        for (_, inlet) in self.open().drain() {
            inlet.close();
        }
    }
}

/// A frame of a channel, which the link's reader hands over as it arrives. Nothing here writes
/// to the link, which a write blocked on the other daemon would hold up.
pub(crate) fn received(shared: &Arc<Shared>, link: &Arc<Link>, frame: proto::ApiFrame) {
    let key = (frame.yours, frame.channel);
    if frame.end {
        link.channels.end(key);
        return;
    }
    let mut bytes = Some(frame.frame);
    let carried = frame.carried;
    let passed = link.channels.open().get(&key).map(|inlet| {
        let frame = bytes.take().unwrap_or_default();
        if let (Some(calls), Some(carried)) = (&inlet.carried, carried) {
            calls.note(&frame, carried);
        }
        inlet.pass(frame)
    });
    match passed {
        Some(true) => {}
        Some(false) => {
            // Ending it is what tells the other daemon: the worker that sends this channel's
            // frames says so as it finishes, or the reader of ours sees the channel go.
            link.channels.end(key);
            log::warn(
                "daemon.api.link_channel_full",
                fields! {
                    "machine" => link.peer.name,
                    "channel" => frame.channel,
                    "impact" => "the channel is ended; a read of panes over it starts again, and \
                                 a request carried on it is answered unknown",
                    "check" => "whether this daemon stalled, or the other sent far more than one \
                                request at a time",
                },
            );
        }
        None if frame.yours => {}
        // A daemon too old for the feed is shown none of this one's panes or groups either. One
        // that old opens no channel, so this is only said of a daemon that misstates itself.
        None if link.speaks.minor < API_OVER_LINK => {}
        // Unanswered: the other daemon's read waits out its Welcome and asks again later, and
        // nothing here waits on a writer the other daemon may have stopped draining.
        None if link.channels.serving.load(Ordering::Acquire) >= SERVED_AT_MOST => {
            log::warn(
                "daemon.api.link_channels_refused",
                fields! {
                    "machine" => link.peer.name,
                    "at_most" => SERVED_AT_MOST,
                    "impact" => "the other daemon's new channel is left unanswered, and its read \
                                 of this machine waits and asks again",
                    "check" => "whether the other daemon opens channels without ending them",
                },
            );
        }
        None => serve(shared, link, frame.channel, &bytes.unwrap_or_default()),
    }
}

fn send(link: &Link, channel: u64, yours: bool, frame: Vec<u8>) -> std::io::Result<()> {
    link.send_api(proto::ApiFrame { channel, yours, frame, end: false, carried: None })
}

fn end(link: &Link, channel: u64, yours: bool) {
    let _ = link.send_api(proto::ApiFrame {
        channel,
        yours,
        frame: Vec::new(),
        end: true,
        carried: None,
    });
}

// ---------------------------------------------------------------------------------------------
// Serving the other daemon

/// Serves a channel the other daemon opened with `hello`, as an API connection of this daemon's
/// that hears this daemon alone.
fn serve(shared: &Arc<Shared>, link: &Arc<Link>, channel: u64, hello: &[u8]) {
    link.channels.serving.fetch_add(1, Ordering::AcqRel);
    let slot = Arc::new(Slot(Arc::clone(&link.channels.serving)));
    let started = (|| -> std::io::Result<()> {
        let (ours, theirs) = UnixStream::pair()?;
        let (mut writing, mut reading) = (theirs.try_clone()?, theirs.try_clone()?);
        let (mut inlet, inbound) = self::channel(SERVED_BYTES, Some(theirs));
        let carried = Arc::new(CarriedCalls::default());
        inlet.carried = Some(Arc::clone(&carried));
        link.channels.open().insert((false, channel), inlet);
        let held = Arc::clone(&slot);
        std::thread::Builder::new().name("link-api-in".to_string()).spawn(move || {
            let _held = held;
            while let Ok(frame) = inbound.recv() {
                if zeno_frame::write_frame(&mut writing, &frame).is_err() {
                    break;
                }
            }
            let _ = writing.shutdown(std::net::Shutdown::Both);
        })?;
        let (serving, hello, held) = (Arc::clone(shared), hello.to_vec(), Arc::clone(&slot));
        std::thread::Builder::new().name("link-api".to_string()).spawn(move || {
            let _held = held;
            super::serve_as(ours, &hello, &serving, Reach::OwnOnly, Some(carried));
        })?;
        let (link, held) = (Arc::clone(link), Arc::clone(&slot));
        std::thread::Builder::new().name("link-api-out".to_string()).spawn(move || {
            let _held = held;
            while let Ok(Some(frame)) = zeno_frame::read_frame_or_end(&mut reading, LARGEST_MESSAGE)
            {
                if send(&link, channel, true, frame).is_err() {
                    break;
                }
            }
            link.channels.end((false, channel));
            end(&link, channel, true);
        })?;
        Ok(())
    })();
    drop(slot);
    if let Err(error) = started {
        // Unanswered, as a refused channel is: the other daemon waits out its Welcome.
        link.channels.end((false, channel));
        log::error(
            "daemon.api.link_not_served",
            fields! {
                "machine" => link.peer.name,
                "error" => error,
                "impact" => "that machine's daemon cannot read this one's panes, and its programs \
                             do not see them; it asks again shortly",
                "check" => "whether the daemon is out of threads or descriptors",
            },
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Reading the other daemon

/// Reads the panes of the daemon at the other end of `link`, for as long as the link lasts.
pub(crate) fn follow(shared: &Arc<Shared>, link: &Arc<Link>) {
    if link.speaks.minor < API_OVER_LINK || link.speaks.major != proto::version::PROTOCOL.major {
        log::warn(
            "daemon.api.link_too_old",
            fields! {
                "machine" => link.peer.name,
                "speaks" => format!("{}.{}", link.speaks.major, link.speaks.minor),
                "impact" => "that machine is shown as too old: none of its panes or groups are \
                             in this daemon's API, so programs using it do not see or reach \
                             them, and no verb is sent to it; messages still cross the link",
                "check" => "the Zeno version on that machine: it needs one whose daemon speaks \
                            protocol 1.20 or later, and a newer app taking its panes over \
                            replaces the daemon",
            },
        );
        shared.api.linked.too_old(&shared.api, &link.peer.name, now_ms());
        return;
    }
    let (following, shared) = (Arc::clone(link), Arc::clone(shared));
    let started = std::thread::Builder::new().name("link-follow".to_string()).spawn(move || {
        let link = following;
        let mut said = None::<String>;
        while !link.is_closed() {
            match follow_once(&shared, &link) {
                Ok(()) => said = None,
                Err(Stop::Never(why)) => {
                    log::warn(
                        "daemon.api.link_unread",
                        fields! {
                            "machine" => link.peer.name,
                            "why" => why,
                            "impact" => "that machine's panes are not in this daemon's API for as \
                                         long as this link lasts",
                            "check" => "the Zeno versions on both machines",
                        },
                    );
                    return;
                }
                Err(Stop::Again(why)) => {
                    if said.as_ref() != Some(&why) {
                        log::info(
                            "daemon.api.link_read_ended",
                            fields! { "machine" => link.peer.name, "why" => why },
                        );
                    }
                    said = Some(why);
                }
            }
            pause(&link, REFOLLOWING);
        }
    });
    if let Err(error) = started {
        log::error(
            "daemon.api.link_not_read",
            fields! {
                "machine" => link.peer.name,
                "error" => error,
                "impact" => "that machine's panes are not in this daemon's API",
                "check" => "whether the daemon is out of threads",
            },
        );
    }
}

fn pause(link: &Link, wait: Duration) {
    let step = Duration::from_millis(50);
    let mut slept = Duration::ZERO;
    while slept < wait && !link.is_closed() {
        std::thread::sleep(step);
        slept += step;
    }
}

/// Why a read of the other daemon ended.
enum Stop {
    /// It may work if tried again, while the link lasts.
    Again(String),
    /// It never will on this link.
    Never(String),
}

/// One read of the other daemon: a channel, its Welcome, a subscription to its panes, and every
/// event after it, until the channel ends.
fn follow_once(shared: &Arc<Shared>, link: &Arc<Link>) -> Result<(), Stop> {
    let (channel, inbound) = link.channels.ours();
    let follower = Arc::new(Follower {
        link: Arc::clone(link),
        channel,
        pending: Mutex::new(Pending::default()),
        next: AtomicU64::new(1),
    });
    let read = read_through(shared, link, &follower, &inbound);
    follower.stop();
    link.channels.end((true, channel));
    end(link, channel, false);
    read
}

fn read_through(
    shared: &Arc<Shared>,
    link: &Arc<Link>,
    follower: &Arc<Follower>,
    inbound: &Outlet,
) -> Result<(), Stop> {
    let hello = api::Hello {
        kind: api::Kind::Api.into(),
        api: Some(super::said_api()),
        client: Some(api::Client {
            // A name of the grammar programs' names have, since the daemon it reaches keeps the
            // operation ids this daemon carries there by it.
            name: format!("zeno-daemon.{}", shared.api.source().daemon),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }),
    };
    send(link, follower.channel, false, hello.encode_to_vec())
        .map_err(|error| Stop::Again(format!("the Hello could not be sent: {error}")))?;
    let answer = match inbound.recv_timeout(WELCOMING) {
        Ok(frame) => api::HelloAnswer::decode(frame.as_slice())
            .map_err(|error| Stop::Never(format!("its answer to Hello did not decode: {error}")))?,
        Err(RecvTimeoutError::Timeout) => {
            return Err(Stop::Again(format!("no answer to Hello within {WELCOMING:?}")));
        }
        Err(RecvTimeoutError::Disconnected) => {
            return Err(Stop::Again("the link ended".to_string()));
        }
    };
    let welcome = match answer.answer {
        Some(api::hello_answer::Answer::Welcome(welcome)) => welcome,
        Some(api::hello_answer::Answer::Refused(refused)) => {
            return Err(Stop::Never(format!("it refused this daemon: {}", refused.reason)));
        }
        None => return Err(Stop::Never("it answered Hello with nothing".to_string())),
    };
    let api_said = welcome.api.unwrap_or_default();
    log::info(
        "daemon.api.link_reading",
        fields! { "machine" => link.peer.name, "api" => api_said.to_string() },
    );
    let mut machine = welcome.machine.unwrap_or_default();
    // What the person called it in their config, and what its members' names here end in
    // (`critic@winbox`), rather than the host name it gives itself.
    machine.name.clone_from(&link.peer.name);
    let identity = machine.source.as_ref().map(|source| source.daemon.clone()).unwrap_or_default();
    if identity.is_empty() || identity == shared.api.source().daemon {
        return Err(Stop::Never(format!(
            "its daemon calls itself {identity:?}, which is this daemon or nobody"
        )));
    }
    let configured = link.configured_stop.as_deref().map(|stop| (link.peer.name.as_str(), stop));
    let feeding = loop {
        if link.is_closed() || configured.is_some_and(|(_, stop)| stop.load(Ordering::Acquire)) {
            return Err(Stop::Again("the link ended".to_string()));
        }
        let carrier: Arc<dyn Carrier> = Arc::clone(follower) as Arc<dyn Carrier>;
        let peer = link.peer.clone();
        if let Some(feeding) = shared.api.linked.claim(
            &shared.api,
            machine.clone(),
            carrier,
            peer,
            now_ms(),
            configured,
        ) {
            break feeding;
        }
        // Another link reads this machine: this one stands by until that one ends.
        match inbound.recv_timeout(STANDING_BY) {
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Stop::Again("the link ended".to_string()));
            }
        }
    };
    let fed = feed(shared, link, follower, inbound, &feeding);
    // Its pending requests are unknown from here, and new ones are not sent.
    follower.stop();
    shared.api.linked.lost(&shared.api, &feeding, now_ms());
    fed
}

/// Subscribes to the other daemon's panes, and takes its snapshot and every event after it into
/// the view, until the channel ends.
fn feed(
    shared: &Shared,
    link: &Link,
    follower: &Follower,
    inbound: &Outlet,
    feeding: &Feeding,
) -> Result<(), Stop> {
    let subscribe = |topics: &[api::Topic]| {
        let request = api::Request {
            correlation: SUBSCRIBING.to_string(),
            request: Some(api::request::Request::Api(api::ApiRequest {
                request: Some(api::api_request::Request::Subscribe(api::Subscribe {
                    topics: topics.iter().map(|topic| (*topic).into()).collect(),
                })),
            })),
        };
        send(link, follower.channel, false, request.encode_to_vec())
            .map_err(|error| Stop::Again(format!("the subscribe could not be sent: {error}")))
    };
    // Its groups too, which a daemon whose channels serve panes alone refuses: then its panes.
    let mut groups = true;
    subscribe(&[api::Topic::Panes, api::Topic::Messages])?;
    let mut at: Option<(u64, u64)> = None;
    loop {
        let frame = inbound.recv().map_err(|_| Stop::Again("the link ended".to_string()))?;
        let message = api::DaemonMessage::decode(frame.as_slice())
            .map_err(|error| Stop::Again(format!("a frame did not decode: {error}")))?
            .message;
        match message {
            // Refused for any reason, its panes are still worth having: a daemon that serves its
            // channels panes alone refuses it as unsupported, and one whose groups are too many
            // for one snapshot refuses it as too large.
            Some(api::daemon_message::Message::Answer(answer))
                if answer.correlation == SUBSCRIBING
                    && groups
                    && answer.outcome() == api::Outcome::Refused =>
            {
                if answer.refusal() != api::Refusal::Unsupported {
                    log::warn(
                        "daemon.api.link_groups_refused",
                        fields! {
                            "machine" => link.peer.name,
                            "reason" => answer.reason,
                            "impact" => "its panes are shown and driven from here, and its groups \
                                         are not: a client here sees none of its conversations",
                            "check" => "the link reads its groups again when it next comes up; \
                                        if the reason is size, that machine holds more groups \
                                        than one snapshot carries",
                        },
                    );
                }
                groups = false;
                subscribe(&[api::Topic::Panes])?;
            }
            Some(api::daemon_message::Message::Answer(answer))
                if answer.correlation == SUBSCRIBING =>
            {
                let Some(api::answer::Detail::Snapshot(snapshot)) = answer.detail else {
                    return Err(Stop::Never(format!(
                        "it refused to show its panes: {}",
                        answer.reason
                    )));
                };
                at = Some((snapshot.epoch, snapshot.through));
                received_snapshot(shared, feeding, snapshot, groups);
            }
            Some(api::daemon_message::Message::Answer(answer)) => follower.answered(answer),
            Some(api::daemon_message::Message::Event(event)) => {
                let Some((epoch, number)) = at else { continue };
                if event.epoch != epoch || event.number != number + 1 {
                    return Err(Stop::Again(format!(
                        "its events skipped from {number} to {} of epoch {}",
                        event.number, event.epoch
                    )));
                }
                at = Some((epoch, event.number));
                let cause = follower.cause_of(&event.correlation);
                let group_changed = matches!(
                    event.event,
                    Some(api::event::Event::GroupMade(_) | api::event::Event::GroupDeleted(_))
                );
                let reopened = matches!(
                    &event.event,
                    Some(api::event::Event::PaneAppeared(appeared))
                        if appeared.pane.as_ref().is_some_and(|pane| pane.reopened_after.is_some())
                );
                shared.api.linked.heard(&shared.api, feeding, event, cause.as_ref(), now_ms());
                if reopened {
                    shared.doorbell.nudge();
                }
                if group_changed {
                    crate::messages::refresh_conversation_targets(shared);
                }
            }
            Some(api::daemon_message::Message::Ended(ended)) => {
                return Err(Stop::Again(format!(
                    "its daemon ended the channel ({:?}): {}",
                    ended.reason(),
                    ended.detail
                )));
            }
            // Only a connection that published an overlay hears about it, and this one does not.
            Some(api::daemon_message::Message::OverlayFeedback(_)) | None => {}
        }
    }
}

fn received_snapshot(
    shared: &Shared,
    feeding: &Feeding,
    mut snapshot: api::Snapshot,
    groups: bool,
) {
    let own = snapshot
        .sources
        .iter()
        .find(|status| status.source.as_ref().is_some_and(|s| s.daemon == feeding.machine))
        .map_or(api::SourceState::Current, api::SourceStatus::state);
    if !groups {
        snapshot.groups.clear();
    }
    let reopened = snapshot.panes.iter().any(|pane| pane.reopened_after.is_some());
    shared.api.linked.caught_up(&shared.api, feeding, snapshot, own, now_ms());
    if reopened {
        shared.doorbell.nudge();
    }
    crate::messages::refresh_conversation_targets(shared);
}

/// The requests a read of the other daemon carries there, waiting for their answers.
#[derive(Debug)]
struct Follower {
    link: Arc<Link>,
    channel: u64,
    pending: Mutex<Pending>,
    next: AtomicU64,
}

#[derive(Debug, Default)]
struct Pending {
    /// By the correlation id each was sent there with.
    waiting: HashMap<String, Waiting>,
    /// The read has ended: nothing more is sent.
    stopped: bool,
}

#[derive(Debug)]
struct Waiting {
    answer: Sender<api::Answer>,
    /// The request here that its events are published as caused by.
    cause: Cause,
}

impl Follower {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        poison::lock(&self.pending, "daemon.api.carrying")
    }

    /// Nothing more is sent, and what waits for an answer is answered unknown.
    fn stop(&self) {
        let mut pending = self.pending();
        pending.stopped = true;
        pending.waiting.clear();
    }

    fn cause_of(&self, correlation: &str) -> Option<Cause> {
        if correlation.is_empty() {
            return None;
        }
        self.pending().waiting.get(correlation).map(|waiting| waiting.cause.clone())
    }

    fn answered(&self, answer: api::Answer) {
        if let Some(waiting) = self.pending().waiting.remove(&answer.correlation) {
            let _ = waiting.answer.send(answer);
        }
    }
}

impl Carrier for Follower {
    fn carry(
        &self,
        mut request: api::Request,
        cause: Cause,
        carried: Option<proto::CarriedAction>,
    ) -> Result<api::Answer, Lost> {
        let correlation = format!("r{}", self.next.fetch_add(1, Ordering::Relaxed));
        request.correlation.clone_from(&correlation);
        let (answer, answered) = mpsc::channel();
        {
            let mut pending = self.pending();
            if pending.stopped {
                return Err(Lost::NotSent("the link to that machine has just ended".to_string()));
            }
            pending.waiting.insert(correlation.clone(), Waiting { answer, cause });
        }
        let patience = if super::runs_plugin(&request) {
            proto::PLUGIN_RUN_PATIENCE.saturating_sub(Duration::from_secs(5))
        } else {
            CARRYING
        };
        let frame = proto::ApiFrame {
            channel: self.channel,
            yours: false,
            frame: request.encode_to_vec(),
            end: false,
            carried,
        };
        if let Err(error) = self.link.send_api(frame) {
            self.pending().waiting.remove(&correlation);
            return Err(Lost::NotSent(format!("it could not be sent over the link: {error}")));
        }
        match answered.recv_timeout(patience) {
            Ok(answer) => Ok(answer),
            Err(RecvTimeoutError::Timeout) => {
                self.pending().waiting.remove(&correlation);
                Err(Lost::Unknown(format!("it was sent and no answer came within {patience:?}")))
            }
            Err(RecvTimeoutError::Disconnected) => Err(Lost::Unknown(
                "it was sent and the link to that machine ended before its answer came".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_takes_frames_up_to_its_budget_in_bytes_and_frees_what_is_taken() {
        let (inlet, outlet) = channel(2 * FRAME_CHARGE + 10, None);
        assert!(inlet.pass(vec![0; 6]));
        assert!(!inlet.pass(vec![0; 6]), "twelve bytes and two frames waiting would pass it");
        assert!(inlet.pass(vec![0; 4]));
        assert_eq!(outlet.recv().unwrap().len(), 6);
        assert!(inlet.pass(vec![0; 6]), "what was taken is off the budget");
        assert!(!inlet.pass(Vec::new()), "an empty frame is charged too");
    }
}
