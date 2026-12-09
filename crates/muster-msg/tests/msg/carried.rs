//! A wake that carried a message's text, and that the agent's harness said it accepted, marks
//! that message read as the agent's own read would, and only when nothing unread comes before it.

use muster_msg::{
    Answering, Caller, Draft, Memory, Messaging, Notice, Participant, Presence, Sole, WakeSocket,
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

/// `a` and `b` in `g`, with `a`'s posts to `b` of each body, numbered from the returned one: 0
/// with none.
fn posted(bodies: &[&str]) -> (Messaging<Memory>, u64) {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&session("b"), Some("b"), Some("g"), &Everyone, 2).unwrap();
    let to = ["b".to_string()];
    let mut first = None;
    for (at, body) in bodies.iter().enumerate() {
        let seq = service.post(&session("a"), Some("g"), &to, body, &Everyone, 3 + at as u64);
        first.get_or_insert(seq.unwrap().seq);
    }
    (service, first.unwrap_or_default())
}

fn notice(first: u64, last: u64) -> Notice {
    Notice {
        group: "g".to_string(),
        first,
        last,
        count: last - first + 1,
        to_you: last - first + 1,
        now_count: 0,
        from: vec!["a".to_string()],
        again: false,
    }
}

#[test]
fn a_carried_message_marks_read_and_lets_its_reader_post() {
    let (mut service, seq) = posted(&["Take the lexer."]);
    assert_eq!(
        service.sole_message("b", &notice(seq, seq)),
        Some(Sole { author: "a", via: None, body: "Take the lexer.", answering: None })
    );
    assert!(service.read_carried("b", "g", seq).unwrap());
    assert!(!service.unread_for("b", "g"));
    let to = ["a".to_string()];
    service.post(&session("b"), Some("g"), &to, "On it.", &Everyone, 10).unwrap();
}

/// A message posted after the carried one still waits, and the cursor goes no further than the
/// carried one.
#[test]
fn what_came_after_the_carried_message_stays_unread() {
    let (mut service, seq) = posted(&["one", "two"]);
    assert!(service.read_carried("b", "g", seq).unwrap());
    assert!(service.unread_for("b", "g"));
    let read = service.read(&session("b"), Some("g"), &Everyone).unwrap();
    assert_eq!(read.groups[0].1.len(), 1, "{read:?}");
}

/// A cursor never skips a message `b` has not read: one before the carried message leaves it
/// unmarked.
#[test]
fn a_message_unread_before_the_carried_one_keeps_it_unmarked() {
    let (mut service, seq) = posted(&["one", "two"]);
    assert!(!service.read_carried("b", "g", seq + 1).unwrap());
    assert_eq!(service.read(&session("b"), Some("g"), &Everyone).unwrap().groups[0].1.len(), 2);
}

/// Only one message offering no answers is carried: a question's answers show only in a read.
#[test]
fn several_messages_or_a_question_are_not_carried() {
    let (service, seq) = posted(&["one", "two"]);
    assert_eq!(service.sole_message("b", &notice(seq, seq + 1)), None);

    let (mut service, _) = posted(&[]);
    let to = ["b".to_string()];
    let answers = ["yes".to_string(), "no".to_string()];
    let draft = Draft {
        group: Some("g"),
        to: &to,
        body: "Ship it?",
        answers: &answers,
        ..Draft::default()
    };
    let seq = service.post_draft(&session("a"), &draft, &Everyone, 20).unwrap().seq;
    assert_eq!(service.sole_message("b", &notice(seq, seq)), None);
    assert!(!service.read_carried("b", "g", seq).unwrap(), "a question is never read by a wake");
}

/// A reply to a question is found with the question's number, so a wake can say what it
/// answers, but stays for the ordinary read: a wake never marks it read.
#[test]
fn a_reply_to_a_question_is_found_but_never_read_by_a_wake() {
    let (mut service, _) = posted(&[]);
    let to = ["a".to_string()];
    let answers = ["Run it now".to_string(), "Skip it".to_string()];
    let question =
        Draft { group: Some("g"), to: &to, body: "Run it?", answers: &answers, ..Draft::default() };
    let asked = service.post_draft(&session("b"), &question, &Everyone, 20).unwrap().seq;
    service.read(&session("a"), Some("g"), &Everyone).unwrap();

    let answering = Answering { question: asked, answer: "Run it now".to_string() };
    let to = ["b".to_string()];
    let reply = Draft {
        group: Some("g"),
        to: &to,
        body: "Answer: Run it now",
        answering: Some(&answering),
        ..Draft::default()
    };
    let seq = service.post_draft(&session("a"), &reply, &Everyone, 21).unwrap().seq;
    let found = service.sole_message("b", &notice(seq, seq)).unwrap();
    assert_eq!(found.answering, Some(asked));
    assert!(!service.read_carried("b", "g", seq).unwrap());
    assert!(service.unread_for("b", "g"));
}

/// A message to another member, which never woke `b`, still waits for `b`'s read and would
/// refuse its post: a wake for the next message, to `b`, carries nothing, since accepting it
/// could not count it read.
#[test]
fn a_message_that_did_not_wake_its_reader_keeps_the_next_from_being_carried() {
    let mut service = Messaging::new(Memory::default());
    for (at, name) in ["a", "b", "c"].into_iter().enumerate() {
        service.join(&session(name), Some(name), Some("g"), &Everyone, at as u64).unwrap();
    }
    let to_a = ["a".to_string()];
    service.post(&session("c"), Some("g"), &to_a, "For a alone.", &Everyone, 10).unwrap();
    service.read(&session("a"), Some("g"), &Everyone).unwrap();
    let to_b = ["b".to_string()];
    let seq = service.post(&session("a"), Some("g"), &to_b, "Take the lexer.", &Everyone, 11);
    let seq = seq.unwrap().seq;
    let mut woken = notice(seq, seq);
    woken.from = vec!["a".to_string()];
    assert_eq!(service.sole_message("b", &woken), None);
    assert!(!service.read_carried("b", "g", seq).unwrap());
}
