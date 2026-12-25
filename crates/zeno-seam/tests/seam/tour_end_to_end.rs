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
    OverlayVisibility, OverlaysChanged, PickBannerAnswer, PressNumberedChord, ReadWindow,
    ReplyToBanner, Request, ResizePane, Response, RunAction, SearchOmniBar, SetFloatingPane,
    SetWindowFrame, SplitPane, Startup, Window, WindowFocus, WindowFrame, WindowRect, event,
    markdown_block, omni_bar_item, overlay_response, program_status, request, response,
    set_floating_pane,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::until_text;
use zeno_harness::{Control, Daemon, PATIENCE, until};

use crate::workspace::{
    answer, display, in_window, quiet_session, report_displays, until_open_window, until_workspace,
};

#[test]
fn the_tour_runs_from_absent_config_through_skip_replay_and_cleanup() {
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
    // Help and first-run Setup use this same search to check whether Start Zeno Tour is available.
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
    assert!(!config.exists());

    let (practice, pane) = start_practice(&daemon);
    let tab = until_some("the practice tab to appear", || tab_in(&practice));
    let mut control = daemon.connect();
    let (width_points, height_points) = report_narrow_frame(&practice, &mut control);
    let (agent, canvas) = reach_replayed_canvas(&practice, &pane);
    verify_canvas_room(&practice, &canvas, width_points, height_points);
    let banner = keep_default_ttl(&practice, &canvas, &agent, &mut control);
    let outstanding = finish_with_an_unanswered_question(&practice, &banner);
    close_finished_practice(&practice, &tab, &mut control);
    until(
        "the unanswered practice question to remain in Needs You after closing its window",
        || practice_question_count(&outstanding.group) == 1,
        || format!("{:?}", read_window("window-1").asking),
    );
    assert!(!config.exists());
}

pub(crate) struct DetachSession<'a>(pub(crate) &'a zeno::testing::Turn);

impl Drop for DetachSession<'_> {
    fn drop(&mut self) {
        self.0.relaunch();
    }
}

pub(crate) struct SocketLink(pub(crate) PathBuf);

impl Drop for SocketLink {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn report_narrow_frame(window: &str, control: &mut Control) -> (f64, f64) {
    let frame = WindowRect { x: 0.0, y: 0.0, width: 960.0, height: 600.0 };
    assert_ok(&answer(&in_window(
        window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(frame), full_screen: false }),
            top_left: Some(frame),
            by_system: true,
            ..SetWindowFrame::default()
        }),
    )));
    let workspace = until_workspace(control, "the 960 × 600 practice window", |workspace| {
        workspace.windows.iter().any(|entry| {
            entry.window_id == window
                && entry.presentation.as_ref().and_then(|p| p.frame.as_ref()).is_some_and(|r| {
                    (r.width_points - frame.width).abs() < 0.5
                        && (r.height_points - frame.height).abs() < 0.5
                })
        })
    });
    let practice = workspace.windows.iter().find(|entry| entry.window_id == window).unwrap();
    let presentation = practice.presentation.as_ref().unwrap();
    assert!(presentation.sidebar, "first use starts with the sidebar");
    assert_eq!(workspace.windows.iter().filter(|entry| entry.open).count(), 2);
    (frame.width - presentation.sidebar_width_points, frame.height)
}

