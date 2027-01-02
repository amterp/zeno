//! The daemon's protocol in the core's words, and back.
//!
//! The one place the two vocabularies meet, so the core depends on no daemon crate (MIP-3,
//! section 11) and a change to either side is a change here.

use zeno_core::AgentState;
use zeno_core::attention::HumanNotice;
use zeno_core::config::{CursorStyle, Rgb, ShellMode};
use zeno_core::daemon_settings::{DaemonSettings, Palette};
use zeno_core::input::{InputEvent, KeyAction, MouseAction, MouseButton, OptionAsAlt};
use zeno_core::intent::{Branch, Side};
use zeno_core::link_rules::{
    LinkRule, PluginLayer, PluginLinkFailure, PluginLinkRule, PluginLinkRules,
};
use zeno_core::mirror::backend::{
    Adapter, AgentFacts, ClosedPane, CopyNode, Pane, PaneAsks, PaneId, PaneKind, PluginAction,
    PluginPaneUse, Progress, ProgressState, Resume, SplitAxis, Tab, TabId, UnreadInput,
};
use zeno_core::mirror::{BackendEvent, Restored, Snapshot};
use zeno_core::pane_type::{PaneType, TypeFacts, TypeNotice};
use zeno_daemon_proto::{self as proto, event, input_event, pane_effect};

pub mod messaging;
pub mod workspace;

/// A snapshot, with any tab whose tree will not read left out and counted.
pub fn snapshot(snapshot: proto::Snapshot) -> (Snapshot, usize) {
    let plugins = snapshot.plugin_actions.unwrap_or_default();
    let mut unreadable = 0;
    let tabs = snapshot
        .tabs
        .into_iter()
        .filter_map(|record| {
            let read = tab(record);
            unreadable += usize::from(read.is_none());
            read
        })
        .collect();
    let converted = Snapshot {
        seq: snapshot.seq,
        instance: snapshot.instance,
        restored_from_file: snapshot.restored_from_file,
        tabs,
        panes: snapshot.panes.into_iter().map(pane).collect(),
        restoring: snapshot.restoring,
        human: snapshot
            .human
            .into_iter()
            .map(|notice| (notice.group.clone(), human(notice)))
            .filter(|(_, notice)| notice.listed())
            .collect(),
        closed: snapshot.closed.into_iter().map(closed).collect(),
        plugin_actions: plugin_actions(plugins.actions),
        plugin_link_rules: plugins.link_rules.map(|rules| plugin_link_rules(*rules)),
        workspace: snapshot.workspace.map(workspace::read),
        home: snapshot.home,
    };
    (converted, unreadable)
}

/// Whether the daemon's run began with a restart, which starts every pane's programs anew, rather
/// than by taking over a running daemon's panes.
pub(crate) fn restarted(snapshot: &proto::Snapshot) -> bool {
    snapshot.restored_from_file || snapshot.restoring
}

const _: () = assert!(
    zeno_core::mirror::backend::CLOSED_PANES_KEPT == proto::CLOSED_PANES_KEPT,
    "the window keeps as many closed panes as a daemon remembers, and no more"
);

/// A closed pane its daemon remembers for a reopen.
pub fn closed(record: proto::ClosedPane) -> ClosedPane {
    use zeno_core::mirror::backend::ClosedPlacement;
    let former_placement = record
        .former_float
        .and_then(floating_pane)
        .map(|pane| ClosedPlacement::Floating {
            pane: pane.with_daemon(()),
            index: record.former_float_index as usize,
        })
        .or_else(|| record.former_tile.and_then(tile_location).map(ClosedPlacement::Tiled));
    ClosedPane {
        id: PaneId::new(record.pane),
        tab: TabId::new(record.tab),
        callsign: record.callsign,
        label: record.name,
        cwd: record.directory,
        agent: record.harness,
        resumes: record.resumes,
        closed_at_ms: record.closed_at_ms,
        closing: record.closing,
        until_ms: record.until_ms,
        closed_with_parent: record.closed_with_parent,
        parent: record.parent.map(PaneId::new),
        conversation: record.conversation.map(read_conversation),
        former_placement,
    }
}

