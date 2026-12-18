//! Reaching and starting local and SSH daemons, forwarding the window socket, and handing over
//! daemons this build's should replace.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use zeno_core::composition::{DaemonId, Endpoint};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::Minter;
use zeno_core::problems::Severity;
use zeno_daemon_client::{
    environment, handover, install as remote_install, launch, records, remote,
};
use zeno_daemon_proto::install;
use zeno_daemon_proto::launch::LAUNCH_PATIENCE;
use zeno_ssh::{Forward, Remote, Reverse, WindowForward};

use crate::command;

use local_handoffs::{LOCAL_HANDOFFS, LocalHandoff, Seen};

use super::{
    SESSION, Unattached, carried, commands_path, daemon_records_path, machine_links,
    other_installs, platform_locale, raise_problem, runnable_daemon_binary, startup,
};

pub(super) mod app_gone;
mod local_handoffs;

/// A daemon found or started, and how it is reached.
#[derive(Debug)]
pub(super) struct Reached {
    pub(super) socket_path: String,
    pub(super) remote_host: Option<String>,
    pub(super) reverse: Option<WindowForward>,
    /// Whether Zeno started it, rather than finding it already answering.
    pub(super) started: bool,
    /// What to ask of a daemon found running that the one this build carries should replace.
    pub(super) handover: Option<Handover>,
    /// Where this window answers on that daemon's machine, for a daemon on another one.
    pub(super) far_window: Option<String>,
    /// This machine's daemon, for one Zeno manages; `None` for a socket somebody named, which
    /// is theirs.
    pub(super) here: Option<Here>,
}

/// Where this machine's daemon listens, and the one this build carries.
#[derive(Debug, Clone)]
pub(super) struct Here {
    pub(super) socket: PathBuf,
    pub(super) carried: PathBuf,
}

/// Why a daemon found running is asked to hand over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Older,
    /// It is this build's version, and the app macOS charges it to is gone.
    AppGone,
}

/// A running daemon's panes, to be handed to this build's daemon once the window follows it.
#[derive(Debug)]
pub(super) struct Handover {
    reason: Reason,
    /// The daemon to hand them to, on the machine the running one is on.
    program: PathBuf,
    data: Option<PathBuf>,
    /// The version the running daemon said it is.
    running: String,
    /// Which run of that daemon was found, so that one already handed over is not asked again.
    instance: u64,
    pub(super) before_following: bool,
    /// For a daemon on another machine, how to put this build's daemon there first.
    install: Option<Box<RemoteInstall>>,
    /// For this machine's daemon, the handoff an install on another machine waits for.
    local: Option<LocalHandoff>,
}

impl Handover {
    /// The run of the daemon to be asked, which the window sends nothing configurable until it
    /// is known whether that run stays (`Following::handing_over`).
    pub(super) fn instance(&self) -> u64 {
        self.instance
    }

    /// Whether to send it, which for a gone app uses up the one time this run of the app asks
    /// `daemon`. Asked only once nothing is left to wait for, so that an attach which fails
    /// before then leaves the asking to the next.
    fn may_be_sent(&self, daemon: &DaemonId) -> bool {
        self.reason != Reason::AppGone || app_gone::ASKED.first(daemon)
    }
}

/// This build's daemon, to be installed on the machine an older one runs on before that one is
/// asked to run it.
#[derive(Debug)]
struct RemoteInstall {
    remote: Remote,
    installed: remote::Installed,
    carried: remote_install::Carried,
    /// Where local handoffs stood when the master was obtained: one since took it away.
    obtained: Seen,
    /// The machine as configured, to ask the local daemon for its master again.
    host: String,
    options: Vec<String>,
    socket_path: Option<String>,
}

