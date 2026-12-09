//! Installed packages on disk: each commit exported whole beside the others, validated, and put
//! in use by renaming one link (`muster_core::packages` describes the layout).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muster_adapters::contained::{self, Entry, Rules};
use muster_adapters::directory::Helper;
use muster_core::packages::{
    self, HARNESSES, Installed, MANIFEST, PLUGINS, RECORD, Record, THEMES,
};
use sha2::{Digest, Sha256};

use super::git::{Prompts, Repo};

/// How much one package may hold: room for several harness directories, plugins and themes,
/// and far short of a checkout with its build or its history left in it.
const RULES: Rules = Rules {
    entries: 4096,
    bytes: 64 * 1024 * 1024,
    most: "the most one package may hold",
    outside: "a package may hold nothing from outside itself",
};

/// Where each package's versions are kept, beside the links that name them.
const VERSIONS: &str = ".versions";

/// The kinds of content a package may hold, in the order every listing gives them.
pub(crate) const KINDS: [&str; 3] = [HARNESSES, PLUGINS, THEMES];

/// What a package's `muster-package.toml` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) name: String,
    pub(crate) summary: Option<String>,
    pub(crate) version: Option<String>,
}

const MANIFEST_KEYS: [&str; 3] = ["name", "summary", "version"];

impl Manifest {
    pub(crate) fn read(directory: &Path) -> Result<Manifest, String> {
        let text = muster_adapters::directory::read_regular(&directory.join(MANIFEST))
            .map_err(|error| format!("its {MANIFEST} could not be read: {error}"))?;
        let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
            format!("its {MANIFEST} is not TOML: {}", error.message())
        })?;
        if let Some(unknown) = table.keys().find(|key| !MANIFEST_KEYS.contains(&key.as_str())) {
            return Err(format!(
                "its {MANIFEST} has a key called {unknown:?}, which Muster does not read. Known \
                 keys: {}",
                MANIFEST_KEYS.join(", ")
            ));
        }
        let text_of = |key: &str| -> Result<Option<String>, String> {
            match table.get(key) {
                None => Ok(None),
                Some(toml::Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(format!("its {MANIFEST} sets `{key}` to something other than text")),
            }
        };
        let name = text_of("name")?.ok_or_else(|| format!("its {MANIFEST} has no `name`"))?;
        packages::check_name(&name).map_err(|problem| format!("its {MANIFEST}: {problem}"))?;
        Ok(Manifest { name, summary: text_of("summary")?, version: text_of("version")? })
    }
}

/// What a package holds of each kind, by item name, each with a digest of its files: what
/// `update` compares to say what changed.
pub(crate) type Contents = BTreeMap<&'static str, BTreeMap<String, String>>;

/// `~/.muster/packages/` and the store beside its links.
pub(crate) struct Store {
    root: PathBuf,
}

impl Store {
    pub(crate) fn new(root: PathBuf) -> Store {
        Store { root }
    }

    fn link(&self, name: &str) -> PathBuf {
        self.root.join(packages::directory_name(name))
    }

    fn versions(&self, name: &str) -> PathBuf {
        self.root.join(VERSIONS).join(packages::directory_name(name))
    }

    fn repo_path(&self, name: &str) -> PathBuf {
        self.root.join(".repos").join(format!("{}.git", packages::directory_name(name)))
    }

    fn staging(&self) -> PathBuf {
        self.root.join(".staging")
    }

