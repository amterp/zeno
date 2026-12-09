use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use muster_core::config::ThemeFile;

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

    muster_core::config::find_theme(name, muster_home)?.ok_or_else(|| {
        format!("No theme named {name:?}. Check the theme name or give the path to its TOML file.")
    })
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
        let package = |name: &str| {
            let record = muster_core::packages::Record {
                name: name.into(),
                source: "/src".into(),
                path: None,
                commit: "0123456789abcdef0123456789abcdef01234567".into(),
                replaces: Vec::new(),
            };
            let path = muster_home.join("packages").join(name).join(muster_core::packages::RECORD);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, record.to_toml()).unwrap();
        };
        package("example");
        install(".muster/packages/example/themes/custom.toml", "#234567");
        install(".muster/packages/example/themes/gruvbox-dark.toml", "#abcdef");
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
            ("gruvbox-dark", "#abcdef"),
            ("custom", "#234567"),
            ("custom.toml", "#345678"),
            ("upper.TOML", "#56789a"),
            ("~/custom.toml", "#345678"),
            (home.join("custom.toml").to_str().unwrap(), "#345678"),
        ] {
            let config = load_config(selection).unwrap();
            assert_eq!(config.appearance.colors.foreground.unwrap().to_string(), expected);
        }

        package("other");
        install(".muster/packages/other/themes/custom.toml", "#456789");
        let error = load_config("custom").unwrap_err();
        assert!(
            error.contains("example") && error.contains("other") && error.contains("file path")
        );
        install(".muster/themes/custom.toml", "#56789b");
        let local = load_config("custom").unwrap();
        assert_eq!(local.appearance.colors.foreground.unwrap().to_string(), "#56789b");
    }
}
