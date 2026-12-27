//! Conversation panes through a real daemon, including focus-gated reads and draft recovery.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::group_messages::{
    asked_by_zeno, entries, group_of_three, in_pane, log, msg, named, post, posted, the_human,
    unread,
};
use crate::unreachable::until_heard;
use prost::Message;
use zeno::proto::{
    CloseConversation, ClosePane, CloseTab, CloseWindow, ConversationChanged,
    ConversationMembersChanged, ConversationSeen, Event, FocusAsking, FocusPane, HidePane,
    LeaveGroup, LoadEarlier, MessageBoxChanged, MoveTab, OpenPaneLink, OpenWindow, PauseGroup,
    PickConversationAnswer, PostFromConversation, Quitting, ReadWindow, ReopenPane, Request,
    Response, SaveDraft, SetPaneColor, ShowConversation, Startup, ViewChanged, WindowFocus,
    ZoomPane, conversation_row, event, post_outcome, request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_daemon_proto::Side;
use zeno_daemon_proto::msg_answer::{Answer, entry::What};
use zeno_daemon_proto::msg_request::{self, Request as Asked};
use zeno_daemon_proto::request::Service;
use zeno_harness::requests::{beside, create, expect, in_new_tab, make, snapshot, until_text};
use zeno_harness::{Control, Daemon, Relay, until};

#[test]
fn a_conversation_is_a_real_split_and_the_terminal_stays_on_screen() {
    let mut open = Open::detecting();
    assert_ok(&answer(focus(true)));
    let conversation = open_group("window-1", "g");
    until_shown("window-1", "g");
    let split = view("window-1").tree.expect("a tab tree");
    let Some(zeno::proto::view_tree::Node::Split(split)) = split.node else {
        panic!("opening a conversation did not split the existing pane: {split:?}");
    };
    for (node, expected) in [(split.first, "p1"), (split.second, &conversation.pane_id)] {
        let Some(zeno::proto::view_tree::Node::Pane(leaf)) = node.and_then(|node| node.node) else {
            panic!("a split leaf was missing");
        };
        let pane = leaf.pane.expect("pane record");
        assert_eq!(pane.pane_id, expected);
        if expected == conversation.pane_id {
            assert_eq!(pane.conversation.expect("group target").group, "g");
            assert!(pane.link_socket_path.is_empty());
        }
    }
    assert_eq!(view("window-1").keyboard_pane_id, conversation.pane_id);
    assert_ok(&answer(leave()));
    until_shown("window-1", "");
    assert_eq!(view("window-1").keyboard_pane_id, "p1");
    assert_eq!(snapshot(&mut open.control).panes.len(), 1);
}

#[test]
fn a_conversation_follows_its_remote_group_after_the_window_changes_its_daemon_name() {
    let turn = fresh();
    let (near, far, _link) = linked_groups_with_the_same_name();
    let far_id = far.api().welcome().machine.as_ref().unwrap().source.clone().unwrap().daemon;
    let arrangement = near.root().join("windows/window-1.toml");
    start_window(&near.zeno_config_naming("reader", &[]), &arrangement);
    until_listed("g@far");
    let opened = open_group("window-1", "g@far");
    until_loaded("window-1");
    assert_eq!(conversation("window-1").daemon_id, "reader");
    let subscribed = near.api().subscribe(&[zeno_api::Topic::Panes]);
    let pane = subscribed.snapshot().panes.iter().find(|pane| pane.pane == opened.pane_id).unwrap();
    let published = pane.conversation().unwrap();
    assert_eq!((published.daemon.as_str(), published.group.as_str()), (far_id.as_str(), "g"));
    let mut edit = draft_edit("keep these words", 16, &[]);
    edit.daemon_id = "reader".into();
    edit.group = "g@far".into();
    assert_ok(&answer(request::Payload::SaveDraft(edit)));
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));

    turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window(&near.zeno_config_naming("renamed", &[]), &arrangement);
    until_listed("g@far");
    let reopened = open_group("window-1", "g@far");
    assert_eq!(reopened.pane_id, opened.pane_id);
    until_loaded("window-1");
    let shown = conversation("window-1");
    assert_eq!((shown.daemon_id.as_str(), shown.group.as_str()), ("renamed", "g@far"));
    until_draft("window-1", "keep these words");
}

#[test]
fn a_deleted_groups_conversation_stays_distinct_from_a_replica_with_the_same_name() {
    let _turn = fresh();
    let (near, far, _link) = linked_groups_with_the_same_name();
    let arrangement = near.root().join("windows/window-1.toml");
    start_window(&near.zeno_config_naming("local", &[]), &arrangement);
    until_listed("g");
    until_listed("g@far");
    show("window-1");
    until_loaded("window-1");
    assert_ok(&answer(save_draft("for the local group", 19, &[])));

    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    let mut control = near.connect();
    expect(&mut control, msg(&named("a"), delete), daemon_proto::Outcome::Done);
    let sent = answer(post_draft());
    assert!(matches!(sent.payload, Some(response::Payload::Failure(_))), "{sent:?}");
    let remote = Asked::Post(msg_request::Post {
        group: Some("g".into()),
        body: "kept at far".into(),
        ..Default::default()
    });
    let sent =
        expect(&mut far.connect(), msg(&named("critic"), remote), daemon_proto::Outcome::Done);
    let Some(daemon_proto::answer::Detail::Msg(daemon_proto::MsgAnswer {
        answer: Some(Answer::Posted(remote)),
        ..
    })) = sent.answer.detail
    else {
        panic!("posting to the remote group answered {:?}", sent.answer)
    };
    until(
        "the local conversation to say its group is gone",
        || conversation("window-1").failed.contains("g was deleted or you left it"),
        || format!("window-1 was told {:?}", conversation("window-1")),
    );
    until_draft("window-1", "for the local group");
    assert_ok(&answer(leave()));
    until_shown("window-1", "");
    open_group("window-1", "g@far");
    until_rows(|rows| {
        rows.iter().any(|row| {
            matches!(&row.kind, Some(conversation_row::Kind::Message(message))
                if message.seq == remote.seq)
        })
    });
}

fn linked_groups_with_the_same_name() -> (Daemon, Daemon, Control) {
    let near = Daemon::start_built();
    let far = Daemon::start_built();
    let mut control = near.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    group_of_three(&mut control);
    expect(
        &mut far.connect(),
        msg(
            &named("critic"),
            Asked::Join(msg_request::Join { group: Some("g".into()), ..Default::default() }),
        ),
        daemon_proto::Outcome::Done,
    );
    let mut api = near.api();
    api.subscribe(&[zeno_api::Topic::Messages]);
    let mut peer = near.connect();
    peer.send(msg(
        &named("app"),
        Asked::Peer(msg_request::Peer {
            name: "far".into(),
            socket: far.socket_path().display().to_string(),
        }),
    ));
    api.event_matching("the far group to arrive over the link", |event| {
        matches!(&event.event, Some(zeno_api::event::Event::GroupMade(made))
            if made.group.as_ref().is_some_and(|group| group.group == "g@far"))
    });
    expect(
        &mut control,
        msg(
            &the_human(),
            Asked::Join(msg_request::Join { group: Some("g@far".into()), ..Default::default() }),
        ),
        daemon_proto::Outcome::Done,
    );
    (near, far, peer)
}

#[test]
fn showing_a_conversation_reads_the_group_and_follows_it() {
    let mut open = Open::built();
    post(&mut open.control, "a", "b", "between agents");
    post(&mut open.control, "b", "a", "still between agents");
    let asked = post(&mut open.control, "a", "@human", "ok to merge?");
    assert_eq!(unread(&mut open.control), 1);
    until_heard(&open.daemon, "p2");

    assert_ok(&answer(focus(true)));
    show("window-1");
    let rows = until_rows(|rows| rows.iter().any(|row| is_message(row, asked)));
    see("window-1", asked, true);
    let kinds: Vec<&str> = rows.iter().map(kind).collect();
    assert_eq!(
        kinds,
        ["divider", "changes", "fold", "unread", "message"],
        "two messages between agents fold, and the unread line is before the question"
    );
    until_read(&open.daemon, "the human's place to move to the end once the conversation is read");

    let next = post(&mut open.control, "b", "@human", "and the build is green");
    until_rows(|rows| rows.iter().any(|row| is_message(row, next)));
    until_read(&open.daemon, "a message arriving while the conversation is read to be read");
    let kept =
        snapshot(&mut open.control).human.into_iter().find(|notice| notice.group == "g").unwrap();
    assert_eq!(kept.count, 0);
    assert_eq!(kept.target.unwrap().group, "g");
}

/// A conversation still fetching its log shows the human nothing, so it reads nothing until
/// the log arrives.
#[test]
fn a_conversation_reads_the_group_only_once_its_log_has_arrived() {
    let first_pages = Arc::new(AtomicUsize::new(0));
    let (mut open, relay) = Open::relayed(|daemon| {
        let first_pages = Arc::clone(&first_pages);
        daemon.withholding_answers_where(move |request| {
            is_a_first_page(request) && first_pages.fetch_add(1, Ordering::SeqCst) == 0
        })
    });
    let asked = post(&mut open.control, "a", "@human", "ok to merge?");
    until_heard(&open.daemon, "p2");
    assert_ok(&answer(focus(true)));
    zeno::testing::use_product_patience();
    show("window-1");
    until(
        "the first page to be asked for",
        || first_pages.load(Ordering::SeqCst) == 1,
        || "no first page was asked for".to_string(),
    );
    see("window-1", 0, true);
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 1, "read while the log was still on its way");

    until_loaded("window-1");
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 1, "read for the end of a thread with nothing in it");
    see("window-1", asked, true);
    until_read(&open.daemon, "the group to be read once its log arrived");
    drop(relay);
}

/// The human's place in the group moves as far as they have had on screen, and what is below it
/// goes on asking, with no banner over the conversation that holds it.
#[test]
fn only_the_messages_that_were_on_screen_are_read() {
    let mut open = Open::built();
    let first = post(&mut open.control, "a", "@human", "ok to merge?");
    let second = post(&mut open.control, "b", "@human", "and is the build green?");
    until_asking(2);
    assert_ok(&answer(focus(true)));
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, second)));
    see("window-1", 0, false);
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 2, "opening the conversation read what is in it");

    see("window-1", first, false);
    until(
        "the first message alone to be read",
        || unread(&mut open.control) == 1,
        || "the first message still waits, or the second was read with it".to_string(),
    );
    assert_eq!(asking_groups(), ["g"], "the second message stopped asking");

    let third = post(&mut open.control, "a", "@human", "one more below");
    until_asking(2);
    assert_eq!(unread(&mut open.control), 2);
    assert!(
        !events().iter().any(|event| matches!(
            &event.payload,
            Some(event::Payload::BannersChanged(told))
                if told.shown.iter().any(|banner| banner.seq == third)
        )),
        "a banner came up over the conversation that holds its message"
    );

    see("window-1", third, true);
    until_read(&open.daemon, "everything to be read at the end of the thread");
    until(
        "the group to stop asking",
        || asking_groups().is_empty(),
        || format!("{:?} still ask", asking_groups()),
    );
}

