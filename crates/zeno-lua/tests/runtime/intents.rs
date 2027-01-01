use std::collections::BTreeMap;
use zeno_lua::testing::{FixtureGroup as Group, FixturePane as Pane, Member};

use serde_json::json;
use zeno_lua::host::{Delivery, Guards, Holding, Intent, Kind, TurnBy};
use zeno_lua::runtime::Health;
use zeno_lua::testing::RecordingHost;
use zeno_verbs::{Ending, Episode, EpisodeWant, Expect, GuardWord, Reason, Scalar, Unless, Want};

use crate::bench::Bench;

fn asked(bench: &Bench) -> Vec<Intent> {
    bench.host.recorded().submissions.iter().map(|submission| submission.intent.clone()).collect()
}

fn errors(bench: &Bench) -> Vec<BTreeMap<String, String>> {
    bench.logged("plugin.handler.error")
}

#[test]
fn intent_status_counts_calls_repeats_and_fresh_refusals() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev)
           local pane = zeno.pane(ev.pane)
           local first = pane:close{operation = 'operate'}
           local repeated = pane:close{operation = 'operate'}
           assert(first.submission == repeated.submission)
           local refused = pane:clear{operation = 'operate'}
           assert(refused.outcome == 'refused')
         end)",
    );
    bench.pane("otter");
    let status = bench.status("subject");
    assert_eq!(status.intents_called, 3);
    assert_eq!(status.intents_refused, 1);
    assert_eq!(status.errors_total, 0, "{:?}", status.recent_errors);
    assert_eq!(asked(&bench).len(), 1);
}

