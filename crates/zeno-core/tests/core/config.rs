//! What a config file means. Cases and their reasoning live in corpus/conformance/config.json.
//!
//! A case's file is a list of lines rather than one string with escapes in it, because a
//! reviewer has to be able to see the TOML they are judging (`docs/testing.md`: cases are
//! text files a reviewer can read).

use crate::support::backend::describe_daemon;
use conformance::Conformance;
use serde_json::{Value, json};
use zeno_core::attention::Notifications;
use zeno_core::callsigns::CallsignSettings;
use zeno_core::canvas::CanvasPolicyMode;
use zeno_core::config::{self, GivenUp, RefusedSection, ReleaseTrack, TakenBy};
use zeno_core::input::{Action, Bindings, Chord, Modifiers};
use zeno_core::link_latency::SshLatency;
use zeno_core::telemetry::TelemetrySettings;

#[test]
fn keymap_accepts_an_argument_binding_beside_the_actions_ordinary_chord() {
    let config = config::parse(
        r#"
        [[daemon]]
        id = "build"
        host = "build-host"

        [keymap]
        "core.split_down" = "cmd+d"

        [[keymap.bindings]]
        action = "split_down"
        chord = "cmd+shift+d"
        args = { machine = "build" }

        [[keymap.bindings]]
        action = "notes.open"
        chord = "cmd+shift+n"
        args = { page = { day = 2026-12-25, tags = ["draft", "review"] } }
        "#,
    )
    .unwrap();
    assert!(config.refused_sections.is_empty(), "{:?}", config.refused_sections);
    assert_eq!(config.bindings.chord(Action::SplitDown), Chord::parse("cmd+d").ok());
    let [bound, plugin] = config.bindings.argument_bindings() else {
        panic!("expected two bindings")
    };
    assert_eq!(bound.action, "core.split_down");
    assert_eq!(bound.chord, Chord::parse("cmd+shift+d").unwrap());
    assert_eq!(bound.args["machine"], "build");
    assert_eq!(plugin.action, "notes.open");
    assert_eq!(plugin.args["page"], json!({"day": "2026-12-25", "tags": ["draft", "review"]}));
}

#[test]
fn argument_binding_refusals_name_both_chords_or_the_rejected_argument() {
    for (file, expected) in [
        (
            "[keymap]\ncore.split_down = 'cmd+d'\n[[keymap.bindings]]\naction='notes.new'\nchord='Super+KeyD'",
            ["core.split_down", "block 1 for notes.new", "same chord"],
        ),
        (
            "[[keymap.bindings]]\naction='notes.new'\nchord='cmd+d'\n[[keymap.bindings]]\naction='notes.old'\nchord='cmd+d'",
            ["block 1 for notes.new", "block 2 for notes.old", "cmd+d"],
        ),
        (
            "[text]\n'cmd+d' = 'hi'\n[[keymap.bindings]]\naction='notes.new'\nchord='cmd+d'",
            ["[text]", "block 1 for notes.new", "cmd+d"],
        ),
        (
            "[[keymap.bindings]]\naction='split_down'\nchord='cmd+d'\nargs={host='a'}",
            ["core.split_down", "`host`", "`machine`"],
        ),
        (
            "[[keymap.bindings]]\naction='core.split_down'\nchord='cmd+d'\nargs={machine='missing'}",
            ["core.split_down", "missing", "[[daemon]]"],
        ),
    ] {
        let config = config::parse(file).unwrap();
        let [refused] = config.refused_sections.as_slice() else { panic!("{file} was accepted") };
        assert_eq!(refused.section, "keymap");
        for needle in expected {
            assert!(refused.detail.contains(needle), "{needle:?} in {}", refused.detail);
        }
    }
    let global = config::parse(
        "[[global_keymap.bindings]]\naction='core.split_down'\nchord='ctrl+d'\nargs={machine='build'}",
    )
    .unwrap_err();
    assert!(
        global.contains("[global_keymap]") && global.contains("[[keymap.bindings]]"),
        "{global}"
    );
}

/// The refusal says where the bad chord is and ends each of its sentences.
#[test]
fn a_chord_zeno_cannot_read_is_refused_by_the_line_that_holds_it() {
    let binding = |chord| format!("[[keymap.bindings]]\naction = 'notes.new'\nchord = '{chord}'");
    for (file, expected) in [
        (
            binding(""),
            "[[keymap.bindings]] block 1 has an empty chord. None of [keymap] was applied.",
        ),
        (
            binding("cmd+shift"),
            "the config file binds `[[keymap.bindings]] block 1 for notes.new` to `cmd+shift`, \
             which Zeno cannot read: `cmd+shift` is modifiers with no key. None of [keymap] was \
             applied.",
        ),
        (
            "[keymap]\n'notes.new' = 'cmd+shift'".to_string(),
            "the config file binds `notes.new` to `cmd+shift`, which Zeno cannot read: \
             `cmd+shift` is modifiers with no key. None of [keymap] was applied.",
        ),
        (
            "[text]\n'' = 'hi'".to_string(),
            "the config file's [text] has a chord `` which Zeno cannot read: the chord is empty. \
             None of [text] was applied.",
        ),
    ] {
        let config = config::parse(&file).unwrap();
        let [refused] = config.refused_sections.as_slice() else { panic!("{file} was accepted") };
        assert_eq!(refused.detail, expected, "{file}");
    }
}

#[test]
fn global_keymap_uses_the_same_action_ids_as_keymap() {
    assert!(config::parse("").unwrap().global_keymap.is_empty());
    let parsed = config::parse(
        r#"
        [keymap]
        notepad.toggle = "ctrl+opt+n"
        core.new_tab = "ctrl+opt+f4"
        [global_keymap]
        "core.split_right" = "Control+Alt+F4"
        notepad.toggle = "ctrl+opt+n"
        core.toggle_quick_terminal = "ctrl+space"
        notepad.clear = ""
        "#,
    )
    .unwrap();
    assert_eq!(parsed.global_keymap.len(), 3);
    for (action, chord) in [
        ("core.split_right", "ctrl+opt+f4"),
        ("notepad.toggle", "ctrl+opt+n"),
        ("core.toggle_quick_terminal", "ctrl+space"),
    ] {
        assert_eq!(parsed.global_keymap[action], Chord::parse(chord).unwrap());
    }
    assert_eq!(
        parsed.bindings.chord(Action::NewTab),
        Some(parsed.global_keymap["core.split_right"])
    );
    assert!(!parsed.global_keymap.contains_key("notepad.clear"));
}

#[test]
fn global_keymap_refuses_invalid_actions_values_and_chords() {
    for (line, detail) in [
        ("core.split_right = true", "must be a string"),
        ("core.split_right = 'ctrl+unknown'", "not a key Zeno knows"),
        ("core.split_right = 'shift+a'", "requires Command, Control, or Option"),
        ("core.split_right = 'ctrl+F24'", "no virtual key"),
        ("core.split_right = 'ctrl'", "modifiers with no key"),
        ("core.missing_action = 'ctrl+a'", "core.missing_action"),
        ("write_scrollback_file = 'ctrl+a'", "Ghostty"),
        ("split_right = 'ctrl+a'", "needs the `core.` prefix"),
        ("'bad.plugin.action' = 'ctrl+a'", "needs an action ID"),
    ] {
        let refusal = config::parse(&format!("[global_keymap]\n{line}")).unwrap_err();
        assert!(refusal.contains("[global_keymap]") && refusal.contains(detail), "{refusal}");
    }
    assert!(config::parse("global_keymap = 'ctrl+a'").unwrap_err().contains("must be a table"));
}

#[test]
fn global_keymap_rejects_duplicate_actions_and_chords() {
    let duplicate =
        config::parse("[global_keymap]\ncore.split_right = 'ctrl+a'\n'core.split_right' = ''")
            .unwrap_err();
    assert!(duplicate.contains("names `core.split_right` twice"), "{duplicate}");
    let clash = config::parse(
        "[global_keymap]\ncore.split_right = 'ctrl+opt+a'\nnotepad.toggle = 'ALT+Control+KeyA'",
    )
    .unwrap_err();
    for detail in ["same chord", "core.split_right", "notepad.toggle"] {
        assert!(clash.contains(detail), "{clash}");
    }
    let quick_terminal = config::parse(
        "[global_keymap]\ncore.toggle_quick_terminal = 'ctrl+space'\n\
         [quick_terminal]\nglobal_hotkey = 'Control+Space'",
    )
    .unwrap_err();
    for detail in
        ["[quick_terminal] global_hotkey", "[global_keymap]", "core.toggle_quick_terminal"]
    {
        assert!(quick_terminal.contains(detail), "{quick_terminal}");
    }
}

