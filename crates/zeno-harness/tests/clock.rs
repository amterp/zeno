//! A daemon whose clock its test holds: it waits as long as the test says, and an advance has
//! done everything it leads to by the time it returns.

use std::time::Duration;

use proto::msg_answer::{Answer, entry};
use proto::msg_request::{self, Request as Asked};
use proto::request::Service;
use zeno_daemon_proto as proto;
use zeno_harness::requests::{beside, create, expect, in_new_tab, make, pane, session, until_text};
use zeno_harness::{Control, Daemon, Input, PATIENCE};

/// How long the daemon waits, after input to a pane, before it rings the agent there.
const QUIET: Duration = Duration::from_secs(3);

/// How long a message waits unread before whoever posted it is told (`plugins/stalls`).
const STALLED: Duration = Duration::from_mins(2);

/// How long what is typed into a program goes unread before the program has stopped reading.
const STUCK_AFTER: Duration = Duration::from_secs(5);

const SECOND: Duration = Duration::from_secs(1);
const MILLISECOND: Duration = Duration::from_millis(1);

/// A held daemon with the fake agent idle in each of `panes`.
fn with_agents(panes: &[&str]) -> Daemon {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    for (index, pane) in panes.iter().enumerate() {
        let placement = match index.checked_sub(1) {
            Some(before) => beside(panes[before], proto::Side::Right),
            None => in_new_tab("t1"),
        };
        make(&mut control, create(pane, placement));
        daemon.run_agent(pane);
    }
    daemon
}

/// Types a line into the agent in `pane`, and waits until it has painted what it made of it.
/// `lines` is how many it has now been typed.
fn type_line(daemon: &Daemon, pane: &str, lines: usize) {
    daemon.type_into(pane, "a person typing");
    until_text(&mut daemon.connect(), pane, &format!("tick {lines}"));
}

fn by_name(name: &str) -> msg_request::Caller {
    msg_request::Caller { as_name: Some(name.to_string()), ..Default::default() }
}

fn in_pane(pane: &str) -> msg_request::Caller {
    msg_request::Caller { pane: Some(pane.to_string()), ..Default::default() }
}

fn ask(control: &mut Control, caller: msg_request::Caller, asked: Asked) -> Answer {
    let request = proto::MsgRequest { caller: Some(caller), request: Some(asked) };
    let answer = expect(control, Service::Msg(request), proto::Outcome::Done).answer;
    match answer.detail {
        Some(proto::answer::Detail::Msg(proto::MsgAnswer { answer: Some(answer), .. })) => answer,
        other => panic!("a message request was answered with {other:?}"),
    }
}

fn post(control: &mut Control, from: msg_request::Caller, to: &str) {
    let post = msg_request::Post {
        body: "a brief".to_string(),
        to: vec![to.to_string()],
        ..Default::default()
    };
    ask(control, from, Asked::Post(post));
}

/// What `caller` has not read, as when each was posted and by whom, which reading marks read.
fn read(control: &mut Control, caller: msg_request::Caller) -> Vec<(u64, String)> {
    match ask(control, caller, Asked::Read(msg_request::Read::default())) {
        Answer::Entries(entries) => entries
            .groups
            .into_iter()
            .flat_map(|group| group.entries)
            .filter_map(|entry| match entry.what {
                Some(entry::What::Post(message)) => Some((entry.at_ms, message.author)),
                _ => None,
            })
            .collect(),
        other => panic!("a read was answered with {other:?}"),
    }
}

/// A connection that follows the daemon's log.
fn following(daemon: &Daemon) -> Control {
    let mut log = daemon.connect();
    let follow = proto::session_request::FollowLog { after: None };
    let follow = session(proto::session_request::Request::FollowLog(follow));
    expect(&mut log, follow, proto::Outcome::Done);
    log
}

