//! A canvas's page posting through `window.zeno`: who the post is by, where it may land and
//! whom it wakes, and that nothing may be posted to a canvas in return.

use zeno_msg::{
    AuthorKind, Caller, CanvasPost, Delivery, Draft, HUMAN, LARGEST_BODY, Memory, Messaging,
    Participant, Policy, Presence, Refusal, What, ZenoPost,
};

/// `p1` is otter, which opened the canvas, and `p2` is maple, each with an agent in it. `p7` is
/// the canvas sage, open with nobody in it. Any other pane is closed.
struct Open;

impl Open {
    fn called(pane: &str) -> Option<&'static str> {
        match pane {
            "p1" => Some("otter"),
            "p2" => Some("maple"),
            "p7" => Some("sage"),
            _ => None,
        }
    }
}

impl Presence for Open {
    fn alive(&self, participant: &Participant) -> bool {
        participant.pane.as_deref().is_some_and(|pane| self.agent_in(pane))
    }

    fn agent_in(&self, pane: &str) -> bool {
        matches!(pane, "p1" | "p2")
    }

    fn has_pane(&self, pane: &str) -> bool {
        Open::called(pane).is_some()
    }

    fn canvas(&self, pane: &str) -> bool {
        pane == "p7"
    }

    fn name_of(&self, pane: &str) -> Option<String> {
        Open::called(pane).map(str::to_string)
    }

    fn pane_named(&self, name: &str) -> Option<String> {
        ["p1", "p2", "p7"].into_iter().find(|pane| Open::called(pane) == Some(name)).map(Into::into)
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

/// What the canvas `p7`, opened by `p1`, posts to its opener alone.
fn says(body: &str) -> CanvasPost<'_> {
    CanvasPost {
        canvas: "p7",
        callsign: Some("sage"),
        opener: "p1",
        group: None,
        body,
        delivery: None,
    }
}

fn from_canvas<'a>(
    messaging: &mut Messaging<Memory>,
    group: Option<&'a str>,
    post: &CanvasPost<'a>,
) -> Result<zeno_msg::Posted, Refusal> {
    messaging.post_from_canvas(&CanvasPost { group, ..*post }, &Open, 50)
}

fn members(messaging: &Messaging<Memory>, group: &str) -> Vec<String> {
    let found = messaging.groups().into_iter().find(|summary| summary.name == group);
    found.map(|summary| summary.members).unwrap_or_default()
}

#[test]
fn the_first_post_from_a_linked_canvas_rings_under_its_callsign() {
    let mut messaging = Messaging::new(Memory::default());
    let canvas = CanvasPost { canvas: "p7@devenv", callsign: Some("sage@devenv"), ..says("sent") };
    let posted = from_canvas(&mut messaging, None, &canvas).unwrap();
    assert_eq!(posted.wakes[0].notice.from, ["sage@devenv"]);
}

/// The groups holding the canvas's participant, which must be none.
fn groups_of_the_canvas(messaging: &Messaging<Memory>) -> Vec<String> {
    let holds = |members: &[String]| members.iter().any(|member| member == "p7");
    let groups = messaging.groups();
    groups.into_iter().filter(|group| holds(&group.members)).map(|group| group.name).collect()
}

