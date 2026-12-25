//! The banner for a message to the human, through a real daemon (mip/0009-group-conversation.md,
//! section 5; Fencil: zeno-own-message-ui): it shows the message fetched from the group's log, a
//! reply goes to the author it
//! shows and reads the group through that message and no further, a dismissal reads nothing,
//! reading the group elsewhere takes it down, and a reply the daemon refuses or never answers stays
//! in it.

use crate::group_messages::{
    asked_by_zeno, entries, group_of_three, in_pane, log, msg, named, post, posted, the_human,
    unread,
};
use prost::Message;
use std::sync::Mutex;
use zeno::proto::{
    BannersChanged, DismissBanner, Event, HoldBanner, OpenWindow, PickBannerAnswer, ReadWindow,
    ReplyToBanner, Request, Response, Startup, event, markdown_block, post_outcome, request,
    response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_daemon_proto::msg_answer::{Answer, entry::What};
use zeno_daemon_proto::msg_request::{self, Request as Asked};
use zeno_daemon_proto::request::Service;
use zeno_harness::requests::{create, expect, in_new_tab, make, snapshot, until_text};
use zeno_harness::{Control, Daemon, until};

#[test]
fn a_message_for_the_human_raises_a_banner_showing_it_and_the_next_replaces_it() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();

    let first = post(&mut control, "a", "@human", "**need** input on the lexer");
    let banner = until_banner(|banner| banner.seq == first);
    assert_eq!((banner.group.as_str(), banner.author.as_str()), ("g", "a"));
    assert!(banner.replyable, "a message from an agent takes a reply");
    let Some(markdown_block::Kind::Paragraph(paragraph)) = &banner.body[0].kind else {
        panic!("the body is not a paragraph: {:?}", banner.body);
    };
    let runs: Vec<(&str, bool)> =
        paragraph.runs.iter().map(|run| (run.text.as_str(), run.strong)).collect();
    assert_eq!(runs, [("need", true), (" input on the lexer", false)], "Markdown, parsed");

    let second = post(&mut control, "b", "@human", "and mine");
    let banner = until_banner(|banner| banner.seq == second);
    assert_eq!(banner.author, "b", "one banner per group, showing its newest message");
    assert_eq!(banners().shown.len(), 1);
}

/// An agent in a pane that never joined under a name is the pane's participant, named by its
/// id; the banner calls it by the pane's callsign, as the conversation does, and keeps the
/// participant name a reply goes to.
#[test]
fn a_banner_names_an_agent_in_a_pane_by_its_callsign() {
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(note));
    BANNERS.lock().expect("a panicking test poisoned the log").take();
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    open_window_with(&daemon.zeno_config());
    group_of_three(&mut control);
    let join = Asked::Join(msg_request::Join {
        group: Some("g".to_string()),
        ..msg_request::Join::default()
    });
    expect(&mut control, msg(&in_pane("p1"), join), daemon_proto::Outcome::Done);
    let callsign = snapshot(&mut control)
        .panes
        .into_iter()
        .find(|pane| pane.pane == "p1")
        .and_then(|pane| pane.callsign)
        .expect("the daemon drew p1 a callsign");

    let asked = posted(&mut control, &in_pane("p1"), "@human", "can you look?", &[]);
    let Some(Answer::Posted(asked)) = asked.answer else { panic!("not posted: {asked:?}") };
    let banner = until_banner(|banner| banner.seq == asked.seq);
    assert_eq!(banner.author, callsign);

    let replied = answer(reply(asked.seq, "on it"));
    let Some(response::Payload::Ok(ok)) = &replied.payload else {
        panic!("the reply answered {replied:?}");
    };
    assert_eq!(ok.note, format!("woke {callsign}"), "whom it woke, named as the banner names them");
    until(
        "the banner to come down once the reply was sent",
        || banners().shown.is_empty(),
        || format!("the shell was told {:?}", banners()),
    );
}

#[test]
fn a_banner_reply_requires_the_window() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = post(&mut control, "a", "@human", "can you review?");
    until_banner(|banner| banner.seq == asked);

    let request = Request::new(reply(asked, "yes")).encode_to_vec();
    let answered = Response::decode(zeno::dispatch_from_socket(&request).as_slice()).unwrap();
    assert!(matches!(answered.payload, Some(response::Payload::Failure(_))), "{answered:?}");
    assert_eq!(last_entry(&mut control).2, "can you review?");
}

