//! zeno-daemon: the process that owns every pane's PTY on one machine, and outlives the app
//! (MIP-3, Fencil: own-daemon-replacing-herdr).
//!
//! It runs in the foreground. Whoever starts it - Launch Services on the Mac, `setsid` over ssh,
//! a test harness - decides how it is detached; this binary only serves its socket until it is
//! told to stop.

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod api;
mod attention;
mod attribution;
mod canvas;
mod capture;
mod clock;
mod command_status;
mod compaction;
mod control;
mod copies;
mod core_actions;
mod counted;
mod crash;
mod daemon_log;
mod data;
mod delegate;
mod delegation;
mod descriptors;
mod detect;
mod drops;
mod effects;
mod ends_with;
mod episodes;
mod facts;
mod forwards;
mod handoff;
mod hold;
mod images;
mod input;
mod kill;
mod list_find;
mod machine_links;
mod messages;
mod operations;
mod overlays;
mod own_app;
mod pane;
mod pane_files;
mod pane_history;
mod pane_ports;
mod pane_program;
mod pane_screen;
mod pane_types;
mod pane_view;
mod persist;
mod plugins;
mod post_history;
mod priority;
mod process;
mod program_resume;
mod program_status;
mod programs;
mod pty;
mod ready_line;
mod replace;
mod report;
mod restart;
mod rows;
mod rows_input;
mod schedules;
mod screen;
mod scrollback;
mod scrollback_compression;
mod scrollback_save;
mod sending;
mod server;
mod session;
mod session_name;
mod session_start;
mod settle;
mod shell_integration;
mod spawn;
mod ssh;
mod state_since;
mod stream;
mod tab_layout;
mod telemetry;
#[cfg(debug_assertions)]
mod test_clock;
mod test_hold;
mod test_type;
mod test_work;
mod tree;
mod unread;
mod verbs;
mod work;
mod workspace;
mod writer;

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto::install;

use crate::daemon_log::DaemonLog;
use crate::persist::Persister;
use crate::server::Socket;
use crate::session::{Places, Saved, Shared, Stop, Stopping};

// musl's own allocator serializes every allocation on one lock, and the daemon allocates from a
// thread per pane (MIP-3, section 12). macOS's allocator does not have that problem.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Exit status of a daemon that found another already serving its socket. Whoever started it
/// dials that one instead.
const ALREADY_SERVING: u8 = 3;

/// How long a stopping daemon waits for its state to be written before it exits anyway.
const LAST_WRITE: Duration = Duration::from_secs(5);

/// How long a stopping daemon waits for every API connection to be told it is stopping.
const API_FLUSH: Duration = Duration::from_secs(1);

/// How long a daemon that has handed its panes over, and is asked to stop, waits for the handoff
/// thread to finish telling its subscribers: that thread's own flush, and its requester's.
const HANDED_OFF_FLUSH: Duration = Duration::from_secs(4);

