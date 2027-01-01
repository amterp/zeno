//! Plugins an app pushes to a daemon (`docs/lua-plugins.md`, sections 10.2 and 13): a push is
//! checked plugin by plugin, written as the generation that runs, kept for a daemon that restarts
//! with no app attached, and its settings resolved for each pane.

use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;

use proto::session_request::{ListPlugins, PluginFile, PushedPlugin, Request as S, SetPlugins};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::plugin_isolation::HeldFile;
use crate::plugins::{logged_by, saved_when, state_directory, state_files};
use crate::support::*;

/// Counts its loads in its store.
const COUNTING: &str = r#"zeno.store:set("loads", (zeno.store:get("loads") or 0) + 1)"#;

pub(super) fn file(path: &str, content: &str) -> PluginFile {
    PluginFile {
        path: path.to_string(),
        content: content.as_bytes().to_vec(),
        sha256: Sha256::digest(content.as_bytes()).to_vec(),
    }
}

/// The user plugin, from an `init.lua` holding `init`.
pub(crate) fn init_lua(init: &str) -> PushedPlugin {
    PushedPlugin {
        source: proto::PluginSourceKind::User.into(),
        name: "user".to_string(),
        files: vec![file("init.lua", init)],
        ..PushedPlugin::default()
    }
}

pub(super) fn set_plugins(plugins: Vec<PushedPlugin>, settings: &Value) -> proto::request::Service {
    session(S::SetPlugins(SetPlugins {
        plugins,
        settings_json: if settings.is_null() { String::new() } else { settings.to_string() },
        pushed_by: "a test".to_string(),
        ..SetPlugins::default()
    }))
}

fn push(control: &mut Control, plugins: Vec<PushedPlugin>, settings: &Value) -> proto::Answer {
    control.ask(set_plugins(plugins, settings)).answer
}

pub(super) fn configure_policies(daemon: &Daemon, plugins: Value) {
    let mut control = daemon.connect();
    let settings = Value::Object(std::iter::once(("plugins".to_string(), plugins)).collect());
    pushed(&mut control, Vec::new(), &settings);
}

pub(super) fn pushed(
    control: &mut Control,
    plugins: Vec<PushedPlugin>,
    settings: &Value,
) -> proto::Plugins {
    let answer = push(control, plugins, settings);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    match answer.detail {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

fn listed(control: &mut Control) -> proto::Plugins {
    match expect(control, session(S::ListPlugins(ListPlugins {})), proto::Outcome::Done)
        .answer
        .detail
    {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

fn report<'a>(plugins: &'a proto::Plugins, name: &str) -> &'a proto::PluginReport {
    let found = plugins.plugins.iter().rev().find(|report| report.name == name);
    found.unwrap_or_else(|| panic!("no plugin {name} in {plugins:?}"))
}

fn loads(daemon: &Daemon, count: u64) {
    saved_when(daemon, "user", &format!("the user plugin to have loaded {count} times"), |state| {
        state["global"]["loads"] == count
    });
}

#[test]
fn a_pushed_init_lua_runs_after_the_built_in_plugins_and_is_listed_as_the_users() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![init_lua(COUNTING)], &Value::Null);
    let user = report(&plugins, "user");
    assert_eq!(user.source(), proto::PluginSourceKind::User);
    assert_eq!(user.health(), proto::PluginHealth::Running, "{plugins:?}");
    assert_eq!(report(&plugins, "compaction").health(), proto::PluginHealth::Running);
    assert_eq!(listed(&mut control).pushed_by, "a test", "the list says who sent what runs");
    loads(&daemon, 1);
}

#[test]
fn show_reads_the_loaded_plugin_and_its_sources_from_the_daemon() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let manifest = "name = 'scratch_cfg'\napi = '0.3'\nsummary = 'Inspect this plugin'\n";
    let init = "local setup = require('setup')\nsetup()\n";
    let setup = "return function() zeno.on('pane.facts', function() end) end\n";
    let plugin = PushedPlugin {
        name: "scratch_cfg".into(),
        source: proto::PluginSourceKind::Local.into(),
        files: vec![
            file("plugin.toml", manifest),
            file("init.lua", init),
            file("setup.lua", setup),
        ],
        ..PushedPlugin::default()
    };
    let plugins = pushed(&mut control, vec![plugin], &Value::Null);
    assert_eq!(report(&plugins, "scratch_cfg").summary, "Inspect this plugin");

    let show = |name: &str| {
        session(S::ShowPlugin(proto::session_request::ShowPlugin { name: name.into() }))
    };
    let answer = expect(&mut control, show("scratch_cfg"), proto::Outcome::Done).answer;
    let Some(proto::answer::Detail::PluginDescription(found)) = answer.detail else {
        panic!("expected a plugin description");
    };
    assert_eq!(found.manifest_toml.as_deref(), Some(manifest));
    assert_eq!(found.api, "0.3");
    assert!(found.registrations.iter().any(|entry| {
        entry.kind == "listener"
            && entry.name.contains("pane.facts")
            && entry.at.contains("setup.lua")
    }));
    let files: Vec<_> = found.files.iter().map(|file| (&*file.path, &*file.source)).collect();
    assert_eq!(files, [("init.lua", init), ("setup.lua", setup)]);
    expect(&mut control, show("missing"), proto::Outcome::NotThere);
}

