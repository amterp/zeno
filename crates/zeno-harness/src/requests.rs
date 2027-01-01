//! Requests spelled so a test reads as what it asks for, and the waits that go with them.

use std::cell::RefCell;

use proto::request::Service;
use proto::{pane_request, placement, session_request, tab_request};

use crate::control::{Asked, Control};
use crate::daemon::Daemon;
use crate::until::{PATIENCE, until, until_some, wait_over};
use zeno_daemon_proto as proto;

pub fn session(request: session_request::Request) -> Service {
    Service::Session(proto::SessionRequest { request: Some(request) })
}

/// The daemon-owned SSH forward once it reaches an answering remote daemon.
pub fn machine_link(control: &mut Control, name: &str) -> proto::MachineLinkInfo {
    until_some("the daemon to connect its SSH link", || {
        let answer =
            control.ask(session(session_request::Request::GetMachineLink(proto::GetMachineLink {
                name: name.to_string(),
                expected: None,
            })));
        match answer.answer.detail {
            Some(proto::answer::Detail::MachineLink(ready)) if !ready.local_socket.is_empty() => {
                Some(ready)
            }
            _ => None,
        }
    })
}

pub fn tab(request: tab_request::Request) -> Service {
    Service::Tab(proto::TabRequest { request: Some(request) })
}

pub fn pane(request: pane_request::Request) -> Service {
    Service::Pane(proto::PaneRequest { request: Some(request) })
}

pub fn snapshot_request() -> Service {
    session(session_request::Request::Snapshot(session_request::Snapshot {}))
}

pub fn subscribe_request() -> Service {
    session(session_request::Request::Subscribe(session_request::Subscribe::default()))
}

/// A subscription as a window on the daemon's own machine asks for it, attending: what wakes
/// the human.
pub fn attending_request() -> Service {
    session(session_request::Request::Subscribe(session_request::Subscribe {
        attends: true,
        ..session_request::Subscribe::default()
    }))
}

/// A subscription as a Zeno app asks for it, running the `core.` actions programs ask for:
/// attending, as one on the daemon's own machine does, or not, as one over ssh.
pub fn running_core_actions_request(attends: bool) -> Service {
    session(session_request::Request::Subscribe(session_request::Subscribe {
        attends,
        runs_core_actions: true,
        ..session_request::Subscribe::default()
    }))
}

/// What an app says came of a `core.` action it was handed.
pub fn core_action_ran(
    asked: u64,
    ending: proto::CoreActionEnding,
    reason: &str,
    stdout: &str,
) -> Service {
    session(session_request::Request::CoreActionRan(proto::CoreActionRan {
        asked,
        ending: ending.into(),
        reason: reason.to_string(),
        stdout: stdout.to_string(),
    }))
}

pub fn in_new_tab(tab: &str) -> proto::Placement {
    proto::Placement {
        r#where: Some(placement::Where::NewTab(placement::NewTab {
            floating: None,
            tab: tab.to_string(),
            label: None,
            hidden: false,
        })),
    }
}

/// A tab of its own that no view shows.
pub fn in_new_hidden_tab(tab: &str) -> proto::Placement {
    proto::Placement {
        r#where: Some(placement::Where::NewTab(placement::NewTab {
            floating: None,
            tab: tab.to_string(),
            label: None,
            hidden: true,
        })),
    }
}

/// Among the parent's other helpers, or in a new hidden tab `tab` called `label` when it has none.
pub fn among_helpers(tab: &str, label: &str) -> proto::Placement {
    proto::Placement {
        r#where: Some(placement::Where::Helpers(placement::Helpers {
            tab: tab.to_string(),
            label: Some(proto::Label { text: Some(label.to_string()), generation: 1 }),
        })),
    }
}

/// A create for a helper of `parent`.
pub fn helper(name: &str, parent: &str, placement: proto::Placement) -> pane_request::Create {
    pane_request::Create { parent: Some(parent.to_string()), ..create(name, placement) }
}

