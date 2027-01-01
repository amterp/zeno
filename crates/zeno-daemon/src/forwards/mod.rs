use std::collections::BTreeMap;
use std::io::{self, Read};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use prost::Message;
use sha2::{Digest, Sha256};
use zeno_core::diagnostics::poison;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::{ConnectionKind, connection, version};
use zeno_ssh::{MasterIdentity, Remote};

use crate::session::Reply;

mod relay;

use relay::{Endpoint, Relay, Transport, random_id};

pub(crate) const MAX_FORWARDS: usize = 24;
const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);
const LEASE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub(crate) struct Link {
    pub(crate) remote: Remote,
    pub(crate) daemon_socket: PathBuf,
}

pub(crate) type CurrentLink = Arc<dyn Fn() -> Option<Link> + Send + Sync>;

#[derive(Debug, Default)]
pub(crate) struct Table {
    forwards: BTreeMap<String, Forward>,
}

#[derive(Debug)]
pub(crate) struct Forward {
    machine: proto::SshMachine,
    entry: Arc<Mutex<proto::ForwardEntry>>,
    running: Option<Running>,
}

impl Table {
    pub(crate) fn matching(&self, spec: &proto::ForwardSpec) -> Option<proto::ForwardEntry> {
        self.forwards.values().map(Forward::entry).find(|entry| entry.spec.as_ref() == Some(spec))
    }

    /// A live forward of a pane's port that an add for `spec` can be answered with: one to the
    /// same target, made for the same pane, since each is removed when its own pane closes.
    pub(crate) fn open_port(&self, spec: &proto::ForwardSpec) -> Option<proto::ForwardEntry> {
        self.forwards.values().map(Forward::entry).find(|entry| {
            entry.active
                && entry.spec.as_ref().is_some_and(|saved| {
                    !saved.reverse
                        && saved.machine == spec.machine
                        && saved.target == spec.target
                        && saved.opened_for_pane == spec.opened_for_pane
                })
                && matches!(
                    entry.bound.as_ref().and_then(|end| end.address.as_ref()),
                    Some(proto::forward_endpoint::Address::Port(_))
                )
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.forwards.len()
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.forwards.contains_key(id)
    }

    pub(crate) fn insert(&mut self, id: String, forward: Forward) {
        self.forwards.insert(id, forward);
    }

    pub(crate) fn remove(&mut self, id: &str) -> Option<Forward> {
        self.forwards.remove(id)
    }

    pub(crate) fn list(&self, machine: Option<&str>) -> Vec<proto::ForwardEntry> {
        self.forwards
            .values()
            .filter(|forward| machine.is_none_or(|name| name == forward.machine.name))
            .map(Forward::entry)
            .collect()
    }

    pub(crate) fn reconcile(
        &mut self,
        machines: &[proto::SshMachine],
        replaces_worker: impl Fn(&str) -> bool,
    ) -> Vec<Running> {
        let mut retired = Vec::new();
        self.forwards.retain(|_, forward| {
            let keep = machines.contains(&forward.machine);
            if !keep || replaces_worker(&forward.machine.name) {
                retired.extend(forward.stop());
            }
            keep
        });
        retired
    }

    pub(crate) fn pause(&mut self) -> Vec<Running> {
        self.forwards.values_mut().filter_map(Forward::stop).collect()
    }

    pub(crate) fn carried(&self) -> proto::handoff::ForwardTable {
        let entries = self
            .forwards
            .values()
            .map(|forward| proto::handoff::KeptForward {
                entry: Some(forward.entry()),
                machine_sha256: fingerprint(&forward.machine).to_vec(),
            })
            .collect();
        proto::handoff::ForwardTable { entries }
    }

    pub(crate) fn from_handoff(
        table: proto::handoff::ForwardTable,
        machines: &[proto::SshMachine],
    ) -> Result<Self, String> {
        if table.entries.len() > MAX_FORWARDS {
            return Err("handoff has too many SSH forwards".into());
        }
        let mut forwards = BTreeMap::new();
        for row in table.entries {
            let mut entry = row.entry.ok_or("handoff did not name an SSH forward")?;
            let spec = entry.spec.as_ref().ok_or("handed-over SSH forward has no endpoints")?;
            let machine = machines
                .iter()
                .find(|machine| {
                    machine.name == spec.machine
                        && fingerprint(machine).as_slice() == row.machine_sha256
                })
                .ok_or_else(|| {
                    format!("the SSH identity for {} changed during handoff", spec.machine)
                })?;
            if entry.id.len() != 16 || !entry.id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("handoff has an invalid SSH forward ID".into());
            }
            Endpoint::parse(spec.listen.as_ref(), true)?;
            Endpoint::parse(spec.target.as_ref(), false)?;
            Endpoint::parse(entry.bound.as_ref(), false)?;
            entry.active = false;
            entry.detail = "reconnecting after daemon handoff".into();
            let forward = Forward {
                machine: machine.clone(),
                entry: Arc::new(Mutex::new(entry.clone())),
                running: None,
            };
            if forwards.insert(entry.id, forward).is_some() {
                return Err("handoff has duplicate SSH forward IDs".into());
            }
        }
        Ok(Self { forwards })
    }

    pub(crate) fn resume(&mut self, current: impl Fn(&proto::SshMachine) -> Option<CurrentLink>) {
        for forward in self.forwards.values_mut().filter(|forward| forward.running.is_none()) {
            let entry = forward.entry();
            let Some(spec) = entry.spec else { continue };
            let Some(link) = current(&forward.machine) else { continue };
            let live = Endpoint::parse(entry.bound.as_ref().or(spec.listen.as_ref()), true)
                .and_then(|listen| {
                    let target = Endpoint::parse(spec.target.as_ref(), false)?;
                    Ok(Live::waiting(spec.reverse, listen, target))
                });
            match live.and_then(|live| Running::start(live, Arc::clone(&forward.entry), link)) {
                Ok(running) => forward.running = Some(running),
                Err(why) => {
                    let mut entry = poison::lock(&forward.entry, "forward status");
                    entry.active = false;
                    entry.detail = why;
                }
            }
        }
    }
}

fn fingerprint(machine: &proto::SshMachine) -> [u8; 32] {
    Sha256::digest(machine.encode_to_vec()).into()
}

impl Forward {
    pub(crate) fn prepare(
        machine: proto::SshMachine,
        spec: proto::ForwardSpec,
        current: CurrentLink,
    ) -> Result<Self, String> {
        let listened = Endpoint::parse(spec.listen.as_ref(), true)?;
        let target = Endpoint::parse(spec.target.as_ref(), false)?;
        let id = random_id().map_err(|error| error.to_string())?;
        let mut live = Live::new(spec.reverse, listened, target)?;
        live.reconnect(&current)?;
        let entry = Arc::new(Mutex::new(proto::ForwardEntry {
            id,
            bound: live.bound().map(Endpoint::wire),
            spec: Some(spec),
            active: true,
            detail: String::new(),
        }));
        let running = Running::start(live, Arc::clone(&entry), current)?;
        Ok(Self { machine, entry, running: Some(running) })
    }

