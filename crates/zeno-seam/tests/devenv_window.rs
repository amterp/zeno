//! A program in a devenv pane drives the window that pane is drawn in.
//!
//! The window forwards its socket to the devenv over the local daemon’s SSH master, and
//! tells every pane it makes there where that socket answers. So `zeno pane new` typed into a
//! devenv pane makes a pane in the laptop's window, exactly as it does in a laptop pane.
//!
//! Out of the default gate, and marked `#[ignore]` to keep it there: it needs the devenv
//! container (`docs/testing.md`), which `./dev --ssh` brings up. Its own binary because it points
//! `ZENO_HOME` at a scratch home before anything reads it, so the window's state files are
//! this test's rather than the developer's.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use prost::Message;
use zeno::proto::frame::{LARGEST_MESSAGE, read_frame, write_frame};
use zeno::proto::{
    CreateTab, OpenWindow, Quitting, ReadPane, ReadWindow, Request, Response, SendToPane, Startup,
    Window, request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_client::launch::stop;
use zeno_daemon_client::remote::Installed;
use zeno_daemon_proto::launch::LAUNCH_PATIENCE;
use zeno_harness::{built_linux_daemons, daemon_data, until_some, until_within};
use zeno_ssh::remote_environment;

#[path = "devenv_window/remote_cli.rs"]
mod remote_cli;

/// Where the container is and how to reach it, from `./dev --ssh`.
fn devenv() -> (String, Vec<String>) {
    let host = std::env::var("ZENO_DEVENV_HOST").expect(
        "ZENO_DEVENV_HOST is unset, so this test has no machine to talk to. Run it through \
         ./dev --ssh, which starts the container and sets it.",
    );
    let options = std::env::var("ZENO_DEVENV_SSH_OPTIONS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    (host, options)
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_devenv_pane_drives_the_window_it_is_drawn_in() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let far = remote_environment(&host, &options).unwrap();
    let installed = Installed::on(&far).expect("the container has a HOME");
    let far_home = installed
        .directory
        .parent()
        .and_then(Path::parent)
        .expect("under ~/.zeno")
        .to_string_lossy()
        .into_owned();
    let _cleaned = Finally(Box::new(|| {
        let _ = over_ssh(&host, &options, &format!("rm -rf {}", zeno_ssh::quoted(&far_home)));
    }));

    let socket = home.join("command.sock");
    let log = home.join("zeno.jsonl");
    open_a_window(&home, &socket, &log, &host, &options, "");
    let _stopped = stop_window(&home);

    let (first, callsign) = a_tab_on_the_devenv(&socket, &log);
    let near = zeno_daemon_proto::install::socket_path(&home);
    let link =
        zeno_harness::requests::machine_link(&mut zeno_harness::Control::connect(&near), "devenv");
    until_shows(&socket, &log, "the tab it made", |window| on_devenv(window).contains(&first));

    // The laptop's side, as it was before any of this: a caller here reaches a devenv pane.
    type_into(&socket, &first, "echo said=$((40+2)).");
    until_within(
        "a read from the laptop to show what was typed into the devenv pane",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &first).contains("said=42."),
        || format!("It shows:\n{}", read_pane(&socket, &first)),
    );

    // The devenv's side: its own `zeno`, run in the pane, makes a pane in this window.
    let before = on_devenv(&read_window(&socket)).len();
    type_into(&socket, &first, "~/.zeno/bin/zeno pane new; echo made=$?.");
    until_shows(&socket, &log, "the pane the devenv pane asked for", |window| {
        on_devenv(window).len() == before + 1
    });
    until_within(
        "`zeno` in the devenv pane to say it succeeded",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &first).contains("made=0."),
        || format!("It shows:\n{}", read_pane(&socket, &first)),
    );

    the_daemon_answers_only_for_a_window_that_does_not(
        &socket,
        &host,
        &options,
        &installed,
        (&first, &callsign),
    );

    // The connection drops and comes back, and the same pane can still reach the window. What it
    // was told is a path on the devenv, and the reopened master forwards the window there again.
    let forwarded = forwarded_window_paths(&log).len();
    let ended = Command::new("ssh")
        .arg("-O")
        .arg("exit")
        .arg("-S")
        .arg(&link.control_socket)
        .arg(&host)
        .output()
        .expect("ssh runs");
    assert!(ended.status.success(), "the master would not leave: {ended:?}");
    until_within(
        "the tunnel to reopen and forward the window again",
        LAUNCH_PATIENCE,
        || forwarded_window_paths(&log).len() > forwarded,
        || format!("The window's log is {}", log.display()),
    );
    // The daemon's own connection rides the same master and comes back on its own schedule,
    // and typing into the pane needs it.
    until_shows(&socket, &log, "the devenv connected again", |window| {
        window
            .daemons
            .iter()
            .any(|machine| machine.daemon_id == "devenv" && machine.state == "connected")
    });
    let before = on_devenv(&read_window(&socket)).len();
    type_into(&socket, &first, "~/.zeno/bin/zeno pane new; echo again=$?.");
    until_shows(&socket, &log, "the pane asked for after the reconnect", |window| {
        on_devenv(window).len() == before + 1
    });

    let control = restart_implicit_coordinator(&near, &log);
    quitting_keeps_the_master(Path::new(&control), &host);

    let paths = forwarded_window_paths(&log);
    let window_socket = paths.last().expect("the window had forwarded its socket");
    let gone = over_ssh(
        &host,
        &options,
        &format!("test ! -e {} && echo gone", zeno_ssh::quoted(window_socket)),
    );
    assert_eq!(gone.trim(), "gone", "could not verify removal of {window_socket}");
}

