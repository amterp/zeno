//! What the service asks of its store: everything it answers has been kept, and what was kept is
//! enough to pick up from.

use std::collections::BTreeMap;

use zeno_msg::{
    Activity, Caller, Change, Delivery, Entry, GroupDefaults, HUMAN, Memory, Messaging,
    Participant, Policy, PolicyFields, Presence, Refusal, Saved, Via, WakeSocket, What, ZENO,
};

struct Everyone;

impl Presence for Everyone {
    fn alive(&self, _: &Participant) -> bool {
        true
    }
}

fn session(name: &str) -> Caller {
    Caller {
        wake_socket: Some(WakeSocket {
            socket: format!("/tmp/cc-socks/{name}.sock"),
            inode: 1,
            harness: String::new(),
            wake: String::new(),
        }),
        ..Caller::default()
    }
}

#[test]
fn a_restored_service_has_the_same_members_cursors_and_log() {
    let mut first = Messaging::new(Memory::default());
    first.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    first.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    first.post(&session("a"), None, &[], "before the restart", &Everyone, 3).unwrap();

    let store = first.store();
    let saved = store.saved.clone().expect("the service saved its state");
    let mut second = Messaging::restore(Memory::default(), saved, store.logs());

    // b's unread message is still unread, so the guard still holds...
    let refused = second.post(&session("b"), None, &[], "too soon", &Everyone, 4);
    assert_eq!(refused, Err(Refusal::Unread { group: "g".to_string(), count: 1 }));
    // ...and reading it clears the way, with the members read back from the log.
    let read = second.read(&session("b"), None, &Everyone).unwrap();
    assert_eq!(read.groups[0].1.len(), 1);
    let posted = second.post(&session("b"), None, &[], "after", &Everyone, 5).unwrap();
    assert_eq!(posted.seq, 5);
    assert_eq!(posted.wakes.iter().map(|wake| wake.name.as_str()).collect::<Vec<_>>(), ["a"]);
}

