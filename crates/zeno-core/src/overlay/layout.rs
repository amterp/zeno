//! Where each card a window shows goes, from what the shell measured after its own layout.
//!
//! The shell reports logical points in the window's coordinates, origin at the top left: the
//! safe content rectangle, the visible part of each target a card wants, the room sheets and
//! the message stack hold, and each card's measured size. [`Placer::place`] answers with a
//! rectangle, a side and an arrow for every card, or says why it folded or suspended. It reads
//! nothing else, asks no daemon and remembers only what keeps a card still from one pass to the
//! next: the side each card took, and where the focused editor sits.
//!
//! Sides and positions are physical. `left` is the left whatever direction a card's text runs,
//! so a right-to-left card is placed by its measured size alone.
//!
//! Cards are placed in layer order, highest first, and each placed card reserves its rectangle
//! for everything below it. A card never covers room a higher or equal layer holds. An attached
//! card that finds no side suspends. A card in a stack folds into its stack's count when the
//! stack's height budget, the window's coverage budget or a higher layer leaves no room.

use std::collections::{HashMap, HashSet};

use super::spec::{Emphasis, Placement, Position, Role, Side};
use super::validate::Limits;

/// The target id the window's own interior goes by. When the shell reports no geometry for it,
/// it is the safe rectangle.
pub const WINDOW_TARGET: &str = "window";

/// How far the straight part of a card's edge starts from each corner, which the arrow stays
/// inside.
pub const ARROW_CORNER_PT: f64 = 10.0;

/// How far a spotlight's cutout stands off the target's visible part. A ring is the visible
/// part itself, and the shell draws around it.
pub const SPOTLIGHT_OUTSET_PT: f64 = 3.0;

/// The least height a card is cut to so that it fits past what is in its corner, which leaves room
/// for its title and some of its text.
const LEAST_CUT_PT: f64 = 100.0;

/// The height of a fold's count and Show button.
pub const FOLD_HEIGHT_PT: f64 = 28.0;

/// The narrowest fold row, for a stack whose cards are narrower.
pub const FOLD_MIN_WIDTH_PT: f64 = 120.0;

/// A target whose visible part is thinner than this in either direction cannot be pointed at.
pub const MIN_TARGET_PT: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x_pt: f64,
    pub y_pt: f64,
    pub width_pt: f64,
    pub height_pt: f64,
}

impl Rect {
    pub fn new(x_pt: f64, y_pt: f64, width_pt: f64, height_pt: f64) -> Rect {
        Rect { x_pt, y_pt, width_pt, height_pt }
    }

    pub fn right(&self) -> f64 {
        self.x_pt + self.width_pt
    }

    pub fn bottom(&self) -> f64 {
        self.y_pt + self.height_pt
    }

    pub fn center_x(&self) -> f64 {
        self.x_pt + self.width_pt / 2.0
    }

    pub fn center_y(&self) -> f64 {
        self.y_pt + self.height_pt / 2.0
    }

    pub fn area(&self) -> f64 {
        self.width_pt.max(0.0) * self.height_pt.max(0.0)
    }

    /// Whether the two share any area. Rectangles that only touch do not.
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.intersection(other).is_some()
    }

    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let x = self.x_pt.max(other.x_pt);
        let y = self.y_pt.max(other.y_pt);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right - x > EPSILON && bottom - y > EPSILON)
            .then(|| Rect::new(x, y, right - x, bottom - y))
    }

    fn union(&self, other: &Rect) -> Rect {
        let x = self.x_pt.min(other.x_pt);
        let y = self.y_pt.min(other.y_pt);
        Rect::new(x, y, self.right().max(other.right()) - x, self.bottom().max(other.bottom()) - y)
    }

    /// Whether `other` lies wholly inside.
    pub fn contains(&self, other: &Rect) -> bool {
        other.x_pt >= self.x_pt - EPSILON
            && other.y_pt >= self.y_pt - EPSILON
            && other.right() <= self.right() + EPSILON
            && other.bottom() <= self.bottom() + EPSILON
    }

    #[must_use]
    pub fn outset(&self, by_pt: f64) -> Rect {
        Rect::new(
            self.x_pt - by_pt,
            self.y_pt - by_pt,
            self.width_pt + 2.0 * by_pt,
            self.height_pt + 2.0 * by_pt,
        )
    }

    /// Each edge rounded to the nearest device pixel at `scale` device pixels per point.
    #[must_use]
    fn snapped(&self, scale: f64) -> Rect {
        let x = snap(self.x_pt, scale);
        let y = snap(self.y_pt, scale);
        Rect::new(x, y, snap(self.right(), scale) - x, snap(self.bottom(), scale) - y)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x_pt: f64,
    pub y_pt: f64,
}

/// Tolerance for comparing positions in points, well under a device pixel at any scale.
const EPSILON: f64 = 1e-6;

fn snap(value: f64, scale: f64) -> f64 {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (value * scale).round() / scale
}

/// What reserves room first, highest first: sheets and picker controls, an engaged editor,
/// critical notices, a pinned link, the message stack, a guide, hover help, passive HUDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    Sheet,
    Editor,
    Critical,
    PinnedLink,
    Messages,
    Guide,
    Hover,
    Hud,
}

impl Layer {
    pub fn name(self) -> &'static str {
        match self {
            Layer::Sheet => "sheet",
            Layer::Editor => "editor",
            Layer::Critical => "critical",
            Layer::PinnedLink => "pinned_link",
            Layer::Messages => "messages",
            Layer::Guide => "guide",
            Layer::Hover => "hover",
            Layer::Hud => "hud",
        }
    }
}

/// How much of a target the person can see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Visibility {
    Visible,
    /// Partly visible: the visible rect is the part that is.
    Clipped,
    /// Under a sheet, a float or another window's content.
    Covered,
    /// A folded row, a hidden header, a zoomed-away pane.
    Folded,
    /// In an inactive tab, or a sidebar the window hides.
    Hidden,
    /// Not in this window at all.
    Gone,
}

