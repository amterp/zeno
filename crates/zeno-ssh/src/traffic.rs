//! A second SSH connection to a machine, for work that moves a lot of bytes.
//!
//! Everything on one SSH connection shares one TCP stream, so a key typed into a pane waits for
//! whatever was queued before it. On a 2 MB/s link that made typing take over a second during a
//! copy. Work done over a connection of its own competes with the panes only for the link.

use std::io::{BufRead, BufReader};
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;

use crate::remote::Remote;
use crate::tunnel::{Master, MasterIdentity, SUN_PATH_LIMIT, end_master_at};

/// How long the connection stays open once nobody uses it.
const IDLE_AFTER: Duration = Duration::from_mins(1);

/// How long a login may take. One that waits for a security key to be touched never answers by
/// itself, and the work behind it can go over the panes' connection instead.
const LOGIN_WITHIN: Duration = Duration::from_secs(10);

/// What the far machine prints once the connection is up. A login script may print before it.
const UP: &str = "zeno-traffic-up";

/// How many connections this process has begun, to every machine.
static OPENED: AtomicU64 = AtomicU64::new(1);

/// One machine's connection for files and command output, opened when it is first needed.
///
/// Whoever has such work calls [`lease`](Self::lease) and runs it through the [`Lease`]'s
/// [`Remote`], holding the lease until the work is done. Any number of leases share the
/// connection. It closes a minute after the last one is dropped, and at once when this is
/// dropped, which fails the work still on it.
///
/// A lease is always given. Where a second connection cannot be made, as on a machine that wants
/// a key touched for each login, it is on the panes' own connection, and
/// [`shares_with_panes`](Lease::shares_with_panes) says so: send little at a time there, since
/// typing waits behind it.
#[derive(Debug)]
pub struct TrafficConnection {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    host: String,
    options: Vec<String>,
    /// Each connection's control socket is this and a number no other has: one that is replaced
    /// can still have work on it, or a login under way that a link made again must not meet.
    control_prefix: String,
    idle_after: Duration,
    login_within: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    current: Option<Arc<Open>>,
    /// Every connection that may still be up, the current one included.
    opened: Vec<Weak<Open>>,
    opening: bool,
    last_used: Option<Instant>,
    /// The panes' connection beside which a second one was refused. Nothing is tried again
    /// until the panes have another.
    refused_beside: Option<MasterIdentity>,
    keeping: bool,
    closed: bool,
}

#[derive(Debug)]
struct Open {
    control_path: String,
    /// The panes' connection at the time. Another one since means the network has moved, and
    /// this connection may lead nowhere.
    beside: Option<MasterIdentity>,
    master: Mutex<Master>,
    /// The far end of the connection's own session waits on this, so the connection ends with
    /// this process however it ends.
    stdin: Mutex<Option<ChildStdin>>,
}

/// The right to use a machine's [`TrafficConnection`], for as long as this is held.
#[derive(Debug)]
pub struct Lease {
    remote: Remote,
    own: Option<(Arc<Open>, Arc<Inner>)>,
}

impl Lease {
    /// The far machine, over the leased connection. A command run through it fails once that
    /// connection is gone rather than making one of its own.
    pub fn remote(&self) -> &Remote {
        &self.remote
    }

    /// Whether this work goes over the connection the panes use, because a second could not be
    /// made.
    pub fn shares_with_panes(&self) -> bool {
        self.own.is_none()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some((open, inner)) = self.own.take() else { return };
        drop(open);
        inner.lock().last_used = Some(Instant::now());
        inner.changed.notify_all();
    }
}

impl TrafficConnection {
    /// Opens nothing yet. `control_prefix` is where the connection's control sockets go, less
    /// their ending, and belongs to this machine's link alone.
    pub fn new(host: String, options: Vec<String>, control_prefix: String) -> TrafficConnection {
        Self::timed(host, options, control_prefix, IDLE_AFTER, LOGIN_WITHIN)
    }

    /// [`TrafficConnection::new`], with how long it stays open unused and how long a login may
    /// take.
    pub fn timed(
        host: String,
        options: Vec<String>,
        control_prefix: String,
        idle_after: Duration,
        login_within: Duration,
    ) -> TrafficConnection {
        TrafficConnection {
            inner: Arc::new(Inner {
                host,
                options,
                control_prefix,
                idle_after,
                login_within,
                state: Mutex::default(),
                changed: Condvar::new(),
            }),
        }
    }

