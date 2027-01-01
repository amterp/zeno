//! Plugins beside one that is stuck (`docs/pane-types.md`, section 10): each runs its code in a Lua
//! state of its own, so the others hear events, run their timers and answer actions meanwhile, and
//! the daemon can still be replaced and the stuck plugin turned off.

use std::path::PathBuf;

use proto::session_request::{DisablePlugin, EnablePlugin, Request as S};

use crate::lua_types::{make_of_type, with_types};
use crate::plugins::{
    health, plugins, push_settings, run_action, said_json, saved_when, state_directory,
};
use crate::pushed_plugins::{file, pushed};
use crate::support::*;

/// Reads a file for the pane named `stick`, and writes down each pane it hears of once it can.
const STUCK_INIT: &str = r#"
zeno.store:set("loads", (zeno.store:get("loads") or 0) + 1)
zeno.on("pane.opened", function(ev)
  if ev.pane == "stick" then
    zeno.store:set("reading", true)
    zeno.store:set("read", zeno.fs.read("~/NAME").content)
  end
  zeno.store:set("opened:" .. ev.pane, true)
end)
"#;

const BYSTANDER_INIT: &str = r#"
local ticks = 0
zeno.every("50ms", function() ticks = ticks + 1 end)
zeno.on("pane.opened", function(ev) zeno.store:set("opened:" .. ev.pane, ticks) end)
zeno.action("ticks", { title = "Ticks" }, function() return { json = ticks } end)
"#;

/// A file in the daemon's home whose reader waits, as on a disk that does not answer, until it is
/// released.
pub(crate) struct HeldFile(PathBuf);

impl HeldFile {
    pub(crate) fn new(daemon: &Daemon, name: &str) -> HeldFile {
        let file = daemon.root().join("home").join(name);
        let hold = file.with_added_extension("hold");
        std::fs::write(file, "contents").unwrap();
        std::fs::write(&hold, "").unwrap();
        HeldFile(hold)
    }

    pub(crate) fn until_read(&self) {
        until_some("the file to be read", || {
            (std::fs::read(&self.0).ok()? == b"held").then_some(())
        });
    }

    pub(crate) fn release(self) {
        std::fs::remove_file(self.0).unwrap();
    }
}

/// A daemon whose plugins `stuck` each wait for a file of those returned, beside the plugin
/// `bystander`.
fn beside(stuck: &[&str], environment: &[(&str, &str)]) -> (Daemon, Vec<HeldFile>) {
    let manifest = |name: &str| format!("name = \"{name}\"\nversion = \"1.0.0\"\napi = \"0.5\"\n");
    let mut written: Vec<(&str, String, String)> = stuck
        .iter()
        .map(|name| (*name, manifest(name), STUCK_INIT.replace("NAME", name)))
        .collect();
    written.push(("bystander", manifest("bystander"), BYSTANDER_INIT.to_string()));
    let files: Vec<[(&str, &str); 2]> = written
        .iter()
        .map(|(_, manifest, init)| [("plugin.toml", manifest.as_str()), ("init.lua", init)])
        .collect();
    let named: Vec<(&str, &[(&str, &str)])> =
        written.iter().zip(&files).map(|((name, ..), files)| (*name, files.as_slice())).collect();
    let daemon = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &named,
        environment,
    );

    let disks: Vec<HeldFile> = stuck.iter().map(|name| HeldFile::new(&daemon, name)).collect();
    make(&mut daemon.connect(), create("stick", in_new_tab("t1")));
    disks.iter().for_each(HeldFile::until_read);
    (daemon, disks)
}

fn heard_by_the_bystander(daemon: &Daemon, pane: &str) {
    saved_when(daemon, "bystander", "the other plugin to hear of the pane", |saved| {
        saved["global"][format!("opened:{pane}")].is_number()
    });
}

#[test]
fn a_plugin_stuck_in_a_file_read_holds_up_no_other_plugins_listeners() {
    let (daemon, disks) = beside(&["stuck"], &[]);
    make(&mut daemon.connect(), create("work", in_new_tab("t2")));
    heard_by_the_bystander(&daemon, "work");

    disks.into_iter().for_each(HeldFile::release);
    let saved = saved_when(&daemon, "stuck", "the stuck plugin to catch up", |saved| {
        saved["global"]["opened:work"] == true
    });
    assert_eq!(saved["global"]["read"], "contents");
}

#[test]
fn a_plugin_stuck_in_a_file_read_holds_up_no_other_plugins_actions_or_timers() {
    let (daemon, _disks) = beside(&["stuck"], &[]);
    let mut api = daemon.api();
    let mut ticks = || said_json(&api.ask(run_action("bystander.ticks", None, None))).as_u64();
    let first = ticks().expect("a count");
    until_some("the other plugin's timer to run again", || (ticks()? > first).then_some(()));
}

