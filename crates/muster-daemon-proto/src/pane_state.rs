//! The state a pane's agent is shown in, worked out from its record one way for every reader:
//! the daemon dating it and serving it to other programs, and the CLI answering with no window.

use crate::{AgentState, Pane, ProgramStatus, StateSource, program_status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneState {
    /// No agent in the pane, or none read yet.
    Unknown,
    Working,
    Blocked,
    Idle,
    /// Idle, having said what it waits on.
    Waiting,
    /// The agent's program has stopped reading its input, whatever detection last read.
    Stuck,
    /// It finished something nobody has seen.
    Done,
}

impl Pane {
    /// The terminal record that provides the state shown alongside agent detection.
    pub fn display_program_status(&self) -> Option<&ProgramStatus> {
        use program_status::State;

        if self.harness.is_some() {
            if !self.trust_osc_7501
                || self.state_source() != StateSource::Process
                || self.state() == PaneState::Stuck
            {
                return None;
            }
            return self.program_status.iter().find(|record| record.id.is_empty());
        }
        self.program_status.iter().max_by_key(|record| match record.state() {
            State::Blocked => 5,
            State::Working => 4,
            State::Error => 3,
            State::Done => 2,
            State::Idle => 1,
            State::Unspecified => 0,
        })
    }

    pub fn program_status_app<'a>(&'a self, record: &'a ProgramStatus) -> &'a str {
        if !record.app.is_empty() || record.id.is_empty() {
            return &record.app;
        }
        let parents = record.id.rmatch_indices('/').map(|(offset, _)| &record.id[..offset]);
        parents
            .chain(std::iter::once(""))
            .find_map(|id| {
                self.program_status.iter().find(|parent| parent.id == id && !parent.app.is_empty())
            })
            .map_or("", |parent| parent.app.as_str())
    }

    pub fn program_status_view(&self) -> muster_core::mirror::ProgramStatuses {
        use muster_core::mirror::{ProgramStatus, ProgramStatuses};
        ProgramStatuses {
            display_id: self.display_program_status().map(|record| record.id.clone()),
            records: self
                .program_status
                .iter()
                .map(|record| ProgramStatus {
                    id: record.id.clone(),
                    state: record.state().as_str(),
                    kind: record.kind().as_str(),
                    progress_percent: record.progress_percent,
                    app: self.program_status_app(record).to_string(),
                    title: record.title.clone(),
                    message: record.message.clone(),
                    since_ms: record.since_ms,
                })
                .collect(),
        }
    }

    /// What detection read, with stuck laid over it while the pane has an agent whose program
    /// has stopped reading: the state `state_since_ms` dates. Never waiting or done.
    pub fn state(&self) -> PaneState {
        use muster_core::AgentState as Shown;
        let detected = match self.agent_state() {
            AgentState::Working => Shown::Working,
            AgentState::Blocked => Shown::Blocked,
            AgentState::Idle => Shown::Idle,
            AgentState::Unknown => Shown::Unknown,
        };
        match Shown::of_pane(detected, self.harness.is_some(), self.unread_input.is_some()) {
            Shown::Working => PaneState::Working,
            Shown::Blocked => PaneState::Blocked,
            Shown::Idle => PaneState::Idle,
            Shown::Stuck => PaneState::Stuck,
            // Waiting, done and unreachable are never detected, and of_pane lays only stuck
            // over what was.
            Shown::Waiting | Shown::Done | Shown::Unknown | Shown::Unreachable => {
                PaneState::Unknown
            }
        }
    }

    /// The state a view shows: [`Pane::state`], with waiting over an idle agent that said what
    /// it waits on, and done over a finish nobody has seen unless the agent is busy again. A
    /// window also clears done for a pane it shows with the keyboard, which only it can know.
    pub fn shown_state(&self) -> PaneState {
        let waiting = self.facts.as_ref().is_some_and(|facts| facts.waiting.is_some());
        let state = match self.state() {
            PaneState::Idle if waiting => PaneState::Waiting,
            state => state,
        };
        match state {
            PaneState::Idle | PaneState::Unknown if self.finished_unseen => PaneState::Done,
            state => state,
        }
    }
}

impl StateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Hook => "hook",
            Self::Screen => "screen",
            Self::Process => "process",
            Self::Osc7501 => "osc7501",
        }
    }
}

impl program_status::State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
        }
    }
}

impl program_status::Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentFacts, UnreadInput};

    fn pane(state: AgentState) -> Pane {
        let mut pane = Pane { harness: Some("claude".to_string()), ..Pane::default() };
        pane.set_agent_state(state);
        pane
    }

    fn waiting(mut pane: Pane) -> Pane {
        pane.facts =
            Some(AgentFacts { waiting: Some("a build".to_string()), ..AgentFacts::default() });
        pane
    }

    fn stuck(mut pane: Pane) -> Pane {
        pane.unread_input = Some(UnreadInput::default());
        pane
    }

    fn finished(mut pane: Pane) -> Pane {
        pane.finished_unseen = true;
        pane
    }

    #[test]
    fn stuck_lies_over_what_was_read_and_only_with_an_agent() {
        assert_eq!(stuck(pane(AgentState::Working)).state(), PaneState::Stuck);
        let shell = Pane { harness: None, ..stuck(pane(AgentState::Unknown)) };
        assert_eq!(shell.state(), PaneState::Unknown, "a shell is never stuck");
    }

    #[test]
    fn waiting_and_done_are_shown_but_not_dated() {
        assert_eq!(waiting(pane(AgentState::Idle)).state(), PaneState::Idle);
        assert_eq!(waiting(pane(AgentState::Idle)).shown_state(), PaneState::Waiting);
        assert_eq!(finished(pane(AgentState::Idle)).state(), PaneState::Idle);
        assert_eq!(finished(pane(AgentState::Idle)).shown_state(), PaneState::Done);
        let gone = Pane { harness: None, ..finished(pane(AgentState::Unknown)) };
        assert_eq!(gone.shown_state(), PaneState::Done, "an agent that ended finished");
    }

    #[test]
    fn a_busy_agent_is_not_done_whatever_it_finished_before() {
        for busy in [
            finished(pane(AgentState::Working)),
            finished(pane(AgentState::Blocked)),
            finished(waiting(pane(AgentState::Idle))),
            finished(stuck(pane(AgentState::Idle))),
        ] {
            assert_ne!(busy.shown_state(), PaneState::Done, "{busy:?}");
        }
    }
}
