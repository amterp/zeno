//! Overlays on the daemon's wire, turned into `zeno_core::overlay`'s types and back.
//!
//! A received spec becomes a [`Draft`] and goes through the same validator as every other
//! producer's, so nothing here decides what is valid. The public API's overlay messages carry the
//! same field numbers and enum values as these, which `tests/overlay_wire.rs` holds, so the daemon
//! converts an API message by re-encoding it as this crate's.

use zeno_core::overlay::{
    Card, Delivery, Draft, DraftAnchor, DraftBody, DraftButton, DraftCard, DraftChoice,
    DraftComposer, DraftLinkPreview, Effect, EndReason, Features, Feedback, LinkPreview, Notice,
    Origin, OverlaySpec as Spec, PaneRef, Position, PreviewLoad, PreviewOffer, Receipt,
    RejectionCode, Role, Side, Signal, SuspendReason, Tone,
};

use crate::{
    OverlayAnchor, OverlayBody, OverlayButton, OverlayCard, OverlayChoice, OverlayComposer,
    OverlayDelivery, OverlayEffect, OverlayEmphasis, OverlayEndReason, OverlayFeedback,
    OverlayLinkPreview, OverlayOrigin, OverlayPane, OverlayPosition, OverlayReceipt,
    OverlayRejection, OverlayRole, OverlaySide, OverlaySignal, OverlaySpec, OverlaySuspendReason,
    OverlayTone, PluginLinkRule, overlay_body,
};

/// The draft a received spec asks for. An enum value this build does not know becomes a name
/// the validator refuses, rather than a silent default.
pub fn draft(spec: &OverlaySpec) -> Draft {
    let at = spec.at.clone().unwrap_or_default();
    Draft {
        window: spec.window.clone(),
        tab: spec.tab.clone(),
        at: DraftAnchor {
            role: match OverlayRole::try_from(at.role) {
                Ok(OverlayRole::Unspecified) => String::new(),
                Ok(role) => role_of(role).map_or_else(|| unknown(at.role), |r| r.name().into()),
                Err(_) => unknown(at.role),
            },
            daemon: at.daemon,
            pane: at.pane,
            tab: at.tab,
            handle: at.handle,
            group: at.group,
            number: at.number,
            side: named(at.side, |side| side_of(side).map(Side::name)),
            gap_pt: at.gap_pt,
            position: named(at.position, |position| position_of(position).map(Position::name)),
            inset_pt: at.inset_pt,
        },
        emphasis: named(spec.emphasis, |emphasis| match emphasis {
            OverlayEmphasis::Unspecified => None,
            OverlayEmphasis::None => Some("none"),
            OverlayEmphasis::Ring => Some("ring"),
            OverlayEmphasis::Spotlight => Some("spotlight"),
        }),
        observe: named(spec.observe, |effect| effect_of(effect).map(Effect::name)),
        card: spec.card.as_ref().map(card_draft),
        ttl_ms: spec.ttl_ms,
    }
}

/// The draft a received card asks for, for the validator its use calls for.
pub fn card_draft(card: &OverlayCard) -> DraftCard {
    DraftCard {
        title: card.title.clone(),
        tone: named(card.tone, |tone| tone_of(tone).map(Tone::name)),
        shortcut: card.shortcut.clone(),
        body: card.body.as_ref().map(|body| match &body.content {
            Some(overlay_body::Content::Text(text)) => {
                DraftBody { text: Some(text.clone()), markdown: None }
            }
            Some(overlay_body::Content::Markdown(text)) => {
                DraftBody { text: None, markdown: Some(text.clone()) }
            }
            None => DraftBody::default(),
        }),
        actions: card
            .actions
            .iter()
            .map(|b| DraftButton { id: b.id.clone(), label: b.label.clone() })
            .collect(),
        choices: card
            .choices
            .iter()
            .map(|c| DraftChoice {
                id: c.id.clone(),
                label: c.label.clone(),
                recommended: c.recommended,
            })
            .collect(),
        composer: card.composer.as_ref().map(|c| DraftComposer {
            placeholder: c.placeholder.clone(),
            submit: c.submit.clone(),
        }),
        status: card.status.clone(),
    }
}

