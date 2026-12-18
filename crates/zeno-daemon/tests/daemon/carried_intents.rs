//! A plugin's verb about a pane on a linked machine, carried to the daemon that owns the pane
//! (`docs/contracts.md`, sections 4.4 to 4.6): its ending as that daemon ends it, a try in flight
//! across a dropped link or a stopped daemon ending once and acting once, and the plugin's own
//! daemon going on while the other stops answering.

use std::sync::Arc;
use std::time::Duration;

use zeno_harness::{PATIENCE, Relay, VerbFrame, VerbPump};

use crate::linked::{cut, in_pane, join, link, link_at, link_named, msg, named, read};
use crate::plugins::saved_when;
use crate::pushed_plugins::{file, pushed};
use crate::support::*;
use crate::verbs::{cancel, journal, operation_standing, read_operation};
use proto::msg_request::{self, Request as Asked};

const MANIFEST: &str = "name = \"carrier\"\nversion = \"1.0.0\"\napi = \"0.10\"\n";

/// Carries out what a message tells it, `<verb> <pane> [label]`, and writes down every
/// `intent.ended` it hears as `label:step:outcome:reason[:guard]`; and every tick is counted.
/// `patiently <verb> ...` gives a post or banner a deadline of three seconds and lets it be
/// repeated at once.
const INIT: &str = r#"
local labels = {}
local function holding_guard(held, first)
  return { group = held.group, member = held.member, first = first or held.first,
    revision = held.revision, stale = held.stale }
end
-- A guarded post about a pane, in a group kept beyond the pane's machine. The watch calls it
-- again whenever its try ends, asking for no wait at all.
local relay
local relaying = zeno.watch({}, function()
  local pane = relay and zeno.pane(relay.pane)
  if not pane then return end
  zeno.post{ group = relay.group, to = { relay.to }, about = pane, operation = relay.op,
    expect = pane:expect("context_generation"), retry_after = "0s", body = "relayed once" }
end)
-- Writes down a call that ended as it returned, which no `intent.ended` tells of.
local function at_call(op, called)
  if not called.outcome then return end
  local done = zeno.store:get("done") or {}
  done[#done + 1] = op .. ":call:" .. called.outcome .. ":" .. (called.reason or "")
  zeno.store:set("done", done)
end
zeno.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  local patient = words[1] == "patiently"
  if patient then table.remove(words, 1) end
  local function paced(call)
    if patient then call.give_up_after, call.retry_after = "3s", "0s" end
    return call
  end
  local verb, pane, op = words[1], zeno.pane(words[2] or ""), words[3]
  if verb == "relay" then
    relay = { pane = words[2], group = words[3], to = words[4], op = words[5] }
    relaying:run()
    return
  end
  if verb == "post-far" then
    zeno.post{ group = words[2], to = { words[3] }, operation = words[4],
      body = words[5] or "posted once" }
    return
  end
  if verb == "ask-far" then
    zeno.post{ to = "@human", track_reply = true, group = words[2],
      operation = words[3], body = "over budget",
      options = { "Yes", "No" }, data = { limit = 3 } }
    return
  end
  if verb == "wake" or verb == "wake-stale" then
    for _, each in ipairs(zeno.holding()) do
      local operation = verb .. ":" .. each.member
      labels[operation] = verb
      local first = verb == "wake-stale" and 999 or nil
      zeno.ring{ member = each.member, group = each.group, operation = operation,
        expect = { holding = holding_guard(each, first) } }
    end
    return
  end
  if not pane then
    zeno.store:set("unseen", (zeno.store:get("unseen") or 0) + 1)
    return
  end
  if verb == "describe" then
    zeno.store:set("description", {
      pane = pane.pane, owned = pane.owned, model = pane.facts.model, cost_usd = pane.facts.cost_usd,
      reported_model = pane.facts.other and pane.facts.other.model,
      work_number = pane.work and pane.work.number,
      can_compact = pane.can and pane.can.compact,
      pending = pane.pending and #pane.pending,
    })
  elseif verb == "compact" then
    pane:compact{ operation = op, then_prompt = "carry on" }
  elseif verb == "plain" then
    pane:compact{ operation = op }
  elseif verb == "hurry" then
    pane:compact{ operation = op, give_up_after = "2s" }
  elseif verb == "patient" then
    -- Repeated at once: a lost ending is otherwise paced like any ending that did nothing.
    pane:compact{ operation = op, give_up_after = "8s", retry_after = "0s" }
  elseif verb == "cancel" then
    pane:cancel(op)
  elseif verb == "post-stale" or verb == "post-current" then
    local expect = verb == "post-stale" and { context_generation = 99 }
      or pane:expect("context_generation")
    zeno.post(paced{ to = pane, operation = op, body = "posted where the pane is",
      expect = expect })
  elseif verb == "ask-about" then
    at_call(op, zeno.post(paced{ to = "@human", track_reply = true, group = words[4] or "g",
      about = pane, expect = pane:expect("context_generation"), operation = op,
      body = "over budget", options = { "Yes", "No" }, data = { limit = 3 } }))
  elseif verb == "between" then
    zeno.post(paced{ to = words[4], between = { pane.pane, words[4] }, about = pane,
      operation = op, body = "your helper needs you" })
  elseif verb == "guarded" then
    at_call(op, pane:compact{ operation = op, expect = { context_generation = 99 } })
  elseif verb == "rename" then
    at_call(op, zeno.pane.rename(pane, words[4], { operation = op }))
  elseif verb == "send" then
    at_call(op, zeno.pane.send(pane, { operation = op, text = words[4], enter = true }))
  elseif verb == "color" then
    at_call(op, zeno.pane.color(pane, words[4], { operation = op }))
  elseif verb == "quiet" then
    at_call(op, zeno.pane.quiet(pane, true, { operation = op }))
  elseif verb == "unread" then
    at_call(op, zeno.pane.mark_unread(pane, { operation = op }))
  elseif verb == "seen" then
    at_call(op, zeno.pane.mark_seen(pane, { operation = op }))
  elseif verb == "hide" then
    at_call(op, zeno.pane.hide(pane, { operation = op }))
  elseif verb == "show" then
    at_call(op, zeno.pane.show(pane, { operation = op }))
  elseif verb == "new" then
    at_call(op, zeno.pane.new{ operation = op, machine = pane.source.daemon, helper_of = pane,
      name = words[4], data = { made = true } })
  elseif verb == "canvas" then
    at_call(op, zeno.canvas.open{ operation = op, kind = "markdown", body = "far",
      beside = pane, data = { made = true } })
  elseif verb == "write-canvas" then
    at_call(op, zeno.canvas.write(pane, { operation = op, kind = "markdown",
      title = words[4], body = words[5] }))
  elseif verb == "read" then
    local doc, why = zeno.canvas.read(pane)
    local reads = zeno.store:get("read") or {}
    if doc then
      local report = doc.script_errors and ":" .. doc.script_errors[1].message or ""
      reads[#reads + 1] = "ok:" .. doc.revision .. ":" .. doc.kind .. ":" .. doc.title .. ":" .. doc.body .. report
    else
      reads[#reads + 1] = "err:" .. why
    end
    zeno.store:set("read", reads)
  elseif verb == "read-text" or verb == "find-text" then
    local opts = verb == "find-text" and { find = words[4] } or { rows = 50 }
    local page, why = zeno.pane.read(pane, opts)
    local reads = zeno.store:get("text") or {}
    reads[#reads + 1] = why or page.text or ("rows:" .. #page.rows)
    zeno.store:set("text", reads)
  end
end)
zeno.on("msg.holding", function()
  zeno.store:set("holdings", #zeno.holding())
end)
zeno.on("msg.answered", function(ev)
  if ev.operation == "fails-once" and not zeno.store:get("failed_answer") then
    zeno.store:set("failed_answer", true)
    error("the tracked answer failed once")
  end
  local heard = zeno.store:get("banner") or {}
  heard[#heard + 1] = table.concat({ ev.operation, ev.answer or ev.reply, ev.data.limit, ev.group }, ":")
  zeno.store:set("banner", heard)
end)
zeno.on("intent.ended", function(ev)
  if ev.data and ev.data.made then zeno.store:set("made", { ev.pane, ev.callsign }) end
  local done = zeno.store:get("done") or {}
  done[#done + 1] = (labels[ev.operation] or ev.operation) .. ":" .. ev.step .. ":" .. ev.outcome
    .. ":" .. (ev.reason or "") .. (ev.guard and (":" .. ev.guard) or "")
    .. (ev.already and ":already" or "")
  zeno.store:set("done", done)
end)
zeno.every("200ms", function()
  zeno.store:set("ticks", (zeno.store:get("ticks") or 0) + 1)
end)
"#;

const CARRIER: (&str, &[(&str, &str)]) =
    ("carrier", &[("plugin.toml", MANIFEST), ("init.lua", INIT)]);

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
    linked_with(&[])
}

/// [`linked`], with more in the near daemon's environment.
fn linked_with(near_environment: &[(&str, &str)]) -> Linked {
    linked_as(near_with(near_environment), &[], None).0
}

/// [`linked`], with the link carried through a pump that loses, repeats or holds the verbs on it.
fn linked_through(pump: &Arc<VerbPump>) -> (Linked, Relay) {
    let (linked, relay) = linked_as(near_with(&[]), &[], Some(pump));
    (linked, relay.expect("a pump was given"))
}

fn near_with(environment: &[(&str, &str)]) -> Daemon {
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    Daemon::start_detecting_with_plugins_and_environment(binary, &[CARRIER], environment)
}

fn linked_as(
    near: Daemon,
    far_environment: &[(&str, &str)],
    pump: Option<&Arc<VerbPump>>,
) -> (Linked, Option<Relay>) {
    link_daemons(near, Daemon::start_detecting_with(far_environment), pump)
}

fn link_daemons(
    near: Daemon,
    far: Daemon,
    pump: Option<&Arc<VerbPump>>,
) -> (Linked, Option<Relay>) {
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("f1", in_new_tab("t1")));
    far.run_agent("f1");
    far.set_agent_state("f1", proto::AgentState::Working);
    for name in ["a", "b"] {
        let join = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
        });
        expect(&mut near_control, msg(&named(name), join), proto::Outcome::Done);
    }
    let (mut near_log, far_log) = (following(&near), following(&far));
    let relay =
        pump.map(|pump| Relay::start(far.root(), far.socket_path(), Arc::new(Arc::clone(pump))));
    let socket = relay.as_ref().map_or(far.socket_path(), Relay::socket_path);
    let holding = link_at(&near, socket, &mut near_log, 1);
    caught_up(&near);
    (Linked { near, far, near_control, near_log, far_log, holding }, relay)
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

#[test]
fn a_plugin_reads_the_linked_daemons_pane_record() {
    let mut linked = linked();
    let mut reader = linked.near.api();
    reader.subscribe(&[api::Topic::Panes]);
    let report = proto::pane_request::Report {
        pane: "f1".into(),
        harness: "claude".into(),
        model: Some("Opus".into()),
        cost_usd: Some(1.25),
        facts: [("model".into(), "reported key".into())].into_iter().collect(),
        ..proto::pane_request::Report::default()
    };
    expect(
        &mut linked.far.connect(),
        pane(proto::pane_request::Request::Report(report)),
        proto::Outcome::Done,
    );
    let event = reader.event_matching("the new facts on the linked pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.pane == "f1"
                && pane.facts.as_ref().is_some_and(|facts| facts.model == "Opus")))
    });
    let Some(api::event::Event::PaneChanged(changed)) = event.event else { unreachable!() };
    let published = changed.pane.unwrap();

    tell(&mut linked.near_control, "describe f1");
    let saved = saved_when(&linked.near, "carrier", "the plugin's pane record", |saved| {
        saved["global"]["description"].is_object()
    });
    assert_eq!(
        saved["global"]["description"],
        serde_json::json!({
            "pane": published.pane, "owned": false, "model": "Opus", "cost_usd": 1.25,
            "reported_model": "reported key", "work_number": published.work.unwrap().number,
            "can_compact": published.can.unwrap().compact, "pending": published.pending.len(),
        })
    );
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

fn far_pending(far: &Daemon) -> Vec<i32> {
    let f1 = snapshot(&mut far.connect()).panes.into_iter().find(|pane| pane.pane == "f1");
    f1.map_or_else(Vec::new, |pane| pane.pending)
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

/// What the plugin has written down so far, without waiting for more.
fn heard_now(near: &Daemon) -> Vec<String> {
    written(near, "done", "the plugin's store", |_| true)
}

/// The link drops while a carried compaction waits on a busy agent, and the far agent takes it
/// meanwhile. The plugin hears nothing while unlinked, and once the link is back the near daemon
/// sends the try again and is answered from what the far daemon remembers: one ending, and the
/// compaction typed once. A compaction asked while unlinked waits for the link and is sent then,
/// and one whose time runs out first is given up, never sent.
#[test]
fn a_compaction_in_flight_across_a_dropped_link_ends_once_and_is_typed_once() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });

    cut(holding, &mut near_log, &mut far_log, 1);
    tell(&mut near_control, "hurry f1 brief");
    assert_eq!(heard(&near, 1), ["brief:line:gave_up:unreachable"]);
    tell(&mut near_control, "plain f1 later");
    far.set_agent_state("f1", proto::AgentState::Idle);
    until_some("the far agent to take its compaction", || {
        (compactions_typed(&far) == 1 && far_pending(&far).is_empty()).then_some(())
    });
    assert_eq!(heard_now(&near), ["brief:line:gave_up:unreachable"], "heard while unlinked");

    let _holding = link(&near, &far, &mut near_log, 2);
    let mut heard = heard(&near, 3);
    heard.sort();
    assert_eq!(
        heard,
        ["brief:line:gave_up:unreachable", "later:line:done:", "nudge:line:done:"],
        "each ends once"
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(heard_now(&near).len(), 3, "{:?}", heard_now(&near));
    assert_eq!(compactions_typed(&far), 2, "the first answered from memory, not typed again");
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
    let saved = saved_when(
        &near,
        "carrier",
        "the timer to tick while the far machine is stopped",
        |saved| saved["global"]["ticks"].as_u64().is_some_and(|t| t > before),
    );
    let after = saved["global"]["ticks"].as_u64().unwrap_or_default();
    signal(&far, "-CONT");
    assert!(heard.contains(&"here:line:done:".to_string()), "{heard:?}");
    assert!(!heard.iter().any(|line| line.starts_with("far:line:done")), "{heard:?}");
    assert!(after > before, "the timer fired meanwhile: {before} then {after}");
}

