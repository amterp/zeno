//! Which machine a request lands on, in a window showing two of them.
//!
//! A pane's name is Zeno's own and unique across every attached machine, which is what lets
//! `zeno pane send --pane p1w3r07bsd` work without the caller knowing where that pane lives.
//! Every verb that takes such a name has to honour it, and the failure when one does not is
//! silent: the request goes to whichever machine the keyboard happens to be on, and comes back
//! blaming the pane for not being there. `zeno tab new` did exactly that (kan a_2Hwef7lQT).
//!
//! So the sweep below is per verb rather than per behaviour. They all take the same kind of
//! ref, and a verb added later that resolves it its own way would break here and nowhere else.
//!
//! Two real daemons, both local. What separates the machines in the code under test is the id
//! and the socket, and this stages both; ssh would add a transport and no new question. The
//! ids are `laptop` and `devenv` rather than `local` and something, so that no assertion here
//! can pass because a name happened to be the one Zeno falls back to.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prost::Message;
use zeno::proto::{
    AdjustFontSize, AdoptHelpers, ArrangePane, ClosePane, CreateTab, EqualizePanes, Event,
    FocusPane, OmniBarAction, OpenWindow, PaneText, ReadClosedPanes, ReadPane, ReadWindow,
    RemoveFromTab, RenamePane, RenameTab, Request, ResizePane, Response, RosterChanged,
    SearchOmniBar, SendToPane, SetFloatingPane, SetPaneColor, SetSplitRatio, SetTabColor,
    SplitPane, Startup, ZoomPane, event, omni_bar_item, request, response, set_floating_pane,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::{
    among_helpers, close_request, create, events_until, expect, helper, in_new_tab, make,
    read_text, set_zoomed_tree_request, shape, subscribe_request,
};
use zeno_harness::{AnswerGate, Daemon, Relay, until};

/// A window showing a laptop and a devenv, each holding one named pane.
struct TwoMachines {
    laptop: Daemon,
    devenv: Daemon,
}

/// The name each machine's only pane is given, so a test can find it again.
///
/// Distinct across the two machines on purpose. Zeno mints a name per pane and nothing here
/// can predict it, so the given name is the only thing this test and the core both know - and
/// two panes called the same thing would make "which machine is this row on" unanswerable from
/// the list.
const ON_LAPTOP: &str = "on-laptop";
const ON_DEVENV: &str = "on-devenv";

/// What each machine's only pane and its tab are called. Zeno uses a daemon's names as its
/// own, so these are also the names every request here addresses - distinct across the two
/// machines, because a pane's name is meant to be unique across every machine a window shows.
const LAPTOP_PANE: &str = "p1laptop00";
const LAPTOP_TAB: &str = "t1laptop00";
const DEVENV_PANE: &str = "p1devenv00";
const DEVENV_TAB: &str = "t1devenv00";

/// Text typed into the laptop's pane, and read back two ways: off the daemon's own screen and
/// through `zeno pane read`.
const SENT: &str = "zeno-across-machines";

fn a_window_showing_two_machines() -> TwoMachines {
    let machines = two_machines(Devenv::HoldingAPane);
    until(
        "the devenv to reach the list with its pane",
        || pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    machines
}

#[test]
fn the_omni_bar_finds_splits_on_attached_machines_by_side_and_name() {
    let _turn = zeno::testing::fresh_session();
    let _machines = a_window_showing_two_machines();
    let result = answer(request::Payload::SearchOmniBar(SearchOmniBar {
        query: "> split down devenv".into(),
        actions: [
            ("core.split_down", "Split Down"),
            ("core.split_down@laptop", "Split Down on laptop"),
            ("core.split_down@devenv", "Split Down on devenv"),
            ("core.split_right@devenv", "Split Right on devenv"),
            ("core.split_down@absent", "Split Down on devenv"),
            ("core.split_left@devenv", "Split Down on devenv"),
        ]
        .into_iter()
        .map(|(name, title)| OmniBarAction { name: name.into(), title: title.into() })
        .collect(),
        ..SearchOmniBar::default()
    }));
    let Some(response::Payload::OmniBarResults(results)) = result.payload else {
        panic!("expected search results, got {result:?}");
    };
    assert_eq!(results.items.len(), 1, "{results:?}");
    assert!(matches!(
        &results.items[0].item,
        Some(omni_bar_item::Item::Action(name)) if name == "core.split_down@devenv"
    ));
}

/// A path shows `~` for its own machine's home, so each answer naming a path carries that
/// machine's, and never the other's.
#[test]
fn every_path_comes_with_the_home_of_the_machine_it_is_on() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let homes = |daemon: &Daemon| daemon.root().join("home").to_string_lossy().into_owned();
    let expected = [("devenv", homes(&devenv)), ("laptop", homes(&laptop))]
        .map(|(id, home)| (id.to_string(), home));

    let roster = ROSTER.lock().expect("a panicking reader poisoned the roster").clone();
    let listed: Vec<_> = roster
        .expect("the window listed its machines")
        .machines
        .into_iter()
        .map(|machine| (machine.daemon_id, machine.home))
        .collect();
    assert_eq!(listed, expected);

    let found = answer(request::Payload::SearchOmniBar(SearchOmniBar::default()));
    let Some(response::Payload::OmniBarResults(results)) = found.payload else {
        panic!("expected search results, got {found:?}");
    };
    let mut found: Vec<_> = results
        .items
        .into_iter()
        .filter_map(|item| match item.item {
            Some(omni_bar_item::Item::Pane(pane)) => Some((pane.daemon_id, pane.home)),
            _ => None,
        })
        .collect();
    found.sort();
    assert_eq!(found, expected);

    // A tab of its own on each machine, so that closing it leaves the machine's other pane.
    for (daemon, tab, pane) in
        [(&laptop, "t3laptop00", "p3laptop00"), (&devenv, "t3devenv00", "p3devenv00")]
    {
        a_tab_holding_one_named_pane(daemon, tab, pane, "closing");
        expect(&mut daemon.connect(), close_request(pane), daemon_proto::Outcome::Done);
    }
    let closed = || {
        let read = answer(request::Payload::ReadClosedPanes(ReadClosedPanes {}));
        let Some(response::Payload::ClosedPanes(closed)) = read.payload else {
            panic!("expected the closed panes, got {read:?}");
        };
        let mut closed: Vec<_> =
            closed.panes.into_iter().map(|pane| (pane.daemon_id, pane.home)).collect();
        closed.sort();
        closed
    };
    until(
        "both machines' closed panes to be listed",
        || closed().len() == 2,
        || format!("{:?}", closed()),
    );
    assert_eq!(closed(), expected);
}

/// The same window with a devenv that has never held anything, which is what a machine named
/// in the config and never used looks like: attached, listed, and holding no tab at all.
fn a_window_and_an_untouched_devenv() -> TwoMachines {
    two_machines(Devenv::HoldingNothing)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Devenv {
    HoldingAPane,
    HoldingNothing,
}

fn two_machines(devenv: Devenv) -> TwoMachines {
    two_machines_after(devenv, |_, _| {})
}

/// [`two_machines`], with `prepare` given the laptop's daemon and the devenv's before the window
/// opens onto them.
fn two_machines_after(devenv: Devenv, prepare: impl FnOnce(&mut Daemon, &Daemon)) -> TwoMachines {
    let mut laptop = Daemon::start_built();
    let second = Daemon::start_built();
    a_tab_holding_one_named_pane(&laptop, LAPTOP_TAB, LAPTOP_PANE, ON_LAPTOP);
    if devenv == Devenv::HoldingAPane {
        a_tab_holding_one_named_pane(&second, DEVENV_TAB, DEVENV_PANE, ON_DEVENV);
    }
    prepare(&mut laptop, &second);

    let config = laptop.zeno_config_naming("laptop", &[("devenv", &second)]);
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    // Only the laptop, because whether the devenv ends up with a pane is what half the tests
    // here are asking about.
    until(
        "the laptop to reach the list with its pane",
        || pane_on("laptop").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    TwoMachines { laptop, devenv: second }
}

/// A machine added to the config is attached when the file is saved, and its panes come into the
/// window. One taken out stays attached until Zeno is relaunched, because detaching it would
/// take running agents' tabs out of the window, and a warning says so (kan a_2JtRvPUH5).
#[test]
fn a_machine_added_to_the_config_is_attached_and_one_taken_out_waits_for_a_relaunch() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let second = Daemon::start_built();
    a_tab_holding_one_named_pane(&laptop, LAPTOP_TAB, LAPTOP_PANE, ON_LAPTOP);
    a_tab_holding_one_named_pane(&second, DEVENV_TAB, DEVENV_PANE, ON_DEVENV);
    let both = std::fs::read_to_string(laptop.zeno_config_naming("laptop", &[("devenv", &second)]))
        .expect("the config was written");
    let config = laptop.zeno_config_naming("laptop", &[]);
    let devenv_only = format!(
        "[[daemon]]{}",
        both.split("[[daemon]]").nth(2).expect("the second block is the devenv's")
    );
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's pane to be listed",
        || pane_on("laptop").is_some(),
        || format!("the list holds {:?}", rows()),
    );

    std::fs::write(&config, &both).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())));
    until(
        "the devenv added to the config to be attached, with its pane",
        || pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );

    std::fs::write(&config, &devenv_only).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())));
    let waiting = PROBLEMS
        .lock()
        .expect("a panicking reader poisoned the problems")
        .clone()
        .and_then(|changed| changed.problems.into_iter().find(|p| p.key == "config.daemons"));
    let waiting = waiting.expect("taking a machine out of the config says it waits for a relaunch");
    assert_eq!(waiting.severity, "warning");
    assert!(waiting.detail.contains("laptop"), "it names the machine: {}", waiting.detail);
    assert!(pane_on("laptop").is_some(), "the laptop's pane left the window: {:?}", rows());
}

/// A machine added with a mistake in its block never attaches, so it has no panes to keep:
/// correcting the block and saving again attaches it from the corrected endpoint, rather than
/// leaving it waiting for a relaunch that the old attach, still retrying the wrong one, needs.
#[test]
fn a_machine_that_never_attached_is_attached_once_its_block_is_corrected() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let second = Daemon::start_built();
    a_tab_holding_one_named_pane(&laptop, LAPTOP_TAB, LAPTOP_PANE, ON_LAPTOP);
    a_tab_holding_one_named_pane(&second, DEVENV_TAB, DEVENV_PANE, ON_DEVENV);
    let both = std::fs::read_to_string(laptop.zeno_config_naming("laptop", &[("devenv", &second)]))
        .expect("the config was written");
    let socket = second.socket_path().to_string_lossy().into_owned();
    assert!(both.contains(&socket), "the config names the devenv's socket: {both}");
    let mistyped = both.replace(&socket, &format!("{socket}.mistyped"));
    let config = laptop.zeno_config_naming("laptop", &[]);
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's pane to be listed",
        || pane_on("laptop").is_some(),
        || format!("the list holds {:?}", rows()),
    );

    std::fs::write(&config, &mistyped).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())));
    std::fs::write(&config, &both).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())));
    until(
        "the corrected devenv to be attached, with its pane",
        || pane_on("devenv").is_some(),
        || {
            let problems = PROBLEMS.lock().expect("a panicking reader poisoned the problems");
            format!("the list holds {:?}, and the problems {:?}", rows(), problems.clone())
        },
    );
    let problems = PROBLEMS
        .lock()
        .expect("a panicking reader poisoned the problems")
        .clone()
        .map(|changed| changed.problems)
        .unwrap_or_default();
    assert!(
        problems.iter().all(|problem| problem.key != "config.daemons"),
        "a corrected block was said to wait for a relaunch: {problems:?}"
    );
}

/// One tab holding one pane, made on the daemon before Zeno has heard of any of it, which is
/// what a machine somebody has been working on looks like.
fn a_tab_holding_one_named_pane(daemon: &Daemon, tab: &str, pane: &str, given: &str) {
    make(
        &mut daemon.connect(),
        daemon_proto::pane_request::Create {
            name: Some(given.to_string()),
            ..create(pane, in_new_tab(tab))
        },
    );
}

/// A quiet helper on `daemon`, `pane`, whose parent is `parent`.
fn a_quiet_helper(daemon: &Daemon, pane: &str, parent: &str) {
    let quiet = daemon_proto::pane_request::Create {
        quiet: true,
        ..helper(pane, parent, among_helpers("t2devenv00", "its parent's helpers"))
    };
    make(&mut daemon.connect(), quiet);
}

/// Whether `daemon` holds `pane` as a helper whose parent has closed, no longer quiet.
fn freed(daemon: &Daemon, pane: &str) -> bool {
    snapshot(daemon)
        .panes
        .into_iter()
        .any(|held| held.pane == pane && held.parent_closed && !held.quiet)
}

/// A helper's daemon cannot see a parent on another machine close, and the window can: it tells
/// the helper's daemon, which stops the helper being quiet (MIP-7, section 6; Fencil:
/// helpers-close-with-maker).
#[test]
fn a_parent_closing_on_one_machine_frees_its_helper_on_the_other() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = two_machines_after(Devenv::HoldingAPane, |_, devenv| {
        a_quiet_helper(devenv, "p2devenv00", LAPTOP_PANE);
    });
    until(
        "the devenv to reach the list with its pane",
        || pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    assert!(!freed(&devenv, "p2devenv00"), "freed while its parent was open");

    expect(&mut laptop.connect(), close_request(LAPTOP_PANE), daemon_proto::Outcome::Done);
    until(
        "the devenv to hear its helper's parent closed",
        || freed(&devenv, "p2devenv00"),
        || format!("the devenv holds {:?}", snapshot(&devenv).panes),
    );
}

/// A parent that closed while no window was open is told of when one opens: a helper whose parent
/// neither machine holds, once both have answered (MIP-7, section 6; Fencil:
/// helpers-close-with-maker).
#[test]
fn a_window_opening_frees_a_helper_whose_parent_neither_machine_holds() {
    let _turn = zeno::testing::fresh_session();
    // Both go on running: while one cannot answer, the parent may be there.
    let machines = two_machines_after(Devenv::HoldingAPane, |_, devenv| {
        a_quiet_helper(devenv, "p2devenv00", "p9gone0000");
    });
    let devenv = &machines.devenv;
    until(
        "the devenv to be told its helper's parent has closed",
        || freed(devenv, "p2devenv00"),
        || format!("the devenv holds {:?}", snapshot(devenv).panes),
    );
}

/// A parent's helpers on two machines are handed to another pane together, each by the machine
/// holding it, into a hidden tab there named for their new parent. A pane that is a helper of one
/// of them on the other machine cannot take them, which neither daemon could see alone, and the
/// refusal hands nothing over.
#[test]
fn a_parents_helpers_on_two_machines_are_handed_over_together() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } =
        two_machines_after(Devenv::HoldingAPane, |laptop, devenv| {
            a_quiet_helper(devenv, "p2devenv00", LAPTOP_PANE);
            let mut laptop = laptop.connect();
            let among = |tab| among_helpers(tab, "helpers");
            make(&mut laptop, helper("p2laptop00", LAPTOP_PANE, among("t2laptop00")));
            make(&mut laptop, helper("p3laptop00", "p2devenv00", among("t3laptop00")));
        });
    let listed_hidden = || {
        let roster = ROSTER.lock().expect("a panicking reader poisoned the roster").clone();
        let hidden = roster.into_iter().flat_map(|roster| roster.hidden);
        hidden.flat_map(|tab| tab.panes).map(|pane| pane.pane_id).collect::<Vec<_>>()
    };
    until(
        "every machine's helpers to reach the hidden list",
        || {
            ["p2laptop00", "p2devenv00", "p3laptop00"]
                .iter()
                .all(|pane| listed_hidden().iter().any(|held| held == pane))
        },
        || format!("the hidden list holds {:?}", listed_hidden()),
    );
    let parent_of = |daemon: &Daemon, pane: &str| {
        let held = snapshot(daemon).panes.into_iter().find(|held| held.pane == pane);
        held.and_then(|held| held.parent)
    };
    let adopt = |parent: &str| {
        answer(request::Payload::AdoptHelpers(AdoptHelpers {
            helpers_of: LAPTOP_PANE.to_string(),
            parent: parent.to_string(),
            ..AdoptHelpers::default()
        }))
    };

    let refused = match adopt("p3laptop00").payload {
        Some(response::Payload::Failure(failure)) => failure.reason,
        other => panic!("a helper of a helper taking it answered {other:?}"),
    };
    assert!(refused.contains("cannot be its helper"), "{refused}");
    assert_eq!(parent_of(&laptop, "p2laptop00").as_deref(), Some(LAPTOP_PANE));
    assert_eq!(parent_of(&devenv, "p2devenv00").as_deref(), Some(LAPTOP_PANE));

    let adopted = match adopt(DEVENV_PANE).payload {
        Some(response::Payload::Adopted(adopted)) => adopted,
        other => panic!("handing the helpers over answered {other:?}"),
    };
    assert_eq!((adopted.helpers.len(), adopted.parent.as_str()), (2, ON_DEVENV), "{adopted:?}");
    for (daemon, pane) in [(&laptop, "p2laptop00"), (&devenv, "p2devenv00")] {
        assert_eq!(parent_of(daemon, pane).as_deref(), Some(DEVENV_PANE), "{pane}");
        let held = snapshot(daemon);
        let alone =
            |tab: &&daemon_proto::Tab| tab.root.as_ref().is_some_and(|root| shape(root) == pane);
        let tab = held.tabs.iter().find(alone).expect("alone in a tab of its own");
        let label = tab.label.as_ref().and_then(|label| label.text.clone());
        assert!(tab.hidden, "{pane} is in a tab on screen: {tab:?}");
        assert_eq!(label, Some(format!("{ON_DEVENV}'s helpers")), "{pane}: {tab:?}");
    }

    // One of them taking over its parent's work takes the other, across machines, and not itself.
    until(
        "the window to hear both helpers' new parent",
        || {
            let session = ROSTER.lock().expect("a panicking reader poisoned the roster").clone();
            let hidden = session.into_iter().flat_map(|roster| roster.hidden);
            let helpers =
                hidden.flat_map(|tab| tab.panes).filter(|pane| pane.parent == DEVENV_PANE);
            helpers.count() == 2
        },
        || format!("the hidden list holds {:?}", listed_hidden()),
    );
    let taken = match answer(request::Payload::AdoptHelpers(AdoptHelpers {
        helpers_of: DEVENV_PANE.to_string(),
        parent: "p2laptop00".to_string(),
        ..AdoptHelpers::default()
    }))
    .payload
    {
        Some(response::Payload::Adopted(adopted)) => adopted.helpers.len(),
        other => panic!("a helper taking the others answered {other:?}"),
    };
    assert_eq!(taken, 1);
    assert_eq!(parent_of(&devenv, "p2devenv00").as_deref(), Some("p2laptop00"));
    assert_eq!(parent_of(&laptop, "p2laptop00").as_deref(), Some(DEVENV_PANE));
}

