//! Which interface a master's connection is on, and which one this machine would use now.
//!
//! An operating system keeps a connection on the interface it was opened on, so a master opened
//! on wifi stays there after a cable is plugged in, for as long as wifi stays up.

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// The connection an ssh master holds to its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// The interface it leaves this machine by, such as `en0`.
    pub interface: String,
    pub remote: SocketAddr,
}

/// The interface a master is on, and the one a new connection to its host would leave by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interfaces {
    pub held: String,
    pub preferred: String,
}

/// What this machine says about its routes. A trait, so a test can plug in a cable.
pub trait Routes: Send + Sync {
    /// The connection the ssh process `master` holds to its host, or None when it cannot be told.
    /// A master that goes through a `ProxyJump` or `ProxyCommand` holds none, and one it forwards
    /// is then taken for it.
    fn held_by(&self, master: u32) -> Option<Connection>;

    /// The interface a new connection to `remote` would leave by.
    fn preferred(&self, remote: SocketAddr) -> Option<String>;
}

/// The routes of the machine this runs on.
#[derive(Debug, Clone, Copy)]
pub struct SystemRoutes;

impl Routes for SystemRoutes {
    fn held_by(&self, master: u32) -> Option<Connection> {
        let (local, remote) = socket::first_connection(master)?;
        Some(Connection { interface: interface_of(local.ip())?, remote })
    }

    /// Connecting a UDP socket picks the route and sends nothing.
    fn preferred(&self, remote: SocketAddr) -> Option<String> {
        let any = match remote {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let asking = UdpSocket::bind((any, 0)).ok()?;
        asking.connect(remote).ok()?;
        interface_of(asking.local_addr().ok()?.ip())
    }
}

/// When a master should be replaced by one on the interface its host is now reached by.
#[derive(Debug, Default)]
pub(crate) struct Rerouting {
    differing: Option<(Interfaces, u32)>,
    tried_at: Option<Instant>,
    /// Tries in a row that did not end in a move, for the interfaces as they are.
    failed: u32,
    /// Moved for already. A master still on the old interface was pinned there, as by a
    /// `BindAddress`, so it is left alone until the interfaces change.
    moved_for: Option<Interfaces>,
}

impl Rerouting {
    /// Polls in a row that must find the same other interface preferred. A cable being plugged
    /// in can come and go for a second or two.
    const SETTLED_POLLS: u32 = 5;

    /// A move blanks every pane on the machine for a moment, so a link that flaps is not followed.
    const APART: Duration = Duration::from_mins(1);

    /// A try that fails can be a refused login, and a far machine may ban an address for a few of
    /// those, so each wait is twice the last, up to this many doublings: about an hour.
    const DOUBLINGS: u32 = 6;

    /// Takes one poll's interfaces, and says whether to try moving the master now.
    pub(crate) fn due(&mut self, interfaces: &Interfaces, now: Instant) -> bool {
        if interfaces.held == interfaces.preferred {
            self.differing = None;
            self.moved_for = None;
            self.failed = 0;
            return false;
        }
        if self.moved_for.as_ref() == Some(interfaces) {
            return false;
        }
        let polls = match self.differing.take() {
            Some((before, polls)) if before == *interfaces => polls.saturating_add(1),
            _ => {
                self.failed = 0;
                1
            }
        };
        self.differing = Some((interfaces.clone(), polls));
        let wait = Self::APART * 2_u32.pow(self.failed.saturating_sub(1).min(Self::DOUBLINGS));
        let apart = self.tried_at.is_none_or(|tried| now.duration_since(tried) >= wait);
        let due = polls >= Self::SETTLED_POLLS && apart;
        if due {
            self.tried_at = Some(now);
            self.failed += 1;
        }
        due
    }

    /// The interfaces could not be told on this poll.
    pub(crate) fn unknown(&mut self) {
        if let Some((_, polls)) = &mut self.differing {
            *polls = 0;
        }
    }

