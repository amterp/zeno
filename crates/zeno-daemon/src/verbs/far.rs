//! Verbs across a link: a try sent to the machine that runs the pane or keeps the member, and
//! what comes back (`PeerFrame.verb_try`, `verb_cancel`, `verb_admitted`, `verb_ended`).
//!
//! A pane is called the same on both machines. A member, and a group, is not: each is sent in
//! the receiving machine's names.

use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use prost::Message;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::msg_request::Request as Asked;
use zeno_daemon_proto::peer_call::{Call as Called, CheckGuards, VerbRecordRead};
use zeno_daemon_proto::peer_frame::Frame;
use zeno_daemon_proto::peer_reply::Reply as Replied;
use zeno_daemon_proto::verb_record::{Live, Standing as Said};
use zeno_daemon_proto::{self as proto, expect, verb_ended, verb_try};
use zeno_lua::host::{
    Adoptees, Beside, CanvasDocument, CanvasDocumentKind, CanvasImageType, Delivery, Guards,
    Intent, Raise, Side, TurnBy,
};
use zeno_msg::Peer;
use zeno_verbs::acting::{Arrival, Standing, Told};
use zeno_verbs::{
    Detail, Ending, Episode, EpisodeWant, Expect, GuardWord, Holding, Outcome, Reason, Scalar,
    Step, Unless, UseId, Want,
};

use super::{Admitted, By, Held, Job, Verbs};
use crate::messages::{self, peer::Link};
use crate::pane_view::Call;
use crate::session::Shared;

/// A try as it arrived over a link, in this machine's names.
pub(super) struct Arrived {
    pub(super) arrival: Arrival,
    pub(super) by: By,
    pub(super) intent: Intent,
    pub(super) left_ms: u64,
}

/// Whether a link to `machine` is up. Its daemon may still be too old to be sent a try, which
/// `send_try` finds and ends the try for.
pub(super) fn reaches(shared: &Shared, machine: &str) -> bool {
    shared.peers.minor_of(machine).is_some()
}

fn link(shared: &Shared, machine: &str) -> Option<Arc<Link>> {
    shared.peers.speaking(proto::version::VERBS).into_iter().find(|link| link.peer.name == machine)
}

/// A frame on its way to a link, with what to say of it if it cannot be written.
struct Outgoing {
    frame: Frame,
    what: &'static str,
    use_id: UseId,
}

/// How many frames wait for one link.
const WAITING_PER_LINK: usize = 1024;

/// Writes verb frames to each link on a thread of its own, in the order they were given. A link
/// whose far end has stopped reading blocks a write once its buffer is full, and that holds up
/// neither this daemon's other verbs nor another link's.
#[derive(Default)]
pub(super) struct Outbox {
    writers: Mutex<Vec<Writer>>,
    tries: Arc<Tries>,
}

/// What waits for a link, in the order it was given.
enum Queued {
    Verb(Box<Outgoing>),
    /// The place of a pane's call in the queue. The call itself is in [`Following`].
    Latest(String),
}

/// The newest call for each pane that waits for one link. A pane that follows another calls faster
/// than a slow link writes, so a newer call takes the place of the older one, and calls never fill
/// the queue that other verbs use.
#[derive(Default)]
struct Following(Mutex<BTreeMap<String, verb_try::Call>>);

impl Following {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, verb_try::Call>> {
        poison::lock(&self.0, "daemon.verbs.following")
    }

    /// Whether the pane had no call waiting, so that this one needs a place in the queue.
    fn put(&self, call: verb_try::Call) -> bool {
        self.lock().insert(call.pane.clone(), call).is_none()
    }

    fn take(&self, pane: &str) -> Option<verb_try::Call> {
        self.lock().remove(pane)
    }
}

struct Writer {
    link: Arc<Link>,
    queue: SyncSender<Queued>,
    following: Arc<Following>,
}

impl Outbox {
    fn push(&self, link: &Arc<Link>, outgoing: Outgoing) {
        let mut writers = poison::lock(&self.writers, "daemon.verbs.writers");
        if link.is_closed() {
            unsent(link, outgoing.what, &outgoing.use_id);
            return;
        }
        let Some(writer) = self.writer_of(&mut writers, link) else { return };
        if let Err(TrySendError::Full(Queued::Verb(outgoing))) =
            writer.queue.try_send(Queued::Verb(Box::new(outgoing)))
        {
            log::warn(
                "verb.far.queue_full",
                fields! {
                    "machine" => link.peer.name,
                    "frame" => outgoing.what,
                    "use" => outgoing.use_id.0,
                    "waiting" => WAITING_PER_LINK,
                    "impact" => "the frame is dropped: a verb it would have begun or cancelled \
                                 on that machine is not, and one it would have ended waits for \
                                 its time to run out or the link to return",
                    "check" => "whether that machine's daemon has stopped reading its link",
                },
            );
        }
    }

    /// Queues a call that only the newest of its pane matters for.
    fn push_latest(&self, link: &Arc<Link>, call: verb_try::Call) -> Result<(), Reason> {
        let mut writers = poison::lock(&self.writers, "daemon.verbs.writers");
        if link.is_closed() {
            return Err(Reason::Unreachable);
        }
        let writer = self.writer_of(&mut writers, link).ok_or(Reason::Unreachable)?;
        let pane = call.pane.clone();
        if writer.following.put(call)
            && writer.queue.try_send(Queued::Latest(pane.clone())).is_err()
        {
            writer.following.take(&pane);
            return Err(Reason::Unreachable);
        }
        Ok(())
    }

    fn writer_of<'a>(&self, writers: &'a mut Vec<Writer>, link: &Arc<Link>) -> Option<&'a Writer> {
        let at = writers.iter().position(|writer| Arc::ptr_eq(&writer.link, link));
        let at = if let Some(at) = at {
            at
        } else {
            writers.push(self.writer(link)?);
            writers.len() - 1
        };
        Some(&writers[at])
    }

    fn writer(&self, link: &Arc<Link>) -> Option<Writer> {
        let (queue, queued) = mpsc::sync_channel::<Queued>(WAITING_PER_LINK);
        let (to, tries) = (Arc::clone(link), Arc::clone(&self.tries));
        let following = Arc::new(Following::default());
        let calls = Arc::clone(&following);
        let writing = move || {
            for queued in queued {
                let outgoing = match queued {
                    Queued::Verb(outgoing) => *outgoing,
                    Queued::Latest(pane) => {
                        let Some(call) = calls.take(&pane) else { continue };
                        let (frame, use_id) = (Frame::LatestCall(call), UseId(String::new()));
                        Outgoing { frame, what: "latest_call", use_id }
                    }
                };
                write(&to, &tries, outgoing);
            }
        };
        match std::thread::Builder::new().name("verbs-far".to_string()).spawn(writing) {
            Ok(_) => Some(Writer { link: Arc::clone(link), queue, following }),
            Err(error) => {
                log::error(
                    "verb.far.no_thread",
                    fields! {
                        "error" => error,
                        "machine" => link.peer.name,
                        "impact" => "no verb reaches a pane or a member on that machine; each is \
                                     given up when its time runs out",
                        "check" => "whether the daemon is out of threads",
                    },
                );
                None
            }
        }
    }

    /// `link` ended, and its writer ends with it.
    pub(super) fn unlinked(&self, link: &Arc<Link>) {
        poison::lock(&self.writers, "daemon.verbs.writers")
            .retain(|writer| !Arc::ptr_eq(&writer.link, link));
    }

    /// A try found in flight as this daemon started, which the daemon before it may have sent.
    pub(super) fn may_have_left(&self, use_id: &UseId, try_number: u32) {
        let leaving = Leaving { try_number, left: true };
        self.tries.lock().insert(use_id.clone(), leaving);
    }

    /// A try is to be sent. Without this it is never written.
    pub(super) fn sending(&self, use_id: &UseId, try_number: u32) {
        self.tries.sending(use_id, try_number);
    }

    /// Stops a try from being written again. Whether no copy of it was, or may have been.
    pub(super) fn withdraw(&self, use_id: &UseId, try_number: u32) -> bool {
        let mut tries = self.tries.lock();
        match tries.get(use_id) {
            Some(leaving) if leaving.try_number == try_number => {
                tries.remove(use_id).is_some_and(|leaving| !leaving.left)
            }
            _ => false,
        }
    }
}

/// The try each use has in flight for another machine.
#[derive(Default)]
struct Tries(Mutex<HashMap<UseId, Leaving>>);

struct Leaving {
    try_number: u32,
    /// A copy was written to a link, or may have been.
    left: bool,
}

impl Tries {
    fn lock(&self) -> MutexGuard<'_, HashMap<UseId, Leaving>> {
        poison::lock(&self.0, "daemon.verbs.leaving")
    }

    /// Records that a try is to be sent, unless a copy of it was before.
    fn sending(&self, use_id: &UseId, try_number: u32) {
        let mut tries = self.lock();
        if tries.get(use_id).is_none_or(|leaving| leaving.try_number != try_number) {
            tries.insert(use_id.clone(), Leaving { try_number, left: false });
        }
    }

    /// Whether to write a try now. One that has ended, or whose time has run out, is not.
    fn leaves(&self, tried: &proto::VerbTry, now_ms: u64) -> bool {
        let mut in_flight = self.lock();
        let Some(leaving) = in_flight.get_mut(&UseId(tried.use_id.clone())) else { return false };
        if leaving.try_number != tried.try_number || tried.deadline_at_ms <= now_ms {
            return false;
        }
        leaving.left = true;
        true
    }
}

fn write(link: &Link, tries: &Tries, outgoing: Outgoing) {
    let Outgoing { mut frame, what, use_id } = outgoing;
    let sent = link.send_made(|| {
        let now_ms = super::now_ms();
        if let Frame::VerbTry(tried) = &frame
            && (link.is_closed() || !tries.leaves(tried, now_ms))
        {
            return None;
        }
        set_time_left(&mut frame, now_ms);
        Some(frame)
    });
    if sent.is_err() {
        unsent(link, what, &use_id);
    }
}

