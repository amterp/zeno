//! Which app macOS charges a daemon and its panes to (`docs/observations/macos-27.2.1.md`). One
//! taking over from another app's inherits that app, and one started from the helper application
//! of an installed Zeno is the helper: macOS may refuse either's panes what was granted to Zeno.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use zeno_daemon_client::responsibility::{charged_to, main_of};
use zeno_harness::{Input, daemon_in_app, daemon_in_bundle, write_local_script};

use crate::handoff::{still_serving, type_line, until_said};
use crate::persistence::until_saved;
use crate::plugins::logged_by;
use crate::support::*;

const BUILT: &str = env!("CARGO_BIN_EXE_zeno-daemon");

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("zeno-own-app-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    asks_nobody(&root);
    asks_nobody(Path::new(daemon_data()));
    canonical(&root)
}

/// macOS asks the person at this Mac when a program charged to an app it has not judged opens a file
/// on an external drive, and holds that program until they answer. A build directory can be on one,
/// so what these tests start and hand to a daemon is copied out of it first.
fn asks_nobody(path: &Path) {
    let real = canonical(path);
    assert!(!real.starts_with("/Volumes"), "{} is on another volume", real.display());
}

/// Two daemon apps, in directories of their own so that one can be put out of reach alone.
struct Apps(PathBuf);