/// The card's own check, one verb at a time.
///
/// The keyboard sits on the devenv throughout and every request names the laptop's pane. A
/// verb that took the machine from the keyboard would send the laptop's pane to the devenv,
/// which either refuses by name or - worse for a verb the daemon does not validate - acts on
/// something else entirely. Both are caught by asking each daemon what it holds afterwards.
///
/// One test rather than one per verb, because the fixture is two real daemons and the answer
/// is the same question asked nine ways. The order is not arbitrary: a split has to come
/// before a move has two panes to swap, and a tab comes last because making one brings it on
/// screen - which moves the laptop's region off the tab every other check is aimed at.
#[test]
fn every_verb_that_names_a_pane_acts_on_that_panes_machine() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let (laptop, devenv) = (&laptop, &devenv);

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");

    // The keyboard, put on the devenv and left there. This is the whole staging: everything
    // below names a pane on the other machine, so anything that reads the keyboard is wrong.
    put_the_keyboard_back(&on_devenv);

    a_focus_moves_the_keyboard_to_the_named_machine(&on_laptop, &on_devenv);
    a_split_lands_on_the_named_machine(laptop, devenv, &on_laptop);
    a_zoom_fills_the_named_machines_region(&on_laptop, &on_devenv);
    text_reaches_the_named_machines_pane(laptop, &on_laptop);
    a_read_answers_with_the_named_machines_pane(&on_laptop);
    a_rename_reaches_the_named_machines_pane(laptop, &on_laptop);
    a_move_rearranges_the_named_machines_tab(&on_laptop);
    a_close_takes_a_pane_off_the_named_machine(laptop, devenv, &on_laptop);
    a_tab_is_made_on_the_named_machine(laptop, devenv, &on_laptop);
}

/// A pane is reached by its name wherever its id is, on whichever machine holds it. Two machines
/// can share a name, and a request by that name alone is refused - naming each pane by its
/// callsign and machine - until it says which.
#[test]
fn a_pane_is_reached_by_its_name_and_a_shared_name_by_its_machine() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    put_the_keyboard_back(&on_devenv);

    let rename = |pane: &str| {
        assert_ok(&answer(request::Payload::RenamePane(RenamePane {
            pane_id: pane.to_string(),
            name: "twin".to_string(),
            ..RenamePane::default()
        })));
    };
    rename(ON_LAPTOP);
    rename(ON_DEVENV);
    until(
        "both panes to be called twin, each on its own machine",
        || {
            label(&laptop, &on_laptop) == "twin"
                && label(&devenv, &on_devenv) == "twin"
                && rows().iter().filter(|(_, name, _)| name == "twin").count() == 2
        },
        || format!("the list holds {:?}", rows()),
    );

    let refused = refusal(request::Payload::FocusPane(FocusPane {
        daemon_id: String::new(),
        pane_id: "twin".to_string(),
        without_waiting: false,
    }));
    assert!(
        refused.contains(&format!("@laptop ({on_laptop})"))
            && refused.contains(&format!("@devenv ({on_devenv})")),
        "the refusal names each by its callsign and machine: {refused}"
    );

    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: String::new(),
        pane_id: "twin@laptop".to_string(),
        without_waiting: false,
    })));
    until(
        "the keyboard to reach the laptop's twin",
        || keyboard() == Some(("laptop".to_string(), on_laptop.clone())),
        || format!("the keyboard is on {:?}", keyboard()),
    );
}

/// `zeno focus`. First, because a focus that reached the wrong machine would leave every
/// check after it staged against a keyboard that is not where this test thinks it is.
fn a_focus_moves_the_keyboard_to_the_named_machine(on_laptop: &str, on_devenv: &str) {
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: String::new(),
        pane_id: on_laptop.to_string(),
        without_waiting: false,
    })));
    until(
        "the keyboard to reach the laptop's pane, on the laptop",
        || keyboard() == Some(("laptop".to_string(), on_laptop.to_string())),
        || format!("the keyboard is on {:?}", keyboard()),
    );
    put_the_keyboard_back(on_devenv);
}

/// `zeno pane new`, counted on both machines.
fn a_split_lands_on_the_named_machine(laptop: &Daemon, devenv: &Daemon, on_laptop: &str) {
    let (before, elsewhere) = (panes(laptop).len(), panes(devenv).len());
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the laptop to hold one more pane than it did",
        || panes(laptop).len() == before + 1,
        || format!("the laptop holds {:?}", panes(laptop)),
    );
    assert_eq!(
        panes(devenv).len(),
        elsewhere,
        "a split asked of the laptop appeared on the devenv, which is where the keyboard was"
    );
}

/// `zeno zoom`, and the one check here that asks the *window* about the machine rather than
/// only the daemon.
///
/// Asked for with the keyboard on the devenv, like everything else here. Zooming the laptop's
/// pane moves the keyboard to the laptop's tab first so the zoomed tab fills with it, and a
/// second zoom toggles it back off.
///
/// Sent twice, because a zoom request toggles - the window reads which state the pane is in and
/// asks for the other - so this leaves the tab the way it found it for the checks that follow.
fn a_zoom_fills_the_named_machines_region(on_laptop: &str, on_devenv: &str) {
    let zoom = || {
        assert_ok(&answer(request::Payload::ZoomPane(ZoomPane {
            pane_id: on_laptop.to_string(),
            ..ZoomPane::default()
        })));
    };
    let go_to = |pane: &str| {
        assert_ok(&answer(request::Payload::FocusPane(FocusPane {
            daemon_id: String::new(),
            pane_id: pane.to_string(),
            without_waiting: false,
        })));
    };
    zoom();
    go_to(on_laptop);
    until(
        "the laptop's region to be filled by the pane that was named",
        || zoomed_on("laptop").as_deref() == Some(on_laptop),
        || format!("the laptop's region is showing {:?}", zoomed_on("laptop")),
    );
    zoom();
    until(
        "the laptop's region to go back to showing its tree",
        || zoomed_on("laptop").is_none(),
        || format!("the laptop's region is still zoomed on {:?}", zoomed_on("laptop")),
    );
    put_the_keyboard_back(on_devenv);
}

/// `zeno pane send`, read back off the laptop's own screen. The daemon keeps every pane's
/// screen whether or not anything is attached to it, so this is a usable oracle with no bridge.
fn text_reaches_the_named_machines_pane(laptop: &Daemon, on_laptop: &str) {
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: on_laptop.to_string(),
        text: SENT.to_string(),
        ..SendToPane::default()
    })));
    until(
        "the text to arrive on the laptop's pane",
        || screen(laptop, on_laptop).contains(SENT),
        || format!("the laptop's pane shows {:?}", screen(laptop, on_laptop)),
    );
}

/// `zeno pane read`, which has to answer with that machine's pane rather than refuse.
fn a_read_answers_with_the_named_machines_pane(on_laptop: &str) {
    let read = read_pane(on_laptop);
    assert!(
        read.text.contains(SENT),
        "reading the laptop's pane answered without the text just typed into it: {:?}",
        read.text
    );
}

/// `zeno pane rename`. The oracle is the laptop's own label, so a rename that reached the
/// devenv leaves this waiting rather than passing on a name nobody can see.
fn a_rename_reaches_the_named_machines_pane(laptop: &Daemon, on_laptop: &str) {
    assert_ok(&answer(request::Payload::RenamePane(RenamePane {
        pane_id: on_laptop.to_string(),
        name: "renamed".to_string(),
        ..RenamePane::default()
    })));
    until(
        "the laptop's pane to carry the name it was given",
        || label(laptop, on_laptop) == "renamed",
        || format!("the laptop's pane is called {:?}", label(laptop, on_laptop)),
    );
}

/// `zeno pane move`, which names two panes and no machine at all.
///
/// Read back off the list rather than off the daemon's snapshot, because a swap changes how a
/// tab is laid out and not which panes it holds - and the list is where Zeno puts a tab's
/// panes in the order its tree lays them out.
fn a_move_rearranges_the_named_machines_tab(on_laptop: &str) {
    let beside = beside_it(on_laptop);
    let before = panes_on("laptop");
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_laptop.to_string(),
        onto_pane_id: beside,
        ..ArrangePane::default()
    })));
    until(
        "the laptop's two panes to have traded places",
        || panes_on("laptop") != before,
        || format!("the laptop's panes read {:?}, and read {before:?}", panes_on("laptop")),
    );
}

/// `zeno pane close`, on the pane the split made rather than on the one everything above
/// asserted against.
fn a_close_takes_a_pane_off_the_named_machine(laptop: &Daemon, devenv: &Daemon, on_laptop: &str) {
    let (before, elsewhere) = (panes(laptop).len(), panes(devenv).len());
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: beside_it(on_laptop),
        ..ClosePane::default()
    })));
    until(
        "the laptop to hold one fewer pane than it did",
        || panes(laptop).len() == before - 1,
        || format!("the laptop holds {:?}", panes(laptop)),
    );
    assert_eq!(
        panes(devenv).len(),
        elsewhere,
        "closing one of the laptop's panes took one off the devenv, which is where the \
         keyboard was"
    );
}

/// `zeno tab new`, the verb the card is about.
///
/// A daemon makes whatever tab it is asked for, so a tab asked of the wrong daemon does not
/// merely fail - this is the one verb here where the wrong machine would make a tab somewhere
/// nobody asked for. Counted on both sides for that reason.
fn a_tab_is_made_on_the_named_machine(laptop: &Daemon, devenv: &Daemon, on_laptop: &str) {
    let (before, elsewhere) = (tabs(laptop), tabs(devenv));
    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        pane_id: on_laptop.to_string(),
        ..CreateTab::default()
    })));
    until(
        "the laptop to hold one more tab than it did",
        || tabs(laptop) == before + 1,
        || format!("the laptop holds {} tabs and the devenv {}", tabs(laptop), tabs(devenv)),
    );
    assert_eq!(
        tabs(devenv),
        elsewhere,
        "a tab asked of the laptop appeared on the devenv, which is where the keyboard was"
    );
}

/// The laptop's other pane, by Zeno's name for it.
fn beside_it(pane: &str) -> String {
    panes_on("laptop")
        .into_iter()
        .find(|held| held != pane)
        .expect("the split gave the laptop a second pane")
}

/// The half that must not change: a request naming no pane still means the keyboard's machine.
///
/// This is what ⌘T sends, and it is the case `resolve_daemon` was written for. A fix that
/// took the daemon from the named pane and forgot this would move ⌘T onto whichever machine
/// happened to be first in the config file.
#[test]
fn a_tab_naming_no_pane_lands_where_the_keyboard_is() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let (laptop, devenv) = (&laptop, &devenv);

    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    put_the_keyboard_back(&on_devenv);

    let (laptop_tabs, devenv_tabs) = (tabs(laptop), tabs(devenv));
    // What ⌘T sends: no daemon, no pane, and the keyboard following.
    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        take_focus: true,
        ..CreateTab::default()
    })));
    until(
        "the devenv to hold one more tab than it did",
        || tabs(devenv) == devenv_tabs + 1,
        || format!("the laptop holds {} tabs and the devenv {}", tabs(laptop), tabs(devenv)),
    );
    assert_eq!(
        tabs(laptop),
        laptop_tabs,
        "⌘T on the devenv made a tab on the laptop, so a request that names no pane is no \
         longer about the machine the keyboard is on"
    );
}

/// A machine attached for the first time: left alone, and reachable when asked.
///
/// Both halves of kan a_2HpkpfIfq and kan a_2I6h18OU6, which pull in opposite directions and
/// settle here. Zeno no longer fills a machine it has not been asked to fill - the rule that
/// gave every machine a column of its own is gone, and with it the devenv shell that appeared
/// over ssh a moment after you closed the last one. What replaces it is a way in: the machine
/// is listed whether or not it holds anything, and one request gives it a pane.
///
/// The request is the one the machine's row in the agent list sends, and the one
/// `zeno tab new --daemon <id>` sends from a script.
#[test]
fn a_machine_that_has_never_held_a_pane_is_left_alone_until_it_is_asked_for() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_and_an_untouched_devenv();

    until(
        "the laptop to reach the list, so the window has settled on something",
        || pane_on("laptop").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    assert!(
        panes(&devenv).is_empty(),
        "the untouched machine was given a pane nobody asked for: {:?}",
        panes(&devenv)
    );

    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        daemon_id: "devenv".to_string(),
        ..CreateTab::default()
    })));
    until(
        "the machine that was asked for to be given a pane",
        || panes(&devenv).len() == 1,
        || format!("the devenv holds {:?}", panes(&devenv)),
    );
    until(
        "the window to list the pane it made there",
        || panes_on("devenv").len() == 1,
        || format!("the list holds {:?}", rows()),
    );
    // The laptop is untouched by any of it: asking for one machine must not fill another.
    assert_eq!(panes(&laptop).len(), 1, "the laptop was given a pane it did not need");
}

/// `zeno pane new --daemon <id>`, which is the same reach from a script.
///
/// The machine is named and the keyboard is somewhere else, so the pane that gets split has to
/// be the one *that machine's* region has the keyboard on. Taking the window's own keyboard
/// pane and sending it to the named machine is the defect kan a_2Hwef7lQT was about, and
/// `--daemon` is the one caller that produces that combination on purpose.
#[test]
fn a_split_asked_for_by_machine_lands_on_that_machine() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    put_the_keyboard_back(&on_devenv);

    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        daemon_id: "laptop".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the laptop to hold one more pane than it did",
        || panes(&laptop).len() == before + 1,
        || format!("the laptop holds {:?}", panes(&laptop)),
    );
    assert_eq!(
        panes(&devenv).len(),
        elsewhere,
        "naming the laptop split a pane on the devenv, which is where the keyboard was"
    );
}

#[test]
fn a_split_action_uses_its_machine_argument() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());
    let run = |args_json: &str| {
        request::Payload::RunAction(zeno::proto::RunAction {
            action: "core.split_down".to_string(),
            pane: on_laptop.clone(),
            args_json: args_json.to_string(),
            ..Default::default()
        })
    };
    let reason = refusal(run(r#"{"machine":"offline"}"#));
    assert!(reason.contains("offline"), "{reason}");
    assert_eq!((panes(&laptop).len(), panes(&devenv).len()), (before, elsewhere));
    assert_ok(&answer(run(r#"{"machine":"devenv"}"#)));
    assert_eq!((panes(&laptop).len(), panes(&devenv).len()), (before, elsewhere + 1));
}

/// A pane split onto another machine lands beside the pane that was split, in its tab.
///
/// What right-clicking a laptop pane and picking the devenv asks for. Naming the machine alone
/// would split whichever devenv pane its region has the keyboard on, which is in another tab
/// here - so the machine travels beside the pane in a field of its own. The first split makes
/// the devenv a part of the laptop's tab; the second splits that part rather than adding
/// another, because a tab holds one region per machine.
#[test]
fn a_split_onto_another_machine_joins_the_split_panes_tab() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");
    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());

    let first = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "right".to_string(),
        take_focus: true,
        ..SplitPane::default()
    })));
    until(
        "the new devenv pane to join the laptop's tab",
        || tab_holding(&first) == Some(tab.clone()),
        || format!("{tab} spans {:?}, and the list holds {:?}", machines_of(&tab), rows()),
    );
    assert_eq!(machines_of(&tab), ["laptop", "devenv"], "the devenv did not join at the end");
    assert_eq!(panes(&laptop).len(), before, "a split onto the devenv made a laptop pane");
    assert_eq!(panes(&devenv).len(), elsewhere + 1);
    until(
        "the keyboard to follow the new pane onto the devenv",
        || keyboard() == Some(("devenv".to_string(), first.clone())),
        || format!("the keyboard is on {:?}", keyboard()),
    );

    let second = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the second devenv pane to join the same tab",
        || tab_holding(&second) == Some(tab.clone()),
        || format!("the list holds {:?}", rows()),
    );
    assert_eq!(
        machines_of(&tab),
        ["laptop", "devenv"],
        "a second split onto the devenv gave the tab a second devenv part"
    );
    assert_eq!(panes(&devenv).len(), elsewhere + 2);
    // Beside the pane split, not in the devenv's part: the tab is one tree over both machines.
    let wanted = format!("columns(rows({on_laptop}@laptop, {second}@devenv), {first}@devenv)");
    until(
        "the second devenv pane to go below the laptop pane it was split from",
        || drawn(&tab).as_deref() == Some(wanted.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );
}

/// A tab stays where it was in the window's list when a pane from the other machine is split into
/// it, as the card that reported it did: a pane from the other machine below one of the tab's own,
/// and then one beside that. The tab is not first, so a jump to first shows.
#[test]
fn a_tab_keeps_its_place_when_a_pane_from_another_machine_joins_it() {
    a_join_keeps_the_tabs_place(false);
}

/// The same, with the machine the tab is on running a daemon from before a tab could span
/// machines, so the new pane joins as a part of its own.
#[test]
fn a_tab_keeps_its_place_when_another_machine_joins_it_as_a_part_of_its_own() {
    a_join_keeps_the_tabs_place(true);
}

fn a_join_keeps_the_tabs_place(devenv_before_spanning: bool) {
    let _turn = zeno::testing::fresh_session();
    if devenv_before_spanning {
        zeno::testing::treat_as_before_spanning("devenv");
    }
    let TwoMachines { laptop, devenv } =
        two_machines_after(Devenv::HoldingAPane, |laptop, devenv| {
            for more in ["1", "2"] {
                make(
                    &mut laptop.connect(),
                    create(&format!("p1laptop0{more}"), in_new_tab(&format!("t1laptop0{more}"))),
                );
            }
            make(&mut devenv.connect(), create("p1devenv01", in_new_tab("t1devenv01")));
        });
    until(
        "both machines' tabs to reach the list",
        || order().len() == 5,
        || format!("the list holds {:?}", order()),
    );
    let (before, on_devenv) = (order(), "p1devenv01".to_string());
    let tab = tab_holding(&on_devenv).expect("the list says which tab holds each pane");
    let at = before.iter().position(|held| held == &tab).expect("listed");
    assert!(at > 0, "{tab} is first of {before:?}, so a jump to first would not show");

    let first = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_devenv.clone(),
        new_pane_daemon_id: "laptop".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the new laptop pane to join the devenv's tab",
        || tab_holding(&first) == Some(tab.clone()),
        || format!("{tab} spans {:?}, and the list holds {:?}", machines_of(&tab), rows()),
    );
    assert_eq!(order(), before, "joining a pane from another machine moved the tab");

    let second = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: first.clone(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the second pane to join the same tab",
        || tab_holding(&second) == Some(tab.clone()),
        || format!("the list holds {:?}", rows()),
    );
    assert_eq!(order(), before, "a second pane beside the first moved the tab");
    assert_eq!((panes(&laptop).len(), panes(&devenv).len()), (5, 2));
}

/// A pane put on another machine to the left of the pane split is drawn to its left, as a split
/// on one machine would be.
#[test]
fn a_split_onto_another_machine_to_the_left_goes_left_of_the_pane_split() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    let joined = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "left".to_string(),
        take_focus: true,
        ..SplitPane::default()
    })));
    let wanted = format!("columns({joined}@devenv, {on_laptop}@laptop)");
    until(
        "the devenv's pane to be drawn left of the laptop's",
        || drawn(&tab).as_deref() == Some(wanted.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );
    until(
        "the keyboard to follow the new pane onto the devenv",
        || keyboard() == Some(("devenv".to_string(), joined.clone())),
        || format!("the keyboard is on {:?}", keyboard()),
    );
}

