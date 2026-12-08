//! The stand-in `ssh`, and what it was asked.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use muster_ssh::{Forward, Report, Tunnel};

/// Answers the three shapes of ssh Muster runs: a master (`-M`), a control request (`-O`), and
/// a command over a master. Everything it is asked goes to `<control path>.d/log`, one line
/// each, so tests running side by side keep separate books.
///
/// A master makes both its paths exist and sleeps as itself, so the pid Muster holds is the
/// master's. `-O check` answers from whether that master still runs, unless `slow` says to sit
/// past the supervisor's patience first. `-O exit` ends the master and removes the control path,
/// which is what ssh does.
const SCRIPT: &str = r#"#!/bin/sh
ctl=""; near=""; mode="run"; op=""
while [ $# -gt 0 ]; do
  case "$1" in
    -S) ctl="$2"; shift 2 ;;
    -L) near="${2%%:*}"; shift 2 ;;
    -M) mode="master"; shift ;;
    -O) mode="control"; op="$2"; shift 2 ;;
    -o|-p|-F) shift 2 ;;
    -N) shift ;;
    *) break ;;
  esac
done
state="$ctl.d"
mkdir -p "$state"
echo "$mode $op" >> "$state/log"
case "$mode" in
  master)
    echo $$ > "$state/master"; : > "$ctl"; : > "$near"
    exec sleep 600 ;;
  control)
    case "$op" in
      check)
        slow=$(cat "$state/slow" 2>/dev/null || echo 0)
        if [ "$slow" -gt 0 ]; then echo $((slow - 1)) > "$state/slow"; exec sleep 30; fi
        if [ -e "$state/foreign" ]; then echo "foreign check" >> "$state/log"; exit 0; fi
        if [ -e "$ctl" ] && kill -0 "$(cat "$state/master")" 2>/dev/null; then exit 0; fi
        echo "Control socket connect($ctl): No such file or directory" >&2
        exit 255 ;;
      exit)
        if [ -e "$state/foreign" ]; then rm -f "$state/foreign" "$ctl"; exit 0; fi
        kill "$(cat "$state/master")" 2>/dev/null; rm -f "$ctl"; exit 0 ;;
      *) exit 0 ;;
    esac ;;
  *) exit 0 ;;
esac
"#;

/// Puts the stand-in first on this process's `PATH`, once.
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let directory = home();
        std::fs::create_dir_all(&directory).expect("the fake ssh's directory should be makeable");
        // Staged and renamed, because two test runs share this directory and one must never
        // exec a script the other is halfway through writing.
        let staged = directory.join(format!("ssh.{}", std::process::id()));
        std::fs::write(&staged, SCRIPT).expect("the fake ssh should be writable");
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .expect("the fake ssh should be made executable");
        std::fs::rename(&staged, directory.join("ssh")).expect("the fake ssh should be placed");
        let path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: inside `call_once`, which every test in this binary passes through before it
        // runs anything, so no other thread of this process reads the environment while it is
        // written, and nothing writes it afterwards.
        unsafe { std::env::set_var("PATH", format!("{}:{path}", directory.display())) };
    });
}

/// Where the stand-in lives, and every test's paths under it. One directory for every run, so
/// that runs do not leave one each behind.
fn home() -> PathBuf {
    std::env::temp_dir().join("muster-fake-ssh")
}

/// A directory of its own for one test's tunnel, short enough for a unix socket path, and gone
/// when the test is.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new() -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        install();
        let directory =
            home().join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&directory).expect("the scratch directory should be makeable");
        Scratch(directory)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A forward whose paths are all inside `directory`.
pub(crate) fn forward(directory: &Path) -> Forward {
    Forward {
        host: "devenv".to_string(),
        options: Vec::new(),
        control_path: directory.join("m.ctl").to_string_lossy().into_owned(),
        local_socket: directory.join("m.sock").to_string_lossy().into_owned(),
        remote_socket: "/home/dev/.muster/daemon/d.sock".to_string(),
        reverse: None,
    }
}

pub(crate) fn open(forward: Forward) -> Tunnel {
    let report: Report = std::sync::Arc::new(|_| {});
    Tunnel::open(forward, report).expect("the fake master should open")
}

/// Makes the next `count` checks on this control path sit past the supervisor's patience.
pub(crate) fn slow_checks(control_path: &str, count: u32) {
    let state = format!("{control_path}.d");
    std::fs::create_dir_all(&state).expect("the fake's state directory should be makeable");
    std::fs::write(format!("{state}/slow"), count.to_string()).expect("slow should be writable");
}

/// Ends the spawned master and gives its control path to one without a forward.
pub(crate) fn replace_master(control_path: &str) {
    let state = format!("{control_path}.d");
    let pid = std::fs::read_to_string(format!("{state}/master")).expect("the fake wrote its pid");
    std::fs::write(format!("{state}/foreign"), "").expect("the replacement marker is writable");
    let killed =
        std::process::Command::new("kill").args(["-KILL", pid.trim()]).status().expect("kill runs");
    assert!(killed.success(), "the spawned master can be killed");
}

/// Leaves a socket file at `path` that refuses every connection, as a forwarding process that
/// went away leaves one.
///
/// Bound and never listened on. A listener bound and dropped would do the same alone, but macOS
/// sets close-on-exec on a new socket in a second call, and a process another test spawns in
/// between inherits it: a listener held open in that child goes on accepting connections after
/// this one drops it.
pub(crate) fn refusing_socket(path: &str) {
    // SAFETY: a C socket address is valid zeroed before its fields are set.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = std::ffi::CString::new(path).expect("a socket path has no NUL");
    let bytes = bytes.as_bytes_with_nul();
    assert!(bytes.len() <= address.sun_path.len(), "{path} is too long for a unix socket");
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).expect("AF_UNIX fits");
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = libc::c_char::from_ne_bytes([*byte]);
    }
    let length = libc::socklen_t::try_from(size_of_val(&address)).expect("sockaddr_un fits");
    #[cfg(target_os = "macos")]
    {
        address.sun_len = u8::try_from(length).expect("sockaddr_un fits");
    }
    // SAFETY: socket returns a new descriptor or -1, which is checked before it is used.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0, "a socket: {}", std::io::Error::last_os_error());
    // SAFETY: fd is a socket this function owns, and address is valid for length bytes.
    let bound = unsafe { libc::bind(fd, std::ptr::from_ref(&address).cast(), length) };
    let error = std::io::Error::last_os_error();
    // SAFETY: fd is open and closed once, here.
    unsafe { libc::close(fd) };
    assert_eq!(bound, 0, "{path} could not be bound: {error}");
}

/// Every line the stand-in logged for this control path, in order.
pub(crate) fn asked(control_path: &str) -> Vec<String> {
    std::fs::read_to_string(format!("{control_path}.d/log"))
        .unwrap_or_default()
        .lines()
        .map(|line| line.trim().to_string())
        .collect()
}

pub(crate) fn count(control_path: &str, line: &str) -> usize {
    asked(control_path).iter().filter(|asked| *asked == line).count()
}

/// The suite's allowance, `muster_harness::PATIENCE`, which this crate does not depend on.
const PATIENCE: Duration = Duration::from_mins(1);

/// Polls until `done`, or panics saying what was asked by then.
pub(crate) fn until(what: &str, control_path: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(
            Instant::now() < deadline,
            "gave up waiting for {what}; the stand-in ssh was asked {:?}",
            asked(control_path)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
