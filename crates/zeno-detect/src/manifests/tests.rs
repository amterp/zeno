//! The layering, ported in spirit from herdr v0.8.0's loader tests in
//! `src/detect/manifest/tests.rs` (Apache-2.0): herdr's remote cache is the app's layer here,
//! and its override directory is the same idea under Zeno's name.

use std::path::PathBuf;

use super::*;
use crate::State;

fn codex(version: &str, state: &str, contains: &str) -> String {
    format!(
        "id = \"codex\"\nversion = \"{version}\"\nmin_engine_version = 1\n\n\
         [[rules]]\nid = \"test\"\nstate = \"{state}\"\ncontains = [\"{contains}\"]\n"
    )
}

fn extras() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses")
}

fn shipped_codex() -> Source {
    Source::Shipped(extras().join("codex"))
}

/// The manifests Zeno ships, then what the app sent, then a directory of overrides.
fn load(app: &[(String, String)], overrides: Option<&Path>) -> (Manifests, Vec<Warning>) {
    Manifests::load(&Sources { shipped: Some(&extras()), app, overrides, ..Sources::default() })
}

fn detect(manifests: &Manifests, agent: &str, screen: &str) -> Detection {
    manifests.detect(Some(&Agent::new(agent)), Input { screen, ..Input::default() })
}

/// A directory of overrides for one test, gone when the test is.
struct Overrides(PathBuf);

impl Overrides {
    fn new(name: &str, files: &[(&str, &str)]) -> Overrides {
        let dir = std::env::temp_dir()
            .join(format!("zeno-detect-overrides-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Overrides(dir)
    }
}

impl Drop for Overrides {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn zeno_ships_the_supported_harnesses_and_each_manifest_is_valid() {
    let ids: Vec<String> =
        shipped_in_checkout().listing().iter().map(|listed| listed.agent.id().into()).collect();
    assert_eq!(ids, ["agy", "claude", "codex", "opencode"], "Fencil: supported-harnesses");
    for (id, text) in Manifests::shipped_sources(&extras()) {
        assert!(
            Manifest::required_engine(&text).is_some_and(|engine| engine <= ENGINE_VERSION),
            "{id} needs an engine this crate does not have"
        );
        assert!(Manifest::parse(&text).unwrap().version().is_some(), "{id} has no version");
    }
}

#[test]
fn image_paste_reads_claude_and_codex_composers_without_accepting_dialogs() {
    let manifests = shipped_in_checkout();
    let rule = "─".repeat(80);
    let claude = format!("{rule}\n❯ a draft\n{rule}\n  ⏸ manual mode on\n");
    let codex = "› a draft\n\n  ? for shortcuts\n";
    assert!(manifests.image_paste(&Agent::new("claude"), &claude));
    assert!(manifests.image_paste(&Agent::new("codex"), codex));
    assert!(
        !manifests
            .image_paste(&Agent::new("claude"), "Do you want to proceed?\n❯ 1. Yes\nEsc to cancel")
    );
    assert!(!manifests.image_paste(
        &Agent::new("codex"),
        "Would you like to run the following command?\n› 1. Yes\nPress enter to confirm or esc to cancel"
    ));
}

#[test]
fn image_paste_reads_antigravity_and_opencode_composers_without_accepting_dialogs() {
    let manifests = shipped_in_checkout();
    let offered = |corpus: &str, name: &str| {
        let corpus = conformance::Conformance::load(corpus);
        let case = corpus.cases.iter().find(|case| case.name == name);
        let given = &case.unwrap_or_else(|| panic!("no case is named {name}")).given;
        let text = |key: &str| given[key].as_str().expect("a recorded screen");
        manifests.image_paste(&Agent::new(text("agent")), text("screen"))
    };
    for (corpus, name, expected) in [
        ("agent-detection-agy.json", "agy 1.5.14: startup composer (60 columns)", true),
        ("agent-detection-agy.json", "agy 1.5.30: an image attached above an empty composer", true),
        ("agent-detection-agy.json", "agy 1.5.14: multiline", true),
        ("agent-detection-agy.json", "agy 1.5.14: trust", false),
        ("agent-detection-agy.json", "agy 1.5.14: approval", false),
        ("agent-detection-agy.json", "agy 1.5.14: slash", false),
        ("agent-prompt.json", "opencode 1.19.6: an attached image is what the box holds", true),
        ("agent-prompt.json", "opencode 1.18.34: a permission prompt is not the prompt", false),
        (
            "agent-prompt.json",
            "opencode 1.18.34: the command palette over the prompt box is not the prompt",
            false,
        ),
    ] {
        assert_eq!(offered(corpus, name), expected, "{name}");
    }
}

#[test]
fn every_name_herdr_knew_a_supported_agent_by_still_reaches_it() {
    // herdr's lookup_agent table (src/detect/mod.rs), for the harnesses Zeno supports.
    let manifests = shipped_in_checkout();
    for (agent, names) in [
        ("claude", &["claude", "claude-code"][..]),
        ("codex", &["codex"]),
        ("agy", &["agy", "antigravity", "antigravity-cli"]),
        ("opencode", &["opencode", "opencode2", "open-code"]),
    ] {
        for name in names {
            assert_eq!(
                manifests.agent_named(name).as_ref().map(Agent::id),
                Some(agent),
                "{name} should mean {agent}"
            );
        }
    }
    assert_eq!(manifests.agent_named(" Claude.EXE ").as_ref().map(Agent::id), Some("claude"));
    for name in ["omp", "cursor-agent", "bash", "claude-codex", ""] {
        assert_eq!(manifests.agent_named(name), None, "{name} is no agent");
    }
}

/// A harness whose script lives in an npm package, by the part of its path that names it.
fn packaged(id: &str, script_path: &str) -> String {
    format!(
        "id = \"{id}\"\nmin_engine_version = 4\nscript_paths = [\"{script_path}\"]\n\
         [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"busy\"]\n"
    )
}

#[test]
fn script_paths_find_an_agent_inside_its_package() {
    let gizmo = packaged("gizmo", "node_modules/@acme/gizmo-agent/dist/cli");
    let overrides = Overrides::new("script-path", &[("gizmo.toml", &gizmo)]);
    let (manifests, _) = load(&[], Some(&overrides.0));
    let found = |path: &str| manifests.agent_for_script_path(path);
    assert_eq!(
        found("/usr/lib/node_modules/@acme/gizmo-agent/dist/cli.js"),
        Some(Agent::new("gizmo"))
    );
    assert_eq!(found("/usr/lib/node_modules/@acme/gizmo-agent/dist/other.js"), None);
}

/// Only a manifest rule with a `prompt` can say a screen is an agent at its prompt, so an agent
/// without one is never rung.
#[test]
fn a_harness_whose_manifest_reads_no_prompt_is_never_at_one() {
    let overrides = Overrides::new("no-prompt", &[("sprocket.toml", &harness("sprocket", "1"))]);
    let (manifests, _) = load(&[], Some(&overrides.0));
    let screen = Input { screen: "> \n", ..Input::default() };
    assert_eq!(manifests.prompt(&Agent::new("sprocket"), screen, "> \n"), None);
}

#[test]
fn an_app_manifest_replaces_the_shipped_one() {
    let (manifests, warnings) =
        load(&[("codex.toml".into(), codex("9999.01.01.1", "blocked", "app-ready"))], None);
    assert_eq!(warnings, []);
    assert_eq!(detect(&manifests, "codex", "app-ready").state, State::Blocked);
    assert_eq!(
        manifests.source(&Agent::new("codex")),
        Some(&Source::App("codex.toml".to_string()))
    );
}

#[test]
fn an_older_app_manifest_does_not_shadow_a_newer_shipped_one() {
    let (manifests, warnings) =
        load(&[("codex.toml".into(), codex("2026.06.10.0", "blocked", "app-ready"))], None);
    assert_eq!(detect(&manifests, "codex", "app-ready").state, State::Idle);
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&shipped_codex()));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].problem.contains("older than"), "{}", warnings[0]);
}

#[test]
fn an_app_manifest_must_be_versioned_and_gated() {
    let unversioned =
        "id = \"codex\"\nmin_engine_version = 1\n[[rules]]\nid = \"t\"\ncontains = [\"x\"]\n";
    let ungated =
        "id = \"codex\"\nversion = \"9999.1\"\n[[rules]]\nid = \"t\"\ncontains = [\"x\"]\n";
    let (_, warnings) =
        load(&[("a.toml".into(), unversioned.into()), ("b.toml".into(), ungated.into())], None);
    assert_eq!(warnings.len(), 2);
    assert!(warnings[0].problem.contains("no version"));
    assert!(warnings[1].problem.contains("no min_engine_version"));
}

