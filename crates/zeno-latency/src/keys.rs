//! A key timed from where the app hands it to the core, with nothing declared by the pane's type
//! and with a hundred keys declared.
//!
//! The core runs in this process against a daemon of its own, as it does inside the app. A press
//! is the requests the app makes for one: with keys declared it offers the key to the type first,
//! before the input method sees it, and then sends it again for the pane's program.

use std::path::Path;
use std::time::Instant;

use zeno::proto::{
    AttachPane, KeyDown, KeyEvent, OpenWindow, PaneStateChanged, ReadWindow, Request, Startup,
    request, response,
};
use zeno_harness::until;

use crate::daemon::{Daemon, Stream};
use crate::navigation::{ask, dispatch, in_window};
use crate::stats::{Row, Verdict};
use crate::{ALPHABET, TIMEOUT, TYPING_GAP};

/// How much later a letter may show for the keys declared: well over a lookup, and well under what
/// anybody feels.
const ALLOWED_MS: f64 = 0.1;

const DECLARED: usize = 100;

pub(crate) fn run(binary: &Path, samples: usize) -> (Vec<Row>, Verdict) {
    let _turn = zeno::testing::fresh_session();
    let mut daemon = Daemon::spawn(binary);
    let pane = daemon.pane("cat");
    let shown = open_on(&daemon, &pane);
    let mut stream = Stream::attach(daemon.socket(), &pane);

    let declared = chords();
    let mut timings = [Vec::with_capacity(samples), Vec::with_capacity(samples)];
    for index in 0..samples {
        let letter = ALPHABET[index % ALPHABET.len()];
        for step in 0..2 {
            let which = (index + step) % 2;
            let keys = if which == 0 { &[][..] } else { &declared };
            zeno::testing::declare_type_keys(&shown.daemon_id, &pane, keys);
            // Not timed with what declaring them left to do, which no key of a person's follows.
            std::thread::sleep(TYPING_GAP / 2);
            let pressed = Instant::now();
            press(letter, !keys.is_empty());
            timings[which].push(stream.wait_for(letter, pressed, TIMEOUT).unwrap_or_else(|| {
                panic!("{:?} never came back within {TIMEOUT:?}", char::from(letter))
            }));
        }
    }
    let rows = vec![
        crate::row("key in the core, no declared keys", &timings[0]),
        crate::row(&format!("key in the core, {DECLARED} declared keys"), &timings[1]),
    ];
    let over = rows[1].median - rows[0].median;
    let verdict = Verdict {
        target: format!(
            "a key with {DECLARED} declared keys: median within {ALLOWED_MS} ms of one with none"
        ),
        measured: format!("{over:+.3} ms"),
        met: over <= ALLOWED_MS,
    };
    (rows, verdict)
}

/// Opens a window on `daemon` with the keyboard on `pane`, attached as a surface attaches it.
fn open_on(daemon: &Daemon, pane: &str) -> PaneStateChanged {
    let home = daemon.spawned();
    ask(&Request::new(request::Payload::Startup(Startup {
        config_path: home.zeno_config().to_string_lossy().into_owned(),
        state_path: home.root().join("windows/window-1.toml").to_string_lossy().into_owned(),
        tab_holders_path: home.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    ask(&Request::new(request::Payload::OpenWindow(OpenWindow::default())));
    let mut shown = None;
    until(
        "the window to hold the pane",
        || {
            let read = in_window(request::Payload::ReadWindow(ReadWindow::default()));
            let Some(response::Payload::Window(window)) = dispatch(&read).payload else {
                return false;
            };
            shown = window.panes.into_iter().find(|held| held.pane_id == pane);
            shown.is_some()
        },
        String::new,
    );
    let attach = in_window(request::Payload::AttachPane(AttachPane { pane_id: pane.to_string() }));
    let attached = dispatch(&attach).payload;
    assert!(matches!(attached, Some(response::Payload::Attached(_))), "{attached:?}");
    shown.expect("just waited for it")
}

fn press(letter: u8, offered_first: bool) {
    let down = KeyDown {
        key: Some(KeyEvent {
            action: "press".to_string(),
            key: format!("Key{}", char::from(letter.to_ascii_uppercase())),
            text: char::from(letter).to_string(),
            unshifted_codepoint: Some(u32::from(letter)),
            ..KeyEvent::default()
        }),
        ..KeyDown::default()
    };
    if offered_first {
        let offer = KeyDown { before_input_method: true, ..down.clone() };
        assert!(!handled(offer).to_type, "a letter nobody declared");
    }
    assert!(handled(down).to_pane, "the letter reached no program");
}

fn handled(down: KeyDown) -> zeno::proto::KeyHandled {
    match dispatch(&in_window(request::Payload::KeyDown(down))).payload {
        Some(response::Payload::KeyHandled(handled)) => handled,
        other => panic!("a press answered {other:?}"),
    }
}

/// Chords no letter typed alone matches.
fn chords() -> Vec<String> {
    let modifiers = ["ctrl+alt", "ctrl+shift", "alt+shift", "ctrl+alt+shift"];
    let letters = || ALPHABET.iter().map(|letter| char::from(*letter));
    modifiers
        .iter()
        .flat_map(|held| letters().map(move |letter| format!("{held}+{letter}")))
        .take(DECLARED)
        .collect()
}
