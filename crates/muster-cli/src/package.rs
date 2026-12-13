//! `muster pkg`: repositories a person named, fetched and pinned to a commit, whose harness
//! directories, plugins and themes Muster loads (Fencil: `package-fetching-and-pinning`).
//!
//! Only these commands fetch. `config.toml` says which commit each package is pinned to, and
//! `~/.muster/packages/` holds what is installed; every command here makes the second match
//! the first, and nothing replaces an installed package before the new one has been read the
//! way its loaders will read it.

mod config_file;
mod git;
mod store;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;

use muster_core::packages::{self, MANIFEST, PackageSpec, Record, short};
use serde_json::{Value, json};

use crate::args::PackageTask;
use crate::{Trouble, report};
use config_file::ConfigFile;
use git::{Prompts, Repo};
use store::{Contents, KINDS, Prepared, Published, Store, Validated};

/// How many commit subjects `update` prints before it counts the rest.
const SUBJECTS: usize = 10;

/// How many of a repository's package directories a refused `add` lists before it counts the
/// rest.
const DIRECTORIES: usize = 20;

/// Exits 0 when everything asked for was done, and 1 when anything was refused.
pub(crate) fn run(
    task: &PackageTask,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let Some(home) = crate::environment::muster_home(environment) else {
        let refusal = "neither MUSTER_HOME nor HOME is set, so there is nowhere to keep packages";
        return report(&Trouble::Refused(refusal.into()), json, errors);
    };
    let Some(config) = config_file::location(environment) else {
        return report(
            &Trouble::Refused("there is no config file to pin packages in".into()),
            json,
            errors,
        );
    };
    let context = Context {
        store: Store::new(packages::root(Path::new(&home))),
        config,
        environment,
        here,
        prompts: if matches!(task, PackageTask::Update { auto: true, .. }) {
            Prompts::Refused
        } else {
            Prompts::Allowed
        },
    };
    let _held = match task {
        PackageTask::List => None,
        _ => match context.store.lock() {
            Ok(held) => Some(held),
            Err(refusal) => return report(&Trouble::Refused(refusal), json, errors),
        },
    };
    let done = match task {
        PackageTask::Add { source, path, name, branch, auto_update } => {
            context.add(source, path.as_deref(), name.as_deref(), branch.as_deref(), *auto_update)
        }
        PackageTask::Update { name, auto } => context.update(name.as_deref(), *auto),
        PackageTask::Fetch(name) => context.fetch(name.as_deref()),
        PackageTask::Remove(name) => context.remove(name),
        PackageTask::List => context.list(),
    };
    match done {
        Ok(Done { text, document, refused }) => {
            let _ = if json { writeln!(out, "{document}") } else { write!(out, "{text}") };
            i32::from(refused)
        }
        Err(refusal) => report(&Trouble::Refused(refusal), json, errors),
    }
}

/// What a command printed, and whether any part of it was refused.
struct Done {
    text: String,
    document: Value,
    refused: bool,
}

struct Context<'a> {
    store: Store,
    config: std::path::PathBuf,
    environment: &'a BTreeMap<String, String>,
    here: Option<&'a Path>,
    prompts: Prompts,
}

