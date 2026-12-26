//! Posts to the person from a machine they are not homed on: a plugin's and a program's, in the
//! conversation the person shares with an agent there, or one made for the two.

use crate::claude_code_wake_socket::entries_of;
use crate::linked::{
    HoldPeerFrame, LINKING, cut, in_pane, is_reply, join, link, link_at, msg, named,
};
use crate::plugins::saved_when;
use crate::pushed_plugins::{init_lua, pushed};
use crate::support::*;
use proto::msg_request::{self, Request as Asked};
use proto::schedule_request::{self, Ask, add::When};
use proto::session_request::Request::Schedule;

const MANIFEST: &str = "name = \"poster\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Posts as a message `order <how> <operation> <pane> [group] [to]` says, to the person unless the
/// order says whom, and writes down each ending as `operation:outcome:reason[:guard]`.
const INIT: &str = r#"
zeno.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  if words[1] ~= "order" then return end
  local how, op, pane = words[2], words[3], words[4]
  local pair = { pane, "@human" }
  if how == "between" then
    zeno.post{ to = "@human", between = pair, operation = op, body = op }
  elseif how == "group" then
    zeno.post{ to = "@human", group = words[5], operation = op, body = op }
  elseif how == "about" then
    zeno.post{ to = "@human", between = pair, about = zeno.pane(pane), operation = op, body = op }
  elseif how == "guarded" then
    zeno.post{ to = "@human", between = pair, operation = op, body = op,
      unless = { "out_of_reach" } }
  elseif how == "guarded-about" then
    zeno.post{ to = "@human", between = pair, about = zeno.pane(pane), operation = op,
      body = op, unless = { "out_of_reach" } }
  elseif how == "guarded-alone" then
    zeno.post{ to = "@human", operation = op, body = op, unless = { "out_of_reach" } }
  elseif how == "guarded-banner" then
    zeno.post{ to = "@human", track_reply = true, about = zeno.pane(pane), operation = op,
      body = op, unless = { "out_of_reach" } }
  elseif how == "guarded-group" then
    zeno.post{ to = words[6] or "@human", group = words[5], operation = op, body = op,
      unless = { "out_of_reach" } }
  elseif how == "guarded-new" then
    zeno.post{ to = words[5], between = { pane, words[5] }, operation = op, body = op,
      unless = { "out_of_reach" } }
  elseif how == "guarded-parent" then
    zeno.post{ to = words[5], between = { pane, words[5] }, about = zeno.pane(pane),
      operation = op, body = op, unless = { "out_of_reach" } }
  elseif how == "banner" then
    zeno.post{ to = "@human", track_reply = true, about = zeno.pane(pane), operation = op, body = op }
  elseif how == "banner-between" then
    zeno.post{ to = "@human", track_reply = true, between = pair, about = zeno.pane(pane),
      operation = op, body = op }
  elseif how == "banner-group" then
    zeno.post{ to = "@human", track_reply = true, group = words[5], about = zeno.pane(pane),
      operation = op, body = op }
  elseif how == "banner-now" then
    zeno.post{ to = "@human", track_reply = true, about = zeno.pane(pane), operation = op,
      body = op, delivery = "now" }
  elseif how == "impatient" then
    zeno.post{ to = "@human", between = pair, operation = op, body = op,
      give_up_after = "4s", retry_after = "0s" }
  end
end)
zeno.on("intent.ended", function(ev)
  local done = zeno.store:get("done") or {}
  done[#done + 1] = ev.operation .. ":" .. ev.outcome .. ":" .. (ev.reason or "")
    .. (ev.guard and (":" .. ev.guard) or "")
  zeno.store:set("done", done)
end)
"#;

/// How a post its guard `out_of_reach` refused ends.
const OUT_OF_REACH: &str = "refused:guard:out_of_reach";

/// The person's machine, `near`, linked to `far`. Each runs the `poster` plugin, and an agent in
/// a pane: `n1` near and `f1` far.
struct Linked {
    near: Daemon,
    far: Daemon,
    near_control: Control,
    far_control: Control,
    _holding: Control,
}

/// A daemon running the `poster` plugin, with an agent in `pane`.
fn posting(pane: &str) -> (Daemon, Control) {
    posting_detected_by(pane, &zeno_harness::fake_agent_manifest("claude"))
}

/// [`posting`], with the agent read by `manifest`.
fn posting_detected_by(pane: &str, manifest: &str) -> (Daemon, Control) {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let daemon = Daemon::start_detecting_by_manifest_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        manifest,
        &[("poster", files)],
    );
    let mut control = daemon.connect();
    make(&mut control, create(pane, in_new_tab("t1")));
    daemon.run_agent(pane);
    join(&mut control, &named("boss"), "boss", &format!("orders-{pane}"));
    join(&mut control, &named("clerk"), "clerk", &format!("orders-{pane}"));
    (daemon, control)
}

