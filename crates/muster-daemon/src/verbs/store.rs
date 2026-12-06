//! Where a daemon keeps its bindings and its records of verbs (`docs/contracts.md`, section
//! 4.4): two journals beside the socket, `<socket>.verbs/asked.log` and `acting.log`.
//!
//! A journal is one JSON line for each change, appended and synced before the step the change
//! covers, so a daemon that goes down between the two finds the line when it starts again. A
//! line holds the whole binding or record as it stood after the change, and the last line for a
//! use wins. The file is rewritten with what is still kept at each start, and while the daemon
//! runs once it has grown (`Journal::needs_rewrite`).

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::marker::PhantomData;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_verbs::UseId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::persist;

/// Test-only faults, a comma-separated list. `exit-after:<record>` ends the daemon as soon as a
/// line of that kind is on the disk, which is a crash between a record and the step it covers.
const FAULT: &str = "MUSTER_DAEMON_VERBS_FAULT";

/// The exit status of a daemon that a fault ended.
const FAULT_EXIT: i32 = 70;

/// A journal smaller than this is never rewritten while the daemon runs: rewriting it would cost
/// more than reading it at the next start.
const REWRITE_FROM_BYTES: u64 = 256 * 1024;

/// How long a rewrite that failed waits before it is tried again.
pub(crate) const RETRY_AFTER: Duration = Duration::from_mins(1);

/// How many times its size after the last rewrite a journal grows before it is rewritten again,
/// so that one keeping much is not rewritten for every few lines it gains.
const REWRITE_GROWTH: u64 = 4;

/// Something a journal keeps one of for each use.
pub(crate) trait Kept: Serialize + DeserializeOwned {
    fn use_id(&self) -> &UseId;
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line<T> {
    Put(T),
    Drop(UseId),
    /// A number the journal's owner wants back however many lines are dropped: the next
    /// submission number.
    Mark(u64),
}

/// What a journal held when it was opened.
pub(crate) struct Found<T> {
    pub(crate) kept: Vec<T>,
    pub(crate) mark: u64,
}

#[derive(Debug)]
pub(crate) struct Journal<T> {
    path: PathBuf,
    /// A daemon handing off writes nothing more: its successor has read the file.
    sealed: bool,
    faults: Vec<String>,
    /// How long the file is, as this daemon has written it.
    bytes: u64,
    /// How long the file was after its last rewrite.
    rewritten_bytes: u64,
    rewrite_from_bytes: u64,
    /// Lines written and not yet synced, and whether one of them made the file.
    unsynced: Option<Unsynced>,
    /// A line could not be written, so the file says less than its owner holds.
    behind: bool,
    /// When a rewrite that failed is tried again.
    retry_at: Option<Instant>,
    holds: PhantomData<T>,
}

#[derive(Debug, Clone, Copy)]
struct Unsynced {
    created: bool,
}

/// The directory both journals are in.
pub(crate) fn directory(socket: &Path) -> PathBuf {
    socket.with_extension("verbs")
}

impl<T: Kept> Journal<T> {
    /// Opens the journal at `path` and reads what it kept. A last line cut short is a change
    /// whose step was never taken, and is cut off.
    pub(crate) fn open(path: PathBuf) -> (Journal<T>, Found<T>) {
        let faults = if cfg!(debug_assertions) {
            let faults = std::env::var(FAULT).unwrap_or_default();
            faults.split(',').filter(|fault| !fault.is_empty()).map(str::to_string).collect()
        } else {
            Vec::new()
        };
        let (found, bytes) = read(&path);
        let journal = Journal {
            path,
            sealed: false,
            faults,
            bytes,
            rewritten_bytes: 0,
            rewrite_from_bytes: REWRITE_FROM_BYTES,
            unsynced: None,
            behind: false,
            retry_at: None,
            holds: PhantomData,
        };
        (journal, found)
    }

    /// Whether a line could not be written since the last rewrite. Until the file is rewritten, a
    /// daemon that reads it may carry out a verb whose caller was told it did nothing.
    pub(crate) fn is_behind(&self) -> bool {
        self.behind
    }

    /// Whether to rewrite the file now: it is behind, or has grown enough since its last rewrite.
    pub(crate) fn needs_rewrite(&self) -> bool {
        let threshold =
            self.rewrite_from_bytes.max(self.rewritten_bytes.saturating_mul(REWRITE_GROWTH));
        let due = self.retry_at.is_none_or(|at| Instant::now() >= at);
        !self.sealed && due && (self.behind || self.bytes > threshold)
    }

