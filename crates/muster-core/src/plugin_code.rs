//! The Lua plugins an app pushes to every daemon it follows (`docs/lua-plugins.md`, section
//! 10.2): each plugin an installed package holds, each plugin directory in the `plugins/` beside
//! `config.toml`, and the `init.lua` beside it, which is the `user` plugin. A daemon reads no file
//! of the app's machine, so the app reads them and sends their bytes.

use std::collections::BTreeMap;
use std::path::Path;

use crate::plugin_manifest::Manifest;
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
    /// `user` for the `init.lua`; a local or package plugin's directory name, which its
    /// `plugin.toml` has to give too.
    pub name: String,
    /// For a package plugin, the package and its commit as every listing names them:
    /// `widgets@0123456789ab`.
    pub package: Option<String>,
    /// For a package plugin, the repository its package is fetched from, as config.toml gives it.
    pub repository: Option<String>,
    /// For a package plugin, what `[packages.<name>] replaces` lists: without its name there,
    /// it does not take the place of a built-in plugin, nor its commands those of one.
    pub replaces: Vec<String>,
    /// Each file by its path inside the plugin, with `/` between parts.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// The plugins every daemon carries in its data directory, from the repository's `plugins/`.
pub const BUILTIN_PLUGINS: [&str; 6] =
    ["compaction", "conversation", "helpers", "models", "stalls", "watch"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A directory in an installed package's `plugins/`.
    Package,
    /// A directory in the `plugins/` beside `config.toml`.
    Local,
    /// The `init.lua` beside `config.toml`.
    User,
}

impl PluginCode {
    /// The plugins beside the config file in `directory`, and those of the packages installed
    /// under `muster_home`.
    pub fn read(directory: &Path, muster_home: Option<&Path>) -> PluginCode {
        let mut code = PluginCode::default();
        for found in muster_home.map(crate::packages::plugin_sources).unwrap_or_default() {
            let label = found.package.label();
            let name = found.directory.file_name().unwrap_or_default().to_string_lossy();
            if let Some(first) = code.plugins.iter().find(|plugin| plugin.name == name) {
                code.unread.push(format!(
                    "the plugin `{name}` in the package {label} is not pushed: the package {} \
                     has one of the same name, and a daemon runs one plugin of a name from \
                     packages",
                    first.package.as_deref().unwrap_or_default()
                ));
                continue;
            }
            code.read_plugin(&found.directory, Source::Package, Some(label));
            if let Some(read) = code.plugins.last_mut().filter(|read| read.name == name) {
                read.replaces.clone_from(&found.package.replaces);
                read.repository = Some(found.package.origin());
            }
        }
        if let Ok(entries) = std::fs::read_dir(directory.join("plugins")) {
            let mut directories: Vec<_> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join("plugin.toml").is_file())
                .collect();
            directories.sort();
            for plugin in directories {
                code.read_plugin(&plugin, Source::Local, None);
            }
        }
        let init = directory.join("init.lua");
        match std::fs::read(&init) {
            Ok(bytes) => {
                let mut files = BTreeMap::from([("init.lua".to_string(), bytes)]);
                code.read_beside_init(directory, &mut files);
                code.plugins.push(Plugin {
                    source: Source::User,
                    name: "user".to_string(),
                    package: None,
                    repository: None,
                    replaces: Vec::new(),
                    files,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => code.unread.push(format!(
                "{} could not be read, so no user plugin is pushed: {error}",
                init.display()
            )),
        }
        code
    }

    /// The other `.lua` files beside `init.lua`, which it can `require` by name. Only those
    /// directly beside it: the directory can be Muster's home, whose folders hold no plugin code.
    fn read_beside_init(&mut self, directory: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
        for path in lua_beside_init(directory) {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match std::fs::read(&path) {
                Ok(bytes) => {
                    files.insert(name, bytes);
                }
                Err(error) => self.unread.push(format!(
                    "{} could not be read, so `init.lua` cannot `require` it: {error}",
                    path.display()
                )),
            }
        }
    }

    /// Reads the plugin in `directory`, whole, or says why it could not.
    fn read_plugin(&mut self, directory: &Path, source: Source, package: Option<String>) {
        let name = directory.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut files = BTreeMap::new();
        match read_tree(directory, directory, &mut files) {
            Ok(()) => {
                self.plugins.push(Plugin {
                    source,
                    name,
                    package,
                    repository: None,
                    replaces: Vec::new(),
                    files,
                });
            }
            Err(error) => self.unread.push(format!(
                "the plugin in {} could not be read, so it is not pushed: {error}",
                directory.display()
            )),
        }
    }
}

/// The plugins installed where a config file can name them, and what each takes.
pub type Installed = BTreeMap<String, Declared>;

/// What an installed plugin takes in its settings.
#[derive(Clone, Debug, PartialEq)]
pub enum Declared {
    /// Any key, as the `user` plugin made from `init.lua` does.
    AnyKey,
    /// The settings its `plugin.toml` declares.
    Settings(BTreeMap<String, SettingSpec>),
    /// Nothing: its `plugin.toml` does not read, so no daemon loads it. Holds why, in the words
    /// the daemon uses.
    Unreadable(String),
}

/// The name a `plugin.toml` gives and what the plugin takes, read as the daemon that loads it
/// reads it; None when not even its name can be read.
pub fn declared(manifest: &str) -> Option<(String, Declared)> {
    match Manifest::parse(manifest) {
        Ok(manifest) => Some((manifest.name.to_string(), Declared::Settings(manifest.settings))),
        Err(problem) => {
            let table: toml::Table = manifest.parse().ok()?;
            let name = table.get("name")?.as_str()?.to_string();
            Some((name, Declared::Unreadable(problem)))
        }
    }
}

/// The plugins in each of `directories` - a daemon data directory's `plugins/`, an installed
/// package's, the `plugins/` beside a config file - with the `user` plugin, which takes any key.
/// A plugin in a later directory replaces one of the same name in an earlier one.
pub fn installed(directories: &[&Path]) -> Installed {
    let mut installed = Installed::from([("user".to_string(), Declared::AnyKey)]);
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else { continue };
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path().join("plugin.toml")) else {
                continue;
            };
            if let Some((name, declared)) = declared(&text) {
                installed.insert(name, declared);
            }
        }
    }
    installed
}

