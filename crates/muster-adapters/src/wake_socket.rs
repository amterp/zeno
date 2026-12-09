//! The bounded Unix wake socket: how Muster wakes a session it reaches by a socket rather than a pane
//! (MIP-4, section 6). A harness declares which environment variable carries a session's socket
//! and what one wake is, in its `adapter.toml`; everything else here is the transport's, the same
//! for every harness. A wake is one line, on a connection opened only once the line is ready,
//! within a second, and written within a second; a session is there while its socket accepts a
//! connection; and a socket is its path and inode, since a path a process id names is reused.
//! Every look at a socket's path has a deadline, since the path may be on a mount that stopped
//! answering.

use std::collections::BTreeSet;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// The one transport there is, as `adapter.toml` names it.
pub const TRANSPORT: &str = "unix-line";

/// Where a wake's text goes in the line a harness declares, written as a JSON string.
pub const TEXT_AS_JSON: &str = "{text:json}";

/// Placeholder names reserved for later adapter contract versions so adding sender, message id,
/// or session id does not clash with literal text an adapter already writes.
pub const RESERVED_PLACEHOLDERS: &[&str] = &[
    "{sender}",
    "{sender:json}",
    "{message_id}",
    "{message_id:json}",
    "{session_id}",
    "{session_id:json}",
];

/// How long a write to a wake socket may take. A session's wake socket is served by its own event loop on
/// this machine, so a line that takes longer is one that is not being read.
const PATIENCE: Duration = Duration::from_secs(1);

/// How long looking up a socket's path may take. A path on a local disk answers in microseconds,
/// so one that takes this long is on a mount that is not answering, such as NFS or a stalled FUSE
/// volume, and a lookup there can block for as long as the mount does.
const LOOKUP_PATIENCE: Duration = Duration::from_secs(1);

/// A harness's wake socket, as its adapter declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeSocketSpec {
    /// The environment variable a session gives its children, holding its socket's path.
    pub environment: String,
    /// One wake, with [`TEXT_AS_JSON`] where its text goes.
    pub wake: String,
}

impl WakeSocketSpec {
    /// A wake socket declared with `environment` and `wake`, or what is wrong with them, worded to
    /// follow "has a wake socket whose".
    pub fn new(
        environment: impl Into<String>,
        wake: impl Into<String>,
    ) -> Result<WakeSocketSpec, String> {
        let (environment, wake) = (environment.into(), wake.into());
        if environment.is_empty() || environment.contains(['=', '\0']) {
            return Err(format!("environment {environment:?} is not a variable's name"));
        }
        if !wake.contains(TEXT_AS_JSON) {
            return Err(format!("wake has no {TEXT_AS_JSON}, so no wake would say anything"));
        }
        if wake.contains(['\n', '\r']) {
            return Err("wake holds a line break, and a wake is one line".to_string());
        }
        if let Some(reserved) =
            RESERVED_PLACEHOLDERS.iter().find(|placeholder| wake.contains(*placeholder))
        {
            return Err(format!(
                "wake uses {reserved}, which is reserved for a later adapter contract version"
            ));
        }
        Ok(WakeSocketSpec { environment, wake })
    }

    /// The line that wakes a session with `text`, without its line break.
    pub fn encode(&self, text: &str) -> String {
        encode(&self.wake, text)
    }
}

/// The line `wake`, a wake as an adapter declares one, makes of `text`: `text` as a JSON string
/// where [`TEXT_AS_JSON`] is.
pub fn encode(wake: &str, text: &str) -> String {
    wake.replace(TEXT_AS_JSON, &serde_json::Value::from(text).to_string())
}

/// What to check when a session running `harness` would not take a wake.
pub fn failure_check(harness: &str) -> String {
    format!(
        "whether its {harness} session has exited; a session that is still running and refuses \
         its wake socket is a bug, in the harness or in its adapter's wake socket"
    )
}

/// The inode of the socket at `path`; none for anything else, which is looked at and never
/// opened, as a FIFO would block its opener. None too for a path whose filesystem does not answer
/// in time.
pub fn socket_inode(path: &str) -> Option<u64> {
    use std::os::unix::fs::FileTypeExt;
    let owned = path.to_string();
    let looked = looked_up(path, LOOKUP_PATIENCE, move || {
        let found = std::fs::metadata(&owned).ok()?;
        found.file_type().is_socket().then(|| found.ino())
    });
    looked.ok().flatten()
}

fn inode(socket: &str) -> std::io::Result<u64> {
    std::fs::metadata(socket).map(|metadata| metadata.ino())
}

