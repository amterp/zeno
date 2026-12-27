//! What Zeno tells one participant about another (MIP-7, Fencil:
//! helper-notices-to-parent-and-escalation): a helper's parent that its helper
//! needs it, and the human that a parent closed with its helpers still running. Which group it
//! lands in, who it reaches, and whether a helper has posted to its parent.

use zeno_msg::{
    Answering, BannerAnswer, Caller, Closer, Draft, HUMAN, Memory, Messaging, Operation,
    Participant, Presence, Raised, Refusal, Saved, What, ZENO, ZenoPost,
};

/// `p1` is the integrator and `p2` its helper maple, each with an agent in it; `p3` is critic.
/// Any other pane is closed.
struct Open;

impl Open {
    fn called(pane: &str) -> Option<&'static str> {
        match pane {
            "p1" => Some("integrator"),
            "p2" => Some("maple"),
            "p3" => Some("critic"),
            _ => None,
        }
    }
}

impl Presence for Open {
    fn alive(&self, participant: &Participant) -> bool {
        participant.pane.as_deref().and_then(Open::called).is_some()
    }

    fn agent_in(&self, pane: &str) -> bool {
        Open::called(pane).is_some()
    }

    fn name_of(&self, pane: &str) -> Option<String> {
        Open::called(pane).map(str::to_string)
    }

    fn attended(&self) -> bool {
        true
    }
}

fn in_pane(pane: &str) -> Caller {
    Caller { pane: Some(pane.to_string()), ..Caller::default() }
}

fn join(messaging: &mut Messaging<Memory>, pane: &str, group: &str) {
    let name = Open::called(pane).unwrap();
    messaging.join(&in_pane(pane), Some(name), Some(group), &Open, 1).unwrap();
}

fn members(messaging: &Messaging<Memory>, group: &str) -> Vec<String> {
    let found = messaging.groups().into_iter().find(|summary| summary.name == group);
    found.map(|summary| summary.members).unwrap_or_default()
}

/// With no group between them, Zeno makes the one a post from the helper to its parent would,
/// named for what the two panes are called, and wakes only the parent.
#[test]
fn a_parent_is_told_in_a_group_made_for_the_two_when_they_share_none() {
    let mut messaging = Messaging::new(Memory::default());
    let posted = messaging
        .tell_as_zeno("p1", "p2", None, &ZenoPost::new("maple is blocked"), &Open, 10)
        .unwrap();
    assert_eq!(posted.author, ZENO);
    assert_eq!(posted.group, "integrator+maple");
    assert_eq!(members(&messaging, "integrator+maple"), ["p1", "p2"]);
    let reached: Vec<&str> = posted.reached.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(reached, ["p1"]);
}

#[test]
fn a_local_plugin_notice_uses_its_delivery_key_after_the_log_is_restored() {
    let mut messaging = Messaging::new(Memory::default());
    let mut post = ZenoPost {
        via_plugin: Some("helpers".into()),
        operation: Some(Operation { client: "helpers".into(), id: "dialog".into(), asked: 11 }),
        ..ZenoPost::new("maple is blocked")
    };
    let first = messaging.tell_as_zeno("p1", "p2", None, &post, &Open, 10).unwrap();
    let store = messaging.store();
    let mut restored = Messaging::restore(
        Memory::default(),
        store.saved.clone().expect("the log's participants were saved"),
        store.logs(),
    );

    let repeated = restored.tell_as_zeno("p1", "p2", None, &post, &Open, 20).unwrap();
    assert_eq!((repeated.group, repeated.seq), (first.group, first.seq));
    assert!(repeated.already && repeated.wakes.is_empty());

    post.operation.as_mut().unwrap().asked = 12;
    assert_eq!(
        restored.tell_as_zeno("p1", "p2", None, &post, &Open, 30),
        Err(Refusal::OperationReused { id: "dialog".into() }),
    );
}

