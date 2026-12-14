//! Commands the daemon runs at set times (`muster schedule`): when each runs, what is kept of
//! how it ended, and what a restart, a handoff and a closed pane do to it.
//!
//! The daemon's clock is held, so a due time is reached by moving it there. The command itself
//! is a real process, which the tests wait on in real time.

use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::schedule::State;
use proto::schedule_request::{self, Ask, add::When};
use proto::session_request::Request as S;

use crate::support::*;

const MINUTE: Duration = Duration::from_mins(1);
const HOUR: Duration = Duration::from_hours(1);

/// Ends the daemon the way `muster` asks it to, so it writes down what it holds.
fn stop(daemon: &mut Daemon) {
    expect(
        &mut daemon.connect(),
        session(S::Stop(proto::session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
}

fn asking(ask: Ask) -> proto::request::Service {
    session(S::Schedule(proto::ScheduleRequest { ask: Some(ask) }))
}

fn sh(script: &str) -> Vec<String> {
    vec!["sh".to_string(), "-c".to_string(), script.to_string()]
}

fn adding(when: When, argv: Vec<String>) -> schedule_request::Add {
    schedule_request::Add { when: Some(when), argv, ..Default::default() }
}

fn in_a_minute(argv: Vec<String>) -> schedule_request::Add {
    adding(When::InMs(60_000), argv)
}

fn one(asked: &Asked) -> proto::Schedule {
    match &asked.answer.detail {
        Some(proto::answer::Detail::Schedules(schedules)) if schedules.schedules.len() == 1 => {
            schedules.schedules[0].clone()
        }
        other => panic!("the daemon did not answer with one schedule: {other:?}"),
    }
}

fn added(control: &mut Control, add: schedule_request::Add) -> proto::Schedule {
    one(&expect(control, asking(Ask::Add(add)), proto::Outcome::Done))
}

fn refusal(control: &mut Control, add: schedule_request::Add) -> String {
    expect(control, asking(Ask::Add(add)), proto::Outcome::Refused).answer.reason
}

fn shown(control: &mut Control, id: &str) -> proto::Schedule {
    let show = Ask::Show(schedule_request::Show { id: id.to_string() });
    one(&expect(control, asking(show), proto::Outcome::Done))
}

fn listed(control: &mut Control) -> Vec<String> {
    let list = Ask::List(schedule_request::List::default());
    match expect(control, asking(list), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Schedules(schedules)) => {
            schedules.schedules.into_iter().map(|schedule| schedule.id).collect()
        }
        other => panic!("the daemon did not answer with schedules: {other:?}"),
    }
}

fn is_gone(control: &mut Control, id: &str) -> bool {
    let show = Ask::Show(schedule_request::Show { id: id.to_string() });
    control.ask(asking(show)).outcome() == proto::Outcome::NotThere
}

/// How long until the schedule is next due, by the clock it was just read on.
fn until_due(schedule: &proto::Schedule, now_ms: u64) -> Duration {
    Duration::from_millis(schedule.next_due_at_ms.expect("it is still to run") - now_ms)
}

/// The schedule once it has `runs` runs behind it and none going.
fn ended(control: &mut Control, id: &str, ran: &Path, runs: usize) -> proto::Schedule {
    until_some(&format!("schedule {id} to have run {runs} times"), || {
        let schedule = shown(control, id);
        (schedule.running.is_none() && schedule.last_run.is_some() && lines(ran) >= runs)
            .then_some(schedule)
    })
}

/// The schedule once its last run has ended, for a command that leaves no file.
fn finished(control: &mut Control, id: &str) -> proto::Schedule {
    until_some(&format!("schedule {id} to end its run"), || {
        let schedule = shown(control, id);
        (schedule.running.is_none() && schedule.last_run.is_some()).then_some(schedule)
    })
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

/// A command that adds a line to `path` each time it runs.
fn marking(path: &Path) -> Vec<String> {
    sh(&format!("echo ran >> '{}'", path.display()))
}

fn file(daemon: &Daemon, name: &str) -> PathBuf {
    daemon.root().join(name)
}

fn declaration(id: &str, argv: Vec<String>) -> proto::ConfigSchedule {
    proto::ConfigSchedule {
        id: id.to_string(),
        cron: "* * * * *".to_string(),
        argv,
        ..Default::default()
    }
}

fn pushing(install: &str, schedules: Vec<proto::ConfigSchedule>) -> proto::request::Service {
    session(S::SetConfigSchedules(proto::SetConfigSchedules {
        source_install: install.to_string(),
        schedules,
    }))
}

#[test]
fn config_schedules_reconcile_one_install_and_survive_restart() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let first_ran = file(&daemon, "first-ran");
    let mut first = declaration("nightly", marking(&first_ran));
    first.cwd = Some("~/".to_string());
    let second = declaration("nightly", sh("true"));
    expect(&mut control, pushing("first", vec![first.clone()]), proto::Outcome::Done);
    let original = shown(&mut control, "nightly");
    assert_eq!(original.source(), proto::schedule::Source::Config);
    assert_eq!(original.source_install.as_deref(), Some("first"));
    assert!(Path::new(&original.cwd).is_absolute());

    expect(&mut control, pushing("second", vec![second]), proto::Outcome::Done);
    let show = Ask::Show(schedule_request::Show { id: "nightly".to_string() });
    let ambiguous = expect(&mut control, asking(show), proto::Outcome::Refused);
    assert!(ambiguous.answer.reason.contains("nightly (second)"));
    let second = shown(&mut control, "nightly (second)");
    let run = Ask::Run(schedule_request::Run { id: "nightly (first)".to_string() });
    expect(&mut control, asking(run), proto::Outcome::Done);
    let completed = ended(&mut control, "nightly (first)", &first_ran, 1);

    expect(&mut control, pushing("first", vec![first.clone()]), proto::Outcome::Done);
    assert_eq!(shown(&mut control, "nightly (first)"), completed);

    let old_clock = muster_core::schedule::format_clock(
        completed.next_due_at_ms.unwrap(),
        completed.utc_offset_s,
    );
    first.cron = if old_clock == "00:00" { "0 1 * * *" } else { "0 0 * * *" }.to_string();
    expect(&mut control, pushing("first", vec![first.clone()]), proto::Outcome::Done);
    let edited = shown(&mut control, "nightly (first)");
    assert_eq!(edited.last_run, completed.last_run);
    assert_ne!(edited.next_due_at_ms, completed.next_due_at_ms);

    first.cron = "invalid".to_string();
    expect(&mut control, pushing("first", vec![first]), proto::Outcome::Refused);
    assert_eq!(shown(&mut control, "nightly (first)"), edited);
    assert_eq!(shown(&mut control, "nightly (second)"), second);

    stop(&mut daemon);
    daemon.restart();
    let mut control = daemon.connect();
    assert_eq!(shown(&mut control, "nightly (first)"), edited);
    expect(&mut control, pushing("first", vec![]), proto::Outcome::Done);
    assert!(is_gone(&mut control, "nightly (first)"));
    assert_eq!(shown(&mut control, "nightly"), second);
}

#[test]
fn runtime_and_config_schedules_refuse_to_replace_one_another() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let runtime = |id: &str| schedule_request::Add {
        id: Some(id.to_string()),
        replace: true,
        ..in_a_minute(sh("true"))
    };
    let held = added(&mut control, runtime("runtime"));
    let refused = expect(
        &mut control,
        pushing(
            "first",
            vec![declaration("runtime", sh("false")), declaration("configured", sh("true"))],
        ),
        proto::Outcome::Refused,
    );
    assert!(refused.answer.reason.contains("runtime"));
    assert_eq!(shown(&mut control, "runtime"), held);
    let why = refusal(&mut control, runtime("configured"));
    assert!(why.contains("config.toml"), "{why}");
    let cancel = Ask::Cancel(schedule_request::Cancel { id: "configured".to_string() });
    let refused = expect(&mut control, asking(cancel), proto::Outcome::Refused);
    assert_eq!(
        refused.answer.reason,
        "schedule 'configured' is declared in config.toml; disable or remove it there"
    );
    assert_eq!(shown(&mut control, "configured").source(), proto::schedule::Source::Config);
}

#[test]
fn a_finished_runtime_schedule_keeps_its_history_and_releases_its_id_for_config() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let runtime =
        || schedule_request::Add { id: Some("nightly".to_string()), ..in_a_minute(sh("true")) };
    added(&mut control, runtime());
    daemon.advance(MINUTE);
    let finished = finished(&mut control, "nightly");
    expect(
        &mut control,
        pushing("first", vec![declaration("nightly", sh("true"))]),
        proto::Outcome::Done,
    );
    assert_eq!(listed(&mut control), ["nightly", "nightly"]);
    assert_eq!(shown(&mut control, "nightly").source(), proto::schedule::Source::Config);
    assert!(refusal(&mut control, runtime()).contains("config.toml"));
    expect(&mut control, pushing("first", vec![]), proto::Outcome::Done);
    assert_eq!(shown(&mut control, "nightly"), finished);
}

