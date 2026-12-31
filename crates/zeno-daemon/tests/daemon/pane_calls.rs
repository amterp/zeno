//! Using a pane from another pane (`docs/pane-types.md`, section 8): hearing what its type tells
//! of. `test.row` keeps in the field `opens` how many times its code was started.

use api::event::Event;
use api::pane_type_event::What;

use crate::api_linked::until_machine;
use crate::pane_types::{TYPES, row};
use crate::plugins::saved_when;
use crate::support::*;

const MANIFEST: &str = "name = \"hears\"\nversion = \"1.0.0\"\napi = \"0.14\"\n";

const HEARS: &str = r#"
zeno.on("pane.type_event", function(ev) zeno.store:set("own", ev.field) end)
zeno.on("pane.type_event", { scope = "all" }, function(ev)
  if ev.field then zeno.store:set(ev.pane, { field = ev.field, revision = ev.revision }) end
end)
"#;

/// A daemon with the test types and a plugin that writes down what it hears of them.
fn hearing() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", HEARS)];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    Daemon::start_with_plugins_and_environment(binary, &[("hears", files)], &[TYPES])
}

fn told(client: &mut Api, pane: &str) -> (Option<api::Source>, api::PaneTypeEvent) {
    let event = client.event_matching(
        &format!("what the type of {pane} tells of"),
        |event| matches!(&event.event, Some(Event::PaneTypeEvent(told)) if told.pane == pane),
    );
    let Some(Event::PaneTypeEvent(told)) = event.event else { unreachable!() };
    (event.source, told)
}

#[test]
fn a_changed_field_is_told_of_on_this_daemon_and_on_a_linked_one() {
    let (near, far) = (hearing(), daemon_with(&[TYPES]));
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let _link = crate::linked::link(&near, &far, &mut following(&near), 1);
    // What a pane tells of before this is in the snapshot and is not told again.
    let far_machine = crate::api_linked::identity(&far);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    make(&mut near.connect(), row("here", in_new_tab("t1"), "hello"));
    let (source, here) = told(&mut client, "here");
    assert_eq!(here.what, Some(What::Field("opens".into())));
    assert_eq!(source.unwrap().daemon, crate::api_linked::identity(&near));

    make(&mut far.connect(), row("there", in_new_tab("t1"), "hello"));
    let (source, there) = told(&mut client, "there");
    assert_eq!(there.what, Some(What::Field("opens".into())));
    assert_eq!(source.unwrap().daemon, far_machine);

    let saved = saved_when(&near, "hears", "the plugin to hear of both", |saved| {
        ["here", "there"].iter().all(|pane| !saved["global"][pane].is_null())
    });
    for event in [here, there] {
        let heard = serde_json::json!({ "field": "opens", "revision": event.revision });
        assert_eq!(saved["global"][&event.pane], heard);
    }
}
