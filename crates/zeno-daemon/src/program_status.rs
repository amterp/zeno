use zeno_daemon_proto::program_status::{Kind, State};
use zeno_daemon_proto::{Pane, ProgramStatus};
use zeno_vt::{ProgramStatusKind, ProgramStatusState, ShellStep};

use crate::clock;
use crate::command_status::{Command, CommandSettings, Owed};

const MAX_RECORDS: usize = 64;

pub(crate) fn finished_command(record: &ProgramStatus) -> bool {
    record.is_command() && completed(record)
}

pub(crate) fn finished_program(record: &ProgramStatus) -> bool {
    !record.is_command() && completed(record)
}

/// Applies what the terminal rendered, including a plain shell command that ended unseen.
pub(crate) fn apply_to_pane(pane: &mut Pane, records: Vec<ProgramStatus>) -> bool {
    if pane.program_status == records {
        return false;
    }
    if pane.harness.is_none() {
        let command = |records: &[ProgramStatus]| {
            records
                .iter()
                .find(|record| record.is_command())
                .map(|record| (record.state(), record.since_ms))
        };
        let next = command(&records);
        let before = command(&pane.program_status);
        if next != before {
            match next {
                Some((State::Done | State::Error, _)) => pane.finished_unseen = true,
                Some((State::Working, _)) => pane.finished_unseen = false,
                None if matches!(before, Some((State::Done | State::Error, _))) => {
                    pane.finished_unseen = false;
                }
                _ => {}
            }
        }
    }
    pane.program_status = records;
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Update {
    Set(ProgramStatus),
    Clear(String),
    Shell(Shell),
}

/// A step of a command, as the shell's integration reported it (OSC 133).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Shell {
    Prompt,
    CommandStart { command: String },
    CommandEnd { exit_code: Option<i32> },
}

impl From<ShellStep<'_>> for Update {
    fn from(step: ShellStep<'_>) -> Self {
        Self::Shell(match step {
            ShellStep::Prompt => Shell::Prompt,
            ShellStep::CommandStart { command } => {
                Shell::CommandStart { command: command.to_string() }
            }
            ShellStep::CommandEnd { exit_code } => Shell::CommandEnd { exit_code },
        })
    }
}

impl From<zeno_vt::ProgramStatus<'_>> for Update {
    fn from(report: zeno_vt::ProgramStatus<'_>) -> Self {
        let state = match report.state {
            ProgramStatusState::Idle => State::Idle,
            ProgramStatusState::Working => State::Working,
            ProgramStatusState::Done => State::Done,
            ProgramStatusState::Blocked => State::Blocked,
            ProgramStatusState::Error => State::Error,
            ProgramStatusState::Clear => return Self::Clear(report.id.to_string()),
        };
        let kind = match report.kind {
            Some(ProgramStatusKind::Permission) => Kind::Permission,
            Some(ProgramStatusKind::Question) => Kind::Question,
            Some(ProgramStatusKind::Auth) => Kind::Auth,
            None => Kind::Unspecified,
        };
        Self::Set(ProgramStatus {
            source: zeno_daemon_proto::StateSource::Osc7501.into(),
            id: report.id.to_string(),
            app: report.app.to_string(),
            title: display_text(report.title),
            message: display_text(report.message),
            state: state.into(),
            kind: kind.into(),
            progress_percent: report.progress_percent.map(u32::from),
            since_ms: 0,
        })
    }
}

pub(crate) fn display_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch, '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .collect()
}

#[derive(Debug, Default)]
pub(crate) struct Statuses {
    /// What programs reported, by OSC 7501.
    records: Vec<ProgramStatus>,
    generation: u64,
    foreground_job: Option<i32>,
    command: Command,
    pub(crate) has_agent: bool,
}

impl Statuses {
    /// The statuses a handed-over pane held, under this daemon's settings for commands, which
    /// can hide a command the old daemon showed: `shown` is left as what the pane now shows.
    pub(crate) fn restore(
        shown: &mut Vec<ProgramStatus>,
        foreground_job: Option<i32>,
        shell_integrated: bool,
        settings: &CommandSettings,
    ) -> Self {
        let (commands, records): (Vec<_>, Vec<_>) =
            shown.iter().cloned().partition(ProgramStatus::is_command);
        let start = records.len().saturating_sub(MAX_RECORDS);
        let mut command = commands
            .first()
            .map_or_else(|| Command::restore_idle(shell_integrated), Command::restore);
        command.settle(settings);
        let statuses =
            Self { records: records[start..].to_vec(), foreground_job, command, ..Self::default() };
        *shown = statuses.records();
        statuses
    }

    /// Whether the pane's shell has sent OSC 133 marks.
    pub(crate) fn shell_integrated(&self) -> bool {
        self.command.integrated()
    }

    /// Every record the pane shows: what programs reported, and the shell's running command.
    pub(crate) fn records(&self) -> Vec<ProgramStatus> {
        self.records.iter().cloned().chain(self.command.record()).collect()
    }

