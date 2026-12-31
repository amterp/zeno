//! Following one daemon: its connections kept open, its mirror kept current, its log carried
//! into this run's.
//!
//! One thread per daemon holds the connections and reconnects them. What the daemon says is
//! applied on the control connection's own reader thread, in the order it was said, so an
//! answer handed to a request's waiter always follows the events it produced (MIP-3, section
//! 9; Fencil: daemon-protocol-and-versioning) - a submit returns with its effect already in the
//! mirror.
//!
//! **A reconnect rebuilds rather than resumes.** A new subscribe answers with the daemon's
//! whole state, so a gap, a daemon that restarted, or one that another daemon replaced are all
//! the same fresh snapshot; the mirror reports only what differs.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zeno_core::callsigns::CallsignSettings;
use zeno_core::daemon_settings::DaemonSettings;
use zeno_core::diagnostics::{clock, log, monotonic_now};
use zeno_core::fields;
use zeno_core::input::NotSent;
use zeno_core::mirror::backend::PaneId;
use zeno_core::mirror::{BackendEvent, Change, Mirror};
use zeno_core::painting::RemoteLogTime;
use zeno_core::presence::{self, Report};
use zeno_core::reconnect::Attempts;
use zeno_daemon_proto::version::PANE_KINDS;
use zeno_daemon_proto::{self as proto, answer};

use crate::control::{
    CanvasScreenshotAsked, CanvasScrollAsked, Control, CoreActionAsked, Delivered,
    PaneQuestionAsked, Pending, Requests, WindowAsked, WindowScreenshotAsked,
};
use crate::convert;
use crate::input::Input;

/// How long a daemon has to answer a window's request. It answers in milliseconds; this is for a
/// machine so loaded, or a link so slow, that the answer is late rather than lost.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// What the follower tells its owner, in the order it happened.
///
/// Called on a thread of the follower's own, never the one reading the daemon: a reaction is
/// free to make requests of the same daemon, whose answers that reader has to deliver. The
/// mirror is already current when a notice arrives, and may have moved on since.
pub type Notify = Arc<dyn Fn(Notice) + Send + Sync>;
/// What the follower hands its owner of the daemon's overlay stream: each message with the
/// daemon run (`Welcome.instance`) it came from. Called on the same thread as [`Notify`], and
/// in order with its notices, so a stream message never lands after the disconnect that
/// ended its stream.
pub type OverlayNotify = Arc<dyn Fn(u64, proto::OverlayStream) + Send + Sync>;

/// One thing worth telling the window or the run log about.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// The mirror was rebuilt from a snapshot. Carries what that changed: on a first
    /// connection the whole session, on a reconnect usually nothing. `unreadable` counts tabs
    /// whose tree did not read, which a daemon of this protocol never sends.
    Bootstrapped {
        changes: Vec<Change>,
        unreadable: usize,
    },
    Changed(Change),
    /// A new daemon run restored processes from disk, or is doing so. Delivered before its input
    /// connection becomes usable, even when the restart needs no warning.
    ProcessesReplaced {
        generation: u64,
    },
    /// The connection ended. The mirror is still the best answer available, and is now a guess
    /// about the present.
    Stale {
        detail: String,
    },
    /// Connected again after a connection had ended.
    Reconnected,
    InputWritten {
        pane: PaneId,
        sent_at_ns: u64,
    },
    /// How long the daemon took to answer a request that changes nothing, or none when it had not
    /// within [`Measuring::within`]. Only from a daemon on another machine.
    RoundTrip(Option<Duration>),
    RemoteLog(RemoteLogTime),
    /// A program asked the daemon for a `core.` action, for a window to run. Delivered only to
    /// a follower that [`Following::runs_core_actions`], on the daemon's reader thread.
    RunCoreAction(CoreActionAsked),
    /// A program asked the daemon for a picture of a canvas, delivered as
    /// [`Notice::RunCoreAction`] is.
    TakeCanvasScreenshot(CanvasScreenshotAsked),
    /// A program asked the daemon to scroll a canvas, delivered as [`Notice::RunCoreAction`] is.
    ScrollCanvas(CanvasScrollAsked),
    /// A program asked the daemon for a picture of a window, delivered as
    /// [`Notice::RunCoreAction`] is.
    TakeWindowScreenshot(WindowScreenshotAsked),
    /// A program asked the daemon to move a canvas's page or open a URL, delivered as
    /// [`Notice::RunCoreAction`] is.
    WindowAsked(WindowAsked),
    /// The code of a pane's type asks the person, delivered as [`Notice::RunCoreAction`] is.
    PaneQuestion(PaneQuestionAsked),
    /// That question's code no longer waits for the answer. Never before the question itself.
    PaneQuestionWithdrawn(u64),
    CanvasEvent {
        pane: PaneId,
        revision: u64,
        name: String,
        data_json: String,
    },
    /// Every copy this daemon is running that has lasted a second. Only from the daemon on this
    /// machine, which is the one that copies.
    CopiesChanged(Vec<proto::RunningCopy>),
}

/// Where a follower reads what it reports of the person at the desk, at every connect and every
/// heartbeat ([`presence::HEARTBEAT`]): the app's one account of them, shared by every daemon it
/// attends.
#[derive(Clone)]
pub struct PresenceSource(Arc<dyn Fn() -> Report + Send + Sync>);

impl PresenceSource {
    pub fn new(read: impl Fn() -> Report + Send + Sync + 'static) -> PresenceSource {
        PresenceSource(Arc::new(read))
    }
}

impl std::fmt::Debug for PresenceSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PresenceSource")
    }
}

/// How often to time a daemon on another machine, and how long it has to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measuring {
    pub every: Duration,
    pub within: Duration,
}

/// What to follow, and how to say who is following it.
#[derive(Debug, Clone)]
pub struct Following {
    pub socket: PathBuf,
    /// Who is asking, for the daemon's log.
    pub client: String,
    /// The daemon's name in this window, which its relayed log records carry.
    pub daemon: String,
    /// Whether it is on another machine, whose monotonic clock does not compare with this one's.
    pub remote: bool,
    /// Whether this is an app that runs the `core.` actions a program asks the daemon for, and
    /// answers each [`Notice::RunCoreAction`].
    pub runs_core_actions: bool,
    /// How long the daemon has to answer each request: [`PATIENCE`] for a window.
    pub patience: Duration,
    /// The run of the daemon (its welcome's `instance`) that is to hand its panes to a newer
    /// one. Neither settings nor detection manifests are sent to that run, since it would read
    /// them with the older daemon's code and drop them a moment later, until
    /// [`Follower::send_held_configuration`] says it is staying.
    pub handing_over: Option<u64>,
}

