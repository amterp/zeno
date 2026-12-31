//! A plugin's durable state: the file format, its limits, and a store that keeps it in memory
//! (`docs/lua-plugins.md`, section 8.1).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::poison;

use crate::host::{Json, JsonMap, PluginId, PluginIdentity, PluginStore, Refused};
use crate::operations::Operations;

/// The format this build writes. A file with a higher number belongs to a newer build, and its
/// plugin is not loaded: an older daemon must not rewrite a newer daemon's state.
pub const VERSION: u32 = 1;

pub const PLUGIN_BYTES: usize = 256 * 1024;
pub const ALL_PLUGINS_BYTES: usize = 4 * 1024 * 1024;
pub const KEY_BYTES: usize = 128;
pub const DURABLE_TIMERS: usize = 1024;
/// How many delivered answers the store keeps per plugin.
pub const BANNER_MARKS: usize = 2048;

/// One plugin's state as its file holds it.
///
/// The format follows the daemon's state file: a new field needs a default, a field is never
/// renamed, and anything else raises [`VERSION`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub version: u32,
    pub plugin: String,
    /// Where the plugin came from ([`PluginIdentity`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default)]
    pub global: JsonMap,
    #[serde(default)]
    pub panes: BTreeMap<String, JsonMap>,
    /// The entries of panes that closed and can still be reopened.
    #[serde(default)]
    pub closed_panes: BTreeMap<String, JsonMap>,
    #[serde(default)]
    pub timers: Vec<StoredTimer>,
    #[serde(default)]
    pub records: Vec<StoredRecord>,
    #[serde(default)]
    pub banners: JsonMap,
    /// Answers delivered to every matching `msg.answered` listener, each as
    /// `[group, entry]` (`docs/contracts.md`, section 5.9). Counted apart from
    /// [`PLUGIN_BYTES`]: at most [`BANNER_MARKS`] are kept.
    #[serde(default)]
    pub banner_answers: Vec<Json>,
    /// What the runtime remembers of the operations the plugin called verbs under. Counted
    /// apart from [`PLUGIN_BYTES`]: its own limits bound it.
    #[serde(default, skip_serializing_if = "Operations::is_empty")]
    pub operations: Operations,
}

/// A durable timer: what `zeno.schedule` was given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredTimer {
    pub key: String,
    pub at_ms: u64,
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub data: Json,
}

/// A durable record, published again at load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredRecord {
    pub namespace: String,
    pub key: String,
    #[serde(default)]
    pub pane: Option<String>,
    pub value: Json,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_at_ms: Option<u64>,
}

impl StoredRecord {
    fn is_of(&self, namespace: &str, key: &str, pane: Option<&str>) -> bool {
        self.namespace == namespace && self.key == key && self.pane.as_deref() == pane
    }
}

impl Stored {
    pub fn empty(plugin: &PluginIdentity) -> Stored {
        Stored {
            version: VERSION,
            plugin: plugin.name.to_string(),
            source: plugin.source.clone(),
            global: JsonMap::new(),
            panes: BTreeMap::new(),
            closed_panes: BTreeMap::new(),
            timers: Vec::new(),
            records: Vec::new(),
            banners: JsonMap::new(),
            banner_answers: Vec::new(),
            operations: Operations::default(),
        }
    }

    /// Reads a file's bytes. A file that does not parse is `Corrupt`, and one a newer build
    /// wrote is `Newer`, which a caller must leave where it is.
    pub fn parse(bytes: &[u8]) -> Result<Stored, StoreError> {
        #[derive(Deserialize)]
        struct Versioned {
            version: u32,
        }
        let versioned: Versioned = serde_json::from_slice(bytes)
            .map_err(|error| StoreError::Corrupt(error.to_string()))?;
        if versioned.version > VERSION {
            return Err(StoreError::Newer { found: versioned.version });
        }
        serde_json::from_slice(bytes).map_err(|error| StoreError::Corrupt(error.to_string()))
    }