/// A compaction a plugin asks of an agent on the linked machine is queued there, and the plugin
/// hears it end once, when the far agent has taken its prompt; a guard that no longer holds there
/// refuses it as it would here.
#[test]
fn a_plugin_compacts_an_agent_on_the_linked_machine_and_hears_it_end_once() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let mut watcher = near.api();
    watcher.subscribe(&[api::Topic::Panes]);
    let mut wait_for = |pending: api::PanePending| {
        watcher.event_matching(&format!("the linked pane to queue {pending:?}"), |event| {
            matches!(&event.event, Some(api::event::Event::PaneChanged(change))
            if change.pane.as_ref().is_some_and(|pane| {
                pane.pane == "f1" && pane.pending == [i32::from(pending)]
            }))
        });
    };
    tell(&mut near_control, "compact f1 full");
    wait_for(api::PanePending::Compaction);
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });

    far.set_agent_state("f1", proto::AgentState::Idle);
    wait_for(api::PanePending::FollowUp);
    until_some("the far agent to take its compaction and its prompt to be queued", || {
        (far_pending(&far) == [i32::from(proto::PanePending::FollowUp)]).then_some(())
    });
    far.type_into("f1", "rest");
    assert_eq!(heard(&near, 1), ["full:then:done:"]);
    assert_eq!(compactions_typed(&far), 1);

    tell(&mut near_control, "guarded f1 stale");
    assert_eq!(heard(&near, 2)[1], "stale:line:refused:guard:context_generation");
}

/// A guarded post to a pane on the linked machine, naming no group, is carried to the daemon
/// that runs the pane: it checks the guard and posts in the pane's conversation with Zeno.
#[test]
fn a_guarded_post_to_a_pane_on_the_linked_machine_is_checked_and_posted_there() {
    let Linked { near, far: _far, mut near_control, holding: _holding, .. } = linked();
    tell(&mut near_control, "post-stale f1 stale");
    assert_eq!(heard(&near, 1), ["stale:line:refused:guard:context_generation"]);
    tell(&mut near_control, "post-current f1 current");
    assert_eq!(heard(&near, 2)[1], "current:line:done:");
}

/// A verb that types, about a pane on the linked machine that is no terminal, is carried there
/// and refused by the daemon that owns the pane, for a reason the plugin reads.
#[test]
fn a_compaction_of_a_canvas_on_the_linked_machine_is_refused_cannot() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let canvas = proto::pane_request::CreateCanvas {
        pane: "notes".into(),
        placement: Some(in_new_tab("t2")),
        document: Some(proto::CanvasDocument {
            kind: proto::CanvasKind::Markdown.into(),
            title: "Notes".into(),
            body: b"# Notes".to_vec(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let asked = pane(proto::pane_request::Request::CreateCanvas(canvas));
    expect(&mut far.connect(), asked, proto::Outcome::Done);
    until_some("the near daemon to read the canvas from the far one", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().any(|pane| pane.pane == "notes").then_some(())
    });

    tell(&mut near_control, "plain notes canvas");
    assert_eq!(heard(&near, 1), ["canvas:line:refused:cannot"]);
}

/// A plugin's wake of a member on the linked machine, about what it holds unread in a group kept
/// here, is judged by the far daemon: refused by its `holding` guard when the plugin expects
/// another first message, and otherwise refused `woken` because the post already woke the member
/// and that wake has not ended. The member is at a dialog, which keeps its wake pending: ringing
/// it would change the holding, and one change between the plugin's read and the far daemon's
/// check fails the guard.
#[test]
fn a_plugin_wakes_a_member_on_the_linked_machine_again() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    far.set_agent_state("f1", proto::AgentState::Blocked);
    let mut far_control = far.connect();
    let join = Asked::Join(msg_request::Join { name: None, group: Some("g".to_string()) });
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
    assert!(heard.contains(&"wake-stale:line:refused:guard:holding".to_string()), "{heard:?}");
    tell(&mut near_control, "wake");
    let heard = written(&near, "done", "the wake judged", |done| {
        done.iter().any(|line| line.starts_with("wake:"))
    });
    assert!(heard.contains(&"wake:line:refused:woken".to_string()), "{heard:?}");
}

/// A plugin on a parent's machine posts between the parent and its helper on the linked machine,
/// about the helper. The helper's machine carries it out, and the parent has it once.
#[test]
fn a_post_between_a_helper_on_the_linked_machine_and_its_parent_here_reaches_the_parent() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    make(&mut near_control, create("n1", in_new_tab("n")));
    near.run_agent("n1");
    let mut far_control = far.connect();
    make(&mut far_control, helper("h1", "n1", among_helpers("th", "n1's helpers")));
    far.run_agent("h1");
    let mut api = near.api();
    until_some("the near daemon to read h1", || {
        (api.ask(read_pane("h1", None)).outcome() == api::Outcome::Done).then_some(())
    });

    tell(&mut near_control, "between h1 told n1");
    assert_eq!(heard(&near, 1), ["told:line:done:"]);
    let held = until_some("the parent to have the post", || {
        let (messages, _) = read(&mut near_control, &in_pane("n1"));
        (!messages.is_empty()).then_some(messages)
    });
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0].contains("your helper needs you"), "{held:?}");
}

