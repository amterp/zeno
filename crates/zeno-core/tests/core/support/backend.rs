//! A daemon's world, as a case spells it.
//!
//! One reader, because more than one corpus describes a session and two readers would let
//! the same JSON mean two things - which is the failure the whole conformance arrangement
//! exists to prevent (`crates/conformance/src/lib.rs`).

use std::fmt::Write as _;

use serde_json::Value;
use zeno_core::AgentState;
use zeno_core::attention::HumanNotice;
use zeno_core::composition::{Daemon, Endpoint};
use zeno_core::mirror::backend::{
    AgentFacts, ClosedPane, CopyNode, LayoutNode, Pane, PaneId, PaneKind, Snapshot, SplitAxis, Tab,
    TabId,
};
use zeno_core::pane_type::{Content, PaneType};

pub(crate) fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// One attached daemon, as a line.
///
/// Here rather than in either driver because two corpora expect these strings - a config
/// file produces daemons and a composition holds them - and two renderings would let the
/// same line mean two things in two files.
pub(crate) fn describe_daemon(daemon: &Daemon) -> String {
    let mut line = daemon.id.to_string();
    match &daemon.endpoint {
        Endpoint::Local { socket_path } => {
            line.push_str(" local");
            if let Some(path) = socket_path {
                let _ = write!(line, "={path}");
            }
        }
        Endpoint::Ssh { host, options, socket_path } => {
            let _ = write!(line, " ssh={host}");
            if let Some(path) = socket_path {
                let _ = write!(line, " socket={path}");
            }
            if !options.is_empty() {
                let _ = write!(line, " options={}", options.join(" "));
            }
        }
    }
    line
}

pub(crate) fn optional(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// A daemon's snapshot: its tabs, each with its tree, and its panes. A pane's tab is whichever
/// tree names it, so a case does not say it twice.
pub(crate) fn read_snapshot(given: &Value) -> Snapshot {
    Snapshot {
        seq: given.get("seq").and_then(Value::as_u64).unwrap_or_default(),
        instance: given.get("instance").and_then(Value::as_u64).unwrap_or(1),
        tabs: collect(given, "tabs", read_tab),
        panes: collect(given, "panes", read_pane),
        restoring: given.get("restoring").and_then(Value::as_bool).unwrap_or(false),
        restored_from_file: given.get("restoredFromFile").and_then(Value::as_bool).unwrap_or(false),
        human: given
            .get("human")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(group, notice)| (group.clone(), read_human_notice(notice)))
            .collect(),
        closed: collect(given, "closed", read_closed),
        plugin_actions: Vec::new(),
        plugin_link_rules: None,
        workspace: None,
        home: given.get("home").and_then(Value::as_str).map(str::to_string),
    }
}

/// A closed pane its daemon remembers: `{ "id": "p2", "callsign": "otter", "untilMs": 60 }`.
pub(crate) fn read_closed(given: &Value) -> ClosedPane {
    let number = |key: &str| given.get(key).and_then(Value::as_u64).unwrap_or_default();
    ClosedPane {
        id: PaneId::new(text(given, "id")),
        tab: TabId::new(text(given, "tab")),
        callsign: text(given, "callsign"),
        label: given.get("label").and_then(Value::as_str).map(str::to_string),
        cwd: text(given, "cwd"),
        agent: given.get("agent").and_then(Value::as_str).map(str::to_string),
        resumes: given.get("resumes").and_then(Value::as_bool).unwrap_or(false),
        closed_at_ms: number("closedAtMs"),
        closing: None,
        until_ms: number("untilMs"),
        closed_with_parent: given.get("closedWithParent").and_then(Value::as_bool).unwrap_or(false),
        parent: None,
        conversation: None,
        former_placement: None,
    }
}

/// What waits for the human in one group: `{ "last": 5, "count": 1, "to_you": 1, "from": ["a"] }`,
/// and `"member": true` while the human is in it.
pub(crate) fn read_human_notice(given: &Value) -> HumanNotice {
    let number = |key: &str| given.get(key).and_then(Value::as_u64).unwrap_or_default();
    HumanNotice {
        first: number("first"),
        last: number("last"),
        count: number("count"),
        to_you: number("to_you"),
        from: collect(given, "from", |from| from.as_str().unwrap_or_default().to_string()),
        member: given.get("member").and_then(Value::as_bool).unwrap_or_default(),
        said: String::new(),
        helpers_of: None,
        answered: Vec::new(),
        target: None,
    }
}

fn collect<T>(given: &Value, key: &str, read: impl Fn(&Value) -> T) -> Vec<T> {
    given.get(key).and_then(Value::as_array).into_iter().flatten().map(read).collect()
}

