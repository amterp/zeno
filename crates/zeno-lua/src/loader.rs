//! What a plugin is before any of its code runs: its `plugin.toml`, its files, and where it
//! came from (`docs/lua-plugins.md`, section 5).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::host::PluginId;
use crate::identity::PluginIdentity;
use crate::pane_type::type_path;

use zeno_core::plugin_code::lua_beside_init;
pub use zeno_core::plugin_manifest::{Manifest, check_directory_name};
pub use zeno_core::plugin_setting::{SettingScope, SettingSpec, SettingType};

pub const FILE_BYTES: u64 = 1024 * 1024;
pub const PLUGIN_FILES: usize = 256;
pub const ALL_FILES_BYTES: u64 = 8 * 1024 * 1024;

/// Where a plugin came from. A later layer's plugin replaces an earlier one of the same name,
/// whole, and handlers run in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Shipped in the daemon's data directory.
    Builtin,
    /// From an installed package.
    Package,
    /// From `~/.zeno/plugins/`.
    Local,
    /// The `init.lua` beside `config.toml`.
    User,
    /// Loaded for a while by a request, as `zeno lua --watch` does: kept in memory only, and
    /// never under a name another layer's plugin has.
    Ephemeral,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Builtin => "builtin",
            Layer::Package => "package",
            Layer::Local => "local",
            Layer::User => "user",
            Layer::Ephemeral => "ephemeral",
        }
    }
}

/// Why a plugin could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError(pub String);

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A plugin ready to load: its manifest and the text of every Lua file in it.
///
/// The files are held, not their paths, so that the runtime never reads a disk: a daemon loads
/// pushed code from its cache and a test loads from memory through the same value.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginSource {
    pub manifest: Manifest,
    pub manifest_toml: Option<String>,
    pub layer: Layer,
    /// Each `.lua` file, and each `.toml` that defines a pane type, by its path inside the plugin,
    /// with `/` between parts.
    pub files: BTreeMap<String, String>,
    /// For a package plugin, the names `[packages.<name>] replaces` lets it take from a
    /// built-in plugin: its own name, and the names of commands a built-in plugin registers.
    pub replaces: Vec<String>,
    /// For a package plugin, the repository its package is fetched from, with `#<directory>`
    /// for a package in a directory of it; empty when whoever pushed the plugin did not say.
    pub repository: String,
    /// The plugin's own directory, where this machine has it.
    pub directory: Option<PathBuf>,
}

/// Whether a plugin's file at `path` is one of [`PluginSource::files`].
pub fn is_loaded(path: &str) -> bool {
    is_lua(path) || type_path(path).is_some()
}

pub(crate) fn is_lua(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension == "lua")
}

impl PluginSource {
    pub fn id(&self) -> &PluginId {
        &self.manifest.name
    }

    /// A package plugin whose repository is not known is known by its name alone.
    pub fn identity(&self) -> PluginIdentity {
        let source = match self.layer {
            Layer::Package if self.repository.is_empty() => String::new(),
            Layer::Package => format!("package:{}", self.repository),
            Layer::Builtin | Layer::Local | Layer::User | Layer::Ephemeral => {
                self.layer.as_str().to_string()
            }
        };
        PluginIdentity { name: self.id().clone(), source }
    }

    /// Whether this plugin may take the place of `kept`, a plugin of its name from a lower
    /// layer. A package's plugin replaces a built-in one only when the package's `replaces`
    /// lists its name, since the built-in plugins decide how messages wake an agent and when its
    /// context is compacted.
    pub fn may_replace(&self, kept: &PluginSource) -> bool {
        !(self.layer == Layer::Package
            && kept.layer == Layer::Builtin
            && !self.replaces.iter().any(|listed| listed == self.id().as_str()))
    }

