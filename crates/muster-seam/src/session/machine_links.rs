//! Gives the local daemon the app's SSH configuration and attaches to the forwards it owns.

use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use muster_core::composition::{Daemon, DaemonId, Endpoint};
use muster_core::diagnostics::{log, poison};
use muster_core::{fields, reconnect};
use muster_daemon_client::handover::{self, Age};
use muster_daemon_proto as proto;
use proto::connection;
use proto::session_request::Request as Asked;

use super::{Severity, Unattached, carried, clear_problem, raise_problem, start_here};

struct Plan {
    socket: PathBuf,
    implicit: bool,
    applied: bool,
    set: proto::SetMachineLinks,
}

static CURRENT: Mutex<(u64, Option<Plan>)> = Mutex::new((0, None));
static SENDING: Mutex<()> = Mutex::new(());
const PROBLEM: &str = "machine-links-configuration";

pub(super) fn configure(daemons: &[Daemon], retry_refused: bool) {
    let local = daemons.iter().find(|daemon| matches!(daemon.endpoint, Endpoint::Local { .. }));
    let socket = match local.map(|daemon| &daemon.endpoint) {
        Some(Endpoint::Local { socket_path: Some(path) }) => PathBuf::from(path),
        _ => {
            let Some(home) = proto::install::muster_home(|name| std::env::var(name).ok()) else {
                return;
            };
            proto::install::socket_path(&home)
        }
    };
    let machines: Vec<_> = daemons.iter().filter_map(ssh_machine).collect();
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
        }),
        retry_refused,
    };
    let generation = {
        let _sending = poison::lock(&SENDING, "sending machine link configuration");
        let mut current = poison::lock(&CURRENT, "machine link configuration");
        let previous = current.1.as_ref().filter(|plan| plan.applied);
        let applied = previous.is_some();
        let (socket, implicit) = previous.map_or_else(
            || (socket, local.is_none() && !set.machines.is_empty()),
            |plan| (plan.socket.clone(), plan.implicit),
        );
        current.0 += 1;
        current.1 = Some(Plan { socket, implicit, applied, set });
        current.0
    };
    let started = std::thread::Builder::new()
        .name("configure-machine-links".to_string())
        .spawn(move || publish(generation));
    if let Err(error) = started {
        log::warn("machine_links.configuration_not_sent", fields! { "error" => error });
    }
}

pub(super) fn reset() {
    let _ = take_coordinator();
}

pub(super) fn take_coordinator() -> Option<PathBuf> {
    let _sending = poison::lock(&SENDING, "sending machine link configuration");
    let mut current = poison::lock(&CURRENT, "machine link configuration");
    current.0 += 1;
    current.1.take().map(|plan| plan.socket)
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
    loop {
        let (socket, implicit) = {
            let current = poison::lock(&CURRENT, "machine link configuration");
            let Some(plan) = &current.1 else { return };
            if generation != current.0 {
                return;
            }
            (plan.socket.clone(), plan.implicit)
        };
        if implicit && let Ok(here) = start_here("the window cannot reach SSH machines") {
            if handover::age(&here.welcome.daemon_version) == Age::Older {
                let _ = handover::hand_over(
                    &socket,
                    Path::new(&here.binary),
                    here.data.as_deref().map(Path::new),
                    here.welcome.instance,
                );
            }
        }
        if let Ok((mut stream, welcome)) = connect(&socket) {
            if welcome
                .protocol
                .is_some_and(|protocol| protocol.minor >= proto::version::MACHINE_LINKS)
            {
                let sent = {
                    let _sending = poison::lock(&SENDING, "sending machine link configuration");
                    let set = {
                        let current = poison::lock(&CURRENT, "machine link configuration");
                        let Some(plan) = &current.1 else { return };
                        if generation != current.0 {
                            return;
                        }
                        plan.set.clone()
                    };
                    let replied = ask(&mut stream, Asked::SetMachineLinks(set));
                    if replied.as_ref().is_ok_and(|answer| answer.outcome() == proto::Outcome::Done)
                    {
                        let mut current = poison::lock(&CURRENT, "machine link configuration");
                        if current.0 == generation
                            && let Some(plan) = &mut current.1
                        {
                            plan.applied = true;
                        }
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
        }
        std::thread::sleep(Duration::from_nanos(attempts.failed().after));
    }
}

/// Waits on the local daemon a remote-only app started. A configured local backend already
/// restarts itself when its follower loses the connection.
fn wait_for_coordinator_loss(stream: &mut UnixStream, generation: u64) -> bool {
    if stream.set_read_timeout(Some(Duration::from_secs(1))).is_err() {
        return false;
    }
    while poison::lock(&CURRENT, "machine link configuration").0 == generation {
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
        let Some(plan) = &current.1 else { return Err(Unattached::Abandoned) };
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

fn connect(path: &Path) -> Result<(UnixStream, proto::Welcome), String> {
    let (stream, welcome) = muster_daemon_client::dial(
        path,
        proto::ConnectionKind::Control,
        "muster SSH configuration",
    )
    .map_err(|error| error.to_string())?;
    const PATIENCE: Duration = Duration::from_secs(8);
    stream.set_read_timeout(Some(PATIENCE)).map_err(|error| error.to_string())?;
    stream.set_write_timeout(Some(PATIENCE)).map_err(|error| error.to_string())?;
    Ok((stream, welcome))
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
    fn reordering_local_daemons_keeps_the_coordinator_after_it_accepts_links() {
        let _turn = crate::testing::fresh_session();
        let local = |name: &str| Daemon {
            id: DaemonId::new(name),
            endpoint: Endpoint::Local {
                socket_path: Some(format!(
                    "/tmp/muster-test/stage4-config-{}-{name}.sock",
                    std::process::id()
                )),
            },
        };
        let (first, second) = (local("first"), local("second"));
        configure(&[first.clone(), second.clone()], false);
        let original = {
            let mut current = poison::lock(&CURRENT, "machine link configuration");
            let plan = current.1.as_mut().expect("the app selected a coordinator");
            plan.applied = true;
            plan.socket.clone()
        };
        configure(&[second, first], true);
        assert_eq!(take_coordinator(), Some(original));
    }
}
