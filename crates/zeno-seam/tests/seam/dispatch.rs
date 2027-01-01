//! What the seam does with what it is handed.
//!
//! The FFI shim is deliberately too thin to hold behavior, so this is where the seam's
//! behavior gets asserted - with no linker, no shell, and no window in the picture.
//!
//! The theme running through these: a seam that answers nothing is indistinguishable from
//! a core that has died, and the shell reacts to those very differently. So every case
//! here is about the answer coming back, including the cases where the answer is no.

use prost::Message;
use zeno::dispatch;
use zeno::proto::{LogRecord, Request, Response, Startup, request, response};

fn answer(request: &Request) -> Response {
    Response::decode(dispatch(&request.encode_to_vec()).as_slice()).expect("a response decodes")
}

fn failure(response: &Response) -> &str {
    match response.payload.as_ref() {
        Some(response::Payload::Failure(failure)) => &failure.reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn is_ok(response: &Response) -> bool {
    matches!(response.payload, Some(response::Payload::Ok(_)))
}

#[test]
fn a_startup_with_no_log_path_is_accepted_rather_than_refused() {
    let _turn = zeno::testing::fresh_session();
    // The release default. Logging off is a choice, not a failure, and a seam that
    // reported it as one would put an error in every release run's stderr.
    let response = answer(&Request::new(request::Payload::Startup(Startup::default())));

    assert!(is_ok(&response), "{response:?}");
}

#[test]
fn a_log_path_that_cannot_be_opened_says_what_it_costs() {
    let _turn = zeno::testing::fresh_session();
    let response = answer(&Request::new(request::Payload::Startup(Startup {
        log_path: "/nonexistent-directory-for-a-test/zeno.jsonl".to_string(),
        ..Startup::default()
    })));

    let reason = failure(&response);
    // Named, so an investigator does not have to guess which path was tried.
    assert!(reason.contains("/nonexistent-directory-for-a-test/zeno.jsonl"), "{reason}");
    // And the impact, because the whole point of the log is being missing exactly when
    // someone needs it.
    assert!(reason.contains("no record"), "{reason}");
}

#[test]
fn a_level_the_core_does_not_know_is_refused_by_name() {
    let _turn = zeno::testing::fresh_session();
    let response = answer(&Request::new(request::Payload::LogRecord(LogRecord {
        level: "verbose".to_string(),
        event: "app.launch".to_string(),
        ..LogRecord::default()
    })));

    let reason = failure(&response);
    assert!(reason.contains("verbose"), "{reason}");
    // The dropped record's own name, so the reader knows what went missing rather than
    // only that something did.
    assert!(reason.contains("app.launch"), "{reason}");
}

#[test]
fn a_record_at_a_known_level_is_accepted() {
    let _turn = zeno::testing::fresh_session();
    // Logging is off in this process, so nothing is written - and that is the point:
    // "accepted" must not mean "a sink happened to be installed".
    let response = answer(&Request::new(request::Payload::LogRecord(LogRecord {
        level: "info".to_string(),
        event: "app.ready".to_string(),
        fields: [("typeable".to_string(), "true".to_string())].into_iter().collect(),
    })));

    assert!(is_ok(&response), "{response:?}");
}

#[test]
fn bytes_that_are_not_a_request_are_answered_rather_than_dropped() {
    let _turn = zeno::testing::fresh_session();
    // The failure mode this guards against is a shell linked against a stale dylib: the
    // bytes decode as nothing, and without an answer the shell cannot tell that from a
    // core that has stopped responding at all.
    let response =
        Response::decode(dispatch(&[0xff, 0xff, 0xff, 0xff]).as_slice()).expect("still a response");

    let reason = failure(&response);
    assert!(reason.contains("libzeno.dylib"), "{reason}");
}

/// A turn starts where a fresh process would, which is what lets a binary hold more than one.
///
/// Bindings because they are the leak somebody would notice: a config file read by the last
/// test is a chord meaning what somebody else configured in this one. The state path is the
/// leak that would be worse and cannot be checked from here - it takes a daemon to make a
/// window write anything - so this is the observable end of the same rule.
///
/// Two turns in one test rather than two tests, deliberately: what is under test is the
/// boundary between them, and a pair of tests would only assert it in whatever order the
/// binary happened to run them.
#[test]
fn a_fresh_session_starts_where_a_new_process_would() {
    let config = std::env::temp_dir().join(format!("zeno-reset-{}.toml", std::process::id()));
    std::fs::write(&config, "[keymap]\ncore.zoom = \"cmd+shift+z\"\n")
        .unwrap_or_else(|e| panic!("could not write {}: {e}", config.display()));

    let turn = zeno::testing::fresh_session();
    answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_eq!(
        zoom_chord(),
        Some("KeyZ".to_string()),
        "the config file naming this chord was not applied, so what follows would prove nothing"
    );
    drop(turn);

    let _turn = zeno::testing::fresh_session();
    assert_eq!(
        zoom_chord(),
        Some("Enter".to_string()),
        "the last test's config file is still in force, so a window in this one binds a chord \
         nobody here configured"
    );
    let _ = std::fs::remove_file(&config);
}

/// A save that breaks `[keymap]` leaves the chords the window was running, where falling back to
/// the defaults would take a chord somebody chose away for a line they are still editing.
#[test]
fn a_reload_with_a_refused_keymap_keeps_the_running_chords() {
    let config = std::env::temp_dir().join(format!("zeno-keymap-{}.toml", std::process::id()));
    std::fs::write(&config, "[keymap]\ncore.zoom = \"cmd+shift+z\"\n")
        .unwrap_or_else(|e| panic!("could not write {}: {e}", config.display()));
    let _turn = zeno::testing::fresh_session();
    answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_eq!(zoom_chord(), Some("KeyZ".to_string()), "the config file was not applied");

    std::fs::write(&config, "[keymap]\ncore.zoom = \"cmd+shift+z\"\nsplit_left = \"cmd+l\"\n")
        .unwrap_or_else(|e| panic!("could not write {}: {e}", config.display()));
    answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())));

    assert_eq!(zoom_chord(), Some("KeyZ".to_string()), "the refused [keymap] was replaced");
    let _ = std::fs::remove_file(&config);
}

