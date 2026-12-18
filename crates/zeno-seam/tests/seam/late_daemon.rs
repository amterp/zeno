//! A daemon slow to answer does not hold the window closed.
//!
//! Every daemon a config names used to be attached, one after another, before the shell had made
//! a window, so a devenv slow to answer kept the window from appearing for up to a minute and a
//! half (kan a_2Y3LSOogS). Staged with a relay in front of a real daemon that holds back its
//! answer to the window's subscribe (`zeno_harness::Relay`), because nothing can ask a daemon
//! to be slow on cue. Local rather than over ssh, because the rule is the same for every daemon
//! and the transport adds nothing to it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use std::path::Path;

use prost::Message;
use zeno::proto::{
    CenteredFloat, ClosePane, CreateTab, Event, MoveTab, OpenWindow, ProblemsChanged, Quitting,
    ReadWindow, Request, Response, SetTabFolded, SplitPane, Startup, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::composition::{DaemonId, saved};
use zeno_core::mirror::{PaneId, TabId};
use zeno_daemon_proto::{self as daemon_proto, session_request};
use zeno_harness::requests::{beside, create, in_new_tab, make, shape, snapshot};
use zeno_harness::{Daemon, until};

/// How long the relay holds back the daemon's state: longer than anyone would wait for a
/// window, shorter than the window's own patience for a first snapshot.
const SLOW: Duration = Duration::from_secs(5);

#[test]
fn a_slow_daemon_does_not_hold_the_window_closed() {
    let _turn = zeno::testing::fresh_session();
    watch_problems();
    let daemon = Daemon::start_built();
    let relay = daemon.delaying_answers_where(subscribes, SLOW);

    let asked = Instant::now();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: relay.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    // Bounded by the daemon's delay itself: a start that waited for the daemon took at least
    // that long, and any less is a start that did not, however busy the machine.
    let started_in = asked.elapsed();
    assert!(
        started_in < SLOW,
        "starting took {started_in:?} waiting for a daemon {SLOW:?} slow to answer.\n  Impact: \
         the window does not appear until every daemon it names has answered."
    );

    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the slow daemon's pane to arrive in the open window",
        || listed_panes() == 1,
        || format!("the window lists {} panes", listed_panes()),
    );
    until(
        "the window to be told the daemon is connected",
        || health_of("local").last().map(String::as_str) == Some("connected"),
        || format!("the window was told {:?}", health_of("local")),
    );
    // Told what it was waiting for before it arrived. Not necessarily first: a busy machine can
    // leave the attach thread behind the read, or a held-back answer can read as stale first.
    let told = health_of("local");
    let said = |state: &str| told.iter().position(|health| health == state);
    assert!(
        matches!((said("connecting"), said("connected")), (Some(waiting), Some(arrived)) if waiting < arrived),
        "the window was not told what it is waiting for: {told:?}"
    );
    drop(relay);
}

/// A daemon that was not there when the window opened is attached once it is, without a relaunch,
/// and the window says meanwhile that it is missing.
///
/// A relaunch is what a daemon given up on at launch used to need, and it costs the panes on
/// every machine that was fine. Nothing listens at the socket the config names until a real
/// daemon's socket is linked there, which is a daemon coming up from the window's point of view.
#[test]
fn a_daemon_missing_at_launch_is_attached_once_it_answers() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::use_product_patience();
    watch_problems();
    let daemon = Daemon::start_built();
    let named = daemon.root().join("named.sock");
    let config = daemon.root().join("zeno.toml");
    std::fs::write(
        &config,
        format!("[[daemon]]\nid = \"local\"\nsocket = {:?}\n", named.to_string_lossy()),
    )
    .expect("the harness root is writable");

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let named_path = named.to_string_lossy().to_string();
    until(
        "the window to say the daemon is missing",
        || problems().iter().any(|problem| problem.contains(&named_path)),
        || format!("the problems raised are {:?}", problems()),
    );

    std::os::unix::fs::symlink(daemon.socket_path(), &named).expect("the socket can be linked");
    until(
        "the daemon's pane to arrive once it answers",
        || listed_panes() == 1,
        || format!("the window lists {} panes", listed_panes()),
    );
    until(
        "the window to take back what it said",
        || problems().is_empty(),
        || format!("the problems still raised are {:?}", problems()),
    );
}

