//! `zeno pane describe`, `get`, `items`, `call` and `next-event`: using a pane by what its type declares
//! (`docs/pane-types.md`, section 8). Each asks the daemon, so none needs a window.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use zeno_api::json::message_json;
use zeno_api::{self as api, answer::Detail, pane_request};
use zeno_core::input::{Action, Chord, TEXT_EDITING};

use crate::args::{milliseconds, reference};
use crate::environment::PANE_NAME;
use crate::files::{self, Near};
use crate::plugins::{WINDOW_PATIENCE, printable, values_by_name};
use crate::workspace::{exchange, pane_id, panes};
use crate::{Trouble, daemon, dial, events};

/// The longest one request waits. The daemon allows no longer.
const ROUND: Duration = Duration::from_mins(1);

/// How long a call waits for its method to end, which `zeno action run` waits too.
const CALL_WAIT_MS: u32 = 30_000;

/// The verbs of `zeno pane` that use a pane by what its type declares.
#[derive(Debug, Clone, clap::Subcommand)]
pub(crate) enum Verb {
    /// Say what a pane's type declares: its fields, methods, events and keys
    Describe {
        #[command(flatten)]
        named: Named,
    },

    /// Print the fields that a pane's type makes public, or one of them
    ///
    /// One field prints its value alone. With --json, `revision` says what the pane was at, for
    /// `zeno pane next-event --after`.
    Get {
        #[command(flatten)]
        named: Named,

        /// The field; omit for every one
        field: Option<String>,
    },

    /// Print the items of a list in a pane that draws rows, each as one line of JSON
    ///
    /// They are those that the list's filter leaves, on the screen or not. When there are more, the
    /// last line says how to read on. With --json, `items` holds them, and `matching` and `total`
    /// say how many there are with the filter and without it.
    Items {
        #[command(flatten)]
        named: Named,

        /// The list; omit when the pane has one
        list: Option<String>,

        /// The position of the first item to print, counted from 1
        #[arg(long, value_name = "N", default_value_t = 1,
              value_parser = clap::value_parser!(u64).range(1..))]
        from: u64,

        /// How many to print, 512 at most
        #[arg(long, value_name = "N", default_value_t = 100,
              value_parser = clap::value_parser!(u32).range(1..=512))]
        limit: u32,
    },

    /// Run a method that a pane's type declares, and print what it returns
    ///
    /// `zeno pane describe` lists the methods and what each takes. A method that has not ended
    /// after 30 seconds goes on, and this exits 4 with how to ask for its result.
    #[command(override_usage = "zeno pane call [OPTIONS] <REF|--pane <REF>> <METHOD> \
                                [NAME=VALUE]...")]
    Call {
        #[command(flatten)]
        named: Named,

        /// The method
        method: Option<String>,

        /// Its arguments. A name given more than once makes a list
        #[arg(value_name = "NAME=VALUE")]
        args: Vec<String>,

        /// A name for this call. Calling again under it returns the first call's result, or waits
        /// for it, and does not run the method again
        #[arg(long, value_name = "NAME", value_parser = reference)]
        operation: Option<String>,
    },

    /// Wait for an event of a pane's type, or for one of its fields to change
    ///
    /// Prints a revision, then `event` with the event's name and value, or `field` with the
    /// field's name. `missed` in their place means that something may have happened that the daemon
    /// no longer knows of: read the fields again with `zeno pane get`. Pass the revision to --after
    /// to miss nothing in between.
    NextEvent {
        #[command(flatten)]
        named: Named,

        /// The event or the field to wait for; omit for any
        name: Option<String>,

        /// Count what happened after this revision, however long ago, rather than from now
        #[arg(long, value_name = "REVISION")]
        after: Option<String>,

        /// Give up after this long, exiting 5
        #[arg(long = "timeout", value_name = "TIME", value_parser = milliseconds)]
        timeout_ms: Option<u64>,
    },
}

/// A pane named by the verb's first word or by `--pane`.
#[derive(Debug, Clone, clap::Args)]
#[group(required = true, multiple = true)]
pub(crate) struct Named {
    /// The pane
    //
    // Not checked by `reference` here, since with `--pane` it is a word of the type's own.
    #[arg(value_name = "REF")]
    bare_pane: Option<String>,