#[test]
fn link_rules_come_from_the_workstation_push_and_report_rejected_edits() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let rule = "zeno.link_rule { id = 'issue', pattern = 'REF-[0-9]+', \
                url = 'https://docs.example/$0' }";
    let send = |control: &mut Control, generation: &str, init: &str| {
        expect(
            control,
            session(S::SetPlugins(SetPlugins {
                plugins: vec![init_lua(init)],
                link_rules_generation: generation.into(),
                ..SetPlugins::default()
            })),
            proto::Outcome::Done,
        );
    };
    let link_rules = |control: &mut Control| {
        snapshot(control).plugin_actions.and_then(|plugins| plugins.link_rules)
    };

    send(&mut control, "", rule);
    assert!(link_rules(&mut control).is_none());
    let plugins = listed(&mut control);
    assert!(report(&plugins, "user").problem.contains("workstation daemon"));

    send(&mut control, "first", rule);
    let published = link_rules(&mut control).unwrap();
    assert_eq!(published.generation, "first");
    assert_eq!(published.rules.len(), 1);
    assert_eq!(published.rules[0].id, "issue");

    expect(
        &mut control,
        session(S::SetPlugins(SetPlugins {
            plugins: vec![init_lua(&rule.replace("REF-", "BUG-"))],
            keep_link_rules_generation: true,
            ..SetPlugins::default()
        })),
        proto::Outcome::Done,
    );
    let published = link_rules(&mut control).unwrap();
    assert_eq!(published.generation, "first");
    assert_eq!(published.rules[0].pattern, "BUG-[0-9]+");

    crate::persistence::stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    listed(&mut control);
    assert_eq!(link_rules(&mut control).unwrap(), published);

    send(&mut control, "bad-edit", &rule.replace("docs.example", "$1"));
    let refused = link_rules(&mut control).unwrap();
    assert_eq!(refused.generation, "bad-edit");
    assert!(refused.rules.is_empty());
    assert_eq!(refused.failures[0].plugin, "user");
    assert!(refused.failures[0].detail.contains("link rule `issue`"));
    assert!(!refused.failures[0].detail.contains("https://$1"));

    send(&mut control, "removed", "-- empty plugin");
    let removed = link_rules(&mut control).unwrap();
    assert!(removed.rules.is_empty() && removed.failures.is_empty());
}

/// A plugin that fails a check is rejected alone: the rest of the push runs, the rejected one is
/// listed as failed with its problem, and a built-in plugin of its name runs in its place.
#[test]
fn one_bad_plugin_in_a_push_is_rejected_and_the_rest_runs() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut tampered = init_lua("-- replaced\n");
    tampered.files.push(file("lib/../escape.lua", "-- out of the plugin\n"));
    let mut broken = my_compaction();
    broken.files[0] =
        file("plugin.toml", "name = \"compaction\"\napi = \"0.3\"\nauthor = \"me\"\n");
    let good = PushedPlugin {
        source: proto::PluginSourceKind::Local.into(),
        name: "tidy".to_string(),
        files: vec![file("plugin.toml", "name = \"tidy\"\napi = \"0.3\"\n"), file("init.lua", "")],
        ..PushedPlugin::default()
    };
    // A key only the rejected one declares, which the built-in one would fail to load on.
    let settings = serde_json::json!({ "plugins": { "compaction": { "mine": 1 } } });
    let plugins = pushed(&mut control, vec![tampered, broken, good], &settings);

    assert_eq!(report(&plugins, "tidy").health(), proto::PluginHealth::Running, "{plugins:?}");
    let user = report(&plugins, "user");
    assert_eq!(user.health(), proto::PluginHealth::Failed, "{plugins:?}");
    assert!(user.problem.contains("`..`"), "{}", user.problem);
    let by_source = |source| {
        plugins
            .plugins
            .iter()
            .find(|report| report.name == "compaction" && report.source() == source)
            .unwrap_or_else(|| panic!("no {source:?} compaction in {plugins:?}"))
    };
    let rejected = by_source(proto::PluginSourceKind::Local);
    assert_eq!(rejected.health(), proto::PluginHealth::Failed);
    assert!(rejected.problem.contains("`author`"), "{}", rejected.problem);
    assert_eq!(by_source(proto::PluginSourceKind::Builtin).health(), proto::PluginHealth::Running);

    let forget = S::ForgetPlugin(proto::session_request::ForgetPlugin { name: "user".into() });
    let refused = expect(&mut control, session(forget), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("is installed"), "{}", refused.answer.reason);
}

/// A push that fails a check of the push as a whole is refused before anything is written, and
/// what ran goes on.
#[test]
fn a_push_refused_whole_changes_nothing() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua(COUNTING)], &Value::Null);
    loads(&daemon, 1);

    let set = SetPlugins {
        plugins: vec![init_lua("-- replaced\n")],
        settings_json: "{".to_string(),
        pushed_by: "a test".to_string(),
        ..SetPlugins::default()
    };
    let answer = control.ask(session(S::SetPlugins(set))).answer;
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    let generations: Vec<String> = std::fs::read_dir(code_directory(&daemon))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "current")
        .collect();
    assert_eq!(generations.len(), 1, "{generations:?}");
    assert_eq!(report(&listed(&mut control), "user").health(), proto::PluginHealth::Running);
}

/// The same push again, as an app attaching again sends it, leaves the plugins running.
#[test]
fn a_push_that_changes_no_plugin_reloads_none() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua(COUNTING)], &Value::Null);
    loads(&daemon, 1);
    pushed(&mut control, vec![init_lua(COUNTING)], &Value::Null);
    pushed(&mut control, vec![init_lua(&format!("{COUNTING}\n-- edited"))], &Value::Null);
    loads(&daemon, 2);
}

/// A daemon that starts with no app attached - after a reboot, or on an SSH machine - runs what
/// was last pushed to it.
#[test]
fn a_restarted_daemon_runs_the_last_push_with_no_app_attached() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua(COUNTING)], &Value::Null);
    loads(&daemon, 1);

    crate::persistence::stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    loads(&daemon, 2);
    assert_eq!(report(&listed(&mut control), "user").health(), proto::PluginHealth::Running);
}

/// `ZENO_NO_SCRIPTS=1` puts a broken `init.lua` out of the way and keeps the built-in plugins.
#[test]
fn with_no_scripts_a_broken_init_lua_stays_off_and_the_built_in_plugins_run() {
    let broken = init_lua("this is not Lua (");
    let daemon = Daemon::start_with(env!("CARGO_BIN_EXE_zeno-daemon"), &[]);
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![broken.clone()], &Value::Null);
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Failed, "{plugins:?}");

    let daemon = daemon_with(&[("ZENO_NO_SCRIPTS", "1")]);
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![broken], &Value::Null);
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Disabled, "{plugins:?}");
    assert_eq!(report(&plugins, "compaction").health(), proto::PluginHealth::Running);
    assert!(plugins.user_disabled);
}

fn code_directory(daemon: &Daemon) -> std::path::PathBuf {
    daemon.socket_path().with_extension("plugins").join("code")
}

/// What the pushed rule writes down: the setting it read for each pane, at load and on each
/// change.
const SETTING_READER: &str = r#"
local function read()
  for _, pane in ipairs(zeno.panes{ owned = true }) do
    zeno.store:set(pane.pane, pane:config().greeting or "none")
  end
