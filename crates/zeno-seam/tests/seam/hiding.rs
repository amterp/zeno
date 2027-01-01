//! Hiding a pane and making one quiet, through the seam, against a real daemon.
//!
//! Both are the daemon's facts - a tab made hidden, a pane flagged quiet - and everything a window
//! does about them is decided on this side: which window holds a hidden tab (none), what the
//! roster lists it under, where a pane brought back lands, and what a quiet pane may ask. So this
//! sends what a shell or the CLI sends and reads what a shell renders.

use std::sync::Mutex;
use std::time::Duration;

use prost::Message;
use zeno::proto::{
    AttentionChanged, Banner, BannersChanged, ClosePane, DismissBanner, Event, FocusHistory,
    FocusPane, FocusRosterRelative, HideHelpers, HidePane, HideTab, OmniBarAction, OmniBarItem,
    OpenWindow, QuietPane, ReadKeyboardMoves, ReadWindow, RenamePane, RenameTab, Request, Response,
    RosterChanged, SearchOmniBar, SetHelpersOpen, ShowHelpers, ShowPane, SplitPane, Startup, event,
    omni_bar_item, request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto::{Side, input_event};
use zeno_harness::requests::{
    among_helpers, beside, create, helper, in_new_tab, make, snapshot, until_text,
};
use zeno_harness::{Daemon, Input, until, until_some};

/// Hiding takes a pane out of the window and into the hidden list, held by its daemon; showing
/// brings it back where it was, beside the pane it left, with the keyboard on it.
#[test]
fn a_hidden_pane_leaves_the_window_and_comes_back_where_it_was() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let keyboard_was = keyboard();

    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: "p2".to_string(),
        ..HidePane::default()
    })));
    until(
        "p2 to leave the window for the hidden list",
        || rows() == ["p1"] && hidden() == ["p2"],
        || format!("the window lists {:?} and hides {:?}", rows(), hidden()),
    );
    let mut control = daemon.connect();
    let held = snapshot(&mut control);
    let tab = held.tabs.iter().find(|tab| tab_holds(tab, "p2")).expect("p2 is in a tab");
    assert!(tab.hidden, "the daemon does not hold p2's tab as hidden: {tab:?}");
    assert_eq!(keyboard(), keyboard_was, "hiding another pane moved the keyboard");

    // Hiding it again changes nothing, and says so as a success.
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: "p2".to_string(),
        ..HidePane::default()
    })));

    assert_ok(&answer(request::Payload::ShowPane(ShowPane {
        pane_id: "p2".to_string(),
        take_focus: true,
        ..ShowPane::default()
    })));
    until(
        "p2 to come back beside p1, with the keyboard",
        || {
            hidden().is_empty()
                && tabs() == 1
                && rows_in_tab_of("p2") == ["p1", "p2"]
                && keyboard().as_deref() == Some("p2")
        },
        || {
            format!(
                "the window lists {:?} in {} tabs, hides {:?}, and has the keyboard on {:?}",
                rows(),
                tabs(),
                hidden(),
                keyboard()
            )
        },
    );
}

/// The omni bar finds a hidden pane, listed after the window's own, and picking it brings it
/// back with the keyboard on it, as a click on its hidden row does. It offers only the actions
/// that mean something from it, whatever the shell sent.
#[test]
fn the_omni_bar_finds_a_hidden_pane_and_offers_only_its_own_actions() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: "p2".to_string(),
        ..HidePane::default()
    })));
    until("p2 to be hidden", || hidden() == ["p2"], || format!("hidden: {:?}", hidden()));

    let everything = omni_bar("", &[]);
    assert_eq!(panes_found(&everything), ["p1", "p2"], "hidden panes come after shown ones");
    let Some(omni_bar_item::Item::Pane(p2)) = &everything[1].item else { unreachable!() };
    assert_eq!(p2.place, "hidden");
    assert!(!p2.callsign.is_empty(), "the daemon gave p2 no callsign");

    let found = omni_bar(&p2.callsign, &[]);
    assert_eq!(panes_found(&found).first().map(String::as_str), Some("p2"));

    let actions = omni_bar(
        ">",
        &[
            ("core.split_right", "Split Right"),
            ("core.split_right@local", "Split Right on local"),
            ("core.send_message", "Send"),
            ("core.numbered_chord_1", "1"),
            ("core.omni_bar", "Omni Bar"),
            ("core.no_such_action", "Nothing"),
        ],
    );
    let names: Vec<_> = actions
        .iter()
        .filter_map(|item| match &item.item {
            Some(omni_bar_item::Item::Action(name)) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["core.split_right"]);
    assert!(panes_found(&actions).is_empty(), "a > search listed a pane: {actions:?}");

    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: p2.daemon_id.clone(),
        pane_id: p2.pane_id.clone(),
        without_waiting: false,
    })));
    until(
        "picking p2 to bring it back with the keyboard",
        || hidden().is_empty() && keyboard().as_deref() == Some("p2"),
        || format!("hidden: {:?}, keyboard: {:?}", hidden(), keyboard()),
    );
}

