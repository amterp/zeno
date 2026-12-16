//! Waiting for a frame to begin.
//!
//! A read timeout would not do: one that runs out part way through a frame loses the part already
//! read, and everything after it is taken for other frames.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Instant;

/// Whether `stream` has something to read, the end included, before `deadline`.
pub(crate) fn readable_before(stream: &UnixStream, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        let mut watched = libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: `watched` is one valid pollfd, for the length given.
        match unsafe { libc::poll(&raw mut watched, 1, ms) } {
            0 => return false,
            -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return true,
        }
    }
}
