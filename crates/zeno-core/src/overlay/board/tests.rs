use std::collections::BTreeMap;

use super::*;
use crate::overlay::spec::{Anchor, Body, MessageRef, Position, Side, Tone};

fn pane(name: &str) -> PaneRef {
    PaneRef { daemon: "laptop".into(), pane: name.into() }
}

fn hud(key: &str, generation: u64, text: &str) -> Publication {
    Publication {
        key: key.into(),
        generation,
        publisher: Publisher::Plugin { name: "build".into(), source: "user".into() },
        epoch: 1,
        spec: OverlaySpec {
            window: Some("window-1".into()),
            tab: None,
            anchor: Anchor {
                target: Target::Window,
                placement: Placement::Inside { position: Position::TopRight, inset_pt: 16.0 },
            },
            emphasis: Emphasis::None,
            observe: None,
            card: Some(Card {
                title: None,
                tone: Tone::Success,
                shortcut: None,
                body: Some(Body::Text(text.into())),
                actions: Vec::new(),
                choices: Vec::new(),
                composer: None,
                status: None,
            }),
            ttl_ms: None,
        },
        answerable: true,
    }
}

fn guide(key: &str, generation: u64, on: &str) -> Publication {
    let mut publication = hud(key, generation, "Select the row");
    publication.spec.window = None;
    publication.spec.anchor = Anchor {
        target: Target::SidebarRow(pane(on)),
        placement: Placement::Beside { side: Side::Right, gap_pt: 8.0 },
    };
    publication
}

/// Two windows: window-1 shows tabs t1 (active) and t2, holding p1 and p2; window-2 shows t3,
/// holding p3.
#[derive(Default)]
struct Workspace {
    tabs: BTreeMap<&'static str, (&'static str, bool)>,
    panes: BTreeMap<&'static str, &'static str>,
}

impl Workspace {
    fn two_windows() -> Workspace {
        Workspace {
            tabs: BTreeMap::from([
                ("t1", ("window-1", true)),
                ("t2", ("window-1", false)),
                ("t3", ("window-2", true)),
            ]),
            panes: BTreeMap::from([("p1", "t1"), ("p2", "t2"), ("p3", "t3")]),
        }
    }
}

impl Whereabouts for Workspace {
    fn has_window(&self, window: &str) -> bool {
        self.tabs.values().any(|(held, _)| *held == window)
    }
    fn window_of_tab(&self, tab: &str) -> Option<String> {
        self.tabs.get(tab).map(|(window, _)| (*window).to_string())
    }
    fn active_tab(&self, window: &str) -> Option<String> {
        self.tabs
            .iter()
            .find(|(_, (held, active))| *held == window && *active)
            .map(|(tab, _)| (*tab).to_string())
    }
    fn place_of(&self, pane: &PaneRef) -> Option<(String, String)> {
        let tab = self.panes.get(pane.pane.as_str())?;
        Some((self.window_of_tab(tab)?, (*tab).to_string()))
    }
}

fn shown(board: &Board, window: &str) -> Vec<u64> {
    board
        .project(&Workspace::two_windows())
        .windows
        .get(window)
        .map(|cards| cards.iter().map(|card| card.id.generation).collect())
        .unwrap_or_default()
}

#[test]
fn a_snapshot_then_ordered_changes_build_the_window_list() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 1, 1, vec![hud("build", 1, "compiling")]);
    assert!(board.upsert("laptop", 1, 2, hud("tests", 2, "14 passed")).changed);
    assert_eq!(shown(&board, "window-1"), [2, 1], "newest slot first");
    let withdrawn = board.withdraw("laptop", 1, 3, 1);
    assert_eq!(withdrawn.gone, [CardId { daemon: "laptop".into(), instance: 7, generation: 1 }]);
    assert_eq!(shown(&board, "window-1"), [2]);
}

#[test]
fn an_update_in_place_keeps_its_slot_in_the_queue() {
    let mut board = Board::default();
    board.snapshot(
        "laptop",
        7,
        1,
        1,
        vec![hud("build", 1, "compiling"), hud("tests", 2, "running")],
    );
    let replaced = board.upsert("laptop", 1, 2, hud("build", 3, "linking"));
    assert_eq!(replaced.gone.iter().map(|card| card.generation).collect::<Vec<_>>(), [1]);
    assert_eq!(shown(&board, "window-1"), [2, 3], "the build card stays behind the tests card");
}

#[test]
fn a_gap_hides_the_daemon_until_a_new_snapshot() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 1, 1, vec![hud("build", 1, "compiling")]);
    let skipped = board.upsert("laptop", 1, 3, hud("tests", 2, "running"));
    assert!(skipped.gap);
    assert!(shown(&board, "window-1").is_empty());
    assert!(
        board.upsert("laptop", 1, 4, hud("tests", 3, "running")).stale,
        "until it follows again"
    );

    board.snapshot("laptop", 7, 2, 1, vec![hud("tests", 3, "running")]);
    assert_eq!(shown(&board, "window-1"), [3]);
}

#[test]
fn a_change_from_an_older_stream_is_dropped() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 2, 1, Vec::new());
    let old = board.upsert("laptop", 1, 2, hud("build", 1, "compiling"));
    assert!(old.stale && !old.changed);
    assert!(shown(&board, "window-1").is_empty());
}

