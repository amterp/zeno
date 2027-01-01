//! The plugins an app pushes (`SetPlugins`): checked whole, written as a generation under
//! `<socket>.plugins/code/`, and read back by a daemon that starts with no app attached
//! (`docs/lua-plugins.md`, section 10.2).
//!
//! A generation is named for the SHA-256 of its `manifest.json` and never changes once
//! installed. It is written under `.staging-*` and renamed into place, so a directory under a
//! generation's name is always complete; `current`, written as `persist::write` writes, says
//! which one runs.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_lua::host::PluginId;
use zeno_lua::loader::{
    ALL_FILES_BYTES, FILE_BYTES, Layer, PLUGIN_FILES, PluginSource, check_directory_name, is_loaded,
};

use super::settings::Pushed as PushedSettings;
use crate::clock;
use crate::persist;

/// How many plugins one push may hold.
const PLUGINS: usize = 64;

/// A push that passed every check.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Push {
    pub(crate) plugins: Vec<Plugin>,
    pub(crate) settings: PushedSettings,
    pub(crate) pushed_by: String,
    pub(crate) link_rules_generation: String,
}

impl Push {
    /// The package and commit the package plugin `name` came from, as the app labelled it;
    /// none for a plugin this push holds no package plugin of.
    pub(crate) fn package_of(&self, name: &str) -> Option<&str> {
        self.plugins
            .iter()
            .find(|plugin| plugin.layer == Layer::Package && plugin.name == name)
            .map(|plugin| plugin.package.as_str())
            .filter(|package| !package.is_empty())
    }
}

/// One pushed plugin and its files' bytes, by path.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plugin {
    layer: Layer,
    name: String,
    package: String,
    repository: String,
    replaces: Vec<String>,
    /// Where it is on this machine, when the app that pushed it is here too.
    directory: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl Push {
    /// The plugins of this push that `next` leaves out or holds other code for.
    pub(crate) fn replaced_by(&self, next: &Push) -> Vec<PluginId> {
        let next = next.sources();
        let replaced = self.sources().into_iter().filter(|source| !next.contains(source));
        replaced.map(|source| source.id().clone()).collect()
    }

    /// What the runtime loads.
    pub(crate) fn sources(&self) -> Vec<PluginSource> {
        // Every plugin was built once in `check`, so none fails here.
        self.plugins.iter().filter_map(|plugin| plugin.source().ok()).collect()
    }
}

/// A pushed plugin the daemon would not take, and why. It is not written down with the
/// generation, and it shadows nothing, so a built-in plugin of its name runs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rejected {
    /// Its layer, when the push named one a push may hold.
    pub(crate) layer: Option<Layer>,
    pub(crate) name: String,
    pub(crate) problem: String,
}

/// Checks `set` as section 10.2 lists. A problem with the push as a whole (how many plugins it
/// holds, its settings, its size) refuses it; a problem with one plugin rejects that plugin only.
pub(crate) fn check(
    set: proto::session_request::SetPlugins,
) -> Result<(Push, Vec<Rejected>), String> {
    if set.plugins.len() > PLUGINS {
        return Err(format!(
            "the push holds {} plugins, and a daemon takes at most {PLUGINS}",
            set.plugins.len()
        ));
    }
    let total_bytes: u64 = set
        .plugins
        .iter()
        .flat_map(|plugin| &plugin.files)
        .map(|file| file.content.len() as u64)
        .sum();
    if total_bytes > ALL_FILES_BYTES {
        return Err(format!(
            "the push is over {ALL_FILES_BYTES} bytes, which is all a daemon takes"
        ));
    }
    let mut settings = PushedSettings::parse(&set.settings_json)?;
    let mut seen = HashSet::new();
    let mut plugins = Vec::with_capacity(set.plugins.len());
    let mut rejected = Vec::new();
    for pushed in set.plugins {
        let name = pushed.name.clone();
        let layer = layer_of(&pushed);
        match check_plugin(pushed, &mut seen) {
            Ok(plugin) => plugins.push(plugin),
            Err(problem) => rejected.push(Rejected { layer: layer.ok(), name, problem }),
        }
    }
    // A rejected plugin's settings are its own, and one of a lower layer that runs in its place
    // fails to load on a key it does not declare.
    for one in &rejected {
        let takes_over = |taken: &Plugin| taken.name == one.name && Some(taken.layer) >= one.layer;
        if !plugins.iter().any(takes_over) {
            settings.keep_only_enabled(&one.name);
        }
    }
    Ok((
        Push {
            plugins,
            settings,
            pushed_by: set.pushed_by,
            link_rules_generation: set.link_rules_generation,
        },
        rejected,
    ))
}