/// A new session can bind an old session's path after the system reuses its process id.
fn is_same_socket(socket: &str, expected_inode: u64) -> bool {
    inode(socket).is_ok_and(|inode| inode == expected_inode)
}

/// Hands the session one line, returning why it could not.
pub fn deliver(socket: &str, expected_inode: u64, line: &str) -> Result<(), String> {
    let owned = socket.to_string();
    let reached = looked_up(socket, LOOKUP_PATIENCE + PATIENCE, move || {
        if !is_same_socket(&owned, expected_inode) {
            return Err(format!("{owned} is gone, or belongs to another session now"));
        }
        connect_within(Path::new(&owned), PATIENCE).map_err(|error| format!("{owned}: {error}"))
    });
    let mut connection = reached.map_err(|Stalled| {
        format!(
            "{socket}: its filesystem did not answer within {:?}; the path may be on a mount that \
             has stopped responding",
            LOOKUP_PATIENCE + PATIENCE
        )
    })??;
    connection.set_write_timeout(Some(PATIENCE)).map_err(|error| error.to_string())?;
    let mut line = line.to_string();
    line.push('\n');
    connection.write_all(line.as_bytes()).map_err(|error| format!("{socket}: {error}"))
}

/// Connecting without sending a line leaves nothing in the session's conversation. A socket whose
/// filesystem does not answer in time is not there.
pub fn alive(socket: &str, expected_inode: u64) -> bool {
    let owned = socket.to_string();
    looked_up(socket, LOOKUP_PATIENCE + PATIENCE, move || {
        is_same_socket(&owned, expected_inode)
            && connect_within(Path::new(&owned), PATIENCE).is_ok()
    })
    .unwrap_or(false)
}

/// A look at a path that did not finish within its deadline.
#[derive(Debug, PartialEq, Eq)]
struct Stalled;

/// The paths a look is running at, and a signal each time one finishes.
static LOOKING: (Mutex<BTreeSet<String>>, Condvar) = (Mutex::new(BTreeSet::new()), Condvar::new());

fn looking() -> MutexGuard<'static, BTreeSet<String>> {
    LOOKING.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `look` at `path` returns, or [`Stalled`] once `patience` has passed. A system call on a
/// hung mount cannot be interrupted, so `look` runs on a thread of its own, which is left behind
/// when it outlasts its caller. Only one look at a path runs at a time: a caller arriving while
/// another's is running waits for it within its own `patience`, so a path whose mount hangs holds
/// one thread, however often it is asked about.
fn looked_up<T: Send + 'static>(
    path: &str,
    patience: Duration,
    look: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Stalled> {
    let deadline = Instant::now() + patience;
    let mut paths = looking();
    while paths.contains(path) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Stalled);
        }
        paths = LOOKING.1.wait_timeout(paths, left).unwrap_or_else(PoisonError::into_inner).0;
    }
    // The path may be let go just as the deadline passes: a look started then has no time left
    // to answer in, and would hold the path for the next caller.
    if Instant::now() >= deadline {
        return Err(Stalled);
    }
    paths.insert(path.to_string());
    drop(paths);
    let (answer, answered) = mpsc::sync_channel(1);
    let finished = Finished(path.to_string());
    let spawned =
        std::thread::Builder::new().name("wake_socket-lookup".to_string()).spawn(move || {
            let _finished = finished;
            let _ = answer.send(look());
        });
    if spawned.is_err() {
        // The closure, and with it `finished`, was dropped, which let the path go.
        return Err(Stalled);
    }
    answered.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_| Stalled)
}

/// Lets its path go once its look returns or unwinds.
struct Finished(String);

impl Drop for Finished {
    fn drop(&mut self) {
        looking().remove(&self.0);
        LOOKING.1.notify_all();
    }
}

