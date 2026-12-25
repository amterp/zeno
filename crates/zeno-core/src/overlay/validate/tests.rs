use super::*;
use crate::overlay::{DraftBody, DraftButton, DraftChoice, DraftComposer, Feature, Phase, RUNTIME};

fn context(scope: Scope<'static>, features: Features) -> Context<'static> {
    static LIMITS: std::sync::LazyLock<Limits> = std::sync::LazyLock::new(Limits::default);
    Context { scope, features, limits: &LIMITS }
}

fn everything() -> Context<'static> {
    context(Scope::Workstation, Features::all())
}

fn at(role: &str) -> DraftAnchor {
    DraftAnchor { role: role.into(), ..DraftAnchor::default() }
}

fn on_pane(role: &str) -> DraftAnchor {
    DraftAnchor { daemon: Some("laptop".into()), pane: Some("p1".into()), ..at(role) }
}

fn text_card(text: &str) -> DraftCard {
    DraftCard {
        body: Some(DraftBody { text: Some(text.into()), markdown: None }),
        ..DraftCard::default()
    }
}

fn hud() -> Draft {
    Draft {
        at: DraftAnchor {
            position: Some("bottom_left".into()),
            inset_pt: Some(12.0),
            ..on_pane("pane")
        },
        card: Some(text_card("SSH · 34 ms")),
        ..Draft::default()
    }
}

fn question() -> Draft {
    Draft {
        window: Some("w1".into()),
        at: DraftAnchor {
            position: Some("top_right".into()),
            inset_pt: Some(16.0),
            ..at("window")
        },
        card: Some(DraftCard {
            title: Some("Cache policy".into()),
            body: Some(DraftBody {
                text: None,
                markdown: Some("Keep the **build cache**?".into()),
            }),
            choices: vec![
                DraftChoice { id: "keep".into(), label: "Keep".into(), recommended: true },
                DraftChoice { id: "clear".into(), label: "Clear".into(), recommended: false },
            ],
            composer: Some(DraftComposer {
                placeholder: Some("Add a note".into()),
                submit: Some("Apply".into()),
            }),
            ..DraftCard::default()
        }),
        ..Draft::default()
    }
}

fn guide_step() -> Draft {
    Draft {
        tab: Some("t1".into()),
        at: on_pane("pane.header"),
        emphasis: Some("ring".into()),
        observe: Some("pane.split_right".into()),
        card: Some(DraftCard {
            title: Some("1/7  Split your workspace".into()),
            shortcut: Some("core.split_right".into()),
            actions: vec![
                DraftButton { id: "pause".into(), label: "Pause".into() },
                DraftButton { id: "skip".into(), label: "Skip".into() },
            ],
            ..text_card("Choose Split Right to open a shell beside this pane.")
        }),
        ..Draft::default()
    }
}

fn rejected(draft: &Draft, context: &Context<'_>) -> Rejection {
    validate("k", draft, context).expect_err("the draft should be refused")
}

fn assert_invalid(draft: &Draft, says: &str) {
    let rejection = rejected(draft, &everything());
    assert_eq!(rejection.code, RejectionCode::Invalid, "{rejection}");
    assert!(rejection.reason.contains(says), "{rejection} should say {says:?}");
}

#[test]
fn the_proposals_examples_validate() {
    let blocked = Draft {
        at: DraftAnchor { side: Some("right".into()), ..on_pane("sidebar.row") },
        emphasis: Some("ring".into()),
        observe: Some("pane.selected".into()),
        card: Some(DraftCard {
            title: Some("Build needs input".into()),
            ..text_card("Select the row to read the question.")
        }),
        ..Draft::default()
    };
    let build = Draft {
        window: Some("w1".into()),
        at: DraftAnchor {
            position: Some("top_right".into()),
            inset_pt: Some(16.0),
            ..at("window")
        },
        card: Some(DraftCard {
            tone: Some("success".into()),
            body: Some(DraftBody { text: None, markdown: Some("**14 tests passed**".into()) }),
            ..DraftCard::default()
        }),
        ttl_ms: Some(3500),
        ..Draft::default()
    };
    for draft in [blocked, build, hud(), question(), guide_step()] {
        validate("k", &draft, &everything()).unwrap();
    }
}

