//! Upgrading the app: the line the shell handed over at launch runs in a new tab on this
//! machine's daemon, with the keyboard on it, and a shell that found nothing to upgrade with is
//! the refusal.

use std::path::{Path, PathBuf};

use prost::Message;
use zeno::proto::{
    OpenWindow, ReadWindow, ReloadConfig, Request, Response, Startup, UpgradeZeno, request,
    response,
};
use zeno_harness::requests::{create, in_new_tab, make, shape, snapshot, until_text};
use zeno_harness::{Control, Daemon, until};

/// A fake `install-release` stands in for the bundled release installer: the tab runs exactly what
/// the shell handed over, and it is a tab of its own on the daemon here, named, with the keyboard
/// in it.
#[test]
fn an_upgrade_runs_the_shells_line_in_a_tab_of_its_own() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let scratch = scratch("upgrade");
    let installer = fake_installer(&scratch);
    let ran = scratch.join("installer.ran");
    let line = format!("'{}' --yes", installer.display());
    open_window(&daemon, &line, "");

    let made = match answer(request::Payload::UpgradeZeno(UpgradeZeno::default())).payload {
        Some(response::Payload::Made(made)) => made,
        other => panic!("an upgrade answered {other:?}"),
    };
    let record = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == made.pane_id);
    let record = record.expect("the upgrade's pane is on the daemon here");
    assert_eq!(record.command.as_deref(), Some(format!("{line} --track stable").as_str()));
    assert_eq!(tab_label(&mut control, &made.pane_id).as_deref(), Some("⬆️ Upgrade Zeno"));
    assert_eq!(keyboard_pane(), made.pane_id, "the keyboard did not follow the upgrade");
    until(
        "the fake installer to run",
        || std::fs::read_to_string(&ran).is_ok_and(|text| !text.is_empty()),
        || format!("{} was never written", ran.display()),
    );
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "--yes --track stable\n");
}

/// The track is read when the upgrade is asked for, so saving the file is enough to change it.
#[test]
fn an_upgrade_follows_the_track_the_config_names_now() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let scratch = scratch("upgrade-track");
    let line = format!("'{}' --yes", fake_installer(&scratch).display());
    open_window(&daemon, &line, "");

    let mut asked_with = Vec::new();
    for track in ["nightly", "stable"] {
        daemon.zeno_config_with(&format!("release_track = \"{track}\""));
        let reloaded = answer(request::Payload::ReloadConfig(ReloadConfig::default()));
        assert!(
            !matches!(reloaded.payload, Some(response::Payload::Failure(_))),
            "the config was refused: {reloaded:?}"
        );
        let made = match answer(request::Payload::UpgradeZeno(UpgradeZeno::default())).payload {
            Some(response::Payload::Made(made)) => made.pane_id,
            other => panic!("an upgrade answered {other:?}"),
        };
        let record = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == made);
        asked_with.extend(record.and_then(|pane| pane.command));
    }
    assert_eq!(asked_with, ["nightly", "stable"].map(|track| format!("{line} --track {track}")));
}

/// An earlier upgrade's pane outlives the app it upgraded, so the next upgrade runs beside it
/// rather than being refused for a name that pane still holds.
#[test]
fn a_second_upgrade_runs_beside_the_first() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let scratch = scratch("upgrade-twice");
    let installer = fake_installer(&scratch);
    open_window(&daemon, &format!("'{}' --yes", installer.display()), "");

    let mut made = Vec::new();
    for _ in 0..2 {
        match answer(request::Payload::UpgradeZeno(UpgradeZeno::default())).payload {
            Some(response::Payload::Made(upgrade)) => made.push(upgrade.pane_id),
            other => panic!("an upgrade answered {other:?}"),
        }
    }
    assert_ne!(made[0], made[1], "the second upgrade made no pane of its own");
    for pane in &made {
        assert_eq!(tab_label(&mut control, pane).as_deref(), Some("⬆️ Upgrade Zeno"));
    }
}

/// The shell's own sentence is the refusal, word for word, and nothing is made.
#[test]
fn an_upgrade_the_shell_refused_says_why_and_makes_nothing() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let why = "Zeno was not upgraded: this build does not carry the release installer.";
    open_window(&daemon, "", why);

    let refused = answer(request::Payload::UpgradeZeno(UpgradeZeno::default()));
    assert_eq!(failure(&refused), why);
    assert_eq!(snapshot(&mut control).panes.len(), 1, "a pane was made anyway");
}

/// A shell that named no way at all, as any but the macOS one does, is refused too, rather
/// than running nothing in a new tab.
#[test]
fn an_upgrade_with_no_way_named_is_refused() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    open_window(&daemon, "", "");

    let refused = answer(request::Payload::UpgradeZeno(UpgradeZeno::default()));
    assert!(failure(&refused).contains("named no way to upgrade itself"), "{refused:?}");
    assert_eq!(snapshot(&mut control).panes.len(), 1, "a pane was made anyway");
}

fn open_window(daemon: &Daemon, command: &str, refused: &str) {
    for payload in [
        request::Payload::Startup(Startup {
            config_path: daemon.zeno_config().to_string_lossy().into_owned(),
            upgrade_command: command.to_string(),
            upgrade_refused: refused.to_string(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        let response = answer(payload);
        if let Some(response::Payload::Failure(failure)) = &response.payload {
            panic!("the core refused: {}", failure.reason);
        }
    }
    until(
        "the window to show a tab",
        || !keyboard_pane().is_empty(),
        || "the window shows nothing".to_string(),
    );
}

/// A stand-in for `install-release` that writes down what it was asked and does nothing else.
fn fake_installer(directory: &Path) -> PathBuf {
    let installer = directory.join("install-release");
    zeno_harness::write_script(
        &installer,
        &format!("echo \"$@\" >> '{}/installer.ran'\n", directory.display()),
    );
    installer
}

fn scratch(name: &str) -> PathBuf {
    let path = PathBuf::from(format!("/tmp/zeno-test/{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("the scratch directory can be made");
    path
}

/// The name of the tab holding `pane`, as the daemon holds it.
fn tab_label(control: &mut Control, pane: &str) -> Option<String> {
    let tab = snapshot(control)
        .tabs
        .into_iter()
        .find(|tab| tab.root.as_ref().is_some_and(|root| shape(root).contains(pane)))
        .expect("the pane is in a tab on the daemon here");
    tab.label.and_then(|label| label.text)
}

/// The pane with the keyboard.
fn keyboard_pane() -> String {
    let Some(response::Payload::Window(window)) =
        answer(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        return String::new();
    };
    window.view.unwrap_or_default().keyboard_pane_id
}

fn failure(response: &Response) -> String {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => failure.reason.clone(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}
