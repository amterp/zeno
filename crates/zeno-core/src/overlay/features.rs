//! Which overlay controls a build serves, and what two ends of a hop both serve.
//!
//! The schema carries every phase's shapes from the start, so a version number cannot say what
//! works. Each end advertises a [`Features`] set instead. A sender checks a spec against what the
//! receiving end advertised and refuses it `peer_too_old` when anything it needs is missing; a
//! peer that advertises nothing, as an older build does, gets no overlays at all.

use super::spec::{Body, LinkPreview, OverlaySpec, Placement, Target};

/// The delivery phase a feature belongs to, in the order they ship.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    Overlays,
    Replies,
    Practice,
}

/// One control or behavior an end can serve. Each has a stable wire number, the proto enum's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Feature {
    /// Anchored and spatial placement, and plain text cards.
    Placement,
    /// Stacks at a container position, with folding.
    Stacks,
    /// `ttl_ms`.
    Expiry,
    /// A Markdown body.
    Markdown,
    /// Immediate buttons.
    Actions,
    /// A ring or a spotlight.
    Emphasis,
    /// A link rule's overlay preview, and pinning it.
    LinkPreviews,
    /// One pick among offered answers.
    Choices,
    /// A native multiline field and submission outcomes.
    Composer,
    /// `observe`: confirmed human effects.
    Observe,
    /// The `message` role.
    Message,
}