#[test]
fn the_chord_goes_on_from_a_conversation_with_messages_below() {
    let mut open = Open::built();
    for name in ["@human", "a"] {
        let caller = if name == "a" { named("a") } else { the_human() };
        let join = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("h".to_string()),
        });
        expect(&mut open.control, msg(&caller, join), daemon_proto::Outcome::Done);
    }
    let first = post(&mut open.control, "a", "@human", "ok to merge?");
    let second = post(&mut open.control, "b", "@human", "and is the build green?");
    until_asking(2);
    let other = Asked::Post(msg_request::Post {
        group: Some("h".to_string()),
        to: vec!["@human".to_string()],
        body: "the deploy waits".to_string(),
        ..Default::default()
    });
    expect(&mut open.control, msg(&named("a"), other), daemon_proto::Outcome::Done);
    until(
        "both groups to ask",
        || asking_groups() == ["g", "h"],
        || format!("{:?} ask", asking_groups()),
    );
    assert_ok(&answer(focus(true)));
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, second)));
    see("window-1", first, false);
    until(
        "the first message to be read",
        || unread(&mut open.control) == 1,
        || "it still waits".to_string(),
    );

    let went = answer(request::Payload::FocusAsking(FocusAsking {}));
    assert!(
        matches!(&went.payload, Some(response::Payload::Asking(asking)) if asking.group == "h"),
        "the chord went to {went:?}"
    );
    until_shown("window-1", "h");
}

/// The shell refuses an event nested past what protobuf reads, so one message quoted sixty deep would
/// keep every other message of its thread from being drawn too.
#[test]
fn a_deeply_quoted_message_leaves_the_rest_of_its_thread_drawn() {
    let mut open = Open::built();
    show("window-1");
    let deep = post(&mut open.control, "a", "@human", &format!("{} so deep", ">".repeat(60)));
    let after = post(&mut open.control, "b", "@human", "ok to merge?");
    let rows = until_rows(|rows| rows.iter().any(|row| is_message(row, after)));
    let row = rows.iter().find(|row| is_message(row, deep)).expect("the deep message is listed");
    assert!(format!("{row:?}").contains("so deep"), "{row:?}");
}

/// The thread's end was on screen when the conversation was left, and messages have arrived
/// below it since.
#[test]
fn a_conversation_shown_again_reads_nothing_new_until_it_has_been_on_screen() {
    let mut open = Open::built();
    assert_ok(&answer(focus(true)));
    let first = post(&mut open.control, "a", "@human", "ok to merge?");
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, first)));
    until_asking(1);
    see("window-1", first, true);
    until_read(&open.daemon, "the message on screen to be read");

    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: "local".to_string(),
        pane_id: "p1".to_string(),
        without_waiting: false,
    })));
    until_shown("window-1", "");
    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane::default())));
    until(
        "the terminal to be zoomed over the conversation",
        || view("window-1").zoomed_pane_ids == ["p1"],
        || format!("the view is {:?}", view("window-1")),
    );
    let second = post(&mut open.control, "b", "@human", "the build is red");
    until_asking(1);
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, second)));
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 1, "read before it was on screen");

    see("window-1", second, true);
    until_read(&open.daemon, "the message to be read once it was on screen");
}

/// The thread scrolls to the start of the first message that arrives at its end, so one arriving
/// before the shell has drawn that may be below the visible part.
#[test]
fn a_burst_at_the_end_of_a_thread_reads_only_its_first_message_until_more_is_on_screen() {
    let mut open = Open::built();
    assert_ok(&answer(focus(true)));
    let drawn = post(&mut open.control, "a", "@human", "ok to merge?");
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, drawn)));
    see("window-1", drawn, true);
    until_read(&open.daemon, "the message on screen to be read");

    post(&mut open.control, "a", "@human", "the build is red");
    until_read(&open.daemon, "the message the thread scrolls to to be read");
    // The shell answers for the rows it had before that message was drawn.
    see("window-1", drawn, true);
    let below = post(&mut open.control, "b", "@human", "and so is the deploy");
    until_rows(|rows| rows.iter().any(|row| is_message(row, below)));
    until_asking(1);
    assert_eq!(unread(&mut open.control), 1, "a message was read before it was on screen");

    see("window-1", below, true);
    until_read(&open.daemon, "it to be read once it was on screen");
}

/// The thread scrolls to the first message to arrive, whoever it is for, so one for the human
/// behind it may be below the visible part.
#[test]
fn a_message_behind_one_between_agents_is_not_read_until_it_is_on_screen() {
    let mut open = Open::built();
    assert_ok(&answer(focus(true)));
    let drawn = post(&mut open.control, "a", "@human", "ok to merge?");
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, drawn)));
    see("window-1", drawn, true);
    until_read(&open.daemon, "the message on screen to be read");

    let between = post(&mut open.control, "a", "b", "can you look at the build?");
    until_rows(|rows| rows.iter().any(|row| is_message(row, between)));
    let asked = post(&mut open.control, "a", "@human", "the build is red");
    until_rows(|rows| rows.iter().any(|row| is_message(row, asked)));
    until_asking(1);
    assert_eq!(unread(&mut open.control), 1, "read before it was on screen");

    see("window-1", asked, true);
    until_read(&open.daemon, "it to be read once it was on screen");
}

#[test]
fn a_conversation_opens_with_every_message_that_waits() {
    let mut open = Open::built();
    let first = post(&mut open.control, "a", "@human", "the first");
    for n in 0..405 {
        post(&mut open.control, "a", "b", &format!("message {n}"));
    }
    until_asking(1);
    show("window-1");
    until_loaded("window-1");
    let told = conversation("window-1");
    let kinds: Vec<&str> = told.rows.iter().map(kind).collect();
    assert!(told.rows.iter().any(|row| is_message(row, first)), "the thread holds {kinds:?}");
    assert!(kinds.contains(&"unread"), "no unread line in {kinds:?}");
}

/// Messages that arrive while Zeno is behind another app are not drawn yet when it comes back.
#[test]
fn coming_back_to_a_conversation_left_at_its_end_reads_nothing_new_until_it_is_on_screen() {
    let mut open = Open::built();
    assert_ok(&answer(focus(true)));
    let drawn = post(&mut open.control, "a", "@human", "ok to merge?");
    show("window-1");
    until_rows(|rows| rows.iter().any(|row| is_message(row, drawn)));
    see("window-1", drawn, true);
    until_read(&open.daemon, "the message on screen to be read");

    assert_ok(&answer(focus(false)));
    post(&mut open.control, "a", "@human", "the build is red");
    let last = post(&mut open.control, "b", "@human", "and so is the deploy");
    until_asking(2);
    assert_ok(&answer(focus(true)));
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 2, "coming back read what had not been drawn");

    see("window-1", last, true);
    until_read(&open.daemon, "both to be read once they were on screen");
}

#[test]
fn a_message_arriving_while_the_conversation_is_read_is_read_once() {
    let reads = Arc::new(AtomicUsize::new(0));
    let (mut open, relay) = Open::relayed(|daemon| {
        let reads = Arc::clone(&reads);
        daemon.withholding_answers_where(move |request| {
            if is_a_read_by_the_human(request) {
                reads.fetch_add(1, Ordering::SeqCst);
            }
            false
        })
    });
    assert_ok(&answer(focus(true)));
    show("window-1");
    until_loaded("window-1");
    see("window-1", 0, true);
    let before = reads.load(Ordering::SeqCst);

    let asked = post(&mut open.control, "a", "@human", "ok to merge?");
    until_rows(|rows| rows.iter().any(|row| is_message(row, asked)));
    until_read(&open.daemon, "the message to be read while the conversation is read");
    until_heard(&open.daemon, "p2");
    until_requests_taken();

    assert_eq!(reads.load(Ordering::SeqCst) - before, 1, "read once, not twice");
    drop(relay);
}

#[test]
fn a_second_window_on_the_group_reads_nothing_until_it_comes_to_the_front() {
    let mut open = Open::built();
    open_second_window(&open.daemon);
    assert_ok(&answer(focus(true)));
    let asked = post(&mut open.control, "a", "@human", "ok to merge?");

    show("window-2");
    until(
        "the second window's conversation to load",
        || conversation("window-2").rows.len() > 1,
        || format!("window-2 was told {:?}", conversation("window-2")),
    );
    see("window-2", asked, true);
    until_requests_taken();
    assert_eq!(unread(&mut open.control), 1, "a window that is not in front reads nothing");

    assert_ok(&answer_in("window-2", focus(true)));
    until_read(&open.daemon, "the group to be read once its window comes to the front");
}

#[test]
fn asking_from_another_window_focuses_the_existing_pane() {
    let mut open = Open::built();
    open_second_window(&open.daemon);
    let before = open_group("window-1", "g");
    until_loaded("window-1");
    let pane_count = snapshot(&mut open.control).panes.len();

    let after = open_group("window-2", "g");
    assert_eq!(after, before);
    assert_eq!(snapshot(&mut open.control).panes.len(), pane_count);
}

#[test]
fn opening_a_conversation_reports_its_closed_window() {
    let mut open = Open::built();
    open_second_window(&open.daemon);
    let before = open_group("window-2", "g");
    let pane_count = snapshot(&mut open.control).panes.len();
    assert_ok(&answer_in("window-2", request::Payload::CloseWindow(CloseWindow {})));

    assert_eq!(open_group("window-1", "g"), before);
    assert!(events().iter().any(|event| matches!(
        &event.payload,
        Some(event::Payload::ReopenWindow(asked))
            if asked.name == before.window && asked.show == before.pane_id
    )));
    assert_eq!(snapshot(&mut open.control).panes.len(), pane_count);
}

#[test]
fn a_closed_conversation_cannot_reopen_beside_its_replacement() {
    let mut open = Open::built();
    let original = open_group("window-1", "g");
    assert_ok(&answer(leave()));
    let closed =
        match answer(request::Payload::ReadClosedPanes(zeno::proto::ReadClosedPanes {})).payload {
            Some(response::Payload::ClosedPanes(list)) => list.panes,
            other => panic!("closed panes answered {other:?}"),
        };
    let closed_original = closed.iter().find(|pane| pane.pane_id == original.pane_id);
    assert_eq!(
        closed_original.map(|pane| pane.conversation_group.as_str()),
        Some("g"),
        "{closed:?}"
    );
    let replacement = open_group("window-1", "g");
    assert_ne!(replacement.pane_id, original.pane_id);
    let reopen = || {
        answer(request::Payload::ReopenPane(ReopenPane {
            pane: original.pane_id.clone(),
            take_focus: true,
        }))
    };

    let Some(response::Payload::Failure(refused)) = reopen().payload else {
        panic!("reopening created a second pane for the same group");
    };
    assert!(refused.reason.contains(&replacement.callsign), "{refused:?}");
    assert_eq!(snapshot(&mut open.control).panes.len(), 2);

    assert_ok(&answer(leave()));
    let Some(response::Payload::Reopened(reopened)) = reopen().payload else {
        panic!("the original pane could not reopen after the replacement closed");
    };
    assert_eq!(reopened.pane_id, original.pane_id);
}

