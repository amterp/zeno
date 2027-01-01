use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use proto::event::Event as Payload;
use proto::request::Service;
use proto::{pane_request, session_request};
use serde::{Deserialize, Serialize};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_daemon_proto as proto;

use crate::canvas::Canvas;
use crate::clock::{self, Moment};
use crate::control::Outbox;
use crate::daemon_log::DaemonLog;
use crate::facts;
use crate::messages::{Block, BlockNotice};
use crate::pane::{
    Pane, PaneBody, PaneIo, Process, PromptInput, ResumeLeft, Turns, TypedBy, Watching,
};
use crate::pane_screen::PaneScreen;
use crate::persist::{self, Persister, Tab};
use crate::program_resume;
use crate::pty::{self, Grid};
use crate::screen::Screen;

use super::{Handled, Reply, Session, Stopping, given_name, harness_has_resume, live_record};

/// Where the daemon stands in handing its panes to a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Replacing {
    No,
    /// Waiting for in-flight agent restarts to finish before freezing the session: new restarts
    /// and a second handoff are refused, while all other requests continue normally.
    Draining,
    /// Only a request that changes nothing is served.
    Underway,
    /// The old daemon serves again, but a stop or another handoff must wait for the refusal.
    Refusing,
    /// The new daemon serves: nothing here acts on a pane again.
    HandedOff,
}

impl Replacing {
    /// Whether the session is frozen for handoff (`Underway` or `HandedOff`): mutating requests
    /// are refused. False while draining in-flight restarts.
    pub(super) fn is_frozen(self) -> bool {
        matches!(self, Replacing::Underway | Replacing::HandedOff)
    }
}

/// A `replace` that has been checked: the daemon to hand every pane to.
#[derive(Debug)]
pub(crate) struct Replacement {
    pub(crate) program: PathBuf,
    pub(crate) data: Option<PathBuf>,
}

/// What a handoff sends, taken out of the session in one hold of its lock so that the state and
/// the panes agree.
pub(crate) struct Handing {
    pub(crate) state: persist::State,
    pub(crate) resumes_left: HashMap<String, SavedResumeLeft>,
    /// Each pane's [`crate::pane::TerminalPane::helper_group`], without which the new daemon could
    /// not tell that a helper which ended during the handoff had ever held the pane's session.
    pub(crate) helper_groups: HashMap<String, i32>,
    /// Each pane's [`crate::pane::TerminalPane::gave_way`].
    pub(crate) gave_way: HashMap<String, persist::Resume>,
    pub(crate) app_manifests: Vec<(String, String)>,
    pub(crate) panes: Vec<HandedPane>,
    pub(crate) canvases: Vec<HandedCanvas>,
    pub(crate) conversations: Vec<proto::Pane>,
    pub(crate) rows: Vec<HandedRows>,
    pub(crate) persister: Arc<Persister>,
    pub(crate) log: Option<Arc<DaemonLog>>,
}

impl Handing {
    pub(crate) fn pane_count(&self) -> usize {
        self.panes.len() + self.canvases.len() + self.conversations.len() + self.rows.len()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SavedResumeLeft {
    resume: persist::Resume,
    expires_at_ms: u64,
    restarted: bool,
}

impl SavedResumeLeft {
    fn save(left: &ResumeLeft, now: Moment, now_ms: u64) -> Option<Self> {
        (left.until > now).then(|| Self {
            resume: left.resume.clone(),
            expires_at_ms: now_ms.saturating_add(
                u64::try_from(left.until.saturating_duration_since(now).as_millis())
                    .unwrap_or(u64::MAX),
            ),
            restarted: left.restarted,
        })
    }

    pub(crate) fn restore(self) -> Option<ResumeLeft> {
        let remaining_ms = self.expires_at_ms.checked_sub(clock::now_ms())?;
        if remaining_ms == 0 {
            return None;
        }
        Some(ResumeLeft {
            resume: self.resume,
            until: clock::now().checked_add(Duration::from_millis(remaining_ms))?,
            restarted: self.restarted,
        })
    }
}

/// Where a pane handed over had got to with its agent, beyond what its record says.
pub(crate) struct Resuming<'a> {
    pub(crate) detection: Option<&'a proto::handoff::Detection>,
    pub(crate) program_status_group: Option<i32>,
    pub(crate) shell_integrated: bool,
    pub(crate) program_resume: Option<&'a proto::handoff::ProgramResume>,
    pub(crate) pending_resume: Option<program_resume::Pending>,
    pub(crate) turns: Turns,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) resume: Option<&'a persist::Resume>,
    pub(crate) resume_left: Option<ResumeLeft>,
    pub(crate) helper_group: Option<i32>,
    pub(crate) gave_way: Option<persist::Resume>,
    pub(crate) prompt_input: Option<PromptInput>,
    /// The resume its crashed agent left, when its record says its agent crashed.
    pub(crate) crash_resume: Option<&'a persist::Resume>,
    /// The number of the oldest row the replay holds.
    pub(crate) oldest_row: u64,
    pub(crate) block: Option<Block>,
    /// Who typed what started the agent's turn, and when it started.
    pub(crate) turn: (Option<TypedBy>, Option<Moment>),
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    pub(crate) quiet_before_orphaned: Option<bool>,
    pub(crate) kept_after_parent_closed: bool,
    pub(crate) hidden_from: Option<&'a persist::ClosedTab>,
    pub(crate) typed: Option<&'a persist::PaneType>,
    pub(crate) episodes: &'a crate::episodes::Saved,
    pub(crate) delegations: &'a [proto::handoff::DelegatedAttachment],
}

