use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::across::{Away, Call, Folded, Found, HumanHome, Peer, Tell, base};
use crate::names::{
    check_addressee, check_group, check_participant, is_human, is_zeno, split_machine, title_says,
};
use crate::operations::{Operations, Repeat};
use crate::{
    Action, Answering, AuthorKind, Change, Delivery, Entry, GroupDefaults, GroupRecord, HUMAN,
    LARGEST_BODY, LONGEST_ANSWER, Log, MOST_ANSWERS, OperationId, Policy, PostedDelivery, Raised,
    Refusal, Saved, Store, What, ZENO, default_name, pair_group,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanWhoState {
    groups: BTreeMap<String, BTreeMap<String, Option<String>>>,
    linked: BTreeSet<String>,
}

/// A session's wake socket. A socket's path is often its session's process id, which the
/// system hands out again once that process is gone, so the file's inode goes with it: a new
/// session bound to a reused path is a different socket file, and is not taken for the old
/// participant. The path and inode are the address, and all of its identity; the harness says
/// only what a wake on it is.
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
pub struct WakeSocket {
    pub socket: String,
    pub inode: u64,
    /// The harness the session runs, by id; empty when the caller did not say.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub harness: String,
    /// The line that wakes it, with `{text:json}` where a wake's text goes, as its harness's
    /// adapter declared it when the session first gave this address; empty when nothing did.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wake: String,
}

impl WakeSocket {
    /// This address, kept, as `given` gives it again. One session speaks one way for as long as
    /// it runs, so the harness and wake first known stay; one given without them, by a caller
    /// that did not say or an adapter that said nothing, leaves what was known.
    fn kept_for(&self, given: &WakeSocket) -> WakeSocket {
        let first_known = |kept: &String, given: &String| {
            if kept.is_empty() { given.clone() } else { kept.clone() }
        };
        WakeSocket {
            harness: first_known(&self.harness, &given.harness),
            wake: first_known(&self.wake, &given.wake),
            ..given.clone()
        }
    }
}

impl PartialEq for WakeSocket {
    fn eq(&self, other: &WakeSocket) -> bool {
        self.socket == other.socket && self.inode == other.inode
    }
}

/// Who is asking, as far as its environment says (MIP-4, section 3; Fencil:
/// messaging-participant-identity-and-panes).
#[derive(Debug, Clone, Default)]
pub struct Caller {
    /// `--as`, which outranks everything else.
    pub as_name: Option<String>,
    pub wake_socket: Option<WakeSocket>,
    /// The pane the caller runs in, by its name. It identifies the caller only while its host
    /// has found an agent there ([`Presence::agent_in`]).
    pub pane: Option<String>,
    /// The caller's working directory, which a default name is made from.
    pub directory: Option<String>,
    /// When the host took the request, in milliseconds since the Unix epoch: how the service
    /// knows a participant's hooks have run lately.
    pub at_ms: u64,
    /// A participant on another machine, named as this machine writes it (`builder@lap`), that a
    /// request carried here is done for: it deletes, pauses or resumes a group kept here, held
    /// to the group's policy, and does nothing that would make it a participant here. Or [`ZENO`],
    /// acting for a plugin, which is held to no group's `membership`.
    pub elsewhere: Option<String>,
}

/// How long after a pane's hooks last read at a tool call they still count as reading: a turn's
/// tool calls come further apart than this only in a turn stuck on one, and then the doorbell
/// takes over, in case they stopped.
const HOOKS_LIVE_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub name: String,
    // Saved as `inbox` by 0.31.0 and earlier: read so that a daemon upgraded over a saved state
    // still wakes the sessions it knew.
    #[serde(default, alias = "inbox", skip_serializing_if = "Option::is_none")]
    pub wake_socket: Option<WakeSocket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<String>,
    /// Its pane's callsign (`otter`), for a participant named after its pane: what it is shown
    /// as, while the pane is open and after it closes, when another pane may have the callsign.
    /// Its name stays the pane's id, which is never reused. A participant with a name of its own
    /// is shown by that, and has its pane's callsign here from when the pane closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called: Option<String>,
    /// A wake failed to reach it. It keeps its name and cursors until it joins again.
    #[serde(default)]
    pub gone: bool,
    /// Per group, the sequence number of the last entry it has read.
    #[serde(default)]
    pub cursors: BTreeMap<String, u64>,
    /// Groups it has been woken for since it last read them: one wake per batch.
    #[serde(default)]
    pub woken: BTreeSet<String>,
    /// Of those, the groups it has been woken for a second time, having gone idle without
    /// reading: never a third (MIP-4, section 5; Fencil: messaging-push-wakes-and-coalescing).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub rewoken: BTreeSet<String>,
    /// Wakes whose Returns ran out. A cold restart can ring them in the new terminal.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unsent_rings: BTreeSet<String>,
    /// Groups it was removed from with messages by others unread, each with what it may still
    /// read there: `read` hands it those, once, and nothing posted after its removal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub removed: BTreeMap<String, Removed>,
    /// Groups kept on other machines whose home has not yet put it in the place of the pane it
    /// was folded in from, each with that pane: its machine asks again when the link to the home
    /// comes up ([`Messaging::folds_owed_to`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folds_owed: BTreeMap<String, String>,
    /// Its pane closing, as its host saw it close. Kept with the participant rather than by the
    /// host, so that what a host decides from it outlives the host: a restart, a handover, and
    /// any number of other panes closing since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<PaneClosed>,
    /// When each participant whose agent asked for this one's pane to close last asked, by its
    /// name: Zeno's word about this pane from before then wakes it no more, since it has acted
    /// on the pane. Kept apart from `closed`, which the next close replaces, and which may name a
    /// closer nobody named.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub closes_asked_at_ms: BTreeMap<String, u64>,
}

/// Who closed a pane, as its host tells [`Messaging::pane_closed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closer<'a> {
    /// Nobody: its program exited, or a person closed it.
    Nobody,
    /// The agent in this pane asked for the close.
    Asked(&'a str),
    /// A linked daemon identified the agent that asked for the close.
    AskedBy(&'a str),
    /// Nobody was named, and the host takes the agent in this pane for the closer, as it takes a
    /// helper's parent when a person closes the helper. It counts as the closer for the stall
    /// watch, but it has not acted on the pane.
    TakenAs(&'a str),
}

/// A participant's pane closing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneClosed {
    pub pane: String,
    pub at_ms: u64,
    /// The participants whose agent asked for it to close, or none when nobody asked, as when
    /// its program exited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by: Vec<String>,
}

/// What a participant removed from a group may still read there: the entries after where it had
/// read to and before the one that removed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    pub read: u64,
    pub at: u64,
}

impl Participant {
    fn named(name: &str) -> Participant {
        Participant {
            name: name.to_string(),
            wake_socket: None,
            pane: None,
            called: None,
            gone: false,
            cursors: BTreeMap::new(),
            woken: BTreeSet::new(),
            rewoken: BTreeSet::new(),
            unsent_rings: BTreeSet::new(),
            removed: BTreeMap::new(),
            folds_owed: BTreeMap::new(),
            closed: None,
            closes_asked_at_ms: BTreeMap::new(),
        }
    }

    /// Its pane's closing, while that is still the pane it is in.
    pub fn pane_closed(&self) -> Option<&PaneClosed> {
        self.closed.as_ref().filter(|closed| self.pane.as_ref() == Some(&closed.pane))
    }

    fn is_named_after_its_pane(&self) -> bool {
        self.pane.as_ref() == Some(&self.name)
    }
}

/// What an agent in a pane is doing, as its host's detection reads the pane (MIP-4, section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    Working,
    /// At a dialog: a keystroke would answer it.
    Blocked,
    Idle,
    /// Idle, having said it is waiting on work of its own.
    Waiting,
    /// Its program has stopped reading its input: nothing typed reaches it until it reads again.
    Stuck,
}

/// What the host can tell about participants: whether one is still there - for a Claude
/// session, whether its wake socket still accepts a connection; for an agent in a pane, whether the
/// pane still has an agent in it - and, for a pane, what its agent is doing.
pub trait Presence {
    fn alive(&self, participant: &Participant) -> bool;

    /// What the agent at the participant's pane is doing, when it has one.
    fn activity(&self, _participant: &Participant) -> Option<Activity> {
        None
    }

    /// Whether `pane` names a pane with an agent in it, which identifies whoever runs a
    /// command there (MIP-4, section 3; Fencil: messaging-participant-identity-and-panes).
    fn agent_in(&self, _pane: &str) -> bool {
        false
    }

    /// Whether `pane` names an open pane, which may be addressed by that name before it has run
    /// any command, and before its agent has even been found: a pane just made is addressed at
    /// once (MIP-4, section 14; Fencil: messaging-participant-identity-and-panes). Its wakes wait
    /// until an agent there can take them.
    fn has_pane(&self, pane: &str) -> bool {
        self.agent_in(pane)
    }

    /// Whether the open pane `pane` is a canvas: a document drawn where a terminal would be, with
    /// nobody in it to read a message. Its page may post, and nothing may be posted to it.
    fn canvas(&self, _pane: &str) -> bool {
        false
    }

    /// The callsign of the open pane `pane` (`otter`), which is what messaging shows it by.
    fn name_of(&self, _pane: &str) -> Option<String> {
        None
    }

    /// The open pane `name` means, which a post may address by it as by the pane's id: the one
    /// with that callsign, or else the only one somebody gave that name.
    fn pane_named(&self, _name: &str) -> Option<String> {
        None
    }

    /// Every open pane somebody gave the name `name`, which may be several: a given name need
    /// not be unique, and a post to one several panes share is refused naming each.
    fn panes_named(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }

    /// The name somebody gave the open pane `pane`, when anyone did.
    fn given_name(&self, _pane: &str) -> Option<String> {
        None
    }

    /// Every open pane that went by `name` before it was renamed: a post to that name is pointed
    /// at what the pane is called now, rather than reaching it.
    fn panes_once_named(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }

    /// Each open pane with a title, and the title: what its program last wrote to the terminal's
    /// title bar. Never an address, only a pointer to one when somebody types it as if it were.
    fn titles(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Whether a window is attending, which is what wakes the human (MIP-4, section 10; Fencil:
    /// messaging-human-participant-and-home).
    fn attended(&self) -> bool {
        false
    }

    /// Whether a window is attending on `machine`, as far as a link up to it says.
    fn attended_at(&self, _machine: &str) -> bool {
        false
    }

    /// Whether the doorbell can reach whoever is in `pane` (MIP-4, section 6; Fencil:
    /// doorbell-empty-prompt-guard).
    fn doorbell(&self, pane: &str) -> Ringable {
        if self.agent_in(pane) {
            Ringable::Rings
        } else if self.has_pane(pane) {
            Ringable::AgentToCome
        } else {
            Ringable::NoAgent
        }
    }
}

/// Whether the doorbell can reach whoever is in a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ringable {
    /// An agent is there, and the host can read its prompt.
    Rings,
    /// An agent is there whose prompt the host cannot read, so it is never rung.
    NoPrompt,
    /// No agent has been found there yet, in a pane new enough that one is likely starting.
    AgentToCome,
    /// No agent is there, and none is expected: the pane is closed, or its agent has left.
    NoAgent,
}

impl Ringable {
    /// Whether a wake for the pane is worth keeping to ring.
    fn rings(self) -> bool {
        matches!(self, Ringable::Rings | Ringable::AgentToCome)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Gone,
    /// On another machine this one cannot reach now, or could not ask.
    Unreachable,
    /// The human, who counts as alive whether or not anyone is at the window, since messages
    /// to the human wait for them.
    Human,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub liveness: Liveness,
    pub activity: Option<Activity>,
    pub state_since_ms: Option<u64>,
    pub groups: Vec<String>,
    pub wake_socket: Option<String>,
    pub pane: Option<String>,
    pub receives_at_work: Option<bool>,
    pub prompt_unreachable: Option<bool>,
    /// Each group where messages wait on it unread, and why it has not read them, as its host
    /// sees it; [`Messaging::who`] leaves this to the host.
    pub unread: Vec<Unread>,
}

/// Messages waiting unread on a member in one group, and why, as the host that holds the
/// member's pane says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub group: String,
    /// The oldest of them, and when it was posted, in the host's milliseconds.
    pub first: u64,
    pub first_at_ms: u64,
    /// Whoever posted them, oldest first.
    pub authors: Vec<String>,
    /// Why the member has not read them, as a clause: "it is at a dialog, waiting for somebody
    /// to answer it".
    pub why: String,
}

/// A message as its author sends it: what `post` is asked.
#[derive(Debug, Clone, Copy, Default)]
pub struct Draft<'a> {
    /// The group to post to; none for the one its author and addressees share.
    pub group: Option<&'a str>,
    /// With no `group`: the participants whose conversation it goes in, made when they share none.
    pub between: &'a [String],
    pub to: &'a [String],
    /// What each name in `to` that means nobody here means on a machine that said it has one
    /// (MIP-4, section 11; Fencil: messaging-across-machines).
    pub found: &'a [Found],
    pub body: &'a str,
    /// When it reaches its recipients, against the group's own delivery; none for the group's.
    pub delivery: Option<Delivery>,
    /// Its author asks for no reply ([`What::Message`]'s `no_reply`).
    pub no_reply: bool,
    /// Answers its author offers, which make it a question (MIP-9, section 6; Fencil:
    /// question-offered-answers-and-fill-reply).
    pub answers: &'a [String],
    /// The offered answer its author recommends, as written in `answers`.
    pub recommended: Option<&'a str>,
    /// The question it answers, and the answer it picks.
    pub answering: Option<&'a Answering>,
    /// The program posting it, and the id it names the post by, for a post made through the API.
    pub operation: Option<&'a Operation>,
    /// The participant whose pane a post by the human came through, as another machine that
    /// carried the person's request here found it. A post made here finds its own.
    pub via_pane: Option<&'a str>,
    /// The pane it is about.
    pub about_pane: Option<&'a str>,
}

/// A program's post under an operation id of its choosing (MIP-10, section 5; Fencil:
/// public-api-outcomes-idempotency-and-ack). The group's home
/// keeps the id in the post's entry, so asking again under it never posts twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    /// The program's name, which scopes its ids and is shown beside the post's author.
    pub client: String,
    pub id: String,
    /// A fingerprint of what the program asked, the same for the same request in every build.
    pub asked: u64,
}

/// What an author wrote, beside whom it is for and where: what a post appends wherever it came
/// from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Content<'a> {
    pub body: &'a str,
    pub delivery: Option<Delivery>,
    pub no_reply: bool,
    pub answers: &'a [String],
    pub recommended: Option<&'a str>,
    pub answering: Option<&'a Answering>,
    pub operation: Option<&'a Operation>,
    /// The participant whose pane a post by the human came through ([`What::Message`]).
    pub via_pane: Option<&'a str>,
    pub about_pane: Option<&'a str>,
}

/// Which of a group's entries a log asks for: those after `since` and below `before`, and of
/// them only the `newest` so many, so a long log is fetched newest first, a page at a time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Page {
    pub since: u64,
    pub before: Option<u64>,
    pub newest: Option<u32>,
}

impl Page {
    /// Every entry after `since`.
    pub fn since(since: u64) -> Page {
        Page { since, ..Page::default() }
    }
}

/// A page of a group's log, and whether entries it matched were left out before its first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged {
    pub entries: Vec<Entry>,
    pub earlier: bool,
}

/// The one message a notice is for, as [`Messaging::sole_message`] finds it: its author, as a
/// notice names them, what it came through, its body, and the question it answers, by number,
/// when it is a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sole<'a> {
    pub author: &'a str,
    /// The program, plugin or agent's pane, by its callsign, that posted it for its author.
    pub via: Option<&'a str>,
    pub body: &'a str,
    pub answering: Option<u64>,
}

impl Sole<'_> {
    /// Whether the person wrote it themselves: by the human, and through nothing that could
    /// have posted it in their name.
    pub fn is_the_persons(&self) -> bool {
        is_human(self.author) && self.via.is_none()
    }
}

/// What a woken participant is told: never a body, since only its own `read` moves its cursor
/// (MIP-4, section 5; Fencil: messaging-push-wakes-and-coalescing; carried wakes in
/// wake-carries-message, wake-carried-read).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub group: String,
    pub first: u64,
    pub last: u64,
    pub count: u64,
    pub to_you: u64,
    /// How many of them have immediate delivery.
    pub now_count: u64,
    pub from: Vec<String>,
    /// Woken for these once already, and gone idle without reading them.
    pub again: bool,
}

/// How a wake reaches its participant (MIP-4, section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Via {
    /// A line on a Claude Code session's wake socket (Fencil: adapter-inbox).
    WakeSocket(WakeSocket),
    /// A line typed into the pane the agent runs in, once its host's guards allow (Fencil:
    /// doorbell-empty-prompt-guard).
    Pane(String),
    /// Attention routing, for the human: the host tells the windows attending it what waits
    /// for the human, which raise a notification (MIP-4, section 10; Fencil:
    /// messaging-human-participant-and-home).
    Human,
}

/// A wake for the host to deliver, outside whatever lock it holds this under, and to report
/// back with [`Messaging::delivered`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub name: String,
    pub via: Via,
    pub notice: Notice,
}

/// Messages that wait on a member in a pane: the oldest of what it has not read in a group that
/// would wake it, by somebody other than Zeno.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holding {
    pub name: String,
    pub pane: String,
    pub group: String,
    /// The oldest such message, and when it was posted, in the host's milliseconds.
    pub first: u64,
    pub first_at_ms: u64,
    /// Whoever posted them, oldest first.
    pub authors: Vec<String>,
    /// Whether it has been woken for the group since it last read it.
    pub woken: bool,
}

/// What a post did for each participant it was meant to wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Woken,
    /// Mid-turn, its hooks have read lately and will hand this over at its next tool call.
    NextToolCall,
    /// To be woken once its host's guards allow: an agent in a pane that is busy, at a dialog,
    /// or being typed into. The host decides this, not the service.
    Deferred,
    /// Woken for this group already, and has not read since: it will read this too.
    AlreadyWoken,
    /// Nothing can wake it, so it sees the message when it next reads.
    Waiting,
    Gone,
    /// In a pane where no agent is, or is coming, to be rung, and with nothing else to wake it.
    NoAgent,
    /// In a pane whose agent's prompt the host cannot read, so it is never rung, and with
    /// nothing else to wake it.
    NoDoorbell,
    /// The group is paused: woken once it is resumed (MIP-4, section 8; Fencil:
    /// messaging-group-policy-as-data).
    Paused,
    /// On another machine, which could not be told.
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub author: String,
    pub group: String,
    pub seq: u64,
    pub reached: Vec<(String, Reach)>,
    pub wakes: Vec<Wake>,
    /// Waits this post ended, with what to tell each.
    pub answered: Vec<AnsweredWait>,
    /// Other machines with members in the group, which the host sends the new entry to.
    pub tell: Vec<Tell>,
    /// Why the state beside the log could not be saved, when it could not. The message is in
    /// the log regardless, so the post happened; what is at risk is only who was woken, which
    /// costs at most a wake too many after a restart.
    pub unsaved: Option<String>,
    /// A program asked again under an operation id it posted `seq` by already: nothing was
    /// appended this time, and nobody woken.
    pub already: bool,
}