/// A daemon on its way when the window opens keeps its place in the arrangement, and gets it
/// back when it answers.
///
/// The window writes its arrangement as it opens. Written as it stood then, without the tabs of a
/// daemon that had not answered, one slow launch erased them from the file, and a daemon that
/// answered later had its tabs opened at the end of the list.
#[test]
fn a_daemon_on_its_way_keeps_its_place_in_the_arrangement() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let arrangement = daemon.root().join("window-1.toml");
    start(&daemon.zeno_config(), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to open onto a tab",
        || listed_tabs().len() == 1,
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        take_focus: true,
        ..CreateTab::default()
    })));
    until(
        "the second tab to arrive",
        || listed_tabs().len() == 2,
        || format!("the window lists {:?}", listed_tabs()),
    );
    let before = listed_tabs();
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));

    turn.relaunch();
    let relay = daemon.delaying_answers_where(subscribes, SLOW);
    start(&relay.zeno_config(), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    zeno::testing::flush_arrangements();
    assert_eq!(
        saved_tabs(&arrangement),
        before,
        "opening while the daemon was on its way rewrote the arrangement without its tabs"
    );
    until(
        "the daemon's tabs to come back as they were left",
        || listed_tabs() == before,
        || format!("the window lists {:?} and was left with {before:?}", listed_tabs()),
    );
    drop(relay);
}

