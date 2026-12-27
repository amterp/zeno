// Placements land on device pixels, so every coordinate compared here is exact.
#![allow(clippy::float_cmp)]

use super::*;

const SAFE: Rect = Rect { x_pt: 0.0, y_pt: 0.0, width_pt: 1000.0, height_pt: 800.0 };

fn target(id: &str, rect: Rect) -> TargetGeometry {
    TargetGeometry {
        id: id.into(),
        visibility: Visibility::Visible,
        visible_rect: Some(rect),
        pane_body_rect: None,
    }
}

fn beside(id: &str, at: &str, side: Side) -> CardRequest {
    CardRequest {
        id: id.into(),
        target: at.into(),
        target_card: None,
        placement: Placement::Beside { side, gap_pt: 8.0 },
        layer: Layer::Guide,
        sequence: 1,
        publisher: "tour".into(),
        emphasis: Emphasis::None,
        has_content: true,
    }
}

fn inside(id: &str, at: &str, position: Position, sequence: u64) -> CardRequest {
    CardRequest {
        id: id.into(),
        target: at.into(),
        target_card: None,
        placement: Placement::Inside { position, inset_pt: 16.0 },
        layer: Layer::Hud,
        sequence,
        publisher: "build".into(),
        emphasis: Emphasis::None,
        has_content: true,
    }
}

fn geometry(targets: Vec<TargetGeometry>, measured: &[(&str, f64, f64)]) -> Geometry {
    Geometry {
        safe_rect: SAFE,
        targets,
        reserved: Vec::new(),
        pane_headers: Vec::new(),
        measured: measured
            .iter()
            .map(|&(id, width_pt, height_pt)| (id.to_string(), Size { width_pt, height_pt }))
            .collect(),
        backing_scale: 1.0,
        focused_card: None,
        expanded_stacks: Vec::new(),
    }
}

fn place(geometry: &Geometry, cards: &[CardRequest]) -> Layout {
    Placer::default().place(geometry, cards, &Limits::default())
}

fn placement<'a>(layout: &'a Layout, id: &str) -> &'a CardPlacement {
    layout.placements.iter().find(|placement| placement.id == id).expect("every card is placed")
}

fn rect(layout: &Layout, id: &str) -> Rect {
    placement(layout, id).rect.unwrap_or_else(|| panic!("{id} has no rect: {layout:?}"))
}

#[test]
fn a_card_beside_a_row_sits_level_with_it_and_points_at_its_middle() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let layout = place(
        &geometry(vec![target("row", row)], &[("c", 240.0, 80.0)]),
        &[beside("c", "row", Side::Right)],
    );
    let card = placement(&layout, "c");
    assert_eq!(card.presentation, Presentation::Shown);
    assert_eq!(card.side, Some(Side::Right));
    assert_eq!(card.fallback, Fallback::None);
    assert_eq!(card.rect, Some(Rect::new(208.0, 72.0, 240.0, 80.0)));
    assert_eq!(card.arrow_tip, Some(Point { x_pt: 200.0, y_pt: 112.0 }));
}

#[test]
fn a_side_with_no_room_flips_to_the_opposite_one() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let layout = place(
        &geometry(vec![target("row", row)], &[("c", 240.0, 80.0)]),
        &[beside("c", "row", Side::Left)],
    );
    let card = placement(&layout, "c");
    assert_eq!((card.side, card.fallback), (Some(Side::Right), Fallback::Flipped));
}

#[test]
fn auto_takes_the_side_with_the_most_free_room() {
    let header = Rect::new(300.0, 0.0, 400.0, 24.0);
    let layout = place(
        &geometry(vec![target("header", header)], &[("c", 240.0, 80.0)]),
        &[beside("c", "header", Side::Auto)],
    );
    let card = placement(&layout, "c");
    assert_eq!((card.side, card.fallback), (Some(Side::Below), Fallback::None));
    assert!(!card.rect.unwrap().overlaps(&header), "the target stays usable");
}

#[test]
fn an_automatic_header_card_uses_the_neighboring_pane() {
    let header = Rect::new(600.0, 0.0, 400.0, 24.0);
    let body = Rect::new(600.0, 24.0, 400.0, 776.0);
    let mut pane = target("header", header);
    pane.pane_body_rect = Some(body);
    let measured = geometry(vec![pane], &[("tour", 300.0, 170.0)]);

    let auto = place(&measured, &[beside("tour", "header", Side::Auto)]);
    assert!(!rect(&auto, "tour").overlaps(&body));
    let card = placement(&auto, "tour");
    assert_eq!(card.side, Some(Side::Left));
    assert_eq!(card.arrow_tip, Some(Point { x_pt: header.x_pt, y_pt: header.center_y() }));

    let explicit = place(&measured, &[beside("tour", "header", Side::Below)]);
    assert!(rect(&explicit, "tour").overlaps(&body));
    assert_eq!(placement(&explicit, "tour").side, Some(Side::Below));
}

#[test]
fn an_automatic_header_card_can_use_the_pane_below_its_target() {
    let mut pane = target("header", Rect::new(0.0, 0.0, 1000.0, 24.0));
    let body = Rect::new(0.0, 24.0, 1000.0, 376.0);
    pane.pane_body_rect = Some(body);
    let measured = geometry(vec![pane], &[("tour", 300.0, 170.0)]);
    let layout = place(&measured, &[beside("tour", "header", Side::Auto)]);
    assert!(rect(&layout, "tour").y_pt >= body.bottom());
    assert!(placement(&layout, "tour").arrow_tip.is_none(), "the arrow would cross the pane");
}

#[test]
fn a_header_card_can_cover_content_when_the_target_fills_the_window() {
    let mut pane = target("header", Rect::new(0.0, 0.0, 1000.0, 24.0));
    let body = Rect::new(0.0, 24.0, 1000.0, 776.0);
    pane.pane_body_rect = Some(body);
    let measured = geometry(vec![pane], &[("tour", 300.0, 170.0)]);
    let layout = place(&measured, &[beside("tour", "header", Side::Auto)]);
    assert!(rect(&layout, "tour").overlaps(&body));
    assert_eq!(placement(&layout, "tour").side, Some(Side::Below));
}

#[test]
fn an_automatic_body_card_can_stay_outside_a_partly_covered_pane() {
    let body = Rect::new(600.0, 0.0, 400.0, 800.0);
    let mut pane = target("pane.body:local/pane", Rect::new(600.0, 0.0, 400.0, 80.0));
    pane.visibility = Visibility::Clipped;
    pane.pane_body_rect = Some(body);
    let measured = geometry(vec![pane], &[("tour", 300.0, 170.0)]);
    let layout = place(&measured, &[beside("tour", "pane.body:local/pane", Side::Auto)]);
    assert!(!rect(&layout, "tour").overlaps(&body));
    assert_eq!(placement(&layout, "tour").side, Some(Side::Left));
}

