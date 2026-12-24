//! What `ui.pick`, `ui.input` and `ui.confirm` ask the person (`docs/contracts.md`, section 5.9):
//! the prompt a suspended handler waits on, as the window that started its action shows it.

use mlua::{IntoLua, Lua, Value};
use zeno_core::overlay::{MAX_LABEL_CHARS, Tone};
use zeno_core::plugin_prompt::{Confirm, PluginAsks, PluginReply};

use crate::host::{Json, JsonMap, PluginId};
use crate::loader::Layer;

/// The most handlers of one plugin that may wait on the person at once.
pub const MOST_WAITING: usize = 8;

/// The most options a pick offers, and the longest a title, an option or a placeholder may be.
pub const MOST_OPTIONS: usize = 256;
pub const LONGEST_TEXT_BYTES: usize = 512;

/// The longest body a confirm shows.
pub const LONGEST_BODY_BYTES: usize = 16 * 1024;

/// The call that asks, which says the fields it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asking {
    Pick,
    Input,
    Confirm,
}

impl Asking {
    pub(crate) fn from_name(name: &str) -> Option<Asking> {
        match name {
            "pick" => Some(Asking::Pick),
            "input" => Some(Asking::Input),
            "confirm" => Some(Asking::Confirm),
            _ => None,
        }
    }

    pub(crate) fn call(self) -> &'static str {
        match self {
            Asking::Pick => "ui.pick",
            Asking::Input => "ui.input",
            Asking::Confirm => "ui.confirm",
        }
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            Asking::Pick => &["title", "options"],
            Asking::Input => &["title", "placeholder"],
            Asking::Confirm => &["title", "body", "confirm", "tone", "type_to_confirm"],
        }
    }
}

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
    pub kind: PluginAsks,
}

/// What a handler is given for the person's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Accepted {
    /// Dismissed, or answered with something that was not asked for.
    Nothing,
    Text(String),
    Yes,
}

impl IntoLua for Accepted {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        match self {
            Accepted::Nothing => Ok(Value::Nil),
            Accepted::Text(text) => text.into_lua(lua),
            Accepted::Yes => Ok(Value::Boolean(true)),
        }
    }
}

impl Asks {
    /// Reads the table a question was asked with.
    pub(crate) fn read(asking: Asking, opts: &Json) -> Result<Asks, String> {
        let what = asking.call();
        // An empty Lua table reads as an empty list.
        let none = JsonMap::new();
        let opts = match opts {
            Json::Object(opts) => opts,
            Json::Array(empty) if empty.is_empty() => &none,
            _ => return Err(format!("{what}: expected a table of options")),
        };
        if let Some(unknown) = opts.keys().find(|key| !asking.fields().contains(&key.as_str())) {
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
        let kind = match asking {
            Asking::Pick => PluginAsks::Pick { options: read_options(what, opts)? },
            Asking::Input => PluginAsks::Input { placeholder: text("placeholder")? },
            Asking::Confirm if title.is_empty() => {
                return Err(format!("{what}: `title` is required"));
            }
            Asking::Confirm => PluginAsks::Confirm(read_confirm(what, opts)?),
        };
        Ok(Asks { title, kind })
    }

    /// What the handler is given for the person's `reply`. A dismissal is nothing, and so is an
    /// answer the question did not offer.
    pub(crate) fn accepts(&self, reply: Option<PluginReply>) -> Accepted {
        match (&self.kind, reply) {
            (PluginAsks::Pick { options }, Some(PluginReply::Text(picked)))
                if options.contains(&picked) =>
            {
                Accepted::Text(picked)
            }
            (PluginAsks::Input { .. }, Some(PluginReply::Text(typed))) => Accepted::Text(typed),
            (PluginAsks::Confirm(asked), Some(PluginReply::Confirmed { typed }))
                if asked.is_met_by(&typed) =>
            {
                Accepted::Yes
            }
            _ => Accepted::Nothing,
        }
    }
}

fn read_options(what: &str, opts: &JsonMap) -> Result<Vec<String>, String> {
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
                return Err(format!("{what}: an option must be 1 to {LONGEST_TEXT_BYTES} bytes"));
            }
            Some(option) if options.iter().any(|listed| listed == option) => {
                return Err(format!("{what}: the option `{option}` is listed twice"));
            }
            Some(option) => options.push(option.to_string()),
            None => return Err(format!("{what}: `options` must be a list of strings")),
        }
    }
    Ok(options)
}

fn read_confirm(what: &str, opts: &JsonMap) -> Result<Confirm, String> {
    let line = |name: &str| match opts.get(name) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("{what}: `{name}` must be a string")),
    };
    let label = match line("confirm")? {
        None => "Confirm".to_string(),
        Some(label) if label.trim().is_empty() || label.chars().count() > MAX_LABEL_CHARS => {
            return Err(format!("{what}: `confirm` must be 1 to {MAX_LABEL_CHARS} characters"));
        }
        Some(label) => label.clone(),
    };
    let tone = match line("tone")? {
        None => Tone::Neutral,
        Some(name) => Tone::from_name(name).ok_or_else(|| {
            let known = Tone::ALL.map(Tone::name).join(", ");
            format!("{what}: `{name}` is not a tone; the tones are {known}")
        })?,
    };
    let type_to_confirm = match line("type_to_confirm")? {
        Some(asked)
            if asked.trim() != asked
                || asked.is_empty()
                || asked.len() > LONGEST_TEXT_BYTES
                || asked.contains(char::is_control) =>
        {
            return Err(format!(
                "{what}: `type_to_confirm` must be one line of 1 to {LONGEST_TEXT_BYTES} bytes, \
                 with no space at either end"
            ));
        }
        asked => asked.cloned(),
    };
    Ok(Confirm { markdown: read_body(what, opts)?, label, tone, type_to_confirm })
}

fn read_body(what: &str, opts: &JsonMap) -> Result<Option<String>, String> {
    let shape = || format!("{what}: `body` must be a table holding `markdown`, a string");
    let body = match opts.get("body") {
        None | Some(Json::Null) => return Ok(None),
        Some(Json::Object(body)) => body,
        Some(_) => return Err(shape()),
    };
    if let Some(unknown) = body.keys().find(|key| *key != "markdown") {
        return Err(format!("{what}: `body.{unknown}` is not a field it takes"));
    }
    match body.get("markdown") {
        Some(Json::String(text)) if text.len() > LONGEST_BODY_BYTES => {
            Err(format!("{what}: `body.markdown` is longer than {LONGEST_BODY_BYTES} bytes"))
        }
        Some(Json::String(text)) => Ok(Some(text.clone())),
        _ => Err(shape()),
    }
}
