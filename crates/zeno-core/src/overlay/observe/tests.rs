use super::*;

fn pane(name: &str) -> PaneRef {
    PaneRef { daemon: "laptop".into(), pane: name.into() }
}

fn card(generation: u64) -> CardId {
    CardId { daemon: "laptop".into(), instance: 7, generation }
}

fn shown(effect: Effect, generation: u64) -> Observer {
    let mut observer = Observer::default();
    observer.watch(card(generation), "guide", effect, pane("finch"), "window-1", Some("t1"));
    observer.set_visible(&card(generation), true);
    observer
}

fn gesture(id: &str, gesture: Gesture) -> Invocation {
    Invocation { id: id.into(), window: "window-1".into(), tab: Some("t1".into()), gesture }
}

fn effects(credits: &[Credit]) -> Vec<(u64, Effect, &str)> {
    credits
        .iter()
        .map(|credit| (credit.card.generation, credit.effect, credit.invocation.as_str()))
        .collect()
}

#[test]
fn an_accepted_split_of_the_subject_is_credited_once() {
    let mut observer = shown(Effect::PaneSplitRight, 1);
    assert_eq!(
        observer.begin(gesture("i1", Gesture::SplitRight { pane: pane("finch") })),
        [card(1)]
    );
    let credits = observer.complete("i1", &Outcome::Split);
    assert_eq!(effects(&credits), [(1, Effect::PaneSplitRight, "i1")]);
    assert_eq!(credits[0].subject, pane("finch"));
    assert!(!observer.is_observing(&card(1)), "spent");
}

#[test]
fn a_double_click_earns_one_credit() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.begin(gesture("i2", Gesture::Select { pane: Some(pane("finch")) }));
    assert_eq!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).len(), 1);
    assert!(observer.complete("i2", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn a_refused_split_credits_nothing_and_leaves_the_observer_watching() {
    let mut observer = shown(Effect::PaneSplitRight, 1);
    observer.begin(gesture("i1", Gesture::SplitRight { pane: pane("finch") }));
    assert!(observer.complete("i1", &Outcome::Refused).is_empty());
    assert!(observer.is_observing(&card(1)));
    observer.begin(gesture("i2", Gesture::SplitRight { pane: pane("finch") }));
    assert_eq!(observer.complete("i2", &Outcome::Split).len(), 1, "a retry still counts");
}

#[test]
fn only_the_focus_that_survives_coalescing_counts() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.begin(gesture("i2", Gesture::Select { pane: Some(pane("otter")) }));
    assert!(observer.complete("i1", &Outcome::Superseded).is_empty());
    assert!(
        observer.complete("i2", &Outcome::Selected { pane: pane("otter") }).is_empty(),
        "another pane"
    );
    assert!(observer.is_observing(&card(1)));
}

#[test]
fn selecting_another_pane_or_splitting_another_pane_is_not_the_subjects_effect() {
    let mut observer = shown(Effect::PaneSplitRight, 1);
    assert!(observer.begin(gesture("i1", Gesture::SplitRight { pane: pane("otter") })).is_empty());
    assert!(observer.complete("i1", &Outcome::Split).is_empty());
}

#[test]
fn a_gesture_in_a_second_window_credits_nothing() {
    let mut observer = shown(Effect::PaneSelected, 1);
    let mut elsewhere = gesture("i1", Gesture::Select { pane: Some(pane("finch")) });
    elsewhere.window = "window-2".into();
    assert!(observer.begin(elsewhere).is_empty());
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn an_outcome_nobody_began_credits_nothing() {
    // A program's request, a restore or a reconciliation echo carries no invocation, so the
    // shell never begins one for it.
    let mut observer = shown(Effect::PaneSelected, 1);
    assert!(observer.complete("unbegun", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn a_gesture_before_the_overlay_shows_earns_no_credit() {
    let mut observer = Observer::default();
    observer.watch(card(1), "guide", Effect::PaneSelected, pane("finch"), "window-1", None);
    assert!(
        observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) })).is_empty(),
        "not yet visible"
    );
    observer.set_visible(&card(1), true);
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn a_replaced_generation_is_not_credited_with_the_old_ones_gesture() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.end(&card(1));
    observer.watch(card(2), "guide", Effect::PaneSelected, pane("finch"), "window-1", None);
    observer.set_visible(&card(2), true);
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).is_empty());
    assert!(observer.is_observing(&card(2)));
}

#[test]
fn a_reconnection_forgets_every_gesture_against_the_old_cards() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.forget_daemon("laptop");
    observer.watch(card(1), "guide", Effect::PaneSelected, pane("finch"), "window-1", None);
    observer.set_visible(&card(1), true);
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn a_tagged_gesture_finishes_while_its_card_is_covered() {
    let mut observer = shown(Effect::OmniBarOpened, 1);
    observer.begin(gesture("i1", Gesture::OmniBar));
    // Opening the picker covers the guide that asked for it.
    observer.set_visible(&card(1), false);
    assert_eq!(observer.complete("i1", &Outcome::OmniBarOpened).len(), 1);
}

