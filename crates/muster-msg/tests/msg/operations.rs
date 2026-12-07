//! A program's post under an operation id (MIP-10, section 5): asked again, it is never posted
//! twice, whatever happened to the group or the daemon between the two.

use muster_msg::{
    Answering, Call, Caller, Draft, HUMAN, Inbox, Memory, Messaging, MusterPost,
    OPERATION_RETENTION_MS, Operation, Participant, Peer, Posted, Presence, Refusal, Reply, Saved,
    What,
};

struct Everyone;

impl Presence for Everyone {
    fn alive(&self, _: &Participant) -> bool {
        true
    }
}

fn session(name: &str) -> Caller {
    Caller {
        inbox: Some(Inbox {
            socket: format!("/tmp/cc-socks/{name}.sock"),
            inode: 1,
            harness: String::new(),
            wake: String::new(),
        }),
        ..Caller::default()
    }
}

fn operation(id: &str, asked: u64) -> Operation {
    Operation { client: "lookout".to_string(), id: id.to_string(), asked }
}

/// The human and an agent in `g`.
fn crew() -> Messaging<Memory> {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("g"), &Everyone, 1).unwrap();
    service.join(&Caller::default(), None, Some("g"), &Everyone, 2).unwrap();
    service
}

fn post_as_human(
    service: &mut Messaging<Memory>,
    operation: &Operation,
    body: &str,
    now_ms: u64,
) -> Result<Posted, Refusal> {
    let draft = Draft { group: Some("g"), body, operation: Some(operation), ..Draft::default() };
    service.post_draft(&Caller::default(), &draft, &Everyone, now_ms)
}

fn messages(service: &Messaging<Memory>) -> usize {
    let entries = service.entries("g").unwrap_or_default();
    entries.iter().filter(|entry| matches!(entry.what, What::Message { .. })).count()
}

#[test]
fn a_repeat_is_answered_with_the_first_post_and_posts_nothing() {
    let mut service = crew();
    let first = post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();
    assert!(!first.already);
    let entry = service.entries("g").unwrap().last().unwrap().clone();
    let What::Message { author, via, operation: kept, .. } = entry.what else { panic!() };
    assert_eq!((author.as_str(), via.as_deref()), (HUMAN, Some("lookout")));
    assert_eq!(kept.map(|kept| kept.id), Some("x".to_string()));

    let again = post_as_human(&mut service, &operation("x", 7), "ship it", 11).unwrap();
    assert_eq!((again.already, again.group.as_str(), again.seq), (true, "g", first.seq));
    assert!(again.wakes.is_empty());
    assert_eq!(messages(&service), 1);
}

/// A home asked what a post sent to it under an operation came to answers with the post it made,
/// or that it holds none, and posts nothing either way.
#[test]
fn a_lookup_answers_from_the_post_under_its_operation_and_posts_nothing() {
    let mut service = crew();
    let first = post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();
    let peer = Peer { name: "lap".to_string(), calls_us: "devenv".to_string() };
    let look_up =
        |id: &str| Call::LookUp { group: "g".to_string(), operation: Box::new(operation(id, 7)) };

    let posted = service.answer(&peer, look_up("x"), &Everyone, 11).reply;
    assert_eq!(posted, Reply::Repeated { group: "g".to_string(), seq: first.seq });
    let unknown = service.answer(&peer, look_up("y"), &Everyone, 12).reply;
    assert_eq!(unknown, Reply::Found(false));
    assert_eq!(messages(&service), 1);
}

#[test]
fn an_id_used_for_another_request_is_refused_and_another_program_has_its_own() {
    let mut service = crew();
    post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();
    let reused = post_as_human(&mut service, &operation("x", 8), "hold it", 11);
    assert_eq!(reused, Err(Refusal::OperationReused { id: "x".to_string() }));

    let other = Operation { client: "herald".to_string(), ..operation("x", 8) };
    assert!(!post_as_human(&mut service, &other, "hold it", 12).unwrap().already);
    assert_eq!(messages(&service), 2);
}

/// The state file is written after the log, so a crash between them leaves only the log, which
/// is enough.
#[test]
fn the_log_alone_remembers_an_id_after_a_restart() {
    let mut service = crew();
    let first = post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();

    let mut restored =
        Messaging::restore(Memory::default(), Saved::default(), service.store().logs());
    let again = post_as_human(&mut restored, &operation("x", 7), "ship it", 11).unwrap();
    assert_eq!((again.already, again.seq), (true, first.seq));
}

