//! A window coming back the size it was left, against a real daemon.
//!
//! The fit rules are pinned by `window-frame.json` and the file format by
//! `composition_saved.rs`. What needs a session is the round trip between them: that a shell
//! asking where to open is answered against the screens it reported, that saying where it
//! settled reaches the same file the arrangement does, and that a frame naming no window is
//! refused rather than taken as the front window's.
//!
//! The roster's width rides the same round trip, into the same `[window]` table.
//!
//! The seam's session is reset between tests and they take their turns through
//! `zeno::testing::fresh_session`, which is what the first line of each one is asking for.

use prost::Message;
use zeno::proto::{
    OpenWindow, Quitting, ReadWindowFrame, Request, Response, SetSidebarWidth, SetWindowFrame,
    Startup, WindowFrame, WindowRect, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::composition::presentation::{Frame, Presentation};
use zeno_core::composition::saved::{Saved, to_toml};
use zeno_harness::Daemon;

/// The laptop this test pretends to be running on, and the desk monitor it is not.
const LAPTOP: WindowRect = WindowRect { x: 0.0, y: 0.0, width: 1440.0, height: 875.0 };
const ON_A_MONITOR_THAT_IS_GONE: Frame =
    Frame { x: 3000.0, y: 200.0, width: 1200.0, height: 800.0 };

#[test]
fn a_window_comes_back_the_size_it_was_left() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // A previous run, which quit with the window on a display this machine no longer has.
    std::fs::write(
        &state,
        to_toml(&Saved {
            presentation: Presentation::default()
                .with_frame(Some(ON_A_MONITOR_THAT_IS_GONE), false),
            ..Saved::default()
        }),
    )
    .expect("the scratch config directory is writable");

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));

    // Asked before the window is on screen, which is the whole reason this is a question and
    // not an event. The saved rectangle is nowhere near the only screen there is, so what comes
    // back is somewhere a person can reach rather than what the file said.
    let opening = frame_answer(&[LAPTOP]);
    let rect = opening.rect.expect("a saved rectangle should be answered with one");
    assert_eq!(
        (rect.width, rect.height),
        (1200.0, 800.0),
        "a window that fits the screen was resized to reach it"
    );
    assert!(
        rect.x >= LAPTOP.x && rect.x + rect.width <= LAPTOP.x + LAPTOP.width,
        "the window was opened off the side of the only screen there is: {rect:?}"
    );

    // Then where it actually opened. The shell holds that report until the core has named the
    // window, so it lands after the restore and the file says where the window is rather than
    // the monitor that is gone.
    let window = opened_window();
    assert_ok(&answer_in(
        &window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(rect), full_screen: false }),
            ..SetWindowFrame::default()
        }),
    ));

    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state)
        .unwrap_or_else(|e| panic!("the window wrote nothing to {}: {e}", state.display()));
    let saved = zeno_core::composition::saved::from_toml(&written)
        .expect("the core can read back what it just wrote");
    let kept = saved.presentation.frame.expect("the file records no rectangle at all");
    assert_eq!(
        (kept.x, kept.y, kept.width, kept.height),
        (rect.x, rect.y, rect.width, rect.height),
        "the file holds the rectangle from before the restore rather than where the window \
         actually is:\n{written}"
    );

    // And the same file the arrangement goes in, beside the roster's own setting rather than in
    // one of its own - a second file is a second thing that can be lost or left behind.
    assert!(
        written.contains("[window]") && written.contains("sidebar"),
        "the frame did not land in the [window] table beside the rest of the chrome:\n{written}"
    );

    // Full-screen is remembered as itself, and the rectangle underneath it is the one to come
    // back out to. macOS reports a full-screen window's frame as the whole display, so a
    // window that wrote that down would leave full-screen the size of somebody's monitor.
    assert_ok(&answer_in(
        &window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(rect), full_screen: true }),
            ..SetWindowFrame::default()
        }),
    ));
    let reopening = frame_answer(&[LAPTOP]);
    assert!(reopening.full_screen, "quitting from full-screen was not remembered");
    assert_eq!(
        reopening.rect.map(|r| (r.width, r.height)),
        Some((rect.width, rect.height)),
        "full-screen overwrote the size the window comes back out to"
    );

    // A shell that could not enumerate displays is a bug here rather than a machine with no
    // monitors, and moving somebody's window over one would turn that bug into a lost
    // arrangement.
    assert_eq!(
        frame_answer(&[]).rect.map(|r| (r.x, r.y)),
        Some((rect.x, rect.y)),
        "reporting no screens moved the window"
    );
}