fn reach_replayed_canvas(window: &str, first: &str) -> (String, OverlaysChanged) {
    advance(window, "Welcome to Zeno", "begin");
    let split = until_cards(window, |cards| has(cards, "1/10  Split your workspace"));
    show(window, &split);
    let split_right = |focused| {
        request::Payload::SplitPane(SplitPane {
            side: "right".into(),
            take_focus: focused,
            ..SplitPane::default()
        })
    };
    let made = gesture(window, "practice-split", split_right(true));
    let Some(response::Payload::Made(second)) = made.payload else { panic!("{made:?}") };
    let focus = until_cards(window, |cards| has(cards, "2/10  Find panes in the sidebar"));
    let extra = gesture(window, "extra-split", split_right(false));
    let Some(response::Payload::Made(extra)) = extra.payload else { panic!("{extra:?}") };
    assert_ne!(extra.pane_id, second.pane_id);
    show(window, &focus);
    assert_ok(&gesture(
        window,
        "practice-focus",
        request::Payload::PressNumberedChord(PressNumberedChord { press: 1 }),
    ));
    let zoom = until_cards(window, |cards| has(cards, "3/10  Zoom one pane"));
    show(window, &zoom);
    let generation = card(&zoom, "3/10  Zoom one pane").generation;
    zoom_gesture(window, "practice-zoom");
    let unzoom = until_cards(window, |cards| {
        cards
            .iter()
            .any(|card| title(card) == "3/10  Zoom one pane" && card.generation != generation)
    });
    press_shown(window, &unzoom, "3/10  Zoom one pane", "skip");
    // Skipped while zoomed, the step leaves no pane hidden for the next one.
    let floating = until_cards(window, |cards| has(cards, "4/10  Float "));
    until(
        "the tour to show every pane again",
        || read_window(window).places.iter().any(|place| place.pane_id == second.pane_id),
        || format!("{:?}", read_window(window).places),
    );
    show(window, &floating);
    float_practice_pane(window, first);

    let ready = until_ready(window, "5/10  Watch agents at a glance");
    let agent = ready.targets.first().unwrap().pane_id.clone();
    assert_ne!(agent, first);
    until(
        "the tour to put the first pane back in the splits",
        || {
            let current = read_window(window);
            current.places.iter().any(|place| place.pane_id == first)
                && current.view.is_some_and(|view| view.floating.is_empty())
        },
        || format!("{:?}", read_window(window).view),
    );
    wait_for_demo_state(&agent, program_status::State::Idle);
    run_demo(window, "5/10  Watch agents at a glance");
    wait_for_demo_state(&agent, program_status::State::Done);
    let recap = until_offered(window, "5/10  Watch agents at a glance", "replay");
    let before_replay = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len();
    press_shown(window, &recap, "5/10  Watch agents at a glance", "replay");
    wait_for_demo_state_after(&agent, program_status::State::Working, before_replay);
    let replayed = until_offered(window, "5/10  Watch agents at a glance", "continue");
    press_shown(window, &replayed, "5/10  Watch agents at a glance", "continue");
    leave_helper_step(window);
    let canvas = open_canvas(window);
    for pane in [&extra.pane_id, &second.pane_id] {
        assert!(read_window(window).places.iter().any(|place| place.pane_id == *pane));
    }
    (agent, canvas)
}

fn verify_canvas_room(
    window: &str,
    canvas: &OverlaysChanged,
    width_points: f64,
    height_points: f64,
) {
    let canvas_id = &canvas.targets.first().expect("the card is on the canvas header").pane_id;
    let place = until_some("the canvas to appear in the practice layout", || {
        read_window(window).places.into_iter().find(|place| place.pane_id == *canvas_id)
    });
    let body = OverlayRect {
        x_pt: f64::from(place.x) * width_points,
        y_pt: f64::from(place.y) * height_points + 28.0,
        width_pt: f64::from(place.width) * width_points,
        height_pt: f64::from(place.height) * height_points - 28.0,
    };
    assert!(body.width_pt >= 223.0, "the recovered canvas is too narrow: {body:?}");
    let bounds =
        OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: width_points, height_pt: height_points };
    let layout = lay_out_in(window, canvas, None, bounds, body);
    let guide = layout.placements.first().expect("the canvas guide was placed");
    let rect = guide.rect.as_ref().expect("the guide has a body");
    assert!(
        rect.x_pt + rect.width_pt <= body.x_pt
            || body.x_pt + body.width_pt <= rect.x_pt
            || rect.y_pt + rect.height_pt <= body.y_pt
            || body.y_pt + body.height_pt <= rect.y_pt,
        "the guide {rect:?} covers the canvas controls in {body:?}"
    );
}