/// Deleting the group keeps the ids of its posts, in memory and in what its retired log keeps.
#[test]
fn an_id_outlives_its_group() {
    let mut service = crew();
    let first = post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();
    let deleting = Caller { at_ms: 20, ..session("a") };
    service.group_delete(&deleting, "g", &Everyone).unwrap();

    let again = post_as_human(&mut service, &operation("x", 7), "ship it", 21).unwrap();
    assert_eq!((again.already, again.group.as_str(), again.seq), (true, "g", first.seq));

    let mut restored =
        Messaging::restore(Memory::default(), Saved::default(), service.store().logs());
    let again = post_as_human(&mut restored, &operation("x", 7), "ship it", 22).unwrap();
    assert_eq!((again.already, again.seq), (true, first.seq));
}

#[test]
fn an_id_is_forgotten_a_day_after_its_post() {
    let mut service = crew();
    let first = post_as_human(&mut service, &operation("x", 7), "ship it", 10).unwrap();
    let later = 10 + OPERATION_RETENTION_MS;
    let again = post_as_human(&mut service, &operation("x", 7), "ship it", later).unwrap();
    assert!(!again.already);
    assert_eq!(again.seq, first.seq + 1);
}

/// A plugin's post may be asked for again until two days after it, here or from another machine.
#[test]
fn a_plugins_id_is_forgotten_two_days_after_its_post() {
    let post = MusterPost {
        via_plugin: Some("stalls".to_string()),
        operation: Some(Operation { client: "stalls".to_string(), ..operation("x", 7) }),
        ..MusterPost::new("over budget")
    };
    let peer = Peer { name: "lap".to_string(), calls_us: "devenv".to_string() };
    let from_peer = |service: &mut Messaging<Memory>, now_ms: u64| {
        let call = Call::Muster {
            group: "g".to_string(),
            to: Vec::new(),
            post: post.clone(),
            head: 0,
            replay_only: false,
        };
        matches!(service.answer(&peer, call, &Everyone, now_ms).reply, Reply::Repeated { .. })
    };
    let from_here = |service: &mut Messaging<Memory>, now_ms: u64| {
        service.post_as_muster("g", Vec::new(), &post, &Everyone, now_ms).unwrap().already
    };
    let mut service = crew();
    assert!(!from_here(&mut service, 10));
    assert!(!from_peer(&mut service, 10));
    let next_day = 10 + OPERATION_RETENTION_MS;
    post_as_human(&mut service, &operation("y", 7), "a post that forgets old ids", next_day)
        .unwrap();
    for now_ms in [next_day + 1, next_day + OPERATION_RETENTION_MS - 1] {
        assert!(from_here(&mut service, now_ms), "{now_ms}");
        assert!(from_peer(&mut service, now_ms), "{now_ms}");
    }
    let two_days = next_day + OPERATION_RETENTION_MS;
    assert!(!from_here(&mut service, two_days));
    assert!(!from_peer(&mut service, two_days));
}

/// A reply refused for its question leaves nothing behind, not even the group of the two that
/// the post would have made.
#[test]
fn a_reply_to_a_new_pair_is_refused_before_the_pair_is_made() {
    let mut service = crew();
    service.join(&session("b"), Some("b"), Some("other"), &Everyone, 3).unwrap();
    let groups = service.groups().len();
    let answering = Answering { question: 4, answer: "Yes".to_string() };
    let to = ["b".to_string()];
    let draft = Draft { to: &to, body: "Yes", answering: Some(&answering), ..Draft::default() };
    let refused = service.post_draft(&Caller::default(), &draft, &Everyone, 4);
    assert!(matches!(refused, Err(Refusal::NoSuchQuestion { question: 4, .. })), "{refused:?}");
    assert_eq!(service.groups().len(), groups);
}

/// An id reused once its first post expired names the newer post after a restart, whichever
/// group's log the restore reads first.
#[test]
fn an_id_reused_after_it_expired_names_the_newer_post_after_a_restart() {
    let mut service = Messaging::new(Memory::default());
    service.join(&session("a"), Some("a"), Some("z"), &Everyone, 1).unwrap();
    service.join(&Caller::default(), None, Some("z"), &Everyone, 2).unwrap();
    service.join(&session("a"), Some("a"), Some("b"), &Everyone, 3).unwrap();
    service.join(&Caller::default(), None, Some("b"), &Everyone, 4).unwrap();
    let in_group = |group: &'static str| {
        move |service: &mut Messaging<Memory>, now: u64| {
            let draft = Draft {
                group: Some(group),
                body: "ship it",
                operation: Some(&operation("x", 7)),
                ..Draft::default()
            };
            service.post_draft(&Caller::default(), &draft, &Everyone, now).unwrap()
        }
    };
    in_group("z")(&mut service, 10);
    let later = 10 + OPERATION_RETENTION_MS;
    let newer = in_group("b")(&mut service, later);
    assert!(!newer.already);

    let mut restored =
        Messaging::restore(Memory::default(), Saved::default(), service.store().logs());
    let again = in_group("b")(&mut restored, later + 1);
    assert_eq!((again.already, again.group.as_str(), again.seq), (true, "b", newer.seq));
}
