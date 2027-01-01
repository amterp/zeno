//! Every API connection and its subscription, and the numbering of what each is sent.
//!
//! One lock over all of them, always taken last: code holding the session's lock or the messages
//! lock publishes here, and nothing here takes either. An event is numbered per subscription
//! under this lock, so two sources publishing at once are numbered in the order they got here.
//!
//! A subscription joins its sources one at a time without a gap. The connection begins it under
//! the session's lock, which source states change under; then, for each topic, it takes the lock
//! that topic's events are published under, fills that topic's part of the snapshot, and joins
//! the topic before letting go. An event published for a topic after it joined is newer than
//! that topic's part of the snapshot, and is held unnumbered until the snapshot's answer is
//! queued; [`Api::go_live`] then numbers what was held from 1, after the answer.
//!
//! Another machine's events are published here with that machine's source, under the lock of
//! [`super::linked::Linked`], and reach neither a connection carried from a peer, which hears
//! this daemon alone, nor any subscription that has not joined [`Feed::Linked`].
//!
//! An event a request caused carries the request's correlation id to the connection that sent
//! it, and to nobody else. The cause is passed in by whoever publishes, from what it holds under
//! the same lock as the event: a cause kept here would be read by a publisher under another
//! lock, at the same moment, and given to the wrong event.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use flexid::{OsRandom, RandomSource};
use prost::Message;
use zeno_api as api;
use zeno_api::connection::LARGEST_MESSAGE;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;

use crate::clock;
use crate::control::{Outbox, Position};

#[derive(Debug)]
pub(crate) struct Api {
    plugin_feed: std::sync::OnceLock<Arc<crate::plugins::Feed>>,
    machine: api::Machine,
    connections: Mutex<Connections>,
    pub(super) publications: Mutex<super::plugins::Publications>,
    /// The machines linked to this daemon, under a lock of its own that is taken before this
    /// one's, and after the messages lock when both are held.
    pub(crate) linked: super::linked::Linked,
    /// Who waits for something to happen in a pane, on this daemon or a linked one.
    pub(crate) type_waits: super::type_events::Waits,
}

#[derive(Debug, Default)]
struct Connections {
    open: Vec<Connection>,
    /// Why the daemon has ended every connection, once it has: one opened after is ended at once.
    ended: Option<api::ended::Reason>,
}

#[derive(Debug)]
struct Connection {
    outbox: Outbox,
    subscription: Option<Subscription>,
    /// Told it is over, or fallen behind: nothing more is queued for it.
    ended: bool,
    reach: Reach,
}

/// Which machines a connection hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// This daemon and every machine linked to it: a program's connection.
    Linked,
    /// This daemon alone: a connection another machine's daemon opened over the link, which
    /// hears that machine itself and must not be sent back what it sent.
    OwnOnly,
}

/// What a subscription joins: a topic, or what the messages and attention topics share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Feed {
    Topic(api::Topic),
    /// What the human has read of each group and what waits for them there: one event to a
    /// subscription that hears either topic, so that the two never disagree.
    Unread,
    /// The panes of the machines linked to this one, published under their own lock rather than
    /// the session's, so joined apart from this daemon's own.
    Linked,
    /// The states of the machines linked to this one, which every subscription hears whatever its
    /// topics, joined under the same lock as [`Feed::Linked`] once the snapshot holds them.
    LinkedSources,
    /// The groups kept on the machines linked to this one and followed here, joined while the
    /// messages lock is held as well, since a replica here takes a followed group's place.
    LinkedGroups,
    MachineLinks,
}

impl From<api::Topic> for Feed {
    fn from(topic: api::Topic) -> Feed {
        Feed::Topic(topic)
    }
}

#[derive(Debug)]
struct Subscription {
    epoch: u64,
    joined: BTreeSet<Feed>,
    /// The number of the last event queued.
    last: u64,
    /// Events newer than the snapshot being gathered, until its answer is queued.
    held: Option<Holding>,
}