fn keep_default_ttl(
    window: &str,
    canvas: &OverlaysChanged,
    agent: &str,
    control: &mut Control,
) -> Banner {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::RunAction(RunAction {
            action: "tour.canvas_reply".into(),
            args_json: r#"{ "ttl_hours": 24 }"#.into(),
            pane: canvas.targets.first().unwrap().pane_id.clone(),
            daemon_id: "local".into(),
            ..RunAction::default()
        }),
    )));
    until_text(control, agent, "Keep 24h TTL");
    let sent = until_offered(window, "7/10  Interactive canvases", "continue");
    press_shown(window, &sent, "7/10  Interactive canvases", "continue");
    run_demo(window, "8/10  Answer from anywhere");
    let _ = until_text(control, agent, "Keep token TTL at 24h?");
    let banner = until_some("the 24-hour question in a native banner", || keep_ttl_banner(0));
    assert!(banner.replyable, "{banner:?}");
    assert!(body_mentions(&banner.body, "Keep token TTL at 24h?"), "{banner:?}");
    until(
        "the question to appear in Needs You",
        || practice_question_count(&banner.group) == 1,
        || format!("{:?}", read_window(window).asking),
    );
    let step = until_asking(window);
    show(window, &step);
    choose_first_banner_answer(window, &banner);
    until_text(control, agent, "TTL stays at 24h");
    until(
        "Needs You to clear the answered question",
        || practice_question_count(&banner.group) == 0,
        || format!("{:?}", read_window(window).asking),
    );
    let answered = until_offered(window, "8/10  Answer from anywhere", "continue");
    press_shown(window, &answered, "8/10  Answer from anywhere", "continue");
    banner
}

fn finish_with_an_unanswered_question(window: &str, answered: &Banner) -> Banner {
    advance(window, "9/10  Built to be programmable", "back");
    run_demo(window, "8/10  Answer from anywhere");
    let pending = until_some("the second 24-hour question", || keep_ttl_banner(answered.seq));
    let asking = until_asking(window);
    press_shown(window, &asking, "8/10  Answer from anywhere", "skip");
    advance(window, "9/10  Built to be programmable", "next");
    advance(window, "10/10  Try a live tweak (optional)", "skip_finish");
    let finish = until_cards(window, |cards| has(cards, "You are ready to go"));
    let content = card(&finish, "You are ready to go").content.as_ref().unwrap();
    assert!(body_mentions(&content.body, "Needs You"));
    assert!(content.actions.iter().any(|action| action.label == "Close practice window"));
    assert_eq!(practice_question_count(&pending.group), 1);
    pending
}

fn close_finished_practice(window: &str, tab: &str, control: &mut Control) {
    advance(window, "You are ready to go", "close_window");
    until(
        "the shell to be asked to close the practice window",
        || {
            events().iter().any(|event| {
                event.window == window
                    && matches!(event.payload, Some(event::Payload::ShutWindow(_)))
            })
        },
        String::new,
    );
    assert_ok(&answer(&in_window(window, request::Payload::CloseWindow(CloseWindow {}))));
    let workspace =
        until_workspace(control, "the closed practice window to release its tab", |workspace| {
            workspace.windows.iter().all(|entry| {
                (entry.window_id != window || !entry.open)
                    && entry.tabs.iter().all(|entry| entry.id != tab)
            })
        });
    let open: Vec<_> = workspace
        .windows
        .iter()
        .filter(|entry| entry.open)
        .map(|entry| entry.window_id.as_str())
        .collect();
    assert_eq!(open, ["window-1"]);
}

fn read_window(window: &str) -> Window {
    match answer(&in_window(window, request::Payload::ReadWindow(ReadWindow::default()))).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("reading the window answered {other:?}"),
    }
}

fn practice_question_count(group: &str) -> usize {
    read_window("window-1").asking.iter().filter(|entry| entry.group == group).count()
}

fn body_mentions(body: &[zeno::proto::MarkdownBlock], text: &str) -> bool {
    body.iter().any(|block| {
        matches!(&block.kind, Some(markdown_block::Kind::Paragraph(p))
        if p.runs.iter().any(|run| run.text.contains(text)))
    })
}

fn keep_ttl_banner(after_seq: u64) -> Option<Banner> {
    events().into_iter().rev().find_map(|event| match event.payload {
        Some(event::Payload::BannersChanged(changed)) => changed
            .shown
            .into_iter()
            .find(|banner| banner.seq > after_seq && banner.answers == ["Keep 24h", "Ask later"]),
        _ => None,
    })
}

