//! A plugin's intent about a pane on a linked machine, carried to the daemon that owns the pane
//! (`docs/lua-plugins.md`, sections 4.5 and 6.2): its steps as that daemon ends them, a
//! submission whose answer was lost asked again and answered from that daemon's memory, and the
//! plugin's own daemon going on while the other stops answering.

use std::time::Duration;

use crate::linked::{cut, in_pane, join, link, msg, named, read};
use crate::plugins::saved_when;
use crate::support::*;
use proto::msg_request::{self, Request as Asked};

const MANIFEST: &str = "name = \"carrier\"\nversion = \"1.0.0\"\napi = 1\n";

/// Carries out what a message tells it, `<verb> <pane> [op]`, and writes down every
/// `intent.done` it hears as `op:step:outcome:reason`. A submission that ends `lost` is retried
/// every 200 ms until a retry is taken, each answer written down; and every tick is counted.
const INIT: &str = r#"
muster.on("msg.posted", function(ev)
  local words = {}
  for word in ev.body:gmatch("%S+") do words[#words + 1] = word end
  local verb, pane, op = words[1], muster.pane(words[2] or ""), words[3]
  if verb == "post-far" then
    muster.post{ group = words[2], to = { words[3] }, op = words[4], body = "posted once" }
    return
  end
  if verb == "wake" or verb == "wake-stale" then
    for _, each in ipairs(muster.holding()) do
      muster.wake_again{ member = each.member, group = each.group, op = verb,
        expect_first = verb == "wake" and each.first or 999 }
    end
    return
  end
  if not pane then
    muster.store:set("unseen", (muster.store:get("unseen") or 0) + 1)
    return
  end
  if verb == "compact" then
    pane:compact{ op = op, then_prompt = "carry on" }
  elseif verb == "plain" then
    pane:compact{ op = op }
  elseif verb == "guarded" then
    pane:compact{ op = op, expect_context = 99 }
  end
end)
muster.on("msg.holding", function()
  muster.store:set("holdings", #muster.holding())
end)
muster.on("intent.done", function(ev)
  local done = muster.store:get("done") or {}
  done[#done + 1] = ev.op .. ":" .. ev.step .. ":" .. ev.outcome .. ":" .. (ev.reason or "")
  muster.store:set("done", done)
  if ev.outcome == "lost" then muster.store:set("lost", { id = ev.id }) end
end)
muster.every("200ms", function()
  muster.store:set("ticks", (muster.store:get("ticks") or 0) + 1)
  local lost = muster.store:get("lost")
  if not lost then return end
  local ok, why = muster.retry(lost)
  local retries = muster.store:get("retries") or {}
  local said = ok and "taken" or why
  if retries[#retries] ~= said then
    retries[#retries + 1] = said
    muster.store:set("retries", retries)
  end
  if ok then muster.store:set("lost", nil) end
end)
"#;

/// Two linked daemons: the near one runs the `carrier` plugin, listening to group `g`, and the
/// far one runs the fake agent in `f1`, at work. Answers once the near daemon reads `f1` from the
/// far one, with the connection holding the link.
struct Linked {
    near: Daemon,
    far: Daemon,
    near_control: Control,
    near_log: Control,
    far_log: Control,
    holding: Control,
}

fn linked() -> Linked {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let near = Daemon::start_detecting_with_plugins(
        env!("CARGO_BIN_EXE_muster-daemon"),
        &[("carrier", files)],
    );
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("f1", in_new_tab("t1")));
    far.run_agent("f1");
    far.set_agent_state("f1", proto::AgentState::Working);
    for name in ["a", "b"] {
        let join = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
            pull: false,
        });
        expect(&mut near_control, msg(&named(name), join), proto::Outcome::Done);
    }
    let (mut near_log, far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    caught_up(&near);
    Linked { near, far, near_control, near_log, far_log, holding }
}

/// Waits for the near daemon to read `f1` from the far one, which a request about it needs.
fn caught_up(near: &Daemon) {
    let mut api = near.api();
    until_some("the near daemon to read f1 from the far one", || {
        (api.ask(read_pane("f1", None)).outcome() == api::Outcome::Done).then_some(())
    });
}

/// Tells the `carrier` plugin what to do, in a message it hears posted.
fn tell(control: &mut Control, body: &str) {
    let post =
        Asked::Post(msg_request::Post { body: body.to_string(), ..msg_request::Post::default() });
    expect(control, msg(&named("a"), post), proto::Outcome::Done);
}

/// What the plugin wrote down under `key`, once `check` holds of it.
fn written(near: &Daemon, key: &str, what: &str, check: impl Fn(&[String]) -> bool) -> Vec<String> {
    let saved = saved_when(near, "carrier", what, |saved| {
        let now: Vec<String> =
            serde_json::from_value(saved["global"][key].clone()).unwrap_or_default();
        check(&now)
    });
    serde_json::from_value(saved["global"][key].clone()).unwrap_or_default()
}

fn heard(near: &Daemon, count: usize) -> Vec<String> {
    written(near, "done", &format!("{count} outcomes"), |done| done.len() >= count)
}

fn far_pending(far: &Daemon) -> proto::PendingCompaction {
    let f1 = snapshot(&mut far.connect()).panes.into_iter().find(|pane| pane.pane == "f1");
    f1.map_or(proto::PendingCompaction::None, |pane| pane.pending_compaction())
}

/// Sends `far`'s daemon `signal`, such as `-STOP`.
fn signal(far: &Daemon, signal: &str) {
    let pid = far.pid().to_string();
    let sent = std::process::Command::new("kill").args([signal, &pid]).status();
    assert!(sent.is_ok_and(|status| status.success()), "kill {signal} {pid}");
}

fn compactions_typed(far: &Daemon) -> usize {
    std::fs::read_to_string(far.root().join("home/fake-agent-heard"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("/compact"))
        .count()
}

/// The link drops while a carried compaction waits on a busy agent: the plugin hears it `lost`,
/// its retry is declined `unreachable` while it cannot be asked, and once the link is back the
/// retry is answered from what the far daemon remembers, which typed the compaction once.
#[test]
fn a_lost_compaction_retried_after_a_relink_is_answered_from_the_far_daemons_memory() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == proto::PendingCompaction::Queued).then_some(())
    });

    cut(holding, &mut near_log, &mut far_log, 1);
    assert_eq!(heard(&near, 1), ["nudge:line:lost:"]);
    written(&near, "retries", "a retry declined while unlinked", |retries| {
        retries.first().is_some_and(|said| said == "unreachable")
    });

    far.set_agent_state("f1", proto::AgentState::Idle);
    until_some("the far agent to take its compaction", || {
        (compactions_typed(&far) == 1).then_some(())
    });
    let _holding = link(&near, &far, &mut near_log, 2);
    assert_eq!(heard(&near, 2)[1], "nudge:line:done:");
    let retries = written(&near, "retries", "the retry taken", |retries| {
        retries.last().is_some_and(|said| said == "taken")
    });
    assert_eq!(retries.first().map(String::as_str), Some("unreachable"));
    assert_eq!(compactions_typed(&far), 1, "answered from memory, not typed again");
}