    /// The connection, opened now if it has to be, or the panes' own if it cannot be. Takes as
    /// long as an SSH login when it opens one, and at most ten seconds.
    ///
    /// `panes` is the connection the machine's panes use, which has to be up.
    pub fn lease(&self, panes: &Remote) -> Lease {
        let inner = &self.inner;
        let beside = panes.master_identity();
        let shared = || Lease { remote: panes.clone().only_master(), own: None };
        let mut state = inner.lock();
        while state.opening {
            state = inner.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if state.closed || (beside.is_some() && state.refused_beside == beside) {
            return shared();
        }
        if let Some(current) = &state.current {
            if current.beside == beside && current.is_up() {
                return Lease::on(current, inner);
            }
            let replaced = state.current.take();
            drop(state);
            drop(replaced);
            state = inner.lock();
            if state.opening || state.current.is_some() {
                drop(state);
                return self.lease(panes);
            }
        }
        state.opening = true;
        let number = OPENED.fetch_add(1, Ordering::Relaxed);
        let control_path = format!("{}{number}.ctl", inner.control_prefix);
        drop(state);

        let opened = inner.open(control_path, beside);

        let mut state = inner.lock();
        state.opening = false;
        let lease = match opened {
            Ok(open) if !state.closed => {
                let open = Arc::new(open);
                log::info("traffic.open", fields! { "host" => inner.host.clone() });
                state.opened.retain(|open| open.strong_count() > 0);
                state.opened.push(Arc::downgrade(&open));
                state.current = Some(Arc::clone(&open));
                state.refused_beside = None;
                let lease = Lease::on(&open, inner);
                Inner::keep(inner, &mut state);
                lease
            }
            Ok(_) => shared(),
            Err(detail) => {
                state.refused_beside = beside;
                log::warn(
                    "traffic.refused",
                    fields! {
                        "host" => inner.host.clone(),
                        "detail" => detail,
                        "impact" => "copies and other large transfers use the connection the \
                                     panes use, so typing on that machine is slower during one",
                        "check" => "whether `ssh` to the host logs in without asking for \
                                    anything, and whether the host limits connections. It is \
                                    tried again once the machine reconnects",
                    },
                );
                shared()
            }
        };
        drop(state);
        inner.changed.notify_all();
        lease
    }

    /// Ends the connection now, failing whatever is on it. Every later lease is on the panes'.
    pub fn close(&self) {
        let opened = {
            let mut state = self.inner.lock();
            state.closed = true;
            state.current = None;
            std::mem::take(&mut state.opened)
        };
        self.inner.changed.notify_all();
        for open in opened.iter().filter_map(Weak::upgrade) {
            open.end();
        }
    }
}

impl Drop for TrafficConnection {
    fn drop(&mut self) {
        self.close();
    }
}

impl Lease {
    fn on(open: &Arc<Open>, inner: &Arc<Inner>) -> Lease {
        Lease {
            remote: Remote::at_master(open.control_path.clone()),
            own: Some((Arc::clone(open), Arc::clone(inner))),
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        poison::lock(&self.state, "traffic connection")
    }

    fn open(&self, control_path: String, beside: Option<MasterIdentity>) -> Result<Open, String> {
        if control_path.len() > SUN_PATH_LIMIT {
            return Err(format!("{control_path} is too long for a unix socket"));
        }
        let _ = std::fs::remove_file(&control_path);
        let arguments = arguments(&self.host, &self.options, &control_path);
        let mut master = Master::start(&arguments, &self.host, Stdio::piped(), Stdio::piped())
            .map_err(|why| why.detail)?;
        let stdin = master.process.stdin.take();
        let stdout = master.process.stdout.take().ok_or("ssh has no output")?;
        let open =
            Open { control_path, beside, master: Mutex::new(master), stdin: Mutex::new(stdin) };
        let (said, up) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.ends_with(UP) {
                    let _ = said.send(());
                }
            }
        });
        match up.recv_timeout(self.login_within) {
            Ok(()) => Ok(open),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(format!("no login within {}s", self.login_within.as_secs()))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // Its output closes a moment before the process can be reaped.
                let deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    if let Some(failure) = poison::lock(&open.master, "traffic ssh").failure() {
                        return Err(failure.detail);
                    }
                    if Instant::now() >= deadline {
                        return Err("ssh ended without logging in".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    /// Closes the connection once it has been unused long enough, on a thread that lasts as
    /// long as a connection does.
    fn keep(inner: &Arc<Inner>, state: &mut State) {
        state.last_used = Some(Instant::now());
        if state.keeping {
            return;
        }
        state.keeping = true;
        let kept = Arc::clone(inner);
        let spawned = std::thread::Builder::new().name("ssh-traffic".into()).spawn(move || {
            let mut state = kept.lock();
            while let Some(current) = &state.current {
                let in_use = Arc::strong_count(current) > 1;
                let unused = state.last_used.map_or(Duration::ZERO, |used| used.elapsed());
                if !in_use && unused >= kept.idle_after {
                    let idle = state.current.take();
                    drop(state);
                    drop(idle);
                    log::info("traffic.idle", fields! { "host" => kept.host.clone() });
                    state = kept.lock();
                    continue;
                }
                let wait =
                    if in_use { kept.idle_after } else { kept.idle_after.saturating_sub(unused) };
                state = kept
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            state.keeping = false;
        });
        // Without the thread the connection stays until its machine's link ends.
        state.keeping = spawned.is_ok();
    }
}

impl Open {
    fn is_up(&self) -> bool {
        matches!(poison::lock(&self.master, "traffic ssh").process.try_wait(), Ok(None))
    }

    fn end(&self) {
        let Some(stdin) = poison::lock(&self.stdin, "traffic ssh input").take() else { return };
        drop(stdin);
        let _ = end_master_at(&self.control_path);
        let mut master = poison::lock(&self.master, "traffic ssh");
        let _ = master.process.kill();
        let _ = master.process.wait();
        let _ = std::fs::remove_file(&self.control_path);
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.end();
    }
}

fn arguments(host: &str, options: &[String], control_path: &str) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "-M",
        "-S",
        control_path,
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ControlPersist=no",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
    ]
    .map(str::to_string)
    .to_vec();
    arguments.extend(options.iter().cloned());
    arguments.extend(["-o".to_string(), "ConnectTimeout=10".to_string(), host.to_string()]);
    arguments.push(format!("echo {UP}; exec cat"));
    arguments
}
