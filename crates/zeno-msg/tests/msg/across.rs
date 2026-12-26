//! A group shared by two machines (MIP-4, section 11; Fencil: messaging-across-machines): two
//! services, a laptop's and a devenv's,
//! joined by a wire that does what their daemons do with each call - send it, and settle the
//! answer - and that can be cut.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use zeno_msg::{
    Action, Answering, Call, Caller, Caught, Delivery, Draft, Entry, Found, GroupDefaults, HUMAN,
    Joined, Liveness, Member, Memory, Messaging, Operation, Participant, Peer, Policy,
    PolicyFields, Posted, Presence, Reach, Refusal, Reply, Route, Settled, Tell, Unread, Via, Wake,
    WakeSocket, What, ZENO, ZenoPost,
};

#[derive(Default)]
struct Sessions {
    dead: RefCell<BTreeSet<String>>,
    /// A window attends the laptop's daemon, which is what wakes the human there. The devenv's
    /// has no human of its own in these cases, so one flag serves both.
    attended: Cell<bool>,
    /// Panes an agent was found in, on either machine.
    agents: RefCell<BTreeSet<String>>,
    /// Panes open on each machine.
    panes: RefCell<BTreeMap<String, Side>>,
    /// What panes are called, where a test said.
    names: RefCell<BTreeMap<String, String>>,
    /// The machine whose daemon is asking, which [`Wire::split`] sets.
    asking: Cell<Option<Side>>,
}

impl Presence for Sessions {
    fn alive(&self, participant: &Participant) -> bool {
        participant
            .wake_socket
            .as_ref()
            .is_none_or(|wake_socket| !self.dead.borrow().contains(&wake_socket.socket))
    }

    fn attended(&self) -> bool {
        self.attended.get()
    }

    fn agent_in(&self, pane: &str) -> bool {
        self.agents.borrow().contains(pane)
    }

    fn has_pane(&self, pane: &str) -> bool {
        self.panes.borrow().get(pane).is_some_and(|side| Some(*side) == self.asking.get())
    }

    fn name_of(&self, pane: &str) -> Option<String> {
        self.names.borrow().get(pane).filter(|_| self.has_pane(pane)).cloned()
    }

    fn pane_named(&self, name: &str) -> Option<String> {
        let names = self.names.borrow();
        let mut called =
            names.iter().filter(|(pane, called)| *called == name && self.has_pane(pane));
        called.next().map(|(pane, _)| pane.clone())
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

/// An agent the daemon found in `pane`, which it rings there.
fn in_pane(pane: &str) -> Caller {
    Caller { pane: Some(pane.to_string()), ..Caller::default() }
}

/// A person's shell: no agent's address, so the human.
fn human() -> Caller {
    Caller::default()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
enum Side {
    Laptop,
    Devenv,
}

impl Side {
    fn other(self) -> Side {
        match self {
            Side::Laptop => Side::Devenv,
            Side::Devenv => Side::Laptop,
        }
    }

    /// The other machine, as this one's link knows it: the laptop calls the devenv by its
    /// window's name for it, and the devenv calls the laptop by the host name it was told.
    fn peer(self) -> Peer {
        match self {
            Side::Laptop => Peer { name: "devenv".to_string(), calls_us: "lap".to_string() },
            Side::Devenv => Peer { name: "lap".to_string(), calls_us: "devenv".to_string() },
        }
    }
}

struct Wire {
    laptop: Messaging<Memory>,
    devenv: Messaging<Memory>,
    sessions: Sessions,
    up: bool,
    /// Entries a home sends on to the other machine are lost, as they are when the link drops
    /// between an append and the send.
    losing: bool,
    now: u64,
    /// Every wake either machine made, for its daemon to deliver.
    wakes: Vec<(Side, Wake)>,
    /// Waits a replica's entries ended, on either machine.
    ended: Vec<(Side, u64)>,
}

impl Wire {
    fn new() -> Wire {
        let mut wire = Wire {
            laptop: Messaging::new(Memory::default()),
            devenv: Messaging::new(Memory::default()),
            sessions: Sessions::default(),
            up: false,
            losing: false,
            now: 0,
            wakes: Vec::new(),
            ended: Vec::new(),
        };
        wire.mend();
        wire
    }

    fn service(&mut self, side: Side) -> &mut Messaging<Memory> {
        match side {
            Side::Laptop => &mut self.laptop,
            Side::Devenv => &mut self.devenv,
        }
    }

    fn tick(&mut self) -> u64 {
        self.now += 1;
        self.now
    }

    fn cut(&mut self) {
        self.up = false;
        self.laptop.unlinked("devenv");
        self.devenv.unlinked("lap");
    }

    /// The link comes up, and each side sends the folds it owes, refetches the replicas it
    /// holds, and then sends what it kept for the other's members, as a daemon does.
    fn mend(&mut self) {
        self.up = true;
        self.laptop.linked(&Side::Laptop.peer());
        self.devenv.linked(&Side::Devenv.peer());
        for side in [Side::Laptop, Side::Devenv] {
            let machine = side.peer().name;
            for away in self.service(side).folds_owed_to(&machine) {
                self.send(side, &away.call).expect("the home takes the name in place of the pane");
            }
            for (group, head) in self.service(side).replicas_of(&machine) {
                let call = Call::Since { group, after: head };
                self.send(side, &call).expect("the link is up");
            }
            let kept = self.service(side).kept_for_members_at(&machine);
            self.tell(side, &kept);
        }
    }

    /// Sends `call` from `side` to the other machine and settles the answer there.
    fn send(&mut self, side: Side, call: &Call) -> Result<Settled, Refusal> {
        self.settle(side, call).0
    }

    /// [`Self::send`], with what the entries its answer carried did on `side`.
    fn settle(&mut self, side: Side, call: &Call) -> (Result<Settled, Refusal>, zeno_msg::Applied) {
        self.settle_for(side, call, None)
    }

    /// [`Self::settle`], settled as `caller`'s own join where one is given, as a daemon settles
    /// a join it routed.
    fn settle_for(
        &mut self,
        side: Side,
        call: &Call,
        caller: Option<&Caller>,
    ) -> (Result<Settled, Refusal>, zeno_msg::Applied) {
        assert!(self.up, "a daemon never calls over a link that is down");
        let now = self.tick();
        let from = side.other().peer();
        let said = self.callsigns(side, call.names());
        let answered = {
            let (home, sessions) = self.split(side.other());
            home.heard_callsigns(&from, said);
            home.answer(&from, call.clone(), sessions, now)
        };
        let said = self.callsigns(side.other(), answered.reply.names());
        self.wakes.extend(answered.wakes.into_iter().map(|wake| (side.other(), wake)));
        self.tell(side.other(), &answered.tell);
        let (asker, sessions) = self.split(side);
        asker.heard_callsigns(&side.peer(), said);
        let settle = match caller {
            Some(caller) => {
                asker.settle_as(&side.peer(), call, answered.reply, caller, sessions, now)
            }
            None => asker.settle(&side.peer(), call, answered.reply, sessions, now),
        };
        let mut applied = settle.applied;
        self.wakes.extend(applied.wakes.drain(..).map(|wake| (side, wake)));
        self.ended.extend(applied.ended.drain(..).map(|ticket| (side, ticket)));
        (settle.result, applied)
    }

    /// Sends `call` from `side`, and the other machine answers it, but the answer is lost: `side`
    /// settles nothing, as when a reply never arrives in time.
    fn answer_unheard(&mut self, side: Side, call: &Call) -> Reply {
        let now = self.tick();
        let from = side.other().peer();
        let said = self.callsigns(side, call.names());
        let answered = {
            let (home, sessions) = self.split(side.other());
            home.heard_callsigns(&from, said);
            home.answer(&from, call.clone(), sessions, now)
        };
        self.wakes.extend(answered.wakes.into_iter().map(|wake| (side.other(), wake)));
        self.tell(side.other(), &answered.tell);
        answered.reply
    }

    /// Sends a home's new entries on to the machines it named. A machine that holds too little
    /// of the group to take them - none of it, when its first member was just added - fetches
    /// what it lacks, as its daemon does.
    fn tell(&mut self, home: Side, tell: &[Tell]) -> Vec<(String, Reach)> {
        let mut reached = Vec::new();
        if self.losing {
            return reached;
        }
        for tell in tell {
            let caught = self.service(home).since(&tell.group, tell.after).unwrap();
            let said = self.callsigns(home, caught.names());
            let now = self.tick();
            let (replica, sessions) = self.split(home.other());
            replica.heard_callsigns(&home.other().peer(), said);
            let applied = match replica.apply(&home.other().peer(), caught, sessions, now) {
                Ok(applied) => applied,
                Err(head) => {
                    let call = Call::Since { group: tell.group.clone(), after: head };
                    let (_, applied) = self.settle(home.other(), &call);
                    applied
                }
            };
            let said =
                self.callsigns(home.other(), applied.reached.iter().map(|(name, _)| name.as_str()));
            self.service(home).heard_callsigns(&home.peer(), said);
            let peer = home.peer();
            reached.extend(applied.reached.into_iter().map(|(name, r)| (peer.inward(&name), r)));
            self.wakes.extend(applied.wakes.into_iter().map(|wake| (home.other(), wake)));
            self.ended.extend(applied.ended.into_iter().map(|ticket| (home.other(), ticket)));
        }
        reached
    }

    /// What `side` says the panes among `names` are called, which every frame it sends carries.
    fn callsigns<'a>(
        &mut self,
        side: Side,
        names: impl IntoIterator<Item = &'a str>,
    ) -> BTreeMap<String, String> {
        let names: Vec<String> = names.into_iter().map(str::to_string).collect();
        let (service, sessions) = self.split(side);
        service.callsigns_of(names.iter().map(String::as_str), sessions)
    }

    fn split(&mut self, side: Side) -> (&mut Messaging<Memory>, &Sessions) {
        self.sessions.asking.set(Some(side));
        match side {
            Side::Laptop => (&mut self.laptop, &self.sessions),
            Side::Devenv => (&mut self.devenv, &self.sessions),
        }
    }

    fn join(&mut self, side: Side, caller: &Caller, name: Option<&str>, group: &str) -> String {
        let joined = self.try_join(side, caller, name, group).unwrap();
        joined.group.unwrap()
    }

    /// Joins `group` as a daemon does: here, or through the group's home, and then tells the
    /// homes of the groups a pane was folded out of, whether or not the join was taken.
    fn try_join(
        &mut self,
        side: Side,
        caller: &Caller,
        name: Option<&str>,
        group: &str,
    ) -> Result<Joined, Refusal> {
        let now = self.tick();
        let (service, sessions) = self.split(side);
        let mut route = service.route_join(caller, name, Some(group), sessions)?;
        if let Route::Ask { group } = route {
            let found = self.send(side, &Call::Find { group: group.clone() }).unwrap();
            route = if found == Settled::Found(true) {
                let there = format!("{group}@{}", side.peer().name);
                let (service, sessions) = self.split(side);
                service.route_join(caller, name, Some(&there), sessions)?
            } else {
                Route::Here
            };
        }
        let (service, sessions) = self.split(side);
        let joined = match route {
            Route::Away(away) => match self.settle_for(side, &away.call, Some(caller)).0 {
                Ok(Settled::Joined(joined)) => Ok(joined),
                Ok(other) => panic!("a join settles as joined: {other:?}"),
                Err(refusal) => Err(refusal),
            },
            Route::Here => {
                service.join(caller, name, Some(group), sessions, now).inspect(|joined| {
                    self.tell(side, &joined.tell);
                })
            }
            Route::Ask { .. } => panic!("asked twice"),
        };
        self.fold(side);
        joined
    }

    /// Tells the homes of the groups a join folded a pane into a name in, as a daemon does once
    /// the join is answered. With the link down nothing is sent, as a daemon's call is refused.
    fn fold(&mut self, side: Side) {
        let folded = self.service(side).take_folded();
        self.tell(side, &folded.tell);
        if !self.up {
            return;
        }
        for away in folded.away {
            self.send(side, &away.call).expect("the home takes the name in place of the pane");
        }
    }

    fn post(
        &mut self,
        side: Side,
        caller: &Caller,
        group: Option<&str>,
        to: &[&str],
        body: &str,
    ) -> Result<Posted, Refusal> {
        self.post_urgently(side, caller, group, to, body, false)
    }

    fn post_urgently(
        &mut self,
        side: Side,
        caller: &Caller,
        group: Option<&str>,
        to: &[&str],
        body: &str,
        urgent: bool,
    ) -> Result<Posted, Refusal> {
        let to: Vec<String> = to.iter().map(|name| (*name).to_string()).collect();
        let delivery = Some(if urgent { Delivery::Now } else { Delivery::WhenIdle });
        self.post_draft(side, caller, Draft { group, to: &to, body, delivery, ..Draft::default() })
    }

    /// Posts `draft` from `side`, with what the other side says of the names it does not know.
    fn post_draft(
        &mut self,
        side: Side,
        caller: &Caller,
        draft: Draft<'_>,
    ) -> Result<Posted, Refusal> {
        let now = self.tick();
        let found = self.found(side, draft.to)?;
        let draft = Draft { found: &found, ..draft };
        let (service, sessions) = self.split(side);
        match service.route_post(caller, &draft, sessions)? {
            Route::Away(away) => match self.send(side, &away.call)? {
                Settled::Posted(posted) => Ok(posted),
                other => panic!("a post settles as posted: {other:?}"),
            },
            Route::Here => {
                let mut posted = service.post_draft(caller, &draft, sessions, now)?;
                self.wakes.extend(posted.wakes.iter().map(|wake| (side, wake.clone())));
                let reached = self.tell(side, &posted.tell);
                posted.reached.extend(reached);
                Ok(posted)
            }
            Route::Ask { .. } => panic!("a post never asks"),
        }
    }

    /// What the other machine says each of `names` means there, as a daemon asks when a name
    /// means nobody here. Asked of every name, which is the same answer for those known here.
    /// A name that means several agents there is each of them; one shadowed there is refused.
    fn found(&mut self, side: Side, names: &[String]) -> Result<Vec<Found>, Refusal> {
        if !self.up {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for name in names {
            let base = zeno_msg::split_machine(name).map_or(name.as_str(), |(base, _)| base);
            let call = Call::Whom { name: base.to_string() };
            if call.check().is_err() {
                continue;
            }
            let found_as = |there| Found { name: name.clone(), there };
            match self.send(side, &call) {
                Ok(Settled::Named(Some(there))) => found.push(found_as(there)),
                Err(Refusal::WhichParticipant { candidates, .. }) => {
                    found.extend(candidates.into_iter().map(found_as));
                }
                Err(shadowed @ Refusal::Shadowed { .. }) => return Err(shadowed),
                _ => {}
            }
        }
        Ok(found)
    }

    /// Opens `pane` on `side`, with an agent in it.
    fn pane(&self, side: Side, pane: &str) {
        self.sessions.panes.borrow_mut().insert(pane.to_string(), side);
        self.sessions.agents.borrow_mut().insert(pane.to_string());
    }

    /// What Zeno tells `to` about `about` on `side`, with its wakes kept and its entry sent
    /// on, as a daemon does.
    fn zeno_tells(&mut self, side: Side, to: &str, about: &str, called: Option<&str>) -> Posted {
        let now = self.tick();
        let (service, sessions) = self.split(side);
        let mut posted = service
            .tell_as_zeno(to, about, called, &ZenoPost::new("a notice"), sessions, now)
            .unwrap();
        self.wakes.extend(posted.wakes.iter().map(|wake| (side, wake.clone())));
        let reached = self.tell(side, &posted.tell);
        posted.reached.extend(reached);
        posted
    }

    fn read(&mut self, side: Side, caller: &Caller, group: Option<&str>) -> Vec<String> {
        let (service, sessions) = self.split(side);
        let read = service.read(caller, group, sessions).unwrap();
        read.groups
            .iter()
            .flat_map(|(group, entries)| {
                entries.iter().filter_map(move |entry| match &entry.what {
                    What::Message { author, body, .. } => Some(format!("{group} {author}: {body}")),
                    _ => None,
                })
            })
            .collect()
    }

    fn who(&mut self, side: Side, group: &str) -> Vec<(String, Liveness)> {
        let (service, sessions) = self.split(side);
        let mut members = service.who(Some(group), sessions).unwrap();
        let away = service.route_who(Some(group)).unwrap();
        for away in away {
            if let Settled::Members(heard) = self.send(side, &away.call).unwrap() {
                zeno_msg::heard(&mut members, &away.machine, &heard);
            }
        }
        members.into_iter().map(|member| (member.name, member.liveness)).collect()
    }
}

fn woke(posted: &Posted) -> Vec<(&str, Reach)> {
    posted.reached.iter().map(|(name, reach)| (name.as_str(), *reach)).collect()
}

#[test]
fn human_who_comparison_matches_the_snapshot_across_changes() {
    let mut wire = Wire::new();
    let compare = |service: &Messaging<Memory>, before: &zeno_msg::HumanWhoState, same: bool| {
        assert_eq!(service.human_who_unchanged(before), service.human_who_state() == *before);
        assert_eq!(service.human_who_unchanged(before), same);
    };
    let empty = wire.laptop.human_who_state();
    compare(&wire.laptop, &empty, true);
    wire.join(Side::Laptop, &human(), Some("@human"), "g");
    compare(&wire.laptop, &empty, false);
    wire.pane(Side::Laptop, "p1");
    wire.pane(Side::Laptop, "p2");
    let before_join = wire.laptop.human_who_state();
    let original = Caller {
        wake_socket: Some(WakeSocket {
            socket: "/tmp/partner.sock".into(),
            inode: 1,
            harness: String::new(),
            wake: String::new(),
        }),
        ..in_pane("p1")
    };
    wire.join(Side::Laptop, &original, Some("partner"), "g");
    compare(&wire.laptop, &before_join, false);
    let joined = wire.laptop.human_who_state();
    compare(&wire.laptop, &joined, true);
    wire.sessions.dead.borrow_mut().insert("/tmp/partner.sock".into());
    let caller = Caller { as_name: Some("partner".into()), ..in_pane("p2") };
    wire.read(Side::Laptop, &caller, Some("g"));
    compare(&wire.laptop, &joined, true);
    wire.join(Side::Laptop, &caller, Some("partner"), "g");
    compare(&wire.laptop, &joined, false);
    let moved = wire.laptop.human_who_state();
    wire.cut();
    compare(&wire.laptop, &moved, false);
    let cut = wire.laptop.human_who_state();
    wire.mend();
    compare(&wire.laptop, &cut, false);
    let linked = wire.laptop.human_who_state();
    let now = wire.tick();
    let (service, sessions) = wire.split(Side::Laptop);
    service.leave(&caller, Some("g"), sessions, now).unwrap();
    compare(&wire.laptop, &linked, false);
}

fn woken_names(posted: &Posted) -> Vec<&str> {
    posted.wakes.iter().map(|wake| wake.name.as_str()).collect()
}

/// A devenv agent joins a group made on the laptop by name alone, and each wakes the other.
#[test]
fn a_devenv_agent_joins_a_laptop_group_and_they_wake_each_other() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    assert_eq!(wire.join(Side::Laptop, &builder, Some("builder"), "review"), "review");
    assert_eq!(wire.join(Side::Devenv, &critic, Some("critic"), "review"), "review@lap");

    let posted = wire.post(Side::Devenv, &critic, None, &[], "the parser is done").unwrap();
    assert_eq!(posted.group, "review@lap");
    assert_eq!(woke(&posted), [("builder@lap", Reach::Woken)]);
    assert_eq!(
        wire.read(Side::Laptop, &builder, None),
        ["review critic@devenv: the parser is done"]
    );

    let answered = wire.post(Side::Laptop, &builder, None, &["critic"], "thanks").unwrap();
    assert_eq!(woke(&answered), [("critic@devenv", Reach::Woken)]);
    assert_eq!(wire.read(Side::Devenv, &critic, None), ["review@lap builder@lap: thanks"]);
}

/// A question asked on one machine is answered from the other: the reply goes to the group's
/// home with its pick, the home holds it to the question, and both copies of the log keep it.
#[test]
fn a_question_is_answered_from_the_other_machine_and_held_to_it_at_home() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let (answers, to) = (["Run it".to_string(), "Skip it".to_string()], ["critic".to_string()]);
    let asking = Draft {
        group: Some("review"),
        to: &to,
        body: "the contract tier?",
        answers: &answers,
        ..Draft::default()
    };
    let question = wire.post_draft(Side::Laptop, &builder, asking).unwrap().seq;
    wire.read(Side::Devenv, &critic, None);

    let back = ["builder".to_string()];
    let (skip, later) = (
        Answering { question, answer: "Skip it".to_string() },
        Answering { question, answer: "Later".to_string() },
    );
    let reply = Draft {
        group: Some("review@lap"),
        to: &back,
        body: "Answer: Skip it",
        answering: Some(&skip),
        ..Draft::default()
    };
    let refused =
        wire.post_draft(Side::Devenv, &critic, Draft { answering: Some(&later), ..reply });
    assert_eq!(refused.map(|_| ()).unwrap_err().code(), "not_offered");
    wire.post_draft(Side::Devenv, &critic, reply).unwrap();
    let again = wire.post_draft(Side::Devenv, &critic, reply).map(|_| ()).unwrap_err();
    assert_eq!(
        again,
        Refusal::AlreadyAnswered {
            group: "review@lap".to_string(),
            question,
            by: "critic".to_string(),
            answer: "Skip it".to_string(),
        }
    );

    for (side, group) in [(Side::Laptop, "review"), (Side::Devenv, "review@lap")] {
        let log = wire.service(side).log(group, question).unwrap();
        let answering = log.iter().find_map(|entry| match &entry.what {
            What::Message { answering, .. } => answering.clone(),
            _ => None,
        });
        assert_eq!(answering, Some(skip.clone()), "{side:?}'s copy: {log:?}");
    }
}

/// Zeno's notice that a member holds a group up is posted where the group is kept: the devenv,
/// which judged its own member, asks the laptop, which posts it as `@zeno`, wakes whoever waits
/// there, and sends it on to the devenv's copy. The body is in the laptop's names.
#[test]
fn a_stall_in_a_group_kept_on_another_machine_is_told_through_its_home() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &["critic"], "a brief").unwrap();

    let home = Side::Devenv.peer();
    let body =
        format!("{} has not read #4, from {}", home.outward("critic"), home.outward("builder@lap"));
    assert_eq!(body, "critic@devenv has not read #4, from builder");
    let to = ["builder@lap".to_string()];
    let (devenv, _) = wire.split(Side::Devenv);
    let Some(away) = devenv.route_zeno("review@lap", &to, &ZenoPost::new(body.clone())).unwrap()
    else {
        panic!("a replica's notice is posted by its home");
    };
    assert_eq!(away.machine, "lap");
    wire.wakes.clear();
    let Settled::Posted(posted) = wire.send(Side::Devenv, &away.call).unwrap() else {
        panic!("the home posts the notice");
    };
    assert_eq!((posted.author.as_str(), posted.group.as_str()), (ZENO, "review@lap"));
    assert!(
        wire.wakes.iter().any(|(side, wake)| *side == Side::Laptop && wake.name == "builder"),
        "{:?}",
        wire.wakes
    );
    assert_eq!(wire.read(Side::Laptop, &builder, None), [format!("review @zeno: {body}")]);
    let copy = wire.service(Side::Devenv).log("review@lap", 0).unwrap();
    let last = &copy.last().expect("the devenv holds the notice").what;
    assert!(matches!(last, What::Message { author, .. } if author == "@zeno@lap"), "{last:?}");

    let stranger = ["stranger@lap".to_string()];
    let (devenv, _) = wire.split(Side::Devenv);
    let outside = devenv.route_zeno("review@lap", &stranger, &ZenoPost::new(body.clone()));
    assert!(matches!(outside, Err(Refusal::AddresseeNotInGroup { .. })), "{outside:?}");
    let (laptop, _) = wire.split(Side::Laptop);
    let here =
        laptop.route_zeno("review", &["critic@devenv".to_string()], &ZenoPost::new(body.clone()));
    assert_eq!(here, Ok(None));
    // The home checks for itself whom a notice is for.
    let call = Call::Zeno {
        group: "review".to_string(),
        to: vec!["stranger".to_string()],
        post: ZenoPost::new(body),
        head: 0,
        replay_only: false,
    };
    let refused = wire.send(Side::Devenv, &call);
    assert!(matches!(refused, Err(Refusal::AddresseeNotInGroup { .. })), "{refused:?}");
}