#[test]
fn a_config_created_after_startup_takes_effect_on_reload() {
    let _turn = zeno::testing::fresh_session();
    let config =
        std::env::temp_dir().join(format!("zeno-first-config-{}.toml", std::process::id()));
    assert!(!config.exists());
    let opened = answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        config_may_be_absent: true,
        ..Startup::default()
    })));
    let reload = || {
        answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())))
    };
    assert!(is_ok(&opened));
    assert!(is_ok(&reload()));
    assert_eq!(zoom_chord().as_deref(), Some("Enter"));

    std::fs::write(&config, "[keymap]\ncore.zoom = \"cmd+shift+z\"\n").unwrap();
    assert!(is_ok(&reload()));
    assert_eq!(zoom_chord().as_deref(), Some("KeyZ"));
    std::fs::remove_file(&config).unwrap();
}

/// The names of the person's own plugins that each daemon is told to run.
fn pushed_plugins() -> Vec<String> {
    let settings = zeno::testing::daemon_settings().expect("the daemons are told something");
    settings.plugin_code.plugins.into_iter().map(|plugin| plugin.name).collect()
}

#[test]
fn a_persons_plugins_run_without_a_config_file() {
    let _turn = zeno::testing::fresh_session();
    let home = zeno_harness::scratch_home("no-config-plugins");
    let plugin = |name: &str| {
        let directory = home.join("plugins").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("plugin.toml"), format!("name = \"{name}\"\n")).unwrap();
        std::fs::write(directory.join("init.lua"), "").unwrap();
    };
    plugin("before");
    let opened = answer(&Request::new(request::Payload::Startup(Startup {
        config_path: home.join("config.toml").to_string_lossy().into_owned(),
        config_may_be_absent: true,
        ..Startup::default()
    })));
    assert!(is_ok(&opened));
    assert_eq!(pushed_plugins(), ["before"], "at launch");

    let reload = || {
        answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())))
    };
    plugin("during");
    assert!(is_ok(&reload()));
    assert_eq!(pushed_plugins(), ["before", "during"], "after a reload");

    std::fs::create_dir(home.join("panes")).unwrap();
    std::fs::write(home.join("panes/clock.lua"), "").unwrap();
    assert!(is_ok(&reload()));
    assert!(
        pushed_plugins().iter().any(|name| name == "user"),
        "a pane type of the person's own was not read: {:?}",
        pushed_plugins()
    );
}

