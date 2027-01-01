//! What a plugin's action or CLI command takes, and reading a person's arguments against it
//! (`docs/contracts.md`, section 5.11).
//!
//! Arguments are read here, in the runtime, and not in the CLI: there is one parser, and a CLI
//! older than a plugin still runs the plugin's command.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use zeno_core::file_ref::{FileRef, normalized};
use zeno_core::pane_filter::PaneFilter;
use zeno_core::plugin_action::{ActionMenu, ActionRunOn};

use crate::duration;
use crate::host::{Clock, Json, JsonMap, PluginId};

/// A named action: `<plugin>.<name>`.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionSpec {
    pub id: String,
    pub plugin: PluginId,
    pub name: String,
    pub title: String,
    pub pane: PaneUse,
    pub args: Vec<Param>,
    /// Its handler asks the person with `ui.pick`, `ui.input` or `ui.confirm`, so only a person
    /// at a window runs it.
    pub interactive: bool,
    pub menus: Vec<ActionMenu>,
    pub when: Option<PaneFilter>,
    pub run_on: ActionRunOn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneUse {
    None,
    Optional,
    Required,
}

pub const CORE_CLI_COMMANDS: &[&str] = &[
    "action",
    "canvas",
    "completions",
    "config",
    "cp",
    "daemons",
    "docs",
    "events",
    "focus",
    "font",
    "forward",
    "harness",
    "help",
    "input",
    "lua",
    "msg",
    "open",
    "pane",
    "pkg",
    "plugin",
    "reload",
    "schedule",
    "sidebar",
    "tab",
    "telemetry",
    "theme",
    "ui",
    "upgrade",
    "window",
    "zoom",
];

/// A CLI subcommand a plugin declared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub name: String,
    pub plugin: PluginId,
    pub summary: String,
    pub flags: Vec<Param>,
    /// Positional, in order.
    pub args: Vec<Param>,
    pub subcommands: Vec<CommandSpec>,
    #[serde(default)]
    pub target: CommandTarget,
}

/// Whose daemon runs a command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandTarget {
    /// That of the pane its `--pane` names, or the one asked when it names none.
    #[default]
    Pane,
    /// That of the pane it is run in, whatever panes it names.
    Caller,
}

