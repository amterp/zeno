//! Copying the usage records of each SSH machine's daemon to this one, beside the app's own, so
//! that `muster telemetry` reads them all.
//!
//! Nothing here logs or stores what the config file calls a machine, which is the person's word.
//! A machine is called what its daemon named itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, ErrorKind};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, TryLockError, mpsc};
use std::time::{Duration, Instant};

use muster_core::composition::DaemonId;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::mirror::backend::Health;
use muster_core::telemetry::{Cursor, Locked, Mirror, Part, TelemetrySettings, is_kept};
use muster_daemon_proto as proto;
use proto::connection;

use super::{SESSION, machine_links, now_ms, patience};
use crate::proto::TelemetrySyncedMachine;

/// How often a machine that stays connected is copied from. One that connects is at once.
const GATHER_EVERY: Duration = Duration::from_mins(15);

/// The most a daemon puts in one answer.
const PART_BYTES: u32 = 256 * 1024;

/// How long one answer may take, a part of that size over a slow connection included.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

/// How long [`sync`] waits for every machine. The command that asks gives up after a minute.
const SYNCED_WITHIN: Duration = Duration::from_secs(50);

static GATHERING: Mutex<Gathering> = Mutex::new(Gathering::nothing(0));
static DUE: Condvar = Condvar::new();

struct Gathering {
    /// The app's own records, which the copies go under. None until a config has been read, and
    /// for an app that records nothing.
    directory: Option<PathBuf>,
    settings: TelemetrySettings,
    /// Whether to copy now rather than when [`GATHER_EVERY`] is up.
    due: bool,
    /// Goes up at each [`forget`], which ends the thread that was started before it.
    generation: u64,
    /// Held while a machine is being copied from.
    turns: BTreeMap<DaemonId, Arc<Mutex<()>>>,
    /// The machines whose last copy failed, so that each is logged once until it works again.
    failing: BTreeSet<DaemonId>,
}

impl Gathering {
    const fn nothing(generation: u64) -> Gathering {
        Gathering {
            directory: None,
            settings: TelemetrySettings { enabled: false, retain_days: 0, max_disk_mb: 0 },
            due: false,
            generation,
            turns: BTreeMap::new(),
            failing: BTreeSet::new(),
        }
    }
}

fn gathering() -> std::sync::MutexGuard<'static, Gathering> {
    poison::lock(&GATHERING, "telemetry gathering")
}

/// Takes the settings, and starts copying to `directory` if nothing is yet.
pub(super) fn configured(directory: &Path, settings: TelemetrySettings) {
    let mut gathering = gathering();
    gathering.due |= settings.enabled && !gathering.settings.enabled;
    gathering.settings = settings;
    if gathering.directory.is_none() {
        gathering.directory = Some(directory.to_path_buf());
        let generation = gathering.generation;
        on_a_thread(move || keep_gathering(generation));
    }
    DUE.notify_all();
}

/// Copies from every machine now: `daemon`, if it is one of them, has just connected.
pub(super) fn connected(daemon: &DaemonId) {
    if poison::lock(&SESSION, "session").remote(daemon) {
        gathering().due = true;
        DUE.notify_all();
    }
}

/// Back to copying nothing, for a [`super::reset`].
pub(super) fn forget() {
    let mut gathering = gathering();
    let generation = gathering.generation + 1;
    *gathering = Gathering::nothing(generation);
    DUE.notify_all();
}

fn on_a_thread(run: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new().name("muster-telemetry-gather".into()).spawn(run);
    if let Err(error) = spawned {
        log::warn(
            "telemetry.gather.no_thread",
            fields! {
                "error" => error,
                "impact" => "usage records on SSH machines are not copied here, so `muster \
                             telemetry` leaves out what is new in them",
                "check" => "whether this process is out of threads",
            },
        );
    }
}

fn keep_gathering(generation: u64) {
    loop {
        let (directory, settings) = {
            let waiting =
                |gathering: &mut Gathering| !gathering.due && gathering.generation == generation;
            let (mut gathering, _) = DUE
                .wait_timeout_while(gathering(), GATHER_EVERY, waiting)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if gathering.generation != generation {
                return;
            }
            gathering.due = false;
            let Some(directory) = gathering.directory.clone() else { return };
            (directory, gathering.settings)
        };
        prune(&directory, settings.retain_days);
        // Turning recording off keeps what is already here and adds nothing to it.
        if !settings.enabled {
            continue;
        }
        for machine in machines().into_iter().filter(|machine| machine.connected) {
            // A thread each, so that a machine that has stopped answering holds up no other.
            let directory = directory.clone();
            on_a_thread(move || gather_if_idle(&machine, &directory, generation));
        }
    }
}