    pub(crate) fn entry(&self) -> proto::ForwardEntry {
        poison::lock(&self.entry, "forward status").clone()
    }

    fn stop(&mut self) -> Option<Running> {
        let running = self.running.take()?;
        running.stop();
        let mut entry = poison::lock(&self.entry, "forward status");
        entry.active = false;
        entry.detail = "waiting for the SSH link".into();
        Some(running)
    }
}

pub(crate) fn listed(entries: Vec<proto::ForwardEntry>) -> Reply {
    Reply {
        detail: Some(Box::new(proto::answer::Detail::Forwards(proto::Forwards { entries }))),
        ..Reply::done()
    }
}

/// The answer to an add that another add's forward already serves: `AlreadySo`, so the caller
/// can tell a forward it made, and may remove again, from one it shares.
pub(crate) fn reused(entry: proto::ForwardEntry) -> Reply {
    Reply { outcome: proto::Outcome::AlreadySo, ..listed(vec![entry]) }
}

#[derive(Debug)]
pub(crate) struct Running {
    stopping: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Running {
    fn start(
        mut live: Live,
        entry: Arc<Mutex<proto::ForwardEntry>>,
        current: CurrentLink,
    ) -> Result<Self, String> {
        let stopping = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::clone(&stopping);
        let thread = thread::Builder::new()
            .name("ssh-forward".into())
            .spawn(move || {
                let (stopped, changed) = &*stop;
                loop {
                    let stopped = poison::lock(stopped, "forward stop");
                    let (stopped, _) = changed
                        .wait_timeout_while(stopped, RECONNECT_INTERVAL, |stopped| !*stopped)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *stopped {
                        break;
                    }
                    drop(stopped);
                    let result = live.reconnect(&current);
                    let mut status = poison::lock(&entry, "forward status");
                    status.active = result.is_ok();
                    status.detail = result.err().unwrap_or_default();
                    if let Some(bound) = live.bound() {
                        status.bound = Some(bound.wire());
                    }
                }
            })
            .map_err(|error| format!("could not start the forward: {error}"))?;
        Ok(Self { stopping, thread: Some(thread) })
    }

    fn stop(&self) {
        let (stopped, changed) = &*self.stopping;
        *poison::lock(stopped, "forward stop") = true;
        changed.notify_one();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

struct Live {
    reverse: bool,
    listen: Endpoint,
    target: Endpoint,
    relay: Option<Relay>,
    channel: Option<Channel>,
}

impl Live {
    fn waiting(reverse: bool, listen: Endpoint, target: Endpoint) -> Self {
        Self { reverse, listen, target, relay: None, channel: None }
    }

    fn new(reverse: bool, listen: Endpoint, target: Endpoint) -> Result<Self, String> {
        let mut live = Self::waiting(reverse, listen, target);
        live.bind_local()?;
        Ok(live)
    }

    fn bind_local(&mut self) -> Result<(), String> {
        if self.relay.as_ref().is_some_and(|relay| !relay.running()) {
            self.relay.take();
            self.channel.take();
        }
        if !self.reverse && self.relay.is_none() {
            let relay = Relay::bind(&self.listen)?;
            self.listen = relay.bound.clone();
            self.relay = Some(relay);
        }
        Ok(())
    }

    fn bound(&self) -> Option<&Endpoint> {
        if matches!(self.listen, Endpoint::Tcp(0)) { None } else { Some(&self.listen) }
    }

    fn reconnect(&mut self, current: &CurrentLink) -> Result<(), String> {
        self.bind_local()?;
        let connected = current().and_then(|link| {
            let master = link.remote.master_identity()?;
            Some((link, master))
        });
        if let Some((_, master)) = &connected
            && self.channel.as_ref().is_some_and(|channel| channel.works(*master))
        {
            return Ok(());
        }
        if let Some(relay) = &self.relay {
            relay.point_to(None);
        }
        self.channel.take();
        let (link, identity) = connected.ok_or("the machine's SSH master is unavailable")?;
        let channel = Channel::open(link, identity, self.reverse, &self.listen, &self.target)?;
        if let (Some(relay), Some(transport)) = (&self.relay, &channel.local) {
            relay.point_to(Some(transport.path.clone()));
        }
        if let Some(lease) = &channel.lease {
            self.listen = lease.bound.clone();
        }
        self.channel = Some(channel);
        Ok(())
    }
}

/// A private socket on this machine that leads to one on the far machine. Dropping it closes the
/// socket, and a connection already made through it goes on.
pub(crate) struct Passage(Channel);

impl Passage {
    pub(crate) fn to(remote: Remote, far_socket: &str) -> Result<Passage, String> {
        let identity = remote.master_identity().ok_or("the machine's SSH master is unavailable")?;
        let link = Link { remote, daemon_socket: PathBuf::new() };
        let target = Endpoint::Unix(far_socket.to_string());
        Channel::open(link, identity, false, &target, &target).map(Passage)
    }

    pub(crate) fn socket(&self) -> Option<&Path> {
        self.0.local.as_ref().map(|transport| Path::new(&transport.path))
    }
}

struct Channel {
    remote: Remote,
    identity: MasterIdentity,
    reverse: bool,
    endpoints: String,
    local: Option<Transport>,
    lease: Option<Lease>,
}

impl Channel {
    fn open(
        link: Link,
        identity: MasterIdentity,
        reverse: bool,
        listen: &Endpoint,
        target: &Endpoint,
    ) -> Result<Self, String> {
        let (local, lease) = if reverse {
            (None, Some(Lease::request(&link.daemon_socket, listen)?))
        } else {
            (Some(Transport::new().map_err(|error| error.to_string())?), None)
        };
        let transport = local
            .as_ref()
            .map(|local| local.path.as_str())
            .or_else(|| lease.as_ref().map(|lease| lease.transport.as_str()))
            .ok_or("could not allocate a transport socket")?;
        let endpoints = format!("{transport}:{target}");
        let channel = Self { remote: link.remote, identity, reverse, endpoints, local, lease };
        if channel.remote.master_identity() != Some(identity) {
            return Err("the SSH master changed while the forward was starting".into());
        }
        channel.remote.change_forward(reverse, true, &channel.endpoints)?;
        if channel.remote.master_identity() != Some(identity) {
            return Err("the SSH master changed while the forward was starting".into());
        }
        Ok(channel)
    }

    fn works(&self, master: MasterIdentity) -> bool {
        self.identity == master && self.lease.as_ref().is_none_or(Lease::open)
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        if self.remote.master_identity() == Some(self.identity) {
            let _ = self.remote.change_forward(self.reverse, false, &self.endpoints);
        }
    }
}

struct Lease {
    stream: UnixStream,
    bound: Endpoint,
    transport: String,
}

impl Lease {
    fn request(daemon: &Path, listen: &Endpoint) -> Result<Self, String> {
        let mut stream = zeno_ssh::connect_streamlocal(
            daemon.to_str().ok_or("the linked daemon's socket path is not UTF-8")?,
        )
        .map_err(|error| format!("could not reach the linked daemon: {error}"))?;
        stream.set_read_timeout(Some(LEASE_TIMEOUT)).map_err(|error| error.to_string())?;
        stream.set_write_timeout(Some(LEASE_TIMEOUT)).map_err(|error| error.to_string())?;
        let welcome = connection::open(&mut stream, ConnectionKind::Control, "SSH forward")
            .map_err(|error| error.to_string())?;
        if let Some(problem) = version::too_old(
            "the linked daemon",
            welcome.protocol.as_ref(),
            version::SSH_FORWARDS,
            "hold a reverse listener",
            "forwarded",
        ) {
            return Err(problem);
        }
        let request = proto::Request {
            id: 1,
            service: Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(proto::session_request::Request::ForwardLease(
                    proto::ForwardLeaseRequest { listen: Some(listen.wire()) },
                )),
            })),
        };
        connection::send(&mut stream, &request).map_err(|error| error.to_string())?;
        let answer = connection::receive::<proto::ControlMessage>(&mut stream)?
            .and_then(|message| match message.message {
                Some(proto::control_message::Message::Answer(answer)) if answer.id == 1 => {
                    Some(answer)
                }
                _ => None,
            })
            .ok_or("the linked daemon did not answer the reverse listener request")?;
        let Some(proto::answer::Detail::ForwardLease(lease)) = answer.detail else {
            return Err(format!(
                "the linked daemon could not hold the reverse listener: {}",
                answer.reason
            ));
        };
        let transport = Endpoint::parse(
            Some(&proto::ForwardEndpoint {
                address: Some(proto::forward_endpoint::Address::Socket(lease.transport_socket)),
            }),
            false,
        )?;
        stream.set_nonblocking(true).map_err(|error| error.to_string())?;
        Ok(Self {
            stream,
            bound: Endpoint::parse(lease.bound.as_ref(), false)?,
            transport: transport.to_string(),
        })
    }

