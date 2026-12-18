//! A plugin typing raw text and keys into the panes of its own daemon.

use crate::support::*;

const MANIFEST: &str = "name = \"typist\"\nversion = \"1.0.0\"\napi = \"0.10\"\n";

/// Sends what its arguments say, and gives back how it ended.
const INIT: &str = r#"
zeno.action("send", {
  title = "Send", pane = "required", args = { opts = { type = "string" } },
}, function(ctx)
  local opts = zeno.json.decode(ctx.args.opts)
  opts.await = true
  local sent = zeno.pane.send(ctx.pane, opts)
  return table.concat({ sent.outcome, sent.reason or "", sent.guard or "", sent.message or "" }, "|")
end)
zeno.action("burst", { title = "Burst", pane = "required" }, function(ctx)
  for index = 1, 8 do
    zeno.pane.send(ctx.pane, { text = "echo n" .. index .. " >> burst", enter = true })
  end
  zeno.pane.send(ctx.pane, { text = "touch burst-done", enter = true })
end)
"#;

fn daemon() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    Daemon::start_detecting_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("typist", files)])
}

fn run(daemon: &Daemon, action: &str, pane: &str, args: &serde_json::Value) -> String {
    let run = api::RunPluginAction {
        action: format!("typist.{action}"),
        args_json: args.to_string(),
        pane: Some(pane.to_string()),
        caller_pane: None,
    };
    let request = api::plugin_request::Request::RunAction(run);
    let asked = daemon
        .api()
        .ask(api::request::Request::Plugin(api::PluginRequest { request: Some(request) }));
    match asked.answer.detail {
        Some(api::answer::Detail::PluginActionOutcome(outcome)) => {
            assert_eq!(outcome.stderr, "", "{outcome:?}");
            outcome.stdout
        }
        other => panic!("no action outcome: {other:?}"),
    }
}

/// How a send ended: its outcome, reason, guard and message.
fn send(daemon: &Daemon, pane: &str, opts: &serde_json::Value) -> [String; 4] {
    let said = run(daemon, "send", pane, &serde_json::json!({ "opts": opts.to_string() }));
    let mut parts = said.splitn(4, '|').map(str::to_string);
    std::array::from_fn(|_| parts.next().expect("four parts"))
}

#[test]
fn a_plugin_types_text_and_keys_into_a_plain_shell() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    let line = serde_json::json!({ "text": "echo sent-$((6*7))", "enter": true, "confirm": true });
    assert_eq!(send(&daemon, "p1", &line)[..2], ["done", ""]);
    until_text(&mut control, "p1", "sent-42");

    assert_eq!(
        send(&daemon, "p1", &serde_json::json!({ "text": "cat", "enter": true }))[0],
        "done"
    );
    let interrupt = serde_json::json!({ "keys": ["ctrl+c"], "confirm": true });
    assert_eq!(send(&daemon, "p1", &interrupt)[0], "done");
    let after = serde_json::json!({ "text": "echo after-$((6*7))", "enter": true });
    assert_eq!(send(&daemon, "p1", &after)[0], "done");
    until_text(&mut control, "p1", "after-42");
}

#[test]
fn a_send_that_cannot_be_typed_is_refused_with_its_reason_and_types_nothing() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    let nothing = send(&daemon, "p1", &serde_json::json!({}));
    assert_eq!(nothing[..2], ["refused", "invalid"]);
    let unread = serde_json::json!({ "text": "marker", "keys": ["no-such-key"] });
    let unread = send(&daemon, "p1", &unread);
    assert_eq!(unread[..2], ["refused", "invalid"]);
    assert!(unread[3].contains("nothing was sent"), "{unread:?}");
    let stale = serde_json::json!({ "text": "marker", "expect": { "context_generation": 99 } });
    assert_eq!(send(&daemon, "p1", &stale)[..3], ["refused", "guard", "context_generation"]);
    let shown = daemon.api().ask(read_pane("p1", None)).pane_text().text.clone();
    assert!(!shown.contains("marker"), "{shown}");
}

#[test]
fn a_line_the_terminal_would_lose_is_refused_unless_forced() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let receiving = proto::pane_request::Create {
        command: Some(format!(
            "{}; echo receiving; exec cat",
            zeno_harness::stty("icanon icrnl -inlcr -igncr echo")
        )),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, receiving);
    until_text(&mut control, "p1", "receiving");

    let long = "x".repeat(5000);
    let refused = send(&daemon, "p1", &serde_json::json!({ "text": long }));
    assert_eq!(refused[..2], ["refused", "invalid"]);
    assert!(refused[3].contains("bytes per line"), "{refused:?}");
    let forced = serde_json::json!({ "text": long, "force": true });
    assert_eq!(send(&daemon, "p1", &forced)[0], "done");
}

#[test]
fn text_for_an_agent_whose_prompt_holds_a_draft_is_refused_unless_appended() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    assert_eq!(send(&daemon, "p1", &serde_json::json!({ "text": "half typed" }))[0], "done");
    let held = until_some("the draft to be seen", || {
        let held = send(&daemon, "p1", &serde_json::json!({ "text": " more" }));
        (held[0] == "refused").then_some(held)
    });
    assert_eq!(held[1], "not_ready");
    assert!(held[3].contains("half typed"), "{held:?}");
    let added = serde_json::json!({ "text": " and added", "append": true });
    assert_eq!(send(&daemon, "p1", &added)[0], "done");
}

/// A pane that takes a send without showing it leaves the plugin unable to tell, which is not a
/// refusal: a refused send may be tried again, and this one was typed.
#[test]
fn a_typed_send_the_pane_never_shows_ends_unknown() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let silent = proto::pane_request::Create {
        command: Some(format!("{}; echo silent; sleep 600", zeno_harness::stty("-echo"))),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, silent);
    until_text(&mut control, "p1", "silent");
    let sent = serde_json::json!({ "text": "unseen", "confirm": true });
    let ended = send(&daemon, "p1", &sent);
    assert_eq!(ended[..2], ["unknown", "interrupted"]);
    assert!(ended[3].contains("nothing on it changed"), "{ended:?}");
}

#[test]
fn sends_made_in_a_row_are_typed_in_that_order() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let directory = daemon.root().join("home");
    let shell = proto::pane_request::Create {
        directory: Some(directory.display().to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, shell);
    until_text(&mut control, "p1", "$");
    run(&daemon, "burst", "p1", &serde_json::json!({}));
    until_some("the last line to run", || directory.join("burst-done").exists().then_some(()));
    let order = std::fs::read_to_string(directory.join("burst")).unwrap();
    let expected: Vec<String> = (1..=8).map(|index| format!("n{index}")).collect();
    assert_eq!(order.lines().collect::<Vec<_>>(), expected);
}
