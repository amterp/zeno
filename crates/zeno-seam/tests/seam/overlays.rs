//! Overlays a daemon publishes, through a window showing a real daemon's panes: what the window
//! is told, where the core places each card, what reaches the publisher, and which of a person's
//! gestures an observing card is credited with.
//!
//! The daemon's overlay stream is handed to the window directly (`zeno::testing::overlay_stream`)
//! and what the window sends back is recorded in place of the daemon, so these tests pin the
//! window's half. The panes, tabs, splits and focus are the real daemon's.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    BeginShellAction, ConfirmOverlayEffect, Event, HumanInput, HumanInvocation, LayoutOverlays,
    LinkMatchEnded, LinkMatchOverlay, LinkMatchStarted, OpenWindow, OverlayButtonRefused,
    OverlayConfirmedEffect, OverlayLayout, OverlayMeasuredCard, OverlayPresentation,
    OverlayPresented, OverlayRect, OverlayResponse, OverlayTargetGeometry, OverlayVisibility,
    OverlaysChanged, Request, Response, RunAction, Startup, event, link_match_overlay,
    overlay_response, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::overlay::{
    self, Draft, DraftAnchor, DraftBody, DraftButton, DraftCard, Features, Limits, Scope,
};
use zeno_daemon_proto as daemon_proto;
use zeno_daemon_proto::report_overlay::Report;
use zeno_harness::requests::{create, in_new_tab, make, until_text};
use zeno_harness::{Daemon, until};

const INSTANCE: u64 = 7;

fn from_the_socket(request: &Request) -> String {
    let replied = zeno::dispatch_from_socket(&request.encode_to_vec());
    match Response::decode(replied.as_slice()).unwrap().payload {
        Some(response::Payload::Failure(failure)) => failure.reason,
        other => panic!("the socket was answered {other:?}"),
    }
}

#[test]
fn the_socket_cannot_send_what_only_the_window_reports() {
    for payload in [
        request::Payload::LayoutOverlays(LayoutOverlays::default()),
        request::Payload::OverlayResponse(OverlayResponse::default()),
        request::Payload::ConfirmOverlayEffect(ConfirmOverlayEffect::default()),
        request::Payload::BeginShellAction(BeginShellAction { action: "core.omni_bar".into() }),
        request::Payload::LinkMatchOverlay(LinkMatchOverlay::default()),
    ] {
        let refused = from_the_socket(&Request::new(payload.clone()));
        assert!(refused.contains("come from the window"), "{payload:?}: {refused}");
    }
}

#[test]
fn the_socket_cannot_mark_a_request_as_a_persons_gesture() {
    let mut asked = Request::new(request::Payload::RunAction(RunAction {
        action: "core.split_right".into(),
        ..RunAction::default()
    }));
    asked.invocation =
        Some(HumanInvocation { id: "i1".into(), input: HumanInput::Keyboard.into() });
    let refused = from_the_socket(&asked);
    assert!(refused.contains("a person's own gesture"), "{refused}");
}

#[test]
fn a_snapshot_tells_the_window_its_cards_and_a_layout_places_them() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("blocked", 1, &guide(None))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    let card = &changed.cards[0];
    assert_eq!(card.id, card_id(1));
    assert_eq!(card.target, "sidebar.row:local/p1");
    assert_eq!(card.provenance, "", "Zeno ships the plugin");
    assert_eq!(changed.targets[0].pane_id, "p1");

    let placed = lay_out(&changed);
    let placement = &placed.placements[0];
    assert_eq!(placement.presentation(), OverlayPresentation::Shown);
    assert_eq!(placement.rect.as_ref().map(|rect| rect.x_pt), Some(208.0));
}

