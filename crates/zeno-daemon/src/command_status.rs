//! A plain shell pane's running command, read without the command's help.
//!
//! Most commands say nothing about themselves, so the daemon reads them off the shell: its
//! integration's OSC 133 says when a command starts and how it ended, and where a shell has no
//! integration - a bare `sh`, or the shell running a pane's `--run` command before it becomes an
//! interactive one - the terminal's foreground process says it instead. The reading is one
//! record among the pane's program statuses, under [`COMMAND_STATUS_ID`], so it is shown, waited
//! on and handed over as a program's own OSC 7501 report is.
//!
//! A command that takes over the screen (`vim`, `less`, `htop`) is somebody's interactive
//! program rather than work being done, and is not shown at all; nor is one an agent turned out
//! to be. A command that ends before [`Command::done_after_ms`] settles back to idle, so `ls`
//! asks nobody for anything, and so does one interrupted with Ctrl-C.
//!
//! A program the person names in `[shell] ignore_commands` is not shown either: an ssh wrapper
//! to a host without integration is one command for a whole session at someone else's prompt.

use std::sync::Arc;

use zeno_daemon_proto::program_status::State;
use zeno_daemon_proto::{self as proto, COMMAND_STATUS_ID, ProgramStatus, StateSource};

use crate::program_status::Shell;

/// What a command ended with when the person interrupted it: 128 + SIGINT.
const INTERRUPTED: i32 = 130;

/// How long to associate a nonzero exit with Ctrl-C, allowing for interrupt cleanup.
const INTERRUPT_WINDOW_MS: u64 = 2_000;

/// How long a command runs, by default, before its end is worth showing.
pub(crate) const DONE_AFTER_MS: u64 = 5_000;

/// What the settings say of a shell's commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandSettings {
    /// How long a command must run for its end to read done or error.
    pub(crate) done_after_ms: u64,
    /// The programs, by name, whose runs are not shown.
    pub(crate) ignored: Arc<[String]>,
}

impl Default for CommandSettings {
    fn default() -> Self {
        Self { done_after_ms: DONE_AFTER_MS, ignored: Arc::from([]) }
    }
}

impl CommandSettings {
    pub(crate) fn of(settings: &proto::Settings) -> Self {
        let Some(shell) = &settings.shell else { return Self::default() };
        Self {
            done_after_ms: shell
                .command_done_after_seconds
                .map_or(DONE_AFTER_MS, |seconds| u64::from(seconds) * 1_000),
            ignored: Arc::from(shell.ignore_commands.as_slice()),
        }
    }

    /// Whether `command`, a command line or a process's name, runs a program named to be ignored:
    /// its first word, without its directory.
    fn ignores(&self, command: &str) -> bool {
        let Some(first) = command.split_whitespace().next() else { return false };
        let name = first.rsplit('/').next().unwrap_or(first);
        self.ignored.iter().any(|ignored| ignored == name)
    }
}

/// What holds the terminal's foreground, read from its processes when the shell has no
/// integration to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Foreground {
    /// The shell alone, at its prompt or between commands.
    Shell,
    /// A command, by one of its processes.
    Command(Process),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    /// The kernel's name for it, which changes only when it becomes another program.
    pub(crate) program: String,
    /// What it calls itself, which is what is shown.
    pub(crate) name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Command {
    /// Whether the shell's integration has reported anything. From then on it alone says when
    /// commands run, since it can tell a command's own children from the shell's.
    integrated: bool,
    /// Whether the shell has finished starting: it sent an OSC 133 mark, somebody typed into
    /// the pane, or the script running the pane's own command said it starts it. Until then a
    /// process in the foreground is the shell's startup files at work, which nobody is waiting
    /// on: a `--run` pane's login profile runs `path_helper` before the command, for one.
    begun: bool,
    phase: Phase,
    /// How the last command ended, when its shell said, until the next one starts or the status
    /// is taken. Kept whether or not the command was shown: an agent's is hidden, and its status
    /// is what tells a crash from a quit.
    exit: Option<Exit>,
    /// What `exit` is the status of.
    exit_of: ExitOf,
    /// Whether the script running the pane's own command has said it starts it and not yet how it
    /// ended.
    run_running: bool,
    owed: Owed,
    /// Until when a status said is that of an agent detection has not found, which reported its
    /// session.
    unnamed_agent_until_ms: Option<u64>,
    settings: CommandSettings,
}

/// Whether the shell still owes the status of an agent that has left the pane. On a busy machine
/// the agent can be seen gone before its shell has run to say how it ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Owed {
    #[default]
    Nothing,
    Until {
        ms: u64,
    },
    /// Said, or none is coming.
    Settled(Option<Exit>),
}

/// How long a shell may take to say how its agent ended. It says so as soon as it runs again, so
/// one that takes longer has gone too, or runs behind a connection that has.
pub(crate) const STATUS_OWED_FOR_MS: u64 = 5_000;

