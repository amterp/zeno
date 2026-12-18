//! Posting and acknowledging through the API (MIP-10, sections 5 and 7; Fencil:
//! public-api-outcomes-idempotency-and-ack): a program posts as the
//! human under an operation id, so asking again never posts twice, and acknowledges only the
//! messages it showed. A control connection stands in for the desk.

use crate::attention::{DONE, join, msg, named, the_human, until_event};
use crate::support::*;
use proto::msg_request::{self, Request as Asked};

/// A program called `lookout`, as the phone client's server would be.
fn lookout(daemon: &Daemon) -> Api {
    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    Api::connect_as(daemon.socket_path(), client)
}

/// The human and `a` in `g`.
fn crew(daemon: &Daemon) -> Control {
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &named("a"), "a", "g");
    control
}

fn post_as_human(id: &str, body: &str) -> api::NewPost {
    api::NewPost {
        operation: id.to_string(),
        group: "g".to_string(),
        to: vec!["a".to_string()],
        body: body.to_string(),
        ..api::NewPost::default()
    }
}

/// The number `poster` posted `post` as, in `g`.
fn posted_by(control: &mut Control, poster: &msg_request::Caller, post: msg_request::Post) -> u64 {
    let answered = expect(control, msg(poster, Asked::Post(post)), DONE).answer;
    match answered.detail {
        Some(proto::answer::Detail::Msg(proto::MsgAnswer {
            answer: Some(proto::msg_answer::Answer::Posted(answer)),
            ..
        })) => answer.seq,
        other => panic!("a post answered with {other:?}"),
    }
}

/// `a`'s question to the human in `g`, by its number, once `a` has read what it was sent.
fn a_question(control: &mut Control) -> u64 {
    let read =
        Asked::Read(msg_request::Read { group: Some("g".to_string()), ..Default::default() });
    expect(control, msg(&named("a"), read), DONE);
    let post = msg_request::Post {
        group: Some("g".to_string()),
        to: vec!["@human".to_string()],
        body: "Ship it?".to_string(),
        options: vec!["Yes".to_string(), "No".to_string()],
        ..Default::default()
    };
    posted_by(control, &named("a"), post)
}

fn for_the_human(control: &mut Control, body: &str) -> u64 {
    let post = msg_request::Post {
        group: Some("g".to_string()),
        to: vec!["@human".to_string()],
        body: body.to_string(),
        ..Default::default()
    };
    posted_by(control, &named("a"), post)
}

/// Every message in `g`, as `(number, author, via)`.
fn messages(control: &mut Control) -> Vec<(u64, String, Option<String>)> {
    let kept = kept(control).into_iter();
    kept.map(|(number, message)| (number, message.author, message.via)).collect()
}

/// Every message in `g`, with its number.
fn kept(control: &mut Control) -> Vec<(u64, proto::msg_answer::Message)> {
    let log = Asked::Log(msg_request::Log { group: "g".to_string(), ..Default::default() });
    let answered = expect(control, msg(&named("a"), log), DONE).answer;
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(proto::msg_answer::Answer::Entries(entries)),
        ..
    })) = answered.detail
    else {
        panic!("a log answered with {:?}", answered.detail)
    };
    let entries = entries.groups.into_iter().flat_map(|group| group.entries);
    entries
        .filter_map(|entry| match entry.what {
            Some(proto::msg_answer::entry::What::Post(message)) => Some((entry.number, message)),
            _ => None,
        })
        .collect()
}

/// What waits for the human in `g` at the desk: `(count, first)`.
fn at_the_desk(control: &mut Control) -> (u64, u64) {
    let held = snapshot(control);
    let notice = held.human.iter().find(|notice| notice.group == "g").expect("the human is in g");
    (notice.count, notice.first)
}

