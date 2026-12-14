//! Whether the documentation this binary ships is all of the documentation there is.
//!
//! `include_str!` fails loudly on a file that is gone, and silently on a file nobody names: the
//! markdown sits in the repo, gets reviewed as prose, and is never embedded. So this walks
//! `docs/cli/` and fails on anything the binary cannot print - the same rule `corpus-lint`
//! applies to a corpus file no driver loads, for the same reason.

use std::collections::{BTreeMap, BTreeSet};

use muster_cli::{args, docs};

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
         somebody wrote, reviewed and shipped without, and `muster docs` is the only place \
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
        assert_eq!(printed, file.trim_end(), "`muster docs {name}` is not {path}");
    }
}

/// `muster docs plugins` sent readers to `muster docs configuration` while no such topic existed,
/// and the command exited 1. Every topic one document names must be one there is.
#[test]
fn every_topic_a_document_names_is_one_there_is() {
    let there: BTreeSet<&str> =
        docs::TOPICS.iter().map(|topic| topic.name).chain(["all"]).collect();
    for topic in docs::TOPICS {
        let mut rest = topic.text;
        while let Some(at) = rest.find("muster docs ") {
            rest = &rest[at + "muster docs ".len()..];
            let named: String =
                rest.chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
            if named.is_empty() {
                continue;
            }
            assert!(
                there.contains(named.as_str()),
                "the `{}` document sends its reader to `muster docs {named}`, which is no topic. \
                 There is {there:?}.",
                topic.name
            );
        }
    }
}

/// A copy of the skill outlives the `muster` it was copied from, so a verb or flag it taught could
/// go stale with nothing to say so. It may only point at the reference inside the binary.
#[test]
fn the_skill_names_no_command_but_the_docs() {
    let path = conformance::repo_root().join("extras/skill/SKILL.md");
    let skill = std::fs::read_to_string(&path).expect("the skill is in the repo");
    let mut named = BTreeSet::new();
    for command in skill.split("muster ").skip(1) {
        let Some(rest) = command.strip_prefix("docs") else {
            let taught = command.lines().next().unwrap_or_default();
            panic!("the skill teaches `muster {taught}`, which belongs in `muster docs`");
        };
        let topic: String = rest
            .trim_start_matches(' ')
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '-')
            .collect();
        assert!(
            topic.is_empty() || docs::topic(&topic).is_some(),
            "the skill sends its reader to `muster docs {topic}`, which is no topic"
        );
        named.insert(topic);
    }
    for topic in ["agents", "msg"] {
        assert!(named.contains(topic), "the skill does not name `muster docs {topic}`");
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
            "the `{}` document opens with {:?} rather than a heading. `muster docs all` runs \
             them together, so a document with no title is one nobody can tell from the one \
             before it.",
            topic.name,
            topic.text.lines().next().unwrap_or_default()
        );
        assert!(
            !topic.about.is_empty(),
            "the `{}` topic is listed under nothing, so `muster docs` gives no reason to open it",
            topic.name
        );
    }
}

#[test]
fn the_listing_names_every_document_and_the_refusal_does_too() {
    let listing = docs::listing();
    let refusal = docs::no_such_topic("oveview");
    for topic in docs::TOPICS {
        assert!(listing.contains(topic.name), "`muster docs` does not list `{}`", topic.name);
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
            "`muster docs all` left out `{}`, which makes it the one command here that quietly \
             answers less than it says",
            topic.name
        );
    }
}

/// What `muster <words>` prints, or why it refused.
fn printed(words: &[&str]) -> Result<String, String> {
    let argv: Vec<String> = words.iter().map(ToString::to_string).collect();
    match args::parse(&argv, &BTreeMap::new(), None) {
        Ok(args::Invocation { asking: args::Asking::Print(text), .. }) => Ok(text),
        Ok(_) => {
            Err(format!("`muster {}` asked for something other than printing", words.join(" ")))
        }
        Err(args::Failure::Refused(refusal)) => Err(refusal),
        Err(other) => Err(format!("{other:?}")),
    }
}

#[test]
fn the_api_schema_printed_is_the_schema_in_the_repo() {
    let path = conformance::repo_root().join("proto/muster_api.proto");
    let schema = std::fs::read_to_string(&path).expect("the API's schema is in the repo");
    let printed = printed(&["docs", "api", "--schema"]).expect("the schema prints");
    assert_eq!(
        printed,
        schema.trim_end(),
        "a client generated from `muster docs api --schema` must be generated from the schema the \
         daemon beside this binary speaks"
    );
}

#[test]
fn only_the_api_topic_has_a_schema() {
    for words in
        [&["docs", "--schema"][..], &["docs", "msg", "--schema"], &["docs", "all", "--schema"]]
    {
        let refused = printed(words).expect_err("only `api` has a schema");
        assert!(refused.contains("muster docs api --schema"), "{refused}");
    }
}

#[test]
fn the_plugin_and_all_topics_include_the_generated_lua_reference() {
    let reference = muster_lua::reference::render();
    let plugins = printed(&["docs", "plugins"]).expect("the plugin guide prints");
    assert!(plugins.ends_with(reference.trim_end()));
    let all = printed(&["docs", "all"]).expect("all docs print");
    assert_eq!(all.matches(&plugins).count(), 1);
}
