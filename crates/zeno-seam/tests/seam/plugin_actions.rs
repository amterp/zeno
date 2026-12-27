//! A plugin action picked in the window, run by a real daemon: the handler is told the focused
//! pane as the caller's, whether or not the action acts on a pane, and what it asks the person
//! comes back to the window, which answers it.

use prost::Message;
use zeno::proto::{
    AnswerPluginPrompt, CloseWindow, ContextMenuAction, ContextMenuKind, FocusPane, OpenWindow,
    OverlayCardTone, PluginPicked, PluginPrompt, ReadContextMenuActions, ReadWindow, Request,
    Response, RunAction, SearchOmniBar, SearchPluginPrompt, Startup, markdown_block, omni_bar_item,
    plugin_prompt, request, response,
};
use zeno::testing::assert_ok;
use zeno_harness::requests::{create, expect, in_new_tab, make, session};
use zeno_harness::{Daemon, until};

const MANIFEST: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
const INIT: &str = r#"
zeno.action("whoami", { title = "Who asked" }, function(ctx)
  return { text = ctx.caller_pane and ctx.caller_pane.pane or "nobody" }
end)
zeno.action("spin", { title = "Spin" }, function()
  while true do end
end)
zeno.action("echo", { title = "Echo", args = { text = { type = "string", required = true } } }, function(ctx)
  return ctx.args.text
end)
zeno.action("ask", { title = "Ask", interactive = true }, function()
  local color = ui.pick{ title = "Which color?", options = { "red", "green" } }
  local name = ui.input{ title = "Name it", placeholder = "a name" }
  return (color or "none") .. " " .. (name or "none")
end)
zeno.action("colors", { title = "Colors", interactive = true }, function()
  local ids = ui.pick{
    title = "Which colors?", multiple = true,
    options = {
      { id = "r", label = "Red", detail = "warm", section = "Suggested", selected = true }, "green",
    },
  }
  return #ids .. ": " .. table.concat(ids, " ")
end)
zeno.action("restart", { title = "Restart", interactive = true }, function()
  return tostring(ui.confirm{
    title = "Restart?", body = { markdown = "It is **live**." }, confirm = "Restart", tone = "error",
  })
end)
zeno.action("pane_target", {
  menus = { "pane", "agent_row" }, pane = "required",
  when = { { kind = "canvas" }, { kind = "terminal", quiet = false, owned = true, helper = false } },
}, function(ctx) return ctx.pane.pane end)
zeno.action("tab_target", {
  menus = { "tab" }, when = { hidden = false, daemon = "local" },
}, function(ctx) return ctx.tab .. "@" .. ctx.daemon end)
zeno.action("never_under", {
  menus = { "pane" }, when = { { directory = "/nowhere" }, { helper = true }, { owned = false } },
}, function() end)
zeno.action("never", { menus = { "omni", "pane" }, when = { kind = "canvas" } }, function() end)
zeno.action("quote", { menus = { "pane", "omni" }, when = { selection = true } }, function(ctx)
  return "> " .. tostring(ctx.selection)
end)
zeno.action("nosy", { menus = {} }, function(ctx) return tostring(ctx.selection) end)
zeno.action("private-panes", { title = "Open scratch panes" }, function()
  local shell = zeno.pane.new{operation = "scratch", hidden = true, show_in_sidebar = false, await = true}
  assert(shell.outcome == "done", shell.reason or shell.outcome)
  local canvas = zeno.canvas.open{
    operation = "notes", kind = "markdown", body = "Notes", beside = "p1", name = "Scratch notes",
    show_in_sidebar = false, await = true,
  }
  assert(canvas.outcome == "done", canvas.reason or canvas.outcome)
  return shell.pane .. " " .. canvas.pane
end)
"#;

const CANVAS_TOGGLE: &str = r#"
local canvas, sample = nil, 0
local function done(result)
  assert(result.outcome == "done", result.reason or result.outcome)
  return result
