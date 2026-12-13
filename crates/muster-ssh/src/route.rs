//! Which interface a master's connection is on, and which one this machine would use now.
//!
//! An operating system keeps a connection on the interface it was opened on, so a master opened
//! on wifi stays there after a cable is plugged in, for as long as wifi stays up.

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

/// The connection an ssh master holds to its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    /// The interface it leaves this machine by, such as `en0`.
    pub interface: String,
    pub remote: SocketAddr,
}

/// What this machine says about its routes. A trait, so a test can plug in a cable.
pub trait Routes: Send + Sync {
    /// The connection the ssh process `master` holds to its host. None when it cannot be told,
    /// as for a master that goes through a `ProxyJump` and holds no connection of its own.
    fn held_by(&self, master: u32) -> Option<Connection>;

    /// The interface a new connection to `remote` would leave by.
    fn preferred(&self, remote: SocketAddr) -> Option<String>;

    /// Whether a new connection to `remote` is accepted.
    fn reaches(&self, remote: SocketAddr) -> bool;
}

/// The routes of the machine this runs on.
#[derive(Debug, Clone, Copy)]
pub struct SystemRoutes;

const REACHED_WITHIN: Duration = Duration::from_secs(2);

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

    fn reaches(&self, remote: SocketAddr) -> bool {
        TcpStream::connect_timeout(&remote, REACHED_WITHIN).is_ok()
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

/// Reading another process's sockets is written for macOS alone, so a master elsewhere is never
/// moved.
#[cfg(not(target_os = "macos"))]
mod socket {
    use std::net::SocketAddr;

    pub(super) fn first_connection(_process: u32) -> Option<(SocketAddr, SocketAddr)> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use std::net::Ipv6Addr;
    use std::net::{Ipv4Addr, TcpListener};
    #[cfg(target_os = "macos")]
    use std::time::Duration;

    use super::{Routes, SystemRoutes};

    #[cfg(target_os = "macos")]
    const LOOPBACK: &str = "lo0";
    #[cfg(not(target_os = "macos"))]
    const LOOPBACK: &str = "lo";

    /// Another process holding a connection, since this one's own sockets are every test's.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_s_connection_is_read_with_its_interface_and_far_end() {
        for listener in [
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
            TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap(),
        ] {
            let remote = listener.local_addr().unwrap();
            let mut holding = std::process::Command::new("/usr/bin/nc")
                .args([remote.ip().to_string(), remote.port().to_string()])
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

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_with_no_connection_says_nothing() {
        let mut idle = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let held = SystemRoutes.held_by(idle.id());
        idle.kill().unwrap();
        idle.wait().unwrap();
        assert_eq!(held, None);
    }

    #[test]
    fn the_interface_a_new_connection_would_use_is_read() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let remote = listener.local_addr().unwrap();
        assert_eq!(SystemRoutes.preferred(remote).as_deref(), Some(LOOPBACK));
        assert!(SystemRoutes.reaches(remote));
    }
}
