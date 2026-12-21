//! Overlays from a real daemon's plugins and clients, end to end: published in Lua or over a
//! control connection, followed by the window, laid out by the core, answered by the person, and
//! heard back by the plugin. Nothing stands in for the daemon or its stream here; the window half
//! alone is `overlays.rs`.

use std::fs;
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    Event, LayoutOverlays, LinkMatchEnded, LinkMatchOverlay, LinkMatchPinned, LinkMatchStarted,
    OpenWindow, OverlayCardEmphasis, OverlayCardView, OverlayLayer, OverlayLayout,
    OverlayMeasuredCard, OverlayPresentation, OverlayPresented, OverlayRect, OverlayResponse,
    OverlayTarget, OverlayTargetGeometry, OverlayTargetRole, OverlayVisibility, OverlaysChanged,
    ReadAppearance, ReloadConfig, Request, Response, RunAction, SendToPane, Startup,
    TerminalLinkRules, WindowFocus, event, expand_link_preview::Capture, link_match_overlay,
    overlay_response, request, response, terminal_link_click::Match,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::{create, in_new_tab, make, until_text};
use zeno_harness::{Daemon, until};

const GUIDE: &str = r#"
local heard = {}
local function card(title, emphasis, button)
  return {
    at = { role = "sidebar.row", daemon = "local", pane = "p1", side = "right" },
    emphasis = emphasis,
    card = { title = title, actions = button and { { id = button, label = "Next" } } or nil },
  }
end
zeno.action("guide", { title = "Show the guide" }, function()
  local id, why = ui.overlay("guide", card("Try a split", "spotlight", "next"))
  assert(id, why)
  return tostring(id)
end)
zeno.action("passing", { title = "Publish without a person" }, function()
  zeno.after("10ms", function() ui.overlay("passing", card("Meanwhile", "spotlight")) end)
  return "queued"
end)
zeno.action("crowd", { title = "Publish two" }, function()
  local first, why = ui.overlay("first", card("First", "spotlight"))
  local second, refused = ui.overlay("second", card("Second", "ring"))
  return tostring(first or why) .. " " .. tostring(second or refused)
end)
zeno.action("bound", { title = "Publish a card naming a shortcut" }, function()
  local id, why = ui.overlay("bound", {
    at = { role = "sidebar.row", daemon = "local", pane = "p1", side = "right" },
    card = { title = "Split", shortcut = "core.split_right" },
  })
  assert(id, why)
  return tostring(id)
end)
zeno.action("heard", { title = "What the plugin heard" }, function()
  return table.concat(heard, ",")
end)
zeno.on("ui.feedback", function(e)
  table.insert(heard, e.key .. ":" .. e.signal .. ":" .. (e.button or ""))
  if e.key == "guide" and e.signal == "visible" then
    ui.overlay("aside", card("While you look", "spotlight"))
  elseif e.key == "guide" and e.signal == "button" then
    ui.overlay("step-two", card("Step two", "spotlight"))
  end
end)
zeno.link_rule {
  id = "ticket", pattern = [[ZEN-([0-9]+)]], url = "https://tickets.example/$1",
  preview = { pin = true, overlay = { at = { role = "terminal.match", side = "above" },
    card = { title = "Ticket $1", body = { text = "Opened from $0" } } } },
}
local loads = 0
zeno.action("loads", { title = "How often a preview loaded" }, function() return tostring(loads) end)
zeno.link_rule {
  id = "issue", priority = 200, pattern = [[REF-([0-9]+)]], url = "https://tickets.example/$1",
  preview = function(ctx)
    loads = loads + 1
    local id = ctx.args.captures[1]
    if id == "0" then error("the tracker is down") end
    if id == "9" then return nil end
    zeno.exec({ "/bin/sleep", "0.3" })
    return { title = "Issue " .. id, status = "In review" }
  end,
}
"#;