#[test]
fn an_element_is_placed_beside_with_defaults_and_a_container_inside() {
    let mut positioned = hud();
    positioned.at.role = "pane.body".into();
    assert_invalid(&positioned, "not at.position");
    let mut sided = hud();
    sided.at.side = Some("left".into());
    assert_invalid(&sided, "not at.side");
    let mut draft = hud();
    draft.at = on_pane("pane.body");
    let spec = validate("k", &draft, &everything()).unwrap();
    assert_eq!(
        spec.anchor.placement,
        Placement::Beside { side: Side::Auto, gap_pt: DEFAULT_GAP_PT }
    );
    let spec = validate("k", &hud(), &everything()).unwrap();
    assert_eq!(
        spec.anchor.placement,
        Placement::Inside { position: Position::BottomLeft, inset_pt: 12.0 }
    );
}

#[test]
fn each_role_demands_its_own_identity() {
    let cases: [(Draft, &str); 9] = [
        (Draft { at: at("pane.header"), ..hud_with_side() }, "needs at.daemon and at.pane"),
        (Draft { at: at("tab"), ..hud_with_side() }, "needs at.tab"),
        (Draft { at: at("window.chrome"), ..hud_with_side() }, "needs window or tab"),
        (Draft { at: at("window.omni_bar"), ..hud_with_side() }, "needs window or tab"),
        (
            Draft { at: DraftAnchor { position: Some("center".into()), ..at("window") }, ..hud() },
            "needs window",
        ),
        (
            Draft { at: DraftAnchor { position: Some("center".into()), ..at("pane") }, ..hud() },
            "needs at.daemon and at.pane",
        ),
        (
            Draft {
                at: DraftAnchor { tab: Some("t1".into()), ..on_pane("tab") },
                ..hud_with_side()
            },
            "takes no at.daemon or at.pane",
        ),
        (
            Draft { at: DraftAnchor { pane: None, ..on_pane("sidebar.row") }, ..hud_with_side() },
            "go together",
        ),
        (
            Draft {
                at: DraftAnchor { handle: Some("h".into()), ..on_pane("pane.header") },
                ..hud_with_side()
            },
            "takes no at.handle",
        ),
    ];
    for (draft, says) in cases {
        assert_invalid(&draft, says);
    }
    let chrome = Draft { window: Some("w1".into()), at: at("window.chrome"), ..hud_with_side() };
    validate("k", &chrome, &everything()).unwrap();
}

fn on_message() -> Draft {
    Draft {
        window: Some("w1".into()),
        at: DraftAnchor {
            daemon: Some("laptop".into()),
            group: Some("review".into()),
            number: Some(4),
            ..at("message")
        },
        ..hud_with_side()
    }
}

#[test]
fn a_message_is_named_by_its_daemon_group_and_number_in_a_named_window() {
    let spec = validate("k", &on_message(), &everything()).unwrap();
    let named = MessageRef { daemon: "laptop".into(), group: "review".into(), number: 4 };
    assert_eq!(spec.anchor.target, Target::Message(named));
    assert_eq!(validate("k", &Draft::from(&spec), &everything()).unwrap(), spec);

    let with = |change: &dyn Fn(&mut Draft)| {
        let mut draft = on_message();
        change(&mut draft);
        draft
    };
    let incomplete = "needs at.daemon, at.group and at.number";
    assert_invalid(&with(&|d| d.window = None), "needs window or tab");
    assert_invalid(&with(&|d| d.at.daemon = None), incomplete);
    assert_invalid(&with(&|d| d.at.group = None), incomplete);
    assert_invalid(&with(&|d| d.at.number = None), incomplete);
    assert_invalid(&with(&|d| d.at.number = Some(0)), incomplete);
    assert_invalid(&with(&|d| d.at.pane = Some("p1".into())), "takes no at.pane");
    assert_invalid(&with(&|d| d.observe = Some("pane.selected".into())), "observe needs");
    let mut elsewhere = hud_with_side();
    elsewhere.at.group = Some("review".into());
    assert_invalid(&elsewhere, "takes no at.group or at.number");

    let remote = context(Scope::Remote { daemon: "laptop" }, Features::all());
    assert_eq!(rejected(&on_message(), &remote).code, RejectionCode::WrongScope);
    let older = Features::all().missing(Features::NONE.with(Feature::Message));
    assert_eq!(
        require_features(&spec, older).unwrap_err().code,
        RejectionCode::PeerTooOld,
        "a window from before the role is sent none of it"
    );
}

