//! What a canvas's page asks for through `window.zeno`, carried to a real daemon: a post kept
//! as the canvas's, a plugin's action run with the canvas as its caller, and every call a page
//! is refused. A page is a document a model wrote, so each refusal here is a boundary.

use prost::Message;
use serde_json::{Value, json};
use zeno::proto::{
    AnswerPluginPrompt, CanvasBridgeCall, CanvasDocument, CanvasKind, CanvasPage, CanvasRendered,
    Made, OpenCanvas, OpenWindow, PluginPrompt, ReloadConfig, Request, Response, RunAction,
    Startup, canvas_bridge_call, open_canvas, request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::{close_request, create, expect, in_new_tab, make};
use zeno_harness::{Daemon, until};

const MANIFEST: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
const INIT: &str = r#"
local function said(ctx)
  return { json = {
    caller = ctx.caller,
    interactive = ctx.interactive,
    pane = ctx.pane and ctx.pane.pane or zeno.null,
    caller_pane = ctx.caller_pane and ctx.caller_pane.pane or zeno.null,
    args = ctx.args,
  } }
end
zeno.action("who", {
  title = "Who asked", pane = "optional", args = { word = { type = "string" } },
}, said)
zeno.action("terminal", { title = "Needs a terminal", pane = "required" }, said)
zeno.action("apart", { title = "Takes no pane" }, said)
zeno.action("ask", { title = "Ask", interactive = true }, function()
  local color = ui.pick{ title = "Which color?", options = { "red", "green" } }
  local name = ui.input{ title = "Name it", placeholder = "a name" }
  return { text = (color or "none") .. " " .. (name or "none"), json = { color = color } }
end)
"#;

/// A window on a daemon that runs the plugin, with the terminal `p1` and an HTML canvas `p1`
/// opened beside it.
struct Bench {
    daemon: Daemon,
    config: std::path::PathBuf,
    base: String,
    canvas: Made,
}

fn bench() -> Bench {
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", files)]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let mut log = crate::workspace::following_log(&daemon);
    let config = daemon.zeno_config();
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    crate::workspace::until_plugins_pushed(&mut log);
    let run = || {
        dispatch(request::Payload::RunAction(RunAction {
            action: "fixture.apart".into(),
            pane: "p1".into(),
            ..RunAction::default()
        }))
    };
    until(
        "the plugin's actions to reach the window",
        || matches!(run().payload, Some(response::Payload::Ok(_))),
        || format!("it answers {:?}", run().payload),
    );
    let canvas = open_from("p1", CanvasKind::Html);
    let base = std::fs::read_to_string(&config).unwrap();
    Bench { daemon, config, base, canvas }
}

impl Bench {
    /// Saves `canvas_policy` as `mode` and has the window read it.
    fn set_policy(&self, mode: &str) {
        std::fs::write(&self.config, format!("canvas_policy = \"{mode}\"\n{}", self.base)).unwrap();
        assert_ok(&dispatch(request::Payload::ReloadConfig(ReloadConfig::default())));
    }
}

/// Opens a canvas of `kind` beside `p1`, as `opener` when it names a pane and as the person
/// otherwise, and waits for the window to hold it.
fn open_from(opener: &str, kind: CanvasKind) -> Made {
    open_on(opener, "", kind)
}

fn open_on(opener: &str, daemon: &str, kind: CanvasKind) -> Made {
    let mut request = Request::new(request::Payload::OpenCanvas(OpenCanvas {
        placement: Some(open_canvas::Placement::Beside(open_canvas::Beside {
            pane_id: "p1".into(),
            new_pane_daemon_id: daemon.into(),
            side: "right".into(),
            ratio: 0.5,
            ..open_canvas::Beside::default()
        })),
        document: Some(CanvasDocument {
            kind: kind.into(),
            body: if kind == CanvasKind::Url {
                b"https://example.com/form".to_vec()
            } else {
                b"<button>Send</button>".to_vec()
            },
            title: "Form".into(),
            ..CanvasDocument::default()
        }),
        ..OpenCanvas::default()
    }));
    request.from_pane = opener.into();
    let answered = decoded(&zeno::dispatch(&request.encode_to_vec()));
    let Some(response::Payload::Made(made)) = answered.payload else {
        panic!("open returned {answered:?}")
    };
    let daemon = if daemon.is_empty() { "local" } else { daemon };
    until(
        "the window to hold the canvas",
        || {
            let page = dispatch(request::Payload::CanvasPage(CanvasPage {
                pane_id: made.pane_id.clone(),
                daemon_id: daemon.into(),
            }));
            matches!(page.payload, Some(response::Payload::CanvasRendered(_)))
        },
        || "the canvas never reached the window".into(),
    );
    made
}

fn call(canvas: &str, call: canvas_bridge_call::Call) -> request::Payload {
    request::Payload::CanvasBridgeCall(CanvasBridgeCall {
        daemon_id: "local".into(),
        pane_id: canvas.into(),
        call: Some(call),
    })
}

fn post(canvas: &str, body: &str, group: Option<&str>, delivery: Option<&str>) -> request::Payload {
    call(
        canvas,
        canvas_bridge_call::Call::Post(canvas_bridge_call::Post {
            body: body.into(),
            group: group.map(str::to_string),
            delivery: delivery.map(str::to_string),
        }),
    )
}

fn action(canvas: &str, action: &str, pane: Option<&str>, args_json: &str) -> request::Payload {
    call(
        canvas,
        canvas_bridge_call::Call::Action(canvas_bridge_call::Action {
            action: action.into(),
            args_json: args_json.into(),
            pane: pane.map(str::to_string),
        }),
    )
}

fn acting(canvas: &str, id: &str, pane: Option<&str>, args_json: &str) -> Response {
    dispatch(action(canvas, id, pane, args_json))
}

/// What the action's handler returned as data.
fn result(response: Response) -> Value {
    match response.payload {
        Some(response::Payload::Ok(ok)) => {
            serde_json::from_str(ok.result_json.as_deref().expect("the handler returned data"))
                .unwrap()
        }
        other => panic!("no outcome: {other:?}"),
    }
}

fn reason_of(response: &Response) -> String {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => failure.reason.clone(),
        other => panic!("not refused: {other:?}"),
    }
}

