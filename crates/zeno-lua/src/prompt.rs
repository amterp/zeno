//! What `ui.pick` and `ui.input` ask the person (`docs/contracts.md`, section 5.9): the prompt a
//! suspended handler waits on, as the window that started its action shows it.

use crate::host::{Json, JsonMap, PluginId};
use crate::loader::Layer;

/// The most handlers of one plugin that may wait on the person at once.
pub const MOST_WAITING: usize = 8;

/// The most options a pick offers, and the longest a title, an option or a placeholder may be.
pub const MOST_OPTIONS: usize = 256;
pub const LONGEST_TEXT_BYTES: usize = 512;

/// A prompt a handler is suspended on, by the id its answer names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub id: u64,
    pub plugin: PluginId,
    pub layer: Layer,
    pub asks: Asks,
}

/// What a prompt asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    pub title: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One of `options`, which the handler is given back.
    Pick { options: Vec<String> },
    /// A line of text.
    Input { placeholder: String },
}

impl Asks {
    /// Reads the table `ui.pick` or `ui.input` was called with. `what` names the call in an
    /// error.
    pub(crate) fn read(what: &str, pick: bool, opts: &Json) -> Result<Asks, String> {
        // An empty Lua table reads as an empty list.
        let none = JsonMap::new();
        let opts = match opts {
            Json::Object(opts) => opts,
            Json::Array(empty) if empty.is_empty() => &none,
            _ => return Err(format!("{what}: expected a table of options")),
        };
        let allowed: &[&str] = if pick { &["title", "options"] } else { &["title", "placeholder"] };
        if let Some(unknown) = opts.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(format!("{what}: `{unknown}` is not a field it takes"));
        }
        let text = |name: &str| match opts.get(name) {
            None | Some(Json::Null) => Ok(String::new()),
            Some(Json::String(text)) if text.len() <= LONGEST_TEXT_BYTES => Ok(text.clone()),
            Some(Json::String(_)) => {
                Err(format!("{what}: `{name}` is longer than {LONGEST_TEXT_BYTES} bytes"))
            }
            Some(_) => Err(format!("{what}: `{name}` must be a string")),
        };
        let title = text("title")?;
        if !pick {
            return Ok(Asks { title, kind: Kind::Input { placeholder: text("placeholder")? } });
        }
        let none = Vec::new();
        let listed = match opts.get("options") {
            Some(Json::Array(listed)) => listed,
            // An empty Lua table reads as an empty map.
            Some(Json::Object(empty)) if empty.is_empty() => &none,
            _ => return Err(format!("{what}: `options` must be a list of strings")),
        };
        if listed.is_empty() || listed.len() > MOST_OPTIONS {
            return Err(format!("{what}: `options` must hold 1 to {MOST_OPTIONS} strings"));
        }
        let mut options = Vec::with_capacity(listed.len());
        for option in listed {
            match option.as_str() {
                Some(option) if option.is_empty() || option.len() > LONGEST_TEXT_BYTES => {
                    return Err(format!(
                        "{what}: an option must be 1 to {LONGEST_TEXT_BYTES} bytes"
                    ));
                }
                Some(option) if options.iter().any(|listed| listed == option) => {
                    return Err(format!("{what}: the option `{option}` is listed twice"));
                }
                Some(option) => options.push(option.to_string()),
                None => return Err(format!("{what}: `options` must be a list of strings")),
            }
        }
        Ok(Asks { title, kind: Kind::Pick { options } })
    }

    /// What the handler is given for the person's `answer`: the option picked or the text typed.
    /// None, a dismissal, stays none, and so does a pick of something that was not offered.
    pub(crate) fn accepts(&self, answer: Option<String>) -> Option<String> {
        match &self.kind {
            Kind::Pick { options } => answer.filter(|picked| options.contains(picked)),
            Kind::Input { .. } => answer,
        }
    }
}
