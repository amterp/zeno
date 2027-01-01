//! The daemon hosting Lua plugins (`docs/lua-plugins.md`, section 20.1, step 2): a built-in
//! plugin in the data directory loads, hears what the daemon accepts, runs its timers, keeps its
//! store in a file and across a handoff, and is listed, turned off and on, and forgotten.

use std::path::PathBuf;

use proto::pane_request;
use proto::session_request::{
    DisablePlugin, EnablePlugin, ForgetPlugin, ListPlugins, PluginStatus, ReadPluginLog,
    Request as S,
};
use serde_json::Value;

use crate::linked::{join, msg, named};
use crate::support::*;

const MANIFEST: &str = "name = \"fixture\"\nversion = \"1.2.0\"\napi = \"0.3\"\nsummary = \"Writes down what it hears.\"\n";

/// Counts its loads, and writes down how the daemon started, every pane that opened or closed,
/// every message posted, and that its timer ran.
const INIT: &str = r#"
zeno.store:set("loads", (zeno.store:get("loads") or 0) + 1)
zeno.on("daemon.started", function(ev) zeno.store:set("started", ev.how) end)
zeno.on("pane.opened", function(ev) zeno.store:set("opened", ev.pane) end)
zeno.on("pane.closed", function(ev) zeno.store:set("closed", ev.pane) end)
zeno.on("msg.posted", function(ev) zeno.store:set("posted", ev.entry.post.author .. ": " .. ev.entry.post.body) end)
zeno.after("50ms", function() zeno.store:set("ticked", true) end)
"#;

const PANES_MANIFEST: &str = "name = \"panes\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Keeps an entry for every pane that opens, schedules a durable timer for the pane named
/// `late`, and writes down who closed each pane and each timer that fired.
const PANES_INIT: &str = r#"
zeno.on("pane.opened", function(ev)
  zeno.store:set("opened:" .. ev.pane, true)
  local pane = zeno.pane(ev.pane)
  if pane then pane:store():set("kept", true) end
  if ev.pane == "late" and not zeno.store:get("scheduled") then
    zeno.store:set("scheduled", true)
    zeno.schedule{ key = "late", after = "1h", pane = ev.pane }
  end
end)
zeno.on("pane.closed", function(ev) zeno.store:set("closed:" .. ev.pane, ev.by or "nobody") end)
zeno.on("timer", function(ev) zeno.store:set("fired:" .. ev.key, ev.pane or "none") end)
"#;

fn with_panes_plugin() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", PANES_MANIFEST), ("init.lua", PANES_INIT)];
    Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("panes", files)])
}

/// What `plugin` has saved, once `check` holds of it.
pub(crate) fn saved_when(
    daemon: &Daemon,
    plugin: &str,
    what: &str,
    check: impl Fn(&Value) -> bool,
) -> Value {
    until_some(what, || {
        let mut saved = state_files(daemon, plugin)
            .into_iter()
            .filter_map(|file| serde_json::from_slice::<Value>(&std::fs::read(file).ok()?).ok());
        saved.find(&check)
    })
}

/// The state file of each plugin named `plugin`.
pub(crate) fn state_files(daemon: &Daemon, plugin: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(state_directory(daemon)) else { return Vec::new() };
    let begins = format!("{plugin}.");
    let files = entries.flatten().map(|entry| entry.path()).filter(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with(&begins) && name.ends_with(".json")
    });
    files.collect()
}

fn with_fixture() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)])
}

pub(crate) fn state_directory(daemon: &Daemon) -> PathBuf {
    daemon.socket_path().with_extension("plugins").join("state")
}

/// What the fixture has saved, once `key` in it says `wanted`.
fn saved_once(daemon: &Daemon, key: &str, wanted: &Value) -> Value {
    let file = state_directory(daemon).join("fixture.builtin.json");
    until_some(&format!("the fixture to save {key} = {wanted}"), || {
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
        (saved["global"][key] == *wanted).then_some(saved)
    })
}

pub(crate) fn plugins(control: &mut Control, request: S) -> proto::Plugins {
    match expect(control, session(request), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

fn listed(control: &mut Control) -> proto::Plugins {
    plugins(control, S::ListPlugins(ListPlugins {}))
}

pub(crate) fn health(plugins: &proto::Plugins, name: &str) -> proto::PluginHealth {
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
    assert!(after.plugins[0].problem.contains("zeno plugin enable fixture"));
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
fn enabling_resyncs_the_newly_loaded_plugin_once() {
    let init = r#"
local count, found = 0, false
zeno.on("resync", function()
  count = count + 1
  found = zeno.pane("unheard") ~= nil
end)
zeno.on("pane.opened", function(ev)
  if ev.pane == "probe" then zeno.store:set("report", { count = count, found = found }) end
end)
"#;
    let fixture: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let observer: &[(&str, &str)] = &[("plugin.toml", PANES_MANIFEST), ("init.lua", init)];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("fixture", fixture), ("panes", observer)],
    );
    let mut control = daemon.connect();
    plugins(
        &mut control,
        S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false }),
    );
    make(&mut control, create("unheard", in_new_tab("t1")));

    for _ in 0..2 {
        plugins(&mut control, S::EnablePlugin(EnablePlugin { name: "fixture".into() }));
    }
    make(&mut control, create("probe", in_new_tab("t2")));

    for (plugin, expected) in [("fixture", (1, true)), ("panes", (0, false))] {
        let saved = saved_when(&daemon, plugin, "the plugin to save its report", |saved| {
            saved["global"]["report"].is_object()
        });
        let report = &saved["global"]["report"];
        assert_eq!(
            (report["count"].as_u64().unwrap(), report["found"].as_bool().unwrap()),
            expected,
            "{plugin}"
        );
    }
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
    std::fs::remove_file(state_directory(&daemon).join("fixture.builtin.json")).unwrap();

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let saved = saved_once(&daemon, "started", &"handoff".into());
    assert_eq!(saved["global"]["loads"], 2);
    assert_eq!(saved["global"]["opened"], "work", "the state was not carried");
    let mut control = daemon.connect();
    assert_eq!(health(&listed(&mut control), "fixture"), proto::PluginHealth::Running);
}

const TICKER_MANIFEST: &str = "name = \"ticker\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Asks for a new operation on the last pane that opened every 100 ms, so some are submitted
/// while a handoff holds its intents.
const TICKER_INIT: &str = r#"
local subject, ticks = nil, 0
zeno.on("pane.opened", function(ev) subject = ev.pane end)
zeno.every("100ms", function()
  local pane = subject and zeno.pane(subject)
  if not pane then return end
  ticks = ticks + 1
  zeno.post{ to = pane, operation = "tick" .. ticks, body = "tick " .. ticks }
end)
"#;

/// A daemon running the ticker with `fault` for its handoffs, ticking at a pane.
fn ticking(fault: &str) -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", TICKER_MANIFEST), ("init.lua", TICKER_INIT)];
    let daemon = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("ticker", files)],
        &[("ZENO_DAEMON_HANDOFF_FAULT", fault)],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    until_some("the ticker's first intent to be carried out", || {
        logged_by(&daemon, None).iter().any(|record| record["event"] == "verb.ended").then_some(())
    });
    daemon
}

/// The daemon log's records, those of the daemon at `pid` alone if given.
pub(super) fn logged_by(daemon: &Daemon, pid: Option<i32>) -> Vec<Value> {
    std::fs::read_to_string(daemon.root().join("daemon.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|record| pid.is_none_or(|pid| record["pid"].as_i64() == Some(i64::from(pid))))
        .collect()
}

pub(super) fn submission(record: &Value) -> u64 {
    let id = &record["submission"];
    id.as_u64().or_else(|| id.as_str()?.parse().ok()).unwrap_or_else(|| panic!("{record}"))
}

fn submissions(records: &[Value], event: &str) -> Vec<u64> {
    records.iter().filter(|record| record["event"] == event).map(submission).collect()
}

/// Holds `daemon`'s handoff where its fault pauses it, once its intents are frozen, until the
/// ticker has submitted some, and lets it go on. Answers the pid of the daemon that
/// paused and the submissions its plugin logged meanwhile.
fn submitted_while_frozen(daemon: &mut Daemon) -> (i32, Vec<u64>) {
    let old = daemon.paused();
    let from = logged_by(daemon, Some(old)).len();
    let frozen = until_some("the ticker to submit an intent while frozen", || {
        let records = logged_by(daemon, Some(old));
        Some(submissions(&records[from..], "plugin.intent")).filter(|frozen| !frozen.is_empty())
    });
    daemon.resume();
    (old, frozen)
}

/// How the posts the ticker makes from now on end, once one has.
fn endings_from_now(daemon: &Daemon) -> Vec<Value> {
    let from = logged_by(daemon, None).len();
    until_some("a post the ticker makes to end", || {
        let records = logged_by(daemon, None).split_off(from);
        let made = submissions(&records, "plugin.intent");
        let ended =
            |record: &Value| record["event"] == "verb.ended" && made.contains(&submission(record));
        let endings: Vec<Value> = records.iter().filter(|record| ended(record)).cloned().collect();
        (!endings.is_empty()).then_some(endings)
    })
}

/// A plugin's post is never asked again, so one refused as a handoff's would be lost.
#[test]
fn a_plugins_posts_are_made_until_a_handoff_freezes_them() {
    let mut daemon = ticking("pause-before-freeze");
    let held = super::handoff::HeldAtVersion::new("ticking", 1);
    let all_done = |endings: Vec<Value>, when: &str| {
        assert!(endings.iter().all(|ending| ending["outcome"] == "done"), "{when}: {endings:?}");
    };

    let replacing = daemon.start_replacing(Some(&held.program));
    held.until_asked();
    all_done(endings_from_now(&daemon), "while the program is asked its version");
    held.let_go();
    daemon.finish_replacing(replacing);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    all_done(endings_from_now(&daemon), "once the new daemon has accepted");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
}

/// The old daemon's records after the commit are withheld from the log, so its dropping them
/// cannot be read there; what can is that none of them was carried out while the handoff held
/// them.
#[test]
fn intents_submitted_while_a_handoff_exports_are_not_carried_out_by_the_old_daemon() {
    let mut daemon = ticking("pause-plugins-frozen");
    let replacing = daemon.start_replacing(None);
    let (old, frozen) = submitted_while_frozen(&mut daemon);
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    assert!(!frozen.is_empty(), "nothing was submitted while frozen");
    let records = logged_by(&daemon, Some(old));
    let carried_out: Vec<&Value> = records
        .iter()
        .filter(|record| record["event"] == "verb.ended" && record["outcome"] == "done")
        .filter(|record| frozen.contains(&submission(record)))
        .collect();
    assert!(
        carried_out.is_empty(),
        "submitted while frozen: {frozen:?}, and ended: {carried_out:?}"
    );
}

#[test]
fn intents_submitted_while_a_handoff_exports_are_carried_out_once_it_fails() {
    let mut daemon = ticking("pause-plugins-frozen,exit-before-ready");
    let replacing = daemon.start_replacing(None);
    let (old, frozen) = submitted_while_frozen(&mut daemon);
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert!(!frozen.is_empty(), "nothing was submitted while frozen");

    let records = until_some("the frozen intents to be carried out", || {
        let records = logged_by(&daemon, Some(old));
        let done = submissions(&records, "verb.ended");
        frozen.iter().all(|id| done.contains(id)).then_some(records)
    });
    // Carried out once the daemon takes messages again, not refused as the handoff's.
    let ended: Vec<&Value> = records
        .iter()
        .filter(|record| record["event"] == "verb.ended")
        .filter(|record| frozen.contains(&submission(record)))
        .collect();
    assert!(ended.iter().all(|record| record["outcome"] == "done"), "{ended:?}");
}

/// A data directory of its own with no plugins in it: the default data ships the built-in ones.
/// The records the daemon's log file holds about `name`, at `level` or above, the newest `last`.
pub(crate) fn plugin_log(control: &mut Control, name: &str, level: &str, last: u32) -> Vec<String> {
    let read = ReadPluginLog { name: name.to_string(), level: level.to_string(), last };
    match expect(control, session(S::ReadPluginLog(read)), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::PluginLog(log)) => log.lines,
        other => panic!("answered with {other:?} rather than the plugin's log"),
    }
}

/// A plugin's records are read from the daemon's own log file, filtered there, and refused while
/// the daemon's log is off.
#[test]
fn a_plugins_records_are_read_from_the_daemons_log() {
    let init = "zeno.log.warn('hello', { n = '1' })\nzeno.log.info('again', {})\n";
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    let records = until_some("the fixture's records in the log", || {
        let records = plugin_log(&mut control, "fixture", "", 100);
        records.iter().any(|line| line.contains("plugin.loaded")).then_some(records)
    });
    let events: Vec<String> = records
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["event"].to_string())
        .collect();
    assert_eq!(
        events,
        ["\"plugin.fixture.hello\"", "\"plugin.fixture.again\"", "\"plugin.loaded\""],
        "{records:?}"
    );
    assert_eq!(plugin_log(&mut control, "fixture", "warn", 100).len(), 1);
    assert_eq!(plugin_log(&mut control, "fixture", "", 1), records[2..]);
    assert!(plugin_log(&mut control, "other", "", 100).is_empty());
    let read = ReadPluginLog { name: String::new(), level: "loud".to_string(), last: 1 };
    let refused = expect(&mut control, session(S::ReadPluginLog(read)), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("not a log level"), "{}", refused.answer.reason);

    let quiet = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("fixture", files)],
        &[("ZENO_LOG", "0")],
    );
    let read = ReadPluginLog { name: "fixture".to_string(), level: String::new(), last: 100 };
    let refused =
        expect(&mut quiet.connect(), session(S::ReadPluginLog(read)), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("ZENO_LOG=0"), "{}", refused.answer.reason);
}

#[test]
fn a_daemon_whose_data_holds_no_plugins_says_so_and_runs_none() {
    let daemon = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[]);
    let mut control = daemon.connect();
    let plugins = listed(&mut control);
    assert!(plugins.running);
    assert!(plugins.plugins.is_empty(), "{plugins:?}");
    assert!(plugins.builtin.ends_with("/plugins"), "{}", plugins.builtin);
}

/// The daemon's own data ships the built-in plugins, so a daemon started on it runs them.
#[test]
fn the_default_data_runs_the_shipped_policy_plugins() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let plugins = listed(&mut control);
    let names: Vec<&str> = plugins.plugins.iter().map(|plugin| plugin.name.as_str()).collect();
    assert_eq!(names, zeno_core::plugin_code::BUILTIN_PLUGINS, "{plugins:?}");
    for plugin in &plugins.plugins {
        assert_eq!(plugin.health(), proto::PluginHealth::Running, "{plugin:?}");
    }
}

#[test]
fn a_built_in_plugin_that_cannot_be_read_is_listed_as_failed_beside_the_others() {
    let broken: &[(&str, &str)] = &[("plugin.toml", "name = \"broken\"\n")];
    let fine: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("broken", broken), ("fixture", fine)],
    );
    let mut control = daemon.connect();
    let plugins = listed(&mut control);
    assert_eq!(health(&plugins, "fixture"), proto::PluginHealth::Running);
    assert_eq!(health(&plugins, "broken"), proto::PluginHealth::Failed);

    // Installed, so its state is what it runs on once fixed.
    let forget = session(S::ForgetPlugin(ForgetPlugin { name: "broken".into() }));
    let refused = expect(&mut control, forget, proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("could not be loaded"), "{}", refused.answer.reason);
}

#[test]
fn a_pane_that_ends_for_good_takes_its_entries_and_says_who_closed_it() {
    let daemon = with_panes_plugin();
    let mut control = daemon.connect();
    assert_eq!(health(&listed(&mut control), "panes"), proto::PluginHealth::Running);

    // It waits for a line, so its entry is saved before it can exit.
    let ending = pane_request::Create {
        command: Some("read line; exit 4".into()),
        ..create("ending", in_new_tab("t1"))
    };
    make(&mut control, ending);
    saved_when(&daemon, "panes", "ending's entry", |saved| {
        saved["panes"]["ending"]["kept"] == true
    });
    daemon.type_into("ending", "go");
    // It exited, so no reopen can bring it back.
    saved_when(&daemon, "panes", "ending's entry to go once it closes", |saved| {
        saved["global"]["closed:ending"].is_string()
            && saved["panes"].get("ending").is_none()
            && saved["closed_panes"].get("ending").is_none()
    });

    make(&mut control, create("asker", in_new_tab("t2")));
    make(&mut control, create("closed", in_new_tab("t3")));
    expect(&mut control, close_request_by("closed", "asker"), proto::Outcome::Done);
    saved_when(&daemon, "panes", "closed to be closed by asker", |saved| {
        saved["global"]["closed:closed"] == "asker"
    });
}

#[test]
fn a_restarted_daemon_tells_each_pane_it_brings_back_and_holds_their_timers_until_then() {
    let mut daemon = with_panes_plugin();
    let mut control = daemon.connect();
    for (index, name) in ["a", "b", "c", "late"].into_iter().enumerate() {
        make(&mut control, create(name, in_new_tab(&format!("t{index}"))));
    }
    saved_when(&daemon, "panes", "the timer to be scheduled", |saved| {
        saved["timers"].as_array().is_some_and(|timers| !timers.is_empty())
    });
    crate::persistence::stop(&mut daemon, &mut control);
    // Forgets the openings it heard, so that only the restore's can write them again.
    let file = state_directory(&daemon).join("panes.builtin.json");
    let mut before: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    // Due while the daemon is down.
    before["timers"][0]["at_ms"] = 1.into();
    before["global"].as_object_mut().unwrap().retain(|key, _| !key.starts_with("opened:"));
    std::fs::write(&file, serde_json::to_vec(&before).unwrap()).unwrap();

    daemon.restart();
    let mut control = daemon.connect();
    crate::persistence::until_restored(&mut control, 4);
    let saved = saved_when(&daemon, "panes", "the timer to fire", |saved| {
        saved["global"]["fired:late"].is_string()
    });
    assert_eq!(saved["global"]["fired:late"], "late", "{saved}");
    for name in ["a", "b", "c", "late"] {
        assert_eq!(saved["global"][format!("opened:{name}")], true, "{name}: {saved}");
    }
}

const INTENTS_MANIFEST: &str = "name = \"asker\"\nversion = \"1.0.0\"\napi = \"0.8\"\n";

/// Carries out what a message tells it, `<verb> <pane> [label]`, and writes down every
/// `intent.ended` it hears as `label:step:outcome:reason[:guard][:already]`, and every call that
/// ended as it returned, in the same form, under `answered`. The label is the operation's name
/// unless the verb names its operation otherwise.
const INTENTS_INIT: &str = r#"
local labels = {}
local function named(label, operation)
  labels[operation] = label
  return operation
end
local function said(label, ended)
  return label .. ":" .. ended.step .. ":" .. ended.outcome .. ":" .. (ended.reason or "")
    .. (ended.guard and (":" .. ended.guard) or "") .. (ended.already and ":already" or "")