/// A plugin's post to a group kept on the linked machine, sent while that machine's daemon is
/// stopped, waits for it rather than ending: once that daemon goes on it posts, and the plugin
/// hears the post end once.
#[test]
fn a_post_to_a_group_kept_on_a_stopped_linked_machine_is_posted_once_when_it_goes_on() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let mut far_control = far.connect();
    join(&mut far_control, &named("c"), "c", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    signal(&far, "-STOP");
    tell(&mut near_control, "post-far h@far c@far kept");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(heard_now(&near), Vec::<String>::new(), "ended while the far daemon was stopped");
    signal(&far, "-CONT");
    assert_eq!(heard(&near, 1), ["kept:line:done:"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(heard_now(&near), ["kept:line:done:"], "ended once");
    let (messages, _) = read(&mut far_control, &named("c"));
    let posted: Vec<&String> =
        messages.iter().filter(|line| line.ends_with("posted once")).collect();
    assert_eq!(posted.len(), 1, "{messages:?}");
}

/// Three machines in a row: the plugin's, the one that runs `f1`, and `home`, which keeps the
/// group `h` and which only `f1`'s machine is linked to. A guarded post about `f1` in `h@home` is
/// carried to `f1`'s machine, which posts it at `home`. With that last link down, `f1`'s machine
/// ends each try `gave_up` with `unreachable` at once. The plugin's watch calls again whenever a
/// try ends and asks for no wait, and the runtime waits all the same, so the plugin neither
/// spins against the link nor spends its rate limit; once `home` is back, the post lands once.
#[test]
fn a_try_relayed_to_an_unreachable_third_machine_is_not_repeated_at_once() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding: _holding } =
        linked();
    let home = Daemon::start_detecting_with(&[]);
    let mut home_control = home.connect();
    let mut home_log = following(&home);
    join(&mut home_control, &named("c"), "c", "h");
    // The far daemon's log also holds the near daemon's link to it.
    let to_home = link_named(&far, home.socket_path(), "home", &mut far_log, 2);
    assert_eq!(join(&mut far.connect(), &named("d"), "d", "h@home"), "h@home");

    cut(to_home, &mut far_log, &mut home_log, 1);
    tell(&mut near_control, "relay f1 h@home c@home relayed");
    // Two seconds: the repeat's five are well off, and the spin it replaces made dozens of tries.
    let limited = near_log.logged_until("verb.rate_limited", Duration::from_secs(2));
    let limited: Vec<&str> = limited
        .iter()
        .map(|line| line.line.as_str())
        .filter(|line| line.contains("verb.rate_limited"))
        .collect();
    assert_eq!(limited, Vec::<&str>::new(), "the plugin spun against the link");
    assert_eq!(heard_now(&near), ["relayed:line:gave_up:unreachable"], "only the first try");

    let _to_home = link_named(&far, home.socket_path(), "home", &mut far_log, 3);
    let heard = written(&near, "done", "the relayed post to land", |done| {
        done.iter().any(|line| line.starts_with("relayed:line:done"))
    });
    assert_eq!(heard.last().map(String::as_str), Some("relayed:line:done:"), "{heard:?}");
    std::thread::sleep(Duration::from_secs(1));
    let (messages, _) = read(&mut home_control, &named("c"));
    let posted: Vec<&String> =
        messages.iter().filter(|line| line.ends_with("relayed once")).collect();
    assert_eq!(posted.len(), 1, "{messages:?}");
}

/// Linked daemons can be different builds. A verb that sets a field the far daemon's protocol
/// does not have is refused `peer_too_old` where it was asked, before anything is bound or sent:
/// the far daemon would skip the field, and so act without the guard it held. A verb that sets
/// no such field is carried as ever.
#[test]
fn a_verb_with_a_guard_the_linked_daemon_is_too_old_for_is_refused_and_never_sent() {
    let since = format!("Expect.context_generation={}", proto::version::PROTOCOL.minor + 1);
    let newer = [("ZENO_DAEMON_FIELD_SINCE", since.as_str())];
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked_with(&newer);
    tell(&mut near_control, "guarded f1 stale");
    assert_eq!(heard(&near, 1), ["stale:call:refused:peer_too_old"]);

    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the unguarded compaction", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    far.set_agent_state("f1", proto::AgentState::Idle);
    assert_eq!(heard(&near, 2)[1], "nudge:line:done:");
    assert_eq!(compactions_typed(&far), 1, "only the unguarded one was sent");
}

/// Each verb that sets one thing about a pane is carried to the daemon that runs the pane as a
/// try, acts there, and ends once for the plugin that called it.
#[test]
fn a_plugin_names_colors_quiets_marks_and_hides_a_pane_on_the_linked_machine() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let mut far_control = far.connect();
    let mut f1 = || {
        let held = snapshot(&mut far_control);
        let pane = held.panes.iter().find(|pane| pane.pane == "f1").expect("f1").clone();
        // The far daemon holds the one pane, so a hidden tab is the tab holding it.
        let hidden = held.tabs.iter().any(|tab| tab.hidden);
        (pane, hidden)
    };
    tell(&mut near_control, "rename f1 n1 reviewer");
    tell(&mut near_control, "color f1 c1 blue");
    tell(&mut near_control, "quiet f1 q1");
    // The far agent is at work, so it has no finish to mark unread.
    tell(&mut near_control, "unread f1 u1");
    assert_eq!(
        heard(&near, 4),
        ["n1:line:done:", "c1:line:done:", "q1:line:done:", "u1:line:refused:busy"]
    );
    let (pane, hidden) = f1();
    assert_eq!(pane.name.as_deref(), Some("reviewer"));
    assert_eq!(pane.color.as_deref(), Some("blue"));
    assert!(pane.quiet && !pane.finished_unseen && !hidden, "{pane:?}");

    // An agent that finishes out of sight is unread already, so it is marked seen first.
    far.set_agent_state("f1", proto::AgentState::Idle);
    tell(&mut near_control, "seen f1 s1");
    assert_eq!(heard(&near, 5)[4], "s1:line:done:");
    assert!(!f1().0.finished_unseen);
    tell(&mut near_control, "unread f1 u2");
    tell(&mut near_control, "hide f1 h1");
    assert_eq!(heard(&near, 7)[5..], ["u2:line:done:", "h1:line:done:"]);
    let (pane, hidden) = f1();
    assert!(pane.finished_unseen && hidden, "{pane:?}");

    tell(&mut near_control, "show f1 w1");
    tell(&mut near_control, "color f1 c2 puce");
    assert_eq!(heard(&near, 9)[7..], ["w1:line:done:", "c2:line:refused:invalid"]);
    assert!(!f1().1, "shown again");
}

/// A pane asked for on the linked machine is made there, as a helper of the pane it names, and
/// the plugin hears which pane it was.
#[test]
fn a_plugin_makes_a_pane_on_the_linked_machine() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    tell(&mut near_control, "new f1 m1 reviewer");
    assert_eq!(heard(&near, 1), ["m1:line:done:"]);
    let made = written(&near, "made", "the pane it made", |made| made.len() == 2);
    let held = snapshot(&mut far.connect());
    let pane = held.panes.iter().find(|pane| pane.pane == made[0]).expect("made on the far one");
    assert_eq!(pane.callsign.as_deref(), Some(made[1].as_str()));
    assert_eq!(pane.name.as_deref(), Some("reviewer"));
    assert_eq!(pane.parent.as_deref(), Some("f1"));
    assert!(snapshot(&mut near_control).panes.iter().all(|pane| pane.pane != made[0]));
}

