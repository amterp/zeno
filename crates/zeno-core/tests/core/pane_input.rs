//! A driver over what one pane's input path sends, in order. Cases and their reasoning live in
//! corpus/conformance/pane-input.json.

use std::sync::Arc;

use crate::support::input::RecordingSink;
use conformance::{CaseError, Conformance, fields, hex, strings};
use serde_json::{Value, json};
use zeno_core::input::{
    InputEvent, Key, KeyAction, KeyEvent, Modifiers, OptionAsAlt, PaneInput, PaneInputSettings,
};
use zeno_core::mirror::backend::PaneId;

#[test]
fn pane_input_conformance() {
    let corpus = Conformance::load("pane-input.json");

    let ran = corpus.run(|given| {
        let sink = Arc::new(RecordingSink::default());
        let option_as_alt = match given.get("optionAsAlt").and_then(Value::as_str) {
            Some(name) => OptionAsAlt::parse(name)
                .ok_or_else(|| CaseError::new(format!("`{name}` is not an option-as-alt")))?,
            None => OptionAsAlt::Never,
        };
        let settings = PaneInputSettings { option_as_alt, ..PaneInputSettings::default() };
        let pane = PaneInput::new(PaneId::new("p1"), sink.clone(), &settings, Arc::default());

        for step in given.get("steps").and_then(Value::as_array).unwrap_or(&Vec::new()) {
            apply(step, &pane)?;
        }

        let trace: Vec<Value> = sink.sent().iter().map(|(_, event)| describe(event)).collect();
        Ok(fields([("trace", Some(Value::Array(trace)))]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

fn apply(step: &Value, pane: &PaneInput) -> Result<(), CaseError> {
    if let Some(send) = step.get("send") {
        let name = send
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| CaseError::new("`send.key` is missing"))?;
        let key = Key::parse(name)
            .ok_or_else(|| CaseError::new(format!("`{name}` is not a W3C key name")))?;
        let modifiers = |field: &str| {
            Modifiers::parse(&strings(send, field)).ok_or_else(|| {
                CaseError::new(format!("`send.{field}` names something that is not a modifier"))
            })
        };
        let text = |field: &str| send.get(field).and_then(Value::as_str).unwrap_or("").to_string();
        pane.send(&KeyEvent {
            action: KeyAction::Press,
            key,
            modifiers: modifiers("modifiers")?,
            consumed_modifiers: modifiers("consumedModifiers")?,
            text: text("text"),
            text_without_option: text("textWithoutOption"),
            ..KeyEvent::default()
        });
        return Ok(());
    }
    if let Some(paste) = step.get("paste").and_then(Value::as_str) {
        pane.paste(paste, step.get("confirmed").and_then(Value::as_bool).unwrap_or(false));
        return Ok(());
    }
    if let Some(text) = step.get("text").and_then(Value::as_str) {
        pane.send_text(text);
        return Ok(());
    }
    Err(CaseError::new(format!("a step that is not a send, a paste or a text: {step}")))
}

fn describe(event: &InputEvent) -> Value {
    match event {
        InputEvent::Key { key, option_as_alt } => json!({
            "event": "key",
            "key": key.key.as_str(),
            "text": key.text,
            "optionAsAlt": option_as_alt.as_str(),
        }),
        InputEvent::TypeKey { chord } => json!({ "event": "type_key", "chord": chord }),
        InputEvent::Bytes(bytes) => json!({ "event": "bytes", "bytes_hex": hex(bytes) }),
        InputEvent::Paste { text, confirmed } => {
            json!({ "event": "paste", "text": text, "confirmed": confirmed })
        }
        InputEvent::Send { text, keys, enter } => {
            json!({ "event": "send", "text": text, "keys": keys, "enter": enter })
        }
        InputEvent::Wheel(wheel) => json!({ "event": "wheel", "dx": wheel.dx, "dy": wheel.dy }),
        InputEvent::Mouse(mouse) => {
            json!({ "event": "mouse", "action": format!("{:?}", mouse.action) })
        }
        InputEvent::Focus(focused) => json!({ "event": "focus", "focused": focused }),
        InputEvent::ClearScreen { key, .. } => {
            json!({ "event": "clear_screen", "key": key.as_ref().map(|key| key.key.as_str()) })
        }
        InputEvent::Reset => json!({ "event": "reset" }),
    }
}

#[test]
fn a_release_is_sent_for_programs_that_ask_for_it() {
    let sink = Arc::new(RecordingSink::default());
    let pane = PaneInput::new(
        PaneId::new("p1"),
        sink.clone(),
        &PaneInputSettings::default(),
        Arc::default(),
    );
    let key = Key::parse("KeyQ").expect("KeyQ is a W3C key name");
    for action in [KeyAction::Press, KeyAction::Repeated, KeyAction::Release] {
        pane.send(&KeyEvent { action, key, ..KeyEvent::default() });
    }

    assert_eq!(sink.sent().len(), 3);
}

/// Two panes typed into on one keyboard. The first one's type takes `cmd+j` and `opt+e`.
struct TwoPanes {
    sink: Arc<RecordingSink>,
    typed: PaneInput,
    plain: PaneInput,
}

fn two_panes() -> TwoPanes {
    let sink = Arc::new(RecordingSink::default());
    let settings = PaneInputSettings::default();
    let held = Arc::default();
    let pane = |name| PaneInput::new(PaneId::new(name), sink.clone(), &settings, Arc::clone(&held));
    let (typed, plain) = (pane("typed"), pane("plain"));
    typed.set_type_keys(&["cmd+j".to_string(), "opt+e".to_string(), "cmd+left".to_string()]);
    TwoPanes { sink, typed, plain }
}

pub(crate) fn event(action: KeyAction, key: Key, modifiers: Modifiers) -> KeyEvent {
    KeyEvent { action, modifiers, ..KeyEvent::press(key) }
}

pub(crate) fn told(sink: &RecordingSink) -> Vec<String> {
    sink.sent()
        .iter()
        .map(|(pane, event)| match event {
            InputEvent::TypeKey { chord } => format!("{pane} type {chord}"),
            InputEvent::Key { key, .. } => {
                format!("{pane} {} {}", key.action.as_str(), key.key.as_str())
            }
            other => format!("{pane} {}", describe(other)),
        })
        .collect()
}

#[test]
fn a_declared_key_is_the_types_from_its_press_to_its_release() {
    let panes = two_panes();
    for action in [KeyAction::Press, KeyAction::Repeated, KeyAction::Release] {
        assert!(!panes.typed.send(&event(action, Key::KeyJ, Modifiers::SUPER)), "{action:?}");
    }
    assert!(panes.typed.send(&event(KeyAction::Press, Key::KeyK, Modifiers::SUPER)));
    assert!(panes.plain.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER)));
    assert_eq!(
        told(&panes.sink),
        ["typed type cmd+j", "typed type cmd+j", "typed press KeyK", "plain press KeyJ"]
    );
}

#[test]
fn an_input_method_sees_no_key_of_a_pane_where_nothing_takes_text() {
    let panes = two_panes();
    let press = event(KeyAction::Press, Key::KeyK, Modifiers::NONE);
    assert!(!panes.plain.send_before_input_method(&press));
    panes.plain.type_keys().take_all(true);
    assert!(panes.plain.send_before_input_method(&press));
    let repeats = event(KeyAction::Repeated, Key::KeyK, Modifiers::NONE);
    assert!(panes.plain.send_before_input_method(&repeats));
    assert_eq!(told(&panes.sink), ["plain press KeyK", "plain repeated KeyK"]);
}

#[test]
fn a_key_held_for_a_type_reaches_no_program_when_the_keyboard_moves() {
    let panes = two_panes();
    panes.typed.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER));
    assert!(!panes.plain.send(&event(KeyAction::Repeated, Key::KeyJ, Modifiers::SUPER)));
    assert!(!panes.plain.send(&event(KeyAction::Release, Key::KeyJ, Modifiers::NONE)));
    assert_eq!(told(&panes.sink), ["typed type cmd+j"]);
}

