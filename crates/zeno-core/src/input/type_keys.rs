use std::sync::RwLock;

use super::{ChordSet, KeyEvent};
use crate::diagnostics::log;
use crate::fields;
use crate::mirror::backend::PaneId;

/// The chords one pane's type takes before the pane's program. Shared by what hears of them from
/// the daemon and what compares each key with them, so that a key pressed after a daemon said what
/// it declares is never compared with what the one before it did.
#[derive(Debug, Default)]
pub struct TypeKeys(RwLock<ChordSet>);

impl TypeKeys {
    /// Takes the chords the type of `pane` declares, for keys pressed from now on.
    pub fn declare(&self, pane: &PaneId, chords: &[String]) {
        let (read, refused) = ChordSet::read(chords.iter().cloned());
        if !refused.is_empty() {
            log::warn(
                "input.type_keys_unread",
                fields! {
                    "pane" => pane.to_string(),
                    "keys" => refused.join("; "),
                    "impact" => "the pane's type never hears these keys; they go to the pane's \
                                 program",
                    "check" => "the `keys` of the plugin's type, which `zeno plugin check` reads",
                },
            );
        }
        *self.0.write().expect("a panicking sender poisoned the type's keys") = read;
    }

    /// The chord `key` is, as the type declared it.
    pub(super) fn find(&self, key: &KeyEvent) -> Option<String> {
        let chords = self.0.read().expect("a panicking sender poisoned the type's keys");
        chords.find(key).map(str::to_string)
    }
}
