//! Lua a program hands the window, run by a real daemon the window is attached to: the way
//! `muster lua` in a pane on an SSH machine reaches this machine's daemon.

use muster::proto::{
    LuaRan, LuaWatch, LuaWatched, OpenWindow, Request, Response, RunLua, Startup, request, response,
};
use muster::testing::assert_ok;
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until};
use prost::Message;

#[test]
fn a_script_given_to_the_window_runs_on_its_local_daemon_and_comes_back_whole() {
    let _turn = muster::testing::fresh_session();
    let _daemon = window_on_a_daemon();

    let ran = ran(from_socket(script("print('seen') return { panes = #muster.panes() }")));
    assert_eq!((ran.stdout.as_str(), ran.exit), ("seen\n", 0), "{ran:?}");
    assert_eq!(ran.json.as_deref(), Some(r#"{"panes":1}"#));

    let failed = self::ran(from_socket(script("error('no')")));
    assert_ne!(failed.exit, 0, "{failed:?}");
    assert!(failed.stderr.contains("relay.lua:1: no"), "{failed:?}");

    let named = self::ran(from_socket(request::Payload::RunLua(RunLua {
        daemon_id: "local".into(),
        source: "return 2".into(),
        ..RunLua::default()
    })));
    assert_eq!(named.json.as_deref(), Some("2"));

    let nowhere = from_socket(request::Payload::RunLua(RunLua {
        daemon_id: "elsewhere".into(),
        source: "return 2".into(),
        ..RunLua::default()
    }));
    assert!(reason(&nowhere).contains("no daemon called elsewhere"), "{nowhere:?}");
}

#[test]
fn a_watcher_given_to_the_window_loads_on_the_daemon_and_says_what_ends_it() {
    let _turn = muster::testing::fresh_session();
    let _daemon = window_on_a_daemon();

    let watch = |name: &str, source: &str| {
        from_socket(request::Payload::RunLua(RunLua {
            source: source.into(),
            watch: Some(LuaWatch {
                name: name.into(),
                owner_pane: Some("p1".into()),
                ttl_ms: Some(60_000),
            }),
            ..RunLua::default()
        }))
    };
    let loaded = watched(watch("relayed", "muster.on('pane.opened', function() end)"));
    assert_eq!(
        (loaded.name.as_str(), loaded.daemon_id.as_str(), loaded.owner_pane.as_str()),
        ("relayed", "local", "p1"),
    );
    assert!(loaded.expires_at_ms.is_some(), "{loaded:?}");

    let again = watch("relayed", "return");
    assert!(reason(&again).contains("relayed"), "{again:?}");
    let broken = watch("broken", "this is not lua");
    assert!(reason(&broken).contains("init.lua:1"), "{broken:?}");
}

/// A window attached to a daemon holding `p1`, once the daemon answers a script through it.
fn window_on_a_daemon() -> Daemon {
    let daemon = Daemon::start(muster_harness::built_daemon());
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to run a script on its daemon",
        || {
            let reply = from_socket(script("return #muster.panes()"));
            matches!(&reply.payload, Some(response::Payload::LuaRan(ran))
                if ran.json.as_deref() == Some("1"))
        },
        || format!("it answers {:?}", from_socket(script("return #muster.panes()")).payload),
    );
    daemon
}

fn script(source: &str) -> request::Payload {
    request::Payload::RunLua(RunLua {
        source: source.to_string(),
        chunk_name: "relay.lua".to_string(),
        ..RunLua::default()
    })
}

fn ran(response: Response) -> LuaRan {
    match response.payload {
        Some(response::Payload::LuaRan(ran)) => ran,
        other => panic!("no script outcome: {other:?}"),
    }
}

fn watched(response: Response) -> LuaWatched {
    match response.payload {
        Some(response::Payload::LuaWatched(watched)) => watched,
        other => panic!("no watcher: {other:?}"),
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

fn from_socket(payload: request::Payload) -> Response {
    decoded(&muster::dispatch_from_socket(&Request::new(payload).encode_to_vec()))
}

fn decoded(reply: &[u8]) -> Response {
    Response::decode(reply).expect("the core answers with a response this build knows")
}