end
zeno.action("minimize-canvas", { title = "Minimize canvas" }, function()
  done(zeno.pane.move(canvas, { minimized = true, await = true }))
  return "minimized"
end)
zeno.action("measure-toggle", { title = "Measure canvas toggle" }, function()
  if not canvas then
    canvas = done(zeno.canvas.open{
      operation = "open", kind = "html", body = "<p>initial</p>", beside = "p1", await = true,
    }).pane
    done(zeno.pane.move(canvas, {
      floating = true, scope = "window", window = "window-1", await = true,
    }))
    return canvas
  end
  sample = sample + 1
  local operation = tostring(sample)
  local body = "<p>" .. operation .. "</p>"
  local minimize_at_ms = zeno.now_ms()
  local minimized = zeno.pane.move(canvas, {
    minimized = true, operation = "minimize-" .. operation, await = true,
  })
  local write_at_ms = zeno.now_ms()
  done(minimized)
  local written = zeno.canvas.write(canvas, {
    kind = "html", body = body, operation = "write-" .. operation, await = true,
  })
  local restore_at_ms = zeno.now_ms()
  done(written)
  local restored = zeno.pane.move(canvas, {
    minimized = false, operation = "restore-" .. operation, await = true,
  })
  local focus_at_ms = zeno.now_ms()
  done(restored)
  local focused = zeno.pane.focus(canvas, { operation = "focus-" .. operation, await = true })
  local ended_at_ms = zeno.now_ms()
  done(focused)
  local document = zeno.canvas.read(canvas)
  assert(document.revision == written.revision and document.body == body)
  return table.concat({
    write_at_ms - minimize_at_ms, restore_at_ms - write_at_ms, focus_at_ms - restore_at_ms,
    ended_at_ms - focus_at_ms, ended_at_ms - write_at_ms
  }, ",")
end)
"#;

#[test]
#[ignore = "measures wall-clock latency; run with --ignored --nocapture"]
fn a_lua_action_measures_a_local_canvas_toggle() {
    use std::time::Duration;

    use zeno_daemon_proto::{self as proto, session_request::Request as S};

    use crate::workspace::{in_window, one_window, quiet, quiet_session, read_window};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    std::fs::write(daemon.root().join("init.lua"), CANVAS_TOGGLE).unwrap();
    one_window(&daemon, &daemon.zeno_config());
    quiet(&mut control);

    let id = "user.measure-toggle";
    until(
        "the canvas toggle action to load",
        || {
            let reply = control.ask(session(S::ListPluginActions(proto::ListPluginActions {})));
            matches!(reply.answer.detail, Some(proto::answer::Detail::PluginActions(actions))
            if actions.actions.iter().any(|action| action.id == id))
        },
        || format!("the window never loaded {id}"),
    );
    let run = |id| note(crate::workspace::answer(&in_window("window-1", run_request(id))));
    let pane = run(id);
    let drawn = |minimized: bool, focused: bool| {
        read_window("window-1").view.is_some_and(|view| {
            let floating = view.window_floating.iter().any(|float| {
                float.placement.is_some_and(|placement| placement.minimized == minimized)
                    && float.leaf.as_ref().is_some_and(|leaf| {
                        crate::view::leaf_panes(leaf).iter().any(|(_, leaf)| leaf.pane_id == pane)
                    })
            });
            floating && (!focused || view.keyboard_pane_id == pane)
        })
    };
    until("the window to show the floating canvas", || drawn(false, false), String::new);
    assert_eq!(run("user.minimize-canvas"), "minimized");
    until("the window to minimize the canvas", || drawn(true, false), String::new);
    run(id);
    until("the window to restore and focus the canvas", || drawn(false, true), String::new);

    println!("minimize_ms,write_ms,restore_ms,focus_ms,show_ms");
    for _ in 0..12 {
        // Keep the samples below the plugin's limit of 20 intents per second.
        std::thread::sleep(Duration::from_millis(250));
        println!("{}", run(id));
    }
    until("the window to show and focus the restored canvas", || drawn(false, true), String::new);
}

#[test]
fn an_action_that_takes_no_pane_hears_the_focused_pane_as_its_caller() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();
}