/// A replica writes what its home posted as Zeno as `@zeno@lap`, and that is still Zeno: a
/// notice to a member there holds nothing up, so the stall watch on that machine does not take it
/// for a member's message and tell of it.
#[test]
fn zenos_notice_in_a_replica_holds_nobody_up() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &in_pane("p2dev"), None, "review");
    let call = Call::Zeno {
        group: "review".to_string(),
        to: vec!["p2dev".to_string()],
        post: ZenoPost::new("a notice"),
        head: 0,
        replay_only: false,
    };
    wire.send(Side::Devenv, &call).unwrap();
    let holding = wire.service(Side::Devenv).holding();
    assert!(holding.is_empty(), "{holding:?}");
}

/// A banner's entry names the machine its plugin runs on, as the group's home names it. The
/// machine that asks the home to post it is the plugin's unless it says otherwise, as it does
/// for a banner whose guard it checked for a plugin elsewhere: the home's own, or a third
/// machine's.
#[test]
fn a_banner_posted_for_another_machines_plugin_keeps_that_machine() {
    let mut wire = Wire::new();
    wire.join(Side::Laptop, &human(), None, "review");
    let raised_from = |machine: Option<&str>| Call::Zeno {
        group: "review".to_string(),
        to: vec![format!("{HUMAN}@lap")],
        post: ZenoPost {
            answers: vec!["Yes".to_string(), "No".to_string()],
            raised: Some(zeno_msg::Raised {
                plugin: "budget".to_string(),
                machine: machine.map(str::to_string),
                operation: format!("over:{machine:?}"),
                ..zeno_msg::Raised::default()
            }),
            ..ZenoPost::new("Go on?")
        },
        head: 0,
        replay_only: false,
    };
    for machine in [None, Some("lap"), Some("box")] {
        wire.send(Side::Devenv, &raised_from(machine)).unwrap();
    }
    let log = wire.service(Side::Laptop).log("review", 0).unwrap();
    let kept: Vec<Option<String>> = log
        .iter()
        .filter_map(|entry| match &entry.what {
            What::Message { raised: Some(raised), .. } => Some(raised.machine.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(kept, [Some("devenv".to_string()), None, Some("box".to_string())]);
}

/// A plugin's notice asked again under its submission, as a retry after a lost answer asks it,
/// is answered with the post the home made rather than posted twice, and still is once the home
/// has restarted with nothing but its logs.
#[test]
fn a_plugins_notice_asked_again_is_posted_once() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let operation = Operation { client: "nudger".to_string(), id: "17".to_string(), asked: 3 };
    let call = Call::Zeno {
        group: "review".to_string(),
        to: vec!["builder@lap".to_string()],
        post: ZenoPost {
            via_plugin: Some("nudger".to_string()),
            operation: Some(operation),
            ..ZenoPost::new("a notice")
        },
        head: 0,
        replay_only: false,
    };
    let notices = |wire: &mut Wire| {
        let entries = wire.service(Side::Laptop).entries("review").unwrap();
        entries
            .iter()
            .filter(|entry| matches!(&entry.what, What::Message { author, .. } if author == ZENO))
            .count()
    };
    let mut replay = call.clone();
    let Call::Zeno { replay_only, .. } = &mut replay else { unreachable!() };
    *replay_only = true;
    assert_eq!(wire.send(Side::Devenv, &replay), Err(Refusal::OperationNotFound));
    assert_eq!(notices(&mut wire), 0);
    let Settled::Posted(first) = wire.send(Side::Devenv, &call).unwrap() else { panic!() };
    let Settled::Posted(again) = wire.send(Side::Devenv, &replay).unwrap() else { panic!() };
    assert_eq!((again.author.as_str(), again.seq), (ZENO, first.seq));
    assert_eq!(notices(&mut wire), 1);

    let saved = wire.laptop.store().saved.clone().unwrap();
    let logs = wire.laptop.store().logs();
    wire.laptop = Messaging::restore(Memory::default(), saved, logs);
    let Settled::Posted(restored) = wire.send(Side::Devenv, &call).unwrap() else { panic!() };
    assert_eq!(restored.seq, first.seq);
    assert_eq!(notices(&mut wire), 1, "remembered from the log after a restart");
}

/// An urgent post stays urgent across the link both ways: replicated, it wakes a member on the
/// far machine woken already, and forwarded to the group's home, one there.
#[test]
fn an_urgent_post_wakes_members_woken_already_on_either_machine() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let first = wire.post(Side::Laptop, &builder, Some("review"), &[], "one").unwrap();
    assert_eq!(woke(&first), [("critic@devenv", Reach::Woken)]);
    let second = wire.post(Side::Laptop, &builder, Some("review"), &[], "two").unwrap();
    assert_eq!(woke(&second), [("critic@devenv", Reach::AlreadyWoken)]);
    let urgent =
        wire.post_urgently(Side::Laptop, &builder, Some("review"), &[], "now", true).unwrap();
    assert_eq!(woke(&urgent), [("critic@devenv", Reach::Woken)], "replicated urgent");

    wire.read(Side::Devenv, &critic, None);
    wire.post(Side::Devenv, &critic, None, &[], "three").unwrap();
    let again = wire.post(Side::Devenv, &critic, None, &[], "four").unwrap();
    assert_eq!(woke(&again), [("builder@lap", Reach::AlreadyWoken)]);
    let urgent = wire.post_urgently(Side::Devenv, &critic, None, &[], "now", true).unwrap();
    assert_eq!(woke(&urgent), [("builder@lap", Reach::Woken)], "forwarded urgent");
    assert_eq!(
        wire.read(Side::Laptop, &builder, None).last().map(String::as_str),
        Some("review critic@devenv: now")
    );
}

/// The wake for a devenv member is made on the devenv, where its wake socket is, and the laptop's
/// own wakes are the laptop's.
#[test]
fn each_machine_wakes_only_its_own_members() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let posted = wire.post(Side::Laptop, &builder, Some("review"), &[], "one").unwrap();
    assert!(woken_names(&posted).is_empty(), "the laptop has nobody to wake: {posted:?}");
    let (devenv, sessions) = wire.split(Side::Devenv);
    let waited = devenv.wait(&critic, None, sessions).unwrap();
    assert!(matches!(waited, zeno_msg::Waited::Ready(_)), "{waited:?}");
}

/// Each side names the other's members with the machine they are on.
#[test]
fn each_machine_names_the_other_from_where_it_stands() {
    let mut wire = Wire::new();
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");

    let laptop = wire.who(Side::Laptop, "review");
    assert_eq!(
        laptop,
        [("builder".to_string(), Liveness::Alive), ("critic@devenv".to_string(), Liveness::Alive)]
    );
    let devenv = wire.who(Side::Devenv, "review");
    assert_eq!(
        devenv,
        [("builder@lap".to_string(), Liveness::Alive), ("critic".to_string(), Liveness::Alive)]
    );
}

/// What waits unread on a member, which its own machine's daemon says, reaches the other
/// machine in that machine's names: the group a laptop calls `review` and the devenv
/// `review@lap`, and the author it calls `builder`.
#[test]
fn a_members_unread_messages_are_said_in_the_askers_names() {
    let mut wire = Wire::new();
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");

    let (laptop, sessions) = wire.split(Side::Laptop);
    let mut members = laptop.who(Some("review"), sessions).unwrap();
    let away = laptop.route_who(Some("review")).unwrap().remove(0);
    let now = wire.tick();
    let answered = {
        let (devenv, sessions) = wire.split(Side::Devenv);
        devenv.answer(&Side::Devenv.peer(), away.call.clone(), sessions, now)
    };
    let Reply::Members(mut said) = answered.reply else { panic!("{:?}", answered.reply) };
    let there = said.iter_mut().find(|member| member.name == "critic").unwrap();
    there.unread = vec![Unread {
        group: "review@lap".to_string(),
        first: 3,
        first_at_ms: 7,
        authors: vec!["builder@lap".to_string()],
        why: "it is at a dialog, waiting for somebody to answer it".to_string(),
    }];
    let (laptop, sessions) = wire.split(Side::Laptop);
    let settled =
        laptop.settle(&Side::Laptop.peer(), &away.call, Reply::Members(said), sessions, now);
    let Ok(Settled::Members(heard)) = settled.result else { panic!("{:?}", settled.result) };
    zeno_msg::heard(&mut members, &away.machine, &heard);

    let critic = members.iter().find(|member| member.name == "critic@devenv").unwrap();
    assert_eq!(
        critic.unread,
        [Unread {
            group: "review".to_string(),
            first: 3,
            first_at_ms: 7,
            authors: vec!["builder".to_string()],
            why: "it is at a dialog, waiting for somebody to answer it".to_string(),
        }]
    );
}

/// The guard counts from the author's cursor at the group's home. A replica that missed an
/// entry lets the post through to the home, which refuses it and sends what was missed with
/// the refusal; once read, the post goes through.
#[test]
fn the_guard_holds_across_the_link() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    wire.losing = true;
    wire.post(Side::Laptop, &builder, None, &[], "rebase first").unwrap();
    wire.losing = false;

    let refused = wire.post(Side::Devenv, &critic, None, &[], "pushed");
    assert_eq!(refused.unwrap_err(), Refusal::Unread { group: "review@lap".to_string(), count: 1 });
    assert_eq!(wire.read(Side::Devenv, &critic, None), ["review@lap builder@lap: rebase first"]);
    wire.post(Side::Devenv, &critic, None, &[], "rebased, then pushed").unwrap();
}

/// While the link is down a post to a group kept on the other machine fails at once, naming
/// it, and a group kept here posts as ever.
#[test]
fn a_post_to_a_group_on_an_unreachable_machine_fails_at_once() {
    let mut wire = Wire::new();
    let (builder, critic, scout) = (session("builder"), session("critic"), session("scout"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "local");
    wire.join(Side::Devenv, &scout, Some("scout"), "local");

    wire.cut();
    let refused = wire.post(Side::Devenv, &critic, Some("review"), &[], "anyone?");
    assert_eq!(
        refused.unwrap_err(),
        Refusal::Unreachable { group: "review@lap".to_string(), machine: "lap".to_string() }
    );
    let posted = wire.post(Side::Devenv, &critic, Some("local"), &[], "still here").unwrap();
    assert_eq!(woke(&posted), [("scout", Reach::Woken)]);
    assert_eq!(wire.devenv.behind("review@lap"), Some("lap"));
}

/// What was posted while the link was down reaches the replica when it comes back, and wakes
/// its member once.
#[test]
fn a_replica_catches_up_when_the_link_returns() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    wire.cut();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let posted = laptop.post(&builder, None, &[], "while you were away", sessions, 90).unwrap();
    assert_eq!(posted.tell.len(), 1, "the devenv is told when the link returns: {posted:?}");
    wire.mend();

    assert_eq!(wire.devenv.behind("review@lap"), None);
    assert_eq!(
        wire.read(Side::Devenv, &critic, None),
        ["review@lap builder@lap: while you were away"]
    );
}

/// A refetch that took a post before the home sent it on does not leave the home's answer saying
/// it reached nobody: the replica says whom it reached for entries it already took.
#[test]
fn a_post_a_refetch_took_first_still_says_whom_it_reached() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let posted = laptop.post(&builder, None, &[], "rebase first", sessions, now).unwrap();
    // The devenv's link-up refetch, run late, fetches the post before the laptop sends it on.
    for (group, head) in wire.devenv.replicas_of("lap") {
        wire.send(Side::Devenv, &Call::Since { group, after: head }).expect("the link is up");
    }
    let reached = wire.tell(Side::Laptop, &posted.tell);

    assert_eq!(
        reached,
        [("critic@devenv".to_string(), Reach::Woken)],
        "the home's answer does not say the critic was reached"
    );
}