/// The tab's first pane would send the next words typed to an agent the person was not with.
#[test]
fn leaving_a_conversation_returns_to_the_pane_it_was_opened_from() {
    let _open = opened_from_the_middle_of_three_panes();

    assert_ok(&answer(leave()));

    until_shown("window-1", "");
    assert_eq!(view("window-1").keyboard_pane_id, "p2");
}

/// A conversation zoomed to read it takes its zoom with it, and the split it covered comes back.
#[test]
fn leaving_a_zoomed_conversation_returns_to_the_pane_it_was_opened_from() {
    let mut open = opened_from_the_middle_of_three_panes();
    let conversation = view("window-1").keyboard_pane_id;
    assert_ok(&answer(request::Payload::ZoomPane(ZoomPane::default())));
    until(
        "the conversation to be zoomed",
        || view("window-1").zoomed_pane_ids == [conversation.clone()],
        || format!("the view is {:?}", view("window-1")),
    );

    assert_ok(&answer(leave()));

    until_shown("window-1", "");
    until(
        "the tab to be zoomed on nothing",
        || view("window-1").zoomed_pane_ids.is_empty(),
        || format!("the view is {:?}", view("window-1")),
    );
    assert_eq!(view("window-1").keyboard_pane_id, "p2");
    assert_eq!(snapshot(&mut open.control).panes.len(), 3);
}

/// Its tab closes with it, and the tab beside it is not the one the person was in.
#[test]
fn leaving_a_conversation_in_its_own_tab_returns_to_the_pane_it_was_opened_from() {
    let _open = opened_in_its_own_tab_from_the_first_of_three();

    assert_ok(&answer(leave()));

    until_shown("window-1", "");
    until(
        "the keyboard to go back to p1",
        || view("window-1").keyboard_pane_id == "p1",
        || format!("the view is {:?}", view("window-1")),
    );
}

/// A conversation hidden out of a tab of its own is still open, and the keyboard goes where it does
/// after hiding any other pane, though its tab closes just as when it is left.
#[test]
fn hiding_a_conversation_is_not_leaving_it() {
    let _open = opened_in_its_own_tab_from_the_first_of_three();

    assert_ok(&answer(request::Payload::HidePane(HidePane {
        pane_id: view("window-1").keyboard_pane_id,
        ..HidePane::default()
    })));

    until_shown("window-1", "");
    assert_eq!(view("window-1").keyboard_pane_id, "p3");
}

/// The tab was closed, and not the conversation left, so the keyboard goes to the tab beside it as
/// after closing any other.
#[test]
fn closing_a_tab_with_a_conversation_and_the_pane_it_was_opened_from_is_not_leaving_it() {
    let mut open = Open::built();
    for (pane, tab) in [("p2", "t2"), ("p3", "t3"), ("p4", "t4")] {
        make(&mut open.control, create(pane, in_new_tab(tab)));
    }
    keyboard_on("p1");
    keyboard_on("p3");
    let conversation = open_group("window-1", "g");
    until_shown("window-1", "g");
    assert_eq!(view("window-1").keyboard_pane_id, conversation.pane_id);

    assert_ok(&answer(request::Payload::CloseTab(CloseTab::default())));

    until_shown("window-1", "");
    // What the daemon says of a later pane comes after all it had to say of the closed tab.
    make(&mut open.control, create("p5", in_new_tab("t5")));
    until(
        "the window to list p5",
        || lists("p5"),
        || format!("the view is {:?}", view("window-1")),
    );
    let keyboard = view("window-1").keyboard_pane_id;
    assert!(["p2", "p4"].contains(&keyboard.as_str()), "the keyboard went to {keyboard}");
}

fn lists(pane: &str) -> bool {
    let read = answer(request::Payload::ReadWindow(ReadWindow::default()));
    let Some(response::Payload::Window(window)) = read.payload else {
        panic!("reading the window answered {read:?}");
    };
    window.panes.iter().any(|listed| listed.pane_id == pane)
}

/// The pane menu and a program close a conversation as they close any pane.
#[test]
fn a_conversation_closed_as_a_pane_returns_the_keyboard_too() {
    let _open = opened_from_the_middle_of_three_panes();
    let conversation = view("window-1").keyboard_pane_id;

    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: conversation,
        ..Default::default()
    })));

    until_shown("window-1", "");
    assert_eq!(view("window-1").keyboard_pane_id, "p2");
}

/// `g`'s conversation in a tab of its own, opened with the keyboard in the first of three tabs.
fn opened_in_its_own_tab_from_the_first_of_three() -> Open {
    let mut open = Open::built();
    make(&mut open.control, create("p2", in_new_tab("t2")));
    make(&mut open.control, create("p3", in_new_tab("t3")));
    keyboard_on("p2");
    keyboard_on("p1");
    let shown = answer(request::Payload::ShowConversation(ShowConversation {
        group: "g".into(),
        placement: "tab".into(),
        ..Default::default()
    }));
    let Some(response::Payload::Opened(opened)) = shown.payload else {
        panic!("showing the conversation answered {shown:?}");
    };
    until_shown("window-1", "g");
    assert_eq!(view("window-1").keyboard_pane_id, opened.pane_id);
    open
}

/// `g`'s conversation, opened with the keyboard on the second of three panes side by side.
fn opened_from_the_middle_of_three_panes() -> Open {
    let mut open = Open::built();
    make(&mut open.control, create("p2", beside("p1", Side::Right)));
    make(&mut open.control, create("p3", beside("p2", Side::Right)));
    for pane in ["p1", "p3", "p2"] {
        keyboard_on(pane);
    }
    let conversation = open_group("window-1", "g");
    until_shown("window-1", "g");
    assert_eq!(view("window-1").keyboard_pane_id, conversation.pane_id);
    open
}

fn keyboard_on(pane: &str) {
    until(
        &format!("the keyboard to go to {pane}"),
        || {
            answer(request::Payload::FocusPane(FocusPane {
                pane_id: pane.into(),
                ..Default::default()
            }));
            view("window-1").keyboard_pane_id == pane
        },
        || format!("the view is {:?}", view("window-1")),
    );
}

/// A conversation's messages do not say which machine their links are about.
#[test]
fn a_link_is_not_opened_for_a_conversation_pane() {
    let _open = Open::built();
    let shown = open_group("window-1", "g");
    let answered = answer(request::Payload::OpenPaneLink(OpenPaneLink {
        daemon_id: "local".into(),
        pane_id: shown.pane_id,
        url: "http://localhost:3000/app".into(),
    }));
    let Some(response::Payload::Failure(refused)) = &answered.payload else {
        panic!("a conversation pane's link was taken: {answered:?}");
    };
    assert!(refused.reason.contains("conversation"), "{refused:?}");
}

#[test]
fn leaving_and_showing_a_group_again_at_once_leaves_one_follow() {
    let follows = Arc::new(AtomicUsize::new(0));
    let (mut open, relay) = Open::relayed(|daemon| {
        let follows = Arc::clone(&follows);
        daemon.withholding_answers_where(move |request| {
            if is_a_follow(request) {
                follows.fetch_add(1, Ordering::SeqCst);
            }
            false
        })
    });
    show("window-1");
    until_loaded("window-1");
    until_follows(&follows, 1);

    // Within one of the follow's waits, so the thread following the first log is still in one.
    answer(leave());
    show("window-1");
    until_loaded("window-1");
    until_follows(&follows, 2);
    until_follow_connections(&open.daemon, 1, 1);
    let seq = post(&mut open.control, "a", "b", "after showing it again");
    until_rows(|rows| rows.iter().any(|row| is_message(row, seq)));
    until_follows(&follows, 3);

    assert_eq!(
        follows.load(Ordering::SeqCst),
        3,
        "one follow for each log, and one more once the post arrived: a second thread follows too"
    );
    drop(relay);
}

#[test]
fn a_group_the_human_is_not_in_is_refused_naming_those_they_are_in() {
    let fetched = Arc::new(Mutex::new(Vec::new()));
    let (_open, relay) = Open::relayed(|daemon| {
        let fetched = Arc::clone(&fetched);
        daemon.withholding_answers_where(move |request| {
            fetched.lock().unwrap().extend(first_page_of(request));
            false
        })
    });

    let refused = answer_in(
        "window-1",
        request::Payload::ShowConversation(ShowConversation {
            daemon_id: String::new(),
            group: "gg".to_string(),
            ..Default::default()
        }),
    );
    let Some(response::Payload::Failure(failure)) = &refused.payload else {
        panic!("showing a group nobody made answered {refused:?}");
    };
    assert!(
        failure.reason.contains("no group called gg") && failure.reason.contains("are g"),
        "and says which groups there are: {}",
        failure.reason
    );
    assert!(view("window-1").conversation_group.is_empty(), "the window shows its panes");
    // Asked for after anything the refusal set off.
    show("window-1");
    until_loaded("window-1");
    assert_eq!(*fetched.lock().unwrap(), ["g"], "and nothing fetches a log for it");
    drop(relay);
}

#[test]
fn choosing_a_pane_that_is_not_there_leaves_the_human_reading() {
    let open = Open::built();
    show("window-1");
    until_shown("window-1", "g");

    let refused = answer(request::Payload::FocusPane(FocusPane {
        daemon_id: "local".to_string(),
        pane_id: "p404".to_string(),
        without_waiting: false,
    }));
    assert!(
        matches!(refused.payload, Some(response::Payload::Failure(_))),
        "going to a pane nobody made answered {refused:?}"
    );
    until_heard(&open.daemon, "p2");
    assert_eq!(view("window-1").conversation_group, "g", "the window still shows the group");
}

#[test]
fn another_pane_with_the_keyboard_leaves_the_conversation_visible_and_unread() {
    let mut open = Open::built();
    let conversation = open_group("window-1", "g");
    until_loaded("window-1");
    assert_ok(&answer(focus(true)));
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        daemon_id: "local".to_string(),
        pane_id: "p1".to_string(),
        without_waiting: false,
    })));
    until_shown("window-1", "");
    assert_eq!(view("window-1").keyboard_pane_id, "p1");

    let seq = post(&mut open.control, "a", "@human", "can you read this?");
    until_rows(|rows| rows.iter().any(|row| is_message(row, seq)));
    assert_eq!(unread(&mut open.control), 1);
    assert_eq!(open_group("window-1", "g"), conversation);
    see("window-1", seq, true);
    until_read(&open.daemon, "the newly focused conversation to be read");
}

