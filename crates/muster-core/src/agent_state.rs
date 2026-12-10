use crate::mirror::PendingCompaction;

/// What the agent in a pane is doing.
///
/// `Unknown` is a state an agent can genuinely be in - a pane whose harness we cannot
/// classify - and it renders as itself. An agent we failed to read is not an agent that
/// finished.
///
/// `Done` is never a daemon's agent state. It is an agent that finished while nobody looked:
/// the daemon holds the finish on the pane's record, and a window paints it `done` until
/// somebody sees it (`crate::attention`, `docs/architecture.md`).
///
/// Nor is `Waiting`. It is an idle agent that said it ended its turn to wait on work it started
/// itself, a gate or a build: it has not finished, and nobody is holding it up.
///
/// Nor is `Stuck`, though the daemon measures it: an agent whose program has stopped reading its
/// input, which the daemon puts on the pane's record beside whatever detection last read. The
/// screen shows what it showed before it stopped, so detection reads on as if nothing happened;
/// a stuck agent will not finish, answer a dialog or take a message until it reads again.
///
/// Nor is `Crashed`: no agent is in the pane. Its agent ended abnormally - a signal, or an exit
/// status of its own that was not zero - and nothing has started there since, which the daemon
/// writes on the pane's record with how it ended. It is shown instead of the `unknown` a pane
/// with no agent reads, because that agent's work stopped without anybody deciding it should.
///
/// Nor is `Unreachable`, and no agent is ever in it. It is a pane whose daemon this window cannot
/// reach, so what the daemon last said is a guess about the present: a rebooted devenv's agents
/// are gone while its mirror still says `idle`. The window keeps that last state beside it rather
/// than under it, so nothing that filters on a state reads a dead pane as a live one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentState {
    Working,
    Blocked,
    Stuck,
    Waiting,
    Idle,
    Done,
    Unknown,
    Unreachable,
    Crashed,
}

impl AgentState {
    /// Every state, so a test can assert the corpus covers them all.
    pub const ALL: [AgentState; 9] = [
        AgentState::Working,
        AgentState::Blocked,
        AgentState::Stuck,
        AgentState::Waiting,
        AgentState::Idle,
        AgentState::Done,
        AgentState::Unknown,
        AgentState::Unreachable,
        AgentState::Crashed,
    ];

    /// Reads a backend's spelling of a state, treating anything unrecognized as `Unknown`.
    ///
    /// Backends are free to grow states we have never heard of - herdr's API, which Muster ran
    /// on first, was explicitly unstable and shipped weekly. Failing closed onto `Unknown`
    /// means a Muster running against a newer daemon shows an honest "we don't know" instead
    /// of crashing or, far worse, quietly reading a novel state as `Idle` and telling the user
    /// nothing needs them.
    pub fn from_backend(value: &str) -> AgentState {
        match value {
            "working" => AgentState::Working,
            "blocked" => AgentState::Blocked,
            "stuck" => AgentState::Stuck,
            "waiting" => AgentState::Waiting,
            "idle" => AgentState::Idle,
            "done" => AgentState::Done,
            "unreachable" => AgentState::Unreachable,
            "crashed" => AgentState::Crashed,
            _ => AgentState::Unknown,
        }
    }

    /// What a pane's daemon says its agent is doing, from what detection read (`detected`):
    /// `stuck` once the agent's program has stopped reading its input, whatever detection read -
    /// its screen shows what it showed before it stopped. A pane running no agent is never stuck:
    /// what its program left unread is for the painting watch to explain.
    #[must_use]
    pub fn of_pane(detected: AgentState, agent: bool, stopped_reading: bool) -> AgentState {
        if agent && stopped_reading { AgentState::Stuck } else { detected }
    }

    /// Whether a pane in this state has got where a caller waiting for `wanted` is waiting.
    ///
    /// The same state, or `Done` for a caller waiting on `Idle`. `done` is an idle nobody has
    /// looked at, and which of the two a pane reads is a fact about where somebody's cursor was -
    /// so a caller waiting for an agent to finish would otherwise wait forever on a window that
    /// happened not to be looked at, or return early on one that was. The reverse does not hold:
    /// a caller asking for `done` is asking about the unseen ones specifically.
    ///
    /// `Waiting` counts only as itself. A caller waiting for `idle` is waiting for an agent to
    /// have finished, and one waiting on its own gate has not. So does `Stuck`: an agent that has
    /// stopped reading has not finished anything.
    pub fn counts_as(self, wanted: AgentState) -> bool {
        self == wanted || (self == AgentState::Done && wanted == AgentState::Idle)
    }