/// A validated card as it crosses the wire.
pub fn card_to_wire(card: &Card) -> OverlayCard {
    OverlayCard {
        title: card.title.clone(),
        tone: tone_to_wire(card.tone).into(),
        shortcut: card.shortcut.clone(),
        body: card.body.as_ref().map(|body| OverlayBody {
            content: Some(match body {
                zeno_core::overlay::Body::Text(text) => overlay_body::Content::Text(text.clone()),
                zeno_core::overlay::Body::Markdown(text) => {
                    overlay_body::Content::Markdown(text.clone())
                }
            }),
        }),
        actions: card
            .actions
            .iter()
            .map(|b| OverlayButton { id: b.id.clone(), label: b.label.clone() })
            .collect(),
        choices: card
            .choices
            .iter()
            .map(|c| OverlayChoice {
                id: c.id.clone(),
                label: c.label.clone(),
                recommended: c.recommended,
            })
            .collect(),
        composer: card.composer.as_ref().map(|c| OverlayComposer {
            placeholder: c.placeholder.clone(),
            submit: Some(c.submit.clone()),
        }),
        status: card.status.clone(),
    }
}

/// A validated spec as it crosses the wire.
pub fn to_wire(spec: &Spec) -> OverlaySpec {
    let draft = Draft::from(spec);
    let at = draft.at;
    let role = Role::from_name(&at.role).expect("a validated spec names a known role");
    OverlaySpec {
        window: draft.window,
        tab: draft.tab,
        at: Some(OverlayAnchor {
            role: role_to_wire(role).into(),
            daemon: at.daemon,
            pane: at.pane,
            tab: at.tab,
            handle: at.handle,
            side: at
                .side
                .as_deref()
                .and_then(Side::from_name)
                .map_or(0, |s| side_to_wire(s).into()),
            gap_pt: at.gap_pt,
            position: at
                .position
                .as_deref()
                .and_then(Position::from_name)
                .map_or(0, |p| position_to_wire(p).into()),
            inset_pt: at.inset_pt,
            group: at.group,
            number: at.number,
        }),
        emphasis: match spec.emphasis {
            zeno_core::overlay::Emphasis::None => OverlayEmphasis::None,
            zeno_core::overlay::Emphasis::Ring => OverlayEmphasis::Ring,
            zeno_core::overlay::Emphasis::Spotlight => OverlayEmphasis::Spotlight,
        }
        .into(),
        observe: spec.observe.map_or(0, |effect| effect_to_wire(effect).into()),
        card: spec.card.as_ref().map(card_to_wire),
        ttl_ms: spec.ttl_ms,
    }
}

pub fn feedback_to_wire(notice: &Notice) -> OverlayFeedback {
    let Notice::Overlay(Feedback { key, generation, signal }) = notice else {
        return OverlayFeedback {
            signal: OverlaySignal::Resync.into(),
            ..OverlayFeedback::default()
        };
    };
    let mut wire = OverlayFeedback {
        key: key.clone(),
        generation: *generation,
        signal: match signal {
            Signal::Visible { .. } => OverlaySignal::Visible,
            Signal::Suspended { .. } => OverlaySignal::Suspended,
            Signal::Applied { .. } => OverlaySignal::Applied,
            Signal::Button { .. } => OverlaySignal::Button,
            Signal::Submitted { .. } => OverlaySignal::Submitted,
            Signal::Dismissed => OverlaySignal::Dismissed,
            Signal::Ended { .. } => OverlaySignal::Ended,
        }
        .into(),
        ..OverlayFeedback::default()
    };
    match signal {
        Signal::Visible { window, tab } => {
            wire.window.clone_from(window);
            wire.tab.clone_from(tab);
        }
        Signal::Suspended { reason } => wire.suspend_reason = suspend_to_wire(*reason).into(),
        Signal::Applied { effect, invocation, subject } => {
            wire.effect = effect_to_wire(*effect).into();
            wire.invocation.clone_from(invocation);
            wire.subject =
                Some(OverlayPane { daemon: subject.daemon.clone(), pane: subject.pane.clone() });
        }
        Signal::Button { button, origin } => {
            wire.button.clone_from(button);
            wire.origin = match origin {
                Origin::Window => OverlayOrigin::Window,
                Origin::Script => OverlayOrigin::Script,
            }
            .into();
        }
        Signal::Submitted { submission, choice, text } => {
            wire.submission.clone_from(submission);
            wire.choice.clone_from(choice);
            wire.text.clone_from(text);
        }
        Signal::Dismissed => {}
        Signal::Ended { reason } => wire.end_reason = end_to_wire(*reason).into(),
    }
    wire
}