/// Hiding a tab takes every pane in it out of the window without taking the tab apart: its
/// daemon holds the same tab as hidden, and showing one of its panes brings the tab back whole,
/// splits included.
#[test]
fn a_hidden_tab_keeps_its_panes_together_and_comes_back_whole() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    make(&mut control, create("p3", beside("p2", Side::Right)));
    open_window(&daemon);
    until("both tabs to be listed", || tabs() == 2, || format!("rows: {:?}", rows()));
    let tab = roster()
        .tabs
        .iter()
        .find(|tab| tab.panes.iter().any(|pane| pane.pane_id == "p2"))
        .map(|tab| tab.tab_id.clone())
        .expect("p2's tab is listed");

    let hide = || {
        assert_ok(&answer(request::Payload::HideTab(HideTab { tab_id: tab.clone() })));
    };
    hide();
    until(
        "p2 and p3 to leave the window for the hidden list",
        || rows() == ["p1"] && hidden() == ["p2", "p3"],
        || format!("the window lists {:?} and hides {:?}", rows(), hidden()),
    );
    let held = snapshot(&mut control);
    let part = held.tabs.iter().find(|held| tab_holds(held, "p2")).expect("p2 is in a tab");
    assert!(part.hidden, "the daemon does not hold p2's tab as hidden: {part:?}");
    assert!(tab_holds(part, "p3"), "hiding the tab took it apart: {part:?}");

    // Hiding it again changes nothing, and says so as a success.
    hide();

    assert_ok(&answer(request::Payload::ShowPane(ShowPane {
        pane_id: "p3".to_string(),
        ..ShowPane::default()
    })));
    until(
        "the tab to come back whole",
        || hidden().is_empty() && tabs() == 2 && rows_in_tab_of("p3") == ["p2", "p3"],
        || format!("the window lists {:?} in {} tabs, hides {:?}", rows(), tabs(), hidden()),
    );
}

/// A hidden pane keeps its callsign, and is brought back by it: nothing shows its id while it is
/// hidden except the list, and the callsign is the name that list leads with.
#[test]
fn a_hidden_pane_is_shown_by_its_callsign() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let word = snapshot(&mut daemon.connect())
        .panes
        .into_iter()
        .find(|pane| pane.pane == "p2")
        .and_then(|pane| pane.callsign)
        .expect("p2 was drawn a callsign");
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: word.clone(),
        ..HidePane::default()
    })));
    until("p2 to be hidden", || hidden() == ["p2"], || format!("hidden: {:?}", hidden()));

    assert_ok(&answer(request::Payload::ShowPane(ShowPane {
        pane_id: word,
        take_focus: true,
        ..ShowPane::default()
    })));
    until(
        "p2 to be back, with the keyboard",
        || hidden().is_empty() && keyboard().as_deref() == Some("p2"),
        || format!("hidden: {:?}, keyboard on {:?}", hidden(), keyboard()),
    );
}

/// Going to a hidden pane - a banner, the chord to whatever asks, a click on its row - brings it
/// back first, since nothing can show it where it is.
#[test]
fn focusing_a_hidden_pane_brings_it_back() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: "p2".to_string(),
        ..HidePane::default()
    })));
    until("p2 to be hidden", || hidden() == ["p2"], || format!("hidden: {:?}", hidden()));

    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".to_string(),
        ..FocusPane::default()
    })));
    until(
        "p2 to be back, with the keyboard",
        || hidden().is_empty() && keyboard().as_deref() == Some("p2"),
        || format!("hidden: {:?}, keyboard on {:?}", hidden(), keyboard()),
    );
}

/// Hiding the only pane a window shows leaves it a fresh tab rather than a blank window - even
/// in a window whose machine already gave it its first tab, which closing a last pane would not
/// ask again.
#[test]
fn hiding_a_windows_last_pane_opens_a_fresh_tab() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    open_window(&daemon);
    let first = keyboard().expect("an empty machine's window opened onto a tab of its own");

    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: first.clone(),
        ..HidePane::default()
    })));
    until(
        "the window to open a fresh tab beside the hidden pane",
        || {
            hidden() == [first.as_str()]
                && tabs() == 1
                && keyboard().is_some_and(|pane| pane != first)
                && rows().len() == 1
        },
        || {
            format!(
                "the window lists {:?} in {} tabs, hides {:?}, and has the keyboard on {:?}",
                rows(),
                tabs(),
                hidden(),
                keyboard()
            )
        },
    );
}

/// Back steps over a pane hidden since the keyboard left it, rather than failing on it or bringing
/// it back: hiding it said not to show it, and back is only a way around the window.
#[test]
fn back_steps_over_a_pane_hidden_since() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let start = keyboard().expect("the window opened onto a pane");
    let other = if start == "p1" { "p2" } else { "p1" };
    for pane in [other, start.as_str()] {
        assert_ok(&answer(request::Payload::FocusPane(FocusPane {
            pane_id: pane.to_string(),
            ..FocusPane::default()
        })));
        until(
            "the keyboard to move",
            || keyboard().as_deref() == Some(pane),
            || format!("the keyboard is on {:?}", keyboard()),
        );
    }
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: other.to_string(),
        ..HidePane::default()
    })));
    until("the pane to be hidden", || hidden() == [other], || format!("hidden: {:?}", hidden()));

    match answer(request::Payload::FocusHistory(FocusHistory { forward: false })).payload {
        Some(response::Payload::Went(went)) => {
            assert_eq!(went.pane_id, start, "back did not step over the hidden pane");
        }
        other => panic!("going back answered {other:?}"),
    }
    assert_eq!(hidden(), [other], "going back brought the hidden pane back");
}

