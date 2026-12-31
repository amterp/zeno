//! What is typed, clicked, pasted and sent in a pane that holds rows. `test.list` counts how often
//! its pane got the keyboard, and has an input and a list of 10,000 items below. Return says which
//! item is selected, `w` has it wait until a file is there, `f` fails and `s` stops the type.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use proto::Outcome;
use proto::connection;
use proto::input_event::{self, Input as Event};
use proto::pane_request::{self, Create};
use zeno_core::input::Key;

use crate::api_driving::refused_as;
use crate::pane_types::TYPES;
use crate::persistence::record;
use crate::support::*;

/// A cell's height where no surface has said one.
const CELL_PX: f64 = 16.0;

fn input_to(daemon: &Daemon) -> UnixStream {
    let kind = proto::ConnectionKind::Input;
    let (stream, _) = connection::connect(daemon.socket_path(), kind, "test").unwrap();
    stream.set_read_timeout(Some(zeno_harness::PATIENCE)).unwrap();
    stream
}

struct Listed {
    control: Control,
    input: UnixStream,
    gate: PathBuf,
}

impl Listed {
    fn made(daemon: &Daemon) -> Listed {
        let mut control = daemon.connect();
        let gate = daemon.root().join("gate");
        let made = Create {
            r#type: Some("test.list".to_string()),
            args_json: serde_json::json!({ "gate": gate }).to_string(),
            ..create("list", in_new_tab("t1"))
        };
        make(&mut control, made);
        until_text(&mut control, "list", "item 1\n");
        Listed { control, input: input_to(daemon), gate }
    }

    fn give(&mut self, input: Event) {
        let input = Some(input);
        let event = proto::InputEvent { pane: "list".into(), input, ..Default::default() };
        connection::send(&mut self.input, &event).unwrap();
    }

    /// Returns once the daemon has read all that was given.
    fn until_read(&mut self) {
        self.give(Event::AnsweredSend(input_event::AnsweredSend::default()));
        let written = connection::receive::<proto::InputWritten>(&mut self.input).unwrap();
        assert!(written.is_some_and(|written| written.send_answer.is_some()));
    }

    fn press(&mut self, key: Key, text: &str) {
        self.give(Event::Key(input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: zeno_vt::key_code(key),
            text: text.to_string(),
            unshifted_codepoint: text.chars().next().map_or(0, u32::from),
            ..input_event::Key::default()
        }));
    }

    fn until(&mut self, shown: &str) {
        until_text(&mut self.control, "list", shown);
    }

    fn until_gone(&mut self, shown: &str) {
        let is_gone = |control: &mut Control| !screen_text(control, "list").contains(shown);
        until(&format!("{shown:?} to go"), || is_gone(&mut self.control), ());
    }

    fn until_selected(&mut self, item: usize) {
        self.press(Key::Enter, "");
        self.until(&format!("selected {item}"));
    }

    fn send(&mut self, text: &str, keys: &[&str], enter: bool, outcome: Outcome) -> String {
        let send = pane_request::Send {
            pane: "list".into(),
            text: text.into(),
            keys: keys.iter().map(ToString::to_string).collect(),
            enter,
            ..pane_request::Send::default()
        };
        expect(&mut self.control, pane(pane_request::Request::Send(send)), outcome).answer.reason
    }

    fn until_takes_text(&mut self, takes: bool) {
        let said = |control: &mut Control| record(&snapshot(control), "list").takes_text;
        until("whether it takes text", || said(&mut self.control) == takes, ());
    }

    fn open_the_gate(&self) {
        std::fs::write(&self.gate, "").unwrap();
    }
}

#[test]
fn keys_clicks_and_the_wheel_reach_a_list() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::KeyJ, "j");
    list.press(Key::ArrowDown, "");
    list.until_selected(3);

    // Item 5 is in the seventh row.
    list.give(Event::Mouse(input_event::Mouse {
        action: proto::MouseAction::Press.into(),
        button: proto::MouseButton::Left.into(),
        y: 6.5 * CELL_PX,
        ..input_event::Mouse::default()
    }));
    list.until_selected(5);

    let down = input_event::Wheel { dy: -4.0, y: 6.5 * CELL_PX, ..input_event::Wheel::default() };
    list.give(Event::Wheel(down));
    // Three rows for each notch.
    list.until(">\nitem 13\n");

    list.give(Event::Focus(input_event::Focus { focused: false }));
    list.give(Event::Focus(input_event::Focus { focused: true }));
    list.until("focused 1\n");
}

#[test]
fn text_goes_to_what_takes_it() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.until_takes_text(false);
    list.press(Key::Slash, "/");
    list.until_takes_text(true);
    list.press(Key::Digit7, "7");
    let typed = input_event::perform::Action::Raw(b"77".to_vec());
    list.give(Event::Perform(input_event::Perform { action: Some(typed), key: None }));
    list.until("item 1777\n");
    list.press(Key::Enter, "");
    list.until_takes_text(false);
    list.until_selected(777);

    list.press(Key::Tab, "");
    list.until_takes_text(true);
    list.give(Event::Paste(input_event::Paste { text: "a\nb".into(), confirmed: false }));
    list.press(Key::Enter, "");
    list.until("submitted a b");
}

