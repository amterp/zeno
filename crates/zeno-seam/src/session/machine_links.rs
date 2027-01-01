//! Gives the local daemon the app's SSH configuration and attaches to the forwards it owns.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use proto::connection;
use proto::session_request::Request as Asked;
use zeno_core::composition::{Daemon, DaemonId, Endpoint};
use zeno_core::diagnostics::{log, poison};
use zeno_core::mirror::backend::PaneId;
use zeno_core::{fields, reconnect};
use zeno_daemon_client::handover::{self, Age};
use zeno_daemon_proto as proto;

use super::{Severity, Unattached, carried, clear_problem, patience, raise_problem, start_here};

struct Plan {
    socket: PathBuf,
    implicit: bool,
    /// Whether a window follows this install's own daemon at the socket, the only daemon a
    /// window asks to hand over.
    managed: bool,
    set: proto::SetMachineLinks,
    schedules: Option<Asked>,
}

struct Configuration {
    generation: u64,
    plan: Option<Plan>,
    owner: Option<PathBuf>,
    record: Option<PathBuf>,
}

static CURRENT: Mutex<Configuration> =
    Mutex::new(Configuration { generation: 0, plan: None, owner: None, record: None });
static SENDING: Mutex<()> = Mutex::new(());
const PROBLEM: &str = "machine-links-configuration";

pub(crate) fn remember_in(directory: Option<&Path>) {
    let record = directory.map(|directory| directory.join(proto::install::SSH_COORDINATOR_FILE));
    let owner = record
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .filter(|socket| !socket.is_empty())
        .map(PathBuf::from);
    let mut current = poison::lock(&CURRENT, "machine link configuration");
    current.record = record;
    current.owner = owner;
}

/// Hands the local daemon the SSH machines `daemons` names and what to install on them, with
/// this machine's harness directories to copy there when `sync_harnesses` says so, and where its
/// installed packages are, whose harness directories always go.
pub(super) fn configure(daemons: &[Daemon], sync_harnesses: bool, retry_refused: bool) {
    let home = proto::install::zeno_home(|name| std::env::var(name).ok());
    let default = home.as_deref().map(proto::install::socket_path);
    let packages = home.as_deref().map(zeno_core::packages::root);
    let harnesses = home.filter(|_| sync_harnesses).map(|home| home.join("harnesses"));
    let locals: Vec<_> = daemons
        .iter()
        .filter_map(|daemon| match &daemon.endpoint {
            Endpoint::Local { socket_path: Some(path) } => Some(PathBuf::from(path)),
            Endpoint::Local { socket_path: None } => default.clone(),
            Endpoint::Ssh { .. } => None,
        })
        .collect();
    let Some(candidate) = locals.first().cloned().or_else(|| default.clone()) else {
        return;
    };
    let machines: Vec<_> = daemons.iter().filter_map(ssh_machine).collect();
    let schedules = if locals.is_empty() {
        super::daemon_settings().and_then(|settings| {
            settings.config_schedules.as_ref().map(|schedules| {
                zeno_daemon_client::config::set_schedules(schedules, "local", false)
            })
        })
    } else {
        None
    };
    let assets = carried();
    let path = |path: Option<PathBuf>| path.map(|path| path.to_string_lossy().into_owned());
    let set = proto::SetMachineLinks {
        machines,
        assets: Some(proto::SshAssets {
            linux: path(assets.linux),
            mac: path(assets.mac),
            mac_cli: path(assets.mac_cli),
            data: path(assets.data),
            extras: path(assets.extras),
            harnesses: path(harnesses),
            packages: path(packages),
        }),
        retry_refused,
    };
    let generation = {
        let mut current = poison::lock(&CURRENT, "machine link configuration");
        let socket = current.owner.clone().unwrap_or(candidate);
        let implicit = default.as_ref() == Some(&socket)
            && !locals.contains(&socket)
            && (!set.machines.is_empty() || current.owner.is_some());
        let managed = default.as_ref() == Some(&socket)
            && daemons
                .iter()
                .any(|daemon| daemon.endpoint == Endpoint::Local { socket_path: None });
        current.generation += 1;
        current.plan = Some(Plan { socket, implicit, managed, set, schedules });
        current.generation
    };
    let started = std::thread::Builder::new()
        .name("configure-machine-links".to_string())
        .spawn(move || publish(generation));
    if let Err(error) = started {
        log::warn("machine_links.configuration_not_sent", fields! { "error" => error });
    }
}

