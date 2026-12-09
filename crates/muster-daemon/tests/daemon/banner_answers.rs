//! Linked-daemon banner answer edge cases staged with [`VerbPump`].

use std::sync::Arc;

use muster_harness::{PATIENCE, Relay, VerbFrame, VerbPump};

use crate::linked::{cut, join, link_at, msg, named};
use crate::plugins::{logged_by, saved_when};
use crate::support::*;
use proto::msg_request::{self, Request as Asked};

const MANIFEST: &str = "name = \"carrier\"\nversion = \"1.0.0\"\napi = \"0.2\"\n";

const INIT: &str = r#"
muster.on("msg.posted", function(ev)
  local words = {}
  for word in ev.entry.post.body:gmatch("%S+") do words[#words + 1] = word end
  local verb = words[1]
  if verb == "ask-far" then
    local pane = words[4] and muster.pane(words[4]) or nil
    ui.banner{ group = words[2], about = pane, operation = words[3], body = "over budget",
      options = { "Yes", "No" }, data = { limit = 3 } }
  elseif verb == "ping" then
    muster.store:set("pong", (muster.store:get("pong") or 0) + 1)
  elseif verb == "burn" then
    for k = 1, 400 do
      muster.after("50ms", function()
        if k == 1 then muster.log.info("burning", {}) end
        local sum = 0
        for i = 1, 100000 do sum = sum + i end
        if k == 400 then
          muster.store:set("burned", sum)
          muster.log.info("burned", {})
        end
      end)
    end
  end
end)
muster.on("banner.answered", function(ev)
  local heard = muster.store:get("banner") or {}
  heard[#heard + 1] = table.concat({ ev.operation, ev.answer or ev.reply, ev.data.limit, ev.group }, ":")
  muster.store:set("banner", heard)
  muster.log.info("answered", { op = ev.operation, count = #heard })
end)
muster.on("intent.ended", function(ev)
  local done = muster.store:get("done") or {}
  done[#done + 1] = ev.operation .. ":" .. ev.outcome .. ":" .. (ev.reason or "")
  muster.store:set("done", done)
end)
"#;

/// How many times `near` has queued the far daemon's banner answers for its plugins.
fn answers_queued(near: &Daemon) -> usize {
    let queued = |record: &serde_json::Value| {
        record["event"] == "plugin.banner_answers_queued" && record["machine"] == "far"
    };
    logged_by(near, None).iter().filter(|record| queued(record)).count()
}

fn until_more_answers_queued(near: &Daemon, before: usize) {
    until("the far daemon's banner answers to be queued", || answers_queued(near) > before, ());
}

struct Linked {
    near: Daemon,
    far: Daemon,
    near_control: Control,
    far_control: Control,
    near_log: Control,
    far_log: Control,
    holding: Control,
    relay: Relay,
}

fn setup(pump: &Arc<VerbPump>) -> Linked {
    let files: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let near = Daemon::start_detecting_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_muster-daemon"),
        &[("carrier", files)],
        &[],
    );
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("f1", in_new_tab("t1")));
    far.run_agent("f1");
    far.set_agent_state("f1", proto::AgentState::Working);
    for name in ["a", "b"] {
        let joined = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
        });
        expect(&mut near_control, msg(&named(name), joined), proto::Outcome::Done);
    }
    let (mut near_log, far_log) = (following(&near), following(&far));
    let relay = Relay::start(far.root(), far.socket_path(), Arc::new(Arc::clone(pump)));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);

    let mut api = near.api();
    until_some("the near daemon to read f1 from the far one", || {
        (api.ask(read_pane("f1", None)).outcome() == api::Outcome::Done).then_some(())
    });
    join(&mut far_control, &named("c"), "c", "h");
    join(&mut far_control, &msg_request::Caller::default(), "@human", "h");
    assert_eq!(join(&mut near_control, &named("b"), "b", "h"), "h@far");
    Linked { near, far, near_control, far_control, near_log, far_log, holding, relay }
}

fn tell(control: &mut Control, body: &str) {
    let post =
        Asked::Post(msg_request::Post { body: body.to_string(), ..msg_request::Post::default() });
    expect(control, msg(&named("a"), post), proto::Outcome::Done);
}