#[test]
fn a_manifest_for_a_newer_engine_is_refused_for_that_rather_than_its_new_keys() {
    let newer = "id = \"codex\"\nversion = \"9999.1\"\nmin_engine_version = 99\nnew_key = 1\n\
                 [[rules]]\nid = \"t\"\ncontains = [\"x\"]\n";
    let (manifests, warnings) = load(&[("codex.toml".into(), newer.into())], None);
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&shipped_codex()));
    assert!(warnings[0].problem.contains("needs detection engine 99"), "{}", warnings[0]);
}

#[test]
fn a_local_override_shadows_the_app_manifest() {
    let overrides =
        Overrides::new("shadows", &[("codex.toml", &codex("1", "idle", "local-ready"))]);
    let (manifests, warnings) = load(
        &[("codex.toml".into(), codex("9999.01.01.1", "blocked", "app-ready"))],
        Some(&overrides.0),
    );
    assert_eq!(warnings, []);
    assert_eq!(detect(&manifests, "codex", "local-ready").rule.as_deref(), Some("test"));
    assert_eq!(detect(&manifests, "codex", "app-ready").rule, None);
    assert!(matches!(manifests.source(&Agent::new("codex")), Some(Source::Override(_))));
}

#[test]
fn an_invalid_override_falls_back_to_the_app_manifest() {
    let overrides = Overrides::new("invalid", &[("codex.toml", "id = ")]);
    let (manifests, warnings) = load(
        &[("codex.toml".into(), codex("9999.01.01.1", "blocked", "app-ready"))],
        Some(&overrides.0),
    );
    assert_eq!(detect(&manifests, "codex", "app-ready").state, State::Blocked);
    assert_eq!(warnings.len(), 1);
    assert!(matches!(warnings[0].source, Source::Override(_)));
}

#[test]
fn an_override_named_for_another_agent_is_refused() {
    let overrides = Overrides::new("misnamed", &[("claude.toml", &codex("1", "blocked", "x"))]);
    let (manifests, warnings) = load(&[], Some(&overrides.0));
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&shipped_codex()));
    assert!(matches!(manifests.source(&Agent::new("claude")), Some(Source::Shipped(_))));
    assert!(warnings[0].problem.contains("name it codex.toml"), "{}", warnings[0]);
}

#[test]
fn an_override_can_add_an_agent_herdr_never_knew() {
    let manifest = "id = \"mine\"\naliases = [\"my-agent\"]\n\
                    [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"thinking\"]\n";
    let overrides =
        Overrides::new("new-agent", &[("my-agent.toml", manifest), ("notes.txt", "ignored")]);
    let (manifests, warnings) = load(&[], Some(&overrides.0));
    assert_eq!(warnings, []);
    assert_eq!(manifests.agent_named("my-agent"), Some(Agent::new("mine")));
    assert_eq!(detect(&manifests, "mine", "thinking...").state, State::Working);
}

#[test]
fn a_missing_override_directory_is_no_overrides() {
    let (manifests, warnings) =
        load(&[], Some(Path::new("/nonexistent/zeno-detect/agent-detection")));
    assert_eq!(warnings, []);
    assert_eq!(manifests.agents().count(), shipped_in_checkout().agents().count());
}

#[test]
fn no_agent_is_unknown_and_a_vanished_one_is_idle() {
    let manifests = shipped_in_checkout();
    assert_eq!(manifests.detect(None, Input::default()).state, State::Unknown);
    assert_eq!(detect(&manifests, "gone", "anything").state, State::Idle);
}

#[test]
fn loading_the_same_manifests_again_changes_no_agent() {
    let app = [("codex.toml".to_string(), codex("9999.1.1.1", "working", "x"))];
    let (before, _) = load(&app, None);
    let (after, _) = load(&app, None);
    assert_eq!(after.changed_since(&before), []);
    assert_eq!(shipped_in_checkout().changed_since(&shipped_in_checkout()), []);
}

#[test]
fn an_app_manifest_shadowed_by_an_override_changes_nothing_in_use() {
    let overrides = Overrides::new("shadowed", &[("codex.toml", &codex("1", "blocked", "o"))]);
    let (before, _) = load(&[], Some(&overrides.0));
    let app = [("codex.toml".to_string(), codex("9999.1.1.1", "working", "x"))];
    let (after, _) = load(&app, Some(&overrides.0));
    assert_eq!(after.changed_since(&before), []);
}

#[test]
fn a_changed_added_or_removed_manifest_is_that_agents_change_alone() {
    let (before, _) = load(&[], None);
    let app = [("codex.toml".to_string(), codex("9999.1.1.1", "working", "x"))];
    let (changed, _) = load(&app, None);
    assert_eq!(changed.changed_since(&before), [Agent::new("codex")]);

    let sprite = "id = \"sprite\"\n\
                  [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"busy\"]\n";
    let overrides = Overrides::new("added", &[("sprite.toml", sprite)]);
    let (added, warnings) = load(&[], Some(&overrides.0));
    assert_eq!(warnings, []);
    assert_eq!(added.changed_since(&before), [Agent::new("sprite")]);
    assert_eq!(before.changed_since(&added), [Agent::new("sprite")], "and removed again");
}

/// Claude Code asking whether it may run a command while something else on screen animates:
/// sub-agents running beside it keep the title's spinner and a status line moving. It is
/// waiting on you all the same, and a report saying so is kept only while the rules agree.
#[test]
fn a_claude_permission_prompt_is_blocked_while_something_else_animates() {
    let rule = "─".repeat(100);
    let screen = format!(
        "  ⎿  $ rm -rf ./no-such-dir\n\n\
         ✻ Running 2 agents… (12s · esc to interrupt)\n\n\
         {rule}\n \
         Bash command\n\n   \
         rm -rf ./no-such-dir\n   \
         Remove the no-such-dir directory if present\n\n \
         Do you want to proceed?\n \
         ❯ 1. Yes\n   \
         2. Yes, and always allow access to /tmp/capture from this project\n   \
         3. No\n\n \
         Esc to cancel · Tab to amend\n"
    );
    let input = Input { screen: &screen, title: "◐ Remove no-such-dir", progress: "" };
    let detection = shipped_in_checkout().detect(Some(&Agent::new("claude")), input);
    assert_eq!(detection.state, State::Blocked, "{detection:?}");
}

/// Claude Code's spinner before it has a timer says only words, `· Brewing…`, and a finished Bash
/// call is drawn as `· $ <command>…` when it is wider than the pane. Both start with the same glyph
/// and end in an ellipsis; only the first is a turn at work. Each screen has an idle title, so the
/// line alone decides (docs/observations/claude-code-2.1.299.md, section 1).
#[test]
fn a_claude_spinner_without_a_timer_is_working_and_a_cut_off_bash_row_is_not() {
    let rule = "─".repeat(100);
    let screen = |line: &str| format!("{line}\n\n{rule}\n❯ \n{rule}\n  ⏸ manual mode on\n");
    let read = |line: &str| {
        let screen = screen(line);
        let input = Input { screen: &screen, title: "✳ Claude Code", progress: "" };
        shipped_in_checkout().detect(Some(&Agent::new("claude")), input).state
    };
    assert_eq!(read("· Brewing…"), State::Working);
    assert_eq!(read("· $ echo the quick brown fox jumps over the lazy do…"), State::Idle);
}

/// Claude Code compacting draws its spinner on `Compacting conversation…` with a timer and token
/// count (corpus/claude-code-2.1.289/compact.txt), and a later build was seen drawing it with only
/// `esc to interrupt` after the ellipsis. Whatever follows it, the line is a compaction at work.
#[test]
fn a_claude_compaction_reads_working_whatever_follows_its_ellipsis() {
    let rule = "─".repeat(100);
    let read = |line: &str| {
        let screen = format!(
            "{line}

{rule}
❯ 
{rule}
  ⏸ manual mode on
"
        );
        let input = Input { screen: &screen, title: "✳ Claude Code", progress: "" };
        shipped_in_checkout().detect(Some(&Agent::new("claude")), input).state
    };
    for line in [
        "✻ Compacting conversation… (2s · ↓ 163 tokens)",
        "✻ Compacting conversation… esc to interrupt",
        "✶ Compacting conversation… (esc to interrupt)",
        "· Compacting conversation…",
    ] {
        assert_eq!(read(line), State::Working, "{line}");
    }
}

#[test]
fn a_claude_suggestion_notice_leaves_its_idle_prompt_readable() {
    let manifests = shipped_in_checkout();
    let claude = Agent::new("claude");
    let screen = "✦ Heads up · a finding\n  1: Learn more   2: Knew this already   0: Dismiss\n────────────\n❯ \n────────────\n";
    for title in ["Heads up", "You should know"] {
        let shown = screen.replace("Heads up", title);
        let input = Input { screen: &shown, ..Input::default() };
        assert_eq!(manifests.detect(Some(&claude), input).state, State::Idle, "{title}");
        assert_eq!(manifests.prompt(&claude, input, &shown), Some(Prompt::Empty), "{title}");
    }
}

