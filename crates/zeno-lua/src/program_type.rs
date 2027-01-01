//! Reading a pane type whose code is a program, from its `.toml` (`docs/cli/pane-programs.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use zeno_core::input::Chord;
use zeno_core::pane_type::Content;
use zeno_core::plugin_action::ActionRunOn;
use zeno_rows::Board;

use crate::declaration::{Declaration, Event, Method};
use crate::host::{Json, JsonMap};
use crate::pane_type::{Run, TypeRead, check_line, check_name, check_type_name, param};

/// The version of the messages between Zeno and a program that this Zeno speaks.
pub const CONTRACT: &str = "0.1";

/// What a type's file may hold.
const TAKES: [&str; 11] = [
    "contract", "content", "command", "run", "args", "fields", "events", "methods", "keys",
    "drops", "run_on",
];

/// How a type's program is run, and what its keys are called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramFile {
    /// The program and its arguments.
    pub command: Vec<String>,
    /// Each chord with the name of a list's command, or one that the program is told.
    pub keys: BTreeMap<String, String>,
}

/// Reads the text of the file at `path` in a plugin.
pub(crate) fn read(path: &str, text: &str) -> Result<TypeRead, String> {
    let name = path.trim_start_matches("panes/").trim_end_matches(".toml");
    check_type_name(path, name)?;
    let table = toml::from_str::<JsonMap>(text)
        .map_err(|wrong| format!("{path}: {}", wrong.to_string().trim_end()))?;
    take_apart(table).map_err(|wrong| format!("{path}: {wrong}"))
}

fn take_apart(mut given: JsonMap) -> Result<TypeRead, String> {
    if let Some(unknown) = given.keys().find(|key| !TAKES.contains(&key.as_str())) {
        return Err(format!("the type has `{unknown}`, and it takes only {}", TAKES.join(", ")));
    }
    let contract = text(given.remove("contract"), "contract")?;
    if contract != CONTRACT {
        return Err(format!(
            "`contract` is {contract:?}, and this Zeno speaks {CONTRACT:?} with programs"
        ));
    }
    let word = text(given.remove("content"), "content")?;
    let content = match Content::parse(&word) {
        Some(content @ (Content::Shell | Content::Rows)) => content,
        Some(Content::Web) => {
            return Err(
                "this version runs no program for a pane that holds web: `content` can be \
                        \"rows\" or \"shell\""
                    .to_string(),
            );
        }
        Some(Content::Conversation) | None => {
            return Err(format!("`content` is \"rows\" or \"shell\", and not {word:?}"));
        }
    };
    let command = command(given.remove("command"))?;
    let run = first_line(given.remove("run"), content)?;
    let args = params(given.remove("args"), "args")?;
    let fields = params(given.remove("fields"), "fields")?;
    let mut methods = Vec::new();
    for (name, spec) in table(given.remove("methods"), "methods")? {
        check_name(&name, "a method")?;
        let what = format!("methods.{name}");
        let mut spec = table(Some(spec), &what)?;
        let args = params(spec.remove("args"), &format!("{what}.args"))?;
        if let Some(unknown) = spec.keys().next() {
            return Err(format!("`{what}` has `{unknown}`, and it takes only args"));
        }
        methods.push(Method { name, args });
    }
    let mut events = Vec::new();
    for (name, spec) in table(given.remove("events"), "events")? {
        check_name(&name, "an event")?;
        if fields.iter().any(|field| field.name == name) {
            return Err(format!(
                "`{name}` is both a field and an event, and whoever waits for one waits for it by \
                 its name alone"
            ));
        }
        events.push(Event { fields: params(Some(spec), &format!("events.{name}"))?, name });
    }
    let keys = keys(given.remove("keys"), content)?;
    let drops = match given.remove("drops") {
        None => false,
        Some(Json::Bool(drops)) => drops,
        Some(_) => return Err("`drops` is true or false".to_string()),
    };
    let run_on = match given.remove("run_on") {
        None => Some(ActionRunOn::Pane),
        Some(Json::String(word)) => ActionRunOn::parse(&word),
        Some(_) => None,
    };
    let run_on = run_on.ok_or("`run_on` is \"pane\" or \"workstation\"")?;
    let chords = keys.keys().cloned().collect();
    Ok(TypeRead {
        declaration: Declaration {
            content,
            run_on,
            args,
            fields,
            methods,
            events,
            keys: chords,
            takes_drops: drops,
        },
        runs_code: true,
        run,
        program: Some(Arc::new(ProgramFile { command, keys })),
    })
}

