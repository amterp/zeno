//! Copying an SSH machine's usage records beside the app's own. The far machine is a second
//! daemon here, behind the stand-in `ssh` the daemon's suite uses.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use muster::proto::{
    OpenWindow, ReloadConfig, Request, Response, Startup, SyncTelemetry, TelemetrySyncedMachine,
    request, response,
};
use muster::testing::assert_ok;
use muster_core::names::is_spelled_as_minted;
use muster_core::telemetry::event::{ErrorCode, Subsystem};
use muster_core::telemetry::{Envelope, Files, Held, Mirror, Role, TelemetryEvent, held};
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, built_daemon, until};
use prost::Message;

const DAY_MS: u64 = 86_400_000;
const RECORDING: &str = "[telemetry]\nretain_days = 60\n";
const OFF: &str = "[telemetry]\nenabled = false\nretain_days = 60\n";

#[test]
fn a_machine_that_connects_is_copied_byte_for_byte_under_the_name_it_drew() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.far_records(now_ms(), 4000);
    let commands = machines.far_files();
    assert!(commands[0].1.len() > 256 * 1024, "one answer should not be enough");
    machines.start(RECORDING);

    until("the file to be copied", || machines.copies().starts_with(&commands), String::new);
    // The far daemon records too, from when the window told it to.
    until(
        "a copy of every far file",
        || sync().problem.is_empty() && machines.copies().len() == 2,
        || format!("{:?}", names(&machines.copies())),
    );
    assert_eq!(machines.copies(), machines.far_files());
    let mirror = machines.mirror().unwrap();
    assert_eq!(mirror.machine, machines.far_identity());
    assert!(is_spelled_as_minted(&mirror.machine, 'd'));
    for path in everything_under(&machines.directory()) {
        assert!(!path.display().to_string().contains("devenv"), "{}", path.display());
        assert!(!fs::read_to_string(&path).unwrap().contains("devenv"), "{}", path.display());
    }
}

#[test]
fn a_month_this_machine_would_not_keep_is_not_copied() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    let here = machines.directory().join("remote").join(machines.far_identity());
    fs::create_dir_all(&here).unwrap();
    fs::write(here.join("app-2026-01.jsonl"), "an old copy\n").unwrap();
    machines.start(RECORDING);
    until("the old copy to be deleted", || names(&machines.copies()).is_empty(), String::new);

    // Once the far daemon has the same limit and has applied it, so that the file stays there.
    until("the far daemon to record", || !machines.far_files().is_empty(), String::new);
    machines.far_records(now_ms() - 200 * DAY_MS, 1);
    machines.far_records(now_ms(), 1);
    let far = names(&machines.far_files());
    assert_eq!(far.len(), 3, "{far:?}");
    assert_eq!(sync().problem, "");
    assert_eq!(names(&machines.copies()), far[1..]);
}

#[test]
fn a_sync_copies_what_is_new_and_says_how_much_that_was() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.far_records(now_ms(), 2);
    machines.start(OFF);
    assert_eq!(machines.mirror(), None, "nothing is copied while recording is off, until asked");

    let first = sync();
    assert_eq!((first.daemon_id.as_str(), first.problem.as_str()), ("devenv", ""));
    assert_eq!(first.machine, machines.far_identity());
    let size: u64 = held(&machines.far_directory()).unwrap().iter().map(|file| file.bytes).sum();
    assert_eq!((first.events, first.bytes), (2, size));
    let again = sync();
    assert_eq!((again.events, again.bytes), (0, 0));
    machines.far_records(now_ms(), 3);
    assert_eq!(sync().events, 3);
    assert_eq!(machines.copies(), machines.far_files());

    // A file begun again over there is copied again whole, in place of the one before it.
    for file in held(&machines.far_directory()).unwrap() {
        fs::remove_file(file.path).unwrap();
    }
    machines.far_records(now_ms(), 9);
    assert_eq!(sync().events, 9);
    assert_eq!(machines.copies(), machines.far_files());
}

