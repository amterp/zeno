//! What a program asks of the window besides a `core.` action: a URL canvas's page moved, and a
//! page opened in the person's browser. The app here is a connection that subscribed as running
//! `core.` actions and answers as the real one would.

use std::thread::JoinHandle;

use api::{Outcome, Refusal, api_request, navigate_canvas::Step, pane_request};
use proto::control_message::Message;
use proto::window_answered::Refusal as Window;
use zeno_daemon_proto::connection;

use crate::support::*;

const DOCS: &str = "https://example.com/docs?token=secret";

fn canvas(kind: api::CanvasKind, body: &str) -> api::request::Request {
    on_pane(pane_request::Request::NewCanvas(api::NewCanvas {
        operation: format!("open {body}"),
        placement: Some(api::new_canvas::Placement::NewTab(api::new_canvas::NewTab {})),
        document: Some(api::CanvasDocument {
            kind: kind.into(),
            body: body.as_bytes().to_vec(),
            ..Default::default()
        }),
        ..Default::default()
    }))
}

fn opened(daemon: &Daemon, kind: api::CanvasKind, body: &str) -> String {
    let answer = daemon.api().ask(canvas(kind, body)).answer;
    let Some(api::answer::Detail::Made(made)) = answer.detail else { panic!("{answer:?}") };
    made.pane
}

fn navigate(pane: &str, step: Step) -> api::request::Request {
    on_pane(pane_request::Request::NavigateCanvas(api::NavigateCanvas {
        pane: pane.into(),
        step: step.into(),
    }))
}

fn open_url(url: &str) -> api::request::Request {
    api::request::Request::Api(api::ApiRequest {
        request: Some(api_request::Request::OpenUrl(api::OpenUrl { url: url.into() })),
    })
}

fn app(daemon: &Daemon) -> Control {
    let mut app = daemon.connect();
    let subscribe =
        proto::session_request::Subscribe { runs_core_actions: true, ..Default::default() };
    let asked = app.ask(session(proto::session_request::Request::Subscribe(subscribe)));
    assert_eq!(asked.answer.outcome(), proto::Outcome::Done, "{:?}", asked.answer);
    app
}

fn window_ask(app: &mut Control) -> Message {
    app.next_window_ask(zeno_harness::PATIENCE).expect("the app is asked")
}

fn navigation(app: &mut Control) -> proto::NavigateCanvas {
    let Message::NavigateCanvas(asked) = window_ask(app) else { panic!("expected a navigation") };
    asked
}

fn url(app: &mut Control) -> proto::OpenUrl {
    let Message::OpenUrl(asked) = window_ask(app) else { panic!("expected a URL") };
    asked
}

fn answering(answer: proto::WindowAnswered) -> proto::request::Service {
    session(proto::session_request::Request::WindowAnswered(answer))
}

fn done(asked: u64) -> proto::request::Service {
    answering(proto::WindowAnswered { asked, done: true, ..Default::default() })
}

fn refused(asked: u64, refusal: Window, reason: &str) -> proto::request::Service {
    answering(proto::WindowAnswered {
        asked,
        done: false,
        refusal: refusal.into(),
        reason: reason.into(),
    })
}

fn asking(daemon: &Daemon, request: api::request::Request) -> JoinHandle<api::Answer> {
    let mut client = daemon.api();
    std::thread::spawn(move || client.ask(request).answer)
}

#[track_caller]
fn assert_refused(answer: &api::Answer, refusal: Refusal) {
    assert_eq!((answer.outcome(), answer.refusal()), (Outcome::Refused, refusal), "{answer:?}");
}

