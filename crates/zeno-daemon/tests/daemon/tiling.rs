//! Workspace verbs that arrange a tab's tiles with no app attached: `pane.resize`, a `pane.move`
//! onto another pane or into a tab of its own, a `pane.new` beside a named pane, and the layout a
//! plugin reads back.

use proto::workspace_request::{self, Ask};
use proto::{Side, pane_request};
use serde_json::json;

use crate::support::*;
use crate::workspace::{
    a_window_with_two_tiles, asking, batch, eval, get, link_to_workstation, put, window,
    workspace_verb, workstation,
};

/// Runs one awaited verb in Lua, `call` being its arguments before the options table's fields.
fn verb(control: &mut Control, call: &str, options: &str) -> serde_json::Value {
    eval(
        control,
        &format!(
            "local r = {call}, {{ {options}, await = true }})
             return {{ outcome = r.outcome, already = r.already or false, reason = r.reason or '',
                       message = r.message or '', tab = r.tab, pane = r.pane }}"
        ),
    )
}

fn resize(control: &mut Control, pane: &str, options: &str) -> serde_json::Value {
    verb(control, &format!("zeno.pane.resize('{pane}'"), options)
}

fn moving(control: &mut Control, pane: &str, options: &str) -> serde_json::Value {
    verb(control, &format!("zeno.pane.move('{pane}'"), options)
}

fn done(ended: &serde_json::Value) {
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(ended["already"], false, "{ended}");
}

fn already(ended: &serde_json::Value) {
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(ended["already"], true, "{ended}");
}

fn refused(ended: &serde_json::Value, saying: &str) {
    assert_eq!(ended["outcome"], "refused", "{ended}");
    assert!(ended["message"].as_str().unwrap().contains(saying), "{ended}");
}

/// The tab `one` as `[[pane-of-one/under]|other-in-one]`.
fn three_tiles() -> (Daemon, Control) {
    let (daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("under", beside("pane-of-one", Side::Down)));
    (daemon, control)
}

fn layout(control: &mut Control, tab: &str) -> serde_json::Value {
    eval(
        control,
        &format!(
            "for _, tab in ipairs(zeno.tabs('window-1')) do
               if tab.id == '{tab}' then return {{ layout = tab.layout }} end
             end
             return {{}}"
        ),
    )["layout"]
        .clone()
}

#[test]
fn a_resize_moves_the_divider_on_the_side_it_names() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.50]");

    done(&resize(
        &mut control,
        "pane-of-one",
        "direction = 'right', by = 0.2, operation = 'wider'",
    ));
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.70]");
    done(&resize(&mut control, "other-in-one", "direction = 'left', operation = 'a-step'"));
    assert_eq!(
        tab_shape(&mut control, "one"),
        "[pane-of-one|other-in-one 0.65]",
        "the core's step"
    );

    refused(
        &resize(&mut control, "pane-of-one", "direction = 'up', operation = 'no-divider'"),
        "no divider to move",
    );
    refused(&resize(&mut control, "missing", "direction = 'up', operation = 'nobody'"), "missing");
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.65]");

    done(&resize(&mut control, "pane-of-one", "direction = 'right', by = 0.9, operation = 'far'"));
    assert_eq!(
        tab_shape(&mut control, "one"),
        "[pane-of-one|other-in-one 0.90]",
        "held at the limit"
    );
    already(&resize(
        &mut control,
        "pane-of-one",
        "direction = 'right', by = 0.9, operation = 'on'",
    ));
}

#[test]
fn equalize_evens_a_tab_a_row_or_a_column() {
    let (_daemon, mut control) = three_tiles();
    let uneven = |control: &mut Control, operation: &str| {
        let across = format!("direction = 'right', by = 0.2, operation = '{operation}-across'");
        let down = format!("direction = 'down', by = 0.2, operation = '{operation}-down'");
        done(&resize(control, "pane-of-one", &across));
        done(&resize(control, "pane-of-one", &down));
        assert_eq!(tab_shape(control, "one"), "[[pane-of-one/under 0.70]|other-in-one 0.70]");
    };

    uneven(&mut control, "first");
    done(&resize(&mut control, "pane-of-one", "equalize = 'column', operation = 'column'"));
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one/under 0.50]|other-in-one 0.70]");
    done(&resize(&mut control, "pane-of-one", "equalize = 'row', operation = 'row'"));
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one/under 0.50]|other-in-one 0.50]");

    uneven(&mut control, "second");
    done(&resize(&mut control, "under", "equalize = true, operation = 'tab'"));
    // Even across a tab gives each tile of a row the same width, and the left column holds two.
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one/under 0.50]|other-in-one 0.67]");
    already(&resize(&mut control, "under", "equalize = 'tab', operation = 'tab-again'"));
}