#[test]
#[expect(clippy::too_many_lines, reason = "one intent after another, each compared whole")]
fn each_call_that_acts_reaches_the_host_as_its_intent() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev) \
           local pane = zeno.pane(ev.pane) \
           pane:compact{ focus = 'the plan', then_prompt = 'carry on', \
                         expect = { session = 's1', context_generation = 4 }, unless = { 'pending' } } \
           pane:clear{ expect = { session = false } } \
           pane:type_line('wake up', { turn_by = 'chore', give_up_after = '2m', operation = 'wake' }) \
           pane:cancel('wake') \
           pane:close{ with_parent = true, expect = { rest = { since_ms = 5 }, orphan = false }, \
                       unless = { 'holding' } } \
           pane:close{ expect = { session = 's1' } } \
           zeno.post{ to = 'parent', between = { pane, 'parent' }, about = pane, body = 'stuck', \
                        expect = { state = 'idle', turn = 3 } } \
           zeno.post{ to = pane, body = 'hello', delivery = 'when_idle' } \
           zeno.post{ group = 'g1', to = { 'otter', 'heron' }, body = 'all', \
                        options = { 'yes', 'no' }, unless = { 'out_of_reach' } } \
           zeno.post{ to = '@human', track_reply = true, body = 'look', about = pane, \
                      options = { 'ok' }, recommended = 'ok', no_reply = true, \
                      operation = 'look', data = { limit = 3 }, \
                      give_up_at_ms = zeno.now_ms() + 5000 } \
           zeno.ring{ member = 'otter', group = 'g1', expect = { holding = { \
             group = 'g1', member = 'otter', first = 12, revision = '7:1:3' } } } \
         end)",
    );
    bench.pane("otter");
    let pane = || "id-otter".to_string();
    let any = Guards::default;
    let expecting = |expect: Expect| Guards { expect, ..any() };
    let episodes = |wanted: Vec<(Episode, EpisodeWant)>| Expect {
        episodes: wanted.into_iter().collect(),
        ..Expect::default()
    };
    assert_eq!(
        asked(&bench),
        [
            Intent::Compact {
                pane: pane(),
                focus: Some("the plan".into()),
                then: Some("carry on".into()),
                guards: Guards {
                    expect: Expect {
                        session: Some(Want::Is("s1".into())),
                        context_generation: Some(Want::Is(4)),
                        ..Expect::default()
                    },
                    unless: vec![Unless::Pending],
                    give_up_after_ms: None,
                },
            },
            Intent::Clear {
                pane: pane(),
                then: None,
                guards: expecting(Expect { session: Some(Want::Absent), ..Expect::default() }),
            },
            Intent::Type {
                pane: pane(),
                text: "wake up".into(),
                turn_by: TurnBy::Chore,
                guards: Guards { give_up_after_ms: Some(120_000), ..any() },
            },
            Intent::Close {
                pane: pane(),
                with_parent: true,
                after_turn: false,
                by_own: None,
                guards: Guards {
                    expect: episodes(vec![
                        (
                            Episode::Rest,
                            EpisodeWant::Fields(BTreeMap::from([(
                                "since_ms".to_string(),
                                Scalar::Int(5),
                            )])),
                        ),
                        (Episode::Orphan, EpisodeWant::Absent),
                    ]),
                    unless: vec![Unless::Holding],
                    give_up_after_ms: None,
                },
            },
            Intent::Close {
                pane: pane(),
                with_parent: false,
                after_turn: false,
                by_own: None,
                guards: expecting(Expect {
                    session: Some(Want::Is("s1".into())),
                    ..Expect::default()
                }),
            },
            Intent::Post {
                about: Some(pane()),
                to: vec!["parent".into()],
                group: None,
                between: vec![pane(), "parent".into()],
                body: "stuck".into(),
                delivery: None,
                options: vec![],
                recommended: None,
                no_reply: false,
                raised: None,
                program: None,
                guards: expecting(Expect {
                    state: Some(Want::Is("idle".into())),
                    ..episodes(vec![(Episode::Turn, EpisodeWant::Number(3))])
                }),
            },
            Intent::Post {
                about: Some(pane()),
                to: vec![pane()],
                group: None,
                between: vec![],
                body: "hello".into(),
                delivery: Some(Delivery::WhenIdle),
                options: vec![],
                recommended: None,
                no_reply: false,
                raised: None,
                program: None,
                guards: any(),
            },
            Intent::Post {
                about: None,
                to: vec!["otter".into(), "heron".into()],
                group: Some("g1".into()),
                between: vec![],
                body: "all".into(),
                delivery: None,
                options: vec!["yes".into(), "no".into()],
                recommended: None,
                no_reply: false,
                raised: None,
                program: None,
                guards: Guards { unless: vec![Unless::OutOfReach], ..any() },
            },
            Intent::Post {
                about: Some(pane()),
                to: vec![zeno_lua::host::PERSON.into()],
                group: None,
                between: vec![],
                body: "look".into(),
                delivery: None,
                options: vec!["ok".into()],
                recommended: Some("ok".into()),
                no_reply: true,
                raised: Some(zeno_lua::host::Raise {
                    source: "local".into(),
                    operation: "look".into(),
                    data: serde_json::json!({ "limit": 3 }),
                }),
                program: None,
                guards: Guards { give_up_after_ms: Some(5000), ..any() },
            },
            Intent::Ring {
                member: "otter".into(),
                group: "g1".into(),
                guards: expecting(Expect {
                    holding: Some(Want::Is(zeno_verbs::Holding {
                        group: "g1".into(),
                        member: "otter".into(),
                        first: 12,
                        revision: 3,
                        epoch: 1,
                        member_instance: 7,
                        stale: false,
                    })),
                    ..Expect::default()
                }),
            },
        ],
        "{:?}",
        errors(&bench)
    );
    assert_eq!(bench.logged("plugin.intent").len(), 10);
    assert_eq!(bench.host.recorded().cancelled, ["wake"], "a cancel is no intent");
}

const REPEATS: &str = "zeno.on('pane.facts', function(ev) \
     local pane = zeno.pane(ev.pane) local facts = pane.facts or {} \
     local intent = pane:compact{ operation = (facts.other or {}).operation or 'threshold' } \
     print(intent.submission, intent.operation, intent.intent, intent.pane, intent.outcome, \
           intent.reason, intent.already) end) \
   zeno.on('intent.ended', function(ev) \
     print('ended', ev.operation, ev.submission, ev.intent, ev.pane, ev.outcome, ev.reason, \
           ev.guard, ev.step, ev.already, ev.session, ev.context_generation, ev.id, ev.op) end)";

