//! Each plugin's durable state as a file of its own beside the daemon's socket
//! (`docs/lua-plugins.md`, section 8.1): `<install>.plugins/state/<plugin>.<source>.json`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use sha2::{Digest, Sha256};
use zeno_core::diagnostics::poison;
use zeno_lua::host::{PluginId, PluginIdentity, PluginStore};
use zeno_lua::store::{StoreError, Stored};

use crate::{persist, test_hold};

const FILES: &str = "daemon.plugins.files";

/// Clones share what is unwritten, so the worker can retry it while the runtime holds the store.
#[derive(Debug, Clone)]
pub(crate) struct FilePluginStore {
    directory: PathBuf,
    /// What a handoff carried that could not be written: the only copy, so it is what a load
    /// reads, and a handoff carries, until it or a later save of that plugin is written.
    unwritten: Arc<Mutex<HashMap<PluginIdentity, Vec<u8>>>>,
    /// Shared by plugins that save, each its own file, and held alone by what writes again the
    /// states above, which would otherwise replace a newer save.
    files: Arc<RwLock<()>>,
}

impl FilePluginStore {
    pub(crate) fn in_directory(directory: PathBuf) -> FilePluginStore {
        FilePluginStore { directory, unwritten: Arc::default(), files: Arc::default() }
    }

    /// Writes again what a handoff carried and could not be written, keeping what still fails.
    pub(crate) fn retry_unwritten(&self) -> Result<(), StoreError> {
        let _alone = poison::write(&self.files, FILES);
        let unwritten = self.unwritten().clone();
        let mut failed = Vec::new();
        for (plugin, bytes) in unwritten {
            match self.write(&plugin, &bytes) {
                Ok(()) => {
                    self.unwritten().remove(&plugin);
                }
                Err(error) => failed.push(error.to_string()),
            }
        }
        if failed.is_empty() { Ok(()) } else { Err(StoreError::Io(failed.join("; "))) }
    }

    /// What a handoff carried that is still unwritten, for the next handoff to carry.
    pub(crate) fn unwritten_states(&self) -> Vec<(PluginIdentity, Vec<u8>)> {
        self.unwritten().iter().map(|(plugin, bytes)| (plugin.clone(), bytes.clone())).collect()
    }

    fn unwritten(&self) -> std::sync::MutexGuard<'_, HashMap<PluginIdentity, Vec<u8>>> {
        poison::lock(&self.unwritten, "daemon.plugins.unwritten")
    }

    fn path(&self, plugin: &PluginIdentity) -> PathBuf {
        self.directory.join(file_name(plugin))
    }

    fn write(&self, plugin: &PluginIdentity, bytes: &[u8]) -> Result<(), StoreError> {
        test_hold::mark_and_wait(&self.path(plugin).with_added_extension("hold"));
        std::fs::create_dir_all(&self.directory)
            .and_then(|()| persist::replace(&self.path(plugin), bytes))
            .map_err(|error| StoreError::Io(format!("{}: {error}", self.path(plugin).display())))
    }

    /// Writes what a handoff carried, replacing the files: the handing daemon's memory is newer
    /// than anything it managed to save. A state that cannot be written is kept in memory and
    /// read from there, and the others are still written; the error names each one kept.
    pub(crate) fn import(&self, states: Vec<(PluginIdentity, Vec<u8>)>) -> Result<(), StoreError> {
        let mut failed = Vec::new();
        for (plugin, bytes) in states {
            if let Err(error) = self.write(&plugin, &bytes) {
                failed.push(error.to_string());
                self.unwritten().insert(plugin, bytes);
            }
        }
        if failed.is_empty() { Ok(()) } else { Err(StoreError::Io(failed.join("; "))) }
    }
}

/// `compaction.builtin.json`. A source that is more than a word, as a package's is, could hold
/// anything, so its hash stands for it: `compaction.package-0123456789abcdef.json`. A plugin known
/// by its name alone has `compaction.json`.
fn file_name(plugin: &PluginIdentity) -> String {
    let PluginIdentity { name, source } = plugin;
    if source.is_empty() {
        return format!("{name}.json");
    }
    if source.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return format!("{name}.{source}.json");
    }
    let hash = super::pushed::hex(&Sha256::digest(source));
    format!("{name}.package-{}.json", &hash[..16])
}

