//! Links to other machines' daemons (MIP-4, section 11; Fencil: messaging-across-machines), over
//! which groups span machines.
//!
//! The app holds each link: it tells this daemon, with a `msg.peer` request it keeps open,
//! where another machine's daemon is forwarded on this one, and this daemon dials it for as
//! long as that request lasts, again whenever the link drops. The daemon dialed serves the link
//! as a connection of the peer kind. After the two introduce themselves either side calls the
//! other on the one connection, since ssh forwards it in one direction only.
//!
//! A call is answered on a thread of its own: answering a post makes calls of its own - the new
//! entry sent on to other machines - whose replies the reader has to be free to take.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use proto::msg_answer;
use proto::peer_call::Call as Called;
use proto::peer_frame::Frame;
use proto::peer_reply::Reply as Replied;
use proto::version::HOME_ATTENDED;
use proto::{ConnectionKind, PeerFrame};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::connection;
use zeno_msg::{Away, Call, Caller, Peer, Reach, Refusal, Settle, Settled, Tell, is_machine};

use super::presence::Panes;
use super::{Holding, LOOK_UP, wire};
use crate::api::over_link::{self, Channels};
use crate::clock::{self, now_ms};
use crate::counted::Counted;
use crate::session::{Reply, Shared};
use crate::settle;

/// How long a peer call made on the plugin thread may wait in total (write + reply).
const PLUGIN_CALL: Duration = Duration::from_secs(2);
/// The other daemon waits on its window for up to [`crate::core_actions::CORE_ACTION_WAIT`], and
/// its answer, that the window said nothing included, then has to cross the link.
const NAVIGATION_CALL: Duration = crate::core_actions::CORE_ACTION_WAIT.saturating_add(PLUGIN_CALL);

/// How long a call waits for its reply before the link counts as down for it.
const CALLING: Duration = Duration::from_secs(5);

/// A post's body is up to a mebibyte, over ssh.
const POSTING: Duration = Duration::from_secs(15);

/// How long a request carried to the human's home waits for its answer, but for a wait, which
/// waits for as long as its caller does. Longer than a post's, since answering it may make calls
/// of its own, to this machine among them.
const CARRYING: Duration = Duration::from_mins(1);

/// How long either side waits for the other's introduction.
const INTRODUCING: Duration = Duration::from_secs(5);

/// The longest a dialer waits between attempts while the far socket does not answer: the
/// tunnel is being reopened, and the link should come back soon after it does.
const REDIAL_AT_MOST: Duration = Duration::from_secs(5);

/// What a frame says the sender's pane participants it names are called (`PeerCall.called`).
type Callsigns = HashMap<String, String>;

/// What this machine's pane participants among `names` are called, for a frame that names them.
fn callsigns<'a>(shared: &Shared, names: impl IntoIterator<Item = &'a str>) -> Callsigns {
    let names: Vec<&str> = names.into_iter().collect();
    if names.is_empty() {
        return Callsigns::new();
    }
    let panes = Panes::of(shared);
    shared.messages().service.callsigns_of(names, &panes).into_iter().collect()
}

/// One connection to another machine's daemon.
#[derive(Debug)]
pub(crate) struct Link {
    pub(crate) peer: Peer,
    pub(crate) number: u64,
    pub(crate) configured_stop: Option<Arc<AtomicBool>>,
    /// The protocol the other daemon said it speaks when the connection opened, which says
    /// which calls it knows.
    pub(crate) speaks: proto::Version,
    writer: Arc<Mutex<UnixStream>>,
    calls: Sender<Outgoing>,
    /// The same socket, to shut it down by: a write blocked on a peer that stopped reading holds
    /// `writer`, and must not keep the link from closing.
    shutter: UnixStream,
    pending: Mutex<HashMap<u64, Sender<Progress>>>,
    next: AtomicU64,
    closed: AtomicBool,
    /// Calls from the other end that it no longer wants answered: carried waits whose callers
    /// hung up.
    cancelled: Mutex<HashSet<u64>>,
    /// Whether a window attends the other daemon, as it last said.
    attended_there: AtomicBool,
    /// Whether a window attends this daemon, as the other was last told.
    told_attended: AtomicBool,
    /// Connections of the API carried over this link, either way (`crate::api::over_link`).
    pub(crate) channels: Channels,
    tabs: Counted<BTreeMap<String, proto::TabPartMetadata>>,
}

/// A frame on its way to be written. Taken out as its write begins, or by a caller that has
/// stopped waiting, and then it is never written.
type Unwritten = Arc<Mutex<Option<Frame>>>;

struct Outgoing {
    frame: Unwritten,
    /// Told what becomes of a call's frame.
    caller: Option<Sender<Progress>>,
}

fn take(frame: &Unwritten) -> Option<Frame> {
    poison::lock(frame, "daemon.peer.unwritten").take()
}

/// What a caller hears of its call.
enum Progress {
    Written,
    Failed(std::io::Error),
    Replied(Box<proto::PeerReply>),
}

fn write(
    writer: &Mutex<UnixStream>,
    make: impl FnOnce() -> Option<Frame>,
) -> std::io::Result<bool> {
    let mut writer = poison::lock(writer, "daemon.peer.writer");
    let Some(frame) = make() else { return Ok(false) };
    connection::send(&mut *writer, &PeerFrame { frame: Some(frame) })?;
    Ok(true)
}

/// Writes calls in order until their link is dropped. A far end that has stopped reading blocks
/// this thread, and no caller.
fn write_calls(writer: &Mutex<UnixStream>, calls: &mpsc::Receiver<Outgoing>) {
    for Outgoing { frame, caller } in calls {
        let progress = match write(writer, || take(&frame)) {
            Ok(true) => Progress::Written,
            Ok(false) => continue,
            Err(error) => Progress::Failed(error),
        };
        if let Some(caller) = caller {
            let _ = caller.send(progress);
        }
    }
}

/// Test-only: the protocol this daemon takes every linked daemon to speak, as `1.19`, whatever
/// each said. Every daemon a test starts is built from one commit, so this is how a test meets
/// an older one. Debug builds only.
const PEERS_SPEAK: &str = "ZENO_DAEMON_PEERS_SPEAK";

fn peers_speak() -> Option<proto::Version> {
    let said = cfg!(debug_assertions).then(|| std::env::var(PEERS_SPEAK).ok()).flatten()?;
    let (major, minor) = said.split_once('.')?;
    Some(proto::Version { major: major.parse().ok()?, minor: minor.parse().ok()? })
}

/// Whether a window attends each end of a link, as the two introductions said.
#[derive(Clone, Copy)]
struct Attended {
    here: bool,
    there: bool,
}

/// Whether a window attends a daemon whose introduction said `said`. One too old to say is taken
/// to be attended, since nothing would ever say otherwise.
fn attended_there(speaks: proto::Version, said: bool) -> bool {
    speaks.minor < HOME_ATTENDED || said
}

impl Link {
    fn new(
        peer: Peer,
        speaks: proto::Version,
        stream: &UnixStream,
        attended: Attended,
        configured_stop: Option<Arc<AtomicBool>>,
    ) -> std::io::Result<Arc<Link>> {
        static NEXT_LINK: AtomicU64 = AtomicU64::new(1);
        let speaks = peers_speak().unwrap_or(speaks);
        let writer = Arc::new(Mutex::new(stream.try_clone()?));
        let (calls, queued) = mpsc::channel();
        let writing = Arc::clone(&writer);
        std::thread::Builder::new()
            .name("peer-calls".to_string())
            .spawn(move || write_calls(&writing, &queued))?;
        Ok(Arc::new(Link {
            peer,
            number: NEXT_LINK.fetch_add(1, Ordering::Relaxed),
            configured_stop,
            speaks,
            writer,
            calls,
            shutter: stream.try_clone()?,
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            cancelled: Mutex::new(HashSet::new()),
            attended_there: AtomicBool::new(attended_there(speaks, attended.there)),
            told_attended: AtomicBool::new(attended.here),
            channels: Channels::default(),
            tabs: Counted::new(BTreeMap::new()),
        }))
    }

    #[cfg(test)]
    pub(crate) fn over(stream: &UnixStream) -> Arc<Link> {
        let peer = Peer { name: "far".into(), calls_us: "near".into() };
        let attended = Attended { here: false, there: false };
        Link::new(peer, proto::version::PROTOCOL, stream, attended, None)
            .expect("a link over the stream")
    }

    /// Sends a frame of an API channel.
    pub(crate) fn send_api(&self, frame: proto::ApiFrame) -> std::io::Result<()> {
        self.send(Frame::Api(frame))
    }

    /// Whether the link has ended.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Sends `frames` in order, stopping at the first that cannot be written.
    pub(crate) fn send_frames(&self, frames: Vec<Frame>) -> std::io::Result<()> {
        frames.into_iter().try_for_each(|frame| self.send(frame))
    }

    fn send(&self, frame: Frame) -> std::io::Result<()> {
        self.send_made(|| Some(frame))
    }

    /// Sends the frame `make` gives, if any, once the link is free to write it.
    pub(crate) fn send_made(&self, make: impl FnOnce() -> Option<Frame>) -> std::io::Result<()> {
        write(&self.writer, make).map(|_| ())
    }