#[test]
fn a_call_while_a_try_is_in_flight_returns_the_same_intent_and_submits_nothing() {
    let mut bench = Bench::running(REPEATS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.facts(&otter, json!({}));
    assert_eq!(asked(&bench).len(), 1);
    assert_eq!(
        bench.printed(),
        ["1\tthreshold\tcompact\tid-otter\tnil\tnil\tnil"; 2],
        "{:?}",
        errors(&bench)
    );
}

#[test]
fn an_operations_name_is_the_plugins_whatever_the_pane() {
    let mut bench = Bench::running(REPEATS);
    let (otter, heron) = (bench.pane("otter"), bench.pane("heron"));
    bench.facts(&otter, json!({}));
    bench.facts(&heron, json!({}));
    bench.facts(&heron, json!({ "operation": "threshold:heron" }));
    assert_eq!(asked(&bench).len(), 2, "the name used for another pane began nothing");
    assert_eq!(
        bench.printed(),
        [
            "1\tthreshold\tcompact\tid-otter\tnil\tnil\tnil",
            // Refused at the call: no try began, so there is no submission.
            "nil\tthreshold\tcompact\tid-heron\trefused\toperation_reused\tnil",
            "2\tthreshold:heron\tcompact\tid-heron\tnil\tnil\tnil",
        ],
        "{:?}",
        errors(&bench)
    );
}

#[test]
fn a_try_ends_once_and_what_a_repeat_does_follows_from_how() {
    let mut bench = Bench::running(REPEATS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.finish(1, Ending::guard(GuardWord::Pending));
    // An ending that did nothing lets the repeat begin the next try, once its wait is over.
    bench.advance(std::time::Duration::from_secs(5));
    bench.facts(&otter, json!({}));
    bench.finish(2, Ending::done());
    // The operation acted, so every repeat is answered from what is remembered.
    bench.facts(&otter, json!({}));
    assert_eq!(asked(&bench).len(), 2);
    assert_eq!(
        bench.printed(),
        [
            "1\tthreshold\tcompact\tid-otter\tnil\tnil\tnil",
            "ended\tthreshold\t1\tcompact\tid-otter\trefused\tguard\tpending\tline\tnil\tnil\tnil\tnil\tnil",
            "2\tthreshold\tcompact\tid-otter\tnil\tnil\tnil",
            "ended\tthreshold\t2\tcompact\tid-otter\tdone\tnil\tnil\tline\tnil\tnil\tnil\tnil\tnil",
            "2\tthreshold\tcompact\tid-otter\tdone\tnil\ttrue",
        ],
        "{:?}",
        errors(&bench)
    );
}

#[test]
fn a_compaction_with_a_prompt_after_it_ends_once() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           zeno.pane(ev.pane):compact{ operation = 'c', then_prompt = 'carry on' } end) \
         zeno.on('intent.ended', function(ev) print(ev.outcome, ev.reason, ev.step) end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.finish(1, Ending::unknown(Reason::Interrupted).at(zeno_verbs::Step::Then));
    assert_eq!(bench.printed(), ["unknown\tinterrupted\tthen"], "{:?}", errors(&bench));
}

#[test]
fn a_call_with_no_operation_gets_a_name_no_other_call_has() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) print(zeno.pane(ev.pane):clear().operation) end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.facts(&otter, json!({}));
    // The names of a plugin loaded again must not meet the ones still in flight.
    bench.load(&[crate::bench::plugin(
        "subject",
        "zeno.on('pane.facts', function(ev) print(zeno.pane(ev.pane):clear().operation) end)",
    )]);
    bench.facts(&otter, json!({}));
    let names = bench.printed();
    assert_eq!(names.len(), 3, "{:?}", errors(&bench));
    assert!(names.iter().all(|name| name.starts_with('#') && name.len() == 17), "{names:?}");
    assert!(names[0] != names[1] && names[1] != names[2] && names[0] != names[2], "{names:?}");
    assert_eq!(asked(&bench).len(), 3);
}