#[test]
fn a_post_keeps_its_delivery_when_the_policy_changes() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    let set = |delivery: proto::Delivery| {
        Asked::GroupSet(msg_request::GroupSet {
            group: "g".to_string(),
            policy: Some(msg_request::Policy {
                ring: [("*".to_string(), msg_request::Names { names: vec!["*".to_string()] })]
                    .into_iter()
                    .collect(),
                allow: [("*".to_string(), msg_request::Names { names: vec!["*".to_string()] })]
                    .into_iter()
                    .collect(),
                membership: vec!["*".to_string()],
                may_override: Some(msg_request::Names { names: vec!["a".to_string()] }),
                delivery: Some(delivery.into()),
            }),
            ..Default::default()
        })
    };
    expect(&mut control, msg(&the_human(), set(proto::Delivery::WhenIdle)), DONE);

    let denied = program.ask(post(api::NewPost {
        delivery: api::Delivery::Now.into(),
        ..post_as_human("denied", "before idle")
    }));
    assert_eq!(denied.answer.refusal(), api::Refusal::Policy, "{:?}", denied.answer);

    let kept = program.ask(post(api::NewPost {
        delivery: api::Delivery::Now.into(),
        r#as: "a".to_string(),
        to: vec!["@human".to_string()],
        ..post_as_human("allowed", "before idle")
    }));
    assert_eq!(kept.outcome(), api::Outcome::Done, "{:?}", kept.answer);
    let number = kept.posted().number;
    expect(&mut control, msg(&the_human(), set(proto::Delivery::Now)), DONE);

    let page = program.ask(history("g", 0, 0));
    let entry = page.page().entries.iter().find(|entry| entry.number == number).unwrap();
    let Some(api::entry::What::Post(held)) = &entry.what else { panic!("{entry:?}") };
    assert_eq!(held.delivery(), api::Delivery::Now);
    assert_eq!(held.r#override, Some(true));
}

#[test]
fn a_programs_post_is_logged_as_the_humans_with_the_program_beside_it() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    program.subscribe(&[api::Topic::Messages]);

    let asked = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let number = asked.posted().number;
    assert_eq!(asked.posted().group, "g");
    let [recipient] = asked.posted().recipient_outcomes.as_slice() else {
        panic!("expected one recipient: {:?}", asked.posted());
    };
    assert_eq!(
        (recipient.recipient.as_str(), recipient.disposition()),
        ("a", api::PostDisposition::Waiting)
    );
    let logged = asked.events.iter().find_map(|event| match &event.event {
        Some(api::event::Event::Logged(logged)) => Some((event, logged)),
        _ => None,
    });
    let (event, logged) = logged.expect("the post's entry arrives before the answer");
    assert_eq!(event.correlation, asked.answer.correlation, "the post caused it");
    let Some(api::entry::What::Post(post)) = logged.entry.as_ref().and_then(|e| e.what.clone())
    else {
        panic!("{logged:?}")
    };
    assert_eq!((post.author.as_str(), post.via.as_deref()), ("@human", Some("lookout")));
    assert_eq!(
        messages(&mut control),
        [(number, "@human".to_string(), Some("lookout".to_string()))]
    );
}

