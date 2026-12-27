//! A pane whose daemon stops answering reads `unreachable`, against a real daemon.
//!
//! A devenv rebooted, and for two days the window listed its agents as `idle`, `done` and
//! blocked on the person, because each pane kept what its daemon last said and only the
//! machine's line said otherwise (kan a_2cJ6cgiLw). What the daemon last said is kept, beside
//! the state rather than as it, so that nothing reading a state takes the pane for a live one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::respawn::Cuttable;
use prost::Message;
use zeno::proto::{
    ArrangePane, OpenWindow, PaneCompaction, ReadAsking, ReadPane, ReadWindow, ReattachPane,
    ReloadConfig, Request, Response, RestartAgent, RunAction, SplitPane, Startup, ZoomPane,
    request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto::request::Service;
use zeno_daemon_proto::{Outcome, PaneRequest, pane_request, session_request};
use zeno_harness::requests::{
    among_helpers, close_request, create, expect, helper, in_new_tab, make, session, snapshot,
};
use zeno_harness::{Daemon, Relay, until};

#[test]
fn a_pane_on_a_daemon_that_stops_answering_reads_unreachable_until_it_answers() {
    let _turn = zeno::testing::fresh_session();
    // No bridge runs here, and a pane waiting for one would raise a problem of its own.
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let mut daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent_at_a_dialog("p1");
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to see p1's agent blocked and asking",
        || pane("p1").is_some_and(|(state, _)| state == "blocked") && !read_asking().is_empty(),
        || format!("p1 reads {:?}, asking {:?}", pane("p1"), read_asking()),
    );

    crate::workspace::until_pane_is_saved(&daemon, "p1");
    daemon.kill();

    until(
        "p1 to read unreachable, keeping what it read before",
        || pane("p1").is_some_and(|(state, last)| state == "unreachable" && last == "blocked"),
        || format!("p1 reads {:?}", pane("p1")),
    );
    assert!(
        read_asking().is_empty(),
        "a pane on a daemon nobody can reach still asks for somebody: {:?}",
        read_asking()
    );

    daemon.restart();

    // The restart took its agent, so what it reads now is the new shell's; what matters is that
    // it is the daemon's word again.
    until(
        "p1 to read what its daemon says again",
        || pane("p1").is_some_and(|(state, last)| state != "unreachable" && last.is_empty()),
        || format!("p1 reads {:?}", pane("p1")),
    );
}

