//! `muster daemons` on a machine whose daemon reaches another over ssh, and reconnecting it. The
//! far machine is a second daemon here, behind a stand-in `ssh`.

use std::process::{Command, Output};

use muster_daemon_proto as proto;
use muster_harness::requests::{expect, session};
use muster_harness::{Daemon, built_daemon, until};
use serde_json::{Value, json};

struct Linked {
    near: Daemon,
    far: Daemon,
    path: String,
}

impl Linked {
    fn reaching(host: &str) -> Linked {
        let far = Daemon::start_built();
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../muster-daemon/tests/fixtures/ssh-link"),
            far.root().join("ssh"),
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", far.root().display());
        let log = far.root().join("ssh-calls").display().to_string();
        let environment = [("PATH", path.as_str()), ("MUSTER_TEST_SSH_LOG", log.as_str())];
        let near = Daemon::start_with(built_daemon(), &environment);
        let machine = proto::SshMachine {
            name: "devenv".to_string(),
            host: host.to_string(),
            socket: Some(far.socket_path().display().to_string()),
            ..proto::SshMachine::default()
        };
        let links = proto::SetMachineLinks { machines: vec![machine], ..Default::default() };
        expect(
            &mut near.connect(),
            session(proto::session_request::Request::SetMachineLinks(links)),
            proto::Outcome::Done,
        );
        Linked { near, far, path }
    }

    fn muster(&self, arguments: &[&str]) -> Output {
        let home = self.near.root().join("no-window-here");
        std::fs::create_dir_all(home.join("state")).unwrap();
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(arguments)
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", &home)
            .env("MUSTER_HOME", &home)
            .env("MUSTER_SOCKET", self.near.root().join("quit.sock"))
            .env("MUSTER_DAEMON_SOCKET", self.near.socket_path())
            .env("MUSTER_TEST_FAR_HOME", self.far.root())
            .output()
            .expect("the muster binary runs")
    }

    fn listed(&self) -> Value {
        let output = self.muster(&["--json", "daemons"]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["ssh_machines"][0].clone()
    }

    /// The machine's row once it is in `state`.
    fn once(&self, state: &str) -> Value {
        let last = std::cell::RefCell::new(Value::Null);
        until(
            state,
            || {
                *last.borrow_mut() = self.listed();
                last.borrow()["state"] == json!(state)
            },
            || last.borrow().to_string(),
        );
        last.into_inner()
    }
}

#[test]
fn a_connected_machine_is_timed_and_can_be_reconnected() {
    let near = Linked::reaching("devenv");
    let row = near.once("connected");
    assert!(row["ssh_round_trip_ms"].is_u64(), "ssh was not timed: {row}");
    assert!(row["daemon_round_trip_ms"].is_u64(), "the far daemon was not timed: {row}");
    assert!(row["ssh_problem"].is_null() && row["daemon_problem"].is_null(), "{row}");

    let text = String::from_utf8(near.muster(&["daemons"]).stdout).unwrap();
    assert!(text.contains("SSH machines\ndevenv · connected"), "{text}");
    assert!(text.contains("SSH round trip") && text.contains("its daemon adds"), "{text}");

    let asked = near.muster(&["daemons", "reconnect", "devenv"]);
    assert!(asked.status.success(), "{}", String::from_utf8_lossy(&asked.stderr));
    near.once("connected");
    let opened = std::fs::read_to_string(near.far.root().join("ssh-calls")).unwrap();
    assert_eq!(opened.lines().count(), 2, "one connection before and one after: {opened}");
}

#[test]
fn a_machine_that_refused_the_login_says_why_and_an_unknown_one_is_refused() {
    let near = Linked::reaching("auth");
    let row = near.once("authentication_failed");
    assert_eq!(row["detail"], json!("auth: Permission denied (publickey)."));
    assert!(row["ssh_round_trip_ms"].is_null() && row["ssh_problem"].is_null(), "{row}");

    let asked = near.muster(&["daemons", "reconnect", "elsewhere"]);
    let said = String::from_utf8_lossy(&asked.stderr).into_owned();
    assert!(!asked.status.success() && said.contains("elsewhere"), "{said}");
}

#[test]
fn headless_reload_all_pushes_only_to_ssh_links_matching_the_config() {
    let linked = Linked::reaching("devenv");
    linked.once("connected");
    let home = linked.near.root().join("no-window-here");
    let config = home.join("config.toml");
    let write_config = |options: &str, cron: &str| {
        std::fs::write(
            &config,
            format!(
                "[[daemon]]\nid = 'devenv'\nhost = 'devenv'\nsocket = {:?}\n{options}\n\
                 [[schedule]]\nid = 'daily'\ncron = '{cron}'\ncommand = ['true']\n\
                 daemons = ['local', 'devenv']\n",
                linked.far.socket_path(),
            ),
        )
        .unwrap();
    };
    let schedule = |daemon: &Daemon| {
        use proto::schedule_request::{Ask, List};
        use proto::session_request::Request::Schedule;
        let listed = expect(
            &mut daemon.connect(),
            session(Schedule(proto::ScheduleRequest { ask: Some(Ask::List(List::default())) })),
            proto::Outcome::Done,
        );
        match listed.answer.detail {
            Some(proto::answer::Detail::Schedules(mut list)) if list.schedules.len() == 1 => {
                list.schedules.pop().unwrap()
            }
            other => panic!("expected one schedule, got {other:?}"),
        }
    };

    write_config("", "0 3 * * *");
    let reloaded = linked.muster(&["reload", "--all", "--json"]);
    assert!(reloaded.status.success(), "{}", String::from_utf8_lossy(&reloaded.stderr));
    let result: Value = serde_json::from_slice(&reloaded.stdout).unwrap();
    assert_eq!(result["reloaded"], json!(["local", "devenv"]));
    let first = schedule(&linked.far);
    assert!(first.source_install.is_some());
    assert_eq!(first.source_install, schedule(&linked.near).source_install);

    write_config("ssh_options = ['-o', 'ServerAliveInterval=30']", "0 4 * * *");
    let refused = linked.muster(&["reload", "--all"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("different configuration for devenv"), "{stderr}");
    assert_eq!(schedule(&linked.far), first);
    assert_eq!(schedule(&linked.near).when, Some(proto::schedule::When::Cron("0 4 * * *".into())));
}