    /// Holds the store for this process until the lock is dropped, so two commands never
    /// publish or prune one package's versions at once.
    pub(crate) fn lock(&self) -> Result<std::fs::File, String> {
        std::fs::create_dir_all(&self.root)
            .map_err(|error| format!("could not make {}: {error}", self.root.display()))?;
        let path = self.root.join(".lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| format!("could not open {}: {error}", path.display()))?;
        file.lock().map_err(|error| format!("could not lock {}: {error}", path.display()))?;
        Ok(file)
    }

    /// The fetched history of the package installed as `name`, made for `pin`'s object format
    /// when there is none yet.
    pub(crate) fn repo(&self, name: &str, prompts: Prompts, pin: &str) -> Result<Repo, String> {
        packages::check_name(name)?;
        Repo::open(&self.repo_path(name), prompts, Some(pin))
    }

    /// A repository to fetch into before the package's name is known, which [`Store::adopt`]
    /// then gives that name.
    pub(crate) fn scratch_repo(&self, prompts: Prompts) -> Result<Repo, String> {
        let path = self.staging().join(format!("repo.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Repo::open(&path, prompts, None)
    }

    pub(crate) fn adopt(&self, repo: &Repo, name: &str, prompts: Prompts) -> Result<Repo, String> {
        packages::check_name(name)?;
        let to = self.repo_path(name);
        let _ = std::fs::remove_dir_all(&to);
        make_parent(&to)?;
        std::fs::rename(repo.path(), &to).map_err(|error| {
            format!("could not keep the fetched history at {}: {error}", to.display())
        })?;
        Repo::open(&to, prompts, None)
    }

    /// The package installed as `name`, if an install put one there.
    pub(crate) fn installed(&self, name: &str) -> Option<Installed> {
        packages::installed(&self.root).into_iter().find(|package| package.record.name == name)
    }

    pub(crate) fn all_installed(&self) -> Vec<Installed> {
        packages::installed(&self.root)
    }

    /// Exports the package in the directory `path` of `commit`, or at its root when none, and
    /// reads it without putting it in use: the manifest and contents a person is about to add,
    /// or why it cannot be added.
    pub(crate) fn inspect(
        &self,
        repo: &Repo,
        commit: &str,
        path: Option<&str>,
    ) -> Result<Validated, String> {
        let staged = self.export(repo, commit, path)?;
        let read = validate(&staged.0);
        drop(staged);
        read
    }

    /// Exports the package `record` names from `repo`, validates it and writes `record` beside
    /// it, ready for [`Store::publish`] to put in use. Nothing in use changes, and a refusal
    /// leaves nothing.
    pub(crate) fn prepare(&self, repo: &Repo, record: Record) -> Result<Prepared, String> {
        let name = record.name.as_str();
        packages::check_name(name)?;
        let link = self.link(name);
        if link.exists() && !link.is_symlink() {
            return Err(format!(
                "{} is a directory no install made, so nothing was put there. Move it aside to \
                 install the package",
                link.display()
            ));
        }
        let staged = self.export(repo, &record.commit, record.path.as_deref())?;
        if std::fs::symlink_metadata(staged.0.join(RECORD)).is_ok() {
            return Err(format!(
                "it holds {RECORD}, a name Muster keeps for the record it writes beside an \
                 installed package"
            ));
        }
        let validated = validate(&staged.0)?;
        self.refuse_shared_names(name, &staged.0)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staged.0.join(RECORD))
            .and_then(|mut file| std::io::Write::write_all(&mut file, record.to_toml().as_bytes()))
            .map_err(|error| format!("could not write the package's record: {error}"))?;
        let version = version_name(&record.commit, record.path.as_deref());
        Ok(Prepared { name: record.name, commit: record.commit, version, staged, validated })
    }

    /// Refuses the package `name`, exported at `directory`, when it offers a harness, a plugin or
    /// a theme of a name another installed package offers: the loaders resolve such a clash each
    /// their own way, so no package may bring one.
    fn refuse_shared_names(&self, name: &str, directory: &Path) -> Result<(), String> {
        let offered = offered(directory);
        for other in self.all_installed().iter().filter(|other| other.record.name != name) {
            let theirs = offered_by(&other.directory);
            let shared: Vec<String> = offered
                .iter()
                .filter(|item| theirs.contains(item))
                .map(|(kind, item)| format!("{kind} `{item}`"))
                .collect();
            if !shared.is_empty() {
                return Err(format!(
                    "{name} offers the {}, which the installed package {} offers too, and two \
                     packages may not offer one name. Remove {} with `muster pkg remove {}`, \
                     or leave {name} out",
                    shared.join(", the "),
                    other.record.name,
                    other.record.name,
                    other.record.name,
                ));
            }
        }
        Ok(())
    }

    /// Writes `replaces` into the record of the package installed as `name`, when it differs:
    /// what `[packages.<name>] replaces` lists reaches the daemons, which read the record and
    /// not config.toml, without installing the package again. Says whether it changed.
    pub(crate) fn record_replaces(&self, name: &str, replaces: &[String]) -> Result<bool, String> {
        let Some(found) = self.installed(name) else { return Ok(false) };
        if found.record.replaces == replaces {
            return Ok(false);
        }
        let record = Record { replaces: replaces.to_vec(), ..found.record };
        let path = found.directory.join(RECORD);
        let fresh = found.directory.join(format!("{RECORD}.{}", std::process::id()));
        std::fs::write(&fresh, record.to_toml())
            .and_then(|()| std::fs::rename(&fresh, &path))
            .map_err(|error| {
                let _ = std::fs::remove_file(&fresh);
                format!("could not write {}: {error}", path.display())
            })?;
        Ok(true)
    }

    /// Puts a prepared export in use as its package with one rename of the package's link. The
    /// version it replaces stays until [`Store::finish`], so [`Store::restore`] can put it back.
    pub(crate) fn publish(&self, prepared: Prepared) -> Result<Published, String> {
        let Prepared { name, commit, version: version_name, staged, .. } = prepared;
        // Checked again here, against what an update of several has put in use since this one
        // was prepared.
        self.refuse_shared_names(&name, &staged.0)?;
        let link = self.link(&name);
        let version = self.versions(&name).join(&version_name);
        let previous = std::fs::read_link(&link).ok();
        let in_use = previous.as_ref().map(|target| self.root.join(target));
        let intact = version.join(RECORD).is_file();
        if in_use.as_deref() == Some(version.as_path()) && intact {
            return Ok(Published { name, commit, version: version_name, previous, fresh: false });
        }
        let _ = std::fs::remove_dir_all(&version);
        make_parent(&version)?;
        std::fs::rename(&staged.0, &version).map_err(|error| {
            format!("could not move the export to {}: {error}", version.display())
        })?;
        let published = Published { name, commit, version: version_name, previous, fresh: true };
        self.point(
            &published.name,
            Some(
                &Path::new(VERSIONS)
                    .join(packages::directory_name(&published.name))
                    .join(&published.version),
            ),
        )
        .inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&version);
        })?;
        Ok(published)
    }

    /// Removes every version of a published package but the one now in use.
    pub(crate) fn finish(&self, published: &Published) {
        let Ok(found) = std::fs::read_dir(self.versions(&published.name)) else { return };
        for entry in found.flatten() {
            if entry.file_name() != published.version.as_str() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Puts back what a publish replaced, when what pins it could not be saved.
    pub(crate) fn restore(&self, published: &Published) -> Result<(), String> {
        self.point(&published.name, published.previous.as_deref())?;
        let version = self.versions(&published.name).join(&published.version);
        let replaced = published.previous.as_ref().map(|target| self.root.join(target));
        if published.fresh && replaced.as_deref() != Some(version.as_path()) {
            let _ = std::fs::remove_dir_all(&version);
        }
        Ok(())
    }

    /// Makes `name`'s link lead to `target`, or removes it when there is none, with one rename.
    fn point(&self, name: &str, target: Option<&Path>) -> Result<(), String> {
        let link = self.link(name);
        let Some(target) = target else {
            return match std::fs::remove_file(&link) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(format!("could not remove {}: {error}", link.display()))
                }
                _ => Ok(()),
            };
        };
        let fresh = self.staging().join(format!(
            "{}.link.{}",
            packages::directory_name(name),
            std::process::id()
        ));
        make_parent(&fresh)?;
        let _ = std::fs::remove_file(&fresh);
        std::os::unix::fs::symlink(target, &fresh)
            .and_then(|()| std::fs::rename(&fresh, &link))
            .map_err(|error| {
                let _ = std::fs::remove_file(&fresh);
                format!("could not put the new version in use at {}: {error}", link.display())
            })
    }

    /// Removes the package installed as `name`, its versions and its fetched history. Says
    /// whether there was anything to remove.
    pub(crate) fn remove(&self, name: &str) -> Result<bool, String> {
        packages::check_name(name)?;
        let link = self.link(name);
        let mut removed = false;
        if link.is_symlink() {
            std::fs::remove_file(&link)
                .map_err(|error| format!("could not remove {}: {error}", link.display()))?;
            removed = true;
        } else if link.exists() {
            return Err(format!(
                "{} is a directory no install made, so it was left as it is",
                link.display()
            ));
        }
        for path in [self.versions(name), self.repo_path(name)] {
            if path.exists() {
                std::fs::remove_dir_all(&path)
                    .map_err(|error| format!("could not remove {}: {error}", path.display()))?;
                removed = true;
            }
        }
        Ok(removed)
    }

    /// Unpacks the directory `path` of `commit`, or all of it when none, into staging, counting
    /// what it holds against the package rules as it goes, so an oversized commit is refused
    /// before it fills the disk.
    fn export(&self, repo: &Repo, commit: &str, path: Option<&str>) -> Result<Staged, String> {
        // Each entry costs a 512-byte header and pads its file to 512 bytes, and the archive
        // ends with a few empty blocks: more than this is more than the rules allow.
        let overhead = (RULES.entries as u64 + 1) * 1024 + 10 * 1024;
        let archive = repo.archive(commit, path, RULES.bytes + overhead)?;
        let staged =
            Staged(self.staging().join(format!("{}.{}", std::process::id(), short_nanos())));
        std::fs::create_dir_all(&staged.0)
            .map_err(|error| format!("could not make {}: {error}", staged.0.display()))?;
        let unpacked = || -> std::io::Result<Result<(), String>> {
            let mut tar = tar::Archive::new(archive.as_slice());
            let (mut entries, mut bytes) = (0usize, 0u64);
            for entry in tar.entries()? {
                let mut entry = entry?;
                entries += 1;
                bytes += entry.header().size()?;
                if entries > RULES.entries + 1 || bytes > RULES.bytes {
                    return Ok(Err(format!(
                        "commit {commit} holds more than {} files and directories or {} MiB, {}",
                        RULES.entries,
                        RULES.bytes / 1024 / 1024,
                        RULES.most
                    )));
                }
                entry.unpack_in(&staged.0)?;
            }
            Ok(Ok(()))
        };
        unpacked().map_err(|error| format!("could not unpack commit {commit}: {error}"))??;
        Ok(staged)
    }
}