    /// The pane, in place of the first word
    #[arg(long, value_name = "REF", value_parser = reference)]
    pane: Option<String>,
}

impl Named {
    /// The pane, and the words after it. clap fills its words in order, so with `--pane` the first
    /// one holds what comes after the pane.
    fn and(
        self,
        others: impl IntoIterator<Item = String>,
    ) -> Result<(String, impl Iterator<Item = String>), Misuse> {
        let words: Vec<_> = self.pane.into_iter().chain(self.bare_pane).chain(others).collect();
        let mut words = words.into_iter();
        let pane = words.next().ok_or(Misuse::Missing("<REF>"))?;
        let pane = reference(&pane).map_err(Misuse::NoPane)?;
        Ok((pane, words))
    }

    /// The pane, and the one word that may come after it.
    fn and_one(self, other: Option<String>) -> Result<(String, Option<String>), Misuse> {
        let (pane, mut words) = self.and(other)?;
        let word = words.next();
        words.next().map_or(Ok((pane, word)), |extra| Err(Misuse::Unexpected(extra)))
    }
}

/// What is wrong with the words of a verb.
#[derive(Debug)]
pub(crate) enum Misuse {
    Unexpected(String),
    Missing(&'static str),
    /// The pane's name is no name, and why.
    NoPane(String),
}

/// What a [`Verb`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    Describe { pane: String },
    Get { pane: String, field: Option<String> },
    Items { pane: String, list: Option<String>, from: u64, limit: u32 },
    Call { pane: String, method: String, args: Vec<String>, operation: Option<String> },
    NextEvent { pane: String, name: Option<String>, after: Option<String>, timeout_ms: Option<u64> },
}

impl Verb {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Verb::Describe { .. } => "describe",
            Verb::Get { .. } => "get",
            Verb::Items { .. } => "items",
            Verb::Call { .. } => "call",
            Verb::NextEvent { .. } => "next-event",
        }
    }

    pub(crate) fn task(self) -> Result<Task, Misuse> {
        Ok(match self {
            Verb::Describe { named } => match named.and_one(None)? {
                (pane, None) => Task::Describe { pane },
                (_, Some(extra)) => return Err(Misuse::Unexpected(extra)),
            },
            Verb::Get { named, field } => {
                let (pane, field) = named.and_one(field)?;
                Task::Get { pane, field }
            }
            Verb::Items { named, list, from, limit } => {
                let (pane, list) = named.and_one(list)?;
                Task::Items { pane, list, from, limit }
            }
            Verb::Call { named, method, args, operation } => {
                let (pane, mut words) = named.and(method.into_iter().chain(args))?;
                let method = words.next().ok_or(Misuse::Missing("<METHOD>"))?;
                Task::Call { pane, method, args: words.collect(), operation }
            }
            Verb::NextEvent { named, name, after, timeout_ms } => {
                let (pane, name) = named.and_one(name)?;
                Task::NextEvent { pane, name, after, timeout_ms }
            }
        })
    }
}

