//! The built-in tour against a real daemon: its practice window opened by the daemon and then by
//! the shell, its cards anchored to panes it names by the daemon's own identity, a person's split
//! credited back to it across the socket, and its card withdrawn when the window closes. The
//! person has no plugin of their own here, as on a fresh install, so the daemon's built-in
//! plugins are the workstation's only because the app said so. The tour's own suite
//! (`plugins/tour/tests/`) runs it against a stand-in that already speaks the window's daemon
//! alias; this is the path that translates between the two.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use prost::Message;
use zeno::proto::{
    Banner, CenteredFloat, CloseWindow, Event, HumanInput, HumanInvocation, LayoutOverlays,
    OpenWindow, OverlayCardView, OverlayLayout, OverlayMeasuredCard, OverlayPresentation,
    OverlayPresented, OverlayRect, OverlayResponse, OverlayTargetGeometry, OverlayTargetRole,
    OverlayVisibility, OverlaysChanged, PickBannerAnswer, PressNumberedChord, ReplyToBanner,
    Request, Response, RunAction, SearchOmniBar, SetFloatingPane, SplitPane, Startup, WindowFocus,
    event, markdown_block, omni_bar_item, overlay_response, program_status, request, response,
    set_floating_pane,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::until_text;
use zeno_harness::{Daemon, PATIENCE, until};

use crate::workspace::{answer, in_window, quiet_session, until_open_window, until_workspace};

#[test]
fn the_tour_is_available_when_the_default_config_file_is_absent() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let home = PathBuf::from(std::env::var_os("ZENO_HOME").expect("the test has a scratch home"));
    let config = home.join("config.toml");
    assert!(!config.exists());
    let socket = zeno_daemon_proto::install::socket_path(&home);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(daemon.socket_path(), &socket).expect("the socket can be linked");
    let _linked = SocketLink(socket);
    // Detach the seam before `_linked` and `daemon` drop, or the reconnect loop sees the
    // socket disappear and auto-spawns a detached daemon into the scratch `ZENO_HOME`.
    let _detach = DetachSession(&turn);

    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        config_may_be_absent: true,
        daemon_path: zeno_harness::built_daemon().to_string_lossy().into_owned(),
        daemon_data_path: daemon.data().to_string_lossy().into_owned(),
        state_path: arrangement(&daemon, "window-1"),
        tab_holders_path: daemon.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    }))));
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
    bring_forward("window-1");
    let search = || {
        answer(&in_window(
            "window-1",
            request::Payload::SearchOmniBar(SearchOmniBar {
                query: ">".into(),
                ..SearchOmniBar::default()
            }),
        ))
    };
    until(
        "Start Zeno Tour to appear in the window's actions",
        || {
            matches!(search().payload, Some(response::Payload::OmniBarResults(items))
            if items.items.iter().any(|item| matches!(&item.item,
                Some(omni_bar_item::Item::PluginAction(action)) if action.id == "tour.start")))
        },
        || format!("{:?}", search()),
    );
    assert_ok(&run_in("window-1", "tour.start"));
    until_some("the shell to be asked for the practice window", asked_to_open);
    assert!(!config.exists());
}

struct DetachSession<'a>(&'a zeno::testing::Turn);

impl Drop for DetachSession<'_> {
    fn drop(&mut self) {
        self.0.relaunch();
    }
}

struct SocketLink(PathBuf);

impl Drop for SocketLink {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn the_tour_credits_keyboard_gestures_and_leaves_with_its_window() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    open_first_window(&daemon);