/// A program's post can ask for no reply, as `zeno msg post --no-reply` does, and its entry
/// says so; the daemon lists the option in its Welcome.
#[test]
fn a_programs_post_can_ask_for_no_reply() {
    let daemon = daemon();
    let _control = crew(&daemon);
    let mut program = lookout(&daemon);
    assert!(
        program
            .welcome()
            .machine
            .as_ref()
            .and_then(|machine| machine.features.as_ref())
            .is_some_and(|features| {
                features.options.iter().any(|option| option == "msg.post.no_reply")
            })
    );
    program.subscribe(&[api::Topic::Messages]);

    let asked =
        program.ask(post(api::NewPost { no_reply: true, ..post_as_human("op-1", "stand by") }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let logged = asked.events.iter().find_map(|event| match &event.event {
        Some(api::event::Event::Logged(logged)) => logged.entry.as_ref()?.what.clone(),
        _ => None,
    });
    let Some(api::entry::What::Post(post)) = logged else { panic!("no post logged: {logged:?}") };
    assert!(post.no_reply, "{post:?}");
}

#[test]
fn asking_again_under_an_id_never_posts_twice_and_another_request_cannot_reuse_it() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    let first = program.ask(post(post_as_human("op-1", "ship it")));
    let again = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_same_post_without_outcomes(&first, &again);

    let reworded = program.ask(post(post_as_human("op-1", "hold it")));
    assert_eq!(reworded.outcome(), api::Outcome::AlreadySo, "{:?}", reworded.answer);
    assert_same_post_without_outcomes(&first, &reworded);
    let elsewhere =
        api::NewPost { to: vec!["@human".to_string()], ..post_as_human("op-1", "ship it") };
    let reused = program.ask(post(elsewhere));
    assert_eq!(
        (reused.outcome(), reused.refusal()),
        (api::Outcome::Refused, api::Refusal::OperationReused)
    );
    let unnamed = program.ask(post(post_as_human("", "ship it")));
    assert_eq!(
        (unnamed.outcome(), unnamed.refusal()),
        (api::Outcome::Refused, api::Refusal::Invalid)
    );
    assert_eq!(messages(&mut control).len(), 1);
}

/// The id outlives the group its post was in, and a handoff: during it, and in the daemon that
/// took over, which read it back from the logs.
#[test]
fn a_repeat_is_answered_after_its_group_is_deleted_and_during_and_after_a_handoff() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold")]);
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    let first = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    expect(&mut control, msg(&named("a"), delete), DONE);

    let again = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_same_post_without_outcomes(&first, &again);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    let during = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(during.outcome(), api::Outcome::AlreadySo, "{:?}", during.answer);
    let new = program.ask(post(post_as_human("op-2", "and this")));
    assert_eq!((new.outcome(), new.refusal()), (api::Outcome::Refused, api::Refusal::Unavailable));
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let after = lookout(&daemon).ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(after.outcome(), api::Outcome::AlreadySo, "{:?}", after.answer);
    assert_same_post_without_outcomes(&first, &after);
}

pub(crate) fn assert_same_post_without_outcomes(first: &ApiAsked, repeat: &ApiAsked) {
    assert_eq!(repeat.posted().group, first.posted().group);
    assert_eq!(repeat.posted().number, first.posted().number);
    assert!(repeat.posted().recipient_outcomes.is_empty());
}

#[test]
fn a_deferred_post_identifies_the_resolved_recipient_and_does_not_advance_its_place() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent_at_a_dialog("p1");
    let worker = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &worker, "a", "g");
    let callsign = snapshot(&mut control).panes[0].callsign.clone().unwrap();
    let mut program = lookout(&daemon);
    let before = program.subscribe(&[api::Topic::Places]);
    let place = before.snapshot().places[0].places["a"];
    let asked =
        program.ask(post(api::NewPost { to: vec![callsign], ..post_as_human("held", "go ahead") }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let [recipient] = asked.posted().recipient_outcomes.as_slice() else {
        panic!("expected one recipient: {:?}", asked.posted());
    };
    assert_eq!(recipient.recipient, "a");
    assert_eq!(recipient.disposition(), api::PostDisposition::Deferred);
    assert!(recipient.reason.is_some());
    let number = asked.posted().number;
    assert!(place < number);
    assert_eq!(program.subscribe(&[api::Topic::Places]).snapshot().places[0].places["a"], place);

    let read = Asked::Read(msg_request::Read { group: Some("g".into()), ..Default::default() });
    expect(&mut control, msg(&worker, read), DONE);
    assert_eq!(program.subscribe(&[api::Topic::Places]).snapshot().places[0].places["a"], number);

    let pause = Asked::Pause(msg_request::Pause { group: "g".into() });
    expect(&mut control, msg(&the_human(), pause), DONE);
    let paused = program.ask(post(post_as_human("paused", "one more")));
    assert_eq!(paused.outcome(), api::Outcome::Done, "{:?}", paused.answer);
    assert_eq!(paused.posted().recipient_outcomes[0].disposition(), api::PostDisposition::Paused);
}

#[test]
fn a_harness_without_a_prompt_reports_that_no_route_exists() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let manifest = daemon.root().join("home/.zeno/agent-detection/claude.toml");
    let existing = std::fs::read_to_string(&manifest).unwrap();
    let no_prompt: String = existing
        .lines()
        .filter(|line| !line.starts_with("prompt =") && !line.starts_with("prompt_region ="))
        .flat_map(|line| [line, "\n"])
        .collect();
    std::fs::write(manifest, no_prompt).unwrap();
    let refresh = proto::session_request::Request::SendManifests(proto::SendManifests::default());
    let refreshed = control.ask(session(refresh));
    assert!(matches!(refreshed.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo));
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let worker = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &worker, "a", "g");
    let posted = lookout(&daemon).ask(post(post_as_human("no-prompt", "hello")));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    assert_eq!(
        posted.posted().recipient_outcomes[0].disposition(),
        api::PostDisposition::NoReadablePrompt
    );
}

