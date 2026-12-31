//! The input connection the app's keystrokes will travel, against the real daemon.

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::diagnostics::monotonic_now;
use zeno_core::input::{Key, KeyAction, KeyEvent, Modifiers, PaneInput, PaneInputSettings};
use zeno_core::mirror::Mirror;
use zeno_core::mirror::backend::PaneId;
use zeno_core::painting::{self, Painting};
use zeno_daemon_client::backend::DaemonInput;
use zeno_daemon_client::follow::{Follower, Notice};
use zeno_daemon_client::input::Input;
use zeno_daemon_proto::{self as proto, input_event};
use zeno_harness::requests::*;
use zeno_harness::{Daemon, until};

/// libghostty's key code for `a`.
const KEY_A: u32 = 20;

fn event(pane: &str, input: input_event::Input) -> proto::InputEvent {
    proto::InputEvent { pane: pane.to_string(), input: Some(input), sent_at_ns: None }
}

fn sent(text: &str, enter: bool) -> input_event::Input {
    input_event::Input::Send(input_event::Send {
        text: text.to_string(),
        enter,
        ..Default::default()
    })
}

fn open(daemon: &Daemon) -> Input {
    Input::open(daemon.socket_path(), "test", Box::new(|| {}))
        .expect("the daemon welcomes an input connection")
}

fn running(name: &str, command: &str) -> proto::pane_request::Create {
    proto::pane_request::Create {
        command: Some(command.to_string()),
        ..create(name, in_new_tab(name))
    }
}

#[test]
fn a_send_and_a_key_reach_the_program() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "cat"));
    let input = open(&daemon);

    input.send(event("p1", sent("hello", true))).unwrap();
    until_text(&mut control, "p1", "hello\nhello");
    input
        .send(event(
            "p1",
            input_event::Input::Key(input_event::Key {
                action: proto::KeyAction::Press.into(),
                key: KEY_A,
                text: "a".into(),
                ..input_event::Key::default()
            }),
        ))
        .unwrap();
    until_text(&mut control, "p1", "hello\na");
}