    /// The bytes the file holds.
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// The file is not this format. The plugin starts empty and the file is moved aside.
    Corrupt(String),
    /// A newer build wrote the file. The plugin is not loaded and the file is left alone.
    Newer { found: u32 },
    /// The file could not be read or written.
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Corrupt(error) => {
                write!(formatter, "the stored state does not parse: {error}")
            }
            StoreError::Newer { found } => write!(
                formatter,
                "the stored state is version {found}, and this Zeno writes version {VERSION}"
            ),
            StoreError::Io(error) => formatter.write_str(error),
        }
    }
}

/// A plugin's state in memory, with the size its file would have.
///
/// The size is what the limits are checked against at every call that adds. It is kept as a
/// running count that never falls below the true size, because encoding the whole state on
/// every `set` would make a handler that writes a thousand keys cost a thousand encodings.
#[derive(Debug)]
pub struct Kept {
    stored: Stored,
    bytes: usize,
    dirty: bool,
    /// When the runtime first saw what is not yet saved, on its monotonic clock.
    pub(crate) dirty_since: Option<std::time::Duration>,
}

/// What a plugin keeps, as all its states reach it.
#[derive(Debug)]
pub(crate) struct SharedStore {
    kept: Mutex<Kept>,
    /// Held for as long as one state changes the plugin's own keys, so that nobody writes between
    /// what `store:update` reads and what it writes. Readers do not wait for it.
    writing: Mutex<()>,
    /// Held from the moment a record is kept until the host has taken or refused it, so that no
    /// other state takes a record that may be refused for the one to go back to, and none is saved.
    publishing: Mutex<()>,
    /// Held while the store is written to disk, so that an older copy never lands on a newer one.
    saving: Mutex<()>,
}

impl SharedStore {
    pub(crate) fn new(kept: Kept) -> SharedStore {
        SharedStore {
            kept: Mutex::new(kept),
            writing: Mutex::new(()),
            publishing: Mutex::new(()),
            saving: Mutex::new(()),
        }
    }

    pub(crate) fn kept(&self) -> MutexGuard<'_, Kept> {
        poison::lock(&self.kept, "plugin.store")
    }

    pub(crate) fn writing(&self) -> MutexGuard<'_, ()> {
        poison::lock(&self.writing, "plugin.store.writing")
    }

    pub(crate) fn publishing(&self) -> MutexGuard<'_, ()> {
        poison::lock(&self.publishing, "plugin.store.publishing")
    }

    pub(crate) fn saving(&self) -> MutexGuard<'_, ()> {
        poison::lock(&self.saving, "plugin.store.saving")
    }
}

impl Kept {
    pub fn new(mut stored: Stored) -> Kept {
        let bytes = bytes_of_the_plugins_own(&mut stored);
        Kept { stored, bytes, dirty: false, dirty_since: None }
    }

    pub fn operations(&self) -> &Operations {
        &self.stored.operations
    }

    /// The remembered operations, to change. The file is saved with the next save.
    pub fn operations_mut(&mut self) -> &mut Operations {
        self.dirty = true;
        &mut self.stored.operations
    }