/// A frame may wait for its link, so the time a try has left is counted as it is written.
fn set_time_left(frame: &mut Frame, now_ms: u64) {
    match frame {
        Frame::VerbTry(tried) => tried.left_ms = tried.deadline_at_ms.saturating_sub(now_ms),
        Frame::VerbCancel(cancel) => {
            cancel.left_ms = cancel.deadline_at_ms.saturating_sub(now_ms);
        }
        _ => {}
    }
}

/// Nothing more is done about a frame that could not be written: a try or a cancel is sent again
/// when the link returns, and an ending is answered from the record when the asking daemon sends
/// its try again.
fn unsent(link: &Link, what: &str, use_id: &UseId) {
    log::info(
        "verb.far.unsent",
        fields! { "machine" => link.peer.name, "frame" => what, "use" => use_id.0 },
    );
}

fn send(shared: &Shared, machine: &str, frame: Frame, what: &'static str, use_id: &UseId) {
    match link(shared, machine) {
        Some(link) => send_on(shared, &link, frame, what, use_id),
        None => log::info(
            "verb.far.unsent",
            fields! { "machine" => machine, "frame" => what, "use" => use_id.0 },
        ),
    }
}

/// Sends on `link` and no other, for a frame judged against what that link speaks.
fn send_on(shared: &Shared, link: &Arc<Link>, frame: Frame, what: &'static str, use_id: &UseId) {
    let outgoing = Outgoing { frame, what, use_id: use_id.clone() };
    shared.plugins.verbs().outbox.push(link, outgoing);
}

/// Test-only: minors to take for fields of the schema in place of its own, as
/// `Expect.session=21,VerbTry.left_ms=22`, which stands in for a build whose schema is ahead of
/// the daemon it is linked to. Debug builds only.
const FIELD_SINCE: &str = "ZENO_DAEMON_FIELD_SINCE";

fn field_since() -> &'static [(String, u32)] {
    static SAID: OnceLock<Vec<(String, u32)>> = OnceLock::new();
    SAID.get_or_init(|| {
        let said = cfg!(debug_assertions).then(|| std::env::var(FIELD_SINCE).ok()).flatten();
        let said = said.unwrap_or_default();
        let pairs = said.split(',').filter_map(|pair| pair.split_once('='));
        pairs.filter_map(|(field, minor)| Some((field.to_string(), minor.parse().ok()?))).collect()
    })
}

/// Sends a call that [`super::calling::latest`] was asked for to the machine that runs its pane.
pub(super) fn send_latest(
    shared: &Shared,
    machine: &str,
    pane: &str,
    call: Call,
) -> Result<(), Reason> {
    let link = shared.peers.to(machine).ok_or(Reason::Unreachable)?;
    if link.speaks.minor < proto::version::PEER_PANE_TYPES {
        return Err(Reason::PeerTooOld);
    }
    let call = verb_try::Call {
        pane: pane.to_string(),
        method: call.method,
        args_json: serde_json::Value::Object(call.args).to_string(),
        caller: call.caller,
        through: call.through,
    };
    shared.plugins.verbs().outbox.push_latest(&link, call)
}

/// The try as it is sent to `peer`, which speaks protocol 1.`speaks`.
fn try_frame(
    peer: &Peer,
    speaks: u32,
    naming: &Naming<'_>,
    arrival: &Arrival,
    by: &By,
    intent: &Intent,
    left_ms: u64,
) -> proto::VerbTry {
    let guards = intent.guards();
    proto::VerbTry {
        use_id: arrival.use_id.0.clone(),
        try_number: arrival.try_number,
        deadline_at_ms: arrival.deadline_at_ms,
        left_ms,
        caller: by.name.clone(),
        by_plugin: by.plugin,
        expect: Some(expect_out(peer, speaks, &guards.expect)),
        unless: guards.unless.iter().map(|unless| unless.word().as_str().to_string()).collect(),
        verb: Some(verb_of(peer, naming, intent)),
    }
}

/// The protocol minor a daemon must speak to be sent `frame`: the one verbs came in, or the
/// newest of the fields the try sets, nested in `expect` included (`docs/contracts.md`, section
/// 4.6). A daemon older than a field would skip it, and so act without the guard it held.
fn minor_needed(frame: &proto::VerbTry) -> u32 {
    let newest = proto::since::newest_minor("VerbTry", &frame.encode_to_vec(), field_since());
    let tracked = matches!(&frame.verb, Some(verb_try::Verb::Post(post)) if post.raised.is_some());
    let document = match &frame.verb {
        Some(verb_try::Verb::CanvasOpen(open)) => open.document.as_ref(),
        Some(verb_try::Verb::CanvasWrite(write)) => write.document.as_ref(),
        _ => None,
    };
    newest
        .max(if tracked { proto::version::BANNER_ANSWER_SOURCE } else { proto::version::VERBS })
        // A kind is a word, which no field's minor dates.
        .max(if document.is_some_and(|document| document.kind == URL) {
            proto::version::CANVAS_VERB_KINDS
        } else {
            0
        })
}

/// Whether `machine`'s daemon, linked now, is too old to be sent `intent`. False while no link
/// to it is up: what it speaks is then not known, and the try waits for the link.
pub(super) fn too_old(shared: &Shared, machine: &str, by: &By, intent: &Intent) -> bool {
    let Some(speaks) = shared.peers.minor_of(machine) else { return false };
    let Some(link) = shared.peers.to(machine) else { return false };
    let unsent = Arrival {
        use_id: UseId(String::new()),
        try_number: 1,
        deadline_at_ms: u64::MAX,
        asker: machine.to_string(),
    };
    let frame = Naming::with(shared, &link.peer, |naming| {
        try_frame(&link.peer, speaks, naming, &unsent, by, intent, u64::MAX)
    });
    speaks < minor_needed(&frame).max(proto::version::OLDEST_LINKED)
}

pub(super) fn send_try(
    verbs: &Arc<Verbs>,
    shared: &Arc<Shared>,
    arrival: &Arrival,
    by: &By,
    intent: &Intent,
    left_ms: u64,
) {
    let machine = &arrival.asker;
    let Some(link) = shared.peers.to(machine).filter(|link| !link.is_closed()) else { return };
    let ended_here = |ending| {
        verbs.queue(Job::HeardFrom {
            use_id: arrival.use_id.clone(),
            try_number: arrival.try_number,
            ending,
        });
    };
    let speaks = link.speaks.minor;
    let frame = Naming::with(shared, &link.peer, |naming| {
        try_frame(&link.peer, speaks, naming, arrival, by, intent, left_ms)
    });
    // Bound while no link said what the machine speaks, and the link that came up is too old.
    let needed = minor_needed(&frame).max(proto::version::OLDEST_LINKED);
    if link.speaks.minor < needed {
        log::warn(
            "verb.far.peer_too_old",
            fields! {
                "intent" => intent.name(),
                "machine" => machine,
                "speaks_minor" => link.speaks.minor,
                "needs_minor" => needed,
                "impact" => "the verb ends refused with `peer_too_old` and nothing is done on \
                             that machine",
                "check" => "which Zeno that machine's daemon is from; a newer app taking its \
                            panes over replaces it",
            },
        );
        ended_here(Ending::refused(Reason::PeerTooOld));
        return;
    }
    send_on(shared, &link, Frame::VerbTry(frame), "try", &arrival.use_id);
}

pub(super) fn send_cancel(shared: &Shared, arrival: &Arrival, left_ms: u64) {
    let frame = Frame::VerbCancel(proto::VerbCancel {
        use_id: arrival.use_id.0.clone(),
        try_number: arrival.try_number,
        deadline_at_ms: arrival.deadline_at_ms,
        left_ms,
    });
    send(shared, &arrival.asker, frame, "cancel", &arrival.use_id);
}

const QUEUED: &str = "queued";
const STARTED: &str = "started";

/// Tells the machine that sent a try that it was admitted.
pub(super) fn send_admitted(shared: &Shared, arrival: &Arrival, admitted: Admitted) {
    let (standing, already) = match admitted {
        Admitted::TakenUp => (QUEUED, false),
        Admitted::InFlight { started: false } => (QUEUED, true),
        Admitted::InFlight { started: true } => (STARTED, true),
    };
    let frame = Frame::VerbAdmitted(proto::VerbAdmitted {
        use_id: arrival.use_id.0.clone(),
        try_number: arrival.try_number,
        standing: standing.to_string(),
        already,
    });
    send(shared, &arrival.asker, frame, "admitted", &arrival.use_id);
}

pub(super) fn send_ended(shared: &Shared, told: &Told) {
    let Some(link) = link(shared, &told.asker) else {
        log::info(
            "verb.far.unsent",
            fields! { "machine" => told.asker, "frame" => "ended", "use" => told.use_id.0 },
        );
        return;
    };
    let ended = ending_out(link.speaks.minor, &told.use_id, told.try_number, &told.ending);
    send_on(shared, &link, Frame::VerbEnded(ended), "ended", &told.use_id);
}