#[test]
fn a_lua_action_can_create_excluded_panes_that_the_omni_bar_can_find() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();
    let made = note(run("fixture.private-panes"));
    let (shell, canvas) = made.split_once(' ').expect("created shell and canvas");
    let read = || match dispatch(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("expected the active window: {other:?}"),
    };
    until(
        "both new panes to arrive in the window's inventory",
        || {
            let roster = read().roster.unwrap_or_default();
            let panes = roster.tabs.iter().chain(&roster.hidden).flat_map(|tab| &tab.panes);
            [shell, canvas].iter().all(|id| {
                panes.clone().any(|pane| pane.pane_id == *id && pane.show_in_sidebar == Some(false))
            })
        },
        || made.clone(),
    );
    let result = dispatch(request::Payload::SearchOmniBar(SearchOmniBar {
        query: "Scratch notes".into(),
        ..Default::default()
    }));
    let Some(response::Payload::OmniBarResults(items)) = result.payload else {
        panic!("expected omni bar items: {result:?}");
    };
    assert!(items.items.iter().any(|item| {
        matches!(&item.item, Some(omni_bar_item::Item::Pane(pane)) if pane.pane_id == canvas)
    }));
    assert_ok(&dispatch(request::Payload::FocusPane(FocusPane {
        pane_id: canvas.to_string(),
        ..Default::default()
    })));
    let view = read().view.unwrap();
    assert_eq!(view.keyboard_pane_id, canvas);
}

#[test]
fn plugin_menus_filter_and_run_on_the_clicked_pane_or_tab() {
    let _turn = zeno::testing::fresh_session();
    let daemon = window_with_the_plugin();
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));

    let read = |menu, pane: &str, tab: &str| {
        let reply = dispatch(request::Payload::ReadContextMenuActions(ReadContextMenuActions {
            menu: menu as i32,
            daemon_id: "local".into(),
            pane_id: pane.into(),
            tab_id: tab.into(),
            ..Default::default()
        }));
        match reply.payload {
            Some(response::Payload::ContextMenuActions(actions)) => actions.items,
            _ => Vec::new(),
        }
    };
    let pick = |items: Vec<ContextMenuAction>, id: &str| {
        let mut actions = items.into_iter().filter_map(|item| item.run);
        let action = actions.next().expect("one action in the menu");
        assert_eq!(action.action, id);
        assert!(actions.next().is_none());
        action
    };
    until(
        "p2 to have plugin menu choices",
        || !read(ContextMenuKind::Pane, "p2", "").is_empty(),
        || "no pane menu action".into(),
    );
    let pane = pick(read(ContextMenuKind::Pane, "p2", ""), "fixture.pane_target");
    let row = pick(read(ContextMenuKind::AgentRow, "p2", ""), "fixture.pane_target");
    assert_eq!(row, pane);
    assert_eq!(note(dispatch(request::Payload::RunAction(pane))), "p2");
    let tab = pick(read(ContextMenuKind::Tab, "", "t1"), "fixture.tab_target");
    assert_eq!(note(dispatch(request::Payload::RunAction(tab))), "t1@local");

    let omni = dispatch(request::Payload::SearchOmniBar(SearchOmniBar {
        query: ">".into(),
        ..Default::default()
    }));
    let Some(response::Payload::OmniBarResults(omni)) = omni.payload else {
        panic!("no omni bar results");
    };
    let plugins: std::collections::BTreeSet<_> = omni
        .items
        .into_iter()
        .filter_map(|item| match item.item {
            Some(omni_bar_item::Item::PluginAction(action)) => Some(action.id),
            _ => None,
        })
        .collect();
    assert_eq!(
        plugins,
        [
            "fixture.ask".into(),
            "fixture.colors".into(),
            "fixture.echo".into(),
            "fixture.private-panes".into(),
            "fixture.restart".into(),
            "fixture.spin".into(),
            "fixture.whoami".into()
        ]
        .into()
    );
}