    pub(crate) fn set_command_settings(&mut self, settings: &CommandSettings) {
        self.command(|command| command.settle(settings));
    }

    /// Applies `change` to the shell's command, and counts a change in what the pane shows.
    pub(crate) fn command(&mut self, change: impl FnOnce(&mut Command)) {
        let before = self.command.record();
        change(&mut self.command);
        if self.command.record() != before {
            self.generation += 1;
        }
    }

    /// [`Command::owed_status`].
    pub(crate) fn owed_status(&self, now_ms: u64) -> Owed {
        self.command.owed_status(now_ms)
    }

    pub(crate) fn command_watches_screen(&self) -> bool {
        self.command.watches_screen()
    }

    pub(crate) fn command_wants_foreground(&self) -> bool {
        self.command.wants_foreground()
    }

    pub(crate) fn has_running_command(&self) -> bool {
        self.command.is_running() || self.has_active()
    }

    pub(crate) fn watching_for_next_job(&self) -> bool {
        !self.has_agent && !self.shell_integrated() && self.records.iter().any(completed)
    }

    pub(crate) fn foreground_job(&self) -> Option<i32> {
        self.foreground_job
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn update(&mut self, update: Update) {
        match update {
            Update::Set(record) => self.set(record),
            Update::Clear(id) => {
                self.retain(|record| {
                    !id.is_empty()
                        && record.id != id
                        && !record
                            .id
                            .strip_prefix(&id)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                });
            }
            Update::Shell(step) => {
                if matches!(step, Shell::Prompt | Shell::CommandEnd { .. }) {
                    self.expire();
                } else if !self.has_agent {
                    self.retain(|record| !completed(record));
                }
                self.command(|command| command.shell(&step, clock::now_ms()));
            }
        }
    }

    pub(crate) fn has_active(&self) -> bool {
        self.records.iter().any(|record| !completed(record))
    }

    pub(crate) fn typed(&mut self, input_ms: u64) {
        self.command(|command| command.typed(input_ms));
        if !self.has_agent {
            self.retain(|record| !completed(record) || record.since_ms >= input_ms);
        }
    }

    pub(crate) fn interrupted(&mut self, at_ms: u64) {
        self.command.interrupted(at_ms);
    }

    pub(crate) fn seen(&mut self, seen: &[ProgramStatus]) {
        if let Some(command) = seen.iter().find(|record| record.is_command()) {
            self.command(|current| current.seen(command));
        }
        self.retain(|record| !seen.contains(record));
    }

    pub(crate) fn observe_foreground(
        &mut self,
        shell: Option<i32>,
        foreground: Option<i32>,
        drained: bool,
    ) {
        let (Some(shell), Some(foreground)) = (shell, foreground) else { return };
        if foreground != shell {
            if self.foreground_job != Some(foreground) && self.watching_for_next_job() {
                self.retain(|record| !completed(record));
            }
            self.foreground_job = Some(foreground);
        } else if drained && self.foreground_job.is_some() {
            self.expire();
        }
    }

    pub(crate) fn observe_active_output(&mut self, shell: Option<i32>, foreground: Option<i32>) {
        if let (Some(shell), Some(foreground)) = (shell, foreground)
            && shell != foreground
        {
            self.foreground_job = Some(foreground);
        }
    }

    pub(crate) fn expire(&mut self) {
        self.foreground_job = None;
        self.retain(completed);
    }

    fn set(&mut self, mut record: ProgramStatus) {
        if let Some(index) = self.records.iter().position(|old| old.id == record.id) {
            let previous = &self.records[index];
            if previous.state == record.state {
                record.since_ms = previous.since_ms;
                if index + 1 == self.records.len() && *previous == record {
                    return;
                }
            }
            self.records.remove(index);
        } else if self.records.len() == MAX_RECORDS {
            self.records.remove(0);
        }
        if record.since_ms == 0 {
            record.since_ms = clock::now_ms();
        }
        self.records.push(record);
        self.generation += 1;
    }

    fn retain(&mut self, keep: impl FnMut(&ProgramStatus) -> bool) {
        let before = self.records.len();
        self.records.retain(keep);
        if self.records.len() != before {
            self.generation += 1;
        }
    }
}

fn completed(record: &ProgramStatus) -> bool {
    matches!(record.state(), State::Done | State::Error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_foreground_job_clears_finishes_only_on_a_plain_shell() {
        for has_agent in [false, true] {
            let mut statuses = Statuses { has_agent, ..Statuses::default() };
            let shell = Some(1);
            let old_job = Some(2);
            let next_job = Some(3);
            let finished = ProgramStatus { state: State::Error.into(), ..ProgramStatus::default() };
            statuses.observe_foreground(shell, old_job, false);
            statuses.update(Update::Set(finished.clone()));
            statuses.observe_foreground(shell, old_job, true);
            assert_eq!(statuses.records().len(), 1);
            statuses.observe_foreground(shell, shell, true);
            assert_eq!(statuses.records().len(), 1);
            statuses.observe_foreground(shell, next_job, false);
            assert_eq!(statuses.records().len(), usize::from(has_agent));
        }
    }
}
