//! Real-daemon tests for four verb edge cases previously covered only in `muster-verbs`:
//! `forget` with an old try in flight, a record forgotten with a copy on the way, a call a day
//! after an unanswered try, and a cancel of a begun try.

use std::sync::Arc;

use muster_harness::{Relay, VerbFrame, VerbPump};

use crate::linked::{cut, link_at, msg, named};
use crate::plugins::saved_when;
use crate::support::*;
use crate::verbs::{cancel, operation_standing, read_operation};
use proto::msg_request::{self, Request as Asked};

const MANIFEST: &str = "name = \"carrier\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";

const INIT: &str = r#"
muster.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  local verb, pane, op = words[1], muster.pane(words[2] or ""), words[3]
  if verb == "forget" then
    muster.forget(words[2])
    return
  end
  if not pane then return end
  if verb == "see" then
    muster.store:set("seen", pane.pane)
  elseif verb == "plain" then
    pane:compact{ operation = op }
  elseif verb == "patient" then
    pane:compact{ operation = op, give_up_after = "8s", retry_after = "0s" }
  elseif verb == "cancel" then
    pane:cancel(op)
  end
end)
muster.on("intent.ended", function(ev)
  local done = muster.store:get("done") or {}
  done[#done + 1] = ev.operation .. ":" .. ev.step .. ":" .. ev.outcome
    .. ":" .. (ev.reason or "") .. (ev.already and ":already" or "")
  muster.store:set("done", done)
end)
"#;

struct Linked {
    near: Daemon,
    far: Daemon,
    near_control: Control,
    near_log: Control,
    far_log: Control,
    holding: Control,
    relay: Relay,
}

fn setup(pump: &Arc<VerbPump>, near_env: &[(&str, &str)], far_env: &[(&str, &str)]) -> Linked {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let near = Daemon::start_detecting_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_muster-daemon"),
        &[("carrier", files)],
        near_env,
    );
    let far = Daemon::start_detecting_with(far_env);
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
    let relay = Relay::start(far.root(), far.socket_path(), Arc::new(Arc::clone(pump)));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);

    let mut api = near.api();
    until_some("the near daemon to read f1 from the far one", || {
        (api.ask(read_pane("f1", None)).outcome() == api::Outcome::Done).then_some(())
    });
    Linked { near, far, near_control, near_log, far_log, holding, relay }
}

fn tell(control: &mut Control, body: &str) {
    let post =
        Asked::Post(msg_request::Post { body: body.to_string(), ..msg_request::Post::default() });
    expect(control, msg(&named("a"), post), proto::Outcome::Done);
}

fn heard(near: &Daemon, count: usize) -> Vec<String> {
    let saved = saved_when(near, "carrier", &format!("{count} intent endings"), |saved| {
        saved["global"]["done"].as_array().is_some_and(|list| list.len() >= count)
    });
    serde_json::from_value(saved["global"]["done"].clone()).unwrap_or_default()
}

fn far_pending(far: &Daemon) -> Vec<i32> {
    let f1 = snapshot(&mut far.connect()).panes.into_iter().find(|pane| pane.pane == "f1");
    f1.map_or_else(Vec::new, |pane| pane.pending)
}

