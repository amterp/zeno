//! The input connection: what a pane's program receives for keys, clicks, wheel turns, pastes,
//! `pane send` text and focus (MIP-3 section 6, Fencil: daemon-sole-pty-writer).
//!
//! Each pane here runs a program that puts its terminal in raw mode, sets whatever modes the
//! test is about, and copies everything it receives to a file. Expected bytes come from
//! libghostty's own encoders configured from a terminal fed the same modes, never written
//! out by hand, except where the decision is Ghostty's rather than an encoder's.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::support::*;
use proto::event::Event as Payload;
use proto::input_event::{self, Input as Event};
use zeno_core::input::{Chord, Key, KeyAction, KeyEvent, OptionAsAlt};
use zeno_harness::Input;
use zeno_vt::{KeyEncoder, KeyModes, MouseEncoder, MouseGeometry, Terminal, encode_paste};

/// libghostty's key codes, as a surface hands them over.
const KEY_A: u32 = 20;
const KEY_Z: u32 = 45;
const KEY_TAB: u32 = 64;
const KEY_ESCAPE: u32 = 120;
const MODS_SHIFT: u32 = 1;
const MODS_CTRL: u32 = 1 << 1;

const GRID: proto::Grid = proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 };

/// A pane whose program sets `modes` and then saves what it receives.
fn receiving(control: &mut Control, daemon: &Daemon, name: &str, modes: &[u8]) -> PathBuf {
    let out = daemon.root().join(name);
    // Exec keeps the shell's foreground process group, avoiding macOS's SIGTTIN race on fork.
    // The marker comes from Perl so the daemon already sees a program when it encodes keys.
    let mut modes_hex = String::with_capacity(modes.len() * 2);
    for byte in modes {
        write!(modes_hex, "{byte:02x}").unwrap();
    }
    let command = format!(
        "{} && exec perl -e 'syswrite STDERR, pack(\"H*\", shift) . \"ready\\n\"; exec \"cat\"' \
         '{modes_hex}' > {}",
        zeno_harness::stty("raw -echo"),
        out.display()
    );
    make(
        control,
        proto::pane_request::Create {
            command: Some(command),
            grid: Some(GRID),
            ..create(name, in_new_tab(&format!("t-{name}")))
        },
    );
    until_text(control, name, "ready");
    out
}

/// A terminal in the modes a pane's program set, for the encoders to be configured from.
fn after(modes: &[u8]) -> Terminal {
    let mut terminal = Terminal::new(80, 24).expect("a terminal");
    terminal.resize(80, 24, (10, 20)).expect("a size");
    terminal.write(modes);
    terminal
}

/// Waits until a pane's program has received exactly `expected`.
fn received(path: &Path, expected: &[u8]) {
    until(
        &format!("{} to hold {:?}", path.display(), String::from_utf8_lossy(expected)),
        || std::fs::read(path).is_ok_and(|bytes| bytes == expected),
        || {
            format!(
                "it holds {:?}",
                String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default())
            )
        },
    );
}

fn key(code: u32, text: &str) -> Event {
    Event::Key(input_event::Key {
        action: proto::KeyAction::Press.into(),
        key: code,
        text: text.to_string(),
        ..input_event::Key::default()
    })
}

fn mouse(action: proto::MouseAction, mods: u32) -> Event {
    Event::Mouse(input_event::Mouse {
        action: action.into(),
        button: proto::MouseButton::Left.into(),
        mods,
        x: 15.0,
        y: 25.0,
    })
}

fn wheel_up() -> Event {
    Event::Wheel(input_event::Wheel { dy: 1.0, x: 15.0, y: 25.0, ..input_event::Wheel::default() })
}

fn key_encoder(terminal: &Terminal) -> KeyEncoder {
    let mut encoder = KeyEncoder::new(KeyModes::default()).expect("an encoder");
    encoder.configure_from(terminal, OptionAsAlt::Never);
    encoder
}