/// `zeno pane new --daemon devenv --down` from a laptop pane puts the devenv's pane below it:
/// one tab interleaving two machines, which each machine keeps whole, its own pane and the
/// other's (MIP-8, section 6; Fencil: spanning-tab-merge-and-window-writes). Then the two are moved
/// about as any two panes are: dropped on
/// another's edge, and traded.
#[test]
fn a_pane_made_on_another_machine_goes_below_the_pane_it_was_made_from() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    let below = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "down".to_string(),
        take_focus: true,
        ..SplitPane::default()
    })));
    let wanted = format!("rows({on_laptop}@laptop, {below}@devenv)");
    until(
        "the devenv's pane to be drawn below the laptop's",
        || drawn(&tab).as_deref() == Some(wanted.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );
    until(
        "both machines to keep the tab whole",
        || {
            copy_of(&laptop, &tab) == Some(format!("[{on_laptop}/~{below}@devenv 0.50]"))
                && copy_of(&devenv, &tab) == Some(format!("[~{on_laptop}@laptop/{below} 0.50]"))
        },
        || {
            format!(
                "the laptop keeps {:?} and the devenv {:?}",
                copy_of(&laptop, &tab),
                copy_of(&devenv, &tab)
            )
        },
    );
    until(
        "the keyboard to follow the new pane onto the devenv",
        || keyboard() == Some(("devenv".to_string(), below.clone())),
        || format!("the keyboard is on {:?}", keyboard()),
    );

    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        daemon_id: "devenv".to_string(),
        pane_id: below.clone(),
        onto_pane_id: on_laptop.clone(),
        side: "right".to_string(),
        ..ArrangePane::default()
    })));
    let beside = format!("columns({on_laptop}@laptop, {below}@devenv)");
    until(
        "the devenv's pane, dropped on the laptop pane's right edge, to go to its right",
        || drawn(&tab).as_deref() == Some(beside.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );

    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: below.clone(),
        onto_pane_id: on_laptop.clone(),
        ..ArrangePane::default()
    })));
    let traded = format!("columns({below}@devenv, {on_laptop}@laptop)");
    until(
        "the two panes to trade places",
        || drawn(&tab).as_deref() == Some(traded.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );
    assert_eq!(tabs(&laptop), 1, "the laptop grew a tab it was not asked for");
    assert_eq!(tabs(&devenv), 2, "the devenv holds its own tab and its part of the laptop's");
}

/// A floating pane has no place in the split tree for anything to go beside, whichever machine the
/// new pane is for, so the refusal says it floats rather than that the tab does not hold it.
#[test]
fn a_split_of_a_floating_pane_onto_another_machine_is_refused_as_floating() {
    let _turn = zeno::testing::fresh_session();
    let machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    assert_ok(&answer(request::Payload::SetFloatingPane(SetFloatingPane {
        pane_id: SPAN_A.to_string(),
        tab_id: SPANNING_TAB.to_string(),
        change: Some(set_floating_pane::Change::Float(zeno::proto::CenteredFloat {})),
        ..SetFloatingPane::default()
    })));
    let before = panes(&machines.devenv).len();

    for onto in ["laptop", "devenv"] {
        let reason = refusal(request::Payload::SplitPane(SplitPane {
            pane_id: SPAN_A.to_string(),
            new_pane_daemon_id: onto.to_string(),
            side: "right".to_string(),
            ..SplitPane::default()
        }));
        assert!(reason.contains("split beside a tiled pane"), "onto the {onto}: {reason}");
    }
    assert_eq!(panes(&machines.devenv).len(), before, "a refused split made a pane");
}

/// A pane dropped on a row on another machine in another tab joins that tab beside the row's
/// pane, and one moved into a tab by name goes in as a column at the right of the tab's whole
/// tree, where a second machine's region used to go.
#[test]
fn a_pane_moved_into_another_machines_tab_goes_beside_the_pane_or_at_the_right() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    let below = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv.clone(),
        onto_pane_id: below.clone(),
        ..ArrangePane::default()
    })));
    let joined = format!("rows({on_laptop}@laptop, columns({below}@laptop, {on_devenv}@devenv))");
    until(
        "the devenv's pane to join the tab behind the row it was dropped on",
        || drawn(&tab).as_deref() == Some(joined.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );

    let other = made(answer(request::Payload::CreateTab(CreateTab {
        daemon_id: "devenv".to_string(),
        ..CreateTab::default()
    })));
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: other.clone(),
        tab_id: tab.clone(),
        ..ArrangePane::default()
    })));
    let column = format!("columns({joined}, {other}@devenv)");
    until(
        "the pane put in the tab by name to go in as a column at its right",
        || drawn(&tab).as_deref() == Some(column.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );
}

#[test]
fn a_canvas_can_split_below_a_pane_on_another_machine_and_take_focus() {
    use zeno::proto::{CanvasDocument, CanvasKind, OpenCanvas, WriteCanvas, open_canvas};

    let _turn = zeno::testing::fresh_session();
    let machines = a_window_showing_two_machines();
    let laptop = pane_on("laptop").expect("the fixture waited for it");
    put_the_keyboard_on(&laptop);
    let tab = tab_holding(&laptop).expect("the tab holding the laptop pane");
    let document = |body: &str| CanvasDocument {
        kind: CanvasKind::Markdown.into(),
        body: body.as_bytes().to_vec(),
        ..CanvasDocument::default()
    };
    let opened = request::Payload::OpenCanvas(OpenCanvas {
        placement: Some(open_canvas::Placement::Beside(open_canvas::Beside {
            pane_id: laptop.clone(),
            new_pane_daemon_id: "devenv".into(),
            side: "down".into(),
            ratio: 0.5,
            ..open_canvas::Beside::default()
        })),
        document: Some(document("original")),
        take_focus: true,
        ..OpenCanvas::default()
    });
    let asked = |payload| {
        let mut request = Request::new(payload);
        request.from_pane.clone_from(&laptop);
        let reply = zeno::dispatch(&request.encode_to_vec());
        Response::decode(reply.as_slice()).expect("the window answered")
    };
    let canvas = made(asked(opened));
    let written = asked(request::Payload::WriteCanvas(WriteCanvas {
        document: Some(document("from the laptop")),
        ..WriteCanvas::default()
    }));
    assert!(
        matches!(written.payload, Some(response::Payload::CanvasWritten(written)) if written.revision == 2)
    );
    let arranged = format!("rows({laptop}@laptop, {canvas}@devenv)");
    until(
        "the devenv canvas to split below the laptop pane and take the keyboard",
        || {
            drawn(&tab).as_deref() == Some(arranged.as_str())
                && keyboard() == Some(("devenv".to_string(), canvas.clone()))
        },
        || format!("{tab} is drawn as {:?} and the keyboard is on {:?}", drawn(&tab), keyboard()),
    );
    let panes = zeno_harness::requests::snapshot(&mut machines.devenv.connect()).panes;
    let held = panes.iter().find(|pane| pane.pane == canvas).unwrap().canvas().unwrap();
    assert_eq!(held.opened_by.as_deref(), Some(laptop.as_str()));
}

/// A canvas's page acts only on panes its own daemon holds. A pane the window shows from
/// another machine is refused by id and by name, in words that say where it is, where the same
/// action picked from the omni bar would be carried there.
#[test]
fn a_canvas_page_cannot_act_on_a_pane_on_another_machine() {
    use zeno::proto::{
        CanvasBridgeCall, CanvasDocument, CanvasKind, OpenCanvas, canvas_bridge_call, open_canvas,
    };

    let _turn = zeno::testing::fresh_session();
    let _machines = a_window_showing_two_machines();
    let laptop = pane_on("laptop").expect("the fixture waited for it");
    let devenv = pane_on("devenv").expect("the fixture waited for it");
    let mut open = Request::new(request::Payload::OpenCanvas(OpenCanvas {
        placement: Some(open_canvas::Placement::Beside(open_canvas::Beside {
            pane_id: laptop.clone(),
            side: "right".into(),
            ratio: 0.5,
            ..open_canvas::Beside::default()
        })),
        document: Some(CanvasDocument {
            kind: CanvasKind::Html.into(),
            body: b"<button>Send</button>".to_vec(),
            ..CanvasDocument::default()
        }),
        ..OpenCanvas::default()
    }));
    open.from_pane.clone_from(&laptop);
    let opened = Response::decode(zeno::dispatch(&open.encode_to_vec()).as_slice()).unwrap();
    let canvas = made(opened);

    let about = |pane: &str| {
        refusal(request::Payload::CanvasBridgeCall(CanvasBridgeCall {
            daemon_id: "laptop".into(),
            pane_id: canvas.clone(),
            call: Some(canvas_bridge_call::Call::Action(canvas_bridge_call::Action {
                action: "fixture.who".into(),
                args_json: String::new(),
                pane: Some(pane.into()),
            })),
        }))
    };
    let elsewhere = |pane: &str| format!("pane {pane} is on devenv, outside this canvas's reach");
    until(
        "the window to hold the canvas",
        || about(&devenv) == elsewhere(&devenv),
        || about(&devenv),
    );
    assert_eq!(about(ON_DEVENV), elsewhere(ON_DEVENV));
    assert_eq!(about("nowhere"), "no pane called nowhere");
}

#[test]
fn a_closed_pane_reopens_in_its_spanning_tab() {
    use zeno::proto::{ReadClosedPanes, ReopenPane};

    let _turn = zeno::testing::fresh_session();
    let machines = a_window_showing_two_machines();
    let local = pane_on("laptop").expect("the laptop pane");
    let tab = tab_holding(&local).expect("the laptop pane's tab");
    let remote = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: local.clone(),
        new_pane_daemon_id: "devenv".into(),
        side: "down".into(),
        ratio: 0.7,
        ..SplitPane::default()
    })));
    let both = format!("rows({local}@laptop, {remote}@devenv)");
    until(
        "the two panes to share a tab",
        || drawn(&tab).as_ref() == Some(&both),
        || format!("{} holds {:?}", tab, drawn(&tab)),
    );
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: remote.clone(),
        daemon_id: "devenv".into(),
        ..Default::default()
    })));
    let ready_to_reopen = || {
        let listed = answer(request::Payload::ReadClosedPanes(ReadClosedPanes::default()));
        matches!(listed.payload, Some(response::Payload::ClosedPanes(panes))
            if panes.panes.iter().any(|pane| pane.pane_id == remote))
    };
    let alone = format!("{local}@laptop");
    until(
        "the shared tab to lose its remote pane and the pane to be reopenable",
        || drawn(&tab).as_ref() == Some(&alone) && ready_to_reopen(),
        || format!("{} holds {:?}, can reopen: {}", tab, drawn(&tab), ready_to_reopen()),
    );
    let reopened = answer(request::Payload::ReopenPane(ReopenPane {
        pane: remote.clone(),
        ..ReopenPane::default()
    }));
    assert!(matches!(reopened.payload, Some(response::Payload::Reopened(_))), "{reopened:?}");
    until(
        "the reopened pane to split its old tab again",
        || drawn(&tab).as_ref() == Some(&both),
        || {
            format!(
                "{} holds {:?}, the reopened pane is in {:?}",
                tab,
                drawn(&tab),
                tab_holding(&remote)
            )
        },
    );
    until(
        "both daemons to keep the reopened pane in the old tab",
        || {
            [&machines.laptop, &machines.devenv]
                .into_iter()
                .all(|daemon| copy_of(daemon, &tab).is_some_and(|tree| tree.contains(&remote)))
        },
        || {
            format!(
                "copies: {:?}, {:?}",
                copy_of(&machines.laptop, &tab),
                copy_of(&machines.devenv, &tab)
            )
        },
    );
}

#[test]
fn a_closed_pane_reopens_alone_when_its_spanning_tab_has_an_unreachable_machine() {
    use zeno::proto::ReopenPane;

    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, mut devenv } = a_window_showing_two_machines();
    let local = pane_on("laptop").expect("the laptop pane");
    let tab = tab_holding(&local).expect("the laptop pane's tab");
    let remote = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: local.clone(),
        new_pane_daemon_id: "devenv".into(),
        side: "down".into(),
        ..SplitPane::default()
    })));
    let both = format!("rows({local}@laptop, {remote}@devenv)");
    until(
        "the two panes to share a tab",
        || drawn(&tab).as_ref() == Some(&both),
        || format!("{tab} holds {:?}", drawn(&tab)),
    );
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: local.clone(),
        daemon_id: "laptop".into(),
        ..Default::default()
    })));
    let alone = format!("{remote}@devenv");
    until(
        "the remote machine alone to hold the old tab",
        || drawn(&tab).as_ref() == Some(&alone),
        || format!("{tab} holds {:?}", drawn(&tab)),
    );
    devenv.kill();
    until(
        "the remote machine to become unreachable",
        || {
            let reply = answer(request::Payload::ReadWindow(ReadWindow::default()));
            matches!(reply.payload, Some(response::Payload::Window(window))
                if window.daemons.iter().any(|machine|
                    machine.daemon_id == "devenv" && machine.state == "stale"))
        },
        || "the window still has a connection to the stopped daemon".into(),
    );
    let reopened = answer(request::Payload::ReopenPane(ReopenPane {
        pane: local.clone(),
        ..ReopenPane::default()
    }));
    assert!(matches!(reopened.payload, Some(response::Payload::Reopened(_))), "{reopened:?}");
    let fresh = tab_holding(&local).expect("the reopened pane has a tab");
    assert_ne!(fresh, tab);
    assert_eq!(copy_of(&laptop, &fresh).as_deref(), Some(local.as_str()));
    let problems = PROBLEMS.lock().unwrap();
    let notice = problems
        .as_ref()
        .and_then(|list| list.problems.iter().find(|problem| problem.key == "pane.reopen"))
        .expect("a notice explains where the pane reopened");
    assert!(notice.detail.contains("devenv is unreachable"), "{notice:?}");
}

/// A machine on a daemon from before a tab could span machines keeps a tab the old way: a pane
/// made there joins the tab as that machine's part, beside the others, and a pane cannot be
/// dropped beside another machine's.
#[test]
fn a_machine_too_old_for_spanning_trees_joins_a_tab_as_a_part_of_its_own() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::treat_as_before_spanning("devenv");
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    let joined = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    let side_by_side = format!("columns({on_laptop}@laptop, {joined}@devenv)");
    until(
        "the devenv to join the tab beside the laptop's part",
        || drawn(&tab).as_deref() == Some(side_by_side.as_str()),
        || format!("{tab} is drawn as {:?}", drawn(&tab)),
    );

    let refused = refusal(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv,
        onto_pane_id: on_laptop,
        side: "down".to_string(),
        ..ArrangePane::default()
    }));
    assert!(refused.contains("older than this Zeno"), "the refusal said: {refused}");
}

/// A tab's tree as the window draws it, from the layouts it publishes for every tab.
fn drawn(tab: &str) -> Option<String> {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow { layout: true })).payload
    else {
        return None;
    };
    let layout = window.layouts.into_iter().find(|layout| layout.tab_id == tab)?;
    Some(crate::view::shape(&layout.tree?))
}

/// The whole tree a daemon keeps for a tab, other machines' panes included.
fn copy_of(daemon: &Daemon, tab: &str) -> Option<String> {
    let snapshot = snapshot(daemon);
    let held = snapshot.tabs.into_iter().find(|held| held.tab == tab)?;
    Some(shape(held.root.as_ref()?))
}

/// A pane put on another machine opens at the text size of the pane that was split, as any split
/// does - not at the size of whichever pane had the keyboard, which is what `zeno pane new
/// --pane X --daemon devenv` got when X was not the keyboard's pane.
#[test]
fn a_split_onto_another_machine_takes_the_split_panes_text_size() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    put_the_keyboard_on(&on_laptop);

    let sized = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        side: "right".to_string(),
        take_focus: true,
        ..SplitPane::default()
    })));
    until(
        "the keyboard to follow the split",
        || keyboard().map(|(_, pane)| pane) == Some(sized.clone()),
        || format!("the keyboard is on {:?}", keyboard()),
    );
    for _ in 0..2 {
        assert_ok(&answer(request::Payload::AdjustFontSize(AdjustFontSize {
            change: "larger".to_string(),
        })));
    }
    put_the_keyboard_on(&on_laptop);
    let size = font_size_of(&sized).expect("the sized pane is on screen");
    assert_ne!(Some(size), font_size_of(&on_laptop), "the two laptop panes are the same size");

    let joined = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: sized.clone(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the devenv pane to open at the split pane's size",
        || font_size_of(&joined) == Some(size),
        || {
            format!(
                "{joined} is at {:?}, the split pane at {size}, the keyboard's at {:?}",
                font_size_of(&joined),
                font_size_of(&on_laptop)
            )
        },
    );
}

/// Naming the split pane's own machine as the one to put the new pane on is an ordinary split.
///
/// The menu lists every attached machine, including the pane's own, and picking that one must
/// not make the tab grow a region.
#[test]
fn a_split_onto_the_panes_own_machine_is_an_ordinary_split() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");
    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());

    let split = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop,
        new_pane_daemon_id: "laptop".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the new pane to reach the laptop's tab",
        || tab_holding(&split) == Some(tab.clone()),
        || format!("the list holds {:?}", rows()),
    );
    assert_eq!(machines_of(&tab), ["laptop"]);
    assert_eq!(panes(&laptop).len(), before + 1);
    assert_eq!(panes(&devenv).len(), elsewhere);
}

/// A machine to put the new pane on that this window does not follow, refused by name - the
/// same refusal naming the machine alone gets, for the same typo.
#[test]
fn a_split_onto_a_machine_this_window_is_not_following_is_refused_by_name() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());

    let reason = refusal(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop,
        new_pane_daemon_id: "typo".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    }));
    for expected in ["typo", "laptop", "devenv"] {
        assert!(
            reason.contains(expected),
            "a refusal for a machine that is not there should name it and the ones that are, \
             and did not mention {expected}: {reason}"
        );
    }
    assert_eq!(panes(&laptop).len(), before, "a refused split reached the laptop anyway");
    assert_eq!(panes(&devenv).len(), elsewhere, "a refused split reached the devenv anyway");
}

/// The pane a request made, out of its answer.
fn made(response: Response) -> String {
    match response.payload {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("expected the new pane's name, got {other:?}"),
    }
}

/// The panes of one tab are one history, whichever machine each runs on.
#[test]
fn closing_panes_goes_back_through_the_ones_used_before_on_either_machine() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let first = pane_on("laptop").expect("the fixture waited for it");
    put_the_keyboard_on(&first);
    let split = |from: &str, onto: &str| {
        let pane = made(answer(request::Payload::SplitPane(SplitPane {
            pane_id: from.to_string(),
            side: "right".into(),
            new_pane_daemon_id: onto.into(),
            take_focus: true,
            ..SplitPane::default()
        })));
        until(
            "the keyboard to follow the split",
            || keyboard() == Some((onto.to_string(), pane.clone())),
            || format!("the keyboard is on {:?}", keyboard()),
        );
        pane
    };
    let second = split(&first, "laptop");
    let far = split(&second, "devenv");
    let farther = split(&far, "devenv");
    let last = split(&farther, "laptop");

    for (closed, on, then, then_on) in [
        (&last, "laptop", &farther, "devenv"),
        (&farther, "devenv", &far, "devenv"),
        (&far, "devenv", &second, "laptop"),
        (&second, "laptop", &first, "laptop"),
    ] {
        assert_ok(&answer(request::Payload::ClosePane(ClosePane {
            pane_id: closed.clone(),
            daemon_id: on.into(),
            ..Default::default()
        })));
        until(
            "the keyboard to go back to the pane used before",
            || keyboard() == Some((then_on.to_string(), then.clone())),
            || format!("the keyboard is on {:?}, not {then}", keyboard()),
        );
    }
}