#[test]
fn a_press_during_a_replacement_counts_once_and_only_on_the_same_question() {
    let (_turn, _daemon) = window_on_one_pane();
    let card_with = |status: &str, title: &str| Draft {
        at: DraftAnchor {
            role: "sidebar.row".into(),
            daemon: Some("local".into()),
            pane: Some("p1".into()),
            side: Some("right".into()),
            ..DraftAnchor::default()
        },
        card: Some(DraftCard {
            title: Some(title.into()),
            status: Some(status.into()),
            actions: vec![DraftButton { id: "ok".into(), label: "Confirm".into() }],
            ..DraftCard::default()
        }),
        ..Draft::default()
    };

    snapshot(1, vec![publication("tour", 1, &card_with("waiting", "Delete the build folder?"))]);
    let first = until_changed(|changed| changed.cards.len() == 1);
    show(&first);

    // Only the status changes, so the question is the one the person read.
    stream_change(
        1,
        2,
        daemon_proto::overlay_stream::Change::Upsert(Box::new(publication(
            "tour",
            2,
            &card_with("ready", "Delete the build folder?"),
        ))),
    );
    let _second = until_changed(|changed| changed.cards.iter().any(|card| card.id == card_id(2)));

    // A press on gen 1 after gen 2 arrived counts on gen 2, and its repeat counts for nothing.
    assert_ok(&respond(first.revision, 1, overlay_response::Response::Button("ok".into())));
    assert_ok(&respond(first.revision, 1, overlay_response::Response::Button("ok".into())));
    let button_reports: Vec<(u64, String)> = zeno::testing::overlay_traffic()
        .reports
        .into_iter()
        .filter_map(|(_, report)| match report.report {
            Some(Report::Button(pressed)) => Some((report.generation, pressed.button)),
            _ => None,
        })
        .collect();
    assert_eq!(button_reports, vec![(2, "ok".to_string())]);

    // The same button under another question is one the person has not answered.
    for (generation, title) in [(3, "Delete the database?"), (4, "Delete the archive?")] {
        stream_change(
            1,
            generation,
            daemon_proto::overlay_stream::Change::Upsert(Box::new(publication(
                "tour",
                generation,
                &card_with("ready", title),
            ))),
        );
        until_changed(|changed| changed.cards.iter().any(|card| card.id == card_id(generation)));
    }
    assert!(is_failure(&respond(
        first.revision,
        3,
        overlay_response::Response::Button("ok".into()),
    )));
    assert!(
        zeno::testing::overlay_traffic()
            .reports
            .iter()
            .all(|(_, report)| !matches!(report.report, Some(Report::Button(_)))),
        "a press on one question was counted as the answer to another"
    );
}

#[test]
fn message_cards_stand_in_the_configured_corner_with_no_plugin_card_shown() {
    let (_turn, _daemon) = window_on_one_pane();
    let placed = layout_answer(message_layout(&["msg.a", "msg.b"]));
    let first = placed.placements[0].rect.expect("the first message is shown");
    let second = placed.placements[1].rect.expect("the second message is shown");
    assert_eq!((placed.placements[0].id.as_str(), first.x_pt, first.y_pt), ("msg.a", 612.0, 8.0));
    assert!(second.y_pt > first.y_pt + first.height_pt, "{second:?} stands below {first:?}");
}

#[test]
fn a_message_stack_moves_to_the_corner_the_config_names() {
    let (_turn, daemon) = window_on_one_pane();
    let config = daemon.zeno_config();
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str("\n[message_banners]\nposition = \"bottom_left\"\ninset_pt = 12\n");
    std::fs::write(&config, text).expect("the config file is written");
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    let placed = layout_answer(message_layout(&["msg.a"]));
    let rect = placed.placements[0].rect.expect("the message is shown");
    assert_eq!((rect.x_pt, rect.y_pt + rect.height_pt), (12.0, 788.0));
}