/// The events held for a subscription that is joining, and how many bytes they come to: they
/// are queued for the connection as surely as the ones in its outbox, so they count against the
/// same budget.
#[derive(Debug, Default)]
struct Holding {
    events: Vec<Held>,
    bytes: usize,
}

/// What a connection from another machine's daemon is sent of an event this daemon publishes.
#[derive(Clone, Copy)]
pub(crate) enum ForPeers {
    Same,
    /// Only linked daemons need this projection.
    Only,
    /// Nothing: the event is about something this daemon holds for its own programs alone,
    /// another machine's or a copy of one.
    Withheld,
    /// What the function makes of it, for an event that carries something of this machine's
    /// own, such as where the human here has read.
    Projected(fn(api::event::Event) -> api::event::Event),
}

/// An event held unnumbered, with the correlation id it carries to this subscription and the
/// source it names.
#[derive(Debug)]
struct Held {
    event: api::event::Event,
    correlation: String,
    source: api::Source,
}

/// More than the tags, lengths, epoch and number a held event's frame adds to it, together.
const ENVELOPE: usize = 64;

impl Holding {
    /// Holds `event`, charged at no less than the frame it will be once numbered from `source`.
    fn hold(&mut self, event: api::event::Event, correlation: String, source: &api::Source) {
        self.bytes += event.encoded_len() + correlation.len() + source.encoded_len() + ENVELOPE;
        self.events.push(Held { event, correlation, source: source.clone() });
    }
}

/// The request whose events are being published.
pub(crate) use zeno_lua::host::Cause;

/// A subscription being gathered on a connection, from [`Api::begin`] to [`Api::go_live`].
#[derive(Debug)]
pub(crate) struct Joining {
    connection: u64,
    epoch: u64,
}

impl Api {
    pub(crate) fn new(machine: api::Machine) -> Arc<Api> {
        Arc::new(Api {
            plugin_feed: std::sync::OnceLock::new(),
            machine,
            connections: Mutex::default(),
            publications: Mutex::default(),
            linked: super::linked::Linked::default(),
            type_waits: super::type_events::Waits::default(),
        })
    }

    pub(crate) fn set_plugin_feed(&self, feed: Arc<crate::plugins::Feed>) {
        assert!(self.plugin_feed.set(feed).is_ok(), "the plugin feed is registered once");
    }

    pub(crate) fn plugin_feed(&self) -> Option<&crate::plugins::Feed> {
        self.plugin_feed.get().map(Arc::as_ref)
    }

    /// This daemon.
    pub(crate) fn machine(&self) -> api::Machine {
        self.machine.clone()
    }

    pub(crate) fn source(&self) -> api::Source {
        self.machine.source.clone().unwrap_or_default()
    }