#[test]
fn a_send_says_what_became_of_it() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    let refused = list.send("word", &[], true, Outcome::Refused);
    assert!(refused.contains("nothing in pane list takes text now"), "{refused}");
    assert!(refused.contains("--key"), "{refused}");
    assert!(!screen_text(&mut list.control, "list").contains("selected"), "Return was pressed");

    list.send("", &["j", "j"], true, Outcome::Done);
    list.until("selected 3");
    list.send("", &["tab"], false, Outcome::Done);
    list.send("two words", &[], true, Outcome::Done);
    list.until("submitted two words");
}

#[test]
fn a_send_through_the_api_is_refused_where_nothing_takes_text() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    let mut api = daemon.api();
    let send = |text: &str, keys: &[&str]| {
        on_pane(api::pane_request::Request::Send(api::SendToPane {
            pane: "list".into(),
            text: text.into(),
            keys: keys.iter().map(ToString::to_string).collect(),
            ..api::SendToPane::default()
        }))
    };
    let refused = api.ask(send("word", &[]));
    refused_as(&refused, api::Refusal::Unspecified);
    assert!(refused.answer.reason.contains("--key"), "{refused:?}");
    let done = api.ask(send("", &["j"]));
    assert_eq!(done.outcome(), api::Outcome::Done, "{done:?}");
    list.until_selected(2);
}

#[test]
fn a_type_that_has_too_much_to_do_says_so_and_takes_nothing_until_it_is_done() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::KeyW, "w");
    // The send goes by another connection, and could be read first.
    list.until_read();
    let queued = list.send("", &["j"], false, Outcome::Queued);
    assert!(queued.contains("still in the pane's queue"), "{queued}");

    // 1,000 wait: the `w`, the `j` sent, and as many of these as there is room for.
    for _ in 0..1100 {
        list.press(Key::KeyJ, "j");
    }
    list.until("This pane is behind.");
    let refused = list.send("", &["j"], false, Outcome::Refused);
    assert!(refused.contains("is behind"), "{refused}");
    list.open_the_gate();
    list.until_gone("This pane is behind.");
    list.until_selected(1000);
}

#[test]
fn a_key_that_fails_leaves_the_others_working() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::KeyF, "f");
    list.until("Failed on purpose.");
    list.press(Key::KeyJ, "j");
    list.until_selected(2);
}

#[test]
fn a_broken_type_keeps_its_rows_and_takes_only_the_keys_that_start_it_again() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::KeyJ, "j");
    list.until_selected(2);
    list.press(Key::KeyS, "s");
    list.until("Stopped on purpose.");
    let screen = screen_text(&mut list.control, "list");
    assert!(screen.ends_with("Enter restarts, r starts over"), "{screen}");
    assert!(screen.contains("item 1\n"), "{screen}");
    let refused = list.send("", &["j"], false, Outcome::Refused);
    assert!(refused.contains("is broken") && refused.contains("restart-type"), "{refused}");

    list.press(Key::KeyJ, "j");
    list.press(Key::Enter, "");
    list.until_gone("Stopped on purpose.");
    list.until_selected(2);

    list.press(Key::KeyS, "s");
    list.until("Stopped on purpose.");
    list.press(Key::KeyR, "r");
    list.until_gone("Stopped on purpose.");
    list.until_selected(1);
}

#[test]
fn a_type_that_broke_in_an_input_takes_no_text() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::Tab, "");
    list.until_takes_text(true);
    list.press(Key::F1, "");
    list.until("Stopped on purpose.");
    list.until_takes_text(false);
}

#[test]
fn what_is_typed_during_a_handoff_is_done_once() {
    for (faults, outcome) in [
        ("pause-before-ready", Outcome::Done),
        ("pause-before-ready,exit-before-ready", Outcome::Refused),
    ] {
        let mut daemon = daemon_with(&[TYPES, ("ZENO_DAEMON_HANDOFF_FAULT", faults)]);
        let mut list = Listed::made(&daemon);
        list.press(Key::KeyJ, "j");
        list.until_selected(2);
        let replacing = daemon.start_replacing(None);
        daemon.paused();
        list.press(Key::KeyJ, "j");
        list.press(Key::Tab, "");
        list.give(Event::Paste(input_event::Paste { text: "kept".into(), confirmed: false }));
        list.until_read();
        daemon.resume();
        let answer = daemon.finish_replacing(replacing);
        assert_eq!(answer.outcome(), outcome, "{faults}: {}", answer.reason);

        list.control = daemon.connect();
        list.input = input_to(&daemon);
        list.until("> kept");
        list.until_takes_text(true);
        list.press(Key::Tab, "");
        list.until_selected(3);
    }
}