#[test]
fn deleting_a_refused_first_config_file_takes_its_problem_away() {
    use std::sync::Mutex;

    use zeno::proto::{Event, event};

    static CONFIG_PROBLEM: Mutex<Option<String>> = Mutex::new(None);

    extern "C" fn record_problem(bytes: *const u8, len: usize) {
        // SAFETY: The event buffer is valid for the duration of this callback.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        if let Some(event::Payload::ProblemsChanged(changed)) =
            Event::decode(bytes).unwrap().payload
        {
            *CONFIG_PROBLEM.lock().unwrap() = changed
                .problems
                .into_iter()
                .find(|problem| problem.key == "config")
                .map(|problem| problem.detail);
        }
    }

    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(record_problem));
    let config = zeno_harness::scratch_home("refused-first-config").join("config.toml");
    assert!(is_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        config_may_be_absent: true,
        ..Startup::default()
    })))));
    let reload = || {
        answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())))
    };

    std::fs::write(&config, "[keymap\n").unwrap();
    assert!(is_ok(&reload()));
    assert!(CONFIG_PROBLEM.lock().unwrap().is_some(), "the window reports the refusal");

    std::fs::remove_file(&config).unwrap();
    assert!(is_ok(&reload()));
    assert_eq!(*CONFIG_PROBLEM.lock().unwrap(), None);
}

#[test]
fn a_refused_include_keeps_the_running_config_until_the_next_valid_reload() {
    use std::sync::Mutex;

    use zeno::proto::{Event, event};
    use zeno_core::input::OptionAsAlt;

    static WATCHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static CONFIG_PROBLEM: Mutex<Option<String>> = Mutex::new(None);

    extern "C" fn record_paths(bytes: *const u8, len: usize) {
        // SAFETY: The event buffer is valid for the duration of this callback.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        match Event::decode(bytes).unwrap().payload {
            Some(event::Payload::ConfigRead(read)) => {
                *WATCHED.lock().unwrap() = read.watched_config_paths;
            }
            Some(event::Payload::ProblemsChanged(changed)) => {
                *CONFIG_PROBLEM.lock().unwrap() = changed
                    .problems
                    .into_iter()
                    .find(|problem| problem.key == "config")
                    .map(|problem| problem.detail);
            }
            _ => {}
        }
    }

    let config = std::env::temp_dir().join(format!("zeno-include-{}.toml", std::process::id()));
    let included = config.with_extension("layer.toml");
    let include_name = included.file_name().unwrap().to_str().unwrap();
    let write_config = |option_as_alt: &str| {
        std::fs::write(
            &config,
            format!("include = [{include_name:?}]\noption_as_alt = {option_as_alt:?}\n"),
        )
        .unwrap();
    };
    let reload = || {
        answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())))
    };
    write_config("left");
    std::fs::write(&included, "[keymap]\ncore.zoom = \"cmd+shift+z\"\n").unwrap();
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(record_paths));
    let assert_watching_include = || {
        let watched = std::mem::take(&mut *WATCHED.lock().unwrap());
        let included = included.to_string_lossy();
        assert!(watched.iter().any(|path| path == included.as_ref()), "{watched:?}");
    };
    assert!(is_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })))));
    assert_watching_include();
    assert_eq!(zeno::testing::pane_input().option_as_alt, OptionAsAlt::LeftOnly);
    assert_eq!(zoom_chord().as_deref(), Some("KeyZ"));

    write_config("right");
    std::fs::write(&included, "[keymap]\ncore.zoom = \"cmd+wat\"\n").unwrap();
    assert!(is_ok(&reload()));
    assert_watching_include();
    assert_eq!(zeno::testing::pane_input().option_as_alt, OptionAsAlt::LeftOnly);
    assert_eq!(zoom_chord().as_deref(), Some("KeyZ"));
    let problem = CONFIG_PROBLEM.lock().unwrap().clone().expect("the window reports the refusal");
    assert!(problem.contains("rejected the config file"), "{problem}");
    assert!(problem.contains("kept its running settings"), "{problem}");

    std::fs::write(&included, "[keymap]\ncore.zoom = \"cmd+shift+x\"\n").unwrap();
    assert!(is_ok(&reload()));
    assert_eq!(zeno::testing::pane_input().option_as_alt, OptionAsAlt::RightOnly);
    assert_eq!(zoom_chord().as_deref(), Some("KeyX"));
    let _ = std::fs::remove_file(&config);
    let _ = std::fs::remove_file(&included);
}