/// A guarded post to a member of a group, named as the group names it, is about the member's
/// pane, whatever the pane's callsign: the guard has a subject, and the call is not refused.
#[test]
fn a_guarded_post_to_a_group_member_by_name_is_about_the_members_pane() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           zeno.post{ group = 'g', to = 'builder', expect = { session = 's1' }, body = 'a' } \
           zeno.post{ group = 'g', to = { 'builder' }, unless = { 'pending' }, body = 'b' } end)",
    );
    let otter = bench.pane("otter");
    bench.host.recorded().world.groups.push(Group {
        group: "g".to_string(),
        members: vec![Member { name: "builder".to_string(), pane: Some(otter.id.clone()) }],
        ..Group::default()
    });
    bench.facts(&otter, json!({}));
    let about: Vec<Option<String>> =
        asked(&bench).into_iter().map(|intent| intent.pane().map(str::to_string)).collect();
    assert_eq!(about, [Some(otter.id.clone()), Some(otter.id)], "{:?}", errors(&bench));
}

#[test]
fn pane_expect_builds_the_guard_from_the_panes_record() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           local pane = zeno.pane(ev.pane) \
           pane:close{ with_parent = true, expect = pane:expect('session', 'parent', 'state', 'context_generation', \
             'compacting_itself', 'rest', 'block', 'wait') } \
           local ok, why = pcall(pane.expect, pane, 'colour') \
           print(ok, why) \
         end)",
    );
    let otter = bench.pane_like(Pane {
        callsign: "otter".into(),
        session: Some("s1".into()),
        context_generation: 4,
        rest: Some(zeno_lua::host::Episode { number: 7, since_ms: 77 }),
        wait: Some(zeno_lua::host::Wait {
            number: Some(3),
            reason: "ci".into(),
            since_ms: 50,
            ran_out: true,
            ..Default::default()
        }),
        ..Pane::default()
    });
    bench.facts(&otter, json!({}));
    let fields = |fields: Vec<(&str, Scalar)>| {
        EpisodeWant::Fields(
            fields.into_iter().map(|(name, value)| (name.to_string(), value)).collect(),
        )
    };
    assert_eq!(
        asked(&bench),
        [Intent::Close {
            pane: otter.id,
            with_parent: true,
            after_turn: false,
            by_own: None,
            guards: Guards {
                expect: Expect {
                    session: Some(Want::Is("s1".into())),
                    parent: Some(Want::Absent),
                    state: Some(Want::Is("unknown".into())),
                    compacting_itself: Some(false),
                    context_generation: Some(Want::Is(4)),
                    episodes: BTreeMap::from([
                        (Episode::Rest, fields(vec![("number", Scalar::Int(7))])),
                        (Episode::Block, EpisodeWant::Absent),
                        (
                            Episode::Wait,
                            fields(vec![
                                ("number", Scalar::Int(3)),
                                ("reason", Scalar::Text("ci".into())),
                                ("ran_out", Scalar::Bool(true)),
                            ]),
                        ),
                    ]),
                    ..Expect::default()
                },
                ..Guards::default()
            },
        }],
        "{:?}",
        errors(&bench)
    );
    let printed = bench.printed();
    assert!(printed[0].starts_with("false\t"), "{printed:?}");
    assert!(printed[0].contains("`colour` is not a field of a pane a guard names"), "{printed:?}");
}

#[test]
fn a_holding_a_plugin_read_is_a_guard_as_it_is() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function() \
           local held = zeno.holding()[1] \
           zeno.ring{ member = held.member, group = held.group, expect = { holding = held } } \
           zeno.post{ to = '@human', track_reply = true, body = 'gone', expect = { holding = false } } \
         end)",
    );
    let otter = bench.pane("otter");
    bench.host.recorded().holdings.push(Holding {
        member: "otter".into(),
        group: "g1".into(),
        first: 12,
        stale: true,
        revision: Some(zeno_verbs::HoldingRevision {
            member_instance: 7,
            link_generation: 2,
            change: 3,
        }),
        ..Holding::default()
    });
    bench.facts(&otter, json!({}));
    let guards: Vec<Option<Want<zeno_verbs::Holding>>> =
        asked(&bench).iter().map(|intent| intent.guards().expect.holding.clone()).collect();
    assert_eq!(
        guards,
        [
            Some(Want::Is(zeno_verbs::Holding {
                group: "g1".into(),
                member: "otter".into(),
                first: 12,
                revision: 3,
                epoch: 2,
                member_instance: 7,
                stale: true,
            })),
            Some(Want::Absent),
        ],
        "{:?}",
        errors(&bench)
    );
}