    let started = run_in("window-1", "tour.start");
    assert!(matches!(started.payload, Some(response::Payload::Ok(_))), "{started:?}");
    let practice = until_some("the shell to be asked for the practice window", asked_to_open);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, &practice),
        ..OpenWindow::default()
    }))));
    let pane = until_some("the practice window to show a pane", || keyboard_in(&practice));
    bring_forward(&practice);

    let welcome = until_cards(&practice, |cards| has(cards, "Welcome to Zeno"));
    show(&practice, &welcome);
    let begin = card(&welcome, "Welcome to Zeno");
    assert_ok(&press(&practice, &welcome, begin, "begin"));

    // Bound to the pane the person was on, which the plugin names by the daemon's identity and
    // the window by its alias: a card whose anchor stayed untranslated would have no target here.
    let split = until_cards(&practice, |cards| has(cards, "1/10  Split your workspace"));
    let target = split.targets.first().expect("the step is anchored to a pane");
    assert_eq!(target.daemon_id, "local", "{target:?}");
    assert_eq!(target.pane_id, pane, "{target:?}");
    show(&practice, &split);

    let made = gesture(
        &practice,
        "i1",
        request::Payload::SplitPane(SplitPane {
            side: "right".into(),
            take_focus: true,
            ..Default::default()
        }),
    );
    let Some(response::Payload::Made(second)) = made.payload else {
        panic!("the split answered {made:?}");
    };
    assert_ne!(second.pane_id, pane);
    assert!(!second.callsign.is_empty());
    let find = until_cards(&practice, |cards| has(cards, "2/10  Find panes in the sidebar"));
    let body = &card(&find, "2/10  Find panes in the sidebar").content.as_ref().unwrap().body;
    assert!(
        body.iter().any(|block| matches!(&block.kind,
            Some(markdown_block::Kind::Paragraph(p))
                if p.runs.iter().any(|run| run.code && run.text == second.callsign))),
        "the card did not name the new pane: {body:?}"
    );
    show(&practice, &find);
    assert_ok(&gesture(
        &practice,
        "i2",
        request::Payload::PressNumberedChord(PressNumberedChord { press: 1 }),
    ));
    let zoom = until_cards(&practice, |cards| has(cards, "3/10  Zoom one pane"));
    assert_eq!(keyboard_in(&practice).as_deref(), Some(pane.as_str()));
    show(&practice, &zoom);

    let toggle = || {
        request::Payload::RunAction(RunAction {
            action: "core.zoom".into(),
            ..RunAction::default()
        })
    };
    assert_ok(&gesture(&practice, "i3", toggle()));
    let generation = card(&zoom, "3/10  Zoom one pane").generation;
    let unzoom = until_cards(&practice, |cards| {
        cards
            .iter()
            .any(|card| title(card) == "3/10  Zoom one pane" && card.generation != generation)
    });
    show(&practice, &unzoom);
    assert_ok(&gesture(&practice, "i4", toggle()));
    until_cards(&practice, |cards| has(cards, "4/10  Omni bar and floating panes"));

    // Closing the practice window pauses the tour, which lets its card go: Toggle Tour Spotlight
    // has a card to change only while the tour shows one.
    assert_ok(&answer(&in_window(&practice, request::Payload::CloseWindow(CloseWindow {}))));
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to close the practice window", |workspace| {
        workspace.windows.iter().any(|window| window.window_id == practice && !window.open)
    });
    until(
        "the tour to pause with its window",
        || refused_with(&run_in("window-1", "tour.spotlight"), "Resume the tour first."),
        || format!("{:?}", run_in("window-1", "tour.spotlight")),
    );
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, &practice),
        ..OpenWindow::default()
    }))));
    until_some("the practice window to open again", || keyboard_in(&practice));
    until_workspace(&mut control, "the daemon to open the practice window again", |workspace| {
        workspace.windows.iter().any(|window| window.window_id == practice && window.open)
    });
    assert!(
        last_changed(&practice).is_none_or(|changed| changed.cards.is_empty()),
        "the reopened window still holds a card: {:?}",
        last_changed(&practice)
    );

    // The pause kept the tour's progress.
    let resumed = run_in(&practice, "tour.resume");
    assert!(matches!(resumed.payload, Some(response::Payload::Ok(_))), "{resumed:?}");
    until_cards(&practice, |cards| has(cards, "4/10  Omni bar and floating panes"));
}