fn refused(payload: request::Payload) -> String {
    reason_of(&dispatch(payload))
}

fn question(response: Response) -> PluginPrompt {
    match response.payload {
        Some(response::Payload::PluginPrompt(prompt)) => prompt,
        other => panic!("no question: {other:?}"),
    }
}

fn answer(prompt: &PluginPrompt, answer: &str) -> Response {
    dispatch(request::Payload::AnswerPluginPrompt(AnswerPluginPrompt {
        daemon_id: prompt.daemon_id.clone(),
        id: prompt.id,
        answer: Some(answer.into()),
        ..AnswerPluginPrompt::default()
    }))
}

fn page(canvas: &str) -> CanvasRendered {
    let answered = dispatch(request::Payload::CanvasPage(CanvasPage {
        pane_id: canvas.into(),
        daemon_id: "local".into(),
    }));
    match answered.payload {
        Some(response::Payload::CanvasRendered(rendered)) => rendered,
        other => panic!("page returned {other:?}"),
    }
}

fn dispatch(payload: request::Payload) -> Response {
    decoded(&zeno::dispatch(&Request::new(payload).encode_to_vec()))
}

fn from_socket(payload: request::Payload) -> Response {
    decoded(&zeno::dispatch_from_socket(&Request::new(payload).encode_to_vec()))
}

fn decoded(reply: &[u8]) -> Response {
    Response::decode(reply).expect("the core answers with a response this build knows")
}

/// The posts kept in the group `p1` alone is in, where a canvas it opened posts, as (author,
/// whether a canvas wrote it, body). None when there is no such group yet.
fn kept(daemon: &Daemon) -> Vec<(String, bool, String)> {
    kept_in(daemon, &until_callsign(daemon, "p1"))
}

