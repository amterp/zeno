//! What the code of a pane's type asks the person (`docs/pane-types.md`, section 4.3). The app is
//! a control connection playing one, which says whether it shows the pane. `test.asks` asks when
//! one of its methods is called, and returns the answer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use proto::control_message::Message;
use proto::session_request::Request;
use zeno_harness::PATIENCE;

use crate::core_actions::app;
use crate::pane_calls::{call, called, typed};
use crate::pane_types::{FAULT, TYPES, restart_type, taken_over_with};
use crate::persistence::record;
use crate::plugins::{answer_prompt, confirm_prompt};
use crate::support::*;

/// A test reads this long only to see that nothing comes.
const NOTHING_CAME: Duration = Duration::from_millis(300);

pub(crate) type Told = (api::Outcome, serde_json::Value);

/// The code of `pane` asking on behalf of a program, which waits on a thread of its own.
pub(crate) fn asking(daemon: &Daemon, pane: &str, kind: &str, title: &str) -> JoinHandle<Told> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let operation = format!("ask-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let mut program = daemon.api();
    let asked = call(pane, kind, &serde_json::json!({ "title": title }), &operation, 60_000);
    thread::spawn(move || {
        let (outcome, said, _) = called(&mut program, asked);
        (outcome, said)
    })
}

pub(crate) fn said(program: JoinHandle<Told>) -> serde_json::Value {
    let (outcome, said) = program.join().unwrap();
    assert_eq!(outcome, api::Outcome::Done, "{said}");
    said
}

fn offered(app: &mut Control) -> proto::PaneQuestion {
    match app.next_pane_question(PATIENCE) {
        Some(Message::PaneQuestion(question)) => question,
        other => panic!("no question: {other:?}"),
    }
}

pub(crate) fn withdrawn(app: &mut Control, id: u64) {
    match app.next_pane_question(PATIENCE) {
        Some(Message::PaneQuestionWithdrawn(gone)) => assert_eq!(gone.id, id),
        other => panic!("the question was not withdrawn: {other:?}"),
    }
}

fn nothing_came(app: &mut Control) {
    let came = app.next_pane_question(NOTHING_CAME);
    assert!(came.is_none(), "{came:?}");
}

fn take(app: &mut Control, id: u64, shown: bool) -> proto::Outcome {
    let taken = proto::PaneQuestionTaken { id, shown };
    app.ask(session(Request::PaneQuestionTaken(taken))).outcome()
}

/// The next question sent to `app`, which it says it shows.
pub(crate) fn shown(app: &mut Control) -> proto::PluginPrompt {
    let prompt = offered(app).prompt.unwrap();
    assert_eq!(take(app, prompt.id, true), proto::Outcome::Done);
    prompt
}

