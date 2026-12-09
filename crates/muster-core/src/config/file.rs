//! Reading a config file as it sits on a machine: what its names lead to on disk, and the
//! plugin settings checked against what is installed there.
//!
//! The window and `muster config check` both read the file through [`read`], so the check
//! refuses exactly what the window would.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{Config, ThemeFile, check_plugin_settings, find_theme, parse_with_theme};

/// Where a config file's names lead on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct Surroundings<'a> {
    /// The Muster home, which holds installed themes and packages.
    pub muster_home: Option<&'a Path>,
    /// The person's home, for a theme named `~/...`.
    pub home: Option<&'a Path>,
    /// The daemon data directory's `plugins/`, the built-in plugins. Without it plugin settings
    /// go unchecked, since every built-in plugin's settings would look like a misspelling.
    pub built_in_plugins: Option<&'a Path>,
}

/// Reads the text of the config file at `path`: [`parse_with_theme`] with its theme resolved
/// beside the file, then its plugin settings checked against the plugins installed here.
pub fn read(text: &str, path: &Path, around: &Surroundings<'_>) -> Result<Config, String> {
    let config = parse_with_theme(text, |theme| resolve_theme(theme, path, around))?;
    if let Some(built_in) = around.built_in_plugins.filter(|plugins| plugins.is_dir()) {
        let installed = installed_plugins(&config, path, built_in, around.muster_home);
        check_plugin_settings(&config.panes.plugin_settings, &installed)?;
    }
    Ok(config)
}

/// The theme a config file's `theme` names: a path, relative to the file or under `~/`, or the
/// name of an installed or built-in theme.
pub fn resolve_theme(
    name: &str,
    config: &Path,
    around: &Surroundings<'_>,
) -> Result<ThemeFile, String> {
    let path = Path::new(name);
    if let Ok(relative) = path.strip_prefix("~/") {
        let home =
            around.home.ok_or_else(|| format!("Cannot find HOME to open theme {name:?}."))?;
        return read_theme(&home.join(relative));
    }
    if path.is_absolute()
        || name.contains('/')
        || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        let directory = config.parent().unwrap_or_else(|| Path::new(""));
        return read_theme(&directory.join(path));
    }

    find_theme(name, around.muster_home)?.ok_or_else(|| {
        format!("No theme named {name:?}. Check the theme name or give the path to its TOML file.")
    })
}

fn read_theme(path: &Path) -> Result<ThemeFile, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(ThemeFile::new(path.display().to_string(), text)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Err(format!("Theme file {} does not exist.", path.display()))
        }
        Err(error) => Err(format!("Could not read theme file {}: {error}.", path.display())),
    }
}

/// The plugins whose settings `config` may set, in the order a daemon layers them, a later one
/// replacing an earlier one of the same name: built-in, then packages, then the `plugins/`
/// beside the file. A package's plugin takes a built-in one's place only where its package's
/// `replaces` lists the name, as the daemon decides.
fn installed_plugins(
    config: &Config,
    path: &Path,
    built_in: &Path,
    muster_home: Option<&Path>,
) -> crate::plugin_code::Installed {
    let local: Option<PathBuf> = path.parent().map(|directory| directory.join("plugins"));
    let packages = muster_home
        .map(|home| crate::packages::installed(&crate::packages::root(home)))
        .unwrap_or_default();
    let mut installed = crate::plugin_code::installed(&[built_in]);
    let shipped_names: Vec<String> = installed.keys().cloned().collect();
    // The first package's plugin of a name is the one pushed, as `PluginCode::read` keeps it.
    let mut pushed: Vec<String> = Vec::new();
    for package in &packages {
        let offered =
            crate::plugin_code::installed(&[package.kind(crate::packages::PLUGINS).as_path()]);
        for (name, settings) in offered {
            if pushed.contains(&name) {
                continue;
            }
            pushed.push(name.clone());
            let listed = config.packages.iter().find(|spec| spec.name == package.record.name);
            let may_replace = listed.map_or_else(
                || package.record.may_replace(&name),
                |spec| spec.replaces.contains(&name),
            );
            if !shipped_names.contains(&name) || may_replace {
                installed.insert(name, settings);
            }
        }
    }
    installed.extend(crate::plugin_code::installed(
        &local.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
    ));
    installed
}