#[test]
fn a_program_posts_as_the_participant_it_names() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let asked = api::NewPost {
        to: vec!["@human".to_string()],
        r#as: "a".to_string(),
        ..post_as_human("op-1", "done")
    };
    let posted = lookout(&daemon).ask(post(asked));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    assert_eq!(messages(&mut control)[0].1, "a");
    assert_eq!(at_the_desk(&mut control).0, 1, "a's post waits for the human");
}

/// The card's proof: the desk and a program answering one question leave one answer, whichever
/// comes first, and the second is refused for being answered.
#[test]
fn the_desk_and_a_program_answering_one_question_leave_one_answer() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    for first_by_the_program in [true, false] {
        let question = a_question(&mut control);
        let answering = |answer: &str| api::NewPost {
            answering: Some(api::Answering { question, answer: answer.to_string() }),
            ..post_as_human(&format!("op-{question}"), "")
        };
        let at_the_desk = Asked::Post(msg_request::Post {
            group: Some("g".to_string()),
            to: vec!["a".to_string()],
            body: "Answer: No".to_string(),
            answering: Some(msg_request::Answering { question, answer: "No".to_string() }),
            ..Default::default()
        });
        if first_by_the_program {
            let answered = program.ask(post(answering("Yes")));
            assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
            let refused =
                expect(&mut control, msg(&the_human(), at_the_desk), proto::Outcome::Refused);
            assert!(
                refused.answer.reason.contains("answered already"),
                "{}",
                refused.answer.reason
            );
        } else {
            expect(&mut control, msg(&the_human(), at_the_desk), DONE);
            let refused = program.ask(post(answering("Yes")));
            assert_eq!(
                (refused.outcome(), refused.refusal()),
                (api::Outcome::Refused, api::Refusal::Answered),
                "{:?}",
                refused.answer
            );
        }
    }
}

/// MIP-10, section 7: a question answered by a program comes down from the desk's banner without
/// the group being read, so the window's notice says it is answered.
#[test]
fn a_program_answering_tells_the_desk_the_question_is_answered() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut window = daemon.connect();
    subscribed_window(&mut window);
    let question = a_question(&mut control);
    let answering = api::NewPost {
        answering: Some(api::Answering { question, answer: "Yes".to_string() }),
        ..post_as_human("op-1", "")
    };
    let answered = lookout(&daemon).ask(post(answering));
    assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
    let notice = until_event(&mut window, |event| match event {
        proto::event::Event::HumanNotice(notice) if !notice.answered.is_empty() => Some(notice),
        _ => None,
    });
    assert_eq!((notice.answered, notice.count), (vec![question], 1));
}

/// The human's own words, from a phone, settle a question at the desk as a picked answer does,
/// so its banner comes down there too.
#[test]
fn a_program_answering_in_words_tells_the_desk_the_question_is_answered() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut window = daemon.connect();
    subscribed_window(&mut window);
    let question = a_question(&mut control);
    let in_words = api::NewPost {
        answering: Some(api::Answering { question, answer: String::new() }),
        ..post_as_human("op-1", "not until the tests pass")
    };
    let answered = lookout(&daemon).ask(post(in_words));
    assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
    let notice = until_event(&mut window, |event| match event {
        proto::event::Event::HumanNotice(notice) if !notice.answered.is_empty() => Some(notice),
        _ => None,
    });
    assert_eq!((notice.answered, notice.count), (vec![question], 1));
}