    fn connections(&self) -> MutexGuard<'_, Connections> {
        poison::lock(&self.connections, "daemon.api")
    }

    pub(crate) fn open(&self, outbox: Outbox, reach: Reach) {
        let mut connections = self.connections();
        let mut connection = Connection { outbox, subscription: None, ended: false, reach };
        if let Some(reason) = connections.ended {
            end(&mut connection, reason);
        }
        connections.open.push(connection);
    }

    pub(crate) fn close(&self, connection: u64) {
        self.connections().open.retain(|open| open.outbox.id != connection);
    }

    /// Starts a subscription on `connection` in an epoch of its own, replacing any it had. Called
    /// with the session locked, so no source's change falls between the snapshot's sources and
    /// the subscription. Nothing when the connection has been ended.
    pub(crate) fn begin(&self, connection: u64) -> Option<Joining> {
        let mut connections = self.connections();
        let open = connections.find(connection)?;
        let epoch = draw_epoch();
        open.subscription = Some(Subscription {
            epoch,
            joined: BTreeSet::new(),
            last: 0,
            held: Some(Holding::default()),
        });
        Some(Joining { connection, epoch })
    }

    /// From now on `feed`'s events reach the subscription. Called holding the lock they are
    /// published under, once its part of the snapshot is filled.
    pub(crate) fn join(&self, joining: &Joining, feed: impl Into<Feed>) {
        if let Some(subscription) = self.connections().subscription(joining) {
            subscription.joined.insert(feed.into());
        }
    }

    /// Queues the subscription's answer with `snapshot`, then every event held while it was
    /// gathered.
    pub(crate) fn go_live(
        &self,
        joining: &Joining,
        correlation: String,
        mut snapshot: api::Snapshot,
    ) {
        let mut connections = self.connections();
        let Some(open) = connections.find(joining.connection) else { return };
        let Some(subscription) =
            open.subscription.as_mut().filter(|subscription| subscription.epoch == joining.epoch)
        else {
            return;
        };
        snapshot.epoch = subscription.epoch;
        snapshot.through = subscription.last;
        let answer = api::daemon_message::Message::Answer(api::Answer {
            correlation: correlation.clone(),
            outcome: api::Outcome::Done.into(),
            epoch: subscription.epoch,
            through: subscription.last,
            detail: Some(api::answer::Detail::Snapshot(snapshot)),
            ..api::Answer::default()
        });
        if let Some(size) = too_large(&answer, open.reach) {
            open.subscription = None;
            log::warn(
                "daemon.api.snapshot_too_large",
                fields! {
                    "connection" => joining.connection,
                    "bytes" => size,
                    "impact" => "the subscribe is refused and the connection holds no \
                                 subscription; its program has to subscribe to fewer topics on \
                                 each connection",
                    "check" => "which topic's snapshot grew so large, and whether it should have",
                },
            );
            let reason = format!(
                "the snapshot of these topics came to {size} bytes, past the {} a message may be, \
                 so this connection now holds no subscription; subscribe to fewer topics on each \
                 of several connections",
                largest(open.reach)
            );
            let refused = super::refused(correlation, api::Refusal::Unspecified, reason);
            let at = Position::default();
            open.ended |=
                !open.outbox.push_at(frame(api::daemon_message::Message::Answer(refused)), at);
            return;
        }
        let at = Position { epoch: subscription.epoch, number: subscription.last };
        let mut delivered = open.outbox.push_at(frame(answer), at);
        for held in subscription.held.take().unwrap_or_default().events {
            delivered = delivered
                && deliver(
                    &open.outbox,
                    open.reach,
                    subscription,
                    &held.source,
                    held.event,
                    held.correlation,
                );
        }
        open.ended |= !delivered;
    }

    /// Queues `answer` on `connection`, as of the last event its subscription has been sent.
    /// Called after the request's events were published, so they reach the client first.
    pub(crate) fn answer(&self, connection: u64, mut answer: api::Answer) {
        let mut connections = self.connections();
        let Some(open) = connections.find(connection) else { return };
        let at = open
            .subscription
            .as_ref()
            .map(|subscription| Position { epoch: subscription.epoch, number: subscription.last })
            .unwrap_or_default();
        answer.epoch = at.epoch;
        answer.through = at.number;
        if !open.outbox.push_at(answer_frame(connection, open.reach, answer), at) {
            open.ended = true;
        }
    }

    /// Sends what `event` builds to every subscription that has joined `feed`, with `cause`'s
    /// correlation id to the connection that sent it. Called holding the lock `feed`'s events are
    /// published under; `event` is built only when somebody hears it.
    pub(crate) fn publish(
        &self,
        feed: impl Into<Feed>,
        cause: Option<&Cause>,
        event: impl FnOnce() -> api::event::Event,
    ) {
        self.send(None, Some(feed.into()), cause, ForPeers::Same, event);
    }

    /// [`Self::publish`] for an event that a connection from another machine's daemon is sent
    /// as `peers` says.
    pub(crate) fn publish_for(
        &self,
        feed: impl Into<Feed>,
        cause: Option<&Cause>,
        peers: ForPeers,
        event: impl FnOnce() -> api::event::Event,
    ) {
        self.send(None, Some(feed.into()), cause, peers, event);
    }

    /// [`Self::publish`] for an event from another machine, `source`, which no connection that
    /// hears this daemon alone is sent. Called holding the lock of [`super::linked::Linked`].
    pub(crate) fn publish_from(
        &self,
        source: &api::Source,
        feed: impl Into<Feed>,
        cause: Option<&Cause>,
        event: impl FnOnce() -> api::event::Event,
    ) {
        self.send(Some(source), Some(feed.into()), cause, ForPeers::Withheld, event);
    }

    /// Tells every subscription this daemon's state now. Called with the session locked.
    pub(crate) fn source_changed(&self, state: api::SourceState) {
        let status = api::SourceStatus {
            source: Some(self.source()),
            state: state.into(),
            unreachable_since_ms: None,
        };
        self.send(None, None, None, ForPeers::Same, || {
            api::event::Event::SourceChanged(api::SourceChanged { status: Some(status) })
        });
    }

    /// Tells every subscription that hears linked machines the state of one, `status`, from its
    /// own source. Called holding the lock of [`super::linked::Linked`].
    pub(crate) fn linked_source_changed(&self, status: api::SourceStatus) {
        let source = status.source.clone().unwrap_or_default();
        self.send(Some(&source), Some(Feed::LinkedSources), None, ForPeers::Withheld, || {
            api::event::Event::SourceChanged(api::SourceChanged { status: Some(status) })
        });
    }

    /// Delivers to subscriptions that joined `feed`, or to all of them when it is `None`, as an
    /// event from `from`, or from this daemon when that is `None`, and to a connection from
    /// another machine's daemon as `peers` says.
    fn send(
        &self,
        from: Option<&api::Source>,
        feed: Option<Feed>,
        cause: Option<&Cause>,
        peers: ForPeers,
        event: impl FnOnce() -> api::event::Event,
    ) {
        let mut connections = self.connections();
        let source = from.cloned().unwrap_or_else(|| self.source());
        let mut make = Some(event);
        let mut built = None;
        let mut projected = None;
        for open in connections.open.iter_mut().filter(|open| !open.ended) {
            let to_peer = open.reach == Reach::OwnOnly;
            if (to_peer && matches!(peers, ForPeers::Withheld))
                || (!to_peer && matches!(peers, ForPeers::Only))
            {
                continue;
            }
            let Some(subscription) = open.subscription.as_mut() else { continue };
            if feed.is_some_and(|feed| !subscription.joined.contains(&feed)) {
                continue;
            }
            let built =
                built.get_or_insert_with(|| make.take().expect("an event is built at most once")());
            let event = match peers {
                ForPeers::Projected(project) if to_peer => {
                    projected.get_or_insert_with(|| project(built.clone())).clone()
                }
                _ => built.clone(),
            };
            let correlation = cause
                .filter(|cause| cause.connection == open.outbox.id)
                .map(|cause| cause.correlation.clone())
                .unwrap_or_default();
            match subscription.held.as_mut() {
                Some(holding) => {
                    holding.hold(event, correlation, &source);
                    // `go_live` pushes the answer and all of these at once.
                    if open.outbox.would_overrun(holding.bytes, holding.events.len() + 1) {
                        open.outbox.fall_behind(holding.bytes);
                        open.subscription = None;
                        open.ended = true;
                    }
                }
                None => {
                    open.ended |= !deliver(
                        &open.outbox,
                        open.reach,
                        subscription,
                        &source,
                        event,
                        correlation,
                    );
                }
            }
        }
    }

    /// Ends every connection, saying why, and every one opened from now.
    pub(crate) fn end_all(&self, reason: api::ended::Reason) {
        let mut connections = self.connections();
        connections.ended = Some(reason);
        for open in &mut connections.open {
            end(open, reason);
        }
    }

    /// Waits until what every connection was sent has been written, or `within` has passed.
    pub(crate) fn flush(&self, within: Duration) {
        let outboxes: Vec<Outbox> =
            self.connections().open.iter().map(|open| open.outbox.clone()).collect();
        let deadline = clock::machine_now() + within;
        for outbox in outboxes {
            outbox.flush(deadline.saturating_duration_since(clock::machine_now()));
        }
    }
}