#[test]
fn a_plugin_card_reaches_the_window_and_its_button_reaches_the_plugin() {
    let (_turn, _daemon) = window_with_plugin("");
    assert_eq!(run("user.guide"), "1");
    let changed = until_cards(|cards| has(cards, "Try a split"));
    let guide = card(&changed, "Try a split");
    assert_eq!(guide.provenance, "user on local");
    assert!(guide.answerable);
    assert_eq!(
        guide.emphasis(),
        OverlayCardEmphasis::Spotlight,
        "an action the person ran from the window may dim it"
    );

    let placed = lay_out(&changed);
    assert!(
        placed.placements.iter().any(|placed| {
            placed.id == guide.id
                && placed.presentation() == OverlayPresentation::Shown
                && placed.rect.is_some()
        }),
        "{placed:?}"
    );
    assert_ok(&respond(&changed, guide, presented()));
    let changed = until_cards(|cards| has(cards, "While you look"));
    assert_eq!(
        card(&changed, "While you look").emphasis(),
        OverlayCardEmphasis::Ring,
        "a card's appearing is nothing the person did"
    );

    // Coming to the front follows the daemon's overlays again, after which it holds nothing
    // visible until the window says so once more.
    assert_ok(&dispatch(request::Payload::WindowFocus(WindowFocus {
        focused: true,
        by_workspace: false,
    })));
    until(
        "the plugin to hear the card shown again on the new stream",
        || run("user.heard").matches("guide:visible:").count() == 2,
        || run("user.heard"),
    );
    let changed = until_cards(|cards| has(cards, "Try a split"));
    let guide = card(&changed, "Try a split");
    assert_ok(&respond(&changed, guide, overlay_response::Response::Button("next".into())));
    let changed = until_cards(|cards| has(cards, "Step two"));
    assert_eq!(
        card(&changed, "Step two").emphasis(),
        OverlayCardEmphasis::Spotlight,
        "answering the person's press may dim it"
    );
    until(
        "the plugin to hear the card shown and its button pressed",
        || run("user.heard").ends_with(",guide:button:next"),
        || run("user.heard"),
    );
}

#[test]
fn a_card_shortcut_reaches_the_window_as_the_binding_the_shell_spells() {
    let (_turn, _daemon) = window_with_plugin("");
    assert_eq!(run("user.bound"), "1");
    let changed = until_cards(|cards| has(cards, "Split"));
    let content = card(&changed, "Split").content.as_ref().expect("the card has content");
    let shortcut = content.shortcut.as_ref().expect("split_right is bound by default");
    assert_eq!(shortcut.action, "core.split_right");
    assert_eq!(shortcut.key, "KeyD");
    assert_eq!(shortcut.modifiers, ["super"]);
}

#[test]
fn a_publication_outside_any_gesture_gets_a_ring_for_its_spotlight() {
    let (_turn, _daemon) = window_with_plugin("");
    assert_eq!(run("user.passing"), "queued");
    let changed = until_cards(|cards| has(cards, "Meanwhile"));
    assert_eq!(card(&changed, "Meanwhile").emphasis(), OverlayCardEmphasis::Ring);
}

#[test]
fn plugin_ui_limits_reach_the_daemon_and_change_when_the_config_does() {
    let (_turn, daemon) = window_with_plugin(
        "[plugin_ui]\nmax_overlays_per_publisher = 1\nallow_spotlight = false\n",
    );
    assert_eq!(run("user.crowd"), "1 limit", "the second is past one overlay per publisher");
    let changed = until_cards(|cards| has(cards, "First"));
    assert_eq!(
        card(&changed, "First").emphasis(),
        OverlayCardEmphasis::None,
        "allow_spotlight = false draws no spotlight and no ring in its place"
    );

    daemon.zeno_config_with("[plugin_ui]\nmax_overlays_per_publisher = 2\n");
    assert_ok(&dispatch(request::Payload::ReloadConfig(ReloadConfig {
        wait_for_plugins: true,
        ..ReloadConfig::default()
    })));
    let published = run("user.crowd");
    let (first, second) = published.split_once(' ').expect("two answers");
    assert!(first.parse::<u64>().is_ok() && second.parse::<u64>().is_ok(), "{published}");
    let changed = until_cards(|cards| has(cards, "Second"));
    assert_eq!(card(&changed, "First").emphasis(), OverlayCardEmphasis::Spotlight);
}