#[test]
fn a_reply_goes_to_the_author_and_reads_the_group_through_the_banners_message() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = post(&mut control, "a", "@human", "ok to merge?");
    until_banner(|banner| banner.seq == asked);

    assert_ok(&answer(hold(asked, true)));
    let since = post(&mut control, "b", "@human", "wait, the build is red");
    let held = until_banner(|banner| banner.waiting_author == "b");
    assert_eq!((held.seq, held.author.as_str()), (asked, "a"), "a held banner keeps its message");
    let preview = || match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.asking.first().map(|entry| entry.preview.clone())
        }
        _ => None,
    };
    until(
        "the newer asking preview",
        || preview().as_deref() == Some("wait, the build is red"),
        || format!("preview: {:?}", preview()),
    );

    let replied = answer(reply(asked, "yes"));
    let Some(response::Payload::Ok(ok)) = &replied.payload else {
        panic!("the reply answered {replied:?}");
    };
    assert_eq!(ok.note, "nobody live heard it", "a joined with no wake socket, so nothing woke it");
    let entry = last_entry(&mut control);
    assert_eq!(
        (entry.0.as_str(), entry.1.as_slice(), entry.2.as_str()),
        ("@human", &["a".to_string()][..], "yes")
    );

    let next = until_banner(|banner| banner.seq == since);
    assert_eq!(next.author, "b", "the message that waited behind the reply takes the banner");
    assert_eq!(unread(&mut control), 1, "only what the banner showed is read, not what came after");
    assert_eq!(asking_groups(), ["g"], "and the group still asks for what came after");
}

#[test]
fn a_reply_reads_nothing_while_an_older_message_the_banner_never_showed_waits() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let older = post(&mut control, "b", "@human", "the build is red");
    until_banner(|banner| banner.seq == older);
    let asked = post(&mut control, "a", "@human", "ok to merge?");
    until_banner(|banner| banner.seq == asked);

    assert_ok(&answer(reply(asked, "yes")));
    until(
        "the banner to come down once the reply was sent",
        || banners().shown.is_empty(),
        || format!("the shell was told {:?}", banners()),
    );
    assert_eq!(unread(&mut control), 2, "the older message was never answered, so it is not read");
    assert_eq!(asking_groups(), ["g"], "and the group keeps asking for it");
}

#[test]
fn a_reply_takes_its_banner_down_and_the_group_out_of_what_asks_whether_or_not_it_was_heard() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = post(&mut control, "a", "@human", "ok to merge?");
    until_banner(|banner| banner.seq == asked);
    until("the group to ask", || asking_groups() == ["g"], || format!("{:?}", asking_groups()));

    let replied = answer(reply(asked, "yes"));
    let Some(response::Payload::Ok(ok)) = &replied.payload else {
        panic!("the reply answered {replied:?}");
    };
    assert_eq!(ok.note, "nobody live heard it", "a joined with no wake socket, so nothing woke it");

    until(
        "the banner to come down once the reply was sent",
        || banners().shown.is_empty(),
        || format!("the shell was told {:?}", banners()),
    );
    until(
        "the group to stop asking once the reply read it",
        || asking_groups().is_empty() && unread(&mut control) == 0,
        || format!("asking {:?}", asking_groups()),
    );
}

#[test]
fn a_dismissed_banner_reads_nothing_and_the_groups_next_message_raises_one_again() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let first = post(&mut control, "a", "@human", "first");
    until_banner(|banner| banner.seq == first);

    assert_ok(&answer(request::Payload::DismissBanner(DismissBanner {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        seq: first,
    })));
    until(
        "the banner to come down",
        || banners().shown.is_empty(),
        || format!("the shell was told {:?}", banners()),
    );
    assert_eq!(unread(&mut control), 1, "a dismissal reads nothing");

    let second = post(&mut control, "a", "@human", "second");
    until_banner(|banner| banner.seq == second);
}

#[test]
fn reading_the_group_from_a_shell_takes_its_banner_down() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let first = post(&mut control, "a", "@human", "first");
    until_banner(|banner| banner.seq == first);

    let read =
        Asked::Read(msg_request::Read { group: Some("g".to_string()), ..Default::default() });
    expect(&mut control, msg(&the_human(), read), daemon_proto::Outcome::Done);
    until(
        "the banner to come down once the human read the group",
        || banners().shown.is_empty(),
        || format!("the shell was told {:?}", banners()),
    );
}

