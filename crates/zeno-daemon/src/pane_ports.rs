use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use zeno_daemon_proto as proto;

use crate::pane::PaneIo;
use crate::session::{Reply, Shared};

#[cfg(target_os = "linux")]
mod sock_diag;

const MAX_DESCENDANTS: usize = 4096;

pub(crate) fn read(shared: &Shared, pane: &str, io: &Arc<PaneIo>) -> Reply {
    let Some((shell, started)) = io
        .shell()
        .filter(|_| !io.is_closed() && io.foreground_group().is_some())
        .and_then(|shell| crate::pty::process_started(shell).map(|started| (shell, started)))
    else {
        return Reply::refused(format!("pane {pane} has no live shell"));
    };
    let ports = match descendants(shell).and_then(|pids| listeners(&pids)) {
        Ok(ports) => ports,
        Err(why) => {
            return Reply::refused(format!("could not discover ports for pane {pane}: {why}"));
        }
    };
    if crate::pty::process_started(shell) != Some(started)
        || !shared.lock().pane_io(pane).is_ok_and(|current| Arc::ptr_eq(&current, io))
    {
        return Reply::refused(format!("pane {pane} changed while its ports were being read"));
    }
    let mut by_port = BTreeMap::new();
    for address in ports {
        by_port
            .entry(u32::from(address.port()))
            .and_modify(|ipv6| *ipv6 &= address.is_ipv6())
            .or_insert(address.is_ipv6());
    }
    let ports = by_port.into_iter().map(|(port, ipv6)| proto::PanePort { port, ipv6 }).collect();
    Reply {
        detail: Some(Box::new(proto::answer::Detail::PanePorts(proto::PanePorts { ports }))),
        ..Reply::done()
    }
}

pub(crate) fn descendants(shell: i32) -> io::Result<Vec<i32>> {
    let mut by_parent = HashMap::<i32, Vec<i32>>::new();
    for pid in processes()? {
        if let Some((_, parent)) = crate::process::uid_and_parent(pid) {
            by_parent.entry(parent).or_default().push(pid);
        }
    }
    let mut pids = vec![shell];
    let mut visited = BTreeSet::from([shell]);
    let mut next = 0;
    while let Some(pid) = pids.get(next) {
        if let Some(children) = by_parent.get(pid) {
            pids.extend(children.iter().copied().filter(|pid| visited.insert(*pid)));
        }
        if pids.len() > MAX_DESCENDANTS {
            return Err(io::Error::other("too many processes descend from the pane's shell"));
        }
        next += 1;
    }
    Ok(pids)
}

#[cfg(target_os = "linux")]
fn processes() -> io::Result<Vec<i32>> {
    Ok(std::fs::read_dir("/proc")?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect())
}

#[cfg(target_os = "linux")]
fn listeners(pids: &[i32]) -> io::Result<BTreeSet<SocketAddr>> {
    use std::fs::{read_dir, read_link, read_to_string};

    let has_ipv6_loopback = read_to_string("/proc/net/if_inet6").is_ok_and(|interfaces| {
        interfaces.lines().any(|line| line.starts_with("00000000000000000000000000000001 "))
    });
    let mut owned = BTreeSet::new();
    for pid in pids {
        let Ok(files) = read_dir(format!("/proc/{pid}/fd")) else { continue };
        owned.extend(files.flatten().filter_map(|file| {
            let target = read_link(file.path()).ok()?;
            socket_inode(target.to_str()?)
        }));
    }
    let mut ports = BTreeSet::new();
    let mut dual_stack = None;
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let data = match read_to_string(table) {
            Ok(data) => data,
            Err(error) if table.ends_with('6') && error.kind() == io::ErrorKind::NotFound => {
                continue;
            }
            Err(error) => return Err(error),
        };
        for row in data.lines().skip(1) {
            let columns: Vec<_> = row.split_whitespace().take(10).collect();
            let [_, local, _, "0A", _, _, _, _, _, inode] = columns.as_slice() else { continue };
            let Some((address, port)) = local.split_once(':') else { continue };
            let Some(address) = procfs_address(address) else { continue };
            if let (Ok(inode), Ok(port)) = (inode.parse(), u16::from_str_radix(port, 16)) {
                if !owned.contains(&inode) {
                    continue;
                }
                let address = if address == IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                    && dual_stack
                        .get_or_insert_with(sock_diag::dual_stack_listeners)
                        .contains(&inode)
                {
                    Some(Ipv4Addr::LOCALHOST.into())
                } else {
                    loopback_for(address).filter(|ip| has_ipv6_loopback || ip.is_ipv4())
                };
                if let Some(address) = address {
                    ports.insert(SocketAddr::new(address, port));
                }
            }
        }
    }
    Ok(ports)
}

#[cfg(target_os = "linux")]
fn procfs_address(hex: &str) -> Option<IpAddr> {
    let mut address = [0u8; 16];
    if !matches!(hex.len(), 8 | 32) {
        return None;
    }
    for (word, bytes) in hex.as_bytes().chunks_exact(8).zip(address.chunks_exact_mut(4)) {
        let word = u32::from_str_radix(std::str::from_utf8(word).ok()?, 16).ok()?;
        bytes.copy_from_slice(&word.to_ne_bytes());
    }
    if hex.len() == 8 {
        Some(Ipv4Addr::from(<[u8; 4]>::try_from(&address[..4]).ok()?).into())
    } else {
        Some(Ipv6Addr::from(address).into())
    }
}