#[test]
fn the_tours_demo_takes_a_canvas_reply_and_a_banner_answer() {
    let _turn = quiet_session();
    let daemon = Daemon::start_with_home(&|home| {
        std::fs::write(
            home.join(".zshrc"),
            concat!(
                "echo 'profile startup marker'\n",
                "PS1='demo shell prompt> '\n",
                "printf '%s\\n' \"$ZENO_PANE\" >> \"$HOME/profile-panes\"\n",
            ),
        )
        .unwrap();
    });
    open_first_window_with_config(&daemon, "[shell]\ncommand = \"/bin/zsh\"\n");

    let (practice, ready) = demo_after_floating_the_practice_pane(&daemon);
    let agent = ready.targets.first().expect("the card is on the demo agent's row").pane_id.clone();
    let mut control = daemon.connect();
    let screen = until_text(&mut control, &agent, "demo-agent (offline");
    let profile_panes = std::fs::read_to_string(daemon.root().join("home/profile-panes"))
        .expect("the regular panes read the profile");
    assert!(!profile_panes.lines().any(|pane| pane == agent), "{profile_panes}");
    assert!(!screen.contains("profile startup marker"), "{screen}");
    assert!(!screen.contains("demo shell prompt>"), "{screen}");
    wait_for_demo_state(&agent, program_status::State::Idle);
    wait_for_demo_state(&agent, program_status::State::Working);
    wait_for_demo_state(&agent, program_status::State::Done);
    show(&practice, &ready);
    assert_ok(&press(
        &practice,
        &ready,
        card(&ready, "5/10  Watch agents at a glance"),
        "continue",
    ));
    let helper = until_cards(&practice, |cards| has(cards, "6/10  Helpers and agent messaging"));
    show(&practice, &helper);
    assert_ok(&press(
        &practice,
        &helper,
        card(&helper, "6/10  Helpers and agent messaging"),
        "continue",
    ));
    let canvas = until_cards(&practice, |cards| {
        cards.iter().any(|card| {
            title(card) == "7/10  Interactive canvases"
                && card.content.as_ref().is_some_and(|content| content.status.is_empty())
        })
    });
    let placed = lay_out(&practice, &canvas, None);
    assert!(shown(&placed), "{placed:?}");
    let guide = placed.placements.first().expect("the canvas guide was placed");
    let card_rect = guide.rect.as_ref().expect("the guide has a body");
    assert!(card_rect.x_pt + card_rect.width_pt <= 600.0, "{guide:?}");
    let tip = guide.arrow_tip.as_ref().expect("the arrow points to the header");
    assert!((tip.x_pt - 600.0).abs() < 0.5, "{guide:?}");
    let canvas = canvas.targets.first().expect("the card is on the canvas header").pane_id.clone();
    assert_ok(&answer(&in_window(
        &practice,
        request::Payload::RunAction(RunAction {
            action: "tour.canvas_reply".into(),
            args_json: r#"{ "ttl_hours": 10 }"#.into(),
            pane: canvas,
            daemon_id: "local".into(),
            ..Default::default()
        }),
    )));
    until_text(&mut control, &agent, "Asked @human");
    wait_for_demo_state(&agent, program_status::State::Blocked);

    let banner = until_some("the tour's banner with three answers", || {
        events().into_iter().rev().find_map(|event| {
            let Some(event::Payload::BannersChanged(changed)) = event.payload else { return None };
            changed
                .shown
                .into_iter()
                .find(|banner| banner.answers == ["Approve", "Keep 24h", "Ask later"])
        })
    });
    assert!(banner.replyable, "{banner:?}");
    assert!(
        banner.body.iter().any(|block| {
            matches!(&block.kind, Some(markdown_block::Kind::Paragraph(p))
            if p.runs.iter().any(|run| run.text.contains("from 24h to 10h?")))
        }),
        "{banner:?}"
    );
    let step = until_cards(&practice, |cards| has(cards, "8/10  Answer from anywhere"));
    let message = format!("msg.{}/{}#{}", banner.daemon_id, banner.group, banner.seq);
    let placed = lay_out(&practice, &step, Some(&message));
    assert!(
        shown(&placed) && placed.placements.iter().any(|item| item.id == message),
        "{placed:?}"
    );
    approve_from_banner(&practice, banner);
    until_text(&mut control, &agent, "TTL set to 10h");
    let programmable = until_cards(&practice, |cards| has(cards, "9/10  Built to be programmable"));
    show(&practice, &programmable);
    assert_ok(&press(
        &practice,
        &programmable,
        card(&programmable, "9/10  Built to be programmable"),
        "pause",
    ));
    until_cards(&practice, <[OverlayCardView]>::is_empty);
}

fn approve_from_banner(window: &str, banner: Banner) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::PickBannerAnswer(PickBannerAnswer {
            daemon_id: banner.daemon_id.clone(),
            group: banner.group.clone(),
            seq: banner.seq,
            answer: Some(0),
        }),
    )));
    assert_ok(&answer(&in_window(
        window,
        request::Payload::ReplyToBanner(ReplyToBanner {
            daemon_id: banner.daemon_id,
            group: banner.group,
            seq: banner.seq,
            body: String::new(),
        }),
    )));
}

