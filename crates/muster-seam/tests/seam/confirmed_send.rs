//! Whether `pane send --confirm` actually catches a message the pane never showed.
//!
//! Without the flag a send answers the same way whether the program in the pane received a word
//! of it: the daemon takes the request, the request succeeded, and that is all anybody is told.
//! A pane whose terminal is in canonical mode drops a line over 1024 bytes whole and says
//! nothing (`observations/herdr-0.8.0.md` section 25), and a harness that folds a long paste
//! into a placeholder draws nothing either - the sender sees exit 0 for both.
//!
//! Staged against a program that takes the beginning of what it is handed and drops the rest,
//! which is what the failure looked like from the outside when it was found (kan a_2ImLVumEP).
//! The two sends differ only in length, so nothing but the length can explain the two answers.
//!
//! In the seam rather than in the CLI because that is where the check lives: the CLI holds no
//! logic, and a second caller wanting the same certainty - a chord, an API client - has to get
//! the same answer.

use std::path::{Path, PathBuf};

use muster::proto::{
    OpenWindow, ReadPane, Request, Response, SendToPane, Startup, request, response,
};
use muster::testing::assert_ok;
use muster_daemon_proto::pane_request;
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until};
use prost::Message;

/// How much of a message the fixture draws before it starts dropping.
///
/// Short enough that a one-word send fits inside it and a sentence does not, so the two cases
/// below are one fixture and two lengths.
const DRAWS: usize = 20;

/// What the fixture prints once it has taken the terminal and is reading.
const READING: &str = "fixture-is-reading";

/// How long the slow fixture below sits on a message before drawing it.
///
/// Between the two numbers that matter, with room either side. The slowest an honest pane was
/// measured taking to draw what it was handed is 54ms, so a confirmation that reads once and
/// gives up fails this deterministically rather than occasionally; and it is well inside the
/// read-back budget, so a confirmation that waits passes it with margin to spare
/// on a runner slower than the machine it was written on.
const DRAWS_AFTER: f32 = 0.3;

#[test]
fn a_window_passes_the_canonical_guard_and_force_to_the_daemon() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_built();
    make(
        &mut daemon.connect(),
        pane_request::Create {
            command: Some(format!(
                "{}; echo {READING}; exec cat",
                muster_harness::stty("icanon icrnl -inlcr -igncr -echo")
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);
    let send = |force| {
        answer(request::Payload::SendToPane(SendToPane {
            pane_id: pane.clone(),
            text: "x".repeat(5000),
            enter: true,
            force,
            ..SendToPane::default()
        }))
    };
    let refusal = refused(&send(false));
    assert!(refusal.contains("canonical mode") && refusal.contains("--force"), "{refusal}");
    assert_ok(&send(true));
}

/// A confirmed send to a pane that draws what it is handed, only later than an echo would, is
/// confirmed: slow is not the same as deaf.
#[test]
fn a_send_the_pane_draws_late_is_confirmed_rather_than_refused() {
    let _turn = muster::testing::fresh_session();
    let drawing = scratch("confirmed-send-late");
    let daemon = daemon_running(&slow_fixture(&drawing, 0));

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);

    // The whole claim: a pane that is slow rather than deaf is confirmed. A send is accepted
    // once the daemon holds the bytes, which is before the program has read them, echoed them
    // and had that reach the daemon's copy of the screen - so a confirmation that reads at that
    // moment and gives up refuses a message that arrived, which is the one answer this flag
    // exists to make impossible.
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane,
        text: "hello".to_string(),
        confirm: true,
        ..SendToPane::default()
    })));

    let _ = std::fs::remove_dir_all(&drawing);
}

/// A confirmed send whose own output scrolls it far up the pane before anything reads it is still
/// confirmed. `seq 1 100000` sent to a shell does this: by the first read after the echo, the
/// echoed line is thousands of rows above the bottom, and a confirmation that only ever looks near
/// the bottom refuses a command that ran - inviting a caller to run it twice.
#[test]
fn a_send_whose_output_scrolls_it_away_is_still_confirmed() {
    let _turn = muster::testing::fresh_session();
    let drawing = scratch("confirmed-send-scrolled");
    let daemon = daemon_running(&slow_fixture(&drawing, 2000));

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);

    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane,
        text: "run the thing".to_string(),
        confirm: true,
        ..SendToPane::default()
    })));

    let _ = std::fs::remove_dir_all(&drawing);
}

