//! Packages: repositories a person named in `config.toml`'s `[packages]`, each pinned to a
//! commit, holding any of `harnesses/`, `plugins/` and `themes/` (Fencil:
//! `package-fetching-and-pinning`). A package is a repository's root, or one directory of it
//! when the repository holds several (`package-subdirectories`).
//!
//! What this module knows is what every reader shares: what `[packages]` may say, and how an
//! installed package lies on disk. Fetching is the CLI's, since only a person's command fetches.
//!
//! A package's name may carry its author's namespace, `alice/widgets` (`package-namespaces`). On
//! disk it is [`directory_name`], `alice.widgets`, since no name holds a `.`.
//!
//! `~/.muster/packages/<name>` is a link to `.versions/<name>/<version>/`, an export of the
//! package at one commit with [`RECORD`] beside its files. A version is named by its commit, with
//! a digest of the package's directory after it for a package in a directory of its repository. Replacing a package renames a new link over the old
//! one, so a reader finds one version or the other. The names starting with a dot under
//! `packages/` are the store, and are never read as packages.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The manifest at a package's root: the repository's, or the directory's that holds it.
pub const MANIFEST: &str = "muster-package.toml";

/// The record an install leaves at an installed package's root, naming what it is. Hidden, so
/// nothing that reads a package's directories takes it for one.
pub const RECORD: &str = ".muster-package";

/// What each kind of content is called inside a package.
pub const HARNESSES: &str = "harnesses";
pub const PLUGINS: &str = "plugins";
pub const THEMES: &str = "themes";

/// The keys a `[packages.<name>]` block may carry.
const SPEC_KEYS: [&str; 6] = ["source", "path", "commit", "branch", "auto_update", "replaces"];

/// One `[packages.<name>]` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSpec {
    pub name: String,
    /// A git URL, or the path of a git repository on this machine.
    pub source: String,
    /// The directory of the repository the package is in, relative to its root; the root when
    /// none. Always passes [`check_path`].
    pub path: Option<String>,
    /// The commit the package is pinned to, as 40 or 64 hex digits.
    pub commit: String,
    /// The branch `muster pkg update` moves the pin along; the source's default when none.
    pub branch: Option<String>,
    /// Whether the app updates the package when it launches. Off unless the block says so.
    pub auto_update: bool,
    /// The harness ids, plugin names and plugin command names the package may take from a
    /// lower layer: Muster's own harnesses and its built-in plugins. One it takes without being
    /// listed here is not loaded.
    pub replaces: Vec<String>,
}

/// Reads `[packages]` from a config file's root table: none when it is absent.
pub fn read(root: &toml::Table) -> Result<Vec<PackageSpec>, String> {
    read_specs(root, true)
}

pub(crate) fn check_layer(root: &toml::Table) -> Result<(), String> {
    read_specs(root, false).map(|_| ())
}