impl Feature {
    pub const ALL: [Feature; 11] = [
        Feature::Placement,
        Feature::Stacks,
        Feature::Expiry,
        Feature::Markdown,
        Feature::Actions,
        Feature::Emphasis,
        Feature::LinkPreviews,
        Feature::Choices,
        Feature::Composer,
        Feature::Observe,
        Feature::Message,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Feature::Placement => "placement",
            Feature::Stacks => "stacks",
            Feature::Expiry => "expiry",
            Feature::Markdown => "markdown",
            Feature::Actions => "actions",
            Feature::Emphasis => "emphasis",
            Feature::LinkPreviews => "link_previews",
            Feature::Choices => "choices",
            Feature::Composer => "composer",
            Feature::Observe => "observe",
            Feature::Message => "message",
        }
    }

    /// The proto enum's number (`OverlayFeature`), the same in all three schemas.
    pub fn wire(self) -> i32 {
        match self {
            Feature::Placement => 1,
            Feature::Stacks => 2,
            Feature::Expiry => 3,
            Feature::Markdown => 4,
            Feature::Actions => 5,
            Feature::Emphasis => 6,
            Feature::LinkPreviews => 7,
            Feature::Choices => 8,
            Feature::Composer => 9,
            Feature::Observe => 10,
            Feature::Message => 11,
        }
    }

    pub fn from_wire(number: i32) -> Option<Feature> {
        Feature::ALL.into_iter().find(|feature| feature.wire() == number)
    }

    pub fn phase(self) -> Phase {
        match self {
            Feature::Placement
            | Feature::Stacks
            | Feature::Expiry
            | Feature::Markdown
            | Feature::Actions
            | Feature::Emphasis
            | Feature::LinkPreviews => Phase::Overlays,
            Feature::Choices | Feature::Composer => Phase::Replies,
            Feature::Observe | Feature::Message => Phase::Practice,
        }
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// A set of [`Feature`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Features(u32);

/// What this build serves. Each feature joins once the work that serves it end to end has
/// landed, so nothing is advertised that would be refused or drawn in part.
pub const RUNTIME: Features = Features::NONE
    .with(Feature::Placement)
    .with(Feature::Stacks)
    .with(Feature::Expiry)
    .with(Feature::Markdown)
    .with(Feature::Actions)
    .with(Feature::Emphasis)
    .with(Feature::LinkPreviews)
    .with(Feature::Choices)
    .with(Feature::Composer)
    .with(Feature::Observe)
    .with(Feature::Message);

impl Features {
    pub const NONE: Features = Features(0);

    pub fn all() -> Features {
        Feature::ALL.into_iter().collect()
    }

    /// Every feature of `phase` and the phases before it.
    pub fn through(phase: Phase) -> Features {
        Feature::ALL.into_iter().filter(|feature| feature.phase() <= phase).collect()
    }

    #[must_use]
    pub const fn with(self, feature: Feature) -> Features {
        Features(self.0 | feature.bit())
    }

    pub const fn contains(self, feature: Feature) -> bool {
        self.0 & feature.bit() != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every feature of `other` is in this set.
    pub const fn covers(self, other: Features) -> bool {
        other.0 & !self.0 == 0
    }

    /// What both ends of a hop serve.
    #[must_use]
    pub const fn negotiate(self, theirs: Features) -> Features {
        Features(self.0 & theirs.0)
    }

    /// The features of `other` this set lacks.
    #[must_use]
    pub const fn missing(self, other: Features) -> Features {
        Features(other.0 & !self.0)
    }

    pub fn iter(self) -> impl Iterator<Item = Feature> {
        Feature::ALL.into_iter().filter(move |feature| self.contains(*feature))
    }

    /// The set an end advertised as wire numbers. A number this build does not know is a
    /// newer peer's feature and is left out; an end that advertised nothing serves nothing.
    pub fn from_wire(numbers: &[i32]) -> Features {
        numbers.iter().copied().filter_map(Feature::from_wire).collect()
    }

    pub fn to_wire(self) -> Vec<i32> {
        self.iter().map(Feature::wire).collect()
    }

    /// Whether human message cards can move from the existing banner renderer to the shared
    /// one: only once the renderer takes every control a message card needs.
    pub fn renders_messages(self) -> bool {
        self.covers(MESSAGE_CARDS)
    }

    /// Names, for a refusal a person reads.
    pub fn names(self) -> String {
        self.iter().map(Feature::name).collect::<Vec<_>>().join(", ")
    }

    /// What `spec` needs of whoever accepts or draws it.
    pub fn required_by(spec: &OverlaySpec) -> Features {
        let mut needed = Features::NONE.with(Feature::Placement);
        if let Placement::Inside { .. } = spec.anchor.placement {
            needed = needed.with(Feature::Stacks);
        }
        if let Target::TerminalMatch { .. } = spec.anchor.target {
            needed = needed.with(Feature::LinkPreviews);
        }
        if let Target::Message(_) = spec.anchor.target {
            needed = needed.with(Feature::Message);
        }
        if spec.ttl_ms.is_some() {
            needed = needed.with(Feature::Expiry);
        }
        if spec.emphasis != super::Emphasis::None {
            needed = needed.with(Feature::Emphasis);
        }
        if spec.observe.is_some() {
            needed = needed.with(Feature::Observe);
        }
        if let Some(card) = &spec.card {
            if let Some(Body::Markdown(_)) = card.body {
                needed = needed.with(Feature::Markdown);
            }
            if !card.actions.is_empty() {
                needed = needed.with(Feature::Actions);
            }
            if !card.choices.is_empty() {
                needed = needed.with(Feature::Choices);
            }
            if card.composer.is_some() {
                needed = needed.with(Feature::Composer);
            }
        }
        needed
    }
}

/// What a window is sent of a link rule with an overlay preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewOffer {
    /// The rule with its card.
    Card,
    /// The rule with its string preview alone, as an older window draws it.
    LineOnly,
    /// Nothing of the rule, its click included: a window that cannot draw a pinned card would
    /// follow the link on Cmd-click, which the rule asked to happen only from the card.
    Withhold,
}

impl Features {
    /// What a window serving this set is sent of a rule with `preview`.
    pub fn offer(self, preview: &LinkPreview) -> PreviewOffer {
        let needed = Features::required_by(&preview.overlay).with(Feature::LinkPreviews);
        if self.covers(needed) {
            PreviewOffer::Card
        } else if preview.pin {
            PreviewOffer::Withhold
        } else {
            PreviewOffer::LineOnly
        }
    }
}

/// What a human message card draws with: a Markdown question, offered answers, a reply field.
const MESSAGE_CARDS: Features = Features::NONE
    .with(Feature::Placement)
    .with(Feature::Stacks)
    .with(Feature::Markdown)
    .with(Feature::Actions)
    .with(Feature::Choices)
    .with(Feature::Composer);

impl FromIterator<Feature> for Features {
    fn from_iter<I: IntoIterator<Item = Feature>>(features: I) -> Features {
        features.into_iter().fold(Features::NONE, Features::with)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_build_advertises_all_overlay_phases_and_draws_messages() {
        assert_eq!(RUNTIME, Features::through(Phase::Practice));
        assert!(RUNTIME.renders_messages());
    }

    #[test]
    fn wire_numbers_are_stable_and_distinct() {
        let numbers: Vec<i32> = Feature::ALL.iter().map(|f| f.wire()).collect();
        assert_eq!(numbers, (1..=11).collect::<Vec<_>>());
        for feature in Feature::ALL {
            assert_eq!(Feature::from_wire(feature.wire()), Some(feature));
        }
        assert_eq!(Feature::from_wire(0), None);
    }

    #[test]
    fn a_newer_peers_unknown_feature_is_ignored_and_round_trips_drop_it() {
        let theirs = Features::from_wire(&[1, 4, 99, -3]);
        assert_eq!(theirs, Features::NONE.with(Feature::Placement).with(Feature::Markdown));
        assert_eq!(Features::from_wire(&theirs.to_wire()), theirs);
    }

    #[test]
    fn an_older_peer_that_advertises_nothing_negotiates_to_nothing() {
        let negotiated = Features::all().negotiate(Features::from_wire(&[]));
        assert!(negotiated.is_empty());
        assert!(!negotiated.renders_messages());
    }

    #[test]
    fn negotiation_is_the_intersection_and_missing_names_the_gap() {
        let ours = Features::through(Phase::Replies);
        let theirs = Features::through(Phase::Overlays).with(Feature::Observe);
        assert_eq!(ours.negotiate(theirs), Features::through(Phase::Overlays));
        let missing = theirs.missing(ours);
        assert_eq!(missing.names(), "choices, composer");
    }

    fn preview(pin: bool, markdown: bool) -> LinkPreview {
        use crate::overlay::{Anchor, Card, Placement, Side, Target, Tone};
        let body = if markdown { Body::Markdown("**$1**".into()) } else { Body::Text("$1".into()) };
        LinkPreview {
            pin,
            overlay: OverlaySpec {
                window: None,
                tab: None,
                anchor: Anchor {
                    target: Target::TerminalMatch { handle: None },
                    placement: Placement::Beside { side: Side::Above, gap_pt: 6.0 },
                },
                emphasis: crate::overlay::Emphasis::None,
                observe: None,
                card: Some(Card {
                    title: None,
                    tone: Tone::Neutral,
                    shortcut: None,
                    body: Some(body),
                    actions: Vec::new(),
                    choices: Vec::new(),
                    composer: None,
                    status: None,
                }),
                ttl_ms: None,
            },
            load: None,
        }
    }

    #[test]
    fn a_window_that_cannot_draw_a_preview_gets_its_line_or_nothing_if_pinned() {
        let windows = Features::through(Phase::Overlays);
        assert_eq!(windows.offer(&preview(true, true)), PreviewOffer::Card);
        let plain = Features::NONE.with(Feature::Placement).with(Feature::LinkPreviews);
        assert_eq!(plain.offer(&preview(false, false)), PreviewOffer::Card);
        assert_eq!(plain.offer(&preview(false, true)), PreviewOffer::LineOnly);
        assert_eq!(plain.offer(&preview(true, true)), PreviewOffer::Withhold);
        assert_eq!(Features::NONE.offer(&preview(false, false)), PreviewOffer::LineOnly);
        assert_eq!(Features::NONE.offer(&preview(true, false)), PreviewOffer::Withhold);
    }

    #[test]
    fn messages_stay_on_the_banner_renderer_until_replies_are_served() {
        assert!(!Features::through(Phase::Overlays).renders_messages());
        assert!(Features::through(Phase::Replies).renders_messages());
    }

    #[test]
    fn phases_group_features_as_the_delivery_plan_does() {
        assert_eq!(
            Features::through(Phase::Overlays).names(),
            "placement, stacks, expiry, markdown, actions, emphasis, link_previews"
        );
        assert_eq!(Features::through(Phase::Practice), Features::all());
    }
}
