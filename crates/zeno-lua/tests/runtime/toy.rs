use std::path::Path;

use zeno_lua::check::check;
use zeno_lua::loader::PluginSource;
use zeno_lua::testing;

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
fn a_plugin_s_own_tests_open_its_pane_types() {
    for (name, cases) in [("shelf", 14), ("diff", 3), ("reviews", 4)] {
        let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
        let source = PluginSource::from_path(&plugins.join(name)).unwrap();
        let checked = check(&source);
        assert!(checked.ok() && checked.warnings.is_empty(), "{}", checked.render());
        let report = testing::run(&source);
        assert!(report.passed(), "{name}:\n{}", report.render());
        assert_eq!(report.passed_cases(), cases, "{name}:\n{}", report.render());
    }
}

#[test]
fn check_lists_what_the_toy_plugin_registers() {
    let checked = check(&toy());
    assert!(checked.ok(), "{}", checked.render());
    assert_eq!(
        checked.render(),
        "toy 0.1.0\n  listeners: 7\n    on(\"daemon.started\") at init.lua:3\n    threshold at init.lua:8\n    \
         on(\"intent.ended\") at init.lua:28\n    on(\"pane.state\") at init.lua:34\n    \
         on(\"timer\") at init.lua:49\n    on(\"pane.opened\") at init.lua:59\n    \
         on(\"plugin.other.test.ping\") at init.lua:64\n  timers: 1\n    every(\"1m\") at init.lua:68\n  \
         actions: 1\n    toy.greet at init.lua:72\n  commands: 1\n    toy at init.lua:82\nok\n"
    );
}

#[test]
fn check_refuses_an_invalid_action_menu_spec() {
    for (spec, diagnostic) in [
        (r#"menus = { "toolbar" }"#, "unknown menu `toolbar`"),
        (r#"menus = { "omni", [3] = "pane" }"#, "zeno.action"),
        (r#"run_on = "remote""#, "`run_on` must be"),
        (r#"when = { direction = "east" }"#, "`direction` is not a filter"),
        (r#"when = { quiet = "yes" }"#, "the filter `quiet` must be true or false"),
        (r#"when = { kind = "terminal" }"#, "`kind` is no longer a filter"),
        (r#"when = { content = "canvas" }"#, "`canvas` is not something a pane holds"),
        (r#"when = { state = { "idle", "waitingish" } }"#, "`waitingish` is not a state"),
        (r#"when = { harness = { "codex", 1 } }"#, "the filter `harness` must be"),
    ] {
        let mut source = toy();
        source.files.insert(
            "init.lua".to_string(),
            format!("zeno.action(\"pick\", {{ {spec} }}, function() end)"),
        );
        let checked = check(&source);
        assert!(!checked.ok(), "{spec} unexpectedly registered");
        assert!(checked.render().contains(diagnostic), "{}", checked.render());
    }
}
