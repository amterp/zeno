use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Subcommand;
use serde_json::{Value, json};
use zeno_daemon_proto as proto;
use zeno_daemon_proto::forward_endpoint::Address;
use zeno_daemon_proto::forward_request::{Action, List};
use zeno_daemon_proto::{ConnectionKind, connection, install, version};

use crate::{Trouble, daemon, dial, environment, relay, windowless};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const WINDOW_TIMEOUT: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Start a forward and print its ID and listening address
    Add {
        /// Name of the SSH daemon in config.toml
        daemon: String,
        /// Port or absolute Unix socket to listen on here
        #[arg(long, required_unless_present = "remote", conflicts_with = "remote")]
        local: Option<String>,
        /// Port or absolute Unix socket to listen on at the SSH machine
        #[arg(long)]
        remote: Option<String>,
        /// Port or absolute Unix socket to reach on the other machine
        #[arg(long)]
        to: String,
    },
    /// Show forwards and their current state
    List {
        /// Show only forwards for this SSH daemon
        daemon: Option<String>,
    },
    /// Close the forward with this ID
    Remove { id: String },
    /// Open a TCP port listening in a pane's process tree
    Open {
        /// Pane to open a port from, or the pane this is running in
        #[arg(long, value_parser = crate::args::reference)]
        pane: Option<String>,
        /// The pane, as --pane names it
        #[arg(value_name = "REF", value_parser = crate::args::reference, conflicts_with = "pane")]
        bare_pane: Option<String>,
        /// Port to open when the pane listens on several
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
    },
}

pub(crate) fn run(
    command: Command,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    let action = match command {
        Command::Add { daemon, local, remote, to } => Action::Add(proto::ForwardSpec {
            machine: daemon,
            reverse: remote.is_some(),
            listen: Some(endpoint(&local.or(remote).unwrap_or_default(), true)?),
            target: Some(endpoint(&to, false)?),
            expected_daemon_socket: None,
            opened_for_pane: None,
        }),
        Command::List { daemon } => Action::List(List { machine: daemon }),
        Command::Remove { id } => Action::Remove(id),
        Command::Open { .. } => {
            return Err(Trouble::Refused("opening a pane's port needs a window".into()));
        }
    };
    let removed = matches!(action, Action::Remove(_));
    let entries = request(action, environment, COMMAND_TIMEOUT)?;
    if removed {
        return Ok(if json { json!({ "removed": true }).to_string() } else { String::new() });
    }
    Ok(if json {
        Value::Array(entries.iter().map(entry_json).collect()).to_string()
    } else {
        lines(&entries)
    })
}

/// Has the window open a port its pane listens on in the window's browser, and says where.
///
/// The URL is printed only where it works: from a pane on an SSH machine it names the window's
/// end of a forward, which that machine cannot reach.
pub(crate) fn open(
    request: &zeno_proto::Request,
    socket: Option<&str>,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    use zeno_proto::response::Payload;

    let (_, answer) = dial::ask_routed(request, socket, environment, COMMAND_TIMEOUT)?;
    let Some(Payload::PanePortOpened(opened)) = answer.payload else {
        crate::answer_here(&answer, json, environment)?;
        return Err(Trouble::Refused("the window did not say what it opened".into()));
    };
    Ok(if json {
        json!({ "url": opened.url, "reachable_here": opened.reachable_from_asker }).to_string()
    } else if opened.reachable_from_asker {
        opened.url
    } else {
        "opened in the browser on the machine the window runs on".to_string()
    })
}

fn endpoint(typed: &str, listen: bool) -> Result<proto::ForwardEndpoint, Trouble> {
    let address = if typed.starts_with('/') {
        Address::Socket(typed.to_string())
    } else if let Ok(port) = typed.parse::<u16>()
        && (listen || port != 0)
    {
        Address::Port(u32::from(port))
    } else {
        return Err(Trouble::Refused(format!(
            "expected a TCP port or absolute Unix socket, got {typed:?}"
        )));
    };
    Ok(proto::ForwardEndpoint { address: Some(address) })
}

