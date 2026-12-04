//! A lost answer, staged in front of a real daemon.

use std::time::{Duration, Instant};

use crate::support::*;
use muster_harness::Control;
use proto::request::Service;

fn is_create(request: &proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Pane(proto::PaneRequest {
            request: Some(proto::pane_request::Request::Create(_))
        }))
    )
}

#[test]
fn a_withheld_answer_never_arrives_while_the_work_and_its_events_do() {
    let daemon = daemon();
    let relay = daemon.withholding_answers_where(is_create);
    let mut relayed = Control::connect(relay.socket_path());
    expect(&mut relayed, subscribe_request(), proto::Outcome::Done);

    relayed.send(create_request(create("p1", in_new_tab("t1"))));
    assert_eq!(
        names(&[relayed.next_event(), relayed.next_event()]),
        ["pane_opened:p1", "tab_opened:t1"]
    );
    // Broadcast another pane update before asking on the same connection. The snapshot will
    // arrive after any create answer, which Control::ask would reject by request id.
    let mut direct = daemon.connect();
    expect(&mut direct, pane_color("p1", Some("#12ab34")), proto::Outcome::Done);
    let held = snapshot(&mut relayed);
    assert_eq!(held.panes.len(), 1);
    assert_eq!(held.panes[0].pane, "p1");
}

#[test]
fn a_delayed_answer_arrives_late() {
    let daemon = daemon();
    let delay = Duration::from_millis(300);
    let relay = daemon.delaying_answers_where(is_create, delay);
    let mut relayed = Control::connect(relay.socket_path());
    let asked_at = Instant::now();
    make(&mut relayed, create("p1", in_new_tab("t1")));
    assert!(asked_at.elapsed() >= delay, "answered after {:?}", asked_at.elapsed());
}
