//! Each plugin's durable state as a file of its own beside the daemon's socket
//! (`docs/lua-plugins.md`, section 8.1): `<install>.plugins/state/<plugin>.json`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use muster_lua::host::{PluginId, PluginStore};
use muster_lua::store::{StoreError, Stored};

use crate::persist;

/// Clones share what is unwritten, so the worker can retry it while the runtime holds the store.
#[derive(Debug, Clone)]
pub(crate) struct FilePluginStore {
    directory: PathBuf,
    /// What a handoff carried that could not be written: the only copy, so it is what a load
    /// reads, and a handoff carries, until it or a later save of that plugin is written.
    unwritten: Arc<Mutex<HashMap<PluginId, Vec<u8>>>>,
}

impl FilePluginStore {
    pub(crate) fn in_directory(directory: PathBuf) -> FilePluginStore {
        FilePluginStore { directory, unwritten: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// Writes again what a handoff carried and could not be written, keeping what still fails.
    pub(crate) fn retry_unwritten(&self) -> Result<(), StoreError> {
        let unwritten = self.unwritten().clone();
        let mut failed = Vec::new();
        for (plugin, bytes) in unwritten {
            match self.write(&plugin, &bytes) {
                Ok(()) => {
                    let mut kept = self.unwritten();
                    // A save of something newer may have landed meanwhile and taken its place.
                    if kept.get(&plugin) == Some(&bytes) {
                        kept.remove(&plugin);
                    }
                }
                Err(error) => failed.push(error.to_string()),
            }
        }
        if failed.is_empty() { Ok(()) } else { Err(StoreError::Io(failed.join("; "))) }
    }

    /// What a handoff carried that is still unwritten, for the next handoff to carry.
    pub(crate) fn unwritten_states(&self) -> Vec<(PluginId, Vec<u8>)> {
        self.unwritten().iter().map(|(plugin, bytes)| (plugin.clone(), bytes.clone())).collect()
    }

    fn unwritten(&self) -> std::sync::MutexGuard<'_, HashMap<PluginId, Vec<u8>>> {
        muster_core::diagnostics::poison::lock(&self.unwritten, "daemon.plugins.unwritten")
    }

    fn path(&self, plugin: &PluginId) -> PathBuf {
        self.directory.join(format!("{plugin}.json"))
    }

    fn write(&self, plugin: &PluginId, bytes: &[u8]) -> Result<(), StoreError> {
        std::fs::create_dir_all(&self.directory)
            .and_then(|()| persist::replace(&self.path(plugin), bytes))
            .map_err(|error| StoreError::Io(format!("{}: {error}", self.path(plugin).display())))
    }
}

impl PluginStore for FilePluginStore {
    fn load(&self, plugin: &PluginId) -> Result<Option<Stored>, StoreError> {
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

    fn save(&self, plugin: &PluginId, stored: &Stored) -> Result<(), StoreError> {
        self.write(plugin, &stored.encode())?;
        self.unwritten().remove(plugin);
        Ok(())
    }

    fn remove(&self, plugin: &PluginId) -> Result<(), StoreError> {
        self.unwritten().remove(plugin);
        match std::fs::remove_file(self.path(plugin)) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(StoreError::Io(format!("{}: {error}", self.path(plugin).display())))
            }
            _ => Ok(()),
        }
    }

    fn export(&self) -> Result<Vec<(PluginId, Vec<u8>)>, StoreError> {
        let unwritten = self.unwritten().clone();
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(unwritten.into_iter().collect());
            }
            Err(error) => return Err(StoreError::Io(error.to_string())),
        };
        let mut states = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(plugin) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            let Ok(plugin) = PluginId::new(plugin) else { continue };
            if unwritten.contains_key(&plugin) {
                continue;
            }
            let bytes =
                std::fs::read(entry.path()).map_err(|error| StoreError::Io(error.to_string()))?;
            states.push((plugin, bytes));
        }
        states.extend(unwritten.iter().map(|(plugin, bytes)| (plugin.clone(), bytes.clone())));
        Ok(states)
    }

    /// Writes what a handoff carried, replacing the files: the handing daemon's memory is newer
    /// than anything it managed to save. A state that cannot be written is kept in memory and
    /// read from there, and the others are still written; the error names each one kept.
    fn import(&self, states: Vec<(PluginId, Vec<u8>)>) -> Result<(), StoreError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> FilePluginStore {
        let directory =
            std::env::temp_dir().join(format!("muster-plugin-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        FilePluginStore::in_directory(directory)
    }

    #[test]
    fn a_saved_state_loads_back_and_a_removed_one_is_gone() {
        let store = scratch("round-trip");
        let id = PluginId::new("subject").unwrap();
        assert_eq!(store.load(&id), Ok(None));
        let mut stored = Stored::empty(&id);
        stored.global.insert("kept".into(), true.into());
        store.save(&id, &stored).unwrap();
        assert_eq!(store.load(&id), Ok(Some(stored)));
        store.remove(&id).unwrap();
        store.remove(&id).unwrap();
        assert_eq!(store.load(&id), Ok(None));
    }

    #[test]
    fn an_unreadable_file_is_moved_aside_rather_than_overwritten() {
        let store = scratch("corrupt");
        let id = PluginId::new("subject").unwrap();
        store.import(vec![(id.clone(), b"not json".to_vec())]).unwrap();
        assert!(matches!(store.load(&id), Err(StoreError::Corrupt(_))));
        let names: Vec<String> = std::fs::read_dir(&store.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("subject.json.corrupt-"), "{names:?}");
    }

    #[test]
    fn a_carried_state_that_cannot_be_written_is_read_from_memory_until_a_save_lands() {
        let store = scratch("unwritable");
        let (kept, written) = (PluginId::new("kept").unwrap(), PluginId::new("written").unwrap());
        std::fs::create_dir_all(store.path(&kept)).unwrap();
        let mut carried = Stored::empty(&kept);
        carried.global.insert("carried".into(), true.into());
        let states = vec![
            (kept.clone(), carried.encode()),
            (written.clone(), Stored::empty(&written).encode()),
        ];
        assert!(store.import(states).is_err());
        assert_eq!(store.load(&kept), Ok(Some(carried.clone())));
        assert_eq!(store.load(&written), Ok(Some(Stored::empty(&written))));
        assert!(store.export().unwrap().contains(&(kept.clone(), carried.encode())));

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
        let id = PluginId::new("subject").unwrap();
        let newer = br#"{"version": 99, "plugin": "subject"}"#.to_vec();
        store.import(vec![(id.clone(), newer.clone())]).unwrap();
        assert!(matches!(store.load(&id), Err(StoreError::Newer { found: 99 })));
        assert_eq!(store.export().unwrap(), vec![(id, newer)]);
    }
}
