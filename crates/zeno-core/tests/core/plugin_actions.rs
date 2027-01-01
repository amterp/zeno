use conformance::{CaseError, Conformance, fields};
use serde_json::json;
use zeno_core::AgentState;
use zeno_core::composition::DaemonId;
use zeno_core::mirror::backend::{PaneDecoration, PluginAction, PluginPaneUse};
use zeno_core::pane_filter::{PaneFilter, PaneTest};
use zeno_core::plugin_action::{ActionMenu, ActionMenuContext, ActionRunOn};
use zeno_core::window_float::FloatsOver;

use crate::support::backend::{read_pane, read_tab};

/// The same cases `zeno.panes` answers in zeno-lua's tests.
#[test]
fn pane_filter_conformance() {
    let corpus = Conformance::load("pane-filter.json");
    let ran = corpus.run(|given| {
        let filter = match PaneFilter::parse("zeno.panes", &given["filter"]) {
            Ok(filter) => filter.at_home("/home/test"),
            Err(refused) => return Ok(fields([("refused", Some(json!(refused)))])),
        };
        let of = given.get("pane").ok_or_else(|| CaseError::new("`pane` is missing"))?;
        let mut described = json!({
            "id": "p1", "agent": of["harness"], "cwd": of["directory"], "parent": of["parent"],
            "quiet": of["quiet"], "tags": of["tags"],
        });
        match of["content"].as_str() {
            Some("web") => {
                described["canvas"] = json!({ "revision": 1, "kind": "markdown", "title": "" });
            }
            Some("rows") => described["rows"] = json!({}),
            _ => {}
        }
        described["type"] = of["type"].clone();
        let mut pane = read_pane(&described);
        for key in of["decorations"].as_array().into_iter().flatten() {
            pane.decorations.push(PaneDecoration {
                plugin: "pulls".into(),
                key: key.as_str().unwrap_or_default().into(),
                kind: 0,
                text: "12".into(),
                tone: 0,
                progress_percent: None,
                color: None,
            });
        }
        if of["floating"] == true {
            pane.window_float =
                Some(FloatsOver { workstation: "d1".into(), window: "window-1".into() });
        }
        let tab = read_tab(&json!({ "id": "t", "root": "p1", "hidden": of["hidden"] }));
        let daemon = DaemonId::new(of["on"].as_str().unwrap_or("local"));
        let context = ActionMenuContext {
            daemon: &daemon,
            remote: daemon.as_str() != "local",
            owned: of["owned"].as_bool().unwrap_or(true),
            pane: Some(&pane),
            tab: Some(&tab),
            state: of["state"].as_str().map(AgentState::from_backend),
            selection: false,
        };
        Ok(fields([("matches", Some(json!(filter.matches(&context))))]))
    });
    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn tab_items_use_tab_facts_without_a_pane() {
    let tab = read_tab(&json!({ "id": "t", "root": "p" }));
    let daemon = DaemonId::new("laptop");
    let context = ActionMenuContext {
        daemon: &daemon,
        remote: false,
        owned: true,
        pane: None,
        tab: Some(&tab),
        state: None,
        selection: false,
    };
    let mut action = PluginAction {
        id: "pulls.open".into(),
        title: "Open PR".into(),
        pane: PluginPaneUse::Optional,
        interactive: false,
        menus: vec![ActionMenu::Tab],
        run_on: ActionRunOn::Pane,
        when: None,
    };
    let facts = PaneTest {
        hidden: Some(false),
        daemon: Some("local".into()),
        owned: Some(true),
        ..PaneTest::default()
    };
    action.when = Some(facts.clone().into());
    assert!(action.appears_in(ActionMenu::Tab, context));
    assert!(!action.appears_in(ActionMenu::Omni, context));
    for of_a_pane in [
        PaneTest { floating: Some(false), ..facts.clone() },
        PaneTest { quiet: Some(false), ..facts.clone() },
        PaneTest { helper: Some(false), ..facts.clone() },
        PaneTest { selection: Some(false), ..facts.clone() },
        PaneTest { directory: Some("/".into()), ..facts.clone() },
        PaneTest { state: Some(AgentState::ALL.to_vec()), ..facts.clone() },
    ] {
        action.when = Some(of_a_pane.clone().into());
        assert!(!action.appears_in(ActionMenu::Tab, context), "{of_a_pane:?}");
        action.when = PaneFilter::any_of(vec![of_a_pane, facts.clone()]);
        assert!(action.appears_in(ActionMenu::Tab, context));
    }
    action.pane = PluginPaneUse::Required;
    assert!(!action.appears_in(ActionMenu::Tab, context));
}

#[test]
fn a_selection_is_given_only_to_an_action_that_asks_for_one() {
    let reads = |when: serde_json::Value| {
        let action = PluginAction {
            id: "notes.quote".into(),
            title: String::new(),
            pane: PluginPaneUse::Optional,
            interactive: false,
            menus: vec![ActionMenu::Pane],
            run_on: ActionRunOn::Pane,
            when: Some(PaneFilter::parse("when", &when).unwrap()),
        };
        let pane = read_pane(&json!({ "id": "p1" }));
        let daemon = DaemonId::new("local");
        let shown = [false, true].map(|selection| {
            let context = ActionMenuContext {
                daemon: &daemon,
                remote: false,
                owned: true,
                pane: Some(&pane),
                tab: None,
                state: None,
                selection,
            };
            action.appears_in(ActionMenu::Pane, context)
        });
        (shown, action.reads_selection())
    };
    assert_eq!(reads(json!({ "selection": true })), ([false, true], true));
    assert_eq!(reads(json!({ "selection": false })), ([true, false], false));
    assert_eq!(reads(json!([{ "quiet": false }, { "selection": true }])), ([true, true], true));
    assert_eq!(reads(json!({})), ([true, true], false));
}