#[test]
fn the_tour_credits_keyboard_gestures_and_leaves_with_its_window() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let desk = WindowRect { x: 0.0, y: 0.0, width: 2560.0, height: 1440.0 };
    report_displays(&[display("desk", desk, true)]);
    open_first_window(&daemon);

    let (practice, pane) = start_practice(&daemon);
    until_workspace(&mut daemon.connect(), "the large, centered practice window", |workspace| {
        workspace.windows.iter().any(|entry| {
            entry.window_id == practice
                && entry.presentation.as_ref().and_then(|p| p.frame.as_ref()).is_some_and(|r| {
                    (r.x_points, r.y_points, r.width_points, r.height_points)
                        == (480.0, 220.0, 1600.0, 1000.0)
                })
        })
    });

    let welcome = until_cards(&practice, |cards| has(cards, "Welcome to Zeno"));
    press_shown(&practice, &welcome, "Welcome to Zeno", "begin");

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

    zoom_gesture(&practice, "i3");
    let generation = card(&zoom, "3/10  Zoom one pane").generation;
    let unzoom = until_cards(&practice, |cards| {
        cards
            .iter()
            .any(|card| title(card) == "3/10  Zoom one pane" && card.generation != generation)
    });
    show(&practice, &unzoom);
    zoom_gesture(&practice, "i4");
    until_cards(&practice, |cards| has(cards, "4/10  Float "));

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
    until_cards(&practice, |cards| has(cards, "4/10  Float "));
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
    let screen = until_text(&mut control, &agent, "demo, runs offline");
    let profile_panes = std::fs::read_to_string(daemon.root().join("home/profile-panes"))
        .expect("the regular panes read the profile");
    assert!(!profile_panes.lines().any(|pane| pane == agent), "{profile_panes}");
    assert!(!screen.contains("profile startup marker"), "{screen}");
    assert!(!screen.contains("demo shell prompt>"), "{screen}");
    wait_for_demo_state(&agent, program_status::State::Idle);
    assert!(
        !demo_showed(&agent, program_status::State::Working, 0),
        "the agent worked before the person started it"
    );
    run_demo(&practice, "5/10  Watch agents at a glance");
    wait_for_demo_state(&agent, program_status::State::Working);
    wait_for_demo_state(&agent, program_status::State::Done);
    let recap = until_offered(&practice, "5/10  Watch agents at a glance", "continue");
    press_shown(&practice, &recap, "5/10  Watch agents at a glance", "continue");
    leave_helper_step(&practice);
    let canvas = open_canvas(&practice);
    let placed = lay_out(&practice, &canvas, None);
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
            pane: canvas.clone(),
            daemon_id: "local".into(),
            ..Default::default()
        }),
    )));
    // The canvas stays open for another choice until the person goes on.
    until_text(&mut control, &agent, "Apply 10h TTL");
    let sent = until_offered(&practice, "7/10  Interactive canvases", "continue");
    assert_eq!(sent.targets.first().map(|target| target.pane_id.as_str()), Some(agent.as_str()));
    assert!(read_window(&practice).places.iter().any(|place| place.pane_id == canvas));
    press_shown(&practice, &sent, "7/10  Interactive canvases", "continue");
    run_demo(&practice, "8/10  Answer from anywhere");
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
    let step = until_asking(&practice);
    let message = format!("msg.{}/{}#{}", banner.daemon_id, banner.group, banner.seq);
    let placed = lay_out(&practice, &step, Some(&message));
    assert!(
        shown(&placed) && placed.placements.iter().any(|item| item.id == message),
        "{placed:?}"
    );
    choose_first_banner_answer(&practice, &banner);
    until_text(&mut control, &agent, "TTL set to 10h");
    let answered = until_offered(&practice, "8/10  Answer from anywhere", "continue");
    press_shown(&practice, &answered, "8/10  Answer from anywhere", "continue");
    let programmable = until_cards(&practice, |cards| has(cards, "9/10  Built to be programmable"));
    press_shown(&practice, &programmable, "9/10  Built to be programmable", "pause");
    until_cards(&practice, <[OverlayCardView]>::is_empty);
}

fn choose_first_banner_answer(window: &str, banner: &Banner) {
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
            daemon_id: banner.daemon_id.clone(),
            group: banner.group.clone(),
            seq: banner.seq,
            body: String::new(),
        }),
    )));
}