fn read_specs(root: &toml::Table, require_pin: bool) -> Result<Vec<PackageSpec>, String> {
    let Some(value) = root.get("packages") else { return Ok(Vec::new()) };
    let refused = |problem: String| {
        format!(
            "{problem} None of the file was applied. Each package is a block, \
             `[packages.<name>]`, with `source` and `commit`; `muster pkg add` writes one."
        )
    };
    let table = value
        .as_table()
        .ok_or_else(|| refused("`packages` in the config file is not a table.".into()))?;
    let mut specs = Vec::new();
    for (name, block) in table {
        let scope = format!("the config file's {}", self::block(name));
        check_name(name).map_err(|problem| refused(format!("{scope}: {problem}.")))?;
        let block = block
            .as_table()
            .ok_or_else(|| refused(format!("{scope} is not a block of settings.")))?;
        // No key of a block takes a table, so one is a namespaced name written as nested
        // tables, `[packages.alice.path]` included.
        if let Some(nested) = block.iter().find(|(_, value)| value.is_table()).map(|(key, _)| key) {
            return Err(refused(format!(
                "{scope} holds a table called {nested:?}. A package whose name has a namespace \
                 is one block with its name in quotes: {}.",
                self::block(&format!("{name}/{nested}"))
            )));
        }
        if let Some(unknown) = block.keys().find(|key| !SPEC_KEYS.contains(&key.as_str())) {
            return Err(refused(format!(
                "{scope} has a key called {unknown:?}, which Muster does not read. Known keys \
                 there: {}.",
                SPEC_KEYS.join(", ")
            )));
        }
        let text = |key: &str| -> Result<Option<String>, String> {
            match block.get(key) {
                None => Ok(None),
                Some(toml::Value::String(text)) if !text.trim().is_empty() => {
                    Ok(Some(text.clone()))
                }
                Some(_) => {
                    Err(refused(format!("{scope} sets `{key}` to something other than text.")))
                }
            }
        };
        let source = text("source")?;
        if let Some(source) = &source {
            check_source(source).map_err(|problem| refused(format!("{scope}: {problem}.")))?;
        } else if require_pin {
            return Err(refused(format!("{scope} has no `source`.")));
        }
        let path = text("path")?;
        if let Some(path) = &path {
            check_path(path).map_err(|problem| refused(format!("{scope}: {problem}.")))?;
        }
        let commit = text("commit")?;
        if let Some(commit) = &commit
            && !is_commit(commit)
        {
            return Err(refused(format!(
                "{scope} pins `commit` to {commit:?}, which is not a whole commit id: 40 or 64 \
                 lowercase hex digits."
            )));
        }
        if require_pin && commit.is_none() {
            return Err(refused(format!("{scope} has no `commit`.")));
        }
        let auto_update = match block.get("auto_update") {
            None => false,
            Some(toml::Value::Boolean(on)) => *on,
            Some(_) => {
                return Err(refused(format!(
                    "{scope} sets `auto_update` to something other than \
                                            true or false."
                )));
            }
        };
        let replaces = match block.get("replaces") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    refused(format!("{scope} lists something other than text in `replaces`."))
                })?,
            Some(_) => {
                return Err(refused(format!(
                    "{scope} sets `replaces` to something other than a list of names."
                )));
            }
        };
        let branch = text("branch")?;
        if let (Some(source), Some(commit)) = (source, commit) {
            specs.push(PackageSpec {
                name: name.clone(),
                source,
                path,
                commit,
                branch,
                auto_update,
                replaces,
            });
        }
    }
    Ok(specs)
}

/// Why `name` cannot name a package, if it cannot: `[<namespace>/]<name>`, each part
/// `[a-z][a-z0-9_-]{0,63}`, so [`directory_name`] is a directory name on every machine and the
/// name is a word in a command.
pub fn check_name(name: &str) -> Result<(), String> {
    let part_ok = |part: &str| {
        let mut chars = part.chars();
        let first_ok = chars.next().is_some_and(|first| first.is_ascii_lowercase());
        let rest_ok =
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        first_ok && rest_ok && part.len() <= 64
    };
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() <= 2 && parts.iter().all(|part| part_ok(part)) {
        return Ok(());
    }
    Err(format!(
        "{name:?} is not a package name: a lowercase letter, then up to 63 lowercase letters, \
         digits, `_` or `-`, with an optional namespace of the same form and a `/` before it, \
         as in alice/widgets"
    ))
}

/// The name of the directories the package `name` is kept in: its name, with the `/` after a
/// namespace made a `.`, which no package name holds, so `alice/widgets` and a package called
/// `widgets` can never share one.
pub fn directory_name(name: &str) -> String {
    name.replace('/', ".")
}

/// How `config.toml` spells the package's block: `[packages.widgets]`, or
/// `[packages."alice/widgets"]` for a name with a namespace, which TOML reads as a key only in
/// quotes.
pub fn block(name: &str) -> String {
    if name.contains('/') { format!("[packages.\"{name}\"]") } else { format!("[packages.{name}]") }
}

/// Why `source` cannot be a package's source, if it cannot. git reads an argument starting with
/// `-` as an option wherever it stands, and `--upload-pack=<command>` makes it run the command.
pub fn check_source(source: &str) -> Result<(), String> {
    if source.starts_with('-') {
        return Err(format!(
            "{source:?} is not a package source: a source may not start with `-`, which git reads \
             as an option"
        ));
    }
    Ok(())
}

