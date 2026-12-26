//! Every agent Zeno can recognise: Zeno's own manifests (compiled in, or in the harness
//! directories it ships), the app's, harness directories synced from the machine an app runs on,
//! a person's harness directories, and a person's overrides, layered in that order.
//!
//! Ported from herdr v0.8.0 `src/detect/manifest.rs` (the loader) and `src/detect/mod.rs` (the
//! agent names; Apache-2.0), and changed: herdr's agents are a compiled enum with a name table
//! beside it, and its layers are bundled, a remote catalog cache and an override directory.
//! Here an agent is its manifest and answers to the manifest's id and aliases, and the middle
//! layer is whatever the app sent at connect.
//!
//! So an agent with no manifest is not an agent. herdr also recognised `omp` and `mastracode`,
//! whose states its own plugins reported over hook authority, which Zeno does not port.
//! Recognised here with no rules, they would read idle while they worked, so they stay
//! unknown; a manifest in the override directory names them for whoever wants the name shown.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeno_adapters::catalog::BUNDLED;
use zeno_adapters::directory::{self, AdapterFile};
use zeno_adapters::wake_socket::WakeSocketSpec;

use crate::manifest::{ENGINE_VERSION, Explanation, Manifest, Pass, Server};
use crate::{Agent, Detection, Input, Prompt, State};

mod extends;

pub use extends::{Derived, Written};

/// Where a manifest in use came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    BuiltIn,
    /// A harness directory Zeno ships, by its path.
    Shipped(PathBuf),
    /// Sent by the app, under the name it gave.
    App(String),
    /// A harness directory of an installed package, by its path, with the package and commit it
    /// came from: `widgets@0123456789ab`.
    Package {
        package: String,
        path: PathBuf,
    },
    /// A person's harness directory synced from the machine an app runs on, by its path here.
    Synced(PathBuf),
    /// A person's harness directory, by its path.
    Directory(PathBuf),
    Override(PathBuf),
}

impl Source {
    fn rank(&self) -> u8 {
        match self {
            Source::BuiltIn | Source::Shipped(_) => 0,
            Source::App(_) => 1,
            Source::Package { .. } => 2,
            Source::Synced(_) => 3,
            Source::Directory(_) => 4,
            Source::Override(_) => 5,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::BuiltIn => f.write_str("the built-in manifest"),
            Source::Shipped(path) => write!(f, "Zeno's harness directory {}", path.display()),
            Source::App(name) => write!(f, "the app's manifest {name}"),
            Source::Package { package, path } => {
                write!(f, "the harness directory {} of the package {package}", path.display())
            }
            Source::Synced(path) => write!(f, "the synced harness directory {}", path.display()),
            Source::Directory(path) => write!(f, "the harness directory {}", path.display()),
            Source::Override(path) => write!(f, "the override {}", path.display()),
        }
    }
}

/// A manifest that was offered and not used, or a harness directory used with a problem worth
/// saying, worded to be logged as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub source: Source,
    pub problem: String,
    /// Whether what `source` offered is in use all the same: a harness directory whose
    /// `adapter.toml` has keys this Zeno does not read.
    pub loaded: bool,
    /// What puts it right, when that is one thing to do rather than the source's usual advice.
    pub remedy: Option<String>,
}

impl Warning {
    fn ignored(source: Source, problem: String) -> Warning {
        Warning { source, problem, loaded: false, remedy: None }
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.loaded {
            return write!(f, "Loaded {} with a warning: {}.", self.source, self.problem);
        }
        write!(f, "Ignored {}: {}. ", self.source, self.problem)?;
        if let Some(remedy) = &self.remedy {
            return f.write_str(remedy);
        }
        match &self.source {
            Source::Override(_) => f.write_str(
                "That agent is detected by the manifest it had before, if any. Correct or \
                 remove the file; the directory is read again whenever the manifests are.",
            ),
            Source::Directory(_) => f.write_str(
                "That agent is detected by the manifest it had before, if any, and keeps the \
                 adapter it had. Correct or remove the directory; the harness directories are \
                 read again whenever the manifests are.",
            ),
            Source::Package { .. } => f.write_str(
                "That agent is detected by the manifest it had before, if any, and keeps the \
                 adapter it had. `zeno pkg update` installs a newer commit of the package, \
                 and `zeno pkg remove` takes it away, on the machine whose app installed it.",
            ),
            Source::Synced(_) => f.write_str(
                "That agent is detected by the manifest it had before, if any, and keeps the \
                 adapter it had. Correct the directory in ~/.zeno/harnesses/ on the machine \
                 whose app synced it; it is synced again whenever that app connects or saves its \
                 config file.",
            ),
            Source::Shipped(_) => f.write_str(
                "Zeno's own copy of that harness is damaged or from another version. \
                 Reinstalling Zeno puts it right.",
            ),
            Source::App(_) => f.write_str(
                "That agent is detected by the manifest the daemon already had. An app and \
                 daemon from the same release always agree, so this is a version skew.",
            ),
            Source::BuiltIn => f.write_str("This is a bug in Zeno's build."),
        }
    }
}

/// One agent a [`Manifests`] recognises, as `zeno harness list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub agent: Agent,
    pub source: Source,
    pub version: Option<String>,
    /// The detection engine the manifest says it needs, when it says.
    pub min_engine: Option<u32>,
    pub aliases: Vec<String>,
    /// The manifests for the same agent this one is in use over, lowest layer first.
    pub shadowed: Vec<Source>,
    /// What a person calls the adapter the agent's harness has, when it has one, and the
    /// harness directory it is in.
    pub adapter: Option<(String, PathBuf)>,
    /// The harness its manifest extends, when it extends one.
    pub extends: Option<String>,
}

#[derive(Debug, Clone)]
struct Entry {
    agent: Agent,
    manifest: Manifest,
    source: Source,
    /// The manifest as written, which is what decides whether two loads differ for an agent;
    /// for one that extends another, as resolved over its base.
    text: Arc<str>,
    /// What this entry replaced, lowest layer first.
    shadowed: Vec<Source>,
    /// The harnesses its manifest extends, nearest first.
    bases: Vec<Agent>,
}

/// A manifest offered for an agent by one layer, before the layers are resolved into the one in
/// use.
#[derive(Debug, Clone)]
struct Candidate {
    written: Written,
    source: Source,
    text: Arc<str>,
    /// The adapter its harness directory holds, when it is in one that has one.
    adapter: Option<DirectoryAdapter>,
}

/// An adapter a harness directory holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryAdapter {
    pub adapter: AdapterFile,
    pub directory: PathBuf,
    /// The layer its harness directory came from: whether a person put it on this machine,
    /// Zeno shipped it, a package brought it or another machine's app synced it.
    pub source: Source,
}

impl DirectoryAdapter {
    /// What a person calls it: "OpenCode".
    pub fn name(&self) -> &str {
        &self.adapter.name
    }

    /// The session's wake socket, for a harness that has one.
    pub fn wake_socket(&self) -> Option<&WakeSocketSpec> {
        self.adapter.wake_socket.as_ref()
    }
}