pub(crate) fn coordinator(environment: &BTreeMap<String, String>) -> Result<PathBuf, Trouble> {
    if let Some(path) = environment::zeno_home(environment)
        .map(|home| install::ssh_coordinator_record(Path::new(&home)))
        .and_then(|record| std::fs::read_to_string(record).ok())
        .filter(|path| Path::new(path).is_absolute())
    {
        return Ok(PathBuf::from(path));
    }
    daemon::socket_or_refusal(environment)
}

pub(crate) fn ask(
    asked: proto::session_request::Request,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
    since: u32,
) -> Result<proto::Answer, Trouble> {
    let (socket, stream, welcome) = reached(environment, timeout)?;
    ask_at(asked, &socket, stream, &welcome, timeout, since)
}

/// Asks the coordinator for something that ends when it ends, such as a copy, and returns its
/// answer whatever that is.
pub(crate) fn ask_for_as_long_as_it_takes(
    asked: proto::session_request::Request,
    environment: &BTreeMap<String, String>,
) -> Result<proto::Answer, Trouble> {
    let (socket, mut stream, _) = reached(environment, COMMAND_TIMEOUT)?;
    let service = proto::request::Service::Session(proto::SessionRequest { request: Some(asked) });
    daemon::send(&mut stream, &socket, &proto::Request { id: 1, service: Some(service) })?;
    daemon::answer_within(&mut stream, &socket, None)
}

