//! A plugin is its name and where it came from: one that replaces another of its name shares
//! nothing with it (`docs/contracts.md`, section 5.1).

use std::time::Duration;

use muster_lua::host::{Kind, PluginId, PluginIdentity};
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::store::{Stored, StoredTimer};
use muster_verbs::Ending;
use serde_json::json;

use crate::bench::{Bench, local, plugin, plugin_in};

/// Says what it remembers as it loads, asks to clear the pane under one name whoever runs it, and
/// says every ending, answer and timer it hears.
const SAYS: &str = "
    print('remembers ' .. tostring(muster.store:get('who')))
    muster.on('resync', function()
      local asked = muster.pane('otter'):clear{ operation = 'clear' }
      print(asked.outcome or 'asked')
    end)
    muster.on('intent.ended', function(ev) print('ended ' .. ev.outcome) end)
    muster.on('banner.answered', function(ev) print('answered ' .. ev.entry) end)
    muster.on('timer', function(ev) print('timer ' .. ev.key) end)";

fn keeping(layer: Layer, who: &str) -> PluginSource {
    plugin_in(layer, "subject", &format!("{SAYS} muster.store:set('who', '{who}')"))
}

fn packaged(repository: &str) -> PluginSource {
    PluginSource {
        repository: repository.to_string(),
        replaces: vec!["subject".to_string()],
        ..keeping(Layer::Package, repository)
    }
}

fn identity(source: &str) -> PluginIdentity {
    PluginIdentity { source: source.to_string(), ..local("subject") }
}

fn said(bench: &Bench) -> Vec<String> {
    let said = bench.printed();
    bench.log.lock().unwrap().clear();
    said
}

#[test]
fn a_package_that_replaces_a_built_in_plugin_shares_nothing_with_it() {
    let mut bench = Bench::new();
    let built_in = keeping(Layer::Builtin, "built-in");
    bench.load(std::slice::from_ref(&built_in));
    let otter = bench.pane("otter");
    bench.tell(Kind::Resync);
    let asked = bench.host.recorded().submissions[0].id;
    bench.runtime.flush();
    let kept = bench.store.file(&identity("builtin")).unwrap();
    assert_eq!(said(&bench), ["remembers nil", "asked"]);

    bench.load(&[built_in.clone(), packaged("a")]);
    bench.tell(Kind::Resync);
    assert_eq!(said(&bench), ["remembers nil", "asked"], "its own try, under the same name");
    bench.finish(asked, Ending::done());
    bench.answer(&identity("builtin"), &otter, 2);
    bench.runtime.ask_banner_answers();
    bench.runtime.flush();
    assert_eq!(said(&bench), [""; 0], "what the built-in plugin is told, the package's is not");
    assert_eq!(bench.store.file(&identity("builtin")).unwrap(), kept, "nor is its store written");

    bench.load(&[built_in]);
    bench.tell(Kind::Resync);
    let its_own = ["remembers built-in", "answered 2", "done"];
    assert_eq!(said(&bench), its_own, "it has its own again");
}

#[test]
fn two_packages_with_a_plugin_of_one_name_have_stores_of_their_own() {
    let mut bench = Bench::new();
    bench.load(&[packaged("a")]);
    bench.load(&[packaged("b")]);
    bench.load(&[packaged("a")]);
    assert_eq!(said(&bench), ["remembers nil", "remembers nil", "remembers a"]);
}

/// What a Muster that knew plugins by name alone left, as its file.
fn left_by_name() -> Stored {
    let mut stored = Stored::empty(&identity(""));
    stored.global.insert("who".into(), json!("an older Muster"));
    stored.timers.push(StoredTimer { key: "due".into(), at_ms: 1, pane: None, data: json!(null) });
    stored
}

#[test]
fn state_kept_under_a_name_alone_goes_to_its_heir_with_its_timers() {
    let mut bench = Bench::new();
    bench.store.write_file(&identity(""), left_by_name().encode());
    bench.runtime.adopt(&[identity("local")]);
    bench.load(&[plugin("subject", SAYS)]);
    bench.advance(Duration::from_secs(1));
    assert_eq!(said(&bench), ["remembers an older Muster", "timer due"]);
    assert_eq!(bench.stored("subject")["source"], "local");
}

/// A try in flight when the state was adopted is still the plugin's: forgotten, it could be made
/// a second time.
#[test]
fn an_operation_kept_under_a_name_alone_goes_to_its_heir() {
    let unknown = packaged("");
    let mut bench = Bench::new();
    bench.load(std::slice::from_ref(&unknown));
    bench.pane("otter");
    bench.tell(Kind::Resync);
    let asked = bench.host.recorded().submissions[0].id;
    assert_eq!(said(&bench), ["remembers nil", "asked"]);

    // The push that names the package's repository comes while its plugin runs.
    bench.runtime.adopt(&[identity("package:a")]);
    bench.load(&[PluginSource { repository: "a".to_string(), ..unknown }]);
    bench.tell(Kind::Resync);
    assert_eq!(said(&bench), ["remembers ", "asked"]);
    assert_eq!(bench.host.recorded().submissions.len(), 1, "the try is not made again");
    bench.finish(asked, Ending::done());
    assert_eq!(said(&bench), ["ended done"]);
    assert!(bench.store.file(&identity("")).is_none());
}