#[test]
fn config_edits_and_removals_leave_an_active_run_to_finish() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (started, release, finished) =
        (file(&daemon, "started"), file(&daemon, "release"), file(&daemon, "finished"));
    let slow = declaration(
        "slow",
        sh(&format!(
            "touch '{}'; for i in 1 2 3 4 5 6 7 8 9 10; do \
             if [ -e '{}' ]; then touch '{}'; exit; fi; sleep 1; done; exit 1",
            started.display(),
            release.display(),
            finished.display(),
        )),
    );
    let run = || asking(Ask::Run(schedule_request::Run { id: "slow".to_string() }));
    expect(&mut control, pushing("owner", vec![slow.clone()]), proto::Outcome::Done);
    expect(&mut control, run(), proto::Outcome::Done);
    until_some("the scheduled command to start", || started.exists().then_some(()));
    let running = shown(&mut control, "slow").running.unwrap();

    let edit = proto::ConfigSchedule { argv: sh("false"), ..slow };
    expect(&mut control, pushing("owner", vec![edit]), proto::Outcome::Done);
    assert_eq!(shown(&mut control, "slow").running, Some(running));
    expect(&mut control, pushing("owner", vec![]), proto::Outcome::Done);
    assert!(is_gone(&mut control, "slow"));
    std::fs::write(release, "").unwrap();
    until_some("the removed schedule's command to finish", || finished.exists().then_some(()));
}

