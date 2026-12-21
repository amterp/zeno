//! A daemon taking over from one another app started (`docs/observations/macos-27.2.1.md`): it
//! inherits that app, and macOS may refuse its panes what was granted to Zeno.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use zeno_daemon_client::responsibility::charged_to;
use zeno_harness::{Input, daemon_in_app};

use crate::handoff::{still_serving, type_line, until_said};
use crate::plugins::logged_by;
use crate::support::*;

/// Two daemon apps, in directories of their own so that one can be put out of reach alone.
struct Apps(PathBuf);

impl Apps {
    fn new(name: &str) -> Apps {
        let root = std::env::temp_dir().join(format!("zeno-own-app-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let apps = Apps(canonical(&root));
        for app in ["old/Old.app", "new/New.app"] {
            daemon_in_app(env!("CARGO_BIN_EXE_zeno-daemon"), &apps.0.join(app));
        }
        apps
    }

    fn old(&self) -> PathBuf {
        self.0.join("old/Old.app/Contents/MacOS/zeno-daemon")
    }

    fn new_one(&self) -> PathBuf {
        self.0.join("new/New.app/Contents/MacOS/zeno-daemon")
    }

    fn remove_old(&self) {
        std::fs::remove_dir_all(self.0.join("old/Old.app")).unwrap();
    }
}

impl Drop for Apps {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(self.0.join("old"), PermissionsExt::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The old app's daemon, with `p1` open in it.
fn started(apps: &Apps, environment: &[(&str, &str)]) -> Daemon {
    let daemon = Daemon::start_as_own_app(apps.old(), environment);
    assert_eq!(charged(daemon.pid()), apps.old(), "the daemon before any handoff");
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon
}

fn charged(pid: u32) -> PathBuf {
    charged_to(pid).expect("macOS says which app a process is charged to")
}

fn shell_charged(daemon: &Daemon, pane: &str) -> PathBuf {
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, pane, "echo pid=$$.");
    charged(until_said(&mut daemon.connect(), pane, "pid").parse().unwrap())
}

fn replaced_by(daemon: &mut Daemon, program: &Path) {
    let answer = daemon.replace(Some(program));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
}

fn callsign(daemon: &Daemon, pane: &str) -> String {
    let panes = snapshot(&mut daemon.connect()).panes;
    panes.into_iter().find(|record| record.pane == pane).and_then(|record| record.callsign).unwrap()
}

/// What each of `daemons` that took its own app logged of the panes left charged to one that is
/// gone, the oldest first. Waits for them, since a successor logs it after it starts answering.
fn panes_left_by(daemon: &Daemon, daemons: usize) -> Vec<String> {
    until_some("each successor to log that it took its own app", || {
        let left = panes_left(daemon);
        (left.len() >= daemons).then_some(left)
    })
}

fn panes_left(daemon: &Daemon) -> Vec<String> {
    logged_by(daemon, None)
        .iter()
        .filter(|record| record["event"] == "daemon.own_app.taken")
        .map(|record| record["panes_left"].to_string().replace('"', ""))
        .collect()
}

/// The one message waiting for the person, as a window attaching now is told it.
fn told(daemon: &Daemon) -> proto::msg_answer::Notice {
    let mut waiting = until_some("a message for the person", || {
        let waiting = snapshot(&mut daemon.connect()).human;
        (!waiting.is_empty()).then_some(waiting)
    });
    assert_eq!((waiting.len(), waiting[0].count), (1, 1), "{waiting:?}");
    waiting.remove(0)
}

#[test]
fn a_successor_whose_app_is_gone_serves_as_its_own_and_says_once_which_panes_cannot() {
    let apps = Apps::new("gone");
    let mut daemon = started(&apps, &[]);
    apps.remove_old();

    replaced_by(&mut daemon, &apps.new_one());

    assert_eq!(charged(daemon.pid()), apps.new_one(), "the successor");
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    assert_eq!(shell_charged(&daemon, "p2"), apps.new_one(), "a pane it makes");
    assert_eq!(shell_charged(&daemon, "p1"), apps.old(), "a pane from before keeps its app");
    let (before, after) = (callsign(&daemon, "p1"), callsign(&daemon, "p2"));
    let notice = told(&daemon);
    assert!(notice.said.contains("macOS may refuse files to 1 pane."), "{}", notice.said);
    assert!(notice.said.ends_with(&format!("Started that way: {before}.")), "{}", notice.said);
    assert!(!notice.said.contains(&after), "{after}: {}", notice.said);

    replaced_by(&mut daemon, &apps.new_one());

    assert_eq!(charged(daemon.pid()), apps.new_one(), "the next successor");
    assert_eq!(
        panes_left_by(&daemon, 2),
        ["1", "1"],
        "each took its own app, and found the same pane"
    );
    assert_eq!(told(&daemon), notice, "nobody is told again");
}

/// Starting again keeps the pid and the parent, so the daemon handing over still sees this one
/// die, and goes on serving.
#[test]
fn a_successor_that_dies_after_taking_its_own_app_leaves_the_old_daemon_serving() {
    let apps = Apps::new("dies");
    let faults = "pause-before-ready,exit-before-ready";
    let mut daemon = started(&apps, &[("ZENO_DAEMON_HANDOFF_FAULT", faults)]);
    let instance = daemon.connect().welcome().instance;
    apps.remove_old();

    let replacing = daemon.start_replacing(Some(&apps.new_one()));
    assert_eq!(
        charged(daemon.paused().cast_unsigned()),
        apps.new_one(),
        "the successor took its own app"
    );
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert!(answer.reason.contains("hung up before ready"), "{}", answer.reason);
    still_serving(&daemon, instance);
}

/// One that cannot be looked at may be there, so nobody is told it is gone.
#[test]
fn a_successor_takes_its_own_app_from_one_that_is_there_and_tells_nobody() {
    for (name, mode) in [("there", 0o755), ("unreadable", 0o000)] {
        let apps = Apps::new(name);
        let mut daemon = started(&apps, &[]);
        std::fs::set_permissions(apps.0.join("old"), PermissionsExt::from_mode(mode)).unwrap();

        replaced_by(&mut daemon, &apps.new_one());

        assert_eq!(charged(daemon.pid()), apps.new_one(), "{name}");
        assert_eq!(panes_left_by(&daemon, 1), ["0"], "{name}");
        assert_eq!(snapshot(&mut daemon.connect()).human, [], "{name}");
    }
}

/// An update puts the new app at the old one's path and keeps the old one elsewhere. macOS judges
/// the old file wherever it went and still reports the path both had, so the path cannot say
/// which app a daemon is charged to. The log can: one that only inherited its app says nothing.
#[test]
fn a_successor_at_the_path_of_the_app_it_inherited_takes_its_own() {
    let apps = Apps::new("replaced");
    let mut daemon = started(&apps, &[]);
    std::fs::rename(apps.0.join("old/Old.app"), apps.0.join("old/Old.app.0.35.0")).unwrap();
    std::fs::rename(apps.0.join("new/New.app"), apps.0.join("old/Old.app")).unwrap();

    replaced_by(&mut daemon, &apps.old());

    assert_eq!(charged(daemon.pid()), apps.old());
    assert_eq!(panes_left_by(&daemon, 1), ["0"], "it started itself again as its own app");
    assert_eq!(snapshot(&mut daemon.connect()).human, []);
}

/// The link a bundle keeps at an old name lets macOS judge the panes charged to that name, so
/// nobody needs telling, and the successor still takes its own app rather than depend on it.
#[test]
fn a_successor_whose_old_app_is_a_link_to_its_own_takes_its_own_and_tells_nobody() {
    let apps = Apps::new("link");
    let mut daemon = started(&apps, &[]);
    apps.remove_old();
    symlink("../new/New.app", apps.0.join("old/Old.app")).unwrap();

    replaced_by(&mut daemon, &apps.new_one());

    assert_eq!(charged(daemon.pid()), apps.new_one());
    assert_eq!(shell_charged(&daemon, "p1"), apps.old());
    assert_eq!(panes_left_by(&daemon, 1), ["0"]);
}

#[test]
fn a_successor_in_no_app_changes_nothing() {
    let apps = Apps::new("bare");
    let mut daemon = started(&apps, &[]);
    apps.remove_old();

    replaced_by(&mut daemon, Path::new(env!("CARGO_BIN_EXE_zeno-daemon")));

    assert_eq!(charged(daemon.pid()), apps.old());
    assert_eq!(panes_left(&daemon), Vec::<String>::new());
}