/// Makes the local daemon own the workspace when the config file could not be read, as an empty
/// configuration does. A daemon already told of SSH machines is left alone, since it keeps a
/// workspace and an empty list would delete them.
pub(crate) fn configure_without_config() {
    if poison::lock(&CURRENT, "machine link configuration").owner.is_none() {
        configure(&[], false, false);
    }
}

pub(super) fn reset() {
    let _ = take_coordinator();
    remember_in(None);
    poison::lock(&IN_A_BROWSER, "forwards in a browser").clear();
}

pub(super) fn take_coordinator() -> Option<PathBuf> {
    let _sending = poison::lock(&SENDING, "sending machine link configuration");
    let mut current = poison::lock(&CURRENT, "machine link configuration");
    current.generation += 1;
    current.plan.take().map(|plan| plan.socket)
}

pub(super) fn stop(
    coordinator: &Path,
    daemon: &DaemonId,
    local_socket: &str,
) -> Result<(), String> {
    let (mut stream, _) = connect(coordinator)?;
    // A stop comes after any install or start the daemon already sent to the remote machine.
    stream
        .set_read_timeout(Some(proto::launch::LAUNCH_PATIENCE + Duration::from_secs(5)))
        .map_err(|error| error.to_string())?;
    let answer = ask(
        &mut stream,
        Asked::StopLinkedDaemon(proto::StopLinkedDaemon {
            name: daemon.to_string(),
            local_socket: local_socket.to_string(),
        }),
    )?;
    match answer.outcome() {
        proto::Outcome::Done => Ok(()),
        _ => Err(answer.reason),
    }
}

