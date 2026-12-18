//! A plugin reading and changing message groups, on its own daemon or a linked one, and a program
//! changing them through the API.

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
zeno.action("change", {
  title = "Change", args = {
    verb = { type = "string" }, group = { type = "string" },
    members = { type = "string" }, opts = { type = "string" },
  },
}, function(ctx)
  local args = ctx.args
  local opts = args.opts and zeno.json.decode(args.opts) or {}
  if opts.await == nil then opts.await = true end
  local intent
  if args.members then
    intent = zeno.msg[args.verb](args.group, zeno.json.decode(args.members), opts)
  else
    intent = zeno.msg[args.verb](args.group, opts)
  end
  return zeno.json.encode({
    outcome = intent.outcome, reason = intent.reason, already = intent.already,
  })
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

/// Runs a `zeno.msg` verb to its end, as `outcome`, `reason` and `already`.
fn change(daemon: &Daemon, args: &serde_json::Value) -> (String, String, bool) {
    let mut args = args.clone();
    for nested in ["members", "opts"] {
        if let Some(value) = args.get_mut(nested) {
            *value = json!(value.to_string());
        }
    }
    let ended: serde_json::Value =
        serde_json::from_str(&run(daemon, "change", &args)).expect("an ending as JSON");
    let word = |name: &str| ended[name].as_str().unwrap_or_default().to_string();
    (word("outcome"), word("reason"), ended["already"] == json!(true))
}

fn done() -> (String, String, bool) {
    ("done".into(), String::new(), false)
}

fn already_so() -> (String, String, bool) {
    ("done".into(), String::new(), true)
}

fn refused(reason: &str) -> (String, String, bool) {
    ("refused".into(), reason.into(), false)
}

fn groups(daemon: &Daemon) -> Vec<api::Group> {
    daemon.api().subscribe(&[api::Topic::Messages]).snapshot().groups.clone()
}

/// A group as the API tells of it, once `is` holds of it.
fn group_once(daemon: &Daemon, group: &str, is: impl Fn(&api::Group) -> bool) -> api::Group {
    until_some("the group to stand as the test expects", || {
        groups(daemon).into_iter().find(|held| held.group == group && is(held))
    })
}

fn has_group(daemon: &Daemon, group: &str) -> bool {
    groups(daemon).iter().any(|held| held.group == group)
}

fn policy(held: &api::Group) -> &api::Policy {
    held.policy.as_ref().expect("a group's policy")
}

#[test]
fn a_plugin_makes_changes_and_deletes_a_group_that_only_its_director_may_change() {
    let daemon = clerk(&[]);
    let mut control = daemon.connect();
    for name in ["a", "b", "c"] {
        join(&mut control, &named(name), name, "lobby");
    }
    let make = json!({
        "verb": "group_new", "group": "g",
        "opts": { "operation": "make", "members": ["a", "b"],
                  "policy": { "membership": ["a"], "delivery": "when_idle" } },
    });
    assert_eq!(change(&daemon, &make), done());
    assert_eq!(change(&daemon, &make), already_so());
    let group = group_once(&daemon, "g", |_| true);
    assert_eq!(group.members, ["a", "b"], "Zeno made it and is no member");
    assert_eq!(policy(&group).membership, ["a"]);
    assert_eq!(policy(&group).delivery(), api::Delivery::WhenIdle);
    assert!(policy(&group).ring.contains_key("*"), "a field left out starts as any group's does");

    let again = json!({
        "verb": "group_new", "group": "g", "opts": { "operation": "again", "members": ["c"] },
    });
    assert_eq!(change(&daemon, &again), refused("exists"));

    let set = json!({
        "verb": "group_set", "group": "g", "opts": { "policy": { "delivery": "now" } },
    });
    assert_eq!(change(&daemon, &set), done());
    let set = group_once(&daemon, "g", |held| policy(held).delivery() == api::Delivery::Now);
    assert_eq!(policy(&set).membership, ["a"], "a field left out is kept");

    let members = |verb: &str, members: &[&str]| {
        change(&daemon, &json!({ "verb": verb, "group": "g", "members": members }))
    };
    assert_eq!(members("group_add", &["c", "nobody"]), refused("not_member"));
    assert_eq!(group_once(&daemon, "g", |_| true).members, ["a", "b"], "a refusal adds nobody");
    assert_eq!(members("group_add", &["c"]), done());
    assert_eq!(members("group_add", &["c"]), already_so());
    assert_eq!(members("group_remove", &["c"]), done());
    assert_eq!(members("group_remove", &["c"]), refused("not_member"));

    let on = |verb: &str| change(&daemon, &json!({ "verb": verb, "group": "g" }));
    assert_eq!((on("resume"), on("pause"), on("pause")), (already_so(), done(), already_so()));
    assert!(group_once(&daemon, "g", |held| held.paused).paused);
    assert_eq!((on("resume"), on("group_delete")), (done(), done()));
    assert!(!has_group(&daemon, "g"));
    assert_eq!(on("group_delete"), refused("no_group"));
}

#[test]
fn a_group_whose_member_means_nobody_is_not_made() {
    let daemon = clerk(&[]);
    let make = json!({
        "verb": "group_new", "group": "g", "opts": { "operation": "make", "members": ["nobody"] },
    });
    assert_eq!(change(&daemon, &make), refused("not_member"));
    assert!(!has_group(&daemon, "g"));
}

#[test]
fn a_plugin_changes_a_group_where_the_linked_machine_keeps_it() {
    let (near, far) = (clerk(&[]), daemon());
    join(&mut near.connect(), &named("c"), "c", "lobby");
    let mut control = far.connect();
    group_with_posts(&mut control, 0);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    group_once(&near, "g@far", |_| true);

    let set = json!({
        "verb": "group_set", "group": "g@far",
        "opts": { "policy": { "membership": ["a@far", "c"] } },
    });
    assert_eq!(change(&near, &set), done());
    let held = group_once(&far, "g", |held| policy(held).membership.len() == 2);
    // The far daemon names this machine by its host name.
    let c_there = policy(&held).membership[1].clone();
    assert_eq!(policy(&held).membership[0], "a", "names are the home's own there");
    assert!(c_there.starts_with("c@"), "{c_there}");
    assert!(policy(&held).ring.contains_key("*"), "the home keeps the fields left out");

    let add = json!({ "verb": "group_add", "group": "g@far", "members": ["c"] });
    assert_eq!(change(&near, &add), done());
    let held = group_once(&far, "g", |held| held.members.len() == 3);
    assert_eq!(held.members, ["a", "b", c_there.as_str()]);
    let on = |verb: &str| change(&near, &json!({ "verb": verb, "group": "g@far" }));
    assert_eq!((on("pause"), on("pause")), (done(), already_so()));
    assert_eq!((on("resume"), on("group_delete")), (done(), done()));
    assert!(!has_group(&far, "g"));
}

/// Nobody on the program's machine is in the group, so its daemon holds no copy of it.
#[test]
fn a_program_changes_a_linked_machines_group_that_nobody_here_is_in() {
    use api::msg_request::Request as Msg;
    let (near, far) = (daemon(), daemon());
    join(&mut near.connect(), &named("c"), "c", "lobby");
    group_with_posts(&mut far.connect(), 0);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    group_once(&near, "g@far", |_| true);

    let pause = || Msg::Pause(api::PauseGroup { group: "g@far".into(), ..Default::default() });
    let paused = ask(&near, pause());
    assert_eq!(paused.outcome(), api::Outcome::Done, "{paused:?}");
    group_once(&far, "g", |held| held.paused);
    assert_eq!(ask(&near, pause()).outcome(), api::Outcome::AlreadySo);

    let set = Msg::GroupSet(api::GroupSet {
        group: "g@far".into(),
        r#as: "c".into(),
        policy: Some(api::Policy { membership: vec!["a@far".into()], ..Default::default() }),
        fields: vec!["membership".into()],
        ..Default::default()
    });
    assert_eq!(ask(&near, set).outcome(), api::Outcome::Done);
    group_once(&far, "g", |held| policy(held).membership == ["a"]);
    let delete = Msg::GroupDelete(api::GroupDelete { group: "g@far".into(), ..Default::default() });
    assert_eq!(ask(&near, delete).refusal(), api::Refusal::Policy, "its home holds it to that");
    assert!(has_group(&far, "g"));
}

#[test]
fn a_member_added_by_its_panes_callsign_is_removed_by_it() {
    let daemon = clerk(&[]);
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    make(&mut control, create("p1", in_new_tab("t1")));
    let pane = snapshot(&mut control).panes.into_iter().find(|held| held.pane == "p1");
    let callsign = pane.and_then(|held| held.callsign).expect("a callsign");

    let members =
        |verb: &str| change(&daemon, &json!({ "verb": verb, "group": "g", "members": [callsign] }));
    assert_eq!(members("group_add"), done());
    assert_eq!(group_once(&daemon, "g", |_| true).members.len(), 2);
    assert_eq!(members("group_remove"), done());
    assert_eq!(group_once(&daemon, "g", |_| true).members, ["a"]);
    assert_eq!(members("group_remove"), refused("not_member"));
}

#[test]
fn a_linked_machines_pane_is_removed_by_the_callsign_that_added_it() {
    let (near, far) = (clerk(&[]), daemon());
    join(&mut near.connect(), &named("a"), "a", "g");
    let mut control = far.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let pane = snapshot(&mut control).panes.into_iter().find(|held| held.pane == "p1");
    let callsign = format!("{}@far", pane.and_then(|held| held.callsign).expect("a callsign"));
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);

    let members =
        |verb: &str| change(&near, &json!({ "verb": verb, "group": "g", "members": [callsign] }));
    assert_eq!(members("group_add"), done());
    assert_eq!(group_once(&near, "g", |_| true).members.len(), 2);
    assert_eq!(members("group_remove"), done());
    assert_eq!(group_once(&near, "g", |_| true).members, ["a"]);
}