#[test]
fn a_link_rule_card_is_made_from_the_match_and_pinned() {
    let (_turn, _daemon) = window_with_plugin("");
    let rules = until_link_rules(|rules| rules.rules.iter().any(|rule| rule.overlay_preview));
    let rule = rules.rules.iter().find(|rule| rule.overlay_preview).expect("checked above");
    assert!(rule.pin, "a pinning rule says so to the renderer");

    let started = dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: "lm-1".into(),
        change: Some(link_match_overlay::Change::Started(LinkMatchStarted {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            revision: rules.revision,
            rule: rule.label.clone(),
            matched: Some(Match {
                text: b"ZEN-42".to_vec(),
                captures: vec![Capture { value: Some(b"42".to_vec()) }],
            }),
        })),
    }));
    assert_ok(&started);
    let changed = until_cards(|cards| has(cards, "Ticket 42"));
    let target = changed.targets.iter().find(|target| target.match_handle == "lm-1");
    assert_eq!(target.map(OverlayTarget::role), Some(OverlayTargetRole::TerminalMatch));
    assert_ok(&dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: "lm-1".into(),
        change: Some(link_match_overlay::Change::Pinned(LinkMatchPinned {})),
    })));
    let pinned = until_cards(|cards| {
        cards
            .iter()
            .any(|card| title(card) == "Ticket 42" && card.layer() == OverlayLayer::PinnedLink)
    });
    let placed = lay_out(&pinned);
    assert!(
        placed.placements.iter().any(|placed| {
            placed.presentation() == OverlayPresentation::Shown && placed.arrow_tip.is_some()
        }),
        "{placed:?}"
    );
}

#[test]
fn a_loading_card_is_replaced_by_the_plugins_and_shown_again_without_a_call() {
    let (_turn, _daemon) = window_with_plugin("");
    hover("lm-1", "7");
    let changed = until_cards(|cards| has(cards, "REF-7"));
    assert_eq!(status(card(&changed, "REF-7")), "Loading\u{2026}");
    let changed = until_cards(|cards| has(cards, "Issue 7"));
    assert_eq!(status(card(&changed, "Issue 7")), "In review");
    assert!(!has(&changed.cards, "REF-7"), "the loaded card takes the first one's place");

    leave("lm-1");
    until_cards(<[OverlayCardView]>::is_empty);
    hover("lm-2", "7");
    let changed = until_cards(|cards| !cards.is_empty());
    assert!(has(&changed.cards, "Issue 7"), "the kept card is the first thing drawn");
    assert_eq!(run("user.loads"), "1");
}

#[test]
fn a_pointer_that_only_passes_over_a_match_asks_the_plugin_nothing() {
    let (_turn, _daemon) = window_with_plugin("");
    for at in 1..=5 {
        hover(&format!("lm-{at}"), "5");
        leave(&format!("lm-{at}"));
    }
    hover("lm-last", "8");
    until_cards(|cards| has(cards, "Issue 8"));
    assert_eq!(run("user.loads"), "1", "only the match the pointer rested on was loaded");
}

#[test]
fn a_card_that_loads_after_the_pointer_left_is_never_drawn() {
    let (_turn, _daemon) = window_with_plugin("");
    hover("lm-1", "6");
    until("the plugin to be asked", || run("user.loads") == "1", || run("user.loads"));
    leave("lm-1");
    hover("lm-2", "8");
    until_cards(|cards| has(cards, "Issue 8"));
    let drawn = CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(!drawn.iter().any(|changed| has(&changed.cards, "Issue 6")));
}

#[test]
fn a_preview_that_fails_or_has_nothing_to_show_stops_saying_it_loads() {
    let (_turn, _daemon) = window_with_plugin("");
    hover("lm-1", "0");
    until_cards(|cards| cards.iter().any(|card| status(card) == "Preview unavailable"));
    leave("lm-1");
    hover("lm-2", "9");
    until_cards(|cards| cards.iter().any(|card| title(card) == "REF-9" && status(card).is_empty()));
}

#[test]
fn a_window_is_told_its_cards_in_revision_order_while_threads_change_them() {
    let (_turn, _daemon) = window_with_plugin("[plugin_ui]\nlink_preview_delay_ms = 0\n");
    hover("lm-0", "0");
    leave("lm-0");
    std::thread::scope(|scope| {
        for thread in 0..4 {
            scope.spawn(move || {
                for at in 0..50 {
                    let handle = format!("lm-{thread}-{at}");
                    hover(&handle, "0");
                    leave(&handle);
                }
            });
        }
    });
    let told = CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let revisions: Vec<u64> = told.iter().map(|changed| changed.revision).collect();
    assert!(revisions.is_sorted_by(|before, after| before < after), "{revisions:?}");
}

