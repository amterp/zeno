//! Zeno's vocabulary, on its own, so that both ends of it can be built separately.
//!
//! The schema was generated inside `zeno-seam` until the CLI existed, which was fine while
//! the only caller was in the same process. It is not fine now: the seam links `zeno-vt`,
//! which links libghostty-vt as a dylib, so a client that reached the schema through the seam
//! would be a binary that will not start on a machine without that library - and the CLI is
//! the one part of Zeno somebody copies onto a server.
//!
//! So this crate holds the generated types and nothing else that could drag a dependency in.
//! It is what the app and the CLI agree on, which is exactly the set of things two separately
//! built programs must not disagree about: the messages, and the framing that carries them.
//!
//! Deliberately not here: the names of the variables a pane is handed. Those are set by
//! `zeno-daemon-client`, which does not link this crate, and
//! `crates/zeno-cli/src/environment.rs` carries the CLI's own spelling and a test that the
//! two still agree.

#![allow(clippy::struct_excessive_bools)]

pub mod frame;

include!(concat!(env!("OUT_DIR"), "/zeno.rs"));

impl RosterPane {
    pub fn canvas(&self) -> Option<&CanvasInfo> {
        match &self.kind {
            Some(roster_pane::Kind::Canvas(canvas)) => Some(canvas),
            _ => None,
        }
    }

    pub fn conversation(&self) -> Option<&ConversationTarget> {
        match &self.kind {
            Some(roster_pane::Kind::Conversation(target)) => Some(target),
            _ => None,
        }
    }
}

impl PaneStateSource {
    pub fn from_detector(source: &str) -> Self {
        match source {
            "hook" => Self::Hook,
            "screen" => Self::Screen,
            "process" => Self::Process,
            "osc7501" => Self::Osc7501,
            "link" => Self::Link,
            _ => Self::Unspecified,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Screen => "screen",
            Self::Process => "process",
            Self::Osc7501 => "osc7501",
            Self::Link => "link",
            Self::Unspecified => "",
        }
    }
}

impl program_status::State {
    pub fn from_label(label: &str) -> Self {
        match label {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "done" => Self::Done,
            "blocked" => Self::Blocked,
            "error" => Self::Error,
            _ => Self::Unspecified,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Unspecified => "",
        }
    }
}

impl program_status::Kind {
    pub fn from_label(label: &str) -> Self {
        match label {
            "permission" => Self::Permission,
            "question" => Self::Question,
            "auth" => Self::Auth,
            _ => Self::Unspecified,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
            Self::Unspecified => "",
        }
    }
}

/// Whether a request only asks a question.
///
/// Here rather than beside either reader, because two things decide on it and they are separate
/// programs. The window uses it to leave an armed numbered chord alone: a question does not spend
/// what the first press armed, and anything that changes something does. The CLI uses it to decide
/// whether a command may be asked of every window at once: naming no window is a real problem for
/// a write and no problem at all for a read. Two copies of the list would be two chances for
/// "this only reads" to mean two things.
///
/// Deliberately a short allowlist with everything else falling through, so a request added later
/// defaults to being a change - which is the safe direction on both sides: an over-eager disarm
/// costs a chord and a stuck one is a window whose numbers lie, and a write sent to every window
/// is a pane made in one nobody meant.
///
/// Two entries are here for a reason neither reader would guess: the shell logs through the core,
/// and says there which action was picked, so either counting as a change would disarm a numbered
/// chord nobody had finished with.
pub fn only_reads(payload: &request::Payload) -> bool {
    matches!(
        payload,
        request::Payload::LogRecord(_)
            | request::Payload::ActionUsed(_)
            | request::Payload::PaneCompaction(_)
            | request::Payload::ReadBindings(_)
            | request::Payload::ReadKeypadEnter(_)
            | request::Payload::ReadWindow(_)
            | request::Payload::ReadAppearance(_)
            | request::Payload::ExpandLinkPreview(_)
            | request::Payload::ReportLinkRules(_)
            | request::Payload::ReadWindowFrame(_)
            | request::Payload::ReportFontFamily(_)
            | request::Payload::ReadPane(_)
            | request::Payload::FindPane(_)
            | request::Payload::CapturePane(_)
            | request::Payload::ReadCanvas(_)
            | request::Payload::ScreenshotCanvas(_)
            | request::Payload::CanvasScreenshotTaken(_)
            | request::Payload::CanvasScrollAnswered(_)
            | request::Payload::ScreenshotWindow(_)
            | request::Payload::WindowScreenshotTaken(_)
            | request::Payload::CanvasPage(_)
            | request::Payload::ReadDaemons(_)
            | request::Payload::WatchPanes(_)
            | request::Payload::ReadAsking(_)
            | request::Payload::ReadKeyboardMoves(_)
            | request::Payload::SearchOmniBar(_)
            | request::Payload::ReadContextMenuActions(_)
            | request::Payload::SearchPluginPrompt(_)
    )
}