/// How `ending` is told to a daemon speaking protocol 1.`speaks`.
fn ending_out(speaks: u32, use_id: &UseId, try_number: u32, ending: &Ending) -> proto::VerbEnded {
    proto::VerbEnded {
        use_id: use_id.0.clone(),
        try_number,
        outcome: ending.outcome.as_str().to_string(),
        reason: ending.reason.map(Reason::as_str).unwrap_or_default().to_string(),
        guard: ending.guard.map(|guard| guard_word(speaks, guard)).unwrap_or_default().to_string(),
        step: ending.step.as_str().to_string(),
        already: ending.already,
        detail: ending.detail.as_ref().map(|detail| match detail {
            Detail::Restarted { program, killed, typed } => {
                verb_ended::Detail::Restarted(verb_ended::Restarted {
                    program: program.clone(),
                    killed: *killed,
                    typed: typed.clone(),
                })
            }
            Detail::Made { pane, callsign } => verb_ended::Detail::Made(verb_ended::Made {
                pane: pane.clone(),
                callsign: callsign.clone(),
            }),
            Detail::Adopted { helpers } => {
                verb_ended::Detail::Adopted(verb_ended::Adopted { helpers: helpers.clone() })
            }
            Detail::MadeCanvas { pane, callsign, revision } => {
                verb_ended::Detail::MadeCanvas(verb_ended::MadeCanvas {
                    pane: pane.clone(),
                    callsign: callsign.clone(),
                    revision: *revision,
                })
            }
            Detail::CanvasWritten { revision } => {
                verb_ended::Detail::WroteCanvas(verb_ended::WroteCanvas { revision: *revision })
            }
            Detail::MadeWindow { window } => {
                verb_ended::Detail::MadeWindow(verb_ended::MadeWindow { window: window.clone() })
            }
            Detail::MadeTab { tab, pane, callsign } => {
                verb_ended::Detail::MadeTab(verb_ended::MadeTab {
                    tab: tab.clone(),
                    pane: pane.clone(),
                    callsign: callsign.clone(),
                })
            }
            Detail::Forwarded { id, listen, url } => {
                verb_ended::Detail::Forwarded(Box::new(verb_ended::Forwarded {
                    id: Some(id.clone()),
                    listen: Some(listen.clone()),
                    url: url.clone(),
                }))
            }
            Detail::Reached { url } => {
                verb_ended::Detail::Forwarded(Box::new(verb_ended::Forwarded {
                    url: Some(url.clone()),
                    ..verb_ended::Forwarded::default()
                }))
            }
            Detail::Returned { result, revision } => {
                verb_ended::Detail::Returned(verb_ended::Returned {
                    result_json: result.to_string(),
                    revision: revision.clone(),
                })
            }
            Detail::Explanation { message } => {
                verb_ended::Detail::Explanation(verb_ended::Explanation {
                    message: message.clone(),
                })
            }
        }),
    }
}

/// How long a read of another machine's record waits for it.
const READING: Duration = Duration::from_secs(5);

/// What `machine`'s daemon holds for a use carried to it. None when it holds nothing, or cannot
/// be asked. Waits on the other machine, so never called with a lock held.
pub(super) fn record_of(shared: &Shared, machine: &str, use_id: &UseId) -> Option<Held> {
    let link = link(shared, machine)?;
    let call = Called::VerbRecord(VerbRecordRead { use_id: use_id.0.clone() });
    let replied = link.call_through(call, READING, |frame| {
        send_on(shared, &link, frame, "read", use_id);
    })?;
    match replied {
        Replied::VerbRecord(record) => held_in(record),
        _ => None,
    }
}

/// The group and number of a post sent to its home and not answered, when the home has it. Waits
/// on the other machine, so never called with a lock held.
pub(super) fn post_at_home(
    shared: &Shared,
    away: &zeno_msg::Away,
    use_id: &UseId,
) -> Option<(String, u64)> {
    messages::peer::post_at_home(shared, away, READING, |link, frame| {
        send_on(shared, link, frame, "read", use_id);
    })
}

/// The answer to a machine that reads the record of a use it sent here.
pub(crate) fn record_for(shared: &Shared, link: &Link, asked: VerbRecordRead) -> Replied {
    let use_id = UseId(asked.use_id);
    let held = shared.plugins.verbs().held_for(&link.peer.name, &use_id);
    let speaks = link.speaks.minor;
    held.map_or(Replied::Found(false), |held| Replied::VerbRecord(held_out(speaks, &use_id, &held)))
}

/// What another machine said of the guards on a pane it runs.
pub(super) enum Checked {
    Holds,
    /// They failed, or the machine runs no such pane.
    Ended(Ending),
    /// Its daemon would skip a guard, so it was not asked.
    TooOld,
    Unreachable,
}

/// Asks `machine` whether the guards on its `pane` hold. Waits on it, so never called with a lock
/// held.
pub(super) fn check_guards(
    shared: &Shared,
    machine: &str,
    pane: &str,
    expect: &Expect,
    unless: &[Unless],
) -> Checked {
    let Some(link) = shared.peers.to(machine).filter(|link| !link.is_closed()) else {
        return Checked::Unreachable;
    };
    let expect = Some(expect_out(&link.peer, link.speaks.minor, expect));
    let asked = proto::VerbTry { expect: expect.clone(), ..Default::default() };
    let needed = minor_needed(&asked).max(proto::version::OLDEST_LINKED);
    if link.speaks.minor < needed {
        return Checked::TooOld;
    }
    let unless = unless.iter().map(|word| word.word().as_str().to_string()).collect();
    let call = Called::CheckGuards(CheckGuards { pane: pane.to_string(), expect, unless });
    let replied = link.call_through(call, READING, |frame| {
        send_on(shared, &link, frame, "guards", &UseId(String::new()));
    });
    let Some(Replied::VerbRecord(record)) = replied else { return Checked::Unreachable };
    match held_in(record).map(|held| held.standing) {
        Some(Standing::Ended(ending)) if ending.outcome == Outcome::Done => Checked::Holds,
        Some(Standing::Ended(ending)) => Checked::Ended(ending),
        _ => Checked::Unreachable,
    }
}

/// The answer to a machine that asks whether the guards on a pane here hold.
pub(crate) fn guards_for(shared: &Shared, link: &Link, asked: CheckGuards) -> Replied {
    let unless: Option<Vec<Unless>> = asked.unless.iter().map(|word| Unless::parse(word)).collect();
    let ending = match (expect_in(asked.expect.unwrap_or_default()), unless) {
        _ if !shared.lock().runs(&asked.pane) => Ending::refused(Reason::NoPane),
        (Some(expect), Some(unless)) => {
            super::carry::pane_allows(shared, &asked.pane, &expect, &unless)
                .map_or_else(Ending::guard, |()| Ending::done())
        }
        _ => Ending::refused(Reason::Invalid),
    };
    let held = Held { try_number: 1, standing: Standing::Ended(ending) };
    Replied::VerbRecord(held_out(link.speaks.minor, &UseId(String::new()), &held))
}

fn held_out(speaks: u32, use_id: &UseId, held: &Held) -> proto::VerbRecord {
    let live = |live: Live| Said::Live(live.into());
    let standing = match &held.standing {
        Standing::Queued => live(Live::Queued),
        Standing::Line => live(Live::Line),
        Standing::Then => live(Live::Then),
        Standing::ThenBegun => live(Live::ThenBegun),
        Standing::Ended(ending) => Said::Ended(ending_out(speaks, use_id, held.try_number, ending)),
    };
    proto::VerbRecord { try_number: held.try_number, standing: Some(standing) }
}

fn held_in(said: proto::VerbRecord) -> Option<Held> {
    let standing = match said.standing? {
        Said::Ended(ended) => Standing::Ended(ending_in(&ended)?),
        Said::Live(live) => match Live::try_from(live).ok()? {
            Live::Unspecified => return None,
            Live::Queued => Standing::Queued,
            Live::Line => Standing::Line,
            Live::Then => Standing::Then,
            Live::ThenBegun => Standing::ThenBegun,
        },
    };
    Some(Held { try_number: said.try_number, standing })
}

/// A verb frame arrived over `link`.
pub(crate) fn received(shared: &Arc<Shared>, link: &Link, frame: Frame) {
    let verbs = shared.plugins.verbs();
    let machine = &link.peer.name;
    match frame {
        Frame::VerbTry(tried) => {
            let arrival = Arrival {
                use_id: UseId(tried.use_id.clone()),
                try_number: tried.try_number,
                deadline_at_ms: tried.deadline_at_ms,
                asker: machine.clone(),
            };
            let by = By {
                name: tried.caller.clone(),
                plugin: tried.by_plugin,
                from: Some(link.peer.name.clone()),
            };
            let left_ms = tried.left_ms;
            if let Some(intent) = intent_in(tried) {
                if matches!(
                    intent,
                    Intent::Workspace { .. }
                        | Intent::New { placement: Some(_), .. }
                        | Intent::Reopen { focus: true, .. }
                        | Intent::Adopt { .. }
                ) && !shared.peers.has(link)
                {
                    return;
                }
                let arrived = Arrived { arrival, by, intent, left_ms };
                verbs.queue(Job::Try(Box::new(arrived)));
            } else {
                log::warn(
                    "verb.far.unreadable",
                    fields! {
                        "machine" => machine,
                        "use" => arrival.use_id.0,
                        "impact" => "the verb is answered refused with `invalid` and nothing \
                                     is done here",
                        "check" => "whether the other machine runs a newer Zeno, whose verbs \
                                    this one does not know",
                    },
                );
                let told = Told {
                    use_id: arrival.use_id,
                    try_number: arrival.try_number,
                    asker: arrival.asker,
                    ending: Ending::refused(Reason::Invalid),
                };
                send_ended(shared, &told);
            }
        }
        Frame::LatestCall(asked) => {
            let Ok(args) = serde_json::from_str(&asked.args_json) else { return };
            let (caller, through) = (asked.caller, asked.through);
            let call = Call { method: asked.method, args, caller, through };
            // Dropped with a word in the log when it cannot run, since nobody waits for it.
            let _ = super::calling::latest_here(shared, &asked.pane, &call);
        }
        Frame::VerbCancel(cancel) => verbs.queue(Job::CancelArrived(Arrival {
            use_id: UseId(cancel.use_id),
            try_number: cancel.try_number,
            deadline_at_ms: cancel.deadline_at_ms,
            asker: machine.clone(),
        })),
        Frame::VerbAdmitted(admitted) => verbs.queue(Job::Admitted {
            use_id: UseId(admitted.use_id),
            try_number: admitted.try_number,
            admitted: if admitted.already {
                Admitted::InFlight { started: admitted.standing == STARTED }
            } else {
                Admitted::TakenUp
            },
        }),
        Frame::VerbEnded(ended) => {
            let Some(ending) = ending_in(&ended) else {
                log::warn(
                    "verb.far.ending_unreadable",
                    fields! {
                        "machine" => machine,
                        "use" => ended.use_id,
                        "outcome" => ended.outcome,
                        "reason" => ended.reason,
                        "impact" => "the try is not ended by this answer; it ends `unknown` \
                                     with `no_answer` when its time runs out",
                        "check" => "whether the other machine runs a newer Zeno, whose \
                                    outcomes this one does not know",
                    },
                );
                return;
            };
            verbs.queue(Job::HeardFrom {
                use_id: UseId(ended.use_id),
                try_number: ended.try_number,
                ending,
            });
        }
        _ => {}
    }
}

