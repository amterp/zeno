//! What the usage records say of a pane's life (`[telemetry]`).

use zeno_api as api;
use zeno_core::telemetry::TelemetryEvent;
use zeno_core::telemetry::event::{HarnessName, MintedPaneId, PaneEvent, PaneKind, PaneTypeName};

use super::Session;
use super::handoff::Replacing;

/// How an agent or a pane's program ended, as far as its exit status says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct End {
    exit_code: Option<i32>,
    signal: Option<i32>,
}

impl End {
    fn exited(exit_status: Option<i32>) -> End {
        End { exit_code: exit_status, signal: None }
    }

    fn of(crash: &api::PaneCrash) -> End {
        if crash.signal.is_empty() {
            End::exited(Some(crash.exit_status))
        } else {
            End { exit_code: None, signal: Some(crash.exit_status - 128) }
        }
    }
}

/// The harness is the one that crashed, for a crash: by then the pane holds no agent.
///
/// None for a pane whose id Zeno did not mint, which can be any text at all.
pub(super) fn record(pane: &api::Pane, event: PaneEvent, end: End) -> Option<TelemetryEvent> {
    let crashed = pane.crash.as_ref().filter(|_| event == PaneEvent::Crashed);
    let harness = crashed.map(|crash| crash.harness.as_str()).or(pane.harness.as_deref());
    Some(TelemetryEvent::PaneLifecycle {
        event,
        pane_id: MintedPaneId::new(&pane.pane)?,
        pane_kind: match pane.content() {
            api::PaneContent::Unspecified => return None,
            api::PaneContent::Shell => PaneKind::Terminal,
            api::PaneContent::Rows => PaneKind::Rows,
            api::PaneContent::Web => PaneKind::Canvas,
            api::PaneContent::Conversation => PaneKind::Conversation,
        },
        pane_type: type_of(pane),
        harness: harness.and_then(HarnessName::new),
        duration_ms: None,
        exit_code: end.exit_code,
        signal: end.signal,
    })
}

