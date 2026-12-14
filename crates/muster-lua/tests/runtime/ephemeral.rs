//! Ephemeral plugins: loaded for a while beside the pushed set, ended with a pane or at a time,
//! and kept nowhere.

use std::time::Duration;

use muster_lua::host::PluginId;
use muster_lua::loader::Layer;
use muster_lua::runtime::{Ephemeral, EphemeralRefused, MOST_EPHEMERAL};
use muster_lua::testing::FixturePane;

use crate::bench::{Bench, healthy, plugin, plugin_in};

const COUNTS: &str = "muster.on('pane.facts', function() \
    muster.store:set('heard', (muster.store:get('heard') or 0) + 1) \
    print('heard') end)";

fn watcher(name: &str) -> Ephemeral {
    Ephemeral {
        source: plugin_in(Layer::Ephemeral, name, COUNTS),
        owner_pane: None,
        expires_at_ms: None,
    }
}

fn id(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
}

fn ended(bench: &Bench, event: &str) -> Vec<(String, String)> {
    bench
        .logged(event)
        .into_iter()
        .map(|fields| (fields["plugin"].clone(), fields["why"].clone()))
        .collect()
}

#[test]
fn it_runs_beside_the_pushed_set_and_no_push_removes_it() {
    let mut bench = Bench::new();
    bench.load(&[healthy()]);
    let report = bench.runtime.load_ephemeral(watcher("watch")).unwrap();
    assert_eq!(report.layer, Layer::Ephemeral);
    assert_eq!(bench.logged("plugin.ephemeral.loaded").len(), 1);

    bench.load(&[plugin("other", "")]);
    bench.load(&[]);
    assert!(bench.loaded("watch"));
    assert!(!bench.loaded("other"));

    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(bench.printed(), ["heard"]);
    assert_eq!(bench.status("watch").layer, Layer::Ephemeral);
}

#[test]
fn it_takes_no_name_a_plugin_has_and_gives_its_own_up_to_one_that_arrives() {
    let mut bench = Bench::new();
    bench.load(&[healthy()]);
    assert_eq!(
        bench.runtime.load_ephemeral(watcher("healthy")),
        Err(EphemeralRefused::NameTaken(Layer::Local))
    );
    bench.runtime.load_ephemeral(watcher("watch")).unwrap();
    assert_eq!(
        bench.runtime.load_ephemeral(watcher("watch")),
        Err(EphemeralRefused::NameTaken(Layer::Ephemeral))
    );

    bench.load(&[healthy(), plugin("watch", "")]);
    assert_eq!(bench.status("watch").layer, Layer::Local);
    assert!(!bench.runtime.is_ephemeral(&id("watch")));
    assert_eq!(
        ended(&bench, "plugin.ephemeral.stopped"),
        [("watch".to_string(), "shadowed".to_string())]
    );
}

#[test]
fn only_so_many_run_at_once_and_one_that_fails_to_load_takes_no_place() {
    let mut bench = Bench::new();
    let broken = Ephemeral {
        source: plugin_in(Layer::Ephemeral, "broken", "error('no')"),
        ..watcher("broken")
    };
    let refused = bench.runtime.load_ephemeral(broken).unwrap_err();
    assert!(refused.explained(&id("broken")).contains("init.lua:1: no"), "{refused:?}");
    assert!(!bench.runtime.is_ephemeral(&id("broken")));
    assert!(bench.runtime.take_stopped().is_empty());

    for number in 0..MOST_EPHEMERAL {
        bench.runtime.load_ephemeral(watcher(&format!("watch_{number}"))).unwrap();
    }
    assert_eq!(bench.runtime.load_ephemeral(watcher("one_more")), Err(EphemeralRefused::Full));
    assert!(bench.runtime.stop_ephemeral(&id("watch_3")));
    bench.runtime.load_ephemeral(watcher("one_more")).unwrap();
    assert_eq!(bench.runtime.stop_all_ephemeral().len(), MOST_EPHEMERAL);
    assert!(!bench.loaded("one_more"));
}

#[test]
fn it_ends_when_its_pane_closes_for_good_and_not_before() {
    let mut bench = Bench::new();
    let unknown = Ephemeral { owner_pane: Some("id-heron".into()), ..watcher("watch") };
    assert_eq!(
        bench.runtime.load_ephemeral(unknown),
        Err(EphemeralRefused::UnknownPane("id-heron".into()))
    );
    let otter = bench.pane("otter");
    let tied = Ephemeral { owner_pane: Some(otter.id.clone()), ..watcher("watch") };
    bench.runtime.load_ephemeral(tied).unwrap();
    let status = bench.status("watch");
    assert_eq!((status.owner_pane.as_deref(), status.expires_at_ms), (Some("id-otter"), None));

    // No time ends a plugin that was given none.
    bench.advance(Duration::from_hours(24 * 30));
    bench.close(&otter);
    assert!(bench.loaded("watch"));
    bench.forget(&otter);
    assert!(!bench.loaded("watch"));
    assert_eq!(
        ended(&bench, "plugin.ephemeral.expired"),
        [("watch".to_string(), "pane_closed".to_string())]
    );
}