/// A group of exactly the two is taken over any larger group they share; one larger group
/// shared alone is taken as it is; and several, none of them the two's own, make the two a group.
#[test]
fn a_notice_goes_to_the_twos_own_group_then_the_one_they_share_then_a_new_pair() {
    let mut messaging = Messaging::new(Memory::default());
    for pane in ["p1", "p2", "p3"] {
        join(&mut messaging, pane, "crew");
    }
    let told = |messaging: &mut Messaging<Memory>| {
        messaging
            .tell_as_zeno("p1", "p2", None, &ZenoPost::new("maple is blocked"), &Open, 20)
            .unwrap()
            .group
    };
    assert_eq!(told(&mut messaging), "crew", "the one group the two share");

    for pane in ["p1", "p2", "p3"] {
        join(&mut messaging, pane, "review");
    }
    assert_eq!(told(&mut messaging), "integrator+maple", "two councils, so a group of their own");
    assert_eq!(told(&mut messaging), "integrator+maple", "and that group from then on");
}

/// A notice about a pane its recipient has since closed no longer wakes the recipient, which
/// acted on that pane already: the wake waiting for it is forgotten, and the notice is left to be
/// read. A notice about the pane posted after the close, as once it has reopened, wakes it again.
#[test]
fn a_notice_about_a_pane_its_recipient_closed_wakes_it_for_nothing() {
    let mut messaging = Messaging::new(Memory::default());
    let notice = ZenoPost::new("maple went idle without posting");
    let told = messaging.tell_as_zeno("p1", "p2", None, &notice, &Open, 10).unwrap();
    assert!(messaging.woken_for("p1", &told.group), "told before the close");

    messaging.pane_closed("p2", None, Closer::Asked("p1"), 20).unwrap();
    assert!(!messaging.woken_for("p1", &told.group), "still woken for a pane it closed");
    assert!(messaging.watched().is_empty(), "watched for going idle: {:?}", messaging.watched());
    let read = messaging.read(&in_pane("p1"), None, &Open).unwrap();
    let bodies: Vec<&str> = read
        .groups
        .iter()
        .flat_map(|(_, entries)| entries)
        .filter_map(|entry| match &entry.what {
            What::Message { body, .. } => Some(body.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies, ["maple went idle without posting"], "left to be read");

    // Reopened, and closed again by nobody: the close it asked for still counts.
    messaging.pane_closed("p2", None, Closer::Nobody, 25).unwrap();
    assert_eq!(messaging.agent_found("p1", &Open), [], "rung again for what it closed");

    let again = messaging.tell_as_zeno("p1", "p2", None, &notice, &Open, 30).unwrap();
    assert_eq!(again.wakes.len(), 1, "a notice since the close: {:?}", again.wakes);
    assert!(messaging.woken_for("p1", &again.group));
}

/// Which panes' next agents are owed a wake is taken as another daemon says it, `None` being a
/// daemon that does not say: then it is each closed pane somebody left unread messages in.
#[test]
fn the_panes_owed_a_wake_are_taken_as_told_and_worked_out_when_not_told() {
    use std::collections::BTreeSet;
    let mut messaging = Messaging::new(Memory::default());
    let notice = ZenoPost::new("the build is red");
    messaging.tell_as_zeno("p1", "p3", None, &notice, &Open, 10).unwrap();
    messaging.tell_as_zeno("p2", "p3", None, &notice, &Open, 20).unwrap();
    let owed = |panes: &[&str]| panes.iter().map(ToString::to_string).collect::<BTreeSet<_>>();

    messaging.adopt_missed(None, |pane| pane != "p2");
    assert_eq!(messaging.missed(), &owed(&["p2"]), "p1 is open, so its agent is found anyway");
    messaging.adopt_missed(Some(BTreeSet::new()), |_| false);
    assert_eq!(messaging.missed(), &owed(&[]), "told that nobody is owed a wake");
    messaging.adopt_missed(Some(owed(&["p9"])), |_| false);
    assert_eq!(messaging.missed(), &owed(&["p9"]));
}

/// Only the recipient's own asking says it knows: a notice about a pane somebody else closed,
/// one a person closed though its host takes the recipient for the closer, or one that exited
/// by itself, still wakes it, and so does what the pane's agent posted itself.
#[test]
fn a_notice_about_a_pane_another_closed_still_wakes_its_recipient() {
    let notice = ZenoPost::new("maple went idle without posting");
    for (closer, why) in [
        (Closer::Asked("p3"), "closed by critic"),
        (Closer::TakenAs("p1"), "closed by a person"),
        (Closer::Nobody, "exited by itself"),
    ] {
        let mut messaging = Messaging::new(Memory::default());
        let told = messaging.tell_as_zeno("p1", "p2", None, &notice, &Open, 10).unwrap();
        messaging.pane_closed("p2", None, closer, 20).unwrap();
        assert!(messaging.woken_for("p1", &told.group), "{why}");
    }

    let mut messaging = Messaging::new(Memory::default());
    let told = messaging.tell_as_zeno("p1", "p2", None, &notice, &Open, 10).unwrap();
    let to_parent = vec!["p1".to_string()];
    messaging.post(&in_pane("p2"), Some(&told.group), &to_parent, "my report", &Open, 15).unwrap();
    messaging.pane_closed("p2", None, Closer::Asked("p1"), 20).unwrap();
    assert!(messaging.woken_for("p1", &told.group), "the helper's own report is still unread");
}

/// A wake queued for Zeno's notice about a pane, when the pane's agent then posted in the
/// same group, is brought up to date once its recipient closes the pane: it rings for the
/// report alone, and for nothing once that is read.
#[test]
fn a_queued_wake_is_brought_up_to_date_with_what_still_wakes_its_agent() {
    let mut messaging = Messaging::new(Memory::default());
    let notice = ZenoPost::new("maple went idle without posting");
    let told = messaging.tell_as_zeno("p1", "p2", None, &notice, &Open, 10).unwrap();
    let queued = told.wakes[0].clone();
    let to_parent = vec!["p1".to_string()];
    messaging.post(&in_pane("p2"), Some(&told.group), &to_parent, "my report", &Open, 15).unwrap();
    messaging.pane_closed("p2", None, Closer::Asked("p1"), 20).unwrap();

    let now = messaging.brought_up_to_date(&queued).expect("the report still wakes it");
    assert_eq!((now.notice.first, now.notice.count), (queued.notice.last + 1, 1), "{now:?}");
    assert_eq!(now.notice.from, ["maple"]);
    messaging.read(&in_pane("p1"), None, &Open).unwrap();
    assert_eq!(messaging.brought_up_to_date(&queued), None);
}

/// What Zeno tells one agent alone lands in a group of that agent alone, named for it, and
/// stays out of every group it shares with anybody; the next notice goes in the same group.
#[test]
fn an_agent_told_alone_is_told_in_a_group_of_its_own() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    join(&mut messaging, "p2", "crew");
    let told = |messaging: &mut Messaging<Memory>, now| {
        messaging.tell_alone_as_zeno("p2", &ZenoPost::new("the wait is over"), &Open, now).unwrap()
    };
    let posted = told(&mut messaging, 40);
    assert_eq!((posted.author.as_str(), posted.group.as_str()), (ZENO, "maple"));
    assert_eq!(members(&messaging, "maple"), ["maple"]);
    assert_eq!(posted.wakes.len(), 1, "maple is woken: {:?}", posted.wakes);
    assert_eq!(told(&mut messaging, 50).group, "maple", "and that group from then on");
}

/// The human is told about a parent that closed before it ever took part in a conversation, by
/// what the parent was called.
#[test]
fn the_human_is_told_about_a_closed_pane_by_what_it_was_called() {
    let mut messaging = Messaging::new(Memory::default());
    let body = "integrator closed; 2 of its helpers are still running";
    let posted = messaging
        .tell_as_zeno(HUMAN, "p9", Some("integrator"), &ZenoPost::new(body), &Open, 30)
        .unwrap();
    assert_eq!(posted.group, "@human+integrator");
    assert_eq!(posted.wakes.len(), 1, "the human is woken: {:?}", posted.wakes);
    let log = messaging.log("@human+integrator", 0).unwrap();
    assert!(
        log.iter()
            .any(|entry| matches!(&entry.what, What::Message { author, .. } if author == ZENO))
    );
}

/// A helper is asked for work by a message for it posted since a moment: addressed to it, or to
/// nobody in a group that rings it. Not by one for somebody else, its own post, or Zeno's.
#[test]
fn a_message_for_the_helper_asks_it_for_work_and_its_own_or_zenos_do_not() {
    let mut messaging = Messaging::new(Memory::default());
    for pane in ["p1", "p2", "p3"] {
        join(&mut messaging, pane, "crew");
    }
    let to = |name: &str| vec![name.to_string()];
    messaging.post(&in_pane("p1"), Some("crew"), &to("critic"), "for critic", &Open, 40).unwrap();
    assert!(!messaging.asked_since("p2", 0), "for somebody else");

    assert_eq!(messaging.last_post_by("p2"), None, "nothing posted yet");
    messaging.read(&in_pane("p2"), None, &Open).ok();
    messaging.post(&in_pane("p2"), Some("crew"), &to("critic"), "aside", &Open, 45).unwrap();
    assert_eq!(messaging.last_post_by("p2"), Some(45), "a post to anybody");
    messaging.read(&in_pane("p2"), None, &Open).ok();
    messaging.post(&in_pane("p2"), Some("crew"), &to("integrator"), "report", &Open, 50).unwrap();
    assert!(!messaging.asked_since("p2", 0), "its own post");

    messaging
        .tell_as_zeno("p2", "p1", Some("integrator"), &ZenoPost::new("a notice"), &Open, 60)
        .unwrap();
    assert!(!messaging.asked_since("p2", 0), "Zeno's notice");

    messaging.read(&in_pane("p1"), None, &Open).ok();
    messaging.post(&in_pane("p1"), Some("crew"), &to("maple"), "a brief", &Open, 70).unwrap();
    assert!(messaging.asked_since("p2", 60), "addressed to it");
    assert!(!messaging.asked_since("p2", 70), "not since it was posted");

    messaging.read(&in_pane("p3"), None, &Open).ok();
    messaging.post(&in_pane("p3"), Some("crew"), &[], "everyone", &Open, 80).unwrap();
    assert!(messaging.asked_since("p2", 70), "unaddressed in a group that rings it");
}

/// A message its author marked as wanting no reply, as "stand by" is, asks its helper for no
/// work, though it still reaches it.
#[test]
fn a_message_wanting_no_reply_asks_for_no_work() {
    let mut messaging = Messaging::new(Memory::default());
    for pane in ["p1", "p2"] {
        join(&mut messaging, pane, "crew");
    }
    let to = vec!["maple".to_string()];
    let draft = Draft {
        group: Some("crew"),
        to: &to,
        body: "stand by",
        no_reply: true,
        ..Draft::default()
    };
    let posted = messaging.post_draft(&in_pane("p1"), &draft, &Open, 70).unwrap();
    assert_eq!(posted.wakes.len(), 1, "it still wakes the helper: {:?}", posted.wakes);
    assert!(!messaging.asked_since("p2", 60), "it asked for no reply");
}

/// What Zeno tells a parent about its helper does not hold the helper's next post, since the
/// helper needs nothing in it before reporting. What Zeno tells the helper itself still does.
#[test]
fn a_notice_to_the_parent_holds_no_post_of_the_helpers_and_one_to_the_helper_does() {
    let mut messaging = Messaging::new(Memory::default());
    let told = messaging
        .tell_as_zeno("p1", "p2", None, &ZenoPost::new("maple is blocked"), &Open, 10)
        .unwrap();
    let to_parent = vec!["p1".to_string()];
    messaging.post(&in_pane("p2"), Some(&told.group), &to_parent, "my report", &Open, 20).unwrap();

    messaging
        .tell_as_zeno("p2", "p1", None, &ZenoPost::new("integrator is waiting"), &Open, 30)
        .unwrap();
    let refused = messaging.post(&in_pane("p2"), Some(&told.group), &to_parent, "again", &Open, 40);
    assert_eq!(refused.unwrap_err(), Refusal::Unread { group: told.group, count: 1 });
}

/// The person's answer to a banner a plugin raised rings nobody, and the group's home hands it
/// on once and keeps it for the plugin to ask for again, with what the banner was raised with.
#[test]
fn the_persons_answer_to_a_raised_banner_rings_nobody_and_is_kept_for_its_plugin() {
    let mut messaging = Messaging::new(Memory::default());
    let raised = Raised {
        plugin: "budget".into(),
        operation: "over:p2".into(),
        pane: Some("p2".into()),
        data_json: r#"{"limit":3}"#.into(),
        ..Raised::default()
    };
    let banner = ZenoPost {
        answers: vec!["Close it".into(), "Raise the limit".into()],
        raised: Some(raised.clone()),
        ..ZenoPost::new("maple is over its limit")
    };
    let asked = messaging.tell_as_zeno(HUMAN, "p2", Some("maple"), &banner, &Open, 10).unwrap();

    let human = Caller::default();
    let answering = Answering { question: asked.seq, answer: "Close it".into() };
    let draft = Draft {
        group: Some(&asked.group),
        body: "Answer: Close it",
        answering: Some(&answering),
        ..Draft::default()
    };
    let answered = messaging.post_draft(&human, &draft, &Open, 20).unwrap();
    assert!(answered.wakes.is_empty() && answered.reached.is_empty(), "{answered:?}");

    let answer = BannerAnswer {
        raised,
        group: asked.group.clone(),
        question: asked.seq,
        entry: answered.seq,
        answer: Some("Close it".into()),
        reply: None,
    };
    assert_eq!(messaging.take_banner_answers(), std::slice::from_ref(&answer));
    assert!(messaging.take_banner_answers().is_empty(), "handed on once");
    assert_eq!(messaging.banner_answers_raised_from(None, Some("budget")), [answer]);
    assert!(messaging.banner_answers_raised_from(None, Some("stalls")).is_empty());
}

/// A plugin acts on the answer to its banner as the person's own, so an agent may not give one in
/// their name. The question is left for the person to answer.
#[test]
fn an_agents_answer_as_the_person_to_a_raised_banner_is_refused() {
    let mut messaging = Messaging::new(Memory::default());
    let raised = Raised { plugin: "budget".into(), operation: "over".into(), ..Raised::default() };
    let banner = ZenoPost {
        answers: vec!["Close it".into(), "Raise the limit".into()],
        raised: Some(raised),
        ..ZenoPost::new("maple is over its limit")
    };
    let asked = messaging.tell_as_zeno(HUMAN, "p2", Some("maple"), &banner, &Open, 10).unwrap();
    let mut answer = |caller: &Caller, answer: &str| {
        let answering = Answering { question: asked.seq, answer: answer.into() };
        let draft = Draft {
            group: Some(&asked.group),
            body: "Answer: go ahead",
            answering: Some(&answering),
            ..Draft::default()
        };
        messaging.post_draft(caller, &draft, &Open, 20)
    };

    let agent = Caller { as_name: Some(HUMAN.to_string()), ..in_pane("p2") };
    let refused = Refusal::NotAskedOf {
        name: "p2".to_string(),
        group: asked.group.clone(),
        question: asked.seq,
    };
    for picked in ["Close it", ""] {
        assert_eq!(answer(&agent, picked).unwrap_err(), refused, "picking {picked:?}");
    }
    let persons = answer(&Caller::default(), "Raise the limit").unwrap();
    let heard = messaging.take_banner_answers();
    let heard: Vec<_> = heard.iter().map(|heard| (heard.entry, heard.answer.as_deref())).collect();
    assert_eq!(heard, [(persons.seq, Some("Raise the limit"))]);
}

/// A log kept from before an agent's answer to a banner was refused can hold one. Its plugin, which
/// asks again for what it has not acted on, is not told of it.
#[test]
fn an_agents_answer_a_log_already_holds_is_not_the_plugins_to_act_on() {
    let mut messaging = Messaging::new(Memory::default());
    let raised = Raised { plugin: "budget".into(), operation: "over".into(), ..Raised::default() };
    let banner = ZenoPost {
        answers: vec!["Yes".into(), "No".into()],
        raised: Some(raised),
        ..ZenoPost::new("Go on?")
    };
    let asked = messaging.tell_as_zeno(HUMAN, "p2", Some("maple"), &banner, &Open, 10).unwrap();
    let answering = Answering { question: asked.seq, answer: "Yes".into() };
    let draft = Draft {
        group: Some(&asked.group),
        body: "Answer: Yes",
        answering: Some(&answering),
        ..Draft::default()
    };
    messaging.post_draft(&Caller::default(), &draft, &Open, 20).unwrap();
    let restored = |logs| Messaging::restore(Memory::default(), Saved::default(), logs);
    let mut logs = messaging.store().logs();
    let heard = |messaging: &Messaging<Memory>| messaging.banner_answers_raised_from(None, None);
    assert_eq!(heard(&restored(logs.clone())).len(), 1, "the person's");

    for entry in logs.values_mut().flat_map(|log| &mut log.entries) {
        if let What::Message { answering: Some(_), via_pane, .. } = &mut entry.what {
            *via_pane = Some("p2".into());
        }
    }
    assert_eq!(heard(&restored(logs)), []);
}

/// A resume wakes each member for what it has unread. The person's answer to a banner is for
/// the plugin that raised it, so it is nothing a member is woken for, then or later.
#[test]
fn the_persons_answer_to_a_banner_wakes_nobody_when_its_paused_group_resumes() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "g");
    join(&mut messaging, "p3", "g");
    let human = Caller::default();
    messaging.join(&human, None, Some("g"), &Open, 1).unwrap();
    let raised = Raised { plugin: "budget".into(), operation: "over".into(), ..Raised::default() };
    let banner = ZenoPost {
        answers: vec!["Yes".into(), "No".into()],
        raised: Some(raised),
        ..ZenoPost::new("Go on?")
    };
    let asked = messaging.post_as_zeno("g", vec![HUMAN.to_string()], &banner, &Open, 10).unwrap();
    messaging.pause(&in_pane("p1"), "g", &Open, 20).unwrap();

    let answering = Answering { question: asked.seq, answer: "Yes".into() };
    let draft = Draft {
        group: Some("g"),
        body: "Answer: Yes",
        answering: Some(&answering),
        ..Draft::default()
    };
    let answered = messaging.post_draft(&human, &draft, &Open, 30).unwrap();
    assert!(answered.wakes.is_empty() && answered.reached.is_empty(), "{answered:?}");

    let resumed = messaging.resume(&human, "g", &Open, 40).unwrap();
    assert!(resumed.wakes.is_empty() && resumed.reached.is_empty(), "{resumed:?}");
    assert!(messaging.holding().is_empty(), "the answer holds nobody up");
}