#[test]
fn typing_in_the_message_box_is_answered_with_the_draft_and_sends_no_event() {
    let mut open = Open::built();
    post(&mut open.control, "a", "@human", "ok to merge?");
    show("window-1");
    until(
        "the members and the opening draft",
        || {
            conversation("window-1").header.is_some_and(|header| header.members_known)
                && message_box("window-1").draft.is_some()
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    let opened = message_box("window-1").draft.unwrap_or_default();
    let to: Vec<&str> = opened.to.iter().map(|to| to.name.as_str()).collect();
    assert_eq!(to, ["a"], "it opens addressed to whoever last wrote to the human");

    let told = told_count();
    let typed = answer(save_draft("@b ", 3, &["a"]));
    let Some(response::Payload::Draft(draft)) = typed.payload else {
        panic!("a draft was answered with {typed:?}");
    };
    let to: Vec<&str> = draft.to.iter().map(|to| to.name.as_str()).collect();
    assert_eq!((draft.text.as_str(), to.as_slice(), draft.cursor), ("", &["b"][..], 0));
    assert_eq!(told_count(), told, "typing sent the shell no event");
}

#[test]
fn choosing_a_completion_at_the_start_addresses_the_member() {
    let _open = Open::built();
    show("window-1");
    until_loaded("window-1");
    let typed = answer(save_draft("@", 1, &[]));
    let Some(response::Payload::Draft(typed)) = typed.payload else {
        panic!("typing answered {typed:?}");
    };
    let offered: Vec<&str> = typed.completions.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(offered, ["a", "b"], "both agents are offered");

    let chosen = answer(request::Payload::SaveDraft(SaveDraft {
        complete: "b".to_string(),
        ..draft_edit("@", 1, &[])
    }));
    let Some(response::Payload::Draft(draft)) = chosen.payload else {
        panic!("choosing a completion answered {chosen:?}");
    };
    let to: Vec<&str> = draft.to.iter().map(|to| to.name.as_str()).collect();
    assert_eq!((draft.text.as_str(), to.as_slice(), draft.cursor), ("", &["b"][..], 0));
}

#[test]
fn a_post_from_the_message_box_is_kept_and_its_draft_clears() {
    let mut open = Open::built();
    show("window-1");
    until_loaded("window-1");
    answer(save_draft("ship it", 7, &["a"]));

    let posted = answer(post_draft());
    let Some(response::Payload::Ok(ok)) = &posted.payload else {
        panic!("the post answered {posted:?}");
    };
    assert_eq!(ok.note, "nobody live heard it", "a joined with no wake socket, so nothing woke it");
    let (author, to, body) = entries(&mut open.control).pop().expect("the post is in the log");
    assert_eq!(
        (author.as_str(), to.as_slice(), body.as_str()),
        ("@human", &["a".to_string()][..], "ship it")
    );
    until(
        "the message box to say it was posted and clear",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Posted)
                && told.draft.is_some_and(|draft| draft.text.is_empty())
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

/// "Sent" under the box is about the post it last sent; once the human writes the next one,
/// it goes, and the field keeps what they wrote where they wrote it.
#[test]
fn the_box_says_where_its_last_post_stands_until_the_next_is_written() {
    let _open = Open::built();
    show("window-1");
    until_loaded("window-1");
    answer(save_draft("ship it", 7, &["a"]));
    answer(post_draft());
    until_sent("window-1", post_outcome::State::Posted);

    answer(save_draft("and", 2, &["a"]));
    until(
        "the outcome to go once the next draft is written",
        || {
            let told = message_box("window-1");
            told.sent.is_none() && told.draft.is_some_and(|draft| draft.cursor == 2)
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

/// The event taking "Sent" away can reach the shell after the answers to later letters, so its
/// draft has to say it is older than theirs.
#[test]
fn an_event_about_the_box_carries_an_older_revision_than_the_letters_typed_after_it() {
    let _open = Open::built();
    show("window-1");
    until_loaded("window-1");
    answer(save_draft("ship it", 7, &["a"]));
    answer(post_draft());
    until_sent("window-1", post_outcome::State::Posted);

    let typed = |text: &str| match answer(save_draft(text, 1, &["a"])).payload {
        Some(response::Payload::Draft(draft)) => draft.revision,
        other => panic!("typing answered {other:?}"),
    };
    let first = typed("a");
    let second = typed("ab");
    assert!(first < second, "revision {first}, then {second}");
    let told = message_box("window-1");
    assert_eq!(told.sent, None, "the outcome went with the first letter");
    assert_eq!(told.draft.map(|draft| draft.revision), Some(first));
}

/// A question's answers are drawn under it; picking one fills the message box, addressed to the
/// question's author, and the post is the answer with the note under it, carrying `answering`,
/// after which the question says the human answered it and offers nothing more.
#[test]
fn a_questions_answer_is_picked_into_the_message_box_and_posted_with_it() {
    let mut open = Open::built();
    let question = ask(&mut open.control, "run the contract tier?", &["Run it now", "Skip it"]);
    show("window-1");
    until_loaded("window-1");
    until(
        "the question's row to offer its answers",
        || {
            row("window-1", question)
                .is_some_and(|row| row.answers == ["Run it now", "Skip it"] && row.answerable)
        },
        || format!("the row is {:?}", row("window-1", question)),
    );

    let Some(response::Payload::Draft(picked)) = answer(pick(question, Some(1))).payload else {
        panic!("a pick answered with no draft");
    };
    let to: Vec<&str> = picked.to.iter().map(|to| to.name.as_str()).collect();
    assert_eq!(to, ["a"], "a pick addresses whoever asked");
    assert_eq!((picked.picked_question, picked.picked_answer.as_str()), (question, "Skip it"));
    assert!(picked.sendable, "an answer picked with no words is a whole reply");
    answer(save_draft("after lunch", 11, &["a"]));

    let posted = answer(post_draft());
    assert!(
        matches!(posted.payload, Some(response::Payload::Ok(_))),
        "the post answered {posted:?}"
    );
    let (author, to, body) = entries(&mut open.control).pop().expect("the post is in the log");
    assert_eq!(
        (author.as_str(), to.as_slice(), body.as_str()),
        ("@human", &["a".to_string()][..], "Answer: Skip it\n\nafter lunch")
    );
    let answering = match log(&mut open.control).pop().and_then(|entry| entry.what) {
        Some(What::Post(message)) => message.answering,
        _ => None,
    };
    assert_eq!(
        answering,
        Some(msg_request::Answering { question, answer: "Skip it".to_string() }),
        "named as the post's field, so every view can mark the question answered"
    );
    until(
        "the question's row to say the human answered it",
        || {
            row("window-1", question).is_some_and(|row| {
                (row.answered_by.as_str(), row.answered_with.as_str()) == ("you", "Skip it")
                    && !row.answerable
            })
        },
        || format!("the row is {:?}", row("window-1", question)),
    );
}

/// Zeno is never a recipient, so by its recipients alone an answer to it reached nobody.
#[test]
fn an_answer_to_a_question_of_zenos_own_is_shown_as_with_zeno() {
    let mut open = Open::built();
    let question = asked_by_zeno(&mut open.control, "otter crashed.", &["Restart it", "Leave it"]);
    show("window-1");
    until_loaded("window-1");
    until(
        "the question's row to offer its answers",
        || row("window-1", question).is_some_and(|row| row.answerable),
        || format!("the row is {:?}", row("window-1", question)),
    );
    answer(pick(question, Some(0)));

    let posted = answer(post_draft());
    let Some(response::Payload::Ok(ok)) = &posted.payload else {
        panic!("the post answered {posted:?}");
    };
    assert_eq!(ok.note, "Zeno has your answer: Restart it");
    until(
        "the message box to say that Zeno has the answer",
        || {
            message_box("window-1")
                .sent
                .is_some_and(|sent| sent.heard && sent.said == "Zeno has your answer: Restart it")
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

/// The draft keeps its pick whole, so a relaunch brings the answer back with the words.
#[test]
fn a_picked_answer_survives_a_relaunch() {
    let mut open = Open::built();
    let question = ask(&mut open.control, "ok to merge?", &["Merge", "Hold off"]);
    show("window-1");
    until_loaded("window-1");
    until(
        "the question's row",
        || row("window-1", question).is_some_and(|row| row.answerable),
        || format!("the row is {:?}", row("window-1", question)),
    );
    answer(pick(question, Some(0)));
    let arrangement = open.daemon.root().join("windows/window-1.toml");
    let drafts = open.daemon.root().join("holding/tabs.toml.drafts.toml");
    until(
        "the pick to be written down",
        || std::fs::read_to_string(&drafts).is_ok_and(|text| text.contains("Merge")),
        || std::fs::read_to_string(&drafts).unwrap_or_default(),
    );

    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window(&open.daemon.zeno_config(), &arrangement);
    show("window-1");
    until(
        "the pick to come back with the window",
        || {
            message_box("window-1").draft.is_some_and(|draft| {
                (draft.picked_question, draft.picked_answer.as_str()) == (question, "Merge")
            })
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

#[test]
fn a_post_the_daemon_refuses_keeps_its_draft() {
    let mut open = Open::built();
    show("window-1");
    until_loaded("window-1");
    let leave = Asked::Leave(msg_request::Leave { group: Some("g".to_string()) });
    expect(&mut open.control, msg(&named("a"), leave), daemon_proto::Outcome::Done);
    answer(save_draft("yes", 3, &["a"]));

    let refused = answer(post_draft());
    assert!(
        matches!(refused.payload, Some(response::Payload::Failure(_))),
        "a post to an author who left answered {refused:?}"
    );
    until(
        "the message box to say it was refused and keep its words",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Refused)
                && told.draft.is_some_and(|draft| draft.text == "yes")
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

/// The box opens addressed to whoever last wrote to the human (MIP-9, section 3; Fencil:
/// conversation-reading-and-composer-addressing), and that can
/// change while the conversation is not shown: a box the human never touched opens afresh.
#[test]
fn a_reopened_conversation_addresses_whoever_wrote_to_the_human_last() {
    let mut open = Open::built();
    post(&mut open.control, "a", "@human", "first");
    show("window-1");
    until_loaded("window-1");
    until_addressed("window-1", &["a"]);
    answer(leave());

    post(&mut open.control, "b", "@human", "and a question of mine");
    show("window-1");
    until_addressed("window-1", &["b"]);
}

/// An unaddressed post wakes the human when the group's policy rings them for its author, so
/// the first opening waits for the policy before choosing whom to address.
#[test]
fn the_first_opening_counts_whom_the_policy_rings_the_human_for() {
    let mut open = Open::built();
    let groups = control_answer(&mut open.control, Asked::Groups(msg_request::Groups {}));
    let Some(Answer::Groups(groups)) = groups.answer else { panic!("no groups: {groups:?}") };
    let mut policy = groups
        .groups
        .into_iter()
        .find(|group| group.group == "g")
        .and_then(|group| group.policy)
        .expect("g has a policy");
    policy.ring.insert("b".to_string(), msg_request::Names { names: vec!["@human".to_string()] });
    let set = Asked::GroupSet(msg_request::GroupSet {
        group: "g".to_string(),
        policy: Some(policy),
        ..Default::default()
    });
    expect(&mut open.control, msg(&the_human(), set), daemon_proto::Outcome::Done);
    post(&mut open.control, "a", "@human", "addressed to you");
    let read =
        Asked::Read(msg_request::Read { group: Some("g".to_string()), ..Default::default() });
    open.control.ask(msg(&named("b"), read));
    let unaddressed = Asked::Post(msg_request::Post {
        group: Some("g".to_string()),
        body: "rung for you by the policy".to_string(),
        ..Default::default()
    });
    expect(&mut open.control, msg(&named("b"), unaddressed), daemon_proto::Outcome::Done);

    show("window-1");
    until_loaded("window-1");
    until_addressed("window-1", &["b"]);
}

/// A group deleted while a window shows it is said to be gone there, and not asked after again.
#[test]
fn a_group_deleted_while_shown_is_said_to_be_gone() {
    let follows = Arc::new(AtomicUsize::new(0));
    let (mut open, relay) = Open::relayed(|daemon| {
        let follows = Arc::clone(&follows);
        daemon.withholding_answers_where(move |request| {
            if is_a_follow(request) {
                follows.fetch_add(1, Ordering::SeqCst);
            }
            false
        })
    });
    show("window-1");
    until_loaded("window-1");
    until_follows(&follows, 1);

    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    expect(&mut open.control, msg(&named("a"), delete), daemon_proto::Outcome::Done);
    until(
        "the conversation to say the group is gone",
        || {
            let shown = conversation("window-1");
            shown.failed == "g was deleted or you left it, so nothing more arrives here."
                && !shown.loading
        },
        || format!("window-1 was told {:?}", conversation("window-1")),
    );
    until_follow_connections(&open.daemon, 1, 0);
    assert_eq!(follows.load(Ordering::SeqCst), 1, "a gone group was asked after again");
    assert_ok(&answer(leave()));
    until_shown("window-1", "");
    drop(relay);
}

/// A group gone before its first page arrived shows why, with no spinner promising more.
#[test]
fn a_group_gone_before_its_log_arrived_is_not_still_loading() {
    let first_pages = Arc::new(AtomicUsize::new(0));
    let (mut open, relay) = Open::relayed(|daemon| {
        let first_pages = Arc::clone(&first_pages);
        daemon.withholding_answers_where(move |request| {
            is_a_first_page(request) && first_pages.fetch_add(1, Ordering::SeqCst) == 0
        })
    });
    zeno::testing::use_product_patience();
    show("window-1");
    until(
        "the first page to be asked for",
        || first_pages.load(Ordering::SeqCst) == 1,
        || "no first page was asked for".to_string(),
    );
    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    expect(&mut open.control, msg(&named("a"), delete), daemon_proto::Outcome::Done);
    until(
        "the conversation to say the group is gone, and stop loading",
        || {
            let shown = conversation("window-1");
            shown.failed == "g was deleted or you left it, so nothing more arrives here."
                && !shown.loading
        },
        || format!("window-1 was told {:?}", conversation("window-1")),
    );
    drop(relay);
}

/// With an answer picked, the post's body is composed from the pick and the note. A refusal
/// keeps the note the human wrote, not that body, so sending again does not write the answer
/// twice.
#[test]
fn a_refused_post_with_an_answer_picked_keeps_the_words_typed() {
    let mut open = Open::built();
    let question = ask(&mut open.control, "run the contract tier?", &["Run it now", "Skip it"]);
    show("window-1");
    until_loaded("window-1");
    until(
        "the question's row to offer its answers",
        || row("window-1", question).is_some_and(|row| row.answerable),
        || format!("the row is {:?}", row("window-1", question)),
    );
    answer(pick(question, Some(1)));
    answer(save_draft("after lunch", 11, &["a"]));
    let leave = Asked::Leave(msg_request::Leave { group: Some("g".to_string()) });
    expect(&mut open.control, msg(&named("a"), leave), daemon_proto::Outcome::Done);

    let refused = answer(post_draft());
    assert!(
        matches!(refused.payload, Some(response::Payload::Failure(_))),
        "a post to an author who left answered {refused:?}"
    );
    until_sent("window-1", post_outcome::State::Refused);
    let sent = message_box("window-1").sent.expect("the box says where its post stands");
    assert_eq!(sent.body, "after lunch");
}

#[test]
fn a_post_whose_answer_never_came_is_found_in_the_log_and_not_sent_twice() {
    // Takes the window's whole patience, ten seconds, because an answer it has stopped waiting for
    // is the case under test.
    let _turn = fresh();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let relay = daemon.withholding_answers_where(is_a_post_by_the_human);
    start_window(&relay.zeno_config(), &daemon.root().join("windows/window-1.toml"));
    group_of_three(&mut control);
    until_listed("g");
    show("window-1");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    answer(save_draft("yes", 3, &["a"]));

    let posted = answer(post_draft());
    let Some(response::Payload::Ok(ok)) = &posted.payload else {
        panic!("a post kept but never answered, then found in the log, answered {posted:?}");
    };
    assert!(ok.note.contains("never answered"), "and says so: {}", ok.note);
    let sent = entries(&mut control)
        .into_iter()
        .filter(|(author, _, body)| author == "@human" && body == "yes")
        .count();
    assert_eq!(sent, 1, "posted once and not sent again");
    until(
        "the draft to clear",
        || message_box("window-1").draft.is_some_and(|draft| draft.text.is_empty()),
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    drop(relay);
}

#[test]
fn words_written_while_a_post_is_on_its_way_stay_once_it_is_kept() {
    let (_open, relay) = Open::relayed(|daemon| {
        daemon.delaying_answers_where(is_a_post_by_the_human, Duration::from_millis(1500))
    });
    show("window-1");
    until_loaded("window-1");
    answer(save_draft("ship it", 7, &["a"]));

    let posting = std::thread::spawn(|| answer(post_draft()));
    until_sent("window-1", post_outcome::State::Pending);
    answer(save_draft("and the docs", 12, &["a"]));
    assert_ok(&posting.join().expect("the post's thread"));

    until(
        "the post to be kept, with what was written since still in the box",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Posted)
                && told.draft.is_some_and(|draft| draft.text == "and the docs")
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    drop(relay);
}

#[test]
fn words_written_while_a_post_went_unanswered_stay_once_the_log_settles_it() {
    // Up to twenty seconds: the client's whole patience for the post, and again for the read
    // that looks for it in the log, both withheld so that only the follow can settle it.
    let reads_withheld = Arc::new(AtomicBool::new(false));
    let (mut open, relay) = Open::relayed(|daemon| {
        let reads_withheld = Arc::clone(&reads_withheld);
        daemon.withholding_answers_where(move |request| {
            is_a_post_by_the_human(request)
                || (reads_withheld.load(Ordering::SeqCst) && is_a_log_read_by_the_human(request))
        })
    });
    show("window-1");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    reads_withheld.store(true, Ordering::SeqCst);
    answer(save_draft("yes", 3, &["a"]));

    let posting = std::thread::spawn(|| answer(post_draft()));
    until_sent("window-1", post_outcome::State::Pending);
    answer(save_draft("no, wait", 8, &["a"]));
    let unanswered = posting.join().expect("the post's thread");
    assert!(
        !matches!(unanswered.payload, Some(response::Payload::Ok(_))),
        "a post with no answer and no log to find it in answered {unanswered:?}"
    );
    // Something new in the log has the conversation look for the post again.
    post(&mut open.control, "b", "@human", "and another thing");

    until(
        "the post to settle as kept, with what was written since still in the box",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Posted)
                && told.draft.is_some_and(|draft| draft.text == "no, wait")
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    drop(relay);
}

#[test]
fn an_unanswered_post_whose_entry_came_while_it_was_pending_settles() {
    // Up to twenty seconds, for the reason the test above gives. Nothing is posted afterwards, so
    // only the entry the follow brought while the post was pending can settle it.
    let reads_withheld = Arc::new(AtomicBool::new(false));
    let (_open, relay) = Open::relayed(|daemon| {
        let reads_withheld = Arc::clone(&reads_withheld);
        daemon.withholding_answers_where(move |request| {
            is_a_post_by_the_human(request)
                || (reads_withheld.load(Ordering::SeqCst) && is_a_log_read_by_the_human(request))
        })
    });
    show("window-1");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    reads_withheld.store(true, Ordering::SeqCst);
    answer(save_draft("yes", 3, &["a"]));

    let unanswered = answer(post_draft());
    assert!(
        !matches!(unanswered.payload, Some(response::Payload::Ok(_))),
        "a post with no answer and no log to find it in answered {unanswered:?}"
    );

    until(
        "the post to settle from the entry the follow already brought",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Posted)
                && told.draft.is_some_and(|draft| draft.text.is_empty())
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    drop(relay);
}

/// A post whose answer never came stays unknown after the conversation is left, and nothing
/// follows the group then; showing it again fetches the page that says whether it was kept.
#[test]
fn an_unanswered_post_settles_when_the_conversation_is_shown_again() {
    // Up to twenty seconds, for the reason the tests above give. The follow is never answered,
    // so only the page fetched on showing the group again can settle the post.
    let reads_withheld = Arc::new(AtomicBool::new(false));
    let (_open, relay) = Open::relayed(|daemon| {
        let reads_withheld = Arc::clone(&reads_withheld);
        daemon.withholding_answers_where(move |request| {
            is_a_post_by_the_human(request)
                || is_a_follow(request)
                || (reads_withheld.load(Ordering::SeqCst) && is_a_log_read_by_the_human(request))
        })
    });
    let pane = open_group("window-1", "g");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    reads_withheld.store(true, Ordering::SeqCst);
    answer(save_draft("yes", 3, &["a"]));
    let unanswered = answer(post_draft());
    assert!(
        !matches!(unanswered.payload, Some(response::Payload::Ok(_))),
        "a post with no answer and no log to find it in answered {unanswered:?}"
    );
    until_sent("window-1", post_outcome::State::Unknown);
    answer(leave());

    reopen_conversation("window-1", &pane.pane_id);
    until(
        "the post to settle from the page fetched on showing the group again",
        || {
            let told = message_box("window-1");
            told.sent.is_some_and(|sent| sent.state() == post_outcome::State::Posted)
                && told.draft.is_some_and(|draft| draft.text.is_empty())
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
    drop(relay);
}

#[test]
fn two_conversation_splits_keep_two_drafts_across_relaunch() {
    let mut open = Open::built();
    let join =
        Asked::Join(msg_request::Join { group: Some("other".to_string()), ..Default::default() });
    expect(&mut open.control, msg(&the_human(), join), daemon_proto::Outcome::Done);
    until_listed("other");
    let first = open_group("window-1", "g");
    until_loaded("window-1");
    answer(save_draft("from one", 8, &[]));
    let second = open_group("window-1", "other");
    until_shown("window-1", "other");
    let mut other = draft_edit("from two", 8, &[]);
    other.group = "other".to_string();
    answer(request::Payload::SaveDraft(other));
    assert_ne!(first.pane_id, second.pane_id);

    let arrangement = open.daemon.root().join("windows/window-1.toml");
    let drafts = open.daemon.root().join("holding/tabs.toml.drafts.toml");
    until(
        "both drafts to be written down",
        || {
            std::fs::read_to_string(&drafts)
                .is_ok_and(|text| text.contains("from one") && text.contains("from two"))
        },
        || std::fs::read_to_string(&drafts).unwrap_or_default(),
    );

    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window(&open.daemon.zeno_config(), &arrangement);
    until(
        "both visible panes to recover their own drafts",
        || {
            let events = events();
            [("g", "from one"), ("other", "from two")].into_iter().all(|(group, text)| {
                events.iter().any(|event| {
                    matches!(&event.payload, Some(event::Payload::MessageBoxChanged(box_))
                        if box_.group == group && box_.draft.as_ref().is_some_and(|draft| draft.text == text))
                })
            })
        },
        || format!("events show {:?}", events()),
    );
}

#[test]
fn a_conversation_carries_its_draft_and_pending_post_to_the_other_window() {
    let (open, _relay) =
        Open::relayed(|daemon| daemon.withholding_answers_where(is_a_post_by_the_human));
    open_second_window(&open.daemon);
    let pane = open_group("window-1", "g");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    let reply = "reply in progress";
    answer(save_draft(reply, reply.chars().count().try_into().unwrap(), &[]));
    let post = std::thread::spawn(|| answer(post_draft()));
    until_sent("window-1", post_outcome::State::Pending);

    let tab = view("window-1").tab_id;
    assert_ok(&answer(request::Payload::MoveTab(MoveTab {
        tab_id: tab,
        window: "window-2".into(),
        ..MoveTab::default()
    })));
    assert_eq!(open_group("window-2", "g").pane_id, pane.pane_id);
    until_sent("window-2", post_outcome::State::Pending);
    assert_eq!(message_box("window-2").draft.unwrap().text, reply);

    post.join().expect("posting thread finished");
    until_sent("window-2", post_outcome::State::Posted);
    assert!(message_box("window-2").draft.unwrap().text.is_empty());
}

#[test]
fn a_replacement_pane_does_not_overwrite_the_closed_panes_draft() {
    let open = Open::built();
    open_second_window(&open.daemon);
    let closed = open_group("window-2", "g");
    until_loaded("window-2");
    let words = "keep these words";
    assert_ok(&answer_in("window-2", save_draft(words, 16, &[])));
    assert_ok(&answer_in("window-2", leave()));

    show("window-1");
    until_loaded("window-1");
    assert_ok(&answer(save_draft("different words", 15, &[])));
    assert_ok(&answer(request::Payload::MoveTab(MoveTab {
        tab_id: view("window-1").tab_id,
        window: "window-2".into(),
        ..MoveTab::default()
    })));
    show("window-2");
    until_draft("window-2", "different words");
    assert_ok(&answer_in("window-2", leave()));
    reopen_conversation("window-2", &closed.pane_id);
    until_draft("window-2", words);
}

#[test]
fn a_conversation_opened_again_shows_the_draft_it_was_left_with() {
    let _open = Open::built();
    let left = open_group("window-1", "g");
    until_loaded("window-1");
    answer(save_draft("half a reply", 12, &["b"]));
    assert_ok(&answer(leave()));

    assert_ne!(open_group("window-1", "g").pane_id, left.pane_id);
    until_draft("window-1", "half a reply");
    until_addressed("window-1", &["b"]);
}

/// The draft of a pane that cannot come back is off the disk, and still the person's while the app
/// runs.
#[test]
fn a_draft_outlives_a_pane_that_cannot_be_reopened() {
    let (_turn, daemon) = closed_with_a_draft("reopen_closed_minutes = 0");
    show("window-1");
    until_draft("window-1", "never sent");
    drop(daemon);
}

/// The pane the draft was first written in still holds its copy when another pane sends it.
#[test]
fn a_draft_sent_from_another_pane_does_not_come_back() {
    let _open = Open::built();
    let first = open_group("window-1", "g");
    until_loaded("window-1");
    answer(save_draft("ship it", 7, &["a"]));
    assert_ok(&answer(leave()));
    show("window-1");
    until_draft("window-1", "ship it");
    assert_ok(&answer(post_draft()));
    assert_ok(&answer(leave()));
    until_shown("window-1", "");

    forget_events();
    reopen_conversation("window-1", &first.pane_id);
    until_loaded("window-1");
    until_draft("window-1", "");
}

/// The first pane keeps the words the second one went on from, and can still be reopened with them.
/// Opening the conversation after a relaunch must not take them for its latest draft.
#[test]
fn a_draft_finished_and_sent_in_another_pane_does_not_come_back_with_a_relaunch() {
    let mut open = Open::built();
    post(&mut open.control, "a", "@human", "ok to merge?");
    leave_a_draft("half a reply");
    show("window-1");
    until_draft("window-1", "half a reply");
    answer(save_draft("half a reply, done", 18, &["a"]));
    assert_ok(&answer(post_draft()));
    until_draft("window-1", "");
    assert_ok(&answer(leave()));
    until_shown("window-1", "");

    // Twice, since the second relaunch reads what the first one wrote.
    for _ in 0..2 {
        quit_and_relaunch(&mut open);
        show("window-1");
        until_loaded("window-1");
        until_draft("window-1", "");
        until_addressed("window-1", &["a"]);
        assert_ok(&answer(leave()));
        until_shown("window-1", "");
    }
}

#[test]
fn a_relaunch_brings_back_the_later_of_two_drafts() {
    let mut open = Open::built();
    leave_a_draft("the first go");
    show("window-1");
    until_draft("window-1", "the first go");
    answer(save_draft("a second, longer go", 19, &["a"]));
    assert_ok(&answer(leave()));
    until_shown("window-1", "");

    quit_and_relaunch(&mut open);
    show("window-1");
    until_draft("window-1", "a second, longer go");
}

fn leave_a_draft(text: &str) {
    show("window-1");
    until_loaded("window-1");
    answer(save_draft(text, u32::try_from(text.len()).unwrap(), &["a"]));
    assert_ok(&answer(leave()));
    until_shown("window-1", "");
}

fn quit_and_relaunch(open: &mut Open) {
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));
    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window(&open.daemon.zeno_config(), &open.daemon.root().join("windows/window-1.toml"));
}

#[test]
fn a_post_on_its_way_is_followed_by_the_pane_that_opens_next() {
    let (_open, relay) =
        Open::relayed(|daemon| daemon.withholding_answers_where(is_a_post_by_the_human));
    show("window-1");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    answer(save_draft("ship it", 7, &["a"]));
    let post = std::thread::spawn(|| answer(post_draft()));
    until_sent("window-1", post_outcome::State::Pending);
    assert_ok(&answer(leave()));
    until_shown("window-1", "");

    forget_events();
    show("window-1");
    until_sent("window-1", post_outcome::State::Pending);
    drop(relay);
    post.join().expect("the post is answered");
    until(
        "the new pane to hear what became of the post",
        || {
            message_box("window-1").sent.is_some_and(|sent| {
                !matches!(sent.state(), post_outcome::State::Pending | post_outcome::State::None)
            })
        },
        || format!("window-1 was told {:?}", message_box("window-1")),
    );
}

#[test]
fn a_conversations_draft_survives_a_move_from_a_closed_window() {
    let open = Open::built();
    open_second_window(&open.daemon);
    let opened = open_group("window-1", "g");
    until_loaded("window-1");
    let words = "before closing the window";
    assert_ok(&answer(save_draft(words, 25, &[])));
    let tab_id = view("window-1").tab_id;
    assert_ok(&answer_in("window-1", request::Payload::CloseWindow(CloseWindow {})));
    assert_ok(&answer_in(
        "window-2",
        request::Payload::MoveTab(MoveTab {
            tab_id,
            window: "window-2".into(),
            ..MoveTab::default()
        }),
    ));

    assert_eq!(open_group("window-2", "g").pane_id, opened.pane_id);
    until_draft("window-2", words);
}

#[test]
fn a_draft_in_a_tab_moved_to_a_closed_window_survives_app_relaunch() {
    let open = Open::built();
    open_second_window(&open.daemon);
    let opened = open_group("window-1", "g");
    until_loaded("window-1");
    let words = "moving to a closed window";
    assert_ok(&answer(save_draft(words, 25, &[])));
    assert_ok(&answer_in("window-2", request::Payload::CloseWindow(CloseWindow {})));
    assert_ok(&answer(request::Payload::MoveTab(MoveTab {
        tab_id: view("window-1").tab_id,
        window: "window-2".into(),
        ..MoveTab::default()
    })));
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));

    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window(&open.daemon.zeno_config(), &open.daemon.root().join("windows/window-1.toml"));
    open_second_window(&open.daemon);
    assert_eq!(open_group("window-2", "g").pane_id, opened.pane_id);
    until_draft("window-2", words);
}

fn until_draft(window: &str, text: &str) {
    until(
        "the window to show the draft",
        || message_box(window).draft.is_some_and(|draft| draft.text == text),
        || format!("{window} was told {:?}", message_box(window)),
    );
}

fn reopen_conversation(window: &str, pane: &str) {
    let answer = answer_in(
        window,
        request::Payload::ReopenPane(ReopenPane { pane: pane.into(), take_focus: true }),
    );
    let Some(response::Payload::Reopened(reopened)) = answer.payload else {
        panic!("the closed conversation did not reopen: {answer:?}");
    };
    assert_eq!(reopened.pane_id, pane);
}

#[test]
fn a_draft_written_just_before_quitting_is_kept() {
    let open = Open::built();
    show("window-1");
    until_loaded("window-1");
    let drafts = open.daemon.root().join("holding/tabs.toml.drafts.toml");

    answer(save_draft("last words", 10, &[]));
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));

    assert!(
        std::fs::read_to_string(&drafts).is_ok_and(|text| text.contains("last words")),
        "the draft was not written down before the quit, so it is gone on the next launch: {}",
        std::fs::read_to_string(&drafts).unwrap_or_default()
    );
}

/// A draft is what somebody typed and has not sent, so it is not kept on disk past the last
/// moment its pane could be reopened to show it.
#[test]
fn a_draft_is_forgotten_once_its_pane_cannot_come_back() {
    let written = drafts_after_closing_with("reopen_closed_minutes = 0");
    assert!(!written.contains("never sent"), "the drafts file holds: {written}");
}

/// A pane that can still be reopened brings its draft back, so the draft is kept until then.
#[test]
fn a_draft_is_kept_while_its_pane_can_be_reopened() {
    let written = drafts_after_closing_with("");
    assert!(written.contains("never sent"), "the drafts file holds: {written}");
}

/// What the drafts file holds once a conversation pane with a draft in it is closed and the app
/// quits, with `setting` in the config file.
fn drafts_after_closing_with(setting: &str) -> String {
    let (_turn, daemon) = closed_with_a_draft(setting);
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));
    std::fs::read_to_string(daemon.root().join("holding/tabs.toml.drafts.toml")).unwrap_or_default()
}

/// A window whose conversation pane was closed holding the draft "never sent".
fn closed_with_a_draft(setting: &str) -> (zeno::testing::Turn, Daemon) {
    let turn = fresh();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    start_window(&daemon.zeno_config_with(setting), &daemon.root().join("windows/window-1.toml"));
    group_of_three(&mut control);
    until_listed("g");
    show("window-1");
    until_loaded("window-1");
    assert_ok(&answer(save_draft("never sent", 10, &[])));

    assert_ok(&answer(leave()));
    until_shown("window-1", "");
    (turn, daemon)
}

#[test]
fn two_holding_records_in_one_directory_have_independent_drafts() {
    let open = Open::built();
    let root = open.daemon.root();
    let config = open.daemon.zeno_config();
    let arrangement = root.join("windows/window-1.toml");
    let first_record = root.join("holding/tabs.toml");
    let second_record = root.join("holding/other-tabs.toml");
    show("window-1");
    until_loaded("window-1");
    assert_ok(&answer(save_draft("first install", 13, &[])));
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));

    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window_with_holders(&config, &arrangement, &second_record);
    show("window-1");
    until_draft("window-1", "");
    assert_ok(&answer(save_draft("second install", 14, &[])));
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));

    open.turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    start_window_with_holders(&config, &arrangement, &first_record);
    show("window-1");
    until_draft("window-1", "first install");
}

#[test]
fn a_long_group_is_paged_newest_first() {
    let mut open = Open::built();
    let first = post(&mut open.control, "a", "@human", "the first");
    for n in 0..205 {
        post(&mut open.control, "a", "@human", &format!("message {n}"));
    }
    let read =
        Asked::Read(msg_request::Read { group: Some("g".to_string()), ..Default::default() });
    expect(&mut open.control, msg(&the_human(), read), daemon_proto::Outcome::Done);
    until(
        "the window to hear that nothing waits",
        || asking_groups().is_empty(),
        || format!("{:?} still ask", asking_groups()),
    );
    show("window-1");
    until_loaded("window-1");
    let told = conversation("window-1");
    assert!(told.earlier, "the first page leaves out the oldest entries");
    assert!(!told.rows.iter().any(|row| is_message(row, first)));

    assert_ok(&answer(request::Payload::LoadEarlier(LoadEarlier {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
    })));
    until(
        "the page before to arrive",
        || conversation("window-1").rows.iter().any(|row| is_message(row, first)),
        || format!("the earliest row is {:?}", conversation("window-1").rows.get(1)),
    );
}

#[test]
fn the_members_column_says_why_an_agent_has_not_read_and_where_it_is() {
    let mut open = Open::detecting();
    let join = Asked::Join(msg_request::Join {
        group: Some("g".to_string()),
        ..msg_request::Join::default()
    });
    expect(&mut open.control, msg(&in_pane("p1"), join), daemon_proto::Outcome::Done);
    let asked = post(&mut open.control, "a", "p1", "can you look?");
    show("window-1");
    let agent = || members("window-1").members.into_iter().find(|member| member.name == "p1");
    until(
        "the members column to say the agent in p1 has not read",
        || agent().is_some_and(|member| member.unread_first == asked),
        || format!("the members are {:?}", members("window-1")),
    );
    let agent = agent().unwrap_or_default();
    assert!(!agent.unread_why.is_empty(), "the daemon's reason comes with it: {agent:?}");
    assert_eq!((agent.daemon_id.as_str(), agent.pane_id.as_str()), ("local", "p1"));
    assert_ne!(agent.shown, "p1", "an agent is shown by its callsign, not its pane's id");
}

#[test]
fn what_the_daemon_wakes_the_human_for_is_what_the_thread_leaves_unfolded() {
    // The thread decides which unaddressed messages woke the human from the group's policy, as
    // the daemon does when it tells the window what waits; a fold that disagreed would hide a
    // message the daemon raised for the human, and nothing would say so.
    let mut open = Open::built();
    let mut ring = std::collections::HashMap::new();
    ring.insert("director".to_string(), names(&["@human"]));
    ring.insert("*".to_string(), names(&["director"]));
    let policy = msg_request::Policy {
        ring,
        allow: std::collections::HashMap::from([("*".to_string(), names(&["*"]))]),
        membership: vec!["*".to_string()],
        ..msg_request::Policy::default()
    };
    let made = Asked::GroupNew(msg_request::GroupNew {
        group: "crew".to_string(),
        policy: Some(policy),
        paused: false,
        ..Default::default()
    });
    expect(&mut open.control, msg(&named("director"), made), daemon_proto::Outcome::Done);
    for (caller, name) in [(the_human(), "@human"), (named("a"), "a"), (named("b"), "b")] {
        let join = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("crew".to_string()),
        });
        expect(&mut open.control, msg(&caller, join), daemon_proto::Outcome::Done);
    }
    // Every run of agents' messages between the director's is two or more long, so each folds
    // unless the thread thinks it woke the human.
    for author in ["director", "a", "b", "director", "a", "b", "a", "director"] {
        let read = Asked::Read(msg_request::Read {
            group: Some("crew".to_string()),
            ..Default::default()
        });
        open.control.ask(msg(&named(author), read));
        let asked = Asked::Post(msg_request::Post {
            group: Some("crew".to_string()),
            body: format!("from {author}"),
            ..Default::default()
        });
        expect(&mut open.control, msg(&named(author), asked), daemon_proto::Outcome::Done);
    }
    let notice = snapshot(&mut open.control)
        .human
        .into_iter()
        .find(|notice| notice.group == "crew")
        .expect("the daemon says what waits for the human in crew");
    until_listed("crew");

    let shown = answer_in(
        "window-1",
        request::Payload::ShowConversation(ShowConversation {
            daemon_id: String::new(),
            group: "crew".to_string(),
            ..Default::default()
        }),
    );
    assert!(matches!(shown.payload, Some(response::Payload::Opened(_))), "{shown:?}");
    let rows = until_rows(|rows| {
        rows.iter().filter(|row| kind(row) == "message").count() as u64 >= notice.count
            && rows.iter().any(|row| kind(row) == "fold")
    });
    let unfolded: Vec<u64> = rows
        .iter()
        .filter_map(|row| match &row.kind {
            Some(conversation_row::Kind::Message(message)) => Some(message.seq),
            _ => None,
        })
        .collect();

    assert_eq!(
        (unfolded.len() as u64, unfolded.first().copied(), unfolded.last().copied()),
        (notice.count, Some(notice.first), Some(notice.last)),
        "the daemon woke the human for {notice:?}, and the thread left {unfolded:?} unfolded"
    );
}

#[test]
fn pausing_from_the_header_marks_the_group_paused() {
    let _open = Open::built();
    show("window-1");
    until_loaded("window-1");
    assert_ok(&answer(request::Payload::PauseGroup(PauseGroup {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        paused: true,
    })));
    until(
        "the header to say the group is paused",
        || conversation("window-1").header.is_some_and(|header| header.paused),
        || format!("the header is {:?}", conversation("window-1").header),
    );
}

/// What a person reads when a machine never answers says only what may have happened: a group
/// leaves their list once it was left or deleted, and by nothing else.
#[test]
fn an_unanswered_request_says_what_may_have_been_done_by_that_request() {
    // Takes the window's whole patience, ten seconds a request.
    let (_open, relay) = Open::relayed(|daemon| {
        daemon.withholding_answers_where(|request| {
            matches!(
                &request.service,
                Some(Service::Msg(daemon_proto::MsgRequest {
                    request: Some(Asked::Pause(_) | Asked::Leave(_)),
                    ..
                }))
            )
        })
    });
    show("window-1");
    until_loaded("window-1");
    zeno::testing::use_product_patience();
    let unanswered = |payload: request::Payload| match answer(payload).payload {
        Some(response::Payload::Unanswered(unanswered)) => unanswered.reason,
        other => panic!("a request whose answer was withheld answered {other:?}"),
    };

    let paused = unanswered(request::Payload::PauseGroup(PauseGroup {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        paused: true,
    }));
    assert!(paused.ends_with("; it may still have done it"), "{paused}");

    let left = unanswered(request::Payload::LeaveGroup(LeaveGroup {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
    }));
    assert!(left.contains("in which case the group leaves the window's list"), "{left}");
    drop(relay);
}

/// A window on a daemon holding `g`, with the human, `a` and `b` in it.
struct Open {
    turn: zeno::testing::Turn,
    daemon: Daemon,
    control: Control,
}

impl Open {
    fn built() -> Open {
        let turn = fresh();
        let daemon = Daemon::start_built();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        until_text(&mut control, "p1", "$");
        start_window(&daemon.zeno_config(), &daemon.root().join("windows/window-1.toml"));
        group_of_three(&mut control);
        until_listed("g");
        Open { turn, daemon, control }
    }

    /// The same, with the window reaching the daemon through a relay made from it.
    fn relayed(relay: impl FnOnce(&Daemon) -> Relay) -> (Open, Relay) {
        let turn = fresh();
        let daemon = Daemon::start_built();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        until_text(&mut control, "p1", "$");
        let relay = relay(&daemon);
        start_window(&relay.zeno_config(), &daemon.root().join("windows/window-1.toml"));
        group_of_three(&mut control);
        until_listed("g");
        (Open { turn, daemon, control }, relay)
    }

    /// With an agent in its pane whose state a test can set.
    fn detecting() -> Open {
        let turn = fresh();
        let daemon = Daemon::start_detecting();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        daemon.run_agent("p1");
        start_window(&daemon.zeno_config(), &daemon.root().join("windows/window-1.toml"));
        group_of_three(&mut control);
        until_listed("g");
        Open { turn, daemon, control }
    }
}

fn fresh() -> zeno::testing::Turn {
    let turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(note));
    forget_events();
    turn
}

/// Starts the app and opens its first window, remembering its arrangement at `arrangement` and
/// which window holds each tab beside it, so windows are named as they are in the app.
fn start_window(config: &std::path::Path, arrangement: &std::path::Path) {
    let root = arrangement.parent().and_then(std::path::Path::parent).expect("windows/ in a root");
    start_window_with_holders(config, arrangement, &root.join("holding/tabs.toml"));
}

fn start_window_with_holders(
    config: &std::path::Path,
    arrangement: &std::path::Path,
    holders: &std::path::Path,
) {
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: arrangement.to_string_lossy().into_owned(),
        tab_holders_path: holders.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
}

fn open_second_window(daemon: &Daemon) {
    let arrangement: PathBuf = daemon.root().join("windows/window-2.toml");
    let opened = answer(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement.to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }));
    match opened.payload {
        Some(response::Payload::Opened(opened)) => assert_eq!(opened.window, "window-2"),
        other => panic!("opening a second window answered {other:?}"),
    }
}