    fn open(&self) -> bool {
        matches!(
            (&self.stream).read(&mut [0]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        )
    }
}

#[derive(Debug)]
pub(crate) struct ServingLease {
    connection: UnixStream,
    address: proto::ForwardLease,
    resources: Mutex<Option<(Relay, Transport)>>,
}

impl ServingLease {
    pub(crate) fn bind(
        request: &proto::ForwardLeaseRequest,
        connection: UnixStream,
    ) -> Result<Self, String> {
        let endpoint = Endpoint::parse(request.listen.as_ref(), true)?;
        let ended = connection.try_clone().map_err(|error| error.to_string())?;
        let relay = Relay::bind_for_lease(&endpoint, ended)?;
        let transport = Transport::new().map_err(|error| error.to_string())?;
        relay.point_to(Some(transport.path.clone()));
        let address = proto::ForwardLease {
            bound: Some(relay.bound.wire()),
            transport_socket: transport.path.clone(),
        };
        Ok(Self { connection, address, resources: Mutex::new(Some((relay, transport))) })
    }

    pub(crate) fn answer(&self) -> Reply {
        Reply {
            detail: Some(Box::new(proto::answer::Detail::ForwardLease(self.address.clone()))),
            ..Reply::done()
        }
    }

    pub(crate) fn close(&self) {
        drop(poison::lock(&self.resources, "reverse listener").take());
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}