end
zeno.on("config.changed", read)
read()
"#;

/// Each key resolves for a pane on its own: the longest `[[directory]]` holding its directory,
/// then its harness, then `[plugins.<name>]`.
#[test]
fn pushed_settings_resolve_for_each_pane_by_its_directory() {
    let daemon = daemon();
    let mut control = daemon.connect();
    std::fs::create_dir_all(daemon.root().join("work/deep")).unwrap();
    let work = canonical(&daemon.root().join("work"));
    let deep = work.join("deep");
    let mut p1 = create("p1", in_new_tab("t1"));
    p1.directory = Some(deep.display().to_string());
    make(&mut control, p1);
    make(&mut control, create("p2", in_new_tab("t2")));

    let settings = serde_json::json!({
        "plugins": { "user": { "greeting": "hello" } },
        "directory": [
            { "path": work.display().to_string(), "plugins": { "user": { "greeting": "work" } } },
            { "path": deep.display().to_string(), "plugins": { "user": { "greeting": "deep" } } },
        ],
    });
    pushed(&mut control, vec![init_lua(SETTING_READER)], &settings);
    saved_when(&daemon, "user", "each pane to read its greeting", |state| {
        state["global"]["p1"] == "deep" && state["global"]["p2"] == "hello"
    });
}

/// What the pushed rule writes down for each pane it hears open: the setting it read then.
const OPENED_READER: &str = r#"
zeno.on("pane.opened", function(ev)
  local pane = zeno.pane(ev.pane)
  if pane then zeno.store:set(ev.pane, pane:config().greeting or "none") end
end)
"#;

/// A pane that opens in a directory with settings of its own is heard of with them already
/// resolved, not with the root's.
#[test]
fn a_pane_opened_in_a_directory_is_heard_of_with_its_settings() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let work = canonical(&{
        let work = daemon.root().join("work");
        std::fs::create_dir_all(&work).unwrap();
        work
    });
    let settings = serde_json::json!({
        "plugins": { "user": { "greeting": "hello" } },
        "directory": [
            { "path": work.display().to_string(), "plugins": { "user": { "greeting": "work" } } },
        ],
    });
    pushed(&mut control, vec![init_lua(OPENED_READER)], &settings);
    let mut p1 = create("p1", in_new_tab("t1"));
    p1.directory = Some(work.display().to_string());
    make(&mut control, p1);
    saved_when(&daemon, "user", "p1 to be heard of with the directory's greeting", |state| {
        state["global"]["p1"] == "work"
    });
}

const MY_COMPACTION: &str = "name = \"compaction\"\nversion = \"9.0.0\"\napi = \"0.3\"\n\n\
    [settings]\nmode = { type = \"string\", optional = true }\n";

/// A local plugin of the built-in one's name: `compaction` from the `plugins/` beside a config.
fn my_compaction() -> PushedPlugin {
    PushedPlugin {
        source: proto::PluginSourceKind::Local.into(),
        name: "compaction".to_string(),
        files: vec![file("plugin.toml", MY_COMPACTION), file("init.lua", COUNTING)],
        ..PushedPlugin::default()
    }
}

/// A plugin of the built-in one's name replaces it, and loads with its own settings and no
/// others: the daemon adds no threshold of the built-in one's to what was pushed for it.
#[test]
fn a_local_plugin_named_compaction_replaces_the_built_in_one() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![my_compaction()], &my_setting());
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Local, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// A setting only the local `compaction` declares, which the built-in one would refuse.
fn my_setting() -> Value {
    serde_json::json!({ "plugins": { "compaction": { "mode": "eager" } } })
}

/// With every plugin but the built-in ones off, the built-in `compaction` runs rather than the
/// one replacing it, and the settings only the replacement declares are not put to it.
#[test]
fn with_no_scripts_the_built_in_compaction_runs_in_place_of_a_local_one() {
    let daemon = daemon_with(&[("ZENO_NO_SCRIPTS", "1")]);
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![my_compaction()], &my_setting());
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Builtin, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// `zeno plugin disable --all-user` on a running daemon does the same.
#[test]
fn disabling_every_user_plugin_brings_back_the_built_in_compaction() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, vec![my_compaction()], &my_setting());
    assert_eq!(report(&plugins, "compaction").source(), proto::PluginSourceKind::Local);
    let disable = proto::session_request::DisablePlugin { name: String::new(), all_user: true };
    let answer = expect(&mut control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    let Some(proto::answer::Detail::Plugins(plugins)) = answer.answer.detail else {
        panic!("answered with no plugins");
    };
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Builtin, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");

    let enable = proto::session_request::EnablePlugin { name: "compaction".into() };
    let answer = expect(&mut control, session(S::EnablePlugin(enable)), proto::Outcome::Done);
    let Some(proto::answer::Detail::Plugins(plugins)) = answer.answer.detail else {
        panic!("answered with no plugins");
    };
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Local, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// Bringing one plugin back leaves the others running: a timer one of them set still fires.
#[test]
fn enabling_a_replaced_built_in_plugin_keeps_another_plugins_timer() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let waits = r#"zeno.on("pane.opened", function()
      zeno.store:set("waiting", true)
      zeno.after("3s", function() zeno.store:set("fired", true) end)
    end)"#;
    pushed(&mut control, vec![init_lua(waits), my_compaction()], &my_setting());
    let disable = proto::session_request::DisablePlugin { name: String::new(), all_user: true };
    expect(&mut control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    let enable = |name: &str| {
        session(S::EnablePlugin(proto::session_request::EnablePlugin { name: name.into() }))
    };
    expect(&mut control, enable("user"), proto::Outcome::Done);
    make(&mut control, create("p1", in_new_tab("t1")));
    saved_when(&daemon, "user", "the timer to be set", |state| state["global"]["waiting"] == true);

    expect(&mut control, enable("compaction"), proto::Outcome::Done);
    saved_when(&daemon, "user", "the timer to fire", |state| state["global"]["fired"] == true);
}

/// How many timers [`BUSY`] sets: near the most a plugin may have, 1024. Running them all takes
/// far longer than the test that sets them needs before it stops their plugin.
const BURNS: usize = 1_000;

/// Sets timers that come due together and keep the plugins' thread busy until their plugin is
/// stopped, since it looks at no request until each has run. Each uses a tenth or so of what one
/// handler may, and says when it is done.
const BUSY: &str = r#"
for _ = 1, 1000 do
  zeno.after("1ms", function()
    for _ = 1, 2000000 do end
    print("burned")
  end)