fn mouse_encoder(terminal: &Terminal) -> MouseEncoder {
    let mut encoder = MouseEncoder::new().expect("an encoder");
    encoder.configure_from(terminal);
    encoder.set_geometry(MouseGeometry {
        screen_pixels: (800, 480),
        cell_pixels: (10, 20),
        padding: (0, 0, 0, 0),
    });
    encoder
}

fn mouse_event(action: zeno_vt::MouseAction, button: zeno_vt::MouseButton) -> zeno_vt::MouseEvent {
    zeno_vt::MouseEvent {
        action,
        button: Some(button),
        modifiers: zeno_core::input::Modifiers::NONE,
        position: (15.0, 25.0),
    }
}

#[test]
fn keys_are_encoded_against_the_programs_own_modes() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let kitty = b"\x1b[>1u";
    let out = receiving(&mut control, &daemon, "p1", kitty);
    let mut input = Input::connect(daemon.socket_path());
    input.send("p1", key(KEY_A, "a"));
    input.send("p1", key(KEY_ESCAPE, ""));

    let encoder = key_encoder(&after(kitty));
    let mut expected =
        encoder.encode(&KeyEvent { text: "a".to_string(), ..KeyEvent::press(Key::KeyA) }).unwrap();
    expected.extend(encoder.encode(&KeyEvent::press(Key::Escape)).unwrap());
    assert_eq!(&expected[expected.len() - 5..], b"\x1b[27u", "kitty flags reached the encoder");
    received(&out, &expected);
}

#[test]
fn a_paste_is_fenced_when_asked_for_and_held_when_it_would_run_unasked() {
    let daemon = daemon();
    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    let fenced = receiving(&mut control, &daemon, "fenced", b"\x1b[?2004h");
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    let paste = |text: &str, confirmed| {
        Event::Paste(input_event::Paste { text: text.to_string(), confirmed })
    };

    input.send("fenced", paste("one\ntwo", false));
    received(&fenced, &encode_paste("one\ntwo", true));

    input.send("plain", paste("x\ny", false));
    events_until(&mut control, "the paste held", |events| {
        events.iter().any(|event| {
            matches!(event.event.as_ref(), Some(Payload::PasteHeld(held))
                if held.pane == "plain" && held.text == "x\ny")
        })
    });
    input.send("plain", paste("single", false));
    input.send("plain", paste("x\ny", true));
    let mut expected = b"single".to_vec();
    expected.extend(encode_paste("x\ny", false));
    received(&plain, &expected);
}

#[test]
fn sent_text_goes_as_a_paste_and_is_submitted_with_a_return() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let fenced = receiving(&mut control, &daemon, "fenced", b"\x1b[?2004h");
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    let send = |text: &str| {
        Event::Send(input_event::Send { text: text.to_string(), enter: true, ..Default::default() })
    };
    input.send("fenced", send("line one\nline two"));
    input.send("plain", send("line one\nline two"));

    let enter = |terminal: &Terminal| {
        let encoder = key_encoder(terminal);
        let mut bytes = encoder.encode(&KeyEvent::press(Key::Enter)).unwrap();
        let release = KeyEvent { action: KeyAction::Release, ..KeyEvent::press(Key::Enter) };
        bytes.extend(encoder.encode(&release).unwrap());
        bytes
    };
    let mut expected = encode_paste("line one\nline two", true);
    expected.extend(enter(&after(b"\x1b[?2004h")));
    received(&fenced, &expected);
    let mut expected = b"line one\nline two".to_vec();
    expected.extend(enter(&after(b"")));
    received(&plain, &expected);
}