fn hud_with_side() -> Draft {
    Draft { at: on_pane("pane.header"), card: Some(text_card("hi")), ..Draft::default() }
}

#[test]
fn unknown_names_are_refused_naming_what_is_known() {
    assert_invalid(&Draft { at: at("toolbar"), ..hud() }, "\"toolbar\" is not one of pane.header");
    assert_invalid(
        &Draft { at: DraftAnchor { position: Some("middle".into()), ..on_pane("pane") }, ..hud() },
        "at.position \"middle\"",
    );
    assert_invalid(
        &Draft {
            at: DraftAnchor { side: Some("north".into()), ..on_pane("pane.header") },
            ..hud_with_side()
        },
        "at.side",
    );
    assert_invalid(&Draft { emphasis: Some("glow".into()), ..hud() }, "emphasis \"glow\"");
    assert_invalid(
        &Draft { observe: Some("pane.closed".into()), ..hud() },
        "observe \"pane.closed\"",
    );
    let mut critical = hud();
    critical.card.as_mut().unwrap().tone = Some("critical".into());
    assert_invalid(&critical, "card.tone \"critical\"");
    assert_invalid(&Draft { at: at(""), ..hud() }, "at.role is required");
}

#[test]
fn geometry_must_be_finite_and_bounded() {
    for (gap, ok) in [(0.0, true), (64.0, true), (64.5, false), (-1.0, false), (f64::NAN, false)] {
        let mut draft = hud_with_side();
        draft.at.gap_pt = Some(gap);
        assert_eq!(validate("k", &draft, &everything()).is_ok(), ok, "gap {gap}");
    }
    let mut draft = hud();
    draft.at.inset_pt = Some(f64::INFINITY);
    assert_invalid(&draft, "at.inset_pt is 0 to 256");
}

#[test]
fn a_card_body_is_exactly_one_of_text_and_markdown() {
    let mut both = hud();
    both.card.as_mut().unwrap().body =
        Some(DraftBody { text: Some("a".into()), markdown: Some("b".into()) });
    assert_invalid(&both, "exactly one of text and markdown");
    let mut neither = hud();
    neither.card.as_mut().unwrap().body = Some(DraftBody::default());
    assert_invalid(&neither, "exactly one of text and markdown");
    let mut empty = hud();
    empty.card = Some(DraftCard::default());
    assert_invalid(&empty, "a title or a body");
    let mut blank = hud();
    blank.card = Some(text_card("  \n "));
    assert_invalid(&blank, "nonblank");
    let mut escape = hud();
    escape.card = Some(text_card("red \u{1b}[31m"));
    assert_invalid(&escape, "no control characters");
    let mut lines = hud();
    lines.card = Some(text_card("line one\nline two\tindented"));
    validate("k", &lines, &everything()).unwrap();
}

#[test]
fn titles_labels_and_ids_are_single_bounded_lines() {
    let mut title = hud();
    title.card.as_mut().unwrap().title = Some("x".repeat(121));
    assert_invalid(&title, "card.title");
    let mut split = hud();
    split.card.as_mut().unwrap().title = Some("one\ntwo".into());
    assert_invalid(&split, "card.title");
    let mut label = guide_step();
    label.card.as_mut().unwrap().actions[0].label = "x".repeat(41);
    assert_invalid(&label, "card.actions[].label");
    let mut id = guide_step();
    id.card.as_mut().unwrap().actions[0].id = "has space".into();
    assert_invalid(&id, "card.actions[].id");
    let mut shortcut = guide_step();
    shortcut.card.as_mut().unwrap().shortcut = Some("split right".into());
    assert_invalid(&shortcut, "card.shortcut");
}