    /// Sends `call`, saying what the pane participants it names are called, and returns the
    /// reply with what the other machine says those it names are called. Fails once `patience`
    /// has passed with the call not written, or has passed again with no reply.
    pub(crate) fn tab_part(
        &self,
        request: proto::TabPartRequest,
        patience: Duration,
    ) -> Option<proto::TabPartReply> {
        match self.call(Called::TabPart(request), Callsigns::new(), patience) {
            Ok((Replied::TabPart(reply), _)) => Some(reply),
            _ => None,
        }
    }

    pub(crate) fn tell_tab(&self, tab: proto::TabPartMetadata) {
        self.queue(Frame::TabMetadata(tab), None);
    }

    pub(crate) fn tell_sender_closed(&self, closed: proto::PeerSenderClosed) {
        self.queue(Frame::SenderClosed(closed), None);
    }

    pub(crate) fn tab_metadata(&self, tab: &str) -> Option<proto::TabPartMetadata> {
        self.tabs.lock("linked tab metadata").get(tab).cloned()
    }

    pub(crate) fn all_tab_metadata(&self) -> Vec<proto::TabPartMetadata> {
        self.tabs.lock("linked tab metadata").values().cloned().collect()
    }

    /// How often the other daemon's tabs may have changed ([`Counted::changes`]).
    pub(crate) fn tab_changes(&self) -> u64 {
        self.tabs.changes()
    }

    fn receive_tab(&self, tab: proto::TabPartMetadata) {
        if crate::session::valid_name("tab", &tab.tab).is_err() {
            return;
        }
        let mut tabs = self.tabs.lock("linked tab metadata");
        if tab.closed {
            tabs.remove(&tab.tab);
        } else {
            tabs.insert(tab.tab.clone(), tab);
        }
    }

    fn call(
        &self,
        call: Called,
        called: Callsigns,
        patience: Duration,
    ) -> Result<(Replied, Callsigns), Failed> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.call_as(id, call, called, Some(patience), true, None)
    }

    /// Like [`Self::call`], with one total deadline across writing the call and reading its reply.
    fn call_within(&self, call: Called, total: Duration) -> Result<(Replied, Callsigns), Failed> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.call_as(id, call, Callsigns::new(), Some(total), false, None)
    }

    fn call_as(
        &self,
        id: u64,
        call: Called,
        called: Callsigns,
        patience: Option<Duration>,
        reset_on_write: bool,
        hung_up: Option<&dyn Fn() -> bool>,
    ) -> Result<(Replied, Callsigns), Failed> {
        let (told, progress) = mpsc::channel();
        poison::lock(&self.pending, "daemon.peer.pending").insert(id, told.clone());
        let call = Frame::Call(proto::PeerCall { id, called, call: Some(call) });
        let frame = self.queue(call, Some(told));
        let until = || patience.map(|patience| clock::machine_now() + patience);
        let mut late_at = until();
        let _away = settle::away();
        let why = loop {
            let left = late_at.map(|at| at.saturating_duration_since(clock::machine_now()));
            let wait = match (left, hung_up) {
                (Some(left), None) => left,
                (left, _) => left.unwrap_or(LOOK_UP).min(LOOK_UP),
            };
            match progress.recv_timeout(wait) {
                Ok(Progress::Written) => {
                    if reset_on_write {
                        late_at = until();
                    }
                }
                Ok(Progress::Replied(replied)) => {
                    let proto::PeerReply { reply, called, .. } = *replied;
                    return reply
                        .map(|reply| (reply, called))
                        .ok_or_else(|| Failed::Unanswered("the reply was empty".to_string()));
                }
                Ok(Progress::Failed(error)) => {
                    poison::lock(&self.pending, "daemon.peer.pending").remove(&id);
                    return Err(Failed::Unsent(format!("the call could not be sent: {error}")));
                }
                Err(RecvTimeoutError::Disconnected) => break "the link closed".to_string(),
                Err(RecvTimeoutError::Timeout) => {
                    if late_at.is_some_and(|at| clock::machine_now() >= at) {
                        break format!("no reply within {:?}", patience.unwrap_or_default());
                    }
                    if hung_up.is_some_and(|hung_up| hung_up()) {
                        break "its caller hung up".to_string();
                    }
                }
            }
        };
        poison::lock(&self.pending, "daemon.peer.pending").remove(&id);
        Err(match take(&frame) {
            Some(_) => Failed::Unsent(format!("{why}, and the call was never written")),
            None => Failed::Unanswered(why),
        })
    }

    /// Gives `frame` to the thread that writes calls.
    fn queue(&self, frame: Frame, caller: Option<Sender<Progress>>) -> Unwritten {
        let frame = Arc::new(Mutex::new(Some(frame)));
        let _ = self.calls.send(Outgoing { frame: Arc::clone(&frame), caller });
        frame
    }

    /// [`Self::call`], with its frame given to `send`, which must not wait on the other end. So a
    /// call to a machine that has stopped reading fails after `patience` too.
    pub(crate) fn call_through(
        &self,
        call: Called,
        patience: Duration,
        send: impl FnOnce(Frame),
    ) -> Option<Replied> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (caller, progress) = mpsc::channel();
        poison::lock(&self.pending, "daemon.peer.pending").insert(id, caller);
        send(Frame::Call(proto::PeerCall { id, called: Callsigns::new(), call: Some(call) }));
        let _away = settle::away();
        let heard = progress.recv_timeout(patience);
        poison::lock(&self.pending, "daemon.peer.pending").remove(&id);
        match heard {
            Ok(Progress::Replied(reply)) => reply.reply,
            _ => None,
        }
    }

    /// [`Self::call`] for a carried request: waits for as long as `patience` says, or with none
    /// until the reply, and ends early when `hung_up` says the caller has gone, telling the
    /// other end to stop.
    fn call_until(
        &self,
        call: Called,
        patience: Option<Duration>,
        hung_up: &dyn Fn() -> bool,
    ) -> Result<Replied, Failed> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let answered = self.call_as(id, call, Callsigns::new(), patience, true, Some(hung_up));
        if let Err(Failed::Unanswered(_)) = &answered {
            self.queue(Frame::Cancel(proto::Cancel { id }), None);
        }
        answered.map(|(replied, _)| replied)
    }

    fn close(&self) {
        let _ = self.shutter.shutdown(std::net::Shutdown::Both);
    }
}

/// Why a call has no reply.
#[derive(Debug)]
enum Failed {
    /// It never reached the other machine, which did nothing.
    Unsent(String),
    /// It was sent, so the other machine may have acted on it and only the reply is lost.
    Unanswered(String),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Unsent(why) | Failed::Unanswered(why) => formatter.write_str(why),
        }
    }
}

/// Every link this daemon holds, by the machine at the other end.
#[derive(Debug)]
pub(crate) struct Peers {
    links: Mutex<Vec<Arc<Link>>>,
    /// Where the name this daemon calls itself to another machine is kept.
    directory: PathBuf,
    /// That name, once a link has needed it: choosing it may ask macOS, which a daemon that
    /// never links should not wait on before it answers anything.
    us: OnceLock<String>,
}

impl Peers {
    /// No links yet, for a daemon whose messages are kept at `socket`.
    pub(crate) fn beside(socket: &Path) -> Peers {
        let directory = super::store::Files::beside(socket).directory().to_path_buf();
        Peers { links: Mutex::new(Vec::new()), directory, us: OnceLock::new() }
    }

    /// What this daemon calls itself to another machine.
    pub(crate) fn us(&self) -> &str {
        self.us.get_or_init(|| this_machine(&self.directory))
    }