#[test]
fn claude_reads_narrow_prompts_above_a_background_shell_footer() {
    let manifests = shipped_in_checkout();
    let claude = Agent::new("claude");
    for (cols, rows) in [(29, 70), (41, 83)] {
        let border = "─".repeat(cols);
        let footer = format!("{border}\n● sleep 3000\n  Running in background\n{border}\n");
        let cases = [
            ("", "", "", Some(Prompt::Empty)),
            ("", "a draft\n  continued", "", Some(Prompt::Holds("a draft continued".into()))),
            ("✻ Thinking… (7s)\n", "", "", None),
            ("", "", "Hooks\n↑↓ to navigate\nEsc to cancel\n", None),
        ];
        for (above, draft, overlay, expected) in cases {
            let frame = format!("{above}{border}\n❯ {draft}\n{border}\n{footer}{overlay}");
            let screen = format!("{}{frame}", "\n".repeat(rows - frame.lines().count()));
            let input = Input { screen: &screen, ..Input::default() };
            assert_eq!(
                manifests.prompt(&claude, input, &screen),
                expected,
                "{cols}x{rows}: {frame}"
            );
        }
    }
}

/// A status line of the person's own takes the place of Antigravity's `esc to cancel`, which leaves
/// the spinner above the composer as the only sign of a turn. The same character anywhere else is
/// something the agent or a program printed.
#[test]
fn an_antigravity_spinner_is_working_only_directly_above_the_composer() {
    let manifests = shipped_in_checkout();
    let rule = "─".repeat(80);
    let read = |above: &str| {
        let screen = format!("> a request\n\n{above}\n{rule}\n>\n{rule}\n~/src/repo | Gemini 4\n");
        detect(&manifests, "agy", &screen).state
    };
    for working in [
        "⡿  Reading file...",
        "⣽  Window state reads confirm restart flags before replacement notices pr... 11s",
        "⢿  Initialization requires inspecting three commits...\n└ Tip: Use /model to switch.",
        "⢿  Reading file...\n└ Tip: When reviewing a file edit, press f to see\n  the full diff.",
    ] {
        assert_eq!(read(working), State::Working, "{working}");
    }
    for idle in [
        "⡿  Reading file...\n\n  All three files agree.",
        "⡿  Reading file...\n● Ran (git status) (ctrl+o to expand)",
        "⡿  Reading file...\n",
        "  The spinner it draws is:\n  ⡿  Reading file...",
        "● The spinner is ⡿  Reading file...",
        "⡿",
    ] {
        assert_eq!(read(idle), State::Idle, "{idle}");
    }
    let asking = "Requesting permission for: rm\nDo you want to proceed?\n⡿  Running command...";
    assert_eq!(read(asking), State::Blocked);
}

/// An override written exactly as the manifest it replaces is still the override in use: what
/// `zeno harness list` says of where a manifest came from must not depend on its text.
#[test]
fn an_override_equal_to_the_shipped_manifest_is_the_override() {
    let codex = include_str!("../../../../extras/harnesses/codex/manifest.toml");
    let overrides = Overrides::new("equal", &[("codex.toml", codex)]);
    let (manifests, warnings) = load(&[], Some(&overrides.0));
    assert_eq!(warnings, []);
    let path = overrides.0.join("codex.toml");
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&Source::Override(path.clone())));
    let listed = manifests.listing();
    let codex = listed.iter().find(|listed| listed.agent.id() == "codex").unwrap();
    assert_eq!(codex.source, Source::Override(path));
    assert!(listed.windows(2).all(|pair| pair[0].agent.id() < pair[1].agent.id()), "by id");
}

/// Reading one override file says exactly what loading its directory says of it, for every way
/// the loader ignores one, since `zeno harness check` relies on it.
#[test]
fn reading_one_override_says_what_loading_says() {
    let newer =
        "id = \"codex\"\nmin_engine_version = 99\n[[rules]]\nid = \"t\"\ncontains = [\"x\"]\n";
    for (name, file, text) in [
        ("parse", "codex.toml", "id = "),
        ("misnamed", "claude.toml", codex("1", "blocked", "x").as_str()),
        ("engine", "codex.toml", newer),
    ] {
        let overrides = Overrides::new(&format!("read-{name}"), &[(file, text)]);
        let (_, warnings) = load(&[], Some(&overrides.0));
        assert_eq!(warnings.len(), 1, "{name}");
        let problem = read_override(&overrides.0.join(file)).expect_err(name);
        assert_eq!(problem, warnings[0].problem, "{name}");
    }
}

#[test]
fn only_toml_files_are_overrides() {
    assert!(is_override_file(Path::new("/x/claude.toml")));
    assert!(!is_override_file(Path::new("/x/README.md")));
    assert!(!is_override_file(Path::new("/x/claude.toml.bak")));
}

/// An override saved with the very text of the manifest it replaces changes no rule, but it can
/// move an alias another override shares from that agent to this one: a pane identified by the
/// alias is running a different agent now, so both agents count as changed.
#[test]
fn an_alias_moving_to_another_agent_is_a_change_for_both() {
    let sprocket = "id = \"sprocket\"\naliases = [\"claude-code\"]\n\
                    [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"busy\"]\n";
    let claude = include_str!("../../../../extras/harnesses/claude/manifest.toml");
    let only = Overrides::new("alias-before", &[("sprocket.toml", sprocket)]);
    let (before, _) = load(&[], Some(&only.0));
    let both =
        Overrides::new("alias-after", &[("sprocket.toml", sprocket), ("claude.toml", claude)]);
    let (after, warnings) = load(&[], Some(&both.0));
    assert_eq!(warnings, []);
    assert_ne!(
        before.agent_named("claude-code"),
        after.agent_named("claude-code"),
        "the alias moved; otherwise this test shows nothing"
    );
    assert_eq!(after.changed_since(&before), [Agent::new("claude"), Agent::new("sprocket")]);
}

/// The same for a script path: one inside another is matched by whichever is tried first, which
/// the layers decide, so the shipped manifest saved as an override takes its scripts back from an
/// override that claimed a shorter path inside its own.
#[test]
fn a_script_path_matched_first_by_another_agent_is_a_change_for_both() {
    let sprocket = &packaged("sprocket", "gizmo-agent/dist/cli");
    let gizmo = &packaged("gizmo", "node_modules/@acme/gizmo-agent/dist/cli");
    let shipped = Overrides::new("script-shipped", &[("gizmo/manifest.toml", gizmo)]);
    let load = |overrides: &Overrides| {
        let sources = Sources {
            shipped: Some(&shipped.0),
            overrides: Some(&overrides.0),
            ..Sources::default()
        };
        Manifests::load(&sources)
    };
    let script = "/usr/lib/node_modules/@acme/gizmo-agent/dist/cli.js";
    let only = Overrides::new("script-before", &[("sprocket.toml", sprocket)]);
    let (before, _) = load(&only);
    let both =
        Overrides::new("script-after", &[("sprocket.toml", sprocket), ("gizmo.toml", gizmo)]);
    let (after, warnings) = load(&both);
    assert_eq!(warnings, []);
    assert_ne!(
        before.agent_for_script_path(script),
        after.agent_for_script_path(script),
        "the script moved; otherwise this test shows nothing"
    );
    let changed = after.changed_since(&before);
    assert!(changed.contains(&Agent::new("gizmo")), "{changed:?}");
    assert!(changed.contains(&Agent::new("sprocket")), "{changed:?}");

    // An agent whose own path keeps its place in the order loses the match all the same when
    // another path moves past it: here sprocket stays second while gizmo's moves from third to first.
    let aardvark = &packaged("aardvark", "aardvark/bin");
    let three =
        Overrides::new("script-three", &[("aardvark.toml", aardvark), ("sprocket.toml", sprocket)]);
    let (before, _) = load(&three);
    assert_eq!(before.agent_for_script_path(script), Some(Agent::new("sprocket")));
    assert_eq!(after.agent_for_script_path(script), Some(Agent::new("gizmo")));
    let changed = after.changed_since(&before);
    assert!(changed.contains(&Agent::new("sprocket")), "{changed:?}");
}

fn harness(id: &str, version: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"{version}\"\nmin_engine_version = 1\n\n\
         [[rules]]\nid = \"test\"\nstate = \"working\"\ncontains = [\"{id} {version}\"]\n"
    )
}

fn adapter(name: &str) -> String {
    format!("contract = 1\nname = \"{name}\"\n\n[install]\nthen = [\"see {{dir}}/README.md\"]\n")
}

/// Zeno's own harness directories and a person's, each holding `sprocket`.
fn both_sprockets(name: &str) -> (Overrides, Overrides) {
    let shipped = Overrides::new(
        &format!("{name}-shipped"),
        &[
            ("sprocket/manifest.toml", &harness("sprocket", "1")),
            ("sprocket/adapter.toml", &adapter("Sprocket")),
            ("sprocket/README.md", ""),
        ],
    );
    let mine = Overrides::new(
        &format!("{name}-mine"),
        &[
            ("sprocket/manifest.toml", &harness("sprocket", "2")),
            ("sprocket/adapter.toml", &adapter("My Sprocket")),
            ("sprocket/README.md", ""),
        ],
    );
    (shipped, mine)
}