#[test]
fn a_card_whose_generation_ends_is_named_to_the_window_that_drew_it() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(
        1,
        vec![publication("blocked", 1, &guide(None)), publication("build", 2, &guide(None))],
    );
    until_changed(|changed| changed.cards.len() == 2);

    let replaced = publication("blocked", 3, &guide(None));
    stream_change(1, 2, daemon_proto::overlay_stream::Change::Upsert(Box::new(replaced)));
    let changed = until_changed(|changed| !changed.ended.is_empty());
    assert_eq!(changed.ended, [card_id(1)], "the live card is not ended");
    assert!(changed.cards.iter().any(|card| card.id == card_id(3)));

    let withdrawn = daemon_proto::OverlayWithdrawn { generation: 2, ..Default::default() };
    stream_change(1, 3, daemon_proto::overlay_stream::Change::Withdrawn(withdrawn));
    let changed = until_changed(|changed| changed.ended == [card_id(2)]);
    assert_eq!(changed.cards.len(), 1);
}

#[test]
fn a_card_naming_a_daemon_by_an_identity_learned_later_shows_once_it_is_learned() {
    let (_turn, _daemon) = window_on_one_pane();
    let mut named = guide(None);
    named.at.daemon = Some("dfar".into());
    snapshot(1, vec![publication("blocked", 1, &named)]);
    let last = CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last().cloned();
    assert!(last.as_ref().is_none_or(|changed| changed.cards.is_empty()), "{last:?}");

    zeno::testing::overlay_identity("local", "dfar");
    let changed = until_changed(|changed| changed.cards.len() == 1);
    assert_eq!(changed.targets[0].daemon_id, "local");
    assert_eq!(changed.cards[0].target, "sidebar.row:local/p1");
    assert_eq!(lay_out(&changed).placements[0].presentation(), OverlayPresentation::Shown);
}

#[test]
fn a_layout_of_an_older_revision_places_nothing() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("blocked", 1, &guide(None))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    let mut stale = layout_request(&changed);
    stale.revision = changed.revision + 1;
    let answered = layout_answer(stale);
    assert!(answered.placements.is_empty());
}

#[test]
fn a_gap_in_the_stream_hides_the_daemons_cards_and_follows_it_again() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("blocked", 1, &guide(None))]);
    until_changed(|changed| changed.cards.len() == 1);
    zeno::testing::overlay_stream(
        "local",
        INSTANCE,
        daemon_proto::OverlayStream {
            stream_epoch: 1,
            sequence: 3,
            change: Some(daemon_proto::overlay_stream::Change::Upsert(Box::new(publication(
                "build",
                2,
                &guide(None),
            )))),
        },
    );
    until_changed(|changed| changed.cards.is_empty());
    assert_eq!(zeno::testing::overlay_traffic().follows, ["local"]);
}

#[test]
fn what_the_person_does_with_a_card_reaches_its_publisher() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("blocked", 1, &guide(None))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);

    assert_ok(&respond(changed.revision, 1, presented(true)));
    assert_ok(&respond(changed.revision, 1, overlay_response::Response::Button("skip".into())));
    let told = reports();
    assert!(matches!(&told[0], Report::Visible(visible) if !visible.window.is_empty()), "{told:?}");
    assert!(matches!(&told[1], Report::Button(button) if button.button == "skip"), "{told:?}");

    let mut older = OverlayResponse {
        card: card_id(1),
        generation: 9,
        response: Some(overlay_response::Response::Button("skip".into())),
        ..OverlayResponse::default()
    };
    older.revision = 0;
    assert!(is_failure(&dispatch(request::Payload::OverlayResponse(older))));
    assert!(reports().is_empty(), "a response to another generation reaches nobody");
}

#[test]
fn an_observed_split_is_credited_once_for_a_persons_gesture() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);

    assert_made(&gesture("i1", split_right()));
    let applied = applied_reports();
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0].invocation, "i1");
    assert_eq!(applied[0].subject.as_ref().map(|pane| pane.pane.as_str()), Some("p1"));

    // The second click of a double click splits again and earns nothing.
    assert_made(&gesture("i2", split_right()));
    assert!(applied_reports().is_empty());
}

#[test]
fn a_split_nobody_gestured_is_never_credited() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);

    // From the window but without an invocation, as a restore or a script's echo arrives.
    assert_made(&dispatch(split_right()));
    assert!(applied_reports().is_empty());
}