/// A tab on two machines keeps its place across a relaunch.
///
/// Its place in the arrangement is first, because the devenv answered first and the tab began
/// there. On the next launch the laptop answers first and lists the tab where it made its part of
/// it, after the tabs it made earlier. A window that opens its tabs in the order each machine
/// lists them puts it last, though the arrangement says first - and the tab on two machines is the
/// only one whose place two machines disagree about.
#[test]
fn a_tab_on_two_machines_keeps_its_place_across_a_relaunch() {
    let turn = zeno::testing::fresh_session();
    let (laptop, devenv) = (Daemon::start_built(), Daemon::start_built());
    make(&mut laptop.connect(), create("p1laptop01", in_new_tab("t1laptop01")));
    make(&mut devenv.connect(), create("p1devenv01", in_new_tab("t1devenv01")));
    make(&mut laptop.connect(), create("p1laptop02", in_new_tab("t1laptop02")));
    let arrangement = laptop.root().join("window-1.toml");
    let config = laptop.root().join("two-machines.toml");

    // The laptop answers last, so the devenv's tab is first in the window.
    let late_laptop = laptop.delaying_answers_where(first_subscription(), SLOW);
    start(&two_machines(&config, late_laptop.socket_path(), devenv.socket_path()), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "all three tabs to be listed",
        || listed_tabs().len() == 3,
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1devenv01".to_string(),
        new_pane_daemon_id: "laptop".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the devenv's tab to hold a pane on the laptop too",
        || spanning_tabs() == ["t1devenv01"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    let before = listed_tabs();
    assert_eq!(before.first().map(String::as_str), Some("t1devenv01"), "{before:?}");
    until(
        "the arrangement to say so",
        || saved_tabs(&arrangement) == before,
        || format!("the arrangement lists {:?}, the window {before:?}", saved_tabs(&arrangement)),
    );
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));
    drop(late_laptop);

    // Now the devenv answers last, and the laptop lists the tab after its own.
    turn.relaunch();
    let late_devenv = devenv.delaying_answers_where(first_subscription(), SLOW);
    start(&two_machines(&config, laptop.socket_path(), late_devenv.socket_path()), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's tabs to be listed",
        || listed_tabs().len() == 3,
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_eq!(listed_tabs(), before, "the tab on two machines was not put back where it was");
    until(
        "the devenv to answer and its part of the tab to return",
        || spanning_tabs() == ["t1devenv01"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_eq!(listed_tabs(), before, "the devenv's answer moved the tab");
    drop(late_devenv);
}

/// A late daemon's tabs on both sides of a tab it shares come back in their order, through the
/// handovers an upgrade brings.
///
/// An upgrade relaunched Zeno onto nine devenv tabs, the seventh shared with the laptop, and both
/// daemons handed over to the new build's. The laptop answered first, so the window opened onto
/// the seventh alone, and the devenv's tabs came back as seven, eight, nine, one to six.
#[test]
fn a_late_daemons_tabs_around_a_shared_tab_keep_their_order_through_handovers() {
    let turn = zeno::testing::fresh_session();
    let (mut laptop, mut devenv) = (Daemon::start_built(), Daemon::start_built());
    let tabs: Vec<String> = (1..=9).map(|n| format!("t{n}devenv00")).collect();
    for (n, tab) in tabs.iter().enumerate() {
        make(&mut devenv.connect(), create(&format!("p{}devenv00", n + 1), in_new_tab(tab)));
    }
    let arrangement = laptop.root().join("window-1.toml");
    let config = laptop.root().join("two-machines.toml");
    start(&two_machines(&config, laptop.socket_path(), devenv.socket_path()), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the devenv's tabs to be listed",
        || listed_tabs() == tabs,
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p7devenv00".to_string(),
        new_pane_daemon_id: "laptop".to_string(),
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the seventh tab to hold a pane on the laptop too",
        || spanning_tabs() == ["t7devenv00"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    until(
        "the arrangement to list the tabs",
        || saved_tabs(&arrangement) == tabs,
        || format!("the arrangement lists {:?}", saved_tabs(&arrangement)),
    );
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));

    turn.relaunch();
    watch_problems();
    let late_devenv = devenv.delaying_answers_where(first_subscription(), SLOW);
    start(&two_machines(&config, laptop.socket_path(), late_devenv.socket_path()), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let handed = laptop.replace(None);
    assert_eq!(handed.outcome(), daemon_proto::Outcome::Done, "{}", handed.reason);
    until(
        "the devenv to answer and its tabs to come back in their order",
        || listed_tabs() == tabs && spanning_tabs() == ["t7devenv00"],
        || format!("the window lists {:?}", listed_tabs()),
    );

    HEALTH.lock().expect("a panicking test poisoned the health").clear();
    let handed = devenv.replace(None);
    assert_eq!(handed.outcome(), daemon_proto::Outcome::Done, "{}", handed.reason);
    until(
        "the window to follow the devenv's successor",
        || {
            let told = health_of("devenv");
            told.len() > 1 && told.last().map(String::as_str) == Some("connected")
        },
        || format!("the window was told {:?}", health_of("devenv")),
    );
    assert_eq!(listed_tabs(), tabs, "the devenv's handover moved its tabs");
    drop(late_devenv);
}

/// The tabs the window lists that hold panes on more than one machine.
/// A machine taken out of the config, and Zeno relaunched, leaves every tab the window holds:
/// the laptop's copy of the tab they shared is written without the devenv's pane, and the devenv,
/// which nothing reaches any more, keeps its own (owner's decision
/// spanning-tab-departed-machine).
#[test]
fn a_machine_taken_out_of_the_config_leaves_every_tab() {
    let turn = zeno::testing::fresh_session();
    let (laptop, devenv) = (Daemon::start_built(), Daemon::start_built());
    make(&mut laptop.connect(), create("p1laptop01", in_new_tab("t1laptop01")));
    let arrangement = laptop.root().join("window-1.toml");
    start(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's tab to be listed",
        || listed_tabs() == ["t1laptop01"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1laptop01".to_string(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    let Some(response::Payload::Made(float)) = answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1laptop01".to_string(),
        new_pane_daemon_id: "devenv".to_string(),
        floating: Some(CenteredFloat {}),
        ..SplitPane::default()
    }))
    .payload
    else {
        panic!("a second pane on the devenv should float over the tab");
    };
    until(
        "the tab to hold a pane on the devenv, and the arrangement to name the devenv",
        || {
            spanning_tabs() == ["t1laptop01"]
                && saved_daemons(&arrangement).contains(&"devenv".to_string())
        },
        || format!("the arrangement names {:?}", saved_daemons(&arrangement)),
    );
    wait_for_foreign_leaf(&laptop, "t1laptop01", "the laptop's copy to name the devenv's pane");
    wait_for_foreign_leaf(&devenv, "t1laptop01", "the devenv's copy to name the laptop's pane");
    let original = own_float(&devenv, &float.pane_id).expect("the devenv holds the float");
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));

    turn.relaunch();
    start(&laptop.zeno_config_naming("laptop", &[]), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's copy to be written without the devenv's pane",
        || {
            let held = snapshot(&mut laptop.connect());
            foreign_leaves(&laptop, "t1laptop01") == 0
                && held
                    .tabs
                    .iter()
                    .all(|tab| tab.floating.as_ref().is_none_or(|floats| floats.panes.is_empty()))
        },
        || format!("the laptop holds {:?}", snapshot(&mut laptop.connect()).tabs),
    );
    assert!(foreign_leaves(&devenv, "t1laptop01") > 0, "the devenv's own copy was left alone");
    let mut remote = devenv.connect();
    let first_tile = snapshot(&mut remote)
        .panes
        .into_iter()
        .find(|pane| pane.pane != float.pane_id)
        .expect("the devenv holds a tiled pane")
        .pane;
    let new_tile = "p2devenv01";
    make(&mut remote, create(new_tile, beside(&first_tile, daemon_proto::Side::Right)));
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));
    turn.relaunch();
    let (late_laptop, laptop_answers) = laptop.holding_answers_where(first_subscription());
    let config = laptop.root().join("two-machines.toml");
    start(&two_machines(&config, late_laptop.socket_path(), devenv.socket_path()), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the returning devenv's panes to move together before the laptop answers",
        || {
            own_float(&devenv, &float.pane_id).is_some_and(|(tab, pane)| {
                tab != original.0
                    && pane == original.1
                    && snapshot(&mut devenv.connect()).tabs.into_iter().any(|held| {
                        held.tab == tab
                            && held.root.is_some_and(|root| shape(&root).contains(new_tile))
                    })
            })
        },
        || {
            format!(
                "the devenv holds {:?} and the window lists {:?}",
                own_float(&devenv, &float.pane_id),
                listed_tabs()
            )
        },
    );
    laptop_answers.release_all();
    until(
        "the laptop's tab to return",
        || listed_tabs().contains(&original.0),
        || format!("the window lists {:?}", listed_tabs()),
    );
}