end
local function answered(label, intent)
  if not intent.outcome then return end
  local list = zeno.store:get("answered") or {}
  list[#list + 1] = said(label, intent)
  zeno.store:set("answered", list)
end
zeno.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  local verb, pane, op = words[1], zeno.pane(words[2] or ""), words[3]
  if not pane then return end
  if verb == "compact" then
    answered(op, pane:compact{ operation = op, then_prompt = "carry on" })
  elseif verb == "plain" then
    answered(op, pane:compact{ operation = op })
  elseif verb == "guarded" then
    answered(op, pane:compact{ operation = op, expect = { context_generation = 99 } })
  elseif verb == "this-work" then
    answered(op, pane:compact{ operation = op, expect = { work = pane.work.number } })
  elseif verb == "other-work" then
    answered(op, pane:compact{ operation = op, expect = { work = pane.work.number + 1 } })
  elseif verb == "cancel" then
    pane:cancel(op)
  elseif verb == "type" then
    answered(op, pane:type_line("hello there", { operation = op }))
  elseif verb == "type-unrested" then
    answered(op, pane:type_line("hello there", { operation = op, expect = { rest = false } }))
  elseif verb == "hurry" then
    answered(op, pane:type_line("too late", { operation = op, give_up_after = "1s" }))
  elseif verb == "close" then
    answered(op, pane:close{ operation = op, with_parent = true })
  elseif verb == "close-plain" then
    answered(op, pane:close{ operation = op, expect = pane:expect("session") })
  elseif verb == "close-stale" then
    answered(op, pane:close{ operation = op, expect = { session = "one it never had" } })
  elseif verb == "post" then
    answered(op, zeno.post{ to = pane, operation = op, delivery = 'now',
      body = "from a plugin, to its agent" })
  elseif verb == "nudge" then
    for _, each in ipairs({ pane, zeno.pane(words[4] or "") }) do
      local operation = named(op, op .. ":" .. each.pane)
      answered(op, zeno.post{ to = each, operation = operation, unless = { "pending" },
        body = "nudged" })
    end
  elseif verb == "nudge-reused" then
    for _, each in ipairs({ pane, zeno.pane(words[4] or "") }) do
      answered(op .. ":" .. each.pane, zeno.post{ to = each, operation = op, body = "reused" })
    end
  elseif verb == "post-stale" then
    answered(op, zeno.post{ to = pane, operation = op, expect = { context_generation = 99 },
      body = "never posted" })
  elseif verb == "post-group" then
    answered(op, zeno.post{ group = "g", to = { "b" }, operation = op, options = { "Yes", "No" },
      body = "from a plugin, to b" })
  elseif verb == "post-stranger" then
    answered(op, zeno.post{ group = "g", to = { "stranger" }, operation = op,
      body = "never posted" })
  elseif verb == "parent" then
    local parent = pane.parent or "gone"
    answered(op, zeno.post{ to = parent, between = { pane.pane, parent }, about = pane,
      operation = op, body = "your helper needs you" })
  elseif verb == "strangers" then
    answered(op, zeno.post{ to = words[4], between = { pane.pane, words[4] }, operation = op,
      body = "to a stranger", unless = words[5] and { words[5] } or nil })
  elseif verb == "stale-parent" then
    answered(op, zeno.post{ to = pane.parent, between = { pane.pane, pane.parent }, about = pane,
      operation = op, body = "obsolete notice",
      expect = zeno.store:get("first_expect") })
  elseif verb == "person" then
    -- Named for the dialog, so that the person is told of each dialog once.
    local operation = named(op, "dialog:" .. pane.pane .. ":" .. (pane.block and pane.block.number or "none"))
    -- With no dialog, the guard names a block the pane is not at.
    local expect = pane.block and pane:expect("block") or { block = 0 }
    answered(op, zeno.post{ to = "@human", track_reply = true, about = pane, expect = expect,
      operation = operation, body = "an agent is at a dialog" })
  elseif verb == "ask" then
    answered(op, zeno.post{ to = "@human", track_reply = true, group = "g",
      about = pane, operation = op, body = "over budget",
      options = { "Yes", "No" }, recommended = "No", data = { limit = 3 } })
  elseif verb == "ask-by-callsign" then
    answered(op, zeno.post{ to = "@human", track_reply = true, about = pane.callsign, operation = op,
      body = "while working", options = { "Yes", "No" } })
  elseif verb == "unheld-banner" then
    answered(op, zeno.post{ to = "@human", track_reply = true, about = pane, operation = op,
      body = op, expect = { holding = false } })
  elseif verb == "unheld-post" then
    answered(op, zeno.post{ group = "g", to = "b", about = pane, operation = op, body = op,
      expect = { holding = false } })
  elseif verb == "wake" then
    local stale = { group = "g", member = "b", first = 999, revision = "0:0:0" }
    answered(op, zeno.ring{ member = "b", group = "g", expect = { holding = stale },
      operation = op })
  end
end)
zeno.on("pane.state", function(ev)
  if ev.pane ~= "h1" then return end
  local pane = zeno.pane(ev.pane)
  if not pane or (pane.state ~= "idle" and pane.state ~= "blocked") then return end
  local revision = pane.block and pane.block.number or 0
  if not zeno.store:get("first_lifecycle") then
    zeno.store:set("first_lifecycle", revision)
    zeno.store:set("first_expect", pane:expect("block"))
  end
  zeno.store:set("latest_lifecycle", revision)
end)
zeno.on("msg.answered", function(ev)
  -- Fails the first time, so that the answer is told again when the plugin next loads.
  if not zeno.store:get("banner_failed") then
    zeno.store:set("banner_failed", true)
    error("asked to fail once")
  end
  local heard = zeno.store:get("banner") or {}
  heard[#heard + 1] = table.concat(
    { ev.operation, ev.pane, ev.answer or ev.reply, ev.data.limit, ev.group, ev.question }, ":")
  zeno.store:set("banner", heard)
  zeno.log.info("banner_heard")
end)
zeno.on("intent.ended", function(ev)
  local label = labels[ev.operation] or ev.operation
  local done = zeno.store:get("done") or {}
  done[#done + 1] = said(label, ev)
  zeno.store:set("done", done)
  local about = zeno.store:get("about") or {}
  about[#about + 1] = label .. ":" .. (ev.pane or "")
  zeno.store:set("about", about)
  local pane = ev.pane and zeno.pane(ev.pane)
  local pending = zeno.store:get("pending_as_ended") or {}
  pending[#pending + 1] = label .. ":" .. (pane and #pane.pending or "none")
  zeno.store:set("pending_as_ended", pending)
end)
"#;

/// A daemon with the fake agent idle in `p1`, and the `asker` plugin listening to group `g`.
fn with_an_asker() -> (Daemon, Control) {
    let files: &[(&str, &str)] = &[("plugin.toml", INTENTS_MANIFEST), ("init.lua", INTENTS_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("asker", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    for name in ["a", "b"] {
        let join = proto::msg_request::Request::Join(proto::msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
        });
        expect(&mut control, said_by(name, join), proto::Outcome::Done);
    }
    (daemon, control)
}

fn said_by(name: &str, request: proto::msg_request::Request) -> proto::request::Service {
    proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(proto::msg_request::Caller {
            as_name: Some(name.to_string()),
            ..proto::msg_request::Caller::default()
        }),
        request: Some(request),
    })
}

/// Tells the `asker` plugin what to do, in a message it hears posted.
fn tell_asker(control: &mut Control, body: &str) {
    let post = proto::msg_request::Request::Post(proto::msg_request::Post {
        body: body.to_string(),
        ..Default::default()
    });
    expect(control, said_by("a", post), proto::Outcome::Done);
}

/// Every `intent.done` the asker has written down, once it has written `count`.
fn asker_heard(daemon: &Daemon, count: usize) -> Vec<String> {
    let saved =
        saved_when(daemon, "asker", &format!("the asker to hear {count} outcomes"), |saved| {
            saved["global"]["done"].as_array().is_some_and(|done| done.len() >= count)
        });
    serde_json::from_value(saved["global"]["done"].clone()).unwrap()
}

/// What the call `label` names answered as it returned, once it has answered with an ending.
fn asker_answered(daemon: &Daemon, label: &str) -> String {
    let prefix = format!("{label}:");
    let found = |saved: &Value| -> Option<String> {
        let answered: Vec<String> =
            serde_json::from_value(saved["global"]["answered"].clone()).unwrap_or_default();
        answered.into_iter().find(|said| said.starts_with(&prefix))
    };
    let saved = saved_when(daemon, "asker", &format!("the call {label} to answer"), |saved| {
        found(saved).is_some()
    });
    found(&saved).unwrap_or_default()
}

fn heard_lines(daemon: &Daemon) -> Vec<String> {
    std::fs::read_to_string(daemon.root().join("home/fake-agent-heard"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_plugins_compaction_is_typed_and_ends_once_when_its_prompt_is_taken() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "compact p1 full");
    until_some("the plugin's compaction to be queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.pending == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    until_some("the compaction to be taken and its prompt queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.pending == [i32::from(proto::PanePending::FollowUp)]).then_some(())
    });
    daemon.type_into("p1", "rest");
    assert_eq!(asker_heard(&daemon, 1), ["full:then:done:"]);
    let heard = heard_lines(&daemon);
    assert!(heard.iter().any(|line| line == "/compact"), "{heard:?}");
    assert!(heard.iter().any(|line| line == "carry on"), "{heard:?}");
}

#[test]
fn a_plugins_compaction_is_refused_cancelled_and_replaced_by_a_persons() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "guarded p1 stale");
    assert_eq!(asker_heard(&daemon, 1), ["stale:line:refused:guard:context_generation"]);

    tell_asker(&mut control, "plain p1 queued");
    tell_asker(&mut control, "cancel p1 queued");
    assert_eq!(asker_heard(&daemon, 2)[1], "queued:line:cancelled:");

    tell_asker(&mut control, "plain p1 mine");
    until_some("the plugin's compaction to be queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.pending == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    let persons = pane_request::Compact { pane: "p1".to_string(), ..Default::default() };
    expect(&mut control, pane(pane_request::Request::Compact(persons)), proto::Outcome::Done);
    assert_eq!(asker_heard(&daemon, 3)[2], "mine:line:superseded:");

    tell_asker(&mut control, "plain p1 behind");
    assert_eq!(asker_heard(&daemon, 4)[3], "behind:line:refused:pending");
}

#[test]
fn a_guard_that_gives_an_episodes_number_holds_only_in_that_episode() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "other-work p1 other");
    assert_eq!(asker_heard(&daemon, 1), ["other:line:refused:guard:work"]);

    tell_asker(&mut control, "this-work p1 this");
    until_some("the guarded compaction to be queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.pending == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    tell_asker(&mut control, "cancel p1 this");
    assert_eq!(asker_heard(&daemon, 2)[1], "this:line:cancelled:");
}

/// A line's guard on an episode is checked as the line is about to be typed, outside the pane's
/// record. When it fails there, the pane stops showing the line pending before the plugin hears
/// that it ended.
#[test]
fn a_line_refused_for_an_episode_leaves_pending_before_its_ending_is_heard() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "type-unrested p1 late");
    until_some("the line to be queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        p1.pending.contains(&(proto::PanePending::Line as i32)).then_some(())
    });
    let mut api = daemon.api();
    api.subscribe(&[zeno_api::Topic::Panes]);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    api.event_matching("the refused line to leave pending", |event| {
        matches!(&event.event, Some(zeno_api::event::Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.pane == "p1"
                && pane.rest.is_some() && pane.pending.is_empty()))
    });
    assert_eq!(asker_heard(&daemon, 1), ["late:line:refused:guard:rest"]);
    let saved = saved_when(&daemon, "asker", "the asker to note what was pending", |saved| {
        saved["global"]["pending_as_ended"].is_array()
    });
    assert_eq!(saved["global"]["pending_as_ended"], serde_json::json!(["late:0"]));
    let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1").unwrap();
    assert!(p1.pending.is_empty(), "{:?}", p1.pending);
}

#[test]
fn a_plugins_line_is_typed_once_its_agent_is_ready_or_given_up_when_it_never_is() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "hurry p1 late");
    assert_eq!(asker_heard(&daemon, 1), ["late:line:gave_up:not_ready"]);

    tell_asker(&mut control, "type p1 hello");
    until_some("the line to be queued", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        p1.pending.contains(&(proto::PanePending::Line as i32)).then_some(())
    });
    // Proving a negative: a queued line has the doorbell look at once, and nothing holds it back
    // but the agent's being at work.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!heard_lines(&daemon).iter().any(|line| line == "hello there"), "typed at work");
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    assert_eq!(asker_heard(&daemon, 2)[1], "hello:line:done:");
    let heard = heard_lines(&daemon);
    assert!(heard.iter().any(|line| line == "hello there"), "{heard:?}");
    assert!(!heard.iter().any(|line| line == "too late"), "{heard:?}");
}

#[test]
fn a_plugin_closes_only_a_helper_whose_parent_has_closed() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, helper("h1", "p1", in_new_tab("t2")));
    daemon.run_agent("h1");
    tell_asker(&mut control, "close h1 early");
    assert_eq!(asker_heard(&daemon, 1), ["early:line:refused:busy"]);

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    tell_asker(&mut control, "close h1 orphan");
    assert_eq!(asker_heard(&daemon, 2)[1], "orphan:line:done:");
    let closed = snapshot(&mut control).closed;
    assert!(
        closed.iter().any(|closed| closed.pane == "h1" && closed.closed_with_parent),
        "{closed:?}"
    );

    crate::reopen::reopened(&mut control, "p1", "t9");
    until_some("the helper to come back with its parent", || {
        let panes = snapshot(&mut control).panes;
        panes.iter().any(|pane| pane.pane == "h1").then_some(())
    });
}

/// A close `with_parent` holds off while an agent may still be starting in the orphan, whatever
/// the call expects: the daemon checks that itself.
#[test]
fn a_close_with_parent_of_an_orphan_whose_agent_is_starting_is_refused_busy() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, helper("h1", "p1", in_new_tab("t2")));
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    tell_asker(&mut control, "close h1 starting");
    assert_eq!(asker_heard(&daemon, 1), ["starting:line:refused:busy"]);
    assert!(snapshot(&mut control).panes.iter().any(|pane| pane.pane == "h1"), "still open");
}

/// A plain close closes any pane the plugin names, while its guards hold.
#[test]
fn a_plugin_closes_a_pane_that_is_as_it_expects() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, create("p2", in_new_tab("t2")));
    tell_asker(&mut control, "close-stale p2 stale");
    assert_eq!(asker_heard(&daemon, 1), ["stale:line:refused:guard:session"]);
    tell_asker(&mut control, "close-plain p2 plain");
    assert_eq!(asker_heard(&daemon, 2)[1], "plain:line:done:");
    assert!(!snapshot(&mut control).panes.iter().any(|pane| pane.pane == "p2"), "closed");
}

