//! What the runtime asks of the daemon (`zeno_lua::host::Host`).

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use zeno_api::answer::Detail;
use zeno_api::pane_request::Request as Asked;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::file_ref::FileRef;

use zeno_lua::crew::StateId;
use zeno_lua::host::{
    Bound, Called, Cause, Clock, CopyDone, Exec, ExecId, FileAnswer, FileCall, FileDone, FileList,
    FileStat, FilesCopied, Holding, Host, Intent, IoFailure, JsonMap, Machine, PaneAnswered,
    PanePlacement, PidInfo, PidWatch, PluginId, PluginIdentity, ProcessEvent, ProcessId,
    Publication, RecordPane, Refused, Spawn, SystemClock, Wake, World, WriteFile,
};

use zeno_lua::prompt::Prompt;
use zeno_rows::ListSource;

use super::pool::aside;
use crate::clock::{self, Moment};
use crate::session::Shared;
use crate::verbs::Verbs;
use crate::work::Run;

/// The daemon's clock, for plugins. The CPU time a handler spends and the local time zone are the
/// machine's.
pub(crate) struct PluginClock {
    started: Moment,
    machine: SystemClock,
}

impl PluginClock {
    pub(crate) fn new() -> PluginClock {
        PluginClock { started: clock::now(), machine: SystemClock::new() }
    }
}

impl Clock for PluginClock {
    fn now_ms(&self) -> u64 {
        clock::now_ms()
    }

    fn monotonic(&self) -> Duration {
        clock::since(self.started)
    }

    fn thread_cpu(&self) -> Duration {
        self.machine.thread_cpu()
    }

    fn utc_offset_s(&self, at_ms: u64) -> i32 {
        self.machine.utc_offset_s(at_ms)
    }
}

pub(super) struct DaemonHost {
    pub(super) shared: Weak<Shared>,
    pub(super) machine: Machine,
    pub(super) verbs: Arc<Verbs>,
    pub(super) exec: Arc<super::exec::Pool>,
    pub(super) spawns: Arc<super::spawn::Spawns>,
    pub(super) pid_watches: Option<super::pid::PidWatches>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) copy: super::shared_copy::SharedCopy,
}

impl Host for DaemonHost {
    fn begin_overlays(&self, owner: &zeno_core::overlay::Owner) {
        if let Some(shared) = self.shared.upgrade() {
            let _ = poison::lock(&shared.overlays, "daemon.overlays").begin(owner);
        }
    }

    fn retire_overlays(&self, owner: &zeno_core::overlay::Owner) {
        if let Some(shared) = self.shared.upgrade() {
            poison::lock(&shared.overlays, "daemon.overlays").retire(owner);
        }
    }

    fn put_overlay(
        &self,
        owner: &zeno_core::overlay::Owner,
        workstation: bool,
        key: &str,
        mut draft: zeno_core::overlay::Draft,
        by_person: bool,
    ) -> Result<(u64, String), zeno_core::overlay::Rejection> {
        let shared = self.shared.upgrade().ok_or_else(overlay_stopped)?;
        let session = shared.lock();
        if session.unavailable().is_some() {
            return Err(overlay_stopped());
        }
        let scope = if workstation {
            zeno_core::overlay::Scope::Workstation
        } else {
            zeno_core::overlay::Scope::Remote { daemon: &self.machine.daemon }
        };
        session.resolve_overlay_pane(&mut draft, scope)?;
        let accepted = poison::lock(&shared.overlays, "daemon.overlays").publish(
            owner,
            "",
            key,
            &draft,
            scope,
            self.clock.now_ms(),
            by_person,
        )?;
        shared.plugins.feed().overlays_changed();
        Ok((accepted.generation, accepted.handle))
    }

    fn remove_overlay(&self, owner: &zeno_core::overlay::Owner, key: &str) {
        if let Some(shared) = self.shared.upgrade() {
            poison::lock(&shared.overlays, "daemon.overlays").remove(owner, key);
            shared.plugins.feed().overlays_changed();
        }
    }