/// What an event means to the mirror. None for one the mirror holds nothing about: a setting
/// changed, which this app sent; a clipboard a Mac does not have; a daemon handing over,
/// whose connection ends right after, which is what the follower acts on; and what the daemon
/// keeps of the human's attention, which a window works out for itself (`zeno_core::attention`).
pub fn event(event: proto::Event) -> Option<BackendEvent> {
    Some(match event.event? {
        event::Event::MessagingChanged(_) => BackendEvent::MessagingChanged,
        event::Event::PluginActionsChanged(plugins) => BackendEvent::PluginActionsChanged {
            actions: plugin_actions(plugins.actions),
            link_rules: plugins.link_rules.map(|rules| plugin_link_rules(*rules)),
        },
        event::Event::PaneOpened(opened) => BackendEvent::PaneOpened(pane(opened.pane?)),
        event::Event::PaneChanged(changed) => BackendEvent::PaneChanged(pane(changed.pane?)),
        event::Event::PaneClosed(gone) => {
            let closing = gone
                .closing
                .zip(gone.at_ms)
                .map(|(number, at_ms)| zeno_core::mirror::backend::Closing { number, at_ms });
            BackendEvent::PaneClosed(PaneId::new(gone.pane), gone.remembered.map(closed), closing)
        }
        event::Event::TabOpened(opened) => BackendEvent::TabOpened(tab(opened.tab?)?),
        event::Event::TabChanged(changed) => BackendEvent::TabChanged(tab(changed.tab?)?),
        event::Event::TabClosed(closed) => BackendEvent::TabClosed(TabId::new(closed.tab)),
        event::Event::Restored(restored) => BackendEvent::Restored(lost(restored)),
        event::Event::Stopping(_) => BackendEvent::Stopping,
        event::Event::PasteHeld(held) => {
            BackendEvent::PasteHeld { pane: PaneId::new(held.pane), text: held.text }
        }
        event::Event::PaneEffect(proto::PaneEffect { pane, effect: Some(effect) }) => {
            let pane = PaneId::new(pane);
            match effect {
                pane_effect::Effect::ClipboardWrite(write)
                    if write.clipboard() == proto::ClipboardKind::Standard =>
                {
                    BackendEvent::ClipboardWrite { pane, text: write.text }
                }
                // The selection and primary clipboards are X11's, and a Mac has neither.
                pane_effect::Effect::ClipboardWrite(_) => return None,
                pane_effect::Effect::Bell(_) => BackendEvent::Bell { pane },
                pane_effect::Effect::Notification(said) => {
                    BackendEvent::Notified { pane, title: said.title, body: said.body }
                }
                pane_effect::Effect::Progress(said) => {
                    BackendEvent::Progress { pane, progress: progress(&said) }
                }
            }
        }
        event::Event::SettingsChanged(_)
        | event::Event::PaneEffect(_)
        | event::Event::Replaced(_)
        | event::Event::Asking(_)
        | event::Event::Presence(_)
        | event::Event::Shown(_)
        | event::Event::CopiesChanged(_) => return None,
        event::Event::WorkspaceChanged(changed) => {
            BackendEvent::WorkspaceChanged(Box::new(workspace::read(changed.workspace?)))
        }
        event::Event::HumanNotice(notice) => {
            BackendEvent::HumanNotice { group: notice.group.clone(), notice: human(notice) }
        }
    })
}

fn plugin_link_rules(rules: proto::PluginLinkRules) -> PluginLinkRules {
    let converted = if rules.over_limit {
        Err("The workstation plugins registered more than 64 custom link rules.".to_string())
    } else {
        rules.rules.into_iter().map(plugin_link_rule).collect()
    };
    PluginLinkRules {
        generation: rules.generation,
        rules: converted,
        failures: rules
            .failures
            .into_iter()
            .map(|failure| PluginLinkFailure { plugin: failure.plugin, detail: failure.detail })
            .collect(),
    }
}

fn plugin_link_rule(rule: proto::PluginLinkRule) -> Result<PluginLinkRule, String> {
    let layer = match rule.layer() {
        proto::PluginSourceKind::Package => PluginLayer::Package,
        proto::PluginSourceKind::Local => PluginLayer::Local,
        proto::PluginSourceKind::User => PluginLayer::User,
        _ => return Err("A custom link rule came from an unsupported plugin layer.".to_string()),
    };
    let (url, action) = match rule.target {
        Some(proto::plugin_link_rule::Target::Url(url)) => (Some(url), None),
        Some(proto::plugin_link_rule::Target::Action(action)) => (None, Some(action)),
        None => (None, None),
    };
    let mut spec = LinkRule::new(rule.pattern, url, action, rule.preview).map_err(|why| {
        format!("Plugin `{}` link rule `{}` is invalid ({why}).", rule.plugin, rule.id)
    })?;
    if let Some(preview) = &rule.overlay_preview {
        use zeno_core::overlay::{self, Context, Limits, Scope};
        let context = Context {
            scope: Scope::LinkRule,
            features: overlay::RUNTIME,
            limits: &Limits::default(),
        };
        let draft = proto::overlay::link_preview_draft(preview);
        spec.overlay =
            Some(overlay::validate_link_preview(&draft, &context).map_err(|why| why.reason)?);
    }
    Ok(PluginLinkRule {
        plugin: rule.plugin,
        layer,
        id: rule.id,
        priority: rule.priority,
        rule: spec,
    })
}

