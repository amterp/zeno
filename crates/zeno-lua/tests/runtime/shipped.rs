//! The built-in plugins this checkout ships, in `plugins/`: each one checks clean and its own
//! tests pass, so the gate runs every shipped plugin's decisions with no daemon.

use std::path::{Path, PathBuf};

use zeno_lua::check::check;
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::testing;

fn shipped() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut directories: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("{} could not be read: {error}", root.display()))
        .map(|entry| entry.expect("plugins/ lists").path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();
    assert!(!directories.is_empty(), "no built-in plugin found in {}", root.display());
    directories
}

#[test]
fn the_shipped_plugins_and_budget_example_load_and_pass_their_tests() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins");
    let builtin = shipped().into_iter().map(|directory| (directory, Layer::Builtin));
    for (directory, layer) in builtin.chain([(fixtures.join("budget"), Layer::Local)]) {
        let source = PluginSource::from_dir(&directory, layer)
            .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
        let checked = check(&source);
        assert!(checked.ok(), "{}", checked.render());
        let report = testing::run(&source);
        assert!(report.passed(), "{}:\n{}", directory.display(), report.render());
    }
}

/// A plugin whose pane types Zeno's own code knew could do what a copy of it under another name
/// cannot.
#[test]
fn no_code_of_zeno_names_a_pane_type_that_a_plugin_ships() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let types: Vec<String> = shipped()
        .iter()
        .flat_map(|plugin| {
            let name = plugin.file_name().unwrap().to_string_lossy().into_owned();
            files_under(&plugin.join("panes"))
                .into_iter()
                .map(move |file| format!("{name}.{}", file.file_stem().unwrap().to_string_lossy()))
        })
        .collect();
    assert!(!types.is_empty(), "no shipped plugin has a pane type");

    let sources =
        ["crates/zeno-core/src", "crates/zeno-daemon/src", "crates/zeno-seam/src", "Sources"];
    let files: Vec<PathBuf> =
        sources.iter().flat_map(|source| files_under(&root.join(source))).collect();
    assert!(files.len() > 100, "only {} files of source were found", files.len());
    for file in files {
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
        let code = text.split("#[cfg(test)]\nmod tests").next().unwrap_or_default();
        for line in code.lines().filter(|line| !line.trim_start().starts_with("//")) {
            let named = types.iter().find(|name| line.contains(name.as_str()));
            assert!(named.is_none(), "{}: {line}", file.display());
        }
    }
}

fn files_under(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let paths = entries.map(|entry| entry.unwrap().path());
    paths.flat_map(|path| if path.is_dir() { files_under(&path) } else { vec![path] }).collect()
}