fn restart_implicit_coordinator(near: &Path, log: &Path) -> String {
    let near_instance = zeno_harness::Control::connect(near).welcome().instance;
    stop(near, Duration::from_secs(10)).expect("the scratch coordinator stops");
    until_within(
        "the window to restart its implicit coordinator",
        LAUNCH_PATIENCE * 2,
        || {
            zeno_daemon_client::dial(near, zeno_daemon_proto::ConnectionKind::Control, "test")
                .is_ok_and(|(_, welcome)| welcome.instance != near_instance)
        },
        || format!("The window's log is {}", log.display()),
    );
    zeno_harness::requests::machine_link(&mut zeno_harness::Control::connect(near), "devenv")
        .control_socket
}

/// A tab on the devenv's daemon, made through the window: its pane's id and callsign.
fn a_tab_on_the_devenv(socket: &Path, log: &Path) -> (String, String) {
    until_shows(socket, log, "the devenv connected before making its first tab", |window| {
        window
            .daemons
            .iter()
            .any(|machine| machine.daemon_id == "devenv" && machine.state == "connected")
    });
    let reply = dialed(
        socket,
        request::Payload::CreateTab(CreateTab {
            daemon_id: "devenv".into(),
            take_focus: true,
            ..CreateTab::default()
        }),
    );
    match reply.payload {
        Some(response::Payload::Made(made)) => (made.pane_id, made.callsign),
        other => panic!("CreateTab answered {other:?}. The window's log is {}", log.display()),
    }
}

/// Quits the app while leaving the sessions and the daemon's SSH master running.
fn quitting_keeps_the_master(control: &Path, host: &str) {
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));
    let checked = Command::new("ssh")
        .arg("-O")
        .arg("check")
        .arg("-S")
        .arg(control)
        .arg(host)
        .output()
        .expect("ssh runs");
    assert!(
        checked.status.success(),
        "the daemon's ssh master stopped with the window: {checked:?}"
    );
}

/// A devenv pane's `zeno window` is answered by the window while the window answers there. A
/// pane whose `$ZENO_SOCKET` names a window of this Zeno that has quit - Zeno relaunched -
/// is answered by the window open now, which forwards beside it; and one naming a window no
/// window of this Zeno is beside is answered by the devenv's own daemon, whose listing names
/// the pane by its `callsign`.
fn the_daemon_answers_only_for_a_window_that_does_not(
    socket: &Path,
    host: &str,
    options: &[String],
    installed: &Installed,
    (first, callsign): (&str, &str),
) {
    // With the window answering there, it answers rather than the devenv's daemon: its
    // listing is a window's, not headed by the daemon that answered in a window's place.
    type_into(
        socket,
        first,
        "echo daemon=$(~/.zeno/bin/zeno window | grep -c 'no window answered').",
    );
    until_within(
        "`zeno window` in the devenv pane to be answered",
        LAUNCH_PATIENCE,
        || read_pane(socket, first).contains("daemon=0."),
        || format!("It shows:\n{}", read_pane(socket, first)),
    );
    // A window of this Zeno that has quit: the window open now answers, and a change from the
    // pane reaches it.
    let daemons = installed.socket.parent().expect("a socket is in a directory");
    let install = installed.socket.file_stem().expect("a socket has a name").to_string_lossy();
    let relaunched = daemons.join(format!("window-{install}-wgone.sock"));
    let said = over_ssh(
        host,
        options,
        &format!(
            "export ZENO_SOCKET={} ZENO_DAEMON_SOCKET={} ZENO_PANE={first}; \
             ~/.zeno/bin/zeno window | grep -c 'no window answered'; \
             ~/.zeno/bin/zeno pane rename 'reached'; echo renamed=$?.",
            zeno_ssh::quoted(&relaunched.to_string_lossy()),
            zeno_ssh::quoted(&installed.socket.to_string_lossy()),
        ),
    );
    assert!(
        said.starts_with('0') && said.contains("renamed=0."),
        "a pane whose window relaunched did not reach the window open now: {said}"
    );

    // A window of another Zeno forwarding here, or none: the devenv's own daemon answers.
    let gone = daemons.join("window-another-install-wgone.sock");
    let said = over_ssh(
        host,
        options,
        &format!(
            "export ZENO_SOCKET={} ZENO_DAEMON_SOCKET={}; ~/.zeno/bin/zeno window; \
             ~/.zeno/bin/zeno pane read --pane {first}",
            zeno_ssh::quoted(&gone.to_string_lossy()),
            zeno_ssh::quoted(&installed.socket.to_string_lossy()),
        ),
    );
    assert!(
        said.contains("no window answered; the zeno-daemon at")
            && said.lines().any(|row| row.split_whitespace().next() == Some(callsign)),
        "with its window gone, a devenv pane's `zeno window` is answered by its daemon: {said}"
    );
    assert!(said.contains("said=42."), "and `pane read` reads the pane from there: {said}");
}

