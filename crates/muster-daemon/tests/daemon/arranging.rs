//! Rearranging panes and tabs, and what each change announces.

use crate::support::*;
use muster_harness::Input;
use proto::input_event::{self, Input as Event};
use proto::{Side, pane_request, tab_request};

/// A tab `t1` holding `[a|b]`, on a subscribed connection.
fn two_panes() -> (Daemon, Control) {
    let daemon = daemon();
    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    make(&mut control, create("a", in_new_tab("t1")));
    make(&mut control, create("b", beside("a", Side::Right)));
    (daemon, control)
}

/// A pane can publish a record update independently of the layout request.
fn layout_events(asked: Asked) -> Vec<proto::Event> {
    asked
        .events
        .into_iter()
        .filter(|event| !matches!(event.event, Some(proto::event::Event::PaneChanged(_))))
        .collect()
}

fn zoom(name: &str, zoomed: bool) -> proto::request::Service {
    pane(pane_request::Request::Zoom(pane_request::Zoom {
        pane: name.to_string(),
        zoomed,
        panes: Vec::new(),
    }))
}

fn swap(one: &str, with: &str) -> proto::request::Service {
    pane(pane_request::Request::Swap(pane_request::Swap {
        pane: one.to_string(),
        with: with.to_string(),
    }))
}

fn moved(name: &str, placement: proto::Placement) -> proto::request::Service {
    pane(pane_request::Request::Move(pane_request::Move {
        pane: name.to_string(),
        placement: Some(placement),
    }))
}

fn resize(name: &str, direction: Side, fraction: Option<f32>) -> proto::request::Service {
    pane(pane_request::Request::Resize(pane_request::Resize {
        pane: name.to_string(),
        direction: direction.into(),
        fraction,
    }))
}

fn rename_tab(tab: &str, text: Option<&str>, generation: u64) -> proto::request::Service {
    self::tab(tab_request::Request::Rename(tab_request::Rename {
        tab: tab.to_string(),
        label: Some(proto::Label { text: text.map(str::to_string), generation }),
    }))
}