#[test]
fn a_call_that_is_refused_returns_an_intent_and_a_publication_nil_and_its_reason() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev) \
           local pane = zeno.pane(ev.pane) \
           for n = 1, 257 do \
             local intent = pane:compact{ operation = 'op' .. n } \
             if intent.outcome then print(n, intent.submission, intent.outcome, intent.reason) end \
           end \
           for n = 1, 5 do \
             local ok, why = pane:decorate('badge' .. n, { kind = 'badge', text = 'b' .. n }) \
             if not ok then print(n, ok, why) end \
           end \
           print(pane:decorate('long', { kind = 'badge', text = string.rep('x', 25) })) \
           print(zeno.set_record('big', 'k', string.rep('x', 17000))) \
           print(zeno.emit('test', 'big', { text = string.rep('x', 17000) })) \
           print(zeno.retry) \
         end)",
    );
    bench.pane("otter");
    assert_eq!(
        bench.printed(),
        [
            "257\tnil\trefused\tqueue_full",
            "5\tnil\ttoo_many_decorations",
            "nil\tdecoration_too_long",
            "nil\trecord_too_large",
            "nil\tevent_too_large",
            "nil",
        ],
        "{:?}",
        errors(&bench)
    );
}

#[test]
fn a_ninth_tag_and_one_that_is_not_a_line_are_refused() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev) \
           local pane = zeno.pane(ev.pane) \
           for n = 1, 8 do assert(pane:tag('t' .. n)) end \
           assert(pane:tag('t1')) \
           print(pane:tag('t9')) \
           assert(pane:untag('t1')) \
           print(pane:tag('t9')) \
           print(pcall(pane.tag, pane, '')) \
           print(pcall(pane.tag, pane, 'two\\nlines')) \
         end)",
    );
    bench.pane("otter");
    let printed = bench.printed();
    assert_eq!(printed[..2], ["nil\ttoo_many_tags", "true"], "{:?}", errors(&bench));
    for refused in &printed[2..] {
        assert!(refused.contains("pane:tag: a tag is one line of 1 to 64 bytes"), "{refused}");
    }
    assert_eq!(printed.len(), 4);
}

