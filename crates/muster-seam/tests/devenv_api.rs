//! A program connected to the laptop's daemon sees and drives the devenv's panes (MIP-10,
//! section 6), over the link a window holds between the two daemons.
//!
//! The program is this test speaking the API to the laptop's daemon alone. It sees the devenv's
//! daemon and its panes, named by that daemon's identity, makes a shell there, types into it and
//! reads it back. Then the devenv's daemon is stopped mid-request and the ssh connection dropped,
//! so the request has crossed and its answer cannot come back: the answer is UNKNOWN, the devenv's
//! panes read unreachable, and once the window links the two again, asking with the same operation
//! id makes nothing twice. Nothing from the dropped link reaches the program twice.
//!
//! Out of the default gate, and marked `#[ignore]` to keep it there: it needs the devenv
//! container (`docs/testing.md`), which `./dev --ssh` brings up. Its own binary because it points
//! `MUSTER_HOME` at a scratch home before anything reads it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use muster::proto::{
    OpenWindow, ReadWindow, Request, Response, Startup, Window, request, response,
};
use muster_api as api;
use muster_daemon_client::launch::stop;
use muster_daemon_client::remote::Installed;
use muster_daemon_proto as proto;
use muster_daemon_proto::launch::LAUNCH_PATIENCE;
use muster_harness::requests::{expect, session};
use muster_harness::{Api, Control, DAEMON_DATA, Daemon, built_linux_daemons, until_within};
use muster_harness::{new_pane, on_pane, read_pane};
use muster_ssh::remote_environment;
use prost::Message;

/// Where the container is and how to reach it, from `./dev --ssh`.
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

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_program_on_the_laptop_sees_and_drives_a_devenv_pane_and_a_dropped_link_answers_unknown() {
    let home = scratch_home();
    let (host, options) = devenv();
    let far = remote_environment(&host, &options).unwrap();
    let installed = Installed::on(&far).expect("the container has a HOME");
    let far_home = installed
        .directory
        .parent()
        .and_then(Path::parent)
        .expect("under ~/.muster")
        .to_string_lossy()
        .into_owned();
    let forwarded = std::env::temp_dir().join(format!("muster-{}-devenv.sock", std::process::id()));
    let _cleaned = Finally(Box::new(|| {
        let _ = over_ssh(&host, &options, "pkill -CONT -f '[m]uster-daemon'");
        let _ = over_ssh(&host, &options, &format!("rm -rf {}", muster_ssh::quoted(&far_home)));
    }));
    let _stopped = Finally(Box::new(|| {
        let _ = stop(&forwarded, Duration::from_secs(10));
    }));
    let laptop = Daemon::start_built();
    let mut near_log = following(&laptop);
    let mut client = Api::connect(laptop.socket_path());
    client.subscribe(&[api::Topic::Panes, api::Topic::Machines]);

    let turn = muster::testing::fresh_session();
    let socket = home.join("command.sock");
    let log = home.join("muster.jsonl");
    open_a_window(&home, &socket, &log, &laptop, &host, &options);
    until_linked(&mut near_log, 1, &log);

    // The devenv's daemon, as the laptop's API names it.
    let machine = client.event_matching("the devenv's machine", |event| {
        matches!(&event.event, Some(api::event::Event::MachineChanged(_)))
    });
    let Some(api::event::Event::MachineChanged(changed)) = machine.event else { unreachable!() };
    let changed = changed.machine.unwrap();
    assert_eq!(changed.name, "devenv", "named as the window's config names it");
    let devenv_machine = changed.source.unwrap().daemon;
    until_machine(&mut client, &devenv_machine, api::SourceState::Current);

    let shell = drive_a_devenv_shell(&mut client, &devenv_machine);

    // The devenv's daemon is stopped, a pane.new crosses to it, and the ssh connection drops
    // before it can answer: the request may have happened, so its answer is unknown.
    let lost = || {
        new_pane(api::NewPane {
            operation: "lost-answer".to_string(),
            machine: devenv_machine.clone(),
            name: "lost-answer".to_string(),
            ..api::NewPane::default()
        })
    };
    let events = lose_the_answer(&mut client, lost(), &host, &options);

    // The window's ssh comes back on its own, and the link with it. Its panes were unreachable
    // meanwhile, and are current again.
    until_linked(&mut near_log, 2, &log);
    let mut heard = events;
    let back = loop {
        let event = client.next_event();
        let current = source_state(&event, &devenv_machine)
            .is_some_and(|status| status.state() == api::SourceState::Current);
        heard.push(event);
        if current {
            break heard;
        }
    };
    let unreachable = back.iter().filter_map(pane_in).any(|pane| {
        pane.pane == shell
            && pane.state() == api::PaneState::Unreachable
            && pane.source.as_ref().is_some_and(|source| source.daemon == devenv_machine)
    });
    assert!(unreachable, "the devenv shell read unreachable while the link was down: {back:?}");
    let appeared_again = back.iter().any(|event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == shell))
    });
    assert!(!appeared_again, "the shell the program held already appeared again: {back:?}");

    let again = client.ask(lost());
    assert!(
        matches!(again.outcome(), api::Outcome::AlreadySo | api::Outcome::Done),
        "{:?}",
        again.answer
    );
    let snapshot =
        Api::connect(laptop.socket_path()).subscribe(&[api::Topic::Panes]).snapshot().clone();
    let named: Vec<&api::Pane> =
        snapshot.panes.iter().filter(|pane| pane.name == "lost-answer").collect();
    assert_eq!(named.len(), 1, "made once, whatever became of the first answer: {snapshot:?}");
    assert_eq!(snapshot.panes.iter().filter(|pane| pane.pane == shell).count(), 1);

    let _ = stop(&forwarded, Duration::from_secs(10));
    drop(turn);
    drop(muster::testing::fresh_session());
}