/// A send with no text and a Return is the Return alone. An empty paste before it is text
/// nobody sent, and a program that fences pastes may take the Return right after one as part
/// of the paste: a Claude Code prompt was left unsubmitted that way.
#[test]
fn an_empty_send_with_a_return_is_the_return_alone() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let fenced = receiving(&mut control, &daemon, "fenced", b"\x1b[?2004h");
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "fenced",
        Event::Send(input_event::Send { text: String::new(), enter: true, ..Default::default() }),
    );

    let encoder = key_encoder(&after(b"\x1b[?2004h"));
    let mut expected = encoder.encode(&KeyEvent::press(Key::Enter)).unwrap();
    let release = KeyEvent { action: KeyAction::Release, ..KeyEvent::press(Key::Enter) };
    expected.extend(encoder.encode(&release).unwrap());
    received(&fenced, &expected);
}

/// Keys a send names are pressed after its text, one at a time, each encoded against the
/// program's own modes as a keystroke is - which is what lets a dialog that ignores a paste see
/// them - and a Return after keys is pressed after them.
#[test]
fn keys_a_send_names_are_pressed_after_its_text_against_the_programs_modes() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let modes = b"\x1b[?2004h\x1b[?1h\x1b[>1u";
    let dialog = receiving(&mut control, &daemon, "dialog", modes);
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    let send = || {
        Event::Send(input_event::Send {
            text: "hi".to_string(),
            keys: ["down", "2", "ctrl+c"].map(String::from).to_vec(),
            enter: true,
        })
    };
    input.send("dialog", send());
    input.send("plain", send());

    let mut encoder = key_encoder(&after(modes));
    encoder.set_option_as_alt(OptionAsAlt::Always);
    let mut expected = encode_paste("hi", true);
    for chord in ["down", "2", "ctrl+c", "enter"] {
        let key = Chord::parse(chord).expect("a chord").pressed();
        expected.extend(encoder.encode(&key).unwrap());
        let release = KeyEvent { action: KeyAction::Release, ..key };
        expected.extend(encoder.encode(&release).unwrap());
    }
    received(&dialog, &expected);
    received(&plain, b"hi\x1b[B2\x03\r");
}

/// `--key shift+tab` is what a terminal sends for it - written out rather than encoded, because
/// these bytes are the convention a program cycling its modes on Shift+Tab is written against.
#[test]
fn shift_tab_by_name_is_back_tab_or_its_kitty_form() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let kitty = receiving(&mut control, &daemon, "kitty", b"\x1b[>1u");
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    let send = || {
        Event::Send(input_event::Send { keys: vec!["shift+tab".to_string()], ..Default::default() })
    };
    input.send("kitty", send());
    input.send("plain", send());
    received(&kitty, b"\x1b[9;2u");
    received(&plain, b"\x1b[Z");
}

/// A Shift+Tab from the keyboard carries no text, which is what keeps its shift in kitty mode:
/// with text, the encoder takes shift as spent on it and writes a bare Tab. AppKit's text for
/// Shift+Tab is a control character, so the shell has to drop it as Ghostty's app does.
#[test]
fn a_shift_tab_with_no_text_keeps_its_shift_where_one_with_text_loses_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let kitty = b"\x1b[>1u";
    let bare = receiving(&mut control, &daemon, "bare", kitty);
    let texted = receiving(&mut control, &daemon, "texted", kitty);
    let mut input = Input::connect(daemon.socket_path());
    let shift_tab = |text: &str| {
        Event::Key(input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: KEY_TAB,
            mods: MODS_SHIFT,
            consumed_mods: MODS_SHIFT,
            text: text.to_string(),
            ..input_event::Key::default()
        })
    };
    input.send("bare", shift_tab(""));
    input.send("texted", shift_tab("\t"));
    received(&bare, b"\x1b[9;2u");
    received(&texted, b"\t");
}