fn ending_in(ended: &proto::VerbEnded) -> Option<Ending> {
    fn word(word: &str) -> Option<&str> {
        (!word.is_empty()).then_some(word)
    }
    Some(Ending {
        outcome: Outcome::parse(&ended.outcome)?,
        reason: match word(&ended.reason) {
            Some(reason) => Some(Reason::parse(reason)?),
            None => None,
        },
        guard: match word(&ended.guard) {
            Some(guard) => Some(GuardWord::parse(guard)?),
            None => None,
        },
        step: Step::parse(&ended.step)?,
        already: ended.already,
        detail: ended.detail.clone().map(|detail| match detail {
            verb_ended::Detail::Restarted(restarted) => Detail::Restarted {
                program: restarted.program,
                killed: restarted.killed,
                typed: restarted.typed,
            },
            verb_ended::Detail::Made(made) => {
                Detail::Made { pane: made.pane, callsign: made.callsign }
            }
            verb_ended::Detail::Adopted(adopted) => Detail::Adopted { helpers: adopted.helpers },
            verb_ended::Detail::MadeCanvas(made) => Detail::MadeCanvas {
                pane: made.pane,
                callsign: made.callsign,
                revision: made.revision,
            },
            verb_ended::Detail::WroteCanvas(written) => {
                Detail::CanvasWritten { revision: written.revision }
            }
            verb_ended::Detail::MadeWindow(made) => Detail::MadeWindow { window: made.window },
            verb_ended::Detail::MadeTab(made) => {
                Detail::MadeTab { tab: made.tab, pane: made.pane, callsign: made.callsign }
            }
            verb_ended::Detail::Forwarded(made) => match made.id {
                Some(id) => {
                    Detail::Forwarded { id, listen: made.listen.unwrap_or_default(), url: made.url }
                }
                None => Detail::Reached { url: made.url.unwrap_or_default() },
            },
            verb_ended::Detail::Returned(returned) => Detail::Returned {
                result: serde_json::from_str(&returned.result_json).unwrap_or_default(),
                revision: returned.revision,
            },
            verb_ended::Detail::Explanation(detail) => {
                Detail::Explanation { message: detail.message }
            }
        }),
    })
}

fn delivery_word(delivery: Delivery) -> &'static str {
    match delivery {
        Delivery::Now => "now",
        Delivery::WhenIdle => "when_idle",
    }
}

/// What turning an intent's names into the receiving machine's asks of this daemon.
struct Naming<'a> {
    /// Whether a name in a post is a pane's id, which crosses a link as it is, where a
    /// participant's name is rewritten for the machine that reads it.
    is_pane: &'a dyn Fn(&str) -> bool,
    /// A change to a group in the receiving machine's names.
    group: &'a dyn Fn(Asked) -> Asked,
}

impl Naming<'_> {
    fn with<T>(shared: &Shared, peer: &Peer, made: impl FnOnce(&Naming<'_>) -> T) -> T {
        made(&Naming {
            is_pane: &|name| shared.lock().runs(name) || shared.api.linked.holding(name).is_some(),
            group: &|asked| messages::in_names_of(shared, peer, asked),
        })
    }
}

#[expect(clippy::too_many_lines, reason = "one mapping per verb in the protocol")]
fn verb_of(peer: &Peer, naming: &Naming<'_>, intent: &Intent) -> verb_try::Verb {
    let named = |names: &[String]| -> Vec<String> {
        // `@human` is the one person on every machine, which knows where they are homed.
        let as_it_is = |name: &str| name == zeno_msg::HUMAN || (naming.is_pane)(name);
        let out = |name: &String| if as_it_is(name) { name.clone() } else { peer.outward(name) };
        names.iter().map(out).collect()
    };
    match intent {
        Intent::Compact { pane, focus, then, .. } => verb_try::Verb::Compact(verb_try::Compact {
            pane: pane.clone(),
            focus: focus.clone(),
            then: then.clone(),
        }),
        Intent::Clear { pane, then, .. } => {
            verb_try::Verb::Clear(verb_try::Clear { pane: pane.clone(), then: then.clone() })
        }
        Intent::Type { pane, text, turn_by, .. } => verb_try::Verb::Type(verb_try::Type {
            pane: pane.clone(),
            text: text.clone(),
            chore: *turn_by == TurnBy::Chore,
        }),
        Intent::Send { pane, text, keys, enter, append, confirm, force, .. } => {
            verb_try::Verb::Send(verb_try::Send {
                pane: pane.clone(),
                text: text.clone(),
                keys: keys.clone(),
                enter: *enter,
                append: *append,
                confirm: *confirm,
                force: *force,
            })
        }
        Intent::Close { pane, with_parent, after_turn, .. } => {
            verb_try::Verb::Close(verb_try::Close {
                pane: pane.clone(),
                with_parent: *with_parent,
                after_turn: *after_turn,
            })
        }
        Intent::Post {
            body,
            about,
            options,
            to,
            group,
            between,
            delivery,
            recommended,
            no_reply,
            raised,
            ..
        } => verb_try::Verb::Post(verb_try::Post {
            to: named(to),
            group: group.as_deref().map(|group| peer.outward(group)),
            between: named(between),
            delivery: delivery.map(|delivery| delivery_word(delivery).to_string()),
            body: body.clone(),
            about: about.clone(),
            options: options.clone(),
            recommended: recommended.clone(),
            no_reply: *no_reply,
            raised: raised.as_ref().map(|raised| verb_try::Raised {
                source: raised.source.clone(),
                operation: raised.operation.clone(),
                data_json: if raised.data.is_null() {
                    String::new()
                } else {
                    raised.data.to_string()
                },
            }),
        }),
        Intent::Ring { member, group, .. } => verb_try::Verb::Ring(verb_try::Ring {
            member: peer.outward(member),
            group: peer.outward(group),
        }),
        Intent::Group { group, change, .. } => {
            super::group::tried((naming.group)(super::group::request(group, change)))
        }
        Intent::Forward { .. } => unreachable!("the daemon asked changes its own forwards"),
        Intent::Rename { pane, name, .. } => {
            verb_try::Verb::Rename(verb_try::Rename { pane: pane.clone(), name: name.clone() })
        }
        Intent::Call { pane, method, args, caller, through, .. } => {
            verb_try::Verb::Call(verb_try::Call {
                pane: pane.clone(),
                method: method.clone(),
                args_json: serde_json::Value::Object(args.clone()).to_string(),
                caller: caller.clone(),
                through: through.clone(),
            })
        }
        Intent::Color { pane, color, .. } => {
            verb_try::Verb::Color(verb_try::Color { pane: pane.clone(), color: color.clone() })
        }
        Intent::RestartType { pane, start_over, .. } => {
            verb_try::Verb::RestartType(verb_try::RestartType {
                pane: pane.clone(),
                start_over: *start_over,
            })
        }
        Intent::Quiet { pane, quiet, .. } => {
            verb_try::Verb::Quiet(verb_try::Quiet { pane: pane.clone(), quiet: *quiet })
        }
        Intent::Seen { pane, seen, .. } => {
            verb_try::Verb::Seen(verb_try::Seen { pane: pane.clone(), seen: *seen })
        }
        Intent::Hidden { pane, hidden, .. } => {
            verb_try::Verb::Hidden(verb_try::Hidden { pane: pane.clone(), hidden: *hidden })
        }
        Intent::Restart { pane, env, .. } => verb_try::Verb::Restart(verb_try::Restart {
            pane: pane.clone(),
            env: env.clone().into_iter().collect(),
        }),
        Intent::New {
            pane,
            machine,
            run,
            directory,
            env,
            name,
            helper_of,
            hidden,
            quiet,
            show_in_sidebar,
            typed,
            placement,
            ..
        } => {
            let p = placement.as_ref();
            verb_try::Verb::New(verb_try::New {
                pane: pane.clone(),
                run: run.clone(),
                directory: directory.clone(),
                env: env.clone().into_iter().collect(),
                name: name.clone(),
                helper_of: helper_of.clone(),
                hidden: *hidden,
                quiet: *quiet,
                show_in_sidebar: *show_in_sidebar,
                tab: p.and_then(|p| p.tab.clone()),
                window: p.and_then(|p| p.window.clone()),
                split: p.and_then(|p| p.split.clone()),
                floating: p.and_then(|p| p.floating),
                scope: p.and_then(|p| p.scope.clone()),
                rect: p.and_then(|p| p.rect).map(super::workspace::wire::rect_to_wire),
                minimized: p.and_then(|p| p.minimized),
                machine: p.and_then(|_| machine.clone()),
                beside: p.and_then(|p| p.beside.clone()),
                ratio_percent: p.and_then(|p| p.ratio_percent).map(u32::from),
                r#type: typed.name.clone(),
                args_json: typed.args_json(),
            })
        }
        Intent::Reopen { pane, machine, focus, .. } => verb_try::Verb::Reopen(verb_try::Reopen {
            pane: pane.clone(),
            machine: machine.clone().filter(|_| *focus),
            focus: *focus,
        }),
        Intent::Adopt { whom, parent, .. } => verb_try::Verb::Adopt(verb_try::Adopt {
            whom: Some(match whom {
                Adoptees::Pane(pane) => verb_try::adopt::Whom::Pane(pane.clone()),
                Adoptees::HelpersOf(old) => verb_try::adopt::Whom::HelpersOf(old.clone()),
            }),
            parent: parent.clone(),
        }),
        Intent::CanvasOpen { name, document, beside, show_in_sidebar, .. } => {
            canvas_open_out(name.as_ref(), document, beside.as_ref(), *show_in_sidebar)
        }
        Intent::CanvasWrite { pane, document, .. } => {
            verb_try::Verb::CanvasWrite(verb_try::CanvasWrite {
                pane: pane.clone(),
                document: Some(document_out(document)),
            })
        }
        Intent::Workspace { change, .. } => {
            let change = change.clone().naming_group(|group| {
                let asked = Asked::Pause(proto::msg_request::Pause { group: group.to_string() });
                match (naming.group)(asked) {
                    Asked::Pause(pause) => pause.group,
                    _ => group.to_string(),
                }
            });
            verb_try::Verb::Workspace(proto::WorkspaceVerb {
                change: Some(super::workspace::wire::to_peer(&change)),
            })
        }
    }
}