fn first_line(given: Option<Json>, content: Content) -> Result<Option<Run>, String> {
    match given {
        None => Ok(None),
        Some(_) if content != Content::Shell => {
            Err("`run` is the first command of a shell, and a \
             type that holds rows has none: `command` is the program that powers the pane"
                .to_string())
        }
        Some(Json::String(line)) => {
            check_line(&line)?;
            Ok(Some(Run::Line(line)))
        }
        Some(_) => Err("`run` is the line that a new shell runs first".to_string()),
    }
}

fn command(given: Option<Json>) -> Result<Vec<String>, String> {
    let words = match given {
        Some(Json::Array(words)) => words,
        Some(_) => return Err("`command` is a list: the program and its arguments".to_string()),
        None => return Err("`command` is missing: the program and its arguments".to_string()),
    };
    let words = words.into_iter().map(|word| match word {
        Json::String(word) if !word.contains('\0') => Ok(word),
        _ => Err("`command` holds only strings".to_string()),
    });
    let words = words.collect::<Result<Vec<_>, _>>()?;
    match words.first() {
        Some(program) if !program.is_empty() => Ok(words),
        _ => Err("`command` begins with the name of a program".to_string()),
    }
}

fn keys(given: Option<Json>, content: Content) -> Result<BTreeMap<String, String>, String> {
    let mut keys = BTreeMap::new();
    let mut chords = BTreeSet::new();
    for (key, name) in table(given, "keys")? {
        let what = format!("keys.\"{key}\"");
        let name = text(Some(name), &what)?;
        if name.is_empty() {
            return Err(format!("`{what}` has to give the key a name"));
        }
        let has_lists = content == Content::Rows;
        if !has_lists && Board::is_command(&name) {
            return Err(format!(
                "`{what}` names a list's command, and only a pane that holds rows has lists: give \
                 it another name"
            ));
        }
        // A letter alone says by its case whether shift is held, in a pane that holds rows.
        let capital = has_lists && key.len() == 1 && key.as_bytes()[0].is_ascii_uppercase();
        let spelled = if capital { format!("shift+{key}") } else { key.clone() };
        let chord = Chord::parse(&spelled).map_err(|wrong| format!("`{what}`: {wrong}"))?;
        if !chords.insert(chord) {
            return Err(format!("`{what}` is there under another spelling too"));
        }
        keys.insert(key, name);
    }
    Ok(keys)
}

fn text(given: Option<Json>, what: &str) -> Result<String, String> {
    match given {
        Some(Json::String(text)) => Ok(text),
        Some(_) => Err(format!("`{what}` is a string")),
        None => Err(format!("`{what}` is missing")),
    }
}

fn table(given: Option<Json>, what: &str) -> Result<JsonMap, String> {
    match given {
        None => Ok(JsonMap::new()),
        Some(Json::Object(table)) => Ok(table),
        Some(_) => Err(format!("`{what}` is a table")),
    }
}