impl Context<'_> {
    fn open_config(&self) -> Result<ConfigFile, String> {
        let home = self.environment.get("HOME").filter(|home| !home.is_empty()).map(Path::new);
        ConfigFile::open(&self.config, home)
    }

    /// [`Context::prepare`]s the package `record` names and puts it in use.
    fn install(&self, repo: &Repo, record: Record) -> Result<(Published, Validated), String> {
        let prepared = self.prepare(repo, record)?;
        let validated = prepared.validated.clone();
        let published = self.store.publish(prepared)?;
        Ok((published, validated))
    }

    /// Prepares the package `record` names and checks that every harness directory it holds
    /// resolves beside the harnesses detection would load with it installed.
    fn prepare(&self, repo: &Repo, record: Record) -> Result<Prepared, String> {
        if !repo.holds_manifest(&record.commit, record.path.as_deref()) {
            return Err(no_manifest(record.path.as_deref()));
        }
        let (name, label, replaces) =
            (record.name.clone(), record.label(), record.replaces.clone());
        let prepared = self.store.prepare(repo, record)?;
        let harnesses = prepared.directory().join(packages::HARNESSES);
        let manifests = crate::harness::loaded_with_package(
            self.environment,
            &name,
            label,
            harnesses.clone(),
            &replaces,
        );
        for directory in muster_adapters::directory::directories(&harnesses).unwrap_or_default() {
            let harness = muster_detect::read_harness_directory(&directory)?;
            if let Some(problem) = harness.adapter_problem {
                let id = directory.file_name().unwrap_or_default().to_string_lossy();
                return Err(format!("{}/{id}: {problem}", packages::HARNESSES));
            }
            if harness.manifest.extends().is_some() {
                manifests.resolve_written(&harness.manifest).map_err(|problem| {
                    let id = directory.file_name().unwrap_or_default().to_string_lossy();
                    format!("{}/{id}: {}", packages::HARNESSES, problem.trim_end())
                })?;
            }
        }
        Ok(prepared)
    }

    fn add(
        &self,
        source: &str,
        path: Option<&str>,
        name: Option<&str>,
        branch: Option<&str>,
        auto_update: bool,
    ) -> Result<Done, String> {
        let config = self.open_config()?;
        let source = self.written_source(source)?;
        let path = path.and_then(written_path).transpose()?;
        let path = path.as_deref();
        let fetchable = self.fetchable(&source);
        let scratch = self.store.scratch_repo(self.prompts)?;
        let named = (|| {
            let commit = scratch.fetch_branch(&fetchable, branch)?;
            let refused = |problem: String| {
                format!("{source} at {} cannot be added: {problem}", short(&commit))
            };
            find_manifest(&scratch, &commit, path).map_err(refused)?;
            let manifest = self.store.inspect(&scratch, &commit, path).map_err(refused)?.manifest;
            let name = name.map_or(manifest.name, str::to_string);
            packages::check_name(&name)?;
            config.require_root(&name)?;
            if config.spec(&name).is_some() {
                return Err(format!(
                    "config.toml already names a package {name}. Use `muster pkg update \
                     {name}` to move its pin, or --name to add this one under another name"
                ));
            }
            Ok((name, commit))
        })();
        let (name, commit) = match named {
            Ok(named) => named,
            Err(refusal) => {
                let _ = std::fs::remove_dir_all(scratch.path());
                return Err(refusal);
            }
        };
        let repo = self.store.adopt(&scratch, &name, self.prompts)?;
        let spec = PackageSpec {
            name: name.clone(),
            source: source.clone(),
            path: path.map(str::to_string),
            commit: commit.clone(),
            branch: branch.map(str::to_string),
            auto_update,
            replaces: Vec::new(),
        };
        let (published, validated) = self.install(&repo, pinned_record(&spec))?;
        // Read again, so a save made while git fetched is kept.
        let pinned = self.open_config().and_then(|mut config| {
            config.require_root(&name)?;
            if config.spec(&name).is_some() {
                return Err(format!(
                    "config.toml came to name a package {name} while it was fetched"
                ));
            }
            config.set(&spec);
            config.save().map(|()| config.path().to_path_buf())
        });
        let pinned = match pinned {
            Ok(pinned) => pinned,
            Err(problem) => {
                let restored = self.store.restore(&published);
                return Err(format!("{problem}. {name} was not added{}", undone(restored)));
            }
        };
        self.store.finish(&published);
        let mut text = format!("Added {name}@{} from {}.\n", short(&commit), origin(&spec));
        text += &describe(&validated);
        let replacing = self.replacements(&validated.contents, &spec);
        text += &render_replacements(&replacing);
        let _ = writeln!(text, "Pinned in {}.", pinned.display());
        let mut document = package_json(&spec, Some(&validated));
        document["replacements"] = replacements_json(&replacing);
        let document = json!({ "added": document });
        Ok(Done { text, document, refused: false })
    }

    /// Moves each named package's pin to the newest commit on its branch, or only those that
    /// opted into `auto_update` when `auto`.
    fn update(&self, name: Option<&str>, auto: bool) -> Result<Done, String> {
        let config = self.open_config()?;
        let specs = Self::chosen(&config, name)?;
        let specs: Vec<PackageSpec> =
            specs.into_iter().filter(|spec| !auto || spec.auto_update).collect();
        let mut text = String::new();
        let mut listed = Vec::new();
        let mut refused = false;
        let mut moved = Vec::new();
        for spec in &specs {
            if let Err(problem) = config.require_root(&spec.name) {
                if name.is_some() {
                    let _ = writeln!(text, "{}  not updated: {problem}", spec.name);
                    listed.push(
                        json!({ "name": spec.name, "outcome": "refused", "problem": problem }),
                    );
                    refused = true;
                } else {
                    let _ = writeln!(text, "{}  skipped: {problem}", spec.name);
                }
                continue;
            }
            let (said, document, outcome) = self.update_one(spec);
            text += &said;
            match outcome {
                Outcome::Moved(prepared) => moved.push((spec, *prepared, listed.len())),
                Outcome::Refused => refused = true,
                Outcome::Kept => {}
            }
            listed.push(document);
        }
        if !moved.is_empty() {
            refused |= self.publish(moved, &mut text, &mut listed)?;
        }
        if specs.is_empty() {
            text = if auto {
                "No package in config.toml has auto_update on.\n".into()
            } else {
                "config.toml names no packages. `muster pkg add` adds one.\n".into()
            };
        }
        Ok(Done { text, document: json!({ "packages": listed }), refused })
    }

    /// Puts in use each package an update prepared, once every fetch is done, and moves its pin
    /// in `config.toml` as it is now, so a save made while git fetched is kept. A package whose
    /// block changed meanwhile is left as it was, and every one goes back to the version it was
    /// at when the file cannot be saved. Says whether any was left.
    fn publish(
        &self,
        moved: Vec<(&PackageSpec, Prepared, usize)>,
        text: &mut String,
        listed: &mut [Value],
    ) -> Result<bool, String> {
        let mut config = self.open_config()?;
        let mut published = Vec::new();
        let mut left = false;
        for (spec, prepared, at) in moved {
            let put = config.require_root(&spec.name).and_then(|()| {
                if config.spec(&spec.name) == Some(spec) {
                    self.store.publish(prepared)
                } else {
                    Err(format!(
                        "config.toml changed {}'s block while it was being updated, so it was left as \
                         written",
                        spec.name
                    ))
                }
            });
            match put {
                Ok(done) => {
                    config.set_commit(&spec.name, done.commit());
                    published.push(done);
                }
                Err(problem) => {
                    left = true;
                    let _ = writeln!(text, "{}  not updated: {problem}", spec.name);
                    listed[at] =
                        json!({ "name": spec.name, "outcome": "refused", "problem": problem });
                }
            }
        }
        if published.is_empty() {
            return Ok(left);
        }
        if let Err(problem) = config.save() {
            let restored = published
                .iter()
                .map(|done| self.store.restore(done))
                .collect::<Result<Vec<()>, String>>()
                .map(|_| ());
            return Err(format!("{problem}. No package was updated{}", undone(restored)));
        }
        for done in &published {
            self.store.finish(done);
        }
        Ok(left)
    }

    fn update_one(&self, spec: &PackageSpec) -> (String, Value, Outcome) {
        let installed = self.store.installed(&spec.name);
        let from =
            installed.as_ref().map_or(spec.commit.clone(), |found| found.record.commit.clone());
        let attempt = || -> Result<(String, Value, Outcome), String> {
            let repo = self.store.repo(&spec.name, self.prompts, &spec.commit)?;
            let newest =
                repo.fetch_branch(&self.fetchable(&spec.source), spec.branch.as_deref())?;
            let along =
                spec.branch.as_deref().map_or("its default branch".into(), ToString::to_string);
            let path = spec.path.as_deref();
            let at_pin = installed.as_ref().is_some_and(|found| found.record.is_at_pin(spec));
            // A repository holding several packages moves on for each of them; a pin moves only
            // when this package's own files did, so the others' commits change nothing here.
            let unchanged = newest == spec.commit
                || repo
                    .tree(&newest, path)
                    .is_ok_and(|tree| repo.tree(&spec.commit, path) == Ok(tree));
            if at_pin && unchanged {
                self.store.record_replaces(&spec.name, &spec.replaces)?;
                let text = if newest == spec.commit {
                    format!(
                        "{}  {}, already the newest commit on {along}\n",
                        spec.name,
                        short(&newest)
                    )
                } else {
                    format!(
                        "{}  {}, unchanged in {}, the newest commit on {along}\n",
                        spec.name,
                        short(&spec.commit),
                        short(&newest)
                    )
                };
                let document = json!({
                    "name": spec.name,
                    "outcome": "unchanged",
                    "commit": spec.commit,
                    "newest": newest,
                });
                return Ok((text, document, Outcome::Kept));
            }
            // A package not installed at its pin is installed, at the pin while its files are
            // unchanged, so only a change to them moves the pin.
            let to = if unchanged { spec.commit.clone() } else { newest.clone() };
            let before =
                installed.as_ref().and_then(|found| store::validate(&found.directory).ok());
            let prepared =
                self.prepare(&repo, Record { commit: to.clone(), ..pinned_record(spec) })?;
            let Validated { manifest, contents, helpers } = &prepared.validated;
            let (count, subjects) = repo.between(&from, &to, path, SUBJECTS).unwrap_or_default();
            let changes = changes(before.as_ref().map(|before| &before.contents), contents);
            let empty = BTreeMap::new();
            let helpers = Change {
                removed: Vec::new(),
                ..change(before.as_ref().map_or(&empty, |before| &before.helpers), helpers)
            };
            let mut text = format!(
                "{}  {} → {}, {count} commit{}{} on {along}\n",
                spec.name,
                short(&from),
                short(&to),
                if count == 1 { "" } else { "s" },
                path.map_or(String::new(), |path| format!(" to {path}/")),
            );
            for (kind, change) in &changes {
                let _ = writeln!(text, "  {kind}: {}", change.render());
            }
            if helpers != Change::default() {
                let _ = writeln!(text, "  helpers: {}", helpers.render());
            }
            for subject in &subjects {
                let _ = writeln!(text, "  {subject}");
            }
            if count > subjects.len() {
                let _ = writeln!(text, "  and {} more", count - subjects.len());
            }
            let replacing = self.replacements(contents, spec);
            for line in render_replacements(&replacing).lines() {
                let _ = writeln!(text, "  {line}");
            }
            let document = json!({
                "replacements": replacements_json(&replacing),
                "name": spec.name,
                "outcome": "updated",
                "from": from,
                "to": to,
                "commits": count,
                "log": subjects,
                "changes": changes.iter().map(|(kind, change)| (kind.to_string(), change.to_json())).collect::<serde_json::Map<_, _>>(),
                "helpers": { "added": helpers.added, "changed": helpers.changed },
                "version": manifest.version,
            });
            Ok((text, document, Outcome::Moved(Box::new(prepared))))
        };
        attempt().unwrap_or_else(|problem| {
            let text = format!(
                "{}  not updated: {problem}. It stays at {}.\n",
                spec.name,
                short(&from)
            );
            let document =
                json!({ "name": spec.name, "outcome": "refused", "problem": problem, "commit": from });
            (text, document, Outcome::Refused)
        })
    }

    /// Installs each named package at the commit `config.toml` pins it to, moving no pin.
    fn fetch(&self, name: Option<&str>) -> Result<Done, String> {
        let config = self.open_config()?;
        let specs = Self::chosen(&config, name)?;
        let mut text = String::new();
        let mut listed = Vec::new();
        let mut refused = false;
        for spec in &specs {
            let label = format!("{}@{}", spec.name, short(&spec.commit));
            if self.store.installed(&spec.name).is_some_and(|found| found.record.is_at_pin(spec)) {
                if let Err(problem) = self.store.record_replaces(&spec.name, &spec.replaces) {
                    refused = true;
                    let _ = writeln!(text, "{label}  installed, but {problem}");
                    listed.push(
                        json!({ "name": spec.name, "outcome": "refused", "problem": problem }),
                    );
                    continue;
                }
                let _ = writeln!(text, "{label}  already installed");
                listed.push(
                    json!({ "name": spec.name, "outcome": "unchanged", "commit": spec.commit }),
                );
                continue;
            }
            let fetched =
                self.store.repo(&spec.name, self.prompts, &spec.commit).and_then(|repo| {
                    repo.ensure_commit(&self.fetchable(&spec.source), &spec.commit)?;
                    let (published, ..) = self.install(&repo, pinned_record(spec))?;
                    self.store.finish(&published);
                    Ok(())
                });
            match fetched {
                Ok(()) => {
                    let _ = writeln!(text, "{label}  installed");
                    listed.push(
                        json!({ "name": spec.name, "outcome": "installed", "commit": spec.commit }),
                    );
                }
                Err(problem) => {
                    refused = true;
                    let _ = writeln!(text, "{label}  not installed: {problem}");
                    listed.push(
                        json!({ "name": spec.name, "outcome": "refused", "problem": problem }),
                    );
                }
            }
        }
        if specs.is_empty() {
            text = "config.toml names no packages. `muster pkg add` adds one.\n".into();
        }
        Ok(Done { text, document: json!({ "packages": listed }), refused })
    }

    fn remove(&self, name: &str) -> Result<Done, String> {
        packages::check_name(name)?;
        let mut config = self.open_config()?;
        config.require_root_only(name)?;
        let named = config.remove(name);
        if named {
            config.save()?;
        }
        let installed = self.store.remove(name)?;
        if !named && !installed {
            let known: Vec<String> = self
                .open_config()?
                .specs()
                .iter()
                .map(|spec| spec.name.clone())
                .chain(self.store.all_installed().into_iter().map(|found| found.record.name))
                .collect();
            let known: Vec<&str> = known.iter().map(String::as_str).collect();
            return Err(format!(
                "there is no package named {name}, in config.toml or installed{}",
                namespaced(name, &known).map_or_else(String::new, |matching| format!(
                    "; the packages of that name are {matching}, each named with its namespace"
                ))
            ));
        }
        let text = match (named, installed) {
            (true, true) => format!("Removed {name}: its block in config.toml and its files.\n"),
            (true, false) => format!("Removed {name} from config.toml; it was not installed.\n"),
            _ => format!("Removed {name}'s files; config.toml did not name it.\n"),
        };
        let document = json!({ "removed": name, "from_config": named, "files": installed });
        Ok(Done { text, document, refused: false })
    }

    fn list(&self) -> Result<Done, String> {
        let config = self.open_config()?;
        let specs = config.specs();
        let installed = self.store.all_installed();
        let mut names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        names.extend(installed.iter().map(|found| found.record.name.as_str()));
        names.sort_unstable();
        names.dedup();
        let width = names.iter().map(|name| name.len()).max().unwrap_or(0);
        let mut text = String::new();
        let mut listed = Vec::new();
        for name in names {
            let spec = specs.iter().find(|spec| spec.name == name);
            let found = installed.iter().find(|found| found.record.name == name);
            let read = found.and_then(|found| store::validate(&found.directory).ok());
            let (state, fix) = state(name, spec, found);
            let commit = spec.map_or_else(
                || found.map_or(String::new(), |found| found.record.commit.clone()),
                |spec| spec.commit.clone(),
            );
            let path = spec.map_or_else(
                || found.and_then(|found| found.record.path.clone()),
                |spec| spec.path.clone(),
            );
            let source = spec.map_or_else(
                || found.map_or(String::new(), |found| found.record.source.clone()),
                |spec| spec.source.clone(),
            );
            let auto = spec.is_some_and(|spec| spec.auto_update);
            let _ = writeln!(
                text,
                "{name:width$}  {}  {state:9}  {source}{}{}",
                short(&commit),
                path.as_ref().map_or(String::new(), |path| format!(", in {path}/")),
                if auto { "  (auto-updates)" } else { "" }
            );
            let replaces = spec.map_or_else(
                || found.map(|found| found.record.replaces.clone()).unwrap_or_default(),
                |spec| spec.replaces.clone(),
            );
            let replacing = read
                .as_ref()
                .map_or_else(Vec::new, |read| self.replacing(&read.contents, name, &replaces));
            if let Some(read) = &read {
                for line in describe(read).lines() {
                    let _ = writeln!(text, "{:width$}  {line}", "");
                }
            }
            for line in render_replacements(&replacing).lines() {
                let _ = writeln!(text, "{:width$}  {line}", "");
            }
            let pending = replaces_pending(spec, found);
            if pending {
                let _ = writeln!(text, "{:width$}  {}", "", pending_note(name));
            }
            if let Some(fix) = &fix {
                let _ = writeln!(text, "{:width$}  {fix}", "");
            }
            let mut document = spec.map_or_else(
                || json!({ "name": name, "source": source, "path": path, "commit": commit }),
                |spec| package_json(spec, None),
            );
            document["state"] = json!(state);
            document["replacements"] = replacements_json(&replacing);
            document["replaces_pending"] = json!(pending);
            if let Some(read) = &read {
                add_read(&mut document, read);
            }
            if let Some(found) = found {
                document["installed"] = json!(found.record.commit);
                document["directory"] = json!(found.directory.display().to_string());
            }
            listed.push(document);
        }
        if listed.is_empty() {
            text = "No packages. `muster pkg add <git URL or path>` adds one.\n".into();
        }
        let refused = false;
        Ok(Done { text, document: json!({ "packages": listed }), refused })
    }

    /// What `spec`'s package, holding `contents`, takes from Muster's own harnesses and
    /// built-in plugins.
    fn replacements(&self, contents: &Contents, spec: &PackageSpec) -> Vec<Replacement> {
        self.replacing(contents, &spec.name, &spec.replaces)
    }

    fn replacing(
        &self,
        contents: &Contents,
        package: &str,
        replaces: &[String],
    ) -> Vec<Replacement> {
        let own_harnesses = crate::harness::own_harness_names(self.environment);
        let mut found = Vec::new();
        for (kind, own) in [
            (packages::HARNESSES, own_harnesses.iter().map(String::as_str).collect::<Vec<_>>()),
            (packages::PLUGINS, muster_core::plugin_code::BUILTIN_PLUGINS.to_vec()),
        ] {
            for name in contents.get(kind).into_iter().flat_map(|items| items.keys()) {
                if own.contains(&name.as_str()) {
                    found.push(Replacement {
                        kind,
                        name: name.clone(),
                        package: package.to_string(),
                        listed: replaces.contains(name),
                    });
                }
            }
        }
        found
    }

    /// The packages a command names: the one asked for, or every one `config.toml` names.
    fn chosen(config: &ConfigFile, name: Option<&str>) -> Result<Vec<PackageSpec>, String> {
        let specs = config.specs();
        let Some(name) = name else { return Ok(specs.to_vec()) };
        if let Some(spec) = config.spec(name) {
            return Ok(vec![spec.clone()]);
        }
        let named: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        Err(format!(
            "config.toml names no package {name}{}",
            namespaced(name, &named).map_or_else(
                || ". `muster pkg list` lists those it does".into(),
                |matching| format!("; it names {matching}")
            )
        ))
    }

    /// The source as `config.toml` keeps it: a URL as given, and a path made absolute against
    /// where the command ran, unless it starts at the home directory.
    fn written_source(&self, source: &str) -> Result<String, String> {
        packages::check_source(source)?;
        if is_url(source) || source.starts_with("~/") || Path::new(source).is_absolute() {
            return Ok(source.to_string());
        }
        let here = self.here.ok_or_else(|| {
            format!(
                "{source} is a relative path, and this command has no directory to read it from"
            )
        })?;
        Ok(here.join(source).display().to_string())
    }

    /// The source as git is given it: a path at the home directory expanded.
    fn fetchable(&self, source: &str) -> String {
        match (source.strip_prefix("~/"), self.environment.get("HOME")) {
            (Some(rest), Some(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
            _ => source.to_string(),
        }
    }
}

/// A package's state in `list`, and the command that resolves it when it is not installed at its
/// pin.
fn state(
    name: &str,
    spec: Option<&PackageSpec>,
    found: Option<&packages::Installed>,
) -> (&'static str, Option<String>) {
    match (spec, found) {
        (Some(spec), Some(found)) if found.record.is_at_pin(spec) => ("installed", None),
        (Some(spec), Some(found)) if found.record.commit == spec.commit => (
            "differs",
            Some(format!(
                "Installed from {}, not the directory config.toml names. `muster pkg \
                 fetch {name}` installs that one.",
                found
                    .record
                    .path
                    .as_ref()
                    .map_or("the repository's root".into(), |path| format!("{path}/"))
            )),
        ),
        (Some(_), Some(found)) => (
            "differs",
            Some(format!(
                "Installed at {}, not the pinned commit. `muster pkg fetch {name}` \
                 installs the pin; `muster pkg update {name}` moves it.",
                short(&found.record.commit)
            )),
        ),
        (Some(_), None) => {
            ("missing", Some(format!("Not fetched here. `muster pkg fetch {name}` installs it.")))
        }
        (None, _) => (
            "unlisted",
            Some(format!(
                "Installed, but config.toml does not name it. `muster pkg remove \
                 {name}` removes it."
            )),
        ),
    }
}

/// The packages of `known` called `name` under a namespace, said when a command was given the
/// name without one: a command takes a package's whole name and guesses no namespace.
fn namespaced(name: &str, known: &[&str]) -> Option<String> {
    let mut matching: Vec<&str> = known
        .iter()
        .copied()
        .filter(|known| known.split_once('/').is_some_and(|(_, bare)| bare == name))
        .collect();
    matching.sort_unstable();
    matching.dedup();
    (!matching.is_empty()).then(|| matching.join(" and "))
}

/// The record an install of `spec`'s pin writes.
fn pinned_record(spec: &PackageSpec) -> Record {
    Record {
        name: spec.name.clone(),
        source: spec.source.clone(),
        path: spec.path.clone(),
        commit: spec.commit.clone(),
        replaces: spec.replaces.clone(),
    }
}

/// Where a package comes from, as a person reads it: its source, and the directory in it.
fn origin(spec: &PackageSpec) -> String {
    match &spec.path {
        Some(path) => format!("{}, in {path}/", spec.source),
        None => spec.source.clone(),
    }
}

/// `--path` as `config.toml` keeps it: none for the repository's root, and the leading `./` and
/// trailing `/` a shell's completion adds left off. An absolute path is refused before that, so
/// `/` is not taken for the root.
fn written_path(path: &str) -> Option<Result<String, String>> {
    if path.starts_with('/') {
        return Some(packages::check_path(path).map(|()| path.to_string()));
    }
    let path = path.strip_prefix("./").unwrap_or(path).trim_end_matches('/');
    if path.is_empty() || path == "." {
        return None;
    }
    Some(packages::check_path(path).map(|()| path.to_string()))
}

/// Refuses a commit with no manifest where `path` says the package is, naming the directories
/// of the commit that hold one, so a repository of several packages says how to add each.
fn find_manifest(repo: &Repo, commit: &str, path: Option<&str>) -> Result<(), String> {
    if repo.holds_manifest(commit, path) {
        return Ok(());
    }
    let (found, unnamed): (Vec<String>, Vec<String>) = repo
        .manifest_directories(commit)?
        .into_iter()
        .partition(|directory| packages::check_path(directory).is_ok());
    let listed: Vec<&str> = found.iter().take(DIRECTORIES).map(String::as_str).collect();
    let more = found.len() - listed.len();
    let more = if more > 0 { format!(", and {more} more") } else { String::new() };
    let mut offered = if found.is_empty() {
        String::new()
    } else {
        format!(
            ". These directories of it hold a package, which `--path <directory>` adds: {}{more}",
            listed.join(", ")
        )
    };
    if let Some(first) = unnamed.first() {
        let _ = write!(
            offered,
            ". {} more, such as {first:?}, cannot be added: `--path` takes a directory whose \
             name is letters, digits, `.`, `_` and `-`",
            unnamed.len()
        );
    }
    Err(format!("{}{offered}", no_manifest(path)))
}

fn no_manifest(path: Option<&str>) -> String {
    match path {
        Some(path) => format!("its directory {path}/ holds no {MANIFEST}"),
        None => format!("it has no {MANIFEST} at its root"),
    }
}

enum Outcome {
    Moved(Box<Prepared>),
    Kept,
    Refused,
}

/// What a refusal adds when putting the previous version back failed too.
fn undone(restored: Result<(), String>) -> String {
    match restored {
        Ok(()) => String::new(),
        Err(problem) => format!(
            ", and the version it replaced could not be put back ({problem}): `muster pkg \
             fetch` installs what config.toml pins"
        ),
    }
}

/// Whether git reads `source` as a URL rather than as a path: `scheme://...`, or the scp-like
/// `host:path` with no slash before its colon.
fn is_url(source: &str) -> bool {
    if source.contains("://") {
        return true;
    }
    match source.find(':') {
        Some(colon) => !source[..colon].contains('/'),
        None => false,
    }
}

/// What one kind of content gained, lost and changed between two versions.
#[derive(Debug, Default, PartialEq, Eq)]
struct Change {
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
}

impl Change {
    fn render(&self) -> String {
        let marked = [('+', &self.added), ('~', &self.changed), ('-', &self.removed)];
        marked
            .iter()
            .flat_map(|(mark, names)| names.iter().map(move |name| format!("{mark} {name}")))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn to_json(&self) -> Value {
        json!({ "added": self.added, "changed": self.changed, "removed": self.removed })
    }
}

/// What changed in each kind between `before`, when a version was installed, and `after`.
fn changes(before: Option<&Contents>, after: &Contents) -> Vec<(&'static str, Change)> {
    let empty = BTreeMap::new();
    KINDS
        .into_iter()
        .filter_map(|kind| {
            let old = before.and_then(|before| before.get(kind)).unwrap_or(&empty);
            let change = change(old, after.get(kind).unwrap_or(&empty));
            (change != Change::default()).then_some((kind, change))
        })
        .collect()
}

/// What `new` added, changed and removed of `old`, each a name with its digest.
fn change(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Change {
    Change {
        added: new.keys().filter(|name| !old.contains_key(*name)).cloned().collect(),
        changed: new
            .iter()
            .filter(|(name, digest)| old.get(*name).is_some_and(|was| was != *digest))
            .map(|(name, _)| name.clone())
            .collect(),
        removed: old.keys().filter(|name| !new.contains_key(*name)).cloned().collect(),
    }
}

/// A package's summary, what it holds and the helpers it ships, a line each.
fn describe(read: &Validated) -> String {
    let mut text = String::new();
    if let Some(summary) = &read.manifest.summary {
        let _ = writeln!(text, "{summary}");
    }
    for (kind, items) in read.contents.iter().filter(|(_, items)| !items.is_empty()) {
        let names: Vec<&str> = items.keys().map(String::as_str).collect();
        let _ = writeln!(text, "{kind}: {}", names.join(", "));
    }
    if !read.helpers.is_empty() {
        let paths: Vec<&str> = read.helpers.keys().map(String::as_str).collect();
        let _ = writeln!(text, "helpers: {}", paths.join(", "));
    }
    text
}

/// Whether the package installed at the pin config.toml gives still records another `replaces`
/// than the config lists, which harness detection reads until a fetch writes it.
fn replaces_pending(spec: Option<&PackageSpec>, found: Option<&packages::Installed>) -> bool {
    spec.zip(found).is_some_and(|(spec, found)| {
        found.record.is_at_pin(spec) && found.record.replaces != spec.replaces
    })
}

fn pending_note(name: &str) -> String {
    format!(
        "Harness detection still uses the `replaces` it was installed with; `muster pkg fetch \
         {name}` gives it config.toml's."
    )
}

/// A harness or plugin of Muster's own that a package holds one of the same name as.
struct Replacement {
    kind: &'static str,
    name: String,
    package: String,
    /// Whether `[packages.<name>] replaces` lists it, without which it is not loaded.
    listed: bool,
}

fn render_replacements(found: &[Replacement]) -> String {
    let mut text = String::new();
    for Replacement { kind, name, package, listed } in found {
        let what = if *kind == packages::HARNESSES { "harness" } else { "built-in plugin" };
        let _ = if *listed {
            writeln!(text, "Replaces Muster's own {what} {name}, as `replaces` allows.")
        } else {
            writeln!(
                text,
                "Not loaded: its {name} would replace Muster's own {what}. To let it, add \
                 `replaces = [\"{name}\"]` to {} in config.toml and run `muster pkg fetch`.",
                packages::block(package)
            )
        };
    }
    text
}

fn replacements_json(found: &[Replacement]) -> Value {
    found
        .iter()
        .map(|found| json!({ "kind": found.kind, "name": found.name, "listed": found.listed }))
        .collect()
}

fn contents_json(contents: &Contents) -> Value {
    contents
        .iter()
        .map(|(kind, items)| (kind.to_string(), json!(items.keys().collect::<Vec<_>>())))
        .collect()
}

fn package_json(spec: &PackageSpec, read: Option<&Validated>) -> Value {
    let mut document = json!({
        "name": spec.name,
        "source": spec.source,
        "path": spec.path,
        "commit": spec.commit,
        "branch": spec.branch,
        "auto_update": spec.auto_update,
    });
    if let Some(read) = read {
        add_read(&mut document, read);
    }
    document
}

/// Puts what [`store::validate`] read in a package into its JSON `document`.
fn add_read(document: &mut Value, read: &Validated) {
    document["summary"] = json!(read.manifest.summary);
    document["version"] = json!(read.manifest.version);
    document["contents"] = contents_json(&read.contents);
    document["helpers"] = json!(read.helpers.keys().collect::<Vec<_>>());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_a_url_when_git_would_read_one() {
        for url in [
            "https://example.com/w.git",
            "git@github.com:me/w.git",
            "ssh://host/w",
            "file:///tmp/w",
        ] {
            assert!(is_url(url), "{url}");
        }
        for path in ["~/src/w", "/abs/w", "../w", "./a:b/w", "w"] {
            assert!(!is_url(path), "{path}");
        }
    }

    #[test]
    fn a_change_says_what_was_added_changed_and_removed() {
        let contents = |items: &[(&'static str, &str, &str)]| {
            let mut contents = Contents::new();
            for (kind, name, digest) in items {
                contents
                    .entry(kind)
                    .or_default()
                    .insert((*name).to_string(), (*digest).to_string());
            }
            contents
        };
        let before = contents(&[
            ("harnesses", "kept", "a"),
            ("harnesses", "edited", "a"),
            ("themes", "gone", "a"),
        ]);
        let after = contents(&[
            ("harnesses", "kept", "a"),
            ("harnesses", "edited", "b"),
            ("harnesses", "new", "a"),
        ]);
        let found = changes(Some(&before), &after);
        let rendered: Vec<String> =
            found.iter().map(|(kind, change)| format!("{kind}: {}", change.render())).collect();
        assert_eq!(rendered, ["harnesses: + new, ~ edited", "themes: - gone"]);
    }
}