end
"#;

/// How many times plugins have printed `text`.
fn printed(daemon: &Daemon, text: &str) -> usize {
    let said = |record: &Value| record["event"] == "plugin.print" && record["text"] == text;
    logged_by(daemon, None).into_iter().filter(said).count()
}

fn until_at_work(daemon: &Daemon) {
    until_some("the plugin to be at work", || (printed(daemon, "burned") > 0).then_some(()));
}

#[track_caller]
fn assert_still_at_work(daemon: &Daemon, since: &str) {
    assert!(printed(daemon, "burned") < BURNS, "{since}");
}

fn disabled(control: &mut Control, name: &str) -> proto::Plugins {
    let disable = proto::session_request::DisablePlugin { name: name.to_string(), all_user: false };
    let answer = expect(control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    match answer.answer.detail {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

/// Runs `stop` while a plugin that is not built in has [`BURNS`] timers to run, and checks that
/// what it had begun or not begun was stopped.
fn stops_a_busy_plugin(stop: impl FnOnce(&mut Control) -> proto::Plugins) -> proto::Plugins {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua(BUSY)], &Value::Null);
    until_at_work(&daemon);
    let plugins = stop(&mut control);
    let ran = printed(&daemon, "burned");
    assert!(ran < BURNS, "every timer ran before the plugin was stopped");
    listed(&mut control);
    assert_eq!(printed(&daemon, "burned"), ran, "a timer ran after the plugin was stopped");
    plugins
}

/// A daemon with a built-in plugin, which no push stops, that keeps the plugins' thread busy once
/// a pane is opened and until it is [`disabled`].
fn busy_with_a_built_in_plugin() -> Daemon {
    let init = format!("zeno.on('pane.opened', function()\n{BUSY}\nend)");
    let files: &[(&str, &str)] =
        &[("plugin.toml", "name = \"busy\"\napi = \"0.3\"\n"), ("init.lua", &init)];
    let daemon = Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("busy", files)]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    until_at_work(&daemon);
    daemon
}

pub(super) fn answer_to(control: &mut Control, id: u64) -> proto::Answer {
    loop {
        match control.next_message(zeno_harness::PATIENCE).expect("the push is answered") {
            proto::control_message::Message::Answer(answer) if answer.id == id => return answer,
            _ => {}
        }
    }
}

/// Starts `daemon` again with its plugins' thread held before it reads the code last pushed. The
/// thread goes on once the file answered with is removed.
fn restart_before_it_reads_the_code(daemon: &mut Daemon) -> std::path::PathBuf {
    before_it_reads_the_code(daemon, Daemon::restart)
}

/// Has `start` run the next daemon, with its plugins' thread held as
/// [`restart_before_it_reads_the_code`] says.
pub(super) fn before_it_reads_the_code(
    daemon: &mut Daemon,
    start: impl FnOnce(&mut Daemon),
) -> std::path::PathBuf {
    let hold = daemon.socket_path().with_extension("plugins").join("reading-code.hold");
    std::fs::create_dir_all(hold.parent().unwrap()).unwrap();
    std::fs::write(&hold, "").unwrap();
    start(daemon);
    until_some("the plugins' thread to be held", || {
        (std::fs::read_to_string(&hold).ok()? == "held").then_some(())
    });
    hold
}

/// A push that arrives while the daemon starts is on the disk before the plugins' thread reads
/// what was last pushed, so the thread loads it from there. The push itself still comes before the
/// timers that load left due.
#[test]
fn a_push_to_a_daemon_that_is_starting_is_answered_before_its_timers_run() {
    let mut daemon = daemon();
    daemon.kill();
    let hold = restart_before_it_reads_the_code(&mut daemon);
    let mut control = daemon.connect();
    let asked = control.send(set_plugins(vec![init_lua(BUSY)], &Value::Null));
    let current = code_directory(&daemon).join("current");
    until_some("the push to be written", || std::fs::read_to_string(&current).ok());
    std::fs::remove_file(&hold).unwrap();

    let answer = answer_to(&mut control, asked);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_still_at_work(&daemon, "the push waited for every timer");
    disabled(&mut control, "user");
}

/// An app attaching to a daemon that crashed sends what the daemon has on its disk already.
#[test]
fn a_push_that_a_crashed_daemon_starts_to_find_loads_its_plugin_once_and_keeps_its_timers() {
    const TIMED: &str = r#"
zeno.store:set("loads", (zeno.store:get("loads") or 0) + 1)
if zeno.store:get("loads") == 1 then zeno.schedule{ key = "kept", after = "1h" } end
zeno.on("timer", function(ev)
  zeno.store:set("fired", (zeno.store:get("fired") or 0) + 1)
  print("fired " .. ev.key)
end)
"#;
    let mut daemon = Daemon::start_held();
    let push_it = || set_plugins(vec![init_lua(TIMED)], &Value::Null);
    expect(&mut daemon.connect(), push_it(), proto::Outcome::Done);
    daemon.advance(Duration::from_secs(5));
    loads(&daemon, 1);
    daemon.kill();

    let hold = restart_before_it_reads_the_code(&mut daemon);
    let mut control = daemon.connect();
    let current = code_directory(&daemon).join("current");
    let inode = || std::fs::metadata(&current).unwrap().ino();
    let before = inode();
    let asked = control.send(push_it());
    until_some("the push to be written again", || (inode() != before).then_some(()));
    std::fs::remove_file(&hold).unwrap();
    let answer = answer_to(&mut control, asked);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    daemon.advance(Duration::from_hours(1));
    assert_eq!(printed(&daemon, "fired kept"), 1);
    loads(&daemon, 2);
}

