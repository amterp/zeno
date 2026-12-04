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
            Some(Address::Socket(path))
                if Path::new(path).is_absolute()
                    && path.len() <= SOCKET_PATH_BYTES
                    && !path.contains(':')
                    && !path.chars().any(char::is_control) =>
            {
                Ok(Self::Unix(path.clone()))
            }
            Some(Address::Socket(_)) => Err(format!(
                "expected an absolute Unix socket path within {SOCKET_PATH_BYTES} bytes, without a colon or control character"
            )),
            None => Err("the forward needs both endpoints".into()),
        }
    }

    pub(super) fn wire(&self) -> ForwardEndpoint {
        let address = match self {
            Self::Tcp(port) => Address::Port(u32::from(*port)),
            Self::Unix(path) => Address::Socket(path.clone()),
        };
        ForwardEndpoint { address: Some(address) }
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(port) => write!(out, "127.0.0.1:{port}"),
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
        match self {
            Self::Tcp(listener) => listener.accept().map(|(stream, _)| Connection::Tcp(stream)),
            Self::Unix { listener, .. } => {
                listener.accept().map(|(stream, _)| Connection::Unix(stream))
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
    if metadata.is_dir() && metadata.mode() & 0o077 == 0 && metadata.uid() == uid {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} must be a directory owned by this user and accessible only to them",
            path.display()
        )))
    }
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
        Self::start(endpoint).map_err(|why| format!("could not listen on {endpoint}: {why}"))
    }

    fn start(endpoint: &Endpoint) -> io::Result<Self> {
        let listener = Listener::bind(endpoint)?;
        let bound = listener.endpoint()?;
        let (stop, wake) = UnixStream::pair()?;
        let state = Arc::new(Mutex::new(RelayState::default()));
        let running = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("forward-listener".into())
            .spawn(move || accept(&listener, &wake, &running))?;
        Ok(Self { bound, state, stop, worker: Some(worker) })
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

fn accept(listener: &Listener, stop: &UnixStream, state: &Arc<Mutex<RelayState>>) {
    let mut descriptors = [
        libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // SAFETY: both descriptors and the array are live for this call.
        let ready = unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) };
        if ready == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if ready <= 0 || descriptors[0].revents != 0 {
            return;
        }
        match listener.accept() {
            Ok(client) => start_client(client, state),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => return,
        }
    }
}

fn start_client(client: Connection, state: &Arc<Mutex<RelayState>>) {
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
                    if io::copy(&mut &self.server, &mut &self.client).is_ok() {
                        self.client.shutdown(Shutdown::Write);
                    } else {
                        self.close();
                    }
                });
            if return_path.is_ok() && io::copy(&mut &self.client, &mut &self.server).is_ok() {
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