#[test]
fn a_window_still_resizes_a_tab_a_verb_resized() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    done(&resize(&mut control, "pane-of-one", "direction = 'right', by = 0.2, operation = 'verb'"));
    let by_hand = pane(pane_request::Request::Resize(pane_request::Resize {
        pane: "pane-of-one".into(),
        direction: Side::Left.into(),
        fraction: Some(0.1),
    }));
    expect(&mut control, by_hand, proto::Outcome::Done);
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.60]");
    done(&resize(&mut control, "pane-of-one", "direction = 'left', by = 0.1, operation = 'back'"));
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.50]");
}

#[test]
fn a_move_onto_a_pane_trades_places_splits_it_or_crosses_tabs() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("lone", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);

    done(&moving(&mut control, "pane-of-one", "onto = 'other-in-one', operation = 'swap'"));
    assert_eq!(tab_shape(&mut control, "one"), "[other-in-one|pane-of-one 0.50]");
    already(&moving(&mut control, "pane-of-one", "onto = 'pane-of-one', operation = 'itself'"));

    done(&moving(
        &mut control,
        "pane-of-one",
        "onto = 'other-in-one', split = 'up', operation = 'above'",
    ));
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one/other-in-one 0.50]");

    done(&moving(&mut control, "lone", "onto = 'pane-of-one', operation = 'across'"));
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one|lone 0.50]/other-in-one 0.50]");
    let workspace = get(&mut control);
    let tabs: Vec<_> = workspace.windows[0].tabs.iter().map(|tab| tab.id.as_str()).collect();
    assert_eq!(tabs, ["one"], "the tab lone left is gone");

    refused(&moving(&mut control, "lone", "onto = 'missing', operation = 'nobody'"), "missing");
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one|lone 0.50]/other-in-one 0.50]");
}

#[test]
fn a_move_into_a_new_tab_names_the_tab_and_leaves_the_window_showing_what_it_showed() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    let active = get(&mut control).windows[0].active_tab.clone();

    let ended = moving(
        &mut control,
        "other-in-one",
        "new_tab = true, name = 'Logs', operation = 'own-tab'",
    );
    done(&ended);
    assert_eq!(ended["pane"], "other-in-one");
    let made = ended["tab"].as_str().expect("the new tab's id").to_string();
    let workspace = get(&mut control);
    let tabs: Vec<_> = workspace.windows[0].tabs.iter().map(|tab| tab.id.as_str()).collect();
    assert_eq!(tabs, ["one", made.as_str()]);
    assert_eq!(workspace.windows[0].active_tab, active);
    assert_eq!(tab_shape(&mut control, "one"), "pane-of-one");
    assert_eq!(tab_shape(&mut control, &made), "other-in-one");
    let held = snapshot(&mut control);
    let label = held.tabs.iter().find(|tab| tab.tab == made).and_then(|tab| tab.label.clone());
    assert_eq!(label.and_then(|label| label.text).as_deref(), Some("Logs"));

    // A pane alone in the tab its window shows leaves that tab closed behind it, and the window
    // then shows the tab that was beside it, not the one just made.
    let workspace = get(&mut control);
    done(&verb(&mut control, &format!("zeno.tab.focus('{made}'"), "operation = 'show-it'"));
    let again = moving(&mut control, "other-in-one", "new_tab = true, operation = 'lone'");
    done(&again);
    let remade = again["tab"].as_str().expect("the new tab's id").to_string();
    let after = get(&mut control);
    let tabs: Vec<_> = after.windows[0].tabs.iter().map(|tab| tab.id.as_str()).collect();
    assert_eq!(tabs, ["one", remade.as_str()], "from {:?}", workspace.windows[0].tabs);
    assert_eq!(after.windows[0].active_tab.as_deref(), Some("one"));

    let batched = eval(
        &mut control,
        "local ok, why = pcall(zeno.workspace.batch,
           { { 'pane.move', 'pane-of-one', new_tab = true } }, { operation = 'in-a-batch' })
         return { ok, tostring(why) }",
    );
    assert_eq!(batched[0], false, "{batched}");
    assert!(batched[1].as_str().unwrap().contains("a call of its own"), "{batched}");
}