fn prune(directory: &Path, retain_days: u32) {
    let now_ms = now_ms();
    let pruned = Mirror::all(directory).and_then(|mirrors| {
        mirrors.iter().try_for_each(|mirror| mirror.prune(now_ms, retain_days))
    });
    if let Err(error) = pruned {
        log::warn(
            "telemetry.gather.not_pruned",
            fields! {
                "error" => error.kind(),
                "impact" => "copies of other machines' usage records are kept for longer than \
                             `retain_days` says",
                "check" => "the permissions of the `remote` directory beside this app's own \
                            records",
            },
        );
    }
}

/// An SSH machine this app is attached to.
struct Machine {
    daemon: DaemonId,
    socket: PathBuf,
    connected: bool,
}

fn machines() -> Vec<Machine> {
    let session = poison::lock(&SESSION, "session");
    session
        .backends
        .iter()
        .filter(|(_, backend)| backend.remote_host.is_some())
        .map(|(daemon, backend)| Machine {
            daemon: daemon.clone(),
            socket: PathBuf::from(&backend.socket_path),
            connected: poison::lock(&backend.mirror, "mirror").health() == Health::Connected,
        })
        .collect()
}

fn turn(daemon: &DaemonId) -> Arc<Mutex<()>> {
    Arc::clone(gathering().turns.entry(daemon.clone()).or_default())
}

fn gather_if_idle(machine: &Machine, directory: &Path, generation: u64) {
    let turn = turn(&machine.daemon);
    let _turn = match turn.try_lock() {
        Ok(turn) => turn,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    gather(machine, directory, Asker { generation, asked_for: false });
}

/// What a copy goes on for, read again before each part, since a save of the config file may have
/// turned recording off or shortened what is kept.
#[derive(Debug, Clone, Copy)]
struct Asker {
    generation: u64,
    /// By the person, which goes on while recording is off.
    asked_for: bool,
}

impl Asker {
    /// The `retain_days` to copy by now, or none once the copy is no longer wanted.
    fn retain_days(self) -> Option<u32> {
        let gathering = gathering();
        (gathering.generation == self.generation && (self.asked_for || gathering.settings.enabled))
            .then_some(gathering.settings.retain_days)
    }
}

/// Copies from every SSH machine now, and says what came of each, by its name in the config file.
/// Done even while recording is turned off, since the person asked for it.
pub(crate) fn sync() -> Result<Vec<TelemetrySyncedMachine>, String> {
    let (directory, asker) = {
        let gathering = gathering();
        let directory = gathering
            .directory
            .clone()
            .ok_or("This Muster keeps no usage records, so it copied none from other machines.")?;
        (directory, Asker { generation: gathering.generation, asked_for: true })
    };
    let (answers, answered) = mpsc::channel();
    let mut synced: BTreeMap<String, TelemetrySyncedMachine> = machine_links::machines()
        .into_iter()
        .map(|daemon| (daemon, "Muster is not connected to it."))
        .chain(machines().into_iter().map(|machine| {
            let daemon = machine.daemon.to_string();
            if !machine.connected {
                return (daemon, "Muster is not connected to it.");
            }
            let (answers, directory) = (answers.clone(), directory.clone());
            on_a_thread(move || {
                let turn = turn(&machine.daemon);
                let _turn = poison::lock(&turn, "telemetry gathering of one machine");
                let copied = gather(&machine, &directory, asker);
                let _ = answers.send((machine.daemon.to_string(), copied));
            });
            (daemon, "It is still being copied, which goes on in the background.")
        }))
        .map(|(daemon_id, problem)| {
            let unanswered = TelemetrySyncedMachine {
                daemon_id: daemon_id.clone(),
                problem: problem.to_string(),
                ..TelemetrySyncedMachine::default()
            };
            (daemon_id, unanswered)
        })
        .collect();
    // So that the channel closes once every machine has answered.
    drop(answers);
    let until = Instant::now() + SYNCED_WITHIN;
    while let Ok((daemon_id, copied)) =
        answered.recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        synced.insert(
            daemon_id.clone(),
            TelemetrySyncedMachine {
                daemon_id,
                machine: copied.machine,
                events: u32::try_from(copied.events).unwrap_or(u32::MAX),
                bytes: copied.bytes,
                problem: copied.failure.map(|failure| failure.to_string()).unwrap_or_default(),
            },
        );
    }
    Ok(synced.into_values().collect())
}