/// MIP-9, section 6 (Fencil: question-offered-answers-and-fill-reply): an answer reads the same
/// whichever door it came through. A program sends
/// the answer it picks and any note, and the daemon composes the body as `zeno msg post
/// --answer` does, for whoever asked unless the post names whom it is for.
#[test]
fn a_programs_answer_is_composed_as_the_clis_and_goes_to_the_asker() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    for (note, body) in [("", "Answer: Yes"), ("ship it today", "Answer: Yes\n\nship it today")] {
        let question = a_question(&mut control);
        let answering = api::NewPost {
            to: Vec::new(),
            answering: Some(api::Answering { question, answer: "Yes".to_string() }),
            ..post_as_human(&format!("op-{question}"), note)
        };
        let answered = program.ask(post(answering));
        assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
        let number = answered.posted().number;
        let log = Asked::Log(msg_request::Log { group: "g".to_string(), ..Default::default() });
        let logged = expect(&mut control, msg(&named("a"), log), DONE).answer;
        let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
            answer: Some(proto::msg_answer::Answer::Entries(entries)),
            ..
        })) = logged.detail
        else {
            panic!("a log answered with {:?}", logged.detail)
        };
        let entry = entries.groups.into_iter().flat_map(|group| group.entries);
        let message = entry
            .filter(|entry| entry.number == number)
            .find_map(|entry| match entry.what {
                Some(proto::msg_answer::entry::What::Post(message)) => Some(message),
                _ => None,
            })
            .expect("the answer is logged");
        assert_eq!(
            (message.body.as_str(), message.to.as_slice()),
            (body, ["a".to_string()].as_slice())
        );
    }
}

fn subscribed_window(window: &mut Control) {
    expect(window, attending_request(), DONE);
}

/// The card's proof: a program acknowledging the message it showed while a newer one arrives
/// leaves the newer one unread at the desk, and never moves the human's place back.
#[test]
fn acknowledging_what_was_shown_leaves_what_arrived_since_unread_at_the_desk() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    program.subscribe(&[api::Topic::Attention]);
    let shown = for_the_human(&mut control, "the tenth");
    let since = for_the_human(&mut control, "the eleventh");

    let acked = program.ask(ack("g", shown));
    assert_eq!(acked.outcome(), api::Outcome::Done, "{:?}", acked.answer);
    let unread = acked.events.iter().rev().find_map(|event| match &event.event {
        Some(api::event::Event::Unread(unread)) if unread.group == "g" => Some(unread.clone()),
        _ => None,
    });
    let unread = unread.expect("the place's move arrives before the answer");
    assert_eq!(unread.place, Some(shown));
    assert_eq!(unread.waiting.iter().map(|post| post.number).collect::<Vec<_>>(), [since]);
    assert_eq!(at_the_desk(&mut control), (1, since));

    let back = program.ask(ack("g", shown - 1));
    assert_eq!(back.outcome(), api::Outcome::AlreadySo, "{:?}", back.answer);
    let past = program.ask(ack("g", since + 1));
    assert_eq!((past.outcome(), past.refusal()), (api::Outcome::Refused, api::Refusal::Invalid));
    let elsewhere = program.ask(ack("nowhere", 1));
    assert_eq!(elsewhere.outcome(), api::Outcome::Refused, "{:?}", elsewhere.answer);
    assert_eq!(at_the_desk(&mut control), (1, since));

    let read =
        Asked::Read(msg_request::Read { group: Some("g".to_string()), ..Default::default() });
    expect(&mut control, msg(&the_human(), read), DONE);
    assert_eq!(at_the_desk(&mut control).0, 0, "a read at the desk still reads to the end");
}

/// A refused post leaves nothing behind: a reply to a question in a pair it would have made.
#[test]
fn a_refused_reply_makes_no_group() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    join(&mut control, &named("b"), "b", "other");
    let mut program = lookout(&daemon);
    let groups = program.subscribe(&[api::Topic::Messages]).snapshot().groups.len();
    let reply = api::NewPost {
        group: String::new(),
        to: vec!["b".to_string()],
        answering: Some(api::Answering { question: 3, answer: "Yes".to_string() }),
        ..post_as_human("op-1", "")
    };
    let refused = program.ask(post(reply));
    assert_eq!(
        (refused.outcome(), refused.refusal()),
        (api::Outcome::Refused, api::Refusal::NotFound)
    );
    assert!(
        !refused
            .events
            .iter()
            .any(|event| matches!(event.event, Some(api::event::Event::GroupMade(_)))),
        "{:?}",
        refused.events
    );
    assert_eq!(program.subscribe(&[api::Topic::Messages]).snapshot().groups.len(), groups);
}

