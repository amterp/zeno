//! When the daemon saw a pane's agent enter its current state (`Pane.state_since_ms`).
//!
//! The daemon dates the state it publishes, including the waiting and done overlays.

use std::time::{SystemTime, UNIX_EPOCH};

use muster_daemon_proto as proto;

/// Dates a change to the published state and updates the idle clock used by the helper plugin.
/// A resumed agent's first state stays undated when there is no date to carry forward.
pub(crate) fn date_idle(before_shown: proto::PaneState, record: &mut proto::Pane, now_ms: u64) {
    let shown = record.shown_state();
    if before_shown != shown
        && (before_shown != proto::PaneState::Unknown || record.state_since_ms.is_some())
    {
        record.state_since_ms = Some(now_ms);
    }
    if shown != proto::PaneState::Idle {
        record.idle_since_ms = None;
        return;
    }
    if before_shown == proto::PaneState::Idle {
        return;
    }
    record.idle_since_ms = record.state_since_ms;
}

/// Milliseconds since the Unix epoch, by this daemon's clock.
pub(crate) fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::AgentState::{Idle, Unknown, Working};

    fn pane(state: proto::AgentState, since: Option<u64>) -> proto::Pane {
        let mut record = proto::Pane {
            harness: (state != Unknown).then(|| "claude".to_string()),
            state_since_ms: since,
            ..proto::Pane::default()
        };
        record.set_agent_state(state);
        record
    }

    fn stuck(mut record: proto::Pane) -> proto::Pane {
        record.unread_input = Some(proto::UnreadInput::default());
        record
    }

    /// `record` once it has gone from `before` to the state it holds, at time 20.
    fn after(before: &proto::Pane, mut record: proto::Pane) -> Option<u64> {
        record.state_since_ms = before.state_since_ms;
        date_idle(before.shown_state(), &mut record, 20);
        record.state_since_ms
    }

    #[test]
    fn a_change_is_dated_and_anything_else_keeps_the_date() {
        assert_eq!(after(&pane(Idle, Some(10)), pane(Working, None)), Some(20));
        let titled = proto::Pane { title: "busy".to_string(), ..pane(Idle, None) };
        assert_eq!(after(&pane(Idle, Some(10)), titled), Some(10), "a title is not a state");
        assert_eq!(after(&pane(Working, Some(10)), pane(Unknown, None)), Some(20), "it left");
    }

    #[test]
    fn an_agent_met_without_a_date_stays_undated_until_it_changes() {
        assert_eq!(after(&pane(Unknown, None), pane(Idle, None)), None, "met already idle");
        assert_eq!(after(&pane(Idle, None), pane(Working, None)), Some(20), "then seen to work");
        assert_eq!(after(&pane(Unknown, Some(10)), pane(Idle, None)), Some(20), "seen to arrive");
    }

    #[test]
    fn stuck_is_a_state_of_its_own_whatever_was_read_under_it() {
        assert_eq!(after(&pane(Working, Some(10)), stuck(pane(Working, None))), Some(20));
        assert_eq!(after(&stuck(pane(Working, Some(10))), stuck(pane(Idle, None))), Some(10));
        assert_eq!(after(&stuck(pane(Idle, Some(10))), pane(Idle, None)), Some(20), "reading");
    }

    #[test]
    fn idle_since_tracks_shown_idle_after_waiting_and_done_overlays() {
        let mut p = pane(Working, Some(10));
        date_idle(proto::PaneState::Unknown, &mut p, 10);
        assert_eq!(p.idle_since_ms, None);

        // Working -> Done (finished_unseen): not shown idle yet.
        let before = p.shown_state();
        p.set_agent_state(Idle);
        p.finished_unseen = true;
        date_idle(before, &mut p, 20);
        assert_eq!(p.shown_state(), proto::PaneState::Done);
        assert_eq!(p.state_since_ms, Some(20));
        assert_eq!(p.idle_since_ms, None);

        // Done -> Idle dates both clocks.
        let before = p.shown_state();
        p.finished_unseen = false;
        date_idle(before, &mut p, 30);
        assert_eq!(p.shown_state(), proto::PaneState::Idle);
        assert_eq!(p.state_since_ms, Some(30));
        assert_eq!(p.idle_since_ms, Some(30));

        // Non-state updates while shown idle keep idle_since_ms.
        let before = p.shown_state();
        p.title = "still idle".into();
        date_idle(before, &mut p, 35);
        assert_eq!(p.idle_since_ms, Some(30));

        // Idle -> Waiting clears idle_since_ms; Waiting -> Idle sets a fresh timestamp.
        let before = p.shown_state();
        p.facts = Some(proto::AgentFacts {
            waiting: Some("build".into()),
            ..proto::AgentFacts::default()
        });
        date_idle(before, &mut p, 40);
        assert_eq!(p.shown_state(), proto::PaneState::Waiting);
        assert_eq!(p.idle_since_ms, None);

        let before = p.shown_state();
        p.facts = None;
        date_idle(before, &mut p, 50);
        assert_eq!(p.shown_state(), proto::PaneState::Idle);
        assert_eq!(p.state_since_ms, Some(50));
        assert_eq!(p.idle_since_ms, Some(50));

        // Idle -> Stuck clears idle_since_ms; Stuck -> Idle sets a fresh timestamp.
        let before = p.shown_state();
        p.unread_input = Some(proto::UnreadInput::default());
        date_idle(before, &mut p, 60);
        assert_eq!(p.shown_state(), proto::PaneState::Stuck);
        assert_eq!(p.idle_since_ms, None);

        let before = p.shown_state();
        p.unread_input = None;
        date_idle(before, &mut p, 70);
        assert_eq!(p.shown_state(), proto::PaneState::Idle);
        assert_eq!(p.idle_since_ms, Some(70));
    }
}
