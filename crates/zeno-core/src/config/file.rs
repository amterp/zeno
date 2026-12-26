//! Reading a config file as it sits on a machine: what its names lead to on disk, and the
//! plugin settings checked against what is installed there.
//!
//! The window and `zeno config check` both read the file through [`read`], so the check
//! refuses exactly what the window would.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use toml::de::{DeTable, DeValue};
use toml::{Table, Value};

use crate::input::Chord;
use crate::packages::{self, PackageSpec};

use super::{
    Config, ConfigScope, Diagnostic, ThemeFile, built_in_theme, check_plugin_settings,
    config_from_table, directory_path, flatten_keymap_entries, parse_table, schedules, theme,
};

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_INCLUDED_FILES: usize = 64;

/// Where a config file's names lead on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct Surroundings<'a> {
    /// The Zeno home, which holds installed themes and packages.
    pub zeno_home: Option<&'a Path>,
    /// The person's home, for an include or theme named `~/...`.
    pub home: Option<&'a Path>,
    /// The daemon data directory's `plugins/`, the built-in plugins. Without it plugin settings
    /// go unchecked, since every built-in plugin's settings would look like a misspelling.
    pub built_in_plugins: Option<&'a Path>,
}

#[derive(Debug)]
pub struct Read {
    pub config: Result<Config, ReadError>,
    pub watched_paths: BTreeSet<PathBuf>,
}

#[derive(Debug)]
pub enum ReadError {
    Root(io::Error),
    Refused(String),
}

/// Reads the config and records which files and directories can change the next read.
pub fn read(path: &Path, around: &Surroundings<'_>) -> Read {
    let mut loader = Loader::new(*around);
    let config = loader.read(path);
    Read { config, watched_paths: loader.watched_paths }
}

#[derive(Debug)]
pub struct PackageConfig {
    pub specs: Vec<PackageSpec>,
    pub included_in: BTreeMap<String, PathBuf>,
    pub root_specs: Vec<PackageSpec>,
}

/// Checks a proposed root file with the includes and theme resolution of its destination.
pub fn read_with_text(
    path: &Path,
    text: &str,
    around: &Surroundings<'_>,
) -> Result<Config, ReadError> {
    let path = std::path::absolute(path).map_err(ReadError::Root)?;
    Loader::new(*around).read_text(&path, text)
}

/// Reads package settings from the root document the package command is editing and its includes.
pub fn read_packages(
    text: &str,
    path: &Path,
    home: Option<&Path>,
) -> Result<PackageConfig, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let mut loader = Loader::new(Surroundings { home, ..Surroundings::default() });
    let root = parse_table(text)?;
    let (table, layers) = loader.compose(&path, text, root)?;
    let mut included_in = BTreeMap::new();
    for layer in layers.iter().filter(|layer| layer.path != path) {
        if let Some(packages) = layer.table.get("packages").and_then(Value::as_table) {
            for name in packages.keys() {
                included_in.insert(name.clone(), layer.path.clone());
            }
        }
    }
    let root_specs = match layers.last() {
        Some(root) => packages::read_layer(&root.table)?,
        None => Vec::new(),
    };
    Ok(PackageConfig { specs: packages::read(&table)?, included_in, root_specs })
}

struct Layer {
    path: PathBuf,
    table: Table,
    plugin_settings: String,
}

struct Loader<'a> {
    around: Surroundings<'a>,
    watched_paths: BTreeSet<PathBuf>,
    stack: Vec<PathBuf>,
    layers: Vec<Layer>,
    included_files: usize,
}

impl<'a> Loader<'a> {
    fn new(around: Surroundings<'a>) -> Self {
        Self {
            around,
            watched_paths: BTreeSet::new(),
            stack: Vec::new(),
            layers: Vec::new(),
            included_files: 0,
        }
    }

    fn read(&mut self, path: &Path) -> Result<Config, ReadError> {
        let path = std::path::absolute(path).map_err(ReadError::Root)?;
        self.watch_file(&path);
        let text = fs::read_to_string(&path).map_err(ReadError::Root)?;
        self.read_text(&path, &text)
    }

