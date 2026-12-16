use std::ffi::{CStr, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::REPORT_WRITTEN_EARLY_MS;

pub(super) fn reports_directory(core_pattern: &Path, directory: &Path) -> Option<PathBuf> {
    let pattern = fs::read_to_string(core_pattern).ok()?;
    let handler = pattern.strip_prefix('|')?.split_ascii_whitespace().next()?;
    if Path::new(handler).file_name()? != OsStr::new("systemd-coredump") {
        return None;
    }
    fs::read_dir(directory).ok()?;
    Some(directory.to_path_buf())
}

pub(super) fn find_dump(directory: &Path, pid: u32, since_ms: u64) -> io::Result<Option<PathBuf>> {
    // SAFETY: geteuid takes no arguments and reads the current process's effective UID.
    let uid = unsafe { libc::geteuid() };
    let earliest =
        UNIX_EPOCH + Duration::from_millis(since_ms.saturating_sub(REPORT_WRITTEN_EARLY_MS));
    Ok(fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let path = entry.path();
            let timestamp_us = dump_timestamp_us(&path, pid, uid, earliest)?;
            (timestamp_us / 1_000 <= since_ms).then_some((timestamp_us, path))
        })
        .max_by_key(|(timestamp_us, _)| *timestamp_us)
        .map(|(_, path)| path))
}

fn dump_timestamp_us(path: &Path, pid: u32, uid: u32, earliest: SystemTime) -> Option<u64> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let opened = file.metadata().ok()?;
    // The kernel timestamps the start of the dump. A large dump can finish much later.
    if !opened.is_file()
        || opened.modified().ok()? < earliest
        || decimal_attribute(&file, c"user.coredump.pid")? != u64::from(pid)
        || decimal_attribute(&file, c"user.coredump.uid")? != u64::from(uid)
    {
        return None;
    }
    let timestamp_us = decimal_attribute(&file, c"user.coredump.timestamp")?;
    let named = fs::symlink_metadata(path).ok()?;
    (opened.dev() == named.dev() && opened.ino() == named.ino()).then_some(timestamp_us)
}

fn decimal_attribute(file: &File, name: &CStr) -> Option<u64> {
    let mut bytes = [0_u8; 24];
    // SAFETY: The descriptor and name stay live for the read, and the buffer length bounds the write.
    let len = unsafe {
        libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), bytes.as_mut_ptr().cast(), bytes.len())
    };
    std::str::from_utf8(bytes.get(..usize::try_from(len).ok()?)?).ok()?.parse().ok()
}
