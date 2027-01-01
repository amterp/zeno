//! Whether the documentation this binary ships is all of the documentation there is.
//!
//! `include_str!` fails loudly on a file that is gone, and silently on a file nobody names: the
//! markdown sits in the repo, gets reviewed as prose, and is never embedded. So this walks
//! `docs/cli/` and fails on anything the binary cannot print - the same rule `corpus-lint`
//! applies to a corpus file no driver loads, for the same reason.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zeno_cli::{args, docs};

/// Topics embedded from outside `docs/cli/`, by name and path from the repo's root.
const ELSEWHERE: [(&str, &str); 1] = [("configuration", "docs/configuration.md")];

#[test]
fn every_document_in_the_repo_is_one_this_binary_can_print() {
    let directory = conformance::repo_root().join("docs/cli");
    let on_disk: BTreeSet<String> = std::fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("{} could not be read: {error}", directory.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("md")))
        .filter_map(|path| path.file_stem().map(|name| name.to_string_lossy().into_owned()))
        .chain(ELSEWHERE.iter().map(|(name, _)| (*name).to_string()))
        .collect();
    let embedded: BTreeSet<String> =
        docs::TOPICS.iter().map(|topic| topic.name.to_string()).collect();

    assert_eq!(
        on_disk, embedded,
        "docs/cli/ and the topics in docs.rs disagree. A file nobody names is documentation \
         somebody wrote, reviewed and shipped without, and `zeno docs` is the only place \
         anybody would look for it."
    );
    assert!(!embedded.is_empty(), "an empty topic list would pass every check above");
}

#[test]
fn a_topic_from_outside_docs_cli_prints_its_file() {
    for (name, path) in ELSEWHERE {
        let file = std::fs::read_to_string(conformance::repo_root().join(path))
            .unwrap_or_else(|error| panic!("{path} could not be read: {error}"));
        let printed = printed(&["docs", name]).unwrap_or_else(|why| panic!("{why}"));
        assert_eq!(printed, file.trim_end(), "`zeno docs {name}` is not {path}");
    }
}

/// `zeno docs plugins` sent readers to `zeno docs configuration` while no such topic existed,
/// and the command exited 1. Every topic one document names must be one there is.
#[test]
fn every_topic_a_document_names_is_one_there_is() {
    let there: BTreeSet<&str> =
        docs::TOPICS.iter().map(|topic| topic.name).chain(["all"]).collect();
    for topic in docs::TOPICS {
        let mut rest = topic.text;
        while let Some(at) = rest.find("zeno docs ") {
            rest = &rest[at + "zeno docs ".len()..];
            let named: String =
                rest.chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
            if named.is_empty() {
                continue;
            }
            assert!(
                there.contains(named.as_str()),
                "the `{}` document sends its reader to `zeno docs {named}`, which is no topic. \
                 There is {there:?}.",
                topic.name
            );
        }
    }
}

/// A copy of the skill outlives the `zeno` it was copied from, so a verb or flag it taught could
/// go stale with nothing to say so. It may only point at the reference inside the binary.
#[test]
fn the_skill_names_no_command_but_the_docs() {
    let path = conformance::repo_root().join("extras/skill/SKILL.md");
    let skill = std::fs::read_to_string(&path).expect("the skill is in the repo");
    let mut named = BTreeSet::new();
    for command in skill.split("zeno ").skip(1) {
        let Some(rest) = command.strip_prefix("docs") else {
            let taught = command.lines().next().unwrap_or_default();
            panic!("the skill teaches `zeno {taught}`, which belongs in `zeno docs`");
        };
        let topic: String = rest
            .trim_start_matches(' ')
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '-')
            .collect();
        assert!(
            topic.is_empty() || docs::topic(&topic).is_some(),
            "the skill sends its reader to `zeno docs {topic}`, which is no topic"
        );
        named.insert(topic);
    }
    for topic in ["agents", "msg"] {
        assert!(named.contains(topic), "the skill does not name `zeno docs {topic}`");
    }
}

#[test]
fn every_document_says_something_and_says_what_it_is() {
    for topic in docs::TOPICS {
        assert!(
            topic.text.len() > 200,
            "the `{}` document is {} bytes, which is a stub rather than an answer",
            topic.name,
            topic.text.len()
        );
        assert!(
            topic.text.starts_with("# "),
            "the `{}` document opens with {:?} rather than a heading. `zeno docs all` runs \
             them together, so a document with no title is one nobody can tell from the one \
             before it.",
            topic.name,
            topic.text.lines().next().unwrap_or_default()
        );
        assert!(
            !topic.about.is_empty(),
            "the `{}` topic is listed under nothing, so `zeno docs` gives no reason to open it",
            topic.name
        );
    }
}

