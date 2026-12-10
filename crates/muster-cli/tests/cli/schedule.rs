//! `muster schedule` against a real muster-daemon, with no window anywhere: the commands a
//! person types, what they print, and a scheduled post waking the agent in a pane.

use std::process::{Command, Output, Stdio};

use muster_daemon_proto::{self as proto, session_request};
use muster_harness::requests::{create, expect, in_new_tab, make, session, snapshot};
use muster_harness::{Daemon, until_some};
use serde_json::Value;

fn muster(daemon: &Daemon, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .current_dir(daemon.root())
        .stdin(Stdio::null())
        .output()
        .expect("muster runs")
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

fn complained(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim_end().to_string()
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", complained(output));
    said(output)
}

#[track_caller]
fn json(output: &Output) -> Value {
    serde_json::from_str(&ok(output)).unwrap_or_else(|error| panic!("{error}: {}", said(output)))
}

/// The whole life of a schedule from the command line: added, listed, run by hand, read back
/// with how its run ended, and cancelled.
#[test]
fn a_schedule_is_added_listed_run_shown_and_cancelled() {
    let daemon = Daemon::start_detecting();
    let failing = ["--", "sh", "-c", "echo 'no rule to make it' >&2; exit 3"];
    let add = [&["schedule", "add", "--in", "3h", "--id", "later"][..], &failing].concat();

    let added = muster(&daemon, &add);
    assert_eq!(ok(&added), "later");
    assert!(complained(&added).contains("later runs at 20"), "{}", complained(&added));

    let listed = ok(&muster(&daemon, &["schedule", "list"]));
    let row: Vec<&str> = listed.split("  ").filter(|cell| !cell.is_empty()).collect();
    assert_eq!(row[0], "later", "{listed}");
    assert_eq!(row[2].trim(), "once", "{listed}");
    assert!(listed.ends_with("sh -c 'echo '\\''no rule to make it'\\'' >&2; exit 3'"), "{listed}");
    let listed = json(&muster(&daemon, &["schedule", "list", "--json"]));
    let one = &listed["schedules"][0];
    assert_eq!((&one["id"], &one["state"]), (&Value::from("later"), &Value::from("pending")));
    assert_eq!(one["argv"][0], "sh");
    assert_eq!(
        std::path::Path::new(one["cwd"].as_str().unwrap()).canonicalize().unwrap(),
        daemon.root().canonicalize().unwrap()
    );
    let due_at_ms = one["next_due_at_ms"].as_u64().unwrap();
    assert_eq!(one["when"]["once_at_ms"].as_u64(), Some(due_at_ms));

    ok(&muster(&daemon, &["schedule", "run", "later"]));
    let ran = until_some("the run to end", || {
        let shown = json(&muster(&daemon, &["schedule", "show", "later", "--json"]));
        (!shown["last_run"].is_null()).then_some(shown)
    });
    assert_eq!(ran["last_run"]["exit_code"], 3);
    assert_eq!(ran["last_run"]["stderr_tail"], "no rule to make it\n");
    assert_eq!(ran["last_run"]["trigger"], "manual");
    // Run by hand, so its own time stands.
    assert_eq!(ran["next_due_at_ms"].as_u64(), Some(due_at_ms));
    let shown = ok(&muster(&daemon, &["schedule", "show", "later"]));
    assert!(shown.contains("exit 3, took "), "{shown}");
    assert!(shown.contains("stderr:\n  no rule to make it"), "{shown}");

    assert_eq!(ok(&muster(&daemon, &["schedule", "cancel", "later"])), "");
    let gone = muster(&daemon, &["schedule", "show", "later"]);
    assert_eq!(gone.status.code(), Some(1), "{gone:?}");
    assert!(complained(&gone).contains("no schedule is called later"), "{}", complained(&gone));
    assert_eq!(ok(&muster(&daemon, &["schedule", "list"])), "");
}

/// What the daemon refuses reaches the person in its words, with exit 1; what cannot be a
/// command line at all is a usage error before any daemon is asked.
#[test]
fn a_refused_schedule_says_why() {
    let daemon = Daemon::start_detecting();
    let command = ["--", "true"];
    let add = |flags: &[&str]| muster(&daemon, &[&["schedule", "add"], flags, &command].concat());

    ok(&add(&["--cron", "0 3 * * *", "--id", "nightly"]));
    let again = add(&["--cron", "0 4 * * *", "--id", "nightly"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(complained(&again).contains("--replace"), "{}", complained(&again));
    ok(&add(&["--cron", "0 4 * * *", "--id", "nightly", "--replace"]));
    let shown = ok(&muster(&daemon, &["schedule", "show", "nightly"]));
    assert!(shown.contains("when: cron 0 4 * * *"), "{shown}");

    for (flags, why) in [
        (&["--cron", "61 * * * *"][..], "minute"),
        (&["--at", "25:00"], "is not a time"),
        (&["--in", "5m", "--id", "Not An Id"], "id"),
        (&["--in", "5m", "--pane", "nobody"], "no open pane called nobody"),
    ] {
        let refused = add(flags);
        assert_eq!(refused.status.code(), Some(1), "{flags:?}: {refused:?}");
        assert!(complained(&refused).contains(why), "{flags:?}: {}", complained(&refused));
    }
    let no_time = muster(&daemon, &["schedule", "add", "--", "true"]);
    assert_eq!(no_time.status.code(), Some(2), "{no_time:?}");
}

/// The recipe the reference gives for waking an agent at a set time: a schedule that belongs
/// to the agent's pane and posts to it. It is kept through a daemon restart, and the post is
/// not taken as the agent's own, which would be refused as a post to its author.
#[test]
fn a_scheduled_post_wakes_the_agent_in_its_pane_after_a_restart() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("agent", in_new_tab("tab")));
    daemon.run_agent("agent");
    let cli = env!("CARGO_BIN_EXE_muster");
    let line = "continue the scheduled work";
    // Long enough to stop the daemon first, with room to be late on a busy machine.
    let add = ["schedule", "add", "--in", "10s", "--catch-up", "2m", "--pane", "agent"];
    let add = [&add[..], &["--id", "wake", "--"]].concat();
    let post = [cli, "msg", "post", "--to", "agent", line];
    ok(&muster(&daemon, &[&add[..], &post].concat()));
    until_some("the pane to show its schedule", || {
        let pane = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "agent")?;
        pane.decorations.iter().any(|held| held.text.starts_with("Sched ")).then_some(())
    });

    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
    let stopped_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock past 1970")
        .as_millis();
    daemon.restart();
    daemon.run_agent("agent");
    let listed = ok(&muster(&daemon, &["schedule", "list", "--pane", "agent"]));
    assert!(listed.starts_with("wake "), "{listed}");

    let heard = daemon.root().join("home/fake-agent-heard");
    until_some("the scheduled post to wake the agent", || {
        let heard = std::fs::read_to_string(&heard).ok()?;
        heard.lines().any(|typed| typed.contains(line) || typed.contains("msg read")).then_some(())
    });
    let ran = until_some("the post's run to be recorded", || {
        let shown = json(&muster(&daemon, &["schedule", "show", "wake", "--json"]));
        (!shown["last_run"].is_null()).then_some(shown)
    });
    assert_eq!(ran["last_run"]["exit_code"], 0, "{ran}");
    assert_eq!(ran["state"], "done");
    let ran_at_ms = u128::from(ran["last_run"]["ran_at_ms"].as_u64().expect("a time"));
    assert!(ran_at_ms >= stopped_at_ms, "it ran before the restart, which this is not about");
}
