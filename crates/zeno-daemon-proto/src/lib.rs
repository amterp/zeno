//! Zeno's protocol for zeno-daemon, shared by the daemon and every client of it.
//!
//! The daemon and the app are separately built programs that routinely differ in version, since
//! an app adopts whichever daemon is running (MIP-3, section 9; Fencil:
//! daemon-protocol-and-versioning). So this crate holds what the
//! two must agree on and nothing else: the generated messages (`proto/zeno_daemon.proto`,
//! whose header is the protocol's documentation), the version rule, where an install's daemon
//! listens, how long a daemon just started is given, the handshake that opens every connection,
//! how the messaging commands are spelled and what a read of messages prints, how a pane is asked for when no window places it, how
//! a pane's newest rows are read through pages, what state a pane's record shows its agent in,
//! how compaction thresholds are written in a message,
//! and how many closed panes a daemon remembers.

pub mod canvas;
pub mod compaction;
pub mod connection;
mod file_ref;
pub mod floating;
pub mod install;
pub mod launch;
pub mod making;
pub mod messaging;
pub mod overlay;
mod pane_state;
pub mod pane_text;
mod plugin_action;
pub mod reading;
pub mod since;
pub mod version;

pub use pane_state::{COMMAND_STATUS_ID, PaneState};
use zeno_core::pane_type::Content;

/// The most closed panes a daemon remembers for a reopen. A close past it forgets the oldest and
/// sends no event for it, so a client keeping the list keeps no more than this either.
pub const CLOSED_PANES_KEPT: usize = 64;

/// The reason of an ALREADY_SO answer to a cancel whose operation's work was typed before the
/// cancel came, which tells it from a cancel that found nothing ever queued.
pub const CANCEL_ALREADY_TYPED: &str = "already_typed";

/// A control refusal carrying an action result that could not be learned.
pub const PLUGIN_ACTION_UNKNOWN: &str = "plugin action outcome unknown: ";

/// The exit of a `RunLua` outcome whose chunk was ended for outlasting its timeout.
pub const LUA_TIMED_OUT_EXIT: i32 = 5;

/// How long a `RunLua` chunk may take when its request names no time, and the most it may name.
pub const LUA_TIMEOUT_DEFAULT_MS: u64 = 30_000;
pub const LUA_TIMEOUT_MOST_MS: u64 = 300_000;

/// A slow plugin run can wait up to five minutes for a subprocess.
pub const PLUGIN_RUN_PATIENCE: std::time::Duration = std::time::Duration::from_secs(340);

/// How long a link rule's function may take to load its card, waits included.
pub const LINK_PREVIEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// How long a search of a pane's list may take (`FindInList`).
pub const LIST_FIND_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);

include!(concat!(env!("OUT_DIR"), "/zeno.daemon.rs"));

macro_rules! redact_resume_debug {
    ($($record:path),+ $(,)?) => {
        $(impl std::fmt::Debug for $record {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(concat!(stringify!($record), "(..)"))
            }
        })+
    };
}

redact_resume_debug!(
    handoff::ProgramResume,
    handoff::program_resume::Framing,
    handoff::program_resume::Held,
    handoff::program_resume::Live,
    handoff::program_resume::Record,
    handoff::program_resume::Seen,
);

impl Pane {
    /// The compaction or follow-up a window describes on the pane's row.
    pub fn queued_compaction(&self) -> zeno_core::mirror::PendingCompaction {
        use zeno_core::mirror::PendingCompaction;
        if self.pending.contains(&i32::from(PanePending::Compaction)) {
            PendingCompaction::Queued
        } else if self.pending.contains(&i32::from(PanePending::FollowUp)) {
            PendingCompaction::FollowUp
        } else {
            PendingCompaction::Nothing
        }
    }