#[test]
fn the_listing_names_every_document_and_the_refusal_does_too() {
    let listing = docs::listing();
    let refusal = docs::no_such_topic("oveview");
    for topic in docs::TOPICS {
        assert!(listing.contains(topic.name), "`zeno docs` does not list `{}`", topic.name);
        assert!(
            refusal.contains(topic.name),
            "a mistyped topic is refused without mentioning `{}`, so whoever typed it has to \
             guess again",
            topic.name
        );
    }
}

#[test]
fn all_of_them_is_all_of_them() {
    let everything = docs::everything();
    for topic in docs::TOPICS {
        assert!(
            everything.contains(topic.text.trim_end()),
            "`zeno docs all` left out `{}`, which makes it the one command here that quietly \
             answers less than it says",
            topic.name
        );
    }
}

/// What `zeno <words>` prints, or why it refused.
fn printed(words: &[&str]) -> Result<String, String> {
    let argv: Vec<String> = words.iter().map(ToString::to_string).collect();
    match args::parse(&argv, &BTreeMap::new(), None) {
        Ok(args::Invocation { asking: args::Asking::Print(text), .. }) => Ok(text),
        Ok(_) => Err(format!("`zeno {}` asked for something other than printing", words.join(" "))),
        Err(args::Failure::Refused(refusal)) => Err(refusal),
        Err(other) => Err(format!("{other:?}")),
    }
}

#[test]
fn the_api_schema_printed_is_the_schema_in_the_repo() {
    let path = conformance::repo_root().join("proto/zeno_api.proto");
    let schema = std::fs::read_to_string(&path).expect("the API's schema is in the repo");
    let printed = printed(&["docs", "api", "--schema"]).expect("the schema prints");
    assert_eq!(
        printed,
        schema.trim_end(),
        "a client generated from `zeno docs api --schema` must be generated from the schema the \
         daemon beside this binary speaks"
    );
}

#[test]
fn the_pane_program_schema_printed_is_the_schema_in_the_repo() {
    let path = conformance::repo_root().join("proto/zeno_pane.schema.json");
    let schema = std::fs::read_to_string(&path).expect("the schema is in the repo");
    let printed = printed(&["docs", "pane-programs", "--schema"]).expect("the schema prints");
    assert_eq!(printed, schema.trim_end());
}

/// A schema that refuses the names it does not know, so that a misspelled one in an example
/// fails. The one Zeno ships allows them, as both sides ignore what they have not heard of.
fn without_unknown_names(schema: &mut Value) {
    match schema {
        Value::Object(parts) => {
            parts.values_mut().for_each(without_unknown_names);
            if parts.get("type") == Some(&json!("object")) && parts.contains_key("properties") {
                parts.entry("additionalProperties").or_insert(json!(false));
            }
        }
        Value::Array(parts) => parts.iter_mut().for_each(without_unknown_names),
        _ => {}
    }
}

#[test]
fn every_message_on_the_pane_program_page_is_valid() {
    let mut schema: Value =
        serde_json::from_str(docs::PANE_PROGRAM_SCHEMA).expect("the schema is JSON");
    without_unknown_names(&mut schema);
    let mut compiler = boon::Compiler::new();
    compiler.add_resource("zeno:///pane.json", schema).expect("the schema has a URL");
    let mut schemas = boon::Schemas::new();
    let mut messages = |def: &str| {
        compiler
            .compile(&format!("zeno:///pane.json#/$defs/{def}"), &mut schemas)
            .unwrap_or_else(|wrong| panic!("{def}: {wrong:#}"))
    };
    let (to_program, from_program) = (messages("ToProgram"), messages("FromProgram"));

    let page = docs::topic("pane-programs").expect("the page is a topic").text;
    let mut checked = 0;
    for line in page.lines().map(str::trim) {
        let (message, of) = match (line.strip_prefix("Zeno: "), line.strip_prefix("Program: ")) {
            (Some(message), _) => (message, to_program),
            (_, Some(message)) => (message, from_program),
            _ => continue,
        };
        let value = serde_json::from_str(message).unwrap_or_else(|wrong| panic!("{line}: {wrong}"));
        if let Err(wrong) = schemas.validate(&value, of) {
            panic!("{line}\n{wrong:#}");
        }
        checked += 1;
    }
    assert!(checked > 30, "only {checked} messages were found on the page");
}

