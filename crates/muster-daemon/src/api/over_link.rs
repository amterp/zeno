//! The API carried over a link between daemons (MIP-10, section 6), which is how each daemon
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
//! Only a daemon that speaks [`API_OVER_LINK`] is sent a channel, since an older one drops the
//! frames unread; its machine is not in this daemon's API until it is updated.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use muster_api as api;
use muster_api::connection::LARGEST_MESSAGE;
use muster_api::version::{API, understands};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto as proto;
use muster_daemon_proto::version::API_OVER_LINK;
use prost::Message;

use super::hub::{Cause, Reach};
use super::linked::{Carrier, Feeding, Lost};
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

/// How many frames a channel this daemon serves may have waiting for its connection. A daemon
/// reading this one sends one request at a time, so only a peer misbehaving comes near it.
const SERVED_QUEUE: usize = 64;

/// How many frames a channel this daemon reads may have waiting for its reader: the API's own
/// budget for a client, which the daemon at the other end holds its side to as well.
const READ_QUEUE: usize = 4096;

/// How many channels the other daemon may have open on one link. It needs one, and a second
/// for a moment while it reads again.
const SERVED_AT_MOST: usize = 4;

/// The channels open on one link, both those this daemon opened and those the other did.
#[derive(Debug, Default)]
pub(crate) struct Channels {
    open: Mutex<Open>,
    next: AtomicU64,
}

/// What arrives on each open channel goes to its sender, by who opened the channel, this daemon
/// (`true`) or the other, and its number. Dropping a sender ends its channel's reader.
type Open = HashMap<(bool, u64), SyncSender<Vec<u8>>>;

impl Channels {
    fn open(&self) -> MutexGuard<'_, Open> {
        poison::lock(&self.open, "daemon.peer.channels")
    }

    /// A channel of this daemon's, and what the other daemon sends on it.
    fn ours(&self) -> (u64, Receiver<Vec<u8>>) {
        let channel = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, received) = mpsc::sync_channel(READ_QUEUE);
        self.open().insert((true, channel), sender);
        (channel, received)
    }

    /// Ends every channel, as a link that has gone must.
    pub(crate) fn close_all(&self) {
        self.open().clear();
    }
}

/// A frame of a channel, which the link's reader hands over as it arrives.
pub(crate) fn received(shared: &Arc<Shared>, link: &Arc<Link>, frame: proto::ApiFrame) {
    let key = (frame.yours, frame.channel);
    if frame.end {
        link.channels.open().remove(&key);
        return;
    }
    let (sender, served) = {
        let open = link.channels.open();
        let served = open.keys().filter(|(ours, _)| !ours).count();
        (open.get(&key).cloned(), served)
    };
    match sender {
        // Never waits: the link's reader carries every channel and every message.
        Some(sender) => match sender.try_send(frame.frame) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                link.channels.open().remove(&key);
                end(link, frame.channel, !frame.yours);
                log::warn(
                    "daemon.api.link_channel_full",
                    fields! {
                        "machine" => link.peer.name,
                        "channel" => frame.channel,
                        "impact" => "the channel is ended; a read of panes over it starts again, \
                                     and a request carried on it is answered unknown",
                        "check" => "whether this daemon stalled, or the other sent far more than \
                                    one request at a time",
                    },
                );
            }
        },
        None if !frame.yours && served >= SERVED_AT_MOST => {
            end(link, frame.channel, true);
            log::warn(
                "daemon.api.link_channels_refused",
                fields! {
                    "machine" => link.peer.name,
                    "open" => served,
                    "impact" => "the other daemon's new channel is ended unserved",
                    "check" => "whether the other daemon opens channels without ending them",
                },
            );
        }
        None if !frame.yours => serve(shared, link, frame.channel, &frame.frame),
        // One of ours that has ended: what it still had coming is not wanted.
        None => {}
    }
}

fn send(link: &Link, channel: u64, yours: bool, frame: Vec<u8>) -> std::io::Result<()> {
    link.send_api(proto::ApiFrame { channel, yours, frame, end: false })
}

fn end(link: &Link, channel: u64, yours: bool) {
    let _ = link.send_api(proto::ApiFrame { channel, yours, frame: Vec::new(), end: true });
}

// ---------------------------------------------------------------------------------------------
// Serving the other daemon

/// Serves a channel the other daemon opened with `hello`, as an API connection of this daemon's
/// that hears this daemon alone.
fn serve(shared: &Arc<Shared>, link: &Arc<Link>, channel: u64, hello: &[u8]) {
    let started = (|| -> std::io::Result<()> {
        let (ours, theirs) = UnixStream::pair()?;
        let (mut writing, mut reading) = (theirs.try_clone()?, theirs);
        let (to_connection, inbound) = mpsc::sync_channel::<Vec<u8>>(SERVED_QUEUE);
        link.channels.open().insert((false, channel), to_connection);
        std::thread::Builder::new().name("link-api-in".to_string()).spawn(move || {
            for frame in inbound {
                if muster_frame::write_frame(&mut writing, &frame).is_err() {
                    break;
                }
            }
            let _ = writing.shutdown(std::net::Shutdown::Both);
        })?;
        let (serving, hello) = (Arc::clone(shared), hello.to_vec());
        std::thread::Builder::new()
            .name("link-api".to_string())
            .spawn(move || super::serve_as(ours, &hello, &serving, Reach::OwnOnly))?;
        let link = Arc::clone(link);
        std::thread::Builder::new().name("link-api-out".to_string()).spawn(move || {
            while let Ok(Some(frame)) =
                muster_frame::read_frame_or_end(&mut reading, LARGEST_MESSAGE)
            {
                if send(&link, channel, true, frame).is_err() {
                    break;
                }
            }
            link.channels.open().remove(&(false, channel));
            end(&link, channel, true);
            let _ = reading.shutdown(std::net::Shutdown::Both);
        })?;
        Ok(())
    })();
    if let Err(error) = started {
        link.channels.open().remove(&(false, channel));
        end(link, channel, true);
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
                "impact" => "that machine's panes are not in this daemon's API, so programs \
                             using it do not see or reach them; messages still cross the link",
                "check" => "the Muster version on that machine: it needs one whose daemon speaks \
                            protocol 1.20 or later",
            },
        );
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
                            "check" => "the Muster versions on both machines",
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
    link.channels.open().remove(&(true, channel));
    end(link, channel, false);
    read
}