#[test]
fn a_new_pane_splits_the_pane_it_names_at_the_ratio_given() {
    let (daemon, mut control) = a_window_with_two_tiles();
    let made = eval(
        &mut control,
        "local r = zeno.pane.new({ split = 'down', beside = 'pane-of-one', ratio = 0.25,
                                   operation = 'beside', await = true })
         return { outcome = r.outcome, pane = r.pane }",
    );
    assert_eq!(made["outcome"], "done", "{made}");
    let under = made["pane"].as_str().expect("the new pane's id");
    assert_eq!(
        tab_shape(&mut control, "one"),
        format!("[[pane-of-one/{under} 0.25]|other-in-one 0.50]")
    );

    let mut client = daemon.api();
    let beside = api::NewPane {
        operation: "beside-through-the-api".into(),
        split: Some("left".into()),
        beside: Some("other-in-one".into()),
        ratio: Some(0.4),
        ..Default::default()
    };
    let answer = client.ask(new_pane(beside.clone()));
    assert_eq!(answer.outcome(), api::Outcome::Done, "{:?}", answer.answer);
    let Some(api::answer::Detail::Made(left)) = answer.answer.detail else {
        panic!("a new pane answers with what it made");
    };
    assert_eq!(
        tab_shape(&mut control, "one"),
        format!("[[pane-of-one/{under} 0.25]|[{}|other-in-one 0.60] 0.50]", left.pane)
    );

    let before = tab_shape(&mut control, "one");
    for (operation, wrong, saying) in [
        ("no-side", api::NewPane { split: None, ..beside.clone() }, "needs split"),
        ("whole", api::NewPane { ratio: Some(1.0), ..beside.clone() }, "above 0 and below 1"),
        ("two-places", api::NewPane { tab: Some("one".into()), ..beside.clone() }, "takes neither"),
        ("nobody", api::NewPane { beside: Some("missing".into()), ..beside }, "missing"),
    ] {
        let answer = client.ask(new_pane(api::NewPane { operation: operation.into(), ..wrong }));
        assert_eq!(answer.outcome(), api::Outcome::Refused, "{operation}: {:?}", answer.answer);
        assert!(answer.answer.reason.contains(saying), "{operation}: {:?}", answer.answer);
    }
    assert_eq!(tab_shape(&mut control, "one"), before);
}

#[test]
fn a_batch_moves_two_dividers_or_neither() {
    let (_daemon, mut control) = three_tiles();
    let ended = batch(
        &mut control,
        "both",
        "{ { 'pane.resize', 'pane-of-one', direction = 'right', by = 0.1 },
           { 'pane.resize', 'pane-of-one', direction = 'down', by = 0.2 } }",
    );
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one/under 0.70]|other-in-one 0.60]");

    let ended = batch(
        &mut control,
        "one-bad",
        "{ { 'pane.resize', 'pane-of-one', direction = 'left', by = 0.1 },
           { 'pane.resize', 'other-in-one', direction = 'down' } }",
    );
    assert_eq!(ended["outcome"], "refused", "{ended}");
    assert!(ended["message"].as_str().unwrap().starts_with("change 2 (pane.resize)"), "{ended}");
    assert_eq!(tab_shape(&mut control, "one"), "[[pane-of-one/under 0.70]|other-in-one 0.60]");
}

#[test]
fn a_floating_pane_has_no_divider_to_move_and_nothing_goes_beside_it() {
    let (_daemon, mut control) = three_tiles();
    done(&moving(&mut control, "under", "floating = true, operation = 'float'"));
    refused(&resize(&mut control, "under", "equalize = 'tab', operation = 'even'"), "floating");
    refused(&moving(&mut control, "pane-of-one", "onto = 'under', operation = 'onto'"), "floating");
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.50]");
}

