use boon::{Compiler, Schemas};
use serde_json::json;

use super::*;

/// Every value that differs from `value` in one place: a part left out, or something else in it.
fn spoiled(value: &Json) -> Vec<Json> {
    let others =
        [json!(null), json!(true), json!(-1), json!(1.5), json!("."), json!([]), json!({})];
    let mut all: Vec<Json> = others.into_iter().filter(|other| other != value).collect();
    match value {
        Json::Object(parts) => {
            for (name, part) in parts {
                let mut without = parts.clone();
                without.remove(name);
                all.push(without.into());
                all.extend(spoiled(part).into_iter().map(|part| {
                    let mut with = parts.clone();
                    with.insert(name.clone(), part);
                    Json::Object(with)
                }));
            }
        }
        Json::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                all.extend(spoiled(item).into_iter().map(|item| {
                    let mut with = items.clone();
                    with[index] = item;
                    Json::Array(with)
                }));
            }
        }
        _ => {}
    }
    all
}

fn is_read(message: &Json) -> Result<(), String> {
    match read(message.to_string().as_bytes(), &Unknown::default())? {
        None => Err("it is not a message that Zeno knows".to_string()),
        Some(FromProgram::Page(page)) => page.answer.map(drop),
        Some(_) => Ok(()),
    }
}

/// The page's examples and what they leave out, so that every part of a message is in one.
fn examples() -> Vec<Json> {
    let page = conformance::repo_root().join("docs/cli/pane-programs.md");
    let page = std::fs::read_to_string(page).expect("the page is in the repo");
    let lines = page.lines().filter_map(|line| line.trim().strip_prefix("Program: "));
    let examples = lines.map(|line| serde_json::from_str::<Json>(line).expect("it is JSON"));
    let ours = |message: &Json| ["update", "page"].contains(&message["type"].as_str().unwrap());
    let mut examples: Vec<Json> = examples.filter(ours).collect();
    assert!(examples.len() > 8, "only {} examples are on the page", examples.len());
    let file = json!({
        "daemon": "d", "machine": "m", "path": "/a/fig", "kind": "directory", "size_bytes": 3,
    });
    let span = json!({
        "text": "fig", "fg": "blue", "bg": "#a42e80", "bold": true, "dim": false,
        "file": file, "link": "https://example.com",
    });
    let row = json!({ "spans": [span], "right": [span], "file": file, "link": "x:y" });
    examples.push(json!({
        "type": "update", "handled": 3, "focus": "fruit", "act": ["fruit.down"], "notice": "hi",
        "pieces": [{
            "type": "list", "id": "fruit", "source": "s", "asks": false, "max_items": 5,
            "selected": "selected", "filter": "filter", "top": "top", "follow": "follow",
            "height": 4, "wrap": false, "empty": "none",
            "columns": [{ "width": 3, "min": 2, "drop": 1, "align": "left", "cut": "start" }],
        }],
        "items": [{ "source": "s", "set": [
            { "key": file, "row": row, "text": "fig", "value": { "a": 1 } },
        ] }],
        "answers": [{ "call": 2, "unknown": "it went quiet" }],
    }));
    for state in ["not_connected", "failed"] {
        examples.push(json!({
            "type": "page", "ask": 4, "state": state, "error": "gone", "machine": "devenv",
            "total": 1, "matching": 1, "from": 0, "items": [], "generation": 2,
        }));
    }
    examples
}

#[test]
fn what_the_schema_refuses_is_refused() {
    let path = conformance::repo_root().join("proto/zeno_pane.schema.json");
    let schema = std::fs::read_to_string(path).expect("the schema is in the repo");
    let mut compiler = Compiler::new();
    let schema = serde_json::from_str(&schema).expect("the schema is JSON");
    compiler.add_resource("zeno:///pane.json", schema).expect("the schema has a URL");
    let mut schemas = Schemas::new();
    let from_program = compiler.compile("zeno:///pane.json#/$defs/FromProgram", &mut schemas);
    let from_program = from_program.unwrap_or_else(|wrong| panic!("{wrong:#}"));

    let mut refused = 0;
    for example in examples() {
        assert_eq!(is_read(&example), Ok(()), "{example}");
        assert!(schemas.validate(&example, from_program).is_ok(), "{example}");
        for spoiled in spoiled(&example) {
            if schemas.validate(&spoiled, from_program).is_err() {
                refused += 1;
                assert!(is_read(&spoiled).is_err(), "the schema refuses {spoiled}");
            }
        }
    }
    assert!(refused > 500, "only {refused} messages were not valid");
}

#[test]
fn an_error_says_where_and_a_name_that_zeno_does_not_know_is_noted() {
    let unknown = Unknown::default();
    let read = |message: Json| read(message.to_string().as_bytes(), &unknown);
    let line = |span: Json| {
        json!({ "type": "update", "handled": 1, "pieces": [
            { "type": "line", "row": { "spans": [] } },
            { "type": "line", "row": { "spans": [span] } },
        ] })
    };
    for (span, wrong) in [
        (json!({ "text": 5 }), "`pieces[1].row.spans[0].text` takes a string, and was given 5"),
        (json!({ "bold": true }), "`pieces[1].row.spans[0].text` is missing"),
        (json!("fig"), "`pieces[1].row.spans[0]` takes an object, and was given a string"),
    ] {
        assert_eq!(read(line(span)).unwrap_err(), wrong);
    }
    assert_eq!(unknown.take().len(), 0);

    read(line(json!({ "text": "fig", "colour": "red" }))).unwrap();
    assert!(read(json!({ "type": "dance" })).unwrap().is_none());
    let noted: Vec<String> = unknown.take().into_iter().collect();
    assert_eq!(noted, ["pieces[].row.spans[].colour", "the message `dance`"]);
}
