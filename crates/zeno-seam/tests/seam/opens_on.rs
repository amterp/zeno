//! `zeno pane new --type` with no machine named: the window asks a daemon where the type opens.

use zeno::proto::{SplitPane, request, response};
use zeno_daemon_proto::{self as daemon_proto, session_request};
use zeno_harness::requests::{expect, session, snapshot};
use zeno_harness::{Daemon, until, until_some};

use super::ssh_latency::Machines;
use super::surface_input::answer;

const VIEWER: &str = "return { content = 'shell', args = { file = 'file' } }";
const HOME: &str = "return { content = 'shell', run_on = 'workstation' }";

fn split(beside: &str, r#type: &str, file: Option<(&str, &str)>) -> SplitPane {
    let args = file.map(|(daemon, machine)| {
        format!(r#"{{"file":{{"daemon":"{daemon}","machine":"{machine}","path":"/tmp/notes"}}}}"#)
    });
    SplitPane {
        pane_id: beside.into(),
        side: "right".into(),
        r#type: r#type.into(),
        args_json: args.unwrap_or_default(),
        ..SplitPane::default()
    }
}

/// Makes the pane once every daemon has read the type.
fn made(split: &SplitPane) -> String {
    until_some("the pane to be made", || {
        match answer(request::Payload::SplitPane(split.clone())).payload {
            Some(response::Payload::Made(made)) => Some(made.pane_id),
            _ => None,
        }
    })
}

fn holds(daemon: &Daemon, pane: &str) -> bool {
    snapshot(&mut daemon.connect()).panes.iter().any(|held| held.pane == pane)
}

#[test]
fn a_new_pane_goes_to_the_machine_its_type_or_its_file_names() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    machines.add_type("viewer", VIEWER);
    machines.add_type("home", HOME);
    let far = machines.far().api().welcome().machine.clone().unwrap();
    let there = (far.source.unwrap().daemon, "devenv");

    let home = made(&split("p1devenv00", "user.home", None));
    assert!(holds(machines.laptop(), &home), "the workstation, from a pane on the SSH machine");
    let viewer = made(&split("p1", "user.viewer", Some((&there.0, there.1))));
    assert!(holds(machines.far(), &viewer), "its file's machine, from a pane on this one");
    let named = SplitPane { new_pane_daemon_id: "devenv".into(), ..split("p1", "user.home", None) };
    assert!(holds(machines.far(), &made(&named)), "the machine that was named");

    for (machine, called) in [("desk", "desk"), ("", "no-such-daemon")] {
        let gone = split("p1", "user.viewer", Some(("no-such-daemon", machine)));
        let refused = answer(request::Payload::SplitPane(gone)).payload;
        let Some(response::Payload::Failure(refused)) = refused else { panic!("{refused:?}") };
        assert!(refused.reason.contains(&format!("opens on {called},")), "{}", refused.reason);
    }
}

/// Only the workstation's daemon is linked to every machine, and an SSH machine can hold an older
/// Zeno that knows no types.
#[test]
fn the_workstation_says_where_a_type_opens_for_a_pane_on_an_ssh_machine_too() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    machines.add_type("home", HOME);
    let home = made(&split("p1", "user.home", None));
    assert!(holds(machines.laptop(), &home));

    let mut far = machines.far().connect();
    let none = session_request::SetPlugins::default();
    let none = session(session_request::Request::SetPlugins(none));
    expect(&mut far, none, daemon_proto::Outcome::Done);
    let asked = daemon_proto::TypeOpensOn { r#type: "user.home".into(), ..Default::default() };
    let asked = session(session_request::Request::TypeOpensOn(asked));
    let mut knows_it = || match far.ask(asked.clone()).answer.detail {
        Some(daemon_proto::answer::Detail::OpensOn(opens_on)) => !opens_on.daemon.is_empty(),
        _ => false,
    };
    until("the SSH machine to forget the type", || !knows_it(), ());

    let asked = request::Payload::SplitPane(split("p1devenv00", "user.home", None));
    let answered = answer(asked).payload;
    let Some(response::Payload::Made(home)) = answered else { panic!("{answered:?}") };
    assert!(holds(machines.laptop(), &home.pane_id));

    let args_json = r#"{"text":"hello"}"#.to_string();
    let row = SplitPane { args_json, ..split("p1devenv00", "test.row", None) };
    assert!(holds(machines.far(), &made(&row)), "a type that only the SSH machine has");
}

/// As for a pane of no type, and the pane named need not be the one with the keyboard.
#[test]
fn a_tab_of_a_type_starts_where_the_pane_it_is_made_from_is() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    machines.add_type("home", HOME);
    let directory = |pane: &str| {
        let held = snapshot(&mut machines.laptop().connect()).panes;
        held.into_iter().find(|held| held.pane == pane).map(|held| held.directory)
    };
    let elsewhere = SplitPane { cwd: "/usr".into(), take_focus: true, ..split("p1", "", None) };
    let elsewhere = made(&elsewhere);
    until("the other pane to be there", || directory(&elsewhere).as_deref() == Some("/usr"), ());

    let tab = SplitPane { new_tab: true, ..split("p1", "user.home", None) };
    assert_eq!(directory(&made(&tab)), directory("p1"));
}