#[test]
fn a_schedule_for_one_time_runs_then_and_is_kept_a_day() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let ran = file(&daemon, "ran");

    let schedule = added(&mut control, in_a_minute(marking(&ran)));
    assert!(schedule.id.starts_with("s_"), "{}", schedule.id);
    assert_eq!(schedule.state(), State::Pending);
    assert_eq!(schedule.next_due_at_ms, Some(schedule.created_at_ms + 60_000));

    daemon.advance(Duration::from_millis(59_999));
    assert_eq!(lines(&ran), 0, "it ran before it was due");
    assert_eq!(shown(&mut control, &schedule.id).state(), State::Pending);

    daemon.advance(Duration::from_millis(1));
    let after = ended(&mut control, &schedule.id, &ran, 1);
    assert_eq!(after.state(), State::Done);
    assert_eq!(after.next_due_at_ms, None);
    let last = after.last_run.expect("it ran");
    assert_eq!((last.exit_code, last.failure), (Some(0), None));
    assert_eq!(last.ran_at_ms, schedule.created_at_ms + 60_000);

    daemon.advance(MINUTE);
    assert_eq!(lines(&ran), 1, "it ran a second time");

    daemon.advance(HOUR * 23);
    assert_eq!(listed(&mut control), std::slice::from_ref(&schedule.id));
    daemon.advance(HOUR);
    assert!(is_gone(&mut control, &schedule.id), "it was kept past a day");
}

#[test]
fn a_schedule_due_as_an_older_one_is_dropped_still_runs() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (first_ran, second_ran) = (file(&daemon, "first"), file(&daemon, "second"));

    let first = added(&mut control, in_a_minute(marking(&first_ran)));
    daemon.advance(MINUTE);
    ended(&mut control, &first.id, &first_ran, 1);
    // Due at the moment the first has been ended a day, so one look takes both.
    let day_ms = u64::try_from((HOUR * 24).as_millis()).expect("a day in milliseconds");
    let second = added(&mut control, adding(When::InMs(day_ms), marking(&second_ran)));

    daemon.advance(HOUR * 24);
    assert_eq!(ended(&mut control, &second.id, &second_ran, 1).state(), State::Done);
    assert!(is_gone(&mut control, &first.id), "the first was kept past a day");
}