#[test]
fn a_client_moves_a_url_canvas_through_the_attached_app_and_only_it_answers() {
    let daemon = daemon();
    let web = opened(&daemon, api::CanvasKind::Url, DOCS);
    let note = opened(&daemon, api::CanvasKind::Markdown, "note");
    let mut client = daemon.api();
    assert_refused(&client.ask(navigate(&web, Step::Reload)).answer, Refusal::NeedsWindow);
    assert_refused(&client.ask(navigate(&note, Step::Reload)).answer, Refusal::Invalid);
    assert_refused(&client.ask(navigate("p9nothere", Step::Back)).answer, Refusal::NotFound);
    assert_refused(&client.ask(navigate(&web, Step::Unspecified)).answer, Refusal::Invalid);

    let mut app = app(&daemon);
    for (step, moved) in [
        (Step::Reload, proto::CanvasMove::Reload),
        (Step::Back, proto::CanvasMove::Back),
        (Step::Forward, proto::CanvasMove::Forward),
    ] {
        let waiting = asking(&daemon, navigate(&web, step));
        let asked = navigation(&mut app);
        assert_eq!((asked.pane.as_str(), asked.r#move()), (web.as_str(), moved));
        // Another connection cannot answer, nor can the app with another kind of answer, and
        // the asker keeps waiting through both.
        let forged = daemon.connect().ask(done(asked.asked)).answer;
        assert_eq!(forged.outcome(), proto::Outcome::Refused, "{forged:?}");
        let ran = proto::CoreActionRan { asked: asked.asked, ..Default::default() };
        let mistaken = session(proto::session_request::Request::CoreActionRan(ran));
        assert_eq!(app.ask(mistaken).answer.outcome(), proto::Outcome::Refused);
        assert_eq!(app.ask(done(asked.asked)).answer.outcome(), proto::Outcome::Done);
        let answer = waiting.join().unwrap();
        assert_eq!(answer.outcome(), Outcome::Done, "{answer:?}");
    }
}

#[test]
fn a_client_opens_a_url_and_hears_what_the_app_said() {
    let daemon = daemon();
    let mut client = daemon.api();
    let nobody = client.ask(open_url(DOCS)).answer;
    assert_refused(&nobody, Refusal::NeedsWindow);
    for bad in ["file:///etc/passwd?k=secret", "javascript:alert('secret')", ""] {
        let answer = client.ask(open_url(bad)).answer;
        assert_refused(&answer, Refusal::Invalid);
        assert!(!answer.reason.contains("secret"), "{}", answer.reason);
    }

    let mut app = app(&daemon);
    let waiting = asking(&daemon, open_url(DOCS));
    let asked = url(&mut app);
    assert_eq!(asked.url, DOCS);
    assert!(!asked.asker.is_empty(), "the app is told which client asked");
    app.ask(done(asked.asked));
    assert_eq!(waiting.join().unwrap().outcome(), Outcome::Done);

    for (said, heard) in [
        (Window::Unspecified, Refusal::Unspecified),
        (Window::Invalid, Refusal::Invalid),
        (Window::Policy, Refusal::Policy),
        (Window::NeedsWindow, Refusal::NeedsWindow),
        (Window::RateLimited, Refusal::Limit),
    ] {
        let waiting = asking(&daemon, open_url(DOCS));
        let asked = url(&mut app);
        app.ask(refused(asked.asked, said, "the window's words"));
        let answer = waiting.join().unwrap();
        assert_refused(&answer, heard);
        assert_eq!(answer.reason, "the window's words");
    }

    // An app that goes without answering may have opened it.
    let waiting = asking(&daemon, open_url(DOCS));
    url(&mut app);
    drop(app);
    let answer = waiting.join().unwrap();
    assert_eq!(answer.outcome(), Outcome::Unknown, "{answer:?}");
}

#[test]
fn an_app_too_old_to_answer_is_passed_over_for_one_that_can() {
    let daemon = daemon();
    let web = opened(&daemon, api::CanvasKind::Url, DOCS);
    let mut current = app(&daemon);
    let mut old = std::os::unix::net::UnixStream::connect(daemon.socket_path()).unwrap();
    let hello = proto::Hello {
        protocol: Some(proto::Version { major: 1, minor: 27 }),
        kind: proto::ConnectionKind::Control.into(),
        client: "previous release".to_string(),
    };
    connection::send(&mut old, &hello).unwrap();
    connection::receive::<proto::HelloAnswer>(&mut old).unwrap().unwrap();
    let subscribe =
        proto::session_request::Subscribe { runs_core_actions: true, ..Default::default() };
    let service = Some(session(proto::session_request::Request::Subscribe(subscribe)));
    connection::send(&mut old, &proto::Request { id: 1, service }).unwrap();
    connection::receive::<proto::ControlMessage>(&mut old).unwrap().unwrap();

    // The old app subscribed last, so it is the one a `core.` action would go to.
    let waiting = asking(&daemon, navigate(&web, Step::Reload));
    let asked = navigation(&mut current);
    current.ask(done(asked.asked));
    assert_eq!(waiting.join().unwrap().outcome(), Outcome::Done);
    let waiting = asking(&daemon, open_url(DOCS));
    let asked = url(&mut current);
    current.ask(done(asked.asked));
    assert_eq!(waiting.join().unwrap().outcome(), Outcome::Done);

    drop(current);
    let mut client = daemon.api();
    until(
        "the current app is gone",
        || client.ask(navigate(&web, Step::Reload)).answer.refusal() == Refusal::NeedsWindow,
        (),
    );
    assert_refused(&client.ask(open_url(DOCS)).answer, Refusal::NeedsWindow);
}

const MANIFEST: &str = "name = \"browser\"\nversion = \"1.0.0\"\napi = \"0.10\"\n";
const INIT: &str = r#"
local args = { on = { type = "string" } }
zeno.action("show", { title = "Show", args = args }, function(ctx)
  local made = zeno.canvas.open{ operation = ctx.args.on, await = true, kind = "url", url = ctx.args.on }
  return made.pane or made.reason
end)
zeno.action("picture", { title = "Picture", args = args }, function(ctx)
  local png = assert(zeno.fs.read(ctx.args.on).content)
  local made = zeno.canvas.open{ operation = "picture", await = true, kind = "image",
    image_type = "image/png", body = png }
  if made.outcome ~= "done" then return made.reason end
  local read = zeno.canvas.read(made.pane)
  return read.kind .. " " .. read.image_type .. " " .. tostring(read.body == png)
end)
zeno.action("write", { title = "Write", args = args }, function(ctx)
  local wrote = zeno.canvas.write(ctx.args.on, { await = true, kind = "url", url = "https://example.org/" })
  return wrote.outcome .. " " .. tostring(wrote.reason)
end)
zeno.action("reload", { title = "Reload", args = args }, function(ctx)
  local moved, why = zeno.canvas.reload(ctx.args.on)
  return tostring(moved) .. " " .. tostring(why)
end)
zeno.action("open", { title = "Open", args = args }, function(ctx)
  local opened, why = zeno.open_url(ctx.args.on)
  return tostring(opened) .. " " .. tostring(why)
end)
"#;

fn with_browser_plugin() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    Daemon::start_detecting_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("browser", files)])
}

