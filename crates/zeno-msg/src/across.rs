//! Groups that span machines (MIP-4, section 11; Fencil: messaging-across-machines). A group is
//! kept on one daemon, its home, which
//! numbers and stores its log; a daemon with a member of a group kept elsewhere holds a replica
//! of it under `name@machine`, forwards its members' changes to the home, and wakes only its own
//! members. How the calls travel is the host's: this is what each side does with them.
//!
//! Each machine writes its own members bare and another machine's as `name@machine`, in its own
//! name for that machine. So whatever crosses the link is written as the sender writes it, and
//! the receiver turns it into its own names on arrival ([`Peer::inward`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::names::{
    check_addressee, check_group, check_participant, is_human, is_machine, split_machine,
};
use crate::operations::Repeat;
use crate::service::{
    Content, Draft, Group, Operation, ZenoPost, answers_zeno_to_nobody, check_answers, check_body,
    check_recommended, renamed,
};
use crate::{
    Action, AnsweredWait, Answering, Caller, Change, Delivery, Entry, HUMAN, Joined, Left,
    Liveness, Member, Messaging, Policy, Posted, Presence, Reach, Refusal, Removed, Store, Unread,
    Via, Wake, What, ZENO,
};

/// Another machine's daemon, as a link to it knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// What this machine calls it.
    pub name: String,
    /// What it calls this machine.
    pub calls_us: String,
}

/// The machine the human is homed on, as a daemon there that dialed this one introduced it
/// (MIP-4, section 10; Fencil: messaging-human-participant-and-home): the app runs there, and its
/// daemon is the one that dials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanHome {
    /// What this machine calls it.
    pub machine: String,
    /// What it calls this machine, which is how a group kept here is named there.
    pub calls_us: String,
}

impl HumanHome {
    /// The human, as this machine writes a member on that one.
    pub fn human(&self) -> String {
        format!("{HUMAN}@{}", self.machine)
    }

    pub(crate) fn refusal(&self) -> Refusal {
        Refusal::HumanElsewhere { machine: self.machine.clone(), calls_us: self.calls_us.clone() }
    }
}

/// The author, addressees and urgency of `entry`, about to join `log`, when it is a message that
/// may wake somebody.
fn ringing_message(log: &[Entry], entry: &Entry) -> Option<(String, Vec<String>, bool)> {
    match &entry.what {
        What::Message { .. } if answers_zeno_to_nobody(log, entry) => None,
        What::Message { author, to, delivery, .. } => {
            Some((author.clone(), to.clone(), delivery.is_immediate()))
        }
        _ => None,
    }
}

impl Peer {
    /// This machine as the peer knows it, so that its [`Self::inward`] writes names as the peer
    /// does.
    #[must_use]
    pub fn turned_around(&self) -> Peer {
        Peer { name: self.calls_us.clone(), calls_us: self.name.clone() }
    }

    /// A name as the peer wrote it, as this machine writes it: the peer's own members gain its
    /// name, and this machine's lose theirs.
    pub fn inward(&self, name: &str) -> String {
        match split_machine(name) {
            Some((base, machine)) if machine == self.calls_us => base.to_string(),
            Some(_) => name.to_string(),
            None => format!("{name}@{}", self.name),
        }
    }

    /// A name as this machine writes it, as the peer writes it: [`Self::inward`] turned around.
    /// This machine's own participants gain the peer's name for it, the peer's lose theirs, and a
    /// third machine's are left as this machine writes them.
    pub fn outward(&self, name: &str) -> String {
        match split_machine(name) {
            Some((base, machine)) if machine == self.name => base.to_string(),
            Some(_) => name.to_string(),
            None => format!("{name}@{}", self.calls_us),
        }
    }

    /// A member as the machine it is on said it, in this machine's names: its own, and those of
    /// the groups where messages wait on it and of whoever posted them.
    fn member(&self, member: Member) -> Member {
        let unread = member.unread.into_iter().map(|unread| Unread {
            group: self.inward(&unread.group),
            authors: unread.authors.iter().map(|author| self.inward(author)).collect(),
            ..unread
        });
        Member { name: self.inward(&member.name), unread: unread.collect(), ..member }
    }

    fn entry(&self, entry: Entry) -> Entry {
        let what = match entry.what {
            What::Message {
                author,
                to,
                body,
                delivery,
                no_reply,
                answers,
                recommended,
                answering,
                via,
                operation,
                via_plugin,
                via_pane,
                raised,
                about_pane,
                helpers_of,
                author_kind,
            } => What::Message {
                author: self.inward(&author),
                to: to.iter().map(|name| self.inward(name)).collect(),
                body,
                delivery,
                no_reply,
                answers,
                recommended,
                answering,
                via,
                operation,
                via_plugin,
                via_pane: via_pane.map(|name| self.inward(&name).into()),
                raised,
                // Pane IDs stay bare across machines.
                about_pane,
                helpers_of,
                author_kind,
            },
            What::Created { by, initial_policy } => What::Created {
                by: self.inward(&by),
                initial_policy: initial_policy.map(|policy| Box::new(self.policy(*policy))),
            },
            What::Joined { who } => What::Joined { who: self.inward(&who) },
            What::Left { who } => What::Left { who: self.inward(&who) },
            What::Changed { by, change, policy } => What::Changed {
                by: self.inward(&by),
                change,
                policy: policy.map(|policy| Box::new(self.policy(*policy))),
            },
        };
        Entry { what, ..entry }
    }

    /// A policy's names turned like any other, but for `*` and `@human`, which name roles
    /// rather than participants: `@human` is the human wherever it is homed.
    pub fn policy(&self, policy: Policy) -> Policy {
        let name =
            |name: String| if name == "*" || name == HUMAN { name } else { self.inward(&name) };
        let names = |names: Vec<String>| names.into_iter().map(name).collect::<Vec<_>>();
        let table = |table: BTreeMap<String, Vec<String>>| {
            table.into_iter().map(|(author, set)| (name(author), names(set))).collect()
        };
        Policy {
            ring: table(policy.ring),
            allow: table(policy.allow),
            membership: names(policy.membership),
            may_override: policy.may_override.map(names),
            delivery: policy.delivery,
            paused: policy.paused,
        }
    }

    fn refusal(&self, refusal: Refusal) -> Refusal {
        let group = |group: String| self.inward(&group);
        let name = |name: String| self.inward(&name);
        let role =
            |name: String| if name == "*" || name == HUMAN { name } else { self.inward(&name) };
        match refusal {
            Refusal::NoSuchGroup { group: g } => Refusal::NoSuchGroup { group: group(g) },
            Refusal::NotAMember { name: n, group: g, permitted } => Refusal::NotAMember {
                name: name(n),
                group: group(g),
                permitted: permitted.map(|permitted| permitted.into_iter().map(role).collect()),
            },
            Refusal::AddresseeNotInGroup { name: n, group: g } => {
                Refusal::AddresseeNotInGroup { name: name(n), group: group(g) }
            }
            Refusal::GroupMembersChanged { group: g } => {
                Refusal::GroupMembersChanged { group: group(g) }
            }
            Refusal::Unread { group: g, count } => Refusal::Unread { group: group(g), count },
            Refusal::NoSuchQuestion { group: g, question } => {
                Refusal::NoSuchQuestion { group: group(g), question }
            }
            Refusal::NotOffered { group: g, question, answer, answers } => {
                Refusal::NotOffered { group: group(g), question, answer, answers }
            }
            Refusal::NotAskedOf { name: n, group: g, question } => {
                Refusal::NotAskedOf { name: name(n), group: group(g), question }
            }
            Refusal::AlreadyAnswered { group: g, question, by, answer } => {
                Refusal::AlreadyAnswered { group: group(g), question, by: name(by), answer }
            }
            Refusal::NoSuchParticipant { name: n } => Refusal::NoSuchParticipant { name: name(n) },
            Refusal::WhichParticipant { name: n, candidates } => Refusal::WhichParticipant {
                name: n,
                candidates: candidates.into_iter().map(name).collect(),
            },
            Refusal::Shadowed { name: n, candidates } => Refusal::Shadowed {
                name: n,
                candidates: candidates.into_iter().map(name).collect(),
            },
            Refusal::NotAllowed { addressee, group: g, allowed } => Refusal::NotAllowed {
                addressee: name(addressee),
                group: group(g),
                allowed: allowed.into_iter().map(role).collect(),
            },
            Refusal::Policy { group: g, may_override } => Refusal::Policy {
                group: group(g),
                may_override: may_override.into_iter().map(role).collect(),
            },
            Refusal::NotPermitted { name: n, group: g, action, permitted } => {
                Refusal::NotPermitted {
                    name: name(n),
                    group: group(g),
                    action,
                    permitted: permitted.into_iter().map(role).collect(),
                }
            }
            other => other,
        }
    }
}

/// A group's new entries, which the host sends `machine`: those after `after`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tell {
    pub machine: String,
    pub group: String,
    pub after: u64,
    /// The members there the new message is for, which are unreachable if it cannot be sent.
    pub targets: Vec<String>,
}

/// What one machine asks of another. Groups are named as their home names them, and every
/// other name as the asker writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Call {
    /// Whether a group by this name is kept there.
    Find {
        group: String,
    },
    Join {
        name: String,
        group: String,
        head: u64,
        /// The asker's member that `name` takes the place of: the pane an agent was added by,
        /// before it joined under a name of its own. The home lets it in without asking the
        /// policy, as the asker's own join would have been.
        was: Option<String>,
    },
    Leave {
        name: String,
        group: String,
        head: u64,
    },
    /// A post, with how far its author had read, which the home's guard compares against.
    Post {
        author: String,
        group: String,
        to: Vec<String>,
        body: String,
        /// When it reaches its recipients, against the group's own delivery.
        #[serde(default)]
        delivery: Option<Delivery>,
        no_reply: bool,
        answers: Vec<String>,
        recommended: Option<String>,
        answering: Option<Answering>,
        cursor: u64,
        head: u64,
        #[serde(default)]
        require_exact_members: bool,
        /// The program that made the post, and its id for it, which the home remembers.
        operation: Option<Box<Operation>>,
        /// The participant whose pane a post by the human came through, as the asker writes it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via_pane: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about_pane: Option<String>,
    },
    Since {
        group: String,
        after: u64,
    },
    /// The asked machine's own members of the group, and what each is doing.
    Who {
        group: String,
        #[serde(default)]
        replica: bool,
    },
    /// The participant a name means there: see [`Messaging::whom`].
    Whom {
        name: String,
    },
    /// Zeno's notice in a group kept there, from a machine that found one of its own members
    /// holding the group up: posted as [`ZENO`] to `to`, held to no policy and no guard, as the
    /// home's own notices are. Its body is written in the home's names already.
    Zeno {
        group: String,
        to: Vec<String>,
        #[serde(flatten)]
        post: ZenoPost,
        head: u64,
        #[serde(default)]
        replay_only: bool,
    },
}

