//! The `zeno.msg` verbs that make and change message groups.

use zeno_lua::group_change::GroupChange;
use zeno_lua::host::{Guards, Intent, NewPlacement};
use zeno_lua::runtime::{Call, Caller};
use zeno_lua::workspace::Change;
use zeno_msg::{Delivery, PolicyFields};

use crate::bench::Bench;

fn asked(bench: &Bench) -> Vec<Intent> {
    bench.host.recorded().submissions.iter().map(|submission| submission.intent.clone()).collect()
}

fn errors(bench: &Bench) -> Vec<String> {
    bench.logged("plugin.handler.error").into_iter().map(|record| record["error"].clone()).collect()
}

#[test]
fn each_group_verb_names_its_group_its_members_and_the_policy_fields_given() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev)
           local otter = zeno.pane(ev.pane)
           zeno.msg.group_new('g', {
             operation = 'make', members = { otter, '@human' },
             policy = { membership = {}, delivery = 'when_idle', paused = true },
           })
           zeno.msg.group_set('g', { policy = { allow = { ['*'] = {} } } })
           zeno.msg.group_add({ group = 'g' }, otter)
           zeno.msg.group_remove('g', 'heron', { give_up_after = '5s' })
           zeno.msg.group_delete('g')
           zeno.msg.pause('g')
           zeno.msg.resume('g')
         end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(errors(&bench), Vec::<String>::new());
    let on_g = |change, give_up_after_ms| Intent::Group {
        group: "g".into(),
        change,
        program: None,
        guards: Guards { give_up_after_ms, ..Guards::default() },
    };
    let anyone_to_nobody = [("*".to_string(), Vec::new())];
    assert_eq!(
        asked(&bench),
        [
            on_g(
                GroupChange::New {
                    members: vec!["id-otter".into(), "@human".into()],
                    policy: PolicyFields {
                        membership: Some(Vec::new()),
                        delivery: Some(Delivery::WhenIdle),
                        paused: Some(true),
                        ..PolicyFields::default()
                    },
                },
                None,
            ),
            on_g(
                GroupChange::Set {
                    policy: PolicyFields {
                        allow: Some(anyone_to_nobody.into()),
                        ..PolicyFields::default()
                    },
                },
                None,
            ),
            on_g(GroupChange::Add { members: vec!["id-otter".into()] }, None),
            on_g(GroupChange::Remove { members: vec!["heron".into()] }, Some(5000)),
            on_g(GroupChange::Delete, None),
            on_g(GroupChange::Pause, None),
            on_g(GroupChange::Resume, None),
        ]
    );
}

#[test]
fn a_group_call_that_cannot_be_carried_out_raises_before_anything_is_asked() {
    let mut bench = Bench::running(
        "zeno.action('wrong', { title = 'Wrong' }, function()
           local function raised(f, ...) return tostring(select(2, pcall(f, ...))) end
           local msg = zeno.msg
           return table.concat({
             raised(msg.group_new, 'g', { members = { 'a' } }),
             raised(msg.group_new, 'g', { operation = 'make', members = {} }),
             raised(msg.group_set, 'g', { policy = { paused = true } }),
             raised(msg.group_set, 'g', { policy = {} }),
             raised(msg.group_set, 'g', { policy = { mood = 'now' } }),
             raised(msg.group_add, 'g'),
             raised(msg.pause, nil),
             raised(msg.pause, 'g', { expect = { state = 'idle' } }),
             raised(msg.open, 'g', { machine = 'far' }),
             raised(msg.open, 'g', { unless = { 'holding' } }),
             raised(msg.close, nil),
           }, '\\n')
         end)",
    );
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().filter(|line| line.contains("zeno.msg")).collect();
    let expected = [
        "`operation` is required",
        "name at least one member",
        "`zeno.msg.pause` and `zeno.msg.resume`",
        "`policy` gives no field to change",
        "unknown policy field `mood`",
        "expected a member or a list of members",
        "expected a group or its name",
        "it takes no `state` guard",
        "`machine`",
        "it takes no `holding` guard",
        "expected a group or its name",
    ];
    assert_eq!(said.len(), expected.len(), "{said:#?}");
    for (said, expected) in said.iter().zip(expected) {
        assert!(said.contains(expected), "{said} does not say {expected}");
    }
    assert!(asked(&bench).is_empty());
}

#[test]
fn a_conversation_is_opened_by_its_group_and_closed_by_its_group_or_its_pane() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev)
           zeno.msg.open('g')
           zeno.msg.open({ group = 'g' }, { operation = 'show', hidden = true })
           zeno.msg.open('g', { window = 'window-1', split = 'down', give_up_after = '5s' })
           zeno.msg.close('g')
           zeno.msg.close('otter')
           zeno.msg.close(zeno.pane(ev.pane))
         end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(errors(&bench), Vec::<String>::new());
    let on = |change, give_up_after_ms| Intent::Workspace {
        change,
        guards: Guards { give_up_after_ms, ..Guards::default() },
    };
    let open = |hidden, placement| Change::MsgOpen { group: "g".into(), hidden, placement };
    let placed = NewPlacement {
        window: Some("window-1".into()),
        split: Some("down".into()),
        ..NewPlacement::default()
    };
    let by_group = |group: &str| Change::MsgClose { group: Some(group.into()), pane: None };
    assert_eq!(
        asked(&bench),
        [
            on(open(false, NewPlacement::default()), None),
            on(open(true, NewPlacement::default()), None),
            on(open(false, placed), Some(5000)),
            on(by_group("g"), None),
            // A terminal's callsign is not a conversation's, so it can only be a group's name.
            on(by_group("otter"), None),
            on(Change::MsgClose { group: None, pane: Some("id-otter".into()) }, None),
        ]
    );
}

#[test]
fn a_member_that_is_neither_a_name_nor_a_pane_raises_and_changes_nothing() {
    for members in ["{ '@human', {} }", "{ '@human', zeno.pane('closed'), 'heron' }"] {
        let mut bench = Bench::running(&format!(
            "zeno.on('pane.facts', function()
               zeno.msg.group_new('g', {{ operation = 'make', members = {members} }})
             end)"
        ));
        let otter = bench.pane("otter");
        bench.facts(&otter, serde_json::json!({}));
        let errors = errors(&bench);
        assert!(errors[0].contains("each member is a name or a pane"), "{members}: {errors:?}");
        assert!(asked(&bench).is_empty(), "{members}");
    }
}