#[test]
fn new_plugin_code_ends_matches_made_against_the_same_loading_rule() {
    let (_turn, daemon) = window_with_plugin("");
    let before = until_link_rules(|rules| rules.rules.iter().any(|r| r.label.contains("`issue`")));
    hover("lm-1", "7");
    until_cards(|cards| has(cards, "Issue 7"));
    fs::write(daemon.root().join("init.lua"), format!("{GUIDE}\n-- edited")).unwrap();
    assert_ok(&dispatch(request::Payload::ReloadConfig(ReloadConfig::default())));
    let after = until_link_rules(|rules| rules.revision > before.revision);
    assert_eq!(after.rules, before.rules, "only the code behind the rule changed");
}

#[test]
fn a_clients_overlay_is_withdrawn_when_it_disconnects() {
    let (_turn, daemon) = window_with_plugin("");
    let mut client = daemon.connect();
    let put = daemon_proto::request::Service::Overlay(daemon_proto::OverlayRequest {
        request: Some(daemon_proto::overlay_request::Request::Put(daemon_proto::PutOverlay {
            key: "build".into(),
            spec: Some(daemon_proto::OverlaySpec {
                at: Some(daemon_proto::OverlayAnchor {
                    role: daemon_proto::OverlayRole::Pane.into(),
                    daemon: Some("local".into()),
                    pane: Some("p1".into()),
                    position: daemon_proto::OverlayPosition::TopRight.into(),
                    ..Default::default()
                }),
                card: Some(daemon_proto::OverlayCard {
                    title: Some("Building".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        })),
    });
    assert_eq!(client.ask(put).outcome(), daemon_proto::Outcome::Done);
    let changed = until_cards(|cards| has(cards, "Building"));
    assert!(card(&changed, "Building").provenance.ends_with(" on local"));
    drop(client);
    until_cards(|cards| !has(cards, "Building"));
}

// --- the window, its daemon and its plugin --------------------------------------------------

/// Puts the pointer on `REF-<id>` in the pane p1.
fn hover(handle: &str, id: &str) {
    let named = |rules: &TerminalLinkRules| {
        rules.rules.iter().find(|rule| rule.label.contains("`issue`")).cloned()
    };
    let rules = until_link_rules(|rules| named(rules).is_some());
    let rule = named(&rules).expect("checked above");
    assert_ok(&dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: handle.into(),
        change: Some(link_match_overlay::Change::Started(LinkMatchStarted {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            revision: rules.revision,
            rule: rule.label,
            matched: Some(Match {
                text: format!("REF-{id}").into_bytes(),
                captures: vec![Capture { value: Some(id.into()) }],
            }),
        })),
    })));
}

fn leave(handle: &str) {
    assert_ok(&dispatch(request::Payload::LinkMatchOverlay(LinkMatchOverlay {
        handle: handle.into(),
        change: Some(link_match_overlay::Change::Ended(LinkMatchEnded::default())),
    })));
}

fn status(card: &OverlayCardView) -> &str {
    card.content.as_ref().map_or("", |content| content.status.as_str())
}

static CHANGED: Mutex<Vec<OverlaysChanged>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::OverlaysChanged(changed)) = event.payload {
        CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(changed);
    }
}