    /// A plugin from text already in hand.
    pub fn in_memory(
        manifest: &str,
        files: &[(&str, &str)],
        layer: Layer,
    ) -> Result<PluginSource, LoadError> {
        let source = PluginSource {
            manifest: Manifest::parse(manifest).map_err(LoadError)?,
            manifest_toml: Some(manifest.to_string()),
            layer,
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
                .collect(),
            replaces: Vec::new(),
            repository: String::new(),
            directory: None,
        };
        source.checked()
    }

    /// The `user` plugin, from the text of an `init.lua` and whatever it requires.
    pub fn user(files: &[(&str, &str)]) -> Result<PluginSource, LoadError> {
        let source = PluginSource {
            manifest: Manifest::user(),
            manifest_toml: None,
            layer: Layer::User,
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
                .collect(),
            replaces: Vec::new(),
            repository: String::new(),
            directory: None,
        };
        source.checked()
    }

    /// Reads a plugin from a directory holding `plugin.toml` and `init.lua`, named as the plugin
    /// is.
    pub fn from_dir(directory: &Path, layer: Layer) -> Result<PluginSource, LoadError> {
        let manifest_path = directory.join("plugin.toml");
        let manifest_toml = std::fs::read_to_string(&manifest_path).map_err(|error| {
            LoadError(format!("{} could not be read: {error}", manifest_path.display()))
        })?;
        let manifest = Manifest::parse(&manifest_toml).map_err(LoadError)?;
        check_directory_name(&directory_name(directory)?, &manifest.name).map_err(LoadError)?;
        let source = PluginSource {
            manifest,
            manifest_toml: Some(manifest_toml),
            layer,
            files: read_lua_files(directory)?,
            replaces: Vec::new(),
            repository: String::new(),
            directory: Some(directory.to_path_buf()),
        };
        source.checked()
    }

    /// Reads what a person pointed at: a plugin's directory, a directory holding an `init.lua` or
    /// a `panes/` and no `plugin.toml`, or an `init.lua` itself. The last two are the `user`
    /// plugin.
    pub fn from_path(path: &Path) -> Result<PluginSource, LoadError> {
        if path.is_dir() && path.join("plugin.toml").exists() {
            let mut source = PluginSource::from_dir(path, Layer::Local)?;
            if source.id().as_str() == "helpers"
                && source
                    .files
                    .get("init.lua")
                    .is_some_and(|init| init == include_str!("../../../plugins/helpers/init.lua"))
            {
                source.layer = Layer::Builtin;
            }
            return Ok(source);
        }
        let init = if path.is_dir() { path.join("init.lua") } else { path.to_path_buf() };
        if path.is_dir() && !init.is_file() && !path.join("panes").is_dir() {
            return Err(LoadError(format!(
                "{} holds no plugin.toml, no init.lua and no panes/, so it is no plugin",
                path.display()
            )));
        }
        let source = PluginSource {
            manifest: Manifest::user(),
            manifest_toml: None,
            layer: Layer::User,
            files: read_user_files(&init, path.is_dir())?,
            replaces: Vec::new(),
            repository: String::new(),
            directory: init.parent().map(Path::to_path_buf),
        };
        source.checked()
    }

    fn checked(mut self) -> Result<PluginSource, LoadError> {
        if self.files.keys().any(|path| path.starts_with("panes/")) {
            self.files.entry("init.lua".to_string()).or_default();
        }
        if !self.files.contains_key("init.lua") {
            return Err(LoadError(format!("the `{}` plugin has no init.lua", self.manifest.name)));
        }
        if let Some((path, _)) = self.files.iter().find(|(_, text)| text.starts_with('\u{1b}')) {
            return Err(LoadError(format!(
                "{path} is compiled Lua, and a plugin is loaded from source only"
            )));
        }
        Ok(self)
    }