/// What to ask of a daemon Zeno found running rather than started, by how its version
/// compares with the one this build carries (`handover::age`).
///
/// Only a daemon Zeno manages is asked: one found at the socket this install's daemon uses.
/// A socket somebody named in the config is somebody's own daemon, and replacing it is not
/// Zeno's decision.
///
/// One of this build's own version is asked only when `app_gone`, and once for as long as the
/// app runs ([`Handover::may_be_sent`]).
fn handover_for(
    daemon: &DaemonId,
    welcome: &zeno_daemon_proto::Welcome,
    program: PathBuf,
    data: Option<PathBuf>,
    app_gone: bool,
) -> Option<Handover> {
    let running = welcome.daemon_version.clone();
    let asking = |reason, running| Handover {
        reason,
        program,
        data,
        running,
        instance: welcome.instance,
        before_following: welcome.protocol.unwrap_or_default().minor
            < zeno_daemon_proto::version::PANE_KINDS,
        install: None,
        local: None,
    };
    match handover::age(&running) {
        handover::Age::Older => Some(asking(Reason::Older, running)),
        handover::Age::Same => {
            (app_gone && !app_gone::ASKED.already(daemon)).then(|| asking(Reason::AppGone, running))
        }
        handover::Age::Newer => {
            log::info(
                "daemon.newer",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => &running,
                    "ours" => handover::OURS,
                },
            );
            None
        }
        handover::Age::Unreadable => {
            log::warn(
                "daemon.version_unreadable",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => &running,
                    "impact" => "it is adopted as it is and not asked to hand its panes to this \
                                 build's daemon, so fixes in that daemon do not reach them",
                    "check" => "which program is serving the socket; a daemon built by Zeno \
                                always says a version of three numbers",
                },
            );
            None
        }
    }
}

/// What to ask of an older daemon found running on another machine: `handover_for`, with this
/// build's daemon to be installed there first, since the older daemon is what runs it. The
/// install is left to the thread that asks, so the machine's panes do not wait for an upload.
fn remote_handover(
    daemon: &DaemonId,
    welcome: &zeno_daemon_proto::Welcome,
    forward: &Forward,
    obtained: Seen,
    socket_path: Option<&str>,
    installed: &remote::Installed,
    carried: &remote_install::Carried,
) -> Option<Handover> {
    let mut handover = handover_for(daemon, welcome, installed.binary.clone(), None, false)?;
    handover.install = Some(Box::new(RemoteInstall {
        remote: Remote::of(forward).only_master(),
        obtained,
        installed: installed.clone(),
        carried: carried.clone(),
        host: forward.host.clone(),
        options: forward.options.clone(),
        socket_path: socket_path.map(str::to_string),
    }));
    Some(handover)
}

/// Puts this build's daemon on the machine the older one runs on. A failed install costs the
/// handoff and nothing else, because the older daemon is serving already.
///
/// Made over the local daemon's SSH master, so after any local handoff in flight, over the new
/// local daemon's master when one ran since this one was obtained, and once more on a fresh
/// master when one ran during the install.
fn installed_there(daemon: &DaemonId, install: &RemoteInstall) -> bool {
    let installed = local_handoffs::install_around(
        &LOCAL_HANDOFFS,
        LAUNCH_PATIENCE,
        install.obtained,
        &install.remote,
        |master| remote::install(master, &install.installed, &install.carried),
        || {
            log::info(
                "daemon.handover.fresh_master",
                fields! {
                    "daemon" => daemon.to_string(),
                    "detail" => "the local daemon handed over, taking the SSH master the \
                                 install rides; asking the new one for its own",
                },
            );
            fresh_master(daemon, install)
        },
    );
    let Err(detail) = installed else {
        return true;
    };
    log::warn(
        "daemon.handover.uninstalled",
        fields! {
            "daemon" => daemon.to_string(),
            "detail" => detail,
            "impact" => "the older daemon there keeps serving, and is not asked to hand its \
                         panes over this launch",
            "check" => "that machine's disk space and its home directory",
        },
    );
    false
}