    fn read_text(&mut self, path: &Path, text: &str) -> Result<Config, ReadError> {
        let table = parse_table(text).map_err(|detail| in_file(path, &detail))?;
        let (merged, layers) = self.compose(path, text, table).map_err(ReadError::Refused)?;
        let theme_source = layers
            .iter()
            .rev()
            .find(|layer| layer.table.contains_key("theme"))
            .map_or(path, |layer| layer.path.as_path());
        let mut config = self.finish(&merged, path, theme_source, &layers).map_err(|error| {
            if layers.is_empty() {
                ReadError::Refused(file_diagnostic(path, text, &error))
            } else {
                ReadError::Refused(in_layers(&error.detail, &layers, &[]))
            }
        })?;
        if !layers.is_empty()
            && let Some(section) = config.refused_sections.first()
        {
            let keys = if section.section == "text" { &["text"][..] } else { &["keymap", "text"] };
            return Err(ReadError::Refused(in_layers(
                &format!("[{}]: {}", section.section, section.detail),
                &layers,
                keys,
            )));
        }
        config.include_count = u32::try_from(self.included_files).unwrap_or(u32::MAX);
        Ok(config)
    }

    fn compose(
        &mut self,
        path: &Path,
        text: &str,
        mut table: Table,
    ) -> Result<(Table, Vec<Layer>), String> {
        let includes =
            take_includes(&mut table).map_err(|error| file_diagnostic(path, text, &error))?;
        if includes.is_empty() {
            return Ok((table, Vec::new()));
        }

        self.stack.push(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
        self.load_layer(path, text, table, includes)?;
        let layers = std::mem::take(&mut self.layers);
        let mut merged = Table::new();
        for layer in &layers {
            merge_table(&mut merged, &layer.table, true);
        }
        Ok((merged, layers))
    }

    fn finish(
        &mut self,
        table: &Table,
        root_path: &Path,
        theme_source: &Path,
        layers: &[Layer],
    ) -> Result<Config, Diagnostic> {
        let around = self.around;
        let mut config = config_from_table(
            table,
            ConfigScope::Complete,
            |name| {
                resolve_theme_with(name, theme_source, &around, |path| {
                    self.watch_file(path);
                    read_theme(path)
                })
            },
            packages::read,
        )?;
        if !config.links.is_empty() {
            let source = layers
                .iter()
                .rev()
                .find(|layer| layer.table.contains_key("links"))
                .map_or(root_path, |layer| layer.path.as_path());
            for link in &mut config.links {
                link.file = Some(source.to_path_buf());
            }
        }
        config.check_quick_terminal_hotkey()?;
        schedules::check_targets(&config)?;
        if let Some(built_in) = self.around.built_in_plugins.filter(|plugins| plugins.is_dir()) {
            let installed = installed_plugins(&config, root_path, built_in, self.around.zeno_home);
            for layer in layers {
                check_plugin_settings(&layer.plugin_settings, &installed)
                    .map_err(|detail| format!("{}: {detail}", layer.path.display()))?;
            }
            check_plugin_settings(&config.panes.plugin_settings, &installed)?;
        }
        Ok(config)
    }

    fn load_layer(
        &mut self,
        path: &Path,
        text: &str,
        mut table: Table,
        includes: Vec<String>,
    ) -> Result<(), String> {
        let checked = config_from_table(
            &table,
            ConfigScope::Layer,
            |_| Ok(built_in_theme(theme::DEFAULT_THEME).expect("the default theme is built in")),
            packages::read_layer,
        )
        .and_then(|config| match config.refused_sections.first() {
            Some(section) => Err(format!("[{}]: {}", section.section, section.detail).into()),
            None => Ok(config.panes.plugin_settings),
        });
        let plugin_settings = checked.map_err(|error| file_diagnostic(path, text, &error))?;
        for section in ["keymap", "global_keymap"] {
            if let Some(Value::Table(keymap)) = table.get_mut(section) {
                *keymap = flatten_keymap_entries(keymap)
                    .into_iter()
                    .map(|(action, value)| (action, value.clone()))
                    .collect();
            }
        }
        for entry in includes {
            let (name, optional) =
                entry.strip_prefix('?').map_or((entry.as_str(), false), |name| (name, true));
            let matches = self
                .matches(name, path, optional)
                .map_err(|detail| format!("{}: include {entry:?}: {detail}", path.display()))?;
            for included in matches {
                self.load_included(&included, optional)?;
            }
        }
        self.layers.push(Layer { path: path.to_path_buf(), table, plugin_settings });
        Ok(())
    }

    fn load_included(&mut self, path: &Path, optional: bool) -> Result<(), String> {
        self.watch_file(path);
        let canonical = match fs::canonicalize(path) {
            Ok(canonical) => canonical,
            Err(error) if optional && error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!("Could not open included config {}: {error}.", path.display()));
            }
        };
        if self.stack.contains(&canonical) {
            let trace = self
                .stack
                .iter()
                .chain([&canonical])
                .map(|file| file.display().to_string())
                .collect::<Vec<_>>()
                .join(" -> ");
            return Err(format!("Config include cycle: {trace}."));
        }
        if self.stack.len() > MAX_INCLUDE_DEPTH {
            return Err(format!(
                "Config include nesting exceeds {MAX_INCLUDE_DEPTH} at {}.",
                path.display()
            ));
        }
        if self.included_files == MAX_INCLUDED_FILES {
            return Err(format!(
                "Config includes more than {MAX_INCLUDED_FILES} files at {}.",
                path.display()
            ));
        }
        let metadata = fs::metadata(&canonical).map_err(|error| {
            format!("Could not inspect included config {}: {error}.", path.display())
        })?;
        if !metadata.is_file() {
            return Err(format!("Included config {} is not a regular file.", path.display()));
        }
        let text = match fs::read_to_string(&canonical) {
            Ok(text) => text,
            Err(error) if optional && error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!("Could not read included config {}: {error}.", path.display()));
            }
        };
        self.included_files += 1;
        let locate = |detail| format!("{}: {detail}", path.display());
        let mut table = parse_table(&text).map_err(locate)?;
        let includes =
            take_includes(&mut table).map_err(|error| file_diagnostic(path, &text, &error))?;
        self.stack.push(canonical);
        let loaded = self.load_layer(path, &text, table, includes);
        self.stack.pop();
        loaded
    }

    fn matches(
        &mut self,
        name: &str,
        including: &Path,
        optional: bool,
    ) -> Result<Vec<PathBuf>, String> {
        if name.trim().is_empty() {
            return Err("Give the path of a config file.".into());
        }
        let (mut directory, relative) = if name.starts_with("~/") {
            let home =
                self.around.home.ok_or_else(|| "Cannot find HOME to expand '~/'.".to_string())?;
            (home.to_path_buf(), Path::new(name).strip_prefix("~").expect("starts with ~/"))
        } else {
            (including.parent().unwrap_or_else(|| Path::new("")).to_path_buf(), Path::new(name))
        };
        let mut components = relative.components();
        let Some(pattern) = components.by_ref().find(|component| {
            let component = component.as_os_str();
            let wildcard = component.as_encoded_bytes().contains(&b'*');
            if !wildcard {
                directory.push(component);
            }
            wildcard
        }) else {
            return Ok(vec![directory]);
        };
        let suffix = components.as_path();
        if suffix.as_os_str().as_encoded_bytes().contains(&b'*') {
            return Err("A glob may use '*' in only one path component.".into());
        }
        self.watch_directory(&directory);
        let listing = match fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) if optional && error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("Could not list {}: {error}.", directory.display())),
        };
        let mut matches = Vec::new();
        for entry in listing {
            let entry = entry
                .map_err(|error| format!("Could not list {}: {error}.", directory.display()))?;
            if !star_matches(pattern.as_os_str(), &entry.file_name()) {
                continue;
            }
            let file = entry.path();
            let file = if suffix.as_os_str().is_empty() {
                file
            } else {
                let kind = fs::metadata(&file).map(|metadata| metadata.is_dir());
                match kind {
                    Ok(false) => continue,
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(format!("Could not inspect {}: {error}.", file.display()));
                    }
                    Ok(true) => (),
                }
                let file = file.join(suffix);
                self.watch_file(&file);
                match fs::symlink_metadata(&file) {
                    Ok(_) => (),
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(format!("Could not inspect {}: {error}.", file.display()));
                    }
                }
                file
            };
            matches.push(file);
            if matches.len() > MAX_INCLUDED_FILES {
                return Err(format!("Config includes more than {MAX_INCLUDED_FILES} files."));
            }
        }
        if matches.is_empty() && !optional {
            return Err(format!("No files match {name:?}."));
        }
        matches.sort();
        Ok(matches)
    }

    fn watch_file(&mut self, path: &Path) {
        self.watched_paths.insert(path.to_path_buf());
        if let Some(parent) = path.parent() {
            self.watch_directory(parent);
        }
        if let Ok(canonical) = fs::canonicalize(path) {
            if let Some(parent) = canonical.parent() {
                self.watched_paths.insert(parent.to_path_buf());
            }
            self.watched_paths.insert(canonical);
        }
    }

    fn watch_directory(&mut self, directory: &Path) {
        if let Some(existing) = directory.ancestors().find(|ancestor| ancestor.is_dir()) {
            self.watched_paths.insert(existing.to_path_buf());
            if let Ok(canonical) = fs::canonicalize(existing) {
                self.watched_paths.insert(canonical);
            }
        }
    }
}