#[test]
fn a_reply_the_daemon_refuses_stays_in_the_banner_with_its_words() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = post(&mut control, "a", "@human", "ok to merge?");
    until_banner(|banner| banner.seq == asked);
    let leave = Asked::Leave(msg_request::Leave { group: Some("g".to_string()) });
    expect(&mut control, msg(&named("a"), leave), daemon_proto::Outcome::Done);

    let replied = answer(reply(asked, "yes"));
    let Some(response::Payload::Failure(failure)) = &replied.payload else {
        panic!("a reply to an author who left answered {replied:?}");
    };
    let banner = until_banner(|banner| banner.sent.is_some());
    let sent = banner.sent.unwrap_or_default();
    assert_eq!(sent.state(), post_outcome::State::Refused);
    assert_eq!((sent.body.as_str(), sent.said.as_str()), ("yes", failure.reason.as_str()));
    assert!(banner.replyable, "the human can send it again once they have fixed what was wrong");
    assert_eq!(unread(&mut control), 1, "a reply that was not sent reads nothing");
}

#[test]
fn a_reply_whose_answer_never_came_is_found_in_the_log_and_not_sent_twice() {
    // Takes the window's whole patience, ten seconds, because an answer it has stopped waiting for
    // is the case under test.
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(note));
    BANNERS.lock().expect("a panicking test poisoned the log").take();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let relay = daemon.withholding_answers_where(posts);
    open_window_with(&relay.zeno_config());
    group_of_three(&mut control);
    let asked = post(&mut control, "a", "@human", "ok to merge?");
    until_banner(|banner| banner.seq == asked);

    zeno::testing::use_product_patience();
    let replied = answer(reply(asked, "yes"));
    let Some(response::Payload::Ok(ok)) = &replied.payload else {
        panic!("a reply kept but never answered, then found in the log, answered {replied:?}");
    };
    assert!(ok.note.contains("never answered"), "and says so: {}", ok.note);
    let human_posts = entries(&mut control)
        .into_iter()
        .filter(|(author, _, body)| author == "@human" && body == "yes")
        .count();
    assert_eq!(human_posts, 1, "posted once and not sent again");
    drop(relay);
}

#[test]
fn a_questions_banner_draws_its_answers_and_a_reply_sends_the_pick_with_its_note() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = ask(&mut control, "a", "run the contract tier?", &["Run it now", "Skip it"]);
    let banner = until_banner(|banner| banner.seq == asked);
    assert_eq!(banner.answers, ["Run it now", "Skip it"]);

    assert_ok(&answer(pick(asked, Some(1))));
    let picked = until_banner(|banner| banner.picked.is_some());
    assert_eq!(picked.picked, Some(1));
    assert_ok(&answer(reply(asked, "after lunch")));

    let (author, to, body) = last_entry(&mut control);
    assert_eq!((author.as_str(), to.as_slice()), ("@human", &["a".to_string()][..]));
    assert_eq!(body, "Answer: Skip it\n\nafter lunch", "the answer above the note");
    let answering = msg_request::Answering { question: asked, answer: "Skip it".to_string() };
    assert_eq!(last_answering(&mut control), Some(answering), "and named as the post's field");
}

/// Zeno is never a recipient, so by its recipients alone an answer to it reached nobody.
#[test]
fn an_answer_to_a_question_of_zenos_own_says_that_zeno_has_it() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let answered = |asked: u64, note: &str| match answer(reply(asked, note)).payload {
        Some(response::Payload::Ok(ok)) => ok.note,
        other => panic!("the reply answered {other:?}"),
    };

    let asked = asked_by_zeno(&mut control, "otter crashed.", &["Restart it", "Leave it"]);
    until_banner(|banner| banner.seq == asked);
    assert_ok(&answer(pick(asked, Some(0))));
    assert_eq!(answered(asked, ""), "Zeno has your answer: Restart it");

    let asked = asked_by_zeno(&mut control, "heron crashed.", &["Restart it", "Leave it"]);
    until_banner(|banner| banner.seq == asked);
    assert_eq!(answered(asked, "after lunch"), "Zeno has your answer");
}