#[test]
fn a_gesture_before_the_shell_draws_the_card_earns_nothing() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    // Placed, but the shell has not said it drew it: it may yet discard that layout.
    lay_out(&changed);
    assert_made(&gesture("i1", split_right()));
    assert!(applied_reports().is_empty(), "the card was never drawn");
}

#[test]
fn a_presentation_of_an_older_revision_shows_nothing() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    lay_out(&changed);
    assert_ok(&respond(changed.revision.wrapping_sub(1), 1, presented(true)));
    assert_made(&gesture("i1", split_right()));
    assert!(applied_reports().is_empty());
}

#[test]
fn a_gesture_in_a_second_window_earns_nothing() {
    let (_turn, daemon) = window_on_one_pane();
    let second = open_second_window(&daemon);
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);

    let mut elsewhere = Request::new(split_right()).for_window(second);
    elsewhere.invocation =
        Some(HumanInvocation { id: "i1".into(), input: HumanInput::Menu.into() });
    assert_made(&answer(&elsewhere));
    assert!(applied_reports().is_empty());
}

#[test]
fn a_card_its_app_may_no_longer_answer_credits_nothing() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);
    let revoked = daemon_proto::OverlayPublication {
        answerable: false,
        ..publication("guide", 1, &guide(Some("pane.split_right")))
    };
    zeno::testing::overlay_stream(
        "local",
        INSTANCE,
        daemon_proto::OverlayStream {
            stream_epoch: 1,
            sequence: 2,
            change: Some(daemon_proto::overlay_stream::Change::Upsert(Box::new(revoked))),
        },
    );
    until_changed(|changed| changed.cards.len() == 1 && !changed.cards[0].answerable);
    assert_made(&gesture("i1", split_right()));
    assert!(applied_reports().is_empty(), "another app answers it now");
}

#[test]
fn a_reconnected_daemons_cards_credit_nothing_until_shown_again() {
    let (_turn, _daemon) = window_on_one_pane();
    snapshot(1, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);

    zeno::testing::overlays_detached("local");
    until_changed(|changed| changed.cards.is_empty());
    snapshot(2, vec![publication("guide", 1, &guide(Some("pane.split_right")))]);
    until_changed(|changed| changed.cards.len() == 1);
    assert_made(&gesture("i1", split_right()));
    assert!(applied_reports().is_empty(), "nothing is visible until the shell lays it out again");
}

#[test]
fn the_omni_bar_is_credited_only_once_the_shell_confirms_it_in_the_same_window() {
    let (_turn, daemon) = window_on_one_pane();
    let second = open_second_window(&daemon);
    snapshot(1, vec![publication("guide", 1, &guide(Some("omni_bar.opened")))]);
    let changed = until_changed(|changed| changed.cards.len() == 1);
    show(&changed);

    assert_ok(&gesture(
        "i1",
        request::Payload::BeginShellAction(BeginShellAction { action: "core.omni_bar".into() }),
    ));
    assert!(applied_reports().is_empty(), "begun, not yet confirmed");
    let confirm = |invocation: &str| {
        dispatch(request::Payload::ConfirmOverlayEffect(ConfirmOverlayEffect {
            effect: OverlayConfirmedEffect::OmniBarOpened.into(),
            invocation: invocation.into(),
        }))
    };
    assert_ok(&confirm("never-begun"));
    assert!(applied_reports().is_empty());
    let from_elsewhere =
        Request::new(request::Payload::ConfirmOverlayEffect(ConfirmOverlayEffect {
            effect: OverlayConfirmedEffect::OmniBarOpened.into(),
            invocation: "i1".into(),
        }))
        .for_window(second);
    let _ = answer(&from_elsewhere);
    assert!(applied_reports().is_empty(), "another window cannot confirm it");
    assert_ok(&confirm("i1"));
    assert_eq!(applied_reports().len(), 1);
    assert_ok(&confirm("i1"));
    assert!(applied_reports().is_empty(), "confirmed once");
}

