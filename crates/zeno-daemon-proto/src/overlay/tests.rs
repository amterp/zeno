use prost::Message;
use zeno_core::overlay::{Context, Feature, Features, Limits, Rejection, Scope, validate};

use super::*;
use crate::OverlayFeature;

fn everything(validate_as: Scope<'static>) -> impl Fn(&Draft) -> Result<Spec, Rejection> {
    move |draft| {
        let limits = Limits::default();
        let context = Context { scope: validate_as, features: Features::all(), limits: &limits };
        validate("k", draft, &context)
    }
}

fn anchored(role: &str) -> DraftAnchor {
    let message = role == "message";
    let pane = !message && !matches!(role, "tab" | "window" | "terminal.match");
    DraftAnchor {
        role: role.into(),
        daemon: (pane || message).then(|| "laptop".into()),
        pane: pane.then(|| "p1".into()),
        tab: (role == "tab").then(|| "t1".into()),
        group: message.then(|| "review".into()),
        number: message.then_some(4),
        ..DraftAnchor::default()
    }
}

fn drafts() -> Vec<Draft> {
    let card = |body: DraftBody| DraftCard {
        title: Some("Title".into()),
        body: Some(body),
        ..DraftCard::default()
    };
    let mut drafts = Vec::new();
    for role in Role::ALL.map(Role::name) {
        if role == "terminal.match" {
            continue;
        }
        let mut at = anchored(role);
        if Role::from_name(role).unwrap().is_container() {
            at.position = Some("center".into());
        }
        drafts.push(Draft {
            window: Some("w1".into()),
            at,
            card: Some(card(DraftBody { text: Some("hello".into()), markdown: None })),
            ..Draft::default()
        });
    }
    for position in Position::ALL {
        drafts.push(Draft {
            window: Some("w1".into()),
            at: DraftAnchor {
                position: Some(position.name().into()),
                inset_pt: Some(4.5),
                ..anchored("window")
            },
            card: Some(DraftCard { tone: Some("warning".into()), ..card(DraftBody::default()) }),
            ttl_ms: Some(2500),
            ..Draft::default()
        });
    }
    for (side, effect) in Side::ALL.into_iter().zip(Effect::ALL) {
        drafts.push(Draft {
            tab: Some("t1".into()),
            at: DraftAnchor {
                side: Some(side.name().into()),
                gap_pt: Some(3.0),
                ..anchored("pane.header")
            },
            emphasis: Some("spotlight".into()),
            observe: Some(effect.name().into()),
            card: None,
            ..Draft::default()
        });
    }
    drafts.push(Draft {
        window: Some("w1".into()),
        at: DraftAnchor { position: Some("top_right".into()), ..anchored("window") },
        card: Some(DraftCard {
            shortcut: Some("core.zoom".into()),
            status: Some("Sending".into()),
            actions: vec![DraftButton { id: "go".into(), label: "Go".into() }],
            choices: vec![
                DraftChoice { id: "a".into(), label: "A".into(), recommended: true },
                DraftChoice { id: "b".into(), label: "B".into(), recommended: false },
            ],
            composer: Some(DraftComposer { placeholder: Some("Note".into()), submit: None }),
            ..card(DraftBody { text: None, markdown: Some("**Pick**".into()) })
        }),
        ..Draft::default()
    });
    for draft in &mut drafts {
        if draft.card.as_ref().is_some_and(|c| c.body == Some(DraftBody::default())) {
            draft.card.as_mut().unwrap().body = None;
        }
    }
    drafts
}

#[test]
fn every_spec_survives_the_wire_and_validates_back_to_itself() {
    let check = everything(Scope::Workstation);
    for draft in drafts() {
        let spec = check(&draft).unwrap_or_else(|why| panic!("{draft:?}: {why}"));
        let bytes = to_wire(&spec).encode_to_vec();
        let received = OverlaySpec::decode(bytes.as_slice()).unwrap();
        assert_eq!(check(&super::draft(&received)).unwrap(), spec);
    }
}

#[test]
fn a_default_composer_survives_the_wire_without_a_blank_placeholder() {
    let check = everything(Scope::Workstation);
    let draft = Draft {
        at: DraftAnchor { position: Some("center".into()), ..anchored("window") },
        window: Some("w1".into()),
        card: Some(DraftCard {
            title: Some("Why?".into()),
            composer: Some(DraftComposer::default()),
            ..DraftCard::default()
        }),
        ..Draft::default()
    };
    let spec = check(&draft).unwrap();
    let wire = to_wire(&spec);
    assert_eq!(wire.card.as_ref().unwrap().composer.as_ref().unwrap().placeholder, None);
    let received = OverlaySpec::decode(wire.encode_to_vec().as_slice()).unwrap();
    assert_eq!(check(&super::draft(&received)).unwrap(), spec);
}