impl PluginStore for FilePluginStore {
    fn load(&self, plugin: &PluginIdentity) -> Result<Option<Stored>, StoreError> {
        if let Some(bytes) = self.unwritten().get(plugin) {
            return Stored::parse(bytes).map(Some);
        }
        let path = self.path(plugin);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StoreError::Io(format!("{}: {error}", path.display()))),
        };
        match Stored::parse(&bytes) {
            // Moved out of the way, so that the plugin's first save does not destroy what a
            // person may still want to read. The runtime logs `plugin.store.corrupt` with this.
            Err(StoreError::Corrupt(why)) => {
                Err(StoreError::Corrupt(match persist::move_aside(&path, "corrupt") {
                    Ok(aside) => format!("{}: {why}; kept as {}", path.display(), aside.display()),
                    Err(error) => {
                        format!("{}: {why}; could not move it aside: {error}", path.display())
                    }
                }))
            }
            parsed => parsed.map(Some),
        }
    }

    fn save(&self, plugin: &PluginIdentity, stored: &Stored) -> Result<(), StoreError> {
        let _shared = poison::read(&self.files, FILES);
        self.write(plugin, &stored.encode())?;
        self.unwritten().remove(plugin);
        Ok(())
    }

    fn remove_all_but(
        &self,
        plugin: &PluginId,
        keep: &[PluginIdentity],
    ) -> Result<bool, StoreError> {
        let mut removed = {
            let mut unwritten = self.unwritten();
            let held = unwritten.len();
            unwritten.retain(|held, _| held.name != *plugin || keep.contains(held));
            unwritten.len() < held
        };
        let failed = |path: &Path, error| StoreError::Io(format!("{}: {error}", path.display()));
        let entries = match std::fs::read_dir(&self.directory) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(removed),
            entries => entries.map_err(|error| failed(&self.directory, error))?,
        };
        // A plugin's name holds no dot, so its files are those that begin with it and one.
        let begins = format!("{plugin}.");
        let keep: Vec<String> = keep.iter().map(file_name).collect();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&begins)
                && Path::new(&name).extension().is_some_and(|extension| extension == "json")
                && !keep.contains(&name)
            {
                std::fs::remove_file(entry.path()).map_err(|error| failed(&entry.path(), error))?;
                removed = true;
            }
        }
        Ok(removed)
    }

    fn adopt(&self, heir: &PluginIdentity) -> Result<bool, StoreError> {
        let by_name = PluginIdentity::named(heir.name.clone());
        let (from, to) = (self.path(&by_name), self.path(heir));
        let failed = |error| StoreError::Io(format!("{}: {error}", from.display()));
        let (carried, in_memory) = {
            let unwritten = self.unwritten();
            (unwritten.contains_key(&by_name), unwritten.contains_key(heir))
        };
        let on_disk = from.try_exists().map_err(failed)?;
        // What memory holds is newer than any file but one the heir saved under the name alone
        // while it could not take it, which names the heir as its source.
        let saved_by_heir = on_disk
            && !carried
            && self
                .load(&by_name)
                .is_ok_and(|found| found.is_some_and(|stored| stored.source == heir.source));
        // The file under the name alone is set aside before memory is the heir's: left in
        // place, it would be taken over that memory once a retry had written it.
        if carried || (in_memory && !saved_by_heir) {
            if on_disk {
                persist::move_aside(&from, "replaced").map_err(failed)?;
            }
            let mut unwritten = self.unwritten();
            if let Some(bytes) = unwritten.remove(&by_name) {
                unwritten.insert(heir.clone(), bytes);
            }
            return Ok(carried);
        }
        if !on_disk {
            return Ok(false);
        }
        // What the heir has is older, and its file is kept for a person who may want to read it.
        if to.try_exists().map_err(failed)? {
            persist::move_aside(&to, "replaced").map_err(failed)?;
        }
        match std::fs::rename(&from, &to) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(failed(error)),
            Ok(()) => {
                self.unwritten().remove(heir);
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> FilePluginStore {
        let directory =
            std::env::temp_dir().join(format!("zeno-plugin-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        FilePluginStore::in_directory(directory)
    }

    fn named(name: &str) -> PluginIdentity {
        PluginIdentity::named(PluginId::new(name).unwrap())
    }

    fn from(source: &str) -> PluginIdentity {
        PluginIdentity { source: source.to_string(), ..named("subject") }
    }

    fn holding(plugin: &PluginIdentity, value: u64) -> Stored {
        let mut stored = Stored::empty(plugin);
        stored.global.insert("value".into(), value.into());
        stored
    }

    fn files(store: &FilePluginStore) -> Vec<String> {
        let entries = std::fs::read_dir(&store.directory).unwrap().flatten();
        let mut names: Vec<String> =
            entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn plugins_of_one_name_from_different_places_have_files_of_their_own() {
        let store = scratch("apart");
        let sources = ["", "builtin", "local", "package:https://example.com/a", "package:../../b"];
        for (value, source) in (0..).zip(sources) {
            store.save(&from(source), &holding(&from(source), value)).unwrap();
        }
        for (value, source) in (0..).zip(sources) {
            let kept = holding(&from(source), value);
            assert_eq!(store.load(&from(source)), Ok(Some(kept)), "{source}");
        }
        let names = files(&store);
        assert_eq!(names.len(), sources.len());
        assert_eq!(names[..2], ["subject.builtin.json", "subject.json"]);
        assert!(names[3..].iter().all(|name| name.starts_with("subject.package-")), "{names:?}");
    }

    #[test]
    fn forgetting_a_name_removes_every_plugins_state_but_those_kept() {
        let store = scratch("forget");
        for plugin in [named("subject"), from("builtin"), from("package:a"), named("subject_too")] {
            store.save(&plugin, &Stored::empty(&plugin)).unwrap();
        }
        let subject = named("subject").name;
        assert_eq!(store.remove_all_but(&subject, &[from("package:a")]), Ok(true));
        assert_eq!(store.load(&from("builtin")), Ok(None));
        assert_eq!(store.load(&named("subject")), Ok(None));
        assert!(store.load(&from("package:a")).unwrap().is_some());
        assert_eq!(store.remove_all_but(&subject, &[from("package:a")]), Ok(false));
        assert_eq!(store.remove_all_but(&subject, &[]), Ok(true));
        assert_eq!(store.remove_all_but(&subject, &[]), Ok(false));
        assert_eq!(files(&store), ["subject_too.json"]);
    }

    #[test]
    fn state_kept_under_a_name_alone_becomes_its_heirs() {
        let store = scratch("adopt");
        let (by_name, heir) = (named("subject"), from("package:a"));
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&heir), Ok(None), "nothing to take");

        store.save(&by_name, &holding(&by_name, 1)).unwrap();
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&by_name), Ok(None));
        assert_eq!(store.load(&heir), Ok(Some(holding(&by_name, 1))));
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&heir), Ok(Some(holding(&by_name, 1))), "once is enough");

        // An older Zeno ran since, and what it wrote is the newer of the two.
        store.save(&by_name, &holding(&by_name, 2)).unwrap();
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&heir), Ok(Some(holding(&by_name, 2))));
        let aside = files(&store);
        assert!(aside.iter().any(|name| name.contains(".json.replaced-")), "{aside:?}");
    }

    #[test]
    fn carried_state_that_could_not_be_written_becomes_its_heirs_too() {
        let store = scratch("adopt-unwritten");
        let (by_name, heir) = (named("subject"), from("local"));
        std::fs::create_dir_all(store.path(&by_name)).unwrap();
        assert!(store.import(vec![(by_name.clone(), holding(&by_name, 1).encode())]).is_err());
        std::fs::remove_dir(store.path(&by_name)).unwrap();
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&heir), Ok(Some(holding(&by_name, 1))));
        store.retry_unwritten().unwrap();
        let fresh = FilePluginStore::in_directory(store.directory.clone());
        assert_eq!(fresh.load(&heir), Ok(Some(holding(&by_name, 1))));
        assert_eq!(fresh.load(&by_name), Ok(None));
    }

    /// What a handoff carried for the heir is newer than a file under the name alone that no
    /// copy has run on, which is set aside rather than taken over it.
    #[test]
    fn a_file_under_the_name_alone_never_replaces_newer_state_in_memory() {
        let store = scratch("adopt-older-file");
        let (by_name, heir) = (named("subject"), from("local"));
        std::fs::create_dir_all(store.path(&heir)).unwrap();
        assert!(store.import(vec![(heir.clone(), holding(&heir, 2).encode())]).is_err());
        std::fs::remove_dir(store.path(&heir)).unwrap();
        store.save(&by_name, &holding(&by_name, 1)).unwrap();
        store.adopt(&heir).unwrap();
        assert_eq!(store.load(&heir), Ok(Some(holding(&heir, 2))));
        assert_eq!(store.load(&by_name), Ok(None));
        let aside = files(&store);
        assert!(aside.iter().any(|name| name.starts_with("subject.json.replaced-")), "{aside:?}");
    }

    /// What the heir saved under the name alone while it could not take it is newer than what
    /// memory holds for it, and replaces it.
    #[test]
    fn what_the_heir_saved_under_the_name_alone_replaces_what_memory_holds_for_it() {
        let store = scratch("adopt-saved-by-heir");
        let (by_name, heir) = (named("subject"), from("local"));
        std::fs::create_dir_all(store.path(&heir)).unwrap();
        assert!(store.import(vec![(heir.clone(), holding(&heir, 1).encode())]).is_err());
        std::fs::remove_dir(store.path(&heir)).unwrap();
        store.save(&by_name, &holding(&heir, 2)).unwrap();
        assert_eq!(store.adopt(&heir), Ok(true));
        assert_eq!(store.load(&heir), Ok(Some(holding(&heir, 2))));
        assert!(store.unwritten_states().is_empty());
    }

    /// The file under the name alone cannot be set aside, so what memory carried stays under the
    /// name alone: written there once the directory can be written, it is what the heir takes.
    #[test]
    fn carried_state_waits_under_the_name_alone_while_the_older_file_stays() {
        use std::os::unix::fs::PermissionsExt;
        let store = scratch("adopt-read-only");
        let (by_name, heir) = (named("subject"), from("local"));
        store.save(&by_name, &holding(&by_name, 1)).unwrap();
        let writable = |mode| {
            std::fs::set_permissions(&store.directory, std::fs::Permissions::from_mode(mode))
        };
        writable(0o555).unwrap();
        let imported = store.import(vec![(by_name.clone(), holding(&by_name, 2).encode())]);
        let adopted = store.adopt(&heir);
        writable(0o755).unwrap();
        assert!(imported.is_err() && adopted.is_err(), "{imported:?} {adopted:?}");
        assert_eq!(store.load(&heir), Ok(None));

        store.retry_unwritten().unwrap();
        assert_eq!(store.adopt(&heir), Ok(true));
        assert_eq!(store.load(&heir), Ok(Some(holding(&by_name, 2))));
    }

    #[test]
    fn an_unreadable_file_is_moved_aside_rather_than_overwritten() {
        let store = scratch("corrupt");
        let id = named("subject");
        store.import(vec![(id.clone(), b"not json".to_vec())]).unwrap();
        assert!(matches!(store.load(&id), Err(StoreError::Corrupt(_))));
        let names = files(&store);
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("subject.json.corrupt-"), "{names:?}");
    }

    #[test]
    fn a_carried_state_that_cannot_be_written_is_read_from_memory_until_a_save_lands() {
        let store = scratch("unwritable");
        let (kept, written) = (named("kept"), named("written"));
        std::fs::create_dir_all(store.path(&kept)).unwrap();
        let carried = holding(&kept, 1);
        let states = vec![
            (kept.clone(), carried.encode()),
            (written.clone(), Stored::empty(&written).encode()),
        ];
        assert!(store.import(states).is_err());
        assert_eq!(store.load(&kept), Ok(Some(carried.clone())));
        assert_eq!(store.load(&written), Ok(Some(Stored::empty(&written))));
        assert_eq!(store.unwritten_states(), [(kept.clone(), carried.encode())]);

        assert!(store.retry_unwritten().is_err(), "written while the way is still blocked");
        std::fs::remove_dir(store.path(&kept)).unwrap();
        store.retry_unwritten().unwrap();
        assert!(store.unwritten_states().is_empty());
        let fresh = FilePluginStore::in_directory(store.directory.clone());
        assert_eq!(fresh.load(&kept), Ok(Some(carried)), "the file holds what was carried");
    }

    #[test]
    fn a_file_from_a_newer_build_is_left_where_it_is() {
        let store = scratch("newer");
        let id = named("subject");
        let newer = br#"{"version": 99, "plugin": "subject"}"#.to_vec();
        store.import(vec![(id.clone(), newer.clone())]).unwrap();
        assert!(matches!(store.load(&id), Err(StoreError::Newer { found: 99 })));
        assert_eq!(std::fs::read(store.path(&id)).unwrap(), newer);
    }
}
