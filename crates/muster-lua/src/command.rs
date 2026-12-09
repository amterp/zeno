//! What a plugin's action or CLI command takes, and reading a person's arguments against it
//! (`docs/contracts.md`, section 5.11).
//!
//! Arguments are read here, in the runtime, and not in the CLI: there is one parser, and a CLI
//! older than a plugin still runs the plugin's command.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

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
    /// Its handler asks the person with `ui.pick` or `ui.input`, so only a person at a window
    /// runs it.
    pub interactive: bool,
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
    "msg",
    "open",
    "pane",
    "pkg",
    "plugin",
    "reload",
    "sidebar",
    "tab",
    "theme",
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

fn text(fields: &JsonMap, key: &str, what: &str) -> Result<String, String> {
    match fields.get(key) {
        Some(Json::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{what}: `{key}` must be a string")),
        None => Ok(String::new()),
    }
}

impl Param {
    fn parse(name: &str, spec: &Json, what: &str) -> Result<Param, String> {
        let what = format!("{what}: `{name}`");
        if !valid_name(name) {
            return Err(format!(
                "{what} is not a name: lowercase letters, digits, `_` and `-`, starting with a letter"
            ));
        }
        let Json::Object(spec) = spec else {
            return Err(format!("{what} must be a table with a `type`"));
        };
        refuse_unknown(spec, &["name", "type", "values", "required", "default", "help"], &what)?;
        let kind = match spec.get("type") {
            Some(Json::String(word)) => ParamType::parse(word)
                .ok_or_else(|| format!("{what} has type `{word}`, which is not {PARAM_TYPES}"))?,
            _ => return Err(format!("{what} needs a `type`: {PARAM_TYPES}")),
        };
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
        let required = match spec.get("required") {
            Some(Json::Bool(required)) => *required,
            Some(_) => return Err(format!("{what}: `required` must be true or false")),
            None => false,
        };
        Ok(Param {
            name: name.to_string(),
            kind,
            values,
            required,
            default: spec.get("default").cloned(),
            help: text(spec, "help", &what)?,
        })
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
            ParamType::Time => next_time(given, clock)
                .map(Json::from)
                .ok_or_else(|| wrong("a clock time written HH:MM, as in 17:15")),
            ParamType::Enum => {
                if self.values.iter().any(|allowed| allowed == given) {
                    Ok(Json::String(given.to_string()))
                } else {
                    Err(wrong(&format!("one of {}", self.values.join(", "))))
                }
            }
        }
    }

    /// Reads a value that arrived as JSON: a string is read as a person's typing, and anything
    /// else must already be the right type.
    fn read_json(&self, given: &Json, clock: &dyn Clock) -> Result<Json, String> {
        let right = match (self.kind, given) {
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

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The next moment the local clock reads `HH:MM`, in milliseconds since the Unix epoch.
fn next_time(given: &str, clock: &dyn Clock) -> Option<u64> {
    let (hours, minutes) = given.split_once(':')?;
    let two_digits = |part: &str| part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hours) || !two_digits(minutes) || minutes.len() != 2 {
        return None;
    }
    let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
    if hours > 23 || minutes > 59 {
        return None;
    }
    let now_ms = i64::try_from(clock.now_ms()).ok()?;
    let offset_ms =
        |instant_ms: i64| i64::from(clock.utc_offset_s(instant_ms.max(0).cast_unsigned())) * 1000;
    let midnight_ms = (now_ms + offset_ms(now_ms)).div_euclid(DAY_MS) * DAY_MS;
    let today_ms = midnight_ms + (hours * 60 + minutes) * 60 * 1000;
    (0..=2)
        .flat_map(|day| {
            let local_ms = today_ms + day * DAY_MS;
            // Try the offsets on both sides of a clock change. The round trip excludes a
            // skipped minute and retains both copies of a repeated minute.
            (-2..=2).filter_map(move |step| {
                let instant_ms = local_ms - offset_ms(local_ms + step * DAY_MS / 2);
                (instant_ms > now_ms && instant_ms + offset_ms(instant_ms) == local_ms)
                    .then_some(instant_ms.cast_unsigned())
            })
        })
        .min()
}

fn named_params(spec: &JsonMap, key: &str, what: &str) -> Result<Vec<Param>, String> {
    match spec.get(key) {
        Some(Json::Object(params)) => {
            params.iter().map(|(name, spec)| Param::parse(name, spec, what)).collect()
        }
        Some(_) => Err(format!("{what}: `{key}` must be a table of named parameters")),
        None => Ok(Vec::new()),
    }
}

impl ActionSpec {
    pub(crate) fn parse(plugin: &PluginId, name: &str, spec: &Json) -> Result<ActionSpec, String> {
        let what = format!("muster.action(\"{name}\")");
        if !valid_name(name) {
            return Err(format!("{what}: `{name}` is not a name an action can have"));
        }
        let Json::Object(spec) = spec else {
            return Err(format!("{what}: the spec must be a table"));
        };
        refuse_unknown(spec, &["title", "args", "pane", "interactive"], &what)?;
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
        Ok(ActionSpec {
            id: format!("{plugin}.{name}"),
            plugin: plugin.clone(),
            name: name.to_string(),
            title: text(spec, "title", &what)?,
            pane,
            args: named_params(spec, "args", &what)?,
            interactive,
        })
    }

    /// The `ctx.args` a handler gets from what a caller gave.
    pub(crate) fn read_args(&self, given: &JsonMap, clock: &dyn Clock) -> Result<JsonMap, String> {
        if let Some(unknown) =
            given.keys().find(|key| !self.args.iter().any(|param| param.name == **key))
        {
            return Err(format!("`{}` takes no argument `{unknown}`", self.id));
        }
        let mut read = JsonMap::new();
        for param in &self.args {
            match (given.get(&param.name), &param.default) {
                (Some(value), _) => {
                    read.insert(param.name.clone(), param.read_json(value, clock)?);
                }
                (None, Some(default)) => {
                    read.insert(param.name.clone(), default.clone());
                }
                (None, None) if param.required => {
                    return Err(format!("`{}` needs `{}`", self.id, param.name));
                }
                (None, None) => {}
            }
        }
        Ok(read)
    }
}

impl CommandSpec {
    pub(crate) fn parse(plugin: &PluginId, name: &str, spec: &Json) -> Result<CommandSpec, String> {
        let what = format!("muster.command(\"{name}\")");
        if !valid_name(name) {
            return Err(format!("{what}: `{name}` is not a name a command can have"));
        }
        let Json::Object(fields) = spec else {
            return Err(format!("{what}: the spec must be a table"));
        };
        refuse_unknown(fields, &["summary", "flags", "args", "subcommands"], &what)?;
        let flags = named_params(fields, "flags", &what)?;
        if let Some(taken) =
            flags.iter().find(|flag| ["json", "help"].contains(&flag.name.as_str()))
        {
            return Err(format!("{what}: every command already has `--{}`", taken.name));
        }
        let args = match fields.get("args") {
            Some(Json::Array(args)) => args
                .iter()
                .map(|arg| match arg.get("name").and_then(Json::as_str) {
                    Some(name) => Param::parse(name, arg, &what),
                    None => Err(format!("{what}: each of `args` needs a `name`")),
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(Json::Object(empty)) if empty.is_empty() => Vec::new(),
            Some(_) => {
                return Err(format!("{what}: `args` must be a list, in the order they are given"));
            }
            None => Vec::new(),
        };
        let subcommands = match fields.get("subcommands") {
            Some(Json::Object(subcommands)) => subcommands
                .iter()
                .map(|(name, spec)| CommandSpec::parse(plugin, name, spec))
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
        })
    }

    /// The target from a command's typed `--pane` flag, before converting other values.
    pub fn pane_target(
        &self,
        words: &[String],
        current_pane: Option<&str>,
    ) -> Result<Option<String>, String> {
        let raw = self.read_words(words)?;
        if raw.help {
            return Ok(None);
        }
        let Some(flag) = raw.command.pane_flag() else { return Ok(None) };
        Ok(raw.flags.get(flag.name.as_str()).copied().map(str::to_owned).or_else(|| {
            let default = flag.default.as_ref()?.as_str()?;
            if default == "current" {
                current_pane.map(str::to_owned)
            } else {
                Some(default.to_owned())
            }
        }))
    }

    fn pane_flag(&self) -> Option<&Param> {
        self.flags.iter().find(|flag| flag.name == "pane" && flag.kind == ParamType::Pane)
    }

    pub(crate) fn accepts_pane(&self, words: &[String]) -> bool {
        self.read_words(words).is_ok_and(|raw| !raw.help && raw.command.pane_flag().is_some())
    }

    pub fn json_requested(&self, words: &[String]) -> bool {
        self.read_words(words).is_ok_and(|raw| raw.json)
    }

    pub fn command_help(&self, words: &[String]) -> Result<Option<String>, String> {
        let raw = self.read_words(words)?;
        Ok(raw.help.then(|| raw.command.help(&self.usage(&raw.path))))
    }

    fn usage(&self, path: &[&str]) -> String {
        let mut called = vec!["muster", &self.name];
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
                raw.positional.push(word);
                continue;
            };
            if flag.is_empty() {
                only_positional = true;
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
            raw.flags.insert(name, value);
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
        let Words { command, path, positional, json, flags: given, help } = raw;
        let usage = || self.usage(&path);
        if help {
            return Ok(Parsed::Help(command.help(&usage())));
        }
        let mut flags = JsonMap::new();
        for param in &command.flags {
            if let Some(value) = given.get(param.name.as_str()) {
                flags.insert(param.name.clone(), param.read(value, clock)?);
            }
        }
        command.fill_flags(&mut flags, current_pane, &usage())?;

        if positional.len() > command.args.len() {
            return Err(format!(
                "`{}` takes {} argument(s), and was given {}. Try `{} --help`",
                usage(),
                command.args.len(),
                positional.len(),
                usage()
            ));
        }
        let mut args = JsonMap::new();
        for (index, param) in command.args.iter().enumerate() {
            match (positional.get(index), &param.default) {
                (Some(given), _) => {
                    args.insert(param.name.clone(), param.read(given, clock)?);
                }
                (None, Some(default)) => {
                    args.insert(param.name.clone(), default.clone());
                }
                (None, None) if param.required => {
                    return Err(format!("`{}` needs <{}>", usage(), param.name));
                }
                (None, None) => {}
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
                Some(Json::String(current))
                    if param.kind == ParamType::Pane && current == "current" =>
                {
                    let Some(pane) = current_pane else {
                        return Err(format!(
                            "`{usage}` acts on the pane it is run in, and this is not one. Pass `--{}`",
                            param.name
                        ));
                    };
                    flags.insert(param.name.clone(), Json::String(pane.to_string()));
                }
                Some(default) => {
                    flags.insert(param.name.clone(), default.clone());
                }
                None if param.required => {
                    return Err(format!("`{usage}` needs `--{}`", param.name));
                }
                None => {}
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
            let _ = write!(first, " {open}{}{close}", arg.name);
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
            lines.extend(self.args.iter().map(|arg| describe(arg, format!("<{}>", arg.name))));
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
    flags: BTreeMap<&'a str, &'a str>,
    positional: Vec<&'a String>,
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

    fn plugin() -> PluginId {
        PluginId::new("wake").unwrap()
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
        assert!(help.starts_with("muster wake [flags]\n"), "{help}");
        assert!(help.contains("--in  duration: How long from now"), "{help}");
        assert!(help.contains("--prompt  string, required"), "{help}");
        assert!(help.contains("  list  List pending wakes"), "{help}");
        let Parsed::Help(help) = read(&["cancel", "--help"]).unwrap() else {
            panic!("the command ran")
        };
        assert!(help.starts_with("muster wake cancel <id>\n"), "{help}");
    }

    /// `-h` is help wherever `--help` is, before anything the command needs is checked: `muster
    /// wake -h` refused for want of `--prompt`.
    #[test]
    fn a_short_h_is_help_before_what_the_command_needs() {
        let Parsed::Help(help) = read(&["-h"]).unwrap() else { panic!("the command ran") };
        assert!(help.starts_with("muster wake [flags]\n"), "{help}");
        assert!(help.contains("  -h, --help  print this help"), "{help}");
        let Parsed::Help(help) = read(&["cancel", "-h"]).unwrap() else {
            panic!("the command ran")
        };
        assert!(help.starts_with("muster wake cancel <id>\n"), "{help}");
        let Parsed::Run { flags, .. } = read(&["--prompt", "-h"]).unwrap() else {
            panic!("a flag's value was read as help")
        };
        assert_eq!(flags["prompt"], json!("-h"));
        // After `--` it is the argument, which here is no number, rather than help.
        assert!(read(&["cancel", "--", "-h"]).is_err());
    }

    #[test]
    fn a_clock_time_skips_a_gap_and_can_select_the_second_copy_of_a_repeated_minute() {
        use std::time::Duration;

        struct ZoneChange {
            now_ms: u64,
            change_at_ms: u64,
            before_s: i32,
            after_s: i32,
        }

        impl Clock for ZoneChange {
            fn now_ms(&self) -> u64 {
                self.now_ms
            }

            fn monotonic(&self) -> Duration {
                Duration::ZERO
            }

            fn utc_offset_s(&self, at_ms: u64) -> i32 {
                if at_ms < self.change_at_ms { self.before_s } else { self.after_s }
            }
        }

        let midnight_ms = FakeClock::START_MS;
        let minute_ms = 60_000;
        let change_at_ms = midnight_ms + 120 * minute_ms;
        let spring = ZoneChange { now_ms: midnight_ms, change_at_ms, before_s: 0, after_s: 3600 };
        let tomorrow_ms = midnight_ms + DAY_MS.cast_unsigned();
        assert_eq!(next_time("02:30", &spring), Some(tomorrow_ms + 90 * minute_ms));

        let fall = ZoneChange {
            now_ms: midnight_ms + 105 * minute_ms,
            change_at_ms,
            before_s: 3600,
            after_s: 0,
        };
        assert_eq!(next_time("02:30", &fall), Some(midnight_ms + 150 * minute_ms));
    }

    #[test]
    fn a_clock_time_is_the_next_time_the_local_clock_reads_it() {
        let clock = FakeClock::new();
        let start = FakeClock::START_MS;
        assert_eq!(next_time("00:30", &clock), Some(start + 30 * 60 * 1000));
        assert_eq!(next_time("0:00", &clock), Some(start + 24 * 60 * 60 * 1000));
        clock.set_utc_offset_s(-5 * 3600);
        assert_eq!(next_time("20:00", &clock), Some(start + 60 * 60 * 1000));
        for wrong in ["24:00", "12:60", "noon", "12", "1:2", "12:345"] {
            assert_eq!(next_time(wrong, &clock), None, "{wrong}");
        }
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
}
