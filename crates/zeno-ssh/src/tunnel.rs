use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{clock, log, poison};
use zeno_core::fields;
use zeno_core::reconnect::Attempts;

use crate::remote::{Remote, client_arguments, master_client_arguments, quoted};
use crate::route::{Interfaces, Rerouting, Routes, SystemRoutes};
use crate::wake::{SleepClock, SystemClock, WakeDetector};

/// One bounded SSH-layer liveness check over an existing master. A trait, so a test can stage a
/// dead or healthy link without waiting on a real network.
pub trait Probe: Send + Sync {
    fn check(&self, forward: &Forward, stopping: &AtomicBool) -> Result<(), String>;
}

/// Runs `true` over the existing master via `-S`, bounded by [`PROBE_WITHIN`].
///
/// Exercises only the SSH connection and remote shell, never the forwarded daemon socket, so a
/// slow or busy remote daemon cannot fail the probe (Fencil `ssh-latency-split`).
#[derive(Debug, Clone, Copy)]
pub struct MasterProbe;

impl Probe for MasterProbe {
    fn check(&self, forward: &Forward, stopping: &AtomicBool) -> Result<(), String> {
        let mut arguments = through_master(forward);
        arguments.push("true".to_string());
        asked(&arguments, PROBE_WITHIN, stopping).map(drop)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Authentication,
    HostKey,
    Unreachable,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    pub detail: String,
}

impl Failure {
    fn new(detail: String) -> Failure {
        let kind = if detail.contains("Host key verification failed") {
            FailureKind::HostKey
        } else if detail.contains("Permission denied (")
            || detail.contains("Too many authentication failures")
        {
            FailureKind::Authentication
        } else {
            FailureKind::Unreachable
        };
        Failure { kind, detail }
    }