const USAGE: &str = "usage: zeno-daemon [--socket PATH] [--data DIR] [--extras DIR] [--launch TOKEN] [--no-scripts]\n       zeno-daemon report ...\n       \
    zeno-daemon delegate ...\n       \
    zeno-daemon replace ...\n       \
    zeno-daemon session-start\n\n\
    Serves Zeno's panes on this machine. Without --socket, listens where this install's \
    daemon listens: $ZENO_HOME/daemon/<install>.sock. Its log and its saved tabs are beside \
    the socket, as <name>.log and <name>.state.json; ZENO_LOG=0 turns the log off. Without \
    --data, gives its shells the zeno-daemon-data directory beside its executable, or in \
    the bundle's Contents/Resources for one in a bundle. It detects the harnesses Zeno ships \
    from the harnesses/ directory of --extras, else of the extras directory its install keeps \
    beside it. ZENO_DAEMON_ENDS_WITH=<pid> \
    stops it once that process exits, as a test harness asks. --launch \
    is repeated to every client in its welcome, so whoever started it can tell it from a \
    daemon somebody else started on the same socket. --no-scripts, or ZENO_NO_SCRIPTS=1, runs \
    the built-in plugins only, to put a broken init.lua out of the way. `report` \
    tells the daemon of the pane it runs in what the agent there says about itself; \
    `zeno-daemon report --help` says how. `delegate` mints or revokes a delegated attachment \
    token (`ZENO_PANE_TOKEN`) for an out-of-process-group worker; `zeno-daemon delegate \
    --help` says how. `replace` hands a running daemon's panes to another \
    daemon without ending any; `zeno-daemon replace --help` says how. `session-start` prints \
    what a harness's session-start hook tells the agent in this pane about Zeno.";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("report") => return report::run(std::env::args().skip(2)),
        Some("delegate") => return delegate::run(std::env::args().skip(2)),
        Some("replace") => return replace::run(std::env::args().skip(2)),
        Some("session-start") => return session_start::run(std::env::args().skip(2)),
        Some("ssh") => return ssh::run(std::env::args().skip(2)),
        Some("exec-resume") => return program_resume::exec(std::env::args_os().skip(2)),
        Some("resume-shell") => return program_resume::shell(std::env::args_os().skip(2)),
        Some("run-schedule") => return schedules::runner(std::env::args_os().skip(2)),
        _ => {}
    }
    let mut arguments = std::env::args().skip(1);
    let mut socket = None;
    let mut data = None;
    let mut handoff = None;
    let mut started_again = None;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--socket" => match arguments.next() {
                Some(path) => socket = Some(PathBuf::from(path)),
                None => return usage("--socket needs a path"),
            },
            "--data" => match arguments.next() {
                Some(path) => data = Some(PathBuf::from(path)),
                None => return usage("--data needs a directory"),
            },
            "--extras" => match arguments.next() {
                Some(path) => detect::set_extras(PathBuf::from(path)),
                None => return usage("--extras needs a directory"),
            },
            "--launch" => match arguments.next() {
                Some(token) => {
                    server::set_launch(token);
                    own_session();
                }
                None => return usage("--launch needs a token"),
            },
            // Given only by a daemon starting its successor (`handoff.rs`).
            "--handoff" => match arguments.next().and_then(|fd| fd.parse::<i32>().ok()) {
                Some(fd) => handoff = Some(fd),
                None => return usage("--handoff needs a descriptor number"),
            },
            "--no-scripts" => {
                plugins::NO_SCRIPTS.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            "--version" => {
                // Said even when the check fails, so that an installer can tell which install a
                // damaged app is of, and mend it.
                let said = own_app::version();
                println!("{said}");
                if let Err(why) = own_app::check_main(&said) {
                    eprintln!("zeno-daemon: {why}");
                    return ExitCode::FAILURE;
                }
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => match own_app::Before::said_by(other) {
                Some(before) => started_again = Some(before),
                None => return usage(&format!("{other} is not an option")),
            },
        }
    }
    let Some(socket) = socket.or_else(|| {
        install::zeno_home(|name| std::env::var(name).ok()).map(|home| install::socket_path(&home))
    }) else {
        return usage("neither ZENO_HOME nor HOME is set, so there is no default socket");
    };

    // Before anything below, all of which starting again would throw away.
    let own_app = own_app::take(started_again, handoff.is_some());
    // Before any thread exists, so every thread inherits the mask and only the one waiting for
    // these signals ever receives them.
    let signals = block_signals();
    // Before any pane exists, since each inherits it. A successor inherits it from the daemon
    // it takes over from.
    let descriptors = descriptors::raise_limit();
    let ran = match handoff {
        Some(link) => take_over(link, &socket, data.as_deref(), signals, &own_app),
        None => run(&socket, data.as_deref(), signals, descriptors, &own_app),
    };
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::AlreadyServing) => {
            eprintln!("zeno-daemon: {} {}", install::ANOTHER_SERVES, socket.display());
            ExitCode::from(ALREADY_SERVING)
        }
        Err(Failure::Other(message)) => {
            eprintln!("zeno-daemon: {message}");
            log::error("daemon.failed", fields! { "error" => message });
            ExitCode::FAILURE
        }
    }
}