pub(crate) struct HandedCanvas {
    pub(crate) record: proto::Pane,
    pub(crate) canvas: Arc<Canvas>,
}

/// A pane that holds rows. Its type's code stays here: the new daemon starts its own.
pub(crate) struct HandedRows {
    pub(crate) record: proto::Pane,
    pub(crate) screen: Arc<PaneScreen>,
}

pub(crate) struct HandedPane {
    pub(crate) record: proto::Pane,
    pub(crate) process: Option<i32>,
    pub(crate) io: Arc<PaneIo>,
    pub(crate) turns: Turns,
    pub(crate) session_id: Option<String>,
    pub(crate) block: Option<Block>,
    pub(crate) work_before_turn: Option<proto::handoff::TurnWork>,
    pub(crate) delegations: Vec<proto::handoff::DelegatedAttachment>,
}

/// Why a daemon being replaced refuses a request that changes anything. A caller that means to
/// ask again once the new daemon serves knows the refusal by it.
pub(crate) const HANDING_OVER: &str =
    "the daemon is handing its panes to a new one; ask the new one once it serves";

/// Why a daemon refuses what a key still to come from the one it replaced would go wrong with.
pub(super) const PREDECESSOR_STAYS: &str =
    "the daemon this one replaced has not gone yet; ask again in a moment";

/// Whether a request changes anything, which a daemon being replaced refuses: what it holds
/// has been, or is being, handed over as it stands.
pub(super) fn changes_anything(service: &Service) -> bool {
    use pane_request::Request as P;
    use session_request::Request as S;
    !matches!(
        service,
        Service::Session(proto::SessionRequest {
            request: Some(
                S::Snapshot(_)
                    | S::Subscribe(_)
                    | S::FollowLog(_)
                    | S::ReadPluginLog(_)
                    | S::ReadGrids(_)
                    | S::ReadHarnesses(_)
                    | S::PaneQuestionTaken(_)
                    | S::PanesOnScreen(_)
                    | S::TypeOpensOn(_)
                    | S::ListPlugins(_)
                    | S::ListPluginActions(_)
                    | S::ListPluginCommands(_)
                    | S::PluginStatus(_)
                    | S::ShowPlugin(_)
                    | S::Schedule(proto::ScheduleRequest {
                        ask: Some(
                            proto::schedule_request::Ask::List(_)
                                | proto::schedule_request::Ask::Show(_)
                        )
                    })
                    | S::Workspace(proto::WorkspaceRequest {
                        ask: Some(proto::workspace_request::Ask::Get(_)),
                        ..
                    })
            )
        }) | Service::Pane(proto::PaneRequest { request: Some(P::Read(_) | P::Find(_)) })
    )
}

fn resumed_dialog(record: &proto::Pane, carried: Option<Block>) -> Option<Block> {
    if record.agent_state() != proto::AgentState::Blocked {
        return None;
    }
    let since_ms = record
        .block
        .map(|block| block.since_ms)
        .or(carried.map(|block| block.since_ms))
        .or(record.state_since_ms)
        .unwrap_or_else(clock::now_ms);
    let posted = carried
        .is_some_and(|block| block.since_ms == since_ms && block.notice == BlockNotice::Posted);
    let notice = if posted { BlockNotice::Posted } else { BlockNotice::Unsent };
    Some(Block { since_ms, notice })
}

/// The first of `panes` that none of `tabs` holds.
fn in_no_tab<'a>(mut panes: impl Iterator<Item = &'a str>, tabs: &[Tab]) -> Option<&'a str> {
    panes.find(|pane| !tabs.iter().any(|tab| tab.layout.local_members().contains(pane)))
}

impl Session {
    // -----------------------------------------------------------------------------------------
    // Handoff (MIP-3 section 10, Fencil: daemon-live-handoff)

    /// Checks the daemon can be replaced now, and names the program to replace it with. The
    /// handoff runs with the session unlocked ([`crate::handoff::hand_over`]), and marks the
    /// session with [`Session::begin_replacing`] once the program has answered.
    pub(super) fn replace(&mut self, replace: session_request::Replace) -> Handled {
        if let Some(why) = self.cannot_replace() {
            return Handled::Reply(Reply::refused(why));
        }
        let Some(program) = replace.program.map(PathBuf::from).or_else(|| self.executable.clone())
        else {
            return Handled::Reply(Reply::refused(
                "this daemon could not find its own executable; name the program to replace it with",
            ));
        };
        Handled::Replace(Box::new(Replacement { program, data: replace.data.map(PathBuf::from) }))
    }