fn plugin_actions(actions: Vec<proto::PluginActionSpec>) -> Vec<PluginAction> {
    use zeno_core::plugin_action::{ActionMenu, ActionRunOn};

    actions
        .into_iter()
        .filter_map(|action| {
            let pane = match action.pane() {
                proto::PluginPaneUse::None => PluginPaneUse::None,
                proto::PluginPaneUse::Optional => PluginPaneUse::Optional,
                proto::PluginPaneUse::Required => PluginPaneUse::Required,
                proto::PluginPaneUse::Unspecified => return None,
            };
            Some(PluginAction {
                interactive: action.interactive,
                id: action.id,
                title: action.title,
                pane,
                menus: action.menus.map_or_else(
                    || vec![ActionMenu::Omni],
                    |list| list.values.iter().filter_map(|name| ActionMenu::parse(name)).collect(),
                ),
                when: action.when.map(TryInto::try_into).transpose().ok()?,
                run_on: action.run_on.as_deref().and_then(ActionRunOn::parse).unwrap_or_default(),
            })
        })
        .collect()
}

/// What the daemon says waits for the human in one group (MIP-4, section 10; Fencil:
/// messaging-human-participant-and-home).
fn human(notice: proto::msg_answer::Notice) -> HumanNotice {
    HumanNotice {
        first: notice.first,
        last: notice.last,
        count: notice.count,
        to_you: notice.to_you,
        from: notice.from,
        member: notice.member,
        said: notice.said,
        helpers_of: notice.helpers_of,
        answered: notice.answered,
        target: notice.target.map(read_conversation),
    }
}

/// What a program says of its progress, or `None` once it takes it back.
fn progress(said: &pane_effect::Progress) -> Option<Progress> {
    let state = match said.state() {
        proto::ProgressState::Remove | proto::ProgressState::Unspecified => return None,
        proto::ProgressState::Set => ProgressState::Running,
        proto::ProgressState::Error => ProgressState::Error,
        proto::ProgressState::Indeterminate => ProgressState::Indeterminate,
        proto::ProgressState::Pause => ProgressState::Paused,
    };
    let percent = said.percent.map(|percent| u8::try_from(percent.min(100)).unwrap_or(100));
    Some(Progress { state, percent })
}

fn lost(restored: proto::Restored) -> Restored {
    Restored {
        lost_tabs: restored.lost_tabs.into_iter().map(TabId::new).collect(),
        lost_panes: restored.lost_panes.into_iter().map(PaneId::new).collect(),
        saving_stopped: restored.saving_stopped,
    }
}

fn pane_type(record: &proto::Pane) -> Option<PaneType> {
    let made_with = record.r#type.clone();
    made_with
        .map(|made_with| PaneType { name: made_with.name, source: made_with.source })
        .or_else(|| record.content()?.builtin_type())
}

