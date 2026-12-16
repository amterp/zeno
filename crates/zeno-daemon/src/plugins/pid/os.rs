use std::io;
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::os::fd::{FromRawFd, OwnedFd};
use std::time::Duration;

#[cfg(target_os = "macos")]
pub(super) fn start_time_ns(pid: i32) -> io::Result<Option<u64>> {
    let info = match crate::process::bsd_info(pid) {
        Ok(info) => info,
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
        Err(error) => return Err(error),
    };
    if info.pbi_status == libc::SZOMB {
        return Ok(None);
    }
    let start = Duration::from_secs(info.pbi_start_tvsec)
        .checked_add(Duration::from_micros(info.pbi_start_tvusec))
        .ok_or_else(invalid_start)?;
    nanos(start).map(Some)
}

#[cfg(target_os = "linux")]
pub(super) fn start_time_ns(pid: i32) -> io::Result<Option<u64>> {
    let proc_stat = match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(proc_stat) => proc_stat,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let (state, start_ticks) = stat_fields(&proc_stat).ok_or_else(invalid_start)?;
    if matches!(state, "Z" | "X" | "x") {
        return Ok(None);
    }
    let (boot_at_s, ticks_per_s) = linux_clock()?;
    let fraction_ns = ((u128::from(start_ticks % ticks_per_s) * 1_000_000_000)
        / u128::from(ticks_per_s))
    .try_into()
    .map_err(|_| invalid_start())?;
    let started_at = Duration::from_secs(boot_at_s)
        .checked_add(Duration::from_secs(start_ticks / ticks_per_s))
        .and_then(|start| start.checked_add(Duration::from_nanos(fraction_ns)))
        .ok_or_else(invalid_start)?;
    nanos(started_at).map(Some)
}

#[cfg(target_os = "linux")]
fn stat_fields(stat: &[u8]) -> Option<(&str, u64)> {
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = std::str::from_utf8(&stat[end + 1..]).ok()?.split_ascii_whitespace();
    let state = fields.next()?;
    // State is field 3. Start time is field 22.
    Some((state, fields.nth(18)?.parse().ok()?))
}

#[cfg(target_os = "linux")]
fn linux_clock() -> io::Result<(u64, u64)> {
    use std::sync::OnceLock;
    static CLOCK: OnceLock<(u64, u64)> = OnceLock::new();
    if let Some(clock) = CLOCK.get() {
        return Ok(*clock);
    }
    let stat = std::fs::read_to_string("/proc/stat")?;
    let boot_at_s = stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse().ok())
        .ok_or_else(invalid_start)?;
    // SAFETY: sysconf takes one scalar selector.
    let ticks_per_s = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(invalid_start)?;
    Ok(*CLOCK.get_or_init(|| (boot_at_s, ticks_per_s)))
}

fn nanos(start: Duration) -> io::Result<u64> {
    u64::try_from(start.as_nanos()).map_err(|_| invalid_start())
}

fn invalid_start() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "could not read the process start time")
}

#[cfg(target_os = "macos")]
pub(super) fn register(pid: i32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: kqueue returns a descriptor we own on success.
    let fd = unsafe { libc::kqueue() };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful kqueue call handed over ownership.
    let queue = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: the queue keeps the descriptor open through fcntl.
    if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: a zeroed kevent is valid before the registration fields are filled in.
    let mut change: libc::kevent = unsafe { std::mem::zeroed() };
    change.ident = pid.cast_unsigned() as libc::uintptr_t;
    change.filter = libc::EVFILT_PROC;
    change.flags = libc::EV_ADD | libc::EV_ONESHOT;
    change.fflags = libc::NOTE_EXIT;
    loop {
        // SAFETY: one valid change and zero output events. This call only registers the filter.
        if unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &raw const change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } != -1
        {
            return Ok(Some(queue));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn register(pid: i32) -> io::Result<Option<OwnedFd>> {
    // SAFETY: pidfd_open takes a PID and flags and returns a close-on-exec descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd == -1 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOSYS | libc::EINVAL | libc::EPERM | libc::EACCES | libc::EOPNOTSUPP) => {
                Ok(None)
            }
            _ => Err(error),
        };
    }
    // SAFETY: the successful pidfd_open call handed over ownership.
    let fd = unsafe {
        OwnedFd::from_raw_fd(i32::try_from(fd).expect("the OS returned a file descriptor"))
    };
    Ok(Some(fd))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn proc_stat_uses_field_22_even_when_the_command_contains_parentheses_and_spaces() {
        let stat = b"987 (a ) \xff process (with spaces)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20";
        assert_eq!(super::stat_fields(stat), Some(("S", 12345)));
        assert_eq!(super::stat_fields(b"123 bad data"), None);
    }
}
