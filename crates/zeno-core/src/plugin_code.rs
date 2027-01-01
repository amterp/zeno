//! The Lua plugins an app pushes to every daemon it follows (`docs/lua-plugins.md`, section
//! 10.2): each plugin an installed package holds, each plugin directory in the `plugins/` beside
//! `config.toml`, and the `init.lua` and `panes/` beside it, which are the `user` plugin. A daemon
//! reads no file of the app's machine, so the app reads them and sends their bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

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
    /// Where it was read, on this machine.
    pub directory: PathBuf,
    /// Each file by its path inside the plugin, with `/` between parts. Not the programs that its
    /// pane types run from there, which run on this machine only.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// The plugins every daemon carries in its data directory, from the repository's `plugins/`.
pub const BUILTIN_PLUGINS: [&str; 8] =
    ["compaction", "conversation", "files", "helpers", "models", "stalls", "tour", "watch"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A directory in an installed package's `plugins/`.
    Package,
    /// A directory in the `plugins/` beside `config.toml`.
    Local,
    /// The `init.lua` and the `panes/` beside `config.toml`.
    User,
}

impl PluginCode {
    /// The plugins beside the config file in `directory`, and those of the packages installed
    /// under `zeno_home`.
    pub fn read(directory: &Path, zeno_home: Option<&Path>) -> PluginCode {
        let mut code = PluginCode::default();
        for found in zeno_home.map(crate::packages::plugin_sources).unwrap_or_default() {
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
        code.read_user(directory);
        code
    }

    /// The `user` plugin: the `init.lua` in `directory` with the `.lua` files beside it, and the
    /// `panes/` there, which needs no `init.lua`.
    fn read_user(&mut self, directory: &Path) {
        let init = directory.join("init.lua");
        let mut files = BTreeMap::new();
        match std::fs::read(&init) {
            Ok(bytes) => {
                files.insert("init.lua".to_string(), bytes);
                let beside = lua_beside_init(directory);
                self.read_files("", &beside, "`init.lua` cannot `require` it", &mut files);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                self.unread.push(format!(
                    "{} could not be read, so no user plugin is pushed: {error}",
                    init.display()
                ));
                return;
            }
        }
        let panes = directory.join("panes");
        let (types, unlisted) = files_in(&panes, &[".lua", ".toml"]);
        if let Some(error) = unlisted.filter(|error| error.kind() != ErrorKind::NotFound) {
            self.unread.push(format!(
                "{} could not be read whole, so some or all of your own pane types are not \
                 pushed: {error}",
                panes.display()
            ));
        }
        self.read_files("panes/", &types, "its pane type is not pushed", &mut files);
        if files.is_empty() {
            return;
        }
        // A daemon refuses a plugin with no `init.lua`.
        files.entry("init.lua".to_string()).or_default();
        self.plugins.push(Plugin {
            source: Source::User,
            name: "user".to_string(),
            package: None,
            repository: None,
            replaces: Vec::new(),
            directory: directory.to_path_buf(),
            files,
        });
    }

    /// Reads each of `paths` as the file of its name `within` the plugin. One that cannot be read
    /// is left out, and `impact` says what that costs.
    fn read_files(
        &mut self,
        within: &str,
        paths: &[PathBuf],
        impact: &str,
        files: &mut BTreeMap<String, Vec<u8>>,
    ) {
        for path in paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match std::fs::read(path) {
                Ok(bytes) => {
                    files.insert(format!("{within}{name}"), bytes);
                }
                Err(error) => self
                    .unread
                    .push(format!("{} could not be read, so {impact}: {error}", path.display())),
            }
        }
    }