/// Every message in `group` by Zeno, as `body [via plugin]`.
fn zenos_in(control: &mut Control, group: &str) -> Vec<String> {
    use proto::msg_answer::entry::What;
    crate::claude_code_wake_socket::entries_of(control, group)
        .into_iter()
        .filter_map(|entry| match entry.what {
            Some(What::Post(message)) if message.author == "@zeno" => {
                Some(format!("{} [{}]", message.body, message.via_plugin.unwrap_or_default()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_plugins_post_is_zeno_saying_it_for_the_plugin_while_its_guards_hold() {
    let (daemon, mut control) = with_an_asker();
    tell_asker(&mut control, "post-stale p1 stale");
    assert_eq!(asker_heard(&daemon, 1), ["stale:line:refused:guard:context_generation"]);
    tell_asker(&mut control, "post p1 alone");
    assert_eq!(asker_heard(&daemon, 2)[1], "alone:line:done:");
    tell_asker(&mut control, "post-group p1 grouped");
    assert_eq!(asker_heard(&daemon, 3)[2], "grouped:line:done:");
    tell_asker(&mut control, "post-stranger p1 stranger");
    assert_eq!(asker_heard(&daemon, 4)[3], "stranger:line:refused:not_member");

    assert_eq!(zenos_in(&mut control, "g"), ["from a plugin, to b [asker]"]);
    let questions: Vec<Vec<String>> = crate::claude_code_wake_socket::entries_of(&mut control, "g")
        .into_iter()
        .filter_map(|entry| match entry.what {
            Some(proto::msg_answer::entry::What::Post(message)) => Some(message.options),
            _ => None,
        })
        .filter(|answers| !answers.is_empty())
        .collect();
    assert_eq!(questions, [["Yes", "No"]]);
    // A group of the agent alone is named for its callsign.
    let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1").unwrap();
    let alone = p1.callsign.unwrap();
    assert_eq!(zenos_in(&mut control, &alone), ["from a plugin, to its agent [asker]"]);
}

#[test]
fn a_banner_can_name_a_working_pane_by_its_callsign() {
    let (daemon, mut control) = with_an_asker();
    daemon.set_agent_state("p1", proto::AgentState::Working);
    tell_asker(&mut control, "ask-by-callsign p1 running");
    assert_eq!(asker_heard(&daemon, 1), ["running:line:done:"]);
}

/// Each pane is an operation of its own, so the plugin puts the pane in the name, and one name
/// used for a second pane is refused.
#[test]
fn two_panes_nudged_in_one_handler_are_each_posted_and_end_for_their_own_pane() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p2");
    tell_asker(&mut control, "nudge p1 nudge p2");
    assert_eq!(asker_heard(&daemon, 2), ["nudge:line:done:", "nudge:line:done:"]);
    let saved = saved_when(&daemon, "asker", "the asker to note both panes", |saved| {
        saved["global"]["about"].as_array().is_some_and(|about| about.len() >= 2)
    });
    let mut about: Vec<String> = serde_json::from_value(saved["global"]["about"].clone()).unwrap();
    about.sort();
    assert_eq!(about, ["nudge:p1", "nudge:p2"]);
    for pane in ["p1", "p2"] {
        let callsign = snapshot(&mut control)
            .panes
            .into_iter()
            .find(|each| each.pane == pane)
            .and_then(|each| each.callsign)
            .unwrap();
        assert_eq!(zenos_in(&mut control, &callsign), ["nudged [asker]"], "{pane}");
    }

    tell_asker(&mut control, "nudge-reused p1 reused p2");
    assert_eq!(asker_answered(&daemon, "reused:p2"), "reused:p2:line:refused:operation_reused");
}

const NAMING_MANIFEST: &str = "name = \"naming\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Once `builder` is in `g`, writes down its pane and posts it a guarded nudge by that name.
const NAMING_INIT: &str = r#"
local posted = false
zeno.on("intent.ended", function(ev) zeno.store:set("done", tostring(ev.pane)) end)
zeno.every("100ms", function()
  local group = zeno.group("g")
  if posted or not group then return end
  for _, member in ipairs(group.members) do
    if member == "builder" then
      posted = true
      local pane = zeno.pane(member)
      zeno.store:set("member", pane and pane.pane or "missing")
      local ok, intent = pcall(zeno.post, {
        group = "g", to = "builder", unless = { "pending" }, operation = "nudge",
        body = "compact soon",
      })
      local submitted = ok and type(intent) == "table" and math.type(intent.submission) == "integer"
      zeno.store:set("posted", submitted and "id" or tostring(intent))
    end
  end
end)
"#;

#[test]
fn a_guarded_post_to_a_member_joined_under_its_own_name_is_about_its_pane() {
    let files: &[(&str, &str)] = &[("plugin.toml", NAMING_MANIFEST), ("init.lua", NAMING_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("naming", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let join = proto::msg_request::Join { name: Some("builder".into()), group: Some("g".into()) };
    let joined = proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(proto::msg_request::Caller { pane: Some("p1".into()), ..Default::default() }),
        request: Some(proto::msg_request::Request::Join(join)),
    });
    expect(&mut control, joined, proto::Outcome::Done);

    let saved = saved_when(&daemon, "naming", "the nudge to builder to end", |saved| {
        saved["global"]["done"].is_string()
    });
    let global = &saved["global"];
    assert_eq!(global["member"], "p1", "{saved}");
    assert_eq!(global["posted"], "id", "{saved}");
    assert_eq!(global["done"], "p1", "{saved}");
}

#[test]
fn a_hook_read_refuses_a_notice_using_the_previous_holding() {
    guarded_notice_after_hook_read(false);
}

#[test]
fn a_saved_notice_can_be_acknowledged_after_a_hook_read_moves_its_guard() {
    guarded_notice_after_hook_read(true);
}

fn guarded_notice_after_hook_read(post_before_read: bool) {
    use crate::linked::{join, msg, named, post};
    use proto::msg_request::{Caller, Read, Request, read::Hook};

    let init = r#"
local function said(ended)
  return ended.outcome .. ":" .. (ended.reason or "") .. (ended.guard and (":" .. ended.guard) or "")
    .. (ended.already and ":already" or "")
end
zeno.on("msg.holding", function(ev)
  local held = ev.holding
  if ev.member ~= "worker" or not held or not held.revision or zeno.store:get("guard") then return end
  -- The ring moves the revision once more.
  if held.wake ~= "rung" then return end
  zeno.store:set("guard", { group = held.group, member = held.member, first = held.first,
    revision = held.revision })
end)
zeno.on("msg.posted", function(ev)
  if ev.entry.post.body == "send the saved notice" or ev.entry.post.body == "retry with new wording" then
    local body = ev.entry.post.body == "send the saved notice" and "the old brief is still unread" or "a newer draft"
    local intent = zeno.post{ group = "g", to = "director", body = body,
      expect = { holding = zeno.store:get("guard") }, operation = "guarded:old" }
    if intent.outcome then zeno.store:set("answered", said(intent)) end
  end
end)
zeno.on("intent.ended", function(ev)
  local receipts = zeno.store:get("receipts") or {}
  receipts[#receipts + 1] = said(ev)
  zeno.store:set("receipts", receipts)
end)
"#;
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("fixture", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let worker = Caller { pane: Some("p1".into()), ..Caller::default() };
    let director = named("director");
    join(&mut control, &director, "director", "g");
    join(&mut control, &director, "director", "control");
    join(&mut control, &worker, "worker", "g");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    expect(&mut control, post(&director, Some("g"), &["worker"], "a brief"), proto::Outcome::Done);
    saved_when(&daemon, "fixture", "the original holding", |saved| {
        saved["global"]["guard"].is_object()
    });
    let fire = || post(&director, Some("control"), &[], "send the saved notice");
    if post_before_read {
        expect(&mut control, fire(), proto::Outcome::Done);
        let saved = saved_when(&daemon, "fixture", "the first receipt", |saved| {
            saved["global"]["receipts"][0].is_string()
        });
        assert_eq!(saved["global"]["receipts"][0], "done:");
    }
    expect(
        &mut control,
        msg(&worker, Request::Read(Read { hook: Hook::AtWork as i32, ..Read::default() })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        post(&director, Some("control"), &[], "retry with new wording"),
        proto::Outcome::Done,
    );
    if post_before_read {
        // The same operation, so answered from the post already made, guard or no guard.
        let saved = saved_when(&daemon, "fixture", "the repeat to be answered", |saved| {
            saved["global"]["answered"].is_string()
        });
        assert_eq!(saved["global"]["answered"], "done::already");
        assert_eq!(saved["global"]["receipts"].as_array().map(Vec::len), Some(1), "{saved}");
    } else {
        let saved = saved_when(&daemon, "fixture", "the old notice to end", |saved| {
            saved["global"]["receipts"][0].is_string()
        });
        assert_eq!(saved["global"]["receipts"][0], "refused:guard:holding");
    }
    let notices = zenos_in(&mut control, "g");
    if post_before_read {
        assert_eq!(notices, ["the old brief is still unread [fixture]"]);
    } else {
        assert!(notices.is_empty(), "{notices:?}");
    }
}

const HOLDINGS_MANIFEST: &str = "name = \"holdings\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Writes down every `msg.holding` as `member:wake`, and what `zeno.holding{ group = "g" }` answered then.
const HOLDINGS_INIT: &str = r#"
zeno.on("msg.holding", function(ev)
  local heard = zeno.store:get("heard") or {}
  heard[#heard + 1] = ev.member .. ":" .. (ev.holding and ev.holding.wake or "nothing")
  zeno.store:set("heard", heard)
  local now = {}
  for _, each in ipairs(zeno.holding{ group = "g" }) do
    now[#now + 1] = each.member .. ":" .. each.wake .. ":" .. each.pane
  end
  zeno.store:set("now", now)
end)
"#;

#[test]
fn a_plugin_hears_what_a_member_holds_unread_until_it_reads() {
    let files: &[(&str, &str)] = &[("plugin.toml", HOLDINGS_MANIFEST), ("init.lua", HOLDINGS_INIT)];
    let daemon =
        Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("holdings", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let in_pane = proto::msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    let in_p1 = |request| {
        proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(in_pane.clone()),
            request: Some(request),
        })
    };
    let join = proto::msg_request::Join { name: None, group: Some("g".into()) };
    expect(&mut control, in_p1(proto::msg_request::Request::Join(join)), proto::Outcome::Done);
    let join = proto::msg_request::Join { name: Some("a".into()), group: Some("g".into()) };
    expect(
        &mut control,
        said_by("a", proto::msg_request::Request::Join(join)),
        proto::Outcome::Done,
    );
    // Once typing is quiet, only the post's delivery mode should hold the wake.
    daemon.advance(std::time::Duration::from_secs(3));
    let post = proto::msg_request::Post {
        body: "for the agent at work".into(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    };
    expect(
        &mut control,
        said_by("a", proto::msg_request::Request::Post(post)),
        proto::Outcome::Done,
    );
    let save_delay = std::time::Duration::from_secs(1);
    daemon.advance(save_delay);

    let list = |saved: &Value, key: &str| -> Vec<String> {
        serde_json::from_value(saved["global"][key].clone()).unwrap_or_default()
    };
    let saved = saved_when(&daemon, "holdings", "a wake held for the agent at work", |saved| {
        list(saved, "heard").last().is_some_and(|last| last.ends_with(":pending"))
    });
    let now = list(&saved, "now");
    assert_eq!(now.len(), 1, "{now:?}");
    assert!(now[0].ends_with(":pending:p1"), "{now:?}");

    let read = proto::msg_request::Read { group: Some("g".into()), ..Default::default() };
    expect(&mut control, in_p1(proto::msg_request::Request::Read(read)), proto::Outcome::Done);
    daemon.advance(save_delay);
    let saved = saved_when(&daemon, "holdings", "the read to end the holding", |saved| {
        list(saved, "heard").last().is_some_and(|last| last.ends_with(":nothing"))
    });
    assert!(list(&saved, "now").is_empty(), "{saved}");
}

/// A post that expects its pane to hold nothing unread is refused while it holds something,
/// whichever route the post takes.
#[test]
fn a_post_expecting_no_holding_waits_for_its_pane_to_read() {
    use crate::linked::{in_pane, post};
    use proto::msg_request::{Read, Request};

    let (daemon, mut control) = with_an_asker();
    join(&mut control, &in_pane("p1"), "worker", "h");
    join(&mut control, &named("c"), "c", "h");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let unread = post(&named("c"), Some("h"), &["worker"], "unread");
    expect(&mut control, unread, proto::Outcome::Done);
    tell_asker(&mut control, "unheld-banner p1 banner-held");
    assert_eq!(asker_heard(&daemon, 1), ["banner-held:line:refused:guard:holding"]);
    tell_asker(&mut control, "unheld-post p1 post-held");
    assert_eq!(asker_heard(&daemon, 2)[1], "post-held:line:refused:guard:holding");

    let read = Request::Read(Read { group: Some("h".into()), ..Default::default() });
    expect(&mut control, msg(&in_pane("p1"), read), proto::Outcome::Done);
    tell_asker(&mut control, "unheld-banner p1 banner-read");
    assert_eq!(asker_heard(&daemon, 3)[2], "banner-read:line:done:");
    tell_asker(&mut control, "unheld-post p1 post-read");
    assert_eq!(asker_heard(&daemon, 4)[3], "post-read:line:done:");
    assert_eq!(zenos_in(&mut control, "g"), ["post-read [asker]"]);
}

/// The groups of exactly two members, other than the asker's own `g`.
fn pairs(control: &mut Control) -> Vec<String> {
    let groups = proto::msg_request::Request::Groups(proto::msg_request::Groups {});
    let groups = expect(control, msg(&named("a"), groups), proto::Outcome::Done).answer;
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Groups(groups)),
        ..
    })) = groups.detail
    else {
        panic!("the groups answered with {:?}", groups.detail)
    };
    let pairs = groups.groups.into_iter().filter(|group| group.group != "g");
    pairs.filter(|group| group.members.len() == 2).map(|group| group.group).collect()
}

/// A post `between` two who share no conversation makes theirs only when it is posted: one its
/// guard refuses leaves no group behind.
#[test]
fn a_refused_post_between_strangers_makes_them_no_conversation() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p2");
    daemon.set_agent_state("p2", proto::AgentState::Working);
    until_some("p2 to read working", || {
        let p2 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p2")?;
        (p2.agent_state() == proto::AgentState::Working).then_some(())
    });
    tell_asker(&mut control, "strangers p1 busy p2 out_of_reach");
    assert_eq!(asker_heard(&daemon, 1), ["busy:line:refused:guard:out_of_reach"]);
    assert_eq!(pairs(&mut control), Vec::<String>::new());

    tell_asker(&mut control, "strangers p1 told p2");
    assert_eq!(asker_heard(&daemon, 2)[1], "told:line:done:");
    let made = pairs(&mut control);
    let [pair] = made.as_slice() else { panic!("one group of the two: {made:?}") };
    assert_eq!(zenos_in(&mut control, pair), ["to a stranger [asker]"]);
}

#[test]
fn a_plugin_tells_a_helpers_parent_and_the_person_once_per_dialog() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, helper("h1", "p1", in_new_tab("t2")));
    daemon.run_agent("h1");
    // A pane with no parent: the test plugin names somebody no machine here knows.
    tell_asker(&mut control, "parent p1 no-parent");
    assert_eq!(asker_heard(&daemon, 1), ["no-parent:line:gave_up:unreachable"]);
    tell_asker(&mut control, "parent h1 told");
    assert_eq!(asker_heard(&daemon, 2)[1], "told:line:done:");
    // The post went in the conversation between the helper and its parent.
    let made = pairs(&mut control);
    let [pair] = made.as_slice() else { panic!("one group of the two: {made:?}") };
    assert_eq!(zenos_in(&mut control, pair), ["your helper needs you [asker]"]);

    tell_asker(&mut control, "person h1 idle");
    assert_eq!(asker_heard(&daemon, 3)[2], "idle:line:refused:guard:block");
    daemon.set_agent_state("h1", proto::AgentState::Blocked);
    until_some("the helper to read blocked", || {
        let h1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "h1")?;
        (h1.agent_state() == proto::AgentState::Blocked).then_some(())
    });
    tell_asker(&mut control, "person h1 first");
    assert_eq!(asker_heard(&daemon, 4)[3], "first:line:done:");
    // The same dialog, so the same operation: answered from what the first did, telling no one.
    tell_asker(&mut control, "person h1 second");
    assert_eq!(asker_answered(&daemon, "second"), "second:line:done::already");

    tell_asker(&mut control, "wake p1 stale");
    let heard = asker_heard(&daemon, 5);
    assert_eq!(heard[4], "stale:line:refused:guard:holding", "{heard:?}");
}

/// The person's answer to a banner reaches the plugin that raised it with the banner's operation,
/// pane and data, which the group's log keeps. A listener that failed hears it again when the
/// plugin next loads, and one that ran does not.
#[test]
fn the_persons_answer_to_a_banner_reaches_its_plugin_until_a_listener_has_run_for_it() {
    use crate::persistence::{stop, until_restored};
    use proto::msg_answer::entry::What;

    let (mut daemon, mut control) = with_an_asker();
    let human = proto::msg_request::Caller::default();
    join(&mut control, &human, "@human", "g");
    let banners = |control: &mut Control| {
        let entries = crate::claude_code_wake_socket::entries_of(control, "g").into_iter();
        let banner = entries.filter_map(|entry| match entry.what {
            Some(What::Post(post)) if post.author == "@zeno" => Some((entry.number, post)),
            _ => None,
        });
        banner.collect::<Vec<_>>()
    };
    tell_asker(&mut control, "ask p1 budget");
    let asked = until_some("the banner in the group", || banners(&mut control).pop());
    assert_eq!(
        (asked.1.options.as_slice(), asked.1.recommended.as_deref()),
        (["Yes".to_string(), "No".to_string()].as_slice(), Some("No"))
    );

    let answer = proto::msg_request::Request::Post(proto::msg_request::Post {
        group: Some("g".to_string()),
        body: "Answer: Yes".to_string(),
        answering: Some(proto::msg_request::Answering {
            question: asked.0,
            answer: "Yes".to_string(),
        }),
        ..Default::default()
    });
    expect(&mut control, msg(&human, answer), proto::Outcome::Done);
    let logged = |daemon: &Daemon, needle: &str| {
        let mut log = following(daemon);
        let lines = log.logged_until(needle, zeno_harness::PATIENCE);
        assert!(lines.iter().any(|line| line.line.contains(needle)), "{needle} in the log");
    };
    logged(&daemon, "asked to fail once");

    // A daemon asked to stop saves its plugins' state at once, as one that is killed does not.
    stop(&mut daemon, &mut control);
    daemon.restart();
    logged(&daemon, "plugin.asker.banner_heard");
    let mut control = daemon.connect();
    stop(&mut daemon, &mut control);
    let told = serde_json::json!([format!("budget:p1:Yes:3:g:{}", asked.0)]);
    let heard = |daemon: &Daemon| {
        saved_when(daemon, "asker", "the store", |_| true)["global"]["banner"].clone()
    };
    assert_eq!(heard(&daemon), told);

    daemon.restart();
    let mut control = daemon.connect();
    // The socket answers before the panes are back, and the asker ignores an order about a pane
    // that is not.
    until_restored(&mut control, 1);
    let read = proto::msg_request::Request::Read(proto::msg_request::Read::default());
    expect(&mut control, said_by("a", read), proto::Outcome::Done);
    // A second banner ends after the plugin loaded, which is when it asked for its answers.
    tell_asker(&mut control, "ask p1 second");
    until("the second banner", || banners(&mut control).len() == 2, ());
    stop(&mut daemon, &mut control);
    assert_eq!(heard(&daemon), told, "told once more");
}

#[test]
fn a_plugin_cannot_tell_a_parent_after_its_observed_helper_revision_changes() {
    let (daemon, mut control) = with_an_asker();
    make(&mut control, helper("h1", "p1", in_new_tab("t2")));
    daemon.run_agent("h1");
    saved_when(&daemon, "asker", "the first helper observation", |saved| {
        saved["global"]["first_lifecycle"].is_number()
    });
    daemon.set_agent_state("h1", proto::AgentState::Blocked);
    saved_when(&daemon, "asker", "the next helper observation", |saved| {
        saved["global"]["latest_lifecycle"] != saved["global"]["first_lifecycle"]
    });
    tell_asker(&mut control, "stale-parent h1 expired");
    assert_eq!(asker_heard(&daemon, 1), ["expired:line:refused:guard:block"]);
}

const THRESHOLDS_MANIFEST: &str = "name = \"compaction\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\n\
    [settings]\ncompact_at = { type = \"percent\", optional = true }\n\
    nudge_at = { type = \"percent\", optional = true }\n";

/// Writes down what `pane:config()` says for every pane each time it is told its settings
/// changed, and how many times that was.
const THRESHOLDS_INIT: &str = r#"
zeno.on("config.changed", function()
  zeno.store:set("changes", (zeno.store:get("changes") or 0) + 1)
  for _, pane in ipairs(zeno.panes{ owned = true }) do
    local cfg = pane:config()
    zeno.store:set(pane.pane, (cfg.compact_at or "off") .. "/" .. (cfg.nudge_at or "off"))
  end
end)
"#;

#[test]
fn a_pane_move_uses_the_settings_of_its_new_directory() {
    const INIT: &str = r#"
zeno.on("config.changed", function() end)
zeno.on("pane.moved", function(ev)
  if ev.pane == "local-settings" then
    zeno.set_record("locations", "current", ev.to)
  end
end)
"#;
    let observer = [
        ("plugin.toml", "name = \"observer\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", INIT),
    ];
    let sentinel = [
        ("plugin.toml", "name = \"sentinel\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", INIT),
    ];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("observer", &observer), ("sentinel", &sentinel)],
    );
    let enabled = daemon.root().join("enabled");
    let disabled = daemon.root().join("disabled");
    std::fs::create_dir(&enabled).unwrap();
    std::fs::create_dir(&disabled).unwrap();
    let enabled = enabled.canonicalize().unwrap();
    let disabled = disabled.canonicalize().unwrap();
    let enabled = enabled.to_str().unwrap();
    let disabled = disabled.to_str().unwrap();

    let mut control = daemon.connect();
    expect(
        &mut control,
        session(S::SetPlugins(proto::session_request::SetPlugins {
            settings_json: serde_json::json!({ "directory": [{
                "path": disabled,
                "plugins": { "observer": { "enabled": false } }
            }] })
            .to_string(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    make(&mut control, create("local-settings", in_new_tab("tab")));
    let mut events = daemon.api();
    events.subscribe(&[api::Topic::Plugins]);
    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    let move_to = |input: &mut zeno_harness::Input, directory: &str| {
        let quoted = zeno_ssh::quoted(directory);
        input.send(
            "local-settings",
            proto::input_event::Input::Send(proto::input_event::Send {
                text: format!(
                    "cd {quoted} && printf '\\033]7;file://localhost{directory}\\033\\\\'"
                ),
                enter: true,
                ..Default::default()
            }),
        );
    };
    let saw_move = |event: &api::Event, plugin: &str, path: &str| {
        matches!(&event.event, Some(api::event::Event::PluginRecordSet(record))
            if record.plugin == plugin && record.key == "current" && record_value(record) == path)
    };

    move_to(&mut input, enabled);
    events.event_matching("the observer to hear the move into the enabled directory", |event| {
        saw_move(event, "observer", enabled)
    });
    move_to(&mut input, disabled);
    events.event_matching("the sentinel to hear the move into the disabled directory", |event| {
        saw_move(event, "sentinel", disabled)
    });
    let records = daemon.api().subscribe(&[api::Topic::Plugins]);
    let observer = records
        .snapshot()
        .plugin_records
        .iter()
        .find(|record| record.plugin == "observer" && record.key == "current")
        .unwrap();
    assert_eq!(record_value(observer), enabled);
}

/// The thresholds `[plugins.compaction]` sets reach the plugin that decides compaction as its
/// settings, each pane's own beats them, and a change of them is told as `config.changed`.
#[test]
fn a_panes_compaction_thresholds_reach_the_compaction_plugin_as_its_settings() {
    let files: &[(&str, &str)] =
        &[("plugin.toml", THRESHOLDS_MANIFEST), ("init.lua", THRESHOLDS_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("compaction", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");

    let push = proto::session_request::SetPlugins {
        settings_json: r#"{ "plugins": { "compaction": { "compact_at": 85, "nudge_at": 60 } } }"#
            .to_string(),
        ..Default::default()
    };
    expect(&mut control, session(S::SetPlugins(push)), proto::Outcome::Done);
    saved_when(&daemon, "compaction", "p2 to read the root's thresholds", |state| {
        state["global"]["p2"] == "85/60"
    });

    let own = set_for_pane(
        &mut control,
        "p1",
        "compaction",
        &[("compact_at", "\"none\""), ("nudge_at", "70")],
        &[],
    );
    assert_eq!(own.outcome(), proto::Outcome::Done, "{}", own.answer.reason);
    let state = saved_when(&daemon, "compaction", "p1 to read its own thresholds", |state| {
        state["global"]["p1"] == "off/70"
    });
    assert_eq!(state["global"]["p2"], "85/60", "another pane keeps the root's");
    assert!(
        state["global"]["changes"].as_u64().unwrap_or_default() >= 2,
        "told each change: {state}"
    );
}

const TIDY_MANIFEST: &str = "name = \"tidy\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\n[settings]\n\
    after = { type = \"duration\", default = \"10m\" }\nloud = { type = \"bool\", optional = true }\n";

/// Writes down what `pane:config()` says for every pane whenever its settings may have changed,
/// after the number of the load that read it.
const TIDY_INIT: &str = r#"
local load = (zeno.store:get("loads") or 0) + 1
zeno.store:set("loads", load)
local function record()
  for _, pane in ipairs(zeno.panes{ owned = true }) do
    local cfg = pane:config()
    zeno.store:set(pane.pane, load .. ":" .. cfg.after .. "/" .. tostring(cfg.loud))
  end
end
zeno.on("config.changed", record)
zeno.on("pane.opened", record)
"#;

pub(crate) fn set_for_pane(
    control: &mut Control,
    pane_id: &str,
    plugin: &str,
    set: &[(&str, &str)],
    unset: &[&str],
) -> Asked {
    let request = pane_request::SetPluginSettings {
        pane: pane_id.to_string(),
        plugin: plugin.to_string(),
        set_json: set.iter().map(|(key, json)| ((*key).to_string(), (*json).to_string())).collect(),
        unset: unset.iter().map(|key| (*key).to_string()).collect(),
    };
    control.ask(pane(pane_request::Request::SetPluginSettings(request)))
}

/// A setting given to one pane beats every pushed one for that pane alone, is checked against
/// the plugin's `plugin.toml` before it is kept, and lasts across a restart.
#[test]
fn a_panes_own_plugin_setting_reaches_only_that_pane_and_outlasts_a_restart() {
    use crate::persistence::{stop, until_restored};
    let files: &[(&str, &str)] = &[("plugin.toml", TIDY_MANIFEST), ("init.lua", TIDY_INIT)];
    let mut daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("tidy", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    plugins_settled(&mut control, "tidy");

    let set = set_for_pane(&mut control, "p1", "tidy", &[("after", "\"1m\"")], &[]);
    assert_eq!(set.outcome(), proto::Outcome::Done, "{}", set.answer.reason);
    let state = saved_when(&daemon, "tidy", "p1 to read its own `after`", |state| {
        state["global"]["p1"] == "1:1m/nil"
    });
    assert_eq!(state["global"]["p2"], "1:10m/nil", "another pane keeps the default");
    let again = set_for_pane(&mut control, "p1", "tidy", &[("after", "\"1m\"")], &[]);
    assert_eq!(again.outcome(), proto::Outcome::AlreadySo);
    let p1 = snapshot(&mut control).panes.into_iter().find(|held| held.pane == "p1").unwrap();
    assert_eq!(p1.plugin_settings["tidy"], r#"{"after":"1m"}"#);

    for (plugin, key, json, why) in [
        ("tidy", "nope", "1", "a key the plugin does not declare"),
        ("tidy", "after", "5", "a number where a duration goes"),
        ("tidy", "after", "1m", "a value that is not JSON"),
        ("ghost", "after", "\"1m\"", "a plugin that does not run here"),
    ] {
        let refused = set_for_pane(&mut control, "p1", plugin, &[(key, json)], &[]);
        assert_eq!(refused.outcome(), proto::Outcome::Refused, "{why}");
    }
    let missing = set_for_pane(&mut control, "p9", "tidy", &[("loud", "true")], &[]);
    assert_eq!(missing.outcome(), proto::Outcome::NotThere);

    let both = set_for_pane(&mut control, "p1", "tidy", &[("loud", "true")], &["after"]);
    assert_eq!(both.outcome(), proto::Outcome::Done, "{}", both.answer.reason);
    saved_when(&daemon, "tidy", "p1 to lose `after` and take `loud`", |state| {
        state["global"]["p1"] == "1:10m/true"
    });

    stop(&mut daemon, &mut control);
    daemon.restart();
    control = daemon.connect();
    let restored = until_restored(&mut control, 2);
    let p1 = restored.panes.iter().find(|held| held.pane == "p1").unwrap();
    assert_eq!(p1.plugin_settings["tidy"], r#"{"loud":true}"#, "restarted");
    saved_when(&daemon, "tidy", "p1 to read its own `loud` after the restart", |state| {
        state["global"]["p1"] == "2:10m/true"
    });
}

const PUBLISHER_INIT: &str = r#"
zeno.action("publish", {
  title = "Publish a record", pane = "optional", args = { count = { type = "int", default = 3 } }
}, function(ctx)
  local value = {
    count = ctx.args.count, caller = ctx.caller, ratio = 1.0,
    none = zeno.array{}, one = { 1 }, empty = {}, gap = { 1, zeno.null, 3 },
    least = math.mininteger,
  }
  if ctx.pane then
    assert(ctx.pane:set_record("status", "current", value, { durable = true }))
  else
    assert(zeno.set_record("status", "current", value, { durable = true }))
  end
  assert(zeno.set_record("status", "transient", true))
  if ctx.pane then
    assert(ctx.pane:emit("status", "changed", { count = ctx.args.count }))
  else
    assert(zeno.emit("status", "changed", { count = ctx.args.count }))
  end
  return { text = "published", json = value }
end)
"#;

#[test]
fn plugin_api_streams_records_and_events_and_restores_durable_records() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", PUBLISHER_INIT)];
    let mut daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    let catalog = expect(
        &mut control,
        session(S::ListPluginActions(proto::ListPluginActions {})),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::PluginActions(catalog)) = catalog.answer.detail else {
        panic!("the daemon did not send an action catalog");
    };
    assert_eq!(catalog.actions[0].id, "fixture.publish");

    let topics = [api::Topic::Plugins];
    let mut subscriber = daemon.api();
    let first = subscriber.ask(publish("2", None));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    let first_snapshot = subscriber.subscribe(&topics);
    let initial = first_snapshot.snapshot();
    let record = initial.plugin_records.iter().find(|record| record.key == "current").unwrap();
    assert_eq!((&*record.plugin, &*record.namespace), ("fixture", "status"));
    assert!(record.durable);
    assert_eq!(record_value(record), published_value(2));

    let updated = subscriber.ask(publish("9007199254740993", None));
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = updated.answer.detail else {
        panic!("action answered with {:?}", updated.answer);
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "published"));
    let expected = published_value(9_007_199_254_740_993);
    assert_eq!(serde_json::from_str::<Value>(outcome.json.as_deref().unwrap()).unwrap(), expected);
    assert_eq!(updated.events.len(), 3);
    for (index, change) in updated.events.iter().enumerate() {
        assert_eq!((change.epoch, change.number), (initial.epoch, index as u64 + 1));
        assert_eq!(change.correlation, updated.answer.correlation);
    }
    let Some(api::event::Event::PluginRecordSet(record)) = &updated.events[0].event else {
        panic!("missing the record update: {:?}", updated.events);
    };
    assert_eq!(record_value(record), expected);
    assert!(record.durable);
    assert!(record.set_at_ms > 0);
    assert_eq!(record.source, updated.events[0].source);
    let Some(api::event::Event::PluginEvent(event)) = &updated.events[2].event else {
        panic!("missing the custom event: {:?}", updated.events);
    };
    assert_eq!((&*event.plugin, &*event.namespace, &*event.name), ("fixture", "status", "changed"));
    assert_eq!(event.source, record.source);
    assert_eq!(event.pane, None);
    assert!(event.at_ms >= record.set_at_ms);
    assert_eq!(
        Value::from(event.value.clone().unwrap()),
        serde_json::json!({"count": 9_007_199_254_740_993_i64})
    );

    let switched = daemon.replace(None);
    assert_eq!(switched.outcome(), proto::Outcome::Done, "{}", switched.reason);
    assert_eq!(subscriber.ended().0.reason(), api::ended::Reason::Replaced);
    let mut successor = daemon.api();
    let after = successor.subscribe(&topics);
    assert_ne!(after.snapshot().epoch, initial.epoch);
    assert_eq!(after.snapshot().plugin_records.len(), 1);
    assert_eq!(record_value(&after.snapshot().plugin_records[0]), expected);
    assert_eq!(after.snapshot().plugin_records[0].set_at_ms, record.set_at_ms);
    assert!(after.events.is_empty());
    drop(successor);
    let mut fresh_control = daemon.connect();
    crate::persistence::stop(&mut daemon, &mut fresh_control);
    daemon.restart();
    let mut restarted = daemon.api();
    let after_restart = restarted.subscribe(&topics);
    assert_eq!(after_restart.snapshot().plugin_records.len(), 1);
    assert_eq!(record_value(&after_restart.snapshot().plugin_records[0]), expected);
    assert_eq!(after_restart.snapshot().plugin_records[0].set_at_ms, record.set_at_ms);
    assert!(after_restart.snapshot().plugin_records[0].durable);
}

/// What `PUBLISHER_INIT` publishes.
fn published_value(count: i64) -> Value {
    serde_json::json!({
        "caller": "api", "count": count, "ratio": 1.0,
        "none": [], "one": [1], "empty": {}, "gap": [1, null, 3], "least": i64::MIN,
    })
}

fn record_value(record: &api::PluginRecord) -> Value {
    record.value.clone().expect("the published record has a value").into()
}

fn publish(count: &str, pane: Option<&str>) -> api::request::Request {
    api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
            action: "fixture.publish".to_string(),
            args_json: format!(r#"{{"count":{count}}}"#),
            pane: pane.map(str::to_owned),
            caller_pane: None,
        })),
    })
}

#[test]
fn an_action_for_a_linked_pane_runs_on_its_owner() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", PUBLISHER_INIT)];
    let far = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    make(&mut far.connect(), create("owned", in_new_tab("t")));
    let near = daemon();
    let mut near_log = following(&near);
    let mut api = near.api();
    api.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    api.event_matching("owned pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    let published = api.ask(publish("7", Some("owned")));
    assert_eq!(published.outcome(), api::Outcome::Done, "{:?}", published.answer);
    let mut far_client = far.api();
    let read = far_client.subscribe(&[api::Topic::Plugins]);
    let record =
        read.snapshot().plugin_records.iter().find(|record| record.key == "current").unwrap();
    assert_eq!(record.pane.as_deref(), Some("owned"));
    assert_eq!(record_value(record), published_value(7));
    let local = api.subscribe(&[api::Topic::Plugins]);
    assert!(local.snapshot().plugin_records.is_empty());
}

#[test]
fn pane_lifecycle_reports_a_linked_forget_to_scope_all_listeners() {
    let observer = r#"
      zeno.on("pane.forgotten", function(ev) zeno.store:set("local", ev.pane) end)
      zeno.on("pane.forgotten", { scope = "all" }, function(ev)
        zeno.store:set("linked", { pane = ev.pane, lifecycle = zeno.pane.lifecycle(ev.pane) })
      end)
    "#;
    let files = &[("plugin.toml", MANIFEST), ("init.lua", observer)];
    let near = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let far = daemon();
    let mut control = far.connect();
    expect(
        &mut control,
        session(S::SetReopenClosed(proto::SetReopenClosed { minutes: 0 })),
        proto::Outcome::Done,
    );
    make(&mut control, create("cannot-reopen", in_new_tab("t")));
    let mut api = near.api();
    api.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    api.event_matching("linked pane opens", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "cannot-reopen"))
    });

    expect(&mut control, close_request("cannot-reopen"), proto::Outcome::Done);
    let saved = saved_once(
        &near,
        "linked",
        &serde_json::json!({ "pane": "cannot-reopen", "lifecycle": "unknown" }),
    );
    assert!(saved["global"].get("local").is_none());
}

#[test]
fn closing_a_pane_hides_its_durable_record_and_reopening_publishes_it() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", PUBLISHER_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("subject", in_new_tab("t")));
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Plugins]);
    let published = api.ask(publish("9", Some("subject")));
    assert_eq!(published.outcome(), api::Outcome::Done);

    expect(&mut control, close_request("subject"), proto::Outcome::Done);
    let pane_event = published
        .events
        .iter()
        .find_map(|message| match &message.event {
            Some(api::event::Event::PluginEvent(event))
                if event.pane.as_deref() == Some("subject") =>
            {
                Some(event)
            }
            _ => None,
        })
        .expect("pane:emit published the pane id");
    let removed = api.event_matching("pane record removed", |event| {
        matches!(&event.event, Some(api::event::Event::PluginRecordRemoved(removed)) if removed.pane.as_deref() == Some("subject"))
    });
    let Some(api::event::Event::PluginRecordRemoved(removed)) = removed.event else {
        unreachable!()
    };
    assert_eq!(removed.source, pane_event.source);
    assert!(removed.at_ms >= pane_event.at_ms);
    let mut late = daemon.api();
    assert!(
        late.subscribe(&[api::Topic::Plugins])
            .snapshot()
            .plugin_records
            .iter()
            .all(|record| record.pane.is_none())
    );

    crate::reopen::reopened(&mut control, "subject", "t");
    api.event_matching("pane record republished", |event| {
        matches!(&event.event, Some(api::event::Event::PluginRecordSet(record))
            if record.pane.as_deref() == Some("subject") && record_value(record)["count"] == 9)
    });
    expect(
        &mut control,
        session(S::DisablePlugin(DisablePlugin { name: "fixture".to_string(), all_user: false })),
        proto::Outcome::Done,
    );
    let catalog = expect(
        &mut control,
        session(S::ListPluginActions(proto::ListPluginActions {})),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::PluginActions(catalog)) = catalog.answer.detail else {
        panic!("the daemon did not send an action catalog");
    };
    assert!(catalog.actions.is_empty());
    assert!(api.subscribe(&[api::Topic::Plugins]).snapshot().plugin_records.is_empty());
}