fn layer_of(pushed: &proto::session_request::PushedPlugin) -> Result<Layer, String> {
    match pushed.source() {
        proto::PluginSourceKind::Package => Ok(Layer::Package),
        proto::PluginSourceKind::Local => Ok(Layer::Local),
        proto::PluginSourceKind::User => Ok(Layer::User),
        other => Err(format!(
            "the plugin `{}` is pushed as {}; a push holds package, local and user plugins, and \
             a built-in one ships with the daemon",
            pushed.name,
            other.as_str_name()
        )),
    }
}

/// One pushed plugin, checked whole; `seen` holds the layer and name of each one taken before.
fn check_plugin(
    pushed: proto::session_request::PushedPlugin,
    seen: &mut HashSet<(Layer, String)>,
) -> Result<Plugin, String> {
    let layer = layer_of(&pushed)?;
    let name = PluginId::new(&pushed.name)?;
    if (layer == Layer::User) != (name.as_str() == PluginId::USER) {
        return Err(format!(
            "the plugin `{name}` is pushed as {}; the user plugin, and only it, is named `user`",
            layer.as_str()
        ));
    }
    if seen.contains(&(layer, name.to_string())) {
        return Err(format!("the push holds the {} plugin `{name}` twice", layer.as_str()));
    }
    if pushed.files.len() > PLUGIN_FILES {
        return Err(format!(
            "the plugin `{name}` has {} files, and a plugin may have at most {PLUGIN_FILES}",
            pushed.files.len()
        ));
    }
    let mut paths = HashSet::new();
    let mut files = BTreeMap::new();
    for file in pushed.files {
        let path = &file.path;
        check_path(path).map_err(|why| format!("the plugin `{name}`'s file {path:?} {why}"))?;
        if !paths.insert(path.to_lowercase()) {
            return Err(format!(
                "the plugin `{name}` has two files at {path:?}, once case is ignored, and a \
                 Mac's disk cannot hold both"
            ));
        }
        let bytes = file.content.len() as u64;
        if bytes > FILE_BYTES {
            return Err(format!(
                "the plugin `{name}`'s file {path:?} is {bytes} bytes, and a file may be at most \
                 {FILE_BYTES}"
            ));
        }
        if Sha256::digest(&file.content).as_slice() != file.sha256.as_slice() {
            return Err(format!(
                "the plugin `{name}`'s file {path:?} does not match its SHA-256, so it changed \
                 on the way"
            ));
        }
        files.insert(file.path, file.content);
    }
    let plugin = Plugin {
        layer,
        name: name.to_string(),
        package: pushed.package,
        repository: pushed.repository,
        replaces: pushed.replaces,
        directory: pushed.directory,
        files,
    };
    plugin.source()?;
    seen.insert((layer, name.to_string()));
    Ok(plugin)
}

/// Why `path` cannot name a file inside a plugin, if it cannot.
fn check_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("has no name");
    }
    if path.starts_with('/') {
        return Err("is absolute, and a plugin's files are named from its own directory");
    }
    if path.contains('\\') {
        return Err("holds a `\\`; a path's parts are joined with `/`");
    }
    for part in path.split('/') {
        match part {
            "" => return Err("has an empty part"),
            "." | ".." => return Err("has a `.` or `..` part"),
            _ => {}
        }
    }
    Ok(())
}

