//! Putting the roster away, and finding it still away next time.
//!
//! The rules for reading the file back are pinned by `composition_saved.rs`, and the chord
//! that dispatches this by `bindings.json`. What needs a real daemon is the round trip
//! between them: that asking for it changes what the core says, that the answer reaches the
//! same file the arrangement does, and that a window opening onto it starts where it left off.
//!
//! Asserted through the event rather than by reading the core's state, because the event is
//! the whole of what a shell has to go on - a window shows the list because it was told to,
//! and a core that changed its mind privately would look identical from inside.
//!
//! One test here so far, and no longer because a second could not be had: the seam's session
//! is reset between tests and they take their turns through `zeno::testing::fresh_session`,
//! which is what the first line of each one is asking for.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    Appearance, Event, OpenWindow, PresentationChanged, ReadAppearance, ReloadConfig, Request,
    Response, SetHiddenCollapsed, SetNeedsYouFolded, Startup, ToggleSidebar, event, request,
    response,
};
use zeno::testing::assert_ok;
use zeno_harness::{Daemon, until};

/// An error opens a roster that was put away, once. Put away again while the same error stands,
/// the roster stays away when that error's sentence changes: the error is one somebody has seen
/// (kan a_2P5Y6Fy7L).
#[test]
fn a_roster_put_away_stays_away_for_an_error_it_already_showed() {
    let _turn = zeno::testing::fresh_session();
    // Switched off for the reason `putting_the_roster_away_is_remembered` gives: it is another
    // error, and this test is about which errors move the roster.
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let state = config.with_file_name("window.toml");

    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let put_away = || {
        assert_ok(&answer(request::Payload::ToggleSidebar(ToggleSidebar {})));
        until(
            "the roster to be put away",
            || latest().is_some_and(|p| !p.sidebar),
            || format!("the core still says {:?}", latest()),
        );
    };
    let original = std::fs::read_to_string(&config).unwrap_or_default();
    let refuse = |line: &str| {
        std::fs::write(&config, format!("{original}\n{line}\n")).expect("the config is writable");
        let _ = answer(request::Payload::ReloadConfig(ReloadConfig::default()));
    };
    until(
        "the core to say what the window shows of itself",
        || latest().is_some_and(|p| p.sidebar),
        || format!("the core says {:?}", latest()),
    );
    put_away();

    refuse("not_a_key_zeno_reads = 1");
    until(
        "a refused config to open the roster it would have had nowhere to appear in",
        || latest().is_some_and(|p| p.sidebar),
        || format!("the core says {:?}", latest()),
    );

    put_away();
    refuse("another_key_zeno_does_not_read = 2");
    // The reload answers after the problem is raised and every roster reconciled, so a roster
    // opened for it would already say so.
    assert!(
        latest().is_some_and(|p| !p.sidebar),
        "a roster put away was opened again for the error it had already shown: {:?}",
        latest()
    );
}

#[test]
fn putting_the_roster_away_is_remembered() {
    let _turn = zeno::testing::fresh_session();
    // Nothing here starts a bridge, so the pane below is one that never becomes typeable -
    // and that is an error, which opens a roster this test has just put away. Switched off
    // rather than sized generously, because a deadline crossed on a loaded runner would fail
    // this test with an assertion about the roster and no hint that a watchdog moved it.
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);

    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    // Told without being asked, and before anything is toggled. A shell holding its own
    // default would agree with this by luck until the default moved.
    until(
        "the core to say what the window shows of itself",
        || latest().is_some(),
        || "no PresentationChanged arrived at all".to_string(),
    );
    assert!(
        latest().expect("just waited for it").sidebar,
        "a first launch opened with the roster hidden, so a pane nobody is showing has no \
         way to be found"
    );

    assert_ok(&answer(request::Payload::ToggleSidebar(ToggleSidebar {})));
    until(
        "the roster to be put away",
        || latest().is_some_and(|p| !p.sidebar),
        || format!("the core still says {:?}", latest()),
    );

    // The same file the arrangement goes in, written by the same settle. A second file, or a
    // second thing that has to remember to save, is a second thing that can forget.
    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state)
        .unwrap_or_else(|e| panic!("the window wrote nothing to {}: {e}", state.display()));
    assert!(
        written.contains("[window]") && written.contains("sidebar = false"),
        "the file does not record that the roster was put away:\n{written}"
    );

    // And what a next launch would make of it. Read through the core's own rules rather than
    // by looking for a string, since that is the path the next launch takes.
    let saved = zeno_core::composition::saved::from_toml(&written)
        .expect("the core can read back what it just wrote");
    assert!(
        !saved.presentation.sidebar,
        "reopening would put the roster back, so the decision did not survive the file"
    );

    // Back again, because a toggle that only works one way is a toggle nobody can undo.
    assert_ok(&answer(request::Payload::ToggleSidebar(ToggleSidebar {})));
    until(
        "the roster to come back",
        || latest().is_some_and(|p| p.sidebar),
        || format!("the core still says {:?}", latest()),
    );
}

