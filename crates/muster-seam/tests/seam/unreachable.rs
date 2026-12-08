//! A pane whose daemon stops answering reads `unreachable`, against a real daemon.
//!
//! A devenv rebooted, and for two days the window listed its agents as `idle`, `done` and
//! blocked on the person, because each pane kept what its daemon last said and only the
//! machine's line said otherwise (kan a_2cJ6cgiLw). What the daemon last said is kept, beside
//! the state rather than as it, so that nothing reading a state takes the pane for a live one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::respawn::Cuttable;
use muster::proto::{
    OpenWindow, ReadAsking, ReadWindow, ReloadConfig, Request, Response, Startup, request, response,
};
use muster_daemon_proto::request::Service;
use muster_daemon_proto::{Outcome, PaneRequest, pane_request, session_request};
use muster_harness::requests::{
    among_helpers, close_request, create, expect, helper, in_new_tab, make, session, snapshot,
};
use muster_harness::{Daemon, Relay, until};
use prost::Message;

#[test]
fn a_pane_on_a_daemon_that_stops_answering_reads_unreachable_until_it_answers() {
    let _turn = muster::testing::fresh_session();
    // No bridge runs here, and a pane waiting for one would raise a problem of its own.
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let mut daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent_at_a_dialog("p1");
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to see p1's agent blocked and asking",
        || pane("p1").is_some_and(|(state, _)| state == "blocked") && !read_asking().is_empty(),
        || format!("p1 reads {:?}, asking {:?}", pane("p1"), read_asking()),
    );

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

/// A quiet helper whose maker's machine stops answering asks for the person, who is the only one
/// left who can act, and goes quiet again once the maker can be reached (MIP-7, section 4).
#[test]
fn a_quiet_helper_asks_for_the_person_while_its_maker_cannot_be_reached() {
    let _turn = muster::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_maker_on_the_devenv();
    open_window(&laptop.muster_config_naming("laptop", &[("devenv", &devenv)]));
    until(
        "the window to see the helper blocked, and its maker",
        || pane("p2").is_some_and(|(state, _)| state == "blocked") && pane("p1devenv00").is_some(),
        || format!("p2 reads {:?}, asking {:?}", pane("p2"), read_asking()),
    );
    assert!(read_asking().is_empty(), "a quiet helper asked: {:?}", read_asking());

    devenv.kill();
    until_the_helper_asks();

    // A restart ends the maker's agent, and a maker with no agent hears nothing either.
    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A maker's machine that shuts down closes every pane it holds and brings them back when it
/// starts again, so its helper on another machine is not told that the maker has closed. One told
/// so asks for the person for good, and its daemon closes it once it is idle.
#[test]
fn a_makers_machine_shutting_down_does_not_close_the_maker_for_its_helper() {
    let _turn = muster::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_maker_on_the_devenv();
    open_window(&laptop.muster_config_naming("laptop", &[("devenv", &devenv)]));
    until_the_helper_is_quiet();

    stop(&mut devenv);
    // Which it does once the window has handled the maker's pane closing, and so once the window
    // would have told the laptop.
    until_the_helper_asks();
    assert_helper_kept(&laptop);

    devenv.restart();
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A maker's machine that has come back answers before it has brought its panes back, and a
/// window that reaches it in between is not told of the maker. It is on its way, not closed.
#[test]
fn a_maker_still_being_restored_is_not_closed_for_its_helper() {
    let _turn = muster::testing::fresh_session();
    let Machines { laptop, mut devenv } = a_helper_with_its_maker_on_the_devenv();
    open_window(&laptop.muster_config_naming("laptop", &[("devenv", &devenv)]));
    until_the_helper_is_quiet();

    devenv.kill();
    until_the_helper_asks();
    let hold = restart_holding_the_restore(&mut devenv);
    until_connected("devenv");
    until_heard(&devenv, "p3devenv00");
    assert!(pane("p1devenv00").is_none(), "the maker was restored while the restore was held");
    assert_helper_kept(&laptop);
    assert_eq!(read_asking().pane_id, "p2", "quiet with its maker not back yet");

    std::fs::remove_file(&hold).expect("the hold can be let go");
    until_restored(&devenv);
    devenv.run_agent("p1devenv00");
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A machine answers until it has finished shutting down, with its panes already closed, and a
/// window that reaches it then is not told of the maker either.
#[test]
fn a_window_reaching_a_machine_that_is_shutting_down_does_not_close_its_makers() {
    let _turn = muster::testing::fresh_session();
    let machines = a_helper_with_its_maker_on_the_devenv();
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

/// A window that opens before it has reached a machine cannot say that machine's makers have
/// closed, nor that they hear their helpers, so a quiet helper asks for the person.
#[test]
fn a_machine_not_yet_reached_may_hold_a_helpers_maker() {
    let _turn = muster::testing::fresh_session();
    let Machines { laptop, devenv } = a_helper_with_its_maker_on_the_devenv();
    let reachable = read(&laptop.muster_config_naming("laptop", &[("devenv", &devenv)]));
    let config = laptop.muster_config_naming("laptop", &[]);
    name_unreachable(&config, "devenv");
    open_window(&config);
    until_the_helper_asks();
    until_heard(&laptop, "p3");
    assert_helper_kept(&laptop);

    std::fs::write(&config, reachable).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig {})));
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

/// A machine taken out of the config is one no maker can be on, so a helper whose maker might have
/// been there is told that it has closed.
#[test]
fn a_machine_taken_out_of_the_config_no_longer_holds_a_helpers_maker() {
    let _turn = muster::testing::fresh_session();
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let laptop = Daemon::start_detecting();
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    make(
        &mut laptop.connect(),
        pane_request::Create {
            quiet: true,
            ..helper("p2", "p1gone0000", among_helpers("t2", "its maker's helpers"))
        },
    );
    let config = laptop.muster_config_naming("laptop", &[]);
    let laptop_alone = read(&config);
    name_unreachable(&config, "devenv");
    open_window(&config);
    until("the window to list the helper", || pane("p2").is_some(), || "not yet".to_string());
    until_heard(&laptop, "p3");
    assert_helper_kept(&laptop);

    std::fs::write(&config, laptop_alone).expect("the config can be written");
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig {})));
    until_told_its_maker_closed(&laptop);
}