/// One daemon's connections as they stand now, shared by everything that talks to it.
#[derive(Debug, Default)]
pub struct Connection {
    /// [`Following::patience`], for everything that talks to the daemon.
    patience: Duration,
    control: Mutex<Option<Arc<Control>>>,
    last_protocol: Mutex<Option<proto::Version>>,
    /// A control connection still being set up, which is published as `control` by its own
    /// reader once its snapshot is in the mirror. Held so that letting go of the daemon can hang
    /// it up.
    connecting: Mutex<Option<Arc<Control>>>,
    /// A control connection asking whether the daemon restarted. Held for the same reason.
    checking: Mutex<Option<Arc<Control>>>,
    input: Mutex<Option<Input>>,
    connecting_input: Mutex<Option<Input>>,
    /// The process-replacement callback that must finish before input is usable.
    input_waits_for: AtomicU64,
    /// What the daemon should be told, sent at every connect and whenever it changes.
    settings: Mutex<Option<DaemonSettings>>,
    /// The answers to the settings last sent. A change sends only what differs unless one of
    /// them was refused, or has not come back, since the daemon may then lack a setting that
    /// `settings` says it has: a daemon partway through a handoff refuses every change, and a
    /// handoff that fails keeps this connection, so no reconnect puts it right.
    settings_sent: Mutex<Vec<Pending>>,
    /// [`Following::handing_over`], until the run it names is known to stay.
    handing_over: Mutex<Option<u64>>,
    /// What to report of the person at the desk, for a daemon this window attends.
    presence: Mutex<Option<PresenceSource>>,
    /// Which of the daemon's panes the app's windows show, once the app has said.
    panes_on_screen: Mutex<Option<BTreeSet<String>>>,
    /// How to time the daemon, if at all.
    measuring: Mutex<Option<Measuring>>,
    overlay_foreground: Mutex<bool>,
    stopping: AtomicBool,
    /// Which connection is current. A reader ending after its connection was replaced says
    /// nothing about the one that replaced it.
    generation: AtomicU64,
    /// Why the current connection ended, once it has, which is what the follower waits on.
    ended: Mutex<Option<String>>,
    /// Set when the daemon closed the input connection while the control one stayed up, which
    /// the follower answers by opening another. Guarded by `ended`'s lock, so the follower
    /// cannot miss the wake.
    input_closed: AtomicBool,
    /// Set when the daemon is known to be answering again, so the follower dials now rather than
    /// at the end of a backoff that may have reached thirty seconds. Guarded by `ended`'s lock,
    /// for the reason `input_closed` is.
    retry_now: AtomicBool,
    wake: Condvar,
    first_snapshot: Mutex<FirstSnapshot>,
    snapshot_arrived: Condvar,
}

#[derive(Debug, Default)]
struct FirstSnapshot {
    received: bool,
    unsupported: Option<String>,
}

#[derive(Debug)]
pub enum SnapshotFailure {
    TimedOut,
    Unsupported(String),
}

impl Connection {
    /// How long the daemon has to answer a request.
    pub fn patience(&self) -> Duration {
        self.patience
    }

    /// The control connection, while one is open.
    pub fn control(&self) -> Option<Arc<Control>> {
        lock(&self.control).clone()
    }

    /// Changes the overlay stream's foreground status and remembers it across reconnection.
    pub fn follow_overlays(&self, foreground: bool) -> Option<Pending> {
        let mut preferred = lock(&self.overlay_foreground);
        *preferred = foreground;
        self.control()
            .filter(|control| {
                control.overlay_features().contains(zeno_core::overlay::Feature::Placement)
            })
            .map(|control| control.follow_overlays(foreground))
    }

    /// The protocol heard with the last complete snapshot, also while its mirror is stale.
    pub fn last_protocol(&self) -> Option<proto::Version> {
        *lock(&self.last_protocol)
    }

    /// Queues an input event, or says why it was not: nothing is queued for a daemon that is
    /// not there, since keystrokes arriving late are worse than keystrokes lost.
    pub fn send_input(&self, event: proto::InputEvent) -> Result<(), NotSent> {
        let input = lock(&self.input);
        if self.input_waits_for.load(Ordering::Acquire) != 0 {
            return Err(NotSent::NotConnected);
        }
        match input.as_ref() {
            Some(input) if input.is_open() => input.send(event),
            _ => Err(NotSent::NotConnected),
        }
    }

    pub fn ask_input_send(
        &self,
        pane: &PaneId,
        send: proto::input_event::Send,
        check_canonical: bool,
    ) -> Result<crate::input::PendingSend, NotSent> {
        let input = lock(&self.input);
        if self.input_waits_for.load(Ordering::Acquire) != 0 {
            return Err(NotSent::NotConnected);
        }
        match input.as_ref() {
            Some(input) if input.is_open() => input.ask_send(pane.as_str(), send, check_canonical),
            _ => Err(NotSent::NotConnected),
        }
    }

    pub fn input_ready(&self) -> bool {
        let input = lock(&self.input);
        self.input_waits_for.load(Ordering::Acquire) == 0
            && input.as_ref().is_some_and(Input::is_open)
    }

    /// Waits for the first snapshot or a greeting from a daemon too old to follow.
    pub fn wait_for_snapshot(&self, patience: Duration) -> Result<(), SnapshotFailure> {
        let first = lock(&self.first_snapshot);
        let (first, _) = self
            .snapshot_arrived
            .wait_timeout_while(first, patience, |first| {
                !first.received && first.unsupported.is_none()
            })
            .unwrap_or_else(PoisonError::into_inner);
        if first.received {
            Ok(())
        } else if let Some(detail) = &first.unsupported {
            Err(SnapshotFailure::Unsupported(detail.clone()))
        } else {
            Err(SnapshotFailure::TimedOut)
        }
    }

