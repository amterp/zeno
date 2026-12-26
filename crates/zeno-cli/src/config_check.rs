//! `zeno config check`: the config file read as a window would read it, with no window.
//!
//! Through `zeno_core::config::read`, the function the window reads it with, so this refuses
//! exactly what a window would.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use zeno_core::config::{self, Config, ReadError, ReleaseTrack, Surroundings};

use crate::Trouble;

/// What `ZENO_CONFIG` is called: a config file named outright, as the app honors it
/// (`ConfigLocation.swift`).
const CONFIG: &str = "ZENO_CONFIG";

pub(crate) fn run(
    named: Option<&Path>,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let zeno_home = crate::environment::zeno_home(environment).map(PathBuf::from);
    let Some(path) = named.map(Path::to_path_buf).or_else(|| this_installs(environment)) else {
        let trouble = Trouble::Refused(
            "this command cannot tell where the config file is: neither $ZENO_HOME nor $HOME \
             is set. Name one with --file."
                .to_string(),
        );
        return crate::report(&trouble, json, errors);
    };
    // A window reads a file named outright even when nothing is there, and raises a config error.
    let named_outright = named.is_some() || environment.get(CONFIG).is_some_and(|n| !n.is_empty());
    let home = environment.get("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    let built_in_plugins = built_in_plugins(environment);
    let around = Surroundings {
        zeno_home: zeno_home.as_deref(),
        home: home.as_deref(),
        built_in_plugins: built_in_plugins.as_deref(),
    };
    let read = match config::read(&path, &around).config {
        Err(ReadError::Root(error)) if error.kind() == ErrorKind::NotFound && named_outright => {
            let trouble = Trouble::Refused(format!(
                "there is no config file at {}. A window told to read that file raises a config \
                 error. A new window starts with defaults. An open window keeps its settings.",
                path.display()
            ));
            return crate::report(&trouble, json, errors);
        }
        Err(ReadError::Root(error)) if error.kind() == ErrorKind::NotFound => {
            let said = if json {
                json!({
                    "path": path, "exists": false, "applies": true, "refused": null,
                    "sections": [], "plugin_settings_checked": false,
                    "release_track": ReleaseTrack::default().name(),
                })
                .to_string()
            } else {
                format!(
                    "No config file at {}. A new window starts with defaults. An open window \
                     keeps its settings.",
                    path.display()
                )
            };
            let _ = writeln!(out, "{said}");
            return 0;
        }
        Err(ReadError::Root(error)) => {
            let trouble = Trouble::Refused(format!(
                "could not read the config file at {}: {error}. A new window starts with \
                 defaults. An open window keeps its settings.",
                path.display()
            ));
            return crate::report(&trouble, json, errors);
        }
        Err(ReadError::Refused(detail)) => Err(detail),
        Ok(config) => Ok(config),
    };
    let _ = writeln!(out, "{}", said(&path, &read, built_in_plugins.is_some(), json));
    match read {
        Ok(config) if config.refused_sections.is_empty() => 0,
        _ => Trouble::Refused(String::new()).code(),
    }
}

/// The config file a window of this install reads: `$ZENO_CONFIG`, else `config.toml` in the
/// Zeno home.
pub(crate) fn this_installs(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(named) = environment.get(CONFIG).filter(|named| !named.is_empty()) {
        return Some(PathBuf::from(named));
    }
    crate::environment::zeno_home(environment).map(|home| Path::new(&home).join("config.toml"))
}

/// The built-in plugins of the daemon that ships with this CLI, if it can find that daemon and
/// they are there.
pub(crate) fn built_in_plugins(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    let cli = crate::starting::this_executable().ok()?;
    let daemon = crate::starting::daemon_beside(&cli, environment, Path::is_file).ok()?;
    let plugins = zeno_daemon_proto::install::daemon_data_beside(&daemon).join("plugins");
    plugins.is_dir().then_some(plugins)
}

fn said(path: &Path, read: &Result<Config, String>, plugins_checked: bool, json: bool) -> String {
    let sections = match read {
        Ok(config) => config.refused_sections.as_slice(),
        Err(_) => &[],
    };
    if json {
        return json!({
            "path": path,
            "exists": true,
            "applies": matches!(read, Ok(config) if config.refused_sections.is_empty()),
            "refused": read.as_ref().err(),
            "sections": sections.iter().map(|refused| json!({
                "section": refused.section,
                "detail": refused.detail,
            })).collect::<Vec<_>>(),
            // A refused file may be refused before its plugin settings are read.
            "plugin_settings_checked": read.as_ref().ok().map(|_| plugins_checked),
            "release_track": read.as_ref().ok().map(|config| config.release_track.name()),
        })
        .to_string();
    }
    let named_family = read.as_ref().is_ok_and(|config| config.appearance.font.family.is_some());
    let mut said = match read {
        Err(refusal) => {
            format!(
                "{} is refused. A new window starts with defaults. An open window keeps its \
                 settings. {refusal}",
                path.display()
            )
        }
        Ok(_) if sections.is_empty() && named_family => {
            format!("{}: config accepted.", path.display())
        }
        Ok(_) if sections.is_empty() => format!("{}: every setting applies.", path.display()),
        Ok(_) => {
            let names: Vec<String> =
                sections.iter().map(|refused| format!("[{}]", refused.section)).collect();
            let mut said = format!(
                "{} applies except {} at launch. A reload keeps both [keymap] and [text] as \
                 they were running.",
                path.display(),
                names.join(" and ")
            );
            for refused in sections {
                let _ = write!(said, "\n[{}]: {}", refused.section, refused.detail);
            }
            said
        }
    };
    if named_family {
        said.push_str("\nThe window checks whether the [font] family is installed.");
    }
    if !plugins_checked && read.is_ok() {
        said.push_str(
            "\nPlugin settings were not checked: this zeno has no daemon beside it, so it \
             cannot see the built-in plugins. Run the `zeno` the app links at \
             ~/.zeno/bin to check them.",
        );
    }
    said
}