#[test]
fn a_person_s_harness_directory_is_over_zeno_s_and_says_what_it_shadows() {
    let (shipped, mine) = both_sprockets("shadow");
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        harnesses: Some(&mine.0),
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(detect(&manifests, "sprocket", "sprocket 2").state, State::Working);
    let listed = manifests.listing().into_iter().find(|listed| listed.agent.id() == "sprocket");
    let listed = listed.expect("sprocket is listed");
    assert_eq!(listed.source, Source::Directory(mine.0.join("sprocket")));
    assert_eq!(listed.shadowed, [Source::Shipped(shipped.0.join("sprocket"))]);
    assert_eq!(listed.adapter, Some(("My Sprocket".to_string(), mine.0.join("sprocket"))));
}

/// A synced copy sits between Zeno's own and the machine's own: it beats the shipped
/// directory, and the machine's own directory under the same id beats it, adapter included.
#[test]
fn a_synced_harness_directory_is_over_zeno_s_and_under_the_machine_s_own() {
    let (shipped, mine) = both_sprockets("synced-between");
    let synced = Overrides::new(
        "synced-between-synced",
        &[
            ("sprocket/manifest.toml", &harness("sprocket", "5")),
            ("sprocket/adapter.toml", &adapter("Synced Sprocket")),
            ("sprocket/README.md", ""),
            ("widget/manifest.toml", &harness("widget", "1")),
            ("widget/adapter.toml", &adapter("Widget")),
            ("widget/README.md", ""),
        ],
    );
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        synced: Some(&synced.0),
        harnesses: Some(&mine.0),
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    let listing = manifests.listing();
    let listed = |id: &str| listing.iter().find(|listed| listed.agent.id() == id).unwrap();

    let sprocket = listed("sprocket");
    assert_eq!(sprocket.source, Source::Directory(mine.0.join("sprocket")));
    assert_eq!(
        sprocket.shadowed,
        [Source::Shipped(shipped.0.join("sprocket")), Source::Synced(synced.0.join("sprocket"))]
    );
    assert_eq!(sprocket.adapter, Some(("My Sprocket".to_string(), mine.0.join("sprocket"))));

    let widget = listed("widget");
    assert_eq!(widget.source, Source::Synced(synced.0.join("widget")));
    assert_eq!(widget.adapter, Some(("Widget".to_string(), synced.0.join("widget"))));

    let (without_mine, _) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        synced: Some(&synced.0),
        ..Sources::default()
    });
    assert_eq!(
        without_mine.source(&Agent::new("sprocket")),
        Some(&Source::Synced(synced.0.join("sprocket")))
    );
    assert_eq!(
        without_mine.adapter_for("sprocket").map(|adapter| adapter.name().to_string()),
        Some("Synced Sprocket".into())
    );
}

/// A package's harness directory sits over Zeno's own and under a synced or a person's
/// directory, and a machine's own package beats one synced to it.
#[test]
fn a_package_harness_directory_is_over_zeno_s_and_under_a_person_s() {
    let (shipped, mine) = both_sprockets("package-between");
    let synced = Overrides::new(
        "package-between-synced",
        &[("gadget/manifest.toml", &harness("gadget", "9"))],
    );
    let packages = Overrides::new(
        "package-between-packages",
        &[
            ("synced/harnesses/widget/manifest.toml", &harness("widget", "1")),
            ("own/harnesses/sprocket/manifest.toml", &harness("sprocket", "3")),
            ("own/harnesses/widget/manifest.toml", &harness("widget", "2")),
            ("own/harnesses/widget/adapter.toml", &adapter("Packaged Widget")),
            ("own/harnesses/widget/README.md", ""),
            ("own/harnesses/gadget/manifest.toml", &harness("gadget", "4")),
        ],
    );
    let of = |which: &str, package: &str| PackageHarnesses {
        package: package.into(),
        directory: packages.0.join(which).join("harnesses"),
        replaces: vec!["sprocket".into()],
    };
    let layers = [of("synced", "theirs@111111111111"), of("own", "mine@222222222222")];
    let package = |which: &str, label: &str, id: &str| Source::Package {
        package: label.into(),
        path: packages.0.join(which).join("harnesses").join(id),
    };
    let sources = Sources {
        shipped: Some(&shipped.0),
        packages: &layers,
        synced: Some(&synced.0),
        harnesses: Some(&mine.0),
        ..Sources::default()
    };
    let (manifests, warnings) = Manifests::load(&sources);
    assert!(warnings.is_empty(), "{warnings:?}");
    let listing = manifests.listing();
    let listed = |id: &str| listing.iter().find(|listed| listed.agent.id() == id).unwrap();

    let widget = listed("widget");
    assert_eq!(widget.source, package("own", "mine@222222222222", "widget"));
    assert_eq!(widget.shadowed, [package("synced", "theirs@111111111111", "widget")]);
    assert_eq!(
        widget.adapter,
        Some(("Packaged Widget".to_string(), packages.0.join("own/harnesses/widget")))
    );

    let sprocket = listed("sprocket");
    assert_eq!(sprocket.source, Source::Directory(mine.0.join("sprocket")));
    assert_eq!(
        sprocket.shadowed,
        [
            Source::Shipped(shipped.0.join("sprocket")),
            package("own", "mine@222222222222", "sprocket")
        ]
    );
    assert_eq!(listed("gadget").source, Source::Synced(synced.0.join("gadget")));
}

/// A package's harness directory the loader refuses names the package, and says where it can
/// be put right.
#[test]
fn a_refused_package_directory_names_its_package() {
    let packages = Overrides::new(
        "package-refused",
        &[("harnesses/gizmo/manifest.toml", &harness("sprocket", "1"))],
    );
    let layers = [PackageHarnesses {
        package: "widgets@0123456789ab".into(),
        directory: packages.0.join("harnesses"),
        replaces: Vec::new(),
    }];
    let (_, warnings) = Manifests::load(&Sources { packages: &layers, ..Sources::default() });
    let [warning] = warnings.as_slice() else { panic!("{warnings:?}") };
    let said = warning.to_string();
    assert!(said.contains("of the package widgets@0123456789ab"), "{said}");
    assert!(said.contains("zeno pkg update"), "{said}");
}

/// A package's harness takes the place of one of Zeno's own only when the package's
/// `replaces` lists it: otherwise it is ignored, with a warning saying what to add, and Zeno's
/// own stays in use.
#[test]
fn a_package_replaces_zeno_s_own_harness_only_when_it_says_so() {
    let packages = Overrides::new(
        "package-replaces",
        &[
            ("harnesses/codex/manifest.toml", &harness("codex", "1")),
            ("harnesses/widget/manifest.toml", &harness("widget", "1")),
        ],
    );
    let layer = |replaces: Vec<String>| {
        [PackageHarnesses {
            package: "widgets@0123456789ab".into(),
            directory: packages.0.join("harnesses"),
            replaces,
        }]
    };
    let unlisted = layer(Vec::new());
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&extras()),
        packages: &unlisted,
        ..Sources::default()
    });
    let [warning] = warnings.as_slice() else { panic!("{warnings:?}") };
    assert!(!warning.loaded);
    let said = warning.to_string();
    assert!(
        said.contains("replaces = [\"codex\"]") && said.contains("[packages.widgets]"),
        "{said}"
    );
    // What to add is all it says to do: updating or removing the package is not the remedy.
    assert!(said.ends_with("then run `zeno pkg fetch`."), "{said}");
    assert!(!said.contains("pkg update") && !said.contains("pkg remove"), "{said}");
    let [unlisted_layer] = layer(Vec::new());
    let namespaced =
        [PackageHarnesses { package: "alice/widgets@0123456789ab".into(), ..unlisted_layer }];
    let (_, warnings) = Manifests::load(&Sources {
        shipped: Some(&extras()),
        packages: &namespaced,
        ..Sources::default()
    });
    let said = warnings[0].to_string();
    assert!(said.contains("to [packages.\"alice/widgets\"] in config.toml"), "{said}");
    let listing = manifests.listing();
    let source = |id: &str| {
        listing.iter().find(|listed| listed.agent.id() == id).map(|listed| listed.source.clone())
    };
    assert_eq!(source("codex"), Some(shipped_codex()));
    assert!(matches!(source("widget"), Some(Source::Package { .. })));

    let listed = layer(vec!["codex".into()]);
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&extras()),
        packages: &listed,
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    let listed_codex =
        manifests.listing().into_iter().find(|listed| listed.agent.id() == "codex").unwrap();
    assert!(matches!(listed_codex.source, Source::Package { .. }), "{:?}", listed_codex.source);
}

