//! How a plugin asks the person with a tracked post and receives the answer
//! (`docs/contracts.md`, section 5.9).

use crate::harness::{SAID, passes};

/// Posts a question about a pane whose `model` fact becomes `ask` and says what it hears back.
/// A `model` of `raise` has its listener fail, and `forget` forgets the post's operation.
const ASKS: &str = "zeno.on('pane.facts', function(ev)
    local pane = zeno.pane(ev.pane)
    if pane.facts.model == 'forget' then return zeno.forget('over:' .. ev.pane) end
    if pane.facts.model ~= 'ask' then return end
    zeno.post{ to = '@human', track_reply = true, operation = 'over:' .. ev.pane, about = pane,
               body = 'Over its limit.', options = { 'Close it', 'Raise the limit' },
               recommended = 'Close it', data = { limit = 3 } }
  end)
  zeno.on('msg.answered', function(ev)
    local pane = zeno.pane(ev.pane)
    if pane.facts.model == 'raise' then error('asked to fail') end
    zeno.emit('test', 'answered', {
      operation = ev.operation, pane = ev.pane, data = ev.data, answer = ev.answer,
      reply = ev.reply, group = ev.group, question = ev.question, entry = ev.entry,
    })
  end)";

fn asks(case: &str) {
    passes(ASKS, &format!("{SAID}\n{case}"));
}

#[test]
fn a_tracked_post_to_the_person_gets_its_answer_with_its_data() {
    asks(
        "t.case('answered', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.expect_intent{ intent = 'post', to = { '@human' }, track_reply = true,
                            pane = otter, operation = op,
                            options = { 'Close it', 'Raise the limit' }, recommended = 'Close it' }
           t.finish(op, 'done')
           t.answer_post(op, { answer = 'Close it' })
           t.eq(said(), { { 'answered', { operation = op, pane = otter.id, data = { limit = 3 },
                                          answer = 'Close it', group = 'banners', question = 1,
                                          entry = 2 } } })
         end)",
    );
}

#[test]
fn a_reply_typed_to_a_tracked_post_comes_back_as_its_reply() {
    asks(
        "t.case('answered in words', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.answer_post(op, { reply = 'Give it an hour.' })
           t.eq(said(), { { 'answered', { operation = op, pane = otter.id, data = { limit = 3 },
                                          reply = 'Give it an hour.', group = 'banners',
                                          question = 1, entry = 2 } } })
         end)",
    );
}

/// The group's home keeps the operation and the data in the post's entry, so they come back
/// when the runtime remembers nothing of the operation.
#[test]
fn an_answer_carries_its_data_after_the_operation_was_forgotten() {
    asks(
        "t.case('forgotten', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.finish(op, 'done')
           t.facts(otter, { model = 'forget' })
           t.facts(otter, { model = 'kept' })
           t.answer_post(op, { answer = 'Raise the limit' })
           t.eq(said()[1][2].data, { limit = 3 })
         end)",
    );
}

