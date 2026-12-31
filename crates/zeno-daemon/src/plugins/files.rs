use std::fs::{self, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use zeno_lua::host::{FileStat, IoFailure, MAX_FILE_BYTES, WriteFile, expand_home};

use super::write_turns::Turn;
use crate::test_hold;

pub(crate) fn checked_path(path: &str, home: &str) -> Result<PathBuf, IoFailure> {
    if path.is_empty() || path.contains('\0') {
        return Err(IoFailure::new("invalid_path"));
    }
    if home.is_empty() && (path == "~" || path.starts_with("~/")) {
        return Err(IoFailure::new("home_unavailable"));
    }
    Ok(PathBuf::from(expand_home(path, home)))
}

fn regular(metadata: &Metadata) -> Result<(), IoFailure> {
    if metadata.is_file() { Ok(()) } else { Err(IoFailure::new("not_regular")) }
}

pub(crate) fn read(path: &str, home: &str, max_bytes: usize) -> Result<Vec<u8>, IoFailure> {
    let path = checked_path(path, home)?;
    regular(&fs::metadata(&path).map_err(IoFailure::from)?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(IoFailure::from)?;
    let metadata = file.metadata().map_err(IoFailure::from)?;
    regular(&metadata)?;
    test_hold::mark_and_wait(&path.with_added_extension("hold"));
    let max_bytes = max_bytes.min(MAX_FILE_BYTES);
    let size_bytes = usize::try_from(metadata.len())
        .ok()
        .filter(|bytes| *bytes <= max_bytes)
        .ok_or_else(|| IoFailure::new("too_large"))?;
    let mut content = Vec::with_capacity(size_bytes);
    file.take((max_bytes + 1) as u64).read_to_end(&mut content).map_err(IoFailure::from)?;
    if content.len() > max_bytes {
        return Err(IoFailure::new("too_large"));
    }
    Ok(content)
}

/// Writes the file once every earlier write to it has ended, if it is `still_wanted` then.
pub(crate) fn write(
    path: &str,
    home: &str,
    content: &[u8],
    options: WriteFile,
    still_wanted: &dyn Fn() -> bool,
) -> Result<(), IoFailure> {
    if content.len() > MAX_FILE_BYTES {
        return Err(IoFailure::new("too_large"));
    }
    let path = checked_path(path, home)?;
    let _turn = Turn::wait_for(&path, still_wanted).ok_or_else(|| IoFailure::new("cancelled"))?;
    let directory =
        path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mode = match path.symlink_metadata() {
        Ok(metadata) => {
            regular(&metadata)?;
            Some(metadata.permissions().mode() & 0o777)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(IoFailure::from(error)),
    };
    if options.create_parents {
        fs::create_dir_all(directory).map_err(IoFailure::from)?;
    }
    if options.atomic && !options.append {
        return replace(&path, directory, content, mode).map_err(IoFailure::from);
    }
    let mut file = OpenOptions::new()
        .write(true)
        .append(options.append)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(IoFailure::from)?;
    regular(&file.metadata().map_err(IoFailure::from)?)?;
    if !options.append {
        file.set_len(0).map_err(IoFailure::from)?;
    }
    file.write_all(content).map_err(IoFailure::from)
}

fn replace(path: &Path, directory: &Path, content: &[u8], mode: Option<u32>) -> io::Result<()> {
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let temporary = directory.join(format!(".zeno-write-{:016x}", u64::from_ne_bytes(random)));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    let result = (|| {
        file.write_all(content)?;
        if let Some(mode) = mode {
            file.set_permissions(Permissions::from_mode(mode))?;
        }
        file.sync_data()?;
        test_hold::hold_first(&path.with_added_extension("hold"));
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn stat(path: &str, home: &str) -> Result<Option<FileStat>, IoFailure> {
    let path = checked_path(path, home)?;
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(IoFailure::from(error)),
    };
    let file_type = metadata.file_type();
    let kind = if file_type.is_file() {
        "file"
    } else if file_type.is_dir() {
        "directory"
    } else if file_type.is_symlink() {
        "symlink"
    } else if file_type.is_fifo() {
        "fifo"
    } else if file_type.is_socket() {
        "socket"
    } else if file_type.is_block_device() {
        "block_device"
    } else if file_type.is_char_device() {
        "char_device"
    } else {
        "other"
    };
    let modified_at_ms =
        metadata.modified().ok().and_then(|time| match time.duration_since(UNIX_EPOCH) {
            Ok(since) => i64::try_from(since.as_millis()).ok(),
            Err(before) => i64::try_from(before.duration().as_millis()).ok().map(|ms| -ms),
        });
    Ok(Some(FileStat { kind, size_bytes: metadata.len(), modified_at_ms }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_rename_removes_its_temporary_file() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let directory =
            Scratch(std::env::temp_dir().join(format!("zeno-fs-{}", std::process::id())));
        fs::create_dir_all(&directory.0).unwrap();
        let destination = directory.0.join("destination");
        fs::create_dir(&destination).unwrap();
        assert!(replace(&destination, &directory.0, b"fixture", None).is_err());
        assert!(destination.is_dir());
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    }
}
