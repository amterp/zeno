use std::fs;
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    AnswerPluginPrompt, Event, ExpandLinkPreview, OpenWindow, ReadAppearance, ReadCanvas,
    ReadWindow, ReloadConfig, Request, Response, Startup, TerminalLinkClick, TerminalLinkRules,
    event,
    expand_link_preview::Capture,
    request::Payload,
    response,
    terminal_link_click::{Match, Target},
};
use zeno::testing::{assert_ok, fresh_session};
use zeno_daemon_proto::{self as daemon_proto, session_request};
use zeno_harness::requests::{create, expect, in_new_tab, make, session, snapshot};
use zeno_harness::{Daemon, until};

fn answer(payload: Payload) -> Response {
    Response::decode(zeno::dispatch(&Request::new(payload).encode_to_vec()).as_slice()).unwrap()
}

static LINK_RULES: Mutex<Option<TerminalLinkRules>> = Mutex::new(None);

extern "C" fn note_links(bytes: *const u8, len_bytes: usize) {
    // SAFETY: the core lends this buffer until the callback returns.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len_bytes) };
    if let Ok(Event { payload: Some(event::Payload::AppearanceChanged(change)), .. }) =
        Event::decode(bytes)
        && let Some(rules) = change.appearance.and_then(|appearance| appearance.link_rules)
    {
        *LINK_RULES.lock().unwrap() = Some(rules);
    }
}

struct LinkEvents;

impl Drop for LinkEvents {
    fn drop(&mut self) {
        zeno::ffi::zeno_set_event_callback(None);
    }
}

#[test]
fn workstation_rules_join_config_rules_and_a_refused_plugin_edit_is_reported() {
    let _turn = fresh_session();
    *LINK_RULES.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(note_links));
    let _events = LinkEvents;
    let daemon = Daemon::start_built();
    let config =
        daemon.zeno_config_with("[[links]]\npattern = 'TOML'\nurl = 'https://docs.example/$0'\n");
    let init = daemon.root().join("init.lua");
    let rule = |id, priority| {
        format!(
            "zeno.link_rule {{ id = '{id}', pattern = '{id}', priority = {priority}, \
             url = 'https://docs.example/$0' }}\n"
        )
    };
    fs::write(&init, format!("{}{}", rule("later", 100), rule("earlier", 10))).unwrap();
    assert_ok(&answer(Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    let read = || match answer(Payload::ReadAppearance(ReadAppearance {})).payload {
        Some(response::Payload::Appearance(appearance)) => appearance.link_rules.unwrap(),
        other => panic!("expected appearance, got {other:?}"),
    };
    until(
        "the two workstation rules to reach the app after the config rule",
        || read().rules.iter().map(|rule| rule.pattern.as_str()).eq(["TOML", "earlier", "later"]),
        || format!("{} rules reached the app", read().rules.len()),
    );
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetPlugins(session_request::SetPlugins::default())),
        daemon_proto::Outcome::Done,
    );
    let rules = |control: &mut zeno_harness::Control| {
        snapshot(control).plugin_actions.and_then(|actions| actions.link_rules)
    };
    assert!(rules(&mut control).is_none());
    assert_ok(&answer(Payload::ReloadConfig(ReloadConfig::default())));
    until(
        "explicit reload of identical files to restore the daemon's workstation rules",
        || rules(&mut control).is_some_and(|rules| rules.rules.len() == 2),
        || "the daemon did not republish both rules".into(),
    );
    fs::write(&init, rule("earlier", 10).replace("docs.example", "$1")).unwrap();
    let failed = answer(Payload::ReloadConfig(ReloadConfig {
        wait_for_plugins: true,
        ..ReloadConfig::default()
    }));
    assert!(matches!(failed.payload, Some(response::Payload::Failure(failure))
        if failure.reason.contains("user") && failure.reason.contains("link rule")));
    until(
        "the replacement's refusal to reach the shell",
        || {
            read().failures.iter().any(|failure| {
                failure.plugin == "user" && failure.detail.contains("link rule `earlier`")
            })
        },
        || "the app had no refusal for the user link rule".into(),
    );
    fs::write(&init, "-- no link rules").unwrap();
    assert_ok(&answer(Payload::ReloadConfig(ReloadConfig::default())));
    until(
        "removing a declaration to clear its failure",
        || {
            LINK_RULES
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|current| current.failures.is_empty() && current.rules.len() == 1)
        },
        || "the app still had plugin rules or failures".into(),
    );
}