    pub fn episodes(&self) -> zeno_core::mirror::backend::PaneEpisodes {
        use zeno_core::mirror::backend;
        backend::PaneEpisodes {
            turn: self.turn.map(|turn| backend::PaneTurn {
                number: turn.number,
                since_ms: turn.since_ms,
                by: turn.by,
            }),
            work: self.work.map(|work| backend::PaneWork {
                number: work.number,
                since_ms: work.since_ms,
                reported: work.reported,
            }),
            rest: self
                .rest
                .map(|rest| backend::PaneEpisode { number: rest.number, since_ms: rest.since_ms }),
            block: self.block.map(|block| backend::PaneEpisode {
                number: block.number,
                since_ms: block.since_ms,
            }),
            wait: self.wait.as_ref().map(|wait| backend::PaneWait {
                number: wait.number,
                since_ms: wait.since_ms,
                reason: wait.reason.clone(),
                source: wait.source,
                ends_on: wait.ends_on,
                limit_ms: wait.limit_ms,
                ran_out: wait.ran_out,
                deadline_ms: wait.deadline_ms,
            }),
            orphan: self.orphan.as_ref().map(|orphan| backend::PaneOrphan {
                number: orphan.number,
                since_ms: orphan.since_ms,
                parent: orphan.parent.clone(),
                parent_label: orphan.parent_label.clone(),
                parent_closing: orphan.parent_closing,
                kept: orphan.kept,
            }),
            crash: self.crash.as_ref().map(|crash| backend::PaneCrash {
                number: crash.number,
                since_ms: crash.since_ms,
                exit_status: crash.exit_status,
                signal: crash.signal.clone(),
                report_path: crash.report_path.clone(),
                report_pending: crash.report_pending,
                harness: crash.harness.clone(),
                resumes: crash.resumes,
            }),
            can: self.can.map(|can| backend::PaneCan {
                compact: can.compact,
                compact_focus: can.compact_focus,
                clear: can.clear,
                r#type: can.r#type,
            }),
            in_reach: self.in_reach,
            compacting_itself: self.compacting_itself,
            closes_after_turn: self.closes_after_turn,
            pending: self.pending.clone(),
            reopened_after: self.reopened_after,
        }
    }

    /// What the pane holds. None for something this build does not know.
    pub fn content(&self) -> Option<Content> {
        Some(match self.kind.as_ref()? {
            pane::Kind::Terminal(_) => Content::Shell,
            pane::Kind::Rows(_) => Content::Rows,
            pane::Kind::Canvas(_) => Content::Web,
            pane::Kind::Conversation(_) => Content::Conversation,
        })
    }

    /// Gives a record from a daemon before types the built-in type of what it holds.
    pub fn fill_type(&mut self) {
        if self.r#type.is_none() {
            self.r#type = self.content().and_then(PaneType::builtin);
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.kind, Some(pane::Kind::Terminal(_)))
    }

    pub fn canvas(&self) -> Option<&Canvas> {
        match &self.kind {
            Some(pane::Kind::Canvas(canvas)) => Some(canvas),
            _ => None,
        }
    }

    pub fn conversation(&self) -> Option<&ConversationTarget> {
        match &self.kind {
            Some(pane::Kind::Conversation(conversation)) => Some(conversation),
            _ => None,
        }
    }

    /// What the pane is called: its given name or its callsign. Use the same address whenever
    /// a pane can be named either way.
    pub fn name_or_callsign(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .or_else(|| self.callsign.as_deref().filter(|word| !word.is_empty()))
    }
}

impl PaneType {
    /// The source of a type Zeno ships, itself or in a plugin.
    pub const BUILTIN: &str = zeno_core::pane_type::PaneType::BUILTIN;

    /// The type Zeno ships for a content, which for rows is none.
    pub fn builtin(content: Content) -> Option<PaneType> {
        let zeno_core::pane_type::PaneType { name, source } = content.builtin_type()?;
        Some(PaneType { name, source })
    }

    /// Whether the type is Zeno's own code, and no plugin's.
    pub fn is_native(&self) -> bool {
        zeno_core::pane_type::PaneType::is_native(&self.name)
    }
}

/// What a request asks, as `pane.read` or `session.subscribe`: the name a log gives it on both
/// sides of the socket, so a line in the app and a line in the daemon about one request read
/// alike. Nothing of what the request carries, which can be what somebody typed.
pub fn service_name(service: &request::Service) -> &'static str {
    use request::Service;
    match service {
        Service::Session(asked) => session_service_name(asked.request.as_ref()),
        Service::Tab(asked) => match &asked.request {
            Some(tab_request::Request::Close(_)) => "tab.close",
            Some(tab_request::Request::Rename(_)) => "tab.rename",
            Some(tab_request::Request::SetColor(_)) => "tab.set_color",
            Some(tab_request::Request::SetSplitRatio(_)) => "tab.set_split_ratio",
            Some(tab_request::Request::SetHidden(_)) => "tab.set_hidden",
            Some(tab_request::Request::SetTree(_)) => "tab.set_tree",
            None => "tab",
        },
        Service::Pane(asked) => pane_service_name(asked.request.as_ref()),
        Service::Msg(asked) => msg_service_name(asked.request.as_ref()),
        Service::Overlay(asked) => match &asked.request {
            Some(overlay_request::Request::Put(_)) => "overlay.put",
            Some(overlay_request::Request::Remove(_)) => "overlay.remove",
            Some(overlay_request::Request::Respond(_)) => "overlay.respond",
            Some(overlay_request::Request::Follow(_)) => "overlay.follow",
            Some(overlay_request::Request::Report(_)) => "overlay.report",
            Some(overlay_request::Request::Ack(_)) => "overlay.ack",
            None => "overlay",
        },
    }
}

