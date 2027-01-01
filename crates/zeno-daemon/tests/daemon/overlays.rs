use std::time::Duration;

use proto::control_message::Message;
use proto::overlay_request::Request;
use proto::overlay_stream::Change;
use proto::report_overlay::Report;
use zeno_core::overlay::{Feature, Features, Limits, RUNTIME};

use crate::support::*;

fn overlay(request: Request) -> proto::request::Service {
    proto::request::Service::Overlay(proto::OverlayRequest { request: Some(request) })
}

fn spec(title: &str) -> proto::OverlaySpec {
    proto::OverlaySpec {
        window: Some("window-1".into()),
        at: Some(proto::OverlayAnchor {
            role: proto::OverlayRole::Window.into(),
            position: proto::OverlayPosition::TopRight.into(),
            ..Default::default()
        }),
        card: Some(proto::OverlayCard { title: Some(title.into()), ..Default::default() }),
        ..Default::default()
    }
}

fn put(key: &str, spec: proto::OverlaySpec) -> proto::request::Service {
    overlay(Request::Put(proto::PutOverlay { key: key.into(), spec: Some(spec) }))
}

fn subscribe(control: &mut Control, features: Features, local: bool) -> proto::Snapshot {
    let asked = control.ask(session(proto::session_request::Request::Subscribe(
        proto::session_request::Subscribe {
            attends: local,
            runs_core_actions: true,
            overlay_features: features.to_wire(),
            ..Default::default()
        },
    )));
    match asked.answer.detail {
        Some(proto::answer::Detail::Snapshot(snapshot)) => snapshot,
        other => panic!("expected a snapshot, got {other:?}"),
    }
}

fn next(control: &mut Control) -> Message {
    control.next_message(zeno_harness::PATIENCE).expect("the daemon responds")
}

fn stream(control: &mut Control) -> proto::OverlayStream {
    loop {
        match next(control) {
            Message::Overlays(stream) => return stream,
            Message::Event(_) => {}
            other => panic!("expected an overlay stream, got {other:?}"),
        }
    }
}

fn follow(control: &mut Control, foreground: bool) -> proto::OverlayStream {
    let id = control.send(overlay(Request::Follow(proto::FollowOverlays { foreground })));
    let snapshot = stream(control);
    assert_eq!(snapshot.sequence, 1);
    assert!(matches!(snapshot.change, Some(Change::Snapshot(_))));
    match next(control) {
        Message::Answer(answer) => {
            assert_eq!(answer.id, id);
            assert_eq!(answer.outcome(), proto::Outcome::Done);
        }
        other => panic!("expected a follow answer, got {other:?}"),
    }
    snapshot
}

fn accepted(control: &mut Control, service: proto::request::Service) -> proto::OverlayAccepted {
    let id = control.send(service);
    loop {
        match next(control) {
            Message::Answer(answer) => {
                assert_eq!(answer.id, id);
                return match answer.detail {
                    Some(proto::answer::Detail::OverlayAccepted(accepted)) => accepted,
                    other => panic!("expected acceptance, got {other:?} ({})", answer.reason),
                };
            }
            Message::OverlayFeedback(_) => {}
            other => panic!("expected acceptance, got {other:?}"),
        }
    }
}

fn report(epoch: u64, generation: u64, report: Report) -> proto::request::Service {
    overlay(Request::Report(proto::ReportOverlay {
        stream_epoch: epoch,
        generation,
        report: Some(report),
    }))
}

fn visible() -> Report {
    Report::Visible(proto::OverlayVisible { window: "window-1".into(), tab: None })
}

fn rejected(
    control: &mut Control,
    service: proto::request::Service,
    want: proto::OverlayRejection,
) {
    let answer = control.ask(service).answer;
    assert_eq!(answer.outcome(), proto::Outcome::Refused);
    match answer.detail {
        Some(proto::answer::Detail::OverlayRefused(refused)) => {
            assert_eq!(refused.rejection(), want);
        }
        detail => panic!("expected rejection, got {detail:?} ({})", answer.reason),
    }
}

