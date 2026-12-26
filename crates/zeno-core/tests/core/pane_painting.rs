//! Which panes owe a frame, and which of them are worth saying so about. Cases and their
//! reasoning live in corpus/conformance/pane-painting.json.
//!
//! Every case is a sequence against one clock, because both answers depend on what was already
//! true: a problem is raised once for a condition that stays true, cleared when the pane paints,
//! and never raised at all while something else accounts for the silence.

use conformance::{CaseError, Conformance, fields};
use serde_json::{Value, json};
use zeno_core::PaneKey;
use zeno_core::composition::DaemonId;
use zeno_core::mirror::backend::PaneId;
use zeno_core::painting::{Cleared, Painting, Reader, RemoteLogTime};

use crate::support::remedy;

/// The corpus counts in milliseconds because that is what a person writing a case thinks in;
/// `Painting` counts in whatever the caller does, and the seam hands it nanoseconds. Scaled here
/// so a case would produce the sentence the window really writes.
const PER_MILLI: u64 = 1_000_000;

#[test]
fn a_paint_seen_before_the_input_receipt_still_answers_it() {
    let pane = pane_key("local/p1").unwrap();
    let mut painting = Painting::new();
    painting.opened(&pane, 100);
    painting.painted(&pane, 120);

    assert!(!painting.input_written(&pane, 110, 130));
    assert_eq!(painting.next_wake(130, 10), None);
    assert!(painting.input_written(&pane, 125, 130));
    assert_eq!(painting.next_wake(135, 10), Some(5));

    painting.closed(&pane);
    assert!(!painting.input_written(&pane, 126, 138));
    painting.opened(&pane, 140);
    assert!(!painting.input_written(&pane, 126, 142));
}

#[test]
fn a_bridge_that_dials_after_its_tab_returns_can_watch_new_input() {
    let pane = pane_key("local/p1").unwrap();
    let mut painting = Painting::new();
    painting.opened(&pane, 100);
    painting.closed(&pane);
    painting.dialed(&pane, 120);

    assert!(!painting.input_written(&pane, 110, 130));
    assert!(painting.input_written(&pane, 125, 130));
    assert_eq!(painting.next_wake(130, 10), Some(10));
}

#[test]
fn unread_pty_bytes_explain_a_fully_blocked_writer_after_its_last_paint() {
    let pane = pane_key("local/p1").unwrap();
    let problem = zeno_core::painting::key(&pane);
    let mut painting = Painting::new();
    painting.opened(&pane, 100);
    painting.input_written(&pane, 105, 110);
    painting.painted(&pane, 115);

    let reader = Reader { program: "test-reader".into(), pid: 42, bytes: 1024, resumes: false };
    assert!(painting.stopped_reading(&pane, Some(reader), 120));
    assert_eq!(painting.next_wake(120, 10), Some(10));
    assert!(painting.reconcile(129, 10).raise.is_empty());
    let raised = painting.reconcile(130, 10).raise;
    assert_eq!(raised[0].0, problem);
    assert!(raised[0].1.contains("test-reader"));
    assert_eq!(raised[0].2, None);

    assert!(painting.painted(&pane, 131));
    assert_eq!(painting.reconcile(131, 10).clear, [(problem.clone(), Cleared::Painted)]);
    assert!(painting.reconcile(140, 10).raise.is_empty());
    assert_eq!(painting.reconcile(141, 10).raise[0].0, problem);

    assert!(painting.stopped_reading(&pane, None, 142));
    assert_eq!(painting.reconcile(142, 10).clear, [(problem, Cleared::ReadingAgain)]);
    assert_eq!(painting.next_wake(142, 10), None);
}