fn canvas_open_out(
    name: Option<&String>,
    document: &CanvasDocument,
    beside: Option<&Beside>,
    show_in_sidebar: Option<bool>,
) -> verb_try::Verb {
    verb_try::Verb::CanvasOpen(verb_try::CanvasOpen {
        name: name.cloned(),
        show_in_sidebar,
        document: Some(document_out(document)),
        beside: beside.map(|beside| beside.pane.clone()),
        side: beside.and_then(|beside| beside.side).map(|side| side.as_str().to_string()),
        ratio_percent: beside.and_then(|beside| beside.ratio_percent).map(u32::from),
    })
}

const MARKDOWN: &str = "markdown";
const HTML: &str = "html";
const URL: &str = "url";
const IMAGE: &str = "image";

fn document_out(document: &CanvasDocument) -> verb_try::Document {
    let title = document.title.clone();
    let text = |kind: &str| verb_try::Document {
        kind: kind.to_string(),
        body: String::from_utf8_lossy(&document.bytes).into_owned(),
        title: title.clone(),
        ..Default::default()
    };
    match document.kind {
        CanvasDocumentKind::Markdown => text(MARKDOWN),
        CanvasDocumentKind::Html => text(HTML),
        CanvasDocumentKind::Url => {
            verb_try::Document { daemon: document.daemon.clone(), ..text(URL) }
        }
        CanvasDocumentKind::Image(image) => verb_try::Document {
            kind: IMAGE.to_string(),
            title,
            image: document.bytes.clone(),
            image_type: image.media_type().to_string(),
            ..Default::default()
        },
    }
}

fn document_in(document: Option<verb_try::Document>) -> Option<CanvasDocument> {
    let document = document?;
    let (kind, bytes) = match document.kind.as_str() {
        MARKDOWN => (CanvasDocumentKind::Markdown, document.body.into_bytes()),
        HTML => (CanvasDocumentKind::Html, document.body.into_bytes()),
        URL => (CanvasDocumentKind::Url, document.body.into_bytes()),
        IMAGE => {
            let image = CanvasImageType::from_media_type(&document.image_type)?;
            (CanvasDocumentKind::Image(image), document.image)
        }
        _ => return None,
    };
    Some(CanvasDocument { kind, bytes, title: document.title, daemon: document.daemon })
}

#[expect(clippy::too_many_lines, reason = "one mapping per verb in the protocol")]
fn intent_in(tried: proto::VerbTry) -> Option<Intent> {
    let unless: Option<Vec<Unless>> = tried.unless.iter().map(|word| Unless::parse(word)).collect();
    let guards = Guards {
        expect: expect_in(tried.expect.unwrap_or_default())?,
        unless: unless?,
        give_up_after_ms: None,
    };
    Some(match tried.verb? {
        verb_try::Verb::Compact(compact) => {
            Intent::Compact { pane: compact.pane, focus: compact.focus, then: compact.then, guards }
        }
        verb_try::Verb::Clear(clear) => {
            Intent::Clear { pane: clear.pane, then: clear.then, guards }
        }
        verb_try::Verb::Type(line) => Intent::Type {
            pane: line.pane,
            text: line.text,
            turn_by: if line.chore { TurnBy::Chore } else { TurnBy::Message },
            guards,
        },
        verb_try::Verb::Send(send) => Intent::Send {
            pane: send.pane,
            text: send.text,
            keys: send.keys,
            enter: send.enter,
            append: send.append,
            confirm: send.confirm,
            force: send.force,
            guards,
        },
        verb_try::Verb::Close(close) => Intent::Close {
            pane: close.pane,
            with_parent: close.with_parent,
            after_turn: close.after_turn,
            by_own: None,
            guards,
        },
        verb_try::Verb::GroupNew(new) => group_intent(Asked::GroupNew(new), guards)?,
        verb_try::Verb::GroupSet(set) => group_intent(Asked::GroupSet(set), guards)?,
        verb_try::Verb::GroupMembers(asked) => group_intent(Asked::GroupMembers(asked), guards)?,
        verb_try::Verb::GroupDelete(asked) => group_intent(Asked::GroupDelete(asked), guards)?,
        verb_try::Verb::Pause(pause) => group_intent(Asked::Pause(pause), guards)?,
        verb_try::Verb::Resume(resume) => group_intent(Asked::Resume(resume), guards)?,
        verb_try::Verb::Rename(rename) => {
            Intent::Rename { pane: rename.pane, name: rename.name, guards }
        }
        verb_try::Verb::Call(call) => Intent::Call {
            pane: call.pane,
            method: call.method,
            args: serde_json::from_str(&call.args_json).ok()?,
            caller: call.caller,
            through: call.through,
            guards,
        },
        verb_try::Verb::Color(color) => {
            Intent::Color { pane: color.pane, color: color.color, guards }
        }
        verb_try::Verb::RestartType(restart) => {
            Intent::RestartType { pane: restart.pane, start_over: restart.start_over, guards }
        }
        verb_try::Verb::Quiet(quiet) => {
            Intent::Quiet { pane: quiet.pane, quiet: quiet.quiet, guards }
        }
        verb_try::Verb::Seen(seen) => Intent::Seen { pane: seen.pane, seen: seen.seen, guards },
        verb_try::Verb::Hidden(hidden) => {
            Intent::Hidden { pane: hidden.pane, hidden: hidden.hidden, guards }
        }
        verb_try::Verb::Restart(restart) => {
            Intent::Restart { pane: restart.pane, env: restart.env.into_iter().collect(), guards }
        }
        // The daemon that hears an unplaced try is the machine it was asked of; a placed try
        // crosses to the workstation and carries its target machine with it.
        verb_try::Verb::New(new) => new_intent_in(new, guards)?,
        verb_try::Verb::Reopen(reopen) => Intent::Reopen {
            pane: reopen.pane,
            machine: reopen.machine,
            focus: reopen.focus,
            guards,
        },
        verb_try::Verb::Adopt(adopt) => Intent::Adopt {
            whom: match adopt.whom? {
                verb_try::adopt::Whom::Pane(pane) => Adoptees::Pane(pane),
                verb_try::adopt::Whom::HelpersOf(old) => Adoptees::HelpersOf(old),
            },
            parent: adopt.parent,
            guards,
        },
        verb_try::Verb::CanvasOpen(open) => {
            let side = match open.side.as_deref() {
                Some(word) => Some(Side::parse(word)?),
                None => None,
            };
            let ratio_percent = match open.ratio_percent {
                Some(percent) => Some(u8::try_from(percent).ok().filter(|p| (1..100).contains(p))?),
                None => None,
            };
            Intent::CanvasOpen {
                name: open.name,
                show_in_sidebar: open.show_in_sidebar,
                document: document_in(open.document)?,
                beside: open.beside.map(|pane| Beside { pane, side, ratio_percent }),
                guards,
            }
        }
        verb_try::Verb::CanvasWrite(write) => {
            Intent::CanvasWrite { pane: write.pane, document: document_in(write.document)?, guards }
        }
        verb_try::Verb::Workspace(asked) => {
            Intent::Workspace { change: super::workspace::wire::from_peer(asked.change?), guards }
        }
        verb_try::Verb::Post(post) => Intent::Post {
            about: post.about,
            to: post.to,
            group: post.group,
            between: post.between,
            body: post.body,
            delivery: match post.delivery.as_deref() {
                Some("now") => Some(Delivery::Now),
                Some("when_idle") => Some(Delivery::WhenIdle),
                _ => None,
            },
            options: post.options,
            recommended: post.recommended,
            no_reply: post.no_reply,
            raised: post.raised.map(|raised| Raise {
                source: raised.source,
                operation: raised.operation,
                data: serde_json::from_str(&raised.data_json).unwrap_or_default(),
            }),
            program: None,
            guards,
        },
        verb_try::Verb::Ring(ring) => {
            Intent::Ring { member: ring.member, group: ring.group, guards }
        }
    })
}

fn group_intent(asked: Asked, guards: Guards) -> Option<Intent> {
    let (group, change) = super::group::requested(asked)?;
    Some(Intent::Group { group, change, program: None, guards })
}