/// Why `path` cannot name the directory a package is in, if it cannot: parts of ASCII letters,
/// digits, `.`, `_` and `-`, joined by `/`, none of them `.` or `..`. So it stays inside the
/// repository, and no `#`, `:` or space can make it read as something else in a git argument or
/// in [`Record::origin`].
pub fn check_path(path: &str) -> Result<(), String> {
    let part_ok = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    if path.split('/').all(part_ok) {
        return Ok(());
    }
    Err(format!(
        "{path:?} is not a directory of the repository: parts of letters, digits, `.`, `_` or \
         `-`, joined by `/`, with no part `.` or `..`, and no `/` at either end"
    ))
}

/// Whether `text` is a whole commit id, SHA-1 or SHA-256.
pub fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Where packages are installed, under a Muster home.
pub fn root(muster_home: &Path) -> PathBuf {
    muster_home.join("packages")
}

/// What an install records about the package it installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub source: String,
    /// The directory of the repository the package was installed from; its root when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub commit: String,
    /// What `[packages.<name>] replaces` listed when the record was last written: kept here,
    /// beside the files, so a daemon that never reads config.toml knows it too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
}

impl Record {
    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// Reads the record at the root of the installed package `directory`.
    pub fn read(directory: &Path) -> Option<Record> {
        let text = muster_adapters::directory::read_regular(&directory.join(RECORD)).ok()?;
        toml::from_str(&text).ok()
    }

    /// Whether `[packages.<name>] replaces` lists `name`.
    pub fn may_replace(&self, name: &str) -> bool {
        self.replaces.iter().any(|listed| listed == name)
    }

    /// Where the package's files came from: its source, and `#<path>` after it for a package in
    /// a directory of its repository, so two packages of one repository never share an origin.
    pub fn origin(&self) -> String {
        match &self.path {
            Some(path) => format!("{}#{path}", self.source),
            None => self.source.clone(),
        }
    }

    /// Whether this is the commit and directory `spec` pins: what makes an install current.
    pub fn is_at_pin(&self, spec: &PackageSpec) -> bool {
        self.commit == spec.commit && self.path == spec.path
    }

    /// The commit as a person reads it: its first 12 digits.
    pub fn short(&self) -> &str {
        short(&self.commit)
    }

    /// `name@commit`, shortened: how every listing names a package's version.
    pub fn label(&self) -> String {
        format!("{}@{}", self.name, self.short())
    }
}

pub fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// A package installed under some root, by the link that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `<root>/<name>`, which the readers follow.
    pub directory: PathBuf,
    pub record: Record,
}

impl Installed {
    /// Where its content of one kind is: `harnesses/`, `plugins/` or `themes/`.
    pub fn kind(&self, kind: &str) -> PathBuf {
        self.directory.join(kind)
    }
}

/// Every package installed under `root` whose record names it, in name order. A directory
/// without a record, or with one naming another package, is not an install and is passed
/// over: whatever put it there, no install did.
pub fn installed(root: &Path) -> Vec<Installed> {
    let Ok(found) = muster_adapters::directory::directories(root) else { return Vec::new() };
    found
        .into_iter()
        .filter_map(|directory| {
            let record = Record::read(&directory)?;
            let named = check_name(&record.name).is_ok()
                && directory.file_name()?.to_str()? == directory_name(&record.name);
            named.then_some(Installed { directory, record })
        })
        .collect()
}

/// One package's harness directories, as harness detection reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessLayer {
    /// `widgets@0123456789ab`.
    pub label: String,
    /// Its `harnesses/` directory.
    pub directory: PathBuf,
    pub replaces: Vec<String>,
}

/// The `harnesses/` directory of every package under each of `roots`, in that order: what
/// harness detection reads as the package layer, lowest first.
pub fn harness_directories(roots: &[Option<&Path>]) -> Vec<HarnessLayer> {
    roots
        .iter()
        .flatten()
        .flat_map(|root| installed(root))
        .map(|package| HarnessLayer {
            label: package.record.label(),
            directory: package.kind(HARNESSES),
            replaces: package.record.replaces,
        })
        .collect()
}

/// A plugin an installed package holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagePlugin {
    pub package: Record,
    /// The plugin's directory: `plugins/<name>/`.
    pub directory: PathBuf,
}