fn session_service_name(request: Option<&session_request::Request>) -> &'static str {
    match request {
        Some(session_request::Request::Snapshot(_)) => "session.snapshot",
        Some(session_request::Request::Subscribe(_)) => "session.subscribe",
        Some(session_request::Request::SetShell(_)) => "session.set_shell",
        Some(session_request::Request::SetScrollback(_)) => "session.set_scrollback",
        Some(session_request::Request::SetPalette(_)) => "session.set_palette",
        Some(session_request::Request::SendManifests(_)) => "session.send_manifests",
        Some(session_request::Request::Stop(_)) => "session.stop",
        Some(session_request::Request::SetClipboardWrite(_)) => "session.set_clipboard_write",
        Some(session_request::Request::SetCursor(_)) => "session.set_cursor",
        Some(session_request::Request::FollowLog(_)) => "session.follow_log",
        Some(session_request::Request::Replace(_)) => "session.replace",
        Some(session_request::Request::SetScrollMultiplier(_)) => "session.set_scroll_multiplier",
        Some(session_request::Request::ReadGrids(_)) => "session.read_grids",
        Some(session_request::Request::SetNameSessions(_)) => "session.set_name_sessions",
        Some(session_request::Request::SetHumanName(_)) => "session.set_human_name",
        Some(session_request::Request::SetResumeAgents(_)) => "session.set_resume_agents",
        Some(session_request::Request::ReportPresence(_)) => "session.report_presence",
        Some(session_request::Request::PanesOnScreen(_)) => "session.panes_on_screen",
        Some(session_request::Request::TypeOpensOn(_)) => "session.type_opens_on",
        Some(session_request::Request::Shown(_)) => "session.shown",
        Some(session_request::Request::EnsureQuickTerminal(_)) => "session.ensure_quick_terminal",
        Some(session_request::Request::WindowFloat(_)) => "session.window_float",
        Some(session_request::Request::SetReopenClosed(_)) => "session.set_reopen_closed",
        Some(session_request::Request::SetPersistScrollback(_)) => "session.set_persist_scrollback",
        Some(session_request::Request::SetTelemetry(_)) => "session.set_telemetry",
        Some(session_request::Request::SetOpenUrls(_)) => "session.set_open_urls",
        Some(session_request::Request::SetCallsignPool(_)) => "session.set_callsign_pool",
        Some(session_request::Request::PullTelemetry(_)) => "session.pull_telemetry",
        Some(session_request::Request::PostFromCanvas(_)) => "session.post_from_canvas",
        Some(session_request::Request::ReopenAt(_)) => "session.reopen_at",
        Some(session_request::Request::ReportCanvasScriptErrors(_)) => {
            "session.report_canvas_script_errors"
        }
        Some(session_request::Request::SetCallsignsElsewhere(_)) => {
            "session.set_callsigns_elsewhere"
        }
        Some(session_request::Request::SetMachineLinks(_)) => "session.set_machine_links",
        Some(session_request::Request::GetMachineLink(_)) => "session.get_machine_link",
        Some(session_request::Request::ListMachineLinks(_)) => "session.list_machine_links",
        Some(session_request::Request::ReconnectMachineLink(_)) => "session.reconnect_machine_link",
        Some(session_request::Request::StopLinkedDaemon(_)) => "session.stop_linked_daemon",
        Some(session_request::Request::ReadHarnesses(_)) => "session.read_harnesses",
        Some(session_request::Request::ListPlugins(_)) => "session.list_plugins",
        Some(session_request::Request::ListPluginActions(_)) => "session.list_plugin_actions",
        Some(session_request::Request::RunPluginAction(_)) => "session.run_plugin_action",
        Some(session_request::Request::AnswerPluginPrompt(_)) => "session.answer_plugin_prompt",
        Some(session_request::Request::ListPluginCommands(_)) => "session.list_plugin_commands",
        Some(session_request::Request::RunPluginCommand(_)) => "session.run_plugin_command",
        Some(session_request::Request::ReadPluginLog(_)) => "session.read_plugin_log",
        Some(session_request::Request::Schedule(asked)) => {
            schedule_service_name(asked.ask.as_ref())
        }
        Some(session_request::Request::PluginStatus(_)) => "session.plugin_status",
        Some(session_request::Request::ShowPlugin(_)) => "session.show_plugin",
        Some(session_request::Request::DisablePlugin(_)) => "session.disable_plugin",
        Some(session_request::Request::EnablePlugin(_)) => "session.enable_plugin",
        Some(session_request::Request::ForgetPlugin(_)) => "session.forget_plugin",
        Some(session_request::Request::SetPlugins(_)) => "session.set_plugins",
        Some(session_request::Request::RunLua(_)) => "session.run_lua",
        Some(session_request::Request::WatchLua(_)) => "session.watch_lua",
        Some(session_request::Request::StopPlugin(_)) => "session.stop_plugin",
        Some(session_request::Request::LoadLinkPreview(_)) => "session.load_link_preview",
        Some(session_request::Request::SetConfigSchedules(_)) => "session.set_config_schedules",
        Some(session_request::Request::Forward(_)) => "session.forward",
        Some(session_request::Request::ForwardLease(_)) => "session.forward_lease",
        Some(session_request::Request::RunCopy(_)) => "session.run_copy",
        Some(session_request::Request::CancelCopy(_)) => "session.cancel_copy",
        Some(session_request::Request::CoreActionRan(_)) => "session.core_action_ran",
        Some(session_request::Request::CanvasScreenshotTaken(_)) => {
            "session.canvas_screenshot_taken"
        }
        Some(session_request::Request::WindowAnswered(_)) => "session.window_answered",
        Some(session_request::Request::WindowScreenshotTaken(_)) => {
            "session.window_screenshot_taken"
        }
        Some(session_request::Request::CanvasScrolled(_)) => "session.canvas_scrolled",
        Some(session_request::Request::PaneQuestionTaken(_)) => "session.pane_question_taken",
        Some(session_request::Request::Workspace(asked)) => {
            workspace_service_name(asked.ask.as_ref())
        }
        None => "session",
    }
}