/// `review` is the group kept here when there is one, and `review@lap` the laptop's.
#[test]
fn a_bare_group_name_is_the_one_kept_here() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review@lap");
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&critic, None, Some("review"), sessions, 50).unwrap();

    let here = wire.post(Side::Devenv, &critic, Some("review"), &[], "to the devenv's").unwrap();
    assert_eq!(here.group, "review");
    let there =
        wire.post(Side::Devenv, &critic, Some("review@lap"), &[], "to the laptop's").unwrap();
    assert_eq!(there.group, "review@lap");
    assert_eq!(wire.read(Side::Laptop, &builder, None), ["review critic@devenv: to the laptop's"]);
}

/// Someone on another machine is addressed within a group both are in; with none, the post is
/// refused rather than making a group the other never joined.
/// A post to someone on another machine, sharing no group with them, makes the group of
/// exactly them on the author's machine, as it does on one; the other machine holds it as a
/// replica and wakes its own member.
#[test]
fn a_post_to_someone_elsewhere_makes_the_group_of_them_here() {
    let mut wire = Wire::new();
    let (builder, critic, scout) = (session("builder"), session("critic"), session("scout"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "far");
    wire.join(Side::Laptop, &scout, Some("scout"), "near");

    let posted = wire.post(Side::Laptop, &scout, None, &["critic"], "hi").unwrap();
    assert_eq!(
        (posted.group.as_str(), woke(&posted)),
        ("critic+scout", vec![("critic@devenv", Reach::Woken)])
    );
    assert_eq!(wire.read(Side::Devenv, &critic, None), ["critic+scout@lap scout@lap: hi"]);

    let posted = wire.post(Side::Devenv, &critic, None, &["scout@lap"], "back").unwrap();
    assert_eq!(posted.group, "critic+scout@lap", "the group the two share, wherever it is kept");
    let posted = wire.post(Side::Devenv, &critic, None, &["builder"], "and you").unwrap();
    assert_eq!(
        (posted.group.as_str(), woke(&posted)),
        ("builder+critic", vec![("builder@lap", Reach::Woken)])
    );
    let posted =
        wire.post(Side::Laptop, &builder, None, &["critic", "scout"], "all of you").unwrap();
    assert_eq!(posted.group, "builder+critic+scout");
}

/// `--to` a pane on another machine reaches the agent in it, though it never joined anything:
/// that machine makes it a participant, named after the pane, as `--to` does there.
#[test]
fn a_post_to_a_pane_on_another_machine_rings_it_there() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    let posted = wire.post(Side::Laptop, &builder, None, &["p2dev"], "carry on").unwrap();
    assert_eq!(
        (posted.group.as_str(), woke(&posted)),
        ("builder+p2dev", vec![("p2dev@devenv", Reach::Woken)])
    );
    let rung: Vec<_> = wire.wakes.iter().filter(|(side, _)| *side == Side::Devenv).collect();
    assert_eq!(rung.len(), 1);
    assert_eq!(rung[0].1.via, Via::Pane("p2dev".to_string()));

    let refused = wire.post(Side::Laptop, &builder, None, &["nobody"], "anyone?");
    assert_eq!(refused.unwrap_err(), Refusal::NoSuchParticipant { name: "nobody".to_string() });
}

/// A pane on another machine is addressed by its name too, bare or with its machine: the other
/// machine answers for the name, as it does for the pane's id.
#[test]
fn a_post_to_a_pane_on_another_machine_by_its_name_rings_it_there() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    wire.sessions.names.borrow_mut().insert("p2dev".to_string(), "otter".to_string());
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    for to in ["otter@devenv", "otter"] {
        let posted = wire.post(Side::Laptop, &builder, None, &[to], "carry on").unwrap();
        assert_eq!(woke(&posted), vec![("p2dev@devenv", Reach::Woken)], "{to}");
        wire.read(Side::Devenv, &in_pane("p2dev"), None);
    }
}

/// An agent known by its pane on another machine is shown by the pane's callsign with the
/// machine, as one here is by its callsign: in the group made for the two, in the `from` of
/// what wakes the other, and beside its id in every answer. The machine that has the pane says
/// what it is called, in the frames that name it.
#[test]
fn a_pane_on_another_machine_is_shown_by_its_callsign() {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1lap");
    wire.pane(Side::Devenv, "p2dev");
    let mut names = wire.sessions.names.borrow_mut();
    names.insert("p1lap".to_string(), "heron".to_string());
    names.insert("p2dev".to_string(), "otter".to_string());
    drop(names);
    let (heron, otter) = (in_pane("p1lap"), in_pane("p2dev"));

    let posted = wire.post(Side::Laptop, &heron, None, &["otter@devenv"], "carry on").unwrap();
    assert_eq!(
        (posted.group.as_str(), woke(&posted)),
        ("heron+otter", vec![("p2dev@devenv", Reach::Woken)])
    );
    let rung = wire.wakes.iter().find(|(side, _)| *side == Side::Devenv).expect("rung there");
    assert_eq!(
        (rung.1.notice.group.as_str(), &rung.1.notice.from[..]),
        ("heron+otter@lap", &["heron@lap".to_string()][..])
    );

    wire.read(Side::Devenv, &otter, None);
    wire.wakes.clear();
    let answered = wire.post(Side::Devenv, &otter, None, &["p1lap@lap"], "done").unwrap();
    assert_eq!(answered.group, "heron+otter@lap");
    let rung = wire.wakes.iter().find(|(side, _)| *side == Side::Laptop).expect("rung here");
    assert_eq!(rung.1.notice.from, ["otter@devenv"]);

    let (laptop, sessions) = wire.split(Side::Laptop);
    let called = laptop.called(sessions);
    assert_eq!(called.get("p2dev@devenv").map(String::as_str), Some("otter@devenv"));
    assert_eq!(called.get("p1lap").map(String::as_str), Some("heron"));
    let (devenv, sessions) = wire.split(Side::Devenv);
    assert_eq!(devenv.called(sessions).get("p1lap@lap").map(String::as_str), Some("heron@lap"));
}

#[test]
fn a_peer_looks_up_a_panes_id_only_while_it_is_open() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    wire.join(Side::Devenv, &in_pane("p2dev"), None, "work");
    let whom = Call::Whom { name: "p2dev".into() };
    assert_eq!(
        wire.send(Side::Laptop, &whom).unwrap(),
        Settled::Named(Some("p2dev@devenv".into()))
    );

    wire.sessions.panes.borrow_mut().remove("p2dev");
    assert_eq!(wire.send(Side::Laptop, &whom).unwrap(), Settled::Named(None));
}

/// What a pane on another machine is called is kept with the participants, so a restart here
/// still shows the authors of a log kept here by their callsigns before that machine says
/// anything again.
#[test]
fn a_callsign_heard_from_another_machine_is_kept() {
    let mut laptop = Messaging::new(Memory::default());
    let devenv = Side::Laptop.peer();
    laptop.heard_callsigns(&devenv, [("p2dev".to_string(), "otter".to_string())]);
    // Only the machine with the pane says what it is called.
    laptop.heard_callsigns(
        &devenv,
        [
            ("p1lap@lap".to_string(), "heron@lap".to_string()),
            ("p3".to_string(), "@human".to_string()),
        ],
    );
    let saved = laptop.store().saved.clone().expect("saved");
    assert_eq!(
        saved.called_elsewhere,
        BTreeMap::from([("p2dev@devenv".to_string(), "otter@devenv".to_string())])
    );

    let mut restored = Messaging::restore(Memory::default(), saved, BTreeMap::new());
    let called = restored.called(&Sessions::default());
    assert_eq!(called.get("p2dev@devenv").map(String::as_str), Some("otter@devenv"));
}

/// A name a pane goes by on each machine means neither, as it does to `zeno pane send`: the
/// post is refused naming both, and the machine or the id says which.
#[test]
fn a_name_panes_go_by_on_both_machines_is_refused_naming_each() {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1lap");
    wire.pane(Side::Devenv, "p2dev");
    for pane in ["p1lap", "p2dev"] {
        wire.sessions.names.borrow_mut().insert(pane.to_string(), "otter".to_string());
    }
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    let refused = wire.post(Side::Laptop, &builder, None, &["otter"], "which?").unwrap_err();
    assert_eq!(
        refused,
        Refusal::WhichParticipant {
            name: "otter".to_string(),
            candidates: vec!["p1lap".to_string(), "p2dev@devenv".to_string()],
        }
    );
    let posted = wire.post(Side::Laptop, &builder, None, &["otter@devenv"], "there").unwrap();
    assert_eq!(woke(&posted), vec![("p2dev@devenv", Reach::Woken)]);
    let posted = wire.post(Side::Laptop, &builder, None, &["p1lap"], "here").unwrap();
    assert_eq!(woke(&posted), vec![("p1lap", Reach::Woken)]);
}

/// On the other machine a pane goes by the name a participant in another pane joined by. That
/// machine names both by their panes' ids rather than answering with the pane, so the post is
/// refused naming each, and either id with the machine reaches it.
#[test]
fn a_name_a_pane_and_a_participant_go_by_on_another_machine_is_refused_naming_each() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p3dev");
    wire.join(Side::Devenv, &in_pane("p3dev"), Some("review"), "council");
    wire.pane(Side::Devenv, "p2dev");
    wire.sessions.names.borrow_mut().insert("p2dev".to_string(), "review".to_string());
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "crew");

    let refused = wire.post(Side::Laptop, &builder, None, &["review"], "which?").unwrap_err();
    assert_eq!(
        refused,
        Refusal::WhichParticipant {
            name: "review".to_string(),
            candidates: vec!["p2dev@devenv".to_string(), "p3dev@devenv".to_string()],
        }
    );
    let posted = wire.post(Side::Laptop, &builder, None, &["p3dev@devenv"], "you").unwrap();
    assert_eq!(woke(&posted), vec![("review@devenv", Reach::Woken)]);
}

/// A pane on another machine is still an address once the agent in it has joined under a name
/// of its own: the other machine answers with that name, and the post reaches it.
#[test]
fn a_post_to_a_pane_on_another_machine_reaches_the_name_its_agent_took() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    let src = Caller { pane: Some("p2dev".to_string()), ..session("src") };
    wire.join(Side::Devenv, &src, Some("src"), "far");
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    let posted = wire.post(Side::Laptop, &builder, None, &["p2dev"], "report back").unwrap();
    assert_eq!(
        (posted.group.as_str(), woke(&posted)),
        ("builder+src", vec![("src@devenv", Reach::Woken)])
    );
    wire.read(Side::Laptop, &builder, None);
    let posted = wire.post(Side::Laptop, &builder, None, &["p2dev@devenv"], "again").unwrap();
    assert_eq!(posted.group, "builder+src");
    assert_eq!(
        wire.read(Side::Devenv, &src, Some("builder+src")),
        ["builder+src@lap builder@lap: report back", "builder+src@lap builder@lap: again"]
    );

    let found = wire.found(Side::Laptop, &["p2dev".to_string()]).unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let added = laptop
        .group_members(&builder, "review", &["p2dev".to_string()], &[], &found, sessions, now)
        .unwrap();
    assert_eq!(added.added, ["src@devenv"]);
}

/// The group of this machine's `critic` and `builder` goes by `builder+critic`, so the group of
/// `builder` and the other machine's `critic` takes the next free name.
#[test]
fn a_pair_whose_name_is_taken_by_another_pair_takes_the_next() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Laptop, &critic, Some("critic"), "other");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "far");
    wire.post(Side::Laptop, &builder, None, &["critic"], "near").unwrap();

    let posted = wire.post(Side::Laptop, &builder, None, &["critic@devenv"], "far").unwrap();
    assert_eq!(posted.group, "builder+critic-2");
    assert_eq!(woke(&posted), [("critic@devenv", Reach::Woken)]);
}

/// A program's post as the laptop's human to a group kept on the devenv, whose answer was lost,
/// is asked for again after that group was deleted and the laptop let its copy go: the retry
/// goes where the first went, rather than making a group of its own here, and the home answers
/// it from the post it kept.
#[test]
fn a_programs_retry_goes_where_its_post_went_and_is_answered_from_the_home() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    let operation = Operation { client: "lookout".to_string(), id: "x".to_string(), asked: 7 };
    let to = ["critic@devenv".to_string()];
    let draft = Draft { to: &to, body: "ship it", operation: Some(&operation), ..Draft::default() };

    let (laptop, sessions) = wire.split(Side::Laptop);
    let Route::Away(away) = laptop.route_post(&human(), &draft, sessions).unwrap() else {
        panic!("review is kept on the devenv")
    };
    assert_eq!(wire.laptop.store().durable_saves, 1, "kept through a power loss before it is sent");
    let reply = wire.answer_unheard(Side::Laptop, &away.call);
    let Reply::Posted { seq, .. } = reply else { panic!("{reply:?}") };

    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.group_delete(&critic, "review", sessions).unwrap();
    wire.laptop.forget_replica(&Side::Laptop.peer(), "review").unwrap();

    let again = wire.post_draft(Side::Laptop, &human(), draft).unwrap();
    assert_eq!((again.already, again.seq), (true, seq));
    assert_eq!(wire.laptop.store().durable_saves, 1, "a retry records nothing new");
    assert!(wire.laptop.groups().is_empty(), "{:?}", wire.laptop.groups());
}

/// A wait that names a group kept elsewhere without its machine waits on that group.
#[test]
fn a_wait_on_a_replicas_short_name_is_answered_by_its_messages() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let (devenv, sessions) = wire.split(Side::Devenv);
    let waited = devenv.wait(&critic, Some("review"), sessions).unwrap();
    assert!(matches!(waited, zeno_msg::Waited::Waiting { .. }), "{waited:?}");
    assert!(devenv.is_waiting("critic", Some("review@lap")));
    wire.post(Side::Laptop, &human(), Some("review"), &[], "look").unwrap();
    assert!(!wire.devenv.is_waiting("critic", Some("review@lap")), "the message answered it");
}

/// A machine that lost the answer to a post asks its home whether it has it, which makes no post.
#[test]
fn a_lost_posts_lookup_finds_it_and_never_makes_it() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    let operation = Operation { client: "lookout".to_string(), id: "x".to_string(), asked: 7 };
    let draft = Draft { body: "ship it", operation: Some(&operation), ..Draft::default() };
    let draft = Draft { group: Some("review@devenv"), ..draft };
    let (laptop, sessions) = wire.split(Side::Laptop);
    let Route::Away(away) = laptop.route_post(&human(), &draft, sessions).unwrap() else {
        panic!("review is kept on the devenv")
    };
    let lookup = away.call.lookup().expect("a post under an operation");
    let kept = wire.devenv.entries("review").unwrap().to_vec();

    let reply = wire.answer_unheard(Side::Laptop, &lookup);
    assert!(matches!(reply, Reply::Refused { refusal: Refusal::EmptyBody, .. }), "{reply:?}");
    assert_eq!(wire.devenv.entries("review").unwrap(), kept);

    let reply = wire.answer_unheard(Side::Laptop, &away.call);
    let Reply::Posted { seq, .. } = reply else { panic!("{reply:?}") };
    let kept = wire.devenv.entries("review").unwrap().to_vec();
    let found = Reply::Repeated { group: "review".to_string(), seq };
    assert_eq!(wire.answer_unheard(Side::Laptop, &lookup), found);
    assert_eq!(wire.devenv.entries("review").unwrap(), kept);

    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.group_delete(&critic, "review", sessions).unwrap();
    assert_eq!(wire.answer_unheard(Side::Laptop, &lookup), found);
}

/// A program's post whose route could not be kept is not sent, and nothing remembers sending it:
/// a retry routes afresh once the store takes it.
#[test]
fn a_programs_post_whose_route_could_not_be_kept_is_not_remembered() {
    let mut wire = Wire::new();
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    let operation = Operation { client: "lookout".to_string(), id: "x".to_string(), asked: 7 };
    let to = ["critic@devenv".to_string()];
    let draft = Draft { to: &to, body: "ship it", operation: Some(&operation), ..Draft::default() };

    wire.laptop.store_mut().failing_saves = true;
    let (laptop, sessions) = wire.split(Side::Laptop);
    let refused = laptop.route_post(&human(), &draft, sessions);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");
    assert_eq!(wire.laptop.repeat(&operation, 0), Ok(None));

    wire.laptop.store_mut().failing_saves = false;
    let posted = wire.post_draft(Side::Laptop, &human(), draft).unwrap();
    assert!(!posted.already);
}

/// A laptop human in a group kept on the devenv is woken by the laptop, through the same
/// reach a post made on the laptop would use: the human's home is where the app runs.
#[test]
fn a_devenv_post_to_the_human_is_reached_on_the_laptop() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    assert_eq!(wire.join(Side::Laptop, &human(), None, "review"), "review@devenv");

    let posted = wire.post(Side::Devenv, &critic, None, &[HUMAN], "a question for you").unwrap();
    assert_eq!(woke(&posted), [("@human@lap", Reach::Waiting)]);
    let (laptop, sessions) = wire.split(Side::Laptop);
    let waited = laptop.wait(&human(), None, sessions).unwrap();
    let zeno_msg::Waited::Ready(notices) = waited else { panic!("the human has one unread") };
    assert_eq!(notices[0].group, "review@devenv");
    assert_eq!(notices[0].to_you, 1);
}

/// A replica is not kept, but the cursors on it are: after a restart the refetch counts only
/// what the participant had not read.
#[test]
fn a_cursor_on_a_group_kept_elsewhere_survives_a_restart() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &[], "read this").unwrap();
    assert_eq!(wire.read(Side::Devenv, &critic, None).len(), 1);

    let saved = wire.devenv.store().saved.clone().unwrap();
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    wire.cut();
    wire.mend();
    assert!(wire.read(Side::Devenv, &critic, None).is_empty(), "read before the restart");
    wire.post(Side::Devenv, &critic, None, &[], "nothing unread, so this goes").unwrap();
}