#[test]
fn selected_text_reaches_only_the_action_that_asks_for_it() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    let menu = |has_selection| {
        let read = ReadContextMenuActions {
            menu: ContextMenuKind::Pane.into(),
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            has_selection,
            ..Default::default()
        };
        match dispatch(request::Payload::ReadContextMenuActions(read)).payload {
            Some(response::Payload::ContextMenuActions(actions)) => {
                actions.items.into_iter().filter_map(|item| item.run).map(|run| run.action)
            }
            other => panic!("no menu: {other:?}"),
        }
        .collect::<Vec<_>>()
    };
    assert_eq!(menu(false), ["fixture.pane_target"]);
    assert_eq!(menu(true), ["fixture.pane_target", "fixture.quote"]);
    let offered = |has_selection| {
        let search =
            SearchOmniBar { query: ">quote".into(), has_selection, ..SearchOmniBar::default() };
        match dispatch(request::Payload::SearchOmniBar(search)).payload {
            Some(response::Payload::OmniBarResults(found)) => found.items.len(),
            other => panic!("no omni bar results: {other:?}"),
        }
    };
    assert_eq!((offered(false), offered(true)), (0, 1));

    let run_over = |action: &str, selection: &str| {
        dispatch(request::Payload::RunAction(RunAction {
            action: action.into(),
            pane: "p1".into(),
            selection: selection.into(),
            ..RunAction::default()
        }))
    };
    assert_eq!(note(run_over("fixture.quote", "one\ntwo")), "> one\ntwo");
    assert_eq!(note(run_over("fixture.quote", "")), "> nil");
    assert_eq!(note(run_over("fixture.nosy", "one")), "nil");
    let too_much = "x".repeat(256 * 1024 + 1);
    let refused = run_over("fixture.quote", &too_much);
    assert!(reason(&refused).contains("over the 256 KiB"), "{}", reason(&refused));
    assert_eq!(note(run_over("fixture.nosy", &too_much)), "nil");
}

#[test]
fn a_window_sees_where_an_action_ran_out_of_budget() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    let answer = run("fixture.spin");
    let problem = reason(&answer);
    assert!(problem.contains("init.lua:6") && problem.contains("fixture.spin"), "{problem}");
    assert!(!problem.contains("Run with arguments"), "{problem}");

    let missing = run("fixture.echo");
    let problem = reason(&missing);
    assert!(problem.contains("needs `text`"), "{problem}");
    assert!(
        problem.contains("Run with arguments using `zeno action run fixture.echo`"),
        "{problem}"
    );
}