fn in_file(path: &Path, detail: &str) -> ReadError {
    ReadError::Refused(format!("{}: {detail}", path.display()))
}

fn file_diagnostic(path: &Path, text: &str, error: &Diagnostic) -> String {
    let detail = &error.detail;
    match setting_line(text, &error.keys) {
        Some(line) => format!("{}:{line}: {detail}", path.display()),
        None => format!("{}: {detail}", path.display()),
    }
}

fn setting_line(text: &str, keys: &[String]) -> Option<usize> {
    let (last, parents) = keys.split_last()?;
    // Retain spans only for a refusal tied to a key in a single source file.
    let document = DeTable::parse(text).ok()?;
    let mut table = document.get_ref();
    for parent in parents {
        let value = table.iter().find(|(key, _)| key.get_ref().as_ref() == parent.as_str())?.1;
        let DeValue::Table(child) = value.get_ref() else { return None };
        table = child;
    }
    let key = table.keys().find(|key| key.get_ref().as_ref() == last.as_str())?;
    Some(text[..key.span().start].bytes().filter(|byte| *byte == b'\n').count() + 1)
}

fn in_layers(detail: &str, layers: &[Layer], keys: &[&str]) -> String {
    let paths: BTreeSet<_> = layers
        .iter()
        .filter(|layer| keys.is_empty() || keys.iter().any(|key| layer.table.contains_key(*key)))
        .map(|layer| layer.path.display().to_string())
        .collect();
    format!("{detail} Config files: {}.", paths.into_iter().collect::<Vec<_>>().join(", "))
}