/// What a request names as the thing it is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names<'a> {
    Tab(&'a str),
    Pane(&'a str),
}

/// The tab or pane a request that changes something names, when it names one.
///
/// Here for the reason [`only_reads`] is: two programs decide on it. A window carries a request
/// about another window's tab to that window, because a tab belongs to exactly one window (kan
/// a_2Mhi0EZlv) - and so the CLI can send a request that names its target to any window at all,
/// where one that names nothing means "the keyboard's pane" and has to reach the right window.
///
/// Nothing for a request naming nothing, which means this window's keyboard. For a move, the
/// destination, because that window is the one that has to show the pane arrive.
pub fn names(payload: &request::Payload) -> Option<Names<'_>> {
    fn tab(id: &str) -> Option<Names<'_>> {
        (!id.is_empty()).then_some(Names::Tab(id))
    }
    fn pane(id: &str) -> Option<Names<'_>> {
        (!id.is_empty()).then_some(Names::Pane(id))
    }
    use request::Payload;
    match payload {
        Payload::FocusTab(focus) => tab(&focus.tab_id),
        Payload::CloseTab(close) => tab(&close.tab_id),
        Payload::HideTab(hide) => tab(&hide.tab_id),
        Payload::RenameTab(rename) => tab(&rename.tab_id),
        Payload::SetTabColor(set) => tab(&set.tab_id),
        Payload::SetSplitRatio(set) => tab(&set.tab_id),
        Payload::ArrangePane(arrange) => tab(&arrange.tab_id)
            .or_else(|| pane(&arrange.onto_pane_id))
            .or_else(|| if arrange.new_tab { pane(&arrange.pane_id) } else { None }),
        Payload::FocusPane(focus) => pane(&focus.pane_id),
        Payload::ClosePane(close) | Payload::CloseAfterTurn(close) => pane(&close.pane_id),
        Payload::SplitPane(split) => pane(&split.pane_id),
        Payload::SetFloatingPane(set) => pane(&set.pane_id),
        Payload::SetWindowFloat(set) => pane(&set.pane_id),
        Payload::OpenCanvas(open) => match open.placement.as_ref()? {
            open_canvas::Placement::Beside(beside) => pane(&beside.pane_id),
            open_canvas::Placement::NewTab(tab) => pane(&tab.pane_id),
        },
        Payload::WriteCanvas(write) => pane(&write.pane_id),
        Payload::ReadCanvas(read) => pane(&read.pane_id),
        Payload::EmitCanvas(asked) => pane(&asked.pane_id),
        Payload::ScreenshotCanvas(asked) => pane(&asked.pane_id),
        Payload::ScrollCanvas(asked) => pane(&asked.pane_id),
        Payload::CanvasPage(page) => pane(&page.pane_id),
        Payload::CanvasBridgeCall(call) => pane(&call.pane_id),
        Payload::ReportCanvasScriptErrors(report) => pane(&report.pane_id),
        Payload::CanvasNavigate(navigate) => pane(&navigate.pane_id),
        Payload::CopyMode(copy) => pane(&copy.pane_id),
        Payload::CopyModeStep(step) => pane(&step.pane_id),
        Payload::CanvasForward(forward) => pane(&forward.pane_id),
        Payload::CreateTab(create) => pane(&create.pane_id),
        Payload::ZoomPane(zoom) => pane(if zoom.mode() == ZoomMode::Set {
            zoom.pane_ids.first().unwrap_or(&zoom.pane_id)
        } else {
            &zoom.pane_id
        }),
        Payload::ZoomSelection(zoom) => pane(&zoom.pane_id),
        Payload::ResizePane(resize) => pane(&resize.pane_id),
        Payload::RenamePane(rename) => pane(&rename.pane_id),
        Payload::SetPaneColor(set) => pane(&set.pane_id),
        Payload::CompactPane(compact) => pane(&compact.pane_id),
        Payload::ClearAgent(clear) => pane(&clear.pane_id),
        Payload::PaneCompaction(set) => pane(&set.pane_id),
        Payload::SetPanePluginSettings(set) => pane(&set.pane_id),
        Payload::RestartAgent(restart) => pane(&restart.pane_id),
        Payload::RestartType(restart) => pane(&restart.pane_id),
        Payload::HidePane(hide) => pane(&hide.pane_id),
        // Held by no window while it is hidden, so it is shown in whichever window asked.
        Payload::ShowPane(show) => pane(&show.pane_id),
        // The window holding the parent, whose helpers come forward beside it.
        Payload::ShowHelpers(show) => pane(&show.pane_id),
        Payload::HideHelpers(hide) => pane(&hide.pane_id),
        // The window holding the parent, as the pane they are handed to.
        Payload::AdoptHelpers(adopt) => {
            pane(&adopt.parent).or_else(|| pane(&adopt.pane_id)).or_else(|| pane(&adopt.helpers_of))
        }
        // No machine that answers holds it: the window whose tab keeps a place for it.
        Payload::RemoveFromTab(remove) => pane(&remove.pane_id),
        Payload::QuietPane(quiet) => pane(&quiet.pane_id),
        Payload::SendToPane(send) => pane(&send.pane_id),
        Payload::OpenPanePort(open) => pane(&open.pane_id),
        Payload::OpenPaneLink(open) => pane(&open.pane_id),
        Payload::DropFiles(drop) => pane(&drop.pane_id),
        Payload::ReattachPane(reattach) => pane(&reattach.pane_id),
        Payload::EqualizePanes(even) => pane(&even.pane_id),
        Payload::ShowConversation(show) => pane(&show.pane_id),
        Payload::CloseConversation(close) => pane(&close.pane_id),
        Payload::ReadContextMenuActions(read) => tab(&read.tab_id).or_else(|| pane(&read.pane_id)),
        Payload::RunAction(run) => tab(&run.tab).or_else(|| pane(&run.pane)),
        _ => None,
    }
}

