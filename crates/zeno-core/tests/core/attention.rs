//! Which agents have been seen, and which of them are worth interrupting somebody for.
//!
//! Two corpora, one fold. `attention.json` is seen-ness - which panes present as `done` -
//! and `attention-notifying.json` is the unread set laid over it. They are separate files
//! because they are separate claims: seen-ness is what a pane *is*, and is not a person's to
//! configure, while notifying is what Zeno does about it and is. A case about one would
//! otherwise have to state the other, and every existing seen-ness case would carry an
//! assertion it was not written to make.
//!
//! Every case is a fold over a sequence, because both are: what a pane's record means depends
//! on what the window was showing when it arrived.

use std::collections::{BTreeMap, BTreeSet};

use conformance::{CaseError, Conformance, fields};
use serde_json::{Map, Value, json};
use zeno_core::AgentState;
use zeno_core::attention::{
    Alert, Asker, Attend, Attention, GroupKey, HumanNotice, Note, Noticed, Notifications,
};
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::mirror::backend::PaneId;

#[test]
fn message_and_notification_keep_their_first_raise_time() {
    let mut attention = Attention::new();
    let group = GroupKey { daemon: DaemonId::new("local"), group: "g".into() };
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    let notice = HumanNotice { count: 1, last: 1, ..HumanNotice::default() };
    attention.messaged(&group, Some(notice.clone()), false, 100);
    attention.messaged(&group, Some(HumanNotice { last: 2, ..notice }), false, 200);
    attention.notified(&pane, Note { title: String::new(), body: "hi".into() }, None, 300);
    attention.notified(&pane, Note { title: String::new(), body: "again".into() }, None, 400);
    assert_eq!(attention.raised_at(&Asker::Group(group.clone())), Some(100));
    assert_eq!(attention.raised_at(&Asker::Pane(pane.clone())), Some(300));
    assert_eq!(
        attention.asking(),
        vec![(Asker::Group(group), Alert::Message), (Asker::Pane(pane), Alert::Notified)]
    );
}

#[test]
fn the_chord_goes_round_what_asks_from_a_conversation_that_still_asks() {
    let mut attention = Attention::new();
    let group = |name: &str| GroupKey { daemon: DaemonId::new("local"), group: name.to_string() };
    for name in ["first", "second", "third"] {
        let notice = HumanNotice { count: 1, first: 1, last: 1, ..HumanNotice::default() };
        attention.messaged(&group(name), Some(notice), false, 0);
    }
    let next = |attention: &Attention, here: &str| {
        attention.next_asking(|asker| *asker == Asker::Group(group(here)))
    };
    let from = |here: &str| next(&attention, here);
    assert_eq!(from("elsewhere"), Some(Asker::Group(group("first"))));
    assert_eq!(from("first"), Some(Asker::Group(group("second"))));
    assert_eq!(from("second"), Some(Asker::Group(group("third"))));
    assert_eq!(from("third"), Some(Asker::Group(group("first"))));
    let blocked = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    attention.observed(&blocked, AgentState::Blocked, false, None);
    assert_eq!(next(&attention, "second"), Some(Asker::Pane(blocked)));
    assert_eq!(Attention::new().next_asking(|_| false), None);
}

#[test]
fn the_chord_steps_through_blocked_panes_already_looked_at() {
    let mut attention = Attention::new();
    let pane = |name: &str| PaneKey::new(&DaemonId::new("local"), &PaneId::new(name));
    let panes = ["p1", "p2"].map(pane);
    attention.window_focused(true);
    attention.showing(BTreeSet::from(panes.clone()), Some(panes[0].clone()));
    for blocked in &panes {
        attention.observed(blocked, AgentState::Blocked, false, None);
    }
    let from = |attention: &Attention, here: &PaneKey| {
        attention.next_asking(|asker| *asker == Asker::Pane(here.clone()))
    };
    assert_eq!(from(&attention, &panes[0]), Some(Asker::Pane(panes[1].clone())));
    assert_eq!(from(&attention, &panes[1]), Some(Asker::Pane(panes[0].clone())));

    let finished = pane("p3");
    attention.observed(&finished, AgentState::Idle, true, None);
    assert_eq!(from(&attention, &panes[0]), Some(Asker::Pane(finished)), "nobody has seen it");
}

