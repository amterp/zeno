use std::collections::BTreeSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use crate::clock;

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const INET_DIAG_SKV6ONLY: u16 = 11;
const TCP_LISTEN: u32 = 10;
const NETLINK_HEADER_BYTES: usize = size_of::<libc::nlmsghdr>();
const INET_DIAG_MESSAGE_BYTES: usize = 72;

// /proc/net/tcp6 lists both kinds of IPv6 socket without recording IPV6_V6ONLY.
pub(super) fn dual_stack_listeners() -> BTreeSet<u64> {
    let mut inodes = BTreeSet::new();
    let Some(socket) = request() else { return inodes };
    let mut buffer = vec![0u8; 32 * 1024];
    let deadline = clock::machine_now() + Duration::from_secs(1);
    while clock::machine_now() < deadline {
        // SAFETY: this socket is connected to the kernel and the buffer is writable.
        let received =
            unsafe { libc::recv(socket.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0) };
        if received <= 0 {
            break;
        }
        let mut messages = &buffer[..usize::try_from(received).expect("positive byte count")];
        while let Some((kind, length_bytes)) = header(messages) {
            if kind == SOCK_DIAG_BY_FAMILY {
                if let Some(inode) = dual_stack_inode(&messages[NETLINK_HEADER_BYTES..length_bytes])
                {
                    inodes.insert(inode);
                }
            } else if i32::from(kind) == libc::NLMSG_DONE || i32::from(kind) == libc::NLMSG_ERROR {
                return inodes;
            }
            messages = messages.get(length_bytes.next_multiple_of(4)..).unwrap_or_default();
        }
    }
    inodes
}

fn request() -> Option<OwnedFd> {
    // SAFETY: socket arguments select Linux's socket diagnostics protocol.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is freshly allocated and has no other owner.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a zeroed sockaddr_nl addresses the kernel once its family is set.
    let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    kernel.nl_family = libc::sa_family_t::try_from(libc::AF_NETLINK).ok()?;
    let address_bytes = libc::socklen_t::try_from(size_of_val(&kernel)).ok()?;
    let timeout = libc::timeval { tv_sec: 0, tv_usec: 250_000 };
    let timeout_bytes = libc::socklen_t::try_from(size_of_val(&timeout)).ok()?;
    // SAFETY: the address and receive timeout match their pointer types and lengths.
    unsafe {
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const timeout).cast(),
            timeout_bytes,
        ) != 0
            || libc::connect(fd, (&raw const kernel).cast(), address_bytes) != 0
        {
            return None;
        }
    }
    // The netlink header is followed by an inet_diag_req_v2 and a zeroed socket ID.
    let mut message = [0u8; NETLINK_HEADER_BYTES + 56];
    let length_bytes = u32::try_from(message.len()).ok()?;
    let flags = u16::try_from(libc::NLM_F_REQUEST | libc::NLM_F_DUMP).ok()?;
    message[..4].copy_from_slice(&length_bytes.to_ne_bytes());
    message[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    message[6..8].copy_from_slice(&flags.to_ne_bytes());
    let body = &mut message[NETLINK_HEADER_BYTES..];
    body[0] = u8::try_from(libc::AF_INET6).ok()?;
    body[1] = u8::try_from(libc::IPPROTO_TCP).ok()?;
    body[4..8].copy_from_slice(&(1u32 << TCP_LISTEN).to_ne_bytes());
    // SAFETY: message is readable for its full length and the socket remains open.
    let sent = unsafe { libc::send(fd, message.as_ptr().cast(), message.len(), 0) };
    (usize::try_from(sent).ok()? == message.len()).then_some(socket)
}

fn header(message: &[u8]) -> Option<(u16, usize)> {
    let length_bytes =
        usize::try_from(u32::from_ne_bytes(message.get(..4)?.try_into().ok()?)).ok()?;
    if !(NETLINK_HEADER_BYTES..=message.len()).contains(&length_bytes) {
        return None;
    }
    let kind = u16::from_ne_bytes(message[4..6].try_into().ok()?);
    Some((kind, length_bytes))
}

fn dual_stack_inode(message: &[u8]) -> Option<u64> {
    let mut attributes = message.get(INET_DIAG_MESSAGE_BYTES..)?;
    while attributes.len() >= 4 {
        let length_bytes = usize::from(u16::from_ne_bytes(attributes[..2].try_into().ok()?));
        if !(4..=attributes.len()).contains(&length_bytes) {
            return None;
        }
        let kind = u16::from_ne_bytes(attributes[2..4].try_into().ok()?);
        if kind == INET_DIAG_SKV6ONLY && attributes.get(4..length_bytes) == Some(&[0]) {
            let inode = u32::from_ne_bytes(message[68..72].try_into().ok()?);
            return Some(u64::from(inode));
        }
        attributes = attributes.get(length_bytes.next_multiple_of(4)..)?;
    }
    None
}
