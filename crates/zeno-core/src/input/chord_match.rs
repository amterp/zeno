//! Chords compared with what was pressed, by the character the person's keyboard layout gives.
//!
//! An author writes `cmd+j` and a person looks for the key marked J, wherever their layout puts
//! it. A key that types no character, such as an arrow or F5, is the same key on every layout.

use std::collections::HashMap;

use super::pressed::us_characters;
use super::{Chord, Key, KeyEvent, Modifiers};

/// What a key is called when a chord is compared with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Named {
    Character(char),
    Key(Key),
}

/// A set of chords, each spelled as it was given.
#[derive(Debug, Clone, Default)]
pub struct ChordSet {
    chords: HashMap<(Named, Modifiers), String>,
}

impl ChordSet {
    /// The chords that read, and a refusal for each that does not.
    pub fn read(chords: impl IntoIterator<Item = String>) -> (ChordSet, Vec<String>) {
        let mut set = ChordSet::default();
        let mut refused = Vec::new();
        for text in chords {
            match Chord::parse(&text) {
                Ok(chord) => {
                    let name = us_characters(chord.key)
                        .map_or(Named::Key(chord.key), |(character, _)| {
                            Named::Character(character)
                        });
                    set.chords.insert((name, chord.modifiers), text);
                }
                Err(why) => refused.push(format!("`{text}`: {why}")),
            }
        }
        (set, refused)
    }

    pub fn is_empty(&self) -> bool {
        self.chords.is_empty()
    }

    /// The chord `key` is, as it was given.
    pub fn find(&self, key: &KeyEvent) -> Option<&str> {
        if self.is_empty() {
            return None;
        }
        let held = key.modifiers.intersection(Modifiers::CHORD);
        let find = |name| self.chords.get(&(name, held)).map(String::as_str);
        let Some((printed_us, _)) = us_characters(key.key) else {
            return find(Named::Key(key.key));
        };
        let typed = key.unshifted_codepoint.filter(|typed| is_in_a_chord(*typed));
        let by_layout = typed.and_then(|typed| find(Named::Character(typed)));
        // A layout such as a Russian one gives no character that a chord names. A French one
        // gives `&` for the key marked 1, which is still what a person presses for 1.
        let by_position = typed.is_none()
            || (printed_us.is_ascii_digit() && !typed.is_some_and(|typed| typed.is_ascii_digit()));
        by_layout.or_else(|| by_position.then(|| find(Named::Character(printed_us))).flatten())
    }
}

/// Whether a chord can name the key that types `character` with nothing held.
fn is_in_a_chord(character: char) -> bool {
    character.is_ascii_lowercase()
        || character.is_ascii_digit()
        || " -=[]\\;',./`".contains(character)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(chord: &str, key: Key, modifiers: Modifiers, typed: Option<char>) -> bool {
        let (set, refused) = ChordSet::read([chord.to_string()]);
        assert!(refused.is_empty(), "{refused:?}");
        let event = KeyEvent { modifiers, unshifted_codepoint: typed, ..KeyEvent::press(key) };
        set.find(&event) == Some(chord)
    }

    const CMD: Modifiers = Modifiers::SUPER;

    #[test]
    fn a_letter_is_the_key_the_layout_marks_with_it() {
        assert!(found("cmd+j", Key::KeyJ, CMD, Some('j')), "US");
        assert!(found("cmd+j", Key::KeyC, CMD, Some('j')), "Dvorak's J is where US has C");
        assert!(!found("cmd+j", Key::KeyJ, CMD, Some('h')), "and its H is where US has J");
        assert!(found("cmd+/", Key::BracketLeft, CMD, Some('/')), "Dvorak's slash");
    }

    #[test]
    fn a_layout_with_no_such_characters_falls_back_to_the_position() {
        assert!(found("cmd+j", Key::KeyJ, CMD, Some('о')), "Russian");
        assert!(found("cmd+j", Key::KeyJ, CMD, None));
        assert!(!found("cmd+j", Key::KeyK, CMD, Some('л')));
    }

    #[test]
    fn a_digit_is_its_key_where_the_layout_types_it_with_shift() {
        assert!(found("cmd+1", Key::Digit1, CMD, Some('&')), "French");
        assert!(found("cmd+4", Key::Digit4, CMD, Some('\'')), "French");
        assert!(found("cmd+'", Key::Digit4, CMD, Some('\'')), "French");
    }

    #[test]
    fn modifiers_match_exactly_and_locks_do_not_count() {
        let shifted = Modifiers(CMD.0 | Modifiers::SHIFT.0);
        assert!(found("cmd+shift+j", Key::KeyJ, shifted, Some('j')));
        assert!(!found("cmd+j", Key::KeyJ, shifted, Some('j')));
        assert!(!found("cmd+shift+j", Key::KeyJ, CMD, Some('j')));
        assert!(found("shift+j", Key::KeyJ, Modifiers::SHIFT, Some('j')), "a shifted letter");
        let locked = Modifiers(CMD.0 | Modifiers::CAPS_LOCK.0);
        assert!(found("cmd+j", Key::KeyJ, locked, Some('j')));
    }

    #[test]
    fn a_named_key_is_the_same_key_on_every_layout() {
        assert!(found("ctrl+enter", Key::Enter, Modifiers::CONTROL, None));
        assert!(found("cmd+down", Key::ArrowDown, CMD, Some('\u{f701}')));
        assert!(found("f5", Key::F5, Modifiers::NONE, None));
        assert!(!found("1", Key::Numpad1, Modifiers::NONE, Some('1')), "the keypad is its own");
        assert!(!found("enter", Key::NumpadEnter, Modifiers::NONE, None));
    }

    #[test]
    fn a_chord_that_does_not_read_is_refused_and_the_others_are_kept() {
        let (set, refused) = ChordSet::read(["cmd+nokey".to_string(), "cmd+j".to_string()]);
        assert_eq!(refused.len(), 1);
        assert!(refused[0].contains("cmd+nokey"), "{refused:?}");
        assert!(!set.is_empty());
    }
}