#[test]
fn a_cron_runs_at_each_of_its_times_and_a_run_by_hand_leaves_them_alone() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let ran = file(&daemon, "ran");
    let add = schedule_request::Add {
        id: Some("often".to_string()),
        ..adding(When::Cron("* * * * *".to_string()), marking(&ran))
    };

    let schedule = added(&mut control, add);
    let first_due = schedule.next_due_at_ms.unwrap();
    assert!(first_due > schedule.created_at_ms && first_due.is_multiple_of(60_000));

    daemon.advance(until_due(&schedule, schedule.created_at_ms));
    let after = ended(&mut control, "often", &ran, 1);
    assert_eq!(after.state(), State::Pending);
    assert_eq!(after.next_due_at_ms, Some(first_due + 60_000));

    let run = Ask::Run(schedule_request::Run { id: "often".to_string() });
    expect(&mut control, asking(run), proto::Outcome::Done);
    let by_hand = ended(&mut control, "often", &ran, 2);
    assert_eq!(by_hand.next_due_at_ms, Some(first_due + 60_000));
    assert_eq!(by_hand.last_run.unwrap().trigger(), proto::schedule::Trigger::Manual);

    daemon.advance(MINUTE);
    assert_eq!(ended(&mut control, "often", &ran, 3).next_due_at_ms, Some(first_due + 120_000));
}

#[test]
fn a_due_time_reached_late_runs_only_within_its_catch_up() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (strict, patient, cron) =
        (file(&daemon, "strict"), file(&daemon, "patient"), file(&daemon, "cron"));
    let named = |id: &str, catch_up_ms: u64, add: schedule_request::Add| schedule_request::Add {
        id: Some(id.to_string()),
        catch_up_ms,
        ..add
    };
    added(&mut control, named("strict", 0, in_a_minute(marking(&strict))));
    added(&mut control, named("patient", 3_600_000, in_a_minute(marking(&patient))));
    let every_minute = |file: &Path| adding(When::Cron("* * * * *".to_string()), marking(file));
    let cron_before = added(&mut control, named("cron", 0, every_minute(&cron)));
    let caught = file(&daemon, "caught");
    added(&mut control, named("caught", 300_000, every_minute(&caught)));

    // As a machine that slept through it finds the time, all at once: 45 seconds after the
    // tenth of the cron's times, which is too late to count as on time.
    let first_due_ms = cron_before.next_due_at_ms.unwrap();
    let now_ms = first_due_ms + 9 * 60_000 + 45_000;
    daemon.advance(Duration::from_millis(now_ms - cron_before.created_at_ms));

    let late = ended(&mut control, "patient", &patient, 1);
    assert_eq!(late.last_run.unwrap().trigger(), proto::schedule::Trigger::CatchUp);

    let missed = shown(&mut control, "strict");
    assert_eq!(missed.state(), State::Missed);
    assert_eq!((missed.missed_count, lines(&strict)), (1, 0));
    assert_eq!(missed.last_missed_at_ms, Some(missed.created_at_ms + 60_000));

    // A cron is judged by the newest time it passed. With no catch-up that one is missed too,
    // and none runs; with one it runs once, for that time alone.
    let cron_after = shown(&mut control, "cron");
    assert_eq!((cron_after.state(), cron_after.missed_count), (State::Pending, 1));
    assert_eq!(cron_after.last_missed_at_ms, Some(first_due_ms));
    assert_eq!(lines(&cron), 0);
    let caught_up = ended(&mut control, "caught", &caught, 1);
    assert_eq!(caught_up.last_run.unwrap().trigger(), proto::schedule::Trigger::CatchUp);
    assert_eq!(caught_up.last_missed_at_ms, Some(first_due_ms));

    assert_eq!(cron_after.next_due_at_ms, Some(first_due_ms + 10 * 60_000));
    daemon.advance(until_due(&cron_after, now_ms));
    ended(&mut control, "cron", &cron, 1);
    assert_eq!(lines(&caught), 2);
}

