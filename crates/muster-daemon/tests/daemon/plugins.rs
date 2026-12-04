//! The daemon hosting Lua plugins (`docs/lua-plugins.md`, section 20.1, step 2): a built-in
//! plugin in the data directory loads, hears what the daemon accepts, runs its timers, keeps its
//! store in a file and across a handoff, and is listed, turned off and on, and forgotten.

use std::path::PathBuf;

use proto::session_request::{
    DisablePlugin, EnablePlugin, ForgetPlugin, ListPlugins, PluginStatus, Request as S,
};
use serde_json::Value;

use crate::support::*;

const MANIFEST: &str =
    "name = \"fixture\"\nversion = \"1.2.0\"\napi = 1\nsummary = \"Writes down what it hears.\"\n";

/// Counts its loads, and writes down how the daemon started, every pane that opened or closed,
/// every message posted, and that its timer ran.
const INIT: &str = r#"
muster.store:set("loads", (muster.store:get("loads") or 0) + 1)
muster.on("daemon.started", function(ev) muster.store:set("started", ev.how) end)
muster.on("pane.opened", function(ev) muster.store:set("opened", ev.pane) end)
muster.on("pane.closed", function(ev) muster.store:set("closed", ev.pane) end)
muster.on("msg.posted", function(ev) muster.store:set("posted", ev.from .. ": " .. ev.body) end)
muster.after("50ms", function() muster.store:set("ticked", true) end)
"#;

fn with_fixture() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    Daemon::start_with_plugins(env!("CARGO_BIN_EXE_muster-daemon"), &[("fixture", files)])
}

fn state_directory(daemon: &Daemon) -> PathBuf {
    daemon.socket_path().with_extension("plugins").join("state")
}

/// What the fixture has saved, once `key` in it says `wanted`.
fn saved_once(daemon: &Daemon, key: &str, wanted: &Value) -> Value {
    let file = state_directory(daemon).join("fixture.json");
    until_some(&format!("the fixture to save {key} = {wanted}"), || {
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
        (saved["global"][key] == *wanted).then_some(saved)
    })
}

fn plugins(control: &mut Control, request: S) -> proto::Plugins {
    match expect(control, session(request), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

fn listed(control: &mut Control) -> proto::Plugins {
    plugins(control, S::ListPlugins(ListPlugins {}))
}

fn health(plugins: &proto::Plugins, name: &str) -> proto::PluginHealth {
    let report = plugins.plugins.iter().find(|report| report.name == name);
    report.unwrap_or_else(|| panic!("no plugin {name} in {plugins:?}")).health()
}

#[test]
fn a_built_in_plugin_loads_hears_panes_and_posts_runs_its_timer_and_saves_its_store() {
    let daemon = with_fixture();
    let mut control = daemon.connect();

    let plugins = listed(&mut control);
    assert!(plugins.running);
    let report = &plugins.plugins[0];
    assert_eq!(
        (report.name.as_str(), report.version.as_str(), report.source(), report.health()),
        ("fixture", "1.2.0", proto::PluginSourceKind::Builtin, proto::PluginHealth::Running)
    );
    assert_eq!(report.listeners, 4);

    saved_once(&daemon, "started", &"fresh".into());
    saved_once(&daemon, "ticked", &true.into());

    make(&mut control, create("work", in_new_tab("t")));
    saved_once(&daemon, "opened", &"work".into());
    expect(&mut control, close_request("work"), proto::Outcome::Done);
    saved_once(&daemon, "closed", &"work".into());

    let caller = |name: &str| proto::msg_request::Caller {
        as_name: Some(name.to_string()),
        ..proto::msg_request::Caller::default()
    };
    let msg = |caller, request| {
        proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(caller),
            request: Some(request),
        })
    };
    for name in ["a", "b"] {
        let join = proto::msg_request::Request::Join(proto::msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
            pull: false,
        });
        expect(&mut control, msg(caller(name), join), proto::Outcome::Done);
    }
    let post = proto::msg_request::Request::Post(proto::msg_request::Post {
        body: "hello".to_string(),
        ..Default::default()
    });
    expect(&mut control, msg(caller("a"), post), proto::Outcome::Done);
    saved_once(&daemon, "posted", &"a: hello".into());
}