fn publish(generation: u64) {
    let mut attempts = reconnect::Attempts::new();
    let mut waited_for_handover = false;
    loop {
        let (socket, implicit, managed) = {
            let current = poison::lock(&CURRENT, "machine link configuration");
            let Some(plan) = &current.plan else { return };
            if generation != current.generation {
                return;
            }
            (plan.socket.clone(), plan.implicit, plan.managed)
        };
        let handoffs_finished = super::reach::local_handoffs_finished();
        if implicit {
            hand_over_if_older(&socket);
        }
        if let Ok((mut stream, welcome)) = connect(&socket)
            && welcome
                .protocol
                .is_some_and(|protocol| protocol.minor >= proto::version::MACHINE_LINKS)
        {
            if managed && !implicit && !waited_for_handover && handing_over(&welcome) {
                drop(stream);
                waited_for_handover = true;
                super::reach::wait_for_local_handoff(handoffs_finished);
                continue;
            }
            let sent = {
                let _sending = poison::lock(&SENDING, "sending machine link configuration");
                let (set, record, schedules) = {
                    let mut current = poison::lock(&CURRENT, "machine link configuration");
                    let Some(plan) = &current.plan else { return };
                    if generation != current.generation {
                        return;
                    }
                    let set = plan.set.clone();
                    let schedules = plan.schedules.clone();
                    let record = current.record.clone();
                    if !set.machines.is_empty() {
                        // Pin before sending: the daemon can keep the list even if its reply is lost.
                        current.owner = Some(socket.clone());
                    }
                    (set, record, schedules)
                };
                if !set.machines.is_empty()
                    && let Some(record) = &record
                    && let Err(error) = write_owner(record, &socket)
                {
                    raise_problem(
                        PROBLEM,
                        Severity::Warning,
                        &format!(
                            "Zeno could not remember which local daemon owns the SSH links. {error}"
                        ),
                    );
                    return;
                }
                let empty = set.machines.is_empty();
                let replied = ask(&mut stream, Asked::SetMachineLinks(set));
                if implicit
                    && welcome.protocol.is_some_and(|p| p.minor >= proto::version::CONFIG_SCHEDULES)
                    && replied.as_ref().is_ok_and(|answer| answer.outcome() == proto::Outcome::Done)
                    && let Some(schedules) = schedules
                    && let Err(why) = ask(&mut stream, schedules)
                {
                    log::warn("schedule.coordinator_not_pushed", fields! { "error" => why });
                }
                if empty
                    && replied.as_ref().is_ok_and(|answer| answer.outcome() == proto::Outcome::Done)
                {
                    forget_owner(record.as_deref());
                    return;
                }
                replied
            };
            match sent {
                Ok(answer) if answer.outcome() == proto::Outcome::Done => {
                    clear_problem(PROBLEM, "accepted");
                    if !implicit || !wait_for_coordinator_loss(&mut stream, generation) {
                        return;
                    }
                    attempts = reconnect::Attempts::new();
                }
                Ok(answer)
                    if answer.reason
                        != "the daemon is handing its panes to a new one; ask the new one once it serves" =>
                {
                    raise_problem(
                        PROBLEM,
                        Severity::Warning,
                        &format!(
                            "The local daemon could not keep the SSH configuration. {}",
                            answer.reason
                        ),
                    );
                    return;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_nanos(attempts.failed().after));
    }
}

/// Asks an older daemon Zeno started for the SSH links alone to hand its panes to this build's
/// before it is told the SSH machines. No window follows that one to ask it.
fn hand_over_if_older(socket: &Path) {
    if let Ok(here) = start_here("the window cannot reach SSH machines")
        && handover::age(&here.welcome.daemon_version) == Age::Older
    {
        let _ = handover::hand_over(
            socket,
            Path::new(&here.binary),
            here.data.as_deref().map(Path::new),
            here.welcome.instance,
        );
    }
}

/// Whether the daemon here is one a window following it asks to hand its panes to this build's,
/// once it has restored them, and has not been found to be staying. Told the SSH machines first,
/// it would start installing this build's daemon and syncing packages on them, and drop that
/// part way when it hands over; its successor starts the links again from what it was told last.
fn handing_over(welcome: &proto::Welcome) -> bool {
    let older = handover::age(&welcome.daemon_version) == Age::Older
        && !super::reach::local_daemon_stayed(welcome.instance);
    if older {
        log::info(
            "machine_links.waiting_for_handover",
            fields! { "running" => welcome.daemon_version.clone() },
        );
    }
    older
}

fn write_owner(record: &Path, socket: &Path) -> io::Result<()> {
    let staged = record.with_extension("new");
    std::fs::write(&staged, socket.as_os_str().as_encoded_bytes())?;
    std::fs::rename(staged, record)
}

fn forget_owner(record: Option<&Path>) {
    if let Some(record) = record
        && let Err(error) = std::fs::remove_file(record)
        && error.kind() != io::ErrorKind::NotFound
    {
        raise_problem(
            PROBLEM,
            Severity::Warning,
            &format!("Zeno could not forget the previous SSH coordinator. {error}"),
        );
        return;
    }
    poison::lock(&CURRENT, "machine link configuration").owner = None;
    clear_problem(PROBLEM, "accepted");
}

/// Waits on the local daemon a remote-only app started. A configured local backend already
/// restarts itself when its follower loses the connection.
fn wait_for_coordinator_loss(stream: &mut UnixStream, generation: u64) -> bool {
    if stream.set_read_timeout(Some(Duration::from_secs(1))).is_err() {
        return false;
    }
    while poison::lock(&CURRENT, "machine link configuration").generation == generation {
        match stream.read(&mut [0]) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return true,
        }
    }
    false
}

pub(super) fn get(
    daemon: &DaemonId,
    host: &str,
    options: &[String],
    socket: Option<&str>,
) -> Result<proto::MachineLinkInfo, Unattached> {
    let coordinator_socket = {
        let current = poison::lock(&CURRENT, "machine link configuration");
        let Some(plan) = &current.plan else { return Err(Unattached::Abandoned) };
        plan.socket.clone()
    };
    let (mut stream, welcome) = connect(&coordinator_socket).map_err(Unattached::Failed)?;
    if let Some(old) = proto::version::too_old(
        "the local daemon",
        welcome.protocol.as_ref(),
        proto::version::MACHINE_LINKS,
        "hold configured SSH links",
        "connected",
    ) {
        return Err(Unattached::Failed(old));
    }
    let name = daemon.to_string();
    let expected = proto::SshMachine {
        name: name.clone(),
        host: host.to_string(),
        options: options.to_vec(),
        socket: socket.map(str::to_string),
    };
    let answer = ask(
        &mut stream,
        Asked::GetMachineLink(proto::GetMachineLink { name, expected: Some(expected) }),
    )
    .map_err(Unattached::Failed)?;
    let outcome = answer.outcome();
    match answer.detail {
        Some(proto::answer::Detail::MachineLink(info)) if !info.local_socket.is_empty() => Ok(info),
        Some(proto::answer::Detail::MachineLink(_)) => Err(Unattached::Pending),
        _ if outcome == proto::Outcome::NotThere => Err(Unattached::Pending),
        _ => Err(Unattached::Failed(answer.reason)),
    }
}

/// The SSH link to `daemon`'s machine as the coordinator holds it now: its master, and where
/// the daemon's socket is over there.
pub(crate) fn link_of(daemon: &DaemonId) -> Result<proto::MachineLinkInfo, String> {
    let (coordinator, expected) = {
        let current = poison::lock(&CURRENT, "machine link configuration");
        let plan = current.plan.as_ref().ok_or("there is no SSH coordinator")?;
        let machine = plan
            .set
            .machines
            .iter()
            .find(|machine| machine.name == daemon.as_str())
            .ok_or_else(|| format!("{daemon} is not a configured SSH machine"))?;
        (plan.socket.clone(), machine.clone())
    };
    let (mut stream, _) = connect(&coordinator)?;
    let answer = ask(
        &mut stream,
        Asked::GetMachineLink(proto::GetMachineLink {
            name: daemon.to_string(),
            expected: Some(expected),
        }),
    )?;
    match answer.detail {
        Some(proto::answer::Detail::MachineLink(info))
            if !info.control_socket.is_empty() && !info.remote_socket.is_empty() =>
        {
            Ok(info)
        }
        _ if answer.reason.is_empty() => Err(format!("the SSH link to {daemon} is not up")),
        _ => Err(answer.reason),
    }
}

/// The SSH machines the coordinator was last given, by name.
pub(super) fn machines() -> Vec<String> {
    let current = poison::lock(&CURRENT, "machine link configuration");
    let plan = current.plan.as_ref();
    plan.map(|plan| plan.set.machines.iter().map(|machine| machine.name.clone()).collect())
        .unwrap_or_default()
}

/// Has the coordinator open a new SSH connection to `daemon`'s machine. Returns once it has begun.
pub(super) fn reconnect(daemon: &DaemonId) -> Result<(), String> {
    let (mut stream, welcome) = connect(&coordinator()?)?;
    if let Some(problem) = proto::version::too_old(
        "the SSH coordinator",
        welcome.protocol.as_ref(),
        proto::version::LINK_HEALTH,
        "reconnect an SSH machine",
        "reconnected",
    ) {
        return Err(problem);
    }
    let name = daemon.to_string();
    let answer =
        ask(&mut stream, Asked::ReconnectMachineLink(proto::ReconnectMachineLink { name }))?;
    match answer.outcome() {
        proto::Outcome::Done => Ok(()),
        _ => Err(answer.reason),
    }
}

fn connect(path: &Path) -> Result<(UnixStream, proto::Welcome), String> {
    const PATIENCE: Duration = Duration::from_secs(8);
    let (stream, welcome) =
        zeno_daemon_client::dial(path, proto::ConnectionKind::Control, "zeno SSH configuration")
            .map_err(|error| error.to_string())?;
    let patience = Some(patience(PATIENCE));
    stream.set_read_timeout(patience).map_err(|error| error.to_string())?;
    stream.set_write_timeout(patience).map_err(|error| error.to_string())?;
    Ok((stream, welcome))
}

/// A forward of `pane`'s port, made for it or shared with an earlier ask from it.
pub(super) struct PanePortForward {
    pub(super) id: String,
    pub(super) local_port: u16,
    /// The forward's id when this ask made it, so a caller whose use of it failed can remove it.
    pub(super) made: Option<String>,
}

/// Forwards `target` on `daemon`'s machine to `listen_port` on this one, or to a port the system
/// picks when that is 0. With a `pane` it goes when the pane closes, and without one it stays.
pub(super) fn prepare_forward(
    daemon: &DaemonId,
    pane: Option<&PaneId>,
    daemon_socket: String,
    target: std::net::SocketAddr,
    listen_port: u16,
) -> Result<PanePortForward, String> {
    use proto::forward_endpoint::Address;
    let (mut stream, welcome) = connect(&coordinator()?)?;
    if let Some(problem) = proto::version::too_old(
        "the SSH coordinator",
        welcome.protocol.as_ref(),
        proto::version::SSH_FORWARDS,
        "forward a port",
        "forwarded",
    ) {
        return Err(problem);
    }
    let endpoint = |address| Some(proto::ForwardEndpoint { address: Some(address) });
    let action = proto::forward_request::Action::Add(proto::ForwardSpec {
        machine: daemon.to_string(),
        reverse: false,
        listen: endpoint(Address::Port(listen_port.into())),
        target: endpoint(if target.is_ipv6() {
            Address::Ipv6Port(target.port().into())
        } else {
            Address::Port(target.port().into())
        }),
        expected_daemon_socket: Some(daemon_socket),
        opened_for_pane: pane.map(ToString::to_string),
    });
    let answer = ask(&mut stream, Asked::Forward(proto::ForwardRequest { action: Some(action) }))?;
    let outcome = answer.outcome();
    let Some(proto::answer::Detail::Forwards(forwards)) = answer.detail else {
        return Err(answer.reason);
    };
    let entry = forwards.entries.first().ok_or("the coordinator did not return a forward")?;
    if !entry.active {
        return Err(format!("the forward is reconnecting: {}", entry.detail));
    }
    let Some(Address::Port(port)) = entry.bound.as_ref().and_then(|bound| bound.address.as_ref())
    else {
        return Err("the forward has no local port".into());
    };
    Ok(PanePortForward {
        id: entry.id.clone(),
        local_port: u16::try_from(*port).map_err(|error| error.to_string())?,
        made: (outcome == proto::Outcome::Done).then(|| entry.id.clone()),
    })
}

/// What opens the near end of a forward made for a link, which decides how long it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForwardUse {
    /// The browser, which says nothing when it is done: kept until the pane closes.
    Browser,
    /// The page a URL canvas shows: kept until the canvas goes elsewhere, or closes.
    Page,
}