impl Connections {
    fn find(&mut self, connection: u64) -> Option<&mut Connection> {
        self.open.iter_mut().find(|open| open.outbox.id == connection && !open.ended)
    }

    fn subscription(&mut self, joining: &Joining) -> Option<&mut Subscription> {
        self.find(joining.connection)?
            .subscription
            .as_mut()
            .filter(|subscription| subscription.epoch == joining.epoch)
    }
}

/// Numbers `event` and queues it. False when the connection fell behind.
fn deliver(
    outbox: &Outbox,
    reach: Reach,
    subscription: &mut Subscription,
    source: &api::Source,
    event: api::event::Event,
    correlation: String,
) -> bool {
    subscription.last += 1;
    let numbered = api::Event {
        epoch: subscription.epoch,
        number: subscription.last,
        source: Some(source.clone()),
        correlation,
        event: Some(event),
    };
    let at = Position { epoch: subscription.epoch, number: subscription.last };
    let numbered = api::daemon_message::Message::Event(numbered);
    if let Some(size) = too_large(&numbered, reach) {
        log::warn(
            "daemon.api.event_too_large",
            fields! {
                "connection" => outbox.id,
                "epoch" => at.epoch,
                "number" => at.number,
                "bytes" => size,
                "impact" => "the event is not sent, and the gap it leaves in the numbers tells \
                             the program to subscribe again",
                "check" => "which pane or group grew so large: nothing a topic sends is meant \
                            to come near the limit",
            },
        );
        return true;
    }
    outbox.push_at(frame(numbered), at)
}