    pub fn stored(&self) -> &Stored {
        &self.stored
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn saved(&mut self) {
        self.dirty = false;
        self.dirty_since = None;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether every matching `msg.answered` listener handled the answer at `entry` in `group`.
    pub fn banner_answer_told(&self, group: &str, entry: u64) -> bool {
        self.stored.banner_answers.contains(&banner_mark(group, entry))
    }

    /// Marks an answer told. Past [`BANNER_MARKS`] the oldest mark goes and is returned: its
    /// answer is told again if its group's home is asked while it still holds it.
    pub fn tell_banner_answer(&mut self, group: &str, entry: u64) -> Option<Json> {
        if self.banner_answer_told(group, entry) {
            return None;
        }
        self.stored.banner_answers.push(banner_mark(group, entry));
        self.dirty = true;
        (self.stored.banner_answers.len() > BANNER_MARKS)
            .then(|| self.stored.banner_answers.remove(0))
    }

    /// Drops the marks of answers `still` no longer finds: their groups are gone.
    pub fn keep_banner_answers(&mut self, still: impl Fn(&Json) -> bool) {
        let before = self.stored.banner_answers.len();
        self.stored.banner_answers.retain(still);
        self.dirty |= self.stored.banner_answers.len() != before;
    }

    fn recount(&mut self) {
        self.bytes = bytes_of_the_plugins_own(&mut self.stored);
        self.dirty = true;
    }

    /// Refuses a change that would take this plugin, or every plugin together, past its limit.
    fn room_for(&self, more: usize, others_bytes: usize) -> Result<(), Refused> {
        let after = self.bytes.saturating_add(more);
        if after > PLUGIN_BYTES || after.saturating_add(others_bytes) > ALL_PLUGINS_BYTES {
            Err(Refused::because("store_full"))
        } else {
            Ok(())
        }
    }

    fn scope(&self, pane: Option<&str>) -> Option<&JsonMap> {
        match pane {
            None => Some(&self.stored.global),
            Some(pane) => self.stored.panes.get(pane),
        }
    }

    pub fn get(&self, pane: Option<&str>, key: &str) -> Option<&Json> {
        self.scope(pane)?.get(key)
    }

    pub fn keys(&self, pane: Option<&str>) -> Vec<String> {
        self.scope(pane).map(|scope| scope.keys().cloned().collect()).unwrap_or_default()
    }

    /// Writes one key. `others_bytes` is what every other plugin on this daemon holds.
    pub fn set(
        &mut self,
        pane: Option<&str>,
        key: &str,
        value: Json,
        others_bytes: usize,
    ) -> Result<(), Refused> {
        if key.len() > KEY_BYTES {
            return Err(Refused::because("key_too_long"));
        }
        let entry = entry_bytes(key, &value);
        let replaced = self.get(pane, key).map_or(0, |previous| entry_bytes(key, previous));
        let new_scope = match pane {
            Some(pane) if !self.stored.panes.contains_key(pane) => entry_bytes(pane, &Json::Null),
            _ => 0,
        };
        self.room_for((entry + new_scope).saturating_sub(replaced), others_bytes)?;
        let scope = match pane {
            None => &mut self.stored.global,
            Some(pane) => self.stored.panes.entry(pane.to_string()).or_default(),
        };
        scope.insert(key.to_string(), value);
        self.bytes = (self.bytes + entry + new_scope).saturating_sub(replaced);
        self.dirty = true;
        Ok(())
    }

    pub fn delete(&mut self, pane: Option<&str>, key: &str) -> bool {
        let scope = match pane {
            None => Some(&mut self.stored.global),
            Some(pane) => self.stored.panes.get_mut(pane),
        };
        let Some(removed) = scope.and_then(|scope| scope.remove(key)) else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(entry_bytes(key, &removed));
        if let Some(pane) = pane
            && self.stored.panes.get(pane).is_some_and(JsonMap::is_empty)
        {
            self.stored.panes.remove(pane);
        }
        self.dirty = true;
        true
    }

    pub fn timers(&self) -> &[StoredTimer] {
        &self.stored.timers
    }

    /// Adds a durable timer, replacing one with the same key. Returns the one it replaced.
    pub fn schedule(
        &mut self,
        timer: StoredTimer,
        others_bytes: usize,
    ) -> Result<Option<StoredTimer>, Refused> {
        if timer.key.len() > KEY_BYTES {
            return Err(Refused::because("key_too_long"));
        }
        let existing = self.stored.timers.iter().position(|held| held.key == timer.key);
        if existing.is_none() && self.stored.timers.len() >= DURABLE_TIMERS {
            return Err(Refused::because("too_many_timers"));
        }
        let more = serde_json::to_vec(&timer).map_or(usize::MAX, |encoded| encoded.len() + 1);
        self.room_for(more, others_bytes)?;
        let previous = existing.map(|at| self.stored.timers.remove(at));
        self.stored.timers.push(timer);
        self.recount();
        Ok(previous)
    }

    pub fn unschedule(&mut self, key: &str) -> Option<StoredTimer> {
        let at = self.stored.timers.iter().position(|held| held.key == key)?;
        let removed = self.stored.timers.remove(at);
        self.recount();
        Some(removed)
    }

    /// Puts back what a failed save took out of the file's future: the timers as they were.
    pub fn restore_timers(&mut self, timers: Vec<StoredTimer>) {
        self.stored.timers = timers;
        self.recount();
    }

    /// The record of a key as it stands.
    pub fn record(&self, namespace: &str, key: &str, pane: Option<&str>) -> Option<&StoredRecord> {
        self.stored.records.iter().find(|record| record.is_of(namespace, key, pane))
    }

    /// Puts one record back as it was `before` a publication that the host then refused, unless
    /// another of the plugin's states has set it since and it no longer stands as `after`.
    pub fn undo_record(&mut self, after: Option<&StoredRecord>, before: Option<StoredRecord>) {
        let Some(either) = after.or(before.as_ref()) else { return };
        let (namespace, key) = (either.namespace.as_str(), either.key.as_str());
        if self.record(namespace, key, either.pane.as_deref()) != after {
            return;
        }
        self.stored.records.retain(|record| Some(record) != after);
        self.stored.records.extend(before);
        self.recount();
    }

    pub fn records(&self) -> &[StoredRecord] {
        &self.stored.records
    }

    /// Keeps a record in the file, or takes it out when `value` is `None`.
    pub fn keep_record(
        &mut self,
        namespace: &str,
        key: &str,
        pane: Option<&str>,
        value: Option<Json>,
        set_at_ms: u64,
        others_bytes: usize,
    ) -> Result<(), Refused> {
        let same = |record: &StoredRecord| record.is_of(namespace, key, pane);
        let Some(value) = value else {
            if self.stored.records.iter().any(same) {
                self.stored.records.retain(|record| !same(record));
                self.recount();
            }
            return Ok(());
        };
        let record = StoredRecord {
            namespace: namespace.to_string(),
            key: key.to_string(),
            pane: pane.map(str::to_string),
            value,
            set_at_ms: Some(set_at_ms),
        };
        let more = serde_json::to_vec(&record).map_or(usize::MAX, |encoded| encoded.len() + 1);
        self.room_for(more, others_bytes)?;
        self.stored.records.retain(|held| !same(held));
        self.stored.records.push(record);
        self.recount();
        Ok(())
    }

    /// A pane closed: its entries wait in case it is reopened.
    pub fn close_pane(&mut self, pane: &str) {
        if let Some(entries) = self.stored.panes.remove(pane) {
            self.stored.closed_panes.insert(pane.to_string(), entries);
            self.dirty = true;
        }
    }

    /// A closed pane was reopened: it gets its entries back.
    pub fn reopen_pane(&mut self, pane: &str) {
        if let Some(entries) = self.stored.closed_panes.remove(pane) {
            self.stored.panes.insert(pane.to_string(), entries);
            self.dirty = true;
        }
    }

    /// Drops everything kept for the panes `known` does not hold: entries, timers and records.
    /// Returns whether anything went.
    pub fn forget_panes(&mut self, known: impl Fn(&str) -> bool) -> bool {
        let before = (
            self.stored.panes.len(),
            self.stored.closed_panes.len(),
            self.stored.timers.len(),
            self.stored.records.len(),
        );
        self.stored.panes.retain(|pane, _| known(pane));
        self.stored.closed_panes.retain(|pane, _| known(pane));
        self.stored.timers.retain(|timer| timer.pane.as_deref().is_none_or(&known));
        self.stored.records.retain(|record| record.pane.as_deref().is_none_or(&known));
        let after = (
            self.stored.panes.len(),
            self.stored.closed_panes.len(),
            self.stored.timers.len(),
            self.stored.records.len(),
        );
        if before == after {
            return false;
        }
        self.recount();
        true
    }
}

/// The mark of one answer the plugin was told, as its file keeps it.
pub fn banner_mark(group: &str, entry: u64) -> Json {
    Json::Array(vec![group.into(), entry.into()])
}

/// The machine that keeps the group a mark names, as this machine names it. None is this one.
pub fn banner_mark_home(mark: &Json) -> Option<&str> {
    let group = mark.get(0)?.as_str()?;
    zeno_msg::split_machine(group).map(|(_, machine)| machine)
}

/// The size the store's limit is checked against: the file without what the runtime keeps in
/// it for itself, the remembered operations and the marks of delivered answers. The plugin can
/// delete neither, and each has a limit of its own.
fn bytes_of_the_plugins_own(stored: &mut Stored) -> usize {
    let operations = std::mem::take(&mut stored.operations);
    let marks = std::mem::take(&mut stored.banner_answers);
    let bytes = stored.encode().len();
    stored.operations = operations;
    stored.banner_answers = marks;
    bytes
}

/// What one key and its value add to the file: both encoded, a colon and a comma.
fn entry_bytes(key: &str, value: &Json) -> usize {
    let key = serde_json::to_vec(key).map_or(usize::MAX, |encoded| encoded.len());
    let value = serde_json::to_vec(value).map_or(usize::MAX, |encoded| encoded.len());
    key.saturating_add(value).saturating_add(2)
}

/// A store that keeps every plugin's file as bytes in memory, for tests and for
/// `zeno plugin test`. Clones share the one set of files.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    inner: Arc<MemoryFiles>,
}

#[derive(Debug, Default)]
struct MemoryFiles {
    files: Mutex<BTreeMap<PluginIdentity, Vec<u8>>>,
    failing: AtomicBool,
}

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    /// Makes every later save fail, or stops that, the way a read-only disk would: so does taking
    /// a file kept under a plugin's name alone.
    pub fn fail_saves(&self, failing: bool) {
        self.inner.failing.store(failing, Ordering::SeqCst);
    }