/// The ids of the forwards a browser was sent to.
///
/// Locked while a forward is made or shared for a link, and while forwards are listed and
/// removed, so that one just shared is never removed by a release that had already chosen it.
static IN_A_BROWSER: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The forward `prepare` makes or shares for a link, remembered when a browser is sent to it.
pub(super) fn for_a_link(
    used_by: ForwardUse,
    prepare: impl FnOnce() -> Result<PanePortForward, String>,
) -> Result<PanePortForward, String> {
    let mut in_a_browser = poison::lock(&IN_A_BROWSER, "forwards in a browser");
    let forward = prepare()?;
    if used_by == ForwardUse::Browser {
        in_a_browser.insert(forward.id.clone());
    }
    Ok(forward)
}

/// Removes the forwards opened for panes of `daemon` that `gone` says have closed, on a thread of
/// its own: the coordinator is another process, and its answer must not hold up whoever noticed
/// the panes go.
pub(super) fn release_forwards(daemon: &DaemonId, gone: impl Fn(&PaneId) -> bool + Send + 'static) {
    release(daemon, gone, &[ForwardUse::Page, ForwardUse::Browser]);
}

/// As [`release_forwards`], for canvases still open that `left` says have left their page: a
/// forward a browser was sent to stays.
pub(super) fn release_page_forwards(
    daemon: &DaemonId,
    left: impl Fn(&PaneId) -> bool + Send + 'static,
) {
    release(daemon, left, &[ForwardUse::Page]);
}