fn open_a_window(
    home: &Path,
    socket: &Path,
    log: &Path,
    host: &str,
    options: &[String],
    config_prefix: &str,
) {
    let config = home.join("config.toml");
    let quoted: Vec<String> = options.iter().map(|option| format!("{option:?}")).collect();
    std::fs::write(
        &config,
        format!(
            "{config_prefix}\n[[daemon]]\nid = \"devenv\"\nhost = {host:?}\nssh_options = [{}]\n",
            quoted.join(", ")
        ),
    )
    .expect("the config can be written");
    for payload in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            daemon_path: zeno_harness::built_daemon().to_string_lossy().into_owned(),
            daemon_data_path: daemon_data().to_string(),
            remote_daemons_path: built_linux_daemons().to_string_lossy().into_owned(),
            log_path: log.to_string_lossy().into_owned(),
            command_socket_path: socket.to_string_lossy().into_owned(),
            daemon_records_path: home.join("records").to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        assert_ok(&answer(payload));
    }
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn an_image_upload_crosses_ssh_before_the_panes_held_input() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let socket = home.join("command.sock");
    let log = home.join("image-paste.jsonl");
    open_a_window(&home, &socket, &log, &host, &options, "");
    let _stopped = stop_window(&home);
    let (pane, _) = a_tab_on_the_devenv(&socket, &log);
    let near = zeno_daemon_proto::install::socket_path(&home);
    let link =
        zeno_harness::requests::machine_link(&mut zeno_harness::Control::connect(&near), "devenv");
    until_shows(&socket, &log, "the remote image destination", |window| {
        on_devenv(window).contains(&pane)
    });
    let heard = format!("/tmp/zeno-image-input-{}", std::process::id());
    type_into(&socket, &pane, &format!("stty raw -echo; echo IMAGE_READY; cat > {heard}"));
    until_within(
        "the remote pane to capture input",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &pane).lines().any(|line| line.trim() == "IMAGE_READY"),
        || read_pane(&socket, &pane),
    );
    let prepared = dialed(
        &socket,
        request::Payload::PrepareImagePaste(zeno::proto::PrepareImagePaste::default()),
    );
    let Some(response::Payload::ImagePastePrepared(prepared)) = prepared.payload else {
        panic!("preparing the remote image answered {prepared:?}");
    };
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(5 << 20, 0x55);
    std::thread::scope(|scope| {
        let sent = scope.spawn(|| {
            dialed(
                &socket,
                request::Payload::SendToPane(SendToPane {
                    pane_id: pane.clone(),
                    daemon_id: "devenv".into(),
                    text: "AFTER".into(),
                    enter: true,
                    ..SendToPane::default()
                }),
            )
        });
        until_some("the remote send to queue behind the image", || {
            (zeno::testing::image_queued_inputs("devenv", &pane) > 0).then_some(())
        });
        assert_ok(&dialed(
            &socket,
            request::Payload::PasteImage(zeno::proto::PasteImage {
                upload_id: prepared.upload_id,
                png: png.clone(),
                error: String::new(),
            }),
        ));
        assert_ok(&sent.join().unwrap());
    });
    let received = until_some("the remote path to precede held typing", || {
        let text = over_ssh(&host, &options, &format!("cat {heard}"));
        text.ends_with("AFTER\r").then_some(text)
    });
    let path = received
        .strip_suffix("AFTER\r")
        .unwrap()
        .strip_prefix('"')
        .unwrap()
        .strip_suffix('"')
        .unwrap();
    assert!(path.starts_with("/home/dev/"), "{path}");
    assert!(Path::new(path).extension().is_some_and(|extension| extension == "png"), "{path}");
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(&options)
        .arg(&host)
        .arg(format!("cat {}", zeno_ssh::quoted(path)))
        .output()
        .unwrap();
    assert!(output.status.success(), "reading the remote image failed");
    assert_eq!(output.stdout, png);

    ending_sessions_keeps_far_daemon_stopped(&home, &near, &link);
}