fn msg_service_name(request: Option<&msg_request::Request>) -> &'static str {
    match request {
        Some(msg_request::Request::Join(_)) => "msg.join",
        Some(msg_request::Request::Leave(_)) => "msg.leave",
        Some(msg_request::Request::Who(_)) => "msg.who",
        Some(msg_request::Request::Post(_)) => "msg.post",
        Some(msg_request::Request::Read(_)) => "msg.read",
        Some(msg_request::Request::Log(_)) => "msg.log",
        Some(msg_request::Request::Wait(_)) => "msg.wait",
        Some(msg_request::Request::Groups(_)) => "msg.groups",
        Some(msg_request::Request::GroupNew(_)) => "msg.group_new",
        Some(msg_request::Request::GroupSet(_)) => "msg.group_set",
        Some(msg_request::Request::GroupMembers(_)) => "msg.group_members",
        Some(msg_request::Request::Pause(_)) => "msg.pause",
        Some(msg_request::Request::Resume(_)) => "msg.resume",
        Some(msg_request::Request::Peer(_)) => "msg.peer",
        Some(msg_request::Request::GroupDelete(_)) => "msg.group_delete",
        Some(msg_request::Request::Ack(_)) => "msg.ack",
        None => "msg",
    }
}

fn schedule_service_name(ask: Option<&schedule_request::Ask>) -> &'static str {
    match ask {
        Some(schedule_request::Ask::Add(_)) => "session.schedule.add",
        Some(schedule_request::Ask::List(_)) => "session.schedule.list",
        Some(schedule_request::Ask::Show(_)) => "session.schedule.show",
        Some(schedule_request::Ask::Cancel(_)) => "session.schedule.cancel",
        Some(schedule_request::Ask::Run(_)) => "session.schedule.run",
        None => "session.schedule",
    }
}