fn take_includes(table: &mut Table) -> Result<Vec<String>, Diagnostic> {
    let Some(includes) = table.remove("include") else { return Ok(Vec::new()) };
    let invalid = || {
        Diagnostic::setting(
            "`include` must be an array of paths, such as [\"?local.toml\"].".to_string(),
            "include",
        )
    };
    let Value::Array(includes) = includes else { return Err(invalid()) };
    includes
        .into_iter()
        .map(|entry| match entry {
            Value::String(path) if !path.trim().is_empty() => Ok(path),
            _ => Err(invalid()),
        })
        .collect()
}

fn star_matches(pattern: &OsStr, name: &OsStr) -> bool {
    let pattern = pattern.as_encoded_bytes();
    let name = name.as_encoded_bytes();
    if name.starts_with(b".") && !pattern.starts_with(b".") {
        return false;
    }
    let mut parts = pattern.split(|byte| *byte == b'*');
    let prefix = parts.next().unwrap_or_default();
    let suffix = parts.next_back().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(prefix).and_then(|name| name.strip_suffix(suffix))
    else {
        return false;
    };
    for part in parts.filter(|part| !part.is_empty()) {
        let Some(index) = rest.windows(part.len()).position(|window| window == part) else {
            return false;
        };
        rest = &rest[index + part.len()..];
    }
    true
}

