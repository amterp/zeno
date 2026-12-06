use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::fake;

/// A socket the caller holds without close-on-exec when a master starts, as macOS's two-call
/// socket setup leaves one for a moment, is not kept open inside that long-lived master.
#[test]
fn a_master_holds_none_of_its_callers_descriptors() {
    let (leaked, peer) = UnixStream::pair().expect("a socket pair");
    // SAFETY: fcntl on a descriptor this test holds open.
    let cleared = unsafe { libc::fcntl(leaked.as_raw_fd(), libc::F_SETFD, 0) };
    assert_ne!(cleared, -1, "close-on-exec could not be cleared");
    // Before the drop: macOS refuses a timeout on a socket whose other end has closed.
    peer.set_read_timeout(Some(Duration::from_secs(5))).expect("a read timeout");

    let scratch = fake::Scratch::new();
    let forward = fake::forward(scratch.path());
    let control = forward.control_path.clone();
    let tunnel = fake::open(forward);
    fake::until("the master to start", &control, Duration::from_secs(10), || {
        fake::count(&control, "master") >= 1
    });

    drop(leaked);
    let read = (&peer).read(&mut [0; 1]);
    assert!(
        matches!(read, Ok(0)),
        "the peer should see its end closed, but read {read:?}: the master kept a copy"
    );
    drop(tunnel);
}
