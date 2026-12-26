//! Ported from herdr v0.8.0 `src/detect/manifest/tests.rs` (Apache-2.0): the evaluator,
//! validation and region tests, rewritten onto `Manifest::parse` where herdr went through its
//! override directory. The tests of herdr's loader live with `Manifests`, and those of its
//! bundled manifests in `corpus/conformance/agent-detection.json`.

use super::region::Region;
use super::*;

fn rules_manifest(rules: &str) -> String {
    format!("id = \"codex\"\n\n{rules}\n")
}

fn screen(text: &str) -> Input<'_> {
    Input { screen: text, ..Input::default() }
}

#[test]
fn image_paste_needs_engine_eighteen_and_defaults_off() {
    let source = "id = 'claude'\nmin_engine_version = 18\n[session]\nimage_paste = true\n[[rules]]\nid = 'idle'\nstate = 'idle'\ncontains = ['ready']\n";
    assert!(Manifest::parse(source).unwrap().image_paste());
    assert!(Manifest::parse(&source.replace("18", "17")).unwrap_err().contains("image_paste"));
    assert!(!Manifest::parse(&source.replace("image_paste = true", "")).unwrap().image_paste());
}

#[test]
fn deferring_idle_reports_requires_engine_nineteen() {
    let source = "id = 'codex'\nmin_engine_version = 19\ndefer_idle_while_working = true\n[[rules]]\nid = 'idle'\nstate = 'idle'\ncontains = ['ready']\n";
    assert!(Manifest::parse(source).is_ok());
    let error = Manifest::parse(&source.replace("19", "18")).unwrap_err();
    assert!(error.contains("min_engine_version 19"), "{error}");
}

fn region(content: &str, spec: &str) -> String {
    let definitions = Definitions::default();
    let region = Region::parse(spec, &definitions).expect("a valid region");
    Screen::new(screen(content), &definitions).slice(region, true).to_string()
}

#[test]
fn rule_semantics_apply_gates_priority_and_line_regex() {
    let manifest = Manifest::parse(&rules_manifest(
        r#"
[[rules]]
id = "low_contains"
state = "idle"
priority = 1
contains = ["match"]

[[rules]]
id = "high_nested_gates"
state = "working"
priority = 10
contains = ["match"]
all = [
  { any = [{ regex = ["w[io]n"] }, { contains = ["fallback"] }] },
]
not = [
  { contains = ["blocked"] },
]

[[rules]]
id = "line_regex"
state = "blocked"
priority = 20
line_regex = ["^exact line$"]
"#,
    ))
    .unwrap();

    let high = manifest.evaluate(screen("match win"));
    assert_eq!(high.state, State::Working);
    assert_eq!(high.rule.as_deref(), Some("high_nested_gates"));

    let not_gate = manifest.evaluate(screen("match win blocked"));
    assert_eq!(not_gate.state, State::Idle);
    assert_eq!(not_gate.rule.as_deref(), Some("low_contains"));

    let line = manifest.evaluate(screen("before\nexact line\nafter"));
    assert_eq!(line.state, State::Blocked);
    assert_eq!(line.rule.as_deref(), Some("line_regex"));
}

#[test]
fn contains_is_case_folded_and_regex_is_not() {
    let manifest = Manifest::parse(&rules_manifest(
        r#"
[[rules]]
id = "folded"
state = "working"
contains = ["Esc To Interrupt"]

[[rules]]
id = "exact"
state = "blocked"
priority = 5
regex = ["Allow"]
"#,
    ))
    .unwrap();

    assert_eq!(manifest.evaluate(screen("ESC TO INTERRUPT")).rule.as_deref(), Some("folded"));
    assert_eq!(manifest.evaluate(screen("allow")).rule, None);
    assert_eq!(manifest.evaluate(screen("Allow")).rule.as_deref(), Some("exact"));
}

#[test]
fn the_first_of_two_equal_priority_rules_wins() {
    let manifest = Manifest::parse(&rules_manifest(
        r#"
[[rules]]
id = "first"
state = "working"
priority = 7
contains = ["x"]

[[rules]]
id = "second"
state = "blocked"
priority = 7
contains = ["x"]
"#,
    ))
    .unwrap();

    assert_eq!(manifest.evaluate(screen("x")).rule.as_deref(), Some("first"));
}

#[test]
fn a_known_agent_matching_nothing_is_idle_without_visible_evidence() {
    let manifest = Manifest::parse(&rules_manifest(
        "[[rules]]\nid = \"w\"\nstate = \"working\"\ncontains = [\"busy\"]\n",
    ))
    .unwrap();

    let detection = manifest.evaluate(screen("ordinary prompt text"));
    assert_eq!(detection, Detection::fallback(State::Idle));
}

#[test]
fn a_rule_with_no_state_means_unknown_and_visible_flags_need_their_own_state() {
    let manifest = Manifest::parse(&rules_manifest(
        "[[rules]]\nid = \"odd\"\nvisible_working = true\ncontains = [\"x\"]\n",
    ))
    .unwrap();

    let detection = manifest.evaluate(screen("x"));
    assert_eq!(detection.state, State::Unknown);
    assert!(!detection.visible);
}

#[test]
fn osc_regions_read_the_title_and_progress_rather_than_the_screen() {
    let manifest = Manifest::parse(&rules_manifest(
        r#"
[[rules]]
id = "title"
state = "working"
priority = 2
region = "osc_title"
regex = ['^\x{2800}']

[[rules]]
id = "progress"
state = "idle"
priority = 1
region = "osc_progress"
regex = ['^4;0;0$']
"#,
    ))
    .unwrap();

    let input = |title, progress| Input { screen: "⠋ 4;0;0", title, progress };
    assert_eq!(manifest.evaluate(input("⠀ task", "")).rule.as_deref(), Some("title"));
    assert_eq!(manifest.evaluate(input("", "4;0;0")).rule.as_deref(), Some("progress"));
    assert_eq!(manifest.evaluate(input("", "")).rule, None);
}