/// A card on one of a daemon's panes is drawn there after the daemon hands its panes to a
/// successor, and the panes still take what is typed.
///
/// A daemon names a pane in its cards by its own identity, which the window learns by asking.
/// The window forgets it when the daemon goes away, and used to ask only when it first followed
/// the daemon, so after a handover every card on a pane was suspended as aimed at a pane that
/// was gone, while cards on the window still showed.
#[test]
fn a_card_on_a_pane_is_drawn_there_after_its_daemon_hands_over() {
    let (_turn, mut daemon) = window_with_plugin("");
    assert_eq!(run("user.guide"), "1");
    assert!(shown(&until_cards(|cards| has(cards, "Try a split")), "Try a split"));

    let handed = daemon.replace(None);
    assert_eq!(handed.outcome(), daemon_proto::Outcome::Done, "{}", handed.reason);
    until_cards(|cards| !has(cards, "Try a split"));
    until(
        "the successor to load the plugin and publish the card again",
        || matches!(answer("user.guide").payload, Some(response::Payload::Ok(_))),
        || format!("it answers {:?}", answer("user.guide").payload),
    );
    let changed = until_cards(|cards| has(cards, "Try a split"));
    assert!(shown(&changed, "Try a split"), "{:?}", lay_out(&changed));

    assert_ok(&dispatch(request::Payload::SendToPane(SendToPane {
        pane_id: "p1".to_string(),
        text: "echo zeno-after-handover\r".to_string(),
        ..SendToPane::default()
    })));
    until_text(&mut daemon.connect(), "p1", "zeno-after-handover");
}

/// Whether a layout pass with every target visible shows the card titled `wanted`.
fn shown(changed: &OverlaysChanged, wanted: &str) -> bool {
    let id = &card(changed, wanted).id;
    lay_out(changed).placements.iter().any(|placed| {
        &placed.id == id
            && placed.presentation() == OverlayPresentation::Shown
            && placed.rect.is_some()
    })
}

/// A window showing the daemon's one pane, p1, with the guide plugin as the user's `init.lua`
/// and `plugin_ui` in the config file.
fn window_with_plugin(plugin_ui: &str) -> (zeno::testing::Turn, Daemon) {
    let turn = zeno::testing::fresh_session();
    CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    zeno::ffi::zeno_set_event_callback(Some(note));
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    fs::write(daemon.root().join("init.lua"), GUIDE).unwrap();
    let config = daemon.zeno_config_with(plugin_ui);
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the plugin's actions to load",
        || matches!(answer("user.heard").payload, Some(response::Payload::Ok(_))),
        || format!("it answers {:?}", answer("user.heard").payload),
    );
    (turn, daemon)
}

fn until_cards(holds: impl Fn(&[OverlayCardView]) -> bool) -> OverlaysChanged {
    let last = || CHANGED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last().cloned();
    until(
        "the window to be told its overlays",
        || last().is_some_and(|changed| holds(&changed.cards)),
        || format!("it was last told {:?}", last()),
    );
    last().expect("checked above")
}

fn until_link_rules(holds: impl Fn(&TerminalLinkRules) -> bool) -> TerminalLinkRules {
    let read = || match dispatch(request::Payload::ReadAppearance(ReadAppearance {})).payload {
        Some(response::Payload::Appearance(appearance)) => appearance.link_rules,
        other => panic!("expected appearance, got {other:?}"),
    };
    until(
        "the plugin's link rules to reach the window",
        || read().is_some_and(|rules| holds(&rules)),
        || format!("it has {:?}", read()),
    );
    read().expect("checked above")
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

/// A layout pass with every target visible and every card measured.
fn lay_out(changed: &OverlaysChanged) -> OverlayLayout {
    let asked = LayoutOverlays {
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
                    x_pt: 300.0,
                    y_pt: 300.0,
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
    };
    match dispatch(request::Payload::LayoutOverlays(asked)).payload {
        Some(response::Payload::OverlayLayout(layout)) => layout,
        other => panic!("a layout pass was answered {other:?}"),
    }
}

fn presented() -> overlay_response::Response {
    overlay_response::Response::Presented(OverlayPresented {
        visible: true,
        because: OverlayVisibility::Unspecified.into(),
    })
}

fn respond(
    changed: &OverlaysChanged,
    card: &OverlayCardView,
    response: overlay_response::Response,
) -> Response {
    dispatch(request::Payload::OverlayResponse(OverlayResponse {
        card: card.id.clone(),
        generation: card.generation,
        revision: changed.revision,
        response: Some(response),
    }))
}

fn answer(action: &str) -> Response {
    dispatch(request::Payload::RunAction(RunAction {
        action: action.to_string(),
        pane: "p1".to_string(),
        ..RunAction::default()
    }))
}

fn run(action: &str) -> String {
    match answer(action).payload {
        Some(response::Payload::Ok(ok)) => ok.note,
        other => panic!("{action} answered {other:?}"),
    }
}

fn dispatch(payload: request::Payload) -> Response {
    let reply = zeno::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