#[test]
fn a_decoration_keeps_the_color_it_names_as_the_shell_stores_one() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev) \
           local pane = zeno.pane(ev.pane) \
           pane:decorate('hex', { kind = 'status', text = 'opus', color = '#D97757' }) \
           pane:decorate('hue', { kind = 'badge', text = 'sol', color = 'green', tone = 'ok' }) \
           pane:decorate('plain', { kind = 'badge', text = 'neon' }) \
         end)",
    );
    bench.pane("otter");
    let colors: BTreeMap<String, (Option<String>, &str)> = bench
        .host
        .recorded()
        .decorations
        .iter()
        .map(|drawn| {
            (drawn.key.clone(), (drawn.decoration.color.clone(), drawn.decoration.tone.as_str()))
        })
        .collect();
    assert_eq!(
        colors,
        BTreeMap::from([
            ("hex".into(), (Some("#d97757".into()), "neutral")),
            ("hue".into(), (Some("green".into()), "ok")),
            ("plain".into(), (None, "neutral")),
        ]),
        "{:?}",
        errors(&bench)
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "a table of calls and the error each raises")]
fn a_wrong_argument_raises_and_counts_against_the_handler() {
    let mut cases = vec![
        (
            "pane:compact{ focus = 5 }",
            "pane:compact: `focus` must be a string, and is 5".to_string(),
        ),
        (
            "pane:compact{ colour = 'red' }",
            "pane:compact: `colour` is not an option it takes".into(),
        ),
        (
            "pane:type_line('x', { turn_by = 'person' })",
            "`turn_by` must be \"message\" or \"chore\"".into(),
        ),
        (
            "pane:type_line('x', { give_up_after = 30 })",
            "a duration is a string with a unit".into(),
        ),
        (
            "pane:compact{ give_up_after = '1m', give_up_at_ms = 5 }",
            "give `give_up_after`, a duration, or `give_up_at_ms`, a time, and not both".into(),
        ),
        ("pane:compact{ operation = '' }", "`operation` is a name, and is empty".into()),
        (
            "zeno.post{ body = 'nobody' }",
            "zeno.post: `to`, `group` or `between` is required".into(),
        ),
        (
            "pane:compact{ expect = 'idle' }",
            "`expect` must be a table of the fields expected".into(),
        ),
        (
            "pane:compact{ expect = { colour = 'red' } }",
            "`expect.colour` is not a field a guard names".into(),
        ),
        (
            "pane:compact{ expect = { session = 5 } }",
            "`expect.session` must be a string, or false for none".into(),
        ),
        (
            "pane:compact{ expect = { rest = 'long' } }",
            "`expect.rest` must be the episode's number".into(),
        ),
        (
            "pane:compact{ unless = { 'busy' } }",
            "`unless` takes pending, out_of_reach and holding".into(),
        ),
        // A guard the verb does not take is a mistake in the call, and is named.
        (
            "pane:compact{ unless = { 'out_of_reach' } }",
            "pane:compact: it takes no `out_of_reach` guard".into(),
        ),
        ("pane:close{ unless = { 'pending' } }", "pane:close: it takes no `pending` guard".into()),
        (
            "zeno.ring{ member = 'a', group = 'g', expect = { session = 's' } }",
            "zeno.ring: it takes no `session` guard".into(),
        ),
        (
            "pane:compact{ expect = { holding = { group = 'g', member = 'a', first = 1, revision = '7:1:1' } } }",
            "pane:compact: it takes no `holding` guard".into(),
        ),
        (
            "zeno.post{ to = '@human', track_reply = true, body = 'b', expect = { holding = { group = 'g' } } }",
            "`expect.holding` has no `member`".into(),
        ),
        (
            "zeno.post{ to = pane, body = 'b', answering = { question = 4, answer = 'Yes' } }",
            "zeno.post: a plugin's post takes no `answering`".into(),
        ),
        (
            "zeno.post{ group = 'g', between = { pane, 'a' }, body = 'b' }",
            "zeno.post: `group` and `between` name two conversations".into(),
        ),
        (
            "zeno.post{ between = { pane }, body = 'b' }",
            "zeno.post: `between` names two participants or more".into(),
        ),
        (
            "zeno.post{ to = '@human', track_reply = true, body = 'b', unless = { 'holding' } }",
            "a guard on a pane needs `about`, or `to` to be one pane".into(),
        ),
        (
            "zeno.post{ to = { 'a', 'b' }, body = 'b', expect = { session = 's' } }",
            "a guard on a pane needs `about`, or `to` to be one pane".into(),
        ),
        ("pane:cancel(5)", "pane:cancel: expected the operation's name".into()),
        ("pane:expect()", "pane:expect: name the fields to expect".into()),
        ("pane:decorate('k', { kind = 'underline', text = 'a' })", "must be badge".into()),
        (
            "pane:decorate('k', { kind = 'badge', text = 'a', progress_percent = 50 })",
            "goes with a status".into(),
        ),
        (
            "pane:decorate('k', { kind = 'badge', text = 'a', color = 'orange' })",
            "`color` must be red, green, yellow, blue, magenta, cyan or #rrggbb, and is \"orange\""
                .into(),
        ),
        (
            "pane:decorate('k', { kind = 'badge', text = 'a', color = 'none' })",
            "`color` must be".into(),
        ),
        (
            "pane:decorate('k', { kind = 'badge', text = 'a', color = '#12345' })",
            "`color` must be".into(),
        ),
        ("zeno.schedule{ key = 'k' }", "give `after`, a duration, or `at_ms`".into()),
        ("zeno.emit('test', 'Not A Name')", "is not an event name".into()),
        ("zeno.set_record('ns', 'k', nil)", "a record needs a value".into()),
    ];
    // Zeno is before version one: an option that is gone is an error, and is not kept working.
    let gone = [
        "op",
        "cancels",
        "expect_session",
        "expect_context",
        "expect_no_session",
        "unless_pending",
        "unless_busy",
        "unless_holding",
        "expect_holding",
        "expect_first",
        "expect_rest_since_ms",
        "expect_lifecycle_revision",
        "delivery_key",
        "key",
        "block",
        "orphaned_at_ms",
        "alone",
    ];
    let calls: Vec<String> = gone
        .iter()
        .map(|option| {
            format!(
                "zeno.post{{ to = '@human', track_reply = true, body = 'b', about = pane, {option} = 1 }}"
            )
        })
        .collect();
    for (option, call) in gone.iter().zip(&calls) {
        cases.push((call.as_str(), format!("zeno.post: `{option}` is not an option it takes")));
    }
    for (wrong, says) in cases {
        let mut bench = Bench::running(&format!(
            "zeno.on('pane.facts', function(ev) local pane = zeno.pane(ev.pane) {wrong} end)"
        ));
        let otter = bench.pane("otter");
        for _ in 0..5 {
            bench.facts(&otter, json!({}));
        }
        let status = bench.status("subject");
        assert_eq!(status.health, Health::Degraded, "{wrong}");
        assert!(
            status.disabled[0].last_error.contains(&says),
            "{wrong}: {}",
            status.disabled[0].last_error
        );
        assert!(asked(&bench).is_empty(), "{wrong}");
    }
}