    /// Makes the next connection the current one. Waits for a reader that is publishing the last
    /// one, which would otherwise publish this one in its place.
    fn replace(&self) {
        let _publishing = lock(&self.input);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn end(&self, generation: u64, why: String) {
        if generation != self.generation.load(Ordering::Relaxed) {
            return;
        }
        let mut ended = lock(&self.ended);
        ended.get_or_insert(why);
        self.wake.notify_all();
    }

    fn input_was_closed(&self, generation: u64) {
        if generation != self.generation.load(Ordering::Relaxed) {
            return;
        }
        let _ended = lock(&self.ended);
        self.input_closed.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
}

/// Opens an input connection that tells `connection` when the daemon closes it.
fn open_input(
    following: &Following,
    connection: &Arc<Connection>,
    notify: &Notify,
) -> Result<Input, String> {
    let generation = connection.generation.load(Ordering::Relaxed);
    let told = Arc::downgrade(connection);
    let on_closed = Box::new(move || {
        if let Some(connection) = told.upgrade() {
            connection.input_was_closed(generation);
        }
    });
    let notify = Arc::clone(notify);
    let on_written = Box::new(move |written: proto::InputWritten| {
        notify(Notice::InputWritten {
            pane: PaneId::new(written.pane),
            sent_at_ns: written.sent_at_ns,
        });
    });
    Input::open_watched(&following.socket, &following.client, on_closed, on_written)
        .map_err(|error| format!("could not open an input connection: {error}"))
}

/// Opens an input connection in place of one the daemon closed, unless the daemon has restarted or
/// its panes' types take other keys. Input from before a restart has to be canceled before any can
/// be sent, and a key has to be compared with the new keys, which takes connecting again in full.
fn reopen_input(
    following: &Following,
    connection: &Arc<Connection>,
    mirror: &Mutex<Mirror>,
    notify: &Notify,
) -> Result<Input, String> {
    let input = open_input(following, connection, notify)?;
    let followed = connection.control().map(|control| control.welcome().instance);
    if followed == Some(input.instance())
        || took_over(following, connection, mirror, input.instance())
    {
        Ok(input)
    } else {
        Err("the daemon may have restarted, or its panes' types take other keys".to_string())
    }
}

/// Whether the daemon's run `instance` took its panes over from a running daemon, with types that
/// take the keys `mirror` holds. False if it does not answer, since it may have restarted.
fn took_over(
    following: &Following,
    connection: &Connection,
    mirror: &Mutex<Mirror>,
    instance: u64,
) -> bool {
    let Ok(control) = Control::open(&following.socket, &following.client, |_, _| {}) else {
        return false;
    };
    if control.welcome().instance != instance {
        return false;
    }
    let control = Arc::new(control);
    *lock(&connection.checking) = Some(Arc::clone(&control));
    let stopping = connection.stopping.load(Ordering::Relaxed);
    let answer = (!stopping).then(|| control.snapshot().wait(following.patience));
    lock(&connection.checking).take();
    let detail = answer.and_then(Result::ok).and_then(|answer| answer.detail);
    let Some(answer::Detail::Snapshot(snapshot)) = detail else { return false };
    !convert::restarted(&snapshot) && takes_the_same_keys(&snapshot, &lock(mirror))
}

fn takes_the_same_keys(snapshot: &proto::Snapshot, mirror: &Mirror) -> bool {
    snapshot.panes.iter().all(|pane| {
        let all = convert::takes_all_keys(pane);
        mirror.declares(&PaneId::new(&*pane.pane), &pane.type_keys, all)
    })
}

/// A daemon being followed. Dropping it hangs up and stops following.
#[derive(Debug)]
pub struct Follower {
    connection: Arc<Connection>,
    daemon: String,
    remote: bool,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Follower {
    pub fn start(
        following: Following,
        mirror: Arc<Mutex<Mirror>>,
        notify: Notify,
    ) -> std::io::Result<Follower> {
        Self::start_with_overlays(following, mirror, notify, None)
    }

    pub fn start_with_overlays(
        following: Following,
        mirror: Arc<Mutex<Mirror>>,
        notify: Notify,
        overlays: Option<OverlayNotify>,
    ) -> std::io::Result<Follower> {
        let connection = Arc::new(Connection {
            patience: following.patience,
            handing_over: Mutex::new(following.handing_over),
            ..Connection::default()
        });
        let (notify, overlays) = notifier(&following.daemon, &connection, notify, overlays)?;
        let shared = Arc::clone(&connection);
        let daemon = following.daemon.clone();
        let remote = following.remote;
        let thread = std::thread::Builder::new()
            .name(format!("zeno-follow-{}", following.daemon))
            .spawn(move || follow(&following, &shared, &mirror, &notify, overlays.as_ref()))?;
        Ok(Follower { connection, daemon, remote, thread: Some(thread) })
    }

    pub fn connection(&self) -> Arc<Connection> {
        Arc::clone(&self.connection)
    }

    /// Dials the daemon now, if the follower is waiting to try it again: something has just
    /// started it, and its panes should not wait out the backoff to come back.
    pub fn retry_now(&self) {
        let _ended = lock(&self.connection.ended);
        self.connection.retry_now.store(true, Ordering::Relaxed);
        self.connection.wake.notify_all();
    }

    /// Tells the daemon a window with the keyboard is showing these panes, and says whether it
    /// was sent. Not held for a later connection: what a window is showing then is reported
    /// again when it comes back (`zeno_core::attention`).
    ///
    /// Calls `refused`, on a thread of its own, if the daemon refuses, as one partway through a
    /// handoff does. A handoff that fails keeps this connection, so nothing else would say the
    /// report never landed.
    pub fn seen(&self, panes: &[PaneId], refused: impl FnOnce() + Send + 'static) -> bool {
        let Some(control) = self.connection.control() else {
            return false;
        };
        let patience = self.connection.patience;
        let answer = control.seen(panes.iter().map(ToString::to_string).collect());
        let waiting = std::thread::Builder::new().name("zeno-seen".to_string()).spawn(move || {
            let answered = answer.wait(patience);
            if answered.is_ok_and(|answer| answer.outcome() == proto::Outcome::Refused) {
                refused();
            }
        });
        if let Err(error) = waiting {
            log::warn(
                "daemon.seen.unwatched",
                fields! {
                    "error" => error.to_string(),
                    "impact" => "the report was sent, but a refusal of it would go unnoticed, \
                                 leaving these panes idle here while the daemon has them done",
                    "check" => "whether this process has run out of threads",
                },
            );
        }
        true
    }

    /// Reports the person at the desk to this daemon from `source`, now and at every connect and
    /// heartbeat after, for a daemon on the machine the app runs on: the human is homed there
    /// (MIP-4, section 11; Fencil: messaging-human-participant-and-home).
    pub fn report_presence_from(&self, source: PresenceSource) {
        *lock(&self.connection.presence) = Some(source);
        self.report_presence_now();
    }

    /// Reports the person at the desk now, rather than at the next heartbeat, if connected.
    pub fn report_presence_now(&self) {
        if let Some(control) = self.connection.control() {
            send_presence(&self.connection, &control);
        }
    }

    /// Tells the daemon which of its panes the app's windows show, now if that has changed and at
    /// every connect after.
    pub fn show_panes(&self, panes: BTreeSet<String>) {
        let mut shown = lock(&self.connection.panes_on_screen);
        if shown.as_ref() == Some(&panes) {
            return;
        }
        let panes = shown.insert(panes);
        // Under the lock, so that the daemon hears of two changes in their order.
        if let Some(control) = self.connection.control() {
            send_panes_on_screen(&control, panes);
        }
    }

    /// Times the daemon from now on as `measuring` says, or stops, for a daemon on another machine.
    pub fn measure(&self, measuring: Option<Measuring>) {
        *lock(&self.connection.measuring) = measuring;
        let _ended = lock(&self.connection.ended);
        self.connection.wake.notify_all();
    }

    /// Tells the daemon the app showed the human something, if connected and the daemon keeps
    /// what waits on the human. Not held for a later connection: it is information, and late
    /// it would be wrong.
    pub fn shown(&self, shown: proto::Shown) {
        if let Some(control) = self.connection.control()
            && speaks_attention(&control)
        {
            drop(control.shown(shown));
        }
    }

    /// Asks the daemon's messaging something as the human, for the caller to wait on. None while
    /// not connected.
    pub fn as_human(&self, request: proto::msg_request::Request) -> Option<Pending> {
        Some(self.connection.control()?.as_human(request))
    }

    /// Whether the daemon speaks a protocol that has workspaces. False while not connected.
    pub fn speaks_workspaces(&self) -> bool {
        self.connection.control().is_some_and(|control| {
            control.welcome().protocol.unwrap_or_default().minor >= proto::version::WORKSPACES
        })
    }

    /// Whether the daemon floats a pane over a window and keeps a place for one. False while
    /// not connected.
    pub fn speaks_window_floats(&self) -> bool {
        self.connection.control().is_some_and(|control| {
            control.welcome().protocol.unwrap_or_default().minor >= proto::version::WINDOW_FLOATS
        })
    }

    /// Asks the daemon to change the workspace it keeps, for the caller to wait on. None while
    /// not connected.
    pub fn workspace(&self, request: proto::WorkspaceRequest) -> Option<Pending> {
        Some(self.connection.control()?.workspace(request))
    }

    /// Tells the daemon these settings now, if connected, and at every connect after. Only
    /// what differs from the last settings is sent, once the daemon has taken those.
    pub fn configure(&self, settings: &DaemonSettings) {
        self.configure_with_plugin_reload(settings, false);
    }

    pub fn configure_with_plugin_reload(
        &self,
        settings: &DaemonSettings,
        reload_plugins: bool,
    ) -> Option<Pending> {
        // Before the settings, as everything that sends them takes it.
        let handing_over = lock(&self.connection.handing_over);
        let mut current = lock(&self.connection.settings);
        let previous = current.replace(settings.clone());
        let control = self.connection.control()?;
        if *handing_over == Some(control.welcome().instance) {
            return None;
        }
        let mut sent = lock(&self.connection.settings_sent);
        let previous = previous.filter(|_| sent.iter().all(taken));
        let (pending, plugins) = send_settings(
            &control,
            previous.as_ref(),
            settings,
            &self.daemon,
            self.remote,
            reload_plugins,
        );
        *sent = pending;
        plugins
    }

    /// The daemon run [`Following::handing_over`] named is staying, because it refused to hand
    /// over or was never asked: it is configured now if it is the one connected, and at every
    /// connect after.
    pub fn send_held_configuration(&self) {
        let mut handing_over = lock(&self.connection.handing_over);
        let Some(held) = handing_over.take() else { return };
        let Some(control) = self.connection.control() else { return };
        if control.welcome().instance != held {
            return;
        }
        log::info(
            "daemon.configuration_released",
            fields! { "daemon" => self.daemon.clone(), "instance" => held },
        );
        send_configuration(&self.daemon, self.remote, &self.connection, &control);
    }
}

/// Sends the daemon every setting and the detection manifests this app carries.
///
/// At every connect, a reconnect after a handoff included: the daemon keeps its panes across an
/// update of the app, and this is how the rules the new app carries reach them. The daemon reads
/// its override directory again at the same moment, and changes nothing in a pane whose agent's
/// rules came out the same.
fn send_configuration(daemon: &str, remote: bool, connection: &Connection, control: &Control) {
    {
        let settings = lock(&connection.settings);
        if let Some(settings) = settings.as_ref() {
            *lock(&connection.settings_sent) =
                send_settings(control, None, settings, daemon, remote, false).0;
        }
    }
    control.send_manifests(zeno_detect::ENGINE_VERSION, app_manifests());
}

/// Hands notices to `notify` on a thread of their own, in order (see [`Notify`]).
///
/// Not joined when the follower is dropped: its owner may be holding whatever a reaction is
/// waiting for. It says nothing once the follower is stopping, and ends when the last sender
/// goes with the threads that hold one.
/// What the notice thread hands on, in the order the follower heard it.
enum Told {
    Notice(Notice),
    Overlays(u64, proto::OverlayStream),
}

fn notifier(
    daemon: &str,
    connection: &Arc<Connection>,
    notify: Notify,
    overlays: Option<OverlayNotify>,
) -> std::io::Result<(Notify, Option<OverlayNotify>)> {
    let (tell, told) = std::sync::mpsc::channel::<Told>();
    let connection = Arc::clone(connection);
    let hand_on = overlays.clone();
    std::thread::Builder::new().name(format!("zeno-notice-{daemon}")).spawn(move || {
        for told in told {
            if connection.stopping.load(Ordering::Relaxed) {
                return;
            }
            let notice = match told {
                Told::Notice(notice) => notice,
                Told::Overlays(instance, stream) => {
                    if let Some(overlays) = &hand_on {
                        overlays(instance, stream);
                    }
                    continue;
                }
            };
            let replaced = match &notice {
                Notice::ProcessesReplaced { generation } => Some(*generation),
                _ => None,
            };
            notify(notice);
            if let Some(generation) = replaced {
                let _ = connection.input_waits_for.compare_exchange(
                    generation,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    })?;
    let overlays = overlays.map(|_| {
        let tell = tell.clone();
        Arc::new(move |instance, stream| {
            let _ = tell.send(Told::Overlays(instance, stream));
        }) as OverlayNotify
    });
    let notify: Notify = Arc::new(move |notice| {
        let _ = tell.send(Told::Notice(notice));
    });
    Ok((notify, overlays))
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.connection.stopping.store(true, Ordering::Relaxed);
        for unfinished in [&self.connection.connecting, &self.connection.checking] {
            if let Some(control) = lock(unfinished).take() {
                control.hang_up();
            }
        }
        lock(&self.connection.control).take();
        lock(&self.connection.input).take();
        let current = self.connection.generation.load(Ordering::Relaxed);
        self.connection.end(current, "this window stopped following the daemon".to_string());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Where following the daemon's log has got to: the daemon run, and the last record carried.
#[derive(Debug, Default, Clone, Copy)]
struct LogPosition {
    instance: u64,
    last: Option<u64>,
    snapshot_instance: Option<u64>,
}

fn follow(
    following: &Following,
    connection: &Arc<Connection>,
    mirror: &Arc<Mutex<Mirror>>,
    notify: &Notify,
    overlays: Option<&OverlayNotify>,
) {
    let log_position = Arc::new(Mutex::new(LogPosition::default()));
    let mut attempts = Attempts::new();
    let mut connected_before = false;
    while !connection.stopping.load(Ordering::Relaxed) {
        connection.replace();
        *lock(&connection.ended) = None;
        connection.input_closed.store(false, Ordering::Relaxed);
        match connect(
            following,
            connection,
            mirror,
            notify,
            &log_position,
            connected_before,
            overlays,
        ) {
            Ok(()) => {
                connected_before = true;
                attempts.holding(monotonic_now());
                let why = hold(following, connection, mirror, notify);
                attempts.holding(monotonic_now());
                lock(&connection.control).take();
                lock(&connection.input).take();
                lock(&connection.connecting_input).take();
                if connection.stopping.load(Ordering::Relaxed) {
                    return;
                }
                mirror.lock().unwrap_or_else(PoisonError::into_inner).mark_stale(&why);
                notify(Notice::Stale { detail: why });
            }
            Err(why) => {
                lock(&connection.control).take();
                lock(&connection.input).take();
                lock(&connection.connecting_input).take();
                // A snapshot delivered on this connection counts, though the connect then failed:
                // the daemon can end between sending its state and the subscribe's answer
                // arriving, and a mirror holding its panes is a stale picture, not no picture.
                let held_a_session = connected_before || lock(&connection.first_snapshot).received;
                let mut held = mirror.lock().unwrap_or_else(PoisonError::into_inner);
                if held_a_session {
                    held.mark_stale(&why);
                } else {
                    held.mark_disconnected(&why);
                }
                drop(held);
                notify(Notice::Stale { detail: why });
            }
        }
        let retry = attempts.failed();
        if retry.report {
            log::warn(
                "daemon.follow.failing",
                fields! {
                    "daemon" => following.daemon.clone(),
                    "attempts" => retry.attempt,
                    "impact" => "this daemon's panes show what they last showed, and requests to \
                                 it fail until it answers again",
                    "check" => "whether the daemon is running (its log beside its socket), and \
                                for a remote one whether the ssh connection is up",
                },
            );
        }
        sleep_unless_stopping(connection, Duration::from_nanos(retry.after));
    }
}

/// Opens the connections, and returns once the daemon is followed.
fn connect(
    following: &Following,
    connection: &Arc<Connection>,
    mirror: &Arc<Mutex<Mirror>>,
    notify: &Notify,
    log_position: &Arc<Mutex<LogPosition>>,
    reconnecting: bool,
    overlays: Option<&OverlayNotify>,
) -> Result<(), String> {
    let deliver =
        delivery(following, connection, mirror, notify, log_position, reconnecting, overlays);
    let control = Arc::new(
        Control::open(&following.socket, &following.client, deliver)
            .map_err(|error| format!("could not open a control connection: {error}"))?,
    );
    let welcome = control.welcome();
    let instance = welcome.instance;
    let speaks = welcome.protocol.unwrap_or_default();
    if speaks.minor < PANE_KINDS {
        let detail = format!(
            "The daemon {} speaks protocol {speaks}. The window requires protocol {}.{PANE_KINDS} \
             to identify pane kinds. Update Zeno on that machine.",
            following.daemon,
            proto::version::PROTOCOL.major,
        );
        lock(&connection.first_snapshot).unsupported = Some(detail.clone());
        connection.snapshot_arrived.notify_all();
        return Err(detail);
    }
    // Ready before the snapshot publishes, but not usable until old process input is canceled.
    *lock(&connection.connecting_input) = Some(open_input(following, connection, notify)?);
    *lock(&connection.connecting) = Some(Arc::clone(&control));
    if connection.stopping.load(Ordering::Relaxed) {
        return Err("this window stopped following the daemon".to_string());
    }

    // The human is homed on the machine the app runs on, so a window attends only the daemon
    // there (MIP-4, sections 10 and 11; Fencil: messaging-human-participant-and-home).
    let subscribed = control
        .subscribe_with_overlays(!following.remote, following.runs_core_actions, overlays.is_some())
        .wait(following.patience);
    // Published by the snapshot's delivery, unless the subscribe failed.
    lock(&connection.connecting).take();
    let subscribed =
        subscribed.map_err(|why| format!("the daemon did not answer a subscribe: {why}"))?;
    if !matches!(subscribed.detail, Some(answer::Detail::Snapshot(_))) {
        return Err(format!(
            "the daemon answered a subscribe without its state ({})",
            subscribed.reason
        ));
    }

    // After the snapshot, so the run's log reads connect, state, then the daemon's side. A
    // daemon run this window has not followed before is followed from as far back as it holds.
    let after = {
        let mut position = lock(log_position);
        if position.instance != instance {
            position.instance = instance;
            position.last = None;
        }
        position.last
    };
    let followed = control.follow_log(after).wait(following.patience);
    if let Ok(proto::Answer { detail: Some(answer::Detail::Followed(followed)), .. }) = &followed
        && let Some(after) = after
        && followed.oldest > after + 1
    {
        log::warn(
            "daemon.log.gap",
            fields! {
                "daemon" => following.daemon.clone(),
                "wanted_from" => after + 1,
                "oldest_held" => followed.oldest,
                "impact" => "the daemon's records between these two are not in this run's log",
                "check" => "the daemon's own log file beside its socket, which has them",
            },
        );
    }

    {
        // Under the hold's lock, so that a hold released meanwhile is seen here. A release that
        // lands once the snapshot has published this connection configures it too, and the
        // daemon taking the same settings twice costs it nothing.
        let handing_over = lock(&connection.handing_over);
        if *handing_over == Some(instance) {
            log::info(
                "daemon.configuration_held",
                fields! {
                    "daemon" => following.daemon.clone(),
                    "instance" => instance,
                    "detail" => "it is to hand its panes to this build's daemon, which is \
                                 configured instead",
                },
            );
        } else {
            send_configuration(&following.daemon, following.remote, connection, &control);
        }
    }
    send_presence(connection, &control);
    if let Some(panes) = lock(&connection.panes_on_screen).as_ref() {
        send_panes_on_screen(&control, panes);
    }

    log::info(
        "daemon.followed",
        fields! {
            "daemon" => following.daemon.clone(),
            "instance" => instance,
            "daemon_pid" => control.welcome().pid,
            "version" => control.welcome().daemon_version.clone(),
        },
    );
    Ok(())
}

fn canvas_event(canvas: proto::CanvasEvent) -> Option<Notice> {
    let event = canvas.event?;
    Some(Notice::CanvasEvent {
        pane: PaneId::new(&event.pane),
        revision: canvas.revision,
        name: event.name,
        data_json: event.data_json,
    })
}

/// What an event from a daemon is worth telling, having applied it to the mirror.
fn notices(event: proto::Event, remote: bool, mirror: &Mutex<Mirror>) -> Vec<Notice> {
    if let Some(proto::event::Event::CopiesChanged(changed)) = event.event {
        return if remote { Vec::new() } else { vec![Notice::CopiesChanged(changed.copies)] };
    }
    match convert::event(event) {
        None => Vec::new(),
        Some(BackendEvent::HumanNotice { .. }) if remote => Vec::new(),
        Some(event) => mirror
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .apply(event)
            .into_iter()
            .map(Notice::Changed)
            .collect(),
    }
}

/// What the control connection's reader does with each thing the daemon says.
fn delivery(
    following: &Following,
    connection: &Arc<Connection>,
    mirror: &Arc<Mutex<Mirror>>,
    notify: &Notify,
    log_position: &Arc<Mutex<LogPosition>>,
    reconnecting: bool,
    overlays: Option<&OverlayNotify>,
) -> impl FnMut(Delivered, &Requests) + Send + 'static {
    let mirror = Arc::clone(mirror);
    let notify = Arc::clone(notify);
    let overlays = overlays.cloned();
    // The run the overlay stream belongs to: this connection's, from its snapshot.
    let mut overlay_instance = 0;
    let log_position = Arc::clone(log_position);
    let daemon = following.daemon.clone();
    let remote = following.remote;
    let runs_core_actions = following.runs_core_actions;
    let connection = Arc::clone(connection);
    let generation = connection.generation.load(Ordering::Relaxed);
    let mut reconnected = reconnecting;
    let mut log_is_live = false;
    // The human is homed on the machine the app runs on, so only the daemon here says what
    // waits for the human (MIP-4, section 10; Fencil: messaging-human-participant-and-home). One
    // over ssh that no link has dialed yet still has
    // a human of its own, and hearing it would raise a second banner.
    move |delivered, requests| match delivered {
        Delivered::Subscribed(snapshot) => {
            let instance = snapshot.instance;
            overlay_instance = instance;
            let restarted = convert::restarted(&snapshot);
            let (mut snapshot, unreadable) = convert::snapshot(*snapshot);
            if remote {
                snapshot.human.clear();
            }
            let changes = mirror.lock().unwrap_or_else(PoisonError::into_inner).bootstrap(snapshot);
            // Published here, between the snapshot and the notice: a request made before it is
            // refused as not connected, where it could be answered while the mirror still held
            // the picture from before, and one made in answer to the notice finds it connected.
            let mut input = lock(&connection.input);
            if connection.generation.load(Ordering::Relaxed) == generation {
                // Not recorded by a replaced reader, which tells nobody: the next one's snapshot
                // would be of a run already on record, and so no news.
                let before = lock(&log_position).snapshot_instance.replace(instance);
                if restarted && before.is_some_and(|before| before != instance) {
                    connection.input_waits_for.store(generation, Ordering::Release);
                    notify(Notice::ProcessesReplaced { generation });
                }
                if let Some(control) = lock(&connection.connecting).take() {
                    if let Some(connecting) = lock(&connection.connecting_input).take() {
                        *input = Some(connecting);
                    }
                    *lock(&connection.last_protocol) = control.welcome().protocol;
                    *lock(&connection.control) = Some(control);
                }
            }
            drop(input);
            if overlays.is_some() && requests.receives_overlays() {
                let foreground = lock(&connection.overlay_foreground);
                drop(requests.follow_overlays(*foreground));
            }
            notify(Notice::Bootstrapped { changes, unreadable });
            if std::mem::take(&mut reconnected) {
                notify(Notice::Reconnected);
            }
            *lock(&connection.first_snapshot) = FirstSnapshot { received: true, unsupported: None };
            connection.snapshot_arrived.notify_all();
        }
        Delivered::Event(event) => {
            for notice in notices(*event, remote, &mirror) {
                notify(notice);
            }
        }
        // The snapshot that answers says where things stand, and arrives as `Subscribed`.
        Delivered::Gap { .. } => {
            drop(requests.subscribe_with_overlays(!remote, runs_core_actions, overlays.is_some()));
        }
        Delivered::RunCoreAction(asked) => notify(Notice::RunCoreAction(asked)),
        Delivered::TakeCanvasScreenshot(asked) => notify(Notice::TakeCanvasScreenshot(asked)),
        Delivered::ScrollCanvas(asked) => notify(Notice::ScrollCanvas(asked)),
        Delivered::TakeWindowScreenshot(asked) => notify(Notice::TakeWindowScreenshot(asked)),
        Delivered::WindowAsked(asked) => notify(Notice::WindowAsked(asked)),
        Delivered::PaneQuestion(asked) => notify(Notice::PaneQuestion(asked)),
        Delivered::PaneQuestionWithdrawn(id) => notify(Notice::PaneQuestionWithdrawn(id)),
        Delivered::Overlays(stream) => {
            if let Some(overlays) = &overlays {
                overlays(overlay_instance, *stream);
            }
        }
        Delivered::OverlayFeedback(_) => {}
        Delivered::CanvasEvent(canvas) => {
            if let Some(event) = canvas_event(canvas) {
                notify(event);
            }
        }
        // The answer comes after the retained records offered by this follow request.
        Delivered::LogFollowed => log_is_live = true,
        Delivered::Log(line) => {
            let received = remote.then(monotonic_now);
            if log_is_live
                && let Some(received_ns) = received
                && let Some(daemon_mono_ns) = log::record_mono_ns(&line.line)
                && connection.generation.load(Ordering::Relaxed) == generation
            {
                notify(Notice::RemoteLog(RemoteLogTime {
                    daemon_mono_ns,
                    received_ns,
                    receiver_awake_ns: clock::awake_monotonic_now(),
                }));
            }
            log::relay(&line.line, &daemon, received);
            lock(&log_position).last = Some(line.number);
        }
        // How the follower learns to reconnect.
        Delivered::Ended(why) => connection.end(generation, why),
    }
}

/// Keeps a followed daemon's input open until the connection ends, and returns why it did.
fn hold(
    following: &Following,
    connection: &Arc<Connection>,
    mirror: &Mutex<Mirror>,
    notify: &Notify,
) -> String {
    let mut reported = Instant::now();
    let mut measured = reported;
    loop {
        let now = Instant::now();
        if now >= reported + presence::HEARTBEAT {
            reported = now;
            if let Some(control) = connection.control() {
                send_presence(connection, &control);
            }
        }
        let measuring = lock(&connection.measuring).filter(|_| following.remote);
        if let Some(measuring) = measuring.filter(|measuring| now >= measured + measuring.every) {
            measured = now;
            measure_once(connection, measuring.within, notify);
        }
        let mut next = reported + presence::HEARTBEAT;
        if let Some(measuring) = measuring {
            next = next.min(measured + measuring.every);
        }
        match wait_for_end(connection, next.saturating_duration_since(now)) {
            Woke::Ended(why) => return why,
            Woke::Elapsed => {}
            Woke::InputClosed => match reopen_input(following, connection, mirror, notify) {
                Ok(input) => {
                    *lock(&connection.input) = Some(input);
                    log::info(
                        "daemon.input.reopened",
                        fields! { "daemon" => following.daemon.clone() },
                    );
                }
                // A daemon that takes a control connection and no input one is not usable, so
                // the whole connection is made again.
                Err(why) => return why,
            },
        }
    }
}

enum Woke {
    Ended(String),
    InputClosed,
    /// The wait is over, or something changed what to wait for.
    Elapsed,
}

/// Times one request, on a thread of its own so that a slow answer holds up neither the daemon's
/// input nor noticing that the connection ended.
fn measure_once(connection: &Arc<Connection>, within: Duration, notify: &Notify) {
    let Some(control) = connection.control() else { return };
    let notify = Arc::clone(notify);
    let sent = Instant::now();
    let answer = control.seen(Vec::new());
    let waiting =
        std::thread::Builder::new().name("zeno-round-trip".to_string()).spawn(move || {
            match answer.poll(within) {
                Some(Ok(_)) => notify(Notice::RoundTrip(Some(sent.elapsed()))),
                None => notify(Notice::RoundTrip(None)),
                // The connection ended, which is told as that.
                Some(Err(_)) => {}
            }
        });
    if let Err(error) = waiting {
        log::warn(
            "daemon.round_trip.unmeasured",
            fields! {
                "error" => error.to_string(),
                "impact" => "a slow connection to this daemon's machine is noticed later",
                "check" => "whether this process has run out of threads",
            },
        );
    }
}

fn wait_for_end(connection: &Connection, wait: Duration) -> Woke {
    let woke = |ended: &mut Option<String>| {
        if let Some(why) = ended.take() {
            return Some(Woke::Ended(why));
        }
        connection.input_closed.swap(false, Ordering::Relaxed).then_some(Woke::InputClosed)
    };
    let mut ended = lock(&connection.ended);
    if let Some(woke) = woke(&mut ended) {
        return woke;
    }
    let (mut ended, _) =
        connection.wake.wait_timeout(ended, wait).unwrap_or_else(PoisonError::into_inner);
    woke(&mut ended).unwrap_or(Woke::Elapsed)
}

/// Reports the person at the desk on `control`, for a daemon this window attends that keeps
/// their presence; nothing for any other.
fn send_presence(connection: &Connection, control: &Control) {
    let Some(source) = lock(&connection.presence).clone() else { return };
    if !speaks_attention(control) {
        return;
    }
    let report = (source.0)();
    drop(control.report_presence(proto::ReportPresence {
        in_front: report.in_front,
        last_input_at_ms: report.last_input_at_ms,
        lasts_ms: u64::try_from(presence::LASTS.as_millis()).unwrap_or(u64::MAX),
    }));
}

/// An older daemon refuses the request, so it is sent nothing.
fn send_panes_on_screen(control: &Control, panes: &BTreeSet<String>) {
    let speaks = control.welcome().protocol.unwrap_or_default();
    if speaks.minor >= zeno_daemon_proto::version::PANES_ON_SCREEN {
        drop(control.panes_on_screen(panes.iter().cloned().collect()));
    }
}

/// Whether the daemon keeps what waits on the human and their presence. An older one refuses
/// both requests, so nothing is sent it.
fn speaks_attention(control: &Control) -> bool {
    let speaks = control.welcome().protocol.unwrap_or_default();
    speaks.minor >= zeno_daemon_proto::version::ATTENTION
}

fn sleep_unless_stopping(connection: &Connection, wait: Duration) {
    let ended = lock(&connection.ended);
    let _ = connection.wake.wait_timeout_while(ended, wait, |_| {
        !connection.stopping.load(Ordering::Relaxed)
            && !connection.retry_now.swap(false, Ordering::Relaxed)
    });
}

/// Whether the daemon that sent `welcome` is sent the plugins in the config. A daemon from before
/// plugins would refuse them. One older than this app is left with the plugins it runs: the
/// config's may be written for a Lua API it lacks, and a push makes it load its own built-in
/// plugins again, from an install an upgrade may have replaced with the next version's. Zeno
/// asks it to hand over to this app's daemon, which is sent them.
pub(crate) fn takes_plugins(welcome: &zeno_daemon_proto::Welcome) -> bool {
    let minor = welcome.protocol.unwrap_or_default().minor;
    let older = crate::handover::age(&welcome.daemon_version) == crate::handover::Age::Older;
    if older && minor >= zeno_daemon_proto::version::PLUGINS {
        log::info(
            "daemon.plugins.not_pushed",
            fields! {
                "running" => welcome.daemon_version.clone(),
                "ours" => crate::handover::OURS,
                "impact" => "the daemon keeps the plugins it runs; plugins in the config and \
                             changes to them reach its panes once it hands over to this \
                             Zeno's daemon",
            },
        );
    }
    minor >= zeno_daemon_proto::version::PLUGINS && !older
}

/// Sends `callsigns` to a daemon that takes them. An older one would refuse the setting every
/// time, so it is left drawing from its own built-in words, which is logged when the config asks
/// for others.
fn send_callsign_pool(
    control: &Control,
    callsigns: &CallsignSettings,
    daemon: &str,
) -> Option<Pending> {
    let minor = control.welcome().protocol.unwrap_or_default().minor;
    if minor >= proto::version::CALLSIGN_POOL {
        return Some(control.set_callsign_pool(callsigns));
    }
    if *callsigns != CallsignSettings::default() {
        log::warn(
            "daemon.callsigns.not_pushed",
            fields! {
                "daemon" => daemon,
                "impact" => "this daemon is too old for [callsigns] in config.toml, so its new \
                             panes are drawn from its built-in words",
                "check" => "update Zeno on this daemon's machine",
            },
        );
    }
    None
}

/// Sends each setting that differs from `previous`, or every one when there is none, and hands
/// back the answers on their way. They are not waited for here: the next change reads them
/// ([`Connection::settings_sent`]).
fn send_settings(
    control: &Control,
    previous: Option<&DaemonSettings>,
    settings: &DaemonSettings,
    daemon: &str,
    remote: bool,
    reload_plugins: bool,
) -> (Vec<Pending>, Option<Pending>) {
    let mut sent = Vec::new();
    let mut plugins = None;
    if previous.is_none_or(|previous| previous.shell != settings.shell) {
        sent.push(control.set_shell(convert::shell(settings)));
    }
    if previous.is_none_or(|previous| previous.scrollback_bytes != settings.scrollback_bytes) {
        sent.push(control.set_scrollback(settings.scrollback_bytes));
    }
    if previous.is_none_or(|previous| previous.palette != settings.palette)
        && let Some(palette) = &settings.palette
    {
        sent.push(control.set_palette(convert::palette(palette)));
    }
    if previous.is_none_or(|previous| previous.cursor != settings.cursor) {
        sent.push(control.set_cursor(convert::cursor(settings)));
    }
    if previous.is_none_or(|previous| previous.clipboard_write != settings.clipboard_write) {
        sent.push(control.set_clipboard_write(settings.clipboard_write.allowed()));
    }
    if previous.is_none_or(|previous| {
        previous.scroll_multiplier.to_bits() != settings.scroll_multiplier.to_bits()
    }) {
        sent.push(control.set_scroll_multiplier(settings.scroll_multiplier));
    }
    if previous.is_none_or(|previous| previous.name_sessions != settings.name_sessions) {
        sent.push(control.set_name_sessions(settings.name_sessions));
    }
    if previous.is_none_or(|previous| previous.resume_agents != settings.resume_agents) {
        sent.push(control.set_resume_agents(settings.resume_agents));
    }
    let minor = control.welcome().protocol.unwrap_or_default().minor;
    if minor >= proto::version::OPEN_URLS_POLICY
        && previous.is_none_or(|previous| previous.open_urls != settings.open_urls)
    {
        sent.push(control.set_open_urls(settings.open_urls.allowed()));
    }
    if previous.is_none_or(|previous| previous.callsigns != settings.callsigns) {
        sent.extend(send_callsign_pool(control, &settings.callsigns, daemon));
    }
    if (reload_plugins
        || previous.is_none_or(|previous| {
            previous.plugin_settings != settings.plugin_settings
                || previous.plugin_code != settings.plugin_code
                || previous.link_rules_generation != settings.link_rules_generation
        }))
        && takes_plugins(control.welcome())
    {
        let generation = if remote { "" } else { &settings.link_rules_generation };
        let (pushed, report) = control.set_plugins(
            &settings.plugin_code,
            &settings.plugin_settings,
            generation,
            reload_plugins,
        );
        sent.push(pushed);
        plugins = report;
    }
    if let Some(schedules) = &settings.config_schedules {
        if minor >= proto::version::CONFIG_SCHEDULES {
            sent.push(control.set_config_schedules(schedules, daemon, remote));
        } else if previous.is_none_or(|before| before.config_schedules.as_ref() != Some(schedules))
            && let proto::session_request::Request::SetConfigSchedules(set) =
                crate::config::set_schedules(schedules, daemon, remote)
            && !set.schedules.is_empty()
        {
            log::warn(
                "daemon.config_schedules.not_pushed",
                fields! {
                    "daemon" => daemon,
                    "impact" => "this daemon is too old to run schedules from config.toml",
                    "check" => "update Zeno on this daemon's machine",
                },
            );
        }
    }
    if previous.is_none_or(|previous| previous.human_name != settings.human_name) {
        sent.push(control.set_human_name(human_name(settings)));
    }
    // An older daemon remembers no closed pane, and would refuse the setting every time.
    let remembers = minor >= zeno_daemon_proto::version::REOPENS_PANES;
    if remembers
        && previous
            .is_none_or(|previous| previous.reopen_closed_minutes != settings.reopen_closed_minutes)
    {
        sent.push(control.set_reopen_closed(settings.reopen_closed_minutes));
    }
    // An older daemon saves no scrollback, and would refuse the setting every time.
    if minor >= zeno_daemon_proto::version::PERSISTS_SCROLLBACK
        && previous
            .is_none_or(|previous| previous.persist_scrollback != settings.persist_scrollback)
    {
        sent.push(control.set_persist_scrollback(settings.persist_scrollback));
    }
    // An older daemon records nothing, and would refuse the setting every time.
    if minor >= zeno_daemon_proto::version::TELEMETRY
        && previous.is_none_or(|previous| previous.telemetry != settings.telemetry)
    {
        sent.push(control.set_telemetry(settings.telemetry));
    }
    (sent, plugins)
}

/// What messages call the human: the file's name for them, or else the login name of whoever
/// runs this app (MIP-4, section 10). Sent to a daemon on another machine too, since the human
/// it shows is this machine's.
fn human_name(settings: &DaemonSettings) -> Option<String> {
    settings.human_name.clone().or_else(|| {
        ["USER", "LOGNAME"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|login| !login.is_empty()))
    })
}

/// Whether the daemon has taken a setting sent earlier: it answered, and did not refuse. One not
/// answered yet counts as not taken, because sending it again costs only an `ALREADY_SO`.
fn taken(sent: &Pending) -> bool {
    matches!(
        sent.poll(Duration::ZERO),
        Some(Ok(answer)) if answer.outcome() != proto::Outcome::Refused
    )
}

/// The directory this app keeps its commands in (`ship_harnesses_beside`).
static COMMANDS: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Says which directory holds the `zeno` this app carries. The harness directories the app
/// ships are beside that CLI, as its adapters are, and their manifests go to every daemon it
/// follows: a daemon reads its own, and these reach one older than the app. Looked up at each
/// send, since the app points the link at its own CLI as it starts.
pub fn ship_harnesses_beside(commands: Option<PathBuf>) {
    *COMMANDS.lock().unwrap_or_else(PoisonError::into_inner) = commands;
}

/// The detection manifests of the harness directories this app ships, each under its agent's id.
fn app_manifests() -> Vec<proto::Manifest> {
    let commands = COMMANDS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let cli = commands.and_then(|commands| commands.join("zeno").canonicalize().ok());
    let directories = cli
        .map(|cli| zeno_core::harnesses::extras_beside(&cli).join("harnesses"))
        .map(|directory| zeno_detect::Manifests::shipped_sources(&directory))
        .unwrap_or_default();
    directories.into_iter().map(|(agent, toml)| proto::Manifest { agent, toml }).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeno_harness::requests::{create, in_new_tab, make, read_text, until_text};
    use zeno_harness::{Daemon, until};

    #[test]
    fn plugins_go_to_a_daemon_with_them_unless_it_is_older_than_this_app() {
        let welcome = |version: &str, minor| zeno_daemon_proto::Welcome {
            daemon_version: version.to_string(),
            protocol: Some(zeno_daemon_proto::Version { major: 1, minor }),
            ..Default::default()
        };
        let plugins = zeno_daemon_proto::version::PLUGINS;
        assert!(takes_plugins(&welcome(crate::handover::OURS, plugins)));
        assert!(takes_plugins(&welcome("999.0.0", plugins)));
        assert!(!takes_plugins(&welcome("0.0.1", plugins)), "an older daemon keeps its own");
        assert!(!takes_plugins(&welcome(crate::handover::OURS, plugins - 1)), "none to run");
    }

    /// Each connection has a reader, and one that was replaced may still be handling its snapshot
    /// when the next one's arrives.
    #[test]
    fn a_restart_first_heard_on_a_replaced_connection_is_told_by_the_next() {
        let following = Following {
            socket: PathBuf::new(),
            client: "test".to_string(),
            daemon: "local".to_string(),
            remote: false,
            runs_core_actions: false,
            patience: zeno_harness::PATIENCE,
            handing_over: None,
        };
        let connection = Arc::new(Connection::default());
        let mirror = Arc::new(Mutex::new(Mirror::new()));
        let log_position = Arc::new(Mutex::new(LogPosition::default()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let notify: Notify = {
            let notices = Arc::clone(&notices);
            Arc::new(move |notice| lock(&notices).push(notice))
        };
        let reader = || {
            connection.replace();
            let mut deliver =
                delivery(&following, &connection, &mirror, &notify, &log_position, false, None);
            move |instance, restored_from_file| {
                let snapshot =
                    proto::Snapshot { instance, restored_from_file, ..Default::default() };
                deliver(Delivered::Subscribed(Box::new(snapshot)), &Requests::to_nobody());
            }
        };
        let replacements = || -> Vec<u64> {
            lock(&notices)
                .iter()
                .filter_map(|notice| match notice {
                    Notice::ProcessesReplaced { generation } => Some(*generation),
                    _ => None,
                })
                .collect()
        };

        let mut first = reader();
        first(1, false);
        let mut replaced = reader();
        let mut current = reader();
        replaced(2, true);
        assert_eq!(replacements(), [0; 0], "a replaced connection told of the restart");
        current(2, true);

        assert_eq!(replacements(), [3], "nobody was told that the daemon restarted");
        assert_eq!(connection.input_waits_for.load(Ordering::Relaxed), 3);
    }

    /// A daemon that takes over serves before the one it replaces is gone, so input can be opened to
    /// it while the control connection is still the old daemon's.
    #[test]
    fn input_opens_to_a_new_daemon_only_with_the_keys_its_types_take() {
        let snapshot = |keys: &[&str]| proto::Snapshot {
            panes: vec![proto::Pane {
                pane: "p1".into(),
                type_keys: keys.iter().map(ToString::to_string).collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut mirror = Mirror::new();
        assert!(takes_the_same_keys(&snapshot(&[]), &mirror), "a pane not heard of takes none");
        assert!(!takes_the_same_keys(&snapshot(&["cmd+j"]), &mirror));
        mirror.bootstrap(convert::snapshot(snapshot(&["cmd+j"])).0);
        assert!(takes_the_same_keys(&snapshot(&["cmd+j"]), &mirror));
        assert!(!takes_the_same_keys(&snapshot(&["cmd+k"]), &mirror));
        assert!(!takes_the_same_keys(&snapshot(&[]), &mirror));
    }

    /// The daemon closes an input connection it cannot read and expects the client to open
    /// another; until one opens, every pane on the daemon ignores the keyboard.
    #[test]
    fn input_the_daemon_closed_is_opened_again() {
        let daemon = Daemon::start_built();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        until_text(&mut control, "p1", "$");
        let follower = Follower::start(
            Following {
                socket: daemon.socket_path().to_path_buf(),
                client: "test".to_string(),
                daemon: "local".to_string(),
                remote: false,
                runs_core_actions: false,
                patience: zeno_harness::PATIENCE,
                handing_over: None,
            },
            Arc::new(Mutex::new(Mirror::new())),
            Arc::new(|_| {}),
        )
        .unwrap();
        let connection = follower.connection();
        connection.wait_for_snapshot(zeno_harness::PATIENCE).unwrap();
        until("the input connection to open", || lock(&connection.input).is_some(), ());

        lock(&connection.input).as_ref().unwrap().break_underneath();
        let typed = |text: &str| proto::InputEvent {
            sent_at_ns: None,
            pane: "p1".into(),
            input: Some(proto::input_event::Input::Send(proto::input_event::Send {
                text: text.into(),
                enter: true,
                ..Default::default()
            })),
        };
        // Typed until it shows, as a person would: what went before the writer found the
        // break is lost with the connection it was queued on.
        until(
            "typing to reach the pane again",
            || {
                let _ = connection.send_input(typed("echo REOPENED"));
                read_text(&mut control, "p1", 0, 0).text.contains("REOPENED\n")
            },
            (),
        );
    }
}
