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
//! Two agents on the devenv talk in a group kept there, which nobody on the laptop has joined, and
//! the program follows the conversation and pages its history through the laptop's daemon. While
//! the link is down, one of them makes a group and posts in it, and the program sees that group and
//! its post once the link is back. The agents are this test speaking the daemon's protocol to the
//! devenv's daemon by name, over an ssh connection of the test's own that outlives the window's.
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
use muster_daemon_proto::msg_request::{self, Caller};
use muster_harness::requests::{expect, session};
use muster_harness::{Api, Control, Daemon, built_linux_daemons, daemon_data, until_within};
use muster_harness::{history, new_pane, on_pane, read_pane};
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
    let _cleaned = Finally(Box::new(|| {
        let _ = over_ssh(&host, &options, "pkill -CONT -f '[m]uster-daemon'");
        let _ = over_ssh(&host, &options, &format!("rm -rf {}", muster_ssh::quoted(&far_home)));
    }));
    let laptop = Daemon::start_built();
    let mut near_log = following(&laptop);
    let mut client = Api::connect(laptop.socket_path());
    client.subscribe(&[api::Topic::Panes, api::Topic::Machines, api::Topic::Messages]);

    let turn = muster::testing::fresh_session();
    let socket = home.join("command.sock");
    let log = home.join("muster.jsonl");
    open_a_window(&home, &socket, &log, &laptop, &host, &options);
    let link = muster_harness::requests::machine_link(&mut laptop.connect(), "devenv");
    let forwarded = PathBuf::from(link.local_socket);
    let _stopped = Finally(Box::new(|| {
        let _ = stop(&forwarded, Duration::from_secs(10));
        let _ = stop(laptop.socket_path(), Duration::from_secs(10));
    }));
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

    let (mut agents, _tunnel) = reach_the_devenv_daemon(&home, &installed, &host, &options);
    follow_a_devenv_conversation(&mut client, &mut agents);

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
    // While the devenv's daemon is stopped and the link is down, an agent there makes a group,
    // which its daemon does once it runs again, before the window links the two again.
    let mut making = None;
    let events = lose_the_answer(
        &mut client,
        lost(),
        &host,
        &options,
        Path::new(&link.control_socket),
        || {
            let later = msg_request::Request::GroupNew(msg_request::GroupNew {
                group: "later".to_string(),
                policy: None,
                paused: false,
            });
            making = Some(agents.send(msg(&named("scout"), later)));
        },
    );
    let made = answer_to(&mut agents, making.expect("sent while the daemon was stopped"));
    assert_eq!(made.outcome(), proto::Outcome::Done, "{}", made.reason);
    join(&mut agents, "scout", "later");
    say(&mut agents, "scout", "later", "while you were away");

    // The daemon reopens its SSH link. The same panes and new groups become visible.
    until_linked(&mut near_log, 2, &log);
    check_ssh_caught_up(&mut client, &devenv_machine, &shell, events);

    let again = client.ask(lost());
    assert!(
        matches!(again.outcome(), api::Outcome::AlreadySo | api::Outcome::Done),
        "{:?}",
        again.answer
    );
    let snapshot =
        Api::connect(laptop.socket_path()).subscribe(&[api::Topic::Panes]).snapshot().clone();
    let named: Vec<&api::Pane> =
        snapshot.panes.iter().filter(|pane| pane.name.as_deref() == Some("lost-answer")).collect();
    assert_eq!(named.len(), 1, "made once, whatever became of the first answer: {snapshot:?}");
    assert_eq!(snapshot.panes.iter().filter(|pane| pane.pane == shell).count(), 1);

    assert_ok(&answer(request::Payload::Quitting(muster::proto::Quitting {
        close_sessions: false,
    })));
    drop(turn);
    drop(muster::testing::fresh_session());
    read_and_make_panes_without_app(&laptop, &devenv_machine, &shell);
}