/// A tab as a daemon sends it. `copy`, the daemon's whole tree in the text its harness prints
/// (`[a|~x@devenv 0.50]`), is given only for a tab spanning machines, and is `root` otherwise;
/// `copyZoomed` likewise, for a zoom on another machine's pane, and is `zoomed` otherwise.
pub(crate) fn read_tab(given: &Value) -> Tab {
    let root = read_node(given.get("root").unwrap_or(&Value::Null));
    let zoomed: Vec<_> = optional(given, "zoomed").map(PaneId::new).into_iter().collect();
    Tab {
        id: TabId::new(text(given, "id")),
        label: optional(given, "label"),
        generation: given.get("generation").and_then(Value::as_u64).unwrap_or_default(),
        color: zeno_core::color::TabColor {
            generation: given.get("colorGeneration").and_then(Value::as_u64).unwrap_or_default(),
            value: optional(given, "color"),
        },
        copy: zeno_core::mirror::backend::CopyLayout::tiled(
            optional(given, "copy").map_or_else(|| CopyNode::of(&root), |copy| read_copy(&copy)),
        ),
        root: Some(root),
        copy_zoomed: optional(given, "copyZoomed")
            .map_or_else(|| zoomed.clone(), |pane| vec![PaneId::new(pane)]),
        zoomed,
        hidden: given.get("hidden").and_then(Value::as_bool).unwrap_or_default(),
        local_float_revision: 0,
        layout_generation: given
            .get("layoutGeneration")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
    }
}

/// A daemon's whole tree, in the text its harness prints: `[a|b 0.50]` for columns, `[a/b 0.50]`
/// for rows, `~x@devenv` for another machine's pane.
pub(crate) fn read_copy(text: &str) -> CopyNode {
    fn node(text: &str) -> (CopyNode, &str) {
        if let Some(rest) = text.strip_prefix('[') {
            let (first, rest) = node(rest);
            let axis = match rest.chars().next() {
                Some('|') => SplitAxis::Columns,
                Some('/') => SplitAxis::Rows,
                other => panic!("a split in {text:?} has {other:?} where | or / goes"),
            };
            let (second, rest) = node(&rest[1..]);
            let rest = rest.strip_prefix(' ').expect("a ratio follows a space");
            let end = rest.find(']').expect("a split ends with ]");
            let ratio = rest[..end].parse().expect("a ratio is a number");
            let split =
                CopyNode::Split { axis, ratio, first: Box::new(first), second: Box::new(second) };
            (split, &rest[end + 1..])
        } else {
            let end = text.find(['|', '/', ' ', ']']).unwrap_or(text.len());
            let leaf = match text[..end].strip_prefix('~') {
                Some(foreign) => {
                    let (pane, daemon) = foreign.split_once('@').expect("~pane@daemon");
                    CopyNode::Foreign { pane: PaneId::new(pane), daemon: daemon.to_string() }
                }
                None => CopyNode::Own(PaneId::new(&text[..end])),
            };
            (leaf, &text[end..])
        }
    }
    let (read, rest) = node(text);
    assert!(rest.is_empty(), "{rest:?} is left over after the tree in {text:?}");
    read
}

fn read_kind(given: &Value) -> PaneKind<zeno_core::canvas::CanvasMetadata> {
    if let Some(canvas) = given.get("canvas") {
        use zeno_core::canvas::{CanvasInfo, CanvasKind, CanvasMetadata};
        PaneKind::Canvas(CanvasMetadata {
            info: CanvasInfo {
                revision: canvas["revision"].as_u64().expect("canvas revision"),
                kind: match canvas["kind"].as_str() {
                    Some("markdown") => CanvasKind::Markdown,
                    Some("html") => CanvasKind::Html,
                    Some("image") => CanvasKind::Image,
                    Some("url") => CanvasKind::Url,
                    _ => CanvasKind::Unknown,
                },
                title: text(canvas, "title"),
            },
            bytes: canvas["bytes"].as_u64().unwrap_or_default(),
            opened_by: optional(canvas, "openedBy").map(PaneId::new),
            daemon: String::new(),
        })
    } else if let Some(target) = given.get("conversation") {
        PaneKind::Conversation(zeno_core::attention::ConversationTarget {
            daemon: text(target, "daemon"),
            group: text(target, "group"),
        })
    } else if given.get("kind").is_some_and(Value::is_null) {
        PaneKind::Unknown
    } else if given.get("content").and_then(Value::as_str) == Some("rows") {
        PaneKind::Rows
    } else {
        PaneKind::Terminal
    }
}