/// A machine name that reaches no machine, refused by name.
///
/// `--daemon` is the first field a person types a machine into, so a typo in one is a thing
/// that will happen. Without this it reaches the backend and comes back as "which is a bug in
/// the core rather than a state to recover from", which sends somebody looking for a bug in
/// Zeno instead of at what they typed.
#[test]
fn a_machine_this_window_is_not_following_is_refused_by_name() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();

    let reason = refusal(request::Payload::SplitPane(SplitPane {
        daemon_id: "typo".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    }));
    for expected in ["typo", "laptop", "devenv"] {
        assert!(
            reason.contains(expected),
            "a refusal for a machine that is not there should name it and the ones that are, \
             and did not mention {expected}: {reason}"
        );
    }
}

/// A pane and a machine that disagree, refused rather than resolved either way.
///
/// The CLI cannot send this - `--pane` beside `--daemon` fills `new_pane_daemon_id`, the tests
/// above - and the window cannot either, because a click reads both off one view. The socket
/// has neither guard, and this project treats it as a surface equal to the other two.
///
/// Refusing matters more than which one would have won. Acting on the machine sends the
/// laptop's pane to the devenv, and the devenv answers "holds no pane called ..., most likely
/// it closed while this was in flight" - a race blamed for a caller's mistake, and the exact
/// sentence a_2Hwef7lQT was about.
#[test]
fn a_pane_and_a_machine_that_disagree_are_refused() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let (before, elsewhere) = (panes(&laptop).len(), panes(&devenv).len());

    let reason = refusal(request::Payload::SplitPane(SplitPane {
        daemon_id: "devenv".to_string(),
        pane_id: on_laptop.clone(),
        side: "right".to_string(),
        ..SplitPane::default()
    }));

    for expected in [on_laptop.as_str(), "laptop", "devenv"] {
        assert!(
            reason.contains(expected),
            "a refusal should name the pane, the machine holding it and the one that was \
             asked for, and did not mention {expected}: {reason}"
        );
    }
    assert_eq!(panes(&laptop).len(), before, "a refused split reached the laptop anyway");
    assert_eq!(panes(&devenv).len(), elsewhere, "a refused split reached the devenv anyway");
}

fn put_the_keyboard_back(on_devenv: &str) {
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: String::new(),
        pane_id: on_devenv.to_string(),
        without_waiting: false,
    })));
    until(
        "the keyboard to be back on the devenv",
        || keyboard() == Some(("devenv".to_string(), on_devenv.to_string())),
        || format!("the keyboard is on {:?}", keyboard()),
    );
}

// --- what the core has published -------------------------------------------------------

/// The last list of everything the daemons hold, which is what a sidebar row comes from.
static ROSTER: Mutex<Option<RosterChanged>> = Mutex::new(None);

/// The last view, for the questions only the window can answer - the keyboard, and a zoom.
static VIEW: Mutex<Option<zeno::proto::ViewChanged>> = Mutex::new(None);

/// The last list of problems, for what a config saved while the window runs could not do.
static PROBLEMS: Mutex<Option<zeno::proto::ProblemsChanged>> = Mutex::new(None);

fn watch() {
    *PROBLEMS.lock().expect("a panicking reader poisoned the problems") = None;
    *ROSTER.lock().expect("a panicking reader poisoned the roster") = None;
    *VIEW.lock().expect("a panicking reader poisoned the view") = None;
    zeno::ffi::zeno_set_event_callback(Some(note));
}

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    match Event::decode(bytes) {
        Ok(Event { payload: Some(event::Payload::RosterChanged(roster)), .. }) => {
            *ROSTER.lock().expect("a panicking reader poisoned the roster") = Some(roster);
        }
        Ok(Event { payload: Some(event::Payload::ViewChanged(view)), .. }) => {
            *VIEW.lock().expect("a panicking reader poisoned the view") = Some(view);
        }
        Ok(Event { payload: Some(event::Payload::ProblemsChanged(problems)), .. }) => {
            *PROBLEMS.lock().expect("a panicking reader poisoned the problems") = Some(problems);
        }
        _ => {}
    }
}

/// Every listed pane, as the machine holding it, the name somebody gave it, and Zeno's name.
fn rows() -> Vec<(String, String, String)> {
    ROSTER
        .lock()
        .expect("a panicking reader poisoned the roster")
        .as_ref()
        .into_iter()
        .flat_map(|roster| roster.tabs.iter())
        .flat_map(|tab| {
            tab.panes
                .iter()
                .map(|pane| (pane.daemon_id.clone(), pane.given_name.clone(), pane.pane_id.clone()))
        })
        .collect()
}

/// What Zeno calls the one pane this fixture gave `daemon`, once the core has listed it.
fn pane_on(daemon: &str) -> Option<String> {
    let given = if daemon == "laptop" { ON_LAPTOP } else { ON_DEVENV };
    rows()
        .into_iter()
        .find_map(|(held, name, pane)| (held == daemon && name == given).then_some(pane))
}

/// How far a pane's text is from the configured size, while the window shows it.
fn font_size_of(pane: &str) -> Option<i32> {
    let view = VIEW.lock().expect("a panicking reader poisoned the view").clone()?;
    crate::view::find_pane(&view, pane).map(|held| held.font_size_offset)
}

fn put_the_keyboard_on(pane: &str) {
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: pane.to_string(),
        ..FocusPane::default()
    })));
    until(
        "the keyboard to reach the pane asked for",
        || keyboard().map(|(_, held)| held).as_deref() == Some(pane),
        || format!("the keyboard is on {:?}", keyboard()),
    );
}

/// Which tab the list says holds this pane.
fn tab_holding(pane: &str) -> Option<String> {
    rows_by_tab().into_iter().find_map(|(tab, held)| (held == pane).then_some(tab))
}

/// The tabs the list holds, in the order it lists them.
fn order() -> Vec<String> {
    ROSTER
        .lock()
        .expect("a panicking reader poisoned the roster")
        .as_ref()
        .into_iter()
        .flat_map(|roster| roster.tabs.iter())
        .map(|tab| tab.tab_id.clone())
        .collect()
}

/// The machines the list says a tab holds panes on, in the order its regions sit.
fn machines_of(tab: &str) -> Vec<String> {
    ROSTER
        .lock()
        .expect("a panicking reader poisoned the roster")
        .as_ref()
        .into_iter()
        .flat_map(|roster| roster.tabs.iter())
        .filter(|held| held.tab_id == tab)
        .flat_map(|held| held.daemon_ids.clone())
        .collect()
}

/// One (tab, pane) pair per pane the list holds.
fn rows_by_tab() -> Vec<(String, String)> {
    ROSTER
        .lock()
        .expect("a panicking reader poisoned the roster")
        .as_ref()
        .into_iter()
        .flat_map(|roster| roster.tabs.iter())
        .flat_map(|tab| tab.panes.iter().map(|pane| (tab.tab_id.clone(), pane.pane_id.clone())))
        .collect()
}

/// Every pane the list holds for one machine, by Zeno's name for it.
fn panes_on(daemon: &str) -> Vec<String> {
    rows().into_iter().filter(|(held, ..)| held == daemon).map(|(_, _, pane)| pane).collect()
}

/// Which machine the window's keyboard is on, and which of its panes.
fn keyboard() -> Option<(String, String)> {
    let view = VIEW.lock().expect("a panicking reader poisoned the view").clone()?;
    let pane = crate::view::keyboard_pane(&view)?;
    Some((crate::view::daemon_of(&view, &pane)?, pane))
}

/// The pane the tab on screen is zoomed on, when there is one and it runs on this machine.
fn zoomed_on(daemon: &str) -> Option<String> {
    let view = VIEW.lock().expect("a panicking reader poisoned the view").clone()?;
    let zoomed = Some(view.zoomed_pane_id.clone()).filter(|pane| !pane.is_empty())?;
    (crate::view::daemon_of(&view, &zoomed)? == daemon).then_some(zoomed)
}

fn read_pane(pane: &str) -> PaneText {
    match answer(request::Payload::ReadPane(ReadPane {
        pane_id: pane.to_string(),
        ..ReadPane::default()
    }))
    .payload
    {
        Some(response::Payload::PaneText(text)) => text,
        other => panic!("expected the text of {pane}, got {other:?}"),
    }
}

// --- what each daemon says it holds ----------------------------------------------------

fn snapshot(daemon: &Daemon) -> daemon_proto::Snapshot {
    zeno_harness::requests::snapshot(&mut daemon.connect())
}

fn tabs(daemon: &Daemon) -> usize {
    snapshot(daemon).tabs.len()
}

/// Every pane this daemon holds, in the order it lists them.
fn panes(daemon: &Daemon) -> Vec<String> {
    snapshot(daemon).panes.into_iter().map(|pane| pane.pane).collect()
}

fn label(daemon: &Daemon, pane: &str) -> String {
    snapshot(daemon)
        .panes
        .into_iter()
        .find(|held| held.pane == pane)
        .and_then(|held| held.name)
        .unwrap_or_default()
}

/// What a pane is showing, asked of the daemon that holds it.
fn screen(daemon: &Daemon, pane: &str) -> String {
    read_text(&mut daemon.connect(), pane, 0, 0).text
}

/// A pane name no machine holds, in a window showing two.
///
/// The request still goes - to whichever machine has the keyboard, because a pane another client
/// made on a daemon a moment ago is unknown to every mirror too, and refusing here would refuse
/// one that is about to be right. What must not survive is that machine's answer. It is correct on its own
/// terms and wrong where it lands: naming one machine while two are attached reads as "it
/// exists on the other one, and this went to the wrong machine", and blaming a race rules out
/// the far commoner cause, which is a name read off a window state that has moved on.
///
/// Its reporter spent a while proving a routing bug that does not exist (kan a_2IPgSY9mo). The
/// routing was fixed in a_2Hwef7lQT and is what the sweep above covers.
#[test]
fn a_pane_no_machine_holds_is_blamed_on_no_machine() {
    let _turn = zeno::testing::fresh_session();
    let _machines = a_window_showing_two_machines();

    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    put_the_keyboard_back(&on_devenv);

    let refused = refusal(request::Payload::FocusPane(FocusPane {
        daemon_id: String::new(),
        pane_id: "p000000000".to_string(),
        without_waiting: false,
    }));

    assert!(
        !refused.contains("devenv") && !refused.contains("laptop"),
        "the refusal names a machine, which reads as `it is on the other one`: {refused}"
    );
    assert!(
        refused.contains("no daemon this window is following holds a pane called p000000000"),
        "the refusal does not say that no machine holds it: {refused}"
    );
    assert!(
        refused.contains("older window"),
        "the refusal does not offer a stale name as a cause, which is the commoner one and the \
         reading the old message ruled out: {refused}"
    );
    assert!(
        refused.contains("zeno window"),
        "the refusal does not say how to find out what this window has: {refused}"
    );
}

#[test]
fn closing_a_pane_that_already_closed_does_not_blame_the_focused_machine() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    put_the_keyboard_back(&on_devenv);
    expect(&mut machines.laptop.connect(), close_request(&on_laptop), daemon_proto::Outcome::Done);
    until("the closed pane to leave the roster", || pane_on("laptop").is_none(), ());

    let refusals = [
        (on_laptop.as_str(), format!("{on_laptop} has closed")),
        ("nobody-here", "holds a pane called nobody-here".to_string()),
    ];
    for (pane_id, why) in refusals {
        let reason = refusal(request::Payload::ClosePane(ClosePane {
            pane_id: pane_id.to_string(),
            ..Default::default()
        }));
        assert!(reason.contains(&why), "{reason}");
        assert!(!reason.contains("devenv"), "{reason}");
    }
}

/// A pane a split has only just made can be typed into at once.
///
/// The shape `P=$(zeno pane new); zeno pane send --pane "$P"` runs: the send arrives the
/// moment the split has answered. A split returns with its pane already in the window's mirror,
/// because the daemon's events reach the mirror before the answer to the request that caused
/// them - so a pane named in a split's answer is one this window knows, and the send is not
/// mistaken for the stale name the test above is about.
///
/// Typing into it is the sharpest version - what `pane send` is *for* is reaching a pane no
/// region shows, so it asks nothing about what is on screen.
#[test]
fn a_pane_a_split_has_only_just_made_can_be_typed_into_at_once() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_window_showing_two_machines();
    let laptop = &machines.laptop;

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let made = match answer(request::Payload::SplitPane(SplitPane {
        daemon_id: String::new(),
        pane_id: on_laptop.clone(),
        side: "right".to_string(),
        ..SplitPane::default()
    }))
    .payload
    {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("expected the new pane's name, got {other:?}"),
    };

    // Immediately, before waiting for anything: a window that did not yet know the pane would
    // come back with the sentence the test above asserts.
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        daemon_id: String::new(),
        pane_id: made.clone(),
        text: SENT.to_string(),
        enter: false,
        confirm: false,
        ..Default::default()
    })));
    until(
        "the text to reach the pane that was just made",
        || screen(laptop, &made).contains(SENT),
        || format!("the new pane shows {:?}", screen(laptop, &made)),
    );
}

/// One tab holding a laptop pane beside a devenv pane, which is what MIP-2 stage four is for.
///
/// The one arrangement that crosses machines, and the one thing in Zeno that no daemon can be
/// told: neither of these knows the other exists, so the grouping is one tab name held on both
/// daemons, and only Zeno reads the two as one tab. What it takes is one request naming a
/// tab. The pane stays on its own machine, because it is a process, and what moves is which tab
/// it belongs to.
///
/// Asserted from the agent list rather than from either daemon, because neither daemon can
/// answer it. The laptop sees one tab with one pane and so does the devenv; only the window sees
/// one tab with two.
#[test]
fn a_tab_can_hold_panes_from_two_machines() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let laptop_tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");
    assert_ne!(
        tab_holding(&on_devenv),
        Some(laptop_tab.clone()),
        "the two machines' panes are in one tab before anything grouped them"
    );

    // The devenv's pane, into the laptop's tab. Named by the tab and nothing inside it, which
    // is what separates this from a drag onto a row - that orders two panes in one tree, and a
    // tree is one machine's.
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv.clone(),
        tab_id: laptop_tab.clone(),
        ..ArrangePane::default()
    })));

    until(
        "the devenv's pane to join the laptop's tab",
        || tab_holding(&on_devenv) == Some(laptop_tab.clone()),
        || {
            format!(
                "the laptop's tab is {laptop_tab} holding {on_laptop}, and the list holds {:?}",
                rows()
            )
        },
    );
    assert_eq!(
        tab_holding(&on_laptop),
        Some(laptop_tab.clone()),
        "grouping took the laptop's own pane out of the tab it was in"
    );

    // Each machine still holds its own pane, and one tab of its own. A grouping that had moved
    // a process would show as a pane appearing on one machine and going from the other.
    assert_eq!(panes(&laptop).len(), 1, "the laptop's pane count moved");
    assert_eq!(panes(&devenv).len(), 1, "the devenv's pane count moved");
    assert_eq!(tabs(&laptop), 1, "the laptop grew a tab it was not asked for");
    assert_eq!(tabs(&devenv), 1, "the devenv grew a tab it was not asked for");

    // And the window says the tab is on both machines, which is the answer nothing else can
    // give: it is the only place the grouping is written down.
    until(
        "the list to say the tab spans both machines",
        || machines_of(&laptop_tab) == vec!["laptop".to_string(), "devenv".to_string()],
        || format!("the tab says it is on {:?}", machines_of(&laptop_tab)),
    );
}

/// A pane moved into a named tab on another machine makes that machine a part of the tab, and
/// the part takes the tab's name at once rather than at that machine's next reconnect.
///
/// Each machine holding part of a grouped tab keeps the name itself (MIP-3, section 2), so a
/// part left nameless is what another window reading only that machine shows - and what this
/// window shows too, once the laptop's panes close and the devenv's part is all that is left.
#[test]
fn a_new_part_of_a_tab_takes_its_name_and_opens_with_its_color() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv } = a_window_showing_two_machines();
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let laptop_tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    assert_ok(&answer(request::Payload::RenameTab(RenameTab {
        tab_id: laptop_tab.clone(),
        name: "work".to_string(),
        ..RenameTab::default()
    })));
    assert_ok(&answer(request::Payload::SetTabColor(SetTabColor {
        tab_id: laptop_tab.clone(),
        color: "cyan".to_string(),
        ..SetTabColor::default()
    })));
    let mut control = devenv.connect();
    expect(&mut control, subscribe_request(), daemon_proto::Outcome::Done);
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv,
        tab_id: laptop_tab.clone(),
        ..ArrangePane::default()
    })));

    let opened_color = |events: &[daemon_proto::Event]| {
        events.iter().find_map(|event| {
            let Some(daemon_proto::event::Event::TabOpened(opened)) = &event.event else {
                return None;
            };
            let tab = opened.tab.as_ref()?;
            (tab.tab == laptop_tab).then(|| tab.color.clone())
        })
    };
    let events = events_until(&mut control, "the new part of the tab to open", |events| {
        opened_color(events).is_some()
    });
    assert_eq!(
        opened_color(&events).flatten().and_then(|color| color.value).as_deref(),
        Some("cyan")
    );

    let devenv_label = || {
        snapshot(&devenv)
            .tabs
            .into_iter()
            .find(|tab| tab.tab == laptop_tab)
            .and_then(|tab| tab.label)
            .and_then(|label| label.text)
    };
    until(
        "the devenv's part of the tab to be called what the tab is called",
        || devenv_label().as_deref() == Some("work"),
        || format!("the devenv's part is labelled {:?}", devenv_label()),
    );
}

fn tab_color(daemon: &Daemon, tab: &str) -> Option<daemon_proto::TabColor> {
    snapshot(daemon).tabs.into_iter().find(|held| held.tab == tab)?.color
}

#[test]
fn a_new_tab_part_keeps_the_name_and_color_changed_before_the_last_part_closed() {
    move_to_a_new_tab_part_while_its_metadata_changes(false);
}

#[test]
fn edits_to_a_new_tab_part_win_over_pending_metadata() {
    move_to_a_new_tab_part_while_its_metadata_changes(true);
}

