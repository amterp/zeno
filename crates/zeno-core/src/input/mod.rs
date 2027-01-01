//! What happens when you type: the vocabulary, the precedence, and the route out.

mod bindings;
mod chord_match;
mod composition;
pub mod dropped;
mod held_keys;
pub mod image;
mod image_input;
mod key;
mod key_event;
mod keymap;
mod option_as_alt;
mod pane_channel;
mod pane_input;
mod pressed;
mod settings;
mod type_keys;

pub use bindings::{
    Action, ArgumentBinding, Bindings, CatalogAction, Chord, ghostty_equivalent, renamed_action,
};
pub use chord_match::ChordSet;
pub use composition::{Outcome as CompositionOutcome, outcome as composition_outcome};
pub use held_keys::HeldKeys;
pub use image_input::{ImageCancellation, ImageInput, ImagePasteError, ImageUpload};
pub use key::Key;
pub use key_event::{KeyAction, KeyEvent, Modifiers};
pub use keymap::{Binding, Keymap, Resolution, TEXT_EDITING};
pub use option_as_alt::OptionAsAlt;
pub use pane_channel::{InputEvent, InputSink, Mouse, MouseAction, MouseButton, NotSent, Wheel};
pub use pane_input::PaneInput;
pub use pressed::{MAX_SENT_KEYS, SEND_KEY_GAP, check_key_count, check_sent_keys};
pub use settings::PaneInputSettings;
pub use type_keys::TypeKeys;