#[test]
fn manifest_validation_rejects_unknown_fields_empty_rules_invalid_regions_and_regexes() {
    for (why, rules) in [
        (
            "a misspelt matcher",
            "[[rules]]\nid = \"typo\"\nstate = \"working\"\ncontain = [\"Working\"]",
        ),
        ("a rule with no matcher", "[[rules]]\nid = \"empty\"\nstate = \"working\""),
        (
            "a misspelt region",
            "[[rules]]\nid = \"bad_region\"\nstate = \"working\"\n\
             region = \"after_last_promt_marker\"\ncontains = [\"Working\"]",
        ),
        ("a bad regex", "[[rules]]\nid = \"bad_regex\"\nstate = \"working\"\nregex = [\"[\"]"),
        (
            "a bad nested regex",
            "[[rules]]\nid = \"bad_nested_regex\"\nstate = \"working\"\n\
             any = [{ line_regex = [\"[\"] }]",
        ),
    ] {
        assert!(Manifest::parse(&rules_manifest(rules)).is_err(), "accepted {why}");
    }
    assert!(Manifest::parse("id = \"codex\"\n").is_err(), "accepted a manifest with no rules");
    assert!(
        Manifest::parse(
            "id = \"codex\"\nexecutables = [\"x\"]\n[[rules]]\nid = \"r\"\ncontains = [\"x\"]\n"
        )
        .is_err(),
        "accepted an unknown top-level key"
    );
}

#[test]
fn manifest_validation_keeps_skip_rules_neutral() {
    assert!(
        Manifest::parse(&rules_manifest(
            "[[rules]]\nid = \"bad_skip_state\"\nstate = \"idle\"\n\
             skip_state_update = true\ncontains = [\"menu\"]"
        ))
        .is_err()
    );
    assert!(
        Manifest::parse(&rules_manifest(
            "[[rules]]\nid = \"bad_skip_visible\"\nstate = \"unknown\"\n\
             skip_state_update = true\nvisible_blocker = true\ncontains = [\"menu\"]"
        ))
        .is_err()
    );
}

/// `shows` says what hides the prompt, so it is taken only on a rule whose screen does, and
/// only from a manifest that asks for the engine that reads it; and the rule that decides is
/// what it is looked up by.
#[test]
fn a_rule_says_what_it_shows_over_the_prompt_only_where_it_covers_it() {
    let with = |engine: u32, rule: &str| {
        Manifest::parse(&format!("id = \"x\"\nmin_engine_version = {engine}\n\n{rule}\n"))
    };
    let menu = "[[rules]]\nid = \"menu\"\nstate = \"unknown\"\nskip_state_update = true\n\
                contains = [\"menu\"]\nshows = \"a menu\"";
    let manifest = with(15, menu).expect("a menu may say what it shows");
    assert_eq!(manifest.shows("menu"), Some("a menu"));
    assert_eq!(manifest.shows("another"), None);
    assert!(with(14, menu).is_err(), "engine 14");

    let dialog = "[[rules]]\nid = \"dialog\"\nstate = \"blocked\"\ncontains = [\"ask\"]\n\
                  shows = \"a dialog\"";
    assert!(with(15, dialog).is_ok());
    let idle = "[[rules]]\nid = \"idle\"\nstate = \"idle\"\ncontains = [\"ready\"]\n\
                shows = \"a prompt\"";
    assert!(with(15, idle).is_err(), "a screen that does not hide the prompt");
    let blank = "[[rules]]\nid = \"menu\"\nstate = \"unknown\"\nskip_state_update = true\n\
                 contains = [\"menu\"]\nshows = \" \"";
    assert!(with(15, blank).is_err(), "an empty shows");
}

/// `waiting` says what an agent at its prompt waits on, so it is taken only on a rule about
/// idle that decides nothing, and only from a manifest that asks for the engine that reads it.
#[test]
fn a_rule_says_what_an_idle_agent_waits_on_only_where_it_reads_idle() {
    let with = |engine: u32, rule: &str| {
        Manifest::parse(&format!("id = \"x\"\nmin_engine_version = {engine}\n\n{rule}\n"))
    };
    let shells = "[[rules]]\nid = \"shells\"\nstate = \"idle\"\ncontains = [\"still running\"]\n\
                  waiting = \"its background shells\"";
    assert!(with(16, shells).is_ok(), "an idle rule may say what it waits on");
    assert!(with(15, shells).is_err(), "engine 15");
    let deciding = "[[rules]]\nid = \"shells\"\nstate = \"idle\"\nvisible_idle = true\n\
                    contains = [\"still running\"]\nwaiting = \"its background shells\"";
    assert!(with(16, deciding).is_err(), "a rule saying what is waited on decides nothing");

    let busy = "[[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"busy\"]\n\
                waiting = \"its build\"";
    assert!(with(16, busy).is_err(), "an agent at work waits on nothing");
    let blank = "[[rules]]\nid = \"shells\"\nstate = \"idle\"\ncontains = [\"running\"]\n\
                 waiting = \" \"";
    assert!(with(16, blank).is_err(), "an empty waiting");
}

#[test]
fn manifest_validation_rejects_excessive_rule_count() {
    let rule = |index| format!("[[rules]]\nid = \"rule_{index}\"\ncontains = [\"ready\"]\n");
    let rules = (0..129).map(rule).collect::<Vec<_>>().join("\n");
    assert!(Manifest::parse(&rules_manifest(&rules)).is_err());
}

#[test]
fn manifest_validation_rejects_excessive_gate_depth() {
    let manifest = r#"
id = "codex"

[[rules]]
id = "deep"
state = "idle"
contains = ["ready"]
all = [
  { contains = ["1"], all = [
    { contains = ["2"], all = [
      { contains = ["3"], all = [
        { contains = ["4"], all = [
          { contains = ["5"], all = [
            { contains = ["6"], all = [
              { contains = ["7"], all = [
                { contains = ["8"], all = [
                  { contains = ["9"] },
                ] },
              ] },
            ] },
          ] },
        ] },
      ] },
    ] },
  ] },
]
"#;
    assert!(Manifest::parse(manifest).is_err());
}