fn release(
    daemon: &DaemonId,
    gone: impl Fn(&PaneId) -> bool + Send + 'static,
    uses: &'static [ForwardUse],
) {
    let releasing = daemon.clone();
    let spawned =
        std::thread::Builder::new().name("zeno-forward-release".into()).spawn(move || {
            let daemon = releasing;
            if let Err(why) = release_now(&daemon, &gone, uses) {
                log::warn(
                    "forward.release_failed",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "why" => why,
                        "impact" => "a forward opened for a pane that has closed is still \
                                     listening on this machine",
                        "check" => "`zeno forward list`, and `zeno forward remove ID` for \
                                    one whose pane is gone",
                    },
                );
            }
        });
    if let Err(error) = spawned {
        log::warn(
            "forward.release_failed",
            fields! {
                "daemon" => daemon.to_string(),
                "why" => error.to_string(),
                "impact" => "a forward opened for a pane that has closed is still listening",
                "check" => "the process's thread limit",
            },
        );
    }
}

fn release_now(
    daemon: &DaemonId,
    gone: &dyn Fn(&PaneId) -> bool,
    uses: &[ForwardUse],
) -> Result<(), String> {
    let Ok(coordinator) = coordinator() else { return Ok(()) };
    let (stream, _) = connect(&coordinator)?;
    // Both the listing and the removals ask on it.
    let stream = RefCell::new(stream);
    let list = || {
        let list = proto::forward_request::Action::List(proto::forward_request::List {
            machine: Some(daemon.to_string()),
        });
        let asked = Asked::Forward(proto::ForwardRequest { action: Some(list) });
        let answer = ask(&mut stream.borrow_mut(), asked)?;
        match answer.detail {
            Some(proto::answer::Detail::Forwards(forwards)) => Ok(forwards.entries),
            _ => Err(answer.reason),
        }
    };
    release_listed(list, |id| remove_on(&mut stream.borrow_mut(), id), gone, uses)
}