impl Call {
    /// The call that asks a post's home whether it has the post, and never makes it: the post
    /// with no body, which a home that has it answers as a repeat and any other refuses. None for
    /// a call that is no post, or one under no operation.
    pub fn lookup(&self) -> Option<Call> {
        let mut lookup = self.clone();
        match &mut lookup {
            Call::Post { body, operation: Some(_), .. } => body.clear(),
            _ => return None,
        }
        Some(lookup)
    }

    /// Refuses a call whose names are not ones an honest asker sends, before any is turned into
    /// this machine's: the group is one kept here, so bare, and whoever joins, leaves or posts is
    /// the asker's own participant, so bare too. `builder@<us>` there would become this
    /// machine's `builder` on arrival.
    pub fn check(&self) -> Result<(), Refusal> {
        if let Call::Whom { name } = self {
            return check_participant(name);
        }
        check_group(self.group())?;
        match self {
            Call::Join { name, was, .. } => {
                check_participant(name)?;
                was.as_deref().map_or(Ok(()), check_participant)
            }
            Call::Leave { name, .. } => check_participant(name),
            Call::Post { author, to, via_pane, .. } => {
                check_participant(author)?;
                via_pane.as_deref().map_or(Ok(()), check_participant)?;
                to.iter().try_for_each(|name| check_addressee(name))
            }
            Call::Zeno { to, .. } => to.iter().try_for_each(|name| check_addressee(name)),
            Call::Find { .. } | Call::Since { .. } | Call::Who { .. } | Call::Whom { .. } => Ok(()),
        }
    }

    /// The participants the call names, as the asker writes them, for it to say what the panes
    /// among them are called ([`Messaging::callsigns_of`]).
    pub fn names(&self) -> BTreeSet<&str> {
        let names: Vec<&String> = match self {
            Call::Join { name, was, .. } => std::iter::once(name).chain(was).collect(),
            Call::Leave { name, .. } => vec![name],
            Call::Post { author, to, via_pane, .. } => {
                std::iter::once(author).chain(to).chain(via_pane).collect()
            }
            Call::Zeno { to, .. } => to.iter().collect(),
            Call::Find { .. } | Call::Since { .. } | Call::Who { .. } | Call::Whom { .. } => {
                Vec::new()
            }
        };
        names.into_iter().map(String::as_str).collect()
    }

    /// The group the call is about, as its home names it; nothing for [`Call::Whom`].
    pub fn group(&self) -> &str {
        match self {
            Call::Find { group }
            | Call::Join { group, .. }
            | Call::Leave { group, .. }
            | Call::Post { group, .. }
            | Call::Zeno { group, .. }
            | Call::Since { group, .. }
            | Call::Who { group, .. } => group,
            Call::Whom { .. } => "",
        }
    }
}

/// A call for the host to send to the machine a group is kept on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Away {
    pub machine: String,
    pub call: Call,
}

/// Where a request is to be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Here,
    /// Boxed, since a post it carries is many times the size of the other variants.
    Away(Box<Away>),
    /// No group by this name is here, and linked machines may keep one: the host asks each
    /// with [`Call::Find`], and joins `group@machine` if one does, or creates it here if none.
    Ask {
        group: String,
    },
}

/// A group's entries after some point, with the policy they are read under, as the machine
/// keeping the group writes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caught {
    pub group: String,
    pub policy: Policy,
    pub entries: Vec<Entry>,
    /// The home holds entries after these, left for the next page: see [`CAUGHT_BYTES`].
    #[serde(default)]
    pub more: bool,
}

/// How many bytes of message bodies one [`Caught`] carries before it leaves the rest for the
/// next page. Half of what a link carries in a frame, since a body may be a megabyte and the
/// entries around the bodies take room too; one entry always goes, whatever its size.
pub const CAUGHT_BYTES: usize = 8 << 20;

impl Caught {
    /// A pre-1.20 replica starts with the policy the batch reports. Give it a first page with
    /// the creation policy if it needs one before it can read the rest.
    pub fn take_initial_page(&mut self) -> Option<Caught> {
        let first = self.entries.first_mut()?;
        let recreated = first.seq > 1;
        let What::Created { initial_policy, .. } = &mut first.what else { return None };
        let initial = initial_policy.take()?;
        let policy_set_before_post = self
            .entries
            .iter()
            .find_map(|entry| match &entry.what {
                What::Changed { change: Change::SetPolicy, policy: Some(_), .. } => Some(true),
                What::Message { .. } => Some(false),
                _ => None,
            })
            .unwrap_or(false);
        if (!recreated && self.policy == *initial) || policy_set_before_post {
            return None;
        }
        let end = self
            .entries
            .iter()
            .position(|entry| {
                matches!(entry.what, What::Changed { .. })
                    || (recreated && matches!(entry.what, What::Message { .. }))
            })
            .unwrap_or(self.entries.len());
        if end == self.entries.len() {
            self.policy = *initial;
            return None;
        }
        let remaining = self.entries.split_off(end);
        let entries = std::mem::replace(&mut self.entries, remaining);
        Some(Caught { group: self.group.clone(), policy: *initial, entries, more: true })
    }

    /// Every participant its entries name, as the home writes them.
    pub fn names(&self) -> BTreeSet<&str> {
        let mut names = BTreeSet::new();
        for entry in &self.entries {
            match &entry.what {
                What::Message { author, to, via_pane, .. } => {
                    names.insert(author.as_str());
                    names.extend(to.iter().map(String::as_str));
                    names.extend(via_pane.as_deref());
                }
                What::Created { by, .. } | What::Changed { by, .. } => {
                    names.insert(by.as_str());
                }
                What::Joined { who } | What::Left { who } => {
                    names.insert(who.as_str());
                }
            }
        }
        names
    }

    /// Refuses entries whose names are not ones an honest home sends: its group bare, since a
    /// group written `review@<us>` would land on one kept here, and every name one a participant
    /// could have, this machine's own included - the human posts from a shell there too. Zeno
    /// itself writes too, a group it made and what it says there, so it may write an entry.
    pub fn check(&self) -> Result<(), Refusal> {
        let writer = |name: &str| if name == ZENO { Ok(()) } else { check_addressee(name) };
        check_group(&self.group)?;
        self.policy.check()?;
        for entry in &self.entries {
            match &entry.what {
                What::Message { author, to, via_pane, .. } => {
                    writer(author)?;
                    to.iter().try_for_each(|name| check_addressee(name))?;
                    via_pane.as_deref().map_or(Ok(()), check_addressee)?;
                }
                What::Created { by, initial_policy } => {
                    writer(by)?;
                    if let Some(policy) = initial_policy {
                        policy.check()?;
                    }
                }
                What::Changed { by, .. } => writer(by)?,
                What::Joined { who } | What::Left { who } => check_addressee(who)?,
            }
        }
        Ok(())
    }
}

/// The answer to a [`Call`]. Each that changed a group carries the entries after the asker's
/// head, so a replica that fell behind catches up in the same reply, a refusal included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Found(bool),
    Joined {
        seq: u64,
        caught: Caught,
    },
    Left {
        caught: Caught,
    },
    Posted {
        seq: u64,
        reached: Vec<(String, Reach)>,
        caught: Caught,
    },
    /// A post a program asked for again under an operation id: it was posted before, as `seq` in
    /// `group`, as the home names it, and nothing was done this time. Carries no catch-up,
    /// since the group may be gone since.
    Repeated {
        group: String,
        seq: u64,
    },
    Caught(Caught),
    Members(Vec<Member>),
    /// The participant a [`Call::Whom`] asked about, if there is one.
    Named(Option<String>),
    Refused {
        refusal: Refusal,
        caught: Option<Caught>,
    },
}

impl Reply {
    pub fn for_older_peer(&mut self) {
        let (Reply::Joined { caught, .. }
        | Reply::Left { caught }
        | Reply::Caught(caught)
        | Reply::Posted { caught, .. }
        | Reply::Refused { caught: Some(caught), .. }) = self
        else {
            return;
        };
        if let Some(initial) = caught.take_initial_page() {
            *caught = initial;
        }
    }

    /// Every participant the reply names, as the machine answering writes them.
    pub fn names(&self) -> BTreeSet<&str> {
        match self {
            Reply::Found(_) | Reply::Repeated { .. } => BTreeSet::new(),
            Reply::Joined { caught, .. } | Reply::Left { caught } | Reply::Caught(caught) => {
                caught.names()
            }
            Reply::Posted { reached, caught, .. } => {
                let mut names = caught.names();
                names.extend(reached.iter().map(|(name, _)| name.as_str()));
                names
            }
            Reply::Members(members) => members
                .iter()
                .flat_map(|member| {
                    let authors = member.unread.iter().flat_map(|unread| &unread.authors);
                    std::iter::once(&member.name).chain(authors).map(String::as_str)
                })
                .collect(),
            Reply::Named(name) => name.iter().map(String::as_str).collect(),
            Reply::Refused { caught, .. } => caught.as_ref().map(Caught::names).unwrap_or_default(),
        }
    }

    /// Refuses a reply whose names are not ones an honest home sends, as [`Caught::check`] does.
    pub fn check(&self) -> Result<(), Refusal> {
        match self {
            Reply::Found(_) => Ok(()),
            Reply::Repeated { group, .. } => check_group(group),
            Reply::Joined { caught, .. } | Reply::Left { caught } | Reply::Caught(caught) => {
                caught.check()
            }
            Reply::Posted { reached, caught, .. } => {
                reached.iter().try_for_each(|(name, _)| check_addressee(name))?;
                caught.check()
            }
            Reply::Members(members) => {
                members.iter().try_for_each(|member| check_addressee(&member.name))
            }
            Reply::Named(name) => name.as_deref().map_or(Ok(()), check_participant),
            Reply::Refused { caught, .. } => caught.as_ref().map_or(Ok(()), Caught::check),
        }
    }
}