/// A replica is not kept, so a daemon that starts holds an empty one for each group kept
/// elsewhere that a cursor names. An agent in a pane woken for it and not yet reading neither
/// stops the daemon starting nor goes unwoken, and the group answers, empty and behind, until
/// the link returns: a bare join finds it rather than making a group of the same name here.
#[test]
fn a_group_kept_elsewhere_is_held_from_the_start_after_a_restart() {
    let mut wire = Wire::new();
    wire.sessions.agents.borrow_mut().insert("p1".to_string());
    let (builder, critic) = (in_pane("p1"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    assert_eq!(wire.join(Side::Laptop, &builder, Some("builder"), "review"), "review@devenv");
    let posted = wire.post(Side::Devenv, &critic, None, &[], "unread at the restart").unwrap();
    assert_eq!(woke(&posted), [("builder@lap", Reach::Woken)]);

    let saved = wire.laptop.store().saved.clone().unwrap();
    wire.laptop = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    wire.cut();
    assert!(wire.laptop.outstanding().is_empty(), "nothing is rung before the refetch");
    let (laptop, sessions) = wire.split(Side::Laptop);
    assert!(laptop.went_idle("builder", sessions, 99, |_| true).0.is_empty());
    assert_eq!(laptop.log("review@devenv", 0), Ok(Vec::new()));
    assert_eq!(laptop.behind("review"), Some("devenv"));
    assert_eq!(
        laptop.route_join(&builder, Some("builder"), Some("review"), sessions),
        Err(Refusal::Unreachable {
            group: "review@devenv".to_string(),
            machine: "devenv".to_string()
        })
    );

    wire.wakes.clear();
    wire.mend();
    let rung: Vec<u64> = wire
        .wakes
        .iter()
        .filter(|(side, wake)| *side == Side::Laptop && wake.name == "builder")
        .map(|(_, wake)| wake.notice.count)
        .collect();
    assert_eq!(rung, [1], "woken once, for what it had not read");
    assert_eq!(
        wire.read(Side::Laptop, &builder, None),
        ["review@devenv critic@devenv: unread at the restart"]
    );
}

/// The same entries twice wake nobody again, and say whom they reached when they were taken;
/// entries after a gap are refused with the head the gap follows.
#[test]
fn applying_skips_what_it_has_and_reports_a_gap() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &[], "one").unwrap();

    let whole = wire.laptop.since("review", 0).unwrap();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let again = devenv.apply(&Side::Devenv.peer(), whole.clone(), sessions, 70).unwrap();
    assert!(again.wakes.is_empty(), "the same entries woke somebody again: {again:?}");
    assert_eq!(again.reached, [("critic".to_string(), Reach::Woken)], "{again:?}");

    let head = whole.entries.last().unwrap().seq;
    let mut ahead = whole;
    // A creation begins a group, whatever its number, so a gap is in what follows one.
    ahead.entries.retain(|entry| !matches!(entry.what, What::Created { .. }));
    ahead.entries.iter_mut().for_each(|entry| entry.seq += head + 1);
    assert_eq!(devenv.apply(&Side::Devenv.peer(), ahead, sessions, 71), Err(head));
}

#[test]
fn a_name_crossing_the_link_is_turned_into_the_receivers_own() {
    let devenv_sees_laptop = Side::Devenv.peer();
    assert_eq!(devenv_sees_laptop.inward("builder"), "builder@lap");
    assert_eq!(devenv_sees_laptop.inward("critic@devenv"), "critic");
    assert_eq!(devenv_sees_laptop.inward("@human"), "@human@lap");
    assert_eq!(devenv_sees_laptop.inward("scout@other"), "scout@other");
    let _ = Reply::Found(true);
}

/// Whom the human's windows were told of, on each machine.
fn told_the_human(wire: &Wire) -> Vec<(Side, &str)> {
    wire.wakes
        .iter()
        .filter(|(_, wake)| wake.via == Via::Human)
        .map(|(side, wake)| (*side, wake.notice.group.as_str()))
        .collect()
}

/// A directed council on the laptop: members may address the director and the human only.
fn directed(membership: &[&str]) -> Policy {
    let set = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    Policy {
        ring: BTreeMap::from([
            ("director".to_string(), set(&["*"])),
            ("*".to_string(), set(&["director"])),
        ]),
        allow: BTreeMap::from([
            ("director".to_string(), set(&["*"])),
            ("*".to_string(), set(&["director", HUMAN])),
        ]),
        membership: set(membership),
        may_override: None,
        delivery: Delivery::Now,
        paused: false,
    }
}

/// A director on the laptop adds a devenv pane to its council and briefs it. The agent there
/// reads the brief, which gives the pane's participant its wake socket, and names itself: the
/// laptop is told the name took the pane's place, so its policy does not hold the name out.
/// Whether the name is taken with the join or on its own, the council has it and not the pane.
#[test]
fn a_devenv_pane_added_to_a_laptop_council_takes_a_name_in_it() {
    for joining_the_council in [true, false] {
        let mut wire = Wire::new();
        wire.pane(Side::Devenv, "p9");
        let director = session("director");
        let now = wire.tick();
        let (laptop, sessions) = wire.split(Side::Laptop);
        laptop.join(&director, Some("director"), None, sessions, now).unwrap();
        let policy = Some(directed(&["director", HUMAN]));
        laptop.group_new(&director, "council", policy, &[], &[], sessions, now).unwrap();
        let found = wire.found(Side::Laptop, &["p9".to_string()]).unwrap();
        let now = wire.tick();
        let (laptop, sessions) = wire.split(Side::Laptop);
        let added = laptop
            .group_members(&director, "council", &["p9".to_string()], &[], &found, sessions, now)
            .unwrap();
        wire.tell(Side::Laptop, &added.tell);
        wire.post(Side::Laptop, &director, Some("council"), &["p9"], "brief").unwrap();

        let tracer = Caller { pane: Some("p9".to_string()), ..session("tracer") };
        assert_eq!(wire.read(Side::Devenv, &tracer, None), ["council@lap director@lap: brief"]);
        if joining_the_council {
            assert_eq!(wire.join(Side::Devenv, &tracer, Some("tracer"), "council"), "council@lap");
        } else {
            let now = wire.tick();
            let (devenv, sessions) = wire.split(Side::Devenv);
            devenv.join(&tracer, Some("tracer"), None, sessions, now).unwrap();
            wire.fold(Side::Devenv);
        }

        let posted = wire.post(Side::Devenv, &tracer, None, &["director"], "done").unwrap();
        assert_eq!(woke(&posted), [("director@lap", Reach::Woken)]);
        let members = |wire: &Wire, side: Side, group: &str| {
            let service = match side {
                Side::Laptop => &wire.laptop,
                Side::Devenv => &wire.devenv,
            };
            let summary = service.groups().into_iter().find(|summary| summary.name == group);
            summary.unwrap().members
        };
        assert_eq!(members(&wire, Side::Laptop, "council"), ["director", "tracer@devenv"]);
        assert_eq!(members(&wire, Side::Devenv, "council@lap"), ["director@lap", "tracer"]);
    }
}

/// A post forwarded to the group's home runs through the home's policy, as one made there
/// does, and its refusal comes back in the author's names.
#[test]
fn a_forwarded_post_is_held_to_the_homes_policy() {
    let mut wire = Wire::new();
    let (director, builder, critic) = (session("director"), session("builder"), session("critic"));
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.join(&director, Some("director"), None, sessions, now).unwrap();
    laptop
        .group_new(&director, "council", Some(directed(&["*"])), &[], &[], sessions, now)
        .unwrap();
    wire.join(Side::Laptop, &builder, Some("builder"), "council");
    assert_eq!(wire.join(Side::Devenv, &critic, Some("critic"), "council"), "council@lap");

    let refused =
        wire.post(Side::Devenv, &critic, Some("council"), &["builder"], "over the director");
    assert_eq!(
        refused.unwrap_err(),
        Refusal::NotAllowed {
            addressee: "builder@lap".to_string(),
            group: "council@lap".to_string(),
            allowed: vec!["director@lap".to_string(), HUMAN.to_string()],
        }
    );
    let posted = wire.post(Side::Devenv, &critic, None, &[], "done").unwrap();
    assert_eq!(woke(&posted), [("director@lap", Reach::Woken)], "the ring set binds too");
}

/// A group's membership rule binds a join forwarded from another machine.
#[test]
fn a_forwarded_join_is_held_to_the_homes_membership() {
    let mut wire = Wire::new();
    let director = session("director");
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.join(&director, Some("director"), None, sessions, now).unwrap();
    laptop
        .group_new(&director, "council", Some(directed(&["director"])), &[], &[], sessions, now)
        .unwrap();

    let (devenv, sessions) = wire.split(Side::Devenv);
    let route =
        devenv.route_join(&session("critic"), Some("critic"), Some("council@lap"), sessions);
    let Route::Away(away) = route.unwrap() else { panic!("council is kept on the laptop") };
    assert_eq!(
        wire.send(Side::Devenv, &away.call).unwrap_err(),
        Refusal::NotPermitted {
            name: "critic".to_string(),
            group: "council@lap".to_string(),
            action: Action::Join,
            permitted: vec!["director@lap".to_string()],
        }
    );
}

/// A paused group wakes nobody on either machine, and resuming it wakes each machine's own
/// members for what they have unread.
#[test]
fn a_pause_at_the_home_holds_on_every_machine_until_it_is_resumed() {
    let mut wire = Wire::new();
    let (builder, critic, scout) = (session("builder"), session("critic"), session("scout"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Devenv, &scout, Some("scout"), "review");
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let paused = laptop.pause(&builder, "review", sessions, now).unwrap();
    wire.tell(Side::Laptop, &paused.tell);

    let posted = wire.post(Side::Devenv, &critic, None, &[], "while paused").unwrap();
    assert_eq!(woke(&posted), [("builder@lap", Reach::Paused), ("scout", Reach::Paused)]);
    wire.read(Side::Laptop, &builder, None);
    let posted = wire.post(Side::Laptop, &builder, Some("review"), &["scout"], "and this").unwrap();
    assert_eq!(woke(&posted), [("scout@devenv", Reach::Paused)]);

    let (devenv, sessions) = wire.split(Side::Devenv);
    let refused = devenv.pause(&critic, "review@lap", sessions, 99);
    assert_eq!(
        refused.unwrap_err(),
        Refusal::KeptElsewhere { group: "review@lap".to_string(), machine: "lap".to_string() }
    );

    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let resumed = laptop.resume(&builder, "review", sessions, now).unwrap();
    assert!(woke(&resumed).is_empty(), "the laptop's only member resumed it: {resumed:?}");
    let reached = wire.tell(Side::Laptop, &resumed.tell);
    assert_eq!(reached, [("scout@devenv".to_string(), Reach::Woken)]);
}

/// The human is homed where the app runs. A post made on the devenv, in a group kept there,
/// wakes the laptop's human through the laptop's windows, as a post made on the laptop does:
/// addressed, or rung by the default policy, which rings the human wherever it is homed.
#[test]
fn a_devenv_post_tells_the_laptops_windows_of_the_human() {
    let mut wire = Wire::new();
    wire.sessions.attended.set(true);
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");

    let posted = wire.post(Side::Devenv, &critic, None, &[HUMAN], "a question for you").unwrap();
    assert_eq!(woke(&posted), [("@human@lap", Reach::Woken)]);
    assert_eq!(told_the_human(&wire), [(Side::Laptop, "review@devenv")]);

    wire.read(Side::Laptop, &human(), None);
    wire.wakes.clear();
    let posted = wire.post(Side::Devenv, &critic, None, &[], "and to everyone").unwrap();
    assert_eq!(woke(&posted), [("@human@lap", Reach::Woken)]);
    assert_eq!(told_the_human(&wire), [(Side::Laptop, "review@devenv")]);
}

/// A devenv member's post to the human in a group kept on the laptop is appended there, and
/// the laptop tells its windows; the devenv, which is not the human's home, tells nobody.
#[test]
fn a_devenv_post_in_a_laptop_group_tells_the_laptops_windows() {
    let mut wire = Wire::new();
    wire.sessions.attended.set(true);
    let critic = session("critic");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let posted = wire.post(Side::Devenv, &critic, None, &[HUMAN], "a question for you").unwrap();
    assert_eq!(woke(&posted), [("@human@lap", Reach::Woken)]);
    assert_eq!(told_the_human(&wire), [(Side::Laptop, "review")]);
}

/// The guard does not hold the human's post, on the laptop or at a home elsewhere: a person is
/// not a model, and reads in a window the daemon cannot see.
#[test]
fn the_human_is_exempt_from_the_guard_across_the_link() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.post(Side::Devenv, &critic, None, &[], "unread by the human").unwrap();

    let posted = wire.post(Side::Laptop, &human(), None, &["critic"], "go ahead").unwrap();
    assert_eq!(posted.group, "review@devenv");
    assert_eq!(woke(&posted), [("critic@devenv", Reach::Woken)]);
}

/// Refetching a replica from nothing, after a restart, replays its log. A member who left is not
/// reached for what came while it was a member, and the human who left is told nothing waits,
/// so a banner from before the restart comes down rather than going up again.
#[test]
fn a_replayed_replica_reaches_nobody_who_left() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.post(Side::Devenv, &critic, None, &[], "for everyone").unwrap();
    wire.post(Side::Devenv, &critic, Some("review"), &[HUMAN], "a question for you").unwrap();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let away = laptop.route_leave(&human(), Some("review"), sessions).unwrap();
    for away in away {
        wire.send(Side::Laptop, &away.call).unwrap();
    }

    let saved = wire.laptop.store().saved.clone().unwrap();
    wire.laptop = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    wire.cut();
    wire.wakes.clear();
    wire.mend();
    let told: Vec<(&str, u64)> = wire
        .wakes
        .iter()
        .filter(|(side, wake)| *side == Side::Laptop && wake.via == Via::Human)
        .map(|(_, wake)| (wake.notice.group.as_str(), wake.notice.count))
        .collect();
    assert_eq!(told, [("review@devenv", 0)], "the human is told nothing waits, and no more");
    // Once at most, for the whole replay: not at all while it still counts as woken from
    // before the restart.
    let builder_woken =
        wire.wakes.iter().filter(|(side, wake)| *side == Side::Laptop && wake.name == "builder");
    assert!(builder_woken.count() <= 1, "builder woken per message: {:?}", wire.wakes);
}

/// A join by a bare name that nothing here holds, while a machine this one has linked to cannot
/// be reached: that machine may keep a group by the name, so a new one here would shadow it.
/// A machine never linked to says nothing, and a join names a group elsewhere in full to go
/// there, or `group new` makes one here.
#[test]
fn a_bare_name_join_is_not_made_a_group_here_while_a_known_machine_is_down() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.cut();

    let builder = session("builder");
    let (laptop, sessions) = wire.split(Side::Laptop);
    let route = laptop.route_join(&builder, Some("builder"), Some("review"), sessions);
    assert!(!matches!(route, Ok(Route::Here)), "would shadow review@devenv: {route:?}");
    let Err(Refusal::Unchecked { group, machines }) = route else { panic!("{route:?}") };
    assert_eq!((group.as_str(), machines), ("review", vec!["devenv".to_string()]));

    let made = laptop.group_new(&builder, "review", None, &[], &[], sessions, 1);
    assert!(made.is_ok(), "group new makes it here regardless: {made:?}");
}

/// A group's policy, members and pause are changed on its home. Named here by its bare name, as
/// every other verb takes it, a group kept elsewhere is refused as such, naming where.
#[test]
fn a_change_to_a_group_kept_elsewhere_by_its_bare_name_says_where_it_is_kept() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    let (laptop, sessions) = wire.split(Side::Laptop);
    let paused = laptop.pause(&builder, "review", sessions, 1);
    assert_eq!(
        paused.map(|_| ()),
        Err(Refusal::KeptElsewhere {
            group: "review@devenv".to_string(),
            machine: "devenv".to_string()
        })
    );
}

/// Entries that would leave a gap are not taken, and neither is the policy they came with: a
/// pause ahead of the entries that explain it would hold wakes for no reason anybody can read.
#[test]
fn a_batch_refused_for_a_gap_leaves_the_replicas_policy_alone() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let mut ahead = wire.laptop.since("review", 0).unwrap();
    let head = ahead.entries.last().unwrap().seq;
    ahead.entries.retain(|entry| !matches!(entry.what, What::Created { .. }));
    ahead.entries.iter_mut().for_each(|entry| entry.seq += head + 1);
    ahead.policy.paused = true;
    let (devenv, sessions) = wire.split(Side::Devenv);
    assert_eq!(devenv.apply(&Side::Devenv.peer(), ahead, sessions, 90), Err(head));
    let replica = devenv.groups().into_iter().find(|group| group.name == "review@lap").unwrap();
    assert!(!replica.policy.paused, "took the policy of a batch it refused");
}

/// What a link carries in one frame, which the reader refuses past this size and ends the link.
const FRAME: usize = 16 << 20;

/// A log bigger than a frame is fetched a page at a time: sent whole, the frame is refused, the
/// link ends, and the refetch when it comes back asks for the same again.
#[test]
fn a_log_bigger_than_a_frame_is_fetched_in_pages() {
    let mut wire = Wire::new();
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    // A member on the devenv, or its replica is not held; the posts are not sent on, so the
    // pages below are what bring them.
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    let joined = wire.devenv.log("review@lap", 0).unwrap().last().unwrap().seq;
    wire.losing = true;
    let page = "x".repeat(zeno_msg::LARGEST_BODY - 1024);
    for _ in 0..18 {
        wire.post(Side::Laptop, &builder, None, &[], &page).unwrap();
    }
    wire.losing = false;

    let caught = wire.laptop.since("review", 0).unwrap();
    let bytes: usize = caught
        .entries
        .iter()
        .map(|entry| match &entry.what {
            What::Message { body, .. } => body.len(),
            _ => 0,
        })
        .sum();
    assert!(bytes < FRAME, "one answer holds {bytes} bytes of bodies");

    // Asked again from each page's last entry, the pages together are the whole log, and the
    // replica they are applied to holds every message.
    let (mut after, mut pages, mut more) = (joined, 0, true);
    while more {
        let page = wire.laptop.since("review", after).unwrap();
        let (devenv, sessions) = wire.split(Side::Devenv);
        let applied = devenv.apply(&Side::Devenv.peer(), page.clone(), sessions, 99).unwrap();
        after = page.entries.last().unwrap().seq;
        assert_eq!(applied.more, page.more.then_some(after));
        more = page.more;
        pages += 1;
    }
    assert!(pages > 1, "one page for the whole log");
    let replica = wire.devenv.log("review@lap", 0).unwrap();
    let messages = replica.iter().filter(|entry| matches!(entry.what, What::Message { .. }));
    assert_eq!(messages.count(), 18);
}

