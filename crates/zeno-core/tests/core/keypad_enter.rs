//! What the keypad's Enter does in each place a key can be pressed: what is bound to it by its own
//! name, and what Enter does where nothing is.

use std::sync::Arc;

use zeno_core::input::{
    Binding, InputEvent, Key, KeyAction, Modifiers, PaneInput, PaneInputSettings,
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