#[test]
fn a_tie_goes_to_the_side_the_card_took_last() {
    let middle = Rect::new(450.0, 390.0, 100.0, 20.0);
    let mut placer = Placer::default();
    let cards = [beside("c", "t", Side::Auto)];
    let mut blocked = geometry(vec![target("t", middle)], &[("c", 240.0, 80.0)]);
    blocked
        .reserved
        .push(Reserved { rect: Rect::new(0.0, 418.0, 1000.0, 382.0), layer: Layer::Sheet });
    let first = placer.place(&blocked, &cards, &Limits::default());
    assert_eq!(placement(&first, "c").side, Some(Side::Above), "below was taken");

    let open = geometry(vec![target("t", middle)], &[("c", 240.0, 80.0)]);
    let again = placer.place(&open, &cards, &Limits::default());
    assert_eq!(placement(&again, "c").side, Some(Side::Above), "above and below now tie");
    let fresh = place(&open, &cards);
    assert_eq!(placement(&fresh, "c").side, Some(Side::Below), "a card with no history");
}

#[test]
fn the_arrow_stays_on_the_straight_part_of_the_cards_edge() {
    let corner = Rect::new(995.0, 100.0, 5.0, 20.0);
    let layout = place(
        &geometry(vec![target("t", corner)], &[("c", 200.0, 60.0)]),
        &[beside("c", "t", Side::Below)],
    );
    let card = placement(&layout, "c");
    assert_eq!(card.rect, Some(Rect::new(800.0, 128.0, 200.0, 60.0)));
    assert_eq!(card.fallback, Fallback::Clamped, "moved to stay inside the safe area");
    assert_eq!(card.arrow_tip, Some(Point { x_pt: 1000.0 - ARROW_CORNER_PT, y_pt: 120.0 }));
}

#[test]
fn a_card_never_covers_the_message_stack() {
    let mut measured =
        geometry(vec![target("t", Rect::new(600.0, 50.0, 50.0, 20.0))], &[("c", 240.0, 80.0)]);
    let banners = Rect::new(700.0, 0.0, 300.0, 200.0);
    measured.reserved.push(Reserved { rect: banners, layer: Layer::Messages });
    let layout = place(&measured, &[beside("c", "t", Side::Right)]);
    let card = placement(&layout, "c");
    assert_eq!((card.side, card.fallback), (Some(Side::Left), Fallback::Flipped));
    assert!(!card.rect.unwrap().overlaps(&banners));
}

#[test]
fn a_chrome_card_stays_readable_as_the_omni_bar_opens_resizes_and_closes() {
    let chrome = Rect::new(0.0, 0.0, 760.0, 28.0);
    let mut measured = geometry(vec![target("window.chrome", chrome)], &[("tour", 300.0, 156.0)]);
    measured.safe_rect = Rect::new(190.0, 28.0, 570.0, 712.0);
    let mut card = beside("tour", "window.chrome", Side::Auto);
    card.emphasis = Emphasis::Ring;
    let cards = [card];
    let limits = Limits::default();
    let mut placer = Placer::default();

    let initial = placer.place(&measured, &cards, &limits);
    let original = rect(&initial, "tour");
    assert!(placement(&initial, "tour").arrow_tip.is_some());
    for height_pt in [452.0, 132.0] {
        let picker = Rect::new(80.0, 72.0, 600.0, height_pt);
        assert!(original.overlaps(&picker), "the picker covers the usual position");
        measured.reserved = vec![Reserved { rect: picker, layer: Layer::Sheet }];
        let moved = placer.place(&measured, &cards, &limits);
        let card = placement(&moved, "tour");
        let shown = rect(&moved, "tour");
        assert!(measured.safe_rect.contains(&shown));
        assert!(shown.y_pt >= picker.bottom(), "the narrow window has room below the picker");
        assert_eq!(card.ring, Some(chrome));
        assert!(card.arrow_tip.is_none(), "an arrow back to chrome would cross the picker");
    }

    measured.reserved.clear();
    let closed = placer.place(&measured, &cards, &limits);
    assert_eq!(rect(&closed, "tour"), original);
    assert!(placement(&closed, "tour").arrow_tip.is_some());
}

#[test]
fn a_card_can_point_to_the_omni_bar_while_the_panel_reserves_its_space() {
    let picker = Rect::new(200.0, 72.0, 600.0, 168.0);
    let mut measured = geometry(vec![target("window.omni_bar", picker)], &[("tour", 300.0, 100.0)]);
    measured.reserved = vec![Reserved { rect: picker, layer: Layer::Sheet }];
    let shown = place(&measured, &[beside("tour", "window.omni_bar", Side::Auto)]);
    assert!(!rect(&shown, "tour").overlaps(&picker));
    assert_eq!(placement(&shown, "tour").arrow_tip.unwrap().y_pt, picker.bottom());
}

#[test]
fn a_higher_layer_may_cover_room_a_lower_one_reserved() {
    let mut measured =
        geometry(vec![target("t", Rect::new(600.0, 50.0, 50.0, 20.0))], &[("c", 240.0, 80.0)]);
    measured
        .reserved
        .push(Reserved { rect: Rect::new(700.0, 0.0, 300.0, 200.0), layer: Layer::Hud });
    let layout = place(&measured, &[beside("c", "t", Side::Right)]);
    assert_eq!(placement(&layout, "c").side, Some(Side::Right));
}

#[test]
fn a_clipped_row_is_pointed_at_where_it_shows() {
    let measured = geometry(
        vec![TargetGeometry {
            id: "row".into(),
            visibility: Visibility::Clipped,
            visible_rect: Some(Rect::new(0.0, 760.0, 200.0, 10.0)),
            pane_body_rect: None,
        }],
        &[("c", 240.0, 80.0)],
    );
    let layout = place(&measured, &[beside("c", "row", Side::Right)]);
    let card = placement(&layout, "c");
    assert_eq!(card.arrow_tip, Some(Point { x_pt: 200.0, y_pt: 765.0 }));
    assert!(SAFE.contains(&card.rect.unwrap()));
}

