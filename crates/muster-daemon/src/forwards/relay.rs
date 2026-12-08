use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use muster_core::diagnostics::poison;
use muster_daemon_proto::{ForwardEndpoint, forward_endpoint::Address};

const CONNECTIONS_PER_FORWARD: usize = 16;
const SOCKET_PATH_BYTES: usize = 100;

#[derive(Clone, Debug)]
pub(super) enum Endpoint {
    Tcp(u16),
    Tcp6(u16),
    Unix(String),
}

impl Endpoint {
    pub(super) fn parse(endpoint: Option<&ForwardEndpoint>, listen: bool) -> Result<Self, String> {
        match endpoint.and_then(|endpoint| endpoint.address.as_ref()) {
            Some(Address::Port(port)) => u16::try_from(*port)
                .ok()
                .filter(|port| listen || *port != 0)
                .map(Self::Tcp)
                .ok_or_else(|| {
                    "expected a TCP port between 1 and 65535, or 0 for a listener".into()
                }),
            Some(Address::Ipv6Port(port)) if !listen => u16::try_from(*port)
                .ok()
                .filter(|port| *port != 0)
                .map(Self::Tcp6)
                .ok_or_else(|| "expected a TCP port between 1 and 65535".into()),
            Some(Address::Ipv6Port(_)) => Err("a forward listens on IPv4 loopback".into()),
            Some(Address::Socket(path))
                if Path::new(path).is_absolute()
                    && path.len() <= SOCKET_PATH_BYTES
                    && (listen || (!path.contains([':', '\\', '%']) && !path.contains("${")))
                    && !path.chars().any(char::is_control) =>
            {
                Ok(Self::Unix(path.clone()))
            }
            Some(Address::Socket(_)) => Err(format!(
                "expected an absolute Unix socket path within {SOCKET_PATH_BYTES} bytes. \
                 SSH targets cannot contain a colon, backslash, percent, or environment expansion."
            )),
            None => Err("the forward needs both endpoints".into()),
        }
    }

    pub(super) fn wire(&self) -> ForwardEndpoint {
        let address = match self {
            Self::Tcp(port) => Address::Port(u32::from(*port)),
            Self::Tcp6(port) => Address::Ipv6Port(u32::from(*port)),
            Self::Unix(path) => Address::Socket(path.clone()),
        };
        ForwardEndpoint { address: Some(address) }
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(port) => write!(out, "127.0.0.1:{port}"),
            Self::Tcp6(port) => write!(out, "[::1]:{port}"),
            Self::Unix(path) => out.write_str(path),
        }
    }
}

#[derive(Debug)]
enum Listener {
    Tcp(TcpListener),
    Unix { listener: UnixListener, path: PathBuf, identity: (u64, u64) },
}

impl Listener {
    fn bind(endpoint: &Endpoint) -> io::Result<Self> {
        match endpoint {
            Endpoint::Tcp(port) => {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, *port))?;
                listener.set_nonblocking(true)?;
                Ok(Self::Tcp(listener))
            }
            Endpoint::Tcp6(_) => Err(io::Error::other("a forward listens on IPv4 loopback")),
            Endpoint::Unix(path) => {
                let path = PathBuf::from(path);
                let parent = path.parent().ok_or_else(|| io::Error::other("missing parent"))?;
                check_private_directory(parent)?;
                let listener = UnixListener::bind(&path)?;
                let socket = fs::symlink_metadata(&path)?;
                let bound = Self::Unix { listener, path, identity: (socket.dev(), socket.ino()) };
                if let Self::Unix { listener, .. } = &bound {
                    listener.set_nonblocking(true)?;
                }
                Ok(bound)
            }
        }
    }

    fn endpoint(&self) -> io::Result<Endpoint> {
        match self {
            Self::Tcp(listener) => Ok(Endpoint::Tcp(listener.local_addr()?.port())),
            Self::Unix { path, .. } => Ok(Endpoint::Unix(path.to_string_lossy().into_owned())),
        }
    }

    fn accept(&self) -> io::Result<Connection> {
        // macOS gives accepted sockets the listener's nonblocking flag.
        match self {
            Self::Tcp(listener) => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(false)?;
                Ok(Connection::Tcp(stream))
            }
            Self::Unix { listener, .. } => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(false)?;
                Ok(Connection::Unix(stream))
            }
        }
    }
}

impl AsRawFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Tcp(listener) => listener.as_raw_fd(),
            Self::Unix { listener, .. } => listener.as_raw_fd(),
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Self::Unix { path, identity, .. } = self
            && fs::symlink_metadata(&*path).is_ok_and(|found| {
                found.file_type().is_socket() && (found.dev(), found.ino()) == *identity
            })
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn check_private_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    let private =
        metadata.is_dir() && metadata.mode().trailing_zeros() >= 6 && metadata.uid() == uid;
    #[cfg(target_os = "macos")]
    let private = private && has_no_extended_acl(path)?;
    if private {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} must be a directory owned by this user and accessible only to them",
            path.display()
        )))
    }
}