/// A pane made hidden and quiet from the start is the headless agent: no window takes its tab,
/// the hidden list says it is quiet, and it closes by name though nothing shows it.
#[test]
fn a_pane_made_hidden_is_taken_by_no_window_and_closes_by_name() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let made = match answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1".to_string(),
        side: "right".to_string(),
        hidden: true,
        quiet: true,
        ..SplitPane::default()
    }))
    .payload
    {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("making a hidden pane answered {other:?}"),
    };
    until(
        "the new pane to be listed hidden and quiet",
        || hidden() == [made.clone()] && quiet_hidden() == [made.clone()],
        || format!("hidden: {:?}, quiet among them: {:?}", hidden(), quiet_hidden()),
    );
    assert_eq!(rows(), ["p1", "p2"], "the window's own tabs changed");

    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: made.clone(),
        ..ClosePane::default()
    })));
    until("the hidden pane to close", || hidden().is_empty(), || format!("{:?}", hidden()));

    // Hidden and taking the keyboard is a contradiction, and is refused rather than half-done.
    let refused = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1".to_string(),
        side: "right".to_string(),
        hidden: true,
        take_focus: true,
        ..SplitPane::default()
    }));
    assert!(
        matches!(refused.payload, Some(response::Payload::Failure(_))),
        "a hidden pane taking the keyboard answered {refused:?}"
    );
}

/// A pane's hidden helpers share one hidden tab, named for it by the name it goes by, and a helper
/// shown beside it is split there as any pane is. Every row says whose helper it is, by its
/// parent's id though the request named the parent by its callsign.
#[test]
fn a_panes_helpers_share_a_hidden_tab_named_for_it() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let word = snapshot(&mut daemon.connect())
        .panes
        .into_iter()
        .find(|pane| pane.pane == "p1")
        .and_then(|pane| pane.callsign)
        .expect("p1 was drawn a callsign");
    let helper = |hidden: bool| {
        let made = answer(request::Payload::SplitPane(SplitPane {
            pane_id: "p1".to_string(),
            side: "down".to_string(),
            hidden,
            parent: word.clone(),
            ..SplitPane::default()
        }));
        match made.payload {
            Some(response::Payload::Made(made)) => made.pane_id,
            other => panic!("making a helper answered {other:?}"),
        }
    };
    let (first, second) = (helper(true), helper(true));
    until(
        "both helpers to be listed hidden, in one tab",
        || roster().hidden.len() == 1 && hidden() == [first.clone(), second.clone()],
        || format!("hidden: {:?}", roster().hidden),
    );
    let shared = &roster().hidden[0];
    assert_eq!(shared.label, format!("{word}'s helpers"));
    assert!(shared.panes.iter().all(|pane| pane.parent == "p1"), "{shared:?}");

    let shown = helper(false);
    until(
        "the shown helper to be split beside its parent",
        || rows() == ["p1", shown.as_str(), "p2"],
        || format!("the window lists {:?}", rows()),
    );
    let parents: Vec<String> =
        roster().tabs.iter().flat_map(|tab| &tab.panes).map(|pane| pane.parent.clone()).collect();
    assert_eq!(parents, ["", "p1", ""], "only the helper has a parent");

    let refused = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1".to_string(),
        side: "right".to_string(),
        parent: "p9nobody".to_string(),
        ..SplitPane::default()
    }));
    match refused.payload {
        Some(response::Payload::Failure(failure)) => {
            assert!(failure.reason.contains("p9nobody"), "{}", failure.reason);
        }
        other => panic!("a helper of a pane nobody holds answered {other:?}"),
    }
}