    /// Reads the plugin in `directory`, whole, or says why it could not.
    fn read_plugin(&mut self, directory: &Path, source: Source, package: Option<String>) {
        let name = directory.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut files = BTreeMap::new();
        match read_tree(directory, directory, &programs_of(directory), &mut files) {
            Ok(()) => {
                self.plugins.push(Plugin {
                    source,
                    name,
                    package,
                    repository: None,
                    replaces: Vec::new(),
                    directory: directory.to_path_buf(),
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

/// The `.lua` files beside the `init.lua` in `directory`, other than it, which it can `require` by
/// name.
pub fn lua_beside_init(directory: &Path) -> Vec<PathBuf> {
    files_in(directory, &[".lua"])
        .0
        .into_iter()
        .filter(|path| !path.ends_with("init.lua"))
        .collect()
}

/// The files directly in `directory` with one of these endings, in name order. Not those in its folders: it can be
/// Zeno's home, whose folders hold no plugin code. A hidden file is an editor's or a tool's, so
/// none is. The error is the first that kept some of them out.
fn files_in(directory: &Path, endings: &[&str]) -> (Vec<PathBuf>, Option<std::io::Error>) {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => return (Vec::new(), Some(error)),
    };
    let (mut found, mut unlisted) = (Vec::new(), None);
    for entry in entries {
        match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
            Ok((path, kind)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let is_wanted = endings.iter().any(|ending| name.ends_with(ending));
                if kind.is_file() && !name.starts_with('.') && is_wanted {
                    found.push(path);
                }
            }
            Err(error) => unlisted = unlisted.or(Some(error)),
        }
    }
    found.sort();
    (found, unlisted)
}

/// The programs inside the plugin in `directory` that its pane types run, each by its one real path,
/// however the type spells it.
fn programs_of(directory: &Path) -> BTreeSet<PathBuf> {
    let Ok(types) = std::fs::read_dir(directory.join("panes")) else { return BTreeSet::new() };
    let program = |path: PathBuf| {
        let read: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
        let beside = read.get("command")?.as_array()?.first()?.as_str()?.strip_prefix("./")?;
        std::fs::canonicalize(directory.join(beside)).ok()
    };
    types
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ending| ending == "toml"))
        .filter_map(program)
        .collect()
}

/// Every file under `directory` but the `programs`, by its path from `root`. Hidden files and
/// directories, an editor's swap file among them, are left out too.
fn read_tree(
    root: &Path,
    directory: &Path,
    programs: &BTreeSet<PathBuf>,
    files: &mut BTreeMap<String, Vec<u8>>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            read_tree(root, &path, programs, files)?;
        } else {
            let is_program = !programs.is_empty()
                && std::fs::canonicalize(&path).is_ok_and(|path| programs.contains(&path));
            if is_program {
                continue;
            }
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
        let directory = std::env::temp_dir().join(format!("zeno-code-{}", std::process::id()));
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

    /// A program runs where the plugin's directory is, and other machines have no use for its bytes.
    #[test]
    fn the_program_of_a_pane_type_stays_on_this_machine() {
        let directory =
            std::env::temp_dir().join(format!("zeno-code-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let shop = directory.join("plugins/shop");
        std::fs::create_dir_all(shop.join("panes")).unwrap();
        std::fs::create_dir_all(shop.join("bin")).unwrap();
        for (path, text) in [
            ("plugin.toml", "name = 'shop'"),
            ("panes/fruit.toml", "command = ['./bin/fruit', './bin/basket.txt']"),
            ("panes/nuts.toml", "command = ['./nuts']"),
            ("panes/on_path.toml", "command = ['helper']"),
            ("panes/broken.toml", "command = "),
            ("panes/.old.toml", "command = ['./helper']"),
            ("bin/fruit", "x"),
            ("bin/basket.txt", "x"),
            ("nuts", "x"),
            ("helper", "x"),
            ("seeds", "x"),
        ] {
            std::fs::write(shop.join(path), text).unwrap();
        }
        std::fs::write(directory.join("shared.toml"), "command = ['./seeds']").unwrap();
        std::os::unix::fs::symlink("../../../shared.toml", shop.join("panes/seeds.toml")).unwrap();
        let code = PluginCode::read(&directory, None);
        std::fs::remove_dir_all(&directory).unwrap();
        let files: Vec<&str> = code.plugins[0].files.keys().map(String::as_str).collect();
        let types = ["broken", "fruit", "nuts", "on_path", "seeds"]
            .map(|name| format!("panes/{name}.toml"));
        let sent = ["bin/basket.txt", "helper"].into_iter();
        let sent: Vec<&str> =
            sent.chain(types.iter().map(String::as_str)).chain(["plugin.toml"]).collect();
        assert_eq!(files, sent);
    }

    /// A package's plugins come first, labelled with the package; a second package's plugin of
    /// a name already read is left out and said, since a daemon would refuse the whole push.
    #[test]
    fn each_package_plugin_is_read_once_with_its_package() {
        let home = std::env::temp_dir().join(format!("zeno-code-pkg-{}", std::process::id()));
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
        let home = std::env::temp_dir().join(format!("zeno-code-path-{}", std::process::id()));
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
    fn the_panes_beside_the_config_are_the_users_with_and_without_an_init_lua() {
        let directory =
            std::env::temp_dir().join(format!("zeno-code-panes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("panes")).unwrap();
        let read = || {
            let code = PluginCode::read(&directory, None);
            assert_eq!(code.unread, Vec::<String>::new());
            code.plugins
        };
        assert!(read().is_empty(), "an empty panes/ holds no type");

        std::fs::write(directory.join("panes/notes.lua"), "return {}\n").unwrap();
        std::fs::write(directory.join("panes/.notes.lua.swp"), "x").unwrap();
        std::fs::write(directory.join("panes/.old.lua"), "x").unwrap();
        std::fs::write(directory.join("panes/fruit.toml"), "content = 'rows'\n").unwrap();
        std::fs::write(directory.join("panes/fruit.py"), "x").unwrap();
        std::fs::write(directory.join("panes/recording.mov"), "x").unwrap();
        std::fs::create_dir_all(directory.join("panes/drafts")).unwrap();
        std::fs::write(directory.join("panes/drafts/later.lua"), "x").unwrap();
        std::fs::write(directory.join("panes/drafts/later.toml"), "x").unwrap();
        std::fs::write(directory.join("helpers.lua"), "return {}\n").unwrap();
        let sent = |plugins: Vec<Plugin>| {
            let [user] = plugins.as_slice() else { panic!("{plugins:?}") };
            assert_eq!((user.name.as_str(), user.source), ("user", Source::User));
            user.files.clone()
        };
        let alone = sent(read());
        assert_eq!(
            alone.keys().collect::<Vec<_>>(),
            [
                "helpers.lua",
                "init.lua",
                "panes/drafts/later.lua",
                "panes/fruit.toml",
                "panes/notes.lua"
            ]
        );
        assert!(alone["init.lua"].is_empty());

        std::fs::write(directory.join("init.lua"), "-- mine\n").unwrap();
        let beside = sent(read());
        assert!(beside.keys().eq(alone.keys()), "{beside:?}");
        assert_eq!(beside["init.lua"], b"-- mine\n");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_pane_type_that_cannot_be_read_costs_no_other() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("zeno-code-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("panes")).unwrap();
        for name in ["locked", "notes"] {
            std::fs::write(directory.join(format!("panes/{name}.lua")), "return {}\n").unwrap();
        }
        let locked = directory.join("panes/locked.lua");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let code = PluginCode::read(&directory, None);
        let [user] = code.plugins.as_slice() else { panic!("{:?}", code.plugins) };
        assert_eq!(user.files.keys().collect::<Vec<_>>(), ["init.lua", "panes/notes.lua"]);
        let [unread] = code.unread.as_slice() else { panic!("{:?}", code.unread) };
        assert!(unread.contains("locked.lua"), "{unread}");

        let panes = directory.join("panes");
        std::fs::set_permissions(&panes, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(directory.join("init.lua"), "-- mine\n").unwrap();
        let code = PluginCode::read(&directory, None);
        std::fs::set_permissions(&panes, std::fs::Permissions::from_mode(0o755)).unwrap();
        let [user] = code.plugins.as_slice() else { panic!("{:?}", code.plugins) };
        assert_eq!(user.files.keys().collect::<Vec<_>>(), ["init.lua"]);
        let [unread] = code.unread.as_slice() else { panic!("{:?}", code.unread) };
        assert!(unread.contains("panes could not be read"), "{unread}");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn nothing_beside_the_config_pushes_nothing() {
        let code = PluginCode::read(Path::new("/nonexistent/zeno"), None);
        assert_eq!(code, PluginCode::default());
    }
}