#[test]
fn actions_and_choices_are_bounded_distinct_and_recommend_at_most_one() {
    let mut five = guide_step();
    for id in ["x", "y", "z"] {
        five.card.as_mut().unwrap().actions.push(DraftButton { id: id.into(), label: id.into() });
    }
    assert_invalid(&five, "at most 4 actions");
    let mut twice = guide_step();
    twice.card.as_mut().unwrap().actions[1].id = "pause".into();
    assert_invalid(&twice, "repeats the id \"pause\"");
    let mut seven = question();
    let choice =
        |n: usize| DraftChoice { id: format!("c{n}"), label: format!("C{n}"), recommended: false };
    seven.card.as_mut().unwrap().choices = (0..7).map(choice).collect();
    assert_invalid(&seven, "at most 6 choices");
    let mut two = question();
    two.card.as_mut().unwrap().choices[1].recommended = true;
    assert_invalid(&two, "at most one choice is recommended");
    let mut six = question();
    six.card.as_mut().unwrap().choices = (0..6).map(choice).collect();
    validate("k", &six, &everything()).unwrap();
}

#[test]
fn a_composer_defaults_its_submit_label_and_never_expires() {
    let mut draft = question();
    draft.card.as_mut().unwrap().composer = Some(DraftComposer::default());
    let spec = validate("k", &draft, &everything()).unwrap();
    let composer = spec.card.unwrap().composer.unwrap();
    assert_eq!((composer.placeholder, composer.submit.as_str()), (None, "Send"));
    assert_invalid(&Draft { ttl_ms: Some(5000), ..question() }, "does not expire");
    let mut choices_only = question();
    choices_only.card.as_mut().unwrap().composer = None;
    assert_invalid(&Draft { ttl_ms: Some(5000), ..choices_only }, "does not expire");
}

#[test]
fn ttl_is_bounded() {
    assert_invalid(&Draft { ttl_ms: Some(0), ..hud() }, "ttl_ms is 1 to");
    assert_invalid(&Draft { ttl_ms: Some(MAX_TTL_MS + 1), ..hud() }, "ttl_ms is 1 to");
    validate("k", &Draft { ttl_ms: Some(MAX_TTL_MS), ..hud() }, &everything()).unwrap();
}

#[test]
fn emphasis_alone_is_enough_but_nothing_at_all_is_not() {
    let ring = Draft { emphasis: Some("ring".into()), card: None, ..hud_with_side() };
    validate("k", &ring, &everything()).unwrap();
    assert_invalid(&Draft { card: None, ..hud_with_side() }, "needs a ring or a spotlight");
    assert_invalid(
        &Draft { emphasis: Some("none".into()), card: None, ..hud_with_side() },
        "needs a ring or a spotlight",
    );
}

#[test]
fn observing_needs_a_subject_pane() {
    let window = Draft {
        window: Some("w1".into()),
        at: at("window.chrome"),
        observe: Some("omni_bar.opened".into()),
        ..hud_with_side()
    };
    assert_invalid(&window, "observe needs a subject pane");
    let subject = Draft { at: on_pane("window.chrome"), ..window };
    let spec = validate("k", &subject, &everything()).unwrap();
    assert_eq!(spec.anchor.target.subject().unwrap().pane, "p1");
}

#[test]
fn keys_are_short_plain_names() {
    for key in ["guide", "cache-policy", "tour:7", "a.b_c", "9"] {
        validate_key(key).unwrap();
    }
    for key in ["", "-lead", "has space", "ünï", &"k".repeat(65)] {
        assert_eq!(validate_key(key).unwrap_err().code, RejectionCode::Invalid, "{key:?}");
    }
}

#[test]
fn a_remote_publisher_names_only_its_own_panes() {
    let remote = context(Scope::Remote { daemon: "devenv" }, Features::all());
    let mut own = hud();
    own.at.daemon = Some("devenv".into());
    validate("k", &own, &remote).unwrap();
    for role in ["pane.header", "pane.body", "sidebar.row"] {
        let mut draft = hud_with_side();
        draft.at = DraftAnchor { daemon: Some("devenv".into()), ..on_pane(role) };
        validate("k", &draft, &remote).unwrap();
    }
    let theirs = rejected(&hud(), &remote);
    assert_eq!(theirs.code, RejectionCode::WrongScope, "{theirs}");
    let window = rejected(&question(), &remote);
    assert_eq!(window.code, RejectionCode::WrongScope);
    assert!(window.reason.contains("not window"), "{window}");
}

