//! Config pushes shared by the app and headless `muster reload`.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use muster_core::composition::{Daemon, Endpoint};
use muster_core::config::Config;
use muster_core::daemon_settings::ConfigSchedules;
use muster_core::plugin_code::{PluginCode, Source};
use muster_daemon_proto::{self as proto, session_request};
use sha2::{Digest, Sha256};

pub const DISABLE_SCHEDULES: &str = "MUSTER_DISABLE_CONFIG_SCHEDULES";

pub fn plugins(config: &Config, directory: &Path, home: Option<&Path>) -> PluginCode {
    let mut code = PluginCode::read(directory, home);
    for plugin in &mut code.plugins {
        let named = plugin.package.as_deref().map(|label| label.split('@').next().unwrap_or(label));
        if let Some(spec) = config.packages.iter().find(|spec| Some(spec.name.as_str()) == named) {
            plugin.replaces.clone_from(&spec.replaces);
        }
    }
    code
}

pub fn set_plugins(code: &PluginCode, settings_json: &str) -> session_request::Request {
    let plugins = code
        .plugins
        .iter()
        .map(|plugin| session_request::PushedPlugin {
            source: match plugin.source {
                Source::Package => proto::PluginSourceKind::Package,
                Source::Local => proto::PluginSourceKind::Local,
                Source::User => proto::PluginSourceKind::User,
            }
            .into(),
            name: plugin.name.clone(),
            package: plugin.package.clone().unwrap_or_default(),
            repository: plugin.repository.clone().unwrap_or_default(),
            replaces: plugin.replaces.clone(),
            files: plugin
                .files
                .iter()
                .map(|(path, content)| session_request::PluginFile {
                    path: path.clone(),
                    content: content.clone(),
                    sha256: Sha256::digest(content).to_vec(),
                })
                .collect(),
        })
        .collect();
    let version = env!("CARGO_PKG_VERSION");
    let pushed_by = match muster_core::host::name() {
        host if host.is_empty() => format!("Muster {version}"),
        host => format!("Muster {version} on {host}"),
    };
    session_request::Request::SetPlugins(session_request::SetPlugins {
        plugins,
        settings_json: settings_json.to_string(),
        pushed_by,
        link_rules_generation: String::new(),
    })
}

pub fn plugins_for_minor(
    mut request: session_request::Request,
    minor: u32,
) -> session_request::Request {
    if minor < proto::version::PLUGIN_SPAWN
        && let session_request::Request::SetPlugins(plugins) = &mut request
        && let Ok(serde_json::Value::Object(mut settings)) =
            serde_json::from_str(&plugins.settings_json)
        && settings.remove(muster_core::config::MAX_SPAWNS_KEY).is_some()
    {
        plugins.settings_json = serde_json::Value::Object(settings).to_string();
    }
    request
}

pub fn local_daemon(config: &Config) -> Option<&Daemon> {
    config
        .daemons
        .iter()
        .filter(|daemon| matches!(daemon.endpoint, Endpoint::Local { .. }))
        .min_by_key(|daemon| daemon.id.as_str() != "local")
}

pub fn schedules(
    config: &Config,
    home: Option<&Path>,
    disabled: bool,
) -> Result<Option<ConfigSchedules>, String> {
    if disabled {
        return Ok(None);
    }
    let Some(home) = home else {
        return if config.schedules.is_empty() {
            Ok(None)
        } else {
            Err("Muster cannot identify the source of its schedules without a Muster home.".into())
        };
    };
    let path = home.join("state").join(format!("{}.schedule-source", proto::install::INSTALL));
    let source_install = match read_source(&path) {
        Ok(source) => Ok(source),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if config.schedules.is_empty() {
                return Ok(None);
            }
            create_source(&path)
        }
        Err(error) => Err(error),
    }
    .map_err(|error| {
        format!("Could not keep the config schedule source at {}: {error}", path.display())
    })?;
    Ok(Some(ConfigSchedules {
        source_install,
        schedules: config.schedules.clone(),
        local_daemon: local_daemon(config)
            .map_or_else(|| "local".into(), |daemon| daemon.id.to_string()),
    }))
}

pub fn set_schedules(
    settings: &ConfigSchedules,
    daemon: &str,
    remote: bool,
) -> session_request::Request {
    let schedules = settings
        .schedules
        .iter()
        .filter(|schedule| {
            schedule.enabled
                && schedule.daemons.iter().any(|target| {
                    if target == "local" {
                        !remote && daemon == settings.local_daemon
                    } else {
                        target == daemon
                    }
                })
        })
        .map(|schedule| proto::ConfigSchedule {
            id: schedule.id.clone(),
            cron: schedule.cron.clone(),
            argv: schedule.command.clone(),
            cwd: schedule.cwd.clone(),
            catch_up_ms: schedule.catch_up_ms,
        })
        .collect();
    session_request::Request::SetConfigSchedules(proto::SetConfigSchedules {
        source_install: settings.source_install.clone(),
        schedules,
    })
}

fn read_source(path: &Path) -> io::Result<String> {
    let source = fs::read_to_string(path)?;
    if source.len() == 32
        && source.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(source)
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, "expected a 32-digit hex identifier"))
    }
}

fn create_source(path: &Path) -> io::Result<String> {
    let mut random = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let mut source = String::with_capacity(2 * random.len());
    for byte in random {
        write!(source, "{byte:02x}").expect("writing to a String cannot fail");
    }
    let directory = path.parent().expect("the source file is in the state directory");
    fs::create_dir_all(directory)?;
    let staged = directory.join(format!(".schedule-source-{source}"));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&staged)?;
    let result = (|| {
        file.write_all(source.as_bytes())?;
        file.sync_all()?;
        // A simultaneous app and CLI start must agree on the identifier that reaches the daemon.
        match fs::hard_link(&staged, path) {
            Ok(()) => {
                File::open(directory)?.sync_all()?;
                Ok(source)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_source(path),
            Err(error) => Err(error),
        }
    })();
    let _ = fs::remove_file(staged);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_cap_is_omitted_for_old_daemons_without_losing_plugin_settings() {
        let settings = r#"{"max_spawns":5,"plugins":{"fixture":{"enabled":true}}}"#;
        let request = set_plugins(&PluginCode::default(), settings);
        let old = plugins_for_minor(request.clone(), proto::version::PLUGIN_SPAWN - 1);
        let session_request::Request::SetPlugins(old) = old else {
            panic!("expected a plugin push")
        };
        assert_eq!(old.settings_json, r#"{"plugins":{"fixture":{"enabled":true}}}"#);
        let current = plugins_for_minor(request.clone(), proto::version::PLUGIN_SPAWN);
        assert_eq!(request, current);
    }
}