/// `answer` as a frame a client can read. One past [`LARGEST_MESSAGE`] is replaced by an answer
/// saying so, which keeps a refusal's code and is otherwise UNKNOWN, since what was asked may
/// have been done.
fn answer_frame(connection: u64, reach: Reach, answer: api::Answer) -> Arc<[u8]> {
    let refused = answer.outcome() == api::Outcome::Refused;
    let mut instead = api::Answer {
        correlation: answer.correlation.clone(),
        outcome: if refused { answer.outcome } else { api::Outcome::Unknown.into() },
        refusal: answer.refusal,
        epoch: answer.epoch,
        through: answer.through,
        ..api::Answer::default()
    };
    let answer = api::daemon_message::Message::Answer(answer);
    let Some(size) = too_large(&answer, reach) else { return frame(answer) };
    log::warn(
        "daemon.api.answer_too_large",
        fields! {
            "connection" => connection,
            "bytes" => size,
            "impact" => "the program is answered that its answer could not be sent, in its place",
            "check" => "which request it answered: a refusal repeating a name the request gave, \
                        or a detail larger than it should be",
        },
    );
    instead.reason = format!(
        "the answer came to {size} bytes, past the {} a message may be, so this was sent in its \
         place",
        largest(reach)
    );
    frame(api::daemon_message::Message::Answer(instead))
}

/// What `message` comes to as a DaemonMessage, when that is more than a client on a connection
/// that hears `reach` may read.
fn too_large(message: &api::daemon_message::Message, reach: Reach) -> Option<usize> {
    let size = message.encoded_len();
    (size > largest(reach)).then_some(size)
}

/// The most a message to a connection that hears `reach` may be. One from another machine's
/// daemon crosses the link wrapped in a peer frame, which has to fit the link's own limit, so its
/// messages leave room for the wrapper and a refusal is sent in place of one the link would drop.
fn largest(reach: Reach) -> usize {
    match reach {
        Reach::Linked => LARGEST_MESSAGE as usize,
        Reach::OwnOnly => LARGEST_MESSAGE as usize - PEER_FRAME_ROOM,
    }
}