/// Where [`Manifests::load`] reads from, each layer optional.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sources<'a> {
    /// The harness directories Zeno ships (`<extras>/harnesses/`).
    pub shipped: Option<&'a Path>,
    /// Manifests the app sent, each under the name it gave.
    pub app: &'a [(String, String)],
    /// The harness directories of installed packages, lowest first: those synced from the
    /// machine an app runs on, then this machine's own.
    pub packages: &'a [PackageHarnesses],
    /// Harness directories synced from the machine an app runs on (`~/.zeno/synced/harnesses/`).
    pub synced: Option<&'a Path>,
    /// A person's harness directories (`~/.zeno/harnesses/`).
    pub harnesses: Option<&'a Path>,
    /// A person's manifest overrides (`~/.zeno/agent-detection/`).
    pub overrides: Option<&'a Path>,
}

/// Where one installed package keeps its harness directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageHarnesses {
    /// The package and its commit, `widgets@0123456789ab`.
    pub package: String,
    /// Its `harnesses/` directory.
    pub directory: PathBuf,
    /// The ids `[packages.<name>] replaces` lets it take from Zeno's own harnesses.
    pub replaces: Vec<String>,
}

impl PackageHarnesses {
    fn name(&self) -> &str {
        self.package.split_once('@').map_or(&self.package, |(name, _)| name)
    }

    /// How config.toml spells the package's block, as `zeno_core::packages::block` does: a
    /// name with a namespace is a TOML key only in quotes.
    fn block(&self) -> String {
        let name = self.name();
        if name.contains('/') {
            format!("[packages.\"{name}\"]")
        } else {
            format!("[packages.{name}]")
        }
    }
}

/// Why a package's harness may not be used, and what to add to config.toml so that it is, when
/// it takes an id or alias one of Zeno's own
/// harnesses has and the package's `replaces` does not list that harness's id. A package may add harnesses
/// freely, but replacing Zeno's own changes how every agent of that harness is detected,
/// installed and woken, so the person has to have said so.
fn unlisted_replacement(
    written: &Written,
    own: &HashMap<String, String>,
    package: &PackageHarnesses,
) -> Option<(String, String)> {
    let names = std::iter::once(written.id()).chain(written.aliases().iter().map(String::as_str));
    let mut taken: Vec<&str> = names
        .filter_map(|name| own.get(&lookup_name(name)).map(String::as_str))
        .filter(|id| !package.replaces.iter().any(|listed| lookup_name(listed) == lookup_name(id)))
        .collect();
    taken.sort_unstable();
    taken.dedup();
    if taken.is_empty() {
        return None;
    }
    let listed = taken.iter().map(|name| format!("\"{name}\"")).collect::<Vec<_>>().join(", ");
    let problem = format!(
        "it replaces Zeno's own harness {}, which a package may do only when config.toml lists \
         that harness in the package's `replaces`",
        taken.join(", ")
    );
    let remedy = format!(
        "To use it, add `replaces = [{listed}]` to {} in config.toml, then run `zeno pkg \
         fetch`.",
        package.block()
    );
    Some((problem, remedy))
}

/// A harness directory as the loader reads it.
#[derive(Debug, Clone)]
pub struct HarnessDirectory {
    pub manifest: Written,
    pub text: String,
    pub adapter: Option<AdapterFile>,
    /// Keys its `adapter.toml` has that this Zeno does not read.
    pub unknown_keys: Vec<String>,
    /// Why its `adapter.toml` was dropped while its manifest stayed loaded, if it failed to load.
    pub adapter_problem: Option<String>,
}

/// The agents a daemon recognises, and the rules for each.
#[derive(Debug, Clone)]
pub struct Manifests {
    entries: Vec<Entry>,
    /// Every name an agent answers to, normalized, to its entry.
    names: HashMap<String, usize>,
    /// Each entry's script paths, split into normalized components.
    script_paths: Vec<(Vec<String>, usize)>,
    /// The adapter each agent's harness directory holds, by agent id: a person's directory over
    /// a synced one, and a synced one over Zeno's.
    adapters: HashMap<String, DirectoryAdapter>,
    /// Every id a layer offered a manifest for, used or not: what a variant's `extends` is
    /// matched against.
    offered: Vec<String>,
}

impl Manifests {
    /// The manifests compiled into this crate.
    pub fn built_in() -> Manifests {
        let entries: Vec<Entry> = BUNDLED
            .iter()
            .map(|harness| {
                let (file, text) = (harness.manifest_file, harness.manifest);
                // The manifests are fixed at build time and a test parses every one, so a
                // failure here is this crate's own bug, not an input to handle.
                let manifest = Manifest::parse(text)
                    .unwrap_or_else(|error| panic!("built-in manifest {file} is invalid: {error}"));
                assert_eq!(manifest.id(), harness.id, "catalog ID for {file}");
                Entry {
                    agent: Agent::new(harness.id),
                    manifest,
                    source: Source::BuiltIn,
                    text: Arc::from(text),
                    shadowed: Vec::new(),
                    bases: Vec::new(),
                }
            })
            .collect();
        let offered: Vec<String> =
            entries.iter().map(|entry| entry.agent.id().to_string()).collect();
        Manifests::indexed(entries, HashMap::new(), offered)
    }

    /// The built-in manifests as the lowest layer of candidates.
    fn built_in_candidates() -> Vec<Candidate> {
        Manifests::built_in()
            .entries
            .into_iter()
            .map(|entry| Candidate {
                written: Written::Plain(Box::new(entry.manifest)),
                source: entry.source,
                text: entry.text,
                adapter: None,
            })
            .collect()
    }

    /// The manifests compiled into this crate as written, by file name: what an app built
    /// against it sends a daemon, which may be older than the app.
    pub fn built_in_sources() -> impl Iterator<Item = (&'static str, &'static str)> {
        BUNDLED.iter().map(|harness| (harness.manifest_file, harness.manifest))
    }

    /// The manifests compiled in and those in the harness directories Zeno ships: what a
    /// daemon detects with before anything else is read.
    pub fn shipped(dir: &Path) -> (Manifests, Vec<Warning>) {
        Manifests::load(&Sources { shipped: Some(dir), ..Sources::default() })
    }

    /// The manifest of each harness directory under `dir` that loads, by agent id: what an app
    /// sends a daemon that may be older than it, beside [`Manifests::built_in_sources`].
    pub fn shipped_sources(dir: &Path) -> Vec<(String, String)> {
        directory::directories(dir)
            .unwrap_or_default()
            .iter()
            .filter_map(|path| read_harness_directory(path).ok())
            // An app's manifest cannot name a base, so a variant is left to the directory itself.
            .filter(|harness| harness.manifest.extends().is_none())
            .map(|harness| (harness.manifest.id().to_string(), harness.text))
            .collect()
    }

    /// Every layer in [`Sources`], lowest first, each manifest replacing the one with its id
    /// from a lower layer. A missing directory is nothing from that layer, and one directory or
    /// file that cannot be used is a warning that leaves the rest loading.
    pub fn load(sources: &Sources<'_>) -> (Manifests, Vec<Warning>) {
        Manifests::loading(sources, None, None)
    }