fn show(window: &str) {
    assert_eq!(open_group(window, "g").window, window);
}

/// Says what the shell does of the thread it has drawn: the newest message whose start has been
/// on screen, and whether the end is.
fn see(window: &str, through: u64, at_end: bool) {
    let seen = ConversationSeen {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        through,
        at_end,
    };
    assert_ok(&answer_in(window, request::Payload::ConversationSeen(seen)));
}

fn read_window() -> zeno::proto::Window {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("reading the window answered {other:?}"),
    }
}

/// The groups in the list of what asks for the human.
fn asking_groups() -> Vec<String> {
    read_window().asking.into_iter().map(|entry| entry.group).collect()
}

/// Waits until `g` asks in the window with `unread` messages waiting there.
fn until_asking(unread: u64) {
    until(
        "the group to ask for the human",
        || {
            asking_groups() == ["g"]
                && read_window()
                    .groups
                    .iter()
                    .any(|told| told.group == "g" && told.unread == unread)
        },
        || format!("{:?} ask, and the groups are {:?}", asking_groups(), read_window().groups),
    );
}

fn open_group(window: &str, group: &str) -> zeno::proto::Opened {
    let shown = answer_in(
        window,
        request::Payload::ShowConversation(ShowConversation {
            group: group.to_string(),
            ..Default::default()
        }),
    );
    match shown.payload {
        Some(response::Payload::Opened(opened)) => opened,
        other => panic!("showing the conversation answered {other:?}"),
    }
}

