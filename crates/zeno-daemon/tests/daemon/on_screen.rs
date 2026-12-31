//! Which panes a window shows, as each app tells its daemon and the lists in the panes hear of it.
//! `test.on_screen` shows everything its list was told.

use proto::Outcome;
use proto::pane_request::Create;
use proto::request::Service;
use proto::session_request::Request;

use crate::core_actions::app;
use crate::pane_types::TYPES;
use crate::support::*;

fn shows(panes: &[&str]) -> Service {
    let panes = panes.iter().map(ToString::to_string).collect();
    session(Request::PanesOnScreen(proto::PanesOnScreen { panes }))
}

#[test]
fn a_list_hears_whether_some_app_shows_its_pane() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let typed =
        Create { r#type: Some("test.on_screen".to_string()), ..create("list", in_new_tab("t1")) };
    make(&mut control, typed);
    let mut told = |told: &str| until_text(&mut control, "list", &format!("told [{told}]"));
    told("false");

    let mut first = app(&daemon, true);
    told("false, true");
    assert_eq!(first.ask(shows(&["another"])).outcome(), Outcome::Done);
    told("false, true, false");

    let mut second = app(&daemon, false);
    told("false, true, false, true");
    assert_eq!(first.ask(shows(&["another", "list"])).outcome(), Outcome::Done);
    assert_eq!(second.ask(shows(&[])).outcome(), Outcome::Done);
    assert_eq!(first.ask(shows(&[])).outcome(), Outcome::Done);
    told("false, true, false, true, false");
    assert_eq!(second.ask(shows(&["list"])).outcome(), Outcome::Done);
    told("false, true, false, true, false, true");
    drop(second);
    told("false, true, false, true, false, true, false");
}

#[test]
fn only_an_app_says_what_is_on_screen() {
    let daemon = Daemon::start_built();
    let refused = daemon.connect().ask(shows(&["list"]));
    assert_eq!(refused.outcome(), Outcome::Refused);
    let why = &refused.answer.reason;
    assert!(why.contains("runs_core_actions"), "{why}");
}