fn move_to_a_new_tab_part_while_its_metadata_changes(edit_new_part: bool) {
    let _turn = zeno::testing::fresh_session();
    let (TwoMachines { laptop, devenv }, _relay, gate) =
        a_window_with_held_devenv_requests(move |request| {
            matches!(
                &request.service,
                Some(daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
                    request: Some(daemon_proto::pane_request::Request::Move(_)),
                }))
            ) || edit_new_part
                && matches!(
                    &request.service,
                    Some(daemon_proto::request::Service::Tab(daemon_proto::TabRequest {
                        request: Some(daemon_proto::tab_request::Request::Rename(rename)),
                    })) if rename.label.as_ref().and_then(|label| label.text.as_deref())
                        == Some("after")
                )
        });
    let rename = |name: &str| {
        assert_ok(&answer(request::Payload::RenameTab(RenameTab {
            tab_id: LAPTOP_TAB.to_string(),
            name: name.to_string(),
            ..RenameTab::default()
        })));
    };
    let recolor = |color: &str| {
        assert_ok(&answer(request::Payload::SetTabColor(SetTabColor {
            tab_id: LAPTOP_TAB.to_string(),
            color: color.to_string(),
            ..SetTabColor::default()
        })));
    };
    rename("before");
    recolor("cyan");

    std::thread::scope(|scope| {
        let moving = scope.spawn(|| {
            answer(request::Payload::ArrangePane(ArrangePane {
                pane_id: DEVENV_PANE.to_string(),
                tab_id: LAPTOP_TAB.to_string(),
                ..ArrangePane::default()
            }))
        });
        until("the devenv's move to be held", || gate.held() == 1, ());
        rename("after");
        // The clear comes from another client whose color generation is ahead of this window.
        let cleared = daemon_proto::TabColor { generation: 20, value: None };
        expect(
            &mut laptop.connect(),
            zeno_harness::requests::tab(daemon_proto::tab_request::Request::SetColor(
                daemon_proto::tab_request::SetColor {
                    tab: LAPTOP_TAB.to_string(),
                    color: Some(cleared.clone()),
                },
            )),
            daemon_proto::Outcome::Done,
        );
        assert_ok(&answer(request::Payload::ClosePane(ClosePane {
            pane_id: LAPTOP_PANE.to_string(),
            ..ClosePane::default()
        })));
        until(
            "the window to see that the laptop's pane closed",
            || !rows().iter().any(|(_, _, pane)| pane == LAPTOP_PANE),
            || format!("the window lists {:?}", rows()),
        );
        assert!(snapshot(&laptop).tabs.iter().all(|tab| tab.tab != LAPTOP_TAB));
        let (wanted_name, wanted_color) = if edit_new_part {
            gate.release_one();
            until("the name catch-up to be held", || gate.held() == 2, ());
            rename("newest");
            recolor("blue");
            (
                "newest",
                daemon_proto::TabColor {
                    generation: cleared.generation + 1,
                    value: Some("blue".into()),
                },
            )
        } else {
            ("after", cleared)
        };
        gate.release_all();
        assert_ok(&moving.join().expect("the move answered"));

        let part = snapshot(&devenv)
            .tabs
            .into_iter()
            .find(|tab| tab.tab == LAPTOP_TAB)
            .expect("the move opened the devenv's part");
        assert_eq!(
            (part.label.and_then(|label| label.text).as_deref(), part.color),
            (Some(wanted_name), Some(wanted_color)),
        );
    });
}

#[test]
fn a_spanning_tab_keeps_its_newest_color_when_a_daemon_returns() {
    let _turn = zeno::testing::fresh_session();
    let mut machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    let set_tab_color = |color: &str| {
        answer(request::Payload::SetTabColor(SetTabColor {
            tab_id: SPANNING_TAB.to_string(),
            color: color.to_string(),
            ..SetTabColor::default()
        }))
    };
    put_the_keyboard_on(SPAN_A);
    assert_ok(&answer(request::Payload::SetPaneColor(SetPaneColor {
        pane_id: SPAN_X.to_string(),
        color: "#A1B2C3".to_string(),
        ..SetPaneColor::default()
    })));
    assert_ok(&set_tab_color("magenta"));
    assert_ok(&set_tab_color("blue"));
    let blue = tab_color(&machines.laptop, SPANNING_TAB).unwrap();
    assert_eq!(blue.value.as_deref(), Some("blue"));
    assert_eq!(tab_color(&machines.devenv, SPANNING_TAB).as_ref(), Some(&blue));

    let competing = daemon_proto::TabColor { value: Some("yellow".to_string()), ..blue };
    let set = daemon_proto::tab_request::SetColor {
        tab: SPANNING_TAB.to_string(),
        color: Some(competing.clone()),
    };
    expect(
        &mut machines.devenv.connect(),
        zeno_harness::requests::tab(daemon_proto::tab_request::Request::SetColor(set)),
        daemon_proto::Outcome::Done,
    );
    until(
        "the equal-generation color to converge on yellow",
        || tab_color(&machines.laptop, SPANNING_TAB).as_ref() == Some(&competing),
        || format!("the laptop holds {:?}", tab_color(&machines.laptop, SPANNING_TAB)),
    );
    until(
        "the roster to say the tab's and pane's colors",
        || {
            let roster = ROSTER.lock().unwrap();
            roster.as_ref().is_some_and(|roster| {
                roster.tabs.iter().any(|tab| {
                    tab.tab_id == SPANNING_TAB
                        && tab.color == "yellow"
                        && tab
                            .panes
                            .iter()
                            .any(|pane| pane.pane_id == SPAN_X && pane.color == "#a1b2c3")
                })
            })
        },
        || format!("last roster: {:?}", ROSTER.lock().unwrap()),
    );
    assert_eq!(keyboard().map(|(_, pane)| pane).as_deref(), Some(SPAN_A));

    expect(
        &mut machines.devenv.connect(),
        zeno_harness::requests::session(daemon_proto::session_request::Request::Stop(
            daemon_proto::session_request::Stop {},
        )),
        daemon_proto::Outcome::Done,
    );
    machines.devenv.wait_for_exit();
    until(
        "the devenv to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.contains('?')),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    let _ = set_tab_color("");
    let cleared = tab_color(&machines.laptop, SPANNING_TAB).unwrap();
    assert_eq!(cleared.value, None);
    assert!(cleared.generation > competing.generation);

    machines.devenv.restart();
    until(
        "the returning part to keep the clear",
        || tab_color(&machines.devenv, SPANNING_TAB).as_ref() == Some(&cleared),
        || format!("the devenv holds {:?}", tab_color(&machines.devenv, SPANNING_TAB)),
    );
}

/// A tab a pane cannot be put into, refused by name.
///
/// A tab name from another window, or one that closed while the request was in flight. Refused
/// rather than sent, because a daemon's answer to a pane moved into a tab it holds no part of is
/// to make that tab - so a name that means nothing would quietly produce a tab nobody asked for.
#[test]
fn a_pane_put_into_a_tab_this_window_does_not_hold_is_refused() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop: _laptop, devenv: _devenv } = a_window_showing_two_machines();
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");

    let reason = refusal(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv,
        tab_id: "t0nesuch".to_string(),
        ..ArrangePane::default()
    }));
    assert!(
        reason.contains("t0nesuch"),
        "the refusal should name the tab that reached nothing, and said: {reason}"
    );
}

/// Evening out a tab that spans two machines divides it by what each machine holds.
///
/// The half of `--equalize` that no daemon can be asked about. Inside one machine's part the
/// dividers are the daemon's and Zeno sends it a request per divider; between the parts there
/// is nothing to send, because neither daemon knows the other exists - so this is Zeno's own
/// arrangement, decided here (`architecture.md`, the arrangement over regions is Zeno's).
///
/// Weights by pane count rather than in halves, and that is the decision worth pinning: equal
/// panes is what evening out means, and a laptop holding two beside a devenv holding one gets
/// there by taking two thirds of the width. Split down the middle instead, the tab would come
/// back with two narrow panes beside one wide one and the answer would say it had succeeded.
#[test]
fn evening_out_a_grouped_tab_divides_it_by_what_each_machine_holds() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();

    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let laptop_tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    // Two panes on the laptop against one on the devenv, so that halves and pane counts are
    // different answers and the assertion below can tell them apart.
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the laptop to hold the pane the split made",
        || panes_on("laptop").len() == 2,
        || format!("the laptop's part holds {:?}", panes_on("laptop")),
    );

    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv,
        tab_id: laptop_tab.clone(),
        ..ArrangePane::default()
    })));
    until(
        "the devenv's pane to join the laptop's tab",
        || machines_of(&laptop_tab) == vec!["laptop".to_string(), "devenv".to_string()],
        || format!("the tab says it is on {:?}", machines_of(&laptop_tab)),
    );
    // Waited for rather than read once: the list says the tab is on both machines as soon as the
    // devenv's part opens, and the tree with the column in it lands with that machine's event.
    until(
        "the devenv's pane to go in as a column at the right, as wide as each pane would be",
        || machine_share().is_some_and(|share| (share - 2.0 / 3.0).abs() < 1e-4),
        || format!("the laptop's share of the tab is {:?}", machine_share()),
    );
    // Halves, so that what the equalize below changes is readable.
    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: laptop_tab.clone(),
        path: Vec::new(),
        ratio: 0.5,
        ..SetSplitRatio::default()
    })));
    until(
        "the divider between the machines to sit at half",
        || machine_share().is_some_and(|share| (share - 0.5).abs() < 1e-4),
        || format!("the laptop's share of the tab is {:?}", machine_share()),
    );

    assert_ok(&answer(request::Payload::EqualizePanes(EqualizePanes {
        pane_id: on_laptop,
        ..EqualizePanes::default()
    })));
    let share = machine_share();
    assert!(
        share.is_some_and(|share| (share - 2.0 / 3.0).abs() < 1e-4),
        "the laptop holds two of the tab's three panes and the devenv one, so the parts divide \
         the width two to one - anything else leaves the panes unequal, which is the whole of \
         what was asked for: the laptop's share is {share:?}"
    );

    assert_eq!(tabs(&laptop), 1, "the laptop grew a tab it was not asked for");
    assert_eq!(tabs(&devenv), 1, "the devenv grew a tab it was not asked for");
}

/// A divider between a laptop pane and a devenv pane moves the moment it is dragged while the
/// devenv's link stalls, the laptop's own changes are published without waiting on the devenv,
/// and once the link moves again both machines' copies of the tab end at the last position.
///
/// Seen on a laptop whose SSH link to the devenv stalled: every write of the tab's tree waited out
/// the devenv's timeout before the next was made, and the laptop's own event announcing the new
/// position waited behind a catch-up write to the devenv, so the divider lagged ten seconds and
/// clicks felt late (kan a_3B5sx5Bnh). The relay holds the devenv's tree writes on the way there,
/// so the daemon stays connected and does nothing about them until they are let through.
#[test]
fn a_divider_between_machines_moves_at_once_while_one_machine_stalls() {
    let _turn = zeno::testing::fresh_session();
    let stalling = Arc::new(AtomicBool::new(false));
    let (TwoMachines { laptop, devenv }, _relay, gate) =
        a_window_with_a_devenv_that_can_stall(Arc::clone(&stalling));
    let on_laptop = pane_on("laptop").expect("the fixture waited for it");
    let on_devenv = pane_on("devenv").expect("the fixture waited for it");
    let tab = tab_holding(&on_laptop).expect("the list says which tab holds each pane");

    // A second laptop pane, so that the keyboard has somewhere on the laptop to go.
    let beside = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: on_laptop.clone(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: on_devenv,
        tab_id: tab.clone(),
        ..ArrangePane::default()
    })));
    // Both copies, not only the devenv's: the arrangement is answered once one machine takes it,
    // and a drag worked out before the laptop took it too would be refused there as stale.
    until(
        "the devenv's pane to join the laptop's tab as one tree on both machines",
        || {
            let laptop_copy = copy_of(&laptop, &tab);
            machines_of(&tab) == vec!["laptop".to_string(), "devenv".to_string()]
                && copy_of(&devenv, &tab).is_some_and(|copy| copy.contains(LAPTOP_PANE))
                && laptop_copy.as_ref().is_some_and(|copy| copy.contains(DEVENV_PANE))
                && laptop_copy.map(|copy| as_one_tree(&copy))
                    == copy_of(&devenv, &tab).map(|copy| as_one_tree(&copy))
        },
        || {
            format!(
                "the tab is on {:?}; the laptop holds {:?} and the devenv {:?}",
                machines_of(&tab),
                copy_of(&laptop, &tab),
                copy_of(&devenv, &tab)
            )
        },
    );

    stalling.store(true, Ordering::SeqCst);
    for ratio in [0.3, 0.35, 0.4] {
        let asked = Instant::now();
        assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
            tab_id: tab.clone(),
            path: Vec::new(),
            ratio,
            ..SetSplitRatio::default()
        })));
        assert!(
            asked.elapsed() < Duration::from_secs(5),
            "moving the divider to {ratio} waited {:?} on a machine that was not answering",
            asked.elapsed()
        );
        let share = machine_share();
        assert!(
            share.is_some_and(|share| (share - ratio).abs() < 1e-4),
            "the window drew the divider at {share:?} rather than where it was put, {ratio}"
        );
    }
    // Something the laptop says on its own, which only the thread announcing its events
    // publishes: a request through the window would publish on its own account. That thread
    // once wrote the devenv's catch-up before announcing anything else.
    let asked = Instant::now();
    rename_through_the_daemon(&laptop, &beside, "still-heard");
    until(
        "the laptop's rename to be listed",
        || rows().iter().any(|(_, given, pane)| *pane == beside && given == "still-heard"),
        || format!("the list holds {:?}", rows()),
    );
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "the laptop's own event waited {:?} behind a write to the stalled devenv",
        asked.elapsed()
    );
    let asked = Instant::now();
    put_the_keyboard_on(&beside);
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "the laptop's focus change waited {:?} behind a write to the stalled devenv",
        asked.elapsed()
    );
    assert!(gate.held() > 0, "no write to the devenv was held, so nothing here stalled");
    assert!(
        copy_of(&devenv, &tab).is_some_and(|copy| !copy.ends_with(" 0.40]")),
        "the devenv took a write its link was holding: {:?}",
        copy_of(&devenv, &tab)
    );

    stalling.store(false, Ordering::SeqCst);
    gate.release_all();
    until(
        "both machines' copies of the tab to end where the divider was left",
        || {
            [&laptop, &devenv]
                .iter()
                .all(|daemon| copy_of(daemon, &tab).is_some_and(|copy| copy.ends_with(" 0.40]")))
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                copy_of(&laptop, &tab),
                copy_of(&devenv, &tab)
            )
        },
    );
}

/// [`a_window_showing_two_machines`], with the devenv reached through a relay that holds its
/// writes of a tab's tree on the way there while `stalling` is set, and lets everything else
/// through.
fn a_window_with_a_devenv_that_can_stall(
    stalling: Arc<AtomicBool>,
) -> (TwoMachines, Relay, Arc<AnswerGate>) {
    a_window_with_held_devenv_requests(move |request| {
        stalling.load(Ordering::SeqCst) && writes_a_tree(request)
    })
}

fn a_window_with_held_devenv_requests(
    hold: impl Fn(&daemon_proto::Request) -> bool + Send + Sync + 'static,
) -> (TwoMachines, Relay, Arc<AnswerGate>) {
    let laptop = Daemon::start_built();
    let devenv = Daemon::start_built();
    a_tab_holding_one_named_pane(&laptop, LAPTOP_TAB, LAPTOP_PANE, ON_LAPTOP);
    a_tab_holding_one_named_pane(&devenv, DEVENV_TAB, DEVENV_PANE, ON_DEVENV);
    let (relay, gate) = devenv.holding_requests_where(hold);
    let config = laptop.root().join("zeno-stalling.toml");
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = \"laptop\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\nsocket = {:?}\n",
            laptop.socket_path().to_string_lossy(),
            relay.socket_path().to_string_lossy(),
        ),
    )
    .expect("the config can be written");
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "both machines to reach the list with their panes",
        || pane_on("laptop").is_some() && pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    (TwoMachines { laptop, devenv }, relay, gate)
}

/// A copy's shape without the marks that say which panes another machine holds, which differ
/// from copy to copy of the same tree: `~p1@laptop` on the devenv is `p1` on the laptop.
fn as_one_tree(copy: &str) -> String {
    let mut tree = String::with_capacity(copy.len());
    let mut machine = false;
    for c in copy.chars() {
        match c {
            '~' => {}
            '@' => machine = true,
            ' ' | '/' | '|' | ']' if machine => {
                machine = false;
                tree.push(c);
            }
            _ if machine => {}
            _ => tree.push(c),
        }
    }
    tree
}

/// Names a pane through its daemon rather than the window, so that only the thread announcing
/// that daemon's events publishes it.
fn rename_through_the_daemon(daemon: &Daemon, pane: &str, name: &str) {
    let renamed =
        daemon.connect().ask(daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
            request: Some(daemon_proto::pane_request::Request::Rename(
                daemon_proto::pane_request::Rename {
                    pane: pane.to_string(),
                    name: Some(name.to_string()),
                },
            )),
        }));
    assert_eq!(
        renamed.answer.outcome(),
        daemon_proto::Outcome::Done,
        "the daemon refused the rename: {}",
        renamed.answer.reason
    );
}

fn writes_a_tree(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(daemon_proto::request::Service::Tab(daemon_proto::TabRequest {
            request: Some(daemon_proto::tab_request::Request::SetTree(_)),
        }))
    )
}

/// The left machine's share of the tab on screen, which is the ratio of the split at the root
/// of its tree while the tab is drawn as its machines side by side.
fn machine_share() -> Option<f32> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => match window.view?.tree?.node? {
            zeno::proto::view_tree::Node::Split(split) => Some(split.ratio),
            zeno::proto::view_tree::Node::Pane(_)
            | zeno::proto::view_tree::Node::Unreachable(_) => None,
        },
        other => panic!("expected a window, got {other:?}"),
    }
}

// --- driving the seam ------------------------------------------------------------------

fn answer(payload: request::Payload) -> Response {
    let request = Request::new(payload);
    Response::decode(zeno::dispatch(&request.encode_to_vec()).as_slice())
        .expect("the core answers every request with a decodable response")
}

/// The reason a request was refused, or a panic saying it was not.
fn refusal(payload: request::Payload) -> String {
    match answer(payload).payload {
        Some(response::Payload::Failure(failure)) => failure.reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A pane made on one machine is drawn no callsign a pane on another holds while another is
/// free, so a callsign means one pane across every machine the window shows. The devenv is left
/// two callsigns, one of them the laptop pane's, so a draw that did not know the laptop's would
/// take it half the time.
#[test]
fn a_pane_is_drawn_no_callsign_another_machine_holds() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let left = devenv_left_with_the_laptops_callsign_and_one_other(&laptop, &devenv);

    let before = panes_on("devenv");
    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        pane_id: DEVENV_PANE.to_string(),
        ..CreateTab::default()
    })));
    let made = zeno_harness::until_some("the devenv to hold the pane just made", || {
        panes_on("devenv").into_iter().find(|pane| !before.contains(pane))
    });
    assert_eq!(callsign_of(&devenv, &made), left, "drawn the laptop pane's callsign");
}

/// The same for a pane made straight on the devenv's daemon, as `zeno pane new` makes a helper,
/// carrying no list of its own: the window has told the daemon what the laptop holds, and the
/// daemon keeps it (kan a_2x07zjV2k).
#[test]
fn a_pane_made_without_the_window_is_drawn_no_callsign_another_machine_holds() {
    let _turn = zeno::testing::fresh_session();
    let TwoMachines { laptop, devenv } = a_window_showing_two_machines();
    let left = devenv_left_with_the_laptops_callsign_and_one_other(&laptop, &devenv);

    make(&mut devenv.connect(), create("p1direct00", in_new_tab("t1direct00")));
    assert_eq!(callsign_of(&devenv, "p1direct00"), left, "drawn the laptop pane's callsign");
}

fn callsign_of(daemon: &Daemon, pane: &str) -> String {
    zeno_harness::requests::snapshot(&mut daemon.connect())
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .and_then(|record| record.callsign)
        .unwrap_or_else(|| panic!("{pane} was drawn no callsign"))
}

/// Takes every callsign on the devenv but the laptop pane's and one more, and returns that one.
fn devenv_left_with_the_laptops_callsign_and_one_other(laptop: &Daemon, devenv: &Daemon) -> String {
    let on_laptop = callsign_of(laptop, LAPTOP_PANE);
    let on_devenv = callsign_of(devenv, DEVENV_PANE);
    let held = [on_laptop.as_str(), on_devenv.as_str()];
    let left = zeno_core::callsigns::CALLSIGNS
        .iter()
        .find(|callsign| !held.contains(callsign))
        .expect("more than two callsigns");
    let mut control = devenv.connect();
    for taken in zeno_core::callsigns::CALLSIGNS {
        if *taken == on_laptop || taken == left || *taken == on_devenv {
            continue;
        }
        let join = daemon_proto::msg_request::Request::Join(daemon_proto::msg_request::Join {
            name: Some((*taken).to_string()),
            group: Some("crew".to_string()),
        });
        let caller = daemon_proto::msg_request::Caller {
            as_name: Some((*taken).to_string()),
            ..Default::default()
        };
        expect(
            &mut control,
            daemon_proto::request::Service::Msg(daemon_proto::MsgRequest {
                caller: Some(caller),
                request: Some(join),
            }),
            daemon_proto::Outcome::Done,
        );
    }
    (*left).to_string()
}

