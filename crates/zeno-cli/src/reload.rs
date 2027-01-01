use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeno_core::composition::Endpoint;
use zeno_core::config::{self, Config, ReadError, Surroundings};
use zeno_core::daemon_settings::ConfigSchedules;
use zeno_core::plugin_code::{PluginCode, Source};
use zeno_daemon_launch::config as pushing;
use zeno_daemon_proto::session_request::Request;
use zeno_daemon_proto::{self as proto, ConnectionKind, Outcome, version};

use crate::{Trouble, config_check, daemon, environment, forward};

const PATIENCE: Duration = Duration::from_secs(10);

/// What a reload with no window pushes, and to which daemons.
pub(crate) struct Headless<'a> {
    /// The SSH daemons the config names too, not only this machine's.
    pub all: bool,
    pub json: bool,
    /// Whether the config's schedules are pushed with the plugins.
    pub schedules: bool,
    /// The one plugin whose load decides the outcome, where every plugin's does otherwise.
    pub only: Option<&'a str>,
}

impl Headless<'_> {
    /// What `zeno reload` pushes when no window answers: everything, judged on every plugin.
    pub(crate) fn of_reload(all: bool, json: bool) -> Headless<'static> {
        Headless { all, json, schedules: true, only: None }
    }
}

/// Reads the plugins and the config from disk and pushes them to the daemons. A plugin that a
/// daemon then reports as not loaded is an error, said as `<file>:<line>: <message>` with the
/// file where it was read.
pub(crate) fn headless(
    environment: &BTreeMap<String, String>,
    asked: &Headless,
) -> Result<String, Trouble> {
    let Headless { all, json, .. } = *asked;
    let path = config_check::this_installs(environment)
        .ok_or_else(|| Trouble::Refused("Zeno could not find its config without a home.".into()))?;
    let home = environment::zeno_home(environment).map(PathBuf::from);
    let config = read_config(&path, home.as_deref(), environment)?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let code = pushing::plugins(&config, dir, home.as_deref());
    for why in &code.unread {
        zeno_core::diagnostics::log::warn(
            "config.plugin_unread",
            zeno_core::fields! { "problem" => why },
        );
    }
    if let Some(only) = asked.only
        && !code.plugins.iter().any(|plugin| plugin.name == only)
    {
        // A plugin that could not be read is in no list, and why is the answer.
        let unread: Vec<&str> =
            code.unread.iter().filter(|why| why.contains(only)).map(String::as_str).collect();
        if !unread.is_empty() {
            return Err(Trouble::Refused(unread.join("\n")));
        }
        return Err(Trouble::Refused(format!(
            "no plugin called `{only}` was found beside {}: `user` is the init.lua there, and \
             every other is a directory in its plugins/ or in an installed package",
            path.display()
        )));
    }
    let disabled = environment.get(pushing::DISABLE_SCHEDULES).is_some_and(|value| value == "1");
    let schedules = if asked.schedules {
        pushing::schedules(&config, home.as_deref(), disabled).map_err(Trouble::Refused)?
    } else {
        None
    };
    let plugins_for = |remote| pushing::set_plugins(&code, &config.panes.plugin_settings, remote);
    let read_at = read_at(&code, dir, home.as_deref());
    let mut reloaded = Vec::new();
    let mut refused = Vec::new();
    // Asked about one plugin that was read, what else could not be read is not its failure.
    let mut broken: Vec<String> =
        if asked.only.is_some() { Vec::new() } else { code.unread.clone() };
    let mut note = |reports: Vec<proto::PluginReport>| {
        for line in not_loaded(&reports, asked.only, &read_at) {
            if !broken.contains(&line) {
                broken.push(line);
            }
        }
    };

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
        push_at(
            stream,
            &socket,
            &welcome,
            &plugins_for(false),
            schedules.as_ref(),
            local_name,
            false,
        )
    });
    match local_result {
        Ok(reports) => {
            note(reports);
            reloaded.push(local_name.to_string());
        }
        Err(trouble) if !all => return Err(trouble),
        Err(trouble) => refused.push(format!("{local_name}: {}", trouble.detail())),
    }

    if all {
        let plugins = plugins_for(true);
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
                Ok(reports) => {
                    note(reports);
                    reloaded.push(daemon.id.to_string());
                }
                Err(trouble) => refused.push(format!("{}: {}", daemon.id, trouble.detail())),
            }
        }
    }

    refused.extend(broken);
    if !refused.is_empty() {
        return Err(Trouble::Refused(refused.join("\n")));
    }
    Ok(if json { serde_json::json!({ "reloaded": reloaded }).to_string() } else { String::new() })
}