/// A synced directory the loader refuses is one warning naming the synced copy, and tells the
/// reader to fix it on the machine it came from rather than on this one.
#[test]
fn a_refused_synced_directory_says_where_to_correct_it() {
    let synced =
        Overrides::new("synced-refused", &[("gizmo/manifest.toml", &harness("sprocket", "1"))]);
    let (_, warnings) = Manifests::load(&Sources { synced: Some(&synced.0), ..Sources::default() });
    let [warning] = warnings.as_slice() else { panic!("{warnings:?}") };
    assert_eq!(warning.source, Source::Synced(synced.0.join("gizmo")));
    assert!(!warning.loaded);
    let said = warning.to_string();
    assert!(said.contains("the synced harness directory"), "{said}");
    assert!(said.contains("on the machine whose app synced it"), "{said}");
}

#[test]
fn an_override_file_is_over_a_harness_directory_whose_adapter_stays() {
    let (shipped, mine) = both_sprockets("over-directory");
    let overrides =
        Overrides::new("over-directory", &[("sprocket.toml", &harness("sprocket", "3"))]);
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        harnesses: Some(&mine.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    let sprocket = Agent::new("sprocket");
    assert_eq!(
        manifests.source(&sprocket),
        Some(&Source::Override(overrides.0.join("sprocket.toml")))
    );
    let adapter = manifests.adapter_for("sprocket").expect("the directory's adapter stays");
    assert_eq!(
        (adapter.name(), adapter.directory.as_path()),
        ("My Sprocket", mine.0.join("sprocket").as_path())
    );
}

#[test]
fn a_harness_directory_without_an_adapter_leaves_the_one_below_in_place() {
    let (shipped, _) = both_sprockets("no-adapter");
    let mine =
        Overrides::new("no-adapter-mine", &[("sprocket/manifest.toml", &harness("sprocket", "2"))]);
    let (manifests, _) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        harnesses: Some(&mine.0),
        ..Sources::default()
    });
    assert_eq!(
        manifests.adapter_for("sprocket").map(|adapter| adapter.name().to_string()),
        Some("Sprocket".into())
    );
    assert_eq!(
        manifests.source(&Agent::new("sprocket")),
        Some(&Source::Directory(mine.0.join("sprocket")))
    );
}

/// A directory read as though it were among a person's: it replaces the one there by its name,
/// and the adapter kept is the one the loader keeps for that id, whichever layer holds it.
#[test]
fn a_directory_placed_among_a_person_s_is_loaded_as_one_of_them() {
    let (shipped, mine) = both_sprockets("placed");
    let elsewhere = Overrides::new(
        "placed-elsewhere",
        &[("sprocket/manifest.toml", &harness("sprocket", "9"))],
    );
    let placed = elsewhere.0.join("sprocket");
    let read = read_harness_directory(&placed).unwrap();
    let sources =
        Sources { shipped: Some(&shipped.0), harnesses: Some(&mine.0), ..Sources::default() };
    let (manifests, warnings) = Manifests::load_with_directory(&sources, &placed, read.clone());
    assert!(warnings.is_empty(), "{warnings:?}");
    let sprocket = Agent::new("sprocket");
    assert_eq!(manifests.source(&sprocket), Some(&Source::Directory(placed.clone())));
    let adapter = manifests.adapter_for("sprocket").expect("the shipped adapter stays");
    assert_eq!(
        (adapter.name(), adapter.directory.as_path()),
        ("Sprocket", shipped.0.join("sprocket").as_path()),
        "the placed directory replaced the person's one by that name, adapter and all"
    );

    let (alone, _) = Manifests::load_with_directory(&Sources::default(), &placed, read);
    assert_eq!(alone.source(&sprocket), Some(&Source::Directory(placed)));
    assert!(alone.adapter_for("sprocket").is_none());
}

#[test]
fn a_shipped_directory_adapter_is_found_and_a_harness_without_one_has_none() {
    let manifests = shipped_in_checkout();
    assert_eq!(manifests.adapter_for("codex").map(DirectoryAdapter::name), Some("Codex"));
    let unadapted =
        Overrides::new("unadapted", &[("sprocket/manifest.toml", &harness("sprocket", "1"))]);
    let (manifests, _) = harnesses(&unadapted.0);
    assert!(manifests.adapter_for("sprocket").is_none());
}

/// A named pipe where a manifest or an adapter file should be would hold the loader until
/// something wrote to it; the loader refuses it, as anything but a regular file, and goes on.
#[test]
fn a_file_that_is_not_a_regular_file_is_refused_rather_than_waited_on() {
    let mine = Overrides::new(
        "fifo-directories",
        &[
            ("good/manifest.toml", &harness("good", "1")),
            ("piped/notes.txt", ""),
            ("adapted/manifest.toml", &harness("adapted", "1")),
        ],
    );
    let overrides = Overrides::new("fifo-overrides", &[]);
    for fifo in [
        mine.0.join("piped/manifest.toml"),
        mine.0.join("adapted/adapter.toml"),
        overrides.0.join("codex.toml"),
    ] {
        let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: path is a NUL-terminated string that lives across the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0, "{}", fifo.display());
    }
    let (sent, loaded) = std::sync::mpsc::channel();
    let (harnesses, overridden) = (mine.0.clone(), overrides.0.clone());
    std::thread::spawn(move || {
        let _ = sent.send(Manifests::load(&Sources {
            shipped: Some(&extras()),
            harnesses: Some(&harnesses),
            overrides: Some(&overridden),
            ..Sources::default()
        }));
    });
    let (manifests, warnings) = loaded
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the load finished rather than waiting on a pipe");
    assert!(manifests.agent_named("good").is_some());
    assert!(manifests.agent_named("piped").is_none());
    // A FIFO adapter.toml drops only the adapter and keeps detection for the valid manifest.
    assert!(manifests.agent_named("adapted").is_some());
    assert!(manifests.adapter_for("adapted").is_none());
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&shipped_codex()));
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    for warning in &warnings {
        assert!(warning.problem.contains("not a regular file"), "{warning:?}");
    }
}

/// A harness file far larger than any real one is refused before it is read, which the daemon
/// would otherwise do every couple of seconds.
#[test]
fn a_harness_file_over_the_size_limit_is_refused() {
    let padding = "#".repeat(usize::try_from(directory::LARGEST_FILE_BYTES).unwrap());
    let large = format!("{}\n{padding}\n", harness("large", "1"));
    let mine = Overrides::new(
        "large-directories",
        &[("good/manifest.toml", &harness("good", "1")), ("large/manifest.toml", &large)],
    );
    let (manifests, warnings) =
        Manifests::load(&Sources { harnesses: Some(&mine.0), ..Sources::default() });
    assert!(manifests.agent_named("good").is_some());
    assert!(manifests.agent_named("large").is_none());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].problem.contains("larger than 1 MiB"), "{warnings:?}");
}

#[test]
fn a_harness_directory_that_cannot_be_used_leaves_the_others_loading() {
    let escaping = "contract = 1\nname = \"Escape\"\n\n[install]\n\
                    run = [[\"{dir}/../good/manifest.toml\"]]\n";
    let later = adapter("Later").replace("contract = 1", "contract = 2");
    let mine = Overrides::new(
        "bad-directories",
        &[
            ("broken/manifest.toml", "id = "),
            ("empty/notes.txt", ""),
            ("escape/manifest.toml", &harness("escape", "1")),
            ("escape/adapter.toml", escaping),
            ("good/manifest.toml", &harness("good", "1")),
            ("later/manifest.toml", &harness("later", "1")),
            ("later/adapter.toml", &later),
            ("misnamed/manifest.toml", &harness("other", "1")),
        ],
    );
    let (manifests, warnings) =
        Manifests::load(&Sources { harnesses: Some(&mine.0), ..Sources::default() });
    assert!(manifests.agent_named("good").is_some());
    for gone in ["broken", "other"] {
        assert!(manifests.agent_named(gone).is_none(), "{gone} loaded");
    }
    // A broken adapter.toml drops only the adapter and keeps detection.
    for kept in ["escape", "later"] {
        assert!(manifests.agent_named(kept).is_some(), "{kept} lost detection");
        assert!(manifests.adapter_for(kept).is_none(), "{kept} kept a broken adapter");
    }
    let said = |name: &str, expect_loaded: bool| {
        let warning = warnings
            .iter()
            .find(|warning| warning.source == Source::Directory(mine.0.join(name)))
            .unwrap_or_else(|| panic!("no warning for {name}: {warnings:?}"));
        assert_eq!(warning.loaded, expect_loaded, "{name}: {warning:?}");
        warning.problem.clone()
    };
    assert!(said("broken", false).contains("manifest.toml"));
    assert_eq!(said("empty", false), "it has no manifest.toml");
    assert!(said("escape", true).contains("outside its directory"));
    assert!(said("later", true).contains("contract 2"));
    assert!(said("misnamed", false).contains("name it other"));
    assert_eq!(warnings.len(), 5, "{warnings:?}");
}