/// One Zeno tab with a part on each machine: `A` on the laptop and `X` on the devenv, each
/// part's tree written as `laptop` and `devenv` say, at their generations, and ending ` zoomed P`
/// for a tree zoomed on `P`. The names are the ones the window's config gives the two machines,
/// which is what a window writes into a foreign leaf.
const SPANNING_TAB: &str = "t1span0000";
const SPAN_A: &str = "p1spanaa00";
const SPAN_B: &str = "p1spanbb00";
const SPAN_X: &str = "p1spanxx00";

fn a_tab_spanning_two_machines(
    laptop_panes: &[&str],
    laptop: (&str, u64),
    devenv: (&str, u64),
) -> TwoMachines {
    let named = |tree: &str| tree.replace('A', SPAN_A).replace('B', SPAN_B).replace('X', SPAN_X);
    let laptop = (named(laptop.0), laptop.1);
    let devenv = (named(devenv.0), devenv.1);
    let machines = two_machines_after(Devenv::HoldingAPane, |on_laptop, on_devenv| {
        let mut control = on_laptop.connect();
        make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
        for pane in &laptop_panes[1..] {
            let beside = zeno_harness::requests::beside(SPAN_A, daemon_proto::Side::Down);
            make(&mut control, create(&named(pane), beside));
        }
        if laptop.1 > 0 {
            expect(&mut control, seeded(&laptop.0, laptop.1), daemon_proto::Outcome::Done);
        }
        let mut control = on_devenv.connect();
        make(&mut control, create(SPAN_X, in_new_tab(SPANNING_TAB)));
        if devenv.1 > 0 {
            expect(&mut control, seeded(&devenv.0, devenv.1), daemon_proto::Outcome::Done);
        }
    });
    until(
        "the devenv to reach the list with its pane",
        || pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    machines
}

fn seeded(copy: &str, generation: u64) -> daemon_proto::request::Service {
    let (tree, zoomed) =
        copy.split_once(" zoomed ").map_or((copy, None), |(tree, zoomed)| (tree, Some(zoomed)));
    set_zoomed_tree_request(SPANNING_TAB, tree, zoomed, generation, 0)
}

/// What `daemon` holds of the spanning tab: its tree as the harness prints one, with the panes
/// called `A`, `B` and `X` again and ` zoomed P` after a zoomed one, and its layout generation.
fn spanning_copy(daemon: &Daemon) -> Option<(String, u64)> {
    let snapshot = snapshot(daemon);
    let tab = snapshot.tabs.into_iter().find(|tab| tab.tab == SPANNING_TAB)?;
    let zoomed = tab.zoomed.map(|zoomed| format!(" zoomed {zoomed}")).unwrap_or_default();
    let tree = format!("{}{zoomed}", shape(tab.root.as_ref()?))
        .replace(SPAN_A, "A")
        .replace(SPAN_B, "B")
        .replace(SPAN_X, "X");
    Some((tree, tab.layout_generation))
}

/// A window opened while the devenv is down: the laptop's copy of the spanning tab, holding `A`
/// beside the devenv's `X`, and a config naming a devenv whose daemon is gone.
fn a_window_opened_with_the_devenv_down() -> Daemon {
    let laptop = Daemon::start_built();
    let mut devenv = Daemon::start_built();
    let mut control = laptop.connect();
    make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    let copy = format!("[{SPAN_A}|~{SPAN_X}@devenv 0.50]");
    expect(&mut control, seeded(&copy, 1), daemon_proto::Outcome::Done);
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    devenv.kill();
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    laptop
}

/// The laptop's copy says where the devenv's pane goes, and the window, still trying to reach the
/// devenv, draws it unreachable in that place rather than closing the space up, so nothing moves
/// when the devenv answers (owner's decision spanning-tab-unreachable-machine).
#[test]
fn a_window_opened_with_a_machine_down_keeps_its_panes_places() {
    let _turn = zeno::testing::fresh_session();
    let _laptop = a_window_opened_with_the_devenv_down();
    let expected = format!("columns({SPAN_A}@laptop, ?{SPAN_X}@devenv)");
    until(
        "the tab to be drawn with the devenv's pane unreachable in its place",
        || drawn(SPANNING_TAB).as_deref() == Some(expected.as_str()),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
}

/// Remove from Tab takes the devenv's pane out of the tab without the devenv acting: the laptop's
/// copy is written without it, a generation on, and the window draws the laptop's pane alone
/// (owner's decision spanning-tab-departed-machine).
#[test]
fn an_unreachable_pane_removed_from_its_tab_leaves_every_copy_that_answers() {
    let _turn = zeno::testing::fresh_session();
    let laptop = a_window_opened_with_the_devenv_down();
    until(
        "the devenv's pane to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.contains('?')),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert_ok(&answer(request::Payload::RemoveFromTab(RemoveFromTab {
        daemon_id: "devenv".to_string(),
        pane_id: SPAN_X.to_string(),
    })));
    until(
        "the laptop's copy to lose the devenv's pane",
        || spanning_copy(&laptop) == Some(("A".to_string(), 2)),
        || format!("the laptop holds {:?}", spanning_copy(&laptop)),
    );
    until(
        "the window to draw the laptop's pane alone",
        || drawn(SPANNING_TAB).as_deref() == Some(format!("{SPAN_A}@laptop").as_str()),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert!(
        refusal(request::Payload::RemoveFromTab(RemoveFromTab {
            daemon_id: "laptop".to_string(),
            pane_id: SPAN_A.to_string(),
        }))
        .contains("keeps a place for"),
        "a pane its machine runs is closed, not removed"
    );
}

/// A machine whose pane was removed from a tab while it was down still runs that pane, and when it
/// answers again its part of the tab comes back as a tab of its own rather than back into the
/// tab, as a tab closed while a machine was unreachable does (owner's decision
/// spanning-tab-departed-machine).
#[test]
fn a_part_removed_while_its_machine_was_down_comes_back_as_a_tab_of_its_own() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let mut devenv = Daemon::start_built();
    let mut control = laptop.connect();
    make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    expect(
        &mut control,
        seeded(&format!("[{SPAN_A}|~{SPAN_X}@devenv 0.50]"), 1),
        daemon_proto::Outcome::Done,
    );
    let mut control = devenv.connect();
    make(&mut control, create(SPAN_X, in_new_tab(SPANNING_TAB)));
    expect(
        &mut control,
        seeded(&format!("[~{SPAN_A}@laptop|{SPAN_X} 0.50]"), 1),
        daemon_proto::Outcome::Done,
    );
    let state = devenv.root().join("daemon.state.json");
    until(
        "the devenv to write its copy of the tab down",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains(SPAN_A)),
        || std::fs::read_to_string(&state).unwrap_or_default(),
    );
    devenv.kill();
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the devenv's pane to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.contains('?')),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert_ok(&answer(request::Payload::RemoveFromTab(RemoveFromTab {
        daemon_id: "devenv".to_string(),
        pane_id: SPAN_X.to_string(),
    })));
    until(
        "the laptop's copy to lose the devenv's pane",
        || spanning_copy(&laptop) == Some(("A".to_string(), 2)),
        || format!("the laptop holds {:?}", spanning_copy(&laptop)),
    );

    devenv.restart();
    until(
        "the devenv's pane to be in a tab of its own",
        || tab_holding(SPAN_X).is_some_and(|tab| tab != SPANNING_TAB),
        || format!("the window lists {:?}", rows_by_tab()),
    );
    assert_eq!(drawn(SPANNING_TAB), Some(format!("{SPAN_A}@laptop")));
    assert_eq!(spanning_copy(&laptop), Some(("A".to_string(), 2)));
    assert!(spanning_copy(&devenv).is_none(), "the devenv's part of the tab closed");
}

/// Only one of the devenv's two panes was removed while it was down, so its part of the tab rejoins
/// the tab when it answers, and the removed pane goes into a tab of its own rather than back beside
/// the other.
#[test]
fn a_pane_removed_while_its_machine_was_down_comes_back_in_a_tab_of_its_own() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let mut devenv = Daemon::start_built();
    let mut control = laptop.connect();
    make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    let laptop_copy = format!("[{SPAN_A}|[~{SPAN_X}@devenv/~{SPAN_B}@devenv 0.50] 0.50]");
    expect(&mut control, seeded(&laptop_copy, 1), daemon_proto::Outcome::Done);
    let mut control = devenv.connect();
    make(&mut control, create(SPAN_X, in_new_tab(SPANNING_TAB)));
    let below = zeno_harness::requests::beside(SPAN_X, daemon_proto::Side::Down);
    make(&mut control, create(SPAN_B, below));
    let devenv_copy = format!("[~{SPAN_A}@laptop|[{SPAN_X}/{SPAN_B} 0.50] 0.50]");
    expect(&mut control, seeded(&devenv_copy, 1), daemon_proto::Outcome::Done);
    let state = devenv.root().join("daemon.state.json");
    until(
        "the devenv to write its copy of the tab down",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains(SPAN_A)),
        || std::fs::read_to_string(&state).unwrap_or_default(),
    );
    devenv.kill();
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the devenv's panes to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.matches('?').count() == 2),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert_ok(&answer(request::Payload::RemoveFromTab(RemoveFromTab {
        daemon_id: "devenv".to_string(),
        pane_id: SPAN_X.to_string(),
    })));

    devenv.restart();
    until(
        "the removed pane to be in a tab of its own, and the other back in the tab",
        || {
            tab_holding(SPAN_X).is_some_and(|tab| tab != SPANNING_TAB)
                && tab_holding(SPAN_B).as_deref() == Some(SPANNING_TAB)
        },
        || format!("the window lists {:?}", rows_by_tab()),
    );
    assert_eq!(drawn(SPANNING_TAB), Some(format!("columns({SPAN_A}@laptop, {SPAN_B}@devenv)")));
}

/// The window remembers a pane it removed across a relaunch, so a machine with another pane left in
/// the tab still gets the removed one back in a tab of its own when it answers.
#[test]
fn a_pane_removed_before_a_relaunch_still_comes_back_in_a_tab_of_its_own() {
    let turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let mut devenv = Daemon::start_built();
    let mut control = laptop.connect();
    make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    let laptop_copy = format!("[{SPAN_A}|[~{SPAN_X}@devenv/~{SPAN_B}@devenv 0.50] 0.50]");
    expect(&mut control, seeded(&laptop_copy, 1), daemon_proto::Outcome::Done);
    let mut control = devenv.connect();
    make(&mut control, create(SPAN_X, in_new_tab(SPANNING_TAB)));
    let below = zeno_harness::requests::beside(SPAN_X, daemon_proto::Side::Down);
    make(&mut control, create(SPAN_B, below));
    let devenv_copy = format!("[~{SPAN_A}@laptop|[{SPAN_X}/{SPAN_B} 0.50] 0.50]");
    expect(&mut control, seeded(&devenv_copy, 1), daemon_proto::Outcome::Done);
    let state = devenv.root().join("daemon.state.json");
    until(
        "the devenv to write its copy of the tab down",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains(SPAN_A)),
        || std::fs::read_to_string(&state).unwrap_or_default(),
    );
    devenv.kill();
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    let arrangement = laptop.root().join("window-1.toml");
    let start = || {
        watch();
        assert_ok(&answer(request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            state_path: arrangement.to_string_lossy().into_owned(),
            ..Startup::default()
        })));
        assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    };
    start();
    until(
        "the devenv's panes to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.matches('?').count() == 2),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert_ok(&answer(request::Payload::RemoveFromTab(RemoveFromTab {
        daemon_id: "devenv".to_string(),
        pane_id: SPAN_X.to_string(),
    })));
    until(
        "the arrangement to remember the removal",
        || std::fs::read_to_string(&arrangement).is_ok_and(|saved| saved.contains("[[removed]]")),
        || std::fs::read_to_string(&arrangement).unwrap_or_default(),
    );
    assert_ok(&answer(request::Payload::Quitting(zeno::proto::Quitting::default())));

    turn.relaunch();
    start();
    until(
        "the window to open onto the tab",
        || drawn(SPANNING_TAB).is_some(),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    devenv.restart();
    until(
        "the removed pane to be in a tab of its own, and the other back in the tab",
        || {
            tab_holding(SPAN_X).is_some_and(|tab| tab != SPANNING_TAB)
                && tab_holding(SPAN_B).as_deref() == Some(SPANNING_TAB)
        },
        || format!("the window lists {:?}", rows_by_tab()),
    );
}

/// The saved arrangement holds the devenv's region of the tab from a launch when both machines
/// answered, so a later launch with both answering reopens it before anything asks whether its
/// panes were removed. A pane removed in between still goes into a tab of its own.
#[test]
fn a_removed_pane_leaves_a_region_the_saved_arrangement_reopens() {
    let turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let mut devenv = Daemon::start_built();
    let mut control = laptop.connect();
    make(&mut control, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    let laptop_copy = format!("[{SPAN_A}|[~{SPAN_X}@devenv/~{SPAN_B}@devenv 0.50] 0.50]");
    expect(&mut control, seeded(&laptop_copy, 1), daemon_proto::Outcome::Done);
    let mut control = devenv.connect();
    make(&mut control, create(SPAN_X, in_new_tab(SPANNING_TAB)));
    let below = zeno_harness::requests::beside(SPAN_X, daemon_proto::Side::Down);
    make(&mut control, create(SPAN_B, below));
    let devenv_copy = format!("[~{SPAN_A}@laptop|[{SPAN_X}/{SPAN_B} 0.50] 0.50]");
    expect(&mut control, seeded(&devenv_copy, 1), daemon_proto::Outcome::Done);
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    let arrangement = laptop.root().join("window-1.toml");
    let start = || {
        watch();
        assert_ok(&answer(request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            state_path: arrangement.to_string_lossy().into_owned(),
            ..Startup::default()
        })));
        assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    };
    start();
    until(
        "the arrangement to hold the devenv's region of the tab",
        || {
            std::fs::read_to_string(&arrangement)
                .is_ok_and(|saved| saved.matches(SPANNING_TAB).count() >= 2)
        },
        || std::fs::read_to_string(&arrangement).unwrap_or_default(),
    );
    let state = devenv.root().join("daemon.state.json");
    until(
        "the devenv to write its copy of the tab down",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains(SPAN_A)),
        || std::fs::read_to_string(&state).unwrap_or_default(),
    );
    assert_ok(&answer(request::Payload::Quitting(zeno::proto::Quitting::default())));

    devenv.kill();
    turn.relaunch();
    start();
    until(
        "the devenv's panes to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.matches('?').count() == 2),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    assert_ok(&answer(request::Payload::RemoveFromTab(RemoveFromTab {
        daemon_id: "devenv".to_string(),
        pane_id: SPAN_X.to_string(),
    })));
    until(
        "the arrangement to remember the removal",
        || std::fs::read_to_string(&arrangement).is_ok_and(|saved| saved.contains("[[removed]]")),
        || std::fs::read_to_string(&arrangement).unwrap_or_default(),
    );
    assert_ok(&answer(request::Payload::Quitting(zeno::proto::Quitting::default())));

    devenv.restart();
    turn.relaunch();
    // Both machines answer and are heard before the window opens, so nothing a machine says
    // afterwards moves the removed pane: opening the window has to.
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: arrangement.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    until(
        "the window to follow the devenv and hear its panes",
        || followed_panes().iter().any(|pane| pane == SPAN_X),
        || format!("the window follows {:?}", followed_panes()),
    );
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the removed pane to be in a tab of its own, and the other back in the tab",
        || {
            tab_holding(SPAN_X).is_some_and(|tab| tab != SPANNING_TAB)
                && tab_holding(SPAN_B).as_deref() == Some(SPANNING_TAB)
        },
        || format!("the window lists {:?}", rows_by_tab()),
    );
}

/// Every pane the daemons this window follows hold, whether or not the window is open.
fn followed_panes() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.panes.into_iter().map(|pane| pane.pane_id).collect()
        }
        _ => Vec::new(),
    }
}

/// The devenv was unreachable while the laptop's copy was rearranged, so its copy is older. The
/// window merges the two as it attaches and catches the devenv up with the laptop's tree, at the
/// laptop's generation (MIP-8, section 2; Fencil: spanning-tab-merge-and-window-writes).
#[test]
fn a_lagging_machines_copy_of_a_tab_spanning_machines_is_caught_up_as_the_window_attaches() {
    let _turn = zeno::testing::fresh_session();
    let machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.30]", 2), ("[X|~A@laptop 0.50]", 1));
    until(
        "the devenv's copy to be caught up",
        || {
            spanning_copy(&machines.devenv)
                .as_ref()
                .map(|(tree, generation)| (tree.as_str(), *generation))
                == Some(("[~A@laptop|X 0.30]", 2))
        },
        || format!("the devenv holds {:?}", spanning_copy(&machines.devenv)),
    );
    assert_eq!(spanning_copy(&machines.laptop), Some(("[A|~X@devenv 0.30]".to_string(), 2)));
}

/// A zoom on the devenv's pane, with the keyboard on it, fills the tab with that pane. When the
/// devenv stops answering, the window is sent a view of the whole tab unasked, so the laptop's
/// pane is not hidden behind a pane that can only be drawn unreachable (kan a_2cbxInJnk).
#[test]
fn a_zoom_on_a_machine_that_stops_answering_stops_hiding_the_rest() {
    let _turn = zeno::testing::fresh_session();
    let mut machines = a_tab_spanning_two_machines(
        &["A"],
        ("[A|~X@devenv 0.50] zoomed X", 1),
        ("[~A@laptop|X 0.50] zoomed X", 1),
    );
    put_the_keyboard_on(SPAN_X);
    let drawn_panes = || {
        let view = VIEW.lock().expect("a panicking reader poisoned the view").clone()?;
        let mut panes: Vec<String> =
            crate::view::leaves(view.tree.as_ref()?).into_iter().map(|(_, pane)| pane).collect();
        panes.sort();
        Some((panes, view.zoomed_pane_id))
    };
    until(
        "the tab to be drawn zoomed on the devenv's pane",
        || drawn_panes() == Some((vec![SPAN_X.to_string()], SPAN_X.to_string())),
        || format!("the window draws {:?}", drawn_panes()),
    );

    machines.devenv.kill();
    let mut whole = vec![SPAN_A.to_string(), SPAN_X.to_string()];
    whole.sort();
    until(
        "a view of the whole tab, sent unasked",
        || drawn_panes() == Some((whole.clone(), String::new())),
        || format!("the window draws {:?}", drawn_panes()),
    );
}

