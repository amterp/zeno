//! What the code of a pane's type asks reaches the window that shows the pane, on either machine.
//! `test.asks` asks when one of its methods is called, and returns the answer.

use std::sync::PoisonError;
use std::thread::{self, JoinHandle};

use zeno::proto::{
    AnswerPluginPrompt, HidePane, PaneQuestion, PluginPrompt, SplitPane, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Daemon, built_daemon, until, until_some};

use crate::ssh_latency::Machines;
use crate::windows::{EVENTS, answer, forget_events, in_window, new_tab_in, note, read_window};

/// A program calling the method of `pane` that asks for a line of text, on a thread of its own.
fn asking(daemon: &Daemon, pane: &str, title: &str) -> JoinHandle<serde_json::Value> {
    let mut program = daemon.api();
    let call = zeno_api::CallPane {
        pane: pane.into(),
        method: "input".into(),
        args: zeno_api::Value::try_from(&serde_json::json!({ "title": title })).ok(),
        wait_ms: 60_000,
        guards: Some(zeno_api::Guards { operation: Some(title.into()), ..Default::default() }),
        ..Default::default()
    };
    thread::spawn(move || {
        let request = Some(zeno_api::pane_request::Request::Call(call));
        let request = zeno_api::request::Request::Pane(zeno_api::PaneRequest { request });
        match program.ask(request).answer.detail {
            Some(zeno_api::answer::Detail::Returned(returned)) => {
                returned.result.unwrap_or_default().into()
            }
            other => panic!("the method did not return: {other:?}"),
        }
    })
}

/// The question titled `title`, and the window it was sent to.
fn question(title: &str) -> (String, PaneQuestion, PluginPrompt) {
    until_some("the question to reach a window", || {
        let events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
        events.iter().find_map(|event| match &event.payload {
            Some(event::Payload::PaneQuestion(asked)) => {
                let prompt = asked.prompt.clone().filter(|prompt| prompt.title == title)?;
                Some((event.window.clone(), asked.clone(), prompt))
            }
            _ => None,
        })
    })
}

fn withdrawn(id: u64) -> bool {
    let events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
    events.iter().any(|event| {
        matches!(&event.payload, Some(event::Payload::PaneQuestionWithdrawn(gone))
            if gone.id == id && gone.daemon_id == "local")
    })
}

fn say(daemon: &str, id: u64, text: &str) -> response::Payload {
    let said = AnswerPluginPrompt {
        daemon_id: daemon.into(),
        id,
        answer: Some(text.into()),
        ..AnswerPluginPrompt::default()
    };
    answer(&in_window("", request::Payload::AnswerPluginPrompt(said))).payload.unwrap()
}

