use std::collections::{BTreeSet, HashMap};
use std::io;
use std::sync::Arc;

use muster_daemon_proto as proto;

use crate::pane::PaneIo;
use crate::session::{Reply, Shared};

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
    Reply {
        detail: Some(Box::new(proto::answer::Detail::PanePorts(proto::PanePorts {
            ports: ports.into_iter().map(u32::from).collect(),
        }))),
        ..Reply::done()
    }
}

fn descendants(shell: i32) -> io::Result<Vec<i32>> {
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
fn listeners(pids: &[i32]) -> io::Result<BTreeSet<u16>> {
    use std::fs::{read_dir, read_link, read_to_string};
    use std::net::Ipv4Addr;

    let mut by_inode = HashMap::<u64, u16>::new();
    let table = read_to_string("/proc/net/tcp")?;
    for row in table.lines().skip(1) {
        let columns: Vec<_> = row.split_whitespace().take(10).collect();
        let [_, local, _, "0A", _, _, _, _, _, inode] = columns.as_slice() else { continue };
        let Some((address, port)) = local.split_once(':') else { continue };
        let Ok(address) = u32::from_str_radix(address, 16) else { continue };
        let address = Ipv4Addr::from(address.to_ne_bytes());
        if !(address.is_unspecified() || address == Ipv4Addr::LOCALHOST) {
            continue;
        }
        if let (Ok(inode), Ok(port)) = (inode.parse(), u16::from_str_radix(port, 16)) {
            by_inode.insert(inode, port);
        }
    }
    let mut ports = BTreeSet::new();
    for pid in pids {
        let Ok(fds) = read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.filter_map(Result::ok) {
            if let Ok(link) = read_link(fd.path())
                && let Some(inode) = link.to_str().and_then(socket_inode)
                && let Some(port) = by_inode.get(&inode)
            {
                ports.insert(*port);
            }
        }
    }
    Ok(ports)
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
fn listeners(pids: &[i32]) -> io::Result<BTreeSet<u16>> {
    let named = pids.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    let mut command = std::process::Command::new("/usr/sbin/lsof");
    command.args(["-nP", "-a", "-p", &named, "-i4TCP", "-sTCP:LISTEN", "-Fn"]).env("LC_ALL", "C");
    let output = lsof_output(&mut command, std::time::Duration::from_secs(3))?;
    Ok(output
        .lines()
        .filter_map(|line| {
            let (address, port) = line.strip_prefix('n')?.rsplit_once(':')?;
            (address == "127.0.0.1" || address == "*").then(|| port.parse().ok()).flatten()
        })
        .collect())
}

#[cfg(target_os = "macos")]
fn lsof_output(
    command: &mut std::process::Command,
    budget: std::time::Duration,
) -> io::Result<String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;
    let mut child =
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("lsof had no output pipe"))?;
    let reading = std::thread::spawn(move || {
        let mut found = String::new();
        stdout.take(MAX_OUTPUT_BYTES + 1).read_to_string(&mut found)?;
        Ok::<_, io::Error>(found)
    });
    let expires = Instant::now() + budget;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= expires {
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
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn port_lookup_finds_each_local_listener_for_its_process() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let process = i32::try_from(std::process::id()).unwrap();
        assert!(listeners(&[process]).unwrap().contains(&port));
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
