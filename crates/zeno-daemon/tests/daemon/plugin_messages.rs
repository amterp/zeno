//! A plugin reading the log of a group, on its own daemon or a linked one.

use serde_json::json;

use crate::linked::{cut, join, link, named, post};
use crate::support::*;

const MANIFEST: &str = "name = \"clerk\"\nversion = \"1.0.0\"\napi = \"0.10\"\n";

const INIT: &str = r#"
zeno.action("history", {
  title = "History", args = { group = { type = "string" }, opts = { type = "string" } },
}, function(ctx)
  local page, why = zeno.msg.history(ctx.args.group, zeno.json.decode(ctx.args.opts))
  return zeno.json.encode(page or { refused = why })
end)
zeno.action("history_in_handler", {
  title = "History in a handler", args = { group = { type = "string" } },
}, function(ctx)
  local group = ctx.args.group
  zeno.after("0s", function()
    local page = zeno.msg.history(group, { limit = 1000 })
    -- The budget is checked every 10,000 instructions, so a handler that only read could pass it
    -- unseen.
    local steps = 0
    for _ = 1, 50000 do steps = steps + 1 end
    zeno.store:set("entries", #page.entries)
  end)
end)
zeno.action("entries", { title = "Entries read" }, function()
  return tostring(zeno.store:get("entries") or "")
end)
"#;

fn clerk(environment: &[(&str, &str)]) -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    Daemon::start_with_plugins_and_environment(binary, &[("clerk", files)], environment)
}

fn run(daemon: &Daemon, action: &str, args: &serde_json::Value) -> String {
    let run = api::RunPluginAction {
        action: format!("clerk.{action}"),
        args_json: args.to_string(),
        ..Default::default()
    };
    let request = api::plugin_request::Request::RunAction(run);
    let request = api::request::Request::Plugin(api::PluginRequest { request: Some(request) });
    match daemon.api().ask(request).answer.detail {
        Some(api::answer::Detail::PluginActionOutcome(outcome)) => {
            assert_eq!(outcome.stderr, "", "{outcome:?}");
            outcome.stdout
        }
        other => panic!("no action outcome: {other:?}"),
    }
}

fn read(daemon: &Daemon, group: &str, opts: &serde_json::Value) -> serde_json::Value {
    let args = json!({ "group": group, "opts": opts.to_string() });
    serde_json::from_str(&run(daemon, "history", &args)).expect("a page as JSON")
}

/// The page the API gives for the same range, as a plugin sees one: absent fields left out.
fn api_page(daemon: &Daemon, group: &str, after: u64, through: u64) -> serde_json::Value {
    let asked = daemon.api().ask(history(group, after, through));
    let mut page = api::json::message_json("zeno.api.Page", asked.page());
    without_nulls(&mut page);
    page
}

fn without_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            fields.retain(|_, held| !held.is_null());
            fields.values_mut().for_each(without_nulls);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(without_nulls),
        _ => {}
    }
}

fn numbers(page: &serde_json::Value) -> Vec<u64> {
    let entries = page["entries"].as_array().expect("entries");
    entries.iter().map(|entry| entry["number"].as_u64().expect("a number")).collect()
}

/// A group `g` whose log is its making, the joins of `a` and `b`, and `posts` posts.
fn group_with_posts(control: &mut Control, posts: usize) {
    join(control, &named("a"), "a", "g");
    join(control, &named("b"), "b", "g");
    for index in 1..=posts {
        let body = format!("post {index}");
        expect(control, post(&named("a"), Some("g"), &["b"], &body), proto::Outcome::Done);
    }
}

#[test]
fn a_plugin_reads_the_history_the_api_reads() {
    let daemon = clerk(&[]);
    group_with_posts(&mut daemon.connect(), 5);

    let whole = read(&daemon, "g", &json!({}));
    assert_eq!(whole, api_page(&daemon, "g", 0, 0));
    let all = numbers(&whole);
    let newest = *all.last().unwrap();
    assert_eq!(whole["entries"].as_array().unwrap().last().unwrap()["post"]["body"], "post 5");

    let range = read(&daemon, "g", &json!({ "after": newest - 3, "before": newest }));
    assert_eq!(range, api_page(&daemon, "g", newest - 3, newest - 1));
    assert_eq!(numbers(&range), [newest - 2, newest - 1]);

    let page = read(&daemon, "g", &json!({ "limit": 2 }));
    assert_eq!((numbers(&page), &page["more"]), (vec![newest - 1, newest], &json!(true)));
    let older = read(&daemon, "g", &json!({ "limit": 100, "before": newest - 1 }));
    assert_eq!((numbers(&older), &older["more"]), (all[..all.len() - 2].to_vec(), &json!(false)));
    for before in [0, 1] {
        assert!(numbers(&read(&daemon, "g", &json!({ "before": before }))).is_empty());
    }

    assert_eq!(read(&daemon, "nowhere", &json!({})), json!({ "refused": "no_group" }));
}

/// The most entries one read gives are turned into tables on the plugin's own thread, and have to
/// leave a handler within its CPU budget.
#[test]
fn a_handler_can_read_the_most_entries_a_page_holds() {
    let daemon = clerk(&[]);
    group_with_posts(&mut daemon.connect(), 1000);
    run(&daemon, "history_in_handler", &json!({ "group": "g" }));
    let read: usize = until_some("the handler to finish its read", || {
        run(&daemon, "entries", &json!({})).trim().parse().ok()
    });
    assert_eq!(read, 1000);
}

#[test]
fn a_plugin_reads_the_history_of_a_group_kept_on_the_linked_machine() {
    let (near, far) = (clerk(&[]), daemon());
    group_with_posts(&mut far.connect(), 3);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    until_some("the far group to be known here", || {
        let asked = near.api().ask(history("g@far", 0, 0));
        (asked.outcome() == api::Outcome::Done).then_some(())
    });

    let page = read(&near, "g@far", &json!({}));
    assert_eq!(page, api_page(&near, "g@far", 0, 0));
    assert_eq!(page["group"], "g@far");
    let newest = &page["entries"].as_array().unwrap().last().unwrap()["post"];
    assert_eq!((&newest["author"], &newest["to"]), (&json!("a@far"), &json!(["b@far"])));
    let last = read(&near, "g@far", &json!({ "limit": 1 }));
    assert_eq!((numbers(&last).len(), &last["more"]), (1, &json!(true)));

    cut(holding, &mut near_log, &mut far_log, 1);
    assert_eq!(read(&near, "g@far", &json!({})), json!({ "refused": "unreachable" }));
}

#[test]
fn reading_history_from_a_linked_daemon_that_predates_it_returns_peer_too_old() {
    let (near, far) = (clerk(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]), daemon());
    group_with_posts(&mut far.connect(), 1);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    until_some("the far group to be known here", || {
        let read = read(&near, "g@far", &json!({}));
        (read != json!({ "refused": "no_group" })).then(|| {
            assert_eq!(read, json!({ "refused": "peer_too_old" }));
        })
    });
}
