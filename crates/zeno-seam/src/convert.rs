//! Wire vocabulary to domain vocabulary.
//!
//! Every name arriving here came from a table the shell generated from the same libghostty
//! pin this core encodes with, so a name the core does not know means those two have come
//! apart. That is worth a refusal naming the word: the alternative is a keyboard where a
//! few keys quietly do nothing, which is the failure mode this whole vocabulary exists to
//! avoid.

use std::collections::BTreeMap;

use zeno_core::banners::{Banner, Shown, Stack};
use zeno_core::composition::{DaemonId, View, ViewPane, ViewTree};
use zeno_core::config::Rgb;
use zeno_core::conversation::{
    Completion, Draft, Group, Header, Liveness, MemberRow, MessageRow, Row,
};
use zeno_core::input::{Key, KeyAction, KeyEvent, Modifiers};
use zeno_core::markdown::{Block, Run};
use zeno_core::mirror::backend::{AgentFacts, SplitAxis};
use zeno_core::posting::Sent;
use zeno_core::roster::{Numbering, Roster, RosterPane, RosterTab, machine_color};

use crate::proto;
use crate::session::{DaemonHealth, PaneAgent};

/// What one pane's agent is doing, for the shell, a read, and a watch alike.
pub(crate) fn pane_state(agent: &PaneAgent) -> proto::PaneStateChanged {
    let program_status = &agent.program_status;
    let show_program =
        agent.state != zeno_core::AgentState::Unreachable && !program_status.records.is_empty();
    proto::PaneStateChanged {
        daemon_id: agent.pane.daemon.to_string(),
        pane_id: agent.pane.pane.to_string(),
        state: agent.state.as_str().to_string(),
        state_source: proto::PaneStateSource::from_detector(agent.state_source).into(),
        decorations: agent
            .decorations
            .iter()
            .map(|decoration| proto::PaneDecoration {
                plugin: decoration.plugin.clone(),
                key: decoration.key.clone(),
                kind: decoration.kind,
                text: decoration.text.clone(),
                tone: decoration.tone,
                progress_percent: decoration.progress_percent,
                color: decoration.color.clone().unwrap_or_default(),
            })
            .collect(),
        program_status: show_program.then(|| {
            Box::new(proto::PaneProgramStatus {
                display_id: program_status.display_id.clone(),
                records: program_status
                    .records
                    .iter()
                    .map(|report| proto::ProgramStatus {
                        id: report.id.clone(),
                        state: proto::program_status::State::from_label(report.state).into(),
                        kind: proto::program_status::Kind::from_label(report.kind).into(),
                        progress_percent: report.progress_percent,
                        app: report.app.clone(),
                        title: report.title.clone(),
                        message: report.message.clone(),
                        since_ms: report.since_ms,
                        source: report.source.to_string(),
                    })
                    .collect(),
            })
        }),
        last_state: agent.last_state.map(|state| state.as_str().to_string()).unwrap_or_default(),
        state_since_ms: agent.since_ms,
        reported: agent.reported,
        unreadable: agent.unreadable,
        prompt_covered_by: agent.prompt_covered_by.clone(),
        wake_held: agent.wake_held.clone(),
        facts: (agent.facts != AgentFacts::default()).then(|| Box::new(facts(&agent.facts))),
        progress: agent.progress.map(|progress| {
            Box::new(proto::PaneProgress {
                state: progress.state.as_str().to_string(),
                percent: progress.percent.map(u32::from),
            })
        }),
        rang: agent.rang,
        // A watch fills it in; the shell and a read have the roster for it.
        label: String::new(),
        adapter: agent.adapter.as_str().to_string(),
        unread_input: agent.unread_input.as_ref().map(|unread| {
            Box::new(proto::UnreadInput {
                number: unread.number,
                bytes: unread.bytes,
                since_ms: i64::try_from(unread.since_ms).unwrap_or(i64::MAX),
                program: unread.program.clone(),
                pid: unread.pid,
            })
        }),
        asks: agent.asks.as_ref().map(|asks| {
            Box::new(proto::PaneAsks {
                r#type: asks.asks.type_name.clone(),
                title: asks.asks.title.clone(),
                agent_state: asks.agents_own.as_str().to_string(),
            })
        }),
        session_id: agent.session.as_ref().map(|session| session.id.clone()).unwrap_or_default(),
        resume: agent.session.as_ref().and_then(|session| session.resume.as_ref()).map(|resume| {
            Box::new(proto::SessionResume {
                command: resume.command.clone(),
                uncarried: resume.uncarried.clone().unwrap_or_default(),
            })
        }),
        compaction: agent.compaction.as_str().to_string(),
        thresholds: agent.thresholds.as_deref().map(|applied| Box::new(thresholds(applied))),
        clearable: agent.clearable,
        markable_unread: agent.markable_unread,
        idle_since_ms: agent.idle_since_ms,
        last_input_at_ms: agent.last_input_at_ms,
        context_generation: agent.context_generation,
        episodes: Some(Box::new(proto::PaneEpisodes::from(&*agent.episodes))),
    }
}

