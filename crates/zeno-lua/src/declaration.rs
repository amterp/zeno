//! What a pane type says about itself (`docs/pane-types.md`, sections 3 and 4).

use serde_json::Value as Json;
use zeno_core::pane_type::Content;
use zeno_core::plugin_action::ActionRunOn;

use crate::command::Param;
use crate::host::JsonMap;
use crate::pane_code::Emitted;

/// Everything about a type but its code, so that it can be read while the code is stopped, broken
/// or in another language.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub content: Content,
    /// Where a pane of the type opens when nobody names a machine. [`ActionRunOn::Pane`] is where
    /// the files it is made with are.
    pub run_on: ActionRunOn,
    /// What a pane of the type is made with.
    pub args: Vec<Param>,
    /// The data the type makes public and Zeno saves. A list is a [`Param::repeatable`] of what it
    /// holds, and a field that may be nil is not [`Param::required`].
    pub fields: Vec<Param>,
    pub methods: Vec<Method>,
    pub events: Vec<Event>,
    /// The chords the type takes, as a keymap writes them.
    pub keys: Vec<String>,
    /// Whether files dropped on the pane are for the type. Otherwise a shell gets their paths.
    pub takes_drops: bool,
}

/// What another pane can call.
#[derive(Clone, Debug, PartialEq)]
pub struct Method {
    pub name: String,
    pub args: Vec<Param>,
}

/// What another pane can wait for.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub name: String,
    pub fields: Vec<Param>,
}

/// The most that the value of one event, or the result of one call, may take as JSON.
pub const MESSAGE_MAX_BYTES: usize = 64 * 1024;

/// Refuses a `value` that cannot be an event's or a result. `what` names it.
pub fn check_message(what: &str, value: &Json) -> Result<(), String> {
    zeno_api::Value::try_from(value).map_err(|why| format!("{what} cannot be sent: {why}."))?;
    let size_bytes = value.to_string().len();
    if size_bytes <= MESSAGE_MAX_BYTES {
        return Ok(());
    }
    Err(format!(
        "{what} is {size_bytes} bytes as JSON, and the most is {MESSAGE_MAX_BYTES}. Send a file or \
         an id in its place, and let whoever wants the rest read it."
    ))
}

impl Declaration {
    /// A type that only picks what its panes hold.
    pub fn plain(content: Content) -> Declaration {
        Declaration {
            content,
            run_on: ActionRunOn::Pane,
            args: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            events: Vec::new(),
            keys: Vec::new(),
            takes_drops: false,
        }
    }

    pub fn field(&self, name: &str) -> Result<&Param, String> {
        self.fields.iter().find(|field| field.name == name).ok_or_else(|| {
            let known = self.fields.iter().map(|field| field.name.as_str()).collect::<Vec<_>>();
            if known.is_empty() {
                format!("the type declares no `{name}`: give it `fields = {{ {name} = ... }}`")
            } else {
                format!("the type declares no field `{name}`, only {}", known.join(", "))
            }
        })
    }

    /// The fields a pane starts with: those it saved that still fit, and a default for the rest.
    /// Also names those that did not fit or that the type no longer has.
    pub fn starting_fields(&self, saved: &JsonMap) -> (JsonMap, Vec<String>) {
        let mut fields = JsonMap::new();
        let mut dropped: Vec<_> =
            saved.keys().filter(|name| self.field(name).is_err()).cloned().collect();
        for field in &self.fields {
            let kept = saved.get(&field.name).and_then(|value| {
                field.fits(value).inspect_err(|_| dropped.push(field.name.clone())).ok()
            });
            if let Some(value) = kept.or_else(|| field.default.clone()) {
                fields.insert(field.name.clone(), value);
            }
        }
        (fields, dropped)
    }

    /// A field that has no value in `fields` and has to have one.
    pub fn missing(&self, fields: &JsonMap) -> Option<&str> {
        let missing = |field: &&Param| field.required && !fields.contains_key(&field.name);
        self.fields.iter().find(missing).map(|field| field.name.as_str())
    }

    /// The event `name` with `value`, as the type declares it.
    pub fn event(&self, name: &str, value: JsonMap) -> Result<Emitted, String> {
        let Some(event) = self.events.iter().find(|event| event.name == name) else {
            return Err(format!("the type declares no event `{name}`: add it to `events`"));
        };
        let value = fit_all(&event.fields, value)?;
        check_message(&format!("the event `{name}`"), &Json::Object(value.clone()))?;
        Ok(Emitted { name: name.to_string(), value })
    }
}

/// `given` as `params` declare it, with each default filled in. Unlike words from a command line,
/// a value has to be of its type already.
fn fit_all(params: &[Param], mut given: JsonMap) -> Result<JsonMap, String> {
    let mut fitting = JsonMap::new();
    for param in params {
        let value = given.remove(&param.name).filter(|value| !value.is_null());
        let value = value.map(|value| param.fits(&value)).transpose()?;
        match value.or_else(|| param.default.clone()) {
            Some(value) => drop(fitting.insert(param.name.clone(), value)),
            None if param.required => return Err(format!("`{}` is missing", param.name)),
            None => {}
        }
    }
    match given.keys().next() {
        Some(unknown) => Err(format!("`{unknown}` is not declared")),
        None => Ok(fitting),
    }
}