fn bad_name(result: &Result<(), Refusal>) -> bool {
    matches!(result, Err(Refusal::BadName { .. }))
}

/// Whoever joins, leaves or posts in a call is the asker's own participant, and the group is one
/// kept here, so both are bare as the asker writes them. A call naming this machine's own
/// participant, the human included, would otherwise become that participant on arrival, and a
/// name no participant could have never reaches anything here.
#[test]
fn a_call_acting_as_this_machines_own_or_naming_no_name_is_refused() {
    let mut wire = Wire::new();
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    let post = |author: &str, to: &[&str]| Call::Post {
        author: author.to_string(),
        group: "review".to_string(),
        to: to.iter().map(ToString::to_string).collect(),
        body: "done".to_string(),
        delivery: None,
        no_reply: false,
        answers: Vec::new(),
        recommended: None,
        answering: None,
        cursor: 99,
        head: 0,
        require_exact_members: false,
        operation: None,
        via_pane: None,
        about_pane: None,
    };
    let forged = [
        Call::Join {
            name: "builder@lap".to_string(),
            group: "review".to_string(),
            head: 0,
            was: None,
        },
        // Taking the place of this machine's own member, which only this machine may move.
        Call::Join {
            name: "critic".to_string(),
            group: "review".to_string(),
            head: 0,
            was: Some("builder@lap".to_string()),
        },
        Call::Leave { name: "builder@lap".to_string(), group: "review".to_string(), head: 0 },
        post("@human@lap", &[]),
        post("critic", &["a b"]),
        Call::Join {
            name: "critic".to_string(),
            group: "x'; sh; '".to_string(),
            head: 0,
            was: None,
        },
        Call::Since { group: "review@lap".to_string(), after: 0 },
    ];
    let before = wire.laptop.log("review", 0).unwrap();
    for call in forged {
        assert!(bad_name(&call.check()), "{call:?}");
        let (laptop, sessions) = wire.split(Side::Laptop);
        let answered = laptop.answer(&Side::Laptop.peer(), call.clone(), sessions, 50);
        let refused = matches!(
            answered.reply,
            Reply::Refused { refusal: Refusal::BadName { .. }, caught: None }
        );
        assert!(refused, "{call:?} answered {:?}", answered.reply);
    }
    assert_eq!(wire.laptop.log("review", 0).unwrap(), before, "nothing changed here");
    assert_eq!(post("critic", &["builder@lap", "@human@lap", "scout@third"]).check(), Ok(()));
}

/// A home's entries name its own members bare and everyone else's with their machine, the
/// receiver's own included, and its group bare: a group written `review@<receiver>` would land
/// on a group the receiver keeps. Names no participant could have are refused whole, so none of
/// them reaches a window.
#[test]
fn entries_from_a_home_with_names_no_participant_could_have_are_refused() {
    let entry = |author: &str| Entry {
        seq: 1,
        at_ms: 1,
        what: What::Message {
            author: author.to_string(),
            to: Vec::new(),
            body: "x".to_string(),
            delivery: zeno_msg::PostedDelivery::default(),
            no_reply: false,
            answers: Vec::new(),
            recommended: None,
            answering: None,
            via: None,
            operation: None,
            via_plugin: None,
            via_pane: None,
            raised: None,
            about_pane: None,
            helpers_of: None,
            author_kind: None,
        },
    };
    let caught = |group: &str, author: &str| Caught {
        group: group.to_string(),
        policy: Policy::default(),
        entries: vec![entry(author)],
        more: false,
    };
    assert_eq!(caught("review", "critic").check(), Ok(()));
    assert_eq!(caught("review", "@human@lap").check(), Ok(()), "a human who posted from there");
    assert_eq!(caught("review", "@zeno").check(), Ok(()), "what Zeno says in a group");
    assert!(bad_name(&caught("review", "@zeno@lap").check()), "Zeno is every machine's own");
    assert!(bad_name(&caught("review@lap", "critic").check()));
    assert!(bad_name(&caught("x'; sh; '", "critic").check()));
    assert!(bad_name(&caught("review", "critic\u{1b}[2J").check()));
    let mut ruled = caught("review", "critic");
    ruled.policy.membership = vec!["a b".to_string()];
    assert!(bad_name(&ruled.check()));

    let member = |name: &str| Member {
        name: name.to_string(),
        liveness: Liveness::Alive,
        activity: None,
        groups: Vec::new(),
        wake_socket: None,
        pane: None,
        receives_at_work: None,
        prompt_unreachable: None,
        state_since_ms: None,
        unread: Vec::new(),
    };
    assert_eq!(Reply::Members(vec![member("critic")]).check(), Ok(()));
    assert!(bad_name(&Reply::Members(vec![member("critic\n")]).check()));
    let posted = |name: &str| Reply::Posted {
        seq: 1,
        reached: vec![(name.to_string(), Reach::Woken)],
        caught: caught("review", "critic"),
    };
    assert_eq!(posted("builder@lap").check(), Ok(()));
    assert!(bad_name(&posted("a;b").check()));
    let refused = Reply::Refused {
        refusal: Refusal::AddressedSelf,
        caught: Some(caught("review@lap", "critic")),
    };
    assert!(bad_name(&refused.check()));
}

/// A change whose reply never came may have been made at the home all the same, so the replica
/// says it may be behind until the home's entries next reach it.
#[test]
fn a_replica_whose_call_went_unanswered_may_be_behind_until_it_hears_again() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    assert_eq!(wire.devenv.behind("review"), None);

    wire.devenv.unanswered("review@lap");
    assert_eq!(wire.devenv.behind("review"), Some("lap"));
    wire.post(Side::Laptop, &builder, None, &[], "the home's next entry").unwrap();
    assert_eq!(wire.devenv.behind("review"), None);
}

/// Entries a refetch brings wake the human once, for all of them: each would otherwise raise
/// the window's notice again, one message at a time.
#[test]
fn a_refetch_tells_the_human_once_for_all_it_brings() {
    let mut wire = Wire::new();
    wire.sessions.attended.set(true);
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");

    wire.cut();
    for body in ["one", "two", "three"] {
        let now = wire.tick();
        let (devenv, sessions) = wire.split(Side::Devenv);
        devenv.post(&critic, None, &[], body, sessions, now).unwrap();
    }
    wire.wakes.clear();
    wire.mend();
    let told: Vec<u64> = wire
        .wakes
        .iter()
        .filter(|(side, wake)| *side == Side::Laptop && wake.via == Via::Human)
        .map(|(_, wake)| wake.notice.count)
        .collect();
    assert_eq!(told, [3]);
}

/// A leave from every group is refused whole when a group's policy keeps the caller in one, as
/// on one machine: no group kept elsewhere is left first.
#[test]
fn a_leave_from_every_group_is_refused_before_any_is_left() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let director = session("director");
    laptop.join(&director, Some("director"), None, sessions, now).unwrap();
    laptop
        .group_new(&director, "desk", Some(directed(&["director"])), &[], &[], sessions, now)
        .unwrap();
    let builder_added = ["builder".to_string()];
    laptop.group_members(&director, "desk", &builder_added, &[], &[], sessions, now).unwrap();

    let refused = laptop.route_leave(&builder, None, sessions);
    assert!(
        matches!(&refused, Err(Refusal::NotPermitted { group, action: Action::Leave, .. }) if group == "desk"),
        "{refused:?}"
    );
}

/// The home removes a member on another machine by the name it knows it by, and that machine's
/// replica lets it go as a leave would: no cursor left to refetch for, and a wait kept to the
/// group ended.
#[test]
fn a_member_on_another_machine_can_be_removed_and_is_let_go_there() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let (devenv, sessions) = wire.split(Side::Devenv);
    let waited = devenv.wait(&critic, Some("review@lap"), sessions).unwrap();
    let zeno_msg::Waited::Waiting { ticket, .. } = waited else { panic!("nothing unread") };

    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let removed = laptop
        .group_members(&builder, "review", &[], &["critic@devenv".to_string()], &[], sessions, now)
        .unwrap();
    assert_eq!(removed.removed, ["critic@devenv"]);
    wire.tell(Side::Laptop, &removed.tell);

    let critic_there = wire.devenv.participant("critic").unwrap();
    assert!(!critic_there.cursors.contains_key("review@lap"), "{:?}", critic_there.cursors);
    assert!(wire.devenv.replicas_of("lap").is_empty(), "nothing left to refetch");
    assert_eq!(wire.ended, [(Side::Devenv, ticket)]);
}

/// A member on another machine that the home removes with its dismissal unread can still read
/// it there, once; then its machine lets go of the replica.
#[test]
fn a_member_removed_on_another_machine_reads_its_dismissal_there() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &["critic"], "thanks, you are done").unwrap();

    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let removed = laptop
        .group_members(&builder, "review", &[], &["critic@devenv".to_string()], &[], sessions, now)
        .unwrap();
    wire.tell(Side::Laptop, &removed.tell);
    wire.post(Side::Laptop, &builder, None, &[], "after").unwrap();

    assert!(wire.devenv.woken_for("critic", "review@lap"), "its wake still stands");
    assert_eq!(
        wire.read(Side::Devenv, &critic, Some("review")),
        ["review@lap builder@lap: thanks, you are done"]
    );
    assert!(wire.devenv.replicas_of("lap").is_empty(), "nothing left to refetch");
    let (devenv, sessions) = wire.split(Side::Devenv);
    assert!(matches!(
        devenv.read(&critic, Some("review"), sessions),
        Err(Refusal::NoSuchGroup { .. })
    ));
}

/// Each machine says where its own members have read a shared group and leaves the other's out,
/// since a member's place is kept by its own daemon.
#[test]
fn each_machine_says_where_only_its_own_members_have_read() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &[], "have a look").unwrap();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.read(&critic, Some("review@lap"), sessions).unwrap();

    let head = wire.laptop.latest("review").unwrap();
    let at_home = wire.laptop.places("review");
    assert_eq!(at_home.keys().collect::<Vec<_>>(), ["builder"], "{at_home:?}");
    assert!(at_home["builder"] < head, "{at_home:?}");
    assert_eq!(wire.devenv.places("review@lap"), BTreeMap::from([("critic".to_string(), head)]));
}

/// A replica held empty after a restart, until its refetch, puts no member's place past what it
/// holds: a client is told of an entry before any place that reaches it.
#[test]
fn a_replica_held_empty_after_a_restart_puts_no_place_past_what_it_holds() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.post(Side::Laptop, &builder, None, &[], "have a look").unwrap();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.read(&critic, Some("review@lap"), sessions).unwrap();

    let saved = wire.devenv.store().saved.clone().unwrap();
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    let held = wire.devenv.latest("review@lap").unwrap();
    assert!(wire.devenv.participant("critic").unwrap().cursors["review@lap"] > held);
    assert_eq!(wire.devenv.places("review@lap"), BTreeMap::from([("critic".to_string(), held)]));
}

/// A replica replayed from nothing a page at a time lets a member go only by where the whole log
/// leaves it: one that left and came back, its leave closing one page and its return in the
/// next, keeps its cursor, its wait and the replica.
#[test]
fn a_member_that_left_and_rejoined_across_a_page_boundary_is_kept() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    // Eight bodies nearly fill a page, and the ninth opens the next: a page ends only before a
    // message, so the leave closes the first page and the return falls in the second.
    let body = "x".repeat(zeno_msg::LARGEST_BODY - 1024);
    for _ in 0..8 {
        wire.post(Side::Laptop, &builder, None, &[], &body).unwrap();
    }
    let (devenv, sessions) = wire.split(Side::Devenv);
    let away = devenv.route_leave(&critic, Some("review@lap"), sessions).unwrap();
    for away in away {
        wire.send(Side::Devenv, &away.call).unwrap();
    }
    wire.post(Side::Laptop, &builder, None, &[], &body).unwrap();
    wire.join(Side::Devenv, &critic, Some("critic"), "review@lap");
    let rejoined = wire.laptop.log("review", 0).unwrap().last().unwrap().seq;
    assert_eq!(wire.devenv.participant("critic").unwrap().cursors["review@lap"], rejoined);

    let saved = wire.devenv.store().saved.clone().unwrap();
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    wire.cut();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let waited = devenv.wait(&critic, Some("review@lap"), sessions).unwrap();
    let zeno_msg::Waited::Waiting { ticket, .. } = waited else { panic!("nothing unread") };

    let (mut after, mut pages, mut more, mut ended) = (0, Vec::new(), true, Vec::new());
    while more {
        let page = wire.laptop.since("review", after).unwrap();
        let (devenv, sessions) = wire.split(Side::Devenv);
        let applied = devenv.apply(&Side::Devenv.peer(), page.clone(), sessions, 99).unwrap();
        ended.extend(applied.ended);
        after = page.entries.last().unwrap().seq;
        more = page.more;
        pages.push(page.entries.last().unwrap().what.clone());
    }
    assert_eq!(pages.len(), 2, "{pages:?}");
    assert_eq!(pages[0], What::Left { who: "critic@devenv".to_string() }, "the leave ends a page");
    assert!(ended.is_empty(), "no wait ended: {ended:?}");
    assert_eq!(wire.devenv.participant("critic").unwrap().cursors["review@lap"], rejoined);
    let replica = wire.devenv.log("review@lap", 0).expect("the replica is kept");
    assert_eq!(
        replica.iter().filter(|entry| matches!(entry.what, What::Message { .. })).count(),
        9
    );
    let (devenv, sessions) = wire.split(Side::Devenv);
    let again = devenv.wait(&critic, Some("review@lap"), sessions).unwrap();
    assert!(
        matches!(again, zeno_msg::Waited::Waiting { superseded: Some(old), .. } if old == ticket),
        "the first wait was still kept: {again:?}"
    );
}

/// The devenv once the laptop's daemon has dialed it: the human is homed on the laptop.
fn dialed() -> Wire {
    let mut wire = Wire::new();
    wire.devenv.declare_human_home(Some(&Side::Devenv.peer())).unwrap();
    wire
}

fn human_elsewhere() -> Refusal {
    Refusal::HumanElsewhere { machine: "lap".to_string(), calls_us: "devenv".to_string() }
}

/// What Zeno has to tell the person while their home is out of reach is kept in a group their
/// home has never heard of. It wakes them once the link returns, and not again at the next one.
#[test]
fn a_notice_kept_for_the_person_is_told_once_when_the_link_returns() {
    let mut wire = dialed();
    wire.cut();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    for body in ["nightly failed", "weekly failed"] {
        devenv.tell_alone_as_zeno(HUMAN, &ZenoPost::new(body), sessions, now).unwrap();
    }

    wire.mend();
    let woken: Vec<&Side> = wire.wakes.iter().map(|(side, _)| side).collect();
    assert_eq!(woken, [&Side::Laptop], "{:?}", wire.wakes);
    let told = wire.laptop.log("@human@devenv", 0).unwrap();
    let messages = told.iter().filter(|entry| matches!(entry.what, What::Message { .. }));
    assert_eq!(messages.count(), 2, "{told:?}");

    wire.cut();
    wire.mend();
    assert_eq!(wire.wakes.len(), 1, "{:?}", wire.wakes);
}

#[test]
fn a_group_made_during_an_outage_reaches_its_remote_member_on_relink() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "desk");
    let names = ["critic@devenv".to_string()];
    let found = wire.found(Side::Laptop, &names).unwrap();
    wire.cut();

    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.join(&builder, Some("builder"), None, sessions, now).unwrap();
    laptop.group_new(&builder, "review", None, &[], &[], sessions, now).unwrap();
    laptop.group_members(&builder, "review", &names, &[], &found, sessions, now).unwrap();
    assert!(laptop.kept_for_members_at("unrelated").is_empty());
    assert!(wire.devenv.log("review@lap", 0).is_err());

    wire.mend();
    let group = wire.devenv.groups().into_iter().find(|group| group.name == "review@lap");
    let group = group.expect("the group arrived without a post");
    assert_eq!(group.members, ["builder@lap", "critic"]);

    wire.post(Side::Laptop, &builder, Some("review"), &[], "ready").unwrap();
    assert_eq!(wire.wakes.len(), 1, "{:?}", wire.wakes);
    wire.cut();
    wire.mend();
    assert_eq!(wire.wakes.len(), 1, "{:?}", wire.wakes);
}

/// A person's shell on a daemon the laptop's dialed is the laptop's human. What keeps the
/// human's cursors is refused there, naming the laptop, and no human is made on the devenv. Its
/// daemon carries such a request to the laptop while a link is up (`linked.rs` in
/// zeno-daemon's tests).
#[test]
fn a_person_on_the_far_machine_is_the_laptops_human() {
    let mut wire = dialed();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);

    let refused = devenv.join(&human(), None, Some("review"), sessions, now);
    assert_eq!(refused.unwrap_err(), human_elsewhere());
    let refused = devenv.join(&human(), Some(HUMAN), Some("review"), sessions, now);
    assert_eq!(refused.unwrap_err(), human_elsewhere());
    assert_eq!(devenv.read(&human(), None, sessions).unwrap_err(), human_elsewhere());
    assert_eq!(devenv.wait(&human(), None, sessions).unwrap_err(), human_elsewhere());
    assert_eq!(devenv.leave(&human(), None, sessions, now).unwrap_err(), human_elsewhere());
    let refused = devenv.group_new(&human(), "mine", None, &[], &[], sessions, now);
    assert_eq!(refused.unwrap_err(), human_elsewhere());
    assert!(devenv.participant(HUMAN).is_none(), "the devenv made a human of its own");
}

/// The person's join on the far machine is refused as theirs before anything asks where the
/// group is kept: with the link up, down, or to a group kept on the laptop, it names the laptop
/// rather than the link or a group to make.
#[test]
fn the_persons_join_on_the_far_machine_names_the_laptop_whatever_the_link() {
    let mut wire = dialed();
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    for up in [true, false] {
        if !up {
            wire.cut();
        }
        let (devenv, sessions) = wire.split(Side::Devenv);
        for group in ["council", "review"] {
            for name in [None, Some(HUMAN)] {
                let routed = devenv.route_join(&human(), name, Some(group), sessions);
                assert_eq!(routed.unwrap_err(), human_elsewhere(), "{group}, link up: {up}");
            }
        }
    }
}