/// A confirmed send the pane drew only the start of is refused, naming the pane, while the same
/// send unconfirmed and a short one confirmed both succeed - so only the length explains it.
#[test]
fn a_send_the_pane_never_showed_is_refused_rather_than_reported_as_done() {
    let _turn = muster::testing::fresh_session();
    let drawing = scratch("confirmed-send");
    let daemon = daemon_running(&fixture(&drawing));

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);

    // Short enough to be drawn whole, so the pane shows it and the check finds it. Without this
    // half, a `--confirm` that refused everything would pass the half below.
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane.clone(),
        text: "hello".to_string(),
        confirm: true,
        ..SendToPane::default()
    })));

    // And the same send, longer than the fixture will draw. The message reaches the pane in
    // full - nothing here truncates it - and the program shows the first of it, which is
    // exactly what a caller cannot tell from success.
    let refusal = refused(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane.clone(),
        text: "please read AGENTS.md end to end before you touch anything at all, and say what \
               you found before you change any of it"
            .to_string(),
        confirm: true,
        ..SendToPane::default()
    })));
    assert!(
        refusal.contains(&pane),
        "the refusal has to name the pane, since a caller driving four agents cannot act on \
         one that does not. It said: {refusal}"
    );

    // The same message without the flag is a success, which is the behaviour every caller that
    // did not ask for a round trip still gets.
    assert_ok(&answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane,
        text: "please read AGENTS.md end to end before you touch anything at all, and say what \
               you found before you change any of it"
            .to_string(),
        ..SendToPane::default()
    })));

    let _ = std::fs::remove_dir_all(&drawing);
}

/// A send to a daemon the window has lost is refused rather than answered as sent. Nothing
/// was queued, so exit 0 would tell an agent its instruction landed when not a byte of it did
/// (kan a_2LOHfLmsL, where a sender believed a lost message and never resent it).
#[test]
fn a_send_to_a_daemon_that_has_gone_is_refused() {
    let _turn = muster::testing::fresh_session();
    let mut daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    daemon.kill();

    let last = std::cell::RefCell::new(None);
    until(
        "a send to the stopped daemon to be refused",
        || {
            let sent = answer(request::Payload::SendToPane(SendToPane {
                pane_id: pane.clone(),
                text: "hello".to_string(),
                ..SendToPane::default()
            }));
            let refused = matches!(sent.payload, Some(response::Payload::Failure(_)));
            *last.borrow_mut() = Some(sent);
            refused
        },
        || format!("the send kept answering {:?}", last.borrow()),
    );
}

/// A dialog that ignores a paste is answered with keys, and `--confirm` tells the two apart: a
/// pasted `2` the dialog ignored is refused although "2." was on screen all along, which is what
/// a Codex approval prompt was confirmed for while ignoring it; a pressed `down` that moved the
/// selection, and the Return that took it, are confirmed by the pane changing.
#[test]
fn a_dialog_is_answered_with_keys_and_a_paste_it_ignored_is_not_confirmed() {
    let _turn = muster::testing::fresh_session();
    let drawing = scratch("confirmed-send-dialog");
    let daemon = daemon_running(&dialog_fixture(&drawing));

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);

    let send = |text: &str, keys: &[&str], enter: bool| {
        answer(request::Payload::SendToPane(SendToPane {
            pane_id: pane.clone(),
            text: text.to_string(),
            keys: keys.iter().map(ToString::to_string).collect(),
            enter,
            confirm: true,
            ..SendToPane::default()
        }))
    };
    let ignored = refused(&send("2", &[], false));
    assert!(ignored.contains("--key"), "the refusal points at keys: {ignored}");

    let unknown = refused(&send("", &["down", "hyper+q"], false));
    assert!(unknown.contains("nothing was sent"), "{unknown}");
    assert!(read(&pane).contains("> 1. Review"), "a send with an unknown key wrote nothing");

    assert_ok(&send("", &["down"], false));
    assert!(read(&pane).contains("> 2. Trust all"), "the pane shows {:?}", read(&pane));
    assert_ok(&send("", &[], true));
    assert!(read(&pane).contains("chose 2. Trust all"), "the pane shows {:?}", read(&pane));

    let _ = std::fs::remove_dir_all(&drawing);
}