    /// [`Manifests::load`], with `draft`, a manifest a person is writing, read as though it
    /// were saved in the overrides directory under its own file name, in place of any file there
    /// by that name: so it is ordered among the other overrides as it would be once saved.
    pub fn load_with_draft(sources: &Sources<'_>, draft: Draft<'_>) -> (Manifests, Vec<Warning>) {
        Manifests::loading(sources, Some(draft), None)
    }

    /// [`Manifests::load`], with `harness`, the directory at `path`, read as though it were
    /// among a person's harness directories under its own name, in place of any directory there
    /// by that name: what a daemon would make of it once it is put there.
    pub fn load_with_directory(
        sources: &Sources<'_>,
        path: &Path,
        harness: HarnessDirectory,
    ) -> (Manifests, Vec<Warning>) {
        Manifests::loading(sources, None, Some((path, harness)))
    }

    /// The pane's machine's manifests carried in a capture, with `draft` laid over them, without
    /// reading this machine's local harness directories or overrides.
    pub fn with_pane_manifests_and_draft(
        pane_manifests: &[(&str, &str)],
        draft: Draft<'_>,
    ) -> Manifests {
        let mut candidates = Manifests::built_in_candidates();
        for &(label, text) in pane_manifests {
            if let Ok(written) = Written::parse(text) {
                candidates.push(candidate(written, Source::App(label.to_string()), text));
            }
        }
        candidates.push(candidate(
            draft.manifest,
            Source::Override(draft.path.to_path_buf()),
            draft.text,
        ));
        let mut warnings = Vec::new();
        let (entries, adapters, offered) = resolve(candidates, &mut warnings);
        Manifests::indexed(entries, adapters, offered)
    }

    fn loading(
        sources: &Sources<'_>,
        mut draft: Option<Draft<'_>>,
        directory: Option<(&Path, HarnessDirectory)>,
    ) -> (Manifests, Vec<Warning>) {
        let mut candidates = Manifests::built_in_candidates();
        let mut warnings = Vec::new();

        if let Some(root) = sources.shipped {
            load_directories(Some(root), &Source::Shipped, &mut candidates, &mut warnings, None);
        }

        for (name, text) in sources.app {
            let source = Source::App(name.clone());
            match app_manifest(text, &candidates) {
                Ok(manifest) => {
                    candidates.push(candidate(Written::Plain(Box::new(manifest)), source, text));
                }
                Err(problem) => warnings.push(Warning::ignored(source, problem)),
            }
        }

        // Zeno's own harnesses, which a package takes over only where the person said so.
        let own: HashMap<String, String> = candidates
            .iter()
            .flat_map(|candidate| {
                let id = candidate.written.id();
                std::iter::once(id)
                    .chain(candidate.written.aliases().iter().map(String::as_str))
                    .map(move |name| (lookup_name(name), id.to_string()))
            })
            .collect();
        for package in sources.packages {
            let source = |path| Source::Package { package: package.package.clone(), path };
            let mut found = Vec::new();
            load_directories(Some(&package.directory), &source, &mut found, &mut warnings, None);
            for candidate in found {
                match unlisted_replacement(&candidate.written, &own, package) {
                    Some((problem, remedy)) => warnings.push(Warning {
                        remedy: Some(remedy),
                        ..Warning::ignored(candidate.source, problem)
                    }),
                    None => candidates.push(candidate),
                }
            }
        }

        if let Some(root) = sources.synced {
            load_directories(Some(root), &Source::Synced, &mut candidates, &mut warnings, None);
        }

        if sources.harnesses.is_some() || directory.is_some() {
            let root = sources.harnesses;
            load_directories(root, &Source::Directory, &mut candidates, &mut warnings, directory);
        }

        let overrides = sources.overrides;
        let mut files = overrides.map(|dir| override_files(dir, &mut warnings)).unwrap_or_default();
        let draft_at = overrides
            .zip(draft.as_ref().and_then(|draft| draft.path.file_name()))
            .map(|(dir, name)| dir.join(name));
        if let Some(at) = draft_at.as_ref().filter(|at| !files.contains(at)) {
            files.push(at.clone());
            files.sort();
        }
        for path in files {
            if Some(&path) == draft_at.as_ref()
                && let Some(Draft { manifest, text, path }) = draft.take()
            {
                candidates.push(candidate(manifest, Source::Override(path.to_path_buf()), text));
                continue;
            }
            match read_override(&path) {
                Ok((manifest, text)) => {
                    candidates.push(candidate(manifest, Source::Override(path), &text));
                }
                Err(problem) => {
                    warnings.push(Warning::ignored(Source::Override(path), problem));
                }
            }
        }
        if let Some(Draft { manifest, text, path }) = draft {
            candidates.push(candidate(manifest, Source::Override(path.to_path_buf()), text));
        }
        let (entries, adapters, offered) = resolve(candidates, &mut warnings);
        (Manifests::indexed(entries, adapters, offered), warnings)
    }

    fn indexed(
        entries: Vec<Entry>,
        adapters: HashMap<String, DirectoryAdapter>,
        offered: Vec<String>,
    ) -> Manifests {
        let mut by_rank: Vec<usize> = (0..entries.len()).collect();
        // A name two manifests both claim goes to the one from the higher layer.
        by_rank.sort_by_key(|&index| std::cmp::Reverse(entries[index].source.rank()));
        let mut names = HashMap::new();
        let mut script_paths = Vec::new();
        for index in by_rank {
            let manifest = &entries[index].manifest;
            for name in
                std::iter::once(manifest.id()).chain(manifest.aliases().iter().map(String::as_str))
            {
                names.entry(lookup_name(name)).or_insert(index);
            }
            for path in manifest.script_paths() {
                script_paths.push((path_components(path), index));
            }
        }
        Manifests { entries, names, script_paths, adapters, offered }
    }

    /// Every agent, in no particular order.
    pub fn agents(&self) -> impl Iterator<Item = &Agent> {
        self.entries.iter().map(|entry| &entry.agent)
    }

    /// Every agent with where its manifest in use came from, by id.
    pub fn listing(&self) -> Vec<Listed> {
        let mut listed: Vec<Listed> = self
            .entries
            .iter()
            .map(|entry| Listed {
                agent: entry.agent.clone(),
                source: entry.source.clone(),
                version: entry.manifest.version().map(ToString::to_string),
                min_engine: Manifest::required_engine(&entry.text),
                aliases: entry.manifest.aliases().to_vec(),
                shadowed: entry.shadowed.clone(),
                adapter: self
                    .adapter_for(entry.agent.id())
                    .map(|adapter| (adapter.name().to_string(), adapter.directory.clone())),
                extends: entry.bases.first().map(|base| base.id().to_string()),
            })
            .collect();
        listed.sort_by(|a, b| a.agent.id().cmp(b.agent.id()));
        listed
    }