fn kept_in(daemon: &Daemon, group: &str) -> Vec<(String, bool, String)> {
    use daemon_proto::msg_answer::{Answer, AuthorKind, entry::What};
    use daemon_proto::msg_request::{Caller, Log, Request as Asked};
    let log = daemon_proto::request::Service::Msg(daemon_proto::MsgRequest {
        caller: Some(Caller::default()),
        request: Some(Asked::Log(Log { group: group.into(), ..Log::default() })),
    });
    let asked = daemon.connect().ask(log);
    if asked.outcome() != daemon_proto::Outcome::Done {
        return Vec::new();
    }
    let Some(daemon_proto::answer::Detail::Msg(daemon_proto::MsgAnswer {
        answer: Some(Answer::Entries(entries)),
        ..
    })) = asked.answer.detail
    else {
        panic!("expected entries: {:?}", asked.answer);
    };
    let entries = entries.groups.into_iter().flat_map(|group| group.entries);
    entries
        .filter_map(|entry| match entry.what {
            Some(What::Post(post)) => {
                Some((post.author.clone(), post.author_kind() == AuthorKind::Canvas, post.body))
            }
            _ => None,
        })
        .collect()
}

/// A page's post is kept as its canvas's and reaches the pane that opened the canvas, and the
/// page is told who it is and who opened it.
#[test]
fn a_page_posts_as_its_canvas_to_the_pane_that_opened_it() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let canvas = &bench.canvas;

    let told = page(&canvas.pane_id);
    assert!(told.bridge_enabled);
    let opener = until_callsign(&bench.daemon, "p1");
    assert_eq!((told.callsign.as_str(), told.opener.as_str()), (&*canvas.callsign, &*opener));

    let posted = dispatch(post(&canvas.pane_id, "picked: blue", None, None));
    let Some(response::Payload::CanvasBridgePosted(posted)) = posted.payload else {
        panic!("the post answered {posted:?}")
    };
    assert_eq!((posted.group.as_str(), posted.seq > 0), (opener.as_str(), true));
    assert_eq!(kept(&bench.daemon), [(canvas.pane_id.clone(), true, "picked: blue".to_string())]);
}

#[test]
fn a_runaway_page_shares_one_burst_between_posts_and_actions() {
    use std::time::{Duration, Instant};

    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let canvas = &bench.canvas.pane_id;
    let other = open_from("p1", CanvasKind::Html).pane_id;
    let now = Instant::now();
    zeno::testing::hold_canvas_rate_time(now);
    let post_from = |canvas| post(canvas, "picked: blue", None, None);
    let run = || action(canvas, "fixture.who", None, "");
    let limited = "canvas bridge rate limit exceeded. Try again later.";

    for _ in 0..3 {
        assert_eq!(result(dispatch(run()))["caller"], json!("canvas"));
    }
    for _ in 0..37 {
        assert!(matches!(
            dispatch(post_from(canvas)).payload,
            Some(response::Payload::CanvasBridgePosted(_))
        ));
    }
    for _ in 0..10 {
        assert_eq!(refused(post_from(canvas)), limited);
        assert_eq!(refused(run()), limited);
    }
    assert_eq!(kept(&bench.daemon).len(), 37);
    assert!(matches!(
        dispatch(post_from(&other)).payload,
        Some(response::Payload::CanvasBridgePosted(_))
    ));

    zeno::testing::hold_canvas_rate_time(now + Duration::from_millis(50));
    assert_eq!(result(dispatch(run()))["caller"], json!("canvas"));
    assert_eq!(refused(post_from(canvas)), limited);
    assert_eq!(kept(&bench.daemon).len(), 38);
}