fn refused_with(asked: &ApiAsked, refusal: api::Refusal, says: &str) {
    assert_eq!((asked.outcome(), asked.refusal()), (api::Outcome::Refused, refusal), "{asked:?}");
    assert!(asked.answer.reason.contains(says), "{:?}", asked.answer);
}

/// A post `between` participants goes in the conversation they share, and names no group. With
/// a group as well it is refused, since the two name different conversations.
#[test]
fn a_post_between_participants_lands_in_the_conversation_they_share() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let between = vec!["@human".to_string(), "a".to_string()];
    let both = lookout(&daemon)
        .ask(post(api::NewPost { between: between.clone(), ..post_as_human("both", "hello") }));
    refused_with(&both, api::Refusal::Invalid, "two conversations");
    assert!(messages(&mut control).is_empty());

    let asked = lookout(&daemon).ask(post(api::NewPost {
        between,
        group: String::new(),
        ..post_as_human("between", "hello")
    }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let Some(api::answer::Detail::Posted(posted)) = &asked.answer.detail else {
        panic!("a post answered with {:?}", asked.answer)
    };
    assert_eq!(posted.group, "g", "the one group the two share");
    assert_eq!(messages(&mut control).len(), 1);
}

/// A post `between` participants who share no conversation makes theirs only when it is posted.
#[test]
fn a_refused_post_between_strangers_makes_no_group() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    join(&mut control, &named("b"), "b", "other");
    let mut program = lookout(&daemon);
    let strangers = |id: &str, body: &str| api::NewPost {
        between: vec!["a".to_string(), "b".to_string()],
        group: String::new(),
        ..post_as_human(id, body)
    };
    let refused = [
        strangers("not-among-them", "hello"),
        api::NewPost { r#as: "b".to_string(), ..strangers("empty", "") },
        api::NewPost {
            r#as: "b".to_string(),
            options: vec!["yes".to_string()],
            recommended: "no".to_string(),
            ..strangers("recommends-no-option", "hello")
        },
        api::NewPost {
            r#as: "b".to_string(),
            answering: Some(api::Answering { question: 9, answer: String::new() }),
            ..strangers("answers-nothing", "hello")
        },
    ];
    let groups = |mut program: Api| {
        let asked = program.subscribe(&[api::Topic::Messages]);
        asked.snapshot().groups.iter().map(|group| group.group.clone()).collect::<Vec<_>>()
    };
    let before = groups(lookout(&daemon));
    for post_refused in refused {
        let asked = program.ask(post(post_refused.clone()));
        assert_eq!(asked.outcome(), api::Outcome::Refused, "{post_refused:?}: {:?}", asked.answer);
        assert_eq!(groups(lookout(&daemon)), before, "{post_refused:?}");
    }
    let posted =
        program.ask(post(api::NewPost { r#as: "b".to_string(), ..strangers("ok", "hello") }));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    assert_eq!(groups(lookout(&daemon)).len(), before.len() + 1);
}

/// A post `unless` out of reach goes only to an agent that would hear it, whether or not the post
/// is about a pane.
#[test]
fn a_post_unless_out_of_reach_goes_only_to_an_agent_that_would_hear_it() {
    let daemon = Daemon::start_detecting();
    let mut control = crew(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    join(&mut control, &crate::linked::in_pane("p1"), "worker", "g");
    let mut program = lookout(&daemon);
    let mut ask = |operation: &str, about: &str, to: &[&str]| {
        program.ask(post(api::NewPost {
            about: about.to_string(),
            to: to.iter().map(ToString::to_string).collect(),
            unless: vec!["out_of_reach".to_string()],
            delivery: api::Delivery::WhenIdle.into(),
            ..post_as_human(operation, operation)
        }))
    };
    refused_with(&ask("nobody", "", &[]), api::Refusal::Invalid, "`to`");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    until_some("p1 to read working", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.agent_state() == proto::AgentState::Working).then_some(())
    });
    for (operation, about) in [("busy", ""), ("busy-about", "p1")] {
        let busy = ask(operation, about, &["worker"]);
        refused_with(&busy, api::Refusal::Unspecified, "guard out_of_reach");
    }
    assert!(messages(&mut control).is_empty());
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    until_some("p1 to read idle", || {
        let p1 = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        (p1.agent_state() == proto::AgentState::Idle).then_some(())
    });
    for (operation, about) in [("idle", ""), ("idle-about", "p1")] {
        let idle = ask(operation, about, &["worker"]);
        assert_eq!(idle.outcome(), api::Outcome::Done, "{:?}", idle.answer);
    }
}

/// A post's operation is the post verb's, read and cancelled as any verb's is.
#[test]
fn a_posts_operation_is_read_as_any_verbs_is() {
    use crate::verbs::{cancel, operation_standing, read_operation};

    let daemon = daemon();
    let _control = crew(&daemon);
    let mut program = lookout(&daemon);
    let posted = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    let read = program.ask(read_operation("op-1"));
    assert_eq!(operation_standing(&read).standing(), api::Standing::Done);

    let refused = program.ask(post(api::NewPost {
        group: "no-such-group".to_string(),
        ..post_as_human("op-2", "ship it")
    }));
    refused_with(&refused, api::Refusal::NotFound, "no-such-group");
    let read = program.ask(read_operation("op-2"));
    let ending = operation_standing(&read).ending.clone().expect("it ended");
    assert_eq!((ending.outcome.as_str(), ending.reason.as_str()), ("refused", "no_group"));

    assert_eq!(program.ask(cancel("op-1")).outcome(), api::Outcome::Done);
    let again = program.ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_same_post_without_outcomes(&posted, &again);
}

/// What a post came to is kept through a restart, with where it landed.
#[test]
fn a_repeat_after_a_restart_is_answered_with_the_first_post() {
    let mut daemon = daemon();
    let mut control = crew(&daemon);
    let first = lookout(&daemon).ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    expect(&mut control, msg(&named("a"), delete), DONE);
    daemon.kill();
    daemon.restart();
    let again = lookout(&daemon).ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_same_post_without_outcomes(&first, &again);
}

#[test]
fn a_post_made_by_a_daemon_that_stopped_before_saying_so_is_answered_by_the_next() {
    let mut daemon =
        Daemon::start_detecting_with(&[("ZENO_DAEMON_VERBS_FAULT", "exit-after:ended")]);
    crew(&daemon);
    lookout(&daemon).send(post(post_as_human("op-1", "ship it")));
    daemon.wait_for_exit();
    daemon.set_environment("ZENO_DAEMON_VERBS_FAULT", None);
    daemon.restart();
    let mut control = daemon.connect();

    let again = lookout(&daemon).ask(post(post_as_human("op-1", "ship it")));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    let kept = messages(&mut control);
    assert_eq!(kept.len(), 1);
    assert_eq!((again.posted().group.as_str(), again.posted().number), ("g", kept[0].0));
}

/// A post's `expect` and `unless` are checked against its `about` pane before it is sent: one
/// that fails refuses the post with its word, and one that holds lets it through.
#[test]
fn a_posts_guards_hold_it_to_what_its_about_pane_still_is() {
    let daemon = Daemon::start_detecting();
    let mut control = crew(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let mut program = lookout(&daemon);
    let about = |operation: &str, expect: Option<api::Expect>, unless: &[&str]| {
        post(api::NewPost {
            about: "p1".to_string(),
            expect,
            unless: unless.iter().map(ToString::to_string).collect(),
            ..post_as_human(operation, operation)
        })
    };
    let other = api::Expect { harness: Some("not-this-one".to_string()), ..api::Expect::default() };

    refused_with(
        &program.ask(post(api::NewPost {
            unless: vec!["pending".to_string()],
            ..post_as_human("no-about", "hello")
        })),
        api::Refusal::Invalid,
        "`about`",
    );
    refused_with(
        &program.ask(post(api::NewPost { about: "p9".to_string(), ..post_as_human("p9", "x") })),
        api::Refusal::NotFound,
        "p9",
    );
    refused_with(
        &program.ask(about("harness", Some(other), &[])),
        api::Refusal::Unspecified,
        "guard harness",
    );
    let compaction = on_pane(api::pane_request::Request::Compact(api::CompactAgent {
        pane: "p1".to_string(),
        ..api::CompactAgent::default()
    }));
    assert_eq!(program.ask(compaction).outcome(), api::Outcome::Done);
    refused_with(
        &program.ask(about("pending", None, &["pending"])),
        api::Refusal::Unspecified,
        "guard pending",
    );
    assert!(messages(&mut control).is_empty(), "nothing a guard refused was posted");

    let held = api::Expect { absent: vec!["session".to_string()], ..api::Expect::default() };
    let posted = program.ask(about("holds", Some(held), &["holding"]));
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    let kept = kept(&mut control);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].1.about_pane.as_deref(), Some("p1"));
}

/// What each member holds is worked out for plugins only while one runs, so none does here.
#[test]
fn a_post_unless_holding_is_refused_while_its_pane_holds_a_message_unread() {
    let daemon = Daemon::start_detecting_by_manifest_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &zeno_harness::fake_agent_manifest("claude"),
        &[],
    );
    let mut control = crew(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    join(&mut control, &crate::linked::in_pane("p1"), "worker", "g");
    let unread = msg_request::Post {
        group: Some("g".to_string()),
        to: vec!["worker".to_string()],
        body: "unread".to_string(),
        ..Default::default()
    };
    posted_by(&mut control, &the_human(), unread);

    let asked = lookout(&daemon).ask(post(api::NewPost {
        about: "p1".to_string(),
        unless: vec!["holding".to_string()],
        ..post_as_human("held", "hello")
    }));
    refused_with(&asked, api::Refusal::Unspecified, "guard holding");
}

/// A post's guards are read afresh for each request, so a repeat that guards on what it reads
/// now is the same post, answered from the first.
#[test]
fn a_repeat_with_other_guards_that_hold_is_the_same_post() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut program = lookout(&daemon);
    let guarded = |absent: &str| {
        post(api::NewPost {
            about: "p1".to_string(),
            expect: Some(api::Expect { absent: vec![absent.to_string()], ..Default::default() }),
            ..post_as_human("guarded", "hello")
        })
    };
    let first = program.ask(guarded("session"));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    let again = program.ask(guarded("harness"));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().number, first.posted().number);
    assert_eq!(messages(&mut control).len(), 1);
}