pub(crate) fn run(
    task: Task,
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    let (mut stream, welcome) = connected(environment)?;
    let machine = welcome.machine.unwrap_or_default();
    let known = panes(&mut stream)?;
    match task {
        Task::Describe { pane } => {
            let pane = pane_id(&known, &pane)?;
            let description = describe(&mut stream, api::DescribePane { pane, r#type: None })?;
            let hidden = hidden_keys(&description.keys, environment);
            Ok(if json {
                let mut said = message_json("zeno.api.PaneDescription", &description);
                if let Some(hidden) = hidden {
                    said["hidden_keys"] = hidden
                        .iter()
                        .map(|(key, used_for)| json!({ "key": key, "used_for": used_for }))
                        .collect();
                }
                said.to_string()
            } else {
                described(&description, &hidden.unwrap_or_default())
            })
        }
        Task::Get { pane, field } => {
            let one = field.is_some();
            let asked = api::GetPaneFields { pane: pane_id(&known, &pane)?, field };
            let Detail::PaneFields(held) = ask(&mut stream, pane_request::Request::Get(asked))?
            else {
                return Err(another_answer());
            };
            Ok(if json {
                message_json("zeno.api.PaneFields", &held).to_string()
            } else {
                legible(fields(held.fields, one), io::stdout().is_terminal())
            })
        }
        Task::Items { pane, list, from, limit } => {
            let asked = api::ListPaneItems { pane: pane_id(&known, &pane)?, list, from, limit };
            let Detail::PaneItems(page) = ask(&mut stream, pane_request::Request::Items(asked))?
            else {
                return Err(another_answer());
            };
            Ok(if json {
                message_json("zeno.api.PaneItems", &page).to_string()
            } else {
                items(page)
            })
        }
        Task::Call { pane: named, method, args, operation } => {
            let operation = operation.unwrap_or_else(fresh_operation);
            let pane = pane_id(&known, &named)?;
            let mut given = values_by_name(&args).map_err(Trouble::Refused)?;
            if !given.is_empty() {
                let of = api::DescribePane { pane: pane.clone(), r#type: None };
                let declared = describe(&mut stream, of)?.methods;
                let declared = declared.into_iter().find(|declared| declared.name == method);
                let declared = declared.map_or_else(Vec::new, |method| method.args);
                files::read(&mut given, &declared, &near(&machine, &known, here, environment))
                    .map_err(Trouble::Refused)?;
            }
            let asked = api::CallPane {
                pane,
                method: method.clone(),
                args: api::Value::try_from(&Value::Object(given)).ok(),
                caller_pane: environment.get(PANE_NAME).cloned().unwrap_or_default(),
                wait_ms: CALL_WAIT_MS,
                guards: Some(api::Guards {
                    operation: Some(operation.clone()),
                    ..api::Guards::default()
                }),
            };
            let returned = call(&mut stream, asked, || {
                format!(
                    "{method} has not ended after 30 seconds, and goes on. To get what it \
                     returns, call it again with --operation {operation}, which does not run it a \
                     second time"
                )
            })?;
            Ok(if json {
                message_json("zeno.api.Returned", &returned).to_string()
            } else {
                let result = alone(returned.result.map_or(Value::Null, Value::from));
                legible(result, io::stdout().is_terminal())
            })
        }
        Task::NextEvent { pane, name, after, timeout_ms } => {
            let asked =
                api::NextPaneEvent { pane: pane_id(&known, &pane)?, name, after, wait_ms: 0 };
            let news = next_event(&mut stream, asked, timeout_ms.map(Duration::from_millis))?;
            Ok(if json {
                message_json("zeno.api.PaneNews", &news).to_string()
            } else {
                happened(&news)
            })
        }
    }
}

fn ask(stream: &mut UnixStream, asked: pane_request::Request) -> Result<Detail, Trouble> {
    let request = api::request::Request::Pane(api::PaneRequest { request: Some(asked) });
    let answer = exchange(stream, "pane-type", request, false)?;
    answer.detail.ok_or(Trouble::Refused(answer.reason))
}

/// Those of `keys` that never reach the pane, each with what Zeno uses it for. None when no window
/// answers, since the keymap is the window's.
fn hidden_keys(
    keys: &[String],
    environment: &BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    if keys.is_empty() {
        return None;
    }
    let request = zeno_proto::Request {
        payload: Some(zeno_proto::request::Payload::ReadBindings(zeno_proto::ReadBindings {})),
        ..zeno_proto::Request::default()
    };
    let answer = dial::ask_within(&request, None, environment, WINDOW_PATIENCE).ok()?;
    let Some(zeno_proto::response::Payload::Bindings(bindings)) = answer.payload else {
        return None;
    };
    Some(hidden_by(&bindings, keys))
}

fn hidden_by(bindings: &zeno_proto::Bindings, keys: &[String]) -> BTreeMap<String, String> {
    let chord = |binding: &zeno_proto::Binding| {
        let named = binding.modifiers.iter().chain([&binding.key]);
        Chord::parse(&named.map(String::as_str).collect::<Vec<_>>().join("+")).ok()
    };
    let with_arguments = bindings.with_arguments.iter().filter_map(|with| with.binding.as_ref());
    let actions = bindings
        .bindings
        .iter()
        .chain(with_arguments)
        .filter(|binding| !binding.in_text_field && !binding.in_url_canvas)
        .filter_map(|binding| {
            let action = Action::parse(&binding.action).map(Action::catalog_id);
            Some((chord(binding)?, action.unwrap_or_else(|| binding.action.clone())))
        });
    let text = bindings.text.iter().filter_map(|binding| {
        Some((chord(binding)?, "text, by [text] in config.toml".to_string()))
    });
    let edits = TEXT_EDITING
        .iter()
        .map(|(key, modifiers, _, does)| (Chord::new(*key, *modifiers), (*does).to_string()));
    let uses: Vec<_> = actions.chain(text).chain(edits).collect();
    keys.iter()
        .filter_map(|key| {
            let pressed = Chord::parse(key).ok()?;
            let (_, used_for) = uses.iter().find(|(used, _)| *used == pressed)?;
            Some((key.clone(), used_for.clone()))
        })
        .collect()
}

/// Turns the words given for the files that a type is made with into the files they name. An error
/// when the type cannot be looked up, since a path would otherwise go to it as text.
pub(crate) fn read_files(
    r#type: &str,
    args_json: &mut String,
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> Result<(), Trouble> {
    if r#type.is_empty() || args_json.is_empty() {
        return Ok(());
    }
    let (mut stream, _) = connected(environment)?;
    let of = api::DescribePane { pane: String::new(), r#type: Some(r#type.to_string()) };
    let description = describe(&mut stream, of)?;
    let mut given = serde_json::from_str(args_json)
        .map_err(|why| Trouble::Refused(format!("the arguments cannot be read: {why}")))?;
    name_files(&mut given, &description.args, here, environment)?;
    *args_json = Value::Object(given).to_string();
    Ok(())
}

/// Turns each word given for a `file` among `declared` into the file it names from here.
pub(crate) fn name_files(
    given: &mut Map<String, Value>,
    declared: &[api::TypeParam],
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> Result<(), Trouble> {
    if !declared.iter().any(|arg| arg.r#type == "file" && given.contains_key(&arg.name)) {
        return Ok(());
    }
    let (mut stream, welcome) = connected(environment)?;
    let machine = welcome.machine.unwrap_or_default();
    let known = panes(&mut stream)?;
    files::read(given, declared, &near(&machine, &known, here, environment))
        .map_err(Trouble::Refused)
}

fn connected(
    environment: &BTreeMap<String, String>,
) -> Result<(UnixStream, api::Welcome), Trouble> {
    daemon::socket_or_refusal(environment).and_then(|socket| events::connect(&socket))
}

fn near<'a>(
    machine: &'a api::Machine,
    attached: &'a api::Snapshot,
    directory: Option<&'a Path>,
    environment: &'a BTreeMap<String, String>,
) -> Near<'a> {
    let home = environment.get("HOME").filter(|home| !home.is_empty()).map(Path::new);
    Near { directory, home, machine, attached }
}

fn describe(
    stream: &mut UnixStream,
    of: api::DescribePane,
) -> Result<api::PaneDescription, Trouble> {
    match ask(stream, pane_request::Request::Describe(of))? {
        Detail::PaneDescription(description) => Ok(description),
        _ => Err(another_answer()),
    }
}

fn call(
    stream: &mut UnixStream,
    asked: api::CallPane,
    goes_on: impl FnOnce() -> String,
) -> Result<api::Returned, Trouble> {
    let asked = api::PaneRequest { request: Some(pane_request::Request::Call(asked)) };
    let answer = exchange(stream, "pane-call", api::request::Request::Pane(asked), true)?;
    match (answer.outcome(), answer.detail) {
        (_, Some(Detail::Returned(returned))) => Ok(returned),
        (api::Outcome::Unknown, Some(Detail::Standing(standing)))
            if standing.standing() == api::Standing::Started =>
        {
            Err(Trouble::Unanswered(goes_on()))
        }
        (api::Outcome::Unknown, _) => Err(Trouble::Unanswered(answer.reason)),
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

/// A name for a call that nobody named, for asking again when it takes long.
fn fresh_operation() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    format!("call-{}-{:x}", std::process::id(), now.map_or(0, |now| now.as_nanos()))
}

fn another_answer() -> Trouble {
    Trouble::Unanswered("the daemon answered with something else".to_string())
}

fn next_event(
    stream: &mut UnixStream,
    mut asked: api::NextPaneEvent,
    timeout: Option<Duration>,
) -> Result<api::PaneNews, Trouble> {
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    loop {
        let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let wait = left.map_or(ROUND, |left| left.min(ROUND));
        asked.wait_ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        let Detail::PaneNews(news) = ask(stream, pane_request::Request::NextEvent(asked.clone()))?
        else {
            return Err(another_answer());
        };
        if news.happened.is_some() || news.missed {
            return Ok(news);
        }
        if left.is_some_and(|left| left <= ROUND) {
            return Err(Trouble::TimedOut(format!(
                "nothing happened in time. Go on with --after {}, which misses nothing",
                news.revision
            )));
        }
        asked.after = Some(news.revision);
    }
}

fn described(description: &api::PaneDescription, hidden: &BTreeMap<String, String>) -> String {
    let content = description.content().as_str_name().trim_start_matches("PANE_CONTENT_");
    let mut out = format!("type     {}", printable(&description.r#type));
    if !description.type_source.is_empty() {
        let _ = write!(out, " ({})", printable(&description.type_source));
    }
    let _ = write!(out, "\ncontent  {}", content.to_ascii_lowercase());
    if let Some(problem) = &description.problem {
        let _ = write!(out, "\nproblem  {}", printable(problem));
    }
    let called = |name: &str, params: &[api::TypeParam]| {
        let words = std::iter::once(name.to_string()).chain(params.iter().map(word));
        printable(&words.collect::<Vec<_>>().join(" "))
    };
    let methods = description.methods.iter().map(|method| called(&method.name, &method.args));
    let events = description.events.iter().map(|event| called(&event.name, &event.fields));
    let sections: [(&str, Vec<String>); 5] = [
        ("arguments", description.args.iter().map(param).collect()),
        ("fields", description.fields.iter().map(param).collect()),
        ("methods", methods.collect()),
        ("events", events.collect()),
        ("keys", description.keys.iter().map(|key| declared_key(key, hidden)).collect()),
    ];
    for (heading, lines) in sections.iter().filter(|(_, lines)| !lines.is_empty()) {
        let _ = write!(out, "\n\n{heading}");
        for line in lines {
            let _ = write!(out, "\n  {line}");
        }
    }
    if description.fields.is_empty()
        && description.methods.is_empty()
        && description.events.is_empty()
    {
        out.push_str("\n\nIt has no fields, methods or events.");
    }
    out
}

fn declared_key(key: &str, hidden: &BTreeMap<String, String>) -> String {
    let named = printable(key);
    match hidden.get(key) {
        Some(used_for) => {
            format!("{named}  never reaches the pane: Zeno uses it for {}", printable(used_for))
        }
        None => named,
    }
}

/// What a parameter may be: its type, or the words an enum has.
fn kind(param: &api::TypeParam) -> String {
    if param.values.is_empty() { param.r#type.clone() } else { param.values.join("|") }
}

/// A parameter as a call gives it: `by=int`, in brackets when it can be left out.
fn word(param: &api::TypeParam) -> String {
    let list = if param.list { "..." } else { "" };
    let word = format!("{}={}{list}", param.name, kind(param));
    if param.required { word } else { format!("[{word}]") }
}

fn param(param: &api::TypeParam) -> String {
    let mut line = format!("{}  {}", param.name, kind(param));
    if param.list {
        line.push_str(" list");
    }
    if let Some(default) = &param.default {
        let _ = write!(line, ", {} when left out", shown(&default.clone().into()));
    }
    if !param.help.is_empty() {
        let _ = write!(line, "  {}", param.help);
    }
    printable(&line)
}

/// A value that is all there is to print: a text as it is, and nothing for none.
fn alone(value: Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text,
        value => value.to_string(),
    }
}

/// The text as it is for a script, and with its control characters escaped for a terminal, which
/// would act on them. A file's name can hold any.
fn legible(text: String, for_a_terminal: bool) -> String {
    if !for_a_terminal {
        return text;
    }
    let line = |line: &str| line.split('\t').map(printable).collect::<Vec<_>>().join("\t");
    text.split('\n').map(line).collect::<Vec<_>>().join("\n")
}

fn items(page: api::PaneItems) -> String {
    let next = page.from + page.items.len() as u64;
    let left = (page.matching + 1).saturating_sub(next);
    let items = page.items.into_iter().map(|item| json_line(&Value::from(item)));
    let more = (left > 0).then(|| format!("{left} more follow. Read on with --from {next}."));
    let loading = page.loading.then(|| "The list is still loading.".to_string());
    items.chain(more).chain(loading).collect::<Vec<_>>().join("\n")
}

/// The value alone when one field was asked for, else a line for each.
fn fields(held: Option<api::Value>, one: bool) -> String {
    let Some(Value::Object(held)) = held.map(Value::from) else { return String::new() };
    if one {
        return alone(held.into_values().next().unwrap_or_default());
    }
    let lines = held.iter().map(|(name, value)| format!("{}  {}", printable(name), shown(value)));
    lines.collect::<Vec<_>>().join("\n")
}

/// JSON on one line that a terminal can show: with the control characters escaped that JSON lets
/// through as they are.
fn json_line(value: &Value) -> String {
    let mut line = String::new();
    for character in value.to_string().chars() {
        if character.is_control() {
            let _ = write!(line, "\\u{:04x}", u32::from(character));
        } else {
            line.push(character);
        }
    }
    line
}

/// A value on one line: a text as it is where that is one line, and JSON otherwise.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text) if !text.is_empty() && !text.chars().any(char::is_control) => {
            text.clone()
        }
        value => json_line(value),
    }
}

fn happened(news: &api::PaneNews) -> String {
    use api::pane_type_event::What;
    let Some(what) = news.happened.as_ref().and_then(|told| told.what.as_ref()) else {
        return format!("{}  missed  Read the fields again.", news.revision);
    };
    match what {
        What::Field(field) => format!("{}  field  {}", news.revision, printable(field)),
        What::Event(event) => {
            let value = event.value.clone().map_or(Value::Null, Value::from);
            let value = json_line(&value);
            format!("{}  event  {}  {value}", news.revision, printable(&event.name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(value: &Value) -> Option<api::Value> {
        api::Value::try_from(value).ok()
    }

    #[test]
    fn one_field_is_printed_as_it_is_and_all_of_them_a_line_each() {
        let held = json!({ "count": 3, "note": "one\ntwo", "path": "/tmp/a b" });
        assert_eq!(fields(of(&held), false), "count  3\nnote  \"one\\ntwo\"\npath  /tmp/a b");
        assert_eq!(fields(of(&json!({ "note": "one\ntwo" })), true), "one\ntwo");
        assert_eq!(fields(of(&json!({ "count": 3 })), true), "3");
        assert_eq!(fields(of(&json!({})), true), "");
    }

    #[test]
    fn an_item_with_a_control_character_is_still_json() {
        let item = json!({ "name": "a\u{1b}\u{7f}\u{9b}2J" });
        let page = api::PaneItems {
            items: vec![of(&item).unwrap()],
            from: 1,
            matching: 1,
            total: 1,
            ..Default::default()
        };
        let line = items(page);
        assert!(!line.contains(char::is_control), "{line:?}");
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), item);
    }

    #[test]
    fn no_control_character_of_a_type_reaches_the_terminal() {
        let acts = "a\u{1b}[2J\u{9b}2J\u{7f}";
        let told = |what| api::PaneNews {
            revision: "r.1".into(),
            happened: Some(api::PaneTypeEvent { what: Some(what), ..Default::default() }),
            ..Default::default()
        };
        let event = api::TypeEvent { name: acts.into(), value: of(&json!({ acts: acts })) };
        for said in [
            fields(of(&json!({ "text": acts, "list": [acts] })), false),
            happened(&told(api::pane_type_event::What::Event(event))),
            happened(&told(api::pane_type_event::What::Field(acts.into()))),
        ] {
            let kept = said.chars().filter(|kept| *kept != '\n').any(char::is_control);
            assert!(!kept, "{said:?}");
        }
        assert_eq!(legible(format!("a\n\t{acts}"), true), "a\n\ta\\u{1b}[2J\\u{9b}2J\\u{7f}");
        assert_eq!(legible(acts.into(), false), acts, "a script gets it as it is");
    }

    #[test]
    fn a_description_leaves_out_what_the_type_does_not_have() {
        let plain = api::PaneDescription {
            r#type: "terminal".into(),
            type_source: "built-in".into(),
            content: api::PaneContent::Shell.into(),
            ..Default::default()
        };
        let said = "type     terminal (built-in)\ncontent  shell\n\n\
                    It has no fields, methods or events.";
        assert_eq!(described(&plain, &BTreeMap::new()), said);
    }

    #[test]
    fn a_key_that_the_windows_keymap_takes_says_what_for() {
        let binding = |action: &str, key: &str, modifiers: &[&str]| zeno_proto::Binding {
            action: action.into(),
            key: key.into(),
            modifiers: modifiers.iter().map(ToString::to_string).collect(),
            ..Default::default()
        };
        let argument = zeno_proto::bindings::ArgumentBinding {
            binding: Some(binding("mine.note", "KeyN", &["super", "control"])),
            args_json: "{}".into(),
        };
        let bindings = zeno_proto::Bindings {
            bindings: vec![
                binding("split_right", "KeyJ", &["super"]),
                binding("zoom", "", &[]),
                zeno_proto::Binding {
                    in_url_canvas: true,
                    ..binding("canvas_reload", "KeyR", &["super"])
                },
            ],
            with_arguments: vec![argument],
            text: vec![binding("", "KeyT", &["super", "alt"])],
        };
        let keys = ["cmd+j", "cmd+d", "cmd+r", "ctrl+cmd+n", "opt+cmd+t", "cmd+left"];
        let keys = keys.map(str::to_string);
        let description = api::PaneDescription {
            r#type: "user.it".into(),
            content: api::PaneContent::Shell.into(),
            keys: keys.to_vec(),
            ..Default::default()
        };
        let said = described(&description, &hidden_by(&bindings, &keys));
        let takes = "never reaches the pane: Zeno uses it for";
        let expected = format!(
            "keys\n  cmd+j  {takes} core.split_right\n  cmd+d\n  cmd+r\n  ctrl+cmd+n  {takes} \
             mine.note\n  opt+cmd+t  {takes} text, by [text] in config.toml\n  cmd+left  {takes} \
             moving to the start of the line"
        );
        assert!(said.contains(&expected), "{said}");
    }

    #[test]
    fn a_method_is_written_as_a_call_gives_its_arguments() {
        let arg = |name: &str, kind: &str| api::TypeParam {
            name: name.into(),
            r#type: kind.into(),
            ..Default::default()
        };
        let sort = api::TypeParam {
            values: vec!["name".into(), "size".into()],
            default: of(&json!("name")),
            ..arg("sort", "enum")
        };
        let paths = api::TypeParam { required: true, list: true, ..arg("paths", "file") };
        let said = described(
            &api::PaneDescription {
                r#type: "files.browser".into(),
                content: api::PaneContent::Rows.into(),
                fields: vec![sort.clone()],
                methods: vec![api::TypeMethod { name: "open".into(), args: vec![paths, sort] }],
                ..Default::default()
            },
            &BTreeMap::new(),
        );
        let wanted = "type     files.browser\ncontent  rows\n\n\
                      fields\n  sort  name|size, name when left out\n\n\
                      methods\n  open paths=file... [sort=name|size]";
        assert_eq!(said, wanted);
    }
}
