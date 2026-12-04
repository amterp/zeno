//! Installed packages on disk: each commit exported whole beside the others, validated, and put
//! in use by renaming one link (`muster_core::packages` describes the layout).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use muster_adapters::contained::{self, Entry, Rules};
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
        self.root.join(name)
    }

    fn versions(&self, name: &str) -> PathBuf {
        self.root.join(".versions").join(name)
    }

    fn repo_path(&self, name: &str) -> PathBuf {
        self.root.join(".repos").join(format!("{name}.git"))
    }

    fn staging(&self) -> PathBuf {
        self.root.join(".staging")
    }

    pub(crate) fn repo(&self, name: &str, prompts: Prompts) -> Result<Repo, String> {
        Repo::open(&self.repo_path(name), prompts)
    }

    /// A repository to fetch into before the package's name is known, which [`Store::adopt`]
    /// then gives that name.
    pub(crate) fn scratch_repo(&self, prompts: Prompts) -> Result<Repo, String> {
        let path = self.staging().join(format!("repo.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Repo::open(&path, prompts)
    }

    pub(crate) fn adopt(&self, repo: &Repo, name: &str, prompts: Prompts) -> Result<Repo, String> {
        let to = self.repo_path(name);
        let _ = std::fs::remove_dir_all(&to);
        make_parent(&to)?;
        std::fs::rename(repo.path(), &to).map_err(|error| {
            format!("could not keep the fetched history at {}: {error}", to.display())
        })?;
        Repo::open(&to, prompts)
    }

    /// The package installed as `name`, if an install put one there.
    pub(crate) fn installed(&self, name: &str) -> Option<Installed> {
        packages::installed(&self.root).into_iter().find(|package| package.record.name == name)
    }

    pub(crate) fn all_installed(&self) -> Vec<Installed> {
        packages::installed(&self.root)
    }

    /// Exports `commit` from `repo` and reads it without putting it in use: the manifest and
    /// contents a person is about to add, or why it cannot be added.
    pub(crate) fn inspect(
        &self,
        repo: &Repo,
        commit: &str,
    ) -> Result<(Manifest, Contents), String> {
        let staged = self.export(repo, commit)?;
        let read = validate(&staged.0);
        drop(staged);
        read
    }

    /// Exports `commit` from `repo`, validates it, and puts it in use as `name`. Refused, it
    /// leaves whatever was in use as it was.
    pub(crate) fn install(
        &self,
        repo: &Repo,
        name: &str,
        source: &str,
        commit: &str,
    ) -> Result<(Manifest, Contents), String> {
        let link = self.link(name);
        if link.exists() && !link.is_symlink() {
            return Err(format!(
                "{} is a directory no install made, so nothing was put there. Move it aside to \
                 install the package",
                link.display()
            ));
        }
        let staged = self.export(repo, commit)?;
        let record = Record { name: name.into(), source: source.into(), commit: commit.into() };
        std::fs::write(staged.0.join(RECORD), record.to_toml())
            .map_err(|error| format!("could not write the package's record: {error}"))?;
        let read = validate(&staged.0)?;
        let version = self.versions(name).join(commit);
        let in_use = std::fs::read_link(&link).ok().map(|target| self.root.join(target));
        if in_use.as_deref() != Some(version.as_path()) {
            let _ = std::fs::remove_dir_all(&version);
            make_parent(&version)?;
            std::fs::rename(&staged.0, &version).map_err(|error| {
                format!("could not move the export to {}: {error}", version.display())
            })?;
            let fresh = self.staging().join(format!("{name}.link.{}", std::process::id()));
            let _ = std::fs::remove_file(&fresh);
            let target = Path::new(".versions").join(name).join(commit);
            std::os::unix::fs::symlink(&target, &fresh)
                .and_then(|()| std::fs::rename(&fresh, &link))
                .map_err(|error| {
                    let _ = std::fs::remove_file(&fresh);
                    format!("could not put the new version in use at {}: {error}", link.display())
                })?;
        }
        self.prune(name, commit);
        Ok(read)
    }

    /// Removes every version of `name` but `keep`, once `keep` is the one in use.
    fn prune(&self, name: &str, keep: &str) {
        let Ok(found) = std::fs::read_dir(self.versions(name)) else { return };
        for entry in found.flatten() {
            if entry.file_name() != keep {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Removes the package installed as `name`, its versions and its fetched history. Says
    /// whether there was anything to remove.
    pub(crate) fn remove(&self, name: &str) -> Result<bool, String> {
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

    fn export(&self, repo: &Repo, commit: &str) -> Result<Staged, String> {
        let archive = repo.archive(commit)?;
        let staged =
            Staged(self.staging().join(format!("{}.{}", std::process::id(), short_nanos())));
        std::fs::create_dir_all(&staged.0)
            .map_err(|error| format!("could not make {}: {error}", staged.0.display()))?;
        tar::Archive::new(archive.as_slice())
            .unpack(&staged.0)
            .map_err(|error| format!("could not unpack commit {commit}: {error}"))?;
        Ok(staged)
    }
}

/// An export not yet in use, removed if it never is.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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

/// Reads an exported package as every loader would before it replaces what they load: its
/// manifest, every harness directory, plugin and theme, and every link kept inside it. The
/// plugins are read, never run, so updating a package executes nothing it brought.
pub(crate) fn validate(directory: &Path) -> Result<(Manifest, Contents), String> {
    let manifest = Manifest::read(directory)?;
    let entries = contained::gather(directory, &RULES)?;
    let mut contents = digests(&entries);

    for harness in subdirectories(&directory.join(HARNESSES))? {
        muster_detect::read_harness_directory(&harness)
            .map_err(|problem| format!("{}: {problem}", relative(directory, &harness)))?;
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
    Ok((manifest, contents))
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