#[test]
fn the_ssh_problem_says_how_late_delivery_was_and_leaves_other_machines_alone() {
    let pane = pane_key("devenv/p1").unwrap();
    let local = pane_key("local/p1").unwrap();
    let mut painting = Painting::new();
    let start_ns = 50_000 * PER_MILLI;
    let daemon_start_ns = 100_000 * PER_MILLI;
    let deadline_ns = 10_000 * PER_MILLI;
    log_received(&mut painting, &pane.daemon, daemon_start_ns, start_ns, start_ns);
    painting.typed(&pane, start_ns);
    painting.typed(&local, start_ns);

    let next_line_ns = 100 * PER_MILLI;
    let delay_ns = 38_000 * PER_MILLI;
    let arrived_ns = start_ns + next_line_ns + delay_ns;
    log_received(
        &mut painting,
        &pane.daemon,
        daemon_start_ns + next_line_ns,
        arrived_ns,
        arrived_ns,
    );
    let reported = painting.reconcile(arrived_ns, deadline_ns);
    assert_eq!(reported.raise.len(), 2);
    assert_eq!(reported.raise[0].0, zeno_core::painting::key(&local));
    assert_eq!(reported.raise[1].0, zeno_core::painting::link_key(&pane.daemon));
    assert!(reported.raise[1].1.contains("about 38 seconds late"));
    assert_eq!(reported.raise[1].2, None);
    assert_eq!(painting.next_wake(arrived_ns, deadline_ns), Some(10_000 * PER_MILLI));

    let next_arrival_ns = arrived_ns + 5_000 * PER_MILLI;
    log_received(
        &mut painting,
        &pane.daemon,
        daemon_start_ns + 200 * PER_MILLI,
        next_arrival_ns,
        next_arrival_ns,
    );
    let reported = painting.reconcile(next_arrival_ns, deadline_ns);
    assert_eq!(reported.raise.len(), 1);
    assert_eq!(reported.raise[0].0, zeno_core::painting::link_key(&pane.daemon));
    assert!(reported.raise[0].1.contains("about 43 seconds late"));
    assert!(reported.clear.is_empty());
}

