use std::time::Duration;

use muster_lua::host::{Delivery, Expect, Group, Guards, Intent, Kind, Member, TypedAs};
use muster_lua::runtime::Health;
use muster_lua::testing::RecordingHost;
use serde_json::json;

use crate::bench::Bench;

fn asked(bench: &Bench) -> Vec<Intent> {
    bench.host.recorded().submissions.iter().map(|submission| submission.intent.clone()).collect()
}

#[test]
fn each_call_that_acts_reaches_the_host_as_its_intent() {
    let mut bench = Bench::running(
        "muster.on('pane.opened', function(ev) \
           local pane = muster.pane(ev.pane) \
           pane:compact{ focus = 'the plan', then_prompt = 'carry on', expect_session = 's1', \
                         expect_context = 4, unless_pending = true } \
           pane:clear{ expect_session = false } \
           pane:type_when_ready('wake up', { as = 'chore', give_up_after = '2m', op = 'wake' }) \
           pane:cancel('wake') \
           pane:close_orphan() \
           pane:tell_maker{ body = 'stuck' } \
           muster.post{ to = pane, body = 'hello', delivery = 'when-idle' } \
           muster.post{ group = 'g1', to = { 'otter', 'heron' }, body = 'all', alone = true, options = { 'yes', 'no' } } \
           muster.tell_person{ body = 'look', about = pane, key = 'k', block = 77, options = { 'ok' } } \
           muster.wake_again{ member = 'otter', group = 'g1', expect_first = 12 } \
         end)",
    );
    bench.pane("otter");
    let pane = || "id-otter".to_string();
    let any = Guards::default;
    assert_eq!(
        asked(&bench),
        [
            Intent::Compact {
                pane: pane(),
                focus: Some("the plan".into()),
                then: Some("carry on".into()),
                guards: Guards {
                    expect_session: Expect::Is("s1".into()),
                    expect_context: Some(4),
                    unless_pending: true
                },
            },
            Intent::Clear {
                pane: pane(),
                then: None,
                guards: Guards { expect_session: Expect::NoSession, ..any() }
            },
            Intent::TypeWhenReady {
                pane: pane(),
                text: "wake up".into(),
                typed_as: TypedAs::Chore,
                guards: any(),
                give_up_after: Duration::from_mins(2),
            },
            Intent::Cancel { pane: pane(), op: "wake".into() },
            Intent::CloseOrphan { pane: pane(), expect_rest_since_ms: None },
            Intent::TellMaker {
                helper: pane(),
                body: "stuck".into(),
                expect_lifecycle_revision: None,
                delivery_key: None,
            },
            Intent::Post {
                pane: Some(pane()),
                to: vec![pane()],
                group: None,
                body: "hello".into(),
                delivery: Some(Delivery::WhenIdle),
                alone: false,
                options: vec![],
                expect_holding: None,
                delivery_key: None,
                unless_busy: false,
                guards: any(),
            },
            Intent::Post {
                pane: None,
                to: vec!["otter".into(), "heron".into()],
                group: Some("g1".into()),
                body: "all".into(),
                delivery: None,
                alone: true,
                options: vec!["yes".into(), "no".into()],
                expect_holding: None,
                delivery_key: None,
                unless_busy: false,
                guards: any(),
            },
            Intent::TellPerson {
                body: "look".into(),
                about: Some(pane()),
                options: vec!["ok".into()],
                key: Some("k".into()),
                block: Some(77),
                orphaned_at_ms: None,
                delivery_key: None,
                expect_holding: None,
                unless_holding: false,
            },
            Intent::WakeAgain { member: "otter".into(), group: "g1".into(), expect_first: 12 },
        ],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
    assert_eq!(bench.logged("plugin.intent").len(), 10);
}

#[test]
fn an_operation_still_in_flight_is_not_submitted_twice() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', function(ev) \
           print(muster.pane(ev.pane):compact{ op = 'threshold' }) end) \
         muster.on('intent.done', function(ev) print(ev.op, ev.intent, ev.outcome, ev.reason, ev.pane, ev.id) end)",
    );
    let (otter, heron) = (bench.pane("otter"), bench.pane("heron"));
    bench.facts(&otter, json!({}));
    bench.facts(&otter, json!({}));
    bench.facts(&heron, json!({}));
    assert_eq!(asked(&bench).len(), 2, "the same op on two panes is two operations");

    let done = {
        let mut recorded = bench.host.recorded();
        recorded.finish(1, "refused", Some("pending"));
        recorded.completions.pop_front().unwrap()
    };
    bench.runtime.deliver(done);
    bench.facts(&otter, json!({}));
    assert_eq!(asked(&bench).len(), 3);
    assert_eq!(
        bench.printed(),
        // Each call returns its submission's id; the repeat while in flight returns the same.
        ["1", "1", "2", "threshold\tcompact\trefused\tpending\tid-otter\t1", "3"]
    );
}