#[test]
fn keys_an_adapter_file_has_that_this_zeno_does_not_read_are_said_and_left() {
    let newer = adapter("Sprocket") + "[stale]\ncheck = []\n";
    let mine = Overrides::new(
        "unknown-keys",
        &[
            ("sprocket/manifest.toml", &harness("sprocket", "1")),
            ("sprocket/adapter.toml", &newer),
            ("sprocket/README.md", ""),
        ],
    );
    let (manifests, warnings) =
        Manifests::load(&Sources { harnesses: Some(&mine.0), ..Sources::default() });
    assert!(manifests.adapter_for("sprocket").is_some());
    let [warning] = warnings.as_slice() else { panic!("{warnings:?}") };
    assert!(warning.loaded && warning.problem.contains("stale"), "{warning}");
    assert!(warning.to_string().starts_with("Loaded the harness directory"), "{warning}");
}

#[test]
fn reading_one_harness_directory_says_what_loading_says() {
    let mine =
        Overrides::new("one-directory", &[("misnamed/manifest.toml", &harness("other", "1"))]);
    let (_, warnings) =
        Manifests::load(&Sources { harnesses: Some(&mine.0), ..Sources::default() });
    let read = read_harness_directory(&mine.0.join("misnamed")).unwrap_err();
    assert_eq!(warnings[0].problem, read);
}

#[test]
fn a_draft_claims_a_shared_name_as_it_would_once_saved() {
    let claiming = |id: &str| {
        format!(
            "id = \"{id}\"\naliases = [\"runner\"]\n\
             [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"thinking\"]\n"
        )
    };
    let (alpha, zeta) = (claiming("alpha"), claiming("zeta"));
    let installed =
        Overrides::new("draft-installed", &[("alpha.toml", &alpha), ("zeta.toml", &zeta)]);
    let (saved, _) =
        Manifests::load(&Sources { overrides: Some(&installed.0), ..Sources::default() });
    assert_eq!(saved.agent_named("runner"), Some(Agent::new("alpha")));

    let elsewhere = Overrides::new("draft-elsewhere", &[("alpha.toml", &alpha)]);
    let others = Overrides::new("draft-others", &[("zeta.toml", &zeta)]);
    let draft = Draft {
        manifest: Written::parse(&alpha).unwrap(),
        text: &alpha,
        path: &elsewhere.0.join("alpha.toml"),
    };
    let (drafted, _) = Manifests::load_with_draft(
        &Sources { overrides: Some(&others.0), ..Sources::default() },
        draft,
    );
    assert_eq!(drafted.agent_named("runner"), Some(Agent::new("alpha")));
    assert_eq!(
        drafted.source(&Agent::new("alpha")).map(ToString::to_string),
        Some(Source::Override(elsewhere.0.join("alpha.toml")).to_string()),
        "the draft is shown where it was read from"
    );
}

/// A variant of `base` with the id `id`, whose own rule `test` reads `marker` as blocked.
fn variant(id: &str, base: &str, marker: &str) -> String {
    format!(
        "id = \"{id}\"\nextends = \"{base}\"\nversion = \"1\"\nmin_engine_version = 23\n\
         aliases = [\"{id}-cli\"]\n\n\
         [[rules]]\nid = \"test\"\nstate = \"blocked\"\ncontains = [\"{marker}\"]\n\n\
         [[rules]]\nid = \"extra\"\nstate = \"idle\"\ncontains = [\"{id} rests\"]\n"
    )
}

/// `sprocket` as a harness directory with an adapter, and a variant `cog` beside it.
fn sprocket_and_cog(name: &str, cog: &str) -> Overrides {
    let base = harness("sprocket", "1").replace(
        "min_engine_version = 1\n",
        "min_engine_version = 1\naliases = [\"sprock\"]\nscript_paths = [\"sprocket/bin\"]\n",
    );
    Overrides::new(
        name,
        &[
            ("sprocket/manifest.toml", &base),
            ("sprocket/adapter.toml", &adapter("Sprocket")),
            ("sprocket/README.md", ""),
            ("cog/manifest.toml", cog),
        ],
    )
}

fn harnesses(dir: &Path) -> (Manifests, Vec<Warning>) {
    Manifests::load(&Sources { harnesses: Some(dir), ..Sources::default() })
}

#[test]
fn a_variant_reads_its_base_s_rules_with_its_own_in_their_place() {
    let dir = sprocket_and_cog("variant-rules", &variant("cog", "sprocket", "cog waits"));
    let (manifests, warnings) = harnesses(&dir.0);
    assert!(warnings.is_empty(), "{warnings:?}");
    let blocked = detect(&manifests, "cog", "cog waits");
    assert_eq!((blocked.state, blocked.rule.as_deref()), (State::Blocked, Some("test")));
    assert_eq!(detect(&manifests, "cog", "cog rests").state, State::Idle);
    assert_eq!(detect(&manifests, "cog", "sprocket 1").state, State::Idle, "its rule replaced");
    assert_eq!(detect(&manifests, "sprocket", "sprocket 1").state, State::Working);
    assert_eq!(manifests.bases(&Agent::new("cog")), [Agent::new("sprocket")]);
    let text = manifests.text(&Agent::new("cog")).unwrap();
    assert!(!text.contains("extends"), "{text}");
    Manifest::parse(text).expect("the resolved text is a manifest of its own");
}

#[test]
fn a_variant_never_takes_its_base_s_names() {
    let dir = sprocket_and_cog("variant-names", &variant("cog", "sprocket", "cog waits"));
    let (manifests, _) = harnesses(&dir.0);
    assert_eq!(manifests.agent_named("sprock"), Some(Agent::new("sprocket")));
    assert_eq!(manifests.agent_named("cog-cli"), Some(Agent::new("cog")));
    assert_eq!(
        manifests.agent_for_script_path("/opt/sprocket/bin/main.js"),
        Some(Agent::new("sprocket"))
    );
    let listed = manifests.listing().into_iter().find(|listed| listed.agent.id() == "cog");
    let listed = listed.expect("cog is listed");
    assert_eq!(listed.aliases, ["cog-cli"]);
    assert_eq!(listed.extends.as_deref(), Some("sprocket"));
}

#[test]
fn a_variant_has_its_base_s_adapter_unless_it_has_its_own() {
    let dir = sprocket_and_cog("variant-adapter", &variant("cog", "sprocket", "cog waits"));
    let (manifests, _) = harnesses(&dir.0);
    assert_eq!(
        manifests.adapter_for("cog").map(|adapter| adapter.name().to_string()),
        Some("Sprocket".into())
    );
    assert_eq!(manifests.adapters().len(), 1);

    std::fs::write(dir.0.join("cog/adapter.toml"), adapter("Cog")).unwrap();
    std::fs::write(dir.0.join("cog/README.md"), "").unwrap();
    let (manifests, _) = harnesses(&dir.0);
    assert_eq!(
        manifests.adapter_for("cog").map(|adapter| adapter.name().to_string()),
        Some("Cog".into())
    );
}

#[test]
fn a_report_under_a_base_s_name_speaks_for_its_variant_and_not_the_other_way() {
    let dir = sprocket_and_cog("variant-speaks", &variant("cog", "sprocket", "cog waits"));
    let (manifests, _) = harnesses(&dir.0);
    let (cog, sprocket) = (Agent::new("cog"), Agent::new("sprocket"));
    assert!(manifests.speaks_for(&cog, "cog"));
    assert!(manifests.speaks_for(&cog, "sprocket"));
    assert!(manifests.speaks_for(&cog, "sprock"), "a base's alias is its name too");
    assert!(!manifests.speaks_for(&sprocket, "cog"));
    assert!(!manifests.speaks_for(&cog, "codex"));
    assert!(manifests.speaks_for(&Agent::new("gone"), "gone"));
}

#[test]
fn a_variant_of_a_variant_reaches_back_through_both() {
    let dir = sprocket_and_cog("variant-chain", &variant("cog", "sprocket", "cog waits"));
    std::fs::create_dir_all(dir.0.join("gear")).unwrap();
    let gear = variant("gear", "cog", "gear waits").replace("\"extra\"", "\"gear_extra\"");
    std::fs::write(dir.0.join("gear/manifest.toml"), gear).unwrap();
    let (manifests, warnings) = harnesses(&dir.0);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(manifests.bases(&Agent::new("gear")), [Agent::new("cog"), Agent::new("sprocket")]);
    assert_eq!(detect(&manifests, "gear", "cog rests").state, State::Idle);
    assert_eq!(detect(&manifests, "gear", "gear waits").state, State::Blocked);
    assert_eq!(
        manifests.adapter_for("gear").map(|adapter| adapter.name().to_string()),
        Some("Sprocket".into())
    );
}