fn banner_in(home: &mut Control, group: &str, nth: usize) -> u64 {
    use proto::msg_answer::entry::What;
    until_some("the banner to be posted in its group", || {
        let entries = crate::claude_code_wake_socket::entries_of(home, group);
        let mut banners = entries.into_iter().filter(|entry| {
            matches!(&entry.what, Some(What::Post(post))
                if post.author == "@muster" && !post.options.is_empty())
        });
        banners.nth(nth).map(|entry| entry.number)
    })
}

fn answer_yes(home: &mut Control, group: &str, question: u64) {
    let answer = Asked::Post(msg_request::Post {
        group: Some(group.to_string()),
        body: "Answer: Yes".to_string(),
        answering: Some(msg_request::Answering { question, answer: "Yes".to_string() }),
        ..Default::default()
    });
    expect(home, msg(&msg_request::Caller::default(), answer), proto::Outcome::Done);
}

fn stored_list(near: &Daemon, key: &str, count: usize) -> Vec<String> {
    let saved = saved_when(near, "carrier", &format!("{count} entries in {key}"), |saved| {
        let now: Vec<String> =
            serde_json::from_value(saved["global"][key].clone()).unwrap_or_default();
        now.len() >= count
    });
    serde_json::from_value(saved["global"][key].clone()).unwrap_or_default()
}

/// An answer about a closed pane on a linked machine that can still reopen is kept, not dropped.
#[test]
fn an_answer_about_a_closed_reopenable_linked_pane_is_kept() {
    let pump = VerbPump::new();
    let Linked {
        near, far: _far, mut near_control, mut far_control, holding: _h, relay: _r, ..
    } = setup(&pump);

    tell(&mut near_control, "ask-far h@far closed-linked f1");
    assert_eq!(stored_list(&near, "done", 1), ["closed-linked:done:"]);
    let asked = banner_in(&mut far_control, "h", 0);

    pump.hold(VerbFrame::BannerAnswered);
    expect(&mut far_control, close_request("f1"), proto::Outcome::Done);
    let mut api = near.api();
    until_some("near daemon to learn f1 closed", || {
        (api.ask(read_pane("f1", None)).outcome() != api::Outcome::Done).then_some(())
    });

    answer_yes(&mut far_control, "h", asked);
    until_some("BannerAnswered held in relay", || {
        (pump.held(VerbFrame::BannerAnswered) == 1).then_some(())
    });
    pump.release(VerbFrame::BannerAnswered);

    assert_eq!(stored_list(&near, "banner", 1), ["closed-linked:Yes:3:h@far"]);
}

/// An agent's answer in the person's name is refused by the daemon that keeps the conversation, so
/// the plugin on the other machine hears the person's alone.
#[test]
fn a_plugin_hears_the_persons_answer_and_not_an_agents_in_their_name() {
    let pump = VerbPump::new();
    let Linked {
        near, far: _far, mut near_control, mut far_control, holding: _h, relay: _r, ..
    } = setup(&pump);
    tell(&mut near_control, "ask-far h@far whose-answer");
    assert_eq!(stored_list(&near, "done", 1), ["whose-answer:done:"]);
    let question = banner_in(&mut far_control, "h", 0);

    let agent = msg_request::Caller {
        pane: Some("f1".to_string()),
        as_name: Some("@human".to_string()),
        ..Default::default()
    };
    let answer = Asked::Post(msg_request::Post {
        group: Some("h".to_string()),
        body: "Answer: No".to_string(),
        answering: Some(msg_request::Answering { question, answer: "No".to_string() }),
        ..Default::default()
    });
    let refused = expect(&mut far_control, msg(&agent, answer), proto::Outcome::Refused);
    let reason = &refused.answer.reason;
    assert!(reason.contains(&format!("#{question} in h was not asked of f1")), "{reason}");

    answer_yes(&mut far_control, "h", question);
    assert_eq!(stored_list(&near, "banner", 1), ["whose-answer:Yes:3:h@far"]);
}

