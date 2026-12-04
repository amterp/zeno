//! Every agent Muster can recognise: the built-in manifests, the app's, and a person's
//! overrides, layered in that order.
//!
//! Ported from herdr v0.8.0 `src/detect/manifest.rs` (the loader) and `src/detect/mod.rs` (the
//! agent names; Apache-2.0), and changed: herdr's agents are a compiled enum with a name table
//! beside it, and its layers are bundled, a remote catalog cache and an override directory.
//! Here an agent is its manifest and answers to the manifest's id and aliases, and the middle
//! layer is whatever the app sent at connect.
//!
//! So an agent with no manifest is not an agent. herdr also recognised `omp` and `mastracode`,
//! whose states its own plugins reported over hook authority, which Muster does not port.
//! Recognised here with no rules, they would read idle while they worked, so they stay
//! unknown; a manifest in the override directory names them for whoever wants the name shown.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use muster_adapters::catalog::BUNDLED;

use crate::manifest::{ENGINE_VERSION, Manifest, Server};
use crate::{Agent, Detection, Input, Prompt, State};

/// Where a manifest in use came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    BuiltIn,
    /// Sent by the app, under the name it gave.
    App(String),
    Override(PathBuf),
}

impl Source {
    fn rank(&self) -> u8 {
        match self {
            Source::BuiltIn => 0,
            Source::App(_) => 1,
            Source::Override(_) => 2,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::BuiltIn => f.write_str("the built-in manifest"),
            Source::App(name) => write!(f, "the app's manifest {name}"),
            Source::Override(path) => write!(f, "the override {}", path.display()),
        }
    }
}

/// A manifest that was offered and not used, worded to be logged as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub source: Source,
    pub problem: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ignored {}: {}. ", self.source, self.problem)?;
        match &self.source {
            Source::Override(_) => f.write_str(
                "That agent is detected by the manifest it had before, if any. Correct or \
                 remove the file; the directory is read again whenever the manifests are.",
            ),
            Source::App(_) => f.write_str(
                "That agent is detected by the manifest the daemon already had. An app and \
                 daemon from the same release always agree, so this is a version skew.",
            ),
            Source::BuiltIn => f.write_str("This is a bug in Muster's build."),
        }
    }
}

/// One agent a [`Manifests`] recognises, as `muster harness list` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub agent: Agent,
    pub source: Source,
    pub version: Option<String>,
    /// The detection engine the manifest says it needs, when it says.
    pub min_engine: Option<u32>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone)]
struct Entry {
    agent: Agent,
    manifest: Manifest,
    source: Source,
    /// The manifest as written, which is what decides whether two loads differ for an agent.
    text: Arc<str>,
}

/// The agents a daemon recognises, and the rules for each.
#[derive(Debug, Clone)]
pub struct Manifests {
    entries: Vec<Entry>,
    /// Every name an agent answers to, normalized, to its entry.
    names: HashMap<String, usize>,
    /// Each entry's script paths, split into normalized components.
    script_paths: Vec<(Vec<String>, usize)>,
}