/// Closes a parent and lets its idle helpers close. Requires a daemon with a held clock.
pub fn close_with_idle_helpers(daemon: &Daemon, parent: &str, remember_parent: bool) {
    let mut control = daemon.connect();
    let retention = |minutes| {
        session(session_request::Request::SetReopenClosed(proto::SetReopenClosed { minutes }))
    };
    if !remember_parent {
        expect(&mut control, retention(0), proto::Outcome::Done);
    }
    expect(&mut control, close_request(parent), proto::Outcome::Done);
    if !remember_parent {
        expect(&mut control, retention(60), proto::Outcome::Done);
    }
    daemon.advance(std::time::Duration::from_secs(30));
    until(
        "each pane to come to rest",
        || snapshot(&mut control).panes.iter().all(|pane| pane.rest.is_some()),
        (),
    );
    daemon.advance(std::time::Duration::from_secs(20));
}

pub fn beside(pane: &str, side: proto::Side) -> proto::Placement {
    proto::Placement {
        r#where: Some(placement::Where::Beside(placement::Beside {
            floating: None,
            pane: pane.to_string(),
            side: side.into(),
            ratio: None,
            join_zoom: false,
        })),
    }
}

/// A create with nothing but a name and a place.
pub fn create(name: &str, placement: proto::Placement) -> pane_request::Create {
    pane_request::Create {
        pane: name.to_string(),
        placement: Some(placement),
        ..pane_request::Create::default()
    }
}

/// How big every pane's terminal is.
pub fn read_grids_request() -> Service {
    session(session_request::Request::ReadGrids(session_request::ReadGrids {}))
}

pub fn create_request(create: pane_request::Create) -> Service {
    pane(pane_request::Request::Create(create))
}

pub fn close_request(name: &str) -> Service {
    close_request_by(name, "")
}

/// A close the agent in pane `by` asked for, as `zeno pane close` from inside it does.
pub fn close_request_by(name: &str, by: &str) -> Service {
    pane(pane_request::Request::Close(pane_request::Close {
        pane: name.to_string(),
        by: by.to_string(),
        ..Default::default()
    }))
}

/// Asks and insists on an outcome, naming the reason when it differs.
#[track_caller]
pub fn expect(control: &mut Control, service: Service, outcome: proto::Outcome) -> Asked {
    let asked = control.ask(service);
    assert_eq!(
        asked.outcome(),
        outcome,
        "the daemon answered {:?}: {}",
        asked.outcome(),
        asked.answer.reason
    );
    asked
}

/// Makes a pane and insists it was made.
#[track_caller]
pub fn make(control: &mut Control, create: pane_request::Create) -> Asked {
    expect(control, create_request(create), proto::Outcome::Done)
}

pub fn snapshot(control: &mut Control) -> proto::Snapshot {
    match expect(control, snapshot_request(), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Snapshot(snapshot)) => snapshot,
        other => panic!("a snapshot request answered with {other:?}"),
    }
}

/// What agent detection makes of a pane, asked for now rather than left for it to publish.
pub fn capture(control: &mut Control, name: &str) -> proto::PaneCapture {
    let capture = pane_request::Capture { pane: name.to_string(), base: None };
    let asked =
        expect(control, pane(pane_request::Request::Capture(capture)), proto::Outcome::Done);
    match asked.answer.detail {
        Some(proto::answer::Detail::Capture(capture)) => capture,
        other => panic!("a capture answered with {other:?}"),
    }
}

/// Waits until the fake agent in a pane, typed `deaf`, has stopped reading with an empty prompt,
/// and the daemon has seen it read before that: without which input it leaves unread never makes
/// it stuck.
pub fn until_deaf(daemon: &Daemon, name: &str) {
    let mut control = daemon.connect();
    let heard = daemon.root().join("home/fake-agent-heard");
    until(
        &format!("{name}'s agent to read that it is to go deaf"),
        || {
            let heard = std::fs::read_to_string(&heard).unwrap_or_default();
            heard.lines().any(|line| line.starts_with("deaf "))
        },
        (),
    );
    // It records the line before it paints, and a prompt still showing the line refuses a send.
    until(
        &format!("{name}'s agent to empty its prompt"),
        || !read_text(&mut control, name, 0, 0).text.contains("PROBE-PROMPT> deaf "),
        (),
    );
    until_seen_reading(daemon, name);
}