impl Plugin {
    /// The plugin as the runtime loads it: its manifest, or the user plugin's, and the files it reads.
    fn source(&self) -> Result<PluginSource, String> {
        let name = &self.name;
        let mut files = Vec::new();
        for (path, bytes) in &self.files {
            if is_loaded(path) {
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| format!("the plugin `{name}`'s {path} is not UTF-8"))?;
                files.push((path.as_str(), text));
            }
        }
        let built = if self.layer == Layer::User {
            PluginSource::user(&files)
        } else {
            let manifest = self.files.get("plugin.toml").ok_or_else(|| {
                format!("the plugin `{name}` has no plugin.toml; only the user plugin may lack one")
            })?;
            let manifest = std::str::from_utf8(manifest)
                .map_err(|_| format!("the plugin `{name}`'s plugin.toml is not UTF-8"))?;
            PluginSource::in_memory(manifest, &files, self.layer)
        };
        let mut source = built.map_err(|error| format!("the plugin `{name}`: {error}"))?;
        source.replaces.clone_from(&self.replaces);
        source.repository.clone_from(&self.repository);
        source.directory =
            Some(&self.directory).filter(|directory| !directory.is_empty()).map(PathBuf::from);
        check_directory_name(name, source.id())?;
        Ok(source)
    }

    fn directory(&self) -> PathBuf {
        Path::new(self.layer.as_str()).join(&self.name)
    }
}

/// What `manifest.json` holds: every file's SHA-256, the settings, and which app pushed.
#[derive(Serialize, Deserialize)]
struct Manifest {
    pushed_by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    link_rules_generation: String,
    settings: serde_json::Value,
    plugins: Vec<ManifestPlugin>,
}

#[derive(Serialize, Deserialize)]
struct ManifestPlugin {
    source: String,
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    package: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    repository: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replaces: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    directory: String,
    /// Each file's SHA-256 in hex, by path.
    files: BTreeMap<String, String>,
}

impl Manifest {
    fn of(push: &Push) -> Manifest {
        Manifest {
            pushed_by: push.pushed_by.clone(),
            link_rules_generation: push.link_rules_generation.clone(),
            settings: push.settings.to_json(),
            plugins: push
                .plugins
                .iter()
                .map(|plugin| ManifestPlugin {
                    source: plugin.layer.as_str().to_string(),
                    name: plugin.name.clone(),
                    package: plugin.package.clone(),
                    repository: plugin.repository.clone(),
                    replaces: plugin.replaces.clone(),
                    directory: plugin.directory.clone(),
                    files: plugin
                        .files
                        .iter()
                        .map(|(path, bytes)| (path.clone(), hex(&Sha256::digest(bytes))))
                        .collect(),
                })
                .collect(),
        }
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn layer_named(name: &str) -> Option<Layer> {
    [Layer::Package, Layer::Local, Layer::User].into_iter().find(|layer| layer.as_str() == name)
}

/// The generations of pushed code a daemon keeps, in `<socket>.plugins/code/`. Clones share one
/// lock.
#[derive(Clone, Debug)]
pub(crate) struct Code {
    directory: PathBuf,
    /// What the worker runs, or has been sent to run. Held while the directory is.
    running: Arc<Mutex<Option<Arc<Push>>>>,
    /// A handoff is under way, and the daemon taking over reads the code.
    closed: Arc<AtomicBool>,
}

/// How often a thread looks again for [`Code`] to be let go, or opened.
const LOOKING: Duration = Duration::from_millis(5);

impl Code {
    pub(crate) fn new(directory: PathBuf) -> Code {
        Code { directory, running: Arc::default(), closed: Arc::default() }
    }

    /// Takes the directory for this thread alone, so that two pushes never interleave.
    pub(crate) fn hold(&self) -> HeldCode<'_> {
        HeldCode {
            directory: &self.directory,
            running: poison::lock(&self.running, "daemon.plugins.code"),
        }
    }

    /// [`Code::hold`], once no handoff is under way.
    pub(crate) fn hold_open(&self) -> HeldCode<'_> {
        loop {
            let held = self.hold();
            if !self.closed.load(Ordering::SeqCst) {
                return held;
            }
            drop(held);
            std::thread::sleep(LOOKING);
        }
    }

    /// Keeps pushes out until [`Code::open`], for a handoff, waiting up to `within` for one being
    /// written. False when it was not done in time, and then pushes are not kept out.
    pub(crate) fn close(&self, within: Duration) -> bool {
        self.closed.store(true, Ordering::SeqCst);
        let deadline = clock::machine_now() + within;
        while matches!(self.running.try_lock(), Err(TryLockError::WouldBlock)) {
            if clock::machine_now() >= deadline {
                self.open();
                return false;
            }
            std::thread::sleep(LOOKING);
        }
        true
    }

