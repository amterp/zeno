//! Which panes have waited too long for a bridge, and what the roster owes about them. Cases
//! and their reasoning live in corpus/conformance/typeable.json.
//!
//! Every case is a sequence, because the answer depends on what has already been reported: a
//! condition that stays true has nothing new to say, and a pane that stops waiting has
//! something to take back.

use std::collections::BTreeSet;

use conformance::{CaseError, Conformance, fields};
use muster_core::PaneKey;
use muster_core::composition::DaemonId;
use muster_core::mirror::backend::PaneId;
use muster_core::respawn::{Ended, Ending};
use muster_core::typeable::{Ask, Waiting};
use serde_json::{Value, json};

use crate::support::remedy;

#[test]
fn typeable_conformance() {
    let corpus = Conformance::load("typeable.json");

    let ran = corpus.run(|given| {
        let deadline = number(given, "deadline")?;
        let mut waiting = Waiting::new();
        let (mut raised, mut cleared, mut details) = (Vec::new(), Vec::new(), Vec::new());
        let mut remedies: Vec<Value> = Vec::new();
        let mut severities: Vec<&'static str> = Vec::new();
        let mut asked: Vec<Value> = Vec::new();
        // What each `ask` step answered and each `reconnected` step named, only for a case that
        // has such a step, so that the cases about something else need not spell them.
        let (mut asks, mut reconnects): (Vec<Value>, Vec<Value>) = (Vec::new(), Vec::new());
        let mut last_read = 0;

        for step in given.get("steps").and_then(Value::as_array).into_iter().flatten() {
            if let Some(pane) = step.get("opened").and_then(Value::as_str) {
                waiting.opened(pane_key(pane)?, number(step, "at")?);
            } else if let Some(pane) = step.get("ended").and_then(Value::as_str) {
                waiting.ended(pane_key(pane)?, number(step, "at")?, ended(step)?);
            } else if let Some(pane) = step.get("restarted").and_then(Value::as_str) {
                waiting.restarted(pane_key(pane)?, number(step, "at")?);
            } else if let Some(pane) = step.get("started").and_then(Value::as_str) {
                waiting.started(&pane_key(pane)?, number(step, "at")?);
            } else if let Some(pane) = step.get("ask").and_then(Value::as_str) {
                let made = waiting.ask(&pane_key(pane)?, asker(step)?);
                asks.push(json!({ "pane": pane, "made": made }));
            } else if let Some(daemon) = step.get("reconnected").and_then(Value::as_str) {
                let unstarted = waiting.reconnected(&DaemonId::new(daemon), number(step, "at")?);
                reconnects
                    .push(json!(unstarted.iter().map(ToString::to_string).collect::<Vec<_>>()));
            } else if let Some(pane) = step.get("typeable").and_then(Value::as_str) {
                waiting.typeable(&pane_key(pane)?);
            } else if let Some(pane) = step.get("closed").and_then(Value::as_str) {
                waiting.closed(&pane_key(pane)?);
            } else if let Some(visible) = step.get("showing").and_then(Value::as_array) {
                let visible: Result<BTreeSet<PaneKey>, CaseError> =
                    visible.iter().filter_map(Value::as_str).map(pane_key).collect();
                waiting.showing(visible?, number(step, "at")?);
            } else if let Some(now) = step.get("reconcile").and_then(Value::as_u64) {
                last_read = now;
                let reported = waiting.reconcile(now, deadline);
                for problem in reported.raise {
                    raised.push(json!(problem.key));
                    details.push(problem.detail);
                    remedies.push(remedy::spell(problem.remedy.as_ref()));
                    severities.push(problem.severity.as_str());
                }
                cleared.extend(
                    reported
                        .clear
                        .into_iter()
                        .map(|(key, why)| json!({ "key": key, "because": why.as_str() })),
                );
                asked.extend(reported.stalled.iter().map(|pane| json!(pane.to_string())));
            } else {
                return Err(CaseError::new(format!("the step does nothing: {step}")));
            }
        }

        // The last reading unless the case says otherwise, so that a case about what to wake
        // for next does not have to perform a reading it is not asking about.
        let now = given.get("now").and_then(Value::as_u64).unwrap_or(last_read);

        Ok(fields([
            ("raised", Some(Value::Array(raised))),
            ("cleared", Some(Value::Array(cleared))),
            ("asked", Some(Value::Array(asked))),
            ("next_wake", Some(json!(waiting.next_wake(now, deadline)))),
            // Only where a case asks for it. One sentence pinned once beats the same
            // paragraph restated in thirteen cases that are about something else.
            ("detail", given.get("detail").is_some().then(|| json!(details.last()))),
            // The same terms: only the cases about what a person can do about it.
            ("remedy", given.get("detail").is_some().then(|| json!(remedies.last()))),
            ("severity", given.get("detail").is_some().then(|| json!(severities.last()))),
            ("asks", (!asks.is_empty()).then_some(Value::Array(asks))),
            ("reconnected", (!reconnects.is_empty()).then_some(Value::Array(reconnects))),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// Who an `ask` step is, which it always says: whether the ask is made turns on it.
fn asker(step: &Value) -> Result<Ask, CaseError> {
    match step.get("by").and_then(Value::as_str) {
        Some("person") => Ok(Ask::Person),
        Some("replacement") => Ok(Ask::Replacement),
        Some("unprompted") => Ok(Ask::Unprompted),
        _ => Err(CaseError::new(format!(
            "the step names no known asker in `by` (person, replacement, unprompted): {step}"
        ))),
    }
}

/// How the bridge ended, which every `ended` step says: the sentence a person reads turns on
/// it, and a default here would let a case be silent about the field it is really about.
fn ended(step: &Value) -> Result<Ended, CaseError> {
    let ending = step
        .get("ending")
        .and_then(Value::as_str)
        .and_then(Ending::parse)
        .ok_or_else(|| CaseError::new(format!("the step names no known `ending`: {step}")))?;
    Ok(Ended {
        ending,
        reason: step.get("reason").and_then(Value::as_str).map(str::to_string),
        rendered: step.get("rendered").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn number(value: &Value, key: &str) -> Result<u64, CaseError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| CaseError::new(format!("`{key}` is not a whole number of nanoseconds")))
}

/// `local/p1w3r07bsd`, split the way `PaneKey` spells itself: at the first slash, because a
/// daemon id is Muster's own and holds none where a pane id is a name Muster minted.
fn pane_key(spelled: &str) -> Result<PaneKey, CaseError> {
    let (daemon, pane) = spelled.split_once('/').ok_or_else(|| {
        CaseError::new(format!("`{spelled}` is not a pane key - it wants daemon/pane"))
    })?;
    Ok(PaneKey::new(&DaemonId::new(daemon), &PaneId::new(pane)))
}