    fn respond_overlay(
        &self,
        workstation: bool,
        handle: &str,
        generation: u64,
        button: &str,
    ) -> Result<(), zeno_core::overlay::Rejection> {
        use flexid::{OsRandom, RandomSource};
        use zeno_core::overlay::{Rejection, RejectionCode};
        if !workstation {
            return Err(Rejection::new(
                RejectionCode::WrongScope,
                "scripted responses require the workstation",
            ));
        }
        let shared = self.shared.upgrade().ok_or_else(overlay_stopped)?;
        let mut bytes = [0u8; 16];
        OsRandom.fill_bytes(&mut bytes).map_err(|_| overlay_stopped())?;
        let response = format!("{:032x}", u128::from_le_bytes(bytes));
        poison::lock(&shared.overlays, "daemon.overlays").respond(
            &zeno_daemon_proto::RespondOverlay {
                handle: handle.to_string(),
                generation,
                button: button.to_string(),
                response,
            },
        )?;
        shared.plugins.feed().overlays_changed();
        Ok(())
    }

    fn acknowledge_overlay(
        &self,
        owner: &zeno_core::overlay::Owner,
        generation: u64,
        submission: &str,
        refusal: Option<String>,
    ) {
        if let Some(shared) = self.shared.upgrade() {
            let _ = poison::lock(&shared.overlays, "daemon.overlays").ack(
                owner,
                zeno_daemon_proto::AckSubmission {
                    generation,
                    submission: submission.to_string(),
                    refusal,
                },
            );
        }
    }

    fn exec(&self, plugin: &PluginIdentity, id: ExecId, mut exec: Exec) -> Result<(), IoFailure> {
        let Some(directory) = exec.directory.take() else {
            return self.exec.submit(plugin, id, exec);
        };
        let shared = self.shared.upgrade().ok_or_else(|| IoFailure::new("exec_unavailable"))?;
        self.exec.submit_elsewhere(&shared.work, plugin, id, &directory, exec)
    }

    fn cancel_execs(&self, ids: &[ExecId]) {
        self.exec.cancel(ids);
    }

    fn spawn(
        &self,
        plugin: &PluginIdentity,
        id: ProcessId,
        mut request: Spawn,
    ) -> Result<(), IoFailure> {
        let Some(directory) = request.directory.take() else {
            return self.spawns.submit(plugin, id, request, self.exec.login());
        };
        let shared = self.shared.upgrade().ok_or_else(|| IoFailure::new("spawn_unavailable"))?;
        self.spawns.submit_elsewhere(&shared.work, plugin, id, &directory, &request)
    }

    fn stop_spawn(&self, id: ProcessId, _reason: &'static str) {
        self.spawns.stop(id);
    }

    fn watch_pid(&self, id: ProcessId, request: PidWatch) -> Result<PidInfo, IoFailure> {
        self.pid_watches
            .as_ref()
            .ok_or_else(|| IoFailure::new("watch_unavailable"))?
            .watch(id, request)
    }

    fn stop_watching_pid(&self, id: ProcessId) {
        if let Some(watches) = &self.pid_watches {
            watches.stop(id);
        }
    }

    fn on_file(&self, asker: StateId, call: FileCall, done: FileDone) -> Box<dyn Any + Send> {
        let Some(shared) = self.shared.upgrade() else {
            done(Err(IoFailure::new("fs_unavailable")));
            return Box::new(());
        };
        let run = Run::of_state(asker);
        Box::new(match call {
            FileCall::Read { file, max_bytes } => {
                let done = move |read: Result<_, _>| done(read.map(FileAnswer::Read));
                shared.work.read(&run, &file, max_bytes, Box::new(done))
            }
            FileCall::Write { file, content, options } => {
                let bytes = content.len();
                let done =
                    move |wrote: Result<(), _>| done(wrote.map(|()| FileAnswer::Written(bytes)));
                shared.work.write(&run, &file, content, options, Box::new(done))
            }
            FileCall::Stat { file } => {
                let done = move |stat: Result<_, _>| done(stat.map(FileAnswer::Stat));
                shared.work.stat(&run, &file, Box::new(done))
            }
        })
    }

    fn copy_files(
        &self,
        asker: StateId,
        files: Vec<FileRef>,
        directory: FileRef,
        done: CopyDone,
    ) -> Box<dyn Any + Send> {
        let Some(shared) = self.shared.upgrade() else {
            let failure = Some(IoFailure::new("fs_unavailable"));
            done(FilesCopied { files: Vec::new(), failure });
            return Box::new(());
        };
        Box::new(shared.work.copy(&Run::of_state(asker), files, directory, done))
    }

    fn open_list(
        &self,
        asker: StateId,
        file: &FileRef,
        of: FileList,
        wake: Wake,
    ) -> Result<Arc<dyn ListSource>, IoFailure> {
        let shared = self.shared.upgrade().ok_or_else(|| IoFailure::new("fs_unavailable"))?;
        shared.work.open_list(&Run::of_state(asker), file, of, wake)
    }