fn linked() -> Linked {
    let ((near, near_control), (far, far_control)) = (posting("n1"), posting("f1"));
    let mut near_log = following(&near);
    let holding = link(&near, &far, &mut near_log, 1);
    Linked { near, far, near_control, far_control, _holding: holding }
}

/// Orders a post from `daemon`'s plugin, and answers how it ended.
fn ordered(daemon: &Daemon, control: &mut Control, order: &str) -> String {
    ordered_again(daemon, control, order, 0)
}

/// [`ordered`], for an operation whose tries have ended `times` times before.
fn ordered_again(daemon: &Daemon, control: &mut Control, order: &str, times: usize) -> String {
    let body = format!("order {order}");
    let post = Asked::Post(msg_request::Post { body, ..Default::default() });
    expect(control, msg(&named("boss"), post), proto::Outcome::Done);
    let operation = format!("{}:", order.split(' ').nth(1).expect("an order names its operation"));
    let ending = |saved: &serde_json::Value| {
        let done: Vec<String> =
            serde_json::from_value(saved["global"]["done"].clone()).unwrap_or_default();
        let mut endings = done.iter().filter_map(|line| line.strip_prefix(&operation));
        endings.nth(times).map(str::to_string)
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
    let groups = || {
        let mut names: Vec<String> = far
            .api()
            .subscribe(&[api::Topic::Messages])
            .snapshot()
            .groups
            .iter()
            .map(|group| group.group.clone())
            .collect();
        names.sort();
        names
    };
    // `link()` waits only for `near` to log `msg.peer.linked`; `near`'s own `orders-n1` group
    // arrives on `far` asynchronously afterward. Wait for it so it cannot land between `before`
    // and the assertion below.
    until(
        "near's orders-n1 group to arrive on far",
        || {
            let names = groups();
            names.iter().any(|name| name.starts_with("orders-n1@"))
                && names.iter().any(|name| name == "orders-f1")
                && names.iter().any(|name| name == "other")
        },
        || format!("far groups were {:?}", groups()),
    );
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

/// A person homed elsewhere is out of reach while the link to their home is down, whatever windows
/// attend there.
#[test]
fn a_post_unless_out_of_reach_goes_to_a_person_homed_elsewhere_only_while_linked() {
    for how in ["guarded", "guarded-about"] {
        let Linked { near, far, mut near_control, mut far_control, _holding: holding } = linked();
        let mut window = near.connect();
        expect(&mut window, attending_request(), proto::Outcome::Done);
        let (mut near_log, mut far_log) = (following(&near), following(&far));
        let order = |operation: &str| format!("{how} {operation} f1");
        cut(holding, &mut near_log, &mut far_log, 1);
        assert_eq!(ordered(&far, &mut far_control, &order("cut")), OUT_OF_REACH, "{how}");
        let _holding = link(&near, &far, &mut near_log, 2);
        assert_eq!(ordered(&far, &mut far_control, &order("linked")), "done:", "{how}");
        waiting(&mut near_control, &["*@far 1"]);
    }
}

/// A person homed here is out of reach while no window attends, which could show them a banner.
#[test]
fn a_post_unless_out_of_reach_goes_to_a_person_homed_here_only_while_a_window_attends() {
    let (daemon, mut control) = posting("n1");
    join(&mut control, &msg_request::Caller::default(), "@human", "plan");
    join(&mut control, &in_pane("n1"), "worker", "plan");
    join(&mut control, &named("third"), "third", "plan");
    let hows = ["guarded", "guarded-about", "guarded-alone", "guarded-banner", "guarded-group"];
    let order = |how: &str, when: &str| format!("{how} {how}-{when} n1 plan");
    let end_all = |control: &mut Control, when: &str| {
        hows.map(|how| format!("{how} {}", ordered(&daemon, control, &order(how, when))))
    };

    let refused = hows.map(|how| format!("{how} {OUT_OF_REACH}"));
    assert_eq!(end_all(&mut control, "unattended"), refused);
    let mut window = daemon.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    assert_eq!(end_all(&mut control, "attended"), hows.map(|how| format!("{how} done:")));
}

/// Waits for the agent in `pane` to read as at work.
fn set_working(daemon: &Daemon, control: &mut Control, pane: &str) {
    daemon.set_agent_state(pane, proto::AgentState::Working);
    until_some(&format!("{pane} to read working"), || {
        let seen = snapshot(control).panes.into_iter().find(|seen| seen.pane == pane)?;
        (seen.agent_state() == proto::AgentState::Working).then_some(())
    });
}

/// A conversation's home takes a post guarded only by `out_of_reach` from another machine, whoever
/// it is for: the person, an agent at the home or an agent on the machine posting.
#[test]
fn a_post_unless_out_of_reach_goes_to_a_conversation_kept_elsewhere() {
    let Linked { near, far, mut near_control, mut far_control, _holding } = linked();
    let mut window = near.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    join(&mut near_control, &in_pane("n1"), "critic", "plan");
    let there = join(&mut far_control, &in_pane("f1"), "worker", "plan");
    let (_, machine) = there.split_once('@').expect("a group kept on the near machine");
    let order = |op: &str, to: &str| format!("guarded-group {op} f1 {there} {to}");
    let critic = format!("critic@{machine}");

    let told = [("person", "@human"), ("critic", critic.as_str()), ("worker", "worker")]
        .map(|(op, to)| format!("{op} {}", ordered(&far, &mut far_control, &order(op, to))));
    assert_eq!(told, ["person done:", "critic done:", "worker done:"]);
    for (op, to) in [("person", "@human"), ("critic", "critic"), ("worker", "worker@far")] {
        assert_eq!(addressed(&mut near_control, "plan", op), [to]);
    }

    set_working(&near, &mut near_control, "n1");
    set_working(&far, &mut far_control, "f1");
    let posts = entries_of(&mut near_control, "plan").len();
    for (op, to) in [("critic-busy", critic.as_str()), ("worker-busy", "worker")] {
        assert_eq!(ordered(&far, &mut far_control, &order(op, to)), OUT_OF_REACH, "{op}");
    }
    assert_eq!(entries_of(&mut near_control, "plan").len(), posts);
}

/// A person homed elsewhere is out of reach while no window attends at their home, and each
/// opening and closing of one there is heard here.
#[test]
fn a_post_unless_out_of_reach_follows_the_windows_at_a_persons_home_elsewhere() {
    let Linked { near, far, mut far_control, _holding, near_control: _near_control } = linked();
    let mut far_log = following(&far);
    let mut hear_changes = |count: usize| {
        let lines = far_log.logged_times_until("msg.peer.home_attended", count, LINKING);
        let heard =
            lines.iter().filter(|line| line.line.contains("msg.peer.home_attended")).count();
        assert_eq!(heard, count, "the far machine hears of each window at home");
    };
    let hows = ["guarded", "guarded-about", "guarded-banner"];
    let mut end = |when: &str| {
        hows.map(|how| {
            format!("{how} {}", ordered(&far, &mut far_control, &format!("{how} {how}-{when} f1")))
        })
    };
    let refused = hows.map(|how| format!("{how} {OUT_OF_REACH}"));
    let done = hows.map(|how| format!("{how} done:"));

    assert_eq!(end("unattended"), refused);
    let mut window = near.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    hear_changes(1);
    assert_eq!(end("opened"), done);
    drop(window);
    hear_changes(2);
    assert_eq!(end("closed"), refused);
}

/// A recipient on a machine whose link is down cannot be read, and so is out of reach, whether
/// the conversation with them exists or would be made.
#[test]
fn a_post_unless_out_of_reach_is_refused_when_its_recipients_machine_is_not_linked() {
    let Linked { near, far, mut near_control, mut far_control, _holding: holding } = linked();
    join(&mut near_control, &named("critic"), "critic", "near-kept");
    let there = join(&mut far_control, &named("clerk"), "clerk", "near-kept");
    let (_, machine) = there.split_once('@').expect("a group kept on the near machine");
    join(&mut far_control, &in_pane("f1"), "worker", "review");
    assert_eq!(join(&mut near_control, &named("critic"), "critic", "review"), "review@far");

    let (mut near_log, mut far_log) = (following(&near), following(&far));
    cut(holding, &mut near_log, &mut far_log, 1);
    let ended = [
        format!("guarded-group existing f1 review critic@{machine}"),
        format!("guarded-new new f1 stranger@{machine}"),
        "guarded-parent parent f1 n1".to_string(),
    ]
    .map(|order| format!("{order}: {}", ordered(&far, &mut far_control, &order)));
    assert!(ended.iter().all(|ended| ended.ends_with(OUT_OF_REACH)), "{ended:#?}");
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

/// Makes a quiet pane with nobody but the person to tell about it.
fn make_quiet(control: &mut Control, pane: &str) {
    let quiet = proto::pane_request::Create { quiet: true, ..create(pane, in_new_tab(pane)) };
    make(control, quiet);
}

/// Nothing about a quiet pane interrupts the person, whichever conversation it is said in. A
/// quiet helper still does.
#[test]
fn a_banner_about_a_quiet_pane_is_refused_in_any_conversation() {
    let (daemon, mut control) = posting("n1");
    make_quiet(&mut control, "q1");
    let helper = helper("h1", "n1", in_new_tab("t3"));
    make(&mut control, proto::pane_request::Create { quiet: true, ..helper });
    join(&mut control, &msg_request::Caller::default(), "@human", "plan");
    join(&mut control, &named("third"), "third", "plan");
    for how in ["banner", "banner-group", "banner-between", "about"] {
        let order = |pane: &str| format!("{how} {how}-{pane} {pane} plan");
        assert_eq!(ordered(&daemon, &mut control, &order("q1")), "refused:quiet", "{how}");
        assert_eq!(ordered(&daemon, &mut control, &order("h1")), "done:", "{how}");
    }
    let held = snapshot(&mut control).human.iter().map(|notice| notice.count).sum::<u64>();
    assert_eq!(held, 4, "only what was said of the helper");
}

#[test]
fn a_banner_about_a_linked_machines_quiet_pane_is_refused() {
    let Linked { near, mut near_control, mut far_control, _holding, far: _far } = linked();
    make_quiet(&mut far_control, "q1");
    let mut api = near.api();
    until_some("the near daemon to read the far one's quiet pane", || {
        (api.ask(read_pane("q1", None)).outcome() == api::Outcome::Done).then_some(())
    });
    join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    for how in ["banner", "banner-group"] {
        let order = format!("{how} {how} q1 plan");
        assert_eq!(ordered(&near, &mut near_control, &order), "refused:quiet", "{how}");
    }
    waiting(&mut near_control, &[]);
}

#[test]
fn a_banner_in_the_persons_own_conversation_with_an_agent_keeps_its_delivery() {
    let (daemon, mut control) = posting("n1");
    let policy = msg_request::Policy {
        membership: vec!["*".into()],
        delivery: Some(proto::Delivery::WhenIdle.into()),
        ..Default::default()
    };
    let made = Asked::GroupNew(msg_request::GroupNew {
        group: "plan".into(),
        policy: Some(policy),
        paused: false,
        ..Default::default()
    });
    let person = msg_request::Caller::default();
    expect(&mut control, msg(&person, made), proto::Outcome::Done);
    join(&mut control, &person, "@human", "plan");
    join(&mut control, &in_pane("n1"), "worker", "plan");
    assert_eq!(ordered(&daemon, &mut control, "banner-now hurried n1"), "done:");
    let delivered =
        entries_of(&mut control, "plan").into_iter().find_map(|entry| match entry.what {
            Some(proto::msg_answer::entry::What::Post(post)) if post.body == "hurried" => {
                Some((post.delivery(), post.r#override()))
            }
            _ => None,
        });
    assert_eq!(delivered, Some((proto::Delivery::Now, true)));
}

/// An idle agent is rung at its prompt, so one whose prompt Zeno cannot read hears nothing.
#[test]
fn an_idle_agent_whose_prompt_cannot_be_read_is_out_of_reach() {
    let manifest = zeno_harness::fake_agent_manifest("claude");
    let lines = manifest.lines().filter(|line| !line.starts_with("prompt"));
    let unreadable = lines.collect::<Vec<_>>().join("\n");
    for (manifest, expected) in [(&unreadable, OUT_OF_REACH), (&manifest, "done:")] {
        let (daemon, mut control) = posting_detected_by("n1", manifest);
        join(&mut control, &in_pane("n1"), "worker", "plan");
        join(&mut control, &named("third"), "third", "plan");
        let order = "guarded-group heard n1 plan worker";
        assert_eq!(ordered(&daemon, &mut control, order), expected);
        assert_eq!(bodies_of(&mut control, "plan").len(), usize::from(expected == "done:"));
        if expected == "done:" {
            continue;
        }
        // A hook reads only at work, so one that read lately tells an idle agent nothing.
        let read = msg_request::Read {
            hook: msg_request::read::Hook::AtWork.into(),
            ..Default::default()
        };
        expect(&mut control, msg(&in_pane("n1"), Asked::Read(read)), proto::Outcome::Done);
        let order = "guarded-group hooked n1 plan worker";
        assert_eq!(ordered(&daemon, &mut control, order), OUT_OF_REACH);
        join(&mut control, &in_pane("n1"), "worker", "side");
        join(&mut control, &named("third"), "third", "side");
        // Each wait ends the one before it.
        let mut waits = Vec::new();
        for (op, group, expected) in
            [("elsewhere", Some("side"), OUT_OF_REACH), ("waited", Some("plan"), "done:")]
        {
            let (mut waiting, mut log) = (daemon.connect(), following(&daemon));
            let wait = msg_request::Wait { group: group.map(str::to_string), ..Default::default() };
            waiting.send(msg(&in_pane("n1"), Asked::Wait(wait)));
            log.logged_until("msg.waiting", LINKING);
            waits.push(waiting);
            let order = format!("guarded-group {op} n1 plan worker");
            assert_eq!(ordered(&daemon, &mut control, &order), expected, "a wait on {group:?}");
        }
        let read = Asked::Read(msg_request::Read::default());
        expect(&mut control, msg(&in_pane("n1"), read), proto::Outcome::Done);
        let (mut waiting, mut log) = (daemon.connect(), following(&daemon));
        waiting.send(msg(&in_pane("n1"), Asked::Wait(msg_request::Wait::default())));
        log.logged_until("msg.waiting", LINKING);
        let order = "guarded-group anywhere n1 plan worker";
        assert_eq!(ordered(&daemon, &mut control, order), "done:");
    }
}

#[test]
fn a_guarded_addressed_post_does_not_count_a_wait_in_a_larger_group() {
    let manifest = zeno_harness::fake_agent_manifest("claude");
    let unreadable =
        manifest.lines().filter(|line| !line.starts_with("prompt")).collect::<Vec<_>>().join("\n");
    let (daemon, mut control) = posting_detected_by("n1", &unreadable);
    join(&mut control, &msg_request::Caller::default(), "@human", "plan");
    join(&mut control, &in_pane("n1"), "worker", "plan");
    join(&mut control, &named("third"), "third", "plan");
    let (mut waiting, mut log) = (daemon.connect(), following(&daemon));
    let wait = msg_request::Wait { group: Some("plan".into()), ..Default::default() };
    waiting.send(msg(&in_pane("n1"), Asked::Wait(wait)));
    log.logged_until("msg.waiting", LINKING);

    let asked = api::NewPost {
        operation: "addressed".into(),
        body: "addressed".into(),
        to: vec!["worker".into()],
        unless: vec!["out_of_reach".into()],
        ..Default::default()
    };
    let mut program = daemon.api();
    let result = program.ask(post(asked.clone()));
    assert_eq!(result.outcome(), api::Outcome::Refused, "{:?}", result.answer);
    assert!(result.answer.reason.contains("guard out_of_reach"), "{:?}", result.answer);

    let explicit = program.ask(post(api::NewPost {
        operation: "explicit-between".into(),
        body: "explicit-between".into(),
        between: vec!["@human".into(), "worker".into()],
        ..asked
    }));
    assert_eq!(explicit.outcome(), api::Outcome::Done, "{:?}", explicit.answer);
    assert_eq!(explicit.posted().group, "plan");
}

#[test]
fn a_linked_idle_agent_needs_a_readable_prompt_for_guarded_posts() {
    let manifest = zeno_harness::fake_agent_manifest("claude");
    let unreadable =
        manifest.lines().filter(|line| !line.starts_with("prompt")).collect::<Vec<_>>().join("\n");
    for (manifest, expected) in [(&unreadable, OUT_OF_REACH), (&manifest, "done:")] {
        let ((near, mut local), (far, mut remote)) =
            (posting("n1"), posting_detected_by("f1", manifest));
        let person = msg_request::Caller::default();
        join(&mut local, &person, "@human", "plan");
        let (mut near_log, mut far_log) = (following(&near), following(&far));
        let _holding = link(&near, &far, &mut near_log, 1);
        crate::linked::wait_for_links(&mut far_log, 1);
        let replica = join(&mut remote, &in_pane("f1"), "worker", "plan");
        assert!(replica.starts_with("plan@"), "{replica}");
        assert_eq!(ordered(&near, &mut local, "guarded-group plugin n1 plan worker@far"), expected,);
        let mut program = near.api();
        let mut ask = |operation: &str| {
            program.ask(post(api::NewPost {
                operation: operation.into(),
                body: operation.into(),
                group: "plan".into(),
                to: vec!["worker@far".into()],
                unless: vec!["out_of_reach".into()],
                ..Default::default()
            }))
        };
        let result = ask("program");
        let expected_outcome =
            if expected == OUT_OF_REACH { api::Outcome::Refused } else { api::Outcome::Done };
        assert_eq!(result.outcome(), expected_outcome, "{:?}", result.answer);
        if expected_outcome == api::Outcome::Done {
            expect(&mut remote, close_request("f1"), proto::Outcome::Done);
            assert_eq!(
                ordered(&near, &mut local, "guarded-group closed n1 plan worker@far"),
                OUT_OF_REACH,
            );
            let closed = ask("program-closed");
            assert_eq!(closed.outcome(), api::Outcome::Refused, "{:?}", closed.answer);
        }
    }
}

/// What Zeno posted in `group`.
fn bodies_of(control: &mut Control, group: &str) -> Vec<String> {
    let posted = entries_of(control, group).into_iter().filter_map(|entry| match entry.what {
        Some(proto::msg_answer::entry::What::Post(post)) if post.author == "@zeno" => {
            Some(post.body)
        }
        _ => None,
    });
    posted.collect()
}

/// A post whose answer was lost is asked for again where it was first sent, even once the two it
/// is between share a conversation of their own here.
#[test]
fn a_repeat_of_a_post_whose_answer_was_lost_goes_to_its_first_home() {
    for while_cut in [false, true] {
        let ((near, mut near_control), (far, mut far_control)) = (posting("n1"), posting("f1"));
        let (held, holds) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let relay = zeno_harness::Relay::start(
            far.root(),
            far.socket_path(),
            std::sync::Arc::new(HoldPeerFrame {
                matches: |frame| {
                    is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Posted(_)))
                },
                held,
                releases: std::sync::Mutex::new([released].into()),
            }),
        );
        let (mut near_log, mut far_log) = (following(&near), following(&far));
        let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
        let person = msg_request::Caller::default();
        join(&mut far_control, &named("host"), "host", "big");
        join(&mut near_control, &person, "@human", "big@far");
        join(&mut near_control, &in_pane("n1"), "worker", "big@far");

        let order = "impatient lost n1";
        let body = format!("order {order}");
        let first = Asked::Post(msg_request::Post { body, ..Default::default() });
        expect(&mut near_control, msg(&named("boss"), first), proto::Outcome::Done);
        holds.recv_timeout(LINKING).expect("the far daemon answered the post");
        cut(holding, &mut near_log, &mut far_log, 1);
        drop(release);
        let ended = saved_when(&near, "poster", "the lost post to end", |saved| {
            saved["global"]["done"].as_array().is_some_and(|done| !done.is_empty())
        });
        assert_eq!(ended["global"]["done"][0], "lost:unknown:no_answer");
        assert_eq!(bodies_of(&mut far_control, "big"), ["lost"]);

        let pair = msg_request::GroupNew { group: "pair".into(), ..Default::default() };
        expect(&mut near_control, msg(&person, Asked::GroupNew(pair)), proto::Outcome::Done);
        join(&mut near_control, &person, "@human", "pair");
        join(&mut near_control, &in_pane("n1"), "worker", "pair");
        let mut tries = 1;
        if while_cut {
            let again = ordered_again(&near, &mut near_control, order, tries);
            assert_eq!(again, "unknown:no_answer");
            tries += 1;
        }
        let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
        assert_eq!(ordered_again(&near, &mut near_control, order, tries), "done:");
        assert_eq!(bodies_of(&mut far_control, "big"), ["lost"], "cut: {while_cut}");
        assert_eq!(bodies_of(&mut near_control, "pair"), Vec::<String>::new());
    }
}

/// Runs a schedule on the far machine that fails at once.
fn fail_a_schedule(far_control: &mut Control, id: &str) {
    let add = schedule_request::Add {
        id: Some(id.to_string()),
        when: Some(When::InMs(1)),
        argv: vec!["false".to_string()],
        ..Default::default()
    };
    let asking = Schedule(proto::ScheduleRequest { ask: Some(Ask::Add(add)) });
    expect(far_control, session(asking), proto::Outcome::Done);
}

fn heard_of(near_control: &mut Control, words: &str) {
    until_some(&format!("the person to be told of {words}"), || {
        let told = snapshot(near_control).human;
        told.iter().any(|notice| notice.said.contains(words)).then_some(())
    });
}

/// What Zeno itself has to say on a machine the person is not homed on reaches them at home.
#[test]
fn a_schedule_failing_on_a_linked_machine_tells_the_person_at_their_home() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    fail_a_schedule(&mut far_control, "nightly");
    heard_of(&mut near_control, "`nightly`");
    let log = std::fs::read_to_string(far.root().join("daemon.log")).unwrap();
    assert!(!log.contains("schedule.not_told"), "{log}");
}

#[test]
fn a_plugin_stopping_on_a_linked_machine_tells_the_person_at_their_home() {
    let Linked { far, mut near_control, mut far_control, _holding, near: _near } = linked();
    let broken = vec![init_lua("error('broken on purpose')")];
    pushed(&mut far_control, broken, &serde_json::Value::Null);
    heard_of(&mut near_control, "Plugin `user`");
    let log = std::fs::read_to_string(far.root().join("daemon.log")).unwrap();
    assert!(!log.contains("plugin.stopped.untold"), "{log}");
}

/// A failure while the two machines are apart is kept, and told once they are linked again.
#[test]
fn a_schedule_failing_while_the_link_is_down_is_told_once_it_returns() {
    let Linked { near, far, mut near_control, mut far_control, _holding: holding } = linked();
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    cut(holding, &mut near_log, &mut far_log, 1);
    fail_a_schedule(&mut far_control, "nightly");
    until_some("the far machine to keep the notice", || {
        let kept = bodies_of(&mut far_control, "@human");
        kept.iter().any(|body| body.contains("`nightly`")).then_some(())
    });
    let _holding = link(&near, &far, &mut near_log, 2);
    heard_of(&mut near_control, "`nightly`");
}