fn run(daemon: &Daemon, action: &str, on: &str) -> JoinHandle<String> {
    let args = serde_json::json!({ "on": on });
    let run = api::RunPluginAction {
        action: format!("browser.{action}"),
        args_json: args.to_string(),
        ..Default::default()
    };
    let request = api::plugin_request::Request::RunAction(run);
    let request = api::request::Request::Plugin(api::PluginRequest { request: Some(request) });
    let waiting = asking(daemon, request);
    std::thread::spawn(move || {
        let answer = waiting.join().unwrap();
        match answer.detail {
            Some(api::answer::Detail::PluginActionOutcome(outcome)) => outcome.stdout,
            _ => panic!("no action outcome: {answer:?}"),
        }
    })
}

fn ran(daemon: &Daemon, action: &str, on: &str) -> String {
    run(daemon, action, on).join().unwrap()
}

#[test]
fn a_plugin_shows_a_page_reloads_it_and_opens_another_unless_open_urls_is_denied() {
    let daemon = with_browser_plugin();
    let pixel = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/canvas/pixel.png");
    assert_eq!(ran(&daemon, "picture", pixel), "image image/png true");
    let web = ran(&daemon, "show", DOCS);
    assert!(web.starts_with('p'), "{web}");
    assert_eq!(ran(&daemon, "reload", &web), "nil needs_window");
    assert_eq!(ran(&daemon, "open", DOCS), "nil needs_window");
    assert_eq!(ran(&daemon, "open", "ftp://example.com/"), "nil invalid");

    let mut app = app(&daemon);
    let waiting = run(&daemon, "reload", &web);
    let asked = navigation(&mut app);
    assert_eq!(asked.pane, web);
    app.ask(done(asked.asked));
    assert_eq!(waiting.join().unwrap(), "true nil");

    let waiting = run(&daemon, "open", DOCS);
    let asked = url(&mut app);
    assert_eq!((asked.url.as_str(), asked.asker.as_str()), (DOCS, "browser"));
    app.ask(refused(asked.asked, Window::RateLimited, "too many"));
    assert_eq!(waiting.join().unwrap(), "nil rate_limited");

    let deny = proto::SetOpenUrls { allowed: false };
    let deny = session(proto::session_request::Request::SetOpenUrls(deny));
    assert_eq!(daemon.connect().ask(deny).answer.outcome(), proto::Outcome::Done);
    assert_eq!(ran(&daemon, "show", "https://example.net/"), "policy");
    assert_eq!(ran(&daemon, "write", &web), "refused policy");
    assert_eq!(ran(&daemon, "open", DOCS), "nil policy");
}

#[test]
fn a_plugin_moves_a_canvas_on_a_linked_machine_through_the_app_attached_there() {
    let far = daemon();
    let web = opened(&far, api::CanvasKind::Url, DOCS);
    let note = opened(&far, api::CanvasKind::Markdown, "note");
    let near = with_browser_plugin();
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    let mut missing = vec![web.clone(), note.clone()];
    client.event_matching("both far canvases", |event| {
        if let Some(api::event::Event::PaneAppeared(appeared)) = &event.event {
            missing.retain(|id| appeared.pane.as_ref().is_none_or(|pane| pane.pane != *id));
        }
        missing.is_empty()
    });
    assert_eq!(ran(&near, "reload", &web), "nil needs_window");
    assert_eq!(ran(&near, "reload", &note), "nil cannot");

    let mut app = app(&far);
    for (answer, heard) in [
        (done as fn(u64) -> _, "true nil"),
        (|asked| refused(asked, Window::Unspecified, "offline"), "nil cannot"),
    ] {
        let waiting = run(&near, "reload", &web);
        let asked = navigation(&mut app);
        assert_eq!(asked.pane, web);
        app.ask(answer(asked.asked));
        assert_eq!(waiting.join().unwrap(), heard);
    }

    // A client of the near daemon reaches it too, over the API's own channel.
    let waiting = asking(&near, navigate(&web, Step::Forward));
    let asked = navigation(&mut app);
    app.ask(done(asked.asked));
    assert_eq!(waiting.join().unwrap().outcome(), Outcome::Done);
}