/// A quiet helper whose parent's machine stops answering asks for the person, who is the only one
/// left who can act, and goes quiet again once the parent can be reached (MIP-7, section 4; Fencil:
/// helper-notices-to-parent-and-escalation).
#[test]
fn a_quiet_helper_asks_for_the_person_while_its_parent_cannot_be_reached() {
    let _turn = zeno::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_parent_on_the_devenv();
    open_window(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
    until(
        "the window to see the helper blocked, and its parent",
        || pane("p2").is_some_and(|(state, _)| state == "blocked") && pane("p1devenv00").is_some(),
        || format!("p2 reads {:?}, asking {:?}", pane("p2"), read_asking()),
    );
    assert!(read_asking().is_empty(), "a quiet helper asked: {:?}", read_asking());

    devenv.kill();
    until_the_helper_asks();

    // A restart ends the parent's agent, and a parent with no agent hears nothing either.
    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A parent's machine that shuts down closes every pane it holds and brings them back when it
/// starts again, so its helper on another machine is not told that the parent has closed. One told
/// so asks for the person for good, and its daemon closes it once it is idle.
#[test]
fn a_parents_machine_shutting_down_does_not_close_the_parent_for_its_helper() {
    let _turn = zeno::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_parent_on_the_devenv();
    open_window(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
    until_the_helper_is_quiet();

    stop(&mut devenv);
    // Which it does once the window has handled the parent's pane closing, and so once the window
    // would have told the laptop.
    until_the_helper_asks();
    assert_helper_kept(&laptop);

    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A parent's machine that has come back answers before it has brought its panes back, and a
/// window that reaches it in between is not told of the parent. It is on its way, not closed.
#[test]
fn a_parent_still_being_restored_is_not_closed_for_its_helper() {
    let _turn = zeno::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_parent_on_the_devenv();
    open_window(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
    until_the_helper_is_quiet();

    devenv.kill();
    until_the_helper_asks();
    let hold = restart_holding_the_restore(&mut devenv);
    until_connected("devenv");
    until_heard(&devenv, "p3devenv00");
    assert!(pane("p1devenv00").is_none(), "the parent was restored while the restore was held");
    assert_helper_kept(&laptop);
    assert_eq!(read_asking().pane_id, "p2", "quiet with its parent not back yet");

    std::fs::remove_file(&hold).expect("the hold can be let go");
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A machine answers until it has finished shutting down, with its panes already closed, and a
/// window that reaches it then is not told of the parent either.
#[test]
fn a_window_reaching_a_machine_that_is_shutting_down_does_not_close_its_parents() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_helper_with_its_parent_on_the_devenv();
    let link = open_window_over_a_link(&machines, machines.laptop.socket_path());
    let Machines { laptop, mut devenv } = machines;
    until_the_helper_is_quiet();

    link.cut(true);
    until_the_helper_asks();
    let hold = hold_of_a_stop(&laptop);
    std::fs::write(&hold, "").expect("the harness root is writable");
    ask_to_stop(&devenv);
    link.cut(false);
    until(
        "the window to reach the devenv as it shuts down",
        || {
            let (state, detail) = machine("devenv");
            state == "connected" || detail.contains("the daemon is stopping")
        },
        || format!("the devenv is {:?}", machine("devenv")),
    );
    assert_helper_kept(&laptop);

    std::fs::remove_file(&hold).expect("the hold can be let go");
    devenv.wait_for_exit();
    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A window that opens before it has reached a machine cannot say that machine's parents have
/// closed, nor that they hear their helpers, so a quiet helper asks for the person.
#[test]
fn a_machine_not_yet_reached_may_hold_a_helpers_parent() {
    let _turn = zeno::testing::fresh_session();
    let Machines { laptop, devenv } = a_helper_with_its_parent_on_the_devenv();
    let reachable = read(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
    let config = laptop.zeno_config_naming("laptop", &[]);
    name_unreachable(&config, "devenv");
    open_window(&config);
    until_the_helper_asks();
    until_heard(&laptop, "p3");
    assert_helper_kept(&laptop);

    std::fs::write(&config, reachable).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A machine taken out of the config is one no parent can be on, so a helper whose parent might have
/// been there is told that it has closed.
#[test]
fn a_machine_taken_out_of_the_config_no_longer_holds_a_helpers_parent() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let laptop = Daemon::start_detecting();
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    make(
        &mut laptop.connect(),
        pane_request::Create {
            quiet: true,
            ..helper("p2", "p1gone0000", among_helpers("t2", "its parent's helpers"))
        },
    );
    let config = laptop.zeno_config_naming("laptop", &[]);
    let laptop_alone = read(&config);
    name_unreachable(&config, "devenv");
    open_window(&config);
    until("the window to list the helper", || pane("p2").is_some(), || "not yet".to_string());
    until_heard(&laptop, "p3");
    assert_helper_kept(&laptop);

    std::fs::write(&config, laptop_alone).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    until_told_its_parent_closed(&laptop);
}

/// A parent that did close, out of the window's sight, is known to have closed once its machine has
/// brought back everything it still holds.
#[test]
fn a_parent_closed_out_of_sight_is_closed_for_its_helper_once_its_machine_is_restored() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_helper_with_its_parent_on_the_devenv();
    let link = open_window_over_a_link(&machines, machines.laptop.socket_path());
    let Machines { laptop, mut devenv } = machines;
    until_the_helper_is_quiet();

    link.cut(true);
    until_the_helper_asks();
    expect(&mut devenv.connect(), close_request("p1devenv00"), Outcome::Done);
    stop(&mut devenv);
    let hold = restart_holding_the_restore(&mut devenv);
    link.cut(false);
    until_connected("devenv");
    until_heard(&devenv, "p3devenv00");
    assert_helper_kept(&laptop);

    std::fs::remove_file(&hold).expect("the hold can be let go");
    until_told_its_parent_closed(&laptop);
}

/// The parent's agent can be back before the window reaches its machine again.
#[test]
fn a_helper_is_quiet_again_when_its_parents_agent_is_back_before_the_window_is() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_helper_with_its_parent_on_the_devenv();
    let link = open_window_over_a_link(&machines, machines.laptop.socket_path());
    let Machines { laptop, mut devenv } = machines;
    until_the_helper_is_quiet();

    link.cut(true);
    until_the_helper_asks();
    devenv.kill();
    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    link.cut(false);
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// The window can have heard that the parent's agent is back by the time it handles the reconnect
/// that found it gone. Staged by holding up the reconnect where it waits for the laptop: it tells
/// the laptop of another helper's parent, closed while the devenv was away.
#[test]
fn a_helper_is_quiet_again_when_its_parents_agent_comes_back_during_the_reconnect() {
    let _turn = zeno::testing::fresh_session();
    let machines = a_helper_with_its_parent_on_the_devenv();
    let (relay, gate) = machines.laptop.holding_answers_where(tells_a_parent_closed);
    let link = open_window_over_a_link(&machines, relay.socket_path());
    let Machines { laptop, mut devenv } = machines;
    until_the_helper_is_quiet();

    link.cut(true);
    until_the_helper_asks();
    let among = among_helpers("t4", "another parent's helpers");
    make(&mut laptop.connect(), helper("p4", "p1gone0000", among));
    until("the window to list the other helper", || pane("p4").is_some(), || "no p4".to_string());
    devenv.kill();
    devenv.restart();
    until_restored(&devenv);
    link.cut(false);
    until(
        "the window to wait for the laptop while it handles the reconnect",
        || gate.held() > 0,
        || format!("the devenv is {:?}", health_of("devenv")),
    );
    devenv.run_agent("p1devenv00");
    until(
        "the window to hear the parent's agent is back",
        || pane("p1devenv00").is_some_and(|(state, _)| state == "idle"),
        || format!("the parent reads {:?}", pane("p1devenv00")),
    );
    gate.release_all();
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A pane named while its daemon is away is refused for that, and not as a pane that was never
/// named or has closed: the window has let go of what the daemon held and has yet to hear it again.
#[test]
fn a_pane_named_while_its_daemon_is_away_is_refused_for_the_daemon() {
    let _turn = zeno::testing::fresh_session();
    let mut daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    open_window(&daemon.zeno_config());
    until("the window to show p1", || pane("p1").is_some(), || format!("{:?}", read_window()));
    crate::workspace::until_pane_is_saved(&daemon, "p1");

    daemon.kill();
    let _hold = restart_holding_the_restore(&mut daemon);
    until_connected("local");
    until(
        "the window to let go of p1 until the daemon has restored it",
        || pane("p1").is_none(),
        || format!("{:?}", pane("p1")),
    );
    for (verb, said) in refusals_naming("p1") {
        assert!(
            said.contains("local is still bringing panes back and may hold it"),
            "{verb} while the daemon restores: {said}"
        );
    }

    daemon.kill();
    until(
        "the window to lose the daemon",
        || health_of("local") != "connected",
        || health_of("local"),
    );
    for (verb, said) in refusals_naming("p1") {
        assert!(
            said.contains("local is not connected and may hold it") && said.contains("on its own"),
            "{verb} while the daemon is down: {said}"
        );
        assert!(!said.contains("older window") && !said.contains("named none"), "{verb}: {said}");
    }
}

/// With one machine answering and another not, no answer settles where an unknown pane is, so the
/// refusal says both: nothing that answers holds it, and which machine might.
#[test]
fn a_pane_no_answering_machine_holds_may_be_on_the_one_that_is_away() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let config = daemon.zeno_config();
    name_unreachable(&config, "devenv");
    open_window(&config);
    until("the window to show p1", || pane("p1").is_some(), || format!("{:?}", read_window()));

    for (verb, said) in refusals_naming("p2") {
        assert!(said.contains("devenv is not connected and may hold it"), "{verb}: {said}");
    }
}

/// A pane its daemon remembers closing is not waiting on a machine that is away.
#[test]
fn a_closed_pane_is_said_to_have_closed_while_another_machine_is_away() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    let config = daemon.zeno_config();
    name_unreachable(&config, "devenv");
    open_window(&config);
    until("the window to show p2", || pane("p2").is_some(), || format!("{:?}", read_window()));
    expect(&mut daemon.connect(), close_request("p2"), Outcome::Done);
    until("the window to drop p2", || pane("p2").is_none(), || format!("{:?}", pane("p2")));

    for (verb, said) in refusals_naming("p2") {
        assert!(said.contains("p2 has closed"), "{verb}: {said}");
        assert!(said.contains("`zeno pane reopen p2`"), "{verb}: {said}");
        assert!(!said.contains("devenv"), "{verb}: {said}");
    }
}

/// A machine the config names is one the window is on its way to, however it came to be without
/// it. A name in no `[[daemon]]` block is a different mistake, and relaunching mends neither.
#[test]
fn a_machine_not_attached_yet_is_told_apart_from_one_nobody_configured() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let config = daemon.zeno_config();
    // Zeno would start this one itself, and this app was told of no daemon to start, so the attach
    // ends without it.
    let unstarted = read(&config) + "\n[[daemon]]\nid = \"build\"\n";
    std::fs::write(&config, unstarted).expect("the config can be written");
    open_window(&config);
    until("the window to show p1", || pane("p1").is_some(), || format!("{:?}", read_window()));

    let split_onto = |machine: &str| {
        refusal(request::Payload::SplitPane(SplitPane {
            pane_id: "p1".into(),
            side: "right".into(),
            new_pane_daemon_id: machine.into(),
            ..SplitPane::default()
        }))
    };
    until(
        "Zeno to stop trying to attach the machine",
        || !split_onto("build").contains("still being attached"),
        || split_onto("build"),
    );
    let configured = split_onto("build");
    assert!(configured.contains("not attached to that machine yet"), "{configured}");
    let unknown = split_onto("nowhere");
    assert!(unknown.contains("no daemon called nowhere"), "{unknown}");
    for said in [configured, unknown] {
        assert!(!said.contains("relaunched"), "{said}");
    }
}

/// What each kind of request that names a pane is refused with.
fn refusals_naming(pane: &str) -> Vec<(&'static str, String)> {
    let pane_id = pane.to_string();
    [
        (
            "restart",
            request::Payload::RestartAgent(RestartAgent {
                pane_id: pane_id.clone(),
                ..RestartAgent::default()
            }),
        ),
        (
            "read",
            request::Payload::ReadPane(ReadPane {
                pane_id: pane_id.clone(),
                ..ReadPane::default()
            }),
        ),
        (
            "zoom",
            request::Payload::ZoomPane(ZoomPane {
                pane_id: pane_id.clone(),
                ..ZoomPane::default()
            }),
        ),
        (
            "move",
            request::Payload::ArrangePane(ArrangePane {
                pane_id: pane_id.clone(),
                onto_pane_id: "p9".into(),
                ..ArrangePane::default()
            }),
        ),
        (
            "compaction",
            request::Payload::PaneCompaction(PaneCompaction {
                pane_id: pane_id.clone(),
                ..PaneCompaction::default()
            }),
        ),
        (
            "reattach",
            request::Payload::ReattachPane(ReattachPane {
                pane_id: pane_id.clone(),
                ..ReattachPane::default()
            }),
        ),
        (
            "action",
            request::Payload::RunAction(RunAction {
                action: "fixture.echo".into(),
                pane: pane_id.clone(),
                ..RunAction::default()
            }),
        ),
        (
            "split",
            request::Payload::SplitPane(SplitPane {
                pane_id,
                side: "right".into(),
                ..SplitPane::default()
            }),
        ),
    ]
    .into_iter()
    .map(|(verb, asked)| (verb, refusal(asked)))
    .collect()
}

#[track_caller]
fn refusal(payload: request::Payload) -> String {
    match answer(payload).payload {
        Some(response::Payload::Failure(failure)) => failure.reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn tells_a_parent_closed(request: &zeno_daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Pane(PaneRequest { request: Some(pane_request::Request::ParentClosed(_)) }))
    )
}

/// A quiet helper whose parent's agent has left its pane asks for the person, since nothing there
/// hears it, and goes quiet again once an agent is back (MIP-7, section 4; Fencil:
/// helper-notices-to-parent-and-escalation).
#[test]
fn a_quiet_helper_asks_for_the_person_while_its_parent_has_no_agent() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let quiet = pane_request::Create {
        quiet: true,
        ..helper("p2", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut daemon.connect(), quiet);
    daemon.run_agent_at_a_dialog("p2");
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to see the helper blocked, and its parent's agent",
        || pane("p2").is_some_and(|(state, _)| state == "blocked") && pane("p1").is_some(),
        || format!("p2 reads {:?}, asking {:?}", pane("p2"), read_asking()),
    );
    assert!(read_asking().is_empty(), "a quiet helper asked: {:?}", read_asking());

    daemon.type_into("p1", "quit");
    until(
        "the helper to ask for the person once its parent's agent has gone",
        || read_asking().pane_id == "p2",
        || format!("asking {:?}", read_asking()),
    );

    daemon.run_agent("p1");
    until(
        "the helper to go quiet again once an agent is back in its parent's pane",
        || read_asking().is_empty(),
        || format!("asking {:?}", read_asking()),
    );
}

struct Machines {
    laptop: Daemon,
    devenv: Daemon,
}

/// A laptop whose quiet helper, `p2`, is blocked at a dialog, and a devenv where its parent,
/// `p1devenv00`, runs an agent.
fn a_helper_with_its_parent_on_the_devenv() -> Machines {
    // No bridge runs here, and a pane waiting for one would raise a problem of its own.
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let laptop = Daemon::start_detecting();
    let hold = hold_of_a_stop(&laptop);
    let devenv =
        Daemon::start_detecting_with(&[("ZENO_DAEMON_STOP_HOLD", &hold.to_string_lossy())]);
    make(&mut devenv.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
    devenv.run_agent("p1devenv00");
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    let quiet = pane_request::Create {
        quiet: true,
        ..helper("p2", "p1devenv00", among_helpers("t2", "its parent's helpers"))
    };
    make(&mut laptop.connect(), quiet);
    laptop.run_agent_at_a_dialog("p2");
    Machines { laptop, devenv }
}

fn open_window(config: &Path) {
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
}

fn until_the_helper_is_quiet() {
    until(
        "the window to see the parent, and its helper blocked and quiet",
        || {
            pane("p2").is_some_and(|(state, _)| state == "blocked")
                && pane("p1devenv00").is_some()
                && read_asking().is_empty()
        },
        || {
            let parent = pane("p1devenv00");
            format!("p2 reads {:?}, its parent {parent:?}, asking {:?}", pane("p2"), read_asking())
        },
    );
}

fn until_the_helper_asks() {
    until(
        "the helper to ask for the person once its parent cannot be reached",
        || read_asking().pane_id == "p2",
        || format!("asking {:?}", read_asking()),
    );
}

fn until_restored(devenv: &Daemon) {
    until(
        "the devenv to bring back its panes, the parent's among them",
        || {
            let held = snapshot(&mut devenv.connect());
            !held.restoring && held.panes.iter().any(|pane| pane.pane == "p1devenv00")
        },
        || "no pane p1devenv00 yet".to_string(),
    );
}

fn until_connected(daemon: &str) {
    until(
        "the window to reach a machine again",
        || health_of(daemon) == "connected",
        || format!("{daemon} is {:?}", health_of(daemon)),
    );
}

/// Opens a window that reaches the devenv over a link the test can cut, and the laptop at
/// `laptop_socket`.
fn open_window_over_a_link(machines: &Machines, laptop_socket: &Path) -> Link {
    let Machines { laptop, devenv } = machines;
    let cuttable = Arc::new(Cuttable::default());
    let relay = Relay::start(devenv.root(), devenv.socket_path(), cuttable.clone());
    let config = laptop.zeno_config_naming("laptop", &[("devenv", devenv)]);
    let mut text = read(&config);
    for (direct, relayed) in
        [(devenv.socket_path(), relay.socket_path()), (laptop.socket_path(), laptop_socket)]
    {
        text = text.replace(&*direct.to_string_lossy(), &relayed.to_string_lossy());
        assert!(text.contains(&*relayed.to_string_lossy()), "no {}: {text}", relayed.display());
    }
    std::fs::write(&config, text).expect("the config can be written");
    open_window(&config);
    Link { cuttable, _relay: relay }
}

struct Link {
    cuttable: Arc<Cuttable>,
    _relay: Relay,
}

impl Link {
    fn cut(&self, cut: bool) {
        self.cuttable.cut(cut);
    }
}

/// Stops a daemon the way a machine shutting down does.
fn stop(daemon: &mut Daemon) {
    ask_to_stop(daemon);
    daemon.wait_for_exit();
}

fn ask_to_stop(daemon: &Daemon) {
    let stop = session(session_request::Request::Stop(session_request::Stop {}));
    expect(&mut daemon.connect(), stop, Outcome::Done);
}

/// A file that keeps the devenv from finishing a stop while it exists. Beside the laptop, since
/// the devenv is told of it as it starts.
fn hold_of_a_stop(laptop: &Daemon) -> PathBuf {
    laptop.root().join("devenv-stop.hold")
}

/// Starts a daemon again and keeps it from bringing back its panes while the file this answers
/// with exists.
fn restart_holding_the_restore(daemon: &mut Daemon) -> PathBuf {
    let hold = daemon.root().join("restore.hold");
    std::fs::write(&hold, "").expect("the harness root is writable");
    daemon.set_environment("ZENO_DAEMON_RESTORE_HOLD", hold.to_str());
    drop(daemon.restart_restoring());
    hold
}

/// The laptop still holds its helper as one whose parent is open.
#[track_caller]
fn assert_helper_kept(laptop: &Daemon) {
    assert_eq!(
        helper_held(laptop),
        Some((true, false)),
        "the laptop was told its helper's parent has closed, as (quiet, parent closed)"
    );
}

/// Waits for the laptop to be told. It closes such a helper once it has been idle for a while, so
/// one no longer held counts.
fn until_told_its_parent_closed(laptop: &Daemon) {
    until(
        "the laptop to be told its helper's parent has closed",
        || helper_held(laptop) != Some((true, false)),
        || format!("the laptop holds it {:?}", helper_held(laptop)),
    );
}

/// Whether the laptop holds its helper as quiet, and as one whose parent has closed.
fn helper_held(laptop: &Daemon) -> Option<(bool, bool)> {
    let panes = snapshot(&mut laptop.connect()).panes;
    panes.iter().find(|pane| pane.pane == "p2").map(|helper| (helper.quiet, helper.parent_closed))
}

/// Adds a machine nothing answers for: `ssh` to a port of this one's that nothing listens on.
fn name_unreachable(config: &Path, daemon: &str) {
    let unreachable = format!(
        "\n[[daemon]]\nid = {daemon:?}\nhost = \"127.0.0.1\"\n\
         ssh_options = [\"-F\", \"/dev/null\", \"-p\", \"1\"]\n"
    );
    std::fs::write(config, read(config) + &unreachable).expect("the config can be written");
}

fn read(config: &Path) -> String {
    std::fs::read_to_string(config).expect("the harness wrote the config")
}

/// Waits until the window has handled everything `daemon` has told it, by ringing the bell in a
/// new pane there: the window marks the pane on the thread that handles the rest, in order.
pub(crate) fn until_heard(daemon: &Daemon, new_pane: &str) {
    make(&mut daemon.connect(), create(new_pane, in_new_tab(&new_pane.replacen('p', "t", 1))));
    daemon.type_into(new_pane, r"printf '\a'");
    let rang = || read_window().panes.iter().any(|pane| pane.pane_id == new_pane && pane.rang);
    until("the window to hear a new pane's bell", rang, || format!("{new_pane} has not rung"));
}

pub(crate) fn health_of(daemon: &str) -> String {
    machine(daemon).0
}

/// How the window's connection to `daemon` stands, and why.
fn machine(daemon: &str) -> (String, String) {
    let machines = read_window().daemons;
    let found = machines.into_iter().find(|machine| machine.daemon_id == daemon);
    found.map(|machine| (machine.state, machine.detail)).unwrap_or_default()
}

/// What the window says `pane` is doing, and what it read before its daemon stopped answering.
fn pane(pane: &str) -> Option<(String, String)> {
    read_window()
        .panes
        .into_iter()
        .find(|agent| agent.pane_id == pane)
        .map(|agent| (agent.state, agent.last_state))
}

trait Asked {
    fn is_empty(&self) -> bool;
}

impl Asked for zeno::proto::Asking {
    fn is_empty(&self) -> bool {
        self.pane_id.is_empty() && self.group.is_empty()
    }
}

fn read_asking() -> zeno::proto::Asking {
    match answer(request::Payload::ReadAsking(ReadAsking {})).payload {
        Some(response::Payload::Asking(asking)) => asking,
        other => panic!("the core answered a ReadAsking with {other:?}"),
    }
}

fn read_window() -> zeno::proto::Window {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
