//! Connecting to a Unix socket with a deadline, which `UnixStream::connect` lacks.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// Connects to the Unix socket at `path`, giving up after `patience` rather than waiting on it.
///
/// `UnixStream::connect` has no deadline, and on Linux a connect to a socket whose listen queue is
/// full blocks until its listener accepts - which a stopped or stuck one never does, and those
/// trying to reach it are what fill its queue. Linux says so at once, as `WouldBlock`, and a
/// connect still under way after `patience` ends as `TimedOut`. macOS refuses a connect to a full
/// queue instead, so there this changes nothing.
pub fn connect_within(path: &Path, patience: Duration) -> std::io::Result<UnixStream> {
    // SAFETY: a plain-old-data C struct, valid zeroed.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= address.sun_path.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the socket path is too long for a unix socket",
        ));
    }
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).unwrap_or_default();
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = libc::c_char::from_ne_bytes([*from]);
    }
    #[cfg(target_os = "macos")]
    {
        address.sun_len = u8::try_from(size_of::<libc::sockaddr_un>()).unwrap_or(u8::MAX);
    }
    // SAFETY: socket returns a new descriptor or -1, and the descriptor is owned at once.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw` is a descriptor this function just made and nothing else holds.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    set_flag(&socket, libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC, true)?;
    set_flag(&socket, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK, true)?;
    let length =
        libc::socklen_t::try_from(size_of::<libc::sockaddr_un>()).unwrap_or(libc::socklen_t::MAX);
    // SAFETY: the address is a valid sockaddr_un of `length` bytes, alive for the call.
    let connected =
        unsafe { libc::connect(socket.as_raw_fd(), std::ptr::from_ref(&address).cast(), length) };
    if connected == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        wait_until_connected(&socket, patience)?;
    }
    set_flag(&socket, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK, false)?;
    Ok(UnixStream::from(socket))
}

/// Waits for a connect in progress to finish, and says how it ended.
fn wait_until_connected(socket: &OwnedFd, patience: Duration) -> std::io::Result<()> {
    let mut waiting = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
    let millis = libc::c_int::try_from(patience.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: one valid pollfd, alive for the call.
    let ready = unsafe { libc::poll(&raw mut waiting, 1, millis) };
    if ready == -1 {
        return Err(std::io::Error::last_os_error());
    }
    if ready == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("the socket did not accept a connection within {patience:?}"),
        ));
    }
    let mut failure: libc::c_int = 0;
    let mut length =
        libc::socklen_t::try_from(size_of::<libc::c_int>()).unwrap_or(libc::socklen_t::MAX);
    // SAFETY: SO_ERROR writes one c_int into `failure`, whose size `length` says.
    let asked = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            std::ptr::from_mut(&mut failure).cast(),
            &raw mut length,
        )
    };
    if asked == -1 {
        return Err(std::io::Error::last_os_error());
    }
    if failure != 0 {
        return Err(std::io::Error::from_raw_os_error(failure));
    }
    Ok(())
}

/// Sets or clears one flag of a descriptor, through the `get`/`set` pair of `fcntl` commands.
fn set_flag(
    socket: &OwnedFd,
    get: libc::c_int,
    set: libc::c_int,
    flag: libc::c_int,
    on: bool,
) -> std::io::Result<()> {
    // SAFETY: fcntl on a descriptor this function's caller owns, reading and writing its flags.
    let flags = unsafe { libc::fcntl(socket.as_raw_fd(), get) };
    if flags == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let flags = if on { flags | flag } else { flags & !flag };
    // SAFETY: as above.
    if unsafe { libc::fcntl(socket.as_raw_fd(), set, flags) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