pub fn pane(mut record: proto::Pane) -> Pane {
    let agent_state = record.agent_state();
    let pane_type = pane_type(&record);
    let adapter = match record.adapter() {
        proto::Adapter::Unsaid => Adapter::Unsaid,
        proto::Adapter::Reporting => Adapter::Reporting,
        proto::Adapter::Silent => Adapter::Silent,
        proto::Adapter::None => Adapter::None,
    };
    let compaction = record.queued_compaction();
    let thresholds = zeno_daemon_proto::compaction::read_applied(record.compaction.as_ref()).map(
        |(effective, nudge_withheld)| zeno_core::compaction::Applied { effective, nudge_withheld },
    );
    let program_status = record.program_status_view();
    let state_source = record.state_source().as_str();
    let episodes = Box::new(record.episodes());
    let type_facts = type_facts(&mut record);
    let facts = record.facts.unwrap_or_default();
    Pane {
        id: PaneId::new(record.pane),
        kind: pane_kind(record.kind),
        pane_type,
        // Which tab holds it is the tab trees' to say; the mirror sets it.
        tab: TabId::new(""),
        agent_state: match agent_state {
            proto::AgentState::Working => AgentState::Working,
            proto::AgentState::Blocked => AgentState::Blocked,
            proto::AgentState::Idle => AgentState::Idle,
            proto::AgentState::Unknown => AgentState::Unknown,
        },
        finished_unseen: record.finished_unseen,
        agent: record.harness,
        compactable: record.agent_compacts,
        clearable: record.agent_clears,
        image_paste: record.image_paste,
        cwd: record.directory,
        name: record.name,
        color: record.color,
        callsign: record.callsign,
        former_names: record.former_names,
        title: Some(record.title).filter(|title| !title.is_empty()),
        command: record.command,
        facts: AgentFacts {
            context_used: facts.context_used,
            context_tokens: facts.context_tokens,
            context_window_tokens: facts.context_window_tokens,
            subagents: facts.subagents,
            model: facts.model,
            effort: facts.effort,
            cost_usd: facts.cost_usd,
            other: facts.other.into_iter().collect(),
            waiting: facts.waiting,
        },
        reported: record.state_reported,
        unreadable: record.screen_unreadable,
        prompt_covered_by: record.prompt_covered_by,
        wake_held: record.wake_held,
        adapter,
        unread_input: record.unread_input.map(|unread| UnreadInput {
            number: unread.number,
            bytes: unread.bytes,
            since_ms: unread.since_ms,
            program: unread.program,
            pid: unread.pid,
        }),
        asks: record.asks.map(|asks| PaneAsks {
            type_name: asks.r#type,
            title: asks.title,
            since_ms: asks.since_ms,
        }),
        quiet: record.quiet,
        quick_terminal: record.quick_terminal,
        show_in_sidebar: record.show_in_sidebar,
        window_float: record.window_float.map(|over| zeno_core::window_float::FloatsOver {
            workstation: over.workstation_daemon,
            window: over.window_id,
        }),
        window_float_rev: record.window_float_rev,
        session: record.session,
        resume: record
            .resume
            .map(|resume| Resume { command: resume.command, uncarried: resume.uncarried }),
        compaction,
        thresholds,
        parent: record.parent.filter(|parent| !parent.is_empty()).map(PaneId::new),
        parent_closed: record.parent_closed,
        state_since_ms: record.state_since_ms,
        idle_since_ms: record.idle_since_ms,
        last_input_at_ms: record.last_input_at_ms,
        context_generation: record.context_generation,
        episodes,
        state_source,
        program_status,
        decorations: record.decorations.into_iter().map(pane_decoration).collect(),
        tags: record.tags.into_iter().map(|tag| tag.name).collect(),
        type_facts,
    }
}

fn pane_kind(kind: Option<proto::pane::Kind>) -> PaneKind<zeno_core::canvas::CanvasMetadata> {
    match kind {
        Some(proto::pane::Kind::Canvas(canvas)) => PaneKind::Canvas(canvas_metadata(canvas)),
        Some(proto::pane::Kind::Conversation(conversation)) => {
            PaneKind::Conversation(read_conversation(conversation))
        }
        Some(proto::pane::Kind::Terminal(_)) => PaneKind::Terminal,
        Some(proto::pane::Kind::Rows(_)) => PaneKind::Rows,
        None => PaneKind::Unknown,
    }
}

pub(crate) fn takes_all_keys(record: &proto::Pane) -> bool {
    matches!(record.kind, Some(proto::pane::Kind::Rows(_))) && !record.takes_text
}

fn type_facts(record: &mut proto::Pane) -> TypeFacts {
    TypeFacts {
        keys: std::mem::take(&mut record.type_keys),
        keys_in_rows: std::mem::take(&mut record.type_keys_in_rows),
        takes_all_keys: takes_all_keys(record),
        notice: record
            .type_notice
            .take()
            .map(|notice| TypeNotice { text: notice.text, fault: notice.fault }),
        restarts: record.type_restarts,
        title: std::mem::take(&mut record.type_title),
        takes_drops: record.takes_drops,
    }
}

fn pane_decoration(
    decoration: proto::PaneDecoration,
) -> zeno_core::mirror::backend::PaneDecoration {
    zeno_core::mirror::backend::PaneDecoration {
        plugin: decoration.plugin,
        key: decoration.key,
        kind: decoration.kind,
        text: decoration.text,
        tone: decoration.tone,
        progress_percent: decoration.progress_percent,
        color: decoration.color,
    }
}

pub(crate) fn conversation_target(
    target: zeno_core::attention::ConversationTarget,
) -> proto::ConversationTarget {
    proto::ConversationTarget { daemon: target.daemon, group: target.group }
}

fn read_conversation(
    conversation: proto::ConversationTarget,
) -> zeno_core::attention::ConversationTarget {
    zeno_core::attention::ConversationTarget {
        daemon: conversation.daemon,
        group: conversation.group,
    }
}