fn leave() -> request::Payload {
    request::Payload::CloseConversation(CloseConversation::default())
}

fn focus(focused: bool) -> request::Payload {
    request::Payload::WindowFocus(WindowFocus { focused, ..Default::default() })
}

fn save_draft(text: &str, cursor: u32, to: &[&str]) -> request::Payload {
    request::Payload::SaveDraft(draft_edit(text, cursor, to))
}

fn draft_edit(text: &str, cursor: u32, to: &[&str]) -> SaveDraft {
    SaveDraft {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        text: text.to_string(),
        cursor,
        to: to.iter().map(ToString::to_string).collect(),
        ..SaveDraft::default()
    }
}

fn pick(question: u64, answer: Option<u32>) -> request::Payload {
    request::Payload::PickConversationAnswer(PickConversationAnswer {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
        question,
        answer,
    })
}

/// Asks the human a question as `a`, offering `answers`, and returns its number.
fn ask(control: &mut Control, body: &str, answers: &[&str]) -> u64 {
    match posted(control, &named("a"), "@human", body, answers).answer {
        Some(Answer::Posted(posted)) => posted.seq,
        other => panic!("a question answered with {other:?}"),
    }
}

/// Message `seq`'s row in the conversation `window` was last told of.
fn row(window: &str, seq: u64) -> Option<zeno::proto::ConversationMessage> {
    conversation(window).rows.into_iter().find_map(|row| match row.kind {
        Some(conversation_row::Kind::Message(message)) if message.seq == seq => Some(*message),
        _ => None,
    })
}

