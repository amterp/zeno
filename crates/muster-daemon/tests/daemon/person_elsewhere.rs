//! Posts to the person from a machine they are not homed on: a plugin's and a program's, in the
//! conversation the person shares with an agent there, or one made for the two.

use crate::claude_code_inbox::entries_of;
use crate::linked::{cut, in_pane, join, link, msg, named};
use crate::plugins::saved_when;
use crate::support::*;
use proto::msg_request::{self, Request as Asked};

const MANIFEST: &str = "name = \"poster\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";

/// Posts to the person as a message `order <how> <operation> <pane> [group]` says, and writes
/// down each ending as `operation:outcome:reason`.
const INIT: &str = r#"
muster.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  if words[1] ~= "order" then return end
  local how, op, pane = words[2], words[3], words[4]
  local pair = { pane, "@human" }
  if how == "between" then
    muster.post{ to = "@human", between = pair, operation = op, body = op }
  elseif how == "group" then
    muster.post{ to = "@human", group = words[5], operation = op, body = op }
  elseif how == "about" then
    muster.post{ to = "@human", between = pair, about = muster.pane(pane), operation = op, body = op }
  elseif how == "guarded" then
    muster.post{ to = "@human", between = pair, operation = op, body = op,
      unless = { "out_of_reach" } }
  elseif how == "guarded-about" then
    muster.post{ to = "@human", between = pair, about = muster.pane(pane), operation = op,
      body = op, unless = { "out_of_reach" } }
  elseif how == "banner" then
    ui.banner{ about = muster.pane(pane), operation = op, body = op }
  elseif how == "banner-between" then
    ui.banner{ between = pair, about = muster.pane(pane), operation = op, body = op }
  end
end)
muster.on("intent.ended", function(ev)
  local done = muster.store:get("done") or {}
  done[#done + 1] = ev.operation .. ":" .. ev.outcome .. ":" .. (ev.reason or "")
  muster.store:set("done", done)
end)
"#;

/// The person's machine, `near`, linked to `far`. Each runs the `poster` plugin, and an agent in
/// a pane: `n1` near and `f1` far.
struct Linked {
    near: Daemon,
    far: Daemon,
    near_control: Control,
    far_control: Control,
    _holding: Control,
}

fn linked() -> Linked {
    let start = || {
        let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
        Daemon::start_detecting_with_plugins(
            env!("CARGO_BIN_EXE_muster-daemon"),
            &[("poster", files)],
        )
    };
    let (near, far) = (start(), start());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    for (daemon, control, pane) in
        [(&near, &mut near_control, "n1"), (&far, &mut far_control, "f1")]
    {
        make(control, create(pane, in_new_tab("t1")));
        daemon.run_agent(pane);
        join(control, &named("boss"), "boss", &format!("orders-{pane}"));
        join(control, &named("clerk"), "clerk", &format!("orders-{pane}"));
    }
    let mut near_log = following(&near);
    let holding = link(&near, &far, &mut near_log, 1);
    Linked { near, far, near_control, far_control, _holding: holding }
}

/// Orders a post from `daemon`'s plugin, and answers how it ended.
fn ordered(daemon: &Daemon, control: &mut Control, order: &str) -> String {
    let body = format!("order {order}");
    let post = Asked::Post(msg_request::Post { body, ..Default::default() });
    expect(control, msg(&named("boss"), post), proto::Outcome::Done);
    let operation = format!("{}:", order.split(' ').nth(1).expect("an order names its operation"));
    let ending = |saved: &serde_json::Value| {
        let done: Vec<String> =
            serde_json::from_value(saved["global"]["done"].clone()).unwrap_or_default();
        done.into_iter().find_map(|line| line.strip_prefix(&operation).map(str::to_string))
    };
    let saved =
        saved_when(daemon, "poster", &format!("`{order}` to end"), |saved| ending(saved).is_some());
    ending(&saved).unwrap()
}

/// Waits for the near machine to hold `expected` for the person, as `group count` each, where a
/// group of `*@far` is any kept on the far machine.
fn waiting(near_control: &mut Control, expected: &[&str]) {
    until(
        &format!("{expected:?} to wait for the person"),
        || {
            let held: Vec<String> = snapshot(near_control)
                .human
                .into_iter()
                .filter(|notice| notice.count > 0)
                .map(|notice| format!("{} {}", notice.group, notice.count))
                .collect();
            let is = |held: &String, expected: &str| match expected.strip_prefix('*') {
                Some(end) => held.ends_with(end),
                None => held == expected,
            };
            held.len() == expected.len() && held.iter().zip(expected).all(|(a, b)| is(a, b))
        },
        || "other posts wait, or none".to_string(),
    );
}

/// Whom the post `body` in `group` is addressed to.
fn addressed(control: &mut Control, group: &str, body: &str) -> Vec<String> {
    entries_of(control, group)
        .into_iter()
        .find_map(|entry| match entry.what {
            Some(proto::msg_answer::entry::What::Post(post)) if post.body == body => Some(post.to),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{group} holds no `{body}`"))
}

#[test]
fn a_plugins_post_makes_the_conversation_of_an_agent_and_a_person_homed_elsewhere() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    assert_eq!(ordered(&far, &mut far_control, "between made f1"), "done:");
    waiting(&mut near_control, &["*@far 1"]);

    assert_eq!(ordered(&far, &mut far_control, "between again f1"), "done:");
    waiting(&mut near_control, &["*@far 2"]);
}

#[test]
fn a_plugins_post_reaches_the_person_in_a_conversation_kept_at_their_home() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let there = join(&mut far_control, &in_pane("f1"), "worker", "plan");
    assert!(there.starts_with("plan@"), "{there}");

    assert_eq!(ordered(&far, &mut far_control, "between shared f1"), "done:");
    waiting(&mut near_control, &["plan 1"]);
    assert_eq!(addressed(&mut near_control, "plan", "shared"), ["@human"]);

    let named_group = format!("group named f1 {there}");
    assert_eq!(ordered(&far, &mut far_control, &named_group), "done:");
    waiting(&mut near_control, &["plan 2"]);
}

#[test]
fn a_plugins_post_reaches_a_person_homed_elsewhere_in_a_conversation_kept_here() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    join(&mut far_control, &in_pane("f1"), "worker", "review");
    let there = join(&mut near_control, &msg_request::Caller::default(), "@human", "review");
    assert_eq!(there, "review@far");

    assert_eq!(ordered(&far, &mut far_control, "between shared f1"), "done:");
    waiting(&mut near_control, &["review@far 1"]);
    assert_eq!(ordered(&far, &mut far_control, "group named f1 review"), "done:");
    waiting(&mut near_control, &["review@far 2"]);
    assert_eq!(addressed(&mut near_control, "review@far", "named"), ["@human"]);
}