fn read_through(
    shared: &Arc<Shared>,
    link: &Arc<Link>,
    follower: &Arc<Follower>,
    inbound: &Receiver<Vec<u8>>,
) -> Result<(), Stop> {
    let hello = api::Hello {
        kind: api::Kind::Api.into(),
        api: Some(API),
        client: Some(api::Client {
            name: format!("muster-daemon {}", shared.api.source().daemon),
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
    understands(&welcome.api.unwrap_or_default()).map_err(Stop::Never)?;
    let machine = welcome.machine.unwrap_or_default();
    let identity = machine.source.as_ref().map(|source| source.daemon.clone()).unwrap_or_default();
    if identity.is_empty() || identity == shared.api.source().daemon {
        return Err(Stop::Never(format!(
            "its daemon calls itself {identity:?}, which is this daemon or nobody"
        )));
    }
    let feeding = loop {
        let carrier: Arc<dyn Carrier> = Arc::clone(follower) as Arc<dyn Carrier>;
        if let Some(feeding) = shared.linked.claim(&shared.api, machine.clone(), carrier, now_ms())
        {
            break feeding;
        }
        if link.is_closed() {
            return Err(Stop::Again("the link ended".to_string()));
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
    shared.linked.lost(&shared.api, &feeding, now_ms());
    fed
}

/// Subscribes to the other daemon's panes, and takes its snapshot and every event after it into
/// the view, until the channel ends.
fn feed(
    shared: &Shared,
    link: &Link,
    follower: &Follower,
    inbound: &Receiver<Vec<u8>>,
    feeding: &Feeding,
) -> Result<(), Stop> {
    let subscribe = api::Request {
        correlation: SUBSCRIBING.to_string(),
        request: Some(api::request::Request::Api(api::ApiRequest {
            request: Some(api::api_request::Request::Subscribe(api::Subscribe {
                topics: vec![api::Topic::Panes.into()],
            })),
        })),
    };
    send(link, follower.channel, false, subscribe.encode_to_vec())
        .map_err(|error| Stop::Again(format!("the subscribe could not be sent: {error}")))?;
    let mut at: Option<(u64, u64)> = None;
    loop {
        let frame = inbound.recv().map_err(|_| Stop::Again("the link ended".to_string()))?;
        let message = api::DaemonMessage::decode(frame.as_slice())
            .map_err(|error| Stop::Again(format!("a frame did not decode: {error}")))?
            .message;
        match message {
            Some(api::daemon_message::Message::Answer(answer))
                if answer.correlation == SUBSCRIBING =>
            {
                let Some(api::answer::Detail::Snapshot(snapshot)) = answer.detail else {
                    return Err(Stop::Never(format!(
                        "it refused to show its panes: {}",
                        answer.reason
                    )));
                };
                let own = snapshot
                    .sources
                    .iter()
                    .find(|status| {
                        status.source.as_ref().is_some_and(|s| s.daemon == feeding.machine)
                    })
                    .map_or(api::SourceState::Current, api::SourceStatus::state);
                at = Some((snapshot.epoch, snapshot.through));
                shared.linked.caught_up(&shared.api, feeding, snapshot.panes, own, now_ms());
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
                shared.linked.heard(&shared.api, feeding, event, cause.as_ref(), now_ms());
            }
            Some(api::daemon_message::Message::Ended(ended)) => {
                return Err(Stop::Again(format!(
                    "its daemon ended the channel ({:?}): {}",
                    ended.reason(),
                    ended.detail
                )));
            }
            None => {}
        }
    }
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
    fn carry(&self, mut request: api::Request, cause: Cause) -> Result<api::Answer, Lost> {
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
        if let Err(error) = send(&self.link, self.channel, false, request.encode_to_vec()) {
            self.pending().waiting.remove(&correlation);
            return Err(Lost::NotSent(format!("it could not be sent over the link: {error}")));
        }
        match answered.recv_timeout(CARRYING) {
            Ok(answer) => Ok(answer),
            Err(RecvTimeoutError::Timeout) => {
                self.pending().waiting.remove(&correlation);
                Err(Lost::Unknown(format!("it was sent and no answer came within {CARRYING:?}")))
            }
            Err(RecvTimeoutError::Disconnected) => Err(Lost::Unknown(
                "it was sent and the link to that machine ended before its answer came".to_string(),
            )),
        }
    }
}

fn now_ms() -> u64 {
    crate::operations::now_ms()
}
