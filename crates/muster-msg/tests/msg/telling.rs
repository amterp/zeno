//! What Muster tells one participant about another (MIP-7): a helper's maker that its helper
//! needs it, and the human that a maker closed with its helpers still running. Which group it
//! lands in, who it reaches, and whether a helper has posted to its maker.

use muster_msg::{
    Answering, BannerAnswer, Caller, Draft, HUMAN, MUSTER, Memory, Messaging, MusterPost,
    Operation, Participant, Presence, Raised, Refusal, What,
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

/// With no group between them, Muster makes the one a post from the helper to its maker would,
/// named for what the two panes are called, and wakes only the maker.
#[test]
fn a_maker_is_told_in_a_group_made_for_the_two_when_they_share_none() {
    let mut messaging = Messaging::new(Memory::default());
    let posted = messaging
        .tell_as_muster("p1", "p2", None, &MusterPost::new("maple is blocked"), &Open, 10)
        .unwrap();
    assert_eq!(posted.author, MUSTER);
    assert_eq!(posted.group, "integrator+maple");
    assert_eq!(members(&messaging, "integrator+maple"), ["p1", "p2"]);
    let reached: Vec<&str> = posted.reached.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(reached, ["p1"]);
}

#[test]
fn a_local_plugin_notice_uses_its_delivery_key_after_the_log_is_restored() {
    let mut messaging = Messaging::new(Memory::default());
    let mut post = MusterPost {
        via_plugin: Some("helpers".into()),
        operation: Some(Operation { client: "helpers".into(), id: "dialog".into(), asked: 11 }),
        ..MusterPost::new("maple is blocked")
    };
    let first = messaging.tell_as_muster("p1", "p2", None, &post, &Open, 10).unwrap();
    let store = messaging.store();
    let mut restored = Messaging::restore(
        Memory::default(),
        store.saved.clone().expect("the log's participants were saved"),
        store.logs(),
    );

    let repeated = restored.tell_as_muster("p1", "p2", None, &post, &Open, 20).unwrap();
    assert_eq!((repeated.group, repeated.seq), (first.group, first.seq));
    assert!(repeated.already && repeated.wakes.is_empty());

    post.operation.as_mut().unwrap().asked = 12;
    assert_eq!(
        restored.tell_as_muster("p1", "p2", None, &post, &Open, 30),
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
            .tell_as_muster("p1", "p2", None, &MusterPost::new("maple is blocked"), &Open, 20)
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

/// What Muster tells one agent alone lands in a group of that agent alone, named for it, and
/// stays out of every group it shares with anybody; the next notice goes in the same group.
#[test]
fn an_agent_told_alone_is_told_in_a_group_of_its_own() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    join(&mut messaging, "p2", "crew");
    let told = |messaging: &mut Messaging<Memory>, now| {
        messaging
            .tell_alone_as_muster("p2", &MusterPost::new("the wait is over"), &Open, now)
            .unwrap()
    };
    let posted = told(&mut messaging, 40);
    assert_eq!((posted.author.as_str(), posted.group.as_str()), (MUSTER, "maple"));
    assert_eq!(members(&messaging, "maple"), ["maple"]);
    assert_eq!(posted.wakes.len(), 1, "maple is woken: {:?}", posted.wakes);
    assert_eq!(told(&mut messaging, 50).group, "maple", "and that group from then on");
}

/// The human is told about a maker that closed before it ever took part in a conversation, by
/// what the maker was called.
#[test]
fn the_human_is_told_about_a_closed_pane_by_what_it_was_called() {
    let mut messaging = Messaging::new(Memory::default());
    let body = "integrator closed; 2 of its helpers are still running";
    let posted = messaging
        .tell_as_muster(HUMAN, "p9", Some("integrator"), &MusterPost::new(body), &Open, 30)
        .unwrap();
    assert_eq!(posted.group, "@human+integrator");
    assert_eq!(posted.wakes.len(), 1, "the human is woken: {:?}", posted.wakes);
    let log = messaging.log("@human+integrator", 0).unwrap();
    assert!(
        log.iter()
            .any(|entry| matches!(&entry.what, What::Message { author, .. } if author == MUSTER))
    );
}

/// A helper is asked for work by a message for it posted since a moment: addressed to it, or to
/// nobody in a group that rings it. Not by one for somebody else, its own post, or Muster's.
#[test]
fn a_message_for_the_helper_asks_it_for_work_and_its_own_or_musters_do_not() {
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
        .tell_as_muster("p2", "p1", Some("integrator"), &MusterPost::new("a notice"), &Open, 60)
        .unwrap();
    assert!(!messaging.asked_since("p2", 0), "Muster's notice");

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

/// What Muster tells a maker about its helper does not hold the helper's next post, since the
/// helper needs nothing in it before reporting. What Muster tells the helper itself still does.
#[test]
fn a_notice_to_the_maker_holds_no_post_of_the_helpers_and_one_to_the_helper_does() {
    let mut messaging = Messaging::new(Memory::default());
    let told = messaging
        .tell_as_muster("p1", "p2", None, &MusterPost::new("maple is blocked"), &Open, 10)
        .unwrap();
    let to_maker = vec!["p1".to_string()];
    messaging.post(&in_pane("p2"), Some(&told.group), &to_maker, "my report", &Open, 20).unwrap();

    messaging
        .tell_as_muster("p2", "p1", None, &MusterPost::new("integrator is waiting"), &Open, 30)
        .unwrap();
    let refused = messaging.post(&in_pane("p2"), Some(&told.group), &to_maker, "again", &Open, 40);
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
    let banner = MusterPost {
        answers: vec!["Close it".into(), "Raise the limit".into()],
        raised: Some(raised.clone()),
        ..MusterPost::new("maple is over its limit")
    };
    let asked = messaging.tell_as_muster(HUMAN, "p2", Some("maple"), &banner, &Open, 10).unwrap();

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
    let banner = MusterPost {
        answers: vec!["Yes".into(), "No".into()],
        raised: Some(raised),
        ..MusterPost::new("Go on?")
    };
    let asked = messaging.post_as_muster("g", vec![HUMAN.to_string()], &banner, &Open, 10).unwrap();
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