/// A canvas opened beside a pane on the linked machine is made there, by that machine's daemon,
/// and the plugin hears which pane it is. Reading it returns its document across the link, and
/// reflects later writes; a non-canvas far pane returns `cannot`, and a cut link returns
/// `unreachable`.
#[test]
fn a_plugin_opens_and_reads_a_canvas_on_the_linked_machine() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    tell(&mut near_control, "canvas f1 c1");
    assert_eq!(heard(&near, 1), ["c1:line:done:"]);
    let made = written(&near, "made", "the canvas it made", |made| made.len() == 2);
    let mut far_control = far.connect();
    let held = snapshot(&mut far_control);
    let canvas = held.panes.iter().find(|pane| pane.pane == made[0]).expect("made on the far one");
    assert_eq!(canvas.callsign.as_deref(), Some(made[1].as_str()));
    assert_eq!(canvas.canvas().map(|canvas| canvas.revision), Some(1), "{canvas:?}");
    assert_eq!(held.tabs.len(), 1, "it split the pane it was opened beside");
    assert!(snapshot(&mut near_control).panes.iter().all(|pane| pane.pane != made[0]));

    tell(&mut near_control, &format!("read {} r1", made[0]));
    assert_eq!(
        written(&near, "read", "initial far canvas read", |read| !read.is_empty()),
        ["ok:1:markdown::far"]
    );

    tell(&mut near_control, &format!("write-canvas {} w1 Report updated", made[0]));
    assert_eq!(heard(&near, 2)[1], "w1:line:done:");
    tell(&mut near_control, &format!("read {} r2", made[0]));
    assert_eq!(
        written(&near, "read", "updated far canvas read", |read| read.len() == 2)[1],
        "ok:2:markdown:Report:updated"
    );

    tell(&mut near_control, "read f1 r3");
    assert_eq!(
        written(&near, "read", "non-canvas far pane read", |read| read.len() == 3)[2],
        "err:cannot"
    );

    let write_html = proto::pane_request::WriteCanvas {
        pane: made[0].clone(),
        document: Some(proto::CanvasDocument {
            kind: proto::CanvasKind::Html.into(),
            body: b"<script>throw 1</script>".to_vec(),
            ..Default::default()
        }),
    };
    expect(
        &mut far_control,
        pane(proto::pane_request::Request::WriteCanvas(write_html)),
        proto::Outcome::Done,
    );
    let report = proto::ReportCanvasScriptErrors {
        pane: made[0].clone(),
        revision: 3,
        script_errors: Some(proto::CanvasScriptErrors {
            errors: vec![proto::CanvasScriptError {
                kind: proto::canvas_script_error::Kind::Exception.into(),
                message: "uncaught 1".into(),
                ..Default::default()
            }],
            truncated: false,
        }),
    };
    expect(
        &mut far_control,
        session(proto::session_request::Request::ReportCanvasScriptErrors(report)),
        proto::Outcome::Done,
    );
    tell(&mut near_control, &format!("read {} r4", made[0]));
    assert_eq!(
        written(&near, "read", "far canvas script errors", |read| read.len() == 4)[3],
        "ok:3:html::<script>throw 1</script>:uncaught 1"
    );

    cut(holding, &mut near_log, &mut far_log, 1);
    tell(&mut near_control, &format!("read {} r5", made[0]));
    assert_eq!(
        written(&near, "read", "disconnected far canvas read", |read| read.len() == 5)[4],
        "err:unreachable"
    );
}

/// Reading a canvas on a linked daemon speaking a protocol before `PEER_CANVAS_READ` returns
/// `peer_too_old` without sending the call.
#[test]
fn reading_a_canvas_on_an_older_linked_daemon_returns_peer_too_old() {
    let Linked { near, far, mut near_control, holding: _holding, .. } =
        linked_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.22")]);
    let mut far_control = far.connect();
    let create = proto::pane_request::CreateCanvas {
        pane: "c1".into(),
        placement: Some(in_new_tab("tc")),
        document: Some(proto::CanvasDocument {
            kind: proto::CanvasKind::Markdown.into(),
            body: b"older".to_vec(),
            image_type: String::new(),
            title: "Note".into(),
        }),
        opened_by: None,
        ..Default::default()
    };
    expect(
        &mut far_control,
        pane(proto::pane_request::Request::CreateCanvas(create)),
        proto::Outcome::Done,
    );
    until_some("c1 mirrored on near", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().any(|pane| pane.pane == "c1").then_some(())
    });
    tell(&mut near_control, "read c1 r1");
    assert_eq!(
        written(&near, "read", "peer_too_old read", |read| !read.is_empty()),
        ["err:peer_too_old"]
    );
}

/// A linked daemon from before the verbs on a pane that came after the first six is never sent
/// one: the call is refused `peer_too_old`, and binds nothing.
#[test]
fn a_verb_the_linked_daemon_is_too_old_for_is_refused_and_never_sent() {
    let since = format!("VerbTry.rename={}", proto::version::PROTOCOL.minor + 1);
    let newer = [("ZENO_DAEMON_FIELD_SINCE", since.as_str())];
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked_with(&newer);
    tell(&mut near_control, "rename f1 old reviewer");
    assert_eq!(heard(&near, 1), ["old:call:refused:peer_too_old"]);
    tell(&mut near_control, "color f1 hue blue");
    assert_eq!(heard(&near, 2)[1], "hue:line:done:");
    let held = snapshot(&mut far.connect());
    let pane = held.panes.iter().find(|pane| pane.pane == "f1").expect("f1");
    assert_eq!((pane.name.as_deref(), pane.color.as_deref()), (None, Some("blue")));
}

fn heard_by_the_far_agent(far: &Daemon, line: &str) -> bool {
    std::fs::read_to_string(far.root().join("home/fake-agent-heard"))
        .unwrap_or_default()
        .lines()
        .any(|heard| heard == line)
}

#[test]
fn a_raw_send_is_typed_into_the_linked_machines_pane_at_once() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    tell(&mut near_control, "send f1 s1 hello-there");
    assert_eq!(heard(&near, 1), ["s1:line:done:"]);
    until_some("the far agent to read the line", || {
        heard_by_the_far_agent(&far, "hello-there").then_some(())
    });
}

#[test]
fn a_raw_send_to_a_linked_daemon_that_predates_it_is_refused_and_types_nothing() {
    let Linked { near, far, mut near_control, holding: _holding, .. } =
        linked_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]);
    tell(&mut near_control, "send f1 s1 hello-there");
    assert_eq!(heard(&near, 1), ["s1:call:refused:peer_too_old"]);
    tell(&mut near_control, "color f1 hue blue");
    assert_eq!(heard(&near, 2)[1], "hue:line:done:");
    assert!(!heard_by_the_far_agent(&far, "hello-there"));
}

#[test]
fn a_tracked_post_refuses_a_pane_hop_that_would_drop_its_source() {
    let Linked { near, far, mut near_control, holding: _holding, .. } =
        linked_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.20")]);
    join(&mut near_control, &msg_request::Caller::default(), "@human", "g");
    join(&mut far.connect(), &named("c"), "c", "g");
    tell(&mut near_control, "ask-about f1 tracked");
    assert_eq!(heard(&near, 1), ["tracked:call:refused:peer_too_old"]);
    assert!(!posts_in(&mut near_control, "g").iter().any(|post| post.contains("over budget")));
}

#[test]
fn a_tracked_post_refuses_a_home_that_would_drop_its_source() {
    let Linked { near, far, mut near_control, holding: _holding, .. } =
        linked_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.20")]);
    let mut home = far.connect();
    join(&mut home, &named("c"), "c", "h");
    join(&mut home, &msg_request::Caller::default(), "@human", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    tell(&mut near_control, "ask-far h@far tracked");
    assert_eq!(heard(&near, 1), ["tracked:line:refused:peer_too_old"]);
    assert!(!posts_in(&mut home, "h").iter().any(|post| post.contains("over budget")));

    tell(&mut near_control, "post-far h@far @human untracked plain");
    assert_eq!(heard(&near, 2)[1], "untracked:line:done:");
    assert!(posts_in(&mut home, "h").iter().any(|post| post.contains("plain")));
}

#[test]
fn a_tracked_post_checks_the_home_link_again_after_crossing_the_pane_link() {
    let (linked, _) = linked_as(near_with(&[]), &[("ZENO_DAEMON_PEERS_SPEAK", "1.20")], None);
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding: _holding } =
        linked;
    let home = Daemon::start_detecting();
    let mut home_control = home.connect();
    join(&mut home_control, &named("c"), "c", "h");
    let _from_publisher = link_named(&near, home.socket_path(), "home", &mut near_log, 2);
    let _from_pane = link_named(&far, home.socket_path(), "home", &mut far_log, 2);
    assert_eq!(join(&mut near_control, &msg_request::Caller::default(), "@human", "h"), "h@home");
    assert_eq!(join(&mut far.connect(), &named("d"), "d", "h@home"), "h@home");

    tell(&mut near_control, "ask-about f1 tracked h@home");
    assert_eq!(heard(&near, 1), ["tracked:line:refused:peer_too_old"]);
    assert!(!posts_in(&mut home_control, "h").iter().any(|post| post.contains("over budget")));
}