#[test]
fn it_ends_at_the_time_it_was_given() {
    let mut bench = Bench::new();
    let expires_at_ms = Some(bench.now_ms() + 60_000);
    bench.runtime.load_ephemeral(Ephemeral { expires_at_ms, ..watcher("watch") }).unwrap();
    assert_eq!(bench.status("watch").expires_at_ms, expires_at_ms);
    bench.advance(Duration::from_secs(59));
    assert!(bench.loaded("watch"));
    bench.advance(Duration::from_secs(2));
    assert!(!bench.loaded("watch"));
    assert_eq!(
        ended(&bench, "plugin.ephemeral.expired"),
        [("watch".to_string(), "ttl".to_string())]
    );
}

#[test]
fn nothing_of_it_is_saved_or_handed_on() {
    let mut bench = Bench::new();
    bench.load(&[healthy()]);
    bench.runtime.load_ephemeral(watcher("watch")).unwrap();
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    bench.advance(Duration::from_secs(5));
    bench.runtime.flush();
    let names = |saved: Vec<(muster_lua::host::PluginIdentity, Vec<u8>)>| -> Vec<String> {
        saved.into_iter().map(|(who, _)| who.name.to_string()).collect()
    };
    assert_eq!(names(bench.store.export()), ["healthy"]);
    assert_eq!(names(bench.runtime.export()), ["healthy"]);
    bench.runtime.stop_ephemeral(&id("watch"));
    assert_eq!(names(bench.store.export()), ["healthy"]);
}

#[test]
fn tied_to_a_pane_another_machine_runs_it_survives_close_and_ends_when_forgotten() {
    let mut bench = Bench::new();
    let far = bench.pane_like(FixturePane {
        callsign: "heron".into(),
        owned: false,
        machine: "devenv".into(),
        ..FixturePane::default()
    });
    let tied = Ephemeral { owner_pane: Some(far.id.clone()), ..watcher("watch") };
    bench.runtime.load_ephemeral(tied).unwrap();
    bench.close(&far);
    assert!(bench.loaded("watch"), "closing a reopenable far pane must not end its watcher");
    assert!(ended(&bench, "plugin.ephemeral.expired").is_empty());

    bench.forget(&far);
    assert!(!bench.loaded("watch"));
    assert_eq!(
        ended(&bench, "plugin.ephemeral.expired"),
        [("watch".to_string(), "pane_closed".to_string())]
    );
}

#[test]
fn a_close_whose_forgetting_goes_unreported_ends_the_watcher_and_keeps_what_plugins_saved() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', { scope = 'all' }, function(ev) \
           muster.pane(ev.pane):store():set('seen', true) end)",
    );
    let far = FixturePane {
        callsign: "heron".into(),
        owned: false,
        machine: "devenv".into(),
        ..FixturePane::default()
    };
    let heron = bench.pane_like(far.clone());
    bench.facts(&heron, serde_json::json!({ "subagents": 1 }));
    let tied = Ephemeral { owner_pane: Some(heron.id.clone()), ..watcher("watch") };
    bench.runtime.load_ephemeral(tied).unwrap();

    bench.close_reporting(&heron, false);
    assert!(!bench.loaded("watch"), "nothing will say when the pane is forgotten");

    bench.host.recorded().world.closed.clear();
    bench.pane_like(far);
    let kept = bench.stored("subject")["panes"][&heron.id].clone();
    assert_eq!(kept, serde_json::json!({ "seen": true }), "the pane was only closed");
}

#[test]
fn nothing_given_runs_while_plugins_that_are_not_built_in_are_off() {
    let mut bench = Bench::new();
    bench.runtime.disable_all_user();
    assert_eq!(bench.runtime.load_ephemeral(watcher("watch")), Err(EphemeralRefused::UserOff));
}

#[test]
fn turning_off_every_plugin_that_is_not_built_in_stops_it() {
    let mut bench = Bench::new();
    bench.runtime.load_ephemeral(watcher("watch")).unwrap();
    bench.runtime.disable_all_user();
    assert!(!bench.runtime.is_ephemeral(&id("watch")));
    assert_eq!(
        ended(&bench, "plugin.ephemeral.stopped"),
        [("watch".to_string(), "asked".to_string())]
    );
}