/// More than an ApiFrame and the PeerFrame around it add to the message they carry.
const PEER_FRAME_ROOM: usize = 1024;

fn end(open: &mut Connection, reason: api::ended::Reason) {
    if open.ended {
        return;
    }
    open.ended = true;
    let at = open
        .subscription
        .take()
        .map(|subscription| Position { epoch: subscription.epoch, number: subscription.last })
        .unwrap_or_default();
    let detail = match reason {
        api::ended::Reason::Replaced => {
            "a newer daemon took over this one's panes and serves the same socket; connect to it \
             and subscribe again"
        }
        api::ended::Reason::Stopping => "the daemon is exiting",
        api::ended::Reason::FellBehind | api::ended::Reason::Unspecified => "",
    };
    open.outbox.push_at(frame(ended(reason, at, detail.to_string())), at);
}

pub(super) fn ended(
    reason: api::ended::Reason,
    at: Position,
    detail: String,
) -> api::daemon_message::Message {
    api::daemon_message::Message::Ended(api::Ended {
        reason: reason.into(),
        epoch: at.epoch,
        reached: at.number,
        detail,
    })
}

pub(super) fn frame(message: api::daemon_message::Message) -> Arc<[u8]> {
    api::DaemonMessage { message: Some(message) }.encode_to_vec().into()
}