/// A conversation and the first post in it are one append, so a store that fails keeps neither.
/// The group is then as if nobody had posted, and the same post makes it later.
#[test]
fn a_post_the_store_refuses_leaves_no_conversation_made_for_it() {
    type Post = fn(&mut Messaging<Memory>) -> Result<zeno_msg::Posted, Refusal>;
    let posts: [(&str, Post); 4] = [
        ("post", |messaging| {
            messaging.post(&in_pane("p1"), None, &["p2".to_string()], "hello", &Open, 10)
        }),
        ("between", |messaging| {
            let pair = ["p1".to_string(), "p2".to_string()];
            let (post, to) = (ZenoPost::new("hello"), &pair[..1]);
            messaging.post_between_as_zeno(&pair, to, &post, &Open, 10)
        }),
        ("about", |messaging| {
            messaging.tell_as_zeno("p1", "p2", None, &ZenoPost::new("hello"), &Open, 10)
        }),
        ("alone", |messaging| {
            messaging.tell_alone_as_zeno("p2", &ZenoPost::new("hello"), &Open, 10)
        }),
    ];
    for (what, post) in posts {
        let mut messaging = Messaging::new(Memory::default());
        for failing_after in [0, 1] {
            messaging.store_mut().failing_after = Some(failing_after);
            let posted = post(&mut messaging);
            assert_eq!(posted.is_ok(), failing_after == 1, "{what}: {posted:?}");
            let kept = messaging.store().appended.len();
            assert_eq!(messaging.groups().len(), failing_after, "{what}");
            let log =
                messaging.groups().first().map(|group| messaging.log(&group.name, 0).unwrap());
            assert_eq!(log.map_or(0, |log| log.len()), kept, "{what}: the store has what it has");
        }
        let pane = messaging.participant("p2").expect("made as it was addressed");
        assert_eq!(pane.cursors.len(), 1, "{what}");
    }
}

/// One of a pair left their group. A post that would bring it back and is refused leaves it out.
#[test]
fn a_refused_post_brings_nobody_back_into_a_conversation() {
    let mut messaging = Messaging::new(Memory::default());
    let post = |messaging: &mut Messaging<Memory>| {
        messaging.post(&in_pane("p1"), None, &["p2".to_string()], "hello", &Open, 10)
    };
    let group = post(&mut messaging).unwrap().group;
    messaging.leave(&in_pane("p2"), Some(&group), &Open, 11).unwrap();
    let (log, left) = (messaging.log(&group, 0).unwrap().len(), members(&messaging, &group));
    messaging.store_mut().failing_appends = true;
    assert!(matches!(post(&mut messaging), Err(Refusal::Store { .. })));
    assert_eq!(members(&messaging, &group), left);
    assert_eq!(messaging.log(&group, 0).unwrap().len(), log);
    messaging.store_mut().failing_appends = false;
    post(&mut messaging).unwrap();
    assert_eq!(members(&messaging, &group).len(), 2);
}