#[test]
fn replacement_preserves_the_stream_slot_and_reconnect_starts_with_current_state() {
    let daemon = daemon();
    let mut owner = daemon.connect();
    let mut app = daemon.connect();
    subscribe(&mut app, RUNTIME, true);
    let first = follow(&mut app, true);

    let one = accepted(&mut owner, put("build", spec("Working")));
    let upsert = stream(&mut app);
    assert_eq!((upsert.stream_epoch, upsert.sequence), (first.stream_epoch, 2));
    assert!(
        matches!(upsert.change, Some(Change::Upsert(card)) if card.generation == one.generation)
    );

    let two = accepted(&mut owner, put("build", spec("Still working")));
    let upsert = stream(&mut app);
    assert_eq!(upsert.sequence, 3);
    assert!(
        matches!(upsert.change, Some(Change::Upsert(card)) if card.generation == two.generation)
    );
    let rejoined = follow(&mut app, true);
    assert!(rejoined.stream_epoch > first.stream_epoch);
    assert!(matches!(next(&mut owner), Message::OverlayFeedback(feedback)
        if feedback.signal() == proto::OverlaySignal::Resync));
    assert!(matches!(rejoined.change, Some(Change::Snapshot(state)) if
        state.publications.len() == 1 && state.publications[0].generation == two.generation));
    rejected(
        &mut app,
        report(first.stream_epoch, two.generation, visible()),
        proto::OverlayRejection::Stale,
    );

    drop(owner);
    let withdrawn = stream(&mut app);
    assert_eq!((withdrawn.stream_epoch, withdrawn.sequence), (rejoined.stream_epoch, 2));
    assert!(
        matches!(withdrawn.change, Some(Change::Withdrawn(card)) if card.generation == two.generation)
    );
}

#[test]
fn foreground_app_replaces_the_only_interactive_answerer() {
    let daemon = daemon();
    let mut app = daemon.connect();
    subscribe(&mut app, RUNTIME, true);
    let background = follow(&mut app, false);
    let mut other = daemon.connect();
    subscribe(&mut other, RUNTIME, true);
    let foreground = follow(&mut other, true);
    let mut owner = daemon.connect();
    let mut card = spec("Ready");
    card.card
        .as_mut()
        .unwrap()
        .actions
        .push(proto::OverlayButton { id: "stop".into(), label: "Stop".into() });
    let accepted = accepted(&mut owner, put("build", card));
    let generation = accepted.generation;
    assert!(matches!(stream(&mut other).change, Some(Change::Upsert(card)) if card.answerable));
    rejected(
        &mut app,
        report(background.stream_epoch, generation, visible()),
        proto::OverlayRejection::Stale,
    );
    assert_eq!(
        other.ask(report(foreground.stream_epoch, generation, visible())).outcome(),
        proto::Outcome::Done
    );

    let new_foreground = follow(&mut app, true);
    assert!(matches!(new_foreground.change, Some(Change::Snapshot(snapshot)) if
        snapshot.publications.len() == 1 && snapshot.publications[0].answerable));
    assert!(
        matches!(stream(&mut other).change, Some(Change::Withdrawn(removed)) if removed.generation == generation)
    );
    rejected(
        &mut other,
        report(foreground.stream_epoch, generation, visible()),
        proto::OverlayRejection::Stale,
    );
    assert_eq!(
        app.ask(report(new_foreground.stream_epoch, generation, visible())).outcome(),
        proto::Outcome::Done
    );
    let button = Report::Button(proto::OverlayButtonPressed { button: "stop".into() });
    assert_eq!(
        app.ask(report(new_foreground.stream_epoch, generation, button)).outcome(),
        proto::Outcome::Done
    );
    for _ in 0..2 {
        assert!(
            matches!(next(&mut owner), Message::OverlayFeedback(feedback) if feedback.signal() == proto::OverlaySignal::Visible)
        );
    }
    assert!(matches!(next(&mut owner), Message::OverlayFeedback(feedback) if
        feedback.button == "stop" && feedback.origin() == proto::OverlayOrigin::Window));
}