/// The compaction thresholds applying to a pane, in the seam's words.
pub(crate) fn thresholds(applied: &zeno_core::compaction::Applied) -> proto::PaneThresholds {
    let effective = &applied.effective;
    proto::PaneThresholds {
        compact_at: Some(percent_threshold(&effective.compact_at)),
        compact_nudge_at: Some(percent_threshold(&effective.nudge_at)),
        compact_at_tokens: Some(tokens_threshold(&effective.compact_at_tokens)),
        compact_nudge_at_tokens: Some(tokens_threshold(&effective.nudge_at_tokens)),
        nudge_withheld: applied
            .nudge_withheld
            .map(zeno_core::compaction::Withheld::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

fn percent_threshold(resolved: &zeno_core::compaction::Resolved) -> proto::PaneThreshold {
    proto::PaneThreshold {
        percent: resolved.value.map(u32::from),
        ..threshold_source(&resolved.source)
    }
}

fn tokens_threshold(resolved: &zeno_core::compaction::Resolved<u64>) -> proto::PaneThreshold {
    proto::PaneThreshold { tokens: resolved.value, ..threshold_source(&resolved.source) }
}

fn threshold_source(source: &zeno_core::compaction::Source) -> proto::PaneThreshold {
    proto::PaneThreshold {
        source: source.as_str().to_string(),
        from: source.from().unwrap_or_default().to_string(),
        ..proto::PaneThreshold::default()
    }
}

fn facts(facts: &AgentFacts) -> proto::AgentFacts {
    proto::AgentFacts {
        context_used: facts.context_used,
        context_tokens: facts.context_tokens,
        context_window_tokens: facts.context_window_tokens,
        subagents: facts.subagents,
        model: facts.model.clone().unwrap_or_default(),
        effort: facts.effort.clone().unwrap_or_default(),
        cost_usd: facts.cost_usd,
        waiting: facts.waiting.clone().unwrap_or_default(),
        other: facts.other.clone().into_iter().collect(),
    }
}

/// How much of one daemon's truth the window has, for the shell and a watch alike.
pub(crate) fn backend_health(heard: &DaemonHealth) -> proto::BackendHealth {
    proto::BackendHealth {
        daemon_id: heard.daemon.to_string(),
        state: heard.health.as_str().to_string(),
        detail: heard.detail.clone(),
    }
}

/// What the window is showing, on its way out to the shell.
///
/// Ids and paths become strings and absence becomes the empty string, which is proto3's own
/// spelling for a field nobody set. The one place that is not good enough is the tree: a tab
/// whose arrangement has not arrived is a different answer from a tab with no panes, so
/// `tree` is an absent message rather than an empty one.
fn floats(floats: &[zeno_core::composition::ViewFloat]) -> Vec<proto::ViewFloat> {
    floats
        .iter()
        .enumerate()
        .map(|(stack_index, float)| {
            let leaf = match &float.pane {
                Some(pane) => proto::view_tree::Node::Pane(proto::ViewTreePane {
                    daemon_id: float.key.daemon.to_string(),
                    pane: Some(self::pane(pane)),
                }),
                None => proto::view_tree::Node::Unreachable(proto::ViewTreeUnreachable {
                    daemon_id: float.key.daemon.to_string(),
                    pane_id: float.key.pane.to_string(),
                }),
            };
            proto::ViewFloat {
                leaf: Some(proto::ViewTree { node: Some(leaf) }),
                placement: Some(float_placement(zeno_core::floating::Placement {
                    bounds: float.bounds,
                    minimized: float.minimized,
                    stack_index,
                })),
            }
        })
        .collect()
}

pub(crate) fn view(view: &View) -> proto::ViewChanged {
    proto::ViewChanged {
        tab_id: view.tab.as_ref().map(ToString::to_string).unwrap_or_default(),
        tree: view.tree.as_ref().map(tree),
        floating: floats(&view.floating),
        window_floating: floats(&view.window_floating),
        zoomed_pane_id: view
            .zoomed
            .as_ref()
            .map(|zoomed| zoomed.pane.to_string())
            .unwrap_or_default(),
        zoomed_pane_ids: view.zoomed_panes.iter().map(ToString::to_string).collect(),
        zoomed_count: u32::try_from(view.zoomed_panes.len()).unwrap_or(u32::MAX),
        tab_tile_count: u32::try_from(view.tab_tile_count).unwrap_or(u32::MAX),
        keyboard_pane_id: view
            .keyboard
            .as_ref()
            .map(|keyboard| keyboard.pane.to_string())
            .unwrap_or_default(),
        machines: view
            .machines
            .iter()
            .map(|machine| proto::ViewMachine {
                daemon_id: machine.daemon.to_string(),
                daemon_socket: machine.socket.clone().unwrap_or_default(),
                remote: machine.remote,
            })
            .collect(),
        conversation_daemon_id: view
            .conversation
            .as_ref()
            .map(|group| group.daemon.to_string())
            .unwrap_or_default(),
        conversation_group: view
            .conversation
            .as_ref()
            .map(|group| group.group.clone())
            .unwrap_or_default(),
    }
}

fn float_placement(placed: zeno_core::floating::Placement) -> proto::FloatPlacement {
    let zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction } =
        placed.bounds;
    proto::FloatPlacement {
        bounds: Some(proto::FloatingBounds {
            x_fraction,
            y_fraction,
            width_fraction,
            height_fraction,
        }),
        minimized: placed.minimized,
        stack_index: u32::try_from(placed.stack_index).unwrap_or(u32::MAX),
    }
}

pub(crate) fn tree(tree: &ViewTree) -> proto::ViewTree {
    let node = match tree {
        ViewTree::Pane { daemon, pane } => proto::view_tree::Node::Pane(proto::ViewTreePane {
            daemon_id: daemon.to_string(),
            pane: Some(self::pane(pane)),
        }),
        ViewTree::Unreachable { daemon, pane } => {
            proto::view_tree::Node::Unreachable(proto::ViewTreeUnreachable {
                daemon_id: daemon.to_string(),
                pane_id: pane.to_string(),
            })
        }
        ViewTree::Split { axis, ratio, first, second } => {
            proto::view_tree::Node::Split(Box::new(proto::ViewTreeSplit {
                axis: self::axis(*axis),
                ratio: *ratio,
                first: Some(Box::new(self::tree(first))),
                second: Some(Box::new(self::tree(second))),
            }))
        }
    };
    proto::ViewTree { node: Some(node) }
}

/// What exists, on its way out to the shell.
///
/// The chords travel as presses on each row rather than as a mode beside the list, so that
/// "what reaches this row" has exactly one answer in the message and a shell cannot combine a
/// mode and a place into a different one than the core did.
///
/// [`counting`] rides alongside and does not weaken that: it says what kind of thing a press
/// names, never what reaches what. Three readers need it and no row can answer them - see
/// `RosterChanged.Counting` in the schema.
pub(crate) fn roster(
    roster: &Roster,
    numbering: &Numbering,
    chosen: &BTreeMap<DaemonId, Rgb>,
) -> proto::RosterChanged {
    proto::RosterChanged {
        counting: counting(numbering).into(),
        machines: roster
            .machines
            .iter()
            .map(|machine| proto::RosterMachine {
                daemon_id: machine.id.to_string(),
                state: machine.health.as_str().to_string(),
                panes: u32::try_from(machine.panes).unwrap_or(u32::MAX),
                color: machine_color(&machine.id, chosen).to_string(),
                restarted: machine.restarted.clone().unwrap_or_default(),
                home: machine.home.clone().unwrap_or_default(),
            })
            .collect(),
        tabs: roster.tabs.iter().map(|tab| roster_tab(tab, Some(numbering))).collect(),
        hidden: roster.hidden.iter().map(|tab| roster_tab(tab, None)).collect(),
        quick_terminal: roster
            .quick_terminal
            .as_ref()
            .map(|pane| Box::new(roster_pane(pane, 0, 0))),
        window_floating: roster
            .window_floating
            .iter()
            .map(|pane| roster_pane(pane, 0, 0))
            .collect(),
    }
}

/// One tab and its panes, with the chords `numbering` puts on them. A hidden tab has none, since
/// nothing numbers it.
fn roster_tab(tab: &RosterTab, numbering: Option<&Numbering>) -> proto::RosterTab {
    proto::RosterTab {
        tab_id: tab.id.to_string(),
        folded: tab.folded,
        daemon_ids: tab.daemons.iter().map(ToString::to_string).collect(),
        // Zero is proto3's own spelling for a field nobody set, and the handler
        // already reads it as no place at all - so a number too large to send
        // arrives as unnameable rather than as a different tab. No window holds
        // four billion tabs; this is a floor, not a case anybody meets. Same for a
        // pane's place, below.
        place: u32::try_from(tab.place).unwrap_or_default(),
        tab_press: numbering.map_or(0, |numbering| pressed(numbering.chord_on_tab(tab).tab)),
        armed: numbering.is_some_and(|numbering| numbering.armed_on(tab)),
        label: tab.label.clone(),
        on_screen: tab.on_screen,
        // Empty is how a string field says nothing was named, the same spelling the
        // appearance vocabulary uses. An optional carrying a name nobody could have
        // typed - the empty one - is not a state worth a wire representation.
        given_name: tab.given_name.clone().unwrap_or_default(),
        color: tab.color.clone().unwrap_or_default(),
        nested_helpers: numbering.is_some() && tab.place == 0,
        zoomed_pane_ids: tab.zoomed_pane_ids.iter().map(ToString::to_string).collect(),
        tab_tile_count: u32::try_from(tab.tab_tile_count).unwrap_or(u32::MAX),
        panes: tab
            .panes
            .iter()
            .map(|pane| {
                let (tab_press, pane_press) = numbering.map_or((0, 0), |numbering| {
                    let chord = numbering.chord_on_pane(tab, pane);
                    (pressed(chord.tab), pressed(chord.pane))
                });
                roster_pane(pane, tab_press, pane_press)
            })
            .collect(),
    }
}

fn roster_pane(pane: &RosterPane, tab_press: u32, pane_press: u32) -> proto::RosterPane {
    proto::RosterPane {
        show_in_sidebar: pane.show_in_sidebar,
        kind: roster_kind(&pane.kind),
        r#type: pane.pane_type.as_ref().map(|held| held.name.clone()).unwrap_or_default(),
        type_source: pane.pane_type.as_ref().map(|held| held.source.clone()).unwrap_or_default(),
        floating: pane.floating.map(float_placement),
        daemon_id: pane.key.daemon.to_string(),
        pane_id: pane.key.pane.to_string(),
        place: u32::try_from(pane.place).unwrap_or_default(),
        tab_press,
        pane_press,
        label: pane.label.clone(),
        on_screen: pane.on_screen,
        subtitle: pane.subtitle.clone().unwrap_or_default(),
        given_name: pane.given_name.clone().unwrap_or_default(),
        color: pane.color.clone().unwrap_or_default(),
        name: pane.name.clone().unwrap_or_default(),
        callsign: pane.callsign.clone().unwrap_or_default(),
        beside_callsign: pane.beside_callsign.clone(),
        directory: pane.directory.clone(),
        compactable: pane.compactable,
        clearable: pane.clearable,
        agent: pane.agent.clone().unwrap_or_default(),
        resumes_as: pane.resumes_as.clone().unwrap_or_default(),
        quiet: pane.quiet,
        parent: pane.parent.as_ref().map(ToString::to_string).unwrap_or_default(),
        under: pane.under.as_ref().map(ToString::to_string).unwrap_or_default(),
        helper_order: u32::try_from(pane.helper_order).unwrap_or_default(),
        helpers_open: pane.helpers_open,
        zoom_selected: pane.zoom_selected,
        has_type_keys: pane.has_type_keys,
        type_notice: pane
            .type_notice
            .as_ref()
            .map(|notice| proto::TypeNotice { text: notice.text.clone(), fault: notice.fault }),
        type_restarts: pane.type_restarts,
        type_title: pane.type_title.clone().unwrap_or_default(),
        takes_drops: pane.takes_drops,
    }
}

fn roster_kind(
    kind: &zeno_core::mirror::backend::PaneKind<zeno_core::canvas::CanvasInfo>,
) -> Option<proto::roster_pane::Kind> {
    use proto::roster_pane::Kind;
    use zeno_core::mirror::backend::PaneKind;
    Some(match kind {
        PaneKind::Unknown => return None,
        PaneKind::Terminal => Kind::Terminal(proto::Terminal {}),
        PaneKind::Rows => Kind::Rows(proto::Rows {}),
        PaneKind::Canvas(canvas) => Kind::Canvas(canvas_info(canvas)),
        PaneKind::Conversation(target) => Kind::Conversation(proto::ConversationTarget {
            daemon: target.daemon.clone(),
            group: target.group.clone(),
        }),
    })
}

/// What the chords are counting, as the wire says it.
///
/// One arm per [`Numbering`] variant and no default, so a fourth variant cannot reach the shell
/// spelled as one of these - which would be a window drawing badges over its panes for a
/// gesture nobody made.
fn counting(numbering: &Numbering) -> proto::roster_changed::Counting {
    match numbering {
        Numbering::Panes => proto::roster_changed::Counting::Panes,
        Numbering::Tabs => proto::roster_changed::Counting::Tabs,
        Numbering::PanesIn(_) => proto::roster_changed::Counting::PanesInTab,
    }
}

/// One press of a chord, as the wire spells "there is none".
///
/// Zero, which is proto3's own word for a field nobody set - and there is no ⌘0 among the
/// numbered chords, so the value cannot be mistaken for a real one.
///
/// Which places count as no press at all is [`zeno_core::roster::Chord`]'s answer rather than
/// this one's. It has to be: whether the *rest* of a chord survives depends on it, and a pane
/// past the ninth in its tab has to arrive carrying nothing rather than carrying a tab press
/// that lands somewhere else.
fn pressed(place: Option<usize>) -> u32 {
    place.and_then(|place| u32::try_from(place).ok()).unwrap_or_default()
}

pub(crate) fn pane(pane: &ViewPane) -> proto::ViewPane {
    proto::ViewPane {
        canvas: pane.canvas.as_ref().map(canvas_info),
        conversation: pane.conversation.as_ref().map(conversation_target),
        pane_id: pane.id.to_string(),
        link_socket_path: pane.link_socket_path.clone().unwrap_or_default(),
        font_size_offset: pane.font_size_offset,
        bridge_restarts: pane.bridge_restarts,
        zoom_selected: pane.zoom_selected,
    }
}

pub(crate) fn conversation_target(
    group: &zeno_core::attention::GroupKey,
) -> proto::ConversationTarget {
    proto::ConversationTarget { daemon: group.daemon.to_string(), group: group.group.clone() }
}

fn canvas_info(info: &zeno_core::canvas::CanvasInfo) -> proto::CanvasInfo {
    proto::CanvasInfo {
        revision: info.revision,
        kind: canvas_kind(info.kind).into(),
        title: info.title.clone(),
    }
}

pub(crate) fn script_errors(errors: zeno_core::canvas::ScriptErrors) -> proto::CanvasScriptErrors {
    use proto::canvas_script_error::Kind;
    use zeno_core::canvas::ScriptErrorKind;
    proto::CanvasScriptErrors {
        errors: errors
            .errors
            .into_iter()
            .map(|error| proto::CanvasScriptError {
                kind: match error.kind {
                    ScriptErrorKind::Parse => Kind::Parse,
                    ScriptErrorKind::Exception => Kind::Exception,
                    ScriptErrorKind::Rejection => Kind::Rejection,
                    ScriptErrorKind::Load => Kind::Load,
                }
                .into(),
                message: error.message,
                line: error.line,
                column: error.column,
                source: error.source,
            })
            .collect(),
        truncated: errors.truncated,
    }
}

/// What a shell reported, within what is kept of a page's. An error with no kind is left out.
pub(crate) fn reported_script_errors(
    errors: proto::CanvasScriptErrors,
) -> zeno_core::canvas::ScriptErrors {
    use proto::canvas_script_error::Kind;
    use zeno_core::canvas::{ScriptError, ScriptErrorKind, ScriptErrors};
    let known = errors
        .errors
        .into_iter()
        .filter_map(|error| {
            let kind = match error.kind() {
                Kind::Unspecified => return None,
                Kind::Parse => ScriptErrorKind::Parse,
                Kind::Exception => ScriptErrorKind::Exception,
                Kind::Rejection => ScriptErrorKind::Rejection,
                Kind::Load => ScriptErrorKind::Load,
            };
            Some(ScriptError {
                kind,
                message: error.message,
                line: error.line,
                column: error.column,
                source: error.source,
            })
        })
        .collect();
    ScriptErrors { errors: known, truncated: errors.truncated }.held()
}

pub(crate) fn canvas_kind(kind: zeno_core::canvas::CanvasKind) -> proto::CanvasKind {
    use zeno_core::canvas::CanvasKind;
    match kind {
        CanvasKind::Unknown => proto::CanvasKind::Unspecified,
        CanvasKind::Markdown => proto::CanvasKind::Markdown,
        CanvasKind::Html => proto::CanvasKind::Html,
        CanvasKind::Image => proto::CanvasKind::Image,
        CanvasKind::Url => proto::CanvasKind::Url,
    }
}

fn axis(axis: SplitAxis) -> String {
    match axis {
        SplitAxis::Columns => "columns".to_string(),
        SplitAxis::Rows => "rows".to_string(),
    }
}

/// The banners to draw, for the shell.
pub(crate) fn banners(
    stack: &Stack,
    reachable_pane: impl Fn(&str) -> Option<String>,
) -> proto::BannersChanged {
    proto::BannersChanged {
        shown: stack.shown.iter().map(|entry| banner(entry, &reachable_pane)).collect(),
        folded: u32::try_from(stack.folded).unwrap_or(u32::MAX),
        oldest_daemon_id: stack.oldest.as_ref().map(|g| g.daemon.to_string()).unwrap_or_default(),
        oldest_group: stack.oldest.as_ref().map(|g| g.group.clone()).unwrap_or_default(),
    }
}

fn banner(banner: &Banner, reachable_pane: &impl Fn(&str) -> Option<String>) -> proto::Banner {
    let mut drawn = proto::Banner {
        daemon_id: banner.group.daemon.to_string(),
        group: banner.group.group.clone(),
        seq: banner.shown.seq(),
        replyable: banner.replyable,
        held: banner.held,
        sent: banner.sent.as_ref().map(sent),
        ..proto::Banner::default()
    };
    match &banner.shown {
        Shown::Message(message) => {
            drawn.author = banner.author(message);
            drawn.at_ms = message.at_ms;
            drawn.body = markdown(&message.body);
            drawn.more = message.more;
            drawn.answers.clone_from(&message.answers);
            drawn.picked = banner.picked.and_then(|picked| u32::try_from(picked).ok());
            drawn.recommended = message.recommended.and_then(|at| u32::try_from(at).ok());
            drawn.helpers_of.clone_from(&message.helpers_of);
            if let Some(pane) = message.about_pane.as_deref()
                && let Some(label) = reachable_pane(pane)
            {
                drawn.about_pane = pane.to_string();
                drawn.about_pane_label = if label.is_empty() { banner.named(pane) } else { label };
            }
        }
        Shown::Unloaded { from, count, why, .. } => {
            drawn.from = from.iter().map(|name| banner.named(name)).collect();
            drawn.count = *count;
            drawn.unloaded.clone_from(why);
        }
        // Never drawn: the core's stack leaves out a banner still fetching its message.
        Shown::Loading { .. } => {}
    }
    if let Some(waiting) = &banner.waiting {
        drawn.waiting_author = banner.named(&waiting.author);
    }
    drawn
}

pub(crate) fn sent(sent: &Sent) -> proto::PostOutcome {
    use proto::post_outcome::State;
    let (state, said, heard, body) = match sent {
        Sent::Pending { text } => (State::Pending, "", false, text.as_str()),
        Sent::Posted { said, heard, .. } => (State::Posted, said.as_str(), *heard, ""),
        Sent::Refused { text, why } => (State::Refused, why.as_str(), false, text.as_str()),
        Sent::Unknown { text, why } => (State::Unknown, why.as_str(), false, text.as_str()),
    };
    proto::PostOutcome {
        state: state.into(),
        said: said.to_string(),
        heard,
        body: body.to_string(),
    }
}

/// A message's Markdown, as the core parsed it.
pub(crate) fn markdown(blocks: &[Block]) -> Vec<proto::MarkdownBlock> {
    use proto::markdown_block::Kind;
    blocks
        .iter()
        .map(|block| proto::MarkdownBlock {
            kind: Some(match block {
                Block::Paragraph(runs) => Kind::Paragraph(paragraph(runs)),
                Block::Table(table) => Kind::Table(proto::MarkdownTable {
                    rows: table
                        .rows
                        .iter()
                        .map(|row| proto::MarkdownTableRow {
                            cells: row.iter().map(|cell| paragraph(cell)).collect(),
                        })
                        .collect(),
                }),
                Block::List(list) => Kind::List(proto::MarkdownList {
                    numbered: list.start.is_some(),
                    start: list.start.unwrap_or_default(),
                    items: list
                        .items
                        .iter()
                        .map(|item| proto::MarkdownItem { blocks: markdown(item) })
                        .collect(),
                }),
                Block::Quote(blocks) => {
                    Kind::Quote(proto::MarkdownQuote { blocks: markdown(blocks) })
                }
                Block::Code(code) => Kind::Code(proto::MarkdownCode {
                    language: code.language.clone(),
                    text: code.text.clone(),
                }),
            }),
        })
        .collect()
}

fn paragraph(runs: &[Run]) -> proto::MarkdownParagraph {
    proto::MarkdownParagraph {
        runs: runs
            .iter()
            .map(|run| proto::MarkdownRun {
                text: run.text.clone(),
                emphasis: run.emphasis,
                strong: run.strong,
                code: run.code,
                link: run.link.clone().unwrap_or_default(),
            })
            .collect(),
    }
}

pub(crate) fn key(event: &proto::KeyEvent) -> Result<KeyEvent, String> {
    let action = KeyAction::parse(&event.action).ok_or_else(|| {
        format!(
            "the core does not know a key action called {:?}, so that keystroke reached the \
             pane as nothing. Only press, release and repeated exist.",
            event.action
        )
    })?;

    let key = Key::parse(&event.key).ok_or_else(|| {
        format!(
            "the core does not know a key called {:?}, so it reached the pane as nothing - \
             that key will appear dead while every other key works. Both sides' key tables \
             come from tools/gen-keycodes against deps/ghostty.pin, so this means one of \
             them was regenerated without the other.",
            event.key
        )
    })?;

    let modifiers = Modifiers::parse(&event.modifiers).ok_or_else(|| {
        format!(
            "the core does not know one of the modifiers {:?}, so that keystroke reached the \
             pane as nothing rather than as the wrong chord.",
            event.modifiers
        )
    })?;

    let consumed_modifiers = Modifiers::parse(&event.consumed_modifiers).ok_or_else(|| {
        format!(
            "the core does not know one of the consumed modifiers {:?}. Reporting a modifier \
             the layout already spent would send an escape sequence where the user typed a \
             character, so the keystroke was dropped instead.",
            event.consumed_modifiers
        )
    })?;

    Ok(KeyEvent {
        action,
        key,
        modifiers,
        consumed_modifiers,
        text: event.text.clone(),
        text_without_option: event.text_without_option.clone(),
        // A codepoint that is not a character is not worth refusing over: it is an extra the
        // kitty protocol reports, not the keystroke itself.
        unshifted_codepoint: event.unshifted_codepoint.and_then(char::from_u32),
        is_composing: event.is_composing,
    })
}

/// One window's conversation: the header, the thread's rows and the members column.
pub(crate) fn conversation(
    group: &zeno_core::attention::GroupKey,
    header: &Header,
    rows: &[Row],
    posted: Option<&(u64, String)>,
) -> proto::ConversationChanged {
    proto::ConversationChanged {
        daemon_id: group.daemon.to_string(),
        group: group.group.clone(),
        header: Some(proto::ConversationHeader {
            group: header.group.clone(),
            title: header.title.clone(),
            keeper: header.keeper.clone().unwrap_or_default(),
            members: header.members.map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX)),
            members_known: header.members.is_some(),
            paused: header.paused,
            behind: header.behind.clone().unwrap_or_default(),
            against_label: header.delivery.other().tag().to_string(),
            against_help: header.delivery.other().asked().to_string(),
        }),
        rows: rows.iter().map(|row| conversation_row(row, posted)).collect(),
        ..proto::ConversationChanged::default()
    }
}

