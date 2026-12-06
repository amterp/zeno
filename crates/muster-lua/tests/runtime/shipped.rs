//! The built-in plugins this checkout ships, in `plugins/`: each one checks clean and its own
//! tests pass, so the gate runs every shipped plugin's decisions with no daemon.

use std::path::{Path, PathBuf};

use muster_lua::check::check;
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::testing;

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

/// The design's own `compaction` (`docs/contracts.md`, section 8.1) runs on this runtime and
/// passes the built-in plugin's tests, changed only where the design names a change.
#[test]
fn the_compaction_plugin_the_design_writes_passes_the_built_ins_tests() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugins/compaction");
    let source = PluginSource::from_path(&directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()));
    let checked = check(&source);
    assert!(checked.ok(), "{}", checked.render());
    let report = testing::run(&source);
    assert!(report.passed(), "{}", report.render());
}
