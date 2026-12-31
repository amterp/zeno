//! Pane types written in Lua, in a plugin a client pushes (`docs/pane-types.md`, section 4).

use proto::Outcome;
use proto::pane_request::Create;
use proto::session_request::PushedPlugin;
use serde_json::Value;

use crate::persistence::record;
use crate::pushed_plugins::{file, init_lua, pushed};
use crate::support::*;

/// The user plugin with `types`, each by its file's name in `panes/`.
fn with_types(types: &[(&str, &str)]) -> Vec<PushedPlugin> {
    let mut plugin = init_lua("");
    let files = types.iter().map(|(name, text)| file(&format!("panes/{name}.lua"), text));
    plugin.files.extend(files);
    vec![plugin]
}

fn of_type(pane: &str, r#type: &str) -> Create {
    Create { r#type: Some(r#type.to_string()), ..create(pane, in_new_tab(&format!("t-{pane}"))) }
}

/// Makes a pane once its type is there: a daemon reads the types of what it was just sent after it
/// has answered.
fn make_of_type(control: &mut Control, pane: &str, r#type: &str) {
    let what = format!("a pane of the type {type}", type = r#type);
    let made =
        || control.ask(create_request(of_type(pane, r#type))).answer.outcome() == Outcome::Done;
    until(&what, made, ());
}

fn refused_until(control: &mut Control, r#type: &str, saying: &str) {
    let what = format!("{type} to be refused, saying {saying}", type = r#type);
    let refused = || {
        let answer = control.ask(create_request(of_type("none", r#type))).answer;
        answer.outcome() != Outcome::Done && answer.reason.contains(saying)
    };
    until(&what, refused, ());
}

#[test]
fn a_type_in_a_plugin_makes_a_shell_of_that_type() {
    let daemon = daemon();
    let mut control = daemon.connect();
    pushed(
        &mut control,
        with_types(&[("plain", "return { content = 'shell' }"), ("broken", "return {")]),
        &Value::Null,
    );
    make_of_type(&mut control, "p1", "user.plain");
    let snapshot = snapshot(&mut control);
    let pane = record(&snapshot, "p1");
    let named = pane.r#type.clone().unwrap();
    assert_eq!((named.name.as_str(), named.source.as_str()), ("user.plain", "user"));
    assert!(matches!(pane.kind, Some(proto::pane::Kind::Terminal(_))), "{pane:?}");
    daemon.type_into("p1", "echo it-is-a-$((40 + 2))-shell");
    until_text(&mut control, "p1", "it-is-a-42-shell");

    refused_until(&mut control, "user.broken", "panes/broken.lua:1:");
    refused_until(&mut control, "user.gone", "no pane type");
    pushed(&mut control, vec![init_lua("nope(")], &Value::Null);
    refused_until(&mut control, "user.plain", "no pane type");
}