#[test]
fn lua_reads_a_tabs_layout_as_the_tree_of_its_tiles() {
    let (_daemon, mut control) = three_tiles();
    done(&resize(
        &mut control,
        "pane-of-one",
        "direction = 'right', by = 0.2, operation = 'wider'",
    ));
    let leaf = |pane: &str| json!({ "pane": pane, "daemon": "local" });
    assert_eq!(
        layout(&mut control, "one"),
        json!({
            "axis": "columns",
            "ratio": 0.7,
            "first": {
                "axis": "rows",
                "ratio": 0.5,
                "first": leaf("pane-of-one"),
                "second": leaf("under"),
            },
            "second": leaf("other-in-one"),
        })
    );
    done(&moving(&mut control, "other-in-one", "new_tab = true, operation = 'alone'"));
    let alone = eval(
        &mut control,
        "local found = {}
         for _, tab in ipairs(zeno.tabs('window-1')) do
           if tab.id ~= 'one' then found[#found + 1] = tab.layout end
         end
         return found",
    );
    assert_eq!(alone, json!([leaf("other-in-one")]));
}

#[test]
fn the_api_resizes_a_pane_and_refuses_a_resize_that_says_too_much() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let (daemon, mut control) = a_window_with_two_tiles();
    let mut client = daemon.api();
    let toward = |direction: &str, by_fraction: Option<f32>| {
        Verb::PaneResize(request::PaneResize {
            pane: "pane-of-one".into(),
            direction: Some(direction.into()),
            by_fraction,
            equalize: None,
        })
    };
    let wider = workspace_verb(&mut client, "wider", toward("right", Some(0.25)));
    assert_eq!(wider.outcome(), api::Outcome::Done, "{:?}", wider.answer);
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.75]");
    let replayed = workspace_verb(&mut client, "wider", toward("right", Some(0.25)));
    assert_eq!(replayed.outcome(), api::Outcome::AlreadySo, "{:?}", replayed.answer);
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.75]");

    let even = Verb::PaneResize(request::PaneResize {
        pane: "pane-of-one".into(),
        equalize: Some("tab".into()),
        ..Default::default()
    });
    let evened = workspace_verb(&mut client, "even", even.clone());
    assert_eq!(evened.outcome(), api::Outcome::Done, "{:?}", evened.answer);
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.50]");
    let still = workspace_verb(&mut client, "even-again", even);
    assert_eq!(still.outcome(), api::Outcome::AlreadySo, "{:?}", still.answer);

    let both = request::PaneResize {
        pane: "pane-of-one".into(),
        direction: Some("right".into()),
        equalize: Some("tab".into()),
        by_fraction: None,
    };
    let onto_and_tab = request::PaneMove {
        pane: "pane-of-one".into(),
        onto: Some("other-in-one".into()),
        tab: Some("one".into()),
        ..Default::default()
    };
    let named_without_a_tab = request::PaneMove {
        pane: "pane-of-one".into(),
        split: Some("right".into()),
        name: Some("Logs".into()),
        ..Default::default()
    };
    for (operation, wrong, saying) in [
        ("both", Verb::PaneResize(both), "not both"),
        ("neither", Verb::PaneResize(request::PaneResize::default()), "pane"),
        ("whole", toward("right", Some(1.0)), "less than 1"),
        ("sideways", toward("sideways", None), "sideways"),
        ("two-places", Verb::PaneMove(onto_and_tab), "only a split side"),
        ("name-alone", Verb::PaneMove(named_without_a_tab), "new_tab"),
    ] {
        let answer = workspace_verb(&mut client, operation, wrong);
        assert_eq!(answer.outcome(), api::Outcome::Refused, "{operation}: {:?}", answer.answer);
        assert!(answer.answer.reason.contains(saying), "{operation}: {:?}", answer.answer);
    }
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.50]");
}

/// A workstation and a linked machine `far`, with one tab `one` holding `near` beside `away`,
/// `away` being `far`'s.
fn a_tab_on_two_machines() -> (Daemon, Daemon, Control, Control, Control) {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("near", in_new_tab("one")));
    make(&mut far, create("away", in_new_tab("far-tab")));
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&local);
    let link = link_to_workstation(&local, &remote, &mut near_log);
    events.event_matching("the far pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "away"))
    });
    let mut shown = window("window-1", &["one", "far-tab"]);
    shown.tabs[1].regions[0].daemon = "far".into();
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(shown) })),
        proto::Outcome::Done,
    );
    let joined = workspace_verb(
        &mut local.api(),
        "join",
        Verb::PaneMove(request::PaneMove {
            pane: "away".into(),
            onto: Some("near".into()),
            ..Default::default()
        }),
    );
    assert_eq!(joined.outcome(), api::Outcome::Done, "{:?}", joined.answer);
    (local, remote, control, far, link)
}