#[test]
fn only_two_topics_have_a_schema() {
    for words in
        [&["docs", "--schema"][..], &["docs", "msg", "--schema"], &["docs", "all", "--schema"]]
    {
        let refused = printed(words).expect_err("these topics have no schema");
        assert!(refused.contains("zeno docs api --schema"), "{refused}");
        assert!(refused.contains("zeno docs pane-programs --schema"), "{refused}");
    }
}

#[test]
fn the_plugin_and_all_topics_include_the_generated_lua_reference() {
    let reference = zeno_lua::reference::render();
    let plugins = printed(&["docs", "plugins"]).expect("the plugin guide prints");
    assert!(plugins.ends_with(reference.trim_end()));
    let all = printed(&["docs", "all"]).expect("all docs print");
    assert_eq!(all.matches(&plugins).count(), 1);
}

/// What `zeno-daemon session-start` tells every agent that starts in a pane. It names verbs and
/// flags outright, as the skill may not, because it ships inside the build it describes; this
/// holds it to that build, so a renamed verb or flag fails here rather than in every session.
#[test]
fn every_command_the_session_start_text_names_is_one_this_zeno_has() {
    let path = conformance::repo_root().join("crates/zeno-daemon/src/session_start.md");
    let text = std::fs::read_to_string(&path).expect("the session-start text is in the repo");
    let grammar = args::grammar();
    let mut checked = 0;
    for span in text.split('`').skip(1).step_by(2) {
        let Some(rest) = span.strip_prefix("zeno ") else { continue };
        let words: Vec<&str> = rest.split_whitespace().collect();
        if words.first() == Some(&"docs") {
            if let Some(topic) = words.get(1) {
                assert!(docs::topic(topic).is_some(), "`{span}` names no topic");
            }
            checked += 1;
            continue;
        }
        let mut command = &grammar;
        let mut depth = 0;
        for word in &words {
            match command.find_subcommand(word) {
                Some(sub) => {
                    command = sub;
                    depth += 1;
                }
                None => break,
            }
        }
        if depth == 0 {
            built_in_plugin_declares(&words, span);
            checked += 1;
            continue;
        }
        if let Some(next) = words.get(depth) {
            let literal = !next.starts_with(['-', '<', '@']);
            assert!(
                !(literal && command.has_subcommands()),
                "`{span}`: `zeno {}` has no subcommand `{next}`",
                command.get_name()
            );
        }
        for flag in words.iter().filter_map(|word| word.strip_prefix("--")) {
            let known = command
                .get_arguments()
                .chain(grammar.get_arguments())
                .any(|argument| argument.get_long() == Some(flag));
            assert!(
                known,
                "`{span}` gives `--{flag}`, which `zeno {}` does not take",
                command.get_name()
            );
        }
        checked += 1;
    }
    assert!(checked > 10, "only {checked} commands were found in {}", path.display());
}

/// A command a built-in Lua plugin declares, such as `zeno watch`, is not in the CLI's own
/// grammar. Its declaration is read as text, which is enough to catch a verb or flag renamed in
/// the plugin.
fn built_in_plugin_declares(words: &[&str], span: &str) {
    let command = words[0];
    let path = conformance::repo_root().join(format!("plugins/{command}/init.lua"));
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("`{span}` names no command `zeno` or a built-in plugin has"));
    assert!(
        source.contains(&format!("zeno.command(\"{command}\"")),
        "`{span}`: {} declares no `{command}` command",
        path.display()
    );
    for word in &words[1..] {
        let declared = match word.strip_prefix("--") {
            Some(flag) => {
                source.contains(&format!("[\"{flag}\"] ="))
                    || source.contains(&format!(" {flag} ="))
            }
            None if word.starts_with('<') => true,
            None => source.contains(&format!(" {word} = {{")),
        };
        assert!(declared, "`{span}`: {} declares no `{word}`", path.display());
    }
}

/// Each harness plugin carries the skill so that installing or refreshing the adapter installs it
/// too. A copy that drifted from `extras/skill/SKILL.md` would teach one harness something the
/// others are not told.
#[test]
fn every_plugins_copy_of_the_skill_is_the_skill() {
    let root = conformance::repo_root();
    let skill = std::fs::read_to_string(root.join("extras/skill/SKILL.md")).unwrap();
    for harness in ["claude", "codex", "agy"] {
        let path = root.join(format!("extras/harnesses/{harness}/plugin/skills/zeno/SKILL.md"));
        let copy = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} could not be read: {error}", path.display()));
        assert_eq!(copy, skill, "{} is not extras/skill/SKILL.md: copy it again", path.display());
    }
}