#[test]
fn a_schedule_outlives_a_restart_and_runs_once() {
    let mut daemon = Daemon::start_held();
    let ran = file(&daemon, "ran");
    let schedule = added(&mut daemon.connect(), in_a_minute(marking(&ran)));

    daemon.kill();
    daemon.restart();
    let mut control = daemon.connect();
    assert_eq!(shown(&mut control, &schedule.id).next_due_at_ms, schedule.next_due_at_ms);

    daemon.advance(MINUTE);
    assert_eq!(ended(&mut control, &schedule.id, &ran, 1).state(), State::Done);
    drop(control);
    stop(&mut daemon);
    daemon.restart();
    daemon.advance(MINUTE);
    assert_eq!(lines(&ran), 1, "a restart ran it again");
    assert_eq!(shown(&mut daemon.connect(), &schedule.id).state(), State::Done);
}

#[test]
fn a_command_that_fails_leaves_its_exit_code_and_what_it_wrote() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    let add = schedule_request::Add {
        id: Some("broken".to_string()),
        ..in_a_minute(sh("echo no such table >&2; exit 3"))
    };
    added(&mut control, add);
    daemon.advance(MINUTE);

    let failed = finished(&mut control, "broken");
    assert_eq!(failed.state(), State::Failed);
    assert_eq!(failed.consecutive_failures, 1);
    let last = failed.last_run.unwrap();
    assert_eq!((last.exit_code, last.stderr_tail.as_str()), (Some(3), "no such table\n"));

    // The person is told, in Muster's own banner.
    events_until(&mut watcher, "a notice that the schedule failed", |events| {
        events.iter().any(|event| named(event).starts_with("human_notice"))
    });
    let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap();
    assert!(log.contains("schedule.failed"), "{log}");
    assert!(!log.contains("schedule.not_told"), "{log}");
}

#[test]
fn a_command_that_cannot_start_or_is_killed_says_so() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let named = |id: &str, argv: Vec<String>| schedule_request::Add {
        id: Some(id.to_string()),
        ..in_a_minute(argv)
    };
    added(&mut control, named("missing", vec!["/no/such/program".to_string()]));
    added(&mut control, named("killed", sh("kill -9 $$")));
    daemon.advance(MINUTE);

    let missing = finished(&mut control, "missing");
    assert_eq!(missing.state(), State::Failed);
    let failure = missing.last_run.unwrap().failure.expect("why it did not start");
    assert!(failure.starts_with("could not be started: "), "{failure}");

    let killed = finished(&mut control, "killed").last_run.unwrap();
    assert_eq!((killed.exit_code, killed.signal), (None, Some(9)));
}

#[test]
fn a_due_time_that_finds_the_run_before_still_going_is_passed_over() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (ran, release) = (file(&daemon, "ran"), file(&daemon, "release"));
    let waits = sh(&format!(
        "echo ran >> '{}'; while [ ! -e '{}' ]; do sleep 0.05; done",
        ran.display(),
        release.display()
    ));
    let add = schedule_request::Add {
        id: Some("slow".to_string()),
        ..adding(When::Cron("* * * * *".to_string()), waits)
    };
    let schedule = added(&mut control, add);

    daemon.advance(until_due(&schedule, schedule.created_at_ms));
    until_some("the command to start", || (lines(&ran) == 1).then_some(()));
    assert!(shown(&mut control, "slow").running.is_some());
    let run = Ask::Run(schedule_request::Run { id: "slow".to_string() });
    let refused = expect(&mut control, asking(run), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("is running now"), "{}", refused.answer.reason);

    daemon.advance(MINUTE);
    let skipped = shown(&mut control, "slow");
    assert_eq!((skipped.skipped_running_count, lines(&ran)), (1, 1));
    assert!(skipped.running.is_some());

    std::fs::write(&release, "").unwrap();
    assert_eq!(finished(&mut control, "slow").last_run.unwrap().exit_code, Some(0));
    daemon.advance(MINUTE);
    ended(&mut control, "slow", &ran, 2);
}