/// A maker that did close, out of the window's sight, is known to have closed once its machine has
/// brought back everything it still holds.
#[test]
fn a_maker_closed_out_of_sight_is_closed_for_its_helper_once_its_machine_is_restored() {
    let _turn = muster::testing::fresh_session();
    let machines = a_helper_with_its_maker_on_the_devenv();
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
    until_told_its_maker_closed(&laptop);
}

/// The maker's agent can be back before the window reaches its machine again.
#[test]
fn a_helper_is_quiet_again_when_its_makers_agent_is_back_before_the_window_is() {
    let _turn = muster::testing::fresh_session();
    let machines = a_helper_with_its_maker_on_the_devenv();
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

/// The window can have heard that the maker's agent is back by the time it handles the reconnect
/// that found it gone. Staged by holding up the reconnect where it waits for the laptop: it tells
/// the laptop of another helper's maker, closed while the devenv was away.
#[test]
fn a_helper_is_quiet_again_when_its_makers_agent_comes_back_during_the_reconnect() {
    let _turn = muster::testing::fresh_session();
    let machines = a_helper_with_its_maker_on_the_devenv();
    let (relay, gate) = machines.laptop.holding_answers_where(tells_a_maker_closed);
    let link = open_window_over_a_link(&machines, relay.socket_path());
    let Machines { laptop, mut devenv } = machines;
    until_the_helper_is_quiet();

    link.cut(true);
    until_the_helper_asks();
    let among = among_helpers("t4", "another maker's helpers");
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
        "the window to hear the maker's agent is back",
        || pane("p1devenv00").is_some_and(|(state, _)| state == "idle"),
        || format!("the maker reads {:?}", pane("p1devenv00")),
    );
    gate.release_all();
    until_the_helper_is_quiet();
    assert_helper_kept(&laptop);
}

fn tells_a_maker_closed(request: &muster_daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Pane(PaneRequest { request: Some(pane_request::Request::MakerClosed(_)) }))
    )
}

/// A quiet helper whose maker's agent has left its pane asks for the person, since nothing there
/// hears it, and goes quiet again once an agent is back (MIP-7, section 4).
#[test]
fn a_quiet_helper_asks_for_the_person_while_its_maker_has_no_agent() {
    let _turn = muster::testing::fresh_session();
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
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
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to see the helper blocked, and its maker's agent",
        || pane("p2").is_some_and(|(state, _)| state == "blocked") && pane("p1").is_some(),
        || format!("p2 reads {:?}, asking {:?}", pane("p2"), read_asking()),
    );
    assert!(read_asking().is_empty(), "a quiet helper asked: {:?}", read_asking());

    daemon.type_into("p1", "quit");
    until(
        "the helper to ask for the person once its maker's agent has gone",
        || read_asking().pane_id == "p2",
        || format!("asking {:?}", read_asking()),
    );

    daemon.run_agent("p1");
    until(
        "the helper to go quiet again once an agent is back in its maker's pane",
        || read_asking().is_empty(),
        || format!("asking {:?}", read_asking()),
    );
}