/// What a received feedback says, or `None` when it carries a signal or reason this build does
/// not know, which a publisher treats as a resync.
pub fn notice(wire: &OverlayFeedback) -> Option<Notice> {
    let signal = match OverlaySignal::try_from(wire.signal).ok()? {
        OverlaySignal::Unspecified => return None,
        OverlaySignal::Resync => return Some(Notice::Resync),
        OverlaySignal::Visible => {
            Signal::Visible { window: wire.window.clone(), tab: wire.tab.clone() }
        }
        OverlaySignal::Suspended => Signal::Suspended {
            reason: match OverlaySuspendReason::try_from(wire.suspend_reason).ok()? {
                OverlaySuspendReason::Unspecified => return None,
                OverlaySuspendReason::Covered => SuspendReason::Covered,
                OverlaySuspendReason::Folded => SuspendReason::Folded,
                OverlaySuspendReason::Hidden => SuspendReason::Hidden,
            },
        },
        OverlaySignal::Applied => {
            let subject = wire.subject.as_ref()?;
            Signal::Applied {
                effect: effect_of(OverlayEffect::try_from(wire.effect).ok()?)?,
                invocation: wire.invocation.clone(),
                subject: PaneRef { daemon: subject.daemon.clone(), pane: subject.pane.clone() },
            }
        }
        OverlaySignal::Button => Signal::Button {
            button: wire.button.clone(),
            origin: match OverlayOrigin::try_from(wire.origin).ok()? {
                OverlayOrigin::Unspecified => return None,
                OverlayOrigin::Window => Origin::Window,
                OverlayOrigin::Script => Origin::Script,
            },
        },
        OverlaySignal::Submitted => Signal::Submitted {
            submission: wire.submission.clone(),
            choice: wire.choice.clone(),
            text: wire.text.clone(),
        },
        OverlaySignal::Dismissed => Signal::Dismissed,
        OverlaySignal::Ended => {
            Signal::Ended { reason: end_of(OverlayEndReason::try_from(wire.end_reason).ok()?)? }
        }
    };
    Some(Notice::Overlay(Feedback { key: wire.key.clone(), generation: wire.generation, signal }))
}

pub fn receipt_to_wire(receipt: &Receipt) -> OverlayReceipt {
    let (delivery, reason) = match &receipt.delivery {
        Delivery::Pending => (OverlayDelivery::Pending, String::new()),
        Delivery::Delivered => (OverlayDelivery::Delivered, String::new()),
        Delivery::Refused { reason } => (OverlayDelivery::Refused, reason.clone()),
        Delivery::Uncertain { reason } => (OverlayDelivery::Uncertain, reason.clone()),
    };
    OverlayReceipt {
        submission: receipt.submission.clone(),
        delivery: delivery.into(),
        reason,
        generation: receipt.generation,
    }
}

/// The draft a received link rule preview asks for, for the link rule validator.
pub fn link_preview_draft(preview: &OverlayLinkPreview) -> DraftLinkPreview {
    DraftLinkPreview {
        pin: preview.pin,
        overlay: preview.overlay.as_ref().map(draft).unwrap_or_default(),
        load: preview.loads.then_some(PreviewLoad { cache_ms: preview.cache_ms }),
    }
}