/// A repeat of a post that went out is answered with that post, never refused: its guards are
/// checked only while no post has gone out under the operation (`docs/contracts.md`, 4.4).
#[test]
fn a_repeat_after_its_guard_stopped_holding_is_answered_with_the_first_post() {
    let daemon = Daemon::start_detecting();
    let mut control = crew(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut program = lookout(&daemon);
    let no_agent = || {
        post(api::NewPost {
            about: "p1".to_string(),
            expect: Some(api::Expect { absent: vec!["harness".to_string()], ..Default::default() }),
            ..post_as_human("before-the-agent", "hello")
        })
    };
    let first = program.ask(no_agent());
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);

    daemon.run_agent("p1");
    let other = program.ask(post(api::NewPost {
        expect: Some(api::Expect { absent: vec!["harness".to_string()], ..Default::default() }),
        about: "p1".to_string(),
        ..post_as_human("a-new-one", "hello")
    }));
    assert_eq!(other.answer.reason, "guard harness", "the guard fails now: {:?}", other.answer);
    let again = program.ask(no_agent());
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().number, first.posted().number);
    assert_eq!(messages(&mut control).len(), 1);
}

/// Zero `give_up_after_ms` uses the default deadline, and extreme `uint64` values do not overflow.
#[test]
fn a_post_accepts_zero_and_large_give_up_after_ms() {
    let daemon = daemon();
    let mut control = crew(&daemon);
    let mut program = lookout(&daemon);
    for (op, give_up_after_ms) in [("zero", 0), ("max", u64::MAX)] {
        let asked = program.ask(post(api::NewPost { give_up_after_ms, ..post_as_human(op, op) }));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{op}: {:?}", asked.answer);
    }
    assert_eq!(messages(&mut control).len(), 2);
}