/// Asks a running daemon, on a thread of its own, to hand its panes to this build's daemon, and
/// then says whether `here`, where it is this machine's, has an app macOS can charge it to.
///
/// Off the window's way, because the new daemon's first launch can take most of a minute. The
/// follower already connected hears `Replaced` and connects again by itself. Asked once, and
/// not again until the next launch: a daemon that refused keeps every pane exactly as it was,
/// and asking again in a loop would only repeat the refusal.
pub(super) fn hand_over_later(
    daemon: &DaemonId,
    socket: String,
    handover: Handover,
    here: Option<Here>,
) {
    let (unasked, instance, local) = (daemon.clone(), handover.instance, handover.local.is_some());
    let daemon = daemon.clone();
    let spawned =
        std::thread::Builder::new().name(format!("zeno-handover-{daemon}")).spawn(move || {
            if handover.install.as_deref().is_some_and(|install| !installed_there(&daemon, install))
                || !finished_restoring(&daemon)
                || !handover.may_be_sent(&daemon)
            {
                staying(&daemon, handover.instance, handover.local.is_some());
                if let Some(here) = here {
                    app_gone::look(&here);
                }
                return;
            }
            let asked = ask_to_hand_over(&daemon, &socket, &handover);
            if asked.is_err() {
                staying(&daemon, handover.instance, handover.local.is_some());
            }
            if let Some(here) = here {
                app_gone::look(&here);
            }
            said_how_it_went(&daemon, &handover, asked);
        });
    if let Err(error) = spawned {
        log::warn(
            "daemon.handover.unasked",
            fields! {
                "error" => error.to_string(),
                "impact" => "the running daemon goes on serving without being asked to hand over",
                "check" => "whether this process has run out of threads",
            },
        );
        staying(&unasked, instance, local);
    }
}

/// The run `instance` of `daemon`, which was to hand over, is staying: it gets the settings and
/// manifests the window held back from it, and, on this machine, the SSH configuration
/// (`machine_links`) stops waiting for its handoff.
fn staying(daemon: &DaemonId, instance: u64, local: bool) {
    if local {
        LOCAL_HANDOFFS.stayed(instance);
    }
    send_held_configuration(daemon);
}

/// Whether the run `instance` of this machine's daemon was to hand over and is staying instead.
pub(super) fn local_daemon_stayed(instance: u64) -> bool {
    LOCAL_HANDOFFS.has_stayed(instance)
}

/// How many handoffs of this machine's daemon have finished, for [`wait_for_local_handoff`].
pub(super) fn local_handoffs_finished() -> u64 {
    LOCAL_HANDOFFS.finished()
}

/// Waits, for at most as long as a daemon's launch may take, until a handoff of this machine's
/// daemon has finished since `finished` were. A window attaching an older daemon there asks it
/// to hand over (`hand_over_later`), and the handoff finishes whichever way that goes.
pub(super) fn wait_for_local_handoff(finished: u64) {
    LOCAL_HANDOFFS.finished_since(finished, LAUNCH_PATIENCE);
}

fn send_held_configuration(daemon: &DaemonId) {
    let session = poison::lock(&SESSION, "session");
    if let Some(backend) = session.backends.get(daemon) {
        backend.follower.send_held_configuration();
    }
}

pub(super) fn hand_over_before_following(
    daemon: &DaemonId,
    socket: &str,
    handover: &Handover,
) -> Result<(), Unattached> {
    if handover.install.as_deref().is_some_and(|install| !installed_there(daemon, install)) {
        return Err(Unattached::Failed("Zeno could not install the newer daemon".into()));
    }
    let asked = ask_to_hand_over(daemon, socket, handover);
    let attachment = match &asked {
        Ok(_) => Ok(()),
        Err(handover::NotHanded::Kept(reason)) => {
            Err(Unattached::Lasting(format!("the older daemon kept its panes: {reason}")))
        }
        Err(handover::NotHanded::NotReady(reason) | handover::NotHanded::Gone(reason)) => {
            Err(Unattached::Failed(reason.clone()))
        }
        Err(handover::NotHanded::Unanswered) => {
            Err(Unattached::Failed("the older daemon did not answer the handoff request".into()))
        }
    };
    if asked.is_ok() {
        said_how_it_went(daemon, handover, asked);
    }
    attachment
}