/// A key's arguments come from the config file, so that is where a wrong one is fixed. Running the
/// action some other way is still the advice where no binding gave them.
#[test]
fn a_key_whose_binding_gives_a_wrong_argument_says_which_binding_to_fix() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin_and(
        "[keymap]\n'fixture.echo' = 'cmd+opt+shift+['\n\
         [[keymap.bindings]]\naction = 'fixture.echo'\nchord = 'shift+cmd+j'\nargs = { text = 7 }\n\
         [[keymap.bindings]]\naction = 'fixture.whoami'\nchord = 'cmd+ctrl+f5'\nargs = { txt = 'hi' }",
    );
    let press = |action: &str, args_json: &str, daemon_id: &str| {
        let asked = RunAction {
            action: action.into(),
            args_json: args_json.into(),
            pane: "p1".into(),
            daemon_id: daemon_id.into(),
            ..RunAction::default()
        };
        reason(&dispatch(request::Payload::RunAction(asked))).to_string()
    };

    for (action, args_json, chord) in [
        ("fixture.echo", r#"{"text":7}"#, "cmd+shift+j"),
        ("fixture.echo", "", "cmd+opt+shift+["),
        ("fixture.whoami", r#"{"txt":"hi"}"#, "cmd+ctrl+f5"),
    ] {
        let said = press(action, args_json, "");
        let fix = format!("\n\nFix the `{chord}` binding in config.toml.");
        assert!(said.ends_with(&fix), "{chord}: {said}");
        assert!(!said.contains("zeno action run"), "{chord}: {said}");
    }
    for (args_json, daemon_id) in [(r#"{"text":8}"#, ""), ("", "local")] {
        let said = press("fixture.echo", args_json, daemon_id);
        assert!(said.contains("Run with arguments using `zeno action run fixture.echo`"), "{said}");
        assert!(!said.contains("config.toml"), "{said}");
    }
}

#[test]
fn a_question_comes_back_to_the_window_and_each_answer_brings_what_follows_it() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    let pick = question(run("fixture.ask"));
    assert_eq!((pick.plugin.as_str(), pick.title.as_str()), ("", "Which color?"), "built in");
    let Some(plugin_prompt::Asks::Pick(offered)) = &pick.asks else {
        panic!("a pick asked {:?}", pick.asks);
    };
    let labels: Vec<_> = offered.options.iter().map(|option| option.label.as_str()).collect();
    assert_eq!(labels, ["red", "green"]);
    let narrowed = dispatch(request::Payload::SearchPluginPrompt(SearchPluginPrompt {
        query: "gre".to_string(),
        pick: Some(offered.clone()),
    }));
    assert!(
        matches!(&narrowed.payload, Some(response::Payload::PluginPromptMatches(matches))
            if matches.options == [1] && matches.highlighted == Some(0)),
        "{narrowed:?}"
    );

    let input = question(answer(&pick, Some("green")));
    assert_eq!(input.title, "Name it");
    let Some(plugin_prompt::Asks::Input(asked)) = &input.asks else {
        panic!("an input asked {:?}", input.asks);
    };
    assert_eq!(asked.placeholder, "a name");
    assert_eq!(note(answer(&input, Some("otter"))), "green otter");

    // Dismissed, each in its turn.
    let pick = question(run("fixture.ask"));
    let input = question(answer(&pick, None));
    assert_eq!(note(answer(&input, None)), "none none");

    let again = answer(&input, Some("late"));
    assert!(undelivered(&again).contains("did not get your answer"), "{again:?}");
}

#[test]
fn an_answer_to_a_plugin_turned_off_meanwhile_is_told_as_undelivered() {
    use zeno_daemon_proto::{
        self as proto,
        session_request::{DisablePlugin, Request as S},
    };

    let _turn = zeno::testing::fresh_session();
    let daemon = window_with_the_plugin();
    let pick = question(run("fixture.ask"));
    let off = S::DisablePlugin(DisablePlugin { name: "fixture".into(), all_user: false });
    expect(&mut daemon.connect(), session(off), proto::Outcome::Done);

    let late = answer(&pick, Some("red"));
    assert!(undelivered(&late).contains("stopped or reloaded"), "{late:?}");
}

#[test]
fn a_confirm_reaches_the_window_ready_to_draw_and_its_yes_reaches_the_handler() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    let asked = question(run("fixture.restart"));
    let Some(plugin_prompt::Asks::Confirm(confirm)) = &asked.asks else {
        panic!("a confirm asked {:?}", asked.asks);
    };
    assert_eq!((confirm.label.as_str(), confirm.type_to_confirm.as_str()), ("Restart", ""));
    assert_eq!(confirm.tone(), OverlayCardTone::Error);
    assert!(!confirm.return_confirms, "an error takes more than Return");
    let Some(markdown_block::Kind::Paragraph(body)) = &confirm.body[0].kind else {
        panic!("the body is {:?}", confirm.body);
    };
    let runs: Vec<_> = body.runs.iter().map(|run| (run.text.as_str(), run.strong)).collect();
    assert_eq!(runs, [("It is ", false), ("live", true), (".", false)]);

    let yes = request::Payload::AnswerPluginPrompt(AnswerPluginPrompt {
        confirmed: true,
        ..answer_to(&asked, Some(""))
    });
    let refused = from_socket(yes.clone());
    assert!(reason(&refused).contains("answers it in the window"), "{refused:?}");
    assert_eq!(note(dispatch(yes)), "true");
}