#[cfg(target_os = "macos")]
fn has_no_extended_acl(path: &Path) -> io::Result<bool> {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;
    unsafe extern "C" {
        fn acl_get_link_np(path: *const c_char, kind: c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path is NUL-terminated. A non-null result is an owned ACL.
    let acl = unsafe { acl_get_link_np(path.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTSUP)) {
            return Ok(true);
        }
        return Err(error);
    }
    // SAFETY: acl is an owned result from acl_get_link_np.
    unsafe { acl_free(acl) };
    Ok(false)
}

#[derive(Debug)]
pub(super) struct Transport {
    pub(super) path: String,
    directory: PathBuf,
}

impl Transport {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        let base = PathBuf::from(format!("/tmp/muster-forwards-{uid}"));
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        if let Err(error) = builder.create(&base)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        check_private_directory(&base)?;
        let directory = base.join(random_id()?);
        builder.create(&directory)?;
        if let Err(error) = check_private_directory(&directory) {
            let _ = fs::remove_dir(&directory);
            return Err(error);
        }
        let path = directory.join("ssh.sock").to_string_lossy().into_owned();
        Ok(Self { path, directory })
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|file| file.file_type().is_socket()) {
            let _ = fs::remove_file(&self.path);
        }
        let _ = fs::remove_dir(&self.directory);
    }
}

pub(super) fn random_id() -> io::Result<String> {
    let mut bytes = [0; 8];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(format!("{:016x}", u64::from_ne_bytes(bytes)))
}

#[derive(Debug)]
pub(super) struct Relay {
    pub(super) bound: Endpoint,
    state: Arc<Mutex<RelayState>>,
    stop: UnixStream,
    worker: Option<JoinHandle<()>>,
}

#[derive(Debug, Default)]
struct RelayState {
    target: Option<String>,
    clients: BTreeMap<u64, Arc<Clients>>,
    next: u64,
}

impl Relay {
    pub(super) fn bind(endpoint: &Endpoint) -> Result<Self, String> {
        Self::start(endpoint, None).map_err(|why| format!("could not listen on {endpoint}: {why}"))
    }

    pub(super) fn bind_for_lease(
        endpoint: &Endpoint,
        connection: UnixStream,
    ) -> Result<Self, String> {
        Self::start(endpoint, Some(connection))
            .map_err(|why| format!("could not listen on {endpoint}: {why}"))
    }

    fn start(endpoint: &Endpoint, connection: Option<UnixStream>) -> io::Result<Self> {
        let listener = Listener::bind(endpoint)?;
        let bound = listener.endpoint()?;
        let (stop, wake) = UnixStream::pair()?;
        let state = Arc::new(Mutex::new(RelayState::default()));
        let running = Arc::clone(&state);
        let worker = thread::Builder::new().name("forward-listener".into()).spawn(move || {
            let ended = accept(&listener, &wake, &running);
            drop(listener);
            if ended.is_err()
                && let Some(connection) = connection
            {
                let _ = connection.shutdown(Shutdown::Both);
            }
        })?;
        Ok(Self { bound, state, stop, worker: Some(worker) })
    }

    pub(super) fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| !worker.is_finished())
    }

    pub(super) fn point_to(&self, target: Option<String>) {
        let mut state = poison::lock(&self.state, "forward relay");
        state.target = target;
        for clients in state.clients.values() {
            clients.close();
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.point_to(None);
        let _ = self.stop.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn accept(
    listener: &Listener,
    stop: &UnixStream,
    state: &Arc<Mutex<RelayState>>,
) -> io::Result<()> {
    let mut descriptors = [
        libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // SAFETY: both descriptors and the array are live for this call.
        let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) };
        if ready == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if descriptors[0].revents != 0 {
            return Ok(());
        }
        match listener.accept() {
            Ok(client) => start_client(client, state),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(
                        libc::EMFILE
                            | libc::ENFILE
                            | libc::ENOBUFS
                            | libc::ENOMEM
                            | libc::ECONNABORTED
                    )
                ) =>
            {
                thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
}

fn start_client(client: Connection, state: &Arc<Mutex<RelayState>>) {
    if let Connection::Unix(stream) = &client
        && !same_user(stream)
    {
        return;
    }
    let mut relay = poison::lock(state, "forward relay");
    let Some(target) = relay.target.as_deref() else { return };
    if relay.clients.len() >= CONNECTIONS_PER_FORWARD {
        return;
    }
    let Ok(server) = muster_ssh::connect_streamlocal(target) else { return };
    let clients = Arc::new(Clients { client, server });
    let id = relay.next;
    relay.next = relay.next.wrapping_add(1);
    relay.clients.insert(id, Arc::clone(&clients));
    let running = Arc::clone(state);
    if thread::Builder::new()
        .name("forward-stream".into())
        .spawn(move || {
            clients.copy();
            poison::lock(&running, "forward relay").clients.remove(&id);
        })
        .is_err()
    {
        relay.clients.remove(&id);
    }
}

fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: geteuid has no arguments.
    let uid = unsafe { libc::geteuid() };
    crate::attribution::peer_uid(stream) == Some(uid)
}

#[derive(Debug)]
enum Connection {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Connection {
    fn shutdown(&self, how: Shutdown) {
        let _ = match self {
            Self::Tcp(stream) => stream.shutdown(how),
            Self::Unix(stream) => stream.shutdown(how),
        };
    }
}

impl AsRawFd for Connection {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Tcp(stream) => stream.as_raw_fd(),
            Self::Unix(stream) => stream.as_raw_fd(),
        }
    }
}