#[test]
fn a_variant_without_a_usable_base_is_ignored_saying_why() {
    let missing = sprocket_and_cog("variant-missing", &variant("cog", "widget", "cog waits"));
    let (manifests, warnings) = harnesses(&missing.0);
    assert!(manifests.source(&Agent::new("cog")).is_none());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].problem.contains("no manifest Zeno has loaded is for widget"));

    let looped = sprocket_and_cog("variant-loop", &variant("cog", "gear", "cog waits"));
    std::fs::create_dir_all(looped.0.join("gear")).unwrap();
    std::fs::write(looped.0.join("gear/manifest.toml"), variant("gear", "cog", "gear waits"))
        .unwrap();
    let (manifests, warnings) = harnesses(&looped.0);
    assert!(manifests.source(&Agent::new("cog")).is_none());
    assert!(manifests.source(&Agent::new("gear")).is_none());
    assert!(
        warnings.iter().any(|warning| warning.problem.contains("which extends it in turn")),
        "{warnings:?}"
    );

    let broken = sprocket_and_cog(
        "variant-broken",
        &variant("cog", "sprocket", "cog waits").replace("contains", "contain"),
    );
    let (manifests, warnings) = harnesses(&broken.0);
    assert!(manifests.source(&Agent::new("cog")).is_none());
    assert!(warnings[0].problem.contains("laid over its base sprocket"), "{warnings:?}");
}

#[test]
fn an_unusable_variant_leaves_the_manifest_below_it_in_use() {
    let dir = sprocket_and_cog("variant-fallback", &variant("cog", "sprocket", "cog waits"));
    let overrides =
        Overrides::new("variant-fallback-over", &[("cog.toml", &variant("cog", "widget", "x"))]);
    let (manifests, warnings) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(manifests.source(&Agent::new("cog")), Some(&Source::Directory(dir.0.join("cog"))));
    assert_eq!(detect(&manifests, "cog", "cog waits").state, State::Blocked);
}

#[test]
fn a_variant_extends_the_base_in_use_whatever_layer_it_came_from() {
    let dir = sprocket_and_cog("variant-higher", &variant("cog", "sprocket", "cog waits"));
    let overrides = Overrides::new(
        "variant-higher-over",
        &[("sprocket.toml", &harness("sprocket", "2").replace("\"test\"", "\"other\""))],
    );
    let (manifests, warnings) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(detect(&manifests, "cog", "sprocket 2").state, State::Working);
}

#[test]
fn a_change_to_a_base_is_a_change_to_its_variant() {
    let dir = sprocket_and_cog("variant-reload", &variant("cog", "sprocket", "cog waits"));
    let (before, _) = harnesses(&dir.0);
    let (same, _) = harnesses(&dir.0);
    assert!(same.changed_since(&before).is_empty());
    std::fs::write(dir.0.join("sprocket/manifest.toml"), harness("sprocket", "2")).unwrap();
    let (after, _) = harnesses(&dir.0);
    let changed = after.changed_since(&before);
    assert!(changed.contains(&Agent::new("cog")), "{changed:?}");
    assert_eq!(detect(&after, "cog", "sprocket 2").state, State::Idle, "its rule still replaced");
}

#[test]
fn a_draft_variant_is_resolved_as_it_would_be_once_saved() {
    let dir = sprocket_and_cog("variant-draft", &variant("cog", "sprocket", "cog waits"));
    let text = variant("cog", "sprocket", "cog drafts");
    let elsewhere = Overrides::new("variant-draft-file", &[]);
    let path = elsewhere.0.join("cog.toml");
    let draft = Draft { manifest: Written::parse(&text).unwrap(), text: &text, path: &path };
    let (manifests, warnings) = Manifests::load_with_draft(
        &Sources { harnesses: Some(&dir.0), ..Sources::default() },
        draft,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(detect(&manifests, "cog", "cog drafts").state, State::Blocked);
    assert_eq!(manifests.source(&Agent::new("cog")), Some(&Source::Override(path)));
}

/// `names[0]` extends `names[1]`, and so on to the last, which is whole: harness directories,
/// whose order on disk is their names'.
fn chain_of(scratch: &str, names: &[&str]) -> Overrides {
    let files: Vec<(String, String)> = names
        .iter()
        .enumerate()
        .map(|(at, name)| {
            let text = match names.get(at + 1) {
                Some(base) => variant(name, base, &format!("{name} waits"))
                    .replace("\"extra\"", &format!("\"{name}_extra\"")),
                None => harness(name, "1"),
            };
            (format!("{name}/manifest.toml"), text)
        })
        .collect();
    let files: Vec<(&str, &str)> =
        files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    Overrides::new(scratch, &files)
}

#[test]
fn a_chain_of_eight_bases_loads_and_a_ninth_is_refused_in_whichever_order_they_are_read() {
    // Read top first, and bottom first: the result must not depend on it.
    for (test, names) in [
        ("chain-down", ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9"]),
        ("chain-up", ["z9", "z8", "z7", "z6", "z5", "z4", "z3", "z2", "z1", "z0"]),
    ] {
        let dir = chain_of(test, &names);
        let (manifests, warnings) = harnesses(&dir.0);
        let loaded = |name: &str| manifests.source(&Agent::new(name)).is_some();
        assert!(!loaded(names[0]), "{test}: nine bases are refused");
        assert_eq!(warnings.len(), 1, "{test}: {warnings:?}");
        assert!(warnings[0].problem.contains("at most"), "{warnings:?}");
        assert_eq!(manifests.bases(&Agent::new(names[1])).len(), 8, "{test}");
        for name in &names[1..] {
            assert!(loaded(name), "{test}: {name} is dropped");
        }
    }
}

#[test]
fn a_cycle_refuses_the_manifest_that_closes_it_whichever_is_read_first() {
    // An override of codex extends v, and v extends codex: v over the shipped codex is a
    // manifest; the override is the one that makes the loop.
    let dir = Overrides::new("cycle-v", &[("v/manifest.toml", &variant("v", "codex", "v waits"))]);
    let overrides = Overrides::new("cycle-codex", &[("codex.toml", &variant("codex", "v", "x"))]);
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&extras()),
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert_eq!(manifests.source(&Agent::new("codex")), Some(&shipped_codex()));
    assert_eq!(manifests.bases(&Agent::new("v")), [Agent::new("codex")]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].source, Source::Override(overrides.0.join("codex.toml")));
    assert!(warnings[0].problem.contains("extends it in turn"), "{warnings:?}");
}

#[test]
fn a_base_s_id_speaks_for_its_variant_even_where_another_manifest_has_it_as_an_alias() {
    let dir = sprocket_and_cog("variant-alias", &variant("cog", "sprocket", "cog waits"));
    let widget = harness("widget", "1")
        .replace("min_engine_version = 1\n", "min_engine_version = 1\naliases = [\"sprocket\"]\n");
    let overrides = Overrides::new("variant-alias-widget", &[("widget.toml", &widget)]);
    let (manifests, _) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert_eq!(manifests.agent_named("sprocket"), Some(Agent::new("widget")));
    let cog = Agent::new("cog");
    assert!(manifests.speaks_for(&cog, "sprocket"));
    assert!(manifests.speaks_for(&cog, "Sprocket.exe"));
    assert!(!manifests.speaks_for(&cog, "widget"));
}

#[test]
fn a_variant_that_cannot_be_used_lends_its_adapter_to_nobody() {
    let shipped = Overrides::new(
        "variant-adapter-shipped",
        &[
            ("sprocket/manifest.toml", &harness("sprocket", "1")),
            ("sprocket/adapter.toml", &adapter("Sprocket")),
            ("sprocket/README.md", ""),
        ],
    );
    let mine = Overrides::new(
        "variant-adapter-mine",
        &[
            ("sprocket/manifest.toml", &variant("sprocket", "nowhere", "x")),
            ("sprocket/adapter.toml", &adapter("Mine")),
            ("sprocket/README.md", ""),
        ],
    );
    let (manifests, warnings) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        harnesses: Some(&mine.0),
        ..Sources::default()
    });
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(
        manifests.adapter_for("sprocket").map(|adapter| adapter.name().to_string()),
        Some("Sprocket".into())
    );
}