#[test]
fn pane_animation_defaults_and_overrides() {
    use config::{PaneAnimation, PaneAnimationStyle};

    let defaults = PaneAnimation { style: PaneAnimationStyle::Push, push_ms: 200, bloom_ms: 100 };
    assert_eq!(config::parse("").unwrap().animation, defaults);
    assert_eq!(
        config::parse("[animation]\nstyle = 'bloom'\nbloom_ms = 350").unwrap().animation,
        PaneAnimation { style: PaneAnimationStyle::Bloom, bloom_ms: 350, ..defaults }
    );
    assert_eq!(
        config::parse("[animation]\nstyle = 'instant'\npush_ms = 0").unwrap().animation,
        PaneAnimation { style: PaneAnimationStyle::Instant, push_ms: 0, ..defaults }
    );
}

#[test]
fn invalid_animation_fields_name_the_problem() {
    for (line, field) in [
        ("style = 'bounce'", "style"),
        ("style = true", "style"),
        ("push_ms = -1", "push_ms"),
        ("push_ms = 4294967296", "push_ms"),
        ("bloom_ms = 0.5", "bloom_ms"),
        ("bloom_ms = '100'", "bloom_ms"),
        ("duration_ms = 400", "duration_ms"),
    ] {
        let refusal = config::parse(&format!("[animation]\n{line}")).unwrap_err();
        assert!(refusal.contains(field) && refusal.contains("animation"), "{refusal}");
    }
}

#[test]
fn invalid_schedule_fields_name_the_problem() {
    let valid = "[[schedule]]\nid = 'nightly'\ncron = '0 3 * * *'\ncommand = ['run']\n";
    for (text, field) in [
        (valid.replace("nightly", ".hidden"), "id"),
        (valid.replace("0 3 * * *", "* * * *"), "cron"),
        (valid.replace("['run']", "[]"), "command"),
        (format!("{valid}daemon = 'local'\ndaemons = ['local']\n"), "daemon"),
        (format!("{valid}daemons = []\n"), "daemon"),
        (format!("{valid}daemon = 'unknown'\n"), "unknown"),
        (format!("{valid}catch_up = '24'\n"), "catch_up"),
        (format!("{valid}enabled = 'no'\n"), "enabled"),
        (format!("{valid}cwd = 'relative'\n"), "cwd"),
        (format!("{valid}{valid}"), "nightly"),
    ] {
        let refusal = config::parse(&text).unwrap_err();
        assert!(refusal.contains(field), "{refusal}");
    }
}

mod includes {
    use std::fs;
    use std::path::PathBuf;

    use zeno_core::config::{self, Read, ReadError, Surroundings};

    struct Files(PathBuf);