    /// The bytes one plugin's file holds.
    pub fn file(&self, plugin: &PluginIdentity) -> Option<Vec<u8>> {
        self.files().get(plugin).cloned()
    }

    /// Writes a file's bytes as they are, to stage one a daemon would find at start.
    pub fn write_file(&self, plugin: &PluginIdentity, bytes: Vec<u8>) {
        self.files().insert(plugin.clone(), bytes);
    }

    /// Every plugin's file, for a handoff.
    pub fn export(&self) -> Vec<(PluginIdentity, Vec<u8>)> {
        self.files().iter().map(|(plugin, bytes)| (plugin.clone(), bytes.clone())).collect()
    }

    pub fn import(&self, states: Vec<(PluginIdentity, Vec<u8>)>) {
        self.files().extend(states);
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<PluginIdentity, Vec<u8>>> {
        poison::lock(&self.inner.files, "plugin.store")
    }
}

impl PluginStore for MemoryStore {
    fn load(&self, plugin: &PluginIdentity) -> Result<Option<Stored>, StoreError> {
        let Some(bytes) = self.file(plugin) else {
            return Ok(None);
        };
        Stored::parse(&bytes).map(Some)
    }

    fn save(&self, plugin: &PluginIdentity, stored: &Stored) -> Result<(), StoreError> {
        if self.inner.failing.load(Ordering::SeqCst) {
            return Err(StoreError::Io("the store was told to fail".to_string()));
        }
        self.files().insert(plugin.clone(), stored.encode());
        Ok(())
    }