#[test]
fn only_a_workstation_link_rule_attaches_to_a_terminal_match() {
    let draft = Draft { at: at("terminal.match"), ..hud_with_side() };
    let workstation = rejected(&draft, &everything());
    assert_eq!(workstation.code, RejectionCode::WrongScope);
    let remote = rejected(&draft, &context(Scope::Remote { daemon: "devenv" }, Features::all()));
    assert_eq!(remote.code, RejectionCode::WrongScope);
    let rule = rejected(&hud(), &context(Scope::LinkRule, Features::all()));
    assert_eq!(rule.code, RejectionCode::WrongScope);
}

fn preview(title: &str, body: &str) -> DraftLinkPreview {
    DraftLinkPreview {
        pin: true,
        overlay: Draft {
            at: DraftAnchor {
                side: Some("above".into()),
                gap_pt: Some(6.0),
                ..at("terminal.match")
            },
            card: Some(DraftCard { title: Some(title.into()), ..text_card(body) }),
            ..Draft::default()
        },
        load: None,
    }
}

#[test]
fn a_loaded_card_is_literal_text_that_takes_no_answer() {
    let most = 100;
    let dollars = DraftCard { title: Some("${cost} $1".into()), ..text_card("$0") };
    assert_eq!(validate_loaded_card(&dollars, most).unwrap().title.as_deref(), Some("${cost} $1"));
    let mut asks = dollars.clone();
    asks.composer = Some(DraftComposer::default());
    assert_eq!(validate_loaded_card(&asks, most).unwrap_err().code, RejectionCode::Invalid);
    let long = text_card(&"x".repeat(most + 1));
    assert_eq!(validate_loaded_card(&long, most).unwrap_err().code, RejectionCode::Limit);
}

#[test]
fn a_link_preview_compiles_with_capture_templates_in_title_and_body_only() {
    let rule = context(Scope::LinkRule, Features::all());
    let compiled = validate_link_preview(&preview("ZEN-$1", "Ticket $1"), &rule).unwrap();
    assert!(compiled.pin);
    assert_eq!(compiled.overlay.anchor.target, Target::TerminalMatch { handle: None });
    let mut status = preview("ZEN-$1", "body");
    status.overlay.card.as_mut().unwrap().status = Some("$1".into());
    assert!(validate_link_preview(&status, &rule).unwrap_err().reason.contains("title and body"));
    let mut buttons = preview("t", "b");
    buttons.overlay.card.as_mut().unwrap().actions =
        vec![DraftButton { id: "open".into(), label: "Open".into() }];
    assert_eq!(validate_link_preview(&buttons, &rule).unwrap_err().code, RejectionCode::Invalid);
    let mut handle = preview("t", "b");
    handle.overlay.at.handle = Some("h1".into());
    assert!(validate_link_preview(&handle, &rule).unwrap_err().reason.contains("each hover"));
    let mut elsewhere = preview("t", "b");
    elsewhere.overlay.at = on_pane("pane.header");
    assert!(
        validate_link_preview(&elsewhere, &rule).unwrap_err().reason.contains("terminal.match")
    );
    let unserved =
        context(Scope::LinkRule, Features::NONE.with(Feature::Placement).missing(Features::all()));
    assert_eq!(
        validate_link_preview(&preview("t", "b"), &unserved).unwrap_err().code,
        RejectionCode::Unsupported
    );
}

#[test]
fn an_unsupported_control_rejects_the_whole_card_naming_every_gap() {
    let phase_one = context(Scope::Workstation, Features::through(Phase::Overlays));
    let refused = rejected(&question(), &phase_one);
    assert_eq!(refused.code, RejectionCode::Unsupported);
    assert_eq!(refused.reason, "this Zeno does not serve choices, composer");
    let observed =
        rejected(&guide_step(), &context(Scope::Workstation, Features::through(Phase::Replies)));
    assert_eq!(observed.reason, "this Zeno does not serve observe");
    validate("k", &hud(), &phase_one).unwrap();
}

#[test]
fn this_build_accepts_huds_questions_and_guide_steps() {
    for draft in [hud(), question(), guide_step()] {
        validate("k", &draft, &context(Scope::Workstation, RUNTIME)).unwrap();
    }
}

