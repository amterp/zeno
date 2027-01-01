//! What `ui.pick`, `ui.input` and `ui.confirm` ask the person (`docs/contracts.md`, section 5.9):
//! the prompt a suspended handler waits on, as the window that started its action shows it.

use std::sync::atomic::{AtomicU64, Ordering};

use mlua::{IntoLua, Lua, Value};
use zeno_core::overlay::{MAX_LABEL_CHARS, Tone};
use zeno_core::plugin_prompt::{Confirm, Pick, PickOption, PluginAsks, PluginReply};

use crate::host::{Json, JsonMap, PluginId};
use crate::loader::Layer;

/// The most handlers of one plugin that may wait on the person at once.
pub const MOST_WAITING: usize = 8;

/// The most options a pick offers, and the longest a title, a placeholder or any text of an option
/// may be.
pub const MOST_OPTIONS: usize = 256;
pub const LONGEST_TEXT_BYTES: usize = 512;

/// The longest body a confirm shows.
pub const LONGEST_BODY_BYTES: usize = 16 * 1024;

/// The call that asks, which says the fields it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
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
            Asking::Pick => &["title", "options", "multiple"],
            Asking::Input => &["title", "placeholder"],
            Asking::Confirm => &["title", "body", "confirm", "tone", "type_to_confirm"],
        }
    }
}

/// The id of a new question, which no other has that this process asks. A window can still show one
/// from before a restart, so the ids go on from where an earlier process could have got to.
pub fn next_id(now_ms: u64) -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_max(now_ms << 12, Ordering::SeqCst);
    LAST.fetch_add(1, Ordering::SeqCst) + 1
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
pub enum Accepted {
    /// Dismissed, or answered with something that was not asked for.
    Nothing,
    Text(String),
    Picked(Vec<String>),
    Yes,
}

impl IntoLua for Accepted {
    fn into_lua(self, lua: &Lua) -> mlua::Result<Value> {
        match self {
            Accepted::Nothing => Ok(Value::Nil),
            Accepted::Text(text) => text.into_lua(lua),
            Accepted::Picked(ids) => ids.into_lua(lua),
            Accepted::Yes => Ok(Value::Boolean(true)),
        }
    }
}

impl Asks {
    /// Reads the table a question was asked with.
    pub fn read(asking: Asking, opts: &Json) -> Result<Asks, String> {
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
            Asking::Pick => PluginAsks::Pick(read_pick(what, opts)?),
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
    pub fn accepts(&self, reply: Option<PluginReply>) -> Accepted {
        match (&self.kind, reply) {
            (PluginAsks::Pick(pick), Some(PluginReply::Text(picked)))
                if !pick.multiple && pick.options.iter().any(|option| option.id == picked) =>
            {
                Accepted::Text(picked)
            }
            (PluginAsks::Pick(pick), Some(PluginReply::Picked(picked))) if pick.multiple => {
                let offered: Vec<&String> = pick.options.iter().map(|option| &option.id).collect();
                if picked.iter().any(|id| !offered.contains(&id)) {
                    return Accepted::Nothing;
                }
                Accepted::Picked(
                    offered.into_iter().filter(|id| picked.contains(id)).cloned().collect(),
                )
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

fn read_pick(what: &str, opts: &JsonMap) -> Result<Pick, String> {
    let multiple = read_flag(what, "multiple", opts)?;
    let none = Vec::new();
    let listed = match opts.get("options") {
        Some(Json::Array(listed)) => listed,
        // An empty Lua table reads as an empty map.
        Some(Json::Object(empty)) if empty.is_empty() => &none,
        _ => return Err(format!("{what}: `options` must be a list of strings or tables")),
    };
    if listed.is_empty() || listed.len() > MOST_OPTIONS {
        return Err(format!("{what}: `options` must hold 1 to {MOST_OPTIONS} options"));
    }
    let mut options: Vec<PickOption> = Vec::with_capacity(listed.len());
    for option in listed {
        let option = read_option(what, option)?;
        if options.iter().any(|listed| listed.id == option.id) {
            return Err(format!("{what}: the option `{}` is listed twice", option.id));
        }
        options.push(option);
    }
    if !multiple && options.iter().filter(|option| option.selected).count() > 1 {
        return Err(format!("{what}: only one option may be `selected` without `multiple = true`"));
    }
    Ok(Pick { options, multiple })
}

fn read_option(what: &str, option: &Json) -> Result<PickOption, String> {
    const FIELDS: [&str; 5] = ["id", "label", "detail", "section", "selected"];
    let fields = match option {
        Json::String(name) if name.is_empty() || name.len() > LONGEST_TEXT_BYTES => {
            return Err(format!("{what}: an option must be 1 to {LONGEST_TEXT_BYTES} bytes"));
        }
        Json::String(name) => return Ok(PickOption::plain(name.as_str())),
        Json::Object(fields) => fields,
        _ => return Err(format!("{what}: an option must be a string, or a table with an `id`")),
    };
    if let Some(unknown) = fields.keys().find(|key| !FIELDS.contains(&key.as_str())) {
        return Err(format!("{what}: `{unknown}` is not a field an option takes"));
    }
    let text = |name: &str| match fields.get(name) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) if !text.is_empty() && text.len() <= LONGEST_TEXT_BYTES => {
            Ok(Some(text.clone()))
        }
        Some(_) => Err(format!(
            "{what}: an option's `{name}` must be a string of 1 to {LONGEST_TEXT_BYTES} bytes"
        )),
    };
    let id = text("id")?.ok_or_else(|| format!("{what}: an option needs an `id`"))?;
    Ok(PickOption {
        label: text("label")?.unwrap_or_else(|| id.clone()),
        id,
        detail: text("detail")?.unwrap_or_default(),
        section: text("section")?.unwrap_or_default(),
        selected: read_flag(what, "selected", fields)?,
    })
}

fn read_flag(what: &str, name: &str, opts: &JsonMap) -> Result<bool, String> {
    match opts.get(name) {
        None | Some(Json::Null) => Ok(false),
        Some(Json::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("{what}: `{name}` must be true or false")),
    }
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