#[test]
fn two_panes_nudged_under_one_op_are_two_submissions_each_ending_for_its_own_pane() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', function(ev) \
           print(muster.post{ to = ev.pane, op = 'nudge', unless_pending = true, body = 'soon' }) end) \
         muster.on('intent.done', function(ev) print(ev.op, ev.id, ev.pane, ev.outcome) end)",
    );
    let (otter, heron) = (bench.pane("otter"), bench.pane("heron"));
    bench.facts(&otter, json!({}));
    bench.facts(&heron, json!({}));
    bench.facts(&otter, json!({}));
    let about: Vec<Option<String>> =
        asked(&bench).into_iter().map(|intent| intent.pane().map(str::to_string)).collect();
    assert_eq!(about, [Some("id-otter".to_string()), Some("id-heron".to_string())]);

    let finish = |bench: &mut Bench, id: u64| {
        let done = {
            let mut recorded = bench.host.recorded();
            recorded.finish(id, "done", None);
            recorded.completions.pop_front().unwrap()
        };
        bench.runtime.deliver(done);
    };
    finish(&mut bench, 2);
    bench.facts(&heron, json!({}));
    // The first nudge ends after a second went out for the other pane under the same op.
    finish(&mut bench, 1);
    assert_eq!(
        bench.printed(),
        ["1", "2", "1", "nudge\t2\tid-heron\tdone", "3", "nudge\t1\tid-otter\tdone"],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
}

/// A guarded post to a member of a group, named as the group names it, is about the member's
/// pane, whatever the pane's callsign: the guard has a subject, and the call is not refused.
#[test]
fn a_guarded_post_to_a_group_member_by_name_is_about_the_members_pane() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', function(ev) \
           print(muster.post{ group = 'g', to = 'builder', expect_session = 's1', body = 'a' }) \
           print(muster.post{ group = 'g', to = { 'builder' }, unless_pending = true, \
                              body = 'b' }) end)",
    );
    let otter = bench.pane("otter");
    bench.host.recorded().world.groups.push(Group {
        id: "g".to_string(),
        name: "g".to_string(),
        members: vec![Member {
            name: "builder".to_string(),
            pane: Some(otter.id.clone()),
            kind: "agent".to_string(),
        }],
        ..Group::default()
    });
    bench.facts(&otter, json!({}));
    let about: Vec<Option<String>> =
        asked(&bench).into_iter().map(|intent| intent.pane().map(str::to_string)).collect();
    assert_eq!(
        about,
        [Some(otter.id.clone()), Some(otter.id)],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
}