    #[cfg(test)]
    pub(crate) fn rewrite_from(&mut self, bytes: u64) {
        self.rewrite_from_bytes = bytes;
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Writes `item` as it now stands. `record` names the kind of change, for a fault. An error
    /// means the line is not on the disk, and the step it covers must not be taken.
    pub(crate) fn put(&mut self, record: &str, item: &T) -> Result<(), String> {
        self.put_as(record, item, true)
    }

    /// Writes `item` as it now stands, without waiting for the disk: a power loss may lose the
    /// line until [`Journal::sync_pending`] or a later synced line. For a step that takes no
    /// action the journal must outlive, taken where no wait on a disk is allowed. An error means
    /// the line was not written.
    pub(crate) fn put_unsynced(&mut self, record: &str, item: &T) -> Result<(), String> {
        self.put_as(record, item, false)
    }

    /// Syncs what [`Journal::put_unsynced`] wrote. An error means those lines may not survive a
    /// power loss, and the step they were written for must not be taken.
    pub(crate) fn sync_pending(&mut self) -> Result<(), String> {
        let Some(unsynced) = self.unsynced else { return Ok(()) };
        let synced = std::fs::File::open(&self.path)
            .and_then(|file| file.sync_data())
            .and_then(|()| if unsynced.created { sync_directory(&self.path) } else { Ok(()) });
        match synced {
            Ok(()) => {
                self.unsynced = None;
                Ok(())
            }
            Err(error) => {
                let error = error.to_string();
                self.failed(&error);
                Err(error)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn has_unsynced(&self) -> bool {
        self.unsynced.is_some()
    }

    fn put_as(&mut self, record: &str, item: &T, sync: bool) -> Result<(), String> {
        if self.faults.iter().any(|fault| fault.strip_prefix("fail-at:") == Some(record)) {
            let error = "a fault the test asked for".to_string();
            self.failed(&error);
            return Err(error);
        }
        self.append(&Line::Put(item), sync)?;
        if self.faults.iter().any(|fault| fault.strip_prefix("exit-after:") == Some(record)) {
            std::process::exit(FAULT_EXIT);
        }
        Ok(())
    }

    /// Writes that the use is no longer kept.
    pub(crate) fn dropped(&mut self, use_id: &UseId) -> Result<(), String> {
        self.append(&Line::<&T>::Drop(use_id.clone()), true)
    }

    /// Replaces the file with exactly what is kept, whole or not at all.
    pub(crate) fn rewrite<'a>(&mut self, kept: impl IntoIterator<Item = &'a T>, mark: u64)
    where
        T: 'a,
    {
        if self.sealed {
            return;
        }
        let mut bytes = Vec::new();
        let lines = std::iter::once(Line::Mark(mark)).chain(kept.into_iter().map(Line::Put));
        for line in lines {
            if serde_json::to_writer(&mut bytes, &line).is_err() {
                return;
            }
            bytes.push(b'\n');
        }
        // `persist::write` syncs the directory after the rename, so the new file is the one a
        // power loss leaves.
        let written =
            ensure_directory(&self.path).and_then(|()| persist::write(&self.path, &bytes));
        match written {
            Ok(()) => {
                self.bytes = bytes.len() as u64;
                self.unsynced = None;
                self.rewritten_bytes = self.bytes;
                self.behind = false;
                self.retry_at = None;
            }
            Err(error) => {
                self.failed(&error.to_string());
                self.retry_at = Some(Instant::now() + RETRY_AFTER);
            }
        }
    }

    pub(crate) fn seal(&mut self) {
        self.sealed = true;
    }

    pub(crate) fn unseal(&mut self) {
        self.sealed = false;
    }

    /// Appends `line`. Synced, it also syncs every line written unsynced before it, since a sync
    /// covers the whole file, and the directory if one of them made the file.
    fn append(&mut self, line: &Line<&T>, sync: bool) -> Result<(), String> {
        if self.sealed {
            return Ok(());
        }
        let created_unsynced = self.unsynced.is_some_and(|unsynced| unsynced.created);
        let written =
            serde_json::to_vec(line).map_err(|error| error.to_string()).and_then(|mut bytes| {
                bytes.push(b'\n');
                let created =
                    append(&self.path, &bytes, sync).map_err(|error| error.to_string())?;
                if sync && (created || created_unsynced) {
                    // A new file's name is an entry in its directory, which has to reach the
                    // disk too.
                    sync_directory(&self.path).map_err(|error| error.to_string())?;
                }
                Ok((bytes.len() as u64, created))
            });
        let written = written.map(|(appended, created)| {
            self.bytes += appended;
            self.unsynced =
                if sync { None } else { Some(Unsynced { created: created || created_unsynced }) };
        });
        if let Err(error) = &written {
            self.failed(error);
        }
        written
    }

    fn failed(&mut self, error: &str) {
        self.behind = true;
        log::error(
            "verbs.store.write_failed",
            fields! {
                "file" => self.path.display(),
                "error" => error,
                "impact" => "the step this line was to record is not taken: a verb that was to \
                             be sent, queued or typed ends gave_up with the reason cannot, and \
                             one whose ending could not be written is told its ending all the \
                             same. The file is rewritten as soon as that works; a daemon that \
                             starts before then may tell an ending again, or carry out a verb \
                             whose caller was told it did nothing",
                "check" => "whether the disk is full, and the permissions on the file and its \
                            directory",
            },
        );
    }
}

fn ensure_directory(path: &Path) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    DirBuilder::new().recursive(true).mode(0o700).create(directory)
}

/// Appends `line`, synced when `sync` says so, and says whether this made the file.
fn append(path: &Path, line: &[u8], sync: bool) -> std::io::Result<bool> {
    ensure_directory(path)?;
    let created = !path.exists();
    let mut file = OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    let before = file.metadata()?.len();
    let written = file.write_all(line).and_then(|()| if sync { file.sync_data() } else { Ok(()) });
    if written.is_err() {
        // A fragment left here would join the next line, and cost it too.
        let _ = file.set_len(before);
    }
    written?;
    Ok(created)
}

fn sync_directory(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// What the file kept, and how long it is once a torn last line is cut.
fn read<T: Kept>(path: &Path) -> (Found<T>, u64) {
    let mut found = Found { kept: Vec::new(), mark: 0 };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (found, 0),
        Err(error) => {
            unreadable(path, &error.to_string());
            return (found, 0);
        }
    };
    let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    if whole < bytes.len() {
        // Cut now, or the next append would be written onto the end of the torn line.
        let cut = OpenOptions::new().write(true).open(path).and_then(|file| {
            file.set_len(whole as u64)?;
            file.sync_data()
        });
        if let Err(error) = cut {
            unreadable(path, &format!("its torn last line could not be cut: {error}"));
        }
    }

    let mut kept: BTreeMap<UseId, T> = BTreeMap::new();
    let text = String::from_utf8_lossy(&bytes[..whole]);
    for (number, line) in text.lines().enumerate() {
        match serde_json::from_str::<Line<T>>(line) {
            Ok(Line::Put(item)) => {
                kept.insert(item.use_id().clone(), item);
            }
            Ok(Line::Drop(use_id)) => {
                kept.remove(&use_id);
            }
            Ok(Line::Mark(mark)) => found.mark = found.mark.max(mark),
            Err(error) => log::warn(
                "verbs.store.line_skipped",
                fields! {
                    "file" => path.display(),
                    "line" => number + 1,
                    "error" => error,
                    "impact" => "one change to one verb's record is missing, so that verb may be \
                                 carried out again or reported as it stood before the change",
                    "check" => "whether the file was edited or damaged; the daemon itself never \
                                leaves a line that does not parse",
                },
            ),
        }
    }
    found.kept = kept.into_values().collect();
    (found, whole as u64)
}

fn unreadable(path: &Path, error: &str) {
    log::error(
        "verbs.store.unreadable",
        fields! {
            "file" => path.display(),
            "error" => error,
            "impact" => "the daemon starts without the verbs the file recorded: one that had \
                         acted may act again when its caller repeats it, and one in flight is \
                         never told how it ended",
            "check" => "the file's permissions and contents; it is left where it is",
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Item {
        use_id: UseId,
        standing: String,
    }

    impl Kept for Item {
        fn use_id(&self) -> &UseId {
            &self.use_id
        }
    }

    fn item(use_id: &str, standing: &str) -> Item {
        Item { use_id: UseId(use_id.into()), standing: standing.into() }
    }

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("muster-verbs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        directory.join("d.verbs").join("acting.log")
    }

    #[test]
    fn the_last_line_for_a_use_is_what_a_journal_kept_and_a_dropped_use_is_gone() {
        let path = scratch("fold");
        let (mut journal, found) = Journal::<Item>::open(path.clone());
        assert!(found.kept.is_empty());
        let _ = journal.put("queued", &item("u1", "queued"));
        let _ = journal.put("queued", &item("u2", "queued"));
        let _ = journal.put("started", &item("u1", "started"));
        let _ = journal.dropped(&UseId("u2".into()));

        let (_, found) = Journal::<Item>::open(path);
        assert_eq!(found.kept, vec![item("u1", "started")]);
    }

    #[test]
    fn a_rewrite_keeps_what_is_kept_and_its_mark() {
        let path = scratch("rewrite");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        let _ = journal.put("queued", &item("u1", "queued"));
        journal.rewrite([&item("u3", "done")], 41);
        let _ = journal.put("queued", &item("u4", "queued"));

        let (_, found) = Journal::<Item>::open(path);
        assert_eq!(found.kept, vec![item("u3", "done"), item("u4", "queued")]);
        assert_eq!(found.mark, 41);
    }

    #[test]
    fn a_line_cut_short_is_dropped_and_the_next_line_is_not_written_onto_it() {
        let path = scratch("torn");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        let _ = journal.put("queued", &item("u1", "queued"));
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"put":{"use_id":"u2","stand"#).unwrap();

        let (mut journal, found) = Journal::<Item>::open(path.clone());
        assert_eq!(found.kept, vec![item("u1", "queued")]);
        let _ = journal.put("queued", &item("u3", "queued"));
        let (_, found) = Journal::<Item>::open(path);
        assert_eq!(found.kept, vec![item("u1", "queued"), item("u3", "queued")]);
    }

    #[test]
    fn a_journal_asks_for_a_rewrite_once_it_outgrows_both_the_floor_and_its_last_rewrite() {
        let path = scratch("growth");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        journal.rewrite_from(200);
        while journal.bytes() <= 200 {
            assert!(!journal.needs_rewrite());
            journal.put("queued", &item("u1", "queued")).unwrap();
        }
        assert!(journal.needs_rewrite(), "past the floor");
        assert_eq!(journal.bytes(), std::fs::metadata(&path).unwrap().len());

        let kept: Vec<Item> = (0..8).map(|n| item(&format!("u{n}"), "queued")).collect();
        journal.rewrite(&kept, 7);
        let rewritten = journal.bytes();
        assert_eq!(rewritten, std::fs::metadata(&path).unwrap().len());
        assert!(rewritten > 200 / 4, "a rewrite that keeps much: {rewritten}");
        while journal.bytes() <= 4 * rewritten {
            assert!(!journal.needs_rewrite(), "{} of {}", journal.bytes(), 4 * rewritten);
            journal.put("queued", &item("u1", "queued")).unwrap();
        }
        assert!(journal.needs_rewrite(), "four times what the last rewrite kept");

        let (reopened, _) = Journal::<Item>::open(path);
        assert_eq!(reopened.bytes(), journal.bytes());
    }

    #[test]
    fn an_unsynced_line_is_kept_and_is_synced_by_the_next_synced_line_or_on_demand() {
        let path = scratch("unsynced");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        journal.put_unsynced("binding", &item("u1", "bound")).unwrap();
        assert!(journal.has_unsynced());
        assert_eq!(Journal::<Item>::open(path.clone()).1.kept, vec![item("u1", "bound")]);
        journal.sync_pending().unwrap();
        assert!(!journal.has_unsynced());

        journal.put_unsynced("binding", &item("u2", "bound")).unwrap();
        journal.put("ending", &item("u1", "ended")).unwrap();
        assert!(!journal.has_unsynced(), "a synced line syncs the file before it");
        let (_, found) = Journal::<Item>::open(path);
        assert_eq!(found.kept, vec![item("u1", "ended"), item("u2", "bound")]);
    }

    #[test]
    fn a_sealed_journal_writes_nothing_until_it_is_unsealed() {
        let path = scratch("sealed");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        journal.seal();
        let _ = journal.put("queued", &item("u1", "queued"));
        assert!(Journal::<Item>::open(path.clone()).1.kept.is_empty());

        journal.unseal();
        let _ = journal.put("queued", &item("u1", "queued"));
        assert_eq!(Journal::<Item>::open(path).1.kept, vec![item("u1", "queued")]);
    }

    #[test]
    fn a_line_that_cannot_be_written_is_an_error_the_step_can_act_on() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("unwritable");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        journal.put("queued", &item("u1", "queued")).unwrap();
        let directory = path.parent().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let refused = journal.put("queued", &item("u2", "queued"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(refused.is_err(), "{refused:?}");
        assert!(directory.exists());
        assert_eq!(Journal::<Item>::open(path.clone()).1.kept, vec![item("u1", "queued")]);

        assert!(journal.is_behind() && journal.needs_rewrite());
        journal.rewrite([&item("u1", "ended")], 0);
        assert!(!journal.is_behind() && !journal.needs_rewrite());
        assert_eq!(Journal::<Item>::open(path).1.kept, vec![item("u1", "ended")]);
    }

    #[test]
    fn the_journals_are_readable_by_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("modes");
        let (mut journal, _) = Journal::<Item>::open(path.clone());
        let _ = journal.put("queued", &item("u1", "queued"));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
}