#[test]
fn only_input_that_should_paint_arms_the_painting_watchdog() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let (written, receipts) = mpsc::channel();
    let follower = Follower::start(
        crate::following(daemon.socket_path()),
        Arc::new(Mutex::new(Mirror::new())),
        Arc::new(move |notice| {
            if let Notice::InputWritten { pane, sent_at_ns } = notice {
                let _ = written.send((pane, sent_at_ns));
            }
        }),
    )
    .unwrap();
    let connection = follower.connection();
    connection.wait_for_snapshot(zeno_harness::PATIENCE).unwrap();
    let sink = Arc::new(DaemonInput::new(connection, zeno_vt::key_code, "test daemon".into()));
    let daemon_id = DaemonId::new("local");
    let mut painting = Painting::new();

    let plain = PaneId::new("plain");
    let kitty = PaneId::new("kitty");
    for (name, modes) in [(&plain, ""), (&kitty, r"\033[>3u")] {
        let command = format!(
            "{}; printf '{}ready\\n'; cat >/dev/null",
            zeno_harness::stty("raw -echo"),
            modes
        );
        make(&mut control, running(name.as_str(), &command));
        until_text(&mut control, name.as_str(), "ready");
        painting.opened(&PaneKey::new(&daemon_id, name), monotonic_now());
    }

    let settings = PaneInputSettings::default();
    let terminal = PaneInput::new(plain.clone(), sink.clone(), &settings, Arc::default());
    let comma = KeyEvent {
        modifiers: Modifiers::SUPER,
        text: ",".into(),
        unshifted_codepoint: Some(','),
        ..KeyEvent::press(Key::Comma)
    };

    // Ghostty's legacy encoder ignores Super on macOS.
    #[cfg(target_os = "macos")]
    assert!(terminal.send(&comma));
    assert!(terminal.send(&KeyEvent::press(Key::ShiftLeft)));
    // Written, though a program may rightly paint nothing for them: `expect_write` below would see
    // their receipts first.
    let ctrl_a = KeyEvent {
        modifiers: Modifiers::CONTROL,
        text: "a".into(),
        unshifted_codepoint: Some('a'),
        ..KeyEvent::press(Key::KeyA)
    };
    let alt_b = KeyEvent {
        modifiers: Modifiers::ALT,
        text: "b".into(),
        unshifted_codepoint: Some('b'),
        ..KeyEvent::press(Key::KeyB)
    };
    for silent in [KeyEvent::press(Key::Escape), KeyEvent::press(Key::ArrowUp), ctrl_a, alt_b] {
        assert!(terminal.send(&silent), "{silent:?}");
    }
    terminal.send_text("");
    terminal.paste("unconfirmed\nmultiline", false);

    let deadline_ns = u64::try_from(Duration::from_secs(10).as_nanos()).unwrap();
    let expect_write = |pane: &PaneId, after_ns| {
        let (received, sent_at_ns) = receipts.recv_timeout(zeno_harness::PATIENCE).unwrap();
        assert_eq!(&received, pane);
        assert!(sent_at_ns >= after_ns, "a previous input unexpectedly produced a receipt");
        sent_at_ns
    };
    let before_key_ns = monotonic_now();
    assert!(terminal.send(&KeyEvent { text: "a".into(), ..KeyEvent::press(Key::KeyA) }));
    let sent_at_ns = expect_write(&plain, before_key_ns);
    let confirmed_at_ns = monotonic_now();
    let plain_key = PaneKey::new(&daemon_id, &plain);
    assert!(painting.input_written(&plain_key, sent_at_ns, confirmed_at_ns));
    assert!(painting.reconcile(confirmed_at_ns + deadline_ns - 1, deadline_ns).raise.is_empty());
    let raised = painting.reconcile(confirmed_at_ns + deadline_ns, deadline_ns).raise;
    assert_eq!(raised[0].0, painting::key(&plain_key));

    let before_return_ns = monotonic_now();
    assert!(terminal.send(&KeyEvent::press(Key::Enter)));
    expect_write(&plain, before_return_ns);

    let before_text_ns = monotonic_now();
    terminal.send_text("typed");
    expect_write(&plain, before_text_ns);
    let before_paste_ns = monotonic_now();
    terminal.paste("confirmed\nmultiline", true);
    expect_write(&plain, before_paste_ns);

    let terminal = PaneInput::new(kitty.clone(), sink, &settings, Arc::default());
    assert!(terminal.send(&KeyEvent { action: KeyAction::Release, ..comma.clone() }));
    // A program that asked for kitty keys is sent this, and may have nothing bound to it.
    assert!(terminal.send(&comma));
    let before_kitty_ns = monotonic_now();
    assert!(terminal.send(&KeyEvent { text: "b".into(), ..KeyEvent::press(Key::KeyB) }));
    let sent_at_ns = expect_write(&kitty, before_kitty_ns);
    let confirmed_at_ns = monotonic_now();
    let kitty_key = PaneKey::new(&daemon_id, &kitty);
    assert!(painting.input_written(&kitty_key, sent_at_ns, confirmed_at_ns));
    let raised = painting.reconcile(confirmed_at_ns + deadline_ns, deadline_ns).raise;
    assert_eq!(raised[0].0, painting::key(&kitty_key));
}

#[test]
fn events_arrive_in_the_order_they_were_sent() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let out = daemon.root().join("typed");
    let ready = daemon.root().join("ready");
    // Raw before anything is sent: a terminal in canonical mode holds about a kilobyte of an
    // unfinished line and discards the rest.
    let command = format!(
        "{}; echo > {}; cat > {}",
        zeno_harness::stty("raw -echo"),
        ready.display(),
        out.display()
    );
    make(&mut control, running("p1", &command));
    zeno_harness::until_file(&ready, "the program to be ready");
    let input = open(&daemon);

    let expected = (0..1000).map(|n| n.to_string()).collect::<Vec<_>>().join(",") + ",";
    for n in 0..1000 {
        input.send(event("p1", sent(&format!("{n},"), false))).unwrap();
    }
    until(
        "every send to reach the program, in order",
        || std::fs::read_to_string(&out).is_ok_and(|typed| typed == expected),
        || std::fs::read_to_string(&out).unwrap_or_default(),
    );
}

#[test]
fn a_send_to_a_daemon_that_has_gone_returns_at_once() {
    let mut daemon = Daemon::start_built();
    let input = open(&daemon);
    daemon.kill();
    let started = std::time::Instant::now();
    for _ in 0..10_000 {
        let _ = input.send(event("p1", sent("lost", false)));
    }
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
}