#[test]
fn a_page_reaches_its_opener_on_another_machine() {
    use std::time::{Duration, Instant};

    let _turn = zeno::testing::fresh_session();
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let opener = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", files)]);
    let other = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", files)]);
    make(&mut opener.connect(), create("p1", in_new_tab("t1")));
    let mut logs = [&opener, &other].map(crate::workspace::following_log);
    let mut link = opener.connect();
    link.send(daemon_proto::request::Service::Msg(daemon_proto::MsgRequest {
        caller: Some(daemon_proto::msg_request::Caller::default()),
        request: Some(daemon_proto::msg_request::Request::Peer(daemon_proto::msg_request::Peer {
            name: "devenv".into(),
            socket: other.socket_path().display().to_string(),
        })),
    }));
    let config = opener.zeno_config_naming("local", &[("devenv", &other)]);
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the other daemon to connect",
        || {
            let view = dispatch(request::Payload::ReadWindow(zeno::proto::ReadWindow::default()));
            matches!(view.payload, Some(response::Payload::Window(window))
                if window.daemons.iter().any(|machine|
                    machine.daemon_id == "devenv" && machine.state == "connected"))
        },
        || "the other daemon has not attached".into(),
    );
    logs.iter_mut().for_each(crate::workspace::until_plugins_pushed);
    let canvas = open_on("p1", "devenv", CanvasKind::Html);
    let knows_pane = |daemon: &Daemon, id: &str| {
        daemon
            .api()
            .ask(zeno_harness::subscribe_to(&[zeno_api::Topic::Panes]))
            .snapshot()
            .panes
            .iter()
            .any(|pane| pane.pane == id)
    };
    until(
        "both daemons to read each other's pane records",
        || knows_pane(&opener, &canvas.pane_id) && knows_pane(&other, "p1"),
        || "one daemon has not read the other's pane".into(),
    );
    assert_canvas_events_reach_the_shell(&canvas);
    let bridge = |payload| {
        let request::Payload::CanvasBridgeCall(mut call) = payload else { unreachable!() };
        call.daemon_id = "devenv".into();
        dispatch(request::Payload::CanvasBridgeCall(call))
    };
    let now = Instant::now();
    zeno::testing::hold_canvas_rate_time(now);
    let posted = bridge(post(&canvas.pane_id, "picked: blue", None, None));
    let Some(response::Payload::CanvasBridgePosted(posted)) = posted.payload else {
        panic!("the post answered {posted:?}")
    };
    assert_eq!(posted.group, until_callsign(&opener, "p1"));
    assert!(kept(&opener).iter().any(|(_, is_canvas, body)| *is_canvas && body == "picked: blue"));
    assert!(matches!(
        bridge(post(&canvas.pane_id, "in the opener's group", Some(&posted.group), None)).payload,
        Some(response::Payload::CanvasBridgePosted(_))
    ));
    let refused = bridge(post(&canvas.pane_id, "outside", Some("strangers"), None));
    assert!(reason_of(&refused).starts_with("strangers is not a group "));

    let told = dispatch(request::Payload::CanvasPage(CanvasPage {
        pane_id: canvas.pane_id.clone(),
        daemon_id: "devenv".into(),
    }));
    assert!(matches!(told.payload, Some(response::Payload::CanvasRendered(rendered))
        if rendered.opener == until_callsign(&opener, "p1")));
    let acted = result(bridge(action(&canvas.pane_id, "fixture.who", None, r#"{"word":"hi"}"#)));
    assert_eq!(
        acted,
        json!({
            "caller": "canvas", "interactive": true, "pane": "p1", "caller_pane": canvas.pane_id,
            "args": { "word": "hi" },
        })
    );

    let on_canvas_machine = || bridge(action(&canvas.pane_id, "fixture.apart", None, ""));
    until(
        "the canvas's daemon to list the local action",
        || matches!(on_canvas_machine().payload, Some(response::Payload::Ok(_))),
        || format!("it answers {:?}", on_canvas_machine().payload),
    );
    zeno::testing::hold_canvas_rate_time(now + Duration::from_secs(2));
    for _ in 0..39 {
        assert_eq!(result(on_canvas_machine())["pane"], Value::Null);
    }
    let on_opener = || bridge(action(&canvas.pane_id, "fixture.who", None, ""));
    assert_eq!(result(on_opener())["pane"], json!("p1"));
    assert_eq!(reason_of(&on_opener()), "canvas bridge rate limit exceeded. Try again later.");
}

/// A page's action runs as the canvas, about the pane that opened it unless the page names
/// another pane open on the same daemon, by id or by callsign, and the page gets back what
/// the handler returned.
#[test]
fn a_page_runs_a_plugin_action_as_its_canvas() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let canvas = bench.canvas.pane_id.as_str();
    let mut control = bench.daemon.connect();
    make(&mut control, create("p2", in_new_tab("t2")));
    let other = until_callsign(&bench.daemon, "p2");
    until(
        "the window to hold p2",
        || {
            acting(canvas, "fixture.who", Some("p2"), "")
                .payload
                .is_some_and(|payload| matches!(payload, response::Payload::Ok(_)))
        },
        || format!("{:?}", acting(canvas, "fixture.who", Some("p2"), "").payload),
    );

    let said = |pane: Option<&str>, about: Value| {
        assert_eq!(
            result(acting(canvas, "fixture.who", pane, r#"{"word":"hi"}"#)),
            json!({
                "caller": "canvas", "interactive": true, "pane": about, "caller_pane": canvas,
                "args": { "word": "hi" },
            }),
            "naming {pane:?}"
        );
    };
    said(None, json!("p1"));
    said(Some("p2"), json!("p2"));
    said(Some(&other), json!("p2"));
    assert_eq!(result(acting(canvas, "fixture.apart", Some("p2"), ""))["pane"], Value::Null);
}

fn assert_canvas_events_reach_the_shell(canvas: &Made) {
    use std::sync::Mutex;
    use zeno::proto::{CanvasEvent, EmitCanvas, Event, RunLua, event};

    static RECEIVED: Mutex<Vec<CanvasEvent>> = Mutex::new(Vec::new());
    extern "C" fn receive(bytes: *const u8, len: usize) {
        // SAFETY: The seam holds this buffer through the callback.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        if let Some(event::Payload::CanvasEvent(event)) = Event::decode(bytes).unwrap().payload {
            RECEIVED.lock().unwrap().push(event);
        }
    }

    RECEIVED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(receive));
    assert_ok(&from_socket(request::Payload::EmitCanvas(EmitCanvas {
        pane_id: canvas.callsign.clone(),
        name: "cli".into(),
        data_json: "true".into(),
        ..EmitCanvas::default()
    })));
    for (daemon, event) in [("devenv", "same"), ("local", "linked")] {
        let ran = from_socket(request::Payload::RunLua(RunLua {
            daemon_id: daemon.into(),
            source: format!(
                "assert(zeno.canvas.emit({:?}, '{event}', {{ count = 3 }})); return true",
                canvas.callsign,
            ),
            ..RunLua::default()
        }));
        assert!(
            matches!(ran.payload, Some(response::Payload::LuaRan(ref ran))
            if ran.exit == 0 && ran.json.as_deref() == Some("true")),
            "{ran:?}"
        );
    }
    let delivered = zeno_harness::until_some("all canvas events to reach the shell", || {
        let mut received = RECEIVED.lock().unwrap();
        (received.len() >= 3).then(|| std::mem::take(&mut *received))
    });
    zeno::ffi::zeno_set_event_callback(None);
    assert_eq!(
        delivered.iter().map(|event| event.name.as_str()).collect::<Vec<_>>(),
        ["cli", "same", "linked"]
    );
    for event in &delivered {
        assert_eq!(event.daemon_id, "devenv");
        assert_eq!(event.pane_id, canvas.pane_id);
        assert_eq!(event.revision, 1);
    }
    assert_eq!(delivered[0].data_json, "true");
    assert_eq!(delivered[1].data_json, r#"{"count":3}"#);
    assert_eq!(delivered[2].data_json, delivered[1].data_json);
}

fn until_callsign(daemon: &Daemon, pane: &str) -> String {
    zeno_harness::until_some("the pane to have a callsign", || {
        zeno_harness::requests::snapshot(&mut daemon.connect())
            .panes
            .iter()
            .find(|held| held.pane == pane)
            .and_then(|held| held.callsign.clone())
            .filter(|callsign| !callsign.is_empty())
    })
}

/// What an action asks comes back for the window to ask, and the answer to the last question
/// carries what the handler returned.
#[test]
fn a_pages_action_asks_through_the_window_and_returns_its_data() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();

    let pick = question(acting(&bench.canvas.pane_id, "fixture.ask", None, ""));
    assert_eq!((pick.daemon_id.as_str(), pick.title.as_str()), ("local", "Which color?"));
    let input = question(answer(&pick, "green"));
    let done = answer(&input, "otter");
    let Some(response::Payload::Ok(ok)) = &done.payload else { panic!("no outcome: {done:?}") };
    assert_eq!(ok.note, "green otter");
    assert_eq!(result(done), json!({ "color": "green" }));
}

/// Only the window may say a call is a canvas's page's: every pane can reach the command
/// socket, and a call from there would post and act as any canvas it named.
#[test]
fn a_program_on_the_command_socket_cannot_call_as_a_canvas() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let canvas = bench.canvas.pane_id.as_str();

    for payload in
        [post(canvas, "as the canvas", None, None), action(canvas, "fixture.who", None, "")]
    {
        let refused = reason_of(&from_socket(payload));
        assert!(
            refused.starts_with("a canvas page's calls come from the page itself"),
            "{refused}"
        );
    }
    assert!(kept(&bench.daemon).is_empty(), "nothing was posted");
}