#[test]
fn a_daemon_without_a_local_app_uses_remote_overlay_scope() {
    let daemon = daemon();
    let mut owner = daemon.connect();
    let mut program = daemon.api();

    rejected(&mut owner, put("build", spec("Ready")), proto::OverlayRejection::WrongScope);

    let request = api::request::Request::Ui(api::UiRequest {
        request: Some(api::ui_request::Request::PutOverlay(api::PutOverlay {
            key: "build".into(),
            spec: Some(api::OverlaySpec {
                window: Some("window-1".into()),
                at: Some(api::OverlayAnchor {
                    role: api::OverlayRole::Window.into(),
                    position: api::OverlayPosition::TopRight.into(),
                    ..Default::default()
                }),
                card: Some(api::OverlayCard { title: Some("Ready".into()), ..Default::default() }),
                ..Default::default()
            }),
        })),
    });
    assert_eq!(program.ask(request).refusal(), api::Refusal::WrongScope);
}

#[test]
fn an_old_peer_refuses_a_card_whole_and_ssh_can_only_publish_on_its_panes() {
    let daemon = daemon();
    let mut app = daemon.connect();
    let mut owner = daemon.connect();
    subscribe(&mut app, Features::NONE, true);
    rejected(&mut owner, put("build", spec("Ready")), proto::OverlayRejection::PeerTooOld);
    drop(app);

    let remote = crate::support::daemon();
    let mut linked = remote.connect();
    subscribe(&mut linked, RUNTIME, false);
    let joined = follow(&mut linked, true);
    let mut owner = remote.connect();
    rejected(&mut owner, put("build", spec("Ready")), proto::OverlayRejection::WrongScope);

    make(&mut owner, create("job", in_new_tab("jobs")));
    let pane = snapshot(&mut owner).panes.into_iter().next().unwrap().pane;
    let mut draft = spec("Ready");
    draft.window = None;
    draft.at = Some(proto::OverlayAnchor {
        role: proto::OverlayRole::PaneHeader.into(),
        daemon: Some("local".into()),
        pane: Some("job".into()),
        ..Default::default()
    });
    let accepted = accepted(&mut owner, put("build", draft));
    let changed = stream(&mut linked);
    assert_eq!(changed.stream_epoch, joined.stream_epoch);
    assert!(matches!(changed.change, Some(Change::Upsert(card)) if
        card.generation == accepted.generation
            && card.spec.as_ref().unwrap().at.as_ref().unwrap().pane.as_deref() == Some(pane.as_str())));
}

#[test]
fn expiry_and_rate_limits_use_the_daemon_clock() {
    let daemon = Daemon::start_held();
    let mut owner = daemon.connect();
    let mut app = daemon.connect();
    subscribe(&mut app, RUNTIME, true);
    follow(&mut app, true);
    let mut expiring = spec("Soon");
    expiring.ttl_ms = Some(500);
    let card = accepted(&mut owner, put("build", expiring));
    stream(&mut app);
    daemon.advance(Duration::from_millis(500));
    assert!(matches!(stream(&mut app).change, Some(Change::Withdrawn(withdrawn)) if
        withdrawn.generation == card.generation && withdrawn.reason() == proto::OverlayEndReason::Expired));

    let mut rate = daemon.connect();
    for _ in 0..Limits::default().max_updates_per_second {
        accepted(&mut rate, put("progress", spec("Testing")));
    }
    rejected(&mut rate, put("progress", spec("Too soon")), proto::OverlayRejection::Limit);
    daemon.advance(Duration::from_secs(1));
    accepted(&mut rate, put("progress", spec("Testing again")));

    let mut count = daemon.connect();
    for at in 0..Limits::default().max_overlays_per_publisher {
        accepted(&mut count, put(&format!("job-{at}"), spec("Testing")));
    }
    rejected(&mut count, put("one-more", spec("Too many")), proto::OverlayRejection::Limit);
}