/// An export validated and recorded as a package, not yet in use.
pub(crate) struct Prepared {
    name: String,
    commit: String,
    /// The directory under `.versions/<name>/` it is published to.
    version: String,
    staged: Staged,
    pub(crate) validated: Validated,
}

impl Prepared {
    /// Where the export is while it waits to be published.
    pub(crate) fn directory(&self) -> &Path {
        &self.staged.0
    }
}

/// A package version put in use, and the link target it replaced.
pub(crate) struct Published {
    name: String,
    commit: String,
    version: String,
    previous: Option<PathBuf>,
    /// Whether the publish moved a new export into place, rather than finding it there.
    fresh: bool,
}

impl Published {
    pub(crate) fn commit(&self) -> &str {
        &self.commit
    }
}

/// An export not yet in use, removed if it never is.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a version's directory is called: its commit, and for a package in a directory of its
/// repository a digest of that directory too, so moving a package to another directory at the
/// same commit installs it beside the version in use rather than over it.
fn version_name(commit: &str, path: Option<&str>) -> String {
    match path {
        Some(path) => {
            let digest = format!("{:x}", Sha256::digest(path.as_bytes()));
            format!("{commit}-{}", &digest[..12])
        }
        None => commit.to_string(),
    }
}

fn short_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
}

fn make_parent(path: &Path) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not make {}: {error}", parent.display()))
}