    fn beside(&self, work: Box<dyn FnOnce() + Send>) {
        // The work stays here when no thread starts, and then holds up the state that asked.
        let work = Arc::new(Mutex::new(Some(work)));
        let do_it = {
            let work = Arc::clone(&work);
            move || {
                let work = poison::lock(&work, "plugin.beside").take();
                if let Some(work) = work {
                    work();
                }
            }
        };
        let thread = std::thread::Builder::new().name("plugin-beside".into());
        if thread.spawn(do_it.clone()).is_err() {
            aside(do_it);
        }
    }

    fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, IoFailure> {
        aside(|| super::files::read(path, &self.machine.home, max_bytes))
    }

    fn write_file(&self, path: &str, content: &[u8], options: WriteFile) -> Result<(), IoFailure> {
        aside(|| super::files::write(path, &self.machine.home, content, options, &|| true))
    }

    fn stat_file(&self, path: &str) -> Result<Option<FileStat>, IoFailure> {
        aside(|| super::files::stat(path, &self.machine.home))
    }

    fn world(&self) -> Arc<World> {
        let Some(shared) = self.shared.upgrade() else { return Arc::default() };
        self.copy.world(&shared, &self.machine)
    }

    fn time_holdings(&self, holdings: &mut [Holding]) {
        if let Some(shared) = self.shared.upgrade() {
            crate::messages::time_holdings(&shared, holdings);
        }
    }

    fn linked_pane_settings(&self, placement: &PanePlacement) -> Option<BTreeMap<String, JsonMap>> {
        self.shared.upgrade()?.lock().linked_pane_settings(placement)
    }

    fn call(&self, plugin: &PluginIdentity, operation: &str, intent: Intent) -> Called {
        self.verbs.call(plugin, operation, intent)
    }

    fn is_opening(&self, pane: &str) -> bool {
        // The session has the pane before the call that makes it ends, so asking in this order
        // misses it at no moment.
        self.verbs.is_opening(pane)
            || self.shared.upgrade().is_some_and(|shared| shared.lock().runs(pane))
    }

    fn cancel(&self, plugin: &PluginIdentity, operation: &str) {
        self.verbs.cancel(plugin, operation);
    }

    fn read(&self, plugin: &PluginIdentity, operation: &str) -> Option<Bound> {
        self.verbs.read(plugin, operation)
    }

    fn forget(&self, plugin: &PluginIdentity, operation: &str) {
        self.verbs.forget(plugin, operation);
    }