fn own_float(daemon: &Daemon, pane: &str) -> Option<(String, daemon_proto::FloatingPane)> {
    let held = snapshot(&mut daemon.connect());
    held.tabs.into_iter().find_map(|tab| {
        let entry = tab.floating?.panes.into_iter().find(|entry| {
            matches!(&entry.member, Some(daemon_proto::floating_pane::Member::Pane(id)) if id == pane)
        })?;
        Some((tab.tab, entry))
    })
}

/// A machine renamed in the config, at the endpoint it had, is the same machine: its panes stay in
/// the tab it shares with the laptop.
#[test]
fn a_machine_renamed_in_the_config_keeps_its_place_in_every_tab() {
    let turn = zeno::testing::fresh_session();
    let (laptop, devenv) = (Daemon::start_built(), Daemon::start_built());
    make(&mut laptop.connect(), create("p1laptop01", in_new_tab("t1laptop01")));
    let arrangement = laptop.root().join("window-1.toml");
    start(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the laptop's tab to be listed",
        || listed_tabs() == ["t1laptop01"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        pane_id: "p1laptop01".to_string(),
        new_pane_daemon_id: "devenv".to_string(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the tab to hold a pane on the devenv, and the arrangement to name the devenv",
        || {
            spanning_tabs() == ["t1laptop01"]
                && saved_daemons(&arrangement).contains(&"devenv".to_string())
        },
        || format!("the arrangement names {:?}", saved_daemons(&arrangement)),
    );
    wait_for_foreign_leaf(&laptop, "t1laptop01", "the laptop's copy to name the devenv's pane");
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));

    turn.relaunch();
    start(&laptop.zeno_config_naming("laptop", &[("box", &devenv)]), &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the tab to hold the renamed machine's pane again",
        || spanning_tabs() == ["t1laptop01"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    wait_for_foreign_leaf(
        &laptop,
        "t1laptop01",
        "the laptop's copy to keep the renamed machine's pane",
    );
}

fn wait_for_foreign_leaf(daemon: &Daemon, tab: &str, what: &str) {
    until(
        what,
        || foreign_leaves(daemon, tab) > 0,
        || format!("the daemon holds {:?}", snapshot(&mut daemon.connect()).tabs),
    );
}

/// The machines a saved arrangement lists as followed.
fn saved_daemons(arrangement: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(arrangement).unwrap_or_default();
    saved::from_toml(&text)
        .map(|saved| saved.daemons.iter().map(|daemon| daemon.id.to_string()).collect())
        .unwrap_or_default()
}

/// How many other machines' panes `daemon`'s copy of `tab` keeps.
fn foreign_leaves(daemon: &Daemon, tab: &str) -> usize {
    let snapshot = snapshot(&mut daemon.connect());
    snapshot
        .tabs
        .iter()
        .find(|held| held.tab == tab)
        .and_then(|held| held.root.as_ref())
        .map_or(0, |root| shape(root).matches('~').count())
}

fn spanning_tabs() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .iter()
            .flat_map(|roster| roster.tabs.iter())
            .filter(|tab| tab.daemon_ids.len() > 1)
            .map(|tab| tab.tab_id.clone())
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_daemon_on_its_way_takes_neither_the_screen_nor_the_keyboard() {
    // Somebody typing into the tab on screen when a devenv answers goes on typing there. Its
    // tabs coming back used to bring the last of them on screen with the keyboard in the
    // devenv's half, so the next keystrokes reached an agent on another machine.
    let _turn = zeno::testing::fresh_session();
    let local = Daemon::start_built();
    make(&mut local.connect(), create("a1", in_new_tab("t1")));
    make(&mut local.connect(), create("a3", in_new_tab("t3")));
    let devenv = Daemon::start_built();
    make(&mut devenv.connect(), create("b2", in_new_tab("t2")));
    make(&mut devenv.connect(), create("b3", in_new_tab("t3")));
    let relay = devenv.delaying_answers_where(subscribes, SLOW);

    let region = |daemon: &str, pane: &str, keyboard: bool| saved::SavedRegion {
        daemon: DaemonId::new(daemon),
        weight: Some(1.0),
        pane: Some(PaneId::new(pane)),
        keyboard,
    };
    let tab = |id: &str, regions| saved::SavedTab { id: TabId::new(id), regions };
    let arrangement = local.root().join("window-1.toml");
    let left = saved::Saved {
        tabs: vec![
            tab("t1", vec![region("local", "a1", true)]),
            tab("t2", vec![region("devenv", "b2", true)]),
            tab("t3", vec![region("local", "a3", true), region("devenv", "b3", false)]),
        ],
        showing: Some(TabId::new("t1")),
        ..saved::Saved::default()
    };
    std::fs::write(&arrangement, saved::to_toml(&left)).expect("the harness root is writable");
    let config = local.root().join("zeno-late.toml");
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\nsocket = \
             {:?}\n",
            local.socket_path().to_string_lossy(),
            relay.socket_path().to_string_lossy()
        ),
    )
    .expect("the harness root is writable");

    start(&config, &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    assert_eq!(keyboard(), ("t1".to_string(), "a1".to_string()), "the window opened elsewhere");
    until(
        "the devenv's tabs to come back in their place",
        || listed_tabs() == ["t1", "t2", "t3"],
        || format!("the window lists {:?}", listed_tabs()),
    );
    assert_eq!(
        keyboard(),
        ("t1".to_string(), "a1".to_string()),
        "the devenv answering moved the screen or the keyboard"
    );
    drop(relay);
}

#[test]
fn the_only_visible_tab_keeps_its_fold_while_another_daemon_is_missing() {
    let _turn = zeno::testing::fresh_session();
    let local = Daemon::start_built();
    make(&mut local.connect(), create("a1", in_new_tab("t1")));
    make(&mut local.connect(), create("a3", in_new_tab("t3")));
    let missing = local.root().join("missing.sock");
    let config = local.root().join("zeno-late.toml");
    std::fs::write(&config, format!(
        "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\nsocket = {:?}\n",
        local.socket_path().to_string_lossy(), missing.to_string_lossy()
    )).expect("config");
    let region = |daemon: &str, pane: &str| saved::SavedRegion {
        daemon: DaemonId::new(daemon),
        weight: Some(1.0),
        pane: Some(PaneId::new(pane)),
        keyboard: true,
    };
    let tab = |id: &str, region| saved::SavedTab { id: TabId::new(id), regions: vec![region] };
    let arrangement = local.root().join("window-1.toml");
    let left = saved::Saved {
        tabs: vec![
            tab("t1", region("local", "a1")),
            tab("t3", region("local", "a3")),
            tab("t2", region("devenv", "b2")),
        ],
        showing: Some(TabId::new("t1")),
        ..saved::Saved::default()
    };
    std::fs::write(&arrangement, saved::to_toml(&left)).expect("arrangement");
    start(&config, &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until("two local tabs", || listed_tabs() == ["t1", "t3"], || format!("{:?}", listed_tabs()));
    assert_ok(&answer(request::Payload::SetTabFolded(SetTabFolded {
        tab_id: "t1".to_string(),
        folded: true,
    })));
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: "a3".to_string(),
        ..ClosePane::default()
    })));
    until("one local tab", || listed_tabs() == ["t1"], || format!("{:?}", listed_tabs()));
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        panic!("window")
    };
    assert!(window.roster.expect("roster").tabs[0].folded);
    zeno::testing::flush_arrangements();
    let saved = saved::from_toml(&std::fs::read_to_string(arrangement).expect("saved"))
        .expect("arrangement");
    assert!(saved.presentation.folded_tabs.contains(&TabId::new("t1")));
}