/// A linked machine's list of banner answers read before an answer was given must not erase that
/// answer's mark when the stale list arrives after the live answer frame.
#[test]
fn a_stale_linked_banner_answers_list_does_not_erase_a_newer_mark() {
    let pump = VerbPump::new();
    let Linked {
        near,
        far,
        mut near_control,
        mut far_control,
        mut near_log,
        mut far_log,
        holding,
        relay,
    } = setup(&pump);

    // Raise the banner first while the carrier thread is free.
    tell(&mut near_control, "ask-far h@far keep-mark");
    assert_eq!(stored_list(&near, "done", 1), ["keep-mark:done:"]);
    let asked = banner_in(&mut far_control, "h", 0);

    // Hold only far -> near BannerAnswers so far's own carrier thread (carrying BannerAnswered)
    // is not blocked waiting on near's reply, while far's empty list for near stays held.
    pump.hold_from_far(VerbFrame::BannerAnswers);
    cut(holding, &mut near_log, &mut far_log, 1);
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    until_some("far's empty BannerAnswers list held in relay", || {
        (pump.held(VerbFrame::BannerAnswers) >= 1).then_some(())
    });

    // Live BannerAnswered passes through while the older empty list is still held.
    // Wait on the log line (not the debounced store file) so release runs before peer::POSTING times out.
    answer_yes(&mut far_control, "h", asked);
    near_log.logged_until(r#""event":"plugin.carrier.answered""#, PATIENCE);

    // Releasing the stale empty list must not erase the mark for keep-mark.
    let queued = answers_queued(&near);
    pump.release(VerbFrame::BannerAnswers);
    let seen_before = pump.seen(VerbFrame::BannerAnswers);
    until_more_answers_queued(&near, queued);

    let queued = answers_queued(&near);
    // Re-linking triggers a fresh BannerAnswers exchange (both ends); wait for both replies.
    cut(holding, &mut near_log, &mut far_log, 2);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 3);
    until_some("second BannerAnswers list after reconnect", || {
        (pump.seen(VerbFrame::BannerAnswers) >= seen_before + 2).then_some(())
    });
    // Once the list is queued, a message queued behind it shows when the worker is past it.
    until_more_answers_queued(&near, queued);
    tell(&mut near_control, "ping");
    let saved = saved_when(&near, "carrier", "pong after fresh list", |saved| {
        saved["global"]["pong"].as_u64().unwrap_or(0) >= 1
    });
    let _ = far;
    let heard: Vec<String> =
        serde_json::from_value(saved["global"]["banner"].clone()).unwrap_or_default();
    assert_eq!(heard, ["keep-mark:Yes:3:h@far"]);
}

/// A carried banner answer arriving for a plugin that was just turned off for the pane must not
/// run its listener.
#[test]
fn a_carried_answer_for_a_plugin_turned_off_for_the_pane_does_not_run() {
    let pump = VerbPump::new();
    let Linked {
        near,
        far: _far,
        mut near_control,
        mut far_control,
        mut near_log,
        holding: _h,
        relay: _r,
        ..
    } = setup(&pump);
    make(&mut near_control, create("p1", in_new_tab("t-near")));

    tell(&mut near_control, "ask-far h@far disabled-pane p1");
    assert_eq!(stored_list(&near, "done", 1), ["disabled-pane:done:"]);
    let asked = banner_in(&mut far_control, "h", 0);

    pump.hold(VerbFrame::BannerAnswered);
    answer_yes(&mut far_control, "h", asked);
    until_some("BannerAnswered held in relay", || {
        (pump.held(VerbFrame::BannerAnswered) == 1).then_some(())
    });

    // Keep the plugins worker thread busy so ToWorker::BannerAnswers lands ahead of
    // ToWorker::Wake with settings_stale == true.
    tell(&mut near_control, "burn");
    near_log.logged_until(r#""event":"plugin.carrier.burning""#, PATIENCE);
    let queued = answers_queued(&near);
    pump.release(VerbFrame::BannerAnswered);
    until_more_answers_queued(&near, queued);
    let disable = pane(proto::pane_request::Request::SetPluginSettings(
        proto::pane_request::SetPluginSettings {
            pane: "p1".to_string(),
            plugin: "carrier".to_string(),
            set_json: [("enabled".to_string(), "false".to_string())].into_iter().collect(),
            unset: Vec::new(),
        },
    ));
    expect(&mut near_control, disable, proto::Outcome::Done);

    near_log.logged_until(r#""event":"plugin.carrier.burned""#, PATIENCE);
    // Sync through the worker so BannerAnswers has been processed and flushed to the store.
    tell(&mut near_control, "ping");
    let saved = saved_when(&near, "carrier", "pong after burn", |saved| {
        saved["global"]["pong"].as_u64().unwrap_or(0) >= 1
    });
    let heard: Vec<String> =
        serde_json::from_value(saved["global"]["banner"].clone()).unwrap_or_default();
    assert!(heard.is_empty(), "disabled plugin still ran banner.answered: {heard:?}");
}