fn new_intent_in(new: verb_try::New, guards: Guards) -> Option<Intent> {
    let typed = zeno_lua::host::NewPaneType::read(new.r#type, &new.args_json).ok()?;
    let placement = zeno_lua::host::NewPlacement {
        tab: new.tab,
        window: new.window,
        split: new.split,
        floating: new.floating,
        scope: new.scope,
        rect: new.rect.map(super::workspace::wire::rect_from_wire),
        minimized: new.minimized,
        beside: new.beside,
        // A share no percentage holds becomes 0, which the placement's check refuses.
        ratio_percent: new.ratio_percent.map(|ratio| u8::try_from(ratio).unwrap_or(0)),
    };
    let placed = !placement.is_empty();
    Some(Intent::New {
        pane: new.pane,
        machine: placed.then_some(new.machine).flatten(),
        run: new.run,
        directory: new.directory,
        env: new.env.into_iter().collect(),
        name: new.name,
        helper_of: new.helper_of,
        hidden: new.hidden,
        quiet: new.quiet,
        show_in_sidebar: new.show_in_sidebar,
        typed,
        placement: placed.then_some(placement),
        guards,
    })
}

const SESSION: &str = "session";
const HARNESS: &str = "harness";
const PARENT: &str = "parent";
/// What a daemon before protocol 1.21 calls [`PARENT`], and still reads in place of it.
const MAKER: &str = "maker";
const STATE: &str = "state";
const CONTEXT_GENERATION: &str = "context_generation";

/// How a guard word is spelled to a daemon speaking protocol 1.`speaks`.
fn guard_word(speaks: u32, guard: GuardWord) -> &'static str {
    if guard == GuardWord::Parent && speaks < proto::version::PARENT_WORDS {
        MAKER
    } else {
        guard.as_str()
    }
}

fn expect_out(peer: &Peer, speaks: u32, expect: &Expect) -> proto::Expect {
    let mut absent = Vec::new();
    let mut plain = |name: &str, want: &Option<Want<String>>| match want {
        Some(Want::Is(value)) => Some(value.clone()),
        Some(Want::Absent) => {
            absent.push(name.to_string());
            None
        }
        None => None,
    };
    let session = plain(SESSION, &expect.session);
    let harness = plain(HARNESS, &expect.harness);
    let parent = plain(guard_word(speaks, GuardWord::Parent), &expect.parent);
    let state = plain(STATE, &expect.state);
    let context_generation = match &expect.context_generation {
        Some(Want::Is(generation)) => Some(*generation),
        Some(Want::Absent) => {
            absent.push(CONTEXT_GENERATION.to_string());
            None
        }
        None => None,
    };
    let episodes = expect.episodes.iter().map(|(episode, want)| {
        let mut said = expect::Episode {
            episode: episode.word().as_str().to_string(),
            ..expect::Episode::default()
        };
        match want {
            EpisodeWant::Absent => said.absent = true,
            EpisodeWant::Number(number) => said.number = Some(*number),
            EpisodeWant::Fields(fields) => {
                said.fields = fields
                    .iter()
                    .map(|(name, value)| expect::Field {
                        name: name.clone(),
                        value: Some(match value {
                            Scalar::Bool(flag) => expect::field::Value::Flag(*flag),
                            Scalar::Int(number) => expect::field::Value::Number(*number),
                            Scalar::Text(text) => expect::field::Value::Text(text.clone()),
                        }),
                    })
                    .collect();
            }
        }
        said
    });
    proto::Expect {
        session,
        harness,
        parent,
        state,
        compacting_itself: expect.compacting_itself,
        context_generation,
        episodes: episodes.collect(),
        holding: match &expect.holding {
            Some(Want::Is(holding)) => Some(expect::Holding {
                group: peer.outward(&holding.group),
                member: peer.outward(&holding.member),
                first: holding.first,
                revision: holding.revision,
                epoch: holding.epoch,
                member_instance: holding.member_instance,
                stale: holding.stale,
            }),
            Some(Want::Absent) | None => None,
        },
        no_holding: matches!(expect.holding, Some(Want::Absent)),
        absent,
    }
}

fn expect_in(said: proto::Expect) -> Option<Expect> {
    let absent = |name: &str| said.absent.iter().any(|absent| absent == name);
    let plain = |name: &str, value: Option<String>| match value {
        Some(value) => Some(Want::Is(value)),
        None => absent(name).then_some(Want::Absent),
    };
    let known = [SESSION, HARNESS, PARENT, MAKER, STATE, CONTEXT_GENERATION];
    if said.absent.iter().any(|name| !known.contains(&name.as_str())) {
        return None;
    }
    let mut episodes = BTreeMap::new();
    for episode in &said.episodes {
        let want = if episode.absent {
            EpisodeWant::Absent
        } else if let Some(number) = episode.number {
            EpisodeWant::Number(number)
        } else {
            let fields: Option<BTreeMap<String, Scalar>> = episode
                .fields
                .iter()
                .map(|field| {
                    let value = match field.value.clone()? {
                        expect::field::Value::Flag(flag) => Scalar::Bool(flag),
                        expect::field::Value::Number(number) => Scalar::Int(number),
                        expect::field::Value::Text(text) => Scalar::Text(text),
                    };
                    Some((field.name.clone(), value))
                })
                .collect();
            EpisodeWant::Fields(fields?)
        };
        episodes.insert(Episode::parse(&episode.episode)?, want);
    }
    Some(Expect {
        session: plain(SESSION, said.session.clone()),
        harness: plain(HARNESS, said.harness.clone()),
        parent: match said.parent.clone() {
            Some(parent) => Some(Want::Is(parent)),
            None => (absent(PARENT) || absent(MAKER)).then_some(Want::Absent),
        },
        state: plain(STATE, said.state.clone()),
        compacting_itself: said.compacting_itself,
        context_generation: match said.context_generation {
            Some(generation) => Some(Want::Is(generation)),
            None => absent(CONTEXT_GENERATION).then_some(Want::Absent),
        },
        episodes,
        holding: match said.holding {
            Some(holding) => Some(Want::Is(Holding {
                group: holding.group,
                member: holding.member,
                first: holding.first,
                revision: holding.revision,
                epoch: holding.epoch,
                member_instance: holding.member_instance,
                stale: holding.stale,
            })),
            None => said.no_holding.then_some(Want::Absent),
        },
    })
}

#[cfg(test)]
mod tests {
    use zeno_lua::host::{NewPaneType, PluginId, PluginIdentity};
    use zeno_verbs::asked;

    use crate::verbs::{State, now_ms};

    use zeno_lua::group_change::GroupChange;

    use super::*;

    #[test]
    fn only_the_newest_call_for_a_pane_waits_for_a_link() {
        let following = Following::default();
        let call = |pane: &str, line: u32| verb_try::Call {
            pane: pane.into(),
            args_json: line.to_string(),
            ..verb_try::Call::default()
        };
        let places: Vec<bool> = (0..2000).map(|line| following.put(call("viewer", line))).collect();
        assert_eq!(places.iter().filter(|needed| **needed).count(), 1, "one place in the queue");
        assert!(following.put(call("notes", 1)));
        assert_eq!(following.take("viewer"), Some(call("viewer", 1999)));
        assert_eq!(following.take("viewer"), None);
        assert!(following.put(call("viewer", 2000)), "the one before was written");
    }

    /// What a daemon of this build speaks.
    const THIS: u32 = proto::version::PROTOCOL.minor;

    fn peer() -> Peer {
        Peer { name: "devenv".into(), calls_us: "laptop".into() }
    }

    fn holding(group: &str, member: &str) -> Holding {
        Holding {
            group: group.into(),
            member: member.into(),
            first: 4,
            revision: 5,
            epoch: 6,
            member_instance: 7,
            stale: false,
        }
    }

    #[test]
    fn an_expect_crosses_a_link_whole_with_its_holding_in_the_other_machines_names() {
        let rest = BTreeMap::from([
            ("since_ms".to_string(), Scalar::Int(41)),
            ("reported".to_string(), Scalar::Bool(true)),
        ]);
        let expect = Expect {
            session: Some(Want::Is("s1".into())),
            harness: Some(Want::Absent),
            parent: None,
            state: Some(Want::Is("idle".into())),
            compacting_itself: Some(false),
            context_generation: Some(Want::Absent),
            episodes: BTreeMap::from([
                (Episode::Rest, EpisodeWant::Fields(rest)),
                (Episode::Block, EpisodeWant::Absent),
                (Episode::Turn, EpisodeWant::Number(7)),
            ]),
            holding: Some(Want::Is(holding("review", "otter@devenv"))),
        };
        let there =
            Expect { holding: Some(Want::Is(holding("review@laptop", "otter"))), ..expect.clone() };
        assert_eq!(expect_in(expect_out(&peer(), THIS, &expect)), Some(there));
    }

    #[test]
    fn an_expect_that_wants_no_holding_crosses_as_one() {
        let expect = Expect { holding: Some(Want::Absent), ..Expect::default() };
        assert_eq!(expect_in(expect_out(&peer(), THIS, &expect)), Some(expect));
        assert_eq!(expect_in(proto::Expect::default()), Some(Expect::default()));
    }

    #[test]
    fn a_daemon_from_before_parent_words_is_told_maker_and_either_word_is_read() {
        let expect = Expect { parent: Some(Want::Absent), ..Expect::default() };
        let older = proto::version::PARENT_WORDS - 1;
        assert_eq!(expect_out(&peer(), older, &expect).absent, ["maker"]);
        assert_eq!(expect_out(&peer(), THIS, &expect).absent, ["parent"]);
        for speaks in [older, THIS] {
            assert_eq!(expect_in(expect_out(&peer(), speaks, &expect)), Some(expect.clone()));
        }
        let ending = Ending::guard(GuardWord::Parent);
        let told = ending_out(older, &UseId("u1".into()), 1, &ending);
        assert_eq!(told.guard, "maker");
        assert_eq!(ending_in(&told), Some(ending.clone()));
        assert_eq!(ending_out(THIS, &UseId("u1".into()), 1, &ending).guard, "parent");
    }