/// How long after an agent's report detection may still not have found it. One that lives longer
/// is found, so a status said later is some other program's, such as a script that ran the agent.
const UNNAMED_AGENT_FOR_MS: u64 = 15_000;

/// What a pane's shell has said of how the agent that left it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Said(Exit),
    /// Nothing yet, and it will.
    Owed,
    Unsaid,
}

/// What a status said was the status of.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ExitOf {
    /// The command the pane was made to run.
    #[default]
    Run,
    /// A line typed at a shell, and whether it ran one command.
    Line { one_command: bool },
    /// A line its shell did not name, or that started before this daemon had the pane.
    UnknownLine,
}

/// The status a command ended with, and when the daemon heard it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exit {
    pub(crate) status: i32,
    pub(crate) at_ms: u64,
}

impl Default for Command {
    fn default() -> Self {
        Self {
            integrated: false,
            begun: false,
            phase: Phase::Idle,
            exit: None,
            exit_of: ExitOf::default(),
            run_running: false,
            owed: Owed::Nothing,
            unnamed_agent_until_ms: None,
            settings: CommandSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Idle,
    Running(Running),
    /// The done or error record a command that ran long enough left.
    Finished(ProgramStatus),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Running {
    started_ms: u64,
    interrupted_at_ms: Option<u64>,
    command: String,
    source: StateSource,
    /// The process it was read from, where the shell did not say.
    process: Option<Process>,
    /// False once the command took over the screen or turned out to be an agent.
    shown: bool,
    /// Whether the pane's agent was seen in the terminal's foreground while it ran.
    agent: bool,
}

impl Command {
    /// The command a handed-over `record` describes.
    pub(crate) fn restore(record: &ProgramStatus) -> Self {
        let phase = match record.state() {
            State::Working => Phase::Running(Running {
                started_ms: record.since_ms,
                interrupted_at_ms: None,
                command: record.title.clone(),
                source: record.source(),
                process: None,
                shown: true,
                agent: false,
            }),
            State::Done | State::Error => Phase::Finished(record.clone()),
            _ => Phase::Idle,
        };
        Self {
            integrated: record.source() == StateSource::Osc133,
            begun: true,
            phase,
            ..Self::default()
        }
    }

    /// The command a handed-over pane with no record was running: none shown, in a shell long
    /// started, which is `integrated` when it sent OSC 133 marks.
    pub(crate) fn restore_idle(integrated: bool) -> Self {
        Self { integrated, begun: true, ..Self::default() }
    }

    pub(crate) fn integrated(&self) -> bool {
        self.integrated
    }

    pub(crate) fn is_running(&self) -> bool {
        self.run_running || matches!(self.phase, Phase::Running(_))
    }

    /// Takes the settings now given. A running command they now ignore stops showing, as one
    /// started under them would never have shown.
    pub(crate) fn settle(&mut self, settings: &CommandSettings) {
        self.settings = settings.clone();
        if let Phase::Running(running) = &self.phase
            && self.settings.ignores(&running.command)
        {
            self.hide();
        }
    }

    /// The script running the pane's own command is about to start it
    /// ([`zeno_detect::RUN_STARTED_OSC`]).
    pub(crate) fn run_started(&mut self) {
        self.begun = true;
        self.run_running = true;
    }

    /// The pane's own command ended with `status`, as the script that ran it says
    /// ([`zeno_detect::RUN_ENDED_OSC`]).
    pub(crate) fn run_ended(&mut self, status: i32, now_ms: u64) {
        self.run_running = false;
        self.exit = Some(Exit { status, at_ms: now_ms });
        self.exit_of = ExitOf::Run;
        self.settle_owed();
    }

    /// How the last command ended, once: the caller is who acts on it.
    pub(crate) fn take_exit(&mut self) -> Option<Exit> {
        self.exit.take()
    }

    /// How the agent that has just left the pane ended, or whether its shell has yet to say, in
    /// which case [`Command::owed_status`] has the answer later. A shell says one status for a
    /// whole line, so none is waited for where more than the agent ran:
    /// `run_is_one_command` says whether that is so of the pane's own command.
    pub(crate) fn agent_left(&mut self, now_ms: u64, run_is_one_command: bool) -> Ending {
        self.owed = Owed::Nothing;
        if let Some(exit) = self.take_exit() {
            return Ending::Said(exit);
        }
        let owes = match &self.phase {
            // A shell that is itself the pane's command says so of each line typed in it.
            Phase::Running(run) if run.source == StateSource::Osc133 => {
                run.agent && runs_one_command(&run.command)
            }
            _ => self.run_running && run_is_one_command,
        };
        if !owes {
            return Ending::Unsaid;
        }
        self.owed = Owed::Until { ms: now_ms.saturating_add(STATUS_OWED_FOR_MS) };
        Ending::Owed
    }

    /// What has come of the status the shell owed: settled with none when something else ran
    /// first or the time ran out.
    pub(crate) fn owed_status(&self, now_ms: u64) -> Owed {
        match self.owed {
            Owed::Until { ms } if now_ms >= ms => Owed::Settled(None),
            owed => owed,
        }
    }

    pub(crate) fn forget_owed_status(&mut self) {
        self.owed = Owed::Nothing;
        self.unnamed_agent_until_ms = None;
    }

    /// An agent has reported its session from a pane where detection has found none. It can end
    /// before detection next looks, so its status is handed on as it is said, which is now if it
    /// has ended already. Not where more than the agent runs, as in [`Command::agent_left`].
    pub(crate) fn unnamed_agent_reported(&mut self, now_ms: u64, run_is_one_command: bool) {
        if self.owed != Owed::Nothing {
            return;
        }
        if let Some(exit) = self.exit {
            let its_own = match self.exit_of {
                ExitOf::Run => run_is_one_command,
                ExitOf::Line { one_command } => one_command,
                ExitOf::UnknownLine => crate::crash::signal_name(exit.status).is_some(),
            };
            if its_own {
                self.owed = Owed::Settled(self.exit.take());
            }
            return;
        }
        let alone = match &self.phase {
            Phase::Running(run) if run.source == StateSource::Osc133 => {
                runs_one_command(&run.command)
            }
            _ => run_is_one_command,
        };
        if alone {
            self.unnamed_agent_until_ms = Some(now_ms.saturating_add(UNNAMED_AGENT_FOR_MS));
        }
    }

    /// Forgets a wait [`Command::owed_status`] has said the end of, and not one begun since.
    pub(crate) fn forget_settled_status(&mut self, now_ms: u64) {
        if matches!(self.owed_status(now_ms), Owed::Settled(_)) {
            self.owed = Owed::Nothing;
        }
    }

    /// Another command than the agent runs in the pane, so a status said from now on is not the
    /// agent's.
    pub(crate) fn another_runs(&mut self) {
        if matches!(self.owed, Owed::Until { .. }) {
            self.owed = Owed::Settled(None);
        }
    }

    /// The command ended, with the status now in `exit` if its shell said one.
    fn settle_owed(&mut self) {
        let unnamed = match (self.unnamed_agent_until_ms.take(), self.exit) {
            (Some(until_ms), Some(exit)) => exit.at_ms <= until_ms,
            _ => false,
        };
        if unnamed || matches!(self.owed, Owed::Until { .. }) {
            self.owed = Owed::Settled(self.exit.take());
        }
    }

    /// The record the pane shows, if any.
    pub(crate) fn record(&self) -> Option<ProgramStatus> {
        match &self.phase {
            Phase::Idle => None,
            Phase::Running(running) if !running.shown => None,
            Phase::Running(running) => {
                Some(record(State::Working, running.started_ms, &running.command, running.source))
            }
            Phase::Finished(record) => Some(record.clone()),
        }
    }

    pub(crate) fn shell(&mut self, step: &Shell, now_ms: u64) {
        self.integrated = true;
        self.begun = true;
        match step {
            Shell::CommandStart { command } => {
                self.another_runs();
                self.start(command, StateSource::Osc133, None, now_ms);
            }
            Shell::CommandEnd { exit_code } => {
                // Before the phase is asked: a command hidden as an agent's, or one a daemon
                // that took the pane over never saw start, still says how it ended. An end
                // with no status keeps the one already heard: fish and zsh write a bare one
                // with their first prompt, after a pane's run script has said its command's.
                if let Some(status) = *exit_code {
                    self.exit = Some(Exit { status, at_ms: now_ms });
                    self.exit_of = match &self.phase {
                        Phase::Running(run)
                            if run.source == StateSource::Osc133 && !run.command.is_empty() =>
                        {
                            ExitOf::Line { one_command: runs_one_command(&run.command) }
                        }
                        _ => ExitOf::UnknownLine,
                    };
                }
                let unnamed = matches!(&self.phase, Phase::Running(run) if run.command.is_empty());
                self.end(*exit_code, now_ms);
                self.settle_owed();
                // The shell did not say what the line runs, and more than the agent may have:
                // a signal is then the only status that tells of a crash.
                if let Owed::Settled(exit) = &mut self.owed
                    && unnamed
                {
                    *exit = exit.filter(|exit| crate::crash::signal_name(exit.status).is_some());
                }
            }
            // A prompt during a command integrated as this one is is another shell's: one the
            // command started, or one at the far end of an ssh. Its own commands are tracked in
            // turn, and how the outer command ends cannot be known. A prompt after a command the
            // foreground process was read for is the shell it ran in coming back.
            Shell::Prompt => {
                self.settle_owed();
                match &self.phase {
                    Phase::Running(running) if running.source == StateSource::Process => {
                        self.end(None, now_ms);
                    }
                    Phase::Running(_) => self.phase = Phase::Idle,
                    Phase::Idle | Phase::Finished(_) => {}
                }
            }
        }
    }

    /// Whether a running command might still take over the screen, which only the screen can say.
    pub(crate) fn watches_screen(&self) -> bool {
        matches!(&self.phase, Phase::Running(running) if running.shown)
    }

    /// The running command is an interactive program or an agent, not work to show or finish.
    pub(crate) fn hide(&mut self) {
        if let Phase::Running(running) = &mut self.phase {
            running.shown = false;
        }
    }

    /// The pane's agent is what holds the terminal's foreground.
    pub(crate) fn runs_agent(&mut self) {
        if let Phase::Running(running) = &mut self.phase {
            running.agent = true;
        }
    }

    /// The person typed into the pane at `input_ms`: a command that finished before it has been
    /// seen.
    pub(crate) fn typed(&mut self, input_ms: u64) {
        self.begun = true;
        if let Phase::Finished(record) = &self.phase
            && input_ms > record.since_ms
        {
            self.phase = Phase::Idle;
        }
    }

    pub(crate) fn interrupted(&mut self, at_ms: u64) {
        if let Phase::Running(running) = &mut self.phase {
            running.interrupted_at_ms = Some(at_ms);
        }
    }

    pub(crate) fn seen(&mut self, seen: &ProgramStatus) {
        if matches!(&self.phase, Phase::Finished(record) if record == seen) {
            self.phase = Phase::Idle;
        }
    }

    /// Whether the foreground process is wanted, which it is only without the shell's integration.
    pub(crate) fn wants_foreground(&self) -> bool {
        !self.integrated
    }

    /// What the terminal's foreground holds, read only without integration.
    pub(crate) fn foreground(&mut self, foreground: &Foreground, now_ms: u64) {
        if self.integrated {
            return;
        }
        match (foreground, &self.phase) {
            (Foreground::Command(_), Phase::Idle | Phase::Finished(_)) if !self.begun => {}
            (Foreground::Shell, Phase::Idle | Phase::Finished(_)) => {}
            (Foreground::Command(process), Phase::Running(_)) => self.became(process),
            (Foreground::Command(process), Phase::Idle | Phase::Finished(_)) => {
                let (name, process) = (&process.name, Some(process.clone()));
                self.start(name, StateSource::Process, process, now_ms);
            }
            (Foreground::Shell, Phase::Running(_)) => self.end(None, now_ms),
        }
    }

    /// Names the running command anew when its own process has become another program. A shell
    /// forks a copy of itself that then becomes the command, and a look between the two reads the
    /// shell's name.
    fn became(&mut self, process: &Process) {
        let Phase::Running(running) = &mut self.phase else { return };
        let another_program = running
            .process
            .as_ref()
            .is_some_and(|read| read.pid == process.pid && read.program != process.program);
        if !another_program {
            return;
        }
        running.command.clone_from(&process.name);
        running.process = Some(process.clone());
        if self.settings.ignores(&process.name) {
            self.hide();
        }
    }

    fn start(&mut self, command: &str, source: StateSource, process: Option<Process>, now_ms: u64) {
        // One read from the foreground can be the shell's own startup files at work, after a pane's
        // run script has said how its command ended.
        if source == StateSource::Osc133 {
            self.exit = None;
            self.unnamed_agent_until_ms = None;
        }
        self.phase = Phase::Running(Running {
            started_ms: now_ms,
            interrupted_at_ms: None,
            command: command.to_string(),
            source,
            process,
            shown: !self.settings.ignores(command),
            agent: false,
        });
    }

    /// The running command ended, with `exit_code` when the shell said.
    fn end(&mut self, exit_code: Option<i32>, now_ms: u64) {
        let Phase::Running(running) = &self.phase else { return };
        let ran_ms = now_ms.saturating_sub(running.started_ms);
        let interrupted = running
            .interrupted_at_ms
            .and_then(|at_ms| now_ms.checked_sub(at_ms))
            .is_some_and(|elapsed_ms| elapsed_ms <= INTERRUPT_WINDOW_MS);
        let state = match exit_code {
            _ if !running.shown || ran_ms < self.settings.done_after_ms => None,
            Some(INTERRUPTED) => None,
            Some(0) | None => Some(State::Done),
            Some(_) if interrupted => None,
            Some(_) => Some(State::Error),
        };
        self.phase = state.map_or(Phase::Idle, |state| {
            let mut finished = record(state, now_ms, &running.command, running.source);
            if let Some(code) = exit_code.filter(|&code| code != 0) {
                finished.message = format!("exit {code}");
            }
            Phase::Finished(finished)
        });
    }
}

/// Whether `line` runs one command, whose status is then the line's. One that cannot be read so
/// simply, such as a substitution holding a `;`, is taken to run more.
pub(crate) fn runs_one_command(line: &str) -> bool {
    // These turn a command's status around.
    if matches!(line.split_whitespace().next(), Some("!" | "not")) {
        return false;
    }
    let mut before = ' ';
    let mut quote = None;
    let mut chars = line.trim().chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (None | Some('"'), '\\') => {
                chars.next();
            }
            (Some(open), _) if open == ch => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '&') if before == '>' => {}
            (None, ';' | '&' | '|' | '\n') => return false,
            _ => {}
        }
        before = ch;
    }
    quote.is_none()
}