    /// The agents whose manifest in use differs from the one `before` used: added, removed, or
    /// written differently. A pane running any other agent is detected exactly as it was, so
    /// only these need their detection started over when the manifests are reloaded.
    ///
    /// Also every agent that gained or lost a name to another, and, when the script paths are
    /// tried in a different order, every agent with one. Which manifest a shared alias reaches, and which of two
    /// overlapping script paths matches first, depend on the layer each manifest came from, so an
    /// override saved with the very text it replaces can move either from one agent to another
    /// without any agent's text changing, and a pane identified by it is then running a different
    /// agent. Any change of order counts, since one path can match inside another's and a path that
    /// moves past others can take a match from an agent whose own paths stayed where they were. It
    /// may reset a pane whose identity did not change, which costs it a fresh read of its state
    /// and nothing more.
    pub fn changed_since(&self, before: &Manifests) -> Vec<Agent> {
        let mut changed: Vec<Agent> = self
            .entries
            .iter()
            .filter(|entry| before.entry(&entry.agent).is_none_or(|old| old.text != entry.text))
            .map(|entry| entry.agent.clone())
            .collect();
        changed.extend(
            before
                .entries
                .iter()
                .filter(|old| self.entry(&old.agent).is_none())
                .map(|old| old.agent.clone()),
        );
        let (owners_now, owners_before) = (self.name_owners(), before.name_owners());
        for name in owners_now.keys().chain(owners_before.keys()) {
            let (now, then) = (owners_now.get(name), owners_before.get(name));
            if now != then {
                changed.extend(now.into_iter().chain(then).map(|agent| Agent::new(agent)));
            }
        }
        let (order_now, order_before) = (self.script_order(), before.script_order());
        if order_now != order_before {
            let owners = order_now.iter().chain(&order_before).map(|(_, agent)| Agent::new(agent));
            changed.extend(owners);
        }
        // A variant's text is resolved over its base's, so it changes with it already; said
        // here as well, so a variant never depends on that.
        let dependents: Vec<Agent> = self
            .entries
            .iter()
            .filter(|entry| entry.bases.iter().any(|base| changed.contains(base)))
            .map(|entry| entry.agent.clone())
            .collect();
        changed.extend(dependents);
        changed.sort_by(|a, b| a.id().cmp(b.id()));
        changed.dedup();
        changed
    }

    /// Which agent each name reaches, by the agent's id.
    fn name_owners(&self) -> HashMap<&str, &str> {
        self.names
            .iter()
            .map(|(name, &index)| (name.as_str(), self.entries[index].agent.id()))
            .collect()
    }

    /// The script paths in the order `agent_for_script_path` tries them, each with its agent's id.
    fn script_order(&self) -> Vec<(&[String], &str)> {
        self.script_paths
            .iter()
            .map(|(path, index)| (path.as_slice(), self.entries[*index].agent.id()))
            .collect()
    }

    /// The adapter the harness with id `agent` has: the one its harness directory holds, a
    /// person's over Zeno's. None for a harness with no adapter, whose agents are read off their
    /// screens alone.
    ///
    /// A harness whose manifest extends another's runs that harness's hooks, so with no adapter
    /// of its own it has the nearest base's.
    pub fn adapter_for(&self, agent: &str) -> Option<&DirectoryAdapter> {
        let own = |id: &str| self.adapters.get(id);
        own(agent).or_else(|| {
            let entry = self.entries.iter().find(|entry| entry.agent.id() == agent)?;
            entry.bases.iter().find_map(|base| own(base.id()))
        })
    }

    /// The harnesses the agent's manifest extends, nearest first.
    pub fn bases(&self, agent: &Agent) -> &[Agent] {
        self.entry(agent).map_or(&[], |entry| &entry.bases)
    }

    /// The `[harness.<name>]` table names that apply to `agent`, in resolution order:
    /// the agent's own id and aliases, then each harness it extends (nearest first),
    /// each as its id followed by its aliases.
    pub fn harness_chain(&self, agent: &Agent) -> Vec<String> {
        let mut names = Vec::new();
        let mut push = |name: &str| {
            let key = lookup_name(name);
            if !names.contains(&key) {
                names.push(key);
            }
        };
        let Some(entry) = self.entry(agent) else {
            push(agent.id());
            return names;
        };
        push(entry.manifest.id());
        for alias in entry.manifest.aliases() {
            push(alias);
        }
        for base in &entry.bases {
            if let Some(base_entry) = self.entry(base) {
                push(base_entry.manifest.id());
                for alias in base_entry.manifest.aliases() {
                    push(alias);
                }
            } else {
                push(base.id());
            }
        }
        names
    }

    /// Whether `named`, the agent a report names, is `agent` or a harness its manifest extends:
    /// a variant runs its base's hooks, which report under the base's name.
    /// The ids come first: a base's id is its name, even where another manifest has it as an
    /// alias.
    pub fn speaks_for(&self, agent: &Agent, named: &str) -> bool {
        let bases = self.bases(agent);
        let lineage = |found: &Agent| found == agent || bases.contains(found);
        let exact = Agent::new(named);
        if self.entry(&exact).is_some() {
            return lineage(&exact);
        }
        let wanted = lookup_name(named);
        if std::iter::once(agent).chain(bases).any(|own| lookup_name(own.id()) == wanted) {
            return true;
        }
        self.agent_named(named).is_some_and(|found| lineage(&found))
    }

    /// `written`, a manifest read from one file or directory, as it would be in use beside these
    /// manifests: its own when it extends none, else laid over the manifest in use here for its
    /// base, with the harnesses it then builds on, nearest first; or why it cannot be.
    pub fn resolve_written(&self, written: &Written) -> Result<(Manifest, Vec<Agent>), String> {
        let derived = match written {
            Written::Plain(manifest) => return Ok(((**manifest).clone(), Vec::new())),
            Written::Derived(derived) => derived,
        };
        let named = derived.base();
        let id = base_named(named, self.offered.iter().map(String::as_str))?;
        let base = self.entries.iter().find(|entry| entry.agent.id() == id).ok_or_else(|| {
            format!("it extends {named}, and no manifest for {named} could be used")
        })?;
        let chain = [derived.id().to_string()];
        if base.agent.id() == derived.id() {
            return Err(format!("it extends {named}, which extends it in turn"));
        }
        let (manifest, _, bases) = over(derived, Some(base.clone()), None, &chain)?;
        Ok((manifest, bases))
    }

    /// The agent whose manifest in use a variant saying `extends = named` is laid over: named by
    /// its id, as `extends` names a base, never by an alias. None when no manifest for it is in
    /// use, or `named` could mean more than one.
    pub fn extended(&self, named: &str) -> Option<Agent> {
        let id = base_named(named, self.offered.iter().map(String::as_str)).ok()?;
        self.entries.iter().find(|entry| entry.agent.id() == id).map(|entry| entry.agent.clone())
    }

    /// Every agent whose harness has an adapter, with it, by id.
    pub fn adapters(&self) -> Vec<(&str, &DirectoryAdapter)> {
        let mut found: Vec<(&str, &DirectoryAdapter)> =
            self.adapters.iter().map(|(id, found)| (id.as_str(), found)).collect();
        found.sort_by_key(|(id, _)| *id);
        found
    }

    /// Where the manifest in use for an agent came from.
    pub fn source(&self, agent: &Agent) -> Option<&Source> {
        self.entry(agent).map(|entry| &entry.source)
    }

