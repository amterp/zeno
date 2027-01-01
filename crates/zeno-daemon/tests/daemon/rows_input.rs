//! What is typed, clicked, pasted and sent in a pane that holds rows. `test.list` counts how often
//! its pane got the keyboard, and has an input and a list of 10,000 items below. Return says which
//! item is selected, `w` has it wait until a file is there, `f` fails and `s` stops the type.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use proto::Outcome;
use proto::connection;
use proto::input_event::{self, Input as Event};
use proto::pane_request::{self, Create};
use zeno_core::input::Key;
use zeno_vt::FormatOptions;

use crate::api_driving::refused_as;
use crate::pane_types::{FAULT, TYPES};
use crate::persistence::record;
use crate::support::*;
use crate::terminal::set_palette;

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

    /// Which match the list went to, and how many there are.
    fn find(&mut self, text: &str, forward: bool, from: Option<u64>) -> (Option<u64>, u64) {
        let found = found_in(&mut self.control, "list", text, Some(forward), from);
        assert_eq!(found.list.as_deref(), Some("items"));
        (found.at, found.matching)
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
fn a_row_says_which_file_it_stands_for() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let file = serde_json::json!({ "daemon": "d1", "machine": "devenv", "path": "/srv/a b",
        "kind": "directory" });
    let made = Create {
        r#type: Some("test.list".to_string()),
        args_json: serde_json::json!({ "file": file }).to_string(),
        ..create("list", in_new_tab("t1"))
    };
    make(&mut control, made);
    until_text(&mut control, "list", "item 2\n");
    let mut file_at = |row| {
        let asked = pane_request::FileAt { pane: "list".into(), row };
        let said = expect(&mut control, pane(pane_request::Request::FileAt(asked)), Outcome::Done);
        match said.answer.detail {
            Some(proto::answer::Detail::RowFile(said)) => said.file,
            other => panic!("a row's file was answered with {other:?}"),
        }
    };
    // A line and an input are above the items.
    let file = file_at(3).expect("item 2 stands for a file");
    assert_eq!((&*file.daemon, &*file.machine, &*file.path), ("d1", "devenv", "/srv/a b"));
    assert_eq!(file.kind.as_deref(), Some("directory"));
    assert_eq!((file_at(2), file_at(4), file_at(70_000)), (None, None, None));
}

fn found_in(
    control: &mut Control,
    name: &str,
    text: &str,
    forward: Option<bool>,
    from: Option<u64>,
) -> proto::ListFound {
    let find = pane_request::FindInList { pane: name.into(), text: text.into(), forward, from };
    let asked = expect(control, pane(pane_request::Request::FindInList(find)), Outcome::Done);
    match asked.answer.detail {
        Some(proto::answer::Detail::ListFound(found)) => found,
        other => panic!("a search of a list was answered with {other:?}"),
    }
}

#[test]
fn find_goes_from_match_to_match_past_the_screen() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    let counted = found_in(&mut list.control, "list", "ITEM 77", None, None);
    assert_eq!((counted.at, counted.matching), (None, 111), "7,700 to 7,799, 770 to 779 and 77");
    list.until_selected(1);

    assert_eq!(list.find("item 77", true, None), (Some(0), 111));
    list.until_selected(77);
    assert_eq!(list.find("item 77", true, None), (Some(0), 111), "it is at one already");
    assert_eq!(list.find("item 77", true, Some(0)), (Some(1), 111));
    list.until_selected(770);
    assert_eq!(list.find("item 77", false, Some(0)), (Some(110), 111), "round the start");
    list.until_selected(7799);
    assert_eq!(list.find("item 77", true, Some(110)), (Some(0), 111), "round the end");
    assert_eq!(list.find("item 5000", false, None), (Some(0), 1), "nothing is above it");
    list.until_selected(5000);
    assert_eq!(list.find("nothing", true, None), (None, 0));
}

#[test]
fn find_looks_among_the_items_that_the_filter_leaves() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    list.press(Key::Slash, "/");
    list.press(Key::Digit9, "9");
    list.press(Key::Digit9, "9");
    list.until("item 99\nitem 199\n");
    assert_eq!(list.find("item 1", true, None), (Some(0), 20));
    assert_eq!(list.find("item 1", true, Some(0)), (Some(1), 20));
    list.press(Key::Digit0, "0");
    list.until("item 990\nitem 1990\n");
    let (_, matching) = list.find("item 19", true, None);
    assert_eq!(matching, 1, "the filter still has the keys");
    list.press(Key::Enter, "");
    list.until_selected(1990);
}

#[test]
fn a_pane_with_no_list_says_so_when_it_is_searched() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, create("shell", in_new_tab("t1")));
    assert_eq!(found_in(&mut control, "shell", "x", None, None), proto::ListFound::default());
}