#[test]
fn a_file_that_cannot_be_copied_is_reported_and_costs_the_others_nothing() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.far_records(now_ms() - 31 * DAY_MS, 2);
    machines.far_records(now_ms(), 3);
    machines.start(OFF);
    let far = held(&machines.far_directory()).unwrap();
    let here = machines.directory().join("remote").join(machines.far_identity());
    let in_the_way = here.join(far[0].name());
    fs::create_dir_all(&in_the_way).unwrap();

    let synced = sync();
    assert!(synced.problem.starts_with("the copy here could not be written"), "{synced:?}");
    assert_eq!(synced.events, 3);
    assert_ne!(sync().problem, "");
    let log = fs::read_to_string(machines.log()).unwrap();
    let said: Vec<&str> =
        log.lines().filter(|line| line.contains("telemetry.gather.failed")).collect();
    assert_eq!(said.len(), 1, "once, until it works again: {said:?}");
    assert!(said[0].contains(&synced.machine) && !said[0].contains("devenv"), "{said:?}");
    fs::remove_dir(&in_the_way).unwrap();
    let synced = sync();
    assert_eq!((synced.events, synced.problem.as_str()), (2, ""));
}

#[test]
fn a_file_its_daemon_cannot_read_is_reported() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.far_records(now_ms(), 2);
    fs::write(machines.far_directory().join("app-2026-12.jsonl"), "no header\n").unwrap();
    machines.start("[telemetry]\nenabled = false\nretain_days = 36500\n");
    let synced = sync();
    assert_eq!(synced.problem, "its daemon could not read app-2026-12.jsonl");
    assert_eq!(synced.events, 2);
}

#[test]
fn turning_recording_off_stops_a_copy_that_was_under_way() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.far_records(now_ms(), 2);
    machines.start(OFF);
    machines.signal_far(libc::SIGSTOP);
    machines.reload(RECORDING);
    // Long enough for a copy to have begun, which waits for the stopped daemon's greeting.
    std::thread::sleep(Duration::from_millis(300));
    machines.reload(OFF);
    machines.signal_far(libc::SIGCONT);
    // There is no event for a copy that stops without copying anything.
    std::thread::sleep(Duration::from_millis(700));
    assert!(machines.copies().is_empty(), "{:?}", names(&machines.copies()));
    let synced = sync();
    assert!(synced.events >= 2 && synced.problem.is_empty(), "copied when asked: {synced:?}");
}

#[test]
fn a_machine_that_is_not_connected_is_still_named() {
    let _turn = muster::testing::fresh_session();
    let machines = Machines::new();
    machines.start(OFF);
    machines.signal_far(libc::SIGKILL);
    until(
        "the machine to be reported as gone",
        || sync().problem == "Muster is not connected to it.",
        || format!("{:?}", sync()),
    );
}

#[test]
fn an_app_that_keeps_no_records_copies_none() {
    let _turn = muster::testing::fresh_session();
    assert_ok(&answer(request::Payload::Startup(Startup::default())));
    let refused = answer(request::Payload::SyncTelemetry(SyncTelemetry {}));
    let Some(response::Payload::Failure(failure)) = refused.payload else { panic!("{refused:?}") };
    assert!(failure.reason.contains("keeps no usage records"), "{}", failure.reason);
}

fn names(files: &[(String, Vec<u8>)]) -> Vec<String> {
    files.iter().map(|(name, _)| name.clone()).collect()
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// What came of the one SSH machine.
fn sync() -> TelemetrySyncedMachine {
    let answered = answer(request::Payload::SyncTelemetry(SyncTelemetry {}));
    let Some(response::Payload::TelemetrySynced(mut synced)) = answered.payload else {
        panic!("{answered:?}");
    };
    assert_eq!(synced.machines.len(), 1, "{synced:?}");
    synced.machines.remove(0)
}

fn everything_under(directory: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { found.extend(everything_under(&path)) } else { found.push(path) }
    }
    found
}

struct Machines {
    laptop: Daemon,
    far: Daemon,
    config: PathBuf,
}

