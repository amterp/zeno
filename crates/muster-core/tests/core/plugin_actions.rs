use muster_core::AgentState;
use muster_core::composition::DaemonId;
use muster_core::mirror::backend::{PaneDecoration, PluginAction, PluginPaneUse};
use muster_core::plugin_action::{
    ActionMenu, ActionMenuContext, ActionPaneKind, ActionRunOn, ActionWhen,
};
use serde_json::json;

use crate::support::backend::{read_pane, read_tab};

#[test]
fn every_pane_predicate_must_match_the_menu_target() {
    let mut pane = read_pane(&json!({ "id": "p", "agent": "codex", "quiet": false }));
    pane.decorations.push(PaneDecoration {
        plugin: "pulls".into(),
        key: "pr_number".into(),
        kind: 0,
        text: "12".into(),
        tone: 0,
        progress_percent: None,
        color: None,
    });
    let tab = read_tab(&json!({ "id": "t", "root": "p", "hidden": true }));
    let daemon = DaemonId::new("builder");
    let context = ActionMenuContext {
        daemon: &daemon,
        remote: true,
        pane: Some(&pane),
        tab: Some(&tab),
        state: Some(AgentState::Done),
    };
    let when = ActionWhen {
        kind: Some(ActionPaneKind::Terminal),
        harness: Some(vec!["claude".into(), "codex".into()]),
        state: Some(vec![AgentState::Idle, AgentState::Done]),
        floating: Some(false),
        hidden: Some(true),
        quiet: Some(false),
        daemon: Some("builder".into()),
        has_decoration: Some("pr_number".into()),
    };
    assert!(when.matches(context));
    for mismatch in [
        ActionWhen { kind: Some(ActionPaneKind::Canvas), ..when.clone() },
        ActionWhen { harness: Some(vec!["claude".into()]), ..when.clone() },
        ActionWhen { state: Some(vec![AgentState::Idle]), ..when.clone() },
        ActionWhen { floating: Some(true), ..when.clone() },
        ActionWhen { hidden: Some(false), ..when.clone() },
        ActionWhen { quiet: Some(true), ..when.clone() },
        ActionWhen { daemon: Some("local".into()), ..when.clone() },
        ActionWhen { daemon: Some("other".into()), ..when.clone() },
        ActionWhen { has_decoration: Some("branch".into()), ..when.clone() },
        ActionWhen { state: Some(Vec::new()), ..when.clone() },
    ] {
        assert!(!mismatch.matches(context), "{mismatch:?}");
    }
    assert!(ActionWhen { daemon: Some("remote".into()), ..when.clone() }.matches(context));
    assert!(!when.matches(ActionMenuContext { pane: None, state: None, ..context }));
}

#[test]
fn tab_items_use_tab_facts_without_a_pane() {
    let tab = read_tab(&json!({ "id": "t", "root": "p" }));
    let daemon = DaemonId::new("laptop");
    let context = ActionMenuContext {
        daemon: &daemon,
        remote: false,
        pane: None,
        tab: Some(&tab),
        state: None,
    };
    let mut action = PluginAction {
        id: "pulls.open".into(),
        title: "Open PR".into(),
        pane: PluginPaneUse::Optional,
        interactive: false,
        menus: vec![ActionMenu::Tab],
        run_on: ActionRunOn::Pane,
        when: Some(ActionWhen {
            hidden: Some(false),
            daemon: Some("local".into()),
            ..Default::default()
        }),
    };
    assert!(action.appears_in(ActionMenu::Tab, context));
    assert!(!action.appears_in(ActionMenu::Omni, context));
    action.when.as_mut().unwrap().floating = Some(false);
    assert!(!action.appears_in(ActionMenu::Tab, context));
    action.when.as_mut().unwrap().floating = None;
    action.pane = PluginPaneUse::Required;
    assert!(!action.appears_in(ActionMenu::Tab, context));
}
