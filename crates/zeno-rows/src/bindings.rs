//! What the keys of a pane of rows do: the ones its type binds, and the ones every list has.

use std::collections::HashMap;
use std::sync::LazyLock;

use zeno_core::input::{ChordSet, KeyEvent, Modifiers};

use crate::board::{Move, Step};

/// What a type binds a key to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// It runs a function of the type.
    Function,
    /// It stands for a command, as [`crate::Board::command`] takes it.
    Command(String),
}

/// The `keys` of a type.
#[derive(Debug, Clone, Default)]
pub struct Bindings(Chords<Bound>);

impl Bindings {
    /// Reads chords as a keymap writes them, and also `G` for the letter with shift. Gives back a
    /// refusal for each that does not read.
    pub fn read(keys: impl IntoIterator<Item = (String, Bound)>) -> (Bindings, Vec<String>) {
        let (chords, refused) = Chords::read(keys);
        (Bindings(chords), refused)
    }

    /// The chord that `key` is, as the type wrote it, and what it does.
    pub(crate) fn find(&self, key: &KeyEvent) -> Option<(&str, &Bound)> {
        self.0.find(key)
    }
}

/// Chords, and what each stands for.
#[derive(Debug, Clone)]
struct Chords<T> {
    set: ChordSet,
    /// By what `set` knows the chord as: how it was written, and what it stands for.
    entries: HashMap<String, (String, T)>,
}

impl<T> Default for Chords<T> {
    fn default() -> Chords<T> {
        Chords { set: ChordSet::default(), entries: HashMap::new() }
    }
}

impl<T> Chords<T> {
    fn read(keys: impl IntoIterator<Item = (String, T)>) -> (Chords<T>, Vec<String>) {
        let known_as = |written: &str| {
            // A chord's case says nothing, so that `Cmd+D` is `cmd+d`. Alone, a capital does.
            let capital = written.len() == 1 && written.as_bytes()[0].is_ascii_uppercase();
            if capital { format!("shift+{written}") } else { written.to_string() }
        };
        let entries = keys.into_iter().map(|(written, does)| (known_as(&written), (written, does)));
        let entries: HashMap<String, (String, T)> = entries.collect();
        let (set, refused) = ChordSet::read(entries.keys().cloned());
        (Chords { set, entries }, refused)
    }

    fn find(&self, key: &KeyEvent) -> Option<(&str, &T)> {
        let found = self.set.find(key).and_then(|known_as| self.entries.get(known_as));
        // `/` is shift and 7 on a German keyboard, and is still the key somebody presses for it.
        let typed = || self.entries.get(typed(key).filter(|text| text.len() == 1)?);
        found.or_else(typed).map(|(written, does)| (written.as_str(), does))
    }
}

/// The text that `key` types, if it types any. Not that of a chord, such as `alt+b`.
pub(crate) fn typed(key: &KeyEvent) -> Option<&str> {
    let held = key.modifiers.intersection(Modifiers::CHORD);
    // Option is spent where it composes a character, such as the bracket on a German keyboard.
    let held = held.without(key.consumed_modifiers).without(Modifiers::SHIFT);
    let is_text = held.is_empty() && !key.text.chars().any(char::is_control);
    Some(key.text.as_str()).filter(|text| is_text && !text.is_empty())
}

/// What a list does with a key that its type leaves alone.
pub(crate) fn of_lists(key: &KeyEvent) -> Option<Step> {
    static KEYS: LazyLock<Chords<Step>> = LazyLock::new(|| {
        let moves = Move::ALL.into_iter().flat_map(|(step, _, chords)| {
            chords.iter().map(move |chord| ((*chord).to_string(), Step::Move(step)))
        });
        let others = [
            ("tab", Step::PassKeys(1)),
            ("shift+tab", Step::PassKeys(-1)),
            ("/", Step::Filter),
            ("esc", Step::ClearFilter),
        ];
        let others = others.map(|(chord, step)| (chord.to_string(), step));
        Chords::read(moves.chain(others)).0
    });
    KEYS.find(key).map(|(_, step)| *step)
}

/// What an input does with a key that types no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    Submit,
    Cancel,
    Go(To),
    Delete(To),
}

/// A place in an input's text, from the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum To {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

