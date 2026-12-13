//! An app config reload with two real daemons and an isolated Muster home.

use std::fs;
use std::path::PathBuf;

use muster::proto::{ReloadConfig, Request, Response, Startup, request::Payload};
use muster_daemon_proto::{self as proto, Schedule, schedule_request, session_request};
use muster_harness::requests::{expect, session};
use muster_harness::{Daemon, until};
use prost::Message;

#[test]
fn a_reload_pushes_the_schedules_for_each_daemon_and_keeps_the_last_good_config() {
    let home = PathBuf::from(format!("/tmp/muster-test/config-sched-{}", std::process::id()));
    fs::create_dir_all(&home).unwrap();
    // SAFETY: this binary has one test, and it sets its environment before starting any daemons
    // or calling into the seam.
    unsafe {
        std::env::set_var("MUSTER_HOME", &home);
        std::env::remove_var("MUSTER_DISABLE_CONFIG_SCHEDULES");
    }
    let _turn = muster::testing::fresh_session();
    let local = Daemon::start_built();
    let build = Daemon::start_built();
    let config = home.join("config.toml");
    let include = home.join("schedules.toml");
    fs::write(
        &config,
        format!(
            "include = ['schedules.toml']\n[[daemon]]\nid = 'local'\nsocket = {:?}\n\
             [[daemon]]\nid = 'build'\nsocket = {:?}\n",
            local.socket_path(),
            build.socket_path(),
        ),
    )
    .unwrap();
    let schedules = |cron: &str| {
        format!(
            "[[schedule]]\nid = 'nightly'\ncron = '{cron}'\ncommand = ['/usr/bin/true']\n\
             [[schedule]]\nid = 'report'\ncron = '0 4 * * *'\ncommand = ['/usr/bin/true']\n\
             daemon = 'build'\n",
        )
    };
    let reload = || dispatch(Payload::ReloadConfig(ReloadConfig {}));
    fs::write(&include, schedules("0 3 * * *")).unwrap();
    dispatch(Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: home.join("window.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    }));

    let check = |daemon: &Daemon, id: &str, cron: &str| {
        let when = Some(proto::schedule::When::Cron(cron.to_string()));
        until(
            "the daemon to read the schedule targeted to it",
            || {
                let seen = listed(daemon);
                seen.len() == 1 && seen[0].id == id && seen[0].when == when
            },
            || format!("{:?}", listed(daemon)),
        );
    };
    check(&local, "nightly", "0 3 * * *");
    check(&build, "report", "0 4 * * *");

    fs::write(&include, schedules("broken")).unwrap();
    reload();
    assert_eq!(listed(&local)[0].when, Some(proto::schedule::When::Cron("0 3 * * *".into())));

    fs::write(&include, schedules("0 5 * * *")).unwrap();
    reload();
    check(&local, "nightly", "0 5 * * *");
    fs::write(&include, "").unwrap();
    reload();
    until(
        "both daemons to drop their config schedules",
        || listed(&local).is_empty() && listed(&build).is_empty(),
        || format!("local: {:?}; build: {:?}", listed(&local), listed(&build)),
    );
}

fn listed(daemon: &Daemon) -> Vec<Schedule> {
    let asked = schedule_request::Ask::List(schedule_request::List::default());
    let reply = expect(
        &mut daemon.connect(),
        session(session_request::Request::Schedule(proto::ScheduleRequest { ask: Some(asked) })),
        proto::Outcome::Done,
    );
    match reply.answer.detail {
        Some(proto::answer::Detail::Schedules(held)) => held.schedules,
        other => panic!("the daemon did not return its schedules: {other:?}"),
    }
}

fn dispatch(payload: Payload) {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = muster::dispatch(&bytes);
    let response = Response::decode(reply.as_slice()).unwrap();
    muster::testing::assert_ok(&response);
}