impl Machines {
    fn new() -> Machines {
        // No bridge runs here, and a pane waiting for one would raise a problem of its own.
        muster::testing::set_typeable_deadline(Duration::ZERO);
        let far = Daemon::start_built();
        make(&mut far.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../muster-daemon/tests/fixtures/ssh-link"),
            far.root().join("ssh"),
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", far.root().display());
        let calls = far.root().join("ssh-calls").display().to_string();
        let laptop = Daemon::start_with(
            built_daemon(),
            &[("PATH", path.as_str()), ("MUSTER_TEST_SSH_LOG", calls.as_str())],
        );
        make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
        let config = laptop.muster_config();
        Machines { laptop, far, config }
    }

    fn reload(&self, settings: &str) {
        self.write(settings);
        assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig {})));
    }

    /// A window showing both machines, with `settings` in its config.
    fn start(&self, settings: &str) {
        self.write(settings);
        assert_ok(&answer(request::Payload::Startup(Startup {
            config_path: self.config.to_string_lossy().into_owned(),
            log_path: self.log().to_string_lossy().into_owned(),
            telemetry_dir: self.directory().to_string_lossy().into_owned(),
            ..Startup::default()
        })));
        assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
        until(
            "the far machine to connect",
            || {
                let asked = request::Payload::ReadWindow(muster::proto::ReadWindow::default());
                let Some(response::Payload::Window(window)) = answer(asked).payload else {
                    return false;
                };
                let mut daemons = window.daemons.iter();
                daemons.any(|held| held.daemon_id == "devenv" && held.state == "connected")
            },
            String::new,
        );
    }

    fn write(&self, settings: &str) {
        let (here, far) = (self.laptop.socket_path().display(), self.far.socket_path().display());
        let contents = format!(
            "{settings}\n[[daemon]]\nid = \"laptop\"\nsocket = \"{here}\"\n\n\
             [[daemon]]\nid = \"devenv\"\nhost = \"devenv\"\nsocket = \"{far}\"\n"
        );
        fs::write(&self.config, contents).unwrap();
    }

    fn log(&self) -> PathBuf {
        self.laptop.root().join("run.jsonl")
    }

    /// Where the app records, and copies to.
    fn directory(&self) -> PathBuf {
        self.laptop.root().join("app-telemetry")
    }

    fn far_directory(&self) -> PathBuf {
        self.far.root().join("daemon.telemetry")
    }

    /// Records what the `muster` commands over there would.
    fn far_records(&self, ts_ms: u64, events: u64) {
        let files = Files::new(&self.far_directory(), Role::Cli, "dev-test");
        for _ in 0..events {
            let event = TelemetryEvent::FeatureError {
                subsystem: Subsystem::Canvas,
                code: ErrorCode::Failed,
            };
            files.append(&Envelope::new(ts_ms, event)).unwrap();
        }
    }

    fn far_identity(&self) -> String {
        let path = self.far.socket_path().with_extension("identity");
        fs::read_to_string(path).unwrap().trim().to_string()
    }

    fn mirror(&self) -> Option<Mirror> {
        let mut mirrors = Mirror::all(&self.directory()).unwrap();
        assert!(mirrors.len() < 2, "{mirrors:?}");
        mirrors.pop()
    }

    fn copies(&self) -> Vec<(String, Vec<u8>)> {
        self.mirror().map(|mirror| contents(&mirror.directory)).unwrap_or_default()
    }

    fn far_files(&self) -> Vec<(String, Vec<u8>)> {
        contents(&self.far_directory())
    }

    fn signal_far(&self, signal: libc::c_int) {
        // SAFETY: the pid is of a daemon this test holds and has not reaped.
        let sent = unsafe { libc::kill(self.far.pid().cast_signed(), signal) };
        assert_eq!(sent, 0, "the far daemon could not be signaled");
    }
}

fn contents(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let read = |file: Held| (file.name(), fs::read(&file.path).unwrap());
    held(directory).unwrap().into_iter().map(read).collect()
}

fn answer(payload: request::Payload) -> Response {
    let reply = muster::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