/// More than the most that run at once, so each has to have given up its place.
#[test]
fn more_stuck_plugins_than_run_at_once_hold_up_no_other() {
    let (daemon, _disks) = beside(&["one", "two", "three", "four", "five", "six"], &[]);
    make(&mut daemon.connect(), create("work", in_new_tab("t2")));
    heard_by_the_bystander(&daemon, "work");
}

/// Writes down when it was at work for each pane it hears of.
const BUSY_INIT: &str = r#"
zeno.on("pane.opened", function(ev)
  local from, to = zeno.now_ms(), 0
  repeat to = zeno.now_ms() until to >= from + 20
  zeno.store:set(ev.pane, { from = from, to = to })
end)
"#;

#[test]
fn plugins_run_one_after_another_on_one_thread() {
    let manifest = |name: &str| format!("name = \"{name}\"\nversion = \"1.0.0\"\napi = \"0.5\"\n");
    let (one, two) = (manifest("one"), manifest("two"));
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[
            ("one", &[("plugin.toml", one.as_str()), ("init.lua", BUSY_INIT)]),
            ("two", &[("plugin.toml", two.as_str()), ("init.lua", BUSY_INIT)]),
        ],
    );
    let mut control = daemon.connect();
    push_settings(&mut control, r#"{"threads":1}"#);

    let panes = ["a", "b", "c", "d"];
    for (tab, pane) in ["t1", "t2", "t3", "t4"].iter().zip(panes) {
        make(&mut control, create(pane, in_new_tab(tab)));
    }
    let mut at_work: Vec<(u64, u64)> = Vec::new();
    for plugin in ["one", "two"] {
        let saved = saved_when(&daemon, plugin, "it to hear of every pane", |saved| {
            panes.iter().all(|pane| saved["global"][pane].is_object())
        });
        let when = |pane: &str, key: &str| saved["global"][pane][key].as_u64().unwrap();
        at_work.extend(panes.iter().map(|pane| (when(pane, "from"), when(pane, "to"))));
    }
    at_work.sort_unstable();
    for next in at_work.windows(2) {
        assert!(next[0].1 <= next[1].0, "two plugins ran at once: {at_work:?}");
    }
}

#[test]
fn a_daemon_hands_over_beside_a_stuck_plugin_and_carries_its_store() {
    let (mut daemon, _disks) = beside(&["stuck"], &[]);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let saved = saved_when(&daemon, "stuck", "the new daemon to load the plugin", |saved| {
        saved["global"]["loads"] == 2
    });
    assert_eq!(saved["global"]["reading"], true, "the store was not carried");
    assert_eq!(saved["global"].get("read"), None);
    make(&mut daemon.connect(), create("work", in_new_tab("t2")));
    heard_by_the_bystander(&daemon, "work");
}

#[test]
fn a_stuck_plugin_goes_on_once_the_handoff_that_left_it_behind_has_failed() {
    let (mut daemon, disks) =
        beside(&["stuck"], &[("ZENO_DAEMON_HANDOFF_FAULT", "exit-before-ready")]);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    disks.into_iter().for_each(HeldFile::release);
    let saved = saved_when(&daemon, "stuck", "the stuck plugin to go on", |saved| {
        saved["global"]["opened:stick"] == true
    });
    assert_eq!(
        (&saved["global"]["read"], &saved["global"]["loads"]),
        (&"contents".into(), &1.into())
    );
}

#[test]
fn a_stuck_plugin_is_turned_off_and_on_and_its_old_code_does_nothing_more() {
    let (daemon, disks) = beside(&["stuck"], &[]);
    let mut control = daemon.connect();
    let disable = S::DisablePlugin(DisablePlugin { name: "stuck".into(), all_user: false });
    assert_eq!(health(&plugins(&mut control, disable), "stuck"), proto::PluginHealth::Disabled);
    let enable = S::EnablePlugin(EnablePlugin { name: "stuck".into() });
    assert_eq!(health(&plugins(&mut control, enable), "stuck"), proto::PluginHealth::Running);

    disks.into_iter().for_each(HeldFile::release);
    make(&mut control, create("work", in_new_tab("t2")));
    let saved = saved_when(&daemon, "stuck", "the new code to hear of the pane", |saved| {
        saved["global"]["opened:work"] == true
    });
    assert_eq!(saved["global"]["loads"], 2);
    assert_eq!(saved["global"].get("read"), None, "the old code wrote to the store");
}

#[test]
fn a_plugin_loaded_again_while_stuck_hears_what_its_old_code_had_not() {
    let (daemon, _disks) = beside(&["stuck"], &[]);
    let mut control = daemon.connect();
    make(&mut control, create("work", in_new_tab("t2")));
    heard_by_the_bystander(&daemon, "work");
    // A plugin that does not listen for `config.changed` loads again with its new settings.
    let turn_off = pane(proto::pane_request::Request::SetPluginSettings(
        proto::pane_request::SetPluginSettings {
            pane: "stick".to_string(),
            plugin: "stuck".to_string(),
            set_json: [("enabled".to_string(), "false".to_string())].into_iter().collect(),
            unset: Vec::new(),
        },
    ));
    expect(&mut control, turn_off, proto::Outcome::Done);
    saved_when(&daemon, "stuck", "the new code to hear of the pane", |saved| {
        saved["global"]["opened:work"] == true
    });
}