/// Marking a blocked pane unread leaves it asking for the dialog, which is the more urgent.
#[test]
fn a_blocked_pane_marked_unread_still_asks_as_blocked() {
    let mut attention = Attention::new();
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    attention.observed(&pane, AgentState::Blocked, false, None);
    attention.marked_unread(&pane);
    assert_eq!(attention.asking(), vec![(Asker::Pane(pane), Alert::Blocked)]);
}

/// The code of a pane's type can ask over an agent that finished unseen, which its daemon goes on
/// calling finished. Nobody has seen the finish when the question ends.
#[test]
fn a_finish_nobody_saw_asks_again_once_a_question_over_it_ends() {
    let mut attention = Attention::new();
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    attention.observed(&pane, AgentState::Idle, true, None);
    attention.observed(&pane, AgentState::Blocked, true, Some(1));
    let ended = attention.observed(&pane, AgentState::Idle, true, None);
    assert_eq!(ended.attend, Some(Attend::Withdrawn), "the question's banner goes, with none new");
    assert_eq!(attention.asking(), vec![(Asker::Pane(pane), Alert::Done)]);
}

/// A pane marked unread while somebody looks at it reads `done` and asks without a banner, and
/// stays so until it has been out of sight and is looked at again.
#[test]
fn a_pane_marked_unread_is_done_until_seen_again_after_leaving_sight() {
    let mut attention = Attention::new();
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    let shown = BTreeSet::from([pane.clone()]);
    attention.window_focused(true);
    attention.showing(shown.clone(), Some(pane.clone()));
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Idle);

    assert!(attention.marked_unread(&pane));
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Done);
    assert_eq!(attention.asking(), vec![(Asker::Pane(pane.clone()), Alert::Done)]);
    let before_the_mark = attention.observed(&pane, AgentState::Idle, false, None);
    assert_eq!(before_the_mark.attend, None, "a record sent before the daemon took the mark");
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Done);
    let asks = vec![(Asker::Pane(pane.clone()), Alert::Done)];
    assert_eq!(attention.asking(), asks, "the older record took back what the mark asks");
    let echoed = attention.observed(&pane, AgentState::Idle, true, None);
    assert_eq!((echoed.attend, echoed.reported), (None, false), "no banner, not reported seen");
    assert_eq!(attention.asking(), asks, "the daemon's echo of the mark left it asking nothing");
    let still = attention.showing(shown.clone(), Some(pane.clone()));
    assert!(still.reported.is_empty(), "still on screen, so still unread");

    attention.showing(BTreeSet::new(), None);
    let looked = attention.showing(shown, Some(pane.clone()));
    assert_eq!(looked.reported, vec![pane.clone()], "seen again once it came back");
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Idle);
    assert!(attention.asking().is_empty());
}

/// New work in a pane marked unread replaces the finish that was marked, so the mark goes with
/// it: a pane still in view is seen again, so its next finish asks for nobody.
#[test]
fn new_work_in_a_pane_marked_unread_in_view_ends_the_mark() {
    let mut attention = Attention::new();
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    attention.window_focused(true);
    attention.showing(BTreeSet::from([pane.clone()]), Some(pane.clone()));
    attention.marked_unread(&pane);
    attention.observed(&pane, AgentState::Idle, true, None);

    attention.observed(&pane, AgentState::Working, false, None);
    let blocked = attention.observed(&pane, AgentState::Blocked, false, None);
    assert_eq!(blocked.attend, None, "a pane in view raises no banner");
    assert_eq!(attention.asking(), vec![(Asker::Pane(pane.clone()), Alert::Blocked)]);
    attention.observed(&pane, AgentState::Working, false, None);
    let finished = attention.observed(&pane, AgentState::Idle, true, None);
    assert_eq!((finished.attend, finished.reported), (None, true), "seen as it finished");
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Idle);
}

/// A pane marked unread out of sight is seen at the next look, and one its daemon refused to
/// mark is not finished after all.
#[test]
fn a_pane_marked_unread_out_of_sight_is_seen_at_the_next_look_and_a_refusal_undoes_it() {
    let mut attention = Attention::new();
    let pane = PaneKey::new(&DaemonId::new("local"), &PaneId::new("p1"));
    attention.marked_unread(&pane);
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Done);
    assert!(attention.unmarked(&pane));
    assert_eq!(attention.presented(&pane, AgentState::Idle), AgentState::Idle);
    assert!(attention.asking().is_empty());

    attention.marked_unread(&pane);
    attention.window_focused(true);
    let looked = attention.showing(BTreeSet::from([pane.clone()]), Some(pane.clone()));
    assert_eq!(looked.reported, vec![pane]);
}