#[test]
fn pane_animation_reloads_an_include_and_keeps_the_last_valid_settings() {
    use std::sync::Mutex;

    use zeno::proto::{Event, PaneAnimationSettings, ReloadConfig, event, pane_animation_settings};

    static SETTINGS: Mutex<Vec<PaneAnimationSettings>> = Mutex::new(Vec::new());

    extern "C" fn record_animation(bytes: *const u8, len: usize) {
        // SAFETY: The event buffer is valid for the duration of this callback.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        if let Ok(Event {
            payload: Some(event::Payload::PaneAnimationSettings(settings)), ..
        }) = Event::decode(bytes)
        {
            SETTINGS.lock().unwrap().push(settings);
        }
    }

    let config = std::env::temp_dir().join(format!("zeno-animation-{}.toml", std::process::id()));
    let included = config.with_extension("layer.toml");
    let include_name = included.file_name().unwrap().to_str().unwrap();
    std::fs::write(&config, format!("include = [{include_name:?}]\n[animation]\npush_ms = 225"))
        .unwrap();
    std::fs::write(&included, "[animation]\nstyle = 'bloom'").unwrap();
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(record_animation));
    assert!(is_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })))));
    let take_settings = || std::mem::take(&mut *SETTINGS.lock().unwrap());
    let style = |style: pane_animation_settings::Style, bloom_ms| PaneAnimationSettings {
        style: style.into(),
        push_ms: 225,
        bloom_ms,
    };
    assert_eq!(take_settings(), [style(pane_animation_settings::Style::Bloom, 100)]);

    let reload = || answer(&Request::new(request::Payload::ReloadConfig(ReloadConfig::default())));
    std::fs::write(&included, "[animation]\nstyle = 'bounce'").unwrap();
    assert!(is_ok(&reload()));
    assert!(take_settings().is_empty());

    std::fs::write(&included, "[animation]\nstyle = 'instant'\nbloom_ms = 60").unwrap();
    assert!(is_ok(&reload()));
    assert_eq!(take_settings(), [style(pane_animation_settings::Style::Instant, 60)]);
    std::fs::remove_file(&config).unwrap();
    std::fs::remove_file(&included).unwrap();
}