#[test]
fn lua_resolves_a_group_member_by_its_pane_and_link() {
    let init = r#"
zeno.command("member-pane", {
  flags = { member = { type = "string", required = true } },
  run = function(ctx)
    local pane = zeno.pane(ctx.flags.member)
    return pane and pane.pane or "missing"
  end
})
"#;
    let files = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let near = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("remote", in_new_tab("t")));
    far.run_agent("remote");
    let callsign = snapshot(&mut far_control).panes.remove(0).callsign.unwrap();

    let mut near_api = near.api();
    near_api.subscribe(&[api::Topic::Panes]);
    let mut log = following(&near);
    let _link = crate::linked::link(&near, &far, &mut log, 1);
    near_api.event_matching("remote pane to appear", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "remote"))
    });
    join(&mut near_control, &named("builder"), "builder", "review");
    let member = proto::msg_request::Caller { pane: Some("remote".into()), ..Default::default() };
    let join_review = proto::msg_request::Request::Join(proto::msg_request::Join {
        name: None,
        group: Some("review".into()),
    });
    expect(&mut far_control, msg(&member, join_review), proto::Outcome::Done);

    let mut lookup = |name| {
        let command = session(S::RunPluginCommand(proto::RunPluginCommand {
            argv: vec!["member-pane".into(), "--member".into(), format!("{name}@far")],
            ..Default::default()
        }));
        let answer = expect(&mut near_control, command, proto::Outcome::Done);
        let Some(proto::answer::Detail::PluginCommandOutcome(outcome)) = answer.answer.detail
        else {
            panic!("expected a command outcome, got {:?}", answer.answer);
        };
        assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "remote"), "{outcome:?}");
    };
    lookup("remote");
    join(&mut far_control, &member, &callsign, "review");
    lookup(&callsign);
}

#[test]
fn a_linked_plugin_command_decorates_only_its_target_and_unload_removes_it() {
    let init = r##"
zeno.command("mark", {
  flags = { pane = { type = "pane", required = true } },
  run = function(ctx)
    assert(ctx.pane.pane == ctx.flags.pane)
    assert(ctx.pane:decorate("state", {
      kind = "badge", text = "Scheduled", tone = "info", color = "#D97757",
    }))
    return ctx.pane.pane
  end
})
"##;
    let files = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let near = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let far = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut near_log = following(&near);
    let mut near_api = near.api();
    let mut far_control = far.connect();
    make(&mut far_control, create("owned", in_new_tab("far")));
    near_api.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    near_api.event_matching("remote pane to appear", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    let remote = snapshot(&mut far_control).panes.remove(0);
    let callsign = remote.callsign.as_deref().expect("the remote pane has a callsign");
    let request = api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
            argv: vec!["mark".into(), format!("--pane={callsign}")],
            ..Default::default()
        })),
    });
    let answer = near_api.ask(request);
    let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = answer.answer.detail else {
        panic!("expected a command outcome, got {:?}", answer.answer);
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "owned"), "{outcome:?}");

    let qualified = session(S::RunPluginCommand(proto::RunPluginCommand {
        argv: vec!["mark".into(), "--pane".into(), format!("{callsign}@far")],
        ..Default::default()
    }));
    let answer = expect(&mut near.connect(), qualified, proto::Outcome::Done);
    let Some(proto::answer::Detail::PluginCommandOutcome(outcome)) = answer.answer.detail else {
        panic!("expected a command outcome, got {:?}", answer.answer);
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "owned"), "{outcome:?}");
    let decorated = near_api.subscribe(&[api::Topic::Panes]);
    let pane = decorated.snapshot().panes.iter().find(|pane| pane.pane == "owned").unwrap();
    assert_eq!(pane.decorations[0].text, "Scheduled");
    assert_eq!(pane.decorations[0].color.as_deref(), Some("#d97757"), "carried across the link");
    let held = &snapshot(&mut far_control).panes[0].decorations[0];
    assert_eq!((held.text.as_str(), held.color.as_deref()), ("Scheduled", Some("#d97757")));

    plugins(
        &mut far_control,
        S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false }),
    );
    near_api.event_matching("badge removed after unload", |event| {
        matches!(&event.event, Some(api::event::Event::PaneChanged(change))
            if change.pane.as_ref().is_some_and(|pane| pane.pane == "owned" && pane.decorations.is_empty()))
    });
}