/// A daemon a client started takes a session of its own, so neither the app quitting nor the
/// terminal it was started from closing takes every agent with it. Here rather than in the
/// client, whose spawn must stay free of `pre_exec` (`zeno-daemon-client`'s `launch::spawn`
/// says why). One that already leads a session - started by Launch Services, or by `setsid`
/// over ssh - is refused with EPERM, and is already where this would put it.
fn own_session() {
    // SAFETY: setsid takes no pointers and changes only this process's session.
    unsafe {
        libc::setsid();
    }
}

fn usage(problem: &str) -> ExitCode {
    eprintln!("zeno-daemon: {problem}\n{USAGE}");
    ExitCode::from(2)
}

enum Failure {
    AlreadyServing,
    Other(String),
}

fn run(
    socket: &Path,
    data: Option<&Path>,
    signals: libc::sigset_t,
    descriptors: std::io::Result<libc::rlim_t>,
    own_app: &own_app::OwnApp,
) -> Result<(), Failure> {
    #[cfg(debug_assertions)]
    test_clock::hold_if_asked().map_err(Failure::Other)?;
    refuse_anything_but_a_socket(socket)?;
    let claim = claim(socket)?;
    // Only once the socket is this daemon's: the log beside it has one writer, and a second
    // daemon turned away must not touch it.
    let log = DaemonLog::start(socket, false);
    let unended = log.as_ref().and_then(|log| log.previous_unended());
    // Logged as daemon.failed on the way out, with the message saying what is missing.
    let data = data::Data::locate(data).map_err(Failure::Other)?;
    let listener = listen(socket)?;
    let socket = Socket::new(socket.to_path_buf(), listener, claim, false).map_err(|error| {
        Failure::Other(format!("could not set up {}: {error}", socket.display()))
    })?;

    // Before anything starts a thread, which may log something of its own first: this is the
    // first record of the run, and so the first a client's connection can follow.
    daemon_log::lifecycle(
        "daemon.started",
        fields! {
            "socket" => socket.path.display(),
            "version" => env!("CARGO_PKG_VERSION"),
            "install" => install::INSTALL,
            "descriptors" => descriptors.as_ref().copied().unwrap_or_default(),
        },
    );
    if let Err(error) = descriptors {
        log::warn(
            "daemon.descriptors.not_raised",
            fields! {
                "error" => error,
                "impact" => "a pane's programs may hold fewer files open than in a terminal, \
                             and a build or a language server can fail with too many open files",
                "check" => "`launchctl limit maxfiles`",
            },
        );
    }
    if let Some(last) = unended {
        log::warn(
            "daemon.previous.unclean",
            fields! {
                "last_record_at" => last.time,
                "last_event" => last.event,
                "impact" => "the daemon before this one was killed or crashed rather than \
                             stopping, so it saved nothing on the way out: what changed in its \
                             last second is lost",
                "check" => "what ended it at about last_record_at: the machine shutting down or \
                            restarting, a zeno-daemon crash report, or the system log for a \
                            kill",
            },
        );
    }

    let (stopping, stop) = mpsc::channel();
    let inherited: Vec<_> = std::env::vars_os().collect();
    let places = Places::of_this_process(&socket.path, data, log);
    let (saved, state, state_known) = saved(&socket.path);
    let persister = Arc::clone(&saved.persister);
    let shared = Shared::new(instance(), stopping.clone(), inherited, places, saved, socket);
    shared.canvases.initialize_saved(persister.path(), state_known, state.as_ref());
    if shared.canvases.can_collect() {
        shared.canvases.sweep(std::iter::empty());
    }
    shared.point_link();
    // Before the restore, which brings the saved panes back on a thread of its own and is not
    // waited for: until it ends, a wake for a pane not yet back is held for it.
    shared.messages().recover_unsent_rings();
    shared.start_doorbell();
    // Before the plugins load and the panes come back, either of which can fail.
    shared.telemetry.start();
    // Before the restore too, so that a plugin is told of each pane as it comes back.
    let how = if state.is_some() { plugins::Started::Restored } else { plugins::Started::Fresh };
    shared.plugins.start(Arc::downgrade(&shared), how, Vec::new());
    shared.schedules.start(Arc::downgrade(&shared));
    session::workspace::start(&shared);
    #[cfg(debug_assertions)]
    test_clock::serves(&shared);
    serve(&shared, signals, stopping).map_err(Failure::Other)?;
    machine_links::MachineLinks::start(&shared);
    test_type::start(&shared);
    test_work::start(&shared);
    own_app::say(&shared, own_app);

    // Once the socket is served: a shell starting in a directory on a hung mount must not keep
    // the daemon from answering.
    match state {
        Some(state) => {
            let restoring = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("restore".to_string())
                .spawn(move || session::restore(&restoring, state))
                .map_err(|error| {
                    Failure::Other(format!("could not start the restore thread: {error}"))
                })?;
        }
        None => persister.arm(),
    }

    wait(&shared, &stop, &persister);
    Ok(())
}