/// One window's members column.
pub(crate) fn conversation_members(
    group: &zeno_core::attention::GroupKey,
    members: &[MemberRow],
) -> proto::ConversationMembersChanged {
    proto::ConversationMembersChanged {
        daemon_id: group.daemon.to_string(),
        group: group.group.clone(),
        members: members.iter().map(conversation_member).collect(),
    }
}

fn conversation_row(row: &Row, posted: Option<&(u64, String)>) -> proto::ConversationRow {
    use proto::conversation_row::Kind;
    let kind = match row {
        Row::Divider { date } => Kind::Divider(date.clone()),
        Row::Members { text, at_ms } => {
            Kind::Changes(proto::ConversationChanges { text: text.clone(), at_ms: *at_ms })
        }
        Row::Folded { first, count, from_ms, to_ms } => Kind::Fold(proto::ConversationFold {
            first: *first,
            count: u32::try_from(*count).unwrap_or(u32::MAX),
            from_ms: *from_ms,
            to_ms: *to_ms,
        }),
        Row::Message(message) => Kind::Message(Box::new(conversation_message(message, posted))),
        Row::Unread => Kind::Unread(true),
    };
    proto::ConversationRow { kind: Some(kind) }
}

fn conversation_message(
    message: &MessageRow,
    posted: Option<&(u64, String)>,
) -> proto::ConversationMessage {
    proto::ConversationMessage {
        seq: message.seq,
        at_ms: message.at_ms,
        author: message.author.clone(),
        author_name: message.author_name.clone(),
        author_daemon_id: message
            .author_pane
            .as_ref()
            .map(|pane| pane.daemon.to_string())
            .unwrap_or_default(),
        author_pane_id: message
            .author_pane
            .as_ref()
            .map(|pane| pane.pane.to_string())
            .unwrap_or_default(),
        to: message.to.clone(),
        to_you: message.to_you,
        by_you: message.by_you,
        against: message.against.map(|delivery| delivery.tag().to_string()).unwrap_or_default(),
        body: markdown(&message.blocks),
        more: message.more,
        replyable: message.replyable,
        from_zeno: message.from_zeno,
        said: posted
            .filter(|(seq, _)| *seq == message.seq)
            .map(|(_, said)| said.clone())
            .unwrap_or_default(),
        answers: message.answers.clone(),
        recommended: message.recommended.and_then(|at| u32::try_from(at).ok()),
        answered_by: message.answered.as_ref().map(|a| a.by.clone()).unwrap_or_default(),
        answered_with: message.answered.as_ref().and_then(|a| a.answer.clone()).unwrap_or_default(),
        answered_in_words: message.answered.as_ref().is_some_and(|a| a.answer.is_none()),
        answering: message.answering.unwrap_or(0),
        answerable: message.answerable,
    }
}