/// The name of a type that Zeno ships. A person names their own types, so those are all one.
fn type_of(pane: &api::Pane) -> Option<PaneTypeName> {
    if pane.r#type.is_empty() {
        return None;
    }
    let shipped = (pane.type_source == "builtin").then(|| PaneTypeName::new(&pane.r#type));
    Some(shipped.flatten().unwrap_or_else(PaneTypeName::other))
}

/// What happened to a pane between two accounts of it.
pub(super) fn between(before: &api::Pane, now: &api::Pane) -> Vec<(PaneEvent, End)> {
    let mut happened = Vec::new();
    if before.hidden != now.hidden {
        let event = if now.hidden { PaneEvent::Hidden } else { PaneEvent::Shown };
        happened.push((event, End::default()));
    }
    if let Some(crash) = &now.crash
        && before.crash.as_ref().is_none_or(|before| before.number != crash.number)
    {
        happened.push((PaneEvent::Crashed, End::of(crash)));
    }
    if let Some(unread) = &now.unread_input
        && before.unread_input.as_ref().is_none_or(|before| before.number != unread.number)
    {
        happened.push((PaneEvent::Stuck, End::default()));
    }
    if let Some(change) = &now.context_change
        && change.kind() == api::ContextChangeKind::Compacted
        && before.context_change.as_ref() != Some(change)
    {
        happened.push((PaneEvent::Compacted, End::default()));
    }
    if now.harness.is_some() && before.harness != now.harness {
        happened.push((PaneEvent::HarnessDetected, End::default()));
    }
    happened
}

impl Session {
    /// Records `event` of an open pane that has been placed in a tab.
    pub(crate) fn record_pane(&self, pane: &str, event: PaneEvent) {
        if let Some(event) = self.pane_event(pane, event) {
            self.telemetry.record(event);
        }
    }

    /// What would be recorded of `event` as the pane is now.
    pub(crate) fn pane_event(&self, pane: &str, event: PaneEvent) -> Option<TelemetryEvent> {
        record(self.api_panes.get(pane)?, event, End::default())
    }

    /// Records a pane as closed, unless this daemon is stopping or has handed it on. One whose
    /// program ends while a handoff is under way is gone only if the handoff fails.
    pub(super) fn record_closed(&mut self, pane: &str, exit_status: Option<i32>) {
        if self.stopping || self.replacing == Replacing::HandedOff {
            return;
        }
        let end = End::exited(exit_status);
        let closed = self.api_panes.get(pane).and_then(|pane| record(pane, PaneEvent::Closed, end));
        match self.replacing {
            Replacing::Underway => self.deferred_closes.extend(closed),
            _ => closed.into_iter().for_each(|closed| self.telemetry.record(closed)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> api::Pane {
        api::Pane {
            pane: "p1w3r07bsd".to_string(),
            content: api::PaneContent::Shell.into(),
            ..api::Pane::default()
        }
    }

    fn events(before: &api::Pane, now: &api::Pane) -> Vec<PaneEvent> {
        between(before, now).into_iter().map(|(event, _)| event).collect()
    }

    #[test]
    fn a_crash_is_one_event_however_often_the_pane_changes_while_it_stands() {
        let crash = |number, exit_status, signal: &str, report_pending| api::Pane {
            crash: Some(api::PaneCrash {
                number,
                exit_status,
                signal: signal.to_string(),
                report_pending,
                harness: "claude".to_string(),
                ..api::PaneCrash::default()
            }),
            ..pane()
        };
        let killed = End { exit_code: None, signal: Some(11) };
        assert_eq!(
            between(&pane(), &crash(1, 139, "SIGSEGV", true)),
            [(PaneEvent::Crashed, killed)]
        );
        assert!(
            events(&crash(1, 139, "SIGSEGV", true), &crash(1, 139, "SIGSEGV", false)).is_empty()
        );
        let recorded = record(&crash(1, 139, "SIGSEGV", true), PaneEvent::Crashed, killed);
        let Some(TelemetryEvent::PaneLifecycle { harness, .. }) = recorded else {
            panic!("{recorded:?}")
        };
        assert_eq!(harness, HarnessName::new("claude"), "though the pane holds no agent by then");
        let exited = End { exit_code: Some(3), signal: None };
        assert_eq!(
            between(&crash(1, 139, "SIGSEGV", false), &crash(2, 3, "", false)),
            [(PaneEvent::Crashed, exited)]
        );
        assert!(events(&crash(1, 3, "", false), &pane()).is_empty());
    }

    #[test]
    fn a_pane_stops_reading_once_for_each_time_it_starts_to() {
        let stuck = |number, bytes| api::Pane {
            unread_input: Some(api::UnreadInput { number, bytes, ..api::UnreadInput::default() }),
            ..pane()
        };
        assert_eq!(events(&pane(), &stuck(1, 5)), [PaneEvent::Stuck]);
        assert!(events(&stuck(1, 5), &stuck(1, 90)).is_empty());
        assert!(events(&stuck(1, 90), &pane()).is_empty());
        assert_eq!(events(&stuck(1, 5), &stuck(2, 5)), [PaneEvent::Stuck]);
    }

    #[test]
    fn a_compaction_counts_and_a_clear_does_not() {
        let changed = |kind: api::ContextChangeKind, at_ms| api::Pane {
            context_change: Some(api::ContextChange { kind: kind.into(), at_ms }),
            ..pane()
        };
        let compacted = |at_ms| changed(api::ContextChangeKind::Compacted, at_ms);
        assert_eq!(events(&pane(), &compacted(5)), [PaneEvent::Compacted]);
        assert!(events(&compacted(5), &compacted(5)).is_empty());
        assert_eq!(events(&compacted(5), &compacted(6)), [PaneEvent::Compacted]);
        assert!(events(&pane(), &changed(api::ContextChangeKind::Cleared, 5)).is_empty());
    }

    #[test]
    fn a_pane_whose_id_was_not_minted_is_not_recorded() {
        let named = api::Pane { pane: "/Users/someone/plan".to_string(), ..pane() };
        assert_eq!(record(&named, PaneEvent::Created, End::default()), None);
        assert!(record(&pane(), PaneEvent::Created, End::default()).is_some());
    }
}