    /// The agent a name - an executable, an alias, a `ZENO_AGENT` value - means, ignoring
    /// case, surrounding space and an executable or script suffix.
    pub fn agent_named(&self, name: &str) -> Option<Agent> {
        self.names.get(&lookup_name(name)).map(|&index| self.entries[index].agent.clone())
    }

    /// The agent whose package a script path lies inside.
    pub fn agent_for_script_path(&self, path: &str) -> Option<Agent> {
        let components = path_components(path);
        self.script_paths
            .iter()
            .find(|(wanted, _)| {
                !wanted.is_empty()
                    && components.windows(wanted.len()).any(|window| window == wanted)
            })
            .map(|&(_, index)| self.entries[index].agent.clone())
    }

    /// Whether `program`, the basename of a process's argv[0], is a name the agent runs its own
    /// binary under for work that is not a session.
    pub fn is_own_process(&self, agent: &Agent, program: &str) -> bool {
        let program = lookup_name(program);
        self.entry(agent).is_some_and(|entry| {
            entry.manifest.own_processes().iter().any(|name| lookup_name(name) == program)
        })
    }

    /// Whether `argument`, the first a process named for `agent` was started with, says the process
    /// is one of the harness's own rather than a session.
    pub fn is_own_argument(&self, agent: &Agent, argument: &str) -> bool {
        self.own_arguments(agent).any(|own| own == argument)
    }

    /// The `own_arguments` of `agent` and of every harness it extends: a variant that lists its own
    /// still runs its base's binary, which still starts the base's helpers.
    fn own_arguments<'a>(&'a self, agent: &'a Agent) -> impl Iterator<Item = &'a String> {
        std::iter::once(agent)
            .chain(self.bases(agent))
            .filter_map(|agent| self.entry(agent))
            .flat_map(|entry| entry.manifest.own_arguments())
    }

    /// `command`, recorded as what resumes `session` of `agent`, less the argument that starts one
    /// of the harness's own processes instead, and that argument; None when it holds none.
    pub fn resume_without_own_argument(
        &self,
        agent: &Agent,
        session: &str,
        command: &[String],
    ) -> Option<(Vec<String>, String)> {
        let own: Vec<String> = self.own_arguments(agent).cloned().collect();
        self.entry(agent)?.manifest.resume_without_own_argument(session, command, &own)
    }

    /// How `agent`'s binary looks when it serves sessions other than its own, if it does.
    pub fn server(&self, agent: &Agent) -> Option<&Server> {
        self.entry(agent)?.manifest.server()
    }

    /// An agent's verdict on its pane. No agent is unknown; an agent whose manifest has gone
    /// since it was identified is idle, as a known agent with no matching rule is.
    pub fn detect(&self, agent: Option<&Agent>, input: Input<'_>) -> Detection {
        let Some(agent) = agent else {
            return Detection::unknown();
        };
        match self.entry(agent) {
            Some(entry) => entry.manifest.evaluate(input),
            None => Detection::fallback(State::Idle),
        }
    }

    /// What detection publishes for the agent from `input`, and what of it was read
    /// ([`Manifest::read`]).
    pub fn read(&self, agent: Option<&Agent>, input: Input<'_>) -> (Detection, Pass) {
        match agent.and_then(|agent| self.entry(agent)) {
            Some(entry) => entry.manifest.read(input),
            None => (self.detect(agent, input), Pass::WithOsc),
        }
    }

    /// The agent's verdict on `screen` read alone, when it decides without the title or
    /// progress ([`Manifest::screen_alone_verdict`]).
    pub fn screen_alone_verdict(&self, agent: Option<&Agent>, screen: &str) -> Option<Detection> {
        self.entry(agent?)?.manifest.screen_alone_verdict(screen)
    }

    /// What the agent's manifest makes of `input`, rule by rule ([`Manifest::explain`]); none
    /// when the agent has no manifest.
    pub fn explain(&self, agent: &Agent, input: Input<'_>, typed: &str) -> Option<Explanation> {
        Some(self.entry(agent)?.manifest.explain(input, typed))
    }

    /// The agent's manifest as it was written, which is what to evaluate elsewhere to reach the
    /// same verdicts.
    pub fn text(&self, agent: &Agent) -> Option<&str> {
        Some(&self.entry(agent)?.text)
    }

    /// What the agent's prompt holds, when its screen is the agent at its prompt
    /// ([`Manifest::prompt`]); none when it is anything else, or the agent has no manifest.
    pub fn prompt(&self, agent: &Agent, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.entry(agent)?.manifest.prompt(input, typed)
    }

    /// The rows above the agent's prompt, when its screen is the agent idle at it
    /// ([`Manifest::above_prompt`]).
    pub(crate) fn above_prompt<'a>(&self, agent: &Agent, input: Input<'a>) -> Option<&'a str> {
        self.entry(agent)?.manifest.above_prompt(input)
    }

    /// What the prompt holds of an agent at work, when its screen is the agent working with its
    /// prompt showing ([`Manifest::prompt_at_work`]); none when it is anything else, or the
    /// agent has no manifest.
    pub fn prompt_at_work(&self, agent: &Agent, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.entry(agent)?.manifest.prompt_at_work(input, typed)
    }

    pub fn queues_while_compacting(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.queues_while_compacting())
    }

    pub fn prompt_while_compacting(
        &self,
        agent: &Agent,
        input: Input<'_>,
        typed: &str,
    ) -> Option<Prompt> {
        self.entry(agent)?.manifest.prompt_while_compacting(input, typed)
    }

    /// What the screen its rule `rule` decides shows over the agent's prompt, in words, when the
    /// agent's manifest says ([`Manifest::shows`]).
    pub fn shows(&self, agent: &Agent, rule: &str) -> Option<&str> {
        self.entry(agent)?.manifest.shows(rule)
    }

    /// Whether the agent's manifest can say its screen is it at its prompt.
    pub fn reads_prompt(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.reads_prompt())
    }

    pub fn image_paste(&self, agent: &Agent, screen: &str) -> bool {
        let input = Input { screen, ..Input::default() };
        self.entry(agent).is_some_and(|entry| {
            entry.manifest.image_paste()
                && (entry.manifest.prompt(input, screen).is_some()
                    || entry.manifest.prompt_at_work(input, screen).is_some())
        })
    }

    pub fn supports_image_paste(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.image_paste())
    }

    pub(crate) fn has_idle_rule(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.has_idle_rule())
    }

    pub(crate) fn defers_idle_while_working(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.defers_idle_while_working())
    }

    pub fn trusts_osc_7501(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.trusts_osc_7501())
    }

    pub fn has_session_resume(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.has_session_resume())
    }

    /// Whether the agent's manifest can read its prompt while it works.
    pub fn reads_prompt_at_work(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.reads_prompt_at_work())
    }

    /// The line that renames the agent's session to `name`, typed at its empty prompt; none
    /// when its manifest does not say how.
    pub fn session_rename(&self, agent: &Agent, name: &str) -> Option<String> {
        self.entry(agent)?.manifest.session_rename(name)
    }

    /// The line that compacts the agent's session, keeping `focus`; none when its manifest does
    /// not say how, and an error when it takes no focus and was given one.
    pub fn session_compact(
        &self,
        agent: &Agent,
        focus: Option<&str>,
    ) -> Option<Result<String, String>> {
        self.entry(agent)?.manifest.session_compact(focus)
    }

    /// The literal command prefix for a compaction that pastes its focus.
    pub fn compact_paste_prefix(&self, agent: &Agent) -> Option<&str> {
        self.entry(agent)?.manifest.compact_paste_prefix()
    }

    /// Whether the agent's compaction can be told what to keep. No for an agent with no manifest
    /// or none that compacts.
    pub fn compaction_takes_focus(&self, agent: &Agent) -> bool {
        matches!(self.session_compact(agent, Some("focus")), Some(Ok(_)))
    }

    /// Whether a job the agent started in the background starts its next turn when it ends, by
    /// its manifest. No for an agent with none.
    pub fn wakes_when_jobs_end(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.wakes_when_jobs_end())
    }

    /// The line that empties the agent's context and begins a new session, typed at its empty
    /// prompt; none when its manifest does not say how.
    pub fn session_clear(&self, agent: &Agent) -> Option<&str> {
        self.entry(agent)?.manifest.session_clear()
    }

    /// Whether the agent's manifest says how to compact its session from its prompt.
    pub fn compacts(&self, agent: &Agent) -> bool {
        self.entry(agent).is_some_and(|entry| entry.manifest.session_compact(None).is_some())
    }

    /// The command that starts the agent's session `session` again after a daemon restart,
    /// carrying what of `arguments` can be carried; none when its manifest does not say how.
    pub fn session_resume(
        &self,
        agent: &Agent,
        session: &str,
        arguments: &[String],
        named: Option<&str>,
    ) -> Option<crate::Resume> {
        self.entry(agent)?.manifest.session_resume(session, arguments, named)
    }

    fn entry(&self, agent: &Agent) -> Option<&Entry> {
        self.entries.iter().find(|entry| &entry.agent == agent)
    }
}