    fn remove_all_but(
        &self,
        plugin: &PluginId,
        keep: &[PluginIdentity],
    ) -> Result<bool, StoreError> {
        let mut files = self.files();
        let held = files.len();
        files.retain(|held, _| held.name != *plugin || keep.contains(held));
        Ok(files.len() < held)
    }

    fn adopt(&self, heir: &PluginIdentity) -> Result<bool, StoreError> {
        let mut files = self.files();
        let by_name = PluginIdentity::named(heir.name.clone());
        if !files.contains_key(&by_name) {
            return Ok(false);
        }
        if self.inner.failing.load(Ordering::SeqCst) {
            return Err(StoreError::Io("the store was told to fail".to_string()));
        }
        if let Some(bytes) = files.remove(&by_name) {
            files.insert(heir.clone(), bytes);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plugin() -> PluginIdentity {
        PluginIdentity { name: PluginId::new("compaction").unwrap(), source: "builtin".to_string() }
    }

    /// The example in `docs/lua-plugins.md`, section 8.1, which is the format's contract.
    const DOCUMENTED: &str = r#"{
      "version": 1,
      "plugin": "compaction",
      "source": "builtin",
      "global": { },
      "panes": { "p2rx7eebh6": { "crossed": true, "nudged": false } },
      "closed_panes": { },
      "timers": [ { "key": "wake:1", "at_ms": 1796400000000, "pane": "p2rx7eebh6", "data": { } } ],
      "records": [ ],
      "banners": { },
      "banner_answers": [ ]
    }"#;

    #[test]
    fn the_documented_file_parses_and_writes_back_the_same() {
        let stored = Stored::parse(DOCUMENTED.as_bytes()).unwrap();
        assert_eq!(stored.panes["p2rx7eebh6"]["crossed"], json!(true));
        assert_eq!(stored.timers[0].at_ms, 1_796_400_000_000);
        let documented: Json = serde_json::from_str(DOCUMENTED).unwrap();
        let written: Json = serde_json::from_slice(&stored.encode()).unwrap();
        assert_eq!(written, documented);
    }

    #[test]
    fn a_file_from_a_newer_build_is_refused_and_one_that_is_not_json_is_corrupt() {
        assert_eq!(
            Stored::parse(br#"{"version": 2, "plugin": "x", "shape": "unknown"}"#),
            Err(StoreError::Newer { found: 2 })
        );
        assert!(matches!(Stored::parse(b"{ nope"), Err(StoreError::Corrupt(_))));
        assert!(matches!(Stored::parse(br#"{"plugin": "x"}"#), Err(StoreError::Corrupt(_))));
    }

    #[test]
    fn a_file_missing_newer_fields_reads_with_their_defaults() {
        let stored = Stored::parse(br#"{"version": 1, "plugin": "compaction"}"#).unwrap();
        assert_eq!(stored, Stored::empty(&PluginIdentity::named(plugin().name)));
    }

    #[test]
    fn the_running_size_never_falls_below_the_files() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        kept.set(None, "a", json!("one"), 0).unwrap();
        kept.set(Some("p1"), "b", json!({ "deep": [1, 2, 3] }), 0).unwrap();
        kept.set(None, "a", json!("a longer value than before"), 0).unwrap();
        kept.set(Some("p1"), "c", json!(true), 0).unwrap();
        kept.delete(Some("p1"), "b");
        assert!(kept.bytes() >= kept.stored().encode().len());
        assert!(kept.bytes() <= kept.stored().encode().len() + 16);
    }

    #[test]
    fn a_write_past_the_plugins_limit_is_refused_and_changes_nothing() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        let large = json!("x".repeat(100 * 1024));
        kept.set(None, "one", large.clone(), 0).unwrap();
        kept.set(None, "two", large.clone(), 0).unwrap();
        assert_eq!(kept.set(None, "three", large.clone(), 0), Err(Refused::because("store_full")));
        assert_eq!(kept.keys(None), ["one", "two"]);
        assert!(kept.stored().encode().len() <= PLUGIN_BYTES);

        kept.delete(None, "two");
        kept.set(None, "three", large, 0).unwrap();
    }

    /// The plugin cannot delete a mark, so marks that counted would fill a store the plugin
    /// keeps within its limit.
    #[test]
    fn marks_of_answered_banners_take_no_room_from_the_plugins_own_keys() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        let large = json!("x".repeat(PLUGIN_BYTES - 1024));
        kept.set(None, "one", large.clone(), 0).unwrap();
        for entry in 0..200 {
            assert_eq!(kept.tell_banner_answer("a-group-with-a-name", entry), None);
        }
        kept.set(None, "one", large, 0).unwrap();
    }

    #[test]
    fn the_oldest_mark_goes_when_a_plugin_holds_too_many() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        for entry in 0..BANNER_MARKS as u64 {
            assert_eq!(kept.tell_banner_answer("g", entry), None);
        }
        assert_eq!(kept.tell_banner_answer("g", 5000), Some(banner_mark("g", 0)));
        assert!(!kept.banner_answer_told("g", 0));
        assert!(kept.banner_answer_told("g", 1) && kept.banner_answer_told("g", 5000));
        assert_eq!(kept.stored().banner_answers.len(), BANNER_MARKS);
    }

    #[test]
    fn a_write_past_the_limit_for_all_plugins_is_refused() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        let others = ALL_PLUGINS_BYTES - 1024;
        assert_eq!(
            kept.set(None, "k", json!("x".repeat(2048)), others),
            Err(Refused::because("store_full"))
        );
        kept.set(None, "k", json!("small"), others).unwrap();
    }

    #[test]
    fn a_key_over_128_bytes_is_refused() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        assert_eq!(
            kept.set(None, &"k".repeat(129), json!(1), 0),
            Err(Refused::because("key_too_long"))
        );
    }