    /// The master is being replaced for the interfaces last found due.
    pub(crate) fn moving(&mut self) {
        self.moved_for = self.differing.take().map(|(interfaces, _)| interfaces);
        self.failed = 0;
    }
}

/// The interface holding `address`. Interfaces are compared rather than addresses, since one
/// interface can hold several IPv6 addresses and take a new one every day.
fn interface_of(address: IpAddr) -> Option<String> {
    let mut first = std::ptr::null_mut();
    // SAFETY: getifaddrs writes one pointer, to a list freed below.
    if unsafe { libc::getifaddrs(&raw mut first) } != 0 {
        return None;
    }
    let mut found = None;
    let mut next = first;
    while !next.is_null() {
        // SAFETY: `next` is an entry of the list, which is alive until freeifaddrs.
        let entry = unsafe { &*next };
        // SAFETY: an entry's address is null or a socket address as long as its family says.
        if unsafe { address_at(entry.ifa_addr) } == Some(address) {
            // SAFETY: an entry's name is a C string that lives as long as the list.
            let name = unsafe { CStr::from_ptr(entry.ifa_name) };
            found = Some(name.to_string_lossy().into_owned());
            break;
        }
        next = entry.ifa_next;
    }
    // SAFETY: `first` came from getifaddrs and is freed once; nothing borrowed from it is left.
    unsafe { libc::freeifaddrs(first) };
    found
}

/// # Safety
///
/// `address` is null, or points at a socket address of the family it names.
unsafe fn address_at(address: *const libc::sockaddr) -> Option<IpAddr> {
    if address.is_null() {
        return None;
    }
    // SAFETY: not null, so by the contract above a socket address.
    match i32::from(unsafe { (*address).sa_family }) {
        libc::AF_INET => {
            // SAFETY: the family says which struct is there; read_unaligned asks no alignment.
            let held = unsafe { address.cast::<libc::sockaddr_in>().read_unaligned() };
            Some(IpAddr::V4(Ipv4Addr::from(held.sin_addr.s_addr.to_ne_bytes())))
        }
        libc::AF_INET6 => {
            // SAFETY: as above.
            let held = unsafe { address.cast::<libc::sockaddr_in6>().read_unaligned() };
            Some(IpAddr::V6(Ipv6Addr::from(held.sin6_addr.s6_addr)))
        }
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod socket {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    /// `PROC_PIDFDSOCKETINFO` and the layout of the `struct socket_fdinfo` it fills, from
    /// `sys/proc_info.h`, neither of which libc has.
    const SOCKET_INFO: libc::c_int = 3;
    const SIZE: usize = 792;
    const KIND: usize = 256;
    const REMOTE_PORT: usize = 264;
    const LOCAL_PORT: usize = 268;
    const VERSION: usize = 288;
    const REMOTE_ADDRESS: usize = 296;
    const LOCAL_ADDRESS: usize = 312;
    const TCP_STATE: usize = 344;

    const KIND_TCP: i32 = 2;
    const VERSION_4: u8 = 1;
    const VERSION_6: u8 = 2;
    const ESTABLISHED: i32 = 4;

    /// The local and remote ends of the established TCP connection on `process`'s lowest
    /// descriptor. ssh connects to its host before it opens any forward, so its own connection is
    /// below one that a `LocalForward` or `RemoteForward` in the person's config carries.
    pub(super) fn first_connection(process: u32) -> Option<(SocketAddr, SocketAddr)> {
        let process = libc::pid_t::try_from(process).ok()?;
        let mut sockets: Vec<i32> = descriptors(process)
            .into_iter()
            .filter(|held| held.proc_fdtype.cast_signed() == libc::PROX_FDTYPE_SOCKET)
            .map(|held| held.proc_fd)
            .collect();
        sockets.sort_unstable();
        sockets.into_iter().find_map(|descriptor| connection(process, descriptor))
    }

    fn descriptors(process: libc::pid_t) -> Vec<libc::proc_fdinfo> {
        const EACH: usize = size_of::<libc::proc_fdinfo>();
        let list = |into: *mut libc::c_void, bytes: libc::c_int| {
            // SAFETY: `into` is null, which asks for a size, or valid for `bytes` of writes.
            let wrote =
                unsafe { libc::proc_pidinfo(process, libc::PROC_PIDLISTFDS, 0, into, bytes) };
            usize::try_from(wrote).unwrap_or(0)
        };
        let room = list(std::ptr::null_mut(), 0) / EACH;
        let mut held: Vec<libc::proc_fdinfo> = Vec::with_capacity(room);
        let Ok(bytes) = libc::c_int::try_from(room * EACH) else { return Vec::new() };
        let wrote = list(held.as_mut_ptr().cast(), bytes) / EACH;
        // SAFETY: the kernel filled this many entries, and never more than it was given room for.
        unsafe { held.set_len(wrote.min(room)) };
        held
    }

    fn connection(process: libc::pid_t, descriptor: i32) -> Option<(SocketAddr, SocketAddr)> {
        let mut info = [0_u8; SIZE];
        let size = libc::c_int::try_from(SIZE).ok()?;
        // SAFETY: `info` is valid for `size` bytes of writes, which is all this call may write.
        let wrote = unsafe {
            libc::proc_pidfdinfo(process, descriptor, SOCKET_INFO, info.as_mut_ptr().cast(), size)
        };
        if wrote != size || int(&info, KIND) != KIND_TCP || int(&info, TCP_STATE) != ESTABLISHED {
            return None;
        }
        Some((end(&info, LOCAL_ADDRESS, LOCAL_PORT)?, end(&info, REMOTE_ADDRESS, REMOTE_PORT)?))
    }

    fn end(info: &[u8; SIZE], address: usize, port: usize) -> Option<SocketAddr> {
        let held: [u8; 16] = info[address..address + 16].try_into().ok()?;
        let address = match info[VERSION] {
            VERSION_4 => IpAddr::V4(Ipv4Addr::new(held[12], held[13], held[14], held[15])),
            VERSION_6 => IpAddr::V6(Ipv6Addr::from(held)),
            _ => return None,
        };
        Some(SocketAddr::new(address, u16::from_be_bytes([info[port], info[port + 1]])))
    }

    fn int(info: &[u8; SIZE], at: usize) -> i32 {
        i32::from_ne_bytes([info[at], info[at + 1], info[at + 2], info[at + 3]])
    }
}

#[cfg(any(target_os = "linux", test))]
mod proc_net {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    /// Parses the inode number from a `/proc/<pid>/fd/<n>` socket symlink target (`socket:[123]`).
    pub(super) fn socket_inode(target: &str) -> Option<u64> {
        let inode = target.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok()?;
        (inode != 0).then_some(inode)
    }

    /// Collects established (`01`) TCP sockets from `/proc/<pid>/net/tcp` or `tcp6`, keyed by
    /// socket inode.
    pub(super) fn parse_proc_tcp(
        text: &str,
        ipv6: bool,
        into: &mut HashMap<u64, (SocketAddr, SocketAddr)>,
    ) {
        for line in text.lines().skip(1) {
            let mut columns = line.split_whitespace();
            let Some(_slot) = columns.next() else { continue };
            let Some(local_raw) = columns.next() else { continue };
            let Some(remote_raw) = columns.next() else { continue };
            let Some(state) = columns.next() else { continue };
            if state != "01" {
                continue;
            }
            // Columns 4..=8 are tx/rx queue, timer, retransmits, uid, timeout; column 9 is inode.
            let Some(inode_raw) = columns.nth(5) else { continue };
            let Ok(inode) = inode_raw.parse::<u64>() else { continue };
            if inode == 0 {
                continue;
            }
            let Some(local) = parse_endpoint(local_raw, ipv6) else { continue };
            let Some(remote) = parse_endpoint(remote_raw, ipv6) else { continue };
            into.insert(inode, unmap_v4_pair(local, remote));
        }
    }

    /// Picks the established TCP connection on the lowest file descriptor.
    pub(super) fn first_by_fd(
        sockets: &mut [(u32, u64)],
        established: &HashMap<u64, (SocketAddr, SocketAddr)>,
    ) -> Option<(SocketAddr, SocketAddr)> {
        sockets.sort_unstable_by_key(|(fd, _)| *fd);
        sockets.iter().find_map(|(_, inode)| established.get(inode).copied())
    }

    fn parse_endpoint(raw: &str, ipv6: bool) -> Option<SocketAddr> {
        let (addr_hex, port_hex) = raw.split_once(':')?;
        if !addr_hex.is_ascii() {
            return None;
        }
        let port = u16::from_str_radix(port_hex, 16).ok()?;
        let ip = if ipv6 {
            if addr_hex.len() != 32 {
                return None;
            }
            let mut bytes = [0_u8; 16];
            for (index, chunk) in bytes.chunks_exact_mut(4).enumerate() {
                let word = u32::from_str_radix(&addr_hex[index * 8..(index + 1) * 8], 16).ok()?;
                chunk.copy_from_slice(&word.to_ne_bytes());
            }
            IpAddr::V6(Ipv6Addr::from(bytes))
        } else {
            if addr_hex.len() != 8 {
                return None;
            }
            let word = u32::from_str_radix(addr_hex, 16).ok()?;
            IpAddr::V4(Ipv4Addr::from(word.to_ne_bytes()))
        };
        Some(SocketAddr::new(ip, port))
    }

    fn unmap_v4_pair(local: SocketAddr, remote: SocketAddr) -> (SocketAddr, SocketAddr) {
        match (local, remote) {
            (SocketAddr::V6(local_v6), SocketAddr::V6(remote_v6)) => {
                match (local_v6.ip().to_ipv4_mapped(), remote_v6.ip().to_ipv4_mapped()) {
                    (Some(local_v4), Some(remote_v4)) => (
                        SocketAddr::new(IpAddr::V4(local_v4), local_v6.port()),
                        SocketAddr::new(IpAddr::V4(remote_v4), remote_v6.port()),
                    ),
                    _ => (local, remote),
                }
            }
            _ => (local, remote),
        }
    }
}

#[cfg(target_os = "linux")]
mod socket {
    use std::collections::HashMap;
    use std::net::SocketAddr;

    use super::proc_net;

    /// The local and remote ends of the established TCP connection on `process`'s lowest
    /// descriptor, read from `/proc/<pid>/fd` and `/proc/<pid>/net/tcp{,6}`.
    pub(super) fn first_connection(process: u32) -> Option<(SocketAddr, SocketAddr)> {
        let entries = std::fs::read_dir(format!("/proc/{process}/fd")).ok()?;
        let mut sockets: Vec<(u32, u64)> = Vec::new();
        for entry in entries.flatten() {
            let Ok(fd) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(target) = std::fs::read_link(entry.path()) else { continue };
            if let Some(inode) = proc_net::socket_inode(&target.to_string_lossy()) {
                sockets.push((fd, inode));
            }
        }
        if sockets.is_empty() {
            return None;
        }
        let mut established = HashMap::new();
        if let Ok(tcp) = std::fs::read_to_string(format!("/proc/{process}/net/tcp")) {
            proc_net::parse_proc_tcp(&tcp, false, &mut established);
        }
        if let Ok(tcp6) = std::fs::read_to_string(format!("/proc/{process}/net/tcp6")) {
            proc_net::parse_proc_tcp(&tcp6, true, &mut established);
        }
        proc_net::first_by_fd(&mut sockets, &established)
    }
}

/// Reading another process's sockets is written for macOS and Linux, so a master elsewhere is
/// never moved.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod socket {
    use std::net::SocketAddr;

    pub(super) fn first_connection(_process: u32) -> Option<(SocketAddr, SocketAddr)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::{Interfaces, Rerouting, Routes, SystemRoutes, proc_net};

    #[cfg(target_os = "macos")]
    const LOOPBACK: &str = "lo0";
    #[cfg(not(target_os = "macos"))]
    const LOOPBACK: &str = "lo";

    /// What each poll answers, a second apart, for the interfaces held and preferred.
    fn polled(
        rerouting: &mut Rerouting,
        from: u64,
        held: &str,
        preferred: &str,
        n: u64,
    ) -> Vec<u64> {
        let start = *START.get_or_init(Instant::now);
        let interfaces = Interfaces { held: held.into(), preferred: preferred.into() };
        (from..from + n)
            .filter(|at| rerouting.due(&interfaces, start + Duration::from_secs(*at)))
            .collect()
    }

    static START: OnceLock<Instant> = OnceLock::new();

    #[test]
    fn a_master_on_the_preferred_interface_is_left_there() {
        assert!(polled(&mut Rerouting::default(), 0, "en0", "en0", 200).is_empty());
    }

    #[test]
    fn a_new_interface_is_followed_once_it_has_held_for_five_polls() {
        let mut rerouting = Rerouting::default();
        assert!(polled(&mut rerouting, 0, "en0", "en8", 4).is_empty());
        assert!(polled(&mut rerouting, 4, "en0", "en0", 1).is_empty(), "it went away again");
        assert_eq!(polled(&mut rerouting, 5, "en0", "en8", 5), [9]);
    }

    #[test]
    fn polls_count_only_for_one_interface_and_only_in_a_row() {
        let mut rerouting = Rerouting::default();
        assert!(polled(&mut rerouting, 0, "en0", "en8", 4).is_empty());
        assert!(polled(&mut rerouting, 4, "en0", "en9", 4).is_empty());
        rerouting.unknown();
        assert_eq!(polled(&mut rerouting, 8, "en0", "en9", 5), [12]);
    }

    #[test]
    fn a_try_that_fails_is_made_again_at_doubling_waits_up_to_about_an_hour() {
        let tries = polled(&mut Rerouting::default(), 0, "en0", "en8", 12_000);
        let waits: Vec<u64> = tries.windows(2).map(|pair| (pair[1] - pair[0]) / 60).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 64]);
    }