#[test]
fn a_suspended_card_is_not_tagged() {
    let mut observer = shown(Effect::OmniBarOpened, 1);
    observer.set_visible(&card(1), false);
    assert!(observer.begin(gesture("i1", Gesture::OmniBar)).is_empty());
}

#[test]
fn a_new_tab_matches_the_tab_it_was_made_from_across_the_switch() {
    let mut observer = shown(Effect::TabCreated, 1);
    observer.begin(gesture("i1", Gesture::NewTab));
    // The new tab is now active, which hides the tab-scoped guide.
    observer.set_visible(&card(1), false);
    let credits = observer.complete("i1", &Outcome::TabCreated { window: "window-1".into() });
    assert_eq!(effects(&credits), [(1, Effect::TabCreated, "i1")]);

    let mut other = shown(Effect::TabCreated, 2);
    let mut from_elsewhere = gesture("i2", Gesture::NewTab);
    from_elsewhere.tab = Some("t9".into());
    assert!(other.begin(from_elsewhere).is_empty(), "made from another tab");
}

#[test]
fn the_zoom_toggle_produces_whichever_effect_it_had() {
    let mut zoomed = shown(Effect::TabZoomed, 1);
    zoomed.begin(gesture("i1", Gesture::ToggleZoom { pane: pane("finch") }));
    let both = Outcome::Zoom { before: Vec::new(), after: vec![pane("finch"), pane("otter")] };
    assert!(zoomed.complete("i1", &both).is_empty(), "the subject must be the whole zoom set");
    zoomed.begin(gesture("i2", Gesture::ToggleZoom { pane: pane("finch") }));
    let alone = Outcome::Zoom { before: Vec::new(), after: vec![pane("finch")] };
    assert_eq!(zoomed.complete("i2", &alone).len(), 1);

    let mut unzoomed = shown(Effect::TabUnzoomed, 2);
    unzoomed.begin(gesture("i3", Gesture::Unzoom));
    let cleared = Outcome::Zoom { before: vec![pane("finch")], after: Vec::new() };
    assert_eq!(unzoomed.complete("i3", &cleared).len(), 1);
}

#[test]
fn an_uncertain_outcome_credits_nothing() {
    let mut observer = shown(Effect::PaneFloated, 1);
    observer.begin(gesture("i1", Gesture::Float { pane: pane("finch") }));
    assert!(observer.complete("i1", &Outcome::Uncertain).is_empty());
}

#[test]
fn a_closed_window_forgets_its_cards_and_gestures() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.forget_window("window-1");
    assert!(!observer.is_pending("i1"));
    assert!(!observer.is_observing(&card(1)));
}

#[test]
fn gestures_whose_outcome_never_arrives_are_bounded() {
    let mut observer = shown(Effect::PaneSelected, 1);
    for n in 0..=MAX_PENDING_GESTURES {
        observer.begin(gesture(&format!("i{n}"), Gesture::Select { pane: Some(pane("finch")) }));
    }
    assert!(!observer.is_pending("i0"));
    assert!(observer.is_pending(&format!("i{MAX_PENDING_GESTURES}")));
}

#[test]
fn a_numbered_chord_is_credited_with_the_pane_it_selected() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: None }));
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("otter") }).is_empty());
    observer.begin(gesture("i2", Gesture::Select { pane: None }));
    assert_eq!(observer.complete("i2", &Outcome::Selected { pane: pane("finch") }).len(), 1);
}

#[test]
fn a_selection_that_gave_way_to_a_later_move_is_not_credited() {
    // The focus was restored but the keyboard had moved on, so it rests on another pane.
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("otter") }).is_empty());
}

#[test]
fn a_retry_under_the_same_invocation_keeps_its_first_tags() {
    let mut observer = shown(Effect::PaneSelected, 1);
    observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) }));
    observer.end(&card(1));
    observer.watch(card(2), "guide", Effect::PaneSelected, pane("finch"), "window-1", None);
    observer.set_visible(&card(2), true);
    assert!(
        observer.begin(gesture("i1", Gesture::Select { pane: Some(pane("finch")) })).is_empty()
    );
    assert!(observer.complete("i1", &Outcome::Selected { pane: pane("finch") }).is_empty());
}

#[test]
fn moving_the_zoom_to_another_pane_does_not_unzoom_the_tab() {
    let mut observer = shown(Effect::TabUnzoomed, 1);
    observer.begin(gesture("i1", Gesture::ToggleZoom { pane: pane("otter") }));
    let moved = Outcome::Zoom { before: vec![pane("finch")], after: vec![pane("otter")] };
    assert!(observer.complete("i1", &moved).is_empty());
}
