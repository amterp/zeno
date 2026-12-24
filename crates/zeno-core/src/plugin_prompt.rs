//! What a plugin asks the person at a window, and what the person says back
//! (`docs/contracts.md`, section 5.9).

use crate::overlay::Tone;

/// What a question asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginAsks {
    /// One of `options`.
    Pick { options: Vec<String> },
    /// A line of text.
    Input { placeholder: String },
    /// A yes, or nothing.
    Confirm(Confirm),
}

/// A question whose only answers are yes and dismissing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    /// What is said under the title.
    pub markdown: Option<String>,
    /// The words on the button that confirms.
    pub label: String,
    pub tone: Tone,
    /// What has to be typed, letter for letter, before the button works.
    pub type_to_confirm: Option<String>,
}

impl Confirm {
    /// Whether Return alone confirms. For an error, somebody pressing Return at what they were
    /// typing when the question opened would confirm it unread, unless it has them type a word.
    pub fn return_confirms(&self) -> bool {
        self.tone != Tone::Error || self.type_to_confirm.is_some()
    }

    /// Whether `typed` is what the question has somebody type, if it does.
    pub fn is_met_by(&self, typed: &str) -> bool {
        self.type_to_confirm.as_deref().is_none_or(|asked| asked == typed)
    }
}

/// What the person said to a question they did not dismiss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginReply {
    /// The option picked or the line typed.
    Text(String),
    /// Yes to a confirm, with what was typed in its field.
    Confirmed { typed: String },
}