fn loopback_for(ip: IpAddr) -> Option<IpAddr> {
    match ip {
        IpAddr::V4(ip) if ip.is_unspecified() || ip == Ipv4Addr::LOCALHOST => {
            Some(Ipv4Addr::LOCALHOST.into())
        }
        IpAddr::V6(ip) if ip.is_unspecified() || ip.is_loopback() => {
            Some(Ipv6Addr::LOCALHOST.into())
        }
        IpAddr::V6(ip) if ip.to_ipv4_mapped() == Some(Ipv4Addr::LOCALHOST) => {
            Some(Ipv4Addr::LOCALHOST.into())
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

#[cfg(target_os = "macos")]
fn processes() -> io::Result<Vec<i32>> {
    // SAFETY: the null buffer asks only how many pids could be written.
    let reported = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if reported <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut capacity = usize::try_from(reported).unwrap_or_default().saturating_add(32);
    for _ in 0..5 {
        let mut pids = vec![0i32; capacity];
        let size = i32::try_from(size_of_val(pids.as_slice())).map_err(io::Error::other)?;
        // SAFETY: pids holds size bytes available for the kernel's result.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        let count = usize::try_from(count).unwrap_or_default();
        if count < capacity {
            pids.truncate(count);
            return Ok(pids);
        }
        capacity = capacity.saturating_mul(2);
    }
    Err(io::Error::other("the process list changed during discovery"))
}

#[cfg(target_os = "macos")]
fn listeners(pids: &[i32]) -> io::Result<BTreeSet<SocketAddr>> {
    let named = pids.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    let mut command = std::process::Command::new("/usr/sbin/lsof");
    command.args(["-nP", "-a", "-p", &named, "-iTCP", "-sTCP:LISTEN", "-Ftn"]).env("LC_ALL", "C");
    let output = lsof_output(&mut command, std::time::Duration::from_secs(3))?;
    let mut wildcard = Ipv4Addr::LOCALHOST.into();
    let mut ports = BTreeSet::new();
    for line in output.lines() {
        match line {
            "tIPv4" => wildcard = Ipv4Addr::LOCALHOST.into(),
            "tIPv6" => wildcard = Ipv6Addr::LOCALHOST.into(),
            _ => {
                let Some((address, port)) =
                    line.strip_prefix('n').and_then(|line| line.rsplit_once(':'))
                else {
                    continue;
                };
                let ip = if address == "*" {
                    Some(wildcard)
                } else {
                    address.trim_matches(['[', ']']).parse().ok().and_then(loopback_for)
                };
                if let (Some(ip), Ok(port)) = (ip, port.parse()) {
                    ports.insert(SocketAddr::new(ip, port));
                }
            }
        }
    }
    Ok(ports)
}

#[cfg(target_os = "macos")]
fn lsof_output(
    command: &mut std::process::Command,
    budget: std::time::Duration,
) -> io::Result<String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Duration;

    use crate::clock;

    const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;
    let mut child =
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("lsof had no output pipe"))?;
    let reading = std::thread::spawn(move || {
        let mut found = String::new();
        stdout.take(MAX_OUTPUT_BYTES + 1).read_to_string(&mut found)?;
        Ok::<_, io::Error>(found)
    });
    let expires = clock::machine_now() + budget;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if clock::machine_now() >= expires {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "lsof lookup timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = reading.join().map_err(|_| io::Error::other("could not read lsof output"))??;
    if output.len() as u64 > MAX_OUTPUT_BYTES {
        return Err(io::Error::other("lsof returned too much output"));
    }
    // A well-formed lsof query with no matching sockets exits 1.
    if status.success() || status.code() == Some(1) {
        Ok(output)
    } else {
        Err(io::Error::other(format!("lsof exited with {status}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn port_lookup_finds_each_local_listener_for_its_process() {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).ok();
        let wildcard = TcpListener::bind((Ipv6Addr::UNSPECIFIED, 0)).unwrap();
        let process = i32::try_from(std::process::id()).unwrap();
        let ports = listeners(&[process]).unwrap();
        assert!(ports.contains(&v4.local_addr().unwrap()));
        if let Some(v6) = v6 {
            assert!(ports.contains(&v6.local_addr().unwrap()));
        }
        let port = wildcard.local_addr().unwrap().port();
        #[cfg(target_os = "macos")]
        assert!(ports.contains(&(Ipv6Addr::LOCALHOST, port).into()));
        #[cfg(target_os = "linux")]
        {
            let ipv4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let ipv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
            if std::net::TcpStream::connect(ipv4).is_ok() {
                assert!(ports.contains(&ipv4));
            } else if std::net::TcpStream::connect(ipv6).is_ok() {
                assert!(ports.contains(&ipv6));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_stalled_lsof_returns_timeout_instead_of_an_empty_port_list() {
        let mut stalled = std::process::Command::new("/bin/sleep");
        stalled.arg("5");
        let error = lsof_output(&mut stalled, std::time::Duration::from_millis(25)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