/// With no group named, the post lands in the group its opener alone is in, made for it, by the
/// canvas's pane and marked a canvas's, addressed to the opener and waking it at once. The
/// canvas joins nothing, and the next post lands in the same group.
#[test]
fn a_canvas_posts_to_its_opener_alone_as_itself() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    join(&mut messaging, "p2", "crew");

    let posted = from_canvas(&mut messaging, None, &says("the form was sent")).unwrap();

    assert_eq!((posted.author.as_str(), posted.group.as_str()), ("p7", "otter"));
    assert_eq!(members(&messaging, "otter"), ["otter"]);
    assert_eq!(posted.wakes.len(), 1, "the opener is woken: {:?}", posted.wakes);
    let log = messaging.log("otter", 0).unwrap();
    let What::Message { author, to, body, delivery, author_kind, via, via_pane, .. } =
        &log.last().unwrap().what
    else {
        panic!("{log:?}")
    };
    assert_eq!((author.as_str(), to.as_slice()), ("p7", ["otter".to_string()].as_slice()));
    assert_eq!(body, "the form was sent");
    assert_eq!(*author_kind, Some(AuthorKind::Canvas));
    assert_eq!((via, via_pane), (&None, &None), "nobody posted it for anybody");
    assert!(delivery.is_immediate());
    assert_eq!(messaging.callsign_of("p7"), Some("sage"));
    assert!(messaging.participant("p7").is_none());
    assert_eq!(groups_of_the_canvas(&messaging), Vec::<String>::new());
    assert_eq!(members(&messaging, "crew"), ["maple", "otter"], "and maple hears nothing");

    let again = from_canvas(&mut messaging, None, &says("and again")).unwrap();
    assert_eq!(again.group, "otter");
}

/// The opener reads the canvas's post as it reads any other, and may post again afterwards.
#[test]
fn the_opener_reads_what_its_canvas_posted() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    from_canvas(&mut messaging, None, &says("picked: blue")).unwrap();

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
    assert_eq!(bodies, ["picked: blue"]);
}

/// A post asking to wait until its opener is idle is kept as one.
#[test]
fn a_canvas_may_ask_for_its_post_to_wait() {
    let mut messaging = Messaging::new(Memory::default());
    let post = CanvasPost { delivery: Some(Delivery::WhenIdle), ..says("no hurry") };
    let posted = from_canvas(&mut messaging, None, &post).unwrap();
    let log = messaging.log(&posted.group, 0).unwrap();
    let What::Message { delivery, .. } = &log.last().unwrap().what else { panic!("{log:?}") };
    assert_eq!(delivery.delivery, Some(Delivery::WhenIdle));
}

/// A group its opener is in may be named: the post lands there, addressed to nobody, and wakes
/// whom the group's policy rings. The canvas still joins nothing.
#[test]
fn a_canvas_posts_in_a_group_its_opener_is_in() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    join(&mut messaging, "p2", "crew");

    let posted = from_canvas(&mut messaging, Some("crew"), &says("results are in")).unwrap();

    assert_eq!(posted.group, "crew");
    let woken: Vec<&str> = posted.reached.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(woken, ["maple", "otter"]);
    let log = messaging.log("crew", 0).unwrap();
    let What::Message { author, to, author_kind, .. } = &log.last().unwrap().what else {
        panic!("{log:?}")
    };
    assert_eq!((author.as_str(), to.len()), ("p7", 0));
    assert_eq!(*author_kind, Some(AuthorKind::Canvas));
    assert_eq!(members(&messaging, "crew"), ["maple", "otter"]);
}

/// A group that delivers once idle, and lets only some override that, holds a canvas to it: a
/// post that asks for nothing is delivered as the group delivers, and one asking to be
/// delivered at once is refused.
#[test]
fn a_named_group_holds_a_canvas_to_its_delivery() {
    let mut messaging = Messaging::new(Memory::default());
    let policy = Policy {
        delivery: Delivery::WhenIdle,
        may_override: Some(vec!["otter".to_string()]),
        ..Policy::default()
    };
    messaging.group_new(&in_pane("p1"), "crew", Some(policy), &[], &[], &Open, 1).unwrap();

    let quiet = from_canvas(&mut messaging, Some("crew"), &says("when you can")).unwrap();
    let log = messaging.log("crew", 0).unwrap();
    let What::Message { delivery, .. } = &log.last().unwrap().what else { panic!("{log:?}") };
    assert_eq!((quiet.group.as_str(), delivery.delivery), ("crew", Some(Delivery::WhenIdle)));

    let now = CanvasPost { delivery: Some(Delivery::Now), ..says("right now") };
    let refused = from_canvas(&mut messaging, Some("crew"), &now).unwrap_err();
    assert_eq!(refused.code(), "policy", "{refused:?}");
}