/// Serves in place of the daemon that started this one to hand over its panes.
fn take_over(
    link: i32,
    socket: &Path,
    data: Option<&Path>,
    signals: libc::sigset_t,
    own_app: &own_app::OwnApp,
) -> Result<(), Failure> {
    #[cfg(debug_assertions)]
    test_clock::hold_if_asked().map_err(Failure::Other)?;
    let taken = handoff::take_over(link, socket, data, signals).map_err(|why| {
        Failure::Other(format!("did not take over from the daemon on {}: {why}", socket.display()))
    })?;
    own_app::say(&taken.shared, own_app);
    wait(&taken.shared, &taken.stop, &taken.persister);
    Ok(())
}

/// Starts waiting for signals and accepting connections: from here the daemon serves.
pub(crate) fn serve(
    shared: &Arc<Shared>,
    signals: libc::sigset_t,
    stopping: Sender<Stop>,
) -> Result<(), String> {
    ends_with::watch(stopping.clone())?;
    drops::Drops::beside(&shared.socket.path).start_sweeping();
    sweep_window_sockets(&shared.socket.path);
    std::thread::Builder::new()
        .name("signals".to_string())
        .spawn(move || wait_for_signals(&signals, &stopping))
        .map_err(|error| format!("could not start the signal thread: {error}"))?;
    let accepting = Arc::clone(shared);
    std::thread::Builder::new()
        .name("accept".to_string())
        .spawn(move || server::accept(&accepting))
        .map_err(|error| format!("could not start the accept thread: {error}"))?;
    Ok(())
}