fn workspace_service_name(ask: Option<&workspace_request::Ask>) -> &'static str {
    match ask {
        Some(workspace_request::Ask::Get(_)) => "session.workspace.get",
        Some(workspace_request::Ask::PutWindow(_)) => "session.workspace.put_window",
        Some(workspace_request::Ask::RemoveWindow(_)) => "session.workspace.remove_window",
        Some(workspace_request::Ask::MoveTab(_)) => "session.workspace.move_tab",
        Some(workspace_request::Ask::FocusWindow(_)) => "session.workspace.focus_window",
        Some(workspace_request::Ask::PutShared(_)) => "session.workspace.put_shared",
        Some(workspace_request::Ask::ClaimUnheld(_)) => "session.workspace.claim_unheld",
        Some(workspace_request::Ask::ReportDisplays(_)) => "session.workspace.report_displays",
        Some(workspace_request::Ask::ShowTab(_)) => "session.workspace.show_tab",
        Some(workspace_request::Ask::PutTab(_)) => "session.workspace.put_tab",
        Some(workspace_request::Ask::DropTabs(_)) => "session.workspace.drop_tabs",
        Some(workspace_request::Ask::SetFrame(_)) => "session.workspace.set_frame",
        Some(workspace_request::Ask::SetPresentation(_)) => "session.workspace.set_presentation",
        Some(workspace_request::Ask::SetOpen(_)) => "session.workspace.set_open",
        Some(workspace_request::Ask::PutFloat(_)) => "session.workspace.put_float",
        Some(workspace_request::Ask::SetFloat(_)) => "session.workspace.set_float",
        Some(workspace_request::Ask::DropFloat(_)) => "session.workspace.drop_float",
        Some(workspace_request::Ask::SetFocusedFloat(_)) => "session.workspace.set_focused_float",
        None => "session.workspace",
    }
}

fn pane_service_name(request: Option<&pane_request::Request>) -> &'static str {
    match request {
        Some(pane_request::Request::SetFloating(_)) => "pane.set_floating",
        Some(pane_request::Request::Create(_)) => "pane.create",
        Some(pane_request::Request::Close(_)) => "pane.close",
        Some(pane_request::Request::Resize(_)) => "pane.resize",
        Some(pane_request::Request::Zoom(_)) => "pane.zoom",
        Some(pane_request::Request::Swap(_)) => "pane.swap",
        Some(pane_request::Request::Move(_)) => "pane.move",
        Some(pane_request::Request::Rename(_)) => "pane.rename",
        Some(pane_request::Request::SetColor(_)) => "pane.set_color",
        Some(pane_request::Request::Read(_)) => "pane.read",
        Some(pane_request::Request::Find(_)) => "pane.find",
        Some(pane_request::Request::Report(_)) => "pane.report",
        Some(pane_request::Request::Seen(_)) => "pane.seen",
        Some(pane_request::Request::Compact(_)) => "pane.compact",
        Some(pane_request::Request::Quiet(_)) => "pane.quiet",
        Some(pane_request::Request::ParentClosed(_)) => "pane.parent_closed",
        Some(pane_request::Request::Restart(_)) => "pane.restart",
        Some(pane_request::Request::RestartType(_)) => "pane.restart_type",
        Some(pane_request::Request::FindInList(_)) => "pane.find_in_list",
        Some(pane_request::Request::FileAt(_)) => "pane.file_at",
        Some(pane_request::Request::DropFiles(_)) => "pane.drop_files",
        Some(pane_request::Request::StoreImage(_)) => "pane.store_image",
        Some(pane_request::Request::Reopen(_)) => "pane.reopen",
        Some(pane_request::Request::Send(_)) => "pane.send",
        Some(pane_request::Request::Clear(_)) => "pane.clear",
        Some(pane_request::Request::Unseen(_)) => "pane.unseen",
        Some(pane_request::Request::CreateCanvas(_)) => "pane.create_canvas",
        Some(pane_request::Request::CreateConversation(_)) => "pane.create_conversation",
        Some(pane_request::Request::WriteCanvas(_)) => "pane.write_canvas",
        Some(pane_request::Request::ReadCanvas(_)) => "pane.read_canvas",
        Some(pane_request::Request::EmitCanvas(_)) => "pane.emit_canvas",
        Some(pane_request::Request::Delegate(_)) => "pane.delegate",
        Some(pane_request::Request::RevokeDelegation(_)) => "pane.revoke_delegation",
        Some(pane_request::Request::Capture(_)) => "pane.capture",
        Some(pane_request::Request::ListenPorts(_)) => "pane.listen_ports",
        Some(pane_request::Request::SetPluginSettings(_)) => "pane.set_plugin_settings",
        Some(pane_request::Request::Adopt(_)) => "pane.adopt",
        None => "pane",
    }
}