impl Read for &Connection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Connection::Tcp(stream) => (&*stream).read(buf),
            Connection::Unix(stream) => (&*stream).read(buf),
        }
    }
}

impl Write for &Connection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Connection::Tcp(stream) => (&*stream).write(buf),
            Connection::Unix(stream) => (&*stream).write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads a socket, waiting with `poll` until there is something to read. On macOS, a read that is
/// blocked on a Unix socket when the other end shuts down its writes can stay blocked for good.
struct Polled<'a, T>(&'a T);

impl<T: AsRawFd> Read for Polled<'_, T>
where
    for<'a> &'a T: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut watched = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: the descriptor and the struct are live for this call.
        if unsafe { libc::poll(&raw mut watched, 1, -1) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let mut socket = self.0;
        socket.read(buf)
    }
}

#[derive(Debug)]
struct Clients {
    client: Connection,
    server: UnixStream,
}

impl Clients {
    fn copy(&self) {
        thread::scope(|scope| {
            let return_path =
                thread::Builder::new().name("forward-reply".into()).spawn_scoped(scope, || {
                    if io::copy(&mut Polled(&self.server), &mut &self.client).is_ok() {
                        self.client.shutdown(Shutdown::Write);
                    } else {
                        self.close();
                    }
                });
            if return_path.is_ok() && io::copy(&mut Polled(&self.client), &mut &self.server).is_ok()
            {
                let _ = self.server.shutdown(Shutdown::Write);
            } else {
                self.close();
            }
        });
    }

    fn close(&self) {
        self.client.shutdown(Shutdown::Both);
        let _ = self.server.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More than a copy's buffer holds, and than a socket's.
    const LARGE_BYTES: usize = 1 << 20;

    /// A relay to a socket that this test listens on, with a connection through it.
    struct Forwarded {
        relay: Relay,
        client: Connection,
        server: Connection,
        _directories: [Transport; 2],
    }

    fn forwarded(listen: impl FnOnce(&str) -> Endpoint) -> Forwarded {
        let (near, far) = (Transport::new().unwrap(), Transport::new().unwrap());
        let target = UnixListener::bind(&far.path).unwrap();
        let relay = Relay::bind(&listen(&near.path)).unwrap();
        relay.point_to(Some(far.path.clone()));
        let client = match &relay.bound {
            Endpoint::Tcp(port) => {
                Connection::Tcp(TcpStream::connect((Ipv4Addr::LOCALHOST, *port)).unwrap())
            }
            Endpoint::Unix(path) => Connection::Unix(UnixStream::connect(path).unwrap()),
            Endpoint::Tcp6(_) => unreachable!("a forward listens on IPv4 loopback"),
        };
        let server = Connection::Unix(target.accept().unwrap().0);
        Forwarded { relay, client, server, _directories: [near, far] }
    }

    fn over_each_kind_of_listener(check: impl Fn(&Forwarded)) {
        check(&forwarded(|_| Endpoint::Tcp(0)));
        check(&forwarded(|path| Endpoint::Unix(path.to_string())));
    }

    /// Sends `byte` over and over and finishes, and checks that all of it and its end arrive.
    fn sends(from: &Connection, to: &Connection, byte: u8) {
        let mut received = Vec::new();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut from = from;
                from.write_all(&vec![byte; LARGE_BYTES]).unwrap();
                from.shutdown(Shutdown::Write);
            });
            Polled(to).read_to_end(&mut received).unwrap();
        });
        assert!(received == vec![byte; LARGE_BYTES], "{} bytes of {byte}", received.len());
    }

    #[test]
    fn an_end_that_has_finished_sending_still_receives() {
        over_each_kind_of_listener(|Forwarded { client, server, .. }| {
            sends(client, server, 1);
            sends(server, client, 2);
        });
        over_each_kind_of_listener(|Forwarded { client, server, .. }| {
            sends(server, client, 2);
            sends(client, server, 1);
        });
    }

    #[test]
    fn pointing_a_relay_elsewhere_ends_a_connection_with_nothing_to_read() {
        over_each_kind_of_listener(|Forwarded { relay, client, server, .. }| {
            relay.point_to(None);
            for end in [client, server] {
                assert_eq!(Polled(end).read_to_end(&mut Vec::new()).unwrap(), 0);
            }
        });
    }
}