fn check_ssh_caught_up(
    client: &mut Api,
    devenv_machine: &str,
    shell: &str,
    mut heard: Vec<api::Event>,
) {
    let back = loop {
        let event = client.next_event();
        let current = source_state(&event, devenv_machine)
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
    hears(&back, client, "the group made while the link was down", |event| {
        group_made(event, "later@devenv")
    });
    assert_eq!(posts(client, "later@devenv"), ["scout@devenv: while you were away"]);
}

fn read_and_make_panes_without_app(laptop: &Daemon, devenv_machine: &str, shell: &str) {
    let mut headless = Api::connect(laptop.socket_path());
    let subscribed =
        headless.subscribe(&[api::Topic::Machines, api::Topic::Panes, api::Topic::Messages]);
    let snapshot = subscribed.snapshot();
    assert!(snapshot.panes.iter().any(|pane| pane.pane == shell));
    assert!(snapshot.groups.iter().any(|group| group.group == "later@devenv"));
    let asked = headless.ask(new_pane(api::NewPane {
        operation: "headless-devenv-shell".to_string(),
        machine: devenv_machine.to_string(),
        name: "headless-shell".to_string(),
        ..api::NewPane::default()
    }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    until_shown(&mut headless, &made(&asked).pane, "the headless shell's prompt", |text| {
        text.contains('$')
    });
}

/// Two agents on the devenv talk in a group kept there, and the laptop's client follows it.
fn follow_a_devenv_conversation(client: &mut Api, agents: &mut Control) {
    join(agents, "builder", "pair");
    join(agents, "critic", "pair");
    say(agents, "builder", "pair", "rebased");
    say(agents, "critic", "pair", "looks good");
    // The laptop is linked already, so it hears the group made and then each join.
    client.event_matching("the devenv's group, with both its members", |event| {
        let group = match &event.event {
            Some(
                api::event::Event::GroupMade(api::GroupMade { group })
                | api::event::Event::GroupChanged(api::GroupChanged { group }),
            ) => group.as_ref(),
            _ => None,
        };
        group.is_some_and(|group| {
            group.group == "pair@devenv" && group.members == ["builder@devenv", "critic@devenv"]
        })
    });
    client.event_matching("the critic's post", |event| {
        matches!(&event.event, Some(api::event::Event::Logged(logged)) if logged.group == "pair@devenv"
            && posted(logged.entry.as_ref()).is_some_and(|post| post == "critic@devenv: looks good"))
    });
    assert_eq!(
        posts(client, "pair@devenv"),
        ["builder@devenv: rebased", "critic@devenv: looks good"]
    );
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
    control: &Path,
    while_stopped: impl FnOnce(),
) -> Vec<api::Event> {
    over_ssh(host, options, "pkill -STOP -f '[m]uster-daemon'");
    let correlation = client.send(request);
    // Long enough for the request to reach the stopped daemon's socket through ssh.
    std::thread::sleep(Duration::from_secs(2));
    let ended = Command::new("ssh")
        .args(["-O", "exit", "-S"])
        .arg(control)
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
    while_stopped();
    over_ssh(host, options, "pkill -CONT -f '[m]uster-daemon'");
    events
}

/// A connection to the devenv's daemon over an ssh connection of the test's own, which the window
/// dropping its own leaves in place. The forward ends with the returned guard.
fn reach_the_devenv_daemon(
    home: &Path,
    installed: &Installed,
    host: &str,
    options: &[String],
) -> (Control, Tunnel) {
    let local = home.join("agents.sock");
    let child = Command::new("ssh")
        .args(["-N", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes"])
        .args(["-o", "StreamLocalBindUnlink=yes"])
        .args(options)
        .arg("-L")
        .arg(format!("{}:{}", local.display(), installed.socket.display()))
        .arg(host)
        .spawn()
        .expect("ssh runs");
    let tunnel = Tunnel(child);
    let deadline = Instant::now() + LAUNCH_PATIENCE;
    loop {
        if let Ok(control) = Control::try_connect(&local) {
            return (control, tunnel);
        }
        assert!(Instant::now() < deadline, "the forward to the devenv's daemon never answered");
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Tunnel(std::process::Child);

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn named(name: &str) -> Caller {
    Caller { as_name: Some(name.to_string()), ..Caller::default() }
}

fn msg(caller: &Caller, asked: msg_request::Request) -> proto::request::Service {
    proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(caller.clone()),
        request: Some(asked),
    })
}

fn join(agents: &mut Control, name: &str, group: &str) {
    let asked = msg_request::Request::Join(msg_request::Join {
        name: Some(name.to_string()),
        group: Some(group.to_string()),
    });
    expect(agents, msg(&named(name), asked), proto::Outcome::Done);
}

/// Posts as `author`, reading first as an agent does, or the daemon holds the post until it has.
fn say(agents: &mut Control, author: &str, group: &str, body: &str) {
    let read = msg_request::Request::Read(msg_request::Read { group: None, ..Default::default() });
    expect(agents, msg(&named(author), read), proto::Outcome::Done);
    let post = msg_request::Request::Post(msg_request::Post {
        group: Some(group.to_string()),
        body: body.to_string(),
        ..msg_request::Post::default()
    });
    expect(agents, msg(&named(author), post), proto::Outcome::Done);
}

fn answer_to(agents: &mut Control, id: u64) -> proto::Answer {
    loop {
        match agents.next_message(LAUNCH_PATIENCE) {
            Some(proto::control_message::Message::Answer(answer)) if answer.id == id => {
                return answer;
            }
            Some(_) => {}
            None => panic!("request {id} to the devenv's daemon was never answered"),
        }
    }
}

fn group_made(event: &api::Event, name: &str) -> bool {
    matches!(&event.event, Some(api::event::Event::GroupMade(made))
        if made.group.as_ref().is_some_and(|group| group.group == name))
}

/// The first event in `already` that `matches`, or else the next one `client` hears.
fn hears(
    already: &[api::Event],
    client: &mut Api,
    what: &str,
    matches: impl Fn(&api::Event) -> bool,
) -> api::Event {
    match already.iter().find(|event| matches(event)) {
        Some(event) => event.clone(),
        None => client.event_matching(what, matches),
    }
}

fn posted(entry: Option<&api::Entry>) -> Option<String> {
    match entry.and_then(|entry| entry.what.as_ref()) {
        Some(api::entry::What::Post(post)) => Some(format!("{}: {}", post.author, post.body)),
        _ => None,
    }
}

/// The posts of `group` as the laptop's daemon pages them.
fn posts(client: &mut Api, group: &str) -> Vec<String> {
    let asked = client.ask(history(group, 0, 0));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    asked.page().entries.iter().filter_map(|entry| posted(Some(entry))).collect()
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
            daemon_data_path: daemon_data().to_string(),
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