#[test]
fn attention_conformance() {
    let corpus = Conformance::load("attention.json");

    let ran = corpus.run(|given| {
        let run = fold(given)?;
        let states: Map<String, Value> = run
            .backend
            .iter()
            .map(|(pane, state)| {
                (pane.to_string(), json!(run.attention.presented(pane, *state).as_str()))
            })
            .collect();
        Ok(fields([
            ("states", Some(Value::Object(states))),
            ("reported", Some(json!(run.reported))),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn notifying_conformance() {
    let corpus = Conformance::load("attention-notifying.json");

    let ran = corpus.run(|given| {
        let run = fold(given)?;
        Ok(fields([
            // The sequence, because a notification is an event: what has to be right is which
            // moments produce one, and an end state cannot say whether somebody was
            // interrupted twice on the way there.
            ("notified", Some(json!(run.notified))),
            // Panes marked by a bell nobody has seen, when any are: a mark and never a banner.
            ("rung", {
                let rung: Vec<String> = run
                    .backend
                    .keys()
                    .filter(|pane| run.attention.has_rung(pane))
                    .map(ToString::to_string)
                    .collect();
                (!rung.is_empty()).then(|| json!(rung))
            }),
            // And every pane still asking, in the order the chord to the pane that asked walks
            // them - with a banner or without one.
            (
                "asking",
                Some(json!(
                    run.attention
                        .asking()
                        .iter()
                        .map(|(asker, alert)| format!("{asker} {}", alert.as_str()))
                        .collect::<Vec<_>>()
                )),
            ),
        ]))
    });

    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// One case's sequence, applied.
struct Run {
    attention: Attention,
    /// The daemon's last word per pane, tracked here rather than held by `Attention`: the
    /// mirror is where a backend's state lives, and a second copy inside the thing that
    /// presents it would be a second copy to disagree with.
    backend: BTreeMap<PaneKey, AgentState>,
    /// Every notification the run raised or withdrew, in order.
    notified: Vec<String>,
    /// Every pane the window reported seen to its daemon, in order.
    reported: Vec<String>,
}

#[expect(clippy::too_many_lines, reason = "one arm per kind of event a case can give")]
fn fold(given: &Value) -> Result<Run, CaseError> {
    let mut run = Run {
        attention: Attention::new(),
        backend: BTreeMap::new(),
        notified: Vec::new(),
        reported: Vec::new(),
    };
    if let Some(notifications) = read_notifications(given) {
        run.attention.notifying(notifications);
    }
    if let Some(focused) = given.get("focused").and_then(Value::as_bool) {
        run.attention.window_focused(focused);
    }
    let noticed = showing(&mut run.attention, given)?;
    record(&mut run, &noticed);

    for event in given.get("events").and_then(Value::as_array).into_iter().flatten() {
        // A file saved while the window is up. Its own step because the rule it proves is
        // asymmetric: what a new answer silences goes now, and what it un-silences does not
        // come back.
        if let Some(notifications) = read_notifications(event) {
            let stale = run.attention.notifying(notifications);
            run.notified.extend(stale.iter().map(|asker| format!("{asker} withdrawn")));
            continue;
        }
        if let Some(focused) = event.get("focused").and_then(Value::as_bool) {
            let noticed = run.attention.window_focused(focused);
            record(&mut run, &noticed);
            continue;
        }
        if event.get("visible").is_some() {
            let noticed = showing(&mut run.attention, event)?;
            record(&mut run, &noticed);
            continue;
        }
        // A daemon's connection came back, so what the window reported to it may be lost.
        if let Some(daemon) = event.get("reconnected").and_then(Value::as_str) {
            let noticed = run.attention.reconnected(&DaemonId::new(daemon));
            record(&mut run, &noticed);
            continue;
        }
        // The window lost the daemon, or with `reachable` reached it again.
        if let Some(daemon) = event.get("unreachable").and_then(Value::as_str) {
            run.attention.reachable(&DaemonId::new(daemon), false);
            continue;
        }
        if let Some(daemon) = event.get("reachable").and_then(Value::as_str) {
            run.attention.reachable(&DaemonId::new(daemon), true);
            continue;
        }
        // A daemon refused the window's report that it saw these panes, as one handing its
        // panes to another does.
        if event.get("refused").is_some() {
            let pane = read_pane(event, "refused")?;
            run.attention.refused(std::slice::from_ref(&pane));
            continue;
        }
        // A pane the backend no longer holds. Its own step because what it proves is
        // about the id rather than about a state: ids are reused, so what is remembered
        // about a closed pane is inherited by the next one to be given its name.
        if event.get("closed").is_some() {
            let pane = read_pane(event, "closed")?;
            if run.attention.forget(&pane).is_some() {
                run.notified.push(withdrawn(&pane));
            }
            run.backend.remove(&pane);
            continue;
        }
        // A pane this window is meeting for the first time, as the daemon already had
        // it - which is what every pane looks like on the way up.
        if event.get("appeared").is_some() {
            let pane = read_pane(event, "appeared")?;
            let state = read_state(event, "state")?;
            if run.attention.met(&pane, state, finished(event)) {
                run.reported.push(pane.to_string());
            }
            run.backend.insert(pane, state);
            continue;
        }
        // What a group's daemon says now waits for the human there (MIP-4, section 10; Fencil:
        // messaging-human-participant-and-home), with
        // `looking` when the group's conversation is shown in the focused window in front.
        if let Some(message) = event.get("message") {
            messaged(&mut run, event, message)?;
            continue;
        }
        // The pane's daemon says it is quiet now, or with `"on": false` that it is not, while
        // the pane is in whatever state the case last gave it.
        if event.get("quiet").is_some() {
            quieted(&mut run, event)?;
            continue;
        }
        // A program in the pane rang the bell.
        if event.get("rang").is_some() {
            let pane = read_pane(event, "rang")?;
            run.attention.bell(&pane);
            continue;
        }
        // A program in the pane asked for a notification, and said what: the pane's agent, when
        // the case names the one its daemon recognized there.
        if let Some(note) = event.get("notification") {
            let pane = read_pane(event, "pane")?;
            let said = |key: &str| note.get(key).and_then(Value::as_str).unwrap_or_default();
            let note = Note { title: said("title").to_string(), body: said("body").to_string() };
            let agent = event.get("agent").and_then(Value::as_str);
            if let Some(Attend::Raised(alert)) = run.attention.notified(&pane, note, agent, 0) {
                let body = run.attention.note(&pane).map(|note| note.body.clone());
                run.notified.push(format!(
                    "{pane} {}: {}",
                    alert.as_str(),
                    body.unwrap_or_default()
                ));
            }
            continue;
        }
        // A pane's record as its daemon now has it.
        let pane = read_pane(event, "pane")?;
        let state = read_state(event, "state")?;
        let since_ms = event.get("since_ms").and_then(Value::as_u64);
        let observed = run.attention.observed(&pane, state, finished(event), since_ms);
        match observed.attend {
            Some(Attend::Raised(alert)) => {
                run.notified.push(format!("{pane} {}", alert.as_str()));
            }
            Some(Attend::Withdrawn) => run.notified.push(withdrawn(&pane)),
            None => {}
        }
        if observed.reported {
            run.reported.push(pane.to_string());
        }
        run.backend.insert(pane, state);
    }
    Ok(run)
}

/// Tells the window its daemon says a pane is quiet, or with `"on": false` that it is not.
fn quieted(run: &mut Run, event: &Value) -> Result<(), CaseError> {
    let pane = read_pane(event, "quiet")?;
    let on = event.get("on").and_then(Value::as_bool).unwrap_or(true);
    let state = run.backend.get(&pane).copied().unwrap_or(AgentState::Unknown);
    if run.attention.quiet(&pane, on, state, finished(event)) == Some(Attend::Withdrawn) {
        run.notified.push(withdrawn(&pane));
    }
    Ok(())
}

/// Tells the window what a group's daemon says now waits for the human there.
fn messaged(run: &mut Run, event: &Value, message: &Value) -> Result<(), CaseError> {
    let group = read_group(event)?;
    let number = |key: &str| message.get(key).and_then(Value::as_u64).unwrap_or_default();
    let notice = HumanNotice {
        first: number("first"),
        last: number("last"),
        count: number("count"),
        to_you: number("to_you"),
        from: message
            .get("from")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|from| from.as_str().map(str::to_string))
            .collect(),
        member: message.get("member").and_then(Value::as_bool).unwrap_or_default(),
        said: String::new(),
        helpers_of: None,
        answered: Vec::new(),
        target: None,
    };
    let looking = event.get("looking").and_then(Value::as_bool).unwrap_or_default();
    match run.attention.messaged(&group, Some(notice), looking, 0) {
        Some(Attend::Raised(alert)) => {
            let from = run.attention.human_notice(&group).map(|notice| notice.from.join(", "));
            run.notified.push(format!("{group} {}: {}", alert.as_str(), from.unwrap_or_default()));
        }
        Some(Attend::Withdrawn) => run.notified.push(format!("{group} withdrawn")),
        None => {}
    }
    Ok(())
}

fn record(run: &mut Run, noticed: &Noticed) {
    run.notified.extend(noticed.withdrawn.iter().map(withdrawn));
    run.reported.extend(noticed.reported.iter().map(ToString::to_string));
}

/// Whether the record carries the daemon's `finished_unseen`, which a case says only when it does.
fn finished(event: &Value) -> bool {
    event.get("finished").and_then(Value::as_bool).unwrap_or_default()
}

fn withdrawn(pane: &PaneKey) -> String {
    format!("{pane} withdrawn")
}

/// `{ "notifications": { "blocked": true, "done": false, "muted": false } }`, or nothing.
///
/// Partial, the way the file is: a case naming one key changes one answer and leaves the
/// others at what Zeno ships.
fn read_notifications(given: &Value) -> Option<Notifications> {
    let block = given.get("notifications")?.as_object()?;
    let mut notifications = Notifications::default();
    for (key, held) in [
        ("blocked", &mut notifications.blocked),
        ("stuck", &mut notifications.stuck),
        ("programs", &mut notifications.programs),
        ("messages", &mut notifications.messages),
        ("done", &mut notifications.done),
        ("muted", &mut notifications.muted),
    ] {
        if let Some(said) = block.get(key).and_then(Value::as_bool) {
            *held = said;
        }
    }
    Some(notifications)
}

/// `local/w1:p1` - a daemon and a pane in one token.
///
/// Split at the first slash rather than the last, because a pane id is the backend's own
/// string and Zeno never parses it. A daemon id is Zeno's own and holds no slash.
fn read_key(text: &str) -> Result<PaneKey, CaseError> {
    let (daemon, pane) = text.split_once('/').ok_or_else(|| {
        CaseError::new(format!("`{text}` names no daemon - a pane is written `local/w1:p1`"))
    })?;
    Ok(PaneKey { daemon: DaemonId::new(daemon), pane: PaneId::new(pane) })
}

/// `local/review` - a daemon and one of its groups, in one token, from the event's `group`.
fn read_group(event: &Value) -> Result<GroupKey, CaseError> {
    let text = event
        .get("group")
        .and_then(Value::as_str)
        .ok_or_else(|| CaseError::new("a message event has no `group`"))?;
    let (daemon, group) = text.split_once('/').ok_or_else(|| {
        CaseError::new(format!("`{text}` names no daemon - a group is written `local/review`"))
    })?;
    Ok(GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() })
}

fn showing(attention: &mut Attention, step: &Value) -> Result<Noticed, CaseError> {
    let visible = read_panes(step, "visible")?;
    let keyboard = if step.get("keyboard").is_some() {
        Some(read_pane(step, "keyboard")?)
    } else if visible.len() == 1 {
        visible.first().cloned()
    } else {
        None
    };
    Ok(attention.showing(visible, keyboard))
}

fn read_pane(given: &Value, key: &str) -> Result<PaneKey, CaseError> {
    let text = given
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| CaseError::new(format!("the case has no `{key}`")))?;
    read_key(text)
}

fn read_panes(given: &Value, key: &str) -> Result<BTreeSet<PaneKey>, CaseError> {
    given
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| {
            entry
                .as_str()
                .ok_or_else(|| {
                    CaseError::new(format!("`{key}` holds something that is not a pane"))
                })
                .and_then(read_key)
        })
        .collect()
}

fn read_state(given: &Value, key: &str) -> Result<AgentState, CaseError> {
    given
        .get(key)
        .and_then(Value::as_str)
        .map(AgentState::from_backend)
        .ok_or_else(|| CaseError::new(format!("the case has no `{key}`")))
}