/// Ctrl+Return as the window sends it, which is what Ghostty's app sends: Enter with ctrl held,
/// nothing spent on text, and no text. Claude Code binds it to sending a queued line now, and in
/// a pane it turns on kitty flags 5 and modifyOtherKeys 2 together; kitty wins, so it reads
/// `CSI 13;5u`. Written out, because these bytes are what such a program is written against.
///
/// A program that asked for neither still gets xterm's modified-key form rather than a bare
/// `\r`: libghostty's table for Enter has an entry for ctrl in every mode
/// (`src/input/function_keys.zig` at the pin), so Ghostty sends the same.
#[test]
fn ctrl_return_is_ctrl_enter_in_each_keyboard_mode() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let claude = receiving(&mut control, &daemon, "claude", b"\x1b[<u\x1b[>5u\x1b[>4;2m");
    let other_keys = receiving(&mut control, &daemon, "other-keys", b"\x1b[>4;2m");
    let unasked = receiving(&mut control, &daemon, "unasked", b"");
    let mut input = Input::connect(daemon.socket_path());
    let ctrl_return = || {
        Event::Key(input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: zeno_vt::key_code(Key::Enter),
            mods: MODS_CTRL,
            unshifted_codepoint: u32::from('\r'),
            ..input_event::Key::default()
        })
    };
    input.send("claude", ctrl_return());
    input.send("other-keys", ctrl_return());
    input.send("unasked", ctrl_return());
    received(&claude, b"\x1b[13;5u");
    received(&other_keys, b"\x1b[27;5;13~");
    received(&unasked, b"\x1b[27;5;13~");
}

/// Ctrl+/ as the window sends it, which is what Ghostty's app sends: macOS never delivers ctrl+/,
/// so the view hands on the Slash key with ctrl held and `_` as its text. A program that asked
/// for nothing reads ctrl+_, the byte a terminal has always sent for ctrl+/.
#[test]
fn ctrl_slash_reaches_a_plain_program_as_ctrl_underscore() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let unasked = receiving(&mut control, &daemon, "unasked", b"");
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "unasked",
        Event::Key(input_event::Key {
            action: proto::KeyAction::Press.into(),
            key: zeno_vt::key_code(Key::Slash),
            mods: MODS_CTRL,
            text: "_".to_string(),
            unshifted_codepoint: u32::from('/'),
            ..input_event::Key::default()
        }),
    );
    received(&unasked, b"\x1f");
}

/// A send naming a key the daemon cannot read is not written at all, text and Return included:
/// a Return after a key that went missing would take a dialog's other answer.
#[test]
fn a_send_naming_a_key_nobody_knows_writes_nothing_of_itself() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = receiving(&mut control, &daemon, "raw", b"");
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "raw",
        Event::Send(input_event::Send {
            text: "first".to_string(),
            keys: vec!["down".to_string(), "hyper+q".to_string()],
            enter: true,
        }),
    );
    input.send(
        "raw",
        Event::Send(input_event::Send { text: "after".to_string(), ..Default::default() }),
    );
    received(&out, b"after");
}

/// A long send reaches a program reading raw input whole, in however many writes the pty takes.
#[test]
fn a_long_send_reaches_a_raw_reader_whole() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = receiving(&mut control, &daemon, "raw", b"");
    let text = "0123456789".repeat(1000);
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "raw",
        Event::Send(input_event::Send { text: text.clone(), enter: false, ..Default::default() }),
    );
    received(&out, text.as_bytes());
}

#[test]
fn a_line_sent_to_a_line_reader_arrives_whole() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = daemon.root().join("lines");
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!(
                "{}; echo ready; cat > {}",
                zeno_harness::stty("icanon icrnl -inlcr -igncr -echo"),
                out.display()
            )),
            grid: Some(GRID),
            ..create("lines", in_new_tab("t-lines"))
        },
    );
    until_text(&mut control, "lines", "ready");
    let line_bytes = if cfg!(target_os = "macos") { 1023 } else { 4095 };
    let line = "x".repeat(line_bytes);
    let send = |text| {
        pane(proto::pane_request::Request::Send(proto::pane_request::Send {
            pane: "lines".to_string(),
            text,
            enter: true,
            check_canonical: true,
            ..Default::default()
        }))
    };
    let refusal = expect(&mut control, send(format!("ignored\nx{line}")), proto::Outcome::Refused);
    assert!(refusal.answer.reason.contains("canonical mode"));

    expect(&mut control, send(format!("{line}\r{line}")), proto::Outcome::Done);
    received(&out, format!("{line}\n{line}\n").as_bytes());
}