/// A parent's hidden helpers are listed under it, come forward together into one tab after the
/// parent's, arranged as they were and named after the parent as it is called now, and go
/// back together. A tab somebody renamed keeps its name, and one holding a pane that is not a
/// helper stays on screen.
#[test]
fn a_parents_helpers_come_forward_together_and_go_back() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let helper = |pane: &str, parent: &str| {
        let made = answer(request::Payload::SplitPane(SplitPane {
            pane_id: pane.to_string(),
            side: "right".to_string(),
            hidden: !parent.is_empty(),
            parent: parent.to_string(),
            ..SplitPane::default()
        }));
        match made.payload {
            Some(response::Payload::Made(made)) => made.pane_id,
            other => panic!("making a pane answered {other:?}"),
        }
    };
    let (first, second) = (helper("p1", "p1"), helper("p1", "p1"));
    until(
        "both helpers to be listed under p1",
        || {
            hidden() == [first.clone(), second.clone()]
                && roster().hidden[0].panes.iter().all(|pane| pane.under == "p1")
        },
        || format!("hidden: {:?}", roster().hidden),
    );
    assert_ok(&answer(request::Payload::RenamePane(RenamePane {
        pane_id: "p1".to_string(),
        name: "integrator".to_string(),
        ..RenamePane::default()
    })));
    let show = || {
        answer(request::Payload::ShowHelpers(ShowHelpers {
            pane_id: "integrator".to_string(),
            ..ShowHelpers::default()
        }))
    };
    let hide = || {
        answer(request::Payload::HideHelpers(HideHelpers {
            pane_id: "p1".to_string(),
            ..HideHelpers::default()
        }))
    };
    let last_tab = || roster().tabs.last().cloned().unwrap_or_default();

    assert_ok(&show());
    until(
        "the helpers to come forward as one tab after the window's others",
        || {
            hidden().is_empty()
                && tabs() == 2
                && rows_in_tab_of(&first) == [first.clone(), second.clone()]
                && last_tab().label == "integrator's helpers"
        },
        || format!("tabs: {:?}, hidden: {:?}", roster().tabs, hidden()),
    );
    assert_eq!(rows()[..2], ["p1".to_string(), "p2".to_string()], "the window's own tab first");

    assert_ok(&hide());
    until(
        "the helpers to go back together",
        || tabs() == 1 && hidden() == [first.clone(), second.clone()],
        || format!("tabs: {:?}, hidden: {:?}", roster().tabs, hidden()),
    );
    assert_ok(&hide());

    // A tab somebody renamed keeps the name they gave it.
    assert_ok(&show());
    until("the helpers to come forward again", || tabs() == 2, || format!("{:?}", roster().tabs));
    assert_ok(&answer(request::Payload::RenameTab(RenameTab {
        tab_id: last_tab().tab_id,
        name: "mine".to_string(),
        ..RenameTab::default()
    })));
    until("the rename to land", || last_tab().label == "mine", || format!("{:?}", last_tab()));
    assert_ok(&hide());
    until("the helpers to go back", || tabs() == 1, || format!("{:?}", roster().tabs));
    assert_ok(&show());
    until("the helpers to come forward named as they were", || tabs() == 2, String::new);
    assert_eq!(last_tab().label, "mine");

    // With a pane in it that is nobody's helper, the tab is somebody's own, and stays.
    let own = helper(&first, "");
    until(
        "the pane to join the helpers' tab",
        || rows_in_tab_of(&own).len() == 3,
        || format!("{:?}", roster().tabs),
    );
    assert_ok(&hide());
    assert_eq!(tabs(), 2, "a tab holding a pane that is not a helper was hidden");
    assert!(last_tab().panes.iter().all(|pane| pane.under.is_empty()));

    let refused = answer(request::Payload::ShowHelpers(ShowHelpers {
        pane_id: "p2".to_string(),
        ..ShowHelpers::default()
    }));
    match refused.payload {
        Some(response::Payload::Failure(failure)) => {
            assert!(
                failure.reason.starts_with("no machine this window follows holds a helper of p2"),
                "{}",
                failure.reason
            );
        }
        other => panic!("showing the helpers of a pane with none answered {other:?}"),
    }
}

/// Going to one hidden helper - a click on its row, the chord, a banner - brings back the tab its
/// parent's helpers share, whole and as arranged, just after the parent's tab rather than below
/// every other tab, with the keyboard on the helper asked for. No helper leaves that tab. Showing
/// one without the keyboard, and Show Helpers, put the tab in the same place.
#[test]
fn going_to_a_hidden_helper_brings_its_helpers_tab_back_whole_beside_its_parent() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    let mut control = daemon.connect();
    make(&mut control, create("p3", in_new_tab("t2")));
    open_window(&daemon);
    until("both tabs to be listed", || tabs() == 2, || format!("{:?}", roster().tabs));
    let helper = || {
        let made = answer(request::Payload::SplitPane(SplitPane {
            pane_id: "p1".to_string(),
            side: "right".to_string(),
            hidden: true,
            parent: "p1".to_string(),
            ..SplitPane::default()
        }));
        match made.payload {
            Some(response::Payload::Made(made)) => made.pane_id,
            other => panic!("making a helper answered {other:?}"),
        }
    };
    let (_, second, third) = (helper(), helper(), helper());
    until(
        "the helpers to be hidden in one tab",
        || roster().hidden.len() == 1 && hidden().len() == 3,
        || format!("hidden: {:?}", roster().hidden),
    );
    let helpers = hidden();
    let before = roster();
    let chords_before = ordinary_chords(&before);
    let order: Vec<_> = before.hidden[0].panes.iter().map(|pane| pane.helper_order).collect();
    assert_eq!(order, [1, 2, 3]);
    let check_helpers_in_roster = || {
        let shown = roster();
        assert_eq!(ordinary_chords(&shown), chords_before);
        let helpers_tab = &shown.tabs[1];
        assert!(helpers_tab.nested_helpers);
        assert!(helpers_tab.panes.iter().map(|pane| pane.helper_order).eq(order.iter().copied()));
        assert!(helpers_tab.panes.iter().all(|pane| pane.under == "p1"), "{helpers_tab:?}");
        assert!(helpers_tab.panes.iter().all(|pane| pane.tab_press == 0 && pane.pane_press == 0));
    };
    let beside_the_parent = || {
        let listed: Vec<Vec<String>> = roster()
            .tabs
            .iter()
            .map(|tab| tab.panes.iter().map(|pane| pane.pane_id.clone()).collect())
            .collect();
        listed
            == [vec!["p1".to_string(), "p2".to_string()], helpers.clone(), vec!["p3".to_string()]]
    };

    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: second.clone(),
        ..FocusPane::default()
    })));
    until(
        "the helpers' tab to come back whole after the parent's, with the keyboard on the helper",
        || hidden().is_empty() && beside_the_parent() && keyboard().as_deref() == Some(&*second),
        || {
            format!(
                "tabs: {:?}, hidden: {:?}, keyboard on {:?}",
                roster().tabs,
                hidden(),
                keyboard()
            )
        },
    );
    check_helpers_in_roster();

    let hide = || {
        assert_ok(&answer(request::Payload::HideHelpers(HideHelpers {
            pane_id: "p1".to_string(),
            ..HideHelpers::default()
        })));
        until("the helpers to go back", || hidden() == helpers, || format!("{:?}", roster()));
    };
    hide();
    let keyboard_was = keyboard();
    assert_ok(&answer(request::Payload::ShowPane(ShowPane {
        pane_id: third.clone(),
        ..ShowPane::default()
    })));
    until(
        "showing one helper to bring its tab back whole after the parent's",
        || hidden().is_empty() && beside_the_parent(),
        || format!("tabs: {:?}, hidden: {:?}", roster().tabs, hidden()),
    );
    assert_eq!(keyboard(), keyboard_was, "showing without the keyboard moved it");
    check_helpers_in_roster();

    hide();
    assert_ok(&answer(request::Payload::ShowHelpers(ShowHelpers {
        pane_id: "p1".to_string(),
        ..ShowHelpers::default()
    })));
    until(
        "Show Helpers to put the tab after the parent's too",
        || hidden().is_empty() && beside_the_parent(),
        || format!("tabs: {:?}, hidden: {:?}", roster().tabs, hidden()),
    );
    check_helpers_in_roster();
}

