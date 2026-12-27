use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use proto::answer::Detail;
use proto::event::Event as Payload;
use proto::pane_request;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_core::telemetry::event::PaneEvent;
use zeno_daemon_proto as proto;

use crate::canvas::Document;
use crate::clock;
use crate::pane::TerminalPane;
use crate::persist::{self, Tab};
use crate::pty::{self, Grid};
use crate::screen::{Screen, Settled};
use crate::scrollback::Saver;
use crate::spawn;
use crate::tab_layout::Layout;

use super::{
    Cause, Handled, Launched, ProgramLaunch, Reply, Session, Shared, Starting, Target, flag_names,
    given_name, place_in, put_back, saved_canvas_record, saved_conversation_record, saved_pane,
    valid_name,
};

/// How long a closed pane is remembered for a reopen when no setting says, in minutes.
pub(super) const REOPEN_CLOSED_MINUTES: u32 = 60;

#[derive(Debug)]
pub(crate) struct ReopeningDocument {
    closed: persist::ClosedPane,
    target: Target,
    label: Option<String>,
    callsign: String,
    callsign_taken: Option<String>,
    name_taken: Option<String>,
}

impl ReopeningDocument {
    pub(crate) fn name(&self) -> &str {
        &self.closed.pane.name
    }
}

/// A closed pane being brought back ([`Session::prepare_reopen`]).
#[derive(Debug)]
pub(super) struct Reopening {
    /// What was remembered of it, kept again if it does not start.
    pub(super) closed: persist::ClosedPane,
    /// The history still needed if this close expires while its process is starting.
    _work_log: Option<Arc<crate::post_history::Snapshot>>,
    /// The shell running nothing, for when its directory is gone: its agent's session, resumed
    /// anywhere else, would find no conversation.
    pub(super) plain: Launched,
    pub(super) home: PathBuf,
    /// What starts its agent's session again, when it starts with that.
    pub(super) resume: Option<persist::Resume>,
    pub(super) program_resume: Option<ProgramLaunch>,
    /// Its callsign and its given name as it closed, when an open pane holds either now.
    callsign_taken: Option<String>,
    name_taken: Option<String>,
    /// The daemon is reopening it after its parent, which nobody asked for by itself.
    with_parent: bool,
    scrollback: Arc<Saver>,
    settled: Arc<Settled>,
    /// Its terminal with the scrollback it closed with, once that has been read.
    pub(super) brought_back: Option<Screen>,
}

/// What of a create a reopened pane's placing needs once its process has started.
pub(super) struct StartedPane<'a> {
    pub(super) grid: Grid,
    pub(super) program: &'a str,
    pub(super) target: Target,
}

impl Reopening {
    /// Waits for what ran in the pane when it closed to end, as its hang-up makes it within
    /// [`crate::pane::KILL_GRACE`], so that its agent's session is never resumed beside the agent
    /// still writing to it. A second past the grace it goes ahead, and says so.
    /// Reads the scrollback the pane closed with, outside the session's lock.
    pub(super) fn bring_back_scrollback(&mut self, pane: &str, grid: Grid) {
        self.brought_back = self.scrollback.brought_back(pane, grid, &self.settled);
    }