    impl Files {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("zeno-config-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self) -> Read {
            config::read(
                &self.0.join("config.toml"),
                &Surroundings { home: Some(&self.0), ..Surroundings::default() },
            )
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn refusal(read: Read) -> String {
        match read.config {
            Err(ReadError::Refused(detail)) => detail,
            other => panic!("expected a config refusal, got {other:?}"),
        }
    }

    #[test]
    fn keymap_argument_bindings_can_name_a_machine_from_another_file() {
        let files = Files::new("keymap-machine");
        files.write("config.toml", "include=['keymap.toml', 'machines.toml']");
        files.write(
            "keymap.toml",
            "[[keymap.bindings]]\naction='split_down'\nchord='cmd+d'\nargs={machine='build'}",
        );
        files.write("machines.toml", "[[daemon]]\nid='build'\nhost='build.example.net'");
        let config = files.read().config.unwrap();
        assert_eq!(config.bindings.argument_bindings()[0].args["machine"], "build");

        files.write("machines.toml", "[[daemon]]\nid='other'\nhost='other.example.net'");
        let detail = refusal(files.read());
        assert!(detail.contains("keymap.toml") && detail.contains("machine `build`"), "{detail}");
    }

    #[test]
    fn keymap_argument_bindings_in_a_later_file_replace_the_whole_list() {
        let files = Files::new("keymap-arguments");
        files.write(
            "base.toml",
            "[keymap]\ncore.split_down = 'cmd+s'\n\
             [[keymap.bindings]]\naction='notes.base'\nchord='cmd+d'\nargs={note='base'}",
        );
        files.write(
            "config.toml",
            "include=['base.toml']\n\
             [[keymap.bindings]]\naction='notes.local'\nchord='cmd+d'\nargs={note='local'}",
        );
        let config = files.read().config.unwrap();
        assert!(config.refused_sections.is_empty(), "{:?}", config.refused_sections);
        assert_eq!(
            config.bindings.chord(zeno_core::input::Action::SplitDown),
            zeno_core::input::Chord::parse("cmd+s").ok(),
        );
        let [binding] = config.bindings.argument_bindings() else { panic!("expected one binding") };
        assert_eq!(binding.action, "notes.local");
        assert_eq!(binding.args["note"], "local");
    }

    #[test]
    fn global_keymap_includes_override_by_action_and_check_merged_chords() {
        let files = Files::new("global-keymap");
        files.write("base.toml", "[global_keymap]\nnotepad.toggle = 'ctrl+opt+n'");
        files.write(
            "config.toml",
            "include = ['base.toml']\n[global_keymap]\n'notepad.toggle' = ''\n\
             core.new_tab = 'ctrl+opt+n'",
        );
        let parsed = files.read().config.unwrap();
        assert_eq!(parsed.global_keymap.len(), 1);
        assert!(parsed.global_keymap.contains_key("core.new_tab"));

        files.write(
            "config.toml",
            "include = ['base.toml']\n[global_keymap]\ncore.new_tab = 'ctrl+opt+n'",
        );
        assert!(refusal(files.read()).contains("same chord"));

        files.write(
            "config.toml",
            "include = ['base.toml']\n[quick_terminal]\nglobal_hotkey = 'ctrl+opt+n'",
        );
        assert!(refusal(files.read()).contains("[quick_terminal] global_hotkey"));
    }

    #[test]
    fn included_link_rules_keep_their_file_and_can_be_replaced_as_a_list() {
        let files = Files::new("links");
        let first = "[[links]]\npattern = 'first'\nurl = 'https://docs.example/$0'\n";
        files.write("config.toml", "include = ['links.toml']\n");
        files.write("links.toml", first);
        let config = files.read().config.unwrap();
        assert_eq!(config.links[0].rule.pattern, "first");
        assert!(config.links[0].label().ends_with("/links.toml"));

        let second = first.replace("first", "second");
        files.write("config.toml", &format!("include = ['links.toml']\n{second}"));
        let config = files.read().config.unwrap();
        assert_eq!(config.links.len(), 1);
        assert_eq!(config.links[0].rule.pattern, "second");
        assert!(config.links[0].label().ends_with("/config.toml"));

        files.write("links.toml", &first.replace("docs.example", "$1"));
        let problem = refusal(files.read());
        assert!(problem.contains("links.toml") && problem.contains("[[links]] rule 1"));
        assert!(!problem.contains("https://$1"));
    }

    #[test]
    fn a_schedule_replaces_the_whole_entry_and_can_target_a_daemon_in_another_file() {
        let files = Files::new("schedules");
        files.write(
            "schedules.toml",
            "[[schedule]]\nid = 'nightly'\ncron = '0 1 * * *'\ncommand = ['old']\n\
             cwd = '~/old'\n[[schedule]]\nid = 'remote'\ncron = '0 2 * * *'\n\
             command = ['run']\ndaemon = 'build'\n",
        );
        files.write(
            "config.toml",
            "include = ['schedules.toml']\n[[daemon]]\nid = 'build'\nhost = 'builder'\n\
             [[schedule]]\nid = 'nightly'\ncron = '0 3 * * *'\ncommand = ['new']\nenabled = false\n",
        );
        let config = files.read().config.unwrap();
        let [nightly, remote] = config.schedules.as_slice() else {
            panic!("{:?}", config.schedules)
        };
        assert_eq!(nightly.id, "nightly");
        assert_eq!(nightly.command, ["new"]);
        assert!(!nightly.enabled);
        assert_eq!(nightly.cwd, None);
        assert_eq!(nightly.catch_up_ms, 0);
        assert_eq!(nightly.daemons, ["local"]);
        assert_eq!(remote.daemons, ["build"]);

        files.write(
            "schedules.toml",
            "[[schedule]]\nid = 'nightly'\ncron = 'never'\ncommand = ['old']\n",
        );
        let refusal = refusal(files.read());
        assert!(refusal.contains("schedules.toml") && refusal.contains("cron"), "{refusal}");
    }

    #[test]
    fn nested_includes_apply_before_the_file_that_names_them() {
        let files = Files::new("precedence");
        files.write(
            "config.toml",
            "include = [\"layers/shared.toml\", \"~/local.toml\", \"?missing.toml\"]\n\
             [font]\nsize = 17\n",
        );
        files.write(
            "layers/shared.toml",
            "include = [\"base.toml\"]\n[font]\nfamily = \"Shared\"\nsize = 14\n\
             [shell]\nignore_commands = [\"old\"]\n",
        );
        files.write(
            "layers/base.toml",
            "theme = \"./colors.toml\"\n[font]\nfamily = \"Base\"\nsize = 13\n\
             [packages.example]\nsource = \"https://example.com/example.git\"\n\
             commit = \"0123456789abcdef0123456789abcdef01234567\"\n",
        );
        files.write("layers/colors.toml", "[colors]\nbackground = \"#123456\"\n");
        files.write(
            "local.toml",
            "[font]\nfamily = \"Local\"\n[shell]\nignore_commands = [\"new\"]\n\
             [packages.example]\nauto_update = true\n",
        );
        let read = files.read();
        assert!(read.watched_paths.contains(&files.0.join("layers/colors.toml")));
        let config = read.config.unwrap();
        assert_eq!(config.appearance.font.family.as_deref(), Some("Local"));
        assert_eq!(config.appearance.font.size, Some(17.0));
        assert_eq!(config.appearance.colors.background.unwrap().to_string(), "#123456");
        assert_eq!(config.panes.shell.ignore_commands, ["new"]);
        assert!(config.packages[0].auto_update);
        assert_eq!(config.packages[0].source, "https://example.com/example.git");
    }

    #[test]
    fn a_config_says_how_many_files_it_is_made_of_and_whether_its_theme_is_the_persons() {
        let files = Files::new("made-of");
        files.write("config.toml", "theme = \"tokyo-night\"\n");
        let alone = files.read().config.unwrap();
        assert_eq!((alone.include_count, alone.theme_custom), (0, false));

        files.write("config.toml", "include = [\"one.toml\"]\n[telemetry]\nretain_days = 30\n");
        files.write("one.toml", "include = [\"two.toml\"]\ntheme = \"./mine.toml\"\n");
        files.write("two.toml", "[telemetry]\nretain_days = 60\nmax_disk_mb = 8\n");
        files.write("mine.toml", "[colors]\nbackground = \"#123456\"\n");
        let layered = files.read().config.unwrap();
        assert_eq!((layered.include_count, layered.theme_custom), (2, true));
        let telemetry = layered.telemetry;
        assert_eq!((telemetry.retain_days, telemetry.max_disk_mb), (30, 8));
    }

    #[test]
    fn glob_order_and_the_keyed_arrays_keep_the_first_position() {
        let files = Files::new("glob");
        files.write("config.toml", "include = [\"layers/*.toml\"]\n");
        files.write("layers/._10-shared.toml", "not TOML");
        files.write(
            "layers/20-local.toml",
            "[[daemon]]\nid = \"second\"\nhost = \"new\"\n\
             [[directory]]\npath = \"~/work\"\nplugins.compaction.enabled = false\n",
        );
        files.write(
            "layers/10-shared.toml",
            "[[daemon]]\nid = \"first\"\nhost = \"first\"\n\
             [[daemon]]\nid = \"second\"\nhost = \"old\"\n\
             [[daemon]]\nid = \"third\"\nhost = \"third\"\n\
             [[directory]]\npath = \"~/work/\"\nplugins.compaction.compact_at = 80\n\
             [[directory]]\npath = \"~/other\"\nplugins.compaction.enabled = true\n",
        );
        let read = files.read();
        assert!(read.watched_paths.contains(&files.0.join("layers")));
        let config = read.config.unwrap();
        let names: Vec<_> = config.daemons.iter().map(|daemon| daemon.id.as_str()).collect();
        assert_eq!(names, ["first", "second", "third"]);
        assert!(matches!(
            &config.daemons[1].endpoint,
            zeno_core::composition::Endpoint::Ssh { host, .. } if host == "new"
        ));
        let settings: serde_json::Value =
            serde_json::from_str(&config.panes.plugin_settings).unwrap();
        assert_eq!(settings["directory"][0]["path"], "~/work");
        assert_eq!(
            settings["directory"][0]["plugins"]["compaction"],
            serde_json::json!({"enabled": false})
        );
        assert_eq!(settings["directory"][1]["path"], "~/other");
        files.write("config.toml", "include = [\"layers/.*.toml\"]\n");
        assert!(refusal(files.read()).contains("._10-shared.toml"));
    }

    #[test]
    fn a_binding_override_can_use_a_different_spelling() {
        let files = Files::new("binding-spellings");
        files.write(
            "base.toml",
            "[keymap]\n\"core.zoom\" = \"cmd+shift+z\"\n[text]\n\"shift+enter\" = \"base\"\n",
        );
        files.write(
            "config.toml",
            "include = [\"base.toml\"]\n[keymap]\ncore.zoom = \"cmd+shift+x\"\n\
             [text]\n\"SHIFT+ENTER\" = \"local\"\n",
        );
        let config = files.read().config.unwrap();
        assert_eq!(config.input.text.into_values().collect::<Vec<_>>(), [b"local".to_vec()]);
        let zoom = config.bindings.chord(zeno_core::input::Action::Zoom);
        assert_eq!(zoom, Some(zeno_core::input::Chord::parse("cmd+shift+x").unwrap()));
    }

    #[test]
    fn missing_optional_paths_watch_the_nearest_existing_directory() {
        let files = Files::new("missing");
        files.write("config.toml", "include = [\"?local/deep/one.toml\", \"?glob/deep/*.toml\"]\n");
        fs::create_dir(files.0.join("glob")).unwrap();
        fs::create_dir(files.0.join("local")).unwrap();
        let read = files.read();
        assert!(read.watched_paths.contains(&files.0.join("glob")));
        assert!(read.watched_paths.contains(&files.0.join("local")));
        read.config.unwrap();

        files.write("glob/deep/bad.toml", "[font\n");
        let bad = files.read();
        assert!(bad.watched_paths.contains(&files.0.join("glob/deep/bad.toml")));
        let detail = refusal(bad);
        assert!(detail.contains("bad.toml") && detail.contains("line 1, column"), "{detail}");

        files.write("config.toml", "include = [\"local/deep/one.toml\"]\n");
        let required = files.read();
        assert!(required.watched_paths.contains(&files.0.join("local")));
        assert!(refusal(required).contains("one.toml"));
    }

    #[test]
    fn validates_each_file_and_names_the_sources_of_merged_chord_conflicts() {
        let files = Files::new("validation");
        files
            .write("config.toml", "include = [\"bad.toml\", \"second.toml\"]\n[font]\nsize = 15\n");
        files.write("bad.toml", "[font]\nsize = \"large\"\n");
        let detail = refusal(files.read());
        assert!(detail.contains("bad.toml") && detail.contains("size"), "{detail}");

        files.write("bad.toml", "[font]\nszie = 11\n");
        let detail = refusal(files.read());
        assert!(detail.contains("bad.toml") && detail.contains("szie"), "{detail}");

        files.write("bad.toml", "[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
        files.write("second.toml", "[text]\n\"cmd+shift+z\" = \"z\"\n");
        let detail = refusal(files.read());
        for expected in ["bad.toml", "second.toml", "cmd+shift+z", "[keymap]", "[text]"] {
            assert!(detail.contains(expected), "{detail}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn canonical_cycle_names_the_chain() {
        let files = Files::new("cycle");
        files.write("config.toml", "include = [\"one.toml\"]\n");
        files.write("one.toml", "include = [\"alias.toml\"]\n");
        std::os::unix::fs::symlink("config.toml", files.0.join("alias.toml")).unwrap();
        let read = files.read();
        assert!(read.watched_paths.contains(&files.0.join("alias.toml")));
        let detail = refusal(read);
        assert!(
            detail.contains("cycle") && detail.contains("one.toml") && detail.contains(" -> "),
            "{detail}"
        );
    }

    #[test]
    fn include_limits_count_depth_and_files_separately() {
        let files = Files::new("limits");
        files.write("config.toml", "include = [\"1.toml\"]\n");
        for number in 1..8 {
            files.write(
                &format!("{number}.toml"),
                &format!("include = [\"{}.toml\"]\n", number + 1),
            );
        }
        files.write("8.toml", "");
        files.read().config.unwrap();
        files.write("8.toml", "include = [\"9.toml\"]\n");
        files.write("9.toml", "");
        assert!(refusal(files.read()).contains("nesting exceeds 8"));

        for number in 0..64 {
            files.write(&format!("many/{number:02}.toml"), "");
        }
        files.write("config.toml", "include = [\"many/*.toml\"]\n");
        files.read().config.unwrap();
        files.write("many/64.toml", "");
        assert!(refusal(files.read()).contains("more than 64 files"));
    }
}

/// The knobs a file set, as lines, leaving out the ones it left alone.
///
/// Exact equality against the default, which is what is wanted: the question is whether the
/// file named this key at all, and a file that wrote the default value did name it. A
/// tolerance here would hide a case asserting a multiplier a hair off the one it meant.
#[allow(clippy::float_cmp)]
fn feel(feel: &config::Feel) -> Vec<String> {
    let mut set = Vec::new();
    if let Some(step) = feel.resize_step {
        set.push(format!("resize_step={step}"));
    }
    if feel.scroll_multiplier != config::Feel::default().scroll_multiplier {
        set.push(format!("scroll_multiplier={}", feel.scroll_multiplier));
    }
    if feel.hide_pointer_while_typing {
        set.push("hide_pointer_while_typing=true".to_string());
    }
    set
}

/// What a file said about how Zeno should look, spelled the way the file spells it.
///
/// Only what was named, on the same terms as [`feel`]: a case about a font family should not
/// have to state the default theme's colours, which it says nothing about.
/// The values are the parsed ones written back out, so a case pins what Zeno understood -
/// `#ABCDEF` read as `#abcdef` is the parser working, and `hollow` surviving as `hollow` is
/// what proves the shell is handed Zeno's word rather than a renderer's.
fn appearance(appearance: &config::Appearance) -> Vec<String> {
    let mut set = Vec::new();

    if let Some(family) = &appearance.font.family {
        set.push(format!("font.family={family}"));
    }
    if let Some(size) = appearance.font.size {
        set.push(format!("font.size={size}"));
    }

    let colors = &appearance.colors;
    let shipped = config::Appearance::default().colors;
    for (name, color, default) in [
        ("background", colors.background, shipped.background),
        ("foreground", colors.foreground, shipped.foreground),
        ("cursor", colors.cursor, shipped.cursor),
        ("cursor_text", colors.cursor_text, shipped.cursor_text),
        ("selection_background", colors.selection_background, shipped.selection_background),
        ("selection_foreground", colors.selection_foreground, shipped.selection_foreground),
        ("bold", colors.bold, shipped.bold),
        ("divider", colors.divider, shipped.divider),
        ("focus_ring", colors.focus_ring, shipped.focus_ring),
        ("agent_working", colors.agents.working, shipped.agents.working),
        ("agent_blocked", colors.agents.blocked, shipped.agents.blocked),
        ("agent_waiting", colors.agents.waiting, shipped.agents.waiting),
        ("agent_done", colors.agents.done, shipped.agents.done),
        ("agent_idle", colors.agents.idle, shipped.agents.idle),
        ("agent_unknown", colors.agents.unknown, shipped.agents.unknown),
        ("context_empty", colors.context_empty, shipped.context_empty),
        ("context_full", colors.context_full, shipped.context_full),
    ] {
        if let Some(color) = color.filter(|_| color != default) {
            set.push(format!("colors.{name}={color}"));
        }
    }
    if let Some(palette) = &colors.palette
        && colors.palette != shipped.palette
    {
        // One line rather than sixteen, because a case about a palette is about the set.
        let entries: Vec<String> = palette.iter().map(ToString::to_string).collect();
        set.push(format!("colors.palette={}", entries.join(" ")));
    }

    if let Some(style) = appearance.cursor.style {
        set.push(format!("cursor.style={}", style.as_str()));
    }
    if let Some(blink) = appearance.cursor.blink {
        set.push(format!("cursor.blink={blink}"));
    }
    if let Some(padding) = appearance.pane_padding {
        set.push(format!("pane_padding={padding}"));
    }
    for (daemon, color) in &appearance.machine_colors {
        set.push(format!("daemon.{daemon}.color={color}"));
    }

    set
}

/// Which agent states a file said were worth interrupting somebody for.
///
/// Only what the file moved, on the same terms as [`appearance`]: every key here defaults to
/// on except the mute, so a case that names none is a case about something else.
fn notifications(notifications: Notifications) -> Vec<String> {
    let shipped = Notifications::default();
    let mut set = Vec::new();
    for (name, said, default) in [
        ("blocked", notifications.blocked, shipped.blocked),
        ("programs", notifications.programs, shipped.programs),
        ("messages", notifications.messages, shipped.messages),
        ("done", notifications.done, shipped.done),
        ("muted", notifications.muted, shipped.muted),
    ] {
        if said != default {
            set.push(format!("{name}={said}"));
        }
    }
    set
}

fn ssh_latency(limits: SshLatency) -> Vec<String> {
    if limits == SshLatency::default() {
        return Vec::new();
    }
    vec![
        format!("warn_above={:?}", limits.warn_above),
        format!("clear_below={:?}", limits.clear_below),
        format!("measure_every={:?}", limits.measure_every),
    ]
}

fn plugin_ui(limits: &zeno_core::overlay::Limits) -> Vec<String> {
    if *limits == zeno_core::overlay::Limits::default() {
        return Vec::new();
    }
    vec![
        format!("allow_spotlight={}", limits.allow_spotlight),
        format!("stack_gap_pt={}", limits.stack_gap_pt),
        format!("max_stack_height_pct={}", limits.max_stack_height_pct),
        format!("max_window_coverage_pct={}", limits.max_window_coverage_pct),
        format!("max_overlays_per_publisher={}", limits.max_overlays_per_publisher),
        format!("max_card_bytes={}", limits.max_card_bytes),
        format!("max_updates_per_second={}", limits.max_updates_per_second),
        format!("link_preview_delay_ms={}", limits.link_preview_delay_ms),
    ]
}

fn message_banners(banners: config::MessageBanners) -> Vec<String> {
    if banners == config::MessageBanners::default() {
        return Vec::new();
    }
    vec![format!("position={}", banners.position.name()), format!("inset_pt={}", banners.inset_pt)]
}

fn telemetry(settings: TelemetrySettings) -> Vec<String> {
    if settings == TelemetrySettings::default() {
        return Vec::new();
    }
    vec![
        format!("enabled={}", settings.enabled),
        format!("retain_days={}", settings.retain_days),
        format!("max_disk_mb={}", settings.max_disk_mb),
    ]
}

/// What a file said a pane should be, on the same terms as [`appearance`].
///
/// Written back out rather than echoed, so a case pins what Zeno understood: `non_login`
/// surviving as `non_login` is what proves the daemon is handed Zeno's word for it.
fn panes(panes: &config::Panes) -> Vec<String> {
    let mut set = Vec::new();
    if let Some(bytes) = panes.scrollback_bytes {
        set.push(format!("scrollback_bytes={bytes}"));
    }
    if let Some(command) = &panes.shell.command {
        set.push(format!("shell.command={command}"));
    }
    if panes.shell.mode != config::ShellMode::default() {
        set.push(format!("shell.mode={}", panes.shell.mode.as_str()));
    }
    for (key, value) in [
        ("ssh_env", panes.shell.ssh_env),
        ("ssh_terminfo", panes.shell.ssh_terminfo),
        ("sudo", panes.shell.sudo),
    ] {
        if let Some(value) = value {
            set.push(format!("shell.{key}={value}"));
        }
    }
    if let Some(seconds) = panes.shell.command_done_after_seconds {
        set.push(format!("shell.command_done_after_seconds={seconds}"));
    }
    if !panes.shell.ignore_commands.is_empty() {
        set.push(format!("shell.ignore_commands={}", panes.shell.ignore_commands.join(",")));
    }
    if !panes.clipboard_write.allowed() {
        set.push("clipboard_write=deny".to_string());
    }
    if !panes.name_sessions {
        set.push("name_sessions=false".to_string());
    }
    if !panes.resume_agents {
        set.push("resume_agents=false".to_string());
    }
    if !panes.persist_scrollback {
        set.push("persist_scrollback=false".to_string());
    }
    if !panes.plugin_settings.is_empty() {
        set.push(format!("plugin_settings={}", panes.plugin_settings));
    }
    set
}

fn describe_given_up(given_up: GivenUp) -> String {
    let taken_by = match given_up.taken_by {
        TakenBy::Text => "[text]",
        TakenBy::Action(action) => action.as_str(),
        TakenBy::PluginAction => "plugin action",
    };
    format!("{}={} to {taken_by}", given_up.action.as_str(), spell(given_up.chord))
}

fn refused_section(refused: &RefusedSection) -> Value {
    json!({ "section": refused.section, "detail": refused.detail })
}

#[test]
fn config_conformance() {
    let corpus = Conformance::load("config.json");

    let ran = corpus.run(|given| {
        let text = file(given);
        Ok(match config::parse(&text) {
            Ok(parsed) => conformance::fields([
                (
                    "daemons",
                    Some(json!(parsed.daemons.iter().map(describe_daemon).collect::<Vec<_>>())),
                ),
                // What the file changed, rather than every binding in every case. A keymap is
                // partial by design, so what a case is about is the difference.
                ("keymap", Some(json!(rebound(&parsed.bindings)))),
                ("option_as_alt", Some(json!(parsed.input.option_as_alt.as_str()))),
                // The bytes, not the string, because deciding exactly what reaches a pane is
                // the whole of what this setting is for. A case expecting "\n" would pass on
                // a parser that sent the two characters backslash and n.
                (
                    "text",
                    Some(json!(
                        parsed
                            .input
                            .text
                            .iter()
                            .map(|(binding, bytes)| {
                                format!(
                                    "{}={}",
                                    spell(Chord::new(binding.key, binding.modifiers)),
                                    conformance::hex(bytes),
                                )
                            })
                            .collect::<Vec<_>>()
                    )),
                ),
                // Only when a default gave its chord up, which almost no file makes happen.
                (
                    "given_up",
                    Some(json!(
                        parsed.given_up.iter().copied().map(describe_given_up).collect::<Vec<_>>()
                    ))
                    .filter(|given_up| given_up != &json!([])),
                ),
                // Only what the file set, so the two dozen cases about daemons and keymaps do
                // not each carry two knobs and a dozen colours they say nothing about.
                ("feel", Some(json!(feel(&parsed.feel))).filter(|set| set != &json!([]))),
                (
                    "appearance",
                    Some(json!(appearance(&parsed.appearance))).filter(|set| set != &json!([])),
                ),
                ("panes", Some(json!(panes(&parsed.panes))).filter(|set| set != &json!([]))),
                ("human_name", parsed.human_name.as_ref().map(|name| json!(name))),
                (
                    "callsigns",
                    (parsed.callsigns != CallsignSettings::default()).then(|| {
                        json!({ "add": parsed.callsigns.add, "exclude": parsed.callsigns.exclude })
                    }),
                ),
                (
                    "release_track",
                    (parsed.release_track != ReleaseTrack::default())
                        .then(|| json!(parsed.release_track.name())),
                ),
                ("sync_harnesses", parsed.sync_harnesses.then_some(json!(true))),
                (
                    "refresh_adapters_at_launch",
                    parsed.refresh_adapters_at_launch.then_some(json!(true)),
                ),
                (
                    "notifications",
                    Some(json!(notifications(parsed.notifications)))
                        .filter(|set| set != &json!([])),
                ),
                (
                    "ssh_latency",
                    Some(json!(ssh_latency(parsed.ssh_latency))).filter(|set| set != &json!([])),
                ),
                (
                    "plugin_ui",
                    Some(json!(plugin_ui(&parsed.plugin_ui))).filter(|set| set != &json!([])),
                ),
                (
                    "message_banners",
                    Some(json!(message_banners(parsed.message_banners)))
                        .filter(|set| set != &json!([])),
                ),
                (
                    "telemetry",
                    Some(json!(telemetry(parsed.telemetry))).filter(|set| set != &json!([])),
                ),
                (
                    "packages",
                    Some(json!(parsed.packages.iter().map(package).collect::<Vec<_>>()))
                        .filter(|set| set != &json!([])),
                ),
                // Only when a block was refused on its own, with the rest of the file applied.
                (
                    "refused_sections",
                    Some(json!(
                        parsed.refused_sections.iter().map(refused_section).collect::<Vec<_>>()
                    ))
                    .filter(|set| set != &json!([])),
                ),
            ]),
            // The refusal itself, not a code. Whether the sentence names the key somebody
            // mistyped is the whole of what this file is protecting, and a taxonomy of error
            // kinds would let the wording rot while every case still passed.
            Err(refusal) => json!({ "refused": refusal }),
        })
    });
    assert!(ran > 0, "the config corpus ran no cases, which passes without proving anything");
}

/// Native rather than a case, because half of what it asserts is written by the TOML parser.
///
/// Pinning the parser's own wording in the corpus would make a routine dependency bump look
/// like a behavior change, and eliding it would leave the case asserting nothing. What
/// Zeno owns here is that the file is refused whole, that the sentence says what that
/// costs, and that the parser's account of which line went wrong is carried through rather
/// than swallowed.
#[test]
fn malformed_toml_is_refused_with_the_parser_s_account_of_it() {
    let refusal = config::parse("[[daemon]]\nid = \"local").expect_err("this file is not TOML");

    assert!(refusal.contains("not valid TOML"), "{refusal}");
    assert!(refusal.contains("none of it was applied"), "{refusal}");
    assert!(
        refusal.contains("The parser says:") && refusal.len() > "The parser says:".len() + 40,
        "the parser's own message is what names the line, and it did not survive: {refusal}"
    );
}

/// Turning a step into the share of a region the daemon moves a divider by.
///
/// Native rather than a corpus case: the corpus judges what a config file *means*, and this is
/// arithmetic done later, on measurements no config file contains. Pinning it here keeps the
/// numbers beside the rule they came from.
///
/// The numbers matter more than they look. Every one of these used to answer in cells, which
/// the daemon read as a share and clamped, so a step of one and a step of ten both moved half
/// the pane - the whole key had one behaviour. A test that asserts the share is small is what
/// says the units agree.
#[test]
fn a_step_in_points_is_the_share_of_the_region_it_covers() {
    let step = config::ResizeStep::Points(150);

    // A cell is roughly 8 points wide and 17 tall, which is the asymmetry two units exist for:
    // one number in points crosses about as much screen either way, where one number in cells
    // does not. 150 points is about nineteen columns of 8, so 152 of an 800-point region.
    assert_eq!(step.fraction(Some(8.0), Some(800.0)), Some(0.19));
    // The same 150 points is about nine rows of 17, so 153 of a 510-point region.
    assert_eq!(step.fraction(Some(17.0), Some(510.0)), Some(0.3));
}

#[test]
fn a_step_in_cells_is_the_share_those_cells_cover() {
    let step = config::ResizeStep::Cells(4);

    // Four cells of 8 points is 32 points, which is a tenth of a 320-point region.
    assert_eq!(step.fraction(Some(8.0), Some(320.0)), Some(0.1));
    // The same four cells is a smaller share of a wider region, which is the point of a
    // distance: it covers the same amount of screen whatever else is on it.
    assert_eq!(step.fraction(Some(8.0), Some(640.0)), Some(0.05));
}

#[test]
fn a_step_too_small_to_cross_a_cell_still_moves_one() {
    // Rounding alone would answer zero, which reaches the seam as proto3's unset and silently
    // becomes the daemon's own step - a chord that looks broken rather than small.
    assert_eq!(config::ResizeStep::Points(3).fraction(Some(17.0), Some(170.0)), Some(0.1));
}

#[test]
fn a_step_larger_than_the_region_is_left_for_the_daemon_to_refuse() {
    // Not capped here. How far a divider may travel is the backend's own rule, and a second
    // limit invented on this side would disagree with it invisibly.
    assert_eq!(config::ResizeStep::Cells(100).fraction(Some(8.0), Some(400.0)), Some(2.0));
}

#[test]
fn a_step_with_nothing_to_divide_by_has_no_answer() {
    // The caller is expected to fall back to the daemon's own step and say so. Inventing a
    // number here would be wrong by whatever the font and the window happen to be.
    let step = config::ResizeStep::Points(150);
    assert_eq!(step.fraction(None, Some(800.0)), None, "no cell measured");
    assert_eq!(step.fraction(Some(8.0), None), None, "no region measured");
    assert_eq!(step.fraction(Some(0.0), Some(800.0)), None, "a cell of no width");
    assert_eq!(step.fraction(Some(8.0), Some(0.0)), None, "a region of no width");
    assert_eq!(step.fraction(Some(f32::NAN), Some(800.0)), None);
    assert_eq!(step.fraction(Some(8.0), Some(f32::NAN)), None);

    // A step in cells needs both measurements too, which it did not when it answered in cells.
    // Worth pinning: it is the one behaviour this change takes away.
    assert_eq!(config::ResizeStep::Cells(4).fraction(None, Some(800.0)), None);
}

/// The bindings this file moved, spelled `action=chord` in bit order.
///
/// Against the defaults rather than in full, because a case listing fifteen unchanged
/// bindings buries the one it is about.
fn rebound(bindings: &Bindings) -> Vec<String> {
    let defaults = Bindings::default();
    let mut changed = Vec::new();
    for action in Action::ALL {
        let now = bindings.chord(action);
        if now == defaults.chord(action) {
            continue;
        }
        changed.push(match now {
            Some(chord) => format!("{}={}", action.as_str(), spell(chord)),
            None => format!("{}=(unbound)", action.as_str()),
        });
    }
    changed
}

fn spell(chord: Chord) -> String {
    let mut spelled: Vec<&str> = Modifiers::ALL_NAMES
        .into_iter()
        .filter(|(_, bit)| Modifiers::CHORD.contains(*bit) && chord.modifiers.contains(*bit))
        .map(|(name, _)| name)
        .collect();
    spelled.push(chord.key.as_str());
    spelled.join("+")
}

fn file(given: &Value) -> String {
    given
        .get("file")
        .and_then(Value::as_array)
        .map(|lines| lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

#[test]
fn ssh_configuration_rejects_names_and_paths_the_daemon_cannot_use() {
    for (name, socket, detail) in [
        ("Work PC", "/tmp/work.sock", "cannot name an SSH machine"),
        ("work-pc", "relative.sock", "needs an absolute path"),
    ] {
        let text = format!("[[daemon]]\nid = {name:?}\nhost = \"work\"\nsocket = {socket:?}\n");
        let error = config::parse(&text).unwrap_err();
        assert!(error.contains(detail), "{error}");
    }
}
#[test]
fn theme_colors_are_a_base_for_explicit_config_keys() {
    let config = config::parse(
        r##"
        theme = "catppuccin-mocha"
        [colors]
        foreground = "#eeeeee"
        [chrome.sidebar]
        accent = "#00abcd"
        "##,
    )
    .unwrap();
    let appearance = config.appearance;
    assert_eq!(appearance.colors.background.unwrap().to_string(), "#1e1e2e");
    assert_eq!(appearance.colors.foreground.unwrap().to_string(), "#eeeeee");
    assert_eq!(appearance.colors.palette.unwrap()[1].to_string(), "#f38ba8");
    assert_eq!(appearance.chrome.sidebar.background.unwrap().to_string(), "#181825");
    assert_eq!(appearance.chrome.sidebar.accent.unwrap().to_string(), "#00abcd");
    assert_eq!(appearance.chrome.surface.accent.unwrap().to_string(), "#cba6f7");
    assert_eq!(appearance.chrome.header.text, None);
}

#[test]
fn built_in_themes_parse_and_an_empty_config_gets_tokyo_night() {
    assert_eq!(
        config::BUILT_IN_THEMES,
        [
            "tokyo-night",
            "onedark-pro",
            "catppuccin-mocha",
            "gruvbox-dark",
            "rose-pine",
            "catppuccin-latte"
        ]
    );
    for name in config::BUILT_IN_THEMES {
        let config = config::parse(&format!("theme = {name:?}")).unwrap();
        assert!(config.appearance.colors.palette.is_some(), "{name}");
    }
    let empty = config::parse("").unwrap();
    assert_eq!(empty, config::parse("theme = \"tokyo-night\"").unwrap());
    assert_eq!(empty, config::Config::default(), "a run with no file looks like an empty one");
    assert_eq!(empty.appearance.colors.background.unwrap().to_string(), "#1a1b26");
    assert_eq!(empty.appearance.chrome.sidebar.background.unwrap().to_string(), "#16161e");
    let rose_pine = config::parse("theme = \"rose-pine\"").unwrap().appearance;
    assert_eq!(rose_pine.colors.background.unwrap().to_string(), "#191724");
    assert_eq!(rose_pine.chrome.sidebar.background.unwrap().to_string(), "#151320");

    let one = config::parse("[colors]\nforeground = \"#eeeeee\"").unwrap().appearance.colors;
    assert_eq!(one.foreground.unwrap().to_string(), "#eeeeee");
    assert_eq!(one.background, empty.appearance.colors.background);
}

#[test]
fn a_theme_says_whether_the_window_is_dark_until_the_config_repaints_it() {
    let dark = |file: &str| config::parse(file).unwrap().appearance.dark;
    for name in config::BUILT_IN_THEMES {
        let expected = match name {
            "catppuccin-latte" => Some(false),
            _ => Some(true),
        };
        assert_eq!(dark(&format!("theme = {name:?}")), expected, "{name}");
    }
    assert_eq!(dark(""), Some(true));
    assert_eq!(dark("[colors]\nforeground = \"#000000\""), Some(true));
    assert_eq!(dark("[colors]\nbackground = \"#ffffff\""), None);
    assert_eq!(dark("[chrome.sidebar]\nbackground = \"#ffffff\""), None);
    assert_eq!(dark("[chrome.sidebar]\naccent = \"#ffffff\""), Some(true));
}

#[test]
fn an_empty_theme_leaves_the_renderer_colors_unset() {
    let appearance = config::parse_with_theme("theme = \"empty\"", |_| {
        Ok(config::ThemeFile::new("empty.toml".into(), String::new()))
    })
    .unwrap()
    .appearance;
    assert_eq!(appearance.colors, config::Colors::default());
    assert_eq!(appearance.chrome, config::ChromeColors::default());
}

#[test]
fn a_config_override_does_not_hide_an_invalid_theme_key() {
    let config = "theme = \"example\"\n[colors]\nforeground = \"#ffffff\"";
    let error = config::parse_with_theme(config, |_| {
        Ok(config::ThemeFile::new(
            "example.toml".into(),
            "[colors]\nforeground = \"invalid\"".into(),
        ))
    })
    .unwrap_err();
    assert!(error.contains("example.toml") && error.contains("foreground"), "{error}");
}

fn package(spec: &zeno_core::packages::PackageSpec) -> Value {
    json!({
        "name": spec.name,
        "source": spec.source,
        "path": spec.path,
        "commit": spec.commit,
        "branch": spec.branch,
        "auto_update": spec.auto_update,
    })
}

#[test]
fn plugin_actions_share_binding_conflicts_with_core_actions() {
    let config = config::parse("[keymap]\nwake.snooze = \"cmd+d\"\n").expect("a plugin chord");
    let plugin = config.bindings.plugins().next().expect("the named plugin action");
    assert_eq!(plugin.0, "wake.snooze");
    assert!(config.bindings.chord(Action::SplitRight).is_none());

    let collision = "[keymap]\nwake.snooze = \"cmd+d\"\ncore.split_right = \"cmd+d\"\n";
    assert!(keymap_refusal(collision).contains("binds both"));

    let old_prefix = "[keymap]\n\"action:wake.snooze\" = \"cmd+d\"\n";
    assert!(keymap_refusal(old_prefix).contains("removed `action:` prefix"));

    let bare_core = "[keymap]\nsplit_right = \"cmd+d\"\n";
    assert!(keymap_refusal(bare_core).contains("core.split_right"));
}

/// Why `text`'s `[keymap]` was refused, while the rest of it applied.
fn keymap_refusal(text: &str) -> String {
    let config = config::parse(text).expect("a refused [keymap] leaves the file applying");
    match config.refused_sections.as_slice() {
        [refused] if refused.section == "keymap" => refused.detail.clone(),
        other => panic!("expected [keymap] alone to be refused, got {other:?}"),
    }
}

/// A person starts from these. One line of `[keymap]` that Zeno refuses drops the whole table, so
/// an example it refuses takes away the shortcuts of whoever copies it.
#[test]
fn every_example_in_the_documentation_applies() {
    // Examples of other files, a theme among them, and one that includes files a test does not have.
    let others = ["[[meta]]", "[meta]", "[[rules]]", "include = "];
    let mut checked = 0;
    for (name, text) in [
        ("README.md", include_str!("../../../../README.md")),
        ("docs/configuration.md", include_str!("../../../../docs/configuration.md")),
    ] {
        for example in
            text.split("\n```toml\n").skip(1).filter_map(|rest| rest.split("\n```").next())
        {
            if others.iter().any(|other| example.starts_with(other)) {
                continue;
            }
            let whole = if example.contains("\"devenv\"") && !example.contains("[[daemon]]") {
                format!("{example}\n[[daemon]]\nid = \"devenv\"\nhost = \"devenv\"\n")
            } else {
                example.to_string()
            };
            let config = config::parse(&whole)
                .unwrap_or_else(|refusal| panic!("{name}: {refusal}\n\n{example}"));
            let refused = &config.refused_sections;
            assert!(refused.is_empty(), "{name}: {refused:?}\n\n{example}");
            checked += 1;
        }
    }
    assert!(checked > 10, "only {checked} examples were found");
}

/// Upgrading over a renamed action used to refuse the whole file, and every SSH machine in it
/// with it: a window came up with its remote panes gone over one stale line.
#[test]
fn a_refused_keymap_keeps_the_daemons_and_the_rest_of_the_file() {
    let text = "option_as_alt = \"left\"\n\n\
                [[daemon]]\nid = \"devenv\"\nhost = \"devenv\"\n\n\
                [keymap]\nsplit_left = \"cmd+shift+l\"\ncore.zoom = \"cmd+shift+z\"\n";
    let config = config::parse(text).expect("the file applies without its [keymap]");

    assert_eq!(config.daemons.len(), 1);
    assert_eq!(config.input.option_as_alt.as_str(), "leftOnly");
    assert_eq!(config.bindings, Bindings::default(), "every action keeps its default chord");
    assert!(keymap_refusal(text).contains("needs the `core.` prefix"));
}

#[test]
fn a_refused_text_block_keeps_the_keymap() {
    let text = "[text]\n\"cmd+wat\" = \"x\"\n\n[keymap]\ncore.zoom = \"cmd+shift+z\"\n";
    let config = config::parse(text).expect("the file applies without its [text]");

    assert!(config.input.text.is_empty());
    assert_eq!(rebound(&config.bindings), ["zoom=shift+super+KeyZ"]);
    let [refused] = config.refused_sections.as_slice() else {
        panic!("{:?}", config.refused_sections)
    };
    assert_eq!(refused.section, "text");
    assert!(refused.detail.contains("None of [text] was applied"), "{}", refused.detail);
}

#[test]
fn an_action_is_named_by_a_quoted_key_or_a_nested_one_but_not_both() {
    let quoted = config::parse("[keymap]\n\"core.split_left\" = \"cmd+shift+l\"\n").unwrap();
    let nested = config::parse("[keymap]\ncore.split_left = \"cmd+shift+l\"\n").unwrap();
    assert!(quoted.refused_sections.is_empty() && nested.refused_sections.is_empty());
    assert_eq!(quoted.bindings, nested.bindings);
    assert_eq!(rebound(&quoted.bindings), ["split_left=shift+super+KeyL"]);

    let both = "[keymap]\n\"core.split_left\" = \"cmd+shift+l\"\ncore.split_left = \"cmd+l\"\n";
    assert!(keymap_refusal(both).contains("names `core.split_left` twice"));
}

/// A plugin setting is checked against the plugins installed where the file is read: a key the
/// plugin's `plugin.toml` does not declare, or a plugin that is not there, refuses the file as an
/// unknown key does, and every plugin takes `enabled`.
#[test]
fn a_plugin_setting_nobody_reads_is_refused() {
    use zeno_core::plugin_code::{Declared, Installed, declared};
    let (name, settings) = declared(
        "name = \"compaction\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\n[settings]\n\
         compact_at = { type = \"percent\", optional = true }\n",
    )
    .expect("the manifest is read");
    let installed = Installed::from([(name, settings), ("user".to_string(), Declared::AnyKey)]);
    let check = |file: &str| {
        let parsed = config::parse(file).expect("the file parses");
        config::check_plugin_settings(&parsed.panes.plugin_settings, &installed)
    };
    assert_eq!(check("[plugins.compaction]\ncompact_at = 80\nenabled = true\n"), Ok(()));
    assert_eq!(check("[plugins.user]\nanything = \"goes\"\n"), Ok(()), "init.lua's own");
    let typo = check("[[directory]]\npath = \"/w\"\nplugins.compaction.compactat = 80\n");
    assert!(typo.as_ref().is_err_and(|why| why.contains("\"compactat\"")), "{typo:?}");
    let missing = check("[plugins.tidy]\nenabled = false\n");
    assert!(missing.as_ref().is_err_and(|why| why.contains("not installed")), "{missing:?}");
    let enabled = check("[harness.claude]\nplugins.compaction.enabled = \"no\"\n");
    assert!(enabled.as_ref().is_err_and(|why| why.contains("true or false")), "{enabled:?}");
    assert_eq!(check("[plugins.compaction]\ncompact_at = \"none\"\n"), Ok(()), "off");
    for wrong in ["101", "\"80%\""] {
        let refused = check(&format!("[plugins.compaction]\ncompact_at = {wrong}\n"));
        assert!(
            refused.as_ref().is_err_and(|why| why.contains("a number from 0 to 100, or \"none\"")),
            "{wrong}: {refused:?}"
        );
    }
}

#[test]
fn a_plugin_string_list_setting_accepts_only_arrays_of_strings() {
    use zeno_core::plugin_code::{Installed, declared};
    let manifest = include_str!("../../../../plugins/conversation/plugin.toml");
    let (name, settings) = declared(manifest).unwrap();
    let installed = Installed::from([(name, settings)]);
    let check = |value: &str| {
        let parsed = config::parse(&format!("[plugins.conversation]\nring = {value}\n")).unwrap();
        config::check_plugin_settings(&parsed.panes.plugin_settings, &installed)
    };
    assert_eq!(check("[]"), Ok(()));
    assert_eq!(check("['*', '@human']"), Ok(()));
    for value in ["'@human'", "['@human', 1]", "[['@human']]", "[{ who = '@human' }]"] {
        let error = check(value).unwrap_err();
        assert!(error.contains("a list of strings"), "{error}");
    }
}

#[test]
fn root_scoped_plugin_settings_are_refused_per_harness_and_per_directory() {
    use zeno_core::plugin_code::{Installed, declared};
    let (name, settings) = declared(
        "name = \"stalls\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\n[settings]\n\
         after = { type = \"duration\", default = \"2m\", scope = \"root\" }\n\
         long_block_after = { type = \"duration\", default = \"2h\" }\n",
    )
    .expect("the manifest is read");
    let installed = Installed::from([(name, settings)]);
    let check = |file: &str| {
        let parsed = config::parse(file).expect("the file parses");
        config::check_plugin_settings(&parsed.panes.plugin_settings, &installed)
    };
    assert_eq!(check("[plugins.stalls]\nafter = \"5m\"\n"), Ok(()));
    assert_eq!(check("[harness.claude]\nplugins.stalls.long_block_after = \"1h\"\n"), Ok(()));
    let per_harness = check("[harness.claude]\nplugins.stalls.after = \"5m\"\n").unwrap_err();
    assert!(per_harness.contains("[plugins.stalls] after"), "{per_harness}");
    let per_dir =
        check("[[directory]]\npath = \"/w\"\nplugins.stalls.after = \"5m\"\n").unwrap_err();
    assert!(per_dir.contains("[plugins.stalls] after"), "{per_dir}");
}

#[test]
fn spawn_cap_applies_globally_and_travels_with_plugin_settings() {
    let parsed =
        config::parse("[plugins]\nmax_spawns = 5\n[plugins.fixture]\nenabled = true\n").unwrap();
    let pushed: Value = serde_json::from_str(&parsed.panes.plugin_settings).unwrap();
    assert_eq!(pushed, json!({"max_spawns": 5, "plugins": {"fixture": {"enabled": true}}}));
    for value in ["-1", "4294967296", "'8'"] {
        let error = config::parse(&format!("[plugins]\nmax_spawns = {value}\n")).unwrap_err();
        assert!(error.contains("max_spawns"), "{error}");
    }
    assert!(config::parse("[harness.claude.plugins]\nmax_spawns = 5\n").is_err());
}

#[test]
fn the_limits_of_typed_panes_travel_together_with_plugin_settings() {
    let parsed = config::parse(
        "[lua]\nmemory_mib = 8\npane_memory_mib = 4\n\
         [plugins]\npane_fields_kib = 128\nmax_typed_panes = 0\n",
    )
    .unwrap();
    let pushed: Value = serde_json::from_str(&parsed.panes.plugin_settings).unwrap();
    let limits = json!({ "memory_mib": 4, "fields_kib": 128, "max_panes": 0 });
    assert_eq!(pushed, json!({ "lua": { "memory_mib": 8 }, "pane_limits": limits, "plugins": {} }));
    for wrong in [
        "[lua]\npane_memory_mib = 0",
        "[plugins]\npane_fields_kib = 0",
        "[plugins]\nmax_typed_panes = 1001",
        "[plugins]\nmax_typed_panes = '3'",
    ] {
        let error = config::parse(wrong).unwrap_err();
        assert!(error.contains(wrong.split(&['\n', ' '][..]).nth(1).unwrap()), "{error}");
    }
}

#[test]
fn plugin_threads_and_list_memory_apply_globally_and_travel_with_plugin_settings() {
    for (key, most) in [("threads", 64), ("pane_lists_mib", 1024)] {
        let parsed = config::parse(&format!("[plugins]\n{key} = 3\n")).unwrap();
        let pushed: Value = serde_json::from_str(&parsed.panes.plugin_settings).unwrap();
        assert_eq!(pushed, json!({key: 3, "plugins": {}}));
        for value in ["0".to_string(), (most + 1).to_string(), "'3'".to_string()] {
            let error = config::parse(&format!("[plugins]\n{key} = {value}\n")).unwrap_err();
            assert!(error.contains(&format!("`plugins.{key}`")), "{error}");
        }
        assert!(config::parse(&format!("[harness.claude.plugins]\n{key} = 3\n")).is_err());
    }
}

/// The app reads a `plugin.toml` as the daemon does. A plugin whose manifest the daemon will not
/// load is kept as unreadable, with the daemon's words, and a setting for it does not refuse the
/// rest of the file: the plugin is not loaded either way, and `zeno plugin list` says why.
#[test]
fn a_setting_for_a_plugin_whose_manifest_does_not_read_does_not_refuse_the_file() {
    use zeno_core::plugin_code::{Declared, Installed, declared};
    use zeno_core::plugin_manifest::Manifest;
    let broken = "name = \"tidy\"\napi = \"0.3\"\nauthor = \"me\"\n\n[settings]\n\
                  every = { type = \"duration\", default = \"1h\" }\n";
    let daemon = Manifest::parse(broken).unwrap_err();
    let (name, read) = declared(broken).expect("its name reads");
    assert_eq!(read, Declared::Unreadable(daemon));
    let installed = Installed::from([(name, read)]);
    let check = |file: &str| {
        let parsed = config::parse(file).expect("the file parses");
        config::check_plugin_settings(&parsed.panes.plugin_settings, &installed)
    };
    assert_eq!(check("[plugins.tidy]\nevery = \"2h\"\n"), Ok(()));
    assert_eq!(check("[plugins.tidy]\nenabled = false\n"), Ok(()));
}

#[test]
fn canvas_policy_defaults_to_unrestricted_and_takes_only_its_three_values() {
    assert_eq!(config::parse("").unwrap().canvas_policy, CanvasPolicyMode::Unrestricted);
    for mode in CanvasPolicyMode::ALL {
        let file = format!("canvas_policy = \"{}\"\n", mode.name());
        assert_eq!(config::parse(&file).unwrap().canvas_policy, mode, "{file}");
    }
    for wrong in ["canvas_policy = \"lockdown\"\n", "canvas_policy = false\n"] {
        let refused = config::parse(wrong).unwrap_err();
        assert!(refused.contains("`canvas_policy`"), "{wrong}: {refused}");
        assert!(refused.contains("\"no-scripts\""), "{wrong}: {refused}");
    }
}

/// The key `canvas_policy` replaced is refused whatever it says, and the refusal names the key
/// to write: its `true` meant scripts without the network, which is no longer the default.
#[test]
fn canvas_scripts_is_refused_with_the_key_that_replaced_it() {
    for retired in ["canvas_scripts = true\n", "canvas_scripts = false\n"] {
        let refused = config::parse(retired).unwrap_err();
        assert!(refused.contains("`canvas_scripts`"), "{retired}: {refused}");
        assert!(refused.contains("`canvas_policy = \"no-scripts\"`"), "{retired}: {refused}");
        assert!(refused.contains("`canvas_policy = \"offline\"`"), "{retired}: {refused}");
    }
    let both = config::parse("canvas_scripts = false\ncanvas_policy = \"offline\"\n");
    assert!(both.unwrap_err().contains("replaced by `canvas_policy`"));
}

/// A key that was replaced has a refusal of its own, so neither the list of keys nor the guess at
/// a misspelling may send anybody to it.
#[test]
fn the_keys_listed_for_an_unknown_one_are_all_ones_zeno_reads() {
    for typed in ["canvas_script", "numbered_chord", "fonts"] {
        let refused = config::parse(&format!("{typed} = true\n")).unwrap_err();
        assert!(refused.contains("Known keys here: "), "{refused}");
        for retired in ["canvas_scripts", "numbered_chords"] {
            assert!(!refused.contains(retired), "{typed} offers `{retired}`: {refused}");
        }
    }
}

#[test]
fn open_urls_defaults_to_allow_and_refuses_unknown_values() {
    assert_eq!(config::parse("").unwrap().open_urls, config::OpenUrls::Allow);
    assert_eq!(
        config::parse("open_urls = \"allow\"\n").unwrap().open_urls,
        config::OpenUrls::Allow
    );
    assert_eq!(config::parse("open_urls = \"deny\"\n").unwrap().open_urls, config::OpenUrls::Deny);
    for wrong in ["open_urls = \"ask\"\n", "open_urls = false\n"] {
        let refused = config::parse(wrong).unwrap_err();
        assert!(refused.contains("`open_urls`"), "{wrong}: {refused}");
    }
}
