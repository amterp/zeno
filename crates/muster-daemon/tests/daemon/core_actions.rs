//! A program's `core.` actions, which the daemon hands to a Muster app attached to it and answers
//! with what its window did (`docs/contracts.md`, section 5.11). The app here is a control
//! connection playing one, so each ending a window can give is chosen by the test.

use std::thread::{self, JoinHandle};
use std::time::Duration;

use muster_harness::PATIENCE;
use proto::CoreActionEnding as Ending;

use crate::support::*;

/// Long enough for a hand-off that is coming to arrive; a test reads this long only to see that
/// nothing does.
const NOTHING_CAME: Duration = Duration::from_millis(300);

fn run(action: &str, pane: Option<&str>) -> api::request::Request {
    api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
            action: action.to_string(),
            args_json: String::new(),
            pane: pane.map(str::to_owned),
            caller_pane: None,
        })),
    })
}

/// A program asking on a connection of its own, which waits for the answer on another thread
/// while the test plays the app.
pub(crate) fn asking(daemon: &Daemon, action: &str, pane: Option<&str>) -> JoinHandle<ApiAsked> {
    let mut program = daemon.api();
    let request = run(action, pane);
    thread::spawn(move || program.ask(request))
}

/// A Muster app subscribed as running core actions, on the daemon's machine or over ssh.
pub(crate) fn app(daemon: &Daemon, attends: bool) -> Control {
    let mut app = daemon.connect();
    let subscribed = app.ask(running_core_actions_request(attends));
    assert_eq!(subscribed.outcome(), proto::Outcome::Done, "{:?}", subscribed.answer);
    app
}

pub(crate) fn handed(app: &mut Control) -> proto::RunCoreAction {
    app.next_core_action(PATIENCE).expect("the daemon handed the app the program's core action")
}

pub(crate) fn answer(app: &mut Control, asked: u64, ending: Ending, reason: &str, stdout: &str) {
    let taken = app.ask(core_action_ran(asked, ending, reason, stdout));
    assert_eq!(taken.outcome(), proto::Outcome::Done, "{:?}", taken.answer);
}

fn daemon_with_pane(pane: &str) -> Daemon {
    let daemon = Daemon::start_held();
    make(&mut daemon.connect(), create(pane, in_new_tab("t1")));
    daemon
}

#[test]
fn a_window_runs_a_programs_core_action_and_the_program_hears_what_it_did() {
    let daemon = daemon_with_pane("acted");
    let mut app = app(&daemon, true);

    let program = asking(&daemon, "core.split_right", Some("acted"));
    let ask = handed(&mut app);
    assert_eq!((ask.action.as_str(), ask.pane.as_deref()), ("core.split_right", Some("acted")));
    answer(&mut app, ask.asked, Ending::Ran, "", "split");

    let ran = program.join().unwrap();
    assert_eq!(ran.outcome(), api::Outcome::Done, "{:?}", ran.answer);
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = &ran.answer.detail else {
        panic!("no outcome: {:?}", ran.answer);
    };
    assert_eq!((outcome.stdout.as_str(), outcome.exit), ("split", 0));
}

#[test]
fn what_a_window_refuses_or_cannot_say_reaches_the_program() {
    let daemon = daemon_with_pane("acted");
    let mut app = app(&daemon, true);
    for (ending, outcome, refusal) in [
        (Ending::Refused, api::Outcome::Refused, api::Refusal::Unspecified),
        (Ending::NoWindow, api::Outcome::Refused, api::Refusal::NeedsWindow),
        (Ending::Unanswered, api::Outcome::Unknown, api::Refusal::Unspecified),
    ] {
        let program = asking(&daemon, "core.zoom", Some("acted"));
        let ask = handed(&mut app);
        answer(&mut app, ask.asked, ending, "the window's own words", "");
        let ended = program.join().unwrap();
        assert_eq!((ended.outcome(), ended.refusal()), (outcome, refusal), "{ending:?}");
        assert_eq!(ended.answer.reason, "the window's own words", "{ending:?}");
    }
}