/// A page is refused Zeno's own actions, more than it may send, a pane or an action that is
/// not there, and a delivery that is not one, each in words that say which.
#[test]
fn a_page_is_refused_what_a_canvas_may_not_do() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let canvas = bench.canvas.pane_id.as_str();
    let args_of = |bytes: usize| format!(r#"{{"word":"{}"}}"#, "x".repeat(bytes - 11));

    for (payload, reason) in [
        (
            action(canvas, "core.split_right", None, ""),
            "core.split_right is one of Zeno's own actions, and a canvas runs plugin actions \
             only",
        ),
        (
            action(canvas, "core.close_pane", Some("p1"), ""),
            "core.close_pane is one of Zeno's own actions, and a canvas runs plugin actions only",
        ),
        (
            action(canvas, "fixture.who", None, &args_of(64 * 1024 + 1)),
            "the action's arguments are 65537 bytes, over the 65536 a canvas may pass",
        ),
        (action(canvas, "fixture.who", Some("nowhere"), ""), "no pane called nowhere"),
        (
            action(canvas, "fixture.nothing", None, ""),
            "no plugin action called fixture.nothing on local",
        ),
        (action("nowhere", "fixture.who", None, ""), "no pane called nowhere"),
        (post("nowhere", "hello", None, None), "no pane called nowhere"),
        (
            post(canvas, &"x".repeat(1024 * 1024 + 1), None, None),
            "the message is 1048577 bytes, over the 1048576 a message may be",
        ),
        (post(canvas, "", None, None), "the message is empty"),
        (post(canvas, "hello", None, Some("soon")), "delivery is \"now\" or \"when_idle\""),
        (post(canvas, "hello", Some("strangers"), None), "strangers is not a group"),
    ] {
        let refused = refused(payload);
        assert!(refused.starts_with(reason), "{refused:?} is not {reason:?}");
    }
    let unlisted = dispatch(request::Payload::CanvasBridgeCall(CanvasBridgeCall {
        daemon_id: "local".into(),
        pane_id: canvas.into(),
        call: None,
    }));
    assert_eq!(reason_of(&unlisted), "a canvas page's call is a post or an action");

    // The most a page may send is taken.
    assert_eq!(
        result(acting(canvas, "fixture.who", None, &args_of(64 * 1024)))["caller"],
        json!("canvas")
    );
    assert!(matches!(
        dispatch(post(canvas, &"x".repeat(1024 * 1024), None, None)).payload,
        Some(response::Payload::CanvasBridgePosted(_))
    ));
}