#[test]
fn a_target_out_of_sight_suspends_its_card_without_a_last_known_rect() {
    for visibility in
        [Visibility::Covered, Visibility::Folded, Visibility::Hidden, Visibility::Gone]
    {
        let measured = geometry(
            vec![TargetGeometry {
                id: "t".into(),
                visibility,
                visible_rect: None,
                pane_body_rect: None,
            }],
            &[("c", 240.0, 80.0)],
        );
        let layout = place(&measured, &[beside("c", "t", Side::Right)]);
        let card = placement(&layout, "c");
        assert_eq!(card.presentation, Presentation::Suspended);
        assert_eq!(card.suspended_because, Some(visibility));
        assert_eq!((card.rect, card.arrow_tip), (None, None));
    }
    let unreported =
        place(&geometry(Vec::new(), &[("c", 240.0, 80.0)]), &[beside("c", "t", Side::Right)]);
    assert_eq!(placement(&unreported, "c").suspended_because, Some(Visibility::Gone));
}

#[test]
fn a_header_under_a_float_suspends_its_guide() {
    // The shell reports a target a float sits over as covered, and the part left showing as
    // too thin to point at reads the same.
    let sliver = TargetGeometry {
        id: "header".into(),
        visibility: Visibility::Clipped,
        visible_rect: Some(Rect::new(100.0, 100.0, 400.0, 1.0)),
        pane_body_rect: None,
    };
    let layout = place(
        &geometry(vec![sliver], &[("c", 240.0, 80.0)]),
        &[beside("c", "header", Side::Below)],
    );
    assert_eq!(placement(&layout, "c").suspended_because, Some(Visibility::Covered));
}

#[test]
fn two_attached_cards_never_overlap() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let mut second = beside("b", "row", Side::Right);
    second.sequence = 2;
    let layout = place(
        &geometry(vec![target("row", row)], &[("a", 150.0, 80.0), ("b", 150.0, 80.0)]),
        &[beside("a", "row", Side::Right), second],
    );
    let (a, b) = (placement(&layout, "a"), placement(&layout, "b"));
    assert_eq!(b.side, Some(Side::Right), "the newer card is placed first");
    assert_eq!((a.side, a.fallback), (Some(Side::Below), Fallback::Flipped));
    assert!(!a.rect.unwrap().overlaps(&b.rect.unwrap()));
}

#[test]
fn a_guide_with_no_safe_side_suspends() {
    let mut tight =
        geometry(vec![target("t", Rect::new(10.0, 10.0, 80.0, 20.0))], &[("c", 240.0, 80.0)]);
    tight.safe_rect = Rect::new(0.0, 0.0, 100.0, 40.0);
    let layout = place(&tight, &[beside("c", "t", Side::Auto)]);
    let card = placement(&layout, "c");
    assert_eq!((card.presentation, card.fallback), (Presentation::Suspended, Fallback::Suspended));
    assert_eq!(card.suspended_because, Some(Visibility::Covered));
}

#[test]
fn a_shrinking_safe_area_never_puts_a_card_outside_it_or_over_its_target() {
    let header = Rect::new(20.0, 20.0, 160.0, 24.0);
    let mut placer = Placer::default();
    let mut width = 900.0;
    let mut suspended = false;
    while width > 100.0 {
        let mut measured = geometry(vec![target("t", header)], &[("c", 240.0, 80.0)]);
        measured.safe_rect = Rect::new(0.0, 0.0, width, 160.0 - (900.0 - width) / 10.0);
        let layout = placer.place(&measured, &[beside("c", "t", Side::Right)], &Limits::default());
        let card = placement(&layout, "c");
        if let Some(rect) = card.rect {
            assert!(measured.safe_rect.contains(&rect), "{rect:?} at width {width}");
            assert!(!rect.overlaps(&header));
            assert!(!suspended || card.presentation == Presentation::Shown);
        } else {
            assert_eq!(card.presentation, Presentation::Suspended);
            suspended = true;
        }
        width -= 37.0;
    }
    assert!(suspended, "a small enough window leaves no side");
}

#[test]
fn every_edge_lands_on_a_device_pixel_at_the_display_scale() {
    let row = Rect::new(0.3, 100.7, 200.2, 24.4);
    for scale in [1.0, 2.0, 3.0] {
        let mut measured = geometry(vec![target("row", row)], &[("c", 240.25, 80.6)]);
        measured.backing_scale = scale;
        let layout = place(&measured, &[beside("c", "row", Side::Right)]);
        let card = placement(&layout, "c");
        let rect = card.rect.unwrap();
        let tip = card.arrow_tip.unwrap();
        for edge in [rect.x_pt, rect.y_pt, rect.right(), rect.bottom(), tip.x_pt, tip.y_pt] {
            let pixels = edge * scale;
            assert!((pixels - pixels.round()).abs() < 1e-9, "{edge} at scale {scale}");
        }
    }
}

#[test]
fn a_right_to_left_card_is_placed_by_its_size_alone() {
    // Positions are physical: `top_left` is the left whatever way the card's text runs.
    let cards = [inside("hebrew", WINDOW_TARGET, Position::TopLeft, 1)];
    let layout = place(&geometry(Vec::new(), &[("hebrew", 220.0, 48.0)]), &cards);
    assert_eq!(rect(&layout, "hebrew"), Rect::new(16.0, 16.0, 220.0, 48.0));
}

#[test]
fn the_same_input_places_the_same_way_every_time() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let measured = geometry(vec![target("row", row)], &[("a", 240.0, 80.0), ("h", 200.0, 40.0)]);
    let cards =
        [beside("a", "row", Side::Auto), inside("h", WINDOW_TARGET, Position::BottomRight, 3)];
    assert_eq!(place(&measured, &cards), place(&measured, &cards));
}

fn huds(count: u64) -> (Geometry, Vec<CardRequest>) {
    let ids: Vec<String> = (1..=count).map(|n| format!("h{n}")).collect();
    let measured: Vec<(&str, f64, f64)> = ids.iter().map(|id| (id.as_str(), 240.0, 60.0)).collect();
    let cards = ids
        .iter()
        .zip(1..)
        .map(|(id, sequence)| inside(id, WINDOW_TARGET, Position::TopRight, sequence))
        .collect();
    (geometry(Vec::new(), &measured), cards)
}

#[test]
fn a_top_stack_grows_down_newest_first_and_folds_what_its_budget_cannot_hold() {
    let (measured, cards) = huds(5);
    let layout = place(&measured, &cards);
    // 35% of 800 points: four 60-point cards and their gaps fit, the fifth does not.
    for (id, y) in [("h5", 16.0), ("h4", 84.0), ("h3", 152.0), ("h2", 220.0)] {
        assert_eq!(rect(&layout, id), Rect::new(744.0, y, 240.0, 60.0), "{id}");
    }
    assert_eq!(placement(&layout, "h1").presentation, Presentation::Folded);
    let fold = &layout.folds[..];
    assert_eq!(fold.len(), 1);
    assert_eq!((fold[0].hidden, fold[0].stack.as_str()), (1, "window#top_right"));
    assert_eq!(fold[0].rect, Rect::new(744.0, 288.0, 240.0, FOLD_HEIGHT_PT));
}

