//! A tab interleaving the laptop's panes with the devenv's comes back whole when the devenv's
//! daemon is restarted under it.
//!
//! The tab is `columns(A@local, rows(X@devenv, B@local))`: the devenv's one pane sits between two
//! of the laptop's, so neither machine's part is a block the other's could be put back beside.
//! Each daemon keeps the whole tree as its copy of the tab (MIP-8, Fencil:
//! spanning-tab-replicated-tree-with-foreign-leaves). The devenv's daemon is told
//! to stop, and the window starts it again over ssh, as it does for any daemon it manages that
//! has gone. The restarted daemon reads its copy back from its own state, so X returns to its
//! place, and neither copy is written without the other machine's panes on the way.
//!
//! It stays whole, and so do the devenv's own tabs, when the laptop's daemon hands over to a newer
//! one and takes the ssh link with it, as an upgrade does.
//!
//! Out of the default gate, and marked `#[ignore]` to keep it there: it needs the devenv
//! container (`docs/testing.md`), which `./dev --ssh` brings up. Its own binary because it points
//! `MUSTER_HOME` at a scratch home before anything reads it.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use muster::proto::{
    CreateTab, OpenWindow, ReadPane, ReadWindow, Request, Response, SendToPane, SplitPane, Startup,
    ViewTree, Window, request, response, view_tree,
};
use muster::testing::assert_ok;
use muster_daemon_client::launch::stop;
use muster_daemon_client::remote::Installed;
use muster_daemon_proto::launch::LAUNCH_PATIENCE;
use muster_daemon_proto::session_request;
use muster_harness::requests::{shape, snapshot};
use muster_harness::{Control, Daemon, built_linux_daemons, daemon_data, until_some, until_within};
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
fn a_canvas_on_the_devenv_posts_to_its_opener_on_the_laptop() {
    use muster::proto::{
        CanvasBridgeCall, CanvasDocument, CanvasKind, OpenCanvas, canvas_bridge_call, open_canvas,
    };
    use muster_harness::subscribe_to;

    let home = scratch_home();
    let (host, options) = devenv();
    let _turn = muster::testing::fresh_session();
    let _cleaned = cleaned_after(&host, &options);
    let laptop = Daemon::start_built();
    let socket = home.join("command.sock");
    open_a_window(&home, &socket, &home.join("muster.jsonl"), &laptop, &host, &options);
    let forwarded = link_to_the_devenv(&laptop);
    let _stopped = Finally(Box::new(|| {
        let _ = stop(&forwarded, Duration::from_secs(10));
        let _ = stop(laptop.socket_path(), Duration::from_secs(10));
    }));

    let opener = made(&request::Payload::CreateTab(CreateTab {
        daemon_id: "local".into(),
        ..CreateTab::default()
    }));
    let mut open = Request::new(request::Payload::OpenCanvas(OpenCanvas {
        placement: Some(open_canvas::Placement::Beside(open_canvas::Beside {
            pane_id: opener.clone(),
            new_pane_daemon_id: "devenv".into(),
            side: "right".into(),
            ..Default::default()
        })),
        document: Some(CanvasDocument {
            kind: CanvasKind::Html.into(),
            body: b"<button>Send</button>".to_vec(),
            ..Default::default()
        }),
        ..Default::default()
    }));
    open.from_pane = opener;
    let reply = Response::decode(muster::dispatch(&open.encode_to_vec()).as_slice()).unwrap();
    let Some(response::Payload::Made(canvas)) = reply.payload else {
        panic!("the canvas did not open: {reply:?}");
    };
    until_within(
        "the laptop daemon to learn of the canvas on the devenv",
        LAUNCH_PATIENCE,
        || {
            laptop
                .api()
                .ask(subscribe_to(&[muster_api::Topic::Panes]))
                .snapshot()
                .panes
                .iter()
                .any(|pane| pane.pane == canvas.pane_id)
        },
        || "the canvas did not reach the laptop's daemon".into(),
    );
    let posted = answer(request::Payload::CanvasBridgeCall(CanvasBridgeCall {
        daemon_id: "devenv".into(),
        pane_id: canvas.pane_id,
        call: Some(canvas_bridge_call::Call::Post(canvas_bridge_call::Post {
            body: "from the remote canvas".into(),
            ..Default::default()
        })),
    }));
    assert!(matches!(posted.payload, Some(response::Payload::CanvasBridgePosted(_))), "{posted:?}");
}

