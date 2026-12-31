//! The entries of a directory: directories first, then by name, whatever the case.
//!
//! What an entry's size and time are is asked only for those on a page, so a directory with many
//! costs one read of their names.

use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zeno_daemon_proto::work_list::Item;
use zeno_lua::host::IoFailure;

use super::filter::Filter;
use crate::clock;

/// How old a directory's time has to be to tell that nothing changed since. Some file systems
/// count no finer than this, so an entry can come right after a read and leave the time alone.
const SETTLED_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(super) struct Directory {
    path: PathBuf,
    entries: Vec<Entry>,
    names_bytes: usize,
    /// Its time when it was read, if that tells whether it changed since.
    modified: Option<SystemTime>,
}

/// The order of the fields is the order of the entries.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    is_file: bool,
    lowercase: Box<str>,
    name: Box<str>,
}

impl Entry {
    fn new(name: &str, is_directory: bool) -> Entry {
        Entry { is_file: !is_directory, lowercase: name.to_lowercase().into(), name: name.into() }
    }
}

impl Directory {
    pub(super) fn new(path: PathBuf) -> Directory {
        Directory { path, entries: Vec::new(), names_bytes: 0, modified: None }
    }

    /// Reads the names again when they may have changed, and says whether they did. A name that is
    /// not UTF-8 is left out: its file could not be named to any other call. `hold` is told how much
    /// the names take while they are read, and ends that when it fails.
    pub(super) fn look(
        &mut self,
        mut hold: impl FnMut(usize) -> Result<(), IoFailure>,
    ) -> Result<bool, IoFailure> {
        let modified = fs::metadata(&self.path).and_then(|found| found.modified()).ok();
        if modified.is_some() && modified == self.modified {
            return Ok(false);
        }
        let mut entries = Vec::new();
        let mut names_bytes = 0;
        for entry in fs::read_dir(&self.path).map_err(IoFailure::from)? {
            let entry = entry.map_err(IoFailure::from)?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            let kind = entry.file_type().map_err(IoFailure::from)?;
            // What a link leads to is what opening it gives.
            let is_directory = kind.is_dir() || (kind.is_symlink() && entry.path().is_dir());
            let entry = Entry::new(&name, is_directory);
            names_bytes += entry.name.len() + entry.lowercase.len();
            entries.push(entry);
            hold(index_bytes(entries.len(), names_bytes))?;
        }
        entries.sort_unstable();
        let is_settled = |time: &SystemTime| {
            clock::machine_wall().duration_since(*time).is_ok_and(|age| age >= SETTLED_AFTER)
        };
        self.modified = modified.filter(is_settled);
        let changed = entries != self.entries;
        self.names_bytes = names_bytes;
        self.entries = entries;
        Ok(changed)
    }