/// A window AppKit has built but the core has not yet named moves as it is built. Named after
/// nothing, its report would be the front window's, and a maximized window would come back from
/// the next display change at a new window's default size.
#[test]
fn a_frame_naming_no_window_leaves_the_front_window_where_it_is() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    let window = opened_window();
    let maximized = WindowRect { x: 0.0, y: 0.0, width: 1440.0, height: 875.0 };
    assert_ok(&answer_in(
        &window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(maximized), full_screen: false }),
            ..SetWindowFrame::default()
        }),
    ));

    let nameless = answer(request::Payload::SetWindowFrame(SetWindowFrame {
        frame: Some(WindowFrame {
            rect: Some(WindowRect { x: 240.0, y: 137.0, width: 960.0, height: 600.0 }),
            full_screen: false,
        }),
        ..SetWindowFrame::default()
    }));
    assert!(
        matches!(nameless.payload, Some(response::Payload::Failure(_))),
        "a frame naming no window was accepted: {nameless:?}"
    );

    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state).expect("the window wrote its state");
    let kept = zeno_core::composition::saved::from_toml(&written)
        .expect("the core can read back what it just wrote")
        .presentation
        .frame
        .expect("the file records no rectangle at all");
    assert_eq!(
        (kept.width, kept.height),
        (maximized.width, maximized.height),
        "a frame naming no window resized the front window:\n{written}"
    );
}

#[test]
fn the_roster_keeps_the_width_it_was_dragged_to() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    let saved_width = || {
        zeno::testing::flush_arrangements();
        let written = std::fs::read_to_string(&state).expect("the window wrote its state");
        zeno_core::composition::saved::from_toml(&written)
            .expect("the core can read back what it just wrote")
            .presentation
            .sidebar_width
    };

    assert_ok(&answer(request::Payload::SetSidebarWidth(SetSidebarWidth { width: 262.0 })));
    assert!((saved_width() - 262.0).abs() < f64::EPSILON, "the drag's width was not written down");

    // Dragged past the widest the list may be, which is where a drag across the window ends up.
    // What is written is the limit, so the next launch opens a list that is still usable.
    assert_ok(&answer(request::Payload::SetSidebarWidth(SetSidebarWidth { width: 5000.0 })));
    let widest = *Presentation::SIDEBAR_WIDTHS.end();
    assert!((saved_width() - widest).abs() < f64::EPSILON, "a width past the limit was kept");
}

#[test]
fn quitting_after_publish_saves_the_latest_arrangement_for_the_next_launch() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");
    let startup = Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        ..Startup::default()
    };
    assert_ok(&answer(request::Payload::Startup(startup.clone())));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    for width in [215.0, 240.0, 265.0] {
        assert_ok(&answer(request::Payload::SetSidebarWidth(SetSidebarWidth { width })));
    }
    assert_ok(&answer(request::Payload::Quitting(Quitting::default())));
    let saved = std::fs::read_to_string(&state).expect("quitting flushed the window's arrangement");
    let width =
        zeno_core::composition::saved::from_toml(&saved).unwrap().presentation.sidebar_width;
    assert!((width - 265.0).abs() < f64::EPSILON);
    drop(turn);

    let _turn = zeno::testing::fresh_session();
    assert_ok(&answer(request::Payload::Startup(startup)));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    zeno::testing::flush_arrangements();
    let restored = std::fs::read_to_string(&state).unwrap();
    let width =
        zeno_core::composition::saved::from_toml(&restored).unwrap().presentation.sidebar_width;
    assert!((width - 265.0).abs() < f64::EPSILON);
}

/// What the core says about where to open, given these screens.
fn frame_answer(screens: &[WindowRect]) -> WindowFrame {
    let response =
        answer(request::Payload::ReadWindowFrame(ReadWindowFrame { screens: screens.to_vec() }));
    match response.payload {
        Some(response::Payload::WindowFrame(frame)) => frame,
        other => panic!("expected a window frame, and the core answered {other:?}"),
    }
}

/// Opens the window the session was started for, and gives back the name the core gave it.
fn opened_window() -> String {
    match answer(request::Payload::OpenWindow(OpenWindow::default())).payload {
        Some(response::Payload::Opened(opened)) => opened.window,
        other => panic!("expected the window to open, and the core answered {other:?}"),
    }
}

fn answer(payload: request::Payload) -> Response {
    answer_request(&Request::new(payload))
}

fn answer_in(window: &str, payload: request::Payload) -> Response {
    answer_request(&Request::new(payload).for_window(window))
}

fn answer_request(request: &Request) -> Response {
    let bytes = request.encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