    /// The file a dotted module name stands for: `lib.thresholds` is `lib/thresholds.lua`.
    pub fn module(&self, name: &str) -> Result<(String, &str), String> {
        let well_formed = !name.is_empty()
            && name.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        if !well_formed {
            return Err(format!(
                "`{name}` is not a module name: a plugin requires its own files by dotted name, \
                 as in require(\"lib.thresholds\")"
            ));
        }
        let path = format!("{}.lua", name.replace('.', "/"));
        match self.files.get(&path) {
            Some(text) => Ok((path, text)),
            None => Err(format!("module `{name}` not found: the plugin has no {path}")),
        }
    }

    /// The plugin's test files, `tests/*.lua`, in name order.
    pub fn tests(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .filter(|(path, _)| path.strip_prefix("tests/").is_some_and(|name| !name.contains('/')))
            .map(|(path, text)| (path.as_str(), text.as_str()))
    }
}

/// The `user` plugin made from the `init.lua` at `init`, as the app pushes it: that file and the
/// `.lua` files beside it, which it can `require` by name, and the `panes/` beside it, which needs
/// no `init.lua`. Then the `tests/*.lua` beside it, for `zeno plugin test`. Nothing else, since
/// `init.lua` usually sits in Zeno's home, whose other directories hold no code of the user
/// plugin's.
fn read_user_files(
    init: &Path,
    may_lack_init: bool,
) -> Result<BTreeMap<String, String>, LoadError> {
    let directory = init.parent().filter(|parent| !parent.as_os_str().is_empty());
    let directory = directory.unwrap_or(Path::new("."));
    let named = |prefix: &str, path: PathBuf| {
        (format!("{prefix}{}", path.file_name().unwrap_or_default().to_string_lossy()), path)
    };
    let beside = lua_beside_init(directory).into_iter().filter(|path| path != init);
    let tests = match lua_files_in(&directory.join("tests")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        found => found.map_err(|error| unreadable(&directory.join("tests"), &error))?,
    };
    let has_types = directory.join("panes").is_dir();
    let needs_init = !(may_lack_init && has_types) || init.is_file();
    let paths = needs_init
        .then(|| ("init.lua".to_string(), init.to_path_buf()))
        .into_iter()
        .chain(beside.map(|path| named("", path)))
        .chain(tests.into_iter().map(|path| named("tests/", path)));
    let mut files = BTreeMap::new();
    let mut total = 0;
    for (name, path) in paths {
        let text = read_text(&path, files.len(), &mut total)?;
        files.insert(name, text);
    }
    if has_types {
        let root = directory.canonicalize().map_err(|error| unreadable(directory, &error))?;
        collect(&root, &root.join("panes"), 1, &mut files, &mut total)?;
    }
    files.entry("init.lua".to_string()).or_default();
    Ok(files)
}

/// The files `zeno plugin test` was given to run, each a `.lua` file or a directory of them,
/// named as they were given.
pub fn read_test_files(paths: &[PathBuf]) -> Result<Vec<(String, String)>, LoadError> {
    let mut files = Vec::new();
    let mut total = 0;
    for given in paths {
        let found = if given.is_dir() {
            lua_files_in(given).map_err(|error| unreadable(given, &error))?
        } else {
            vec![given.clone()]
        };
        for path in found {
            let text = read_text(&path, files.len(), &mut total)?;
            files.push((path.display().to_string(), text));
        }
    }
    Ok(files)
}

/// The `.lua` files directly in `directory`, in name order, leaving out hidden ones, an editor's
/// among them.
fn lua_files_in(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.is_file())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !name.starts_with('.') && name.ends_with(".lua")
        })
        .collect();
    found.sort();
    Ok(found)
}

fn unreadable(path: &Path, error: &std::io::Error) -> LoadError {
    LoadError(format!("{} could not be read: {error}", path.display()))
}

/// The name the app pushes the plugin in `directory` under: its last part as written, so that a
/// link in `plugins/` counts under the link's own name.
fn directory_name(directory: &Path) -> Result<String, LoadError> {
    if let Some(name) = directory.file_name() {
        return Ok(name.to_string_lossy().into_owned());
    }
    let resolved = directory.canonicalize().map_err(|error| unreadable(directory, &error))?;
    Ok(resolved.file_name().unwrap_or_default().to_string_lossy().into_owned())
}