pub(crate) fn read_pane(given: &Value) -> Pane {
    Pane {
        id: PaneId::new(text(given, "id")),
        quick_terminal: false,
        show_in_sidebar: given["show_in_sidebar"].as_bool(),
        window_float: None,
        window_float_rev: 0,
        kind: read_kind(given),
        pane_type: optional(given, "type")
            .map(|name| PaneType { name, source: PaneType::BUILTIN.to_string() })
            .or_else(|| read_kind(given).content().and_then(Content::builtin_type)),
        // Set by the mirror from the trees; a case never has to.
        tab: TabId::new(""),
        agent_state: AgentState::from_backend(&text(given, "agentState")),
        finished_unseen: given.get("finishedUnseen").and_then(Value::as_bool).unwrap_or_default(),
        agent: optional(given, "agent"),
        compactable: given.get("compactable").and_then(Value::as_bool).unwrap_or_default(),
        clearable: given.get("clearable").and_then(Value::as_bool).unwrap_or_default(),
        image_paste: given.get("image_paste").and_then(Value::as_bool).unwrap_or_default(),
        cwd: text(given, "cwd"),
        name: optional(given, "name"),
        color: optional(given, "color"),
        callsign: optional(given, "callsign"),
        former_names: Vec::new(),
        title: optional(given, "title"),
        command: optional(given, "command"),
        facts: given.get("facts").map(read_facts).unwrap_or_default(),
        reported: given.get("reported").and_then(Value::as_bool).unwrap_or_default(),
        unreadable: given.get("unreadable").and_then(Value::as_bool).unwrap_or_default(),
        prompt_covered_by: optional(given, "promptCoveredBy"),
        type_facts: zeno_core::pane_type::TypeFacts {
            title: optional(given, "typeTitle").unwrap_or_default(),
            ..Default::default()
        },
        wake_held: optional(given, "wakeHeld"),
        adapter: zeno_core::mirror::Adapter::default(),
        unread_input: given.get("unreadInput").map(|unread| zeno_core::mirror::UnreadInput {
            number: 1,
            bytes: unread
                .get("bytes")
                .and_then(Value::as_u64)
                .and_then(|bytes| u32::try_from(bytes).ok())
                .unwrap_or_default(),
            since_ms: unread.get("sinceMs").and_then(Value::as_u64).unwrap_or_default(),
            program: text(unread, "program"),
            pid: 0,
        }),
        asks: given.get("asks").map(|asks| zeno_core::mirror::PaneAsks {
            type_name: text(asks, "type"),
            title: text(asks, "title"),
            since_ms: asks.get("sinceMs").and_then(Value::as_u64).unwrap_or_default(),
        }),
        quiet: given.get("quiet").and_then(Value::as_bool).unwrap_or_default(),
        session: optional(given, "session"),
        resume: given.get("resume").map(|resume| zeno_core::mirror::Resume {
            command: collect(resume, "command", |word| word.as_str().unwrap_or_default().into()),
            uncarried: optional(resume, "uncarried"),
        }),
        compaction: match given.get("compaction").and_then(Value::as_str) {
            Some("queued") => zeno_core::mirror::PendingCompaction::Queued,
            Some("follow_up") => zeno_core::mirror::PendingCompaction::FollowUp,
            _ => zeno_core::mirror::PendingCompaction::Nothing,
        },
        thresholds: None,
        parent: optional(given, "parent").map(PaneId::new),
        parent_closed: false,
        state_since_ms: None,
        idle_since_ms: None,
        last_input_at_ms: None,
        context_generation: 0,
        episodes: Box::default(),
        state_source: "",
        program_status: zeno_core::mirror::ProgramStatuses::default(),
        decorations: Vec::new(),
        tags: collect(given, "tags", |tag| tag.as_str().unwrap_or_default().into()),
    }
}

fn read_facts(given: &Value) -> AgentFacts {
    AgentFacts {
        #[expect(clippy::cast_possible_truncation, reason = "a percentage, which an f32 holds")]
        context_used: given.get("contextUsed").and_then(Value::as_f64).map(|used| used as f32),
        context_tokens: given.get("contextTokens").and_then(Value::as_u64),
        context_window_tokens: given.get("contextWindowTokens").and_then(Value::as_u64),
        subagents: given
            .get("subagents")
            .and_then(Value::as_u64)
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or_default(),
        model: optional(given, "model"),
        effort: optional(given, "effort"),
        cost_usd: given.get("costUsd").and_then(Value::as_f64),
        other: given
            .get("other")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap_or_default().to_string()))
            .collect(),
        waiting: optional(given, "waiting"),
    }
}

/// A tree written the way a case reads best: a string is a pane, an object is a split.
///
/// The alternative - a `type` discriminant on every node - triples the size of a case for
/// no information, and these cases are meant to be read.
pub(crate) fn read_node(given: &Value) -> LayoutNode {
    if let Some(pane) = given.as_str() {
        return LayoutNode::Pane(PaneId::new(pane));
    }
    let axis = match text(given, "axis").as_str() {
        "columns" => SplitAxis::Columns,
        "rows" => SplitAxis::Rows,
        other => panic!("corpus case names a split axis the driver does not know: {other:?}"),
    };
    LayoutNode::Split {
        axis,
        ratio: ratio(given),
        first: Box::new(read_node(given.get("first").unwrap_or(&Value::Null))),
        second: Box::new(read_node(given.get("second").unwrap_or(&Value::Null))),
    }
}

/// JSON has one number type and a ratio is an `f32`, so narrowing is what reading one is.
///
/// Shared, because two corpora spell a ratio - a pane's split and a region's boundary - and
/// two readers would let the same number mean two things.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn ratio(given: &Value) -> f32 {
    given.get("ratio").and_then(Value::as_f64).unwrap_or(0.5) as f32
}
