//! A plugin typing raw text and keys into the panes of its own daemon, and reading them.

use crate::support::*;
use crate::turn::say;
use std::time::{Duration, Instant};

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
zeno.action("read", {
  title = "Read", args = { pane = { type = "string" }, opts = { type = "string" } },
}, function(ctx)
  local read, why = zeno.pane.read(ctx.args.pane, zeno.json.decode(ctx.args.opts))
  return zeno.json.encode(read or { refused = why })
end)
zeno.action("read_in_handler", { title = "Read in a handler", pane = "required" }, function(ctx)
  local id = ctx.pane.pane
  -- The budget is checked every 10,000 instructions, so a handler that only read could pass it
  -- unseen.
  local function spend() local steps = 0 for _ = 1, 50000 do steps = steps + 1 end end
  zeno.after("0s", function()
    local page = zeno.pane.read(id)
    spend()
    zeno.store:set("bytes", #page.text)
  end)
  for key, text in pairs({ found = "printed", too_many = "x", every_row = ("x"):rep(79) }) do
    zeno.after("0s", function()
      local found, why = zeno.pane.read(id, { find = text })
      spend()
      zeno.store:set(key, why or #found.rows)
    end)
  end
end)
zeno.action("bytes", { title = "Bytes read" }, function()
  return tostring(zeno.store:get("bytes") or "")
end)
zeno.action("found", { title = "Rows found" }, function()
  local found, too_many = zeno.store:get("found"), zeno.store:get("too_many")
  local every_row = zeno.store:get("every_row")
  if not (found and too_many and every_row) then return "" end
  return table.concat({ found, too_many, every_row }, "|")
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
    run_with(daemon, action, Some(pane.to_string()), args)
}

fn run_with(
    daemon: &Daemon,
    action: &str,
    pane: Option<String>,
    args: &serde_json::Value,
) -> String {
    let run = api::RunPluginAction {
        action: format!("typist.{action}"),
        args_json: args.to_string(),
        pane,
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
    assert!(held[3].contains("holds a draft"), "{held:?}");
    assert!(!held[3].contains("half typed"), "an ending is kept on disk: {held:?}");
    let late = serde_json::json!({ "text": "late", "append": true, "give_up_after": "0s" });
    assert_eq!(send(&daemon, "p1", &late)[..2], ["gave_up", "not_ready"]);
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

/// What `zeno.pane.read` gave the plugin, or `{ refused = reason }`.
fn read(daemon: &Daemon, pane: &str, opts: &serde_json::Value) -> serde_json::Value {
    let args = serde_json::json!({ "pane": pane, "opts": opts.to_string() });
    serde_json::from_str(&run_with(daemon, "read", None, &args)).expect("the read as JSON")
}

#[test]
fn a_plugin_reads_the_pages_and_matches_the_api_reads() {
    use api::read_pane::Rows;

    let daemon = daemon();
    let mut control = daemon.connect();
    let counting = proto::pane_request::Create {
        command: Some("seq 1 40; exec sleep 600".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, counting);
    until_text(&mut control, "p1", "40");

    let from = Rows::From(api::RowsFrom { row: 3, count: 2 });
    for (opts, rows) in [
        (serde_json::json!({}), None),
        (serde_json::json!({ "rows": 5 }), Some(Rows::Newest(5))),
        (serde_json::json!({ "from": 3, "count": 2 }), Some(from)),
    ] {
        let asked = daemon.api().ask(read_pane("p1", rows));
        let page = asked.pane_text();
        let expected = serde_json::json!({
            "text": page.text, "first_row": page.first_row, "rows": page.rows,
            "oldest_row": page.oldest_row, "end_row": page.end_row, "turn_moved": false,
        });
        assert_eq!(read(&daemon, "p1", &opts), expected, "{opts}");
    }
    let found = read(&daemon, "p1", &serde_json::json!({ "find": "40" }));
    let row = found["rows"][0].clone();
    assert_eq!(found, serde_json::json!({ "rows": [row], "alternate": false }));
    let page = read(&daemon, "p1", &serde_json::json!({ "from": row, "count": 1 }));
    assert_eq!(page["text"], "40");
}

#[test]
fn a_plugin_reads_the_last_turn_once_one_has_started() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let turn = serde_json::json!({ "turn": true });
    assert_eq!(read(&daemon, "p1", &turn), serde_json::json!({ "refused": "cannot" }));

    daemon.unblock_agent_unasked();
    daemon.until_agent("p1", proto::AgentState::Working);
    say(&daemon, &mut control, "the turn's report");
    let page = read(&daemon, "p1", &turn);
    assert!(page["text"].as_str().unwrap().starts_with("the turn's report"), "{page}");
    assert_eq!(page["turn_row"], page["first_row"]);
}

#[test]
fn a_pane_that_cannot_be_read_gives_the_plugin_a_reason() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let canvas = proto::pane_request::CreateCanvas {
        pane: "c1".into(),
        placement: Some(in_new_tab("t1")),
        document: Some(proto::CanvasDocument {
            kind: proto::CanvasKind::Markdown.into(),
            body: b"text".to_vec(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let canvas = pane(proto::pane_request::Request::CreateCanvas(canvas));
    expect(&mut control, canvas, proto::Outcome::Done);
    for opts in [serde_json::json!({}), serde_json::json!({ "find": "text" })] {
        assert_eq!(read(&daemon, "c1", &opts), serde_json::json!({ "refused": "invalid" }));
        assert_eq!(read(&daemon, "p9", &opts), serde_json::json!({ "refused": "no_pane" }));
    }
}

/// The largest page a read gives and a search of a full default scrollback both run on the
/// plugin's own thread, and have to leave a handler within its CPU budget.
#[test]
fn a_handler_can_read_the_largest_page_and_search_a_full_scrollback() {
    const LARGEST_PAGE_BYTES: usize = 4 << 20;
    let daemon = daemon();
    let mut control = daemon.connect();
    let line = "x".repeat(79);
    let printing = proto::pane_request::Create {
        command: Some(format!("yes {line} | head -100000; echo printed; exec sleep 600")),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, printing);
    until_some("the last line", || {
        let newest = daemon.api().ask(read_pane("p1", Some(api::read_pane::Rows::Newest(1))));
        (newest.pane_text().text.trim_end() == "printed").then_some(())
    });
    run(&daemon, "read_in_handler", "p1", &serde_json::json!({}));
    let read: usize = until_some("the handler to finish its read", || {
        run_with(&daemon, "bytes", None, &serde_json::json!({})).trim().parse().ok()
    });
    assert!((LARGEST_PAGE_BYTES - 100..=LARGEST_PAGE_BYTES).contains(&read), "{read} bytes");
    // On a busy machine a search can be charged more CPU time than its handler may spend, which
    // ends the handler, so searches that have not finished are asked for again.
    let mut asked = Instant::now();
    let found = until_some("the handlers to finish their searches", || {
        if asked.elapsed() > Duration::from_secs(5) {
            run(&daemon, "read_in_handler", "p1", &serde_json::json!({}));
            asked = Instant::now();
        }
        let found = run_with(&daemon, "found", None, &serde_json::json!({}));
        (!found.trim().is_empty()).then_some(found)
    });
    assert_eq!(found.trim(), "1|cannot|cannot");
}