/// The state that `window` gives `pane`, and why when that is a question.
fn state(window: &str, pane: &str) -> (String, Option<String>) {
    let panes = read_window(window).panes;
    let Some(pane) = panes.into_iter().find(|listed| listed.pane_id == pane) else {
        return Default::default();
    };
    let asks = pane.asks.map(|asks| format!("{} asks: {}", asks.r#type, asks.title));
    (pane.state, asks)
}

#[test]
fn a_question_goes_to_the_window_that_shows_its_pane() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    crate::windows::two_windows(&daemon);
    let split =
        SplitPane { side: "right".into(), r#type: "test.asks".into(), ..SplitPane::default() };
    let made = answer(&in_window("window-2", request::Payload::SplitPane(split))).payload;
    let Some(response::Payload::Made(made)) = made else { panic!("{made:?}") };
    let pane = made.pane_id;

    let program = asking(&daemon, &pane, "What name?");
    let (window, asked, prompt) = question("What name?");
    assert_eq!(window, "window-2");
    assert_eq!((&asked.pane_id, asked.in_quick_terminal), (&pane, false));
    assert_eq!((prompt.daemon_id.as_str(), prompt.plugin.as_str()), ("local", "test"));
    let blocked = ("blocked".to_string(), Some("test.asks asks: What name?".to_string()));
    let now = || state("window-2", &pane);
    until("the pane to be shown blocked", || now() == blocked, || format!("{:?}", now()));
    assert!(matches!(say("local", prompt.id, "Ada"), response::Payload::Ok(_)));
    assert_eq!(program.join().unwrap(), "Ada");
    until("the pane to be itself again", || now().0 != "blocked", || format!("{:?}", now()));
    assert_eq!(now().1, None);

    // A tab that is not in front is still the window's, which keeps the question for it.
    new_tab_in("window-2");
    let program = asking(&daemon, &pane, "Behind?");
    let (window, _, prompt) = question("Behind?");
    assert_eq!(window, "window-2");
    say("local", prompt.id, "yes");
    assert_eq!(program.join().unwrap(), "yes");
    let late = say("local", prompt.id, "again");
    assert!(matches!(late, response::Payload::PluginAnswerUndelivered(_)), "{late:?}");

    // One in a hidden tab is in no window.
    let hide = HidePane { pane_id: pane.clone(), ..HidePane::default() };
    assert_ok(&answer(&in_window("window-2", request::Payload::HidePane(hide))));
    assert_eq!(asking(&daemon, &pane, "Anyone?").join().unwrap(), "no window");
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn a_question_whose_pane_closes_is_withdrawn_from_the_window() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    crate::windows::two_windows(&daemon);
    let split =
        SplitPane { side: "right".into(), r#type: "test.asks".into(), ..SplitPane::default() };
    let made = answer(&in_window("window-1", request::Payload::SplitPane(split))).payload;
    let Some(response::Payload::Made(made)) = made else { panic!("{made:?}") };
    let mut program = daemon.api();
    let call = zeno_api::CallPane {
        pane: made.pane_id.clone(),
        method: "confirm".into(),
        args: zeno_api::Value::try_from(&serde_json::json!({ "title": "Go on?" })).ok(),
        guards: Some(zeno_api::Guards { operation: Some("go".into()), ..Default::default() }),
        ..Default::default()
    };
    let request = Some(zeno_api::pane_request::Request::Call(call));
    program.send(zeno_api::request::Request::Pane(zeno_api::PaneRequest { request }));
    let (window, _, prompt) = question("Go on?");
    assert_eq!(window, "window-1");
    let close = zeno_harness::requests::close_request(&made.pane_id);
    daemon.connect().ask(close);
    until("the question to be withdrawn", || withdrawn(prompt.id), ());
    zeno::ffi::zeno_set_event_callback(None);
}

/// The window is attached to both machines' daemons, and an answer goes to the one that asked.
#[test]
fn a_pane_on_an_ssh_machine_asks_in_the_window_too() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    let only_window = format!("pid-{}", std::process::id());
    forget_events();
    zeno::ffi::zeno_set_event_callback(Some(note));
    let typed = zeno_daemon_proto::pane_request::Create {
        r#type: Some("test.asks".into()),
        ..create("p2devenv00", in_new_tab("t2devenv00"))
    };
    make(&mut machines.far().connect(), typed);
    until(
        "the window to list the far pane",
        || read_window(&only_window).panes.iter().any(|pane| pane.pane_id == "p2devenv00"),
        (),
    );
    let program = asking(machines.far(), "p2devenv00", "Which branch?");
    let (window, asked, prompt) = question("Which branch?");
    assert_eq!((window.as_str(), asked.pane_id.as_str()), (only_window.as_str(), "p2devenv00"));
    assert_eq!(prompt.daemon_id, "devenv");
    let astray = say("local", prompt.id, "not here");
    assert!(matches!(astray, response::Payload::PluginAnswerUndelivered(_)), "{astray:?}");
    assert!(matches!(say("devenv", prompt.id, "main"), response::Payload::Ok(_)));
    assert_eq!(program.join().unwrap(), "main");
    zeno::ffi::zeno_set_event_callback(None);
}