#[test]
fn an_expanded_stack_places_its_hide_pill_clear_of_its_cards() {
    for position in [Position::TopRight, Position::BottomRight, Position::Center] {
        let ids: Vec<String> = (1..=5).map(|n| format!("h{n}")).collect();
        let measured_sizes: Vec<(&str, f64, f64)> =
            ids.iter().map(|id| (id.as_str(), 240.0, 60.0)).collect();
        let cards: Vec<CardRequest> = ids
            .iter()
            .zip(1..)
            .map(|(id, sequence)| inside(id, WINDOW_TARGET, position, sequence))
            .collect();
        let mut measured = geometry(Vec::new(), &measured_sizes);
        measured.expanded_stacks.push(stack_name(WINDOW_TARGET, position));
        let layout = place(&measured, &cards);
        assert!(
            layout.placements.iter().all(|placement| placement.presentation == Presentation::Shown),
            "{position:?}"
        );
        let fold = &layout.folds[0];
        assert_eq!((fold.hidden, fold.rect.height_pt), (0, FOLD_HEIGHT_PT), "{position:?}");
        for placement in &layout.placements {
            let shown = placement.rect.expect("shown");
            assert!(
                !fold.rect.overlaps(&shown),
                "{position:?}: fold {:?} overlaps {:?}",
                fold.rect,
                shown
            );
        }
    }
}

#[test]
fn an_expanded_stack_fills_its_container_and_counts_what_still_does_not_fit() {
    // Eight 300x140 cards in a 960x600 window at bottom_right: 25% coverage is 144,000 pt2
    // (three cards), while the container height minus the 28pt Hide pill and gaps holds three
    // cards vertically (3*140 + 2*8 + 8 + 28 = 472 <= 568) and leaves five still folded; with
    // 100pt-tall cards, five fit vertically (5*100 + 4*8 + 8 + 28 = 568) where 25% coverage
    // alone would have stopped at four.
    let ids: Vec<String> = (1..=8).map(|n| format!("c{n}")).collect();
    let measured_sizes: Vec<(&str, f64, f64)> =
        ids.iter().map(|id| (id.as_str(), 300.0, 100.0)).collect();
    let cards: Vec<CardRequest> = ids
        .iter()
        .zip(1..)
        .map(|(id, sequence)| inside(id, WINDOW_TARGET, Position::BottomRight, sequence))
        .collect();
    let mut measured = geometry(Vec::new(), &measured_sizes);
    measured.safe_rect = Rect::new(0.0, 0.0, 960.0, 600.0);
    measured.expanded_stacks.push(stack_name(WINDOW_TARGET, Position::BottomRight));
    let layout = place(&measured, &cards);
    let shown: Vec<Rect> = layout
        .placements
        .iter()
        .filter(|p| p.presentation == Presentation::Shown)
        .filter_map(|p| p.rect)
        .collect();
    let folded =
        layout.placements.iter().filter(|p| p.presentation == Presentation::Folded).count();
    assert_eq!(shown.len(), 5, "expanded stack fills its container height, leaving room for Hide");
    assert_eq!(folded, 3);
    assert_eq!(layout.folds.len(), 1);
    let fold = &layout.folds[0];
    assert_eq!(fold.hidden, 3);
    assert_eq!(fold.rect.height_pt, FOLD_HEIGHT_PT);
    let interior = Rect::new(16.0, 16.0, 928.0, 568.0);
    assert!(interior.contains(&fold.rect), "fold pill stays inside container: {:?}", fold.rect);
    for card in &shown {
        assert!(!fold.rect.overlaps(card), "fold {:?} overlaps {:?}", fold.rect, card);
    }
}

#[test]
fn with_raised_limits_a_long_card_still_stays_inside_its_container() {
    let limits =
        Limits { max_stack_height_pct: 90, max_window_coverage_pct: 90, ..Limits::default() };
    let mut measured = geometry(Vec::new(), &[("tall", 300.0, 1800.0)]);
    measured.safe_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
    let layout = Placer::default().place(
        &measured,
        &[inside("tall", WINDOW_TARGET, Position::BottomRight, 1)],
        &limits,
    );
    let placed = placement(&layout, "tall");
    assert_eq!(placed.presentation, Presentation::Shown);
    let card = placed.rect.expect("shown");
    let interior = Rect::new(16.0, 16.0, 768.0, 568.0);
    assert!(interior.contains(&card), "card runs past container: {card:?}");
    assert!(card.height_pt <= 540.0 + 1e-6);
}

#[test]
fn a_bottom_stack_grows_up_and_a_centered_one_around_its_midpoint() {
    let measured =
        geometry(Vec::new(), &[("a", 200.0, 50.0), ("b", 200.0, 50.0), ("c", 300.0, 100.0)]);
    let cards = [
        inside("a", WINDOW_TARGET, Position::BottomLeft, 1),
        inside("b", WINDOW_TARGET, Position::BottomLeft, 2),
        inside("c", WINDOW_TARGET, Position::Center, 3),
    ];
    let layout = place(&measured, &cards);
    assert_eq!(rect(&layout, "b"), Rect::new(16.0, 734.0, 200.0, 50.0));
    assert_eq!(rect(&layout, "a"), Rect::new(16.0, 676.0, 200.0, 50.0));
    assert_eq!(rect(&layout, "c"), Rect::new(350.0, 350.0, 300.0, 100.0));
}

#[test]
fn a_stack_shares_the_largest_inset_any_member_asked_for() {
    let measured = geometry(Vec::new(), &[("a", 200.0, 50.0), ("b", 200.0, 50.0)]);
    let mut wide = inside("b", WINDOW_TARGET, Position::TopLeft, 2);
    wide.placement = Placement::Inside { position: Position::TopLeft, inset_pt: 40.0 };
    let layout = place(&measured, &[inside("a", WINDOW_TARGET, Position::TopLeft, 1), wide]);
    assert_eq!(rect(&layout, "b").x_pt, 40.0);
    assert_eq!(rect(&layout, "a").x_pt, 40.0);
}

#[test]
fn an_oversized_card_shrinks_to_its_container() {
    let measured = geometry(Vec::new(), &[("big", 4000.0, 100.0)]);
    let layout = place(&measured, &[inside("big", WINDOW_TARGET, Position::TopCenter, 1)]);
    let card = placement(&layout, "big");
    assert_eq!(card.rect, Some(Rect::new(16.0, 16.0, 968.0, 100.0)));
    assert_eq!(card.fallback, Fallback::Clamped);
}