/// The plugin is turned off while the pane it tagged stays open.
#[test]
fn a_tag_reaches_windows_and_the_api_and_goes_with_its_plugin() {
    let init = r#"
zeno.action("mark", { pane = "required" }, function(ctx) assert(ctx.pane:tag("deployable")) end)
zeno.action("count", {}, function() return tostring(#zeno.panes{ tag = "deployable" }) end)
"#;
    let files = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("shop", in_new_tab("t1")));
    make(&mut control, create("notes", in_new_tab("t2")));
    let run = |control: &mut Control, action: &str, pane: Option<&str>| {
        let request = session(S::RunPluginAction(proto::RunPluginAction {
            action: action.into(),
            pane: pane.map(str::to_string),
            ..Default::default()
        }));
        expect(control, request, proto::Outcome::Done)
    };
    run(&mut control, "fixture.mark", Some("shop"));
    let count = run(&mut control, "fixture.count", None);
    let Some(proto::answer::Detail::PluginActionOutcome(outcome)) = count.answer.detail else {
        panic!("expected an action outcome, got {:?}", count.answer);
    };
    assert_eq!(outcome.stdout, "1");
    let tagged = |control: &mut Control| {
        let panes = snapshot(control).panes;
        let tags = panes.iter().flat_map(|pane| {
            pane.tags.iter().map(|tag| (pane.pane.clone(), tag.plugin.clone(), tag.name.clone()))
        });
        tags.collect::<Vec<_>>()
    };
    let tag = ("shop".to_string(), "fixture".to_string(), "deployable".to_string());
    assert_eq!(tagged(&mut control), [tag]);
    let mut api = daemon.api();
    let subscribed = api.subscribe(&[api::Topic::Panes]);
    let shop = subscribed.snapshot().panes.iter().find(|pane| pane.pane == "shop").unwrap();
    assert_eq!(shop.tags[0].name, "deployable");

    plugins(
        &mut control,
        S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false }),
    );
    until_some("the tag to go with its plugin", || tagged(&mut control).is_empty().then_some(()));
}

#[test]
fn a_tag_does_not_outlive_the_daemon_whose_plugin_set_it() {
    let init = r#"
zeno.action("mark", { pane = "required" }, function(ctx) assert(ctx.pane:tag("deployable")) end)
"#;
    let files = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let mut daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("shop", in_new_tab("t1")));
    let request = session(S::RunPluginAction(proto::RunPluginAction {
        action: "fixture.mark".into(),
        pane: Some("shop".into()),
        ..Default::default()
    }));
    expect(&mut control, request, proto::Outcome::Done);
    assert_eq!(snapshot(&mut control).panes[0].tags.len(), 1);

    assert_eq!(daemon.replace(None).outcome(), proto::Outcome::Done);
    let panes = snapshot(&mut daemon.connect()).panes;
    assert_eq!(panes.len(), 1);
    assert!(panes[0].tags.is_empty(), "{:?}", panes[0].tags);
}

/// Each daemon's copy of the plugin answers with that daemon's own word.
fn where_it_ran(word: &str) -> String {
    format!(
        r#"
local function ran(ctx)
  local named = ctx.flags.pane
  if type(named) == "table" then named = named[1] end
  local pane = zeno.pane(named)
  return "{word} " .. (pane and pane.pane or "missing")
end
local pane = {{ type = "pane", required = true }}
zeno.command("beside", {{ flags = {{ pane = pane }}, run = ran }})
zeno.command("home", {{ target = "caller", flags = {{ pane = pane }}, run = ran }})
zeno.command("several", {{
  flags = {{ pane = {{ type = "pane", repeatable = true, required = true }} }}, run = ran,
}})
"#
    )
}

/// `beside` shows the link would have carried the other two.
#[test]
fn a_command_that_targets_its_caller_runs_there_whatever_pane_it_names() {
    let (near_init, far_init) = (where_it_ran("near"), where_it_ran("far"));
    let start = |init: &str| {
        let files = &[("plugin.toml", MANIFEST), ("init.lua", init)];
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)])
    };
    let (near, far) = (start(&near_init), start(&far_init));
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("calling", in_new_tab("near")));
    make(&mut far_control, create("owned", in_new_tab("far")));
    let callsign = snapshot(&mut far_control).panes.remove(0).callsign.unwrap();
    let mut near_api = near.api();
    near_api.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    near_api.event_matching("remote pane to appear", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    for (command, ran) in
        [("beside", "far owned"), ("home", "near owned"), ("several", "near owned")]
    {
        let argv = vec![command.to_string(), format!("--pane={callsign}@far")];
        for calling in [Some("calling"), None] {
            let typed = session(S::RunPluginCommand(proto::RunPluginCommand {
                argv: argv.clone(),
                pane: calling.map(str::to_owned),
                ..Default::default()
            }));
            let answer = expect(&mut near_control, typed, proto::Outcome::Done);
            let Some(proto::answer::Detail::PluginCommandOutcome(outcome)) = answer.answer.detail
            else {
                panic!("expected a command outcome, got {:?}", answer.answer);
            };
            assert_eq!(
                (outcome.exit, outcome.stdout.as_str()),
                (0, ran),
                "{command}, typed in {calling:?}: {outcome:?}"
            );
        }

        let mut asked_from = |calling: &str| {
            let request = api::RunPluginCommand {
                argv: argv.clone(),
                caller_pane: Some(calling.to_owned()),
                ..Default::default()
            };
            near_api.ask(api::request::Request::Plugin(api::PluginRequest {
                request: Some(api::plugin_request::Request::RunCommand(request)),
            }))
        };
        let answer = asked_from("calling").answer;
        let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = answer.detail else {
            panic!("expected a command outcome, got {answer:?}");
        };
        assert_eq!(
            (outcome.exit, outcome.stdout.as_str()),
            (0, ran),
            "{command}, asked by a program: {outcome:?}"
        );

        let elsewhere = asked_from("owned").answer;
        if command == "beside" {
            assert_eq!(elsewhere.outcome(), api::Outcome::Done, "{elsewhere:?}");
        } else {
            assert_eq!(elsewhere.outcome(), api::Outcome::Refused, "{elsewhere:?}");
            assert!(
                elsewhere.reason.contains("Send the command to the daemon that owns owned"),
                "{elsewhere:?}"
            );
        }
    }
}

/// Says who called it, from where, and about which pane; `pick` asks the person, so it says it
/// needs a window.
const CALLERS_INIT: &str = r#"
local function said(ctx)
  return { json = {
    caller = ctx.caller,
    interactive = ctx.interactive,
    pane = ctx.pane and ctx.pane.pane or zeno.null,
    caller_pane = ctx.caller_pane and ctx.caller_pane.pane or zeno.null,
  } }
end
zeno.action("who", { title = "Who asked", pane = "optional" }, said)
zeno.action("pick", { title = "Pick one", pane = "optional", interactive = true }, said)
zeno.action("tab", {
  menus = { "tab" }, run_on = "workstation", when = { hidden = false, daemon = "local" },
}, function(ctx)
  return ctx.tab .. "@" .. ctx.daemon
end)
zeno.action("unlisted", { menus = {} }, function() end)
"#;

pub(crate) fn run_action(
    action: &str,
    pane: Option<&str>,
    caller_pane: Option<&str>,
) -> api::request::Request {
    api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
            action: action.to_string(),
            args_json: String::new(),
            pane: pane.map(str::to_owned),
            caller_pane: caller_pane.map(str::to_owned),
        })),
    })
}

pub(crate) fn said_json(asked: &ApiAsked) -> Value {
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = &asked.answer.detail else {
        panic!("no outcome: {:?}", asked.answer);
    };
    serde_json::from_str(outcome.json.as_deref().expect("the handler returned json")).unwrap()
}

/// The API lists the one catalog, runs an action with the pane acted on and the caller's, and
/// refuses an id not in the catalog, an action only a person at a window may run, and a core
/// action while no window is attached to run it.
#[test]
fn a_program_lists_the_action_catalog_and_runs_only_what_needs_no_window() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CALLERS_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("acted", in_new_tab("t1")));
    make(&mut control, create("asking", in_new_tab("t2")));
    let mut api = daemon.api();

    let listed = api.ask(api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::ListActions(api::ListPluginActions {})),
    }));
    let Some(api::answer::Detail::PluginActions(catalog)) = &listed.answer.detail else {
        panic!("no catalog: {:?}", listed.answer);
    };
    let entry = |id: &str| {
        catalog.actions.iter().find(|action| action.id == id).unwrap_or_else(|| {
            panic!("{id} is not in the catalog: {catalog:?}");
        })
    };
    assert!(!entry("core.split_right").needs_window);
    assert!(entry("core.rename_pane").needs_window);
    assert_eq!((entry("fixture.who").needs_window, entry("fixture.who").takes_pane), (false, true));
    assert_eq!(entry("fixture.who").title, "Who asked");
    assert!(entry("fixture.pick").needs_window);
    assert_eq!(entry("fixture.who").menus.as_ref().unwrap().values, ["omni"]);
    assert_eq!(entry("fixture.who").run_on.as_deref(), Some("pane"));
    assert!(entry("fixture.unlisted").menus.as_ref().unwrap().values.is_empty());
    let tab = entry("fixture.tab");
    assert_eq!(tab.menus.as_ref().unwrap().values, ["tab"]);
    assert_eq!(tab.run_on.as_deref(), Some("workstation"));
    let predicate = tab.when.as_ref().unwrap();
    assert_eq!(predicate.hidden, Some(false));
    assert_eq!(predicate.daemon.as_deref(), Some("local"));

    let run_tab = |id: &str| {
        session(proto::session_request::Request::RunPluginAction(proto::RunPluginAction {
            action: "fixture.tab".into(),
            caller: proto::PluginCaller::Omni.into(),
            tab: Some(proto::PluginActionTab { id: id.into(), daemon: "local".into() }),
            ..Default::default()
        }))
    };
    let answer = expect(&mut control, run_tab("t2"), proto::Outcome::Done);
    assert!(matches!(answer.answer.detail,
        Some(proto::answer::Detail::PluginActionOutcome(outcome)) if outcome.stdout == "t2@local"));
    expect(&mut control, run_tab("missing"), proto::Outcome::NotThere);

    let ran = api.ask(run_action("fixture.who", Some("acted"), Some("asking")));
    assert_eq!(ran.outcome(), api::Outcome::Done, "{:?}", ran.answer);
    assert_eq!(
        said_json(&ran),
        serde_json::json!({
            "caller": "api", "interactive": false, "pane": "acted", "caller_pane": "asking"
        })
    );

    for (action, refusal) in [
        ("fixture.nothing", api::Refusal::NoAction),
        ("core.split_right", api::Refusal::NeedsWindow),
        ("fixture.pick", api::Refusal::NeedsWindow),
    ] {
        let refused = api.ask(run_action(action, Some("acted"), None));
        assert_eq!(
            (refused.outcome(), refused.refusal()),
            (api::Outcome::Refused, refusal),
            "{action}: {:?}",
            refused.answer
        );
    }
}

/// An action the omni bar asks for, about a pane on another machine, reaches that machine's
/// handler as the omni bar's, from the focused pane, with a person there to ask.
#[test]
fn an_action_carried_to_another_machine_keeps_who_called_it() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CALLERS_INIT)];
    let far = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    make(&mut far.connect(), create("owned", in_new_tab("t")));
    let near = daemon();
    let mut near_log = following(&near);
    let mut api = near.api();
    api.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    api.event_matching("owned pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    let mut control = near.connect();
    for action in ["fixture.who", "fixture.pick"] {
        let run = proto::RunPluginAction {
            action: action.to_string(),
            args_json: String::new(),
            pane: Some("owned".to_string()),
            caller: proto::PluginCaller::Omni.into(),
            caller_pane: Some("owned".to_string()),
            ..Default::default()
        };
        let asked = expect(
            &mut control,
            session(proto::session_request::Request::RunPluginAction(run)),
            proto::Outcome::Done,
        );
        let Some(proto::answer::Detail::PluginActionOutcome(outcome)) = asked.answer.detail else {
            panic!("{action}: no outcome");
        };
        assert_eq!(outcome.exit, 0, "{action}: {}", outcome.stderr);
        let said: Value = serde_json::from_str(outcome.json.as_deref().unwrap()).unwrap();
        assert_eq!(
            said,
            serde_json::json!({
                "caller": "omni", "interactive": true, "pane": "owned", "caller_pane": "owned"
            }),
            "{action}"
        );
    }
}

fn run_for_canvas(
    canvas: Option<&str>,
    action: &str,
    pane: Option<&str>,
    args_json: &str,
) -> proto::request::Service {
    running(proto::RunPluginAction {
        action: action.to_string(),
        args_json: args_json.to_string(),
        pane: pane.map(str::to_string),
        caller: proto::PluginCaller::Canvas.into(),
        caller_pane: canvas.map(str::to_string),
        ..Default::default()
    })
}

fn running(run: proto::RunPluginAction) -> proto::request::Service {
    session(proto::session_request::Request::RunPluginAction(run))
}

/// A JSON object of exactly `bytes` bytes.
fn args_of(bytes: usize) -> String {
    let empty = r#"{"filler":""}"#;
    format!(r#"{{"filler":"{}"}}"#, "x".repeat(bytes - empty.len()))
}

/// A canvas's page runs a plugin's action as the canvas, about a pane open beside it, with the
/// person looking at the page there to be asked.
#[test]
fn a_canvas_runs_a_plugin_action_as_itself() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CALLERS_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("acted", in_new_tab("t1")));
    crate::canvas::open_for(&mut control, "form", Some("acted"), crate::canvas::html("<p>"));

    let outcome = |answer: proto::Answer| match answer.detail {
        Some(proto::answer::Detail::PluginActionOutcome(outcome)) => outcome,
        other => panic!("no outcome: {other:?}"),
    };
    for pane in [Some("acted"), None] {
        let ran = expect(
            &mut control,
            run_for_canvas(Some("form"), "fixture.who", pane, ""),
            proto::Outcome::Done,
        );
        let outcome = outcome(ran.answer);
        assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
        let said: Value = serde_json::from_str(outcome.json.as_deref().unwrap()).unwrap();
        assert_eq!(
            said,
            serde_json::json!({
                "caller": "canvas", "interactive": true, "pane": pane, "caller_pane": "form"
            })
        );
    }

    // The most arguments a page may pass get as far as the action, which takes none.
    let largest = expect(
        &mut control,
        run_for_canvas(Some("form"), "fixture.who", None, &args_of(64 * 1024)),
        proto::Outcome::Done,
    );
    assert_eq!(
        outcome(largest.answer).stderr,
        "`fixture.who` takes no argument `filler`: it takes none"
    );
}

/// Everything a page chose is held to what a canvas may do: Zeno's own actions, more
/// arguments than a page may pass, a tab, a caller that is not an HTML canvas open here, and a
/// pane that is not open here are each refused with the reason, and nothing runs.
#[test]
fn a_canvas_is_refused_what_only_a_person_or_a_program_may_run() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CALLERS_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    make(&mut control, create("acted", in_new_tab("t1")));
    crate::canvas::open_for(&mut control, "form", Some("acted"), crate::canvas::html("<p>"));
    let mut notes = crate::canvas::html("# Notes");
    notes.kind = proto::CanvasKind::Markdown.into();
    crate::canvas::open_for(&mut control, "notes", Some("acted"), notes);
    let web = crate::canvas::url("https://example.com/");
    crate::canvas::open_for(&mut control, "web", Some("acted"), web);

    let over = args_of(64 * 1024 + 1);
    for (canvas, action, pane, args, outcome, reason) in [
        (
            Some("form"),
            "core.split_right",
            Some("acted"),
            "",
            proto::Outcome::Refused,
            "core.split_right is one of Zeno's own actions, and a canvas runs plugin actions \
             only",
        ),
        (
            Some("form"),
            "core.nothing_by_this_name",
            None,
            "",
            proto::Outcome::Refused,
            "core.nothing_by_this_name is one of Zeno's own actions, and a canvas runs plugin \
             actions only",
        ),
        (
            Some("form"),
            "fixture.who",
            None,
            &*over,
            proto::Outcome::Refused,
            "the action's arguments are 65537 bytes, over the 65536 a canvas may pass",
        ),
        (
            None,
            "fixture.who",
            None,
            "",
            proto::Outcome::Refused,
            "an action run for a canvas names the canvas",
        ),
        (
            Some("acted"),
            "fixture.who",
            None,
            "",
            proto::Outcome::Refused,
            "pane acted is not an HTML canvas",
        ),
        (
            Some("notes"),
            "fixture.who",
            None,
            "",
            proto::Outcome::Refused,
            "pane notes is not an HTML canvas",
        ),
        (
            Some("web"),
            "fixture.who",
            None,
            "",
            proto::Outcome::Refused,
            "pane web is not an HTML canvas",
        ),
        (Some("gone"), "fixture.who", None, "", proto::Outcome::NotThere, "no pane called gone"),
        (
            Some("form"),
            "fixture.who",
            Some("nowhere"),
            "",
            proto::Outcome::NotThere,
            "no pane called nowhere",
        ),
    ] {
        let refused = expect(&mut control, run_for_canvas(canvas, action, pane, args), outcome);
        assert_eq!(refused.answer.reason, reason, "{action} for {canvas:?} about {pane:?}");
    }

    let on_a_tab = running(proto::RunPluginAction {
        action: "fixture.tab".into(),
        caller: proto::PluginCaller::Canvas.into(),
        caller_pane: Some("form".into()),
        tab: Some(proto::PluginActionTab { id: "t1".into(), daemon: "local".into() }),
        ..Default::default()
    });
    let refused = expect(&mut control, on_a_tab, proto::Outcome::Refused);
    assert_eq!(refused.answer.reason, "a canvas cannot run a tab action");
}

/// A page's action about a pane another machine runs is refused here, where an omni bar's is
/// carried there: what a canvas may reach stops at the daemon that holds it.
#[test]
fn a_canvas_action_is_never_carried_to_another_machine() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CALLERS_INIT)];
    let far = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    make(&mut far.connect(), create("owned", in_new_tab("t")));
    let near = daemon();
    let mut near_log = following(&near);
    let mut api = near.api();
    api.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut near_log, 1);
    api.event_matching("owned pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    let mut control = near.connect();
    crate::canvas::open_for(&mut control, "form", None, crate::canvas::html("<p>"));
    let refused = expect(
        &mut control,
        run_for_canvas(Some("form"), "fixture.who", Some("owned"), ""),
        proto::Outcome::Refused,
    );
    assert_eq!(refused.answer.reason, "pane owned is on another machine than this canvas");
}

/// What a canvas's action asks comes back to the window that drew the page, and the outcome
/// follows the last answer.
#[test]
fn a_canvas_action_asks_the_person_at_its_window() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", ASKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    crate::canvas::open_for(&mut window, "form", None, crate::canvas::html("<p>"));

    let asked = expect(
        &mut window,
        run_for_canvas(Some("form"), "fixture.ask", None, ""),
        proto::Outcome::Done,
    );
    let pick = question(asked.answer.detail.expect("a question"));
    assert_eq!(pick.title, "Which color?");
    let answered = expect(&mut window, answer_prompt(pick.id, Some("green")), proto::Outcome::Done);
    let input = question(answered.answer.detail.expect("the second question"));
    let answered =
        expect(&mut window, answer_prompt(input.id, Some("otter")), proto::Outcome::Done);
    let Some(proto::answer::Detail::PluginActionOutcome(outcome)) = answered.answer.detail else {
        panic!("no outcome");
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "green otter"));
}