/// The walk down the agent list crosses tabs a row at a time and wraps, steps over a helper shown
/// only as a pill, and lands on one once its parent's row lists it - bringing its hidden tab back,
/// as clicking its row does.
#[test]
fn the_roster_walk_crosses_tabs_and_lands_on_helpers_the_list_shows() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    let mut control = daemon.connect();
    make(&mut control, create("p3", in_new_tab("t2")));
    open_window(&daemon);
    until("both tabs to be listed", || tabs() == 2, || format!("{:?}", roster().tabs));
    let walk = |direction: &str| {
        assert_ok(&answer(request::Payload::FocusRosterRelative(FocusRosterRelative {
            direction: direction.to_string(),
            ..FocusRosterRelative::default()
        })));
    };
    let lands_on = |pane: &str| {
        until(
            &format!("the keyboard to land on {pane}"),
            || keyboard().as_deref() == Some(pane),
            || format!("the keyboard is on {:?}", keyboard()),
        );
    };
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".to_string(),
        ..FocusPane::default()
    })));
    lands_on("p2");
    walk("next");
    lands_on("p3");
    walk("next");
    lands_on("p1");
    walk("previous");
    lands_on("p3");

    let made = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1".to_string(),
        side: "right".to_string(),
        hidden: true,
        parent: "p1".to_string(),
        ..SplitPane::default()
    }));
    let helper = match made.payload {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("making a helper answered {other:?}"),
    };
    until("the helper to be hidden", || hidden() == [helper.clone()], || format!("{:?}", hidden()));
    walk("next");
    lands_on("p1");
    walk("next");
    lands_on("p2");

    let machine = roster().tabs[0].panes[0].daemon_id.clone();
    assert_ok(&answer(request::Payload::SetHelpersOpen(SetHelpersOpen {
        daemon_id: machine,
        pane_id: "p1".to_string(),
        open: true,
    })));
    let parent_open = || {
        roster()
            .tabs
            .iter()
            .flat_map(|tab| &tab.panes)
            .any(|pane| pane.pane_id == "p1" && pane.helpers_open)
    };
    until("p1's row to list its helpers", parent_open, || format!("{:?}", roster().tabs));
    walk("previous");
    lands_on(&helper);
    assert!(hidden().is_empty(), "landing on the helper left its tab hidden");
    walk("previous");
    lands_on("p1");
    walk("next");
    lands_on(&helper);
    walk("next");
    lands_on("p2");
}

/// A walk sent from the window's main thread may not wait on a daemon: onto a visible row it
/// moves the keyboard as any walk does, and onto a helper whose tab is hidden it moves nothing
/// and names the helper, for the window to go to without holding up its keyboard.
#[test]
fn a_roster_walk_that_may_not_wait_names_a_hidden_helper_rather_than_bringing_it_back() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let walk = |direction: &str| {
        let answered = answer(request::Payload::FocusRosterRelative(FocusRosterRelative {
            direction: direction.to_string(),
            without_waiting: true,
        }));
        match answered.payload {
            Some(response::Payload::FocusWaits(waits)) => Some(waits.pane_id),
            Some(response::Payload::Ok(_)) => None,
            other => panic!("a walk that may not wait answered {other:?}"),
        }
    };
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p1".to_string(),
        ..FocusPane::default()
    })));
    until(
        "the keyboard on p1",
        || keyboard().as_deref() == Some("p1"),
        || format!("{:?}", keyboard()),
    );
    assert_eq!(walk("next"), None, "a visible row was said to wait");
    until(
        "the keyboard on p2",
        || keyboard().as_deref() == Some("p2"),
        || format!("{:?}", keyboard()),
    );

    let made = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1".to_string(),
        side: "right".to_string(),
        hidden: true,
        parent: "p1".to_string(),
        ..SplitPane::default()
    }));
    let helper = match made.payload {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("making a helper answered {other:?}"),
    };
    until("the helper to be hidden", || hidden() == [helper.clone()], || format!("{:?}", hidden()));
    let machine = roster().tabs[0].panes[0].daemon_id.clone();
    assert_ok(&answer(request::Payload::SetHelpersOpen(SetHelpersOpen {
        daemon_id: machine,
        pane_id: "p1".to_string(),
        open: true,
    })));
    until(
        "p1's row to list its helpers",
        || {
            roster()
                .tabs
                .iter()
                .flat_map(|tab| &tab.panes)
                .any(|p| p.pane_id == "p1" && p.helpers_open)
        },
        || format!("{:?}", roster().tabs),
    );

    assert_eq!(walk("previous"), Some(helper.clone()), "the hidden helper was not named");
    assert_eq!(hidden(), [helper], "a walk that may not wait brought the helper's tab back");
    assert_eq!(keyboard().as_deref(), Some("p2"), "a walk that waits moved the keyboard");
}

