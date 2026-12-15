//! Killing process groups, and making sure that they went.
//!
//! One SIGKILL to a group is not enough on macOS: a child that a member was forking as the signal
//! went out joins the group after it and lives on. 526 of 4000 groups whose leader was forking
//! left a process behind that way.

use std::time::Duration;

use muster_core::diagnostics::log;
use muster_core::fields;

use crate::{clock, process, pty};

const FIRST_LOOK_AGAIN: Duration = Duration::from_millis(1);
const LOOK_AGAIN_AT_MOST: Duration = Duration::from_millis(10);

/// Kills every process in `groups`, again and again until each is empty, for at most `within`.
/// Returns the groups that still hold a living process, having logged each as `owner`'s.
///
/// The caller must own each group's leader and keep it unreaped until this returns. Even a
/// successful signal can leave an empty group with a reusable number if its leader is reaped.
pub(crate) fn kill_groups(groups: &[i32], within: Duration, owner: &str) -> Vec<i32> {
    let deadline = clock::machine_now() + within;
    let mut left = groups.to_vec();
    let mut look_again = FIRST_LOOK_AGAIN;
    loop {
        left.retain(|&group| kill_once(group));
        if left.is_empty() || clock::machine_now() >= deadline {
            break;
        }
        std::thread::sleep(look_again);
        look_again = (look_again * 2).min(LOOK_AGAIN_AT_MOST);
    }
    for &group in &left {
        log::warn(
            "daemon.group.not_killed",
            fields! {
                "owner" => owner,
                "group" => group,
                "pids" => format!("{:?}", process::living_members(group)),
                "tried_for_ms" => within.as_millis(),
                "impact" => "these processes were killed and are still there, holding the files \
                             and ports they opened; nothing will try again",
                "check" => "`ps -o pid,user,stat,command -g` with the group: a state of U or D \
                            is stuck in the kernel, as on a hung mount, and another user's \
                            process has to be ended by that user",
            },
        );
    }
    left
}

/// A shell or another daemon can reap the leader as soon as this signal lands. Send one
/// SIGKILL and leave the caller to wait for the group to go.
pub(crate) fn kill_unowned_group(group: i32, session: i32) -> bool {
    group_in_session(group, session) && send(group)
}

/// Checks the terminal session even when the group's leader has exited and only a child is left.
pub(crate) fn group_in_session(group: i32, session: i32) -> bool {
    pty::group_exists(group)
        && process::living_members(group).into_iter().any(|pid| {
            // SAFETY: getpgid only reads the process's group.
            let belongs = unsafe { libc::getpgid(pid) == group };
            belongs && pty::process_session(pid) == Some(session)
        })
}

/// Sends SIGKILL to `group`, and says whether a living process may still be in it.
fn kill_once(group: i32) -> bool {
    if send(group) {
        // Linux takes a signal for a group whose processes have all ended and wait to be reaped.
        return cfg!(target_os = "macos") || !process::living_members(group).is_empty();
    }
    // macOS answers EPERM for such a group, and for one whose members are all another user's.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        && !process::living_members(group).is_empty()
}

fn send(group: i32) -> bool {
    #[cfg(test)]
    if testing::misses(group) {
        // SAFETY: kill with a positive pid signals that process only, which the test started.
        return unsafe { libc::kill(group, libc::SIGKILL) == 0 };
    }
    // SAFETY: killpg with a positive group id signals that group and nothing else.
    unsafe { libc::killpg(group, libc::SIGKILL) == 0 }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    thread_local! {
        static MISSED: RefCell<Option<HashSet<i32>>> = const { RefCell::new(None) };
    }

    /// Has the first kill this thread sends each group reach its leader alone, as on macOS when
    /// the leader is part way through forking everything else in it.
    pub(crate) fn first_kill_reaches_the_leader_alone() {
        MISSED.set(Some(HashSet::new()));
    }

    pub(super) fn misses(group: i32) -> bool {
        MISSED.with_borrow_mut(|missed| missed.as_mut().is_some_and(|missed| missed.insert(group)))
    }

    /// A shell that starts a child in its own group and says the child's pid. Both ignore every
    /// signal that asks a program to end.
    pub(crate) const STUBBORN: &str = "trap '' HUP TERM; sleep 60 & echo $!; wait";

    /// Runs [`STUBBORN`] leading a group of its own, and returns it with its child's pid.
    pub(crate) fn stubborn() -> (Child, i32) {
        let mut leader = Command::new("/bin/sh")
            .args(["-c", STUBBORN])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .expect("a shell");
        let mut said = String::new();
        BufReader::new(leader.stdout.take().expect("piped")).read_line(&mut said).expect("a pid");
        (leader, said.trim().parse().expect("a pid"))
    }

    /// Asserts that `pid` ends, and that [`kill_groups`](super::kill_groups) is what ended it.
    pub(crate) fn assert_gone(pid: i32) {
        assert!(
            MISSED.with_borrow(|missed| missed.as_ref().is_some_and(|missed| !missed.is_empty())),
            "no kill was made to miss, so one sent some other way ended this"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::pty::process_started(pid).is_some() {
            if Instant::now() >= deadline {
                // SAFETY: the pid is of a process this test started, which is still running.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                panic!("pid {pid} outlived the kill of its group");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const PATIENCE: Duration = Duration::from_secs(20);

    #[test]
    fn a_child_that_the_first_kill_missed_is_killed_too() {
        testing::first_kill_reaches_the_leader_alone();
        let (mut leader, child) = testing::stubborn();
        let group = leader.id().cast_signed();
        assert!(kill_groups(&[group], PATIENCE, "a test").is_empty());
        testing::assert_gone(child);
        leader.wait().expect("the leader is reaped");
    }

    /// The leader is not reaped until the kill returns, so a group holding only that is empty.
    #[test]
    fn a_group_holding_only_a_leader_nobody_reaped_is_empty() {
        let mut leader = std::process::Command::new("/bin/sleep");
        std::os::unix::process::CommandExt::process_group(&mut leader, 0);
        let mut leader = leader.arg("60").spawn().expect("a process");
        let began = Instant::now();
        assert!(kill_groups(&[leader.id().cast_signed()], PATIENCE, "a test").is_empty());
        assert!(began.elapsed() < PATIENCE / 2, "it waited for a process that had ended");
        leader.wait().expect("the leader is reaped");
    }
}