#[test]
fn a_pick_of_several_reaches_the_window_whole_and_what_was_ticked_reaches_the_handler() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = window_with_the_plugin();

    for (ticked, given) in
        [(vec!["green".to_string(), "r".to_string()], "2: r green"), (vec![], "0: ")]
    {
        let asked = question(run("fixture.colors"));
        let Some(plugin_prompt::Asks::Pick(pick)) = &asked.asks else {
            panic!("a pick asked {:?}", asked.asks);
        };
        assert!(pick.multiple);
        let red = &pick.options[0];
        assert_eq!((red.id.as_str(), red.label.as_str()), ("r", "Red"));
        assert_eq!((red.detail.as_str(), red.section.as_str()), ("warm", "Suggested"));
        assert!(red.selected && !pick.options[1].selected);
        let ticked = answer_to_ticks(&asked, ticked);
        assert_eq!(note(dispatch(request::Payload::AnswerPluginPrompt(ticked))), given);
    }
}

fn answer_to_ticks(asked: &PluginPrompt, ids: Vec<String>) -> AnswerPluginPrompt {
    AnswerPluginPrompt { picked: Some(PluginPicked { ids }), ..answer_to(asked, None) }
}

#[test]
fn a_window_that_has_closed_still_ends_the_question_it_showed() {
    let _turn = zeno::testing::fresh_session();
    let daemon = window_with_the_plugin();
    let second = "window-2";
    let opened = dispatch(request::Payload::OpenWindow(OpenWindow {
        state_path: daemon.root().join("windows/window-2.toml").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }));
    assert!(
        matches!(&opened.payload, Some(response::Payload::Opened(opened)) if opened.window == second),
        "{opened:?}"
    );

    let pick = question(dispatch_for(second, run_request("fixture.ask")));
    assert_ok(&dispatch_for(second, request::Payload::CloseWindow(CloseWindow {})));
    let ended = dispatch_for(
        second,
        request::Payload::AnswerPluginPrompt(AnswerPluginPrompt {
            window_closed: true,
            ..answer_to(&pick, None)
        }),
    );
    // The handler went on to its second question, which it can ask nobody.
    assert!(reason(&ended).contains("only an action run from a window"), "{ended:?}");
}

#[test]
fn a_program_on_the_command_socket_runs_an_action_and_answers_no_question() {
    let _turn = zeno::testing::fresh_session();
    let daemon = window_with_the_plugin();
    make(&mut daemon.connect(), create("p2", in_new_tab("t2")));
    until(
        "p2 to appear in the window",
        || {
            let reply = from_socket_as("p2", run_request("fixture.whoami"));
            matches!(&reply.payload, Some(response::Payload::Ok(ok)) if ok.note == "p2")
        },
        || format!("it answers {:?}", from_socket_as("p2", run_request("fixture.whoami")).payload),
    );

    // Without from_pane, a socket caller sits in no pane even when targeting p1.
    assert_eq!(note(from_socket(run_request("fixture.whoami"))), "nobody");
    // With from_pane = p2 and target pane = p1, ctx.caller_pane is p2, not p1.
    assert_eq!(note(from_socket_as("p2", run_request("fixture.whoami"))), "p2");
    // With from_pane = p2 and no target pane, ctx.caller_pane is still p2.
    let no_target = request::Payload::RunAction(RunAction {
        action: "fixture.whoami".to_string(),
        ..RunAction::default()
    });
    assert_eq!(note(from_socket_as("p2", no_target)), "p2");

    let asking = from_socket(run_request("fixture.ask"));
    assert!(reason(&asking).contains("needs_window"), "{asking:?}");

    let pick = question(run("fixture.ask"));
    let refused = from_socket(request::Payload::AnswerPluginPrompt(answer_to(&pick, Some("red"))));
    assert!(reason(&refused).contains("answers it in the window"), "{refused:?}");
    question(answer(&pick, Some("red")));
}

/// A window on a daemon that runs the plugin, its keyboard on `p1`, once the plugin's actions
/// have reached it.
fn window_with_the_plugin() -> Daemon {
    window_with_the_plugin_and("")
}

