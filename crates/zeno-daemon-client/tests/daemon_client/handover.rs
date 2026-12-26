//! An older daemon hands its panes to this build's (MIP-3, section 10; Fencil:
//! daemon-live-handoff).
//!
//! Today's daemon is the only one a test can build, so the older one is it saying an older
//! version (`ZENO_DAEMON_VERSION_SAID`, read only by a debug build).

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, mpsc};

use zeno_daemon_client::handover::{self, Age, Handed, NotHanded};
use zeno_daemon_proto::{self as proto, Welcome, connection};
use zeno_harness::requests::{create, in_new_tab, make, snapshot};
use zeno_harness::{Daemon, PATIENCE, Pump, Relay, built_daemon, daemon_data};

#[test]
fn an_older_daemon_hands_its_panes_over_and_they_carry_on() {
    let mut daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_VERSION_SAID", "0.0.1")]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().clone();
    assert_eq!(handover::age(&before.daemon_version), Age::Older);

    let after = handed(ask(&daemon, before.instance));
    daemon.served_by(after.pid.cast_signed());

    assert_ne!(after.instance, before.instance, "the same daemon is still serving");
    let panes: Vec<String> =
        snapshot(&mut daemon.connect()).panes.into_iter().map(|pane| pane.pane).collect();
    assert_eq!(panes, ["p1"], "the pane did not come through the handoff");
}

#[test]
fn a_refused_handoff_leaves_the_daemon_serving_and_says_why() {
    let daemon = Daemon::start_with(
        built_daemon(),
        &[("ZENO_DAEMON_VERSION_SAID", "0.0.1"), ("ZENO_DAEMON_HANDOFF_FAULT", "refuse")],
    );
    let before = daemon.connect().welcome().clone();

    let refused = match ask(&daemon, before.instance) {
        Err(NotHanded::Kept(reason)) => reason,
        other => panic!("a handoff the successor refused was reported as {other:?}"),
    };

    assert!(!refused.is_empty(), "the refusal says nothing");
    assert_eq!(
        daemon.connect().welcome().instance,
        before.instance,
        "a refused handoff left another daemon serving"
    );
}

