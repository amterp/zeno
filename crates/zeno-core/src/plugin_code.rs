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

    /// The `user` plugin in `directory`, whose `panes/` need no `init.lua`.
    fn read_user(&mut self, directory: &Path) {
        let listed = user_files(directory, &directory.join("init.lua"));
        for (path, error) in &listed.unlisted {
            self.unread.push(format!(
                "{} could not be read whole, so some or all of your own code there is not pushed: \
                 {error}",
                path.display()
            ));
        }
        let mut files = BTreeMap::new();
        for (name, path) in listed.files {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    files.insert(name, bytes);
                }
                Err(error) if name == "init.lua" => {
                    self.unread.push(format!(
                        "{} could not be read, so no user plugin is pushed: {error}",
                        path.display()
                    ));
                    return;
                }
                Err(error) => self.unread.push(format!(
                    "{} could not be read, so it is not pushed, and code of yours that needs it \
                     fails: {error}",
                    path.display()
                )),
            }
        }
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

    /// Reads the plugin in `directory`, whole, or says why it could not.
    fn read_plugin(&mut self, directory: &Path, source: Source, package: Option<String>) {
        let name = directory.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let listed = plugin_files(directory);
        let read = match listed.unlisted.into_iter().next() {
            Some((_, error)) => Err(error),
            None => listed
                .files
                .into_iter()
                .map(|(name, path)| Ok((name, std::fs::read(path)?)))
                .collect::<std::io::Result<BTreeMap<_, _>>>(),
        };
        match read {
            Ok(files) => {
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

/// The files of a plugin that a daemon is sent, which are also the ones that `zeno plugin check`
/// and `zeno plugin test` read.
#[derive(Debug, Default)]
pub struct Listed {
    /// Each file's path inside the plugin, with `/` between parts, and where it is.
    pub files: Vec<(String, PathBuf)>,
    /// What could not be looked at, so that files may be missing.
    pub unlisted: Vec<(PathBuf, std::io::Error)>,
}

/// The files of the `user` plugin in `directory`: the `init.lua`, which is the file at `init`, the
/// `panes/` with the modules in its folders, and, when there is either, the `.lua` files beside
/// them and the `tests/`. Not the programs that its pane types run. Nothing else, since `directory`
/// can be Zeno's home, whose other folders hold no plugin code.
pub fn user_files(directory: &Path, init: &Path) -> Listed {
    let mut listed = Listed::default();
    if init.try_exists().unwrap_or(true) {
        listed.files.push(("init.lua".to_string(), init.to_path_buf()));
    }
    let ends_in = |name: &str, ending| Path::new(name).extension().is_some_and(|is| is == ending);
    let is_lua = |name: &str| ends_in(name, "lua");
    let is_in_panes = |name: &str| is_lua(name) || !name.contains('/') && ends_in(name, "toml");
    listed.add(&directory.join("panes"), "panes/", true, &is_in_panes);
    if !listed.files.is_empty() {
        let init = init.file_name().unwrap_or_default().to_string_lossy();
        let is_beside = |name: &str| is_lua(name) && name != "init.lua" && *name != *init;
        listed.add(directory, "", false, &is_beside);
        listed.add(&directory.join("tests"), "tests/", false, &is_lua);
    }
    listed.leave_out_programs(directory);
    listed
}

/// The files of the plugin in `directory`: all of them but the programs that its pane types run,
/// which run on this machine only.
pub fn plugin_files(directory: &Path) -> Listed {
    let mut listed = Listed::default();
    listed.add(directory, "", true, &|_| true);
    listed.leave_out_programs(directory);
    listed
}

impl Listed {
    /// Takes out the programs that the pane types of the plugin in `directory` run.
    fn leave_out_programs(&mut self, directory: &Path) {
        let programs = programs_of(directory);
        if !programs.is_empty() {
            self.files.retain(|(_, path)| {
                !std::fs::canonicalize(path).is_ok_and(|path| programs.contains(&path))
            });
        }
    }

    /// Adds the files in `directory`, and those in its folders if `with_folders`, whose path from
    /// it `is_wanted`. A directory that is not there has none.
    fn add(
        &mut self,
        directory: &Path,
        prefix: &str,
        with_folders: bool,
        is_wanted: &dyn Fn(&str) -> bool,
    ) {
        let root = match directory.canonicalize() {
            Ok(root) => root,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => return self.unlisted.push((directory.to_path_buf(), error)),
        };
        let mut found = Vec::new();
        let folders = if with_folders { Some(vec![root]) } else { None };
        self.walk(directory, "", folders.as_deref(), is_wanted, &mut found);
        found.sort();
        self.files.extend(found.into_iter().map(|(name, path)| (format!("{prefix}{name}"), path)));
    }

    /// Goes through `directory`, following links. A hidden file is an editor's or a tool's, so none
    /// is listed. `above` holds the real path of each directory gone through to get here, or is None
    /// when folders are to be left alone.
    fn walk(
        &mut self,
        directory: &Path,
        within: &str,
        above: Option<&[PathBuf]>,
        is_wanted: &dyn Fn(&str) -> bool,
        found: &mut Vec<(String, PathBuf)>,
    ) {
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) => return self.unlisted.push((directory.to_path_buf(), error)),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.unlisted.push((directory.to_path_buf(), error));
                    continue;
                }
            };
            let (path, own_name) = (entry.path(), entry.file_name());
            let own_name = own_name.to_string_lossy();
            if own_name.starts_with('.') {
                continue;
            }
            let name = format!("{within}{own_name}");
            let kind = match std::fs::metadata(&path) {
                Ok(kind) => kind,
                Err(error) => {
                    if above.is_some() || is_wanted(&name) {
                        self.unlisted.push((path, error));
                    }
                    continue;
                }
            };
            if kind.is_file() && is_wanted(&name) {
                found.push((name, path));
            } else if kind.is_dir()
                && let Some(above) = above
            {
                match path.canonicalize() {
                    Ok(real) if above.contains(&real) => {
                        let error = std::io::Error::other("it is a link to a folder that holds it");
                        self.unlisted.push((path, error));
                    }
                    Ok(real) => {
                        let above = [above, &[real]].concat();
                        self.walk(&path, &format!("{name}/"), Some(&above), is_wanted, found);
                    }
                    Err(error) => self.unlisted.push((path, error)),
                }
            }
        }
    }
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

    #[test]
    fn the_program_of_your_own_pane_type_stays_on_this_machine() {
        let directory =
            std::env::temp_dir().join(format!("zeno-code-own-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("panes/bin")).unwrap();
        for (path, text) in [
            ("panes/fruit.toml", "command = ['./panes/bin/fruit.lua']"),
            ("panes/bin/fruit.lua", "#!/usr/bin/env lua"),
            ("panes/bin/names.lua", "return {}"),
        ] {
            std::fs::write(directory.join(path), text).unwrap();
        }
        let code = PluginCode::read(&directory, None);
        std::fs::remove_dir_all(&directory).unwrap();
        let files: Vec<&str> = code.plugins[0].files.keys().map(String::as_str).collect();
        assert_eq!(files, ["init.lua", "panes/bin/names.lua", "panes/fruit.toml"]);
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