#[test]
fn an_id_names_one_schedule_unless_it_is_replaced() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (first, second) = (file(&daemon, "first"), file(&daemon, "second"));
    let nightly = |ran: &Path, replace: bool| schedule_request::Add {
        id: Some("nightly".to_string()),
        replace,
        ..in_a_minute(marking(ran))
    };
    added(&mut control, nightly(&first, false));

    let why = refusal(&mut control, nightly(&second, false));
    assert!(why.contains("already there") && why.contains("--replace"), "{why}");

    added(&mut control, nightly(&second, true));
    assert_eq!(listed(&mut control), ["nightly"]);
    daemon.advance(MINUTE);
    ended(&mut control, "nightly", &second, 1);
    assert_eq!(lines(&first), 0, "the schedule that was replaced ran");

    // One that has ended is in nobody's way.
    added(&mut control, nightly(&first, false));
    assert_eq!(shown(&mut control, "nightly").state(), State::Pending);
}

#[test]
fn a_cancelled_schedule_does_not_run() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let ran = file(&daemon, "ran");
    let schedule = added(&mut control, in_a_minute(marking(&ran)));

    let cancel = Ask::Cancel(schedule_request::Cancel { id: schedule.id.clone() });
    assert_eq!(
        one(&expect(&mut control, asking(cancel.clone()), proto::Outcome::Done)).id,
        schedule.id
    );
    expect(&mut control, asking(cancel), proto::Outcome::NotThere);
    assert!(listed(&mut control).is_empty());

    daemon.advance(MINUTE);
    assert_eq!(lines(&ran), 0);
}

#[test]
fn a_schedule_that_cannot_be_read_is_refused_saying_why() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let ok = || sh("true");
    let why = |control: &mut Control, add| refusal(control, add);

    assert!(
        why(&mut control, adding(When::Cron("* * *".to_string()), ok())).contains("five fields")
    );
    assert!(
        why(&mut control, adding(When::Cron("0 0 31 2 *".to_string()), ok()))
            .contains("takes no time")
    );
    assert!(
        why(&mut control, adding(When::At("25:00".to_string()), ok())).contains("is not a time")
    );
    assert!(
        why(&mut control, adding(When::At("2001-01-01T00:00".to_string()), ok()))
            .contains("in the past")
    );
    assert!(why(&mut control, adding(When::InMs(0), ok())).contains("needs a time"));
    assert!(why(&mut control, in_a_minute(Vec::new())).contains("needs a command"));
    let named = schedule_request::Add { id: Some("Not Valid".to_string()), ..in_a_minute(ok()) };
    assert!(why(&mut control, named).contains("cannot be a schedule's id"));
    let relative = schedule_request::Add { cwd: Some("here".to_string()), ..in_a_minute(ok()) };
    assert!(why(&mut control, relative).contains("not a whole path"));
    let nowhere = schedule_request::Add { pane: Some("nobody".to_string()), ..in_a_minute(ok()) };
    assert!(why(&mut control, nowhere).contains("no open pane called nobody"));
    assert!(listed(&mut control).is_empty());
}

#[test]
fn a_run_is_given_the_daemon_and_muster_but_no_pane() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let out = file(&daemon, "out");
    let script = format!(
        "{{ echo \"pane=$MUSTER_PANE\"; echo \"socket=$MUSTER_DAEMON_SOCKET\"; \
         echo \"window=$MUSTER_SOCKET\"; echo \"path=$PATH\"; pwd; }} > '{}'",
        out.display()
    );
    let add = schedule_request::Add {
        cwd: Some(daemon.root().display().to_string()),
        window_socket: Some("/tmp/a-window.sock".to_string()),
        ..in_a_minute(sh(&script))
    };
    let schedule = added(&mut control, add);
    daemon.advance(MINUTE);
    finished(&mut control, &schedule.id);

    let written = written(&out);
    let said: Vec<&str> = written.lines().collect();
    assert_eq!(said[0], "pane=");
    assert_eq!(said[1], format!("socket={}", daemon.socket_path().display()));
    assert_eq!(said[2], "window=/tmp/a-window.sock");
    let path = said[3].strip_prefix("path=").unwrap();
    let first: Vec<&str> = path.split(':').take(2).collect();
    assert!(first[0].ends_with("/.muster/bin"), "{path}");
    assert!(first[1].ends_with("/bin") && first[1].contains("muster-daemon-data"), "{path}");
    assert_eq!(Path::new(said[4]).canonicalize().unwrap(), daemon.root().canonicalize().unwrap());
}

