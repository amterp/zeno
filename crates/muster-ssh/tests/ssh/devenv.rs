//! A real ssh master to a real machine, doing the three things this crate offers.
//!
//! Out of the default gate, and marked `#[ignore]` to keep it there: this needs the devenv
//! container, which a contributor's machine cannot be assumed to have running
//! (`docs/testing.md`, tiered by what a tier can reach). `./dev --ssh` brings the container up
//! and runs it, and fails if it discovers none - an ignored test that nobody notices is the
//! silently-skipped suite in a different costume.
//!
//! Nothing here needs a daemon, which is the point: this crate is a child process, a path, and
//! the promise that the path keeps working. What a daemon does once it is over there belongs to
//! `muster-daemon-client`'s own devenv test.
//!
//! These write only under `/tmp` on the far machine, so they can run beside that one.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use muster_ssh::{Forward, Reverse, Tunnel, WindowForward};
#[cfg(target_os = "macos")]
use muster_ssh::{Routes, SystemRoutes};

/// Where the container is, and how to reach it.
///
/// Read from the environment rather than hardcoded, because `./dev --ssh` owns the container
/// and knows the key it generated. A test that reconstructed the arguments would be a second
/// copy of that knowledge.
fn devenv() -> (String, Vec<String>) {
    let host = std::env::var("MUSTER_DEVENV_HOST").expect(
        "MUSTER_DEVENV_HOST is unset, so this test has no machine to talk to. Run it through \
         ./dev --ssh, which starts the container and sets it.",
    );
    let options = std::env::var("MUSTER_DEVENV_SSH_OPTIONS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    (host, options)
}

/// A master with a forward that nothing is listening on at the far end.
///
/// Which is the interesting case rather than a degenerate one: Muster opens the master before
/// the daemon exists, so that everything afterwards can ask "does it answer" through the
/// forwarded path instead of inventing a second way to probe.
fn master(name: &str) -> Tunnel {
    let (host, options) = devenv();
    Tunnel::open(forward(name, &host, &options), Arc::new(|_| {})).expect("the tunnel should open")
}

/// Where one test's tunnel puts its ends, named so that tests running in parallel do not
/// share a control path.
fn forward(name: &str, host: &str, options: &[String]) -> Forward {
    let temporary = std::env::temp_dir();
    Forward {
        host: host.to_string(),
        options: options.to_vec(),
        control_path: temporary.join(format!("muster-devenv-{name}.ctl")).to_string_lossy().into(),
        local_socket: temporary.join(format!("muster-devenv-{name}.sock")).to_string_lossy().into(),
        remote_socket: format!("/tmp/muster-devenv-{name}-nothing.sock"),
        reverse: None,
    }
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_master_forwards_a_socket_before_anything_is_listening_on_it() {
    let tunnel = master("bind");
    // The claim the attach order rests on. ssh binds the local end when it connects and reaches
    // the far one per connection, so a daemon that does not exist yet costs nothing - and if
    // that ever stopped being true, Muster would have to install its daemon over a second
    // connection and this is where it would be noticed.
    assert!(
        std::path::Path::new(tunnel.local_socket_path()).exists(),
        "the near end should be bound even though the far end names nothing"
    );
    // And it stays up rather than exiting, which `ExitOnForwardFailure` would have made it do
    // if a missing far-end socket counted as a failed forward.
    std::thread::sleep(Duration::from_millis(200));
    assert!(tunnel.remote().run(&["true"]).is_ok(), "the master should still be carrying commands");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_master_that_was_killed_comes_back_still_carrying_commands() {
    // Plugging a laptop back in flapped this connection 97 times in two minutes, and one
    // reason it could never settle is here: the control path is a file, ssh will not replace
    // one, and `-M -S <existing path>` disables multiplexing with a warning rather than
    // failing. So a master that was killed rather than asked to leave came back without its
    // multiplexing, and every pane's bridge - which rides `-S` - was then dialing a master
    // that no longer existed (kan a_2IRdZK6Un).
    //
    // Killed rather than asked to exit, deliberately: `ssh -O exit` removes the control path
    // on its way out, which is the one case that never had the bug.
    let tunnel = master("reopen");
    let pid = master_pid(&tunnel);
    assert!(tunnel.remote().run(&["true"]).is_ok(), "it should carry a command to begin with");

    assert!(
        Command::new("kill").args(["-9", &pid]).status().expect("kill runs").success(),
        "the master should have been killable"
    );

    // Carrying a command, not merely existing. A reopened master whose multiplexing was
    // disabled looks perfectly healthy from outside and answers nothing on `-S`.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if tunnel.remote().run(&["true"]).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "the tunnel to {} did not carry a command again within 20s of its master being \
         killed.\n  Impact: every pane on that machine stays dark until the app is \
         relaunched, which is what this whole path exists to avoid.\n  Check the run log for \
         `tunnel.reopen_failed`, and whether {} was left behind by the master that died - \
         `-M -S` onto a path that exists disables multiplexing instead of failing.",
        tunnel.host(),
        tunnel.control_path(),
    );
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_config_that_backgrounds_the_master_cannot_reach_it() {
    // The bug the pin exists for, reached from the option side. `ControlPersist` in a personal
    // ssh config makes `ssh -N -M` fork once it has authenticated, so the process Muster
    // spawned exits and a different one carries the forward - which is how a working
    // connection was called down 31 times in thirteen minutes, and how a quit left eighteen
    // authenticated connections behind (kan a_2J1KZ9FbM, a_2J1KYPWhZ).
    //
    // The container's ssh config has none and cannot be given one by accident, which is why
    // the suite missed the bug entirely. The option arrives the same way through
    // `ssh_options`, and that is a fixture the container can hold.
    let (host, mut options) = devenv();
    options.extend(["-o".to_string(), "ControlPersist=10m".to_string()]);

    // The control arm, and it runs first deliberately. Without it, an ssh that stopped
    // forking would make everything below pass while proving nothing about the pin.
    assert!(
        backgrounds_itself(&host, &options),
        "ssh here did not leave the foreground with ControlPersist set, so this test cannot \
         tell a working pin from an ssh that never had the behaviour"
    );

    let tunnel = Tunnel::open(forward("persist", &host, &options), Arc::new(|_| {}))
        .expect("the tunnel should open");
    assert_eq!(
        parent_of(&master_pid(&tunnel)),
        std::process::id().to_string(),
        "the master should still be this process's own child. A master reparented to init is \
         one that forked past the pinned ControlPersist=no, which puts every pid-shaped \
         assumption above it back in play."
    );
    assert!(tunnel.remote().run(&["true"]).is_ok(), "and should be carrying commands");
}

/// Whether an ssh master with `ControlPersist` set leaves the foreground on this machine.
///
/// Spawned without Muster's pin, so what is being measured is ssh's own behaviour rather than
/// anything in this crate: the process is expected to exit while the forward it opened carries
/// on under a pid nobody was handed.
fn backgrounds_itself(host: &str, options: &[String]) -> bool {
    let temporary = std::env::temp_dir();
    let control: String = temporary.join("muster-devenv-forks.ctl").to_string_lossy().into_owned();
    let local: String = temporary.join("muster-devenv-forks.sock").to_string_lossy().into_owned();
    let _ = std::fs::remove_file(&control);
    let _ = std::fs::remove_file(&local);

    let mut arguments = vec![
        "-N".to_string(),
        "-M".to_string(),
        "-S".to_string(),
        control.clone(),
        "-L".to_string(),
        format!("{local}:/tmp/muster-devenv-forks-nothing.sock"),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];
    arguments.extend(options.iter().cloned());
    arguments.push(host.to_string());

    let mut child = Command::new("ssh").args(&arguments).spawn().expect("ssh runs");
    let deadline = Instant::now() + Duration::from_secs(10);
    let forked = loop {
        match child.try_wait().expect("the spawned ssh can be waited on") {
            Some(_) => break true,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    // Addressed to the path rather than to the pid, which is the whole point: after a fork
    // there is no pid here that would end it.
    let _ = Command::new("ssh").args(["-O", "exit", "-S", &control, host]).output();
    let _ = std::fs::remove_file(&control);
    let _ = std::fs::remove_file(&local);
    forked
}

/// What the process table says spawned this pid.
///
/// The same reading the diagnosis was made from: every leaked master had been reparented to
/// init, which is the fork seen from the other side.
fn parent_of(pid: &str) -> String {
    let read = Command::new("ps").args(["-o", "ppid=", "-p", pid]).output().expect("ps runs");
    String::from_utf8_lossy(&read.stdout).trim().to_string()
}

/// Whether a master answers at this tunnel's control path.
fn master_answers(tunnel: &Tunnel) -> bool {
    Command::new("ssh")
        .args(["-O", "check", "-S", tunnel.control_path(), tunnel.host()])
        .output()
        .expect("ssh runs")
        .status
        .success()
}

/// The pid of the master behind this tunnel, out of ssh's own answer.
///
/// `ssh -O check` prints `Master running (pid=NNN)` on standard error, which is the only place
/// the pid is available: the `Tunnel` owns its child and does not hand it out, deliberately.
fn master_pid(tunnel: &Tunnel) -> String {
    let checked = Command::new("ssh")
        .args(["-O", "check", "-S", tunnel.control_path(), tunnel.host()])
        .output()
        .expect("ssh runs");
    let said = String::from_utf8_lossy(&checked.stderr).into_owned();
    let Some(pid) = said.split_once("pid=").and_then(|(_, rest)| rest.split(')').next()) else {
        panic!("ssh -O check did not name a master pid, it said: {said}")
    };
    pid.to_string()
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn dropping_a_tunnel_leaves_no_master_behind() {
    // Eighteen authenticated connections to the far machine survived one cmd+q and had to be
    // killed by hand, because `Drop` killed a pid rather than ending a connection
    // (kan a_2J1KYPWhZ). This is that card's acceptance criterion: quitting leaves none.
    let tunnel = master("teardown");
    let pid = master_pid(&tunnel);
    let control = tunnel.control_path().to_string();
    let local = tunnel.local_socket_path().to_string();
    assert!(tunnel.remote().run(&["true"]).is_ok(), "it should carry a command to begin with");

    let (host, options) = devenv();
    let window = |name: &str| {
        let mut forward = forward("teardown", &host, &options);
        let remote_path = format!("/tmp/muster-devenv-teardown-{name}.sock");
        forward.reverse = Some(Reverse {
            remote_path: remote_path.clone(),
            local_path: format!("/tmp/muster-devenv-teardown-{name}-local.sock"),
        });
        (WindowForward::start(forward), remote_path)
    };
    let (first, first_path) = window("first");
    let (second, second_path) = window("second");
    let remote = tunnel.remote().only_master();
    let exists = |path: &str| remote.run(&["test", "-S", path]).is_ok();
    assert!(exists(&first_path) && exists(&second_path));
    drop(first);
    assert!(!exists(&first_path) && exists(&second_path));
    assert_eq!(master_pid(&tunnel), pid, "the windows share the same master");
    drop(second);

    drop(tunnel);

    assert!(
        gone(&pid),
        "the master should have ended with the tunnel. One left running holds an ssh session \
         and a forward on the far machine that nothing on this one can see or reach."
    );
    assert!(!std::path::Path::new(&control).exists(), "and should have taken {control} with it");
    assert!(!std::path::Path::new(&local).exists(), "and {local}");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_master_that_stopped_answering_is_replaced_by_exactly_one() {
    // Two halves of the same fix, and this is the case that needs both. Removing the control
    // path leaves the master process alive and every bridge riding `-S` dialing nothing: a
    // supervisor that asks the pid sees a healthy child and never reopens, which is the shape
    // that made a plugged-in laptop unusable (kan a_2IRdZK6Un). Asking the path notices it.
    //
    // What happens next is the other card. The loop used to unlink both paths and spawn over
    // the top, leaving the previous master holding its connection - nineteen of them were
    // counted against one control path, one per reopen (kan a_2J1KYPWhZ).
    let tunnel = master("replaced");
    assert!(tunnel.remote().run(&["true"]).is_ok(), "it should carry a command to begin with");
    assert_eq!(masters_on(tunnel.control_path()), 1, "and should be one master to begin with");

    for round in 1..=2 {
        std::fs::remove_file(tunnel.control_path()).expect("the control path should be removable");

        // Asked of the control path rather than by running a command: with no master there a
        // command connects by itself, so it succeeds at once and says nothing about a reopen.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && !master_answers(&tunnel) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            master_answers(&tunnel),
            "round {round}: no master answered at {} again within 30s of its control path \
             going missing.\n  Impact: every pane on that machine stays dark until the app is \
             relaunched.\n  The supervisor asks `ssh -O check -S {}` rather than asking \
             whether its child is alive, so check the run log for `tunnel.down` and \
             `tunnel.reopened`.",
            tunnel.control_path(),
            tunnel.control_path(),
        );
        assert!(tunnel.remote().run(&["true"]).is_ok(), "round {round}: and it carries a command");
        assert_eq!(
            masters_on(tunnel.control_path()),
            1,
            "round {round}: a reopen should end the master it is replacing, not abandon it. \
             Every one left behind holds an authenticated session and a forward on the far \
             machine, and they accumulate one per reopen."
        );
    }
}

/// How many ssh masters are bound to this control path.
///
/// Matched on `-N -M -S`, which only a master's command line carries: the supervisor's own
/// `-O check` and every bridge's command name the same path and are not masters.
fn masters_on(control_path: &str) -> usize {
    let found = Command::new("pgrep")
        .args(["-f", &format!("ssh -N -M -S {control_path}")])
        .output()
        .expect("pgrep runs");
    String::from_utf8_lossy(&found.stdout).lines().filter(|line| !line.trim().is_empty()).count()
}

/// Whether this pid has finished, given a moment to do it in.
///
/// Polled rather than asked once, because a process asked to leave is gone shortly afterwards
/// rather than instantly, and a test that raced it would fail for the wrong reason.
fn gone(pid: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let alive = Command::new("kill").args(["-0", pid]).status().expect("kill runs").success();
        if !alive {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// A `LocalForward` in a person's own config gives the master a second connection, whose far end
/// says nothing about how the host is reached.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_master_s_own_connection_is_told_from_one_it_forwards() {
    let (host, mut options) = devenv();
    let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap();
    options.extend(["-L".to_string(), format!("127.0.0.1:{}:127.0.0.1:22", free.port())]);
    let forward = forward("route", &host, &options);
    let tunnel = Tunnel::open(forward, Arc::new(|_| {})).expect("the tunnel should open");
    let master = master_pid(&tunnel).parse().expect("a pid is a number");
    let own = SystemRoutes.held_by(master).expect("the master's connection is read");
    assert_eq!(SystemRoutes.preferred(own.remote), Some(own.interface.clone()));

    let mut through = std::net::TcpStream::connect(free).expect("the forward accepts");
    let mut greeting = [0; 4];
    std::io::Read::read_exact(&mut through, &mut greeting).expect("the far sshd greets");
    assert_eq!(&greeting, b"SSH-");
    assert_eq!(SystemRoutes.held_by(master), Some(own));
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_command_rides_the_master_and_says_what_the_machine_is() {
    let tunnel = master("platform");
    let far = tunnel.remote();

    let said = far.platform().expect("the far end should answer uname");
    assert_eq!(said.system, "Linux", "the devenv is a Linux container");
    assert!(
        said.machine == "aarch64" || said.machine == "x86_64",
        "and runs on one of the two architectures the pin carries, not {}",
        said.machine
    );

    // A failing command comes back as a refusal carrying the far end's own words, rather than
    // as an empty success. Muster decides whether a daemon is installed from an answer like
    // this one, so a failure read as "no" would reinstall on every launch.
    let refusal = far.run(&["false"]).expect_err("a command that fails should fail");
    assert!(refusal.contains("false"), "the refusal should name what was run: {refusal}");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn the_connection_is_timed_by_what_comes_back_over_it() {
    let tunnel = master("latency");
    let timed = tunnel
        .remote()
        .only_master()
        .round_trips(std::time::Duration::from_secs(30))
        .expect("the far end echoes");
    assert_eq!(timed.count, muster_ssh::RoundTrips::TAKEN, "{timed:?}");
    assert!(timed.median > std::time::Duration::ZERO && timed.worst >= timed.median, "{timed:?}");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_file_arrives_whole_and_executable() {
    let tunnel = master("place");
    let far = tunnel.remote();
    let path = "/tmp/muster-devenv place/hello";

    // A path with a space in it, because that is the case the two layers of quoting exist for
    // and the one that would otherwise fail on somebody's machine rather than here.
    far.place(path, b"#!/bin/sh\necho placed\n", "0755").expect("the file should arrive");

    let said = far
        .shell(&format!("exec {}", muster_ssh::quoted(path)))
        .expect("the placed file should be executable over there");
    assert_eq!(said.trim(), "placed", "and should be the bytes that were sent");

    // Nothing is left at the staging name, which is what makes an interrupted copy leave no
    // path that looks like a finished install.
    assert_eq!(
        far.shell(&format!(
            "ls {}.placing >/dev/null 2>&1 && echo yes || echo no",
            muster_ssh::quoted(path)
        ))
        .expect("the far end should answer")
        .trim(),
        "no",
        "the staged name should have been renamed away"
    );

    let _ = far.shell("rm -rf '/tmp/muster-devenv place'");
}