fn merge_table(base: &mut Table, layer: &Table, root: bool) {
    for (key, value) in layer {
        match (base.get_mut(key), value) {
            (Some(Value::Table(base)), Value::Table(layer)) if root && key == "text" => {
                let chords: BTreeSet<_> =
                    layer.keys().filter_map(|key| Chord::parse(key).ok()).collect();
                base.retain(|key, _| !Chord::parse(key).is_ok_and(|chord| chords.contains(&chord)));
                base.extend(layer.clone());
            }
            (Some(Value::Table(base)), Value::Table(layer)) => merge_table(base, layer, false),
            (Some(Value::Array(base)), Value::Array(layer))
                if root && matches!(key.as_str(), "daemon" | "directory" | "schedule") =>
            {
                for entry in layer {
                    let id = entry_key(key, entry);
                    if let Some(earlier) =
                        base.iter_mut().find(|earlier| entry_key(key, earlier) == id)
                    {
                        *earlier = entry.clone();
                    } else {
                        base.push(entry.clone());
                    }
                }
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

fn entry_key<'a>(key: &str, entry: &'a Value) -> Option<&'a str> {
    match key {
        "daemon" | "schedule" => entry.get("id")?.as_str(),
        "directory" => entry.get("path")?.as_str().map(directory_path),
        _ => None,
    }
}

/// The theme a config file's `theme` names: a path, relative to the file or under `~/`, or the
/// name of an installed or built-in theme.
pub fn resolve_theme(
    name: &str,
    config: &Path,
    around: &Surroundings<'_>,
) -> Result<ThemeFile, String> {
    resolve_theme_with(name, config, around, read_theme)
}

fn resolve_theme_with(
    name: &str,
    config: &Path,
    around: &Surroundings<'_>,
    read: impl FnOnce(&Path) -> Result<ThemeFile, String>,
) -> Result<ThemeFile, String> {
    let path = Path::new(name);
    if let Ok(relative) = path.strip_prefix("~/") {
        let home =
            around.home.ok_or_else(|| format!("Cannot find HOME to open theme {name:?}."))?;
        return read(&home.join(relative));
    }
    if path.is_absolute()
        || name.contains('/')
        || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        let directory = config.parent().unwrap_or_else(|| Path::new(""));
        return read(&directory.join(path));
    }

    theme::find_theme_with(name, around.zeno_home, read)?.ok_or_else(|| {
        format!("No theme named {name:?}. Check the theme name or give the path to its TOML file.")
    })
}

fn read_theme(path: &Path) -> Result<ThemeFile, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(ThemeFile::new(path.display().to_string(), text)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Err(format!("Theme file {} does not exist.", path.display()))
        }
        Err(error) => Err(format!("Could not read theme file {}: {error}.", path.display())),
    }
}

/// The plugins whose settings `config` may set, in the order a daemon layers them, a later one
/// replacing an earlier one of the same name: built-in, then packages, then the `plugins/`
/// beside the file. A package's plugin takes a built-in one's place only where its package's
/// `replaces` lists the name, as the daemon decides.
fn installed_plugins(
    config: &Config,
    path: &Path,
    built_in: &Path,
    zeno_home: Option<&Path>,
) -> crate::plugin_code::Installed {
    let local: Option<PathBuf> = path.parent().map(|directory| directory.join("plugins"));
    let packages =
        zeno_home.map(|home| packages::installed(&packages::root(home))).unwrap_or_default();
    let mut installed = crate::plugin_code::installed(&[built_in]);
    let shipped_names: Vec<String> = installed.keys().cloned().collect();
    // The first package's plugin of a name is the one pushed, as `PluginCode::read` keeps it.
    let mut pushed: Vec<String> = Vec::new();
    for package in &packages {
        let offered = crate::plugin_code::installed(&[package.kind(packages::PLUGINS).as_path()]);
        for (name, settings) in offered {
            if pushed.contains(&name) {
                continue;
            }
            pushed.push(name.clone());
            let listed = config.packages.iter().find(|spec| spec.name == package.record.name);
            let may_replace = listed.map_or_else(
                || package.record.may_replace(&name),
                |spec| spec.replaces.contains(&name),
            );
            if !shipped_names.contains(&name) || may_replace {
                installed.insert(name, settings);
            }
        }
    }
    installed.extend(crate::plugin_code::installed(
        &local.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
    ));
    installed
}