/// What [`validate`] read in a package.
#[derive(Debug, Clone)]
pub(crate) struct Validated {
    pub(crate) manifest: Manifest,
    pub(crate) contents: Contents,
    /// Each executable a harness directory names in `[helpers]`, by its path in the package,
    /// with a digest of its mode and bytes. `muster harness install` and `refresh` run them.
    pub(crate) helpers: BTreeMap<String, String>,
}

/// Reads an exported package as every loader would before it replaces what they load: its
/// manifest, every harness directory, plugin and theme, and every link kept inside it. The
/// plugins are read, never run, so updating a package executes nothing it brought.
pub(crate) fn validate(directory: &Path) -> Result<Validated, String> {
    let manifest = Manifest::read(directory)?;
    let entries = contained::gather(directory, &RULES)?;
    let mut contents = digests(&entries);
    let mut helpers = BTreeMap::new();

    for harness in subdirectories(&directory.join(HARNESSES))? {
        let loaded = muster_detect::read_harness_directory(&harness)
            .map_err(|problem| format!("{}: {problem}", relative(directory, &harness)))?;
        if let Some(problem) = loaded.adapter_problem {
            return Err(format!("{}: {problem}", relative(directory, &harness)));
        }
        for helper in [Helper::Install, Helper::Differs, Helper::Refresh] {
            let Some(path) =
                loaded.adapter.as_ref().and_then(|found| found.helper(&harness, helper))
            else {
                continue;
            };
            let named: PathBuf =
                path.strip_prefix(directory).unwrap_or(&path).components().collect();
            let named = named.display().to_string();
            let digest = helper_digest(&path).map_err(|error| format!("{named}: {error}"))?;
            helpers.insert(named, digest);
        }
    }
    for plugin in subdirectories(&directory.join(PLUGINS))? {
        muster_lua::loader::PluginSource::from_dir(&plugin, muster_lua::loader::Layer::Package)
            .map_err(|problem| format!("{}: {problem}", relative(directory, &plugin)))?;
    }
    for theme in contents.get(THEMES).map(BTreeMap::keys).into_iter().flatten() {
        let path = directory.join(THEMES).join(format!("{theme}.toml"));
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", relative(directory, &path)))?;
        muster_core::config::ThemeFile::new(theme.clone(), text).check()?;
    }
    contents.retain(|_, items| !items.is_empty());
    if contents.is_empty() {
        return Err(format!(
            "it holds nothing to use: no harness directory in {HARNESSES}/, plugin in {PLUGINS}/ \
             or theme in {THEMES}/"
        ));
    }
    Ok(Validated { manifest, contents, helpers })
}