fn canvas_metadata(record: proto::Canvas) -> zeno_core::canvas::CanvasMetadata {
    use zeno_core::canvas::{CanvasInfo, CanvasMetadata};
    CanvasMetadata {
        info: CanvasInfo {
            revision: record.revision,
            kind: proto::canvas::kind(record.kind()),
            title: record.title,
        },
        bytes: record.bytes,
        opened_by: record.opened_by.filter(|id| !id.is_empty()).map(PaneId::new),
        daemon: record.daemon,
    }
}

/// A tab, or none when its tree does not read, which a daemon of this protocol never sends.
///
/// `root` and `zoomed` are this daemon's panes only: a pane on another machine (MIP-8, Fencil:
/// spanning-tab-replicated-tree-with-foreign-leaves) is left
/// out, its split giving way to its sibling, so every region still draws the panes its daemon
/// holds. `copy` and `copy_zoomed` keep the whole tree, for the merge.
pub fn tab(record: proto::Tab) -> Option<Tab> {
    let label = record.label.unwrap_or_default();
    let color = record.color.unwrap_or_default();
    let root = record.root.map(copy).map_or(Some(None), |root| root.map(Some))?;
    let stored = record.floating.unwrap_or_default();
    let floating = stored.panes.into_iter().map(floating_pane).collect::<Option<Vec<_>>>()?;
    let own = root.as_ref().and_then(CopyNode::own);
    if own.is_none() && floating.iter().all(|float| float.daemon.is_some()) {
        return None;
    }
    let float_edits =
        stored.local_edits.into_iter().map(|(pane, rev)| (PaneId::new(pane), rev)).collect();
    let copy = zeno_core::mirror::backend::CopyLayout { root, floating, float_edits };
    let copy_zoomed: Vec<_> =
        record.zoomed.into_iter().chain(record.zoomed_panes).map(PaneId::new).collect();
    Some(Tab {
        id: TabId::new(record.tab),
        label: label.text.filter(|text| !text.is_empty()),
        generation: label.generation,
        color: zeno_core::color::TabColor { generation: color.generation, value: color.value },
        zoomed: copy_zoomed
            .iter()
            .filter(|zoomed| own.as_ref().is_some_and(|root| root.panes().contains(zoomed)))
            .cloned()
            .collect(),
        root: own,
        hidden: record.hidden,
        copy,
        copy_zoomed,
        layout_generation: record.layout_generation,
        local_float_revision: record.local_float_revision,
    })
}

pub(crate) fn floating_pane(
    record: proto::FloatingPane,
) -> Option<zeno_core::floating::FloatingPane<Option<String>>> {
    use proto::floating_pane::Member;
    use zeno_core::floating::FloatingPane;

    let (pane, daemon) = match record.member? {
        Member::Pane(pane) => (pane, None),
        Member::Foreign(foreign) => (foreign.pane, Some(foreign.daemon)),
    };
    let bounds = floating_bounds(record.bounds?)?;
    let tiled = match record.tiled {
        Some(tiled) => Some(tile_location(tiled)?),
        None => None,
    };
    Some(FloatingPane {
        pane: PaneId::new(pane),
        daemon,
        bounds,
        minimized: record.minimized,
        tiled,
    })
}

fn tile_location(record: proto::TileLocation) -> Option<zeno_core::floating::TileLocation> {
    Some(zeno_core::floating::TileLocation {
        side: floating_side(record.side())?,
        neighbours: record.leaves.into_iter().map(PaneId::new).collect(),
        ratio: record.ratio,
    })
}

pub fn floating_bounds(record: proto::FloatingBounds) -> Option<zeno_core::floating::Bounds> {
    let proto::FloatingBounds { x_fraction, y_fraction, width_fraction, height_fraction } = record;
    let bounds =
        zeno_core::floating::Bounds { x_fraction, y_fraction, width_fraction, height_fraction };
    bounds.is_inside_tab().then_some(bounds)
}

fn floating_side(side: proto::Side) -> Option<Side> {
    match side {
        proto::Side::Left => Some(Side::Left),
        proto::Side::Right => Some(Side::Right),
        proto::Side::Up => Some(Side::Up),
        proto::Side::Down => Some(Side::Down),
        proto::Side::Unspecified => None,
    }
}

