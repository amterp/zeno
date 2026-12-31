//! `docs/cli/pane-type-guide.md` builds a plugin step by step. Every step has to load, check clean
//! and pass the tests that the page has given by then.

use std::collections::BTreeMap;

use zeno_lua::check::check;
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::testing;

const GUIDE: &str = include_str!("../../../../docs/cli/pane-type-guide.md");

/// Each fenced block with the file it is, which its first line names in a comment.
fn files(page: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut rest = page;
    while let Some((_, after)) = rest.split_once("\n```") {
        let (language, after) = after.split_once('\n').expect("a fence ends its line");
        let (block, after) = after.split_once("\n```").expect("a fenced block is closed");
        rest = after;
        let comment = match language {
            "lua" => "-- ",
            "toml" => "# ",
            other => panic!("the test does not know what to do with a block in {other:?}"),
        };
        let path = block.lines().next().and_then(|line| line.strip_prefix(comment));
        let path = path.unwrap_or_else(|| panic!("this block does not name its file:\n{block}"));
        files.push((path.to_string(), block.to_string()));
    }
    files
}

#[test]
fn every_step_of_the_pane_type_guide_works() {
    let mut plugin = BTreeMap::new();
    let mut passed = 0;
    for (path, text) in files(GUIDE) {
        plugin.insert(path.clone(), text);
        let manifest = plugin.get("plugin.toml").expect("the page starts with plugin.toml");
        let code: Vec<(&str, &str)> = plugin
            .iter()
            .filter(|(path, _)| *path != "plugin.toml")
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        if code.is_empty() {
            continue;
        }
        let source = PluginSource::in_memory(manifest, &code, Layer::Local)
            .unwrap_or_else(|error| panic!("after {path}: {error}"));
        let checked = check(&source);
        assert!(checked.ok(), "after {path}:\n{}", checked.render());
        if source.tests().next().is_some() {
            let report = testing::run(&source);
            assert!(report.passed(), "after {path}:\n{}", report.render());
            passed = report.passed_cases();
        }
    }
    assert!(passed > 0, "the page has no test for its plugin");
}