#[test]
fn a_disabled_plugin_stops_until_enabled_and_keeps_its_store() {
    let daemon = with_fixture();
    let mut control = daemon.connect();
    saved_once(&daemon, "loads", &1.into());

    let disable =
        |name: &str| S::DisablePlugin(DisablePlugin { name: name.to_string(), all_user: false });
    let after = plugins(&mut control, disable("fixture"));
    assert_eq!(health(&after, "fixture"), proto::PluginHealth::Disabled);
    assert!(after.plugins[0].problem.contains("muster plugin enable fixture"));
    make(&mut control, create("unheard", in_new_tab("t")));

    let after = plugins(&mut control, S::EnablePlugin(EnablePlugin { name: "fixture".into() }));
    assert_eq!(health(&after, "fixture"), proto::PluginHealth::Running);
    let saved = saved_once(&daemon, "loads", &2.into());
    assert_eq!(saved["global"].get("opened"), None, "a disabled plugin heard a pane open");

    let everyone = S::DisablePlugin(DisablePlugin { name: String::new(), all_user: true });
    let after = plugins(&mut control, everyone);
    assert!(after.user_disabled);
    assert_eq!(health(&after, "fixture"), proto::PluginHealth::Running, "a built-in one stopped");

    let unknown = expect(&mut control, session(disable("nope")), proto::Outcome::NotThere);
    assert!(unknown.answer.reason.contains("no plugin `nope`"), "{}", unknown.answer.reason);
}

#[test]
fn a_status_names_one_plugin_and_forgetting_removes_only_a_gone_plugins_state() {
    let daemon = with_fixture();
    let mut control = daemon.connect();
    saved_once(&daemon, "loads", &1.into());

    let status = |name: &str| session(S::PluginStatus(PluginStatus { name: name.to_string() }));
    let asked = expect(&mut control, status("fixture"), proto::Outcome::Done);
    let Some(proto::answer::Detail::PluginStatus(report)) = asked.answer.detail else {
        panic!("answered with {:?}", asked.answer.detail)
    };
    assert_eq!(report.name, "fixture");
    assert!(report.memory_bytes > 0);
    assert!(report.store_bytes > 0);
    expect(&mut control, status("nope"), proto::Outcome::NotThere);

    let forget = |name: &str| session(S::ForgetPlugin(ForgetPlugin { name: name.to_string() }));
    let refused = expect(&mut control, forget("fixture"), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("is installed"), "{}", refused.answer.reason);

    let gone = state_directory(&daemon).join("gone.json");
    std::fs::write(&gone, br#"{"version": 1, "plugin": "gone"}"#).unwrap();
    expect(&mut control, forget("gone"), proto::Outcome::Done);
    assert!(!gone.exists(), "the removed plugin's state is still there");
    expect(&mut control, forget("Not A Name"), proto::Outcome::Refused);
}

#[test]
fn a_handoff_carries_each_plugins_state_and_the_new_daemon_runs_it() {
    let mut daemon = with_fixture();
    let mut control = daemon.connect();
    saved_once(&daemon, "ticked", &true.into());
    make(&mut control, create("work", in_new_tab("t")));
    saved_once(&daemon, "opened", &"work".into());
    drop(control);
    // Gone from the disk, and saved already so nothing writes it again: only the state the
    // handoff carries can bring it back.
    std::fs::remove_file(state_directory(&daemon).join("fixture.json")).unwrap();

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let saved = saved_once(&daemon, "started", &"handoff".into());
    assert_eq!(saved["global"]["loads"], 2);
    assert_eq!(saved["global"]["opened"], "work", "the state was not carried");
    let mut control = daemon.connect();
    assert_eq!(health(&listed(&mut control), "fixture"), proto::PluginHealth::Running);
}

#[test]
fn a_daemon_whose_data_holds_no_plugins_says_so_and_runs_none() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let plugins = listed(&mut control);
    assert!(plugins.running);
    assert!(plugins.plugins.is_empty(), "{plugins:?}");
    assert!(plugins.builtin.ends_with("/plugins"), "{}", plugins.builtin);
}

#[test]
fn a_built_in_plugin_that_cannot_be_read_is_listed_as_failed_beside_the_others() {
    let broken: &[(&str, &str)] = &[("plugin.toml", "name = \"broken\"\n")];
    let fine: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_muster-daemon"),
        &[("broken", broken), ("fixture", fine)],
    );
    let mut control = daemon.connect();
    let plugins = listed(&mut control);
    assert_eq!(health(&plugins, "fixture"), proto::PluginHealth::Running);
    assert_eq!(health(&plugins, "broken"), proto::PluginHealth::Failed);
}