#[test]
fn an_answer_is_told_again_after_a_reload_until_its_listener_runs_without_an_error() {
    asks(
        "t.case('told again', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.facts(otter, { model = 'raise' })
           t.answer_post(op, { answer = 'Close it' })
           t.eq(said(), {})
           t.facts(otter, { model = 'kept' })
           t.reload()
           t.eq(#said(), 1)
           t.reload()
           t.handoff()
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn an_answer_waits_while_the_plugin_is_turned_off_for_the_pane() {
    asks(
        "t.case('waits', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'ask' })
           local op = 'over:' .. otter.id
           t.pane_config(otter, { enabled = false })
           t.answer_post(op, { answer = 'Close it' })
           t.eq(said(), {})
           t.pane_config(otter, { enabled = true })
           t.eq(#said(), 1)
           t.pane_config(otter, { enabled = false })
           t.pane_config(otter, { enabled = true })
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn a_tracked_post_recommends_only_what_it_offers() {
    passes(
        "zeno.on('pane.facts', function(ev)
           local recommended = pcall(zeno.post, {
             to = '@human', track_reply = true, body = 'b', options = { 'a' }, recommended = 'c',
           })
           zeno.emit('test', 'raised', { recommended = recommended })
         end)",
        &format!(
            "{SAID}
             t.case('refused', function()
               t.facts(t.pane{{ callsign = 'otter' }}, {{}})
               t.eq(said(), {{ {{ 'raised', {{ recommended = false }} }} }})
               t.expect_no_intent()
             end)"
        ),
    );
}

#[test]
fn the_old_banner_api_is_gone() {
    passes(
        "assert(ui.banner == nil)
         local ok, err = pcall(zeno.on, 'banner.answered', function() end)
         assert(not ok and tostring(err):find('is not a kind of event', 1, true), tostring(err))",
        "t.case('old answer helper', function() t.eq(t.answer_banner, nil) end)",
    );
}

#[test]
fn a_tracked_post_keeps_named_and_unnamed_operations_with_their_answers() {
    passes(
        "zeno.on('pane.facts', function(ev)
           local pane = zeno.pane(ev.pane)
           local operation = pane.facts.model == 'named' and 'budget' or nil
           zeno.post{ to = '@human', about = pane, track_reply = true, operation = operation,
                      group = 'review', body = 'Raise the budget?', options = { 'Yes', 'No' },
                      recommended = 'No', data = { limit = 3 } }
         end)
         zeno.on('msg.answered', function(ev) zeno.emit('test', 'answered', ev) end)",
        &format!(
            "{SAID}
             t.case('tracked posts', function()
               local pane = t.pane{{ callsign = 'otter' }}
               t.facts(pane, {{ model = 'named' }})
               local named = t.expect_intent{{ intent = 'post', to = {{ '@human' }}, pane = pane,
                 group = 'review', track_reply = true, operation = 'budget',
                 options = {{ 'Yes', 'No' }}, recommended = 'No' }}
               t.answer_post(named.operation, {{ answer = 'No' }})
               t.facts(pane, {{ model = 'unnamed' }})
               local first = t.expect_intent{{ intent = 'post', track_reply = true }}
               t.facts(pane, {{ model = 'again' }})
               local second = t.expect_intent{{ intent = 'post', track_reply = true }}
               t.eq(first.operation == second.operation, false)
               t.answer_post(second.operation, {{ reply = 'Tomorrow' }})
               local events = said()
               t.eq(#events, 2)
               local picked, typed = events[1][2], events[2][2]
               t.eq(picked, {{ kind = 'msg.answered', at_ms = picked.at_ms, group = 'review',
                 question = 1, entry = 2, operation = 'budget', data = {{ limit = 3 }},
                 pane = pane.id, answer = 'No' }})
               t.eq(typed, {{ kind = 'msg.answered', at_ms = typed.at_ms, group = 'review',
                 question = 3, entry = 4, operation = second.operation, data = {{ limit = 3 }},
                 pane = pane.id, reply = 'Tomorrow' }})
             end)"
        ),
    );
}

#[test]
fn tracking_requires_the_person_as_the_sole_recipient_and_defaults_off() {
    passes(
        "zeno.on('pane.facts', function(ev)
           for _, opts in ipairs({
             { group = 'review' },
             { to = ev.pane },
             { to = { '@human', ev.pane } },
           }) do
             opts.track_reply, opts.body = true, 'Should fail'
             local ok, err = pcall(zeno.post, opts)
             if not ok and tostring(err):find('track_reply', 1, true) then
               zeno.emit('test', 'refused', true)
             end
           end
           zeno.post{ to = '@human', operation = 'untracked', body = 'No tracking',
                      options = { 'Yes' } }
         end)",
        &format!(
            "{SAID}
             t.case('refused and plain', function()
               t.facts(t.pane{{ callsign = 'otter' }}, {{ model = 'ask' }})
               t.eq(#said(), 3)
               local plain = t.expect_intent{{ intent = 'post', operation = 'untracked' }}
               t.eq(plain.track_reply, nil)
               local ok = pcall(t.answer_post, plain.operation, {{ answer = 'Yes' }})
               t.eq(ok, false)
               t.expect_no_intent()
             end)"
        ),
    );
}

mod delivery {
    //! When an answer is told, marked and dropped, which the Lua test library cannot stage: a
    //! handler stopped by its breaker, a feed that lost an answer, a plugin turned off.

    use serde_json::json;
    use zeno_lua::host::{BannerAnswer, Json, Kind, PluginId};

    use crate::bench::{Bench, local, plugin};

    const HEARS: &str = "zeno.on('msg.answered', function(ev) print('heard ' .. ev.entry) end)";

    fn heard(bench: &Bench) -> Vec<String> {
        bench.printed().into_iter().filter(|line| line.starts_with("heard")).collect()
    }

    #[test]
    fn both_listeners_must_succeed_before_an_answer_is_marked() {
        let first = "zeno.on('msg.answered', function(ev) print('heard first ' .. ev.entry) end)";
        let second = "zeno.on('msg.answered', function(ev)
            if zeno.pane(ev.pane).facts.model == 'fail' then error('asked to fail') end
            print('heard second ' .. ev.entry)
          end)";
        let mut bench = Bench::running(&format!("{first}\n{second}"));
        let otter = bench.pane("otter");
        let id = local("subject");
        bench.facts(&otter, json!({ "model": "fail" }));
        bench.answer(&id, &otter, 2);
        assert_eq!(heard(&bench), ["heard first 2"]);

        bench.facts(&otter, json!({ "model": "mended" }));
        bench.runtime.reload(&id.name);
        bench.runtime.flush();
        assert_eq!(heard(&bench), ["heard first 2", "heard first 2", "heard second 2"]);
        bench.crash();
        bench.load(&[plugin("subject", first)]);
        assert!(heard(&bench).is_empty());
    }

    #[test]
    fn preexisting_delivery_marks_still_prevent_replay() {
        let mut bench = Bench::new();
        let otter = bench.pane("otter");
        let id = local("subject");
        bench.keep_answer(&id, &otter, 2);
        bench.keep_answer(&id, &otter, 4);
        bench.store.write_file(
            &id,
            br#"{"version":1,"plugin":"subject","source":"local","banner_answers":[["banners",2]]}"#
                .to_vec(),
        );
        bench.load(&[plugin("subject", HEARS)]);
        assert_eq!(heard(&bench), ["heard 4"]);
    }

    #[test]
    fn an_answer_waits_for_its_absent_plugin_to_register_a_listener() {
        let mut bench = Bench::new();
        let otter = bench.pane("otter");
        let subject = local("subject");
        bench.answer(&subject, &otter, 2);
        bench.load(&[plugin("subject", "zeno.on('resync', function() end)")]);
        assert!(heard(&bench).is_empty());
        bench.load(&[plugin("subject", HEARS)]);
        assert_eq!(heard(&bench), ["heard 2"]);
    }

    #[test]
    fn pending_answers_are_dropped_when_the_pane_or_the_homes_record_is_gone() {
        let mut bench = Bench::new();
        let closed = bench.pane("closed");
        let forgotten = bench.pane("forgotten");
        let subject = local("subject");
        bench.keep_answer(&subject, &closed, 2);
        bench.keep_answer(&subject, &forgotten, 4);
        bench.keep_answer(&subject, &closed, 6);
        bench.close(&closed);
        bench.close(&forgotten);
        bench.forget(&forgotten);
        bench.host.recorded().banner_answers.retain(|(_, answer)| answer.entry != 6);
        bench.load(&[plugin("subject", HEARS)]);
        assert_eq!(heard(&bench), ["heard 2"]);
    }

    /// The first listener's breaker opens after five failures. An answer that comes while it is
    /// open has not reached every listener, so it is told again once a reload closes the breaker.
    #[test]
    fn an_answer_a_stopped_listener_missed_is_told_again_after_a_reload() {
        let mut bench = Bench::running(
            "zeno.on('msg.answered', function(ev)
               if zeno.pane(ev.pane).facts.model == 'fail' then error('asked to fail') end
               print('first ' .. ev.entry)
             end)
             zeno.on('msg.answered', function(ev) print('second ' .. ev.entry) end)",
        );
        let otter = bench.pane("otter");
        bench.facts(&otter, json!({ "model": "fail" }));
        for entry in [2, 4, 6, 8, 10] {
            bench.answer(&local("subject"), &otter, entry);
        }
        bench.facts(&otter, json!({ "model": "mended" }));
        bench.answer(&local("subject"), &otter, 12);
        assert!(bench.printed().contains(&"second 12".to_string()));
        assert!(!bench.printed().contains(&"first 12".to_string()), "its breaker is open");

        // Asked for again before a load, it is not told again to the listener that heard it.
        bench.tell(Kind::Resync);
        bench.tell(Kind::Resync);
        let second = |bench: &Bench| {
            bench.printed().iter().filter(|line| line.as_str() == "second 12").count()
        };
        assert_eq!(second(&bench), 1, "{:?}", bench.printed());

        bench.runtime.reload(&PluginId::new("subject").unwrap());
        assert!(bench.printed().contains(&"first 12".to_string()), "{:?}", bench.printed());
    }

    /// A stopped listener that never asked for an answer does not hold that answer back.
    #[test]
    fn a_stopped_listener_holds_back_only_the_answers_it_asked_for() {
        let mut bench = Bench::running(
            "zeno.on('msg.answered', { pane = 'otter' }, function() error('asked to fail') end)
             zeno.on('msg.answered', { pane = 'heron' }, function(ev) print('heard ' .. ev.entry) end)",
        );
        let otter = bench.pane("otter");
        let heron = bench.pane("heron");
        for entry in [2, 4, 6, 8, 10] {
            bench.answer(&local("subject"), &otter, entry);
        }
        bench.answer(&local("subject"), &heron, 12);
        assert_eq!(heard(&bench), ["heard 12"]);
        bench.runtime.reload(&PluginId::new("subject").unwrap());
        assert_eq!(heard(&bench), ["heard 12"], "the answer was told again");
    }

    #[test]
    fn an_answer_about_a_closed_pane_is_told_and_one_about_a_forgotten_pane_is_dropped() {
        let mut bench = Bench::running(HEARS);
        let otter = bench.pane("otter");
        bench.close(&otter);
        bench.answer(&local("subject"), &otter, 2);
        assert_eq!(heard(&bench), ["heard 2"], "a closed pane can still reopen");

        bench.forget(&otter);
        bench.answer(&local("subject"), &otter, 4);
        assert_eq!(heard(&bench), ["heard 2"], "nothing is told about a forgotten pane");
    }

    /// A feed that overflowed drops what it held and says `resync`, so an answer may have been
    /// among what it dropped.
    #[test]
    fn an_answer_the_feed_dropped_is_told_once_after_a_resync() {
        let mut bench = Bench::running(HEARS);
        let otter = bench.pane("otter");
        bench.keep_answer(&local("subject"), &otter, 2);
        assert!(heard(&bench).is_empty());

        bench.tell(Kind::Resync);
        assert_eq!(heard(&bench), ["heard 2"]);
        bench.tell(Kind::Resync);
        assert_eq!(heard(&bench), ["heard 2"], "told once");
    }

    #[test]
    fn an_answer_given_while_the_plugin_was_disabled_is_told_when_it_is_enabled() {
        let mut bench = Bench::running(HEARS);
        let otter = bench.pane("otter");
        let subject = PluginId::new("subject").unwrap();
        bench.runtime.disable(&subject);
        bench.answer(&local("subject"), &otter, 2);
        assert!(heard(&bench).is_empty());

        bench.runtime.enable(&subject);
        assert_eq!(heard(&bench), ["heard 2"]);
    }

    /// Answers from groups a linked machine keeps are marked by group, whose name carries the
    /// machine. The complete list from one machine drops the marks of answers that machine no
    /// longer holds, and no list from one machine touches another's marks or this machine's.
    #[test]
    fn marks_of_answers_from_a_linked_machine_are_dropped_only_by_that_machines_list() {
        let mut bench = Bench::running(HEARS);
        let id = local("subject");
        let from = |group: &str, entry: u64| {
            let answer = BannerAnswer {
                operation: "asked".to_string(),
                pane: None,
                data: Json::Null,
                group: group.to_string(),
                question: entry - 1,
                entry,
                answer: Some("Yes".to_string()),
                reply: None,
            };
            vec![(id.clone(), answer)]
        };
        bench.runtime.banner_answers_from(Some("far"), &from("g@far", 2), false);
        bench.runtime.banner_answers_from(Some("box"), &from("g@box", 4), false);
        assert_eq!(heard(&bench), ["heard 2", "heard 4"]);

        // This machine's own list, at a reload, and the other machine's, leave far's mark.
        bench.runtime.reload(&id.name);
        bench.runtime.banner_answers_from(Some("box"), &from("g@box", 4), true);
        bench.runtime.banner_answers_from(Some("far"), &from("g@far", 2), true);
        assert_eq!(heard(&bench), ["heard 2", "heard 4"], "an answer was told again");

        // Far's own list without the answer drops its mark, so that answer alone is told again.
        bench.runtime.banner_answers_from(Some("far"), &Vec::new(), true);
        bench.runtime.banner_answers_from(Some("far"), &from("g@far", 2), false);
        bench.runtime.banner_answers_from(Some("box"), &from("g@box", 4), false);
        assert_eq!(heard(&bench), ["heard 2", "heard 4", "heard 2"]);
    }
}