fn demo_after_floating_the_practice_pane(daemon: &Daemon) -> (String, OverlaysChanged) {
    let (practice, pane) = start_practice(daemon);

    let mut shown = until_cards(&practice, |cards| has(cards, "Welcome to Zeno"));
    let mut pressing = "Welcome to Zeno".to_string();
    let mut button = "begin";
    for next in [
        "1/10  Split your workspace",
        "2/10  Find panes in the sidebar",
        "3/10  Zoom one pane",
        "4/10  Float ",
    ] {
        press_shown(&practice, &shown, &pressing, button);
        shown = until_cards(&practice, |cards| has(cards, next));
        if next.starts_with("2/10") {
            // Nobody made the split, so the tour opens the second pane the step asks about.
            shown = until_ready(&practice, next);
            until(
                "the keyboard to leave the pane the person is asked to go back to",
                || keyboard_in(&practice).is_some_and(|keyboard| keyboard != pane),
                || format!("{:?}", keyboard_in(&practice)),
            );
            widen(&practice, &pane);
        }
        pressing = next.to_string();
        button = "skip";
    }
    let widened = width_of(&practice, &pane);
    assert!(widened > 0.6, "the first pane kept {widened} of the tab");
    press_shown(&practice, &shown, "4/10  Float ", "back");
    advance(&practice, "3/10  Zoom one pane", "skip");
    shown = until_cards(&practice, |cards| has(cards, "4/10  Float "));
    assert!((width_of(&practice, &pane) - widened).abs() < 0.01, "a step changed the split");
    show(&practice, &shown);
    float_practice_pane(&practice, &pane);

    let ready = until_ready(&practice, "5/10  Watch agents at a glance");
    (practice, ready)
}

fn widen(window: &str, pane: &str) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::ResizePane(ResizePane {
            daemon_id: "local".into(),
            pane_id: pane.into(),
            direction: "right".into(),
            amount: 0.2,
            ..ResizePane::default()
        }),
    )));
    until(
        "the practice split to be resized",
        || width_of(window, pane) > 0.6,
        || format!("{:?}", read_window(window).places),
    );
}

/// What share of the tab's width a pane has.
fn width_of(window: &str, pane: &str) -> f32 {
    let places = read_window(window).places;
    places.iter().find(|place| place.pane_id == pane).map_or(0.0, |place| place.width)
}

fn float_practice_pane(window: &str, pane: &str) {
    assert_ok(&gesture(
        window,
        "float",
        request::Payload::SetFloatingPane(SetFloatingPane {
            pane_id: pane.into(),
            daemon_id: "local".into(),
            change: Some(set_floating_pane::Change::Float(CenteredFloat {})),
            ..SetFloatingPane::default()
        }),
    ));
}

fn wait_for_demo_state(agent: &str, expected: program_status::State) {
    wait_for_demo_state_after(agent, expected, 0);
}

fn wait_for_demo_state_after(agent: &str, expected: program_status::State, after: usize) {
    until(
        &format!("the demo agent to display {}", expected.as_str_name()),
        || demo_showed(agent, expected, after),
        String::new,
    );
}

fn demo_showed(agent: &str, expected: program_status::State, after: usize) -> bool {
    events().iter().skip(after).any(|event| {
        matches!(&event.payload, Some(event::Payload::PaneStateChanged(state))
        if state.pane_id == agent
            && state.program_status.as_ref().is_some_and(|status| {
                status.display_id.as_deref() == Some("tour/demo")
                    && status
                        .records
                        .iter()
                        .any(|record| record.id == "tour/demo" && record.state() == expected)
            }))
    })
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

fn start_practice(daemon: &Daemon) -> (String, String) {
    assert_ok(&run_in("window-1", "tour.start"));
    let practice = until_some("the shell to be asked for the practice window", asked_to_open);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(daemon, &practice),
        ..OpenWindow::default()
    }))));
    let pane = until_some("the practice window to show a pane", || keyboard_in(&practice));
    bring_forward(&practice);
    (practice, pane)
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

fn until_ready(window: &str, wanted: &str) -> OverlaysChanged {
    until_cards(window, |cards| {
        cards.iter().any(|card| {
            title(card) == wanted
                && card.content.as_ref().is_some_and(|content| content.status.is_empty())
        })
    })
}

fn advance(window: &str, step: &str, button: &str) {
    let changed = until_cards(window, |cards| has(cards, step));
    press_shown(window, &changed, step, button);
}

/// The card of `step` once it offers `button` and has nothing left to say about its progress.
fn until_offered(window: &str, step: &str, button: &str) -> OverlaysChanged {
    until_cards(window, |cards| {
        cards.iter().any(|card| {
            title(card) == step
                && card.content.as_ref().is_some_and(|content| {
                    content.status.is_empty()
                        && content.actions.iter().any(|action| action.id == button)
                })
        })
    })
}