/// While the linked machine has stopped answering and a compaction carried there waits on it,
/// the plugin's timers still fire and an intent for a pane here is still carried out.
#[test]
fn a_stopped_machine_holds_up_only_the_intents_carried_to_it() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    make(&mut near_control, create("n1", in_new_tab("t2")));
    near.run_agent("n1");
    signal(&far, "-STOP");
    tell(&mut near_control, "plain f1 far");
    let ticks = |near: &Daemon| {
        let saved =
            saved_when(near, "carrier", "a tick", |saved| saved["global"]["ticks"].is_u64());
        saved["global"]["ticks"].as_u64().unwrap_or_default()
    };
    let before = ticks(&near);
    tell(&mut near_control, "plain n1 here");
    let heard = written(&near, "done", "the compaction here", |done| {
        done.iter().any(|line| line.starts_with("here:"))
    });
    std::thread::sleep(Duration::from_millis(600));
    let after = ticks(&near);
    signal(&far, "-CONT");
    assert!(heard.contains(&"here:line:done:".to_string()), "{heard:?}");
    assert!(!heard.iter().any(|line| line.starts_with("far:line:done")), "{heard:?}");
    assert!(after > before, "the timer fired meanwhile: {before} then {after}");
}

/// A compaction a plugin asks of an agent on the linked machine is queued there, and the plugin
/// hears its line and then its prompt as the far agent takes each; a guard that no longer holds
/// there refuses it as it would here.
#[test]
fn a_plugin_compacts_an_agent_on_the_linked_machine_and_hears_each_step() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    tell(&mut near_control, "compact f1 full");
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == proto::PendingCompaction::Queued).then_some(())
    });

    far.set_agent_state("f1", proto::AgentState::Idle);
    assert_eq!(heard(&near, 1), ["full:line:done:"]);
    far.type_into("f1", "rest");
    assert_eq!(heard(&near, 2), ["full:line:done:", "full:then:done:"]);
    assert_eq!(compactions_typed(&far), 1);

    tell(&mut near_control, "guarded f1 stale");
    assert_eq!(heard(&near, 3)[2], "stale:line:refused:context_changed");
}