/// The bridge is an HTML canvas's and only under `canvas_policy = "unrestricted"`: a terminal,
/// a Markdown canvas, a URL canvas, whose page is the web's, and an HTML canvas under `offline`
/// or `no-scripts` are refused whatever the shell forwarded, and such a page is told nothing
/// of who it is.
#[test]
fn only_an_unrestricted_html_canvas_has_the_bridge() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let html = bench.canvas.pane_id.as_str();
    let markdown = open_from("p1", CanvasKind::Markdown).pane_id;
    let web = open_from("p1", CanvasKind::Url).pane_id;
    let none = |pane: &str| {
        let refused = [
            refused(post(pane, "hello", None, None)),
            refused(action(pane, "fixture.who", None, "")),
        ];
        for refused in refused {
            assert!(
                refused.contains(
                    "has no window.zeno: only an HTML canvas has one, and only \
                                  while canvas_policy is \"unrestricted\""
                ),
                "{pane}: {refused}"
            );
        }
    };

    none("p1");
    none(&markdown);
    assert_eq!(page(&markdown).callsign, "");
    none(&web);
    let loaded = page(&web);
    assert!(loaded.allow_network, "the URL canvas is one that loads");
    assert_eq!((loaded.bridge_enabled, &*loaded.callsign, &*loaded.opener), (false, "", ""));
    for mode in ["offline", "no-scripts"] {
        bench.set_policy(mode);
        none(html);
        none(&markdown);
        let told = page(html);
        assert_eq!(
            (told.bridge_enabled, &*told.callsign, &*told.opener),
            (false, "", ""),
            "{mode}"
        );
    }
    assert!(kept(&bench.daemon).is_empty(), "nothing was posted under any of them");

    bench.set_policy("unrestricted");
    assert_eq!(result(acting(html, "fixture.who", None, ""))["pane"], json!("p1"));
    none(&markdown);
}

