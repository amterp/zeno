//! What the kernel says about a pane's processes. One arm per OS the daemon runs on.

use std::path::PathBuf;

/// The working directory of a process, if it still exists and the kernel will say.
#[cfg(target_os = "macos")]
pub(crate) fn cwd(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = i32::try_from(size_of::<libc::proc_vnodepathinfo>()).ok()?;
    // SAFETY: `info` is valid for `size` bytes of writes, which is all proc_pidinfo writes.
    let written = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, info.as_mut_ptr().cast(), size)
    };
    if written != size {
        return None;
    }
    // SAFETY: proc_pidinfo filled the whole struct.
    let info = unsafe { info.assume_init() };
    let path = &info.pvi_cdir.vip_path;
    // SAFETY: the path is a contiguous array of c_char, which has u8's size and alignment, and
    // the slice covers exactly its bytes. (libc splits MAXPATHLEN into 32 rows of 32.)
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(std::ptr::from_ref(path).cast(), size_of_val(path)) };
    let end = bytes.iter().position(|&byte| byte == 0)?;
    (end > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
}

#[cfg(target_os = "linux")]
pub(crate) fn cwd(pid: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Effective uid and parent, without reading argv or environment.
#[cfg(target_os = "macos")]
pub(crate) fn uid_and_parent(pid: i32) -> Option<(u32, i32)> {
    let info = bsd_info(pid).ok()?;
    Some((info.pbi_uid, i32::try_from(info.pbi_ppid).ok()?))
}

#[cfg(target_os = "macos")]
pub(crate) fn bsd_info(pid: i32) -> std::io::Result<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).expect("a small kernel struct");
    // SAFETY: the destination holds exactly the buffer this query is allowed to write.
    let written = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size)
    };
    if written <= 0 {
        return Err(std::io::Error::last_os_error());
    }
    if written != size {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    // SAFETY: proc_pidinfo filled the struct.
    Ok(unsafe { info.assume_init() })
}

#[cfg(target_os = "linux")]
pub(crate) fn uid_and_parent(pid: i32) -> Option<(u32, i32)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let uid = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
    Some((uid.split_whitespace().nth(1)?.parse().ok()?, parent.trim().parse().ok()?))
}

/// The processes of a group that have not ended. One that has ended and waits to be reaped is not
/// among them, though the group exists until then.
#[cfg(target_os = "macos")]
pub(crate) fn living_members(group: i32) -> Vec<i32> {
    /// `PROC_PGRP_ONLY` from `<sys/proc_info.h>`, which the libc crate does not carry.
    const PROC_PGRP_ONLY: u32 = 2;
    let mut pids = vec![0 as libc::pid_t; 1024];
    let size = i32::try_from(size_of_val(pids.as_slice())).expect("a small buffer");
    // SAFETY: the destination holds exactly the buffer this query is allowed to write.
    let written = unsafe {
        libc::proc_listpids(PROC_PGRP_ONLY, group.cast_unsigned(), pids.as_mut_ptr().cast(), size)
    };
    pids.truncate(usize::try_from(written).unwrap_or(0) / size_of::<libc::pid_t>());
    let ended = |pid| match bsd_info(pid) {
        Ok(info) => info.pbi_status == libc::SZOMB,
        Err(error) => error.raw_os_error() == Some(libc::ESRCH),
    };
    pids.retain(|&pid| pid > 0 && !ended(pid));
    pids
}

#[cfg(target_os = "linux")]
pub(crate) fn living_members(group: i32) -> Vec<i32> {
    let Ok(processes) = std::fs::read_dir("/proc") else { return Vec::new() };
    processes
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|pid| {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return false;
            };
            // Past the command, in parentheses that can hold anything: state, parent, group.
            let mut fields = stat.rsplit(')').next().unwrap_or_default().split_whitespace();
            let living = fields.next().is_some_and(|state| !matches!(state, "Z" | "X"));
            living && fields.nth(1).and_then(|id| id.parse().ok()) == Some(group)
        })
        .collect()
}