/// Folding the Hidden caption is answered with the presentation that says so, and written down
/// with the rest of `[window]`, so the next launch opens the list folded.
#[test]
fn folding_the_hidden_caption_is_remembered() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // Cleared, so the first wait below is for this session's answer rather than one an earlier
    // test in this process left behind.
    *PRESENTATION.lock().expect("a panicking test poisoned the presentation") = None;
    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the core to say what the window shows of itself",
        || latest().is_some(),
        || "no PresentationChanged arrived at all".to_string(),
    );
    assert!(
        !latest().expect("just waited for it").hidden_collapsed,
        "a first launch opened with the Hidden caption folded"
    );

    let fold = |collapsed| {
        assert_ok(&answer(request::Payload::SetHiddenCollapsed(SetHiddenCollapsed { collapsed })));
        until(
            "the core to answer with the caption as asked",
            || latest().is_some_and(|p| p.hidden_collapsed == collapsed),
            || format!("the core still says {:?}", latest()),
        );
    };
    fold(true);
    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state)
        .unwrap_or_else(|e| panic!("the window wrote nothing to {}: {e}", state.display()));
    let saved = zeno_core::composition::saved::from_toml(&written)
        .expect("the core can read back what it just wrote");
    assert!(
        saved.presentation.hidden_collapsed,
        "reopening would unfold the caption, so the fold did not reach the file:\n{written}"
    );

    // And open again, which is the same request with the other answer.
    fold(false);
}

#[test]
fn folding_needs_you_is_announced_and_saved() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");
    *PRESENTATION.lock().expect("presentation") = None;
    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    assert_ok(&answer(request::Payload::SetNeedsYouFolded(SetNeedsYouFolded { folded: true })));
    until(
        "fold announcement",
        || latest().is_some_and(|p| p.needs_you_folded),
        || format!("{:?}", latest()),
    );
    zeno::testing::flush_arrangements();
    let file = std::fs::read_to_string(state).expect("saved window");
    let saved = zeno_core::composition::saved::from_toml(&file).expect("read saved window");
    assert!(saved.presentation.needs_you_folded);
}

#[test]
fn a_theme_repaints_on_reload_and_a_refused_theme_leaves_the_palette_in_force() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let theme = daemon.root().join("colors.toml");
    std::fs::write(&theme, "[colors]\nbackground = \"#202040\"\n").unwrap();
    let config = daemon.zeno_config_with("theme = \"./colors.toml\"");
    *APPEARANCE.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    let read = || {
        let response = answer(request::Payload::ReadAppearance(ReadAppearance {}));
        let Some(response::Payload::Appearance(appearance)) = response.payload else {
            panic!("appearance returned {response:?}")
        };
        appearance
    };
    assert_eq!(read().background, "#202040");
    assert_eq!(read().dark, None, "the theme file does not say");

    std::fs::write(
        &theme,
        "[colors]\nbackground = \"#333366\"\n[chrome.header]\ntext = \"#eeeeff\"",
    )
    .unwrap();
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    let accepted = read();
    assert_eq!(accepted.background, "#333366");
    assert_eq!(accepted.header_colors.as_ref().unwrap().text, "#eeeeff");
    assert_eq!(APPEARANCE.lock().unwrap().as_ref(), Some(accepted.as_ref()));

    std::fs::write(&theme, "[colors]\nbackground = \"wrong\"\n").unwrap();
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    assert_eq!(read(), accepted);

    daemon.zeno_config();
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    let cleared = read();
    assert_eq!(cleared.background, "#1a1b26", "no theme named is Tokyo Night");
    assert!(cleared.header_colors.is_none());
    assert_eq!(cleared.dark, Some(true));
}

/// The renderer is told the scrollback limit the daemons are, so a surface and its pane's daemon
/// hold the same amount of history: the default with none configured, and the file's on reload.
#[test]
fn the_renderer_is_told_the_scrollback_limit_in_force() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    let read = || {
        let response = answer(request::Payload::ReadAppearance(ReadAppearance {}));
        let Some(response::Payload::Appearance(appearance)) = response.payload else {
            panic!("appearance returned {response:?}")
        };
        appearance.scrollback_bytes
    };
    assert_eq!(read(), Some(50_000_000));

    daemon.zeno_config_with("scrollback_bytes = 2000000");
    *APPEARANCE.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(note_presentation));
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    assert_eq!(read(), Some(2_000_000));
    let announced =
        APPEARANCE.lock().unwrap().as_ref().and_then(|appearance| appearance.scrollback_bytes);
    assert_eq!(announced, Some(2_000_000), "the reload announces it");
}

static APPEARANCE: Mutex<Option<Appearance>> = Mutex::new(None);
static PRESENTATION: Mutex<Option<PresentationChanged>> = Mutex::new(None);

extern "C" fn note_presentation(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::PresentationChanged(presentation)) => {
            *PRESENTATION.lock().expect("a panicking test poisoned the presentation") =
                Some(presentation);
        }
        Some(event::Payload::AppearanceChanged(changed)) => {
            *APPEARANCE.lock().expect("a panicking test poisoned the appearance") =
                changed.appearance;
        }
        _ => {}
    }
}

fn latest() -> Option<PresentationChanged> {
    *PRESENTATION.lock().expect("a panicking test poisoned the presentation")
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

/// A launch with no config file draws the default theme, so the daemons have to be told its
/// colors as well, or a program asking a pane for them hears libghostty's instead.
#[test]
fn a_launch_with_no_config_file_tells_the_daemons_the_default_themes_palette() {
    let _turn = zeno::testing::fresh_session();
    assert_ok(&answer(request::Payload::Startup(Startup::default())));
    let settings = zeno::testing::daemon_settings().expect("the daemons are told something");
    assert!(
        !settings.link_rules_generation.is_empty(),
        "with no plugin code the push still makes this machine's daemon the workstation"
    );
    assert_eq!(
        settings,
        zeno_core::daemon_settings::DaemonSettings {
            link_rules_generation: settings.link_rules_generation.clone(),
            ..zeno_core::daemon_settings::DaemonSettings::default()
        }
    );
    assert!(settings.palette.is_some(), "the default theme names its colors");
}