#[test]
fn global_hotkeys_publish_on_launch_and_reload_keep_the_last_valid_settings() {
    use std::sync::Mutex;

    use zeno::proto::{
        Event, GlobalHotkeySettings, ReloadConfig, ReportGlobalHotkeyProblems, event,
    };

    static SETTINGS: Mutex<Vec<GlobalHotkeySettings>> = Mutex::new(Vec::new());
    static PROBLEMS: Mutex<Vec<zeno::proto::Problem>> = Mutex::new(Vec::new());

    extern "C" fn record(bytes: *const u8, len: usize) {
        // SAFETY: The event buffer is valid for the duration of this callback.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
        match Event::decode(bytes).unwrap().payload {
            Some(event::Payload::GlobalHotkeySettings(settings)) => {
                SETTINGS.lock().unwrap().push(settings);
            }
            Some(event::Payload::ProblemsChanged(changed)) => {
                *PROBLEMS.lock().unwrap() = changed.problems;
            }
            _ => {}
        }
    }

    let config =
        std::env::temp_dir().join(format!("zeno-global-hotkeys-{}.toml", std::process::id()));
    let write = |text| std::fs::write(&config, text).unwrap();
    write(
        "[global_keymap]\nnotepad.toggle = 'ctrl+opt+n'\n\
           [quick_terminal]\nglobal_hotkey = 'ctrl+shift+space'",
    );
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(record));
    let reply = answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert!(is_ok(&reply), "{reply:?}");
    let take_settings = || std::mem::take(&mut *SETTINGS.lock().unwrap());
    let settings = take_settings();
    assert_eq!(settings.len(), 1);
    let quick = settings[0].quick_terminal.as_ref().unwrap();
    assert_eq!((&*quick.action, &*quick.key), ("core.toggle_quick_terminal", "Space"));
    let [note] = &settings[0].global_keymap[..] else { panic!("{settings:?}") };
    assert_eq!((&*note.action, &*note.key), ("notepad.toggle", "KeyN"));
    assert!(note.modifiers.iter().any(|modifier| modifier == "alt"));
    assert!(note.modifiers.iter().any(|modifier| modifier == "control"));

    let reload = || answer(&Request::new(request::Payload::ReloadConfig(ReloadConfig::default())));
    write(
        "[global_keymap]\nnotepad.toggle = 'ctrl+space'\n\
           [quick_terminal]\nglobal_hotkey = 'ctrl+space'",
    );
    assert!(is_ok(&reload()));
    assert!(take_settings().is_empty(), "a refused config changed the registered hotkeys");
    assert!(PROBLEMS.lock().unwrap().iter().any(|problem| {
        problem.key == "config"
            && problem.detail.contains("[quick_terminal] global_hotkey")
            && problem.detail.contains("rejected the config file")
    }));

    write("[global_keymap]\nnotepad.toggle = ''\ncore.split_right = 'ctrl+opt+r'");
    assert!(is_ok(&reload()));
    let settings = take_settings();
    assert_eq!(settings.len(), 1);
    assert!(settings[0].quick_terminal.is_none());
    let [split] = &settings[0].global_keymap[..] else { panic!("{settings:?}") };
    assert_eq!((&*split.action, &*split.key), ("core.split_right", "KeyR"));
    assert!(!PROBLEMS.lock().unwrap().iter().any(|problem| problem.key == "config"));

    let report = |problem: &str| {
        answer(&Request::new(request::Payload::ReportGlobalHotkeyProblems(
            ReportGlobalHotkeyProblems { global_keymap: problem.into(), ..Default::default() },
        )))
    };
    assert!(is_ok(&report("macOS reports the chord is already in use.")));
    assert!(PROBLEMS.lock().unwrap().iter().any(|problem| problem.key == "config.global_keymap"));
    assert!(is_ok(&report("")));
    assert!(!PROBLEMS.lock().unwrap().iter().any(|problem| problem.key == "config.global_keymap"));

    write("");
    assert!(is_ok(&reload()));
    assert_eq!(take_settings(), [GlobalHotkeySettings::default()]);
    zeno::ffi::zeno_set_event_callback(None);
    std::fs::remove_file(config).unwrap();
}