/// What the record of `pane` says its type asks.
fn asks(daemon: &Daemon, pane: &str) -> Option<String> {
    let snapshot = snapshot(&mut daemon.connect());
    let asks = record(&snapshot, pane).asks.clone()?;
    assert_eq!(asks.r#type, "test.asks");
    Some(asks.title)
}

fn daemon_with_pane(environment: &[(&str, &str)]) -> Daemon {
    let daemon = daemon_with(environment);
    make(&mut daemon.connect(), typed("asks", "test.asks"));
    daemon
}

#[test]
fn a_window_that_shows_the_pane_answers_what_its_code_asks() {
    let daemon = daemon_with_pane(&[TYPES]);
    let mut app = app(&daemon, true);
    for (kind, title, answer, returned) in [
        ("pick", "Which color?", Some("red"), serde_json::json!("red")),
        ("input", "What name?", Some("Ada"), serde_json::json!("Ada")),
        ("confirm", "Go on?", Some(""), serde_json::json!(true)),
        ("input", "What name?", None, serde_json::json!("nothing")),
    ] {
        let program = asking(&daemon, "asks", kind, title);
        let question = offered(&mut app);
        assert_eq!(question.pane, "asks");
        let prompt = question.prompt.unwrap();
        assert_eq!((prompt.title.as_str(), prompt.plugin.as_str()), (title, "test"));
        assert_eq!(asks(&daemon, "asks"), None, "no window has it yet");
        assert_eq!(take(&mut app, prompt.id, true), proto::Outcome::Done);
        assert_eq!(asks(&daemon, "asks").as_deref(), Some(title));

        let answer = match (kind, answer) {
            ("confirm", Some(typed)) => confirm_prompt(prompt.id, typed),
            (_, answer) => answer_prompt(prompt.id, answer),
        };
        let taken = app.ask(answer);
        assert_eq!(taken.outcome(), proto::Outcome::Done, "{:?}", taken.answer);
        assert_eq!(said(program), returned);
        assert_eq!(asks(&daemon, "asks"), None);
    }
}

#[test]
fn an_app_that_does_not_show_the_pane_passes_the_question_on() {
    let daemon = daemon_with_pane(&[TYPES]);
    assert_eq!(said(asking(&daemon, "asks", "input", "Anyone?")), "no window");

    // One too old to show it is not asked.
    let mut old = Control::connect_at_minor(daemon.socket_path(), 31);
    expect(&mut old, running_core_actions_request(true), proto::Outcome::Done);
    assert_eq!(said(asking(&daemon, "asks", "input", "Anyone?")), "no window");
    nothing_came(&mut old);

    let mut over_ssh = app(&daemon, false);
    let mut here = app(&daemon, true);
    let program = asking(&daemon, "asks", "input", "Where?");
    let id = offered(&mut here).prompt.unwrap().id;
    nothing_came(&mut over_ssh);
    assert_eq!(take(&mut over_ssh, id, true), proto::Outcome::Refused, "it was not sent this");
    take(&mut here, id, false);
    assert_eq!(shown(&mut over_ssh).id, id);
    let stolen = here.ask(answer_prompt(id, Some("not mine")));
    assert_eq!(stolen.outcome(), proto::Outcome::Refused, "{:?}", stolen.answer);
    expect(&mut over_ssh, answer_prompt(id, Some("there")), proto::Outcome::Done);
    assert_eq!(said(program), "there");

    let program = asking(&daemon, "asks", "input", "Nowhere?");
    for app in [&mut here, &mut over_ssh] {
        let id = offered(app).prompt.unwrap().id;
        take(app, id, false);
    }
    assert_eq!(said(program), "no window");
}

#[test]
fn an_app_that_goes_ends_what_it_showed_and_not_what_it_had_yet_to_take() {
    let daemon = daemon_with_pane(&[TYPES]);
    let mut staying = app(&daemon, false);
    let mut going = app(&daemon, true);
    let showing = asking(&daemon, "asks", "input", "First?");
    shown(&mut going);
    let offering = asking(&daemon, "asks", "input", "Second?");
    let second = offered(&mut going).prompt.unwrap().id;
    drop(going);

    assert_eq!(said(showing), "nothing");
    assert_eq!(shown(&mut staying).id, second);
    assert_eq!(asks(&daemon, "asks").as_deref(), Some("Second?"));
    expect(&mut staying, answer_prompt(second, Some("here")), proto::Outcome::Done);
    assert_eq!(said(offering), "here");
}

/// A pane says the question it asked first, and the next one once that has its answer.
#[test]
fn two_questions_of_one_pane_each_have_their_own_answer() {
    let daemon = daemon_with_pane(&[TYPES]);
    let mut app = app(&daemon, true);
    let first = asking(&daemon, "asks", "input", "First?");
    let first_id = shown(&mut app).id;
    let second = asking(&daemon, "asks", "input", "Second?");
    let second_id = shown(&mut app).id;
    assert_eq!(asks(&daemon, "asks").as_deref(), Some("First?"));
    expect(&mut app, answer_prompt(first_id, Some("one")), proto::Outcome::Done);
    assert_eq!(asks(&daemon, "asks").as_deref(), Some("Second?"));
    expect(&mut app, answer_prompt(second_id, Some("two")), proto::Outcome::Done);
    assert_eq!((said(first), said(second)), ("one".into(), "two".into()));
}

/// Whatever ends the code's wait takes the question from the window, and an answer that was on its
/// way then changes nothing.
#[test]
fn a_question_goes_with_the_code_that_asked_it() {
    let mut daemon = daemon_with_pane(&[TYPES]);
    let mut app = app(&daemon, true);
    let mut control = daemon.connect();

    let program = asking(&daemon, "asks", "input", "Restarted?");
    let id = shown(&mut app).id;
    restart_type(&mut control, "asks", false, proto::Outcome::Done);
    withdrawn(&mut app, id);
    assert_eq!(program.join().unwrap().0, api::Outcome::Unknown);
    assert_eq!(asks(&daemon, "asks"), None);
    expect(&mut app, answer_prompt(id, Some("late")), proto::Outcome::Refused);
    assert_eq!(take(&mut app, id, true), proto::Outcome::Done);
    assert_eq!(asks(&daemon, "asks"), None);

    let question = serde_json::json!({ "title": "Canceled?" });
    let mut client = daemon.api();
    called(&mut client, call("asks", "input", &question, "canceled", 1));
    let id = shown(&mut app).id;
    client.ask(crate::verbs::cancel("canceled"));
    withdrawn(&mut app, id);
    assert_eq!(asks(&daemon, "asks"), None);

    // A handoff refused before it stops anything leaves the question where it is.
    let program = asking(&daemon, "asks", "input", "Handed over?");
    let id = shown(&mut app).id;
    let refused = taken_over_with(&mut daemon, &format!("{FAULT}=refuse"));
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{refused:?}");
    assert_eq!(asks(&daemon, "asks").as_deref(), Some("Handed over?"));
    let failed = taken_over_with(&mut daemon, &format!("{FAULT}=exit-before-ready"));
    assert_eq!(failed.outcome(), proto::Outcome::Refused, "{failed:?}");
    withdrawn(&mut app, id);
    assert_eq!(program.join().unwrap().0, api::Outcome::Unknown);

    let program = asking(&daemon, "asks", "input", "Closed?");
    let id = shown(&mut app).id;
    expect(&mut control, close_request("asks"), proto::Outcome::Done);
    withdrawn(&mut app, id);
    assert_eq!(program.join().unwrap().0, api::Outcome::Unknown);
}

#[test]
fn a_daemon_that_takes_over_shows_no_question_of_the_one_before() {
    let mut daemon = daemon_with_pane(&[TYPES]);
    let mut app = app(&daemon, true);
    let program = asking(&daemon, "asks", "input", "Handed over?");
    let id = shown(&mut app).id;
    let replaced = taken_over_with(&mut daemon, "");
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    withdrawn(&mut app, id);
    // The daemon it asked is gone, so how the call ended is for its operation to say.
    drop(program);
    assert_eq!(asks(&daemon, "asks"), None);
}