/// Connects to a session's wake socket, giving up after `patience` rather than waiting on it.
///
/// `UnixStream::connect` has no deadline, and on Linux a connect to a socket whose listen queue is
/// full blocks until the session accepts - which a stopped session never does, and the probes
/// themselves are what fill its queue. A probe holding up the message service for as long as a
/// session is stopped is every post and read on the machine stopping with it. macOS refuses such
/// a connect instead, so there this changes nothing.
fn connect_within(path: &Path, patience: Duration) -> std::io::Result<UnixStream> {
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
            format!("the session did not accept a connection within {patience:?}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_wake_that_cannot_say_anything_or_spans_lines_is_refused() {
        assert!(WakeSocketSpec::new("", "{text:json}").unwrap_err().contains("not a variable"));
        assert!(WakeSocketSpec::new("A=B", "{text:json}").unwrap_err().contains("not a variable"));
        assert!(WakeSocketSpec::new("A", "{text}").unwrap_err().contains("no {text:json}"));
        assert!(WakeSocketSpec::new("A", "{text:json}\n").unwrap_err().contains("line break"));
    }

    fn socket_path(name: &str) -> std::path::PathBuf {
        let path = std::path::PathBuf::from(format!(
            "/tmp/muster-wake socket-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn a_listening_wake_socket_is_reached_and_a_gone_one_is_not() {
        let path = socket_path("listening");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("binds");
        assert!(connect_within(&path, PATIENCE).is_ok());
        drop(listener);
        let _ = std::fs::remove_file(&path);
        assert!(connect_within(&path, PATIENCE).is_err());
    }

    #[test]
    fn a_wake_writes_one_line_to_the_socket_it_was_addressed_to() {
        let path = socket_path("wake");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("binds");
        let socket = path.to_str().unwrap();
        let socket_inode = inode(socket).unwrap();
        let stale_inode = socket_inode.wrapping_add(1);
        assert!(!alive(socket, stale_inode));
        assert_eq!(
            deliver(socket, stale_inode, "stale").unwrap_err(),
            format!("{socket} is gone, or belongs to another session now")
        );

        let wake = WakeSocketSpec::new("SPROCKET_WAKE_SOCKET", r#"{"say":{text:json},"to":"me"}"#)
            .unwrap();
        deliver(socket, socket_inode, &wake.encode("first\nsecond \"quoted\" \\")).unwrap();
        let (mut arrived, _) = listener.accept().unwrap();
        // Ignore EINVAL on macOS when the peer has already closed the socket before accept().
        let _ = arrived.set_read_timeout(Some(PATIENCE));
        let mut line = String::new();
        arrived.read_to_string(&mut line).unwrap();
        assert_eq!(line, concat!(r#"{"say":"first\nsecond \"quoted\" \\","to":"me"}"#, "\n"));
        drop(listener);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reserved_placeholders_are_refused() {
        for placeholder in RESERVED_PLACEHOLDERS {
            let wake = format!(r#"{{"text":{{text:json}},"extra":"{placeholder}"}}"#);
            let error = WakeSocketSpec::new("SPROCKET_WAKE_SOCKET", &wake).unwrap_err();
            assert!(error.contains(placeholder) && error.contains("reserved"), "{error}");
        }
    }

    /// A look that never comes back, as one on a hung mount, is given up on at its deadline. A
    /// second look at the same path waits for the first rather than starting a thread beside it,
    /// and gives up too; once the first returns, the path is looked at again.
    #[test]
    fn a_look_at_a_path_that_hangs_is_given_up_on_and_never_doubled() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let path = format!("/hung-{}/wake socket", std::process::id());
        let (release, held) = mpsc::channel::<()>();
        let asked = Instant::now();
        let first = looked_up(&path, Duration::from_millis(200), move || held.recv().is_ok());
        assert_eq!(first, Err(Stalled));
        assert!(asked.elapsed() < Duration::from_secs(2), "waited past its deadline");

        let ran = Arc::new(AtomicBool::new(false));
        let second_ran = Arc::clone(&ran);
        let second = looked_up(&path, Duration::from_millis(200), move || {
            second_ran.store(true, Ordering::SeqCst);
        });
        assert_eq!(second, Err(Stalled));
        assert!(!ran.load(Ordering::SeqCst), "a second look ran beside the hung one");

        release.send(()).unwrap();
        assert_eq!(looked_up(&path, Duration::from_secs(10), || 3), Ok(3));
    }

    /// A session that stops accepting, with its queue full, is not there - and asking says so
    /// at once rather than waiting until it accepts, which on Linux a plain connect does.
    #[test]
    fn a_session_whose_queue_is_full_is_answered_without_waiting() {
        let path = socket_path("full");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("binds");
        // SAFETY: listen on the listener's own descriptor, shrinking its queue to one.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
        let (done, finished) = mpsc::channel();
        let probing = path.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            let mut refused = false;
            for _ in 0..16 {
                if let Ok(connection) = connect_within(&probing, PATIENCE) {
                    held.push(connection);
                } else {
                    refused = true;
                    break;
                }
            }
            let _ = done.send(refused);
        });
        let refused = finished
            .recv_timeout(Duration::from_secs(10))
            .expect("a probe of a full queue waited instead of answering");
        assert!(refused, "sixteen connections queued on a queue of one and none was refused");
        drop(listener);
        let _ = std::fs::remove_file(&path);
    }
}