fn sweep_window_sockets(socket: &Path) {
    let Some(install) = socket.file_stem().and_then(std::ffi::OsStr::to_str) else { return };
    let beside = socket.parent().filter(|path| !path.as_os_str().is_empty());
    let Ok(entries) = std::fs::read_dir(beside.unwrap_or(Path::new("."))) else { return };
    let Ok(probe) = UnixDatagram::unbound() else { return };
    let prefix = format!("window-{install}");
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.strip_suffix(".sock"))
            .and_then(|name| name.rsplit_once('-'))
            .is_none_or(|(owner, window)| owner != prefix || window.is_empty())
        {
            continue;
        }
        let path = entry.path();
        let Ok(before) = std::fs::symlink_metadata(&path) else { continue };
        if !before.file_type().is_socket() {
            continue;
        }
        // A live stream socket rejects a datagram by type, even when its accept queue is full.
        if probe
            .connect(&path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
            && std::fs::symlink_metadata(&path).is_ok_and(|after| {
                after.file_type().is_socket()
                    && (before.dev(), before.ino()) == (after.dev(), after.ino())
            })
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Serves until told to stop, then closes every pane, unless they were handed to another
/// daemon: that one serves the socket now, so nothing of it is touched on the way out. A stop
/// asked for while a handoff runs waits for it to end.
fn wait(shared: &Shared, stop: &Receiver<Stop>, persister: &Persister) {
    let socket = &shared.socket.path;
    // Panes closed before a handoff may still have processes to kill, and nothing would kill
    // them after this daemon exits. The new daemon serves meanwhile, so waiting costs nothing.
    let handed_off = || {
        pane::wait_for_kills(pane::KILL_GRACE + Duration::from_secs(1));
        shared.work.programs_ended();
        shared.pane_programs.wait_until_ended();
        write_last_telemetry(shared);
    };
    loop {
        match stop.recv() {
            Ok(Stop::HandedOff) => return handed_off(),
            Ok(Stop::Asked) => {
                // Bound first: the lock must not be held while waiting below.
                let stopping = {
                    let _canvas = shared.canvases.exclusive();
                    shared.lock().stop_unless_replacing()
                };
                match stopping {
                    Stopping::Now => break,
                    Stopping::Deferred => {}
                    // The handoff thread is telling subscribers; its own word follows once it
                    // has.
                    Stopping::HandedOff => {
                        let _ = stop.recv_timeout(HANDED_OFF_FLUSH);
                        return handed_off();
                    }
                }
            }
            Err(_) => {
                let _canvas = shared.canvases.exclusive();
                shared.lock().close_everything();
                break;
            }
        }
    }
    test_hold::wait(test_hold::STOP);
    shared.copies.stop("the daemon is stopping, so the copy was ended");
    shared.work.stop();
    shared.machine_links.pause();
    shared.work.end_programs();
    shared.plugins.stop(true);
    shared.work.programs_ended();
    shared.pane_programs.wait_until_ended();
    shared.schedules.stop();
    // For a change whose own write failed.
    shared.workspace.save();
    // Closing every pane ended every API connection, saying why; this lets that be read.
    shared.api.flush(API_FLUSH);
    persister.wait_until_stopped(LAST_WRITE);
    // Every pane was saved as it was closed. One not written in time keeps its last save.
    if !shared.scrollback.flush(scrollback::LAST_SAVE) {
        log::warn(
            "daemon.scrollback.stopped_unsaved",
            fields! {
                "impact" => "some panes come back with the scrollback of their last save, not \
                             of this moment",
                "check" => "whether the disk is slow or full",
            },
        );
    }
    write_last_telemetry(shared);
    pane::wait_for_kills(pane::KILL_GRACE + Duration::from_secs(1));
    let _ = std::fs::remove_file(socket);
    daemon_log::last("daemon.stopped", fields! { "socket" => socket.display() });
}

fn write_last_telemetry(shared: &Shared) {
    if !shared.telemetry.flush(telemetry::LAST_WRITE) {
        log::warn(
            "daemon.telemetry.stopped_unwritten",
            fields! {
                "impact" => "the last of what this daemon recorded about how Zeno is used is \
                             lost",
                "check" => "whether the disk is slow or full",
            },
        );
    }
}

/// Finds the state a previous run of this daemon saved, and what to write this run's with.
///
/// A file this daemon cannot read is never replaced: one from a newer daemon is left for that
/// daemon, and one that is damaged is moved aside, so that whatever it held can still be read
/// by a person. Either way the daemon starts, empty, rather than refusing to: a daemon that will
/// not start ends no agent, but it starts none either.
fn saved(socket: &Path) -> (Saved, Option<persist::State>, bool) {
    let path = persist::path_for(socket);
    let loaded = persist::load(&path);
    let known = matches!(loaded, persist::Loaded::Nothing | persist::Loaded::State(_));
    let (disabled, state) = match loaded {
        persist::Loaded::Nothing => (false, None),
        persist::Loaded::State(state) => {
            let disabled = state.work_history_unreadable && !keep_unreadable_work_history(&path);
            (disabled, Some(*state))
        }
        persist::Loaded::Newer(version) => {
            let problem = format!(
                "{} was written by a newer zeno-daemon (format {version}; this one reads up \
                 to {}), so this daemon starts with no tabs and saves nothing over it",
                path.display(),
                persist::VERSION
            );
            eprintln!("zeno-daemon: {problem}");
            log::error(
                "daemon.state.newer",
                fields! {
                    "path" => path.display(),
                    "version" => version,
                    "impact" => problem,
                    "fix" => "run the newer daemon again to get its tabs back, or move the file \
                              away to let this one save its own",
                },
            );
            (true, None)
        }
        persist::Loaded::Corrupt(why) => match persist::move_aside(&path, "corrupt") {
            Ok(aside) => {
                log::warn(
                    "daemon.state.corrupt",
                    fields! {
                        "path" => path.display(),
                        "moved_to" => aside.display(),
                        "why" => why,
                        "impact" => "the daemon starts with no tabs; the file is kept where it \
                                     was moved",
                        "check" => "whether something other than the daemon edited the file, \
                                    or the disk it is on is failing",
                    },
                );
                (false, None)
            }
            Err(error) => {
                log::error(
                    "daemon.state.corrupt",
                    fields! {
                        "path" => path.display(),
                        "why" => why,
                        "error" => error,
                        "impact" => "the file could not be moved aside, so the daemon starts \
                                     with no tabs and saves nothing over it",
                        "check" => "the permissions on the file and its directory",
                    },
                );
                (true, None)
            }
        },
        persist::Loaded::Unreadable(error) => {
            log::error(
                "daemon.state.unreadable",
                fields! {
                    "path" => path.display(),
                    "error" => error,
                    "impact" => "the daemon starts with no tabs and saves nothing over the file",
                    "check" => "the permissions on the file and its directory",
                },
            );
            (true, None)
        }
    };
    let settings = state.as_ref().map(|state| state.settings.clone());
    let pane_operations =
        state.as_ref().map(|state| state.pane_operations.clone()).unwrap_or_default();
    // The process groups a closed pane's close hung up were this daemon's predecessor's, and are
    // gone with it; their numbers may be another program's by now.
    let closed_panes = state
        .as_ref()
        .map(|state| {
            let closed = state.closed_panes.iter().cloned();
            closed.map(|closed| persist::ClosedPane { groups: Vec::new(), ..closed }).collect()
        })
        .unwrap_or_default();
    let restoring = state.is_some();
    let persister = Persister::new(path, disabled);
    (Saved { persister, settings, pane_operations, closed_panes, restoring }, state, known)
}

fn keep_unreadable_work_history(path: &Path) -> bool {
    match persist::keep_aside(path) {
        Ok(backup) => {
            log::info(
                "daemon.state.work_history_recovery",
                fields! { "saved_state" => backup.display() },
            );
            true
        }
        Err(error) => {
            log::error(
                "daemon.state.work_history_recovery_failed",
                fields! {
                    "path" => path.display(),
                    "error" => error,
                    "impact" => "the panes restore, and this daemon keeps the original state file without replacing it",
                },
            );
            false
        }
    }
}

/// Refuses a path that holds something other than a socket, because binding replaces what is
/// there: a mistyped `--socket` must not delete somebody's file.
fn refuse_anything_but_a_socket(socket: &Path) -> Result<(), Failure> {
    match std::fs::symlink_metadata(socket) {
        Ok(found) if !found.file_type().is_socket() => Err(Failure::Other(format!(
            "{} is not a socket, and listening there would replace it; name a path that is \
             free or holds a socket",
            socket.display()
        ))),
        _ => Ok(()),
    }
}

/// Takes the lock that makes this the one daemon on `socket`, held until the process exits.
///
/// A lock file beside the socket rather than a probe of the socket itself: two daemons started
/// at the same moment would both find nothing listening, and the second to bind would take the
/// socket from the first while the first went on running, unreachable. The kernel drops the lock
/// when the process ends, however it ends.
fn claim(socket: &Path) -> Result<File, Failure> {
    let directory = socket.parent().unwrap_or(Path::new("."));
    if !directory.exists() {
        std::fs::create_dir_all(directory).map_err(|error| {
            Failure::Other(format!("could not create {}: {error}", directory.display()))
        })?;
        // Only the directory this made: a socket's directory somebody chose is theirs to set.
        let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
    }
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    let lock =
        File::options().create(true).truncate(false).write(true).open(&path).map_err(|error| {
            Failure::Other(format!("could not open {}: {error}", Path::new(&path).display()))
        })?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
        let error = std::io::Error::last_os_error();
        return Err(if error.kind() == std::io::ErrorKind::WouldBlock {
            Failure::AlreadyServing
        } else {
            Failure::Other(format!("could not lock {}: {error}", Path::new(&path).display()))
        });
    }
    Ok(lock)
}

