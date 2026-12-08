//! The fake agent is detected, and does what it is told.

use muster_daemon_proto as proto;
use muster_harness::requests::{create, in_new_tab, make, until_text};
use muster_harness::{Daemon, until_some};

#[test]
fn a_pane_running_the_fake_agent_takes_the_state_it_is_told() {
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    daemon.set_agent_state("p1", proto::AgentState::Blocked);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
}

#[test]
fn a_held_daemons_agent_takes_the_state_it_is_told_in_no_time() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    daemon.set_agent_state("p1", proto::AgentState::Blocked);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    daemon.run_agent_at_a_dialog("p2");
}

/// Waits until the fake agent has read `line`, whatever it read before.
fn until_heard(daemon: &Daemon, line: &str) {
    let heard = daemon.root().join("home/fake-agent-heard");
    until_some(&format!("the fake agent to read {line:?}"), || {
        let heard = std::fs::read_to_string(&heard).unwrap_or_default();
        heard.lines().any(|read| read == line).then_some(())
    });
}

#[test]
fn a_deaf_agent_reads_what_it_was_typed_once_it_is_told_to_hear() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.type_into("p1", "deaf 600");
    until_text(&mut control, "p1", "tick 1");
    daemon.type_into("p1", "are you there");
    // A signal that asks for something else is acted on meanwhile.
    daemon.block_agent_unasked();
    daemon.hear_again_unasked();
    until_heard(&daemon, "are you there");
}

#[test]
fn an_agent_paints_what_it_is_told_of_its_prompt_hooks() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.type_into("p1", "prompts-blocked");
    until_text(&mut control, "p1", "tick 1");
    until_text(&mut control, "p1", "PROBE-STATE:IDLE");
}
