//! Warning about an SSH machine that is slow to answer, and reconnecting it from the window. The
//! far machine is a second daemon here, behind the stand-in `ssh` the daemon's suite uses.
//!
//! The far daemon answers at once, so it is made slow by a limit of 0 ms, or by stopping it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    Event, Machine, OpenWindow, Problem, ProblemsChanged, ReadWindow, ReconnectSsh, ReloadConfig,
    Request, Response, RunAction, Startup, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Daemon, built_daemon, until};

const SLOW_AT_ONCE: &str =
    "[ssh_latency]\nwarn_above_ms = 0\nclear_below_ms = 0\nmeasure_every_seconds = 1\n";
const AS_SHIPPED: &str = "[ssh_latency]\nmeasure_every_seconds = 1\n";
const OFF: &str = "[ssh_latency]\nmeasure_every_seconds = 0\n";

#[test]
fn a_machine_over_the_limit_is_warned_about_until_the_limit_is_raised() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start(SLOW_AT_ONCE);
    let warned = until_warned();
    machines.reload(SLOW_AT_ONCE);
    assert!(warning().is_some(), "saving the file with the same limits took the warning down");
    assert_eq!(warned.severity, "warning", "a slow machine is no reason to open a closed sidebar");
    assert!(warned.detail.starts_with("devenv has been slow to answer"), "{}", warned.detail);
    let remedy = warned.remedy.expect("ssh could not be timed, so reconnecting may help");
    assert_eq!(remedy.title, "Reconnect SSH");
    assert_eq!(
        remedy.request.and_then(|request| request.payload),
        Some(request::Payload::ReconnectSsh(ReconnectSsh { daemon_id: "devenv".into() }))
    );
    // A round trip that took longer than a measurement may, on a busy machine, has no time, and
    // the next one that is answered does.
    until("the window to say what it measured", || devenv().round_trip_ms.is_some(), said);

    machines.reload(AS_SHIPPED);
    assert!(warning().is_none(), "still warned by the old limit: {:?}", warning());
}

#[test]
fn a_daemon_that_stops_answering_is_warned_about_until_it_answers_again() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start(AS_SHIPPED);

    // Once the window has caught up with a machine it has just reached, which asks its daemon things.
    until("the first answer to be timed", || devenv().round_trip_ms.is_some(), said);
    machines.signal_far(libc::SIGSTOP);
    until_warned();
    assert_eq!(devenv().round_trip_ms, None, "an answer that never came has no time");

    machines.signal_far(libc::SIGCONT);
    until("the warning to clear once the machine is quick", || warning().is_none(), said);
}

#[test]
fn turning_measuring_off_takes_the_warning_with_it() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start(SLOW_AT_ONCE);
    until_warned();

    machines.reload(OFF);

    assert!(warning().is_none(), "still warned: {:?}", warning());
    assert_eq!(devenv().round_trip_ms, None, "a time nothing keeps up to date is still shown");
}

/// From a pane on this machine, with one SSH machine attached, it is that one.
#[test]
fn reconnecting_opens_one_new_connection_and_the_machine_comes_back() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start(SLOW_AT_ONCE);
    until_warned();
    assert_eq!(machines.connections(), 1);

    assert_ok(&answer(request::Payload::ReconnectSsh(ReconnectSsh::default())));

    until_connected_over(&machines, 2);

    assert_ok(&answer(request::Payload::RunAction(RunAction {
        action: "core.reconnect_ssh".to_string(),
        pane: "p1devenv00".to_string(),
        ..RunAction::default()
    })));
    until_connected_over(&machines, 3);
}

pub(crate) struct Machines {
    laptop: Daemon,
    far: Daemon,
    config: PathBuf,
}

impl Machines {
    /// A window showing both machines, with `limits` at the top of its config.
    pub(crate) fn start(limits: &str) -> Machines {
        Machines::start_with(limits, &[])
    }

