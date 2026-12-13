//! Timing the connection to a far machine that takes a tenth of a second to echo a line.

use std::time::{Duration, Instant};

use muster_ssh::RoundTrips;

use crate::fake;

#[test]
fn round_trips_time_the_echo_and_not_what_a_login_script_prints() {
    let scratch = fake::Scratch::new();
    let tunnel = fake::open(fake::forward(scratch.path()));
    let remote = tunnel.remote().only_master();
    let timed = remote.round_trips(Duration::from_mins(1)).expect("every line comes back");
    assert_eq!(timed.count, RoundTrips::TAKEN);
    assert!(timed.median >= Duration::from_millis(100), "the greeting was timed: {timed:?}");
    assert!(timed.worst >= timed.median, "{timed:?}");
}

#[test]
fn a_far_machine_that_echoes_nothing_is_given_up_on() {
    let scratch = fake::Scratch::new();
    let tunnel = fake::open(fake::forward(scratch.path()));
    fake::mute_echoes(tunnel.control_path());
    let began = Instant::now();
    let why = tunnel.remote().only_master().round_trips(Duration::from_millis(300)).unwrap_err();
    assert!(why.contains("in time"), "{why}");
    assert!(began.elapsed() < Duration::from_secs(30), "took {:?}", began.elapsed());
}

#[test]
fn the_worst_round_trip_is_told_apart_from_the_median() {
    let ms = |each: &[u64]| each.iter().copied().map(Duration::from_millis).collect::<Vec<_>>();
    let timed = RoundTrips::of(ms(&[20, 900, 21, 19, 22])).expect("five were taken");
    assert_eq!(
        (timed.median, timed.worst),
        (Duration::from_millis(21), Duration::from_millis(900))
    );
    assert_eq!(RoundTrips::of(Vec::new()), None);
}