#[test]
fn a_fold_survives_a_daemon_that_arrives_after_the_window_opens() {
    let _turn = zeno::testing::fresh_session();
    let local = Daemon::start_built();
    make(&mut local.connect(), create("a1", in_new_tab("t1")));
    let remote = Daemon::start_built();
    make(&mut remote.connect(), create("b2", in_new_tab("t2")));
    let relay = remote.delaying_answers_where(subscribes, SLOW);
    let region = |daemon: &str, pane: &str| saved::SavedRegion {
        daemon: DaemonId::new(daemon),
        weight: Some(1.0),
        pane: Some(PaneId::new(pane)),
        keyboard: true,
    };
    let tab = |id: &str, region| saved::SavedTab { id: TabId::new(id), regions: vec![region] };
    let arrangement = local.root().join("window-1.toml");
    let mut left = saved::Saved {
        tabs: vec![tab("t1", region("local", "a1")), tab("t2", region("devenv", "b2"))],
        showing: Some(TabId::new("t1")),
        ..saved::Saved::default()
    };
    left.presentation.folded_tabs.insert(TabId::new("t1"));
    std::fs::write(&arrangement, saved::to_toml(&left)).expect("arrangement");
    let config = local.root().join("zeno-late.toml");
    std::fs::write(&config, format!(
        "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\nsocket = {:?}\n",
        local.socket_path().to_string_lossy(), relay.socket_path().to_string_lossy()
    )).expect("config");
    start(&config, &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    assert_eq!(listed_tabs(), ["t1"]);
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        panic!("window")
    };
    assert!(window.roster.expect("roster").tabs[0].folded);
    zeno::testing::flush_arrangements();
    let saved = saved::from_toml(&std::fs::read_to_string(&arrangement).expect("saved"))
        .expect("arrangement");
    assert!(saved.presentation.folded_tabs.contains(&TabId::new("t1")));
    until("the remote tab", || listed_tabs() == ["t1", "t2"], || format!("{:?}", listed_tabs()));
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        panic!("window")
    };
    assert!(window.roster.expect("roster").tabs[0].folded);
}