/// Pushes are written as they arrive, whatever the plugins' thread is doing, and it loads them in
/// that order.
#[test]
fn a_push_is_written_while_the_plugins_thread_is_busy() {
    let daemon = busy_with_a_built_in_plugin();
    let current = code_directory(&daemon).join("current");
    let (mut first, mut second) = (daemon.connect(), daemon.connect());
    first.send(set_plugins(vec![init_lua("print('first')")], &Value::Null));
    let first_name =
        until_some("the first push to be written", || std::fs::read_to_string(&current).ok());
    let pushed_second = second.send(set_plugins(vec![init_lua("print('second')")], &Value::Null));
    let second_name = until_some("the second push to be written", || {
        std::fs::read_to_string(&current).ok().filter(|name| *name != first_name)
    });
    assert_still_at_work(&daemon, "the pushes waited for the plugins' thread");

    disabled(&mut daemon.connect(), "busy");
    let answer = answer_to(&mut second, pushed_second);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let loaded: Vec<Value> = logged_by(&daemon, None)
        .into_iter()
        .filter(|record| record["event"] == "plugin.print" && record["plugin"] == "user")
        .map(|record| record["text"].clone())
        .collect();
    assert_eq!(loaded, ["first", "second"]);
    assert_eq!(std::fs::read_to_string(&current).unwrap(), second_name);
}

/// A push leaves alone a plugin it holds the same code for: it loses no timer it had to run.
#[test]
fn a_push_does_not_stop_a_plugin_it_leaves_the_same() {
    /// Its timers come due while it reads, and wait for it.
    const WAITING: &str = r#"
zeno.on("pane.opened", function()
  for _ = 1, 10 do zeno.after("2ms", function() print("ran") end) end
  zeno.fs.read("~/disk")
end)
"#;
    let daemon = daemon();
    let disk = HeldFile::new(&daemon, "disk");
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua(WAITING)], &Value::Null);
    let current = code_directory(&daemon).join("current");
    let first_name = std::fs::read_to_string(&current).unwrap();
    make(&mut control, create("p1", in_new_tab("t1")));
    disk.until_read();

    let again = control.send(set_plugins(vec![init_lua(WAITING), my_compaction()], &my_setting()));
    until_some("the push to be written", || {
        std::fs::read_to_string(&current).ok().filter(|name| *name != first_name)
    });
    // A push stops plugins once it is written, and before another can be. So once the next one is
    // written, this one has stopped whatever it stops.
    let mut other = daemon.connect();
    other.send(set_plugins(vec![init_lua(WAITING)], &Value::Null));
    until_some("the next push to be written", || {
        std::fs::read_to_string(&current).ok().filter(|name| *name == first_name)
    });
    assert_eq!(printed(&daemon, "ran"), 0, "a timer ran before the push");
    disk.release();
    let answer = answer_to(&mut control, again);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    until_some("every timer to run", || (printed(&daemon, "ran") == 10).then_some(()));
}

/// A daemon taking over reads the pushed plugins, so a handoff does not go ahead while a push is
/// being written.
#[test]
fn a_handoff_is_refused_while_a_push_is_being_written() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let first = || vec![init_lua("print('first')")];
    pushed(&mut control, first(), &Value::Null);
    let current = code_directory(&daemon).join("current");
    let first_name = std::fs::read_to_string(&current).unwrap();
    pushed(&mut control, vec![init_lua("print('second')")], &Value::Null);
    // Pushed again, the first is read back from the disk, and waits on this until it is written.
    let stalls = code_directory(&daemon).join(&first_name).join("manifest.json");
    std::fs::remove_file(&stalls).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&stalls).status().unwrap().success());
    control.send(set_plugins(first(), &Value::Null));
    // Opened without waiting, it cannot be until the daemon is reading it.
    let stalled = until_some("the daemon to read the first push back", || {
        std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&stalls).ok()
    });

    let refused = daemon.replace(None);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{refused:?}");
    assert!(refused.reason.contains("pushed plugins"), "{}", refused.reason);
    let check = super::handoff::checked_after_failure(&daemon);
    assert!(check.starts_with("this daemon"), "{check}");

    drop(stalled);
    until_some("the push to be written", || {
        std::fs::read_to_string(&current).ok().filter(|name| *name == first_name)
    });
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let plugins = listed(&mut daemon.connect());
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Running, "{plugins:?}");
}

#[test]
fn a_push_is_refused_while_the_plugins_thread_is_busy() {
    let daemon = busy_with_a_built_in_plugin();
    let mut control = daemon.connect();
    let answer = push(&mut control, Vec::new(), &Value::String("no table".into()));
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{answer:?}");
    assert_still_at_work(&daemon, "the push waited for the plugins' thread");
    disabled(&mut control, "busy");
}

#[test]
fn a_disable_stops_a_plugin_at_work() {
    let plugins = stops_a_busy_plugin(|control| disabled(control, "user"));
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Disabled);
}

#[test]
fn a_push_stops_the_plugin_at_work_that_it_replaces() {
    let plugins = stops_a_busy_plugin(|control| {
        pushed(control, vec![init_lua("print('its replacement')")], &Value::Null)
    });
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Running);
}

/// A push stops the plugins it replaces, and not the ones it brings: this one runs long enough
/// to reach the check that stops a plugin.
#[test]
fn a_push_does_not_stop_the_plugin_it_brings() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let long = "for _ = 1, 50000 do end\n";
    let plugins = pushed(&mut control, vec![init_lua(long)], &Value::Null);
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// Holds about 3 MiB for as long as it runs.
const THREE_MIB: &str = r#"held = string.rep("x", 3 * 1024 * 1024)"#;

/// `[lua]`'s memory budget stops a plugin that holds more, and the same code loads again once the
/// budget is raised, without a change to its files.
#[test]
fn the_pushed_memory_budget_stops_a_plugin_past_it_and_a_raised_one_lets_it_run() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let tight = serde_json::json!({ "lua": { "memory_mib": 2 } });
    let plugins = pushed(&mut control, vec![init_lua(THREE_MIB)], &tight);
    let user = report(&plugins, "user");
    assert_eq!(user.health(), proto::PluginHealth::Failed, "{plugins:?}");
    assert!(user.problem.contains("memory"), "{}", user.problem);
    assert_eq!(report(&plugins, "compaction").health(), proto::PluginHealth::Running);

    let roomy = serde_json::json!({ "lua": { "memory_mib": 8 } });
    let plugins = pushed(&mut control, vec![init_lua(THREE_MIB)], &roomy);
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// A file pushed beside `init.lua` is the user plugin's too, so `init.lua` can `require` it.
#[test]
fn an_init_lua_requires_a_file_pushed_beside_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut user = init_lua(r#"require("counting").count()"#);
    let counting = format!("return {{ count = function() {COUNTING} end }}");
    user.files.push(file("counting.lua", &counting));
    let plugins = pushed(&mut control, vec![user], &Value::Null);
    assert_eq!(report(&plugins, "user").health(), proto::PluginHealth::Running, "{plugins:?}");
    loads(&daemon, 1);
}