#[test]
fn a_key_held_for_a_type_outlives_its_declaration_and_its_modifiers() {
    let panes = two_panes();
    panes.typed.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER));
    panes.typed.set_type_keys(&[]);
    assert!(!panes.typed.send(&event(KeyAction::Repeated, Key::KeyJ, Modifiers::NONE)));
    assert!(!panes.typed.send(&event(KeyAction::Release, Key::KeyJ, Modifiers::NONE)));
    assert_eq!(told(&panes.sink), ["typed type cmd+j"]);
    assert!(panes.typed.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER)));
}

/// macOS sends no release for a key let go while command is down.
#[test]
fn a_press_ends_a_hold_whose_release_never_came() {
    let panes = two_panes();
    panes.typed.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER));
    for action in [KeyAction::Press, KeyAction::Repeated, KeyAction::Release] {
        assert!(panes.plain.send(&event(action, Key::KeyJ, Modifiers::NONE)), "{action:?}");
    }
}

#[test]
fn a_key_the_program_was_sent_stays_its_own_when_a_type_declares_it() {
    let panes = two_panes();
    panes.plain.send(&event(KeyAction::Press, Key::KeyJ, Modifiers::SUPER));
    panes.plain.set_type_keys(&["cmd+j".to_string()]);
    assert!(panes.plain.send(&event(KeyAction::Repeated, Key::KeyJ, Modifiers::SUPER)));
    assert!(panes.plain.send(&event(KeyAction::Release, Key::KeyJ, Modifiers::SUPER)));
}

#[test]
fn the_keymap_goes_before_the_type_and_text_never_meets_it() {
    let panes = two_panes();
    assert!(panes.typed.send(&event(KeyAction::Press, Key::ArrowLeft, Modifiers::SUPER)));
    panes.typed.send_text("é");
    panes.typed.paste("j", false);
    let told = told(&panes.sink);
    assert_eq!(told.len(), 3);
    assert!(told.iter().all(|event| !event.contains("type cmd")), "{told:?}");
}