fn reached(
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<(PathBuf, UnixStream, proto::Welcome), Trouble> {
    let socket = coordinator(environment)?;
    let mut stream = UnixStream::connect(&socket)
        .map_err(|error| Trouble::Unreachable(format!("{}: {error}", socket.display())))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let welcome = connection::open(&mut stream, ConnectionKind::Control, "zeno SSH")
        .map_err(|error| Trouble::Unreachable(error.to_string()))?;
    Ok((socket, stream, welcome))
}

fn ask_at(
    asked: proto::session_request::Request,
    socket: &Path,
    stream: UnixStream,
    welcome: &proto::Welcome,
    timeout: Duration,
    since: u32,
) -> Result<proto::Answer, Trouble> {
    if let Some(problem) = version::too_old(
        "the SSH coordinator",
        welcome.protocol.as_ref(),
        since,
        "manage SSH links for this command",
        "changed",
    ) {
        return Err(Trouble::Refused(problem));
    }
    let service = proto::request::Service::Session(proto::SessionRequest { request: Some(asked) });
    let answer = windowless::answered_within(stream, socket, service, timeout)?;
    if matches!(answer.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo) {
        Ok(answer)
    } else {
        Err(Trouble::Refused(answer.reason))
    }
}

pub(crate) fn request(
    action: Action,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<Vec<proto::ForwardEntry>, Trouble> {
    let removed = matches!(action, Action::Remove(_));
    let answer = ask(
        proto::session_request::Request::Forward(proto::ForwardRequest { action: Some(action) }),
        environment,
        timeout,
        version::SSH_FORWARDS,
    )?;
    match answer.detail {
        Some(proto::answer::Detail::Forwards(forwards)) => Ok(forwards.entries),
        _ if removed => Ok(Vec::new()),
        _ => Err(Trouble::Refused("the coordinator did not return its forwards".into())),
    }
}

fn endpoint_text(endpoint: Option<&proto::ForwardEndpoint>) -> String {
    match endpoint.and_then(|endpoint| endpoint.address.as_ref()) {
        Some(Address::Port(port)) => format!("127.0.0.1:{port}"),
        Some(Address::Ipv6Port(port)) => format!("[::1]:{port}"),
        Some(Address::Socket(path)) => path.clone(),
        None => String::new(),
    }
}

fn entry_json(entry: &proto::ForwardEntry) -> Value {
    let default = proto::ForwardSpec::default();
    let spec = entry.spec.as_ref().unwrap_or(&default);
    let mut row = json!({
        "id": entry.id,
        "daemon": spec.machine,
        "direction": if spec.reverse { "remote" } else { "local" },
        "listen": endpoint_text(entry.bound.as_ref().or(spec.listen.as_ref())),
        "target": endpoint_text(spec.target.as_ref()),
        "state": if entry.active { "active" } else { "reconnecting" },
        "detail": entry.detail,
    });
    if let Some(pane) = &spec.opened_for_pane {
        row["pane"] = json!(pane);
    }
    row
}

fn lines(entries: &[proto::ForwardEntry]) -> String {
    entries
        .iter()
        .map(|entry| {
            let default = proto::ForwardSpec::default();
            let spec = entry.spec.as_ref().unwrap_or(&default);
            let machine = &spec.machine;
            let listen = endpoint_text(entry.bound.as_ref().or(spec.listen.as_ref()));
            let target = endpoint_text(spec.target.as_ref());
            let sides = if spec.reverse {
                format!("{machine}:{listen} -> local:{target}")
            } else {
                format!("local:{listen} -> {machine}:{target}")
            };
            let state = if entry.active { "active" } else { &entry.detail };
            let pane = spec
                .opened_for_pane
                .as_ref()
                .map(|pane| format!(" for pane {pane}"))
                .unwrap_or_default();
            format!("{} {sides} ({state}){pane}", entry.id)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn window(
    rendered: String,
    window: Option<&zeno_proto::Window>,
    environment: &BTreeMap<String, String>,
    json: bool,
    relay: Option<&relay::Window>,
) -> String {
    if window.is_some_and(|window| window.daemons.iter().all(|daemon| daemon.host.is_empty())) {
        return rendered;
    }
    let entries = if let Some(window) = relay {
        window_forwards(window)
    } else {
        request(Action::List(List { machine: None }), environment, WINDOW_TIMEOUT)
    };
    let Ok(mut entries) = entries else {
        return rendered;
    };
    if let Some(window) = window {
        entries.retain(|entry| {
            entry.spec.as_ref().is_some_and(|spec| {
                window.daemons.iter().any(|daemon| daemon.daemon_id == spec.machine)
            })
        });
    }
    if entries.is_empty() {
        return rendered;
    }
    if json {
        let Ok(mut value) = serde_json::from_str::<Value>(&rendered) else { return rendered };
        value["forwards"] = Value::Array(entries.iter().map(entry_json).collect());
        value.to_string()
    } else {
        format!("{}\n\nSSH forwards\n{}", rendered.trim_end(), lines(&entries))
    }
}

fn window_forwards(window: &relay::Window) -> Result<Vec<proto::ForwardEntry>, Trouble> {
    use zeno_proto::relay_daemon_control::Target;
    let (stream, welcome) =
        window.connect(Target::SshForwards(zeno_proto::ReadSshForwards {}), WINDOW_TIMEOUT)?;
    let answer = ask_at(
        proto::session_request::Request::Forward(proto::ForwardRequest {
            action: Some(Action::List(List { machine: None })),
        }),
        Path::new("SSH coordinator"),
        stream,
        &welcome,
        WINDOW_TIMEOUT,
        version::SSH_FORWARDS,
    )?;
    match answer.detail {
        Some(proto::answer::Detail::Forwards(forwards)) => Ok(forwards.entries),
        _ => Err(Trouble::Refused("the coordinator did not return its forwards".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_entry_json_names_its_target_daemon() {
        let entry = proto::ForwardEntry {
            id: "f-1".into(),
            spec: Some(proto::ForwardSpec {
                machine: "devenv".into(),
                reverse: false,
                listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(8080)) }),
                target: Some(proto::ForwardEndpoint { address: Some(Address::Port(3000)) }),
                expected_daemon_socket: None,
                opened_for_pane: None,
            }),
            bound: None,
            active: true,
            detail: String::new(),
        };
        let value = entry_json(&entry);
        assert_eq!(value["daemon"], "devenv");
        assert!(value.get("machine").is_none());
    }
}
