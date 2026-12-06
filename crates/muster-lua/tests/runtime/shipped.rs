//! The built-in plugins this checkout ships, in `plugins/`: each one checks clean and its own
//! tests pass, so the gate runs every shipped plugin's decisions with no daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;

use muster_lua::check::check;
use muster_lua::host::PaneState;
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::runtime::{Call, Caller};
use muster_lua::testing::{self, FixturePane};
use muster_verbs::Ending;

use crate::bench::Bench;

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

fn queued_wake() -> (Bench, Call, u64) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/wake");
    let source = PluginSource::from_dir(&path, Layer::Builtin).unwrap();
    let mut bench = Bench::new();
    bench.load(&[source]);
    let pane = bench.pane_like(FixturePane {
        callsign: "otter".into(),
        harness: Some("claude".into()),
        state: PaneState::Idle,
        ..FixturePane::default()
    });
    let mut call = Call::from(Caller::Cli);
    call.pane = Some(pane.id);
    let argv = ["wake", "--in", "1s", "--prompt", "finish the build"].map(String::from);
    let reply = bench.runtime.run_command(&argv, &call);
    assert_eq!(reply.exit, 0, "{}", reply.stderr);
    bench.host.recorded().now_ms = bench.now_ms() + 1001;
    bench.advance(Duration::from_millis(1001));
    let submission = {
        let recorded = bench.host.recorded();
        let [line] = recorded.submissions.as_slice() else { panic!("{:?}", recorded.submissions) };
        line.id
    };
    (bench, call, submission)
}

#[test]
fn a_wake_does_not_report_failure_while_its_line_finishes() {
    let (mut bench, call, submission) = queued_wake();
    // The daemon gives a line already being typed time to report its outcome.
    bench.advance(Duration::from_mins(30));
    assert_eq!(bench.host.recorded().submissions.len(), 1);
    assert!(bench.host.recorded().cancelled.is_empty());
    let list = ["wake", "list"].map(String::from);
    let listed = bench.runtime.run_command(&list, &call);
    assert_eq!(listed.json.unwrap()["wakes"].as_array().unwrap().len(), 1);

    bench.finish(submission, Ending::done());
    bench.advance(Duration::from_millis(1));
    let listed = bench.runtime.run_command(&list, &call);
    assert!(listed.stdout.contains("No pending wakes."), "{listed:?}");
    assert_eq!(bench.host.recorded().submissions.len(), 1);
}

#[test]
fn an_unanswered_wake_repeats_the_use_that_can_still_answer() {
    let (mut bench, call, _) = queued_wake();
    bench.advance(Duration::from_mins(30));
    let ended = {
        let mut recorded = bench.host.recorded();
        recorded.now_ms = bench.now_ms();
        recorded.deadlines();
        recorded.completions.pop_front().expect("the daemon gave up waiting for the line")
    };
    bench.runtime.deliver(ended);
    bench.advance(Duration::from_secs(30));
    let repeated = {
        let recorded = bench.host.recorded();
        assert!(recorded.forgotten.is_empty());
        let [_, line] = recorded.submissions.as_slice() else {
            panic!("{:?}", recorded.submissions);
        };
        line.id
    };

    bench.finish(repeated, Ending::done().again());
    bench.advance(Duration::from_millis(1));
    let list = ["wake", "list"].map(String::from);
    let listed = bench.runtime.run_command(&list, &call);
    assert!(listed.stdout.contains("No pending wakes."), "{listed:?}");
    assert_eq!(bench.host.recorded().submissions.len(), 2);
}
