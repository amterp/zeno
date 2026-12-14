use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use muster_core::composition::Endpoint;
use muster_core::config::{self, Config, ReadError, Surroundings};
use muster_core::daemon_settings::ConfigSchedules;
use muster_daemon_launch::config as pushing;
use muster_daemon_proto::session_request::Request;
use muster_daemon_proto::{self as proto, ConnectionKind, Outcome, version};

use crate::{Trouble, config_check, daemon, environment, forward};

const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) fn headless(
    environment: &BTreeMap<String, String>,
    all: bool,
    json: bool,
) -> Result<String, Trouble> {
    let path = config_check::this_installs(environment).ok_or_else(|| {
        Trouble::Refused("Muster could not find its config without a home.".into())
    })?;
    let home = environment::muster_home(environment).map(PathBuf::from);
    let config = read_config(&path, home.as_deref(), environment)?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let code = pushing::plugins(&config, dir, home.as_deref());
    for why in &code.unread {
        muster_core::diagnostics::log::warn(
            "config.plugin_unread",
            muster_core::fields! { "problem" => why },
        );
    }
    let disabled = environment.get(pushing::DISABLE_SCHEDULES).is_some_and(|value| value == "1");
    let schedules =
        pushing::schedules(&config, home.as_deref(), disabled).map_err(Trouble::Refused)?;
    let plugins = pushing::set_plugins(&code, &config.panes.plugin_settings);
    let mut reloaded = Vec::new();
    let mut refused = Vec::new();

    let local = pushing::local_daemon(&config);
    let local_name = local.map_or("local", |daemon| daemon.id.as_str());
    let local_socket = || match local.map(|daemon| &daemon.endpoint) {
        Some(Endpoint::Local { socket_path: Some(path) }) => Ok(PathBuf::from(path)),
        _ => daemon::socket_or_refusal(environment),
    };
    let local_result = local_socket().and_then(|socket| {
        let may_start = daemon::MayStart { environment, json };
        let (stream, welcome) =
            daemon::connect_or_start(&socket, ConnectionKind::Control, may_start)?;
        push_at(stream, &socket, &welcome, &plugins, schedules.as_ref(), local_name, false)
    });
    match local_result {
        Ok(()) => reloaded.push(local_name.to_string()),
        Err(trouble) if !all => return Err(trouble),
        Err(trouble) => refused.push(format!("{local_name}: {}", trouble.detail())),
    }

    if all {
        for daemon in &config.daemons {
            let Endpoint::Ssh { host, options, socket_path } = &daemon.endpoint else {
                continue;
            };
            let machine = proto::SshMachine {
                name: daemon.id.to_string(),
                host: host.clone(),
                options: options.clone(),
                socket: socket_path.clone(),
            };
            match push_remote(environment, machine, &plugins, schedules.as_ref()) {
                Ok(()) => reloaded.push(daemon.id.to_string()),
                Err(trouble) => refused.push(format!("{}: {}", daemon.id, trouble.detail())),
            }
        }
    }

    if !refused.is_empty() {
        return Err(Trouble::Refused(refused.join("\n")));
    }
    Ok(if json { serde_json::json!({ "reloaded": reloaded }).to_string() } else { String::new() })
}

fn read_config(
    path: &Path,
    muster_home: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> Result<Config, Trouble> {
    let home = environment.get("HOME").filter(|home| !home.is_empty()).map(Path::new);
    let built_in = config_check::built_in_plugins(environment);
    let around = Surroundings { muster_home, home, built_in_plugins: built_in.as_deref() };
    match config::read(path, &around).config {
        Ok(config) if config.refused_sections.is_empty() => Ok(config),
        Ok(config) => Err(Trouble::Refused(format!(
            "{}: {}",
            path.display(),
            config.refused_sections[0].detail
        ))),
        Err(ReadError::Refused(why)) => Err(Trouble::Refused(why)),
        Err(ReadError::Root(error))
            if error.kind() == ErrorKind::NotFound
                && environment.get(config_check::CONFIG).is_none_or(String::is_empty) =>
        {
            Ok(Config::default())
        }
        Err(ReadError::Root(error)) => {
            Err(Trouble::Refused(format!("Could not read config at {}: {error}", path.display())))
        }
    }
}

fn push_remote(
    environment: &BTreeMap<String, String>,
    machine: proto::SshMachine,
    plugins: &Request,
    schedules: Option<&ConfigSchedules>,
) -> Result<(), Trouble> {
    let name = machine.name.clone();
    let answer = forward::ask(
        Request::GetMachineLink(proto::GetMachineLink {
            name: name.clone(),
            expected: Some(machine),
        }),
        environment,
        PATIENCE,
        version::MACHINE_LINKS,
    )?;
    if let Some(proto::answer::Detail::MachineLink(link)) = answer.detail
        && !link.local_socket.is_empty()
    {
        let socket = Path::new(&link.local_socket);
        let (stream, welcome) = daemon::connect_welcomed(socket, ConnectionKind::Control)?;
        return push_at(stream, socket, &welcome, plugins, schedules, &name, true);
    }
    Err(Trouble::Unreachable("no reachable configured SSH link".into()))
}

fn push_at(
    mut stream: UnixStream,
    socket: &Path,
    welcome: &proto::Welcome,
    plugins: &Request,
    schedules: Option<&ConfigSchedules>,
    name: &str,
    remote: bool,
) -> Result<(), Trouble> {
    let mut send = |request, id| {
        let envelope = proto::Request {
            id,
            service: Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(request),
            })),
        };
        daemon::send(&mut stream, socket, &envelope)?;
        daemon::answer_within(&mut stream, socket, Some(PATIENCE))
    };
    let minor = welcome.protocol.unwrap_or_default().minor;
    let mut refused = Vec::new();
    if minor >= version::PLUGINS {
        let answer = send(plugins.clone(), 1)?;
        if !matches!(answer.outcome(), Outcome::Done | Outcome::AlreadySo) {
            refused.push(answer.reason);
        }
    } else {
        refused.push("this daemon is too old to receive the plugin config".into());
    }
    if let Some(settings) = schedules {
        let request = pushing::set_schedules(settings, name, remote);
        if minor >= version::CONFIG_SCHEDULES {
            let answer = send(request, 2)?;
            if !matches!(answer.outcome(), Outcome::Done | Outcome::AlreadySo) {
                refused.push(answer.reason);
            }
        } else if let Request::SetConfigSchedules(set) = request
            && !set.schedules.is_empty()
        {
            refused.push("this daemon is too old to receive config schedules".into());
        }
    }
    if refused.is_empty() { Ok(()) } else { Err(Trouble::Refused(refused.join("\n"))) }
}