/// Binds the socket, replacing one a daemon that ended without cleaning up left behind. Only
/// the holder of the claim gets here, so whatever is at that path is not serving anyone.
fn listen(socket: &Path) -> Result<UnixListener, Failure> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).map_err(|error| {
        Failure::Other(format!("could not listen on {}: {error}", socket.display()))
    })?;
    // Anyone who can dial this socket can type into every pane, so it is the user's alone.
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        Failure::Other(format!("could not restrict {}: {error}", socket.display()))
    })?;
    Ok(listener)
}

/// A number naming this run of the daemon, so a client can tell sequence numbers from two runs
/// apart. The clock and the pid together, because either alone repeats.
pub(crate) fn instance() -> u64 {
    let nanos = clock::machine_wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    #[allow(clippy::cast_possible_truncation)]
    let nanos = nanos as u64;
    nanos ^ (u64::from(std::process::id()) << 40)
}

/// Blocks the signals the daemon handles, and returns the set.
///
/// Blocked and waited for rather than ignored, and the difference matters: an ignored signal
/// stays ignored across exec, so a daemon ignoring SIGHUP would start every pane deaf to the
/// hangup that closing it sends. A blocked mask is inherited across fork too, which is why
/// `pty.rs` clears it in every pane before exec.
///
/// For the same reason, anything whoever started the daemon left ignored is put back to its
/// default first. `nohup` ignores SIGHUP, and a daemon started under it would otherwise hand that
/// on to every pane. SIGPIPE stays as std set it: the daemon needs it ignored, and std restores
/// it in every child.
fn block_signals() -> libc::sigset_t {
    for signal in 1..32 {
        if [libc::SIGKILL, libc::SIGSTOP, libc::SIGPIPE].contains(&signal) {
            continue;
        }
        // SAFETY: sigaction reads and writes only the struct given, and only replaces an ignore
        // with the default.
        unsafe {
            let mut current = std::mem::zeroed::<libc::sigaction>();
            if libc::sigaction(signal, std::ptr::null(), &raw mut current) == 0
                && current.sa_sigaction == libc::SIG_IGN
            {
                let mut default = std::mem::zeroed::<libc::sigaction>();
                default.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(signal, &raw const default, std::ptr::null_mut());
            }
        }
    }
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initialises the set; sigaddset and pthread_sigmask only read and
    // write it and this thread's mask.
    unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(set.as_mut_ptr(), signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
        set.assume_init()
    }
}

fn wait_for_signals(signals: &libc::sigset_t, stopping: &Sender<Stop>) {
    loop {
        let mut signal = 0;
        // SAFETY: sigwait reads the set and writes one signal number.
        if unsafe { libc::sigwait(signals, &raw mut signal) } != 0 {
            continue;
        }
        if signal == libc::SIGHUP {
            // The terminal that started a daemon by hand closing is no reason to end every pane.
            log::info("daemon.signal.ignored", fields! { "signal" => "SIGHUP" });
            continue;
        }
        log::info("daemon.signal.stopping", fields! { "signal" => signal });
        let _ = stopping.send(Stop::Asked);
        return;
    }
}