#[test]
fn a_restored_human_loses_agent_addresses_but_keeps_its_unread_messages() {
    struct Agent;

    impl Presence for Agent {
        fn alive(&self, _: &Participant) -> bool {
            true
        }

        fn agent_in(&self, pane: &str) -> bool {
            pane == "p1"
        }

        fn activity(&self, participant: &Participant) -> Option<Activity> {
            participant
                .pane
                .as_deref()
                .filter(|pane| self.agent_in(pane))
                .map(|_| Activity::Working)
        }
    }

    for (has_pane, has_wake_socket) in [(true, true), (true, false), (false, true)] {
        let human = Caller::default();
        let mut first = Messaging::new(Memory::default());
        first.join(&human, None, Some("g"), &Agent, 1).unwrap();
        first.join(&session("sender"), Some("sender"), Some("g"), &Agent, 2).unwrap();
        first.read(&human, None, &Agent).unwrap();
        first
            .post(&session("sender"), Some("g"), &[HUMAN.into()], "still unread", &Agent, 3)
            .unwrap();

        let mut saved = first.store().saved.clone().unwrap();
        let kept_human = saved.participants.iter_mut().find(|p| p.name == HUMAN).unwrap();
        let cursors = kept_human.cursors.clone();
        kept_human.pane = has_pane.then(|| "p1".to_string());
        kept_human.wake_socket = has_wake_socket.then(|| session("worker").wake_socket.unwrap());
        kept_human.woken.insert("g".into());
        let logs = first.store().logs();
        let store = Memory { kept: logs.clone(), ..Memory::default() };
        let mut second = Messaging::restore(store, saved, logs);

        let who = second.who(Some("g"), &Agent).unwrap();
        let human_member = who.iter().find(|member| member.name == HUMAN).unwrap();
        assert_eq!(human_member.pane, None);
        assert_eq!(human_member.wake_socket, None);
        assert_eq!(human_member.activity, None);
        assert!(second.holding().iter().all(|holding| holding.name != HUMAN));
        assert!(second.went_idle(HUMAN, &Agent, 4, |_| true).0.is_empty());
        assert_eq!(second.participant(HUMAN).unwrap().cursors, cursors);

        let worker = Caller {
            directory: Some("/work/worker".into()),
            pane: has_pane.then(|| "p1".to_string()),
            wake_socket: has_wake_socket.then(|| session("worker").wake_socket.unwrap()),
            ..Caller::default()
        };
        let read = second.read(&worker, None, &Agent).unwrap();
        assert_ne!(read.name, HUMAN);
        assert!(read.groups.is_empty());
        assert_eq!(second.human_notice("g").count, 1);

        let posted = second
            .post(&session("sender"), Some("g"), &[HUMAN.into()], "also unread", &Agent, 5)
            .unwrap();
        assert!(
            matches!(&posted.wakes[..], [wake] if wake.name == HUMAN && wake.via == Via::Human)
        );
        let saved = second.store().saved.clone().unwrap();
        let kept_human = saved.participants.iter().find(|p| p.name == HUMAN).unwrap();
        assert_eq!(kept_human.pane, None);
        assert_eq!(kept_human.wake_socket, None);
        assert_eq!(kept_human.cursors, cursors);

        let mut third = Messaging::restore(Memory::default(), saved, second.store().logs());
        let read = third.read(&human, Some("g"), &Agent).unwrap();
        let messages: Vec<_> = read
            .groups
            .iter()
            .flat_map(|(_, entries)| entries)
            .filter_map(|entry| match &entry.what {
                What::Message { body, .. } => Some(body.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(messages, ["still unread", "also unread"]);
    }
}

/// The saved state may miss its last write, since a power loss can undo the rename that wrote it;
/// a group's policy and its pause are read back from its log, which records both.
#[test]
fn a_policy_and_a_pause_the_saved_state_missed_are_read_back_from_the_log() {
    let mut first = Messaging::new(Memory::default());
    first.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    let before: Saved = first.store().saved.clone().expect("the service saved its state");
    let only_a = Policy {
        ring: BTreeMap::from([("*".to_string(), vec!["a".to_string()])]),
        ..Policy::default()
    };
    first.group_set(&session("a"), "g", only_a.clone(), &Everyone, 2).unwrap();
    first.pause(&session("a"), "g", &Everyone, 3).unwrap();

    let second = Messaging::restore(Memory::default(), before, first.store().logs());

    assert_eq!(second.policy("g"), Some(&Policy { paused: true, ..only_a }));
}

#[test]
fn a_lua_policy_is_durable_with_the_first_entry_and_restored_from_it() {
    let mut service = Messaging::new(Memory::default());
    let initial = Policy { paused: true, delivery: Delivery::WhenIdle, ..Policy::default() };
    service
        .set_group_defaults(GroupDefaults::new(initial.clone().into(), BTreeMap::new()).unwrap());
    service.store_mut().failing = true;
    let caller = session("a");
    assert!(matches!(
        service.group_new(&caller, "g", None, &[], &[], &Everyone, 1),
        Err(Refusal::Store { .. })
    ));
    assert_eq!(service.policy("g"), None);
    assert!(service.store().logs().is_empty());

    service.store_mut().failing = false;
    service.group_new(&caller, "g", None, &[], &[], &Everyone, 2).unwrap();
    let logs = service.store().logs();
    assert!(matches!(
        &logs["g"].entries[0].what,
        What::Created { initial_policy: Some(policy), .. } if **policy == initial
    ));
    let mut restored = Messaging::restore(Memory::default(), Saved::default(), logs);
    assert_eq!(restored.policy("g"), Some(&initial));
    restored.resume(&caller, "g", &Everyone, 3).unwrap();
    assert_eq!(restored.policy("g"), Some(&Policy { paused: false, ..initial }));
}

/// A group's first entry holds its whole starting policy, the default included, with every
/// field named: a field left out would be read back as whatever the default is by then, so a
/// later change of default would change every group that started under the old one.
#[test]
fn a_group_made_under_the_default_keeps_its_whole_policy_in_its_first_entry() {
    let mut service = Messaging::new(Memory::default());
    service.group_new(&session("a"), "g", None, &[], &[], &Everyone, 1).unwrap();
    let logs = service.store().logs();
    let created = &logs["g"].entries[0];
    assert!(
        matches!(
            &created.what,
            What::Created { initial_policy: Some(policy), .. } if **policy == Policy::default()
        ),
        "{created:?}"
    );
    let written = serde_json::to_value(created).unwrap();
    let policy = &written["initial_policy"];
    for field in ["ring", "allow", "membership", "may_override", "delivery", "paused"] {
        assert!(policy.get(field).is_some(), "the entry leaves out `{field}`: {written}");
    }
}

/// An explicit policy is the creation entry's own, so the group never exists under the
/// declared default, even for the moment between two entries.
#[test]
fn a_group_made_with_a_policy_is_made_with_it_in_one_entry() {
    let mut service = Messaging::new(Memory::default());
    service.set_group_defaults(
        GroupDefaults::new(
            PolicyFields { delivery: Some(Delivery::WhenIdle), ..PolicyFields::default() },
            BTreeMap::new(),
        )
        .unwrap(),
    );
    let given = Policy { paused: true, ..Policy::default() };
    service.group_new(&session("a"), "g", Some(given.clone()), &[], &[], &Everyone, 1).unwrap();
    let logs = service.store().logs();
    let entries = &logs["g"].entries;
    assert!(
        matches!(
            &entries[0].what,
            What::Created { initial_policy: Some(policy), .. } if **policy == given
        ),
        "{entries:?}"
    );
    let set_policy =
        |entry: &&Entry| matches!(entry.what, What::Changed { change: Change::SetPolicy, .. });
    assert!(!entries.iter().any(|entry| set_policy(&entry)), "{entries:?}");
    assert_eq!(service.policy("g"), Some(&given));
}

#[test]
fn a_join_refused_by_a_new_groups_policy_preserves_the_callers_name() {
    let mut service = Messaging::new(Memory::default());
    let caller = session("worker");
    service.join(&caller, Some("worker"), Some("team"), &Everyone, 1).unwrap();
    let restricted = Policy { membership: vec!["director".into()], ..Policy::default() };
    service.set_group_defaults(
        GroupDefaults::new(
            PolicyFields::default(),
            BTreeMap::from([("Council".into(), restricted.into())]),
        )
        .unwrap(),
    );

    for name in [Some("rename"), None] {
        let refused = service.join(&caller, name, Some("council"), &Everyone, 2);
        assert!(matches!(refused, Err(Refusal::NotPermitted { .. })));
        assert_eq!(service.policy("council"), None);
        assert_eq!(service.read(&caller, None, &Everyone).unwrap().name, "worker");
    }
}

#[test]
fn a_post_the_store_could_not_keep_is_refused_and_not_in_the_log() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    service.store_mut().failing = true;

    let refused = service.post(&session("a"), None, &[], "lost?", &Everyone, 3);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");
    let log = service.log("g", 0).unwrap();
    assert!(log.iter().all(|entry| !matches!(entry.what, What::Message { .. })), "{log:?}");
}

#[test]
fn a_read_the_store_could_not_keep_moves_no_cursor() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    service.post(&session("a"), None, &[], "keep me unread", &Everyone, 3).unwrap();

    service.store_mut().failing = true;
    let refused = service.read(&session("b"), None, &Everyone);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");

    service.store_mut().failing = false;
    let read = service.read(&session("b"), None, &Everyone).unwrap();
    assert_eq!(read.groups[0].1.len(), 1, "{read:?}");
}

/// What a damaged log leaves behind: a reader whose cursor points past the last entry the log
/// still holds. The next post must reach it rather than fail, and it must read that post.
#[test]
fn a_cursor_past_the_head_of_its_log_is_brought_back_to_it() {
    let mut first = Messaging::new(Memory::default());
    first.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    first.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    let logs = first.store().logs();
    let mut saved = first.store().saved.clone().expect("the service saved its state");
    for participant in &mut saved.participants {
        if participant.name == "b" {
            participant.cursors.insert("g".to_string(), 9);
        }
    }

    let mut second = Messaging::restore(Memory::default(), saved, logs);
    let posted = second.post(&session("a"), None, &[], "after the damage", &Everyone, 4).unwrap();
    assert_eq!(posted.wakes.iter().map(|wake| wake.name.as_str()).collect::<Vec<_>>(), ["b"]);
    let read = second.read(&session("b"), None, &Everyone).unwrap();
    assert_eq!(read.groups[0].1.len(), 1, "{read:?}");
}

/// Every save is a sync to the disk, under the lock every messaging request takes, and a hook
/// may run `read --if-unread` after every tool call of every agent (MIP-4, section 12; Fencil:
/// messaging-log-persistence-and-privacy).
#[test]
fn a_request_that_changes_nothing_saves_nothing() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    service.read(&session("b"), None, &Everyone).unwrap();
    let saves = service.store().saves;

    service.read(&session("b"), None, &Everyone).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 3).unwrap();
    let waited = service.wait(&session("b"), None, &Everyone).unwrap();
    assert!(matches!(waited, zeno_msg::Waited::Waiting { .. }), "{waited:?}");
    assert_eq!(service.store().saves, saves);
}

