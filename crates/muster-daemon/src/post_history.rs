use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use muster_core::diagnostics::poison;
use serde::{Deserialize, Serialize};

use crate::episodes::Post;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Used(Arc<BTreeMap<String, BTreeSet<u64>>>);

impl Used {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn has(&self, post: &Post) -> bool {
        self.0.get(&post.group).is_some_and(|entries| entries.contains(&post.number))
    }

    pub(crate) fn add(&mut self, post: &Post) -> bool {
        if self.has(post) {
            return false;
        }
        Arc::make_mut(&mut self.0).entry(post.group.clone()).or_default().insert(post.number);
        true
    }

    pub(crate) fn remove(&mut self, post: &Post) -> bool {
        if !self.has(post) {
            return false;
        }
        let groups = Arc::make_mut(&mut self.0);
        let entries = groups.get_mut(&post.group).expect("the entry's group exists");
        entries.remove(&post.number);
        if entries.is_empty() {
            groups.remove(&post.group);
        }
        true
    }
}

impl Serialize for Used {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Used {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::deserialize(deserializer).map(|entries| Used(Arc::new(entries)))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Log(Arc<Mutex<LogState>>);

#[derive(Debug, Default)]
struct LogState {
    saved: Option<Pointer>,
    id: Option<String>,
    committed_changes: usize,
    pending: VecDeque<Change>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pointer {
    pub(crate) id: String,
    pub(crate) end_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Handoff {
    saved: Pointer,
    pending: Vec<Change>,
}

impl Handoff {
    pub(crate) fn adopt(self, state: &Path) -> io::Result<Log> {
        check_prefix(&File::open(log_path(state, &self.saved.id)?)?, self.saved.end_bytes)?;
        let log = Log::open(Some(self.saved), &Used::default());
        poison::lock(&log.0, "daemon.work_posts").pending = self.pending.into();
        Ok(log)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Change {
    Post { post: Post, used: bool },
    Checkpoint { entries: Used },
}

impl Log {
    pub(crate) fn open(pointer: Option<Pointer>, used: &Used) -> Log {
        let id = pointer.as_ref().map(|pointer| pointer.id.clone());
        let pending = if pointer.is_none() && !used.is_empty() {
            VecDeque::from([Change::Checkpoint { entries: used.clone() }])
        } else {
            VecDeque::new()
        };
        Log(Arc::new(Mutex::new(LogState { saved: pointer, id, committed_changes: 0, pending })))
    }

    pub(crate) fn changed(&self, post: Post, used: bool) {
        poison::lock(&self.0, "daemon.work_posts").pending.push_back(Change::Post { post, used });
    }

    pub(crate) fn snapshot(&self) -> Option<Snapshot> {
        let changes = poison::lock(&self.0, "daemon.work_posts");
        (changes.saved.is_some() || !changes.pending.is_empty()).then(|| Snapshot {
            log: self.clone(),
            through_change: changes.committed_changes + changes.pending.len(),
        })
    }
}

/// The edition taken while the session was locked, without a copy of earlier posts.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    log: Log,
    through_change: usize,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Snapshot) -> bool {
        self.through_change == other.through_change && Arc::ptr_eq(&self.log.0, &other.log.0)
    }
}

impl Snapshot {
    pub(crate) fn log(&self) -> Log {
        self.log.clone()
    }

    pub(crate) fn id(&self) -> Option<String> {
        poison::lock(&self.log.0, "daemon.work_posts").id.clone()
    }

    pub(crate) fn handoff(&self) -> Option<Handoff> {
        let changes = poison::lock(&self.log.0, "daemon.work_posts");
        let saved = changes.saved.clone()?;
        let count = self.through_change.saturating_sub(changes.committed_changes);
        let pending = changes.pending.iter().take(count).cloned().collect();
        Some(Handoff { saved, pending })
    }

    pub(crate) fn stage(&self, state: &Path) -> io::Result<Written> {
        let (saved, id, updates) = {
            let mut changes = poison::lock(&self.log.0, "daemon.work_posts");
            let new_entries = self.through_change.saturating_sub(changes.committed_changes);
            let updates: Vec<_> = changes.pending.iter().take(new_entries).cloned().collect();
            if changes.id.is_none() {
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(io::Error::other)?;
                changes.id = Some(BASE64_URL_SAFE_NO_PAD.encode(bytes));
            }
            (changes.saved.clone(), changes.id.clone().unwrap(), updates)
        };
        if updates.is_empty() {
            return Ok(Written {
                after: saved.expect("a snapshot with no updates has a saved prefix"),
                snapshot: self.clone(),
            });
        }
        let before_bytes = saved.as_ref().map_or(0, |pointer| pointer.end_bytes);
        let path = log_path(state, &id)?;
        fs::create_dir_all(directory(state))?;
        let mut file =
            File::options().write(true).create(true).truncate(false).mode(0o600).open(&path)?;
        check_prefix(&file, before_bytes)?;
        // Retrying after a state-file write failed writes the same bytes at the same offsets.
        // Readers use the byte count in the state file, so a partial or uncommitted suffix is ignored.
        file.seek(SeekFrom::Start(before_bytes))?;
        let mut encoded = Vec::new();
        for update in updates {
            serde_json::to_writer(&mut encoded, &update)?;
            encoded.push(b'\n');
        }
        file.write_all(&encoded)?;
        file.sync_all()?;
        File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
        Ok(Written {
            after: Pointer { id, end_bytes: before_bytes + encoded.len() as u64 },
            snapshot: self.clone(),
        })
    }
}

pub(crate) struct Written {
    pub(crate) after: Pointer,
    snapshot: Snapshot,
}

impl Written {
    pub(crate) fn confirm(self) {
        let mut changes = poison::lock(&self.snapshot.log.0, "daemon.work_posts");
        if self.snapshot.through_change <= changes.committed_changes {
            return;
        }
        let count = self.snapshot.through_change - changes.committed_changes;
        changes.pending.drain(..count);
        changes.committed_changes = self.snapshot.through_change;
        changes.saved = Some(self.after);
    }
}

pub(crate) fn directory(state: &Path) -> PathBuf {
    state.with_extension("work-posts")
}

fn valid_id(id: &str) -> bool {
    id.len() == 22
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn log_path(state: &Path, id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid work history name"));
    }
    Ok(directory(state).join(format!("{id}.jsonl")))
}

pub(crate) fn collect(
    directory: &Path,
    kept: &std::collections::HashSet<String>,
) -> io::Result<()> {
    let mut removed = false;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".jsonl"))
            && valid_id(id)
            && !kept.contains(id)
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    if removed {
        File::open(directory)?.sync_all()?;
    }
    Ok(())
}

fn check_prefix(file: &File, end_bytes: u64) -> io::Result<()> {
    if file.metadata()?.len() < end_bytes {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "work history lost its saved prefix",
        ));
    }
    Ok(())
}

pub(crate) fn read(state: &Path, pointer: &Pointer) -> io::Result<Used> {
    let file = File::open(log_path(state, &pointer.id)?)?;
    check_prefix(&file, pointer.end_bytes)?;
    let mut used = Used::default();
    let mut reader = BufReader::new(file.take(pointer.end_bytes));
    let mut entry = Vec::new();
    while reader.read_until(b'\n', &mut entry)? != 0 {
        if entry.last() != Some(&b'\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "work history does not end with a full entry",
            ));
        }
        match serde_json::from_slice(&entry)? {
            Change::Checkpoint { entries } => used = entries,
            Change::Post { post, used: true } => {
                used.add(&post);
            }
            Change::Post { post, used: false } => {
                used.remove(&post);
            }
        }
        entry.clear();
    }
    Ok(used)
}