#[test]
fn a_page_without_a_live_opener_can_run_an_action_with_an_optional_pane() {
    let _turn = zeno::testing::fresh_session();
    let bench = bench();
    let own = open_from("", CanvasKind::Html).pane_id;
    assert_eq!(page(&own).opener, "");
    assert_eq!(refused(post(&own, "hello", None, None)), "canvas has no opening pane");
    assert_eq!(refused(action(&own, "fixture.terminal", None, "")), "canvas has no opening pane");
    assert_eq!(result(acting(&own, "fixture.who", None, ""))["pane"], Value::Null);
    assert_eq!(result(acting(&own, "fixture.apart", None, ""))["caller_pane"], json!(own));
    assert_eq!(result(acting(&own, "fixture.who", Some("p1"), ""))["pane"], json!("p1"));

    let mut control = bench.daemon.connect();
    make(&mut control, create("p2", in_new_tab("t2")));
    until(
        "the window to hold p2",
        || {
            matches!(
                acting(&own, "fixture.who", Some("p2"), "").payload,
                Some(response::Payload::Ok(_))
            )
        },
        || "p2 never reached the window".into(),
    );
    let orphan = open_from("p2", CanvasKind::Html).pane_id;
    assert_eq!(result(acting(&orphan, "fixture.who", None, ""))["pane"], json!("p2"));
    expect(&mut control, close_request("p2"), daemon_proto::Outcome::Done);
    until(
        "the window to see p2 closed",
        || {
            matches!(
                acting(&orphan, "fixture.terminal", None, "").payload,
                Some(response::Payload::Failure(failure)) if failure.reason == "opening pane p2 is closed"
            )
        },
        || refused(action(&orphan, "fixture.terminal", None, "")),
    );
    assert_eq!(result(acting(&orphan, "fixture.who", None, ""))["pane"], Value::Null);
    assert_eq!(refused(post(&orphan, "hello", None, None)), "opening pane p2 is closed");
    assert_eq!(page(&orphan).opener, "p2");
}