/// An epoch no other subscription on any daemon has had: drawn, and never 0, which an answer
/// on a connection that has not subscribed carries.
pub(crate) fn draw_epoch() -> u64 {
    let mut bytes = [0u8; 8];
    loop {
        if OsRandom.fill_bytes(&mut bytes).is_err() {
            // The clock is what is left; two subscriptions in one nanosecond are not a case.
            return crate::instance().max(1);
        }
        let epoch = u64::from_le_bytes(bytes);
        if epoch != 0 {
            return epoch;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    use super::*;
    use crate::control::Budget;

    fn hub() -> Arc<Api> {
        Api::new(api::Machine {
            source: Some(api::Source { daemon: "d1".to_string(), instance: 1 }),
            ..api::Machine::default()
        })
    }

    /// A connection on `hub`, and the client's end of it.
    fn connect(hub: &Api) -> (u64, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open(&ours).unwrap();
        let id = outbox.id;
        hub.open(outbox, Reach::Linked);
        theirs.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        (id, theirs)
    }

    fn subscribe(hub: &Api, connection: u64) -> Joining {
        let joining = hub.begin(connection).unwrap();
        hub.join(&joining, api::Topic::Panes);
        joining
    }

    fn next(client: &mut UnixStream) -> api::daemon_message::Message {
        let frame = zeno_frame::read_frame_or_end(client, 1 << 24).unwrap().unwrap();
        api::DaemonMessage::decode(frame.as_slice()).unwrap().message.unwrap()
    }

    fn next_event(client: &mut UnixStream) -> api::Event {
        match next(client) {
            api::daemon_message::Message::Event(event) => event,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    fn changed() -> api::event::Event {
        api::event::Event::SourceChanged(api::SourceChanged::default())
    }

    #[test]
    fn an_event_carries_its_cause_to_the_connection_that_asked_and_to_nobody_else() {
        let hub = hub();
        let (asker, mut asking) = connect(&hub);
        let (other, mut watching) = connect(&hub);
        for connection in [asker, other] {
            let joining = subscribe(&hub, connection);
            hub.go_live(&joining, String::new(), api::Snapshot::default());
        }
        let _ = (next(&mut asking), next(&mut watching));

        let cause = Cause { connection: asker, correlation: "c1".to_string() };
        hub.publish(api::Topic::Panes, Some(&cause), changed);
        hub.publish(api::Topic::Panes, None, changed);

        assert_eq!(next_event(&mut asking).correlation, "c1");
        assert_eq!(next_event(&mut asking).correlation, "");
        assert_eq!(next_event(&mut watching).correlation, "");
        assert_eq!(next_event(&mut watching).correlation, "");
    }

    #[test]
    fn an_event_held_while_a_subscription_joins_keeps_its_cause() {
        let hub = hub();
        let (asker, mut asking) = connect(&hub);
        let joining = subscribe(&hub, asker);
        let cause = Cause { connection: asker, correlation: "c1".to_string() };
        hub.publish(api::Topic::Panes, Some(&cause), changed);
        hub.go_live(&joining, "s1".to_string(), api::Snapshot::default());

        assert!(matches!(next(&mut asking), api::daemon_message::Message::Answer(_)));
        let event = next_event(&mut asking);
        assert_eq!((event.number, event.correlation.as_str()), (1, "c1"));
    }

    fn next_answer(client: &mut UnixStream) -> api::Answer {
        match next(client) {
            api::daemon_message::Message::Answer(answer) => answer,
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    /// One byte more than a frame may hold, once it is wrapped in anything at all.
    fn past_the_limit() -> String {
        "x".repeat(LARGEST_MESSAGE as usize)
    }

    #[test]
    fn an_answer_too_large_to_read_is_replaced_by_one_saying_so_that_keeps_a_refusals_code() {
        let hub = hub();
        let (connection, mut client) = connect(&hub);
        let refused =
            super::super::refused("1".to_string(), api::Refusal::NotFound, past_the_limit());
        hub.answer(connection, refused);
        let done = api::Answer {
            correlation: "2".to_string(),
            outcome: api::Outcome::Done.into(),
            detail: Some(api::answer::Detail::PaneText(api::PaneText {
                text: past_the_limit(),
                ..api::PaneText::default()
            })),
            ..api::Answer::default()
        };
        hub.answer(connection, done);

        let refused = next_answer(&mut client);
        assert_eq!(
            (refused.correlation.as_str(), refused.outcome(), refused.refusal()),
            ("1", api::Outcome::Refused, api::Refusal::NotFound)
        );
        assert!(refused.reason.contains("past the"), "{}", refused.reason);
        let done = next_answer(&mut client);
        assert_eq!(
            (done.correlation.as_str(), done.outcome(), done.detail),
            ("2", api::Outcome::Unknown, None),
            "a done answer that cannot be sent may have done what it was asked"
        );
    }

    #[test]
    fn a_snapshot_too_large_to_read_refuses_the_subscribe_and_leaves_no_subscription() {
        let hub = hub();
        let (connection, mut client) = connect(&hub);
        let joining = subscribe(&hub, connection);
        hub.publish(api::Topic::Panes, None, changed);
        let snapshot = api::Snapshot {
            panes: vec![api::Pane { name: Some(past_the_limit()), ..api::Pane::default() }],
            ..api::Snapshot::default()
        };
        hub.go_live(&joining, "s1".to_string(), snapshot);
        hub.publish(api::Topic::Panes, None, changed);
        hub.answer(
            connection,
            api::Answer { correlation: "2".to_string(), ..api::Answer::default() },
        );

        let refused = next_answer(&mut client);
        assert_eq!(
            (refused.correlation.as_str(), refused.outcome(), refused.epoch),
            ("s1", api::Outcome::Refused, 0)
        );
        let after = next_answer(&mut client);
        assert_eq!(
            (after.correlation.as_str(), after.epoch),
            ("2", 0),
            "no event, held or new, reached a subscription that never started"
        );
    }

    #[test]
    fn an_event_too_large_to_read_takes_its_number_and_is_not_sent() {
        let hub = hub();
        let (connection, mut client) = connect(&hub);
        let joining = subscribe(&hub, connection);
        hub.go_live(&joining, "s1".to_string(), api::Snapshot::default());
        let _ = next_answer(&mut client);
        hub.publish(api::Topic::Panes, None, || closed(&past_the_limit()));
        hub.publish(api::Topic::Panes, None, changed);

        assert_eq!(next_event(&mut client).number, 2, "the gap says to subscribe again");
    }

    /// A connection on `hub` whose outbox has `budget`, and the client's end of it.
    fn connect_within(hub: &Api, budget: Budget) -> (u64, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let outbox = Outbox::open_with(&ours, budget, Some(super::super::farewell())).unwrap();
        let id = outbox.id;
        hub.open(outbox, Reach::Linked);
        theirs.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        (id, theirs)
    }

    fn closed(pane: &str) -> api::event::Event {
        api::event::Event::PaneClosed(api::PaneClosed {
            pane: pane.to_string(),
            ..api::PaneClosed::default()
        })
    }

    fn ended(hub: &Api, connection: u64) -> bool {
        hub.connections().open.iter().any(|open| open.outbox.id == connection && open.ended)
    }

    /// A subscription replacing another inherits its backlog, so what it holds counts on top.
    #[test]
    fn events_held_on_top_of_a_backlog_past_the_message_budget_end_the_subscription() {
        let hub = hub();
        let (connection, mut client) =
            connect_within(&hub, Budget { messages: 6, bytes: 64 << 20 });
        let live = subscribe(&hub, connection);
        hub.go_live(&live, "s1".to_string(), api::Snapshot::default());
        // Read, and wait for the writer to take the answer off its count, so the backlog below
        // is the whole of what is queued.
        assert!(matches!(next(&mut client), api::daemon_message::Message::Answer(_)));
        let outbox = hub.connections().open[0].outbox.clone();
        let deadline = Instant::now() + Duration::from_secs(10);
        while outbox.would_overrun(0, 6) {
            assert!(Instant::now() < deadline, "the answer was read and is still counted");
            std::thread::yield_now();
        }
        // Larger than the socket holds, so the writer is still on it while the rest queue.
        hub.publish(api::Topic::Panes, None, || closed(&"p".repeat(4 << 20)));
        for _ in 0..3 {
            hub.publish(api::Topic::Panes, None, || closed("p"));
        }

        let joining = subscribe(&hub, connection);
        hub.publish(api::Topic::Panes, None, || closed("p"));
        assert!(!ended(&hub, connection), "five queued and the answer to come is within six");
        hub.publish(api::Topic::Panes, None, || closed("p"));
        assert!(ended(&hub, connection), "a sixth held event passes the budget while it is held");
        hub.go_live(&joining, "s2".to_string(), api::Snapshot::default());
    }

    /// A held event is charged for the frame it becomes, not its payload alone.
    #[test]
    fn small_events_held_past_the_byte_budget_end_the_subscription_as_fallen_behind() {
        const HELD: u64 = 20;
        let source = hub().source();
        let numbered = api::DaemonMessage {
            message: Some(api::daemon_message::Message::Event(api::Event {
                epoch: u64::MAX,
                number: HELD,
                source: Some(source),
                correlation: String::new(),
                event: Some(closed("p")),
            })),
        };
        let (payload, frame) = (closed("p").encoded_len(), numbered.encoded_len());
        let bytes = usize::try_from(HELD).unwrap() * (payload + frame) / 2;
        let hub = hub();
        let (connection, mut client) = connect_within(&hub, Budget { messages: 4096, bytes });
        let joining = subscribe(&hub, connection);
        for _ in 0..HELD {
            hub.publish(api::Topic::Panes, None, || closed("p"));
        }
        assert!(ended(&hub, connection), "{HELD} frames of {frame} bytes pass {bytes}");
        hub.go_live(&joining, "s1".to_string(), api::Snapshot::default());

        match next(&mut client) {
            api::daemon_message::Message::Ended(ended) => {
                assert_eq!(ended.reason(), api::ended::Reason::FellBehind);
            }
            other => panic!("the connection was sent {other:?}"),
        }
        assert!(zeno_frame::read_frame_or_end(&mut client, 1 << 24).unwrap().is_none());
    }
}