    fn links(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Link>>> {
        poison::lock(&self.links, "daemon.peers")
    }

    /// A link to `machine`, when one is up. Two windows attached to one machine hold two; either
    /// will do.
    pub(crate) fn to(&self, machine: &str) -> Option<Arc<Link>> {
        self.links().iter().find(|link| link.peer.name == machine).cloned()
    }

    pub(crate) fn has(&self, link: &Link) -> bool {
        !link.is_closed() && self.links().iter().any(|current| std::ptr::eq(current.as_ref(), link))
    }

    /// The minor of the protocol `machine`'s daemon speaks, while a link to it is up.
    pub(crate) fn minor_of(&self, machine: &str) -> Option<u32> {
        let links = self.links();
        let mut up = links.iter().filter(|link| link.peer.name == machine && !link.is_closed());
        up.next().map(|link| link.speaks.minor)
    }

    /// One link up to each machine whose daemon speaks protocol 1.`minor` or later.
    pub(crate) fn speaking(&self, minor: u32) -> Vec<Arc<Link>> {
        let mut speaking: Vec<Arc<Link>> = Vec::new();
        for link in self.links().iter() {
            let spoken = link.speaks.minor >= minor && !link.is_closed();
            if spoken && !speaking.iter().any(|held| held.peer.name == link.peer.name) {
                speaking.push(Arc::clone(link));
            }
        }
        speaking
    }

    /// The machines a link is up to.
    pub(crate) fn machines(&self) -> Vec<String> {
        let machines: std::collections::BTreeSet<String> =
            self.links().iter().map(|link| link.peer.name.clone()).collect();
        machines.into_iter().collect()
    }

    /// The machines a link is up to whose daemon a window attends.
    pub(super) fn attended(&self) -> HashSet<String> {
        let links = self.links();
        let attended = links
            .iter()
            .filter(|link| !link.is_closed() && link.attended_there.load(Ordering::Acquire));
        attended.map(|link| link.peer.name.clone()).collect()
    }

    /// Ends every link, as a daemon handing its panes over must: the one taking over links
    /// afresh, reading what it is sent from the store this one leaves.
    pub(crate) fn close_all(&self) {
        for link in self.links().iter() {
            link.close();
        }
    }
}

/// What this daemon calls itself to another machine, which writes this machine's members into
/// its logs by it for good: chosen once, and kept in `directory` from then on.
fn this_machine(directory: &Path) -> String {
    kept_name(directory, crate::effects::machine_name)
}

fn kept_name(directory: &Path, choose: impl FnOnce() -> String) -> String {
    let file = directory.join("machine");
    if let Ok(kept) = std::fs::read_to_string(&file)
        && is_machine(kept.trim())
    {
        return kept.trim().to_string();
    }
    let name = machine_name(&choose());
    let kept = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .and_then(|()| std::fs::write(&file, format!("{name}\n")));
    if let Err(error) = kept {
        log::warn(
            "msg.peer.name_not_kept",
            fields! {
                "name" => name,
                "file" => file.display().to_string(),
                "error" => error,
                "impact" => "this machine is named afresh at the next start, and another machine \
                             that knew it by an older name no longer wakes its members",
                "check" => "whether the daemon can write its message store's directory",
            },
        );
    }
    name
}

/// `host` up to its first dot, with anything a machine's name cannot hold replaced.
fn machine_name(host: &str) -> String {
    let short = host.split('.').next().unwrap_or_default();
    let name: String = short
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if is_machine(&name) { name } else { "machine".to_string() }
}

// ---------------------------------------------------------------------------------------------
// Holding a link, for the app

/// Links to the daemon the app says is at `socket`, which this machine calls `name`, for as
/// long as the app's request lasts.
pub(crate) fn hold(
    shared: &Arc<Shared>,
    name: &str,
    socket: &str,
    hung_up: &dyn Fn() -> bool,
) -> Reply {
    if !is_machine(name) {
        return super::refused_as(
            "",
            "bad_name",
            &format!("{name:?} cannot name a machine: use letters, digits, '.', '_' and '-'"),
        );
    }
    hold_loop(shared, name, socket, hung_up, None, &|_| {});
    Reply::done()
}

pub(crate) fn hold_configured(
    shared: &Arc<Shared>,
    name: &str,
    socket: &str,
    stopped: &dyn Fn() -> bool,
    configured_stop: &Arc<AtomicBool>,
    status: &dyn Fn(Result<(), &str>),
) {
    hold_loop(shared, name, socket, stopped, Some(configured_stop), status);
}

fn hold_loop(
    shared: &Arc<Shared>,
    name: &str,
    socket: &str,
    hung_up: &dyn Fn() -> bool,
    configured_stop: Option<&Arc<AtomicBool>>,
    status: &dyn Fn(Result<(), &str>),
) {
    log::info("msg.peer.holding", fields! { "machine" => name, "socket" => socket });
    let mut wait = Duration::from_millis(250);
    let mut said = false;
    while !hung_up() {
        if shared.messages().handing_over {
            std::thread::sleep(LOOK_UP);
            continue;
        }
        let claim = shared.machine_links.human_claim(shared);
        let attended = shared.lock().attended();
        let introduce = proto::Introduce {
            name: shared.peers.us().to_string(),
            you: name.to_string(),
            human_here: Some(configured_stop.is_none() || claim.is_some()),
            home_claim_id: (claim.is_some() && configured_stop.is_some())
                .then(|| shared.api.source().daemon),
            home_attended: attended,
            overlay_features: zeno_core::overlay::RUNTIME.to_wire(),
        };
        match dial(socket, introduce) {
            Ok(dialed) => {
                said = false;
                let since = clock::machine_now();
                let Some(link) = serve_in_background(shared, dialed, configured_stop.cloned())
                else {
                    break;
                };
                status(Ok(()));
                while !link.closed.load(Ordering::Acquire) && !hung_up() {
                    std::thread::sleep(LOOK_UP);
                }
                link.close();
                // A link that ends as soon as it is up would otherwise be redialed at once, and
                // again, for as long as whatever ends it lasts.
                wait = if since.elapsed() > REDIAL_AT_MOST {
                    Duration::from_millis(250)
                } else {
                    (wait * 2).min(REDIAL_AT_MOST)
                };
                pause(wait, hung_up);
            }
            Err(error) => {
                status(Err(&error));
                if said {
                    log::debug(
                        "msg.peer.unreachable",
                        fields! { "machine" => name, "error" => error },
                    );
                } else {
                    said = true;
                    log::warn(
                        "msg.peer.unreachable",
                        fields! {
                            "machine" => name,
                            "socket" => socket,
                            "error" => error,
                            "impact" => "groups kept on that machine refuse changes from this \
                                         one, and this machine's groups cannot reach members \
                                         there, until the link is up; this is tried again",
                            "check" => "whether SSH reaches the machine and whether its daemon is \
                                        running and speaks this protocol",
                        },
                    );
                }
                pause(wait, hung_up);
                wait = (wait * 2).min(REDIAL_AT_MOST);
            }
        }
    }
    log::info("msg.peer.released", fields! { "machine" => name });
}

/// Sleeps for `wait`, or until the app hangs up.
fn pause(wait: Duration, hung_up: &dyn Fn() -> bool) {
    let mut slept = Duration::ZERO;
    while slept < wait && !hung_up() {
        std::thread::sleep(LOOK_UP.min(wait));
        slept += LOOK_UP.min(wait);
    }
}

#[derive(Clone, Copy)]
enum Home {
    Unchanged,
    Here,
    There,
}

struct Dialed {
    stream: UnixStream,
    peer: Peer,
    speaks: proto::Version,
    home: Home,
    attended: Attended,
}

/// Dials the daemon at `socket` and introduces this one to it.
fn dial(socket: &str, introduce: proto::Introduce) -> Result<Dialed, String> {
    let client = format!("zeno-daemon {} peer", env!("CARGO_PKG_VERSION"));
    let (mut stream, welcome) =
        zeno_daemon_client::dial(Path::new(socket), ConnectionKind::Peer, &client)
            .map_err(|error| error.to_string())?;
    let peer = Peer { name: introduce.you.clone(), calls_us: introduce.name.clone() };
    let claimed = introduce.home_claim_id.is_some();
    let here = introduce.home_attended;
    connection::send(&mut stream, &PeerFrame { frame: Some(Frame::Introduce(introduce)) })
        .map_err(|error| format!("the introduction could not be sent: {error}"))?;
    let theirs = introduction(&mut stream)?;
    let welcome_features = zeno_core::overlay::Features::from_wire(&welcome.overlay_features);
    let overlays = overlay_features(&theirs).negotiate(welcome_features);
    log::debug(
        "msg.peer.introduced",
        fields! { "machine" => peer.name, "calls_itself" => theirs.name, "overlay_features" => overlays.names() },
    );
    let home = if theirs.human_here == Some(true) {
        Home::There
    } else if claimed && theirs.home_claim_id.is_some() {
        Home::Here
    } else {
        Home::Unchanged
    };
    let speaks = welcome.protocol.unwrap_or_default();
    let attended = Attended { here, there: theirs.home_attended };
    Ok(Dialed { stream, peer, speaks, home, attended })
}

fn overlay_features(introduced: &proto::Introduce) -> zeno_core::overlay::Features {
    zeno_core::overlay::RUNTIME
        .negotiate(zeno_core::overlay::Features::from_wire(&introduced.overlay_features))
}

fn introduction(stream: &mut UnixStream) -> Result<proto::Introduce, String> {
    let _ = stream.set_read_timeout(Some(INTRODUCING));
    let frame = connection::receive::<PeerFrame>(stream)?;
    let _ = stream.set_read_timeout(None);
    match frame.and_then(|frame| frame.frame) {
        Some(Frame::Introduce(introduce)) => Ok(introduce),
        other => Err(format!("the other daemon did not introduce itself: {other:?}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Serving a link

/// Serves a peer connection this daemon was dialed on, by a daemon speaking `speaks`, until it
/// ends.
pub(crate) fn serve(mut stream: UnixStream, shared: &Arc<Shared>, speaks: proto::Version) {
    let theirs = match introduction(&mut stream) {
        Ok(theirs) if is_machine(&theirs.name) && is_machine(&theirs.you) => theirs,
        Ok(theirs) => {
            log::warn(
                "msg.peer.refused",
                fields! {
                    "calls_itself" => theirs.name,
                    "calls_us" => theirs.you,
                    "impact" => "no group spans this machine and that one",
                    "check" => "the names of both machines: a window's [[daemon]] id names the \
                                far one, and a host name the near one; both need letters, digits, \
                                '.', '_' or '-'",
                },
            );
            return;
        }
        Err(error) => {
            log::warn("msg.peer.refused", fields! { "error" => error, "impact" => "no link" });
            return;
        }
    };
    log::debug(
        "msg.peer.introduced",
        fields! { "machine" => theirs.name, "overlay_features" => overlay_features(&theirs).names() },
    );
    let human_there = theirs.human_here.unwrap_or(true);
    let claim = shared.machine_links.human_claim(shared);
    let attended = shared.lock().attended();
    let claim_id = (human_there
        && theirs.home_claim_id.is_some()
        && claim.as_ref().is_some_and(|claim| claim.coordinator))
    .then(|| shared.api.source().daemon);
    let won_tie = claim_id.as_ref().zip(theirs.home_claim_id.as_ref()).is_some_and(|(us, them)| {
        (attended, std::cmp::Reverse(us)) > (theirs.home_attended, std::cmp::Reverse(them))
    });
    let home = if won_tie {
        Home::Here
    } else if human_there {
        Home::There
    } else {
        Home::Unchanged
    };
    let us = proto::Introduce {
        name: shared.peers.us().to_string(),
        you: theirs.name.clone(),
        human_here: Some(won_tie || (!human_there && claim.is_some())),
        home_claim_id: claim_id,
        home_attended: attended,
        overlay_features: zeno_core::overlay::RUNTIME.to_wire(),
    };
    if connection::send(&mut stream, &PeerFrame { frame: Some(Frame::Introduce(us)) }).is_err() {
        return;
    }
    crate::test_hold::wait(crate::test_hold::PEER_REGISTRATION);
    let peer = Peer { name: theirs.name, calls_us: theirs.you };
    let attended = Attended { here: attended, there: theirs.home_attended };
    let Ok(link) = Link::new(peer, speaks, &stream, attended, None) else { return };
    up(shared, &link, false, home);
    let why = read(shared, &link, stream);
    ended(shared, &link, &why);
}

/// Serves a link this daemon dialed on a thread of its own, returning it.
fn serve_in_background(
    shared: &Arc<Shared>,
    dialed: Dialed,
    configured_stop: Option<Arc<AtomicBool>>,
) -> Option<Arc<Link>> {
    let Dialed { stream, peer, speaks, home, attended } = dialed;
    let link = Link::new(peer, speaks, &stream, attended, configured_stop).ok()?;
    let (reading, serving) = (Arc::clone(&link), Arc::clone(shared));
    let started = std::thread::Builder::new().name("peer".to_string()).spawn(move || {
        let why = read(&serving, &reading, stream);
        ended(&serving, &reading, &why);
    });
    if let Err(error) = started {
        log::error(
            "msg.peer.no_thread",
            fields! {
                "error" => error,
                "impact" => "no link to that machine; groups kept there refuse changes from here",
                "check" => "whether the daemon is out of threads",
            },
        );
        return None;
    }
    up(shared, &link, true, home);
    Some(link)
}

fn up(shared: &Arc<Shared>, link: &Arc<Link>, dialed: bool, home: Home) {
    shared.peers.links().push(Arc::clone(link));
    shared.messages().service.linked(&link.peer);
    shared.plugins.verbs().linked(&link.peer.name);
    match home {
        Home::Unchanged => {}
        Home::Here => super::declare_human_home(shared, None),
        Home::There => super::declare_human_home(shared, Some(&link.peer)),
    }
    if link.speaks.minor >= proto::version::OLDEST_LINKED
        && super::human_home_elsewhere(shared).as_deref() == Some(&link.peer.name)
    {
        shared.lock().follow_tabs(link);
    }
    log::info(
        "msg.peer.linked",
        fields! {
            "machine" => link.peer.name,
            "calls_us" => link.peer.calls_us,
            "dialed" => dialed,
        },
    );
    // A notice held for the person until their machine was linked can go now.
    shared.doorbell.nudge();
    over_link::follow(shared, link);
    let (link, shared) = (Arc::clone(link), Arc::clone(shared));
    let _ = std::thread::Builder::new().name("peer-refetch".to_string()).spawn(move || {
        catch_up(&shared, &link);
        let kept = shared.messages().service.kept_for_members_at(&link.peer.name);
        tell(&shared, &kept);
        super::banner_answers::ask(&shared, &link.peer.name);
        let told = shared.messages().take_told();
        super::tell_human(&shared, told);
    });
}

/// Tells each linked machine whether a window attends this one, where that is not what it was last
/// told. Called on the doorbell's thread alone, so that two changes are told in order.
pub(super) fn tell_attended(shared: &Shared) {
    let attended = shared.lock().attended();
    for link in shared.peers.links().iter().filter(|link| link.speaks.minor >= HOME_ATTENDED) {
        if link.told_attended.swap(attended, Ordering::AcqRel) != attended {
            let told = proto::HomeAttended { home_attended: attended };
            link.queue(Frame::HomeAttended(told), None);
        }
    }
}

fn ended(shared: &Shared, link: &Arc<Link>, why: &str) {
    link.closed.store(true, Ordering::Release);
    // A write blocked on the other daemon would otherwise hold its thread, and the writer's
    // lock, for as long as the socket stayed open.
    link.close();
    shared.plugins.verbs().unlinked(link);
    poison::lock(&link.pending, "daemon.peer.pending").clear();
    link.channels.close_all();
    let still = {
        let mut links = shared.peers.links();
        links.retain(|held| !Arc::ptr_eq(held, link));
        links.iter().any(|held| held.peer.name == link.peer.name)
    };
    if !still {
        shared.work.unlinked(&link.peer.name);
        let told = {
            let mut messages = shared.messages();
            messages.service.unlinked(&link.peer.name);
            super::holding::unlinked(&mut messages, &link.peer.name);
            messages.take_told()
        };
        super::tell_human(shared, told);
    }
    // What members here hold goes again over another link to the machine, if one is up.
    shared.doorbell.nudge();
    log::info("msg.peer.unlinked", fields! { "machine" => link.peer.name, "why" => why });
}

/// Reads frames until the link ends, handing replies to their callers and answering calls.
fn read(shared: &Arc<Shared>, link: &Arc<Link>, mut stream: UnixStream) -> String {
    loop {
        let frame = match connection::receive::<PeerFrame>(&mut stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => return "the other daemon hung up".to_string(),
            Err(error) => return error,
        };
        match frame.frame {
            Some(Frame::Reply(reply)) => {
                let waiting = poison::lock(&link.pending, "daemon.peer.pending").remove(&reply.id);
                if let Some(waiting) = waiting {
                    let _ = waiting.send(Progress::Replied(Box::new(reply)));
                }
            }
            Some(Frame::Call(call)) => {
                let id = call.id;
                let (shared, link) = (Arc::clone(shared), Arc::clone(link));
                let _ =
                    std::thread::Builder::new().name("peer-call".to_string()).spawn(move || {
                        let (reply, called) = answer(&shared, &link, call);
                        let reply = proto::PeerReply { id, called, reply: Some(reply) };
                        let _ = link.send(Frame::Reply(reply));
                    });
            }
            Some(Frame::Cancel(cancel)) => {
                poison::lock(&link.cancelled, "daemon.peer.cancelled").insert(cancel.id);
            }
            Some(Frame::Api(frame)) => over_link::received(shared, link, frame),
            Some(Frame::TabMetadata(tab)) => link.receive_tab(tab),
            Some(Frame::SenderClosed(closed)) => sender_closed(shared, link, &closed),
            Some(frame @ (Frame::MemberHolding(_) | Frame::MemberHoldingsEnd(_))) => {
                super::holding::received(shared, link, frame);
            }
            Some(Frame::BannerAnswered(answer)) => {
                super::banner_answers::received(shared, link, answer);
            }
            Some(Frame::HomeAttended(proto::HomeAttended { home_attended })) => {
                if link.attended_there.swap(home_attended, Ordering::AcqRel) != home_attended {
                    log::info(
                        "msg.peer.home_attended",
                        fields! { "machine" => link.peer.name, "attended" => home_attended },
                    );
                }
            }
            Some(
                frame @ (Frame::VerbTry(_)
                | Frame::VerbCancel(_)
                | Frame::LatestCall(_)
                | Frame::VerbAdmitted(_)
                | Frame::VerbEnded(_)),
            ) => {
                crate::verbs::received(shared, link, frame);
            }
            Some(Frame::Introduce(_)) | None => {}
        }
    }
}

fn sender_closed(shared: &Shared, link: &Link, closed: &proto::PeerSenderClosed) {
    if zeno_msg::split_machine(&closed.pane).is_some()
        || crate::session::valid_name("pane", &closed.pane).is_err()
    {
        return;
    }
    let pane = link.peer.inward(&closed.pane);
    let participants = closed
        .participants
        .iter()
        .filter(|name| {
            zeno_msg::split_machine(name).is_none()
                && !zeno_msg::is_human(name)
                && !zeno_msg::is_zeno(name)
                && zeno_msg::check_participant(name).is_ok()
        })
        .map(|name| link.peer.inward(name))
        .collect::<Vec<_>>();
    let mut session = shared.lock();
    if shared.peers.has(link) {
        session.linked_sender_closed(&pane, &participants);
    }
}

/// Asks the machine at the other end for a page of the answers it holds to banners raised from
/// here. None when no page came back.
pub(super) fn banner_answers(
    link: &Link,
    ask: proto::BannerAnswersAsk,
) -> Option<proto::BannerAnswersPage> {
    match link.call(Called::BannerAnswers(ask), Callsigns::new(), POSTING) {
        Ok((Replied::BannerAnswers(page), _)) => Some(page),
        Ok(_) | Err(_) => None,
    }
}

/// Retries the joins and leaves owed to this peer. A failed connection leaves the rest for
/// the next link instead of waiting for each one to time out.
fn refold(shared: &Shared, link: &Link) {
    let owed = shared.messages().service.folds_owed_to(&link.peer.name);
    for away in &owed {
        if link.is_closed() {
            break;
        }
        let (settle, holding) = settle_with(shared, link, away, None, false);
        super::fold_answered(shared, away, settle, holding);
    }
}

fn catch_up(shared: &Shared, link: &Link) {
    let owed = shared.messages().service.folds_owed_to(&link.peer.name);
    let joining: HashSet<_> = owed
        .iter()
        .filter(|away| matches!(away.call, Call::Join { .. }))
        .map(|away| away.call.group())
        .collect();
    // A fold's join reply catches up its own group after the home accepts the name. Fetch
    // other groups first, and check the folded groups at the end in case a reply was lost.
    refetch(shared, link, |group| !joining.contains(group));
    refold(shared, link);
    if !joining.is_empty() {
        refetch(shared, link, |group| joining.contains(group));
    }
}

fn refetch(shared: &Shared, link: &Link, include: impl Fn(&str) -> bool) {
    let replicas = shared.messages().service.replicas_of(&link.peer.name);
    for (group, head) in replicas {
        if link.is_closed() {
            break;
        }
        if include(&group) {
            let _ = fetch(shared, link, &group, head);
        }
    }
}

/// Takes what `group`'s home holds after `head` into the replica, and wakes whoever it is for,
/// saying whom it reached.
fn fetch(
    shared: &Shared,
    link: &Link,
    group: &str,
    mut head: u64,
) -> (Vec<(String, Reach)>, super::Rang) {
    let mut reached = Vec::new();
    let mut rang = super::Rang::default();
    let mut gaps = 0;
    loop {
        let call = Call::Since { group: group.to_string(), after: head };
        let away = Away { machine: link.peer.name.clone(), call };
        let (settle, holding) = settle_with(shared, link, &away, None, true);
        rang.add(super::ring(shared, holding));
        reached.extend(settle.applied.reached);
        match (settle.result, settle.applied.more) {
            (Ok(Settled::Gap(from)), _) if gaps < 3 => {
                gaps += 1;
                head = from;
            }
            (Ok(Settled::Caught), Some(next)) if next > head => head = next,
            _ => break,
        }
    }
    (reached, rang)
}

// ---------------------------------------------------------------------------------------------
// Calling across

/// Sends a call to the machine it is for, and settles the reply here. A machine with no link
/// now, or that does not reply in time, refuses it as unreachable, naming it.
pub(crate) fn call_away(shared: &Shared, away: &Away) -> (Settle, Holding) {
    call_away_for(shared, away, None)
}

/// Uses the same link whose protocol the caller checked.
pub(super) fn call_away_on(shared: &Shared, link: &Link, away: &Away) -> (Settle, Holding) {
    settle_with(shared, link, away, None, true)
}

/// [`call_away`] for `caller`'s own join, which renames it here once the other machine takes it.
pub(crate) fn call_away_as(shared: &Shared, away: &Away, caller: &Caller) -> (Settle, Holding) {
    call_away_for(shared, away, Some(caller))
}

fn call_away_for(shared: &Shared, away: &Away, caller: Option<&Caller>) -> (Settle, Holding) {
    let Some(link) = shared.peers.to(&away.machine) else {
        return (unreachable(away), Holding::default());
    };
    settle_with(shared, &link, away, caller, true)
}

/// The group and number of a post at the home it was sent to, which is asked and makes none. None
/// when the home does not have it, or does not say within `patience`. `send` must not wait on the
/// other end.
pub(crate) fn post_at_home(
    shared: &Shared,
    away: &Away,
    patience: Duration,
    send: impl FnOnce(&Arc<Link>, Frame),
) -> Option<(String, u64)> {
    let link = shared.peers.to(&away.machine)?;
    let call = wire::call_to(&away.call.lookup()?);
    let replied = link.call_through(call, patience, |frame| send(&link, frame))?;
    match named(wire::reply_from(replied)?, &away.machine)? {
        zeno_msg::Reply::Repeated { group, seq } => Some((link.peer.inward(&group), seq)),
        _ => None,
    }
}

fn settle_with(
    shared: &Shared,
    link: &Link,
    away: &Away,
    joining: Option<&Caller>,
    fetch_if_unanswered: bool,
) -> (Settle, Holding) {
    let posts = matches!(away.call, Call::Post { .. } | Call::Zeno { .. });
    let patience = if posts { POSTING } else { CALLING };
    let changes = posts || matches!(away.call, Call::Join { .. } | Call::Leave { .. });
    let called = callsigns(shared, away.call.names());
    let mut elsewhere = Vec::new();
    let replied = match link.call(wire::call_to(&away.call), called, patience) {
        Ok((replied, said)) => {
            if let Replied::Posted(posted) = &replied {
                elsewhere = posted
                    .reached
                    .iter()
                    .map(|reached| msg_answer::Reached {
                        name: link.peer.inward(&reached.name),
                        ..reached.clone()
                    })
                    .collect();
            }
            wire::reply_from(replied)
                .and_then(|reply| named(reply, &away.machine))
                .map(|reply| (reply, said))
        }
        Err(Failed::Unanswered(error)) if changes => {
            log::warn(
                "msg.peer.call_failed",
                fields! {
                    "machine" => away.machine,
                    "group" => away.call.group(),
                    "error" => error,
                    "impact" => "the request was refused as unanswered: that machine may have \
                                 made the change, and this one's copy of the group may lack it \
                                 until it is fetched",
                    "check" => "whether the link to that machine dropped (msg.peer.unlinked \
                                follows) or its daemon is stalled",
                },
            );
            if let Some(caller) = joining {
                rename_unanswered(shared, away, caller);
            }
            return (unanswered(shared, link, away, fetch_if_unanswered), Holding::default());
        }
        Err(error) => {
            log::warn(
                "msg.peer.call_failed",
                fields! {
                    "machine" => away.machine,
                    "group" => away.call.group(),
                    "error" => error,
                    "impact" => "the request was refused as unreachable, and changed nothing there",
                    "check" => "whether the link to that machine dropped (msg.peer.unlinked \
                                follows) or its daemon is stalled",
                },
            );
            None
        }
    };
    let Some((reply, said)) = replied else { return (unreachable(away), Holding::default()) };
    let panes = Panes::of(shared);
    let (settle, holding) = {
        let mut messages = shared.messages();
        // Stopped for a handoff since the call went out: the new daemon read the store without
        // this reply, and nothing settled now could be kept. Its outcome is as unknown here as
        // a reply that never came, and the new daemon fetches the group when it links.
        if messages.handing_over {
            drop(messages);
            log::info(
                "msg.peer.reply_after_handover",
                fields! {
                    "machine" => away.machine,
                    "group" => away.call.group(),
                    "impact" => "refused as unanswered: that machine may have made the change, \
                                 and the daemon taking over learns it when it fetches the group",
                },
            );
            let group = format!("{}@{}", away.call.group(), away.machine);
            let machine = away.machine.clone();
            let result = Err(Refusal::Unanswered { group, machine });
            return (Settle { result, applied: zeno_msg::Applied::default() }, Holding::default());
        }
        messages.service.heard_callsigns(&link.peer, said);
        let settle = match joining {
            Some(joining) => {
                messages.service.settle_as(&link.peer, &away.call, reply, joining, &panes, now_ms())
            }
            None => messages.service.settle(&link.peer, &away.call, reply, &panes, now_ms()),
        };
        messages.let_go(&settle.applied.ended);
        let mut holding = messages.hold(&settle.applied.wakes, &settle.applied.answered, &panes);
        holding.elsewhere = elsewhere;
        (settle, holding)
    };
    // A reply catches the replica up a page at most; the rest is fetched as a refetch is.
    // `fetch` asks `Since` itself and pages on, so only other calls start it here.
    if let Some(next) = settle.applied.more
        && !matches!(away.call, Call::Since { .. })
    {
        let _ = fetch(shared, link, away.call.group(), next);
    }
    (settle, holding)
}

/// Renames the caller of a join that went unanswered, when the join takes the place of its pane,
/// before the refetch that follows (`Messaging::unanswered_join`).
fn rename_unanswered(shared: &Shared, away: &Away, caller: &Caller) {
    let panes = Panes::of(shared);
    let renamed = shared.messages().service.unanswered_join(&away.call, caller, &panes);
    if let Err(refusal) = renamed {
        log::warn(
            "msg.join.unanswered_unrenamed",
            fields! {
                "machine" => away.machine,
                "group" => away.call.group(),
                "why" => super::words(&refusal),
                "impact" => "if that machine took the join, its group lists the new name, and \
                             this machine's copy lets go of the pane's place there until the \
                             agent joins again",
                "check" => "the reason: a live session holding the name, or a message store \
                            that cannot be written",
            },
        );
    }
}

/// The reply, unless it names what no participant or group here could be called, which is
/// refused whole rather than turned into this machine's names.
fn named(reply: zeno_msg::Reply, machine: &str) -> Option<zeno_msg::Reply> {
    match reply.check() {
        Ok(()) => Some(reply),
        Err(refusal) => {
            misnamed(machine, &refusal);
            None
        }
    }
}

fn misnamed(machine: &str, refusal: &Refusal) {
    log::warn(
        "msg.peer.misnamed",
        fields! {
            "machine" => machine,
            "refusal" => format!("{refusal:?}"),
            "impact" => "what that machine sent was refused whole and changed nothing here",
            "check" => "whether that machine's daemon is Zeno's own and as new as this one; \
                        an honest one never sends such a name",
        },
    );
}

/// A change sent to `away`'s machine that was never answered: the replica may lack it, so it
/// says so until it is fetched. Ordinary calls try at once in case only the reply was lost.
fn unanswered(shared: &Shared, link: &Link, away: &Away, fetch_now: bool) -> Settle {
    let group = format!("{}@{}", away.call.group(), away.machine);
    shared.messages().service.unanswered(&group);
    if fetch_now && !link.is_closed() {
        let head = shared.messages().service.replicas_of(&away.machine);
        let head = head.iter().find(|(base, _)| base == away.call.group()).map_or(0, |(_, at)| *at);
        fetch(shared, link, away.call.group(), head);
    }
    let machine = away.machine.clone();
    Settle {
        result: Err(Refusal::Unanswered { group, machine }),
        applied: zeno_msg::Applied::default(),
    }
}

fn unreachable(away: &Away) -> Settle {
    let group = format!("{}@{}", away.call.group(), away.machine);
    let machine = away.machine.clone();
    Settle {
        result: Err(Refusal::Unreachable { group, machine }),
        applied: zeno_msg::Applied::default(),
    }
}

/// Sends a group's new entries on to each machine named, and returns whom each reached there,
/// in this machine's names. A machine that cannot be told has its targets unreachable; it
/// catches up when its link returns.
/// Sends each machine the entries it is to be told, and returns how its members were reached, as
/// that machine answered and in this machine's names. An older machine answers with the reach
/// alone, and its members read as doing nothing known.
pub(crate) fn tell(shared: &Shared, tells: &[Tell]) -> Vec<msg_answer::Reached> {
    let mut reached = Vec::new();
    for tell in tells {
        let unreached = |outcome_known| {
            tell.targets.iter().map(move |name| msg_answer::Reached {
                name: name.clone(),
                reach: msg_answer::Reach::Unreachable.into(),
                outcome_known,
                ..msg_answer::Reached::default()
            })
        };
        let Some(link) = shared.peers.to(&tell.machine) else {
            reached.extend(unreached(true));
            continue;
        };
        let Ok(mut caught) = shared.messages().service.since(&tell.group, tell.after) else {
            continue;
        };
        let initial = if link.speaks.minor < proto::version::GROUP_INITIAL_POLICY {
            caught.take_initial_page()
        } else {
            None
        };
        for page in initial.into_iter().chain(std::iter::once(caught)) {
            let called = callsigns(shared, page.names());
            match link.call(Called::Replicate(wire::caught_to(&page)), called, CALLING) {
                Ok((Replied::Applied(applied), said)) => {
                    shared.messages().service.heard_callsigns(&link.peer, said);
                    reached.extend(applied.reached.into_iter().map(|reached| {
                        msg_answer::Reached { name: link.peer.inward(&reached.name), ..reached }
                    }));
                }
                Ok((other, _)) => {
                    log::warn(
                        "msg.peer.call_failed",
                        fields! {
                            "machine" => tell.machine,
                            "group" => tell.group,
                            "error" => format!("a replicate was answered with {other:?}"),
                            "impact" => "that machine's members of the group were not told of the entry \
                                         until its link comes up again",
                            "check" => "whether both daemons are the same build; this is a bug if so",
                        },
                    );
                    break;
                }
                Err(error) => {
                    log::warn(
                        "msg.peer.call_failed",
                        fields! {
                            "machine" => tell.machine,
                            "group" => tell.group,
                            "error" => error,
                            "impact" => "that machine's members of the group see the entry when \
                                         its link comes up again, and are not woken for it until \
                                         then",
                            "check" => "whether the link to that machine dropped",
                        },
                    );
                    reached.extend(unreached(matches!(error, Failed::Unsent(_))));
                    break;
                }
            }
        }
    }
    reached
}

// ---------------------------------------------------------------------------------------------
// Answering a call

fn canvas_posted(shared: &Arc<Shared>, link: &Arc<Link>, asked: &proto::PeerCanvasPost) -> Replied {
    match super::canvas_posts::receive(shared, &link.peer, asked) {
        Ok(posted) => Replied::CanvasPosted(posted),
        Err(reason) => Replied::Refused(proto::peer_reply::Refused {
            words: reason.reason,
            ..Default::default()
        }),
    }
}

/// The reply to a call, with what this machine's pane participants it names are called.
fn answer(shared: &Arc<Shared>, link: &Arc<Link>, call: proto::PeerCall) -> (Replied, Callsigns) {
    use crate::verbs::{canvas, forward, group_log, pane_text, pane_type, workspace};
    let refused =
        |refusal: &Refusal| (Replied::Refused(wire::refusal_to(refusal)), Callsigns::new());
    let bare = |replied: Replied| (replied, Callsigns::new());
    let proto::PeerCall { id, called: said, call } = call;
    let Some(call) = call else {
        return refused(&Refusal::Store { error: "an empty call".to_string() });
    };
    match call {
        Called::Replicate(caught) => return replicated(shared, link, caught, said),
        Called::Forget(forget) => return bare(forgotten(shared, link, &forget.group)),
        Called::Carried(request) => return (carried(shared, link, id, request), Callsigns::new()),
        Called::CanvasPost(asked) => return bare(canvas_posted(shared, link, &asked)),
        Called::VerbRecord(asked) => {
            return (crate::verbs::record_for(shared, link, asked), Callsigns::new());
        }
        Called::CheckGuards(asked) => {
            return (crate::verbs::guards_for(shared, link, asked), Callsigns::new());
        }
        Called::TabPart(asked) => {
            let part = workspace::part_for(shared, link, asked);
            return (Replied::TabPart(part), Callsigns::new());
        }
        Called::EmitCanvas(asked) => return (canvas::emit_for(shared, asked), Callsigns::new()),
        Called::NavigateCanvas(ask) => return (canvas::step_for(shared, ask), Callsigns::new()),
        Called::ReadCanvas(asked) => return (canvas::read_for(shared, &asked), Callsigns::new()),
        Called::ReadPane(asked) => return (pane_text::read_for(shared, asked), Callsigns::new()),
        Called::History(asked) => return (group_log::read_for(shared, asked), Callsigns::new()),
        Called::PanePorts(asked) => return (forward::ports_for(shared, &asked), Callsigns::new()),
        Called::ReadType(asked) => return bare(pane_type::read_for(shared, &asked)),
        Called::OpenWork(_) => return bare(work_opened(shared, link)),
        Called::BannerAnswers(ask) => {
            return (super::banner_answers::page_for(shared, link, &ask), Callsigns::new());
        }
        _ => {}
    }
    let Some(call) = wire::call_from(call) else {
        return refused(&Refusal::Store { error: "a call this daemon cannot answer".to_string() });
    };
    let panes = Panes::of(shared);
    let (answered, holding) = {
        let mut messages = shared.messages();
        // A program's or a plugin's repeat is answered from the post it names even while this
        // daemon hands over: refused as unreachable, a post that happened would read as never
        // sent.
        if messages.handing_over
            && let Some(repeated) = messages.service.repeated_call(&link.peer, &call, now_ms())
        {
            let called = messages.service.callsigns_of(repeated.names(), &panes);
            return (wire::reply_to(repeated), called.into_iter().collect());
        }
        if messages.handing_over {
            let group = format!("{}@{}", call.group(), link.peer.calls_us);
            let machine = link.peer.calls_us.clone();
            return refused(&Refusal::Unreachable { group, machine });
        }
        messages.service.heard_callsigns(&link.peer, said);
        let mut answered = messages.service.answer(&link.peer, call.clone(), &panes, now_ms());
        if link.speaks.minor < proto::version::GROUP_INITIAL_POLICY {
            answered.reply.for_older_peer();
        }
        if let (Call::Who { group, replica }, zeno_msg::Reply::Members(members)) =
            (&call, &mut answered.reply)
        {
            let key = messages.service.asked_of(&link.peer, group, *replica);
            messages.unread(members, Some(&key), &panes);
        }
        let holding = messages.hold(&answered.wakes, &answered.answered, &panes);
        (answered, holding)
    };
    let mut rang = super::ring(shared, holding);
    if let Some(error) = &answered.unsaved {
        super::kept_nothing(&Refusal::Store { error: error.clone() });
    }
    let mut reply = answered.reply;
    let elsewhere = tell(shared, &answered.tell);
    let mut told = None;
    if let zeno_msg::Reply::Posted { seq, reached, .. } = &mut reply {
        reached.extend(
            elsewhere.iter().map(|reached| (reached.name.clone(), wire::reach_from(reached))),
        );
        rang.elsewhere = elsewhere;
        let activities = super::activities_of(shared, reached, &panes);
        told = Some(super::reached_as_told(reached, &rang, &activities));
        if let Call::Post { group, body, .. } = &call {
            log::info(
                "msg.forwarded",
                fields! {
                    "machine" => link.peer.name,
                    "group" => group,
                    "seq" => *seq,
                    "bytes" => body.len(),
                },
            );
        }
    }
    let called = shared.messages().service.callsigns_of(reply.names(), &panes);
    let mut replied = wire::reply_to(reply);
    if let (Replied::Posted(posted), Some(told)) = (&mut replied, told) {
        posted.reached = told;
    }
    (replied, called.into_iter().collect())
}

/// A request the person made on the other machine, done here as the human. It ends when the
/// link does, or when the other end cancels it because its caller hung up.
fn carried(shared: &Arc<Shared>, link: &Arc<Link>, id: u64, request: proto::MsgRequest) -> Replied {
    let Some(asked) = request.request else {
        let refusal = Refusal::Store { error: "an empty carried request".to_string() };
        return Replied::Refused(wire::refusal_to(&refusal));
    };
    let hung_up = || {
        link.closed.load(Ordering::Acquire)
            || poison::lock(&link.cancelled, "daemon.peer.cancelled").contains(&id)
    };
    let agent = request.caller.and_then(|caller| caller.as_name);
    let reply = super::carried(shared, &link.peer, asked, agent.as_deref(), &hung_up);
    poison::lock(&link.cancelled, "daemon.peer.cancelled").remove(&id);
    Replied::Carried(super::carry::reply_to(reply))
}

pub(crate) fn emit_canvas(
    shared: &Shared,
    machine: &str,
    asked: proto::EmitCanvas,
) -> Result<(), zeno_verbs::Reason> {
    use zeno_verbs::Reason;

    let link = shared.peers.to(machine).ok_or(Reason::Unreachable)?;
    if link.speaks.minor < proto::version::CANVAS_EVENTS {
        return Err(Reason::PeerTooOld);
    }
    match link.call_within(Called::EmitCanvas(asked), PLUGIN_CALL) {
        Ok((Replied::CanvasEmitted(true), _)) => Ok(()),
        Ok((Replied::Refused(refused), _)) if refused.code == "no_pane" => Err(Reason::NoPane),
        Ok(_) => Err(Reason::Cannot),
        Err(_) => Err(Reason::Unreachable),
    }
}

pub(crate) fn navigate_canvas(
    shared: &Shared,
    machine: &str,
    asked: proto::NavigateCanvas,
) -> Result<(), (zeno_verbs::Reason, String)> {
    use zeno_verbs::Reason;

    let Some(link) = shared.peers.to(machine) else {
        return Err((Reason::Unreachable, format!("{machine} is unreachable")));
    };
    if link.speaks.minor < proto::version::PROGRAM_NAVIGATION {
        let why = format!("{machine} needs a newer Zeno to move a canvas's page for a program");
        return Err((Reason::PeerTooOld, why));
    }
    match link.call_within(Called::NavigateCanvas(asked), NAVIGATION_CALL) {
        Ok((Replied::CanvasNavigated(true), _)) => Ok(()),
        Ok((Replied::Refused(refused), _)) => {
            Err((Reason::parse(&refused.code).unwrap_or(Reason::Cannot), refused.words))
        }
        Ok(_) => Err((Reason::Cannot, format!("{machine} did not move the page"))),
        Err(Failed::Unsent(why)) => Err((Reason::Unreachable, why)),
        Err(Failed::Unanswered(why)) => {
            Err((Reason::NoAnswer, format!("{why}, so the page may have moved")))
        }
    }
}

pub(crate) fn read_canvas(
    shared: &Shared,
    machine: &str,
    pane: &str,
) -> Result<proto::CanvasRead, zeno_verbs::Reason> {
    use zeno_verbs::Reason;

    let Some(link) = shared.peers.to(machine) else {
        return Err(Reason::Unreachable);
    };
    if link.speaks.minor < proto::version::PEER_CANVAS_READ {
        return Err(Reason::PeerTooOld);
    }
    let asked = proto::peer_call::ReadCanvas { pane: pane.to_string() };
    match link.call_within(Called::ReadCanvas(asked), PLUGIN_CALL) {
        Ok((Replied::CanvasRead(read), _)) => Ok(*read),
        Ok((Replied::Refused(refused), _)) => Err(match refused.code.as_str() {
            "no_pane" => Reason::NoPane,
            _ => Reason::Cannot,
        }),
        Ok(_) => Err(Reason::Cannot),
        Err(_) => Err(Reason::Unreachable),
    }
}

/// The reply to a read of a pane `machine` runs: its text or its matches.
pub(crate) fn read_pane(
    shared: &Shared,
    machine: &str,
    asked: proto::peer_call::ReadPane,
) -> Result<Replied, zeno_verbs::Reason> {
    use zeno_verbs::Reason;

    let link = shared.peers.to(machine).ok_or(Reason::Unreachable)?;
    if link.speaks.minor < proto::version::PEER_PANE_READ {
        return Err(Reason::PeerTooOld);
    }
    match link.call_within(Called::ReadPane(asked), PLUGIN_CALL) {
        Ok((Replied::Refused(refused), _)) => Err(match refused.code.as_str() {
            "no_pane" => Reason::NoPane,
            "invalid" => Reason::Invalid,
            _ => Reason::Cannot,
        }),
        Ok((replied, _)) => Ok(replied),
        Err(_) => Err(Reason::Unreachable),
    }
}

/// What `machine` says of the type of a pane it runs.
pub(crate) fn read_pane_type(
    shared: &Shared,
    machine: &str,
    asked: zeno_api::pane_request::Request,
) -> crate::verbs::pane_type::Read {
    use prost::Message as _;
    use zeno_verbs::Reason;

    let gone = || (Reason::Unreachable, format!("the link to {machine} is down"));
    let link = shared.peers.to(machine).ok_or_else(gone)?;
    if link.speaks.minor < proto::version::PEER_PANE_TYPES {
        let why = format!("the daemon on {machine} is too old to say anything of a pane's type");
        return Err((Reason::PeerTooOld, why));
    }
    let within = match asked {
        zeno_api::pane_request::Request::Items(_) => {
            crate::verbs::pane_type::ITEMS_WAIT + PLUGIN_CALL
        }
        _ => PLUGIN_CALL,
    };
    let request = zeno_api::PaneRequest { request: Some(asked) }.encode_to_vec();
    let unreadable = || (Reason::Cannot, format!("the daemon on {machine} gave no such answer"));
    let read = Called::ReadType(proto::peer_call::ReadType { request });
    match link.call_within(read, within) {
        Ok((Replied::TypeRead(answer), _)) => {
            let answer = zeno_api::Answer::decode(answer.as_slice()).map_err(|_| unreadable())?;
            answer.detail.ok_or_else(unreadable)
        }
        Ok((Replied::Refused(refused), _)) => {
            Err((Reason::parse(&refused.code).unwrap_or(Reason::Cannot), refused.words))
        }
        Ok(_) => Err(unreadable()),
        Err(_) => Err(gone()),
    }
}

/// A page of the log of a group `machine` keeps, in that machine's names.
pub(crate) fn read_group_log(
    shared: &Shared,
    machine: &str,
    asked: proto::peer_call::History,
) -> Result<zeno_api::Page, zeno_verbs::Reason> {
    use zeno_verbs::Reason;

    let link = shared.peers.to(machine).ok_or(Reason::Unreachable)?;
    if link.speaks.minor < proto::version::PEER_HISTORY {
        return Err(Reason::PeerTooOld);
    }
    match link.call_within(Called::History(asked), PLUGIN_CALL) {
        Ok((Replied::HistoryPage(page), _)) => {
            prost::Message::decode(page.as_slice()).map_err(|_| Reason::Cannot)
        }
        Ok((Replied::Refused(refused), _)) if refused.code == "no_group" => Err(Reason::NoGroup),
        Ok(_) => Err(Reason::Cannot),
        Err(_) => Err(Reason::Unreachable),
    }
}

/// How long finding the ports of another machine's pane may take, which lists its processes.
const FINDING_PORTS: Duration = Duration::from_secs(5);

/// The ports a pane `machine` runs listens on, or why they could not be read.
pub(crate) fn pane_ports(
    shared: &Shared,
    machine: &str,
    pane: &str,
) -> Result<Vec<proto::PanePort>, (zeno_verbs::Reason, String)> {
    use zeno_verbs::Reason;

    let failed = |reason: Reason| (reason, String::new());
    let link = shared.peers.to(machine).ok_or_else(|| failed(Reason::Unreachable))?;
    if link.speaks.minor < proto::version::PEER_PANE_PORTS {
        let why = format!("the daemon on {machine} is too old to say what ports a pane has");
        return Err((Reason::PeerTooOld, why));
    }
    let asked = proto::pane_request::ListenPorts { pane: pane.to_string() };
    match link.call_within(Called::PanePorts(asked), FINDING_PORTS) {
        Ok((Replied::PanePorts(found), _)) => Ok(found.ports),
        Ok((Replied::Refused(refused), _)) => {
            Err((Reason::parse(&refused.code).unwrap_or(Reason::Cannot), refused.words))
        }
        Ok(_) => Err(failed(Reason::Cannot)),
        Err(_) => Err(failed(Reason::Unreachable)),
    }
}

/// Asks `machine`, which can dial this one, for a connection of the WORK kind. It has been accepted
/// here by the time this returns.
pub(crate) fn open_work(shared: &Shared, machine: &str, patience: Duration) -> Result<(), String> {
    let link = shared.peers.to(machine).ok_or_else(|| format!("{machine} is not connected"))?;
    let asked = Called::OpenWork(proto::peer_call::OpenWork {});
    match link.call_within(asked, patience) {
        Ok((Replied::WorkOpened(_), _)) => Ok(()),
        Ok((Replied::Refused(refused), _)) => Err(refused.words),
        Ok(_) => Err(format!("{machine} gave an answer this daemon does not know")),
        Err(why) => Err(why.to_string()),
    }
}

fn work_opened(shared: &Arc<Shared>, link: &Link) -> Replied {
    match shared.work.open_for(shared, &link.peer.name) {
        Ok(()) => Replied::WorkOpened(true),
        Err(words) => Replied::Refused(proto::peer_reply::Refused { words, ..Default::default() }),
    }
}

pub(super) fn post_from_canvas(
    shared: &Shared,
    machine: &str,
    asked: proto::PeerCanvasPost,
) -> Result<proto::CanvasPosted, Reply> {
    let Some(link) = shared.peers.to(machine) else {
        return Err(Reply::refused(format!("{machine} is unreachable")));
    };
    if link.speaks.minor < proto::version::CANVAS_BRIDGE {
        return Err(Reply::refused(format!(
            "{machine} needs a newer Zeno to take a canvas's post"
        )));
    }
    match link.call(Called::CanvasPost(asked), Callsigns::new(), POSTING) {
        Ok((Replied::CanvasPosted(posted), _)) => Ok(posted),
        Ok((Replied::Refused(reason), _)) => Err(Reply::refused(reason.words)),
        Ok(_) => Err(Reply::refused(format!("{machine} did not understand the canvas's post"))),
        Err(Failed::Unsent(why)) => {
            Err(Reply::refused(format!("could not send the canvas's post to {machine}: {why}")))
        }
        Err(Failed::Unanswered(why)) => Err(Reply::refused(format!(
            "the canvas's post may have been kept on {machine}, which did not answer: {why}"
        ))),
    }
}

/// Carries the request over the same link whose protocol the caller checked.
pub(super) fn carry(
    link: &Link,
    asked: proto::msg_request::Request,
    agent: Option<&str>,
    hung_up: &dyn Fn() -> bool,
) -> Option<Reply> {
    let machine = &link.peer.name;
    let verb = super::carry::verb(&asked);
    let patience = (!matches!(asked, proto::msg_request::Request::Wait(_))).then_some(CARRYING);
    // No caller is the person, done there as the human.
    let caller = agent.map(|name| proto::msg_request::Caller {
        as_name: Some(name.to_string()),
        ..proto::msg_request::Caller::default()
    });
    let request = proto::MsgRequest { caller, request: Some(asked) };
    log::info("msg.carrying", fields! { "machine" => machine, "verb" => verb });
    let refused = |code: &str, words: &str| super::refused_as("", code, words);
    Some(match link.call_until(Called::Carried(request), patience, hung_up) {
        Ok(Replied::Carried(carried)) => super::carry::reply_from(carried),
        Ok(Replied::Refused(refused_there)) => refused(&refused_there.code, &refused_there.words),
        Ok(other) => refused(
            "mismatched",
            &format!("{machine} answered a carried {verb} with {other:?}; this is a bug"),
        ),
        Err(Failed::Unsent(_)) => return None,
        Err(Failed::Unanswered(why)) => {
            log::warn(
                "msg.peer.call_failed",
                fields! {
                    "machine" => machine,
                    "verb" => verb,
                    "error" => why,
                    "impact" => "the person's request was refused as unanswered: it may have been \
                                 done on that machine all the same",
                    "check" => "whether the link to that machine dropped (msg.peer.unlinked \
                                follows) or its daemon is stalled",
                },
            );
            refused(
                "unanswered",
                &format!(
                    "this was sent to {machine}, where your messages are kept, and no answer \
                     came back ({why}): it may have been done there. `zeno msg log` there \
                     says whether"
                ),
            )
        }
    })
}

/// A group's home sent new entries: take them into the replica, fetching first whatever came
/// between, and wake this machine's members for them.
fn replicated(
    shared: &Arc<Shared>,
    link: &Arc<Link>,
    caught: proto::Caught,
    said: Callsigns,
) -> (Replied, Callsigns) {
    let caught = wire::caught_from(caught);
    if let Err(refusal) = caught.check() {
        misnamed(&link.peer.name, &refusal);
        return (Replied::Refused(wire::refusal_to(&refusal)), Callsigns::new());
    }
    let group = caught.group.clone();
    let panes = Panes::of(shared);
    // A gap is fetched, and the post that was sent on is answered with whom the fetch reached:
    // its author's machine counts those as heard.
    let (reached, rang) = {
        let mut messages = shared.messages();
        // First, so the wakes the entries make say who they are from by callsign.
        messages.service.heard_callsigns(&link.peer, said);
        match messages.service.apply(&link.peer, caught, &panes, now_ms()) {
            Ok(applied) => {
                messages.let_go(&applied.ended);
                let holding = messages.hold(&applied.wakes, &applied.answered, &panes);
                drop(messages);
                let rang = super::ring(shared, holding);
                if let Some(next) = applied.more {
                    let (shared, link) = (Arc::clone(shared), Arc::clone(link));
                    let _ = std::thread::Builder::new().name("peer-refetch".to_string()).spawn(
                        move || {
                            let _ = fetch(&shared, &link, &group, next);
                        },
                    );
                }
                (applied.reached, rang)
            }
            Err(head) => {
                drop(messages);
                fetch(shared, link, &group, head)
            }
        }
    };
    let names = reached.iter().map(|(name, _)| name.as_str());
    let called = shared.messages().service.callsigns_of(names, &panes).into_iter().collect();
    let activities = super::activities_of(shared, &reached, &panes);
    let reached = super::reached_as_told(&reached, &rang, &activities);
    (Replied::Applied(proto::peer_reply::Reached { reached }), called)
}

/// Tells each machine named that `group` is deleted, so its replica goes. A machine that cannot
/// be told now finds out when its link returns: its refetch is refused, as no such group.
pub(crate) fn forget(shared: &Shared, machines: &[String], group: &str) {
    for machine in machines {
        let Some(link) = shared.peers.to(machine) else { continue };
        let call = Called::Forget(proto::peer_call::Forget { group: group.to_string() });
        if let Err(error) = link.call(call, Callsigns::new(), CALLING) {
            log::warn(
                "msg.peer.call_failed",
                fields! {
                    "machine" => machine,
                    "group" => group,
                    "error" => error,
                    "impact" => "that machine still shows the deleted group until its link \
                                 comes up again, when its refetch is refused and it forgets it",
                    "check" => "whether the link to that machine is up",
                },
            );
        }
    }
}

/// A group's home deleted the group: forget the replica, end the waits kept to it, and tell
/// the windows nothing waits for the human there.
fn forgotten(shared: &Arc<Shared>, link: &Arc<Link>, group: &str) -> Replied {
    let panes = Panes::of(shared);
    let holding = {
        let mut messages = shared.messages();
        let Some(forgot) = messages.service.forget_replica(&link.peer, group) else {
            return Replied::Applied(proto::peer_reply::Reached::default());
        };
        log::info("msg.group.forgotten", fields! { "group" => forgot.group });
        messages.let_go(&forgot.ended);
        messages.appended();
        messages.hold(&forgot.wakes, &[], &panes)
    };
    super::ring(shared, holding);
    Replied::Applied(proto::peer_reply::Reached::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_daemon_too_old_to_say_whether_a_window_attends_it_is_taken_to_be_attended() {
        let speaking = |minor| proto::Version { major: 1, minor };
        assert!(attended_there(speaking(HOME_ATTENDED - 1), false));
        assert!(!attended_there(speaking(HOME_ATTENDED), false));
        assert!(attended_there(speaking(HOME_ATTENDED), true));
    }

    /// The far end stops reading with a call half written. That call may still arrive whole, and
    /// the one behind it never left, so it is not sent once the far end reads again.
    #[test]
    fn a_call_ends_in_time_though_the_other_machine_has_stopped_reading() {
        let (near, mut far) = UnixStream::pair().unwrap();
        far.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let link = Link::over(&near);
        let call = |use_id: String, patience: Duration| {
            let (link, (ended, ends)) = (Arc::clone(&link), mpsc::channel());
            std::thread::spawn(move || {
                let call = Called::VerbRecord(proto::peer_call::VerbRecordRead { use_id });
                let _ = ended.send(link.call(call, Callsigns::new(), patience));
            });
            ends
        };
        let (short, long) = (Duration::from_millis(200), Duration::from_secs(20));
        let large = "x".repeat(4 << 20);
        let half = call(large.clone(), short).recv_timeout(long).expect("it ends");
        assert!(matches!(half, Err(Failed::Unanswered(_))), "{half:?}");
        let behind = call("behind".into(), short).recv_timeout(long).expect("it ends");
        assert!(matches!(behind, Err(Failed::Unsent(_))), "{behind:?}");

        let _after = call("after".into(), long);
        let mut read = || match connection::receive::<PeerFrame>(&mut far).unwrap().unwrap().frame {
            Some(Frame::Call(proto::PeerCall { call: Some(Called::VerbRecord(it)), .. })) => {
                it.use_id
            }
            other => panic!("a call: {other:?}"),
        };
        assert!(read() == large, "the call half written");
        assert_eq!(read(), "after");
    }

    /// The far machine writes this one's members as `name@<this name>` into logs it keeps for
    /// good, so the name is chosen once: a host name the network changes must not change it.
    #[test]
    fn the_name_a_machine_goes_by_is_chosen_once_and_kept() {
        let directory =
            std::env::temp_dir().join(format!("zeno-machine-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(kept_name(&directory, || "office-mbp.corp.example".to_string()), "office-mbp");
        assert_eq!(kept_name(&directory, || "dhcp-10-1-2-3.hotel".to_string()), "office-mbp");
        std::fs::write(directory.join("machine"), "not a name!\n").unwrap();
        assert_eq!(
            kept_name(&directory, || "home".to_string()),
            "home",
            "a bad file is chosen again"
        );
        assert_eq!(kept_name(&directory, || "later".to_string()), "home");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