/// The same, with `config` at the head of the window's config file.
fn window_with_the_plugin_and(config: &str) -> Daemon {
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", files)]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let mut log = crate::workspace::following_log(&daemon);
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config_with(config).to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    crate::workspace::until_plugins_pushed(&mut log);
    until(
        "the action to run and name p1 as its caller",
        || matches!(run("fixture.whoami").payload, Some(response::Payload::Ok(ok)) if ok.note == "p1"),
        || format!("it answers {:?}", run("fixture.whoami").payload),
    );
    daemon
}

/// A key's pick: no daemon named, the focused pane given.
fn run_request(action: &str) -> request::Payload {
    request::Payload::RunAction(RunAction {
        action: action.to_string(),
        pane: "p1".to_string(),
        ..RunAction::default()
    })
}

fn run(action: &str) -> Response {
    dispatch(run_request(action))
}

fn answer_to(prompt: &PluginPrompt, answer: Option<&str>) -> AnswerPluginPrompt {
    AnswerPluginPrompt {
        daemon_id: prompt.daemon_id.clone(),
        id: prompt.id,
        answer: answer.map(str::to_string),
        ..AnswerPluginPrompt::default()
    }
}

fn answer(prompt: &PluginPrompt, answer: Option<&str>) -> Response {
    dispatch(request::Payload::AnswerPluginPrompt(answer_to(prompt, answer)))
}

fn question(response: Response) -> PluginPrompt {
    match response.payload {
        Some(response::Payload::PluginPrompt(prompt)) => prompt,
        other => panic!("no question: {other:?}"),
    }
}

fn note(response: Response) -> String {
    match response.payload {
        Some(response::Payload::Ok(ok)) => ok.note,
        other => panic!("no outcome: {other:?}"),
    }
}

