//! A plugin action picked in the window, run by a real daemon: the handler is told the focused
//! pane as the caller's, whether or not the action acts on a pane, and what it asks the person
//! comes back to the window, which answers it.

use muster::proto::{
    AnswerPluginPrompt, CloseWindow, OpenWindow, PluginPrompt, Request, Response, RunAction,
    SearchPluginPrompt, Startup, plugin_prompt, request, response,
};
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until};
use prost::Message;

const MANIFEST: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";
const INIT: &str = r#"
muster.action("whoami", { title = "Who asked" }, function(ctx)
  return { text = ctx.caller_pane and ctx.caller_pane.pane or "nobody" }
end)
muster.action("ask", { title = "Ask", interactive = true }, function()
  local color = ui.pick{ title = "Which color?", options = { "red", "green" } }
  local name = ui.input{ title = "Name it", placeholder = "a name" }
  return (color or "none") .. " " .. (name or "none")
end)
"#;

#[test]
fn an_action_that_takes_no_pane_hears_the_focused_pane_as_its_caller() {
    let _turn = muster::testing::fresh_session();
    let _daemon = window_with_the_plugin();
}

#[test]
fn a_question_comes_back_to_the_window_and_each_answer_brings_what_follows_it() {
    let _turn = muster::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    let pick = question(run("fixture.ask"));
    assert_eq!((pick.plugin.as_str(), pick.title.as_str()), ("fixture", "Which color?"));
    let Some(plugin_prompt::Asks::Pick(offered)) = &pick.asks else {
        panic!("a pick asked {:?}", pick.asks);
    };
    assert_eq!(offered.options, ["red", "green"]);
    let narrowed = dispatch(request::Payload::SearchPluginPrompt(SearchPluginPrompt {
        query: "gre".to_string(),
        options: offered.options.clone(),
    }));
    assert!(
        matches!(&narrowed.payload, Some(response::Payload::PluginPromptMatches(matches))
            if matches.options == [1]),
        "{narrowed:?}"
    );

    let input = question(answer(&pick, Some("green")));
    assert_eq!(input.title, "Name it");
    let Some(plugin_prompt::Asks::Input(asked)) = &input.asks else {
        panic!("an input asked {:?}", input.asks);
    };
    assert_eq!(asked.placeholder, "a name");
    assert_eq!(note(answer(&input, Some("otter"))), "green otter");

    // Dismissed, each in its turn.
    let pick = question(run("fixture.ask"));
    let input = question(answer(&pick, None));
    assert_eq!(note(answer(&input, None)), "none none");

    let again = answer(&input, Some("late"));
    assert!(reason(&again).contains("that question is not open"), "{again:?}");
}

#[test]
fn a_window_that_has_closed_still_ends_the_question_it_showed() {
    let _turn = muster::testing::fresh_session();
    let daemon = window_with_the_plugin();
    let second = "window-2";
    let opened = dispatch(request::Payload::OpenWindow(OpenWindow {
        state_path: daemon.root().join("windows/window-2.toml").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }));
    assert!(
        matches!(&opened.payload, Some(response::Payload::Opened(opened)) if opened.window == second),
        "{opened:?}"
    );

    let pick = question(dispatch_for(second, run_request("fixture.ask")));
    assert_ok(&dispatch_for(second, request::Payload::CloseWindow(CloseWindow {})));
    let ended = dispatch_for(
        second,
        request::Payload::AnswerPluginPrompt(AnswerPluginPrompt {
            window_closed: true,
            ..answer_to(&pick, None)
        }),
    );
    // The handler went on to its second question, which it can ask nobody.
    assert!(reason(&ended).contains("only an action run from a window"), "{ended:?}");
}