/// The `.lua` files beside the `init.lua` in `directory`, other than it, in name order. A hidden
/// file is an editor's or a tool's, so none is.
pub fn lua_beside_init(directory: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !name.starts_with('.') && name != "init.lua" && name.ends_with(".lua")
        })
        .collect();
    found.sort();
    found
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
    /// The list the CLI names replaced built-in plugins from is the repository's `plugins/`.
    #[test]
    fn the_built_in_plugins_are_those_the_repository_ships() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut found: Vec<String> = std::fs::read_dir(&shipped)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().join("plugin.toml").is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert_eq!(found, BUILTIN_PLUGINS);
    }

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
        std::fs::write(directory.join("helpers.lua"), "return {}\n").unwrap();
        std::fs::write(directory.join(".scratch.lua"), "x").unwrap();
        std::fs::create_dir_all(directory.join("logs")).unwrap();
        std::fs::write(directory.join("logs/old.lua"), "x").unwrap();

        let code = PluginCode::read(&directory, None);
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
        let user: Vec<&str> = code.plugins[1].files.keys().map(String::as_str).collect();
        assert_eq!(
            user,
            ["helpers.lua", "init.lua"],
            "only the .lua directly beside it, not hidden"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// A package's plugins come first, labelled with the package; a second package's plugin of
    /// a name already read is left out and said, since a daemon would refuse the whole push.
    #[test]
    fn each_package_plugin_is_read_once_with_its_package() {
        let home = std::env::temp_dir().join(format!("muster-code-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for package in ["alpha", "beta"] {
            install_plugin_package(&home, package, None, "standup");
        }

        let code = PluginCode::read(&home, Some(&home));
        let [plugin] = code.plugins.as_slice() else { panic!("{:?}", code.plugins) };
        assert_eq!(plugin.source, Source::Package);
        assert_eq!(plugin.package.as_deref(), Some("alpha@0123456789ab"));
        assert_eq!(plugin.repository.as_deref(), Some("src"));
        assert_eq!(code.unread.len(), 1, "{:?}", code.unread);
        assert!(code.unread[0].contains("beta@0123456789ab"), "{:?}", code.unread);
        std::fs::remove_dir_all(home).unwrap();
    }

    fn install_plugin_package(home: &Path, package: &str, path: Option<&str>, plugin: &str) {
        use crate::packages::{PLUGINS, RECORD, Record, root};
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let version = root(home).join(".versions").join(package).join(commit);
        let directory = version.join(PLUGINS).join(plugin);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("plugin.toml"), format!("name = \"{plugin}\"\n")).unwrap();
        let record = Record {
            name: package.into(),
            source: "src".into(),
            path: path.map(str::to_string),
            commit: commit.into(),
            replaces: Vec::new(),
        };
        std::fs::write(version.join(RECORD), record.to_toml()).unwrap();
        std::os::unix::fs::symlink(&version, root(home).join(package)).unwrap();
    }

    /// Two packages of one repository, each in a directory of its own, push their plugins from
    /// two origins, so a daemon keeps a store for each.
    #[test]
    fn a_package_in_a_directory_pushes_its_plugins_from_that_directory() {
        let home = std::env::temp_dir().join(format!("muster-code-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        install_plugin_package(&home, "paint", Some("paint"), "brush");
        install_plugin_package(&home, "widgets", Some("pkgs/widgets"), "standup");

        let code = PluginCode::read(&home, Some(&home));
        let origins: Vec<_> =
            code.plugins.iter().map(|plugin| plugin.repository.as_deref()).collect();
        assert_eq!(origins, [Some("src#paint"), Some("src#pkgs/widgets")]);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn nothing_beside_the_config_pushes_nothing() {
        let code = PluginCode::read(Path::new("/nonexistent/muster"), None);
        assert_eq!(code, PluginCode::default());
    }
}