#[test]
fn a_program_is_refused_what_no_window_can_run_for_it() {
    let daemon = daemon_with_pane("acted");
    let mut program = daemon.api();

    let alone = program.ask(run("core.split_right", Some("acted")));
    assert_eq!(
        (alone.outcome(), alone.refusal()),
        (api::Outcome::Refused, api::Refusal::NeedsWindow),
        "no app is attached: {:?}",
        alone.answer
    );

    let mut app = app(&daemon, true);
    for (action, pane, refusal) in [
        // Opens a field for the person to type the name in.
        ("core.rename_pane", Some("acted"), api::Refusal::NeedsWindow),
        // Would fall to whichever pane the person has in front of them.
        ("core.split_right", None, api::Refusal::Invalid),
        ("core.close_pane", Some(""), api::Refusal::Invalid),
    ] {
        let refused = program.ask(run(action, pane));
        assert_eq!(
            (refused.outcome(), refused.refusal()),
            (api::Outcome::Refused, refusal),
            "{action}: {:?}",
            refused.answer
        );
    }
    assert!(app.next_core_action(NOTHING_CAME).is_none(), "a refused action reached the app");
}

/// Two programs asking at once are each answered with the ending of their own action, whatever
/// order the window finishes them in.
#[test]
fn two_asks_at_once_are_each_answered_with_their_own_ending() {
    let daemon = daemon_with_pane("acted");
    let mut app = app(&daemon, true);

    let right = asking(&daemon, "core.split_right", Some("acted"));
    let down = asking(&daemon, "core.split_down", Some("acted"));
    let (first, second) = (handed(&mut app), handed(&mut app));
    assert_ne!(first.asked, second.asked);
    for ask in [&second, &first] {
        answer(&mut app, ask.asked, Ending::Ran, "", &ask.action);
    }

    for (program, action) in [(right, "core.split_right"), (down, "core.split_down")] {
        let ran = program.join().unwrap();
        let Some(api::answer::Detail::PluginActionOutcome(outcome)) = &ran.answer.detail else {
            panic!("{action}: no outcome: {:?}", ran.answer);
        };
        assert_eq!(outcome.stdout, action);
    }
}

/// A window that never answers leaves the program UNKNOWN once the wait runs out, and its late
/// answer is taken without effect.
#[test]
fn a_window_silent_past_the_wait_leaves_the_program_unknown_and_its_late_answer_is_dropped() {
    const WAIT: Duration = Duration::from_secs(10);
    let daemon = daemon_with_pane("acted");
    let mut app = app(&daemon, true);

    let program = asking(&daemon, "core.zoom", Some("acted"));
    let ask = handed(&mut app);
    daemon.advance(WAIT.saturating_sub(Duration::from_secs(1)));
    answer(&mut app, ask.asked, Ending::Ran, "", "in time");
    assert_eq!(program.join().unwrap().outcome(), api::Outcome::Done);

    let program = asking(&daemon, "core.zoom", Some("acted"));
    let ask = handed(&mut app);
    daemon.advance(WAIT);
    let ended = program.join().unwrap();
    assert_eq!(ended.outcome(), api::Outcome::Unknown, "{:?}", ended.answer);
    assert!(ended.answer.reason.contains("may have run"), "{}", ended.answer.reason);

    answer(&mut app, ask.asked, Ending::Ran, "", "late");
}

#[test]
fn a_window_that_goes_before_answering_leaves_the_program_unknown() {
    let daemon = daemon_with_pane("acted");
    let mut app = app(&daemon, true);

    let program = asking(&daemon, "core.zoom", Some("acted"));
    handed(&mut app);
    drop(app);

    let ended = program.join().unwrap();
    assert_eq!(ended.outcome(), api::Outcome::Unknown, "{:?}", ended.answer);
    assert!(ended.answer.reason.contains("closed its connection"), "{}", ended.answer.reason);
}

/// The app on the daemon's own machine runs the action before one attached over ssh, and only
/// the app it was handed to may say what came of it.
#[test]
fn the_app_on_this_machine_runs_it_and_only_it_may_answer() {
    let daemon = daemon_with_pane("acted");
    let mut here = app(&daemon, true);
    let mut over_ssh = app(&daemon, false);

    let program = asking(&daemon, "core.zoom", Some("acted"));
    let ask = handed(&mut here);
    assert!(over_ssh.next_core_action(NOTHING_CAME).is_none(), "both apps were handed it");

    let stolen = over_ssh.ask(core_action_ran(ask.asked, Ending::Ran, "", "not mine"));
    assert_eq!(stolen.outcome(), proto::Outcome::Refused, "{:?}", stolen.answer);
    answer(&mut here, ask.asked, Ending::Ran, "", "mine");

    let ran = program.join().unwrap();
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = &ran.answer.detail else {
        panic!("no outcome: {:?}", ran.answer);
    };
    assert_eq!(outcome.stdout, "mine");
}