/// With one helper on screen and another hidden by hand in a tab of its own, Show Helpers taking
/// the keyboard puts it on the one it brought back, not the one already showing; asked with a
/// count of moves by hand that a click has since passed, it brings it back and moves nothing.
#[test]
fn show_helpers_puts_the_keyboard_on_the_first_helper_it_brings_back() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let helper = || {
        let made = answer(request::Payload::SplitPane(SplitPane {
            pane_id: "p1".to_string(),
            side: "right".to_string(),
            hidden: true,
            parent: "p1".to_string(),
            ..SplitPane::default()
        }));
        match made.payload {
            Some(response::Payload::Made(made)) => made.pane_id,
            other => panic!("making a helper answered {other:?}"),
        }
    };
    let (shown, hidden_by_hand) = (helper(), helper());
    until("both helpers to be hidden", || hidden().len() == 2, || format!("{:?}", hidden()));
    assert_ok(&answer(request::Payload::ShowHelpers(ShowHelpers {
        pane_id: "p1".to_string(),
        ..ShowHelpers::default()
    })));
    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: hidden_by_hand.clone(),
        ..HidePane::default()
    })));
    until(
        "one helper shown and one hidden",
        || hidden() == [hidden_by_hand.clone()],
        || format!("{:?}", hidden()),
    );
    let focused = |pane: &str| {
        assert_ok(&answer(request::Payload::FocusPane(FocusPane {
            pane_id: pane.to_string(),
            ..FocusPane::default()
        })));
    };
    focused("p2");
    let show = |since: Option<u64>| {
        let mut request = Request::new(request::Payload::ShowHelpers(ShowHelpers {
            pane_id: "p1".to_string(),
            take_focus: true,
            ..ShowHelpers::default()
        }));
        request.keyboard_unless_moved_since = since;
        let reply = zeno::dispatch(&request.encode_to_vec());
        assert_ok(&Response::decode(reply.as_slice()).expect("a response this build knows"));
    };

    show(None);
    until(
        "the keyboard on the helper brought back",
        || keyboard().as_deref() == Some(hidden_by_hand.as_str()),
        || format!("the keyboard is on {:?}, {shown} was already showing", keyboard()),
    );

    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: hidden_by_hand.clone(),
        ..HidePane::default()
    })));
    until(
        "the helper hidden again",
        || hidden() == [hidden_by_hand.clone()],
        || format!("{:?}", hidden()),
    );
    focused("p2");
    let moves =
        match answer(request::Payload::ReadKeyboardMoves(ReadKeyboardMoves::default())).payload {
            Some(response::Payload::KeyboardMoves(moves)) => moves.by_hand,
            other => panic!("ReadKeyboardMoves answered {other:?}"),
        };
    focused("p1");
    show(Some(moves));
    until("the helper brought back", || hidden().is_empty(), || format!("{:?}", hidden()));
    assert_eq!(keyboard().as_deref(), Some("p1"), "a stale Show Helpers took the keyboard");
}

fn ordinary_chords(roster: &RosterChanged) -> Vec<(String, u32, u32)> {
    roster
        .tabs
        .iter()
        .flat_map(|tab| &tab.panes)
        .filter(|pane| pane.parent.is_empty())
        .map(|pane| (pane.pane_id.clone(), pane.tab_press, pane.pane_press))
        .collect()
}

/// A parent closing with a helper still running tells the person once, and the banner the window
/// is asked for carries Zeno's words rather than a count from `@zeno`.
#[test]
fn a_closed_parents_notice_carries_its_words_to_the_banner() {
    let _turn = zeno::testing::fresh_session();
    let daemon = two_panes_side_by_side();
    open_window(&daemon);
    let made = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p2".to_string(),
        side: "right".to_string(),
        hidden: true,
        parent: "p2".to_string(),
        ..SplitPane::default()
    }));
    let helper = match made.payload {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("making a helper answered {other:?}"),
    };
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: "p2".to_string(),
        accepted_helpers: vec![helper],
        ..ClosePane::default()
    })));
    until(
        "the window to be asked for a banner saying p2 closed",
        || asked().iter().any(|asked| !asked.group.is_empty() && asked.said.contains("closed;")),
        || format!("asked: {:?}", asked()),
    );
    let banner = asked().into_iter().find(|asked| !asked.group.is_empty()).expect("just seen");
    assert!(banner.said.contains("--helpers-of p2"), "{banner:?}");
}

