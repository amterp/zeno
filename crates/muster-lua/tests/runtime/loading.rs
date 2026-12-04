use muster_lua::host::{PluginId, PluginSettings, Settings};
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::runtime::{Health, LoadOutcome, NotLoaded};
use serde_json::json;

use crate::bench::{Bench, plugin, plugin_in};

const FAILS_ON_REQUEST: &str = "muster.on('pane.facts', function(ev) \
    if ev.facts.fail then error('asked to fail') end end)";

#[test]
fn a_plugin_for_a_newer_api_is_not_loaded() {
    let newer = PluginSource::in_memory(
        "name = \"newer\"\napi = 2\n",
        &[("init.lua", "error('ran')")],
        Layer::Local,
    )
    .unwrap();
    let mut bench = Bench::new();
    let reports = bench.load(&[newer]);
    assert_eq!(reports[0].outcome, LoadOutcome::NotLoaded(NotLoaded::NeedsApi));
    assert_eq!(bench.status("newer").health, Health::NotLoaded);
    assert_eq!(bench.logged("plugin.not_loaded")[0]["reason"], "needs_api");
}

#[test]
fn a_later_layers_plugin_replaces_an_earlier_one_whole() {
    let mut bench = Bench::new();
    let reports = bench.load(&[
        plugin_in(Layer::Local, "greeter", "print('local')"),
        plugin_in(Layer::Builtin, "greeter", "print('builtin') muster.on('resync', print)"),
        plugin_in(Layer::Builtin, "other", "print('other')"),
    ]);
    assert_eq!(bench.printed(), ["other", "local"]);
    let shadowed = reports
        .iter()
        .find(|report| report.layer == Layer::Builtin && report.plugin.as_str() == "greeter");
    assert_eq!(shadowed.unwrap().outcome, LoadOutcome::NotLoaded(NotLoaded::Shadowed));
    let status = bench.status("greeter");
    assert_eq!(
        (status.layer, status.shadows, status.listeners.len()),
        (Layer::Local, Some(Layer::Builtin), 0)
    );
}

#[test]
fn a_plugin_turned_off_or_given_a_wrong_setting_does_not_run() {
    let mut bench = Bench::new();
    let settings = |root: serde_json::Value| Settings {
        plugins: [(
            "subject".to_string(),
            PluginSettings { root: root.as_object().unwrap().clone(), ..PluginSettings::default() },
        )]
        .into(),
    };
    let source = [plugin("subject", "print('ran')")];
    let reports = bench.runtime.load(&source, &settings(json!({ "enabled": false })));
    assert_eq!(reports[0].outcome, LoadOutcome::NotLoaded(NotLoaded::Disabled));

    let reports = bench.runtime.load(&source, &settings(json!({ "volume": 11 })));
    let LoadOutcome::Failed { error } = &reports[0].outcome else { panic!("{reports:?}") };
    assert!(error.contains("`volume` is not a setting"), "{error}");
    assert!(bench.printed().is_empty());

    bench.runtime.configure(&Settings::default());
    assert_eq!(bench.printed(), ["ran"]);
}

#[test]
fn a_state_file_from_a_newer_build_keeps_the_plugin_from_loading_and_is_left_alone() {
    let mut bench = Bench::new();
    let id = PluginId::new("subject").unwrap();
    let newer = br#"{"version": 99, "plugin": "subject", "global": {"kept": true}}"#.to_vec();
    bench.store.write_file(&id, newer.clone());
    let reports = bench.load(&[plugin("subject", "muster.store:set('wrote', true)")]);
    assert_eq!(reports[0].outcome, LoadOutcome::NotLoaded(NotLoaded::StoreNewer));
    bench.runtime.flush();
    assert_eq!(bench.store.file(&id), Some(newer));
}

#[test]
fn a_state_file_that_cannot_be_read_starts_the_plugin_empty() {
    let mut bench = Bench::new();
    bench.store.write_file(&PluginId::new("subject").unwrap(), b"not json".to_vec());
    bench.load(&[plugin("subject", "print(muster.store:get('kept'))")]);
    assert_eq!(bench.printed(), ["nil"]);
    assert_eq!(bench.logged("plugin.store.corrupt").len(), 1);
}

#[test]
fn five_failures_in_a_row_stop_a_handler_and_a_reload_starts_it_again() {
    let mut bench = Bench::running(FAILS_ON_REQUEST);
    let otter = bench.pane("otter");
    for _ in 0..4 {
        bench.facts(&otter, json!({ "fail": true }));
    }
    bench.facts(&otter, json!({}));
    for _ in 0..4 {
        bench.facts(&otter, json!({ "fail": true }));
    }
    assert_eq!(bench.status("subject").health, Health::Ok);
    bench.facts(&otter, json!({ "fail": true }));

    let status = bench.status("subject");
    assert_eq!(status.health, Health::Degraded);
    assert_eq!(status.disabled[0].handler, "on(\"pane.facts\")");
    assert_eq!(status.disabled[0].at, "init.lua:1");
    assert_eq!(status.disabled[0].last_error, "init.lua:1: asked to fail");
    assert!(status.problem.unwrap().contains("failed 9 times and was stopped"));
    assert_eq!(bench.logged("plugin.handler.error").len(), 1, "one line for the first failure");
    assert_eq!(bench.logged("plugin.handler.disabled").len(), 1);

    bench.runtime.reload(&PluginId::new("subject").unwrap());
    assert_eq!(bench.status("subject").health, Health::Ok);
}

#[test]
fn ten_failures_in_ten_minutes_stop_a_handler_that_sometimes_succeeds() {
    let mut bench = Bench::running(FAILS_ON_REQUEST);
    let otter = bench.pane("otter");
    for _ in 0..9 {
        bench.facts(&otter, json!({ "fail": true }));
        bench.facts(&otter, json!({}));
    }
    assert_eq!(bench.status("subject").health, Health::Ok);
    bench.facts(&otter, json!({ "fail": true }));
    assert_eq!(bench.status("subject").health, Health::Degraded);
}
