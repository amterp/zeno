//! What the omni bar ranks first. Cases live in corpus/conformance/omni_bar.json.

use conformance::{CaseError, Conformance, fields};
use serde_json::{Value, json};
use zeno_core::input::Action;
use zeno_core::omni_bar::{ActionCandidate, Hit, PaneCandidate, list_options, rank};
use zeno_core::plugin_prompt::{Pick, PickOption};

#[test]
fn omni_bar_conformance() {
    let corpus = Conformance::load("omni_bar.json");
    let ran = corpus.run(|given| {
        let query = given
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| CaseError::new("`query` is missing"))?;
        if given.get("options").is_some() {
            let pick = Pick {
                options: list(given, "options")?.iter().map(option).collect(),
                multiple: given.get("multiple") == Some(&json!(true)),
            };
            let listed = list_options(query, &pick);
            let hits: Vec<String> = listed
                .options
                .into_iter()
                .map(|index| format!("option:{}", pick.options[index].id))
                .collect();
            let highlighted = listed.highlighted.map(|row| json!(hits[row]));
            return Ok(fields([("hits", Some(json!(hits))), ("highlighted", highlighted)]));
        }
        let panes: Vec<PaneCandidate> = list(given, "panes")?.iter().map(pane).collect();
        let actions: Vec<ActionCandidate> = list(given, "actions")?
            .iter()
            .map(|action| ActionCandidate {
                name: text(action, "name"),
                title: text(action, "title"),
            })
            .collect();
        let hits: Vec<String> = rank(query, &panes, &actions)
            .into_iter()
            .map(|hit| match hit {
                Hit::Pane(index) => format!("pane:{}", panes[index].callsign),
                Hit::Action(index) => format!("action:{}", actions[index].name),
            })
            .collect();
        Ok(fields([("hits", Some(json!(hits)))]))
    });
    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// The actions the bar offers are every action but the ones that mean nothing from it: the
/// numbered chords, the two a text field takes, and opening the bar itself.
#[test]
fn the_bar_offers_every_action_but_its_own_and_the_contextual_ones() {
    let left_out: Vec<&str> = Action::ALL
        .into_iter()
        .filter(|action| !action.in_omni_bar())
        .map(Action::as_str)
        .filter(|name| !name.starts_with("numbered_chord_"))
        .collect();
    assert_eq!(left_out, ["omni_bar", "omni_bar_actions", "send_message", "close_conversation"]);
    assert!(!Action::NumberedChord(3).in_omni_bar());
    assert!(Action::ClearScreen.in_omni_bar());
}

fn list<'a>(given: &'a Value, key: &str) -> Result<&'a Vec<Value>, CaseError> {
    given
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| CaseError::new(format!("`{key}` is missing or not a list")))
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn pane(value: &Value) -> PaneCandidate {
    PaneCandidate {
        callsign: text(value, "callsign"),
        given_name: text(value, "given_name"),
        label: text(value, "label"),
        agent: text(value, "agent"),
        directory: text(value, "directory"),
        state: text(value, "state"),
        subtitle: text(value, "subtitle"),
        place: text(value, "place"),
    }
}

fn option(given: &Value) -> PickOption {
    match given.as_str() {
        Some(name) => PickOption::plain(name),
        None => PickOption {
            detail: text(given, "detail"),
            section: text(given, "section"),
            selected: given.get("selected") == Some(&json!(true)),
            ..PickOption::plain(text(given, "id"))
        },
    }
}