pub fn floating_record(layout: &zeno_core::mirror::backend::CopyLayout) -> proto::FloatingPanes {
    use proto::floating_pane::Member;

    let panes = layout
        .floating
        .iter()
        .map(|float| {
            let member = float.daemon.as_ref().map_or_else(
                || Member::Pane(float.pane.to_string()),
                |daemon| {
                    Member::Foreign(proto::Foreign {
                        pane: float.pane.to_string(),
                        daemon: daemon.clone(),
                    })
                },
            );
            let tiled = float.tiled.as_ref().map(|tiled| proto::TileLocation {
                leaves: tiled.neighbours.iter().map(ToString::to_string).collect(),
                side: match tiled.side {
                    Side::Left => proto::Side::Left,
                    Side::Right => proto::Side::Right,
                    Side::Up => proto::Side::Up,
                    Side::Down => proto::Side::Down,
                }
                .into(),
                ratio: tiled.ratio,
            });
            proto::FloatingPane {
                member: Some(member),
                bounds: Some(proto::floating::bounds_record(float.bounds)),
                minimized: float.minimized,
                tiled,
            }
        })
        .collect();
    let local_edits =
        layout.float_edits.iter().map(|(pane, rev)| (pane.to_string(), *rev)).collect();
    proto::FloatingPanes { panes, local_edits }
}

/// A tree a window worked out, as the daemon's protocol spells it.
pub fn copy_record(copy: &CopyNode) -> proto::Node {
    let node = match copy {
        CopyNode::Own(pane) => proto::node::Node::Pane(pane.to_string()),
        CopyNode::Foreign { pane, daemon } => proto::node::Node::Foreign(proto::Foreign {
            pane: pane.to_string(),
            daemon: daemon.clone(),
        }),
        CopyNode::Split { axis, ratio, first, second } => {
            proto::node::Node::Split(Box::new(proto::Split {
                axis: match axis {
                    SplitAxis::Columns => proto::Axis::Columns,
                    SplitAxis::Rows => proto::Axis::Rows,
                }
                .into(),
                ratio: *ratio,
                first: Some(Box::new(copy_record(first))),
                second: Some(Box::new(copy_record(second))),
            }))
        }
    };
    proto::Node { node: Some(node) }
}

/// The daemon's whole tree, other machines' panes included, or `None` for a tree that does not
/// read.
pub fn copy(given: proto::Node) -> Option<CopyNode> {
    Some(match given.node? {
        proto::node::Node::Pane(pane) => CopyNode::Own(PaneId::new(pane)),
        proto::node::Node::Foreign(foreign) => {
            CopyNode::Foreign { pane: PaneId::new(foreign.pane), daemon: foreign.daemon }
        }
        proto::node::Node::Split(split) => {
            let axis = match split.axis() {
                proto::Axis::Columns => SplitAxis::Columns,
                proto::Axis::Rows => SplitAxis::Rows,
                proto::Axis::Unspecified => return None,
            };
            CopyNode::Split {
                axis,
                ratio: split.ratio,
                first: Box::new(copy(*split.first?)?),
                second: Box::new(copy(*split.second?)?),
            }
        }
    })
}

pub fn side(side: Side) -> proto::Side {
    match side {
        Side::Left => proto::Side::Left,
        Side::Right => proto::Side::Right,
        Side::Up => proto::Side::Up,
        Side::Down => proto::Side::Down,
    }
}

pub fn branch(branch: Branch) -> proto::Branch {
    match branch {
        Branch::First => proto::Branch::First,
        Branch::Second => proto::Branch::Second,
    }
}

fn key_event(
    key: zeno_core::KeyEvent,
    option_as_alt: OptionAsAlt,
    key_code: fn(zeno_core::Key) -> u32,
) -> input_event::Key {
    input_event::Key {
        action: match key.action {
            KeyAction::Press => proto::KeyAction::Press,
            KeyAction::Release => proto::KeyAction::Release,
            KeyAction::Repeated => proto::KeyAction::Repeat,
        }
        .into(),
        key: key_code(key.key),
        mods: u32::from(key.modifiers.0),
        consumed_mods: u32::from(key.consumed_modifiers.0),
        text: key.text,
        unshifted_codepoint: key.unshifted_codepoint.map_or(0, u32::from),
        composing: key.is_composing,
        option_as_alt: match option_as_alt {
            OptionAsAlt::Never => proto::OptionAsAlt::Never,
            OptionAsAlt::Always => proto::OptionAsAlt::Always,
            OptionAsAlt::LeftOnly => proto::OptionAsAlt::Left,
            OptionAsAlt::RightOnly => proto::OptionAsAlt::Right,
        }
        .into(),
    }
}