    /// Never waits for a push being written.
    pub(crate) fn open(&self) {
        self.closed.store(false, Ordering::SeqCst);
    }
}

/// [`Code`], while no other thread reads or writes it.
pub(crate) struct HeldCode<'a> {
    directory: &'a Path,
    running: MutexGuard<'a, Option<Arc<Push>>>,
}

impl HeldCode<'_> {
    pub(crate) fn link_rules_generation(&self) -> &str {
        self.running.as_ref().map_or("", |push| &push.link_rules_generation)
    }

    /// Notes that the worker is to run `push`, and says which plugins it replaces.
    pub(crate) fn run(&mut self, push: Arc<Push>) -> Vec<PluginId> {
        let replaced =
            self.running.as_ref().map(|running| running.replaced_by(&push)).unwrap_or_default();
        *self.running = Some(push);
        replaced
    }

    fn current_file(&self) -> PathBuf {
        self.directory.join("current")
    }

    /// The generation `current` names, if it names one.
    fn current_name(&self) -> Option<String> {
        let name = fs::read_to_string(self.current_file()).ok()?;
        let name = name.trim();
        is_generation_name(name).then(|| name.to_string())
    }

    /// The push `current` names, or None when nothing was ever pushed here.
    pub(crate) fn current(&self) -> Option<Result<Push, String>> {
        let name = self.current_name()?;
        Some(read_generation(&self.directory.join(&name)))
    }

    /// Writes `push` as a generation, points `current` at it, and removes every generation but
    /// it and the one it replaced. Answers with the generation's name.
    pub(crate) fn install(&self, push: &Push) -> io::Result<String> {
        fs::create_dir_all(self.directory)?;
        let manifest = serde_json::to_vec_pretty(&Manifest::of(push)).map_err(io::Error::other)?;
        let name = hex(&Sha256::digest(&manifest))[..16].to_string();
        let path = self.directory.join(&name);
        if path.exists() && read_generation(&path).as_ref() != Ok(push) {
            fs::remove_dir_all(&path)?;
        }
        if !path.exists() {
            let staging = self.directory.join(format!(".staging-{}", random_suffix()));
            let written = write_generation(&staging, push, &manifest)
                .and_then(|()| fs::rename(&staging, &path))
                .and_then(|()| sync_directory(self.directory));
            if let Err(error) = written {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        }
        let previous = self.current_name();
        if let Err(error) = persist::write(&self.current_file(), name.as_bytes()) {
            // The rename that switches generations can succeed and the sync after it fail; then
            // `current` names this one already, and a restart loads it, so it has to run now.
            if self.current_name().as_deref() != Some(name.as_str()) {
                return Err(error);
            }
            log::warn(
                "plugin.pushed.unsynced",
                fields! {
                    "generation" => name,
                    "error" => error,
                    "impact" => "the pushed plugins run, and a power loss now could bring back \
                                 the ones pushed before them",
                    "check" => "the disk the daemon's state is on",
                },
            );
        }
        self.sweep(&[Some(name.clone()), previous]);
        Ok(name)
    }

    /// Removes staging directories, and every generation `current` does not name, as a daemon
    /// starting does.
    pub(crate) fn sweep_at_start(&self) {
        self.sweep(&[self.current_name()]);
    }

    fn sweep(&self, keep: &[Option<String>]) {
        let Ok(entries) = fs::read_dir(self.directory) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stale = name.starts_with(".staging-")
                || (is_generation_name(&name) && !keep.iter().flatten().any(|kept| *kept == name));
            if stale && let Err(error) = fs::remove_dir_all(entry.path()) {
                log::warn(
                    "plugin.pushed.unswept",
                    fields! {
                        "path" => entry.path().display(),
                        "error" => error,
                        "impact" => "an old generation of pushed plugins stays on disk; nothing \
                                     loads it",
                        "check" => "the permissions of the daemon's plugins directory",
                    },
                );
            }
        }
    }
}

fn is_generation_name(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return format!("{}", std::process::id());
    }
    hex(&bytes)
}