#[test]
fn a_click_is_reported_only_to_a_program_tracking_the_mouse_and_never_with_shift() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let tracking_modes = b"\x1b[?1000h\x1b[?1006h";
    let tracking = receiving(&mut control, &daemon, "tracking", tracking_modes);
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    let shift = u32::from(zeno_core::input::Modifiers::SHIFT.0);
    for pane in ["tracking", "plain"] {
        input.send(pane, mouse(proto::MouseAction::Press, 0));
        input.send(pane, mouse(proto::MouseAction::Release, 0));
        input.send(pane, mouse(proto::MouseAction::Press, shift));
        input.send(pane, key(KEY_Z, "z"));
    }

    let mut encoder = mouse_encoder(&after(tracking_modes));
    let mut expected = encoder
        .encode(&mouse_event(zeno_vt::MouseAction::Press, zeno_vt::MouseButton::Left))
        .unwrap();
    expected.extend(
        encoder
            .encode(&mouse_event(zeno_vt::MouseAction::Release, zeno_vt::MouseButton::Left))
            .unwrap(),
    );
    expected.extend(b"z");
    received(&tracking, &expected);
    received(&plain, b"z");
}

/// A program that asked for shift-clicks with XTSHIFTESCAPE is sent them, shift and all.
#[test]
fn a_shift_click_reaches_a_program_that_asked_for_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let modes = b"\x1b[?1000h\x1b[?1006h\x1b[>1s";
    let asked = receiving(&mut control, &daemon, "asked", modes);
    let mut input = Input::connect(daemon.socket_path());
    let shift = u32::from(zeno_core::input::Modifiers::SHIFT.0);
    input.send("asked", mouse(proto::MouseAction::Press, shift));

    let mut encoder = mouse_encoder(&after(modes));
    let shifted = zeno_vt::MouseEvent {
        modifiers: zeno_core::input::Modifiers::SHIFT,
        ..mouse_event(zeno_vt::MouseAction::Press, zeno_vt::MouseButton::Left)
    };
    received(&asked, &encoder.encode(&shifted).unwrap());
}

#[test]
fn a_wheel_turn_is_arrows_to_a_pager_a_report_to_a_mouse_program_and_nothing_otherwise() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let pager = receiving(&mut control, &daemon, "pager", b"\x1b[?1049h\x1b[?1007h");
    let tracking_modes = b"\x1b[?1000h\x1b[?1006h";
    let tracking = receiving(&mut control, &daemon, "tracking", tracking_modes);
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    for pane in ["pager", "tracking", "plain"] {
        input.send(pane, wheel_up());
        input.send(pane, key(KEY_Z, "z"));
    }

    // One discrete tick is three rows, Ghostty's default multiplier.
    received(&pager, b"\x1b[A\x1b[A\x1b[Az");
    let mut encoder = mouse_encoder(&after(tracking_modes));
    let up = encoder
        .encode(&mouse_event(zeno_vt::MouseAction::Press, zeno_vt::MouseButton::WheelUp))
        .unwrap();
    let mut expected = up.repeat(3);
    expected.extend(b"z");
    received(&tracking, &expected);
    received(&plain, b"z");
}

#[test]
fn focus_is_reported_only_to_a_program_that_asked() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let asked = receiving(&mut control, &daemon, "asked", b"\x1b[?1004h");
    let plain = receiving(&mut control, &daemon, "plain", b"");
    let mut input = Input::connect(daemon.socket_path());
    for pane in ["asked", "plain"] {
        input.send(pane, Event::Focus(input_event::Focus { focused: false }));
        input.send(pane, Event::Focus(input_event::Focus { focused: true }));
        input.send(pane, key(KEY_Z, "z"));
    }
    received(&asked, b"\x1b[O\x1b[Iz");
    received(&plain, b"z");
}

