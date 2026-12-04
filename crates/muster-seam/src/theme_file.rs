use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use muster_core::config::{ThemeFile, built_in_theme};

pub(crate) fn load(name: &str, config: &Path) -> Result<ThemeFile, String> {
    let muster_home = muster_daemon_proto::install::muster_home(|name| std::env::var(name).ok());
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    resolve(name, config, muster_home.as_deref(), home.as_deref())
}

fn resolve(
    name: &str,
    config: &Path,
    muster_home: Option<&Path>,
    home: Option<&Path>,
) -> Result<ThemeFile, String> {
    let path = Path::new(name);
    if let Ok(relative) = path.strip_prefix("~/") {
        let home = home.ok_or_else(|| format!("Cannot find HOME to open theme {name:?}."))?;
        return read(&home.join(relative));
    }
    if path.is_absolute()
        || name.contains('/')
        || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        let directory = config.parent().unwrap_or_else(|| Path::new(""));
        return read(&directory.join(path));
    }

    let filename = format!("{name}.toml");
    if let Some(muster_home) = muster_home
        && let Some(user_theme) = optional(&muster_home.join("themes").join(&filename))?
    {
        return Ok(user_theme);
    }
    if let Some(theme) = built_in_theme(name) {
        return Ok(theme);
    }
    if let Some(muster_home) = muster_home
        && let Some(package_theme) = package(&muster_home.join("packages"), &filename)?
    {
        return Ok(package_theme);
    }
    Err(format!("No theme named {name:?}. Check the theme name or give the path to its TOML file."))
}

fn read(path: &Path) -> Result<ThemeFile, String> {
    optional(path)?.ok_or_else(|| format!("Theme file {} does not exist.", path.display()))
}

fn optional(path: &Path) -> Result<Option<ThemeFile>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(ThemeFile::new(path.display().to_string(), text))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Could not read theme file {}: {error}.", path.display())),
    }
}

fn package(directory: &Path, filename: &str) -> Result<Option<ThemeFile>, String> {
    let describe = |error| format!("Could not list themes in {}: {error}.", directory.display());
    let packages = match fs::read_dir(directory) {
        Ok(packages) => packages,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(describe(error)),
    };
    let mut matches = Vec::new();
    for entry in packages {
        let entry = entry.map_err(describe)?;
        if entry.path().is_dir() {
            let path = entry.path().join("themes").join(filename);
            if path
                .try_exists()
                .map_err(|error| format!("Could not read {}: {error}.", path.display()))?
            {
                matches.push(path);
            }
        }
    }
    if matches.len() > 1 {
        matches.sort();
        let paths = matches.iter().map(|path| path.display().to_string()).collect::<Vec<_>>();
        return Err(format!(
            "More than one package provides {filename:?}: {}. Set `theme` to the file path.",
            paths.join(", ")
        ));
    }
    matches.pop().as_deref().map(read).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use muster_core::config::parse_with_theme;

    #[test]
    fn names_and_paths_resolve_at_the_config_edge() {
        let daemon = muster_harness::Daemon::start_built();
        let home = daemon.root();
        let muster_home = home.join(".muster");
        let config = home.join("config.toml");
        let install = |relative: &str, foreground: &str| {
            let path = home.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("[colors]\nforeground = {foreground:?}\n")).unwrap();
        };
        install(".muster/themes/tokyo-night.toml", "#123456");
        install(".muster/packages/example/themes/custom.toml", "#234567");
        install("custom.toml", "#345678");
        install("upper.TOML", "#56789a");

        let load_config = |selection: &str| {
            parse_with_theme(&format!("theme = {selection:?}"), |name| {
                resolve(name, &config, Some(&muster_home), Some(home))
            })
        };
        for (selection, expected) in [
            ("tokyo-night", "#123456"),
            ("catppuccin-latte", "#4c4f69"),
            ("custom", "#234567"),
            ("custom.toml", "#345678"),
            ("upper.TOML", "#56789a"),
            ("~/custom.toml", "#345678"),
            (home.join("custom.toml").to_str().unwrap(), "#345678"),
        ] {
            let config = load_config(selection).unwrap();
            assert_eq!(config.appearance.colors.foreground.unwrap().to_string(), expected);
        }

        install(".muster/packages/other/themes/custom.toml", "#456789");
        let error = load_config("custom").unwrap_err();
        assert!(
            error.contains("example") && error.contains("other") && error.contains("file path")
        );
    }
}
