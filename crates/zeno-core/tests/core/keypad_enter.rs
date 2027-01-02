//! What the keypad's Enter does in each place a key can be pressed: what is bound to it by its own
//! name, and what Enter does where nothing is.

use std::sync::Arc;

use zeno_core::config;
use zeno_core::input::{
    Action, Binding, InputEvent, Key, KeyAction, Modifiers, PaneInput, PaneInputSettings,
};
use zeno_core::mirror::backend::PaneId;

use crate::pane_input::{event, told};
use crate::support::input::RecordingSink;

const HELD: [(Modifiers, &str); 3] = [
    (Modifiers::NONE, ""),
    (Modifiers::SUPER, "cmd+"),
    (Modifiers(Modifiers::CONTROL.0 | Modifiers::SHIFT.0), "ctrl+shift+"),
];

fn pane(text: &[(Key, Modifiers)], chords: &[String]) -> (Arc<RecordingSink>, PaneInput) {
    let text = text
        .iter()
        .map(|(key, held)| (Binding::new(*key, *held), format!("{}'s", key.as_str()).into_bytes()));
    let settings = PaneInputSettings { text: text.collect(), ..PaneInputSettings::default() };
    let sink = Arc::new(RecordingSink::default());
    let pane = PaneInput::new(PaneId::new("typed"), sink.clone(), &settings, Arc::default());
    pane.set_type_keys(chords);
    (sink, pane)
}

/// What the keypad's Enter does in a pane, for what its type and `[text]` have on the two Enters.
#[test]
fn the_keypads_enter_is_its_own_wherever_it_is_bound_and_enter_everywhere_else() {
    let (enter, keypad) = (Key::Enter, Key::NumpadEnter);
    for (modifiers, held) in HELD {
        let of_type = |key: &str| format!("typed type {held}{key}");
        let text = |bytes: &str| format!("typed {bytes}");
        let itself = "typed press NumpadEnter".to_string();
        let cases: [(&[Key], &[&str], String); 10] = [
            (&[], &[], itself.clone()),
            (&[], &["enter"], of_type("enter")),
            (&[], &["NumpadEnter"], of_type("NumpadEnter")),
            (&[], &["enter", "NumpadEnter"], of_type("NumpadEnter")),
            (&[enter], &[], text("Enter's")),
            (&[keypad], &[], text("NumpadEnter's")),
            (&[enter, keypad], &[], text("NumpadEnter's")),
            (&[enter], &["enter"], text("Enter's")),
            (&[enter], &["NumpadEnter"], of_type("NumpadEnter")),
            (&[keypad], &["enter"], text("NumpadEnter's")),
        ];
        for (texts, chords, does) in cases {
            let texts: Vec<_> = texts.iter().map(|key| (*key, modifiers)).collect();
            let chords: Vec<_> = chords.iter().map(|key| format!("{held}{key}")).collect();
            let (sink, pane) = pane(&texts, &chords);
            pane.send(&event(KeyAction::Press, keypad, modifiers));
            let heard: Vec<String> = sink
                .sent()
                .iter()
                .zip(told(&sink))
                .map(|((_, event), told)| match event {
                    InputEvent::Bytes(bytes) => text(std::str::from_utf8(bytes).unwrap()),
                    _ => told,
                })
                .collect();
            assert_eq!(heard, [does], "{held}: text on {texts:?}, type on {chords:?}");
        }
    }
}

/// A type that draws rows gets every key as it is, and finds its own chord in it.
#[test]
fn text_on_enter_leaves_the_keypads_enter_to_rows_that_bind_it() {
    let (sink, rows) = pane(&[(Key::Enter, Modifiers::NONE)], &[]);
    let press = event(KeyAction::Press, Key::NumpadEnter, Modifiers::NONE);
    rows.send(&press);
    rows.type_keys().declare_in_rows(&["NumpadEnter".to_string()]);
    rows.send(&press);
    let sent: Vec<_> = sink.sent().into_iter().map(|(_, event)| event).collect();
    assert!(matches!(&sent[0], InputEvent::Bytes(bytes) if bytes == b"Enter's"), "{sent:?}");
    assert!(matches!(&sent[1], InputEvent::Key { key, .. } if key.key == Key::NumpadEnter));
}

/// The places the keyboard can be, for what the app asks before it makes the key a Return.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    /// The message box or a banner, which read the chord that sends.
    Sending,
    /// The omni bar or a sheet, which read no action's chord.
    Field,
    Terminal,
    Canvas,
    UrlCanvas,
}

const PLACES: [Place; 5] =
    [Place::Sending, Place::Field, Place::Terminal, Place::Canvas, Place::UrlCanvas];

#[test]
fn a_chord_on_the_keypads_enter_keeps_it_only_where_something_reads_that_chord() {
    let in_a_pane = &[Place::Terminal, Place::Canvas, Place::UrlCanvas][..];
    for (held, prefix) in HELD {
        let keypad = format!("{prefix}NumpadEnter");
        let enter = format!("{prefix}enter");
        let keymap = |action: &str, chord: &str| format!("[keymap]\n{action} = '{chord}'\n");
        let with_arguments = format!(
            "[[keymap.bindings]]\nchord = '{keypad}'\naction = 'notes.add'\n\
             args = {{ count = 2 }}\n"
        );
        let cases: [(String, &[String], &[Place]); 9] = [
            (String::new(), &[], &[]),
            (keymap("core.split_right", &enter), std::slice::from_ref(&enter), &[]),
            (keymap("core.split_right", &keypad), &[], &PLACES),
            (keymap("notes.toggle", &keypad), &[], &PLACES),
            (with_arguments, &[], &PLACES),
            (keymap("core.send_message", &keypad), &[], &[Place::Sending]),
            (keymap("core.canvas_reload", &keypad), &[], &[Place::UrlCanvas]),
            (format!("[text]\n'{keypad}' = 'x'\n"), &[], &[Place::Terminal]),
            (keymap("core.split_right", &enter), std::slice::from_ref(&keypad), in_a_pane),
        ];
        for (file, chords, kept_in) in cases {
            let config = config::parse(&file).unwrap_or_else(|why| panic!("{file}: {why}"));
            let sink = Arc::new(RecordingSink::default());
            let pane = || {
                let held = Arc::default();
                let pane = PaneInput::new(PaneId::new("p1"), sink.clone(), &config.input, held);
                pane.set_type_keys(chords);
                pane
            };
            let (terminal, canvas) = (pane(), pane().without_program());
            let stands = |key, place| {
                let read_here = |action: Action| match place {
                    Place::Sending => action == Action::SendMessage,
                    Place::UrlCanvas => action.in_url_canvas(),
                    Place::Field | Place::Terminal | Place::Canvas => false,
                };
                let pane = match place {
                    Place::Terminal => Some(&terminal),
                    Place::Canvas | Place::UrlCanvas => Some(&canvas),
                    Place::Sending | Place::Field => None,
                };
                event(KeyAction::Press, key, held).stands_for_enter(
                    &config.bindings,
                    read_here,
                    pane,
                )
            };
            for place in PLACES {
                assert_eq!(
                    stands(Key::NumpadEnter, place),
                    !kept_in.contains(&place),
                    "{keypad} in {place:?}, type on {chords:?}: {file}"
                );
                assert!(!stands(Key::Enter, place), "no other key stands for Enter");
            }
        }
    }
}