#[test]
fn each_publisher_gets_one_place_before_any_gets_a_second() {
    let measured = geometry(
        Vec::new(),
        &[("a1", 200.0, 40.0), ("a2", 200.0, 40.0), ("a3", 200.0, 40.0), ("b1", 200.0, 40.0)],
    );
    let mut cards: Vec<CardRequest> = ["a1", "a2", "a3"]
        .iter()
        .zip([2, 3, 4])
        .map(|(id, sequence)| inside(id, WINDOW_TARGET, Position::TopLeft, sequence))
        .collect();
    let mut other = inside("b1", WINDOW_TARGET, Position::TopLeft, 1);
    other.publisher = "latency".into();
    cards.push(other);
    let layout = place(&measured, &cards);
    let order: Vec<&str> = {
        let mut shown: Vec<(&str, f64)> =
            ["a1", "a2", "a3", "b1"].iter().map(|id| (*id, rect(&layout, id).y_pt)).collect();
        shown.sort_by(|a, b| a.1.total_cmp(&b.1));
        shown.into_iter().map(|(id, _)| id).collect()
    };
    assert_eq!(order, ["a3", "b1", "a2", "a1"]);
}

#[test]
fn a_hud_updated_in_place_keeps_its_slot() {
    let (measured, mut cards) = huds(3);
    let before = place(&measured, &cards);
    let slot = rect(&before, "h1");
    // A replacement is a new generation, so a new card id, under the slot's sequence.
    cards[0].id = "h1-replaced".into();
    let mut measured = measured;
    measured.measured.push(("h1-replaced".into(), Size { width_pt: 240.0, height_pt: 60.0 }));
    let after = place(&measured, &cards);
    assert_eq!(rect(&after, "h1-replaced"), slot, "it did not jump the queue");
    assert_eq!(rect(&after, "h3"), rect(&before, "h3"));
}

#[test]
fn the_focused_editor_stays_where_it_was_as_cards_arrive() {
    let (measured, cards) = huds(2);
    let mut placer = Placer::default();
    let first = placer.place(&measured, &cards, &Limits::default());
    let editor = rect(&first, "h1");

    let (mut more, cards) = huds(3);
    more.focused_card = Some("h1".into());
    let after = placer.place(&more, &cards, &Limits::default());
    assert_eq!(rect(&after, "h1"), editor);
    for other in ["h2", "h3"] {
        assert!(!rect(&after, other).overlaps(&editor), "{other}");
    }
}

#[test]
fn the_focused_editor_never_folds() {
    let (mut measured, cards) = huds(7);
    measured.focused_card = Some("h1".into());
    let layout = place(&measured, &cards);
    assert_eq!(placement(&layout, "h1").presentation, Presentation::Shown);
}

#[test]
fn the_window_budget_counts_every_corner() {
    let measured = geometry(Vec::new(), &[("a", 600.0, 280.0), ("b", 600.0, 280.0)]);
    let cards = [
        inside("a", WINDOW_TARGET, Position::TopLeft, 2),
        inside("b", WINDOW_TARGET, Position::BottomLeft, 1),
    ];
    let layout = place(&measured, &cards);
    assert_eq!(placement(&layout, "a").presentation, Presentation::Shown);
    assert_eq!(
        placement(&layout, "b").presentation,
        Presentation::Folded,
        "25% of the window is gone"
    );
}

#[test]
fn a_hud_steps_past_the_message_stack_in_its_corner() {
    let (mut measured, cards) = huds(1);
    let banners = Rect::new(700.0, 8.0, 292.0, 120.0);
    measured.reserved.push(Reserved { rect: banners, layer: Layer::Messages });
    let layout = place(&measured, &cards);
    let hud = rect(&layout, "h1");
    assert!(!hud.overlaps(&banners));
    assert_eq!(hud.y_pt, 136.0, "a gap below the banners");
}

#[test]
fn a_card_too_tall_for_its_stack_is_cut_to_what_an_obstacle_leaves() {
    let card = inside("tall", WINDOW_TARGET, Position::TopRight, 1);
    let mut measured = geometry(Vec::new(), &[("tall", 240.0, 2000.0)]);
    let whole = rect(&place(&measured, std::slice::from_ref(&card)), "tall");

    let bar = Rect::new(700.0, 8.0, 292.0, 60.0);
    measured.reserved.push(Reserved { rect: bar, layer: Layer::Messages });
    let below = rect(&place(&measured, std::slice::from_ref(&card)), "tall");
    assert!(!below.overlaps(&bar));
    assert_eq!(below.bottom(), whole.bottom(), "still inside the stack's budget");
}

#[test]
fn a_message_steps_past_an_open_find_bar_in_its_corner() {
    let mut message = inside("message", WINDOW_TARGET, Position::TopRight, 1);
    message.layer = Layer::Messages;
    let mut measured = geometry(Vec::new(), &[("message", 380.0, 120.0)]);
    let find_bar = Rect::new(700.0, 32.0, 292.0, 42.0);
    measured.reserved.push(Reserved { rect: find_bar, layer: Layer::Editor });

    let layout = place(&measured, std::slice::from_ref(&message));
    assert_eq!(rect(&layout, "message").y_pt, 82.0, "a gap below the find bar");

    measured.reserved.clear();
    let layout = place(&measured, &[message]);
    assert_eq!(rect(&layout, "message").y_pt, 16.0, "back in its corner once the bar closes");
}

#[test]
fn a_lower_layer_card_folds_or_moves_for_a_guide() {
    let row = Rect::new(700.0, 20.0, 100.0, 24.0);
    let measured =
        geometry(vec![target("row", row)], &[("guide", 200.0, 200.0), ("h1", 240.0, 60.0)]);
    let cards =
        [beside("guide", "row", Side::Below), inside("h1", WINDOW_TARGET, Position::TopRight, 1)];
    let layout = place(&measured, &cards);
    let guide = rect(&layout, "guide");
    if let Some(hud) = placement(&layout, "h1").rect {
        assert!(!hud.overlaps(&guide));
    }
}

#[test]
fn a_card_inside_a_pane_stays_inside_it() {
    let pane = Rect::new(500.0, 300.0, 400.0, 300.0);
    let measured = geometry(vec![target("pane", pane)], &[("latency", 120.0, 28.0)]);
    let mut card = inside("latency", "pane", Position::BottomLeft, 1);
    card.placement = Placement::Inside { position: Position::BottomLeft, inset_pt: 12.0 };
    let layout = place(&measured, &[card]);
    assert_eq!(rect(&layout, "latency"), Rect::new(512.0, 560.0, 120.0, 28.0));
}