/// A digest of the mode and bytes of the file at `path`, following a link to it, as a helper is
/// run.
fn helper_digest(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    let mut hasher = Sha256::new();
    hasher.update(mode.to_le_bytes());
    hasher.update(std::fs::read(path)?);
    Ok(format!("{:x}", hasher.finalize()))
}

/// Each item's digest, from the files the walk read: a harness directory or plugin by its
/// directory name, a theme by its file's name without `.toml`. Names starting with a dot are no
/// item, as every loader passes over them.
fn digests(entries: &[Entry]) -> Contents {
    let mut hashers: BTreeMap<(&'static str, String), Sha256> = BTreeMap::new();
    for entry in entries {
        let Entry::File { path, bytes, mode } = entry else { continue };
        let mut parts = path.components().map(|part| part.as_os_str().to_string_lossy());
        let (Some(kind), Some(item)) = (parts.next(), parts.next()) else { continue };
        let Some(kind) = KINDS.into_iter().find(|known| *known == kind) else { continue };
        if item.starts_with('.') {
            continue;
        }
        let nested = parts.next().is_some();
        let item = match (kind, item.strip_suffix(".toml")) {
            // Theme lookup reads `themes/<name>.toml`, and nothing deeper.
            (THEMES, Some(stem)) if !nested => stem.to_string(),
            (THEMES, _) => continue,
            // A file directly in harnesses/ or plugins/ is no harness directory or plugin.
            (_, _) if !nested => continue,
            _ => item.into_owned(),
        };
        let hasher = hashers.entry((kind, item)).or_default();
        hasher.update(path.as_os_str().as_encoded_bytes());
        hasher.update(mode.to_le_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let mut contents: Contents = KINDS.into_iter().map(|kind| (kind, BTreeMap::new())).collect();
    for ((kind, item), hasher) in hashers {
        contents.entry(kind).or_default().insert(item, format!("{:x}", hasher.finalize()));
    }
    contents
}

/// What the package at `directory` offers, as each loader looks it up: a harness by its id and
/// each alias, ignoring case; a plugin by its directory's name; a theme by its file's name,
/// ignoring case, as a Mac's disk does.
fn offered(directory: &Path) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    for harness in subdirectories(&directory.join(HARNESSES)).unwrap_or_default() {
        if let Ok(read) = muster_detect::read_harness_directory(&harness) {
            let names = std::iter::once(read.manifest.id())
                .chain(read.manifest.aliases().iter().map(String::as_str));
            found.extend(names.map(|name| ("harness", name.trim().to_lowercase())));
        }
    }
    for plugin in subdirectories(&directory.join(PLUGINS)).unwrap_or_default() {
        if plugin.join("plugin.toml").is_file() {
            found.push((
                "plugin",
                plugin.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            ));
        }
    }
    if let Ok(entries) = std::fs::read_dir(directory.join(THEMES)) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if let Some(theme) = file.strip_suffix(".toml").filter(|stem| !stem.starts_with('.')) {
                found.push(("theme", theme.to_lowercase()));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// [`offered`], for an installed package, whose directory is a link to its version.
fn offered_by(directory: &Path) -> Vec<(&'static str, String)> {
    offered(&std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf()))
}

/// The directories inside `directory` a loader reads, or none when it is not there.
fn subdirectories(directory: &Path) -> Result<Vec<PathBuf>, String> {
    match muster_adapters::directory::directories(directory) {
        Ok(found) => Ok(found),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("{} could not be read: {error}", directory.display())),
    }
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}