#[test]
fn a_host_that_refuses_everything_refuses_each_call() {
    let mut bench = Bench::running("");
    bench.host = RecordingHost::refusing();
    let mut runtime = zeno_lua::Runtime::new(
        Box::new(bench.host.clone()),
        bench.clock.clone(),
        Box::new(bench.store.clone()),
        zeno_lua::Limits::default(),
    );
    let log = runtime.capture_log();
    runtime.load(
        &[crate::bench::plugin(
            "subject",
            "zeno.on('resync', function() \
               local intent = zeno.post{ to = 'otter', body = 'hi' } \
               print(intent.submission, intent.outcome) end)",
        )],
        &zeno_lua::host::Settings::default(),
    );
    runtime.deliver(zeno_lua::host::Observation::new(
        Kind::Resync,
        zeno_lua::host::Subject::None,
        0,
    ));
    let printed: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record.event == "plugin.print")
        .map(|record| record.fields["text"].clone())
        .collect();
    assert_eq!(printed, ["nil\trefused"]);
}

#[test]
fn typing_a_line_by_the_methods_old_name_says_the_new_one() {
    let mut bench =
        Bench::running("zeno.on('pane.facts', function(ev) zeno.pane(ev.pane):type('hello') end)");
    let pane = bench.pane("otter");
    bench.facts(&pane, json!({}));
    let failed = format!("{:?}", errors(&bench));
    assert!(failed.contains("the method that types a line is `pane:type_line`"), "{failed}");
}

#[test]
fn a_pane_says_its_type_and_what_it_holds_and_reading_its_kind_is_an_error() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           local pane = zeno.pane(ev.pane) \
           print(pane.type, pane.type_source, pane.content, pane.body) \
           print(select(2, pcall(function() return pane.kind end))) \
           print(select(2, pcall(zeno.panes, { kind = 'terminal' }))) \
         end)",
    );
    let canvas = bench.pane_like(Pane {
        callsign: "sage".into(),
        body_fields: [("canvas".into(), json!({ "kind": "html" }))].into_iter().collect(),
        ..Pane::default()
    });
    bench.facts(&canvas, json!({}));
    let printed = bench.printed();
    assert_eq!(printed[0], "canvas\tbuiltin\tweb\tcanvas");
    for said in &printed[1..] {
        assert!(said.contains("`type`") && said.contains("`content`"), "{said}");
    }
}

#[test]
fn a_pane_that_holds_something_unknown_says_so_in_lua() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           local pane = zeno.pane(ev.pane) \
           print(pane.pane, pane.content, pane.body, pane.terminal) \
         end)",
    );
    let pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        body_fields: [("content".into(), json!("unspecified"))].into_iter().collect(),
        ..Default::default()
    });
    bench.facts(&pane, json!({}));
    assert_eq!(bench.printed(), ["id-otter\tunspecified\tnil\tnil"]);
}