    /// What a line queued for an agent in this state to take at its prompt - a compaction, or
    /// the prompt owed once one has run - waits for, in words; `subagents` is how many sub-agents
    /// the agent says it runs. Its daemon types such a line only at an idle, empty prompt.
    ///
    /// Sub-agents are named while it works, since a harness can hold its turn open until they
    /// finish, as Claude Code's "Waiting for 1 background agent to finish" does, and nothing else
    /// on the row says why a turn has run so long.
    pub fn line_waits_for(self, subagents: u32) -> String {
        match self {
            AgentState::Working => match subagents {
                0 => "its turn to end".to_string(),
                1 => "its 1 sub-agent and its turn to end".to_string(),
                count => format!("its {count} sub-agents and its turn to end"),
            },
            AgentState::Blocked => "an answer to its dialog".to_string(),
            AgentState::Stuck => "it to read its input again".to_string(),
            AgentState::Unreachable => "its machine to answer".to_string(),
            AgentState::Unknown => "its agent to be read".to_string(),
            AgentState::Crashed => "an agent to start in it".to_string(),
            AgentState::Waiting | AgentState::Idle | AgentState::Done => {
                "an empty prompt".to_string()
            }
        }
    }

    /// What `pane compact` says of a compaction it queued for an agent in this state, which is
    /// nothing for one at its prompt, since its daemon types it within seconds.
    pub fn queued_note(self, subagents: u32) -> Option<String> {
        match self {
            AgentState::Waiting | AgentState::Idle | AgentState::Done => None,
            state => Some(format!("queued, waiting for {}", state.line_waits_for(subagents))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AgentState::Working => "working",
            AgentState::Blocked => "blocked",
            AgentState::Stuck => "stuck",
            AgentState::Waiting => "waiting",
            AgentState::Idle => "idle",
            AgentState::Done => "done",
            AgentState::Unknown => "unknown",
            AgentState::Unreachable => "unreachable",
            AgentState::Crashed => "crashed",
        }
    }
}

/// What ends a wait on panes (`WatchPanes.until` and `context_at_least`): a state a pane gets
/// to, or its agent saying its context is at least so full, whichever comes first.
///
/// Or `reading`, which is no state: the pane's program reading its input, so any state but
/// `stuck` meets it - a wait for a stuck pane to recover.
///
/// A condition rather than an event, so a pane already there meets it. Parsed in one place
/// because two watches evaluate it - the window's, and the CLI's own when no window answers -
/// and a wait that ended differently depending on which one answered would be two features.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Until {
    states: Vec<AgentState>,
    error: bool,
    reading: bool,
    context_at_least: Option<f32>,
}

/// The word that waits for a pane's program to report an OSC 7501 error.
const ERROR: &str = "error";

/// The word that waits for a pane's program to read its input again.
const READING: &str = "reading";

impl Until {
    /// Reads the state words a caller sent and the context it asked for, or says why there is
    /// nothing to wait for.
    pub fn parse(words: &[String], context_at_least: Option<f32>) -> Result<Until, String> {
        let mut states = Vec::new();
        let mut error = false;
        let mut reading = false;
        for word in words {
            if word == ERROR {
                error = true;
                continue;
            }
            if word == READING {
                reading = true;
                continue;
            }
            // Strict rather than `from_backend`, which reads a word it does not know as
            // `unknown`: a caller who typed `idel` would otherwise be waiting for a shell.
            if word == AgentState::Unreachable.as_str() {
                return Err("`unreachable` cannot be waited for: a pane whose machine stops \
                            answering ends a wait on it as unanswered, and a wait on every pane \
                            carries on without it."
                    .to_string());
            }
            let Some(state) = AgentState::ALL.into_iter().find(|state| state.as_str() == word)
            else {
                let mut valid: Vec<_> = AgentState::ALL
                    .iter()
                    .filter(|state| **state != AgentState::Unreachable)
                    .map(|state| state.as_str())
                    .collect();
                valid.push(ERROR);
                return Err(format!(
                    "`{word}` is not a state a pane can be in, so there is nothing to wait for. \
                     The states are {}, and `{READING}` waits for a stuck pane to read again.",
                    valid.join(", ")
                ));
            };
            states.push(state);
        }
        if let Some(percent) = context_at_least
            && !(percent > 0.0 && percent <= 100.0)
        {
            return Err(format!(
                "a wait on context {percent}% full can never end or has already ended for every \
                 agent; context is said in percent, so ask for more than 0 and at most 100."
            ));
        }
        Ok(Until { states, error, reading, context_at_least })
    }