fn badge(control: &mut Control, pane: &str) -> Option<String> {
    let snapshot = snapshot(control);
    let record = snapshot.panes.iter().find(|record| record.pane == pane)?;
    record
        .decorations
        .iter()
        .find(|held| held.plugin == "muster.schedule")
        .map(|held| held.text.clone())
}

#[test]
fn a_schedule_of_a_pane_shows_on_it_and_is_told_the_pane() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("work", in_new_tab("t")));
    let pane = "work".to_string();
    let out = file(&daemon, "out");
    let script = format!(
        "echo \"$MUSTER_SCHEDULE_PANE [$MUSTER_PANE] $MUSTER_SCHEDULE_CALLSIGN\" > '{}'",
        out.display()
    );
    let add = schedule_request::Add { pane: Some("work".to_string()), ..in_a_minute(sh(&script)) };

    let schedule = added(&mut control, add);
    assert_eq!(schedule.pane.as_deref(), Some(pane.as_str()));
    daemon.settle();
    let shown_badge = until_some("the pane to show its schedule", || badge(&mut control, &pane));
    assert!(shown_badge.starts_with("Sched ") && !shown_badge.contains("echo"), "{shown_badge}");
    let of_pane = Ask::List(schedule_request::List { pane: Some("work".to_string()) });
    assert_eq!(one(&expect(&mut control, asking(of_pane), proto::Outcome::Done)).id, schedule.id);
    let of_another = Ask::List(schedule_request::List { pane: Some("p-none".to_string()) });
    let none = expect(&mut control, asking(of_another), proto::Outcome::Done);
    assert!(matches!(
        none.answer.detail,
        Some(proto::answer::Detail::Schedules(ref schedules)) if schedules.schedules.is_empty()
    ));

    daemon.advance(MINUTE);
    finished(&mut control, &schedule.id);
    // Not as `MUSTER_PANE`, which would make the command the pane's agent to `muster msg`.
    let said = written(&out);
    let callsign = said.trim_end().strip_prefix(&format!("{pane} [] "));
    assert!(callsign.is_some_and(|callsign| !callsign.is_empty()), "{said}");
    until_some("the badge to go once nothing is due", || {
        daemon.settle();
        badge(&mut control, &pane).is_none().then_some(())
    });
}

#[test]
fn a_schedule_waits_for_its_closed_pane_and_goes_with_it() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("keep", in_new_tab("k")));
    make(&mut control, create("work", in_new_tab("t")));
    let ran = file(&daemon, "ran");
    let add =
        schedule_request::Add { pane: Some("work".to_string()), ..in_a_minute(marking(&ran)) };
    let schedule = added(&mut control, add);

    expect(&mut control, close_request("work"), proto::Outcome::Done);
    daemon.advance(MINUTE * 2);
    assert_eq!(lines(&ran), 0, "it ran with its pane closed");
    let run = Ask::Run(schedule_request::Run { id: schedule.id.clone() });
    let refused = expect(&mut control, asking(run), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("which is closed"), "{}", refused.answer.reason);
    assert_eq!(shown(&mut control, &schedule.id).state(), State::Pending);

    // Past the hour a closed pane can be reopened in: nothing can bring it back.
    daemon.advance(HOUR);
    until_some("the schedule to go with its pane", || {
        daemon.settle();
        is_gone(&mut control, &schedule.id).then_some(())
    });
    assert_eq!(lines(&ran), 0);
}

#[test]
fn a_restart_keeps_a_panes_schedule() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("work", in_new_tab("t")));
    let ran = file(&daemon, "ran");
    let add =
        schedule_request::Add { pane: Some("work".to_string()), ..in_a_minute(marking(&ran)) };
    let schedule = added(&mut control, add);
    drop(control);

    stop(&mut daemon);
    daemon.restart();
    let mut control = daemon.connect();
    until_some("the pane to come back", || (!snapshot(&mut control).restoring).then_some(()));
    daemon.advance(MINUTE);
    assert_eq!(ended(&mut control, &schedule.id, &ran, 1).state(), State::Done);
}