/// Waits until the daemon has seen the program in a pane read, without which input it leaves unread
/// never makes it stuck.
pub fn until_seen_reading(daemon: &Daemon, name: &str) {
    let group =
        capture(&mut daemon.connect(), name).foreground_group.expect("a program runs there");
    let said = [
        "daemon.pane.seen_reading".to_string(),
        format!(r#""pane":"{name}""#),
        format!(r#""group":"{group}""#),
    ];
    let seen = || {
        let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
        log.lines().any(|line| said.iter().all(|said| line.contains(said)))
    };
    until(&format!("the daemon to see {name}'s program read"), seen, || {
        format!("its process group is {group}")
    });
}

/// A tab's tree as text: `[a|b .50]` for columns, `[a/b .50]` for rows, and `~x@devenv` for a
/// pane on another machine. [`tree`] reads the same text back.
pub fn shape(node: &proto::Node) -> String {
    match node.node.as_ref().expect("a node holds something") {
        proto::node::Node::Pane(name) => name.clone(),
        proto::node::Node::Foreign(foreign) => format!("~{}@{}", foreign.pane, foreign.daemon),
        proto::node::Node::Split(split) => {
            let divider = if split.axis() == proto::Axis::Columns { "|" } else { "/" };
            format!(
                "[{}{divider}{} {:.2}]",
                shape(split.first.as_ref().expect("a split has a first child")),
                shape(split.second.as_ref().expect("a split has a second child")),
                split.ratio
            )
        }
    }
}

/// The tree [`shape`] would print as `text`, for a test to send one a window would have worked
/// out. Panics on text it cannot read, since a test wrote it.
pub fn tree(text: &str) -> proto::Node {
    fn node(text: &str) -> (proto::Node, &str) {
        if let Some(rest) = text.strip_prefix('[') {
            let (first, rest) = node(rest);
            let (columns, rest) = match rest.chars().next() {
                Some('|') => (true, &rest[1..]),
                Some('/') => (false, &rest[1..]),
                other => panic!("a split in {text:?} has {other:?} where | or / goes"),
            };
            let (second, rest) = node(rest);
            let rest = rest.strip_prefix(' ').expect("a ratio follows a space");
            let end = rest.find(']').expect("a split ends with ]");
            let ratio: f32 = rest[..end].parse().expect("a ratio is a number");
            let axis = if columns { proto::Axis::Columns } else { proto::Axis::Rows };
            let split = proto::Split {
                axis: axis.into(),
                ratio,
                first: Some(Box::new(first)),
                second: Some(Box::new(second)),
            };
            (
                proto::Node { node: Some(proto::node::Node::Split(Box::new(split))) },
                &rest[end + 1..],
            )
        } else {
            let end = text.find(['|', '/', ' ', ']']).unwrap_or(text.len());
            let leaf = &text[..end];
            let node = match leaf.strip_prefix('~') {
                Some(foreign) => {
                    let (pane, daemon) = foreign.split_once('@').expect("~pane@daemon");
                    proto::node::Node::Foreign(proto::Foreign {
                        pane: pane.to_string(),
                        daemon: daemon.to_string(),
                    })
                }
                None => proto::node::Node::Pane(leaf.to_string()),
            };
            (proto::Node { node: Some(node) }, &text[end..])
        }
    }
    let (read, rest) = node(text);
    assert!(rest.is_empty(), "{rest:?} is left over after the tree in {text:?}");
    read
}

/// Writes `tab`'s whole tree, as a window that worked it out from generation `based_on` would.
pub fn set_tree_request(tab: &str, text: &str, generation: u64, based_on: u64) -> Service {
    set_zoomed_tree_request(tab, text, None, generation, based_on)
}

/// [`set_tree_request`], with `zoomed` filling the tab.
pub fn set_zoomed_tree_request(
    tab: &str,
    text: &str,
    zoomed: Option<&str>,
    generation: u64,
    based_on: u64,
) -> Service {
    self::tab(tab_request::Request::SetTree(tab_request::SetTree {
        floating: None,
        based_on_local_float_revision: 0,
        tab: tab.to_string(),
        root: Some(tree(text)),
        zoomed: zoomed.map(str::to_string),
        zoomed_panes: Vec::new(),
        generation,
        based_on,
    }))
}

/// At the pane's leaf of `text`, which is `tab`'s whole tree afterwards.
pub fn in_tree(tab: &str, text: &str, generation: u64, based_on: u64) -> proto::Placement {
    proto::Placement {
        r#where: Some(placement::Where::InTree(placement::InTree {
            zoomed_panes: Vec::new(),
            floating: None,
            based_on_local_float_revision: 0,
            tab: tab.to_string(),
            root: Some(tree(text)),
            generation,
            based_on,
            label: None,
            hidden: false,
            color: None,
        })),
    }
}