    pub fn is_lasting(&self) -> bool {
        self.kind != FailureKind::Unreachable
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// What a tunnel says about itself, to whoever is holding it.
///
/// Two states and not three, because they are the two a person can act on. Every drop and
/// every retry in between goes to the run log, which is where a sequence belongs; what reaches
/// the window is whether this machine is worth waiting for.
#[derive(Debug, Clone)]
pub enum State {
    /// It has been down long enough to be worth telling somebody, and here is what to say.
    Unreachable { detail: String },

    /// A login refusal stays in force until the owner asks for another connection.
    Refused(Failure),

    /// It is up and has held long enough to count, so anything said about it can be taken
    /// back.
    Reachable,
}

/// How a tunnel reports itself. Runs on the supervising thread.
///
/// A callback rather than a problem raised from here, because this crate is transport and
/// knows nothing about windows, rosters or daemons - and the sentence it hands over is about a
/// host, which is the one thing it does know.
pub type Report = Arc<dyn Fn(State) + Send + Sync>;

/// What one master forwards, and how it is reached.
#[derive(Debug, Clone)]
pub struct Forward {
    /// An ssh destination, spelled however ssh accepts it: a host, `user@host`, or an alias
    /// out of the user's own config.
    pub host: String,
    /// Handed to ssh verbatim, after Zeno's own options. Connection details belong in
    /// `~/.ssh/config`; this is the escape hatch for what a host alias cannot cover.
    pub options: Vec<String>,
    /// Where the master's control socket goes, so that a command on the far machine ([`Remote`])
    /// can run through this connection rather than opening one of its own.
    pub control_path: String,
    /// The path on this machine that will answer as though it were the daemon's own.
    pub local_socket: String,
    /// The daemon's socket, over there.
    pub remote_socket: String,
    /// A socket on this machine to answer on the far one as well, for as long as this master
    /// lives. Absent when nothing here is to be reachable from over there.
    pub reverse: Option<Reverse>,
}

/// A socket here, made to answer at a path over there: the other direction from [`Forward`]'s
/// own.
#[derive(Debug, Clone)]
pub struct Reverse {
    /// Where it answers on the far machine. Absolute, and in a directory that is made if it is
    /// missing.
    pub remote_path: String,
    /// The socket on this machine a connection over there reaches.
    pub local_path: String,
}

/// A window's reverse forward on a master owned by another process.
#[derive(Debug)]
pub struct WindowForward {
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WindowForward {
    pub fn start(forward: Forward) -> WindowForward {
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let mut master = control_identity(&forward.control_path);
        // Without a control file the forward cannot be asked for; the watch below asks once one
        // appears.
        if master.is_some() {
            forward_back(&forward);
        }
        let worker = std::thread::spawn(move || {
            while sleep_unless_stopping(STOP_CHECK, &stop) {
                let next = control_identity(&forward.control_path);
                if next != master {
                    master = next;
                    if master.is_some() {
                        forward_back(&forward);
                    }
                }
            }
            take_back(&forward);
        });
        WindowForward { stopping, worker: Some(worker) }
    }
}

impl Drop for WindowForward {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MasterIdentity(u64, u64, i64, i64);

pub(crate) fn control_identity(path: &str) -> Option<MasterIdentity> {
    let file = std::fs::metadata(path).ok()?;
    Some(MasterIdentity(file.dev(), file.ino(), file.ctime(), file.ctime_nsec()))
}

/// The longest a unix socket path can be, near enough.
///
/// `sockaddr_un.sun_path` is 104 bytes on macOS and 108 on Linux, and the shorter one is what
/// has to fit. Checked here rather than discovered at connect time, because the failure is an
/// `EINVAL` from a bind nobody can trace back to a name in a config file.
pub(crate) const SUN_PATH_LIMIT: usize = 100;

/// What ssh is told, before whatever the user adds.
///
/// Zeno's own options come first, and ssh takes the first value it is given for any
/// setting, so these are not overridable. That is deliberate: they are what make a broken
/// tunnel fail loudly instead of hanging a window, and the escape hatch exists for
/// connection details rather than for how Zeno supervises its own child.
pub fn master_arguments(forward: &Forward) -> Vec<String> {
    let mut arguments: Vec<String> = vec![
        // Forward and wait. There is no remote command: the socket is the whole point.
        "-N".to_string(),
        // The master, so that every pane's bridge rides this one connection instead of
        // authenticating again. Fifteen panes on a devenv is fifteen `ssh` invocations
        // otherwise, each paying a full handshake.
        "-M".to_string(),
        "-S".to_string(),
        forward.control_path.clone(),
        "-L".to_string(),
        format!("{}:{}", forward.local_socket, forward.remote_socket),
        // A GUI app has no terminal to prompt on, so a connection that wants a password must
        // fail rather than wait for an answer that cannot arrive.
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        // Without this a failed forward leaves ssh connected and the local socket absent, so
        // every request fails with "no such file" and nothing says why.
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        // How a dropped VPN gets noticed rather than black-holed. A TCP connection nobody
        // reset stays open forever, and the pane channels riding it would sit silent while
        // the window claimed to be connected.
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
        // Whether the child Zeno spawned is the connection at all. `ControlPersist` is a
        // common thing to have in a personal ssh config, and with it set `ssh -N -M` forks
        // into the background once it has authenticated - so the process Zeno holds a
        // handle to has already exited while a different one carries the forward. A
        // supervisor watching that handle called a working connection down 31 times in
        // thirteen minutes, and a quit left eighteen authenticated connections behind
        // (kan a_2J1KZ9FbM, a_2J1KYPWhZ). A foreground master avoids that fork and lets
        // the supervisor skip probing the local forward while its child is still alive.
        "-o".to_string(),
        "ControlPersist=no".to_string(),
    ];
    arguments.extend(forward.options.iter().cloned());
    arguments.push(forward.host.clone());
    arguments
}

/// What ssh is told to add a [`Reverse`] to a master that is already running.
///
/// Asked of the master through its control path rather than given to it at the start, because
/// the master runs with `ExitOnForwardFailure`. A far path it could not bind - a file left there,
/// an sshd that allows no socket forwarding - would otherwise take the whole connection down, and
/// every pane on that machine with it, over something the panes do not need to be drawn.
pub fn reverse_arguments(forward: &Forward, reverse: &Reverse) -> Vec<String> {
    vec![
        "-O".to_string(),
        "forward".to_string(),
        "-R".to_string(),
        format!("{}:{}", reverse.remote_path, reverse.local_path),
        "-S".to_string(),
        forward.control_path.clone(),
        forward.host.clone(),
    ]
}

/// A live ssh master, and the local path it forwards.
///
/// Dropping it takes the connection down, which takes every pane channel riding it down too -
/// so it is held for exactly as long as the daemon is attached.
#[derive(Debug)]
pub struct Tunnel {
    forward: Forward,
    child: Arc<Mutex<Master>>,
    /// As the supervisor last read them.
    interfaces: Arc<Mutex<Option<Interfaces>>>,
    stopping: Arc<AtomicBool>,
    check_forward: Arc<AtomicBool>,
    supervisor: Option<JoinHandle<()>>,
}

impl Tunnel {
    /// How long to wait for the forwarded socket to appear before giving up.
    ///
    /// Long enough for a handshake over a slow link, short enough that a window does not sit
    /// blank while somebody wonders whether it is broken.
    const READY_TIMEOUT: Duration = Duration::from_secs(20);

    /// Opens the connection and waits for the socket to exist.
    ///
    /// Waited for rather than assumed, because everything above takes the path on trust: a
    /// caller handed a path before ssh has bound it would report a daemon that is not running
    /// when the truth is a handshake that had not finished.
    ///
    /// What is *not* verified here is that anything answers on the far end. That is the
    /// adapter's first request, and it already says what a silent daemon means - checking it
    /// here would put the daemon's vocabulary in a crate that has none.
    pub fn open(forward: Forward, report: Report) -> Result<Tunnel, String> {
        Self::open_until(forward, report, &AtomicBool::new(false)).map_err(|why| why.detail)
    }

    pub fn open_until(
        forward: Forward,
        report: Report,
        cancel: &AtomicBool,
    ) -> Result<Tunnel, Failure> {
        Self::open_routed(forward, report, cancel, Arc::new(SystemRoutes))
    }

    /// [`Tunnel::open_until`], on a machine whose routes are `routes`.
    pub fn open_routed(
        forward: Forward,
        report: Report,
        cancel: &AtomicBool,
        routes: Arc<dyn Routes>,
    ) -> Result<Tunnel, Failure> {
        Self::open_supervised(
            forward,
            report,
            cancel,
            routes,
            Arc::new(SystemClock),
            Arc::new(MasterProbe),
        )
    }

    /// [`Tunnel::open_until`], with injected routes, sleep clock, and liveness probe for tests.
    pub fn open_supervised(
        forward: Forward,
        report: Report,
        cancel: &AtomicBool,
        routes: Arc<dyn Routes>,
        clock: Arc<dyn SleepClock>,
        probe: Arc<dyn Probe>,
    ) -> Result<Tunnel, Failure> {
        if forward.local_socket.len() > SUN_PATH_LIMIT
            || forward.control_path.len() > SUN_PATH_LIMIT
        {
            return Err(Failure::new(format!(
                "the local end of this daemon's tunnel would be {} bytes of path, and a unix \
                 socket has about {SUN_PATH_LIMIT} to spend ({}). Nothing was connected, so \
                 that daemon's panes are absent from the window. Shorten the daemon's name in \
                 the config file, or point TMPDIR somewhere shorter.",
                forward.local_socket.len(),
                forward.local_socket,
            )));
        }
        // Paths left behind by a run that crashed, and ssh will not replace either: a stale
        // local socket binds nothing and refuses everything, and `-M -S` onto a path that
        // exists disables multiplexing with a warning instead of failing, which leaves every
        // bridge dialing a master that is gone (kan a_2IRdZK6Un). Safe because both names
        // carry this process's id.
        let _ = std::fs::remove_file(&forward.local_socket);
        let _ = std::fs::remove_file(&forward.control_path);

        let child = spawn(&forward)?;
        let mut tunnel = Tunnel {
            forward,
            child: Arc::new(Mutex::new(child)),
            interfaces: Arc::default(),
            stopping: Arc::new(AtomicBool::new(false)),
            check_forward: Arc::default(),
            supervisor: None,
        };
        tunnel.wait_until_ready(cancel)?;
        forward_back(&tunnel.forward);
        tunnel.supervisor = Some(tunnel.supervise(report, routes, clock, probe));
        Ok(tunnel)
    }

    /// The path on this machine that answers as the daemon's own socket.
    pub fn local_socket_path(&self) -> &str {
        &self.forward.local_socket
    }

    /// Ask the supervisor to verify the local listener after a failed daemon dial.
    pub fn check_forward_after_failed_dial(&self) {
        self.check_forward.store(true, Ordering::Relaxed);
    }

    /// The daemon's own socket, over there, as the far side spells it.
    ///
    /// Everything on this machine takes [`Tunnel::local_socket_path`] and never learns ssh was
    /// involved.
    pub fn remote_socket_path(&self) -> &str {
        &self.forward.remote_socket
    }

    /// The master's control socket, for a command that wants to ride this connection.
    pub fn control_path(&self) -> &str {
        &self.forward.control_path
    }

    /// The machine at the other end, as something that can be asked to do things.
    ///
    /// A value rather than a borrow, so that holding one does not hold the tunnel still. It
    /// stops working when the tunnel is dropped, which is the honest lifetime: the master is
    /// what makes it free.
    pub fn remote(&self) -> Remote {
        Remote::of(&self.forward)
    }

    pub fn host(&self) -> &str {
        &self.forward.host
    }

    /// The interfaces as of the last health check, or None while the master is down or they
    /// cannot be told ([`Routes::held_by`]).
    pub fn interfaces(&self) -> Option<Interfaces> {
        poison::lock(&self.interfaces, "tunnel-interfaces").clone()
    }

    /// Waits for the forwarded socket and the master's control file, which is what every other
    /// request over the link goes through. ssh binds the socket first and makes the control file
    /// about a millisecond later, so the socket alone does not say the link can take requests.
    fn wait_until_ready(&self, cancel: &AtomicBool) -> Result<(), Failure> {
        let deadline = Instant::now() + Tunnel::READY_TIMEOUT;
        while Instant::now() < deadline {
            if Path::new(&self.forward.local_socket).exists()
                && Path::new(&self.forward.control_path).exists()
            {
                log::info(
                    "tunnel.open",
                    fields! {
                        "host" => self.forward.host.clone(),
                        "local" => self.forward.local_socket.clone(),
                        "remote" => self.forward.remote_socket.clone(),
                    },
                );
                return Ok(());
            }
            if let Some(failure) = poison::lock(&self.child, "ssh-child").failure() {
                return Err(failure);
            }
            if cancel.load(Ordering::Acquire) {
                return Err(Failure::new("the link was canceled".to_string()));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(Failure::new(format!(
            "ssh to {} did not open a forward within {} seconds",
            self.forward.host,
            Tunnel::READY_TIMEOUT.as_secs(),
        )))
    }

    /// Brings the connection back when it dies, and says when it cannot.
    ///
    /// The local path is the same across a restart, so nothing that holds it needs to learn
    /// that ssh went away - the adapter's own reconnect finds the socket answering again and
    /// resyncs. That is the payoff of forwarding a socket rather than running a command per
    /// request: recovery is a mechanism that already exists.
    ///
    /// **A reopen is a connection that answered, not a process that started.** `spawn` only
    /// reports whether ssh could be executed, so every real failure - a host that is not
    /// reachable, a key that needs a passphrase, a forward refused because something else
    /// holds it - comes back as `Ok` with a process about to die. Announcing that as a reopen
    /// is how 97 of them were logged in two minutes while nothing reconnected, which made the
    /// log worse than silent (kan a_2IRdZK6Un). So a reopen is announced when the forwarded
    /// socket exists and a command has come back over the master.
    ///
    /// **And the backoff escalates, because that one is what stopped it.** The old loop reset
    /// its attempt count whenever the child was alive at a poll, and an ssh that lives a
    /// quarter of a second before losing its forward is alive at a poll - so a laptop plugged
    /// back in retried at 1.25s forever. A run of failures now ends when the connection has
    /// *held*, which `zeno_core::reconnect` decides and which nothing about a process
    /// existing can satisfy.
    ///
    /// The control path can answer without a forward. The supervisor checks the listener
    /// after the SSH child exits or when a client reports trouble dialing the daemon.
    ///
    /// A master that works is replaced too, when its host is now reached by another interface
    /// than the one it was opened on ([`reroute`]). After system wake or a route change, one
    /// bounded SSH-layer probe checks whether the existing master still reaches its host, and
    /// recycles it only when that probe fails.
    fn supervise(
        &self,
        report: Report,
        routes: Arc<dyn Routes>,
        sleep_clock: Arc<dyn SleepClock>,
        probe: Arc<dyn Probe>,
    ) -> JoinHandle<()> {
        let forward = self.forward.clone();
        let child = Arc::clone(&self.child);
        let interfaces = Arc::clone(&self.interfaces);
        let stopping = Arc::clone(&self.stopping);
        let check_forward = Arc::clone(&self.check_forward);
        std::thread::spawn(move || {
            let mut attempts = Attempts::new();
            // Whether the last check went unanswered, which is what one more is allowed.
            let mut silent = false;
            let mut state = SupervisionState::new(sleep_clock.as_ref());
            while !stopping.load(Ordering::Relaxed) {
                if !sleep_unless_stopping(HEALTH_POLL, &stopping) {
                    return;
                }
                state.poll_wake(sleep_clock.as_ref());
                let checked = check_tunnel(&forward, &child, &check_forward);
                let now = checked.is_ok().then(|| read_interfaces(&child, routes.as_ref()));
                let now = now.flatten();
                poison::lock(&interfaces, "tunnel-interfaces").clone_from(&now);
                let down = match checked {
                    Ok(()) => {
                        silent = false;
                        if attempts.holding(clock::monotonic_now()) {
                            log::info("tunnel.settled", fields! { "host" => forward.host.clone() });
                            report(State::Reachable);
                        }
                        if state.on_healthy(&forward, &child, &stopping, probe.as_ref(), now) {
                            return;
                        }
                        continue;
                    }
                    // Asked again before anything is ended, because a check that times out is
                    // never a dropped network: a master whose connection dies exits once
                    // ServerAlive gives up, and the check after that fails at once. What is left
                    // is a master that is slow or wedged, or a checking ssh that was slow to
                    // start. Ending on the first cost a loaded Mac a master that was carrying
                    // seven panes, every one of which lost its bridge (kan a_2YQCqiInL); asking
                    // once more costs a wedged master one poll.
                    Err(Unanswered::Silent(detail)) if !silent => {
                        silent = true;
                        log::warn(
                            "tunnel.slow",
                            fields! {
                                "host" => forward.host.clone(),
                                "detail" => detail,
                                "impact" => "nothing yet: the master is asked again on the next \
                                             poll, and ended only if it stays silent",
                                "check" => "whether this machine is heavily loaded, or whether \
                                            the personal ssh config does slow work for every \
                                            ssh it runs, such as a `Match exec`",
                            },
                        );
                        continue;
                    }
                    Err(failure) => {
                        silent = false;
                        state.on_down();
                        failure.into_detail()
                    }
                };

                let failed = poison::lock(&child, "ssh-child").failure();
                if let Some(failed) = &failed
                    && failed.is_lasting()
                {
                    report(State::Refused(failed.clone()));
                    end_master(&forward, &child);
                    return;
                }
                let retry = attempts.failed();
                if retry.logged {
                    log::warn(
                        "tunnel.down",
                        fields! {
                            "host" => forward.host.clone(),
                            "attempt" => retry.attempt.to_string(),
                            "retry_in_ms" => (retry.after / 1_000_000).to_string(),
                            "detail" => down,
                            "impact" => "every pane on this daemon is rendering what it last \
                                         showed, and its agent states are a guess about the \
                                         present",
                            "check" => "whether the host is reachable - the connection is being \
                                        retried and recovers on its own once it is",
                        },
                    );
                }
                if let Some(failed) = failed {
                    report(State::Unreachable { detail: failed.detail });
                } else if retry.report {
                    report(State::Unreachable { detail: down });
                }

                if !sleep_unless_stopping(Duration::from_nanos(retry.after), &stopping) {
                    return;
                }

                if !reopen(&forward, &child, &stopping) {
                    return;
                }
            }
        })
    }
}

/// Observed preferred-interface state for one master across supervisor polls.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RouteMemory {
    /// No route has been observed yet (or the host is proxied so its sockets are forwards).
    Unknown,
    /// The host had a readable preferred interface on the last poll.
    Known(String),
    /// A direct host's route disappeared; hold wake and route probes until a route returns so a
    /// brief Wi-Fi drop does not probe into a missing route and end a surviving master.
    Lost { from: String },
}

/// A change in which interface the OS prefers for a direct master's remote address.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RouteChange {
    Switched { from: String, to: String },
    Returned { from: String, to: String },
}

fn observe_route(
    memory: &mut RouteMemory,
    now: Option<&Interfaces>,
    forward: &Forward,
    stopping: &AtomicBool,
) -> Option<RouteChange> {
    let current = now.map(|interfaces| interfaces.preferred.clone());
    match (memory.clone(), current) {
        (RouteMemory::Unknown, Some(preferred)) => {
            *memory = RouteMemory::Known(preferred);
            None
        }
        (RouteMemory::Known(from), Some(to)) if from != to => {
            if dials_its_host(forward, stopping) {
                *memory = RouteMemory::Known(to.clone());
                Some(RouteChange::Switched { from, to })
            } else {
                *memory = RouteMemory::Unknown;
                None
            }
        }
        (RouteMemory::Known(from), None) => {
            // Only enter `Lost` for direct hosts: behind `ProxyJump` or `ProxyCommand`, a
            // disappearing socket is a closed forwarded connection, not a lost host route.
            *memory = if dials_its_host(forward, stopping) {
                RouteMemory::Lost { from }
            } else {
                RouteMemory::Unknown
            };
            None
        }
        (RouteMemory::Lost { from }, Some(to)) => {
            *memory = RouteMemory::Known(to.clone());
            Some(RouteChange::Returned { from, to })
        }
        _ => None,
    }
}

fn describe_trigger(
    slept: Option<Duration>,
    route_change: Option<&RouteChange>,
) -> (&'static str, String) {
    let wake_text = slept.map(|d| format!("system woke after {}s of sleep", d.as_secs()));
    let route_text = route_change.map(|change| match change {
        RouteChange::Switched { from, to } => {
            format!("preferred interface changed from {from} to {to}")
        }
        RouteChange::Returned { from, to } if from == to => {
            format!("route returned on interface {to}")
        }
        RouteChange::Returned { from, to } => {
            format!("route returned on interface {to} (was {from})")
        }
    });
    match (wake_text, route_text) {
        (Some(wake), Some(route)) => ("wake_and_route_change", format!("{wake}; {route}")),
        (Some(wake), None) => ("wake", wake),
        (None, Some(route)) => ("route_change", route),
        (None, None) => ("none", String::new()),
    }
}

/// Per-tunnel wake, route, and rerouting state carried across supervisor polls.
struct SupervisionState {
    wake: WakeDetector,
    pending_wake: Option<Duration>,
    route_memory: RouteMemory,
    rerouting: Rerouting,
}

impl SupervisionState {
    fn new(clock: &dyn SleepClock) -> SupervisionState {
        SupervisionState {
            wake: WakeDetector::new(clock),
            pending_wake: None,
            route_memory: RouteMemory::Unknown,
            rerouting: Rerouting::default(),
        }
    }

    fn poll_wake(&mut self, clock: &dyn SleepClock) {
        if let Some(slept) = self.wake.poll(clock) {
            self.pending_wake = Some(self.pending_wake.map_or(slept, |prev| prev + slept));
        }
    }

    fn on_down(&mut self) {
        self.pending_wake = None;
        self.route_memory = RouteMemory::Unknown;
    }

    /// Handles one poll where `check_tunnel` succeeded: probes on wake or route change and
    /// moves to a new interface once settled. Returns `true` if the tunnel is stopping.
    fn on_healthy(
        &mut self,
        forward: &Forward,
        child: &Arc<Mutex<Master>>,
        stopping: &Arc<AtomicBool>,
        probe: &dyn Probe,
        now: Option<Interfaces>,
    ) -> bool {
        let route_change = observe_route(&mut self.route_memory, now.as_ref(), forward, stopping);
        let slept = if matches!(self.route_memory, RouteMemory::Lost { .. }) {
            // Hold any pending wake until a route is back; probing with no route always fails.
            None
        } else {
            self.pending_wake.take()
        };
        if probe_if_triggered(forward, stopping, probe, slept, route_change.as_ref()) {
            self.pending_wake = None;
            self.route_memory = RouteMemory::Unknown;
            self.rerouting = Rerouting::default();
            return !reopen(forward, child, stopping);
        }
        if reroute(forward, stopping, now, &mut self.rerouting) {
            self.pending_wake = None;
            self.route_memory = RouteMemory::Unknown;
            return !reopen(forward, child, stopping);
        }
        false
    }
}

/// Runs one bounded SSH-layer probe over the master when wake or a route change was detected.
/// Returns `true` only when the probe failed and the master should be recycled.
fn probe_if_triggered(
    forward: &Forward,
    stopping: &AtomicBool,
    probe: &dyn Probe,
    slept: Option<Duration>,
    route_change: Option<&RouteChange>,
) -> bool {
    if slept.is_none() && route_change.is_none() {
        return false;
    }
    let (trigger, detected) = describe_trigger(slept, route_change);
    match probe.check(forward, stopping) {
        Ok(()) => {
            log::info(
                "tunnel.probed",
                fields! {
                    "host" => forward.host.clone(),
                    "trigger" => trigger,
                    "detected" => detected,
                    "probe" => "ok",
                    "action" => "kept the existing master",
                },
            );
            false
        }
        Err(detail) => {
            if stopping.load(Ordering::Relaxed) {
                return false;
            }
            log::warn(
                "tunnel.probe_failed",
                fields! {
                    "host" => forward.host.clone(),
                    "trigger" => trigger,
                    "detected" => detected,
                    "detail" => detail,
                    "action" => "ending the master and reopening it",
                    "impact" => "this machine's panes pause while the master reopens, and any \
                                 file copy in flight stops",
                    "check" => "if the master does not come back, check that this machine has a \
                                network route to the host, that any VPN has reconnected, and \
                                that `ssh` to the host works from a terminal",
                },
            );
            true
        }
    }
}

/// The interface the master is on and the one its host would be reached by now.
fn read_interfaces(child: &Mutex<Master>, routes: &dyn Routes) -> Option<Interfaces> {
    let held = routes.held_by(running(child)?)?;
    let preferred = routes.preferred(held.remote)?;
    Some(Interfaces { held: held.interface, preferred })
}

/// Whether to replace a working master with one on the interface its host is now reached by. A
/// login is made there first, beside the master: the new interface can lead nowhere, and what the
/// master was let in with may have expired since.
fn reroute(
    forward: &Forward,
    stopping: &AtomicBool,
    interfaces: Option<Interfaces>,
    rerouting: &mut Rerouting,
) -> bool {
    let Some(interfaces) = interfaces else {
        rerouting.unknown();
        return false;
    };
    if !rerouting.due(&interfaces, Instant::now()) || !dials_its_host(forward, stopping) {
        return false;
    }
    let (host, from, to) = (forward.host.clone(), interfaces.held, interfaces.preferred);
    if let Err(detail) = logs_in(forward, stopping) {
        log::info(
            "tunnel.not_rerouted",
            fields! {
                "host" => host,
                "from" => from,
                "to" => to,
                "detail" => detail,
                "impact" => "the connection stays on the interface it has, and a login over the \
                             new one is tried again later",
                "check" => "whether `ssh` to the host works from a terminal on this machine",
            },
        );
        return false;
    }
    log::info(
        "tunnel.rerouted",
        fields! {
            "host" => host,
            "from" => from,
            "to" => to,
            "impact" => "the connection is reopened on the new interface, and this machine's \
                         panes pause while it is",
        },
    );
    rerouting.moving();
    true
}

/// How long ssh gets to log in over a new interface before the working master is kept.
const LOGIN_WITHIN: Duration = Duration::from_secs(15);

/// Whether a new connection to the host logs in, leaving the master out of it.
fn logs_in(forward: &Forward, stopping: &AtomicBool) -> Result<(), String> {
    let mut arguments = vec!["-o".to_string(), "ClearAllForwardings=yes".to_string()];
    arguments.extend(client_arguments(&forward.host, &forward.options, "none"));
    arguments.push("true".to_string());
    asked(&arguments, LOGIN_WITHIN, stopping).map(drop)
}

/// Whether ssh connects to the host itself, rather than through a `ProxyJump` or `ProxyCommand`.
fn dials_its_host(forward: &Forward, stopping: &AtomicBool) -> bool {
    let mut arguments = vec!["-G".to_string()];
    arguments.extend(forward.options.iter().cloned());
    arguments.push(forward.host.clone());
    asked(&arguments, CONTROL_WITHIN, stopping).is_ok_and(|config| {
        !config
            .lines()
            .any(|line| line.starts_with("proxyjump ") || line.starts_with("proxycommand "))
    })
}

/// What ssh prints for `arguments`, or why it failed.
fn asked(arguments: &[String], within: Duration, stopping: &AtomicBool) -> Result<String, String> {
    let mut ssh = crate::sealed_command("ssh")
        .args(arguments)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not run ssh ({error})"))?;
    let deadline = Instant::now() + within;
    loop {
        match ssh.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut text = String::new();
                if let Some(mut stdout) = ssh.stdout.take() {
                    let _ = io::Read::read_to_string(&mut stdout, &mut text);
                }
                return Ok(text);
            }
            Ok(Some(status)) => return Err(format!("ssh exited ({status}): {}", stderr_of(ssh))),
            Err(error) => return Err(format!("ssh would not finish ({error})")),
            Ok(None) => {}
        }
        if Instant::now() >= deadline || stopping.load(Ordering::Relaxed) {
            let _ = ssh.kill();
            let _ = ssh.wait();
            return Err(format!("ssh did not finish within {}s", within.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The spawned master's process id while it runs. An ssh that went to the background has left it,
/// and the id may since be another process's.
fn running(child: &Mutex<Master>) -> Option<u32> {
    let mut child = poison::lock(child, "ssh-child");
    matches!(child.process.try_wait(), Ok(None)).then(|| child.process.id())
}

/// Ends the master and starts another, saying whether it is worth going
/// on: `false` when the tunnel was dropped while this was under way.
fn reopen(forward: &Forward, child: &Arc<Mutex<Master>>, stopping: &Arc<AtomicBool>) -> bool {
    // Ended rather than abandoned, and this is where the leak started: the loop
    // used to unlink both paths and spawn over the top, so a master that was
    // still connected went on holding an authenticated session nothing could
    // reach. Nineteen of them were counted against one control path, one per
    // reopen (kan a_2J1KYPWhZ). Doing it here rather than sweeping at `Drop` time
    // stops them accumulating instead of tidying up after.
    end_master(forward, child);
    match spawn(forward) {
        Ok(fresh) => {
            *poison::lock(child, "ssh-child") = fresh;
            if stopping.load(Ordering::Relaxed) {
                // Dropped while this reconnect was in flight. `Drop` asked the
                // control path to leave before this master bound it, so it is one
                // nothing else will ever end.
                end_master(forward, child);
                return false;
            }
            match confirm(forward, child, stopping) {
                Ok(()) => {
                    log::info(
                        "tunnel.reopened",
                        fields! {
                            "host" => forward.host.clone(),
                            "confirmed" => "the forwarded socket is bound and a \
                                            command came back over the master",
                        },
                    );
                    // At the path it had before, so whatever was told that path
                    // while the old master carried it reaches this one.
                    forward_back(forward);
                }
                Err(detail) => log::warn(
                    "tunnel.reopen_failed",
                    fields! {
                        "host" => forward.host.clone(),
                        "detail" => detail,
                        "impact" => "this daemon stays unreachable and its panes \
                                     stay as they were; the window is otherwise \
                                     unaffected",
                        "check" => "whether this machine has a network route to the host, \
                                    whether a VPN needs to reconnect, and whether `ssh` to \
                                    the host works from a terminal",
                    },
                ),
            }
        }
        Err(refusal) => log::warn(
            "tunnel.reopen_failed",
            fields! {
                "host" => forward.host.clone(),
                "detail" => refusal,
                "impact" => "this daemon stays unreachable and its panes stay as \
                             they were; the window is otherwise unaffected",
                "check" => "whether this machine has a network route to the host, whether a \
                            VPN needs to reconnect, and whether `ssh` to the host works from \
                            a terminal",
            },
        ),
    }
    true
}

/// The longest a sleeping supervisor waits before noticing the tunnel is being taken down.
///
/// Every wait in here is sliced by this, so dropping a tunnel does not sit out a thirty-second
/// backoff before the thread reacts - which on quit is a window that will not close.
const STOP_CHECK: Duration = Duration::from_millis(250);

/// How often the supervisor asks whether the master is still there.
///
/// Slower than the slice above, because the question is a subprocess now rather than a syscall
/// on a handle. Nothing recovers sooner for asking four times a second: ssh's own
/// `ServerAlive` settings (15s idle + 3 x 15s probes) take about a minute to notice a
/// black-holed connection when neither wake nor a route change triggered a probe, and the first
/// retry after a real drop waits 1.25s regardless.
const HEALTH_POLL: Duration = Duration::from_secs(1);

/// How long an SSH-layer liveness probe after wake or a route change gets before the master is
/// treated as dead.
const PROBE_WITHIN: Duration = Duration::from_secs(5);

/// How long a control request gets before the master is treated as not answering.
///
/// Bounded because a wedged master answers nothing, and both callers run somewhere that cannot
/// afford to block: the supervising thread, and `Drop` on the way to closing a window.
const CONTROL_WITHIN: Duration = Duration::from_secs(2);

/// How long a reopened master gets to bind its socket and answer, before the attempt counts as
/// having failed.
///
/// Shorter than the timeout a first connection gets, because this one is inside a retry loop
/// that will come round again: waiting twenty seconds here would make a machine that is simply
/// away take twenty seconds per attempt to say so.
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);

/// Sleeps, unless the tunnel is being taken down. Answers whether it is worth going on.
fn sleep_unless_stopping(wait: Duration, stopping: &Arc<AtomicBool>) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if stopping.load(Ordering::Relaxed) {
            return false;
        }
        // Saturating, because the deadline can pass between the check and the subtraction and
        // `Instant - Instant` panics on a negative result rather than answering zero. Zero
        // left is also the exit, so the two are one test.
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(STOP_CHECK.min(left));
    }
}

/// Asks the master on this control path to do something, and does not wait forever for it.
///
/// Addressed to the path rather than to a pid, which is the difference the two cards behind
/// this turn on: `-O` requests reach whichever process currently owns the path, and a pid is
/// the master only while ssh stays in the foreground. `check` asks whether a master is there;
/// `exit` asks it to leave, and it removes the control path on its way out.
///
/// A local question either way - a control request rides the multiplexing socket and never
/// touches the network - so this says a master is there, not that its connection is carrying
/// anything. Whether it *works* is [`confirm`], which is worth a round trip once per reopen
/// and not once a second.
///
/// ssh's own words are folded into the error rather than inherited, unlike [`spawn`]: a host
/// that is away would otherwise print "Control socket connect: No such file or directory" to
/// this process's stderr every second for as long as the outage lasts.
/// Whether a master answers at this control path.
pub(crate) fn master_answers(host: &str, control_path: &str) -> bool {
    bounded(control_path, "-O check", ["-O", "check", "-S", control_path, host]).is_ok()
}

fn control(forward: &Forward, request: &str) -> Result<(), Unanswered> {
    bounded(
        &forward.control_path,
        &format!("-O {request}"),
        ["-O", request, "-S", &forward.control_path, &forward.host],
    )
}

pub(crate) fn change_forward(
    host: &str,
    control_path: &str,
    reverse: bool,
    adding: bool,
    endpoints: &str,
) -> Result<(), String> {
    let action = if adding { "forward" } else { "cancel" };
    let direction = if reverse { "-R" } else { "-L" };
    bounded(
        control_path,
        action,
        ["-F", "/dev/null", "-O", action, "-S", control_path, direction, endpoints, "--", host],
    )
    .map_err(Unanswered::into_detail)
}

fn check_tunnel(
    forward: &Forward,
    child: &Mutex<Master>,
    check_forward: &AtomicBool,
) -> Result<(), Unanswered> {
    let answer = control(forward, "check");
    let status = poison::lock(child, "ssh-child").process.try_wait();
    answer?;
    // The original master has ExitOnForwardFailure. Once it exits, another master answering
    // at that control path may have inherited the forward or started without one.
    let asked = check_forward.swap(false, Ordering::Relaxed);
    if (asked || matches!(status, Ok(Some(_))))
        && let Err(error) = forward_refuses(&forward.local_socket)
    {
        return Err(Unanswered::Failed(format!(
            "an SSH master answers on {}, but the forward at {} refuses connections ({error})",
            forward.control_path, forward.local_socket
        )));
    }
    Ok(())
}

/// How long a full accept queue is given to drain before a refusal is believed.
const REFUSED_AGAIN_AFTER: Duration = Duration::from_millis(250);

/// The error that says nothing is listening at `path`, or `Ok` when something may be.
///
/// macOS answers `ECONNREFUSED` for a live listener whose accept queue is full, where Linux
/// answers `EAGAIN`, so one refusal is asked again: ending a master that still carries the
/// forward drops every pane's connection.
fn forward_refuses(path: &str) -> io::Result<()> {
    let gone = |error: &io::Error| {
        error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ENOTSOCK)
    };
    match probe_forward(path) {
        Err(error) if gone(&error) => Err(error),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            std::thread::sleep(REFUSED_AGAIN_AFTER);
            match probe_forward(path) {
                Err(again) if gone(&again) || again.kind() == io::ErrorKind::ConnectionRefused => {
                    Err(again)
                }
                _ => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

fn probe_forward(path: &str) -> io::Result<()> {
    connect_streamlocal(path).map(drop)
}

pub fn connect_streamlocal(path: &str) -> io::Result<UnixStream> {
    // SAFETY: a C socket address is valid zeroed before its fields are set.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let path = std::ffi::CString::new(path)?;
    let bytes = path.as_bytes_with_nul();
    if bytes.len() > address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unix socket path is too long"));
    }
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).expect("AF_UNIX fits");
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = libc::c_char::from_ne_bytes([*byte]);
    }
    let size = size_of_val(&address);
    #[cfg(target_os = "macos")]
    {
        address.sun_len = u8::try_from(size).expect("sockaddr_un fits");
    }
    let length = libc::socklen_t::try_from(size).expect("sockaddr_un fits socklen_t");

    // SAFETY: socket returns a new descriptor or -1. This function takes ownership immediately.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh descriptor owned by this function.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    let fd = socket.as_raw_fd();
    // A blocking connect can wait on Linux when a live listener's queue is full.
    // SAFETY: fd is a valid socket descriptor, and address is valid for length bytes.
    let connected = unsafe {
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1
            || libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) == -1
        {
            return Err(io::Error::last_os_error());
        }
        libc::connect(fd, std::ptr::from_ref(&address).cast(), length)
    };
    if connected == -1 {
        return Err(io::Error::last_os_error());
    }
    let stream = UnixStream::from(socket);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// A timed-out control request gets another check before the supervisor retries the tunnel.
#[derive(Debug)]
enum Unanswered {
    /// Nothing answered within [`CONTROL_WITHIN`], and the request was killed.
    Silent(String),
    /// The request failed, or the tunnel's forward no longer accepts connections.
    Failed(String),
}

impl Unanswered {
    fn into_detail(self) -> String {
        match self {
            Unanswered::Silent(detail) | Unanswered::Failed(detail) => detail,
        }
    }
}

/// Runs one ssh through the master's control path, and gives up on it after [`CONTROL_WITHIN`].
fn bounded<I, S>(control_path: &str, what: &str, arguments: I) -> Result<(), Unanswered>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut asked = crate::sealed_command("ssh")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            Unanswered::Failed(format!("could not run ssh to ask for `{what}` ({error})"))
        })?;