/// Asks the person twice, and writes down the first answer before asking the second.
const ASKING_INIT: &str = r#"
zeno.action("ask", { title = "Ask", interactive = true }, function()
  local color = ui.pick{ title = "Which color?", options = { "red", "green" } }
  zeno.store:set("color", color or "none")
  local name = ui.input{ title = "Name it", placeholder = "a name" }
  return (color or "none") .. " " .. (name or "none")
end)
zeno.action("color", { title = "Color" }, function() return zeno.store:get("color") or "unset" end)
zeno.action("insist", { title = "Insist", interactive = true }, function()
  local could_ask, name
  repeat could_ask, name = pcall(ui.input, { title = "Name it" }) until name
  if not could_ask then zeno.store:set("ended", (zeno.store:get("ended") or 0) + 1) end
  return name
end)
zeno.action("ended", { title = "Ended" }, function()
  return tostring(zeno.store:get("ended") or 0)
end)
"#;

fn run_from_omni(control: &mut Control, action: &str) -> proto::answer::Detail {
    let run = proto::RunPluginAction {
        action: action.to_string(),
        args_json: String::new(),
        pane: None,
        caller: proto::PluginCaller::Omni.into(),
        caller_pane: None,
        ..Default::default()
    };
    let asked = expect(
        control,
        session(proto::session_request::Request::RunPluginAction(run)),
        proto::Outcome::Done,
    );
    asked.answer.detail.expect("an outcome or a question")
}

pub(crate) fn answer_prompt(id: u64, answer: Option<&str>) -> proto::request::Service {
    session(proto::session_request::Request::AnswerPluginPrompt(proto::AnswerPluginPrompt {
        id,
        answer: answer.map(str::to_string),
        ..Default::default()
    }))
}

pub(crate) fn confirm_prompt(id: u64, typed: &str) -> proto::request::Service {
    session(proto::session_request::Request::AnswerPluginPrompt(proto::AnswerPluginPrompt {
        id,
        answer: Some(typed.to_string()),
        confirmed: true,
        ..Default::default()
    }))
}

fn question(detail: proto::answer::Detail) -> proto::PluginPrompt {
    match detail {
        proto::answer::Detail::PluginPrompt(prompt) => prompt,
        other => panic!("no question: {other:?}"),
    }
}

/// An action run from a window asks the person through the connection that ran it: each
/// question comes back as the answer to the run or to the answer before it, only that
/// connection may answer, and the outcome follows the last answer.
#[test]
fn an_action_asks_the_person_through_the_connection_that_ran_it() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", ASKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    let mut other = daemon.connect();

    let pick = question(run_from_omni(&mut window, "fixture.ask"));
    assert_eq!((pick.plugin.as_str(), pick.title.as_str()), ("", "Which color?"), "built in");
    assert_eq!(
        pick.asks,
        Some(proto::plugin_prompt::Asks::Pick(proto::PluginPick {
            options: vec!["red".to_string(), "green".to_string()],
            ..Default::default()
        }))
    );
    expect(&mut other, answer_prompt(pick.id, Some("red")), proto::Outcome::Refused);

    let answered = expect(&mut window, answer_prompt(pick.id, Some("green")), proto::Outcome::Done);
    let input = question(answered.answer.detail.expect("the second question"));
    assert_eq!(
        input.asks,
        Some(proto::plugin_prompt::Asks::Input(proto::PluginInput {
            placeholder: "a name".to_string()
        }))
    );
    expect(&mut window, answer_prompt(pick.id, Some("red")), proto::Outcome::Refused);

    let answered =
        expect(&mut window, answer_prompt(input.id, Some("otter")), proto::Outcome::Done);
    let Some(proto::answer::Detail::PluginActionOutcome(outcome)) = answered.answer.detail else {
        panic!("no outcome");
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "green otter"));
}

/// An answer to a plugin that stopped while its question was open is refused, which tells the
/// window that nobody got it: an outcome would say that the handler did, and failed.
#[test]
fn an_answer_to_a_plugin_that_stopped_is_refused() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", ASKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    let pick = question(run_from_omni(&mut window, "fixture.ask"));
    expect(
        &mut daemon.connect(),
        session(S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false })),
        proto::Outcome::Done,
    );
    expect(&mut window, answer_prompt(pick.id, Some("green")), proto::Outcome::Refused);
}

const CONFIRMING_INIT: &str = r#"
zeno.action("drop", { title = "Drop", interactive = true }, function()
  local yes = ui.confirm{
    title = "Drop it?", body = { markdown = "It is **live**." }, confirm = "Drop",
    tone = "error", type_to_confirm = "production",
  }
  zeno.store:set("dropped", tostring(yes))
  return tostring(yes)
end)
zeno.action("dropped", { title = "Dropped", interactive = true }, function()
  return zeno.store:get("dropped") or "unset"
end)
"#;

fn printed(detail: Option<proto::answer::Detail>) -> String {
    match detail {
        Some(proto::answer::Detail::PluginActionOutcome(outcome)) if outcome.exit == 0 => {
            outcome.stdout
        }
        other => panic!("no outcome: {other:?}"),
    }
}

/// The window sends what was typed with the yes, and the daemon holds it to the word the plugin
/// asked for rather than taking the window's.
#[test]
fn a_confirm_is_a_yes_only_with_the_word_it_asks_for() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CONFIRMING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    for (answer, given) in [
        (confirm_prompt as fn(u64, &str) -> _, "true"),
        (|id, _| confirm_prompt(id, "produc"), "nil"),
        (|id, typed| answer_prompt(id, Some(typed)), "nil"),
        (|id, _| answer_prompt(id, None), "nil"),
    ] {
        let asked = question(run_from_omni(&mut window, "fixture.drop"));
        assert_eq!(
            asked.asks,
            Some(proto::plugin_prompt::Asks::Confirm(proto::PluginConfirm {
                markdown: Some("It is **live**.".to_string()),
                label: "Drop".to_string(),
                tone: proto::OverlayTone::Error.into(),
                type_to_confirm: Some("production".to_string()),
            }))
        );
        let answered = expect(&mut window, answer(asked.id, "production"), proto::Outcome::Done);
        assert_eq!(printed(answered.answer.detail), given);
    }
}

const PICKING_INIT: &str = r#"
zeno.action("restart", { title = "Restart", interactive = true }, function()
  local ids = ui.pick{
    title = "Which?", multiple = true,
    options = { { id = "api", label = "API", section = "Suggested", selected = true }, "pricing" },
  }
  return ids and "[" .. table.concat(ids, " ") .. "]" or "nil"
end)
"#;

#[test]
fn a_pick_of_several_tells_none_ticked_from_dismissed() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", PICKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    for (picked, given) in
        [(Some(vec!["pricing", "api"]), "[api pricing]"), (Some(vec![]), "[]"), (None, "nil")]
    {
        let asked = question(run_from_omni(&mut window, "fixture.restart"));
        let Some(proto::plugin_prompt::Asks::Pick(pick)) = &asked.asks else {
            panic!("a pick asked {:?}", asked.asks);
        };
        assert!(pick.multiple && pick.options.is_empty(), "{pick:?}");
        let choices: Vec<_> = pick
            .choices
            .iter()
            .map(|choice| (choice.id.as_str(), choice.label.as_str(), choice.selected))
            .collect();
        assert_eq!(choices, [("api", "API", true), ("pricing", "pricing", false)]);
        assert_eq!(pick.choices[0].section, "Suggested");
        let answer = proto::AnswerPluginPrompt {
            id: asked.id,
            picked: picked.map(|ids| proto::PluginPicked {
                ids: ids.into_iter().map(str::to_string).collect(),
            }),
            ..Default::default()
        };
        let answer = session(proto::session_request::Request::AnswerPluginPrompt(answer));
        let answered = expect(&mut window, answer, proto::Outcome::Done);
        assert_eq!(printed(answered.answer.detail), given);
    }
}

/// It reads a pick's options as names, and one that says more of them has none it could read.
#[test]
fn a_window_too_old_to_tick_options_is_told_to_update_and_still_shows_a_plain_pick() {
    let init = format!("{PICKING_INIT}{ASKING_INIT}");
    let files = &[("plugin.toml", MANIFEST), ("init.lua", init.as_str())];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut old = Control::connect_at_minor(daemon.socket_path(), 29);
    question(run_from_omni(&mut old, "fixture.ask"));
    let run = proto::RunPluginAction {
        action: "fixture.restart".to_string(),
        caller: proto::PluginCaller::Omni.into(),
        ..Default::default()
    };
    let refused = expect(
        &mut old,
        session(proto::session_request::Request::RunPluginAction(run)),
        proto::Outcome::Refused,
    );
    assert!(refused.answer.reason.contains("update Zeno"), "{refused:?}");
}

const FILTERING_INIT: &str = r#"
zeno.action("old", { menus = { "pane" }, when = { harness = "claude" } }, function() end)
zeno.action("under", { menus = { "pane" }, when = { directory = "~/src" } }, function()
  return "ran"
end)
zeno.action("either", { menus = { "pane" }, when = { { quiet = true }, { hidden = true } } },
  function() end)
"#;

/// A window before 1.30 passes over the filter fields it does not know, and would offer the
/// action on every pane.
#[test]
fn a_window_too_old_to_read_a_filter_is_offered_the_action_in_no_menu() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", FILTERING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let menus = |control: &mut Control| {
        let subscribed = expect(control, subscribe_request(), proto::Outcome::Done);
        let Some(proto::answer::Detail::Snapshot(snapshot)) = subscribed.answer.detail else {
            panic!("no snapshot");
        };
        let actions = snapshot.plugin_actions.expect("the plugin's actions").actions;
        let of = |id: &str| {
            let action = actions.iter().find(|action| action.id == id).expect("a listed action");
            (action.menus.clone().unwrap_or_default().values, action.when.clone().unwrap())
        };
        [of("fixture.old"), of("fixture.under"), of("fixture.either")]
    };
    let mut current = daemon.connect();
    until_some("the plugin's actions", || {
        let request = session(S::ListPluginActions(proto::ListPluginActions {}));
        match expect(&mut current, request, proto::Outcome::Done).answer.detail {
            Some(proto::answer::Detail::PluginActions(listed)) => listed.actions.first().cloned(),
            other => panic!("answered with {other:?} rather than the actions"),
        }
    });
    let [old, under, either] = menus(&mut current);
    assert_eq!(
        (old.0, under.0, either.0),
        (vec!["pane".into()], vec!["pane".into()], vec!["pane".into()])
    );
    let directory = under.1.directory.expect("a directory");
    assert!(directory.starts_with('/') && directory.ends_with("/src"), "{directory}");
    assert_eq!(either.1.quiet, Some(true));
    assert_eq!(either.1.alternatives[0].hidden, Some(true));

    let mut before = Control::connect_at_minor(daemon.socket_path(), 29);
    let [old, under, either] = menus(&mut before);
    assert_eq!((old.0, under.0, either.0), (vec!["pane".into()], vec![], vec![]));
    let ran = run_from_omni(&mut before, "fixture.under");
    assert_eq!(printed(Some(ran)), "ran", "a key bound to it still runs it");
}

/// A window from before `ui.confirm` would fail to read the question and leave its handler
/// waiting, so the action is refused with what to do, and the handler ends.
#[test]
fn a_window_too_old_to_show_a_confirm_is_told_to_update() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", CONFIRMING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut old = Control::connect_at_minor(daemon.socket_path(), 29);
    let run = proto::RunPluginAction {
        action: "fixture.drop".to_string(),
        caller: proto::PluginCaller::Omni.into(),
        ..Default::default()
    };
    let refused = expect(
        &mut old,
        session(proto::session_request::Request::RunPluginAction(run)),
        proto::Outcome::Refused,
    );
    assert!(refused.answer.reason.contains("update Zeno"), "{refused:?}");
    let ended = run_from_omni(&mut daemon.connect(), "fixture.dropped");
    assert_eq!(printed(Some(ended)), "nil", "the handler was given no answer");
}

/// A window that goes away with a question open has dismissed it: the handler is resumed with
/// no answer rather than left suspended, where eight of them would refuse the plugin's next.
#[test]
fn a_connection_that_closes_dismisses_the_questions_it_was_shown() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", ASKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();
    question(run_from_omni(&mut window, "fixture.ask"));
    drop(window);

    let mut other = daemon.connect();
    until(
        "the handler to be resumed with no answer",
        || {
            let run = proto::RunPluginAction {
                action: "fixture.color".to_string(),
                caller: proto::PluginCaller::Cli.into(),
                ..Default::default()
            };
            let asked = expect(
                &mut other,
                session(proto::session_request::Request::RunPluginAction(run)),
                proto::Outcome::Done,
            );
            matches!(asked.answer.detail, Some(proto::answer::Detail::PluginActionOutcome(outcome))
                if outcome.stdout == "none")
        },
        || "the action kept answering `unset`".to_string(),
    );
}

/// A handler that asks until it is answered ends with the window it asked through. Dismissing
/// each question it asks in turn would hold the plugins' thread for good, and every plugin with it.
#[test]
fn a_handler_that_asks_until_answered_ends_with_its_window() {
    let files = &[("plugin.toml", MANIFEST), ("init.lua", ASKING_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut window = daemon.connect();

    let first = question(run_from_omni(&mut window, "fixture.insist"));
    let dismissed = expect(&mut window, answer_prompt(first.id, None), proto::Outcome::Done);
    let second = question(dismissed.answer.detail.expect("the question again"));
    let closed =
        session(proto::session_request::Request::AnswerPluginPrompt(proto::AnswerPluginPrompt {
            id: second.id,
            window_closed: true,
            ..Default::default()
        }));
    let ended = expect(&mut window, closed, proto::Outcome::Done);
    assert!(
        matches!(ended.answer.detail, Some(proto::answer::Detail::PluginActionOutcome(_))),
        "the handler asked a window that has closed"
    );

    question(run_from_omni(&mut window, "fixture.insist"));
    drop(window);
    let mut other = daemon.connect();
    until(
        "both handlers to end with nobody to ask",
        || {
            let run = proto::RunPluginAction {
                action: "fixture.ended".to_string(),
                caller: proto::PluginCaller::Cli.into(),
                ..Default::default()
            };
            let asked = expect(
                &mut other,
                session(proto::session_request::Request::RunPluginAction(run)),
                proto::Outcome::Done,
            );
            matches!(asked.answer.detail, Some(proto::answer::Detail::PluginActionOutcome(outcome))
                if outcome.stdout == "2")
        },
        || "the second never ended".to_string(),
    );
}

const WAITER_MANIFEST: &str = "name = \"waiter\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

/// An action and a command that each type a line into a pane and answer with how the try ended.
const WAITER_INIT: &str = r#"
local function typed(ctx, text)
  local ended = ctx.pane:type_line(text, { await = true })
  return ended.outcome .. " " .. ended.step
end
zeno.action("say", { title = "Say", pane = "required" }, function(ctx)
  return typed(ctx, "from the action")
end)
zeno.command("say", {
  flags = { pane = { type = "pane", required = true } },
  run = function(ctx) return typed(ctx, "from the command") end,
})
"#;

/// A verb called with `await` holds its caller's answer until the try ends: neither request is
/// answered while the agent is at work and the line waits, and each is answered with the ending
/// once the line is typed.
#[test]
fn an_action_and_a_command_that_await_a_verb_answer_once_it_ends() {
    let files: &[(&str, &str)] = &[("plugin.toml", WAITER_MANIFEST), ("init.lua", WAITER_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("waiter", files)],
    );
    let mut control = daemon.connect();
    // A pane takes one queued line, so each caller types into a pane of its own.
    for (pane, tab) in [("p1", "t1"), ("p2", "t2")] {
        make(&mut control, create(pane, in_new_tab(tab)));
        daemon.run_agent(pane);
        daemon.set_agent_state(pane, proto::AgentState::Working);
    }

    let asking = |request: api::plugin_request::Request| {
        let mut program = daemon.api();
        let request = api::request::Request::Plugin(api::PluginRequest { request: Some(request) });
        std::thread::spawn(move || program.ask(request))
    };
    let action = asking(api::plugin_request::Request::RunAction(api::RunPluginAction {
        action: "waiter.say".to_string(),
        args_json: String::new(),
        pane: Some("p1".to_string()),
        caller_pane: None,
    }));
    let command = asking(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
        argv: vec!["say".into(), "--pane=p2".into()],
        ..Default::default()
    }));
    until_some("both lines to be queued", || {
        let queued = |pane: &proto::Pane| pane.pending.contains(&(proto::PanePending::Line as i32));
        snapshot(&mut control).panes.iter().all(queued).then_some(())
    });
    // Proving a negative: a handler that did not wait would have answered by now.
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!action.is_finished(), "the action answered before its line was typed");
    assert!(!command.is_finished(), "the command answered before its line was typed");

    daemon.set_agent_state("p1", proto::AgentState::Idle);
    daemon.set_agent_state("p2", proto::AgentState::Idle);
    let action = action.join().expect("the action's asker");
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = &action.answer.detail else {
        panic!("no action outcome: {:?}", action.answer);
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "done line"), "{outcome:?}");
    let command = command.join().expect("the command's asker");
    let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = &command.answer.detail else {
        panic!("no command outcome: {:?}", command.answer);
    };
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "done line"), "{outcome:?}");
}

const EXEC_MANIFEST: &str = r#"
name = "fixture"
version = "1.2.0"
api = "0.5"

[settings]
exec_concurrency = { type = "int", optional = true }
exec_timeout_ms = { type = "int", optional = true }
"#;

const EXEC_INIT: &str = r#"
local home = zeno.machine.home
zeno.action("run", { title = "Run" }, function()
  local result = zeno.exec({"/bin/sh", home .. "/fixture", "one argument"}, {
    cwd = home, stdin = "input", env = { FIXTURE = "env" }, max_output_bytes = 12
  })
  return { json = result }
end)
zeno.action("timeout", { title = "Timeout" }, function()
  local result = zeno.exec({"/bin/sh", home .. "/long"}, {cwd = home, timeout_ms = 500})
  return { json = result }
end)
zeno.action("long", { title = "Long", pane = "optional" }, function()
  return { json = zeno.exec({"/bin/sh", home .. "/long"}, {cwd = home}) }
end)
zeno.action("ping", { title = "Ping" }, function() return "pong" end)
zeno.action("fail", { title = "Fail" }, function() error("fixture failure", 0) end)
"#;