/// An agent on the far machine that asks for the human means the laptop's: in a group the
/// human joined, the laptop is told and wakes it; in none, the group of the two is made there,
/// and the laptop is told of it too.
#[test]
fn the_far_machines_human_is_the_laptops() {
    let mut wire = dialed();
    let (critic, scout) = (session("critic"), session("scout"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Devenv, &scout, Some("scout"), "other");

    let posted = wire.post(Side::Devenv, &critic, None, &[HUMAN], "a question").unwrap();
    assert_eq!(woke(&posted), [("@human@lap", Reach::Waiting)]);
    assert_eq!(told_the_human(&wire), [(Side::Laptop, "review@devenv")]);

    let posted = wire.post(Side::Devenv, &scout, None, &[HUMAN], "and mine").unwrap();
    assert_eq!(posted.group, "@human+scout");
    assert_eq!(woke(&posted), [("@human@lap", Reach::Waiting)]);
    assert_eq!(told_the_human(&wire).last(), Some(&(Side::Laptop, "@human+scout@devenv")));
    assert!(wire.devenv.participant(HUMAN).is_none(), "the devenv made a human of its own");
}

/// Zeno's post between an agent on the far machine and the human makes the group of the two
/// there, as the agent's own post to the human would, and is found again by the next one.
#[test]
fn zenos_post_between_an_agent_and_the_laptops_human_makes_their_group() {
    let mut wire = dialed();
    wire.join(Side::Devenv, &session("scout"), Some("scout"), "other");
    let (between, to) = ([HUMAN.to_string(), "scout".to_string()], [HUMAN.to_string()]);
    for (body, posts) in [("a notice", 1), ("another", 2)] {
        let now = wire.tick();
        let (devenv, sessions) = wire.split(Side::Devenv);
        let posted = devenv
            .post_between_as_zeno(&between, &to, &ZenoPost::new(body), sessions, now)
            .unwrap();
        assert_eq!(posted.group, "@human+scout");
        wire.tell(Side::Devenv, &posted.tell);
        assert_eq!(told_the_human(&wire), vec![(Side::Laptop, "@human+scout@devenv"); posts]);
    }
    assert!(wire.devenv.participant(HUMAN).is_none(), "the devenv made a human of its own");
}

/// An agent's post `between` itself and the human makes their group on the far machine. The
/// person's own is refused there and leaves no group: theirs are made on the laptop.
#[test]
fn a_post_between_an_agent_and_the_laptops_human_is_refused_only_as_the_humans() {
    let mut wire = dialed();
    let scout = session("scout");
    wire.join(Side::Devenv, &scout, Some("scout"), "other");
    let between = [HUMAN.to_string(), "scout".to_string()];
    let draft = Draft { between: &between, body: "a question", ..Draft::default() };
    let groups = wire.devenv.groups().len();
    let refused = wire.post_draft(Side::Devenv, &human(), draft);
    assert_eq!(refused.unwrap_err(), human_elsewhere());
    assert_eq!(wire.devenv.groups().len(), groups);

    let to = [HUMAN.to_string()];
    let draft = Draft { between: &between, to: &to, body: "a question", ..Draft::default() };
    let posted = wire.post_draft(Side::Devenv, &scout, draft).unwrap();
    assert_eq!(posted.group, "@human+scout");
    assert_eq!(woke(&posted), [("@human@lap", Reach::Waiting)]);
}

/// The person may post in, and change, a group kept on the far machine from a shell there,
/// as the laptop's human. The laptop learns of the post as its own human's, which wakes the
/// laptop's members and not the human, and a resume there does not wake the one who made it.
#[test]
fn the_person_posts_and_resumes_from_the_far_machine_as_the_laptops_human() {
    let mut wire = dialed();
    let (critic, builder) = (session("critic"), session("builder"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");

    let posted = wire.post(Side::Devenv, &human(), None, &[], "go ahead").unwrap();
    assert_eq!(posted.author, "@human@lap");
    assert_eq!(
        woke(&posted),
        [("critic", Reach::Woken), ("builder@lap", Reach::Woken)],
        "the laptop was told, and reached its own members"
    );
    assert!(told_the_human(&wire).is_empty(), "the human was woken by its own post");
    assert_eq!(wire.read(Side::Laptop, &builder, None), ["review@devenv @human: go ahead"]);

    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let paused = devenv.pause(&critic, "review", sessions, now).unwrap();
    wire.tell(Side::Devenv, &paused.tell);
    wire.read(Side::Devenv, &critic, None);
    wire.post(Side::Devenv, &critic, None, &[], "while paused").unwrap();
    wire.wakes.clear();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let resumed = devenv.resume(&human(), "review", sessions, now).unwrap();
    assert_eq!(resumed.author, "@human@lap");
    wire.tell(Side::Devenv, &resumed.tell);
    assert!(told_the_human(&wire).is_empty(), "the resume woke the one who made it");
}

/// What the person asks of a group kept on the laptop goes to the laptop, where the human's
/// cursors are: the devenv forwards only its own members'.
#[test]
fn the_person_posts_to_a_laptop_group_from_the_laptop() {
    let mut wire = dialed();
    let critic = session("critic");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    let refused = wire.post(Side::Devenv, &human(), Some("review"), &[], "from here");
    assert_eq!(refused.unwrap_err(), human_elsewhere());
    let refused = wire.post(Side::Devenv, &human(), None, &["critic"], "or to you");
    assert_eq!(refused.unwrap_err(), human_elsewhere());
}

/// A daemon a window attends is the human's home, whoever dialed it last: the app runs on its
/// machine too. What was learned survives a restart.
#[test]
fn a_daemon_a_window_attends_keeps_its_own_human() {
    let mut wire = dialed();
    wire.sessions.attended.set(true);
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    assert_eq!(wire.join(Side::Devenv, &human(), None, "review"), "review");

    let saved = wire.devenv.store().saved.clone().expect("the devenv saved its state");
    let mut restored = Messaging::restore(Memory::default(), saved, BTreeMap::new());
    wire.sessions.attended.set(false);
    let refused = restored.read(&human(), None, &wire.sessions);
    assert_eq!(refused.unwrap_err(), human_elsewhere());
}

/// A new ring set at the home can stop ringing the human for what already waits, or start:
/// the laptop's replica says what waits for the human under it, as the laptop's own group
/// set does.
#[test]
fn a_new_ring_set_at_the_home_re_tells_what_waits_for_the_human() {
    let mut wire = Wire::new();
    let critic = session("critic");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.post(Side::Devenv, &critic, None, &[], "one").unwrap();
    wire.post(Side::Devenv, &critic, None, &[], "two").unwrap();
    wire.wakes.clear();

    let agents_only = Policy {
        ring: BTreeMap::from([("*".to_string(), vec!["*".to_string()])]),
        ..Policy::default()
    };
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let set = devenv.group_set(&critic, "review", agents_only, sessions, now).unwrap();
    wire.tell(Side::Devenv, &set.tell);
    let told: Vec<(Side, &str, u64)> = wire
        .wakes
        .iter()
        .filter(|(_, wake)| wake.via == Via::Human)
        .map(|(side, wake)| (*side, wake.notice.group.as_str(), wake.notice.count))
        .collect();
    assert_eq!(told, [(Side::Laptop, "review@devenv", 0)]);
}

/// What the devenv's replica of `review` lacks from the laptop, applied as one batch, as a
/// replica that missed the entries is sent them when it next hears from the home.
fn catch_up(wire: &mut Wire, head: u64) -> zeno_msg::Applied {
    let caught = wire.laptop.since("review", head).unwrap();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.apply(&Side::Devenv.peer(), caught, sessions, now).unwrap()
}

/// The devenv's replica of `review` with `critic` in it, and its head: from here on the laptop's
/// entries are lost on the way, until [`catch_up`].
fn replica_missing_entries() -> (Wire, Caller, u64) {
    let mut wire = Wire::new();
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    let head = wire.laptop.since("review", 0).unwrap().entries.last().unwrap().seq;
    wire.losing = true;
    (wire, session("builder"), head)
}

/// Two posts delivered at once in one batch wake a member its replica woke only for a post that
/// waits for idle: that wake covered neither, however the batch counts them.
#[test]
fn two_posts_delivered_at_once_in_one_batch_wake_a_member_woken_for_one_that_waits() {
    let (mut wire, builder, head) = replica_missing_entries();
    wire.post(Side::Laptop, &builder, None, &[], "when you are done").unwrap();
    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);

    let head = wire.laptop.since("review", 0).unwrap().entries.last().unwrap().seq;
    wire.post_urgently(Side::Laptop, &builder, None, &[], "stop", true).unwrap();
    wire.post_urgently(Side::Laptop, &builder, None, &[], "really, stop", true).unwrap();
    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);
}

/// A batch holding a message and then a pause wakes the message's members at once, as the
/// home woke its own when it was posted. The pause forgets that wake, as it did at the home, so
/// a resume wakes them again for what they still have unread.
#[test]
fn a_message_before_a_pause_in_one_batch_wakes_at_once() {
    let (mut wire, builder, head) = replica_missing_entries();
    wire.post(Side::Laptop, &builder, None, &[], "before the pause").unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.pause(&builder, "review", sessions, now).unwrap();

    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);

    wire.losing = false;
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let resumed = laptop.resume(&builder, "review", sessions, now).unwrap();
    let reached = wire.tell(Side::Laptop, &resumed.tell);
    assert_eq!(reached, [("critic@devenv".to_string(), Reach::Woken)]);
}

/// A message posted while the group was paused is held, though the batch ends resumed, and the
/// resume wakes its members once.
#[test]
fn a_message_while_paused_in_one_batch_is_held_until_the_resume() {
    let (mut wire, builder, head) = replica_missing_entries();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.pause(&builder, "review", sessions, now).unwrap();
    wire.post(Side::Laptop, &builder, None, &[], "while paused").unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.resume(&builder, "review", sessions, now).unwrap();

    let applied = catch_up(&mut wire, head);
    assert_eq!(
        applied.reached,
        [("critic".to_string(), Reach::Paused), ("critic".to_string(), Reach::Woken)]
    );
}

/// A message posted before a new ring set is rung under the one it was posted under, which the
/// replica holds from the batch before.
#[test]
fn a_message_before_a_new_ring_set_in_one_batch_rings_under_the_old() {
    let (mut wire, builder, head) = replica_missing_entries();
    wire.post(Side::Laptop, &builder, None, &[], "to everyone").unwrap();
    let only_builder = Policy {
        ring: BTreeMap::from([("*".to_string(), vec!["builder".to_string()])]),
        ..Policy::default()
    };
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_set(&builder, "review", only_builder, sessions, now).unwrap();

    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);
}

#[test]
fn a_replica_reads_lua_group_defaults_before_a_later_policy_change() {
    for (older, paged) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut wire = Wire::new();
        let builder = session("builder");
        let critic = session("critic");
        let initial = Policy {
            delivery: Delivery::WhenIdle,
            ring: BTreeMap::from([("*".to_string(), vec!["critic@devenv".to_string()])]),
            ..Policy::default()
        };
        wire.laptop.set_group_defaults(
            GroupDefaults::new(
                PolicyFields::default(),
                BTreeMap::from([("Review".to_string(), initial.clone().into())]),
            )
            .unwrap(),
        );
        let local = Policy { ring: BTreeMap::new(), ..Policy::default() };
        wire.devenv
            .set_group_defaults(GroupDefaults::new(local.clone().into(), BTreeMap::new()).unwrap());
        wire.join(Side::Laptop, &builder, Some("builder"), "review");
        wire.join(Side::Devenv, &critic, Some("critic"), "review");
        assert_eq!(wire.devenv.policy("review@lap").unwrap().ring["*"], ["critic"]);

        wire.losing = true;
        let body = if paged {
            "x".repeat(zeno_msg::LARGEST_BODY - 1024)
        } else {
            "before the change".to_string()
        };
        for _ in 0..(if paged { 9 } else { 1 }) {
            wire.post(Side::Laptop, &builder, None, &[], &body).unwrap();
        }
        let now = wire.tick();
        let (laptop, sessions) = wire.split(Side::Laptop);
        laptop.group_set(&builder, "review", local.clone(), sessions, now).unwrap();
        wire.post(Side::Laptop, &builder, None, &[], "after the change").unwrap();

        let mut replica = Messaging::new(Memory::default());
        replica.join(&critic, Some("critic"), None, &wire.sessions, now).unwrap();
        let mut after = 0;
        let mut reached = Vec::new();
        let mut old_page = None;
        loop {
            let caught = wire.laptop.since("review", after).unwrap();
            if after == 0 {
                assert_eq!(caught.more, paged);
                assert_eq!(caught.policy, if paged { &initial } else { &local }.clone());
            }
            let mut reply = Reply::Caught(caught);
            if older {
                reply.for_older_peer();
            }
            let Reply::Caught(caught) = reply else { unreachable!() };
            if older && after == 0 {
                assert!(matches!(
                    caught.entries[0].what,
                    What::Created { initial_policy: None, .. }
                ));
                assert!(
                    caught.entries.iter().any(|entry| matches!(entry.what, What::Joined { .. }))
                );
                assert!(
                    caught.entries.iter().all(|entry| !matches!(entry.what, What::Changed { .. }))
                );
            }
            if caught.more && old_page.is_none() {
                old_page = Some(caught.clone());
            }
            let applied = replica.apply(&Side::Devenv.peer(), caught, &wire.sessions, now).unwrap();
            reached.extend(applied.reached);
            let Some(next) = applied.more else { break };
            assert!(next > after);
            after = next;
        }
        assert!(!reached.is_empty(), "the initial ring set reached the critic");
        assert_eq!(replica.policy("review@lap"), Some(&local));
        if let Some(late) = old_page {
            replica.apply(&Side::Devenv.peer(), late, &wire.sessions, now).unwrap();
            assert_eq!(
                replica.policy("review@lap"),
                Some(&local),
                "a late page rewound the policy"
            );
        }
    }
}

#[test]
fn a_replica_of_a_recreated_group_drops_the_previous_lua_policy() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    let quiet = Policy { ring: BTreeMap::new(), ..Policy::default() };
    wire.laptop.set_group_defaults(GroupDefaults::new(quiet.into(), BTreeMap::new()).unwrap());
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let head = wire.devenv.log("review@lap", 0).unwrap().last().unwrap().seq;
    assert!(wire.devenv.policy("review@lap").unwrap().ring.is_empty());
    wire.losing = true;

    let now = wire.tick();
    let (home, sessions) = wire.split(Side::Laptop);
    home.group_delete(&builder, "review", sessions).unwrap();
    home.set_group_defaults(GroupDefaults::default());
    home.group_new(&builder, "review", None, &[], &[], sessions, now).unwrap();
    let joined = home.answer(
        &Side::Laptop.peer(),
        Call::Join { name: "critic".into(), group: "review".into(), head, was: None },
        sessions,
        now,
    );
    assert!(matches!(joined.reply, Reply::Joined { .. }));
    wire.post(Side::Laptop, &builder, None, &[], "after recreating the group").unwrap();
    let now = wire.tick();
    let (home, sessions) = wire.split(Side::Laptop);
    let later = Policy { ring: BTreeMap::new(), ..Policy::default() };
    home.group_set(&builder, "review", later.clone(), sessions, now).unwrap();

    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);
    assert_eq!(wire.devenv.policy("review@lap"), Some(&later));
}

/// A message between two new ring sets in one batch is rung under the first, the one it was
/// posted under, rather than under the last the batch ends with.
#[test]
fn a_message_between_two_ring_sets_in_one_batch_rings_under_the_one_before_it() {
    let (mut wire, builder, head) = replica_missing_entries();
    let ring = |names: &[&str]| Policy {
        ring: BTreeMap::from([(
            "*".to_string(),
            names.iter().map(ToString::to_string).collect::<Vec<_>>(),
        )]),
        ..Policy::default()
    };
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_set(&builder, "review", ring(&["critic@devenv"]), sessions, now).unwrap();
    wire.post(Side::Laptop, &builder, None, &[], "for the critic").unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_set(&builder, "review", ring(&["builder"]), sessions, now).unwrap();

    let applied = catch_up(&mut wire, head);
    assert_eq!(applied.reached, [("critic".to_string(), Reach::Woken)]);
}

/// A name copied from the other machine's answer means what it meant there: the devenv reads
/// `review@devenv` and `critic@devenv`, as the laptop writes them, as its own `review` and
/// `critic`.
#[test]
fn a_name_written_as_the_other_machine_writes_ours_is_ours() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    assert_eq!(
        wire.join(Side::Laptop, &builder, Some("builder"), "review@devenv"),
        "review@devenv"
    );

    let posted =
        wire.post(Side::Devenv, &critic, Some("review@devenv"), &["builder@lap"], "one").unwrap();
    assert_eq!(posted.group, "review");
    wire.read(Side::Laptop, &builder, None);
    let posted = wire.post(Side::Laptop, &builder, None, &["critic@devenv"], "two").unwrap();
    assert_eq!(woke(&posted), [("critic@devenv", Reach::Woken)]);
    wire.read(Side::Devenv, &critic, None);
    let (devenv, sessions) = wire.split(Side::Devenv);
    let refused =
        devenv.post(&critic, Some("review"), &["critic@devenv".to_string()], "me", sessions, 9);
    assert_eq!(refused.unwrap_err(), Refusal::AddressedSelf);
}

