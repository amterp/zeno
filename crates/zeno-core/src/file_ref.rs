//! A file as a value that names its machine (`docs/pane-types.md`, section 11).

use std::hash::{Hash, Hasher};

/// A file or directory on some machine. Two are the same when `daemon` and `path` are, so a file
/// that grows is still the same one.
#[derive(Debug, Clone, Default)]
pub struct FileRef {
    /// The identity of the machine's daemon.
    pub daemon: String,
    /// The machine's name, for showing, and for finding a machine that was rebuilt and has another
    /// identity since.
    pub machine: String,
    /// Absolute and normalized.
    pub path: String,
    pub kind: Option<FileKind>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    Other,
}

impl PartialEq for FileRef {
    fn eq(&self, other: &FileRef) -> bool {
        (&self.daemon, &self.path) == (&other.daemon, &other.path)
    }
}

impl Eq for FileRef {}

impl Hash for FileRef {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (&self.daemon, &self.path).hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_the_same_while_its_machine_and_path_are() {
        let log = FileRef {
            daemon: "d1".into(),
            machine: "devenv".into(),
            path: "/var/log/app".into(),
            size_bytes: Some(10),
            ..FileRef::default()
        };
        assert_eq!(log, FileRef { machine: "renamed".into(), size_bytes: Some(20), ..log.clone() });
        assert_ne!(log, FileRef { daemon: "d2".into(), ..log.clone() });
        assert_ne!(log, FileRef { path: "/var/log/other".into(), ..log.clone() });
    }
}