/// The SSH master the local daemon holds to `install`'s machine, once it holds one: the new
/// local daemon's after a local handoff, which opens its links afresh.
fn fresh_master(daemon: &DaemonId, install: &RemoteInstall) -> Option<Remote> {
    let deadline = std::time::Instant::now() + LAUNCH_PATIENCE;
    loop {
        match machine_links::get(
            daemon,
            &install.host,
            &install.options,
            install.socket_path.as_deref(),
        ) {
            Ok(info) => {
                let forward = Forward {
                    host: install.host.clone(),
                    options: install.options.clone(),
                    local_socket: info.local_socket,
                    control_path: info.control_socket,
                    remote_socket: info.remote_socket,
                    reverse: None,
                };
                return Some(Remote::of(&forward).only_master());
            }
            Err(Unattached::Pending) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(_) => return None,
        }
    }
}

fn ask_to_hand_over(
    daemon: &DaemonId,
    socket: &str,
    handover: &Handover,
) -> Result<handover::Handed, handover::NotHanded> {
    log::info(
        "daemon.handover.asking",
        fields! {
            "daemon" => daemon.to_string(),
            "reason" => format!("{:?}", handover.reason),
            "running" => &handover.running,
            "ours" => handover::OURS,
            "program" => handover.program.display().to_string(),
        },
    );
    let asked = handover::hand_over(
        Path::new(socket),
        &handover.program,
        handover.data.as_deref(),
        handover.instance,
    );
    if let Some(local) = &handover.local {
        local.finish();
    }
    asked
}