/// The ending of a try is lost on the link, so the plugin hears `unknown` with `no_answer` at
/// the deadline: the compaction may have been typed, and was. A repeat under the same operation
/// is the next try, and the far daemon's record answers it `done` with `already`: typed once.
#[test]
fn a_lost_ending_reads_no_answer_and_a_repeat_is_answered_from_the_record() {
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    far.set_agent_state("f1", proto::AgentState::Idle);
    pump.lose(VerbFrame::Ended, 1);
    tell(&mut near_control, "patient f1 brief");
    until_some("the far agent to take the compaction", || {
        (compactions_typed(&far) == 1).then_some(())
    });
    assert_eq!(heard(&near, 1), ["brief:line:unknown:no_answer"]);

    tell(&mut near_control, "patient f1 brief");
    assert_eq!(heard(&near, 2)[1], "brief:line:done::already");
    assert_eq!(compactions_typed(&far), 1, "the repeat typed nothing");
}

/// The far daemon posts a guarded post about `f1` in `f1`'s conversation, and its answer is lost
/// on the link, so the plugin hears `unknown` with `no_answer` at the deadline. A repeat under the
/// same operation is answered `done` with `already` from the far daemon's record, and the
/// conversation holds the post once.
#[test]
fn a_guarded_post_whose_answer_is_lost_is_posted_once() {
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    pump.lose(VerbFrame::Ended, 1);
    tell(&mut near_control, "patiently post-current f1 told");
    assert_eq!(heard(&near, 1), ["told:line:unknown:no_answer"]);

    tell(&mut near_control, "patiently post-current f1 told");
    assert_eq!(heard(&near, 2)[1], "told:line:done::already");
    let (messages, _) = read(&mut far.connect(), &in_pane("f1"));
    let posted: Vec<&String> =
        messages.iter().filter(|line| line.ends_with("posted where the pane is")).collect();
    assert_eq!(posted.len(), 1, "{messages:?}");
}

/// A banner about `f1` is told to the person by the far daemon, which posts it in `g`, kept here.
/// Its answer is lost on the way back, so the plugin hears `unknown` with `no_answer`; a repeat
/// is answered `done` with `already`, and `g` holds the banner once.
#[test]
fn a_banner_whose_answer_is_lost_is_raised_once() {
    use proto::msg_answer::entry::What;
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    join(&mut near_control, &msg_request::Caller::default(), "@human", "g");
    // The far daemon posts in a group it holds a copy of.
    join(&mut far.connect(), &named("c"), "c", "g");
    pump.lose(VerbFrame::Ended, 1);
    tell(&mut near_control, "patiently ask-about f1 asked");
    assert_eq!(heard(&near, 1), ["asked:line:unknown:no_answer"]);

    tell(&mut near_control, "patiently ask-about f1 asked");
    assert_eq!(heard(&near, 2)[1], "asked:line:done::already");
    let entries = crate::claude_code_wake_socket::entries_of(&mut near_control, "g");
    let banners: Vec<Vec<String>> = entries
        .into_iter()
        .filter_map(|entry| match entry.what {
            Some(What::Post(post))
                if post.author == "@zeno" && post.body.contains("over budget") =>
            {
                Some(post.options)
            }
            _ => None,
        })
        .collect();
    assert_eq!(banners, [["Yes", "No"]], "one banner, offering its answers");
}

#[test]
fn a_banner_waiting_for_the_conversation_home_is_logged_and_listed_as_pending() {
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, mut near_log, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    make(&mut near_control, create("n1", in_new_tab("t1")));
    near.run_agent("n1");
    near.set_agent_state("n1", proto::AgentState::Working);
    let mut far_control = far.connect();
    join(&mut far_control, &named("d"), "d", "h");
    join(&mut far_control, &msg_request::Caller::default(), "@human", "h");
    assert_eq!(join(&mut near_control, &named("e"), "e", "h"), "h@far");

    pump.hold(VerbFrame::Post);
    tell(&mut near_control, "ask-about n1 budget h@far");
    let status = || {
        session(proto::session_request::Request::PluginStatus(
            proto::session_request::PluginStatus { name: "carrier".into() },
        ))
    };
    let pending = until_some("the held post to appear in plugin status", || {
        let answer = near_control.ask(status()).answer;
        let Some(proto::answer::Detail::PluginStatus(report)) = answer.detail else {
            panic!("unexpected answer: {answer:?}");
        };
        report
            .pending_intents
            .into_iter()
            .find(|intent| intent.reason == "waiting_for_conversation_home")
    });
    assert_eq!(
        (&*pending.operation, &*pending.intent, pending.pane.as_deref()),
        ("budget", "post", Some("n1"))
    );
    let lines = near_log.logged_until("plugin.intent.held", PATIENCE);
    assert!(lines.iter().any(|line| {
        let record: serde_json::Value = serde_json::from_str(&line.line).unwrap();
        record["event"] == "plugin.intent.held"
            && record["plugin"] == "carrier"
            && record["operation"] == "budget"
            && record["reason"] == "waiting_for_conversation_home"
    }));
    pump.release(VerbFrame::Post);
    assert_eq!(heard(&near, 1), ["budget:line:done:"]);
    let Some(proto::answer::Detail::PluginStatus(report)) =
        near_control.ask(status()).answer.detail
    else {
        panic!("expected plugin status");
    };
    assert!(report.pending_intents.is_empty());
    assert!(banner_in(&mut far_control, "h", 0) > 0);
}

/// The far daemon tells `n1`, here, that its helper `h1` on the far machine needs it, and its
/// answer is lost on the link. A repeat is answered `done` with `already`, and the parent holds the
/// post once.
#[test]
fn a_post_to_a_parent_whose_answer_is_lost_reaches_the_parent_once() {
    let pump = VerbPump::new();
    let near = Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[CARRIER]);
    let (Linked { near, far, mut near_control, mut near_log, holding: _holding, .. }, _relay) =
        link_daemons(near, Daemon::start_held(), Some(&pump));
    make(&mut near_control, create("n1", in_new_tab("n")));
    near.run_agent("n1");
    make(&mut far.connect(), helper("h1", "n1", among_helpers("th", "n1's helpers")));
    far.run_agent("h1");
    let mut api = near.api();
    until_some("the near daemon to read h1", || {
        (api.ask(read_pane("h1", None)).outcome() == api::Outcome::Done).then_some(())
    });
    pump.lose(VerbFrame::Ended, 1);
    tell(&mut near_control, "patiently between h1 told n1");
    until_some("the first ending to be dropped", || {
        (pump.seen(VerbFrame::Ended) == 1).then_some(())
    });
    // Expire the lost try, then give the plugin's store time to save its ending.
    let save_delay = Duration::from_secs(1);
    near.advance(Duration::from_secs(3));
    near.advance(save_delay);
    assert_eq!(heard(&near, 1), ["told:line:unknown:no_answer"]);

    tell(&mut near_control, "patiently between h1 told n1");
    let ended = r#""event":"verb.ended""#;
    let logged = near_log.logged_times_until(ended, 2, PATIENCE);
    assert_eq!(logged.iter().filter(|line| line.line.contains(ended)).count(), 2);
    near.advance(save_delay);
    assert_eq!(heard(&near, 2)[1], "told:line:done::already");
    let (messages, _) = read(&mut near_control, &in_pane("n1"));
    let told: Vec<&String> =
        messages.iter().filter(|line| line.ends_with("your helper needs you")).collect();
    assert_eq!(told.len(), 1, "{messages:?}");
}

/// A try that arrives twice is carried out once, and an ending that arrives twice is told once.
#[test]
fn a_try_and_an_ending_delivered_twice_act_once_and_are_told_once() {
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    far.set_agent_state("f1", proto::AgentState::Idle);
    pump.repeat(VerbFrame::Try);
    pump.repeat(VerbFrame::Ended);
    tell(&mut near_control, "plain f1 nudge");
    assert_eq!(heard(&near, 1), ["nudge:line:done:"]);
    until_some("both copies of the try to cross", || {
        (pump.seen(VerbFrame::Try) >= 1).then_some(())
    });
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(heard_now(&near), ["nudge:line:done:"], "told once");
    assert_eq!(compactions_typed(&far), 1, "typed once");
}

/// A cancel overtakes its try on the link. The far daemon remembers the cancel, so the try that
/// arrives after it does nothing and is answered `cancelled`: the plugin hears one ending.
#[test]
fn a_cancel_that_overtakes_its_try_leaves_the_try_doing_nothing() {
    let pump = VerbPump::new();
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _relay) =
        linked_through(&pump);
    far.set_agent_state("f1", proto::AgentState::Idle);
    pump.hold(VerbFrame::Try);
    tell(&mut near_control, "plain f1 nudge");
    until_some("the try to reach the link", || (pump.held(VerbFrame::Try) == 1).then_some(()));
    tell(&mut near_control, "cancel f1 nudge");
    until_some("the cancel to cross", || (pump.seen(VerbFrame::Cancel) >= 1).then_some(()));
    until_some("the far daemon to record and answer the cancel", || {
        (pump.seen(VerbFrame::Ended) >= 1).then_some(())
    });
    pump.release(VerbFrame::Try);

    assert_eq!(heard(&near, 1), ["nudge:line:cancelled:"]);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(heard_now(&near).len(), 1, "{:?}", heard_now(&near));
    assert_eq!(compactions_typed(&far), 0, "nothing was typed");
}