/// A daemon before 0.40.0 refuses when its socket to the new one fills. That depends on timing, so
/// the window asks again rather than leaving it to the next launch.
#[test]
fn a_daemon_that_met_a_full_socket_is_asked_again() {
    let mut daemon = Daemon::start_with(
        built_daemon(),
        &[
            ("ZENO_DAEMON_VERSION_SAID", "0.0.1"),
            ("ZENO_DAEMON_HANDOFF_FAULT", "refuse-full-socket-once"),
        ],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let found = daemon.connect().welcome().instance;

    let after = handed(ask(&daemon, found));
    daemon.served_by(after.pid.cast_signed());

    let panes: Vec<String> =
        snapshot(&mut daemon.connect()).panes.into_iter().map(|pane| pane.pane).collect();
    assert_eq!(panes, ["p1"], "the pane did not come through the handoff");
}

#[test]
fn a_window_that_found_the_old_daemon_does_not_ask_the_new_one() {
    // Two windows adopt the same older daemon, and the first hands it over before the second
    // asks. The second used to ask whoever answered, so the new daemon handed every pane to a
    // copy of itself: a second handoff, on the one path that can end every agent at once.
    let mut daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_VERSION_SAID", "0.0.1")]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let found = daemon.connect().welcome().instance;
    let first = handed(ask(&daemon, found));
    daemon.served_by(first.pid.cast_signed());

    let second = ask(&daemon, found);

    let serving = daemon.connect().welcome().instance;
    assert_eq!(serving, first.instance, "the second window handed the new daemon over again");
    assert!(
        matches!(&second, Ok(Handed::ByAnother(welcome)) if welcome.instance == first.instance),
        "the second window reported {second:?} for a handoff somebody else made"
    );
}

#[test]
fn a_window_asking_mid_handoff_does_not_ask_the_new_daemon() {
    // A daemon handing over stops taking connections, and one made meanwhile waits on the
    // socket and is taken by the new daemon, which the socket goes to. The window that made it
    // found the old daemon, and asked whoever answered.
    let mut daemon = Daemon::start_with(
        built_daemon(),
        &[
            ("ZENO_DAEMON_VERSION_SAID", "0.0.1"),
            ("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold"),
        ],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let found = daemon.connect().welcome().instance;
    let first = asking(&daemon, found);
    daemon.paused();
    let (arrived, arrival) = mpsc::channel();
    let relay =
        Relay::start(daemon.root(), daemon.socket_path(), Arc::new(SayingWhenConnected(arrived)));
    let second = asking_on(relay.socket_path(), found);
    arrival.recv_timeout(PATIENCE).expect("the second window reached the socket");
    daemon.resume();

    let done = handed(first.join().expect("the first window's thread panicked"));
    daemon.served_by(done.pid.cast_signed());
    let second = second.join().expect("the second window's thread panicked");
    assert!(
        matches!(&second, Ok(Handed::ByAnother(welcome)) if welcome.instance == done.instance),
        "the second window reported {second:?} for a handoff somebody else made"
    );
    assert_eq!(daemon.connect().welcome().instance, done.instance, "it was handed over twice");
}

#[test]
fn a_window_checking_restore_follows_the_daemon_another_window_handed_over_to() {
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let found = daemon.connect().welcome().instance;
    let (waiting, ready_check) = mpsc::channel();
    let relay = Relay::start(
        daemon.root(),
        daemon.socket_path(),
        Arc::new(WaitingForRestore { predecessor: found, waiting }),
    );
    let socket = relay.socket_path().to_owned();
    let window = std::thread::spawn(move || ask_on(&socket, found));
    ready_check.recv_timeout(PATIENCE).expect("the window asked for restore state");

    let successor = handed(ask(&daemon, found));
    daemon.served_by(successor.pid.cast_signed());
    let watched = window.join().expect("the window's thread panicked");
    assert!(
        matches!(&watched, Ok(Handed::ByAnother(welcome)) if welcome.instance == successor.instance),
        "the window reported {watched:?} after the other window handed over"
    );
    assert_eq!(daemon.connect().welcome().instance, successor.instance);
}

struct WaitingForRestore {
    predecessor: u64,
    waiting: mpsc::Sender<()>,
}

impl Pump for WaitingForRestore {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let _: proto::Hello = connection::receive(&mut client).unwrap().unwrap();
        let (mut upstream, mut welcome) =
            connection::connect(daemon, proto::ConnectionKind::Control, "restore check relay")
                .unwrap();
        let old = welcome.instance == self.predecessor;
        if old {
            welcome.protocol.as_mut().unwrap().minor = 19;
        }
        connection::send(
            &mut client,
            &proto::HelloAnswer { answer: Some(proto::hello_answer::Answer::Welcome(welcome)) },
        )
        .unwrap();
        if old {
            let request: proto::Request = connection::receive(&mut client).unwrap().unwrap();
            assert!(matches!(
                request.service,
                Some(proto::request::Service::Session(proto::SessionRequest {
                    request: Some(proto::session_request::Request::Snapshot(_)),
                }))
            ));
            self.waiting.send(()).unwrap();
            // Leave the snapshot unanswered until the old daemon ends its connection.
            let _ = std::io::copy(&mut upstream, &mut std::io::sink());
        }
    }
}

#[test]
fn two_windows_asking_at_once_hand_over_once_and_neither_is_refused() {
    // Both are taken while the first is still running the new daemon once to see that it
    // starts, before anything is marked; whichever gets there second is refused as "already
    // being replaced". That is somebody else's handoff going through, and a window that
    // reported it as a refusal would warn about a handoff that succeeded.
    let mut daemon = Daemon::start_with(
        built_daemon(),
        &[
            ("ZENO_DAEMON_VERSION_SAID", "0.0.1"),
            ("ZENO_DAEMON_HANDOFF_FAULT", "pause-after-launch"),
        ],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let found = daemon.connect().welcome().instance;
    let first = asking(&daemon, found);
    daemon.paused();
    let second = daemon.paused_beside(|daemon| asking(daemon, found));
    daemon.resume();

    let first = first.join().expect("the first window's thread panicked");
    let second = second.join().expect("the second window's thread panicked");
    // Which of the two did it is not always knowable: a window whose connection the old daemon
    // ended as it handed over cannot tell its own request from the other's. That they agree on
    // one new daemon, and that neither reports a refusal, is.
    let serving = |answer: &Result<Handed, NotHanded>| match answer {
        Ok(Handed::Over(welcome) | Handed::ByAnother(welcome)) => Some(welcome.clone()),
        Err(_) => None,
    };
    let (Some(one), Some(other)) = (serving(&first), serving(&second)) else {
        panic!("a window reported a refusal while a handoff went through: {first:?}, {second:?}");
    };
    daemon.served_by(one.pid.cast_signed());
    assert_eq!(one.instance, other.instance, "the two windows handed over twice");
    assert_eq!(daemon.connect().welcome().instance, one.instance, "it was handed over again");
}

/// Says when a connection has been made to the daemon, which may not take it yet, and carries it.
struct SayingWhenConnected(mpsc::Sender<()>);

impl Pump for SayingWhenConnected {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let Ok(mut upstream) = UnixStream::connect(daemon) else { return };
        let _ = self.0.send(());
        let (Ok(mut from_client), Ok(mut to_daemon)) = (client.try_clone(), upstream.try_clone())
        else {
            return;
        };
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from_client, &mut to_daemon);
            let _ = to_daemon.shutdown(Shutdown::Write);
        });
        let _ = std::io::copy(&mut upstream, &mut client);
        let _ = client.shutdown(Shutdown::Both);
    }
}

/// A window asking, on a thread of its own, about the daemon it found.
fn asking(daemon: &Daemon, found: u64) -> std::thread::JoinHandle<Result<Handed, NotHanded>> {
    asking_on(daemon.socket_path(), found)
}

fn asking_on(socket: &Path, found: u64) -> std::thread::JoinHandle<Result<Handed, NotHanded>> {
    let socket = socket.to_path_buf();
    std::thread::spawn(move || ask_on(&socket, found))
}

fn ask(daemon: &Daemon, found: u64) -> Result<Handed, NotHanded> {
    ask_on(daemon.socket_path(), found)
}

fn ask_on(socket: &Path, found: u64) -> Result<Handed, NotHanded> {
    handover::hand_over(socket, &built_daemon(), Some(Path::new(daemon_data())), found)
}

fn handed(asked: Result<Handed, NotHanded>) -> Welcome {
    match asked {
        Ok(Handed::Over(welcome)) => welcome,
        other => panic!("the older daemon did not hand its panes over: {other:?}"),
    }
}