#[test]
fn a_closed_parents_banner_brings_its_helpers_forward_and_keeps_them() {
    show_helpers_from_closed_parent_notice(HelperAtClick::HiddenByDefault);
}

#[test]
fn a_closed_parents_banner_keeps_a_helper_hidden_by_hand() {
    show_helpers_from_closed_parent_notice(HelperAtClick::HiddenByHand);
}

#[test]
fn a_closed_parents_banner_opens_the_conversation_after_its_helpers_close() {
    show_helpers_from_closed_parent_notice(HelperAtClick::Closed);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperAtClick {
    HiddenByDefault,
    HiddenByHand,
    Closed,
}

fn show_helpers_from_closed_parent_notice(helper_at_click: HelperAtClick) {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", Side::Right)));
    let placement = if helper_at_click == HelperAtClick::HiddenByHand {
        beside("p2", Side::Right)
    } else {
        among_helpers("t2", "p2's helpers")
    };
    make(&mut control, helper("worker", "p2", placement));
    daemon.run_agent("worker");
    daemon.set_agent_state("worker", zeno_daemon_proto::AgentState::Working);
    open_window(&daemon);
    if helper_at_click == HelperAtClick::HiddenByHand {
        assert_ok(&answer(request::Payload::HidePane(HidePane {
            pane_id: "worker".to_string(),
            ..HidePane::default()
        })));
        until("the helper to be hidden", || hidden() == ["worker"], || format!("{:?}", hidden()));
    }
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: "p2".to_string(),
        accepted_helpers: vec!["worker".to_string()],
        ..ClosePane::default()
    })));
    daemon.advance(Duration::from_secs(11));

    let notice = until_some("the closed-parent notification", || {
        asked().into_iter().find(|notice| notice.said.contains("--helpers-of p2"))
    });
    assert_eq!(notice.helpers_of.as_deref(), Some("p2"));
    let banner = until_some("the banner for the closed-parent notice", || {
        banners().into_iter().find(|banner| banner.group == notice.group)
    });
    assert_eq!(banner.seq, notice.message_seq);
    assert_eq!(banner.helpers_of.as_deref(), Some("p2"));

    if helper_at_click == HelperAtClick::Closed {
        daemon.set_agent_state("worker", zeno_daemon_proto::AgentState::Idle);
        daemon.advance(Duration::from_secs(30));
        until("the last helper to close", || hidden().is_empty(), || format!("{:?}", hidden()));
        assert!(!snapshot(&mut control).panes.iter().any(|pane| pane.pane == "worker"));
    }
    let activated = answer(request::Payload::ShowHelpers(ShowHelpers {
        pane_id: banner.helpers_of.unwrap(),
        take_focus: true,
        notice: Some(DismissBanner {
            daemon_id: banner.daemon_id,
            group: banner.group.clone(),
            seq: banner.seq,
        }),
        ..ShowHelpers::default()
    }));
    if helper_at_click == HelperAtClick::Closed {
        let Some(response::Payload::Opened(opened)) = activated.payload else {
            panic!("activating an expired notice answered {activated:?}");
        };
        assert_eq!(keyboard().as_deref(), Some(opened.pane_id.as_str()));
        return;
    }
    assert_ok(&activated);
    until(
        "the helper's tab to be focused and the banner to be down",
        || {
            hidden().is_empty()
                && keyboard().as_deref() == Some("worker")
                && banners().iter().all(|shown| shown.group != banner.group)
        },
        || format!("keyboard: {:?}, banners: {:?}", keyboard(), banners()),
    );
    daemon.set_agent_state("worker", zeno_daemon_proto::AgentState::Idle);
    daemon.advance(Duration::from_secs(30));
    let held = snapshot(&mut control);
    assert!(held.human.iter().all(|notice| notice.group != banner.group || notice.count == 0));
    assert!(
        held.panes
            .iter()
            .any(|pane| pane.pane == "worker"
                && pane.orphan.as_ref().is_some_and(|orphan| orphan.kept)),
        "{held:?}"
    );
}

/// A quiet pane asks for nobody: a program's notification there raises nothing, where the same
/// notification in a pane that is not quiet does.
#[test]
fn a_quiet_pane_asks_for_nobody() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    make(&mut control, create("p3", in_new_tab("t3")));
    until_text(&mut control, "p3", "$");
    open_window(&daemon);
    assert_ok(&answer(request::Payload::QuietPane(QuietPane {
        pane_id: "p2".to_string(),
        quiet: Some(true),
        ..QuietPane::default()
    })));
    until("p2 to be quiet", || quiet_rows() == ["p2"], || format!("{:?}", quiet_rows()));

    // Neither p2 nor p3 is the pane on screen, so each would ask if it could. p3 goes second, and
    // its asking is what says the notification from p2 has been and gone.
    let mut input = Input::connect(daemon.socket_path());
    for pane in ["p2", "p3"] {
        let send = input_event::Send {
            text: r"printf '\033]9;look here\a'".to_string(),
            enter: true,
            ..Default::default()
        };
        input.send(pane, input_event::Input::Send(send));
    }
    until(
        "p3's notification to ask",
        || asked().iter().any(|asked| asked.pane_id == "p3" && asked.state == "notified"),
        || format!("the window asked {:?}", asked()),
    );
    assert!(
        !asked().iter().any(|asked| asked.pane_id == "p2" && asked.state != "withdrawn"),
        "the quiet pane asked: {:?}",
        asked()
    );

    // Toggled, as a menu item sends it, it notifies again.
    assert_ok(&answer(request::Payload::QuietPane(QuietPane {
        pane_id: "p2".to_string(),
        ..QuietPane::default()
    })));
    until("p2 to notify again", || quiet_rows().is_empty(), || format!("{:?}", quiet_rows()));
}