    #[test]
    fn a_closed_panes_entries_wait_and_come_back_or_go_for_good() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        kept.set(Some("p1"), "crossed", json!(true), 0).unwrap();
        kept.schedule(
            StoredTimer { key: "wake".into(), at_ms: 5, pane: Some("p1".into()), data: json!({}) },
            0,
        )
        .unwrap();

        kept.close_pane("p1");
        assert_eq!(kept.get(Some("p1"), "crossed"), None);
        kept.reopen_pane("p1");
        assert_eq!(kept.get(Some("p1"), "crossed"), Some(&json!(true)));

        kept.close_pane("p1");
        assert!(kept.forget_panes(|_| false));
        kept.reopen_pane("p1");
        assert_eq!(kept.get(Some("p1"), "crossed"), None);
        assert!(kept.timers().is_empty());
    }

    #[test]
    fn scheduling_a_key_again_replaces_it() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        let timer = |at_ms| StoredTimer { key: "wake".into(), at_ms, pane: None, data: json!({}) };
        assert_eq!(kept.schedule(timer(5), 0), Ok(None));
        assert_eq!(kept.schedule(timer(9), 0), Ok(Some(timer(5))));
        assert_eq!(kept.timers(), [timer(9)]);
    }

    #[test]
    fn a_refused_record_takes_back_only_itself() {
        let mut kept = Kept::new(Stored::empty(&plugin()));
        let set = |kept: &mut Kept, key: &str, value: u64| {
            kept.keep_record("n", key, None, Some(value.into()), value, 0).unwrap();
            kept.record("n", key, None).cloned()
        };
        let first = set(&mut kept, "mine", 1);
        let refused = set(&mut kept, "mine", 2);
        let others = set(&mut kept, "others", 3);
        kept.undo_record(refused.as_ref(), first.clone());
        assert_eq!(kept.record("n", "mine", None), first.as_ref());
        assert_eq!(kept.record("n", "others", None), others.as_ref());

        let refused = set(&mut kept, "mine", 4);
        let newer = set(&mut kept, "mine", 5);
        kept.undo_record(refused.as_ref(), first);
        assert_eq!(kept.record("n", "mine", None), newer.as_ref());
    }

    #[test]
    fn a_memory_store_round_trips_and_hands_its_files_over() {
        let store = MemoryStore::new();
        let mut stored = Stored::empty(&plugin());
        stored.global.insert("k".into(), json!(1));
        store.save(&plugin(), &stored).unwrap();
        assert_eq!(store.load(&plugin()), Ok(Some(stored.clone())));

        let successor = MemoryStore::new();
        successor.import(store.export());
        assert_eq!(successor.load(&plugin()), Ok(Some(stored)));

        store.fail_saves(true);
        assert!(store.save(&plugin(), &Stored::empty(&plugin())).is_err());
    }
}
