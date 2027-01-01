//! The second connection a machine gets for files and command output: when it is opened, shared
//! and closed, and what is used where there cannot be one.

use std::path::Path;
use std::time::{Duration, Instant};

use zeno_ssh::TrafficConnection;

use crate::fake::{Scratch, count, forward, open, until};

const LONG: Duration = Duration::from_mins(10);

fn traffic(directory: &Path, idle_after: Duration, login_within: Duration) -> TrafficConnection {
    TrafficConnection::timed(
        "devenv".into(),
        Vec::new(),
        directory.join("m.t").to_string_lossy().into_owned(),
        idle_after,
        login_within,
    )
}

/// The control sockets of the connections begun, in order, found by what the stand-in keeps
/// beside each.
fn controls(directory: &Path) -> Vec<String> {
    let mut numbers: Vec<u64> = std::fs::read_dir(directory)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().into_string().unwrap();
            name.strip_prefix("m.t")?.strip_suffix(".ctl.d")?.parse().ok()
        })
        .collect();
    numbers.sort_unstable();
    let path = |number| directory.join(format!("m.t{number}.ctl")).to_string_lossy().into_owned();
    numbers.into_iter().map(path).collect()
}

fn opened(directory: &Path) -> usize {
    controls(directory).iter().map(|control| count(control, "master")).sum()
}

#[test]
fn everybody_shares_one_connection_and_it_closes_once_unused() {
    let scratch = Scratch::new();
    let panes = open(forward(scratch.path())).remote();
    let traffic = traffic(scratch.path(), Duration::from_millis(300), LONG);
    assert_eq!(opened(scratch.path()), 0, "nothing is opened before it is needed");

    let leases: Vec<_> = std::thread::scope(|scope| {
        let asking: Vec<_> = (0..4).map(|_| scope.spawn(|| traffic.lease(&panes))).collect();
        asking.into_iter().map(|asked| asked.join().unwrap()).collect()
    });
    assert!(leases.iter().all(|lease| !lease.shares_with_panes()));
    assert_eq!(opened(scratch.path()), 1, "four users at once made one connection");

    let first = controls(scratch.path()).remove(0);
    std::thread::sleep(Duration::from_millis(700));
    assert!(leases[0].remote().master_answers(), "it stays while somebody uses it");
    drop(leases);
    until("the unused connection to close", &first, || !Path::new(&first).exists());

    assert!(!traffic.lease(&panes).shares_with_panes());
    assert_eq!(opened(scratch.path()), 2, "the next user opens another");
}

#[test]
fn a_machine_that_refuses_a_second_login_is_asked_once_for_each_connection_of_its_panes() {
    let scratch = Scratch::new();
    let refusing = scratch.path().join("refuse_traffic");
    std::fs::write(&refusing, "").unwrap();
    let tunnel = open(forward(scratch.path()));
    let panes = tunnel.remote();
    let traffic = traffic(scratch.path(), LONG, LONG);

    for _ in 0..3 {
        let lease = traffic.lease(&panes);
        assert!(lease.shares_with_panes());
        assert!(lease.remote().master_answers(), "it is on the panes' own connection");
    }
    assert_eq!(opened(scratch.path()), 1);

    std::fs::remove_file(&refusing).unwrap();
    std::fs::remove_file(tunnel.control_path()).unwrap();
    std::fs::write(tunnel.control_path(), "").unwrap();
    assert!(!traffic.lease(&panes).shares_with_panes());
}

#[test]
fn a_login_that_waits_for_somebody_is_given_up_on() {
    let scratch = Scratch::new();
    std::fs::write(scratch.path().join("mute_traffic"), "").unwrap();
    let panes = open(forward(scratch.path())).remote();
    let traffic = traffic(scratch.path(), LONG, Duration::from_millis(300));
    let began = Instant::now();
    assert!(traffic.lease(&panes).shares_with_panes());
    assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
    assert!(!Path::new(&controls(scratch.path())[0]).exists(), "the login was ended");
}

#[test]
fn a_login_given_up_on_leaves_the_connection_of_the_link_made_since() {
    let scratch = Scratch::new();
    let mute = scratch.path().join("mute_traffic");
    std::fs::write(&mute, "").unwrap();
    let panes = open(forward(scratch.path())).remote();
    let old = traffic(scratch.path(), LONG, Duration::from_secs(2));
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| old.lease(&panes));
        until("the first login to wait", "", || scratch.path().join("muted").exists());
        std::fs::remove_file(&mute).unwrap();
        let since = traffic(scratch.path(), LONG, LONG);
        let lease = since.lease(&panes);
        assert!(!lease.shares_with_panes());
        assert!(waiting.join().unwrap().shares_with_panes());
        assert!(lease.remote().master_answers());
    });
}

#[test]
fn work_begun_before_the_panes_reconnected_keeps_its_connection_and_new_work_gets_another() {
    let scratch = Scratch::new();
    let tunnel = open(forward(scratch.path()));
    let panes = tunnel.remote();
    let traffic = traffic(scratch.path(), LONG, LONG);
    let before = traffic.lease(&panes);
    std::fs::remove_file(tunnel.control_path()).unwrap();
    std::fs::write(tunnel.control_path(), "").unwrap();

    let after = traffic.lease(&panes);
    assert_eq!(opened(scratch.path()), 2);
    assert!(before.remote().master_answers() && after.remote().master_answers());
    drop(before);
    let first = controls(scratch.path()).remove(0);
    assert!(!Path::new(&first).exists(), "the replaced connection ends with its last user");
    assert!(after.remote().master_answers());
}

#[test]
fn closing_ends_the_connection_under_whoever_has_it() {
    let scratch = Scratch::new();
    let panes = open(forward(scratch.path())).remote();
    let traffic = traffic(scratch.path(), LONG, LONG);
    let lease = traffic.lease(&panes);
    traffic.close();
    assert!(!lease.remote().master_answers());
    assert!(traffic.lease(&panes).shares_with_panes());
}