/// A program's post as an agent makes the agent's conversation with the person, as the agent's
/// own would. Its post as the person makes none: theirs are made where they are homed.
#[test]
fn a_programs_post_between_an_agent_and_a_person_homed_elsewhere_is_made_only_as_the_agent() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    join(&mut far_control, &named("critic"), "critic", "other");
    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let mut program = Api::connect_as(far.socket_path(), client);
    let between = |author: &str, to: &str| {
        post(api::NewPost {
            operation: format!("to-{to}"),
            r#as: author.to_string(),
            between: vec!["@human".to_string(), "critic".to_string()],
            to: vec![to.to_string()],
            body: format!("to {to}"),
            ..api::NewPost::default()
        })
    };
    let groups = || far.api().subscribe(&[api::Topic::Messages]).snapshot().groups.len();
    let before = groups();
    let refused = program.ask(between("", "critic"));
    assert_eq!(
        (refused.outcome(), refused.refusal()),
        (api::Outcome::Refused, api::Refusal::Unsupported),
        "{:?}",
        refused.answer
    );
    assert_eq!(groups(), before);

    let posted = program.ask(between("critic", "@human"));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    waiting(&mut near_control, &["@human+critic@far 1"]);
}

#[test]
fn a_plugins_post_about_an_agent_reaches_a_person_homed_elsewhere() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    assert_eq!(ordered(&far, &mut far_control, "about plain f1"), "done:");
    waiting(&mut near_control, &["*@far 1"]);
    assert_eq!(ordered(&far, &mut far_control, "banner-between banner f1"), "done:");
    waiting(&mut near_control, &["*@far 2"]);
}

/// A person homed elsewhere is out of reach while the link to their home is down.
#[test]
fn a_post_unless_out_of_reach_goes_to_a_person_homed_elsewhere_only_while_linked() {
    for how in ["guarded", "guarded-about"] {
        let Linked { near, far, mut near_control, mut far_control, _holding: holding } = linked();
        let (mut near_log, mut far_log) = (following(&near), following(&far));
        let order = |operation: &str| format!("{how} {operation} f1");
        cut(holding, &mut near_log, &mut far_log, 1);
        assert_eq!(ordered(&far, &mut far_control, &order("cut")), "refused:guard", "{how}");
        let _holding = link(&near, &far, &mut near_log, 2);
        assert_eq!(ordered(&far, &mut far_control, &order("linked")), "done:", "{how}");
        waiting(&mut near_control, &["*@far 1"]);
    }
}

/// A post about a pane on the other machine is carried out there, whichever of the two the
/// person is homed on.
#[test]
fn a_post_to_the_person_about_a_linked_machines_pane_reaches_them() {
    let Linked { near, far, mut near_control, mut far_control, _holding } = linked();
    for (daemon, pane) in [(&near, "f1"), (&far, "n1")] {
        let mut api = daemon.api();
        until_some("each daemon to read the other's pane", || {
            (api.ask(read_pane(pane, None)).outcome() == api::Outcome::Done).then_some(())
        });
    }
    for (count, how) in ["about", "banner", "banner-between"].into_iter().enumerate() {
        for (daemon, control, pane) in
            [(&near, &mut near_control, "f1"), (&far, &mut far_control, "n1")]
        {
            let order = format!("{how} {how}-{pane} {pane}");
            assert_eq!(ordered(daemon, control, &order), "done:", "{order}");
        }
        until_some(&format!("one conversation for each agent to hold `{how}`"), || {
            let told = snapshot(&mut near_control).human;
            let counts: Vec<u64> = told.iter().map(|notice| notice.count).collect();
            (counts == [count as u64 + 1; 2]).then_some(())
        });
    }
    let told = snapshot(&mut near_control).human;
    let far_kept = told.iter().filter(|notice| notice.group.ends_with("@far")).count();
    assert_eq!(far_kept, 1, "each kept where its agent runs: {told:?}");
}
