use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use zeno_daemon_client::directory_sync::{DIRECTORY_ENTRIES, harness_items};

#[derive(Default)]
pub(crate) struct HarnessWatch {
    latest: Option<(PathBuf, Snapshot)>,
    pending: bool,
}

impl HarnessWatch {
    /// Waits for two consecutive scans to agree so a save spanning several files syncs once.
    pub(super) fn changed(&mut self, root: Option<&Path>) -> bool {
        let Some(root) = root else {
            *self = Self::default();
            return false;
        };
        let Ok(snapshot) = Snapshot::read(root) else {
            return false;
        };
        if self.latest.as_ref().is_some_and(|(path, last)| path == root && *last == snapshot) {
            return std::mem::take(&mut self.pending);
        }
        self.latest = Some((root.to_path_buf(), snapshot));
        self.pending = true;
        false
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot(Vec<(PathBuf, Option<Vec<File>>)>);

#[derive(PartialEq, Eq)]
struct File {
    path: PathBuf,
    inode: u64,
    changed_at_sec: i64,
    changed_at_ns: i64,
    modified_at_sec: i64,
    modified_at_ns: i64,
}

impl Snapshot {
    fn read(root: &Path) -> io::Result<Self> {
        harness_items(root)?
            .into_iter()
            .map(|item| Ok((item.name, Self::directory(&item.path)?)))
            .collect::<io::Result<Vec<_>>>()
            .map(Self)
    }

    fn directory(root: &Path) -> io::Result<Option<Vec<File>>> {
        let changed = |path, meta: fs::Metadata| File {
            path,
            inode: meta.ino(),
            changed_at_sec: meta.ctime(),
            changed_at_ns: meta.ctime_nsec(),
            modified_at_sec: meta.mtime(),
            modified_at_ns: meta.mtime_nsec(),
        };
        let mut files = vec![changed(PathBuf::new(), fs::metadata(root)?)];
        let mut dirs = vec![PathBuf::new()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(root.join(&dir))? {
                // A directory over the packer's entry limit cannot change what sync sends.
                if files.len() > DIRECTORY_ENTRIES {
                    return Ok(None);
                }
                let entry = entry?;
                let path = dir.join(entry.file_name());
                let meta = fs::symlink_metadata(entry.path())?;
                if meta.is_dir() {
                    dirs.push(path.clone());
                }
                files.push(changed(path, meta));
            }
        }
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Some(files))
    }
}