struct Machines {
    laptop: Daemon,
    devenv: Daemon,
}

/// A laptop whose quiet helper, `p2`, is blocked at a dialog, and a devenv where its maker,
/// `p1devenv00`, runs an agent.
fn a_helper_with_its_maker_on_the_devenv() -> Machines {
    // No bridge runs here, and a pane waiting for one would raise a problem of its own.
    muster::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let laptop = Daemon::start_detecting();
    let hold = hold_of_a_stop(&laptop);
    let devenv =
        Daemon::start_detecting_with(&[("MUSTER_DAEMON_STOP_HOLD", &hold.to_string_lossy())]);
    make(&mut devenv.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
    devenv.run_agent("p1devenv00");
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    let quiet = pane_request::Create {
        quiet: true,
        ..helper("p2", "p1devenv00", among_helpers("t2", "its maker's helpers"))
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
        "the window to see the maker, and its helper blocked and quiet",
        || {
            pane("p2").is_some_and(|(state, _)| state == "blocked")
                && pane("p1devenv00").is_some()
                && read_asking().is_empty()
        },
        || {
            let maker = pane("p1devenv00");
            format!("p2 reads {:?}, its maker {maker:?}, asking {:?}", pane("p2"), read_asking())
        },
    );
}

fn until_the_helper_asks() {
    until(
        "the helper to ask for the person once its maker cannot be reached",
        || read_asking().pane_id == "p2",
        || format!("asking {:?}", read_asking()),
    );
}

fn until_restored(devenv: &Daemon) {
    until(
        "the devenv to bring back its panes, the maker's among them",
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
    let config = laptop.muster_config_naming("laptop", &[("devenv", devenv)]);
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
    daemon.set_environment("MUSTER_DAEMON_RESTORE_HOLD", hold.to_str());
    drop(daemon.restart_restoring());
    hold
}

/// The laptop still holds its helper as one whose maker is open.
#[track_caller]
fn assert_helper_kept(laptop: &Daemon) {
    assert_eq!(
        helper_held(laptop),
        Some((true, false)),
        "the laptop was told its helper's maker has closed, as (quiet, maker closed)"
    );
}

/// Waits for the laptop to be told. It closes such a helper once it has been idle for a while, so
/// one no longer held counts.
fn until_told_its_maker_closed(laptop: &Daemon) {
    until(
        "the laptop to be told its helper's maker has closed",
        || helper_held(laptop) != Some((true, false)),
        || format!("the laptop holds it {:?}", helper_held(laptop)),
    );
}

/// Whether the laptop holds its helper as quiet, and as one whose maker has closed.
fn helper_held(laptop: &Daemon) -> Option<(bool, bool)> {
    let panes = snapshot(&mut laptop.connect()).panes;
    panes.iter().find(|pane| pane.pane == "p2").map(|helper| (helper.quiet, helper.maker_closed))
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
fn until_heard(daemon: &Daemon, new_pane: &str) {
    make(&mut daemon.connect(), create(new_pane, in_new_tab(&new_pane.replacen('p', "t", 1))));
    daemon.type_into(new_pane, r"printf '\a'");
    let rang = || read_window().panes.iter().any(|pane| pane.pane_id == new_pane && pane.rang);
    until("the window to hear a new pane's bell", rang, || format!("{new_pane} has not rung"));
}

fn health_of(daemon: &str) -> String {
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

impl Asked for muster::proto::Asking {
    fn is_empty(&self) -> bool {
        self.pane_id.is_empty() && self.group.is_empty()
    }
}

fn read_asking() -> muster::proto::Asking {
    match answer(request::Payload::ReadAsking(ReadAsking {})).payload {
        Some(response::Payload::Asking(asking)) => asking,
        other => panic!("the core answered a ReadAsking with {other:?}"),
    }
}

fn read_window() -> muster::proto::Window {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = muster::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn assert_ok(response: &Response) {
    match &response.payload {
        Some(
            response::Payload::Ok(_) | response::Payload::Made(_) | response::Payload::Opened(_),
        ) => {}
        other => panic!("expected the core to accept this, and it answered {other:?}"),
    }
}