fn conversation_member(member: &MemberRow) -> proto::ConversationMember {
    use proto::conversation_member::Liveness as Wire;
    let liveness = match member.liveness {
        Liveness::Alive => Wire::Alive,
        Liveness::Gone => Wire::Gone,
        Liveness::Human => Wire::Human,
        Liveness::Unreachable => Wire::Unreachable,
    };
    proto::ConversationMember {
        name: member.name.clone(),
        shown: member.shown.clone(),
        liveness: liveness.into(),
        daemon_id: member.pane.as_ref().map(|pane| pane.daemon.to_string()).unwrap_or_default(),
        pane_id: member.pane.as_ref().map(|pane| pane.pane.to_string()).unwrap_or_default(),
        unread_first: member.unread.as_ref().map_or(0, |unread| unread.first),
        unread_from: member.unread.as_ref().map(|unread| unread.from.clone()).unwrap_or_default(),
        unread_why: member.unread.as_ref().map(|unread| unread.why.clone()).unwrap_or_default(),
        you: member.you,
    }
}

/// A message box's draft, with where its cursor goes and what the name at it may complete to.
pub(crate) fn message_box_draft(
    draft: &Draft,
    revision: u64,
    cursor: usize,
    completions: &[Completion],
    group: &Group,
) -> proto::MessageBoxDraft {
    proto::MessageBoxDraft {
        text: draft.text.clone(),
        to: draft
            .to
            .iter()
            .map(|name| proto::Recipient { name: name.clone(), shown: group.shown(name) })
            .collect(),
        against_delivery: draft.against_delivery,
        cursor: u32::try_from(cursor).unwrap_or(u32::MAX),
        completions: completions
            .iter()
            .map(|completion| proto::Recipient {
                name: completion.name.clone(),
                shown: completion.shown.clone(),
            })
            .collect(),
        picked_question: draft.picked.as_ref().map_or(0, |picked| picked.question),
        picked_answer: draft.picked.as_ref().map(|p| p.answer.clone()).unwrap_or_default(),
        sendable: draft.sends(),
        revision,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use zeno_core::attention::GroupKey;
    use zeno_core::banners::{Banner, Message as BannerMessage, Shown, Stack};
    use zeno_core::composition::DaemonId;
    use zeno_core::conversation;

    use super::*;

    fn banner_about(pane: Option<&str>) -> Stack {
        let mut msg = conversation::Message::new(
            "@zeno".to_string(),
            vec!["@human".to_string()],
            "Check this pane".to_string(),
        );
        msg.about_pane = pane.map(str::to_string);
        Stack {
            shown: vec![Banner {
                group: GroupKey { daemon: DaemonId::new("local"), group: "g".to_string() },
                shown: Shown::Message(BannerMessage::of(1, 1000, &msg)),
                held: false,
                picked: None,
                sent: None,
                waiting: None,
                replyable: false,
                called: BTreeMap::from([("p1".to_string(), "otter".to_string())]),
            }],
            folded: 0,
            oldest: None,
        }
    }

    #[test]
    fn banner_omits_about_pane_when_unreachable_and_names_it_when_reachable() {
        let stack = banner_about(Some("p1"));
        // Visible or hidden on an attached daemon: reachable with its callsign.
        let reachable = banners(&stack, |pane| (pane == "p1").then(|| "otter".to_string()));
        assert_eq!(reachable.shown[0].about_pane, "p1");
        assert_eq!(reachable.shown[0].about_pane_label, "otter");

        // Reachable with no mirror callsign yet: falls back to banner.named(pane).
        let named_from_group = banners(&stack, |pane| (pane == "p1").then(String::new));
        assert_eq!(named_from_group.shown[0].about_pane, "p1");
        assert_eq!(named_from_group.shown[0].about_pane_label, "otter");

        // Closed or on an unattached machine: seam leaves both fields empty (no dead button).
        let unreachable = banners(&stack, |_| None);
        assert!(unreachable.shown[0].about_pane.is_empty());
        assert!(unreachable.shown[0].about_pane_label.is_empty());

        // Banner with no about pane is unchanged.
        let plain = banners(&banner_about(None), |_| Some("otter".to_string()));
        assert!(plain.shown[0].about_pane.is_empty());
        assert!(plain.shown[0].about_pane_label.is_empty());
    }
}