/// A call answered, and what the answering host still has to do: wake its own members, end the
/// waits the call answered, and send the new entries on to other machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub reply: Reply,
    pub wakes: Vec<Wake>,
    pub answered: Vec<AnsweredWait>,
    pub tell: Vec<Tell>,
    pub unsaved: Option<String>,
}

/// What a replica's new entries did on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub reached: Vec<(String, Reach)>,
    pub wakes: Vec<Wake>,
    pub answered: Vec<AnsweredWait>,
    /// Waits kept to the group by members here its home removed, which the host ends as a
    /// leave does.
    pub ended: Vec<u64>,
    pub unsaved: Option<String>,
    /// The replica's head, when its home said it holds more: where to fetch the next page from.
    pub more: Option<u64>,
}

/// Whom a replica's last batch of new entries reached, and which entries those were.
///
/// A link coming up refetches every replica, and a refetch that runs late takes a post before its
/// home sends it on: the home's send then finds every entry held already and would answer that it
/// reached nobody. Remembered so that answer says whom the entries reached when they were taken.
#[derive(Debug, Clone)]
pub(crate) struct Lately {
    from: u64,
    to: u64,
    reached: Vec<(String, Reach)>,
}

/// Whom the entries of a batch held already reached when they were taken, as far as the replica's
/// last batch says.
fn reached_before(lately: Option<&Lately>, head: u64, entries: &[Entry]) -> Vec<(String, Reach)> {
    let taken = entries.iter().map(|entry| entry.seq).filter(|seq| *seq <= head);
    match lately {
        Some(lately) if taken.into_iter().any(|seq| (lately.from..=lately.to).contains(&seq)) => {
            lately.reached.clone()
        }
        _ => Vec::new(),
    }
}

/// What a name a request used means on another machine, which the host asked with
/// [`Call::Whom`] because it meant nobody here. Kept beside the name asked, since the answer may
/// share nothing with it: a pane's name means whoever holds the pane there, under its own name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The name as the request gave it.
    pub name: String,
    /// Whom it means there, as this machine writes it: `src@devenv`.
    pub there: String,
}

/// What folding a pane into a name did that other machines must hear of, which the host sends
/// once the join that folded it is answered: new entries in groups kept here, and the joins
/// that put the name in the pane's place in groups kept elsewhere. A join refused after it
/// appended leaves its own entries here too, since they are in the log all the same.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folded {
    pub tell: Vec<Tell>,
    pub away: Vec<Away>,
}

/// A request answered by another machine, as it ends on this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Found(bool),
    Joined(Joined),
    Left(Left),
    /// Who was reached, on both machines. The wakes on this one are in [`Settle::applied`].
    Posted(Posted),
    Members(Vec<Member>),
    /// Who a name means there, as this machine writes it.
    Named(Option<String>),
    Caught,
    /// The entries left a gap after this head, which the host fills with [`Call::Since`].
    Gap(u64),
}

/// How a request another machine answered ends here, and what the entries its answer carried
/// did on this machine, which the host delivers whatever the outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settle {
    pub result: Result<Settled, Refusal>,
    pub applied: Applied,
}

/// Where a group named in a join is.
enum Place {
    Here,
    Elsewhere { key: String, machine: String },
    Nowhere,
}

impl<S: Store> Messaging<S> {
    /// A link to `peer` is up.
    pub fn linked(&mut self, peer: &Peer) {
        self.linked.insert(peer.name.clone());
        self.met.insert(peer.name.clone());
        self.called.insert(peer.calls_us.clone());
    }