    let deadline = Instant::now() + CONTROL_WITHIN;
    loop {
        match asked.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(Unanswered::Failed(format!(
                    "the master refused `{what}` ({status}): {}",
                    stderr_of(asked)
                )));
            }
            Err(error) => {
                return Err(Unanswered::Failed(format!("ssh would not finish `{what}` ({error})")));
            }
            Ok(None) => {}
        }
        if Instant::now() >= deadline {
            let _ = asked.kill();
            let _ = asked.wait();
            return Err(Unanswered::Silent(format!(
                "the master on {control_path} did not answer `{what}` within {}s",
                CONTROL_WITHIN.as_secs(),
            )));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Makes this master's [`Reverse`] answer over there, if it has one.
///
/// The far path is cleared first. sshd binds a socket path only where nothing is, unless its own
/// `StreamLocalBindUnlink` says otherwise, and a master that went away without saying so leaves
/// its file behind. The path is this master's alone, so nothing else is using it.
///
/// A failure is a warning and nothing more: the panes on that machine are still drawn and typed
/// into, and only a program there asking for this socket finds nothing.
fn forward_back(forward: &Forward) {
    let Some(reverse) = &forward.reverse else { return };
    let outcome = if reverse.remote_path.len() > SUN_PATH_LIMIT {
        Err(format!(
            "{} is {} bytes of path, and a unix socket has about {SUN_PATH_LIMIT} to spend",
            reverse.remote_path,
            reverse.remote_path.len()
        ))
    } else {
        let directory = reverse.remote_path.rsplit_once('/').map_or(".", |(parent, _)| parent);
        let mut arguments = through_master(forward);
        arguments.extend([
            "mkdir".to_string(),
            "-p".to_string(),
            quoted(directory),
            "&&".to_string(),
            "rm".to_string(),
            "-f".to_string(),
            quoted(&reverse.remote_path),
        ]);
        bounded(&forward.control_path, "prepare reverse path", arguments)
            .and_then(|()| {
                bounded(&forward.control_path, "-O forward -R", reverse_arguments(forward, reverse))
            })
            .map_err(Unanswered::into_detail)
    };
    match outcome {
        Ok(()) => log::info(
            "tunnel.reverse",
            fields! {
                "host" => forward.host.clone(),
                "remote" => reverse.remote_path.clone(),
                "local" => reverse.local_path.clone(),
            },
        ),
        Err(detail) => log::warn(
            "tunnel.reverse_failed",
            fields! {
                "host" => forward.host.clone(),
                "remote" => reverse.remote_path.clone(),
                "detail" => detail,
                "impact" => "a program on that machine cannot reach this side through that path; \
                             its panes are drawn and typed into as before",
                "check" => "whether that machine's sshd allows socket forwarding \
                            (AllowStreamLocalForwarding) and whether the path can be made",
            },
        ),
    }
}

/// Takes this master's [`Reverse`] off the far machine, so the file left there does not look
/// like something that might answer.
///
/// Bounded, because it runs on the way to closing a window, and a link that has gone quiet would
/// otherwise hold that up for as long as ssh takes to notice.
fn take_back(forward: &Forward) {
    let Some(reverse) = &forward.reverse else { return };
    let mut cancel = reverse_arguments(forward, reverse);
    cancel[1] = "cancel".to_string();
    let _ = bounded(&forward.control_path, "-O cancel -R", cancel);
    let mut arguments = through_master(forward);
    arguments.extend(["rm".to_string(), "-f".to_string(), quoted(&reverse.remote_path)]);
    let removed = bounded(&forward.control_path, "rm -f", arguments);
    if let Err(detail) = removed.map_err(Unanswered::into_detail) {
        log::debug(
            "tunnel.reverse_left",
            fields! {
                "host" => forward.host.clone(),
                "remote" => reverse.remote_path.clone(),
                "detail" => detail,
            },
        );
    }
}

fn through_master(forward: &Forward) -> Vec<String> {
    master_client_arguments(&forward.host, &forward.control_path)
}

/// What a finished ssh had to say for itself, in one line.
fn stderr_of(mut asked: Child) -> String {
    let mut text = String::new();
    if let Some(mut stderr) = asked.stderr.take() {
        let _ = io::Read::read_to_string(&mut stderr, &mut text);
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ends the master behind this tunnel, whichever process that turns out to be, and takes both
/// its paths with it.
///
/// Killing the child ends the connection only while the child is the master, and one quit left
/// eighteen authenticated connections running on the far machine because it was not
/// (kan a_2J1KYPWhZ). So the master is asked to leave through its control path first; the kill
/// stays as the fallback for one that never answered, and is also what reaps the handle.
fn end_master(forward: &Forward, child: &Arc<Mutex<Master>>) {
    let asked = control(forward, "exit").map_err(Unanswered::into_detail);
    {
        let mut child = poison::lock(child, "ssh-child");
        let _ = child.process.kill();
        let _ = child.process.wait();
    }
    log::debug(
        "tunnel.master_ended",
        fields! {
            "host" => forward.host.clone(),
            "control_path" => forward.control_path.clone(),
            "asked" => match &asked {
                Ok(()) => "the master left when the control path asked it to".to_string(),
                Err(refusal) => format!("fell back to killing the child: {refusal}"),
            },
        },
    );
    let _ = std::fs::remove_file(&forward.local_socket);
    let _ = std::fs::remove_file(&forward.control_path);
}

/// Asks whichever master holds this control path to leave, without knowing which host it
/// reaches.
///
/// For a master nothing in this process started, so there is no [`Forward`] to address it by.
/// ssh still wants a destination on the command line, but a `-O` request never resolves or
/// dials it: it only talks to the socket at the path.
pub fn end_master_at(control_path: &str) -> Result<(), String> {
    bounded(control_path, "-O exit", ["-O", "exit", "-S", control_path, "zeno-left-behind"])
        .map_err(Unanswered::into_detail)
}

/// Whether a master that was just started is actually carrying anything.
///
/// Two questions, because the first alone is the check `daemon::answers` already argues
/// against: a socket path is a file, and one being there says nothing about what is behind it.
/// The second rides the master's own control path, so it proves the multiplexing every pane's
/// bridge depends on, and it needs no vocabulary from any daemon.
fn confirm(
    forward: &Forward,
    child: &Arc<Mutex<Master>>,
    stopping: &Arc<AtomicBool>,
) -> Result<(), String> {
    let deadline = Instant::now() + CONFIRM_WITHIN;
    while !Path::new(&forward.local_socket).exists() {
        if stopping.load(Ordering::Relaxed) {
            return Err("the tunnel was taken down while it was being checked".to_string());
        }
        if let Ok(Some(status)) = poison::lock(child, "ssh-child").process.try_wait() {
            return Err(format!(
                "ssh ended before it forwarded anything ({status}); its own message is on this \
                 run's error output"
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "no socket appeared at {} within {}s",
                forward.local_socket,
                CONFIRM_WITHIN.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut arguments = through_master(forward);
    arguments.push("true".to_string());
    bounded(&forward.control_path, "true", arguments)
        .map_err(|error| format!("the master would not carry a command ({})", error.into_detail()))
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
        take_back(&self.forward);
        end_master(&self.forward, &self.child);
    }
}

#[derive(Debug)]
pub(crate) struct Master {
    pub(crate) process: Child,
    stderr: Arc<Mutex<String>>,
    drained: Option<std::sync::mpsc::Receiver<()>>,
}

impl Master {
    pub(crate) fn start(
        arguments: &[String],
        host: &str,
        stdin: Stdio,
        stdout: Stdio,
    ) -> Result<Master, Failure> {
        let mut process = crate::sealed_command("ssh")
            .args(arguments)
            .env("LC_ALL", "C")
            .stdin(stdin)
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Failure::new(format!("could not run ssh to {host} ({error})")))?;
        let stderr = Arc::new(Mutex::new(String::new()));
        let last_line = Arc::clone(&stderr);
        let (done, drained) = std::sync::mpsc::channel();
        if let Some(pipe) = process.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let line = line.trim();
                    if !line.is_empty() {
                        *poison::lock(&last_line, "ssh-stderr") = line.to_string();
                    }
                }
                let _ = done.send(());
            });
        }
        Ok(Master { process, stderr, drained: Some(drained) })
    }

    pub(crate) fn failure(&mut self) -> Option<Failure> {
        let status = self.process.try_wait().ok()??;
        if let Some(drained) = self.drained.take() {
            let _ = drained.recv_timeout(Duration::from_millis(100));
        }
        let detail = poison::lock(&self.stderr, "ssh-stderr");
        Some(Failure::new(if detail.is_empty() {
            format!("ssh exited ({status})")
        } else {
            detail.clone()
        }))
    }
}

fn spawn(forward: &Forward) -> Result<Master, Failure> {
    Master::start(&master_arguments(forward), &forward.host, Stdio::null(), Stdio::null())
}

/// What the environment looks like on the far end.
///
/// Asked for rather than guessed, so that the rules deciding where a daemon's socket lives
/// stay in the one place that has them. A shell one-liner spelling those rules over there
/// would be a second copy of the thing most likely to drift.
///
/// A non-login shell, which is what ssh runs a command in, so this sees what sshd sets and
/// what the user's rc file exports - not a full login environment. `HOME` is always there,
/// which is what the default path needs; anything more exotic is what naming the socket in
/// the config file is for.
///
/// Bounded by a connect timeout, placed after the config's own options so that one named there
/// wins: the first reach of a machine that is not answering would otherwise wait out the
/// operating system's TCP timeout, a minute or more, for each attempt.
pub fn remote_environment(
    host: &str,
    options: &[String],
) -> Result<BTreeMap<String, String>, String> {
    remote_environment_classified(host, options).map_err(|why| why.detail)
}

pub fn remote_environment_classified(
    host: &str,
    options: &[String],
) -> Result<BTreeMap<String, String>, Failure> {
    let mut arguments: Vec<String> =
        ["-S", "none", "-o", "ControlMaster=no", "-o", "ControlPersist=no", "-o", "BatchMode=yes"]
            .map(str::to_string)
            .to_vec();
    arguments.extend(options.iter().cloned());
    arguments.extend(["-o".to_string(), "ConnectTimeout=15".to_string()]);
    arguments.extend([host.to_string(), "env".to_string()]);
    let output = crate::sealed_command("ssh")
        .args(&arguments)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Failure::new(format!("could not run ssh to {host} ({error})")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().rev().map(str::trim).find(|line| !line.is_empty());
        return Err(Failure::new(
            last.map_or_else(|| format!("ssh exited ({})", output.status), str::to_string),
        ));
    }
    Ok(parse_environment(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads `env` output into names and values.
///
/// Lines with no `=` are the continuations of a multi-line value, and are dropped rather than
/// guessed at: nothing this reads for is ever multi-line, and inventing a rule for a case that
/// does not arise is how a parser gets a bug nobody can reproduce.
fn parse_environment(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reverse_forward_is_asked_of_the_master_by_its_control_path() {
        let forward = Forward {
            host: "dev@devenv".to_string(),
            options: vec!["-p".to_string(), "2222".to_string()],
            control_path: "/tmp/m.ctl".to_string(),
            local_socket: "/tmp/m.sock".to_string(),
            remote_socket: "/home/dev/.zeno/daemon/d.sock".to_string(),
            reverse: None,
        };
        let reverse = Reverse {
            remote_path: "/home/dev/.zeno/daemon/window-w1.sock".to_string(),
            local_path: "/Users/me/.zeno/state/command-1.sock".to_string(),
        };
        assert_eq!(
            reverse_arguments(&forward, &reverse),
            [
                "-O",
                "forward",
                "-R",
                "/home/dev/.zeno/daemon/window-w1.sock:/Users/me/.zeno/state/command-1.sock",
                "-S",
                "/tmp/m.ctl",
                "dev@devenv",
            ]
        );
    }

    #[test]
    fn an_environment_reads_names_and_values() {
        let read = parse_environment("HOME=/home/dev\nSHELL=/bin/sh\n");
        assert_eq!(read.get("HOME").map(String::as_str), Some("/home/dev"));
        assert_eq!(read.get("SHELL").map(String::as_str), Some("/bin/sh"));
    }

    #[test]
    fn a_value_holding_an_equals_keeps_all_of_it() {
        let read = parse_environment("OPTS=a=b=c\n");
        assert_eq!(read.get("OPTS").map(String::as_str), Some("a=b=c"));
    }

    #[test]
    fn a_continuation_line_is_dropped_rather_than_guessed_at() {
        let read = parse_environment("GREETING=hello\nworld\nHOME=/home/dev\n");
        assert_eq!(read.get("GREETING").map(String::as_str), Some("hello"));
        assert_eq!(read.get("HOME").map(String::as_str), Some("/home/dev"));
        assert_eq!(read.len(), 2);
    }
}
