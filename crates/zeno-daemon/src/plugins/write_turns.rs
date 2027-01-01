//! Writes to one file happen one after another, in the order they were asked for.
//!
//! Nothing can stop a write on a disk that does not answer, so it goes on after nobody waits for it
//! any more. If a newer write ran beside it, the older one could finish last and replace it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use zeno_core::diagnostics::poison;

/// How often a write that waits asks whether anybody still wants it.
const ASKS_EVERY: Duration = Duration::from_millis(100);

/// The numbers of the writes to each file, the one that runs first.
static WRITES: LazyLock<Mutex<HashMap<PathBuf, VecDeque<u64>>>> = LazyLock::new(Mutex::default);
static ENDED: Condvar = Condvar::new();

fn writes() -> MutexGuard<'static, HashMap<PathBuf, VecDeque<u64>>> {
    poison::lock(&WRITES, "plugins.writes")
}

/// Keeps every later write to its file waiting until it is dropped.
#[derive(Debug)]
pub(super) struct Turn {
    file: PathBuf,
    number: u64,
}

impl Turn {
    /// Waits until every earlier write to `path` has ended. None as soon as this one is not
    /// `still_wanted`.
    pub(super) fn wait_for(path: &Path, still_wanted: &dyn Fn() -> bool) -> Option<Turn> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let turn = Turn { file: one_spelling(path), number: NEXT.fetch_add(1, Ordering::Relaxed) };
        let mut waiting = writes();
        waiting.entry(turn.file.clone()).or_default().push_back(turn.number);
        loop {
            if !still_wanted() {
                // Dropping the turn takes the lock.
                drop(waiting);
                return None;
            }
            if waiting.get(&turn.file).and_then(VecDeque::front) == Some(&turn.number) {
                return Some(turn);
            }
            waiting =
                ENDED.wait_timeout(waiting, ASKS_EVERY).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut waiting = writes();
        if let Some(numbers) = waiting.get_mut(&self.file) {
            numbers.retain(|number| *number != self.number);
            if numbers.is_empty() {
                waiting.remove(&self.file);
            }
        }
        drop(waiting);
        ENDED.notify_all();
    }
}

/// The same path for every way to write it. A write may make its directory, and the next one has to
/// find the same path then, so it goes by the closest directory that exists.
fn one_spelling(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let real = path.ancestors().skip(1).find_map(|directory| {
        Some(directory.canonicalize().ok()?.join(path.strip_prefix(directory).ok()?))
    });
    real.unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_to_one_file_take_turns_and_one_that_nobody_wants_gives_its_up() {
        let directory = std::env::temp_dir();
        let path = directory.join(format!("zeno-turns-{}", std::process::id()));
        let respelled = directory.join(".").join(path.file_name().unwrap());
        let first = Turn::wait_for(&path, &|| true).unwrap();
        assert!(Turn::wait_for(&directory.join("another"), &|| true).is_some());

        let until = std::time::Instant::now() + ASKS_EVERY / 2;
        let given_up = Turn::wait_for(&respelled, &|| std::time::Instant::now() < until);
        assert!(given_up.is_none(), "it ran beside the first");

        drop(first);
        assert!(Turn::wait_for(&respelled, &|| true).is_some());
        assert!(!writes().contains_key(&one_spelling(&path)));
    }

    #[test]
    fn a_file_keeps_its_spelling_when_its_directory_is_made() {
        let root = std::env::temp_dir().join(format!("zeno-spelling-{}", std::process::id()));
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let path = root.join("link/new/file");
        let before = one_spelling(&path);
        std::fs::create_dir(root.join("real/new")).unwrap();
        let after = one_spelling(&path);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(before, after);
        assert!(before.ends_with("real/new/file"), "{}", before.display());
    }
}