#[test]
fn a_run_the_daemon_never_started_is_recorded_as_failed_and_not_run() {
    let mut daemon = Daemon::start_held();
    let ran = file(&daemon, "ran");
    let add = schedule_request::Add { id: Some("cut".to_string()), ..in_a_minute(marking(&ran)) };
    added(&mut daemon.connect(), add);
    daemon.settle();
    daemon.kill();

    // As a daemon killed between writing a run down and starting it leaves the file.
    let path = daemon.socket_path().with_extension("schedules.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let record = &mut saved["schedules"][0];
    record.as_object_mut().unwrap().remove("next_due_at_ms");
    record["runs"] = 1.into();
    record["running"] = serde_json::json!({ "run": 1, "started_at_ms": 5, "trigger": "due" });
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

    daemon.restart();
    let mut control = daemon.connect();
    let cut = finished(&mut control, "cut");
    assert_eq!(cut.state(), State::Failed);
    let failure = cut.last_run.unwrap().failure.unwrap();
    assert!(failure.contains("before the command started"), "{failure}");
    daemon.advance(MINUTE * 2);
    assert_eq!(lines(&ran), 0, "a run already written down was started again");
}

#[test]
fn a_handoff_runs_what_is_due_once_and_keeps_a_run_that_spans_it() {
    let mut daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let (ran, started, release) =
        (file(&daemon, "ran"), file(&daemon, "started"), file(&daemon, "release"));
    let spanning = sh(&format!(
        "echo started > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; echo late >&2; exit 4",
        started.display(),
        release.display()
    ));
    let due = added(&mut control, in_a_minute(marking(&ran)));
    let add = schedule_request::Add { id: Some("spans".to_string()), ..in_a_minute(spanning) };
    added(&mut control, add);
    let run = Ask::Run(schedule_request::Run { id: "spans".to_string() });
    expect(&mut control, asking(run), proto::Outcome::Done);
    written(&started);
    drop(control);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert!(shown(&mut control, "spans").running.is_some());

    std::fs::write(&release, "").unwrap();
    let spanned = finished(&mut control, "spans").last_run.unwrap();
    assert_eq!((spanned.exit_code, spanned.stderr_tail.as_str()), (Some(4), "late\n"));

    daemon.advance(MINUTE);
    ended(&mut control, &due.id, &ran, 1);
    daemon.advance(MINUTE);
    assert_eq!(lines(&ran), 1, "both daemons ran it");
}

#[test]
fn a_handoff_that_fails_leaves_the_old_daemon_running_its_schedules() {
    // The daemon taking over ends once the old one has frozen its schedules for it.
    let fault = ("MUSTER_DAEMON_HANDOFF_FAULT", "exit-before-ready");
    let mut daemon = Daemon::start_held_with(&[fault]);
    let mut control = daemon.connect();
    let ran = file(&daemon, "ran");
    let schedule = added(&mut control, in_a_minute(marking(&ran)));
    drop(control);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    daemon.advance(MINUTE);
    assert_eq!(ended(&mut daemon.connect(), &schedule.id, &ran, 1).state(), State::Done);
}

#[test]
fn files_of_runs_nobody_waits_for_are_removed() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let runs = daemon.socket_path().with_extension("schedules");
    let (started, release) = (file(&daemon, "started"), file(&daemon, "release"));
    let waits = sh(&format!(
        "echo started > '{}'; while [ ! -e '{}' ]; do sleep 0.05; done",
        started.display(),
        release.display()
    ));
    let schedule = added(&mut control, in_a_minute(waits));
    daemon.advance(MINUTE);
    written(&started);
    let files = || std::fs::read_dir(&runs).map_or(0, Iterator::count);
    assert_eq!(files(), 1, "a run in flight has its lock");

    // Cancelled while it runs: the run is left to end, and its files go once it has.
    let cancel = Ask::Cancel(schedule_request::Cancel { id: schedule.id });
    expect(&mut control, asking(cancel), proto::Outcome::Done);
    std::fs::write(&release, "").unwrap();
    until_some("the cancelled run's files to be removed", || {
        daemon.settle();
        (files() == 0).then_some(())
    });

    // One that ran to its end leaves nothing either.
    let quick = added(&mut control, in_a_minute(sh("true")));
    daemon.advance(MINUTE);
    finished(&mut control, &quick.id);
    assert_eq!(files(), 0);
}