/// Where each plugin that is pushed was read, by its source and name.
fn read_at(
    code: &PluginCode,
    directory: &Path,
    home: Option<&Path>,
) -> Vec<(proto::PluginSourceKind, String, PathBuf)> {
    let packaged = home.map(zeno_core::packages::plugin_sources).unwrap_or_default();
    code.plugins
        .iter()
        .filter_map(|plugin| {
            Some(match plugin.source {
                Source::User => {
                    (proto::PluginSourceKind::User, plugin.name.clone(), directory.to_path_buf())
                }
                Source::Local => (
                    proto::PluginSourceKind::Local,
                    plugin.name.clone(),
                    directory.join("plugins").join(&plugin.name),
                ),
                Source::Package => {
                    let found = packaged.iter().find(|found| {
                        found.directory.file_name().is_some_and(|name| *name == *plugin.name)
                    })?;
                    (proto::PluginSourceKind::Package, plugin.name.clone(), found.directory.clone())
                }
            })
        })
        .collect()
}

/// A line for each pushed plugin a daemon did not load, of `only` alone when one is named.
fn not_loaded(
    reports: &[proto::PluginReport],
    only: Option<&str>,
    read_at: &[(proto::PluginSourceKind, String, PathBuf)],
) -> Vec<String> {
    reports
        .iter()
        .filter(|report| report.source() != proto::PluginSourceKind::Builtin)
        .filter(|report| {
            matches!(report.health(), proto::PluginHealth::Failed | proto::PluginHealth::NotLoaded)
        })
        .filter(|report| only.is_none_or(|only| report.name == only))
        .map(|report| {
            let directory = read_at
                .iter()
                .find(|(source, name, _)| *source == report.source() && *name == report.name)
                .map(|(_, _, directory)| directory.as_path());
            located(&report.name, &report.problem, directory)
        })
        .collect()
}

/// A plugin's problem as an editor reads an error: `<file>:<line>: <message>` with the file
/// where it is on this machine, when the problem names a line of one of the plugin's files.
fn located(name: &str, problem: &str, directory: Option<&Path>) -> String {
    let said = problem.strip_prefix("It did not load: ").unwrap_or(problem);
    let names_a_line = said.split_once(".lua:").is_some_and(|(file, rest)| {
        !file.contains(char::is_whitespace)
            && rest.starts_with(|digit: char| digit.is_ascii_digit())
    });
    match directory {
        Some(directory) if names_a_line => format!("{}/{said}", directory.display()),
        Some(directory) => format!("{}: plugin `{name}`: {said}", directory.display()),
        None => format!("plugin `{name}`: {said}"),
    }
}

pub(crate) fn read_config(
    path: &Path,
    zeno_home: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> Result<Config, Trouble> {
    let home = environment.get("HOME").filter(|home| !home.is_empty()).map(Path::new);
    let built_in = config_check::built_in_plugins(environment);
    let around = Surroundings { zeno_home, home, built_in_plugins: built_in.as_deref() };
    match config::read(path, &around).config {
        Ok(config) if config.refused_sections.is_empty() => Ok(config),
        Ok(config) => Err(Trouble::Refused(format!(
            "{}: {}",
            path.display(),
            config.refused_sections[0].detail
        ))),
        Err(ReadError::Refused(why)) => Err(Trouble::Refused(why)),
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
) -> Result<Vec<proto::PluginReport>, Trouble> {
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
) -> Result<Vec<proto::PluginReport>, Trouble> {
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
    let mut reports = Vec::new();
    if !remote && minor == version::PLUGIN_LINK_RULES {
        refused.push(
            "this daemon cannot preserve workstation link rules during a disk reload. Use +             `zeno reload` with the window open or update the daemon."
                .to_string(),
        );
    } else if minor >= version::PLUGINS {
        let mut plugins = pushing::plugins_for_minor(plugins.clone(), minor);
        if !remote && let Request::SetPlugins(set) = &mut plugins {
            set.keep_link_rules_generation = minor >= version::KEEP_LINK_RULES_GENERATION;
        }
        let answer = send(plugins, 1)?;
        if !matches!(answer.outcome(), Outcome::Done | Outcome::AlreadySo) {
            refused.push(answer.reason);
        } else if let Some(proto::answer::Detail::Plugins(loaded)) = answer.detail {
            reports = loaded.plugins;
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
    if refused.is_empty() { Ok(reports) } else { Err(Trouble::Refused(refused.join("\n"))) }
}
