//! Each plugin's durable state as a file of its own beside the daemon's socket
//! (`docs/lua-plugins.md`, section 8.1): `<install>.plugins/state/<plugin>.json`.

use std::io::ErrorKind;
use std::path::PathBuf;

use muster_lua::host::{PluginId, PluginStore};
use muster_lua::store::{StoreError, Stored};

use crate::persist;

#[derive(Debug, Clone)]
pub(crate) struct FilePluginStore {
    directory: PathBuf,
}

impl FilePluginStore {
    pub(crate) fn in_directory(directory: PathBuf) -> FilePluginStore {
        FilePluginStore { directory }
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
        self.write(plugin, &stored.encode())
    }

    fn remove(&self, plugin: &PluginId) -> Result<(), StoreError> {
        match std::fs::remove_file(self.path(plugin)) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(StoreError::Io(format!("{}: {error}", self.path(plugin).display())))
            }
            _ => Ok(()),
        }
    }

    fn export(&self) -> Result<Vec<(PluginId, Vec<u8>)>, StoreError> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(StoreError::Io(error.to_string())),
        };
        let mut states = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(plugin) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            let Ok(plugin) = PluginId::new(plugin) else { continue };
            let bytes =
                std::fs::read(entry.path()).map_err(|error| StoreError::Io(error.to_string()))?;
            states.push((plugin, bytes));
        }
        Ok(states)
    }

    /// Writes what a handoff carried, replacing the files: the handing daemon's memory is newer
    /// than anything it managed to save.
    fn import(&self, states: Vec<(PluginId, Vec<u8>)>) -> Result<(), StoreError> {
        for (plugin, bytes) in states {
            self.write(&plugin, &bytes)?;
        }
        Ok(())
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
    fn a_file_from_a_newer_build_is_left_where_it_is() {
        let store = scratch("newer");
        let id = PluginId::new("subject").unwrap();
        let newer = br#"{"version": 99, "plugin": "subject"}"#.to_vec();
        store.import(vec![(id.clone(), newer.clone())]).unwrap();
        assert!(matches!(store.load(&id), Err(StoreError::Newer { found: 99 })));
        assert_eq!(store.export().unwrap(), vec![(id, newer)]);
    }
}