/// Waits until `daemon` has finished bringing back its saved tabs, which is when it will
/// consider handing them over: before then it refuses, and a refusal that would have been a
/// yes seconds later would stand until the next launch.
///
/// False when the window stopped following it meanwhile, or it took longer than a launch may.
fn finished_restoring(daemon: &DaemonId) -> bool {
    let deadline = std::time::Instant::now() + LAUNCH_PATIENCE;
    loop {
        let restoring = {
            let session = poison::lock(&SESSION, "session");
            let Some(backend) = session.backends.get(daemon) else { return false };
            poison::lock(&backend.mirror, "mirror").restoring()
        };
        if !restoring {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            log::warn(
                "daemon.handover.unasked",
                fields! {
                    "daemon" => daemon.to_string(),
                    "detail" => "it was still bringing back its saved tabs",
                    "impact" => "the running daemon keeps serving every pane and is not asked to \
                                 hand them over this launch",
                    "check" => "the daemon's log beside its socket, for what it is restoring; \
                                Zeno asks again at its next launch",
                },
            );
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Logs how a handoff this window asked for went, and says so as a problem when the daemon
/// asked is still serving or has gone. Each problem claims only what is known.
fn said_how_it_went(
    daemon: &DaemonId,
    handover: &Handover,
    asked: Result<handover::Handed, handover::NotHanded>,
) {
    let key = handover_problem(daemon);
    let running = &handover.running;
    let ours = handover::OURS;
    match asked {
        Ok(handover::Handed::Over(serving)) => log::info(
            "daemon.handed_over",
            fields! {
                "daemon" => daemon.to_string(),
                "from" => running,
                "to" => serving.daemon_version,
            },
        ),
        Ok(handover::Handed::ByAnother(serving)) => log::info(
            "daemon.handover.by_another",
            fields! {
                "daemon" => daemon.to_string(),
                "from" => running,
                "to" => serving.daemon_version,
            },
        ),
        Err(handover::NotHanded::Kept(reason)) => said_it_kept_them(daemon, handover, &reason),
        Err(handover::NotHanded::NotReady(detail)) => {
            let message = format!("Zeno could not finish the handoff for {daemon}: {detail}.");
            raise_problem(&key, Severity::Warning, &message);
        }
        Err(handover::NotHanded::Gone(detail)) => {
            log::warn(
                "daemon.handover.gone",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => running,
                    "ours" => ours,
                    "detail" => &detail,
                    "impact" => "nothing serves that daemon's socket, so its panes may have \
                                 ended with it; the window reconnects if a daemon serves there \
                                 again",
                    "check" => "that daemon's log and stderr beside its socket, for why it \
                                stopped, and whether its pane processes are still running",
                },
            );
            raise_problem(
                &key,
                Severity::Warning,
                &format!(
                    "Zeno asked the daemon {daemon} (version {running}) to hand its panes to \
                     the one this Zeno carries ({ours}), and it stopped answering: {detail}. \
                     Its log beside its socket says why."
                ),
            );
        }
        Err(handover::NotHanded::Unanswered) => {
            log::warn(
                "daemon.handover.unanswered",
                fields! {
                    "daemon" => daemon.to_string(),
                    "running" => running,
                    "ours" => ours,
                    "impact" => "the handoff may still be under way; the window reconnects by \
                                 itself if it goes through, and keeps that daemon if not",
                    "check" => "that daemon's log beside its socket, for how far the \
                                handoff got",
                },
            );
            raise_problem(
                &key,
                Severity::Warning,
                &format!(
                    "Zeno asked the daemon {daemon} (version {running}) to hand its panes to \
                     the one this Zeno carries ({ours}), and it has not answered. The handoff \
                     may still be under way; the window reconnects by itself if it goes \
                     through."
                ),
            );
        }
    }
}

/// The key of the problem a handoff that did not go through raises.
fn handover_problem(daemon: &DaemonId) -> String {
    format!("handover:{daemon}")
}

/// Says that the daemon asked refused and goes on serving, and what that costs.
fn said_it_kept_them(daemon: &DaemonId, handover: &Handover, why: &str) {
    let (running, ours) = (&handover.running, handover::OURS);
    let impact = match handover.reason {
        Reason::Older => {
            "the older daemon keeps serving every pane as it was; fixes in the newer daemon do not \
             reach them until it is handed over or restarted"
        }
        Reason::AppGone => {
            "the running daemon keeps serving every pane as it was, charged to an app that is \
             gone, so macOS may refuse those panes files"
        }
    };
    log::warn(
        "daemon.handover.refused",
        fields! {
            "daemon" => daemon.to_string(),
            "running" => running,
            "ours" => ours,
            "detail" => why,
            "impact" => impact,
            "check" => "that daemon's log beside its socket, which says why it refused; Zeno \
                        asks again at its next launch",
        },
    );
    // For a gone app, `app_gone::look` raises the problem, and clears it once it is over.
    if handover.reason == Reason::Older {
        raise_problem(
            &handover_problem(daemon),
            Severity::Warning,
            &format!(
                "The daemon {daemon} is version {running} and this Zeno carries {ours}, and it \
                 did not hand its panes to the newer one: {why}. Its panes keep running and \
                 nothing in them is lost; the newer daemon's fixes, and the plugins in your \
                 config, reach them only once it hands over, which Zeno asks for again at its \
                 next launch."
            ),
        );
    }
}

/// What every pane this window makes is handed beyond what its daemon gives it: the window's own
/// socket, so a program in the pane can drive the window it is drawn in. The daemon gives the
/// pane its name (`ZENO_PANE`) itself, from the request that makes it.
///
/// A path on the pane's own machine, which is the only kind a program there can dial. For a pane
/// on this machine that is where the window listens (`window`); for one on another machine it is
/// where the ssh master forwards the window to over there (`far_window`, [`window_over_there`]).
pub(super) fn pane_environment(
    window: Option<String>,
    far_window: Option<String>,
    remote: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(socket) = window.or(far_window) {
        env.insert(environment::WINDOW_SOCKET.to_string(), socket);
    }
    if remote {
        env.insert(environment::BROWSER.to_string(), environment::BROWSER_VALUE.to_string());
    }
    env
}

/// This window's name on other machines, drawn once for the life of the process.
///
/// Not the pid its socket here is named after: two laptops can attach one devenv, and a pid is
/// unique only on its own machine. Drawn from the mint panes and tabs are named from, which is
/// unique across machines by construction.
static WINDOW_NAME: LazyLock<String> = LazyLock::new(|| Minter::default().window());

/// Where this window answers on the machine a daemon's `remote_socket` is on, and the socket here
/// that path reaches. `None` when this window is not listening, or the daemon's path is not one a
/// sibling can be put beside.
///
/// Beside the daemon's own socket, because that directory is Zeno's on that machine and is
/// known however the daemon was named: the config can give its socket outright, and then there
/// is no home over there to work from.
fn window_over_there(remote_socket: &str) -> Option<Reverse> {
    let local_path = command::listening_at()?;
    Some(Reverse { remote_path: window_beside(remote_socket, &WINDOW_NAME)?, local_path })
}

/// `window-<install>-<window>.sock` beside a daemon's socket, the install being that socket's
/// own name. A pane whose window has quit asks the sockets beside its own that share its name
/// up to the window (`zeno-cli/src/dial.rs`, `siblings`), so the install in it keeps two
/// Zenos forwarding to one machine from answering for each other.
fn window_beside(remote_socket: &str, window: &str) -> Option<String> {
    let remote = Path::new(remote_socket);
    let directory = remote.parent().filter(|_| remote.is_absolute())?;
    let install = remote.file_stem()?.to_str()?;
    Some(directory.join(format!("window-{install}-{window}.sock")).to_string_lossy().into_owned())
}

pub(super) fn reach(daemon: &DaemonId, endpoint: &Endpoint) -> Result<Reached, Unattached> {
    match endpoint {
        // A socket somebody named is a daemon somebody chose. Taken as asked for, and left
        // alone: this is the deliberate way out of the arrangement below.
        Endpoint::Local { socket_path: Some(path) } => Ok(Reached {
            socket_path: path.clone(),
            remote_host: None,
            reverse: None,
            started: false,
            handover: None,
            far_window: None,
            here: None,
        }),
        Endpoint::Local { socket_path: None } => {
            let here = start_here("this window has no session behind it")?;
            other_installs::look_beside(here.socket_path.clone());
            let found = Here {
                socket: PathBuf::from(&here.socket_path),
                carried: PathBuf::from(&here.binary),
            };
            let handover = (here.reached == launch::Reached::Adopted)
                .then(|| {
                    let app_gone = app_gone::gone(here.welcome.pid, &found.carried).is_some();
                    handover_for(
                        daemon,
                        &here.welcome,
                        here.binary.into(),
                        here.data.map(Into::into),
                        app_gone,
                    )
                })
                .flatten()
                .map(|handover| Handover { local: Some(LOCAL_HANDOFFS.begin()), ..handover });
            Ok(Reached {
                socket_path: here.socket_path,
                remote_host: None,
                reverse: None,
                started: here.reached == launch::Reached::Started,
                handover,
                far_window: None,
                here: Some(found),
            })
        }
        Endpoint::Ssh { host, options, socket_path } => {
            let obtained = LOCAL_HANDOFFS.seen();
            let info = machine_links::get(daemon, host, options, socket_path.as_deref())?;
            let reverse = window_over_there(&info.remote_socket);
            let far_window = reverse.as_ref().map(|reverse| reverse.remote_path.clone());
            let forward = Forward {
                host: host.clone(),
                options: options.clone(),
                local_socket: info.local_socket.clone(),
                control_path: info.control_socket,
                remote_socket: info.remote_socket,
                reverse,
            };
            let handover = info.remote_home.as_deref().and_then(|home| {
                let installed = remote::Installed::in_home(Path::new(home));
                let (_, welcome) = zeno_daemon_client::dial(
                    Path::new(&info.local_socket),
                    zeno_daemon_proto::ConnectionKind::Control,
                    "zeno SSH handover",
                )
                .ok()?;
                remote_handover(
                    daemon,
                    &welcome,
                    &forward,
                    obtained,
                    socket_path.as_deref(),
                    &installed,
                    &carried(),
                )
            });
            Ok(Reached {
                socket_path: info.local_socket,
                remote_host: Some(host.clone()),
                reverse: far_window.is_some().then(|| WindowForward::start(forward)),
                started: info.started,
                handover,
                far_window,
                here: None,
            })
        }
    }
}

/// This machine's daemon as `reach` found it: answering already, or started.
pub(super) struct StartedHere {
    pub(super) reached: launch::Reached,
    pub(super) welcome: zeno_daemon_proto::Welcome,
    socket_path: String,
    pub(super) binary: String,
    pub(super) data: Option<String>,
}

/// Finds Zeno's own daemon on this machine answering, or starts it: what attaching it does,
/// and what starting it again does once it has gone. `impact` is what a failure costs, for the
/// sentence that reports one.
pub(super) fn start_here(impact: &str) -> Result<StartedHere, Unattached> {
    let inherited: BTreeMap<String, String> = std::env::vars().collect();
    let home = install::zeno_home(|name| inherited.get(name).cloned()).ok_or_else(|| {
        Unattached::Lasting(
            "Zeno cannot work out where its daemon's socket goes, because nothing in the \
             environment says where home is - neither ZENO_HOME nor HOME. This window will \
             render nothing. Give the daemon a `socket` in the config file to say outright."
                .to_string(),
        )
    })?;
    let socket = install::socket_path(&home);
    let binary = runnable_daemon_binary()?;
    let given = environment::for_daemon(
        &inherited,
        platform_locale().as_deref(),
        commands_path().as_deref(),
    );
    let data = poison::lock(&startup::DAEMON_DATA, "daemon-data").clone();
    let (reached, welcome) = launch::ensure_running(&launch::Launch {
        binary: binary.as_ref(),
        data: data.as_deref().map(Path::new),
        socket: &socket,
        environment: &given,
        impact,
    })?;
    let socket_path = socket.display().to_string();
    // Written down only when Zeno started it. An adopted daemon belongs to whoever started it,
    // and offering it in Zeno's own census would be offering somebody a process to end on
    // Zeno's word.
    if reached == launch::Reached::Started
        && let Some(directory) = daemon_records_path()
    {
        records::started(&directory, &socket_path);
    }
    Ok(StartedHere { reached, welcome, socket_path, binary, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon whose successor is charged to an app that is gone too must not be replaced again
    /// and again, and a newer daemon is never replaced by this build's.
    #[test]
    fn a_daemon_of_this_version_is_asked_only_for_a_gone_app_and_once() {
        let handover = |daemon: &str, version: &str, app_gone: bool| {
            let welcome = zeno_daemon_proto::Welcome {
                daemon_version: version.to_string(),
                ..Default::default()
            };
            let program = PathBuf::from("/Applications/Zeno.app/daemon");
            handover_for(&DaemonId::new(daemon), &welcome, program, None, app_gone)
        };
        let asked = |daemon: &str, version: &str, app_gone: bool| {
            handover(daemon, version, app_gone).map(|handover| handover.reason)
        };
        let ours = handover::OURS;
        assert_eq!(asked("same", ours, false), None, "nothing is wrong with it");
        let same = DaemonId::new("same");
        let unsent = handover("same", ours, true).expect("its app is gone");
        let next = handover("same", ours, true).expect("the attach before never sent its own");
        assert!(next.may_be_sent(&same));
        assert!(!unsent.may_be_sent(&same), "another attach sent one first");
        assert_eq!(asked("same", ours, true), None, "asked once already");
        assert_eq!(asked("another", ours, true), Some(Reason::AppGone));
        assert_eq!(asked("newer", "999.0.0", true), None);
        assert_eq!(asked("older", "0.0.1", true), Some(Reason::Older));
        assert_eq!(asked("older", "0.0.1", true), Some(Reason::Older), "as ever");
    }

    #[test]
    fn a_pane_is_told_the_window_socket_on_its_own_machine() {
        let window = Some("/Users/someone/.zeno/state/command-1.sock".to_string());
        let here = pane_environment(window.clone(), None, false);
        assert_eq!(here.get(environment::WINDOW_SOCKET), window.as_ref());
        assert_eq!(
            here.get(environment::BROWSER),
            None,
            "local Mac panes should not override BROWSER"
        );

        let far = window_beside("/home/dev/.zeno/daemon/dev-0123456789ab.sock", "w1w3r07bsd");
        assert_eq!(
            far.as_deref(),
            Some("/home/dev/.zeno/daemon/window-dev-0123456789ab-w1w3r07bsd.sock"),
            "the window's socket over there does not say which install it belongs to"
        );
        let there = pane_environment(None, far.clone(), true);
        assert_eq!(
            there.get(environment::WINDOW_SOCKET),
            far.as_ref(),
            "a devenv pane was not told where the window answers on its own machine, so \
             `zeno` there cannot drive the window it is drawn in"
        );
        assert_eq!(
            there.get(environment::BROWSER).map(String::as_str),
            Some(environment::BROWSER_VALUE),
            "a remote SSH pane must get BROWSER=zeno-open"
        );
    }
}
