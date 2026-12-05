//! The Lua plugins an app pushes to every daemon it follows (`docs/lua-plugins.md`, section
//! 10.2): the `init.lua` beside `config.toml`, which is the `user` plugin, and each plugin
//! directory in the `plugins/` beside it. A daemon reads no file of the app's machine, so the app
//! reads them and sends their bytes.

use std::collections::BTreeMap;
use std::path::Path;

use crate::plugin_setting::SettingSpec;

/// Every plugin read, by where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginCode {
    pub plugins: Vec<Plugin>,
    /// What could not be read, a sentence each, for the log: the rest is pushed without it.
    pub unread: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    pub source: Source,
    /// `user` for the `init.lua`; a local plugin's directory name, which its `plugin.toml`
    /// has to give too.
    pub name: String,
    /// Each file by its path inside the plugin, with `/` between parts.
    pub files: BTreeMap<String, Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A directory in the `plugins/` beside `config.toml`.
    Local,
    /// The `init.lua` beside `config.toml`.
    User,
}

impl PluginCode {
    /// The plugins beside the config file in `directory`.
    pub fn read(directory: &Path) -> PluginCode {
        let mut code = PluginCode::default();
        let local = directory.join("plugins");
        if let Ok(entries) = std::fs::read_dir(&local) {
            let mut directories: Vec<_> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join("plugin.toml").is_file())
                .collect();
            directories.sort();
            for plugin in directories {
                let name = plugin.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut files = BTreeMap::new();
                match read_tree(&plugin, &plugin, &mut files) {
                    Ok(()) => code.plugins.push(Plugin { source: Source::Local, name, files }),
                    Err(error) => code.unread.push(format!(
                        "the plugin in {} could not be read, so it is not pushed: {error}",
                        plugin.display()
                    )),
                }
            }
        }
        let init = directory.join("init.lua");
        match std::fs::read(&init) {
            Ok(bytes) => code.plugins.push(Plugin {
                source: Source::User,
                name: "user".to_string(),
                files: BTreeMap::from([("init.lua".to_string(), bytes)]),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => code.unread.push(format!(
                "{} could not be read, so no user plugin is pushed: {error}",
                init.display()
            )),
        }
        code
    }
}

/// The plugins installed where a config file can name them, and the settings each declares;
/// none for a plugin that takes any key, as the `user` plugin does.
pub type Installed = BTreeMap<String, Option<BTreeMap<String, SettingSpec>>>;

/// The name a `plugin.toml` gives and the settings it declares, or None when it cannot be read. A
/// setting whose declaration does not read is left out, so a value for it is refused as one the
/// plugin does not declare, as the plugin itself would refuse it.
pub fn declared(manifest: &str) -> Option<(String, BTreeMap<String, SettingSpec>)> {
    let table: toml::Table = manifest.parse().ok()?;
    let name = table.get("name")?.as_str()?.to_string();
    let settings = match table.get("settings") {
        Some(toml::Value::Table(settings)) => settings
            .iter()
            .filter_map(|(key, spec)| Some((key.clone(), SettingSpec::parse(key, spec).ok()?)))
            .collect(),
        _ => BTreeMap::new(),
    };
    Some((name, settings))
}

/// The plugins in each of `directories` - a daemon data directory's `plugins/`, the `plugins/`
/// beside a config file - with the `user` plugin, which takes any key.
pub fn installed(directories: &[&Path]) -> Installed {
    let mut installed = Installed::from([("user".to_string(), None)]);
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path().join("plugin.toml")) else {
                continue;
            };
            if let Some((name, settings)) = declared(&text) {
                installed.insert(name, Some(settings));
            }
        }
    }
    installed
}

/// Every file under `directory`, by its path from `root`. Hidden files and directories, an
/// editor's swap file among them, are left out.
fn read_tree(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            read_tree(root, &path, files)?;
        } else {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let parts: Vec<String> = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            files.insert(parts.join("/"), std::fs::read(&path)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_init_lua_and_each_local_plugin_beside_the_config_are_read() {
        let directory = std::env::temp_dir().join(format!("muster-code-{}", std::process::id()));
        let tidy = directory.join("plugins/tidy");
        std::fs::create_dir_all(tidy.join("lib")).unwrap();
        std::fs::write(tidy.join("plugin.toml"), "name = \"tidy\"\n").unwrap();
        std::fs::write(tidy.join("init.lua"), "-- tidy\n").unwrap();
        std::fs::write(tidy.join("lib/util.lua"), "-- util\n").unwrap();
        std::fs::write(tidy.join(".init.lua.swp"), "x").unwrap();
        std::fs::create_dir_all(directory.join("plugins/notes")).unwrap();
        std::fs::write(directory.join("init.lua"), "-- mine\n").unwrap();

        let code = PluginCode::read(&directory);
        assert_eq!(code.unread, Vec::<String>::new());
        let names: Vec<(&str, Source)> =
            code.plugins.iter().map(|plugin| (plugin.name.as_str(), plugin.source)).collect();
        assert_eq!(
            names,
            [("tidy", Source::Local), ("user", Source::User)],
            "no plugin.toml, no plugin"
        );
        let paths: Vec<&str> = code.plugins[0].files.keys().map(String::as_str).collect();
        assert_eq!(paths, ["init.lua", "lib/util.lua", "plugin.toml"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn nothing_beside_the_config_pushes_nothing() {
        let code = PluginCode::read(Path::new("/nonexistent/muster"));
        assert_eq!(code, PluginCode::default());
    }
}
