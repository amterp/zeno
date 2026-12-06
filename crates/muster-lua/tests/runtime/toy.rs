use std::path::Path;

use muster_lua::check::check;
use muster_lua::loader::PluginSource;
use muster_lua::testing;

fn toy() -> PluginSource {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins/toy");
    PluginSource::from_path(&directory).unwrap()
}

#[test]
fn the_toy_plugins_own_tests_pass() {
    let report = testing::run(&toy());
    assert!(report.passed(), "\n{}", report.render());
    assert!(report.passed_cases() >= 20, "\n{}", report.render());
}

#[test]
fn check_lists_what_the_toy_plugin_registers() {
    let checked = check(&toy());
    assert!(checked.ok(), "{}", checked.render());
    assert_eq!(
        checked.render(),
        "toy 0.1.0\n  listeners: 7\n    on(\"daemon.started\") at init.lua:3\n    threshold at init.lua:8\n    \
         on(\"intent.ended\") at init.lua:28\n    on(\"pane.state\") at init.lua:34\n    \
         on(\"timer\") at init.lua:48\n    on(\"pane.opened\") at init.lua:58\n    \
         on(\"plugin.other.test.ping\") at init.lua:63\n  timers: 1\n    every(\"1m\") at init.lua:67\n  \
         actions: 1\n    toy.greet at init.lua:71\n  commands: 1\n    toy at init.lua:81\nok\n"
    );
}