    #[test]
    fn another_interface_does_not_wait_out_the_tries_the_last_one_failed() {
        let mut rerouting = Rerouting::default();
        assert_eq!(polled(&mut rerouting, 0, "en0", "en8", 500), [4, 64, 184, 424]);
        rerouting.unknown();
        assert!(polled(&mut rerouting, 500, "en0", "en8", 100).is_empty());
        assert_eq!(polled(&mut rerouting, 600, "en0", "en9", 10), [604]);
    }

    #[test]
    fn a_link_that_flaps_is_followed_at_most_once_a_minute() {
        let mut rerouting = Rerouting::default();
        assert_eq!(polled(&mut rerouting, 0, "en0", "en8", 5), [4]);
        rerouting.moving();
        assert!(polled(&mut rerouting, 5, "en8", "en8", 5).is_empty());
        assert_eq!(polled(&mut rerouting, 10, "en8", "en0", 60), [64]);
    }

    #[test]
    fn a_master_pinned_to_its_interface_is_replaced_once_until_the_interfaces_change() {
        let mut rerouting = Rerouting::default();
        assert_eq!(polled(&mut rerouting, 0, "en0", "en8", 5), [4]);
        rerouting.moving();
        assert!(polled(&mut rerouting, 5, "en0", "en8", 500).is_empty());
        rerouting.unknown();
        assert!(polled(&mut rerouting, 505, "en0", "en8", 500).is_empty());
        assert!(polled(&mut rerouting, 1005, "en0", "en0", 1).is_empty());
        assert_eq!(polled(&mut rerouting, 1006, "en0", "en8", 5), [1010]);
    }