fn post_draft() -> request::Payload {
    request::Payload::PostFromConversation(PostFromConversation {
        daemon_id: "local".to_string(),
        group: "g".to_string(),
    })
}

/// What the daemon answered the human's `asked`.
fn control_answer(control: &mut Control, asked: Asked) -> daemon_proto::MsgAnswer {
    let answered = control.ask(msg(&the_human(), asked));
    match answered.answer.detail {
        Some(daemon_proto::answer::Detail::Msg(answer)) => answer,
        other => panic!("answered {other:?}: {}", answered.answer.reason),
    }
}

fn until_addressed(window: &str, to: &[&str]) {
    until(
        "the message box to be addressed",
        || {
            message_box(window).draft.is_some_and(|draft| {
                draft.to.iter().map(|to| to.name.as_str()).collect::<Vec<_>>() == to
            })
        },
        || format!("{window} was told {:?}", message_box(window)),
    );
}

fn until_sent(window: &str, state: post_outcome::State) {
    until(
        "the message box to say where its post stands",
        || message_box(window).sent.is_some_and(|sent| sent.state() == state),
        || format!("{window} was told {:?}", message_box(window)),
    );
}

/// Waits for the window to hear that the human is in `group`, which a conversation shows only
/// once it has.
fn until_listed(group: &str) {
    until(
        "the window to hear the human is in the group",
        || {
            events().iter().any(|told| {
                matches!(&told.payload, Some(event::Payload::GroupsChanged(changed))
                    if changed.groups.iter().any(|listed| listed.group == group))
            })
        },
        || "no groups event named it".to_string(),
    );
}