/// A zoom is part of the tree, so a zoom on the devenv's pane is in the laptop's copy too, though
/// the laptop does not run it. Catching the devenv up carries it there, and leaves the laptop's
/// copy where it was: a window reading the laptop's copy as unzoomed would write the zoom away.
#[test]
fn a_zoom_on_another_machines_pane_reaches_a_lagging_copy() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A"],
        ("[A|~X@devenv 0.30] zoomed X", 2),
        ("[~A@laptop|X 0.50]", 1),
    );
    until(
        "the devenv's copy to be caught up, zoom and all",
        || {
            spanning_copy(&machines.devenv)
                .as_ref()
                .map(|(tree, generation)| (tree.as_str(), *generation))
                == Some(("[~A@laptop|X 0.30] zoomed X", 2))
        },
        || format!("the devenv holds {:?}", spanning_copy(&machines.devenv)),
    );
    assert_eq!(
        spanning_copy(&machines.laptop),
        Some(("[A|~X@devenv 0.30] zoomed X".to_string(), 2))
    );
}

/// Another window, whose config calls the laptop `mac`, wrote the devenv's copy last. This window
/// catches the laptop up and leaves the devenv's copy as it is: a foreign leaf's name is only the
/// writing window's, and rewriting it would have the other window rewrite it back, each a
/// generation higher (MIP-8, section 1; Fencil: spanning-tab-replicated-tree-with-foreign-leaves).
#[test]
fn a_copy_calling_a_machine_by_another_windows_name_is_not_rewritten() {
    let _turn = zeno::testing::fresh_session();
    let machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.30]", 1), ("[~A@mac|X 0.50]", 2));
    until(
        "the laptop's copy to be caught up",
        || {
            spanning_copy(&machines.laptop)
                .as_ref()
                .map(|(tree, generation)| (tree.as_str(), *generation))
                == Some(("[A|~X@devenv 0.50]", 2))
        },
        || format!("the laptop holds {:?}", spanning_copy(&machines.laptop)),
    );
    assert_eq!(spanning_copy(&machines.devenv), Some(("[~A@mac|X 0.50]".to_string(), 2)));
}

/// A pane closing on the laptop leaves the devenv's copy naming it until a window says otherwise:
/// the laptop is connected and holds no such pane, so the window drops it and writes both copies.
#[test]
fn a_pane_closing_on_one_machine_leaves_the_other_machines_copy() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50]", 1),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50]", 1),
    );
    expect(&mut machines.laptop.connect(), close_request(SPAN_B), daemon_proto::Outcome::Done);
    // The window writes the two copies as two requests, so the laptop's can land after the
    // devenv's: wait for both rather than reading the laptop's the moment the devenv's changes.
    until(
        "the devenv's copy to lose B, and both copies to end at one generation",
        || {
            let (laptop, devenv) =
                (spanning_copy(&machines.laptop), spanning_copy(&machines.devenv));
            devenv.as_ref().is_some_and(|(tree, _)| tree == "[~A@laptop|X 0.50]")
                && laptop.as_ref().map(|(_, generation)| *generation)
                    == devenv.as_ref().map(|(_, generation)| *generation)
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// A daemon that restarts brings its copy back whole, foreign leaf included (stage 1 of MIP-8,
/// Fencil: spanning-tab-replicated-tree-with-foreign-leaves),
/// so the window that reconnects to it finds every copy already agreeing and writes nothing.
#[test]
fn a_machine_restarted_under_a_tab_spanning_machines_needs_nothing_written_back() {
    let _turn = zeno::testing::fresh_session();
    let mut machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    let mut control = machines.devenv.connect();
    expect(
        &mut control,
        zeno_harness::requests::session(daemon_proto::session_request::Request::Stop(
            daemon_proto::session_request::Stop {},
        )),
        daemon_proto::Outcome::Done,
    );
    machines.devenv.wait_for_exit();
    machines.devenv.restart();
    until(
        "the devenv to bring its copy back",
        || spanning_copy(&machines.devenv).is_some(),
        || format!("the devenv holds {:?}", snapshot(&machines.devenv).tabs),
    );
    until(
        "the window to reach the restarted devenv",
        || pane_on("devenv").is_some(),
        || format!("the list holds {:?}", rows()),
    );
    assert_eq!(spanning_copy(&machines.devenv), Some(("[~A@laptop|X 0.50]".to_string(), 1)));
    assert_eq!(spanning_copy(&machines.laptop), Some(("[A|~X@devenv 0.50]".to_string(), 1)));
}

#[test]
fn a_float_only_part_keeps_its_place_while_the_other_machine_changes_the_tab() {
    use zeno::proto::view_tree;

    let _turn = zeno::testing::fresh_session();
    let mut machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    put_the_keyboard_on(SPAN_A);
    assert_ok(&answer(request::Payload::SetFloatingPane(SetFloatingPane {
        pane_id: SPAN_X.to_string(),
        tab_id: SPANNING_TAB.to_string(),
        change: Some(set_floating_pane::Change::Float(zeno::proto::CenteredFloat {})),
        ..SetFloatingPane::default()
    })));
    let floats =
        || VIEW.lock().unwrap().as_ref().map(|view| view.floating.clone()).unwrap_or_default();
    until("one float above the tab", || floats().len() == 1, || format!("{:?}", floats()));
    let placement = floats()[0].placement;
    expect(
        &mut machines.devenv.connect(),
        zeno_harness::requests::session(daemon_proto::session_request::Request::Stop(
            daemon_proto::session_request::Stop {},
        )),
        daemon_proto::Outcome::Done,
    );
    machines.devenv.wait_for_exit();
    until(
        "the remote float's unreachable placeholder",
        || {
            floats().first().is_some_and(|float| {
                float.placement == placement
                    && matches!(&float.leaf, Some(leaf) if matches!(&leaf.node,
                        Some(view_tree::Node::Unreachable(pane)) if pane.pane_id == SPAN_X))
            })
        },
        || format!("the view draws {:?}", floats()),
    );
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_A.to_string(),
        floating: Some(zeno::proto::CenteredFloat {}),
        ..SplitPane::default()
    })));
    machines.devenv.restart();
    until(
        "the original float back in front of the split tree and below the new one",
        || {
            let floats = floats();
            floats.len() == 2
                && floats[0].placement == placement
                && matches!(&floats[0].leaf, Some(leaf) if matches!(&leaf.node,
                    Some(view_tree::Node::Pane(pane)) if pane.daemon_id == "devenv"))
        },
        || format!("the view draws {:?}", floats()),
    );
    assert_eq!(drawn(SPANNING_TAB), Some(format!("{SPAN_A}@laptop")));
    until(
        "the remote copy to catch up",
        || {
            snapshot(&machines.devenv).tabs.iter().any(|tab| {
                tab.tab == SPANNING_TAB
                    && tab.floating.as_ref().is_some_and(|floats| floats.panes.len() == 2)
            })
        },
        || format!("the devenv holds {:?}", snapshot(&machines.devenv).tabs),
    );
}

#[test]
fn catch_up_keeps_an_acknowledged_local_float_after_a_partial_spanning_write() {
    check_catch_up_after_a_partial_spanning_write(false);
}

#[test]
fn catch_up_keeps_an_acknowledged_local_float_after_its_daemon_restarts() {
    check_catch_up_after_a_partial_spanning_write(true);
}

fn check_catch_up_after_a_partial_spanning_write(restart: bool) {
    use daemon_proto::{pane_request as pane, tab_request as tab};
    use zeno_harness::requests::{
        in_tree, pane as request_pane, session as request_session, tab as request_tab, tree,
    };

    let _turn = zeno::testing::fresh_session();
    let machines = two_machines_after(Devenv::HoldingNothing, |laptop, devenv| {
        let into = in_tree(LAPTOP_TAB, &format!("[~{LAPTOP_PANE}@laptop|{DEVENV_PANE} 0.5]"), 1, 0);
        make(&mut devenv.connect(), create(DEVENV_PANE, into));

        let mut owner = laptop.connect();
        let bounds = daemon_proto::floating::bounds_record(zeno_core::floating::Bounds::CENTERED);
        expect(
            &mut owner,
            request_pane(pane::Request::SetFloating(pane::SetFloating {
                pane: LAPTOP_PANE.to_string(),
                tab: Some(LAPTOP_TAB.to_string()),
                change: Some(pane::set_floating::Change::Float(bounds)),
            })),
            daemon_proto::Outcome::Done,
        );
        let stale = tab::SetTree {
            tab: LAPTOP_TAB.to_string(),
            root: Some(tree(&format!("[{LAPTOP_PANE}|~{DEVENV_PANE}@devenv 0.5]"))),
            generation: 1,
            floating: Some(daemon_proto::FloatingPanes::default()),
            ..Default::default()
        };
        expect(
            &mut owner,
            request_tab(tab::Request::SetTree(stale)),
            daemon_proto::Outcome::Refused,
        );
        if restart {
            let revision = snapshot(laptop)
                .tabs
                .into_iter()
                .find(|tab| tab.tab == LAPTOP_TAB)
                .unwrap()
                .local_float_revision;
            expect(
                &mut owner,
                request_session(daemon_proto::session_request::Request::Stop(
                    daemon_proto::session_request::Stop {},
                )),
                daemon_proto::Outcome::Done,
            );
            laptop.wait_for_exit();
            laptop.restart();
            until(
                "the owner to restore its revision before catch-up",
                || {
                    snapshot(laptop)
                        .tabs
                        .iter()
                        .any(|tab| tab.tab == LAPTOP_TAB && tab.local_float_revision == revision)
                },
                || format!("the restarted owner holds {:?}", snapshot(laptop).tabs),
            );
        }
    });
    let holds_float = |daemon: &Daemon| {
        snapshot(daemon).tabs.into_iter().any(|tab| {
            tab.tab == LAPTOP_TAB
                && tab.layout_generation >= 2
                && tab.floating.is_some_and(|float| {
                    float.local_edits.contains_key(LAPTOP_PANE) && float.panes.len() == 1
                })
        })
    };
    until(
        "both copies to hold the acknowledged float",
        || holds_float(&machines.laptop) && holds_float(&machines.devenv),
        || {
            format!(
                "laptop {:?}, devenv {:?}",
                snapshot(&machines.laptop).tabs,
                snapshot(&machines.devenv).tabs
            )
        },
    );
    assert_eq!(drawn(LAPTOP_TAB), Some(format!("{DEVENV_PANE}@devenv")));
}

/// A daemon told to stop closes every pane it holds, saying first that it is stopping, and its
/// next run brings them back. A change on the laptop while the devenv is on its way down keeps
/// the devenv's pane in the laptop's copy, because the devenv's closes are not its word that the
/// pane has gone (MIP-8, section 7; Fencil: spanning-tab-merge-and-window-writes).
///
/// A pane on the devenv that ignores the hang-up holds the stopping daemon, still connected, for
/// the grace it gives such a program before killing it. That is the moment a window used to
/// take the closes at their word and write the laptop's copy without `X`, which a busy machine
/// reached by chance after the devenv's own tab closed, and this test reaches every time.
#[test]
fn a_change_on_one_machine_while_another_stops_keeps_the_stopping_machines_panes() {
    let _turn = zeno::testing::fresh_session();
    let mut machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    let mut on_devenv = machines.devenv.connect();
    let deaf = daemon_proto::pane_request::Create {
        command: Some("trap '' HUP; echo deaf; while :; do sleep 1; done".to_string()),
        ..create("p1deaf0000", in_new_tab("t1deaf0000"))
    };
    make(&mut on_devenv, deaf);
    until(
        "the devenv's deaf pane to be ignoring the hang-up",
        || screen(&machines.devenv, "p1deaf0000").contains("deaf"),
        || format!("it shows {:?}", screen(&machines.devenv, "p1deaf0000")),
    );
    expect(
        &mut on_devenv,
        zeno_harness::requests::session(daemon_proto::session_request::Request::Stop(
            daemon_proto::session_request::Stop {},
        )),
        daemon_proto::Outcome::Done,
    );
    let below = zeno_harness::requests::beside(SPAN_A, daemon_proto::Side::Down);
    make(&mut machines.laptop.connect(), create(SPAN_B, below));
    until(
        "the window to list the laptop's new pane",
        || panes_on("laptop").iter().any(|pane| pane == SPAN_B),
        || format!("the list holds {:?}", rows()),
    );
    assert_eq!(
        spanning_copy(&machines.laptop),
        Some(("[[A/B 0.50]|~X@devenv 0.50]".to_string(), 1)),
        "the laptop's copy keeps the stopping devenv's pane, and nothing was written to it"
    );

    machines.devenv.wait_for_exit();
    machines.devenv.restart();
    until(
        "both copies to hold all three panes at one generation",
        || {
            let (laptop, devenv) =
                (spanning_copy(&machines.laptop), spanning_copy(&machines.devenv));
            laptop.as_ref().is_some_and(|(tree, _)| tree == "[[A/B 0.50]|~X@devenv 0.50]")
                && devenv
                    .as_ref()
                    .is_some_and(|(tree, _)| tree == "[[~A@laptop/~B@laptop 0.50]|X 0.50]")
                && laptop.map(|(_, generation)| generation)
                    == devenv.map(|(_, generation)| generation)
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// A tab grouped across two machines before either kept the whole tree is written as one, its
/// parts side by side as the window drew them, so each machine keeps the whole tab from then on
/// (MIP-8, section 9).
#[test]
fn a_tab_grouped_before_spanning_trees_is_written_as_one_tree() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(&["A"], ("", 0), ("", 0));
    // Whichever side the window reconciled the laptop's part on, both copies say the same.
    let written = |laptop: &str, devenv: &str| {
        spanning_copy(&machines.laptop) == Some((laptop.to_string(), 1))
            && spanning_copy(&machines.devenv) == Some((devenv.to_string(), 1))
    };
    until(
        "both copies to hold the tab's whole tree",
        || {
            written("[A|~X@devenv 0.50]", "[~A@laptop|X 0.50]")
                || written("[~X@devenv|A 0.50]", "[X|~A@laptop 0.50]")
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// A tab whose machines are all too old to hold a spanning tree stays its parts side by side, as
/// it was drawn before MIP-8, and a divider the shell names in that tree reaches what it divides:
/// the line between the machines is the window's own region weights, and a line inside the
/// laptop's part is the laptop's own divider (MIP-8, section 9).
#[test]
fn a_divider_in_a_tab_whose_machines_cannot_hold_its_tree_moves_what_it_divides() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::treat_as_before_spanning("laptop");
    zeno::testing::treat_as_before_spanning("devenv");
    let machines = a_tab_spanning_two_machines(&["A", "B"], ("", 0), ("", 0));

    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: SPANNING_TAB.to_string(),
        path: Vec::new(),
        ratio: 0.25,
        ..SetSplitRatio::default()
    })));
    until(
        "the line between the machines to move",
        || drawn_root_ratio() == Some(0.25),
        || format!("the tab is drawn split at {:?}", drawn_root_ratio()),
    );

    // Whichever side the laptop's part was reconciled on, the side holding a split is it.
    let laptop_first = matches!(
        drawn_root().and_then(|root| root.first?.node),
        Some(zeno::proto::view_tree::Node::Split(_))
    );
    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: SPANNING_TAB.to_string(),
        path: vec![!laptop_first],
        ratio: 0.75,
        ..SetSplitRatio::default()
    })));
    until(
        "the laptop's own divider to move",
        || spanning_copy(&machines.laptop) == Some(("[A/B 0.75]".to_string(), 0)),
        || format!("the laptop holds {:?}", spanning_copy(&machines.laptop)),
    );
    assert_eq!(spanning_copy(&machines.devenv), Some(("X".to_string(), 0)));
    assert_eq!(drawn_root_ratio(), Some(0.25), "the line between the machines moved back");
}

/// The split at the root of the spanning tab's tree, as the window draws it.
fn drawn_root() -> Option<zeno::proto::ViewTreeSplit> {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow { layout: true })).payload
    else {
        return None;
    };
    let layout = window.layouts.into_iter().find(|layout| layout.tab_id == SPANNING_TAB)?;
    match layout.tree?.node? {
        zeno::proto::view_tree::Node::Split(split) => Some(*split),
        zeno::proto::view_tree::Node::Pane(_) | zeno::proto::view_tree::Node::Unreachable(_) => {
            None
        }
    }
}

fn drawn_root_ratio() -> Option<f32> {
    drawn_root().map(|root| root.ratio)
}

/// A change worked out from copies older than the parts hold by the time it is written, as when
/// the window's own catch-up lands first, is refused by every part. The window merges again from
/// the copies as they are now and asks again, as often as more writes land meanwhile, so a divider
/// dragged in that moment still moves.
#[test]
fn a_change_every_part_refuses_as_stale_is_worked_out_again_and_written() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50]", 2),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50]", 2),
    );

    zeno::testing::read_next_spanning_write_stale();
    zeno::testing::read_next_spanning_write_stale();
    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: SPANNING_TAB.to_string(),
        path: Vec::new(),
        ratio: 0.25,
        ..SetSplitRatio::default()
    })));
    until(
        "the divider to move on both copies, one generation above what they held",
        || {
            spanning_copy(&machines.laptop) == Some(("[[A/B 0.50]|~X@devenv 0.25]".to_string(), 3))
                && spanning_copy(&machines.devenv)
                    == Some(("[[~A@laptop/~B@laptop 0.50]|X 0.25]".to_string(), 3))
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// A pane made beside another machine's is made, and said to be, even when that other machine
/// refuses the tree it is then written: its machine placed it, and the next merge catches the
/// refusing part up from that machine's copy. Answering with the refusal would have a caller make
/// the pane a second time.
#[test]
fn a_pane_placed_beside_another_machines_is_made_when_that_machine_refuses_the_tree() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50]", 1),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50]", 1),
    );

    zeno::testing::refuse_next_tree_write_to("devenv");
    let below = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_X.to_string(),
        new_pane_daemon_id: "laptop".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    let laptop = format!("[[A/B 0.50]|[~X@devenv/{below} 0.50] 0.50]");
    let devenv = format!("[[~A@laptop/~B@laptop 0.50]|[X/~{below}@laptop 0.50] 0.50]");
    until(
        "the laptop to hold the new pane below the devenv's, and the devenv to be caught up",
        || {
            spanning_copy(&machines.laptop) == Some((laptop.clone(), 2))
                && spanning_copy(&machines.devenv) == Some((devenv.clone(), 2))
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// A pane made in a tab spanning machines from copies older than its own machine holds by the time
/// it is placed, as when another write lands first, is refused there. Nothing was made, so the
/// window works its place out again from the copies as they are now, as often as more writes land
/// meanwhile, and places it.
#[test]
fn a_pane_placed_from_a_stale_tree_is_worked_out_again_and_made() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50]", 2),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50]", 2),
    );

    zeno::testing::read_next_spanning_write_stale();
    zeno::testing::read_next_spanning_write_stale();
    let below = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_X.to_string(),
        new_pane_daemon_id: "laptop".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    let laptop = format!("[[A/B 0.50]|[~X@devenv/{below} 0.50] 0.50]");
    let devenv = format!("[[~A@laptop/~B@laptop 0.50]|[X/~{below}@laptop 0.50] 0.50]");
    until(
        "both copies to hold the new pane below the devenv's",
        || {
            spanning_copy(&machines.laptop) == Some((laptop.clone(), 3))
                && spanning_copy(&machines.devenv) == Some((devenv.clone(), 3))
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                spanning_copy(&machines.laptop),
                spanning_copy(&machines.devenv)
            )
        },
    );
}