/// A pane's own setting kept for the built-in `compaction`, which a local `compaction` that
/// replaces it does not declare, is left out for that plugin rather than failing it for every
/// pane; the record keeps it.
#[test]
fn a_panes_own_setting_the_replacing_plugin_does_not_declare_leaves_it_running() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let set =
        crate::plugins::set_for_pane(&mut control, "p1", "compaction", &[("nudge_at", "60")], &[]);
    assert_eq!(set.outcome(), proto::Outcome::Done, "{}", set.answer.reason);

    let plugins = pushed(&mut control, vec![my_compaction()], &my_setting());
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Local, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");
    let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1").unwrap();
    assert_eq!(p1.plugin_settings["compaction"], r#"{"nudge_at":60}"#, "the record keeps it");
}

/// A package's `compaction`, which the built-in one's settings would not fit either.
fn packaged_compaction(replaces: &[&str]) -> PushedPlugin {
    PushedPlugin {
        source: proto::PluginSourceKind::Package.into(),
        name: "compaction".to_string(),
        package: "widgets@0123456789ab".to_string(),
        repository: "https://example.com/widgets".to_string(),
        replaces: replaces.iter().map(ToString::to_string).collect(),
        files: vec![file("plugin.toml", MY_COMPACTION), file("init.lua", COUNTING)],
        directory: String::new(),
    }
}

/// A package's plugin of a built-in plugin's name is not loaded unless the package's
/// `replaces` lists it: the built-in one keeps running, and the package's says what to add.
#[test]
fn a_package_plugin_replaces_a_built_in_one_only_when_its_package_lists_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let of = |plugins: &proto::Plugins, source: proto::PluginSourceKind| {
        plugins
            .plugins
            .iter()
            .find(|report| report.name == "compaction" && report.source() == source)
            .cloned()
            .unwrap_or_else(|| panic!("no {source:?} compaction in {plugins:?}"))
    };
    let plugins = pushed(&mut control, vec![packaged_compaction(&[])], &Value::Null);
    let packaged = of(&plugins, proto::PluginSourceKind::Package);
    assert_eq!(packaged.health(), proto::PluginHealth::Shadowed, "{plugins:?}");
    assert!(packaged.problem.contains("replaces = [\"compaction\"]"), "{}", packaged.problem);
    let builtin = of(&plugins, proto::PluginSourceKind::Builtin);
    assert_eq!(builtin.health(), proto::PluginHealth::Running, "{plugins:?}");

    let plugins = pushed(&mut control, vec![packaged_compaction(&["compaction"])], &Value::Null);
    let running = report(&plugins, "compaction");
    assert_eq!(running.source(), proto::PluginSourceKind::Package, "{plugins:?}");
    assert_eq!(running.health(), proto::PluginHealth::Running, "{plugins:?}");
}

/// A plugin the last daemon was still loading when it stopped may be what stopped it: the next
/// daemon starts it turned off and says why, and `zeno plugin enable` loads it again.
#[test]
fn a_plugin_the_last_daemon_was_loading_when_it_stopped_starts_turned_off() {
    let mut daemon = daemon();
    // Killed once its plugins have loaded, so no load of the first start is left unfinished.
    pushed(&mut daemon.connect(), Vec::new(), &Value::Null);
    daemon.kill();
    let mark = daemon.socket_path().with_extension("plugins").join("loading");
    std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
    std::fs::write(&mark, "compaction").unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, Vec::new(), &Value::Null);
    let compaction = report(&plugins, "compaction");
    assert_eq!(compaction.health(), proto::PluginHealth::Disabled, "{plugins:?}");
    assert!(compaction.problem.contains("had not finished"), "{}", compaction.problem);
    assert!(!mark.exists(), "the mark is cleared once the loads are over");

    let enable = proto::session_request::EnablePlugin { name: "compaction".to_string() };
    let answer = expect(&mut control, session(S::EnablePlugin(enable)), proto::Outcome::Done);
    let Some(proto::answer::Detail::Plugins(plugins)) = answer.answer.detail else {
        panic!("answered with no plugins");
    };
    assert_eq!(report(&plugins, "compaction").health(), proto::PluginHealth::Running);
}

/// A disable the plugins' worker did not answer is kept on disk: the next daemon starts that
/// plugin turned off, once, and `zeno plugin enable` loads it again.
#[test]
fn a_disable_the_worker_did_not_answer_holds_at_the_next_start() {
    let mut daemon = daemon();
    // Killed once its plugins have loaded, so no load of the first start is left unfinished.
    pushed(&mut daemon.connect(), Vec::new(), &Value::Null);
    daemon.kill();
    let recorded = daemon.socket_path().with_extension("plugins").join("turned-off");
    std::fs::create_dir_all(recorded.parent().unwrap()).unwrap();
    std::fs::write(&recorded, "compaction\n").unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    let plugins = pushed(&mut control, Vec::new(), &Value::Null);
    let compaction = report(&plugins, "compaction");
    assert_eq!(compaction.health(), proto::PluginHealth::Disabled, "{plugins:?}");
    assert!(!recorded.exists(), "the record is read once");
    assert_eq!(report(&plugins, "stalls").health(), proto::PluginHealth::Running);
}

/// A plugin that stops tells the person, in Zeno's own words, what stopped and what to run
/// (`docs/lua-plugins.md`, section 7.3).
#[test]
fn a_plugin_that_fails_to_load_tells_the_person() {
    let daemon = daemon();
    let mut window = daemon.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    let mut control = daemon.connect();
    pushed(&mut control, vec![init_lua("error('broken on purpose')")], &Value::Null);
    let said = loop {
        if let Some(proto::event::Event::HumanNotice(notice)) = window.next_event().event
            && notice.said.contains("Plugin `user`")
        {
            break notice.said;
        }
    };
    assert!(said.contains("it did not load") && said.contains("broken on purpose"), "{said}");
    assert!(said.contains("zeno plugin enable user"), "{said}");
}

