//! The connection to each other machine's daemon that carries work on its files and programs.
//!
//! There is one for each machine, opened when it is first needed. The workstation dials, over the
//! machine's second SSH connection, since only it can. A daemon on an SSH machine asks it to over
//! their link. Either then opens streams on it.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto::work_frame::Frame;
use zeno_daemon_proto::{ConnectionKind, WorkFrame, WorkHello, connection, version};
use zeno_lua::host::IoFailure;
use zeno_ssh::Lease;

use super::failure;
use super::serve::Desk;
use super::streams::{Cancel, Connection, Lifetime, PAGE_BYTES, Terms};
use crate::clock;
use crate::messages::peer;
use crate::session::Shared;

/// How much data may be under way each way, on a connection that the panes do not use.
const WINDOW_BYTES: usize = 1 << 20;
/// How long the one that dialed keeps a connection that nobody uses.
const IDLE_AFTER: Duration = Duration::from_mins(1);
const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// How long the workstation may take to connect. A login alone may take ten seconds.
const OPENED_WITHIN: Duration = Duration::from_secs(20);
/// How long work that was begun may take to finish when this daemon leaves.
const LEAVES_WITHIN: Duration = Duration::from_secs(1);
/// How often a wait looks at whether it is still wanted.
const LOOK: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
pub(super) struct Connections {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    /// By what each machine's link is called. This machine's own has no name.
    by_machine: HashMap<String, Slot>,
    paused: bool,
    /// When this daemon last went on after a pause.
    resumed_at: Option<Instant>,
}

#[derive(Debug)]
enum Slot {
    Opening(Arc<Attempt>),
    Up(Connection),
}

/// An attempt to connect, and once it has failed, why.
#[derive(Debug, Default)]
struct Attempt {
    failed: OnceLock<IoFailure>,
}