/// An input event for one pane. `key_code` is libghostty's code for a key, which the caller
/// supplies from the library that has it.
pub fn input(
    pane: &PaneId,
    event: InputEvent,
    key_code: fn(zeno_core::Key) -> u32,
) -> proto::InputEvent {
    let watched = match &event {
        InputEvent::Key { key, .. } => key.action != KeyAction::Release,
        InputEvent::Bytes(bytes) => !bytes.is_empty(),
        InputEvent::Paste { text, .. } => !text.is_empty(),
        InputEvent::Reset => true,
        _ => false,
    };
    let sent_at_ns = watched.then(zeno_core::diagnostics::monotonic_now);
    let input = match event {
        InputEvent::Key { key, option_as_alt } => {
            input_event::Input::Key(key_event(key, option_as_alt, key_code))
        }
        InputEvent::TypeKey { chord } => {
            input_event::Input::TypeKey(input_event::TypeKey { chord })
        }
        InputEvent::ClearScreen { key, option_as_alt } => {
            input_event::Input::Perform(input_event::Perform {
                action: Some(input_event::perform::Action::ClearScreen(
                    input_event::perform::ClearScreen {},
                )),
                key: key.map(|key| key_event(key, option_as_alt, key_code)),
            })
        }
        InputEvent::Reset => input_event::Input::Perform(input_event::Perform {
            action: Some(input_event::perform::Action::Reset(input_event::perform::Reset {})),
            key: None,
        }),
        InputEvent::Paste { text, confirmed } => {
            input_event::Input::Paste(input_event::Paste { text, confirmed })
        }
        InputEvent::Send { text, keys, enter } => {
            input_event::Input::Send(input_event::Send { text, enter, keys })
        }
        InputEvent::Bytes(bytes) => input_event::Input::Perform(input_event::Perform {
            action: Some(input_event::perform::Action::Raw(bytes)),
            key: None,
        }),
        InputEvent::Wheel(wheel) => input_event::Input::Wheel(input_event::Wheel {
            dx: wheel.dx,
            dy: wheel.dy,
            precise: wheel.precise,
            momentum: u32::from(wheel.momentum),
            mods: u32::from(wheel.modifiers.0),
            x: wheel.x,
            y: wheel.y,
        }),
        InputEvent::Focus(focused) => input_event::Input::Focus(input_event::Focus { focused }),
        InputEvent::Mouse(mouse) => input_event::Input::Mouse(input_event::Mouse {
            action: match mouse.action {
                MouseAction::Press => proto::MouseAction::Press,
                MouseAction::Release => proto::MouseAction::Release,
                MouseAction::Motion => proto::MouseAction::Motion,
            }
            .into(),
            button: match mouse.button {
                MouseButton::None => proto::MouseButton::None,
                MouseButton::Left => proto::MouseButton::Left,
                MouseButton::Right => proto::MouseButton::Right,
                MouseButton::Middle => proto::MouseButton::Middle,
            }
            .into(),
            mods: u32::from(mouse.modifiers.0),
            x: mouse.x,
            y: mouse.y,
        }),
    };
    proto::InputEvent { pane: pane.to_string(), input: Some(input), sent_at_ns }
}

pub fn shell(settings: &DaemonSettings) -> proto::Shell {
    let mut shell = proto::Shell {
        command: settings.shell.command.clone(),
        ssh_env: settings.shell.ssh_env,
        ssh_terminfo: settings.shell.ssh_terminfo,
        sudo: settings.shell.sudo,
        command_done_after_seconds: settings.shell.command_done_after_seconds,
        ignore_commands: settings.shell.ignore_commands.clone(),
        ..proto::Shell::default()
    };
    shell.set_mode(match settings.shell.mode {
        ShellMode::Auto => proto::ShellMode::Default,
        ShellMode::Login => proto::ShellMode::Login,
        ShellMode::NonLogin => proto::ShellMode::NonLogin,
    });
    shell
}

pub fn palette(palette: &Palette) -> proto::Palette {
    let mut converted = proto::Palette {
        entries: palette.entries.iter().copied().map(rgb).collect(),
        foreground: rgb(palette.foreground),
        background: rgb(palette.background),
        cursor: palette.cursor.map(rgb),
        ..proto::Palette::default()
    };
    converted.set_scheme(if palette.dark {
        proto::ColorScheme::Dark
    } else {
        proto::ColorScheme::Light
    });
    converted
}

pub fn cursor(settings: &DaemonSettings) -> proto::Cursor {
    let mut cursor = proto::Cursor { blink: settings.cursor.blink, ..proto::Cursor::default() };
    cursor.set_style(match settings.cursor.style {
        None => proto::CursorStyle::Unspecified,
        Some(CursorStyle::Block) => proto::CursorStyle::Block,
        Some(CursorStyle::Bar) => proto::CursorStyle::Bar,
        Some(CursorStyle::Underline) => proto::CursorStyle::Underline,
        Some(CursorStyle::Hollow) => proto::CursorStyle::Hollow,
    });
    cursor
}