#[test]
fn hover_expansion_preserves_raw_bytes_without_a_daemon() {
    let _turn = fresh_session();
    let preview = answer(Payload::ExpandLinkPreview(ExpandLinkPreview {
        template: "https://docs.example/$1".into(),
        url: true,
        text: Vec::new(),
        captures: vec![Capture { value: Some(vec![0xff, b'/', b' ']) }],
    }));
    assert!(matches!(preview.payload, Some(response::Payload::TerminalLinkPreview(preview))
        if preview.text.as_deref() == Some("https://docs.example/%FF%2F%20")));
}

fn clicks(daemon: &str, pane: &str, text: &[u8], captures: &[Option<&[u8]>]) -> TerminalLinkClick {
    TerminalLinkClick {
        daemon_id: daemon.into(),
        pane_id: pane.into(),
        matched: Some(Match {
            text: text.to_vec(),
            captures: captures
                .iter()
                .map(|value| Capture { value: value.map(<[u8]>::to_vec) })
                .collect(),
        }),
        target: None,
    }
}

fn published_rule(pattern: &str) -> Option<zeno::proto::TerminalLinkRule> {
    let Some(response::Payload::Appearance(appearance)) =
        answer(Payload::ReadAppearance(ReadAppearance {})).payload
    else {
        return None;
    };
    appearance.link_rules?.rules.into_iter().find(|rule| rule.pattern == pattern)
}