#[test]
fn closing_a_tab_closes_every_pane_in_it() {
    let (_daemon, mut control) = two_panes();
    let close = tab(tab_request::Request::Close(tab_request::Close { tab: "t1".to_string() }));
    let asked = expect(&mut control, close.clone(), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_closed:t1", "pane_closed:a", "pane_closed:b"]);
    assert!(snapshot(&mut control).panes.is_empty());
    expect(&mut control, close, proto::Outcome::NotThere);
}

#[test]
fn zoom_is_a_state_and_asking_for_the_one_it_is_in_says_so() {
    let (_daemon, mut control) = two_panes();
    let asked = expect(&mut control, zoom("b", true), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t1"]);
    let tab = &snapshot(&mut control).tabs[0];
    assert_eq!(tab.zoomed.as_deref(), Some("b"));
    expect(&mut control, zoom("b", true), proto::Outcome::AlreadySo);
    expect(&mut control, zoom("a", false), proto::Outcome::AlreadySo);
    expect(&mut control, zoom("b", false), proto::Outcome::Done);
    expect(&mut control, zoom("missing", true), proto::Outcome::NotThere);
}

#[test]
fn a_zoomed_pane_leaving_its_tab_unzooms_it() {
    let (_daemon, mut control) = two_panes();
    expect(&mut control, zoom("b", true), proto::Outcome::Done);
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    assert_eq!(snapshot(&mut control).tabs[0].zoomed, None);
}

#[test]
fn a_multi_pane_zoom_follows_swaps_and_clears_when_all_remaining_tiles_show() {
    let (_daemon, mut control) = two_panes();
    make(&mut control, create("c", beside("b", Side::Down)));
    let set = pane(pane_request::Request::Zoom(pane_request::Zoom {
        pane: "a".to_string(),
        zoomed: false,
        panes: ["b", "missing", "a", "b"].map(str::to_string).to_vec(),
    }));
    expect(&mut control, set.clone(), proto::Outcome::Done);
    expect(&mut control, set.clone(), proto::Outcome::AlreadySo);
    let tab = &snapshot(&mut control).tabs[0];
    assert_eq!(tab.zoomed, None);
    assert_eq!(tab.zoomed_panes, ["b", "a"]);

    expect(&mut control, zoom("b", false), proto::Outcome::Done);
    assert!(snapshot(&mut control).tabs[0].zoomed_panes.is_empty());
    expect(&mut control, set, proto::Outcome::Done);
    expect(&mut control, swap("b", "c"), proto::Outcome::Done);
    assert_eq!(snapshot(&mut control).tabs[0].zoomed_panes, ["c", "a"]);
    expect(&mut control, moved("c", beside("b", Side::Right)), proto::Outcome::Done);
    assert_eq!(snapshot(&mut control).tabs[0].zoomed_panes, ["c", "a"]);
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    let tab = &snapshot(&mut control).tabs[0];
    assert_eq!(tab.zoomed, None);
    assert!(tab.zoomed_panes.is_empty());
}

#[test]
fn focus_following_creates_join_zoom_and_the_set_survives_restart() {
    use crate::persistence::{state_file, stop, until_restored};

    let (mut daemon, mut control) = two_panes();
    expect(&mut control, zoom("b", true), proto::Outcome::Done);
    let mut foreground = beside("b", Side::Down);
    let Some(proto::placement::Where::Beside(split)) = foreground.r#where.as_mut() else {
        unreachable!();
    };
    split.join_zoom = true;
    make(&mut control, create("c", foreground.clone()));
    make(&mut control, create("background", beside("b", Side::Right)));
    assert_eq!(snapshot(&mut control).tabs[0].zoomed_panes, ["b", "c"]);
    expect(
        &mut control,
        pane(pane_request::Request::CreateCanvas(pane_request::CreateCanvas {
            pane: "notes".to_string(),
            placement: Some(foreground),
            document: Some(proto::CanvasDocument {
                kind: proto::CanvasKind::Markdown.into(),
                body: b"Notes".to_vec(),
                ..Default::default()
            }),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    let before = snapshot(&mut control);
    assert_eq!(before.tabs[0].zoomed_panes, ["b", "c", "notes"]);
    assert!(before.tabs[0].zoomed.is_none());

    stop(&mut daemon, &mut control);
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state_file(&daemon)).unwrap()).unwrap();
    assert_eq!(state["version"], 7);
    daemon.restart();
    let after = until_restored(&mut daemon.connect(), 5);
    assert_eq!(after.tabs, before.tabs);
}

#[test]
fn swapping_exchanges_two_panes_in_one_tab() {
    let (daemon, mut control) = two_panes();
    expect(&mut daemon.connect(), pane_color("b", Some("#12ab34")), proto::Outcome::Done);
    let asked = expect(&mut control, swap("a", "b"), proto::Outcome::Done);
    assert_eq!(names(&layout_events(asked)), ["tab_changed:t1"]);
    assert_eq!(tab_shape(&mut control, "t1"), "[b|a 0.50]");
    expect(&mut control, swap("a", "a"), proto::Outcome::AlreadySo);
    make(&mut control, create("c", in_new_tab("t2")));
    expect(&mut control, swap("a", "c"), proto::Outcome::Refused);
}

#[test]
fn moving_a_pane_beside_another_in_its_own_tab_announces_the_tab_once() {
    let (_daemon, mut control) = two_panes();
    let asked = expect(&mut control, moved("a", beside("b", Side::Down)), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t1"]);
    assert_eq!(tab_shape(&mut control, "t1"), "[b/a 0.50]");
    expect(&mut control, moved("a", beside("a", Side::Down)), proto::Outcome::Refused);
}

#[test]
fn a_split_with_a_tiny_retained_share_can_be_saved_and_restored() {
    use crate::persistence::{state_file, stop, until_restored};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("t1")));
    let placement = proto::Placement {
        r#where: Some(proto::placement::Where::Beside(proto::placement::Beside {
            floating: None,
            pane: "a".into(),
            side: Side::Left.into(),
            ratio: Some(1.0e-8),
            join_zoom: false,
        })),
    };
    make(&mut control, create("b", placement));
    let before = snapshot(&mut control);

    stop(&mut daemon, &mut control);
    assert!(state_file(&daemon).is_file(), "the daemon must save the split it accepted");
    daemon.restart();
    let after = until_restored(&mut daemon.connect(), 2);
    assert_eq!(after.tabs, before.tabs);
}