#[test]
fn a_linked_daemon_that_would_reset_a_policy_is_sent_no_change() {
    let (near, far) = (clerk(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]), daemon());
    group_with_posts(&mut far.connect(), 0);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    group_once(&near, "g@far", |_| true);
    let before = group_once(&far, "g", |_| true);

    let set = json!({
        "verb": "group_set", "group": "g@far", "opts": { "policy": { "delivery": "when_idle" } },
    });
    assert_eq!(change(&near, &set), refused("peer_too_old"));
    let delete = json!({ "verb": "group_delete", "group": "g@far" });
    assert_eq!(change(&near, &delete), refused("peer_too_old"));
    assert_eq!(group_once(&far, "g", |_| true), before);
}

fn ask(daemon: &Daemon, asked: api::msg_request::Request) -> api::Answer {
    let request = api::MsgRequest { request: Some(asked) };
    daemon.api().ask(api::request::Request::Msg(request)).answer
}

#[test]
fn a_program_is_held_to_a_groups_membership_and_to_its_operation() {
    use api::msg_request::Request as Msg;
    let daemon = daemon();
    let mut control = daemon.connect();
    for name in ["a", "b"] {
        join(&mut control, &named(name), name, "lobby");
    }
    let new = |operation: &str| {
        Msg::GroupNew(api::GroupNew {
            operation: operation.into(),
            group: "g".into(),
            r#as: "a".into(),
            members: vec!["b".into()],
            policy: Some(api::Policy { membership: vec!["a".into()], ..Default::default() }),
            fields: vec!["membership".into()],
            ..Default::default()
        })
    };
    assert_eq!(ask(&daemon, new("")).refusal(), api::Refusal::Invalid);
    assert_eq!(ask(&daemon, new("make")).outcome(), api::Outcome::Done);
    assert_eq!(ask(&daemon, new("make")).outcome(), api::Outcome::AlreadySo);
    let taken = ask(&daemon, new("other"));
    assert_eq!(taken.outcome(), api::Outcome::Refused);
    assert!(taken.reason.contains("group"), "{}", taken.reason);
    assert_eq!(group_once(&daemon, "g", |_| true).members, ["a", "b"]);

    let set = |author: &str, fields: &[&str]| {
        Msg::GroupSet(api::GroupSet {
            group: "g".into(),
            r#as: author.into(),
            policy: Some(api::Policy {
                delivery: api::Delivery::WhenIdle.into(),
                ..Default::default()
            }),
            fields: fields.iter().map(ToString::to_string).collect(),
            ..Default::default()
        })
    };
    assert_eq!(ask(&daemon, set("b", &["delivery"])).refusal(), api::Refusal::Policy);
    for fields in [&[][..], &["mood"]] {
        assert_eq!(ask(&daemon, set("a", fields)).refusal(), api::Refusal::Invalid);
    }
    assert_eq!(ask(&daemon, set("a", &["delivery"])).outcome(), api::Outcome::Done);
    let held = group_once(&daemon, "g", |held| policy(held).delivery() == api::Delivery::WhenIdle);
    assert_eq!(policy(&held).membership, ["a"]);

    let pause = || Msg::Pause(api::PauseGroup { group: "g".into(), ..Default::default() });
    let by_the_human = ask(&daemon, pause());
    assert_eq!(by_the_human.refusal(), api::Refusal::Policy, "{}", by_the_human.reason);
    let delete = |group: &str| {
        Msg::GroupDelete(api::GroupDelete {
            group: group.into(),
            r#as: "a".into(),
            ..Default::default()
        })
    };
    assert_eq!(ask(&daemon, delete("nowhere")).refusal(), api::Refusal::NotFound);
    assert_eq!(ask(&daemon, delete("g")).outcome(), api::Outcome::Done);
}