/// A program that takes a line and redraws, as Codex does on `/quit` or `/compact`, is not
/// called deaf: the pane changed and the text is gone, which says nothing either way, and a
/// refusal would have the caller send it again into whatever runs there now.
#[test]
fn a_line_the_program_took_and_redrew_away_is_unanswered_rather_than_refused() {
    let _turn = muster::testing::fresh_session();
    let drawing = scratch("confirmed-send-taken");
    let daemon = daemon_running(&redrawing_fixture(&drawing));

    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    wait_until_reading(&pane);

    let answered = answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane.clone(),
        text: "/compact".to_string(),
        enter: true,
        confirm: true,
        ..SendToPane::default()
    }));
    let Some(response::Payload::Unanswered(unanswered)) = answered.payload else {
        panic!(
            "a line the pane took answered {:?} rather than unanswered.\n  Impact: a caller told \
             it was not taken sends it again, into whatever the program left running.",
            answered.payload
        );
    };
    assert!(unanswered.reason.contains(&pane), "{}", unanswered.reason);
    assert!(read(&pane).contains("took 1 line"), "the pane shows {:?}", read(&pane));

    let _ = std::fs::remove_dir_all(&drawing);
}

/// A daemon holding one pane, running `program` in place of an interactive shell.
/// A send the daemon could not queue - the pane's program has stopped reading, and more waits for
/// it than the daemon holds - is refused naming why, as it is with no window, rather than answered
/// as sent with nothing typed.
#[test]
fn a_send_the_daemon_could_not_queue_is_refused() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_built();
    make(
        &mut daemon.connect(),
        pane_request::Create {
            command: Some(format!(
                "{}; printf ready; sleep 120",
                muster_harness::stty("raw -echo")
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.muster_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    let pane = the_only_pane();
    until("the pane's program to start", || read(&pane).contains("ready"), || read(&pane));
    // Far more than the pane's queue and its terminal's buffer hold together.
    let mut input = muster_harness::Input::connect(daemon.socket_path());
    let line = "x".repeat(256);
    for _ in 0..4096 {
        input.send(
            "p1",
            muster_daemon_proto::input_event::Input::Send(muster_daemon_proto::input_event::Send {
                text: line.clone(),
                ..Default::default()
            }),
        );
    }

    let last = std::cell::RefCell::new(String::new());
    until(
        "a send to the full pane to be refused",
        || {
            let sent = answer(request::Payload::SendToPane(SendToPane {
                pane_id: pane.clone(),
                text: "one more".to_string(),
                ..SendToPane::default()
            }));
            *last.borrow_mut() = format!("{sent:?}");
            matches!(sent.payload, Some(response::Payload::Failure(_)))
        },
        || format!("the send kept answering {}", last.borrow()),
    );
    assert!(last.borrow().contains("stopped reading its input"), "{}", last.borrow());
}

fn daemon_running(program: &Path) -> Daemon {
    let daemon = Daemon::start_built();
    make(
        &mut daemon.connect(),
        pane_request::Create {
            command: Some(format!("python3 {}", program.display())),
            ..create("p1", in_new_tab("t1"))
        },
    );
    daemon
}

/// The window's only pane, by Muster's name for it.
fn the_only_pane() -> String {
    let mut found = None;
    until(
        "the window to hold the daemon's pane",
        || {
            let Some(response::Payload::Window(window)) =
                answer(request::Payload::ReadWindow(muster::proto::ReadWindow::default())).payload
            else {
                return false;
            };
            found = window.panes.first().map(|pane| pane.pane_id.clone());
            found.is_some()
        },
        || "the window never listed a pane, so there was nothing to send to".to_string(),
    );
    found.expect("the wait above returns only once there is one")
}

/// Waits for the fixture's prompt, read back the way a caller would read it.
///
/// Through `ReadPane` rather than through the daemon, because what has to be true is that the
/// pane's text is reachable from here - which is the same route `--confirm` takes, and a
/// fixture whose output never arrived would otherwise look like a `--confirm` that does not
/// work.
fn wait_until_reading(pane: &str) {
    until(
        "the fixture to say it has taken the terminal",
        || read(pane).contains(READING),
        || format!("the pane shows {:?}", read(pane)),
    );
}

fn read(pane: &str) -> String {
    match answer(request::Payload::ReadPane(ReadPane {
        pane_id: pane.to_string(),
        ..ReadPane::default()
    }))
    .payload
    {
        Some(response::Payload::PaneText(text)) => text.text,
        _ => String::new(),
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = muster::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn refused(response: &Response) -> String {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => failure.reason.clone(),
        other => panic!(
            "a send the pane never showed answered {other:?} rather than refusing.\n  Impact: \
             `--confirm` reports success it has not got, which is the whole thing it exists to \
             stop - a caller instructing an agent has no way left to tell a message that landed \
             from one that did not."
        ),
    }
}

/// A directory this test owns, beside the daemon roots rather than inside one.
fn scratch(name: &str) -> PathBuf {
    let path = PathBuf::from(format!("/tmp/muster-test/{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("the harness root should be writable");
    path
}

/// A program that draws the first of what it is handed and silently drops the rest.
///
/// Not a caricature: a terminal that discards an over-long line echoes its start and looks
/// exactly like this from outside, and answered exit 0 before this flag existed.
///
/// It must not exit - the pane would drop back to its shell, and what the pane shows would
/// stop being this program's - so it loops rather than returning.
fn fixture(drawing: &Path) -> PathBuf {
    let script = drawing.join("draws-the-first-of-it.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import os, select, tty

# Raw and echoless, so what appears on this pane is only what this program chose to draw.
tty.setraw(0)
os.write(1, "{READING}".encode() + b"\r\n")

while True:
    if select.select([0], [], [], 0.2)[0]:
        try:
            chunk = os.read(0, 65536)
        except OSError:
            continue
        if not chunk:
            continue
        # A paste arrives fenced; the fence is not the message and drawing it would put
        # escape bytes on the screen for a reader to trip over.
        text = chunk.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"")
        os.write(1, text[:{DRAWS}] + b"\r\n")
"#
        ),
    )
    .expect("the scratch directory should be writable");
    script
}

/// A program drawing a two-option dialog the way a harness's select widget behaves: a down or up
/// arrow moves the selection and Return takes it, while a paste - digits and all - only redraws
/// the dialog as it was.
fn dialog_fixture(drawing: &Path) -> PathBuf {
    let script = drawing.join("dialog.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import os, select, tty

tty.setraw(0)
options = ["1. Review", "2. Trust all"]
chosen = 0

def draw():
    rows = ["{READING}"] + [("> " if i == chosen else "  ") + o for i, o in enumerate(options)]
    os.write(1, b"\x1b[2J\x1b[H" + "\r\n".join(rows).encode() + b"\r\n")

draw()
while True:
    if not select.select([0], [], [], 0.2)[0]:
        continue
    chunk = os.read(0, 65536)
    if chunk.startswith(b"\x1b[200~"):
        draw()
    elif chunk in (b"\x1b[B", b"\x1bOB"):
        chosen = min(chosen + 1, len(options) - 1)
        draw()
    elif chunk in (b"\x1b[A", b"\x1bOA"):
        chosen = max(chosen - 1, 0)
        draw()
    elif chunk == b"\r":
        os.write(1, ("chose " + options[chosen]).encode() + b"\r\n")
"#
        ),
    )
    .expect("the scratch directory should be writable");
    script
}

/// A program that draws everything it is handed, but not straight away, followed in the same write
/// by `lines_after` lines of output of its own.
///
/// The honest slow pane, which is what separates "did not receive it" from "has not drawn it
/// yet". A harness redrawing a composer around a long paste, and a pane whose daemon is at the
/// far end of an SSH forward, both take longer than an echo does. The lines after are a command
/// whose output lands before anything can read the echo above it.
fn slow_fixture(drawing: &Path, lines_after: usize) -> PathBuf {
    let script = drawing.join("draws-it-late.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import os, select, time, tty

tty.setraw(0)
os.write(1, "{READING}".encode() + b"\r\n")

while True:
    if select.select([0], [], [], 0.2)[0]:
        try:
            chunk = os.read(0, 65536)
        except OSError:
            continue
        if not chunk:
            continue
        text = chunk.replace(b"\x1b[200~", b"").replace(b"\x1b[201~", b"")
        time.sleep({DRAWS_AFTER})
        after = "".join(f"output line {{n}}\r\n" for n in range({lines_after})).encode()
        os.write(1, text + b"\r\n" + after)
"#
        ),
    )
    .expect("the scratch directory should be writable");
    script
}

/// A program that takes each line it is handed and redraws its screen without it: an empty
/// prompt and a count of what it took, as a harness does once a slash command has run.
fn redrawing_fixture(drawing: &Path) -> PathBuf {
    let script = drawing.join("takes-and-redraws.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/usr/bin/env python3
import os, select, tty

tty.setraw(0)
taken = 0

def draw():
    os.write(1, b"\x1b[2J\x1b[H" + "{READING}\r\ntook {{}} line\r\n> ".format(taken).encode())

draw()
while True:
    if not select.select([0], [], [], 0.2)[0]:
        continue
    if b"\r" in os.read(0, 65536):
        taken += 1
        draw()
"#
        ),
    )
    .expect("the scratch directory should be writable");
    script
}