fn ending_sessions_keeps_far_daemon_stopped(
    home: &Path,
    near: &Path,
    link: &zeno_daemon_proto::MachineLinkInfo,
) {
    // Ending sessions suppresses the coordinator's remote restart even though this window is
    // configured to show only the remote daemon and the local coordinator stays running.
    let mut api = zeno_harness::Api::connect(near);
    api.subscribe(&[zeno_api::Topic::Machines]);
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: true })));
    api.event_matching("the stopped remote daemon", |event| {
        matches!(
            &event.event,
            Some(zeno_api::event::Event::MachineLinkChanged(changed))
                if changed.link.as_ref().is_some_and(|link| {
                    link.state() == zeno_api::MachineLinkState::Unreachable
                })
        )
    });
    stop(near, Duration::from_secs(10)).expect("the scratch coordinator stops");
    let environment = std::collections::BTreeMap::from([
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
        ("ZENO_HOME".to_string(), home.to_string_lossy().into_owned()),
    ]);
    zeno_daemon_client::launch::ensure_running(&zeno_daemon_client::launch::Launch {
        binary: &zeno_harness::built_daemon(),
        data: Some(Path::new(daemon_data())),
        socket: near,
        environment: &environment,
        impact: "the headless shutdown test cannot inspect the linked daemon",
    })
    .expect("the scratch coordinator starts headlessly");
    let mut headless = zeno_harness::Api::connect(near);
    let current = headless.subscribe(&[zeno_api::Topic::Machines]).snapshot().clone();
    if !current
        .machine_links
        .iter()
        .any(|link| link.state() == zeno_api::MachineLinkState::Unreachable)
    {
        headless.event_matching("the still-stopped remote daemon", |event| {
            matches!(
                &event.event,
                Some(zeno_api::event::Event::MachineLinkChanged(changed))
                    if changed.link.as_ref().is_some_and(|link| {
                        link.state() == zeno_api::MachineLinkState::Unreachable
                    })
            )
        });
    }
    let observe_until = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < observe_until {
        assert!(
            zeno_daemon_client::dial(
                Path::new(&link.local_socket),
                zeno_daemon_proto::ConnectionKind::Control,
                "test that quitting stopped the remote daemon",
            )
            .is_err(),
            "the remote daemon still serves after quitting"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(Path::new(&link.control_socket).exists(), "the local daemon still holds the link");
}

fn forwarded_window_paths(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let record: serde_json::Value = serde_json::from_str(line).ok()?;
            (record["event"] == "tunnel.reverse")
                .then(|| record["remote"].as_str().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn until_shows(socket: &Path, log: &Path, what: &str, ready: impl Fn(&Window) -> bool) {
    until_within(
        &format!("the window to show {what}"),
        LAUNCH_PATIENCE,
        || ready(&read_window(socket)),
        || format!("It shows {:?}. The window's log is {}", read_window(socket), log.display()),
    );
}

/// Zeno's names for the panes the window shows on the devenv.
fn on_devenv(window: &Window) -> Vec<String> {
    window
        .roster
        .iter()
        .flat_map(|roster| roster.tabs.iter())
        .flat_map(|tab| tab.panes.iter())
        .filter(|pane| pane.daemon_id == "devenv")
        .map(|pane| pane.pane_id.clone())
        .collect()
}

fn type_into(socket: &Path, pane: &str, text: &str) {
    assert_ok(&dialed(
        socket,
        request::Payload::SendToPane(SendToPane {
            pane_id: pane.to_string(),
            text: text.to_string(),
            enter: true,
            ..SendToPane::default()
        }),
    ));
}

fn read_pane(socket: &Path, pane: &str) -> String {
    match dialed(
        socket,
        request::Payload::ReadPane(ReadPane { pane_id: pane.to_string(), ..ReadPane::default() }),
    )
    .payload
    {
        Some(response::Payload::PaneText(text)) => text.text,
        other => panic!("the window answered a ReadPane with {other:?}"),
    }
}

fn read_window(socket: &Path) -> Window {
    match dialed(socket, request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("the window answered a ReadWindow with {other:?}"),
    }
}

/// One request over the window's socket, the way the laptop's `zeno` sends it.
fn dialed(socket: &Path, payload: request::Payload) -> Response {
    let mut stream = UnixStream::connect(socket).expect("the window is listening");
    let asking = Request::new(payload).encode_to_vec();
    write_frame(&mut stream, &asking).expect("the window takes a request");
    let reply = read_frame(&mut stream, LARGEST_MESSAGE).expect("the window answers it");
    Response::decode(reply.as_slice()).expect("an answer this build knows")
}

/// A shell script on the devenv over a connection of its own, since the window's may be gone.
fn over_ssh(host: &str, options: &[String], script: &str) -> String {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(options)
        .arg(host)
        .arg("sh")
        .arg("-c")
        .arg(zeno_ssh::quoted(script))
        .output()
        .expect("ssh runs");
    String::from_utf8_lossy(&output.stdout).into_owned()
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
    let path = zeno_harness::scratch_home("devenv-window");
    // SAFETY: both tests hold fresh_session's turn before setting this binary's shared home.
    // The seam reads it on the first request rather than at load.
    unsafe {
        std::env::set_var("ZENO_HOME", &path);
    }
    path
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

/// What the window said about the last link it forwarded.
static FORWARDED: std::sync::Mutex<Option<zeno::proto::PaneLinkOpened>> =
    std::sync::Mutex::new(None);
static PROGRAM_OPENED: std::sync::Mutex<Option<zeno::proto::OpenUrlRequested>> =
    std::sync::Mutex::new(None);
/// What the window was told about the last forward a URL canvas asked for.
static CANVAS_FORWARDED: std::sync::Mutex<Option<zeno::proto::CanvasForwarded>> =
    std::sync::Mutex::new(None);

/// What the window said about the last file links it looked up, and the last file it fetched.
static FOUND: std::sync::Mutex<Option<zeno::proto::PaneFilesResolved>> =
    std::sync::Mutex::new(None);
static FETCHED: std::sync::Mutex<Option<zeno::proto::PaneFileFetched>> =
    std::sync::Mutex::new(None);
static NOT_DROPPED: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

extern "C" fn forwarded_links(bytes: *const u8, len: usize) {
    // SAFETY: the callback owns a readable buffer for this call, as include/zeno.h defines.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = zeno::proto::Event::decode(bytes).expect("an event this build knows");
    match event.payload {
        Some(zeno::proto::event::Payload::PaneLinkOpened(opened)) => {
            *FORWARDED.lock().unwrap() = Some(opened);
        }
        Some(zeno::proto::event::Payload::OpenUrlRequested(opened)) => {
            *PROGRAM_OPENED.lock().unwrap() = Some(opened);
        }
        Some(zeno::proto::event::Payload::CanvasForwarded(forwarded)) => {
            *CANVAS_FORWARDED.lock().unwrap() = Some(forwarded);
        }
        Some(zeno::proto::event::Payload::PaneFilesResolved(found)) => {
            *FOUND.lock().unwrap() = Some(found);
        }
        Some(zeno::proto::event::Payload::FileDropChanged(drop)) if !drop.error.is_empty() => {
            *NOT_DROPPED.lock().unwrap() = drop.error;
        }
        Some(zeno::proto::event::Payload::PaneFileFetched(fetched)) => {
            *FETCHED.lock().unwrap() = Some(fetched);
        }
        _ => {}
    }
}

/// A window showing one shell pane on the devenv, and how to stop what it started.
fn a_devenv_shell(
    home: &Path,
    host: &str,
    options: &[String],
    log_name: &str,
) -> (PathBuf, String, Finally<'static>) {
    a_devenv_shell_with_config(home, host, options, log_name, "")
}

fn a_devenv_shell_with_config(
    home: &Path,
    host: &str,
    options: &[String],
    log_name: &str,
    config_prefix: &str,
) -> (PathBuf, String, Finally<'static>) {
    let socket = home.join("command.sock");
    let log = home.join(log_name);
    open_a_window(home, &socket, &log, host, options, config_prefix);
    let stopped = stop_window(home);
    let (pane, _) = a_tab_on_the_devenv(&socket, &log);
    until_shows(&socket, &log, "the remote pane", |window| on_devenv(window).contains(&pane));
    (socket, pane, stopped)
}

fn stop_window(home: &Path) -> Finally<'static> {
    let near = zeno_daemon_proto::install::socket_path(home);
    Finally(Box::new(move || {
        // A live window would restart the coordinator and keep the next test off its SSH link.
        let _ = answer(request::Payload::Quitting(Quitting { close_sessions: true }));
        let _ = stop(&near, Duration::from_secs(10));
    }))
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_devenv_pane_answers_with_the_configured_background() {
    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "palette.jsonl",
        "[colors]\nbackground = \"#123456\"",
    );

    // OSC 11 asks the remote terminal for its background. Read the reply with echo off,
    // then strip its escape bytes so the pane displays the reply as text.
    let background = remote_cli::checked_shell(
        &socket,
        &pane,
        "TERMINAL_BACKGROUND",
        concat!(
            r#"(saved=$(stty -g) && trap 'stty "$saved"' EXIT && stty -icanon -echo min 0 time 20 && "#,
            r"printf '\033]11;?\033\\' && head -c 25 | tr -d '\033\\')",
        ),
    );
    assert_eq!(background, "]11;rgb:1212/3434/5656");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn dropped_files_and_folders_are_copied_before_held_input_is_typed() {
    use std::os::unix::fs::PermissionsExt;

    let _turn = zeno::testing::fresh_session();
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell(&home, &host, &options, "file-drop.jsonl");
    let heard = format!("/tmp/zeno-drop-input-{}", std::process::id());
    type_into(&socket, &pane, &format!("stty raw -echo; echo DROP_READY; cat > {heard}"));
    until_within(
        "the remote pane to capture input",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &pane).lines().any(|line| line.trim() == "DROP_READY"),
        || read_pane(&socket, &pane),
    );

    let local = home.join("to drop");
    std::fs::create_dir_all(&local).unwrap();
    let shot = local.join("it's a shot.png");
    let notes = local.join("notes.txt");
    let folder = local.join("source [review]");
    let nested = folder.join("nested");
    std::fs::create_dir_all(nested.join("empty")).unwrap();
    std::fs::write(nested.join(".hidden"), b"nested content").unwrap();
    std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o555)).unwrap();
    let _writable_again = Finally(Box::new(|| {
        let _ = std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o755));
    }));
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(3 << 20, 0x42);
    std::fs::write(&shot, &png).unwrap();
    std::fs::write(&notes, b"remember the milk").unwrap();
    assert_ok(&answer(request::Payload::DropFiles(zeno::proto::DropFiles {
        daemon_id: "devenv".into(),
        pane_id: pane.clone(),
        paths: [&shot, &folder, &notes].map(|path| path.to_str().unwrap().to_owned()).into(),
        ..zeno::proto::DropFiles::default()
    })));
    assert_ok(&dialed(
        &socket,
        request::Payload::SendToPane(SendToPane {
            pane_id: pane,
            daemon_id: "devenv".into(),
            text: "AFTER".into(),
            enter: true,
            ..SendToPane::default()
        }),
    ));
    let received = until_some("the remote paths to precede held typing", || {
        let text = over_ssh(&host, &options, &format!("cat {heard}"));
        text.ends_with("AFTER\r").then_some(text)
    });
    let typed = received.strip_suffix(" AFTER\r").expect("a space after the last path");
    let (first, rest) = typed.split_once(".png ").expect("the image path first");
    let first = format!("{first}.png");
    let folder_name = r"/source\ \[review\]";
    let (folder_path, last) =
        rest.split_once(&format!("{folder_name} ")).expect("the escaped folder path second");
    let folder_path = format!("{folder_path}{folder_name}").replace('\\', "");
    assert!(first.ends_with(r"/it\'s\ a\ shot.png"), "{typed}");
    assert!(last.ends_with("/notes.txt"), "{typed}");
    let unescaped = first.replace('\\', "");
    let (dropped_in, _) = unescaped.rsplit_once('/').unwrap();
    let (root, _) = dropped_in.rsplit_once("/drop-").expect("a drop's own directory");
    // Where the daemon's sweep looks, so a copy left there does not stay for good.
    let socket_beside = over_ssh(
        &host,
        &options,
        &format!(
            "for s in {}/*.sock; do echo \"$s\"; done",
            zeno_ssh::quoted(root.rsplit_once('/').unwrap().0)
        ),
    );
    assert!(
        socket_beside.lines().any(|socket| {
            zeno_daemon_proto::install::drops_directory(Path::new(socket)) == Path::new(root)
        }),
        "{root} is not beside a daemon socket: {socket_beside}"
    );

    let remote = over_ssh(
        &host,
        &options,
        &format!(
            "stat -c %a {dir}; cmp -s {copy} /dev/stdin && echo SAME; cat {notes}",
            dir = zeno_ssh::quoted(unescaped.rsplit_once('/').unwrap().0),
            copy = zeno_ssh::quoted(&unescaped),
            notes = zeno_ssh::quoted(last),
        ),
    );
    assert!(remote.starts_with("700\n"), "{remote}");
    assert!(remote.ends_with("remember the milk"), "{remote}");
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes"])
        .args(&options)
        .arg(&host)
        .arg(format!("cat {}", zeno_ssh::quoted(&unescaped)))
        .output()
        .unwrap();
    assert_eq!(output.stdout, png);
    let remote_folder = over_ssh(
        &host,
        &options,
        &format!(
            "cd {} && test -d nested/empty && test ! -w nested && cat nested/.hidden",
            zeno_ssh::quoted(&folder_path),
        ),
    );
    assert_eq!(remote_folder, "nested content");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_file_dragged_out_of_a_devenv_pane_reaches_a_folder_and_a_pane_on_this_machine() {
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(forwarded_links));
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell_with_config(
        &home,
        &host,
        &options,
        "file-drag.jsonl",
        "[[daemon]]\nid = \"local\"\n",
    );
    let far = format!("/tmp/zeno-drag-{}", std::process::id());
    let named = over_ssh(
        &host,
        &options,
        &format!("mkdir -p {far} && printf 'from the devenv' > '{far}/a b.txt' && uname -n"),
    );
    let _cleaned = Finally(Box::new(|| {
        over_ssh(&host, &options, &format!("rm -rf {far}"));
    }));

    let resolve = |url: String| {
        *FOUND.lock().unwrap() = None;
        assert_ok(&answer(request::Payload::ResolvePaneFiles(zeno::proto::ResolvePaneFiles {
            request_id: 1,
            daemon_id: "devenv".into(),
            urls: vec![url],
            ..zeno::proto::ResolvePaneFiles::default()
        })));
        until_some("the link to be looked up", || FOUND.lock().unwrap().take())
    };
    let found = resolve(format!("file://{}{far}/a%20b.txt", named.trim()));
    assert_eq!(found.error, "");
    assert_eq!(found.files[0].machine, "devenv");
    let unknown = resolve(format!("file://no-such-machine{far}/a%20b.txt"));
    assert!(unknown.error.contains("no-such-machine"), "{unknown:?}");
    // With no host it is the pane's machine, even for a path that both have.
    assert_eq!(resolve("file:///tmp".into()).files[0].machine, "devenv");

    let folder = home.join("fetched");
    std::fs::create_dir_all(&folder).unwrap();
    assert_ok(&answer(request::Payload::FetchPaneFile(zeno::proto::FetchPaneFile {
        fetch_id: 1,
        file: found.files.first().cloned(),
        directory: folder.to_string_lossy().into_owned(),
    })));
    let fetched = until_some("the file to be fetched", || FETCHED.lock().unwrap().take());
    assert_eq!(fetched.error, "");
    assert_eq!(Path::new(&fetched.path), folder.join("a b.txt"));
    assert_eq!(std::fs::read(&fetched.path).unwrap(), b"from the devenv");

    let made = dialed(
        &socket,
        request::Payload::CreateTab(CreateTab {
            daemon_id: "local".into(),
            ..CreateTab::default()
        }),
    );
    let Some(response::Payload::Made(here)) = made.payload else { panic!("{made:?}") };
    assert_ne!(here.pane_id, pane);
    let heard = home.join("heard");
    // `command`, because this is the shell of whoever runs the test, who may have aliased `cat`.
    type_into(
        &socket,
        &here.pane_id,
        &format!("stty raw -echo; echo DROP_READY; command cat > '{}'", heard.display()),
    );
    until_within(
        "the pane on this machine to capture input",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &here.pane_id).lines().any(|line| line.trim() == "DROP_READY"),
        || read_pane(&socket, &here.pane_id),
    );
    assert_ok(&answer(request::Payload::DropFiles(zeno::proto::DropFiles {
        daemon_id: "local".into(),
        pane_id: here.pane_id,
        files: found.files,
        ..zeno::proto::DropFiles::default()
    })));
    let typed = until_some("the copy's path to be typed", || {
        assert_eq!(*NOT_DROPPED.lock().unwrap(), "");
        std::fs::read_to_string(&heard).ok().filter(|text| text.ends_with(r"/a\ b.txt "))
    });
    let copy = PathBuf::from(typed.trim_end().replace('\\', ""));
    let drops = zeno_daemon_proto::install::drops_directory(
        &zeno_daemon_proto::install::socket_path(&home),
    );
    assert!(copy.starts_with(drops), "{typed}");
    assert_eq!(std::fs::read(&copy).unwrap(), b"from the devenv");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn clicking_a_loopback_link_and_zeno_open_in_a_devenv_pane_share_a_forward() {
    let _turn = zeno::testing::fresh_session();
    *FORWARDED.lock().unwrap() = None;
    *PROGRAM_OPENED.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(forwarded_links));
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell(&home, &host, &options, "pane-link.jsonl");
    let here = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = here.local_addr().unwrap().port();
    // Debian's perl-base carries IO::Socket, and the container has no other way to serve.
    type_into(
        &socket,
        &pane,
        &format!(
            "perl -MIO::Socket::INET -e '$s = IO::Socket::INET->new(LocalAddr => \"127.0.0.1\", \
             LocalPort => {port}, Listen => 5, ReuseAddr => 1) or die; $| = 1; print \"\\nLINK_READY\\n\"; \
             while ($c = $s->accept) {{ <$c>; print $c \"HTTP/1.0 200 OK\\r\\n\
             \\r\\nhello from the devenv\"; close $c }}' &"
        ),
    );
    until_within(
        "the devenv server to be listening",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &pane).lines().any(|line| line.trim() == "LINK_READY"),
        || read_pane(&socket, &pane),
    );
    let url = format!("http://localhost:{port}/app?q=1#top");
    type_into(&socket, &pane, &format!("~/.zeno/bin/zeno open '{url}'"));
    until_within(
        "the program's forwarded URL",
        LAUNCH_PATIENCE,
        || PROGRAM_OPENED.lock().unwrap().is_some(),
        || read_pane(&socket, &pane),
    );
    let program = PROGRAM_OPENED.lock().unwrap().take().unwrap();
    assert_eq!(program.daemon_id, "devenv");
    assert_eq!(program.pane_id, pane);
    assert_ne!(program.url, url, "the Mac's original port is occupied");

    let click = || {
        *FORWARDED.lock().unwrap() = None;
        let answered = answer(request::Payload::OpenPaneLink(zeno::proto::OpenPaneLink {
            daemon_id: "devenv".into(),
            pane_id: pane.clone(),
            url: url.clone(),
        }));
        assert!(
            matches!(answered.payload, Some(response::Payload::PaneLinkOpening(ref opening))
                if opening.forwarding),
            "{answered:?}"
        );
        until_some("the forwarded link", || FORWARDED.lock().unwrap().clone())
    };
    let opened = click();
    assert!(opened.error.is_empty(), "{opened:?}");
    assert_eq!(opened.url, program.url, "the click shares the program's forward");
    let rest = opened.url.strip_prefix("http://localhost:").expect("the host is kept");
    let (local, path) = rest.split_once('/').unwrap();
    assert_eq!(path, "app?q=1#top");
    let local: u16 = local.parse().unwrap();

    let mut stream = std::net::TcpStream::connect(("127.0.0.1", local)).unwrap();
    std::io::Write::write_all(&mut stream, b"GET /app HTTP/1.0\r\n\r\n").unwrap();
    let mut body = String::new();
    std::io::Read::read_to_string(&mut stream, &mut body).unwrap();
    assert!(body.ends_with("hello from the devenv"), "{body}");

    assert_eq!(click().url, opened.url, "a second click shares the forward");
    let from_cli = remote_cli::checked_shell(
        &socket,
        &pane,
        "FORWARD_OPEN",
        &format!("~/.zeno/bin/zeno forward open --port {port}"),
    );
    assert!(from_cli.contains("on the machine the window runs on"), "{from_cli}");
    let forwarded = until_some("the request to open the pane's forwarded port", || {
        PROGRAM_OPENED.lock().unwrap().take()
    });
    assert_eq!(
        (forwarded.daemon_id.as_str(), forwarded.pane_id.as_str()),
        ("devenv", pane.as_str())
    );
    assert_eq!(forwarded.url, format!("http://127.0.0.1:{local}/"));
    zeno::ffi::zeno_set_event_callback(None);
}