    /// [`Machines::start`], with more in the far daemon's environment.
    pub(crate) fn start_with(limits: &str, far_environment: &[(&str, &str)]) -> Machines {
        // No bridge runs here, and a pane waiting for one would raise a problem of its own.
        zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
        *PROBLEMS.lock().unwrap() = None;
        let mut far_environment = far_environment.to_vec();
        far_environment.push(("ZENO_DAEMON_TEST_TYPES", "1"));
        let far = Daemon::start_with(built_daemon(), &far_environment);
        make(&mut far.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../zeno-daemon/tests/fixtures/ssh-link"),
            far.root().join("ssh"),
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", far.root().display());
        let calls = far.root().join("ssh-calls").display().to_string();
        let laptop = Daemon::start_with(
            built_daemon(),
            &[("PATH", path.as_str()), ("ZENO_TEST_SSH_LOG", calls.as_str())],
        );
        make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
        let config = laptop.zeno_config();
        let machines = Machines { laptop, far, config };
        machines.write(limits);

        zeno::ffi::zeno_set_event_callback(Some(observe));
        assert_ok(&answer(request::Payload::Startup(Startup {
            config_path: machines.config.to_string_lossy().into_owned(),
            ..Startup::default()
        })));
        assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
        until("the far machine to connect", || devenv().state == "connected", said);
        machines
    }

    fn write(&self, limits: &str) {
        let blocks = |id: &str, host: &str, socket: &Path| {
            format!("\n[[daemon]]\nid = {id:?}\n{host}socket = \"{}\"\n", socket.display())
        };
        let contents = limits.to_string()
            + &blocks("laptop", "", self.laptop.socket_path())
            + &blocks("devenv", "host = \"devenv\"\n", self.far.socket_path());
        std::fs::write(&self.config, contents).unwrap();
    }

    pub(crate) fn reload(&self, limits: &str) {
        self.write(limits);
        assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    }

    /// Takes the SSH machine out of the config.
    pub(crate) fn forget_far(&self) {
        let contents = std::fs::read_to_string(&self.config).unwrap();
        let far = contents.rfind("\n[[daemon]]").unwrap();
        std::fs::write(&self.config, &contents[..far]).unwrap();
        assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    }

    /// Puts a pane type in the person's own `panes/`, which each daemon is then sent.
    pub(crate) fn add_type(&self, name: &str, text: &str) {
        let panes = self.config.parent().unwrap().join("panes");
        std::fs::create_dir_all(&panes).unwrap();
        std::fs::write(panes.join(format!("{name}.lua")), text).unwrap();
        self.reload("");
    }

    pub(crate) fn laptop(&self) -> &Daemon {
        &self.laptop
    }

    /// The daemon on the SSH machine.
    pub(crate) fn far(&self) -> &Daemon {
        &self.far
    }

    fn signal_far(&self, signal: libc::c_int) {
        // SAFETY: the pid is of a daemon this test holds and has not reaped.
        let sent = unsafe { libc::kill(self.far.pid().cast_signed(), signal) };
        assert_eq!(sent, 0, "the far daemon could not be signaled");
    }

    /// How many times ssh has been asked to connect.
    fn connections(&self) -> usize {
        std::fs::read_to_string(self.far.root().join("ssh-calls")).unwrap().lines().count()
    }
}

fn devenv() -> Machine {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        panic!("the core did not describe its window");
    };
    let machine = window.daemons.into_iter().find(|machine| machine.daemon_id == "devenv");
    machine.unwrap_or_default()
}

fn until_connected_over(machines: &Machines, connections: usize) {
    until(
        "another connection, with the machine connected over it",
        || machines.connections() == connections && devenv().state == "connected",
        || format!("{} connections, {:?}", machines.connections(), devenv()),
    );
}

/// What to print when a wait for either gives up.
fn said() -> String {
    format!("{:?}, warned {:?}", devenv(), warning())
}

fn until_warned() -> Problem {
    until("the warning that the machine is slow", || warning().is_some(), said);
    warning().unwrap()
}

fn warning() -> Option<Problem> {
    let problems = PROBLEMS.lock().unwrap();
    let mut problems = problems.iter().flat_map(|changed| &changed.problems);
    problems.find(|problem| problem.key == "ssh-slow:devenv").cloned()
}

static PROBLEMS: Mutex<Option<ProblemsChanged>> = Mutex::new(None);

extern "C" fn observe(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::ProblemsChanged(problems)) = event.payload {
        *PROBLEMS.lock().unwrap() = Some(problems);
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