#[test]
fn pinned_previews_are_filtered_in_live_updates_and_snapshots() {
    let daemon = daemon();
    let mut workstation = daemon.connect();
    let mut old = daemon.connect();
    let mut current = daemon.connect();
    subscribe(&mut old, Features::NONE.with(Feature::Placement), true);
    subscribe(&mut current, RUNTIME, true);
    let rule = r#"
      zeno.link_rule { id = "pinned", pattern = [[ZEN-([0-9]+)]], url = "https://example.test/$1",
        preview = { pin = true, cache_ms = 250, load = function() end, overlay = { at = { role = "terminal.match", side = "above" },
          card = { title = "ZEN-$1", body = { text = "Ticket $1" } } } } }
      zeno.link_rule { id = "legacy", pattern = [[REF-([0-9]+)]], url = "https://example.test/$1",
        preview = "Reference $1" }
    "#;
    let set = proto::session_request::SetPlugins {
        plugins: vec![crate::pushed_plugins::init_lua(rule)],
        link_rules_generation: "one".into(),
        ..Default::default()
    };
    assert_eq!(
        workstation.ask(session(proto::session_request::Request::SetPlugins(set))).outcome(),
        proto::Outcome::Done
    );
    let changed = |control: &mut Control| loop {
        // The built-in plugins announce theirs as each one loads, which may be after the push.
        if let Some(proto::event::Event::PluginActionsChanged(actions)) = control.next_event().event
            && let Some(rules) = &actions.link_rules
            && rules.rules.iter().any(|rule| rule.id == "legacy")
        {
            break actions;
        }
    };
    let check = |actions: proto::PluginActions, modern| {
        let rules = actions.link_rules.unwrap().rules;
        assert_eq!(rules.len(), if modern { 2 } else { 1 });
        let legacy = rules.iter().find(|rule| rule.id == "legacy").unwrap();
        assert_eq!(legacy.preview.as_deref(), Some("Reference $1"));
        if modern {
            let pinned = rules.iter().find(|rule| rule.id == "pinned").unwrap();
            let preview = pinned.overlay_preview.as_ref().unwrap();
            assert!(preview.pin && preview.loads);
            assert_eq!(preview.cache_ms, 250);
        }
    };
    check(changed(&mut old), false);
    check(changed(&mut current), true);
    check(subscribe(&mut old, Features::NONE, true).plugin_actions.unwrap(), false);
    check(subscribe(&mut current, RUNTIME, true).plugin_actions.unwrap(), true);
}

#[test]
fn plugin_ui_limits_apply_from_the_next_push_and_only_a_person_keeps_a_spotlight() {
    let daemon = daemon();
    let mut workstation = daemon.connect();
    let mut app = daemon.connect();
    subscribe(&mut app, RUNTIME, true);
    follow(&mut app, true);
    let push = |workstation: &mut Control, plugin_ui: &str| {
        let set = proto::session_request::SetPlugins {
            settings_json: format!(r#"{{ "plugin_ui": {plugin_ui} }}"#),
            ..Default::default()
        };
        let asked = workstation.ask(session(proto::session_request::Request::SetPlugins(set)));
        assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    };
    let spotlight = || proto::OverlaySpec {
        emphasis: proto::OverlayEmphasis::Spotlight.into(),
        ..spec("Look here")
    };
    let emphasis = |app: &mut Control| match stream(app).change {
        Some(Change::Upsert(card)) => card.spec.unwrap().emphasis(),
        other => panic!("expected an upsert, got {other:?}"),
    };

    push(&mut workstation, r#"{ "max_overlays_per_publisher": 1, "allow_spotlight": false }"#);
    let mut client = daemon.connect();
    accepted(&mut client, put("one", spotlight()));
    assert_eq!(emphasis(&mut app), proto::OverlayEmphasis::None, "spotlights are turned off");
    rejected(&mut client, put("two", spec("Two")), proto::OverlayRejection::Limit);

    push(&mut workstation, r#"{ "max_overlays_per_publisher": 2 }"#);
    accepted(&mut client, put("two", spotlight()));
    assert_eq!(
        emphasis(&mut app),
        proto::OverlayEmphasis::Ring,
        "a client answering nobody gets a ring in place of a spotlight"
    );
    rejected(&mut client, put("three", spec("Three")), proto::OverlayRejection::Limit);

    push(&mut workstation, r#"{ "max_card_bytes": 1 }"#);
    let mut clamped = daemon.connect();
    accepted(&mut clamped, put("held", spec("Held to the least the config allows")));
    // Past the 256 bytes it is clamped to, and well inside the default.
    let mut long = spec("Long");
    long.card.as_mut().expect("spec has a card").body = Some(proto::OverlayBody {
        content: Some(proto::overlay_body::Content::Text("x".repeat(300))),
    });
    rejected(&mut clamped, put("past", long), proto::OverlayRejection::Limit);
}