impl Apps {
    fn new(name: &str) -> Apps {
        let apps = Apps(scratch(name));
        for app in ["old/Old.app", "new/New.app"] {
            daemon_in_app(BUILT, &apps.0.join(app));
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

/// The daemon in no app, copied out of the build directory.
fn built_beside(directory: &Path) -> PathBuf {
    let built = directory.join("zeno-daemon");
    std::fs::copy(BUILT, &built).unwrap();
    built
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
    asks_nobody(program);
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

    replaced_by(&mut daemon, &built_beside(&apps.0));

    assert_eq!(charged(daemon.pid()), apps.old());
    assert_eq!(panes_left(&daemon), Vec::<String>::new());
}

/// Where an installed Zeno goes, and the copies an update or a rollback moves aside.
struct Install(PathBuf);

impl Install {
    /// Zeno as installed now, with the second daemon its helper becomes.
    fn new(name: &str) -> Install {
        let install = Install(scratch(name));
        install.put_new();
        install
    }

    /// Zeno from before its bundle carried a second daemon.
    fn older(name: &str) -> Install {
        let install = Install(scratch(name));
        install.put_older();
        install
    }

    fn app(&self) -> PathBuf {
        self.0.join("Zeno.app")
    }

    fn helper(&self) -> PathBuf {
        self.app().join("Contents/Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon")
    }

    fn main(&self) -> PathBuf {
        main_of(&self.helper()).unwrap()
    }

    fn put_new(&self) {
        daemon_in_bundle(BUILT, &self.app());
    }

    fn put_older(&self) {
        daemon_in_app(BUILT, &self.app().join("Contents/Library/ZenoDaemon.app"));
    }

    fn move_aside(&self) -> PathBuf {
        let copy = self.0.join("Zeno-backup.app");
        std::fs::rename(self.app(), &copy).unwrap();
        copy
    }

    fn start(&self) -> Daemon {
        self.start_with(&[])
    }

    fn start_with(&self, environment: &[(&str, &str)]) -> Daemon {
        let daemon = Daemon::start_as_own_app(self.helper(), environment);
        make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
        daemon
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a pane's `$ZENO_DAEMON` leads to, having checked that `pane` reaches its daemon with it.
fn told_daemon(daemon: &Daemon, pane: &str) -> PathBuf {
    let mut input = Input::connect(daemon.socket_path());
    let model = format!("Model-{pane}-{}", daemon.pid());
    type_line(&mut input, pane, &format!("\"$ZENO_DAEMON\" report --model {model}"));
    until_some("the pane's report", || {
        let panes = snapshot(&mut daemon.connect()).panes;
        let record = panes.into_iter().find(|record| record.pane == pane)?;
        (record.facts?.model? == model).then_some(())
    });
    std::fs::read_link(daemon.root().join("daemon.zeno-daemon")).unwrap()
}

fn refusals(daemon: &Daemon) -> Vec<String> {
    logged_by(daemon, None)
        .iter()
        .filter(|record| record["event"] == "daemon.own_app.refused")
        .map(|record| record["error"].to_string())
        .collect()
}

#[test]
fn a_daemon_started_from_the_helper_serves_as_zeno_and_is_found_at_the_helper() {
    let install = Install::new("cold");
    let daemon = install.start();

    assert_eq!(charged(daemon.pid()), install.main());
    assert_eq!(shell_charged(&daemon, "p1"), install.main());
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());
    assert_eq!(refusals(&daemon), Vec::<String>::new());
}

#[test]
fn a_helper_with_no_second_daemon_serves_as_itself() {
    let install = Install::older("older");
    let daemon = install.start();

    assert_eq!(charged(daemon.pid()), install.helper());
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());
    assert_eq!(refusals(&daemon), Vec::<String>::new());
}

/// Better the helper's grants than no daemon, and the log says why.
#[test]
fn a_helper_whose_second_daemon_is_damaged_serves_as_itself_and_logs_it() {
    let install = Install::new("damaged");
    write_local_script(&install.main(), "echo a complaint >&2\nexit 3\n");
    let daemon = install.start();

    assert_eq!(charged(daemon.pid()), install.helper());
    let refused = until_some("the daemon to log it", || {
        let refused = refusals(&daemon);
        (!refused.is_empty()).then_some(refused)
    });
    assert!(refused.len() == 1 && refused[0].contains("exit status: 3"), "{refused:?}");
    let stderr = std::fs::read_to_string(daemon.root().join("stderr.log")).unwrap();
    assert!(!stderr.contains("a complaint"), "a launcher takes it for a daemon that gave up");
}

/// The answer is there once the second daemon has ended, whatever it left running.
#[test]
fn a_second_daemon_that_leaves_a_program_behind_is_not_waited_for() {
    let install = Install::new("leaves");
    let built = built_beside(&install.0);
    let [go, released, waited] = ["go", "released", "waited"].map(|name| install.0.join(name));
    // It asks for the version first, since macOS can take seconds to check a new file.
    write_local_script(
        &install.main(),
        &format!(
            "said=$('{built}' --version)\n\
             ( n=0; while [ ! -e '{go}' ] && [ $n -lt 300 ]; do sleep 0.05; n=$((n + 1)); done\n  \
             if [ -e '{go}' ]; then touch '{released}'; else touch '{waited}'; fi ) &\n\
             echo \"$said\"\n",
            built = built.display(),
            go = go.display(),
            released = released.display(),
            waited = waited.display(),
        ),
    );

    let output = std::process::Command::new(install.helper()).arg("--version").output().unwrap();
    std::fs::write(&go, "").unwrap();
    until_some("the program left behind to end", || {
        (released.exists() || waited.exists()).then_some(())
    });

    assert!(output.status.success(), "{output:?}");
    assert!(!waited.exists(), "the helper waited for the program left behind");
}

/// The first update to a Zeno whose helper becomes a second daemon: neither of the new copy's files has
/// run before, and the panes open throughout keep the app they were started under.
#[test]
fn an_update_from_a_helper_that_served_as_itself_serves_new_panes_as_zeno() {
    let install = Install::older("update");
    let mut daemon = install.start();
    install.move_aside();
    install.put_new();

    replaced_by(&mut daemon, &install.helper());

    assert_eq!(charged(daemon.pid()), install.main());
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    assert_eq!(shell_charged(&daemon, "p2"), install.main(), "a pane it makes");
    assert_eq!(shell_charged(&daemon, "p1"), install.helper(), "a pane from before");
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());
}

/// A `replace` naming no program and no data starts the daemon's own again, with the data beside it.
/// Both are the helper's: an older Zeno has nothing at the second daemon's path.
#[test]
fn a_replacement_naming_nothing_starts_the_helper_again_with_its_data() {
    let install = Install::new("default");
    let resources = install.app().join("Contents/Library/ZenoDaemon.app/Contents/Resources");
    std::fs::create_dir(&resources).unwrap();
    symlink(daemon_data(), resources.join("zeno-daemon-data")).unwrap();
    let mut daemon = install.start();
    let first = daemon.pid();

    let replace = proto::session_request::Replace::default();
    expect(
        &mut daemon.connect(),
        session(proto::session_request::Request::Replace(replace)),
        proto::Outcome::Done,
    );
    let serving = daemon.connect().welcome().pid;
    daemon.served_by(serving.cast_signed());

    assert_ne!(serving, first);
    assert_eq!(charged(serving), install.main());
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());
}

#[test]
fn a_schedule_runs_through_the_helper() {
    let install = Install::new("schedule");
    let daemon = install.start();
    let ran = daemon.root().join("ran");
    let add = proto::schedule_request::Add {
        when: Some(proto::schedule_request::add::When::InMs(1)),
        argv: ["sh", "-c", &format!("ps -o comm= -p $PPID > '{}'", ran.display())]
            .map(String::from)
            .to_vec(),
        ..Default::default()
    };
    let ask = proto::schedule_request::Ask::Add(add);
    let request = proto::ScheduleRequest { ask: Some(ask) };
    expect(
        &mut daemon.connect(),
        session(proto::session_request::Request::Schedule(request)),
        proto::Outcome::Done,
    );

    let runner = until_some("the schedule to run", || {
        std::fs::read_to_string(&ran).ok().filter(|text| text.ends_with('\n'))
    });
    let runner = canonical(Path::new(runner.trim()));
    assert_eq!(runner, install.helper());
}

/// Whatever is wrong with the second daemon of a new copy, the old daemon finds out before it lets
/// go of a pane, or takes them all back.
#[test]
fn an_update_whose_second_daemon_does_not_work_leaves_the_old_daemon_serving() {
    for (name, body, said) in [
        ("failing", "exit 3", "answered --version with"),
        ("another", "echo 'zeno-daemon 0.0.1 (other)'", "answered --version with"),
        ("dies", "[ \"$1\" = --version ] && exec \"$BUILT\" --version\nexit 3", "hung up before"),
    ] {
        let install = Install::older(&format!("bad-{name}"));
        let mut daemon = install.start();
        let instance = daemon.connect().welcome().instance;
        install.move_aside();
        install.put_new();
        let built = built_beside(&install.0);
        write_local_script(&install.main(), &format!("BUILT='{}'\n{body}\n", built.display()));

        let answer = daemon.replace(Some(&install.helper()));

        assert_eq!(answer.outcome(), proto::Outcome::Refused, "{name}: {}", answer.reason);
        assert!(answer.reason.contains(said), "{name}: {}", answer.reason);
        still_serving(&daemon, instance);
    }
}

/// macOS can hold a file for many seconds the first time it runs. The second daemon's first run is
/// in the version check, while the old daemon goes on serving, and not inside the handoff.
#[test]
fn an_update_whose_second_daemon_is_slow_to_run_first_waits_with_the_old_daemon_serving() {
    let install = Install::older("slow");
    let mut daemon = install.start();
    install.move_aside();
    install.put_new();
    let (real, asked, go) = (install.0.join("real"), install.0.join("asked"), install.0.join("go"));
    std::fs::rename(install.main(), &real).unwrap();
    let (main, wait) = (install.main(), "[ $n -lt 1200 ]; do sleep 0.05; n=$((n + 1)); done");
    write_local_script(
        &main,
        &format!(
            "touch '{asked}'\nn=0\nwhile [ ! -e '{go}' ] && {wait}\n\
             mv -f '{real}' '{main}'\nexec '{main}' \"$@\"\n",
            asked = asked.display(),
            go = go.display(),
            real = real.display(),
            main = main.display(),
        ),
    );

    let replacing = daemon.start_replacing(Some(&install.helper()));
    until_some("the second daemon to be run", || asked.exists().then_some(()));
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    std::fs::write(&go, "").unwrap();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(charged(daemon.pid()), install.main());
    assert_eq!(shell_charged(&daemon, "p2"), install.helper());
}

/// Going back to a Zeno with no second daemon. Its app first finds the newer daemon serving, and
/// that daemon can be replaced by the older one's, or end and be started again.
#[test]
fn a_rollback_keeps_every_pane_and_the_older_helper_serves_as_itself_again() {
    let install = Install::new("rollback");
    let mut daemon = install.start();
    let displaced = install.move_aside();
    install.put_older();

    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    assert_eq!(shell_charged(&daemon, "p2"), install.main(), "the newer daemon still serves");
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());

    replaced_by(&mut daemon, &install.helper());
    assert_eq!(charged(daemon.pid()), install.helper(), "the older daemon");
    make(&mut daemon.connect(), create("p3", in_new_tab("t3")));
    assert_eq!(shell_charged(&daemon, "p3"), install.helper());
    assert_eq!(shell_charged(&daemon, "p1"), install.main(), "a pane from before");

    std::fs::remove_dir_all(displaced).unwrap();
    assert_eq!(shell_charged(&daemon, "p1"), install.main(), "with the newer copy deleted");
    assert_eq!(told_daemon(&daemon, "p1"), install.helper());

    until_saved(&daemon, "\"p3\"");
    daemon.kill();
    daemon.restart();
    assert_eq!(charged(daemon.pid()), install.helper(), "started again");
    assert_eq!(snapshot(&mut daemon.connect()).panes.len(), 3);
}