#[test]
fn each_control_requires_its_own_feature() {
    let spec = |draft: &Draft| validate("k", draft, &everything()).unwrap();
    let needs = |draft: &Draft| Features::required_by(&spec(draft)).names();
    assert_eq!(needs(&hud()), "placement, stacks");
    assert_eq!(needs(&hud_with_side()), "placement");
    assert_eq!(needs(&question()), "placement, stacks, markdown, choices, composer");
    assert_eq!(needs(&guide_step()), "placement, actions, emphasis, observe");
    assert_eq!(needs(&Draft { ttl_ms: Some(10), ..hud() }), "placement, stacks, expiry");
}

#[test]
fn a_hop_that_lacks_a_feature_is_refused_peer_too_old() {
    let spec = validate("k", &question(), &everything()).unwrap();
    let refused = require_features(&spec, Features::through(Phase::Overlays)).unwrap_err();
    assert_eq!(refused.code, RejectionCode::PeerTooOld);
    assert_eq!(refused.reason, "the receiving end does not serve choices, composer");
    require_features(&spec, Features::through(Phase::Replies)).unwrap();
    assert_eq!(
        require_features(&spec, Features::NONE).unwrap_err().code,
        RejectionCode::PeerTooOld
    );
}

#[test]
fn a_card_past_max_card_bytes_is_refused_as_a_limit() {
    let limits = Limits { max_card_bytes: 20, ..Limits::default() };
    let context = Context { scope: Scope::Workstation, features: Features::all(), limits: &limits };
    let mut draft = hud();
    draft.card = Some(text_card(&"é".repeat(10)));
    validate("k", &draft, &context).unwrap();
    draft.card = Some(text_card(&"é".repeat(11)));
    let refused = rejected(&draft, &context);
    assert_eq!(refused.code, RejectionCode::Limit);
    assert!(refused.reason.contains("22 bytes"), "{refused}");
}

#[test]
fn structure_is_judged_before_scope_and_scope_before_features() {
    let remote = context(Scope::Remote { daemon: "devenv" }, Features::NONE);
    let malformed = Draft { emphasis: Some("glow".into()), ..question() };
    assert_eq!(rejected(&malformed, &remote).code, RejectionCode::Invalid);
    assert_eq!(rejected(&question(), &remote).code, RejectionCode::WrongScope);
}

#[test]
fn a_spec_survives_its_draft_form_and_json() {
    for draft in [hud(), question(), guide_step(), hud_with_side()] {
        let spec = validate("k", &draft, &everything()).unwrap();
        let back = Draft::from(&spec);
        assert_eq!(validate("k", &back, &everything()).unwrap(), spec);
        let json = serde_json::to_string(&back).unwrap();
        let parsed: Draft = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, back);
    }
}

#[test]
fn a_default_composer_survives_its_draft_form() {
    let draft: Draft = serde_json::from_str(
        r#"{
            "window": "w1",
            "at": { "role": "window", "position": "center" },
            "card": { "title": "Why?", "composer": {} }
        }"#,
    )
    .unwrap();
    let spec = validate("k", &draft, &everything()).unwrap();
    let back = Draft::from(&spec);
    assert_eq!(back.card.as_ref().unwrap().composer.as_ref().unwrap().placeholder, None);
    assert_eq!(validate("k", &back, &everything()).unwrap(), spec);
}

#[test]
fn json_spells_fields_as_lua_does_and_refuses_unknown_ones() {
    let json = r#"{
        "window": "w1",
        "at": { "role": "window", "position": "top_right", "inset_pt": 16 },
        "card": { "body": { "markdown": "**14 tests passed**" }, "tone": "success" },
        "ttl_ms": 3500
    }"#;
    let draft: Draft = serde_json::from_str(json).unwrap();
    validate("build", &draft, &everything()).unwrap();
    let typo = r#"{ "at": { "role": "window", "positon": "center" } }"#;
    assert!(serde_json::from_str::<Draft>(typo).is_err());
}

#[test]
fn limits_default_to_the_proposal_and_parse_from_toml() {
    let limits: Limits = toml::from_str("max_card_bytes = 2048\nallow_spotlight = false").unwrap();
    assert_eq!(
        limits,
        Limits { max_card_bytes: 2048, allow_spotlight: false, ..Limits::default() }
    );
    assert_eq!(Limits::default().max_overlays_per_publisher, 8);
    assert!(toml::from_str::<Limits>("max_cards = 1").is_err());
}