fn release_listed(
    list: impl FnOnce() -> Result<Vec<proto::ForwardEntry>, String>,
    remove: impl Fn(String) -> Result<(), String>,
    gone: &dyn Fn(&PaneId) -> bool,
    uses: &[ForwardUse],
) -> Result<(), String> {
    let mut in_a_browser = poison::lock(&IN_A_BROWSER, "forwards in a browser");
    for id in released(&list()?, gone, &in_a_browser, uses) {
        remove(id.clone())?;
        in_a_browser.remove(&id);
    }
    Ok(())
}

/// The forwards among `entries` that were opened for a pane `gone` names, for one of `uses`. A
/// forward somebody added by hand names no pane, and is theirs to remove.
fn released(
    entries: &[proto::ForwardEntry],
    gone: &dyn Fn(&PaneId) -> bool,
    in_a_browser: &BTreeSet<String>,
    uses: &[ForwardUse],
) -> Vec<String> {
    let used_by = |entry: &proto::ForwardEntry| {
        if in_a_browser.contains(&entry.id) { ForwardUse::Browser } else { ForwardUse::Page }
    };
    entries
        .iter()
        .filter(|entry| uses.contains(&used_by(entry)))
        .filter(|entry| {
            entry
                .spec
                .as_ref()
                .and_then(|spec| spec.opened_for_pane.as_deref())
                .is_some_and(|pane| gone(&PaneId::new(pane)))
        })
        .map(|entry| entry.id.clone())
        .collect()
}

/// Removes the forward `id`, which this window made a moment ago for a browser it then could not
/// open.
pub(super) fn remove_forward(id: &str) -> Result<(), String> {
    let (mut stream, _) = connect(&coordinator()?)?;
    remove_on(&mut stream, id.to_string())?;
    poison::lock(&IN_A_BROWSER, "forwards in a browser").remove(id);
    Ok(())
}