/// A group its opener is not in is refused, and so is one that does not exist, in the same
/// words: a page learns of no group but its opener's. Neither leaves anything behind.
#[test]
fn a_canvas_reaches_no_group_but_its_openers() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p2", "others");
    let before = messaging.log("others", 0).unwrap().len();

    for group in ["others", "nowhere"] {
        let refused = from_canvas(&mut messaging, Some(group), &says("let me in")).unwrap_err();
        let expected = Refusal::NotAMember {
            name: "p1".to_string(),
            group: group.to_string(),
            permitted: None,
            joins: false,
        };
        assert_eq!(refused, expected);
    }

    assert_eq!(messaging.log("others", 0).unwrap().len(), before);
    assert_eq!(messaging.groups().len(), 1, "no group was made for the refused posts");
    assert!(messaging.participant("p7").is_none(), "and no participant for the canvas");
}

/// An empty body and one over the largest a message may be are refused, as anybody's are.
#[test]
fn a_canvas_is_held_to_the_size_of_a_message() {
    let mut messaging = Messaging::new(Memory::default());
    assert_eq!(from_canvas(&mut messaging, None, &says(" \n")), Err(Refusal::EmptyBody));

    let largest = "x".repeat(LARGEST_BODY);
    let over = format!("{largest}x");
    assert_eq!(
        from_canvas(&mut messaging, None, &says(&over)),
        Err(Refusal::BodyTooLarge { bytes: LARGEST_BODY + 1 })
    );
    assert!(messaging.groups().is_empty(), "nothing was made for the refused posts");
    from_canvas(&mut messaging, None, &says(&largest)).expect("the largest body is taken");
}

/// A post addressed to a canvas is refused naming it, by its callsign or by its id, from an
/// agent and from the person, before and after the canvas has posted anything. So is adding it
/// to a group. None of them makes a group.
#[test]
fn nothing_is_posted_to_a_canvas() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    let refusal = Refusal::AddressedCanvas { name: "sage".to_string() };
    let groups = |messaging: &Messaging<Memory>| messaging.groups().len();

    for round in ["before it posted", "after it posted"] {
        let before = groups(&messaging);
        for to in ["sage", "p7"] {
            let to = [to.to_string()];
            let agent = messaging.post(&in_pane("p1"), None, &to, "hello", &Open, 10);
            assert_eq!(agent.unwrap_err(), refusal, "{round}");
            let person = messaging.post(&Caller::default(), None, &to, "hello", &Open, 10);
            assert_eq!(person.unwrap_err(), refusal, "{round}");
            let added = messaging.group_members(&in_pane("p1"), "crew", &to, &[], &[], &Open, 10);
            assert_eq!(added.unwrap_err(), refusal, "{round}");
        }
        assert_eq!(groups(&messaging), before, "{round}");
        from_canvas(&mut messaging, None, &says("a post of its own")).unwrap();
    }
    assert_eq!(groups_of_the_canvas(&messaging), Vec::<String>::new());
}

/// A post that names who it is `between` makes their group when they share none, and Zeno
/// makes one for what it tells a pane alone. Neither makes a canvas a member: the post is
/// refused and no group is left behind.
#[test]
fn no_group_is_made_with_a_canvas_in_it() {
    let mut messaging = Messaging::new(Memory::default());
    let refusal = Refusal::AddressedCanvas { name: "sage".to_string() };
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect::<Vec<_>>();

    let between = names(&[HUMAN, "p7"]);
    let draft = Draft { between: &between, body: "hello", ..Draft::default() };
    let person = messaging.post_draft(&Caller::default(), &draft, &Open, 10);
    assert_eq!(person.unwrap_err(), refusal, "the person, between themselves and the canvas");

    let between = names(&["p1", "p7"]);
    let draft = Draft { between: &between, body: "hello", ..Draft::default() };
    let agent = messaging.post_draft(&in_pane("p1"), &draft, &Open, 10);
    assert_eq!(agent.unwrap_err(), refusal, "an agent, between itself and the canvas");

    let said = ZenoPost::new("the form was sent");
    let between = names(&["p1", "p7"]);
    let plugin = messaging.post_between_as_zeno(&between, &names(&["p7"]), &said, &Open, 10);
    assert_eq!(plugin.unwrap_err(), refusal, "a plugin, between a pane and the canvas");
    let alone = messaging.tell_alone_as_zeno("p7", &said, &Open, 10);
    assert_eq!(alone.unwrap_err(), refusal, "Zeno, to the canvas alone");
    let told = messaging.tell_as_zeno("p7", "p1", None, &said, &Open, 10);
    assert_eq!(told.unwrap_err(), refusal, "Zeno, to the canvas about a pane");

    assert_eq!(messaging.groups().len(), 0, "{:?}", messaging.groups());
}