#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn a_tab_interleaving_the_devenv_comes_back_whole_when_its_daemon_restarts() {
    let home = scratch_home();
    let (host, options) = devenv();
    let turn = muster::testing::fresh_session();
    let _cleaned = cleaned_after(&host, &options);
    let laptop = Daemon::start_built();

    let socket = home.join("command.sock");
    let log = home.join("muster.jsonl");
    open_a_window(&home, &socket, &log, &laptop, &host, &options);
    let link = muster_harness::requests::machine_link(&mut laptop.connect(), "devenv");
    let forwarded = PathBuf::from(link.local_socket);
    let _stopped = Finally(Box::new(|| {
        let _ = stop(&forwarded, Duration::from_secs(10));
        let _ = stop(laptop.socket_path(), Duration::from_secs(10));
    }));

    let a = made(&request::Payload::CreateTab(CreateTab {
        daemon_id: "local".to_string(),
        take_focus: true,
        ..CreateTab::default()
    }));
    let x = split(&a, "right", "devenv");
    let b = split(&x, "down", "local");
    let whole = format!("columns({a}@local, rows({x}@devenv, {b}@local))");
    let tab = until_some("the window to draw the tab interleaving both machines", || {
        let window = read_window(&socket);
        window
            .layouts
            .iter()
            .find(|layout| layout.tree.as_ref().is_some_and(|tree| shape_of(tree) == whole))
            .map(|layout| layout.tab_id.clone())
    });
    let copy = format!("[{a}|[~{x}@devenv/{b} 0.50] 0.50]");
    let devenv_copy = format!("[~{a}@local|[{x}/~{b}@local 0.50] 0.50]");
    until_both_keep(&laptop, &forwarded, &tab, (&copy, &devenv_copy));
    let (_, laptop_generation) = copy_of(&mut laptop.connect(), &tab).expect("waited for it");
    let (_, devenv_generation) =
        copy_of(&mut Control::connect(&forwarded), &tab).expect("waited for it");

    // The devenv's daemon goes, with the window still open, and the window starts it again.
    stop(&forwarded, Duration::from_secs(10)).expect("the devenv's daemon stops when asked");
    until_within(
        "the window to draw the tab as it was, with X back between A and B",
        LAUNCH_PATIENCE,
        || {
            let window = read_window(&socket);
            let connected = window
                .daemons
                .iter()
                .any(|machine| machine.daemon_id == "devenv" && machine.state == "connected");
            connected && drawn(&window, &tab).is_some_and(|tree| tree == whole)
        },
        || {
            format!(
                "It draws {:?}. The window's log is {}",
                drawn(&read_window(&socket), &tab),
                log.display()
            )
        },
    );

    // Neither copy lost the other machine's panes on the way, and neither was written: the
    // restarted devenv brought its own copy back from its state.
    let (laptop_tree, generation) = copy_of(&mut laptop.connect(), &tab).expect("the laptop's");
    assert_eq!(laptop_tree, copy, "the laptop's copy keeps X between A and B");
    assert_eq!(generation, laptop_generation, "and nothing was written to it");
    let (devenv_tree, generation) =
        copy_of(&mut Control::connect(&forwarded), &tab).expect("the restarted devenv's");
    assert_eq!(devenv_tree, devenv_copy, "the restarted devenv's copy keeps A and B around X");
    assert_eq!(generation, devenv_generation, "read back from its state, with nothing written");

    // And X is a pane again rather than a place for one: its new shell answers.
    send(&x, "echo back=$((40+2)).");
    until_within(
        "the restarted devenv's pane to run what was typed",
        LAUNCH_PATIENCE,
        || read_pane(&x).contains("back=42."),
        || format!("It shows:\n{}", read_pane(&x)),
    );

    let _ = stop(&forwarded, Duration::from_secs(10));
    drop(turn);
    drop(muster::testing::fresh_session());
}