/// Where one command line runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunsOn {
    /// The daemon that was asked.
    Receiver,
    /// The daemon that runs the pane the caller sits in.
    CallersDaemon,
    /// The daemon that runs this pane, as it was typed.
    DaemonOf(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub kind: ParamType,
    /// The words an `enum` may be.
    pub values: Vec<String>,
    pub required: bool,
    pub default: Option<Json>,
    pub help: String,
    /// A flag that may be given more than once, handed to the handler as a list.
    #[serde(default)]
    pub repeatable: bool,
    /// The last positional argument, taking every word left and handed over as a list.
    #[serde(default)]
    pub variadic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParamPlace {
    ActionArg,
    CommandFlag,
    CommandArg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParamType {
    String,
    Int,
    Number,
    Bool,
    /// Given as `"10m"`, handed to the handler as milliseconds.
    Duration,
    /// Given as `HH:MM`, handed to the handler as the next time the clock reads that, in
    /// milliseconds since the Unix epoch.
    Time,
    Pane,
    Enum,
    /// A [`FileRef`], which names its machine. A pane type and an action take one.
    File,
}

const PARAM_TYPES: &str = "string, int, number, bool, duration, time, pane or enum";

impl ParamType {
    pub fn parse(word: &str) -> Option<ParamType> {
        Some(match word {
            "string" => ParamType::String,
            "int" => ParamType::Int,
            "number" => ParamType::Number,
            "bool" => ParamType::Bool,
            "duration" => ParamType::Duration,
            "time" => ParamType::Time,
            "pane" => ParamType::Pane,
            "enum" => ParamType::Enum,
            "file" => ParamType::File,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ParamType::String => "string",
            ParamType::Int => "int",
            ParamType::Number => "number",
            ParamType::Bool => "bool",
            ParamType::Duration => "duration",
            ParamType::Time => "time",
            ParamType::Pane => "pane",
            ParamType::Enum => "enum",
            ParamType::File => "file",
        }
    }
}

pub fn valid_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters.next().is_some_and(|first| first.is_ascii_lowercase())
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name.len() <= 32
}

fn refuse_unknown(fields: &JsonMap, known: &[&str], what: &str) -> Result<(), String> {
    match fields.keys().find(|key| !known.contains(&key.as_str())) {
        Some(unknown) => {
            Err(format!("{what} has `{unknown}`, and it takes only {}", known.join(", ")))
        }
        None => Ok(()),
    }
}

fn boolean(fields: &JsonMap, key: &str, what: &str) -> Result<bool, String> {
    match fields.get(key) {
        Some(Json::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("{what}: `{key}` must be true or false")),
        None => Ok(false),
    }
}

fn text(fields: &JsonMap, key: &str, what: &str) -> Result<String, String> {
    match fields.get(key) {
        Some(Json::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{what}: `{key}` must be a string")),
        None => Ok(String::new()),
    }
}

impl Param {
    fn parse(name: &str, spec: &Json, what: &str, place: ParamPlace) -> Result<Param, String> {
        let what = format!("{what}: `{name}`");
        if !valid_name(name) {
            return Err(format!(
                "{what} is not a name: lowercase letters, digits, `_` and `-`, starting with a letter"
            ));
        }
        let Json::Object(spec) = spec else {
            return Err(format!("{what} must be a table with a `type`"));
        };
        let mut known = vec!["name", "type", "values", "required", "default", "help"];
        let types = match place {
            ParamPlace::ActionArg => {
                "string, int, number, bool, duration, time, pane, enum or file"
            }
            ParamPlace::CommandFlag | ParamPlace::CommandArg => PARAM_TYPES,
        };
        match place {
            ParamPlace::ActionArg => {}
            ParamPlace::CommandFlag => known.push("repeatable"),
            ParamPlace::CommandArg => known.push("variadic"),
        }
        refuse_unknown(spec, &known, &what)?;
        let kind = match spec.get("type") {
            Some(Json::String(word)) => ParamType::parse(word)
                .filter(|kind| *kind != ParamType::File || place == ParamPlace::ActionArg)
                .ok_or_else(|| format!("{what} has type `{word}`, which is not {types}"))?,
            _ => return Err(format!("{what} needs a `type`: {types}")),
        };
        if kind == ParamType::File && spec.contains_key("default") {
            return Err(format!("{what}: a file has no `default`, since it names its machine"));
        }
        let values = match spec.get("values") {
            Some(Json::Array(values)) => values
                .iter()
                .map(|value| value.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("{what}: `values` must be a list of strings"))?,
            Some(_) => return Err(format!("{what}: `values` must be a list of strings")),
            None => Vec::new(),
        };
        if (kind == ParamType::Enum) == values.is_empty() {
            return Err(format!("{what}: an `enum` lists its `values`, and no other type does"));
        }
        let mut param = Param {
            name: name.to_string(),
            kind,
            values,
            required: boolean(spec, "required", &what)?,
            default: spec.get("default").cloned(),
            help: text(spec, "help", &what)?,
            repeatable: boolean(spec, "repeatable", &what)?,
            variadic: boolean(spec, "variadic", &what)?,
        };
        if param.takes_list() {
            param.default = match param.default {
                Some(Json::Object(empty)) if empty.is_empty() => Some(Json::Array(Vec::new())),
                Some(default) if !default.is_array() => {
                    return Err(format!("{what} takes a list, so its `default` must be one"));
                }
                default => default,
            };
        }
        Ok(param)
    }

    fn takes_list(&self) -> bool {
        self.repeatable || self.variadic
    }

    fn defaults_to_current_pane(&self) -> bool {
        self.kind == ParamType::Pane
            && match &self.default {
                Some(Json::Array(panes)) => panes.iter().any(|pane| pane == "current"),
                Some(pane) => pane == "current",
                None => false,
            }
    }

    /// Reads every value given, which for a parameter that takes no list is at most one.
    /// `None` when there is nothing to hand over.
    fn read_all(&self, given: &[&str], clock: &dyn Clock) -> Result<Option<Json>, String> {
        let Some(last) = given.last() else { return Ok(None) };
        if !self.takes_list() {
            return self.read(last, clock).map(Some);
        }
        given
            .iter()
            .map(|word| self.read(word, clock))
            .collect::<Result<Vec<_>, _>>()
            .map(|values| Some(Json::Array(values)))
    }

    fn placeholder(&self) -> String {
        format!("<{}>{}", self.name, if self.variadic { "..." } else { "" })
    }

    /// What a handler gets for one that was left out and has no default.
    fn left_out(&self) -> Option<Json> {
        self.takes_list().then(|| Json::Array(Vec::new()))
    }

    /// Reads one value as a person typed it.
    fn read(&self, given: &str, clock: &dyn Clock) -> Result<Json, String> {
        let wrong =
            |wanted: &str| format!("`{given}` is not {wanted}, which `{}` takes", self.name);
        match self.kind {
            ParamType::String | ParamType::Pane => Ok(Json::String(given.to_string())),
            ParamType::Int => {
                given.parse::<i64>().map(Json::from).map_err(|_| wrong("a whole number"))
            }
            ParamType::Number => given
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Json::Number)
                .ok_or_else(|| wrong("a number")),
            ParamType::Bool => match given {
                "true" => Ok(Json::Bool(true)),
                "false" => Ok(Json::Bool(false)),
                _ => Err(wrong("true or false")),
            },
            ParamType::Duration => duration::parse(given).map(|duration| {
                Json::from(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            }),
            ParamType::Time => {
                zeno_core::schedule::next_clock_time(given, clock.now_ms(), &|at_ms| {
                    clock.utc_offset_s(at_ms)
                })
                .map(Json::from)
                .ok_or_else(|| wrong("a clock time written HH:MM, as in 17:15"))
            }
            ParamType::Enum => {
                if self.values.iter().any(|allowed| allowed == given) {
                    Ok(Json::String(given.to_string()))
                } else {
                    Err(wrong(&format!("one of {}", self.values.join(", "))))
                }
            }
            ParamType::File => Err(wrong("a file, a table with its `daemon` and `path`")),
        }
    }

    /// Reads a value that arrived as JSON: a string is read as a person's typing, and anything
    /// else must already be the right type. Where a list is taken, one value is a list of it.
    fn read_json(&self, given: &Json, clock: &dyn Clock) -> Result<Json, String> {
        match given {
            Json::Array(items) if self.takes_list() => {
                items.iter().map(|item| self.read_one(item, clock)).collect()
            }
            Json::Array(items) => Err(format!(
                "`{}` takes one {}, and was given {}",
                self.name,
                self.kind.as_str(),
                items.len()
            )),
            // An empty Lua table says nothing of which of the two it is.
            Json::Object(empty) if self.takes_list() && empty.is_empty() => Ok(Json::from([(); 0])),
            one if self.takes_list() => Ok(Json::Array(vec![self.read_one(one, clock)?])),
            one => self.read_one(one, clock),
        }
    }

    fn read_one(&self, given: &Json, clock: &dyn Clock) -> Result<Json, String> {
        let right = match (self.kind, given) {
            (ParamType::File, _) => return self.fits_one(given),
            (_, Json::String(text)) => return self.read(text, clock),
            (ParamType::Int, Json::Number(number)) => number.is_i64() || number.is_u64(),
            (ParamType::Number | ParamType::Duration | ParamType::Time, Json::Number(_))
            | (ParamType::Bool, Json::Bool(_)) => true,
            _ => false,
        };
        if right {
            Ok(given.clone())
        } else {
            Err(format!("`{}` takes a {}, and was given {given}", self.name, self.kind.as_str()))
        }
    }
}

impl Param {
    /// `value` as this parameter keeps it, or why it cannot. Unlike what a person types, a value
    /// from code has to have the type already: `"9"` is no int.
    pub fn fits(&self, value: &Json) -> Result<Json, String> {
        if !self.takes_list() {
            return self.fits_one(value);
        }
        match value {
            Json::Array(items) => {
                items.iter().map(|item| self.fits_one(item)).collect::<Result<_, _>>()
            }
            // An empty Lua table says nothing of which of the two it is.
            Json::Object(empty) if empty.is_empty() => Ok(Json::Array(Vec::new())),
            other => Err(format!("`{}` takes a list, and was given {}", self.name, said(other))),
        }
    }

    fn fits_one(&self, value: &Json) -> Result<Json, String> {
        let fitting = match (self.kind, value) {
            (ParamType::String | ParamType::Pane, Json::String(_))
            | (ParamType::Number, Json::Number(_))
            | (ParamType::Bool, Json::Bool(_)) => Some(value.clone()),
            (ParamType::Int, Json::Number(number)) => whole(number).map(Json::from),
            (ParamType::Duration | ParamType::Time, Json::Number(number)) => {
                whole(number).filter(|ms| *ms >= 0).map(Json::from)
            }
            (ParamType::Enum, Json::String(word)) => {
                self.values.contains(word).then(|| value.clone())
            }
            (ParamType::File, Json::Object(_)) => FileRef::deserialize(value)
                .ok()
                .filter(|file| !file.daemon.is_empty() && file.path.starts_with('/'))
                .map(|file| FileRef { path: normalized(&file.path), ..file })
                .and_then(|file| serde_json::to_value(file).ok()),
            _ => None,
        };
        fitting.ok_or_else(|| {
            let wanted = match self.kind {
                ParamType::String => "a string".to_string(),
                ParamType::Int => "a whole number".to_string(),
                ParamType::Number => "a number".to_string(),
                ParamType::Bool => "true or false".to_string(),
                ParamType::Duration => "a length of time in milliseconds".to_string(),
                ParamType::Time => "a time in milliseconds since 1970".to_string(),
                ParamType::Pane => "a pane's id".to_string(),
                ParamType::Enum => format!("one of {}", self.values.join(", ")),
                ParamType::File => {
                    "a file, a table with its `daemon` and an absolute `path`".to_string()
                }
            };
            format!("`{}` takes {wanted}, and was given {}", self.name, said(value))
        })
    }
}

/// A number with nothing after the point, which `4 / 2` gives as a float.
fn whole(number: &serde_json::Number) -> Option<i64> {
    /// Past this a float no longer holds every whole number.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    number.as_i64().or_else(|| {
        let float = number.as_f64().filter(|float| float.fract() == 0.0 && float.abs() <= EXACT)?;
        #[expect(clippy::cast_possible_truncation, reason = "whole and in range")]
        Some(float as i64)
    })
}

/// A value as an error names it. The text of a string is left out, since errors are logged.
fn said(value: &Json) -> String {
    match value {
        Json::Null => "nothing".to_string(),
        Json::Bool(_) | Json::Number(_) => value.to_string(),
        Json::String(_) => "a string".to_string(),
        Json::Array(_) => "a list".to_string(),
        Json::Object(_) => "a table".to_string(),
    }
}

fn named_params(
    spec: &JsonMap,
    key: &str,
    what: &str,
    place: ParamPlace,
) -> Result<Vec<Param>, String> {
    match spec.get(key) {
        Some(Json::Object(params)) => {
            params.iter().map(|(name, spec)| Param::parse(name, spec, what, place)).collect()
        }
        Some(_) => Err(format!("{what}: `{key}` must be a table of named parameters")),
        None => Ok(Vec::new()),
    }
}

impl ActionSpec {
    pub(crate) fn parse(plugin: &PluginId, name: &str, spec: &Json) -> Result<ActionSpec, String> {
        let what = format!("zeno.action(\"{name}\")");
        if !valid_name(name) {
            return Err(format!("{what}: `{name}` is not a name an action can have"));
        }
        let Json::Object(spec) = spec else {
            return Err(format!("{what}: the spec must be a table"));
        };
        refuse_unknown(
            spec,
            &["title", "args", "pane", "interactive", "menus", "when", "run_on"],
            &what,
        )?;
        let pane = match spec.get("pane").and_then(Json::as_str) {
            None if !spec.contains_key("pane") => PaneUse::None,
            Some("none") => PaneUse::None,
            Some("optional") => PaneUse::Optional,
            Some("required") => PaneUse::Required,
            _ => {
                return Err(format!(
                    "{what}: `pane` must be \"none\", \"optional\" or \"required\""
                ));
            }
        };
        let interactive = match spec.get("interactive") {
            None => false,
            Some(Json::Bool(interactive)) => *interactive,
            Some(_) => return Err(format!("{what}: `interactive` must be true or false")),
        };
        let menus = match spec.get("menus") {
            None => vec![ActionMenu::Omni],
            Some(list) => strings(list, "`menus`", &what)?
                .into_iter()
                .map(|name| {
                    ActionMenu::parse(name)
                        .ok_or_else(|| format!("{what}: unknown menu `{name}` in `menus`"))
                })
                .collect::<Result<_, _>>()?,
        };
        let run_on = match spec.get("run_on") {
            None => ActionRunOn::Pane,
            Some(value) => value
                .as_str()
                .and_then(ActionRunOn::parse)
                .ok_or_else(|| format!("{what}: `run_on` must be \"pane\" or \"workstation\""))?,
        };
        let when = spec
            .get("when")
            .map(|given| PaneFilter::parse(&format!("{what}: `when`"), given))
            .transpose()?;
        Ok(ActionSpec {
            id: format!("{plugin}.{name}"),
            plugin: plugin.clone(),
            name: name.to_string(),
            title: text(spec, "title", &what)?,
            pane,
            args: named_params(spec, "args", &what, ParamPlace::ActionArg)?,
            interactive,
            menus,
            when,
            run_on,
        })
    }

    /// The `ctx.args` a handler gets from what a caller gave.
    pub(crate) fn read_args(&self, given: &JsonMap, clock: &dyn Clock) -> Result<JsonMap, String> {
        read_params(&self.id, &self.args, given, clock)
    }
}

/// What `name`, an action or a type that takes `params`, is handed of what a caller gave by name.
pub fn read_params(
    name: &str,
    params: &[Param],
    given: &JsonMap,
    clock: &dyn Clock,
) -> Result<JsonMap, String> {
    if let Some(unknown) = given.keys().find(|key| !params.iter().any(|param| param.name == **key))
    {
        let known: Vec<_> = params.iter().map(|param| format!("`{}`", param.name)).collect();
        let takes = match known.as_slice() {
            [] => "it takes none".to_string(),
            _ => format!("it takes {}", known.join(", ")),
        };
        return Err(format!("`{name}` takes no argument `{unknown}`: {takes}"));
    }
    let mut read = JsonMap::new();
    for param in params {
        match (given.get(&param.name), &param.default) {
            (Some(value), _) => {
                read.insert(param.name.clone(), param.read_json(value, clock)?);
            }
            (None, Some(default)) => {
                read.insert(param.name.clone(), default.clone());
            }
            (None, None) if param.required => {
                return Err(format!("`{name}` needs `{}`", param.name));
            }
            (None, None) => {
                read.extend(param.left_out().map(|value| (param.name.clone(), value)));
            }
        }
    }
    Ok(read)
}

fn strings<'a>(value: &'a Json, key: &str, what: &str) -> Result<Vec<&'a str>, String> {
    let list = match value {
        Json::Object(fields) if fields.is_empty() => return Ok(Vec::new()),
        Json::Array(values) => values.iter().map(Json::as_str).collect::<Option<Vec<_>>>(),
        _ => None,
    };
    list.ok_or_else(|| format!("{what}: {key} must be a list of strings"))
}