#[test]
fn a_stack_in_a_hidden_pane_suspends() {
    let hidden = TargetGeometry {
        id: "pane".into(),
        visibility: Visibility::Hidden,
        visible_rect: None,
        pane_body_rect: None,
    };
    let layout = place(
        &geometry(vec![hidden], &[("a", 100.0, 20.0)]),
        &[inside("a", "pane", Position::TopLeft, 1)],
    );
    assert_eq!(placement(&layout, "a").suspended_because, Some(Visibility::Hidden));
    assert!(layout.folds.is_empty());
}

#[test]
fn one_spotlight_draws_and_a_losing_one_rings() {
    let rows = [Rect::new(0.0, 100.0, 200.0, 24.0), Rect::new(0.0, 300.0, 200.0, 24.0)];
    let measured = geometry(
        vec![target("r1", rows[0]), target("r2", rows[1])],
        &[("a", 200.0, 60.0), ("b", 200.0, 60.0)],
    );
    let mut a = beside("a", "r1", Side::Right);
    a.emphasis = Emphasis::Spotlight;
    let mut b = beside("b", "r2", Side::Right);
    b.emphasis = Emphasis::Spotlight;
    b.layer = Layer::Hud;
    let layout = place(&measured, &[a.clone(), b.clone()]);
    let spotlight = layout.spotlight.clone().expect("one spotlight");
    assert_eq!(spotlight.card, "a");
    assert_eq!(spotlight.cutout, rows[0].outset(SPOTLIGHT_OUTSET_PT));
    assert_eq!(placement(&layout, "a").ring, None);
    assert_eq!(placement(&layout, "b").ring, Some(rows[1]), "the shell picks the ring's side");

    let limits = Limits { allow_spotlight: false, ..Limits::default() };
    let off = Placer::default().place(&measured, &[a, b], &limits);
    assert_eq!(off.spotlight, None);
    assert!(off.placements.iter().all(|placement| placement.ring.is_none()));
}

#[test]
fn emphasis_alone_rings_the_target_with_no_card() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let mut ring = beside("r", "row", Side::Auto);
    ring.emphasis = Emphasis::Ring;
    ring.has_content = false;
    let layout = place(&geometry(vec![target("row", row)], &[]), &[ring]);
    let card = placement(&layout, "r");
    assert_eq!((card.presentation, card.rect), (Presentation::Shown, None));
    assert_eq!(card.ring, Some(row));
}

#[test]
fn a_card_the_shell_has_not_measured_waits() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let layout =
        place(&geometry(vec![target("row", row)], &[]), &[beside("c", "row", Side::Right)]);
    assert_eq!(placement(&layout, "c").presentation, Presentation::Suspended);
}

#[test]
fn a_tab_in_the_windows_chrome_is_pointed_at_from_inside_the_content_area() {
    let mut measured =
        geometry(vec![target("tab", Rect::new(300.0, 10.0, 120.0, 22.0))], &[("c", 240.0, 80.0)]);
    measured.safe_rect = Rect::new(0.0, 40.0, 1000.0, 760.0);
    let layout = place(&measured, &[beside("c", "tab", Side::Below)]);
    let card = placement(&layout, "c");
    assert_eq!(card.presentation, Presentation::Shown);
    assert_eq!(card.rect, Some(Rect::new(240.0, 40.0, 240.0, 80.0)));
    assert_eq!(card.arrow_tip, Some(Point { x_pt: 360.0, y_pt: 32.0 }));
}

#[test]
fn a_card_below_a_sidebar_tab_moves_to_a_side_whose_arrow_reaches_it() {
    for tab in [Rect::new(0.0, 100.0, 200.0, 24.0), Rect::new(8.0, 40.0, 180.0, 24.0)] {
        let mut measured = geometry(vec![target("tab", tab)], &[("c", 240.0, 80.0)]);
        measured.safe_rect = Rect::new(200.0, 0.0, 800.0, 800.0);
        let layout = place(&measured, &[beside("c", "tab", Side::Below)]);
        let card = placement(&layout, "c");
        assert_eq!(card.presentation, Presentation::Shown, "{tab:?}");
        assert_eq!((card.side, card.fallback), (Some(Side::Right), Fallback::Flipped), "{tab:?}");
        let rect = card.rect.expect("placed");
        assert!(measured.safe_rect.contains(&rect), "{rect:?}");
        let tip = card.arrow_tip.expect("attached arrow");
        assert_eq!(tip.x_pt, tab.right(), "{tab:?}");
        assert!(
            tip.y_pt >= tab.y_pt && tip.y_pt <= tab.bottom(),
            "arrow points at the tab: {tip:?}"
        );
    }
}

#[test]
fn an_attached_card_counts_against_the_window_budget_too() {
    let row = Rect::new(0.0, 100.0, 200.0, 24.0);
    let measured =
        geometry(vec![target("row", row)], &[("big", 700.0, 350.0), ("h1", 240.0, 60.0)]);
    let layout = place(
        &measured,
        &[beside("big", "row", Side::Right), inside("h1", WINDOW_TARGET, Position::BottomRight, 1)],
    );
    let big = placement(&layout, "big");
    assert_eq!(
        (big.presentation, big.suspended_because),
        (Presentation::Suspended, Some(Visibility::Covered)),
        "245,000 of 200,000 pt²"
    );

    let measured =
        geometry(vec![target("row", row)], &[("guide", 400.0, 300.0), ("h1", 300.0, 280.0)]);
    let layout = place(
        &measured,
        &[
            beside("guide", "row", Side::Right),
            inside("h1", WINDOW_TARGET, Position::BottomRight, 1),
        ],
    );
    assert_eq!(placement(&layout, "guide").presentation, Presentation::Shown);
    assert_eq!(
        placement(&layout, "h1").presentation,
        Presentation::Folded,
        "the guide spent the budget first"
    );
}

#[test]
fn a_fold_row_never_covers_the_sheet_that_folded_its_cards() {
    let (mut measured, cards) = huds(1);
    measured.safe_rect = Rect::new(0.0, 0.0, 1000.0, 400.0);
    let sheet = Rect::new(0.0, 0.0, 1000.0, 120.0);
    measured.reserved.push(Reserved { rect: sheet, layer: Layer::Sheet });
    let layout = place(&measured, &cards);
    assert_eq!(
        placement(&layout, "h1").presentation,
        Presentation::Folded,
        "past the sheet is past the budget"
    );
    for fold in &layout.folds {
        assert!(!fold.rect.overlaps(&sheet), "{fold:?}");
    }
}

fn message(id: &str, sequence: u64) -> CardRequest {
    CardRequest {
        id: id.into(),
        target: WINDOW_TARGET.into(),
        target_card: None,
        placement: Placement::Inside { position: Position::TopRight, inset_pt: 8.0 },
        layer: Layer::Messages,
        sequence,
        publisher: "zeno/messages".into(),
        emphasis: Emphasis::None,
        has_content: true,
    }
}