impl Visibility {
    pub fn name(self) -> &'static str {
        match self {
            Visibility::Visible => "visible",
            Visibility::Clipped => "clipped",
            Visibility::Covered => "covered",
            Visibility::Folded => "folded",
            Visibility::Hidden => "hidden",
            Visibility::Gone => "gone",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TargetGeometry {
    pub id: String,
    pub visibility: Visibility,
    /// Set only when visible or clipped. A target out of sight never has a rect, last-known or
    /// not.
    pub visible_rect: Option<Rect>,
    pub pane_body_rect: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reserved {
    pub rect: Rect,
    pub layer: Layer,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width_pt: f64,
    pub height_pt: f64,
}

#[derive(Clone, Copy)]
struct Attachment {
    side: Side,
    rect: Rect,
    clamped: bool,
    free_area_pt2: f64,
}

/// What one layout pass measured.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    /// The window's content area, clear of permanent chrome.
    pub safe_rect: Rect,
    pub targets: Vec<TargetGeometry>,
    pub reserved: Vec<Reserved>,
    /// Where each pane's header is drawn. A card may cover one; a stack's fold stays clear of them
    /// while there is room.
    pub pane_headers: Vec<Rect>,
    pub measured: Vec<(String, Size)>,
    /// Device pixels per point.
    pub backing_scale: f64,
    /// The card whose editor holds the keyboard, which stays where it is.
    pub focused_card: Option<String>,
    /// Stacks the person opened with Show.
    pub expanded_stacks: Vec<String>,
}

/// One card, as much of it as placement needs.
#[derive(Clone, Debug, PartialEq)]
pub struct CardRequest {
    pub id: String,
    /// The target id it points at or sits inside.
    pub target: String,
    /// A card of the same window that is the target while it shows, in place of the geometry the
    /// shell reports for `target`.
    pub target_card: Option<String>,
    pub placement: Placement,
    pub layer: Layer,
    /// The host's arrival order for the card's slot. Newer slots show first in a stack, and a
    /// replacement keeps its slot's number.
    pub sequence: u64,
    /// Who published it, so that each publisher gets one place in a stack before any gets two.
    pub publisher: String,
    pub emphasis: Emphasis,
    /// False for emphasis alone, which draws a ring or a spotlight and no card.
    pub has_content: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Presentation {
    Shown,
    /// Counted in its stack's fold.
    Folded,
    /// Present, but not drawn and not crediting actions.
    Suspended,
}

/// What a placement gave up from what was asked, so a run's log can say why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fallback {
    None,
    /// Another side than the one asked for.
    Flipped,
    /// Shrunk or moved to fit the safe area.
    Clamped,
    Folded,
    Suspended,
}

impl Fallback {
    pub fn name(self) -> &'static str {
        match self {
            Fallback::None => "none",
            Fallback::Flipped => "flipped",
            Fallback::Clamped => "clamped",
            Fallback::Folded => "folded",
            Fallback::Suspended => "suspended",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardPlacement {
    pub id: String,
    pub presentation: Presentation,
    /// Set when shown, unless the card is emphasis alone.
    pub rect: Option<Rect>,
    /// An attached card's arrow: the point on the target's edge it touches, level with the
    /// straight part of the card's edge facing the target.
    pub arrow_tip: Option<Point>,
    /// The side an attached card took, never [`Side::Auto`].
    pub side: Option<Side>,
    pub fallback: Fallback,
    /// A ring around the target's visible part.
    pub ring: Option<Rect>,
    /// Why a suspended card is suspended.
    pub suspended_because: Option<Visibility>,
}

impl CardPlacement {
    fn suspended(id: &str, because: Visibility) -> CardPlacement {
        CardPlacement {
            id: id.to_string(),
            presentation: Presentation::Suspended,
            rect: None,
            arrow_tip: None,
            side: None,
            fallback: Fallback::Suspended,
            ring: None,
            suspended_because: Some(because),
        }
    }

    fn folded(id: &str) -> CardPlacement {
        CardPlacement {
            id: id.to_string(),
            presentation: Presentation::Folded,
            rect: None,
            arrow_tip: None,
            side: None,
            fallback: Fallback::Folded,
            ring: None,
            suspended_because: None,
        }
    }
}

/// The count and Show or Hide button of a stack whose cards did not all fit, or that the person
/// expanded. `rect` is the pill's strip clear of the stack's cards, and `hidden` counts the cards
/// still folded.
#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    pub container: String,
    pub position: Position,
    pub rect: Rect,
    pub hidden: u32,
    /// Names the stack, for [`Geometry::expanded_stacks`].
    pub stack: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Spotlight {
    pub card: String,
    /// The undimmed area around the target.
    pub cutout: Rect,
}

/// Where every card of a pass goes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// One per card, in the order the cards were given.
    pub placements: Vec<CardPlacement>,
    pub folds: Vec<Fold>,
    pub spotlight: Option<Spotlight>,
}

/// The name a stack goes by: its container and position.
pub fn stack_name(container: &str, position: Position) -> String {
    format!("{container}#{}", position.name())
}

/// Places cards pass after pass, remembering what keeps them still.
#[derive(Clone, Debug, Default)]
pub struct Placer {
    /// The side each attached card took last, which wins a tie.
    last_side: HashMap<String, Side>,
    /// Where each card was last drawn, which the focused editor keeps.
    last_rect: HashMap<String, Rect>,
}

impl Placer {
    pub fn place(&mut self, geometry: &Geometry, cards: &[CardRequest], limits: &Limits) -> Layout {
        let last_rect = std::mem::take(&mut self.last_rect);
        let mut pass = Pass::new(geometry, limits, &last_rect);
        let mut order: Vec<usize> = (0..cards.len()).collect();
        let layer_of = |card: &CardRequest| {
            if geometry.focused_card.as_deref() == Some(card.id.as_str()) {
                Layer::Editor
            } else {
                card.layer
            }
        };
        order.sort_by(|&a, &b| {
            let (a, b) = (&cards[a], &cards[b]);
            layer_of(a).cmp(&layer_of(b)).then(b.sequence.cmp(&a.sequence)).then(a.id.cmp(&b.id))
        });

        let mut placements: Vec<Option<CardPlacement>> = vec![None; cards.len()];
        let stacks = Stacks::gather(cards, &order, geometry);
        let mut layers: Vec<Layer> = order.iter().map(|&index| layer_of(&cards[index])).collect();
        layers.dedup();
        for layer in layers {
            for &index in &order {
                let card = &cards[index];
                if layer_of(card) != layer {
                    continue;
                }
                if let Placement::Beside { side, gap_pt } = card.placement {
                    let last = self.last_side.get(&card.id).copied();
                    placements[index] = Some(pass.attach(card, layer, side, gap_pt, last));
                }
            }
            for stack in &stacks.list {
                for (index, placement) in pass.stack_layer(stack, cards, layer, &layer_of) {
                    placements[index] = Some(placement);
                }
            }
        }
        for stack in &stacks.list {
            if let Some(fold) = pass.fold_of(stack) {
                pass.folds.push(fold);
            }
        }

        let placements: Vec<CardPlacement> = placements
            .into_iter()
            .zip(cards)
            .map(|(placement, card)| {
                placement.unwrap_or_else(|| CardPlacement::suspended(&card.id, Visibility::Gone))
            })
            .collect();
        let spotlight = pass.spotlight(cards, &order, &placements);
        let placements = pass.finish(cards, placements, spotlight.as_ref());

        let live: HashSet<&str> = cards.iter().map(|card| card.id.as_str()).collect();
        self.last_side.retain(|id, _| live.contains(id.as_str()));
        for placement in &placements {
            if let Some(side) = placement.side {
                self.last_side.insert(placement.id.clone(), side);
            }
        }
        self.last_rect = placements
            .iter()
            .filter_map(|placement| placement.rect.map(|rect| (placement.id.clone(), rect)))
            .collect();
        let folds = pass.folds.iter().map(|fold| fold.snapped(pass.scale)).collect();
        Layout { placements, folds, spotlight: spotlight.map(|s| s.snapped(pass.scale)) }
    }
}

impl Fold {
    fn snapped(&self, scale: f64) -> Fold {
        Fold { rect: self.rect.snapped(scale), ..self.clone() }
    }
}

impl Spotlight {
    fn snapped(self, scale: f64) -> Spotlight {
        Spotlight { cutout: self.cutout.snapped(scale), ..self }
    }
}

/// One stack: the cards at one position inside one container, in the order they show.
#[derive(Debug)]
struct Stack {
    name: String,
    container: String,
    position: Position,
    /// Indexes into the cards, in stack order.
    members: Vec<usize>,
    /// The largest inset any member asked for, which they all share, or in a stack holding
    /// messages the inset `[message_banners]` gives them.
    inset_pt: f64,
    expanded: bool,
    /// Its highest member's layer, which its fold row reserves room in.
    layer: Layer,
}

#[derive(Debug, Default)]
struct Stacks {
    list: Vec<Stack>,
}

impl Stacks {
    /// Each stack's members in layer order, then by publisher rounds: every publisher's newest
    /// card before any publisher's second, newest first within a round.
    fn gather(cards: &[CardRequest], order: &[usize], geometry: &Geometry) -> Stacks {
        let mut stacks = Stacks::default();
        for &index in order {
            let card = &cards[index];
            let Placement::Inside { position, inset_pt } = card.placement else { continue };
            let name = stack_name(&card.target, position);
            let at = if let Some(at) = stacks.list.iter().position(|stack| stack.name == name) {
                at
            } else {
                stacks.list.push(Stack {
                    expanded: geometry.expanded_stacks.contains(&name),
                    name,
                    container: card.target.clone(),
                    position,
                    members: Vec::new(),
                    inset_pt: 0.0,
                    layer: card.layer,
                });
                stacks.list.len() - 1
            };
            let stack = &mut stacks.list[at];
            stack.members.push(index);
            stack.inset_pt = stack.inset_pt.max(inset_pt);
        }
        for stack in &mut stacks.list {
            let messages = stack.members.iter().filter_map(|&index| match cards[index] {
                CardRequest {
                    layer: Layer::Messages,
                    placement: Placement::Inside { inset_pt, .. },
                    ..
                } => Some(inset_pt),
                _ => None,
            });
            if let Some(inset_pt) = messages.reduce(f64::max) {
                stack.inset_pt = inset_pt;
            }
            stack.members = in_rounds(cards, &stack.members);
        }
        stacks
    }
}

/// `members`, already in layer then newest order, regrouped so that within a layer each
/// publisher's first card comes before any publisher's second.
fn in_rounds(cards: &[CardRequest], members: &[usize]) -> Vec<usize> {
    let mut ordered = Vec::with_capacity(members.len());
    let mut start = 0;
    while start < members.len() {
        let layer = cards[members[start]].layer;
        let end = members[start..]
            .iter()
            .position(|&index| cards[index].layer != layer)
            .map_or(members.len(), |offset| start + offset);
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut ranked: Vec<(usize, usize)> = members[start..end]
            .iter()
            .enumerate()
            .map(|(position, &index)| {
                let round = seen.entry(cards[index].publisher.as_str()).or_insert(0);
                *round += 1;
                (*round, position)
            })
            .collect();
        ranked.sort_unstable();
        ordered.extend(ranked.into_iter().map(|(_, position)| members[start + position]));
        start = end;
    }
    ordered
}

/// Where a stack has got to.
#[derive(Clone, Copy, Debug, Default)]
struct StackState {
    /// How far into the stack the next card goes, from the inset edge.
    cursor_pt: f64,
    /// How much of the stack's budget its cards take up.
    used_pt: f64,
    /// Once a card folds, every later card folds too, so the order a person reads stays the
    /// order the stack would show.
    folding: bool,
    hidden: u32,
    widest_pt: f64,
    /// The bottom (or top, for a bottom stack) of the last card shown, for the fold row.
    end_pt: f64,
    any_shown: bool,
    /// A centered stack is laid out whole, at its highest member's layer.
    laid_out: bool,
}

/// One pass's working state.
struct Pass<'a> {
    geometry: &'a Geometry,
    limits: &'a Limits,
    scale: f64,
    /// Room already taken, by layer.
    taken: Vec<Reserved>,
    stacks: HashMap<String, StackState>,
    /// The area of shown stacked cards, against the window budget.
    covered_pt2: f64,
    last_rect: &'a HashMap<String, Rect>,
    /// Where this pass put each stacked card it shows.
    stacked: HashMap<String, Rect>,
    folds: Vec<Fold>,
}

impl<'a> Pass<'a> {
    fn new(
        geometry: &'a Geometry,
        limits: &'a Limits,
        last_rect: &'a HashMap<String, Rect>,
    ) -> Pass<'a> {
        let scale = if geometry.backing_scale > 0.0 { geometry.backing_scale } else { 1.0 };
        Pass {
            geometry,
            limits,
            scale,
            taken: geometry.reserved.clone(),
            stacks: HashMap::new(),
            covered_pt2: 0.0,
            last_rect,
            stacked: HashMap::new(),
            folds: Vec::new(),
        }
    }

    fn target(&self, id: &str) -> Result<Rect, Visibility> {
        let found = self.geometry.targets.iter().find(|target| target.id == id);
        let Some(target) = found else {
            return if id == WINDOW_TARGET {
                Ok(self.geometry.safe_rect)
            } else {
                Err(Visibility::Gone)
            };
        };
        match (target.visibility, target.visible_rect) {
            // A control in the window's chrome, such as a tab, lies outside the safe area and is
            // still pointed at; only the card itself has to stay inside it.
            (Visibility::Visible | Visibility::Clipped, Some(rect)) => {
                if rect.width_pt < MIN_TARGET_PT || rect.height_pt < MIN_TARGET_PT {
                    return Err(Visibility::Covered);
                }
                Ok(rect)
            }
            (Visibility::Visible | Visibility::Clipped, None) => Err(Visibility::Gone),
            (because, _) => Err(because),
        }
    }

    /// What `card` points at: the card it names, once a higher layer has shown it, or its target.
    fn pointed_at(&self, card: &CardRequest) -> Result<Rect, Visibility> {
        let shown = card.target_card.as_ref().and_then(|id| self.stacked.get(id)).copied();
        shown.map_or_else(|| self.target(&card.target), Ok)
    }

    /// A container's visible part that cards may go in: inside the safe area too.
    fn container(&self, id: &str) -> Result<Rect, Visibility> {
        let rect = self.target(id)?;
        let inside = rect.intersection(&self.geometry.safe_rect).ok_or(Visibility::Covered)?;
        if inside.width_pt < MIN_TARGET_PT || inside.height_pt < MIN_TARGET_PT {
            return Err(Visibility::Covered);
        }
        Ok(inside)
    }

    fn coverage_budget_pt2(&self) -> f64 {
        self.geometry.safe_rect.area() * f64::from(self.limits.max_window_coverage_pct) / 100.0
    }

    fn measured(&self, id: &str) -> Option<Size> {
        self.geometry.measured.iter().find(|(card, _)| card == id).map(|(_, size)| *size)
    }

    /// Whether `rect` stays clear of room a layer at or above `layer` holds.
    fn is_clear(&self, rect: &Rect, layer: Layer) -> bool {
        self.taken.iter().all(|taken| taken.layer > layer || !taken.rect.overlaps(rect))
    }

    fn take(&mut self, rect: Rect, layer: Layer) {
        self.taken.push(Reserved { rect, layer });
    }

    fn attach(
        &mut self,
        card: &CardRequest,
        layer: Layer,
        asked: Side,
        gap_pt: f64,
        last: Option<Side>,
    ) -> CardPlacement {
        let target = match self.pointed_at(card) {
            Ok(target) => target,
            Err(because) => return CardPlacement::suspended(&card.id, because),
        };
        let ring = (card.emphasis != Emphasis::None).then_some(target);
        if !card.has_content {
            return CardPlacement {
                id: card.id.clone(),
                presentation: Presentation::Shown,
                rect: None,
                arrow_tip: None,
                side: None,
                fallback: Fallback::None,
                ring,
                suspended_because: None,
            };
        }
        let Some(size) = self.measured(&card.id) else {
            return CardPlacement::suspended(&card.id, Visibility::Hidden);
        };
        let safe = self.geometry.safe_rect;
        let (chosen, detached) = if asked == Side::Auto {
            self.auto_attach(card, target, size, gap_pt, layer, last)
        } else {
            let candidates = self.attachments(&target, size, gap_pt, layer);
            let chosen = [asked, opposite(asked)]
                .into_iter()
                .find_map(|side| candidates.iter().find(|candidate| candidate.side == side))
                .copied()
                .or_else(|| best(&candidates, last));
            (chosen, false)
        };
        let Some(Attachment { side: taken_side, rect, clamped, .. }) = chosen else {
            let mut placement = CardPlacement::suspended(&card.id, Visibility::Covered);
            placement.ring = None;
            return placement;
        };
        debug_assert!(safe.contains(&rect));
        // Every card counts against the window's one budget, attached or stacked; only the
        // focused editor may exceed it.
        if layer != Layer::Editor {
            if self.covered_pt2 + rect.area() > self.coverage_budget_pt2() + EPSILON {
                return CardPlacement::suspended(&card.id, Visibility::Covered);
            }
            self.covered_pt2 += rect.area();
        }
        self.take(rect, layer);
        let fallback = if asked != Side::Auto && taken_side != asked {
            Fallback::Flipped
        } else if clamped || detached {
            Fallback::Clamped
        } else {
            Fallback::None
        };
        CardPlacement {
            id: card.id.clone(),
            presentation: Presentation::Shown,
            rect: Some(rect),
            arrow_tip: (!detached).then(|| arrow_tip(&target, &rect, taken_side)),
            side: (!detached).then_some(taken_side),
            fallback,
            ring,
            suspended_because: None,
        }
    }

    fn auto_attach(
        &self,
        card: &CardRequest,
        target: Rect,
        size: Size,
        gap_pt: f64,
        layer: Layer,
        last: Option<Side>,
    ) -> (Option<Attachment>, bool) {
        let candidates = self.attachments(&target, size, gap_pt, layer);
        let usual = best(&candidates, last);
        if let Some(body) = self
            .geometry
            .targets
            .iter()
            .find(|target| target.id == card.target)
            .and_then(|target| target.pane_body_rect)
        {
            let beside_header: Vec<_> = candidates
                .into_iter()
                .filter(|candidate| !candidate.rect.overlaps(&body))
                .collect();
            if let Some(clear) = best(&beside_header, last) {
                return (Some(clear), false);
            }
            // The card can sit past the pane's far edge without drawing an arrow across it.
            if let Some(clear) =
                best(&self.attachments(&target.union(&body), size, gap_pt, layer), None)
            {
                return (Some(clear), true);
            }
        } else if usual.is_none() && card.target == Role::WindowChrome.name() {
            let around_sheets: Vec<_> = self
                .geometry
                .reserved
                .iter()
                .filter(|reserved| reserved.layer == Layer::Sheet)
                .flat_map(|reserved| self.attachments(&reserved.rect, size, gap_pt, layer))
                .filter(|candidate| !candidate.rect.overlaps(&target))
                .collect();
            return (best(&around_sheets, None), true);
        }
        (usual, false)
    }

    fn attachments(&self, target: &Rect, size: Size, gap_pt: f64, layer: Layer) -> Vec<Attachment> {
        [Side::Below, Side::Above, Side::Right, Side::Left]
            .into_iter()
            .filter_map(|side| {
                self.beside(target, size, side, gap_pt, layer).map(|(rect, clamped)| Attachment {
                    side,
                    rect,
                    clamped,
                    free_area_pt2: self.free_area(target, side, gap_pt, layer),
                })
            })
            .collect()
    }

    /// The card's rect on `side` of `target`, and whether it had to shrink to fit the safe
    /// area. None when it cannot go there without leaving the safe area or covering room a
    /// higher or equal layer holds.
    fn beside(
        &self,
        target: &Rect,
        card: Size,
        side: Side,
        gap_pt: f64,
        layer: Layer,
    ) -> Option<(Rect, bool)> {
        let safe = self.geometry.safe_rect;
        let vertical = matches!(side, Side::Above | Side::Below);
        let (cross_room, cross_wanted) = if vertical {
            (safe.width_pt, card.width_pt)
        } else {
            (safe.height_pt, card.height_pt)
        };
        let shrunk = cross_wanted > cross_room + EPSILON;
        let cross = cross_wanted.min(cross_room);
        let main = if vertical { card.height_pt } else { card.width_pt };
        let main_start = match side {
            Side::Above => {
                let wanted = target.y_pt - gap_pt - main;
                if target.y_pt >= safe.bottom() - EPSILON {
                    wanted.min(safe.bottom() - main)
                } else {
                    wanted
                }
            }
            Side::Below => {
                let wanted = target.bottom() + gap_pt;
                if target.bottom() <= safe.y_pt + EPSILON { wanted.max(safe.y_pt) } else { wanted }
            }
            Side::Left => {
                let wanted = target.x_pt - gap_pt - main;
                if target.x_pt >= safe.right() - EPSILON {
                    wanted.min(safe.right() - main)
                } else {
                    wanted
                }
            }
            Side::Right | Side::Auto => {
                let wanted = target.right() + gap_pt;
                if target.right() <= safe.x_pt + EPSILON { wanted.max(safe.x_pt) } else { wanted }
            }
        };
        let (main_min, main_max) =
            if vertical { (safe.y_pt, safe.bottom()) } else { (safe.x_pt, safe.right()) };
        if main_start < main_min - EPSILON || main_start + main > main_max + EPSILON {
            return None;
        }
        let (target_start, target_end, cross_min, cross_max) = if vertical {
            (target.x_pt, target.right(), safe.x_pt, safe.right())
        } else {
            (target.y_pt, target.bottom(), safe.y_pt, safe.bottom())
        };
        let centered = f64::midpoint(target_start, target_end) - cross / 2.0;
        // Centered on the target first, then flush with either end of it, so that a card can
        // slide past something beside it and still sit level with what it points at.
        let tries = [centered, target_start, target_end - cross];
        tries.into_iter().find_map(|wanted| {
            let start = wanted.clamp(cross_min, (cross_max - cross).max(cross_min));
            // The card's facing edge has to overlap the target along the cross axis so its arrow
            // points at the target rather than into empty space beside it.
            if start + cross <= target_start + EPSILON || start >= target_end - EPSILON {
                return None;
            }
            let clamped = shrunk || (start - wanted).abs() > EPSILON;
            let rect = if vertical {
                Rect::new(start, main_start, cross, main)
            } else {
                Rect::new(main_start, start, main, cross)
            };
            self.is_clear(&rect, layer).then_some((rect, clamped))
        })
    }

    /// How much free room lies on `side` of the target, inside the safe area and outside room
    /// a higher or equal layer holds.
    fn free_area(&self, target: &Rect, side: Side, gap_pt: f64, layer: Layer) -> f64 {
        let safe = self.geometry.safe_rect;
        let region = match side {
            Side::Above => {
                Rect::new(safe.x_pt, safe.y_pt, safe.width_pt, target.y_pt - gap_pt - safe.y_pt)
            }
            Side::Below => {
                let top = target.bottom() + gap_pt;
                Rect::new(safe.x_pt, top, safe.width_pt, safe.bottom() - top)
            }
            Side::Left => {
                Rect::new(safe.x_pt, safe.y_pt, target.x_pt - gap_pt - safe.x_pt, safe.height_pt)
            }
            Side::Right | Side::Auto => {
                let left = target.right() + gap_pt;
                Rect::new(left, safe.y_pt, safe.right() - left, safe.height_pt)
            }
        };
        let blocked: f64 = self
            .taken
            .iter()
            .filter(|taken| taken.layer <= layer)
            .filter_map(|taken| taken.rect.intersection(&region))
            .map(|overlap| overlap.area())
            .sum();
        (region.area() - blocked).max(0.0)
    }

    /// Lays out the members of `stack` that belong to `layer`, after the higher layers' members
    /// already placed.
    fn stack_layer(
        &mut self,
        stack: &Stack,
        cards: &[CardRequest],
        layer: Layer,
        layer_of: &dyn Fn(&CardRequest) -> Layer,
    ) -> Vec<(usize, CardPlacement)> {
        let members: Vec<usize> = stack
            .members
            .iter()
            .copied()
            .filter(|&index| layer_of(&cards[index]) == layer)
            .collect();
        if members.is_empty() {
            return Vec::new();
        }
        let container = match self.container(&stack.container) {
            Ok(container) => container,
            Err(because) => {
                return members
                    .into_iter()
                    .map(|index| (index, CardPlacement::suspended(&cards[index].id, because)))
                    .collect();
            }
        };
        let interior = interior_of(&container, stack.inset_pt);
        let gap_pt = self.limits.stack_gap_pt.max(0.0);
        let fold_reserve_pt = if is_centered(stack.position) {
            2.0 * (FOLD_HEIGHT_PT + gap_pt)
        } else {
            FOLD_HEIGHT_PT + gap_pt
        };
        let frame = Frame {
            // An expanded stack fills its container while keeping room for its Hide pill.
            budget_pt: if stack.expanded {
                (interior.height_pt - fold_reserve_pt).max(0.0)
            } else {
                container.height_pt * f64::from(self.limits.max_stack_height_pct) / 100.0
            },
            interior,
            coverage_budget_pt2: self.coverage_budget_pt2(),
            gap_pt,
        };
        let mut state = self.stacks.get(&stack.name).copied().unwrap_or_default();
        let placed = if is_centered(stack.position) {
            if state.laid_out {
                return Vec::new();
            }
            state.laid_out = true;
            self.centered(stack, cards, &frame, layer_of, &mut state)
        } else {
            members
                .into_iter()
                .map(|index| {
                    let placement = self.at_edge(stack, &cards[index], layer, &frame, &mut state);
                    (index, placement)
                })
                .collect()
        };
        self.stacks.insert(stack.name.clone(), state);
        placed
    }

    /// Places one card in a stack at a top or bottom position.
    fn at_edge(
        &mut self,
        stack: &Stack,
        card: &CardRequest,
        layer: Layer,
        frame: &Frame,
        state: &mut StackState,
    ) -> CardPlacement {
        let editor = layer == Layer::Editor;
        let interior = &frame.interior;
        if !card.has_content {
            return emphasis_only(card, interior);
        }
        let budget = frame.budget_for(card);
        let Some((mut size, clamped)) = self.stacked_size(card, interior, budget) else {
            return CardPlacement::suspended(&card.id, Visibility::Hidden);
        };
        if state.folding && !editor {
            state.hidden += 1;
            return CardPlacement::folded(&card.id);
        }
        // The focused editor stays where it was, at its current size, so that typing into it
        // never chases a card that moved.
        let held = self.last_rect.get(&card.id).filter(|_| editor).map(|last| {
            // Against its own last rect rather than the interior, which a card with a wider
            // inset arriving in the same stack would move.
            let x = horizontal(stack.position, last, size.width_pt);
            let y =
                if grows_up(stack.position) { last.bottom() - size.height_pt } else { last.y_pt };
            Rect::new(x, y, size.width_pt, size.height_pt)
        });
        let held = held.filter(|rect| interior.contains(rect));
        let mut cursor = state.cursor_pt + if state.any_shown { frame.gap_pt } else { 0.0 };
        let mut rect = held.unwrap_or_else(|| stacked_rect(stack.position, interior, cursor, size));
        // Step past room a higher layer holds, such as the message stack, rather than fold
        // behind it, while the budget lasts.
        while held.is_none() && !self.is_clear(&rect, layer) {
            let Some(past) = self.past_obstacle(&rect, stack.position, interior, layer) else {
                break;
            };
            cursor = past;
            // A card already cut to the whole budget would never fit past anything.
            let left = budget - cursor;
            if !state.any_shown && size.height_pt + EPSILON >= budget && left >= LEAST_CUT_PT {
                size.height_pt = left;
            }
            rect = stacked_rect(stack.position, interior, cursor, size);
        }
        let area = size.width_pt * size.height_pt;
        let within_coverage = is_message(card)
            || stack.expanded
            || self.covered_pt2 + area <= frame.coverage_budget_pt2 + EPSILON;
        let mut clamped = clamped;
        let mut fits = editor
            || (cursor + size.height_pt <= budget + EPSILON
                && within_coverage
                && interior.contains(&rect)
                && self.is_clear(&rect, layer));
        if fits && stack.expanded {
            let mut candidate = *state;
            note_shown(&mut candidate, &rect, stack.position);
            if self.fold_rect_for(stack, interior, candidate).is_none() {
                if !state.any_shown
                    && let Some(shrunk) = self.shrink_edge_for_fold(stack, interior, rect)
                {
                    rect = shrunk;
                    size = Size { width_pt: rect.width_pt, height_pt: rect.height_pt };
                    clamped = true;
                } else if !editor {
                    fits = false;
                }
            }
        }
        if !fits {
            state.folding = true;
            state.hidden += 1;
            return CardPlacement::folded(&card.id);
        }
        let area = size.width_pt * size.height_pt;
        if !editor {
            self.covered_pt2 += area;
        }
        state.cursor_pt = if grows_up(stack.position) {
            interior.bottom() - rect.y_pt
        } else {
            rect.bottom() - interior.y_pt
        };
        state.used_pt = state.cursor_pt;
        note_shown(state, &rect, stack.position);
        self.take(rect, layer);
        self.stacked.insert(card.id.clone(), rect);
        self.shown(card, &rect, clamped)
    }

    /// Lays out a centered stack, which grows around its midpoint and so needs its height before
    /// any card gets a place: every member at once, at its own layer.
    fn centered(
        &mut self,
        stack: &Stack,
        cards: &[CardRequest],
        frame: &Frame,
        layer_of: &dyn Fn(&CardRequest) -> Layer,
        state: &mut StackState,
    ) -> Vec<(usize, CardPlacement)> {
        let (interior, gap) = (&frame.interior, frame.gap_pt);
        let coverage_budget = frame.coverage_budget_pt2;
        let mut placed = Vec::with_capacity(stack.members.len());
        let mut shown: Vec<(usize, Size, bool)> = Vec::new();
        for &index in &stack.members {
            let card = &cards[index];
            let editor = layer_of(card) == Layer::Editor;
            if !card.has_content {
                placed.push((index, emphasis_only(card, interior)));
                continue;
            }
            let budget = frame.budget_for(card);
            let Some((size, clamped)) = self.stacked_size(card, interior, budget) else {
                placed.push((index, CardPlacement::suspended(&card.id, Visibility::Hidden)));
                continue;
            };
            let extra = if shown.is_empty() { 0.0 } else { gap };
            let area = size.width_pt * size.height_pt;
            let fits = editor
                || (!state.folding
                    && state.used_pt + extra + size.height_pt <= budget + EPSILON
                    && (is_message(card)
                        || stack.expanded
                        || self.covered_pt2 + area <= coverage_budget + EPSILON));
            if !fits {
                state.folding = true;
                state.hidden += 1;
                placed.push((index, CardPlacement::folded(&card.id)));
                continue;
            }
            state.used_pt += extra + size.height_pt;
            if !editor {
                self.covered_pt2 += area;
            }
            shown.push((index, size, clamped));
        }
        if stack.expanded {
            placed.extend(
                self.fit_centered_for_fold(stack, cards, frame, layer_of, &mut shown, state),
            );
        }
        let tops = self.centered_tops(&shown, cards, interior, gap, state.used_pt, layer_of);
        for ((index, size, clamped), y) in shown.into_iter().zip(tops) {
            let card = &cards[index];
            let layer = layer_of(card);
            let x = horizontal(stack.position, interior, size.width_pt);
            let rect = Rect::new(x, y, size.width_pt, size.height_pt);
            if layer != Layer::Editor && (!self.is_clear(&rect, layer) || !interior.contains(&rect))
            {
                state.hidden += 1;
                placed.push((index, CardPlacement::folded(&card.id)));
                continue;
            }
            note_shown(state, &rect, stack.position);
            self.take(rect, layer);
            self.stacked.insert(card.id.clone(), rect);
            placed.push((index, self.shown(card, &rect, clamped)));
        }
        placed
    }

    /// Shrinks or trims non-editor cards in an expanded centered stack until its Hide pill fits
    /// clear of obstacles inside `frame.interior`.
    fn fit_centered_for_fold(
        &self,
        stack: &Stack,
        cards: &[CardRequest],
        frame: &Frame,
        layer_of: &dyn Fn(&CardRequest) -> Layer,
        shown: &mut Vec<(usize, Size, bool)>,
        state: &mut StackState,
    ) -> Vec<(usize, CardPlacement)> {
        let mut folded = Vec::new();
        let (interior, gap) = (&frame.interior, frame.gap_pt);
        loop {
            let Some(candidate) =
                self.centered_candidate_state(stack, cards, frame, shown, state.used_pt, layer_of)
            else {
                return folded;
            };
            if self.fold_rect_for(stack, interior, candidate).is_some() {
                return folded;
            }
            if shown.len() == 1 {
                let (index, size, _) = shown[0];
                let card = &cards[index];
                let x = horizontal(stack.position, interior, size.width_pt);
                let pill_w = size.width_pt.max(FOLD_MIN_WIDTH_PT).min(interior.width_pt);
                let pill_h = FOLD_HEIGHT_PT.min(interior.height_pt);
                let pill_x = horizontal(stack.position, interior, pill_w);
                let held_y = (layer_of(card) == Layer::Editor)
                    .then(|| self.last_rect.get(&card.id).map(|last| last.y_pt))
                    .flatten();
                let min_top = held_y.unwrap_or(interior.y_pt);
                let mut limit = interior.bottom();
                for taken in &self.taken {
                    if taken.layer <= stack.layer
                        && taken.rect.x_pt < pill_x + pill_w
                        && taken.rect.right() > pill_x
                        && taken.rect.y_pt >= min_top + LEAST_CUT_PT + gap
                        && taken.rect.y_pt < limit
                    {
                        limit = taken.rect.y_pt;
                    }
                }
                let max_bottom = limit - pill_h - gap;
                let (top, max_height) = if let Some(y) = held_y {
                    (y, max_bottom - y)
                } else {
                    let h = 2.0 * (max_bottom - interior.center_y());
                    (interior.center_y() - h / 2.0, h)
                };
                if max_height >= LEAST_CUT_PT && max_height + EPSILON < size.height_pt {
                    let shrunk = Rect::new(x, top, size.width_pt, max_height);
                    if interior.contains(&shrunk)
                        && (layer_of(card) == Layer::Editor
                            || self.is_clear(&shrunk, layer_of(card)))
                    {
                        shown[0].1.height_pt = max_height;
                        shown[0].2 = true;
                        state.used_pt = max_height;
                        continue;
                    }
                }
            }
            let Some(pos) =
                shown.iter().rposition(|&(index, _, _)| layer_of(&cards[index]) != Layer::Editor)
            else {
                return folded;
            };
            let (index, size, _) = shown.remove(pos);
            let removed = size.height_pt + if shown.is_empty() { 0.0 } else { gap };
            state.used_pt = (state.used_pt - removed).max(0.0);
            state.hidden += 1;
            folded.push((index, CardPlacement::folded(&cards[index].id)));
        }
    }

    fn centered_candidate_state(
        &self,
        stack: &Stack,
        cards: &[CardRequest],
        frame: &Frame,
        shown: &[(usize, Size, bool)],
        used_pt: f64,
        layer_of: &dyn Fn(&CardRequest) -> Layer,
    ) -> Option<StackState> {
        let (interior, gap) = (&frame.interior, frame.gap_pt);
        let mut candidate = StackState::default();
        let tops = self.centered_tops(shown, cards, interior, gap, used_pt, layer_of);
        for (&(index, size, _), y) in shown.iter().zip(tops) {
            let layer = layer_of(&cards[index]);
            let x = horizontal(stack.position, interior, size.width_pt);
            let rect = Rect::new(x, y, size.width_pt, size.height_pt);
            if layer != Layer::Editor && (!self.is_clear(&rect, layer) || !interior.contains(&rect))
            {
                continue;
            }
            note_shown(&mut candidate, &rect, stack.position);
        }
        candidate.any_shown.then_some(candidate)
    }

    fn shrink_edge_for_fold(&self, stack: &Stack, interior: &Rect, rect: Rect) -> Option<Rect> {
        let gap = self.limits.stack_gap_pt.max(0.0);
        let pill_w = rect.width_pt.max(FOLD_MIN_WIDTH_PT).min(interior.width_pt);
        let pill_h = FOLD_HEIGHT_PT.min(interior.height_pt);
        let pill_x = horizontal(stack.position, interior, pill_w);
        let up = grows_up(stack.position);
        let shrunk = if up {
            let mut limit = interior.y_pt;
            for taken in &self.taken {
                if taken.layer <= stack.layer
                    && taken.rect.x_pt < pill_x + pill_w
                    && taken.rect.right() > pill_x
                    && taken.rect.bottom() <= rect.bottom() - LEAST_CUT_PT - gap
                    && taken.rect.bottom() > limit
                {
                    limit = taken.rect.bottom();
                }
            }
            let min_top = limit + pill_h + gap;
            let height = rect.bottom() - min_top;
            (height >= LEAST_CUT_PT && height + EPSILON < rect.height_pt)
                .then(|| Rect::new(rect.x_pt, min_top, rect.width_pt, height))?
        } else {
            let mut limit = interior.bottom();
            for taken in &self.taken {
                if taken.layer <= stack.layer
                    && taken.rect.x_pt < pill_x + pill_w
                    && taken.rect.right() > pill_x
                    && taken.rect.y_pt >= rect.y_pt + LEAST_CUT_PT + gap
                    && taken.rect.y_pt < limit
                {
                    limit = taken.rect.y_pt;
                }
            }
            let max_bottom = limit - pill_h - gap;
            let height = max_bottom - rect.y_pt;
            (height >= LEAST_CUT_PT && height + EPSILON < rect.height_pt)
                .then(|| Rect::new(rect.x_pt, rect.y_pt, rect.width_pt, height))?
        };
        let mut candidate = StackState::default();
        note_shown(&mut candidate, &shrunk, stack.position);
        (interior.contains(&shrunk)
            && self.is_clear(&shrunk, stack.layer)
            && self.fold_rect_for(stack, interior, candidate).is_some())
        .then_some(shrunk)
    }

    /// The top of each card a centered stack shows: around the interior's midpoint, or around
    /// the focused editor where it was last drawn, so that typing into it never chases a card
    /// that moved. Cards before the editor stand above it and cards after it below.
    fn centered_tops(
        &self,
        shown: &[(usize, Size, bool)],
        cards: &[CardRequest],
        interior: &Rect,
        gap: f64,
        used_pt: f64,
        layer_of: &dyn Fn(&CardRequest) -> Layer,
    ) -> Vec<f64> {
        let held = shown.iter().enumerate().find_map(|(at, &(index, size, _))| {
            let card = &cards[index];
            let last = self.last_rect.get(&card.id).filter(|_| layer_of(card) == Layer::Editor)?;
            let rect = Rect::new(last.x_pt, last.y_pt, size.width_pt, size.height_pt);
            interior.contains(&rect).then_some((at, last.y_pt))
        });
        let Some((at, held_y)) = held else {
            let mut y = interior.center_y() - used_pt / 2.0;
            return shown
                .iter()
                .map(|&(_, size, _)| {
                    let top = y;
                    y += size.height_pt + gap;
                    top
                })
                .collect();
        };
        let mut tops = vec![0.0; shown.len()];
        tops[at] = held_y;
        let mut above = held_y;
        for i in (0..at).rev() {
            above -= gap + shown[i].1.height_pt;
            tops[i] = above;
        }
        let mut below = held_y + shown[at].1.height_pt + gap;
        for i in at + 1..shown.len() {
            tops[i] = below;
            below += shown[i].1.height_pt + gap;
        }
        tops
    }

    /// The cursor that puts a card of `rect`'s size just past whatever it collides with, in
    /// the direction its stack grows.
    fn past_obstacle(
        &self,
        rect: &Rect,
        position: Position,
        interior: &Rect,
        layer: Layer,
    ) -> Option<f64> {
        let blocking: Vec<Rect> = self
            .taken
            .iter()
            .filter(|taken| taken.layer <= layer && taken.rect.overlaps(rect))
            .map(|taken| taken.rect)
            .collect();
        self.past(&blocking, rect, position, interior)
    }

    /// The cursor just past every one of `blocking`, or None when they leave `rect` where it is.
    fn past(
        &self,
        blocking: &[Rect],
        rect: &Rect,
        position: Position,
        interior: &Rect,
    ) -> Option<f64> {
        let grows_down =
            matches!(position, Position::TopLeft | Position::TopCenter | Position::TopRight);
        let blocking = blocking.iter();
        if grows_down {
            let edge = blocking.map(|blocker| blocker.bottom()).fold(f64::NEG_INFINITY, f64::max);
            (edge > rect.y_pt).then(|| edge - interior.y_pt + self.limits.stack_gap_pt.max(0.0))
        } else {
            let edge = blocking.map(|blocker| blocker.y_pt).fold(f64::INFINITY, f64::min);
            (edge < rect.bottom())
                .then(|| interior.bottom() - edge + self.limits.stack_gap_pt.max(0.0))
        }
    }

    /// The size a stacked card takes: its measured size, shrunk to the container. None when it
    /// was not measured.
    fn stacked_size(
        &self,
        card: &CardRequest,
        interior: &Rect,
        budget: f64,
    ) -> Option<(Size, bool)> {
        let size = self.measured(&card.id)?;
        let width = size.width_pt.min(interior.width_pt);
        let height = size.height_pt.min(interior.height_pt).min(budget.max(0.0));
        let clamped = width + EPSILON < size.width_pt || height + EPSILON < size.height_pt;
        Some((Size { width_pt: width, height_pt: height }, clamped))
    }

    fn shown(&self, card: &CardRequest, rect: &Rect, clamped: bool) -> CardPlacement {
        let ring =
            (card.emphasis != Emphasis::None).then(|| self.target(&card.target).ok()).flatten();
        CardPlacement {
            id: card.id.clone(),
            presentation: Presentation::Shown,
            rect: Some(*rect),
            arrow_tip: None,
            side: None,
            fallback: if clamped { Fallback::Clamped } else { Fallback::None },
            ring,
            suspended_because: None,
        }
    }

    /// Where a stack's fold goes: clear of the pane headers, or over one when no other room is
    /// left, since the fold is the only sign of the cards it counts.
    fn fold_rect_for(&self, stack: &Stack, interior: &Rect, state: StackState) -> Option<Rect> {
        let headers = &self.geometry.pane_headers;
        self.fold_rect_clear_of(headers, stack, interior, state)
            .or_else(|| self.fold_rect_clear_of(&[], stack, interior, state))
    }

    fn fold_rect_clear_of(
        &self,
        headers: &[Rect],
        stack: &Stack,
        interior: &Rect,
        state: StackState,
    ) -> Option<Rect> {
        let blocking = |rect: &Rect| -> Vec<Rect> {
            let taken = self.taken.iter().filter(|taken| taken.layer <= stack.layer);
            let blockers = taken.map(|taken| taken.rect).chain(headers.iter().copied());
            blockers.filter(|blocker| blocker.overlaps(rect)).collect()
        };
        let gap = self.limits.stack_gap_pt.max(0.0);
        let width = state.widest_pt.max(FOLD_MIN_WIDTH_PT).min(interior.width_pt);
        let x = horizontal(stack.position, interior, width);
        let height = FOLD_HEIGHT_PT.min(interior.height_pt);
        let y = match stack.position {
            Position::BottomLeft | Position::BottomCenter | Position::BottomRight => {
                let edge = if state.any_shown { state.end_pt } else { interior.bottom() + gap };
                edge - gap - height
            }
            Position::TopLeft | Position::TopCenter | Position::TopRight => {
                if state.any_shown {
                    state.end_pt + gap
                } else {
                    interior.y_pt
                }
            }
            _ => {
                if state.any_shown {
                    state.end_pt + gap
                } else {
                    interior.center_y() - height / 2.0
                }
            }
        };
        let mut rect = Rect::new(x, y, width, height);
        if !is_centered(stack.position) {
            loop {
                let Some(past) = self.past(&blocking(&rect), &rect, stack.position, interior)
                else {
                    break;
                };
                rect = stacked_rect(
                    stack.position,
                    interior,
                    past,
                    Size { width_pt: width, height_pt: height },
                );
            }
        }
        (interior.contains(&rect) && blocking(&rect).is_empty()).then_some(rect)
    }

    /// The count and Show or Hide button of a stack that folded or was expanded. It reserves its
    /// room like a card of the stack's highest layer, and is left out when no room clear of higher
    /// layers is left for it.
    fn fold_of(&mut self, stack: &Stack) -> Option<Fold> {
        let state = *self.stacks.get(&stack.name)?;
        if state.hidden == 0 && (!stack.expanded || !state.any_shown) {
            return None;
        }
        let interior = interior_of(&self.container(&stack.container).ok()?, stack.inset_pt);
        let rect = self.fold_rect_for(stack, &interior, state)?;
        self.covered_pt2 += rect.area();
        self.take(rect, stack.layer);
        Some(Fold {
            container: stack.container.clone(),
            position: stack.position,
            rect,
            hidden: state.hidden,
            stack: stack.name.clone(),
        })
    }

    /// The one spotlight that draws: the highest card asking for one whose target shows.
    fn spotlight(
        &self,
        cards: &[CardRequest],
        order: &[usize],
        placements: &[CardPlacement],
    ) -> Option<Spotlight> {
        if !self.limits.allow_spotlight {
            return None;
        }
        order.iter().find_map(|&index| {
            let card = &cards[index];
            if card.emphasis != Emphasis::Spotlight
                || placements[index].presentation != Presentation::Shown
            {
                return None;
            }
            let target = self.pointed_at(card).ok()?;
            Some(Spotlight { card: card.id.clone(), cutout: target.outset(SPOTLIGHT_OUTSET_PT) })
        })
    }

    /// Snaps every placement to device pixels. The card the spotlight went to keeps no ring,
    /// a spotlight that lost to another draws as a ring, and a spotlight the person turned off
    /// draws nothing.
    fn finish(
        &self,
        cards: &[CardRequest],
        placements: Vec<CardPlacement>,
        spotlight: Option<&Spotlight>,
    ) -> Vec<CardPlacement> {
        placements
            .into_iter()
            .zip(cards)
            .map(|(mut placement, card)| {
                let lit = spotlight.is_some_and(|spotlight| spotlight.card == placement.id);
                let turned_off =
                    !self.limits.allow_spotlight && card.emphasis == Emphasis::Spotlight;
                if lit || turned_off {
                    placement.ring = None;
                }
                placement.rect = placement.rect.map(|rect| rect.snapped(self.scale));
                placement.ring = placement.ring.map(|ring| ring.snapped(self.scale));
                placement.arrow_tip = placement.arrow_tip.map(|tip| Point {
                    x_pt: snap(tip.x_pt, self.scale),
                    y_pt: snap(tip.y_pt, self.scale),
                });
                placement
            })
            .collect()
    }
}

/// Where a stack's cards may go, and how much room they may take.
#[derive(Debug)]
struct Frame {
    /// The container less the stack's inset on every side.
    interior: Rect,
    /// How far into the stack a plugin's card may reach.
    budget_pt: f64,
    coverage_budget_pt2: f64,
    gap_pt: f64,
}

impl Frame {
    /// How far into the stack `card` may reach. `[plugin_ui]` budgets what plugins take of a
    /// window, and the person's messages are Zeno's own, so a message, focused or not, may reach
    /// across the whole interior.
    fn budget_for(&self, card: &CardRequest) -> f64 {
        if is_message(card) { self.interior.height_pt } else { self.budget_pt }
    }
}

fn is_message(card: &CardRequest) -> bool {
    card.layer == Layer::Messages
}

fn interior_of(container: &Rect, inset_pt: f64) -> Rect {
    let inset = inset_pt.min(container.width_pt / 2.0).min(container.height_pt / 2.0).max(0.0);
    Rect::new(
        container.x_pt + inset,
        container.y_pt + inset,
        (container.width_pt - 2.0 * inset).max(0.0),
        (container.height_pt - 2.0 * inset).max(0.0),
    )
}

fn is_centered(position: Position) -> bool {
    matches!(position, Position::CenterLeft | Position::Center | Position::CenterRight)
}

fn grows_up(position: Position) -> bool {
    matches!(position, Position::BottomLeft | Position::BottomCenter | Position::BottomRight)
}

fn note_shown(state: &mut StackState, rect: &Rect, position: Position) {
    state.widest_pt = state.widest_pt.max(rect.width_pt);
    state.end_pt = match (state.any_shown, grows_up(position)) {
        (false, true) => rect.y_pt,
        (false, false) => rect.bottom(),
        (true, true) => state.end_pt.min(rect.y_pt),
        (true, false) => state.end_pt.max(rect.bottom()),
    };
    state.any_shown = true;
}

/// A ring or spotlight with no card, around the container it names.
fn emphasis_only(card: &CardRequest, container: &Rect) -> CardPlacement {
    CardPlacement {
        id: card.id.clone(),
        presentation: Presentation::Shown,
        rect: None,
        arrow_tip: None,
        side: None,
        fallback: Fallback::None,
        ring: (card.emphasis != Emphasis::None).then_some(*container),
        suspended_because: None,
    }
}

fn opposite(side: Side) -> Side {
    match side {
        Side::Above => Side::Below,
        Side::Below => Side::Above,
        Side::Left => Side::Right,
        Side::Right => Side::Left,
        Side::Auto => Side::Auto,
    }
}

/// The candidate with the most free room. A tie goes to the side the card took last, then to
/// the first in the candidates' order.
fn best(candidates: &[Attachment], last: Option<Side>) -> Option<Attachment> {
    let most = candidates
        .iter()
        .map(|candidate| candidate.free_area_pt2)
        .fold(f64::NEG_INFINITY, f64::max);
    let tied = |candidate: &&Attachment| (most - candidate.free_area_pt2).abs() <= TIE_PT2;
    candidates
        .iter()
        .filter(tied)
        .find(|candidate| Some(candidate.side) == last)
        .or_else(|| candidates.iter().find(tied))
        .copied()
}

/// Free areas this close count as a tie, so that a pixel's difference does not flip a card
/// from one side to the other as a window resizes.
const TIE_PT2: f64 = 1.0;

fn arrow_tip(target: &Rect, card: &Rect, side: Side) -> Point {
    let along = |center: f64, start: f64, end: f64| {
        let (low, high) = (start + ARROW_CORNER_PT, end - ARROW_CORNER_PT);
        if low > high { f64::midpoint(start, end) } else { center.clamp(low, high) }
    };
    match side {
        Side::Above => {
            Point { x_pt: along(target.center_x(), card.x_pt, card.right()), y_pt: target.y_pt }
        }
        Side::Below => {
            Point { x_pt: along(target.center_x(), card.x_pt, card.right()), y_pt: target.bottom() }
        }
        Side::Left => {
            Point { x_pt: target.x_pt, y_pt: along(target.center_y(), card.y_pt, card.bottom()) }
        }
        Side::Right | Side::Auto => {
            Point { x_pt: target.right(), y_pt: along(target.center_y(), card.y_pt, card.bottom()) }
        }
    }
}

fn horizontal(position: Position, interior: &Rect, width: f64) -> f64 {
    match position {
        Position::TopLeft | Position::CenterLeft | Position::BottomLeft => interior.x_pt,
        Position::TopRight | Position::CenterRight | Position::BottomRight => {
            interior.right() - width
        }
        Position::TopCenter | Position::Center | Position::BottomCenter => {
            interior.center_x() - width / 2.0
        }
    }
}

/// A card `cursor` into a top or bottom stack.
fn stacked_rect(position: Position, interior: &Rect, cursor: f64, size: Size) -> Rect {
    let x = horizontal(position, interior, size.width_pt);
    let y = match position {
        Position::BottomLeft | Position::BottomCenter | Position::BottomRight => {
            interior.bottom() - cursor - size.height_pt
        }
        _ => interior.y_pt + cursor,
    };
    Rect::new(x, y, size.width_pt, size.height_pt)
}

#[cfg(test)]
mod tests;
