//! Files dropped on a pane whose type takes them (`docs/pane-types.md`, section 13).

use proto::Outcome;
use proto::pane_request::{self, Create};
use proto::session_request::{self, Request as S};
use serde_json::Value;
use zeno_harness::requests::session;

use crate::api_linked::identity;
use crate::lua_types::{make_of_type, with_types};
use crate::pane_types::{Listening, TYPES};
use crate::persistence::record;
use crate::pushed_plugins::{init_lua, pushed};
use crate::support::*;

fn drop_on(
    control: &mut Control,
    name: &str,
    daemon: &str,
    path: &str,
    cell: Option<(u32, u32)>,
    outcome: Outcome,
) -> String {
    let file = proto::FileRef {
        daemon: daemon.to_string(),
        machine: "called so by the app".to_string(),
        path: path.to_string(),
        kind: Some("file".to_string()),
        ..proto::FileRef::default()
    };
    let asked = pane_request::DropFiles {
        pane: name.to_string(),
        files: vec![file],
        row: cell.map(|(row, _)| row),
        col: cell.map(|(_, col)| col),
    };
    expect(control, pane(pane_request::Request::DropFiles(asked)), outcome).answer.reason
}

fn takes_drops(control: &mut Control, name: &str) -> bool {
    record(&snapshot(control), name).takes_drops
}

#[test]
fn rows_take_files_with_the_item_under_them_until_their_type_fails() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let made = Create { r#type: Some("test.list".to_string()), ..create("list", in_new_tab("t1")) };
    make(&mut control, made);
    until_text(&mut control, "list", "item 2\n");
    assert!(takes_drops(&mut control, "list"));

    let drop_at = |control: &mut Control, cell, outcome| {
        drop_on(control, "list", "d9", "/srv/./a", cell, outcome)
    };
    // A line and an input are above the items.
    drop_at(&mut control, Some((3, 4)), Outcome::Done);
    until_text(&mut control, "list", "took file called so by the app:/srv/a on 2");
    drop_at(&mut control, Some((0, 0)), Outcome::Done);
    until_text(&mut control, "list", "/srv/a on \"nothing\"");
    let relative = drop_on(&mut control, "list", "d9", "a", None, Outcome::Refused);
    assert!(relative.contains("not absolute"), "{relative}");

    let stop = pane_request::Send {
        pane: "list".to_string(),
        keys: vec!["f1".to_string()],
        ..pane_request::Send::default()
    };
    control.ask(pane(pane_request::Request::Send(stop)));
    until_text(&mut control, "list", "Stopped on purpose.");
    assert!(takes_drops(&mut control, "list"), "a broken type's files are not for the app");
    let refused = drop_at(&mut control, Some((3, 4)), Outcome::Refused);
    assert!(refused.contains("is broken"), "{refused}");
}

/// A shell of a person's own type, in their `panes/`.
const TAKES: &str = "return { content = 'shell',
    drop = function(view, files)
      view:fail('took ' .. files[1].machine .. files[1].path)
    end }";

#[test]
fn a_shell_takes_files_for_as_long_as_its_type_is_there() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let own = identity(&daemon);
    let plain = "return { content = 'shell' }";
    pushed(&mut control, with_types(&[("takes", TAKES), ("plain", plain)]), &Value::Null);
    make_of_type(&mut control, "first", "user.takes");
    make_of_type(&mut control, "plain", "user.plain");
    let mut shell = Listening::of_type(&daemon, "user.takes", &serde_json::json!({}));
    assert!(takes_drops(&mut control, "keys"));
    assert!(!takes_drops(&mut control, "plain"));
    let refused = drop_on(&mut control, "plain", &own, "/a", None, Outcome::Refused);
    assert!(refused.contains("takes no files"), "{refused}");

    drop_on(&mut control, "keys", "d9", "/a b", None, Outcome::Done);
    shell.until_says("took called so by the app/a b", false);
    drop_on(&mut control, "keys", &own, "/c", None, Outcome::Done);
    let knows_its_own_name = || {
        let notice = record(&snapshot(&mut control), "keys").type_notice.clone();
        notice.is_some_and(|said| said.text.ends_with("/c") && !said.text.contains("the app"))
    };
    until("the type to hear its own machine's name", knows_its_own_name, ());
    // Nothing was typed before this.
    shell.press('x', proto::KeyAction::Press);
    shell.until_heard(b"x");

    let gone = |control: &mut Control| {
        until("the app to have the files again", || !takes_drops(control, "keys"), ());
        let refused = drop_on(control, "keys", "d9", "/a", None, Outcome::Refused);
        assert!(refused.contains("takes no files"), "{refused}");
    };
    let disable = session_request::DisablePlugin { name: "user".to_string(), all_user: false };
    expect(&mut control, session(S::DisablePlugin(disable)), Outcome::Done);
    gone(&mut control);
    let enable = session_request::EnablePlugin { name: "user".to_string() };
    expect(&mut control, session(S::EnablePlugin(enable)), Outcome::Done);
    until("the type to take files again", || takes_drops(&mut control, "keys"), ());

    pushed(&mut control, with_types(&[("takes", "return {")]), &Value::Null);
    until(
        "the type that cannot be read to refuse files",
        || {
            let asked = pane_request::DropFiles { pane: "keys".to_string(), ..Default::default() };
            let answer = control.ask(pane(pane_request::Request::DropFiles(asked))).answer;
            answer.outcome() == Outcome::Refused && answer.reason.contains("is broken")
        },
        (),
    );
    assert!(takes_drops(&mut control, "keys"), "its files are not for the shell");

    pushed(&mut control, vec![init_lua("")], &Value::Null);
    gone(&mut control);
}
