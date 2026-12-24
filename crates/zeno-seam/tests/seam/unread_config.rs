//! A first launch with a config file that does not parse. It opens on this machine's daemon as a
//! launch with no file does, and says what is wrong with the file until it is fixed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{Event, OpenWindow, ReloadConfig, Request, Startup, event, request};
use zeno::testing::assert_ok;
use zeno_harness::{Daemon, until};

use crate::tour_end_to_end::{DetachSession, SocketLink};
use crate::workspace::{answer, quiet_session, until_workspace};

#[test]
fn a_first_launch_with_a_broken_config_has_a_workspace_and_says_what_is_wrong() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let home = PathBuf::from(std::env::var_os("ZENO_HOME").expect("the test has a scratch home"));
    let socket = zeno_daemon_proto::install::socket_path(&home);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(daemon.socket_path(), &socket).expect("the socket can be linked");
    let _linked = SocketLink(socket);
    let _detach = DetachSession(&turn);
    let config = daemon.root().join("broken.toml");
    std::fs::write(&config, "theme = \"unfinished\n").unwrap();

    PROBLEMS.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    start(&daemon, &config);

    let mut control = daemon.connect();
    until_workspace(&mut control, "the first window to be in the workspace", |workspace| {
        workspace.windows.iter().any(|window| window.open && window.active_tab.is_some())
    });
    until("the file's fault to be listed", || told_of(&config), || format!("{:?}", problems()));

    std::fs::write(&config, "").unwrap();
    assert_ok(&answer(&Request::new(request::Payload::ReloadConfig(ReloadConfig::default()))));
    until("the fixed file to clear it", || !told_of(&config), || format!("{:?}", problems()));
}

fn start(daemon: &Daemon, config: &Path) {
    let path = |path: &Path| path.to_string_lossy().into_owned();
    assert_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: path(config),
        daemon_path: path(&zeno_harness::built_daemon()),
        daemon_data_path: path(daemon.data()),
        state_path: path(&daemon.root().join("windows/window-1.toml")),
        tab_holders_path: path(&daemon.root().join("holding/tabs.toml")),
        ..Startup::default()
    }))));
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
}

static PROBLEMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn problems() -> Vec<String> {
    PROBLEMS.lock().unwrap().clone()
}

fn told_of(config: &Path) -> bool {
    problems().iter().any(|detail| detail.contains(&*config.to_string_lossy()))
}

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::ProblemsChanged(changed)) = event.payload {
        *PROBLEMS.lock().unwrap() =
            changed.problems.into_iter().map(|problem| problem.detail).collect();
    }
}
