//! A plugin action picked in the window, run by a real daemon: the handler is told the focused
//! pane as the caller's, whether or not the action acts on a pane.

use muster::proto::{OpenWindow, Request, Response, RunAction, Startup, request, response};
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until};
use prost::Message;

const MANIFEST: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";
const INIT: &str = r#"
muster.action("whoami", { title = "Who asked" }, function(ctx)
  return { text = ctx.caller_pane and ctx.caller_pane.pane or "nobody" }
end)
"#;

#[test]
fn an_action_that_takes_no_pane_hears_the_focused_pane_as_its_caller() {
    let _turn = muster::testing::fresh_session();
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(muster_harness::built_daemon(), &[("fixture", files)]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));

    // A key's pick: no daemon named, the focused pane given.
    let run = || {
        dispatch(request::Payload::RunAction(RunAction {
            action: "fixture.whoami".to_string(),
            pane: "p1".to_string(),
            ..RunAction::default()
        }))
    };
    until(
        "the action to run and name p1 as its caller",
        || matches!(run().payload, Some(response::Payload::Ok(ok)) if ok.note == "p1"),
        || format!("it answers {:?}", run().payload),
    );
}

fn dispatch(payload: request::Payload) -> Response {
    let reply = muster::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn assert_ok(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the core refused: {}", failure.reason);
    }
}