/// How many times the agent in `pane` has been rung by the log's line numbered `last`.
fn rung(log: &mut Control, last: u64, pane: &str) -> usize {
    let pane = format!(r#""pane":"{pane}""#);
    log.count_logged(last, &[r#""event":"msg.rang""#, &pane])
}

#[test]
fn an_agent_is_rung_when_its_quiet_is_over_and_not_a_millisecond_before() {
    let daemon = with_agents(&["p1"]);
    let mut log = following(&daemon);
    type_line(&daemon, "p1", 1);
    post(&mut daemon.connect(), by_name("integrator"), "p1");

    let almost = daemon.advance(QUIET.saturating_sub(MILLISECOND));
    assert_eq!(rung(&mut log, almost, "p1"), 0);
    let quiet = daemon.advance(MILLISECOND);
    assert_eq!(rung(&mut log, quiet, "p1"), 1);
}

/// A daemon has one clock: time passed for one agent has passed for every other.
#[test]
fn time_passed_for_one_agent_has_passed_for_every_other() {
    let daemon = with_agents(&["p1", "p2"]);
    let mut log = following(&daemon);
    let mut control = daemon.connect();
    type_line(&daemon, "p1", 1);
    post(&mut control, by_name("integrator"), "p1");
    daemon.advance(QUIET.saturating_sub(SECOND));
    type_line(&daemon, "p2", 1);
    post(&mut control, by_name("integrator"), "p2");

    let first = daemon.advance(SECOND);
    assert_eq!((rung(&mut log, first, "p1"), rung(&mut log, first, "p2")), (1, 0));
    let second = daemon.advance(QUIET.saturating_sub(SECOND));
    assert_eq!(rung(&mut log, second, "p2"), 1, "the second that p1 waited out was p2's too");
}

/// The longest way one of the daemon's waits has to go: a plugin's timer, the verb it calls, the
/// post that makes, the agent the post rings, and the keys that rings it with.
#[test]
fn everything_an_advance_leads_to_is_done_when_it_returns() {
    let daemon = with_agents(&["p1", "p2"]);
    let mut log = following(&daemon);
    let mut control = daemon.connect();
    for round in 1..=10 {
        post(&mut control, in_pane("p2"), "p1");
        let quiet = daemon.advance(QUIET);
        assert_eq!(rung(&mut log, quiet, "p1"), round, "the agent posted to, the {round}th time");
        assert_eq!(rung(&mut log, quiet, "p2"), round - 1);
        // The PTY write has finished. The agent can still repaint on its own time.
        until_text(&mut control, "p1", &format!("tick {round}"));

        let stalled = daemon.advance(STALLED);
        let told = log.count_logged(stalled, &[r#""event":"plugin.stalls.told""#]);
        assert_eq!(told, round, "whoever posted is told, the {round}th time");
        assert_eq!(rung(&mut log, stalled, "p2"), round, "and rung for it, the {round}th time");
        until_text(&mut control, "p2", &format!("tick {round}"));

        read(&mut control, in_pane("p1"));
        read(&mut control, in_pane("p2"));
    }
}

/// When the daemon says it is, by what it dates a message.
fn date(daemon: &Daemon) -> u64 {
    let mut control = daemon.connect();
    ask(&mut control, by_name("other"), Asked::Join(msg_request::Join::default()));
    post(&mut control, by_name("one"), "other");
    read(&mut control, by_name("other")).pop().expect("the message").0
}

#[test]
fn a_held_clock_goes_on_through_a_restart_and_a_handoff() {
    let hour = Duration::from_hours(1);
    let mut daemon = Daemon::start_held();
    let began = date(&daemon);
    daemon.advance(hour);
    let advanced = date(&daemon);
    assert_eq!(advanced, began + 3_600_000);

    daemon.kill();
    daemon.restart();
    assert_eq!(date(&daemon), advanced, "a restarted daemon");
    daemon.advance(hour);
    assert_eq!(date(&daemon), advanced + 3_600_000);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(date(&daemon), advanced + 3_600_000, "a daemon that took over");
    daemon.advance(hour);
    assert_eq!(date(&daemon), advanced + 7_200_000);
}

/// What a program leaves unread is looked at once a second by the machine's clock, however far an
/// advance moves the daemon's.
#[test]
fn a_program_that_stops_reading_is_noticed_by_the_advance_that_reaches_it() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let reads_once = proto::pane_request::Create {
        command: Some("sh -c 'echo ready; read line; echo \"took $line\"; sleep 600'".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, reads_once);
    until_text(&mut control, "p1", "ready");
    let mut log = following(&daemon);
    daemon.type_into("p1", "one");
    until_text(&mut control, "p1", "took one");
    daemon.settle();
    // Typed a key at a time, so that the Return is still to come when the clock is moved.
    let two = proto::pane_request::Send {
        pane: "p1".to_string(),
        keys: ["t", "w", "o"].map(String::from).to_vec(),
        enter: true,
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Send(two)), proto::Outcome::Done);

    let stopped = [r#""event":"daemon.pane.unread_input""#];
    let almost = daemon.advance(STUCK_AFTER.saturating_sub(MILLISECOND));
    assert_eq!(log.count_logged(almost, &stopped), 0);
    let stuck = daemon.advance(MILLISECOND);
    assert_eq!(log.count_logged(stuck, &stopped), 1);
}

/// Nothing the daemon still has to write is waited for once the program it is for stops taking it.
#[test]
fn an_advance_does_not_wait_for_a_program_that_reads_nothing() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let silent = proto::pane_request::Create {
        command: Some("sh -c 'stty raw -echo; printf ready; sleep 600'".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, silent);
    until_text(&mut control, "p1", "ready");
    let mut log = following(&daemon);
    let mut input = Input::connect(daemon.socket_path());
    let text = proto::input_event::Send { text: "x".repeat(1000), ..Default::default() };
    for _ in 0..2000 {
        input.send("p1", proto::input_event::Input::Send(text.clone()));
    }
    let dropped = r#""event":"daemon.input.dropped""#;
    let logged = log.logged_until(dropped, PATIENCE);
    assert!(logged.iter().any(|line| line.line.contains(dropped)), "its queue never filled");
    daemon.advance(SECOND);
}

/// Nor for what a handoff has stopped until it is over.
#[test]
fn an_advance_does_not_wait_for_a_handoff_to_end() {
    let pause = [("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")];
    let mut daemon = Daemon::start_held_with(&pause);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let began = date(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    daemon.advance(SECOND);
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(date(&daemon), began + 1000, "the daemon that took over was moved on too");
}

/// Nothing is settled by a daemon that is not there, and a test reading its log that far would find
/// that nothing had happened.
#[test]
#[should_panic(expected = "it had not finished starting, or had exited")]
fn an_advance_fails_once_the_daemon_has_exited() {
    let mut daemon = Daemon::start_held();
    daemon.kill();
    daemon.advance(SECOND);
}

/// Nor does a log read from partway through show that something is not in it.
#[test]
#[should_panic(expected = "the log was read from line 2")]
fn a_count_fails_on_a_log_that_is_missing_its_first_lines() {
    let daemon = Daemon::start_held();
    let mut log = daemon.connect();
    let follow = proto::session_request::FollowLog { after: Some(1) };
    let follow = session(proto::session_request::Request::FollowLog(follow));
    expect(&mut log, follow, proto::Outcome::Done);
    let last = daemon.settle();
    log.count_logged(last, &["daemon.started"]);
}
