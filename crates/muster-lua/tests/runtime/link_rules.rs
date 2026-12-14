use muster_core::link_rules::Target;
use muster_lua::check::check;
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::runtime::LoadOutcome;

use crate::bench::Bench;

const RULE: &str = r#"muster.link_rule {
    id = "ticket_1", pattern = "REF-([0-9]+)", priority = -3, action = "show",
    preview = "Open issue $1",
}"#;
const ACTION: &str = r#"muster.action("show", { title = "Show" }, function() end)"#;

fn tracker(init: &str) -> PluginSource {
    PluginSource::in_memory(
        "name = 'tracker'\nversion = '1.0.0'\napi = '0.5'\n",
        &[("init.lua", init)],
        Layer::Local,
    )
    .unwrap()
}

#[test]
fn a_link_rule_resolves_a_registered_action_after_init() {
    let mut bench = Bench::new();
    let source = tracker(&format!("{RULE}\n{ACTION}"));
    assert!(check(&source).ok());
    bench.load(&[source]);
    let rule = bench.runtime.link_rules().next().unwrap();
    assert_eq!(rule.rule.target, Target::Action("tracker.show".to_string()));
    assert_eq!(rule.priority, -3);
    assert_eq!(
        rule.rule.preview_template().unwrap().expand_preview(b"REF-12", &[Some(b"12")]).as_deref(),
        Some("Open issue 12"),
    );
    bench.load(&[]);
    assert!(bench.runtime.link_rules().next().is_none());
}

#[test]
fn plugin_check_and_runtime_refuse_invalid_link_rules() {
    let mut bench = Bench::new();
    for (code, message) in [
        (RULE.to_string(), "did not register"),
        (format!("{RULE}\n{ACTION}\n{RULE}"), "registered twice"),
        (RULE.replace("ticket_1", "Ticket"), "[a-z0-9_-]+"),
        (RULE.replace("action = \"show\"", "action = function() end"), "action must be a string"),
        (RULE.replace("action = \"show\"", "url = \"https://$1/issue\""), "literal host"),
        (
            RULE.replace("action = \"show\"", "url = \"https://docs.example/\", action = \"show\""),
            "exactly one",
        ),
    ] {
        let source = tracker(&code);
        let report = check(&source);
        assert!(!report.ok(), "{code}");
        assert!(report.errors.iter().any(|error| error.contains(message)), "{report:?}");
        assert!(matches!(bench.load(&[source])[0].outcome, LoadOutcome::Failed { .. }));
        let (_, detail) = bench.runtime.link_rule_failures().next().unwrap();
        assert!(detail.unwrap().contains(message));
    }
}

#[test]
fn a_remote_daemon_refuses_rules_at_load() {
    let mut bench = Bench::new();
    let source = tracker(&format!("{RULE}\n{ACTION}"));
    bench.load(std::slice::from_ref(&source));
    assert!(bench.runtime.link_rules().next().is_some());
    bench.runtime.set_workstation(false);
    assert!(matches!(bench.load(&[source])[0].outcome, LoadOutcome::Failed { .. }));
    assert!(bench.runtime.link_rules().next().is_none());
    let (_, detail) = bench.runtime.link_rule_failures().next().unwrap();
    assert!(detail.unwrap().contains("workstation daemon"));
}