#[test]
fn pane_painting_conformance() {
    let corpus = Conformance::load("pane-painting.json");

    let ran = corpus.run(|given| {
        let deadline = millis(given, "deadline")?;
        let mut painting = Painting::new();
        let (mut raised, mut cleared) = (Vec::new(), Vec::new());
        let mut remedies: Vec<Value> = Vec::new();
        let mut now = 0u64;

        for step in given.get("steps").and_then(Value::as_array).into_iter().flatten() {
            if let Some(pane) = step.get("typed").and_then(Value::as_str) {
                painting.typed(&pane_key(pane)?, now);
            } else if let Some(pane) = step.get("painted").and_then(Value::as_str) {
                painting.painted(&pane_key(pane)?, now);
            } else if let Some(pane) = step.get("closed").and_then(Value::as_str) {
                painting.closed(&pane_key(pane)?);
            } else if let Some(pane) = step.get("hidden").and_then(Value::as_str) {
                painting.hidden(&pane_key(pane)?);
            } else if let Some(pane) = step.get("drawnElsewhere").and_then(Value::as_str) {
                painting.drawn_elsewhere(&pane_key(pane)?);
            } else if let Some(pane) = step.get("dialed").and_then(Value::as_str) {
                painting.dialed(&pane_key(pane)?, now);
            } else if let Some(pane) = step.get("stoppedReading").and_then(Value::as_str) {
                let reader = Reader {
                    program: step.get("program").and_then(Value::as_str).unwrap_or("").to_string(),
                    pid: 4242,
                    bytes: step
                        .get("bytes")
                        .and_then(Value::as_u64)
                        .and_then(|bytes| u32::try_from(bytes).ok())
                        .unwrap_or_default(),
                    resumes: step.get("resumes").and_then(Value::as_bool).unwrap_or(false),
                };
                painting.stopped_reading(&pane_key(pane)?, Some(reader), now);
            } else if let Some(pane) = step.get("readingAgain").and_then(Value::as_str) {
                painting.stopped_reading(&pane_key(pane)?, None, now);
            } else if let Some(daemon) = step.get("away").and_then(Value::as_str) {
                painting.daemon_away(&DaemonId::new(daemon), true);
            } else if let Some(daemon) = step.get("back").and_then(Value::as_str) {
                painting.daemon_away(&DaemonId::new(daemon), false);
            } else if let Some(panes) = step.get("showing").and_then(Value::as_array) {
                let mut visible = std::collections::BTreeSet::new();
                for pane in panes {
                    let named = pane.as_str().ok_or_else(|| {
                        CaseError::new(format!(
                            "`showing` holds something that is not a pane: {pane}"
                        ))
                    })?;
                    visible.insert(pane_key(named)?);
                }
                painting.showing(visible);
            } else if let Some(daemon) = step.get("remoteLog").and_then(Value::as_str) {
                let awake_ns = match step.get("receiverAwake") {
                    Some(_) => millis(step, "receiverAwake")?,
                    None => now,
                };
                log_received(
                    &mut painting,
                    &DaemonId::new(daemon),
                    millis(step, "daemonMono")?,
                    now,
                    awake_ns,
                );
            } else if let Some(millis) = step.get("tick").and_then(Value::as_u64) {
                now = now.saturating_add(millis.saturating_mul(PER_MILLI));
            } else {
                return Err(CaseError::new(format!("the step does nothing: {step}")));
            }

            // After every step, because every one of these facts knocks on the thread holding
            // the real clock - so a case that reconciled only at the end would be testing a
            // window nobody runs.
            let reported = painting.reconcile(now, deadline);
            for (key, _, offered) in reported.raise {
                raised.push(json!(key));
                remedies.push(remedy::spell(offered.as_ref()));
            }
            cleared.extend(
                reported
                    .clear
                    .into_iter()
                    .map(|(key, why)| json!({ "key": key, "because": why.as_str() })),
            );
        }

        Ok(fields([
            ("raised", Some(Value::Array(raised))),
            ("cleared", Some(Value::Array(cleared))),
            // Only where a case asks, so the cases about something else need not spell it.
            ("remedy", given.get("remedy").is_some().then(|| json!(remedies.last()))),
            // Every raise's, in order, for a case about a warning said again in other words.
            ("remedies", given.get("remedies").is_some().then(|| json!(remedies))),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

fn log_received(
    painting: &mut Painting,
    daemon: &DaemonId,
    daemon_mono_ns: u64,
    received_ns: u64,
    receiver_awake_ns: u64,
) {
    painting.remote_log(daemon, RemoteLogTime { daemon_mono_ns, received_ns, receiver_awake_ns });
}

fn millis(value: &Value, key: &str) -> Result<u64, CaseError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .map(|millis| millis.saturating_mul(PER_MILLI))
        .ok_or_else(|| CaseError::new(format!("`{key}` is not a whole number of milliseconds")))
}

/// `local/p1w3r07bsd`, split the way `PaneKey` spells itself: at the first slash, because a
/// daemon id is Zeno's own and holds none where a pane id is a name Zeno minted.
fn pane_key(spelled: &str) -> Result<PaneKey, CaseError> {
    let (daemon, pane) = spelled.split_once('/').ok_or_else(|| {
        CaseError::new(format!("`{spelled}` is not a pane key - it wants daemon/pane"))
    })?;
    Ok(PaneKey::new(&DaemonId::new(daemon), &PaneId::new(pane)))
}

/// A pane whose program stopped reading is told so by name, and is not told to reattach: the
/// bridge is fine, and a sentence blaming it sent somebody looking for a wedge that was never
/// there (GitHub issue #1).
#[test]
fn a_pane_whose_program_stopped_reading_names_the_program_and_not_the_bridge() {
    let pane = pane_key("local/p1w3r07bsd").expect("a pane key");
    let reader = Reader { program: "codex".to_string(), pid: 4242, bytes: 2817, resumes: false };
    let told = zeno_core::painting::not_reading(&pane, 10_000 * PER_MILLI, &reader);

    assert!(
        told.contains("codex (pid 4242), has stopped reading its input")
            && told.contains("2817 bytes"),
        "the sentence should name the program and what it left: {told}"
    );
    assert!(
        !told.contains("pane reattach") && !told.contains("has wedged"),
        "the bridge is fine, so the sentence may not send anybody to it: {told}"
    );
}

/// The sentence's remedy keeps the agent.
///
/// A pane that stopped painting most often has a wedged bridge, and the way to a new one that
/// leaves the agent alone is a reattach. Closing the pane gets a new bridge too, by ending what
/// is running in it - so a sentence advising that costs the reader the session they were trying
/// to rescue (kan a_2MjBI7BLr).
#[test]
fn a_pane_that_stopped_painting_is_told_how_to_get_a_bridge_back_without_losing_its_agent() {
    let pane = pane_key("local/p1w3r07bsd").expect("a pane key");
    let told = zeno_core::painting::stopped(&pane, 10_000 * PER_MILLI);

    assert!(
        told.contains("zeno pane reattach --pane p1w3r07bsd"),
        "the sentence should name the command that asks for a new bridge: {told}"
    );
    assert!(
        told.len() < 320,
        "the notice should fit in the sidebar without truncating before its remedy ({} bytes): {told}",
        told.len()
    );
    assert!(
        !told.to_lowercase().contains("closing this pane"),
        "closing the pane ends the agent, so the sentence may not advise it: {told}"
    );
}