/// A plugin the daemon turns away at the push never reaches the runtime, and the person is told
/// of it all the same.
#[test]
fn a_plugin_rejected_at_the_push_tells_the_person() {
    let daemon = daemon();
    let mut window = daemon.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    let mut control = daemon.connect();
    let mut tampered = init_lua("-- replaced\n");
    tampered.files.push(file("lib/../escape.lua", "-- out of the plugin\n"));
    pushed(&mut control, vec![tampered], &Value::Null);
    let said = loop {
        if let Some(proto::event::Event::HumanNotice(notice)) = window.next_event().event
            && notice.said.contains("Plugin `user`")
        {
            break notice.said;
        }
    };
    assert!(said.contains("it was not taken") && said.contains("`..`"), "{said}");
}

/// A plugin written for a newer Lua API than this daemon serves is not loaded, and the person is
/// told why rather than finding it missing.
#[test]
fn a_plugin_written_for_a_newer_lua_api_tells_the_person() {
    let daemon = daemon();
    let mut window = daemon.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    let mut control = daemon.connect();
    let newer = PushedPlugin {
        source: proto::PluginSourceKind::Local.into(),
        name: "later".to_string(),
        files: vec![
            file("plugin.toml", "name = \"later\"\nversion = \"1.0.0\"\napi = \"9.0\"\n"),
            file("init.lua", ""),
        ],
        ..PushedPlugin::default()
    };
    pushed(&mut control, vec![newer], &Value::Null);
    let said = loop {
        if let Some(proto::event::Event::HumanNotice(notice)) = window.next_event().event
            && notice.said.contains("Plugin `later`")
        {
            break notice.said;
        }
    };
    assert!(said.contains("it was not loaded") && said.contains("API 9.0"), "{said}");
    assert!(said.contains("needs a newer Zeno"), "{said}");
}

/// An upgrade replaces the install, built-in plugins and all, under a daemon still running. The
/// daemon goes on running the built-in plugins it started with, even when a push has it load
/// again, rather than ones written for the newer daemon.
#[test]
fn a_built_in_plugin_replaced_under_a_running_daemon_stays_as_it_started() {
    let daemon = with_a_built_in_fixture();
    let mut control = daemon.connect();
    fixture_loaded(&daemon, "builtin", 1);
    let installed = daemon.data().join("plugins").join("fixture");
    std::fs::write(
        installed.join("plugin.toml"),
        "name = \"fixture\"\nversion = \"2.0.0\"\napi = \"9.0\"\n",
    )
    .unwrap();

    pushed(&mut control, vec![init_lua("")], &Value::Null);
    let plugins = listed(&mut control);
    let fixture = report(&plugins, "fixture");
    assert_eq!(fixture.health(), proto::PluginHealth::Running, "{fixture:?}");
    assert_eq!(fixture.version, "1.0.0");
}

/// A plugin with a burst of timers due keeps the plugins' thread busy for many seconds. A handoff
/// asked meanwhile is answered between one timer and the next, rather than after them all.
#[test]
fn a_handoff_is_not_held_up_by_a_plugin_with_many_timers_due() {
    let mut daemon = busy_with_a_built_in_plugin();
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
}

const FIXTURE: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
const COUNTING_AND_TIMED: &str = r#"
zeno.store:set("loads", (zeno.store:get("loads") or 0) + 1)
zeno.on("timer", function(ev) zeno.store:set("fired", ev.key) end)
"#;

fn with_a_built_in_fixture() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", FIXTURE), ("init.lua", COUNTING_AND_TIMED)];
    Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("fixture", files)])
}

fn fixture_from(source: proto::PluginSourceKind, repository: &str) -> PushedPlugin {
    PushedPlugin {
        source: source.into(),
        name: "fixture".to_string(),
        repository: repository.to_string(),
        replaces: vec!["fixture".to_string()],
        files: vec![file("plugin.toml", FIXTURE), file("init.lua", COUNTING_AND_TIMED)],
        ..PushedPlugin::default()
    }
}

/// Waits for the fixture's copy from `source` to have saved that it loaded `loads` times.
fn fixture_loaded(daemon: &Daemon, source: &str, loads: u64) -> Value {
    saved_when(daemon, "fixture", &format!("the {source:?} fixture's load {loads}"), |state| {
        state.get("source").and_then(Value::as_str).unwrap_or_default() == source
            && state["global"]["loads"] == loads
    })
}

#[test]
fn a_package_that_replaces_a_built_in_plugin_leaves_its_state_as_it_was() {
    use proto::PluginSourceKind::Package;
    let daemon = with_a_built_in_fixture();
    let mut control = daemon.connect();
    fixture_loaded(&daemon, "builtin", 1);
    let built_in = state_directory(&daemon).join("fixture.builtin.json");
    let before = std::fs::read(&built_in).unwrap();

    for (repository, loads) in [("a", 1), ("b", 1), ("a", 2)] {
        pushed(&mut control, vec![fixture_from(Package, repository)], &Value::Null);
        fixture_loaded(&daemon, &format!("package:{repository}"), loads);
    }
    assert_eq!(std::fs::read(&built_in).unwrap(), before);

    pushed(&mut control, Vec::new(), &Value::Null);
    fixture_loaded(&daemon, "builtin", 2);
}

/// An app from before the repository was pushed names none.
#[test]
fn a_package_plugin_keeps_its_state_when_its_repository_becomes_known() {
    use proto::PluginSourceKind::Package;
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(&mut control, vec![fixture_from(Package, "")], &Value::Null);
    fixture_loaded(&daemon, "", 1);
    pushed(&mut control, vec![fixture_from(Package, "a")], &Value::Null);
    fixture_loaded(&daemon, "package:a", 2);
    assert_eq!(state_files(&daemon, "fixture").len(), 1);
}

/// A daemon with a built-in fixture and a local one that replaces it, started on the state a
/// Zeno from before 1.21 left them.
fn upgraded(scripts: bool) -> Daemon {
    let mut daemon = with_a_built_in_fixture();
    let mut control = daemon.connect();
    pushed(&mut control, vec![fixture_from(proto::PluginSourceKind::Local, "")], &Value::Null);
    fixture_loaded(&daemon, "local", 1);
    crate::persistence::stop(&mut daemon, &mut control);
    for file in state_files(&daemon, "fixture") {
        std::fs::remove_file(file).unwrap();
    }
    let left = r#"{"version": 1, "plugin": "fixture", "global": {"loads": 41},
        "timers": [{"key": "due", "at_ms": 1}]}"#;
    std::fs::write(state_directory(&daemon).join("fixture.json"), left).unwrap();
    if !scripts {
        let turned_off = daemon.socket_path().with_extension("plugins").join("turned-off");
        std::fs::write(turned_off, "*\n").unwrap();
    }
    daemon.restart();
    daemon
}

