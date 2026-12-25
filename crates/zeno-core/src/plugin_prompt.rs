//! What a plugin asks the person at a window, and what the person says back
//! (`docs/contracts.md`, section 5.9).

use crate::overlay::Tone;

/// What a question asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginAsks {
    Pick(Pick),
    /// A line of text.
    Input {
        placeholder: String,
    },
    /// A yes, or nothing.
    Confirm(Confirm),
}

/// A question answered with one of its options, or with any number of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub options: Vec<PickOption>,
    pub multiple: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PickOption {
    /// What the plugin is given when this one is picked.
    pub id: String,
    pub label: String,
    /// Said beside the label, dimmer. Empty when there is nothing to add.
    pub detail: String,
    /// The heading it is listed under. Empty for none.
    pub section: String,
    /// Ticked when the question opens, or highlighted where only one may be picked.
    pub selected: bool,
}

impl PickOption {
    /// One that is only its name.
    pub fn plain(name: impl Into<String>) -> PickOption {
        let id = name.into();
        PickOption { label: id.clone(), id, ..PickOption::default() }
    }

    fn is_plain(&self) -> bool {
        *self == PickOption::plain(self.id.as_str())
    }
}

impl Pick {
    /// One of `names`, with nothing else said about any of them.
    pub fn one_of(names: impl IntoIterator<Item = String>) -> Pick {
        Pick { options: names.into_iter().map(PickOption::plain).collect(), multiple: false }
    }

    /// Whether a list of names says everything this asks.
    pub fn is_plain(&self) -> bool {
        !self.multiple && self.options.iter().all(PickOption::is_plain)
    }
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
    /// The ids ticked in a pick that takes several, which may be none.
    Picked(Vec<String>),
    /// Yes to a confirm, with what was typed in its field.
    Confirmed { typed: String },
}