pub fn link_preview_to_wire(preview: &LinkPreview) -> OverlayLinkPreview {
    OverlayLinkPreview {
        pin: preview.pin,
        overlay: Some(to_wire(&preview.overlay)),
        loads: preview.load.is_some(),
        cache_ms: preview.load.map_or(0, |load| load.cache_ms),
    }
}

/// `rule` as a window serving `window` is sent it, with `preview` its validated overlay
/// preview: with the card when the window draws it, with its string preview alone when it does
/// not, and not at all when the rule is pinned, since the window would follow on Cmd-click a
/// link the rule meant to follow only from the card.
pub fn link_rule_for(
    window: Features,
    mut rule: PluginLinkRule,
    preview: Option<&LinkPreview>,
) -> Option<PluginLinkRule> {
    rule.overlay_preview = None;
    let Some(preview) = preview else {
        return Some(rule);
    };
    match window.offer(preview) {
        PreviewOffer::Card => rule.overlay_preview = Some(link_preview_to_wire(preview)),
        PreviewOffer::LineOnly => {}
        PreviewOffer::Withhold => return None,
    }
    Some(rule)
}

pub fn rejection_to_wire(code: RejectionCode) -> OverlayRejection {
    match code {
        RejectionCode::Invalid => OverlayRejection::Invalid,
        RejectionCode::WrongScope => OverlayRejection::WrongScope,
        RejectionCode::Busy => OverlayRejection::Busy,
        RejectionCode::Limit => OverlayRejection::Limit,
        RejectionCode::PeerTooOld => OverlayRejection::PeerTooOld,
        RejectionCode::Unsupported => OverlayRejection::Unsupported,
        RejectionCode::Stale => OverlayRejection::Stale,
    }
}

fn unknown(number: i32) -> String {
    format!("#{number}")
}

/// The name of a wire enum value: `None` for unspecified, and an unknown value's number so the
/// validator refuses it.
fn named<E: TryFrom<i32>>(number: i32, name: impl Fn(E) -> Option<&'static str>) -> Option<String> {
    match E::try_from(number) {
        _ if number == 0 => None,
        Ok(value) => Some(name(value).map_or_else(|| unknown(number), str::to_string)),
        Err(_) => Some(unknown(number)),
    }
}

const ROLES: [(OverlayRole, Role); 10] = [
    (OverlayRole::PaneHeader, Role::PaneHeader),
    (OverlayRole::PaneBody, Role::PaneBody),
    (OverlayRole::SidebarRow, Role::SidebarRow),
    (OverlayRole::Tab, Role::Tab),
    (OverlayRole::WindowChrome, Role::WindowChrome),
    (OverlayRole::WindowOmniBar, Role::OmniBar),
    (OverlayRole::TerminalMatch, Role::TerminalMatch),
    (OverlayRole::Window, Role::Window),
    (OverlayRole::Pane, Role::Pane),
    (OverlayRole::Message, Role::Message),
];

fn role_of(wire: OverlayRole) -> Option<Role> {
    ROLES.iter().find(|(w, _)| *w == wire).map(|(_, role)| *role)
}

fn role_to_wire(role: Role) -> OverlayRole {
    ROLES.iter().find(|(_, r)| *r == role).map(|(wire, _)| *wire).unwrap_or_default()
}

const SIDES: [(OverlaySide, Side); 5] = [
    (OverlaySide::Auto, Side::Auto),
    (OverlaySide::Above, Side::Above),
    (OverlaySide::Below, Side::Below),
    (OverlaySide::Left, Side::Left),
    (OverlaySide::Right, Side::Right),
];

fn side_of(wire: OverlaySide) -> Option<Side> {
    SIDES.iter().find(|(w, _)| *w == wire).map(|(_, side)| *side)
}

fn side_to_wire(side: Side) -> OverlaySide {
    SIDES.iter().find(|(_, s)| *s == side).map(|(wire, _)| *wire).unwrap_or_default()
}