/// Makes a shell on the devenv through the laptop's daemon, types into it and reads it back.
fn drive_a_devenv_shell(client: &mut Api, devenv_machine: &str) -> String {
    let asked = client.ask(new_pane(api::NewPane {
        operation: "devenv-shell".to_string(),
        machine: devenv_machine.to_string(),
        name: "remote-shell".to_string(),
        ..api::NewPane::default()
    }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let shell = made(&asked).pane;
    let seen = asked.events.iter().filter_map(pane_in).find(|pane| pane.pane == shell);
    let seen = seen.expect("the devenv pane reached the laptop's view before the answer");
    assert_eq!(seen.source.as_ref().unwrap().daemon, devenv_machine);
    until_shown(client, &shell, "the devenv shell's prompt", |text| text.contains('$'));
    let typed = client.ask(on_pane(api::pane_request::Request::Send(api::SendToPane {
        pane: shell.clone(),
        text: "echo remote-$((6*7))".to_string(),
        enter: true,
        confirm: true,
        ..api::SendToPane::default()
    })));
    assert_eq!(typed.outcome(), api::Outcome::Done, "{:?}", typed.answer);
    until_shown(client, &shell, "the devenv shell to print what the laptop sent it", |text| {
        text.lines().any(|row| row.trim_end() == "remote-42")
    });
    shell
}

/// Stops the devenv's daemons, sends `request` to it through the laptop's, and drops the ssh
/// connection once the request has had time to cross, so its answer cannot come back. Checks
/// that the answer is unknown, starts the daemons again, and returns the events that came
/// before the answer.
fn lose_the_answer(
    client: &mut Api,
    request: api::request::Request,
    host: &str,
    options: &[String],
) -> Vec<api::Event> {
    over_ssh(host, options, "pkill -STOP -f '[m]uster-daemon'");
    let correlation = client.send(request);
    // Long enough for the request to reach the stopped daemon's socket through ssh.
    std::thread::sleep(Duration::from_secs(2));
    let control = std::env::temp_dir().join(format!("muster-{}-devenv.ctl", std::process::id()));
    let ended = Command::new("ssh")
        .args(["-O", "exit", "-S"])
        .arg(&control)
        .arg(host)
        .output()
        .expect("ssh runs");
    assert!(ended.status.success(), "the master would not leave: {ended:?}");
    let mut events = Vec::new();
    let answer = loop {
        match client.next_message(LAUNCH_PATIENCE) {
            Some(api::daemon_message::Message::Answer(answer))
                if answer.correlation == correlation =>
            {
                break answer;
            }
            Some(api::daemon_message::Message::Event(event)) => events.push(event),
            other => panic!("waiting for the lost request's answer, the daemon sent {other:?}"),
        }
    };
    assert_eq!(answer.outcome(), api::Outcome::Unknown, "{answer:?}");
    over_ssh(host, options, "pkill -CONT -f '[m]uster-daemon'");
    events
}

/// Reads `pane` through `client` until `shows` holds of its text.
fn until_shown(client: &mut Api, pane: &str, what: &str, shows: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + LAUNCH_PATIENCE;
    loop {
        let text = client.ask(read_pane(pane, None)).pane_text().text.clone();
        if shows(&text) {
            return;
        }
        assert!(Instant::now() < deadline, "{what} within {LAUNCH_PATIENCE:?}; it shows:\n{text}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn made(asked: &muster_harness::ApiAsked) -> api::MadePane {
    match &asked.answer.detail {
        Some(api::answer::Detail::Made(made)) => made.clone(),
        _ => panic!("the answer names no pane: {:?}", asked.answer),
    }
}

fn pane_in(event: &api::Event) -> Option<&api::Pane> {
    match &event.event {
        Some(
            api::event::Event::PaneAppeared(api::PaneAppeared { pane })
            | api::event::Event::PaneChanged(api::PaneChanged { pane }),
        ) => pane.as_deref(),
        _ => None,
    }
}

fn source_state(event: &api::Event, machine: &str) -> Option<api::SourceStatus> {
    match &event.event {
        Some(api::event::Event::SourceChanged(api::SourceChanged { status: Some(status) }))
            if status.source.as_ref().is_some_and(|source| source.daemon == machine) =>
        {
            Some(status.clone())
        }
        _ => None,
    }
}

fn until_machine(client: &mut Api, machine: &str, state: api::SourceState) {
    client.event_matching(&format!("{machine} to read {state:?}"), |event| {
        source_state(event, machine).is_some_and(|status| status.state() == state)
    });
}

fn following(daemon: &Daemon) -> Control {
    let mut logging = daemon.connect();
    let follow = proto::session_request::Request::FollowLog(proto::session_request::FollowLog {
        after: None,
    });
    expect(&mut logging, session(follow), proto::Outcome::Done);
    logging
}

/// Waits for the laptop's daemon to have linked to the devenv's `times` times in all.
fn until_linked(near_log: &mut Control, times: usize, log: &Path) {
    let lines = near_log.logged_times_until("msg.peer.linked", times, LAUNCH_PATIENCE * 2);
    let count = lines.iter().filter(|line| line.line.contains("msg.peer.linked")).count();
    assert_eq!(
        count,
        times,
        "the window linked the laptop's daemon to the devenv's; the window's log is {}",
        log.display()
    );
}

/// Opens a window configured with the laptop's daemon and the devenv's.
fn open_a_window(
    home: &Path,
    socket: &Path,
    log: &Path,
    laptop: &Daemon,
    host: &str,
    options: &[String],
) {
    let config = home.join("config.toml");
    let quoted: Vec<String> = options.iter().map(|option| format!("{option:?}")).collect();
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = \"local\"\nsocket = {:?}\n\n\
             [[daemon]]\nid = \"devenv\"\nhost = {host:?}\nssh_options = [{}]\n",
            laptop.socket_path().to_string_lossy(),
            quoted.join(", ")
        ),
    )
    .expect("the config can be written");
    for payload in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            daemon_data_path: DAEMON_DATA.to_string(),
            remote_daemons_path: built_linux_daemons().to_string_lossy().into_owned(),
            log_path: log.to_string_lossy().into_owned(),
            command_socket_path: socket.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        assert_ok(&answer(payload));
    }
    until_within(
        "the window to attach both daemons",
        LAUNCH_PATIENCE * 2,
        || {
            let window = read_window(socket);
            ["local", "devenv"].iter().all(|id| {
                window
                    .daemons
                    .iter()
                    .any(|machine| machine.daemon_id == *id && machine.state == "connected")
            })
        },
        || format!("It shows {:?}. The window's log is {}", read_window(socket), log.display()),
    );
}

fn read_window(socket: &Path) -> Window {
    use muster::proto::frame::{LARGEST_MESSAGE, read_frame, write_frame};
    let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("the window listens");
    let asking = Request::new(request::Payload::ReadWindow(ReadWindow::default()));
    write_frame(&mut stream, &asking.encode_to_vec()).expect("the window takes a request");
    let reply = read_frame(&mut stream, LARGEST_MESSAGE).expect("the window answers it");
    match Response::decode(reply.as_slice()).expect("an answer this build knows").payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("the window answered a ReadWindow with {other:?}"),
    }
}

/// A shell script on the devenv over a connection of its own, since the window's may be gone.
fn over_ssh(host: &str, options: &[String], script: &str) -> String {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(options)
        .arg(host)
        .arg("sh")
        .arg("-c")
        .arg(muster_ssh::quoted(script))
        .output()
        .expect("ssh runs");
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Runs its closure when dropped, so the container is left as it was found even when an
/// assertion fails.
struct Finally<'a>(Box<dyn Fn() + 'a>);

impl Drop for Finally<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// A home this test owns, so nothing here can resolve to a real one.
fn scratch_home() -> PathBuf {
    let path = PathBuf::from(format!("/tmp/muster-test/devenv-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("the harness root should be writable");
    // SAFETY: the first thing the one test here does, so no thread of this binary has read the
    // environment yet. The seam reads it on the first request rather than at load.
    unsafe {
        std::env::set_var("MUSTER_HOME", &path);
    }
    path
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(muster::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

fn assert_ok(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the window refused: {}", failure.reason);
    }
}