/// A group's policy can name a member on another machine, as its home names it: a director on
/// the devenv of a council kept on the laptop joins it, rings it and is rung by it, and a member
/// added there from the laptop is held to it. The devenv reads the policy in its own names.
#[test]
fn a_policy_names_a_member_on_another_machine() {
    let set = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    let council = Policy {
        ring: BTreeMap::from([
            ("director@devenv".to_string(), set(&["*"])),
            ("*".to_string(), set(&["director@devenv"])),
        ]),
        allow: BTreeMap::from([
            ("director@devenv".to_string(), set(&["*"])),
            ("*".to_string(), set(&["director@devenv", HUMAN])),
        ]),
        membership: set(&["director@devenv", "builder"]),
        may_override: None,
        delivery: Delivery::Now,
        paused: false,
    };
    let mut wire = Wire::new();
    let (builder, director, critic) = (session("builder"), session("director"), session("critic"));
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.join(&builder, Some("builder"), None, sessions, now).unwrap();
    laptop.group_new(&builder, "council", Some(council), &[], &[], sessions, now).unwrap();

    assert_eq!(wire.join(Side::Devenv, &director, Some("director"), "council"), "council@lap");
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&critic, Some("critic"), None, sessions, now).unwrap();
    let route = devenv.route_join(&critic, Some("critic"), Some("council@lap"), sessions);
    let Route::Away(away) = route.unwrap() else { panic!("council is kept on the laptop") };
    assert_eq!(
        wire.send(Side::Devenv, &away.call).unwrap_err(),
        Refusal::NotPermitted {
            name: "critic".to_string(),
            group: "council@lap".to_string(),
            action: Action::Join,
            permitted: vec!["director".to_string(), "builder@lap".to_string()],
        }
    );

    let found = wire.found(Side::Laptop, &["critic".to_string()]).unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let added = laptop
        .group_members(&builder, "council", &["critic".to_string()], &[], &found, sessions, now)
        .unwrap();
    assert_eq!(added.added, ["critic@devenv"]);
    wire.tell(Side::Laptop, &added.tell);

    let posted = wire.post(Side::Laptop, &builder, None, &[], "ready").unwrap();
    assert_eq!(woke(&posted), [("director@devenv", Reach::Woken)]);
    wire.read(Side::Devenv, &director, None);
    let posted = wire.post(Side::Devenv, &director, None, &[], "go").unwrap();
    assert_eq!(woke(&posted), [("builder@lap", Reach::Woken), ("critic", Reach::Woken)]);
    wire.read(Side::Devenv, &critic, None);
    let refused =
        wire.post(Side::Devenv, &critic, Some("council"), &["builder"], "around the director");
    assert_eq!(
        refused.unwrap_err(),
        Refusal::NotAllowed {
            addressee: "builder@lap".to_string(),
            group: "council@lap".to_string(),
            allowed: vec!["director".to_string(), HUMAN.to_string()],
        }
    );
}

/// A request the person makes on the far machine is carried to the laptop with its names as the
/// devenv writes them, which the laptop turns into its own: what the devenv knows means what
/// it means there, and what it does not is taken to be the laptop's.
#[test]
fn a_carried_request_names_what_the_far_machine_meant() {
    let mut wire = dialed();
    wire.pane(Side::Devenv, "p9");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "board");
    wire.join(Side::Devenv, &session("scout"), Some("scout"), "board");
    let (devenv, sessions) = wire.split(Side::Devenv);
    assert_eq!(
        devenv.person_elsewhere(&human(), sessions).map(|home| home.machine),
        Some("lap".to_string())
    );
    assert_eq!(devenv.person_elsewhere(&session("critic"), sessions), None);
    assert_eq!(devenv.home_of("board"), Some("lap".to_string()));
    assert_eq!(devenv.home_of("review"), None);

    let laptop_reads = Side::Laptop.peer();
    let group = |name: &str| laptop_reads.inward(&devenv.carrying_group(name));
    assert_eq!(group("review"), "review@devenv");
    assert_eq!(group("review@devenv"), "review@devenv");
    assert_eq!(group("board"), "board");
    assert_eq!(group("council"), "council");
    let name = |name: &str| laptop_reads.inward(&devenv.carrying_name(name, sessions, "lap"));
    assert_eq!(name("critic"), "critic@devenv");
    assert_eq!(name("p9"), "p9@devenv");
    assert_eq!(name("builder"), "builder");
    assert_eq!(name("stranger"), "stranger");
    assert_eq!(name(HUMAN), HUMAN);
    assert_eq!(name("critic@devenv"), "critic@devenv");
}

/// Deleting a group at its home lets go of its members on the other machine: told to forget
/// it, that machine drops the replica, their places in it, and a wait kept to it.
#[test]
fn a_group_deleted_at_its_home_is_forgotten_on_the_other_machine() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let (devenv, sessions) = wire.split(Side::Devenv);
    let waited = devenv.wait(&critic, Some("review@lap"), sessions).unwrap();
    let zeno_msg::Waited::Waiting { ticket, .. } = waited else { panic!("nothing unread") };

    let (laptop, sessions) = wire.split(Side::Laptop);
    let deleted = laptop.group_delete(&builder, "review", sessions).unwrap();
    assert_eq!(deleted.let_go, ["builder", "critic@devenv"]);
    assert_eq!(deleted.forget, ["devenv"]);
    let retired: Vec<&str> =
        wire.laptop.store().retired.iter().map(|(group, _)| group.as_str()).collect();
    assert_eq!(retired, ["review"]);

    let forgot = wire.devenv.forget_replica(&Side::Devenv.peer(), "review").unwrap();
    assert_eq!(forgot.group, "review@lap");
    assert_eq!(forgot.ended, [ticket]);
    let critic_there = wire.devenv.participant("critic").unwrap();
    assert!(!critic_there.cursors.contains_key("review@lap"), "{:?}", critic_there.cursors);
    assert!(wire.devenv.replicas_of("lap").is_empty(), "nothing left to refetch");
}

/// A machine whose link was down when the group was deleted is not told, and finds out when the
/// link returns: its refetch is refused as no such group, and it forgets the replica then.
#[test]
fn a_replica_that_missed_a_delete_forgets_the_group_when_the_link_returns() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    wire.cut();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_delete(&builder, "review", sessions).unwrap();
    wire.up = true;
    wire.laptop.linked(&Side::Laptop.peer());
    wire.devenv.linked(&Side::Devenv.peer());
    let replicas = wire.devenv.replicas_of("lap");
    assert_eq!(replicas.len(), 1, "{replicas:?}");
    let (group, after) = replicas[0].clone();
    let refused = wire.send(Side::Devenv, &Call::Since { group, after }).unwrap_err();

    assert_eq!(refused.code(), "no_such_group");
    assert!(wire.devenv.replicas_of("lap").is_empty(), "nothing left to refetch");
    assert!(!wire.devenv.participant("critic").unwrap().cursors.contains_key("review@lap"));
}

/// A group deleted and made again under its name while a machine with a member in it was out of
/// reach numbers on from the old one, so that machine's refetch finds the new group's creation
/// after what it held, and lets go of the old group's members and log rather than taking the new
/// entries for more of the old. Its member there is in no group by that name now.
#[test]
fn a_replica_of_a_group_made_again_while_the_link_was_down_takes_the_new_group() {
    let mut wire = Wire::new();
    let (builder, critic, director) = (session("builder"), session("critic"), session("director"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");

    wire.cut();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_delete(&builder, "review", sessions).unwrap();
    laptop.join(&director, Some("director"), Some("review"), sessions, now).unwrap();
    wire.mend();

    let held = wire.devenv.groups().into_iter().find(|group| group.name == "review@lap");
    assert_eq!(held.map(|group| group.members), None, "the critic is in the new group");
    let critic_there = wire.devenv.participant("critic").unwrap();
    assert!(!critic_there.cursors.contains_key("review@lap"), "{:?}", critic_there.cursors);
    assert!(wire.devenv.replicas_of("lap").is_empty(), "nothing left to refetch");
}

/// A replica made afresh of a group made again under a deleted group's name takes its log, which
/// begins with its creation numbered on from the old group's, rather than asking forever for the
/// #1 it never had.
#[test]
fn a_replica_made_afresh_takes_a_log_that_begins_past_one() {
    let mut wire = Wire::new();
    let (builder, critic) = (session("builder"), session("critic"));
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.group_delete(&builder, "review", sessions).unwrap();
    wire.devenv.forget_replica(&Side::Devenv.peer(), "review").unwrap();

    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Devenv, &critic, Some("critic"), "review");
    let log = wire.devenv.log("review@lap", 0).unwrap();
    let seqs: Vec<u64> = log.iter().map(|entry| entry.seq).collect();
    assert_eq!(seqs, [4, 5, 6], "{log:?}");
    let held = wire.devenv.groups().into_iter().find(|group| group.name == "review@lap");
    assert_eq!(held.map(|group| group.members), Some(vec!["builder@lap".into(), "critic".into()]));
}

/// Zeno tells a helper's parent on another machine that the helper needs it, as that machine
/// answered for the parent's pane: the two get a group kept on the helper's machine, the parent's
/// machine rings it, and the helper's report to it is found there afterwards (MIP-7, section 4;
/// Fencil: helper-notices-to-parent-and-escalation).
#[test]
fn a_parent_on_another_machine_is_told_of_its_helper_there() {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1lap");
    wire.pane(Side::Devenv, "p2dev");
    let found = wire.found(Side::Devenv, &["p1lap".to_string()]).unwrap();
    let parent = found.first().map(|found| found.there.clone()).expect("the laptop has the pane");
    assert_eq!(parent, "p1lap@lap");

    let posted = wire.zeno_tells(Side::Devenv, &parent, "p2dev", None);
    assert_eq!(posted.group, "p1lap+p2dev");
    assert_eq!(woke(&posted), [("p1lap@lap", Reach::Woken)]);
    let rung: Vec<_> = wire.wakes.iter().filter(|(side, _)| *side == Side::Laptop).collect();
    assert_eq!(rung.len(), 1);
    assert_eq!(rung[0].1.via, Via::Pane("p1lap".to_string()));

    assert_eq!(wire.devenv.last_post_by("p2dev"), None, "nothing posted yet");
    wire.read(Side::Devenv, &in_pane("p2dev"), None);
    let report = wire.post(Side::Devenv, &in_pane("p2dev"), None, &["p1lap"], "my report");
    assert_eq!(report.unwrap().group, "p1lap+p2dev");
    assert!(wire.devenv.last_post_by("p2dev").is_some(), "its report is found");
}

/// A helper's machine tells its parent in the group the two already share, kept on the parent's
/// machine, by having that machine post it there: a group kept on the helper's machine for the
/// same two would be a second one for the pair, and every later post between them would have to
/// say which with `--group`.
#[test]
fn a_parent_on_another_machine_is_told_in_the_group_the_two_already_share() {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1lap");
    wire.pane(Side::Devenv, "p2dev");
    let brief = wire.post(Side::Laptop, &in_pane("p1lap"), None, &["p2dev"], "a brief").unwrap();
    assert_eq!(brief.group, "p1lap+p2dev");
    wire.read(Side::Devenv, &in_pane("p2dev"), None);

    let (devenv, sessions) = wire.split(Side::Devenv);
    let away = devenv
        .route_tell_as_zeno(
            "p1lap@lap",
            "p2dev",
            None,
            &ZenoPost::new("p2dev is blocked"),
            sessions,
        )
        .unwrap()
        .expect("the pair's group is kept on the laptop");
    assert_eq!(away.machine, "lap");
    let Settled::Posted(posted) = wire.send(Side::Devenv, &away.call).unwrap() else {
        panic!("Zeno's notice settles as posted")
    };
    assert_eq!(posted.group, "p1lap+p2dev@lap");
    assert_eq!(members_on(&wire, Side::Devenv, "p1lap+p2dev@lap").len(), 2);
    assert_eq!(wire.devenv.groups().len(), 1, "a second group for the pair");

    let told = wire.read(Side::Laptop, &in_pane("p1lap"), None);
    assert_eq!(told, ["p1lap+p2dev @zeno: p2dev is blocked"]);
    let answer = wire.post(Side::Laptop, &in_pane("p1lap"), None, &["p2dev"], "on it").unwrap();
    assert_eq!(answer.group, "p1lap+p2dev", "the pair's one group, found without --group");
}

/// With no group the two share, nothing is routed away: the notice makes one here, as before.
#[test]
fn a_parent_sharing_no_group_with_its_helper_is_told_in_one_made_here() {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1lap");
    wire.pane(Side::Devenv, "p2dev");
    let (devenv, sessions) = wire.split(Side::Devenv);
    let away =
        devenv.route_tell_as_zeno("p1lap@lap", "p2dev", None, &ZenoPost::new("blocked"), sessions);
    assert_eq!(away.unwrap(), None);
}

/// A far machine tells the person what Zeno has to say as it tells any member on another
/// machine: the person's home, the laptop, wakes the human (MIP-7, section 6; Fencil:
/// helpers-close-with-maker).
#[test]
fn the_person_is_told_from_a_machine_where_it_is_not_homed() {
    let mut wire = dialed();
    let posted = wire.zeno_tells(Side::Devenv, HUMAN, "p9dev", Some("integrator"));
    assert_eq!(posted.group, "@human+integrator");
    assert_eq!(woke(&posted), [("@human@lap", Reach::Waiting)]);
    assert_eq!(told_the_human(&wire), [(Side::Laptop, "@human+integrator@devenv")]);
    assert!(wire.devenv.participant(HUMAN).is_none(), "the devenv made a human of its own");
}

/// The members of `group` as `side` holds it, sorted.
fn members_on(wire: &Wire, side: Side, group: &str) -> Vec<String> {
    let service = match side {
        Side::Laptop => &wire.laptop,
        Side::Devenv => &wire.devenv,
    };
    let summary = service.groups().into_iter().find(|summary| summary.name == group);
    summary.unwrap_or_else(|| panic!("{side:?} holds {group}")).members
}

#[test]
fn an_implicit_post_to_the_human_stays_out_of_a_larger_linked_group() {
    let mut wire = Wire::new();
    let builder = session("builder");
    let reviewer = session("reviewer");
    wire.join(Side::Laptop, &human(), None, "review");
    wire.join(Side::Laptop, &reviewer, Some("reviewer"), "review");
    wire.join(Side::Devenv, &builder, Some("builder"), "review");

    let direct = wire.post(Side::Devenv, &builder, None, &[HUMAN], "direct").unwrap();
    assert_eq!(direct.group, "@human+builder");
    assert_eq!(members_on(&wire, Side::Devenv, &direct.group), ["@human@lap", "builder"],);
    assert!(
        wire.laptop
            .entries("review")
            .unwrap()
            .iter()
            .all(|entry| !matches!(&entry.what, What::Message { body, .. } if body == "direct"))
    );

    let explicit = wire.post(Side::Devenv, &builder, Some("review"), &[HUMAN], "shared").unwrap();
    assert_eq!(explicit.group, "review@lap");
}

#[test]
fn an_implicit_post_to_several_names_uses_the_exact_group() {
    let mut wire = Wire::new();
    let builder = session("builder");
    for name in ["builder", "one", "two", "other"] {
        wire.join(Side::Laptop, &session(name), Some(name), "review");
    }
    let post = wire.post(Side::Laptop, &builder, None, &["two", "one", "two"], "handoff").unwrap();
    assert_eq!(post.group, "builder+one+two");
    assert_eq!(members_on(&wire, Side::Laptop, &post.group), ["builder", "one", "two"]);
    let again = wire.post(Side::Laptop, &builder, None, &["one", "two"], "update").unwrap();
    assert_eq!(again.group, post.group);
}

#[test]
fn an_implicit_post_refuses_a_linked_group_that_grew_since_replication() {
    let mut wire = Wire::new();
    let builder = session("builder");
    let reviewer = session("reviewer");
    wire.join(Side::Laptop, &reviewer, Some("reviewer"), "pair");
    wire.join(Side::Devenv, &builder, Some("builder"), "pair");
    wire.losing = true;
    wire.join(Side::Laptop, &session("other"), Some("other"), "pair");
    assert_eq!(members_on(&wire, Side::Devenv, "pair@lap"), ["builder", "reviewer@lap"]);

    let result = wire.post(Side::Devenv, &builder, None, &["reviewer"], "direct");
    assert_eq!(result, Err(Refusal::GroupMembersChanged { group: "pair@lap".to_string() }),);
    assert!(
        wire.laptop
            .entries("pair")
            .unwrap()
            .iter()
            .all(|entry| !matches!(&entry.what, What::Message { body, .. } if body == "direct"))
    );
}

fn laptop_pane_in_a_devenv_group(policy: Option<Policy>) -> (Wire, Caller) {
    let mut wire = dialed();
    wire.pane(Side::Laptop, "p1");
    let director = session("director");
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&director, Some("director"), None, sessions, now).unwrap();
    devenv.group_new(&director, "review", policy, &[], &[], sessions, now).unwrap();
    let pane = ["p1".to_string()];
    let found = wire.found(Side::Devenv, &pane).unwrap();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let added = devenv.group_members(&director, "review", &pane, &[], &found, sessions, now);
    wire.tell(Side::Devenv, &added.unwrap().tell);
    let agent = in_pane("p1");
    wire.read(Side::Laptop, &agent, Some("review@devenv"));
    wire.post(Side::Devenv, &director, Some("review"), &["p1@lap"], "still for the agent").unwrap();
    (wire, agent)
}

#[test]
fn a_human_join_to_a_remote_group_keeps_the_agent_and_its_unread_messages() {
    let (mut wire, agent) = laptop_pane_in_a_devenv_group(None);
    let joined = wire.try_join(Side::Laptop, &agent, Some(HUMAN), "review@devenv").unwrap();
    assert_eq!(joined.name, HUMAN);
    assert_eq!(members_on(&wire, Side::Devenv, "review"), ["@human@lap", "director", "p1@lap"]);
    assert_eq!(members_on(&wire, Side::Laptop, "review@devenv"), [HUMAN, "director@devenv", "p1"]);
    wire.post(
        Side::Devenv,
        &session("director"),
        Some("review"),
        &["p1@lap"],
        "after the human joined",
    )
    .unwrap();
    assert_eq!(
        wire.read(Side::Laptop, &agent, Some("review@devenv")),
        [
            "review@devenv director@devenv: still for the agent",
            "review@devenv director@devenv: after the human joined",
        ]
    );
    assert!(wire.read(Side::Laptop, &agent, Some("review@devenv")).is_empty());
}