    /// Whether anything ends it. A watch with nothing to wait for runs until its caller leaves.
    pub fn is_wait(&self) -> bool {
        !self.states.is_empty() || self.error || self.reading || self.context_at_least.is_some()
    }

    /// The context, in percent, that ends it on its own, if any.
    pub fn context_at_least(&self) -> Option<f32> {
        self.context_at_least
    }

    /// Whether a pane in `state`, whose agent last said its context was `context_used` percent
    /// full, has got where this is waiting for. A pane whose agent never said is not there:
    /// a harness without a report of its context cannot meet a wait on one. Nor is an
    /// unreachable pane, whatever its agent said before its machine stopped answering: that
    /// context belongs to an agent that may be gone, and a caller compacting it would fail.
    pub fn met(&self, state: AgentState, context_used: Option<f32>) -> bool {
        self.met_displayed(state, None, context_used, PendingCompaction::Nothing)
    }

    /// Like [`Until::met`], but when `display_state` is `Some` (a pane with no recognized agent
    /// carrying an active OSC 7501 display status), evaluates the wait against that displayed
    /// state rather than detector `state`.
    ///
    /// An agent at rest with a compaction, or the prompt to follow one, `queued` by its daemon has
    /// not got anywhere yet: the daemon types it at that rest, and the agent goes to work on it.
    /// A wait for idle, done or waiting that ended there would end before the compaction ran.
    pub fn met_displayed(
        &self,
        state: AgentState,
        display_state: Option<&str>,
        context_used: Option<f32>,
        queued: PendingCompaction,
    ) -> bool {
        if state == AgentState::Unreachable {
            return false;
        }
        if let Some(displayed) = display_state {
            let matched = if displayed == ERROR {
                self.error
            } else {
                let effective = AgentState::from_backend(displayed);
                self.states.iter().any(|wanted| effective.counts_as(*wanted))
            };
            return matched || self.reading;
        }
        let about_to_compact = queued != PendingCompaction::Nothing
            && matches!(state, AgentState::Idle | AgentState::Done | AgentState::Waiting);
        (!about_to_compact && self.states.iter().any(|wanted| state.counts_as(*wanted)))
            || (self.reading && state != AgentState::Stuck)
            || self.context_at_least.zip(context_used).is_some_and(|(wanted, used)| used >= wanted)
    }

    /// Whether a pane in `state` can no longer get where this waits for, so the wait ends refused
    /// rather than waiting on: a stuck agent gets nowhere until its program reads again, which
    /// nothing in a wait can make it do. A wait that asks for `stuck` is waiting for exactly that,
    /// and one that asks for `reading` for the program to read again.
    pub fn stranded(&self, state: AgentState) -> bool {
        self.is_wait()
            && state == AgentState::Stuck
            && !self.states.contains(&AgentState::Stuck)
            && !self.reading
    }

    /// Why a wait on `pane` ends refused, once [`Until::stranded`] says it does: which program
    /// stopped reading, and how many bytes it left, when its daemon said.
    pub fn stranded_because(&self, pane: &str, program: Option<(&str, u32)>) -> String {
        let stopped = match program {
            Some((program, bytes)) => format!(
                "its program, {program}, has stopped reading its input and left {bytes} bytes \
                 unread"
            ),
            None => "its program has stopped reading its input".to_string(),
        };
        format!(
            "pane {pane} is stuck: {stopped}, so it will not be {} until it reads again, and \
             nothing a wait does can make it. Interrupting the program, or ending it and resuming \
             its session, frees it; `--until reading` waits for it to read again, and `--until \
             stuck` for a pane to get stuck instead.",
            self.spelled()
        )
    }

    /// What it waits for, as a sentence would put it: `idle or blocked`, `80% context`.
    pub fn spelled(&self) -> String {
        let mut said: Vec<String> =
            self.states.iter().map(|state| state.as_str().to_string()).collect();
        if self.error {
            said.push(ERROR.to_string());
        }
        if self.reading {
            said.push(READING.to_string());
        }
        if let Some(percent) = self.context_at_least {
            said.push(format!("at {percent}% context"));
        }
        said.join(" or ")
    }
}