/// The shape of the tab named `tab`, from a fresh snapshot.
pub fn tab_shape(control: &mut Control, tab: &str) -> String {
    let snapshot = snapshot(control);
    let found = snapshot.tabs.iter().find(|candidate| candidate.tab == tab);
    shape(found.unwrap_or_else(|| panic!("no tab {tab} in {snapshot:?}")).root.as_ref().unwrap())
}

/// An event as `kind:name`, which is what most ordering assertions care about.
pub fn named(event: &proto::Event) -> String {
    use proto::event::Event as E;
    match event.event.as_ref().expect("an event holds something") {
        E::PaneOpened(opened) => format!("pane_opened:{}", opened.pane.as_ref().unwrap().pane),
        E::PaneChanged(changed) => format!("pane_changed:{}", changed.pane.as_ref().unwrap().pane),
        E::PaneClosed(closed) => format!("pane_closed:{}", closed.pane),
        E::TabOpened(opened) => format!("tab_opened:{}", opened.tab.as_ref().unwrap().tab),
        E::TabChanged(changed) => format!("tab_changed:{}", changed.tab.as_ref().unwrap().tab),
        E::TabClosed(closed) => format!("tab_closed:{}", closed.tab),
        E::SettingsChanged(_) => "settings_changed".to_string(),
        E::PaneEffect(effect) => format!("pane_effect:{}", effect.pane),
        E::PasteHeld(held) => format!("paste_held:{}", held.pane),
        E::Restored(restored) => format!("restored:{}", restored.lost_tabs.join(",")),
        E::Replaced(replaced) => format!("replaced:{}", replaced.daemon_version),
        E::HumanNotice(notice) => format!("human_notice:{}", notice.group),
        E::Stopping(_) => "stopping".to_string(),
        E::Asking(asking) => format!("asking:{}", asking.pane),
        E::Presence(_) => "presence".to_string(),
        E::Shown(_) => "shown".to_string(),
        E::CopiesChanged(_) => "copies_changed".to_string(),
        E::MessagingChanged(_) => "messaging_changed".to_string(),
        E::PluginActionsChanged(_) => "plugin_actions_changed".to_string(),
        E::WorkspaceChanged(changed) => {
            format!("workspace_changed:{}", changed.workspace.as_ref().unwrap().workspace_rev)
        }
    }
}

/// The name of each event, in order, without the built-in plugins publishing their actions: they do
/// that once they have loaded, which a busy machine can put off until any point of a test.
pub fn names(events: &[proto::Event]) -> Vec<String> {
    use proto::event::Event as E;
    events
        .iter()
        .filter(|event| !matches!(event.event, Some(E::PluginActionsChanged(_))))
        .map(named)
        .collect()
}

pub fn read_request(name: &str, first_row: u64, rows: u32) -> Service {
    pane(pane_request::Request::Read(pane_request::Read {
        pane: name.to_string(),
        first_row,
        rows,
        last: 0,
        turn: false,
        prompt: false,
    }))
}

