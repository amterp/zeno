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
    /// Its agent ended abnormally, and nothing has taken its place.
    Crashed,
}

/// The id of the record that is the daemon's own reading of a plain shell pane's running
/// command. OSC 7501 names records only in letters, digits, `_.+-` and `/`, so no program can
/// write over it.
pub const COMMAND_STATUS_ID: &str = "@command";

impl ProgramStatus {
    /// Whether this is the daemon's reading of a shell's command rather than a program's report.
    pub fn is_command(&self) -> bool {
        self.id == COMMAND_STATUS_ID
    }

    /// Who reported it. A record from a daemon before 1.21 says nobody, and was OSC 7501.
    pub fn reported_by(&self) -> StateSource {
        match self.source() {
            StateSource::Unspecified => StateSource::Osc7501,
            source => source,
        }
    }

    fn is_active(&self) -> bool {
        matches!(self.state(), program_status::State::Working | program_status::State::Blocked)
    }
}

impl Pane {
    /// The terminal record that provides the state shown alongside agent detection.
    ///
    /// On a pane with no agent, a program's active OSC 7501 report comes first, then a running
    /// command, then whichever of a program's report and a finished command is newer: a
    /// program's finished reports last until it clears them, and would otherwise hide every
    /// command the pane runs after it.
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
        let program =
            self.program_status.iter().filter(|record| !record.is_command()).max_by_key(|record| {
                match record.state() {
                    State::Blocked => 5,
                    State::Working => 4,
                    State::Error => 3,
                    State::Done => 2,
                    State::Idle => 1,
                    State::Unspecified => 0,
                }
            });
        let command = self.program_status.iter().find(|record| record.is_command());
        match (program, command) {
            (Some(program), _) if program.is_active() => Some(program),
            (Some(program), Some(command)) if !command.is_active() => {
                Some(if command.since_ms > program.since_ms { command } else { program })
            }
            (program, command) => command.or(program),
        }
    }

    pub fn program_status_app<'a>(&'a self, record: &'a ProgramStatus) -> &'a str {
        if !record.app.is_empty() || record.id.is_empty() || record.is_command() {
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
                    source: record.reported_by().as_str(),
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
            // Waiting, done, crashed and unreachable are never detected, and of_pane lays only
            // stuck over what was.
            Shown::Waiting | Shown::Done | Shown::Unknown | Shown::Unreachable | Shown::Crashed => {
                PaneState::Unknown
            }
        }
    }

    /// The state a view shows: [`Pane::state`], with waiting over an idle agent that said what
    /// it waits on, and done over a finish nobody has seen unless the agent is busy again. A
    /// window also clears done for a pane it shows with the keyboard, which only it can know.
    /// Crashed comes before done: an agent that crashed mid-turn finished nothing.
    pub fn shown_state(&self) -> PaneState {
        if self.crash.is_some() && self.harness.is_none() {
            return PaneState::Crashed;
        }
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
            Self::Osc133 => "osc133",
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
    fn a_crash_shows_until_an_agent_is_in_the_pane_again() {
        let crash = Some(crate::PaneCrash { exit_status: 139, ..crate::PaneCrash::default() });
        let gone =
            Pane { harness: None, crash: crash.clone(), ..finished(pane(AgentState::Unknown)) };
        assert_eq!(gone.shown_state(), PaneState::Crashed, "ahead of done");
        assert_eq!(gone.state(), PaneState::Unknown, "detected nothing");
        let back = Pane { crash, ..pane(AgentState::Working) };
        assert_eq!(back.shown_state(), PaneState::Working);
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

    fn status(id: &str, state: program_status::State, since_ms: u64) -> ProgramStatus {
        let mut record = ProgramStatus { id: id.to_string(), since_ms, ..ProgramStatus::default() };
        record.set_state(state);
        if id == COMMAND_STATUS_ID {
            record.set_source(StateSource::Osc133);
        }
        record
    }

    fn shown(records: Vec<ProgramStatus>) -> Option<(String, StateSource)> {
        let pane = Pane { program_status: records, ..Pane::default() };
        pane.display_program_status().map(|record| (record.id.clone(), record.reported_by()))
    }

    #[test]
    fn a_programs_active_report_comes_before_a_command_and_a_running_command_before_old_reports() {
        use program_status::State::{Done, Error, Working};
        let osc = |id: &str| (id.to_string(), StateSource::Osc7501);
        let command = Some((COMMAND_STATUS_ID.to_string(), StateSource::Osc133));
        assert_eq!(
            shown(vec![status("sync", Working, 1), status(COMMAND_STATUS_ID, Working, 2)]),
            Some(osc("sync"))
        );
        assert_eq!(
            shown(vec![status("sync", Done, 5), status(COMMAND_STATUS_ID, Working, 2)]),
            command
        );
        assert_eq!(
            shown(vec![status("sync", Done, 1), status(COMMAND_STATUS_ID, Error, 2)]),
            command,
            "the newer finish"
        );
        assert_eq!(
            shown(vec![status("sync", Done, 3), status(COMMAND_STATUS_ID, Done, 2)]),
            Some(osc("sync"))
        );
        assert_eq!(shown(vec![status(COMMAND_STATUS_ID, Done, 2)]), command);
    }

    #[test]
    fn a_pane_with_an_agent_never_shows_a_command() {
        let mut agent = pane(AgentState::Idle);
        agent.trust_osc_7501 = true;
        agent.set_state_source(StateSource::Process);
        agent.program_status = vec![status(COMMAND_STATUS_ID, program_status::State::Working, 1)];
        assert_eq!(agent.display_program_status(), None);
    }

    #[test]
    fn an_older_daemons_record_was_a_programs_report() {
        assert_eq!(
            status("sync", program_status::State::Done, 1).reported_by(),
            StateSource::Osc7501
        );
    }
}