    pub(super) fn wait_for_closing(&self, pane: &str) {
        let deadline =
            clock::machine_now() + crate::pane::KILL_GRACE + std::time::Duration::from_secs(1);
        let running = || self.closed.groups.iter().any(|&group| pty::group_exists(group));
        while running() {
            if clock::machine_now() >= deadline {
                log::warn(
                    "daemon.pane.reopen_overlaps",
                    fields! {
                        "pane" => pane,
                        "impact" => "a process the pane ran when it closed is still running, \
                                     after it was killed, as the pane starts again",
                        "check" => "whether that process is stuck in the kernel; `ps -g` with \
                                    the group shows it",
                    },
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

/// Starts and places a pane a reopen has prepared, and gives `then` the reply and whether what it
/// runs had started. `then` runs under the lock that placed the pane. Waits seconds for what ran
/// in the pane when it closed to end.
pub(crate) fn carry_out<T>(
    shared: &Shared,
    prepared: Handled,
    cause: Option<&Cause>,
    then: impl FnOnce(&mut Session, Reply, bool) -> T,
) -> T {
    let _canvas;
    let (reply, ran, mut session) = match prepared {
        Handled::Start(mut starting) => {
            let started = starting.start();
            let ran = started.is_ok();
            let mut session = shared.lock();
            session.cause = cause.cloned();
            (session.started(*starting, started), ran, session)
        }
        Handled::ReopenCanvas(starting) => {
            _canvas = shared.canvases.operation();
            let document = shared.canvases.read(starting.name());
            let mut session = shared.lock();
            session.cause = cause.cloned();
            (session.reopen_canvas(*starting, document), false, session)
        }
        Handled::ReopenConversation(starting) => {
            let mut session = shared.lock();
            session.cause = cause.cloned();
            (session.reopen_conversation(*starting), false, session)
        }
        other => unreachable!("only a prepared reopen gets here, never {other:?}"),
    };
    session.cause = None;
    let given = then(&mut session, reply, ran);
    session.state_changed();
    given
}

/// A request to reopen `pane`, in a tab with a new name if it needs one.
pub(crate) fn asking_back(pane: &str) -> pane_request::Reopen {
    pane_request::Reopen { pane: pane.to_string(), tab: Minter::new(Mint::Drawn).tab().to_string() }
}

/// Brings back a pane closed here. Also says whether what it runs had started, after which a pane
/// that was lost may have done something.
pub(crate) fn reopen_here(shared: &Shared, reopen: pane_request::Reopen) -> (Reply, bool) {
    shared.await_manifests_to_resume();
    let prepared = {
        let mut session = shared.lock();
        match session.unavailable() {
            Some(why) => Err(Reply::refused(why)),
            None if session.restoring => {
                Err(Reply::refused("the daemon is still restoring its panes"))
            }
            None => session.prepare_reopen(reopen, false),
        }
    };
    match prepared {
        Ok(prepared) => carry_out(shared, prepared, None, |_, reply, ran| (reply, ran)),
        Err(reply) => (reply, false),
    }
}

impl Session {
    /// Checks a reopen and reserves its names, as [`Session::prepare`] does a create's. The pane
    /// starts outside the lock once what ran in it has ended ([`Starting::start`]), and
    /// [`Session::started`] places it.
    pub(super) fn reopen(&mut self, reopen: pane_request::Reopen) -> Handled {
        match self.prepare_reopen(reopen, false) {
            Ok(starting) => starting,
            Err(reply) => Handled::Reply(reply),
        }
    }

    pub(crate) fn reopen_at(&mut self, asked: proto::ReopenAt) -> Handled {
        let Some(at) = asked.at else {
            return Handled::Reply(Reply::refused("the reopen has no spanning layout"));
        };
        let reopen = pane_request::Reopen { pane: asked.pane, tab: at.tab.clone() };
        match self.prepare_reopen_at(reopen, false, Some(at)) {
            Ok(starting) => starting,
            Err(reply) => Handled::Reply(reply),
        }
    }

    /// `with_parent` when the daemon reopens a helper because its parent was reopened, rather than
    /// somebody asking for the helper.
    pub(crate) fn prepare_reopen(
        &mut self,
        reopen: pane_request::Reopen,
        with_parent: bool,
    ) -> Result<Handled, Reply> {
        self.prepare_reopen_at(reopen, with_parent, None)
    }

    fn prepare_reopen_at(
        &mut self,
        reopen: pane_request::Reopen,
        with_parent: bool,
        at: Option<proto::placement::InTree>,
    ) -> Result<Handled, Reply> {
        if self.stopping {
            return Err(Reply::refused("the daemon is stopping"));
        }
        valid_name("tab", &reopen.tab).map_err(Reply::refused)?;
        let now_ms = clock::now_ms();
        self.forget_expired_closed();
        let asked = reopen.pane.as_str();
        let Some(index) = self.closed.iter().rposition(|closed| {
            closed.until_ms > now_ms
                && (closed.pane.name == asked || closed.pane.callsign.as_deref() == Some(asked))
        }) else {
            return Err(Reply::not_there(format!(
                "no pane closed on this daemon is remembered as {asked}: it was not closed here, \
                 its time to be reopened is up, or it was reopened already"
            )));
        };
        let (closed, resume) = self.closed_to_reopen(index, with_parent)?;
        let saved = closed.pane.clone();
        let pane = saved.name.clone();
        let target = if let Some(at) = at {
            self.reopen_tree_target(&closed, at)?
        } else {
            self.free_tab(&reopen.tab)?;
            Target::Reopened { tab: closed.tab.clone(), fresh: reopen.tab }
        };
        self.closed[index].reopening = true;

        let name_taken = given_name(saved.label.as_deref())
            .filter(|given| self.name_taken(given, &pane).is_some())
            .map(str::to_string);
        let label = if name_taken.is_some() { None } else { saved.label.clone() };
        let callsign_taken =
            saved.callsign.clone().filter(|callsign| self.callsign_clashes(callsign, &pane));
        let callsign = match saved.callsign.clone().filter(|_| callsign_taken.is_none()) {
            Some(callsign) => callsign,
            None => self.draw_callsign(
                given_name(label.as_deref()),
                saved.grid.is_some().then_some(saved.cwd.as_path()),
                &[],
            ),
        };
        self.reserve_pane(&pane, &target, &callsign);
        if saved.grid.is_none() {
            let reopening =
                ReopeningDocument { closed, target, label, callsign, callsign_taken, name_taken };
            return Ok(if saved.conversation.is_some() {
                Handled::ReopenConversation(Box::new(reopening))
            } else {
                Handled::ReopenCanvas(Box::new(reopening))
            });
        }

        let called = given_name(label.as_deref()).unwrap_or(&callsign).to_string();
        let which = spawn::Which { pane: &pane, name: &called, callsign: &callsign };
        let shell = self.settings.shell.clone().unwrap_or_default();
        let ((argv, environment), plain) = self.reopening_launch(&shell, which, resume.as_ref());
        let shell_fallback = self.shell_fallback(&shell, |default| {
            let (launch, plain) = self.reopening_launch(default, which, resume.as_ref());
            (launch, Some(plain))
        });
        let program_resume = saved
            .resume
            .is_none()
            .then(|| self.program_launch(&shell, which, saved.program_resume.as_ref()))
            .flatten();

        Ok(Handled::Start(Box::new(Starting {
            pane,
            label_from_session: saved.label_from_session && label.is_some(),
            label,
            callsign,
            command: resume.as_ref().map(|resume| resume.command.join(" ")),
            quiet: saved.quiet,
            quick_terminal: false,
            show_in_sidebar: saved.show_in_sidebar,
            parent: saved.parent.clone(),
            target,
            grid: saved.grid.expect("the state file checked this terminal's grid"),
            cwd: saved.cwd.clone(),
            home_instead: None,
            argv,
            environment,
            shell_fallback,
            reopening: Some(Box::new(Reopening {
                _work_log: self.persister.pin_reopening_log(&saved.episodes),
                closed,
                plain,
                home: self.home.clone(),
                resume,
                program_resume,
                callsign_taken,
                name_taken,
                with_parent,
                scrollback: Arc::clone(&self.scrollback),
                settled: Arc::clone(&self.settled),
                brought_back: None,
            })),
            prompt: None,
        })))
    }

    /// The closed pane at `index`, once checked, and the resume it starts with. Its reopen waits for
    /// every process group it lists to end: also what another closed pane ran in the session, when
    /// this one last ran a helper in it.
    fn closed_to_reopen(
        &self,
        index: usize,
        with_parent: bool,
    ) -> Result<(persist::ClosedPane, Option<persist::Resume>), Reply> {
        let manifests = self.detecting.manifests();
        let manifests = manifests.as_deref();
        self.check_reopenable(&self.closed[index], with_parent, manifests)?;
        let mut closed = self.closed[index].clone();
        let Some(resume) = closed.pane.resume.as_ref() else { return Ok((closed, None)) };
        let runs = resume.for_agent(manifests).runnable(&closed.pane.name, &closed.pane.cwd);
        if resume.starts_a_helper(manifests) {
            let others = self.groups_closing_in(resume, manifests);
            closed.groups.extend(others);
        }
        Ok((closed, Some(runs)))
    }

    fn reopen_tree_target(
        &self,
        closed: &persist::ClosedPane,
        mut at: proto::placement::InTree,
    ) -> Result<Target, Reply> {
        let pane = &closed.pane.name;
        if at.tab != closed.tab.name {
            return Err(Reply::refused(format!("pane {pane} did not close in tab {}", at.tab)));
        }
        at.label = Some(closed.tab.label.clone());
        let placement = proto::Placement { r#where: Some(proto::placement::Where::InTree(at)) };
        self.target(Some(placement), pane, closed.pane.parent.as_deref())
    }

    fn reopening_launch(
        &self,
        shell: &proto::Shell,
        which: spawn::Which<'_>,
        resume: Option<&persist::Resume>,
    ) -> (Launched, Launched) {
        let line = resume
            .map(|resume| resume.line(&pty::shell(shell.command.as_deref(), &self.inherited)));
        let requested = HashMap::new();
        (
            self.launch_with(shell, which, line.as_deref(), &requested),
            self.launch_with(shell, which, None, &requested),
        )
    }

    fn check_reopenable(
        &self,
        closed: &persist::ClosedPane,
        with_parent: bool,
        manifests: Option<&zeno_detect::Manifests>,
    ) -> Result<(), Reply> {
        let pane = &closed.pane.name;
        if closed.reopening || self.pane_index(pane).is_some() || self.reserved.contains(pane) {
            return Err(Reply::refused(format!(
                "pane {pane} is open, or being started, so there is nothing to reopen"
            )));
        }
        if with_parent && closed.pane.grid.is_none() {
            return Err(Reply::refused(format!("pane {pane} has no parent")));
        }
        if let Some(target) = &closed.pane.conversation {
            self.check_conversation_available(target)?;
        }
        if let Some(holder) =
            closed.pane.resume.as_ref().and_then(|resume| self.gives_way(resume, pane, manifests))
        {
            return Err(Reply::refused(crate::restart::held_by(pane, &holder)));
        }
        Ok(())
    }

    pub(crate) fn reopen_conversation(&mut self, starting: ReopeningDocument) -> Reply {
        let record = saved_conversation_record(&starting.closed.pane);
        self.reopen_document(starting, record)
    }

    pub(crate) fn reopen_canvas(
        &mut self,
        starting: ReopeningDocument,
        document: std::io::Result<Document>,
    ) -> Reply {
        let document = match document {
            Ok(document) => document,
            Err(error) => {
                let name = &starting.closed.pane.name;
                self.release_pane(name, &starting.target);
                self.reopen_failed(&starting.closed);
                return Reply::refused(format!("could not reopen canvas {name}: {error}"));
            }
        };
        let record = saved_canvas_record(&starting.closed.pane, &document);
        self.reopen_document(starting, record)
    }

    fn reopen_document(&mut self, starting: ReopeningDocument, mut record: proto::Pane) -> Reply {
        let ReopeningDocument { closed, mut target, label, callsign, callsign_taken, name_taken } =
            starting;
        let name = closed.pane.name.clone();
        self.release_pane(&name, &target);
        if let Some(refused) = self.starting_refusal(&name, &target) {
            self.reopen_failed(&closed);
            return refused;
        }
        record.name = label;
        record.callsign = Some(callsign.clone());
        record.reopened_after = closed.pane.episodes.reopened_after();
        let reopened_after = record.reopened_after;
        self.open_document(record, closed.pane.hidden_from);
        self.no_longer_closed(&name, &mut target);
        self.rejoin_helpers(&name, reopened_after);
        let (tab, made_tab) = self.place_reopen_target(&name, target);
        self.record_pane(&name, PaneEvent::Reopened);
        let reopened = proto::Reopened {
            pane: name,
            callsign,
            tab,
            made_tab,
            resumed: false,
            callsign_taken,
            name_taken,
        };
        Reply { detail: Some(Box::new(Detail::Reopened(reopened))), ..Reply::done() }
    }

    /// Whether `callsign`, a closed pane's, would now mean another pane too: one open here, or
    /// starting, holds it as its callsign or its name, or an agent joined messaging by it.
    fn callsign_clashes(&self, callsign: &str, pane: &str) -> bool {
        self.callsign_holder(callsign, pane).is_some()
            || self
                .panes
                .iter()
                .any(|open| given_name(open.record.name.as_deref()) == Some(callsign))
            || self.closed.iter().any(|closed| {
                closed.reopening
                    && closed.pane.name != pane
                    && given_name(closed.pane.label.as_deref()) == Some(callsign)
            })
            || poison::lock(&self.joined, "daemon.messages.joined").contains_key(callsign)
    }

    /// Leaves a pane a reopen did not bring back to be reopened again.
    pub(super) fn reopen_failed(&mut self, closed: &persist::ClosedPane) {
        match self.closed.iter_mut().find(|kept| kept.pane.name == closed.pane.name) {
            Some(kept) => kept.reopening = false,
            None => self.closed.push(persist::ClosedPane { reopening: false, ..closed.clone() }),
        }
    }

    /// Opens and places a reopened pane once its process has started: joined with its parent again
    /// when that is open here, and running its agent's session when it resumes one, as a restored
    /// pane is.
    pub(super) fn finish_reopen(
        &mut self,
        mut record: proto::Pane,
        started: StartedPane<'_>,
        mut reopening: Reopening,
        process: pty::Started,
    ) -> Reply {
        let StartedPane { grid, program, mut target } = started;
        let saved = &reopening.closed.pane;
        record.color.clone_from(&saved.color);
        let parent = saved.parent.as_deref();
        let parent_open = parent.is_some_and(|parent| self.pane_index(parent).is_some());
        // A helper can close before its parent, as when a client closes a parent's helpers deepest
        // first, and come back before it: it comes back as its parent's close would have left it,
        // asking for the person, until its parent is reopened and takes it back.
        let parent_closed_here = parent.filter(|_| !parent_open).and_then(|parent| {
            self.closed
                .iter()
                .find(|closed| closed.pane.name == parent)
                .map(persist::ClosedPane::record)
        });
        let reunited = parent_open || (reopening.with_parent && parent_closed_here.is_none());
        let mut quiet_before_orphaned = saved.quiet_before_orphaned;
        // Somebody asked for this helper while its parent is closed, so it is theirs to close. Not
        // one coming back with a parent that closed again while it started.
        let kept = parent.is_some() && !parent_open && !reopening.with_parent;
        if reunited {
            if saved.parent_closed {
                record.quiet = saved.quiet_before_orphaned.unwrap_or(saved.quiet);
            }
            record.parent_closed = false;
            quiet_before_orphaned = None;
        } else if parent_closed_here.is_some() && !saved.parent_closed {
            record.parent_closed = true;
            quiet_before_orphaned = Some(saved.quiet);
            record.quiet = false;
        } else {
            record.parent_closed = saved.parent_closed;
        }
        if let Some(resume) = &reopening.resume {
            record.session = Some(resume.session.clone());
            record.resume = Some(resume.record());
            // In its state before it closed, which this run of the agent did not see begin.
            record.state_since_ms = None;
        }
        record.plugin_settings = persist::plugin_settings_record(&saved.plugin_settings);
        record.context_generation = saved.context_generation + 1;
        let mut episodes = saved.episodes.clone();
        if let Some(orphan) = &mut episodes.orphan {
            orphan.kept |= kept;
        }
        let crash_resume =
            crash_brought_back(saved, reopening.resume.is_some(), &mut episodes, &mut record);
        let brought_back = reopening.brought_back.take();
        let opened =
            self.open(record.clone(), grid, process, program, Some(episodes), brought_back);
        if let Err(reply) = opened {
            self.reopen_failed(&reopening.closed);
            return reply;
        }
        self.no_longer_closed(&record.pane, &mut target);
        let index = self.pane_index(&record.pane).expect("the pane just opened");
        let reopened = &mut self.panes[index];
        reopened.hidden_from.clone_from(&saved.hidden_from);
        reopened.quiet_before_orphaned = quiet_before_orphaned;
        reopened.kept_after_parent_closed = kept && record.parent_closed;
        if let Some(parent) = parent_closed_here.filter(|_| !saved.parent_closed) {
            reopened.episodes.orphan_after(&mut reopened.record, &parent);
            let record = reopened.record.clone();
            self.emit(Payload::PaneChanged(proto::PaneChanged { pane: Some(record) }));
        }
        let terminal = self.panes[index].body.terminal_mut().expect("just opened a terminal pane");
        terminal.crash_resume = crash_resume;
        if let Some(resume) = &reopening.resume {
            terminal.session_id = Some(resume.session.clone());
            terminal.restart_env.clone_from(&resume.env);
            terminal.resume = Some(resume.clone());
        }
        self.mend_resume(index);
        let (tab, made_tab) = self.place_reopen_target(&record.pane, target);
        self.record_pane(&record.pane, PaneEvent::Reopened);
        self.rejoin_helpers(&record.pane, saved.episodes.reopened_after());
        let resumed = reopening.resume.is_some();
        log::info(
            "daemon.pane.reopened",
            fields! {
                "pane" => record.pane,
                "tab" => tab,
                "made_tab" => made_tab,
                "agent" => reopening.closed.agent.as_deref().unwrap_or_default(),
                "resumed" => resumed,
                "flags" => reopening.resume.as_ref().map(|resume| {
                    flag_names(resume.command.get(1..).unwrap_or_default())
                }).unwrap_or_default(),
                "callsign_taken" => reopening.callsign_taken.is_some(),
                "name_taken" => reopening.name_taken.is_some(),
            },
        );
        let reopened = proto::Reopened {
            pane: record.pane,
            callsign: record.callsign.clone().unwrap_or_default(),
            tab,
            made_tab,
            resumed,
            callsign_taken: reopening.callsign_taken,
            name_taken: reopening.name_taken,
        };
        Reply { detail: Some(Box::new(Detail::Reopened(reopened))), ..Reply::done() }
    }

    /// Forgets the closed `pane`, now open, taking the place it goes back to as remembered now:
    /// another pane of its tab may have been brought back while this one started
    /// ([`Session::follow_reopened_tab`]).
    fn no_longer_closed(&mut self, pane: &str, target: &mut Target) {
        for closed in self.closed.extract_if(.., |closed| closed.pane.name == pane) {
            if let Target::Reopened { tab, .. } = target {
                *tab = closed.tab;
            }
        }
    }

    fn place_reopen_target(&mut self, pane: &str, target: Target) -> (String, bool) {
        match target {
            Target::Reopened { tab, fresh } => self.place_reopened(pane, &tab, fresh),
            Target::InTree { ref tab, makes, .. } => {
                let tab = tab.clone();
                self.place(pane, target);
                (tab, makes)
            }
            _ => unreachable!("a reopened pane needs its former tab or a tab of its own"),
        }
    }

    /// Puts a reopened pane back in the tab it closed out of: where it was when that is
    /// unchanged, else beside a pane it was beside, else at the tab's end. A tab spanning
    /// machines is the window's to arrange, so it goes elsewhere. With that tab gone, a helper
    /// joins its parent's helpers; anything else gets a new tab, `fresh`, named and hidden as the
    /// old one was, which the old one's other closed panes go back to. Says which tab it went
    /// into, and whether it made it.
    pub(super) fn place_reopened(
        &mut self,
        pane: &str,
        closed: &persist::ClosedTab,
        fresh: String,
    ) -> (String, bool) {
        let in_old_tab =
            self.tab_index(&closed.name).filter(|&index| !self.tabs[index].layout.has_foreign());
        let among_helpers =
            || closed.helpers_of.as_deref().and_then(|parent| self.helpers_tab(parent));
        if let Some(index) = in_old_tab.or_else(among_helpers) {
            let place = in_old_tab.is_some().then_some(closed);
            return (self.put_back_into(index, pane, place), false);
        }
        let mut layout = Layout::default();
        let local_float_revision = put_back(&mut layout, pane, Some(closed));
        let tab = Tab {
            name: fresh.clone(),
            label: closed.label.clone(),
            color: closed.color.clone(),
            layout,
            zoomed: None,
            zoomed_panes: Vec::new(),
            hidden: closed.hidden,
            helpers_of: closed.helpers_of.clone(),
            layout_generation: 0,
            local_float_revision,
        };
        let record = tab.record();
        self.tabs.push(tab);
        self.emit(Payload::TabOpened(proto::TabOpened { tab: Some(record) }));
        if self.tab_index(&closed.name).is_none() {
            self.follow_reopened_tab(&closed.name, &fresh);
        }
        (fresh, true)
    }

    /// Has the panes still closed that were in the tab `gone` go back to `fresh`, which a reopen
    /// made in its place.
    fn follow_reopened_tab(&mut self, gone: &str, fresh: &str) {
        for closed in self.closed.iter_mut().filter(|closed| closed.tab.name == gone) {
            closed.tab.name = fresh.to_string();
        }
    }

    /// Puts `pane` into tab `index`: between `beside` as it was when that part of the tab is
    /// unchanged, else beside one of them, else at the tab's end. Says the tab's name.
    pub(super) fn put_back_into(
        &mut self,
        index: usize,
        pane: &str,
        place: Option<&persist::ClosedTab>,
    ) -> String {
        let tab = &mut self.tabs[index];
        tab.local_float_revision =
            tab.local_float_revision.max(put_back(&mut tab.layout, pane, place));
        let (name, record) = (tab.name.clone(), tab.record());
        self.emit(Payload::TabChanged(proto::TabChanged { tab: Some(record) }));
        name
    }

    /// Keeps `pane`, about to close because a client asked, for a reopen to bring back
    /// ([`persist::ClosedPane`]), for as long as the setting says. Not while the daemon stops or
    /// hands over, whose panes are saved or handed over whole. `with_parent` when the daemon closes
    /// it for its closed parent, rather than somebody asking.
    pub(super) fn remember_closing(&mut self, pane: &str, with_parent: bool) {
        let minutes = self.settings.reopen_closed_minutes.unwrap_or(REOPEN_CLOSED_MINUTES);
        if minutes == 0 || self.stopping || self.replacing.is_frozen() {
            return;
        }
        let (Some(index), Some(tab)) = (self.pane_index(pane), self.tab_of(pane)) else { return };
        let (held, tab) = (&self.panes[index], &self.tabs[tab]);
        if held.record.quick_terminal {
            return;
        }
        let closed_at_ms = clock::now_ms();
        let mut saved = saved_pane(held, true);
        saved.program_resume =
            held.body.terminal().and_then(|terminal| terminal.io.program_resume(true));
        // A restart ended its agent to resume this session, which the pane still showed.
        let restarted = held.body.terminal().and_then(|terminal| terminal.resume_left.as_ref());
        if let Some(left) = restarted.filter(|left| left.restarted && saved.resume.is_none()) {
            saved.resume = Some(left.resume.clone());
        }
        if saved.resume.is_none() {
            saved.resume = held.body.terminal().and_then(|terminal| terminal.gave_way.clone());
        }
        if saved.resume.is_some() {
            saved.program_resume = None;
        }
        // A pane that floated over a window comes back where it was before it did, or in a tab
        // of its own: its place in the window went as it closed.
        let mut place = place_in(tab, pane);
        if saved.window_float.take().is_some() {
            place =
                saved.hidden_from.take().unwrap_or(persist::ClosedTab { hidden: false, ..place });
        }
        // The record names no agent for one that a restart ended or that crashed.
        let ended = saved.resume.as_ref().map(|resume| resume.agent.clone());
        let ended = ended.or_else(|| held.record.crash.as_ref().map(|crash| crash.harness.clone()));
        let closed = persist::ClosedPane {
            pane: saved,
            agent: held.record.harness.clone().or(ended),
            closed_at_ms,
            until_ms: closed_at_ms.saturating_add(u64::from(minutes) * 60_000),
            tab: place,
            groups: held.body.terminal().map_or_else(Vec::new, TerminalPane::groups),
            reopening: false,
            with_parent,
        };
        self.forget_expired_closed();
        self.closed.retain(|kept| kept.pane.name != pane);
        self.closed.push(closed);
        let excess = self.closed.len().saturating_sub(zeno_daemon_proto::CLOSED_PANES_KEPT);
        let forgotten: Vec<persist::ClosedPane> = self.closed.drain(..excess).collect();
        for gone in forgotten {
            self.forget_pane(&gone.pane.name);
        }
        log::info("daemon.pane.remembered", fields! { "pane" => pane, "minutes" => minutes });
    }

    /// Lets go of the closed panes past their time, telling the plugins each can no longer be
    /// reopened.
    pub(crate) fn forget_expired_closed(&mut self) {
        let now_ms = clock::now_ms();
        let (kept, expired) = std::mem::take(&mut self.closed)
            .into_iter()
            .partition(|closed| closed.reopening || closed.until_ms > now_ms);
        self.closed = kept;
        for gone in expired {
            self.forget_pane(&gone.pane.name);
        }
    }

    /// The latest a reopen can bring `pane` back, while it is remembered.
    pub(crate) fn reopen_until(&self, pane: &str) -> Option<u64> {
        self.remembered(clock::now_ms())
            .find(|closed| closed.pane.name == pane)
            .map(|closed| closed.until_ms)
    }

    pub(crate) fn api_reopenable_panes(&self) -> zeno_api::ReopenablePanes {
        let now_ms = clock::now_ms();
        let panes = self
            .closed
            .iter()
            .filter(|closed| closed.reopening || closed.until_ms > now_ms)
            .map(|closed| closed.api_record(self.api.source()))
            .collect();
        zeno_api::ReopenablePanes { panes }
    }

    pub(super) fn api_reopenable(&self, pane: &str) -> Option<zeno_api::ReopenablePane> {
        self.remembered(clock::now_ms())
            .find(|closed| closed.pane.name == pane)
            .map(|closed| closed.api_record(self.api.source()))
    }

    /// Whether a pane closed here can be reopened by `pane`, its id or its callsign as it closed.
    pub(crate) fn remembers_closed(&self, pane: &str) -> bool {
        self.remembered(clock::now_ms())
            .any(|closed| closed.pane.name == pane || closed.pane.callsign.as_deref() == Some(pane))
    }

    /// The closed panes a reopen can still bring back at `now_ms`, oldest first.
    pub(super) fn remembered(
        &self,
        now_ms: u64,
    ) -> impl DoubleEndedIterator<Item = &persist::ClosedPane> {
        self.closed.iter().filter(move |closed| closed.until_ms > now_ms)
    }
}

/// A pane that closed crashed comes back crashed, with the resume a restart runs, unless
/// reopening it resumes its session, which is no crash.
fn crash_brought_back(
    saved: &persist::Pane,
    resumes: bool,
    episodes: &mut crate::episodes::Saved,
    record: &mut proto::Pane,
) -> Option<persist::Resume> {
    if resumes {
        episodes.crash = None;
        return None;
    }
    let resume = saved.crash_resume.clone().filter(|_| episodes.crash.is_some())?;
    record.session = Some(resume.session.clone());
    record.resume = Some(resume.record());
    Some(resume)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{scratch, session};
    use super::*;
    use zeno_daemon_proto::Outcome;

    #[test]
    fn a_save_keeps_the_work_log_of_a_reopen_that_outlasts_expiry() {
        let dir = scratch("log-reopen");
        let path = dir.join("daemon.state.json");
        let log = crate::post_history::Log::default();
        log.changed(crate::episodes::Post { group: "pair".into(), number: 3 }, true);
        let staged = log.snapshot().unwrap().stage(&path).unwrap();
        let history =
            crate::post_history::directory(&path).join(format!("{}.jsonl", staged.after.id));
        let now_ms = clock::now_ms();
        let mut closed: persist::ClosedPane = serde_json::from_value(serde_json::json!({
            "pane": {"pane": "p1", "cwd": dir, "grid": Grid::FALLBACK,
                     "episodes": {"post_log": staged.after}},
            "closed_at_ms": now_ms, "until_ms": now_ms + 60_000,
            "tab": {"tab": "t1", "label": proto::Label::default()}
        }))
        .unwrap();
        staged.confirm();
        closed.pane.episodes.read_posts(&path).unwrap();

        let (shared, _events) = session(&path);
        let mut held = shared.lock();
        held.restoring = false;
        held.closed.push(closed);
        let reopening = held
            .prepare_reopen(pane_request::Reopen { pane: "p1".into(), tab: "t2".into() }, false)
            .unwrap();
        let Handled::Start(mut reopening) = reopening else {
            panic!("a terminal pane should start outside the session lock");
        };
        held.closed[0].until_ms = 0;
        let state = held.persisted();
        assert!(state.closed_panes.is_empty());
        let persister = Arc::clone(&held.persister);
        drop(held);

        let started = reopening.start();
        assert_eq!(shared.lock().started(*reopening, started).outcome, Outcome::Done);
        persister.arm();
        persister.stopping(state);
        persister.wait_until_stopped(std::time::Duration::from_secs(5));
        assert!(path.exists(), "the intervening save completed");
        assert!(history.exists(), "a reopen still needs this log");
        shared.lock().close_everything();
        drop(shared);
        let _ = std::fs::remove_dir_all(dir);
    }
}