#[test]
fn a_bindings_bytes_are_written_and_a_reset_resets_the_pane_and_its_surface() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = receiving(&mut control, &daemon, "p1", b"hello");
    let mut input = Input::connect(daemon.socket_path());
    let perform = |action| {
        Event::Perform(input_event::Perform { action: Some(action), ..Default::default() })
    };
    input.send("p1", perform(input_event::perform::Action::Raw(b"\x1b[15~".to_vec())));
    received(&out, b"\x1b[15~");

    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    assert!(surface.screen().contains("hello"));
    input.send("p1", perform(input_event::perform::Action::Reset(input_event::perform::Reset {})));
    surface.follow(&mut stream, "the reset", true, |surface| !surface.screen().contains("hello"));
    until_some("the daemon's copy to be reset too", || {
        Some(read_text(&mut control, "p1", 0, 0).text).filter(|text| !text.contains("hello"))
    });
    received(&out, b"\x1b[15~");
}

#[test]
fn keys_for_a_name_reach_the_pane_that_has_it_now() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    let first = receiving(&mut control, &daemon, "p1", b"");
    input.send("p1", key(KEY_A, "a"));
    received(&first, b"a");

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    let second = receiving(&mut control, &daemon, "p1", b"");
    input.send("p1", key(KEY_Z, "z"));
    received(&second, b"z");
}