#[test]
fn a_program_on_the_command_socket_runs_an_action_and_answers_no_question() {
    let _turn = muster::testing::fresh_session();
    let daemon = window_with_the_plugin();
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    until(
        "p2 to appear in the window",
        || {
            let reply = from_socket_as("p2", run_request("fixture.whoami"));
            matches!(&reply.payload, Some(response::Payload::Ok(ok)) if ok.note == "p2")
        },
        || format!("it answers {:?}", from_socket_as("p2", run_request("fixture.whoami")).payload),
    );

    // Without from_pane, a socket caller sits in no pane even when targeting p1.
    assert_eq!(note(from_socket(run_request("fixture.whoami"))), "nobody");
    // With from_pane = p2 and target pane = p1, ctx.caller_pane is p2, not p1.
    assert_eq!(note(from_socket_as("p2", run_request("fixture.whoami"))), "p2");
    // With from_pane = p2 and no target pane, ctx.caller_pane is still p2.
    let no_target = request::Payload::RunAction(RunAction {
        action: "fixture.whoami".to_string(),
        ..RunAction::default()
    });
    assert_eq!(note(from_socket_as("p2", no_target)), "p2");

    let asking = from_socket(run_request("fixture.ask"));
    assert!(reason(&asking).contains("needs_window"), "{asking:?}");

    let pick = question(run("fixture.ask"));
    let refused = from_socket(request::Payload::AnswerPluginPrompt(answer_to(&pick, Some("red"))));
    assert!(reason(&refused).contains("answers it in the window"), "{refused:?}");
    question(answer(&pick, Some("red")));
}

/// A window on a daemon that runs the plugin, its keyboard on `p1`, once the plugin's actions
/// have reached it.
fn window_with_the_plugin() -> Daemon {
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(muster_harness::built_daemon(), &[("fixture", files)]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the action to run and name p1 as its caller",
        || matches!(run("fixture.whoami").payload, Some(response::Payload::Ok(ok)) if ok.note == "p1"),
        || format!("it answers {:?}", run("fixture.whoami").payload),
    );
    daemon
}

/// A key's pick: no daemon named, the focused pane given.
fn run_request(action: &str) -> request::Payload {
    request::Payload::RunAction(RunAction {
        action: action.to_string(),
        pane: "p1".to_string(),
        ..RunAction::default()
    })
}

fn run(action: &str) -> Response {
    dispatch(run_request(action))
}

fn answer_to(prompt: &PluginPrompt, answer: Option<&str>) -> AnswerPluginPrompt {
    AnswerPluginPrompt {
        daemon_id: prompt.daemon_id.clone(),
        id: prompt.id,
        answer: answer.map(str::to_string),
        window_closed: false,
    }
}

fn answer(prompt: &PluginPrompt, answer: Option<&str>) -> Response {
    dispatch(request::Payload::AnswerPluginPrompt(answer_to(prompt, answer)))
}

fn question(response: Response) -> PluginPrompt {
    match response.payload {
        Some(response::Payload::PluginPrompt(prompt)) => prompt,
        other => panic!("no question: {other:?}"),
    }
}

fn note(response: Response) -> String {
    match response.payload {
        Some(response::Payload::Ok(ok)) => ok.note,
        other => panic!("no outcome: {other:?}"),
    }
}

fn reason(response: &Response) -> &str {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => &failure.reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn dispatch(payload: request::Payload) -> Response {
    decoded(&muster::dispatch(&Request::new(payload).encode_to_vec()))
}

fn dispatch_for(window: &str, payload: request::Payload) -> Response {
    decoded(&muster::dispatch(&Request::new(payload).for_window(window).encode_to_vec()))
}

fn from_socket(payload: request::Payload) -> Response {
    decoded(&muster::dispatch_from_socket(&Request::new(payload).encode_to_vec()))
}

fn from_socket_as(from_pane: &str, payload: request::Payload) -> Response {
    let mut request = Request::new(payload);
    request.from_pane = from_pane.to_string();
    decoded(&muster::dispatch_from_socket(&request.encode_to_vec()))
}

fn decoded(reply: &[u8]) -> Response {
    Response::decode(reply).expect("the core answers with a response this build knows")
}

fn assert_ok(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the core refused: {}", failure.reason);
    }
}