#[test]
fn a_human_join_from_a_member_pane_obeys_the_remote_groups_policy() {
    let (mut wire, agent) = laptop_pane_in_a_devenv_group(Some(directed(&["director"])));
    let refused = wire.try_join(Side::Laptop, &agent, Some(HUMAN), "review@devenv");
    assert_eq!(
        refused.unwrap_err(),
        Refusal::NotPermitted {
            name: HUMAN.to_string(),
            group: "review@devenv".to_string(),
            action: Action::Join,
            permitted: vec!["director@devenv".to_string()],
        }
    );
    assert_eq!(members_on(&wire, Side::Devenv, "review"), ["director", "p1@lap"]);
    assert_eq!(members_on(&wire, Side::Laptop, "review@devenv"), ["director@devenv", "p1"]);
    assert_eq!(
        wire.read(Side::Laptop, &agent, Some("review@devenv")),
        ["review@devenv director@devenv: still for the agent"]
    );
    assert!(wire.read(Side::Laptop, &agent, Some("review@devenv")).is_empty());
    wire.post(Side::Devenv, &session("director"), Some("review"), &["p1@lap"], "still a member")
        .unwrap();
    assert_eq!(
        wire.read(Side::Laptop, &agent, Some("review@devenv")),
        ["review@devenv director@devenv: still a member"]
    );
}

/// A laptop agent in pane `p1`, added by its pane to `review` and `notes`, both kept on the
/// laptop; `review` has a member on the devenv too. Returns the agent as it calls from its pane.
fn pane_in_two_groups() -> (Wire, Caller) {
    let mut wire = Wire::new();
    wire.pane(Side::Laptop, "p1");
    let builder = session("builder");
    wire.join(Side::Laptop, &builder, Some("builder"), "review");
    wire.join(Side::Laptop, &builder, Some("builder"), "notes");
    wire.join(Side::Devenv, &session("critic"), Some("critic"), "review");
    for group in ["review", "notes"] {
        let now = wire.tick();
        let (laptop, sessions) = wire.split(Side::Laptop);
        let pane = ["p1".to_string()];
        let added = laptop.group_members(&builder, group, &pane, &[], &[], sessions, now).unwrap();
        wire.tell(Side::Laptop, &added.tell);
    }
    (wire, Caller { pane: Some("p1".to_string()), ..session("tracer") })
}

/// A store that fails partway through folding a pane into a name leaves the groups folded so
/// far under the name and the rest under the pane, each with its place, and the other machine
/// hears of what was appended.
#[test]
fn a_join_a_store_error_stops_partway_leaves_the_agent_in_every_group() {
    let (mut wire, tracer) = pane_in_two_groups();
    // `notes` folds first, by name: its two entries go through and `review`'s first does not.
    wire.laptop.store_mut().failing_after = Some(2);
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let refused = laptop.join(&tracer, Some("tracer"), None, sessions, now);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");
    wire.laptop.store_mut().failing_after = None;
    wire.fold(Side::Laptop);

    assert_eq!(members_on(&wire, Side::Laptop, "notes"), ["builder", "tracer"]);
    assert_eq!(members_on(&wire, Side::Laptop, "review"), ["builder", "critic@devenv", "p1"]);
    let pane = wire.laptop.participant("p1").expect("the pane keeps the groups it is still in");
    assert!(pane.cursors.contains_key("review") && !pane.cursors.contains_key("notes"));
    let name = wire.laptop.participant("tracer").unwrap();
    assert!(name.cursors.contains_key("notes") && !name.cursors.contains_key("review"));
}

/// A join refused because the state could not be saved has still appended its fold, and the
/// other machine hears of it.
#[test]
fn a_join_refused_for_its_save_still_tells_other_machines() {
    let (mut wire, tracer) = pane_in_two_groups();
    wire.laptop.store_mut().failing_saves = true;
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let refused = laptop.join(&tracer, Some("tracer"), None, sessions, now);
    assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");
    wire.laptop.store_mut().failing_saves = false;
    wire.fold(Side::Laptop);

    assert_eq!(
        members_on(&wire, Side::Devenv, "review@lap"),
        ["builder@lap", "critic", "tracer@lap"]
    );
}

/// A director on the laptop keeps `review`, open to anyone, and `council`, closed to all but
/// itself, and adds a devenv pane to `review`. The agent in the pane has read there, so it is the
/// pane's participant. Returns the agent as it calls from its pane.
fn devenv_pane_in_a_laptop_group() -> (Wire, Caller) {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p9");
    let director = session("director");
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    laptop.join(&director, Some("director"), None, sessions, now).unwrap();
    laptop.group_new(&director, "review", None, &[], &[], sessions, now).unwrap();
    laptop
        .group_new(&director, "council", Some(directed(&["director"])), &[], &[], sessions, now)
        .unwrap();
    let found = wire.found(Side::Laptop, &["p9".to_string()]).unwrap();
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let pane = ["p9".to_string()];
    let added = laptop.group_members(&director, "review", &pane, &[], &found, sessions, now);
    wire.tell(Side::Laptop, &added.unwrap().tell);
    let agent = Caller { pane: Some("p9".to_string()), ..session("tracer") };
    wire.read(Side::Devenv, &agent, None);
    (wire, agent)
}

/// A join under a name that a group kept on another machine refuses leaves the caller as it was:
/// not renamed, and its pane still holding its place in the groups it is in there.
#[test]
fn a_join_a_group_kept_elsewhere_refuses_leaves_the_caller_as_it_was() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    let refused = wire.try_join(Side::Devenv, &agent, Some("tracer"), "council@lap");
    assert!(matches!(refused, Err(Refusal::NotPermitted { .. })), "{refused:?}");

    assert!(wire.devenv.participant("tracer").is_none(), "the caller was not renamed");
    let pane = wire.devenv.participant("p9").expect("the pane is still its participant");
    assert_eq!(pane.wake_socket, agent.wake_socket);
    assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "p9@devenv"]);
    assert_eq!(members_on(&wire, Side::Devenv, "review@lap"), ["director@lap", "p9"]);
}

/// A join through another machine takes the pane's place there and says so when it took over a
/// name a session that has gone held.
#[test]
fn a_join_through_another_machine_says_when_it_took_over_a_name() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    let gone = session("gone");
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&gone, Some("tracer"), None, sessions, now).unwrap();
    wire.sessions.dead.borrow_mut().insert(gone.wake_socket.unwrap().socket);

    let joined = wire.try_join(Side::Devenv, &agent, Some("tracer"), "review@lap").unwrap();
    assert!(joined.took_over, "{joined:?}");
    assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "tracer@devenv"]);
    assert_eq!(members_on(&wire, Side::Devenv, "review@lap"), ["director@lap", "tracer"]);
}

/// An agent that names itself while the home of a group its pane is in cannot be reached takes
/// the pane's place there once the link returns, and after a restart of its own daemon meanwhile.
#[test]
fn a_rename_while_a_groups_home_is_unreachable_reaches_it_when_the_link_returns() {
    for restarting in [false, true] {
        let (mut wire, agent) = devenv_pane_in_a_laptop_group();
        wire.post(Side::Laptop, &session("director"), Some("review"), &[], "unread").unwrap();
        let place = wire.devenv.participant("p9").unwrap().cursors["review@lap"];
        wire.cut();
        let now = wire.tick();
        let (devenv, sessions) = wire.split(Side::Devenv);
        devenv.join(&agent, Some("tracer"), None, sessions, now).unwrap();
        wire.fold(Side::Devenv);
        assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "p9@devenv"]);
        if restarting {
            let saved = wire.devenv.store().saved.clone().unwrap();
            wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
        }

        wire.mend();
        assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "tracer@devenv"]);
        assert_eq!(members_on(&wire, Side::Devenv, "review@lap"), ["director@lap", "tracer"]);
        let tracer = wire.devenv.participant("tracer").unwrap();
        assert!(tracer.folds_owed.is_empty(), "asked once: {:?}", tracer.folds_owed);
        assert_eq!(tracer.cursors["review@lap"], place, "the pane's place is the name's");
        assert_eq!(wire.read(Side::Devenv, &agent, None), ["review@lap director@lap: unread"]);
    }
}

/// An agent that names itself while a group's home cannot be reached, and then leaves every group
/// before the link returns, leaves the home not listing its pane there either: the fold it owed
/// becomes a leave for the pane, sent when the link returns, and after a restart meanwhile.
#[test]
fn leaving_every_group_while_a_fold_is_owed_takes_the_pane_out_at_the_home() {
    for restarting in [false, true] {
        let (mut wire, agent) = devenv_pane_in_a_laptop_group();
        wire.cut();
        let now = wire.tick();
        let (devenv, sessions) = wire.split(Side::Devenv);
        devenv.join(&agent, Some("tracer"), None, sessions, now).unwrap();
        wire.fold(Side::Devenv);
        let now = wire.tick();
        let (devenv, sessions) = wire.split(Side::Devenv);
        devenv.leave(&agent, None, sessions, now).expect("it leaves every group here");
        assert!(wire.devenv.participant("tracer").is_none());
        if restarting {
            let saved = wire.devenv.store().saved.clone().unwrap();
            wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
        }

        wire.mend();
        assert_eq!(
            members_on(&wire, Side::Laptop, "review"),
            ["director"],
            "restarting: {restarting}"
        );
        assert!(wire.devenv.folds_owed_to("lap").is_empty(), "asked once");
    }
}

/// An owed leave the home took, whose answer was lost, is refused as no longer a member when it
/// is sent again. That settles it, and stays settled across a restart.
#[test]
fn an_owed_leave_the_home_already_took_stays_settled_after_a_restart() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    wire.cut();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&agent, Some("tracer"), None, sessions, now).unwrap();
    wire.fold(Side::Devenv);
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.leave(&agent, None, sessions, now).expect("it leaves every group here");
    wire.up = true;
    wire.laptop.linked(&Side::Laptop.peer());
    wire.devenv.linked(&Side::Devenv.peer());
    let owed = wire.devenv.folds_owed_to("lap");
    let leave = owed.iter().find(|away| matches!(away.call, Call::Leave { .. })).expect("owed");
    let _lost = wire.answer_unheard(Side::Devenv, &leave.call);

    let again = wire.send(Side::Devenv, &leave.call);
    assert!(matches!(again, Err(Refusal::NotAMember { .. })), "{again:?}");
    let saved = wire.devenv.store().saved.clone().unwrap();
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    assert!(wire.devenv.folds_owed_to("lap").is_empty(), "settled, and saved so");
}

/// A restart refetches a replica from nothing, and its log still says the pane joined before the
/// name took its place. The pane means whoever holds it now, so the replay makes no second
/// participant in the pane, and a caller known only by its pane, as Codex is, is the name.
#[test]
fn a_pane_folded_into_a_name_stays_the_name_after_a_restart_refetches_its_groups() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    wire.try_join(Side::Devenv, &agent, Some("tracer"), "review@lap").unwrap();
    assert!(wire.devenv.participant("p9").is_none(), "folded before the restart");

    let saved = wire.devenv.store().saved.clone().unwrap();
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());
    wire.cut();
    wire.mend();
    assert!(wire.devenv.participant("p9").is_none(), "the replay remade the pane's participant");
    wire.post(Side::Laptop, &session("director"), Some("review"), &[], "after the restart")
        .unwrap();
    let (devenv, sessions) = wire.split(Side::Devenv);
    let read = devenv.read(&in_pane("p9"), None, sessions).unwrap();
    assert_eq!(read.name, "tracer");
    assert_eq!(members_on(&wire, Side::Devenv, "review@lap"), ["director@lap", "tracer"]);
}

/// A store written while a replay could remake a folded pane holds the pane twice: the name, and
/// the pane's participant in no group. A caller known only by its pane is the name, and the
/// stale participant goes, rather than the pane being taken from the name.
#[test]
fn a_store_holding_a_folded_pane_twice_answers_as_the_name() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    wire.try_join(Side::Devenv, &agent, Some("tracer"), "review@lap").unwrap();
    let mut saved = wire.devenv.store().saved.clone().unwrap();
    let tracer = saved.participants.iter().find(|known| known.name == "tracer").unwrap().clone();
    let stale = Participant {
        name: "p9".to_string(),
        wake_socket: None,
        cursors: BTreeMap::new(),
        folds_owed: BTreeMap::new(),
        ..tracer
    };
    saved.participants.push(stale);
    wire.devenv = Messaging::restore(Memory::default(), saved, BTreeMap::default());

    let (devenv, sessions) = wire.split(Side::Devenv);
    let read = devenv.read(&in_pane("p9"), None, sessions).unwrap();
    assert_eq!(read.name, "tracer");
    assert!(wire.devenv.participant("p9").is_none(), "the stale participant stays");
    assert_eq!(wire.devenv.participant("tracer").unwrap().pane.as_deref(), Some("p9"));
}

/// A join that takes a pane's place, whose answer is lost after the home took it, still hands the
/// name the pane's place: the caller is renamed before the refetch brings the home's entries,
/// so what it had not read is still unread under the name.
#[test]
fn a_join_taking_a_panes_place_whose_answer_is_lost_keeps_the_place() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    wire.post(Side::Laptop, &session("director"), Some("review"), &[], "unread").unwrap();
    let place = wire.devenv.participant("p9").unwrap().cursors["review@lap"];
    let (devenv, sessions) = wire.split(Side::Devenv);
    let route = devenv.route_join(&agent, Some("tracer"), Some("review@lap"), sessions);
    let Route::Away(away) = route.unwrap() else { panic!("review is kept on the laptop") };
    let reply = wire.answer_unheard(Side::Devenv, &away.call);
    assert!(matches!(reply, Reply::Joined { .. }), "{reply:?}");

    // What a daemon does with a change it sent and heard nothing back about.
    wire.devenv.unanswered("review@lap");
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.unanswered_join(&away.call, &agent, sessions).unwrap();
    let replicas = wire.devenv.replicas_of("lap");
    let head = replicas.iter().find(|(group, _)| group == "review").unwrap().1;
    wire.send(Side::Devenv, &Call::Since { group: "review".to_string(), after: head }).unwrap();
    wire.fold(Side::Devenv);

    assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "tracer@devenv"]);
    assert_eq!(members_on(&wire, Side::Devenv, "review@lap"), ["director@lap", "tracer"]);
    assert!(wire.devenv.participant("p9").is_none(), "the pane is the name now");
    let tracer = wire.devenv.participant("tracer").unwrap();
    assert_eq!(tracer.cursors["review@lap"], place, "the pane's place");
    assert!(tracer.folds_owed.is_empty(), "the home confirmed it: {:?}", tracer.folds_owed);
    assert_eq!(wire.read(Side::Devenv, &agent, None), ["review@lap director@lap: unread"]);
}

/// A home that cannot take an owed fold for a reason that passes, such as its store failing, is
/// asked again the next time the link comes up, rather than the fold being given up.
#[test]
fn an_owed_fold_the_home_cannot_take_yet_is_asked_again() {
    let (mut wire, agent) = devenv_pane_in_a_laptop_group();
    wire.cut();
    let now = wire.tick();
    let (devenv, sessions) = wire.split(Side::Devenv);
    devenv.join(&agent, Some("tracer"), None, sessions, now).unwrap();
    wire.fold(Side::Devenv);

    wire.laptop.store_mut().failing = true;
    wire.up = true;
    wire.laptop.linked(&Side::Laptop.peer());
    wire.devenv.linked(&Side::Devenv.peer());
    for away in wire.devenv.folds_owed_to("lap") {
        let refused = wire.send(Side::Devenv, &away.call);
        assert!(matches!(refused, Err(Refusal::Store { .. })), "{refused:?}");
    }
    assert_eq!(wire.devenv.folds_owed_to("lap").len(), 1, "still owed");

    wire.laptop.store_mut().failing = false;
    wire.cut();
    wire.mend();
    assert_eq!(members_on(&wire, Side::Laptop, "review"), ["director", "tracer@devenv"]);
    assert!(wire.devenv.folds_owed_to("lap").is_empty());
}

#[test]
fn a_linked_machines_renamed_panes_are_named_as_this_machine_writes_them() {
    let panes = vec!["\"reef\" (otter, p2)".to_string(), "p3".to_string()];
    assert_eq!(zeno_msg::renamed_on(panes, "devenv"), ["\"reef\" (otter, p2@devenv)", "p3@devenv"]);
}

/// A replica never sees who raised a banner, only that Zeno asked. The person's answer rings
/// nobody at the group's home, and a member on the other machine is not rung for it either when
/// the entry reaches that machine's copy.
#[test]
fn the_persons_answer_to_a_banner_rings_nobody_on_the_other_machine() {
    let mut wire = Wire::new();
    wire.pane(Side::Devenv, "p2dev");
    wire.join(Side::Laptop, &session("builder"), Some("builder"), "review");
    wire.join(Side::Devenv, &in_pane("p2dev"), None, "review");
    wire.join(Side::Laptop, &human(), None, "review");
    let banner = ZenoPost {
        answers: vec!["Yes".to_string(), "No".to_string()],
        raised: Some(zeno_msg::Raised {
            plugin: "budget".to_string(),
            operation: "over".to_string(),
            ..zeno_msg::Raised::default()
        }),
        ..ZenoPost::new("Go on?")
    };
    let now = wire.tick();
    let (laptop, sessions) = wire.split(Side::Laptop);
    let asked =
        laptop.post_as_zeno("review", vec![HUMAN.to_string()], &banner, sessions, now).unwrap();
    wire.tell(Side::Laptop, &asked.tell);
    wire.wakes.clear();

    let answering = Answering { question: asked.seq, answer: "Yes".to_string() };
    let draft = Draft {
        group: Some("review"),
        body: "Answer: Yes",
        answering: Some(&answering),
        ..Draft::default()
    };
    let answered = wire.post_draft(Side::Laptop, &human(), draft).unwrap();
    assert!(woke(&answered).is_empty(), "{answered:?}");
    assert!(wire.wakes.is_empty(), "{:?}", wire.wakes);
    let copy = wire.service(Side::Devenv).log("review@lap", 0).unwrap();
    assert_eq!(copy.last().map(|entry| entry.seq), Some(answered.seq), "the copy holds the answer");
    let holding = wire.service(Side::Devenv).holding();
    assert!(holding.is_empty(), "{holding:?}");
}