fn two_panes_side_by_side() -> Daemon {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", Side::Right)));
    daemon
}

fn open_window(daemon: &Daemon) {
    ROSTER.lock().expect("a panicking test poisoned the roster").take();
    ASKED.lock().expect("a panicking test poisoned the log").clear();
    BANNERS.lock().expect("a panicking test poisoned the banners").clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to list its panes",
        || !rows().is_empty() && keyboard().is_some(),
        || format!("the roster holds {:?}", rows()),
    );
}

fn tab_holds(tab: &zeno_daemon_proto::Tab, pane: &str) -> bool {
    fn holds(node: &zeno_daemon_proto::Node, pane: &str) -> bool {
        match node.node.as_ref() {
            Some(zeno_daemon_proto::node::Node::Pane(held)) => held == pane,
            Some(zeno_daemon_proto::node::Node::Split(split)) => {
                split.first.as_ref().is_some_and(|first| holds(first, pane))
                    || split.second.as_ref().is_some_and(|second| holds(second, pane))
            }
            Some(zeno_daemon_proto::node::Node::Foreign(_)) | None => false,
        }
    }
    tab.root.as_ref().is_some_and(|root| holds(root, pane))
}

static ROSTER: Mutex<Option<RosterChanged>> = Mutex::new(None);
static ASKED: Mutex<Vec<AttentionChanged>> = Mutex::new(Vec::new());
static BANNERS: Mutex<Vec<Banner>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::RosterChanged(roster)) => {
            *ROSTER.lock().expect("a panicking test poisoned the roster") = Some(roster);
        }
        Some(event::Payload::AttentionChanged(asked)) => {
            ASKED.lock().expect("a panicking test poisoned the log").push(asked);
        }
        Some(event::Payload::BannersChanged(BannersChanged { shown, .. })) => {
            *BANNERS.lock().expect("a panicking test poisoned the banners") = shown;
        }
        _ => {}
    }
}

fn roster() -> RosterChanged {
    ROSTER.lock().expect("a panicking test poisoned the roster").clone().unwrap_or_default()
}

/// Every pane in the window's own tabs, in the order the roster lists them.
fn rows() -> Vec<String> {
    roster().tabs.iter().flat_map(|tab| &tab.panes).map(|pane| pane.pane_id.clone()).collect()
}

fn tabs() -> usize {
    roster().tabs.len()
}

fn rows_in_tab_of(pane: &str) -> Vec<String> {
    roster()
        .tabs
        .iter()
        .filter(|tab| tab.panes.iter().any(|held| held.pane_id == pane))
        .flat_map(|tab| &tab.panes)
        .map(|held| held.pane_id.clone())
        .collect()
}

/// Every pane the roster lists as hidden.
fn hidden() -> Vec<String> {
    roster().hidden.iter().flat_map(|tab| &tab.panes).map(|pane| pane.pane_id.clone()).collect()
}

fn quiet_hidden() -> Vec<String> {
    let roster = roster();
    roster
        .hidden
        .iter()
        .flat_map(|tab| &tab.panes)
        .filter(|pane| pane.quiet)
        .map(|pane| pane.pane_id.clone())
        .collect()
}

fn quiet_rows() -> Vec<String> {
    let roster = roster();
    roster
        .tabs
        .iter()
        .flat_map(|tab| &tab.panes)
        .filter(|pane| pane.quiet)
        .map(|pane| pane.pane_id.clone())
        .collect()
}

fn asked() -> Vec<AttentionChanged> {
    ASKED.lock().expect("a panicking test poisoned the log").clone()
}

fn banners() -> Vec<Banner> {
    BANNERS.lock().expect("a panicking test poisoned the banners").clone()
}

/// Which pane the window's keyboard is on, read off the view.
fn keyboard() -> Option<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            crate::view::keyboard_pane(window.view.as_deref()?)
        }
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

fn omni_bar(query: &str, actions: &[(&str, &str)]) -> Vec<OmniBarItem> {
    let search = SearchOmniBar {
        query: query.to_string(),
        actions: actions
            .iter()
            .map(|&(name, title)| OmniBarAction { name: name.into(), title: title.into() })
            .collect(),
        ..SearchOmniBar::default()
    };
    match answer(request::Payload::SearchOmniBar(search)).payload {
        Some(response::Payload::OmniBarResults(results)) => results.items,
        other => panic!("an omni bar search answered {other:?}"),
    }
}

fn panes_found(items: &[OmniBarItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| match &item.item {
            Some(omni_bar_item::Item::Pane(pane)) => Some(pane.pane_id.clone()),
            _ => None,
        })
        .collect()
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