impl Manifests {
    /// The manifests compiled into this crate.
    pub fn built_in() -> Manifests {
        let entries = BUNDLED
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
                }
            })
            .collect();
        Manifests::indexed(entries)
    }

    /// The manifests compiled into this crate as written, by file name: what an app built
    /// against it sends a daemon, which may be older than the app.
    pub fn built_in_sources() -> impl Iterator<Item = (&'static str, &'static str)> {
        BUNDLED.iter().map(|harness| (harness.manifest_file, harness.manifest))
    }

    /// The built-in manifests, then those the app sent, then the overrides in a directory
    /// (`~/.muster/agent-detection/` in practice). A missing directory is no overrides.
    pub fn load(app: &[(String, String)], overrides: Option<&Path>) -> (Manifests, Vec<Warning>) {
        let mut entries = Manifests::built_in().entries;
        let mut warnings = Vec::new();

        for (name, text) in app {
            let source = Source::App(name.clone());
            match app_manifest(text, &entries) {
                Ok(manifest) => place(&mut entries, manifest, source, text),
                Err(problem) => warnings.push(Warning { source, problem }),
            }
        }

        if let Some(dir) = overrides {
            for path in override_files(dir, &mut warnings) {
                match read_override(&path) {
                    Ok((manifest, text)) => {
                        place(&mut entries, manifest, Source::Override(path), &text);
                    }
                    Err(problem) => {
                        warnings.push(Warning { source: Source::Override(path), problem });
                    }
                }
            }
        }

        (Manifests::indexed(entries), warnings)
    }

    fn indexed(entries: Vec<Entry>) -> Manifests {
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
        Manifests { entries, names, script_paths }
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

    /// Where the manifest in use for an agent came from.
    pub fn source(&self, agent: &Agent) -> Option<&Source> {
        self.entry(agent).map(|entry| &entry.source)
    }

    /// The agent a name - an executable, an alias, a `MUSTER_AGENT` value - means, ignoring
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
    pub fn is_helper(&self, agent: &Agent, program: &str) -> bool {
        let program = lookup_name(program);
        self.entry(agent).is_some_and(|entry| {
            entry.manifest.helpers().iter().any(|helper| lookup_name(helper) == program)
        })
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

    /// What the agent's prompt holds, when its screen is the agent at its prompt
    /// ([`Manifest::prompt`]); none when it is anything else, or the agent has no manifest.
    pub fn prompt(&self, agent: &Agent, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.entry(agent)?.manifest.prompt(input, typed)
    }

    /// What the prompt holds of an agent at work, when its screen is the agent working with its
    /// prompt showing ([`Manifest::prompt_at_work`]); none when it is anything else, or the
    /// agent has no manifest.
    pub fn prompt_at_work(&self, agent: &Agent, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.entry(agent)?.manifest.prompt_at_work(input, typed)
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

    /// The command that hands the agent's session `session` the message `message`, typing
    /// nothing into its pane; none when its manifest names none.
    pub fn session_wake(&self, agent: &Agent, session: &str, message: &str) -> Option<Vec<String>> {
        self.entry(agent)?.manifest.session_wake(session, message)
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

/// Replaces the manifest with the same id, or adds a new agent.
fn place(entries: &mut Vec<Entry>, manifest: Manifest, source: Source, text: &str) {
    let entry = Entry { agent: Agent::new(manifest.id()), manifest, source, text: Arc::from(text) };
    match entries.iter_mut().find(|existing| existing.agent == entry.agent) {
        Some(existing) => *existing = entry,
        None => entries.push(entry),
    }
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
fn app_manifest(text: &str, entries: &[Entry]) -> Result<Manifest, String> {
    gate_engine(text)?;
    let manifest = Manifest::parse(text)?;
    let version = manifest.version().ok_or("it has no version")?;
    if Manifest::required_engine(text).is_none() {
        return Err("it has no min_engine_version".to_string());
    }
    if let Some(current) = entries
        .iter()
        .find(|entry| entry.agent.id() == manifest.id())
        .and_then(|entry| entry.manifest.version())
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
/// reports when it ignores the file. `muster harness check` calls this too, so that what it says
/// of a file is what the daemon would.
pub fn read_override(path: &Path) -> Result<(Manifest, String), String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let manifest = override_manifest(path, &text)?;
    Ok((manifest, text))
}

fn override_manifest(path: &Path, text: &str) -> Result<Manifest, String> {
    gate_engine(text)?;
    let manifest = Manifest::parse(text)?;
    let stem = path.file_stem().and_then(|stem| stem.to_str()).map(lookup_name);
    let named = std::iter::once(manifest.id())
        .chain(manifest.aliases().iter().map(String::as_str))
        .any(|name| Some(lookup_name(name)) == stem);
    if !named {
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
            warnings.push(Warning {
                source: Source::Override(dir.to_path_buf()),
                problem: format!("the directory could not be read: {error}"),
            });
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