fn remove_on(stream: &mut UnixStream, id: String) -> Result<(), String> {
    let answer = ask(
        stream,
        Asked::Forward(proto::ForwardRequest {
            action: Some(proto::forward_request::Action::Remove(id)),
        }),
    )?;
    match answer.outcome() {
        proto::Outcome::Done | proto::Outcome::NotThere => Ok(()),
        _ => Err(answer.reason),
    }
}

/// Has the daemon that holds the SSH connections copy files between machines, and returns where
/// each is once all have arrived. `started` is handed the connection the copy lasts as long as:
/// closing it cancels the copy.
pub(crate) fn run_copy(
    asked: proto::RunCopy,
    started: impl FnOnce(UnixStream),
) -> Result<Vec<String>, NotCopied> {
    let (mut stream, _) = connect(&coordinator()?)?;
    stream.set_read_timeout(None).map_err(|error| error.to_string())?;
    started(stream.try_clone().map_err(|error| error.to_string())?);
    let answer = ask(&mut stream, Asked::RunCopy(asked))?;
    match (answer.outcome(), answer.detail) {
        (proto::Outcome::Done, Some(proto::answer::Detail::Copied(copied))) => Ok(copied.paths),
        (_, Some(proto::answer::Detail::Copied(copied))) if copied.canceled => {
            Err(NotCopied::Canceled)
        }
        _ => Err(NotCopied::Failed(answer.reason)),
    }
}

/// Why [`run_copy`] copied nothing, or not everything.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotCopied {
    Canceled,
    Failed(String),
}

impl From<String> for NotCopied {
    fn from(why: String) -> NotCopied {
        NotCopied::Failed(why)
    }
}

pub(crate) fn cancel_copy(id: String) -> Result<(), String> {
    let (mut stream, _) = connect(&coordinator()?)?;
    let answer = ask(&mut stream, Asked::CancelCopy(proto::CancelCopy { id }))?;
    match answer.outcome() {
        proto::Outcome::Done | proto::Outcome::NotThere => Ok(()),
        _ => Err(answer.reason),
    }
}

pub(super) fn coordinator() -> Result<PathBuf, String> {
    let current = poison::lock(&CURRENT, "machine link configuration");
    current
        .plan
        .as_ref()
        .map(|plan| plan.socket.clone())
        .ok_or_else(|| "this Zeno holds no SSH connections".to_string())
}

fn ask(stream: &mut UnixStream, request: Asked) -> Result<proto::Answer, String> {
    let service =
        proto::request::Service::Session(proto::SessionRequest { request: Some(request) });
    connection::send(stream, &proto::Request { id: 1, service: Some(service) })
        .map_err(|error| error.to_string())?;
    match connection::receive::<proto::ControlMessage>(stream)? {
        Some(proto::ControlMessage {
            message: Some(proto::control_message::Message::Answer(answer)),
        }) => Ok(answer),
        _ => Err("the local daemon did not answer the SSH configuration request".to_string()),
    }
}