const POSITIONS: [(OverlayPosition, Position); 9] = [
    (OverlayPosition::TopLeft, Position::TopLeft),
    (OverlayPosition::TopCenter, Position::TopCenter),
    (OverlayPosition::TopRight, Position::TopRight),
    (OverlayPosition::CenterLeft, Position::CenterLeft),
    (OverlayPosition::Center, Position::Center),
    (OverlayPosition::CenterRight, Position::CenterRight),
    (OverlayPosition::BottomLeft, Position::BottomLeft),
    (OverlayPosition::BottomCenter, Position::BottomCenter),
    (OverlayPosition::BottomRight, Position::BottomRight),
];

fn position_of(wire: OverlayPosition) -> Option<Position> {
    POSITIONS.iter().find(|(w, _)| *w == wire).map(|(_, position)| *position)
}

fn position_to_wire(position: Position) -> OverlayPosition {
    POSITIONS.iter().find(|(_, p)| *p == position).map(|(wire, _)| *wire).unwrap_or_default()
}

const EFFECTS: [(OverlayEffect, Effect); 7] = [
    (OverlayEffect::PaneSplitRight, Effect::PaneSplitRight),
    (OverlayEffect::PaneSelected, Effect::PaneSelected),
    (OverlayEffect::TabZoomed, Effect::TabZoomed),
    (OverlayEffect::TabUnzoomed, Effect::TabUnzoomed),
    (OverlayEffect::OmniBarOpened, Effect::OmniBarOpened),
    (OverlayEffect::PaneFloated, Effect::PaneFloated),
    (OverlayEffect::TabCreated, Effect::TabCreated),
];

fn effect_of(wire: OverlayEffect) -> Option<Effect> {
    EFFECTS.iter().find(|(w, _)| *w == wire).map(|(_, effect)| *effect)
}

fn effect_to_wire(effect: Effect) -> OverlayEffect {
    EFFECTS.iter().find(|(_, e)| *e == effect).map(|(wire, _)| *wire).unwrap_or_default()
}

const TONES: [(OverlayTone, Tone); 5] = [
    (OverlayTone::Neutral, Tone::Neutral),
    (OverlayTone::Info, Tone::Info),
    (OverlayTone::Success, Tone::Success),
    (OverlayTone::Warning, Tone::Warning),
    (OverlayTone::Error, Tone::Error),
];

pub fn tone_of(wire: OverlayTone) -> Option<Tone> {
    TONES.iter().find(|(w, _)| *w == wire).map(|(_, tone)| *tone)
}

pub fn tone_to_wire(tone: Tone) -> OverlayTone {
    TONES.iter().find(|(_, t)| *t == tone).map(|(wire, _)| *wire).unwrap_or_default()
}

const ENDS: [(OverlayEndReason, EndReason); 6] = [
    (OverlayEndReason::TargetGone, EndReason::TargetGone),
    (OverlayEndReason::WindowClosed, EndReason::WindowClosed),
    (OverlayEndReason::NeedsWindow, EndReason::NeedsWindow),
    (OverlayEndReason::Expired, EndReason::Expired),
    (OverlayEndReason::Replaced, EndReason::Replaced),
    (OverlayEndReason::Removed, EndReason::Removed),
];

fn end_of(wire: OverlayEndReason) -> Option<EndReason> {
    ENDS.iter().find(|(w, _)| *w == wire).map(|(_, reason)| *reason)
}

fn end_to_wire(reason: EndReason) -> OverlayEndReason {
    ENDS.iter().find(|(_, r)| *r == reason).map(|(wire, _)| *wire).unwrap_or_default()
}

fn suspend_to_wire(reason: SuspendReason) -> OverlaySuspendReason {
    match reason {
        SuspendReason::Covered => OverlaySuspendReason::Covered,
        SuspendReason::Folded => OverlaySuspendReason::Folded,
        SuspendReason::Hidden => OverlaySuspendReason::Hidden,
    }
}

#[cfg(test)]
mod tests;