    pub(super) fn total(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn filter(&self, filter: &mut Filter) {
        filter.matches.truncate(0);
        for entry in &self.entries {
            filter.matches.push(filter.text.is_in(entry.name.as_bytes()));
        }
    }

    /// Where the entry at `path` is, or would be, and whether it is there.
    pub(super) fn position(&self, path: &str, is_directory: bool) -> (usize, bool) {
        let path = Path::new(path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.parent() == Some(&self.path)
            && let Some(at) = self.entries.iter().position(|entry| *entry.name == *name)
        {
            return (at, true);
        }
        let would_be = Entry::new(&name, is_directory);
        (self.entries.partition_point(|entry| *entry < would_be), false)
    }

    pub(super) fn items(&self, positions: &[usize]) -> Vec<Item> {
        let entries = positions.iter().filter_map(|position| self.entries.get(*position));
        entries.map(|entry| item(&self.path, entry)).collect()
    }

    pub(super) fn index_bytes(&self) -> usize {
        index_bytes(self.entries.len(), self.names_bytes)
    }
}

fn index_bytes(entries: usize, names_bytes: usize) -> usize {
    entries * size_of::<Entry>() + names_bytes
}

fn item(directory: &Path, entry: &Entry) -> Item {
    let path = directory.join(&*entry.name);
    let found = found(&path);
    let kind = match &found {
        Ok(found) if found.is_dir() => "directory",
        Ok(found) if found.is_file() => "file",
        Ok(found) if found.is_symlink() => "symlink",
        Err(_) if !entry.is_file => "directory",
        _ => "other",
    };
    let modified = found.as_ref().ok().and_then(|found| found.modified().ok());
    let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    Item {
        text: entry.name.to_string(),
        kind: kind.to_string(),
        size_bytes: found.as_ref().ok().filter(|found| found.is_file()).map(Metadata::len),
        modified_at_ms: since.and_then(|since| u64::try_from(since.as_millis()).ok()),
        ..Item::default()
    }
}

/// What is at a path, or the link itself when it leads nowhere.
fn found(path: &Path) -> io::Result<Metadata> {
    fs::metadata(path).or_else(|_| fs::symlink_metadata(path))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::work::lists::Scratch;

    #[test]
    fn directories_come_first_and_then_names_in_whatever_case() {
        let scratch = Scratch::new("directory");
        let root = &scratch.0;
        for name in ["zoo", "Apples"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        for name in ["b.txt", "C.txt", "a.txt"] {
            fs::write(root.join(name), name).unwrap();
        }
        symlink(root.join("zoo"), root.join("middle")).unwrap();
        symlink(root.join("nowhere"), root.join("broken")).unwrap();
        let mut directory = Directory::new(root.clone());
        assert!(directory.look(|_| Ok(())).unwrap());
        assert!(!directory.look(|_| Ok(())).unwrap(), "nothing changed");

        let items = directory.items(&(0..directory.total()).collect::<Vec<_>>());
        let shown: Vec<_> =
            items.iter().map(|item| (&*item.text, &*item.kind, item.size_bytes)).collect();
        assert_eq!(
            shown,
            [
                ("Apples", "directory", None),
                ("middle", "directory", None),
                ("zoo", "directory", None),
                ("a.txt", "file", Some(5)),
                ("b.txt", "file", Some(5)),
                ("broken", "symlink", None),
                ("C.txt", "file", Some(5)),
            ]
        );
        let mut filter = Filter::new("C.T").unwrap();
        directory.filter(&mut filter);
        assert_eq!(filter.matches.from(0).collect::<Vec<_>>(), [6]);

        let path = |name: &str| root.join(name).to_str().unwrap().to_string();
        assert_eq!(directory.position(&path("b.txt"), false), (4, true));
        assert_eq!(directory.position("/elsewhere/b.txt", false), (4, false));
        fs::remove_file(root.join("b.txt")).unwrap();
        assert!(directory.look(|_| Ok(())).unwrap());
        assert_eq!(directory.position(&path("b.txt"), false), (4, false), "where it was");
        assert_eq!(directory.position(&path("later"), true), (1, false));
        assert_eq!(directory.position(&path("z"), false), (6, false), "after the last");
    }

    #[test]
    fn a_directory_with_too_many_entries_is_given_up_while_it_is_read() {
        let scratch = Scratch::new("too-many");
        for name in 0..10 {
            fs::write(scratch.0.join(name.to_string()), "").unwrap();
        }
        let mut directory = Directory::new(scratch.0.clone());
        let nine_bytes = index_bytes(9, 9 * 2);
        let hold = |bytes| if bytes > nine_bytes { Err(IoFailure::new("full")) } else { Ok(()) };
        assert_eq!(directory.look(hold).unwrap_err().reason, "full");
        assert_eq!(directory.total(), 0);
        assert!(directory.look(|_| Ok(())).unwrap());
    }

    /// macOS refuses to make such a file.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf_8_is_not_taken_for_another() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let scratch = Scratch::new("no-utf-8");
        fs::write(scratch.0.join(OsStr::from_bytes(b"\xff")), "one").unwrap();
        fs::write(scratch.0.join("\u{fffd}"), "other").unwrap();
        let mut directory = Directory::new(scratch.0.clone());
        assert!(directory.look(|_| Ok(())).unwrap());
        assert_eq!(directory.total(), 1);
        assert_eq!(directory.items(&[0])[0].size_bytes, Some(5));
    }
}