/// Every manifest this checkout ships, compiled in or in `extras/harnesses/`: what a daemon built
/// from it detects with before anything else is read.
#[cfg(test)]
pub(crate) fn shipped_in_checkout() -> Manifests {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
    let (manifests, warnings) = Manifests::shipped(&root);
    assert!(warnings.is_empty(), "{warnings:?}");
    manifests
}

/// A manifest a person is writing ([`Manifests::load_with_draft`]): parsed, its text, and the
/// file it was read from.
#[derive(Debug, Clone)]
pub struct Draft<'a> {
    pub manifest: Written,
    pub text: &'a str,
    pub path: &'a Path,
}

fn candidate(written: Written, source: Source, text: &str) -> Candidate {
    Candidate { written, source, text: Arc::from(text), adapter: None }
}

/// The manifest in use for each agent, from every layer's candidates, lowest layer first: the
/// highest candidate for an id that can be used, each id in the order it was first offered. A
/// candidate that extends another is laid over the manifest in use for its base, whichever layer
/// that came from, and one whose base cannot be found or used is a warning that leaves the
/// candidate below it in use. Also the adapter each agent's harness directory holds, a higher
/// layer's over a lower one's; a variant's only when it is the manifest in use, since one that is
/// not may never have been laid over its base at all.
///
/// Ids are settled one at a time, in that order, and a settled id is what a later id's variant
/// extends. One not yet settled is resolved where it is needed, along with the chain that needs
/// it, and is settled later on its own; so a base partway along a long chain is judged on its own
/// bases, never on the chain's. Two variants that extend each other are a cycle: the one settled
/// first takes its base's lower candidate, and the other, which would extend a manifest built on
/// it, is refused.
fn resolve(
    candidates: Vec<Candidate>,
    warnings: &mut Vec<Warning>,
) -> (Vec<Entry>, HashMap<String, DirectoryAdapter>, Vec<String>) {
    let mut ids: Vec<String> = Vec::new();
    let mut offered: HashMap<String, Vec<Candidate>> = HashMap::new();
    for candidate in candidates {
        let id = candidate.written.id().to_string();
        if !offered.contains_key(&id) {
            ids.push(id.clone());
        }
        offered.entry(id).or_default().push(candidate);
    }
    let mut resolver = Resolver {
        offered: &offered,
        settled: HashMap::new(),
        why_not: HashMap::new(),
        refused: HashMap::new(),
    };
    let mut refusals: HashMap<&str, Vec<(usize, String)>> = HashMap::new();
    for id in &ids {
        let outcome = resolver.resolve_id(id, &mut Vec::new());
        resolver.settle(id, outcome.entry, &outcome.refused);
        refusals.insert(id, outcome.refused);
    }
    // An id resolved on the way to another, before it was settled itself, may have been laid
    // over a candidate its own settling then refused. Lay every variant again over what was
    // settled, until nothing moves, so each extends the base that is published. A candidate
    // refused when its id is settled stays refused, so the candidates only ever dwindle and two
    // cycles cannot take turns: once none is refused anew, the rest settle within a chain's
    // length of passes.
    let passes = offered.values().map(Vec::len).sum::<usize>() + extends::MAX_CHAIN + 1;
    for _ in 0..passes {
        let mut moved = false;
        for id in &ids {
            let derived =
                |entry: &Option<Entry>| entry.as_ref().is_some_and(|e| !e.bases.is_empty());
            let refused = refusals.get(id.as_str()).is_some_and(|refused| !refused.is_empty());
            if !derived(&resolver.settled[id]) && !refused {
                continue;
            }
            let before = resolver.settled.remove(id).flatten();
            let outcome = resolver.resolve_id(id, &mut Vec::new());
            let same = |a: &Option<Entry>, b: &Option<Entry>| match (a, b) {
                (Some(a), Some(b)) => {
                    a.source == b.source && a.text == b.text && a.bases == b.bases
                }
                (None, None) => true,
                _ => false,
            };
            moved |= !same(&before, &outcome.entry);
            resolver.settle(id, outcome.entry, &outcome.refused);
            refusals.insert(id, outcome.refused);
        }
        if !moved {
            break;
        }
    }
    for id in &ids {
        for (at, problem) in refusals.remove(id.as_str()).unwrap_or_default() {
            warnings.push(Warning::ignored(offered[id][at].source.clone(), problem));
        }
    }
    let mut adapters = HashMap::new();
    for id in &ids {
        let in_use = resolver.settled[id].as_ref().map(|entry| &entry.source);
        for candidate in &offered[id] {
            // A variant not in use still lends its directory's adapter when it could be laid
            // over its base, as a plain manifest under an override does; one that could not
            // may never have been a harness at all.
            let usable = match &candidate.written {
                Written::Plain(_) => true,
                Written::Derived(derived) => {
                    in_use == Some(&candidate.source) || resolver.lays_over_settled(derived)
                }
            };
            if let Some(adapter) = candidate.adapter.as_ref().filter(|_| usable) {
                adapters.insert(id.clone(), adapter.clone());
            }
        }
    }
    let mut settled = resolver.settled;
    let entries = ids.iter().filter_map(|id| settled.remove(id).flatten()).collect();
    (entries, adapters, ids)
}