/// A handler whose last act is the call it is stuck in, so none of its Lua runs after that.
#[test]
fn what_a_stuck_plugins_old_code_emitted_reaches_nobody_once_it_is_replaced() {
    const INIT: &str = r#"
zeno.on("pane.opened", function(ev)
  if ev.pane ~= "stick" then return end
  zeno.emit("late", "read", {})
  zeno.fs.read("~/late")
end)
"#;
    const LISTENER: &str = r#"
zeno.on("plugin.late.late.read", function() zeno.store:set("told", true) end)
zeno.on("pane.opened", function(ev) zeno.store:set("opened:" .. ev.pane, true) end)
"#;
    let manifest = "name = \"late\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";
    let listener = "name = \"listener\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[
            ("late", &[("plugin.toml", manifest), ("init.lua", INIT)]),
            ("listener", &[("plugin.toml", listener), ("init.lua", LISTENER)]),
        ],
    );
    let disk = HeldFile::new(&daemon, "late");
    let mut control = daemon.connect();
    make(&mut control, create("stick", in_new_tab("t1")));
    disk.until_read();
    plugins(&mut control, S::DisablePlugin(DisablePlugin { name: "late".into(), all_user: false }));
    plugins(&mut control, S::EnablePlugin(EnablePlugin { name: "late".into() }));

    disk.release();
    // The old code ends in its own time, and is to be done before the pane that comes next.
    std::thread::sleep(std::time::Duration::from_millis(300));
    make(&mut control, create("work", in_new_tab("t2")));
    let saved = saved_when(&daemon, "listener", "it to hear of the pane", |saved| {
        saved["global"]["opened:work"] == true
    });
    assert_eq!(saved["global"].get("told"), None);
}

/// Its caller was told that it failed, and may have asked the new daemon or this one again.
#[test]
fn an_action_that_waited_for_a_stuck_plugin_does_not_run_once_a_handoff_has_failed() {
    let init = format!(
        "{}{}",
        STUCK_INIT.replace("NAME", "stuck"),
        "zeno.action(\"act\", { title = \"Act\" }, function() zeno.store:set(\"acted\", true) end)"
    );
    let manifest = "name = \"stuck\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";
    let mut daemon = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("stuck", &[("plugin.toml", manifest), ("init.lua", &init)])],
        &[("ZENO_DAEMON_HANDOFF_FAULT", "exit-before-ready")],
    );
    let disk = HeldFile::new(&daemon, "stuck");
    let mut api = daemon.api();
    make(&mut daemon.connect(), create("stick", in_new_tab("t1")));
    disk.until_read();
    api.send(run_action("stuck.act", None, None));
    // Time for the action to reach the plugin's queue. Nothing tells of that.
    std::thread::sleep(std::time::Duration::from_millis(300));

    assert_eq!(daemon.replace(None).outcome(), proto::Outcome::Refused);
    disk.release();
    make(&mut daemon.connect(), create("work", in_new_tab("t2")));
    let saved = saved_when(&daemon, "stuck", "the stuck plugin to go on", |saved| {
        saved["global"]["opened:work"] == true
    });
    assert_eq!(saved["global"].get("acted"), None);
}

/// The handoff that gave up starts each pane's code again while it holds the session, so nothing
/// that needs the disk may keep that from happening.
#[test]
fn a_store_that_cannot_be_written_during_a_handoff_leaves_the_daemon_answering() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let text = "local ui = require('zeno.ui')
        return { content = 'rows', draw = function() return { ui.line({ { 'drawn' } }) } end }";
    let mut plugins = with_types(&[("plain", text)]);
    let init = r#"zeno.action("keep", { title = "Keep" }, function()
        zeno.fs.read("~/slow")
        zeno.store:set("kept", true)
      end)"#;
    plugins[0].files[0] = file("init.lua", init);
    pushed(&mut control, plugins, &serde_json::Value::Null);
    make_of_type(&mut control, "typed", "user.plain");
    let slow = HeldFile::new(&daemon, "slow");
    let state = state_directory(&daemon);
    std::fs::create_dir_all(&state).unwrap();
    let store = HeldFile(state.join("user.user.json.hold"));
    std::fs::write(&store.0, "").unwrap();

    // Changed once the plugins are being stopped, so that it is the handoff that saves it.
    daemon.api().send(run_action("user.keep", None, None));
    slow.until_read();
    let replacing = daemon.start_replacing(None);
    std::thread::sleep(std::time::Duration::from_millis(500));
    slow.release();
    store.until_read();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert!(answer.reason.contains("plugins did not stop"), "{}", answer.reason);
    make(&mut daemon.connect(), create("after", in_new_tab("t2")));

    store.release();
    saved_when(&daemon, "user", "the store to be written", |saved| saved["global"]["kept"] == true);
}