#[test]
fn a_refusal_is_returned_as_nil_and_its_reason() {
    let mut bench = Bench::running(
        "muster.on('pane.opened', function(ev) \
           local pane = muster.pane(ev.pane) \
           for n = 1, 257 do \
             local op, why = pane:compact{ op = 'op' .. n } \
             if not op then print(n, op, why) end \
           end \
           for n = 1, 5 do \
             local ok, why = pane:decorate('badge' .. n, { badge = 'b' .. n }) \
             if not ok then print(n, ok, why) end \
           end \
           print(pane:decorate('long', { badge = string.rep('x', 25) })) \
           print(muster.set_record('big', 'k', string.rep('x', 17000))) \
           print(muster.emit('test', 'big', { text = string.rep('x', 17000) })) \
           print(muster.retry{ id = 99999 }) \
         end)",
    );
    bench.pane("otter");
    assert_eq!(
        bench.printed(),
        [
            "257\tnil\tqueue_full",
            "5\tnil\ttoo_many_decorations",
            "nil\tdecoration_too_long",
            "nil\trecord_too_large",
            "nil\tevent_too_large",
            "nil\tunknown_submission",
        ],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
}

#[test]
fn a_wrong_argument_raises_and_counts_against_the_handler() {
    for (wrong, says) in [
        ("pane:compact{ focus = 5 }", "pane:compact: `focus` must be a string, and is 5"),
        ("pane:compact{ colour = 'red' }", "pane:compact: `colour` is not an option it takes"),
        ("pane:type_when_ready('x', { as = 'person' })", "`as` must be \"ring\" or \"chore\""),
        ("pane:type_when_ready('x', { give_up_after = 30 })", "a duration is a string with a unit"),
        ("muster.post{ body = 'nobody' }", "muster.post: `to` or `group` is required"),
        ("muster.wake_again{ member = 'a', group = 'g' }", "`expect_first` is required"),
        ("pane:decorate('k', { badge = 'a', status = 'b' })", "and this has two"),
        ("pane:decorate('k', { badge = 'a', progress_percent = 50 })", "goes with a status"),
        ("muster.schedule{ key = 'k' }", "give `after`, a duration, or `at_ms`"),
        ("muster.emit('test', 'Not A Name')", "is not an event name"),
        ("muster.set_record('ns', 'k', nil)", "a record needs a value"),
    ] {
        let mut bench = Bench::running(&format!(
            "muster.on('pane.facts', function(ev) local pane = muster.pane(ev.pane) {wrong} end)"
        ));
        let otter = bench.pane("otter");
        for _ in 0..5 {
            bench.facts(&otter, json!({}));
        }
        let status = bench.status("subject");
        assert_eq!(status.health, Health::Degraded, "{wrong}");
        assert!(
            status.disabled[0].last_error.contains(says),
            "{wrong}: {}",
            status.disabled[0].last_error
        );
        assert!(asked(&bench).is_empty(), "{wrong}");
    }
}

#[test]
fn a_host_that_refuses_everything_says_disabled() {
    let mut bench = Bench::running("");
    bench.host = RecordingHost::refusing();
    let mut runtime = muster_lua::Runtime::new(
        Box::new(bench.host.clone()),
        bench.clock.clone(),
        Box::new(bench.store.clone()),
        muster_lua::Limits::default(),
    );
    let log = runtime.capture_log();
    runtime.load(
        &[crate::bench::plugin(
            "subject",
            "muster.on('resync', function() print(muster.post{ to = 'otter', body = 'hi' }) end)",
        )],
        &muster_lua::host::Settings::default(),
    );
    runtime.deliver(muster_lua::host::Observation::new(
        Kind::Resync,
        muster_lua::host::Subject::None,
        0,
    ));
    let printed: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record.event == "plugin.print")
        .map(|record| record.fields["text"].clone())
        .collect();
    assert_eq!(printed, ["nil\tdisabled"]);
}

#[test]
fn what_a_plugin_reads_in_one_handler_is_one_snapshot() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', function(ev) \
           local names = {} \
           for _, pane in ipairs(muster.panes{ owned = true, directory = '~/work' }) do names[#names + 1] = pane.callsign end \
           print(table.concat(names, ','), #muster.panes(), muster.pane('heron').id, muster.pane('nobody'), \
                 muster.machine.name, muster.person.in_reach, muster.busy('otter'), #muster.holding(), #muster.groups()) \
         end)",
    );
    {
        let mut recorded = bench.host.recorded();
        recorded.world.machine.name = "mini".into();
        recorded.world.machine.home = "/home/me".into();
    }
    let dir = |callsign: &str, directory: &str| muster_lua::host::Pane {
        callsign: callsign.into(),
        directory: directory.into(),
        ..Default::default()
    };
    let otter = bench.pane_like(dir("otter", "/home/me/work/muster"));
    bench.pane_like(dir("heron", "/home/me/workshop"));
    bench.pane_like(dir("crane", "/home/me/work"));
    bench.facts(&otter, json!({}));
    assert_eq!(bench.printed(), ["otter,crane\t3\tid-heron\tnil\tmini\tfalse\tunknown\t0\t0"]);
}