#[test]
fn a_link_preview_target_survives_the_wire() {
    let check = everything(Scope::LinkRule);
    let draft = Draft {
        at: DraftAnchor { handle: Some("h1".into()), ..anchored("terminal.match") },
        card: Some(DraftCard { title: Some("ZEN-1".into()), ..DraftCard::default() }),
        ..Draft::default()
    };
    let spec = check(&draft).unwrap();
    assert_eq!(check(&super::draft(&to_wire(&spec))).unwrap(), spec);
}

#[test]
fn an_unknown_enum_value_is_refused_by_the_validator_not_defaulted() {
    let mut wire = to_wire(&everything(Scope::Workstation)(&drafts()[0]).unwrap());
    wire.at.as_mut().unwrap().role = 99;
    let refused = everything(Scope::Workstation)(&draft(&wire)).unwrap_err();
    assert!(refused.reason.contains("\"#99\""), "{refused}");
    let mut wire = to_wire(&everything(Scope::Workstation)(&drafts()[0]).unwrap());
    wire.emphasis = 42;
    let refused = everything(Scope::Workstation)(&draft(&wire)).unwrap_err();
    assert!(refused.reason.contains("emphasis \"#42\""), "{refused}");
}

#[test]
fn unspecified_enum_values_mean_the_publisher_did_not_say() {
    let wire = OverlaySpec {
        window: Some("w1".into()),
        at: Some(OverlayAnchor {
            role: OverlayRole::Window.into(),
            position: OverlayPosition::Center.into(),
            ..OverlayAnchor::default()
        }),
        card: Some(OverlayCard {
            body: Some(OverlayBody { content: Some(overlay_body::Content::Text("x".into())) }),
            ..OverlayCard::default()
        }),
        ..OverlaySpec::default()
    };
    let asked = draft(&wire);
    assert_eq!((asked.emphasis, asked.observe, asked.at.side), (None, None, None));
    assert_eq!(asked.card.unwrap().tone, None);
}

fn notices() -> Vec<Notice> {
    let feedback = |signal| Notice::Overlay(Feedback { key: "k".into(), generation: 3, signal });
    vec![
        feedback(Signal::Visible { window: "w1".into(), tab: Some("t1".into()) }),
        feedback(Signal::Visible { window: "w1".into(), tab: None }),
        feedback(Signal::Suspended { reason: SuspendReason::Covered }),
        feedback(Signal::Suspended { reason: SuspendReason::Folded }),
        feedback(Signal::Suspended { reason: SuspendReason::Hidden }),
        feedback(Signal::Applied {
            effect: Effect::PaneFloated,
            invocation: "i1".into(),
            subject: PaneRef { daemon: "laptop".into(), pane: "p1".into() },
        }),
        feedback(Signal::Button { button: "skip".into(), origin: Origin::Window }),
        feedback(Signal::Button { button: "skip".into(), origin: Origin::Script }),
        feedback(Signal::Submitted {
            submission: "s1".into(),
            choice: None,
            text: Some("x".into()),
        }),
        feedback(Signal::Dismissed),
        Notice::Resync,
    ]
    .into_iter()
    .chain(ENDS.map(|(_, reason)| feedback(Signal::Ended { reason })))
    .collect()
}

#[test]
fn every_delivery_has_its_own_wire_value_and_keeps_its_reason() {
    let receipt = |delivery| Receipt { generation: 4, submission: "s1".into(), delivery };
    let cases = [
        (Delivery::Pending, OverlayDelivery::Pending, ""),
        (Delivery::Delivered, OverlayDelivery::Delivered, ""),
        (Delivery::Refused { reason: "full".into() }, OverlayDelivery::Refused, "full"),
        (Delivery::Uncertain { reason: "gone".into() }, OverlayDelivery::Uncertain, "gone"),
    ];
    for (delivery, wire, reason) in cases {
        let sent = receipt_to_wire(&receipt(delivery));
        assert_eq!((sent.delivery(), sent.reason.as_str()), (wire, reason));
        assert_eq!((sent.generation, sent.submission.as_str()), (4, "s1"));
    }
}