fn read_lua_files(directory: &Path) -> Result<BTreeMap<String, String>, LoadError> {
    let root = directory.canonicalize().map_err(|error| {
        LoadError(format!("{} could not be read: {error}", directory.display()))
    })?;
    let mut files = BTreeMap::new();
    let mut total = 0;
    collect(&root, &root, 0, &mut files, &mut total)?;
    Ok(files)
}

fn collect(
    root: &Path,
    directory: &Path,
    depth: usize,
    files: &mut BTreeMap<String, String>,
    total: &mut u64,
) -> Result<(), LoadError> {
    let unreadable = |path: &Path, error: std::io::Error| {
        LoadError(format!("{} could not be read: {error}", path.display()))
    };
    if depth > 8 {
        return Err(LoadError(format!("{} is nested too deep for a plugin", directory.display())));
    }
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .map_err(|error| unreadable(directory, error))?
        .collect::<Result<_, _>>()
        .map_err(|error| unreadable(directory, error))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        // Resolved before it is read, so that a link out of the plugin is refused, not followed.
        let resolved = path.canonicalize().map_err(|error| unreadable(&path, error))?;
        if !resolved.starts_with(root) {
            return Err(LoadError(format!(
                "{} is a link that leaves the plugin's directory, and a plugin holds its own files",
                path.display()
            )));
        }
        if resolved.is_dir() {
            collect(root, &path, depth + 1, files, total)?;
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if is_loaded(&relative) {
            let text = read_text(&path, files.len(), total)?;
            files.insert(relative, text);
        }
    }
    Ok(())
}