#[test]
fn messages_stand_first_in_a_shared_corner_and_plugin_cards_stack_past_them() {
    let mut hud = inside("hud", WINDOW_TARGET, Position::TopRight, u64::MAX);
    hud.placement = Placement::Inside { position: Position::TopRight, inset_pt: 8.0 };
    let cards = [hud, message("first", 2), message("second", 1)];
    let geometry =
        geometry(vec![], &[("first", 380.0, 80.0), ("second", 380.0, 80.0), ("hud", 300.0, 60.0)]);
    let layout = place(&geometry, &cards);
    let first = placement(&layout, "first").rect.unwrap();
    let second = placement(&layout, "second").rect.unwrap();
    let hud = placement(&layout, "hud").rect.unwrap();
    assert_eq!((first.right(), first.y_pt), (SAFE.right() - 8.0, 8.0));
    assert!(second.y_pt > first.bottom(), "the second message stands below the first");
    assert!(hud.y_pt > second.bottom(), "a plugin's card yields the corner to messages");
}

#[test]
fn a_card_points_at_the_message_card_it_names_and_at_the_shells_target_once_that_is_gone() {
    let row = Rect::new(0.0, 300.0, 200.0, 40.0);
    let mut guide = beside("guide", "message:local/g#4", Side::Auto);
    guide.target_card = Some("msg.local/g#4".into());
    guide.emphasis = Emphasis::Ring;
    let geometry = geometry(
        vec![target("message:local/g#4", row)],
        &[("guide", 300.0, 100.0), ("msg.local/g#4", 380.0, 80.0)],
    );

    let layout = place(&geometry, &[guide.clone(), message("msg.local/g#4", 1)]);
    let banner = placement(&layout, "msg.local/g#4").rect.unwrap();
    let shown = placement(&layout, "guide");
    assert_eq!(shown.ring, Some(banner));
    assert!(!shown.rect.unwrap().overlaps(&banner));

    let layout = place(&geometry, &[guide.clone()]);
    assert_eq!(placement(&layout, "guide").ring, Some(row));

    guide.emphasis = Emphasis::Spotlight;
    let layout = place(&geometry, &[guide, message("msg.local/g#4", 1)]);
    let lit = layout.spotlight.unwrap().cutout;
    assert_eq!(lit, banner.outset(SPOTLIGHT_OUTSET_PT));
}

#[test]
fn the_message_stack_is_not_held_to_the_plugin_budgets() {
    // Three tall messages take far more than 35% of the window's height and 25% of its area,
    // which would fold all but the first plugin card.
    let cards = [message("a", 3), message("b", 2), message("c", 1)];
    let geometry =
        geometry(vec![], &[("a", 380.0, 200.0), ("b", 380.0, 200.0), ("c", 380.0, 200.0)]);
    let layout = place(&geometry, &cards);
    for id in ["a", "b", "c"] {
        let shown = placement(&layout, id);
        assert_eq!(shown.presentation, Presentation::Shown, "{id}");
        assert_eq!(shown.rect.unwrap().height_pt, 200.0, "{id} is drawn whole");
    }
    assert!(layout.folds.is_empty());
}

#[test]
fn a_fold_stands_clear_of_pane_headers() {
    let cases = [
        // Every card folded: the pill would stand in the window's corner, over a header.
        (Position::TopRight, 900.0, Rect::new(500.0, 0.0, 500.0, 24.0)),
        // One card shown, and the pill under it would land on the header of a lower pane.
        (Position::TopRight, 200.0, Rect::new(500.0, 230.0, 500.0, 24.0)),
        // A bottom pane too short to keep its header out of the corner.
        (Position::BottomRight, 900.0, Rect::new(500.0, 750.0, 500.0, 24.0)),
    ];
    for (position, height_pt, header) in cases {
        let mut measured =
            geometry(vec![], &[("a", 380.0, height_pt), ("b", 380.0, 700.0), ("c", 380.0, 700.0)]);
        if height_pt > SAFE.height_pt {
            // An omni bar over the corner's column folds every message.
            measured
                .reserved
                .push(Reserved { rect: Rect::new(300.0, 72.0, 400.0, 660.0), layer: Layer::Sheet });
        }
        measured.pane_headers = vec![header];
        let cards = [("a", 3), ("b", 2), ("c", 1)]
            .map(|(id, sequence)| at(message(id, sequence), position));
        let layout = place(&measured, &cards);
        assert_eq!(layout.folds.len(), 1, "{position:?}");
        let fold = &layout.folds[0];
        assert!(!fold.rect.overlaps(&header), "{position:?}: {:?} covers {header:?}", fold.rect);
        assert!(measured.safe_rect.contains(&fold.rect), "{position:?}: {:?}", fold.rect);
    }
}

#[test]
fn a_fold_covers_a_header_rather_than_vanish() {
    let mut measured = geometry(vec![], &[("a", 380.0, 500.0)]);
    measured.safe_rect = Rect::new(0.0, 0.0, 1000.0, 60.0);
    measured
        .reserved
        .push(Reserved { rect: Rect::new(0.0, 40.0, 1000.0, 20.0), layer: Layer::Sheet });
    measured.pane_headers = vec![Rect::new(0.0, 0.0, 1000.0, 24.0)];
    let layout = place(&measured, &[message("a", 1)]);
    assert_eq!(layout.folds.len(), 1, "the count is the only sign of the message");
}

#[test]
fn messages_that_outgrow_the_window_fold_into_a_count() {
    let cards = [message("a", 3), message("b", 2), message("c", 1)];
    let geometry =
        geometry(vec![], &[("a", 380.0, 500.0), ("b", 380.0, 500.0), ("c", 380.0, 500.0)]);
    let layout = place(&geometry, &cards);
    assert_eq!(placement(&layout, "a").presentation, Presentation::Shown);
    assert_eq!(placement(&layout, "b").presentation, Presentation::Folded);
    assert_eq!(layout.folds.len(), 1);
    assert_eq!(layout.folds[0].hidden, 2);
}