impl CommandSpec {
    pub(crate) fn parse(plugin: &PluginId, name: &str, spec: &Json) -> Result<CommandSpec, String> {
        Self::parse_under(plugin, name, spec, CommandTarget::default())
    }

    fn parse_under(
        plugin: &PluginId,
        name: &str,
        spec: &Json,
        inherited: CommandTarget,
    ) -> Result<CommandSpec, String> {
        let what = format!("zeno.command(\"{name}\")");
        if !valid_name(name) {
            return Err(format!("{what}: `{name}` is not a name a command can have"));
        }
        let Json::Object(fields) = spec else {
            return Err(format!("{what}: the spec must be a table"));
        };
        refuse_unknown(fields, &["summary", "flags", "args", "subcommands", "target"], &what)?;
        let flags = named_params(fields, "flags", &what, ParamPlace::CommandFlag)?;
        if let Some(taken) =
            flags.iter().find(|flag| ["json", "help"].contains(&flag.name.as_str()))
        {
            return Err(format!("{what}: every command already has `--{}`", taken.name));
        }
        let declared = match fields.get("target") {
            None => None,
            Some(Json::String(word)) if word == "pane" => Some(CommandTarget::Pane),
            Some(Json::String(word)) if word == "caller" => Some(CommandTarget::Caller),
            Some(_) => return Err(format!("{what}: `target` must be \"pane\" or \"caller\"")),
        };
        let many_panes = flags
            .iter()
            .any(|flag| flag.name == "pane" && flag.kind == ParamType::Pane && flag.repeatable);
        if many_panes && declared == Some(CommandTarget::Pane) {
            return Err(format!(
                "{what}: `target` is \"pane\", and a `repeatable` `--pane` names no single one"
            ));
        }
        let inherited = declared.unwrap_or(inherited);
        let target = if many_panes { CommandTarget::Caller } else { inherited };
        let args = match fields.get("args") {
            Some(Json::Array(args)) => args
                .iter()
                .map(|arg| match arg.get("name").and_then(Json::as_str) {
                    Some(name) => Param::parse(name, arg, &what, ParamPlace::CommandArg),
                    None => Err(format!("{what}: each of `args` needs a `name`")),
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(Json::Object(empty)) if empty.is_empty() => Vec::new(),
            Some(_) => {
                return Err(format!("{what}: `args` must be a list, in the order they are given"));
            }
            None => Vec::new(),
        };
        if let Some((_, before_last)) = args.split_last()
            && let Some(early) = before_last.iter().find(|arg| arg.variadic)
        {
            return Err(format!(
                "{what}: `{}` is `variadic`, which only the last of `args` may be",
                early.name
            ));
        }
        let subcommands = match fields.get("subcommands") {
            Some(Json::Object(subcommands)) => subcommands
                .iter()
                .map(|(name, spec)| CommandSpec::parse_under(plugin, name, spec, inherited))
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(format!("{what}: `subcommands` must be a table")),
            None => Vec::new(),
        };
        Ok(CommandSpec {
            name: name.to_string(),
            plugin: plugin.clone(),
            summary: text(fields, "summary", &what)?,
            flags,
            args,
            subcommands,
            target,
        })
    }

    /// Which daemon runs this command line, read before converting any other value.
    pub fn runs_on(&self, words: &[String], current_pane: Option<&str>) -> Result<RunsOn, String> {
        let raw = self.read_words(words)?;
        if raw.help {
            return Ok(RunsOn::Receiver);
        }
        if raw.command.target == CommandTarget::Caller {
            return Ok(RunsOn::CallersDaemon);
        }
        let Some(flag) = raw.command.pane_flag() else { return Ok(RunsOn::Receiver) };
        let typed = raw.flags.get(flag.name.as_str()).and_then(|given| given.last()).copied();
        let pane = if flag.defaults_to_current_pane() {
            typed.or(current_pane)
        } else {
            typed.or_else(|| flag.default.as_ref()?.as_str())
        };
        Ok(pane.map_or(RunsOn::Receiver, |pane| RunsOn::DaemonOf(pane.to_owned())))
    }

    fn pane_flag(&self) -> Option<&Param> {
        self.flags.iter().find(|flag| flag.name == "pane" && flag.kind == ParamType::Pane)
    }

    pub(crate) fn accepts_pane(&self, words: &[String]) -> bool {
        self.read_words(words).is_ok_and(|raw| {
            !raw.help
                && raw.command.target == CommandTarget::Pane
                && raw.command.pane_flag().is_some()
        })
    }

    pub fn json_requested(&self, words: &[String]) -> bool {
        self.read_words(words).is_ok_and(|raw| raw.json)
    }

    /// The flags `words` gives, by their declared names and without their values. None when the
    /// words do not read as this command.
    pub fn flags_named<'a>(&'a self, words: &'a [String]) -> Option<Vec<&'a str>> {
        let raw = self.read_words(words).ok()?;
        let declared = raw.command.flags.iter().map(|flag| flag.name.as_str());
        let mut named: Vec<&str> = declared.filter(|name| raw.flags.contains_key(name)).collect();
        if raw.json {
            named.push("json");
        }
        Some(named)
    }

    pub fn command_help(&self, words: &[String]) -> Result<Option<String>, String> {
        let raw = self.read_words(words)?;
        Ok(raw.help.then(|| raw.command.help(&self.usage(&raw.path))))
    }

    fn usage(&self, path: &[&str]) -> String {
        let mut called = vec!["zeno", &self.name];
        called.extend_from_slice(path);
        called.join(" ")
    }

    fn read_words<'a>(&'a self, words: &'a [String]) -> Result<Words<'a>, String> {
        let mut command = self;
        let mut path = Vec::new();
        let mut words = words.iter().peekable();
        while let Some(subcommand) =
            words.peek().and_then(|word| command.subcommands.iter().find(|sub| sub.name == **word))
        {
            command = subcommand;
            path.push(subcommand.name.as_str());
            words.next();
        }
        let mut raw = Words {
            command,
            path,
            flags: BTreeMap::new(),
            positional: Vec::new(),
            before_dashes: None,
            json: false,
            help: false,
        };
        let mut only_positional = false;
        while let Some(word) = words.next() {
            if word == "-h" && !only_positional {
                raw.help = true;
                break;
            }
            let Some(flag) = word.strip_prefix("--").filter(|_| !only_positional) else {
                raw.positional.push(word.as_str());
                continue;
            };
            if flag.is_empty() {
                only_positional = true;
                raw.before_dashes = Some(raw.positional.len());
                continue;
            }
            let (name, attached) =
                flag.split_once('=').map_or((flag, None), |(name, value)| (name, Some(value)));
            match name {
                "help" if attached.is_none() => {
                    raw.help = true;
                    break;
                }
                "json" if attached.is_none() => {
                    raw.json = true;
                    continue;
                }
                _ => {}
            }
            let Some(param) = command.flags.iter().find(|param| param.name == name) else {
                let usage = self.usage(&raw.path);
                return Err(format!("`{usage}` has no flag `--{name}`. Try `{usage} --help`"));
            };
            let value = match (attached, param.kind) {
                (Some(value), _) => value,
                (None, ParamType::Bool) => "true",
                (None, _) => words.next().ok_or_else(|| format!("`--{name}` needs a value"))?,
            };
            raw.flags.entry(name).or_default().push(value);
        }
        Ok(raw)
    }

    /// Reads what followed the command's name on the command line.
    pub(crate) fn read(
        &self,
        words: &[String],
        current_pane: Option<&str>,
        clock: &dyn Clock,
    ) -> Result<Parsed, String> {
        let raw = self.read_words(words)?;
        let Words { command, path, positional, before_dashes, json, flags: given, help } = raw;
        let usage = || self.usage(&path);
        if help {
            return Ok(Parsed::Help(command.help(&usage())));
        }
        let mut flags = JsonMap::new();
        for param in &command.flags {
            if let Some(given) = given.get(param.name.as_str())
                && let Some(value) = param.read_all(given, clock)?
            {
                flags.insert(param.name.clone(), value);
            }
        }
        command.fill_flags(&mut flags, current_pane, &usage())?;

        let variadic = command.args.last().is_some_and(|last| last.variadic);
        let (single, rest) = if variadic {
            let before = before_dashes.unwrap_or(positional.len());
            positional.split_at(before.min(command.args.len() - 1))
        } else {
            (positional.as_slice(), [].as_slice())
        };
        if single.len() > command.args.len() {
            return Err(format!(
                "`{}` takes {} argument(s), and was given {}. Try `{} --help`",
                usage(),
                command.args.len(),
                single.len(),
                usage()
            ));
        }
        let mut args = JsonMap::new();
        for (index, param) in command.args.iter().enumerate() {
            let given =
                if param.variadic { rest } else { single.get(index..=index).unwrap_or_default() };
            let value = match param.read_all(given, clock)?.or_else(|| param.default.clone()) {
                None if param.required => {
                    return Err(format!("`{}` needs {}", usage(), param.placeholder()));
                }
                None => param.left_out(),
                value => value,
            };
            if let Some(value) = value {
                args.insert(param.name.clone(), value);
            }
        }
        Ok(Parsed::Run { path: path.join(" "), flags, args, json })
    }

    /// Gives each flag that was not passed its default, or says that it is needed.
    fn fill_flags(
        &self,
        flags: &mut JsonMap,
        current_pane: Option<&str>,
        usage: &str,
    ) -> Result<(), String> {
        for param in &self.flags {
            if flags.contains_key(&param.name) {
                continue;
            }
            match &param.default {
                Some(default) if param.defaults_to_current_pane() => {
                    let Some(pane) = current_pane else {
                        return Err(format!(
                            "`{usage}` acts on the pane it is run in, and this is not one. Pass `--{}`",
                            param.name
                        ));
                    };
                    let pane = Json::String(pane.to_string());
                    let value = match default {
                        Json::Array(panes) => panes
                            .iter()
                            .map(|named| if named == "current" { &pane } else { named })
                            .cloned()
                            .collect(),
                        _ => pane,
                    };
                    flags.insert(param.name.clone(), value);
                }
                Some(default) => {
                    flags.insert(param.name.clone(), default.clone());
                }
                None if param.required => {
                    return Err(format!("`{usage}` needs `--{}`", param.name));
                }
                None => {
                    if let Some(empty) = param.left_out() {
                        flags.insert(param.name.clone(), empty);
                    }
                }
            }
        }
        Ok(())
    }

    fn help(&self, usage: &str) -> String {
        let mut lines = Vec::new();
        let mut first = usage.to_string();
        if !self.flags.is_empty() {
            first.push_str(" [flags]");
        }
        for arg in &self.args {
            let (open, close) = if arg.required { ('<', '>') } else { ('[', ']') };
            let rest = if arg.variadic { "..." } else { "" };
            let _ = write!(first, " {open}{}{close}{rest}", arg.name);
        }
        lines.push(first);
        if !self.summary.is_empty() {
            lines.push(String::new());
            lines.push(self.summary.clone());
        }
        let describe = |param: &Param, shown: String| {
            let mut line = format!("  {shown}  {}", param.kind.as_str());
            if !param.values.is_empty() {
                let _ = write!(line, " ({})", param.values.join(", "));
            }
            if param.repeatable {
                line.push_str(" [repeatable]");
            }
            if param.required {
                line.push_str(", required");
            }
            if !param.help.is_empty() {
                let _ = write!(line, ": {}", param.help);
            }
            line
        };
        if !self.args.is_empty() {
            lines.push(String::new());
            lines.push("Arguments:".to_string());
            lines.extend(self.args.iter().map(|arg| describe(arg, arg.placeholder())));
        }
        lines.push(String::new());
        lines.push("Flags:".to_string());
        lines.extend(self.flags.iter().map(|flag| describe(flag, format!("--{}", flag.name))));
        lines.push("  --json  bool: answer as JSON".to_string());
        lines.push("  -h, --help  print this help".to_string());
        if !self.subcommands.is_empty() {
            lines.push(String::new());
            lines.push("Subcommands:".to_string());
            lines.extend(
                self.subcommands
                    .iter()
                    .map(|sub| format!("  {}  {}", sub.name, sub.summary).trim_end().to_string()),
            );
        }
        lines.join("\n") + "\n"
    }
}

struct Words<'a> {
    command: &'a CommandSpec,
    path: Vec<&'a str>,
    flags: BTreeMap<&'a str, Vec<&'a str>>,
    positional: Vec<&'a str>,
    /// How many of `positional` came before `--`, when there was one.
    before_dashes: Option<usize>,
    json: bool,
    help: bool,
}

/// What a command line came to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Parsed {
    Run { path: String, flags: JsonMap, args: JsonMap, json: bool },
    Help(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::FakeClock;
    use serde_json::json;
    use zeno_core::AgentState;
    use zeno_core::pane_filter::PaneTest;
    use zeno_core::pane_type::Content;

    fn plugin() -> PluginId {
        PluginId::new("wake").unwrap()
    }

    fn takes(kind: ParamType) -> Param {
        Param {
            name: "it".into(),
            kind,
            values: Vec::new(),
            required: false,
            default: None,
            help: String::new(),
            repeatable: false,
            variadic: false,
        }
    }

    #[test]
    fn a_value_from_code_has_the_type_already() {
        let kept = |kind, value: Json| takes(kind).fits(&value);
        assert_eq!(kept(ParamType::Int, json!(9)), Ok(json!(9)));
        assert_eq!(kept(ParamType::Int, json!(9.0)), Ok(json!(9)), "what `18 / 2` gives");
        assert_eq!(
            kept(ParamType::Int, json!("9")).unwrap_err(),
            "`it` takes a whole number, and was given a string"
        );
        assert!(kept(ParamType::Int, json!(9.5)).is_err());
        assert!(kept(ParamType::Duration, json!(-1)).is_err());
        assert!(kept(ParamType::Bool, json!("true")).is_err());
        let mode = Param { values: vec!["once".into()], ..takes(ParamType::Enum) };
        assert!(mode.fits(&json!("once")).is_ok());
        assert!(mode.fits(&json!("daily")).unwrap_err().contains("one of once"));
        let list = Param { repeatable: true, ..takes(ParamType::Int) };
        assert_eq!(list.fits(&json!([1, 2.0])), Ok(json!([1, 2])));
        assert_eq!(list.fits(&json!({})), Ok(json!([])));
        assert!(list.fits(&json!([1, "2"])).is_err());
        assert!(list.fits(&json!(1)).unwrap_err().contains("takes a list"));
    }

    #[test]
    fn a_file_names_its_machine_and_is_never_typed_text() {
        let file = takes(ParamType::File);
        let log = json!({ "daemon": "d1", "machine": "mac", "path": "/log", "size_bytes": 3 });
        assert_eq!(file.fits(&log), Ok(log.clone()));
        assert_eq!(file.read_json(&log, &FakeClock::new()), Ok(log));
        let with_more = json!({ "daemon": "d1", "path": "/log", "name": "log" });
        let kept = json!({ "daemon": "d1", "machine": "", "path": "/log" });
        assert_eq!(file.fits(&with_more), Ok(kept), "an entry of a list has more to it");
        for wrong in
            [json!("/log"), json!({ "path": "/log" }), json!({ "daemon": "d1", "path": "log" })]
        {
            assert!(file.fits(&wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn an_action_takes_a_file_and_a_command_does_not() {
        let show = |file| {
            let spec = json!({ "title": "Show", "args": { "file": file } });
            ActionSpec::parse(&plugin(), "show", &spec)
        };
        let log = json!({ "daemon": "d1", "machine": "mac", "path": "/log" });
        let given = json!({ "file": log }).as_object().unwrap().clone();
        let action = show(json!({ "type": "file" })).unwrap();
        assert_eq!(action.read_args(&given, &FakeClock::new()), Ok(given));
        assert!(
            show(json!({ "type": "file", "default": "/log" })).unwrap_err().contains("default")
        );
        let spec = json!({ "summary": "Show", "flags": { "file": { "type": "file" } } });
        assert!(CommandSpec::parse(&plugin(), "show", &spec).unwrap_err().contains("`file`"));
    }

    fn wake() -> CommandSpec {
        CommandSpec::parse(
            &plugin(),
            "wake",
            &json!({
                "summary": "Wake a pane's agent later",
                "flags": {
                    "in": { "type": "duration", "help": "How long from now" },
                    "at": { "type": "time" },
                    "prompt": { "type": "string", "required": true },
                    "pane": { "type": "pane", "default": "current" },
                    "loud": { "type": "bool" },
                    "mode": { "type": "enum", "values": ["once", "daily"], "default": "once" },
                },
                "subcommands": {
                    "list": { "summary": "List pending wakes" },
                    "cancel": { "args": [ { "name": "id", "type": "int", "required": true } ] },
                },
            }),
        )
        .unwrap()
    }

    fn read(words: &[&str]) -> Result<Parsed, String> {
        let words: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
        wake().read(&words, Some("p1"), &FakeClock::new())
    }

    #[test]
    fn flags_are_read_as_their_types_with_defaults_filled_in() {
        let Parsed::Run { path, flags, args, json } =
            read(&["--in", "10m", "--prompt=carry on", "--loud", "--json"]).unwrap()
        else {
            panic!("help was printed");
        };
        assert_eq!(path, "");
        assert!(json);
        assert!(args.is_empty());
        assert_eq!(
            Json::Object(flags),
            json!({ "in": 600_000, "prompt": "carry on", "loud": true, "pane": "p1", "mode": "once" })
        );
    }

    #[test]
    fn flags_are_named_without_what_they_were_given() {
        let named = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
            wake().flags_named(&words).map(|names| names.join(" "))
        };
        let given = named(&["--prompt=carry on", "--in", "10m", "--in", "5m", "--json"]);
        assert_eq!(given.as_deref(), Some("in prompt json"));
        assert_eq!(named(&["cancel", "7", "--", "--prompt"]).as_deref(), Some(""));
        assert_eq!(named(&["--prompt", "x", "--secret=abc"]), None);
    }

    #[test]
    fn a_subcommand_takes_its_own_arguments() {
        assert_eq!(
            read(&["cancel", "7"]),
            Ok(Parsed::Run {
                path: "cancel".into(),
                flags: JsonMap::new(),
                args: json!({ "id": 7 }).as_object().unwrap().clone(),
                json: false,
            })
        );
    }

    #[test]
    fn each_wrong_command_line_says_what_is_wrong() {
        assert!(read(&[]).unwrap_err().contains("needs `--prompt`"));
        assert!(
            read(&["--prompt", "x", "--when", "now"]).unwrap_err().contains("no flag `--when`")
        );
        assert!(read(&["--prompt"]).unwrap_err().contains("needs a value"));
        assert!(read(&["--prompt", "x", "--in", "10"]).unwrap_err().contains("not a duration"));
        assert!(
            read(&["--prompt", "x", "--mode", "hourly"])
                .unwrap_err()
                .contains("one of once, daily")
        );
        assert!(read(&["--prompt", "x", "extra"]).unwrap_err().contains("takes 0 argument(s)"));
        assert!(read(&["cancel"]).unwrap_err().contains("needs <id>"));
        assert!(read(&["cancel", "seven"]).unwrap_err().contains("not a whole number"));
    }

    #[test]
    fn a_command_for_the_current_pane_says_so_outside_one() {
        let words = vec!["--prompt".to_string(), "x".to_string()];
        let refused = wake().read(&words, None, &FakeClock::new()).unwrap_err();
        assert!(refused.contains("Pass `--pane`"), "{refused}");
    }

    #[test]
    fn help_lists_what_the_command_takes() {
        let Parsed::Help(help) = read(&["--help"]).unwrap() else { panic!("the command ran") };
        assert!(help.starts_with("zeno wake [flags]\n"), "{help}");
        assert!(help.contains("--in  duration: How long from now"), "{help}");
        assert!(help.contains("--prompt  string, required"), "{help}");
        assert!(help.contains("  list  List pending wakes"), "{help}");
        let Parsed::Help(help) = read(&["cancel", "--help"]).unwrap() else {
            panic!("the command ran")
        };
        assert!(help.starts_with("zeno wake cancel <id>\n"), "{help}");
    }

    /// `-h` is help wherever `--help` is, before anything the command needs is checked: `zeno
    /// wake -h` refused for want of `--prompt`.
    #[test]
    fn a_short_h_is_help_before_what_the_command_needs() {
        let Parsed::Help(help) = read(&["-h"]).unwrap() else { panic!("the command ran") };
        assert!(help.starts_with("zeno wake [flags]\n"), "{help}");
        assert!(help.contains("  -h, --help  print this help"), "{help}");
        let Parsed::Help(help) = read(&["cancel", "-h"]).unwrap() else {
            panic!("the command ran")
        };
        assert!(help.starts_with("zeno wake cancel <id>\n"), "{help}");
        let Parsed::Run { flags, .. } = read(&["--prompt", "-h"]).unwrap() else {
            panic!("a flag's value was read as help")
        };
        assert_eq!(flags["prompt"], json!("-h"));
        // After `--` it is the argument, which here is no number, rather than help.
        assert!(read(&["cancel", "--", "-h"]).is_err());
    }

    #[test]
    fn a_wrong_spec_is_refused_when_it_is_registered() {
        let refusal = |spec: Json| CommandSpec::parse(&plugin(), "wake", &spec).unwrap_err();
        assert!(
            refusal(json!({ "flags": { "x": { "type": "colour" } } })).contains("type `colour`")
        );
        assert!(
            refusal(json!({ "flags": { "json": { "type": "bool" } } }))
                .contains("already has `--json`")
        );
        assert!(refusal(json!({ "colour": "red" })).contains("has `colour`"));
        assert!(refusal(json!({ "args": { "id": { "type": "int" } } })).contains("must be a list"));
        assert!(CommandSpec::parse(&plugin(), "Wake Up", &json!({})).is_err());
    }

    fn gather(spec: &Json, words: &[&str]) -> Result<(Json, Json), String> {
        let words: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
        match CommandSpec::parse(&plugin(), "gather", spec)?.read(
            &words,
            Some("p1"),
            &FakeClock::new(),
        )? {
            Parsed::Run { flags, args, .. } => Ok((Json::Object(flags), Json::Object(args))),
            Parsed::Help(help) => panic!("help was printed: {help}"),
        }
    }

    #[test]
    fn a_repeatable_flag_is_a_list_in_the_order_given() {
        let spec = json!({ "flags": {
            "pane": { "type": "pane", "repeatable": true },
            "in": { "type": "duration", "repeatable": true },
            "loud": { "type": "bool", "repeatable": true },
            "once": { "type": "string" },
        } });
        let (flags, _) = gather(
            &spec,
            &[
                "--pane",
                "otter",
                "--in=1s",
                "--pane=heron",
                "--in",
                "2s",
                "--loud",
                "--loud",
                "--once",
                "a",
                "--once",
                "b",
            ],
        )
        .unwrap();
        assert_eq!(
            flags,
            json!({ "pane": ["otter", "heron"], "in": [1000, 2000], "loud": [true, true], "once": "b" })
        );
        assert_eq!(gather(&spec, &[]).unwrap().0, json!({ "pane": [], "in": [], "loud": [] }));
        assert!(gather(&spec, &["--in", "1s", "--in", "soon"]).is_err());
    }

    #[test]
    fn a_repeatable_flag_left_out_takes_its_default_or_is_asked_for() {
        let flag = |flag: Json| json!({ "flags": { "pane": flag } });
        let current =
            flag(json!({ "type": "pane", "repeatable": true, "default": ["current", "otter"] }));
        assert_eq!(gather(&current, &[]).unwrap().0, json!({ "pane": ["p1", "otter"] }));
        let listed = flag(json!({ "type": "pane", "repeatable": true, "default": ["otter"] }));
        assert_eq!(gather(&listed, &[]).unwrap().0, json!({ "pane": ["otter"] }));
        assert_eq!(gather(&listed, &["--pane", "x"]).unwrap().0, json!({ "pane": ["x"] }));
        let empty = flag(json!({ "type": "pane", "repeatable": true, "default": {} }));
        assert_eq!(gather(&empty, &[]).unwrap().0, json!({ "pane": [] }), "Lua's empty table");
        let required = flag(json!({ "type": "pane", "repeatable": true, "required": true }));
        assert!(gather(&required, &[]).unwrap_err().contains("needs `--pane`"));
        for word in ["otter", "current"] {
            let single = flag(json!({ "type": "pane", "repeatable": true, "default": word }));
            assert!(gather(&single, &[]).unwrap_err().contains("`default` must be one"));
        }
    }

    #[test]
    fn a_variadic_argument_takes_every_word_left() {
        let spec = json!({
            "flags": { "loud": { "type": "bool" } },
            "args": [
                { "name": "id", "type": "int" },
                { "name": "argv", "type": "string", "variadic": true },
            ],
        });
        assert_eq!(
            gather(&spec, &["7", "make", "--loud", "deploy"]).unwrap(),
            (json!({ "loud": true }), json!({ "id": 7, "argv": ["make", "deploy"] }))
        );
        assert_eq!(
            gather(&spec, &["7", "--", "make", "--loud", "-h", "--json", "--", "--help"]).unwrap(),
            (
                json!({}),
                json!({ "id": 7, "argv": ["make", "--loud", "-h", "--json", "--", "--help"] })
            ),
            "words after `--` are the inner command's, its flags included"
        );
        assert_eq!(
            gather(&spec, &["--", "make", "deploy"]).unwrap().1,
            json!({ "argv": ["make", "deploy"] }),
            "words after `--` never fill an earlier argument"
        );
        assert_eq!(
            gather(&spec, &["7", "make", "--", "-j4"]).unwrap().1,
            json!({ "id": 7, "argv": ["make", "-j4"] })
        );
        assert_eq!(gather(&spec, &["7"]).unwrap().1, json!({ "id": 7, "argv": [] }));
        assert_eq!(gather(&spec, &[]).unwrap().1, json!({ "argv": [] }));

        let required = json!({ "args": [
            { "name": "ids", "type": "int", "variadic": true, "required": true },
        ] });
        assert_eq!(gather(&required, &["3", "4"]).unwrap().1, json!({ "ids": [3, 4] }));
        assert!(gather(&required, &["3", "four"]).unwrap_err().contains("not a whole number"));
        assert!(gather(&required, &[]).unwrap_err().contains("needs <ids>..."));
    }

    #[test]
    fn list_parameters_are_refused_where_they_cannot_work() {
        let refusal = |spec: Json| CommandSpec::parse(&plugin(), "gather", &spec).unwrap_err();
        let early = refusal(json!({ "args": [
            { "name": "argv", "type": "string", "variadic": true },
            { "name": "id", "type": "int" },
        ] }));
        assert!(early.contains("`argv` is `variadic`, which only the last"), "{early}");
        assert!(
            refusal(json!({ "args": [ { "name": "id", "type": "int", "repeatable": true } ] }))
                .contains("has `repeatable`")
        );
        assert!(
            refusal(json!({ "flags": { "id": { "type": "int", "variadic": true } } }))
                .contains("has `variadic`")
        );
        assert!(
            refusal(json!({ "flags": { "id": { "type": "int", "repeatable": "yes" } } }))
                .contains("`repeatable` must be true or false")
        );
        for field in ["repeatable", "variadic"] {
            let spec = json!({ "title": "Pick", "args": { "id": { "type": "int", field: true } } });
            let refused = ActionSpec::parse(&plugin(), "pick", &spec).unwrap_err();
            assert!(refused.contains(&format!("has `{field}`")), "{refused}");
        }
    }

    #[test]
    fn a_command_runs_beside_its_one_pane_unless_it_targets_its_caller() {
        let runs_on = |spec: &Json, words: &[&str]| {
            let words: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
            let spec = CommandSpec::parse(&plugin(), "gather", spec).unwrap();
            let runs_on = spec.runs_on(&words, Some("p1")).unwrap();
            let carried = matches!(runs_on, RunsOn::DaemonOf(_));
            assert!(!carried || spec.accepts_pane(&words), "carried to a pane it refuses");
            assert!(runs_on != RunsOn::CallersDaemon || !spec.accepts_pane(&words));
            runs_on
        };
        let pane = json!({ "type": "pane", "default": "current" });
        let panes = json!({ "type": "pane", "repeatable": true });
        let otter = || RunsOn::DaemonOf("otter".into());

        let single = json!({ "flags": { "pane": pane } });
        assert_eq!(runs_on(&single, &["--pane", "otter"]), otter());
        assert_eq!(runs_on(&single, &[]), RunsOn::DaemonOf("p1".into()));
        let spelled = json!({ "target": "pane", "flags": { "pane": pane } });
        assert_eq!(runs_on(&spelled, &["--pane", "otter"]), otter());
        assert_eq!(runs_on(&json!({}), &[]), RunsOn::Receiver);

        let caller = json!({ "target": "caller", "flags": { "pane": pane } });
        assert_eq!(runs_on(&caller, &["--pane", "otter"]), RunsOn::CallersDaemon);
        assert_eq!(runs_on(&caller, &["--help"]), RunsOn::Receiver);
        let many = json!({ "flags": { "pane": panes } });
        assert_eq!(runs_on(&many, &["--pane", "otter"]), RunsOn::CallersDaemon);

        let nested = json!({
            "target": "caller",
            "subcommands": {
                "add": { "flags": { "pane": pane } },
                "mark": { "target": "pane", "flags": { "pane": pane } },
            },
        });
        assert_eq!(runs_on(&nested, &["add", "--pane", "otter"]), RunsOn::CallersDaemon);
        assert_eq!(runs_on(&nested, &["mark", "--pane", "otter"]), otter());
        // A parent's own repeatable `--pane` says nothing about its subcommands.
        let beside = json!({
            "flags": { "pane": panes },
            "subcommands": { "mark": { "flags": { "pane": pane } } },
        });
        assert_eq!(runs_on(&beside, &["mark", "--pane", "otter"]), otter());

        let refusal = |spec: Json| CommandSpec::parse(&plugin(), "gather", &spec).unwrap_err();
        assert!(refusal(json!({ "target": "window" })).contains("\"pane\" or \"caller\""));
        assert!(
            refusal(json!({ "target": "pane", "flags": { "pane": panes } }))
                .contains("names no single one")
        );
    }

    #[test]
    fn help_marks_what_takes_several_values() {
        let spec = json!({
            "flags": {
                "pane": { "type": "pane", "repeatable": true, "required": true, "help": "Pane to watch" },
            },
            "args": [ { "name": "argv", "type": "string", "variadic": true } ],
        });
        let help = |spec: &Json| {
            let words = ["--help".to_string()];
            CommandSpec::parse(&plugin(), "gather", spec)
                .unwrap()
                .command_help(&words)
                .unwrap()
                .unwrap()
        };
        let shown = help(&spec);
        assert!(shown.starts_with("zeno gather [flags] [argv]...\n"), "{shown}");
        assert!(shown.contains("  <argv>...  string\n"), "{shown}");
        assert!(shown.contains("--pane  pane [repeatable], required: Pane to watch"), "{shown}");
        let required = json!({ "args": [
            { "name": "argv", "type": "string", "variadic": true, "required": true },
        ] });
        assert!(help(&required).starts_with("zeno gather <argv>...\n"));
    }

    #[test]
    fn a_spec_cached_before_lists_existed_still_loads() {
        let mut cached = serde_json::to_value(wake()).unwrap();
        for flag in cached["flags"].as_array_mut().unwrap() {
            let flag = flag.as_object_mut().unwrap();
            flag.remove("repeatable");
            flag.remove("variadic");
        }
        assert_eq!(serde_json::from_value::<CommandSpec>(cached).unwrap(), wake());
    }

    #[test]
    fn an_actions_arguments_are_read_from_strings_or_typed_values() {
        let snooze = ActionSpec::parse(
            &plugin(),
            "snooze",
            &json!({ "title": "Snooze", "pane": "optional", "args": { "minutes": { "type": "int", "default": 10 } } }),
        )
        .unwrap();
        assert_eq!(snooze.id, "wake.snooze");
        assert_eq!(snooze.pane, PaneUse::Optional);
        assert!(!snooze.interactive);
        let asking =
            ActionSpec::parse(&plugin(), "pick", &json!({ "title": "Pick", "interactive": true }));
        assert!(asking.unwrap().interactive);
        let wrong =
            ActionSpec::parse(&plugin(), "pick", &json!({ "title": "Pick", "interactive": "yes" }));
        assert!(wrong.unwrap_err().contains("`interactive` must be true or false"));
        let clock = FakeClock::new();
        let args = |given: Json| snooze.read_args(given.as_object().unwrap(), &clock);
        assert_eq!(args(json!({})).unwrap()["minutes"], json!(10));
        assert_eq!(args(json!({ "minutes": "20" })).unwrap()["minutes"], json!(20));
        assert_eq!(args(json!({ "minutes": 30 })).unwrap()["minutes"], json!(30));
        assert!(args(json!({ "minutes": true })).unwrap_err().contains("takes a int"));
        assert!(args(json!({ "hours": 1 })).unwrap_err().contains("no argument `hours`"));
    }

    #[test]
    fn a_number_from_code_is_checked_as_a_field_is() {
        let params = json!({ "wait": { "type": "duration" }, "at": { "type": "time" } });
        let spec = json!({ "title": "Wait", "args": params });
        let action = ActionSpec::parse(&plugin(), "wait", &spec).unwrap();
        let clock = FakeClock::new();
        for name in ["wait", "at"] {
            let read = |given: Json| {
                let given = JsonMap::from_iter([(name.to_string(), given)]);
                action.read_args(&given, &clock).map(|args| args[name].clone())
            };
            for wrong in [json!(-0.5), json!(0.5), json!(-1)] {
                let said = read(wrong.clone()).expect_err(&format!("`{name}` is not {wrong}"));
                assert!(said.contains("in milliseconds") && said.contains(&wrong.to_string()));
            }
            assert_eq!(read(json!(1500)), Ok(json!(1500)));
            assert_eq!(read(json!(1500.0)), Ok(json!(1500)), "3 / 2 * 1000 in Lua");
        }
    }

    #[test]
    fn action_menu_defaults_only_apply_to_omitted_fields() {
        let parse = |spec| ActionSpec::parse(&plugin(), "pick", &spec).unwrap();
        let default = parse(json!({}));
        assert_eq!(default.menus, [ActionMenu::Omni]);
        assert_eq!(default.run_on, ActionRunOn::Pane);
        assert!(default.when.is_none());
        assert!(parse(json!({ "menus": {} })).menus.is_empty());

        let explicit = parse(json!({
            "menus": ["pane", "agent_row", "tab"],
            "run_on": "workstation",
            "when": {
                "type": ["terminal"], "content": "shell", "harness": "codex", "state": ["idle", "done"],
                "floating": false, "hidden": true, "quiet": false,
                "daemon": "build", "has_decoration": "pr_number"
            }
        }));
        assert_eq!(explicit.menus, [ActionMenu::Pane, ActionMenu::AgentRow, ActionMenu::Tab]);
        assert_eq!(explicit.run_on, ActionRunOn::Workstation);
        assert_eq!(
            explicit.when,
            Some(PaneFilter::from(PaneTest {
                types: Some(vec!["terminal".to_string()]),
                content: Some(Content::Shell),
                harness: Some(vec!["codex".to_string()]),
                state: Some(vec![AgentState::Idle, AgentState::Done]),
                floating: Some(false),
                hidden: Some(true),
                quiet: Some(false),
                daemon: Some("build".to_string()),
                has_decoration: Some("pr_number".to_string()),
                ..PaneTest::default()
            }))
        );
    }
}