fn params(given: Option<Json>, what: &str) -> Result<Vec<crate::command::Param>, String> {
    let specs = table(given, what)?;
    specs.iter().map(|(name, spec)| param(name, spec, &format!("`{what}.{name}`"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRUIT: &str = r#"
        contract = "0.1"
        content = "rows"
        command = ["fruit-pane", "--fresh"]
        args.basket = { type = "string", optional = true }
        fields.eaten = { type = "list", of = "string", default = [] }
        events.sold = { fruit = "string" }
        methods.eat = { args = { fruit = "string" } }
        keys = { enter = "eat", J = "page_down", j = "down" }
        drops = true
        run_on = "workstation"
    "#;

    #[test]
    fn a_file_says_what_the_type_declares_and_how_its_program_runs() {
        let TypeRead { declaration, program, run, .. } = read("panes/fruit.toml", FRUIT).unwrap();
        let program = program.unwrap();
        assert_eq!(run, None);
        assert_eq!(declaration.content, Content::Rows);
        assert!(!declaration.args[0].required);
        assert_eq!(declaration.fields[0].default, Some(Json::Array(Vec::new())));
        assert_eq!(declaration.methods[0].args[0].name, "fruit");
        assert_eq!(declaration.events[0].name, "sold");
        assert_eq!(declaration.keys, ["J", "enter", "j"]);
        assert_eq!(program.command, ["fruit-pane", "--fresh"]);
        assert_eq!(program.keys["J"], "page_down");
        assert_eq!(declaration.run_on, ActionRunOn::Workstation);
        assert!(declaration.takes_drops);
    }

    #[test]
    fn the_types_that_the_guide_and_the_example_in_go_show_are_read() {
        let page = include_str!("../../../docs/cli/pane-programs.md");
        let blocks = page.split("\n```toml\n").skip(1);
        let blocks = blocks.map(|rest| rest.split("\n```").next().unwrap());
        let go = include_str!("../../../extras/pane-type-go/browser.toml");
        let types: Vec<&str> = blocks.chain([go]).collect();
        assert!(types.len() >= 3, "{types:?}");
        for text in types {
            read("panes/fruit.toml", text).unwrap_or_else(|wrong| panic!("{wrong}\n{text}"));
        }
    }

    #[test]
    fn a_mistake_is_named_with_its_file() {
        let least = "contract = '0.1'\ncontent = 'rows'\ncommand = ['fruit']\n";
        assert!(read("panes/fruit.toml", least).is_ok());
        for (text, wrong) in [
            (least.replace("0.1", "2.0"), "`contract` is \"2.0\", and this Zeno speaks \"0.1\""),
            (least.replace("contract", "#"), "`contract` is missing"),
            (least.replace("'rows'", "'web'"), "this version runs no program for a pane that"),
            (least.replace("'rows'", "'table'"), "`content` is \"rows\" or \"shell\""),
            (least.replace("['fruit']", "'fruit'"), "`command` is a list"),
            (least.replace("'fruit'", ""), "`command` begins with the name of a program"),
            (format!("{least}title = 'Fruit'"), "the type has `title`, and it takes only"),
            (format!("{least}fields.a = 'string'\nevents.a = {{}}"), "`a` is both a field and an"),
            (format!("{least}methods.eat = {{ run = 'x' }}"), "`methods.eat` has `run`"),
            (format!("{least}keys = {{ 'no key' = 'eat' }}"), "`keys.\"no key\"`: "),
            (format!("{least}keys = {{ G = 'a', 'shift+g' = 'b' }}"), "under another spelling too"),
            (
                format!("{}keys = {{ 'cmd+j' = 'fruit.down' }}", least.replace("rows", "shell")),
                "`keys.\"cmd+j\"` names a list's command",
            ),
            (format!("{least}run = 'ls'"), "`run` is the first command of a shell"),
            (format!("{}run = ' '", least.replace("rows", "shell")), "so it is not empty"),
            (format!("{}run = ['ls']", least.replace("rows", "shell")), "`run` is the line"),
            (format!("{least}run_on = 'devenv'"), "`run_on` is"),
            ("content = ".to_string(), "panes/fruit.toml: TOML parse error at line 1"),
        ] {
            let said = read("panes/fruit.toml", &text).unwrap_err();
            assert!(said.starts_with("panes/fruit.toml: ") && said.contains(wrong), "{said}");
        }
        assert!(read("panes/Fruit.toml", least).unwrap_err().contains("named by its file"));
    }
}
