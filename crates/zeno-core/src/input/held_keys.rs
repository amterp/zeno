//! Which keys that are down now belong to a pane's type (`docs/pane-types.md`, section 9.2).
//!
//! One table for the whole app, because a key can be pressed in one pane and let go in another.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{Key, KeyAction, KeyEvent, Modifiers};
use crate::diagnostics::poison;

/// Keys by where they are on the keyboard, since what one types changes with the modifiers let go
/// before it.
#[derive(Debug, Default)]
pub struct HeldKeys {
    held: Mutex<HashMap<Key, Held>>,
}

#[derive(Debug)]
struct Held {
    /// The input path it was pressed on.
    owner: u64,
    chord: String,
    modifiers: Modifiers,
}

/// What a key that is down for a type does now.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Follows {
    /// Pressed again by the keyboard, in the pane it was pressed in and with the same modifiers.
    Repeats(String),
    /// Nothing, and no program hears of it either.
    Nothing,
}

impl HeldKeys {
    pub(super) fn press(&self, owner: u64, key: &KeyEvent, chord: String) {
        let modifiers = key.modifiers.intersection(Modifiers::CHORD);
        self.held().insert(key.key, Held { owner, chord, modifiers });
    }

    /// What `key` does if it is still the type's it was pressed for, or None when it is not.
    ///
    /// A fresh press ends the last one: macOS sends no release for a key let go while ⌘ is down,
    /// nor for one let go in another app.
    pub(super) fn follow(&self, owner: u64, key: &KeyEvent) -> Option<Follows> {
        let mut held = self.held();
        match key.action {
            KeyAction::Press => {
                held.remove(&key.key);
                None
            }
            KeyAction::Release => held.remove(&key.key).map(|_| Follows::Nothing),
            KeyAction::Repeated => held.get(&key.key).map(|down| {
                let same = down.modifiers == key.modifiers.intersection(Modifiers::CHORD);
                if down.owner == owner && same {
                    Follows::Repeats(down.chord.clone())
                } else {
                    Follows::Nothing
                }
            }),
        }
    }

    /// Whether `key` belongs to a type in some pane, for a place that has no input path of its
    /// own, such as a web page.
    pub fn takes(&self, key: &KeyEvent) -> bool {
        self.follow(0, key).is_some()
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Held>> {
        poison::lock(&self.held, "keys held for a pane's type")
    }
}