fn link_rule() -> PluginLinkRule {
    PluginLinkRule {
        plugin: "tickets".into(),
        id: "issue".into(),
        pattern: "ZEN-([0-9]+)".into(),
        preview: Some("ZEN-$1".into()),
        target: Some(crate::plugin_link_rule::Target::Url("https://t.test/$1".into())),
        ..PluginLinkRule::default()
    }
}

fn link_preview(pin: bool) -> LinkPreview {
    let limits = Limits::default();
    let context = Context { scope: Scope::LinkRule, features: Features::all(), limits: &limits };
    let draft = DraftLinkPreview {
        pin,
        overlay: Draft {
            at: DraftAnchor { side: Some("above".into()), ..anchored("terminal.match") },
            card: Some(DraftCard {
                title: Some("ZEN-$1".into()),
                body: Some(DraftBody { text: None, markdown: Some("**$1**".into()) }),
                ..DraftCard::default()
            }),
            ..Draft::default()
        },
        load: pin.then_some(PreviewLoad { cache_ms: 250 }),
    };
    zeno_core::overlay::validate_link_preview(&draft, &context).unwrap()
}

#[test]
fn a_link_preview_survives_the_wire_and_validates_back_to_itself() {
    let limits = Limits::default();
    let context = Context { scope: Scope::LinkRule, features: Features::all(), limits: &limits };
    let preview = link_preview(true);
    let bytes = link_preview_to_wire(&preview).encode_to_vec();
    let received = OverlayLinkPreview::decode(bytes.as_slice()).unwrap();
    let back = zeno_core::overlay::validate_link_preview(&link_preview_draft(&received), &context);
    assert_eq!(back.unwrap(), preview);
}

#[test]
fn a_window_that_cannot_draw_a_preview_gets_the_line_and_never_a_pinned_rule() {
    let drawing = Features::all();
    let older = Features::NONE;
    let sent = link_rule_for(drawing, link_rule(), Some(&link_preview(true))).unwrap();
    assert!(sent.overlay_preview.unwrap().pin);
    let line = link_rule_for(older, link_rule(), Some(&link_preview(false))).unwrap();
    assert_eq!((line.overlay_preview, line.preview.as_deref()), (None, Some("ZEN-$1")));
    assert_eq!(link_rule_for(older, link_rule(), Some(&link_preview(true))), None);
    let plain = link_rule_for(older, link_rule(), None).unwrap();
    assert_eq!(plain, link_rule());
}

#[test]
fn every_notice_survives_the_wire() {
    for notice in notices() {
        let bytes = feedback_to_wire(&notice).encode_to_vec();
        let received = OverlayFeedback::decode(bytes.as_slice()).unwrap();
        assert_eq!(super::notice(&received), Some(notice));
    }
}

#[test]
fn feedback_this_build_cannot_read_is_none() {
    let unknown_signal = OverlayFeedback { signal: 99, ..OverlayFeedback::default() };
    assert_eq!(notice(&unknown_signal), None);
    let unknown_reason = OverlayFeedback {
        signal: OverlaySignal::Ended.into(),
        end_reason: 42,
        ..OverlayFeedback::default()
    };
    assert_eq!(notice(&unknown_reason), None);
    let no_subject = OverlayFeedback {
        signal: OverlaySignal::Applied.into(),
        effect: 1,
        ..OverlayFeedback::default()
    };
    assert_eq!(notice(&no_subject), None);
}

#[test]
fn the_wire_feature_enum_matches_the_cores_numbers_and_names() {
    for feature in Feature::ALL {
        let wire = OverlayFeature::try_from(feature.wire()).unwrap();
        assert_eq!(
            wire.as_str_name(),
            format!("OVERLAY_FEATURE_{}", feature.name().to_uppercase()),
            "{feature:?}"
        );
    }
    let numbered = (1..=64).take_while(|n| OverlayFeature::try_from(*n).is_ok()).count();
    assert_eq!(numbered, Feature::ALL.len(), "every wire feature has a core feature");
}

#[test]
fn every_rejection_code_has_its_own_wire_value() {
    let codes = [
        RejectionCode::Invalid,
        RejectionCode::WrongScope,
        RejectionCode::Busy,
        RejectionCode::Limit,
        RejectionCode::PeerTooOld,
        RejectionCode::Unsupported,
        RejectionCode::Stale,
    ];
    let mut values: Vec<_> = codes.map(|code| rejection_to_wire(code) as i32).to_vec();
    values.sort_unstable();
    values.dedup();
    assert_eq!(values.len(), codes.len());
    for code in codes {
        assert_eq!(
            rejection_to_wire(code).as_str_name(),
            format!("OVERLAY_REJECTION_{}", code.name().to_uppercase())
        );
    }
}