#[test]
fn manifest_validation_rejects_excessive_matchers() {
    let matchers = (0..33).map(|index| format!("\"m{index}\"")).collect::<Vec<_>>().join(", ");
    let rules = format!("[[rules]]\nid = \"many\"\nstate = \"idle\"\ncontains = [{matchers}]");
    assert!(Manifest::parse(&rules_manifest(&rules)).is_err());
}

#[test]
fn bottom_non_empty_lines_uses_bottom_occurrence_for_repeated_text() {
    let content = "marker\nold\n\nmiddle\nmarker\nnew\n";
    assert_eq!(region(content, "bottom_non_empty_lines(2)"), "marker\nnew\n");
}

#[test]
fn top_non_empty_lines_uses_top_occurrence_for_repeated_text() {
    let content = "\nmarker\nold\n\nmiddle\nmarker\nnew\n";
    assert_eq!(region(content, "top_non_empty_lines(2)"), "\nmarker\nold\n");
}

#[test]
fn top_non_empty_lines_requires_a_canonical_positive_bounded_count() {
    let name = "top_non_empty_lines";
    let definitions = Definitions::default();
    assert!(Region::parse(&format!("{name}(1)"), &definitions).is_some());
    assert!(Region::parse(&format!("{name}({})", u16::MAX), &definitions).is_some());
    for count in ["0", "01", "+1", "65536", "999999999999999999999999"] {
        assert!(
            Region::parse(&format!("{name}({count})"), &definitions).is_none(),
            "accepted {count}"
        );
    }
}

const CUSTOM_COMPOSER: &str = r#"
id = "custom-harness"
min_engine_version = 21

[[rows]]
id = "marker"
regex = '^→ '
reject_after = '^approval$'

[[rows]]
id = "footer"
regex = '^status:'
take = "first"
start = { row = "marker", offset = 1 }

[regions.composer]
start = { row = "marker" }
end = { row = "footer", if_missing = "bottom" }

[[rules]]
id = "active_composer"
state = "idle"
region = "composer"
line_regex = ['^→ ']
prompt = '^→ '
"#;

#[test]
fn a_custom_region_reads_drawn_rows_and_uses_them_for_typed_text() {
    let manifest = Manifest::parse(CUSTOM_COMPOSER).unwrap();
    let drawn = "→ old prompt\nanswer\n→ suggestion\nstatus: ready\n";
    let typed = "  old prompt\n      \n            \nstatus: ready\n";
    assert_eq!(manifest.evaluate(screen(drawn)).rule.as_deref(), Some("active_composer"));
    assert_eq!(manifest.prompt(screen(drawn), typed), Some(Prompt::Empty));

    let drawn = "→ draft\n\n  another line\nstatus: ready\n";
    assert_eq!(
        manifest.prompt(screen(drawn), drawn),
        Some(Prompt::Holds("draft another line".into()))
    );
    let drawn = "→ old prompt\napproval\n";
    assert_eq!(manifest.evaluate(screen(drawn)).rule, None);
    assert_eq!(manifest.prompt(screen(drawn), drawn), None);
    assert_eq!(manifest.prompt(screen("→ draft"), "→ draft"), Some(Prompt::Holds("draft".into())));
}

#[test]
fn a_custom_region_rejects_invalid_selectors_and_requires_engine_twenty_one() {
    for (from, to, expected) in [
        ("min_engine_version = 21", "min_engine_version = 20", "21"),
        ("row = \"marker\"", "row = \"missing\"", "undefined row missing"),
        ("row = \"marker\"", "row = \"footer\"", "undefined row footer"),
        ("offset = 1", "offset = 33", "row offset"),
        ("take = \"first\"", "take = \"run_start\"\nnth = 2", "nth with run_start"),
        ("regex = '^→ '", "regex = '['", "invalid regex"),
        ("regions.composer", "regions.current_prompt", "built-in region name"),
        ("region = \"composer\"", "region = \"missing\"", "invalid region: missing"),
    ] {
        let error = Manifest::parse(&CUSTOM_COMPOSER.replace(from, to)).unwrap_err();
        assert!(error.contains(expected), "{from} -> {to}: {error}");
    }
}