/// The two daemons' clocks are hours apart, and a try is still carried out: the far daemon
/// counts the time the try had left, never its own clock against the deadline. Past twelve
/// hours after the deadline by its clock, the try is `late` and does nothing.
#[test]
fn clocks_hours_apart_change_nothing_and_thirteen_hours_ahead_is_late() {
    let five_hours_ms = (5 * 60 * 60 * 1000).to_string();
    let ahead = [("ZENO_DAEMON_CLOCK_OFFSET_MS", five_hours_ms.as_str())];
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _) =
        linked_as(near_with(&[]), &ahead, None);
    far.set_agent_state("f1", proto::AgentState::Idle);
    tell(&mut near_control, "plain f1 nudge");
    assert_eq!(heard(&near, 1), ["nudge:line:done:"]);
    assert_eq!(compactions_typed(&far), 1);

    let thirteen_hours_ms = (13 * 60 * 60 * 1000).to_string();
    let ahead = [("ZENO_DAEMON_CLOCK_OFFSET_MS", thirteen_hours_ms.as_str())];
    let (Linked { near, far, mut near_control, holding: _holding, .. }, _) =
        linked_as(near_with(&[]), &ahead, None);
    far.set_agent_state("f1", proto::AgentState::Idle);
    tell(&mut near_control, "plain f1 nudge");
    assert_eq!(heard(&near, 1), ["nudge:line:gave_up:late"]);
    assert_eq!(compactions_typed(&far), 0);
}

/// The daemon that acts is killed with a carried compaction queued, and starts again. Its record
/// ends `gave_up` with `restarted`, and the try the near daemon sends again once the link is back
/// is answered from that record: the plugin hears one ending and nothing was typed.
#[test]
fn the_acting_daemon_restarted_with_a_try_queued_answers_restarted_once_relinked() {
    let Linked { near, mut far, mut near_control, mut near_log, holding, .. } = linked();
    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    drop(holding);
    far.kill();
    far.restart();
    assert!(heard_now(&near).is_empty(), "nothing heard while unlinked: {:?}", heard_now(&near));

    let _holding = link(&near, &far, &mut near_log, 2);
    assert_eq!(heard(&near, 1), ["nudge:line:gave_up:restarted"]);
    assert_eq!(compactions_typed(&far), 0);
}

/// The daemon that was asked is killed after it sent a try and before the answer, and starts
/// again. Its binding is on disk, so once the link is back it sends the try again, and the
/// plugin, loaded afresh, hears the one ending.
#[test]
fn the_asked_daemon_restarted_before_the_answer_sends_the_try_again_and_hears_it_end() {
    let pump = VerbPump::new();
    let (Linked { mut near, far, mut near_control, holding, .. }, relay) = linked_through(&pump);
    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the compaction", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    assert_eq!(pump.seen(VerbFrame::Try), 1);
    drop((holding, near_control));
    near.kill();
    near.restart();

    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    until_some("the restarted daemon to send the try again", || {
        (pump.seen(VerbFrame::Try) == 2).then_some(())
    });
    far.set_agent_state("f1", proto::AgentState::Idle);
    assert_eq!(heard(&near, 1), ["nudge:line:done:"]);
    assert_eq!(compactions_typed(&far), 1, "typed once");
}

/// Asks the near daemon to act on a pane as a program does, from a thread of its own, since the
/// request is answered only once the far daemon says what became of it.
fn program_asks(
    near: &Daemon,
    request: api::pane_request::Request,
) -> std::thread::JoinHandle<ApiAsked> {
    let mut program = near.api();
    std::thread::spawn(move || program.ask(on_pane(request)))
}

fn program_compacts(near: &Daemon, guards: api::Guards) -> std::thread::JoinHandle<ApiAsked> {
    let compact = api::CompactAgent {
        pane: "f1".to_string(),
        guards: Some(guards),
        ..api::CompactAgent::default()
    };
    program_asks(near, api::pane_request::Request::Compact(compact))
}

fn program_types(
    near: &Daemon,
    pane: &str,
    text: String,
    guards: api::Guards,
) -> std::thread::JoinHandle<ApiAsked> {
    let typed = api::TypeText {
        pane: pane.to_string(),
        text,
        guards: Some(guards),
        ..api::TypeText::default()
    };
    program_asks(near, api::pane_request::Request::Type(typed))
}