fn ssh_machine(daemon: &Daemon) -> Option<proto::SshMachine> {
    let Endpoint::Ssh { host, options, socket_path } = &daemon.endpoint else { return None };
    Some(proto::SshMachine {
        name: daemon.id.to_string(),
        host: host.clone(),
        options: options.clone(),
        socket: socket_path.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_forward_opened_for_a_closed_pane_is_released() {
        let entry = |id: &str, pane: Option<&str>| proto::ForwardEntry {
            id: id.into(),
            spec: Some(proto::ForwardSpec {
                opened_for_pane: pane.map(str::to_string),
                ..proto::ForwardSpec::default()
            }),
            ..proto::ForwardEntry::default()
        };
        let entries =
            [entry("open", Some("p1")), entry("closed", Some("p2")), entry("by-hand", None)];
        let gone = |pane: &PaneId| pane.as_str() != "p1";
        let uses = [ForwardUse::Page, ForwardUse::Browser];
        assert_eq!(released(&entries, &gone, &BTreeSet::new(), &uses), ["closed"]);
    }

    #[test]
    fn a_link_opened_from_a_canvas_keeps_its_forward_until_the_canvas_closes() {
        let entry = |id: &str| proto::ForwardEntry {
            id: id.into(),
            spec: Some(proto::ForwardSpec {
                opened_for_pane: Some("canvas".into()),
                ..proto::ForwardSpec::default()
            }),
            ..proto::ForwardEntry::default()
        };
        let entries = [entry("page"), entry("link")];
        let in_a_browser = BTreeSet::from(["link".to_string()]);
        let canvas = |pane: &PaneId| pane.as_str() == "canvas";
        let left_its_page = released(&entries, &canvas, &in_a_browser, &[ForwardUse::Page]);
        assert_eq!(left_its_page, ["page"]);
        let closed =
            released(&entries, &canvas, &in_a_browser, &[ForwardUse::Page, ForwardUse::Browser]);
        assert_eq!(closed, ["page", "link"]);
    }

    /// The release is asked for while the click is being answered with the page's own forward.
    #[test]
    fn a_click_sharing_a_pages_forward_keeps_it_from_the_pages_release() {
        let _turn = crate::testing::fresh_session();
        let (preparing, prepared) = std::sync::mpsc::channel();
        let (removing, removed) = std::sync::mpsc::channel();
        let page = || proto::ForwardEntry {
            id: "shared".into(),
            spec: Some(proto::ForwardSpec {
                opened_for_pane: Some("canvas".into()),
                ..proto::ForwardSpec::default()
            }),
            ..proto::ForwardEntry::default()
        };
        std::thread::scope(|scope| {
            let removing = removing.clone();
            scope.spawn(move || {
                prepared.recv().unwrap();
                let remove = |id| removing.send(id).map_err(|error| error.to_string());
                release_listed(|| Ok(vec![page()]), remove, &|_| true, &[ForwardUse::Page])
                    .unwrap();
            });
            for_a_link(ForwardUse::Browser, || {
                preparing.send(()).unwrap();
                let taken = removed.recv_timeout(Duration::from_millis(300));
                assert!(taken.is_err(), "the forward was removed as the click shared it");
                Ok(PanePortForward { id: "shared".into(), local_port: 1, made: None })
            })
            .unwrap();
        });
        assert!(removed.try_recv().is_err(), "the page's release removed the browser's forward");

        let remove = |id| removing.send(id).map_err(|error| error.to_string());
        let every_use = [ForwardUse::Page, ForwardUse::Browser];
        release_listed(|| Ok(vec![page()]), remove, &|_| true, &every_use).unwrap();
        assert_eq!(removed.try_recv().as_deref(), Ok("shared"));
        assert!(!poison::lock(&IN_A_BROWSER, "forwards in a browser").contains("shared"));
    }

    #[test]
    fn reordering_local_daemons_keeps_the_coordinator_after_relaunch() {
        let _turn = crate::testing::fresh_session();
        let local = |name: &str| Daemon {
            id: DaemonId::new(name),
            endpoint: Endpoint::Local {
                socket_path: Some(format!(
                    "/tmp/zeno-test/stage4-config-{}-{name}.sock",
                    std::process::id()
                )),
            },
        };
        let (first, second) = (local("first"), local("second"));
        configure(&[first.clone(), second.clone()], false, false);
        let original = take_coordinator().unwrap();
        let directory =
            std::env::temp_dir().join(format!("zeno-coordinator-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        write_owner(&directory.join("ssh-coordinator"), &original).unwrap();
        remember_in(Some(&directory));
        configure(&[second, first], false, true);
        assert_eq!(take_coordinator(), Some(original));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_config_that_did_not_read_leaves_the_saved_ssh_machines_alone() {
        let _turn = crate::testing::fresh_session();
        let directory =
            std::env::temp_dir().join(format!("zeno-unread-config-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("nobody.sock");
        write_owner(&directory.join("ssh-coordinator"), &socket).unwrap();
        remember_in(Some(&directory));
        configure_without_config();
        assert_eq!(take_coordinator(), None, "an empty list would delete them");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
