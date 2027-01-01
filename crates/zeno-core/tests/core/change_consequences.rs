//! What a change obliges its readers to do. Cases and reasoning live in
//! corpus/conformance/change-consequences.json.
//!
//! These used to be `match` arms inside the seam, where the only way to reach them was a
//! process-global session that permits one test. Being unreachable is why one of them was
//! wrong for as long as it was.

use conformance::{CaseError, Conformance, fields};
use serde_json::{Value, json};
use zeno_core::AgentState;
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::mirror::{Change, Restored};

#[test]
fn change_consequences_conformance() {
    let corpus = Conformance::load("change-consequences.json");

    let ran = corpus.run(|given| {
        let change = read_change(given)?;
        Ok(fields([
            ("movesStructure", Some(json!(change.moves_structure()))),
            ("republishes", Some(json!(change.republishes()))),
            (
                "announcesAgentState",
                Some(match change.announces_agent_state() {
                    Some(pane) => json!(pane.to_string()),
                    None => Value::Null,
                }),
            ),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn every_change_is_in_the_corpus() {
    // A variant added to `Change` and not here is a change whose consequences nobody
    // decided - and the default a reader falls into is `movesStructure`, which is the
    // expensive answer rather than the wrong one. Silence is the failure mode either way.
    let corpus = Conformance::load("change-consequences.json");
    let covered: Vec<&str> = corpus
        .cases
        .iter()
        .filter_map(|case| case.given.get("change").and_then(Value::as_str))
        .collect();

    for kind in [
        "paneAdded",
        "paneRemoved",
        "agentStateChanged",
        "finishedUnseen",
        "paneRelabelled",
        "agentDescribed",
        "tabAdded",
        "tabRelabelled",
        "tabRemoved",
        "layoutChanged",
        "restored",
        "pasteHeld",
        "rang",
        "notified",
        "progressChanged",
        "paneAsks",
    ] {
        assert!(
            covered.contains(&kind),
            "no corpus case gives a `{kind}`, so nothing pins what it obliges a reader to do"
        );
    }
}

fn read_change(given: &Value) -> Result<Change, CaseError> {
    let text = |key: &str| -> Result<String, CaseError> {
        given
            .get(key)
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| CaseError::new(format!("the case has no `{key}`")))
    };
    Ok(match text("change")?.as_str() {
        "paneAdded" => Change::PaneAdded(PaneId::new(text("pane")?)),
        "paneRemoved" => {
            Change::PaneRemoved { pane: PaneId::new(text("pane")?), called: None, closing: None }
        }
        "agentStateChanged" => Change::AgentStateChanged {
            pane: PaneId::new(text("pane")?),
            from: AgentState::from_backend(&text("from")?),
            to: AgentState::from_backend(&text("to")?),
        },
        "finishedUnseen" => Change::FinishedUnseen {
            pane: PaneId::new(text("pane")?),
            unseen: given.get("unseen").and_then(Value::as_bool).unwrap_or_default(),
        },
        "paneRelabelled" => Change::PaneRelabelled(PaneId::new(text("pane")?)),
        "paneAsks" => Change::PaneAsks(PaneId::new(text("pane")?)),
        "agentDescribed" => Change::AgentDescribed(PaneId::new(text("pane")?)),
        "tabAdded" => Change::TabAdded(TabId::new(text("tab")?)),
        "tabRelabelled" => Change::TabRelabelled(TabId::new(text("tab")?)),
        "tabRemoved" => Change::TabRemoved(TabId::new(text("tab")?)),
        "layoutChanged" => Change::LayoutChanged(TabId::new(text("tab")?)),
        "restored" => Change::Restored(Restored::default()),
        "pasteHeld" => Change::PasteHeld { pane: PaneId::new(text("pane")?), text: String::new() },
        "rang" => Change::Rang(PaneId::new(text("pane")?)),
        "notified" => Change::Notified {
            pane: PaneId::new(text("pane")?),
            title: String::new(),
            body: String::new(),
            agent: None,
        },
        "progressChanged" => Change::ProgressChanged(PaneId::new(text("pane")?)),
        other => return Err(CaseError::new(format!("no change is spelled `{other}`"))),
    })
}