/// A program that turned on the kitty keyboard protocol and exited without turning it off, as an
/// agent killed mid-turn can, leaves the pane's shell behind it. A send's Return is for that
/// shell, which reads only a plain carriage return as one.
#[test]
fn a_sends_return_submits_at_a_shell_left_in_the_kitty_keyboard_protocol() {
    let daemon = daemon();
    let mut control = daemon.connect();
    std::fs::write(daemon.root().join("home/.zshrc"), "PS1='READY> '\n").unwrap();
    let create = proto::pane_request::Create {
        command: Some("printf '\\033[>15u'; exec zsh -i".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    until_text(&mut control, "p1", "READY>");
    let marker = daemon.root().join("home/marker");
    let send = proto::pane_request::Send {
        pane: "p1".to_string(),
        text: format!("echo sent > {}", marker.display()),
        enter: true,
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
    until("the shell to run what was sent", || marker.exists(), ());
}

/// A program that says `ready` on the terminal, then turns into `head -c <bytes>`, copying that
/// much of its input to its output.
///
/// Not the shell's own `printf ready` before it: a Return the test sends on seeing `ready` would
/// then be encoded while the shell is still in front, and a shell in front gets a plain carriage
/// return, which is one byte of the several the program waits for.
fn ready_then_reads(bytes: usize) -> String {
    format!(
        "perl -e 'open my $tty, \">\", \"/dev/tty\" or die; syswrite $tty, \"ready\"; \
         exec \"head\", \"-c\", \"{bytes}\"'"
    )
}

/// A program the pane's command `exec`s keeps the shell's pid, and kitty keys it asked for
/// itself are honored: its Return arrives as the program asked, not as a carriage return.
#[test]
fn a_sends_return_reaches_an_execd_program_in_the_kitty_keys_it_asked_for() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let heard = daemon.root().join("home/heard");
    let create = proto::pane_request::Create {
        command: Some(format!(
            "{}; printf '\\033[>15u'; exec {} > {}",
            zeno_harness::stty("raw -echo"),
            ready_then_reads(5),
            heard.display()
        )),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    until_text(&mut control, "p1", "ready");
    let send =
        proto::pane_request::Send { pane: "p1".to_string(), enter: true, ..Default::default() };
    expect(&mut control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
    let read = until_some("the program to read its Return", || {
        std::fs::read(&heard).ok().filter(|read| read.len() >= 5)
    });
    assert_eq!(read, b"\x1b[13u", "the Return the program asked for");
}

#[test]
fn a_sends_keys_and_return_reach_a_shell_left_in_the_kitty_keyboard_protocol() {
    let daemon = daemon();
    let mut control = daemon.connect();
    std::fs::write(
        daemon.root().join("home/.zshrc"),
        "PS1='READY> '\nrecord-key() { BUFFER='echo sent > ~/marker' }\n\
         zle -N record-key\nbindkey 'a' record-key\n",
    )
    .unwrap();
    let create = proto::pane_request::Create {
        command: Some("printf '\\033[>15u'; exec zsh -i".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    until_text(&mut control, "p1", "READY>");
    let marker = daemon.root().join("home/marker");
    let send = proto::pane_request::Send {
        pane: "p1".to_string(),
        text: ":".to_string(),
        keys: vec!["a".to_string()],
        enter: true,
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
    until("the shell to run the line set by the key binding", || marker.exists(), ());
}

#[test]
fn a_sends_keys_and_return_keep_the_kitty_encoding_a_program_asked_for() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = receiving(&mut control, &daemon, "p1", b"\x1b[>9u");
    let send = proto::pane_request::Send {
        pane: "p1".to_string(),
        keys: vec!["a".to_string()],
        enter: true,
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
    received(&out, b"\x1b[97u\x1b[13u");
}

/// With job control off, a shell's child reads the terminal in the shell's own process group,
/// so the shell leads the group in front. Kitty keys the child asked for are still honored: its
/// Return arrives as the child asked, not as the shell's carriage return.
#[test]
fn a_sends_return_reaches_a_shells_child_in_the_kitty_keys_it_asked_for() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let heard = daemon.root().join("home/heard");
    let create = proto::pane_request::Create {
        command: Some(format!(
            "set +m; stty raw -echo; printf '\\033[>15u'; {} > {}",
            ready_then_reads(5),
            heard.display()
        )),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    until_text(&mut control, "p1", "ready");
    let send =
        proto::pane_request::Send { pane: "p1".to_string(), enter: true, ..Default::default() };
    expect(&mut control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
    let read = until_some("the program to read its Return", || {
        std::fs::read(&heard).ok().filter(|read| read.len() >= 5)
    });
    assert_eq!(read, b"\x1b[13u", "the Return the program asked for");
}

/// A program whose first `stty` is stopped by SIGTTOU, as about one fork in a thousand of the
/// pane's job-control shell is on macOS, still reads what is typed once it says it is ready: the
/// harness's `stty` runs again. Here the stop is forced, by an `stty` that stops itself once.
#[test]
fn a_program_whose_stty_is_stopped_once_still_reads_its_input() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let bin = daemon.root().join("home/stops-once");
    std::fs::create_dir_all(&bin).unwrap();
    let stty = bin.join("stty");
    zeno_harness::write_script(
        &stty,
        &format!(
            "[ -e '{0}' ] || {{ : > '{0}'; kill -TTOU $$; }}\nexec /bin/stty \"$@\"\n",
            bin.join("stopped").display()
        ),
    );
    let heard = daemon.root().join("home/heard");
    let create = proto::pane_request::Create {
        command: Some(format!(
            "PATH='{}':$PATH; {}; printf ready; exec head -c 1 > {}",
            bin.display(),
            zeno_harness::stty("raw -echo"),
            heard.display()
        )),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, create);
    until_text(&mut control, "p1", "ready");
    assert!(bin.join("stopped").exists(), "the first stty was never stopped");
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "p1",
        Event::Send(input_event::Send { text: "x".to_string(), keys: vec![], enter: false }),
    );
    let read = until_some("the program to read the key", || {
        std::fs::read(&heard).ok().filter(|read| !read.is_empty())
    });
    assert_eq!(read, b"x");
}