/// Every plugin directory the packages installed under `muster_home` hold, by package then by
/// directory name: what the app pushes to a daemon as the `package` layer, each with the
/// package and commit it came from.
pub fn plugin_sources(muster_home: &Path) -> Vec<PackagePlugin> {
    installed(&root(muster_home))
        .into_iter()
        .flat_map(|package| {
            let directories =
                muster_adapters::directory::directories(&package.kind(PLUGINS)).unwrap_or_default();
            let record = package.record;
            directories
                .into_iter()
                .map(move |directory| PackagePlugin { package: record.clone(), directory })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn parsed(text: &str) -> Result<Vec<PackageSpec>, String> {
        read(&text.parse::<toml::Table>().unwrap())
    }

    #[test]
    fn a_package_block_reads_with_its_defaults() {
        let specs = parsed(&format!(
            "[packages.widgets]\nsource = \"https://example.com/w.git\"\ncommit = \"{SHA}\"\n\
             [packages.mine]\nsource = \"~/src/mine\"\ncommit = \"{SHA}\"\nbranch = \"dev\"\n\
             auto_update = true\n"
        ))
        .unwrap();
        assert_eq!(specs.len(), 2);
        let widgets = specs.iter().find(|spec| spec.name == "widgets").unwrap();
        assert_eq!((widgets.branch.as_deref(), widgets.auto_update), (None, false));
        let mine = specs.iter().find(|spec| spec.name == "mine").unwrap();
        assert_eq!((mine.branch.as_deref(), mine.auto_update), (Some("dev"), true));
    }

    #[test]
    fn a_package_block_lists_what_it_replaces() {
        let specs = parsed(&format!(
            "[packages.widgets]\nsource = \"x\"\ncommit = \"{SHA}\"\nreplaces = [\"claude\", \"stalls\"]\n"
        ))
        .unwrap();
        assert_eq!(specs[0].replaces, ["claude", "stalls"]);
        for (value, said) in [("\"claude\"", "a list of names"), ("[1]", "other than text")] {
            let text =
                format!("[packages.a]\nsource = \"x\"\ncommit = \"{SHA}\"\nreplaces = {value}\n");
            let refusal = parsed(&text).unwrap_err();
            assert!(refusal.contains(said), "{refusal}");
        }
    }

    #[test]
    fn a_package_block_is_refused_for_what_would_be_misread() {
        for (text, said) in [
            (format!("[packages.Bad]\nsource = \"x\"\ncommit = \"{SHA}\""), "not a package name"),
            (format!("[packages.a]\ncommit = \"{SHA}\""), "has no `source`"),
            ("[packages.a]\nsource = \"x\"\ncommit = \"main\"".into(), "not a whole commit id"),
            (
                format!("[packages.a]\nsource = \"--upload-pack=touch m\"\ncommit = \"{SHA}\""),
                "may not start with `-`",
            ),
            (format!("[packages.a]\nsource = \"x\"\ncommit = \"{SHA}\"\nauto = 1"), "\"auto\""),
            (
                format!("[packages.a]\nsource = \"x\"\ncommit = \"{SHA}\"\nauto_update = 1"),
                "true or false",
            ),
            ("packages = 3".into(), "not a table"),
        ] {
            let refused = parsed(&text).unwrap_err();
            assert!(refused.contains(said), "{text}: {refused}");
            assert!(refused.contains("None of the file was applied"), "{refused}");
        }
    }

    #[test]
    fn a_package_block_names_the_directory_its_package_is_in() {
        let specs = parsed(&format!(
            "[packages.widgets]\nsource = \"x\"\npath = \"pkgs/widgets\"\ncommit = \"{SHA}\"\n"
        ))
        .unwrap();
        assert_eq!(specs[0].path.as_deref(), Some("pkgs/widgets"));
        let refused = parsed(&format!(
            "[packages.widgets]\nsource = \"x\"\npath = \"../w\"\ncommit = \"{SHA}\"\n"
        ))
        .unwrap_err();
        assert!(refused.contains("not a directory of the repository"), "{refused}");
    }

    /// A path stays inside the repository, and holds nothing a git argument or an origin would
    /// read as something else.
    #[test]
    fn a_path_is_a_relative_directory_inside_the_repository() {
        for path in ["widgets", "pkgs/widgets", ".muster/w", "a.b_c-d/E1"] {
            assert_eq!(check_path(path), Ok(()), "{path}");
        }
        for path in
            ["", ".", "..", "a/../b", "/abs", "a//b", "a/", "./a", "a b", "a#b", "a:b", "a\\b"]
        {
            assert!(check_path(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn a_package_in_a_directory_has_an_origin_of_its_own() {
        let mut record = Record {
            name: "widgets".into(),
            source: "~/src/things".into(),
            path: None,
            commit: SHA.into(),
            replaces: Vec::new(),
        };
        assert_eq!(record.origin(), "~/src/things");
        record.path = Some("widgets".into());
        assert_eq!(record.origin(), "~/src/things#widgets");
    }

    #[test]
    fn a_package_name_may_carry_one_namespace() {
        for name in ["widgets", "alice/widgets", "a-1/w_2"] {
            assert_eq!(check_name(name), Ok(()), "{name}");
        }
        for name in ["alice/", "/w", "a/b/c", "Alice/w", "a/../b", "../w", "a\\w", "a.w", ""] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        assert_eq!(directory_name("alice/widgets"), "alice.widgets");
        assert_eq!(block("widgets"), "[packages.widgets]");
        assert_eq!(block("alice/widgets"), "[packages.\"alice/widgets\"]");
    }

    /// A namespaced package is one block with its name in quotes; the nested tables TOML makes of
    /// `[packages.alice.widgets]` are refused with the spelling that works.
    #[test]
    fn a_namespaced_package_is_one_quoted_block() {
        let block = format!("source = \"x\"\ncommit = \"{SHA}\"\n");
        let specs = parsed(&format!("[packages.\"alice/widgets\"]\n{block}")).unwrap();
        assert_eq!(specs[0].name, "alice/widgets");
        let refused = parsed(&format!("[packages.alice.widgets]\n{block}")).unwrap_err();
        assert!(refused.contains("[packages.\"alice/widgets\"]"), "{refused}");
        let refused = parsed(&format!("[packages.alice.path]\n{block}")).unwrap_err();
        assert!(refused.contains("[packages.\"alice/path\"]"), "{refused}");
    }

    fn scratch(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("muster-packages-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn install(home: &Path, name: &str, plugins: &[&str]) {
        let version = root(home).join(".versions").join(directory_name(name)).join(SHA);
        for plugin in plugins {
            std::fs::create_dir_all(version.join(PLUGINS).join(plugin)).unwrap();
        }
        std::fs::create_dir_all(&version).unwrap();
        let record = Record {
            name: name.into(),
            source: "src".into(),
            path: None,
            commit: SHA.into(),
            replaces: Vec::new(),
        };
        std::fs::write(version.join(RECORD), record.to_toml()).unwrap();
        std::os::unix::fs::symlink(&version, root(home).join(directory_name(name))).unwrap();
    }

    /// The store and a directory no install made are passed over; each plugin carries its
    /// package and commit.
    #[test]
    fn installed_packages_are_read_through_their_links_with_their_records() {
        let home = scratch("installed");
        install(&home, "beta", &["two"]);
        install(&home, "alpha", &["one", "three"]);
        install(&home, "alice/widgets", &[]);
        std::fs::create_dir_all(root(&home).join("stray/plugins/x")).unwrap();
        // A record naming a namespaced package under its name's own spelling is no install.
        std::os::unix::fs::symlink(
            root(&home).join("alice.widgets"),
            root(&home).join("alice-widgets"),
        )
        .unwrap();
        let names: Vec<_> =
            installed(&root(&home)).into_iter().map(|package| package.record.name).collect();
        assert_eq!(names, ["alice/widgets", "alpha", "beta"]);
        let plugins: Vec<_> = plugin_sources(&home)
            .into_iter()
            .map(|plugin| {
                format!(
                    "{} {}",
                    plugin.package.label(),
                    plugin.directory.file_name().unwrap().to_string_lossy()
                )
            })
            .collect();
        assert_eq!(
            plugins,
            ["alpha@0123456789ab one", "alpha@0123456789ab three", "beta@0123456789ab two"]
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