/// Every pane a request names that somebody may have typed, which may be a pane's name (`otter`,
/// `otter@devenv`) rather than its id, for the window to read before anything else does.
///
/// Here beside [`names`] for the same reason it is: a pane field this list missed would take an
/// id and refuse a name, and nothing would say so. What a shell sends on its own - a keystroke,
/// a click, a bridge - names a pane by the id it was handed, and is not listed, so the commonest
/// requests by far pay one match for this and nothing more.
pub fn typed_panes(payload: &mut request::Payload) -> Vec<&mut String> {
    use request::Payload;
    match payload {
        Payload::ArrangePane(arrange) => vec![&mut arrange.pane_id, &mut arrange.onto_pane_id],
        Payload::WatchPanes(watch) => watch.pane_ids.iter_mut().collect(),
        Payload::FocusPane(focus) => vec![&mut focus.pane_id],
        Payload::ClosePane(close) | Payload::CloseAfterTurn(close) => vec![&mut close.pane_id],
        Payload::SplitPane(split) => vec![&mut split.pane_id, &mut split.parent],
        Payload::SetFloatingPane(set) => vec![&mut set.pane_id],
        Payload::SetWindowFloat(set) => vec![&mut set.pane_id],
        Payload::OpenCanvas(open) => match open.placement.as_mut() {
            Some(open_canvas::Placement::Beside(beside)) => vec![&mut beside.pane_id],
            Some(open_canvas::Placement::NewTab(tab)) => vec![&mut tab.pane_id],
            None => Vec::new(),
        },
        Payload::WriteCanvas(write) => vec![&mut write.pane_id],
        Payload::ReadCanvas(read) => vec![&mut read.pane_id],
        Payload::EmitCanvas(asked) => vec![&mut asked.pane_id],
        Payload::ScreenshotCanvas(asked) => vec![&mut asked.pane_id],
        Payload::ScrollCanvas(asked) => vec![&mut asked.pane_id],
        Payload::CanvasNavigate(navigate) => vec![&mut navigate.pane_id],
        Payload::CopyMode(copy) => vec![&mut copy.pane_id],
        Payload::CreateTab(create) => vec![&mut create.pane_id],
        Payload::ZoomPane(zoom) => {
            std::iter::once(&mut zoom.pane_id).chain(&mut zoom.pane_ids).collect()
        }
        Payload::ZoomSelection(zoom) => vec![&mut zoom.pane_id],
        Payload::ResizePane(resize) => vec![&mut resize.pane_id],
        Payload::RenamePane(rename) => vec![&mut rename.pane_id],
        Payload::SetPaneColor(set) => vec![&mut set.pane_id],
        Payload::CompactPane(compact) => vec![&mut compact.pane_id],
        Payload::ClearAgent(clear) => vec![&mut clear.pane_id],
        Payload::PaneCompaction(set) => vec![&mut set.pane_id],
        Payload::SetPanePluginSettings(set) => vec![&mut set.pane_id],
        Payload::RestartAgent(restart) => vec![&mut restart.pane_id],
        Payload::RestartType(restart) => vec![&mut restart.pane_id],
        Payload::HidePane(hide) => vec![&mut hide.pane_id],
        Payload::ShowPane(show) => vec![&mut show.pane_id],
        Payload::ShowHelpers(show) => vec![&mut show.pane_id],
        Payload::HideHelpers(hide) => vec![&mut hide.pane_id],
        Payload::AdoptHelpers(adopt) => {
            vec![&mut adopt.pane_id, &mut adopt.helpers_of, &mut adopt.parent]
        }
        Payload::QuietPane(quiet) => vec![&mut quiet.pane_id],
        Payload::SendToPane(send) => vec![&mut send.pane_id],
        Payload::ReadPane(read) => vec![&mut read.pane_id],
        Payload::FindPane(find) => vec![&mut find.pane_id],
        Payload::CapturePane(capture) => vec![&mut capture.pane_id],
        Payload::OpenPanePort(open) => vec![&mut open.pane_id],
        Payload::ReattachPane(reattach) => vec![&mut reattach.pane_id],
        Payload::EqualizePanes(even) => vec![&mut even.pane_id],
        Payload::RemoveFromTab(remove) => vec![&mut remove.pane_id],
        Payload::ShowConversation(show) => vec![&mut show.pane_id],
        Payload::CloseConversation(close) => vec![&mut close.pane_id],
        Payload::RunAction(run) => vec![&mut run.pane],
        Payload::RunLua(run) => run
            .pane
            .iter_mut()
            .chain(run.watch.iter_mut().flat_map(|watch| watch.owner_pane.iter_mut()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether any open window can carry out this request, because it says everything it is about.
///
/// What lets the CLI, outside any pane and with several windows open, send a request to whichever
/// window answers first. A request naming its tab or pane is carried to the window holding it;
/// a tab move naming both the tab and where it goes is a write to a record every window shares.
/// Anything else means "this window" somewhere in it, and has to reach the right one.
pub fn any_window_will_do(payload: &request::Payload) -> bool {
    names(payload).is_some()
        || matches!(payload, request::Payload::MoveTab(moved)
            if !moved.tab_id.is_empty() && !moved.window.is_empty())
}

impl Request {
    /// A request for whichever window the core resolves it to, from no pane in particular.
    pub fn new(payload: request::Payload) -> Request {
        Request { payload: Some(payload), ..Request::default() }
    }

    /// The same request, for one window by name.
    #[must_use]
    pub fn for_window(mut self, window: impl Into<String>) -> Request {
        self.window = window.into();
        self
    }
}

impl Event {
    /// An event about the whole app rather than one window.
    pub fn new(payload: event::Payload) -> Event {
        Event { payload: Some(payload), ..Event::default() }
    }

    /// The same event, for one window by name.
    #[must_use]
    pub fn for_window(mut self, window: impl Into<String>) -> Event {
        self.window = window.into();
        self
    }
}

impl Response {
    /// Nothing to report, which is what most requests answer.
    ///
    /// Public because the endpoint's callers are in another crate now. It stays a constructor
    /// rather than something each caller spells out, so "success" has one spelling.
    pub fn ok() -> Response {
        Response { payload: Some(response::Payload::Ok(Ok::default())) }
    }

    /// A change made, with something its asker should know about it.
    pub fn noted(note: impl Into<String>) -> Response {
        Response {
            payload: Some(response::Payload::Ok(Ok { note: note.into(), result_json: None })),
        }
    }

    /// A refusal, written for whoever finds it in a log rather than for a caller that
    /// might branch on it.
    pub fn failure(reason: impl Into<String>) -> Response {
        Response {
            payload: Some(response::Payload::Failure(Failure {
                reason: reason.into(),
                ..Failure::default()
            })),
        }
    }

    /// A change a daemon was asked for and never answered about, which may have happened - or a
    /// wait on a pane whose daemon stopped answering, whose pane may have got there unheard.
    pub fn unanswered(reason: impl Into<String>) -> Response {
        Response {
            payload: Some(response::Payload::Unanswered(Unanswered {
                reason: reason.into(),
                ..Unanswered::default()
            })),
        }
    }
}

impl From<&zeno_core::mirror::backend::PaneEpisodes> for PaneEpisodes {
    fn from(episodes: &zeno_core::mirror::backend::PaneEpisodes) -> Self {
        Self {
            turn: episodes.turn.map(|turn| PaneTurn {
                number: turn.number,
                since_ms: turn.since_ms,
                by: turn.by,
            }),
            work: episodes.work.map(|work| PaneWork {
                number: work.number,
                since_ms: work.since_ms,
                reported: work.reported,
            }),
            rest: episodes
                .rest
                .map(|rest| PaneEpisode { number: rest.number, since_ms: rest.since_ms }),
            block: episodes
                .block
                .map(|block| PaneEpisode { number: block.number, since_ms: block.since_ms }),
            wait: episodes.wait.as_ref().map(|wait| PaneWait {
                number: wait.number,
                since_ms: wait.since_ms,
                reason: wait.reason.clone(),
                source: wait.source,
                ends_on: wait.ends_on,
                limit_ms: wait.limit_ms,
                ran_out: wait.ran_out,
                deadline_ms: wait.deadline_ms,
            }),
            orphan: episodes.orphan.as_ref().map(|orphan| PaneOrphan {
                number: orphan.number,
                since_ms: orphan.since_ms,
                parent: orphan.parent.clone(),
                parent_label: orphan.parent_label.clone(),
                parent_closing: orphan.parent_closing,
                kept: orphan.kept,
            }),
            crash: episodes.crash.as_ref().map(|crash| PaneCrash {
                number: crash.number,
                since_ms: crash.since_ms,
                exit_status: crash.exit_status,
                signal: crash.signal.clone(),
                report_path: crash.report_path.clone(),
                report_pending: crash.report_pending,
                harness: crash.harness.clone(),
                resumes: crash.resumes,
            }),
            can: episodes.can.map(|can| PaneCan {
                compact: can.compact,
                compact_focus: can.compact_focus,
                clear: can.clear,
                r#type: can.r#type,
            }),
            in_reach: episodes.in_reach,
            compacting_itself: episodes.compacting_itself,
            closes_after_turn: episodes.closes_after_turn,
            pending: episodes.pending.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pane compaction` only asks, and setting a pane's own thresholds changes something.
    #[test]
    fn pane_compaction_only_reads_and_setting_a_plugin_setting_changes() {
        let asks = only_reads(&request::Payload::PaneCompaction(PaneCompaction {
            pane_id: "otter".to_string(),
            ..Default::default()
        }));
        assert!(asks);
        let sets = only_reads(&request::Payload::SetPanePluginSettings(SetPanePluginSettings {
            plugin: "compaction".to_string(),
            unset: vec!["nudge_at".to_string()],
            ..Default::default()
        }));
        assert!(!sets);
    }
}
