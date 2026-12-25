use std::path::Path;
use std::process::Command;

use prost::Message;
use zeno::proto::{OpenWindow, Request, Response, Startup, request, response};
use zeno_harness::requests::{create, in_new_tab, make, snapshot};
use zeno_harness::{Daemon, until_some};

#[test]
fn an_upgrade_from_a_local_pane_runs_the_installer_and_returns_its_status() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let installer = fake_installer(daemon.root());
    let socket = open_window(&daemon, &format!("'{}' --yes", installer.display()), "");
    until_some("the app to see the calling pane", || {
        let (code, out, _) = zeno(&["window", "--json"], &socket, "");
        (code == 0 && out.contains("\"pane\":\"p1\"")).then_some(())
    });

    let (code, out, errors) = zeno(&["upgrade"], &socket, "p1");
    assert_eq!(code, 23, "`zeno upgrade` returned {code}: {errors}");
    assert_eq!(out, "--yes --track stable p1 test-credential\n");
    assert_eq!(errors, "installer stderr\n");
    assert_eq!(snapshot(&mut control).panes.len(), 1);
}

#[test]
fn an_upgrade_the_app_cannot_do_is_refused_with_its_reason() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let why = "Zeno was not upgraded: this build does not carry the release installer.";
    let socket = open_window(&daemon, "", why);

    let (code, _, errors) = zeno(&["upgrade"], &socket, "");
    assert_eq!(code, 1, "a refusal exits 1, got {code}: {errors}");
    assert!(errors.contains(why), "the refusal lost the app's reason: {errors}");
}

/// Starts the window as the app would, with its upgrade line or its refusal, and returns the
/// socket a pane would be handed.
fn open_window(daemon: &Daemon, command: &str, refused: &str) -> String {
    let socket = daemon.root().join("command.sock").to_string_lossy().into_owned();
    for payload in [
        request::Payload::Startup(Startup {
            config_path: daemon.zeno_config().to_string_lossy().into_owned(),
            command_socket_path: socket.clone(),
            upgrade_command: command.to_string(),
            upgrade_refused: refused.to_string(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        let bytes = Request::new(payload).encode_to_vec();
        let response = Response::decode(zeno::dispatch(&bytes).as_slice())
            .expect("the core answers with a response this build knows");
        if let Some(response::Payload::Failure(failure)) = &response.payload {
            panic!("the core refused: {}", failure.reason);
        }
    }
    socket
}

fn fake_installer(directory: &Path) -> std::path::PathBuf {
    let installer = directory.join("install-release");
    zeno_harness::write_script(
        &installer,
        "echo \"$* $ZENO_PANE $GH_TOKEN\"\necho 'installer stderr' >&2\nexit 23\n",
    );
    installer
}

fn zeno(argv: &[&str], socket: &str, pane: &str) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(argv)
        .env_clear()
        .env("ZENO_SOCKET", socket)
        .env("ZENO_PANE", pane)
        .env("GH_TOKEN", "test-credential")
        .output()
        .unwrap_or_else(|error| panic!("the zeno binary could not be run: {error}"));
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}