/// Once a tab's copies hold each other's panes, a daemon refuses a resize, zoom, swap or divider
/// asked of it alone, so the window works each one out on the whole tree and writes it to both
/// copies, one generation up (MIP-8, section 3; Fencil: spanning-tab-merge-and-window-writes). A
/// divider here is named by the turns down the
/// whole tree, where the shell will draw it.
#[test]
fn each_change_to_a_spanning_tabs_arrangement_is_written_to_both_copies_as_one_tree() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50]", 1),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50]", 1),
    );
    let both_at = |what: &str, laptop: &str, devenv: &str, generation: u64| {
        until(
            what,
            || {
                spanning_copy(&machines.laptop) == Some((laptop.to_string(), generation))
                    && spanning_copy(&machines.devenv) == Some((devenv.to_string(), generation))
            },
            || {
                format!(
                    "the laptop holds {:?} and the devenv {:?}",
                    spanning_copy(&machines.laptop),
                    spanning_copy(&machines.devenv)
                )
            },
        );
    };

    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: SPANNING_TAB.to_string(),
        path: Vec::new(),
        ratio: 0.25,
        ..SetSplitRatio::default()
    })));
    both_at(
        "the divider between the machines to move on both copies",
        "[[A/B 0.50]|~X@devenv 0.25]",
        "[[~A@laptop/~B@laptop 0.50]|X 0.25]",
        2,
    );

    assert_ok(&answer(request::Payload::ResizePane(ResizePane {
        pane_id: SPAN_B.to_string(),
        direction: "right".to_string(),
        amount: 0.25,
        ..ResizePane::default()
    })));
    both_at(
        "a resize of the laptop's pane to move the divider between the machines",
        "[[A/B 0.50]|~X@devenv 0.50]",
        "[[~A@laptop/~B@laptop 0.50]|X 0.50]",
        3,
    );

    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane {
        pane_id: SPAN_X.to_string(),
        ..ZoomPane::default()
    })));
    both_at(
        "a zoom on the devenv's pane to be on both copies",
        "[[A/B 0.50]|~X@devenv 0.50] zoomed X",
        "[[~A@laptop/~B@laptop 0.50]|X 0.50] zoomed X",
        4,
    );

    assert_ok(&answer(request::Payload::ArrangePane(ArrangePane {
        pane_id: SPAN_A.to_string(),
        onto_pane_id: SPAN_B.to_string(),
        ..ArrangePane::default()
    })));
    both_at(
        "the laptop's two panes to trade places on both copies",
        "[[B/A 0.50]|~X@devenv 0.50] zoomed X",
        "[[~B@laptop/~A@laptop 0.50]|X 0.50] zoomed X",
        5,
    );

    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane {
        mode: zeno::proto::ZoomMode::Clear.into(),
        ..Default::default()
    })));
    both_at(
        "clearing the zoom to expose the dividers",
        "[[B/A 0.50]|~X@devenv 0.50]",
        "[[~B@laptop/~A@laptop 0.50]|X 0.50]",
        6,
    );

    assert_ok(&answer(request::Payload::EqualizePanes(EqualizePanes {
        pane_id: SPAN_A.to_string(),
        ..EqualizePanes::default()
    })));
    both_at(
        "the three panes to be evened out across both machines, two shares to one",
        "[[B/A 0.50]|~X@devenv 0.67]",
        "[[~B@laptop/~A@laptop 0.50]|X 0.67]",
        7,
    );
}

#[test]
fn spanning_zoom_maps_the_drawn_divider_and_keeps_a_focused_split() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[B/A 0.50]|~X@devenv 0.67]", 1),
        ("[[~B@laptop/~A@laptop 0.50]|X 0.67]", 1),
    );
    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane {
        pane_ids: [SPAN_B, SPAN_A].map(str::to_string).to_vec(),
        mode: zeno::proto::ZoomMode::Set.into(),
        ..Default::default()
    })));
    assert_ok(&answer(request::Payload::SetSplitRatio(SetSplitRatio {
        tab_id: SPANNING_TAB.to_string(),
        ratio: 0.30,
        ..Default::default()
    })));
    until(
        "the surviving inner divider to move while the outer divider stays put",
        || {
            spanning_copy(&machines.laptop) == Some(("[[B/A 0.30]|~X@devenv 0.67]".into(), 3))
                && spanning_copy(&machines.devenv)
                    == Some(("[[~B@laptop/~A@laptop 0.30]|X 0.67]".into(), 3))
        },
        || format!("{:?} / {:?}", spanning_copy(&machines.laptop), spanning_copy(&machines.devenv)),
    );
    let new = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_B.to_string(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "down".to_string(),
        take_focus: true,
        ..Default::default()
    })));
    let zoomed = |daemon: &Daemon| {
        snapshot(daemon).tabs.into_iter().find(|tab| tab.tab == SPANNING_TAB).unwrap().zoomed_panes
    };
    until(
        "the focused split to join both copies of the zoom",
        || {
            zoomed(&machines.laptop) == [SPAN_B, SPAN_A, new.as_str()]
                && zoomed(&machines.devenv) == [SPAN_B, SPAN_A, new.as_str()]
        },
        || format!("{:?} / {:?}", zoomed(&machines.laptop), zoomed(&machines.devenv)),
    );
    let view = VIEW.lock().unwrap().clone().unwrap();
    assert_eq!(view.keyboard_pane_id, new);
    assert_eq!(view.zoomed_pane_ids, [SPAN_B, SPAN_A, new.as_str()]);
}

#[test]
fn spanning_zoom_keeps_a_focused_split_on_its_own_machine() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_tab_spanning_two_machines(
        &["A", "B"],
        ("[[A/B 0.50]|~X@devenv 0.50] zoomed X", 1),
        ("[[~A@laptop/~B@laptop 0.50]|X 0.50] zoomed X", 1),
    );
    put_the_keyboard_on(SPAN_X);
    let new = made(answer(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_X.to_string(),
        side: "down".to_string(),
        take_focus: true,
        ..Default::default()
    })));
    let zoomed = |daemon: &Daemon| {
        snapshot(daemon).tabs.into_iter().find(|tab| tab.tab == SPANNING_TAB).unwrap().zoomed_panes
    };
    until(
        "the focused same-machine split to join both copies of the zoom",
        || {
            zoomed(&machines.laptop) == [SPAN_X, new.as_str()]
                && zoomed(&machines.devenv) == [SPAN_X, new.as_str()]
        },
        || format!("{:?} / {:?}", zoomed(&machines.laptop), zoomed(&machines.devenv)),
    );
    let view = VIEW.lock().unwrap().clone().unwrap();
    assert_eq!(view.keyboard_pane_id, new);
    assert_eq!(view.zoomed_pane_ids, [SPAN_X, new.as_str()]);
}

#[test]
fn a_mixed_version_tab_refuses_multi_pane_zoom_before_writing_any_copy() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_built();
    let devenv = Daemon::start_built();
    let local_tree = format!("[[{SPAN_A}/{SPAN_B} 0.50]|~{SPAN_X}@devenv 0.50]");
    let remote_tree = format!("[[~{SPAN_A}@laptop/~{SPAN_B}@laptop 0.50]|{SPAN_X} 0.50]");
    let mut local = laptop.connect();
    let mut remote = devenv.connect();
    make(&mut local, create(SPAN_A, in_new_tab(SPANNING_TAB)));
    make(
        &mut local,
        create(SPAN_B, zeno_harness::requests::beside(SPAN_A, daemon_proto::Side::Down)),
    );
    make(&mut remote, create(SPAN_X, in_new_tab(SPANNING_TAB)));
    expect(&mut local, seeded(&local_tree, 1), daemon_proto::Outcome::Done);
    expect(&mut remote, seeded(&remote_tree, 1), daemon_proto::Outcome::Done);

    let relay = devenv.saying_protocol_minor(22);
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    let text = std::fs::read_to_string(&config)
        .unwrap()
        .replace(devenv.socket_path().to_str().unwrap(), relay.socket_path().to_str().unwrap());
    std::fs::write(&config, text).unwrap();
    watch();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Default::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the old daemon to attach",
        || tab_holding(SPAN_X).as_deref() == Some(SPANNING_TAB),
        || format!("{:?}", rows()),
    );
    let before = [spanning_copy(&laptop), spanning_copy(&devenv)];
    let asked = ZoomPane {
        pane_ids: [SPAN_A, SPAN_X].map(str::to_string).to_vec(),
        mode: zeno::proto::ZoomMode::Set.into(),
        ..Default::default()
    };
    for _ in 0..2 {
        let why = refusal(request::Payload::ZoomPane(asked.clone()));
        assert!(why.contains("devenv") && why.contains("1.22"), "{why}");
        assert_eq!([spanning_copy(&laptop), spanning_copy(&devenv)], before);
    }
    a_refused_zoom_keeps_selection_until_escape();

    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane {
        pane_id: SPAN_A.to_string(),
        ..Default::default()
    })));
    until(
        "the singleton zoom to reach both daemons",
        || {
            [&laptop, &devenv].iter().all(|daemon| {
                spanning_copy(daemon).is_some_and(|(tree, generation)| {
                    tree.ends_with(" zoomed A") && generation == 2
                })
            })
        },
        || format!("{:?} / {:?}", spanning_copy(&laptop), spanning_copy(&devenv)),
    );
    let single = [spanning_copy(&laptop), spanning_copy(&devenv)];
    let why = refusal(request::Payload::SplitPane(SplitPane {
        pane_id: SPAN_A.to_string(),
        side: "down".to_string(),
        take_focus: true,
        ..Default::default()
    }));
    assert!(why.contains("devenv") && why.contains("1.22"), "{why}");
    assert_eq!([spanning_copy(&laptop), spanning_copy(&devenv)], single);

    let mut seeded = seeded(&local_tree, 3);
    let daemon_proto::request::Service::Tab(request) = &mut seeded else { unreachable!() };
    let Some(daemon_proto::tab_request::Request::SetTree(set)) = &mut request.request else {
        unreachable!()
    };
    set.based_on = 2;
    set.zoomed_panes = [SPAN_A, SPAN_X].map(str::to_string).to_vec();
    expect(&mut local, seeded, daemon_proto::Outcome::Done);
    put_the_keyboard_on(SPAN_A);
    until(
        "the newer daemon's zoom to appear in the window",
        || {
            VIEW.lock()
                .unwrap()
                .as_ref()
                .is_some_and(|view| view.zoomed_pane_ids == [SPAN_A, SPAN_X])
        },
        || format!("{:?}", VIEW.lock().unwrap()),
    );
    put_the_keyboard_on(SPAN_B);
    assert_eq!(VIEW.lock().unwrap().as_ref().unwrap().zoomed_pane_ids, [SPAN_B, SPAN_X]);
    let recorded = snapshot(&laptop).tabs.into_iter().find(|tab| tab.tab == SPANNING_TAB).unwrap();
    assert_eq!(recorded.zoomed_panes, [SPAN_A, SPAN_X]);
    assert_eq!(recorded.layout_generation, 3);
    assert_eq!(spanning_copy(&devenv), single[1]);
}

fn a_refused_zoom_keeps_selection_until_escape() {
    use zeno::proto::{KeyDown, KeyEvent, RunAction, ZoomSelection};

    put_the_keyboard_on(SPAN_A);
    for pane in [SPAN_A, SPAN_B] {
        assert_ok(&answer(request::Payload::ZoomSelection(ZoomSelection {
            pane_id: pane.to_string(),
            ..Default::default()
        })));
    }
    let why = refusal(request::Payload::RunAction(RunAction {
        action: "core.zoom".into(),
        ..Default::default()
    }));
    assert!(why.contains("devenv") && why.contains("1.22"), "{why}");
    let selected = || {
        let view = VIEW.lock().unwrap().clone().unwrap();
        crate::view::find_pane(&view, SPAN_A).unwrap().zoom_selected
    };
    assert!(selected());
    let escaped = answer(request::Payload::KeyDown(KeyDown {
        key: Some(KeyEvent { key: "Escape".into(), action: "press".into(), ..Default::default() }),
        ..Default::default()
    }));
    assert!(matches!(escaped.payload, Some(response::Payload::KeyHandled(key)) if !key.to_pane));
    assert!(!selected());
}

// --- a machine whose daemon hands over --------------------------------------------------

const DEVENV_SECOND: &str = "p2devenv00";

/// Long enough for anything a window does on hearing a machine come back to have landed: a
/// reconnect and a reconcile take well under this on a loaded machine.
const SETTLED: Duration = Duration::from_secs(2);

/// What the window shows: its tabs in order, each pane's tab, and the spanning tab's tree.
fn arranged() -> (Vec<String>, Vec<(String, String)>, Option<String>) {
    let (rows, tree) = placed();
    (order(), rows, tree)
}

/// Each pane's tab and the spanning tab's tree, without the order of the tabs. A window with no
/// saved arrangement lists the tabs of a machine that answers again after the others', so a
/// machine that stopped can come back with its own tabs moved to the end.
fn placed() -> (Vec<(String, String)>, Option<String>) {
    let mut rows = rows_by_tab();
    rows.sort();
    (rows, drawn(SPANNING_TAB))
}

/// A tab spanning both machines, and on the devenv a tab of its own holding two panes.
fn both_machines_with_a_devenv_tab_of_two() -> TwoMachines {
    let machines =
        a_tab_spanning_two_machines(&["A"], ("[A|~X@devenv 0.50]", 1), ("[~A@laptop|X 0.50]", 1));
    let below = zeno_harness::requests::beside(DEVENV_PANE, daemon_proto::Side::Down);
    make(&mut machines.devenv.connect(), create(DEVENV_SECOND, below));
    until(
        "the window to list every pane of both machines",
        || rows_by_tab().len() == 5,
        || format!("the window lists {:?}", rows_by_tab()),
    );
    machines
}

fn every_pane_listed_again() {
    until(
        "the window to list every pane again",
        || rows_by_tab().len() == 5,
        || format!("the window lists {:?}", rows_by_tab()),
    );
    std::thread::sleep(SETTLED);
}

/// Waits until the window has heard from the daemon now serving at `machine`'s socket: a tab
/// made there reaches the list, and leaves it again once closed, so the list is that daemon's.
fn heard_from(machine: &Daemon, pane: &str) {
    let tab = pane.replacen('p', "t", 1);
    make(&mut machine.connect(), create(pane, in_new_tab(&tab)));
    until(
        "the window to list a pane made since",
        || tab_holding(pane).is_some(),
        || format!("the window lists {:?}", rows_by_tab()),
    );
    expect(&mut machine.connect(), close_request(pane), daemon_proto::Outcome::Done);
    until(
        "the window to drop the pane made since",
        || tab_holding(pane).is_none(),
        || format!("the window lists {:?}", rows_by_tab()),
    );
}

fn handed_over(answer: &daemon_proto::Answer) {
    assert_eq!(answer.outcome(), daemon_proto::Outcome::Done, "{}", answer.reason);
}

/// What the window says of `daemon`'s connection: connected, stale or disconnected.
fn machine_state(daemon: &str) -> Option<String> {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        return None;
    };
    window.daemons.into_iter().find(|machine| machine.daemon_id == daemon).map(|m| m.state)
}

/// A machine's daemon handing its panes to a newer one is not that machine leaving: every pane
/// stays in its tab and the window's tabs stay as they were (kan a_32xp8JJJS).
#[test]
fn a_machine_handing_over_keeps_its_panes_in_their_tabs() {
    let _turn = zeno::testing::fresh_session();
    let mut machines = both_machines_with_a_devenv_tab_of_two();
    let before = arranged();

    handed_over(&machines.devenv.replace(None));
    heard_from(&machines.devenv, "p9devenv00");
    every_pane_listed_again();

    assert_eq!(arranged(), before, "the devenv's handoff rearranged the window");
}

/// The same while the window is opening onto its saved arrangement, as in an upgrade: the app
/// relaunches and both machines' daemons hand over as it attaches them.
#[test]
fn machines_handing_over_as_the_window_reopens_keep_their_panes_in_their_tabs() {
    let turn = zeno::testing::fresh_session();
    let mut machines = both_machines_with_a_devenv_tab_of_two();
    let config = machines.laptop.zeno_config_naming("laptop", &[("devenv", &machines.devenv)]);
    let saved = machines.laptop.root().join("window-1.toml");
    let reopen = || {
        watch();
        assert_ok(&answer(request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            state_path: saved.to_string_lossy().into_owned(),
            ..Startup::default()
        })));
        assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    };
    turn.relaunch();
    reopen();
    until(
        "the arrangement to hold every tab",
        || std::fs::read_to_string(&saved).is_ok_and(|saved| saved.contains(DEVENV_TAB)),
        || std::fs::read_to_string(&saved).unwrap_or_default(),
    );
    every_pane_listed_again();
    let before = arranged();
    zeno::testing::flush_arrangements();
    let regions_before = std::fs::read_to_string(&saved).unwrap();
    assert_ok(&answer(request::Payload::Quitting(zeno::proto::Quitting::default())));

    turn.relaunch();
    let laptop_replacing = machines.laptop.start_replacing(None);
    let replacing = machines.devenv.start_replacing(None);
    reopen();
    handed_over(&machines.devenv.finish_replacing(replacing));
    handed_over(&machines.laptop.finish_replacing(laptop_replacing));
    heard_from(&machines.devenv, "p9devenv00");
    heard_from(&machines.laptop, "p9laptop00");
    every_pane_listed_again();

    assert_eq!(arranged(), before, "the handoffs rearranged the reopened window");
    zeno::testing::flush_arrangements();
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap().matches("[[region]]").count(),
        regions_before.matches("[[region]]").count(),
        "the saved arrangement gained regions:\n{}",
        std::fs::read_to_string(&saved).unwrap()
    );
}

/// The same when the devenv cannot be reached for long enough to be drawn unreachable before it
/// answers again, as when the link it is reached by goes down with the local daemon's handoff.
#[test]
fn a_machine_unreachable_for_a_while_keeps_its_panes_in_their_tabs() {
    let _turn = zeno::testing::fresh_session();
    let mut machines = both_machines_with_a_devenv_tab_of_two();
    let before = placed();

    expect(
        &mut machines.devenv.connect(),
        zeno_harness::requests::session(daemon_proto::session_request::Request::Stop(
            daemon_proto::session_request::Stop {},
        )),
        daemon_proto::Outcome::Done,
    );
    machines.devenv.wait_for_exit();
    until(
        "the devenv to be drawn unreachable",
        || drawn(SPANNING_TAB).is_some_and(|tree| tree.contains('?')),
        || format!("the tab is drawn {:?}", drawn(SPANNING_TAB)),
    );
    machines.devenv.restart();
    heard_from(&machines.devenv, "p9devenv00");
    every_pane_listed_again();

    assert_eq!(placed(), before, "the devenv coming back moved its panes");
}

/// The same when the devenv's daemon ends abruptly and is started again, as after a crash: the
/// window reads it stale meanwhile rather than unreachable.
#[test]
fn a_machine_whose_daemon_ends_abruptly_keeps_its_panes_in_their_tabs() {
    let _turn = zeno::testing::fresh_session();
    let mut machines = both_machines_with_a_devenv_tab_of_two();
    let before = placed();

    let state = machines.devenv.root().join("daemon.state.json");
    until(
        "the devenv to write every pane down",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains(DEVENV_SECOND)),
        || std::fs::read_to_string(&state).unwrap_or_default(),
    );
    machines.devenv.kill();
    until(
        "the window to read the devenv stale",
        || machine_state("devenv").as_deref() == Some("stale"),
        || format!("the window reads it {:?}", machine_state("devenv")),
    );
    machines.devenv.restart();
    heard_from(&machines.devenv, "p9devenv00");
    every_pane_listed_again();

    assert_eq!(placed(), before, "the devenv coming back moved its panes");
}