#[test]
fn a_picked_answer_holds_the_banner_and_a_refused_reply_keeps_it_with_the_note() {
    let (_turn, _daemon, mut control) = window_on_a_group_of_three();
    let asked = ask(&mut control, "a", "ok to merge?", &["Merge", "Hold off"]);
    until_banner(|banner| banner.seq == asked);
    assert_ok(&answer(pick(asked, Some(0))));
    post(&mut control, "b", "@human", "the build is red");
    let held = until_banner(|banner| banner.waiting_author == "b");
    assert_eq!((held.seq, held.picked), (asked, Some(0)), "a pick holds the banner");

    // Answered from a shell meanwhile, so the daemon refuses a second answer.
    let elsewhere = Asked::Post(msg_request::Post {
        group: Some("g".to_string()),
        to: vec!["a".to_string()],
        body: "Answer: Hold off".to_string(),
        answering: Some(msg_request::Answering { question: asked, answer: "Hold off".to_string() }),
        ..Default::default()
    });
    expect(&mut control, msg(&the_human(), elsewhere), daemon_proto::Outcome::Done);
    let replied = answer(reply(asked, "after lunch"));
    let Some(response::Payload::Failure(failure)) = &replied.payload else {
        panic!("a second answer to a question answered {replied:?}");
    };
    assert!(failure.reason.contains("answered already"), "{}", failure.reason);
    let banner = until_banner(|banner| banner.sent.is_some());
    let sent = banner.sent.clone().unwrap_or_default();
    assert_eq!(sent.state(), post_outcome::State::Refused);
    assert_eq!(sent.body, "after lunch", "the note the human wrote, not the body made from it");
    assert_eq!(banner.picked, Some(0), "and the pick stays with it");
}

/// A post as the human: the request whose answer the relay withholds.
fn posts(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Msg(daemon_proto::MsgRequest { caller: Some(caller), request: Some(Asked::Post(_)) }))
            if caller.as_name.is_none()
    )
}

/// A window on a daemon holding `g`, with the human, `a` and `b` in it. The turn comes back to be
/// held for the whole test.
fn window_on_a_group_of_three() -> (zeno::testing::Turn, Daemon, Control) {
    let turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(note));
    BANNERS.lock().expect("a panicking test poisoned the log").take();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    open_window_with(&daemon.zeno_config());
    group_of_three(&mut control);
    (turn, daemon, control)
}

/// The groups the window says ask for the human, as the strip lists them.
fn asking_groups() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.asking.into_iter().map(|entry| entry.group).filter(|g| !g.is_empty()).collect()
        }
        other => panic!("reading the window answered {other:?}"),
    }
}

fn hold(seq: u64, held: bool) -> request::Payload {
    request::Payload::HoldBanner(HoldBanner {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        seq,
        held,
    })
}

fn pick(seq: u64, answer: Option<u32>) -> request::Payload {
    request::Payload::PickBannerAnswer(PickBannerAnswer {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        seq,
        answer,
    })
}

fn reply(seq: u64, body: &str) -> request::Payload {
    request::Payload::ReplyToBanner(ReplyToBanner {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        seq,
        body: body.to_string(),
    })
}

/// Waits for the shell to be told of a banner for `g` that `wanted` picks out, and returns it.
fn until_banner(wanted: impl Fn(&zeno::proto::Banner) -> bool) -> zeno::proto::Banner {
    let found = || banners().shown.into_iter().find(|banner| banner.group == "g" && wanted(banner));
    until(
        "the shell to be told of the banner",
        || found().is_some(),
        || format!("the shell was told {:?}", banners()),
    );
    found().unwrap_or_default()
}

fn banners() -> BannersChanged {
    BANNERS.lock().expect("a panicking test poisoned the log").clone().unwrap_or_default()
}

fn last_entry(control: &mut Control) -> (String, Vec<String>, String) {
    entries(control).pop().expect("the group holds a message")
}

/// The answer the last message in `g` picks, if it picks one.
fn last_answering(control: &mut Control) -> Option<msg_request::Answering> {
    match log(control).pop()?.what {
        Some(What::Post(message)) => message.answering,
        _ => None,
    }
}

fn open_window_with(config: &std::path::Path) {
    for payload in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        assert_ok(&answer(payload));
    }
}

/// Asks the human a question as `from`, offering `answers`, and returns its number.
fn ask(control: &mut Control, from: &str, body: &str, answers: &[&str]) -> u64 {
    match posted(control, &named(from), "@human", body, answers).answer {
        Some(Answer::Posted(posted)) => posted.seq,
        other => panic!("a question answered with {other:?}"),
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

/// What the shell was last told of the banners.
static BANNERS: Mutex<Option<BannersChanged>> = Mutex::new(None);

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::BannersChanged(told)) = event.payload {
        *BANNERS.lock().expect("a panicking test poisoned the log") = Some(told);
    }
}