/// A delete retires the log before it saves, so a crash between the two leaves the group's policy
/// and its members' places beside a log that holds only its last number. A restore keeps neither:
/// the group stays deleted, and does not come back with the default policy.
#[test]
fn a_group_whose_log_was_removed_before_a_crash_stays_deleted() {
    let mut first = Messaging::new(Memory::default());
    first.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    first.join(&session("a"), Some("a"), Some("kept"), &Everyone, 2).unwrap();
    let saved = first.store().saved.clone().expect("the service saved its state");
    let mut logs = first.store().logs();
    logs.insert("g".to_string(), zeno_msg::Log { after: 2, ..zeno_msg::Log::default() });

    let second = Messaging::restore(Memory::default(), saved, logs);
    assert_eq!(second.log("g", 0), Err(Refusal::NoSuchGroup { group: "g".to_string() }));
    let cursors = &second.participant("a").unwrap().cursors;
    assert_eq!(cursors.keys().collect::<Vec<_>>(), ["kept"]);
}

/// Once the log is gone the group is deleted, so a save that fails after it does not keep the
/// delete from ending the waits kept to the group: it says why, for the host to log.
#[test]
fn a_delete_whose_save_fails_still_ends_the_waits_kept_to_its_group() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    service.read(&session("b"), None, &Everyone).unwrap();
    let waited = service.wait(&session("b"), Some("g"), &Everyone).unwrap();
    let zeno_msg::Waited::Waiting { ticket, .. } = waited else { panic!("{waited:?}") };

    service.store_mut().failing_saves = true;
    let deleted = service.group_delete(&session("a"), "g", &Everyone).unwrap();
    assert_eq!(deleted.ended, [ticket]);
    assert!(deleted.unsaved.is_some(), "{deleted:?}");
    assert_eq!(service.log("g", 0), Err(Refusal::NoSuchGroup { group: "g".to_string() }));
}