#[test]
fn reopening_the_first_pane_of_a_tiny_split_keeps_the_tab_saveable() {
    use crate::persistence::{state_file, stop, until_restored};
    use crate::reopen::{close, reopened};

    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("t1")));
    let placement = proto::Placement {
        r#where: Some(proto::placement::Where::Beside(proto::placement::Beside {
            floating: None,
            pane: "a".into(),
            side: Side::Right.into(),
            ratio: Some(1.0e-8),
            join_zoom: false,
        })),
    };
    make(&mut control, create("b", placement));
    close(&mut control, "a");
    reopened(&mut control, "a", "fresh");
    let before = snapshot(&mut control);
    let Some(proto::node::Node::Split(split)) = &before.tabs[0].root.as_ref().unwrap().node else {
        panic!("a should be back beside b");
    };
    assert!(0.0 < split.ratio && split.ratio < 1.0, "invalid ratio {}", split.ratio);

    stop(&mut daemon, &mut control);
    assert!(state_file(&daemon).is_file(), "the daemon must save the reopened split");
    daemon.restart();
    let after = until_restored(&mut daemon.connect(), 2);
    assert_eq!(after.tabs, before.tabs);
}

#[test]
fn moving_a_pane_out_announces_the_tab_it_left_and_then_where_it_went() {
    let (_daemon, mut control) = two_panes();
    let asked = expect(&mut control, moved("b", in_new_tab("t2")), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t1", "tab_opened:t2"]);
    assert_eq!(tab_shape(&mut control, "t1"), "a");
    assert_eq!(tab_shape(&mut control, "t2"), "b");

    // Moving the last pane out of a tab closes it.
    let asked = expect(&mut control, moved("a", beside("b", Side::Left)), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_closed:t1", "tab_changed:t2"]);
    assert_eq!(tab_shape(&mut control, "t2"), "[a|b 0.50]");
    expect(&mut control, moved("a", in_new_tab("t2")), proto::Outcome::Refused);
}

/// A hidden tab is an ordinary tab that says so: a pane moves into one and out again as into any
/// other, and the flag is the tab's from the moment it is made.
#[test]
fn a_pane_moves_into_a_hidden_tab_and_out_again() {
    let (_daemon, mut control) = two_panes();
    let hidden = |control: &mut Control, tab: &str| {
        snapshot(control).tabs.into_iter().find(|held| held.tab == tab).map(|held| held.hidden)
    };
    let asked = expect(&mut control, moved("b", in_new_hidden_tab("t2")), proto::Outcome::Done);
    let events = layout_events(asked);
    assert_eq!(names(&events), ["tab_changed:t1", "tab_opened:t2"]);
    let Some(proto::event::Event::TabOpened(opened)) = &events[1].event else {
        panic!("a move announced {:?}", names(&events));
    };
    assert!(opened.tab.as_ref().unwrap().hidden, "the tab is announced hidden");
    assert_eq!(hidden(&mut control, "t2"), Some(true));
    assert_eq!(hidden(&mut control, "t1"), Some(false));

    // A pane made beside a hidden one is in its hidden tab.
    make(&mut control, create("c", beside("b", Side::Down)));
    assert_eq!(tab_shape(&mut control, "t2"), "[b/c 0.50]");

    let asked = expect(&mut control, moved("b", in_new_tab("t3")), proto::Outcome::Done);
    assert_eq!(names(&layout_events(asked)), ["tab_changed:t2", "tab_opened:t3"]);
    assert_eq!(hidden(&mut control, "t3"), Some(false));
    expect(&mut control, moved("c", in_new_tab("t4")), proto::Outcome::Done);
    assert_eq!(hidden(&mut control, "t2"), None, "its last pane leaving closes a hidden tab");
}

fn show(tab_name: &str) -> proto::request::Service {
    tab(tab_request::Request::SetHidden(tab_request::SetHidden {
        tab: tab_name.to_string(),
        hidden: false,
        label: None,
    }))
}

/// A pane somebody hid comes back where it was hidden from when its hidden tab is shown, as
/// Reopen Pane puts a closed pane back: exactly there while the tab is unchanged, else beside a
/// pane it was beside, else at the tab's end. Its hidden tab closes rather than coming forward.
#[test]
fn a_hidden_pane_is_shown_back_where_it_was() {
    let (_daemon, mut control) = two_panes();
    make(&mut control, create("c", beside("b", Side::Down)));
    assert_eq!(tab_shape(&mut control, "t1"), "[a|[b/c 0.50] 0.50]");

    expect(&mut control, moved("b", in_new_hidden_tab("t2")), proto::Outcome::Done);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|c 0.50]");
    let asked = expect(&mut control, show("t2"), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_closed:t2", "tab_changed:t1"]);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|[b/c 0.50] 0.50]", "exactly where it was");

    // The tab rearranged meanwhile: beside a pane it was beside, or at the end.
    expect(&mut control, moved("b", in_new_hidden_tab("t3")), proto::Outcome::Done);
    expect(&mut control, swap("a", "c"), proto::Outcome::Done);
    make(&mut control, create("d", beside("a", Side::Down)));
    expect(&mut control, show("t3"), proto::Outcome::Done);
    let shape = tab_shape(&mut control, "t1");
    assert!(shape.contains('b'), "b is back in t1: {shape}");
    assert!(snapshot(&mut control).tabs.iter().all(|held| held.tab != "t3"));
}

/// With the tab it left gone, or more than it in its hidden tab, a hidden pane is shown in that
/// tab, whole, as before.
#[test]
fn a_hidden_pane_whose_place_has_gone_is_shown_in_its_own_tab() {
    let (_daemon, mut control) = two_panes();
    expect(&mut control, moved("b", in_new_hidden_tab("t2")), proto::Outcome::Done);
    expect(&mut control, moved("a", in_new_tab("t3")), proto::Outcome::Done);
    assert!(snapshot(&mut control).tabs.iter().all(|held| held.tab != "t1"), "t1 closed");
    let asked = expect(&mut control, show("t2"), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t2"]);
    assert_eq!(tab_shape(&mut control, "t2"), "b");

    make(&mut control, create("c", in_new_tab("t4")));
    make(&mut control, create("d", beside("c", Side::Right)));
    expect(&mut control, moved("d", in_new_hidden_tab("t5")), proto::Outcome::Done);
    make(&mut control, create("e", beside("d", Side::Down)));
    let asked = expect(&mut control, show("t5"), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t5"], "a tab of two is shown whole");
}

#[test]
fn a_pane_can_start_in_a_hidden_tab_and_quiet() {
    let daemon = daemon();
    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    let asked = expect(
        &mut control,
        create_request(pane_request::Create {
            quiet: true,
            ..create("a", in_new_hidden_tab("t1"))
        }),
        proto::Outcome::Done,
    );
    assert_eq!(names(&asked.events), ["pane_opened:a", "tab_opened:t1"]);
    let held = snapshot(&mut control);
    assert!(held.tabs[0].hidden);
    assert!(held.panes[0].quiet);
}

/// A parent's hidden helpers share one tab, named when the first of them makes it, and each one
/// joins it as a column as wide as the rest. Another parent's helpers get a tab of their own.
#[test]
fn a_parents_helpers_share_one_hidden_tab() {
    let (_daemon, mut control) = two_panes();
    let asked = make(&mut control, helper("h1", "a", among_helpers("t2", "a's helpers")));
    // Only what the request is about: the parent's own shell reports its title and directory
    // when it reaches its first prompt, which on a loaded machine is while this is answered.
    let about: Vec<String> = names(&asked.events)
        .into_iter()
        .filter(|name| name.ends_with(":h1") || name.ends_with(":t2"))
        .collect();
    assert_eq!(about, ["pane_opened:h1", "tab_opened:t2"]);
    make(&mut control, helper("h2", "a", among_helpers("t3", "a's helpers")));
    make(&mut control, helper("h3", "a", among_helpers("t4", "a's helpers")));
    assert_eq!(tab_shape(&mut control, "t2"), "[[h1|h2 0.50]|h3 0.67]");
    make(&mut control, helper("g1", "b", among_helpers("t5", "b's helpers")));

    let held = snapshot(&mut control);
    let tabs: Vec<(&str, bool, Option<&str>)> = held
        .tabs
        .iter()
        .map(|tab| {
            let label = tab.label.as_ref().and_then(|label| label.text.as_deref());
            (tab.tab.as_str(), tab.hidden, label)
        })
        .collect();
    assert_eq!(
        tabs,
        [("t1", false, None), ("t2", true, Some("a's helpers")), ("t5", true, Some("b's helpers"))],
        "one hidden tab per parent, and no tab for a name that went unused"
    );
    let parent = |pane: &str| {
        held.panes.iter().find(|held| held.pane == pane).and_then(|held| held.parent.clone())
    };
    assert_eq!(parent("h2").as_deref(), Some("a"));
    assert_eq!(parent("g1").as_deref(), Some("b"));
    assert_eq!(parent("a"), None, "a pane nobody made as a helper has no parent");

    // A helper split beside its parent is still a helper, and its tab is the parent's.
    make(&mut control, helper("h4", "a", beside("a", Side::Down)));
    assert_eq!(parent_of(&mut control, "h4").as_deref(), Some("a"));
    assert_eq!(tab_shape(&mut control, "t1"), "[[a/h4 0.50]|b 0.50]");
    // Helpers of helpers, and a parent on another machine, are recorded as asked.
    make(&mut control, helper("h5", "p2c6txyt94", among_helpers("t6", "far's helpers")));
    assert_eq!(parent_of(&mut control, "h5").as_deref(), Some("p2c6txyt94"));
}

/// A hidden tab is brought back whole, its panes arranged as they were, and hidden again: what
/// showing and hiding a parent's helpers asks of the daemon. A name sent with it is taken in the
/// same change, unless the tab was renamed since.
#[test]
fn a_hidden_tab_is_shown_and_hidden_again_whole() {
    let (_daemon, mut control) = two_panes();
    make(&mut control, helper("h1", "a", among_helpers("t2", "a's helpers")));
    make(&mut control, helper("h2", "a", among_helpers("t3", "a's helpers")));
    let set = |hidden: bool, text: Option<&str>, generation: u64| {
        tab(tab_request::Request::SetHidden(tab_request::SetHidden {
            tab: "t2".to_string(),
            hidden,
            label: text.map(|text| proto::Label { text: Some(text.to_string()), generation }),
        }))
    };
    let held = |control: &mut Control| {
        let held = snapshot(control);
        let tab = held.tabs.into_iter().find(|tab| tab.tab == "t2").expect("t2 is still held");
        (tab.hidden, tab.label.and_then(|label| label.text))
    };

    let asked = expect(&mut control, set(false, Some("A's helpers"), 1), proto::Outcome::Done);
    assert_eq!(names(&layout_events(asked)), ["tab_changed:t2"]);
    assert_eq!(held(&mut control), (false, Some("A's helpers".to_string())));
    assert_eq!(tab_shape(&mut control, "t2"), "[h1|h2 0.50]", "arranged as it was");
    expect(&mut control, set(false, None, 0), proto::Outcome::AlreadySo);

    expect(&mut control, set(true, None, 0), proto::Outcome::Done);
    assert_eq!(held(&mut control), (true, Some("A's helpers".to_string())));

    let rename = tab_request::Rename {
        tab: "t2".to_string(),
        label: Some(proto::Label { text: Some("mine".to_string()), generation: 3 }),
    };
    expect(&mut control, tab(tab_request::Request::Rename(rename)), proto::Outcome::Done);
    expect(&mut control, set(false, Some("B's helpers"), 1), proto::Outcome::Done);
    assert_eq!(held(&mut control), (false, Some("mine".to_string())), "a person's name stays");
}

/// A helper made while its parent's helpers are on screen joins them there, rather than starting
/// a hidden tab of its own.
#[test]
fn a_helper_made_while_its_parents_helpers_are_shown_joins_them() {
    let (_daemon, mut control) = two_panes();
    make(&mut control, helper("h1", "a", among_helpers("t2", "a's helpers")));
    let show = tab_request::SetHidden { tab: "t2".to_string(), hidden: false, label: None };
    expect(&mut control, tab(tab_request::Request::SetHidden(show)), proto::Outcome::Done);

    make(&mut control, helper("h2", "a", among_helpers("t3", "a's helpers")));
    let held = snapshot(&mut control);
    assert!(held.tabs.iter().all(|tab| tab.tab != "t3"), "no tab of its own");
    assert!(held.tabs.iter().any(|tab| tab.tab == "t2" && !tab.hidden), "still on screen");
    assert_eq!(tab_shape(&mut control, "t2"), "[h1|h2 0.50]");
}

/// A helper shown alone, in a tab of its own as showing one pane makes it, takes no new helper:
/// that tab is the person's, and the next helper goes into a hidden tab.
#[test]
fn a_helper_shown_alone_takes_no_new_helper() {
    let (_daemon, mut control) = two_panes();
    make(&mut control, helper("h1", "a", among_helpers("t2", "a's helpers")));
    expect(&mut control, moved("h1", in_new_tab("t5")), proto::Outcome::Done);

    make(&mut control, helper("h2", "a", among_helpers("t3", "a's helpers")));
    assert_eq!(tab_shape(&mut control, "t5"), "h1");
    let held = snapshot(&mut control);
    assert!(held.tabs.iter().any(|tab| tab.tab == "t3" && tab.hidden), "{:?}", held.tabs);
    assert_eq!(tab_shape(&mut control, "t3"), "h2");
}

/// Where a helper goes is decided as it is placed, after its shell has started, so helpers made
/// at the same moment on different connections still end up in one tab.
#[test]
fn helpers_made_at_once_still_share_one_tab() {
    let (daemon, mut control) = two_panes();
    std::thread::scope(|scope| {
        for (name, tab) in [("h1", "t2"), ("h2", "t3"), ("h3", "t4")] {
            let daemon = &daemon;
            scope.spawn(move || {
                let mut control = daemon.connect();
                make(&mut control, helper(name, "a", among_helpers(tab, "a's helpers")));
            });
        }
    });
    let hidden: Vec<String> = snapshot(&mut control)
        .tabs
        .into_iter()
        .filter(|tab| tab.hidden)
        .map(|tab| tab.tab)
        .collect();
    assert_eq!(hidden.len(), 1, "one tab of helpers: {hidden:?}");
}

fn parent_of(control: &mut Control, pane: &str) -> Option<String> {
    snapshot(control).panes.into_iter().find(|held| held.pane == pane).and_then(|held| held.parent)
}

#[test]
fn a_helper_needs_a_parent_other_than_itself_and_only_a_create_places_one() {
    let (_daemon, mut control) = two_panes();
    let refused = |control: &mut Control, create: pane_request::Create, why: &str| {
        let asked = expect(control, create_request(create), proto::Outcome::Refused);
        assert!(asked.answer.reason.contains(why), "{}", asked.answer.reason);
    };
    refused(&mut control, create("c", among_helpers("t2", "x")), "needs a parent");
    refused(&mut control, helper("c", "c", among_helpers("t2", "x")), "its own helper");
    refused(&mut control, helper("c", "a b", among_helpers("t2", "x")), "parent");
    refused(&mut control, helper("c", "a", among_helpers("t1", "x")), "already on this daemon");
    let asked = expect(&mut control, moved("b", among_helpers("t2", "x")), proto::Outcome::Refused);
    assert!(asked.answer.reason.contains("only a pane being made"), "{}", asked.answer.reason);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|b 0.50]", "nothing moved");
}

fn quiet(name: &str, quiet: bool) -> proto::request::Service {
    pane(pane_request::Request::Quiet(pane_request::Quiet { pane: name.to_string(), quiet }))
}

#[test]
fn making_a_pane_quiet_announces_its_record() {
    let (daemon, mut control) = two_panes();
    expect(&mut daemon.connect(), pane_color("b", Some("#12ab34")), proto::Outcome::Done);
    let asked = expect(&mut control, quiet("a", true), proto::Outcome::Done);
    assert!(
        asked.events.iter().any(|event| matches!(
            &event.event,
            Some(proto::event::Event::PaneChanged(changed))
                if changed.pane.as_ref().is_some_and(|pane| pane.pane == "a" && pane.quiet)
        )),
        "quieting a did not announce it as quiet: {:?}",
        asked.events
    );
    expect(&mut control, quiet("a", true), proto::Outcome::AlreadySo);
    expect(&mut control, quiet("b", false), proto::Outcome::AlreadySo);
    expect(&mut control, quiet("a", false), proto::Outcome::Done);
    assert!(snapshot(&mut control).panes.iter().all(|record| !record.quiet));
    expect(&mut control, quiet("z", true), proto::Outcome::NotThere);
}

#[test]
fn a_ratio_is_set_by_the_path_to_its_split() {
    let (_daemon, mut control) = two_panes();
    let set = |ratio: f32| {
        tab(tab_request::Request::SetSplitRatio(tab_request::SetSplitRatio {
            tab: "t1".to_string(),
            path: Vec::new(),
            ratio,
        }))
    };
    let asked = expect(&mut control, set(0.25), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t1"]);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|b 0.25]");
    expect(&mut control, set(0.25), proto::Outcome::AlreadySo);
    expect(&mut control, set(1.5), proto::Outcome::Refused);
    let deeper = tab(tab_request::Request::SetSplitRatio(tab_request::SetSplitRatio {
        tab: "t1".to_string(),
        path: vec![proto::Branch::First.into()],
        ratio: 0.5,
    }));
    expect(&mut control, deeper, proto::Outcome::Refused);
}

#[test]
fn resizing_moves_the_nearest_divider_and_says_when_it_can_go_no_further() {
    let (_daemon, mut control) = two_panes();
    expect(&mut control, resize("b", Side::Left, Some(0.2)), proto::Outcome::Done);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|b 0.30]");
    expect(&mut control, resize("a", Side::Left, Some(0.5)), proto::Outcome::Done);
    assert_eq!(tab_shape(&mut control, "t1"), "[a|b 0.10]");
    expect(&mut control, resize("a", Side::Left, None), proto::Outcome::AlreadySo);
    expect(&mut control, resize("a", Side::Up, None), proto::Outcome::Refused);
}

#[test]
fn renaming_a_pane_announces_its_record() {
    let (_daemon, mut control) = two_panes();
    let rename = |label: Option<&str>| {
        pane(pane_request::Request::Rename(pane_request::Rename {
            pane: "a".to_string(),
            name: label.map(str::to_string),
        }))
    };
    let asked = expect(&mut control, rename(Some("🔥 spike")), proto::Outcome::Done);
    let Some(proto::event::Event::PaneChanged(changed)) = &asked.events[0].event else {
        panic!("a rename announced {:?}", names(&asked.events));
    };
    assert_eq!(changed.pane.as_ref().unwrap().name.as_deref(), Some("🔥 spike"));
    expect(&mut control, rename(Some("🔥 spike")), proto::Outcome::AlreadySo);
    expect(&mut control, rename(None), proto::Outcome::Done);
    assert_eq!(snapshot(&mut control).panes[0].name, None);
}

/// A name somebody gave a pane and the title its program set are two things, and setting either
/// leaves the other as it was.
#[test]
fn a_panes_name_and_its_programs_title_are_kept_apart() {
    let (daemon, mut control) = two_panes();
    let mut input = Input::connect(daemon.socket_path());
    let mut set_title = |title: &str| {
        let text = format!("printf '\\033]2;{title}\\007'");
        input.send("a", Event::Send(input_event::Send { text, enter: true, ..Default::default() }));
    };
    let record = |control: &mut Control| {
        snapshot(control).panes.into_iter().find(|record| record.pane == "a").unwrap()
    };

    set_title("first working build");
    until_some("a's title", || (record(&mut control).title == "first working build").then_some(()));
    let name = "🤖 A";
    let rename = pane_request::Rename { pane: "a".to_string(), name: Some(name.to_string()) };
    let asked =
        expect(&mut control, pane(pane_request::Request::Rename(rename)), proto::Outcome::Done);
    let renamed = asked
        .events
        .iter()
        .filter_map(|event| match &event.event {
            Some(proto::event::Event::PaneChanged(changed)) => changed.pane.as_ref(),
            _ => None,
        })
        .find(|pane| pane.pane == "a" && pane.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("the rename of a to {name:?} announced {:?}", asked.events));
    assert_eq!(renamed.title, "first working build");

    set_title("second");
    until_some("a's new title beside its name", || {
        let now = record(&mut control);
        (now.title == "second" && now.name.as_deref() == Some(name)).then_some(())
    });
}

#[test]
fn a_tab_name_older_than_the_one_recorded_is_refused() {
    let (_daemon, mut control) = two_panes();
    let asked = expect(&mut control, rename_tab("t1", Some("work"), 2), proto::Outcome::Done);
    assert_eq!(names(&asked.events), ["tab_changed:t1"]);
    expect(&mut control, rename_tab("t1", Some("work"), 2), proto::Outcome::AlreadySo);
    let stale = expect(&mut control, rename_tab("t1", Some("old"), 1), proto::Outcome::Refused);
    assert!(stale.answer.reason.contains("generation 2"), "{}", stale.answer.reason);
    expect(&mut control, rename_tab("t1", None, 3), proto::Outcome::Done);
    let label = snapshot(&mut control).tabs[0].label.clone().unwrap();
    assert_eq!(label, proto::Label { text: None, generation: 3 });
    expect(&mut control, rename_tab("missing", Some("x"), 9), proto::Outcome::NotThere);
}

#[test]
fn colors_announce_their_records_and_tab_clears_outrank_older_sets() {
    let (_daemon, mut control) = two_panes();
    let asked = expect(&mut control, pane_color("a", Some("#A1B2C3")), proto::Outcome::Done);
    let Some(proto::event::Event::PaneChanged(changed)) = &asked.events[0].event else {
        panic!("the pane color announced {:?}", names(&asked.events));
    };
    assert_eq!(changed.pane.as_ref().unwrap().color.as_deref(), Some("#a1b2c3"));
    expect(&mut control, pane_color("a", Some("orange")), proto::Outcome::Refused);
    expect(&mut control, pane_color("a", Some("#a1b2c3")), proto::Outcome::AlreadySo);
    expect(&mut control, pane_color("a", None), proto::Outcome::Done);

    let asked = expect(&mut control, tab_color("t1", Some("red"), 1), proto::Outcome::Done);
    let Some(proto::event::Event::TabChanged(changed)) = &asked.events[0].event else {
        panic!("the tab color announced {:?}", names(&asked.events));
    };
    assert_eq!(changed.tab.as_ref().unwrap().color.as_ref().unwrap().value.as_deref(), Some("red"));
    expect(&mut control, rename_tab("t1", Some("work"), 8), proto::Outcome::Done);
    let named = &snapshot(&mut control).tabs[0];
    assert_eq!(named.color.as_ref().unwrap().generation, 1);
    expect(&mut control, tab_color("t1", Some("blue"), 1), proto::Outcome::Refused);
    expect(&mut control, tab_color("t1", None, 2), proto::Outcome::Done);
    expect(&mut control, tab_color("t1", Some("cyan"), 1), proto::Outcome::Refused);
    let held = snapshot(&mut control);
    assert_eq!(held.tabs[0].color, Some(proto::TabColor { generation: 2, value: None }));
    assert_eq!(held.tabs[0].label.as_ref().unwrap().text.as_deref(), Some("work"));
    assert!(held.panes.iter().all(|pane| pane.color.is_none()));
}