    fn read_pane(
        &self,
        asked: &zeno_api::ReadPane,
    ) -> Result<zeno_lua::host::PaneRead, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::pane_text::read(&shared, asked))
    }

    fn describe_pane(&self, pane: &str) -> Result<serde_json::Value, zeno_verbs::Reason> {
        let asked = zeno_api::DescribePane { pane: pane.to_string(), r#type: None };
        match self.read_pane_type(&Asked::Describe(asked))? {
            Detail::PaneDescription(described) => {
                Ok(zeno_api::json::message_json("zeno.api.PaneDescription", &described))
            }
            _ => Err(zeno_verbs::Reason::Cannot),
        }
    }

    fn clusters(&self) -> zeno_rows::Clusters {
        zeno_vt::clusters
    }

    fn pause_panes(&self, panes: &[String]) {
        if panes.is_empty() {
            return;
        }
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().pause_types_of(panes);
        }
    }

    fn call_latest(&self, call: zeno_lua::host::LatestCall) -> Result<(), zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        let zeno_lua::host::LatestCall { pane, method, args, caller, through } = call;
        let call = crate::pane_view::Call { method, args, caller, through };
        crate::verbs::calling::latest(&shared, &pane, call)
    }

    fn pane_fields(
        &self,
        pane: &str,
        field: Option<&str>,
    ) -> Result<serde_json::Value, zeno_verbs::Reason> {
        let field = field.map(str::to_string);
        let asked = zeno_api::GetPaneFields { pane: pane.to_string(), field };
        match self.read_pane_type(&Asked::Get(asked))? {
            Detail::PaneFields(held) => {
                Ok(zeno_api::json::message_json("zeno.api.PaneFields", &held))
            }
            _ => Err(zeno_verbs::Reason::Cannot),
        }
    }

    fn pane_items(
        &self,
        asked: zeno_api::ListPaneItems,
    ) -> Result<serde_json::Value, zeno_verbs::Reason> {
        match self.read_pane_type(&Asked::Items(asked))? {
            Detail::PaneItems(page) => {
                Ok(zeno_api::json::message_json("zeno.api.PaneItems", &page))
            }
            _ => Err(zeno_verbs::Reason::Cannot),
        }
    }

    fn history(
        &self,
        asked: &zeno_lua::host::HistoryAsked,
    ) -> Result<zeno_api::Page, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::group_log::read(&shared, asked))
    }

    fn forwards(
        &self,
        machine: Option<&str>,
    ) -> Result<Vec<zeno_api::Forward>, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::forward::list(&shared, machine))
    }

    fn read_canvas(&self, pane: &str) -> Result<zeno_lua::host::CanvasRead, zeno_verbs::Reason> {
        match self.shared.upgrade() {
            Some(shared) => aside(|| crate::verbs::canvas::read(&shared, pane)),
            None => Err(zeno_verbs::Reason::Cannot),
        }
    }

    fn screenshot_canvas(
        &self,
        pane: &str,
        full_page: bool,
    ) -> Result<zeno_lua::host::CanvasScreenshot, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::canvas::screenshot(&shared, pane, full_page)).map_err(
            |(reason, why)| {
                log::info(
                    "plugin.canvas_screenshot_refused",
                    fields! { "pane" => pane, "reason" => reason.as_str(), "why" => why },
                );
                reason
            },
        )
    }

    fn scroll_canvas(
        &self,
        pane: &str,
        to: &str,
        by_pages: Option<f64>,
    ) -> Result<zeno_lua::host::CanvasScrolled, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::canvas::scroll(&shared, pane, to, by_pages)).map_err(
            |(reason, why)| {
                log::info(
                    "plugin.canvas_scroll_refused",
                    fields! { "pane" => pane, "reason" => reason.as_str(), "why" => why },
                );
                reason
            },
        )
    }

    fn screenshot_window(
        &self,
        window: &str,
    ) -> Result<zeno_lua::host::WindowScreenshot, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::workspace::window::screenshot(&shared, window)).map_err(
            |(reason, why)| {
                log::info(
                    "plugin.window_screenshot_refused",
                    fields! { "window" => window, "reason" => reason.as_str(), "why" => why },
                );
                reason
            },
        )
    }

    fn navigate_canvas(
        &self,
        pane: &str,
        step: zeno_lua::host::CanvasMove,
    ) -> Result<(), zeno_verbs::Reason> {
        use zeno_daemon_proto::CanvasMove;
        use zeno_lua::host::CanvasMove as Step;

        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        let r#move = match step {
            Step::Reload => CanvasMove::Reload,
            Step::Back => CanvasMove::Back,
            Step::Forward => CanvasMove::Forward,
        };
        let asked = zeno_daemon_proto::NavigateCanvas {
            asked: 0,
            pane: pane.to_string(),
            r#move: r#move.into(),
        };
        aside(|| crate::verbs::canvas::navigate(&shared, asked)).map_err(|(reason, why)| {
            log::info(
                "plugin.canvas_navigation_refused",
                fields! { "pane" => pane, "reason" => reason.as_str(), "why" => why },
            );
            reason
        })
    }

    fn open_url(&self, plugin: &PluginIdentity, url: &str) -> Result<(), zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        let name = plugin.name.as_str();
        aside(|| crate::verbs::open_url::open(&shared, url, name)).map_err(|(reason, why)| {
            log::info(
                "plugin.open_url_refused",
                fields! { "plugin" => name, "reason" => reason.as_str(), "why" => why },
            );
            reason
        })
    }

    fn emit_canvas(
        &self,
        pane: &str,
        name: String,
        data_json: String,
    ) -> Result<(), zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        crate::verbs::canvas::emit(
            &shared,
            zeno_daemon_proto::EmitCanvas { pane: pane.to_string(), name, data_json },
        )
    }

    fn ask_in_pane(&self, pane: &str, prompt: Prompt, answered: PaneAnswered) {
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().ask_in_pane(pane, prompt, answered);
        }
    }

    fn withdraw_question(&self, id: u64) {
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().withdraw_question(id);
        }
    }

    fn adopt(&self, heir: &PluginIdentity) {
        self.verbs.adopt(heir);
    }

    fn banner_answers(&self, plugin: &PluginIdentity) -> Vec<zeno_lua::host::BannerAnswer> {
        let Some(shared) = self.shared.upgrade() else { return Vec::new() };
        let answers = shared.messages().banner_answers(plugin.name.as_str());
        let answers = answers.into_iter().filter_map(banner_answer);
        answers.filter(|(raised_by, _)| raised_by.is_for(plugin)).map(|(_, told)| told).collect()
    }

    fn ask_linked_banner_answers(&self) {
        if let Some(shared) = self.shared.upgrade() {
            crate::messages::ask_banner_answers(&shared);
        }
    }

    fn publish(
        &self,
        plugin: &PluginId,
        publication: Publication,
        cause: Option<&Cause>,
    ) -> Result<(), Refused> {
        let session = || self.shared.upgrade().ok_or_else(|| Refused::because("unavailable"));
        match publication {
            Publication::Decoration { pane, key, decoration } => {
                let shared = session()?;
                let cause = cause.cloned();
                shared.lock().set_plugin_decoration(plugin, &pane, key, decoration, cause)
            }
            Publication::Tag { pane, name, on } => {
                let shared = session()?;
                shared.lock().set_plugin_tag(plugin, &pane, name, on, cause.cloned())
            }
            publication => self.publish_record_or_event(plugin, publication, false, cause),
        }
    }

    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish_record_or_event(plugin, record, true, None)
    }

    fn process_events(&self, id: ProcessId) -> Vec<ProcessEvent> {
        self.spawns.take(id)
    }

    fn remove_plugin_records(&self, plugin: &PluginId) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.remove_plugin_records(plugin, self.clock.now_ms());
            shared.lock().remove_plugin_marks(plugin.as_str());
        }
    }

    fn set_plugin_order(&self, plugins: &[PluginId]) {
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().set_plugin_order(plugins.iter().map(ToString::to_string).collect());
        }
    }

    fn pane_records(&self, plugin: &PluginId, pane: &str, state: RecordPane) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.plugin_pane_records(plugin, pane, state, self.clock.now_ms());
        }
    }

    fn reconcile_records(&self, world: &World) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.reconcile_plugin_records(world, self.clock.now_ms());
        }
    }
}