    #[test]
    fn an_absent_field_this_daemon_does_not_know_is_not_read_as_no_guard() {
        let said = proto::Expect { absent: vec!["mood".into()], ..proto::Expect::default() };
        assert_eq!(expect_in(said), None);
    }

    fn crossed(intent: &Intent) -> Option<Intent> {
        let guards = intent.guards();
        let naming = Naming { is_pane: &|name| name.starts_with('p'), group: &|asked| asked };
        intent_in(proto::VerbTry {
            expect: Some(expect_out(&peer(), THIS, &guards.expect)),
            unless: guards.unless.iter().map(|u| u.word().as_str().to_string()).collect(),
            verb: Some(verb_of(&peer(), &naming, intent)),
            ..proto::VerbTry::default()
        })
    }

    #[test]
    fn a_canvas_verb_crosses_a_link_as_it_is() {
        let document = |kind, bytes: &[u8]| CanvasDocument {
            kind,
            bytes: bytes.to_vec(),
            title: "Report".into(),
            daemon: if kind == CanvasDocumentKind::Url { "d2" } else { "" }.into(),
        };
        let open = |beside| Intent::CanvasOpen {
            show_in_sidebar: None,
            name: Some("report".into()),
            document: document(CanvasDocumentKind::Markdown, b"# Hi"),
            beside,
            guards: Guards::default(),
        };
        let beside = Beside { pane: "p1".into(), side: Some(Side::Up), ratio_percent: Some(30) };
        for open in [open(None), open(Some(beside))] {
            assert_eq!(crossed(&open), Some(open));
        }
        for (kind, bytes) in [
            (CanvasDocumentKind::Html, &b"<p>"[..]),
            (CanvasDocumentKind::Url, b"https://example.com/"),
            (CanvasDocumentKind::Image(CanvasImageType::Png), b"\x89PNG\r\n\x1a\n\xff"),
        ] {
            let write = Intent::CanvasWrite {
                pane: "p1".into(),
                document: document(kind, bytes),
                guards: Guards::default(),
            };
            assert_eq!(crossed(&write), Some(write));
        }
    }