/// A built-in plugin runs when a package plugin that ran without its repository, and so on the
/// state kept under the name alone, is removed. It loads again on that state, rather than saving
/// over it what it had.
#[test]
fn a_copy_that_runs_when_it_takes_state_kept_under_a_name_alone_loads_again_on_it() {
    let mut bench = Bench::new();
    let built_in = keeping(Layer::Builtin, "built-in");
    bench.load(std::slice::from_ref(&built_in));
    bench.store.write_file(&identity(""), left_by_name().encode());
    bench.runtime.adopt(&[identity("builtin")]);
    bench.load(std::slice::from_ref(&built_in));
    bench.advance(Duration::from_secs(1));
    assert_eq!(said(&bench), ["remembers nil", "remembers an older Muster", "timer due"]);
    assert_eq!(bench.stored("subject")["source"], "builtin");
}

/// A copy whose save failed as it unloaded is the heir again, beside a copy that ran under the
/// name alone and stored nothing: there is nothing to take, and it keeps what it had.
#[test]
fn an_heir_keeps_what_it_could_not_save_when_there_is_nothing_to_take() {
    let mut bench = Bench::new();
    let known = packaged("a");
    bench.load(std::slice::from_ref(&known));
    bench.store.fail_saves(true);
    let unknown = PluginSource {
        replaces: vec!["subject".to_string()],
        ..plugin_in(Layer::Package, "subject", SAYS)
    };
    bench.load(&[unknown]);
    bench.store.fail_saves(false);
    bench.runtime.adopt(&[identity("package:a")]);
    bench.load(&[known]);
    assert_eq!(said(&bench), ["remembers nil", "remembers nil", "remembers a"]);
}

/// On a read-only disk the heir cannot take the state kept under its name alone. It runs on that
/// state where it is, so what it does then is what a later load takes, rather than what that
/// state replaces.
#[test]
fn an_heir_that_cannot_take_state_kept_under_a_name_alone_yet_runs_on_it_there() {
    let mut bench = Bench::new();
    let heir = plugin("subject", &format!("{SAYS} muster.store:set('who', 'the heir')"));
    bench.store.write_file(&identity(""), left_by_name().encode());
    bench.store.fail_saves(true);
    bench.runtime.adopt(&[identity("local")]);
    bench.load(std::slice::from_ref(&heir));
    let carried: Vec<PluginIdentity> =
        bench.runtime.export().into_iter().map(|(who, _)| who).collect();
    assert_eq!(carried, [identity("")], "a handoff carries it where a successor takes it from");

    bench.store.fail_saves(false);
    bench.runtime.adopt(&[identity("local")]);
    bench.load(&[heir]);
    assert_eq!(said(&bench), ["remembers an older Muster", "remembers the heir"]);
    assert_eq!(bench.stored("subject")["source"], "local");
}

/// The copy that ran on the state kept under the name alone, while it could not take it, made
/// that state its own. A package that replaces it meanwhile runs on a store of its own, and the
/// copy has what it did when it runs again.
#[test]
fn a_replacement_does_not_take_what_a_copy_ran_on_under_the_name_alone() {
    let mut bench = Bench::new();
    let built_in = keeping(Layer::Builtin, "built-in");
    bench.store.write_file(&identity(""), left_by_name().encode());
    bench.store.fail_saves(true);
    bench.runtime.adopt(&[identity("builtin")]);
    bench.load(std::slice::from_ref(&built_in));
    bench.runtime.adopt(&[identity("package:a")]);
    bench.load(&[built_in.clone(), packaged("a")]);

    bench.store.fail_saves(false);
    bench.runtime.adopt(&[identity("builtin")]);
    bench.load(&[built_in]);
    let said = said(&bench);
    assert_eq!(said, ["remembers an older Muster", "remembers nil", "remembers built-in"]);
}

/// Adopting can fail, as on a full disk, and is tried again at the next load. Until then the
/// state kept under the name alone is the installed copy's.
#[test]
fn forgetting_keeps_state_kept_under_a_name_alone_while_a_copy_is_installed() {
    let mut bench = Bench::new();
    bench.load(&[plugin("subject", SAYS)]);
    bench.store.write_file(&identity(""), left_by_name().encode());
    let refused = bench.runtime.forget(&identity("").name, &[]).unwrap_err();
    assert!(refused.contains("is installed"), "{refused}");
    assert!(bench.store.file(&identity("")).is_some());
}

/// What a removed copy claimed under the name alone is that copy's, which no installed copy takes.
#[test]
fn forgetting_deletes_what_a_removed_copy_claimed_under_a_name_alone() {
    let mut bench = Bench::new();
    bench.load(&[plugin("subject", SAYS)]);
    let claimed = Stored { source: "package:a".to_string(), ..left_by_name() };
    bench.store.write_file(&identity(""), claimed.encode());
    bench.runtime.forget(&identity("").name, &[]).unwrap();
    assert!(bench.store.file(&identity("")).is_none());
}

#[test]
fn what_is_addressed_to_a_name_alone_is_for_the_copy_that_runs() {
    let running = identity("package:a");
    assert!(identity("").is_for(&running));
    assert!(identity("package:a").is_for(&running));
    assert!(!identity("package:b").is_for(&running));
    let other = PluginIdentity::named(PluginId::new("other").unwrap());
    assert!(!other.is_for(&running));
}
