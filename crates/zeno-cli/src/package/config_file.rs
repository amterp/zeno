//! `config.toml`, edited where `[packages]` is and nowhere else: a person's comments, order and
//! spacing stay as they wrote them.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table, value};
use zeno_core::config::{self, PackageConfig};
use zeno_core::packages::PackageSpec;

pub(crate) struct ConfigFile {
    /// The file as named: `$ZENO_CONFIG`, else `config.toml` in Zeno's home.
    path: PathBuf,
    home: Option<PathBuf>,
    document: DocumentMut,
    packages: PackageConfig,
    original: Option<String>,
}

/// Where this machine's config file is, whether or not one is there: the rule the app applies
/// (`ConfigLocation.swift`).
pub(crate) fn location(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(explicit) = environment.get("ZENO_CONFIG").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    crate::environment::zeno_home(environment).map(|home| Path::new(&home).join("config.toml"))
}

impl ConfigFile {
    /// The file at `path`, or an empty one when there is none yet.
    pub(crate) fn open(path: &Path, home: Option<&Path>) -> Result<ConfigFile, String> {
        let original = read_optional(path)?;
        let mut file = Self::from_text(path, home, original.as_deref().unwrap_or_default())?;
        file.original = original;
        Ok(file)
    }

    pub(crate) fn document_mut(&mut self) -> &mut DocumentMut {
        &mut self.document
    }