#[test]
fn what_a_plugin_reads_in_one_handler_is_one_snapshot() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           local names = {} \
           for _, pane in ipairs(zeno.panes{ owned = true, directory = '~/work' }) do names[#names + 1] = pane.callsign end \
           print(table.concat(names, ','), #zeno.panes(), zeno.pane('heron').pane, zeno.pane('nobody'), \
                 zeno.machine.name, zeno.person.in_reach, zeno.pane('otter').in_reach, #zeno.holding(), #zeno.groups()) \
         end)",
    );
    {
        let mut recorded = bench.host.recorded();
        recorded.world.machine.name = "mini".into();
        recorded.world.machine.home = "/home/me".into();
    }
    let dir = |callsign: &str, directory: &str| Pane {
        callsign: callsign.into(),
        directory: directory.into(),
        ..Default::default()
    };
    let otter = bench.pane_like(dir("otter", "/home/me/work/zeno"));
    bench.pane_like(dir("heron", "/home/me/workshop"));
    bench.pane_like(dir("crane", "/home/me/work"));
    bench.facts(&otter, json!({}));
    assert_eq!(bench.printed(), ["otter,crane\t3\tid-heron\tnil\tmini\tfalse\tnil\t0\t0"]);
}

#[test]
fn a_group_is_read_by_its_exact_name() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function() \
           print(zeno.group('plan').group, zeno.group('pla'), zeno.group(nil), zeno.group(1)) \
         end)",
    );
    for name in ["1", "plans", "plan"] {
        let group = Group { group: name.into(), ..Default::default() };
        bench.host.recorded().world.groups.push(group);
    }
    let pane = bench.pane_like(Pane { callsign: "otter".into(), ..Default::default() });
    bench.facts(&pane, json!({}));
    assert_eq!(bench.printed(), ["plan\tnil\tnil\tnil"]);
}

#[test]
fn pane_and_holding_filters_use_the_records_a_plugin_reads() {
    let mut bench = Bench::running(
        r"
        zeno.on('pane.facts', { scope = 'all' }, function()
          for _, filter in ipairs{
            { owned = false }, { harness = 'claude' }, { state = 'working' },
            { type = { 'terminal' }, content = 'shell', helper = true }, { parent = 'id-parent' }, { helper = true },
            { directory = '/repo/work' },
          } do
            local panes = zeno.panes(filter)
            print(#panes, panes[1].pane)
          end
          for _, filter in ipairs{
            { group = 'study' }, { member = 'child' }, { pane = 'id-child' },
          } do
            local holdings = zeno.holding(filter)
            print(#holdings, holdings[1].pane)
          end
        end)
        ",
    );
    bench.pane("parent");
    let child = bench.pane_like(Pane {
        callsign: "child".into(),
        directory: "/repo/work/zeno".into(),
        owned: false,
        harness: Some("claude".into()),
        state: zeno_lua::host::PaneState::Working,
        parent: Some("id-parent".into()),
        ..Pane::default()
    });
    bench.host.recorded().holdings.extend([
        Holding {
            group: "study".into(),
            member: "child".into(),
            pane: Some(child.id.clone()),
            ..Holding::default()
        },
        Holding { group: "other".into(), member: "parent".into(), ..Holding::default() },
    ]);
    bench.facts(&child, json!({}));
    assert_eq!(bench.printed(), ["1\tid-child"; 10]);
}

/// The six verbs replaced these four (`docs/contracts.md`, section 4.1), and no alias is kept.
#[test]
fn the_intents_the_six_verbs_replaced_are_named_nowhere_in_the_runtime() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![source.clone()];
    let mut read = 0;
    while let Some(path) = files.pop() {
        if path.is_dir() {
            let entries = std::fs::read_dir(&path).expect("a source directory");
            files.extend(entries.map(|entry| entry.expect("an entry").path()));
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("a source file");
        read += 1;
        for gone in ["type_when_ready", "close_orphan", "tell_maker", "wake_again"] {
            assert!(!text.contains(gone), "{} still names `{gone}`", path.display());
        }
    }
    assert!(read > 10, "the runtime's sources were read");
}