/// One id's resolution: the entry in use, if any candidate can be used, and why each candidate
/// above it, by its place among the id's candidates, could not be.
struct Resolved {
    entry: Option<Entry>,
    refused: Vec<(usize, String)>,
    /// Why no candidate could be used, when none could and one said.
    why: Option<String>,
}

/// [`resolve`]'s candidates by id, the ids settled so far, and why each settled id with no entry
/// in use has none.
struct Resolver<'a> {
    offered: &'a HashMap<String, Vec<Candidate>>,
    settled: HashMap<String, Option<Entry>>,
    why_not: HashMap<String, String>,
    /// Each candidate, by id and place, refused when its id was settled, with why.
    refused: HashMap<(String, usize), String>,
}

impl Resolver<'_> {
    fn settle(&mut self, id: &str, entry: Option<Entry>, refused: &[(usize, String)]) {
        for (at, problem) in refused {
            self.refused.entry((id.to_string(), *at)).or_insert_with(|| problem.clone());
        }
        match refused.first().filter(|_| entry.is_none()) {
            Some((_, why)) => self.why_not.insert(id.to_string(), why.clone()),
            None => self.why_not.remove(id),
        };
        self.settled.insert(id.to_string(), entry);
    }

    /// The entry in use for `id`: settled already, or resolved here with its bases. `chain` holds
    /// the ids being resolved on the way here, for a base that would be its own base.
    fn resolve_id(&self, id: &str, chain: &mut Vec<String>) -> Resolved {
        let mut resolved = Resolved { entry: None, refused: Vec::new(), why: None };
        if let Some(settled) = self.settled.get(id) {
            resolved.entry.clone_from(settled);
            resolved.why = self.why_not.get(id).cloned();
            return resolved;
        }
        let Some(candidates) = self.offered.get(id) else { return resolved };
        chain.push(id.to_string());
        for (at, candidate) in candidates.iter().enumerate().rev() {
            let shadowed = || candidates[..at].iter().map(|below| below.source.clone()).collect();
            if let Some(problem) = self.refused.get(&(id.to_string(), at)) {
                resolved.refused.push((at, problem.clone()));
                continue;
            }
            let derived = match &candidate.written {
                Written::Plain(manifest) => {
                    resolved.entry = Some(Entry {
                        agent: Agent::new(manifest.id()),
                        manifest: (**manifest).clone(),
                        source: candidate.source.clone(),
                        text: Arc::clone(&candidate.text),
                        shadowed: shadowed(),
                        bases: Vec::new(),
                    });
                    break;
                }
                Written::Derived(derived) => derived,
            };
            let named = derived.base();
            let laid = match base_named(named, self.offered.keys().map(String::as_str)) {
                Err(problem) => Err(problem),
                Ok(base) if chain.iter().any(|id| id == base) => {
                    Err(format!("it extends {named}, which extends it in turn"))
                }
                // Each id on the chain is a base of the first, so going further would give it
                // more than it may have; stopping here bounds the recursion too.
                Ok(_) if chain.len() > extends::MAX_CHAIN => Err(format!(
                    "it extends {named}, which builds on more, and a manifest may build on {} at \
                     most",
                    extends::MAX_CHAIN
                )),
                Ok(base) => {
                    let below = self.resolve_id(base, chain);
                    over(derived, below.entry, below.why.as_deref(), chain)
                }
            };
            match laid {
                Ok((manifest, text, bases)) => {
                    resolved.entry = Some(Entry {
                        agent: Agent::new(manifest.id()),
                        manifest,
                        source: candidate.source.clone(),
                        text: Arc::from(text),
                        shadowed: shadowed(),
                        bases,
                    });
                    break;
                }
                Err(problem) => resolved.refused.push((at, problem)),
            }
        }
        chain.pop();
        if resolved.entry.is_none() {
            resolved.why = resolved.refused.first().map(|(_, problem)| problem.clone());
        }
        resolved
    }

    /// Whether `derived` can be laid over the settled entry for its base.
    fn lays_over_settled(&self, derived: &Derived) -> bool {
        let Ok(base) = base_named(derived.base(), self.settled.keys().map(String::as_str)) else {
            return false;
        };
        let chain = [derived.id().to_string()];
        base != derived.id() && over(derived, self.settled[base].clone(), None, &chain).is_ok()
    }
}

/// The id a variant's `extends` names among `ids`: that id exactly, else the one id it names
/// ignoring case and an executable's suffix; or why there is none.
fn base_named<'a>(named: &str, ids: impl Iterator<Item = &'a str>) -> Result<&'a str, String> {
    let wanted = lookup_name(named);
    let mut near: Vec<&str> = Vec::new();
    for id in ids {
        if id == named {
            return Ok(id);
        }
        if lookup_name(id) == wanted {
            near.push(id);
        }
    }
    near.sort_unstable();
    match near.as_slice() {
        [] => Err(format!("it extends {named}, and no manifest Zeno has loaded is for {named}")),
        [id] => Ok(id),
        many => Err(format!(
            "it extends {named}, which could mean any of {}; name one exactly",
            many.join(", ")
        )),
    }
}

/// `derived` laid over `base`, the entry in use for its base, none when no candidate for it could
/// be used, with why not when its candidates said, its text and its chain of bases, nearest
/// first; or why it cannot be. `chain` holds the ids being resolved on the way here.
fn over(
    derived: &Derived,
    base: Option<Entry>,
    why: Option<&str>,
    chain: &[String],
) -> Result<(Manifest, String, Vec<Agent>), String> {
    let named = derived.base();
    let Some(entry) = base else {
        let why = why.map_or_else(String::new, |why| format!(": {why}"));
        return Err(format!("it extends {named}, and no manifest for {named} could be used{why}"));
    };
    let on_chain = |agent: &Agent| chain.iter().any(|id| id == agent.id());
    if entry.bases.iter().any(on_chain) {
        return Err(format!("it extends {named}, which extends it in turn"));
    }
    if entry.bases.len() + 1 > extends::MAX_CHAIN {
        return Err(format!(
            "it extends {named}, which builds on {} more, and a manifest may build on {} at most",
            entry.bases.len(),
            extends::MAX_CHAIN
        ));
    }
    let (manifest, text) = derived.resolve(&entry.text)?;
    let bases = std::iter::once(entry.agent).chain(entry.bases).collect();
    Ok((manifest, text, bases))
}