    /// Marks the session as draining in-flight agent restarts ahead of a handoff: new restarts
    /// and a second handoff are refused, while all other requests continue normally.
    pub(crate) fn begin_draining(&mut self) -> Result<(), &'static str> {
        if let Some(why) = self.cannot_replace() {
            return Err(why);
        }
        if self.predecessor_sends_keys {
            return Err(PREDECESSOR_STAYS);
        }
        self.restarts.prepare_drain();
        self.replacing = Replacing::Draining;
        Ok(())
    }

    /// Checks again that the daemon can be replaced, since the session was unlocked while the
    /// program was asked its version or in-flight restarts drained, and marks it as being
    /// replaced: from here a request that changes anything is refused, so what is handed over is
    /// what the session holds.
    pub(crate) fn begin_replacing(&mut self) -> Result<(), &'static str> {
        if self.stopping {
            return Err("the daemon is stopping");
        }
        if self.restoring {
            return Err("the daemon is still bringing back its saved tabs; ask again once it has");
        }
        if !matches!(self.replacing, Replacing::No | Replacing::Draining) {
            return Err("the daemon is already being replaced");
        }
        self.replacing = Replacing::Underway;
        Ok(())
    }

    fn cannot_replace(&self) -> Option<&'static str> {
        if self.stopping {
            Some("the daemon is stopping")
        } else if self.restoring {
            Some("the daemon is still bringing back its saved tabs; ask again once it has")
        } else if self.replacing != Replacing::No {
            Some("the daemon is already being replaced")
        } else {
            None
        }
    }

    /// What a handoff sends.
    pub(crate) fn handing(&self) -> Handing {
        Handing {
            state: self.persisted(),
            resumes_left: HashMap::new(),
            helper_groups: HashMap::new(),
            gave_way: HashMap::new(),
            app_manifests: self.app_manifests.clone(),
            panes: self
                .panes
                .iter()
                .filter_map(|pane| {
                    let terminal = pane.body.terminal()?;
                    Some(HandedPane {
                        record: live_record(pane),
                        process: terminal.process(),
                        io: Arc::clone(&terminal.io),
                        turns: terminal.turns,
                        session_id: terminal.session_id.clone(),
                        block: pane.dialog(),
                        work_before_turn: pane.episodes.work_before_turn,
                        delegations: self.delegations.export_pane(&pane.record.pane),
                    })
                })
                .collect(),
            canvases: self
                .panes
                .iter()
                .filter_map(|pane| {
                    pane.body.canvas().map(|canvas| HandedCanvas {
                        record: pane.record.clone(),
                        canvas: Arc::clone(canvas),
                    })
                })
                .collect(),
            conversations: self
                .panes
                .iter()
                .filter(|pane| matches!(pane.body, PaneBody::Conversation))
                .map(|pane| pane.record.clone())
                .collect(),
            rows: self
                .panes
                .iter()
                .filter_map(|pane| match &pane.body {
                    PaneBody::Rows(screen) => {
                        Some(HandedRows { record: pane.record.clone(), screen: Arc::clone(screen) })
                    }
                    _ => None,
                })
                .collect(),
            persister: Arc::clone(&self.persister),
            log: self.log.clone(),
        }
    }

    /// Takes what [`Session::handing`] captured again, once every pane's reader is held and
    /// what they reported before is applied: nothing about a pane changes after this. Fails
    /// when the panes are no longer the ones captured: a pane that ended since is in no tab of
    /// the state, and one made since was never held.
    pub(crate) fn recapture(&self, handing: &mut Handing) -> Result<(), String> {
        let (now, now_ms) = (clock::now(), clock::now_ms());
        for handed in &mut handing.panes {
            let Some(pane) = self.panes.iter().find(|pane| {
                pane.body.terminal().is_some_and(|terminal| Arc::ptr_eq(&terminal.io, &handed.io))
            }) else {
                return Err(format!("pane {} ended during the handoff", handed.record.pane));
            };
            let terminal = pane.body.terminal().expect("a matched terminal pane");
            handed.session_id.clone_from(&terminal.session_id);
            if let Some(left) = terminal
                .resume_left
                .as_ref()
                .and_then(|left| SavedResumeLeft::save(left, now, now_ms))
            {
                handing.resumes_left.insert(pane.record.pane.clone(), left);
            }
            if let Some(group) = terminal.helper_group {
                handing.helper_groups.insert(pane.record.pane.clone(), group);
            }
            if let Some(resume) = &terminal.gave_way {
                handing.gave_way.insert(pane.record.pane.clone(), resume.clone());
            }
            handed.record = live_record(pane);
            // How its agent ended is not waited for past the handoff, and its finish is kept.
            handed.record.finished_unseen |=
                terminal.left_unsaid.as_ref().is_some_and(|left| left.finished);
            handed.block = pane.dialog();
            handed.work_before_turn = pane.episodes.work_before_turn;
            handed.delegations = self.delegations.export_pane(&pane.record.pane);
        }
        for handed in &mut handing.canvases {
            let Some(pane) = self.panes.iter().find(|pane| {
                pane.body.canvas().is_some_and(|canvas| Arc::ptr_eq(canvas, &handed.canvas))
            }) else {
                return Err(format!("canvas {} closed during the handoff", handed.record.pane));
            };
            handed.record = pane.record.clone();
        }
        for handed in &mut handing.rows {
            let Some(pane) = self.panes.iter().find(|pane| {
                matches!(&pane.body, PaneBody::Rows(screen) if Arc::ptr_eq(screen, &handed.screen))
            }) else {
                return Err(format!("pane {} closed during the handoff", handed.record.pane));
            };
            handed.record = pane.record.clone();
        }
        if let Some(made) = self.panes.iter().find(|pane| match &pane.body {
            PaneBody::Terminal(terminal) => {
                !handing.panes.iter().any(|handed| Arc::ptr_eq(&terminal.io, &handed.io))
            }
            PaneBody::Canvas(canvas) => {
                !handing.canvases.iter().any(|handed| Arc::ptr_eq(canvas, &handed.canvas))
            }
            PaneBody::Rows(screen) => {
                !handing.rows.iter().any(|handed| Arc::ptr_eq(screen, &handed.screen))
            }
            PaneBody::Conversation => !handing.conversations.contains(&pane.record),
        }) {
            return Err(format!("pane {} was made during the handoff", made.record.pane));
        }
        handing.state = self.pane_state(true);
        Ok(())
    }

    /// The new daemon serves: subscribers are told, and are handed back to have what they were
    /// sent written before the daemon exits.
    pub(crate) fn replaced(&mut self, pid: u32, daemon_version: String) -> Vec<Outbox> {
        self.replacing = Replacing::HandedOff;
        self.deferred_verb_endings.clear();
        self.deferred_closes.clear();
        self.emit(Payload::Replaced(proto::Replaced { pid, daemon_version }));
        self.subscribers.clone()
    }

    /// Tells the types the input a daemon that is still going away was sent.
    pub(crate) fn type_keys_pressed(&self, late: proto::handoff::TypeKeys) {
        for keys in late.panes {
            let index = self.pane_index(&keys.pane);
            if let Some(view) = index.and_then(|index| self.panes[index].view.as_ref()) {
                for input in keys.events.into_iter().filter_map(|event| event.input) {
                    let _ = view.input(input, None);
                }
            }
        }
    }

    /// Stops what every pane's type runs, for a handoff: nothing it does from here on would
    /// reach the new daemon. Their input waits for whichever daemon starts them next.
    pub(crate) fn stop_views(&mut self) {
        self.views_stopped = true;
        for view in self.panes.iter().filter_map(|pane| pane.view.as_ref()) {
            view.pause();
        }
        self.withdraw_every_question();
    }

    /// The input that waits for each pane's type, for the daemon that has taken over.
    pub(crate) fn take_type_keys(&self) -> proto::handoff::TypeKeys {
        let keys = |pane: &Pane| {
            let events = pane.view.as_ref()?.take_waiting();
            let pane = pane.record.pane.clone();
            (!events.is_empty()).then_some(proto::handoff::type_keys::PaneKeys { pane, events })
        };
        let panes = self.panes.iter().filter_map(keys).collect();
        proto::handoff::TypeKeys { panes, more: false }
    }

    /// Has every type's input wait for what the daemon handing over still holds. It may yet take
    /// its panes back, and then tells them to its own code.
    pub(crate) fn wait_for_type_keys(&mut self) {
        for view in self.panes.iter().filter_map(|pane| pane.view.as_ref()) {
            view.wait_for_predecessor();
            self.predecessor_sends_keys = true;
        }
    }

    /// The daemon this one replaced has gone, or has said nothing for too long.
    pub(crate) fn predecessor_gone(&mut self) {
        self.predecessor_sends_keys = false;
    }

    pub(crate) fn follow_type_keys(&self, earlier: proto::handoff::TypeKeys) {
        let mut by_pane: HashMap<String, Vec<proto::InputEvent>> = HashMap::new();
        for keys in earlier.panes {
            by_pane.entry(keys.pane).or_default().extend(keys.events);
        }
        for pane in &self.panes {
            if let Some(view) = &pane.view {
                view.follow_predecessor(by_pane.remove(&pane.record.pane).unwrap_or_default());
            }
        }
    }

    pub(crate) fn start_views(&mut self) {
        for index in 0..self.panes.len() {
            // What stops a type is said in its pane.
            let _ = self.start_view(index, false);
        }
    }

    pub(crate) fn resume_after_failed_handoff(&mut self) {
        self.replacing = Replacing::Refusing;
        // A handoff refused before it stopped them left them running.
        if std::mem::take(&mut self.views_stopped) {
            self.start_views();
        }
        for (pane, events, ready) in std::mem::take(&mut self.deferred_verb_endings) {
            self.verb_events(&pane, events);
            self.ready_lines_ended(&pane, ready);
        }
        for closed in std::mem::take(&mut self.deferred_closes) {
            self.telemetry.record(closed);
        }
    }

    /// Lets a stop that arrived during the handoff proceed once its refusal has been written.
    pub(crate) fn handoff_refusal_sent(&mut self) -> bool {
        self.replacing = Replacing::No;
        std::mem::take(&mut self.stop_deferred)
    }

    /// Stops the daemon unless a handoff has begun. Checked and done in one hold, so a handoff
    /// cannot begin in between: it is refused once the daemon is stopping. While one is under
    /// way, closing a pane would end a process the new daemon may already hold.
    pub(crate) fn stop_unless_replacing(&mut self) -> Stopping {
        match self.replacing {
            Replacing::No => {
                self.close_everything();
                Stopping::Now
            }
            Replacing::Draining => {
                self.replacing = Replacing::No;
                self.restarts.abort_drain();
                self.close_everything();
                Stopping::Now
            }
            Replacing::Underway | Replacing::Refusing => {
                if !self.stop_deferred {
                    log::info(
                        "daemon.stop.deferred",
                        fields! {
                            "why" => "a handoff is under way",
                            "impact" => "if it succeeds this daemon exits and the new one serves \
                                         every pane; if it fails this daemon stops as asked",
                        },
                    );
                }
                self.stop_deferred = true;
                Stopping::Deferred
            }
            Replacing::HandedOff => Stopping::HandedOff,
        }
    }

    /// Takes over a pane from the daemon this one replaces. Its terminal is rebuilt from
    /// `replay` with whatever parsing it asked for thrown away: a replay can provoke a reply of
    /// its own, and none of that belongs on the pane's input. Its reader starts held, and reads
    /// nothing until [`Session::release_readers`].
    #[expect(clippy::too_many_lines, reason = "one line for each thing a pane is handed over with")]
    pub(crate) fn adopt(
        &mut self,
        mut record: proto::Pane,
        grid: Grid,
        master: OwnedFd,
        process: Option<i32>,
        replay: &[u8],
        resuming: Resuming<'_>,
    ) -> Result<(), String> {
        record.kind = Some(proto::pane::Kind::Terminal(proto::Terminal {}));
        record.fill_type();
        let mut screen = Screen::new(grid, &self.settled).map_err(|error| error.to_string())?;
        screen.take_over(replay, resuming.oldest_row);
        screen.program_status = crate::program_status::Statuses::restore(
            &mut record.program_status,
            resuming.program_status_group,
            resuming.shell_integrated,
            &self.settled.commands,
        );
        screen.program_status.has_agent = record.harness.is_some();
        record.prompt_covered_by = None;
        // A plugin tags its panes as it loads. One this daemon does not load would leave its tags
        // here with nothing to take them off.
        record.tags.clear();
        if let Some(facts) = record.facts.as_mut() {
            facts::adopt_wait_sender(facts);
        }
        record.session_transcript =
            record.session_transcript.take().filter(|_| record.harness.is_some()).and_then(
                |said| facts::session_transcript(said, resuming.session_id, &record.directory),
            );
        // A daemon from before words hands its panes over with none.
        if record.callsign.is_none() {
            let besides = given_name(record.name.as_deref());
            record.callsign =
                Some(self.draw_callsign(besides, Some(Path::new(&record.directory)), &[]));
        }
        self.next_serial += 1;
        let (program_resume, osc_framing) = match resuming.program_resume {
            Some(carried) => {
                let live = carried
                    .live
                    .as_ref()
                    .and_then(program_resume::Live::adopted)
                    .ok_or("a pane's live program resume is invalid")?;
                let framing = carried
                    .framing
                    .as_ref()
                    .and_then(|framing| {
                        u8::try_from(framing.state).ok().and_then(|state| {
                            zeno_detect::OscFraming::from_parts(state, framing.body.clone())
                        })
                    })
                    .ok_or("a pane's program resume framing is invalid")?;
                (live, framing)
            }
            None => (program_resume::Live::default(), zeno_detect::OscFraming::default()),
        };
        let watching = Watching {
            ended: &self.ended,
            reports: &self.reports,
            host: &self.host,
            detecting: &self.detecting,
            persister: &self.persister,
            scrollback: &self.scrollback,
            scrollback_is_saved: false,
            held: true,
            detection: resuming.detection,
            turns: resuming.turns,
            resume_policy: &self.resume_policy,
            program_resume,
            pending_resume: resuming.pending_resume,
            osc_framing,
        };
        let name = record.pane.clone();
        let mut pane = Pane::start(
            record,
            self.next_serial,
            master,
            screen,
            grid,
            process.map(Process::Adopted),
            watching,
        )
        .map_err(|error| format!("pane {name}: {error}"))?;
        pane.give_view(self.view_of(&name, pane.serial, resuming.typed.cloned(), None));
        let terminal = pane.body.terminal_mut().expect("just adopted a terminal pane");
        if resuming.resume.is_some()
            || resuming.resume_left.as_ref().is_some_and(|left| left.restarted)
            || harness_has_resume(
                self.detecting.manifests().as_deref(),
                pane.record.harness.as_deref(),
            )
        {
            terminal.io.harness_resume(true);
        }
        terminal.session_id = resuming.session_id.map(str::to_string);
        terminal.resume = resuming.resume.cloned();
        terminal.resume_left = resuming.resume_left;
        terminal.helper_group = resuming.helper_group;
        terminal.gave_way = resuming.gave_way;
        if let Some(input) = resuming.prompt_input {
            terminal.io.adopt_prompt_input(input);
        }
        if pane.record.crash.is_some() {
            terminal.crash_resume = resuming.crash_resume.cloned();
        }
        if let Some(resume) = terminal.resume.as_ref().or_else(|| {
            terminal.resume_left.as_ref().filter(|left| left.restarted).map(|left| &left.resume)
        }) {
            terminal.restart_env.clone_from(&resume.env);
        }
        pane.quiet_before_orphaned = resuming.quiet_before_orphaned;
        pane.kept_after_parent_closed = resuming.kept_after_parent_closed;
        pane.hidden_from = resuming.hidden_from.cloned();
        let (by, at) = resuming.turn;
        terminal.io.resume_turn(by, at);
        pane.episodes = crate::episodes::Episodes::handoff(
            resuming.episodes,
            &mut pane.record,
            terminal.io.turn_serial(),
            resuming.work_before_turn,
            clock::now_ms(),
        );
        terminal.block = resumed_dialog(&pane.record, resuming.block);
        terminal.blocked_since_ms = terminal.block.and(pane.record.state_since_ms);
        self.delegations.adopt_pane(&name, resuming.delegations.to_vec(), pty::process_started);
        terminal.describe_session(&mut pane.record);
        self.panes.push(pane);
        Ok(())
    }

    pub(crate) fn order_handed_panes(&mut self, saved: &[persist::Pane]) {
        let by_name: HashMap<&str, usize> =
            saved.iter().enumerate().map(|(index, pane)| (pane.name.as_str(), index)).collect();
        self.panes.sort_by_key(|pane| by_name[&pane.record.pane.as_str()]);
    }

    /// The tabs of a handed-over state, every pane in them already adopted and every adopted
    /// pane in one of them: a pane in no tab could never be closed or saved.
    pub(crate) fn adopt_tabs(&mut self, tabs: Vec<Tab>) -> Result<(), String> {
        if let Some(stray) =
            in_no_tab(self.panes.iter().map(|pane| pane.record.pane.as_str()), &tabs)
        {
            return Err(format!("pane {stray} was handed over in no tab"));
        }
        for tab in tabs {
            if let Some(missing) =
                tab.layout.local_members().into_iter().find(|pane| self.pane_index(pane).is_none())
            {
                return Err(format!(
                    "tab {} holds pane {missing}, which was not handed over",
                    tab.name
                ));
            }
            self.tabs.push(tab);
        }
        // Adopted panes arrive with no event, which is where asking is otherwise worked out and
        // where the API learns of a pane, so both happen here, every tab now in place.
        let panes: Vec<String> = self.panes.iter().map(|pane| pane.record.pane.clone()).collect();
        self.api_panes_changed(&panes);
        self.reconsider_each(panes);
        Ok(())
    }

    /// Lets every adopted pane's reader go on, once the handoff has committed.
    pub(crate) fn release_readers(&self) {
        for terminal in self.panes.iter().filter_map(|pane| pane.body.terminal()) {
            terminal.io.release_reader();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{adopt_test_pane, outcome, replace_request, scratch, session};
    use super::*;
    use crate::pane::Turns;
    use crate::ready_line;
    use crate::tab_layout::Layout;
    use crate::tree::{self, Node};
    use zeno_daemon_proto::{Outcome, tab_request};
    use zeno_verbs::{Expect, UseId};

    #[test]
    fn a_taken_over_pane_keeps_neither_its_prompt_cover_nor_its_queued_close() {
        use std::os::fd::FromRawFd;

        let dir = scratch("cover");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both pointers are writable; null arguments select the PTY defaults.
        let opened = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0);
        // SAFETY: openpty returned two descriptors owned only by this test.
        let (master, _slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let record = proto::Pane {
            pane: "p1".into(),
            harness: Some("claude".into()),
            agent_state: proto::AgentState::Idle.into(),
            prompt_covered_by: Some("a menu that was dismissed during handoff".into()),
            closes_after_turn: true,
            ..Default::default()
        };
        let mut session = shared.lock();
        session
            .adopt(
                record,
                Grid::FALLBACK,
                master,
                None,
                b"",
                Resuming {
                    detection: None,
                    program_status_group: None,
                    shell_integrated: false,
                    program_resume: None,
                    pending_resume: None,
                    turns: Turns::default(),
                    session_id: None,
                    resume: None,
                    resume_left: None,
                    helper_group: None,
                    gave_way: None,
                    prompt_input: None,
                    crash_resume: None,
                    oldest_row: 0,
                    block: None,
                    turn: (None, None),
                    work_before_turn: None,
                    quiet_before_orphaned: None,
                    kept_after_parent_closed: false,
                    hidden_from: None,
                    typed: None,
                    delegations: &[],
                    episodes: &crate::episodes::Saved::default(),
                },
            )
            .unwrap();
        let taken = &session.snapshot().panes[0];
        assert_eq!(taken.prompt_covered_by, None);
        assert!(!taken.closes_after_turn, "the close was queued with the daemon that left");
        session.close_everything();
    }

    #[test]
    fn a_pane_handed_over_in_no_tab_is_found() {
        let tab = |name: &str, panes: [&str; 2]| Tab {
            name: name.to_string(),
            label: proto::Label::default(),
            color: None,
            zoomed: None,
            zoomed_panes: Vec::new(),
            layout: Layout {
                root: Some(Node::Split {
                    axis: tree::Axis::Columns,
                    ratio: 0.5,
                    first: Box::new(Node::Pane(panes[0].to_string())),
                    second: Box::new(Node::Pane(panes[1].to_string())),
                }),
                ..Layout::default()
            },
            hidden: false,
            helpers_of: None,
            layout_generation: 0,
            local_float_revision: 0,
        };
        let tabs = [tab("t1", ["p1", "p2"]), tab("t2", ["p3", "p4"])];
        assert_eq!(in_no_tab(["p1", "p4"].into_iter(), &tabs), None);
        assert_eq!(in_no_tab(["p1", "p5", "p2"].into_iter(), &tabs), Some("p5"));
    }

    /// Until every saved tab is back, the session holds less than it will, and a handoff would
    /// hand over less. And one handoff at a time: two asked at once both get as far as the
    /// program's launch, and the second is refused when it would mark the session.
    #[test]
    fn a_daemon_restoring_or_already_being_replaced_is_not_replaced() {
        let dir = scratch("replace");
        let (shared, events) = session(&dir.join("daemon.state.json"));
        let asker = Outbox::open(&events).unwrap();
        assert_eq!(outcome(shared.lock().handle(replace_request(), &asker)), Outcome::Refused);
        shared.lock().restoring = false;
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert_eq!(shared.lock().begin_replacing(), Ok(()));
        assert!(shared.lock().begin_replacing().is_err(), "the second is refused once marked");
        assert_eq!(outcome(shared.lock().handle(replace_request(), &asker)), Outcome::Refused);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What is handed over is what the session held when the handoff began, so while it runs a
    /// request that would change that is refused, and one that only reads is served.
    #[test]
    fn a_daemon_being_replaced_serves_only_what_changes_nothing() {
        let dir = scratch("replacing");
        let (shared, events) = session(&dir.join("daemon.state.json"));
        let asker = Outbox::open(&events).unwrap();
        shared.lock().restoring = false;
        assert!(matches!(shared.lock().handle(replace_request(), &asker), Handled::Replace(_)));
        assert_eq!(shared.lock().begin_replacing(), Ok(()));
        let close = Service::Tab(proto::TabRequest {
            request: Some(tab_request::Request::Close(tab_request::Close {
                tab: "t1".to_string(),
            })),
        });
        let snapshot = Service::Session(proto::SessionRequest {
            request: Some(session_request::Request::Snapshot(session_request::Snapshot {})),
        });
        assert_eq!(outcome(shared.lock().handle(close.clone(), &asker)), Outcome::Refused);
        assert_eq!(outcome(shared.lock().handle(snapshot, &asker)), Outcome::Done);
        shared.lock().resume_after_failed_handoff();
        assert_eq!(outcome(shared.lock().handle(close, &asker)), Outcome::NotThere);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Plugins post until a handoff freezes them, so the person can be told of a dialog after the
    /// handoff began.
    #[test]
    fn a_dialog_the_person_is_told_of_during_a_handoff_is_handed_over_as_told() {
        let dir = scratch("ho-told");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slave = adopt_test_pane(&mut session, "p1", "t1");
        session.panes[0].record.set_agent_state(proto::AgentState::Blocked);
        let at_dialog = |session: &mut Session, notice| {
            let terminal = session.panes[0].body.terminal_mut().unwrap();
            terminal.block = Some(Block { since_ms: 1, notice });
        };

        at_dialog(&mut session, BlockNotice::Unsent);
        let mut handing = session.handing();
        at_dialog(&mut session, BlockNotice::Posted);
        session.recapture(&mut handing).unwrap();

        let block = handing.panes[0].block.expect("the pane is at a dialog");
        assert_eq!(block.notice, BlockNotice::Posted);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pane_exiting_during_a_handoff_counts_as_closed_only_if_the_handoff_fails() {
        let dir = scratch("ho-closed");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        for (pane, tab, fails) in [("p1w3r07bsd", "t1", true), ("p1w3r07bsf", "t2", false)] {
            let _slave = adopt_test_pane(&mut session, pane, tab);
            session.api_panes_changed(&[pane.to_string()]);
            session.replacing = Replacing::Underway;
            session.remove(pane, proto::CloseReason::Exited, Some(0));
            assert_eq!(session.deferred_closes.len(), 1);
            if fails {
                session.resume_after_failed_handoff();
            } else {
                session.replaced(99, "0.30.0".into());
            }
            assert!(session.deferred_closes.is_empty());
        }
        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pane_exiting_during_a_failed_handoff_flushes_its_closed_verb_endings() {
        use std::time::Duration;

        let dir = scratch("ho-exit");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        let _slave1 = adopt_test_pane(&mut session, "p1", "t1");
        let asked = ready_line::Asked {
            asker: ready_line::Asker::Verb,
            text: "hi".into(),
            chore: false,
            use_id: UseId("u-handoff-1".into()),
            expect: Expect::default(),
            give_up_at: clock::now() + Duration::from_mins(1),
        };
        assert!(session.panes[0].body.terminal_mut().unwrap().ready.ask(asked));

        session.replacing = Replacing::Underway;
        session.remove("p1", proto::CloseReason::Exited, Some(0));
        assert_eq!(session.deferred_verb_endings.len(), 1);
        assert_eq!(session.deferred_verb_endings[0].0, "p1");
        assert_eq!(session.deferred_verb_endings[0].2.len(), 1);
        assert_eq!(
            session.deferred_verb_endings[0].2[0].ending,
            zeno_verbs::Ending::refused(zeno_verbs::Reason::NoPane)
        );
        session.resume_after_failed_handoff();
        assert!(!session.handoff_refusal_sent());
        assert!(session.deferred_verb_endings.is_empty());
        assert_eq!(
            session.verbs.drain_ended_for_test(),
            vec![(
                UseId("u-handoff-1".into()),
                zeno_verbs::Ending::refused(zeno_verbs::Reason::NoPane),
            )]
        );

        // A succeeded handoff discards deferred endings instead of flushing them.
        let _slave2 = adopt_test_pane(&mut session, "p2", "t2");
        let asked2 = ready_line::Asked {
            asker: ready_line::Asker::Verb,
            text: "hi".into(),
            chore: false,
            use_id: UseId("u-handoff-2".into()),
            expect: Expect::default(),
            give_up_at: clock::now() + Duration::from_mins(1),
        };
        assert!(session.panes[0].body.terminal_mut().unwrap().ready.ask(asked2));
        session.replacing = Replacing::Underway;
        session.remove("p2", proto::CloseReason::Exited, Some(0));
        assert_eq!(session.deferred_verb_endings.len(), 1);
        let _ = session.replaced(99, "0.30.0".into());
        assert!(session.deferred_verb_endings.is_empty());
        assert!(session.verbs.drain_ended_for_test().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn draining_refuses_new_restarts_and_second_handoff_while_serving_other_requests() {
        let dir = scratch("ho-drain");
        let (shared, _events) = session(&dir.join("daemon.state.json"));
        let mut session = shared.lock();
        session.restoring = false;
        let _slave = adopt_test_pane(&mut session, "p1", "t1");
        let (stream, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let outbox = Outbox::open(&stream).unwrap();

        assert_eq!(session.begin_draining(), Ok(()));
        assert_eq!(session.replacing, Replacing::Draining);

        // A second Replace is refused during draining.
        let second = session.handle(replace_request(), &outbox);
        assert_eq!(outcome(second), Outcome::Refused);

        // A new Restart is refused with HANDING_OVER during draining.
        let restart_req = Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Restart(pane_request::Restart {
                pane: "p1".to_string(),
                env: HashMap::new(),
                refuse_with_draft: false,
            })),
        });
        let restart_handled = session.handle(restart_req, &outbox);
        match &restart_handled {
            Handled::Reply(reply) => {
                assert_eq!(reply.outcome, Outcome::Refused);
                assert_eq!(reply.reason, HANDING_OVER);
            }
            other => panic!("expected refused restart during draining, got {other:?}"),
        }

        // Ordinary mutating requests (e.g. Rename) still succeed during draining.
        let rename_req = Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Rename(pane_request::Rename {
                pane: "p1".to_string(),
                name: Some("builder".to_string()),
            })),
        });
        assert_eq!(outcome(session.handle(rename_req, &outbox)), Outcome::Done);

        // Stopping during draining aborts draining and stops immediately rather than deferring.
        let _in_flight = shared.restarts.claim("p1");
        assert_eq!(session.stop_unless_replacing(), Stopping::Now);
        assert_eq!(shared.restarts.drain(Duration::from_secs(1)), crate::restart::Drain::Aborted);
        assert!(session.begin_replacing().is_err());

        drop(session);
        let _ = std::fs::remove_dir_all(dir);
    }
}