/// What an upgrade does on the laptop: its daemon hands over, and the ssh link it owns goes with it
/// and comes back. First under an open window, and then as the app relaunches onto its saved
/// arrangement while the devenv's daemon hands over too (kan a_32xp8JJJS).
#[test]
#[ignore = "needs the devenv container; run through ./dev --ssh"]
fn the_laptops_daemon_handing_over_keeps_the_devenvs_panes_in_their_tabs() {
    let home = scratch_home();
    let (host, options) = devenv();
    let turn = muster::testing::fresh_session();
    let _cleaned = cleaned_after(&host, &options);
    let mut laptop = Daemon::start_built();
    let socket = home.join("handover.sock");
    let log = home.join("handover.jsonl");
    open_a_window(&home, &socket, &log, &laptop, &host, &options);

    let a = made(&request::Payload::CreateTab(CreateTab {
        daemon_id: "local".to_string(),
        take_focus: true,
        ..CreateTab::default()
    }));
    let x = split(&a, "right", "devenv");
    let b = split(&x, "down", "local");
    let upper = made(&request::Payload::CreateTab(CreateTab {
        daemon_id: "devenv".to_string(),
        take_focus: true,
        ..CreateTab::default()
    }));
    let lower = split(&upper, "down", "devenv");
    let wanted = [
        format!("columns({a}@local, rows({x}@devenv, {b}@local))"),
        format!("rows({upper}@devenv, {lower}@devenv)"),
    ];
    let before = until_some("the window to draw the shared tab and the devenv's own", || {
        let drawn = arranged(&socket);
        wanted.iter().all(|tree| drawn.iter().any(|(_, held)| held == tree)).then_some(drawn)
    });

    let link = bound(&link_to_the_devenv(&laptop));
    handed_over(&laptop.replace(None));
    until_some("the new daemon to open a link of its own", || {
        (bound(&link_to_the_devenv(&laptop)) != link).then_some(())
    });
    comes_back(&socket, &log, &before, "the laptop's daemon handed over");

    assert_ok(&answer(request::Payload::Quitting(muster::proto::Quitting::default())));
    turn.relaunch();
    let mut far = Control::connect(&link_to_the_devenv(&laptop));
    let instance = far.welcome().instance;
    let _ = far.send(muster_harness::requests::session(session_request::Request::Replace(
        session_request::Replace::default(),
    )));
    let replacing = laptop.start_replacing(None);
    start_a_window(&home, &socket, &log);
    handed_over(&laptop.finish_replacing(replacing));
    until_some("the devenv's daemon to have handed over", || {
        let now = Control::connect(&link_to_the_devenv(&laptop)).welcome().instance;
        (now != instance).then_some(())
    });
    comes_back(&socket, &log, &before, "both daemons handed over under a relaunch");

    let _ = stop(&link_to_the_devenv(&laptop), Duration::from_secs(10));
    let _ = stop(laptop.socket_path(), Duration::from_secs(10));
    drop(turn);
    drop(muster::testing::fresh_session());
}

/// Where the laptop's daemon forwards the devenv's socket.
fn link_to_the_devenv(laptop: &Daemon) -> PathBuf {
    muster_harness::requests::machine_link(&mut laptop.connect(), "devenv").local_socket.into()
}

/// The socket file at `path`, which is another once a new listener has been bound there.
fn bound(path: &Path) -> Option<(PathBuf, u64)> {
    let held = std::fs::metadata(path).ok()?.ino();
    Some((path.to_path_buf(), held))
}

/// Every tab the window draws, in order, with its tree.
fn arranged(socket: &Path) -> Vec<(String, String)> {
    let layouts = read_window(socket).layouts;
    layouts
        .into_iter()
        .map(|layout| (layout.tab_id, layout.tree.as_ref().map(shape_of).unwrap_or_default()))
        .collect()
}

/// Waits for the window to draw `before` with both machines attached, and to go on drawing it for
/// longer than what it does on hearing a machine again takes to land.
fn comes_back(socket: &Path, log: &Path, before: &[(String, String)], after: &str) {
    let as_before = || attached(socket) && arranged(socket) == before;
    let drawn = || {
        let now = arranged(socket);
        format!("It draws {now:?}\nand drew {before:?}.\nIts log is {}", log.display())
    };
    let what = format!("the window to be as it was once {after}");
    until_within(&what, LAUNCH_PATIENCE * 2, as_before, drawn);
    std::thread::sleep(Duration::from_secs(3));
    assert!(as_before(), "it moved panes again after {after}. {}", drawn());
}

fn handed_over(answer: &muster_daemon_proto::Answer) {
    assert_eq!(answer.outcome(), muster_daemon_proto::Outcome::Done, "{}", answer.reason);
}

/// Waits for the laptop's daemon and the devenv's to hold `copies` as their copies of `tab`.
fn until_both_keep(laptop: &Daemon, forwarded: &Path, tab: &str, copies: (&str, &str)) {
    let (copy, devenv_copy) = copies;
    until_within(
        "both daemons to keep the whole tree as their copy of the tab",
        LAUNCH_PATIENCE,
        || {
            copy_of(&mut laptop.connect(), tab).is_some_and(|(tree, _)| tree == copy)
                && copy_of(&mut Control::connect(forwarded), tab)
                    .is_some_and(|(tree, _)| tree == devenv_copy)
        },
        || {
            format!(
                "the laptop holds {:?} and the devenv {:?}",
                copy_of(&mut laptop.connect(), tab),
                copy_of(&mut Control::connect(forwarded), tab)
            )
        },
    );
}

/// Splits `pane`, putting the new pane on `side` of it and on `machine`.
fn split(pane: &str, side: &str, machine: &str) -> String {
    made(&request::Payload::SplitPane(SplitPane {
        pane_id: pane.to_string(),
        side: side.to_string(),
        new_pane_daemon_id: machine.to_string(),
        ..SplitPane::default()
    }))
}