/// A participant named after a pane it no longer holds is what an agent that named itself, and
/// was not folded into the name, left on disk. The pane means whoever is in it now.
#[test]
fn a_pane_means_whoever_holds_it_over_a_participant_named_after_it() {
    struct OpenPane;

    impl Presence for OpenPane {
        fn alive(&self, _: &Participant) -> bool {
            true
        }

        fn agent_in(&self, pane: &str) -> bool {
            pane == "p1"
        }
    }

    let saved: Saved = serde_json::from_value(serde_json::json!({
        "participants": [
            { "name": "p1", "cursors": { "g": 2 } },
            { "name": "builder", "pane": "p1", "cursors": { "g": 2 } },
            { "name": "a", "wake_socket": { "socket": "/tmp/cc-socks/a.sock", "inode": 1 },
              "cursors": { "g": 3 } },
        ],
        "groups": [],
    }))
    .unwrap();
    let joined =
        |seq, who: &str| Entry { seq, at_ms: 0, what: What::Joined { who: who.to_string() } };
    let logs = BTreeMap::from([(
        "g".to_string(),
        zeno_msg::Log::from(vec![
            Entry {
                seq: 1,
                at_ms: 0,
                what: What::Created { by: "p1".to_string(), initial_policy: None },
            },
            joined(2, "p1"),
            joined(3, "a"),
        ]),
    )]);
    let mut service = Messaging::restore(Memory::default(), saved, logs);
    let to = ["p1".to_string()];
    let posted = service.post(&session("a"), None, &to, "who is in p1?", &OpenPane, 4).unwrap();
    assert_eq!(posted.group, "a+builder");
    assert_eq!(
        posted.reached.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
        ["builder"]
    );
}