/// Presses the button that starts the demo of `step`, which waits for the person.
fn run_demo(window: &str, step: &str) {
    let read = until_offered(window, step, "run");
    press_shown(window, &read, step, "run");
}

/// Step 8's card once it points at the agent's question, which can be shown before the card moves.
fn until_asking(window: &str) -> OverlaysChanged {
    let asks = |changed: &OverlaysChanged| {
        has(&changed.cards, "8/10  Answer from anywhere")
            && changed.targets.iter().any(|target| target.role() == OverlayTargetRole::Message)
    };
    until_some("step 8's card to point at the question", || last_changed(window).filter(asks))
}

fn open_canvas(window: &str) -> OverlaysChanged {
    run_demo(window, "7/10  Interactive canvases");
    until_cards(window, |cards| {
        cards.iter().any(|card| {
            title(card) == "7/10  Interactive canvases"
                && card.content.as_ref().is_some_and(|content| {
                    content.status.is_empty()
                        && content.actions.iter().all(|action| action.id != "run")
                })
        })
    })
}

fn leave_helper_step(window: &str) {
    run_demo(window, "6/10  Helpers and agent messaging");
    // The tour draws this card again at each stage of the helper's work, and a press on a card
    // that was just replaced reaches nobody, so the press waits for the last one.
    let helped = until_cards(window, |cards| {
        cards.iter().any(|card| {
            title(card) == "6/10  Helpers and agent messaging"
                && card
                    .content
                    .as_ref()
                    .is_some_and(|content| content.status.ends_with(", then closed."))
        })
    });
    press_shown(window, &helped, "6/10  Helpers and agent messaging", "continue");
}

/// Presses a button on a card of `changed`, and waits until that card is replaced or gone, as
/// every button of the tour makes it. A press on a card already replaced reaches nobody, so a
/// test that went on at once could find the old card and press that.
fn press_shown(window: &str, changed: &OverlaysChanged, step: &str, button: &str) {
    show(window, changed);
    let pressed = card(changed, step);
    assert_ok(&press(window, changed, pressed, button));
    until(
        &format!("{window} to be told of a card in place of the one whose {button} was pressed"),
        || {
            last_changed(window).is_some_and(|changed| {
                changed
                    .cards
                    .iter()
                    .all(|card| (&card.id, card.generation) != (&pressed.id, pressed.generation))
            })
        },
        || format!("it was last told {:?}", last_changed(window)),
    );
}

fn title(card: &OverlayCardView) -> &str {
    card.content.as_ref().map_or("", |content| content.title.as_str())
}

fn has(cards: &[OverlayCardView], wanted: &str) -> bool {
    cards.iter().any(|card| title(card).starts_with(wanted))
}

fn card<'a>(changed: &'a OverlaysChanged, wanted: &str) -> &'a OverlayCardView {
    changed
        .cards
        .iter()
        .find(|card| title(card).starts_with(wanted))
        .expect("the card is in the window")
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
    lay_out_in(
        window,
        changed,
        message,
        OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: 1000.0, height_pt: 800.0 },
        OverlayRect { x_pt: 600.0, y_pt: 24.0, width_pt: 400.0, height_pt: 776.0 },
    )
}

fn lay_out_in(
    window: &str,
    changed: &OverlaysChanged,
    message: Option<&str>,
    safe_rect: OverlayRect,
    body: OverlayRect,
) -> OverlayLayout {
    let mut asked = LayoutOverlays {
        revision: changed.revision,
        layout_epoch: 1,
        safe_rect: Some(safe_rect),
        targets: changed
            .targets
            .iter()
            .map(|target| {
                let header = target.role() == OverlayTargetRole::PaneHeader;
                let visible_rect = if header {
                    OverlayRect { y_pt: body.y_pt - 24.0, height_pt: 24.0, ..body }
                } else {
                    OverlayRect { x_pt: 0.0, y_pt: 0.0, width_pt: 500.0, height_pt: 24.0 }
                };
                OverlayTargetGeometry {
                    id: target.id.clone(),
                    visibility: OverlayVisibility::Visible.into(),
                    visible_rect: Some(visible_rect),
                    pane_body_rect: header.then_some(body),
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

fn zoom_gesture(window: &str, invocation: &str) {
    assert_ok(&gesture(
        window,
        invocation,
        request::Payload::RunAction(RunAction {
            action: "core.zoom".into(),
            ..RunAction::default()
        }),
    ));
}