impl Connections {
    fn lock(&self) -> MutexGuard<'_, State> {
        poison::lock(&self.state, "work.connections")
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(state, LOOK).unwrap_or_else(PoisonError::into_inner).0
    }

    /// The connection to `machine`, opened if there is none.
    pub(super) fn to(
        &self,
        shared: &Arc<Shared>,
        machine: &str,
        until: Instant,
        cancel: &Cancel,
    ) -> Result<Connection, IoFailure> {
        let mut joined: Option<Arc<Attempt>> = None;
        let attempt = {
            let mut state = self.lock();
            loop {
                if cancel.is_cancelled() {
                    return Err(failure::cancelled());
                }
                if state.paused || clock::machine_now() >= until {
                    return Err(failure::unreachable(format!("{machine} is not connected.")));
                }
                match state.by_machine.get(machine) {
                    Some(Slot::Up(connection)) if connection.takes_more() => {
                        return Ok(connection.clone());
                    }
                    Some(Slot::Opening(attempt)) => joined = Some(Arc::clone(attempt)),
                    _ => {
                        if let Some(why) = joined.and_then(|attempt| attempt.failed.get().cloned())
                        {
                            return Err(why);
                        }
                        let attempt = Arc::new(Attempt::default());
                        let slot = Slot::Opening(Arc::clone(&attempt));
                        state.by_machine.insert(machine.to_string(), slot);
                        break attempt;
                    }
                }
                state = self.wait(state);
            }
        };
        let opened = self.open(shared, machine);
        if let Err(why) = &opened {
            let _ = attempt.failed.set(why.clone());
            let mut state = self.lock();
            if matches!(state.by_machine.get(machine), Some(Slot::Opening(held)) if Arc::ptr_eq(held, &attempt))
            {
                state.by_machine.remove(machine);
            }
            drop(state);
            self.changed.notify_all();
        }
        opened
    }

    fn open(&self, shared: &Arc<Shared>, machine: &str) -> Result<Connection, IoFailure> {
        if machine.is_empty() {
            return self.here(shared).map_err(|why| failure::said("io_error", why));
        }
        match shared.peers.minor_of(machine) {
            None => return Err(failure::unreachable(format!("{machine} is not connected."))),
            Some(minor) if minor < version::FAR_WORK => {
                return Err(failure::said(
                    "peer_too_old",
                    format!("The Zeno on {machine} is too old to share its files and programs."),
                ));
            }
            Some(_) => {}
        }
        let opened = if shared.machine_links.has(machine) {
            self.dial(shared, machine)
        } else {
            self.ask(shared, machine)
        };
        opened.map_err(|why| {
            log::warn(
                "work.not_connected",
                fields! {
                    "machine" => machine,
                    "error" => why,
                    "impact" => "nothing here can use that machine's files or run programs there",
                    "check" => "the machine's link in `zeno daemons`, and whether its ssh server \
                                refuses to forward Unix sockets (AllowStreamLocalForwarding)",
                },
            );
            failure::unreachable(format!("{machine} could not be reached: {why}"))
        })
    }

    /// Connects this daemon with itself, so that what outlives a call works alike on every machine.
    fn here(&self, shared: &Arc<Shared>) -> Result<Connection, String> {
        let (asking, doing) = UnixStream::pair().map_err(|error| error.to_string())?;
        let us = our_hello(shared, "", WINDOW_BYTES);
        let terms = |dialed| Terms {
            dialed,
            window_bytes: WINDOW_BYTES,
            idle_after: dialed.then_some(IDLE_AFTER),
            theirs: lifetime(&us),
        };
        self.take(shared, None, &us, doing, terms(false), None)?;
        self.take(shared, Some(""), &us, asking, terms(true), None)
    }

    fn dial(&self, shared: &Arc<Shared>, machine: &str) -> Result<Connection, String> {
        let (lease, (stream, theirs, window_bytes)) =
            shared.machine_links.dial_beside_panes(machine, |socket, shares_with_panes| {
                let window_bytes = if shares_with_panes { PAGE_BYTES } else { WINDOW_BYTES };
                greet(shared, machine, socket, window_bytes)
                    .map(|(stream, theirs)| (stream, theirs, window_bytes))
            })?;
        let theirs_now = lifetime(&theirs);
        let terms =
            Terms { dialed: true, window_bytes, idle_after: Some(IDLE_AFTER), theirs: theirs_now };
        self.take(shared, Some(machine), &theirs, stream, terms, Some(lease))
    }

    /// Asks the workstation to dial, and takes the connection it made.
    fn ask(&self, shared: &Shared, machine: &str) -> Result<Connection, String> {
        let until = clock::machine_now() + OPENED_WITHIN + HELLO_WITHIN;
        peer::open_work(shared, machine, OPENED_WITHIN)?;
        let mut state = self.lock();
        while clock::machine_now() < until && !state.paused {
            if let Some(Slot::Up(connection)) = state.by_machine.get(machine) {
                return Ok(connection.clone());
            }
            state = self.wait(state);
        }
        Err(format!("{machine} did not connect"))
    }

    /// Serves a connection of the WORK kind that another daemon dialed, until it ends.
    pub(super) fn accept(&self, shared: &Arc<Shared>, mut stream: UnixStream) {
        let theirs = match heard_hello(&mut stream) {
            Ok(theirs) if zeno_msg::is_machine(&theirs.name) => theirs,
            refused => {
                log::warn(
                    "work.refused",
                    fields! {
                        "error" => refused.err().unwrap_or_else(|| "it gave no name".to_string()),
                        "impact" => "the daemon that dialed cannot use this machine's files",
                        "check" => "whether both machines run a Zeno that shares files",
                    },
                );
                return;
            }
        };
        let window_bytes = usize::try_from(theirs.window_bytes).unwrap_or(PAGE_BYTES);
        if say_hello(shared, &theirs.name, &mut stream, window_bytes).is_err() {
            return;
        }
        let terms =
            Terms { dialed: false, window_bytes, idle_after: None, theirs: lifetime(&theirs) };
        let _ = self.take(shared, Some(&theirs.name), &theirs, stream, terms, None);
    }

    /// Puts a connection to use, read on a thread of its own. Streams are opened on the one that
    /// `machine` has.
    fn take(
        &self,
        shared: &Arc<Shared>,
        machine: Option<&str>,
        theirs: &WorkHello,
        stream: UnixStream,
        terms: Terms,
        lease: Option<Lease>,
    ) -> Result<Connection, String> {
        let (dialed, window_bytes) = (terms.dialed, terms.window_bytes);
        let connection = Connection::over(&stream, terms).map_err(|error| error.to_string())?;
        {
            let mut state = self.lock();
            if state.paused {
                drop(state);
                let why = "this daemon is leaving";
                connection.leave(why, Duration::ZERO);
                return Err(why.to_string());
            }
            if let Some(machine) = machine {
                let slot = Slot::Up(connection.clone());
                state.by_machine.insert(machine.to_string(), slot);
            }
        }
        self.changed.notify_all();
        let machine = machine.unwrap_or_default().to_string();
        log::info(
            "work.connected",
            fields! {
                "machine" => machine,
                "dialed" => dialed,
                "window_bytes" => window_bytes,
            },
        );
        let desk = Desk::new(shared, &machine, theirs);
        let (reading, shared) = (connection.clone(), Arc::clone(shared));
        let reader = std::thread::Builder::new().name("work-read".into()).spawn(move || {
            let why = reading.read(stream, &|stream, request| desk.serve(stream, request));
            shared.work.connections.ended(&machine, &reading);
            log::info("work.disconnected", fields! { "machine" => machine, "why" => why });
            drop(lease);
        });
        if let Err(error) = reader {
            connection.leave("it could not be read", Duration::ZERO);
            return Err(error.to_string());
        }
        Ok(connection)
    }

    fn ended(&self, machine: &str, connection: &Connection) {
        let mut state = self.lock();
        if matches!(state.by_machine.get(machine), Some(Slot::Up(held)) if held.is(connection)) {
            state.by_machine.remove(machine);
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Ends the connection to `machine`, which this daemon has lost its link to.
    pub(super) fn unlinked(&self, machine: &str) {
        let connection = match self.lock().by_machine.get(machine) {
            Some(Slot::Up(connection)) => connection.clone(),
            _ => return,
        };
        connection.leave("the link to the machine was lost", Duration::ZERO);
    }

    /// Ends every connection, and has [`to`](Self::to) refuse until [`resume`](Self::resume).
    pub(super) fn pause(&self) {
        let connections: Vec<Connection> = {
            let mut state = self.lock();
            state.paused = true;
            let slots = std::mem::take(&mut state.by_machine).into_values();
            let up = slots.filter_map(|slot| match slot {
                Slot::Up(connection) => Some(connection),
                Slot::Opening(_) => None,
            });
            up.collect()
        };
        self.changed.notify_all();
        let until = clock::machine_now() + LEAVES_WITHIN;
        for connection in &connections {
            connection.say_goodbye();
        }
        for connection in connections {
            let left = until.saturating_duration_since(clock::machine_now());
            connection.leave("the daemon is leaving", left);
        }
    }

    pub(super) fn resume(&self) {
        let mut state = self.lock();
        state.paused = false;
        state.resumed_at = Some(clock::machine_now());
        drop(state);
        self.changed.notify_all();
    }

    /// Whether the connections were paused, or are now, since they went on at `resumed_at`.
    pub(super) fn paused_since(&self, resumed_at: Option<Instant>) -> bool {
        let state = self.lock();
        state.paused || state.resumed_at != resumed_at
    }

    /// Waits while the connections are paused, and says when they last went on.
    pub(super) fn resumed_at(&self, cancel: &Cancel) -> Option<Instant> {
        let mut state = self.lock();
        while state.paused && !cancel.is_cancelled() {
            state = self.wait(state);
        }
        state.resumed_at
    }
}

/// Dials the daemon at `socket`, and gives the connection once both have said hello on it.
fn greet(
    shared: &Shared,
    machine: &str,
    socket: &Path,
    window_bytes: usize,
) -> Result<(UnixStream, WorkHello), String> {
    let client = format!("zeno-daemon {} work", env!("CARGO_PKG_VERSION"));
    let (mut stream, _) = zeno_daemon_client::dial(socket, ConnectionKind::Work, &client)
        .map_err(|error| error.to_string())?;
    say_hello(shared, machine, &mut stream, window_bytes)
        .map_err(|error| format!("it could not be written to: {error}"))?;
    let theirs = heard_hello(&mut stream)?;
    Ok((stream, theirs))
}

/// What this daemon says of itself on a connection to `machine`.
fn our_hello(shared: &Shared, machine: &str, window_bytes: usize) -> WorkHello {
    let us = shared.api.source();
    let (programs, programs_through) = shared.work.followed.on(machine);
    WorkHello {
        name: shared.peers.us().to_string(),
        daemon: us.daemon,
        instance: us.instance,
        window_bytes: u32::try_from(window_bytes).unwrap_or(u32::MAX),
        took_over: shared.work.took_over.load(Ordering::Relaxed),
        programs,
        programs_through,
    }
}

fn lifetime(hello: &WorkHello) -> Lifetime {
    let daemon = Arc::from(hello.daemon.as_str());
    Lifetime { daemon, instance: hello.instance, took_over: hello.took_over }
}

fn say_hello(
    shared: &Shared,
    machine: &str,
    stream: &mut UnixStream,
    window_bytes: usize,
) -> std::io::Result<()> {
    let hello = our_hello(shared, machine, window_bytes);
    connection::send(stream, &WorkFrame { stream: 0, frame: Some(Frame::Hello(hello)) })
}

fn heard_hello(stream: &mut UnixStream) -> Result<WorkHello, String> {
    let _ = stream.set_read_timeout(Some(HELLO_WITHIN));
    let frame = connection::receive::<WorkFrame>(stream)?;
    let _ = stream.set_read_timeout(None);
    match frame.and_then(|frame| frame.frame) {
        Some(Frame::Hello(hello)) => Ok(hello),
        _ => Err("the other daemon did not say hello".to_string()),
    }
}