#[test]
fn state_an_older_daemon_kept_by_name_goes_to_the_plugin_that_replaced_the_others() {
    let daemon = upgraded(true);
    fixture_loaded(&daemon, "local", 42);
    saved_when(&daemon, "fixture", "its timer to fire", |state| state["global"]["fired"] == "due");
    assert_eq!(state_files(&daemon, "fixture").len(), 1);
}

#[test]
fn a_built_in_plugin_that_runs_while_scripts_are_off_does_not_take_a_local_ones_state() {
    let daemon = upgraded(false);
    let built_in = fixture_loaded(&daemon, "builtin", 1);
    assert_eq!(built_in["timers"], serde_json::json!([]));
    let local = std::fs::read(state_directory(&daemon).join("fixture.local.json")).unwrap();
    let local: Value = serde_json::from_slice(&local).unwrap();
    assert_eq!(local["global"]["loads"], 41);
}

fn forget(control: &mut Control, outcome: proto::Outcome) -> String {
    let forget = proto::session_request::ForgetPlugin { name: "fixture".to_string() };
    expect(control, session(S::ForgetPlugin(forget)), outcome).answer.reason
}

/// What a package's copy stored outlives the package, and forgetting it leaves the built-in one's.
#[test]
fn forgetting_a_plugin_deletes_the_state_of_the_copies_the_daemon_no_longer_has() {
    use proto::PluginSourceKind::Package;
    let daemon = with_a_built_in_fixture();
    let mut control = daemon.connect();
    fixture_loaded(&daemon, "builtin", 1);
    pushed(&mut control, vec![fixture_from(Package, "a")], &Value::Null);
    fixture_loaded(&daemon, "package:a", 1);
    pushed(&mut control, Vec::new(), &Value::Null);
    fixture_loaded(&daemon, "builtin", 2);

    forget(&mut control, proto::Outcome::Done);
    let left = state_files(&daemon, "fixture");
    assert_eq!(left, [state_directory(&daemon).join("fixture.builtin.json")]);
    let refused = forget(&mut control, proto::Outcome::Refused);
    assert!(refused.contains("is installed"), "{refused}");
}

/// A copy that is turned off is still installed, and its state is what it runs on once it is on.
#[test]
fn forgetting_a_plugin_keeps_the_state_of_a_copy_that_is_turned_off() {
    let daemon = with_a_built_in_fixture();
    let mut control = daemon.connect();
    pushed(&mut control, vec![fixture_from(proto::PluginSourceKind::Local, "")], &Value::Null);
    fixture_loaded(&daemon, "local", 1);
    let disable = proto::session_request::DisablePlugin { name: String::new(), all_user: true };
    expect(&mut control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    fixture_loaded(&daemon, "builtin", 1);

    forget(&mut control, proto::Outcome::Refused);
    assert_eq!(state_files(&daemon, "fixture").len(), 2);
}

#[test]
fn a_link_preview_loads_through_exec_and_is_ended_at_its_limit() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let init = r#"
      zeno.link_rule { id = "issue", pattern = "REF-([0-9]+)", url = "https://docs.example/$1",
        preview = function(ctx)
          local id = ctx.args.captures[1]
          if id == "0" then return nil end
          if id == "1" then error("no such issue") end
          if id == "2" then return { status = "no title or body" } end
          if id == "3" then zeno.exec({ "/bin/sleep", "60" }) end
          return { title = zeno.exec({ "/bin/echo", "Issue", id }).stdout:gsub("%s+$", ""),
                   tone = "success" }
        end }
    "#;
    expect(
        &mut control,
        session(S::SetPlugins(SetPlugins {
            plugins: vec![init_lua(init)],
            link_rules_generation: "one".into(),
            ..SetPlugins::default()
        })),
        proto::Outcome::Done,
    );
    let load_from = |generation: &str, rule: &str, id: &str| {
        use proto::plugin_link_click::{Match, r#match::Capture};
        session(S::LoadLinkPreview(proto::LoadLinkPreview {
            plugin: "user".into(),
            rule: rule.into(),
            link: Some(proto::PluginLinkClick {
                pane: "p1".into(),
                daemon: "local".into(),
                matched: Some(Match {
                    text: format!("REF-{id}").into_bytes(),
                    captures: vec![Capture { value: Some(id.into()) }],
                }),
            }),
            generation: generation.into(),
        }))
    };
    let load = |rule: &str, id: &str| load_from("one", rule, id);
    let loaded = |answer: proto::Answer| match answer.detail {
        Some(proto::answer::Detail::LinkPreviewLoaded(loaded)) => loaded.card,
        other => panic!("{other:?}: {}", answer.reason),
    };
    let slow = control.send(load("issue", "3"));
    let started = std::time::Instant::now();
    let mut other = daemon.connect();
    let card = loaded(other.ask(load("issue", "7")).answer).unwrap();
    assert_eq!(card.title.as_deref(), Some("Issue 7"));
    assert_eq!(card.tone(), proto::OverlayTone::Success);
    assert_eq!(loaded(other.ask(load("issue", "0")).answer), None);
    for (rule, id, why) in [
        ("issue", "1", "The link preview failed."),
        ("issue", "2", "a title or a body"),
        ("missing", "1", "no link rule `missing` that loads"),
    ] {
        let refused = other.ask(load(rule, id)).answer;
        assert_eq!(refused.outcome(), proto::Outcome::Refused);
        assert!(refused.reason.contains(why), "{}", refused.reason);
    }
    let stale = other.ask(load_from("zero", "issue", "7")).answer;
    assert_eq!(stale.outcome(), proto::Outcome::Refused);
    assert!(stale.reason.contains("plugins changed"), "{}", stale.reason);
    let ended = until_some("the slow preview's answer", || {
        match control.next_message(Duration::from_millis(50)) {
            Some(proto::control_message::Message::Answer(answer)) => Some(answer),
            _ => None,
        }
    });
    assert_eq!(ended.id, slow);
    assert!(ended.reason.contains("took longer than 8 s"), "{}", ended.reason);
    assert!(started.elapsed() >= Duration::from_secs(7));
}