/// What Zeno tells somebody about a canvas, as a plugin's banner about the pane that ran its
/// action does, goes in the group they alone are in. The canvas is named as what it is about
/// and joins nothing.
#[test]
fn what_is_said_about_a_canvas_goes_to_its_reader_alone() {
    let mut messaging = Messaging::new(Memory::default());
    let said = ZenoPost::new("the form was sent");

    let told = messaging.tell_as_zeno("p1", "p7", Some("sage"), &said, &Open, 10).unwrap();

    assert_eq!(members(&messaging, &told.group), ["p1"]);
    assert_eq!(groups_of_the_canvas(&messaging), Vec::<String>::new());
    let read = messaging.read(&in_pane("p1"), None, &Open).unwrap();
    let about: Vec<_> = read
        .groups
        .iter()
        .flat_map(|(_, entries)| entries)
        .filter_map(|entry| match &entry.what {
            What::Message { about_pane, body, .. } => Some((about_pane.as_deref(), body.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(about, [(Some("p7"), "the form was sent")]);
    // The next one lands in the same group, which a post from the canvas itself uses too.
    let again = messaging.tell_as_zeno("p1", "p7", Some("sage"), &said, &Open, 30).unwrap();
    let posted = from_canvas(&mut messaging, None, &says("and again")).unwrap();
    assert_eq!((again.group.as_str(), posted.group.as_str()), (&*told.group, &*told.group));
}

/// A canvas opened by another canvas has nobody to post to: its opener reads nothing either.
#[test]
fn a_canvas_opened_by_a_canvas_posts_nowhere() {
    let mut messaging = Messaging::new(Memory::default());
    join(&mut messaging, "p1", "crew");
    let by_a_canvas = CanvasPost { canvas: "p8", callsign: None, opener: "p7", ..says("hello") };
    let refusal = Refusal::AddressedCanvas { name: "sage".to_string() };

    assert_eq!(from_canvas(&mut messaging, None, &by_a_canvas).unwrap_err(), refusal);
    assert_eq!(from_canvas(&mut messaging, Some("crew"), &by_a_canvas).unwrap_err(), refusal);

    assert_eq!(groups_of_the_canvas(&messaging), Vec::<String>::new());
    assert_eq!(messaging.groups().len(), 1, "{:?}", messaging.groups());
}

/// A machine asked whom a name means there refuses a canvas the same way, so a post from
/// another machine is refused before it is sent.
#[test]
fn another_machine_is_told_a_canvas_is_one() {
    let messaging = Messaging::new(Memory::default());
    let refusal = Refusal::AddressedCanvas { name: "sage".to_string() };
    for name in ["sage", "p7"] {
        assert_eq!(messaging.whom(name, &Open).unwrap_err(), refusal);
    }
    assert_eq!(messaging.whom("otter", &Open).unwrap(), Some("p1".to_string()));
}

/// An agent may still wait on a message from its canvas: only posting to one is refused.
#[test]
fn an_agent_may_wait_on_its_canvas() {
    let messaging = Messaging::new(Memory::default());
    assert_eq!(messaging.wait_sender("sage", "p1", &[], &Open).unwrap(), "p7");
}