fn demo_after_floating_the_practice_pane(daemon: &Daemon) -> (String, OverlaysChanged) {
    let started = run_in("window-1", "tour.start");
    assert!(matches!(started.payload, Some(response::Payload::Ok(_))), "{started:?}");
    let practice = until_some("the shell to be asked for the practice window", asked_to_open);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(daemon, &practice),
        ..OpenWindow::default()
    }))));
    let pane = until_some("the practice window to show a pane", || keyboard_in(&practice));
    bring_forward(&practice);

    let mut shown = until_cards(&practice, |cards| has(cards, "Welcome to Zeno"));
    let mut pressing = "Welcome to Zeno".to_string();
    let mut button = "begin";
    for next in [
        "1/10  Split your workspace",
        "2/10  Find panes in the sidebar",
        "3/10  Zoom one pane",
        "4/10  Omni bar and floating panes",
    ] {
        show(&practice, &shown);
        assert_ok(&press(&practice, &shown, card(&shown, &pressing), button));
        shown = until_cards(&practice, |cards| has(cards, next));
        pressing = next.to_string();
        button = "skip";
    }
    show(&practice, &shown);
    assert_ok(&gesture(
        &practice,
        "float",
        request::Payload::SetFloatingPane(SetFloatingPane {
            pane_id: pane,
            daemon_id: "local".into(),
            change: Some(set_floating_pane::Change::Float(CenteredFloat {})),
            ..Default::default()
        }),
    ));

    let ready = until_cards(&practice, |cards| {
        cards.iter().any(|card| {
            title(card) == "5/10  Watch agents at a glance"
                && card.content.as_ref().is_some_and(|content| content.status.is_empty())
        })
    });
    (practice, ready)
}

fn wait_for_demo_state(agent: &str, expected: program_status::State) {
    until(
        &format!("the demo agent to display {}", expected.as_str_name()),
        || {
            events().iter().any(|event| {
                matches!(&event.payload, Some(event::Payload::PaneStateChanged(state))
                if state.pane_id == agent
                    && state.program_status.as_ref().is_some_and(|status| {
                        status.display_id.as_deref() == Some("tour/demo")
                            && status.records.iter().any(|record| {
                                record.id == "tour/demo" && record.state() == expected
                            })
                    }))
            })
        },
        String::new,
    );
}

// --- the window and its daemon --------------------------------------------------------------

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
}

fn events() -> Vec<Event> {
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn arrangement(daemon: &Daemon, window: &str) -> String {
    daemon.root().join(format!("windows/{window}.toml")).to_string_lossy().into_owned()
}

/// `window-1` on the daemon's first tab, once the daemon holds it, has taken the app's plugin
/// push and serves the app the overlay stream it will keep.
fn open_first_window(daemon: &Daemon) {
    open_first_window_with_config(daemon, "");
}

fn open_first_window_with_config(daemon: &Daemon, extra: &str) {
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    let mut log = daemon.connect();
    let follow = daemon_proto::session_request::Request::FollowLog(
        daemon_proto::session_request::FollowLog { after: None },
    );
    let followed = log.ask(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
        request: Some(follow),
    }));
    assert_eq!(followed.outcome(), daemon_proto::Outcome::Done);
    assert_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config_with(extra).to_string_lossy().into_owned(),
        state_path: arrangement(daemon, "window-1"),
        tab_holders_path: daemon.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    }))));
    // In front before the daemon is followed: coming forward later follows its overlays again,
    // and a press reported on the stream that replaced would be refused as stale.
    bring_forward("window-1");
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
    until_some("the first window to show a pane", || keyboard_in("window-1"));
    let tab = until_some("the first window to show a tab", || tab_in("window-1"));
    until_open_window(&mut daemon.connect(), "window-1", &tab);
    // Only a push makes the tour's plugin the workstation's, and the overlays are followed for
    // good once the app has asked the daemon its identity.
    log.logged_until("session.set_plugins", PATIENCE);
    let identified = |lines: &[daemon_proto::LogLine]| {
        let asked = lines.iter().position(|line| line.line.contains("session.pull_telemetry"));
        asked.is_some_and(|at| lines[at..].iter().any(|line| line.line.contains("overlay.follow")))
    };
    let began = Instant::now();
    while !identified(log.logged_matching_until(|_| false, Duration::from_millis(50))) {
        assert!(
            began.elapsed() < PATIENCE,
            "the app never followed the daemon's overlays after asking its identity"
        );
    }
}

fn bring_forward(window: &str) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::WindowFocus(WindowFocus { focused: true, by_workspace: false }),
    )));
}

fn refused_with(response: &Response, reason: &str) -> bool {
    matches!(&response.payload, Some(response::Payload::Failure(failure))
        if failure.reason.contains(reason))
}

fn run_in(window: &str, action: &str) -> Response {
    answer(&in_window(
        window,
        request::Payload::RunAction(RunAction { action: action.into(), ..RunAction::default() }),
    ))
}

fn asked_to_open() -> Option<String> {
    events().into_iter().find_map(|event| match event.payload {
        Some(event::Payload::ReopenWindow(asked)) if !asked.name.is_empty() => Some(asked.name),
        _ => None,
    })
}

fn tab_in(window: &str) -> Option<String> {
    events().into_iter().rev().find_map(|event| match event.payload {
        Some(event::Payload::ViewChanged(view))
            if event.window == window && view.tree.is_some() =>
        {
            Some(view.tab_id)
        }
        _ => None,
    })
}