    /// Another process holding a connection, since this one's own sockets are every test's.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_s_connection_is_read_with_its_interface_and_far_end() {
        let mut listeners = vec![TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()];
        match TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            Ok(v6) => listeners.push(v6),
            Err(error) if error.kind() == std::io::ErrorKind::AddrNotAvailable => {}
            Err(error) => panic!("IPv6 loopback bind failed unexpectedly: {error}"),
        }
        for listener in listeners {
            let remote = listener.local_addr().unwrap();
            let mut holding = std::process::Command::new("python3")
                .args([
                    "-c",
                    "import socket, sys; \
                     s = socket.create_connection((sys.argv[1], int(sys.argv[2]))); \
                     sys.stdin.read()",
                    &remote.ip().to_string(),
                    &remote.port().to_string(),
                ])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let (_accepted, _) = listener.accept().unwrap();
            let mut held = None;
            for _ in 0..500 {
                held = SystemRoutes.held_by(holding.id());
                if held.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            holding.kill().unwrap();
            holding.wait().unwrap();
            let held = held.expect("the connection is read");
            assert_eq!((held.interface.as_str(), held.remote), (LOOPBACK, remote));
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_process_with_no_connection_says_nothing() {
        let mut idle = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let held = SystemRoutes.held_by(idle.id());
        idle.kill().unwrap();
        idle.wait().unwrap();
        assert_eq!(held, None);
    }

    #[test]
    fn proc_net_parses_established_ipv4_and_ipv6_and_picks_lowest_fd() {
        fn v4_hex(ip: Ipv4Addr) -> String {
            format!("{:08X}", u32::from_ne_bytes(ip.octets()))
        }
        fn v6_hex(ip: Ipv6Addr) -> String {
            use std::fmt::Write as _;
            let octets = ip.octets();
            let mut out = String::with_capacity(32);
            for chunk in octets.chunks_exact(4) {
                let word = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let _ = write!(out, "{word:08X}");
            }
            out
        }

        assert_eq!(proc_net::socket_inode("socket:[98765]"), Some(98765));
        assert_eq!(proc_net::socket_inode("socket:[0]"), None);
        assert_eq!(proc_net::socket_inode("pipe:[98765]"), None);

        let tcp4 = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
               0: {l4}:C350 {r4}:0016 01 00000000:00000000 00:00000000 00000000  1000        0 1001 1 0\n\
               1: {l4}:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1002 1 0\n\
               2: {l4}:C351 {r4}:0016 01 00000000:00000000 00:00000000 00000000  1000        0 0 1 0\n",
            l4 = v4_hex(Ipv4Addr::new(192, 168, 1, 10)),
            r4 = v4_hex(Ipv4Addr::new(10, 0, 0, 5)),
        );
        let tcp6 = format!(
            "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
               0: {l6}:D000 {r6}:0016 01 00000000:00000000 00:00000000 00000000  1000        0 2001 1 0\n\
               1: {lm}:D001 {rm}:0016 01 00000000:00000000 00:00000000 00000000  1000        0 2002 1 0\n",
            l6 = v6_hex(Ipv6Addr::LOCALHOST),
            r6 = v6_hex(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 2)),
            lm = v6_hex(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
            rm = v6_hex(Ipv4Addr::new(10, 0, 0, 8).to_ipv6_mapped()),
        );

        let mut established = HashMap::new();
        proc_net::parse_proc_tcp(&tcp4, false, &mut established);
        proc_net::parse_proc_tcp(&tcp6, true, &mut established);

        // LISTEN (0A) and inode 0 are ignored.
        assert!(!established.contains_key(&1002));
        assert!(!established.contains_key(&0));

        // IPv4-mapped IPv6 pair is unmapped to IPv4.
        assert_eq!(
            established.get(&2002),
            Some(&(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0xD001),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8)), 22),
            ))
        );

        // Lowest established FD wins even when descriptors arrive unsorted.
        let mut fds = vec![(9, 2001), (3, 1002), (5, 1001)];
        assert_eq!(
            proc_net::first_by_fd(&mut fds, &established),
            Some((
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 0xC350),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), 22),
            ))
        );
    }

    #[test]
    fn the_interface_a_new_connection_would_use_is_read() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let remote = listener.local_addr().unwrap();
        assert_eq!(SystemRoutes.preferred(remote).as_deref(), Some(LOOPBACK));
    }
}
