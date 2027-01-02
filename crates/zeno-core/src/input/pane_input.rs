//! One pane's input path: keymap first, then the pane's type, then out to the daemon.
//!
//! The whole of "what happens when you type" in one place, so the shell above only has to
//! decide *that* a key was pressed and this decides what it means. It lives in the core
//! rather than beside the window because every decision here is testable and none of it is
//! about macOS - what it needs from the outside, a way to reach the pane's daemon, arrives as
//! a trait.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use super::held_keys::Follows;
use super::{
    HeldKeys, InputEvent, InputSink, KeyAction, KeyEvent, Keymap, NotSent, PaneInputSettings,
    Resolution, TypeKeys,
};
use crate::diagnostics::log::{self, LogLevel};
use crate::fields;
use crate::mirror::backend::PaneId;

/// The input path into one pane.
pub struct PaneInput {
    pane: PaneId,
    sink: Arc<dyn InputSink>,
    typing: RwLock<Typing>,
    /// What the pane's type takes before its program.
    type_keys: Arc<TypeKeys>,
    /// Whether the pane runs a program, which `[text]` writes to.
    has_program: bool,
    /// Tells this input path apart from every other in [`HeldKeys`].
    id: u64,
    held: Arc<HeldKeys>,
}

/// What takes a key before the pane's program.
enum Taken {
    Keymap(Resolution),
    /// The chord it is, as the type declared it.
    Type(String),
    /// The type too, which draws rows and gets the key as it is.
    Rows,
}

struct Typing {
    keymap: Keymap,
    settings: PaneInputSettings,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl std::fmt::Debug for PaneInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaneInput")
            .field("pane", &self.pane)
            .field("sink", &self.sink.description())
            .finish_non_exhaustive()
    }
}

impl PaneInput {
    /// `held` is shared by every pane whose keys the same keyboard presses.
    pub fn new(
        pane: PaneId,
        sink: Arc<dyn InputSink>,
        settings: &PaneInputSettings,
        held: Arc<HeldKeys>,
    ) -> PaneInput {
        PaneInput {
            pane,
            sink,
            typing: RwLock::new(Typing { keymap: settings.keymap(), settings: settings.clone() }),
            type_keys: Arc::default(),
            has_program: true,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            held,
        }
    }

    /// The path into a pane with no program, such as a canvas. A chord in `[text]` keeps a key from
    /// the pane's type there too, but writes nothing, so it does not take the key.
    #[must_use]
    pub fn without_program(self) -> PaneInput {
        PaneInput { has_program: false, ..self }
    }

    /// Takes a reloaded config's settings for keystrokes from now on.
    pub fn resettle(&self, settings: &PaneInputSettings) {
        let mut typing = self.typing.write().expect("a panicking sender poisoned the settings");
        typing.keymap = settings.keymap();
        typing.settings = settings.clone();
    }

    /// Takes the chords the pane's type declares, for keys pressed from now on.
    pub fn set_type_keys(&self, chords: &[String]) {
        self.type_keys.declare(&self.pane, chords);
    }

    /// The type's chords themselves, for whoever hears first that they changed.
    pub fn type_keys(&self) -> &Arc<TypeKeys> {
        &self.type_keys
    }

    pub fn is_unbound(&self, key: &KeyEvent) -> bool {
        let typing = self.typing.read().expect("a panicking sender poisoned the settings");
        typing.keymap.is_unbound(key)
    }

    /// Whether a chord on exactly `key` takes it before the pane's program.
    pub fn takes(&self, key: &KeyEvent) -> bool {
        self.taken_as(key).is_some()
    }

    fn taken(&self, key: &KeyEvent) -> Option<Taken> {
        key.bound(|key| self.taken_as(key))
    }

    fn taken_as(&self, key: &KeyEvent) -> Option<Taken> {
        let resolution = {
            let typing = self.typing.read().expect("a panicking sender poisoned the settings");
            typing.keymap.resolve(key)
        };
        if resolution != Resolution::Unbound {
            return self.has_program.then_some(Taken::Keymap(resolution));
        }
        let of_rows = || self.type_keys.is_in_rows(key).then_some(Taken::Rows);
        self.type_keys.find(key).map(Taken::Type).or_else(of_rows)
    }

    /// Gives `key` to the pane's type if it is the type's, and says whether it was: declared by the
    /// type and left alone by the keymap, or pressed for a type and still down.
    ///
    /// Asked by [`PaneInput::send`] for every key, and before the input method sees it by
    /// [`PaneInput::send_before_input_method`].
    pub fn send_to_type(&self, key: &KeyEvent) -> bool {
        let chord = match self.held.follow(self.id, key) {
            Some(Follows::Nothing) => return true,
            Some(Follows::Repeats(chord)) => chord,
            // Only a press starts it, so that a key the program was sent stays the program's
            // through a reload that declares it.
            None if key.action != KeyAction::Press => return false,
            None => {
                let Some(Taken::Type(chord)) = self.taken(key) else { return false };
                self.held.press(self.id, key, chord.clone());
                chord
            }
        };
        log::debug("input.type_key", fields! { "pane" => self.pane.to_string() });
        self.send_event(InputEvent::TypeKey { chord });
        true
    }