#[test]
fn migrated_regions_slice_recorded_screens_like_legacy_regions() {
    type RegionPairs<'a> = &'a [(&'a str, &'a str)];
    let manifests: &[(&str, &str, RegionPairs<'_>)] = &[
        (
            "claude",
            include_str!("../../../../extras/harnesses/claude/manifest.toml"),
            &[
                ("composer", "prompt_box_body"),
                ("above_composer", "above_prompt_box"),
                ("after_composer_border", "after_last_horizontal_rule"),
            ],
        ),
        (
            "codex",
            include_str!("../../../../extras/harnesses/codex/manifest.toml"),
            &[
                ("composer", "current_prompt"),
                ("after_last_composer_marker", "after_last_prompt_marker"),
                ("before_composer", "before_current_prompt_marker"),
                ("screen_without_composer", "whole_recent_without_current_prompt_marker"),
            ],
        ),
        (
            "opencode",
            include_str!("../../../../extras/harnesses/opencode/manifest.toml"),
            &[("composer", "bar_prompt")],
        ),
    ];
    let corpus = conformance::Conformance::load("agent-prompt.json");
    for (agent, text, names) in manifests {
        let manifest = Manifest::parse(text).unwrap();
        let mut compared = 0;
        for case in &corpus.cases {
            if case.given["agent"].as_str() != Some(*agent) {
                continue;
            }
            let drawn = case.given["screen"].as_str().expect("recorded screen");
            // The legacy regions accept indented rules but miss a clipped title over the box.
            let has_indented_rule = drawn
                .lines()
                .any(|line| line.starts_with(' ') && line.trim_start().starts_with("───"));
            let has_clipped_title = drawn.lines().zip(drawn.lines().skip(1)).any(|(row, next)| {
                next.starts_with(['❯', '!'])
                    && !row.starts_with("───")
                    && row.trim_start_matches('─').strip_prefix(' ').is_some_and(|title| {
                        !title.starts_with(char::is_whitespace) && title.ends_with(" ─")
                    })
            });
            // The manifest recognizes a gap between the Codex shortcuts hint and a warning.
            let mut footer = drawn.lines().rev().map(str::trim).skip_while(|row| row.is_empty());
            let has_warning_after_hint = footer
                .next()
                .is_some_and(|row| row.starts_with('⚠') && row.ends_with("f2 to view"))
                && footer.next() == Some("")
                && footer.find(|row| !row.is_empty()).is_some_and(|row| {
                    matches!(
                        row,
                        "← for agents" | "← for agents · ? for shortcuts" | "? for shortcuts"
                    )
                });
            // The legacy region finds a status line's meter only after a |.
            let has_meter_without_divider =
                drawn.lines().any(|row| row.contains("░░░") && !row.contains('|'));
            let mut screen = Screen::new(screen(drawn), &manifest.regions);
            for (defined, legacy) in *names {
                if (*agent == "claude"
                    && (has_indented_rule || has_clipped_title)
                    && *defined != "after_composer_border")
                    || (*agent == "codex"
                        && *defined == "composer"
                        && (has_warning_after_hint || has_meter_without_divider))
                {
                    continue;
                }
                let defined_region = Region::parse(defined, &manifest.regions).unwrap();
                let legacy_region = Region::parse(legacy, &manifest.regions).unwrap();
                assert_eq!(
                    screen.slice(defined_region, true),
                    screen.slice(legacy_region, true),
                    "{agent}: {defined} differs from {legacy} in {}",
                    case.name
                );
            }
            compared += 1;
        }
        assert!(compared > 0, "no recorded prompt cases for {agent}");
    }
}

#[test]
fn top_non_empty_lines_requires_engine_three_when_declared() {
    let manifest = r#"
id = "grok"
version = "1"
min_engine_version = 2

[[rules]]
id = "background"
state = "working"
region = " top_non_empty_lines(1) "
contains = ["active"]
"#;
    assert!(Manifest::parse(manifest).is_err());
}

#[test]
fn prompt_box_regions_split_at_the_second_rule_from_the_bottom() {
    let content = "history\n──────\n❯ typing\n──── label\nfooter\n";
    assert_eq!(region(content, "prompt_box_body"), "❯ typing\n");
    assert_eq!(region(content, "above_prompt_box"), "history\n");
    assert_eq!(region(content, "last_non_empty_above_prompt_box"), "history");
    assert_eq!(region(content, "after_last_horizontal_rule"), "footer\n");
    assert_eq!(region("no box here\n", "prompt_box_body"), "");
}

#[test]
fn codex_prompt_regions_ignore_a_prompt_a_block_has_started_after() {
    let current = "• ran tests\nok\n› write docs\n";
    assert_eq!(region(current, "before_current_prompt_marker"), "• ran tests\nok\n");
    assert_eq!(region(current, "current_prompt_block_marker"), "• ran tests");
    assert_eq!(region(current, "after_current_prompt_block_marker"), current);
    assert_eq!(region(current, "whole_recent_without_current_prompt_marker"), "");

    let stale = "› old prompt\n• working on it\n";
    assert_eq!(region(stale, "before_current_prompt_marker"), stale);
    assert_eq!(region(stale, "after_last_prompt_marker"), "• working on it\n");
    assert_eq!(region(stale, "whole_recent_without_current_prompt_marker"), stale);
}

#[test]
fn current_prompt_is_codexs_composer_down_to_the_blank_line_above_its_footer() {
    let screen = "› fix the bug\n\n• done\n\n› half\n  typed\n\n  gpt-5 · /work\n";
    assert_eq!(region(screen, "current_prompt"), "› half\n  typed\n");
    assert_eq!(region("› just this\n", "current_prompt"), "› just this\n");
    assert_eq!(region("› old prompt\n• working on it\n", "current_prompt"), "");
    let paragraphs = "› \n\n  second paragraph\n\n  gpt-5 · /work\n";
    assert_eq!(region(paragraphs, "current_prompt"), "› \n\n  second paragraph\n");
}

#[test]
fn bar_prompt_is_the_box_above_its_foot_without_its_last_line() {
    let screen = "  ┃\n  ┃  an old request\n  ┃\n\n  answer\n\n  ┃\n  ┃  half typed\n  ┃\n  \
                  ┃  Build · Model\n  ╹▀▀▀\n  footer\n";
    assert_eq!(region(screen, "bar_prompt"), "  ┃\n  ┃  half typed\n  ┃\n");
    assert_eq!(region("  ┃\n  ┃  an old request\n  ┃\n", "bar_prompt"), "", "no foot");
    assert_eq!(
        region("  ┃  Build · Model\n  ╹▀▀▀\n", "bar_prompt"),
        "",
        "nothing above the last line"
    );
}

/// OpenCode's prompt box, read as `opencode.toml` reads it.
fn bar_box(lines: &[&str]) -> String {
    let mut text = "  ┃\n".to_string();
    for line in lines {
        text.push_str("  ┃  ");
        text.push_str(line);
        text.push('\n');
    }
    text + "  ┃\n  ┃  Build · Model\n  ╹▀▀▀\n"
}

#[test]
fn a_prompt_margin_is_cut_from_every_line_and_a_placeholder_reads_empty() {
    let manifest = Manifest::parse(
        r#"
id = "agent"
min_engine_version = 9

[[rules]]
id = "box"
state = "idle"
region = "bar_prompt"
line_regex = ['^\s*┃']
prompt = '^\s*┃'
prompt_margin = '^\s*┃'
prompt_placeholder = '^Ask anything… ".*"$'
"#,
    )
    .unwrap();
    let read = |text: &str| manifest.prompt(screen(text), text);
    assert_eq!(
        read(&bar_box(&["first line", "second line"])),
        Some(Prompt::Holds("first line second line".into()))
    );
    assert_eq!(read(&bar_box(&["Ask anything… \"Fix broken tests\""])), Some(Prompt::Empty));
    assert_eq!(read(&bar_box(&[])), Some(Prompt::Empty));
}

#[test]
fn bar_prompt_and_its_keys_need_engine_nine() {
    let reading = |engine: u32| with_prompt(engine, "idle", "bar_prompt");
    assert!(Manifest::parse(&reading(9)).is_ok());
    assert!(Manifest::parse(&reading(8)).is_err(), "as a rule's region");
    for key in ["prompt_margin = '^ '", "prompt_placeholder = '^x$'"] {
        let with = |engine: u32| {
            with_prompt(engine, "idle", "whole_recent")
                .replace("prompt = '^> ?'", &format!("prompt = '^> ?'\n{key}"))
        };
        assert!(Manifest::parse(&with(9)).is_ok(), "{key}");
        assert!(Manifest::parse(&with(8)).is_err(), "{key} below engine 9");
    }
    let without_prompt =
        with_prompt(9, "idle", "whole_recent").replace("prompt = '^> ?'", "prompt_margin = '^ '");
    assert!(Manifest::parse(&without_prompt).is_err(), "a margin without a prompt");
}

#[test]
fn only_a_working_rule_with_a_prompt_reads_the_prompt_at_work() {
    let at_work = Manifest::parse(&with_prompt(6, "working", "whole_recent")).unwrap();
    let idle = Manifest::parse(&with_prompt(6, "idle", "whole_recent")).unwrap();
    assert!(at_work.reads_prompt_at_work());
    assert!(!idle.reads_prompt_at_work());
    assert!(idle.reads_prompt());
}

#[test]
fn current_prompt_needs_engine_seven() {
    let reading = |engine: u32| with_prompt(engine, "idle", "current_prompt");
    assert!(Manifest::parse(&reading(7)).is_ok());
    assert!(Manifest::parse(&reading(6)).is_err(), "as a rule's region");
    let read_in = with_prompt(6, "idle", "whole_recent")
        .replace("prompt = '^> ?'", "prompt = '^> ?'\nprompt_region = \"current_prompt\"");
    assert!(Manifest::parse(&read_in).is_err(), "as where a prompt is read");
}

#[test]
fn a_session_table_says_how_to_rename_the_session_and_needs_engine_eight() {
    let with = |engine: u32, rename: &str| {
        format!("{}\n[session]\nrename = {rename}\n", with_prompt(engine, "idle", "whole_recent"))
    };
    let manifest = Manifest::parse(&with(8, "'/rename {name}'")).unwrap();
    assert_eq!(manifest.session_rename("🤖 A").as_deref(), Some("/rename 🤖 A"));
    assert!(Manifest::parse(&with(7, "'/rename {name}'")).is_err(), "below engine 8");
    assert!(Manifest::parse(&with(8, "'/rename'")).is_err(), "without the name's place");
    assert!(Manifest::parse(&with(8, "\"/rename {name}\\n\"")).is_err(), "with a newline");
    let without = Manifest::parse(&with_prompt(8, "idle", "whole_recent")).unwrap();
    assert_eq!(without.session_rename("A"), None);
}

#[test]
fn own_processes_are_program_names_and_need_engine_thirteen() {
    let with = |engine: u32, own_processes: &str| {
        format!("own_processes = {own_processes}\n{}", with_prompt(engine, "idle", "whole_recent"))
    };
    let manifest = Manifest::parse(&with(13, r#"["codex-linux-sandbox"]"#)).unwrap();
    assert_eq!(manifest.own_processes(), ["codex-linux-sandbox"]);
    assert!(Manifest::parse(&with(12, r#"["codex-linux-sandbox"]"#)).is_err(), "below engine 13");
    assert!(Manifest::parse(&with(13, r#"["/usr/bin/codex"]"#)).is_err(), "a path");
    assert!(Manifest::parse(&with(13, r#"["codex sandbox"]"#)).is_err(), "two words");
    assert!(Manifest::parse(&with(13, r#"[""]"#)).is_err(), "empty");
    assert!(
        Manifest::parse(&with_prompt(12, "idle", "whole_recent"))
            .unwrap()
            .own_processes()
            .is_empty()
    );
    let old =
        format!("helpers = [\"codex-linux-sandbox\"]\n{}", with_prompt(13, "idle", "whole_recent"));
    let error = Manifest::parse(&old).unwrap_err();
    assert!(error.contains("own_processes"), "{error}");
}

#[test]
fn own_arguments_are_single_words_and_need_engine_twenty_six() {
    let with = |engine: u32, own_arguments: &str| {
        format!("own_arguments = {own_arguments}\n{}", with_prompt(engine, "idle", "whole_recent"))
    };
    let manifest = Manifest::parse(&with(26, r#"["--computer-use-helper"]"#)).unwrap();
    assert_eq!(manifest.own_arguments(), ["--computer-use-helper"]);
    let error = Manifest::parse(&with(25, r#"["--computer-use-helper"]"#)).unwrap_err();
    assert!(error.contains("own_arguments needs min_engine_version 26"), "{error}");
    assert!(Manifest::parse(&with(26, r#"["--helper now"]"#)).is_err(), "two words");
    assert!(Manifest::parse(&with(26, r#"[""]"#)).is_err(), "empty");
}

/// A resume recorded from a helper's command line is the agent's once the helper's argument is
/// out of it, wherever the resume's own words put the arguments.
#[test]
fn a_resume_loses_the_argument_that_started_a_helper() {
    let manifest = Manifest::parse(&format!(
        "own_arguments = [\"serve-ui\", \"--helper\"]\n{}\n[session]\n\
         resume = [\"tool\", \"resume\", \"{{args}}\", \"{{session}}\"]\n",
        with_prompt(26, "idle", "whole_recent")
    ))
    .unwrap();
    let without = |command: &str, session: &str| {
        let words: Vec<String> = command.split(' ').map(str::to_string).collect();
        manifest
            .resume_without_own_argument(session, &words, manifest.own_arguments())
            .map(|(words, _)| words.join(" "))
    };
    assert_eq!(without("tool resume serve-ui s-1", "s-1").as_deref(), Some("tool resume s-1"));
    assert_eq!(
        without("/opt/tool resume --helper -m x s-1", "s-1").as_deref(),
        Some("/opt/tool resume -m x s-1")
    );
    assert_eq!(without("tool resume --profile serve-ui s-1", "s-1"), None, "a flag's value");
    assert_eq!(without("tool resume serve-ui", "serve-ui"), None, "the session itself");
    assert_eq!(
        without("wrapper --helper --resume s-1", "s-1").as_deref(),
        Some("wrapper --resume s-1")
    );
    assert_eq!(without("wrapper serve-ui --resume s-1", "s-1"), None, "the wrapper's own word");
}

#[test]
fn a_server_is_one_subcommand_with_a_remedy_and_needs_engine_fourteen() {
    let with = |engine: u32, subcommand: &str, remedy: &str| {
        format!(
            "{}\n[server]\nsubcommand = {subcommand:?}\nremedy = {remedy:?}\n",
            with_prompt(engine, "idle", "whole_recent")
        )
    };
    let manifest = Manifest::parse(&with(14, "app-server", "turn it off")).unwrap();
    let server = manifest.server().unwrap();
    assert_eq!((server.subcommand.as_str(), server.remedy.as_str()), ("app-server", "turn it off"));
    assert!(Manifest::parse(&with(13, "app-server", "turn it off")).is_err(), "below engine 14");
    assert!(Manifest::parse(&with(14, "app server", "turn it off")).is_err(), "two words");
    assert!(Manifest::parse(&with(14, "", "turn it off")).is_err(), "empty");
    assert!(Manifest::parse(&with(14, "app-server", " ")).is_err(), "a remedy saying nothing");
    assert!(Manifest::parse(&with_prompt(13, "idle", "whole_recent")).unwrap().server().is_none());
}

#[test]
fn session_wake_is_refused_naming_adapter_wake_socket() {
    let text = format!(
        "{}\n[session]\nwake = [\"codex\", \"queue\", \"{{session}}\", \"{{message}}\"]\n",
        with_prompt(10, "idle", "whole_recent")
    );
    let error = Manifest::parse(&text).unwrap_err();
    assert!(error.contains("[wake_socket]") && error.contains("adapter.toml"), "{error}");
}

#[test]
fn a_session_compact_takes_a_focus_only_where_it_says_and_needs_engine_eleven() {
    let with = |engine: u32, compact: &str| {
        format!("{}\n[session]\ncompact = {compact}\n", with_prompt(engine, "idle", "whole_recent"))
    };
    let focused = Manifest::parse(&with(11, "'/compact {focus}'")).unwrap();
    assert_eq!(
        focused.session_compact(Some(" keep the parser notes ")),
        Some(Ok("/compact keep the parser notes".to_string()))
    );
    assert_eq!(
        focused.session_compact(None),
        Some(Ok("/compact".to_string())),
        "no trailing space"
    );

    let plain = Manifest::parse(&with(11, "'/compact'")).unwrap();
    assert_eq!(plain.session_compact(None), Some(Ok("/compact".to_string())));
    assert_eq!(
        plain.session_compact(Some("  ")),
        Some(Ok("/compact".to_string())),
        "blank is none"
    );
    let refused = plain.session_compact(Some("keep the notes")).unwrap().unwrap_err();
    assert!(refused.contains("takes nothing to keep"), "{refused}");

    assert!(Manifest::parse(&with(10, "'/compact'")).is_err(), "below engine 11");
    assert!(Manifest::parse(&with(11, "' {focus} '")).is_err(), "types nothing");
    assert!(Manifest::parse(&with(11, "\"/compact\\n\"")).is_err(), "with a newline");
    let without = Manifest::parse(&with_prompt(11, "idle", "whole_recent")).unwrap();
    assert_eq!(without.session_compact(None), None);
}

#[test]
fn a_compaction_can_paste_its_final_focus_after_a_literal_command() {
    let with = |engine, template| {
        format!(
            "{}\n[session]\ncompact = '{template}'\n",
            with_prompt(engine, "idle", "whole_recent")
        )
    };
    let template = "  /prune  {pasted_focus}";
    let manifest = Manifest::parse(&with(25, template)).unwrap();
    assert_eq!(manifest.compact_paste_prefix(), Some("/prune  "));
    assert_eq!(manifest.session_compact(None), Some(Ok("/prune".into())));
    assert_eq!(
        manifest.session_compact(Some("keep {focus}")),
        Some(Ok("/prune  keep {focus}".into()))
    );
    assert!(Manifest::parse(&with(24, template)).unwrap_err().contains("min_engine_version 25"));
    for invalid in [
        "{pasted_focus}",
        "/prune {pasted_focus} after",
        "/prune {focus} {pasted_focus}",
        "/prune {pasted_focus} {pasted_focus}",
    ] {
        assert!(Manifest::parse(&with(25, invalid)).is_err(), "{invalid}");
    }
}

/// A harness its own finished jobs wake says so in `[session]`, from engine 17; one that says
/// nothing is taken for one they do not.
#[test]
fn a_session_says_its_jobs_wake_it_from_engine_seventeen() {
    let with = |engine: u32, wakes: &str| {
        format!(
            "{}\n[session]\nwakes_when_jobs_end = {wakes}\n",
            with_prompt(engine, "idle", "whole_recent")
        )
    };
    assert!(Manifest::parse(&with(17, "true")).unwrap().wakes_when_jobs_end());
    assert!(!Manifest::parse(&with(17, "false")).unwrap().wakes_when_jobs_end());
    let below = Manifest::parse(&with(16, "true")).unwrap_err();
    assert!(below.contains("wakes_when_jobs_end needs min_engine_version 17"), "{below}");
    let unsaid = Manifest::parse(&with_prompt(17, "idle", "whole_recent")).unwrap();
    assert!(!unsaid.wakes_when_jobs_end());
}

/// A resume names its program, and takes the session's id and the carried arguments each in
/// exactly one whole argument; its flag lists hold flags, and need it.
#[test]
fn a_session_resume_fills_its_command_and_is_validated() {
    let with = |engine: u32, session: &str| {
        format!(
            "id = \"x\"\nmin_engine_version = {engine}\n\n[session]\n{session}\n\n\
             [[rules]]\nid = \"r\"\nstate = \"idle\"\ncontains = [\"> \"]\n"
        )
    };
    let spelled = "resume = ['claude', '{args}', '--resume', '{session}']\n\
                   resume_drops = ['-p']\nresume_values = ['--model']";
    let manifest = Manifest::parse(&with(12, spelled)).unwrap();
    let arguments: Vec<String> =
        ["--model", "opus", "-p", "hello"].iter().map(ToString::to_string).collect();
    let resume = manifest.session_resume("s-1", &arguments, None).unwrap();
    assert_eq!(resume.command, ["claude", "--model", "opus", "--resume", "s-1"]);
    assert_eq!(resume.uncarried, None);

    // A wrapper's ZENO_RESUME is the command when it can be, and set aside, saying why, when
    // it cannot.
    let named = manifest.session_resume("s-1", &arguments, Some("ct --resume {session}"));
    assert_eq!(named.unwrap().command, ["ct", "--resume", "s-1"]);
    let ignored = manifest.session_resume("s-1", &arguments, Some("ct --resume")).unwrap();
    assert_eq!(ignored.command, resume.command, "the manifest's, when the named one is broken");
    assert!(ignored.ignored.is_some_and(|why| why.contains("{session}")));

    let keeps = format!("{spelled}\nresume_keeps = ['--model']");
    assert!(Manifest::parse(&with(14, &keeps)).is_err(), "resume_keeps below engine 15");
    assert!(Manifest::parse(&with(15, &keeps)).is_ok());
    let kept = format!("{spelled}\nresume_keeps = ['model']");
    assert!(Manifest::parse(&with(15, &kept)).is_err(), "resume_keeps holds flags");

    // From engine 15 a resume may take no arguments at all.
    let bare = "resume = ['codex', 'resume', '{session}']";
    assert!(Manifest::parse(&with(14, bare)).is_err(), "a resume without {{args}} below 15");
    let bare = Manifest::parse(&with(15, bare)).unwrap();
    let resume = bare.session_resume("s-1", &arguments, None).unwrap();
    assert_eq!(resume.command, ["codex", "resume", "s-1"]);
    assert!(resume.uncarried.is_some(), "it says the arguments did not go along");

    assert!(Manifest::parse(&with(11, spelled)).is_err(), "below engine 12");
    for bad in [
        "resume = ['claude', '--resume', '{session}']",
        "resume = ['claude', '{args}', '{args}', '{session}']",
        "resume = ['{args}', '{session}']",
        "resume = ['claude', '{args}', '{session}']\nresume_values = ['model']",
        "resume_drops = ['-p']",
    ] {
        assert!(Manifest::parse(&with(12, bad)).is_err(), "accepted {bad}");
    }
    let without = Manifest::parse(&with(12, "rename = '/rename {name}'")).unwrap();
    assert_eq!(without.session_resume("s-1", &[], None), None);
    let named = without.session_resume("s-1", &[], Some("ct --resume {session}"));
    assert_eq!(named, None, "a named command needs the manifest's flags to carry by");
}

#[test]
fn versions_compare_numerically_with_trailing_zeros_insignificant() {
    let v = |text| Version::parse(text).unwrap();
    assert!(v("2026.06.10.1") < v("2026.07.1"));
    assert!(v("2026.06.10.10") > v("2026.06.10.9"));
    assert_eq!(v("1.2.0"), v("1.2"));
    assert!(v("1.2.1") > v("1.2"));
    assert_eq!(v("01"), v("1"));
    for bad in ["", "1..2", "1.a", "99999999999999999999999"] {
        assert!(Version::parse(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn required_engine_is_read_without_the_strict_schema() {
    let newer = "id = \"x\"\nmin_engine_version = 99\nsomething_new = true\n";
    assert_eq!(Manifest::required_engine(newer), Some(99));
    assert!(Manifest::parse(newer).is_err());
    assert_eq!(Manifest::required_engine("id = \"x\"\n"), None);
}

fn with_prompt(engine: u32, state: &str, region: &str) -> String {
    format!(
        r#"
id = "agent"
min_engine_version = {engine}

[[rules]]
id = "at_prompt"
state = "{state}"
region = "{region}"
contains = ["> "]
prompt = '^> ?'
"#
    )
}

#[test]
fn a_prompt_is_read_only_by_an_idle_rule_on_the_screen_at_engine_five() {
    assert!(Manifest::parse(&with_prompt(5, "idle", "whole_recent")).is_ok());
    assert!(Manifest::parse(&with_prompt(4, "idle", "whole_recent")).is_err(), "engine 4");
    assert!(Manifest::parse(&with_prompt(5, "working", "whole_recent")).is_err(), "working");
    assert!(Manifest::parse(&with_prompt(5, "idle", "osc_title")).is_err(), "the title");
    assert!(Manifest::parse(&with_prompt(6, "blocked", "whole_recent")).is_err(), "blocked");
}

#[test]
fn a_working_rule_and_a_prompt_region_need_engine_six_and_the_screen() {
    assert!(Manifest::parse(&with_prompt(6, "working", "whole_recent")).is_ok());
    let region = |engine: u32, prompt: &str, read_in: &str| {
        with_prompt(engine, "idle", "whole_recent")
            .replace("prompt = '^> ?'", &format!("{prompt}prompt_region = \"{read_in}\""))
    };
    let prompt = "prompt = '^> ?'\n";
    assert!(Manifest::parse(&region(6, prompt, "prompt_box_body")).is_ok());
    assert!(Manifest::parse(&region(5, prompt, "prompt_box_body")).is_err(), "engine 5");
    assert!(Manifest::parse(&region(6, prompt, "osc_title")).is_err(), "the title");
    assert!(Manifest::parse(&region(6, prompt, "nowhere")).is_err(), "no such region");
    assert!(Manifest::parse(&region(6, "", "prompt_box_body")).is_err(), "no prompt");
}

#[test]
fn a_prompt_holds_what_follows_its_marker_as_typed() {
    let manifest = Manifest::parse(&with_prompt(5, "idle", "whole_recent")).unwrap();
    let input = |screen| Input { screen, title: "", progress: "" };
    assert_eq!(manifest.prompt(input("> \n"), "> \n"), Some(Prompt::Empty));
    assert_eq!(
        manifest.prompt(input("> half  typed\n"), "> half  typed\n"),
        Some(Prompt::Holds("half typed".to_string()))
    );
    assert_eq!(manifest.prompt(input("> hint\n"), ">     \n"), Some(Prompt::Empty));
    assert_eq!(manifest.prompt(input("nothing\n"), "nothing\n"), None);
}

/// A working screen whose request is drawn above its prompt box with the box's own caret, under
/// a title that says it works: a title rule outranks the screen's, as Claude's spinner does.
const AT_WORK: &str = r#"
id = "agent"
min_engine_version = 6

[[rules]]
id = "title_working"
state = "working"
priority = 1100
region = "osc_title"
contains = ["busy"]

# Below the title rule, as Claude's Bash permission rule is: only the screen read alone sees it.
[[rules]]
id = "dialog"
state = "blocked"
priority = 980
region = "whole_recent"
contains = ["proceed?"]

[[rules]]
id = "live_turn"
state = "working"
priority = 970
region = "whole_recent"
contains = ["thinking"]
prompt = '^> ?'
prompt_region = "prompt_box_body"

[[rules]]
id = "at_prompt"
state = "idle"
priority = 950
region = "prompt_box_body"
line_regex = ['^>']
prompt = '^> ?'
"#;

#[test]
fn the_prompt_of_an_agent_at_work_is_read_in_its_box_and_never_as_the_idle_prompt() {
    fn busy(screen: &str) -> Input<'_> {
        Input { screen, title: "busy", progress: "" }
    }
    let manifest = Manifest::parse(AT_WORK).unwrap();
    let rule = "\u{2500}".repeat(10);
    let screen = |box_line: &str, above: &str| {
        format!("> the request\n{above}\n{rule}\n{box_line}\n{rule}\n")
    };
    let working = screen("> ", "thinking");
    assert_eq!(manifest.prompt_at_work(busy(&working), &working), Some(Prompt::Empty));
    assert_eq!(manifest.prompt(busy(&working), &working), None, "read as the idle prompt");

    let draft = screen("> half typed", "thinking");
    assert_eq!(
        manifest.prompt_at_work(busy(&draft), &draft),
        Some(Prompt::Holds("half typed".to_string()))
    );

    // The title says it works, and only the title: the screen is its idle prompt, or a dialog.
    let idle = screen("> ", "");
    assert_eq!(manifest.prompt_at_work(busy(&idle), &idle), None, "an idle screen");
    let dialog = screen("> 1. Yes", "thinking\nproceed?");
    assert_eq!(manifest.prompt_at_work(busy(&dialog), &dialog), None, "a dialog");

    // The screen works, and the title says nothing: still at work.
    let quiet = Input { screen: &working, title: "", progress: "" };
    assert_eq!(manifest.prompt_at_work(quiet, &working), Some(Prompt::Empty));
}

/// A rule with `waiting` names what an agent another rule reads idle is waiting on, and never
/// decides a state of its own: a screen read as anything else waits on nothing, however much of
/// it the rule matches.
#[test]
fn a_wait_is_said_only_of_a_screen_read_idle() {
    let manifest = Manifest::parse(
        "id = \"x\"\nmin_engine_version = 16\n\n\
         [[rules]]\nid = \"prompt\"\nstate = \"idle\"\npriority = 10\ncontains = [\"ready>\"]\n\n\
         [[rules]]\nid = \"menu\"\nstate = \"unknown\"\npriority = 5\nskip_state_update = true\n\
         contains = [\"pick one\"]\n\n\
         [[rules]]\nid = \"shells\"\nstate = \"idle\"\npriority = 50\n\
         contains = [\"still running\"]\nwaiting = \"its background shells\"\n",
    )
    .expect("parses");
    let read = |screen: &str| {
        let detection = manifest.evaluate(Input { screen, ..Input::default() });
        (detection.state, detection.rule, detection.waiting)
    };
    let shells = Some("its background shells".to_string());
    assert_eq!(
        read("1 shell still running\nready>"),
        (State::Idle, Some("prompt".into()), shells.clone())
    );
    assert_eq!(read("ready>"), (State::Idle, Some("prompt".into()), None));
    assert_eq!(read("1 shell still running"), (State::Idle, None, shells), "the idle fallback too");
    let menu = read("1 shell still running\npick one");
    assert_eq!(menu, (State::Unknown, Some("menu".into()), None), "the menu decides");
}