#[test]
fn a_link_match_against_old_rules_is_refused_and_ending_an_unknown_one_is_quiet() {
    let (_turn, _daemon) = window_on_one_pane();
    let started = dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: "h1".into(),
        change: Some(link_match_overlay::Change::Started(LinkMatchStarted {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            revision: 999,
            rule: "issue".into(),
            matched: None,
        })),
    }));
    assert!(is_failure(&started), "{started:?}");
    assert_ok(&dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: "h1".into(),
        change: Some(link_match_overlay::Change::Ended(LinkMatchEnded::default())),
    })));
}

// --- the window and its daemon -------------------------------------------------------------

static CHANGED: Mutex<Vec<OverlaysChanged>> = Mutex::new(Vec::new());
static LAST_WINDOW: Mutex<String> = Mutex::new(String::new());
static REFUSED: Mutex<Vec<(String, OverlayButtonRefused)>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::OverlaysChanged(changed)) => {
            *LAST_WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = event.window;
            CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(changed);
        }
        Some(event::Payload::OverlayButtonRefused(refused)) => {
            REFUSED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((event.window, refused));
        }
        _ => {}
    }
}

/// A window showing the daemon's one pane, p1, with overlay traffic recorded.
fn window_on_one_pane() -> (zeno::testing::Turn, Daemon) {
    let turn = zeno::testing::fresh_session();
    CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    LAST_WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    REFUSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    zeno::testing::record_overlay_traffic();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    (turn, daemon)
}

fn open_second_window(daemon: &Daemon) -> String {
    let opened = dispatch(request::Payload::OpenWindow(OpenWindow {
        state_path: daemon.root().join("window-2.json").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }));
    let Some(response::Payload::Opened(opened)) = opened.payload else {
        panic!("opening a second window answered {opened:?}");
    };
    opened.window
}

fn until_changed(holds: impl Fn(&OverlaysChanged) -> bool) -> OverlaysChanged {
    let last = || CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last().cloned();
    until(
        "the window to be told its overlays",
        || last().is_some_and(|changed| holds(&changed)),
        || format!("it was last told {:?}", last()),
    );
    last().expect("checked above")
}

fn card_id(generation: u64) -> String {
    overlay::CardId { daemon: "local".into(), instance: INSTANCE, generation }.to_string()
}

/// A guide beside p1's row in the agent list.
fn guide(observe: Option<&str>) -> Draft {
    Draft {
        at: DraftAnchor {
            role: "sidebar.row".into(),
            daemon: Some("local".into()),
            pane: Some("p1".into()),
            side: Some("right".into()),
            ..DraftAnchor::default()
        },
        observe: observe.map(str::to_string),
        card: Some(DraftCard {
            body: Some(DraftBody { text: Some("Select the row".into()), markdown: None }),
            actions: vec![DraftButton { id: "skip".into(), label: "Skip".into() }],
            ..DraftCard::default()
        }),
        ..Draft::default()
    }
}

fn publication(key: &str, generation: u64, draft: &Draft) -> daemon_proto::OverlayPublication {
    let limits = Limits::default();
    let context =
        overlay::Context { scope: Scope::Workstation, features: Features::all(), limits: &limits };
    let spec = overlay::validate(key, draft, &context).expect("a valid overlay");
    daemon_proto::OverlayPublication {
        key: key.into(),
        generation,
        publisher: Some(daemon_proto::OverlayPublisher {
            identity: Some(daemon_proto::overlay_publisher::Identity::Plugin(
                daemon_proto::OverlayPlugin { name: "tour".into(), source: "builtin".into() },
            )),
            epoch: 1,
        }),
        spec: Some(daemon_proto::overlay::to_wire(&spec)),
        answerable: true,
    }
}

fn snapshot(epoch: u64, publications: Vec<daemon_proto::OverlayPublication>) {
    zeno::testing::overlay_stream(
        "local",
        INSTANCE,
        daemon_proto::OverlayStream {
            stream_epoch: epoch,
            sequence: 1,
            change: Some(daemon_proto::overlay_stream::Change::Snapshot(
                daemon_proto::OverlaySnapshot { publications },
            )),
        },
    );
}