fn with_exec_plugin() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", EXEC_MANIFEST), ("init.lua", EXEC_INIT)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let home = daemon.root().join("home");
    std::fs::write(
        home.join("fixture"),
        r#"input=$(/bin/cat)
test -f "./fixture" || exit 2
printf '%s|%s|%s' "$1" "$input" "$FIXTURE"
printf 'stderr is longer than twelve bytes' >&2
exit 7
"#,
    )
    .unwrap();
    std::fs::write(
        home.join("long"),
        r#"trap '' TERM
printf '%s\n' "$$" > child.pid
/bin/sleep 30 &
wait
"#,
    )
    .unwrap();
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(S::SetPlugins(proto::session_request::SetPlugins {
            settings_json: r#"{"plugins":{"fixture":{"exec_concurrency":1}}}"#.into(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    daemon
}

fn exec_action(name: &str) -> proto::request::Service {
    session(S::RunPluginAction(proto::RunPluginAction {
        action: format!("fixture.{name}"),
        ..Default::default()
    }))
}

fn exec_outcome(answer: proto::Answer) -> proto::PluginActionOutcome {
    match answer.detail {
        Some(proto::answer::Detail::PluginActionOutcome(outcome)) => outcome,
        other => panic!("expected a plugin action outcome, got {other:?}: {}", answer.reason),
    }
}

fn exec_json(answer: proto::Answer) -> Value {
    let outcome = exec_outcome(answer);
    let json = outcome.json.as_deref().unwrap_or_else(|| panic!("no JSON in {outcome:?}"));
    serde_json::from_str(json).unwrap()
}

fn exec_status(control: &mut Control) -> proto::PluginReport {
    let status = session(S::PluginStatus(PluginStatus { name: "fixture".into() }));
    let answer = control.ask(status).answer;
    match answer.detail {
        Some(proto::answer::Detail::PluginStatus(report)) => report,
        other => panic!("expected plugin status, got {other:?}: {}", answer.reason),
    }
}

fn next_exec_answer(control: &mut Control) -> proto::Answer {
    until_some("the next exec reply", || {
        match control.next_message(std::time::Duration::from_millis(50)) {
            Some(proto::control_message::Message::Answer(answer)) => Some(answer),
            _ => None,
        }
    })
}

fn exec_events(control: &mut Control) -> Vec<Value> {
    plugin_log(control, "fixture", "", 100)
        .into_iter()
        .map(|line| serde_json::from_str::<Value>(&line).unwrap())
        .filter(|event| event["event"].as_str().unwrap().starts_with("plugin.exec."))
        .collect()
}

#[test]
fn exec_passes_argv_stdin_and_env_and_caps_each_output() {
    let daemon = with_exec_plugin();
    let mut control = daemon.connect();
    let result = exec_json(control.ask(exec_action("run")).answer);
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["ok"], false);
    assert_eq!(result["stdout"], "one argument");
    assert_eq!(result["stderr"], "stderr is lo");
    assert_eq!(result["stdout_truncated"], true);
    assert_eq!(result["stderr_truncated"], true);
    assert_eq!(result["timed_out"], false);
    assert!(result["duration_ms"].is_u64(), "{result:?}");

    let events = exec_events(&mut control);
    let [started, ended] = events.as_slice() else {
        panic!("expected two exec events: {events:?}")
    };
    assert_eq!(started["event"], "plugin.exec.started");
    assert_eq!(ended["event"], "plugin.exec.ended");
    assert_eq!(started["exec_id"], ended["exec_id"]);
    assert_eq!(ended["exit_code"], "7");
    assert_eq!(ended["ok"], "false");
    let said = serde_json::to_string(&events).unwrap();
    for private in ["one argument", "FIXTURE", "/fixture", "stderr is lo", "input"] {
        assert!(!said.contains(private), "{said}");
    }
}

#[test]
fn exec_times_out_while_the_group_holds_the_pipes_open() {
    let daemon = with_exec_plugin();
    let mut control = daemon.connect();
    let request = control.send(exec_action("timeout"));
    let result = next_exec_answer(&mut control);
    assert_eq!(result.id, request);
    let result = exec_json(result);
    assert_eq!(result["timed_out"], true);
    assert_eq!(result["signal"], libc::SIGKILL);
    let events = exec_events(&mut control);
    let [started, timeout, ended] = events.as_slice() else {
        panic!("expected start, timeout and end events: {events:?}");
    };
    assert_eq!(started["event"], "plugin.exec.started");
    assert_eq!(timeout["event"], "plugin.exec.timeout");
    assert_eq!(ended["event"], "plugin.exec.ended");
    assert_eq!(timeout["exec_id"], started["exec_id"]);
    assert_eq!(ended["exec_id"], started["exec_id"]);
    assert_eq!(timeout["duration_ms"], ended["duration_ms"]);
    assert_eq!(ended["ok"], "false");
}

#[test]
fn exec_status_reports_admission_results_and_recent_lua_errors() {
    let daemon = with_exec_plugin();
    let mut control = daemon.connect();
    let failed = exec_json(control.ask(exec_action("run")).answer);
    let timed_out = exec_json(control.ask(exec_action("timeout")).answer);
    let lua_error = exec_outcome(control.ask(exec_action("fail")).answer);
    assert_ne!(lua_error.exit, 0);

    let report = exec_status(&mut control);
    assert_eq!(report.invocations_total, 5);
    assert_eq!(report.errors_total, 1);
    assert!(report.memory_peak_bytes >= report.memory_bytes);
    assert_eq!(report.exec_active, 0);
    assert_eq!(report.exec_total, 2);
    assert_eq!(report.exec_failed, 2);
    assert_eq!(report.exec_timed_out, 1);
    assert_eq!(
        report.exec_slowest_ms,
        failed["duration_ms"].as_u64().unwrap().max(timed_out["duration_ms"].as_u64().unwrap())
    );
    let [error] = report.recent_errors.as_slice() else {
        panic!("expected one error, got {:?}", report.recent_errors);
    };
    assert!(error.at_ms > 0);
    assert_eq!(error.handler, "action \"fail\"");
    assert_eq!(error.message, "fixture failure");
    assert!(error.traceback.contains("init.lua"), "{error:?}");
}

#[test]
fn exec_wait_leaves_control_responsive_and_disable_reaps_the_child() {
    let daemon = with_exec_plugin();
    let mut control = daemon.connect();
    let running = control.send(exec_action("long"));
    let pid = until_some("the subprocess to start", || {
        let bytes = std::fs::read_to_string(daemon.root().join("home/child.pid")).ok()?;
        bytes.trim().parse::<i32>().ok().filter(|pid| *pid > 1)
    });
    let ping = control.send(exec_action("ping"));
    let reply = next_exec_answer(&mut control);
    assert_eq!(reply.id, ping);
    assert_eq!(exec_outcome(reply).stdout, "pong");
    std::fs::remove_file(daemon.root().join("home/child.pid")).unwrap();
    let waiting = control.send(exec_action("long"));
    let report = until_some("the second exec to be taken", || {
        Some(exec_status(&mut control)).filter(|report| report.exec_total == 2)
    });
    assert_eq!(report.exec_active, 2);
    assert!(!daemon.root().join("home/child.pid").exists(), "the second did not wait its turn");

    let _ = control
        .send(session(S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false })));
    let mut callers = vec![running, waiting];
    until(
        "both cancelled callers' replies",
        || {
            let reply = next_exec_answer(&mut control);
            if let Some(caller) = callers.iter().position(|caller| *caller == reply.id) {
                callers.remove(caller);
                assert_eq!(exec_json(reply)["reason"], "cancelled");
            }
            callers.is_empty()
        },
        || "one never came".to_string(),
    );
    until_some("the cancelled process to be reaped", || {
        // SAFETY: signal zero only checks whether the fixture's PID exists.
        let gone = unsafe { libc::kill(pid, 0) } == -1;
        gone.then_some(())
    });
}

#[test]
fn exec_on_a_link_leaves_requests_from_another_api_connection_responsive() {
    let far = with_exec_plugin();
    make(&mut far.connect(), create("owned", in_new_tab("tab")));
    let near = daemon();
    let mut following = following(&near);
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following, 1);
    client.event_matching("owned pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "owned"))
    });

    let request = client.send(run_action("fixture.long", Some("owned"), None));
    until_file(&far.root().join("home/child.pid"), "the linked subprocess to start");
    let other = near.api().ask(read_pane("owned", None));
    assert_eq!(other.outcome(), api::Outcome::Done, "{:?}", other.answer);

    expect(
        &mut far.connect(),
        session(S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false })),
        proto::Outcome::Done,
    );
    let reply = until_some("the linked exec reply", || {
        match client.next_message(std::time::Duration::from_millis(50)) {
            Some(api::daemon_message::Message::Answer(answer)) => Some(answer),
            _ => None,
        }
    });
    assert_eq!(reply.correlation, request);
    let Some(api::answer::Detail::PluginActionOutcome(outcome)) = reply.detail else {
        panic!("no action outcome: {reply:?}");
    };
    let result: Value = serde_json::from_str(outcome.json.as_deref().unwrap()).unwrap();
    assert_eq!(result["reason"], "cancelled");
}

#[test]
fn exec_handoff_answers_the_waiter_and_reaps_the_old_child() {
    let mut daemon = with_exec_plugin();
    let mut control = daemon.connect();
    let running = control.send(exec_action("long"));
    let pid = until_some("the subprocess to start", || {
        let bytes = std::fs::read_to_string(daemon.root().join("home/child.pid")).ok()?;
        bytes.trim().parse::<i32>().ok().filter(|pid| *pid > 1)
    });
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let reply = next_exec_answer(&mut control);
    assert_eq!(reply.id, running);
    assert_eq!(exec_outcome(reply.clone()).exit, 75);
    assert_eq!(exec_json(reply)["reason"], "handoff");
    until_some("the old daemon's subprocess to be reaped", || {
        // SAFETY: signal zero only checks whether the fixture's PID exists.
        let gone = unsafe { libc::kill(pid, 0) } == -1;
        gone.then_some(())
    });
}

#[test]
fn exec_takes_the_login_path_once_probed_and_names_what_it_could_not_start() {
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let scratch = Cleanup(std::env::temp_dir().join(format!("zeno-login-{}", std::process::id())));
    let shell = scratch.0.join("login-shell");
    let bin = scratch.0.join("bin");
    let phase = scratch.0.join("phase");
    std::fs::create_dir_all(&scratch.0).unwrap();
    zeno_harness::write_script(
        &bin.join("zeno-login-fixture"),
        "printf '%s:%s' \"$PROFILE\" \"$OVERRIDE\"",
    );
    zeno_harness::write_script(
        &shell,
        r#"
case "$1" in
  -l) shift ;;
  *) exit 9 ;;
esac
PROFILE=$(/bin/cat "$LOGIN_PHASE")
test "$PROFILE" != hung || exec /bin/sleep 20
test "$PROFILE" != initial || /bin/sleep 0.5
PATH="$LOGIN_FIXTURES:$PATH"
OVERRIDE=profile
export PATH PROFILE OVERRIDE
printf 'a login profile can print a notice\n'
exec /bin/sh "$@"
"#,
    );
    std::fs::write(&phase, "initial").unwrap();
    let files: &[(&str, &str)] = &[
        ("plugin.toml", MANIFEST),
        (
            "init.lua",
            r#"
zeno.action("run", { title = "Run" }, function()
  return { json = zeno.exec({"zeno-login-fixture"}, {env = {OVERRIDE = "given"}}) }
end)
"#,
        ),
    ];
    let daemon = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("fixture", files)],
        &[
            ("SHELL", shell.to_str().unwrap()),
            ("PATH", "/usr/bin:/bin"),
            ("LOGIN_FIXTURES", bin.to_str().unwrap()),
            ("LOGIN_PHASE", phase.to_str().unwrap()),
        ],
    );
    let mut control = daemon.connect();
    // The probe runs in the background, and a program started before it answers waits for it.
    assert_eq!(exec_json(control.ask(exec_action("run")).answer)["stdout"], "initial:given");
    assert!(
        logged_by(&daemon, None)
            .iter()
            .any(|record| record["event"] == "plugin.exec.login_resolved")
    );

    let reload = |control: &mut Control| {
        expect(
            control,
            session(S::SetPlugins(proto::session_request::SetPlugins::default())),
            proto::Outcome::Done,
        );
    };
    std::fs::write(&phase, "refreshed").unwrap();
    reload(&mut control);
    assert_eq!(exec_json(control.ask(exec_action("run")).answer)["stdout"], "refreshed:given");

    std::fs::write(&phase, "hung").unwrap();
    reload(&mut control);
    let missing = exec_json(control.ask(exec_action("run")).answer);
    assert_eq!(missing["reason"], "not_found");
    let error = missing["error"].as_str().unwrap();
    assert!(error.starts_with("could not start `zeno-login-fixture`: "), "{error}");
    assert!(error.contains("no directory on PATH holds it. PATH is /usr/bin:/bin"), "{error}");
}

#[test]
fn fs_replaces_a_file_atomically_and_refuses_oversized_io() {
    use std::io::Read;

    let init = r#"
local path = "~/nested/file"
zeno.action("file-create", { title = "Create" }, function()
  assert(not zeno.fs.stat(path).exists)
  assert(zeno.fs.write(path, "old\0data", {create_parents = true}).bytes == 8)
end)
zeno.action("file-update", { title = "Update" }, function()
  assert(zeno.fs.write(path, "new").ok)
  assert(zeno.fs.write(path, "\255", {append = true}).bytes == 1)
  local data = zeno.fs.read(path)
  local stat = zeno.fs.stat(path)
  assert(data.ok and data.content == "new\255" and data.bytes == 4)
  assert(stat.ok and stat.exists and stat.kind == "file" and stat.size_bytes == data.bytes)
  assert(type(stat.modified_at_ms) == "number")
  assert(zeno.fs.read(path, {max_bytes = 3}).reason == "too_large")
  assert(zeno.fs.write(path, string.rep("x", 4 * 1024 * 1024 + 1)).reason == "too_large")
  assert(not pcall(zeno.fs.read, "~/nested/file\0"))
  return "updated"
end)
"#;
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    assert_eq!(exec_outcome(control.ask(exec_action("file-create")).answer).exit, 0);
    let path = daemon.root().join("home/nested/file");
    let mut old = std::fs::File::open(&path).unwrap();
    let updated = exec_outcome(control.ask(exec_action("file-update")).answer);
    assert_eq!((updated.exit, updated.stdout.as_str()), (0, "updated"), "{updated:?}");
    assert_eq!(std::fs::read(path).unwrap(), b"new\xff");
    let mut original = Vec::new();
    old.read_to_end(&mut original).unwrap();
    assert_eq!(original, b"old\0data");
    assert_eq!(std::fs::read_dir(daemon.root().join("home/nested")).unwrap().count(), 1);
}

#[test]
fn fs_refuses_io_on_a_fifo_and_reports_its_kind() {
    use std::os::unix::ffi::OsStrExt;

    let init = r#"
zeno.action("fifo", { title = "Check FIFO" }, function()
  local path = "~/pipe"
  assert(zeno.fs.stat(path).kind == "fifo")
  assert(zeno.fs.read(path).reason == "not_regular")
  assert(zeno.fs.write(path, "should not open", {append = true}).reason == "not_regular")
  return "refused"
end)
"#;
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let path = daemon.root().join("home/pipe");
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a live C string under this test's private scratch directory.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let outcome = exec_outcome(daemon.connect().ask(exec_action("fifo")).answer);
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "refused"), "{outcome:?}");
}

const MAKER_MANIFEST: &str = "name = \"maker\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

/// An action that makes a pane and answers with the pane its intent names.
const MAKER_INIT: &str = r#"
zeno.action("make", {
  title = "Make", pane = "optional",
  args = { op = { type = "string" }, out = { type = "string" } },
}, function(ctx)
  local made = zeno.pane.new{ operation = ctx.args.op, await = true, name = "made",
    command = { "sh", "-c", "echo \"$MADE_FOR\" >> " .. ctx.args.out },
    env = { MADE_FOR = "a b" }, helper_of = ctx.pane }
  return table.concat({ made.outcome, made.reason or "", made.pane or "", made.callsign or "",
    tostring(made.already) }, "|")
end)
"#;