fn rgb(color: Rgb) -> u32 {
    u32::from_be_bytes([0, color.red, color.green, color.blue])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zeno_core::input::{
        Bindings, InputEvent, InputSink, Key, KeyEvent, NotSent, PaneInput, PaneInputSettings,
    };
    use zeno_core::mirror::Mirror;

    use super::*;

    #[derive(Debug)]
    struct Unsent;

    impl InputSink for Unsent {
        fn send(&self, _: &PaneId, _: InputEvent) -> Result<(), NotSent> {
            Ok(())
        }

        fn description(&self) -> &'static str {
            "nothing"
        }
    }

    fn effect(effect: pane_effect::Effect) -> Option<BackendEvent> {
        event(proto::Event {
            seq: 1,
            event: Some(event::Event::PaneEffect(proto::PaneEffect {
                pane: "p1".to_string(),
                effect: Some(effect),
            })),
        })
    }

    fn progress(state: proto::ProgressState, percent: Option<u32>) -> Option<BackendEvent> {
        let mut said = pane_effect::Progress { percent, ..Default::default() };
        said.set_state(state);
        effect(pane_effect::Effect::Progress(said))
    }

    /// A daemon that does not say which chords its rows have leaves the keypad's Enter as Return.
    #[test]
    fn a_record_says_whether_its_rows_keep_the_keypads_enter() {
        let stands_for_enter = |record: &proto::Pane| {
            let mut mirror = Mirror::new();
            let snapshot = proto::Snapshot { panes: vec![record.clone()], ..Default::default() };
            mirror.bootstrap(super::snapshot(snapshot).0);
            let settings = PaneInputSettings::default();
            let pane =
                PaneInput::new(PaneId::new("p1"), Arc::new(Unsent), &settings, Arc::default());
            mirror.keep_type_keys(&PaneId::new("p1"), pane.type_keys());
            KeyEvent::press(Key::NumpadEnter).stands_for_enter(
                &Bindings::default(),
                |_| false,
                Some(&pane),
            )
        };
        let older = proto::Pane {
            pane: "p1".into(),
            kind: Some(proto::pane::Kind::Rows(proto::Rows::default())),
            ..Default::default()
        };
        assert!(stands_for_enter(&older));
        let bound = proto::Pane { type_keys_in_rows: vec!["NumpadEnter".into()], ..older };
        assert!(!stands_for_enter(&bound));
    }

    #[test]
    fn a_tab_reaches_the_mirror_as_this_daemons_panes_only() {
        let leaf = |node: proto::node::Node| proto::Node { node: Some(node) };
        let split = |first: proto::Node, second: proto::Node| {
            leaf(proto::node::Node::Split(Box::new(proto::Split {
                axis: proto::Axis::Columns.into(),
                ratio: 0.5,
                first: Some(Box::new(first)),
                second: Some(Box::new(second)),
            })))
        };
        let foreign = |pane: &str| {
            leaf(proto::node::Node::Foreign(proto::Foreign {
                pane: pane.to_string(),
                daemon: "devenv".to_string(),
            }))
        };
        let own = |pane: &str| leaf(proto::node::Node::Pane(pane.to_string()));
        let record = proto::Tab {
            tab: "t1".to_string(),
            root: Some(split(split(own("a"), foreign("x")), own("b"))),
            zoomed: Some("x".to_string()),
            ..proto::Tab::default()
        };
        let tab = tab(record).expect("the tab reads");
        assert_eq!(tab.root.unwrap().to_string(), "columns(a, b@0.5)");
        assert_eq!(
            tab.copy.root.as_ref().unwrap().to_string(),
            "columns(columns(a, ~x@devenv@0.5), b@0.5)"
        );
        assert!(tab.zoomed.is_empty(), "a zoom on another machine's pane fills no region here");
        assert_eq!(tab.copy_zoomed, [PaneId::new("x")], "the merge still reads that zoom");
    }

    #[test]
    fn a_programs_effects_reach_the_mirror() {
        let pane = PaneId::new("p1");
        assert_eq!(
            effect(pane_effect::Effect::Bell(pane_effect::Bell {})),
            Some(BackendEvent::Bell { pane: pane.clone() })
        );
        let said = pane_effect::Notification { title: "build".into(), body: "passed".into() };
        assert_eq!(
            effect(pane_effect::Effect::Notification(said)),
            Some(BackendEvent::Notified {
                pane: pane.clone(),
                title: "build".into(),
                body: "passed".into()
            })
        );
        assert_eq!(
            progress(proto::ProgressState::Set, Some(140)),
            Some(BackendEvent::Progress {
                pane: pane.clone(),
                progress: Some(Progress { state: ProgressState::Running, percent: Some(100) }),
            }),
            "a percentage past the end is the end"
        );
        assert_eq!(
            progress(proto::ProgressState::Remove, None),
            Some(BackendEvent::Progress { pane, progress: None })
        );
    }
}