    fn from_text(path: &Path, home: Option<&Path>, text: &str) -> Result<ConfigFile, String> {
        let document = text.parse::<DocumentMut>().map_err(|error| {
            format!("{} is not valid TOML, so nothing was changed: {error}", path.display())
        })?;
        let packages = config::read_packages(text, path, home)?;
        Ok(ConfigFile {
            path: path.to_path_buf(),
            home: home.map(Path::to_path_buf),
            document,
            packages,
            original: Some(text.to_string()),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The packages the file names, read as the app reads them.
    pub(crate) fn specs(&self) -> &[PackageSpec] {
        &self.packages.specs
    }

    pub(crate) fn spec(&self, name: &str) -> Option<&PackageSpec> {
        self.specs().iter().find(|spec| spec.name == name)
    }

    pub(crate) fn require_root(&self, name: &str) -> Result<(), String> {
        if self.spec(name).is_some_and(|spec| self.packages.root_specs.contains(spec)) {
            return Ok(());
        }
        self.require_root_only(name)
    }

    pub(crate) fn require_root_only(&self, name: &str) -> Result<(), String> {
        match self.packages.included_in.get(name) {
            None => Ok(()),
            Some(path) => Err(format!(
                "{name} is set in the included config file {}. Edit its declaration there.",
                path.display()
            )),
        }
    }

    /// Writes `spec` as its own `[packages.<name>]` block, in place of any there.
    pub(crate) fn set(&mut self, spec: &PackageSpec) {
        let packages = self.packages();
        let mut block = Table::new();
        block["source"] = value(spec.source.as_str());
        if let Some(path) = &spec.path {
            block["path"] = value(path.as_str());
        }
        block["commit"] = value(spec.commit.as_str());
        if let Some(branch) = &spec.branch {
            block["branch"] = value(branch.as_str());
        }
        if spec.auto_update {
            block["auto_update"] = value(true);
        }
        if !spec.replaces.is_empty() {
            block["replaces"] = value(spec.replaces.iter().collect::<toml_edit::Array>());
        }
        packages.insert(&spec.name, Item::Table(block));
    }

    /// Moves `name`'s pin, leaving the rest of its block as written.
    pub(crate) fn set_commit(&mut self, name: &str, commit: &str) {
        if let Some(block) = self.packages().get_mut(name).and_then(Item::as_table_like_mut) {
            block.insert("commit", value(commit));
        }
    }

    /// Takes `name`'s block out. Says whether there was one.
    pub(crate) fn remove(&mut self, name: &str) -> bool {
        let removed = self.packages().remove(name).is_some();
        if self.packages().is_empty() {
            self.document.remove("packages");
        }
        removed
    }

    fn packages(&mut self) -> &mut Table {
        let packages = self.document.entry("packages").or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        });
        // An inline `packages = { ... }` is edited as the `[packages]` table it means.
        if let Some(inline) = packages.as_inline_table() {
            *packages = Item::Table(inline.clone().into_table());
        }
        // `read` refuses any other shape before an edit is attempted.
        packages.as_table_mut().expect("[packages] is a table")
    }

    /// Writes the file back, after checking the packages it names still read. A file that is a
    /// link is written through to what it leads to, so a config kept in a dotfiles repository
    /// stays there: the new text goes to a file beside the target, which is renamed over it.
    pub(crate) fn save(&self) -> Result<(), String> {
        config::read_packages(&self.document.to_string(), &self.path, self.home.as_deref())?;
        write_config(&self.path, self.original.as_deref(), &self.document.to_string())
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn write_config(path: &Path, original: Option<&str>, text: &str) -> Result<(), String> {
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(error)
            if original.is_none()
                && !path.is_symlink()
                && error.kind() == std::io::ErrorKind::NotFound =>
        {
            path.to_owned()
        }
        Err(error) => return Err(format!("could not resolve {}: {error}", path.display())),
    };
    let directory =
        target.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("could not make {}: {error}", directory.display()))?;
    // Lock the directory so writers can agree before creating or replacing the file.
    let directory_lock = std::fs::File::open(directory)
        .and_then(|file| {
            file.lock()?;
            Ok(file)
        })
        .map_err(|error| format!("could not lock {}: {error}", directory.display()))?;
    let unchanged = || -> Result<(), String> {
        if read_optional(path)?.as_deref() != original
            || (original.is_some() && std::fs::canonicalize(path).ok().as_ref() != Some(&target))
        {
            return Err(format!("{} changed during the edit. Try again.", path.display()));
        }
        Ok(())
    };
    unchanged()?;
    if original == Some(text) {
        return Ok(());
    }
    let fresh = directory.join(format!(
        ".{}.zeno-{}",
        target.file_name().map_or("config.toml".into(), |name| name.to_string_lossy()),
        std::process::id()
    ));
    let write_error = |error| format!("could not write {}: {error}", target.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&fresh)
        .map_err(write_error)?;
    let written = (|| {
        file.write_all(text.as_bytes()).map_err(write_error)?;
        if let Ok(metadata) = std::fs::metadata(&target) {
            file.set_permissions(metadata.permissions()).map_err(write_error)?;
        }
        file.sync_all().map_err(write_error)?;
        unchanged()?;
        std::fs::rename(&fresh, &target).map_err(write_error)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    drop(directory_lock);
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn edited(text: &str, edit: impl FnOnce(&mut ConfigFile)) -> String {
        let mut file = ConfigFile::from_text(Path::new("config.toml"), None, text).unwrap();
        edit(&mut file);
        file.document.to_string()
    }

    fn spec(name: &str) -> PackageSpec {
        PackageSpec {
            name: name.into(),
            source: "~/src/w".into(),
            path: None,
            commit: SHA.into(),
            branch: None,
            auto_update: false,
            replaces: Vec::new(),
        }
    }

    #[test]
    fn an_added_package_keeps_the_file_s_comments_and_order() {
        let before = "# my settings\ntheme = \"tokyo-night\" # dark\n\n[font]\nsize = 13\n";
        let after = edited(before, |file| file.set(&spec("widgets")));
        assert!(after.starts_with(before), "{after}");
        assert!(
            after.contains(&format!(
                "[packages.widgets]\nsource = \"~/src/w\"\ncommit = \"{SHA}\"\n"
            )),
            "{after}"
        );
        assert!(!after.contains("[packages]\n"), "the parent table stays implicit: {after}");
    }

    #[test]
    fn moving_a_pin_keeps_the_rest_of_its_block_and_removing_the_last_drops_the_table() {
        let before = format!(
            "[packages.widgets]\n# pinned for the demo\nsource = \"x\"\ncommit = \"{SHA}\"\nauto_update = true\n"
        );
        let moved = edited(&before, |file| file.set_commit("widgets", OTHER));
        assert_eq!(moved, before.replace(SHA, OTHER));
        let removed = edited(&before, |file| assert!(file.remove("widgets")));
        assert_eq!(removed.trim(), "");
    }

    #[test]
    fn an_inline_packages_table_is_edited_as_a_table() {
        let before = format!(
            "packages = {{ widgets = {{ source = \"x\", commit = \"{SHA}\" }}, paint = {{ source = \"y\", commit = \"{SHA}\" }} }}\n"
        );
        let after = edited(&before, |file| {
            assert!(file.remove("paint"));
            file.set_commit("widgets", OTHER);
        });
        let file = ConfigFile::from_text(Path::new("config.toml"), None, &after).unwrap();
        let specs = file.specs();
        assert_eq!(specs.len(), 1, "{after}");
        assert_eq!((specs[0].name.as_str(), specs[0].commit.as_str()), ("widgets", OTHER));
    }
}