/// What copying from one machine came to, also when it failed part way.
#[derive(Debug, Default)]
struct Copied {
    /// What its daemon named itself. Empty when it never said.
    machine: String,
    events: u64,
    bytes: u64,
    failure: Option<Failure>,
}

fn gather(machine: &Machine, directory: &Path, asker: Asker) -> Copied {
    let mut copied = Copied::default();
    copied.failure = copy(&machine.socket, directory, asker, &mut copied).err();
    let mut gathering = gathering();
    match &copied.failure {
        None => {
            if gathering.failing.remove(&machine.daemon) {
                log::info("telemetry.gather.works_again", fields! { "machine" => copied.machine });
            }
        }
        // A daemon from before there were records has none to leave out.
        Some(Failure::TooOld(_)) => {}
        Some(failure) => {
            if gathering.failing.insert(machine.daemon.clone()) {
                log::warn(
                    "telemetry.gather.failed",
                    fields! {
                        "machine" => if copied.machine.is_empty() {
                            "unknown"
                        } else {
                            &copied.machine
                        },
                        "why" => failure.kind(),
                        "impact" => "`muster telemetry` leaves out what is new on that machine \
                                     until copying from it works again, which Muster goes on \
                                     trying",
                        "check" => "`muster telemetry sync`, which says in full what is wrong",
                    },
                );
            }
        }
    }
    copied
}

#[derive(Debug)]
enum Failure {
    TooOld(String),
    Unanswered(String),
    Refused(String),
    Unnamed,
    /// The name of a file its daemon has and did not send.
    Unreadable(String),
    Unwritable(io::Error),
}

impl Failure {
    /// For the log, which must not hold what an error's text can: a path with the person's name
    /// for the machine in it.
    fn kind(&self) -> String {
        match self {
            Failure::TooOld(_) => "its daemon is too old".to_string(),
            Failure::Unanswered(_) => "its daemon did not answer".to_string(),
            Failure::Refused(_) => "its daemon refused".to_string(),
            Failure::Unnamed | Failure::Unreadable(_) => self.to_string(),
            Failure::Unwritable(error) => {
                format!("the copy could not be written: {}", error.kind())
            }
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::TooOld(why) | Failure::Refused(why) => formatter.write_str(why),
            Failure::Unanswered(why) => write!(formatter, "its daemon did not answer: {why}"),
            Failure::Unnamed => {
                formatter.write_str("its daemon gave no name of the kind Muster draws for one")
            }
            Failure::Unreadable(name) => write!(formatter, "its daemon could not read {name}"),
            Failure::Unwritable(error) => {
                write!(formatter, "the copy here could not be written: {error}")
            }
        }
    }
}