/// A pair group deleted between two posts was made again from #1, so the second post took #4
/// again and the log lost the first. A group made again under a deleted group's name numbers on
/// from it, so no number in a group means two messages.
#[test]
fn a_group_made_again_after_a_delete_numbers_on_from_it() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("x"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("y"), &Everyone, 2).unwrap();
    let to = ["b".to_string()];
    let first = service.post(&session("a"), None, &to, "the first", &Everyone, 3).unwrap();
    assert_eq!((first.group.as_str(), first.seq), ("a+b", 4));
    service.group_delete(&session("a"), "a+b", &Everyone).unwrap();

    let second = service.post(&session("a"), None, &to, "the second", &Everyone, 4).unwrap();
    assert_eq!((second.group.as_str(), second.seq), ("a+b", 8));
    assert_eq!(service.log("a+b", 0).unwrap().first().map(|entry| entry.seq), Some(5));

    // And so it does after a restart, from what the store kept of the deleted group.
    service.group_delete(&session("a"), "a+b", &Everyone).unwrap();
    let store = service.store();
    let saved = store.saved.clone().expect("the service saved its state");
    let mut restored = Messaging::restore(Memory::default(), saved, store.logs());
    let third = restored.post(&session("a"), None, &to, "the third", &Everyone, 5).unwrap();
    assert_eq!(third.seq, 12);
}

/// A deleted group's name made again spelled with other letter case numbers on from it too, and
/// its old log moves to the new spelling, so a file system that ignores case does not keep the
/// new group's log under the old name.
#[test]
fn a_deleted_name_made_again_in_other_case_takes_the_old_log_over() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("Review"), &Everyone, 1).unwrap();
    service.group_delete(&session("a"), "Review", &Everyone).unwrap();
    service.join(&session("a"), Some("a"), Some("review"), &Everyone, 2).unwrap();
    assert_eq!(service.store().renamed, [("Review".to_string(), "review".to_string())]);
    assert_eq!(service.log("review", 0).unwrap().first().map(|entry| entry.seq), Some(3));
}

/// The move comes before the new group's first entry, so a first entry the disk refuses leaves
/// the number kept there: a restart still numbers the group on from the deleted one.
#[test]
fn a_name_made_again_in_other_case_keeps_its_number_through_a_failed_first_entry() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("Review"), &Everyone, 1).unwrap();
    service.group_delete(&session("a"), "Review", &Everyone).unwrap();
    service.store_mut().failing_appends = true;
    let refused = service.join(&session("a"), Some("a"), Some("review"), &Everyone, 2);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");

    let store = service.store();
    let saved = store.saved.clone().expect("the service saved its state");
    let mut restored = Messaging::restore(Memory::default(), saved, store.logs());
    restored.join(&session("a"), Some("a"), Some("review"), &Everyone, 3).unwrap();
    assert_eq!(restored.log("review", 0).unwrap().first().map(|entry| entry.seq), Some(3));
}