#[test]
fn a_focused_message_editor_holds_still_while_cards_flood_every_corner() {
    let mut measured = geometry(vec![], &[("reply", 380.0, 160.0), ("older", 380.0, 80.0)]);
    let mut placer = Placer::default();
    let quiet = [message("reply", 2), message("older", 1)];
    let before = rect(&placer.place(&measured, &quiet, &Limits::default()), "reply");

    measured.focused_card = Some("reply".into());
    let mut flood = quiet.to_vec();
    flood.push(message("newer", 3));
    measured.measured.push(("newer".into(), Size { width_pt: 380.0, height_pt: 120.0 }));
    for (index, position) in Position::ALL.into_iter().enumerate() {
        for copy in 0..4 {
            let id = format!("{}-{copy}", position.name());
            let sequence = 10 + (index * 4 + copy) as u64;
            measured.measured.push((id.clone(), Size { width_pt: 260.0, height_pt: 90.0 }));
            flood.push(inside(&id, WINDOW_TARGET, position, sequence));
        }
    }
    let after = placer.place(&measured, &flood, &Limits::default());

    assert_eq!(placement(&after, "reply").presentation, Presentation::Shown);
    assert_eq!(rect(&after, "reply"), before, "the field being typed in does not move");
    assert_eq!(
        rect(&after, "newer").right(),
        SAFE.right() - 8.0,
        "plugin cards in the corner do not widen the messages' inset"
    );
    for card in &after.placements {
        if card.id != "reply"
            && let Some(other) = card.rect
        {
            assert!(!other.overlaps(&before), "{} covers the editor", card.id);
        }
    }
    for fold in &after.folds {
        assert!(!fold.rect.overlaps(&before), "{fold:?} covers the editor");
    }
}

fn at(mut card: CardRequest, position: Position) -> CardRequest {
    let Placement::Inside { inset_pt, .. } = card.placement else { unreachable!() };
    card.placement = Placement::Inside { position, inset_pt };
    card
}

#[test]
fn a_tall_message_keeps_its_height_once_its_field_has_the_keyboard() {
    // 400 points is past the 35% a plugin's stack may take of an 800-point window.
    let mut measured = geometry(vec![], &[("long", 380.0, 400.0)]);
    let mut placer = Placer::default();
    let before = rect(&placer.place(&measured, &[message("long", 1)], &Limits::default()), "long");
    assert_eq!(before.height_pt, 400.0);
    measured.focused_card = Some("long".into());
    let after = placer.place(&measured, &[message("long", 1)], &Limits::default());
    assert_eq!(rect(&after, "long"), before);
}

#[test]
fn a_focused_message_in_a_centered_stack_holds_still_as_a_card_arrives() {
    let mut measured = geometry(vec![], &[("reply", 380.0, 100.0), ("hud", 300.0, 80.0)]);
    let mut placer = Placer::default();
    let reply = at(message("reply", 1), Position::CenterRight);
    let before =
        rect(&placer.place(&measured, std::slice::from_ref(&reply), &Limits::default()), "reply");

    measured.focused_card = Some("reply".into());
    let hud = at(inside("hud", WINDOW_TARGET, Position::CenterRight, 5), Position::CenterRight);
    let after = placer.place(&measured, &[reply, hud], &Limits::default());
    assert_eq!(rect(&after, "reply"), before);
    assert!(!rect(&after, "hud").overlaps(&before));
}

#[test]
fn a_plugin_card_beside_a_centered_message_keeps_to_the_plugin_budget() {
    // 35% of 800 points is 280: the message's 100 and a gap leave no room for 200 more.
    let measured = geometry(vec![], &[("note", 380.0, 100.0), ("hud", 300.0, 200.0)]);
    let cards = [
        at(message("note", 1), Position::CenterRight),
        at(inside("hud", WINDOW_TARGET, Position::CenterRight, 5), Position::CenterRight),
    ];
    let layout = place(&measured, &cards);
    assert_eq!(placement(&layout, "note").presentation, Presentation::Shown);
    assert_eq!(placement(&layout, "hud").presentation, Presentation::Folded);
}

#[test]
fn expanded_stacks_keep_a_clear_hide_pill_around_reservations() {
    let cases = [
        (Position::TopRight, Rect::new(480.0, 550.0, 320.0, 40.0)),
        (Position::BottomRight, Rect::new(480.0, 10.0, 320.0, 40.0)),
        (Position::CenterRight, Rect::new(480.0, 550.0, 320.0, 40.0)),
    ];
    for (position, obstacle) in cases {
        let mut measured = geometry(vec![], &[("tall", 300.0, 600.0), ("second", 300.0, 120.0)]);
        measured.safe_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
        measured.reserved = vec![Reserved { rect: obstacle, layer: Layer::Editor }];
        // Make "tall" newest (sequence 2) so it is placed first and must shrink around the obstacle.
        let cards = [
            inside("tall", WINDOW_TARGET, position, 2),
            inside("second", WINDOW_TARGET, position, 1),
        ];
        let mut placer = Placer::default();
        let collapsed = placer.place(&measured, &cards, &Limits::default());
        let stack = collapsed.folds[0].stack.clone();
        measured.expanded_stacks = vec![stack];

        let expanded = placer.place(&measured, &cards, &Limits::default());
        assert_eq!(
            expanded.folds.len(),
            1,
            "{position:?}: expanding a stack must keep a Hide pill clear of reservations"
        );
        let fold = &expanded.folds[0];
        assert!(
            !fold.rect.overlaps(&obstacle),
            "{position:?}: fold pill {:?} overlaps obstacle {obstacle:?}",
            fold.rect
        );
        assert!(
            measured.safe_rect.contains(&fold.rect),
            "{position:?}: fold pill {:?} escapes safe rect",
            fold.rect
        );
        let tall_rect = rect(&expanded, "tall");
        assert_eq!(placement(&expanded, "second").presentation, Presentation::Folded);
        assert!(!tall_rect.overlaps(&fold.rect), "{position:?}: fold pill overlaps shown card");
        assert!(!tall_rect.overlaps(&obstacle), "{position:?}: shown card overlaps obstacle");
        assert_eq!(fold.hidden, 1, "{position:?}: folded second card must be counted");

        // Focusing the tall card (promoting it to Editor) and relayouting must keep its anchored
        // edge AND keep the Hide pill clear of the reservation.
        measured.focused_card = Some("tall".into());
        let focused = placer.place(&measured, &cards, &Limits::default());
        assert_eq!(
            focused.folds.len(),
            1,
            "{position:?}: focusing the tall card must not drop the expanded Hide pill"
        );
        let focused_fold = &focused.folds[0];
        let focused_tall = rect(&focused, "tall");
        assert!(!focused_fold.rect.overlaps(&obstacle), "{position:?}: focused fold hits obstacle");
        assert!(
            !focused_tall.overlaps(&focused_fold.rect),
            "{position:?}: focused fold overlaps card"
        );
        assert!(measured.safe_rect.contains(&focused_fold.rect));
        if matches!(position, Position::BottomRight) {
            assert_eq!(focused_tall.bottom(), tall_rect.bottom());
        } else {
            assert_eq!(focused_tall.y_pt, tall_rect.y_pt);
        }
    }
}
