use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use zeno_core::input::{ImageInput, InputEvent, InputSink, NotSent};
use zeno_core::mirror::Mirror;
use zeno_core::mirror::backend::PaneId;
use zeno_daemon_client::backend::DaemonInput;
use zeno_daemon_client::follow::{Follower, Following, Notice};
use zeno_daemon_proto::{self as proto, connection, pane_request};
use zeno_harness::requests::{create, in_new_tab, make, screen_text, snapshot, until_text};
use zeno_harness::{Daemon, PATIENCE, Pump, Relay, until};

#[derive(Default)]
struct Cancellation {
    entered: AtomicBool,
    released: Mutex<bool>,
    changed: Condvar,
    bootstraps: AtomicUsize,
    input: Mutex<Option<Arc<ImageInput>>>,
}

impl Cancellation {
    fn receive(&self, notice: &Notice) {
        if matches!(notice, Notice::ProcessesReplaced { .. }) {
            let mut released = self.released.lock().unwrap();
            self.entered.store(true, Ordering::Release);
            while !*released {
                released = self.changed.wait(released).unwrap();
            }
            self.input.lock().unwrap().as_ref().unwrap().forget_all();
        }
        if matches!(notice, Notice::Bootstrapped { .. }) {
            self.bootstraps.fetch_add(1, Ordering::Release);
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

struct Release(Arc<Cancellation>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

pub(crate) fn until_saved(daemon: &Daemon, pane: &str) {
    let saved = daemon.root().join("daemon.state.json");
    until(
        &format!("{pane} to be durable"),
        || std::fs::read_to_string(&saved).is_ok_and(|text| text.contains(&format!("{pane:?}"))),
        (),
    );
}

/// A restarted daemon answers before it has brought its panes back.
#[test]
fn a_window_that_reconnects_before_panes_are_back_hears_their_processes_were_replaced() {
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    until_saved(&daemon, "p1");
    let heard = Arc::new(Mutex::new(Vec::new()));
    let hearing = Arc::clone(&heard);
    let _follower = Follower::start(
        crate::following(daemon.socket_path()),
        Arc::new(Mutex::new(Mirror::new())),
        Arc::new(move |notice| hearing.lock().unwrap().push(notice)),
    )
    .unwrap();
    let snapshots = || {
        let heard = heard.lock().unwrap();
        heard.iter().filter(|notice| matches!(notice, Notice::Bootstrapped { .. })).count()
    };
    until("the initial snapshot to arrive", || snapshots() == 1, ());

    daemon.kill();
    let hold = daemon.root().join("restore.hold");
    std::fs::write(&hold, "").unwrap();
    daemon.set_environment("ZENO_DAEMON_RESTORE_HOLD", hold.to_str());
    let mut control = daemon.restart_restoring();
    until("the restarted daemon's snapshot to arrive", || snapshots() >= 2, ());
    assert!(snapshot(&mut control).restoring, "the daemon's panes came back too soon");
    std::fs::remove_file(&hold).unwrap();
    let heard = heard.lock().unwrap();
    let replaced = |notice: &Notice| matches!(notice, Notice::ProcessesReplaced { .. });
    assert!(heard.iter().any(replaced), "{heard:?}");
}

#[test]
fn replacement_input_waits_for_cancellation_without_blocking_control_answers() {
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let cancellation = Arc::new(Cancellation::default());
    let release = Release(cancellation.clone());
    let receiving = cancellation.clone();
    let follower = Follower::start(
        crate::following(daemon.socket_path()),
        Arc::new(Mutex::new(Mirror::new())),
        Arc::new(move |notice| receiving.receive(&notice)),
    )
    .unwrap();
    let connection = follower.connection();
    until(
        "the initial snapshot to arrive",
        || cancellation.bootstraps.load(Ordering::Acquire) == 1,
        (),
    );
    let input = Arc::new(ImageInput::new(Arc::new(DaemonInput::new(
        connection.clone(),
        zeno_vt::key_code,
        "test daemon".into(),
    ))));
    *cancellation.input.lock().unwrap() = Some(input.clone());
    let pane = PaneId::new("p1");
    let old = input.begin(&pane, None, |_| {}).unwrap();
    input
        .send(&pane, InputEvent::Send { text: "OLD_DRAFT".into(), keys: Vec::new(), enter: true })
        .unwrap();
    until_saved(&daemon, "p1");
    daemon.kill();
    daemon.restart();
    until(
        "the callback to stop before cancellation",
        || cancellation.entered.load(Ordering::Acquire),
        (),
    );
    let control =
        zeno_harness::until_some("the replacement control connection", || connection.control());
    assert_eq!(control.snapshot().wait(PATIENCE).unwrap().outcome(), proto::Outcome::Done);
    assert_eq!(
        connection.send_input(proto::InputEvent {
            pane: "p1".into(),
            sent_at_ns: None,
            input: Some(proto::input_event::Input::Focus(proto::input_event::Focus {
                focused: true
            })),
        }),
        Err(NotSent::NotConnected),
        "replacement input escaped before cancellation"
    );
    drop(release);
    until(
        "cancellation and the next snapshot notice to finish",
        || cancellation.bootstraps.load(Ordering::Acquire) >= 2,
        (),
    );
    assert!(old.cancellation.is_canceled());
    assert!(!input.finish(&pane, old.id, Ok("/tmp/old-image.png".into())));
    until(
        "the pane to be back",
        || snapshot(&mut daemon.connect()).panes.iter().any(|pane| pane.pane == "p1"),
        (),
    );
    input
        .send(
            &pane,
            InputEvent::Send {
                text: "printf 'FRESH_INPUT\\n'".into(),
                keys: Vec::new(),
                enter: true,
            },
        )
        .unwrap();
    until_text(&mut daemon.connect(), "p1", "FRESH_INPUT\n");
    let text = screen_text(&mut daemon.connect(), "p1");
    assert!(!text.contains("OLD_DRAFT") && !text.contains("old-image.png"), "{text}");
}

/// Carries connections to a daemon, and keeps a control connection open to the window when the
/// daemon ends it. A window still reading earlier events sees the same.
#[derive(Default)]
struct ControlOutlivesDaemon {
    inputs: AtomicUsize,
    controls: Mutex<Vec<UnixStream>>,
    /// Keeps what the next control connection asks from the daemon.
    silences_next_control: AtomicBool,
}

impl Pump for ControlOutlivesDaemon {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let Ok(mut upstream) = UnixStream::connect(daemon) else { return };
        let Ok(Some(hello)) = connection::receive::<proto::Hello>(&mut client) else { return };
        if connection::send(&mut upstream, &hello).is_err() {
            return;
        }
        let is_control = hello.kind() == proto::ConnectionKind::Control;
        if is_control {
            self.controls.lock().unwrap().push(client.try_clone().unwrap());
        }
        if hello.kind() == proto::ConnectionKind::Input {
            self.inputs.fetch_add(1, Ordering::Release);
        }
        let mut answers = upstream.try_clone().unwrap();
        let mut receiver = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = io::copy(&mut answers, &mut receiver);
            if !is_control {
                let _ = receiver.shutdown(Shutdown::Both);
            }
        });
        if is_control && self.silences_next_control.swap(false, Ordering::AcqRel) {
            let _ = io::copy(&mut client, &mut io::sink());
        } else {
            let _ = io::copy(&mut client, &mut upstream);
        }
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

/// A daemon followed through a [`ControlOutlivesDaemon`].
struct Relayed {
    pump: Arc<ControlOutlivesDaemon>,
    notices: Arc<Cancellation>,
    follower: Follower,
    _relay: Relay,
}

impl Relayed {
    fn follow(daemon: &Daemon, patience: Duration) -> Relayed {
        let pump = Arc::new(ControlOutlivesDaemon::default());
        let relay = Relay::start(daemon.root(), daemon.socket_path(), pump.clone());
        let notices = Arc::new(Cancellation::default());
        notices.release();
        let receiving = notices.clone();
        let follower = Follower::start(
            Following { patience, ..crate::following(relay.socket_path()) },
            Arc::new(Mutex::new(Mirror::new())),
            Arc::new(move |notice| receiving.receive(&notice)),
        )
        .unwrap();
        let relayed = Relayed { pump, notices, follower, _relay: relay };
        until("the initial snapshot to arrive", || relayed.snapshots() >= 1, ());
        relayed
    }

    fn snapshots(&self) -> usize {
        self.notices.bootstraps.load(Ordering::Acquire)
    }

    /// Waits until input has been opened again. The window finds that it closed by sending some.
    fn until_input_is_back(&self) {
        let connection = self.follower.connection();
        until(
            "input to be usable again",
            || {
                let _ = connection.send_input(proto::InputEvent {
                    pane: "p1".into(),
                    sent_at_ns: None,
                    input: Some(proto::input_event::Input::Focus(proto::input_event::Focus {
                        focused: true,
                    })),
                });
                self.pump.inputs.load(Ordering::Acquire) >= 2 && connection.input_ready()
            },
            (),
        );
    }
}

/// The input connection can fail first, and be opened again to the restarted daemon before the
/// window knows of the restart.
#[test]
fn input_opened_again_to_a_restarted_daemon_carries_no_old_image_or_typing() {
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let relayed = Relayed::follow(&daemon, PATIENCE);
    let connection = relayed.follower.connection();
    let input = Arc::new(ImageInput::new(Arc::new(DaemonInput::new(
        connection.clone(),
        zeno_vt::key_code,
        "test daemon".into(),
    ))));
    *relayed.notices.input.lock().unwrap() = Some(input.clone());
    let pane = PaneId::new("p1");
    let old = input.begin(&pane, None, |_| {}).unwrap();
    let typed = |text: &str| InputEvent::Send { text: text.into(), keys: Vec::new(), enter: true };
    input.send(&pane, typed("OLD_DRAFT")).unwrap();
    until_saved(&daemon, "p1");
    daemon.kill();
    daemon.restart();
    until_text(&mut daemon.connect(), "p1", "$");

    relayed.until_input_is_back();
    input.finish(&pane, old.id, Ok("/tmp/old-image.png".into()));
    input.send(&pane, typed("printf 'FRESH_%s\\n' INPUT")).unwrap();
    until_text(&mut daemon.connect(), "p1", "FRESH_INPUT\n");
    let text = screen_text(&mut daemon.connect(), "p1");
    assert!(!text.contains("OLD_DRAFT") && !text.contains("old-image.png"), "{text}");
}

/// The same, for a daemon that took the panes over: their programs are the ones typed at.
#[test]
fn input_opened_again_to_a_daemon_that_took_over_is_used_without_a_reconnect() {
    let mut daemon = Daemon::start_built();
    let heard = daemon.root().join("heard");
    make(
        &mut daemon.connect(),
        pane_request::Create {
            command: Some(format!(
                "{}; echo READY; cat > {}",
                zeno_harness::stty("raw -echo"),
                heard.display()
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    until_text(&mut daemon.connect(), "p1", "READY");
    let relayed = Relayed::follow(&daemon, PATIENCE);
    let connection = relayed.follower.connection();
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    relayed.until_input_is_back();
    let keys: Vec<String> = (0..200).map(|key| format!("{key} ")).collect();
    for key in &keys {
        connection
            .send_input(proto::InputEvent {
                pane: "p1".into(),
                sent_at_ns: None,
                input: Some(proto::input_event::Input::Send(proto::input_event::Send {
                    text: key.clone(),
                    ..Default::default()
                })),
            })
            .unwrap();
    }
    until(
        "every key to arrive",
        || std::fs::read_to_string(&heard).is_ok_and(|heard| heard == keys.concat()),
        || std::fs::read_to_string(&heard).unwrap_or_default(),
    );
    assert_eq!(relayed.snapshots(), 1, "the window reconnected");
}

/// A daemon that does not say whether it restarted is taken to have.
#[test]
fn input_opened_again_to_a_daemon_that_does_not_answer_waits_for_a_reconnect() {
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let relayed = Relayed::follow(&daemon, Duration::from_secs(1));
    // The receipt reader can reconnect as soon as the retiring daemon closes input.
    relayed.pump.silences_next_control.store(true, Ordering::Release);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    relayed.until_input_is_back();
    assert!(!relayed.pump.silences_next_control.load(Ordering::Acquire), "nobody asked the daemon");
    until("the window to reconnect", || relayed.snapshots() >= 2, ());
}