/// Every harness directory under `root`, each placed on its own: one that cannot be used is a
/// warning, and the others load all the same.
/// The harness directories under `root`, by name, with `placed` read in place of the one there
/// by its name, or among them where that name falls.
fn load_directories(
    root: Option<&Path>,
    source: &dyn Fn(PathBuf) -> Source,
    candidates: &mut Vec<Candidate>,
    warnings: &mut Vec<Warning>,
    mut placed: Option<(&Path, HarnessDirectory)>,
) {
    let mut found = Vec::new();
    if let Some(root) = root {
        match directory::directories(root) {
            Ok(listed) => found = listed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let problem = format!("the directory could not be read: {error}");
                warnings.push(Warning::ignored(source(root.to_path_buf()), problem));
            }
        }
    }
    let placed_at = placed
        .as_ref()
        .and_then(|(path, _)| path.file_name())
        .map(|name| root.map_or_else(|| PathBuf::from(name), |root| root.join(name)));
    if let Some(at) = placed_at.as_ref().filter(|at| !found.contains(at)) {
        found.push(at.clone());
        found.sort();
    }
    for path in found {
        let read = match placed.take_if(|_| Some(&path) == placed_at.as_ref()) {
            Some((placed, harness)) => Ok((placed.to_path_buf(), harness)),
            None => read_harness_directory(&path).map(|harness| (path.clone(), harness)),
        };
        match read {
            Ok((path, harness)) => {
                if let Some(problem) = harness.adapter_problem {
                    warnings.push(Warning {
                        source: source(path.clone()),
                        problem: format!(
                            "its {} could not be loaded (detection was kept without the adapter): \
                             {problem}",
                            directory::FILE
                        ),
                        loaded: true,
                        remedy: None,
                    });
                }
                if !harness.unknown_keys.is_empty() {
                    warnings.push(Warning {
                        source: source(path.clone()),
                        problem: format!(
                            "its {} has keys this Zeno does not read: {}",
                            directory::FILE,
                            harness.unknown_keys.join(", ")
                        ),
                        loaded: true,
                        remedy: None,
                    });
                }
                let adapter = harness.adapter.map(|adapter| DirectoryAdapter {
                    adapter,
                    directory: path.clone(),
                    source: source(path.clone()),
                });
                let mut offered = candidate(harness.manifest, source(path), &harness.text);
                offered.adapter = adapter;
                candidates.push(offered);
            }
            Err(problem) => warnings.push(Warning::ignored(source(path), problem)),
        }
    }
}

/// The file a harness directory's manifest is in.
pub const MANIFEST_FILE: &str = "manifest.toml";

/// Reads the harness directory at `dir` as the loader does, saying why it would not be loaded
/// when it would not: its manifest, held to the rules an override file is, named for the
/// directory rather than the file, then its adapter, if it has one.
pub fn read_harness_directory(dir: &Path) -> Result<HarnessDirectory, String> {
    let (manifest, text) = read_harness_manifest(dir)?;
    let (adapter, unknown_keys, adapter_problem) = match directory::read(dir) {
        Ok(Some(read)) => (Some(read.adapter), read.unknown_keys, None),
        Ok(None) => (None, Vec::new(), None),
        Err(problem) => (None, Vec::new(), Some(problem)),
    };
    Ok(HarnessDirectory { manifest, text, adapter, unknown_keys, adapter_problem })
}

/// The manifest of the harness directory at `dir`, and its text, or why the loader would ignore
/// the directory.
pub fn read_harness_manifest(dir: &Path) -> Result<(Written, String), String> {
    let text = match directory::read_regular(&dir.join(MANIFEST_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("it has no {MANIFEST_FILE}"));
        }
        Err(error) => return Err(format!("its {MANIFEST_FILE} could not be read: {error}")),
    };
    gate_engine(&text)?;
    let manifest =
        Written::parse(&text).map_err(|error| format!("its {MANIFEST_FILE}: {error}"))?;
    let name = dir.file_name().and_then(|name| name.to_str());
    if !answers_to(&manifest, name) {
        return Err(format!(
            "the directory is named for a different agent than its manifest id {}; name it {}",
            manifest.id(),
            manifest.id()
        ));
    }
    Ok((manifest, text))
}

/// Whether `name`, a file's stem or a directory's name, is the manifest's id or an alias.
fn answers_to(manifest: &Written, name: Option<&str>) -> bool {
    let name = name.map(lookup_name);
    std::iter::once(manifest.id())
        .chain(manifest.aliases().iter().map(String::as_str))
        .any(|named| Some(lookup_name(named)) == name)
}

fn gate_engine(text: &str) -> Result<(), String> {
    match Manifest::required_engine(text) {
        Some(needed) if needed > ENGINE_VERSION => Err(format!(
            "it needs detection engine {needed}, and this daemon has engine {ENGINE_VERSION}"
        )),
        _ => Ok(()),
    }
}

/// herdr held a remote manifest to the same terms: versioned, gated, and never older than the
/// manifest it would replace.
fn app_manifest(text: &str, candidates: &[Candidate]) -> Result<Manifest, String> {
    gate_engine(text)?;
    let manifest = Manifest::parse(text)?;
    let version = manifest.version().ok_or("it has no version")?;
    if Manifest::required_engine(text).is_none() {
        return Err("it has no min_engine_version".to_string());
    }
    if let Some(current) = candidates
        .iter()
        .rev()
        .find_map(|candidate| match &candidate.written {
            Written::Plain(found) if found.id() == manifest.id() => Some(&**found),
            _ => None,
        })
        .and_then(Manifest::version)
        && version < current
    {
        return Err(format!(
            "its version {version} is older than the {current} the daemon already has"
        ));
    }
    Ok(manifest)
}

/// Whether the loader reads `path` from an override directory. Only `.toml` files are manifests
/// there; anything else, a README beside them say, is passed over without a warning.
pub fn is_override_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "toml")
}

/// An override file as the loader reads it: its manifest and text, or the problem the loader
/// reports when it ignores the file. `zeno harness check` calls this too, so that what it says
/// of a file is what the daemon would.
pub fn read_override(path: &Path) -> Result<(Written, String), String> {
    let text = directory::read_regular(path).map_err(|error| error.to_string())?;
    let manifest = override_manifest(path, &text)?;
    Ok((manifest, text))
}

fn override_manifest(path: &Path, text: &str) -> Result<Written, String> {
    gate_engine(text)?;
    let manifest = Written::parse(text)?;
    if !answers_to(&manifest, path.file_stem().and_then(|stem| stem.to_str())) {
        return Err(format!(
            "the file is named for a different agent than its manifest id {}; name it {}.toml",
            manifest.id(),
            manifest.id()
        ));
    }
    Ok(manifest)
}

/// Every override file in the directory, by name so the order is stable.
fn override_files(dir: &Path, warnings: &mut Vec<Warning>) -> Vec<PathBuf> {
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            warnings.push(Warning::ignored(
                Source::Override(dir.to_path_buf()),
                format!("the directory could not be read: {error}"),
            ));
            return Vec::new();
        }
    };
    let mut paths: Vec<PathBuf> = listing
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| is_override_file(path))
        .collect();
    paths.sort();
    paths
}

/// herdr's `normalized_agent_lookup_name`: trimmed, lowercased, and without the one suffix an
/// executable or script is most likely to carry.
pub(crate) fn lookup_name(name: &str) -> String {
    let mut name = name.trim().to_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".ps1", ".js"] {
        if name.ends_with(suffix) {
            name.truncate(name.len() - suffix.len());
            break;
        }
    }
    name
}

fn path_components(path: &str) -> Vec<String> {
    path.split(['/', '\\']).filter(|component| !component.is_empty()).map(lookup_name).collect()
}

#[cfg(test)]
mod tests;