#[test]
fn a_tab_moved_away_and_back_does_not_recover_its_fold_while_a_daemon_is_missing() {
    let _turn = zeno::testing::fresh_session();
    let local = Daemon::start_built();
    for (pane, tab) in [("a1", "t1"), ("a2", "t2"), ("a3", "t3")] {
        make(&mut local.connect(), create(pane, in_new_tab(tab)));
    }
    let missing = local.root().join("missing.sock");
    let config = local.root().join("zeno-late.toml");
    std::fs::write(&config, format!(
        "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\nsocket = {:?}\n",
        local.socket_path().to_string_lossy(), missing.to_string_lossy()
    )).expect("config");
    let region = |daemon: &str, pane: &str| saved::SavedRegion {
        daemon: DaemonId::new(daemon),
        weight: Some(1.0),
        pane: Some(PaneId::new(pane)),
        keyboard: true,
    };
    let tab = |id: &str, region| saved::SavedTab { id: TabId::new(id), regions: vec![region] };
    let arrangement = local.root().join("window-1.toml");
    let left = saved::Saved {
        tabs: vec![
            tab("t1", region("local", "a1")),
            tab("t2", region("local", "a2")),
            tab("t3", region("local", "a3")),
            tab("t4", region("devenv", "b4")),
        ],
        showing: Some(TabId::new("t3")),
        ..saved::Saved::default()
    };
    std::fs::write(&arrangement, saved::to_toml(&left)).expect("arrangement");
    start(&config, &arrangement);
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "three local tabs",
        || listed_tabs() == ["t1", "t2", "t3"],
        || format!("{:?}", listed_tabs()),
    );
    let opened = answer(request::Payload::OpenWindow(OpenWindow {
        state_path: local.root().join("window-2.toml").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }));
    assert_ok(&opened);
    let send = |payload| {
        let bytes = Request::new(payload).for_window("window-1").encode_to_vec();
        Response::decode(zeno::dispatch(&bytes).as_slice()).expect("response")
    };
    assert_ok(&send(request::Payload::SetTabFolded(SetTabFolded {
        tab_id: "t1".to_string(),
        folded: true,
    })));
    for to in ["window-2", "window-1"] {
        assert_ok(&send(request::Payload::MoveTab(MoveTab {
            tab_id: "t1".to_string(),
            window: to.to_string(),
            ..MoveTab::default()
        })));
    }
    let Some(response::Payload::Window(window)) =
        send(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        panic!("window")
    };
    let tab = window
        .roster
        .expect("roster")
        .tabs
        .into_iter()
        .find(|tab| tab.tab_id == "t1")
        .expect("returned tab");
    assert!(!tab.folded);
}