/// The keys that an input takes before its type does.
pub(crate) fn of_inputs(key: &KeyEvent) -> Option<Edit> {
    static KEYS: LazyLock<Chords<Edit>> = LazyLock::new(|| {
        edits(&[
            ("enter", Edit::Submit),
            ("esc", Edit::Cancel),
            ("left", Edit::Go(To::Left)),
            ("right", Edit::Go(To::Right)),
            ("alt+left", Edit::Go(To::WordLeft)),
            ("alt+right", Edit::Go(To::WordRight)),
            ("alt+b", Edit::Go(To::WordLeft)),
            ("alt+f", Edit::Go(To::WordRight)),
            ("cmd+left", Edit::Go(To::Start)),
            ("cmd+right", Edit::Go(To::End)),
            ("home", Edit::Go(To::Start)),
            ("end", Edit::Go(To::End)),
            ("backspace", Edit::Delete(To::Left)),
            ("shift+backspace", Edit::Delete(To::Left)),
            ("delete", Edit::Delete(To::Right)),
            ("alt+backspace", Edit::Delete(To::WordLeft)),
            ("alt+delete", Edit::Delete(To::WordRight)),
            ("alt+d", Edit::Delete(To::WordRight)),
            ("cmd+backspace", Edit::Delete(To::Start)),
        ])
    });
    KEYS.find(key).map(|(_, edit)| *edit)
}

/// The control chords that a shell's line has too, which an input takes when its type does not.
pub(crate) fn of_inputs_unbound(key: &KeyEvent) -> Option<Edit> {
    static KEYS: LazyLock<Chords<Edit>> = LazyLock::new(|| {
        edits(&[
            ("ctrl+a", Edit::Go(To::Start)),
            ("ctrl+e", Edit::Go(To::End)),
            ("ctrl+b", Edit::Go(To::Left)),
            ("ctrl+f", Edit::Go(To::Right)),
            ("ctrl+h", Edit::Delete(To::Left)),
            ("ctrl+w", Edit::Delete(To::WordLeft)),
            ("ctrl+u", Edit::Delete(To::Start)),
            ("ctrl+k", Edit::Delete(To::End)),
        ])
    });
    KEYS.find(key).map(|(_, edit)| *edit)
}

fn edits(edits: &[(&str, Edit)]) -> Chords<Edit> {
    Chords::read(edits.iter().map(|(chord, edit)| ((*chord).to_string(), *edit))).0
}

#[cfg(test)]
mod tests {
    use zeno_core::input::{Chord, Key};

    use super::*;

    #[test]
    fn every_key_that_zeno_gives_a_meaning_reads() {
        let press = |chord| Chord::parse(chord).unwrap().pressed();
        for (step, _, chords) in Move::ALL {
            for chord in chords {
                let chord = if *chord == "G" { "shift+g" } else { chord };
                assert_eq!(of_lists(&press(chord)), Some(Step::Move(step)), "{chord}");
            }
        }
        assert_eq!(of_inputs(&press("alt+b")), Some(Edit::Go(To::WordLeft)));
        assert_eq!(of_inputs(&press("b")), None);
        assert_eq!(of_inputs_unbound(&press("ctrl+k")), Some(Edit::Delete(To::End)));
    }

    #[test]
    fn a_key_is_found_as_it_was_written_by_the_character_it_types_too() {
        let keys = ["G", "g", "cmd+d", "/", "no such key"];
        let bound = keys.map(|key| (key.to_string(), Bound::Function));
        let (bindings, refused) = Bindings::read(bound);
        assert_eq!(refused.len(), 1, "{refused:?}");
        let find = |key: &KeyEvent| bindings.find(key).map(|(written, _)| written.to_string());
        let press = |chord| find(&Chord::parse(chord).unwrap().pressed());
        assert_eq!(press("shift+g").as_deref(), Some("G"));
        assert_eq!(press("g").as_deref(), Some("g"));
        assert_eq!(press("cmd+d").as_deref(), Some("cmd+d"));
        assert_eq!(press("d"), None);
        let german = KeyEvent {
            text: "/".into(),
            unshifted_codepoint: Some('7'),
            modifiers: Modifiers::SHIFT,
            ..KeyEvent::press(Key::Digit7)
        };
        assert_eq!(find(&german).as_deref(), Some("/"));
    }

    #[test]
    fn text_is_what_a_layout_makes_of_a_key_and_not_a_chord() {
        let event = |modifiers, consumed_modifiers, text: &str| {
            let text = text.to_string();
            KeyEvent { modifiers, consumed_modifiers, text, ..KeyEvent::press(Key::Digit5) }
        };
        let (none, alt) = (Modifiers::NONE, Modifiers::ALT);
        assert_eq!(typed(&event(alt, alt, "[")), Some("["));
        assert_eq!(typed(&event(alt, none, "5")), None);
        assert_eq!(typed(&event(Modifiers::SHIFT, none, "%")), Some("%"));
        assert_eq!(typed(&event(Modifiers::SUPER, none, "5")), None);
        assert_eq!(typed(&event(none, none, "\r")), None);
    }
}