impl Posted {
    pub(crate) fn repeated(group: String, seq: u64) -> Posted {
        Posted {
            author: String::new(),
            group,
            seq,
            reached: Vec::new(),
            wakes: Vec::new(),
            answered: Vec::new(),
            tell: Vec::new(),
            unsaved: None,
            already: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnsweredWait {
    pub ticket: u64,
    pub name: String,
    pub notice: Notice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Joined {
    pub name: String,
    pub group: Option<String>,
    pub created: bool,
    pub took_over: bool,
    /// Every group the name is in once joined: a name taken over brings the gone session's.
    pub groups: Vec<String>,
    pub tell: Vec<Tell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    pub name: String,
    pub groups: Vec<String>,
    /// Left every group and stopped being a participant.
    pub stopped: bool,
    /// The wait this ended: the leaver's own, or one it had filtered to the group it left.
    pub ended: Option<u64>,
    pub tell: Vec<Tell>,
}

/// A change to a group: made, its policy set, members added or removed, paused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub by: String,
    pub group: String,
    /// The notice logged for it; none when it changed nothing.
    pub seq: Option<u64>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Waits a removal ended.
    pub ended: Vec<u64>,
    /// Other machines with members in the group, which the host sends the change to.
    pub tell: Vec<Tell>,
}

/// A group deleted, and what the host still has to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub by: String,
    pub group: String,
    /// How many entries its log held.
    pub entries: u64,
    /// Its members when it went, this machine's and other machines'.
    pub let_go: Vec<String>,
    /// Waits kept to the group, which the host ends as a leave does.
    pub ended: Vec<u64>,
    /// Other machines with members in it, whose replicas the host tells to go.
    pub forget: Vec<String>,
    /// Why the state could not be saved afterwards. The group is deleted all the same: its log
    /// is gone, and a restore drops what the state still holds of a group with no log.
    pub unsaved: Option<String>,
}

/// A replica forgotten because its home deleted the group, or no longer has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forgot {
    /// The replica's name here.
    pub group: String,
    pub ended: Vec<u64>,
    /// Nothing waits for the human there now, if anything did.
    pub wakes: Vec<Wake>,
    pub unsaved: Option<String>,
}

/// A group as `groups` lists it.
impl Changed {
    fn by(by: &str, group: &str, seq: Option<u64>) -> Changed {
        Changed {
            by: by.to_string(),
            group: group.to_string(),
            seq,
            added: Vec::new(),
            removed: Vec::new(),
            ended: Vec::new(),
            tell: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSummary {
    pub name: String,
    pub members: Vec<String>,
    pub policy: Policy,
    /// The machine the group is kept on, when this is a replica of it.
    pub home: Option<String>,
    /// The number of its newest entry.
    pub latest: u64,
    /// The last number a group deleted under the same name issued, which this one numbers on
    /// from: no entry at or below it is this group's.
    pub held_after: u64,
}

/// A message waiting for the human to read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub seq: u64,
    pub at_ms: u64,
    pub author: String,
    /// It names the human among its addressees, rather than ringing them by the group's policy.
    pub addressed: bool,
    pub delivery: PostedDelivery,
}

/// An acknowledgement: the reader's place in `group` now, and whether it moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acked {
    pub group: String,
    pub place: u64,
    pub moved: bool,
    /// Who wrote the messages a hook's ack counted read, which ends its agent's waits on them:
    /// found by the same call that moved the place, so a read in between cannot add to them.
    pub handed_over: Vec<String>,
    /// Who of them last asked the reader no reply ([`crate::stood_down_by`]).
    pub handed_over_no_reply: Vec<String>,
    /// The participant a hook's ack read for; empty for the human's ack.
    pub reader: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub name: String,
    pub groups: Vec<(String, Vec<Entry>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waited {
    Ready(Vec<Notice>),
    Waiting { ticket: u64, superseded: Option<u64> },
}

pub(crate) fn alive(participant: &Participant, presence: &dyn Presence) -> bool {
    participant.name == HUMAN || (!participant.gone && presence.alive(participant))
}

/// Whether the session that joined with `wake_socket` still runs, judged by its wake socket alone: an agent
/// in its pane may be another session than the one that joined from there.
fn still_running(wake_socket: &WakeSocket, presence: &dyn Presence) -> bool {
    let mut session = Participant::named("");
    session.wake_socket = Some(wake_socket.clone());
    presence.alive(&session)
}

#[derive(Debug)]
pub(crate) struct Group {
    pub(crate) policy: Policy,
    pub(crate) members: BTreeSet<String>,
    pub(crate) log: Vec<Entry>,
    /// The machine the group is kept on, when that is not this one: this is its replica, which
    /// the store never sees (MIP-4, sections 11 and 12; Fencil: messaging-across-machines,
    /// messaging-log-persistence-and-privacy).
    pub(crate) home: Option<String>,
    /// The last number a group deleted under this name issued, which this one numbers on from.
    pub(crate) after: u64,
}

/// A conversation being made for a post, which the store has none of until the post.
#[derive(Debug)]
struct Opening {
    group: String,
    /// The group was not there before.
    made: bool,
    /// What the store is yet to keep: the group made, and its members joining.
    entries: Vec<Entry>,
    /// Its members as they were.
    members: Vec<Participant>,
}

impl Group {
    fn restore(mut policy: Policy, log: Vec<Entry>, after: u64) -> Group {
        let mut members = BTreeSet::new();
        for entry in &log {
            match &entry.what {
                What::Created { initial_policy: Some(initial), .. } => {
                    policy = (**initial).clone();
                }
                What::Joined { who } => {
                    members.insert(who.clone());
                }
                What::Left { who } => {
                    members.remove(who);
                }
                What::Changed { change: Change::SetPolicy, policy: Some(set), .. } => {
                    policy = Policy { paused: policy.paused, ..(**set).clone() };
                }
                What::Changed { change: Change::Paused, .. } => policy.paused = true,
                What::Changed { change: Change::Resumed, .. } => policy.paused = false,
                _ => {}
            }
        }
        Group { policy, members, log, home: None, after }
    }

    /// A replica of a group kept on `machine` that holds nothing yet, until its home sends it.
    pub(crate) fn replica(machine: &str) -> Group {
        Group {
            policy: Policy::default(),
            members: BTreeSet::new(),
            log: Vec::new(),
            home: Some(machine.to_string()),
            after: 0,
        }
    }

    pub(crate) fn head(&self) -> u64 {
        self.log.last().map_or(self.after, |entry| entry.seq)
    }
}

#[derive(Debug)]
pub(crate) struct Waiter {
    pub(crate) ticket: u64,
    pub(crate) group: Option<String>,
}

impl Waiter {
    /// Whether a message in `group` answers the wait.
    fn hears(&self, group: &str) -> bool {
        self.group.as_deref().is_none_or(|only| only == group)
    }
}

/// The message service. Every call that changes something has been kept by the store before it
/// returns.
#[derive(Debug)]
pub struct Messaging<S: Store> {
    pub(crate) store: S,
    pub(crate) participants: BTreeMap<String, Participant>,
    /// Groups kept here by name, and replicas of groups kept elsewhere as `name@machine`.
    pub(crate) groups: BTreeMap<String, Group>,
    group_defaults: GroupDefaults,
    opening: Option<Opening>,
    pub(crate) waiters: BTreeMap<String, Waiter>,
    /// When each pane's hooks last read at a tool call, in the host's milliseconds, whether or
    /// not its agent takes part yet. Not kept: a host that starts has seen nobody's hooks run.
    fetching_ms: BTreeMap<String, u64>,
    /// How long after a pane's hooks last read they still count as reading: [`HOOKS_LIVE_MS`],
    /// unless a test has shortened it.
    hooks_live_ms: u64,
    /// Per participant, the groups it was marked woken for while its hooks were left to hand
    /// them over at its next tool call, and nothing told it: going idle unread, it is rung for
    /// them as new, not as still unread. Not kept, since all it changes is that word.
    told_nothing: BTreeMap<String, BTreeSet<String>>,
    /// The panes a post reached with no agent in them, and those that closed with messages unread,
    /// until an agent is found there. Handed to a daemon taking over, and not written down: after
    /// a restart, an agent resumed in one is rung for the next post.
    missed: BTreeSet<String>,
    next_ticket: u64,
    /// What the store last took, so a request that changed nothing costs no sync.
    kept: Saved,
    /// Machines a link to is up now.
    pub(crate) linked: BTreeSet<String>,
    /// Every machine a link has come up to since this daemon started, whether or not it is up
    /// now: those that may keep a group by a name nothing here holds.
    pub(crate) met: BTreeSet<String>,
    /// What those machines call this one.
    pub(crate) called: BTreeSet<String>,
    /// Replicas a change to went unanswered, until their home is next heard from.
    pub(crate) unanswered: BTreeSet<String>,
    /// Where the human is homed, once a daemon there has dialed this one.
    pub(crate) human_home: Option<HumanHome>,
    /// Whom each replica's last batch of new entries reached, for a later batch carrying the
    /// same entries (`across::Lately`). Not kept: it answers a race between two deliveries.
    pub(crate) lately_reached: BTreeMap<String, crate::across::Lately>,
    /// What folding a pane into a name told no machine yet: see [`Self::take_folded`].
    pub(crate) folded: Folded,
    /// Answers to banners appended since [`Self::take_banner_answers`]. Not kept: a plugin asks
    /// for the answers it has not marked with [`Self::banner_answers`].
    banners_answered: Vec<BannerAnswer>,
    /// Panes whose place in a group kept elsewhere was owed to a name that has since left every
    /// group: each as the group's key and the pane, owed a leave at the group's home so that it
    /// stops listing the pane ([`Self::folds_owed_to`]).
    pub(crate) leaves_owed: BTreeSet<(String, String)>,
    /// What each pane participant on another machine is called: see [`Saved::called_elsewhere`].
    pub(crate) called_elsewhere: BTreeMap<String, String>,
    /// Names of groups deleted here and not made again, with the last number each issued.
    pub(crate) retired: BTreeMap<String, u64>,
    /// The operation ids programs named their posts by.
    pub(crate) operations: Operations,
}

impl<S: Store> Messaging<S> {
    pub fn new(store: S) -> Messaging<S> {
        Messaging::restore(store, Saved::default(), BTreeMap::new())
    }

    /// Picks up where a previous host left off. Each group's members are read back from its
    /// log, which is appended before the saved state is written - and so are its policy and
    /// whether it is paused, where the log records them, since the saved state may have missed
    /// its last write (`zeno-daemon`'s store does not sync the directory after replacing it, so
    /// a power loss can undo the last replace).
    pub fn restore(store: S, saved: Saved, logs: BTreeMap<String, Log>) -> Messaging<S> {
        let operations = Operations::restore(&logs, saved.sent);
        let mut policies: BTreeMap<String, Policy> =
            saved.groups.into_iter().map(|record| (record.name, record.policy)).collect();
        let mut groups = BTreeMap::new();
        let mut retired = BTreeMap::new();
        for (name, Log { after, entries: log, .. }) in logs {
            if log.is_empty() {
                retired.insert(name, after);
                continue;
            }
            let saved = policies.remove(&name).unwrap_or_default();
            groups.insert(name, Group::restore(saved, log, after));
        }
        // A cursor past its log's head is what a log that lost entries leaves; the next entry
        // would take a number the reader has already passed. A replica's log is not kept, so its
        // cursors wait for the refetch instead, and the replica is held empty until then: the
        // group answers as there, and behind, rather than as never heard of (MIP-4, section 12;
        // Fencil: messaging-log-persistence-and-privacy).
        // Its members here are those with a cursor on it, which leaving takes away. Being woken
        // for it is forgotten, since the refetch wakes each member afresh for what it has unread.
        let participants = saved
            .participants
            .into_iter()
            .map(|mut participant| {
                // Older builds let `--as @human` attach an agent's delivery addresses here.
                if participant.name == HUMAN {
                    participant.wake_socket = None;
                    participant.pane = None;
                }
                for (group, cursor) in &mut participant.cursors {
                    if let Some((_, machine)) = split_machine(group) {
                        groups
                            .entry(group.clone())
                            .or_insert_with(|| Group::replica(machine))
                            .members
                            .insert(participant.name.clone());
                        continue;
                    }
                    let head = groups.get(group).map_or(0, Group::head);
                    *cursor = (*cursor).min(head);
                }
                // A group deleted just before a crash lost its log and not yet its cursors.
                participant.cursors.retain(|group, _| {
                    split_machine(group).is_some() || groups.contains_key(group)
                });
                participant
                    .woken
                    .retain(|group| groups.get(group).is_some_and(|g| g.home.is_none()));
                participant
                    .rewoken
                    .retain(|group| groups.get(group).is_some_and(|g| g.home.is_none()));
                // A replica's log is not kept, so what was left to read in one is gone.
                participant
                    .removed
                    .retain(|group, _| groups.get(group).is_some_and(|g| g.home.is_none()));
                (participant.name.clone(), participant)
            })
            .collect();
        let mut messaging = Messaging {
            store,
            participants,
            groups,
            group_defaults: GroupDefaults::default(),
            opening: None,
            waiters: BTreeMap::new(),
            fetching_ms: BTreeMap::new(),
            hooks_live_ms: HOOKS_LIVE_MS,
            told_nothing: BTreeMap::new(),
            missed: BTreeSet::new(),
            next_ticket: 1,
            kept: Saved::default(),
            linked: BTreeSet::new(),
            met: BTreeSet::new(),
            called: BTreeSet::new(),
            unanswered: BTreeSet::new(),
            lately_reached: BTreeMap::new(),
            folded: Folded::default(),
            banners_answered: Vec::new(),
            leaves_owed: saved.leaves_owed.into_iter().collect(),
            human_home: saved.human_home,
            called_elsewhere: saved.called_elsewhere,
            retired,
            operations,
        };
        messaging.kept = messaging.snapshot();
        messaging
    }

    pub fn set_group_defaults(&mut self, defaults: GroupDefaults) {
        self.group_defaults = defaults;
    }

    pub fn group_defaults(&self) -> &GroupDefaults {
        &self.group_defaults
    }

    /// Has a pane's hooks count as reading for `hooks_live_ms` after they last read, in place of
    /// [`HOOKS_LIVE_MS`], so a test of their lapse need not wait five minutes.
    pub fn set_hooks_live_ms(&mut self, hooks_live_ms: u64) {
        self.hooks_live_ms = hooks_live_ms;
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    pub fn participant(&self, name: &str) -> Option<&Participant> {
        self.participants.get(name)
    }

    /// The participant whose wake socket `wake_socket` is, if any.
    pub fn holding_wake_socket(&self, wake_socket: &WakeSocket) -> Option<&Participant> {
        self.participants.get(&self.by_wake_socket(wake_socket)?)
    }

    /// Records that `pane`, called `callsign`, closed at `at_ms`, and who closed it, on every
    /// participant in it. When an agent asked for the close, a wake waiting for it only for Zeno's
    /// word about `pane` is forgotten.
    pub fn pane_closed(
        &mut self,
        pane: &str,
        callsign: Option<&str>,
        closer: Closer,
        at_ms: u64,
    ) -> Result<(), Refusal> {
        let (by, asked) = match closer {
            Closer::Nobody => (Vec::new(), false),
            Closer::Asked(by) => (self.in_pane(by), true),
            Closer::AskedBy(name) => (vec![name], true),
            Closer::TakenAs(by) => (self.in_pane(by), false),
        };
        let by: Vec<String> = by.into_iter().map(str::to_string).collect();
        let mut changed = false;
        for participant in self.participants.values_mut() {
            if participant.pane.as_deref() != Some(pane) {
                continue;
            }
            participant.closed = Some(PaneClosed { pane: pane.to_string(), at_ms, by: by.clone() });
            if !participant.is_named_after_its_pane() {
                participant.called = callsign.map(str::to_string);
            }
            if asked {
                for closer in &by {
                    participant.closes_asked_at_ms.insert(closer.clone(), at_ms);
                }
            }
            changed = true;
        }
        if !changed {
            return Ok(());
        }
        self.owe_the_agent_that_reopens(pane);
        if asked {
            for closer in &by {
                self.forget_wakes_rung_for_nothing(closer);
            }
        }
        self.save()
    }

    /// Counts nobody in the closed `pane` as woken for what they have not read, since the terminal
    /// their wakes were for is gone, and has the agent it may reopen with looked for.
    fn owe_the_agent_that_reopens(&mut self, pane: &str) {
        let names: Vec<String> = self.in_pane(pane).into_iter().map(str::to_string).collect();
        for name in names {
            let unread: Vec<String> = self
                .groups
                .keys()
                .filter(|group| self.notice(&name, group).is_some())
                .cloned()
                .collect();
            if unread.is_empty() {
                continue;
            }
            self.count_unwoken(&name, &unread);
            self.missed.insert(pane.to_string());
        }
    }

    /// Forgets each wake `name` holds for a group in which nothing would wake it any more, as when
    /// all it held there was Zeno's word about a pane it has since closed.
    fn forget_wakes_rung_for_nothing(&mut self, name: &str) {
        let Some(participant) = self.participants.get(name) else { return };
        let quiet: Vec<String> = participant
            .woken
            .iter()
            .filter(|group| self.notice(name, group).is_none())
            .cloned()
            .collect();
        self.count_unwoken(name, &quiet);
    }

    fn count_unwoken(&mut self, name: &str, groups: &[String]) {
        let Some(participant) = self.participants.get_mut(name) else { return };
        for group in groups {
            participant.woken.remove(group);
            participant.rewoken.remove(group);
        }
        if let Some(silent) = self.told_nothing.get_mut(name) {
            silent.retain(|group| !groups.contains(group));
        }
    }

    /// Every participant that is, or was, the agent in `pane`.
    pub fn in_pane(&self, pane: &str) -> Vec<&str> {
        self.participants
            .values()
            .filter(|participant| participant.pane.as_deref() == Some(pane))
            .map(|participant| participant.name.as_str())
            .collect()
    }

    /// The authors behind a wake's displayed callsigns, limited to the messages it covers.
    pub fn notice_authors(&self, reader: &str, group: &str, first: u64, last: u64) -> Vec<String> {
        self.notice_posts(reader, group, first, last)
            .filter_map(|entry| entry.author().map(str::to_string))
            .collect()
    }

    pub fn notice_posts<'a>(
        &'a self,
        reader: &'a str,
        group: &'a str,
        first: u64,
        last: u64,
    ) -> impl Iterator<Item = &'a Entry> + 'a {
        self.groups.get(group).into_iter().flat_map(move |kept| {
            self.ringing_under(reader, group, &kept.policy)
                .map(|(entry, _)| entry)
                .filter(move |entry| (first..=last).contains(&entry.seq))
        })
    }

    /// The sender a wait the agent in `waiter` declares on `name` is ended by, read as that
    /// agent's post `--to` reads `name`, without making a participant: the pane of an agent here,
    /// the human as [`HUMAN`] wherever they are homed, or the participant itself, an agent on
    /// another machine among them. A pane that has closed sends nothing, so it is refused as
    /// nobody.
    pub fn wait_sender(
        &self,
        name: &str,
        waiter: &str,
        found: &[Found],
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        let author = self.by_pane(waiter).unwrap_or_else(|| waiter.to_string());
        let sender = self.resolve_addressee(name, &author, found, None, None, presence)?.name;
        if is_human(&sender) {
            return Ok(HUMAN.to_string());
        }
        match self.participant(&sender).and_then(|known| known.pane.clone()) {
            Some(pane) if !presence.has_pane(&pane) => {
                Err(Refusal::NoSuchParticipant { name: name.to_string() })
            }
            Some(pane) => Ok(pane),
            None => Ok(sender),
        }
    }

    pub fn join(
        &mut self,
        caller: &Caller,
        name: Option<&str>,
        group: Option<&str>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Joined, Refusal> {
        if let Some(group) = group {
            check_group(group)?;
            if let Some(name) = name {
                self.may_join_as(caller, name, group, presence)?;
            }
        }
        let (name, took_over) = match name {
            None => self.identify_reporting(caller, presence, group)?,
            Some(name) => (name.to_string(), self.become_named(caller, name, presence)?),
        };
        let mut created = false;
        // What this join appends is left with the fold's until it is answered, so a join refused
        // after appending still has its entries sent on with `take_folded`.
        if let Some(group) = group {
            if let Some(existing) = self.groups.get(group)
                && !existing.members.contains(&name)
            {
                self.permitted(group, &name, Action::Join)?;
            }
            let initial = self.group_defaults.resolve(Some(group));
            created = self.ensure_group(group, &name, initial, now_ms)?;
            let after = self.groups[group].head();
            self.add_member(group, &name, now_ms)?;
            let tell = self.tell(group, after, None);
            self.folded.tell.extend(tell);
        }
        self.save()?;
        let tell = std::mem::take(&mut self.folded.tell);
        let groups = self.memberships(&name);
        Ok(Joined { name, group: group.map(str::to_string), created, took_over, groups, tell })
    }

    /// Refuses joining `group` as `name` before the caller is renamed, so a refused join leaves
    /// it as it was: what `group`'s policy says, unless the caller will be a member once it is
    /// `name` - already by that name, or as the pane it is folded in from.
    pub(crate) fn may_join_as(
        &self,
        caller: &Caller,
        name: &str,
        group: &str,
        presence: &dyn Presence,
    ) -> Result<(), Refusal> {
        let Some(existing) = self.groups.get(group) else {
            return self.may_join_new(group, name);
        };
        let addressed = self.addressed(caller, presence);
        let folded = self.made_by_address(&addressed, presence);
        let member = existing.members.contains(name)
            || folded.is_some_and(|pane| existing.members.contains(&pane));
        if member { Ok(()) } else { self.permitted(group, name, Action::Join) }
    }

    fn may_join_new(&self, group: &str, name: &str) -> Result<(), Refusal> {
        if !self.groups.contains_key(group) {
            self.group_defaults.resolve(Some(group)).member(group, name, Action::Join)?;
        }
        Ok(())
    }

    /// Makes the caller the participant `name`, as `join --name` does, saying whether it took
    /// the name over from a session that has gone.
    pub(crate) fn become_named(
        &mut self,
        caller: &Caller,
        name: &str,
        presence: &dyn Presence,
    ) -> Result<bool, Refusal> {
        self.may_be_named(caller, name, presence)?;
        if name == HUMAN {
            self.adopt(name, caller);
            return Ok(false);
        }
        let caller = &self.addressed(caller, presence);
        let took_over = self.participants.get(name).is_some_and(|existing| {
            existing.wake_socket.is_some() && existing.wake_socket != caller.wake_socket
        });
        let addressed = self.made_by_address(caller, presence).filter(|made| made != name);
        self.adopt(name, caller);
        if let Some(made) = addressed {
            self.absorb(name, &made, caller.at_ms)?;
        }
        Ok(took_over)
    }

    /// Refuses making the caller `name` for whatever [`Self::become_named`] would refuse it for,
    /// changing nothing.
    pub(crate) fn may_be_named(
        &self,
        caller: &Caller,
        name: &str,
        presence: &dyn Presence,
    ) -> Result<(), Refusal> {
        check_participant(name)?;
        if name == HUMAN {
            self.human_here(presence)?;
        }
        self.may_become(name, &self.addressed(caller, presence), presence)
    }

    pub fn leave(
        &mut self,
        caller: &Caller,
        group: Option<&str>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Left, Refusal> {
        let caller = &self.addressed(caller, presence);
        if self.lookup(caller).as_deref() == Some(HUMAN) {
            self.human_here(presence)?;
        }
        let name = self
            .lookup(caller)
            .filter(|name| self.participants.contains_key(name))
            .ok_or_else(|| Refusal::NotAParticipant {
                name: caller.as_name.clone().or_else(|| {
                    (caller.wake_socket.is_none() && caller.pane.is_none())
                        .then(|| HUMAN.to_string())
                }),
            })?;
        let left = if let Some(group) = group {
            let group = &self.locate(group)?;
            if !self.groups[group].members.contains(&name) {
                return Err(self.absent(&name, group));
            }
            self.here(group)?;
            self.permitted(group, &name, Action::Leave)?;
            let after = self.groups[group].head();
            self.remove_member(group, &name, now_ms)?;
            let kept_to_it = self
                .waiters
                .get(&name)
                .is_some_and(|waiter| waiter.group.as_deref() == Some(group.as_str()));
            let ended = if kept_to_it { self.waiters.remove(&name) } else { None };
            let ended = ended.map(|waiter| waiter.ticket);
            let tell = self.tell(group, after, None);
            Left { name, groups: vec![group.clone()], stopped: false, ended, tell }
        } else {
            // Groups kept elsewhere are left through their homes first (`route_leave`).
            let groups: Vec<String> = self
                .memberships(&name)
                .into_iter()
                .filter(|group| self.groups[group].home.is_none())
                .collect();
            let mut tell = Vec::new();
            for group in &groups {
                self.permitted(group, &name, Action::Leave)?;
            }
            for group in &groups {
                let after = self.groups[group].head();
                self.remove_member(group, &name, now_ms)?;
                tell.extend(self.tell(group, after, None));
            }
            // A pane folded into the name in a group whose home has not heard of it yet is still
            // listed there, and nothing here will stand for it any more.
            if let Some(participant) = self.participants.remove(&name) {
                self.leaves_owed.extend(participant.folds_owed);
            }
            let ended = self.waiters.remove(&name).map(|waiter| waiter.ticket);
            Left { name, groups, stopped: true, ended, tell }
        };
        self.save()?;
        Ok(left)
    }

    pub fn post(
        &mut self,
        caller: &Caller,
        group: Option<&str>,
        to: &[String],
        body: &str,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        let draft = Draft { group, to, body, ..Draft::default() };
        self.post_draft(caller, &draft, presence, now_ms)
    }

    /// [`Self::post`], urgent or not, and with names other machines said they have.
    pub fn post_draft(
        &mut self,
        caller: &Caller,
        draft: &Draft<'_>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        self.in_one_append(|service| service.post_drafted(caller, draft, presence, now_ms))
            .map_err(|refusal| refusal.of(caller))
    }

    fn post_drafted(
        &mut self,
        caller: &Caller,
        draft: &Draft<'_>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        // Before anything that could refuse it: a repeat was posted, whatever has changed since.
        if let Some(operation) = draft.operation {
            match self.operations.repeat(operation, now_ms)? {
                Some(Repeat::Posted { group, seq }) => return Ok(Posted::repeated(group, seq)),
                Some(Repeat::Sent(away)) => {
                    return Err(Refusal::KeptElsewhere {
                        group: away.call.group().to_string(),
                        machine: away.machine,
                    });
                }
                None => {}
            }
        }
        check_body(draft.body)?;
        check_answers(draft.answers)?;
        check_recommended(draft.answers, draft.recommended)?;
        if draft.answering.is_some() && !draft.answers.is_empty() {
            return Err(Refusal::AnswerOffersAnswers);
        }
        let author = self.acting(caller, presence)?;
        let group = match draft.group {
            Some(group) => Some(self.locate(group)?),
            None if draft.between.is_empty() => None,
            None => {
                let author = Some(author.as_str());
                Some(self.conversation_between(draft.between, author, presence, now_ms)?)
            }
        };
        let addressees =
            self.addressees(&author, draft.to, draft.found, group.as_deref(), presence)?;
        if let Some(answering) = draft.answering
            && group.is_none()
            && self.shared_group(&author, &addressees)?.is_none()
        {
            // The pair a post makes holds no question yet; refused before it is made, so a
            // refused reply leaves nothing behind.
            let mut everyone: Vec<&str> = vec![&author];
            everyone.extend(addressees.iter().map(String::as_str));
            let group = self.pair_name(&everyone)?;
            return Err(Refusal::NoSuchQuestion { group, question: answering.question });
        }
        let group =
            self.resolve_group(&author, &addressees, group.as_deref(), draft.delivery, now_ms)?;
        self.here(&group)?;
        let cursor = self.cursor(&author, &group);
        let via_pane = match draft.via_pane {
            Some(via) => Some(via.to_string()),
            None => self.via_pane(caller, &author, presence),
        };
        let content = Content {
            body: draft.body,
            delivery: draft.delivery,
            no_reply: draft.no_reply,
            answers: draft.answers,
            recommended: draft.recommended,
            answering: draft.answering,
            operation: draft.operation,
            via_pane: via_pane.as_deref(),
            about_pane: draft.about_pane,
        };
        self.post_as(&author, &group, addressees, &content, cursor, None, presence, now_ms)
    }

    /// Appends a post by `author`, who had read `group` up to `cursor`, and reaches whoever it
    /// is for on this machine. The author's own daemon is where its cursor lives, so a post
    /// forwarded from another machine brings the cursor with it (MIP-4, section 4; Fencil:
    /// messaging-shared-log-and-stale-guard). The
    /// group's policy binds here, where it is kept, whichever machine the post came from. That
    /// machine, `from`, learns of the entry from its answer, so it is not told it again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn post_as(
        &mut self,
        author: &str,
        group: &str,
        addressees: Vec<String>,
        content: &Content<'_>,
        cursor: u64,
        from: Option<&str>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        let policy = &self.groups[group].policy;
        let mode = policy.delivery_for(group, author, &addressees, content.delivery)?;
        let delivery = PostedDelivery::assigned(mode, policy.delivery);
        // The guard keeps a model from acting on context that has gone stale. A person is not a
        // model, and reads in a window the daemon cannot see, so a person's post is held to no
        // cursor (MIP-4, section 4; Fencil: messaging-shared-log-and-stale-guard) - on any machine.
        let unread = if is_human(author) { 0 } else { self.unread_after(author, group, cursor) };
        if unread > 0 {
            return Err(Refusal::Unread { group: group.to_string(), count: unread });
        }
        // Again here, where the group is kept, for a post forwarded from another machine.
        check_recommended(content.answers, content.recommended)?;
        if let Some(answering) = content.answering {
            if !content.answers.is_empty() {
                return Err(Refusal::AnswerOffersAnswers);
            }
            self.check_answering(group, author, content.via_pane, answering)?;
        }
        let message = What::Message {
            author: author.to_string(),
            to: addressees.clone(),
            body: content.body.to_string(),
            delivery,
            no_reply: content.no_reply,
            answers: content.answers.to_vec(),
            recommended: content.recommended.map(str::to_string),
            answering: content.answering.cloned(),
            via: content.operation.map(|operation| operation.client.clone()),
            operation: content.operation.map(|operation| {
                Box::new(OperationId { id: operation.id.clone(), asked: operation.asked })
            }),
            via_plugin: None,
            via_pane: content.via_pane.map(Into::into),
            raised: None,
            about_pane: content.about_pane.map(Into::into),
            helpers_of: None,
            author_kind: None,
        };
        let seq = self.append(group, message, now_ms)?;
        if let Some(operation) = content.operation {
            self.operations.posted(operation, group, seq, now_ms);
        }
        if let Some(answer) = self.banner_answer(group, seq) {
            self.banners_answered.push(answer);
        }
        let log = &self.groups[group].log;
        let silent = log.last().is_some_and(|entry| answers_zeno_to_nobody(log, entry));
        let rings = if silent { Rings::Nobody } else { Rings::Whom(addressees) };
        Ok(self.posted(author, group, seq, rings, delivery.is_immediate(), from, presence, now_ms))
    }

    /// The answer entry `seq` of `group` gives to a banner a plugin raised, if it is one.
    fn banner_answer(&self, group: &str, seq: u64) -> Option<BannerAnswer> {
        let log = &self.groups.get(group)?.log;
        let entry = log.iter().rev().find(|entry| entry.seq == seq)?;
        let What::Message { answering: Some(answering), body, via_pane: None, .. } = &entry.what
        else {
            return None;
        };
        let asked = log.iter().find(|entry| entry.seq == answering.question)?;
        let What::Message { raised: Some(raised), .. } = &asked.what else { return None };
        let in_words = answering.in_words();
        Some(BannerAnswer {
            raised: (**raised).clone(),
            group: group.to_string(),
            question: answering.question,
            entry: seq,
            answer: (!in_words).then(|| answering.answer.clone()),
            reply: in_words.then(|| body.clone()),
        })
    }

    /// The answers appended since this was last called, to banners plugins raised.
    pub fn take_banner_answers(&mut self) -> Vec<BannerAnswer> {
        std::mem::take(&mut self.banners_answered)
    }

    /// Every answer the groups kept here hold to a banner raised from `machine`, as this machine
    /// names it, with none for this machine itself, and by `plugin` when one is named. Oldest
    /// first in each group: what a plugin is told again until it marks each.
    pub fn banner_answers_raised_from(
        &self,
        machine: Option<&str>,
        plugin: Option<&str>,
    ) -> Vec<BannerAnswer> {
        let asked_for = |raised: &Raised| {
            raised.machine.as_deref() == machine && plugin.is_none_or(|name| raised.plugin == name)
        };
        let mut answers = Vec::new();
        for (name, group) in self.groups.iter().filter(|(_, group)| group.home.is_none()) {
            let raised_there = |entry: &Entry| matches!(&entry.what, What::Message { raised: Some(raised), .. } if asked_for(raised));
            if !group.log.iter().any(raised_there) {
                continue;
            }
            let answering = group
                .log
                .iter()
                .filter(|entry| matches!(&entry.what, What::Message { answering: Some(_), .. }));
            answers.extend(
                answering
                    .filter_map(|entry| self.banner_answer(name, entry.seq))
                    .filter(|answer| asked_for(&answer.raised)),
            );
        }
        answers
    }

    /// Reaches whoever a message just appended as `seq` is for, on this machine, and says which
    /// machines to tell of it.
    #[allow(clippy::too_many_arguments)]
    fn posted(
        &mut self,
        author: &str,
        group: &str,
        seq: u64,
        rings: Rings,
        urgent: bool,
        from: Option<&str>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Posted {
        let targets = match rings {
            Rings::Whom(addressees) => {
                self.targets(group, &self.groups[group].policy, author, addressees)
            }
            Rings::Nobody => Vec::new(),
        };
        let mut posted = Posted {
            author: author.to_string(),
            group: group.to_string(),
            seq,
            reached: Vec::new(),
            wakes: Vec::new(),
            answered: Vec::new(),
            tell: self.tell(group, seq - 1, from),
            unsaved: None,
            already: false,
        };
        for tell in &mut posted.tell {
            tell.targets = targets
                .iter()
                .filter(|target| {
                    split_machine(target).is_some_and(|(_, machine)| machine == tell.machine)
                })
                .cloned()
                .collect();
        }
        for target in targets {
            // A member on another machine is reached by its own daemon (MIP-4, section 11; Fencil:
            // messaging-across-machines).
            if split_machine(&target).is_some() {
                continue;
            }
            let reach = self.reach_member(&target, group, urgent, &mut posted, presence, now_ms);
            posted.reached.push((target, reach));
        }
        if let Err(Refusal::Store { error }) = self.save() {
            posted.unsaved = Some(error);
        }
        posted
    }

    /// Posts what Zeno has to say in a group, as [`ZENO`], to `to`: that a message waits on
    /// a member who cannot be got to read it. Held to no policy and no guard, since it is not a
    /// member speaking, and only where the group is kept: a replica's home would hold Zeno to
    /// both.
    pub fn post_as_zeno(
        &mut self,
        group: &str,
        to: Vec<String>,
        post: &ZenoPost,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        self.post_as_zeno_about(group, to, None, post, presence, now_ms)
    }

    /// [`Self::post_as_zeno`], saying which pane the post is about.
    fn post_as_zeno_about(
        &mut self,
        group: &str,
        to: Vec<String>,
        about_pane: Option<String>,
        post: &ZenoPost,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        post.check()?;
        if let Some(repeated) = self.zeno_post_saved(post, now_ms)? {
            return Ok(repeated);
        }
        if !self.groups.contains_key(group) {
            return Err(Refusal::NoSuchGroup { group: group.to_string() });
        }
        self.here(group)?;
        // Zeno may post against any group's delivery.
        let policy = self.groups[group].policy.delivery;
        let delivery = PostedDelivery::assigned(post.delivery.unwrap_or(policy), policy);
        let message = What::Message {
            author: ZENO.to_string(),
            to: to.clone(),
            body: post.body.clone(),
            delivery,
            no_reply: post.no_reply,
            answers: post.answers.clone(),
            recommended: post.recommended.clone(),
            answering: None,
            via: None,
            operation: post.operation.as_ref().map(|operation| {
                Box::new(OperationId { id: operation.id.clone(), asked: operation.asked })
            }),
            via_plugin: post.via_plugin.clone(),
            via_pane: None,
            raised: post.raised.clone().map(Box::new),
            about_pane: about_pane.map(Into::into),
            helpers_of: post.helpers_of.as_deref().map(Into::into),
            author_kind: None,
        };
        let seq = self.append(group, message, now_ms)?;
        if let Some(operation) = &post.operation {
            self.operations.posted(operation, group, seq, now_ms);
        }
        let rings = Rings::Whom(to);
        Ok(self.posted(ZENO, group, seq, rings, delivery.is_immediate(), None, presence, now_ms))
    }

    /// An already-saved post can be acknowledged even when the facts that prompted it changed.
    pub fn zeno_post_saved(&self, post: &ZenoPost, now_ms: u64) -> Result<Option<Posted>, Refusal> {
        if let Some(operation) = &post.operation
            && let Some(Repeat::Posted { group, seq }) =
                self.operations.repeat(operation, now_ms)?
        {
            return Ok(Some(Posted::repeated(group, seq)));
        }
        Ok(None)
    }

    /// Posts what Zeno has to say to `to` about `about`, as [`ZENO`]: a helper's parent told
    /// that the helper needs it, or the human told that a parent closed with helpers still
    /// running (MIP-7, sections 4 and 6; Fencil: helper-notices-to-parent-and-escalation,
    /// helpers-close-with-maker). Each is a pane, or the human, made a participant as a
    /// post to it would make it; `about` may be a pane closed since, which never took part, and
    /// is then shown as `called`. `to` may also be somebody on another machine, as this machine
    /// writes them (`claude@lap`, what a `whom` call answers), and the human homed elsewhere is
    /// the one there.
    ///
    /// It goes in the group of exactly the two when they have one, else the one group both are
    /// in, and else the group a post from one to the other would make: so a notice stays out of
    /// a council the two share beside a group of their own, and the reply addressed back lands
    /// where the notice did whenever the two share one group only. A group they share that is
    /// kept on another machine counts too, and is refused here: [`Self::route_tell_as_zeno`]
    /// says where to post it instead. A group made for the notice is kept here.
    pub fn tell_as_zeno(
        &mut self,
        to: &str,
        about: &str,
        called: Option<&str>,
        post: &ZenoPost,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        post.check()?;
        let to = self.party(to, None, presence);
        let about = self.party(about, called, presence);
        let about_pane = self.participants.get(&about).and_then(|about| about.pane.clone());
        self.in_one_append(|service| {
            // A canvas reads nothing, so it is told of where `to` alone reads, not in a group
            // the two would share.
            let group = if service.reads_messages(&about, presence).is_ok() {
                service.group_of_two(&to, &about, presence, now_ms)?
            } else {
                service.alone_with(&to, presence, now_ms)?
            };
            service.post_as_zeno_about(&group, vec![to], about_pane, post, presence, now_ms)
        })
    }

    /// Posts what Zeno has to tell `to` alone, as [`ZENO`]: that a wait it declared is over,
    /// the process it waited on having exited. `to` is a pane, made a participant as a post to it
    /// would make it. It goes in the group `to` alone is in, made for the purpose when there is
    /// none and named as a group of its one member is, so it lands nowhere anybody else reads.
    pub fn tell_alone_as_zeno(
        &mut self,
        to: &str,
        post: &ZenoPost,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        post.check()?;
        let to = self.party(to, None, presence);
        self.in_one_append(|service| {
            let group = service.alone_with(&to, presence, now_ms)?;
            service.post_as_zeno(&group, vec![to], post, presence, now_ms)
        })
    }

    /// Posts what a canvas's page has to say, as the canvas's pane, with [`AuthorKind::Canvas`]
    /// so that no reader takes it for an agent's or the person's. The pane that opened the
    /// canvas bounds where the post may go: with no group named, the group the opener alone is
    /// in, made when there is none, addressed to the opener; with one, a group kept here that
    /// the opener is in, where it rings whom the group's policy rings and is held to the group's
    /// delivery.
    ///
    /// The canvas joins nothing. Nobody is in it to read, so as a member it would hold up every
    /// group it was in, and a group with it in would invite replies it never sees. A group that
    /// is unknown, and one the opener is not in, are refused alike, so a page learns of no group
    /// but its opener's. An opener that is itself a canvas is refused, since it reads nothing.
    pub fn post_from_canvas(
        &mut self,
        post: &CanvasPost<'_>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        check_body(post.body)?;
        let opener = self.party(post.opener, None, presence);
        self.reads_messages(&opener, presence)?;
        let named = match post.group {
            Some(group) => {
                let held = self.groups.get(group).filter(|held| held.members.contains(&opener));
                if held.is_none() {
                    return Err(Refusal::NotAMember {
                        name: opener,
                        group: group.to_string(),
                        permitted: None,
                        joins: false,
                    });
                }
                self.here(group)?;
                Some(group.to_string())
            }
            None => None,
        };
        let author = post.canvas.to_string();
        self.in_one_append(|service| {
            let (group, to, delivery) = if let Some(group) = named {
                let policy = &service.groups[&group].policy;
                let mode = policy.delivery_for(&group, &author, &[], post.delivery)?;
                (group, Vec::new(), PostedDelivery::assigned(mode, policy.delivery))
            } else {
                let group = service.alone_with(&opener, presence, now_ms)?;
                // The canvas's own line to its opener is held to no policy, as Zeno's is.
                let policy = service.groups[&group].policy.delivery;
                let mode = post.delivery.unwrap_or(Delivery::Now);
                (group, vec![opener], PostedDelivery::assigned(mode, policy))
            };
            let message = What::Message {
                author: author.clone(),
                to: to.clone(),
                body: post.body.to_string(),
                delivery,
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
                author_kind: Some(AuthorKind::Canvas),
            };
            let seq = service.append(&group, message, now_ms)?;
            if let Some(callsign) = post.callsign {
                service.called_elsewhere.insert(author.clone(), callsign.to_string());
            }
            let urgent = delivery.is_immediate();
            let rings = Rings::Whom(to);
            Ok(service.posted(&author, &group, seq, rings, urgent, None, presence, now_ms))
        })
    }

    /// The participant Zeno speaks to or of for `name`: the human, here or where it is homed;
    /// somebody on another machine, as they are written; or the one in the pane `name`, made as
    /// an addressed pane's is, or as it was when it closed.
    fn party(&mut self, name: &str, called: Option<&str>, presence: &dyn Presence) -> String {
        if split_machine(name).is_some() {
            return name.to_string();
        }
        if name == HUMAN {
            if let Some(human) = self.human_homed_elsewhere(presence) {
                return human;
            }
            if !self.participants.contains_key(HUMAN) {
                self.make_addressed(HUMAN, presence);
            }
            return HUMAN.to_string();
        }
        if let Some(found) = self.by_pane(name) {
            return found;
        }
        // A participant's own name stands for it: making one for the name would replace it.
        if self.participants.contains_key(name) {
            return name.to_string();
        }
        if !self.make_addressed(name, presence) {
            let mut participant = Participant::named(name);
            participant.pane = Some(name.to_string());
            participant.called = called.map(str::to_string);
            self.participants.insert(name.to_string(), participant);
        }
        name.to_string()
    }

    /// The human as a member is named here, when they are homed on another machine.
    fn human_homed_elsewhere(&self, presence: &dyn Presence) -> Option<String> {
        self.human_elsewhere(presence).map(HumanHome::human)
    }

    /// Where [`Self::tell_as_zeno`] would post, when that is a group the two share that is kept
    /// on another machine: Zeno's notice for its home to post there, as [`Self::route_zeno`]
    /// carries a stall's. Nothing when the notice is posted here. Telling a member of a pair
    /// about the other in a group kept here instead would make a second group for the two,
    /// which every later post between them would have to choose between with `--group`.
    pub fn route_tell_as_zeno(
        &mut self,
        to: &str,
        about: &str,
        called: Option<&str>,
        post: &ZenoPost,
        presence: &dyn Presence,
    ) -> Result<Option<Away>, Refusal> {
        let to = self.party(to, None, presence);
        let about = self.party(about, called, presence);
        match self.shared_by_two(&to, &about) {
            Some(group) => self.route_zeno(&group, &[to], post),
            None => Ok(None),
        }
    }

    /// The member of `group` that `name` means: the human where they are homed, for
    /// [`HUMAN`]; else the member by that name, or the one in the pane of that id.
    pub fn member_meant(
        &self,
        group: &str,
        name: &str,
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        let Some(kept) = self.groups.get(group) else {
            return Err(Refusal::NoSuchGroup { group: group.to_string() });
        };
        if name == HUMAN
            && let Some(human) = self.human_homed_elsewhere(presence)
            && kept.members.contains(&human)
        {
            return Ok(human);
        }
        if kept.members.contains(name) {
            return Ok(name.to_string());
        }
        self.in_pane(name)
            .into_iter()
            .find(|held| kept.members.contains(*held))
            .map(str::to_string)
            .ok_or_else(|| self.addressee_absent(name, group))
    }

    /// The group the two already share that [`Self::tell_as_zeno`] would tell `to` about
    /// `about` in, wherever it is kept; nothing when it would make one. `about` is a pane or a
    /// participant, as there.
    pub fn group_told_in(&self, to: &str, about: &str) -> Option<String> {
        let about = self.by_pane(about).unwrap_or_else(|| about.to_string());
        self.shared_by_two(to, &about)
    }

    /// The group `one` and `other` share that Zeno tells either in about the other: the one of
    /// exactly the two, else the only one both are in, wherever it is kept.
    fn shared_by_two(&self, one: &str, other: &str) -> Option<String> {
        self.shared_by(&[one, other])
    }

    /// The conversation among `everyone`: the group of exactly them, else the only group they
    /// are all in, wherever it is kept.
    fn shared_by(&self, everyone: &[&str]) -> Option<String> {
        let (first, others) = everyone.split_first()?;
        let shared: Vec<String> = self
            .memberships(first)
            .into_iter()
            .filter(|group| others.iter().all(|other| self.groups[group].members.contains(*other)))
            .collect();
        let exactly =
            shared.iter().find(|group| self.groups[*group].members.len() == everyone.len());
        if let Some(exactly) = exactly {
            return Some(exactly.clone());
        }
        match shared.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        }
    }

    /// The group a post `between` these participants goes in (`docs/contracts.md`, section 4.2):
    /// the group of exactly them, else the only group they all share, wherever it is kept, and
    /// else a new group of exactly them, kept here. Each is a participant's name or a pane, made
    /// a participant as an addressed pane is. `author` is none for Zeno's own post.
    fn conversation_between(
        &mut self,
        between: &[String],
        author: Option<&str>,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<String, Refusal> {
        let parties = self.parties(between, presence);
        let everyone: Vec<&str> = parties.iter().map(String::as_str).collect();
        if let Some(group) = self.shared_by(&everyone) {
            return Ok(group);
        }
        // The groups the human makes are made where its cursors are kept.
        if let Some(home) = &self.human_home
            && author == Some(home.human().as_str())
            && parties.contains(&home.human())
        {
            return Err(home.refusal());
        }
        self.make_conversation(&everyone, presence, now_ms)
    }

    /// Posts what Zeno has to say to `to` in the conversation `between` these, made with the
    /// post when they share none.
    pub fn post_between_as_zeno(
        &mut self,
        between: &[String],
        to: &[String],
        post: &ZenoPost,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        self.in_one_append(|service| {
            let group = service.conversation_between(between, None, presence, now_ms)?;
            let to: Result<Vec<String>, Refusal> =
                to.iter().map(|name| service.member_meant(&group, name, presence)).collect();
            service.post_as_zeno(&group, to?, post, presence, now_ms)
        })
    }

    /// The conversation a post `between` these goes in, when they share one already.
    pub fn conversation_shared(
        &mut self,
        between: &[String],
        presence: &dyn Presence,
    ) -> Option<String> {
        let parties = self.parties(between, presence);
        let everyone: Vec<&str> = parties.iter().map(String::as_str).collect();
        self.shared_by(&everyone)
    }

    /// The destination and delivery for a guarded post that names recipients alone. This
    /// looks up the same group as the post without making one.
    pub fn addressed_conversation(
        &mut self,
        caller: &Caller,
        to: &[String],
        presence: &dyn Presence,
    ) -> Result<(Option<String>, Vec<String>, Delivery), Refusal> {
        let author = self.acting(caller, presence)?;
        let to = self.addressees(&author, to, &[], None, presence)?;
        let group = self.shared_group(&author, &to)?;
        let delivery = if let Some(group) = &group {
            self.groups[group].policy.delivery
        } else {
            let everyone: Vec<&str> =
                std::iter::once(author.as_str()).chain(to.iter().map(String::as_str)).collect();
            let name = self.pair_name(&everyone)?;
            self.group_delivery(&name).unwrap_or_else(|| self.group_defaults.resolve(None).delivery)
        };
        Ok((group, to, delivery))
    }

    /// The participant `name` means, as a post `between` takes it.
    pub fn party_named(&mut self, name: &str, presence: &dyn Presence) -> String {
        let explicit_name = self
            .participants
            .get(name)
            .is_some_and(|known| known.pane.as_deref() != Some(name) || alive(known, presence));
        let pane = if explicit_name || name == HUMAN || presence.has_pane(name) {
            None
        } else {
            presence.pane_named(name).filter(|pane| presence.name_of(pane).as_deref() == Some(name))
        };
        self.party(pane.as_deref().unwrap_or(name), None, presence)
    }

    fn parties(&mut self, between: &[String], presence: &dyn Presence) -> Vec<String> {
        let mut parties: Vec<String> = Vec::new();
        for name in between {
            let party = self.party_named(name, presence);
            if !parties.contains(&party) {
                parties.push(party);
            }
        }
        parties
    }

    /// The group Zeno tells `one` about `other` in ([`Self::tell_as_zeno`]), made when
    /// there is none to take.
    fn group_of_two(
        &mut self,
        one: &str,
        other: &str,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<String, Refusal> {
        if let Some(group) = self.shared_by_two(one, other) {
            return Ok(group);
        }
        self.make_conversation(&[one, other], presence, now_ms)
    }

    /// The group `who` alone is in, kept here, made when there is none. Within
    /// [`Self::in_one_append`].
    fn alone_with(
        &mut self,
        who: &str,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<String, Refusal> {
        let own = self
            .memberships(who)
            .into_iter()
            .find(|group| self.groups[group].members.len() == 1 && self.here(group).is_ok());
        match own {
            Some(group) => Ok(group),
            None => self.make_conversation(&[who], presence, now_ms),
        }
    }

    /// Makes the group of exactly `everyone` for Zeno. Within [`Self::in_one_append`]. A
    /// canvas among them is refused: every group Zeno makes for a post is made here, so this
    /// is what keeps a canvas, which reads nothing, out of them all.
    fn make_conversation(
        &mut self,
        everyone: &[&str],
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<String, Refusal> {
        for name in everyone {
            self.reads_messages(name, presence)?;
        }
        let group = self.pair_name(everyone)?;
        let initial = self.group_defaults.resolve(None);
        self.open(&group, ZENO, initial, everyone, now_ms)?;
        Ok(group)
    }

    /// Makes `group` if it is not there and adds `everyone` to it, for the post about to be made.
    /// The store keeps none of it until that post. Within [`Self::in_one_append`].
    fn open(
        &mut self,
        group: &str,
        by: &str,
        initial: Policy,
        everyone: &[&str],
        now_ms: u64,
    ) -> Result<(), Refusal> {
        self.opening = Some(Opening {
            group: group.to_string(),
            made: !self.groups.contains_key(group),
            entries: Vec::new(),
            members: everyone
                .iter()
                .filter_map(|name| self.participants.get(*name).cloned())
                .collect(),
        });
        self.ensure_group(group, by, initial, now_ms)?;
        for name in everyone {
            self.add_member(group, name, now_ms)?;
        }
        Ok(())
    }

    /// Runs `post`, which may make the conversation it posts in. The store keeps the two in one
    /// append, and a post that is not made leaves no conversation behind.
    fn in_one_append<T>(
        &mut self,
        post: impl FnOnce(&mut Self) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let posted = post(self);
        if let Some(opening) = self.opening.take()
            && !opening.entries.is_empty()
        {
            self.undo(opening);
        }
        posted
    }

    fn undo(&mut self, opening: Opening) {
        let Opening { group: name, made, entries, members } = opening;
        for member in members {
            self.participants.insert(member.name.clone(), member);
        }
        if made {
            self.unmake(&name);
        } else if let Some(group) = self.groups.get_mut(&name) {
            group.log.truncate(group.log.len() - entries.len());
            for entry in entries {
                if let What::Joined { who } = entry.what {
                    group.members.remove(&who);
                }
            }
        }
    }

    /// Forgets a group the store has nothing of.
    fn unmake(&mut self, name: &str) {
        if let Some(unmade) = self.groups.remove(name)
            && unmade.after > 0
        {
            self.retired.insert(name.to_string(), unmade.after);
        }
    }

    /// What a program asking again under `operation` asked before, if it did within the
    /// retention period, or the refusal for an id it used for another request.
    pub fn repeat(&self, operation: &Operation, now_ms: u64) -> Result<Option<Repeat>, Refusal> {
        self.operations.repeat(operation, now_ms)
    }

    /// What happened at `seq` in `group`, when it is still in the log.
    pub fn what_at(&self, group: &str, seq: u64) -> Option<&What> {
        let entry = self.groups.get(group)?.log.iter().rev().find(|entry| entry.seq == seq)?;
        Some(&entry.what)
    }

    /// When an agent in `pane` last posted anything, to anybody, in the milliseconds of the
    /// group's home. Only groups it is in are read, so a look at every helper does not read every
    /// conversation kept here.
    pub fn last_post_by(&self, pane: &str) -> Option<u64> {
        let authors = self.in_pane(pane);
        self.groups
            .values()
            .filter(|group| authors.iter().any(|author| group.members.contains(*author)))
            .filter_map(|group| {
                group.log.iter().rev().find_map(|entry| match &entry.what {
                    What::Message { author, .. } if authors.contains(&author.as_str()) => {
                        Some(entry.at_ms)
                    }
                    _ => None,
                })
            })
            .max()
    }

    /// Whether somebody has posted the agent in `pane` a message since `after_ms`, in the
    /// milliseconds of the group's home: one addressed to it, or to nobody in particular in a
    /// group whose policy rings it for that author. Zeno's own notices do not count, nor does
    /// anything the agent posted itself or a message its author wanted no reply to: none asks it
    /// for work.
    pub fn asked_since(&self, pane: &str, after_ms: u64) -> bool {
        let names = self.in_pane(pane);
        self.groups.values().any(|group| {
            let members: Vec<&str> =
                names.iter().copied().filter(|name| group.members.contains(*name)).collect();
            !members.is_empty()
                // Every entry, not those back to the first older one: a host whose clock was set
                // back appends times out of order.
                && group.log.iter().filter(|entry| entry.at_ms > after_ms).any(|entry| {
                    let What::Message { author, no_reply, .. } = &entry.what else {
                        return false;
                    };
                    if *no_reply || is_zeno(author) || names.contains(&author.as_str()) {
                        return false;
                    }
                    members
                        .iter()
                        .any(|name| wakes(&group.log, &group.policy, entry, name).is_some())
                })
        })
    }

    /// A wake that could not be tried, rather than one the participant's wake socket refused: it is
    /// woken by [`Self::wake_again`] or the next message, and not taken for gone.
    pub fn not_tried(&mut self, wake: &Wake) -> Result<(), Refusal> {
        let Some(participant) = self.participants.get_mut(&wake.name) else {
            return Ok(());
        };
        participant.woken.remove(&wake.notice.group);
        participant.rewoken.remove(&wake.notice.group);
        self.save()
    }

    /// What became of the wakes a post returned: a participant whose wake socket would not take one
    /// is gone until it joins again.
    pub fn delivered(&mut self, wake: &Wake, reached: bool) -> Result<(), Refusal> {
        if reached {
            return Ok(());
        }
        let Some(participant) = self.participants.get_mut(&wake.name) else {
            return Ok(());
        };
        // It may have come back from a new session while the wake was out.
        let still_there = match &wake.via {
            Via::WakeSocket(wake_socket) => participant.wake_socket.as_ref() == Some(wake_socket),
            Via::Pane(pane) => participant.pane.as_ref() == Some(pane),
            Via::Human => false,
        };
        if !still_there {
            return Ok(());
        }
        participant.gone = true;
        participant.woken.clear();
        self.save()
    }

    pub fn read(
        &mut self,
        caller: &Caller,
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Read, Refusal> {
        let name = self.identify(caller, presence)?;
        let groups = self.chosen_groups(&name, group).map_err(|refusal| refusal.of(caller))?;
        self.read_groups(name, groups)
    }

    /// Reads `groups` for participant `name`, moving its place in each past what it read.
    fn read_groups(&mut self, name: String, groups: Vec<String>) -> Result<Read, Refusal> {
        let before = self.participants[&name].clone();
        let told_nothing_before = self.told_nothing.get(&name).cloned();
        let mut read = Read { name: name.clone(), groups: Vec::new() };
        let mut emptied = Vec::new();
        for group in groups {
            let (cursor, _) = self.span(&name, &group);
            let head = self.groups[&group].head();
            let entries = self.unread_in(&name, &group);
            let participant = self.participants.get_mut(&name).expect("identified");
            if participant.removed.remove(&group).is_some() {
                emptied.push(group.clone());
            } else {
                // Never back: a replica held empty after a restart is behind what was read of it.
                participant.cursors.insert(group.clone(), head.max(cursor));
            }
            participant.woken.remove(&group);
            participant.rewoken.remove(&group);
            participant.unsent_rings.remove(&group);
            if let Some(silent) = self.told_nothing.get_mut(&name) {
                silent.remove(&group);
            }
            read.groups.push((group, entries));
        }
        // A cursor that moved without being kept would skip these entries after a restart,
        // and the caller is told the read failed, so it must not have moved here either.
        if let Err(refusal) = self.save() {
            match told_nothing_before {
                Some(silent) => self.told_nothing.insert(name.clone(), silent),
                None => self.told_nothing.remove(&name),
            };
            self.participants.insert(name, before);
            return Err(refusal);
        }
        for group in emptied {
            self.drop_unheld_replica(&group);
        }
        Ok(read)
    }

    /// What `name` has not read in `group`: entries past its place, and before its removal when
    /// it was removed, other than its own.
    fn unread_in(&self, name: &str, group: &str) -> Vec<Entry> {
        let (cursor, until) = self.span(name, group);
        self.groups[group]
            .log
            .iter()
            .filter(|entry| entry.seq > cursor && entry.seq < until)
            .filter(|entry| entry.author() != Some(name) && entry.subject() != Some(name))
            .cloned()
            .collect()
    }

    /// Moves the place in `group` of the agent a hook reads for ([`Self::read_for_hook`]) on to
    /// `through`, the last entry its hook handed the model, and never back: what a held read
    /// gave, counted read once the hook has passed it on. Unlike a read, what came after
    /// `through` stays unread, and its wakes stand until the place reaches the newest entry.
    pub fn ack_for_hook(
        &mut self,
        caller: &Caller,
        presence: &dyn Presence,
        group: &str,
        through: u64,
    ) -> Result<Acked, Refusal> {
        let group = self.locate(group)?;
        let Some(name) = self.hook_reader(caller, presence) else {
            let name = caller.pane.clone().unwrap_or_default();
            return Err(self.absent(&name, &group));
        };
        let newest = self.groups[&group].head();
        if through > newest {
            return Err(Refusal::PastNewest { group, through, newest });
        }
        let (place, until) = self.span(&name, &group);
        let unread_after = self.groups[&group].log.iter().any(|entry| {
            entry.seq > through
                && entry.seq < until
                && entry.author() != Some(name.as_str())
                && entry.subject() != Some(name.as_str())
        });
        let unread = self.unread_in(&name, &group);
        let posts: Vec<_> = unread
            .iter()
            .filter(|entry| entry.seq <= through)
            .filter_map(|entry| match &entry.what {
                What::Message { author, to, no_reply, .. } => {
                    Some((author.as_str(), to.as_slice(), *no_reply))
                }
                _ => None,
            })
            .collect();
        let handed_over: Vec<String> =
            posts.iter().map(|(author, _, _)| (*author).to_string()).collect();
        let handed_over_no_reply = crate::stood_down_by(&name, posts);
        let before = self.participants[&name].clone();
        let participant = self.participants.get_mut(&name).expect("found above");
        // A removed member is left what came before its removal, so passing the last of that on
        // ends it; passing on part of it moves its place within it.
        let removed = participant.removed.get_mut(&group);
        let was_removed = removed.is_some();
        let emptied = was_removed && !unread_after;
        let moved = emptied || through > place;
        match removed {
            Some(_) if emptied => {
                participant.removed.remove(&group);
            }
            Some(removed) if moved => removed.read = through,
            None if moved => {
                participant.cursors.insert(group.clone(), through);
            }
            _ => {}
        }
        if through >= newest || emptied {
            participant.woken.remove(&group);
            participant.rewoken.remove(&group);
            participant.unsent_rings.remove(&group);
            if let Some(silent) = self.told_nothing.get_mut(&name) {
                silent.remove(&group);
            }
        }
        if !moved {
            return Ok(Acked {
                group,
                place,
                moved: false,
                handed_over: Vec::new(),
                handed_over_no_reply: Vec::new(),
                reader: name,
            });
        }
        if let Err(refusal) = self.save() {
            self.participants.insert(name, before);
            return Err(refusal);
        }
        if emptied {
            self.drop_unheld_replica(&group);
        }
        Ok(Acked {
            group,
            place: through.max(place),
            moved: true,
            handed_over,
            handed_over_no_reply,
            reader: name,
        })
    }

    /// The group's log, moving nothing.
    pub fn log(&self, group: &str, since: u64) -> Result<Vec<Entry>, Refusal> {
        self.log_page(group, &Page::since(since)).map(|paged| paged.entries)
    }

    /// The page of a group's log that `page` asks for, moving nothing.
    pub fn log_page(&self, group: &str, page: &Page) -> Result<Paged, Refusal> {
        let group = &self.groups[&self.locate(group)?];
        let before = page.before.unwrap_or(u64::MAX);
        let matched: Vec<&Entry> =
            group.log.iter().filter(|entry| entry.seq > page.since && entry.seq < before).collect();
        let newest = page.newest.map_or(matched.len(), |newest| newest as usize);
        let skipped = matched.len().saturating_sub(newest);
        Ok(Paged {
            entries: matched[skipped..].iter().map(|entry| (*entry).clone()).collect(),
            earlier: skipped > 0,
        })
    }

    /// Whether a wait by `name` is registered that a message in `group` answers. With no group, a
    /// message in one yet to be made.
    pub fn is_waiting(&self, name: &str, group: Option<&str>) -> bool {
        self.waiters.get(name).is_some_and(|waiter| match group {
            Some(group) => waiter.hears(group),
            None => waiter.group.is_none(),
        })
    }

    /// Returns at once when the caller has unread messages that would wake it; otherwise
    /// registers a wait that the next such post answers. A newer wait for the same participant
    /// ends the older one, so at most one runs.
    /// Answers at once if the caller has waking messages unread, and otherwise waits for one.
    pub fn wait(
        &mut self,
        caller: &Caller,
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Waited, Refusal> {
        let name = self.identify(caller, presence)?;
        let groups = self.chosen_groups(&name, group).map_err(|refusal| refusal.of(caller))?;
        let ready: Vec<Notice> =
            groups.iter().filter_map(|group| self.notice(&name, group)).collect();
        self.save()?;
        if !ready.is_empty() {
            return Ok(Waited::Ready(ready));
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let only = groups.into_iter().next().filter(|_| group.is_some());
        let waiter = Waiter { ticket, group: only };
        let superseded = self.waiters.insert(name, waiter).map(|older| older.ticket);
        Ok(Waited::Waiting { ticket, superseded })
    }

    /// Whether `name`'s hooks will hand it what it is sent: its pane's hooks read at a tool call
    /// within [`HOOKS_LIVE_MS`], and its agent is not idle (MIP-4, sections 6 and 7; Fencil:
    /// message-hook-delivery-design). While they
    /// will, the host rings nothing for it. An agent idle, or one whose hooks have not read
    /// lately, is rung as any other: the doorbell is what reaches an agent between turns.
    pub fn hooked(&self, name: &str, now_ms: u64, presence: &dyn Presence) -> bool {
        let Some(participant) = self.participants.get(name) else { return false };
        let lately = participant
            .pane
            .as_ref()
            .and_then(|pane| self.hooks_live_until_ms(pane))
            .is_some_and(|until_ms| now_ms < until_ms);
        let idle = matches!(
            presence.activity(participant),
            Some(Activity::Idle | Activity::Waiting | Activity::Blocked)
        );
        lately && !idle
    }

    pub fn hooks_live_until_ms(&self, pane: &str) -> Option<u64> {
        self.fetching_ms.get(pane).map(|fetched_ms| fetched_ms.saturating_add(self.hooks_live_ms))
    }

    /// Notes that `name` was marked woken for `group` and its hooks were left to hand it over, with
    /// nothing telling it: going idle unread, it is rung for it as new ([`Self::went_idle`]).
    ///
    /// A wake queued once the hooks lapsed, and left to them again before it was rung, told the
    /// agent nothing either, so it spends nothing: the group is watched again, for the next lapse.
    pub fn left_to_hooks(&mut self, name: &str, group: &str) {
        self.told_nothing.entry(name.to_string()).or_default().insert(group.to_string());
        if let Some(participant) = self.participants.get_mut(name) {
            participant.rewoken.remove(group);
        }
    }

    /// Wakes `name` as new for each group its hooks were left to hand over, once they no longer
    /// will: its agent is idle or waiting, or no tool call of its has read for [`HOOKS_LIVE_MS`].
    /// Nothing told the agent of those groups, so waiting for a turn to end Working to Idle would
    /// miss one that ends Working to Waiting, or never ends. A group it has read since is not
    /// woken; one still woken by this is rung "still unread" as it goes idle, as any wake is.
    pub fn hooks_lapsed(&mut self, name: &str, presence: &dyn Presence, now_ms: u64) -> Vec<Wake> {
        if !self.told_nothing.contains_key(name) || self.hooked(name, now_ms, presence) {
            return Vec::new();
        }
        let silent = self.told_nothing.remove(name).unwrap_or_default();
        let Some(participant) = self.participants.get(name) else { return Vec::new() };
        let Ok(via) = Self::via(participant, presence) else { return Vec::new() };
        let woken: Vec<String> =
            silent.into_iter().filter(|group| participant.woken.contains(group)).collect();
        woken
            .into_iter()
            .filter_map(|group| self.notice(name, &group))
            .map(|notice| Wake { name: name.to_string(), via: via.clone(), notice })
            .collect()
    }

    /// What a harness hook reads for the agent in the caller's pane: each group holding an unread
    /// message that rings it, whole, or with `at_work_only` at a tool call only those holding one
    /// posted to reach it at work, leaving the rest for the doorbell once the agent is idle. Notes
    /// that the pane's hooks read, so nothing is typed into it while it works
    /// ([`Self::hooked`]), whether or not its agent takes part yet.
    ///
    /// Makes nobody a participant, and reads for nobody but an agent found by its pane or its
    /// wake socket: a session in no group, which is most of them, pays a lookup and reads nothing, and
    /// a pane with no agent found in it is never read for as the human. Such a read names nobody.
    ///
    /// A `held` read moves nothing: the hook moves the place with [`Self::ack_for_hook`] once it
    /// has handed the entries over, so a hook that never does leaves them unread.
    /// Skip a group while its carried message awaits prompt acceptance. Handing the hook a later
    /// entry in that group would also acknowledge the carried message.
    pub fn read_for_hook(
        &mut self,
        caller: &Caller,
        presence: &dyn Presence,
        at_work_only: bool,
        held: bool,
        awaits_acceptance: impl Fn(&str, &Notice) -> bool,
    ) -> Result<Read, Refusal> {
        if let Some(pane) = caller.pane.as_ref().filter(|pane| !pane.is_empty()) {
            self.fetching_ms.insert(pane.clone(), caller.at_ms);
        }
        let Some(name) = self.hook_reader(caller, presence) else {
            return Ok(Read { name: String::new(), groups: Vec::new() });
        };
        let groups: Vec<String> = self
            .chosen_groups(&name, None)?
            .into_iter()
            .filter(|group| {
                self.notice(&name, group).is_some_and(|notice| {
                    (!at_work_only || notice.now_count > 0) && !awaits_acceptance(&name, &notice)
                })
            })
            .collect();
        if groups.is_empty() {
            return Ok(Read { name, groups: Vec::new() });
        }
        if held {
            let groups = groups
                .into_iter()
                .map(|group| {
                    let entries = self.unread_in(&name, &group);
                    (group, entries)
                })
                .collect();
            return Ok(Read { name, groups });
        }
        self.read_groups(name, groups)
    }

    /// The participant a hook reads for: the agent found by the caller's wake socket or its pane, while
    /// its session has not gone.
    fn hook_reader(&self, caller: &Caller, presence: &dyn Presence) -> Option<String> {
        let addressed = self.addressed(caller, presence);
        addressed
            .wake_socket
            .as_ref()
            .and_then(|wake_socket| self.by_wake_socket(wake_socket))
            .or_else(|| addressed.pane.as_deref().and_then(|pane| self.by_pane(pane)))
            .filter(|name| self.participants.get(name).is_some_and(|participant| !participant.gone))
    }

    /// Answers `name`'s wait with a wake the host was holding for its pane, when the wait fits
    /// it: a wait that connected after its agent was seen idle is told there, and nothing is
    /// typed. `None` when no such wait is connected, or nothing is unread any more.
    pub fn hand_to_wait(&mut self, name: &str, wake: &Notice) -> Option<AnsweredWait> {
        if !self.is_waiting(name, Some(&wake.group)) {
            return None;
        }
        let mut notice = self.notice(name, &wake.group)?;
        notice.again = wake.again;
        let waiter = self.waiters.remove(name).expect("looked up above");
        Some(AnsweredWait { ticket: waiter.ticket, name: name.to_string(), notice })
    }

    /// Forgets a wait its caller stopped waiting for.
    pub fn cancel_wait(&mut self, ticket: u64) {
        self.waiters.retain(|_, waiter| waiter.ticket != ticket);
    }

    pub fn who(
        &self,
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Vec<Member>, Refusal> {
        let names: Vec<String> = match group {
            Some(group) => self.groups[&self.locate(group)?].members.iter().cloned().collect(),
            None => self.participants.keys().cloned().collect(),
        };
        Ok(names
            .into_iter()
            .filter(|name| self.reads_messages(name, presence).is_ok())
            .map(|name| {
                let participant = self.participants.get(&name);
                // Its own daemon says, when the host asks it (MIP-4, section 7).
                let liveness = if split_machine(&name).is_some() {
                    Liveness::Unreachable
                } else if name == HUMAN {
                    Liveness::Human
                } else if participant.is_some_and(|participant| alive(participant, presence)) {
                    Liveness::Alive
                } else {
                    Liveness::Gone
                };
                Member {
                    groups: self.memberships(&name),
                    receives_at_work: None,
                    prompt_unreachable: None,
                    state_since_ms: None,
                    wake_socket: participant
                        .and_then(|participant| participant.wake_socket.as_ref())
                        .map(|wake_socket| wake_socket.socket.clone()),
                    pane: participant.and_then(|participant| participant.pane.clone()),
                    activity: participant.and_then(|participant| presence.activity(participant)),
                    unread: Vec::new(),
                    liveness,
                    name,
                }
            })
            .collect())
    }

    // ------------------------------------------------------------------------------------------
    // Groups and their policy (MIP-4, section 8; Fencil: messaging-group-policy-as-data)

    pub fn groups(&self) -> Vec<GroupSummary> {
        self.groups
            .iter()
            .map(|(name, group)| GroupSummary {
                name: name.clone(),
                members: group.members.iter().cloned().collect(),
                policy: group.policy.clone(),
                home: group.home.clone(),
                latest: group.head(),
                held_after: group.after,
            })
            .collect()
    }

    /// A group's log as this machine holds it, named as [`Self::groups`] names it. Reading it
    /// moves nobody's place.
    pub fn entries(&self, group: &str) -> Option<&[Entry]> {
        self.groups.get(group).map(|kept| kept.log.as_slice())
    }

    pub fn group_delivery(&self, group: &str) -> Option<Delivery> {
        self.groups.get(group).map(|kept| kept.policy.delivery)
    }

    /// The group's home can check membership and addressing even for a member whose read cursor
    /// belongs to another daemon.
    pub fn waits_on(&self, group: &str, member: &str, first: u64) -> bool {
        let Some(group) = self.groups.get(group).filter(|group| group.members.contains(member))
        else {
            return false;
        };
        group.log.iter().find(|entry| entry.seq == first).is_some_and(|entry| {
            entry.author().is_some_and(|author| !is_zeno(author))
                && wakes(&group.log, &group.policy, entry, member).is_some()
        })
    }

    /// The policy a group named `group` would start with if it were made now without one.
    pub fn starting_policy(&self, group: &str) -> Policy {
        self.group_defaults.resolve(Some(group))
    }

    /// Whether `group` names a group deleted here and not made again.
    pub fn deleted(&self, group: &str) -> bool {
        !self.groups.contains_key(group) && self.retired.contains_key(group)
    }

    /// A group's policy, while this machine keeps or holds a copy of the group.
    pub fn policy(&self, group: &str) -> Option<&Policy> {
        self.groups.get(group).map(|group| &group.policy)
    }

    /// Makes a group, with `policy` or the default, its members the caller and then `members`,
    /// each read as [`Self::group_members`] reads a name to add. A name that means nobody makes no
    /// group. Zeno, which is nobody's fellow member, makes one of `members` alone.
    #[allow(clippy::too_many_arguments)]
    pub fn group_new(
        &mut self,
        caller: &Caller,
        group: &str,
        policy: Option<Policy>,
        members: &[String],
        found: &[Found],
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Changed, Refusal> {
        check_group(group)?;
        if let Some(policy) = &policy {
            policy.check()?;
        }
        if self.groups.contains_key(group) {
            return Err(Refusal::GroupExists { group: group.to_string() });
        }
        let by_zeno = caller.elsewhere.as_deref() == Some(ZENO);
        let by = if by_zeno { ZENO.to_string() } else { self.identify(caller, presence)? };
        let members = members
            .iter()
            .map(|name| self.addressed_as(name, &by, found, None, None, presence))
            .collect::<Result<Vec<_>, _>>()?;
        // An explicit policy wins over every declaration, and is the creation entry's own, so the
        // group never exists under any other.
        let initial = policy.unwrap_or_else(|| self.group_defaults.resolve(Some(group)));
        // A policy that gives the maker no say would leave it a group it could not add to, leave
        // or change.
        if !by_zeno {
            initial.member(group, &by, Action::Make)?;
        }
        self.ensure_group(group, &by, initial, now_ms)?;
        if !by_zeno {
            self.add_member(group, &by, now_ms)?;
        }
        let mut changed = Changed::by(&by, group, None);
        for name in members {
            if !self.groups[group].members.contains(&name) {
                self.add_member(group, &name, now_ms)?;
                changed.added.push(name);
            }
        }
        changed.tell = self.tell(group, 0, None);
        self.save()?;
        Ok(changed)
    }

    /// Replaces a group's policy but for whether it is paused, which only `pause` and `resume`
    /// change: they forget and make the wakes a pause holds, and a file that leaves `paused` out
    /// would otherwise unpause the group with nobody woken for what it held.
    pub fn group_set(
        &mut self,
        caller: &Caller,
        group: &str,
        policy: Policy,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Changed, Refusal> {
        policy.check()?;
        self.kept(group)?;
        let by = self.acting(caller, presence)?;
        self.permitted(group, &by, Action::SetPolicy)?;
        // As `group_new` refuses for its maker: a policy nobody in the group has a say under
        // leaves a group none of its members can add to, leave or change.
        let kept = &self.groups[group];
        let says = |name: &String| name == ZENO || policy.permits(name);
        if !says(&by) && !kept.members.iter().any(says) {
            return Err(Refusal::NotPermitted {
                name: by,
                group: group.to_string(),
                action: Action::Strand,
                permitted: policy.membership.clone(),
            });
        }
        let after = kept.head();
        let policy = Policy { paused: kept.policy.paused, ..policy };
        let seq = self.set_policy(group, &by, policy, now_ms)?;
        self.save()?;
        let mut changed = Changed::by(&by, group, Some(seq));
        changed.tell = self.tell(group, after, None);
        Ok(changed)
    }

    /// Adds and removes members. Names are read as a post's `--to` reads them, so a pane can
    /// be added before its agent ever joined anything, and `found` holds what other machines
    /// said a name means there, as [`Draft::found`] does.
    #[allow(clippy::too_many_arguments)]
    pub fn group_members(
        &mut self,
        caller: &Caller,
        group: &str,
        add: &[String],
        remove: &[String],
        found: &[Found],
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Changed, Refusal> {
        self.kept(group)?;
        let by = self.acting(caller, presence)?;
        if !add.is_empty() {
            self.permitted(group, &by, Action::Add)?;
        }
        if !remove.is_empty() {
            self.permitted(group, &by, Action::Remove)?;
        }
        let mut changed = Changed::by(&by, group, None);
        let after = self.groups[group].head();
        // Told from before the change too, so the machine of a member removed there lets it go.
        let before = self.tell(group, after, None);
        // Every name is read before anybody is added or removed, so a refusal changes nothing.
        let mut adding = Vec::new();
        for name in add {
            adding.push(self.addressed_as(name, &by, found, Some(group), None, presence)?);
        }
        let mut removing = Vec::new();
        for typed in remove {
            let name = match self.member_named(group, typed)? {
                Some(member) => member,
                None => self.removed_as(group, typed, found, presence)?,
            };
            if !self.groups[group].members.contains(&name) && !adding.contains(&name) {
                return Err(Refusal::NotAMember {
                    name: typed.clone(),
                    group: group.to_string(),
                    permitted: None,
                    joins: false,
                });
            }
            removing.push(name);
        }
        for name in adding {
            if !self.groups[group].members.contains(&name) {
                self.add_member(group, &name, now_ms)?;
                changed.added.push(name);
            }
        }
        for name in removing {
            if !self.groups[group].members.contains(&name) {
                continue;
            }
            self.dismiss(group, &name, now_ms)?;
            let kept_to_it = self
                .waiters
                .get(&name)
                .is_some_and(|waiter| waiter.group.as_deref() == Some(group));
            if kept_to_it && let Some(waiter) = self.waiters.remove(&name) {
                changed.ended.push(waiter.ticket);
            }
            changed.removed.push(name);
        }
        let any = !changed.added.is_empty() || !changed.removed.is_empty();
        changed.seq = any.then(|| self.groups[group].head());
        changed.tell = self.tell(group, after, None);
        for told in before {
            if !changed.tell.iter().any(|telling| telling.machine == told.machine) {
                changed.tell.push(told);
            }
        }
        self.save()?;
        Ok(changed)
    }

    /// Pauses a group: its posts are kept and wake nobody but the human until it is resumed.
    /// What its members were woken for and have not read is forgotten, so a ring still waiting
    /// for its pane is not typed while the group is paused, and resuming wakes them afresh.
    pub fn pause(
        &mut self,
        caller: &Caller,
        group: &str,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Changed, Refusal> {
        self.kept(group)?;
        let by = self.acting(caller, presence)?;
        self.permitted(group, &by, Action::Pause)?;
        if self.groups[group].policy.paused {
            return Ok(Changed::by(&by, group, None));
        }
        let seq = self.append(
            group,
            What::Changed { by: by.clone(), change: Change::Paused, policy: None },
            now_ms,
        )?;
        self.groups.get_mut(group).expect("looked up above").policy.paused = true;
        self.forget_wakes(group);
        self.save()?;
        let mut changed = Changed::by(&by, group, Some(seq));
        changed.tell = self.tell(group, seq - 1, None);
        Ok(changed)
    }

    /// Resumes a paused group, and wakes each member once for what it has unread there - the
    /// same wakes a post would have, so the host delivers them the same way.
    pub fn resume(
        &mut self,
        caller: &Caller,
        group: &str,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Result<Posted, Refusal> {
        self.kept(group)?;
        let by = self.acting(caller, presence)?;
        self.permitted(group, &by, Action::Resume)?;
        let mut posted = Posted {
            author: by.clone(),
            group: group.to_string(),
            seq: self.groups[group].head(),
            reached: Vec::new(),
            wakes: Vec::new(),
            answered: Vec::new(),
            tell: Vec::new(),
            unsaved: None,
            already: false,
        };
        if !self.groups[group].policy.paused {
            posted.already = true;
            return Ok(posted);
        }
        posted.seq = self.append(
            group,
            What::Changed { by: by.clone(), change: Change::Resumed, policy: None },
            now_ms,
        )?;
        self.groups.get_mut(group).expect("looked up above").policy.paused = false;
        posted.tell = self.tell(group, posted.seq - 1, None);
        self.wake_resumed(group, &by, &mut posted, presence, now_ms);
        if let Err(Refusal::Store { error }) = self.save() {
            posted.unsaved = Some(error);
        }
        Ok(posted)
    }

    /// Deletes a group kept here, with its log, letting every member go (MIP-4, section 8; Fencil:
    /// messaging-group-policy-as-data).
    /// Nothing unread holds it back: deleting is deliberate, and `log` reads a group first.
    /// The log goes before the saved state does, so a crash between the two leaves a policy
    /// with no log, which a restore drops, rather than a log whose policy went back to the
    /// default. For the same reason a save that fails once the log is gone still answers the
    /// group deleted, so its waits end and the other machines are told.
    pub fn group_delete(
        &mut self,
        caller: &Caller,
        group: &str,
        presence: &dyn Presence,
    ) -> Result<Deleted, Refusal> {
        self.kept(group)?;
        let by = self.acting(caller, presence)?;
        self.permitted(group, &by, Action::Delete)?;
        let record = &self.groups[group];
        let entries = record.log.len() as u64;
        let let_go: Vec<String> = record.members.iter().cloned().collect();
        let forget = self.tell(group, 0, None).into_iter().map(|tell| tell.machine).collect();
        let last = record.head();
        let operated = self.operations.of_group(group, caller.at_ms);
        self.store.retire(group, last, &operated).map_err(|error| Refusal::Store { error })?;
        let ended = self.drop_group(group);
        self.retired.insert(group.to_string(), last);
        let mut deleted =
            Deleted { by, group: group.to_string(), entries, let_go, ended, forget, unsaved: None };
        if let Err(Refusal::Store { error }) = self.save() {
            deleted.unsaved = Some(error);
        }
        Ok(deleted)
    }

    /// Forgets a group and everything this machine's participants held of it: where each had
    /// read to, what each was woken for, and any wait kept to it, whose tickets it returns.
    fn drop_group(&mut self, group: &str) -> Vec<u64> {
        self.groups.remove(group);
        self.unanswered.remove(group);
        self.lately_reached.remove(group);
        for participant in self.participants.values_mut() {
            participant.cursors.remove(group);
            participant.woken.remove(group);
            participant.rewoken.remove(group);
            participant.unsent_rings.remove(group);
            participant.removed.remove(group);
        }
        let waiting: Vec<String> = self
            .waiters
            .iter()
            .filter(|(_, waiter)| waiter.group.as_deref() == Some(group))
            .map(|(name, _)| name.clone())
            .collect();
        waiting
            .into_iter()
            .filter_map(|name| self.waiters.remove(&name))
            .map(|w| w.ticket)
            .collect()
    }

    /// Forgets the replica of `group`, named as `peer` names it, which its home deleted or no
    /// longer keeps. None when nothing here held it.
    pub fn forget_replica(&mut self, peer: &Peer, group: &str) -> Option<Forgot> {
        let key = peer.inward(group);
        if self.groups.get(&key).is_none_or(|kept| kept.home.as_deref() != Some(&peer.name)) {
            return None;
        }
        let human = self.groups[&key].members.contains(HUMAN);
        let ended = self.drop_group(&key);
        let wakes = if human {
            vec![Wake { name: HUMAN.to_string(), via: Via::Human, notice: self.human_notice(&key) }]
        } else {
            Vec::new()
        };
        let unsaved = match self.save() {
            Err(Refusal::Store { error }) => Some(error),
            _ => None,
        };
        Some(Forgot { group: key, ended, wakes, unsaved })
    }

    fn set_policy(
        &mut self,
        group: &str,
        by: &str,
        policy: Policy,
        now_ms: u64,
    ) -> Result<u64, Refusal> {
        let change = What::Changed {
            by: by.to_string(),
            change: Change::SetPolicy,
            policy: Some(Box::new(policy.clone())),
        };
        let seq = self.append(group, change, now_ms)?;
        self.groups.get_mut(group).expect("a group that exists").policy = policy;
        Ok(seq)
    }

    /// Forgets what this machine's members of a paused group were woken for and have not read.
    pub(crate) fn forget_wakes(&mut self, group: &str) {
        let members: Vec<String> = self.groups[group].members.iter().cloned().collect();
        for name in members {
            if let Some(participant) = self.participants.get_mut(&name) {
                participant.woken.remove(group);
                participant.rewoken.remove(group);
            }
        }
    }

    /// Wakes each of this machine's members of a resumed group, but the one who resumed it,
    /// once for what it has unread there.
    pub(crate) fn wake_resumed(
        &mut self,
        group: &str,
        by: &str,
        posted: &mut Posted,
        presence: &dyn Presence,
        now_ms: u64,
    ) {
        let members: Vec<String> = self.groups[group].members.iter().cloned().collect();
        for name in members {
            let here = split_machine(&name).is_none();
            if here && name != by && self.notice(&name, group).is_some() {
                let reach = self.reach(&name, group, posted, presence, now_ms);
                posted.reached.push((name, reach));
            }
        }
    }

    /// A group kept here, which its policy and membership are changed on: a replica's are its
    /// home's to change.
    /// Found by the name every other verb takes, so a bare name that means a replica is
    /// refused as kept elsewhere rather than as no such group.
    fn kept(&self, group: &str) -> Result<&Group, Refusal> {
        let key = self.locate(group)?;
        let kept = &self.groups[&key];
        match &kept.home {
            None => Ok(kept),
            Some(machine) => Err(Refusal::KeptElsewhere { group: key, machine: machine.clone() }),
        }
    }

    /// The member of `group` that `name` means: that member, or else the one on another machine
    /// going by it, which is not a participant here (MIP-4, section 11; Fencil:
    /// messaging-across-machines).
    fn member_named(&self, group: &str, name: &str) -> Result<Option<String>, Refusal> {
        let name = self.own(name);
        let members = &self.groups[group].members;
        if members.contains(name) {
            return Ok(Some(name.to_string()));
        }
        let elsewhere: Vec<String> = members
            .iter()
            .filter(|member| split_machine(member).is_some_and(|(base, _)| base == name))
            .cloned()
            .collect();
        match elsewhere.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(only.clone())),
            _ => Err(Refusal::WhichParticipant { name: name.to_string(), candidates: elsewhere }),
        }
    }

    /// Refuses `name` an action its group's `membership` does not give it. Zeno, which acts for a
    /// plugin, is given every one.
    pub(crate) fn permitted(&self, group: &str, name: &str, action: Action) -> Result<(), Refusal> {
        if name == ZENO {
            return Ok(());
        }
        self.group(group)?.policy.member(group, name, action)
    }

    /// `name` is not in `group`, saying who may add it when the group's policy does not let it
    /// join on its own: then telling it to join would only be refused again.
    pub(crate) fn not_a_member(&self, name: &str, group: &str) -> Refusal {
        let permitted = self
            .groups
            .get(group)
            .map(|kept| &kept.policy)
            .filter(|policy| !policy.permits(name))
            .map(|policy| policy.membership.clone());
        Refusal::NotAMember {
            name: self.shown(name),
            group: group.to_string(),
            permitted,
            joins: false,
        }
    }

    /// `name` is not in `group`, where being let into it is not what the caller wants.
    pub(crate) fn absent(&self, name: &str, group: &str) -> Refusal {
        Refusal::NotAMember {
            name: self.shown(name),
            group: group.to_string(),
            permitted: None,
            joins: false,
        }
    }

    pub(crate) fn addressee_absent(&self, name: &str, group: &str) -> Refusal {
        Refusal::AddresseeNotInGroup { name: self.shown(name), group: group.to_string() }
    }

    fn shown(&self, name: &str) -> String {
        self.callsign_of(name).unwrap_or(name).to_string()
    }

    /// Who `name`, which is no member's name, means as somebody to take out of `group`: the agent
    /// in the pane called that, here or on a machine that answered in `found`, as where one is
    /// added, or else the participant it names.
    fn removed_as(
        &self,
        group: &str,
        name: &str,
        found: &[Found],
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        if let Some(pane) = self.pane_called(self.own(name), found, Some(group), presence)? {
            return Ok(self.by_pane(&pane).unwrap_or(pane));
        }
        let members = &self.groups[group].members;
        let elsewhere: Vec<String> = found
            .iter()
            .filter(|each| each.name == name && members.contains(&each.there))
            .map(|each| each.there.clone())
            .collect();
        match elsewhere.as_slice() {
            [] => self
                .lookup_name(name)
                .ok_or_else(|| Refusal::NoSuchParticipant { name: name.to_string() }),
            [only] => Ok(only.clone()),
            _ => Err(Refusal::WhichParticipant { name: name.to_string(), candidates: elsewhere }),
        }
    }

    /// The participant a name means, by its own name or its pane's, without making one.
    fn lookup_name(&self, name: &str) -> Option<String> {
        if self.participants.contains_key(name) {
            return Some(name.to_string());
        }
        self.by_pane(name)
    }

    /// Who a post's `--to` names, each once, and never its author. With a group named, a name
    /// that means several agents means the one of them in that group, since a post to it reaches
    /// only its members.
    pub(crate) fn addressees(
        &mut self,
        author: &str,
        to: &[String],
        found: &[Found],
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Vec<String>, Refusal> {
        let mut addressees: Vec<String> = Vec::new();
        for name in to {
            let name = self.addressed_as(name, author, found, group, group, presence)?;
            if name == author {
                return Err(Refusal::AddressedSelf);
            }
            if !addressees.contains(&name) {
                addressees.push(name);
            }
        }
        Ok(addressees)
    }

    /// The participant `name` means where somebody is addressed, by a pane's name as by its id.
    /// `prefer` is a group whose member the name means when it means several agents.
    fn addressed_as(
        &mut self,
        name: &str,
        author: &str,
        found: &[Found],
        group: Option<&str>,
        prefer: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        let addressee = self.resolve_addressee(name, author, found, group, prefer, presence)?;
        self.reads_messages(&addressee.name, presence)?;
        if addressee.unmade {
            self.make_addressed(&addressee.name, presence);
        }
        Ok(addressee.name)
    }

    /// Refuses `name` as somebody to post to or add to a group when its pane is a canvas.
    pub(crate) fn reads_messages(
        &self,
        name: &str,
        presence: &dyn Presence,
    ) -> Result<(), Refusal> {
        let pane = self.participants.get(name).and_then(|known| known.pane.as_deref());
        let pane = pane.unwrap_or(name);
        if presence.canvas(pane) {
            let name = presence.name_of(pane).unwrap_or_else(|| pane.to_string());
            return Err(Refusal::AddressedCanvas { name });
        }
        Ok(())
    }

    /// [`Self::addressed_as`], changing nothing: the participant it would make is said to be
    /// unmade instead.
    fn resolve_addressee(
        &self,
        name: &str,
        author: &str,
        found: &[Found],
        group: Option<&str>,
        prefer: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Addressee, Refusal> {
        // A pane's name is matched before the syntax of a participant's name is asked of it:
        // somebody may have named a pane `🤖 A`, or `invoice@far` on the machine called `far`,
        // which is matched as typed before this machine's name is taken off it. The human and
        // a pane's id come first even so: `@human@far` and `p2@far` are not a label's to take.
        let own = self.own(name);
        let first = if self.is_address(own, presence) { own } else { name };
        let mut pane = self.pane_called(first, found, prefer, presence)?;
        if pane.is_none() && first != own {
            pane = self.pane_called(own, found, prefer, presence)?;
        }
        if pane.is_none() {
            check_addressee(name).map_err(|bad| {
                renamed(name, presence).or_else(|| titled(name, presence)).unwrap_or(bad)
            })?;
        }
        self.addressee(pane.as_deref().unwrap_or(name), author, found, group, presence)
    }

    /// The pane here that `typed` is the name of, read as a pane is everywhere
    /// (`zeno_core::pane_address`): an id goes on as typed, whatever a pane is called, and a
    /// name that means somebody else as well - a participant who joined by that name, or
    /// whoever another machine said it means in `found` - is refused, naming each, rather than
    /// reaching whichever is nearest. Nothing, when no pane here goes by `typed`.
    ///
    /// Of those, the one member of `prefer` is meant instead, and named by what reaches it,
    /// which need not be a pane. Nobody else could be sent a post to that group.
    ///
    /// The refusal names each by what reaches it alone, never by `typed` again: a pane here, and
    /// a participant whose pane is open, by the pane's id, and an agent on another machine as
    /// `found` writes it. A participant with no open pane has nothing but the name, so it is
    /// refused as shadowed by the pane, which can be renamed.
    ///
    /// A participant who joined by that name counts only while it could still read a post: while
    /// it is alive, or its pane is still open. One whose session has gone with its pane can
    /// never come back while this pane goes by the name, since joining by a name another pane
    /// goes by is refused, so the pane is the only agent the name can reach.
    pub(crate) fn pane_called(
        &self,
        typed: &str,
        found: &[Found],
        prefer: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Option<String>, Refusal> {
        /// An agent `typed` could mean: the participant it is, and what reaches it alone, if
        /// anything does.
        struct Meaning {
            participant: String,
            reached_by: Option<String>,
        }

        if self.is_address(typed, presence) {
            return Ok(None);
        }
        let Some(pane) = presence.pane_named(typed) else {
            let named = presence.panes_named(typed);
            if named.len() > 1 {
                let candidates = named
                    .iter()
                    .map(|pane| presence.name_of(pane).unwrap_or(pane.clone()))
                    .collect();
                return Err(Refusal::WhichParticipant { name: typed.to_string(), candidates });
            }
            return Ok(None);
        };
        let holder = self.by_pane(&pane).unwrap_or_else(|| pane.clone());
        let mut meanings = vec![Meaning { participant: holder.clone(), reached_by: Some(pane) }];
        if let Some(known) = self.participants.get(typed).filter(|_| typed != holder) {
            let open = known.pane.clone().filter(|theirs| presence.has_pane(theirs));
            if open.is_some() || alive(known, presence) {
                meanings.push(Meaning { participant: typed.to_string(), reached_by: open });
            }
        }
        meanings.extend(found.iter().filter(|each| each.name == typed).map(|each| Meaning {
            participant: each.there.clone(),
            reached_by: Some(each.there.clone()),
        }));
        if let [only] = meanings.as_slice() {
            return Ok(only.reached_by.clone());
        }
        if let Some(members) = prefer.and_then(|group| self.groups.get(group)).map(|g| &g.members)
            && let [member] = meanings
                .iter()
                .filter(|meaning| members.contains(&meaning.participant))
                .collect::<Vec<_>>()
                .as_slice()
        {
            let reached_by = member.reached_by.as_ref().unwrap_or(&member.participant);
            return Ok(Some(reached_by.clone()));
        }
        let name = typed.to_string();
        let candidates = meanings.iter().filter_map(|meaning| meaning.reached_by.clone()).collect();
        if meanings.iter().any(|meaning| meaning.reached_by.is_none()) {
            return Err(Refusal::Shadowed { name, candidates });
        }
        Err(Refusal::WhichParticipant { name, candidates })
    }

    /// The participant `name` means in a post's `--to`: the one holding the pane of that name,
    /// whatever it calls itself; else a member of the group named, or of the author's groups, by
    /// exactly that name, or the one on another machine by that name, so `critic` reaches
    /// `critic@devenv` (MIP-4, section 11; Fencil: messaging-across-machines); else a participant
    /// by that name; else, for a pane
    /// here, a participant still to be made for it, named after the pane, which is what lets a
    /// post reach an agent that never joined (MIP-4, section 3; Fencil:
    /// messaging-participant-identity-and-panes). The human is made on first
    /// address too. Else the one another machine said the name means, in `found`.
    fn addressee(
        &self,
        name: &str,
        author: &str,
        found: &[Found],
        group: Option<&str>,
        presence: &dyn Presence,
    ) -> Result<Addressee, Refusal> {
        let asked = name;
        let name = self.own(name);
        let find_elsewhere = || {
            let found: Vec<String> = found
                .iter()
                .filter(|each| each.name == asked || each.name == name)
                .map(|each| each.there.clone())
                .collect();
            match found.as_slice() {
                [] => Err(renamed(name, presence)
                    .unwrap_or_else(|| Refusal::NoSuchParticipant { name: asked.to_string() })),
                [only] => Ok(Addressee::made(only.clone())),
                _ => Err(Refusal::WhichParticipant { name: name.to_string(), candidates: found }),
            }
        };
        if name == HUMAN
            && let Some(home) = self.human_elsewhere(presence)
        {
            return Ok(Addressee::made(home.human()));
        }
        // Before any name: a participant named after a pane that it no longer holds is what an
        // agent that renamed itself left behind, and the pane means whoever is in it now.
        if let Some(holder) = self.by_pane(name) {
            // Group history keeps the holder even after the pane stops being an address.
            return if presence.has_pane(name) {
                Ok(Addressee::made(holder))
            } else {
                find_elsewhere()
            };
        }
        let scope: Vec<String> = match group {
            Some(group) => vec![group.to_string()],
            None => self.memberships(author),
        };
        let members: BTreeSet<&String> =
            scope.iter().flat_map(|group| &self.groups[group].members).collect();
        if members.contains(&name.to_string()) {
            return Ok(Addressee::made(name.to_string()));
        }
        let elsewhere: Vec<String> = members
            .iter()
            .filter(|member| split_machine(member).is_some_and(|(base, _)| base == name))
            .map(|member| (*member).clone())
            .collect();
        match elsewhere.as_slice() {
            [] => {}
            [only] => return Ok(Addressee::made(only.clone())),
            _ => {
                return Err(Refusal::WhichParticipant {
                    name: name.to_string(),
                    candidates: elsewhere,
                });
            }
        }
        if self.participants.contains_key(name) {
            return Ok(Addressee::made(name.to_string()));
        }
        if self.may_make_addressed(name, presence) {
            return Ok(Addressee { name: name.to_string(), unmade: true });
        }
        find_elsewhere()
    }

    /// Makes the participant a name means when it is not one yet: the human, where it is homed,
    /// or an agent that may start in the pane of that name. Says whether it did.
    pub(crate) fn make_addressed(&mut self, name: &str, presence: &dyn Presence) -> bool {
        if !self.may_make_addressed(name, presence) {
            return false;
        }
        let mut participant = Participant::named(name);
        if name != HUMAN {
            participant.pane = Some(name.to_string());
            participant.called = presence.name_of(name);
        }
        self.participants.insert(name.to_string(), participant);
        true
    }

    /// Whether `name` is the human or a pane's id, here or as a participant known by its pane,
    /// which no pane's name can stand for.
    fn is_address(&self, name: &str, presence: &dyn Presence) -> bool {
        name == HUMAN
            || presence.has_pane(name)
            || self.participants.get(name).is_some_and(|known| known.pane.as_deref() == Some(name))
    }

    fn may_make_addressed(&self, name: &str, presence: &dyn Presence) -> bool {
        let human = name == HUMAN && self.human_elsewhere(presence).is_none();
        human || presence.has_pane(name)
    }

    /// The participants here who took a name for themselves, rather than being their panes',
    /// by that name: no pane should be drawn one, nor given one while its participant is live,
    /// or a post to it would mean two agents.
    pub fn joined(&self) -> BTreeMap<String, Participant> {
        self.participants
            .values()
            .filter(|known| known.pane.as_deref() != Some(known.name.as_str()))
            .filter(|known| known.name != HUMAN && split_machine(&known.name).is_none())
            .map(|known| (known.name.clone(), known.clone()))
            .collect()
    }

    /// What each participant named after its pane is called, refreshed from the panes open now,
    /// for an answer to show it by: `otter` rather than `p29te12q4t`. A pane closed since keeps
    /// the name it last had here, which another pane may go by by now. One on another machine
    /// is called what that machine last said, with the machine: `otter@devenv`.
    pub fn called(&mut self, presence: &dyn Presence) -> BTreeMap<String, String> {
        let mut changed = false;
        for participant in self.participants.values_mut() {
            let Some(pane) = participant.pane.as_deref().filter(|pane| *pane == participant.name)
            else {
                continue;
            };
            if let Some(now) = presence.name_of(pane)
                && participant.called.as_ref() != Some(&now)
            {
                participant.called = Some(now);
                changed = true;
            }
        }
        if changed {
            // Only a name to show by: one not written down is refreshed at the next request.
            let _ = self.save();
        }
        let named_after_panes =
            self.participants.values().filter(|participant| participant.is_named_after_its_pane());
        let here = named_after_panes.filter_map(|participant| {
            let called = participant.called.as_ref()?;
            (called != &participant.name).then(|| (participant.name.clone(), called.clone()))
        });
        here.chain(self.called_elsewhere.clone()).collect()
    }

    /// The callsign a participant named after its pane is shown by: `otter` for one here, and
    /// `otter@devenv` for one on another machine.
    pub fn callsign_of(&self, name: &str) -> Option<&str> {
        match self.participants.get(name) {
            Some(known) if known.pane.as_deref() == Some(name) => known.called.as_deref(),
            Some(_) => None,
            None => self.called_elsewhere.get(name).map(String::as_str),
        }
    }

    /// What each of `names` that is a pane participant here is called, for another machine to
    /// show it by: [`Peer::inward`] there turns `p29te12q4t` and `otter` into its own names.
    /// Asked of the open panes first, since an agent may not have taken part yet. A participant
    /// with a name of its own is shown by that, and its pane's callsign is told by the pane's id,
    /// for when the pane has closed.
    pub fn callsigns_of<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        presence: &dyn Presence,
    ) -> BTreeMap<String, String> {
        names
            .into_iter()
            .filter(|name| split_machine(name).is_none() && *name != HUMAN)
            .map(|name| match self.participants.get(name).and_then(|known| known.pane.as_deref()) {
                Some(pane) => pane,
                None => name,
            })
            .filter_map(|name| {
                let called = presence
                    .name_of(name)
                    .or_else(|| self.callsign_of(name).map(str::to_string))?;
                (called != name).then(|| (name.to_string(), called))
            })
            .collect()
    }

    /// Keeps what `peer` said its pane participants are called ([`Self::callsigns_of`] there).
    /// Only the machine that has a pane says what it is called, so a name `peer` writes as
    /// another machine's is passed over.
    pub fn heard_callsigns(
        &mut self,
        peer: &Peer,
        said: impl IntoIterator<Item = (String, String)>,
    ) {
        let own = |name: &str| check_participant(name).is_ok() && name != HUMAN;
        let mut changed = false;
        for (pane, callsign) in said {
            if !own(&pane) || !own(&callsign) {
                continue;
            }
            let callsign = peer.inward(&callsign);
            let before = self.called_elsewhere.insert(peer.inward(&pane), callsign.clone());
            changed |= before.as_ref() != Some(&callsign);
        }
        if changed {
            // Only a name to show by: one not written down is heard again with the next frame.
            let _ = self.save();
        }
    }

    // ------------------------------------------------------------------------------------------
    // Who is asking

    /// The participant the caller already is, without making one.
    pub(crate) fn lookup(&self, caller: &Caller) -> Option<String> {
        if let Some(name) = &caller.as_name {
            return Some(name.clone());
        }
        if let Some(name) =
            caller.wake_socket.as_ref().and_then(|wake_socket| self.by_wake_socket(wake_socket))
        {
            return Some(name);
        }
        if let Some(name) = caller.pane.as_deref().and_then(|pane| self.by_pane(pane)) {
            return Some(name);
        }
        let agent = caller.wake_socket.is_some() || caller.pane.is_some();
        (!agent).then(|| HUMAN.to_string())
    }

    /// The participant whose session a post by the human came through, when that is an agent:
    /// the agent in the caller's pane, or the session holding the caller's wake socket. The person's
    /// own posts, from the app, a shell with no agent or a terminal outside Zeno, have none.
    pub fn via_pane(
        &self,
        caller: &Caller,
        author: &str,
        presence: &dyn Presence,
    ) -> Option<String> {
        if !is_human(author) {
            return None;
        }
        let addressed = self.addressed(caller, presence);
        if let Some(pane) = addressed.pane {
            return Some(self.by_pane(&pane).unwrap_or(pane));
        }
        addressed.wake_socket.as_ref().and_then(|wake_socket| self.by_wake_socket(wake_socket))
    }

    fn by_wake_socket(&self, wake_socket: &WakeSocket) -> Option<String> {
        self.participants
            .values()
            .find(|participant| participant.wake_socket.as_ref() == Some(wake_socket))
            .map(|participant| participant.name.clone())
    }

    /// The participant in `pane`. One that took a name there comes before the one named after the
    /// pane, which a store can still hold beside it from when a replay remade a folded pane.
    pub(crate) fn by_pane(&self, pane: &str) -> Option<String> {
        let mut holders = self
            .participants
            .values()
            .filter(|participant| participant.pane.as_deref() == Some(pane));
        let first = holders.next()?;
        let named = std::iter::once(first).chain(holders).find(|holder| holder.name != pane);
        Some(named.unwrap_or(first).name.clone())
    }

    /// The caller as far as its addresses identify it: a pane counts only while detection has
    /// found an agent in it, since a person's own shell in a pane is the human (MIP-4, section 3;
    /// Fencil: human-posts-from-agent-panes).
    pub(crate) fn addressed(&self, caller: &Caller, presence: &dyn Presence) -> Caller {
        let mut caller = caller.clone();
        caller.pane = caller.pane.filter(|pane| presence.agent_in(pane));
        caller.as_name = self.as_name_of(&caller, presence);
        caller
    }

    /// The name the caller asks to act as, unless that names its own pane by id or callsign and
    /// no participant is called it: the agent in a pane is already that pane's participant,
    /// whatever it joined under, so acting as the pane is acting as itself.
    pub fn as_name_of(&self, caller: &Caller, presence: &dyn Presence) -> Option<String> {
        let name = caller.as_name.as_ref()?;
        let own = caller
            .pane
            .as_ref()
            .is_some_and(|pane| name == pane || presence.pane_named(name).as_ref() == Some(pane));
        (!own || self.participants.contains_key(name)).then(|| name.clone())
    }

    /// Protects a live participant's name from another session, for `join --name` and `--as`
    /// alike (Fencil: messaging-participant-identity-and-panes). Joining could replace the live
    /// session's addresses. A script carrying no address may act as an existing participant.
    ///
    /// In the participant's own pane, its pane's agent is the caller, which says nothing about
    /// whether the session that joined from there still runs: a session restarted in a pane
    /// takes back the name the one before it held there, and only another session still running
    /// in the pane, such as an agent nested in it, keeps it.
    ///
    /// A new name is refused too while a pane here other than the caller's goes by it, as its
    /// id, callsign or given name: `--to` that name would then mean two agents, and a client
    /// reading a member by a pane's id would show one agent's posts as the other's. An `--as`
    /// naming the caller's own pane never gets here: [`Self::as_name_of`] reads it as the caller.
    pub(crate) fn may_become(
        &self,
        name: &str,
        caller: &Caller,
        presence: &dyn Presence,
    ) -> Result<(), Refusal> {
        let Some(existing) = self.participants.get(name) else {
            let pane_by_id = presence.has_pane(name).then(|| name.to_string());
            return match pane_by_id.or_else(|| presence.pane_named(name)) {
                Some(pane) if caller.pane.as_ref() != Some(&pane) => {
                    Err(Refusal::NameOfPane { name: name.to_string(), pane })
                }
                _ => Ok(()),
            };
        };
        let in_use = if caller.pane.is_some() && existing.pane == caller.pane {
            !existing.gone
                && existing
                    .wake_socket
                    .as_ref()
                    .filter(|wake_socket| caller.wake_socket.as_ref() != Some(*wake_socket))
                    .is_some_and(|wake_socket| still_running(wake_socket, presence))
        } else {
            let elsewhere = (caller.wake_socket.is_some()
                && existing.wake_socket != caller.wake_socket)
                || (caller.pane.is_some()
                    && existing.pane.is_some()
                    && existing.pane != caller.pane);
            elsewhere && alive(existing, presence)
        };
        if name != HUMAN && in_use {
            let wake_socket =
                existing.wake_socket.as_ref().map(|wake_socket| wake_socket.socket.clone());
            return Err(Refusal::NameInUse { name: name.to_string(), wake_socket });
        }
        Ok(())
    }

    /// The participant the caller is, registering it under a default name if it is new
    /// (MIP-4, section 3; Fencil: messaging-participant-identity-and-panes). Refreshes an agent's
    /// delivery addresses.
    pub(crate) fn identify(
        &mut self,
        caller: &Caller,
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        let (name, _) = self.identify_reporting(caller, presence, None)?;
        Ok(name)
    }

    /// Whether this daemon keeps the human's place in conversations.
    pub fn human_home_is_here(&self) -> bool {
        self.human_home.is_none()
    }

    /// The machine the human is homed on, when it is another.
    pub fn human_home(&self) -> Option<&HumanHome> {
        self.human_home.as_ref()
    }

    /// Keeps the home declared by the app's machine, here or through the peer's introduction.
    pub fn declare_human_home(&mut self, peer: Option<&Peer>) -> Result<(), Refusal> {
        let home = peer
            .map(|peer| HumanHome { machine: peer.name.clone(), calls_us: peer.calls_us.clone() });
        if self.human_home == home {
            return Ok(());
        }
        let before = std::mem::replace(&mut self.human_home, home);
        if let Err(error) = self.save() {
            self.human_home = before;
            return Err(error);
        }
        Ok(())
    }

    /// Where the human is homed when that is elsewhere.
    pub(crate) fn human_elsewhere(&self, presence: &dyn Presence) -> Option<&HumanHome> {
        self.human_home.as_ref().filter(|_| !presence.attended())
    }

    /// Whether anything told to the human from here reaches them now: they are homed here, or on
    /// a machine linked to this one.
    pub fn human_in_reach(&self, presence: &dyn Presence) -> bool {
        self.human_elsewhere(presence).is_none_or(|home| self.linked.contains(&home.machine))
    }

    /// Whether a window can show the human a banner told from here: one attends here, or on the
    /// machine they are homed on.
    pub fn human_can_be_shown(&self, presence: &dyn Presence) -> bool {
        presence.attended()
            || self.human_home.as_ref().is_some_and(|home| presence.attended_at(&home.machine))
    }

    /// Refuses to act as this machine's human where it has none.
    pub(crate) fn human_here(&self, presence: &dyn Presence) -> Result<(), Refusal> {
        self.human_elsewhere(presence).map_or(Ok(()), |home| Err(home.refusal()))
    }

    /// Who acts in a verb that needs no cursor of its own: a post, or a change to a group's
    /// policy or members. [`Self::identify`], but where the human is homed elsewhere a person's
    /// shell is that human, as a member from there is named, and is made no participant here:
    /// its cursors are kept at its home.
    pub(crate) fn acting(
        &mut self,
        caller: &Caller,
        presence: &dyn Presence,
    ) -> Result<String, Refusal> {
        if let Some(name) = &caller.elsewhere {
            return Ok(name.clone());
        }
        let addressed = self.addressed(caller, presence);
        let named = addressed.as_name.clone().or_else(|| self.lookup(&addressed));
        match self.human_elsewhere(presence) {
            Some(home) if named.as_deref() == Some(HUMAN) => Ok(home.human()),
            _ => self.identify(caller, presence),
        }
    }

    /// [`Self::identify`], also saying whether the caller took over a name a gone session held.
    fn identify_reporting(
        &mut self,
        caller: &Caller,
        presence: &dyn Presence,
        joining: Option<&str>,
    ) -> Result<(String, bool), Refusal> {
        if let Some(name) = &caller.elsewhere {
            return Err(Refusal::NotAParticipant { name: Some(name.clone()) });
        }
        let explicitly_named = caller.as_name.is_some();
        let caller = &self.addressed(caller, presence);
        let check_joining = |service: &Self, name: &str| match joining {
            Some(group) => service.may_join_new(group, name),
            None => Ok(()),
        };
        if explicitly_named {
            let name = if let Some(name) = &caller.as_name {
                check_participant(name)?;
                if name == HUMAN {
                    self.human_here(presence)?;
                }
                self.may_become(name, caller, presence)?;
                name.clone()
            } else {
                self.lookup(caller)
                    .or_else(|| caller.pane.clone())
                    .expect("an explicit name resolves to no override only for its own pane")
            };
            check_joining(self, &name)?;
            self.participants.entry(name.clone()).or_insert_with(|| Participant::named(&name));
            return Ok((name, false));
        }
        if let Some(name) = self.lookup(caller) {
            check_joining(self, &name)?;
            if name == HUMAN {
                self.human_here(presence)?;
                self.participants.entry(name.clone()).or_insert_with(|| Participant::named(HUMAN));
            } else {
                self.adopt(&name, caller);
            }
            return Ok((name, false));
        }
        // An agent in a pane is the pane's participant, named after the pane and shown by what
        // the pane is called, so `pane new --name` names it here too. A pane's id is never
        // reused, so whoever held this name before was this pane's.
        if let Some(pane) = &caller.pane {
            check_joining(self, pane)?;
            self.adopt(pane, caller);
            if let Some(participant) = self.participants.get_mut(pane) {
                participant.called = presence.name_of(pane).or(participant.called.take());
            }
            return Ok((pane.clone(), false));
        }
        let base = default_name(caller.directory.as_deref());
        let name = self.free_name(&base, presence);
        check_joining(self, &name)?;
        let took_over = self.participants.contains_key(&name);
        self.adopt(&name, caller);
        Ok((name, took_over))
    }

    /// `base`, or `base-2`, `base-3` and on: the first that nobody alive holds and no open pane
    /// goes by, as its id, callsign or given name, which [`Self::may_become`] would refuse. A
    /// default name held by a participant that is gone is taken over, which is what brings a
    /// resumed session in the same directory back under its old name.
    fn free_name(&self, base: &str, presence: &dyn Presence) -> String {
        let taken = |name: &str| {
            self.participants.get(name).is_some_and(|holder| alive(holder, presence))
                || presence.has_pane(name)
                || presence.pane_named(name).is_some()
        };
        let mut name = base.to_string();
        let mut suffix = 1;
        while taken(&name) {
            suffix += 1;
            name = format!("{base}-{suffix}");
        }
        name
    }

    /// Creates `name` if needed and, unless it is the human, adopts the caller's addresses. An
    /// address belongs to one participant, so any other holding it lets go, and one that is left
    /// holding nothing - a default name the caller has since replaced with its own - goes.
    pub(crate) fn adopt(&mut self, name: &str, caller: &Caller) {
        // Whoever holds the address now, this name or the one it is moving from, knows how its
        // session was first known to speak.
        let wake_socket = caller.wake_socket.as_ref().map(|given| {
            let holding =
                |participant: &Participant| participant.wake_socket.as_ref() == Some(given);
            let held =
                self.participants.get(name).filter(|own| holding(own)).or_else(|| {
                    self.participants.values().find(|participant| holding(participant))
                });
            match held.and_then(|held| held.wake_socket.as_ref()) {
                Some(kept) => kept.kept_for(given),
                None => given.clone(),
            }
        });
        let participant =
            self.participants.entry(name.to_string()).or_insert_with(|| Participant::named(name));
        if name == HUMAN {
            return;
        }
        let moved = replaced(participant.wake_socket.as_ref(), caller.wake_socket.as_ref())
            || replaced(participant.pane.as_ref(), caller.pane.as_ref());
        // A session that takes over a name has been woken for nothing yet, whatever the session
        // before it was told. One that only adds an address - the agent in a pane that was
        // addressed by the pane's name, running its first command - is the one that was woken.
        if moved {
            participant.woken.clear();
            participant.rewoken.clear();
            participant.unsent_rings.clear();
        }
        if wake_socket.is_some() {
            participant.wake_socket = wake_socket;
            participant.gone = false;
        }
        if caller.pane.is_some() {
            participant.pane.clone_from(&caller.pane);
            participant.gone = false;
        }
        let others: Vec<String> = self
            .participants
            .values()
            .filter(|other| other.name != name)
            .filter(|other| {
                (caller.wake_socket.is_some() && other.wake_socket == caller.wake_socket)
                    || (caller.pane.is_some() && other.pane == caller.pane)
            })
            .map(|other| other.name.clone())
            .collect();
        for other in others {
            if self.memberships(&other).is_empty() {
                self.participants.remove(&other);
                continue;
            }
            let Some(other) = self.participants.get_mut(&other) else { continue };
            if caller.wake_socket.is_some() && other.wake_socket == caller.wake_socket {
                other.wake_socket = None;
            }
            if caller.pane.is_some() && other.pane == caller.pane {
                other.pane = None;
            }
        }
    }

    /// The participant a post or `group add` made by naming the caller's pane (MIP-4, section
    /// 3; Fencil: messaging-participant-identity-and-panes): named after the pane and holding it.
    /// Whatever runs in the pane is it, so the agent
    /// there that ran a command first, which gave it its wake socket, is it too. Only another session
    /// still running, such as an agent nested in the pane's own, keeps it.
    pub(crate) fn made_by_address(
        &self,
        caller: &Caller,
        presence: &dyn Presence,
    ) -> Option<String> {
        let pane = caller.pane.as_ref()?;
        let made = self.participants.get(pane)?;
        let another = made
            .wake_socket
            .as_ref()
            .filter(|wake_socket| caller.wake_socket.as_ref() != Some(*wake_socket));
        let theirs = another.is_some_and(|wake_socket| still_running(wake_socket, presence));
        (made.pane.as_ref() == Some(pane) && !theirs).then(|| pane.clone())
    }

    /// Folds `from` into `into`: its groups, where it had read to, and what it was woken for.
    /// An agent addressed by its pane that then joins under a name of its own is one agent, and
    /// the brief it was rung for must be readable under that name.
    ///
    /// In a group kept here the fold is `from` leaving and `into` joining in the log, since a
    /// restart reads members back from the log; `into` keeps `from`'s place rather than starting
    /// at its join. No policy is asked: the group's membership already held this agent. A group
    /// kept elsewhere is changed by its home, which is asked to put `into` in `from`'s place,
    /// and the replica follows when the home answers. What to send is kept for the host in
    /// [`Self::take_folded`].
    ///
    /// A log cannot take an entry back, so a store error partway is made safe step by step
    /// instead: each group is folded with its place carried before the next, every entry
    /// appended is kept to be sent on, and `from` goes only once every group has been folded. A
    /// fold that stops leaves the groups before it under `into` and the rest under `from`, each
    /// with its place.
    pub(crate) fn absorb(&mut self, into: &str, from: &str, at_ms: u64) -> Result<(), Refusal> {
        if !self.participants.contains_key(from) {
            return Ok(());
        }
        for group in self.memberships(from) {
            if let Some(machine) = self.groups[&group].home.clone() {
                let call = Call::Join {
                    name: into.to_string(),
                    group: base(&group),
                    head: self.head_of(&group),
                    was: Some(from.to_string()),
                };
                self.folded.away.push(Away { machine, call });
                if let Some(into) = self.participants.get_mut(into) {
                    into.folds_owed.insert(group.clone(), from.to_string());
                }
            } else {
                let after = self.groups[&group].head();
                let folded = self.fold_here(&group, into, from, at_ms);
                if self.groups[&group].head() > after {
                    let tell = self.tell(&group, after, None);
                    self.folded.tell.extend(tell);
                }
                folded?;
            }
            self.carry_place(&group, into, from);
        }
        self.waiters.remove(from);
        let Some(from) = self.participants.remove(from) else { return Ok(()) };
        let Some(into) = self.participants.get_mut(into) else { return Ok(()) };
        for (group, cursor) in from.cursors {
            into.cursors.entry(group).or_insert(cursor);
        }
        into.woken.extend(from.woken);
        into.rewoken.extend(from.rewoken);
        for (group, removed) in from.removed {
            into.removed.entry(group).or_insert(removed);
        }
        for (group, pane) in from.folds_owed {
            into.folds_owed.entry(group).or_insert(pane);
        }
        Ok(())
    }

    /// `from` leaving a group kept here and `into` joining it, in the log.
    fn fold_here(
        &mut self,
        group: &str,
        into: &str,
        from: &str,
        at_ms: u64,
    ) -> Result<(), Refusal> {
        self.append(group, What::Left { who: from.to_string() }, at_ms)?;
        if !self.groups[group].members.contains(into) {
            self.append(group, What::Joined { who: into.to_string() }, at_ms)?;
        }
        Ok(())
    }

    /// Hands `from`'s place in `group` to `into`: where it had read to, and what it was woken for.
    fn carry_place(&mut self, group: &str, into: &str, from: &str) {
        let Some(from) = self.participants.get_mut(from) else { return };
        let cursor = from.cursors.remove(group);
        let woken = from.woken.remove(group);
        let rewoken = from.rewoken.remove(group);
        let unsent = from.unsent_rings.remove(group);
        let Some(into) = self.participants.get_mut(into) else { return };
        if let Some(cursor) = cursor {
            into.cursors.entry(group.to_string()).or_insert(cursor);
        }
        if woken {
            into.woken.insert(group.to_string());
        }
        if rewoken {
            into.rewoken.insert(group.to_string());
        }
        if unsent {
            into.unsent_rings.insert(group.to_string());
        }
    }

    /// What a join's fold of a pane into a name has for other machines, once the join has been
    /// answered wherever it went: see [`Folded`].
    pub fn take_folded(&mut self) -> Folded {
        std::mem::take(&mut self.folded)
    }

    // ------------------------------------------------------------------------------------------
    // Groups

    pub(crate) fn group(&self, name: &str) -> Result<&Group, Refusal> {
        self.groups.get(name).ok_or_else(|| Refusal::NoSuchGroup { group: name.to_string() })
    }

    /// The group a name means: a group kept here by that name, or a replica by that exact
    /// name, or else the one replica of a group by that name on another machine, so `review`
    /// finds `review@devenv` when nothing here is called that (MIP-4, section 11; Fencil:
    /// messaging-across-machines).
    pub fn locate(&self, name: &str) -> Result<String, Refusal> {
        let name = self.own(name);
        if self.groups.contains_key(name) {
            return Ok(name.to_string());
        }
        let replicas: Vec<String> = self
            .groups
            .keys()
            .filter(|key| split_machine(key).is_some_and(|(base, _)| base == name))
            .cloned()
            .collect();
        match replicas.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(Refusal::NoSuchGroup { group: name.to_string() }),
            _ => Err(Refusal::WhichGroup { candidates: replicas }),
        }
    }

    /// Refuses a change to a group this machine only holds a replica of: that goes to its home.
    fn here(&self, group: &str) -> Result<(), Refusal> {
        match &self.groups[group].home {
            None => Ok(()),
            Some(machine) => {
                Err(Refusal::Unreachable { group: group.to_string(), machine: machine.clone() })
            }
        }
    }

    pub(crate) fn memberships(&self, name: &str) -> Vec<String> {
        self.groups
            .iter()
            .filter(|(_, group)| group.members.contains(name))
            .map(|(group, _)| group.clone())
            .collect()
    }

    /// The one group named, which the caller must be in, or every group it is in; either way
    /// with the groups it was removed from that still hold something for it to read.
    fn chosen_groups(&self, name: &str, group: Option<&str>) -> Result<Vec<String>, Refusal> {
        let removed = self.participants.get(name).map(|found| &found.removed);
        let Some(group) = group else {
            let mut groups = self.memberships(name);
            let left = removed.into_iter().flat_map(BTreeMap::keys);
            groups.extend(left.filter(|group| self.groups.contains_key(*group)).cloned());
            return Ok(groups);
        };
        let group = self.locate(group)?;
        let left_to_read = removed.is_some_and(|removed| removed.contains_key(&group));
        if !self.groups[&group].members.contains(name) && !left_to_read {
            return Err(self.not_a_member(name, &group));
        }
        Ok(vec![group])
    }

    /// Creates the group if it does not exist, saying whether it did.
    fn ensure_group(
        &mut self,
        name: &str,
        by: &str,
        initial: Policy,
        now_ms: u64,
    ) -> Result<bool, Refusal> {
        if self.groups.contains_key(name) {
            return Ok(false);
        }
        if let Some(existing) = self.groups.keys().find(|other| other.eq_ignore_ascii_case(name)) {
            return Err(Refusal::GroupNameClash {
                group: name.to_string(),
                existing: existing.clone(),
            });
        }
        // A name deleted before numbers on from it. Spelled with other letter case, its log moves
        // to the new spelling first, so that a file system ignoring case keeps the new log under
        // the new name, and a first entry that fails to append leaves the number kept on disk.
        let retired = self.retired.keys().find(|old| old.eq_ignore_ascii_case(name)).cloned();
        let mut after = 0;
        if let Some(old) = retired {
            if old != name {
                self.store.rename(&old, name).map_err(|error| Refusal::Store { error })?;
            }
            after = self.retired.remove(&old).unwrap_or(0);
        }
        // Written whole, whatever it is: a policy read back from fewer fields would take today's
        // default for the rest, and change when that default does.
        let policy = initial;
        let initial_policy = Some(Box::new(policy.clone()));
        let group = Group { policy, members: BTreeSet::new(), log: Vec::new(), home: None, after };
        self.groups.insert(name.to_string(), group);
        let created = What::Created { by: by.to_string(), initial_policy };
        if let Err(refusal) = self.append(name, created, now_ms) {
            self.unmake(name);
            return Err(refusal);
        }
        Ok(true)
    }

    /// Adds a member, whose reading starts from now: history from before it joined is what
    /// `log` is for, and counting it as unread would refuse the newcomer's first post.
    pub(crate) fn add_member(
        &mut self,
        group: &str,
        name: &str,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        if self.groups[group].members.contains(name) {
            return Ok(());
        }
        let seq = self.append(group, What::Joined { who: name.to_string() }, now_ms)?;
        if let Some(participant) = self.participants.get_mut(name) {
            participant.cursors.insert(group.to_string(), seq);
            participant.woken.remove(group);
            participant.rewoken.remove(group);
            participant.unsent_rings.remove(group);
            participant.removed.remove(group);
        }
        Ok(())
    }

    pub(crate) fn remove_member(
        &mut self,
        group: &str,
        name: &str,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        self.append(group, What::Left { who: name.to_string() }, now_ms)?;
        if let Some(participant) = self.participants.get_mut(name) {
            participant.cursors.remove(group);
            participant.woken.remove(group);
            participant.rewoken.remove(group);
            participant.unsent_rings.remove(group);
        }
        Ok(())
    }

    /// Removes a member someone else took out of the group. What others posted that it had not
    /// read yet - the dismissal, typically - stays for it to read, and a wake for it still
    /// stands, so an agent busy when it was dismissed still hears so.
    fn dismiss(&mut self, group: &str, name: &str, now_ms: u64) -> Result<(), Refusal> {
        let read = self.cursor(name, group);
        let kept = self.participants.get(name).map(|participant| {
            (participant.woken.contains(group), participant.rewoken.contains(group))
        });
        self.remove_member(group, name, now_ms)?;
        let at = self.groups[group].head();
        self.leave_unread(name, group, Removed { read, at }, kept.unwrap_or_default());
        Ok(())
    }

    /// Records what `name`, just let go of `group`, may still read there, when anything is
    /// unread, keeping what it had been woken for there.
    pub(crate) fn leave_unread(
        &mut self,
        name: &str,
        group: &str,
        removed: Removed,
        (woken, rewoken): (bool, bool),
    ) {
        if self.unread_by_others(name, group, removed.read, removed.at).next().is_none() {
            return;
        }
        let Some(participant) = self.participants.get_mut(name) else { return };
        participant.removed.insert(group.to_string(), removed);
        if woken {
            participant.woken.insert(group.to_string());
        }
        if rewoken {
            participant.rewoken.insert(group.to_string());
        }
    }

    /// The entries of `group` `name` has still to read, as the seqs they lie strictly between:
    /// after its cursor, or for a group it was removed from, up to its removal too.
    fn span(&self, name: &str, group: &str) -> (u64, u64) {
        let removed = self.participants.get(name).and_then(|found| found.removed.get(group));
        match removed {
            Some(removed) => (removed.read, removed.at),
            None => (self.cursor(name, group), u64::MAX),
        }
    }

    /// Which group a post goes to (MIP-4, section 2; Fencil: messaging-shared-log-and-stale-guard).
    /// `group` is one [`Self::locate`] found.
    pub(crate) fn resolve_group(
        &mut self,
        author: &str,
        addressees: &[String],
        group: Option<&str>,
        delivery: Option<Delivery>,
        now_ms: u64,
    ) -> Result<String, Refusal> {
        if let Some(group) = group {
            self.check_members(group, author, addressees)?;
            return Ok(group.to_string());
        }
        match self.shared_group(author, addressees)? {
            Some(group) => Ok(group),
            None if addressees.is_empty() => Err(Refusal::NoGroup),
            None => {
                // The human's groups are made where its cursors are kept.
                if let Some(home) = &self.human_home
                    && author == home.human()
                {
                    return Err(home.refusal());
                }
                let mut everyone: Vec<&str> = vec![author];
                everyone.extend(addressees.iter().map(String::as_str));
                let group = self.pair_name(&everyone)?;
                let initial = if let Some(kept) = self.groups.get(&group) {
                    kept.policy.delivery_for(&group, author, addressees, delivery)?;
                    kept.policy.clone()
                } else {
                    let initial = self.group_defaults.resolve(None);
                    initial.member(&group, author, Action::Make)?;
                    initial.delivery_for(&group, author, addressees, delivery)?;
                    initial
                };
                self.open(&group, author, initial, &everyone, now_ms)?;
                Ok(group)
            }
        }
    }

    /// The name of the group of exactly `everyone`: [`pair_group`]'s, unless a group here
    /// already goes by it with somebody else in it - the pair of another machine's `critic` and
    /// this one's `builder` is named as this machine's own pair is - and then the first of
    /// `-2`, `-3`, ... that is free. A group by the name holding only some of them is theirs: one
    /// of them left it.
    fn pair_name(&self, everyone: &[&str]) -> Result<String, Refusal> {
        // A participant named after its pane by the pane's callsign, when that is a name a
        // group's may hold: `zeno-integrator+otter` rather than `+p29te12q4t`, wherever the
        // pane is, since [`pair_group`] drops the machine.
        let shown: Vec<&str> = everyone
            .iter()
            .map(|name| {
                self.callsign_of(name)
                    .filter(|called| {
                        let own = split_machine(called).map_or(*called, |(base, _)| base);
                        check_participant(own).is_ok()
                    })
                    .unwrap_or(name)
            })
            .collect();
        let base = pair_group(&shown);
        if check_group(&base).is_err() {
            return Err(Refusal::PairTooLong { group: base });
        }
        let theirs = |name: &str| match self.groups.get(name) {
            Some(group) => group.members.iter().all(|member| everyone.contains(&member.as_str())),
            None => !self.groups.keys().any(|other| other.eq_ignore_ascii_case(name)),
        };
        let mut candidate = base.clone();
        for suffix in 2.. {
            if theirs(&candidate) {
                break;
            }
            candidate = format!("{base}-{suffix}");
        }
        if check_group(&candidate).is_err() {
            return Err(Refusal::PairTooLong { group: candidate });
        }
        Ok(candidate)
    }

    /// Refuses a post to `group` unless its author and every addressee are members.
    pub(crate) fn check_members(
        &self,
        group: &str,
        author: &str,
        addressees: &[String],
    ) -> Result<(), Refusal> {
        let members = &self.group(group)?.members;
        if !members.contains(author) {
            return Err(self.not_a_member(author, group));
        }
        if let Some(outside) = addressees.iter().find(|name| !members.contains(*name)) {
            return Err(self.addressee_absent(outside, group));
        }
        Ok(())
    }

    pub(crate) fn group_has_only(&self, group: &str, author: &str, addressees: &[String]) -> bool {
        self.groups[group]
            .members
            .iter()
            .all(|member| member == author || addressees.contains(member))
    }

    /// The group with exactly the author and addressees. With no addressees, look for the
    /// author's only group.
    pub(crate) fn shared_group(
        &self,
        author: &str,
        addressees: &[String],
    ) -> Result<Option<String>, Refusal> {
        let shared: Vec<String> = self
            .memberships(author)
            .into_iter()
            .filter(|group| {
                let members = &self.groups[group].members;
                addressees.iter().all(|name| members.contains(name))
                    && (addressees.is_empty() || self.group_has_only(group, author, addressees))
            })
            .collect();
        match shared.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some(only.clone())),
            _ => Err(Refusal::WhichGroup { candidates: shared }),
        }
    }

    // ------------------------------------------------------------------------------------------
    // The log, cursors and wakes

    fn append(&mut self, group: &str, what: What, now_ms: u64) -> Result<u64, Refusal> {
        let seq = self.groups[group].head() + 1;
        let entry = Entry { seq, at_ms: now_ms, what };
        match self.opening.as_mut().filter(|opening| opening.group == group) {
            Some(opening) if !matches!(entry.what, What::Message { .. }) => {
                opening.entries.push(entry.clone());
            }
            opening => {
                let mut entries =
                    opening.as_ref().map(|opening| opening.entries.clone()).unwrap_or_default();
                entries.push(entry.clone());
                self.store.append(group, &entries).map_err(|error| Refusal::Store { error })?;
                if let Some(opening) = opening {
                    opening.entries.clear();
                }
            }
        }
        let group = self.groups.get_mut(group).expect("appending to a group that exists");
        match &entry.what {
            What::Joined { who } => {
                group.members.insert(who.clone());
            }
            What::Left { who } => {
                group.members.remove(who);
            }
            _ => {}
        }
        group.log.push(entry);
        Ok(seq)
    }

    pub(crate) fn cursor(&self, name: &str, group: &str) -> u64 {
        self.participants
            .get(name)
            .and_then(|participant| participant.cursors.get(group))
            .copied()
            .unwrap_or(0)
    }

    /// Messages by others after the cursor: what the guard counts. Notices never count, or
    /// every join would make every pending post stale, as it did in council v1. Nor does what
    /// Zeno tells another member: a parent told that its helper is blocked holds nothing the
    /// helper needs to have read before it reports, and counting it refused that report.
    pub(crate) fn unread_from_others(&self, name: &str, group: &str) -> u64 {
        self.unread_after(name, group, self.cursor(name, group))
    }

    /// Holds a reply to its question (MIP-9, section 6; Fencil:
    /// question-offered-answers-and-fill-reply): a message in `group` offering answers,
    /// asked of `author` - not its own, and addressed to `author` when it names anybody - that
    /// offered the answer picked, unless the reply answers in its own words, and that nobody has
    /// answered yet, since a question takes one answer of either kind.
    fn check_answering(
        &self,
        group: &str,
        author: &str,
        via_pane: Option<&str>,
        answering: &Answering,
    ) -> Result<(), Refusal> {
        let question = answering.question;
        let log = &self.groups[group].log;
        let found = log.iter().find_map(|entry| match &entry.what {
            What::Message { author, to, answers, raised, .. }
                if entry.seq == question && !answers.is_empty() =>
            {
                Some((author, to, answers, raised))
            }
            _ => None,
        });
        let Some((asker, to, answers, raised)) = found else {
            return Err(Refusal::NoSuchQuestion { group: group.to_string(), question });
        };
        // A plugin acts on the answer to its banner as the person's own.
        let agent = via_pane.filter(|_| raised.is_some());
        if agent.is_some() || !crate::names::asked_of(asker, to, author) {
            let (name, group) = (agent.unwrap_or(author).to_string(), group.to_string());
            return Err(Refusal::NotAskedOf { name, group, question });
        }
        if !answering.in_words() && !answers.contains(&answering.answer) {
            return Err(Refusal::NotOffered {
                group: group.to_string(),
                question,
                answer: answering.answer.clone(),
                answers: answers.clone(),
            });
        }
        let earlier =
            log.iter().filter(|entry| entry.seq > question).find_map(|entry| match &entry.what {
                What::Message { author, answering: Some(earlier), .. }
                    if earlier.question == question =>
                {
                    Some((author, &earlier.answer))
                }
                _ => None,
            });
        if let Some((by, answer)) = earlier {
            return Err(Refusal::AlreadyAnswered {
                group: group.to_string(),
                question,
                by: by.clone(),
                answer: answer.clone(),
            });
        }
        Ok(())
    }

    fn unread_after(&self, name: &str, group: &str, cursor: u64) -> u64 {
        let count = self
            .unread_by_others(name, group, cursor, u64::MAX)
            .filter(|entry| !is_zeno_telling_another(entry, name))
            .count();
        count as u64
    }

    /// Messages by anybody but `name` that lie strictly between `after` and `before`: what a
    /// removed member keeps to read, Zeno's word to another member included, since every
    /// member may read every message.
    fn unread_by_others(
        &self,
        name: &str,
        group: &str,
        after: u64,
        before: u64,
    ) -> impl Iterator<Item = &Entry> {
        self.groups[group]
            .log
            .iter()
            .filter(move |entry| entry.seq > after && entry.seq < before)
            .filter(move |entry| entry.author().is_some_and(|author| author != name))
    }

    /// Whom a message by `author` wakes: its addressees, or the ring set `policy` gives for its
    /// author (MIP-4, section 5; Fencil: messaging-group-policy-as-data).
    pub(crate) fn targets(
        &self,
        group: &str,
        policy: &Policy,
        author: &str,
        addressees: Vec<String>,
    ) -> Vec<String> {
        if !addressees.is_empty() {
            return addressees;
        }
        let members = &self.groups[group].members;
        members.iter().filter(|member| policy.rings(author, member)).cloned().collect()
    }

    /// The machines other than `except` with a member in `group`, which a new entry there must
    /// reach. None for a replica: only a group's home tells anyone.
    pub(crate) fn tell(&self, group: &str, after: u64, except: Option<&str>) -> Vec<Tell> {
        let group_record = &self.groups[group];
        if group_record.home.is_some() {
            return Vec::new();
        }
        let machines: BTreeSet<&str> = group_record
            .members
            .iter()
            .filter_map(|member| split_machine(member).map(|(_, machine)| machine))
            .filter(|machine| Some(*machine) != except)
            .collect();
        machines
            .into_iter()
            .map(|machine| Tell {
                machine: machine.to_string(),
                group: group.to_string(),
                after,
                targets: Vec::new(),
            })
            .collect()
    }

    /// What to tell `name` about `group`: its unread messages that would wake it, or nothing
    /// when there are none.
    pub(crate) fn notice(&self, name: &str, group: &str) -> Option<Notice> {
        self.notice_under(name, group, &self.groups.get(group)?.policy)
    }

    /// Rebuilds a queued notice for the current batch, including posts that coalesced into it.
    pub fn refresh_notice(&self, name: &str, before: &Notice) -> Option<Notice> {
        let mut notice = self.notice(name, &before.group)?;
        notice.again = before.again;
        if before.now_count == 0 {
            notice.now_count = 0;
        }
        Some(notice)
    }

    /// [`Self::notice`], read under `policy` rather than the group's own.
    fn notice_under(&self, name: &str, group: &str, policy: &Policy) -> Option<Notice> {
        let mut notice: Option<Notice> = None;
        for (entry, addressed) in self.ringing_under(name, group, policy) {
            let What::Message { author, delivery, .. } = &entry.what else { continue };
            let notice = notice.get_or_insert_with(|| Notice {
                group: group.to_string(),
                first: entry.seq,
                last: entry.seq,
                count: 0,
                to_you: 0,
                now_count: 0,
                from: Vec::new(),
                again: false,
            });
            notice.last = entry.seq;
            notice.count += 1;
            notice.to_you += u64::from(addressed);
            notice.now_count += u64::from(delivery.is_immediate());
            // An agent known by its pane is said by the pane's callsign, which `--to` takes too.
            let shown = self.callsign_of(author).map_or_else(|| author.clone(), str::to_string);
            if !notice.from.contains(&shown) {
                notice.from.push(shown);
            }
        }
        notice
    }

    /// The messages in `group` after `name`'s place that would wake it under `policy`, each with
    /// whether it names `name` among its addressees: what a notice counts, and what waits for
    /// the human.
    fn ringing_under<'a>(
        &'a self,
        name: &'a str,
        group: &str,
        policy: &'a Policy,
    ) -> impl Iterator<Item = (&'a Entry, bool)> + 'a {
        let (cursor, until) = self.span(name, group);
        // A paused group wakes nobody but the human, however it would (MIP-4, section 8; Fencil:
        // messaging-group-policy-as-data).
        let log = match self.groups.get(group) {
            Some(kept) if !(policy.paused && name != HUMAN) => kept.log.as_slice(),
            _ => &[],
        };
        log.iter()
            .filter(move |entry| entry.seq > cursor && entry.seq < until)
            .filter(move |entry| !self.about_a_pane_closed_since(entry, name))
            .filter_map(move |entry| {
                wakes(log, policy, entry, name).map(|addressed| (entry, addressed))
            })
    }

    /// Whether `entry` is Zeno's word about a pane that `reader` has asked to close since it
    /// was posted: the reader acted on that pane already, so it is woken for nothing in it.
    fn about_a_pane_closed_since(&self, entry: &Entry, reader: &str) -> bool {
        let What::Message { author, about_pane: Some(pane), .. } = &entry.what else {
            return false;
        };
        is_zeno(author)
            && self.participants.values().any(|participant| {
                participant.pane.as_deref() == Some(&**pane)
                    && participant
                        .closes_asked_at_ms
                        .get(reader)
                        .is_some_and(|asked_at_ms| entry.at_ms <= *asked_at_ms)
            })
    }

    /// Reaches a member a new message is for: as [`Self::reach`] does, unless the group is
    /// paused, which wakes nobody but the human (MIP-4, section 8; Fencil:
    /// messaging-group-policy-as-data).
    pub(crate) fn reach_member(
        &mut self,
        name: &str,
        group: &str,
        urgent: bool,
        posted: &mut Posted,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Reach {
        if self.groups[group].policy.paused && name != HUMAN {
            return Reach::Paused;
        }
        let policy = self.groups[group].policy.clone();
        self.reach_under(name, group, &policy, u64::from(urgent), posted, presence, now_ms)
    }

    /// Wakes `name` for `group` if nothing has since the last time it read.
    pub(crate) fn reach(
        &mut self,
        name: &str,
        group: &str,
        posted: &mut Posted,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Reach {
        let policy = self.groups[group].policy.clone();
        self.reach_under(name, group, &policy, 0, posted, presence, now_ms)
    }

    /// [`Self::reach`], for messages posted under `policy` rather than the group's policy now.
    /// An `urgent` post, one to reach its recipients at once, wakes even a participant woken
    /// already and not since read when every wake it had in the batch waits for it to be idle:
    /// it cannot wait for the turn to end. One woken already by such a post is not woken again,
    /// so a group that delivers at once still wakes once per batch.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reach_under(
        &mut self,
        name: &str,
        group: &str,
        policy: &Policy,
        at_once: u64,
        posted: &mut Posted,
        presence: &dyn Presence,
        now_ms: u64,
    ) -> Reach {
        let urgent = at_once > 0;
        let Some(participant) = self.participants.get(name) else {
            return Reach::Gone;
        };
        if participant.gone {
            return Reach::Gone;
        }
        let Some(notice) = self.notice_under(name, group, policy) else {
            return Reach::Waiting;
        };
        let woken_before = participant.woken.contains(group);
        // The notice counts the `at_once` posts being reached for too: what is left was delivered
        // at once before them, and its wake reached the agent at once already.
        let reached_at_once = notice.now_count > at_once;
        let waiting = self.is_waiting(name, Some(group));
        let hooked = self.hooked(name, now_ms, presence);
        if name == HUMAN {
            posted.wakes.push(Wake {
                name: name.to_string(),
                via: Via::Human,
                notice: notice.clone(),
            });
        }
        let participant = self.participants.get_mut(name).expect("looked up above");
        if waiting {
            let waiter = self.waiters.remove(name).expect("looked up above");
            participant.woken.insert(group.to_string());
            posted.answered.push(AnsweredWait {
                ticket: waiter.ticket,
                name: name.to_string(),
                notice,
            });
            return Reach::Woken;
        }
        // Every message that wakes the human is told to the windows, above, rather than once
        // per batch as an agent is woken: each replaces its group's banner, so the human sees
        // the newest whether or not they read the one before (MIP-4, section 10; MIP-9, section
        // 5; Fencil: messaging-human-participant-and-home, human-window-send-four-outcomes). It is
        // told with no window attending too, so that the next window to attend finds
        // it.
        if name == HUMAN {
            return if presence.attended() { Reach::Woken } else { Reach::Waiting };
        }
        let via = Self::via(participant, presence);
        // Woken already only while something is there to take this too: an agent whose pane
        // closed, or who left it, was woken for nothing it will read (MIP-4, section 7).
        let to_come = participant
            .pane
            .as_ref()
            .is_some_and(|pane| presence.doorbell(pane) == Ringable::AgentToCome);
        // Woken already says it will read this too, which an agent idle in its pane will not: the
        // turn its wake started has ended without reading, or `/new` or `/clear` threw the wake
        // away with its session, and nothing reports that. So a post to it starts a new batch.
        let idle_in_pane = matches!(via, Ok(Via::Pane(_)))
            && matches!(presence.activity(participant), Some(Activity::Idle | Activity::Waiting));
        if participant.woken.contains(group)
            && (!urgent || reached_at_once)
            && via.is_ok()
            && (to_come || presence.alive(participant))
        {
            if !idle_in_pane {
                return Reach::AlreadyWoken;
            }
            participant.rewoken.remove(group);
        }
        // Mid-turn, its next tool call's hook reads what may reach it at work. What it does not
        // read waits for the agent to go idle, when it is rung as new ([`Self::went_idle`]).
        if hooked {
            if woken_before {
                return Reach::AlreadyWoken;
            }
            participant.woken.insert(group.to_string());
            self.left_to_hooks(name, group);
            return Reach::NextToolCall;
        }
        let via = match via {
            Ok(via) => via,
            Err(reach) => {
                if reach == Reach::NoAgent {
                    self.missed.extend(participant.pane.clone());
                }
                return reach;
            }
        };
        let participant = self.participants.get_mut(name).expect("looked up above");
        participant.woken.insert(group.to_string());
        posted.wakes.push(Wake { name: name.to_string(), via, notice });
        Reach::Woken
    }

    /// How to wake a participant. An agent in a pane is rung there even when it has a wake socket
    /// too: a session that bypasses permission prompts holds a wake socket message for a person's
    /// approval (`docs/observations/claude-code-2.1.283.md`), the host cannot tell which
    /// sessions do, and the doorbell's guards make typing into a pane safe (MIP-4, section 6;
    /// Fencil: doorbell-empty-prompt-guard).
    ///
    /// When nothing can, says how the post reached it instead: a pane with no agent, one whose
    /// agent the doorbell cannot read, or nothing at all, so it reads the message when it next
    /// reads.
    fn via(participant: &Participant, presence: &dyn Presence) -> Result<Via, Reach> {
        let doorbell = participant.pane.as_ref().map(|pane| (pane, presence.doorbell(pane)));
        if let Some((pane, doorbell)) = doorbell
            && doorbell.rings()
        {
            return Ok(Via::Pane(pane.clone()));
        }
        if let Some(wake_socket) = &participant.wake_socket {
            return Ok(Via::WakeSocket(wake_socket.clone()));
        }
        Err(match doorbell {
            Some((_, Ringable::NoPrompt)) => Reach::NoDoorbell,
            Some(_) => Reach::NoAgent,
            None => Reach::Waiting,
        })
    }

    /// What waits for this machine's human in `group` now, a count of 0 when nothing does: for
    /// a change other than a message or a read that can move it, since a policy decides which
    /// messages ring the human (MIP-4, sections 8 and 10; Fencil: messaging-group-policy-as-data,
    /// messaging-human-participant-and-home).
    pub fn human_notice(&self, group: &str) -> Notice {
        let member = self.human_is_in(group);
        member.then(|| self.notice(HUMAN, group)).flatten().unwrap_or_else(|| Notice {
            group: group.to_string(),
            first: 0,
            last: 0,
            count: 0,
            to_you: 0,
            now_count: 0,
            from: Vec::new(),
            again: false,
        })
    }

    /// The one message `notice` wakes `name` for, which a wake may show in its own text. None for
    /// a notice of several messages, for a question, whose answers only a read shows, and when
    /// `name` has another message unread before it, one that did not wake it: a wake showing
    /// only this one could not count it read.
    pub fn sole_message(&self, name: &str, notice: &Notice) -> Option<Sole<'_>> {
        if notice.count != 1
            || notice.first != notice.last
            || !self.only_unread_through(name, &notice.group, notice.first)
        {
            return None;
        }
        let kept = self.groups.get(&notice.group)?;
        let entry = kept.log.iter().find(|entry| entry.seq == notice.first)?;
        let What::Message { author, body, answers, answering, via, via_plugin, via_pane, .. } =
            &entry.what
        else {
            return None;
        };
        if author == name || !answers.is_empty() {
            return None;
        }
        let via_pane = via_pane.as_deref().map(|pane| self.callsign_of(pane).unwrap_or(pane));
        Some(Sole {
            author: self.callsign_of(author).unwrap_or(author),
            via: via.as_deref().or(via_plugin.as_deref()).or(via_pane),
            body,
            answering: answering.as_ref().map(|answering| answering.question),
        })
    }

    /// Marks message `seq` in `group` read by `name`, whose harness said it accepted a wake
    /// carrying that message's text, as `name`'s own read would. Only while it is the one message
    /// `name` has not read up to there, since a cursor moved past another would let a post
    /// through the guard over words `name` never saw; and never for a reply to a question, which
    /// is read with the question's number. True when the cursor moved.
    pub fn read_carried(&mut self, name: &str, group: &str, seq: u64) -> Result<bool, Refusal> {
        if !self.only_unread_through(name, group, seq) {
            return Ok(false);
        }
        let carriable = self.groups[group].log.iter().any(|entry| {
            entry.seq == seq
                && matches!(&entry.what, What::Message { answering: None, answers, .. }
                    if answers.is_empty())
        });
        if !carriable {
            return Ok(false);
        }
        let before = self.participants[name].clone();
        let participant = self.participants.get_mut(name).expect("found above");
        participant.cursors.insert(group.to_string(), seq);
        // Still woken for what came after it, which `name` has yet to read.
        if self.notice(name, group).is_none() {
            let participant = self.participants.get_mut(name).expect("found above");
            participant.woken.remove(group);
            participant.rewoken.remove(group);
            participant.unsent_rings.remove(group);
        }
        // As a read does: a cursor that moved without being kept would come back after a restart.
        if let Err(refusal) = self.save() {
            self.participants.insert(name.to_string(), before);
            return Err(refusal);
        }
        Ok(true)
    }

    /// Whether message `seq` is the only message in `group` that `name`, a member still, has not
    /// read up to and including it: what the unread guard would count, so moving `name`'s cursor
    /// to it lets through no post over another message.
    fn only_unread_through(&self, name: &str, group: &str, seq: u64) -> bool {
        let Some(participant) = self.participants.get(name) else { return false };
        if participant.removed.contains_key(group) || !self.groups.contains_key(group) {
            return false;
        }
        let mut unread = self
            .unread_by_others(name, group, self.cursor(name, group), seq + 1)
            .filter(|entry| !is_zeno_telling_another(entry, name))
            .map(|entry| entry.seq);
        unread.next() == Some(seq) && unread.next().is_none()
    }

    /// Each message waiting for this machine's human in `group`: those [`Self::human_notice`]
    /// counts, oldest first.
    pub fn human_waiting(&self, group: &str) -> Vec<Waiting> {
        let Some(kept) = self.groups.get(group).filter(|kept| kept.members.contains(HUMAN)) else {
            return Vec::new();
        };
        self.ringing_under(HUMAN, group, &kept.policy)
            .filter_map(|(entry, addressed)| match &entry.what {
                What::Message { author, delivery, .. } => Some(Waiting {
                    seq: entry.seq,
                    at_ms: entry.at_ms,
                    author: author.clone(),
                    addressed,
                    delivery: *delivery,
                }),
                _ => None,
            })
            .collect()
    }

    /// The questions among what waits for the human in `group` that have their answer already,
    /// oldest first, whoever gave it: the human from somewhere other than this group's
    /// conversation, such as a phone, or another member a question asked of both, before the
    /// human read the group.
    pub fn human_answered(&self, group: &str) -> Vec<u64> {
        let Some(kept) = self.groups.get(group).filter(|kept| kept.members.contains(HUMAN)) else {
            return Vec::new();
        };
        let questions: BTreeSet<u64> = self
            .ringing_under(HUMAN, group, &kept.policy)
            .filter(|(entry, _)| {
                matches!(&entry.what, What::Message { answers, .. } if !answers.is_empty())
            })
            .map(|(entry, _)| entry.seq)
            .collect();
        let Some(first) = questions.first() else { return Vec::new() };
        let answered: BTreeSet<u64> = kept
            .log
            .iter()
            .filter(|entry| entry.seq > *first)
            .filter_map(|entry| match &entry.what {
                What::Message { answering: Some(answering), .. } => Some(answering.question),
                _ => None,
            })
            .filter(|question| questions.contains(question))
            .collect();
        answered.into_iter().collect()
    }

    /// Moves the human's place in `group` on to `through`, the last message a program showed
    /// them, and never back (MIP-10, section 5; Fencil: public-api-outcomes-idempotency-and-ack):
    /// unlike [`Self::read`], what came after it stays
    /// unread, and the wakes for it stand until the human's place reaches the newest message.
    pub fn ack(
        &mut self,
        group: &str,
        through: u64,
        presence: &dyn Presence,
    ) -> Result<Acked, Refusal> {
        self.human_here(presence)?;
        let group = self.locate(group)?;
        let kept = &self.groups[&group];
        if !kept.members.contains(HUMAN) {
            return Err(self.absent(HUMAN, &group));
        }
        let newest = kept.head();
        if through > newest {
            return Err(Refusal::PastNewest { group, through, newest });
        }
        let place = self.cursor(HUMAN, &group);
        if through <= place {
            return Ok(Acked {
                group,
                place,
                moved: false,
                handed_over: Vec::new(),
                handed_over_no_reply: Vec::new(),
                reader: String::new(),
            });
        }
        let before = self.participants.get(HUMAN).cloned();
        let human =
            self.participants.entry(HUMAN.to_string()).or_insert_with(|| Participant::named(HUMAN));
        human.cursors.insert(group.clone(), through);
        if through >= newest {
            human.woken.remove(&group);
            human.rewoken.remove(&group);
        }
        // As a read does: a place that moved without being kept would come back after a restart.
        if let Err(refusal) = self.save() {
            match before {
                Some(before) => self.participants.insert(HUMAN.to_string(), before),
                None => self.participants.remove(HUMAN),
            };
            return Err(refusal);
        }
        Ok(Acked {
            group,
            place: through,
            moved: true,
            handed_over: Vec::new(),
            handed_over_no_reply: Vec::new(),
            reader: String::new(),
        })
    }

    /// The number of the newest entry in `group`'s log.
    pub fn latest(&self, group: &str) -> Option<u64> {
        self.groups.get(group).map(Group::head)
    }

    /// The number of the last entry this machine's human has read in `group`, while they are in
    /// it.
    pub fn human_place(&self, group: &str) -> Option<u64> {
        self.human_is_in(group).then(|| self.cursor(HUMAN, group))
    }

    /// The number of the last entry each member of `group` on this machine has read, the human
    /// included, and never past the newest entry held. A member on another machine is left out:
    /// its own daemon keeps its place.
    pub fn places(&self, group: &str) -> BTreeMap<String, u64> {
        let Some(kept) = self.groups.get(group) else {
            return BTreeMap::new();
        };
        let head = kept.head();
        let read = self.read_through(group).into_iter();
        read.map(|(name, through)| (name, through.min(head))).collect()
    }

    /// How far each member on this machine has read in `group`, which can be past every entry held
    /// here: a replica is empty after a restart until its home sends the log again.
    pub fn read_through(&self, group: &str) -> BTreeMap<String, u64> {
        let Some(kept) = self.groups.get(group) else {
            return BTreeMap::new();
        };
        kept.members
            .iter()
            .filter(|name| split_machine(name).is_none())
            .map(|name| (name.clone(), self.cursor(name, group)))
            .collect()
    }

    /// What waits for the human in each group it is in, a count of 0 where nothing does, for a
    /// host that is starting to tell the windows (MIP-4, section 10; Fencil:
    /// messaging-human-participant-and-home).
    pub fn human_notices(&self) -> Vec<Notice> {
        self.groups
            .iter()
            .filter(|(_, group)| group.members.contains(HUMAN))
            .map(|(name, _)| self.human_notice(name))
            .collect()
    }

    /// The groups this machine's human is in.
    pub fn human_groups(&self) -> BTreeSet<String> {
        self.groups
            .iter()
            .filter(|(_, group)| group.members.contains(HUMAN))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Membership, local pane bindings and peer links that can change a human group's Who answer.
    pub fn human_who_state(&self) -> HumanWhoState {
        let groups: BTreeMap<String, BTreeMap<String, Option<String>>> = self
            .groups
            .iter()
            .filter(|(_, group)| {
                group.members.iter().any(|name| {
                    name == HUMAN || split_machine(name).is_some_and(|(base, _)| base == HUMAN)
                })
            })
            .map(|(name, group)| {
                let members = group
                    .members
                    .iter()
                    .map(|member| {
                        let pane = self
                            .participants
                            .get(member)
                            .and_then(|participant| participant.pane.clone());
                        (member.clone(), pane)
                    })
                    .collect();
                (name.clone(), members)
            })
            .collect();
        let linked = if groups.is_empty() { BTreeSet::new() } else { self.linked.clone() };
        HumanWhoState { groups, linked }
    }

    /// Whether the state a window was told still describes the human's groups.
    pub fn human_who_unchanged(&self, told: &HumanWhoState) -> bool {
        let HumanWhoState { groups, linked } = told;
        let mut groups = groups.iter();
        let mut has_groups = false;
        for (name, group) in &self.groups {
            if !group.members.iter().any(|member| is_human(member)) {
                continue;
            }
            has_groups = true;
            let Some((old_name, old_members)) = groups.next() else { return false };
            if name != old_name || group.members.len() != old_members.len() {
                return false;
            }
            for member in &group.members {
                let pane = self.participants.get(member).and_then(|p| p.pane.as_ref());
                if old_members.get(member).map(Option::as_ref) != Some(pane) {
                    return false;
                }
            }
        }
        groups.next().is_none()
            && if has_groups { self.linked == *linked } else { linked.is_empty() }
    }

    /// Whether this machine's human is in `group`.
    pub fn human_is_in(&self, group: &str) -> bool {
        self.groups.get(group).is_some_and(|kept| kept.members.contains(HUMAN))
    }

    /// A wake for every group an agent in a pane was woken for and has not read: what a host
    /// that is starting cannot tell was rung before it stopped, so it rings them again once the
    /// agent is idle, never mid-turn (the daemon before this one may have typed it already).
    pub fn outstanding(&self) -> Vec<Wake> {
        let mut wakes = Vec::new();
        for participant in self.participants.values() {
            let Some(pane) = &participant.pane else { continue };
            for group in &participant.woken {
                if let Some(mut notice) = self.notice(&participant.name, group) {
                    notice.now_count = 0;
                    let via = Via::Pane(pane.clone());
                    wakes.push(Wake { name: participant.name.clone(), via, notice });
                }
            }
        }
        wakes
    }

    /// A fresh terminal can take a ring the old one left in its prompt.
    pub fn recover_unsent_rings(&mut self) -> Vec<Wake> {
        let mut wakes = Vec::new();
        let pending: Vec<_> = self
            .participants
            .values()
            .filter(|participant| !participant.gone)
            .filter_map(|participant| {
                let pane = participant.pane.as_ref()?.clone();
                Some((participant.name.clone(), pane, participant.unsent_rings.clone()))
            })
            .collect();
        for (name, pane, groups) in pending {
            for group in groups {
                let Some(mut notice) = self.notice(&name, &group) else { continue };
                notice.now_count = 0;
                self.participants.get_mut(&name).expect("known participant").woken.insert(group);
                wakes.push(Wake { name: name.clone(), via: Via::Pane(pane.clone()), notice });
            }
        }
        wakes
    }

    /// Allows later posts to ring again here, and records the unsent wake for a cold restart.
    pub fn unsent_ring(&mut self, name: &str, group: &str) -> Option<String> {
        self.participants.get_mut(name)?.unsent_rings.insert(group.to_string());
        self.unwake(name, group)
    }

    /// Forgets that `name` was woken for `group`: the wake never reached it, so the next post
    /// there wakes it afresh rather than finding it already woken. Returns why the state could
    /// not be saved, when it could not.
    pub fn unwake(&mut self, name: &str, group: &str) -> Option<String> {
        let participant = self.participants.get_mut(name)?;
        participant.woken.remove(group);
        participant.rewoken.remove(group);
        match self.save() {
            Err(Refusal::Store { error }) => Some(error),
            _ => None,
        }
    }

    /// Whether anything in `group` would wake `name` that it has not read: nothing in a paused
    /// group does.
    pub fn unread_for(&self, name: &str, group: &str) -> bool {
        self.notice(name, group).is_some()
    }

    /// Other conversations holding an unread post that would wake `name`.
    pub fn other_unread_groups(&self, name: &str, except: &str) -> Vec<String> {
        self.memberships(name)
            .into_iter()
            .filter(|group| group != except && self.unread_for(name, group))
            .collect()
    }

    /// Whether `group` is paused.
    pub fn is_paused(&self, group: &str) -> bool {
        self.groups.get(group).is_some_and(|kept| kept.policy.paused)
    }

    /// Whether `name` was woken for `group` and has not read it since.
    pub fn woken_for(&self, name: &str, group: &str) -> bool {
        self.participants.get(name).is_some_and(|participant| participant.woken.contains(group))
    }

    /// Participants woken for a group they have not read since, which have not yet been woken
    /// a second time for it, with the pane each is in: whose going idle the host watches for.
    pub fn watched(&self) -> Vec<(String, String)> {
        self.participants
            .values()
            .filter(|participant| {
                participant.woken.iter().any(|group| !participant.rewoken.contains(group))
            })
            .filter_map(|participant| {
                participant.pane.clone().map(|pane| (participant.name.clone(), pane))
            })
            .collect()
    }

    /// Every member in a pane that a message waits on: in each group, the oldest message it has
    /// not read that would wake it, by anybody but Zeno, whose own word about a stall is not
    /// itself something to stall on.
    pub fn holding(&self) -> Vec<Holding> {
        let mut holding = Vec::new();
        for participant in self.participants.values().filter(|participant| !participant.gone) {
            let Some(pane) = &participant.pane else { continue };
            for (group, kept) in &self.groups {
                if !kept.members.contains(&participant.name) {
                    continue;
                }
                let (cursor, until) = self.span(&participant.name, group);
                let waiting: Vec<&Entry> = kept
                    .log
                    .iter()
                    .filter(|entry| entry.seq > cursor && entry.seq < until)
                    .filter(|entry| {
                        entry.author().is_some_and(|author| !is_zeno(author))
                            && wakes(&kept.log, &kept.policy, entry, &participant.name).is_some()
                    })
                    .collect();
                let Some(first) = waiting.first() else { continue };
                let mut authors: Vec<String> = Vec::new();
                for author in waiting.iter().filter_map(|entry| entry.author()) {
                    if !authors.iter().any(|known| known == author) {
                        authors.push(author.to_string());
                    }
                }
                holding.push(Holding {
                    name: participant.name.clone(),
                    pane: pane.clone(),
                    group: group.clone(),
                    first: first.seq,
                    first_at_ms: first.at_ms,
                    authors,
                    woken: participant.woken.contains(group),
                });
            }
        }
        holding
    }

    /// The first directly addressed, unread post by each plugin, for each pane here.
    pub fn plugin_holdings(&self, group: &str) -> Vec<(String, Holding)> {
        let Some(kept) = self.groups.get(group) else { return Vec::new() };
        let mut holding = Vec::new();
        for member in &kept.members {
            if split_machine(member).is_some() {
                continue;
            }
            let Some(participant) = self.participants.get(member) else { continue };
            let Some(pane) = &participant.pane else { continue };
            let (cursor, until) = self.span(member, group);
            let from = kept.log.partition_point(|entry| entry.seq <= cursor);
            let mut plugins = BTreeSet::new();
            for entry in kept.log[from..].iter().take_while(|entry| entry.seq < until) {
                let What::Message { author, to, via_plugin: Some(plugin), .. } = &entry.what else {
                    continue;
                };
                if is_zeno(author) && to.contains(member) && plugins.insert(plugin) {
                    holding.push((
                        plugin.clone(),
                        Holding {
                            name: member.clone(),
                            pane: pane.clone(),
                            group: group.to_string(),
                            first: entry.seq,
                            first_at_ms: entry.at_ms,
                            authors: vec![author.clone()],
                            woken: false,
                        },
                    ));
                }
            }
        }
        holding
    }

    /// `wake` as it would ring now: counted again from what still wakes its participant in its
    /// group, and a wake again if it was one. None when nothing there wakes it any more. A wake
    /// queued before its agent closed the pane a notice of Zeno's was about may otherwise
    /// name only that notice.
    pub fn brought_up_to_date(&self, wake: &Wake) -> Option<Wake> {
        let mut notice = self.notice(&wake.name, &wake.notice.group)?;
        notice.again = wake.notice.again;
        if wake.notice.now_count == 0 {
            notice.now_count = 0;
        }
        Some(Wake { notice, ..wake.clone() })
    }

    /// Wakes `name` for `group` again, whose last wake never landed - its ring ended untaken, or
    /// was [`Self::not_tried`], so it is no longer counted woken - and which still has the group
    /// unread. Not the wake a timer may never send (MIP-4, section 5; Fencil:
    /// messaging-push-wakes-and-coalescing): that one is for an agent
    /// that was reached and went on with something else, and this one is for an agent nothing
    /// reached. Saving is best effort, as for a wake.
    pub fn wake_again(&mut self, name: &str, group: &str, presence: &dyn Presence) -> Option<Wake> {
        let participant = self.participants.get(name)?;
        if participant.woken.contains(group) {
            return None;
        }
        let via = Self::via(participant, presence).ok()?;
        let notice = self.notice(name, group)?;
        self.participants.get_mut(name)?.woken.insert(group.to_string());
        let _ = self.save();
        Some(Wake { name: name.to_string(), via, notice })
    }

    /// The panes whose agents are to be rung once found, for messages no agent there was rung for.
    pub fn missed(&self) -> &BTreeSet<String> {
        &self.missed
    }

    /// Takes up the panes whose agents another daemon owed a wake, as it handed them over. `None`
    /// from one too old to say, and then they are the panes that are not `open` in which somebody
    /// has messages unread. An open pane is left out: the agent that comes to it is found and rung
    /// without being owed. Nothing is saved, since the handoff may yet fail.
    pub fn adopt_missed(&mut self, missed: Option<BTreeSet<String>>, open: impl Fn(&str) -> bool) {
        if let Some(missed) = missed {
            self.missed = missed;
            return;
        }
        let closed: BTreeSet<String> = self
            .participants
            .values()
            .filter_map(|participant| participant.pane.clone())
            .filter(|pane| !open(pane))
            .collect();
        for pane in closed {
            self.owe_the_agent_that_reopens(&pane);
        }
    }

    /// Stops looking for an agent in `panes`: none can be rung in them.
    pub fn forget_missed(&mut self, panes: &[String]) {
        for pane in panes {
            self.missed.remove(pane);
        }
    }

    /// An agent was found in `pane` where none could be rung before: started again after its
    /// own exited, or found after a dialog. Every participant there is woken for each group it
    /// still has unread, whatever it was woken for before, since no wake for it could have landed
    /// while no agent was there; and one taken as gone, because a wake for it went nowhere, is
    /// back. Saving is best effort, as for a wake.
    pub fn agent_found(&mut self, pane: &str, presence: &dyn Presence) -> Vec<Wake> {
        self.missed.remove(pane);
        let mut wakes = Vec::new();
        let names: Vec<String> = self.in_pane(pane).into_iter().map(str::to_string).collect();
        for name in names {
            let groups: Vec<String> = self
                .groups
                .iter()
                .filter(|(_, group)| group.members.contains(&name))
                .map(|(group, _)| group.clone())
                .collect();
            let Some(participant) = self.participants.get_mut(&name) else { continue };
            participant.gone = false;
            let Ok(via) = Self::via(self.participants.get(&name).expect("just found"), presence)
            else {
                continue;
            };
            for group in groups {
                let Some(notice) = self.notice(&name, &group) else { continue };
                let participant = self.participants.get_mut(&name).expect("just found");
                participant.woken.insert(group.clone());
                participant.rewoken.remove(&group);
                wakes.push(Wake { name: name.clone(), via: via.clone(), notice });
            }
        }
        if !wakes.is_empty() {
            let _ = self.save();
        }
        wakes
    }

    /// `name`'s agent went idle. For each group it was woken for and has still not read, wake
    /// it once more, saying so, and never again until it reads (MIP-4, section 5; Fencil:
    /// messaging-push-wakes-and-coalescing): the first
    /// wake may have landed while it was busy with something it then finished. A group it was
    /// marked woken for while its hooks were left to hand it over, and that they did not, is
    /// rung as new: nothing told the agent of it before.
    ///
    /// Also returns why the state could not be saved, when it could not: the wakes stand, and
    /// what is at risk is a second "still unread" after a restart.
    pub fn went_idle(
        &mut self,
        name: &str,
        presence: &dyn Presence,
        now_ms: u64,
        eligible: impl Fn(&str) -> bool,
    ) -> (Vec<Wake>, Option<String>) {
        if self.hooked(name, now_ms, presence) {
            return (Vec::new(), None);
        }
        let Some(participant) = self.participants.get(name) else { return (Vec::new(), None) };
        let Ok(via) = Self::via(participant, presence) else { return (Vec::new(), None) };
        let groups: Vec<String> = participant
            .woken
            .iter()
            .filter(|group| !participant.rewoken.contains(*group) && eligible(group))
            .cloned()
            .collect();
        let mut wakes = Vec::new();
        for group in groups {
            let Some(mut notice) = self.notice(name, &group) else { continue };
            notice.again =
                !self.told_nothing.get_mut(name).is_some_and(|silent| silent.remove(&group));
            if let Some(participant) = self.participants.get_mut(name) {
                participant.rewoken.insert(group);
            }
            wakes.push(Wake { name: name.to_string(), via: via.clone(), notice });
        }
        if self.told_nothing.get(name).is_some_and(BTreeSet::is_empty) {
            self.told_nothing.remove(name);
        }
        let unsaved = match self.save() {
            Err(Refusal::Store { error }) => Some(error),
            _ => None,
        };
        (wakes, unsaved)
    }

    /// Forgets where a program's post was sent, once its group's home has refused it.
    pub fn forget_sending(&mut self, client: &str, id: &str) {
        if self.operations.unsend(client, id) {
            // Unsaved, a restart brings the old request back, which its home refuses again.
            let _ = self.save();
        }
    }

    pub(crate) fn save(&mut self) -> Result<(), Refusal> {
        let saved = self.snapshot();
        if saved == self.kept {
            return Ok(());
        }
        self.store.save(&saved).map_err(|error| Refusal::Store { error })?;
        self.kept = saved;
        Ok(())
    }

    /// [`Self::save`], through a power loss too: see [`Store::save_durably`].
    pub(crate) fn save_durably(&mut self) -> Result<(), Refusal> {
        let saved = self.snapshot();
        self.store.save_durably(&saved).map_err(|error| Refusal::Store { error })?;
        self.kept = saved;
        Ok(())
    }

    fn snapshot(&self) -> Saved {
        Saved {
            participants: self.participants.values().cloned().collect(),
            groups: self
                .groups
                .iter()
                .filter(|(_, group)| group.home.is_none())
                .map(|(name, group)| GroupRecord {
                    name: name.clone(),
                    policy: group.policy.clone(),
                })
                .collect(),
            human_home: self.human_home.clone(),
            called_elsewhere: self.called_elsewhere.clone(),
            sent: self.operations.sent(),
            leaves_owed: self.leaves_owed.iter().cloned().collect(),
        }
    }
}

/// The refusal for a name nothing answers to now, when panes here went by it before: it names
/// each by what it is called now, its callsign and its id, as `zeno_core::pane_address` does.
pub(crate) fn renamed(typed: &str, presence: &dyn Presence) -> Option<Refusal> {
    let once = presence.panes_once_named(typed);
    if once.is_empty() {
        return None;
    }
    let panes = once
        .iter()
        .map(|pane| {
            let callsign = presence.name_of(pane);
            let now = presence.given_name(pane).or_else(|| callsign.clone());
            let now = now.unwrap_or_else(|| pane.clone());
            format!("{now:?} ({}, {pane})", callsign.unwrap_or_else(|| now.clone()))
        })
        .collect();
    Some(Refusal::Renamed { name: typed.to_string(), panes })
}

/// The panes of a [`Refusal::Renamed`] another machine gave, with each id as this machine writes
/// it: `"reef" (otter, p2@devenv)`. The id is last in each, as [`renamed`] writes them.
pub fn renamed_on(panes: Vec<String>, machine: &str) -> Vec<String> {
    panes
        .into_iter()
        .map(|pane| match pane.strip_suffix(')') {
            Some(named) => format!("{named}@{machine})"),
            None => format!("{pane}@{machine}"),
        })
        .collect()
}

/// The participant a name addressed means, and whether addressing it makes it first.
struct Addressee {
    name: String,
    unmade: bool,
}

impl Addressee {
    fn made(name: String) -> Addressee {
        Addressee { name, unmade: false }
    }
}

/// The refusal for a `--to` that is no pane's name and cannot be a participant's, when it is
/// what panes here show as their title: it names those panes, by the id a post can use.
fn titled(typed: &str, presence: &dyn Presence) -> Option<Refusal> {
    let mut panes: Vec<String> = presence
        .titles()
        .into_iter()
        .filter(|(_, title)| title_says(title, typed))
        .map(|(pane, _)| pane)
        .collect();
    if panes.is_empty() {
        return None;
    }
    panes.sort_unstable();
    Some(Refusal::Titled { name: typed.to_string(), panes })
}

/// Refuses a recommendation that is not one of the post's offered answers, a post offering none
/// included.
pub(crate) fn check_recommended(
    answers: &[String],
    recommended: Option<&str>,
) -> Result<(), Refusal> {
    match recommended {
        Some(recommended) if !answers.iter().any(|answer| answer == recommended) => {
            Err(Refusal::RecommendedNotOffered {
                recommended: recommended.to_string(),
                answers: answers.to_vec(),
            })
        }
        _ => Ok(()),
    }
}

/// Each answer a question offers is one button, and a reply names the one it picks by its words.
pub(crate) fn check_answers(answers: &[String]) -> Result<(), Refusal> {
    if answers.len() > MOST_ANSWERS {
        return Err(Refusal::TooManyAnswers { count: answers.len() });
    }
    for (at, answer) in answers.iter().enumerate() {
        if answer.len() > LONGEST_ANSWER {
            return Err(Refusal::AnswerTooLong { answer: answer.clone() });
        }
        let repeated = answers[..at].contains(answer);
        if answer.trim().is_empty() || answer.contains(['\n', '\r']) || repeated {
            return Err(Refusal::BadAnswer { answer: answer.clone() });
        }
    }
    Ok(())
}

/// What Zeno says in a post of its own, as [`ZENO`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZenoPost {
    pub body: String,
    /// When it reaches its recipients, against the group's own delivery; none for the group's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// Answers it offers, which make it a question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<String>,
    /// The plugin that had Zeno post it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_plugin: Option<String>,
    /// The plugin's name and its submission's id, so that a plugin's retry after a lost answer
    /// is answered from the post the group's home made, rather than posted twice. A home on
    /// another machine keeps the id under the name of the machine that asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<Operation>,
    /// The offered answer the plugin recommends, as written in `answers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// It needs no answer ([`What::Message`]'s `no_reply`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    /// The plugin that raised it as a banner, and what it hears back with the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised: Option<Raised>,
    /// The closed parent whose helpers the notice brings forward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helpers_of: Option<String>,
}

/// What a canvas's page posts ([`Messaging::post_from_canvas`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasPost<'a> {
    /// The canvas's pane. Both its id and callsign include the machine for a linked canvas.
    pub canvas: &'a str,
    pub callsign: Option<&'a str>,
    /// The pane that opened the canvas, open on this machine.
    pub opener: &'a str,
    /// A group the opener is in, or none for the group the opener alone is in.
    pub group: Option<&'a str>,
    pub body: &'a str,
    /// When it reaches whom it rings. None is at once in the canvas's own conversation with its
    /// opener, and the group's delivery in a group it names.
    pub delivery: Option<Delivery>,
}

/// Whether `entry` answers a question Zeno asked and names nobody. The person's answer to a
/// banner is for the plugin that raised it, which no wake reaches, so it rings no member: not
/// when it is posted, not on a machine that holds a copy of the group, where Zeno is
/// `@zeno@machine`, and not when a paused group resumes.
pub(crate) fn answers_zeno_to_nobody(log: &[Entry], entry: &Entry) -> bool {
    let What::Message { answering: Some(answering), to, .. } = &entry.what else { return false };
    to.is_empty()
        && log.iter().rev().any(|asked| {
            asked.seq == answering.question
                && matches!(&asked.what, What::Message { author, .. } if is_zeno(author))
        })
}

/// Whether the message `entry` of `log` wakes `name` under `policy`: Some when it does, holding
/// whether it names `name` among its addressees. A message wakes those it names, or with
/// nobody named, those the policy rings for its author. Never its author.
fn wakes(log: &[Entry], policy: &Policy, entry: &Entry, name: &str) -> Option<bool> {
    let What::Message { author, to, .. } = &entry.what else { return None };
    let addressed = to.iter().any(|addressee| addressee == name);
    let rung = if to.is_empty() {
        policy.rings(author, name) && !answers_zeno_to_nobody(log, entry)
    } else {
        addressed
    };
    (author != name && rung).then_some(addressed)
}

/// Whom a post that was just appended wakes.
enum Rings {
    /// Those it is addressed to, or the group's ring set for its author when it names nobody.
    Whom(Vec<String>),
    Nobody,
}

/// The person's answer to a banner a plugin raised (`docs/contracts.md`, section 5.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerAnswer {
    pub raised: Raised,
    pub group: String,
    /// The number of the banner's entry, and of the entry that answers it.
    pub question: u64,
    pub entry: u64,
    /// The option picked, or the text typed.
    pub answer: Option<String>,
    pub reply: Option<String>,
}

impl ZenoPost {
    pub fn new(body: impl Into<String>) -> ZenoPost {
        ZenoPost { body: body.into(), ..ZenoPost::default() }
    }

    /// Refuses an empty or oversized body, and answers no question could offer.
    pub fn check(&self) -> Result<(), Refusal> {
        check_body(&self.body)?;
        check_answers(&self.answers)?;
        check_recommended(&self.answers, self.recommended.as_deref())
    }
}

pub(crate) fn check_body(body: &str) -> Result<(), Refusal> {
    if body.trim().is_empty() {
        return Err(Refusal::EmptyBody);
    }
    if body.len() > LARGEST_BODY {
        return Err(Refusal::BodyTooLarge { bytes: body.len() });
    }
    Ok(())
}

/// Whether an address a participant holds is being replaced by another, rather than given for
/// the first time or given again.
fn replaced<T: PartialEq>(held: Option<&T>, given: Option<&T>) -> bool {
    held.is_some() && given.is_some() && held != given
}

/// Whether `entry` is a message from Zeno addressed to members other than `name`.
fn is_zeno_telling_another(entry: &Entry, name: &str) -> bool {
    matches!(&entry.what, What::Message { author, to, .. }
        if is_zeno(author) && !to.is_empty() && !to.iter().any(|to| to == name))
}