/// Waits until the near daemon has given `operation` to its link, whether or not it has left. Read
/// from its journal, since reading the operation also waits for the far daemon.
fn until_sent(near: &Daemon, operation: &str) {
    let named = format!(r#""operation":"{operation}""#);
    until_some(&format!("the near daemon to send {operation}"), || {
        let journal = journal(near, "asked.log");
        let mut lines = journal.lines();
        lines
            .any(|line| line.contains(&named) && line.contains(r#""standing":"sent""#))
            .then_some(())
    });
}

fn under(operation: &str) -> api::Guards {
    api::Guards { operation: Some(operation.to_string()), ..api::Guards::default() }
}

fn answered(asking: std::thread::JoinHandle<ApiAsked>) -> (api::Outcome, api::VerbStanding) {
    let asked = asking.join().expect("the program is answered");
    match &asked.answer.detail {
        Some(api::answer::Detail::Standing(standing)) => (asked.outcome(), standing.clone()),
        _ => panic!("the answer says no standing: {:?}", asked.answer),
    }
}

/// A guard fails on the machine that acts, and the program's own request is refused for it.
#[test]
fn a_programs_guard_that_fails_on_the_linked_machine_refuses_its_request() {
    let Linked { near, far, holding: _holding, .. } = linked();
    let expect = api::Expect { context_generation: Some(99), ..api::Expect::default() };
    let guarded = api::Guards { expect: Some(expect), ..under("stale") };
    let (outcome, standing) = answered(program_compacts(&near, guarded));
    assert_eq!(outcome, api::Outcome::Refused);
    let ending = standing.ending.expect("why it was refused");
    assert_eq!((ending.reason.as_str(), ending.guard.as_str()), ("guard", "context_generation"));
    assert!(far_pending(&far).is_empty());
}

/// A program is told its work is queued once the machine that acts says so, and not before.
#[test]
fn a_programs_request_is_answered_queued_once_the_linked_machine_admits_it() {
    let pump = VerbPump::new();
    let (Linked { near, far: _far, holding: _holding, .. }, _relay) = linked_through(&pump);
    pump.hold(VerbFrame::Admitted);
    let asking = program_compacts(&near, under("tidy"));
    until_some("the far daemon to admit it", || {
        (pump.held(VerbFrame::Admitted) == 1).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!asking.is_finished(), "answered before the far daemon was heard");
    pump.release(VerbFrame::Admitted);
    let (outcome, standing) = answered(asking);
    assert_eq!((outcome, standing.standing()), (api::Outcome::Done, api::Standing::Queued));
}

/// The link drops with the admission on it. The try is sent again when the link returns, and
/// the far daemon, which has it queued, admits that copy as it did the first.
#[test]
fn an_admission_lost_with_the_link_is_told_again_once_it_returns() {
    let pump = VerbPump::new();
    let (linked, relay) = linked_through(&pump);
    let Linked { near, far, mut near_log, mut far_log, holding, .. } = linked;
    pump.lose(VerbFrame::Admitted, 1);
    let asking = program_compacts(&near, under("tidy"));
    until_some("the admission to be lost", || (pump.seen(VerbFrame::Admitted) == 1).then_some(()));
    cut(holding, &mut near_log, &mut far_log, 1);
    assert!(!asking.is_finished(), "answered with the link down");
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let (outcome, standing) = answered(asking);
    assert_eq!((outcome, standing.standing()), (api::Outcome::Done, api::Standing::Queued));
    assert_eq!(far_pending(&far), [i32::from(proto::PanePending::Compaction)], "queued once");
}

/// A try reaches the far daemon after its program was told `no_answer`. The program's next try
/// finds that work queued there, and is answered as a repeat of it, though the far daemon's first
/// word of that is lost with the link.
#[test]
fn a_programs_next_try_that_finds_its_work_queued_on_the_linked_machine_is_already_so() {
    let pump = VerbPump::new();
    let (linked, relay) = linked_through(&pump);
    let Linked { near, far, mut near_log, mut far_log, holding, .. } = linked;
    pump.hold(VerbFrame::Try);
    let hurried = api::Guards { give_up_after_ms: 10_000, ..under("tidy") };
    let (outcome, standing) = answered(program_compacts(&near, hurried));
    assert_eq!(outcome, api::Outcome::Unknown);
    assert_eq!(standing.ending.expect("why").reason, "no_answer");
    pump.release(VerbFrame::Try);
    until_some("the far daemon to queue the first try", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    until_some("the first try's admission", || (pump.seen(VerbFrame::Admitted) == 1).then_some(()));
    pump.lose(VerbFrame::Admitted, 1);
    let asking = program_compacts(&near, under("tidy"));
    until_some("the second try's admission to be lost", || {
        (pump.seen(VerbFrame::Admitted) == 2).then_some(())
    });
    cut(holding, &mut near_log, &mut far_log, 1);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let (outcome, standing) = answered(asking);
    assert_eq!((outcome, standing.standing()), (api::Outcome::AlreadySo, api::Standing::Queued));
}

fn operation(near: &Daemon, operation: &str) -> api::OperationStanding {
    operation_standing(&near.api().ask(read_operation(operation))).clone()
}

/// A program reads the far daemon's record of its compaction, queued and then done.
#[test]
fn a_program_reads_the_record_the_linked_machine_keeps_of_its_operation() {
    let Linked { near, far, holding: _holding, .. } = linked();
    answered(program_compacts(&near, under("tidy")));
    let queued = operation(&near, "tidy");
    assert_eq!((queued.standing(), &queued.ending), (api::Standing::Queued, &None));
    let record = queued.record.expect("the far daemon's record");
    assert_eq!((record.try_number, record.standing()), (1, api::Standing::Queued));

    far.set_agent_state("f1", proto::AgentState::Idle);
    let done = until_some("the far record to end", || {
        let read = operation(&near, "tidy");
        read.record.as_ref().is_some_and(|it| it.standing() == api::Standing::Done).then_some(read)
    });
    assert_eq!(done.ending.expect("taken from the record if nowhere else").outcome, "done");
}

/// The ending is lost on the link. Reading the operation finds it in the far daemon's record and
/// the near daemon takes it, so a repeat is answered with it and nothing more is typed.
#[test]
fn an_ending_lost_on_the_link_is_taken_from_the_linked_machines_record() {
    let pump = VerbPump::new();
    let (Linked { near, far, holding: _holding, .. }, _relay) = linked_through(&pump);
    pump.lose(VerbFrame::Ended, 1);
    far.set_agent_state("f1", proto::AgentState::Idle);
    answered(program_compacts(&near, under("tidy")));
    until_some("the ending to be lost", || (pump.seen(VerbFrame::Ended) == 1).then_some(()));

    let read = operation(&near, "tidy");
    assert_eq!(read.standing(), api::Standing::Done);
    assert_eq!(read.ending.expect("the ending the record has").outcome, "done");
    let (outcome, standing) = answered(program_compacts(&near, under("tidy")));
    assert_eq!((outcome, standing.standing()), (api::Outcome::AlreadySo, api::Standing::Done));
    assert_eq!(compactions_typed(&far), 1);
}

/// A program's repeat waits on the far daemon's record while the try it found in flight is
/// cancelled, and another begins under the name, which stays queued or is done. The repeat is
/// answered with the later try's number and how the later try stands.
#[test]
fn a_repeat_that_another_try_overtakes_is_answered_with_that_try_alone() {
    overtaken(proto::AgentState::Working);
    overtaken(proto::AgentState::Idle);
}

fn overtaken(agent: proto::AgentState) {
    let pump = VerbPump::new();
    let (Linked { near, far, holding: _holding, .. }, _relay) = linked_through(&pump);
    let mut watcher = near.api();
    watcher.subscribe(&[api::Topic::Panes]);
    let mut ended = || {
        let heard = watcher.event_matching("a try to end", |event| {
            matches!(event.event, Some(api::event::Event::IntentEnded(_)))
        });
        let Some(api::event::Event::IntentEnded(ended)) = heard.event else { unreachable!() };
        ended.outcome
    };
    let (_, first) = answered(program_compacts(&near, under("tidy")));
    pump.hold(VerbFrame::Record);
    let repeat = program_compacts(&near, under("tidy"));
    until_some("the repeat to read the far record", || {
        (pump.held(VerbFrame::Record) == 1).then_some(())
    });

    near.api().ask(cancel("tidy"));
    assert_eq!(ended(), "cancelled");
    far.set_agent_state("f1", agent);
    let (_, second) = answered(program_compacts(&near, under("tidy")));
    assert!(second.submission > first.submission, "another try: {first:?}, {second:?}");
    if agent == proto::AgentState::Idle {
        assert_eq!(ended(), "done");
    }
    pump.release(VerbFrame::Record);

    // The daemon gives the read up after a while, so a slow run may be answered from the first.
    let (_, standing) = answered(repeat);
    let of = match standing.ending.as_ref().map(|ending| ending.outcome.as_str()) {
        Some("cancelled") => first.submission,
        _ => second.submission,
    };
    assert_eq!(standing.submission, of, "{standing:?}");
}

/// A record on a machine that is unlinked, or has stopped, is left out.
#[test]
fn a_record_on_a_linked_machine_that_cannot_be_asked_is_left_out() {
    let Linked { near, far, mut near_log, mut far_log, holding, .. } = linked();
    answered(program_compacts(&near, under("tidy")));
    signal(&far, "-STOP");
    let stopped = operation(&near, "tidy");
    signal(&far, "-CONT");
    cut(holding, &mut near_log, &mut far_log, 1);
    for read in [stopped, operation(&near, "tidy")] {
        assert_eq!((read.standing(), read.record), (api::Standing::Queued, None));
    }
}

/// One linked machine stops reading its link, with a frame too large for the socket on it. A
/// request for a second machine's pane is answered all the same, and so is a join of a group kept on
/// the first, which is refused. A request for the first that
/// never left is given up as unreachable, and is not sent once the machine reads again.
#[test]
fn a_linked_machine_that_stops_reading_holds_up_no_other_machines_verbs() {
    let pump = VerbPump::new();
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    let held = Daemon::start_held_with_plugins(binary, &[CARRIER]);
    let (linked, _relay) = linked_as(held, &[], Some(&pump));
    let Linked { near, far, mut near_control, mut near_log, holding: _holding, .. } = linked;
    join(&mut far.connect(), &named("d"), "d", "h");
    let other = Daemon::start_detecting_with(&[]);
    make(&mut other.connect(), create("o1", in_new_tab("t1")));
    other.run_agent("o1");
    other.set_agent_state("o1", proto::AgentState::Working);
    let _other_holding = link_named(&near, other.socket_path(), "other", &mut near_log, 2);
    let mut program = near.api();
    until_some("the near daemon to read o1", || {
        (program.ask(read_pane("o1", None)).outcome() == api::Outcome::Done).then_some(())
    });

    let within = |give_up_after_ms, operation| api::Guards { give_up_after_ms, ..under(operation) };
    let ended = |asking| {
        let (outcome, standing) = answered(asking);
        (outcome, standing.ending.map_or_else(String::new, |ending| ending.reason))
    };
    // The relay takes the first large line whole, and the second fills the link behind it.
    let large = "x".repeat(1 << 20);
    pump.stall();
    let taken = program_types(&near, "f1", large.clone(), within(2000, "taken"));
    pump.until_stalled();
    let _blocking = program_types(&near, "f1", large, within(15_000, "blocking"));
    until_sent(&near, "blocking");
    near.advance(Duration::from_secs(2));
    assert_eq!(ended(taken), (api::Outcome::Unknown, "no_answer".to_string()), "a line that left");
    let queued = program_types(&near, "f1", "never sent".into(), within(1000, "queued"));
    until_sent(&near, "queued");
    near.advance(Duration::from_secs(1));
    assert_eq!(ended(queued), (api::Outcome::Refused, "unreachable".to_string()));
    let asking = program_compacts(&near, under("cancelled"));
    until_sent(&near, "cancelled");
    near.api().ask(cancel("cancelled"));
    let (_, standing) = answered(asking);
    assert_eq!(standing.ending.expect("it ended").outcome, "cancelled", "never sent");
    let elsewhere_group = Asked::Join(msg_request::Join {
        name: Some("c".to_string()),
        group: Some("h@far".to_string()),
    });
    expect(&mut near_control, msg(&named("c"), elsewhere_group), proto::Outcome::Refused);
    let elsewhere = program_types(&near, "o1", "hello".into(), under("elsewhere"));
    assert_eq!(ended(elsewhere), (api::Outcome::Done, String::new()));

    pump.resume();
    let (outcome, _) = answered(program_compacts(&near, under("after")));
    assert_eq!(outcome, api::Outcome::Done);
    assert_eq!(pump.seen(VerbFrame::Try), 3, "the two large lines, and the compaction");
}

/// The plugin posts twice in a group the linked machine keeps, and the first post is slow to get
/// there. The second waits for it.
#[test]
fn a_plugins_posts_to_a_group_on_another_machine_land_in_the_order_they_were_made() {
    let pump = VerbPump::new();
    let (linked, _relay) = linked_through(&pump);
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked;
    let mut far_control = far.connect();
    join(&mut far_control, &named("c"), "c", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    pump.hold_next(VerbFrame::Post);
    tell(&mut near_control, "post-far h@far c@far one first");
    until("the first post to be held", || pump.held(VerbFrame::Post) == 1, ());
    tell(&mut near_control, "post-far h@far c@far two second");
    let given_up_at = std::time::Instant::now() + SECOND_POST;
    while posts_in(&mut far_control, "h").is_empty() && std::time::Instant::now() < given_up_at {
        std::thread::sleep(Duration::from_millis(10));
    }
    pump.release(VerbFrame::Post);
    assert_eq!(heard(&near, 2), ["one:line:done:", "two:line:done:"]);
    assert_eq!(posts_in(&mut far_control, "h"), ["first", "second"]);
}

/// How long the second post is given to overtake the one held back. Sent without waiting, it lands
/// within 100 ms.
const SECOND_POST: Duration = Duration::from_secs(1);

/// What Zeno has posted in `group`, in order.
fn posts_in(home: &mut Control, group: &str) -> Vec<String> {
    use proto::msg_answer::entry::What;
    let entries = crate::claude_code_wake_socket::entries_of(home, group);
    let posts = entries.into_iter().filter_map(|entry| match entry.what {
        Some(What::Post(post)) if post.author == "@zeno" => Some(post.body),
        _ => None,
    });
    posts.collect()
}

/// The number of the `nth` banner that offers answers in `group`, once the daemon that keeps the
/// group holds it.
fn banner_in(home: &mut Control, group: &str, nth: usize) -> u64 {
    use proto::msg_answer::entry::What;
    until_some("the banner to be posted in its group", || {
        let entries = crate::claude_code_wake_socket::entries_of(home, group);
        let mut banners = entries.into_iter().filter(|entry| {
            matches!(&entry.what, Some(What::Post(post))
                if post.author == "@zeno" && !post.options.is_empty())
        });
        banners.nth(nth).map(|entry| entry.number)
    })
}

/// The person picks `Yes` on the banner `question` of `group`, at the daemon that keeps the group.
fn answer_yes(home: &mut Control, group: &str, question: u64) {
    let answer = Asked::Post(msg_request::Post {
        group: Some(group.to_string()),
        body: "Answer: Yes".to_string(),
        answering: Some(msg_request::Answering { question, answer: "Yes".to_string() }),
        ..Default::default()
    });
    expect(home, msg(&msg_request::Caller::default(), answer), proto::Outcome::Done);
}

/// The answers the plugin has heard to its banners, once it has heard `count`.
fn answers_heard(near: &Daemon, count: usize) -> Vec<String> {
    written(near, "banner", &format!("{count} answers"), |heard| heard.len() >= count)
}

/// A plugin raises banners in a group the linked machine keeps. The person's answer there reaches
/// the plugin with the banner's operation and data. One given while the link is down, or while
/// the plugin's daemon is, is told once the two are linked again, and none is told twice.
#[test]
fn the_persons_answer_reaches_a_plugin_on_a_machine_that_does_not_keep_the_group() {
    let Linked { mut near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    let mut far_control = far.connect();
    join(&mut far_control, &named("c"), "c", "h");
    join(&mut far_control, &msg_request::Caller::default(), "@human", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    for operation in ["first", "second", "third"] {
        tell(&mut near_control, &format!("ask-far h@far {operation}"));
    }
    let posted = ["first:line:done:", "second:line:done:", "third:line:done:"];
    assert_eq!(heard(&near, 3), posted);
    let asked: Vec<u64> = (0..3).map(|nth| banner_in(&mut far_control, "h", nth)).collect();
    answer_yes(&mut far_control, "h", asked[0]);
    assert_eq!(answers_heard(&near, 1), ["first:Yes:3:h@far"]);

    cut(holding, &mut near_log, &mut far_log, 1);
    answer_yes(&mut far_control, "h", asked[1]);
    let holding = link(&near, &far, &mut near_log, 2);
    assert_eq!(answers_heard(&near, 2)[1], "second:Yes:3:h@far");

    near.kill();
    drop(holding);
    answer_yes(&mut far_control, "h", asked[2]);
    near.restart();
    let _holding = link(&near, &far, &mut following(&near), 1);
    let all = ["first:Yes:3:h@far", "second:Yes:3:h@far", "third:Yes:3:h@far"];
    assert_eq!(answers_heard(&near, 3), all);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(answers_heard(&near, 3), all, "an answer was told again");
}

#[test]
fn reconnecting_replays_a_tracked_answer_after_its_listener_failed() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    let mut home = far.connect();
    join(&mut home, &named("c"), "c", "h");
    join(&mut home, &msg_request::Caller::default(), "@human", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");

    tell(&mut near_control, "ask-far h@far fails-once");
    let question = banner_in(&mut home, "h", 0);
    answer_yes(&mut home, "h", question);
    saved_when(&near, "carrier", "the answer listener failed once", |saved| {
        saved["global"]["failed_answer"] == true
    });
    let saved = saved_when(&near, "carrier", "the plugin store", |_| true);
    assert!(saved["global"]["banner"].is_null(), "the failed answer ran again before reconnect");

    cut(holding, &mut near_log, &mut far_log, 1);
    let _holding = link(&near, &far, &mut near_log, 2);
    assert_eq!(answers_heard(&near, 1), ["fails-once:Yes:3:h@far"]);
}

/// A banner with a guard on a pane of the linked machine is posted by that machine's daemon, here
/// in a group the plugin's own daemon keeps. The entry still names the plugin's machine, which is
/// the group's home, so the person's answer reaches the plugin.
#[test]
fn an_answer_to_a_banner_the_linked_machine_posted_reaches_the_plugin_at_the_groups_home() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    join(&mut near_control, &msg_request::Caller::default(), "@human", "g");
    // The far daemon posts in a group it holds a copy of.
    join(&mut far.connect(), &named("c"), "c", "g");
    tell(&mut near_control, "ask-about f1 guarded");
    assert_eq!(heard(&near, 1), ["guarded:line:done:"]);
    let asked = banner_in(&mut near_control, "g", 0);
    answer_yes(&mut near_control, "g", asked);
    assert_eq!(answers_heard(&near, 1), ["guarded:Yes:3:g"]);
}

/// Runs a package's copy of the carrier on `near` in place of the built-in one.
fn replace_the_carrier(near: &mut Control, init: &str) {
    let package = proto::session_request::PushedPlugin {
        source: proto::PluginSourceKind::Package.into(),
        name: "carrier".to_string(),
        repository: "a".to_string(),
        replaces: vec!["carrier".to_string()],
        files: vec![file("plugin.toml", MANIFEST), file("init.lua", init)],
        ..Default::default()
    };
    pushed(near, vec![package], &serde_json::Value::Null);
}

/// Three ways a banner reaches its group: posted here, sent to the group's home, and posted by the
/// machine that runs the pane it is about. Each keeps which plugin of the name raised it.
#[test]
fn an_answer_is_told_to_the_plugin_that_raised_the_banner_and_not_to_one_that_replaced_it() {
    let Linked { near, far, mut near_control, holding: _holding, .. } = linked();
    let (mut far_control, human) = (far.connect(), msg_request::Caller::default());
    join(&mut near_control, &human, "@human", "g");
    join(&mut far_control, &named("c"), "c", "g");
    join(&mut far_control, &named("d"), "d", "h");
    join(&mut far_control, &human, "@human", "h");
    assert_eq!(join(&mut near_control, &named("e"), "e", "h"), "h@far");

    for asked in ["ask-far g here", "ask-far h@far there", "ask-about f1 guarded"] {
        read(&mut near_control, &named("a"));
        tell(&mut near_control, asked);
        let operation = asked.rsplit(' ').next().unwrap();
        written(&near, "done", &format!("{operation} posted"), |done| {
            done.last().is_some_and(|line| *line == format!("{operation}:line:done:"))
        });
    }

    replace_the_carrier(&mut near_control, INIT);
    for nth in [0, 1] {
        let question = banner_in(&mut near_control, "g", nth);
        answer_yes(&mut near_control, "g", question);
    }
    let question = banner_in(&mut far_control, "h", 0);
    answer_yes(&mut far_control, "h", question);
    // Loading again, it asks both machines for its answers.
    replace_the_carrier(&mut near_control, &format!("{INIT}\n"));

    read(&mut near_control, &named("a"));
    tell(&mut near_control, "ask-far h@far its-own");
    let question = banner_in(&mut far_control, "h", 1);
    answer_yes(&mut far_control, "h", question);
    assert_eq!(answers_heard(&near, 1), ["its-own:Yes:3:h@far"]);

    pushed(&mut near_control, Vec::new(), &serde_json::Value::Null);
    let mut heard = answers_heard(&near, 3);
    heard.sort();
    assert_eq!(heard, ["guarded:Yes:3:g", "here:Yes:3:g", "there:Yes:3:h@far"]);
}

/// The text and the matches of a pane on the linked machine are read across the link, and a cut
/// link says so rather than answering from what this machine last saw.
#[test]
fn a_plugin_reads_a_pane_on_the_linked_machine() {
    let Linked { near, far, mut near_control, mut near_log, mut far_log, holding } = linked();
    let shown = far.api().ask(read_pane("f1", None)).pane_text().text.trim().to_string();
    let word = shown.split_whitespace().next().expect("the far pane shows something");

    let reads = |count| written(&near, "text", "a read", |reads| reads.len() == count);
    tell(&mut near_control, "read-text f1 r1");
    assert_eq!(reads(1)[0].trim(), shown);
    tell(&mut near_control, &format!("find-text f1 r2 {}", word.to_ascii_uppercase()));
    let found = reads(2)[1].clone();
    assert!(found.starts_with("rows:") && found != "rows:0", "{found}");

    cut(holding, &mut near_log, &mut far_log, 1);
    tell(&mut near_control, "read-text f1 r3");
    assert_eq!(reads(3)[2], "unreachable");
}

#[test]
fn reading_a_pane_on_a_linked_daemon_that_predates_it_returns_peer_too_old() {
    let Linked { near, far: _far, mut near_control, holding: _holding, .. } =
        linked_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]);
    tell(&mut near_control, "read-text f1 r1");
    tell(&mut near_control, "find-text f1 r2 anything");
    assert_eq!(
        written(&near, "text", "both reads", |reads| reads.len() == 2),
        ["peer_too_old", "peer_too_old"]
    );
}