/// The pane a request made, asked until it lands: a first ask can arrive while the window is
/// still starting the devenv's daemon.
fn made(payload: &request::Payload) -> String {
    until_some("the window to make the pane", || {
        if let Some(response::Payload::Made(made)) = answer(payload.clone()).payload {
            return Some(made.pane_id);
        }
        std::thread::sleep(Duration::from_millis(500));
        None
    })
}

/// A daemon's copy of `tab` as [`shape`] writes it, and the generation it was written at.
fn copy_of(control: &mut Control, tab: &str) -> Option<(String, u64)> {
    let held = snapshot(control).tabs.into_iter().find(|held| held.tab == tab)?;
    Some((shape(held.root.as_ref()?), held.layout_generation))
}

fn drawn(window: &Window, tab: &str) -> Option<String> {
    let layout = window.layouts.iter().find(|layout| layout.tab_id == tab)?;
    Some(shape_of(layout.tree.as_ref()?))
}

/// A tree the window draws, as text and without its ratios: `columns(p1@local, p2@devenv)`.
fn shape_of(tree: &ViewTree) -> String {
    match &tree.node {
        Some(view_tree::Node::Pane(leaf)) => {
            let pane = leaf.pane.as_ref().map_or("?", |pane| pane.pane_id.as_str());
            format!("{pane}@{}", leaf.daemon_id)
        }
        Some(view_tree::Node::Unreachable(leaf)) => format!("?{}@{}", leaf.pane_id, leaf.daemon_id),
        Some(view_tree::Node::Split(split)) => {
            let child =
                |child: &Option<Box<ViewTree>>| child.as_deref().map_or_else(String::new, shape_of);
            format!("{}({}, {})", split.axis, child(&split.first), child(&split.second))
        }
        None => String::new(),
    }
}

fn send(pane: &str, text: &str) {
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane.to_string(),
        text: text.to_string(),
        enter: true,
        ..SendToPane::default()
    })));
}

fn read_pane(pane: &str) -> String {
    match answer(request::Payload::ReadPane(ReadPane {
        pane_id: pane.to_string(),
        ..ReadPane::default()
    }))
    .payload
    {
        Some(response::Payload::PaneText(text)) => text.text,
        other => format!("no text: {other:?}"),
    }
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
    start_a_window(home, socket, log);
}

/// Opens a window on the config and the saved arrangement in `home`, as a launch does.
fn start_a_window(home: &Path, socket: &Path, log: &Path) {
    let state = socket.with_extension("window-1.toml");
    for payload in [
        request::Payload::Startup(Startup {
            state_path: state.to_string_lossy().into_owned(),
            config_path: home.join("config.toml").to_string_lossy().into_owned(),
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
        || attached(socket),
        || format!("It shows {:?}. The window's log is {}", read_window(socket), log.display()),
    );
}

fn attached(socket: &Path) -> bool {
    let window = read_window(socket);
    ["local", "devenv"].iter().all(|id| {
        window
            .daemons
            .iter()
            .any(|machine| machine.daemon_id == *id && machine.state == "connected")
    })
}

fn read_window(socket: &Path) -> Window {
    use muster::proto::frame::{LARGEST_MESSAGE, read_frame, write_frame};
    let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("the window listens");
    let asking = Request::new(request::Payload::ReadWindow(ReadWindow { layout: true }));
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

/// Takes what the window installs on the devenv away again once dropped.
fn cleaned_after(host: &str, options: &[String]) -> Finally<'static> {
    let far = remote_environment(host, options).unwrap();
    let installed = Installed::on(&far).expect("the container has a HOME");
    let far_home = installed.directory.parent().and_then(Path::parent).expect("under ~/.muster");
    let script = format!("rm -rf {}", muster_ssh::quoted(&far_home.to_string_lossy()));
    let (host, options) = (host.to_string(), options.to_vec());
    Finally(Box::new(move || {
        let _ = over_ssh(&host, &options, &script);
    }))
}

/// Runs its closure when dropped, so the container is left as it was found even when an
/// assertion fails.
struct Finally<'a>(Box<dyn Fn() + 'a>);

impl Drop for Finally<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// A home these tests own, so nothing here can resolve to a real one.
fn scratch_home() -> PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    let made = || {
        let path =
            PathBuf::from(format!("/tmp/muster-test/devenv-spanning-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the harness root should be writable");
        // SAFETY: the first thing each test here does, and the others wait for it, so no thread
        // of this binary has read the environment yet. The seam reads it on the first request
        // rather than at load.
        unsafe {
            std::env::set_var("MUSTER_HOME", &path);
        }
        path
    };
    HOME.get_or_init(made).clone()
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(muster::dispatch(&bytes).as_slice()).expect("a response this build knows")
}
