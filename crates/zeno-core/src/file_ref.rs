//! A file as a value that names its machine (`docs/pane-types.md`, section 11).

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

/// A file or directory on some machine. Two are the same when `daemon` and `path` are, so a file
/// that grows is still the same one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileRef {
    /// The identity of the machine's daemon.
    pub daemon: String,
    /// The machine's name, for showing, and for finding a machine that was rebuilt and has another
    /// identity since.
    #[serde(default)]
    pub machine: String,
    /// Absolute and normalized.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<FileKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    Other,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::File => "file",
            FileKind::Directory => "directory",
            FileKind::Symlink => "symlink",
            FileKind::Other => "other",
        }
    }

    /// What `word` names. A kind that a newer daemon may know is another kind.
    pub fn of(word: &str) -> FileKind {
        let known = [FileKind::File, FileKind::Directory, FileKind::Symlink];
        known.into_iter().find(|kind| kind.as_str() == word).unwrap_or(FileKind::Other)
    }
}

/// An absolute path without `.`, `..`, doubled slashes or a slash at its end. Read from the text
/// alone, since the file may be on another machine, so a `..` after a link goes back over the link.
pub fn normalized(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Where a number goes in a name that is taken: `notes 2.txt`, `a.folder 2`, `.env 2`.
pub fn numbered_parts(name: &str, is_directory: bool) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !is_directory => name.split_at(dot),
        _ => (name, ""),
    }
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
    fn a_normalized_path_says_a_place_in_one_way() {
        for (path, normal) in [
            ("/", "/"),
            ("/a/./b//c/", "/a/b/c"),
            ("/a/b/../../c", "/c"),
            ("/../a", "/a"),
            ("/a b/..c", "/a b/..c"),
        ] {
            assert_eq!(normalized(path), normal);
        }
    }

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