/// A plugin's wake of a member on the linked machine, about what it holds unread in a group kept
/// here, is judged by the far daemon under its own names: refused `first_changed` when the plugin
/// expects another first message, and otherwise handed to its `Service::wake_again`, which
/// refuses `cannot` because the post already woke the member and that wake has not ended.
#[test]
fn a_plugin_wakes_a_member_on_the_linked_machine_again() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let mut far_control = far.connect();
    let join =
        Asked::Join(msg_request::Join { name: None, group: Some("g".to_string()), pull: false });
    expect(&mut far_control, msg(&in_pane("f1"), join), proto::Outcome::Done);
    let post = Asked::Post(msg_request::Post {
        body: "a brief".to_string(),
        to: vec![],
        ..msg_request::Post::default()
    });
    expect(&mut near_control, msg(&named("a"), post), proto::Outcome::Done);
    saved_when(&near, "carrier", "the far member's holding", |saved| {
        saved["global"]["holdings"].as_u64().is_some_and(|count| count >= 1)
    });

    tell(&mut near_control, "wake-stale");
    let heard = written(&near, "done", "the stale wake refused", |done| {
        done.iter().any(|line| line.starts_with("wake-stale:"))
    });
    assert!(heard.contains(&"wake-stale:line:refused:first_changed".to_string()), "{heard:?}");
    tell(&mut near_control, "wake");
    let heard = written(&near, "done", "the wake judged", |done| {
        done.iter().any(|line| line.starts_with("wake:"))
    });
    assert!(heard.contains(&"wake:line:refused:cannot".to_string()), "{heard:?}");
}

/// A plugin's post to a group kept on the linked machine, unanswered while that machine's daemon
/// is stopped, ends lost. The plugin's retry goes there under the same submission, and once that
/// daemon goes on it posts the first and answers the retry from it, so the post is made once.
#[test]
fn a_lost_post_to_a_group_kept_on_the_linked_machine_is_posted_once_when_retried() {
    let Linked { near, far, mut near_control, mut near_log, holding: _holding, .. } = linked();
    let mut far_control = far.connect();
    join(&mut far_control, &named("c"), "c", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    signal(&far, "-STOP");
    tell(&mut near_control, "post-far h@far c@far kept");
    near_log.logged_until("msg.plugin.unanswered", Duration::from_secs(45));
    signal(&far, "-CONT");
    let heard = written(&near, "done", "the retry answered", |done| done.len() >= 2);
    assert_eq!(heard, ["kept:line:lost:", "kept:line:done:"]);
    let (messages, _) = read(&mut far_control, &named("c"));
    let posted: Vec<&String> =
        messages.iter().filter(|line| line.ends_with("posted once")).collect();
    assert_eq!(posted.len(), 1, "{messages:?}");
}