#[test]
fn a_new_theme_changes_the_highlight_of_the_selected_item() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    let mut stream = attached(&daemon, "list", false);
    let mut surface = Surface::new(80, 24);
    let mut until_highlight = |list: &mut Listed, back: u32, scheme, color: &str| {
        expect(&mut list.control, set_palette(back, scheme), Outcome::Done);
        surface.follow(&mut stream, "the highlight", true, |surface| {
            String::from_utf8_lossy(&surface.terminal.format(FormatOptions::vt())).contains(color)
        });
    };
    // 16% of the way to the white text.
    until_highlight(&mut list, 0, proto::ColorScheme::Dark, "48;2;41;41;41");
    until_highlight(&mut list, 0x0064_6464, proto::ColorScheme::Dark, "48;2;125;125;125");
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
fn the_items_of_a_list_are_read_past_the_screen_and_while_its_type_is_busy() {
    let daemon = daemon_with(&[TYPES]);
    let mut list = Listed::made(&daemon);
    let mut api = daemon.api();
    let mut read = |named: Option<&str>, from: u64, limit: u32| {
        let (pane, named) = ("list".to_string(), named.map(str::to_string));
        let asked = api::ListPaneItems { pane, list: named, from, limit };
        api.ask(on_pane(api::pane_request::Request::Items(asked)))
    };
    let mut page = |named, from, limit| match read(named, from, limit).answer {
        api::Answer { detail: Some(api::answer::Detail::PaneItems(page)), .. } => page,
        answer => panic!("{answer:?}"),
    };
    let name = |page: &api::PaneItems, at: usize| {
        serde_json::Value::from(page.items[at].clone())["name"].clone()
    };
    let first = page(None, 0, 0);
    assert_eq!((first.list.as_str(), first.from, first.items.len()), ("items", 1, 100));
    assert_eq!((first.matching, first.total, name(&first, 0)), (10_000, 10_000, "item 1".into()));
    let at_the_end = page(Some("items"), 9_999, 50);
    assert_eq!(
        (at_the_end.from, at_the_end.items.len(), name(&at_the_end, 1)),
        (9_999, 2, "item 10000".into())
    );
    let past_it = page(None, 20_000, 0);
    assert_eq!((past_it.from, past_it.items.len(), past_it.matching), (10_001, 0, 10_000));

    list.press(Key::Slash, "/");
    for letter in ["9", "9", "9"] {
        list.press(Key::Digit9, letter);
    }
    list.until("item 999\n");
    list.press(Key::Enter, "");
    list.press(Key::KeyW, "w");
    list.until_read();
    let filtered = page(None, 1, 2);
    assert_eq!((filtered.filter.as_str(), filtered.total), ("999", 10_000));
    // 999, 1999 to 8999, and 9990 to 9999.
    assert_eq!((filtered.matching, name(&filtered, 1)), (19, "item 1999".into()));
    list.open_the_gate();

    let refused = read(Some("files"), 1, 1);
    refused_as(&refused, api::Refusal::Invalid);
    assert!(refused.answer.reason.contains("it has items"), "{refused:?}");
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
    list.until_read();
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
    list.send("", &["j"], false, Outcome::Done);
    list.until_gone("Failed on purpose.");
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
    // An agent's `r` is meant for the type, and would clear its fields.
    for keys in [&["j"][..], &["r"], &["enter", "j"]] {
        let refused = list.send("", keys, false, Outcome::Refused);
        assert!(refused.contains("is broken") && refused.contains("restart-type"), "{refused}");
    }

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
        let mut daemon = daemon_with(&[TYPES, (FAULT, faults)]);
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

/// It may be more than one message between the daemons can hold.
#[test]
fn however_much_is_pasted_during_a_handoff_all_of_it_reaches_the_new_daemon() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-before-hold")]);
    let mut list = Listed::made(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    // No input of the list has the keyboard, so it drops a paste when its turn comes.
    let text = "x".repeat(60 << 10);
    list.press(Key::KeyJ, "j");
    for _ in 0..300 {
        let text = text.clone();
        list.give(Event::Paste(input_event::Paste { text, confirmed: false }));
    }
    list.press(Key::KeyJ, "j");
    list.until_read();
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);

    list.control = daemon.connect();
    list.input = input_to(&daemon);
    list.until_selected(3);
}

/// A paste can be as large as a message to the daemon, and says to the next one whose it is too.
#[test]
fn a_paste_of_the_largest_message_reaches_the_new_daemon_with_what_follows_it() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-before-hold")]);
    let mut list = Listed::made(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    // Less the 16 bytes that name the pane and say that this is a paste.
    let text = "x".repeat(connection::LARGEST_MESSAGE as usize - 16);
    list.give(Event::Paste(input_event::Paste { text, confirmed: false }));
    list.press(Key::KeyJ, "j");
    list.until_read();
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);

    list.control = daemon.connect();
    list.input = input_to(&daemon);
    list.until_selected(2);
}

#[test]
fn what_a_daemon_on_its_way_out_was_sent_comes_before_what_the_new_one_is() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-handing-keys")]);
    let mut list = Listed::made(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    list.press(Key::KeyJ, "j");
    list.input = input_to(&daemon);
    list.press(Key::Enter, "");
    list.until_read();
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);

    list.control = daemon.connect();
    list.until("selected 2");
}

#[test]
fn a_daemon_on_its_way_out_has_its_clients_take_their_input_to_the_new_one() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-handing-keys")]);
    let mut list = Listed::made(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    list.input.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let heard = connection::receive::<proto::InputWritten>(&mut list.input);
    assert!(matches!(heard, Ok(None)), "{heard:?}");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);
}