#[test]
fn a_restarted_daemon_ends_every_card_of_its_old_run() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 1, 1, vec![hud("build", 1, "compiling")]);
    let restarted = board.snapshot("laptop", 8, 1, 1, vec![hud("build", 1, "again")]);
    assert_eq!(restarted.gone, [CardId { daemon: "laptop".into(), instance: 7, generation: 1 }]);
    let card = &board.project(&Workspace::two_windows()).windows["window-1"][0];
    assert_eq!(card.id.instance, 8, "a new id, so no draft or credit carries over");
}

#[test]
fn a_detached_daemon_leaves_no_card() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 1, 1, vec![hud("build", 1, "compiling")]);
    assert_eq!(board.detach("laptop").len(), 1);
    assert!(board.is_empty());
}

#[test]
fn a_pane_overlay_goes_to_the_window_showing_the_pane() {
    let mut board = Board::default();
    board.snapshot("laptop", 7, 1, 1, vec![guide("blocked", 1, "p3")]);
    let projection = board.project(&Workspace::two_windows());
    let card = &projection.windows["window-2"][0];
    assert_eq!(card.target.id, "sidebar.row:laptop/p3");
    assert_eq!(card.layer, Layer::Guide);
    assert_eq!(card.provenance, "build on laptop");
}

#[test]
fn a_card_from_a_plugin_zeno_ships_names_no_publisher() {
    let provenance = |source: &str| {
        let mut card = guide("guide", 1, "p3");
        card.publisher = Publisher::Plugin { name: "tour".into(), source: source.into() };
        let mut board = Board::default();
        board.snapshot("laptop", 7, 1, 1, vec![card]);
        board.project(&Workspace::two_windows()).windows["window-2"][0].provenance.clone()
    };
    assert_eq!(provenance("builtin"), "");
    assert_eq!(provenance("user"), "tour on laptop", "somebody's own plugin of the same name");
}

#[test]
fn a_window_scoped_overlay_stays_behind_when_its_pane_moves() {
    let mut board = Board::default();
    let mut scoped = guide("blocked", 1, "p3");
    scoped.spec.window = Some("window-1".into());
    board.snapshot("laptop", 7, 1, 1, vec![scoped]);
    let projection = board.project(&Workspace::two_windows());
    assert_eq!(projection.windows["window-1"].len(), 1, "the shell reports its target gone there");
    assert!(!projection.windows.contains_key("window-2"));
}

#[test]
fn a_tab_scoped_overlay_is_away_while_its_tab_is_inactive() {
    let mut board = Board::default();
    let mut scoped = hud("step", 1, "Split right");
    scoped.spec.tab = Some("t2".into());
    board.snapshot("laptop", 7, 1, 1, vec![scoped]);
    let projection = board.project(&Workspace::two_windows());
    assert!(projection.windows.is_empty());
    assert_eq!(projection.away[0].1, Absence::TabInactive);
}

#[test]
fn an_overlay_naming_a_window_this_app_does_not_show_waits() {
    let mut board = Board::default();
    let mut elsewhere = hud("build", 1, "done");
    elsewhere.spec.window = Some("window-9".into());
    board.snapshot("laptop", 7, 1, 1, vec![elsewhere]);
    assert_eq!(board.project(&Workspace::two_windows()).away[0].1, Absence::NoWindow);
}

#[test]
fn a_link_card_is_hover_help_until_pinned() {
    let mut spec = hud("link", 1, "ZEN-1").spec;
    spec.anchor.target = Target::TerminalMatch { handle: Some("h".into()) };
    assert_eq!(layer_of(&spec, false), Layer::Hover);
    assert_eq!(layer_of(&spec, true), Layer::PinnedLink);
}

#[test]
fn two_connections_with_one_name_and_key_keep_both_cards() {
    let mut board = Board::default();
    let first = Publication {
        publisher: Publisher::Client { name: "ci".into() },
        epoch: 4,
        ..hud("status", 1, "building")
    };
    let second = Publication { epoch: 5, generation: 2, ..first.clone() };
    board.snapshot("laptop", 7, 1, 1, vec![first]);
    let applied = board.upsert("laptop", 1, 2, second);
    assert!(applied.gone.is_empty(), "the other connection's card stays");
    assert_eq!(shown(&board, "window-1"), [2, 1]);
}

#[test]
fn a_message_is_named_as_this_app_attached_its_daemon_once_that_is_known() {
    let mut publication = hud("k", 1, "Answer it");
    publication.spec.anchor = Anchor {
        target: Target::Message(MessageRef {
            daemon: "identity".into(),
            group: "review".into(),
            number: 4,
        }),
        placement: Placement::Beside { side: Side::Auto, gap_pt: 8.0 },
    };
    let mut board = Board::default();
    board.snapshot("laptop", 1, 1, 1, vec![publication]);
    assert!(board.rename_daemon("identity", "laptop"));
    let projection = board.project(&Workspace::two_windows());
    let target = &projection.windows["window-1"][0].target;
    assert_eq!(target.id, "message:laptop/review#4");
    let Target::Message(message) = &target.target else { panic!("{target:?}") };
    assert_eq!(message.banner_id(), "msg.laptop/review#4");
}