/// A wake socket is its address: one kept before callers said their harness is the same wake socket as the
/// one a caller names now, harness and all.
#[test]
fn a_wake_socket_kept_without_its_harness_is_the_same_address() {
    let kept: WakeSocket = serde_json::from_str(r#"{"socket":"/tmp/s.sock","inode":7}"#).unwrap();
    assert_eq!(kept.harness, "");
    let named = WakeSocket { harness: "sprocket".to_string(), ..kept.clone() };
    assert_eq!(kept, named);
    assert_ne!(kept, WakeSocket { inode: 8, ..named });
}

#[test]
fn an_explicit_post_name_leaves_the_sessions_wake_socket_with_its_joined_name() {
    struct WakeSockets;
    impl Presence for WakeSockets {
        fn alive(&self, participant: &Participant) -> bool {
            participant.wake_socket.is_some()
        }
    }
    let mut service = Messaging::new(Memory::default());
    let caller = session("builder");
    service.join(&caller, Some("builder"), Some("review"), &WakeSockets, 1).unwrap();
    service.join(&Caller::default(), Some("lead"), Some("review"), &WakeSockets, 2).unwrap();
    service.join(&Caller::default(), Some("temporary"), Some("review"), &WakeSockets, 3).unwrap();

    let named = Caller { as_name: Some("temporary".to_string()), ..caller.clone() };
    service
        .post(&named, Some("review"), &["lead".to_string()], "from temporary", &WakeSockets, 4)
        .unwrap();
    let builder = service.participant("builder").unwrap();
    let temporary = service.participant("temporary").unwrap();
    assert_eq!(builder.wake_socket, caller.wake_socket);
    assert_eq!(temporary.wake_socket, None);

    service.join(&caller, Some("temporary"), Some("review"), &WakeSockets, 5).unwrap();
    assert_eq!(service.participant("temporary").unwrap().wake_socket, caller.wake_socket);
}

/// A session is woken the way it was first known to speak for as long as its address holds: a
/// later command that says nothing, or says otherwise because its harness's adapter has since
/// changed, leaves the harness and wake known, under whatever name the session takes.
#[test]
fn a_session_keeps_the_harness_and_wake_first_known_for_its_address() {
    let mut service = Messaging::new(Memory::default());
    let saying = |harness: &str, wake: &str, inode: u64| Caller {
        wake_socket: Some(WakeSocket {
            harness: harness.to_string(),
            wake: wake.to_string(),
            inode,
            ..session("a").wake_socket.unwrap()
        }),
        ..Caller::default()
    };
    service.join(&saying("", "", 1), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.read(&saying("sprocket", "{text:json}", 1), None, &Everyone).unwrap();
    let kept = |service: &Messaging<Memory>| {
        let wake_socket = service.participant("a").unwrap().wake_socket.clone().unwrap();
        (wake_socket.harness, wake_socket.wake)
    };
    let first = ("sprocket".to_string(), "{text:json}".to_string());
    assert_eq!(kept(&service), first, "an address known without them learns them");
    service.read(&saying("", "", 1), None, &Everyone).unwrap();
    assert_eq!(kept(&service), first);
    service.read(&saying("gear", "[{text:json}]", 1), None, &Everyone).unwrap();
    assert_eq!(kept(&service), first);

    // The same session taking a name of its own brings them along.
    let renamed = saying("gear", "[{text:json}]", 1);
    service.join(&renamed, Some("receiver"), Some("g"), &Everyone, 2).unwrap();
    let wake_socket = service.participant("receiver").unwrap().wake_socket.clone().unwrap();
    assert_eq!((wake_socket.harness, wake_socket.wake), first);
}

/// A state saved before the wake socket had its name kept each session's under `inbox`. Read
/// under that key, an upgraded daemon still wakes the sessions it knew, and it writes the key
/// back under the new name.
#[test]
fn a_participants_wake_socket_saved_as_its_inbox_is_still_read() {
    let saved: Saved = serde_json::from_value(serde_json::json!({
        "participants": [
            { "name": "a", "inbox": { "socket": "/tmp/cc-socks/a.sock", "inode": 1 } },
        ],
        "groups": [],
    }))
    .unwrap();
    let socket = saved.participants[0].wake_socket.as_ref().map(|kept| kept.socket.as_str());
    assert_eq!(socket, Some("/tmp/cc-socks/a.sock"));
    let written = serde_json::to_value(&saved).unwrap();
    assert!(written["participants"][0].get("inbox").is_none(), "{written}");
    assert_eq!(written["participants"][0]["wake_socket"]["inode"], 1);
}

#[test]
fn state_written_before_unsent_rings_loads_without_them() {
    let saved: Saved = serde_json::from_value(serde_json::json!({
        "participants": [
            { "name": "p1", "pane": "p1", "cursors": { "g": 2 }, "woken": ["g"] },
        ],
        "groups": [],
    }))
    .expect("preexisting message state");
    assert!(saved.participants[0].woken.contains("g"));
    assert!(saved.participants[0].unsent_rings.is_empty());
}

#[test]
fn zeno_makes_a_group_of_others_and_is_held_to_no_membership() {
    let mut service = Messaging::new(Memory::default());
    for name in ["a", "b"] {
        service.join(&session(name), Some(name), Some("lobby"), &Everyone, 1).unwrap();
    }
    let zeno = Caller { elsewhere: Some(ZENO.to_string()), ..Caller::default() };
    let names = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let closed = Policy { membership: names(&["a"]), ..Policy::default() };
    let members = names(&["a", "b"]);
    let policy = Some(closed.clone());
    service.group_new(&zeno, "g", policy, &members, &[], &Everyone, 2).unwrap();
    let made = service.groups().into_iter().find(|group| group.name == "g").unwrap();
    assert_eq!((made.members, made.policy), (members, closed.clone()));

    let nobodys = Policy { membership: Vec::new(), ..closed };
    let refused = service.group_set(&session("b"), "g", nobodys.clone(), &Everyone, 3);
    assert!(matches!(refused, Err(Refusal::NotPermitted { .. })), "{refused:?}");
    service.group_set(&zeno, "g", nobodys, &Everyone, 3).unwrap();
    service.pause(&zeno, "g", &Everyone, 4).unwrap();
    assert!(!service.resume(&zeno, "g", &Everyone, 5).unwrap().already);
    assert!(service.resume(&zeno, "g", &Everyone, 6).unwrap().already);
    service.group_delete(&zeno, "g", &Everyone).unwrap();
    assert!(service.deleted("g"));
}

#[test]
fn a_member_nobody_has_the_name_of_leaves_a_group_unmade_or_as_it_was() {
    let mut service = Messaging::new(Memory::default());
    for name in ["a", "b"] {
        service.join(&session(name), Some(name), Some("lobby"), &Everyone, 1).unwrap();
    }
    let names = ["b".to_string(), "nobody".to_string()];
    let maker = session("a");
    let refused = service.group_new(&maker, "g", None, &names, &[], &Everyone, 2);
    assert!(matches!(refused, Err(Refusal::NoSuchParticipant { .. })), "{refused:?}");
    assert_eq!(service.policy("g"), None);

    service.group_new(&maker, "g", None, &[], &[], &Everyone, 3).unwrap();
    let refused = service.group_members(&maker, "g", &names, &[], &[], &Everyone, 4);
    assert!(matches!(refused, Err(Refusal::NoSuchParticipant { .. })), "{refused:?}");
    let held = service.groups().into_iter().find(|group| group.name == "g").unwrap();
    assert_eq!(held.members, ["a"]);
}