#[test]
fn an_id_that_differs_only_by_an_executable_suffix_is_another_agent() {
    let shipped = Overrides::new(
        "suffix-id-shipped",
        &[("sprocket/manifest.toml", &harness("sprocket", "1"))],
    );
    let overrides =
        Overrides::new("suffix-id", &[("sprocket.exe.toml", &harness("sprocket.exe", "1"))]);
    let (manifests, _) = Manifests::load(&Sources {
        shipped: Some(&shipped.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert_eq!(
        manifests.source(&Agent::new("sprocket")),
        Some(&Source::Shipped(shipped.0.join("sprocket")))
    );
    assert!(manifests.source(&Agent::new("sprocket.exe")).is_some());
}

#[test]
fn one_variant_file_is_resolved_over_the_base_in_use_whichever_file_is_in_use_for_its_id() {
    let dir = sprocket_and_cog("variant-written", &variant("cog", "sprocket", "cog waits"));
    let (manifests, _) = harnesses(&dir.0);
    let written = Written::parse(&variant("cog", "sprocket", "cog drafts")).unwrap();
    let (manifest, bases) = manifests.resolve_written(&written).unwrap();
    assert_eq!(bases, [Agent::new("sprocket")]);
    let screen = |screen| manifest.evaluate(Input { screen, ..Input::default() }).state;
    assert_eq!(screen("cog drafts"), State::Blocked);
    assert_eq!(screen("cog waits"), State::Idle);

    let missing = Written::parse(&variant("cog", "nowhere", "x")).unwrap();
    let problem = manifests.resolve_written(&missing).unwrap_err();
    assert!(problem.contains("no manifest Zeno has loaded is for nowhere"), "{problem}");
    let looping = Written::parse(&variant("sprocket", "cog", "x")).unwrap();
    let problem = manifests.resolve_written(&looping).unwrap_err();
    assert!(problem.contains("extends it in turn"), "{problem}");
}

#[test]
fn an_override_file_over_a_variant_directory_keeps_the_directory_s_adapter() {
    let dir = sprocket_and_cog("variant-under-override", &variant("cog", "sprocket", "cog waits"));
    std::fs::write(dir.0.join("cog/adapter.toml"), adapter("Cog")).unwrap();
    std::fs::write(dir.0.join("cog/README.md"), "").unwrap();
    let overrides =
        Overrides::new("variant-under-override-file", &[("cog.toml", &harness("cog", "2"))]);
    let (manifests, warnings) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        manifests.source(&Agent::new("cog")),
        Some(&Source::Override(overrides.0.join("cog.toml")))
    );
    assert_eq!(
        manifests.adapter_for("cog").map(|adapter| adapter.name().to_string()),
        Some("Cog".into())
    );
}

#[test]
fn a_variant_extends_the_base_that_is_published_when_its_base_s_override_is_refused_later() {
    // zza extends zzd. The overrides of zzc and zzd extend each other: resolving zza on the way
    // takes zzd's override, which zzd's own settling then refuses as a loop.
    let dir = Overrides::new(
        "published-base",
        &[
            ("zza/manifest.toml", &variant("zza", "zzd", "zza waits")),
            ("zzc/manifest.toml", &harness("zzc", "1")),
            ("zzd/manifest.toml", &harness("zzd", "1")),
        ],
    );
    let only_in_override = variant("zzd", "zzc", "zzd waits")
        .replace("id = \"extra\"\nstate = \"idle\"", "id = \"zzd_only\"\nstate = \"working\"");
    let overrides = Overrides::new(
        "published-base-overrides",
        &[("zzc.toml", &variant("zzc", "zzd", "zzc waits")), ("zzd.toml", &only_in_override)],
    );
    let (manifests, _) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    let published = manifests.source(&Agent::new("zzd")).cloned();
    assert_eq!(published, Some(Source::Directory(dir.0.join("zzd"))));
    assert_eq!(detect(&manifests, "zzd", "zzd rests").state, State::Idle);
    assert_eq!(detect(&manifests, "zza", "zzd rests").state, State::Idle, "the refused override");
}

#[test]
fn a_report_naming_another_id_exactly_is_that_agent_s_whatever_it_normalizes_to() {
    let dir = Overrides::new(
        "exact-ids",
        &[
            ("zzbase/manifest.toml", &harness("zzbase", "1")),
            ("zzbase.exe/manifest.toml", &harness("zzbase.exe", "1")),
            ("zzcog/manifest.toml", &variant("zzcog", "zzbase", "zzcog waits")),
        ],
    );
    let (manifests, warnings) = harnesses(&dir.0);
    assert!(warnings.is_empty(), "{warnings:?}");
    let cog = Agent::new("zzcog");
    assert!(manifests.speaks_for(&cog, "zzbase"));
    assert!(!manifests.speaks_for(&cog, "zzbase.exe"));
}

#[test]
fn a_base_named_ambiguously_is_refused_rather_than_guessed() {
    let dir = Overrides::new(
        "ambiguous-base",
        &[
            ("zzbase/manifest.toml", &harness("zzbase", "1")),
            ("zzbase.exe/manifest.toml", &harness("zzbase.exe", "1")),
            ("zzcog/manifest.toml", &variant("zzcog", "ZZBASE", "zzcog waits")),
        ],
    );
    let (manifests, warnings) = harnesses(&dir.0);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].problem.contains("any of zzbase, zzbase.exe"), "{warnings:?}");
    let written = Written::parse(&variant("zzcog", "ZZBASE", "x")).unwrap();
    assert!(manifests.resolve_written(&written).unwrap_err().contains("any of"));
}

#[test]
fn a_long_chain_read_from_its_far_end_stops_at_the_limit() {
    let names: Vec<String> = (0..300).map(|at| format!("c{at:03}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let dir = chain_of("long-chain", &names);
    let (manifests, warnings) = harnesses(&dir.0);
    let loaded = names.iter().filter(|name| manifests.source(&Agent::new(name)).is_some()).count();
    assert_eq!(loaded, extends::MAX_CHAIN + 1, "the root and eight variants over it");
    assert_eq!(warnings.len(), names.len() - loaded);
}

/// A whole manifest for `id` whose rules are the same whatever its id.
fn plain_alike(id: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"1\"\nmin_engine_version = 23\n\n\
         [[rules]]\nid = \"test\"\nstate = \"working\"\ncontains = [\"shared\"]\n"
    )
}

#[test]
fn a_variant_s_bases_are_the_published_ones_even_where_its_rules_come_out_the_same() {
    // zza0 extends zza1, which extends zzd; the overrides of zzc and zzd extend each other over
    // plain manifests with the same rules, so whether zzd's override is in use changes zza1's
    // bases and not its text.
    let dir = Overrides::new(
        "published-lineage",
        &[
            ("zza0/manifest.toml", &variant("zza0", "zza1", "zza0 waits")),
            ("zza1/manifest.toml", &variant("zza1", "zzd", "zza1 waits")),
            ("zzc/manifest.toml", &plain_alike("zzc")),
            ("zzd/manifest.toml", &plain_alike("zzd")),
        ],
    );
    let overrides = Overrides::new(
        "published-lineage-overrides",
        &[("zzc.toml", &variant("zzc", "zzd", "x")), ("zzd.toml", &variant("zzd", "zzc", "y"))],
    );
    let (manifests, _) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    assert!(manifests.bases(&Agent::new("zzd")).is_empty());
    assert_eq!(manifests.bases(&Agent::new("zza0")), [Agent::new("zza1"), Agent::new("zzd")]);
    assert!(!manifests.speaks_for(&Agent::new("zza0"), "zzc"));
}

#[test]
fn cycles_with_lower_candidates_settle_on_one_answer_every_variant_agrees_with() {
    let dir = Overrides::new(
        "alternating",
        &[
            ("zz1c/manifest.toml", &variant("zz1c", "zz4a", "zz1c waits")),
            ("zz2b/manifest.toml", &plain_alike("zz2b")),
            ("zz3d/manifest.toml", &variant("zz3d", "zz4a", "zz3d waits")),
            ("zz4a/manifest.toml", &plain_alike("zz4a")),
        ],
    );
    let own_rule = variant("zz4a", "zz2b", "zz4a waits")
        .replace("id = \"extra\"\nstate = \"idle\"", "id = \"zz4a_only\"\nstate = \"blocked\"");
    let overrides = Overrides::new(
        "alternating-overrides",
        &[
            ("zz2b.toml", &variant("zz2b", "zz3d", "x")),
            ("zz3d.toml", &variant("zz3d", "zz1c", "y")),
            ("zz4a.toml", &own_rule),
        ],
    );
    let (manifests, _) = Manifests::load(&Sources {
        harnesses: Some(&dir.0),
        overrides: Some(&overrides.0),
        ..Sources::default()
    });
    let base = detect(&manifests, "zz4a", "zz4a rests").state;
    assert_eq!(detect(&manifests, "zz1c", "zz4a rests").state, base);
    assert_eq!(manifests.bases(&Agent::new("zz1c")).first(), Some(&Agent::new("zz4a")));
    let base_bases = manifests.bases(&Agent::new("zz4a"));
    assert_eq!(&manifests.bases(&Agent::new("zz1c"))[1..], base_bases);
}

#[test]
fn an_unusable_id_still_makes_a_base_name_ambiguous_for_one_file_too() {
    let dir = Overrides::new(
        "ambiguous-unusable",
        &[
            ("zzbase/manifest.toml", &harness("zzbase", "1")),
            ("zzbase.exe/manifest.toml", &variant("zzbase.exe", "nowhere", "x")),
            ("zzcog/manifest.toml", &variant("zzcog", "ZZBASE", "zzcog waits")),
        ],
    );
    let (manifests, warnings) = harnesses(&dir.0);
    assert!(warnings.iter().any(|warning| warning.problem.contains("any of")), "{warnings:?}");
    assert!(manifests.source(&Agent::new("zzcog")).is_none());
    let written = Written::parse(&variant("zzcog", "ZZBASE", "x")).unwrap();
    assert!(manifests.resolve_written(&written).unwrap_err().contains("any of"));
}