/// The plugin's daemon stops with a change its link never carried. The change is kept under its
/// operation, so it goes once the link is back, and once only.
#[test]
fn a_change_asked_for_while_the_link_is_down_is_made_once_after_a_restart() {
    let (mut near, far) = (clerk(&[]), daemon());
    group_with_posts(&mut far.connect(), 0);
    join(&mut near.connect(), &named("c"), "c", "lobby");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    group_once(&near, "g@far", |_| true);
    let add = json!({ "verb": "group_add", "group": "g@far", "members": ["c"] });
    assert_eq!(change(&near, &add), done(), "near holds a copy of the group with a member in it");
    cut(holding, &mut near_log, &mut far_log, 1);

    let pause = |awaits: bool| {
        let opts = json!({ "operation": "late", "await": awaits });
        change(&near, &json!({ "verb": "pause", "group": "g@far", "opts": opts }))
    };
    assert_eq!(pause(false), (String::new(), String::new(), false), "still to be made");
    assert!(!group_once(&far, "g", |_| true).paused);
    near.kill();
    near.restart();

    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    let paused = group_once(&far, "g", |held| held.paused);
    let pause = json!({ "verb": "pause", "group": "g@far", "opts": { "operation": "late" } });
    // The far daemon paused it, and this one may not have heard so yet, when the call waits for it.
    assert_eq!(change(&near, &pause).0, "done");
    assert_eq!(group_once(&far, "g", |_| true).latest, paused.latest, "paused once");
}