/// Copies what is new in each file of the daemon at `socket`, counting into `copied` as it goes.
///
/// On a connection of its own, so that nothing typed waits behind a part of a file.
fn copy(socket: &Path, directory: &Path, asker: Asker, copied: &mut Copied) -> Result<(), Failure> {
    let unanswered = |error: &dyn fmt::Display| Failure::Unanswered(error.to_string());
    let (mut stream, welcome) =
        muster_daemon_client::dial(socket, proto::ConnectionKind::Control, "muster telemetry")
            .map_err(|error| unanswered(&error))?;
    let within = Some(patience(ANSWER_WITHIN));
    stream
        .set_read_timeout(within)
        .and_then(|()| stream.set_write_timeout(within))
        .map_err(|error| unanswered(&error))?;
    let too_old = proto::version::too_old(
        "its daemon",
        welcome.protocol.as_ref(),
        proto::version::PULL_TELEMETRY,
        "hand out its usage records",
        "copied",
    );
    if let Some(too_old) = too_old {
        return Err(Failure::TooOld(too_old));
    }

    let held = pull(&mut stream, Vec::new())?;
    let mirror = Mirror::of(directory, &held.daemon).ok_or(Failure::Unnamed)?;
    copied.machine = held.daemon;
    let mut wanted = held.available_files;

    // One file that cannot be copied does not cost the others.
    let mut failure = None;
    while let Some(retain_days) = asker.retain_days() {
        let now_ms = now_ms();
        wanted.retain(|name| is_kept(name, now_ms, retain_days));
        if wanted.is_empty() {
            break;
        }
        let locked = mirror.lock().map_err(Failure::Unwritable)?;
        let mut cursors = BTreeMap::new();
        for name in wanted.drain(..) {
            match locked.cursor(&name) {
                Ok(cursor) => drop(cursors.insert(name, cursor)),
                Err(error) => drop(failure.get_or_insert(Failure::Unwritable(error))),
            }
        }
        if cursors.is_empty() {
            break;
        }
        let parts = cursors.iter().map(|(name, cursor)| proto::TelemetryFileCursor {
            name: name.clone(),
            offset: cursor.offset,
            file_id: cursor.file_id.clone(),
        });
        let pulled = pull(&mut stream, parts.collect())?;
        let Some(retain_days) = asker.retain_days() else { break };
        let unsent = pulled.available_files.iter().find(|name| {
            cursors.contains_key(*name) && !pulled.chunks.iter().any(|chunk| chunk.name == **name)
        });
        if let Some(name) = unsent {
            failure.get_or_insert(Failure::Unreadable(name.clone()));
        }
        let mut grew = false;
        for chunk in pulled.chunks {
            if !is_kept(&chunk.name, now_ms, retain_days) {
                continue;
            }
            let Some(cursor) = cursors.get(&chunk.name) else { continue };
            match add(&locked, cursor, &chunk) {
                Ok(true) => {
                    grew = true;
                    copied.bytes += chunk.bytes.len() as u64;
                    copied.events += events_in(&chunk, cursor);
                }
                Ok(false) => {}
                Err(error) => {
                    failure.get_or_insert(Failure::Unwritable(error));
                    continue;
                }
            }
            if chunk.has_more {
                wanted.push(chunk.name);
            }
        }
        // What is left is a line its daemon is still writing.
        if !grew {
            break;
        }
    }
    failure.map_or(Ok(()), Err)
}

fn add(locked: &Locked, cursor: &Cursor, chunk: &proto::TelemetryFileChunk) -> io::Result<bool> {
    let from = if chunk.reset { 0 } else { cursor.offset };
    if from + chunk.bytes.len() as u64 != chunk.next_offset {
        return Err(io::Error::new(ErrorKind::InvalidData, "its daemon sent another part"));
    }
    locked.add(
        cursor,
        Part {
            name: &chunk.name,
            file_id: &chunk.file_id,
            reset: chunk.reset,
            bytes: &chunk.bytes,
        },
    )
}

/// How many events a part holds: its lines, less the header a file begins with.
fn events_in(chunk: &proto::TelemetryFileChunk, cursor: &Cursor) -> u64 {
    let line_ends = chunk.bytes.split(|byte| *byte == b'\n').count() as u64 - 1;
    line_ends - u64::from(chunk.reset || cursor.offset == 0)
}

fn pull(
    stream: &mut UnixStream,
    cursors: Vec<proto::TelemetryFileCursor>,
) -> Result<proto::TelemetryPull, Failure> {
    let asked = proto::PullTelemetry { cursors, max_bytes: PART_BYTES };
    let request = proto::Request {
        id: 1,
        service: Some(proto::request::Service::Session(proto::SessionRequest {
            request: Some(proto::session_request::Request::PullTelemetry(asked)),
        })),
    };
    connection::send(stream, &request).map_err(|error| Failure::Unanswered(error.to_string()))?;
    match connection::receive::<proto::ControlMessage>(stream).map_err(Failure::Unanswered)? {
        Some(proto::ControlMessage {
            message: Some(proto::control_message::Message::Answer(answer)),
        }) => match answer.detail {
            Some(proto::answer::Detail::TelemetryPull(pulled)) => Ok(pulled),
            _ => Err(Failure::Refused(answer.reason)),
        },
        _ => Err(Failure::Unanswered("it hung up".to_string())),
    }
}