/// A read of what the pane's agent printed in its last turn.
pub fn turn_request(name: &str) -> Service {
    pane(pane_request::Request::Read(pane_request::Read {
        pane: name.to_string(),
        turn: true,
        ..pane_request::Read::default()
    }))
}

/// A page of a pane's text, insisting it was read.
#[track_caller]
pub fn read_text(control: &mut Control, name: &str, first_row: u64, rows: u32) -> proto::PaneText {
    match expect(control, read_request(name, first_row, rows), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Text(text)) => text,
        other => panic!("a read answered with {other:?}"),
    }
}

/// What a pane's screen shows, for a failure to print: what a wait saw tells "the command never
/// ran" from "it ran and nothing recognised it". Says why instead when the read fails, since a
/// test that is already failing must not fail again here.
pub fn screen_text(control: &mut Control, name: &str) -> String {
    let answer = control.ask(read_request(name, 0, 0)).answer;
    match answer.detail {
        Some(proto::answer::Detail::Text(text)) => format!("its screen:\n{}", text.text.trim_end()),
        _ => format!("its screen could not be read: {}", answer.reason),
    }
}

/// Every row of a pane's text, once it contains `needle`.
pub fn until_text(control: &mut Control, name: &str, needle: &str) -> String {
    let shown = RefCell::new(String::new());
    let is_there = || {
        let text = read_text(control, name, 0, 0).text;
        let is_there = text.contains(needle);
        shown.replace(text);
        is_there
    };
    let what = format!("pane {name} to show {needle:?}");
    until(&what, is_there, || format!("it shows:\n{}", shown.borrow().trim_end()));
    shown.into_inner()
}

/// Events from a subscribed connection until `enough` says the ones gathered suffice.
///
/// Waiting for something a request on this connection started? Use [`events_until_from`]
/// with the request's events: the daemon can publish what the request started before it
/// answers, and those events arrive in [`Asked::events`], not here.
pub fn events_until(
    control: &mut Control,
    what: &str,
    enough: impl FnMut(&[proto::Event]) -> bool,
) -> Vec<proto::Event> {
    events_until_from(control, Vec::new(), what, enough)
}

/// [`events_until`], counting `heard` as already gathered: the events that arrived while a
/// request waited for its answer. A pane's program can print before its create is answered,
/// since the daemon starts the pane and answers under two holds of its lock, and a loaded
/// machine is where the publisher gets in between.
pub fn events_until_from(
    control: &mut Control,
    heard: Vec<proto::Event>,
    what: &str,
    mut enough: impl FnMut(&[proto::Event]) -> bool,
) -> Vec<proto::Event> {
    let began = std::time::Instant::now();
    let mut events = heard;
    while !enough(&events) {
        let left = PATIENCE.saturating_sub(began.elapsed());
        assert!(!left.is_zero(), "{what}: not within the suite's patience; heard {events:?}");
        if let Some(proto::control_message::Message::Event(event)) = control.next_message(left) {
            events.push(event);
        }
    }
    wait_over(what, began.elapsed(), PATIENCE);
    events
}

/// Makes pane `name` in a tab of its own running a loop that never ends, and returns its shell's
/// pid once the shell has said it. With `ignoring_the_hang_up`, the loop outlives its pane unless
/// something kills it; the pid is said only once the hang-up is ignored, so a test that ends the
/// pane straight after cannot end it before then.
pub fn pane_with_pid(control: &mut Control, name: &str, ignoring_the_hang_up: bool) -> i32 {
    let trap = if ignoring_the_hang_up { "trap '' HUP; " } else { "" };
    let create = pane_request::Create {
        command: Some(format!("{trap}echo pid=$$.; while :; do sleep 1; done")),
        ..create(name, in_new_tab(&format!("t-{name}")))
    };
    make(control, create);
    let text = until_text(control, name, "pid=");
    let at = text.rfind("pid=").expect("the text holds pid=") + 4;
    text[at..]
        .split('.')
        .next()
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("pane {name} did not say a pid: {text}"))
}