fn open_window(config: &std::path::Path) {
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    assert_ok(&answer(Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(Payload::OpenWindow(OpenWindow::default())));
}

#[test]
fn clicking_config_and_workstation_links_opens_the_tracker_or_canvas() {
    let _turn = fresh_session();
    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let config = daemon.zeno_config_with(
        "[[links]]\npattern = 'PROJ-([0-9]+)'\nurl = 'https://tracker.example/issues/$0'\n",
    );
    fs::write(
        daemon.root().join("init.lua"),
        r##"
zeno.action("card", {title = "Open card", pane = "required", interactive = true}, function(ctx)
  assert(ctx.caller == "link" and ctx.interactive)
  assert(ctx.pane.pane == "p1" and ctx.daemon == "local")
  assert(ctx.args.match == "a_3GezEa0TR")
  assert(ctx.args.captures[1] == nil and ctx.args.captures[2] == "")
  assert(ctx.args.captures[3] == string.char(255))
  local heading = ui.pick{title = "Open card?", options = {"Open"}}
  if heading ~= "Open" then return {exit = 1} end
  local canvas = zeno.canvas.open{kind = "markdown", body = "# Card report",
    beside = ctx.pane, operation = "open-card", await = true}
  assert(canvas.outcome == "done")
  return {text = canvas.pane}
end)
zeno.link_rule{id = "cards", pattern = "a_[A-Za-z0-9]{9}", action = "card"}
"##,
    )
    .unwrap();
    open_window(&config);
    until(
        "the installed action link to be published",
        || published_rule("a_[A-Za-z0-9]{9}").is_some(),
        || "the workstation link rule is missing".into(),
    );

    let mut tracker = clicks("local", "p1", b"PROJ-1234", &[Some(b"1234")]);
    tracker.target = published_rule("PROJ-([0-9]+)").unwrap().url.map(Target::UrlTemplate);
    let click = |asked| answer(Payload::TerminalLinkClick(asked)).payload;
    assert!(matches!(click(tracker.clone()), Some(response::Payload::TerminalLinkUrl(url))
        if url.url.as_deref() == Some("https://tracker.example/issues/PROJ-1234")));

    let mut long = tracker.clone();
    long.matched.as_mut().unwrap().text = vec![b'a'; 500];
    let expected = format!("https://tracker.example/issues/{}", "a".repeat(500));
    assert!(matches!(click(long), Some(response::Payload::TerminalLinkUrl(url))
        if url.url.as_deref() == Some(expected.as_str())));
    let mut raw = clicks("local", "p1", b"../escape", &[Some(b"../escape")]);
    raw.target = Some(Target::UrlTemplate("https://tracker.example/${1:raw}".into()));
    assert!(matches!(click(raw), Some(response::Payload::TerminalLinkUrl(url))
        if url.url.is_none()));

    let mut card = clicks("local", "p1", b"a_3GezEa0TR", &[None, Some(b""), Some(b"\xff")]);
    card.target = published_rule("a_[A-Za-z0-9]{9}").unwrap().action.map(Target::Action);
    let base = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("open_urls = \"deny\"\n{base}")).unwrap();
    assert_ok(&answer(Payload::ReloadConfig(ReloadConfig::default())));
    assert!(matches!(click(tracker), Some(response::Payload::Failure(failure))
        if failure.reason.contains("open_urls is set to deny")));

    let program = Request::new(Payload::TerminalLinkClick(card.clone()));
    let replied = zeno::dispatch_from_socket(&program.encode_to_vec());
    assert!(matches!(Response::decode(replied.as_slice()).unwrap().payload,
        Some(response::Payload::Failure(failure)) if failure.reason.contains("in the window itself")));
    let mut oversized = card.clone();
    oversized.matched.as_mut().unwrap().text = vec![b'a'; 64 * 1024];
    assert!(matches!(click(oversized), Some(response::Payload::Failure(failure))
        if failure.reason.contains("exceed 64 KiB")));
    let mut core = card.clone();
    core.target = Some(Target::Action("core.split_down".into()));
    assert!(matches!(click(core), Some(response::Payload::Failure(failure))
        if failure.reason.contains("run plugin actions only")));

    let prompt = click(card);
    let Some(response::Payload::PluginPrompt(prompt)) = prompt else {
        panic!("expected a prompt from the workstation action, got {prompt:?}");
    };
    assert_eq!(prompt.daemon_id, "local");
    assert_eq!(prompt.title, "Open card?");
    let opened = answer(Payload::AnswerPluginPrompt(AnswerPluginPrompt {
        daemon_id: prompt.daemon_id,
        id: prompt.id,
        answer: Some("Open".into()),
        ..AnswerPluginPrompt::default()
    }));
    let Some(response::Payload::Ok(canvas)) = opened.payload else {
        panic!("the handler did not open a canvas: {opened:?}");
    };
    let read =
        answer(Payload::ReadCanvas(ReadCanvas { pane_id: canvas.note, daemon_id: "local".into() }));
    assert!(matches!(read.payload, Some(response::Payload::CanvasRead(found))
        if found.document.as_ref().is_some_and(|document| document.body == b"# Card report")));
}

#[test]
fn a_click_on_another_daemon_runs_the_workstations_handler() {
    let _turn = fresh_session();
    let laptop = Daemon::start_built();
    let devenv = Daemon::start_built();
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    make(&mut devenv.connect(), create("p9", in_new_tab("t9")));
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    fs::write(
        laptop.root().join("init.lua"),
        r#"
zeno.action("where", {title = "Which terminal?"}, function(ctx)
  local home = zeno.pane("p1")
  assert(home and home.owned)
  return ctx.caller .. " " .. ctx.daemon .. " " .. ctx.pane.pane
end)
zeno.link_rule{id = "where", pattern = "WHERE", action = "where"}
"#,
    )
    .unwrap();
    open_window(&config);
    until(
        "the workstation action to be published",
        || published_rule("WHERE").is_some(),
        || "the workstation link rule is missing".into(),
    );
    until(
        "the other daemon's pane to be in the window",
        || {
            matches!(answer(Payload::ReadWindow(ReadWindow::default())).payload,
            Some(response::Payload::Window(window)) if window.panes.iter().any(|pane| pane.pane_id == "p9"))
        },
        || "the pane p9 did not reach the window".into(),
    );
    let mut click = clicks("devenv", "p9", b"WHERE", &[]);
    click.target = published_rule("WHERE").unwrap().action.map(Target::Action);
    let answered = answer(Payload::TerminalLinkClick(click));
    assert!(
        matches!(&answered.payload, Some(response::Payload::Ok(ok)) if ok.note == "link devenv p9"),
        "{answered:?}"
    );
}