/// A save that breaks `[text]` keeps the running `[keymap]` as well as the running `[text]`, and the
/// other way round, since the file's two blocks were checked for chords both take only against
/// each other. The rest of the file still applies.
#[test]
fn a_reload_with_a_refused_text_or_keymap_keeps_both_running_chord_blocks() {
    use zeno_core::input::OptionAsAlt;

    let config = std::env::temp_dir().join(format!("zeno-chords-{}.toml", std::process::id()));
    let write = |text: &str| {
        std::fs::write(&config, text)
            .unwrap_or_else(|e| panic!("could not write {}: {e}", config.display()));
    };
    let reload = || {
        answer(&Request::new(request::Payload::ReloadConfig(zeno::proto::ReloadConfig::default())))
    };
    let text_sent = || -> Vec<Vec<u8>> { zeno::testing::pane_input().text.into_values().collect() };
    let running = "[keymap]\ncore.zoom = \"cmd+shift+z\"\n[text]\n\"shift+enter\" = \"\\n\"\n";
    write(running);
    let _turn = zeno::testing::fresh_session();
    answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_eq!(zoom_chord(), Some("KeyZ".to_string()), "the config file was not applied");
    assert_eq!(text_sent(), vec![b"\n".to_vec()], "the config file's [text] was not applied");

    write(
        "option_as_alt = \"left\"\n[keymap]\ncore.zoom = \"cmd+shift+x\"\n\
         [text]\n\"nonsense+enter\" = \"x\"\n",
    );
    reload();
    assert_eq!(zoom_chord(), Some("KeyZ".to_string()), "a refused [text] let [keymap] change");
    assert_eq!(text_sent(), vec![b"\n".to_vec()], "the refused [text] was replaced");
    let applied = zeno::testing::pane_input().option_as_alt;
    assert_eq!(applied, OptionAsAlt::LeftOnly, "a root key beside the refused [text]");

    write(running);
    reload();
    write(
        "option_as_alt = \"right\"\n[keymap]\nsplit_left = \"cmd+l\"\n\
         [text]\n\"shift+enter\" = \"\\r\"\n",
    );
    reload();
    assert_eq!(zoom_chord(), Some("KeyZ".to_string()), "the refused [keymap] was replaced");
    assert_eq!(text_sent(), vec![b"\n".to_vec()], "a refused [keymap] let [text] change");
    let applied = zeno::testing::pane_input().option_as_alt;
    assert_eq!(applied, OptionAsAlt::RightOnly, "a root key beside the refused [keymap]");
    let _ = std::fs::remove_file(&config);
}

#[test]
fn the_bindings_say_which_chords_the_config_file_turns_into_text() {
    let _turn = zeno::testing::fresh_session();
    let config = zeno_harness::scratch_home("text-bindings").join("config.toml");
    std::fs::write(&config, "[text]\n\"cmd+j\" = \"x\"\n").unwrap();
    assert!(is_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })))));
    let asked = answer(&Request::new(request::Payload::ReadBindings(zeno::proto::ReadBindings {})));
    let Some(response::Payload::Bindings(bindings)) = asked.payload else {
        panic!("expected the bindings, got {asked:?}")
    };
    let text: Vec<_> =
        bindings.text.iter().map(|text| (text.key.as_str(), text.modifiers.as_slice())).collect();
    assert_eq!(text, [("KeyJ", ["super".to_string()].as_slice())]);
}

/// Which key zooms, as the core would tell a shell building its menu.
fn zoom_chord() -> Option<String> {
    let response =
        answer(&Request::new(request::Payload::ReadBindings(zeno::proto::ReadBindings {})));
    match response.payload {
        Some(response::Payload::Bindings(bindings)) => bindings
            .bindings
            .into_iter()
            .find(|binding| binding.action == "zoom")
            .map(|binding| binding.key),
        other => panic!("expected the bindings, got {other:?}"),
    }
}

#[test]
fn an_empty_request_is_answered() {
    let _turn = zeno::testing::fresh_session();
    // Zero bytes decode cleanly as a Request with no payload set, so this is not the
    // malformed case - it is the one where the shell built an envelope and put nothing in
    // it, which is a different bug with a different cure.
    let response = Response::decode(dispatch(&[]).as_slice()).expect("still a response");

    let reason = failure(&response);
    assert!(reason.contains("no payload"), "{reason}");
}