fn keyboard_in(window: &str) -> Option<String> {
    events().into_iter().rev().find_map(|event| match event.payload {
        Some(event::Payload::ViewChanged(view)) if event.window == window => {
            crate::view::keyboard_pane(&view)
        }
        _ => None,
    })
}

fn last_changed(window: &str) -> Option<OverlaysChanged> {
    events().into_iter().rev().find_map(|event| match event.payload {
        Some(event::Payload::OverlaysChanged(changed)) if event.window == window => Some(changed),
        _ => None,
    })
}

fn until_some<T>(what: &str, read: impl Fn() -> Option<T>) -> T {
    until(what, || read().is_some(), String::new);
    read().expect("just waited for it")
}

fn until_cards(window: &str, holds: impl Fn(&[OverlayCardView]) -> bool) -> OverlaysChanged {
    until(
        &format!("{window} to be told its overlays"),
        || last_changed(window).is_some_and(|changed| holds(&changed.cards)),
        || format!("it was last told {:?}", last_changed(window)),
    );
    last_changed(window).expect("checked above")
}

fn title(card: &OverlayCardView) -> &str {
    card.content.as_ref().map_or("", |content| content.title.as_str())
}

fn has(cards: &[OverlayCardView], wanted: &str) -> bool {
    cards.iter().any(|card| title(card) == wanted)
}

fn card<'a>(changed: &'a OverlaysChanged, wanted: &str) -> &'a OverlayCardView {
    changed.cards.iter().find(|card| title(card) == wanted).expect("the card is in the window")
}

/// Lays the window's cards out with every target visible, and reports them drawn, as the shell
/// does once it mounts them.
fn show(window: &str, changed: &OverlaysChanged) {
    let placed = lay_out(window, changed, None);
    assert!(shown(&placed), "{placed:?}");
    for card in &changed.cards {
        let drawn = overlay_response::Response::Presented(OverlayPresented {
            visible: true,
            because: OverlayVisibility::Unspecified.into(),
        });
        assert_ok(&respond(window, changed, card, drawn));
    }
}

fn lay_out(window: &str, changed: &OverlaysChanged, message: Option<&str>) -> OverlayLayout {
    let mut asked = LayoutOverlays {
        revision: changed.revision,
        layout_epoch: 1,
        safe_rect: Some(OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: 1000.0, height_pt: 800.0 }),
        targets: changed
            .targets
            .iter()
            .map(|target| {
                let header = target.role() == OverlayTargetRole::PaneHeader;
                let (x_pt, width_pt) = if header { (600.0, 400.0) } else { (0.0, 500.0) };
                OverlayTargetGeometry {
                    id: target.id.clone(),
                    visibility: OverlayVisibility::Visible.into(),
                    visible_rect: Some(OverlayRect { x_pt, y_pt: 0.0, width_pt, height_pt: 24.0 }),
                    pane_body_rect: header.then_some(OverlayRect {
                        x_pt,
                        y_pt: 24.0,
                        width_pt,
                        height_pt: 776.0,
                    }),
                }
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
    };
    if let Some(id) = message {
        asked.message_cards.push(id.to_string());
        asked.measured.push(OverlayMeasuredCard {
            id: id.to_string(),
            width_pt: 300.0,
            height_pt: 160.0,
        });
    }
    match answer(&in_window(window, request::Payload::LayoutOverlays(asked))).payload {
        Some(response::Payload::OverlayLayout(layout)) => layout,
        other => panic!("a layout pass was answered {other:?}"),
    }
}

fn shown(placed: &OverlayLayout) -> bool {
    !placed.placements.is_empty()
        && placed
            .placements
            .iter()
            .all(|placement| placement.presentation() == OverlayPresentation::Shown)
}

fn respond(
    window: &str,
    changed: &OverlaysChanged,
    card: &OverlayCardView,
    response: overlay_response::Response,
) -> Response {
    answer(&in_window(
        window,
        request::Payload::OverlayResponse(OverlayResponse {
            card: card.id.clone(),
            generation: card.generation,
            revision: changed.revision,
            response: Some(response),
        }),
    ))
}

fn press(
    window: &str,
    changed: &OverlaysChanged,
    card: &OverlayCardView,
    button: &str,
) -> Response {
    respond(window, changed, card, overlay_response::Response::Button(button.into()))
}

fn gesture(window: &str, invocation: &str, payload: request::Payload) -> Response {
    let mut asked = in_window(window, payload);
    asked.invocation =
        Some(HumanInvocation { id: invocation.into(), input: HumanInput::Keyboard.into() });
    answer(&asked)
}