fn until_shown(window: &str, group: &str) {
    until(
        "the view to say which conversation the window shows",
        || view(window).conversation_group == group,
        || format!("the view is {:?}", view(window)),
    );
}

fn until_loaded(window: &str) {
    until(
        "the conversation's first page and members",
        || {
            let told = conversation(window);
            !told.loading
                && !told.daemon_id.is_empty()
                && told.header.is_some_and(|header| header.members_known)
        },
        || format!("{window} was told {:?}", conversation(window)),
    );
}

fn until_rows(
    wanted: impl Fn(&[zeno::proto::ConversationRow]) -> bool,
) -> Vec<zeno::proto::ConversationRow> {
    until(
        "the thread to hold what the test posted",
        || wanted(&conversation("window-1").rows),
        || format!("the rows are {:?}", conversation("window-1").rows),
    );
    conversation("window-1").rows
}

fn is_message(row: &zeno::proto::ConversationRow, seq: u64) -> bool {
    matches!(&row.kind, Some(conversation_row::Kind::Message(message)) if message.seq == seq)
}

fn kind(row: &zeno::proto::ConversationRow) -> &'static str {
    match row.kind {
        Some(conversation_row::Kind::Divider(_)) => "divider",
        Some(conversation_row::Kind::Changes(_)) => "changes",
        Some(conversation_row::Kind::Fold(_)) => "fold",
        Some(conversation_row::Kind::Message(_)) => "message",
        Some(conversation_row::Kind::Unread(_)) => "unread",
        None => "none",
    }
}

/// A post's first page fetched as the human: what a conversation sends once for each group it
/// shows.
fn is_a_first_page(request: &daemon_proto::Request) -> bool {
    first_page_of(request).is_some()
}

/// The group whose first page `request` asks for as the human.
fn first_page_of(request: &daemon_proto::Request) -> Option<String> {
    match &request.service {
        Some(Service::Msg(daemon_proto::MsgRequest {
            caller: Some(caller),
            request: Some(Asked::Log(log)),
        })) if caller.as_name.is_none() && log.newest.is_some() && log.before.is_none() => {
            Some(log.group.clone())
        }
        _ => None,
    }
}

/// A read of the log as the human that is neither a page nor a follow: how a post that was never
/// answered is looked for.
fn is_a_log_read_by_the_human(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Msg(daemon_proto::MsgRequest {
            caller: Some(caller),
            request: Some(Asked::Log(log)),
        })) if caller.as_name.is_none() && !log.follow && log.newest.is_none()
    )
}

fn is_a_follow(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Msg(daemon_proto::MsgRequest { request: Some(Asked::Log(log)), .. }))
            if log.follow
    )
}

/// Waits until the daemon has taken every request the window sent it before this: it takes one
/// connection's in order, and answers this one, the last.
fn until_requests_taken() {
    assert_ok(&answer(request::Payload::SetPaneColor(SetPaneColor {
        pane_id: "p1".to_string(),
        color: "blue".to_string(),
        ..SetPaneColor::default()
    })));
}

/// Waits until the window has `open` connections of the kind it follows a conversation's log on,
/// having ended `ended` more. The daemon logs both.
fn until_follow_connections(daemon: &Daemon, ended: usize, open: usize) {
    let connections = || {
        let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
        let (mut opened, mut closed) = (BTreeSet::new(), BTreeSet::new());
        for line in log.lines() {
            let Ok(line) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let connection = line["connection"].as_str().map(str::to_string);
            if line["event"] == "daemon.connection.opened" && line["client"] == "zeno-conversation"
            {
                opened.extend(connection);
            } else if line["event"] == "daemon.connection.closed" {
                closed.extend(connection);
            }
        }
        (opened.intersection(&closed).count(), opened.difference(&closed).count())
    };
    until(
        "the window to follow only the conversations it shows",
        || connections() == (ended, open),
        || format!("it ended and still holds {:?} follows", connections()),
    );
}

fn until_follows(follows: &AtomicUsize, count: usize) {
    until(
        "the conversation to follow the group's log",
        || follows.load(Ordering::SeqCst) >= count,
        || format!("the daemon was asked to follow {} times", follows.load(Ordering::SeqCst)),
    );
}

fn is_a_read_by_the_human(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Msg(daemon_proto::MsgRequest { caller: Some(caller), request: Some(Asked::Ack(_)) }))
            if caller.as_name.is_none()
    )
}

fn is_a_post_by_the_human(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(Service::Msg(daemon_proto::MsgRequest { caller: Some(caller), request: Some(Asked::Post(_)) }))
            if caller.as_name.is_none()
    )
}

/// Waits for the daemon to say nothing waits for the human in `g` any more.
fn until_read(daemon: &Daemon, what: &str) {
    until(
        what,
        || unread(&mut daemon.connect()) == 0,
        || format!("{} still wait", unread(&mut daemon.connect())),
    );
}

fn names(names: &[&str]) -> msg_request::Names {
    msg_request::Names { names: names.iter().map(ToString::to_string).collect() }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

fn answer_in(window: &str, payload: request::Payload) -> Response {
    let bytes = Request::new(payload).for_window(window).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}

/// Everything the shell was told that these tests read, in order.
static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

fn forget_events() {
    EVENTS.lock().expect("a panicking test poisoned the log").clear();
}

fn events() -> Vec<Event> {
    EVENTS.lock().expect("a panicking test poisoned the log").clone()
}

/// How many conversation and message box events the shell has been sent.
fn told_count() -> usize {
    events()
        .iter()
        .filter(|told| {
            matches!(
                told.payload,
                Some(event::Payload::ConversationChanged(_) | event::Payload::MessageBoxChanged(_))
            )
        })
        .count()
}

fn conversation(window: &str) -> ConversationChanged {
    events()
        .into_iter()
        .rev()
        .filter(|told| told.window == window)
        .find_map(|told| match told.payload {
            Some(event::Payload::ConversationChanged(changed)) => Some(changed),
            _ => None,
        })
        .unwrap_or_default()
}

fn members(window: &str) -> ConversationMembersChanged {
    events()
        .into_iter()
        .rev()
        .filter(|told| told.window == window)
        .find_map(|told| match told.payload {
            Some(event::Payload::ConversationMembersChanged(changed)) => Some(changed),
            _ => None,
        })
        .unwrap_or_default()
}

fn message_box(window: &str) -> MessageBoxChanged {
    events()
        .into_iter()
        .rev()
        .filter(|told| told.window == window)
        .find_map(|told| match told.payload {
            Some(event::Payload::MessageBoxChanged(changed)) => Some(changed),
            _ => None,
        })
        .unwrap_or_default()
}

fn view(window: &str) -> ViewChanged {
    events()
        .into_iter()
        .rev()
        .filter(|told| told.window == window)
        .find_map(|told| match told.payload {
            Some(event::Payload::ViewChanged(changed)) => Some(changed),
            _ => None,
        })
        .unwrap_or_default()
}

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let told = Event::decode(bytes).expect("the core emits events this build can decode");
    let kept = matches!(
        told.payload,
        Some(
            event::Payload::ConversationChanged(_)
                | event::Payload::ConversationMembersChanged(_)
                | event::Payload::MessageBoxChanged(_)
                | event::Payload::ViewChanged(_)
                | event::Payload::PaneStateChanged(_)
                | event::Payload::GroupsChanged(_)
                | event::Payload::ReopenWindow(_)
                | event::Payload::BannersChanged(_)
        )
    );
    if kept {
        EVENTS.lock().expect("a panicking test poisoned the log").push(told);
    }
}