#[test]
fn a_resize_asked_on_either_machine_reaches_every_machine_holding_the_tab() {
    let (_local, _remote, mut control, mut far, _link) = a_tab_on_two_machines();
    assert_eq!(tab_shape(&mut control, "one"), "[near|~away@far 0.50]");

    done(&resize(&mut far, "away", "direction = 'left', by = 0.2, operation = 'from-afar'"));
    assert_eq!(tab_shape(&mut control, "one"), "[near|~away@far 0.30]");
    done(&resize(&mut control, "near", "direction = 'right', by = 0.1, operation = 'from-here'"));
    assert_eq!(tab_shape(&mut control, "one"), "[near|~away@far 0.40]");
    let (near, held) = (snapshot(&mut control), snapshot(&mut far));
    assert_eq!(near.tabs[0].layout_generation, held.tabs[0].layout_generation);
    assert_eq!(tab_shape(&mut far, "one"), "[~near@local|away 0.40]");

    let tree = json!({
        "axis": "columns",
        "ratio": 0.4,
        "first": { "pane": "near", "daemon": "local" },
        "second": { "pane": "away", "daemon": "far" },
    });
    assert_eq!(layout(&mut control, "one"), tree);
}

#[test]
fn a_resize_is_refused_over_a_link_to_an_older_workstation() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]);
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut far, create("away", in_new_tab("far-tab")));
    make(&mut far, create("beside-it", beside("away", Side::Right)));
    let mut shown = window("window-1", &["far-tab"]);
    shown.tabs[0].regions[0].daemon = "far".into();
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(shown) })),
        proto::Outcome::Done,
    );
    let mut client = remote.api();
    let resize = Verb::PaneResize(request::PaneResize {
        pane: "away".into(),
        direction: Some("right".into()),
        ..Default::default()
    });
    let onto = Verb::PaneMove(request::PaneMove {
        pane: "away".into(),
        onto: Some("beside-it".into()),
        ..Default::default()
    });
    for (operation, verb) in [("old-resize", resize), ("old-onto", onto)] {
        let refused = workspace_verb(&mut client, operation, verb);
        assert_eq!(refused.outcome(), api::Outcome::Refused, "{operation}: {:?}", refused.answer);
        assert!(
            refused.answer.reason.contains("peer_too_old"),
            "{operation}: {:?}",
            refused.answer
        );
    }
    assert_eq!(tab_shape(&mut far, "far-tab"), "[away|beside-it 0.50]");
}

/// The two resizes the tour's canvas sends: the divider between two panes, then the divider of
/// a third pane sharing one side, by what leaves that third pane as wide as it was.
#[test]
fn a_batch_widens_one_pane_against_another_and_keeps_a_third_as_wide_as_it_was() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    let mut third = create("third", beside("other-in-one", Side::Right));
    let Some(proto::placement::Where::Beside(at)) =
        third.placement.as_mut().and_then(|placement| placement.r#where.as_mut())
    else {
        unreachable!("beside places beside a pane");
    };
    at.ratio = Some(0.6);
    make(&mut control, third);
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|[other-in-one|third 0.60] 0.50]");

    let ended = batch(
        &mut control,
        "widen-first",
        "{ { 'pane.resize', 'pane-of-one', direction = 'right', by = 0.1 },
           { 'pane.resize', 'third', direction = 'left', by = 0.1 } }",
    );
    assert_eq!(ended["outcome"], "done", "{ended}");
    // The third pane had 0.4 of half the tab, and now has half of 0.4 of it.
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|[other-in-one|third 0.50] 0.60]");

    let ended = batch(
        &mut control,
        "widen-second",
        "{ { 'pane.resize', 'other-in-one', direction = 'left', by = 0.2 },
           { 'pane.resize', 'third', direction = 'right', by = 0.1667 } }",
    );
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|[other-in-one|third 0.67] 0.40]");
}

#[test]
fn a_batch_judges_a_resize_after_a_zoom_as_it_runs_and_a_pane_to_go_onto_before_any_change() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    done(&verb(&mut control, "zeno.tab.zoom('one', { 'pane-of-one' }", "operation = 'zoom'"));
    let ended = batch(
        &mut control,
        "unzoom-then-resize",
        "{ { 'tab.unzoom', 'one' },
           { 'pane.resize', 'pane-of-one', direction = 'right', by = 0.1 } }",
    );
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.60]");

    let ended = batch(
        &mut control,
        "onto-nobody",
        "{ { 'pane.resize', 'pane-of-one', direction = 'right', by = 0.1 },
           { 'pane.move', 'pane-of-one', onto = 'missing' } }",
    );
    assert_eq!(ended["outcome"], "refused", "{ended}");
    assert!(ended["message"].as_str().unwrap().starts_with("change 2 (pane.move)"), "{ended}");
    assert_eq!(tab_shape(&mut control, "one"), "[pane-of-one|other-in-one 0.60]");
}