/// A plugin makes a pane and waits for it: the ending names the pane, which runs the command
/// with its words quoted and its variables set. Asking again under the same operation makes
/// nothing and names the same pane, and a helper is made hidden under its parent.
#[test]
fn a_plugin_makes_a_pane_once_for_an_operation_and_hears_which() {
    let files: &[(&str, &str)] = &[("plugin.toml", MAKER_MANIFEST), ("init.lua", MAKER_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("maker", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let out = daemon.root().join("made-for");
    let make_one = |op: &str, pane: Option<&str>| {
        let run = api::RunPluginAction {
            action: "maker.make".to_string(),
            args_json: serde_json::json!({ "op": op, "out": out.display().to_string() })
                .to_string(),
            pane: pane.map(str::to_string),
            caller_pane: None,
        };
        let request = api::plugin_request::Request::RunAction(run);
        let asked = daemon
            .api()
            .ask(api::request::Request::Plugin(api::PluginRequest { request: Some(request) }));
        match asked.answer.detail {
            Some(api::answer::Detail::PluginActionOutcome(outcome)) => outcome.stdout,
            other => panic!("no action outcome: {other:?}"),
        }
    };

    let first = make_one("one", None);
    let fields: Vec<&str> = first.split('|').collect();
    assert_eq!((fields[0], fields[1], fields[4]), ("done", "", "nil"), "{first}");
    let (pane, callsign) = (fields[2].to_string(), fields[3].to_string());
    assert!(!pane.is_empty() && !callsign.is_empty(), "{first}");
    until_some("the pane's command to run", || {
        std::fs::read_to_string(&out).ok().filter(|said| said == "a b\n")
    });
    let held = snapshot(&mut control);
    let made = held.panes.iter().find(|held| held.pane == pane).expect("the pane it named");
    assert_eq!(made.name.as_deref(), Some("made"));
    assert_eq!(made.callsign.as_deref(), Some(callsign.as_str()));
    assert!(made.parent.is_none() && !made.quiet, "{made:?}");

    assert_eq!(make_one("one", None), format!("done||{pane}|{callsign}|true"));
    assert_eq!(snapshot(&mut control).panes.len(), 2, "a repeat made a second pane");

    let helper = make_one("two", Some("p1"));
    let named = helper.split('|').nth(2).expect("a pane").to_string();
    let held = snapshot(&mut control);
    let made = held.panes.iter().find(|held| held.pane == named).expect("the helper");
    assert_eq!(made.parent.as_deref(), Some("p1"), "{helper}");
    assert!(made.quiet, "a helper is quiet unless asked otherwise: {made:?}");
    assert!(held.tabs.iter().any(|tab| tab.hidden), "a helper is made hidden");
}

const SHOWER_MANIFEST: &str = "name = \"shower\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

const SHOWER_INIT: &str = r#"
zeno.action("show", { title = "Show", pane = "required" }, function(ctx)
  local ended = zeno.pane.show(ctx.pane, { await = true })
  return ended.outcome .. "|" .. tostring(ended.reason or "")
end)
"#;

/// Showing a helper from Lua restores its helpers' tab label to the parent's current name when
/// only Zeno has named the tab, and keeps a person's custom tab name.
#[test]
fn lua_pane_show_restores_a_helpers_tab_label_unless_renamed_by_a_person() {
    let files: &[(&str, &str)] = &[("plugin.toml", SHOWER_MANIFEST), ("init.lua", SHOWER_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("shower", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, helper("h1", "p1", among_helpers("t2", "p1's helpers")));

    expect(
        &mut control,
        pane(pane_request::Request::Rename(pane_request::Rename {
            pane: "p1".into(),
            name: Some("integrator".into()),
        })),
        proto::Outcome::Done,
    );

    let show = |pane: &str| {
        let run = api::RunPluginAction {
            action: "shower.show".to_string(),
            args_json: "{}".to_string(),
            pane: Some(pane.to_string()),
            caller_pane: None,
        };
        let request = api::plugin_request::Request::RunAction(run);
        let asked = daemon
            .api()
            .ask(api::request::Request::Plugin(api::PluginRequest { request: Some(request) }));
        match asked.answer.detail {
            Some(api::answer::Detail::PluginActionOutcome(outcome)) => outcome.stdout,
            other => panic!("no action outcome: {other:?}"),
        }
    };

    assert_eq!(show("h1"), "done|");
    let shown =
        snapshot(&mut control).tabs.into_iter().find(|tab| tab.tab == "t2").expect("helpers tab");
    assert!(!shown.hidden);
    assert_eq!(
        shown.label.as_ref().and_then(|label| label.text.as_deref()),
        Some("integrator's helpers"),
        "{shown:?}"
    );
    assert_eq!(
        shown.label.as_ref().map(|label| label.generation),
        Some(zeno_core::making::HELPERS_TAB_GENERATION)
    );

    // Person renames the tab (generation > HELPERS_TAB_GENERATION), hides it, and renames p1.
    expect(
        &mut control,
        tab(proto::tab_request::Request::Rename(proto::tab_request::Rename {
            tab: "t2".into(),
            label: Some(proto::Label { text: Some("my helpers".into()), generation: 2 }),
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        tab(proto::tab_request::Request::SetHidden(proto::tab_request::SetHidden {
            tab: "t2".into(),
            hidden: true,
            label: None,
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        pane(pane_request::Request::Rename(pane_request::Rename {
            pane: "p1".into(),
            name: Some("director".into()),
        })),
        proto::Outcome::Done,
    );

    assert_eq!(show("h1"), "done|");
    let shown =
        snapshot(&mut control).tabs.into_iter().find(|tab| tab.tab == "t2").expect("helpers tab");
    assert!(!shown.hidden);
    assert_eq!(
        shown.label.as_ref().and_then(|label| label.text.as_deref()),
        Some("my helpers"),
        "person-renamed helpers tab must keep its label: {shown:?}"
    );
}

const DRAWER_MANIFEST: &str = "name = \"drawer\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";

/// An action that opens a canvas beside its pane, writes it, and reads it back.
const DRAWER_INIT: &str = r#"
zeno.action("draw", {
  title = "Draw", pane = "required", args = { op = { type = "string" } },
}, function(ctx)
  local opened = zeno.canvas.open{ operation = ctx.args.op, await = true, kind = "markdown",
    body = "*One*", title = "Report", beside = ctx.pane, side = "right" }
  if opened.outcome ~= "done" then return "open: " .. tostring(opened.reason) end
  local written = zeno.canvas.write(opened.pane,
    { await = true, kind = "html", body = "<p>two</p>", title = "Report" })
  local doc = zeno.canvas.read(opened.pane)
  local none, why = zeno.canvas.read(ctx.pane)
  local no_canvas = zeno.canvas.write(ctx.pane, { await = true, kind = "markdown", body = "x" })
  return table.concat({ opened.pane, opened.callsign, tostring(opened.revision),
    tostring(opened.already), written.outcome, tostring(written.revision), doc.kind, doc.body,
    tostring(doc.revision), tostring(none), why, no_canvas.reason }, "|")
end)
"#;

/// A plugin opens a canvas and waits for it, writes it and reads it back: each ending carries
/// the revision, and the read is the document as written. Asking again under the same operation
/// opens nothing and names the same canvas. A pane that holds no canvas can be neither read nor
/// written.
#[test]
fn a_plugin_opens_a_canvas_once_for_an_operation_then_writes_and_reads_it() {
    let files: &[(&str, &str)] = &[("plugin.toml", DRAWER_MANIFEST), ("init.lua", DRAWER_INIT)];
    let daemon = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("drawer", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let draw = || {
        let run = api::RunPluginAction {
            action: "drawer.draw".to_string(),
            args_json: serde_json::json!({ "op": "report" }).to_string(),
            pane: Some("p1".to_string()),
            caller_pane: None,
        };
        let request = api::plugin_request::Request::RunAction(run);
        let asked = daemon
            .api()
            .ask(api::request::Request::Plugin(api::PluginRequest { request: Some(request) }));
        match asked.answer.detail {
            Some(api::answer::Detail::PluginActionOutcome(outcome)) => outcome.stdout,
            other => panic!("no action outcome: {other:?}"),
        }
    };

    let first = draw();
    let fields: Vec<&str> = first.split('|').collect();
    assert_eq!(fields.len(), 12, "{first}");
    let (pane, callsign) = (fields[0].to_string(), fields[1].to_string());
    assert_eq!(
        fields[2..],
        ["1", "nil", "done", "2", "html", "<p>two</p>", "2", "nil", "cannot", "cannot"]
    );
    let held = snapshot(&mut control);
    let canvas = held.panes.iter().find(|held| held.pane == pane).expect("the canvas it named");
    assert_eq!(canvas.callsign.as_deref(), Some(callsign.as_str()));
    assert_eq!(canvas.canvas().map(|canvas| canvas.revision), Some(2), "{canvas:?}");
    assert_eq!(held.tabs.len(), 1, "the canvas split the pane it was opened beside");

    let again = draw();
    let fields: Vec<&str> = again.split('|').collect();
    assert_eq!(fields[..4], [pane.as_str(), callsign.as_str(), "1", "true"], "{again}");
    assert_eq!(fields[5], "3", "the second run wrote the same canvas again: {again}");
    assert_eq!(snapshot(&mut control).panes.len(), 2, "a repeat opened a second canvas");
}

const SPAWN_MANIFEST: &str = r#"
name = "fixture"
version = "1.2.0"
api = "0.5"

[settings]
marker = { type = "string", optional = true }
"#;

const SPAWN_INIT: &str = r#"
local handle, ended
local delivered = {}
local loads = (zeno.store:get("loads") or 0) + 1
zeno.store:set("loads", loads)
local function start(argv)
  local running, err = zeno.spawn(argv, {
    streams = "both",
    coalesce_ms = 10,
    match = "^ok ",
    env = { OVERRIDE = "option" },
    on_lines = function(batch)
      for _, line in ipairs(batch.lines) do delivered[#delivered + 1] = line end
    end,
    on_exit = function(result) ended = result end
  })
  if err then return { json = err } end
  handle = running
  return { json = { started = true } }
end
zeno.action("stream", { title = "Stream" }, function()
  return start({"zeno-stream-fixture"})
end)
zeno.action("long", { title = "Start" }, function()
  return start({"/bin/sh", "spawn-long"})
end)
zeno.action("stop", { title = "Stop" }, function()
  handle:stop()
end)
zeno.action("status", { title = "Status" }, function()
  return { json = { lines = delivered, ended = ended, marker = zeno.config.marker, loads = loads } }
end)
"#;

fn with_spawn_plugin(environment: &[(&str, &str)]) -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", SPAWN_MANIFEST), ("init.lua", SPAWN_INIT)];
    Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("fixture", files)],
        environment,
    )
}

fn fixture_action(control: &mut Control, name: &str) -> Value {
    exec_json(control.ask(exec_action(name)).answer)
}

#[test]
fn exec_matches_stdout_lines_beyond_the_capture_limit() {
    let init = r#"
zeno.action("match", {title = "Match"}, function()
  local ran = zeno.exec({"/bin/sh", "-c", "printf 'noise\nready'; exit 4"}, {
    match = "^ready$", max_output_bytes = 3,
  })
  return {json = ran}
end)
zeno.action("stderr", {title = "Stderr"}, function()
  return {json = zeno.exec({"/bin/sh", "-c", "echo ready >&2"}, { match = "^ready$" })}
end)
zeno.action("invalid", {title = "Invalid"}, function()
  return {json = zeno.exec({"/bin/true"}, { match = "[" })}
end)
"#;
    let files = &[("plugin.toml", SPAWN_MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    let matched = fixture_action(&mut control, "match");
    assert_eq!(matched["matched"], true);
    assert_eq!(matched["exit_code"], 4);
    assert_eq!(matched["stdout"], "noi");
    assert_eq!(fixture_action(&mut control, "stderr")["matched"], false);
    let refused = fixture_action(&mut control, "invalid");
    assert_eq!(refused["reason"], "invalid_match");
    assert_eq!(refused["matched"], false);
    assert_eq!(listed(&mut control).plugins[0].exec_total, 2);
}

#[test]
fn spawn_await_returns_the_os_launch_result_before_output_callbacks() {
    let init = r#"
local armed = false
zeno.on("daemon.started", function()
  local ok, err = pcall(zeno.spawn, {"/bin/true"}, {await = true})
  assert(not ok and tostring(err):find("await", 1, true))
  zeno.store:set("listener_refused", true)
end)
zeno.action("bad-cwd", {title = "Try bad directory"}, function()
  local handle, err = zeno.spawn({"/bin/true"}, {
    cwd = "/dev/null", await = true,
    on_exit = function() zeno.store:set("bad_callback", true) end,
  })
  assert(handle == nil and err.error ~= nil)
  return {json = err}
end)
zeno.action("good", {title = "Launch a shell"}, function()
  local handle, err = zeno.spawn({"/bin/sh", "-c", "echo ready; exit 127"}, {
    await = true,
    on_lines = function(batch)
      zeno.store:set("line", { armed = armed, value = batch.lines[1] })
    end,
    on_exit = function(result) zeno.store:set("exit", result.exit_code) end,
  })
  assert(handle and not err)
  armed = true
  return {json = {started = true}}
end)
"#;
    let files = &[("plugin.toml", SPAWN_MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut control = daemon.connect();
    saved_once(&daemon, "listener_refused", &true.into());
    assert!(fixture_action(&mut control, "bad-cwd")["error"].is_string());
    assert_eq!(fixture_action(&mut control, "good")["started"], true);
    let saved = saved_once(&daemon, "exit", &127.into());
    assert_eq!(saved["global"]["line"], serde_json::json!({ "armed": true, "value": "ready" }));
    assert!(saved["global"].get("bad_callback").is_none());
}

#[test]
fn spawn_streams_selected_lines_from_the_login_path_and_daemon_home() {
    let scratch = crate::claude_code::Scratch::new("spawn-login");
    let shell = scratch.0.join("login");
    let fixture = scratch.0.join("zeno-stream-fixture");
    zeno_harness::write_script(
        &shell,
        r#"shift; export PATH="$FIXTURE_BIN:$PATH"; exec /bin/sh "$@""#,
    );
    zeno_harness::write_script(
        &fixture,
        r#"test -f where-am-i || exit 99
printf 'ignored\nok %s\n' "$OVERRIDE"
printf 'ok stderr' >&2
exit 7"#,
    );
    let daemon = with_spawn_plugin(&[
        ("SHELL", shell.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("FIXTURE_BIN", scratch.0.to_str().unwrap()),
    ]);
    std::fs::write(daemon.root().join("home/where-am-i"), []).unwrap();
    let mut control = daemon.connect();
    assert_eq!(fixture_action(&mut control, "stream")["started"], true);

    let status = until_some("the streamed child to finish", || {
        let status = fixture_action(&mut control, "status");
        (!status["ended"].is_null()).then_some(status)
    });
    assert_eq!(status["ended"]["exit_code"], 7, "{status:?}");
    let mut lines = status["lines"].as_array().unwrap().clone();
    lines.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(lines, ["ok option", "ok stderr"]);
    let report = &listed(&mut control).plugins[0];
    assert_eq!((report.spawn_active, report.spawn_total, report.spawn_lines_delivered), (0, 1, 2));
}

fn start_long_spawn(daemon: &Daemon, control: &mut Control) -> (i32, i32) {
    let home = daemon.root().join("home");
    std::fs::write(
        home.join("spawn-long"),
        r#"
trap '' TERM
/bin/sleep 60 &
printf '%s %s\n' "$$" "$!" > spawn-pids
printf 'ok ready\n'
wait
"#,
    )
    .unwrap();
    assert_eq!(fixture_action(control, "long")["started"], true);
    until_some("the subprocess and its child to start", || {
        let bytes = std::fs::read_to_string(home.join("spawn-pids")).ok()?;
        let (leader, child) = bytes.trim().split_once(' ')?;
        Some((leader.parse().ok()?, child.parse().ok()?))
    })
}

fn process_exiting(pid: i32) -> bool {
    let state = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap()
        .stdout;
    let state = String::from_utf8_lossy(&state);
    state.trim().is_empty() || state.trim_start().starts_with('Z')
}

/// The daemon blocks this signal for itself, and a program that got the block from it would never
/// be asked to end, only killed.
#[test]
fn a_program_can_be_asked_to_end() {
    let init = r#"
zeno.action("ask", {title = "Ask"}, function()
  return {json = zeno.exec({"/bin/sh", "-c", [[
    trap "echo asked; exit 0" TERM
    kill -TERM $$
    echo "never asked"
  ]]})}
end)
"#;
    let files = &[("plugin.toml", SPAWN_MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    assert_eq!(fixture_action(&mut daemon.connect(), "ask")["stdout"], "asked\n");
}

#[test]
fn spawn_stop_reaps_the_process_group_and_suppresses_exit() {
    let daemon = with_spawn_plugin(&[]);
    let mut control = daemon.connect();
    let (leader, child) = start_long_spawn(&daemon, &mut control);
    assert!(!process_exiting(leader));
    assert!(!process_exiting(child));
    assert_eq!(listed(&mut control).plugins[0].spawn_active, 1);
    assert_eq!(exec_outcome(control.ask(exec_action("stop")).answer).exit, 0);
    until_some("the process group to be terminated", || {
        (process_exiting(leader) && process_exiting(child)).then_some(())
    });
    assert!(fixture_action(&mut control, "status")["ended"].is_null());
}

pub(crate) fn push_settings(control: &mut Control, settings_json: &str) {
    expect(
        control,
        session(S::SetPlugins(proto::session_request::SetPlugins {
            settings_json: settings_json.into(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
}

#[test]
fn spawn_survives_a_push_that_changes_only_its_plugin_settings() {
    let daemon = with_spawn_plugin(&[]);
    let home = daemon.root().join("home");
    std::fs::write(
        home.join("spawn-long"),
        r#"
printf 'ok before %s\n' "$$"
while [ ! -f spawn-finish ]; do /bin/sleep 0.05; done
printf 'ok after %s\n' "$$"
"#,
    )
    .unwrap();
    let mut control = daemon.connect();
    assert_eq!(fixture_action(&mut control, "long")["started"], true);

    let before = until_some("the child to report its PID", || {
        let status = fixture_action(&mut control, "status");
        status["lines"][0].as_str().map(str::to_owned)
    });
    push_settings(&mut control, r#"{"plugins":{"fixture":{"marker":"new"}}}"#);
    let configured = fixture_action(&mut control, "status");
    assert_eq!(configured["marker"], "new");
    assert_eq!(configured["lines"][0], before);
    std::fs::write(home.join("spawn-finish"), []).unwrap();
    let status = until_some("the same child to finish", || {
        let status = fixture_action(&mut control, "status");
        (!status["ended"].is_null()).then_some(status)
    });
    assert_eq!(status["ended"]["exit_code"], 0);
    assert_eq!(status["lines"][1], before.replace("before", "after"));
}

#[test]
fn spawn_limit_change_reaps_running_children_and_sets_admission() {
    let daemon = with_spawn_plugin(&[]);
    let mut control = daemon.connect();
    push_settings(&mut control, r#"{"max_spawns":1}"#);
    let loads = fixture_action(&mut control, "status")["loads"].as_u64().unwrap();
    let (leader, child) = start_long_spawn(&daemon, &mut control);
    assert_eq!(fixture_action(&mut control, "long")["reason"], "spawn_limit");
    push_settings(&mut control, r#"{"max_spawns":0}"#);
    assert_eq!(fixture_action(&mut control, "status")["loads"], loads + 1);
    until_some("the old limit's process group to be terminated", || {
        (process_exiting(leader) && process_exiting(child)).then_some(())
    });
    assert_eq!(fixture_action(&mut control, "long")["reason"], "spawn_limit");
    assert!(fixture_action(&mut control, "status")["ended"].is_null());
}

#[test]
fn spawn_handoff_reaps_the_old_process_group() {
    let mut daemon = with_spawn_plugin(&[]);
    let (leader, child) = start_long_spawn(&daemon, &mut daemon.connect());
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    until_some("the handed-off daemon's process group to be terminated", || {
        (process_exiting(leader) && process_exiting(child)).then_some(())
    });
}

#[test]
fn spawn_pid_watch_observes_real_exit_and_refuses_a_stale_identity() {
    use std::process::{Command, Stdio};

    let init = r#"
local ended = {}
zeno.action("watch-pid", { title = "Watch", args = {
  pid = { type = "int" }, expected = { type = "int" }, stop = { type = "bool", default = false },
}}, function(ctx)
  local handle, info = zeno.proc.watch_pid(ctx.args.pid, {
    expected_start_time_ns = ctx.args.expected,
    on_exit = function(result) ended[#ended + 1] = result end,
  })
  if ctx.args.stop and handle then handle:stop() end
  return { json = info }
end)
zeno.action("pid-exits", {title = "Exits"}, function() return {json = ended} end)
"#;
    let files: &[(&str, &str)] = &[("plugin.toml", SPAWN_MANIFEST), ("init.lua", init)];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)]);
    let mut child =
        Command::new("/bin/cat").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let pid = child.id();
    let mut control = daemon.connect();
    let watch = |control: &mut Control, expected_start_time_ns: Option<u64>, stop: bool| {
        let mut args = serde_json::json!({"pid": pid, "stop": stop});
        if let Some(start_time_ns) = expected_start_time_ns {
            args["expected"] = start_time_ns.into();
        }
        exec_json(
            control
                .ask(session(S::RunPluginAction(proto::RunPluginAction {
                    action: "fixture.watch-pid".into(),
                    args_json: args.to_string(),
                    ..Default::default()
                })))
                .answer,
        )
    };
    let info = watch(&mut control, None, false);
    assert_eq!(info["pid"], pid, "{info:?}");
    let stamp_ns = info["start_time_ns"].as_u64().expect("the process identity");
    assert!(stamp_ns > 1_000_000_000);
    assert_eq!(watch(&mut control, Some(stamp_ns - 1), false), info);
    assert_eq!(watch(&mut control, Some(stamp_ns), true), info);
    let expected = |gone, reason| {
        let mut event = serde_json::json!({"pid": pid, "already_gone": gone});
        if let Some(why) = reason {
            event["reason"] = Value::String(why);
        }
        event
    };
    let reused = expected(true, Some("pid_reused".to_string()));
    until_some("the stale identity to be reported while the process lives", || {
        (fixture_action(&mut control, "pid-exits")[0] == reused).then_some(())
    });
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let natural = expected(false, None);
    until_some("the kernel exit to reach Lua", || {
        (fixture_action(&mut control, "pid-exits")[1] == natural).then_some(())
    });
    let gone = watch(&mut control, Some(stamp_ns), false);
    assert_eq!(gone, serde_json::json!({"pid": pid}));
    let missing = expected(true, Some("gone".to_string()));
    let exits = until_some("the reaped process to be reported immediately", || {
        let exits = fixture_action(&mut control, "pid-exits");
        (exits.as_array()?.len() >= 3).then_some(exits)
    });
    assert_eq!(exits, serde_json::json!([reused, natural, missing]));
}

#[test]
fn spawn_can_restart_while_the_old_process_group_is_still_stopping() {
    let daemon = with_spawn_plugin(&[]);
    let mut control = daemon.connect();
    push_settings(&mut control, r#"{"max_spawns":1}"#);
    let (leader, child) = start_long_spawn(&daemon, &mut control);

    expect(
        &mut control,
        session(S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        session(S::EnablePlugin(EnablePlugin { name: "fixture".into() })),
        proto::Outcome::Done,
    );
    assert_eq!(fixture_action(&mut control, "long")["started"], true);
    until_some("the retired group's processes to exit", || {
        (process_exiting(leader) && process_exiting(child)).then_some(())
    });
}