fn compactions_typed(far: &Daemon) -> usize {
    std::fs::read_to_string(far.root().join("home/fake-agent-heard"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("/compact"))
        .count()
}

fn ensure_far_agent_idle(far: &Daemon) {
    until_some("f1 to finish restoring on far", || {
        snapshot(&mut far.connect()).panes.iter().any(|pane| pane.pane == "f1").then_some(())
    });
    far.run_agent("f1");
    far.set_agent_state("f1", proto::AgentState::Idle);
}

/// `forget` frees the operation name at once so a new call begins a fresh use while the old use
/// keeps its binding until its try ends (cancelled), and only the new use acts.
#[test]
fn forget_with_an_old_try_in_flight() {
    let pump = VerbPump::new();
    let Linked { near, far, mut near_control, holding: _h, relay: _r, .. } = setup(&pump, &[], &[]);

    // A second idle pane on far lets the reused operation name run to completion while the old
    // try on f1 is still in flight.
    let mut far_control = far.connect();
    make(&mut far_control, create("f2", in_new_tab("t2")));
    far.run_agent("f2");
    far.set_agent_state("f2", proto::AgentState::Idle);
    let mut api = near.api();
    until_some("the near daemon to read f2 from the far one", || {
        (api.ask(read_pane("f2", None)).outcome() == api::Outcome::Done).then_some(())
    });

    tell(&mut near_control, "plain f1 nudge");
    until_some("the far daemon to queue the first try", || {
        (far_pending(&far) == [i32::from(proto::PanePending::Compaction)]).then_some(())
    });
    assert_eq!(pump.seen(VerbFrame::Try), 1);

    // Hold Cancel so the old try stays in flight while the plugin forgets and reuses the name.
    pump.hold(VerbFrame::Cancel);
    tell(&mut near_control, "forget nudge");
    until_some("the old use's cancel to reach the link", || {
        (pump.held(VerbFrame::Cancel) == 1).then_some(())
    });

    // Reusing the same operation name begins a second, independent use on f2 and completes.
    tell(&mut near_control, "plain f2 nudge");
    assert_eq!(heard(&near, 1), ["nudge:line:done:"]);

    // Releasing the held cancel ends the old use on f1 cancelled; f1 never compacted.
    pump.release(VerbFrame::Cancel);
    assert_eq!(heard(&near, 2), ["nudge:line:done:", "nudge:line:cancelled:"]);
    assert_eq!(compactions_typed(&far), 1, "only the new use acted");
}

/// A copy of a try that arrives after the acting daemon has forgotten its record (past 48 hours)
/// is rejected as late and does not act again.
#[test]
fn a_record_forgotten_with_a_copy_on_the_way_does_not_act_again() {
    let pump = VerbPump::new();
    let Linked { near, mut far, mut near_control, mut near_log, mut far_log, holding, relay } =
        setup(&pump, &[], &[]);

    far.set_agent_state("f1", proto::AgentState::Idle);
    pump.capture(VerbFrame::Try);
    tell(&mut near_control, "plain f1 once");
    assert_eq!(heard(&near, 1), ["once:line:done:"]);
    assert_eq!(compactions_typed(&far), 1);

    // Advance the acting daemon's clock 49 hours so its record expires and is forgotten on start.
    let forty_nine_hours_ms = (49_i64 * 60 * 60 * 1000).to_string();
    cut(holding, &mut near_log, &mut far_log, 1);
    far.kill();
    far.set_environment("MUSTER_DAEMON_CLOCK_OFFSET_MS", Some(&forty_nine_hours_ms));
    far.restart();
    ensure_far_agent_idle(&far);

    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let ended_before = pump.seen(VerbFrame::Ended);
    assert_eq!(pump.replay_to_far(VerbFrame::Try), 1, "the captured try is replayed");
    until_some("the far daemon to answer the late copy", || {
        (pump.seen(VerbFrame::Ended) > ended_before).then_some(())
    });
    // The doorbell types a compaction before it rings the same agent, so by the time f1 is rung a
    // second one would have been typed.
    let post = Asked::Post(msg_request::Post {
        body: "a message".to_string(),
        to: vec!["f1".to_string()],
        ..msg_request::Post::default()
    });
    expect(&mut far.connect(), msg(&named("prober"), post), proto::Outcome::Done);
    until_some("f1 to be rung", || {
        let heard = std::fs::read_to_string(far.root().join("home/fake-agent-heard")).ok()?;
        heard.contains("[muster] ").then_some(())
    });
    assert_eq!(compactions_typed(&far), 1, "the late copy did not act again");
}

/// A call more than a day after an unanswered try retires the old use and begins a new one.
#[test]
fn a_call_a_day_after_an_unanswered_try_begins_a_new_use() {
    let pump = VerbPump::new();
    let Linked { mut near, mut far, mut near_control, mut near_log, mut far_log, holding, relay } =
        setup(&pump, &[], &[]);

    // Lose the first try's ending so far executes and keeps its 48-hour record while near ends
    // `unknown:no_answer`.
    far.set_agent_state("f1", proto::AgentState::Idle);
    pump.lose(VerbFrame::Ended, 1);
    tell(&mut near_control, "patient f1 stale-day");
    until_some("far to execute the first try", || (compactions_typed(&far) == 1).then_some(()));
    assert_eq!(heard(&near, 1), ["stale-day:line:unknown:no_answer"]);

    // Advance both daemons' clocks 25 hours (past near's 24-hour OWED_FOR_MS window, still inside
    // far's 48-hour record retention) and relink.
    let twenty_five_hours_ms = (25_i64 * 60 * 60 * 1000).to_string();
    cut(holding, &mut near_log, &mut far_log, 1);
    drop(near_control);
    near.kill();
    far.kill();
    near.set_environment("MUSTER_DAEMON_CLOCK_OFFSET_MS", Some(&twenty_five_hours_ms));
    far.set_environment("MUSTER_DAEMON_CLOCK_OFFSET_MS", Some(&twenty_five_hours_ms));
    near.restart();
    far.restart();
    ensure_far_agent_idle(&far);

    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    let mut api = near.api();
    until_some("the near daemon to read f1 after relink", || {
        (api.ask(read_pane("f1", None)).outcome() == api::Outcome::Done).then_some(())
    });

    let mut near_control = near.connect();
    until_some("the plugin on near to see f1 after restart", || {
        tell(&mut near_control, "see f1");
        let file = crate::plugins::state_directory(&near).join("carrier.json");
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
        (saved["global"]["seen"].as_str() == Some("f1")).then_some(())
    });
    // Use `retry_after = "0s"` so Lua's 5 s FIRST_RETRY_MS pacing does not suppress the call when
    // both daemons restart within 5 s. A new use compacts again (2 typed, no `:already`); an old
    // use would be answered from far's 48-hour record (1 typed, `:already`).
    tell(&mut near_control, "patient f1 stale-day");
    assert_eq!(heard(&near, 2), ["stale-day:line:unknown:no_answer", "stale-day:line:done:"]);
    assert_eq!(compactions_typed(&far), 2, "a new use acted again instead of reusing far's record");
}

/// A cancel arriving after a step has begun on the acting daemon does not cancel the work; the
/// caller still hears the begun work's real ending (`done`).
#[test]
fn a_cancel_of_a_begun_try_keeps_the_begun_work_ending() {
    let pump = VerbPump::new();
    let far_env = [("MUSTER_DAEMON_VERBS_FAULT", "slow-at:started")];
    let Linked { near, far, holding: _h, relay: _r, .. } = setup(&pump, &[], &far_env);

    far.set_agent_state("f1", proto::AgentState::Idle);

    let mut client = near.api();
    let compact = api::request::Request::Pane(api::PaneRequest {
        request: Some(api::pane_request::Request::Compact(api::CompactAgent {
            pane: "f1".to_string(),
            focus: String::new(),
            then: String::new(),
            guards: Some(api::Guards {
                operation: Some("begun".to_string()),
                expect: None,
                unless: Vec::new(),
                give_up_after_ms: 0,
            }),
        })),
    });
    let _ = client.send(compact);

    // Wait until the far daemon has recorded Standing::Line (api::Standing::Started) and is paused
    // in slow-at:started before sending Cancel.
    until_some("the operation to enter Standing::Started on the far daemon", || {
        let standing = operation_standing(&near.api().ask(read_operation("begun"))).clone();
        (standing.standing() == api::Standing::Started).then_some(())
    });

    let cancelled = near.api().ask(cancel("begun"));
    assert_eq!(cancelled.outcome(), api::Outcome::Done, "{:?}", cancelled.answer);
    until_some("the cancel to cross to the far daemon", || {
        (pump.seen(VerbFrame::Cancel) >= 1).then_some(())
    });

    // Once slow-at:started finishes, the begun compaction completes and ends `done`, not `cancelled`.
    let final_standing = until_some("the begun operation to finish", || {
        let standing = operation_standing(&near.api().ask(read_operation("begun"))).clone();
        (standing.standing() == api::Standing::Done).then_some(standing)
    });
    let ending = final_standing.ending.expect("a finished operation carries its ending");
    assert_eq!(ending.outcome, "done", "begun work must not end cancelled: {ending:?}");
    assert_eq!(compactions_typed(&far), 1);
}
