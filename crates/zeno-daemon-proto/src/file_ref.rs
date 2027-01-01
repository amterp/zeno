//! Files as a pane's type names them, and as they travel.

use zeno_core::file_ref::{FileKind, FileRef};

use crate::FileRef as Wire;

impl From<FileRef> for Wire {
    fn from(file: FileRef) -> Wire {
        let FileRef { daemon, machine, path, kind, size_bytes } = file;
        let kind = kind.map(|kind| kind.as_str().to_string());
        Wire { daemon, machine, path, kind, size_bytes }
    }
}

impl From<Wire> for FileRef {
    fn from(file: Wire) -> FileRef {
        let Wire { daemon, machine, path, kind, size_bytes } = file;
        FileRef { daemon, machine, path, kind: kind.as_deref().map(FileKind::of), size_bytes }
    }
}