    #[test]
    fn a_verb_crosses_a_link_with_its_members_renamed_and_its_panes_as_they_are() {
        let wake = |member: &str, group: &str| Intent::Ring {
            member: member.into(),
            group: group.into(),
            guards: Guards::default(),
        };
        assert_eq!(crossed(&wake("otter@devenv", "review")), Some(wake("otter", "review@laptop")));

        let compact = Intent::Compact {
            pane: "p1".into(),
            focus: Some("the plan".into()),
            then: Some("carry on".into()),
            guards: Guards { unless: vec![Unless::Holding], ..Guards::default() },
        };
        assert_eq!(crossed(&compact), Some(compact));

        let restart = Intent::Restart {
            pane: "p1".into(),
            env: BTreeMap::from([("DEBUG".to_string(), "1".to_string())]),
            guards: Guards::default(),
        };
        assert_eq!(crossed(&restart), Some(restart));

        // The machine is who the try is sent to, and is not said again inside it.
        let new = |machine: Option<&str>| Intent::New {
            pane: Some("p2".into()),
            typed: NewPaneType::read(Some("files.browser".into()), r#"{"root":"/"}"#).unwrap(),
            show_in_sidebar: None,
            machine: machine.map(str::to_string),
            run: Some("echo 'a b'".into()),
            directory: Some("/tmp".into()),
            env: BTreeMap::from([("DEBUG".to_string(), "1".to_string())]),
            name: Some("reviewer".into()),
            helper_of: Some("p1".into()),
            hidden: true,
            quiet: Some(false),
            placement: None,
            guards: Guards::default(),
        };
        assert_eq!(crossed(&new(Some("devenv"))), Some(new(None)));

        let reopen = |machine: Option<&str>, focus| Intent::Reopen {
            pane: "p1".into(),
            machine: machine.map(str::to_string),
            focus,
            guards: Guards::default(),
        };
        assert_eq!(crossed(&reopen(Some("devenv"), false)), Some(reopen(None, false)));
        assert_eq!(crossed(&reopen(Some("box"), true)), Some(reopen(Some("box"), true)));

        for whom in [Adoptees::Pane("p1".into()), Adoptees::HelpersOf("p2".into())] {
            let adopt = Intent::Adopt { whom, parent: "p3".into(), guards: Guards::default() };
            assert_eq!(crossed(&adopt), Some(adopt));
        }

        let post = |about: &str, to: &str, group: &str| Intent::Post {
            about: Some(about.into()),
            to: vec![to.into()],
            group: Some(group.into()),
            between: vec![about.into(), to.into()],
            body: "b".into(),
            delivery: None,
            options: Vec::new(),
            recommended: None,
            no_reply: false,
            raised: Some(Raise {
                source: "builtin".into(),
                operation: "over".into(),
                data: serde_json::json!({ "limit": 3 }),
            }),
            program: None,
            guards: Guards::default(),
        };
        assert_eq!(
            crossed(&post("p1", "otter@devenv", "review")),
            Some(post("p1", "otter", "review@laptop"))
        );
        assert_eq!(
            crossed(&post("p1", "@human", "review")),
            Some(post("p1", "@human", "review@laptop"))
        );
    }

    #[test]
    fn a_change_to_a_group_crosses_a_link_whole_and_needs_the_protocol_that_has_it() {
        let names = || vec!["builder".to_string()];
        let policy = zeno_msg::PolicyFields {
            membership: Some(Vec::new()),
            delivery: Some(zeno_msg::Delivery::WhenIdle),
            ..Default::default()
        };
        for change in [
            GroupChange::New { members: names(), policy: policy.clone() },
            GroupChange::New { members: names(), policy: zeno_msg::PolicyFields::default() },
            GroupChange::Set { policy },
            GroupChange::Add { members: names() },
            GroupChange::Remove { members: names() },
            GroupChange::Delete,
            GroupChange::Pause,
            GroupChange::Resume,
        ] {
            let guards = Guards::default();
            let intent = Intent::Group { group: "crew".into(), change, program: None, guards };
            assert_eq!(crossed(&intent).as_ref(), Some(&intent));
            let naming = Naming { is_pane: &|_| false, group: &|asked| asked };
            let verb = Some(verb_of(&peer(), &naming, &intent));
            assert_eq!(minor_needed(&proto::VerbTry { verb, ..tried(1) }), 28, "{intent:?}");
        }
    }

    #[test]
    fn a_conversation_is_asked_for_by_the_receivers_name_for_its_group() {
        let there = |asked| match asked {
            Asked::Pause(pause) => {
                let group = format!("{}@lap", pause.group);
                Asked::Pause(proto::msg_request::Pause { group })
            }
            other => other,
        };
        let naming = Naming { is_pane: &|_| false, group: &there };
        let close = |group: &str| Intent::Workspace {
            change: zeno_lua::workspace::Change::MsgClose { group: Some(group.into()), pane: None },
            guards: Guards::default(),
        };
        let verb = Some(verb_of(&peer(), &naming, &close("g")));
        let sent = proto::VerbTry { verb, ..tried(1) };
        assert_eq!(minor_needed(&sent), 28);
        assert_eq!(intent_in(sent), Some(close("g@lap")));
    }

    fn tried(try_number: u32) -> proto::VerbTry {
        proto::VerbTry {
            use_id: "u1".into(),
            try_number,
            deadline_at_ms: 5000,
            left_ms: 4000,
            ..proto::VerbTry::default()
        }
    }

    #[test]
    fn tracking_requires_the_protocol_that_preserves_the_plugins_source() {
        let post = |raised| proto::VerbTry {
            verb: Some(verb_try::Verb::Post(verb_try::Post { raised, ..Default::default() })),
            ..tried(1)
        };
        assert_eq!(minor_needed(&post(None)), proto::version::VERBS);
        let raised = verb_try::Raised {
            source: "builtin".into(),
            operation: "question".into(),
            ..Default::default()
        };
        let tracked = post(Some(raised));
        assert_eq!(minor_needed(&tracked), proto::version::BANNER_ANSWER_SOURCE);
        assert_eq!(
            proto::since::newest_minor("VerbTry", &tracked.encode_to_vec(), &[]),
            proto::version::BANNER_ANSWER_SOURCE,
        );
    }

    #[test]
    fn a_web_page_or_an_image_needs_a_daemon_that_reads_one_from_a_verb() {
        let needed_from = |kind, bytes: &[u8], daemon: &str| {
            let (bytes, title, daemon) = (bytes.to_vec(), String::new(), daemon.to_string());
            let document = CanvasDocument { kind, bytes, title, daemon };
            let write = verb_try::CanvasWrite {
                pane: "p1".into(),
                document: Some(document_out(&document)),
            };
            let open = verb_try::CanvasOpen {
                document: Some(document_out(&document)),
                ..Default::default()
            };
            let of = |verb| minor_needed(&proto::VerbTry { verb: Some(verb), ..tried(1) });
            let needed = of(verb_try::Verb::CanvasWrite(write));
            assert_eq!(of(verb_try::Verb::CanvasOpen(open)), needed);
            needed
        };
        let needed = |kind, bytes: &[u8]| needed_from(kind, bytes, "");
        let png = CanvasDocumentKind::Image(CanvasImageType::Png);
        assert_eq!(needed(CanvasDocumentKind::Html, b"<p>"), 23);
        assert_eq!(
            needed(CanvasDocumentKind::Url, b"https://example.com/"),
            proto::version::CANVAS_VERB_KINDS
        );
        assert_eq!(needed(png, b"\x89PNG"), proto::version::CANVAS_VERB_KINDS);
        assert_eq!(
            needed_from(CanvasDocumentKind::Url, b"http://localhost/", "d2"),
            proto::version::CANVAS_MACHINES
        );
    }

    #[test]
    fn a_try_that_waited_is_written_with_the_time_it_has_left_then() {
        let mut frame = Frame::VerbTry(tried(1));
        set_time_left(&mut frame, 3000);
        assert_eq!(frame, Frame::VerbTry(proto::VerbTry { left_ms: 2000, ..tried(1) }));
    }

    #[test]
    fn a_try_is_withdrawn_only_if_no_copy_of_it_can_have_left() {
        let (outbox, use_id) = (Outbox::default(), UseId("u1".into()));
        outbox.tries.sending(&use_id, 1);
        assert!(!outbox.tries.leaves(&tried(1), 5000), "its time ran out");
        assert!(outbox.withdraw(&use_id, 1));
        assert!(!outbox.tries.leaves(&tried(1), 1000), "withdrawn");

        outbox.tries.sending(&use_id, 2);
        assert!(!outbox.tries.leaves(&tried(1), 1000), "an earlier try's copy");
        assert!(outbox.tries.leaves(&tried(2), 1000));
        outbox.tries.sending(&use_id, 2);
        assert!(!outbox.withdraw(&use_id, 2), "a copy left before this one");
        assert!(!outbox.tries.leaves(&tried(2), 1000), "and this one does not");

        outbox.may_have_left(&use_id, 3);
        outbox.tries.sending(&use_id, 3);
        assert!(!outbox.withdraw(&use_id, 3), "the daemon before this one may have sent it");
    }

    /// A link whose writer another thread holds until told to let go.
    struct HeldLink {
        link: Arc<Link>,
        far: std::os::unix::net::UnixStream,
        let_go: mpsc::Sender<()>,
    }

    impl HeldLink {
        fn new() -> HeldLink {
            let (near, far) = std::os::unix::net::UnixStream::pair().unwrap();
            far.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let link = Link::over(&near);
            let ((holds, held), (let_go, told)) = (mpsc::channel(), mpsc::channel());
            let holding = Arc::clone(&link);
            std::thread::spawn(move || {
                holding.send_made(|| {
                    holds.send(()).unwrap();
                    let _ = told.recv();
                    None
                })
            });
            held.recv().unwrap();
            HeldLink { link, far, let_go }
        }

        /// Writes `tried` from another thread, given time to reach the writer it waits for.
        fn writing(&self, outbox: &Outbox, tried: proto::VerbTry) -> std::thread::JoinHandle<()> {
            let (link, in_flight) = (Arc::clone(&self.link), Arc::clone(&outbox.tries));
            let use_id = UseId(tried.use_id.clone());
            let outgoing = Outgoing { frame: Frame::VerbTry(tried), what: "try", use_id };
            let writing = std::thread::spawn(move || write(&link, &in_flight, outgoing));
            std::thread::sleep(Duration::from_millis(100));
            writing
        }

        /// The next frame the far end reads, once `writing` is done.
        fn read_after(mut self, writing: std::thread::JoinHandle<()>) -> Frame {
            self.let_go.send(()).unwrap();
            writing.join().unwrap();
            self.link.send_frames(vec![Frame::Cancel(proto::Cancel { id: 99 })]).unwrap();
            let read = proto::connection::receive::<proto::PeerFrame>(&mut self.far);
            read.unwrap().and_then(|read| read.frame).expect("a frame")
        }
    }

    #[test]
    fn a_try_withdrawn_while_it_waits_for_the_links_writer_is_never_sent() {
        let (held, outbox, use_id) = (HeldLink::new(), Outbox::default(), UseId("u1".into()));
        outbox.sending(&use_id, 1);
        let patient = now_ms() + 60_000;
        let writing = held.writing(&outbox, proto::VerbTry { deadline_at_ms: patient, ..tried(1) });
        assert!(outbox.withdraw(&use_id, 1), "it has not left");
        let read = held.read_after(writing);
        assert_eq!(read, Frame::Cancel(proto::Cancel { id: 99 }), "the frame sent after it");
    }

    #[test]
    fn the_time_a_try_waits_for_the_links_writer_comes_off_the_time_it_has_left() {
        let (held, outbox) = (HeldLink::new(), Outbox::default());
        outbox.sending(&UseId("u1".into()), 1);
        let deadline_at_ms = now_ms() + 60_000;
        let writing = held.writing(&outbox, proto::VerbTry { deadline_at_ms, ..tried(1) });
        let left_ms = deadline_at_ms - now_ms();
        let Frame::VerbTry(read) = held.read_after(writing) else { panic!("the try was sent") };
        assert!(read.left_ms <= left_ms, "{} of at most {left_ms}", read.left_ms);
    }

    /// A plugin's compaction for another machine, bound and marked sent.
    struct Sending {
        verbs: Verbs,
        plugin: PluginIdentity,
        use_id: UseId,
        directory: std::path::PathBuf,
    }

    impl Sending {
        fn new(name: &str) -> Sending {
            let directory =
                std::env::temp_dir().join(format!("zeno-verbs-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&directory);
            std::fs::create_dir_all(&directory).unwrap();
            let (worker, _) = crate::plugins::WorkerSender::channel();
            let verbs = Verbs::new(worker, &directory.join("daemon.sock"));
            let (mut state, journals, _) = State::open(&verbs.directory);
            let plugin = PluginIdentity::named(PluginId::new("carrier").unwrap());
            let intent = Intent::Compact {
                pane: "p1".into(),
                focus: None,
                then: None,
                guards: Guards::default(),
            };
            let call = asked::Call {
                caller: plugin.caller(),
                operation: "tidy".into(),
                work: intent.work(),
                acting: "far".into(),
                give_up_after_ms: 60_000,
                fresh: UseId("u1".into()),
            };
            state.bindings.call(call, now_ms());
            let use_id = UseId("u1".into());
            state.intents.insert(use_id.clone(), intent);
            let decided = verbs.readied(state.bindings.send(&use_id));
            assert!(matches!(decided.effects.as_slice(), [asked::Effect::SendTry { .. }]));
            *verbs.state() = Some(state);
            *verbs.journals() = Some(journals);
            Sending { verbs, plugin, use_id, directory }
        }

        /// How its try stands, or nothing once a forgotten use is over.
        fn standing(&self) -> Option<asked::Standing> {
            let state = self.verbs.state();
            let binding = state.as_ref().unwrap().bindings.get(&self.use_id);
            binding.map(|binding| binding.standing.clone())
        }

        fn leaves(&self) -> bool {
            let now_ms = now_ms();
            let tried = proto::VerbTry { deadline_at_ms: now_ms + 60_000, ..tried(1) };
            self.verbs.outbox.tries.leaves(&tried, now_ms)
        }
    }

    impl Drop for Sending {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[test]
    fn a_try_forgotten_once_its_send_was_decided_is_not_sent() {
        let sending = Sending::new("forgotten");
        sending.verbs.forget(&sending.plugin, "tidy");
        assert!(!sending.verbs.still_sends(&sending.use_id, 1));
        assert!(!sending.leaves());
        assert_eq!(sending.standing(), None, "cancelled, as it never left, and so over");
    }

    #[test]
    fn a_try_forgotten_once_a_copy_left_is_for_the_far_daemon_to_end() {
        let sending = Sending::new("left");
        assert!(sending.verbs.still_sends(&sending.use_id, 1));
        assert!(sending.leaves());
        sending.verbs.forget(&sending.plugin, "tidy");
        assert_eq!(sending.standing(), Some(asked::Standing::CancelWanted));
    }

    #[test]
    fn a_try_forgotten_once_it_is_ready_for_its_link_is_not_written() {
        let sending = Sending::new("readied");
        assert!(sending.verbs.still_sends(&sending.use_id, 1));
        sending.verbs.forget(&sending.plugin, "tidy");
        assert!(!sending.leaves());

        let kept = Sending::new("kept");
        assert!(kept.verbs.still_sends(&kept.use_id, 1));
        assert!(kept.leaves(), "one that is not forgotten is");
    }

    #[test]
    fn a_record_crosses_a_link_as_it_stands() {
        let standings = [
            Standing::Queued,
            Standing::Line,
            Standing::Then,
            Standing::ThenBegun,
            Standing::Ended(Ending::guard(GuardWord::Session)),
        ];
        for standing in standings {
            let held = Held { try_number: 3, standing };
            assert_eq!(held_in(held_out(THIS, &UseId("u1".into()), &held)), Some(held));
        }
        assert_eq!(held_in(proto::VerbRecord::default()), None);
    }

    #[test]
    fn an_ending_crosses_a_link_with_its_guard_and_its_step() {
        let told = |ending: &Ending| ending_out(THIS, &UseId("u1".into()), 1, ending);
        let endings = [
            Ending::done().again(),
            Ending::guard(GuardWord::Session),
            Ending::unknown(Reason::Interrupted).at(Step::Then),
            Ending::done().with(Detail::Restarted {
                program: "claude".into(),
                killed: true,
                typed: "claude --resume s-1".into(),
            }),
            Ending::done()
                .with(Detail::Made { pane: "p2ve6eydan".into(), callsign: "otter".into() }),
            Ending::done().with(Detail::Forwarded {
                id: "0123456789abcdef".into(),
                listen: "127.0.0.1:3000".into(),
                url: Some("http://127.0.0.1:3000/".into()),
            }),
            Ending::done().with(Detail::Reached { url: "http://[::1]:3000/".into() }),
            Ending::done().with(Detail::MadeCanvas {
                pane: "p2ve6eydan".into(),
                callsign: "otter".into(),
                revision: 1,
            }),
            Ending::done().with(Detail::CanvasWritten { revision: 7 }),
            Ending::done().with(Detail::Adopted { helpers: vec!["p1".into(), "p2".into()] }),
        ];
        for ending in endings {
            assert_eq!(ending_in(&told(&ending)), Some(ending));
        }
        let unknown = proto::VerbEnded { outcome: "vanished".into(), ..told(&Ending::done()) };
        assert_eq!(ending_in(&unknown), None);
    }
}