fn stream_change(epoch: u64, sequence: u64, change: daemon_proto::overlay_stream::Change) {
    zeno::testing::overlay_stream(
        "local",
        INSTANCE,
        daemon_proto::OverlayStream { stream_epoch: epoch, sequence, change: Some(change) },
    );
}

/// A layout pass with every target visible as p1's row and every card measured.
fn layout_request(changed: &OverlaysChanged) -> LayoutOverlays {
    LayoutOverlays {
        revision: changed.revision,
        layout_epoch: 1,
        safe_rect: Some(OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: 1000.0, height_pt: 800.0 }),
        targets: changed
            .targets
            .iter()
            .map(|target| OverlayTargetGeometry {
                id: target.id.clone(),
                visibility: OverlayVisibility::Visible.into(),
                visible_rect: Some(OverlayRect {
                    x_pt: 0.0,
                    y_pt: 100.0,
                    width_pt: 200.0,
                    height_pt: 24.0,
                }),
                pane_body_rect: None,
            })
            .collect(),
        measured: changed
            .cards
            .iter()
            .map(|card| OverlayMeasuredCard {
                id: card.id.clone(),
                width_pt: 240.0,
                height_pt: 80.0,
            })
            .collect(),
        backing_scale: 2.0,
        ..LayoutOverlays::default()
    }
}

/// A layout pass of a window that has no plugin card and draws `ids` as message cards.
fn message_layout(ids: &[&str]) -> LayoutOverlays {
    LayoutOverlays {
        layout_epoch: 1,
        safe_rect: Some(OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: 1000.0, height_pt: 800.0 }),
        measured: ids
            .iter()
            .map(|id| OverlayMeasuredCard { id: (*id).into(), width_pt: 380.0, height_pt: 120.0 })
            .collect(),
        backing_scale: 2.0,
        message_cards: ids.iter().map(|id| (*id).to_string()).collect(),
        ..LayoutOverlays::default()
    }
}

fn layout_answer(asked: LayoutOverlays) -> OverlayLayout {
    match dispatch(request::Payload::LayoutOverlays(asked)).payload {
        Some(response::Payload::OverlayLayout(layout)) => layout,
        other => panic!("a layout pass was answered {other:?}"),
    }
}

fn lay_out(changed: &OverlaysChanged) -> OverlayLayout {
    let placed = layout_answer(layout_request(changed));
    assert!(
        placed
            .placements
            .iter()
            .all(|placement| placement.presentation() == OverlayPresentation::Shown),
        "{placed:?}"
    );
    placed
}

fn respond(revision: u64, generation: u64, response: overlay_response::Response) -> Response {
    dispatch(request::Payload::OverlayResponse(OverlayResponse {
        card: card_id(generation),
        generation,
        revision,
        response: Some(response),
    }))
}

fn presented(visible: bool) -> overlay_response::Response {
    overlay_response::Response::Presented(OverlayPresented {
        visible,
        because: OverlayVisibility::Unspecified.into(),
    })
}

/// Lays the window's cards out and reports them drawn, as the shell does once it mounts them.
fn show(changed: &OverlaysChanged) {
    lay_out(changed);
    for card in &changed.cards {
        assert_ok(&respond(changed.revision, card.generation, presented(true)));
    }
}

fn split_right() -> request::Payload {
    request::Payload::RunAction(RunAction {
        action: "core.split_right".into(),
        pane: "p1".into(),
        daemon_id: "local".into(),
        ..RunAction::default()
    })
}

/// `payload` as a person's keystroke sends it.
fn gesture(invocation: &str, payload: request::Payload) -> Response {
    let mut asked = Request::new(payload);
    asked.invocation =
        Some(HumanInvocation { id: invocation.into(), input: HumanInput::Keyboard.into() });
    answer(&asked)
}

fn reports() -> Vec<Report> {
    zeno::testing::overlay_traffic()
        .reports
        .into_iter()
        .filter_map(|(_, report)| report.report)
        .collect()
}