fn record(state: State, since_ms: u64, command: &str, source: StateSource) -> ProgramStatus {
    let mut record = ProgramStatus {
        id: COMMAND_STATUS_ID.to_string(),
        title: crate::program_status::display_text(command),
        since_ms,
        ..ProgramStatus::default()
    };
    record.set_state(state);
    record.set_source(source);
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str) -> Foreground {
        process_at(7, name)
    }

    fn process_at(pid: u32, name: &str) -> Foreground {
        Foreground::Command(Process { pid, program: name.to_string(), name: name.to_string() })
    }

    fn start(command: &mut Command, at_ms: u64) {
        command.shell(&Shell::CommandStart { command: "cargo test".to_string() }, at_ms);
    }

    fn end(command: &mut Command, exit_code: Option<i32>, at_ms: u64) {
        command.shell(&Shell::CommandEnd { exit_code }, at_ms);
    }

    fn state(command: &Command) -> Option<State> {
        command.record().map(|record| record.state())
    }

    #[test]
    fn a_command_reads_working_then_done_or_error_once_it_ran_long_enough() {
        for (exit, ended) in
            [(Some(0), State::Done), (None, State::Done), (Some(101), State::Error)]
        {
            let mut command = Command::default();
            start(&mut command, 1_000);
            let running = command.record().unwrap();
            assert_eq!((running.state(), running.title.as_str()), (State::Working, "cargo test"));
            assert_eq!(running.source(), StateSource::Osc133);
            end(&mut command, exit, 7_000);
            let finished = command.record().unwrap();
            assert_eq!((finished.state(), finished.since_ms), (ended, 7_000), "{exit:?}");
        }
    }

    #[test]
    fn a_short_command_or_an_interrupted_one_settles_idle() {
        for (exit, ran_ms) in [(Some(0), 4_999), (Some(1), 10), (Some(130), 60_000)] {
            let mut command = Command::default();
            start(&mut command, 0);
            end(&mut command, exit, ran_ms);
            assert_eq!(state(&command), None, "{exit:?} after {ran_ms} ms");
        }
    }

    #[test]
    fn ctrl_c_only_suppresses_failures_of_the_command_it_interrupted() {
        let mut command = Command::default();
        command.interrupted(999);
        start(&mut command, 1_000);
        command.interrupted(7_000);
        end(&mut command, Some(2), 7_000 + INTERRUPT_WINDOW_MS);
        assert_eq!(state(&command), None);
        assert_eq!(command.take_exit().map(|exit| exit.status), Some(2));

        start(&mut command, 10_000);
        command.interrupted(16_000);
        end(&mut command, Some(2), 16_001 + INTERRUPT_WINDOW_MS);
        assert_eq!(state(&command), Some(State::Error));

        start(&mut command, 20_000);
        command.interrupted(26_000);
        start(&mut command, 26_001);
        command.settle(&CommandSettings { done_after_ms: 0, ..Default::default() });
        end(&mut command, Some(2), 26_002);
        assert_eq!(state(&command), Some(State::Error));
    }

    #[test]
    fn the_threshold_is_the_commands_own_setting() {
        let mut command = Command::default();
        command.settle(&CommandSettings { done_after_ms: 0, ..CommandSettings::default() });
        start(&mut command, 0);
        end(&mut command, Some(1), 1);
        assert_eq!(state(&command), Some(State::Error));
    }

    #[test]
    fn a_command_on_the_alternate_screen_or_found_to_be_an_agent_is_never_shown() {
        let mut command = Command::default();
        start(&mut command, 0);
        assert!(command.watches_screen());
        command.hide();
        assert!(!command.watches_screen());
        assert_eq!(state(&command), None);
        end(&mut command, Some(0), 60_000);
        assert_eq!(state(&command), None, "leaving vim is not finishing work");
    }

    #[test]
    fn a_finished_command_clears_when_typed_after_or_when_the_next_one_starts() {
        let mut command = Command::default();
        start(&mut command, 0);
        end(&mut command, Some(0), 10_000);
        command.shell(&Shell::Prompt, 10_001);
        command.typed(9_000);
        assert_eq!(state(&command), Some(State::Done), "the prompt and older input leave it");
        command.typed(10_500);
        assert_eq!(state(&command), None);
        start(&mut command, 20_000);
        end(&mut command, Some(0), 30_000);
        start(&mut command, 31_000);
        assert_eq!(state(&command), Some(State::Working));
    }

    #[test]
    fn a_prompt_inside_a_command_withdraws_it_without_finishing_it() {
        let mut command = Command::default();
        start(&mut command, 0);
        command.shell(&Shell::Prompt, 60_000);
        assert_eq!(state(&command), None, "ssh reaching a remote prompt is not done");
        end(&mut command, Some(0), 120_000);
        assert_eq!(state(&command), None);
    }

    #[test]
    fn without_integration_the_foreground_says_when_a_command_runs() {
        let mut command = Command::default();
        assert!(command.wants_foreground());
        command.typed(0);
        command.foreground(&process("sleep"), 0);
        let running = command.record().unwrap();
        assert_eq!((running.state(), running.source()), (State::Working, StateSource::Process));
        command.foreground(&process("sleep"), 3_000);
        assert_eq!(command.record().unwrap().since_ms, 0);
        command.foreground(&Foreground::Shell, 6_000);
        assert_eq!(state(&command), Some(State::Done), "no exit code, so never error");
    }

    #[test]
    fn a_command_is_named_for_the_program_its_process_became() {
        let mut command = Command::default();
        command.settle(&ignoring(&["ssh-wrap"]));
        command.typed(0);
        command.foreground(&process_at(7, "dash"), 0);
        command.foreground(&process_at(8, "cc"), 300);
        assert_eq!(command.record().unwrap().title, "dash", "another process of the command");
        command.foreground(&process_at(7, "cargo"), 600);
        let running = command.record().unwrap();
        assert_eq!((running.title.as_str(), running.since_ms), ("cargo", 0));

        command.foreground(&Foreground::Shell, 900);
        command.typed(1_000);
        command.foreground(&process_at(9, "dash"), 1_100);
        command.foreground(&process_at(9, "ssh-wrap"), 1_400);
        assert_eq!(state(&command), None, "the person asked not to see it");
        command.foreground(&process_at(9, "ssh"), 1_700);
        assert_eq!(state(&command), None, "nor what it became");
        command.foreground(&Foreground::Shell, 9_000);
        assert_eq!(state(&command), None);
    }

    #[test]
    fn a_run_commands_shell_coming_back_with_integration_finishes_it() {
        let mut command = Command::default();
        command.run_started();
        command.foreground(&process("cargo"), 0);
        command.shell(&Shell::Prompt, 9_000);
        assert_eq!(state(&command), Some(State::Done));
        assert!(!command.wants_foreground());
        command.foreground(&process("vim"), 10_000);
        assert_eq!(state(&command), Some(State::Done), "integration alone speaks now");
    }

    #[test]
    fn what_a_shells_startup_files_run_before_anybody_types_is_not_a_command() {
        let mut command = Command::default();
        command.foreground(&process("pyenv"), 0);
        assert_eq!(state(&command), None);
        command.foreground(&Foreground::Shell, 100);
        command.foreground(&process("ssh-add"), 200);
        command.foreground(&Foreground::Shell, 9_000);
        assert_eq!(state(&command), None, "a slow startup asks nobody for anything");
        command.typed(9_500);
        command.foreground(&process("make"), 10_000);
        assert_eq!(state(&command), Some(State::Working));

        let mut handed_over = Command::restore_idle(false);
        handed_over.foreground(&process("make"), 0);
        assert_eq!(state(&handed_over), Some(State::Working), "a shell long started");
    }

    #[test]
    fn a_run_panes_profile_is_not_its_command() {
        let mut command = Command::default();
        command.foreground(&process("path_helper"), 0);
        command.foreground(&Foreground::Shell, 50);
        assert_eq!(state(&command), None, "the login profile, before the command starts");
        command.run_started();
        command.foreground(&process("cargo"), 100);
        assert_eq!(command.record().unwrap().title, "cargo");
    }

    fn ignoring(names: &[&str]) -> CommandSettings {
        let ignored: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        CommandSettings { done_after_ms: 0, ignored: Arc::from(ignored) }
    }

    #[test]
    fn a_program_named_to_be_ignored_never_shows_by_either_reading() {
        let mut command = Command::default();
        command.settle(&ignoring(&["ssh-wrap"]));
        for line in ["ssh-wrap devenv", "/opt/tools/bin/ssh-wrap --tty devenv", "ssh-wrap"] {
            command.shell(&Shell::CommandStart { command: line.to_string() }, 0);
            assert_eq!(state(&command), None, "{line}");
            end(&mut command, Some(0), 60_000);
            assert_eq!(state(&command), None, "{line} ends asking nobody for anything");
        }
        command.shell(&Shell::CommandStart { command: "ssh-wrapper devenv".into() }, 0);
        assert_eq!(state(&command), Some(State::Working), "a name is matched whole");

        let mut bare = Command::restore_idle(false);
        bare.settle(&ignoring(&["ssh-wrap"]));
        bare.foreground(&process("ssh-wrap"), 0);
        assert_eq!(state(&bare), None);
        bare.foreground(&Foreground::Shell, 60_000);
        assert_eq!(state(&bare), None);
        bare.foreground(&process("make"), 61_000);
        assert_eq!(state(&bare), Some(State::Working));
    }

    #[test]
    fn a_running_command_named_later_stops_showing() {
        let mut command = Command::default();
        command.shell(&Shell::CommandStart { command: "ssh-wrap devenv".into() }, 0);
        assert_eq!(state(&command), Some(State::Working));
        command.settle(&ignoring(&["ssh-wrap"]));
        assert_eq!(state(&command), None);
        end(&mut command, Some(0), 60_000);
        assert_eq!(state(&command), None);
    }

    #[test]
    fn how_a_command_ended_is_kept_until_taken_or_the_next_one_starts() {
        let mut command = Command::default();
        start(&mut command, 0);
        command.hide();
        end(&mut command, Some(139), 2_000);
        assert_eq!(command.take_exit(), Some(Exit { status: 139, at_ms: 2_000 }), "hidden or not");
        assert_eq!(command.take_exit(), None);

        end(&mut command, Some(1), 3_000);
        assert!(command.take_exit().is_some(), "a command this daemon never saw start");
        end(&mut command, Some(1), 3_000);
        start(&mut command, 4_000);
        assert_eq!(command.take_exit(), None, "the next command's is not the last one's");

        command.run_ended(137, 5_000);
        assert_eq!(command.take_exit(), Some(Exit { status: 137, at_ms: 5_000 }));
    }

    /// Fish and zsh end a command with no status as they draw their first prompt, which comes
    /// after a pane's run script has said how the pane's own command ended.
    #[test]
    fn an_end_with_no_status_keeps_the_one_already_heard() {
        let mut command = Command::default();
        command.run_ended(139, 1_000);
        end(&mut command, None, 1_200);
        assert_eq!(command.take_exit(), Some(Exit { status: 139, at_ms: 1_000 }));
    }

    #[test]
    fn a_shells_startup_files_leave_how_its_run_command_ended() {
        let mut command = Command::default();
        command.run_started();
        command.run_ended(139, 1_000);
        command.foreground(&process("path_helper"), 1_100);
        assert_eq!(command.take_exit(), Some(Exit { status: 139, at_ms: 1_000 }));
    }

    #[test]
    fn a_shell_owes_a_status_only_while_its_command_has_not_ended() {
        let mut command = Command::default();
        assert_eq!(
            command.agent_left(0, true),
            Ending::Unsaid,
            "nothing says how its commands end"
        );
        command.run_started();
        assert_eq!(command.agent_left(0, true), Ending::Owed);
        assert_eq!(
            command.owed_status(STATUS_OWED_FOR_MS - 1),
            Owed::Until { ms: STATUS_OWED_FOR_MS }
        );
        assert_eq!(command.owed_status(STATUS_OWED_FOR_MS), Owed::Settled(None), "it never said");
        command.run_ended(137, 2_000);
        let said = Exit { status: 137, at_ms: 2_000 };
        assert_eq!(command.owed_status(2_000), Owed::Settled(Some(said)));

        start(&mut command, 3_000);
        end(&mut command, Some(1), 4_000);
        assert_eq!(command.agent_left(4_100, true), Ending::Said(Exit { status: 1, at_ms: 4_000 }));
        assert_eq!(command.owed_status(60_000), Owed::Nothing, "nothing was owed");
        assert_eq!(command.agent_left(4_200, true), Ending::Unsaid, "its command ended with none");
    }

    #[test]
    fn what_ends_or_starts_without_a_status_settles_an_owed_one_as_unsaid() {
        let next = Shell::CommandStart { command: "make".to_string() };
        for step in [Shell::CommandEnd { exit_code: None }, Shell::Prompt, next] {
            let mut command = Command::default();
            start(&mut command, 0);
            command.runs_agent();
            assert_eq!(command.agent_left(10, true), Ending::Owed);
            command.shell(&step, 20);
            end(&mut command, Some(1), 30);
            assert_eq!(command.owed_status(30), Owed::Settled(None), "{step:?}");
        }
    }

    #[test]
    fn a_command_no_agent_was_seen_in_owes_no_agents_status() {
        let mut command = Command::default();
        start(&mut command, 0);
        command.runs_agent();
        end(&mut command, Some(0), 10);
        start(&mut command, 20);
        assert_eq!(command.agent_left(30, true), Ending::Unsaid, "the next command runs");
        end(&mut command, Some(1), 40);
        assert_eq!(command.owed_status(40), Owed::Nothing);
    }

    #[test]
    fn an_agent_nobody_named_is_owed_the_status_said_soon_after_its_report() {
        let said = |status| Owed::Settled(Some(status));
        let mut command = Command::default();
        command.run_started();
        command.unnamed_agent_reported(1_000, true);
        command.run_ended(3, 2_000);
        assert_eq!(command.owed_status(2_000), said(Exit { status: 3, at_ms: 2_000 }));

        let mut before_its_report = Command::default();
        before_its_report.run_started();
        before_its_report.run_ended(3, 900);
        before_its_report.unnamed_agent_reported(1_000, true);
        assert_eq!(before_its_report.owed_status(1_000), said(Exit { status: 3, at_ms: 900 }));

        let mut a_script_after = Command::default();
        a_script_after.run_started();
        a_script_after.unnamed_agent_reported(1_000, true);
        a_script_after.run_ended(3, 1_001 + UNNAMED_AGENT_FOR_MS);
        assert_eq!(a_script_after.owed_status(20_000), Owed::Nothing);

        let mut more_than_it = Command::default();
        more_than_it.run_started();
        more_than_it.unnamed_agent_reported(1_000, false);
        more_than_it.run_ended(3, 2_000);
        assert_eq!(more_than_it.owed_status(2_000), Owed::Nothing);
    }

    #[test]
    fn a_line_that_ended_before_its_agents_report_is_judged_as_one_still_running_is() {
        let reported_after = |line: &str, status| {
            let mut command = Command::default();
            command.shell(&Shell::CommandStart { command: line.to_string() }, 0);
            command.shell(&Shell::CommandEnd { exit_code: Some(status) }, 900);
            command.unnamed_agent_reported(1_000, true);
            command.owed_status(1_000)
        };
        let said = |status| Owed::Settled(Some(Exit { status, at_ms: 900 }));
        assert_eq!(reported_after("claude", 1), said(1));
        assert_eq!(reported_after("claude; false", 1), Owed::Nothing);
        assert_eq!(reported_after("", 1), Owed::Nothing, "the shell named no line");
        assert_eq!(reported_after("", 137), said(137));
    }

    /// `zeno pane new --run fish`, with an agent in a longer line typed at that fish.
    #[test]
    fn a_shell_run_as_the_panes_command_owes_no_status_for_a_line_typed_in_it() {
        let mut command = Command::default();
        command.run_started();
        let line = "claude; false".to_string();
        command.shell(&Shell::CommandStart { command: line }, 1_000);
        command.runs_agent();
        assert_eq!(command.agent_left(2_000, true), Ending::Unsaid);
    }

    #[test]
    fn a_line_that_runs_more_than_its_agent_owes_no_agents_status() {
        let mut command = Command::default();
        command.run_started();
        assert_eq!(command.agent_left(0, false), Ending::Unsaid, "the pane's own command");
        let mut command = Command::default();
        command.shell(&Shell::CommandStart { command: "claude; false".to_string() }, 0);
        command.runs_agent();
        assert_eq!(command.agent_left(0, true), Ending::Unsaid, "one typed at a prompt");
    }

    #[test]
    fn a_line_is_one_command_unless_something_outside_quotes_separates_another() {
        let one =
            ["claude", "claude 'fix a; then b'", "claude 2>&1", r#"X=1 claude "a && b" c\;d"#];
        let more = [
            "claude; false",
            "claude && ls",
            "claude | tee log",
            "claude\nfalse",
            "! claude",
            "a 'b",
        ];
        for line in one {
            assert!(runs_one_command(line), "{line}");
        }
        for line in more {
            assert!(!runs_one_command(line), "{line}");
        }
    }

    /// Ghostty's integration says that a command starts and not always which.
    #[test]
    fn a_line_the_shell_did_not_name_owes_only_a_signals_status() {
        for (status, said) in [(137, Some(137)), (1, None), (0, None)] {
            let mut command = Command::default();
            command.shell(&Shell::CommandStart { command: String::new() }, 0);
            command.runs_agent();
            assert_eq!(command.agent_left(10, true), Ending::Owed);
            end(&mut command, Some(status), 20);
            let exit = said.map(|status| Exit { status, at_ms: 20 });
            assert_eq!(command.owed_status(20), Owed::Settled(exit), "{status}");
        }
    }

    #[test]
    fn a_settled_status_is_forgotten_and_one_still_owed_is_not() {
        let mut command = Command::default();
        command.run_started();
        command.agent_left(0, true);
        command.forget_settled_status(STATUS_OWED_FOR_MS - 1);
        assert_ne!(command.owed_status(0), Owed::Nothing, "a later agent's wait stands");
        command.forget_settled_status(STATUS_OWED_FOR_MS);
        assert_eq!(command.owed_status(0), Owed::Nothing);
    }

    #[test]
    fn a_handed_over_record_comes_back_as_it_was() {
        let mut command = Command::default();
        start(&mut command, 1_000);
        let restored = Command::restore(&command.record().unwrap());
        assert_eq!(restored.record(), command.record());
        assert!(!restored.wants_foreground());
        end(&mut command, Some(2), 9_000);
        let restored = Command::restore(&command.record().unwrap());
        assert_eq!(restored.record().unwrap().message, "exit 2");
    }

    #[test]
    fn a_hidden_command_handed_over_is_not_read_again_from_the_foreground() {
        let mut command = Command::default();
        command.settle(&ignoring(&["ssh-wrap"]));
        command.shell(&Shell::CommandStart { command: "ssh-wrap devenv".into() }, 0);
        assert_eq!(command.record(), None);
        let mut restored = Command::restore_idle(command.integrated());
        restored.foreground(&process("ssh"), 1_000);
        assert_eq!(state(&restored), None);
        restored.shell(&Shell::CommandEnd { exit_code: Some(0) }, 60_000);
        restored.shell(&Shell::Prompt, 60_000);
        assert_eq!(state(&restored), None);
    }
}