/// The tab on screen and the pane the keyboard is in.
fn keyboard() -> (String, String) {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        return (String::new(), String::new());
    };
    let view = window.view.unwrap_or_default();
    (view.tab_id, view.keyboard_pane_id)
}

fn start(config: &Path, arrangement: &Path) {
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: arrangement.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
}

fn two_machines(path: &Path, laptop: &Path, devenv: &Path) -> std::path::PathBuf {
    std::fs::write(
        path,
        format!(
            "[[daemon]]\nid = \"laptop\"\nsocket = {:?}\n\n[[daemon]]\nid = \"devenv\"\n\
             socket = {:?}\n",
            laptop.to_string_lossy(),
            devenv.to_string_lossy()
        ),
    )
    .expect("the harness root is writable");
    path.to_path_buf()
}

/// The tabs the window lists, in order.
fn listed_tabs() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .iter()
            .flat_map(|roster| roster.tabs.iter())
            .map(|tab| tab.tab_id.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// The tabs the arrangement on disk names, in order.
fn saved_tabs(arrangement: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(arrangement).unwrap_or_default();
    saved::from_toml(&text)
        .map(|saved| saved.tabs.iter().map(|tab| tab.id.to_string()).collect())
        .unwrap_or_default()
}

static PROBLEMS: Mutex<Option<ProblemsChanged>> = Mutex::new(None);
static HEALTH: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Every health the window was told about one daemon, in order.
fn health_of(daemon: &str) -> Vec<String> {
    HEALTH
        .lock()
        .expect("a panicking test poisoned the health")
        .iter()
        .filter(|(said_of, _)| said_of == daemon)
        .map(|(_, state)| state.clone())
        .collect()
}

/// Throws away what the last test heard and listens again: problems and daemon health.
fn watch_problems() {
    *PROBLEMS.lock().expect("a panicking test poisoned the problems") = None;
    HEALTH.lock().expect("a panicking test poisoned the health").clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
}

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::ProblemsChanged(problems)) => {
            *PROBLEMS.lock().expect("a panicking test poisoned the problems") = Some(problems);
        }
        Some(event::Payload::BackendHealth(health)) => {
            HEALTH
                .lock()
                .expect("a panicking test poisoned the health")
                .push((health.daemon_id, health.state));
        }
        _ => {}
    }
}

/// What each problem the window has raised says.
fn problems() -> Vec<String> {
    PROBLEMS
        .lock()
        .expect("a panicking test poisoned the problems")
        .clone()
        .map(|changed| changed.problems.into_iter().map(|problem| problem.detail).collect())
        .unwrap_or_default()
}

/// The window's subscribe, whose answer carries the daemon's state.
fn subscribes(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(session_request::Request::Subscribe(_)),
        }))
    )
}

fn first_subscription() -> impl Fn(&daemon_proto::Request) -> bool {
    let first = AtomicBool::new(true);
    // The relay lets events overtake a held snapshot. Let recovery snapshots arrive in order
    // so the window can catch up before it reads the tab's new part.
    move |request| subscribes(request) && first.swap(false, Ordering::Relaxed)
}

fn listed_panes() -> usize {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window.panes.len(),
        _ => 0,
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