fn applied_reports() -> Vec<daemon_proto::OverlayApplied> {
    reports()
        .into_iter()
        .filter_map(|report| match report {
            Report::Applied(applied) => Some(applied),
            _ => None,
        })
        .collect()
}

fn assert_made(response: &Response) {
    assert!(
        matches!(response.payload, Some(response::Payload::Made(_) | response::Payload::Ok(_))),
        "the split answered {response:?}"
    );
}

fn is_failure(response: &Response) -> bool {
    matches!(response.payload, Some(response::Payload::Failure(_)))
}

fn dispatch(payload: request::Payload) -> Response {
    answer(&Request::new(payload))
}

fn answer(request: &Request) -> Response {
    let reply = zeno::dispatch(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

#[test]
fn delayed_button_refusal_survives_snapshot_replacement_removal_and_restart() {
    let (_turn, _daemon) = window_on_one_pane();
    let take_refused =
        || std::mem::take(&mut *REFUSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner));

    let draft_with = |label: &str| {
        let mut draft = guide(None);
        draft.card.as_mut().expect("guide has card").actions =
            vec![DraftButton { id: "skip".into(), label: label.into() }];
        draft
    };

    // Publish generation 1 on INSTANCE.
    snapshot(1, vec![publication("step", 1, &draft_with("Skip"))]);
    until_changed(|changed| changed.cards.iter().any(|card| card.id == card_id(1)));
    let window = LAST_WINDOW.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(!window.is_empty());

    // Replace via a refollow Snapshot (generation 2, same INSTANCE, different button label).
    snapshot(2, vec![publication("step", 2, &draft_with("Cancel"))]);
    until_changed(|changed| changed.cards.iter().any(|card| card.id == card_id(2)));

    // A delayed refusal for generation 1 must arrive in `window` pointing at live replacement gen 2.
    zeno::testing::overlay_button_refused(
        &window,
        "local",
        INSTANCE,
        1,
        "skip",
        "the card changed before your press arrived",
    );
    let after_snapshot = take_refused();
    assert_eq!(after_snapshot.len(), 1);
    assert_eq!(after_snapshot[0].0, window);
    assert_eq!(after_snapshot[0].1.card, card_id(2));

    // Withdraw generation 2 completely: a delayed refusal must still reach `window`.
    stream_change(
        2,
        2,
        daemon_proto::overlay_stream::Change::Withdrawn(daemon_proto::OverlayWithdrawn {
            generation: 2,
            reason: 0,
        }),
    );
    until_changed(|changed| changed.cards.is_empty());

    zeno::testing::overlay_button_refused(
        &window,
        "local",
        INSTANCE,
        2,
        "skip",
        "the card changed before your press arrived",
    );
    let after_remove = take_refused();
    assert_eq!(after_remove.len(), 1);
    assert_eq!(after_remove[0].0, window);
    assert_eq!(after_remove[0].1.card, card_id(2));

    // Restart daemon (INSTANCE + 1) reusing generation 1: a delayed refusal for INSTANCE gen 1
    // must NOT target the new daemon instance's card.
    let next_instance = INSTANCE + 1;
    let restarted_id =
        overlay::CardId { daemon: "local".into(), instance: next_instance, generation: 1 }
            .to_string();
    zeno::testing::overlay_stream(
        "local",
        next_instance,
        daemon_proto::OverlayStream {
            stream_epoch: 1,
            sequence: 1,
            change: Some(daemon_proto::overlay_stream::Change::Snapshot(
                daemon_proto::OverlaySnapshot {
                    publications: vec![publication("step", 1, &draft_with("Fresh"))],
                },
            )),
        },
    );
    until_changed(|changed| changed.cards.iter().any(|card| card.id == restarted_id));

    zeno::testing::overlay_button_refused(
        &window,
        "local",
        INSTANCE,
        1,
        "skip",
        "the card changed before your press arrived",
    );
    let after_restart = take_refused();
    assert_eq!(after_restart.len(), 1);
    assert_eq!(after_restart[0].0, window);
    assert_ne!(after_restart[0].1.card, restarted_id);
}