    /// `name` as this machine writes it, when it is written as another machine writes one of
    /// this machine's own - `review@devenv` on the devenv is `review` - so a name copied from
    /// another machine's answer means here what it meant there.
    pub(crate) fn own<'a>(&self, name: &'a str) -> &'a str {
        let ours = |machine: &str| {
            self.called.contains(machine)
                || self.human_home.as_ref().is_some_and(|home| home.calls_us == machine)
        };
        match split_machine(name) {
            Some((base, machine)) if ours(machine) => base,
            _ => name,
        }
    }

    /// Refuses making a group here by a name nothing here holds while a machine this one has
    /// linked to cannot be asked whether it keeps one; `group new` makes one here regardless.
    pub fn unchecked(&self, group: &str) -> Result<(), Refusal> {
        let machines: Vec<String> = self.met.difference(&self.linked).cloned().collect();
        if machines.is_empty() {
            return Ok(());
        }
        Err(Refusal::Unchecked { group: group.to_string(), machines })
    }

    /// The link to `machine` is down: changes to its groups are refused until it is back.
    pub fn unlinked(&mut self, machine: &str) {
        self.linked.remove(machine);
    }

    /// A call that changes `group`, a replica, went unanswered: it may have been made at the home
    /// all the same, so the replica may lack the entry until the home is next heard from.
    pub fn unanswered(&mut self, group: &str) {
        self.unanswered.insert(group.to_string());
    }

    /// The machine a replica may be behind: there is no link to it now, or a change sent there
    /// went unanswered.
    pub fn behind(&self, group: &str) -> Option<&str> {
        let key = self.locate(group).ok()?;
        let home = self.groups.get(&key)?.home.as_deref()?;
        (!self.linked.contains(home) || self.unanswered.contains(&key)).then_some(home)
    }

    /// Groups kept on `machine` that this one replicates, with each replica's head: what to
    /// refetch when a link to it comes up. A cursor alone counts, with a head of nothing, since
    /// replicas are not kept and a restart leaves only the cursors (MIP-4, section 12; Fencil:
    /// messaging-log-persistence-and-privacy).
    pub fn replicas_of(&self, machine: &str) -> Vec<(String, u64)> {
        let mut found: BTreeMap<String, u64> = BTreeMap::new();
        let keys = self.participants.values().flat_map(|participant| participant.cursors.keys());
        for key in keys {
            if let Some((base, at)) = split_machine(key)
                && at == machine
            {
                found.entry(base.to_string()).or_insert(0);
            }
        }
        for (key, group) in &self.groups {
            if group.home.as_deref() == Some(machine)
                && let Some((base, _)) = split_machine(key)
            {
                found.insert(base.to_string(), group.head());
            }
        }
        found.into_iter().collect()
    }

    /// A group made during an outage is missing from [`Self::replicas_of`] on `machine`.
    /// Sending its last entry prompts that daemon to fetch the missing history.
    pub fn kept_for_members_at(&self, machine: &str) -> Vec<Tell> {
        self.groups
            .iter()
            .filter(|(_, group)| {
                group.home.is_none()
                    && group
                        .members
                        .iter()
                        .any(|member| split_machine(member).is_some_and(|(_, at)| at == machine))
            })
            .map(|(key, group)| Tell {
                machine: machine.to_string(),
                group: key.clone(),
                after: group.head().saturating_sub(1),
                targets: Vec::new(),
            })
            .collect()
    }

    // ------------------------------------------------------------------------------------------
    // On the asker's machine

    /// Where `join` is answered. A group kept elsewhere is joined through its home, which
    /// decides: a caller joining it under a name is checked here for what would refuse the name,
    /// and renamed only once the home has taken it ([`Self::settle_as`]), since this machine's
    /// copy of the group's policy may be behind.
    pub fn route_join(
        &mut self,
        caller: &Caller,
        name: Option<&str>,
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Route, Refusal> {
        // The human's cursors are kept at its home whatever the group, so a person's shell
        // where that is elsewhere hears so before anything asks where the group is.
        let joining =
            name.map(str::to_string).or_else(|| self.lookup(&self.addressed(caller, presence)));
        if joining.as_deref() == Some(HUMAN) {
            self.human_here(presence)?;
        }
        let Some(group) = group else { return Ok(Route::Here) };
        let (key, machine) = match self.place(group)? {
            Place::Here => return Ok(Route::Here),
            Place::Nowhere if self.linked.is_empty() => {
                self.unchecked(group)?;
                return Ok(Route::Here);
            }
            Place::Nowhere => return Ok(Route::Ask { group: group.to_string() }),
            Place::Elsewhere { key, machine } => (key, machine),
        };
        self.reachable(&key, &machine)?;
        let (name, was) = match name {
            Some(name) => {
                self.may_be_named(caller, name, presence)?;
                (name.to_string(), self.pane_to_fold(caller, name, &key, presence))
            }
            None => (self.identify(caller, presence)?, None),
        };
        self.save()?;
        let call = Call::Join { name, group: base(&key), head: self.head_of(&key), was };
        Ok(Route::Away(Box::new(Away { machine, call })))
    }

    /// The pane whose place in the replica `key` a join as `name` takes: the caller's pane, when
    /// it is a member there under its own name, or the one `name` was folded in from and the
    /// home has not yet been told of.
    fn pane_to_fold(
        &self,
        caller: &Caller,
        name: &str,
        key: &str,
        presence: &dyn Presence,
    ) -> Option<String> {
        if name == HUMAN {
            return None;
        }
        let member = |pane: &String| {
            *pane != name && self.groups.get(key).is_some_and(|group| group.members.contains(pane))
        };
        let pane = self.made_by_address(&self.addressed(caller, presence), presence);
        let owed = || self.participants.get(name)?.folds_owed.get(key).cloned();
        pane.filter(member).or_else(owed)
    }

    /// A pane owed a leave owes nothing once the home has taken it, or refused it because it no
    /// longer lists the pane in the group or keeps the group.
    fn leave_answered(&mut self, call: &Call, key: &str, reply: &Reply, applied: &mut Applied) {
        let Call::Leave { name, .. } = call else { return };
        let settled = match reply {
            Reply::Left { .. } => true,
            Reply::Refused { refusal, .. } => {
                matches!(refusal, Refusal::NoSuchGroup { .. } | Refusal::NotAMember { .. })
            }
            _ => false,
        };
        if settled && self.leaves_owed.remove(&(key.to_string(), name.clone())) {
            // Saved now, since a refusal saves nothing else and a restart would send it again.
            if let Err(Refusal::Store { error }) = self.save() {
                applied.unsaved = applied.unsaved.take().or(Some(error));
            }
        }
    }

    /// The joins this machine owes `machine` for panes folded into names while it could not be
    /// asked: each puts the name in its pane's place in a group kept there. Then the leaves it
    /// owes for panes whose name has left every group since, which take the pane out.
    pub fn folds_owed_to(&self, machine: &str) -> Vec<Away> {
        let mut owed = Vec::new();
        for participant in self.participants.values() {
            for (key, pane) in &participant.folds_owed {
                let Some((group, at)) = split_machine(key) else { continue };
                if at != machine {
                    continue;
                }
                let call = Call::Join {
                    name: participant.name.clone(),
                    group: group.to_string(),
                    head: self.head_of(key),
                    was: Some(pane.clone()),
                };
                owed.push(Away { machine: machine.to_string(), call });
            }
        }
        for (key, pane) in &self.leaves_owed {
            let Some((group, at)) = split_machine(key) else { continue };
            if at == machine {
                let call = Call::Leave {
                    name: pane.clone(),
                    group: group.to_string(),
                    head: self.head_of(key),
                };
                owed.push(Away { machine: machine.to_string(), call });
            }
        }
        owed
    }

    /// What a join the home took does here before its entries are applied: renames the caller
    /// that asked for it, if one did, and starts the name's place in the group at the join, so
    /// nothing from before it counts as unread. Applying the entries first would let go of a
    /// folded pane's place and make the name a participant afresh. Says whether the name was
    /// taken over from a session that had gone.
    fn taken_join(
        &mut self,
        peer: &Peer,
        call: &Call,
        key: &str,
        seq: u64,
        caller: Option<&Caller>,
        presence: &dyn Presence,
    ) -> Result<bool, Refusal> {
        let Call::Join { name, .. } = call else { return Err(mismatched(call)) };
        let renamed = caller.map(|caller| self.become_named(caller, name, presence));
        // Folding the pane queued a join to this home for this group; this was it.
        self.folded
            .away
            .retain(|away| !(away.machine == peer.name && away.call.group() == call.group()));
        let took_over = renamed.transpose()?.unwrap_or(false);
        if let Some(participant) = self.participants.get_mut(name) {
            participant.folds_owed.remove(key);
            participant.cursors.entry(key.to_string()).or_insert(seq);
            participant.woken.remove(key);
            participant.rewoken.remove(key);
        }
        Ok(took_over)
    }

    /// Where `post` is answered. A post to a group kept elsewhere is checked here against the
    /// replica, then forwarded with its author's cursor, which the home's guard compares with
    /// the log as it appends (MIP-4, section 4; Fencil: messaging-shared-log-and-stale-guard).
    ///
    /// A `--to` name that means nobody here is refused as [`Refusal::NoSuchParticipant`]; the
    /// host asks linked machines with [`Call::Whom`] and routes again with what they said in
    /// `found`, as [`Draft::found`] holds it.
    pub fn route_post(
        &mut self,
        caller: &Caller,
        draft: &Draft<'_>,
        presence: &dyn Presence,
    ) -> Result<Route, Refusal> {
        // A program's retry goes where it went the first time, whatever the groups here say
        // now: a group made since could otherwise take, and post, what was posted elsewhere.
        if let Some(operation) = draft.operation {
            match self.operations.repeat(operation, caller.at_ms)? {
                Some(Repeat::Posted { .. }) => return Ok(Route::Here),
                Some(Repeat::Sent(away)) => return Ok(Route::Away(away)),
                None => {}
            }
        }
        check_body(draft.body)?;
        check_answers(draft.answers)?;
        check_recommended(draft.answers, draft.recommended)?;
        let author = self.acting(caller, presence)?;
        let group = match draft.group {
            Some(group) => Some(self.locate(group)?),
            None if draft.between.is_empty() => None,
            None => match self.conversation_shared(draft.between, presence) {
                Some(group) => Some(group),
                None => return Ok(Route::Here),
            },
        };
        let addressees =
            self.addressees(&author, draft.to, draft.found, group.as_deref(), presence)?;
        let require_exact_members = group.is_none() && !addressees.is_empty();
        let key = match group {
            Some(key) => key,
            None => match self.shared_group(&author, &addressees)? {
                Some(key) => key,
                None => return Ok(Route::Here),
            },
        };
        let Some(machine) = self.groups[&key].home.clone() else { return Ok(Route::Here) };
        // The human's posts elsewhere go from its home, where its cursors are: this machine
        // forwards only its own members'.
        if let Some(home) = self.human_elsewhere(presence)
            && author == home.human()
        {
            return Err(home.refusal());
        }
        self.reachable(&key, &machine)?;
        self.check_members(&key, &author, &addressees)?;
        let unread = if is_human(&author) { 0 } else { self.unread_from_others(&author, &key) };
        if unread > 0 {
            return Err(Refusal::Unread { group: key, count: unread });
        }
        let via_pane = match draft.via_pane {
            Some(via) => Some(via.to_string()),
            None => self.via_pane(caller, &author, presence),
        };
        let call = Call::Post {
            cursor: self.cursor(&author, &key),
            head: self.head_of(&key),
            require_exact_members,
            group: base(&key),
            author,
            to: addressees,
            body: draft.body.to_string(),
            delivery: draft.delivery,
            no_reply: draft.no_reply,
            answers: draft.answers.to_vec(),
            recommended: draft.recommended.map(str::to_string),
            answering: draft.answering.cloned(),
            operation: draft.operation.cloned().map(Box::new),
            via_pane,
            about_pane: draft.about_pane.map(str::to_string),
        };
        let away = Away { machine, call };
        let first = draft
            .operation
            .is_some_and(|operation| self.operations.sending(operation, &away, caller.at_ms));
        // Kept before it is sent, so a retry after a restart goes where this did, whatever
        // groups are here by then. Through a power loss too: lost, the record would let a retry
        // post again where the home already has it.
        if !first {
            self.save()?;
        } else if let Err(refusal) = self.save_durably() {
            // Not sent, so not remembered: a retry routes afresh rather than going on a record
            // nothing kept.
            if let Some(operation) = draft.operation {
                self.operations.unsend(&operation.client, &operation.id);
            }
            return Err(refusal);
        }
        Ok(Route::Away(Box::new(away)))
    }

    /// The call that has the home of `key` post Zeno's notice `body` to `to`, members as this
    /// machine writes them: a stall in a replica, judged here, where its member's pane is.
    /// Nothing for a group kept here, which [`Messaging::post_as_zeno`] posts to. Its body is to
    /// be written in the home's names.
    pub fn route_zeno(
        &self,
        key: &str,
        to: &[String],
        post: &ZenoPost,
    ) -> Result<Option<Away>, Refusal> {
        post.check()?;
        let group = self.group(key)?;
        let Some(machine) = group.home.clone() else { return Ok(None) };
        if let Some(outside) = to.iter().find(|name| !group.members.contains(*name)) {
            let (name, group) = (outside.clone(), key.to_string());
            return Err(Refusal::AddresseeNotInGroup { name, group });
        }
        self.reachable(key, &machine)?;
        let call = Call::Zeno {
            group: base(key),
            to: to.to_vec(),
            post: post.clone(),
            head: self.head_of(key),
            replay_only: false,
        };
        Ok(Some(Away { machine, call }))
    }

    /// What `leave` must ask of other machines before it is answered here: each group kept
    /// elsewhere that it leaves.
    pub fn route_leave(
        &mut self,
        caller: &Caller,
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Vec<Away>, Refusal> {
        let caller = &self.addressed(caller, presence);
        if let Some(home) = self.human_elsewhere(presence)
            && self.lookup(caller).as_deref() == Some(HUMAN)
        {
            return Err(home.refusal());
        }
        let Some(name) = self.lookup(caller).filter(|name| self.participants.contains_key(name))
        else {
            return Ok(Vec::new());
        };
        let keys: Vec<String> = match group {
            Some(group) => vec![self.locate(group)?],
            None => self.memberships(&name),
        };
        // A leave from every group is refused whole (MIP-4, section 8; Fencil:
        // messaging-group-policy-as-data), so each group's policy
        // is asked before any group elsewhere is left. A replica holds its home's policy.
        if group.is_none() {
            for key in &keys {
                self.permitted(key, &name, Action::Leave)?;
            }
        }
        let mut away = Vec::new();
        for key in keys {
            let Some(machine) = self.groups[&key].home.clone() else { continue };
            self.reachable(&key, &machine)?;
            if !self.groups[&key].members.contains(&name) {
                return Err(self.not_a_member(&name, &key));
            }
            let call =
                Call::Leave { name: name.clone(), group: base(&key), head: self.head_of(&key) };
            away.push(Away { machine, call });
        }
        Ok(away)
    }

    /// Whom to ask about `group`'s members on other machines: its home, for a replica, and for
    /// a group kept here each machine with a member in it. A machine with no link now is not
    /// asked, and its members stay [`Liveness::Unreachable`].
    pub fn route_who(&self, group: Option<&str>) -> Result<Vec<Away>, Refusal> {
        let Some(group) = group else { return Ok(Vec::new()) };
        let key = self.locate(group)?;
        let kept = &self.groups[&key];
        let machines: BTreeSet<String> = match &kept.home {
            Some(home) => BTreeSet::from([home.clone()]),
            None => kept
                .members
                .iter()
                .filter_map(|member| split_machine(member).map(|(_, machine)| machine.to_string()))
                .collect(),
        };
        let call = Call::Who { group: base(&key), replica: kept.home.is_none() };
        Ok(machines
            .into_iter()
            .filter(|machine| self.linked.contains(machine))
            .map(|machine| Away { machine, call: call.clone() })
            .collect())
    }

    /// Ends a request another machine answered: catches the replica up with what the answer
    /// carried, reaches this machine's members for it, and turns the answer into this machine's
    /// names.
    pub fn settle(
        &mut self,
        peer: &Peer,
        call: &Call,
        reply: Reply,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Settle {
        let mut applied = Applied::default();
        let result = self.settled(peer, call, reply, None, presence, now_ms, &mut applied);
        Settle { result, applied }
    }

    /// The caller's own join, routed by [`Self::route_join`], went unanswered. One that takes the
    /// place of the caller's pane is a join the home takes whatever its policy says, so it has
    /// been taken, or never arrived and is still owed: the caller becomes the name now, before
    /// the refetch that follows brings the home's entries, so the pane's place in the group
    /// goes to the name rather than being let go. The home is asked again for this group, as
    /// for any fold. Any other join may have been refused there, so it renames nothing, and
    /// joining again settles it.
    pub fn unanswered_join(
        &mut self,
        call: &Call,
        caller: &Caller,
        presence: &dyn Presence,
    ) -> Result<(), Refusal> {
        let Call::Join { name, was: Some(_), .. } = call else { return Ok(()) };
        self.become_named(caller, name, presence)?;
        self.save()
    }

    /// [`Self::settle`] for the caller's own join routed by [`Self::route_join`]: once the home
    /// has taken the join, the caller becomes the name it joined as, here, before the answer's
    /// entries are applied, so a pane folded into the name keeps its place in the group.
    pub fn settle_as(
        &mut self,
        peer: &Peer,
        call: &Call,
        reply: Reply,
        caller: &Caller,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Settle {
        let mut applied = Applied::default();
        let result = self.settled(peer, call, reply, Some(caller), presence, now_ms, &mut applied);
        Settle { result, applied }
    }

    #[allow(clippy::too_many_arguments)]
    #[expect(clippy::too_many_lines, reason = "one arm per reply, each short")]
    fn settled(
        &mut self,
        peer: &Peer,
        call: &Call,
        reply: Reply,
        caller: Option<&Caller>,
        presence: &dyn Presence,
        now_ms: u64,
        applied: &mut Applied,
    ) -> Result<Settled, Refusal> {
        let key = peer.inward(call.group());
        self.leave_answered(call, &key, &reply, applied);
        // A gap here is left for the next refetch: these answers follow the asker's own head.
        let mut apply = |service: &mut Self, caught| {
            service.apply_into(peer, caught, presence, now_ms, applied).unwrap_or_default()
        };
        match reply {
            Reply::Found(found) => Ok(Settled::Found(found)),
            Reply::Named(name) => Ok(Settled::Named(name.map(|name| peer.inward(&name)))),
            Reply::Members(members) => Ok(Settled::Members(
                members.into_iter().map(|member| peer.member(member)).collect(),
            )),
            Reply::Caught(caught) => match self.apply_into(peer, caught, presence, now_ms, applied)
            {
                Ok(_) => Ok(Settled::Caught),
                Err(head) => Ok(Settled::Gap(head)),
            },
            Reply::Refused { refusal, caught } => {
                if let Some(caught) = caught {
                    apply(self, caught);
                }
                // The home no longer keeps a group this machine holds a replica of: it was
                // deleted while the link was down, or this machine missed being told. No pane's
                // place in it is owed any more. Any other refusal of a fold may pass, a store
                // failing there among them, so the home is asked again on the next link up.
                if matches!(refusal, Refusal::NoSuchGroup { .. }) {
                    if let Call::Join { name, was: Some(_), .. } = call
                        && let Some(participant) = self.participants.get_mut(name)
                    {
                        participant.folds_owed.remove(&key);
                    }
                    if let Some(forgot) = self.forget_replica(peer, call.group()) {
                        applied.ended.extend(forgot.ended);
                        applied.wakes.extend(forgot.wakes);
                        applied.unsaved = applied.unsaved.take().or(forgot.unsaved);
                    }
                }
                Err(peer.refusal(refusal))
            }
            Reply::Joined { seq, caught } => {
                let Call::Join { name, .. } = call else { return Err(mismatched(call)) };
                // Before the entries are applied: see `taken_join`.
                let took_over = match self.taken_join(peer, call, &key, seq, caller, presence) {
                    Ok(took_over) => took_over,
                    Err(refusal) => {
                        apply(self, caught);
                        return Err(refusal);
                    }
                };
                apply(self, caught);
                self.save()?;
                Ok(Settled::Joined(Joined {
                    name: name.clone(),
                    group: Some(key),
                    created: false,
                    took_over,
                    groups: self.memberships(name),
                    tell: Vec::new(),
                }))
            }
            Reply::Left { caught } => {
                let Call::Leave { name, .. } = call else { return Err(mismatched(call)) };
                apply(self, caught);
                // Left by its own choice, so nothing is kept for it to read.
                if let Some(participant) = self.participants.get_mut(name) {
                    participant.cursors.remove(&key);
                    participant.woken.remove(&key);
                    participant.rewoken.remove(&key);
                    participant.removed.remove(&key);
                }
                self.drop_unheld_replica(&key);
                let kept_to_it = self
                    .waiters
                    .get(name)
                    .is_some_and(|waiter| waiter.group.as_deref() == Some(key.as_str()));
                let ended = kept_to_it.then(|| self.waiters.remove(name)).flatten();
                self.save()?;
                Ok(Settled::Left(Left {
                    name: name.clone(),
                    groups: vec![key],
                    stopped: false,
                    ended: ended.map(|waiter| waiter.ticket),
                    tell: Vec::new(),
                }))
            }
            Reply::Posted { seq, reached, caught } => {
                let author = match call {
                    Call::Post { author, .. } => author.clone(),
                    Call::Zeno { .. } => ZENO.to_string(),
                    _ => return Err(mismatched(call)),
                };
                let mut all: Vec<(String, Reach)> =
                    reached.into_iter().map(|(name, reach)| (peer.inward(&name), reach)).collect();
                all.extend(apply(self, caught));
                Ok(Settled::Posted(Posted {
                    author,
                    group: key,
                    seq,
                    reached: all,
                    wakes: Vec::new(),
                    answered: Vec::new(),
                    tell: Vec::new(),
                    unsaved: None,
                    already: false,
                }))
            }
            Reply::Repeated { group, seq } => repeated(peer, call, &group, seq),
        }
    }

    /// [`Self::apply`], adding what it did to `applied`, and returning whom it reached.
    fn apply_into(
        &mut self,
        peer: &Peer,
        caught: Caught,
        presence: &dyn Presence,
        now_ms: u64,
        applied: &mut Applied,
    ) -> Result<Vec<(String, Reach)>, u64> {
        let done = self.apply(peer, caught, presence, now_ms)?;
        applied.reached.extend(done.reached.iter().cloned());
        applied.wakes.extend(done.wakes);
        applied.answered.extend(done.answered);
        applied.ended.extend(done.ended);
        applied.unsaved = applied.unsaved.take().or(done.unsaved);
        applied.more = applied.more.or(done.more);
        Ok(done.reached)
    }

    /// Takes a group's entries from its home into the replica, and reaches this machine's own
    /// members for each new message, as a post here would, under the policy the home sent.
    /// A pause or a resume there does here what it does to the home's own members. Entries it
    /// holds already are skipped, so the same entries may arrive twice; entries that would
    /// leave a gap are not taken, and the head they would follow is returned so the host can
    /// fetch what is missing.
    pub fn apply(
        &mut self,
        peer: &Peer,
        caught: Caught,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Applied, u64> {
        let key = peer.inward(&caught.group);
        let more = caught.more;
        let ring_before = self.groups.get(&key).map(|group| group.policy.ring.clone());
        let group = self.groups.entry(key.clone()).or_insert_with(|| Group::replica(&peer.name));
        let head = group.head();
        let earlier = reached_before(self.lately_reached.get(&key), head, &caught.entries);
        if caught.entries.last().is_some_and(|entry| entry.seq < head) {
            return Ok(Applied {
                reached: earlier,
                more: more.then_some(head),
                ..Applied::default()
            });
        }
        let fresh: Vec<Entry> =
            caught.entries.into_iter().filter(|entry| entry.seq > head).collect();
        if fresh.first().is_some_and(|first| !follows(head, first)) {
            return Err(head);
        }
        // The replica starts from its previous policy, or the batch's policy if it has none.
        // A recorded creation or change can set the policy for the following messages exactly.
        let policy = peer.policy(caught.policy);
        let mut ringing = if head > 0 { group.policy.clone() } else { policy.clone() };
        let mut paused = paused_before(&fresh, policy.paused);
        group.policy = policy;
        let mut posted = Posted {
            author: String::new(),
            group: key.clone(),
            seq: head,
            reached: earlier,
            wakes: Vec::new(),
            answered: Vec::new(),
            tell: Vec::new(),
            unsaved: None,
            already: false,
        };
        let carried = posted.reached.len();
        let mut resumed = None;
        // Reached once the batch is in, and only those still members then: a replica refetched
        // from nothing replays its whole log, and a member who left since was woken for it
        // already, before it left. Each is woken under the policy of its last message posted
        // while the group was not paused, and held if every one came while it was.
        let mut targets: Vec<Target> = Vec::new();
        let mut human_left = false;
        let mut forgotten = false;
        for entry in fresh {
            let entry = peer.entry(entry);
            let group = self.groups.get_mut(&key).expect("made above");
            match &entry.what {
                // The group this replica held was deleted and another made under its name while
                // this machine was out of reach: what it held was the old group's.
                What::Created { initial_policy, .. } => {
                    group.log.clear();
                    group.members.clear();
                    ringing.clone_from(initial_policy.as_deref().unwrap_or(&group.policy));
                    if let Some(initial_policy) = initial_policy {
                        paused = initial_policy.paused;
                    }
                }
                What::Joined { who } => {
                    group.members.insert(who.clone());
                    self.cursor_from_join(who, &key, entry.seq, presence);
                }
                What::Left { who } => {
                    group.members.remove(who);
                    human_left |= who == HUMAN;
                }
                What::Changed { change: Change::Paused, .. } => {
                    paused = true;
                    resumed = None;
                    forgotten = true;
                    self.forget_wakes(&key);
                }
                What::Changed { by, change: Change::Resumed, .. } => {
                    paused = false;
                    resumed = Some(by.clone());
                }
                What::Changed { change: Change::SetPolicy, policy, .. } => {
                    ringing = policy.as_deref().unwrap_or(&group.policy).clone();
                    if let Some(policy) = policy {
                        paused = policy.paused;
                    }
                }
                _ => {}
            }
            let group = self.groups.get_mut(&key).expect("made above");
            let message = ringing_message(&group.log, &entry);
            group.log.push(entry);
            let Some((author, to, urgent)) = message else { continue };
            let live = (!paused).then(|| Policy { paused: false, ..ringing.clone() });
            for target in self.targets(&key, &ringing, &author, to) {
                Target::add(&mut targets, target, live.as_ref(), urgent);
            }
        }
        self.reach_batch(&key, targets, forgotten, &mut posted, presence, now_ms);
        self.remember_reached(&key, head, &posted.reached[carried..]);
        if let Some(by) = resumed
            && !self.groups[&key].policy.paused
        {
            self.wake_resumed(&key, &by, &mut posted, presence, now_ms);
        }
        self.tell_the_human_if_changed(&key, human_left, ring_before.as_ref(), &mut posted);
        keep_last_human_wake(&mut posted.wakes);
        Ok(self.finish_page(&key, posted, more))
    }

    fn finish_page(&mut self, key: &str, posted: Posted, more: bool) -> Applied {
        self.unanswered.remove(key);
        let more = more.then(|| self.groups[key].head());
        // Only once the batch reaches the home's head: until then a member may yet rejoin in a
        // later page, and one joining now may not have reached its Joined entry.
        let ended = if more.is_none() { self.let_go_of(key) } else { Vec::new() };
        let unsaved = match self.save() {
            Err(Refusal::Store { error }) => Some(error),
            _ => None,
        };
        Applied {
            reached: posted.reached,
            wakes: posted.wakes,
            answered: posted.answered,
            ended,
            unsaved,
            more,
        }
    }

    /// What the windows show for the human may be stale after a batch: nothing waits once it
    /// has left, and a new ring set there may ring it for what is already unread, or no longer.
    fn tell_the_human_if_changed(
        &self,
        key: &str,
        human_left: bool,
        ring_before: Option<&BTreeMap<String, Vec<String>>>,
        posted: &mut Posted,
    ) {
        let human_here = self.groups[key].members.contains(HUMAN);
        let rings_otherwise = ring_before.is_some_and(|ring| *ring != self.groups[key].policy.ring);
        if (human_left && !human_here) || (rings_otherwise && human_here) {
            let notice = self.human_notice(key);
            posted.wakes.push(Wake { name: HUMAN.to_string(), via: Via::Human, notice });
        }
    }

    /// Remembers whom the entries a batch added after `head` reached, if it added any.
    fn remember_reached(&mut self, key: &str, head: u64, reached: &[(String, Reach)]) {
        let to = self.groups[key].head();
        if to > head {
            let lately = Lately { from: head + 1, to, reached: reached.to_vec() };
            self.lately_reached.insert(key.to_string(), lately);
        }
    }

    /// Reaches this machine's members a replica's new messages are for, each under the policy
    /// its message was posted under, or as held by a pause if every one of them came while the
    /// group was paused (see [`Self::apply`]). `forgotten` says the batch paused the group.
    fn reach_batch(
        &mut self,
        key: &str,
        targets: Vec<Target>,
        forgotten: bool,
        posted: &mut Posted,
        presence: &dyn Presence,
        now_ms: u64,
    ) {
        for Target { name, under, at_once } in targets {
            let member = self.groups[key].members.contains(&name);
            if !member || !self.participants.contains_key(&name) {
                continue;
            }
            let reach = match under {
                Some(policy) => {
                    self.reach_under(&name, key, &policy, at_once, posted, presence, now_ms)
                }
                None if name == HUMAN => self.reach(&name, key, posted, presence, now_ms),
                None => Reach::Paused,
            };
            posted.reached.push((name, reach));
        }
        // Woken for a message from before a pause the batch also holds, as the home woke its own
        // members when it was posted; the pause then forgot that, as it did at the home.
        if forgotten && self.groups[key].policy.paused {
            self.forget_wakes(key);
        }
    }

    // ------------------------------------------------------------------------------------------
    // The person, carried to the human's home

    /// Where the human is homed, when the caller is this machine's person and that is elsewhere:
    /// a request the service refuses them as `human_elsewhere`, or as `kept_elsewhere` for a
    /// group kept there, is carried there and done as the human (MIP-4, section 10; Fencil:
    /// messaging-human-participant-and-home).
    pub fn person_elsewhere(&self, caller: &Caller, presence: &dyn Presence) -> Option<HumanHome> {
        let home = self.human_elsewhere(presence)?;
        self.is_person(caller, presence).then(|| home.clone())
    }

    /// Whether the caller is this machine's person: a shell with no agent identity, or one
    /// acting as the human.
    pub fn is_person(&self, caller: &Caller, presence: &dyn Presence) -> bool {
        if caller.elsewhere.is_some() {
            return false;
        }
        let addressed = self.addressed(caller, presence);
        let named = addressed.as_name.clone().or_else(|| self.lookup(&addressed));
        named.as_deref() == Some(HUMAN)
    }

    /// Whether a post by the caller would read as the person's own: it is by them, and there is
    /// no agent to mark it with ([`Self::via_pane`]).
    pub fn is_the_persons(&self, caller: &Caller, presence: &dyn Presence) -> bool {
        self.is_person(caller, presence) && self.via_pane(caller, HUMAN, presence).is_none()
    }

    /// The local participant's name, for a group change carried as that participant.
    pub fn carried_as(&mut self, caller: &Caller, presence: &dyn Presence) -> Option<String> {
        if self.is_person(caller, presence) {
            return None;
        }
        self.acting(caller, presence).ok().filter(|name| split_machine(name).is_none())
    }

    /// The machine `group` is kept on, when that is another one.
    pub fn home_of(&self, group: &str) -> Option<String> {
        let key = self.locate(group).ok()?;
        self.groups.get(&key)?.home.clone()
    }

    /// A group named in a request carried to the human's home, as this machine writes it, for
    /// the home to turn into its own: one this machine knows by the name as it knows it, and one
    /// it does not as the home's, which the home reads as its own bare name.
    pub fn carrying_group(&self, name: &str) -> String {
        let name = self.own(name);
        if let Ok(key) = self.locate(name) {
            return key;
        }
        self.at_home(name)
    }

    /// A name for a carried request, in this machine's names. If it means nobody here,
    /// qualify it for the destination so that machine can resolve it as a bare name.
    pub fn carrying_name(&self, name: &str, presence: &dyn Presence, machine: &str) -> String {
        let name = self.own(name);
        if name == HUMAN {
            return self
                .human_elsewhere(presence)
                .map_or_else(|| name.to_string(), HumanHome::human);
        }
        let here = self.participants.contains_key(name)
            || self.by_pane(name).is_some()
            || presence.has_pane(name)
            || presence.pane_named(name).is_some()
            || split_machine(name).is_some();
        if here {
            return name.to_string();
        }
        let members: BTreeSet<&String> = self
            .groups
            .values()
            .flat_map(|group| &group.members)
            .filter(|member| split_machine(member).is_some_and(|(base, _)| base == name))
            .collect();
        match members.into_iter().collect::<Vec<_>>().as_slice() {
            [only] => (*only).clone(),
            _ => format!("{name}@{machine}"),
        }
    }

    /// A policy in a carried request, its names as [`Self::carrying_name`]
    /// writes them but for `*` and `@human`, which name roles rather than participants.
    pub fn carrying_policy(
        &self,
        policy: Policy,
        presence: &dyn Presence,
        machine: &str,
    ) -> Policy {
        let name = |name: String| {
            if name == "*" || name == HUMAN {
                name
            } else {
                self.carrying_name(&name, presence, machine)
            }
        };
        let names = |names: Vec<String>| names.into_iter().map(name).collect::<Vec<_>>();
        let table = |table: BTreeMap<String, Vec<String>>| {
            table.into_iter().map(|(author, set)| (name(author), names(set))).collect()
        };
        Policy {
            ring: table(policy.ring),
            allow: table(policy.allow),
            membership: names(policy.membership),
            may_override: policy.may_override.map(names),
            delivery: policy.delivery,
            paused: policy.paused,
        }
    }

    /// A bare `name` as this machine writes the one on the human's home.
    fn at_home(&self, name: &str) -> String {
        match (&self.human_home, split_machine(name)) {
            (Some(home), None) => format!("{name}@{}", home.machine),
            _ => name.to_string(),
        }
    }

    // ------------------------------------------------------------------------------------------
    // On the machine asked

    /// Answers another machine's call.
    pub fn answer(
        &mut self,
        peer: &Peer,
        call: Call,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Answered {
        let mut answered = Answered {
            reply: Reply::Found(false),
            wakes: Vec::new(),
            answered: Vec::new(),
            tell: Vec::new(),
            unsaved: None,
        };
        let refused = |refusal| Reply::Refused { refusal, caught: None };
        if let Err(refusal) = call.check() {
            answered.reply = refused(refusal);
            return answered;
        }
        answered.reply = match call {
            Call::Find { group } => Reply::Found(self.kept_here(&group)),
            Call::Since { group, after } => {
                self.since(&group, after).map_or_else(refused, Reply::Caught)
            }
            Call::Who { group, replica } => {
                Reply::Members(self.members_here(peer, &group, replica, presence))
            }
            Call::Whom { name } => self.whom(&name, presence).map_or_else(refused, Reply::Named),
            Call::Join { name, group, head, was } => self
                .join_from(peer, &name, was.as_deref(), &group, head, now_ms, &mut answered)
                .unwrap_or_else(refused),
            Call::Leave { name, group, head } => self
                .leave_from(peer, &name, &group, head, now_ms, &mut answered)
                .unwrap_or_else(refused),
            Call::Post {
                author,
                group,
                to,
                body,
                delivery,
                no_reply,
                answers,
                recommended,
                answering,
                cursor,
                head,
                require_exact_members,
                operation,
                via_pane,
                about_pane,
            } => {
                let post = Forwarded {
                    author,
                    group,
                    to,
                    body,
                    delivery,
                    no_reply,
                    answers,
                    recommended,
                    answering,
                    cursor,
                    head,
                    require_exact_members,
                    operation,
                    via_pane,
                    about_pane,
                };
                self.post_from(peer, post, presence, now_ms, &mut answered)
            }
            Call::Zeno { group, to, post, head, replay_only } => {
                let notice = Noticed { group, to, post, head, replay_only };
                self.zeno_from(peer, notice, presence, now_ms, &mut answered)
            }
        };
        answered
    }

    /// The answer to a post another machine asked for again under an operation id, when it was
    /// posted here before, or one refusing an id used for another request: answered before
    /// anything that could refuse it, so a post that happened is never told it did not. The host
    /// asks this even while it hands over, when it refuses every other call.
    pub fn repeated_post(&self, operation: Option<&Operation>, now_ms: u64) -> Option<Reply> {
        match self.operations.repeat(operation?, now_ms) {
            Ok(Some(Repeat::Posted { group, seq })) => Some(Reply::Repeated { group, seq }),
            Ok(_) => None,
            Err(refusal) => Some(Reply::Refused { refusal, caught: None }),
        }
    }

    /// [`Self::repeated_post`] for any call `peer` sends: a program's post, or Zeno's notice a
    /// plugin had posted there, whose id is kept under the peer's name.
    pub fn repeated_call(&self, peer: &Peer, call: &Call, now_ms: u64) -> Option<Reply> {
        match call {
            Call::Post { operation, .. } => self.repeated_post(operation.as_deref(), now_ms),
            Call::Zeno { post, .. } => {
                self.repeated_post(plugin_operation(peer, post).as_ref(), now_ms)
            }
            _ => None,
        }
    }

    /// The participant `name` means on this machine, for another that has nobody by it: the one
    /// in the pane of that id, or the pane itself while an agent may start there, or the one in
    /// the pane of that name, or one by that name, as a post's `--to` reads it here. The human
    /// is not asked for: it is homed where the app runs, and every machine names it already.
    ///
    /// A name that means several agents here is refused naming each, as `--to` is here, rather
    /// than answered with the pane: the asker cannot tell which was meant either. One that means
    /// nobody now, but that panes here went by before a rename, is refused naming them, which the
    /// asker says only when no machine has anybody by the name.
    pub fn whom(&self, name: &str, presence: &dyn Presence) -> Result<Option<String>, Refusal> {
        if name == HUMAN {
            return Ok(None);
        }
        if let Some(holder) = self.by_pane(name) {
            self.reads_messages(&holder, presence)?;
            return Ok(presence.has_pane(name).then_some(holder));
        }
        if presence.has_pane(name) {
            self.reads_messages(name, presence)?;
            return Ok(Some(name.to_string()));
        }
        if let Some(reached) = self.pane_called(name, &[], None, presence)? {
            let reached = self.by_pane(&reached).unwrap_or(reached);
            self.reads_messages(&reached, presence)?;
            return Ok(Some(reached));
        }
        if self.participants.contains_key(name) {
            return Ok(Some(name.to_string()));
        }
        renamed(name, presence).map_or(Ok(None), Err)
    }

    /// Starts the cursor of `name`, if it is one of this machine's participants, at its join to
    /// the replica `key` when the join's own answer did not, so nothing from before the join is
    /// unread to it. A name the home added that is nobody here yet - a pane named in `--to` or
    /// `group add` on another machine, or the human - becomes a participant as it would here.
    /// A pane means whoever holds it now: a replica replayed from nothing after a restart still
    /// has the pane joining before the name its agent took folded it, and is the name's join.
    fn cursor_from_join(&mut self, name: &str, key: &str, seq: u64, presence: &dyn Presence) {
        let mut name = name.to_string();
        if !self.participants.contains_key(&name) && split_machine(&name).is_none() {
            match self.by_pane(&name) {
                Some(holder) => name = holder,
                None => {
                    self.make_addressed(&name, presence);
                }
            }
        }
        if let Some(participant) = self.participants.get_mut(&name) {
            participant.cursors.entry(key.to_string()).or_insert(seq);
        }
    }

    /// Lets each of this machine's participants that is not a member of the replica `key` go of
    /// it, as leaving would, and drops the replica if nobody here is left in it or has anything
    /// left to read in it, so it is not fetched again. Returns the waits they kept to it, which
    /// the host ends. Judged by membership once the batch is in rather than by each `Left`, so a
    /// replica replayed from nothing does not let go of a member who left and came back.
    fn let_go_of(&mut self, key: &str) -> Vec<u64> {
        let members = &self.groups[key].members;
        // The home may send entries before it knows the name that holds the pane's cursor.
        let gone: Vec<String> = self
            .participants
            .iter()
            .filter(|(name, participant)| {
                !members.contains(*name) && !participant.folds_owed.contains_key(key)
            })
            .map(|(name, _)| name.clone())
            .collect();
        let ended = gone.iter().filter_map(|name| self.let_go(name, key)).collect();
        self.drop_unheld_replica(key);
        ended
    }

    /// Lets `name`, one of this machine's participants, go of a replica its home took it out of,
    /// as leaving would, but for what was posted before and it has not read: a member the home
    /// removed may still read its dismissal. Returns the wait it kept to that group, which the
    /// host ends.
    fn let_go(&mut self, name: &str, key: &str) -> Option<u64> {
        let participant = self.participants.get_mut(name)?;
        let read = participant.cursors.remove(key);
        let kept = (participant.woken.remove(key), participant.rewoken.remove(key));
        let removal = read.and_then(|read| {
            let left = |entry: &&Entry| {
                entry.seq > read && matches!(&entry.what, What::Left { who } if who == name)
            };
            self.groups[key].log.iter().find(left).map(|entry| Removed { read, at: entry.seq })
        });
        if let Some(removed) = removal {
            self.leave_unread(name, key, removed, kept);
        }
        let kept_to_it =
            self.waiters.get(name).is_some_and(|waiter| waiter.group.as_deref() == Some(key));
        kept_to_it.then(|| self.waiters.remove(name)).flatten().map(|waiter| waiter.ticket)
    }

    /// Drops the replica `key` once nobody here is in it or has anything left to read in it, so
    /// it is not fetched again.
    pub(crate) fn drop_unheld_replica(&mut self, key: &str) {
        let Some(group) = self.groups.get(key).filter(|group| group.home.is_some()) else {
            return;
        };
        let member_here = group.members.iter().any(|member| split_machine(member).is_none());
        let held_here = self.participants.values().any(|participant| {
            participant.removed.contains_key(key) || participant.folds_owed.contains_key(key)
        });
        if !member_here && !held_here {
            self.groups.remove(key);
        }
    }

    /// A group's entries after `after`, as this machine keeps them.
    pub fn since(&self, group: &str, after: u64) -> Result<Caught, Refusal> {
        if !self.kept_here(group) {
            return Err(Refusal::NoSuchGroup { group: group.to_string() });
        }
        let kept = &self.groups[group];
        let mut entries = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for entry in kept.log.iter().filter(|entry| entry.seq > after) {
            let size = match &entry.what {
                What::Message { body, .. } => body.len(),
                _ => 0,
            };
            if !entries.is_empty() && bytes + size > CAUGHT_BYTES {
                more = true;
                break;
            }
            bytes += size;
            entries.push(entry.clone());
        }
        if let Some(Entry { what: What::Created { initial_policy, .. }, .. }) = entries.first_mut()
        {
            initial_policy.get_or_insert_with(|| Box::new(Policy::default()));
        }
        let policy = if more {
            let last = entries.last().expect("a nonempty page").seq;
            let end = kept.log.partition_point(|entry| entry.seq <= last);
            policy_at(&kept.log[..end], &kept.policy)
        } else {
            kept.policy.clone()
        };
        Ok(Caught { group: group.to_string(), policy, entries, more })
    }

    /// A join from `peer`, which with `was` puts `name` in the place of that member of the
    /// peer's: a member's own machine is the one that says what it is called.
    #[allow(clippy::too_many_arguments)]
    fn join_from(
        &mut self,
        peer: &Peer,
        name: &str,
        was: Option<&str>,
        group: &str,
        head: u64,
        now_ms: u64,
        answered: &mut Answered,
    ) -> Result<Reply, Refusal> {
        if !self.kept_here(group) {
            return Err(Refusal::NoSuchGroup { group: group.to_string() });
        }
        let who = peer.inward(name);
        let members = &self.groups[group].members;
        let was = was.map(|was| peer.inward(was)).filter(|was| members.contains(was));
        let after = self.groups[group].head();
        if let Some(was) = &was
            && !members.contains(&who)
        {
            self.remove_member(group, was, now_ms)?;
        } else if !members.contains(&who) {
            self.permitted(group, &who, Action::Join)?;
        }
        self.add_member(group, &who, now_ms)?;
        let seq = self.groups[group].head();
        answered.tell = self.tell(group, after, Some(&peer.name));
        self.save()?;
        Ok(Reply::Joined { seq, caught: self.since(group, head)? })
    }

    fn leave_from(
        &mut self,
        peer: &Peer,
        name: &str,
        group: &str,
        head: u64,
        now_ms: u64,
        answered: &mut Answered,
    ) -> Result<Reply, Refusal> {
        if !self.kept_here(group) {
            return Err(Refusal::NoSuchGroup { group: group.to_string() });
        }
        let who = peer.inward(name);
        if !self.groups[group].members.contains(&who) {
            return Err(self.not_a_member(&who, group));
        }
        self.permitted(group, &who, Action::Leave)?;
        let after = self.groups[group].head();
        self.remove_member(group, &who, now_ms)?;
        answered.tell = self.tell(group, after, Some(&peer.name));
        self.save()?;
        Ok(Reply::Left { caught: self.since(group, head)? })
    }

    /// A post forwarded from another machine, held to the same rules as one made here: its
    /// author and addressees are members, and it is refused while its author has unread
    /// messages, counted from the cursor it brought.
    fn post_from(
        &mut self,
        peer: &Peer,
        post: Forwarded,
        presence: &dyn Presence,
        now_ms: u64,
        answered: &mut Answered,
    ) -> Reply {
        let Forwarded {
            author,
            group,
            to,
            body,
            delivery,
            no_reply,
            answers,
            recommended,
            answering,
            cursor,
            head,
            require_exact_members,
            operation,
            via_pane,
            about_pane,
        } = post;
        let refused = |refusal| Reply::Refused { refusal, caught: None };
        // `Call::lookup` relies on this order: a post made before is answered before anything here
        // can refuse it, and a post with no body is refused before anything is changed.
        if let Some(repeated) = self.repeated_post(operation.as_deref(), now_ms) {
            return repeated;
        }
        if !self.kept_here(&group) {
            return refused(Refusal::NoSuchGroup { group });
        }
        if let Err(refusal) = check_body(&body).and_then(|()| check_answers(&answers)) {
            return refused(refusal);
        }
        let author = peer.inward(&author);
        let addressees: Vec<String> = to.iter().map(|name| peer.inward(name)).collect();
        if let Err(refusal) = self.check_members(&group, &author, &addressees) {
            return refused(refusal);
        }
        let caught = |service: &Self| service.since(&group, head).ok();
        if require_exact_members && !self.group_has_only(&group, &author, &addressees) {
            return Reply::Refused {
                refusal: Refusal::GroupMembersChanged { group: group.clone() },
                caught: caught(self),
            };
        }
        let from = Some(peer.name.as_str());
        let via_pane = via_pane.map(|name| peer.inward(&name));
        let content = Content {
            body: &body,
            delivery,
            no_reply,
            answers: &answers,
            recommended: recommended.as_deref(),
            answering: answering.as_ref(),
            operation: operation.as_deref(),
            via_pane: via_pane.as_deref(),
            about_pane: about_pane.as_deref(),
        };
        let posting =
            self.post_as(&author, &group, addressees, &content, cursor, from, presence, now_ms);
        match posting {
            Ok(posted) => {
                answered.wakes = posted.wakes;
                answered.answered = posted.answered;
                answered.tell = posted.tell;
                answered.unsaved = posted.unsaved;
                match caught(self) {
                    Some(caught) => {
                        Reply::Posted { seq: posted.seq, reached: posted.reached, caught }
                    }
                    None => refused(Refusal::NoSuchGroup { group: group.clone() }),
                }
            }
            Err(refusal @ Refusal::Unread { .. }) => {
                Reply::Refused { refusal, caught: caught(self) }
            }
            Err(refusal) => refused(refusal),
        }
    }

    /// Posts Zeno's notice another machine asked for in a group kept here, to members of it.
    fn zeno_from(
        &mut self,
        peer: &Peer,
        notice: Noticed,
        presence: &dyn Presence,
        now_ms: u64,
        answered: &mut Answered,
    ) -> Reply {
        let Noticed { group, to, mut post, head, replay_only } = notice;
        let refused = |refusal| Reply::Refused { refusal, caught: None };
        post.operation = plugin_operation(peer, &post);
        // The plugin runs on the machine that asked unless the post names another: the asker
        // posts a guarded banner for the plugin of whichever machine carried it there.
        if let Some(raised) = &mut post.raised {
            raised.machine = match raised.machine.take() {
                None => Some(peer.name.clone()),
                Some(here) if here == peer.calls_us => None,
                Some(third) => Some(third),
            };
        }
        if let Some(repeated) = self.repeated_post(post.operation.as_ref(), now_ms) {
            return repeated;
        }
        if replay_only {
            return refused(Refusal::OperationNotFound);
        }
        if !self.kept_here(&group) {
            return refused(Refusal::NoSuchGroup { group });
        }
        let to: Vec<String> = to.iter().map(|name| peer.inward(name)).collect();
        if let Some(outside) = to.iter().find(|name| !self.groups[&group].members.contains(*name)) {
            return refused(Refusal::AddresseeNotInGroup { name: outside.clone(), group });
        }
        match self.post_as_zeno(&group, to, &post, presence, now_ms) {
            Ok(posted) => {
                answered.wakes = posted.wakes;
                answered.answered = posted.answered;
                answered.tell = posted.tell;
                answered.unsaved = posted.unsaved;
                match self.since(&group, head) {
                    Ok(caught) => {
                        Reply::Posted { seq: posted.seq, reached: posted.reached, caught }
                    }
                    Err(refusal) => refused(refusal),
                }
            }
            Err(refusal) => refused(refusal),
        }
    }

    /// This machine's own members of `group` - kept here, or replicated from `peer` - with
    /// what each is doing.
    fn members_here(
        &self,
        peer: &Peer,
        group: &str,
        replica: bool,
        presence: &dyn Presence,
    ) -> Vec<Member> {
        let Ok(members) = self.who(Some(&self.asked_of(peer, group, replica)), presence) else {
            return Vec::new();
        };
        members.into_iter().filter(|member| split_machine(&member.name).is_none()).collect()
    }

    /// The group `peer` means by `group` when it asks this machine about it: one kept here, or
    /// this machine's replica of one kept there.
    pub fn asked_of(&self, peer: &Peer, group: &str, replica: bool) -> String {
        if !replica && self.kept_here(group) { group.to_string() } else { peer.inward(group) }
    }

    // ------------------------------------------------------------------------------------------

    fn kept_here(&self, group: &str) -> bool {
        self.groups.get(group).is_some_and(|kept| kept.home.is_none())
    }

    pub(crate) fn head_of(&self, key: &str) -> u64 {
        self.groups.get(key).map_or(0, Group::head)
    }

    fn reachable(&self, group: &str, machine: &str) -> Result<(), Refusal> {
        if self.linked.contains(machine) {
            Ok(())
        } else {
            Err(Refusal::Unreachable { group: group.to_string(), machine: machine.to_string() })
        }
    }

    fn place(&self, group: &str) -> Result<Place, Refusal> {
        let group = self.own(group);
        if let Some(kept) = self.groups.get(group) {
            return Ok(match &kept.home {
                None => Place::Here,
                Some(machine) => {
                    Place::Elsewhere { key: group.to_string(), machine: machine.clone() }
                }
            });
        }
        if let Some((base, machine)) = split_machine(group) {
            check_group(base)?;
            if !is_machine(machine) {
                return Err(Refusal::BadName { name: group.to_string() });
            }
            return Ok(Place::Elsewhere { key: group.to_string(), machine: machine.to_string() });
        }
        check_group(group)?;
        match self.locate(group) {
            Ok(key) => {
                let machine = self.groups[&key].home.clone().expect("a replica, found by its base");
                Ok(Place::Elsewhere { key, machine })
            }
            Err(Refusal::NoSuchGroup { .. }) => Ok(Place::Nowhere),
            Err(refusal) => Err(refusal),
        }
    }
}

/// Adds what another machine said about its own members of `group` to `members`, which
/// holds that machine's as [`Liveness::Unreachable`] until then. A member it did not name
/// has gone from it.
pub fn heard(members: &mut [Member], machine: &str, heard: &[Member]) {
    for member in members {
        if split_machine(&member.name).is_none_or(|(_, at)| at != machine) {
            continue;
        }
        match heard.iter().find(|said| said.name == member.name) {
            Some(said) => {
                member.liveness = said.liveness;
                member.activity = said.activity;
                member.state_since_ms = said.state_since_ms;
                member.receives_at_work = said.receives_at_work;
                member.prompt_unreachable = said.prompt_unreachable;
                member.pane.clone_from(&said.pane);
                member.wake_socket.clone_from(&said.wake_socket);
                member.unread.clone_from(&said.unread);
            }
            None => member.liveness = Liveness::Gone,
        }
    }
}

/// The operation a plugin's notice from `peer` is kept under here: its submission's id, under
/// the name of the machine that sent it, since each machine numbers its plugins' submissions on
/// its own.
fn plugin_operation(peer: &Peer, post: &ZenoPost) -> Option<Operation> {
    post.operation.as_ref().map(|operation| Operation {
        id: format!("{}/{}", peer.name, operation.id),
        ..operation.clone()
    })
}

/// A [`Call::Zeno`], as the home takes it.
struct Noticed {
    group: String,
    to: Vec<String>,
    post: ZenoPost,
    head: u64,
    replay_only: bool,
}

struct Forwarded {
    author: String,
    group: String,
    to: Vec<String>,
    body: String,
    delivery: Option<Delivery>,
    no_reply: bool,
    answers: Vec<String>,
    recommended: Option<String>,
    answering: Option<Answering>,
    cursor: u64,
    head: u64,
    require_exact_members: bool,
    operation: Option<Box<Operation>>,
    via_pane: Option<String>,
    about_pane: Option<String>,
}

/// A post a program or a plugin asked for again, as the home answered it: posted before, as
/// `seq` in `group`.
fn repeated(peer: &Peer, call: &Call, group: &str, seq: u64) -> Result<Settled, Refusal> {
    let author = match call {
        Call::Post { author, .. } => author.clone(),
        Call::Zeno { .. } => ZENO.to_string(),
        _ => return Err(mismatched(call)),
    };
    Ok(Settled::Posted(Posted { author, ..Posted::repeated(peer.inward(group), seq) }))
}

/// A member a replica's new messages are for: the policy it is reached under, none when every
/// one of them came while the group was paused, and how many that came unpaused were delivered
/// at once.
struct Target {
    name: String,
    under: Option<Policy>,
    at_once: u64,
}

impl Target {
    /// Adds a message for `name`, posted under `live`, none while the group was paused: a later
    /// policy stands for an earlier one, and a paused message wakes nobody, urgent or not.
    fn add(targets: &mut Vec<Target>, name: String, live: Option<&Policy>, urgent: bool) {
        let at_once = u64::from(urgent && live.is_some());
        match targets.iter_mut().find(|known| known.name == name) {
            Some(known) => {
                known.under = live.cloned().or(known.under.take());
                known.at_once += at_once;
            }
            None => targets.push(Target { name, under: live.cloned(), at_once }),
        }
    }
}

/// A replica's key without its machine: the name its home keeps it under.
pub(crate) fn base(key: &str) -> String {
    split_machine(key).map_or(key, |(base, _)| base).to_string()
}

fn mismatched(call: &Call) -> Refusal {
    Refusal::Store { error: format!("the answer to {call:?} was for another kind of call") }
}

/// Whether a group was paused before the first of `entries`: the opposite of what the first pause
/// or resume among them did, since each changes it, or with neither, as it is after them.
fn paused_before(entries: &[Entry], after: bool) -> bool {
    let first = entries.iter().find_map(|entry| match &entry.what {
        What::Changed { change: Change::Paused, .. } => Some(false),
        What::Changed { change: Change::Resumed, .. } => Some(true),
        _ => None,
    });
    first.unwrap_or(after)
}

fn policy_at(entries: &[Entry], fallback: &Policy) -> Policy {
    let mut policy = Policy::default();
    for entry in entries {
        match &entry.what {
            What::Created { initial_policy: Some(initial), .. } => {
                policy = (**initial).clone();
            }
            What::Changed { change: Change::SetPolicy, policy: Some(set), .. } => {
                policy = (**set).clone();
            }
            What::Changed { change: Change::SetPolicy, policy: None, .. } => {
                policy = fallback.clone();
            }
            What::Changed { change: Change::Paused, .. } => policy.paused = true,
            What::Changed { change: Change::Resumed, .. } => policy.paused = false,
            _ => {}
        }
    }
    policy
}

/// Keeps only the last of `wakes` that tells the windows what waits for the human: it holds the
/// whole batch, and one per message would raise the notice again for each (MIP-4, section 10;
/// Fencil: messaging-human-participant-and-home).
fn keep_last_human_wake(wakes: &mut Vec<Wake>) {
    if let Some(last) = wakes.iter().rposition(|wake| wake.via == Via::Human) {
        let mut index = 0;
        wakes.retain(|wake| {
            index += 1;
            wake.via != Via::Human || index - 1 == last
        });
    }
}

/// Whether `entry` may follow a replica's `head`: the next number, or a creation, since a log
/// begins with its group's creation, numbered on from any group deleted under the same name.
fn follows(head: u64, entry: &Entry) -> bool {
    entry.seq == head + 1 || matches!(entry.what, What::Created { .. })
}