fn reason(response: &Response) -> &str {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => &failure.reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn undelivered(response: &Response) -> &str {
    match &response.payload {
        Some(response::Payload::PluginAnswerUndelivered(answer)) => &answer.reason,
        other => panic!("not undelivered: {other:?}"),
    }
}

fn dispatch(payload: request::Payload) -> Response {
    decoded(&zeno::dispatch(&Request::new(payload).encode_to_vec()))
}

fn dispatch_for(window: &str, payload: request::Payload) -> Response {
    decoded(&zeno::dispatch(&Request::new(payload).for_window(window).encode_to_vec()))
}

fn from_socket(payload: request::Payload) -> Response {
    decoded(&zeno::dispatch_from_socket(&Request::new(payload).encode_to_vec()))
}

fn from_socket_as(from_pane: &str, payload: request::Payload) -> Response {
    let mut request = Request::new(payload);
    request.from_pane = from_pane.to_string();
    decoded(&zeno::dispatch_from_socket(&request.encode_to_vec()))
}

fn decoded(reply: &[u8]) -> Response {
    Response::decode(reply).expect("the core answers with a response this build knows")
}

#[test]
fn workstation_actions_use_the_local_store_and_command_with_a_linked_pane() {
    use zeno::proto::{FocusTab, ReadWindow};
    use zeno_api::{self as api, event::Event as ApiEvent};
    use zeno_daemon_proto::{self as proto, msg_request};

    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let near: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", WORKSTATION_ACTION)];
    let far: &[(&str, &str)] = &[
        ("plugin.toml", MANIFEST),
        (
            "init.lua",
            r"
zeno.action('pane_route', {title = 'Pane route', pane = 'required'}, function(ctx)
  return 'ran on ' .. ctx.pane.pane .. ' at the linked daemon'
end)
",
        ),
    ];
    let laptop = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", near)]);
    let devenv = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", far)]);
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    make(&mut devenv.connect(), create("p9", in_new_tab("t9")));

    let mut events = laptop.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut link = laptop.connect();
    link.send(proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(msg_request::Caller { as_name: Some("app".into()), ..Default::default() }),
        request: Some(msg_request::Request::Peer(msg_request::Peer {
            name: "devenv".into(),
            socket: devenv.socket_path().to_string_lossy().into_owned(),
        })),
    }));
    events.event_matching("the linked pane to reach the workstation", |event| {
        matches!(&event.event, Some(ApiEvent::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "p9"))
    });
    let mut logs = [&laptop, &devenv].map(crate::workspace::following_log);
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: laptop
            .zeno_config_naming("laptop", &[("devenv", &devenv)])
            .to_string_lossy()
            .into_owned(),
        state_path: laptop.root().join("windows/window-1.toml").to_string_lossy().into_owned(),
        tab_holders_path: laptop.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Default::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    logs.iter_mut().for_each(crate::workspace::until_plugins_pushed);
    until(
        "both panes to be visible to the shell",
        || {
            matches!(dispatch(request::Payload::ReadWindow(ReadWindow::default())).payload,
            Some(response::Payload::Window(window)) if window.panes.iter().any(|pane| pane.pane_id == "p9"))
        },
        String::new,
    );
    let focus = |tab: &str| FocusTab { tab_id: tab.into(), ..Default::default() };
    assert_ok(&dispatch(request::Payload::FocusTab(focus("t9"))));

    until(
        "the workstation action to match the linked keyboard pane",
        || workstation_omni().is_some(),
        String::new,
    );
    let run = |request| note(dispatch(request::Payload::RunAction(request)));
    let key = RunAction { action: "fixture.where".into(), pane: "p9".into(), ..Default::default() };
    assert_eq!(run(key), "key p9 devenv t9 window-1 1 local-command");
    let listed = workstation_omni().unwrap();
    assert_eq!(listed.daemon_id, "laptop");
    let picked = RunAction { action: listed.id, daemon_id: listed.daemon_id, ..Default::default() };
    assert_eq!(run(picked), "omni p9 devenv t9 window-1 2 local-command");
    let pane_route =
        RunAction { action: "fixture.pane_route".into(), pane: "p9".into(), ..Default::default() };
    assert_eq!(run(pane_route), "ran on p9 at the linked daemon");

    assert_ok(&dispatch(request::Payload::FocusTab(focus("t1"))));
    let menu = |kind: ContextMenuKind, pane: &str, tab: &str| {
        let reply = dispatch(request::Payload::ReadContextMenuActions(ReadContextMenuActions {
            menu: kind.into(),
            daemon_id: "devenv".into(),
            pane_id: pane.into(),
            tab_id: tab.into(),
            ..Default::default()
        }));
        let Some(response::Payload::ContextMenuActions(actions)) = reply.payload else {
            panic!("expected menu actions, got {reply:?}")
        };
        actions
            .items
            .into_iter()
            .filter_map(|item| item.run)
            .find(|run| run.action == "fixture.where")
            .expect("workstation action in the menu")
    };
    assert_eq!(
        run(menu(ContextMenuKind::Pane, "p9", "")),
        "omni p9 devenv t9 window-1 3 local-command"
    );
    assert_eq!(
        run(menu(ContextMenuKind::Tab, "", "t9")),
        "omni none devenv t9 window-1 4 local-command"
    );
}

fn workstation_omni() -> Option<zeno::proto::OmniBarPluginAction> {
    let reply = dispatch(request::Payload::SearchOmniBar(SearchOmniBar {
        query: ">".into(),
        ..Default::default()
    }));
    let Some(response::Payload::OmniBarResults(found)) = reply.payload else { return None };
    found.items.into_iter().find_map(|item| match item.item {
        Some(omni_bar_item::Item::PluginAction(action)) if action.id == "fixture.where" => {
            Some(action)
        }
        _ => None,
    })
}

const WORKSTATION_ACTION: &str = r"
zeno.action('where', {
  title = 'Route to workstation', run_on = 'workstation', menus = {'omni', 'pane', 'tab'},
  when = {daemon = 'devenv'},
}, function(ctx)
  local n = (zeno.store:get('calls') or 0) + 1
  assert(zeno.store:set('calls', n))
  local command = zeno.exec({'/usr/bin/printf', 'local-command'})
  assert(command.ok)
  return table.concat({
    ctx.caller, ctx.pane and ctx.pane.pane or 'none', ctx.daemon, ctx.tab, ctx.window,
    n, command.stdout
  }, ' ')
end)
";