/// Clicks a link in `pane`, on the devenv, to a port of its own there, and returns the port of the
/// forward's end on the Mac.
fn click_to_another_server(pane: &str) -> u16 {
    let other = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let linked = format!("http://localhost:{}/docs", other.local_addr().unwrap().port());
    *FORWARDED.lock().unwrap() = None;
    let clicked = answer(request::Payload::OpenPaneLink(zeno::proto::OpenPaneLink {
        daemon_id: "devenv".into(),
        pane_id: pane.into(),
        url: linked.clone(),
    }));
    assert!(
        matches!(clicked.payload, Some(response::Payload::PaneLinkOpening(ref opening))
            if opening.forwarding),
        "{clicked:?}"
    );
    let in_browser = until_some("the link's forward", || FORWARDED.lock().unwrap().clone());
    assert!(in_browser.error.is_empty(), "{in_browser:?}");
    assert_ne!(in_browser.url, linked, "the Mac's own port of that number is taken");
    let in_browser = in_browser.url.strip_prefix("http://localhost:").expect("the host is kept");
    in_browser.strip_suffix("/docs").unwrap().parse().unwrap()
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_url_canvas_on_the_devenv_reaches_its_loopback_page_through_a_forward() {
    let _turn = zeno::testing::fresh_session();
    *CANVAS_FORWARDED.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(forwarded_links));
    let home = scratch_home();
    let (host, options) = devenv();
    let (socket, pane, _stopped) = a_devenv_shell(&home, &host, &options, "canvas-forward.jsonl");
    // Held for the whole test, so the forward's end on the Mac cannot be the page's own port.
    let here = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = here.local_addr().unwrap().port();
    type_into(
        &socket,
        &pane,
        &format!(
            "perl -MIO::Socket::INET -e '$s = IO::Socket::INET->new(LocalAddr => \"127.0.0.1\", \
             LocalPort => {port}, Listen => 5, ReuseAddr => 1) or die; $| = 1; print \"\\nPAGE_READY\\n\"; \
             while ($c = $s->accept) {{ <$c>; print $c \"HTTP/1.0 200 OK\\r\\n\
             \\r\\nhello from the devenv\"; close $c }}' &"
        ),
    );
    until_within(
        "the devenv server to be listening",
        LAUNCH_PATIENCE,
        || read_pane(&socket, &pane).lines().any(|line| line.trim() == "PAGE_READY"),
        || read_pane(&socket, &pane),
    );
    let url = format!("http://localhost:{port}/app?q=1#top");
    let opened = answer(request::Payload::OpenCanvas(zeno::proto::OpenCanvas {
        placement: Some(zeno::proto::open_canvas::Placement::Beside(
            zeno::proto::open_canvas::Beside {
                pane_id: pane.clone(),
                daemon_id: "devenv".into(),
                side: "right".into(),
                ratio: 0.5,
                ..Default::default()
            },
        )),
        document: Some(zeno::proto::CanvasDocument {
            kind: zeno::proto::CanvasKind::Url.into(),
            body: url.clone().into_bytes(),
            ..Default::default()
        }),
        ..Default::default()
    }));
    let Some(response::Payload::Made(canvas)) = opened.payload else {
        panic!("opening the URL canvas returned {opened:?}")
    };

    let ask = |url: &str| {
        answer(request::Payload::CanvasForward(zeno::proto::CanvasForward {
            daemon_id: "devenv".into(),
            pane_id: canvas.pane_id.clone(),
            url: url.into(),
            ..Default::default()
        }))
    };
    let asked = ask(&url);
    assert!(
        matches!(asked.payload, Some(response::Payload::CanvasForwarding(ref answer))
            if answer.forwarding),
        "{asked:?}"
    );
    let forwarded = until_some("the canvas's forward", || CANVAS_FORWARDED.lock().unwrap().clone());
    assert!(forwarded.error.is_empty(), "{forwarded:?}");
    assert_eq!(forwarded.pane_id, canvas.pane_id);
    assert_eq!(forwarded.logical_url, url);
    let rest = forwarded.url.strip_prefix("http://localhost:").expect("the host is kept");
    let (local, path) = rest.split_once('/').unwrap();
    assert_eq!(path, "app?q=1#top");
    let local: u16 = local.parse().unwrap();
    assert_ne!(local, port, "the Mac's own port of that number is taken");

    let mut stream = std::net::TcpStream::connect(("127.0.0.1", local)).unwrap();
    std::io::Write::write_all(&mut stream, b"GET /app HTTP/1.0\r\n\r\n").unwrap();
    let mut body = String::new();
    std::io::Read::read_to_string(&mut stream, &mut body).unwrap();
    assert!(body.ends_with("hello from the devenv"), "{body}");

    // A link from the canvas, to a second server, is open in the browser for as long as the canvas
    // is, whatever page the canvas goes on to show.
    let in_browser = click_to_another_server(&canvas.pane_id);

    // A page somewhere else needs no forward, and asking about it gives the page's back.
    let elsewhere = ask("https://example.com/");
    assert!(
        matches!(elsewhere.payload, Some(response::Payload::CanvasForwarding(ref answer))
            if !answer.forwarding),
        "{elsewhere:?}"
    );
    until_within(
        "the forward's end on the Mac to close",
        LAUNCH_PATIENCE,
        || std::net::TcpStream::connect(("127.0.0.1", local)).is_err(),
        || format!("port {local} still accepts connections"),
    );
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", in_browser)).is_ok(),
        "the link's forward went with the page"
    );
    zeno::ffi::zeno_set_event_callback(None);
}