    /// Sends `key` if no input method is to see it, and says whether it was sent. An input method
    /// would start an accent for a type's chord such as `opt+e`, and a word for `j` in a pane of
    /// rows where nothing takes text.
    pub fn send_before_input_method(&self, key: &KeyEvent) -> bool {
        self.send_to_type(key) || (self.type_keys.takes_all() && self.send(key))
    }

    /// Sends one keystroke, unless the keymap or the pane's type takes it, and says whether the
    /// pane's program got it: as itself, or as the text a binding writes.
    pub fn send(&self, key: &KeyEvent) -> bool {
        if self.send_to_type(key) {
            return false;
        }
        let resolution = match self.taken(key) {
            Some(Taken::Keymap(resolution)) => resolution,
            Some(Taken::Type(_) | Taken::Rows) | None => Resolution::Unbound,
        };
        let (as_alt, option_as_alt) = {
            let typing = self.typing.read().expect("a panicking sender poisoned the settings");
            (typing.settings.as_alt(key), typing.settings.option_as_alt)
        };
        match resolution {
            Resolution::Text(bytes) => {
                if log::enabled(LogLevel::Debug) {
                    log::debug(
                        "input.bound.text",
                        fields! {
                            "key" => key.key.as_str(),
                            "mods" => key.modifiers.names().join("+"),
                            "bytes" => bytes.len(),
                        },
                    );
                }
                self.send_event(InputEvent::Bytes(bytes));
                true
            }
            Resolution::Action(_) => {
                if log::enabled(LogLevel::Debug) {
                    log::debug(
                        "input.bound",
                        fields! {
                            "key" => key.key.as_str(),
                            "mods" => key.modifiers.names().join("+"),
                        },
                    );
                }
                false
            }
            Resolution::Unbound => {
                let key = as_alt.unwrap_or_else(|| key.clone());
                if log::enabled(LogLevel::Debug) {
                    log::debug(
                        "input.key",
                        fields! {
                            "key" => key.key.as_str(),
                            "mods" => key.modifiers.names().join("+"),
                            "action" => key.action.as_str(),
                        },
                    );
                }
                self.send_event(InputEvent::Key { key, option_as_alt });
                true
            }
        }
    }

    /// Text an input method committed, written as it stands: neither a keystroke for the
    /// encoder to reinterpret nor a paste to fence, which is what Ghostty's own surface does
    /// with a commit.
    pub fn send_text(&self, text: &str) {
        log::debug(
            "input.text",
            fields! {
                "characters" => text.chars().count(),
                "text" => if log::includes_input() { format!("{text:?}") } else { String::new() },
            },
        );
        self.send_event(InputEvent::Bytes(text.as_bytes().to_vec()));
    }

    /// A paste, which the daemon holds for confirmation when writing it would run several
    /// lines as typed. `confirmed` is somebody saying yes to one it held.
    pub fn paste(&self, text: &str, confirmed: bool) {
        if text.is_empty() {
            return;
        }
        log::info(
            "input.paste",
            fields! {
                "characters" => text.chars().count(),
                "confirmed" => confirmed,
                "text" => if log::includes_input() { format!("{text:?}") } else { String::new() },
            },
        );
        self.send_event(InputEvent::Paste { text: text.to_string(), confirmed });
    }

    /// A wheel turn or the mouse over the pane, for a program that may have asked for it.
    pub fn pointer(&self, event: InputEvent) {
        self.send_event(event);
    }

    /// Ghostty's clear_screen, with the key whose binding asked for it if one did.
    pub fn clear_screen(&self, key: Option<&KeyEvent>) {
        let (key, option_as_alt) = {
            let typing = self.typing.read().expect("a panicking sender poisoned the settings");
            let key = key.map(|key| typing.settings.as_alt(key).unwrap_or_else(|| key.clone()));
            (key, typing.settings.option_as_alt)
        };
        log::info("input.clear_screen", fields! { "pane" => self.pane.to_string() });
        self.send_event(InputEvent::ClearScreen { key, option_as_alt });
    }

    /// Ghostty's reset, which repaints the pane from a blank terminal.
    pub fn reset(&self) {
        log::info("input.reset", fields! { "pane" => self.pane.to_string() });
        self.send_event(InputEvent::Reset);
    }

    /// The pane gained or lost the keyboard of a focused window, for a program that asked.
    pub fn focus(&self, focused: bool) {
        self.send_event(InputEvent::Focus(focused));
    }

    fn send_event(&self, event: InputEvent) {
        match self.sink.send(&self.pane, event) {
            Ok(()) => {}
            // Only a paste can be this large, and nothing else says it was dropped.
            Err(not_sent @ NotSent::TooLarge { .. }) => log::warn(
                "input.not_sent",
                fields! {
                    "pane" => self.pane.to_string(),
                    "why" => not_sent.to_string(),
                    "impact" => "the paste did not reach the pane; nothing of it was typed",
                    "check" => "paste it in parts, or put it in a file and give the program \
                                the file's path",
                },
            ),
            // The connection says why once, where it ended or stalled, rather than per key.
            Err(not_sent) => log::debug(
                "input.not_sent",
                fields! { "pane" => self.pane.to_string(), "why" => not_sent.to_string() },
            ),
        }
    }
}