/// The text of the file at `path`, the plugin holding `held` files and `total` bytes before
/// it, or why it cannot be one of the plugin's files.
fn read_text(path: &Path, held: usize, total: &mut u64) -> Result<String, LoadError> {
    let unreadable =
        |error: std::io::Error| LoadError(format!("{} could not be read: {error}", path.display()));
    let size = std::fs::metadata(path).map_err(unreadable)?.len();
    *total += size;
    if size > FILE_BYTES || *total > ALL_FILES_BYTES || held >= PLUGIN_FILES {
        return Err(LoadError(format!(
            "{} takes the plugin past its limits: {PLUGIN_FILES} files, {} KiB a file, {} MiB in all",
            path.display(),
            FILE_BYTES / 1024,
            ALL_FILES_BYTES / 1024 / 1024
        )));
    }
    let bytes = std::fs::read(path).map_err(unreadable)?;
    String::from_utf8(bytes).map_err(|_| {
        LoadError(format!(
            "{} is not UTF-8 text, and a plugin is loaded from source only",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_name_resolves_inside_the_plugin_and_nowhere_else() {
        let source =
            PluginSource::user(&[("init.lua", ""), ("lib/thresholds.lua", "return 1")]).unwrap();
        assert_eq!(source.module("lib.thresholds").unwrap().0, "lib/thresholds.lua");
        for outside in
            ["..secrets", "/etc/passwd", "lib/thresholds", "lib..x", "", "lib.missing", "../x"]
        {
            assert!(source.module(outside).is_err(), "{outside:?} resolved");
        }
    }

    #[test]
    fn a_plugin_without_init_lua_or_with_bytecode_is_refused() {
        assert!(PluginSource::user(&[("lib/a.lua", "")]).unwrap_err().0.contains("no init.lua"));
        assert!(
            PluginSource::user(&[("init.lua", "\u{1b}Lua\u{54}")])
                .unwrap_err()
                .0
                .contains("compiled Lua")
        );
    }

    #[test]
    fn a_directory_is_read_with_its_nested_files_and_a_link_out_is_refused() {
        let scratch = std::env::temp_dir().join(format!("zeno-lua-loader-{}", std::process::id()));
        let plugin = scratch.join("toy");
        std::fs::create_dir_all(plugin.join("lib")).unwrap();
        std::fs::create_dir_all(plugin.join("tests")).unwrap();
        std::fs::write(plugin.join("plugin.toml"), "name = \"toy\"\napi = \"0.3\"").unwrap();
        std::fs::write(plugin.join("init.lua"), "-- init").unwrap();
        std::fs::write(plugin.join("lib/util.lua"), "return {}").unwrap();
        std::fs::write(plugin.join("tests/basic.lua"), "-- test").unwrap();
        std::fs::write(plugin.join("README.md"), "not Lua").unwrap();

        let source = PluginSource::from_path(&plugin).unwrap();
        assert_eq!(source.layer, Layer::Local);
        assert_eq!(
            source.files.keys().collect::<Vec<_>>(),
            ["init.lua", "lib/util.lua", "tests/basic.lua"]
        );
        assert_eq!(source.tests().map(|(path, _)| path).collect::<Vec<_>>(), ["tests/basic.lua"]);

        std::fs::write(scratch.join("outside.lua"), "return 'secret'").unwrap();
        std::os::unix::fs::symlink(scratch.join("outside.lua"), plugin.join("lib/escape.lua"))
            .unwrap();
        let refused = PluginSource::from_path(&plugin).unwrap_err().0;
        assert!(refused.contains("leaves the plugin's directory"), "{refused}");

        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The user plugin is read as the app pushes it, from a directory or from its `init.lua`,
    /// with its tests beside it, and none of what else Zeno's home holds.
    #[test]
    fn a_lone_init_lua_is_read_with_the_lua_beside_it_and_its_tests() {
        let home =
            std::env::temp_dir().join(format!("zeno-lua-loader-home-{}", std::process::id()));
        for (path, text) in [
            ("init.lua", "require('helpers')"),
            ("helpers.lua", "return {}"),
            (".init.lua.swp", "x"),
            ("tests/a.lua", "-- test"),
            ("tests/deeper/b.lua", "-- not a test"),
            ("plugins/x/init.lua", "-- another plugin's"),
            ("notes/y.lua", "-- notes"),
            ("panes/shell.lua", "return { content = 'shell' }"),
            ("panes/lib/names.lua", "return {}"),
            ("panes/lib/names.toml", ""),
            ("panes/fruit.toml", "content = 'rows'"),
            ("notes.toml", ""),
        ] {
            std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            std::fs::write(home.join(path), text).unwrap();
        }
        for path in [home.clone(), home.join("init.lua")] {
            let source = PluginSource::from_path(&path).unwrap();
            assert_eq!(source.layer, Layer::User);
            assert_eq!(
                source.files.keys().collect::<Vec<_>>(),
                [
                    "helpers.lua",
                    "init.lua",
                    "panes/fruit.toml",
                    "panes/lib/names.lua",
                    "panes/shell.lua",
                    "tests/a.lua"
                ],
                "{}",
                path.display()
            );
        }
        std::fs::remove_file(home.join("init.lua")).unwrap();
        let source = PluginSource::from_path(&home).unwrap();
        assert_eq!(source.files["init.lua"], "", "types need no init.lua");
        assert!(source.files.contains_key("panes/shell.lua"));
        let refused = PluginSource::from_path(&home.join("typo.lua")).unwrap_err().0;
        assert!(refused.contains("typo.lua"), "{refused}");
        let refused = PluginSource::from_path(&home.join("notes")).unwrap_err().0;
        assert!(refused.contains("so it is no plugin"), "{refused}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// What `zeno plugin check` and `test` read, and what the app sends to each daemon.
    fn read_and_sent(home: &Path, plugin: &Path) -> [Vec<String>; 2] {
        use zeno_core::plugin_code::PluginCode;
        let read = PluginSource::from_path(plugin).unwrap();
        let mut sent = PluginCode::read(home, None);
        assert_eq!(sent.unread, Vec::<String>::new());
        sent.plugins.retain(|sent| sent.name == read.id().as_str());
        let [sent] = sent.plugins.as_slice() else { panic!("{:?}", sent.plugins) };
        [
            read.files.into_keys().collect(),
            sent.files.keys().filter(|path| is_loaded(path)).cloned().collect(),
        ]
    }

    #[test]
    fn what_plugin_check_reads_is_what_a_daemon_is_sent() {
        let home =
            std::env::temp_dir().join(format!("zeno-lua-loader-sent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for path in [
            "helpers.lua",
            "tests/a.lua",
            "tests/deeper/b.lua",
            "notes/y.lua",
            "panes/shell.lua",
            "panes/lib/names.lua",
            "panes/lib/deeper/words.lua",
            "panes/lib/names.toml",
            "panes/fruit.toml",
            "plugins/shop/plugin.toml",
            "plugins/shop/init.lua",
            "plugins/shop/lib/prices.lua",
            "plugins/shop/panes/lib/names.lua",
        ] {
            std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            std::fs::write(home.join(path), "").unwrap();
        }
        let shop = home.join("plugins/shop");
        std::fs::write(shop.join("plugin.toml"), "name = \"shop\"\napi = \"0.14\"").unwrap();
        for (target, link) in [
            ("../notes/y.lua", home.join("panes/linked.lua")),
            ("../notes", home.join("panes/notes")),
            ("lib", shop.join("more")),
        ] {
            std::os::unix::fs::symlink(target, link).unwrap();
        }

        let [read, sent] = read_and_sent(&home, &home);
        assert_eq!(read, sent, "with no init.lua");
        for path in ["helpers.lua", "panes/lib/names.lua", "panes/linked.lua", "panes/notes/y.lua"]
        {
            assert!(sent.iter().any(|sent| sent == path), "{path} in {sent:?}");
        }
        std::fs::write(home.join("init.lua"), "").unwrap();
        let [read, sent] = read_and_sent(&home, &home);
        assert_eq!(read, sent, "with an init.lua");
        let [read, sent] = read_and_sent(&home, &shop);
        assert_eq!(read, sent, "a plugin in a directory");
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// A daemon refuses a plugin for the size of any of its files, not of its Lua alone.
    #[test]
    fn a_plugin_too_big_for_a_daemon_is_refused() {
        let plugin =
            std::env::temp_dir().join(format!("zeno-lua-loader-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&plugin);
        let plugin = plugin.join("big");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.toml"), "name = \"big\"\napi = \"0.14\"").unwrap();
        std::fs::write(plugin.join("init.lua"), "").unwrap();
        let bytes = usize::try_from(FILE_BYTES).unwrap() + 1;
        std::fs::write(plugin.join("photo.png"), vec![0; bytes]).unwrap();
        let read = PluginSource::from_path(&plugin);
        std::fs::remove_dir_all(plugin.parent().unwrap()).unwrap();
        let refused = read.unwrap_err().0;
        assert!(refused.contains("photo.png") && refused.contains("limits"), "{refused}");
    }

    /// A directory of tests named to run that cannot be read is an error, not a run of the rest.
    #[test]
    fn a_test_directory_that_cannot_be_read_is_an_error() {
        use std::os::unix::fs::PermissionsExt as _;
        let root =
            std::env::temp_dir().join(format!("zeno-lua-loader-tests-{}", std::process::id()));
        let (good, locked) = (root.join("good.lua"), root.join("locked"));
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(&good, "-- test").unwrap();
        std::fs::write(locked.join("hidden.lua"), "-- test").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it all the same, and then there is nothing to refuse.
        let readable = std::fs::read_dir(&locked).is_ok();
        let read = read_test_files(&[good, locked.clone()]);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        if !readable {
            let refused = read.unwrap_err().0;
            assert!(refused.contains("locked could not be read"), "{refused}");
        }
    }
}