fn write_generation(staging: &Path, push: &Push, manifest: &[u8]) -> io::Result<()> {
    fs::create_dir_all(staging)?;
    let mut directories = vec![staging.to_path_buf()];
    for plugin in &push.plugins {
        for (path, bytes) in &plugin.files {
            let file = staging.join(plugin.directory()).join(path);
            let mut parent = file.parent().map(Path::to_path_buf);
            if let Some(parent) = &parent {
                fs::create_dir_all(parent)?;
            }
            write_synced(&file, bytes)?;
            while let Some(directory) = parent {
                if directory == staging || directories.contains(&directory) {
                    break;
                }
                parent = directory.parent().map(Path::to_path_buf);
                directories.push(directory);
            }
        }
    }
    write_synced(&staging.join("manifest.json"), manifest)?;
    // Deepest first, so each directory is synced after everything in it.
    directories.sort_by_key(|directory| std::cmp::Reverse(directory.components().count()));
    for directory in directories {
        sync_directory(&directory)?;
    }
    Ok(())
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Reads a generation back, checking every file against its manifest.
fn read_generation(path: &Path) -> Result<Push, String> {
    let manifest_path = path.join("manifest.json");
    let text = fs::read(&manifest_path)
        .map_err(|error| format!("{} could not be read: {error}", manifest_path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&text)
        .map_err(|error| format!("{} is not a manifest: {error}", manifest_path.display()))?;
    let settings = PushedSettings::from_json(manifest.settings)
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;
    let mut plugins = Vec::with_capacity(manifest.plugins.len());
    for listed in manifest.plugins {
        let layer = layer_named(&listed.source).ok_or_else(|| {
            format!("{} names the source `{}`", manifest_path.display(), listed.source)
        })?;
        let mut plugin = Plugin {
            layer,
            name: listed.name,
            package: listed.package,
            repository: listed.repository,
            replaces: listed.replaces,
            directory: listed.directory,
            files: BTreeMap::new(),
        };
        let directory = path.join(plugin.directory());
        for (file, sha256) in listed.files {
            check_path(&file)
                .map_err(|why| format!("{} lists {file:?}, which {why}", path.display()))?;
            let bytes = fs::read(directory.join(&file)).map_err(|error| {
                format!("{} could not be read: {error}", directory.join(&file).display())
            })?;
            if hex(&Sha256::digest(&bytes)) != sha256 {
                return Err(format!(
                    "{} does not match its manifest",
                    directory.join(&file).display()
                ));
            }
            plugin.files.insert(file, bytes);
        }
        plugin.source()?;
        plugins.push(plugin);
    }
    Ok(Push {
        plugins,
        settings,
        pushed_by: manifest.pushed_by,
        link_rules_generation: manifest.link_rules_generation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str) -> proto::session_request::PluginFile {
        proto::session_request::PluginFile {
            path: path.to_string(),
            content: content.as_bytes().to_vec(),
            sha256: Sha256::digest(content.as_bytes()).to_vec(),
        }
    }

    fn user(
        files: Vec<proto::session_request::PluginFile>,
    ) -> proto::session_request::PushedPlugin {
        proto::session_request::PushedPlugin {
            source: proto::PluginSourceKind::User.into(),
            name: "user".to_string(),
            package: String::new(),
            repository: String::new(),
            replaces: Vec::new(),
            directory: String::new(),
            files,
        }
    }

    fn set(
        plugins: Vec<proto::session_request::PushedPlugin>,
    ) -> proto::session_request::SetPlugins {
        proto::session_request::SetPlugins {
            plugins,
            settings_json: String::new(),
            pushed_by: "test".to_string(),
            ..proto::session_request::SetPlugins::default()
        }
    }

    const RULE: &str = "zeno.on('pane.facts', function() end)\n";

    fn local(name: &str, init: &str) -> proto::session_request::PushedPlugin {
        let manifest = format!("name = \"{name}\"\napi = \"0.3\"\n");
        proto::session_request::PushedPlugin {
            source: proto::PluginSourceKind::Local.into(),
            name: name.to_string(),
            package: String::new(),
            repository: String::new(),
            replaces: Vec::new(),
            directory: String::new(),
            files: vec![file("plugin.toml", &manifest), file("init.lua", init)],
        }
    }

    /// Why the one plugin `files` make up is rejected.
    fn rejected(files: Vec<proto::session_request::PluginFile>) -> String {
        let (push, rejected) = check(set(vec![user(files)])).unwrap();
        assert!(push.plugins.is_empty());
        rejected.into_iter().next().expect("the plugin is rejected").problem
    }

    #[test]
    fn one_bad_plugin_is_rejected_and_the_rest_of_the_push_is_taken() {
        let mut broken = local("tidy", RULE);
        broken.files[0] = file("plugin.toml", "name = \"tidy\"\napi = \"0.3\"\nauthor = \"me\"\n");
        let (push, rejected) =
            check(set(vec![broken, local("good", RULE), local("good", RULE)])).unwrap();
        assert_eq!(push.plugins.len(), 1);
        assert_eq!(push.plugins[0].name, "good");
        let problems: Vec<(&str, &str)> =
            rejected.iter().map(|one| (one.name.as_str(), one.problem.as_str())).collect();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].0 == "tidy" && problems[0].1.contains("`author`"), "{problems:?}");
        assert!(problems[1].0 == "good" && problems[1].1.contains("twice"), "{problems:?}");
        assert!(rejected.iter().all(|one| one.layer == Some(Layer::Local)));
    }

    #[test]
    fn a_rejected_plugins_settings_are_dropped_but_for_whether_it_is_on() {
        let mut broken = local("tidy", RULE);
        broken.files[0] = file("plugin.toml", "name = \"tidy\"\napi = \"0.3\"\nauthor = \"me\"\n");
        let mut pushed = set(vec![broken, local("good", RULE)]);
        pushed.settings_json = r#"{"plugins": {"tidy": {"enabled": true, "mine": 1},
            "good": {"mine": 2}}, "harness": {"claude": {"tidy": {"mine": 3}}}}"#
            .to_string();
        let (push, _) = check(pushed).unwrap();
        let expected = PushedSettings::parse(
            r#"{"plugins": {"tidy": {"enabled": true}, "good": {"mine": 2}},
                "harness": {"claude": {"tidy": {}}}}"#,
        );
        assert_eq!(push.settings, expected.unwrap());
    }

    #[test]
    fn a_push_over_the_size_a_daemon_takes_is_refused_whole() {
        let big = "-".repeat(usize::try_from(FILE_BYTES).unwrap() - 1);
        let plugins = (0..9).map(|at| local(&format!("p{at}"), &big)).collect();
        assert!(check(set(plugins)).unwrap_err().contains("all a daemon takes"));
        let mut settings = set(vec![local("good", RULE)]);
        settings.settings_json = "{".to_string();
        assert!(check(settings).is_err());
    }

    #[test]
    fn a_plugin_is_rejected_for_one_bad_file() {
        let refused = rejected;
        assert!(refused(vec![file("../init.lua", RULE)]).contains("`..`"));
        assert!(refused(vec![file("/init.lua", RULE)]).contains("absolute"));
        assert!(refused(vec![file("a//b.lua", RULE), file("init.lua", RULE)]).contains("empty"));
        assert!(
            refused(vec![file("init.lua", RULE), file("INIT.lua", RULE)]).contains("case"),
            "two paths a Mac's disk holds as one"
        );
        let mut tampered = file("init.lua", RULE);
        tampered.content.push(b' ');
        assert!(refused(vec![tampered]).contains("SHA-256"));
        assert!(refused(vec![file("helpers.lua", RULE)]).contains("init.lua"), "no init.lua");
    }

    #[test]
    fn a_pushed_plugin_keeps_its_types_of_both_kinds() {
        let paths = ["init.lua", "panes/fruit.toml", "panes/notes.lua", "readme.md", "notes.toml"];
        let mut pushed = user(paths.iter().map(|path| file(path, "")).collect());
        pushed.directory = "/home/kim/.zeno".to_string();
        let (push, rejected) = check(set(vec![pushed])).unwrap();
        assert_eq!(rejected, []);
        let sources = push.sources();
        let kept: Vec<_> = sources[0].files.keys().collect();
        assert_eq!(kept, ["init.lua", "panes/fruit.toml", "panes/notes.lua"]);
        assert_eq!(sources[0].directory.as_deref(), Some(Path::new("/home/kim/.zeno")));
    }

    #[test]
    fn only_the_user_plugin_is_named_user_and_no_builtin_is_pushed() {
        let problem = |plugin| check(set(vec![plugin])).unwrap().1.remove(0).problem;
        let mut local = user(vec![file("init.lua", RULE)]);
        local.source = proto::PluginSourceKind::Local.into();
        assert!(problem(local).contains("only it"));
        let mut builtin = user(vec![file("init.lua", RULE)]);
        builtin.source = proto::PluginSourceKind::Builtin.into();
        assert!(problem(builtin).contains("ships with the daemon"));
    }

    /// The app pushes a plugin under its directory's name, so `zeno plugin check` on a
    /// directory has to take exactly the names a daemon takes.
    #[test]
    fn a_daemon_and_plugin_check_take_the_same_directory_names() {
        let manifest = "name = \"model_compaction\"\napi = \"0.3\"\n";
        let scratch = std::env::temp_dir().join(format!("zeno-pushed-{}", random_suffix()));
        let too_long = "m".repeat(33);
        let names =
            ["model-compaction", "Model_compaction", "model_compaction", "other_name", &too_long];
        for (at, directory) in names.into_iter().enumerate() {
            let mut pushed = local(directory, RULE);
            pushed.files[0] = file("plugin.toml", manifest);
            let daemon_takes = check(set(vec![pushed])).unwrap().1.is_empty();
            // One directory each, since a Mac's disk holds two names differing in case as one.
            let path = scratch.join(at.to_string()).join(directory);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("plugin.toml"), manifest).unwrap();
            fs::write(path.join("init.lua"), RULE).unwrap();
            let check_takes = PluginSource::from_dir(&path, Layer::Local).is_ok();
            assert_eq!(check_takes, daemon_takes, "{directory}");
            assert_eq!(daemon_takes, directory == "model_compaction", "{directory}");
        }
        let _ = fs::remove_dir_all(scratch);
    }

    #[test]
    fn a_generation_is_read_back_as_it_was_pushed_and_the_old_ones_go() {
        let root = std::env::temp_dir().join(format!("zeno-pushed-{}", random_suffix()));
        let code = Code::new(root.clone());
        let code = code.hold();
        assert!(code.current().is_none(), "nothing pushed yet");

        let mut pushed = user(vec![file("init.lua", RULE)]);
        pushed.directory = "/home/kim/.zeno".to_string();
        let first = check(set(vec![pushed])).unwrap().0;
        let first_name = code.install(&first).unwrap();
        assert_eq!(code.current().unwrap().unwrap(), first);
        assert_eq!(code.install(&first).unwrap(), first_name, "the same push, the same name");

        let second = check(set(vec![user(vec![file("init.lua", "-- changed\n")])])).unwrap().0;
        let second_name = code.install(&second).unwrap();
        let mut packaged = local("good", RULE);
        packaged.source = proto::PluginSourceKind::Package.into();
        packaged.package = "widgets@0123456789ab".to_string();
        packaged.repository = "https://example.com/widgets".to_string();
        packaged.replaces = vec!["good".to_string()];
        let third = check(set(vec![packaged])).unwrap().0;
        code.install(&third).unwrap();
        assert_eq!(code.current().unwrap().unwrap(), third);
        assert_eq!(third.sources()[0].repository, "https://example.com/widgets");
        assert!(root.join(&second_name).exists(), "the one before stays");
        assert!(!root.join(&first_name).exists(), "older ones go");

        fs::create_dir_all(root.join(".staging-left")).unwrap();
        code.sweep_at_start();
        assert!(!root.join(".staging-left").exists());
        assert!(!root.join(&second_name).exists(), "at start only the current one stays");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_generation_whose_file_changed_on_disk_is_not_loaded() {
        let root = std::env::temp_dir().join(format!("zeno-pushed-{}", random_suffix()));
        let code = Code::new(root.clone());
        let code = code.hold();
        let push = check(set(vec![user(vec![file("init.lua", RULE)])])).unwrap().0;
        let name = code.install(&push).unwrap();
        fs::write(root.join(&name).join("user/user/init.lua"), "-- edited\n").unwrap();
        assert!(code.current().unwrap().unwrap_err().contains("does not match"));
        code.install(&push).unwrap();
        assert_eq!(code.current().unwrap().unwrap(), push, "written again whole");
        let _ = fs::remove_dir_all(root);
    }
}