/// An answer to a banner as the plugin that raised it hears it, and that plugin.
pub(crate) fn banner_answer(
    answer: zeno_msg::BannerAnswer,
) -> Option<(PluginIdentity, zeno_lua::host::BannerAnswer)> {
    let name = PluginId::new(&answer.raised.plugin).ok()?;
    let plugin = PluginIdentity { name, source: answer.raised.source };
    let told = zeno_lua::host::BannerAnswer {
        operation: answer.raised.operation,
        pane: answer.raised.pane,
        data: serde_json::from_str(&answer.raised.data_json).unwrap_or_default(),
        group: answer.group,
        question: answer.question,
        entry: answer.entry,
        answer: answer.answer,
        reply: answer.reply,
    };
    Some((plugin, told))
}

impl DaemonHost {
    fn read_pane_type(&self, asked: &Asked) -> Result<Detail, zeno_verbs::Reason> {
        let shared = self.shared.upgrade().ok_or(zeno_verbs::Reason::Cannot)?;
        aside(|| crate::verbs::pane_type::read(&shared, asked)).map_err(|(reason, why)| {
            log::info(
                "plugin.pane_type_not_read",
                fields! { "reason" => reason.as_str(), "why" => why },
            );
            reason
        })
    }

    fn publish_record_or_event(
        &self,
        plugin: &PluginId,
        publication: Publication,
        restore: bool,
        cause: Option<&Cause>,
    ) -> Result<(), Refused> {
        let shared = self.shared.upgrade().ok_or_else(|| Refused::because("unavailable"))?;
        let visible = match &publication {
            Publication::Record { pane: Some(pane), value: Some(_), durable, .. } => {
                let session = shared.lock();
                if session.runs(pane) {
                    true
                } else if *durable
                    && (session.reopen_until(pane).is_some() || (restore && session.restoring()))
                {
                    false
                } else if restore {
                    return Ok(());
                } else {
                    return Err(Refused::because("no_pane"));
                }
            }
            _ => true,
        };
        shared.api.plugin_publication(
            plugin,
            publication,
            self.clock.as_ref(),
            restore,
            visible,
            cause,
        )
    }
}

fn overlay_stopped() -> zeno_core::overlay::Rejection {
    zeno_core::overlay::Rejection::new(
        zeno_core::overlay::RejectionCode::Stale,
        "the daemon is unavailable",
    )
}
