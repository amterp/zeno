//! Messages between agents (MIP-4, Fencil: zeno-msg-in-daemon-crate), hosted: `zeno-msg`'s
//! service over this daemon's disk and
//! Claude Code's wake sockets, answering `msg` requests.
//!
//! It has a lock of its own rather than the session's, because a post waits on the disk and a
//! wait on another agent, and neither has anything to do with panes. Wakes are delivered with
//! that lock let go, so a session slow to take one delays only the post that woke it.

mod banner_answers;
mod busy;
mod canvas_posts;
mod carry;
mod compacts;
mod doorbell;
mod helper_facts;
mod holding;
mod lost_prompts;
mod notices;
mod parents;
pub(crate) mod peer;
mod plugin_posts;
mod presence;
pub(crate) mod prompt;
mod ready_lines;
pub(crate) use prompt::views;
mod renames;
mod stalls;
mod store;
mod typist;
mod waits;
mod wire;

pub(crate) use canvas_posts::{html_canvas, linked_html_canvas, post_from_canvas};
pub(crate) use doorbell::{Doorbell, LOOK_AGAIN, SavedDoorbell, read_accepted};
pub(crate) use helper_facts::RestWitness;

/// The dialog a pane is at, which a handoff carries so the new daemon neither starts its clock
/// again nor tells the person twice (`parents`, `long_blocks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Block {
    /// When it began, in UTC milliseconds.
    pub(crate) since_ms: u64,
    pub(crate) notice: BlockNotice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockNotice {
    Unsent,
    Pending(BlockNoticeClaim),
    Posted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockNoticeClaim {
    pub(crate) pane_serial: u64,
    pub(crate) block_number: u64,
}
pub(crate) fn human_home_is_here(shared: &Shared) -> bool {
    shared.messages().service.human_home_is_here()
}

/// Tells the person `body` in Zeno's own words, in a group of the person alone, which their
/// window shows as a notice. The group is kept here. Where they are homed on another machine,
/// that machine is told on a thread of its own, or when its link next comes up.
pub(crate) fn tell_person_as_zeno(shared: &Arc<Shared>, body: &str) -> Result<(), String> {
    let panes = Panes::of(shared);
    let post = zeno_msg::ZenoPost::new(body);
    let (posted, _) = storing(shared, &panes, None, |service| {
        service.tell_alone_as_zeno(zeno_msg::HUMAN, &post, &panes, now_ms())
    })
    .map_err(|reply| reply.reason)?;
    shared.plugins.carriers().tell(shared, posted.tell);
    Ok(())
}

pub(crate) fn helper_launch_failed(
    shared: &Arc<Shared>,
    pane: &str,
    callsign: &str,
    parent: &str,
    status: i32,
) {
    let body = format!(
        "Helper {callsign} exited with status {status} before Zeno found an agent. Its pane is \
         still open so you can check what happened."
    );
    let result = tell_between(
        shared,
        shared.plugins.carriers(),
        &TellBetween {
            plugin: "helpers",
            submission: crate::compaction::serial(),
            about: pane,
            to: parent,
            body: &body,
            expect: &zeno_verbs::Expect::default(),
            unless_busy: false,
            delivery_key: None,
            first: None,
        },
        Box::new({
            let pane = pane.to_string();
            move |answered| {
                if answered != Answered::Posted {
                    log::warn(
                        "msg.helper.launch_untold",
                        fields! { "pane" => pane, "why" => format!("{answered:?}") },
                    );
                }
            }
        }),
    );
    if let Said::Refused(reason) = result {
        log::warn("msg.helper.launch_untold", fields! { "pane" => pane, "why" => reason });
    }
}

/// The machine the human is homed on, as the link to it calls it, when it is another.
pub(crate) fn human_home_elsewhere(shared: &Shared) -> Option<String> {
    shared.messages().human_home_elsewhere()
}

pub(crate) fn declare_human_home(shared: &Shared, peer: Option<&zeno_msg::Peer>) {
    if let Err(error) = shared.messages().service.declare_human_home(peer) {
        log::warn(
            "msg.peer.home_unsaved",
            fields! {
                "machine" => peer.map_or("here", |peer| peer.name.as_str()),
                "error" => words(&error),
            },
        );
    }
}

pub(crate) use banner_answers::{
    ask_every_home as ask_banner_answers, carry as carry_banner_answer,
};
pub(crate) use peer::{Peers, pane_ports, read_canvas, read_group_log, read_pane, read_pane_type};
pub(crate) use plugin_posts::{
    Also, Answered, Carriers, Ended as PostEnded, Holds, Post as PluginPost, Said, TellBetween,
    TellPerson, addressed_within, out_of_reach, post as plugin_post, tell_between, tell_person,
    wake_again,
};
pub(crate) use presence::AGENT_TO_COME;
#[cfg(test)]
pub(crate) use presence::Panes as TestPresence;
pub(crate) use typist::Dispatched;
pub(crate) use waits::{Declared, LIMIT as WAIT_LIMIT, Over, exists as process_exists};

/// Whether the member in `pane` holds a message unread, which `unless = holding` refuses for. Read
/// from the message store: what plugins are told of it comes later, and only while one runs.
pub(crate) fn holds_unread(shared: &Shared, pane: &str) -> bool {
    shared.messages().service.holding().iter().any(|held| held.pane == pane)
}

/// Fills in how long ago each pane of this daemon in `holdings` last drew.
pub(crate) fn time_holdings(shared: &Shared, holdings: &mut [zeno_lua::host::Holding]) {
    let mut own = holdings
        .iter_mut()
        .filter(|held| held.revision.is_some_and(|revision| revision.link_generation == 0))
        .peekable();
    if own.peek().is_none() {
        return;
    }
    let panes = Panes::of(shared);
    for held in own {
        held.delivery.drawn_ms_ago = held.pane.as_deref().and_then(|id| {
            let drawn = panes.get(id)?.drawn_at()?;
            Some(u64::try_from(clock::since(drawn).as_millis()).unwrap_or(u64::MAX))
        });
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use proto::answer::Detail;
use proto::msg_answer::{self, Answer};
use proto::msg_request::Request as Asked;
use zeno_adapters::wake_socket;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::messaging::{self, GROUP, JOIN, LOG, READ, WHO};
use zeno_detect::Manifests;
use zeno_msg::{
    Action, Activity, AnsweredWait, Answering, AuthorKind, Away, Caller, Change, Changed, Delivery,
    Draft, Entry, Found, GroupDefaults, LARGEST_BODY, LONGEST_ANSWER, LONGEST_GROUP, Liveness,
    MOST_ANSWERS, Messaging, Operation, Page, Paged, Participant, Policy, Presence, Reach, Refusal,
    Repeat, Ringable, Route, Settled, Tell, Via, Wake, WakeSocket, What,
};

use crate::api::{Api, Cause, Published};
use crate::clock::{self, now_ms};
use crate::session::{HANDING_OVER, Reply, Shared};
use carry::Destination;
use doorbell::Now;
use presence::Panes;
use store::Files;

/// How often a wait looks up from its channel to see whether its caller hung up.
pub(crate) const LOOK_UP: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub(crate) struct Messages {
    service: Messaging<Files>,
    /// Whether each pane's agent could be rung at the doorbell's last look, to see one found
    /// where none could be (`doorbell::agents_found`).
    ringable: HashMap<String, Ringable>,
    /// The activity last seen for each participant with an unread wake.
    before: HashMap<String, Option<Activity>>,
    /// The API request whose change is being made under this lock, for the events it causes to
    /// carry its correlation id; none for every other change. Set and cleared within one hold.
    cause: Option<Cause>,
    /// A handoff is under way: what is kept on disk is what the new daemon will read, so
    /// nothing may change it.
    handing_over: bool,
    /// Waits in progress, by ticket, and how to end each.
    waits: HashMap<u64, Sender<WaitEnded>>,
    /// Which active wait tickets belong to a delegated attachment grant (`ticket -> grant_id`),
    /// so revoking or replacing a grant cancels its waits immediately.
    delegated_waits: HashMap<u64, u64>,
    /// Wakes for agents in panes that could not be rung yet, which the doorbell rings.
    pending: Vec<Wake>,
    initial_rings: Vec<doorbell::RingRequest>,
    /// Wakes not tried because the manifests had not loaded, by participant and group, which the
    /// doorbell has made once they have.
    untried: BTreeSet<(String, String)>,
    /// Rings their agents have not yet taken, which the doorbell presses Return for again.
    rung: Vec<doorbell::Rung>,
    /// Wakes a doorbell look has taken from `pending` to ring, by participant and group, while it
    /// does so without this lock: on their way, though nothing else records them until each is
    /// rung or put back.
    in_hand: HashSet<(String, String)>,
    /// The panes a ring is being typed into right now:
    /// between its prompt being read as empty and the ring being kept in `rung`, when nothing else
    /// says the prompt is about to be filled.
    ringing: HashSet<String>,
    /// The panes whose rings a doorbell look has taken out of `rung` to look at their prompts
    /// without this lock, until it keeps each or lets it go: they hold a ring not yet taken all
    /// the while, though `rung` does not say so.
    pressing: HashSet<String>,
    /// Lines the doorbell's thread typed with their Return and possibly left unsent in a prompt,
    /// by pane: sent while the prompt holds exactly that, unless a ring's messages have been read
    /// since, when it is taken back.
    left: HashMap<String, doorbell::Left>,
    /// The last ring typed into each pane, as a line left there, whatever became of it: a ring
    /// let go as sent whose text a later wake finds in the prompt is left again
    /// (`doorbell::rearm_left`).
    last_rung: HashMap<String, doorbell::Left>,
    /// The last wake typed in each pane that carried a message's text, by pane, until its
    /// agent's harness says it accepted that wake, which marks the message read.
    carried: HashMap<String, doorbell::Carried>,
    /// Unacknowledged held hook reads (`read.held == true`) in flight on control connections,
    /// keeping concurrent hook reads from receiving the same group while one prints and acks.
    hook_leases: Vec<HookLease>,
    /// Why the doorbell's last look held a wake in each pane where one still waits, which a
    /// stall notice says.
    held: HashMap<String, doorbell::Held>,
    /// The wakes the doorbell's last look left for their pane to settle, for its log.
    settling: doorbell::Settling,
    /// What waits for the human, changed by the request being handled, for the windows to be
    /// told once this lock is let go.
    told: Vec<msg_answer::Notice>,
    /// Each hook's ack that moved a place, with the agent it read for and who wrote what it
    /// handed over, and who of them asked no reply, for that agent's waits to be ended once this
    /// lock is let go.
    handed: Vec<(String, Vec<String>, Vec<String>)>,
    /// How many times the human's notices have been handed out, which orders them.
    tellings: u64,
    /// The groups the human is in, as the windows were last told: one joined since is told of
    /// with what waits there, so a window lists it before anything is posted to it.
    human_groups: BTreeSet<String>,
    human_who: zeno_msg::HumanWhoState,
    /// The questions the windows were last told have their answer, in each of the human's groups.
    answered_told: BTreeMap<String, AnsweredTold>,
    /// Follows of a log waiting for its next entry, woken by anything that may have appended.
    follows: Vec<Sender<()>>,
    /// Changes made by the request being handled, for the other machines with members in
    /// their groups to be sent once this lock is let go.
    telling: Vec<Tell>,
    /// The participants who took names for themselves, which the session draws no callsign from.
    /// A lock of its own, taken last and alone, so
    /// the session reads it without this one.
    joined: Joined,
    /// The API's subscribers, and what they were last told of the messages.
    api: Arc<Api>,
    published: Published,
    /// What the Lua plugins were last told of the messages, once the daemon has plugins.
    plugins: Option<crate::plugins::MessageObserver>,
    /// What each member here holds unread, worked out while a plugin runs.
    holdings: holding::Holdings,
    pub(crate) helper_facts: helper_facts::Facts,
}

/// A debug build's hooks-live window in milliseconds, when set, so a test of hooks that lapse need
/// not wait the five minutes they are given.
const HOOKS_LIVE_SAID: &str = "ZENO_DAEMON_HOOKS_LIVE_MS";

/// The messaging service as `files` keep it.
fn restored(files: Files) -> Messaging<Files> {
    let found = files.load();
    let mut service = Messaging::restore(files, found.saved, found.logs);
    if cfg!(debug_assertions)
        && let Ok(said) = std::env::var(HOOKS_LIVE_SAID)
        && let Ok(hooks_live_ms) = said.trim().parse::<u64>()
    {
        service.set_hooks_live_ms(hooks_live_ms);
    }
    service
}

/// An unacknowledged held hook read in flight on a control connection.
#[derive(Debug, Clone)]
struct HookLease {
    connection: u64,
    name: String,
    group: String,
    through: u64,
    at: clock::Moment,
}

/// The participants who took names for themselves, by name, as the session reads them.
pub(crate) type Joined = Arc<Mutex<BTreeMap<String, Participant>>>;

#[derive(Debug)]
enum WaitEnded {
    Ready(Vec<msg_answer::Notice>),
    Superseded,
    /// Its participant left, so nothing will answer it.
    Left,
    /// Its delegated attachment token was revoked or replaced.
    Revoked,
}

impl Messages {
    /// Whatever the store beside `socket` holds, or nothing.
    pub(crate) fn load(socket: &Path, api: Arc<Api>) -> Messages {
        let service = restored(Files::beside(socket));
        // A window that attends this daemon is told these by its snapshot.
        let human_groups = service.human_groups();
        let human_who = service.human_who_state();
        let joined = Arc::new(Mutex::new(service.joined()));
        Messages {
            // A wake the daemon before this one deferred and never rang is lost with it, and one
            // it rang cannot be told from one it did not, so each is rung again once its pane
            // allows: at worst a wake too many.
            pending: service.outstanding(),
            initial_rings: Vec::new(),
            untried: BTreeSet::new(),
            rung: Vec::new(),
            in_hand: HashSet::new(),
            ringing: HashSet::new(),
            pressing: HashSet::new(),
            left: HashMap::new(),
            last_rung: HashMap::new(),
            carried: HashMap::new(),
            hook_leases: Vec::new(),
            held: HashMap::new(),
            settling: doorbell::Settling::new(),
            ringable: HashMap::new(),
            before: HashMap::new(),
            service,
            handing_over: false,
            waits: HashMap::new(),
            delegated_waits: HashMap::new(),
            told: Vec::new(),
            handed: Vec::new(),
            tellings: 0,
            human_groups,
            human_who,
            answered_told: BTreeMap::new(),
            follows: Vec::new(),
            telling: Vec::new(),
            joined,
            published: Published::new(&api),
            plugins: None,
            holdings: holding::Holdings::default(),
            helper_facts: helper_facts::Facts::default(),
            api,
            cause: None,
        }
    }

    pub(crate) fn recover_unsent_rings(&mut self) {
        let wakes = self.service.recover_unsent_rings();
        doorbell::put_back(&mut self.pending, wakes);
    }

    /// The names participants took for themselves, kept current after every request.
    pub(crate) fn joined(&self) -> Joined {
        Arc::clone(&self.joined)
    }

    fn note_joined(&self) {
        *poison::lock(&self.joined, "daemon.messages.joined") = self.service.joined();
    }

    /// Who asked question `question` in `group`, by any name a post may give the group, where
    /// this daemon holds the group's log.
    pub(crate) fn asker(&self, group: &str, question: u64) -> Option<String> {
        let entries = self.service.entries(&self.service.locate(group).ok()?)?;
        let entry = entries.iter().rev().find(|entry| entry.seq == question)?;
        match &entry.what {
            What::Message { author, .. } => Some(author.clone()),
            _ => None,
        }
    }

    /// What waits for the human, in each group with anything waiting.
    pub(crate) fn human(&self) -> Vec<msg_answer::Notice> {
        self.service.human_notices().iter().map(|notice| self.for_human(notice)).collect()
    }

    /// `notice` as the windows are told it, saying whether the human is still in its group, and
    /// what a lone message from Zeno says: from this machine's or, as `@zeno@devenv`, from
    /// another's.
    fn for_human(&self, notice: &zeno_msg::Notice) -> msg_answer::Notice {
        let zeno = |author: &String| {
            zeno_msg::split_machine(author).map_or(author.as_str(), |(base, _)| base)
                == zeno_msg::ZENO
        };
        let zeno_alone =
            notice.count == 1 && matches!(notice.from.as_slice(), [only] if zeno(only));
        let message =
            zeno_alone.then(|| self.service.what_at(&notice.group, notice.last)).flatten();
        let (said, helpers_of) = match message {
            Some(What::Message { body, helpers_of, .. }) => {
                (body.clone(), helpers_of.as_deref().map(str::to_string))
            }
            _ => (String::new(), None),
        };
        msg_answer::Notice {
            member: self.service.human_is_in(&notice.group),
            said,
            helpers_of,
            answered: self.service.human_answered(&notice.group),
            target: self.conversation_target(&notice.group),
            ..notice_of(notice)
        }
    }

    /// The conversation of the group `name` means here.
    pub(crate) fn conversation(&self, name: &str) -> Result<Conversation, NoConversation> {
        let group = self.service.locate(name).map_err(|refusal| match refusal {
            Refusal::WhichGroup { candidates } => NoConversation::Several(candidates),
            _ => NoConversation::NoGroup,
        })?;
        let target = self.conversation_target(&group).ok_or(NoConversation::HomeUnknown)?;
        Ok(Conversation { target, has_person: self.service.human_is_in(&group) })
    }

    fn conversation_target(&self, group: &str) -> Option<proto::ConversationTarget> {
        if self.service.home_of(group).is_some() {
            let (home, group) = self.api.linked.group(group)?;
            let daemon = home.machine.source?.daemon;
            return Some(proto::ConversationTarget { daemon, group });
        }
        Some(proto::ConversationTarget {
            daemon: self.api.source().daemon,
            group: group.to_string(),
        })
    }

    /// What the request just handled changed for the human, in the order the service decided
    /// it, for [`tell_human`] once this lock is let go.
    fn take_told(&mut self) -> Told {
        let messaging_changed = !self.service.human_who_unchanged(&self.human_who);
        if messaging_changed {
            self.human_who = self.service.human_who_state();
        }
        let groups = self.service.human_groups();
        for group in groups.difference(&self.human_groups) {
            self.told.push(self.for_human(&self.service.human_notice(group)));
        }
        // A question answered, by whomever and from wherever, may leave a banner asking it, and
        // its answer rings nobody: tell the windows once the answered questions change.
        self.answered_told.retain(|group, _| groups.contains(group));
        for group in &groups {
            // Reading which are answered scans the group's log, and only an entry logged or the
            // human's place moving can change it, so a group with neither is not read again.
            let read_at = (self.service.latest(group), self.service.human_place(group));
            let told = self.answered_told.get(group);
            if told.is_some_and(|told| told.read_at == read_at) {
                continue;
            }
            let questions = self.service.human_answered(group);
            let changed = told.map_or(!questions.is_empty(), |told| told.questions != questions);
            if changed && !self.told.iter().any(|notice| notice.group == *group) {
                self.told.push(self.for_human(&self.service.human_notice(group)));
            }
            self.answered_told.insert(group.clone(), AnsweredTold { read_at, questions });
        }
        self.human_groups = groups;
        self.tellings += 1;
        Told { order: self.tellings, notices: std::mem::take(&mut self.told), messaging_changed }
    }

    /// Wakes every follow of a log, each to look for entries of its own group, and tells the
    /// API's subscribers what changed. Called after everything that changes the messages.
    fn appended(&mut self) {
        for follow in self.follows.drain(..) {
            let _ = follow.send(());
        }
        self.published.publish(&self.service, &self.api, self.cause.as_ref());
        if let Some(plugins) = &mut self.plugins {
            let (service, api) = (&self.service, &self.api);
            let whereabouts = std::cell::OnceCell::new();
            plugins.observe(service, |entry| {
                whereabouts.get_or_init(|| crate::api::Whereabouts::new(service, api)).place(entry);
            });
        }
        for answer in self.service.take_banner_answers() {
            self.banner_answered(answer);
        }
    }

    /// Tells the plugin that raised a banner how the person answered it, on this machine or the
    /// one its entry names. A plugin that misses this asks for its answers again
    /// (`Host::banner_answers`, and `banner_answers::ask` for a group kept on another machine).
    fn banner_answered(&self, answer: zeno_msg::BannerAnswer) {
        let Some(plugins) = &self.plugins else { return };
        if answer.raised.machine.is_some() {
            plugins.carry_banner_answer(answer);
        } else if let Some((plugin, answer)) = crate::plugins::banner_answer(answer) {
            plugins.push(zeno_lua::host::msg_answered(&plugin, &answer, now_ms()));
        }
    }

    /// Tells the plugins what the messages change from here on.
    pub(crate) fn tell_plugins(&mut self, observer: crate::plugins::MessageObserver) {
        self.plugins = Some(observer);
    }

    pub(crate) fn set_group_defaults(&mut self, defaults: GroupDefaults) {
        self.service.set_group_defaults(defaults);
    }

    /// Has the plugins take the messages as they stand now as what they know, once one listens.
    pub(crate) fn seed_plugins(&mut self) {
        if let Some(plugins) = &mut self.plugins {
            plugins.seed(&self.service);
        }
    }

    /// Every answer to a banner `plugin` raised from this daemon.
    pub(crate) fn banner_answers(&self, plugin: &str) -> Vec<zeno_msg::BannerAnswer> {
        self.service.banner_answers_raised_from(None, Some(plugin))
    }

    /// Every answer to a banner a plugin on `machine` raised in a group kept here.
    fn banner_answers_raised_from(&self, machine: &str) -> Vec<zeno_msg::BannerAnswer> {
        self.service.banner_answers_raised_from(Some(machine), None)
    }

    pub(crate) fn forget_sending(&mut self, client: &str, id: &str) {
        self.service.forget_sending(client, id);
    }

    /// What became of a program's post under `operation`.
    pub(crate) fn repeat(&self, operation: &Operation) -> Option<Repeat> {
        self.service.repeat(operation, now_ms()).ok().flatten()
    }

    /// The machine the human is homed on, as the link to it calls it, when it is another.
    pub(crate) fn human_home_elsewhere(&self) -> Option<String> {
        self.service.human_home().map(|home| home.machine.clone())
    }

    /// What each member holds unread, as a plugin reads it.
    pub(crate) fn plugin_holdings(&self) -> Vec<zeno_lua::host::Holding> {
        self.holdings.entries()
    }

    pub(crate) fn plugin_groups(&self, world: &mut zeno_lua::host::World) {
        let whereabouts = crate::api::Whereabouts::new(&self.service, &self.api);
        for summary in self.service.groups() {
            let mut record =
                self.published.group_of(&summary, self.service.human_place(&summary.name));
            record.participants = whereabouts.each(&record.members);
            for member in &record.members {
                if let Some(pane) =
                    self.service.participant(member).and_then(|held| held.pane.as_ref())
                {
                    world.participants.insert(member.clone(), pane.clone());
                }
            }
            let owned = summary.home.is_none();
            world.groups.push(Arc::new(zeno_lua::host::Group { record, owned }));
        }
        for group in self.published.plugin_holdings() {
            for row in group.holdings {
                let holding = crate::api::plugin_holding(&group.group, &row);
                world.plugin_holdings.entry(row.plugin).or_default().push(holding);
            }
        }
    }

    /// What the API's subscribers have been told of the messages, brought up to date.
    pub(crate) fn published(&mut self) -> &Published {
        self.published.publish(&self.service, &self.api, None);
        &self.published
    }

    /// The page of a group's log an API client or a plugin asked for, of at most `most` entries,
    /// or why there is none. A connection from another machine's daemon, `own_only`, pages only
    /// the groups kept here.
    pub(crate) fn history(
        &mut self,
        asked: &zeno_api::History,
        most: usize,
        own_only: bool,
    ) -> Result<zeno_api::Page, String> {
        self.published.publish(&self.service, &self.api, None);
        self.published.history(&self.service, &self.api, asked, most, own_only)
    }

    /// Marks a handoff as under way, or as over because it failed. Taken under this lock, so a
    /// change already begun has been kept by the time the new daemon reads the store. The
    /// waits end, and their callers ask again of whichever daemon serves next.
    pub(crate) fn handing_over(&mut self, underway: bool) {
        // A handoff can fail before it gets as far as refusing messages.
        if self.handing_over == underway {
            return;
        }
        self.handing_over = underway;
        self.service.store_mut().freeze(underway);
        // Dropped, so each follow ends and asks whichever daemon serves next.
        self.follows.clear();
        if underway {
            for ticket in self.waits.keys() {
                self.service.cancel_wait(*ticket);
            }
            self.waits.clear();
            self.delegated_waits.clear();
            self.hook_leases.clear();
            for request in std::mem::take(&mut self.initial_rings) {
                doorbell::put_back(&mut self.pending, request.wakes);
            }
        } else {
            // The handover failed. A new daemon that took over and died before this one
            // resumed may have written to the store, so read back what it holds. The plugins'
            // defaults for new groups are not in the store, and the plugins, which go on
            // running, send them only when they change. Nor are the panes owed a wake.
            let defaults = self.service.group_defaults().clone();
            let missed = self.service.missed().clone();
            self.service = restored(self.service.store().clone());
            self.service.set_group_defaults(defaults);
            self.service.adopt_missed(Some(missed), |_| false);
            self.published.publish(&self.service, &self.api, None);
            self.human_groups = self.service.human_groups();
        }
    }

    /// A group's members changed: ends the waits of those removed, and tells the windows
    /// nothing waits for the human if it was.
    fn members_changed(&mut self, members: Changed) -> (String, Answer) {
        for ticket in &members.ended {
            self.delegated_waits.remove(ticket);
            if let Some(wait) = self.waits.remove(ticket) {
                let _ = wait.send(WaitEnded::Left);
            }
        }
        // Removed is the human leaving, as far as the windows are concerned.
        if members.removed.iter().any(|name| name == zeno_msg::HUMAN) {
            self.told.push(nothing_waits(&members.group));
        }
        changed("members", members, &mut self.telling)
    }

    fn answer(
        &mut self,
        caller: &Caller,
        asked: Asked,
        panes: &Panes,
        connection: Option<u64>,
    ) -> Reply {
        let changes = !matches!(asked, Asked::Who(_) | Asked::Log(_) | Asked::Groups(_));
        if changes && self.handing_over {
            return refused_as("", "handing_over", HANDING_OVER);
        }
        // An agent acknowledging would move the human's place, believing it read its own.
        if matches!(&asked, Asked::Ack(ack) if !ack.hook) && !self.service.is_person(caller, panes)
        {
            let read = messaging::command(READ, "");
            let reason = format!(
                "`ack` marks the human's messages read, and this came from an agent, so nothing \
                 was acknowledged. An agent reads its own with `{read}`; a person's shell, or \
                 `--as @human`, acknowledges the human's"
            );
            return refused_as("", "not_the_human", &reason);
        }
        let result = match asked {
            Asked::Who(who) => {
                self.service.who(who.group.as_deref(), panes).and_then(|mut members| {
                    let group =
                        who.group.as_deref().map(|group| self.service.locate(group)).transpose()?;
                    self.unread(&mut members, group.as_deref(), panes);
                    let members = members.into_iter().map(member_of).collect();
                    Ok((String::new(), Answer::Members(msg_answer::Members { members })))
                })
            }
            Asked::Read(read) => self.read(caller, &read, panes, connection),
            Asked::Log(asked) => log_page(&self.service, &asked).map(|paged| {
                let behind = self.service.behind(&asked.group).map(str::to_string);
                let group = group_entries(asked.group, &paged, behind);
                (String::new(), Answer::Entries(msg_answer::Entries { groups: vec![group] }))
            }),
            Asked::Groups(_) | Asked::GroupNew(_) | Asked::GroupSet(_) | Asked::Pause(_) => {
                self.group(caller, asked, panes)
            }
            Asked::Ack(ack) if ack.hook => {
                self.service.ack_for_hook(caller, panes, &ack.group, ack.through).map(|acked| {
                    if let Some(conn) = connection {
                        self.hook_leases.retain(|lease| {
                            !(lease.connection == conn
                                && lease.name == acked.reader
                                && lease.group == acked.group)
                        });
                    }
                    if acked.moved {
                        self.handed.push((
                            acked.reader,
                            acked.handed_over,
                            acked.handed_over_no_reply,
                        ));
                    }
                    let answer = msg_answer::Acked {
                        group: acked.group,
                        place: acked.place,
                        moved: acked.moved,
                    };
                    (String::new(), Answer::Acked(answer))
                })
            }
            Asked::Ack(ack) => self.service.ack(&ack.group, ack.through, panes).map(|acked| {
                if acked.moved {
                    // What came after the place still waits, so the windows are told what does.
                    let notice = self.service.human_notice(&acked.group);
                    self.told.push(self.for_human(&notice));
                }
                let answer = msg_answer::Acked {
                    group: acked.group,
                    place: acked.place,
                    moved: acked.moved,
                };
                (zeno_msg::HUMAN.to_string(), Answer::Acked(answer))
            }),
            Asked::Join(_)
            | Asked::GroupMembers(_)
            | Asked::Leave(_)
            | Asked::Post(_)
            | Asked::Wait(_)
            | Asked::Resume(_)
            | Asked::GroupDelete(_)
            | Asked::Peer(_) => unreachable!("each of these is handled apart"),
        };
        match result {
            Ok((caller, answer)) => answered(caller, answer),
            Err(refusal) => refused("", &refusal),
        }
    }

    fn read(
        &mut self,
        caller: &Caller,
        read: &proto::msg_request::Read,
        panes: &Panes,
        connection: Option<u64>,
    ) -> Result<(String, Answer), Refusal> {
        use proto::msg_request::read::Hook;
        let hook = read.hook();
        let reading = match hook {
            Hook::AtWork | Hook::All => {
                let now = clock::now();
                self.hook_leases.retain(|lease| {
                    now.saturating_duration_since(lease.at) < crate::report::HOOK_READ_LEASE
                });
                if let Some(conn) = connection {
                    self.hook_leases.retain(|lease| lease.connection != conn);
                }
                let Messages { service, carried, hook_leases, .. } = self;
                let carried = pane_of_caller(caller).and_then(|pane| carried.get(pane));
                let reading = service.read_for_hook(
                    caller,
                    panes,
                    hook == Hook::AtWork,
                    read.held,
                    |name, notice| {
                        let awaits_carried = match hook {
                            Hook::All => {
                                carried.is_some_and(|wake| wake.awaits_acceptance(name, notice))
                            }
                            Hook::AtWork => {
                                carried.is_some_and(|wake| wake.awaits_at_work(name, notice))
                            }
                            Hook::None => false,
                        };
                        let leased = hook_leases.iter().any(|lease| {
                            lease.name == name
                                && lease.group == notice.group
                                && notice.first <= lease.through
                                && Some(lease.connection) != connection
                        });
                        awaits_carried || leased
                    },
                );
                if read.held
                    && let Some(conn) = connection
                    && let Ok(ref result) = reading
                {
                    for (group, entries) in &result.groups {
                        if let Some(through) = entries.iter().map(|entry| entry.seq).max() {
                            hook_leases.push(HookLease {
                                connection: conn,
                                name: result.name.clone(),
                                group: group.clone(),
                                through,
                                at: now,
                            });
                        }
                    }
                }
                reading
            }
            Hook::None => exact_group(&self.service, read.group.as_deref(), read.exact_group)
                .and_then(|()| self.service.read(caller, read.group.as_deref(), panes)),
        };
        reading.map(|read| {
            if read.name == zeno_msg::HUMAN {
                for (group, _) in &read.groups {
                    let notice = self.service.human_notice(group);
                    self.told.push(self.for_human(&notice));
                }
            }
            let groups = read
                .groups
                .into_iter()
                .map(|(group, entries)| msg_answer::GroupEntries {
                    behind: self.service.behind(&group).map(str::to_string),
                    group,
                    entries: entries.iter().map(entry_of).collect(),
                    earlier: false,
                })
                .collect();
            (read.name, Answer::Entries(msg_answer::Entries { groups }))
        })
    }

    /// A group made or changed, or the groups listed (MIP-4, section 8; Fencil:
    /// messaging-group-policy-as-data).
    fn group(
        &mut self,
        caller: &Caller,
        asked: Asked,
        panes: &Panes,
    ) -> Result<(String, Answer), Refusal> {
        let telling = &mut self.telling;
        match asked {
            Asked::Groups(_) => {
                let groups = self
                    .service
                    .groups()
                    .into_iter()
                    .map(|group| msg_answer::Group {
                        group: group.name,
                        members: group.members,
                        policy: Some(policy_of(&group.policy)),
                        paused: group.policy.paused,
                    })
                    .collect();
                Ok((String::new(), Answer::Groups(msg_answer::Groups { groups })))
            }
            Asked::GroupSet(set) if !set.only.is_empty() => {
                let asked = policy_from(set.policy.unwrap_or_default(), false);
                // A group not held here is refused by name below, whatever policy is asked for.
                let kept = self.service.policy(&set.group).cloned().unwrap_or_default();
                let policy = policy_with(kept, &asked, &set.only)?;
                self.set_policy(caller, &set.group, policy, panes)
            }
            Asked::GroupSet(set) => {
                let asked = set.policy.unwrap_or_default();
                let delivery_unsaid = asked.delivery.is_none();
                let mut policy = policy_from(asked, false);
                if delivery_unsaid && let Some(kept) = self.service.policy(&set.group) {
                    policy.delivery = kept.delivery;
                }
                self.set_policy(caller, &set.group, policy, panes)
            }
            Asked::Pause(pause) => self
                .service
                .pause(caller, &pause.group, panes, now_ms())
                .map(|paused| changed("paused", paused, telling)),
            _ => unreachable!("only group requests are answered here"),
        }
    }

    fn set_policy(
        &mut self,
        caller: &Caller,
        group: &str,
        policy: Policy,
        panes: &Panes,
    ) -> Result<(String, Answer), Refusal> {
        let changed_it = self.service.group_set(caller, group, policy, panes, now_ms())?;
        // The policy decides which messages ring the human, so what waits may have moved.
        self.told.push(self.for_human(&self.service.human_notice(&changed_it.group)));
        Ok(changed("set_policy", changed_it, &mut self.telling))
    }
}

pub(crate) enum Handled {
    Reply(Reply),
    Carrying(Box<Carrying>),
}

pub(crate) struct Carrying {
    destination: Destination,
    asked: Asked,
    fallback: Reply,
    panes: Panes,
}

impl Carrying {
    pub(crate) fn run(self, shared: &Shared, hung_up: &dyn Fn() -> bool) -> Reply {
        self.run_reaching(shared, hung_up).0
    }

    /// The machine the request is to be carried to.
    pub(crate) fn machine(&self) -> &str {
        self.destination.machine()
    }

    /// [`Self::run`], also saying whether the request reached the other machine: one that did
    /// not is answered with the refusal made here, which says nothing of what that machine holds.
    pub(crate) fn run_reaching(self, shared: &Shared, hung_up: &dyn Fn() -> bool) -> (Reply, bool) {
        let Self { destination, asked, fallback, panes } = self;
        let (machine, agent) = match &destination {
            Destination::HumanHome(home) => (&home.machine, None),
            Destination::GroupHome { machine, agent } => (machine, agent.as_deref()),
        };
        let carried = if let Some(link) = shared.peers.to(machine) {
            if let Some(refusal) = carry::unkept_at(link.speaks, machine, &asked, agent) {
                return (refusal, false);
            }
            let reply = peer::carry(&link, asked, agent, hung_up);
            match destination {
                Destination::HumanHome(_) => reply,
                Destination::GroupHome { .. } => {
                    reply.map(|reply| carry::named_here(&link.peer, reply))
                }
            }
        } else {
            None
        };
        let reached = carried.is_some();
        let reply = naming_the_human(shared, carried.unwrap_or(fallback));
        (naming_the_panes(shared, reply, &panes), reached)
    }
}

/// Releases any held hook-read leases owned by a control connection that just closed.
pub(crate) fn connection_closed(shared: &Shared, connection: u64) {
    let released = {
        let mut messages = shared.messages();
        let before = messages.hook_leases.len();
        messages.hook_leases.retain(|lease| lease.connection != connection);
        messages.hook_leases.len() < before
    };
    if released {
        shared.doorbell.nudge();
    }
}

/// Handles a `msg` request locally, leaving only its carried part for a worker so local
/// operations keep the connection's request order. `hung_up` ends waits whose caller has gone.
///
/// A person's request this machine refuses because the human is homed elsewhere is carried
/// there, when a link to it is up, and answered as that machine answers it (MIP-4, section 10;
/// Fencil: messaging-human-participant-and-home).
/// So is the human's own delete, pause or resume of a group kept on another machine, to that
/// machine.
pub(crate) fn handle(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    connection: Option<u64>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    handle_inner(shared, request, By::Anyone, FromApi::default(), connection, hung_up)
}

/// [`handle`], for a request from under an agent.
pub(crate) fn handle_from_agent(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    connection: Option<u64>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    handle_inner(shared, request, By::Agent, FromApi::default(), connection, hung_up)
}

/// [`handle`], for a request from a process an agent's session seems to have left running: the
/// variable `marker` in its environment identifies its harness, and the session is not found.
pub(crate) fn handle_left_running(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    marker: &str,
    connection: Option<u64>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    handle_inner(shared, request, By::LeftRunning(marker), FromApi::default(), connection, hung_up)
}

/// Who a request is known to be from, before its caller is looked up.
#[derive(Clone, Copy)]
enum By<'a> {
    Anyone,
    /// Some agent, found above the process that sent it.
    Agent,
    /// Some agent whose session is not found, by a variable in its environment.
    LeftRunning(&'a str),
    /// The agent in a pane, by the token it gave.
    Token(&'a crate::delegation::Authenticated),
}

/// What an API request says beside the request `zeno msg` would send.
#[derive(Clone, Copy, Default)]
pub(crate) struct FromApi<'a> {
    pub(crate) cause: Option<&'a Cause>,
    /// The pane a post is about.
    pub(crate) about: Option<&'a str>,
}

/// [`handle`], for an API request: the events of a post or an acknowledgement done
/// here carry its correlation id. One carried to another machine causes none here; its entries
/// arrive as that machine sends them.
pub(crate) fn handle_api(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    api: FromApi<'_>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    handle_inner(shared, request, By::Anyone, api, None, hung_up)
}

/// Changes a group kept here as Zeno, for a plugin, held to no group's `membership`.
pub(crate) fn change_as_zeno(shared: &Arc<Shared>, asked: Asked) -> Reply {
    let panes = Panes::of(shared);
    let zeno = zeno_msg::ZENO.to_string();
    let caller = Caller { at_ms: now_ms(), elsewhere: Some(zeno), ..Caller::default() };
    shared.messages().service.called(&panes);
    let reply = respond(shared, &caller, asked, &|| false, &panes, RequestContext::default());
    naming_the_panes(shared, reply, &panes)
}

/// A group's log as a pane shows it.
pub(crate) struct Conversation {
    pub(crate) target: proto::ConversationTarget,
    /// Whether the person is in the group, so that they may read it and post to it.
    pub(crate) has_person: bool,
}

/// Why a name gives no conversation.
pub(crate) enum NoConversation {
    NoGroup,
    /// Groups on several machines go by the name: each as this daemon names it.
    Several(Vec<String>),
    /// The daemon keeping the group has not said which daemon it is.
    HomeUnknown,
}

/// The machine `group` is kept on, or none when it is kept here or nothing here knows it.
pub(crate) fn kept_on(shared: &Shared, group: &str) -> Option<String> {
    // A statement of its own, so the messages are let go before the links are read.
    let held = {
        let messages = shared.messages();
        let held = messages.service.locate(group);
        held.map(|group| messages.service.home_of(&group))
    };
    held.unwrap_or_else(|_| shared.api.linked.group(group).map(|(home, _)| home.peer.name))
}

/// `asked` in the names `peer` knows its group and everybody in it by.
pub(crate) fn in_names_of(shared: &Shared, peer: &zeno_msg::Peer, asked: Asked) -> Asked {
    let panes = Panes::of(shared);
    let carried = carry::outward(&shared.messages().service, asked, &panes, &peer.name);
    carry::inward(&peer.turned_around(), carried)
}

/// [`handle`], authenticated by a delegated attachment token.
pub(crate) fn handle_delegated(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    delegated: &crate::delegation::Authenticated,
    connection: Option<u64>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    handle_inner(shared, request, By::Token(delegated), FromApi::default(), connection, hung_up)
}

fn handle_inner(
    shared: &Arc<Shared>,
    request: proto::MsgRequest,
    by: By<'_>,
    api: FromApi<'_>,
    connection: Option<u64>,
    hung_up: &dyn Fn() -> bool,
) -> Handled {
    let caller = caller_of(request.caller.unwrap_or_default());
    let Some(mut asked) = request.request else { return Handled::Reply(Reply::unsupported()) };
    // Only a machine carrying the person's request says which pane posted it; this daemon finds
    // its own callers' (`Messaging::via_pane`).
    if let Asked::Post(post) = &mut asked {
        post.via_pane = None;
    }
    if let Asked::Peer(peer) = &asked {
        return Handled::Reply(peer::hold(shared, &peer.name, &peer.socket, hung_up));
    }
    let panes = Panes::of(shared);
    // Only where the pane would have decided who is asking: a caller that names itself, with
    // `--as` or a join's `--name`, or holds a wake socket of its own, is that sender whatever became
    // of the pane.
    let named = match &asked {
        Asked::Join(join) if join.name.is_some() => join.name.as_deref(),
        _ => caller.as_name.as_deref(),
    };
    let names_itself = named.is_some();
    if let Some(pane) = pane_of_caller(&caller)
        && !names_itself
        && caller.wake_socket.is_none()
        && !panes.exists(pane)
    {
        let outcome = if matches!(asked, Asked::Post(_)) {
            "The message was not sent."
        } else {
            "The request was refused."
        };
        let reason = format!(
            "the pane named by ZENO_PANE ({pane}) is closed or unknown to this daemon, so \
             this would have been the person's. {outcome} `zeno msg --as NAME` asks as NAME."
        );
        return Handled::Reply(refused_as("", "pane_closed", &reason));
    }
    // A delegated token acts strictly as its pane's agent. Never let a temporarily undetected
    // agent fall through to `@human`, nor name itself `@human` with no agent to mark that with.
    if let By::Token(auth) = by
        && named.is_none_or(|name| name == zeno_msg::HUMAN)
        && !panes.agent_in(&auth.pane)
    {
        return Handled::Reply(refused_as(
            "",
            "pane_unavailable",
            &format!(
                "pane {} has no active agent right now, so a delegated request cannot act as it",
                auth.pane
            ),
        ));
    }
    // By `panes`, whatever the daemon found a moment ago: an agent's pane may be restarting, or
    // closed, by now.
    if let Some(refusal) =
        not_the_human(&shared.messages().service, by, &caller, names_itself, &asked, &panes)
    {
        return Handled::Reply(refusal);
    }
    // Before the request too, so that a pair group it makes is named by what panes are called now.
    shared.messages().service.called(&panes);
    let carriable = carry::may_carry(&shared.messages().service, &caller, &asked, &panes);
    let kept = carriable.then(|| asked.clone());
    // A hook's held read hands nothing over yet: its ack, once the messages are printed, does.
    let reading = matches!(&asked, Asked::Read(read) if !read.held);
    let delegated = match by {
        By::Token(auth) => Some(auth),
        By::Anyone | By::Agent | By::LeftRunning(_) => None,
    };
    let context = RequestContext { api, delegated, connection };
    let reply = respond(shared, &caller, asked, hung_up, &panes, context);
    let handed = std::mem::take(&mut shared.messages().handed);
    for (name, authors, no_reply_from) in handed {
        waits::heard(shared, &name, &authors);
        waits::heard_no_reply(shared, &name, &no_reply_from);
    }
    if reading
        && let Some(Detail::Msg(answer)) = reply.detail.as_deref()
        && let Some(Answer::Entries(entries)) = &answer.answer
    {
        let posts =
            entries.groups.iter().flat_map(|g| &g.entries).filter_map(|entry| match &entry.what {
                Some(msg_answer::entry::What::Post(message)) => Some(message),
                _ => None,
            });
        let authors = posts.clone().map(|message| message.author.clone()).collect::<Vec<_>>();
        let no_reply_from = zeno_msg::stood_down_by(
            &answer.caller,
            posts.map(|message| (message.author.as_str(), message.to.as_slice(), message.no_reply)),
        );
        waits::heard(shared, &answer.caller, &authors);
        waits::heard_no_reply(shared, &answer.caller, &no_reply_from);
    }
    shared.messages().note_joined();
    if let Some(mut asked) = kept
        && let Some(destination) = carry::destination(shared, &caller, &asked, &reply, &panes)
    {
        if let Asked::Post(post) = &mut asked {
            post.via_pane = shared.messages().service.via_pane(&caller, zeno_msg::HUMAN, &panes);
        }
        let asked =
            carry::outward(&shared.messages().service, asked, &panes, destination.machine());
        return Handled::Carrying(Box::new(Carrying {
            destination,
            asked,
            fallback: reply,
            panes,
        }));
    }
    let reply = naming_the_human(shared, reply);
    Handled::Reply(naming_the_panes(shared, reply, &panes))
}

/// Refuses a `msg` request that came through a harness's server, which cannot say which pane it
/// is from: acted on, it would post and read as whichever session started that server.
pub(crate) fn through_server(
    request: &proto::MsgRequest,
    server: &crate::attribution::Server,
) -> Reply {
    let pane = request.caller.as_ref().and_then(|caller| caller.pane.as_deref()).unwrap_or("");
    crate::attribution::request_through_server(pane, server);
    refused_as("", "shared_server", &server.refusal(crate::attribution::Asked::Request))
}

/// Refuses a read or a wait from `nearest`, an agent nested in `pane`, which runs `own`: taken,
/// it would hand the messages of the pane's agent to the nested one, and mark them read.
pub(crate) fn from_nested(pane: &str, own: &str, nearest: &crate::attribution::Nearest) -> Reply {
    crate::attribution::request_from_nested(pane, own, nearest);
    let reason = format!(
        "pane {pane} runs {own}, and this request came from another {} (pid {}), outside the \
         process group the pane's own agent runs in. It inherited the pane's environment, so a \
         read or a wait would take the messages of the pane's agent; it may still post as the \
         pane. `env -u ZENO_PANE -u ZENO_PANE_TOKEN` in front of the nested command makes it \
         a session of its own",
        nearest.agent, nearest.pid
    );
    refused_as("", "nested_agent", &reason)
}

/// A request from an agent nested in the pane its caller names, as the daemon takes it. One that
/// acts as the pane speaks for the pane's agent and carries the pane alone: the nested session's
/// own wake socket would replace the pane's participant's, and a wake sent there ends with the nested
/// session. One that names another participant, with `--as` or `join --name`, is the nested
/// session's own and carries its wake socket without claiming the pane. The same holds once
/// that wake socket is `its_own` participant's, a session that joined under a name of its own.
pub(crate) fn as_nested(mut request: proto::MsgRequest, its_own: bool) -> proto::MsgRequest {
    let joins_as = matches!(&request.request, Some(Asked::Join(join)) if join.name.is_some());
    if let Some(caller) = request.caller.as_mut() {
        if its_own || caller.as_name.is_some() || joins_as {
            caller.pane = None;
        } else {
            caller.wake_socket = None;
        }
    }
    request
}

/// Takes the caller's wake socket from the paths its environment named, with the harness whose
/// adapter declares it and the wake it declares now, which the participant keeps. The wake socket of
/// the harness its hooks name (`harness`), when that harness declares one and the caller offers
/// it; with none named, as [`wake_socket_among`] chooses among the wake sockets of every harness in use.
/// Only a path in a variable some adapter declares is looked at, and only to see that it is a
/// socket. A wake socket a caller gives itself brings no wake: only an adapter says what a wake is.
///
/// Returns the variable that named a wake socket, when the caller comes out of this with none.
pub(crate) fn choose_wake_socket(
    shared: &Shared,
    manifests: &Manifests,
    request: &mut proto::MsgRequest,
) -> Option<String> {
    let caller = request.caller.as_mut()?;
    let offered = std::mem::take(&mut caller.offered);
    let named = caller.harness.take().filter(|named| !named.is_empty());
    if let Some(wake_socket) = caller.wake_socket.as_mut() {
        wake_socket.wake.clear();
        return None;
    }
    if offered.is_empty() {
        return None;
    }
    // A harness's own wake socket, as its adapter declares it, when the caller offers it.
    let wake_socket_of = |harness: &str| {
        let adapter = manifests.adapter_for(harness)?;
        let declared = adapter.wake_socket()?;
        let offer = offered.iter().find(|offer| offer.variable == declared.environment)?;
        Some(Candidate {
            harness: harness.to_string(),
            socket: &offer.socket,
            variable: &offer.variable,
            inode: wake_socket::socket_inode(&offer.socket)?,
            wake: declared.wake.clone(),
        })
    };
    let pane = caller.pane.clone().filter(|pane| !pane.is_empty());
    // A harness's hooks know which harness they are; one with no wake socket has none.
    let chosen = if let Some(named) = named.as_deref() {
        Ok(wake_socket_of(named))
    } else {
        let candidates: Vec<Candidate> =
            manifests.adapters().into_iter().filter_map(|(id, _)| wake_socket_of(id)).collect();
        let in_its_pane = || {
            let agent = agent_in_pane(shared, pane.as_deref()?)?;
            wake_socket_of(&agent)
        };
        wake_socket_among(&candidates, in_its_pane, wake_socket::alive)
    };
    match chosen {
        Ok(chosen) => {
            caller.wake_socket = chosen.map(|chosen| proto::msg_request::Inbox {
                socket: chosen.socket.to_string(),
                inode: chosen.inode,
                harness: chosen.harness,
                variable: chosen.variable.to_string(),
                wake: chosen.wake,
            });
        }
        Err(unsure) => log::warn(
            "msg.wake_socket.unchosen",
            fields! {
                "pane" => pane.as_deref().unwrap_or(""),
                "error" => unsure,
                "impact" => "the caller is taken for its pane's agent for this one request, or \
                             is refused in no pane, and is not woken through a wake socket",
                "check" => "that the harness's hooks pass `--harness <its id>` to zeno msg",
            },
        ),
    }
    if caller.wake_socket.is_some() {
        return None;
    }
    manifests.adapters().into_iter().find_map(|(_, adapter)| {
        let declared = &adapter.wake_socket()?.environment;
        offered.iter().any(|offer| offer.variable == *declared).then(|| declared.clone())
    })
}

/// A socket a caller offered, in the variable a harness's adapter declares, as that harness's
/// wake socket.
#[derive(Debug, Clone, PartialEq)]
struct Candidate<'a> {
    harness: String,
    socket: &'a str,
    variable: &'a str,
    inode: u64,
    wake: String,
}

/// Which of `candidates`, the wake sockets the harnesses in use declare among those a caller offered,
/// is its own when its hooks did not say. The only socket; else, of several, the only one
/// `accepting` a connection, since a session that has ended leaves its socket's variable behind
/// in what it started; else the wake socket of the agent detected in the caller's pane
/// (`in_its_pane`), if it is one of those sockets. One socket that two harnesses declare with
/// different wakes takes the pane's word too. A session started inside another's offers both
/// sessions' wake sockets, and the outer one is not the caller: when nothing says which is, the
/// caller has none, with why.
fn wake_socket_among<'a>(
    candidates: &[Candidate<'a>],
    in_its_pane: impl FnOnce() -> Option<Candidate<'a>>,
    accepting: impl Fn(&str, u64) -> bool,
) -> Result<Option<Candidate<'a>>, &'static str> {
    let mut sockets: Vec<(&str, u64)> =
        candidates.iter().map(|candidate| (candidate.socket, candidate.inode)).collect();
    sockets.sort_unstable();
    sockets.dedup();
    let several = sockets.len() > 1;
    if several {
        sockets.retain(|&(socket, inode)| accepting(socket, inode));
    }
    match sockets[..] {
        [] if several => {
            return Err(
                "several harnesses' wake sockets are in its environment, and none accepts a \
                        connection",
            );
        }
        [] => return Ok(None),
        [one] => {
            let mut declaring =
                candidates.iter().filter(|candidate| (candidate.socket, candidate.inode) == one);
            let first = declaring.next().expect("a socket comes from a candidate");
            if declaring.all(|other| other.wake == first.wake) {
                return Ok(Some(first.clone()));
            }
        }
        _ => {}
    }
    let unsure = if sockets.len() == 1 {
        "two harnesses in use declare its wake socket's variable with different wakes, and no agent \
         detected in its pane says which it runs"
    } else {
        "several harnesses' wake sockets in its environment accept a connection, and neither its \
         hooks nor the agent in its pane says which is its own"
    };
    in_its_pane()
        .filter(|candidate| sockets.contains(&(candidate.socket, candidate.inode)))
        .map(Some)
        .ok_or(unsure)
}

/// The refusal of `asked` when it would be taken as the person's, though `by` is an agent: a post
/// from under one that nothing marks as the agent's, or anything else that acts for somebody and
/// does not say who.
fn not_the_human(
    service: &Messaging<Files>,
    by: By<'_>,
    caller: &Caller,
    names_itself: bool,
    asked: &Asked,
    panes: &Panes,
) -> Option<Reply> {
    use proto::msg_request::read::Hook;
    let reason = match by {
        By::Anyone | By::Token(_) => return None,
        By::Agent if matches!(asked, Asked::Post(_)) => {
            let reason = "this post comes from under an agent the daemon finds in no pane right \
                          now, so it would read as the person's own. Post it with --as NAME, or \
                          again once `zeno window` shows the agent in its pane";
            return service
                .is_the_persons(caller, panes)
                .then(|| refused_as("", "not_the_human", reason));
        }
        By::Agent => "this comes from under an agent the daemon finds in no pane right now, and \
                      names nobody, so it would be done as the person. Say who with --as NAME \
                      (--as @human for the person), or ask again once `zeno window` shows the \
                      agent in its pane"
            .to_string(),
        By::LeftRunning(marker) => format!(
            "this seems to come from something an agent left running: {marker} is set, and Zeno \
             cannot find the session it is from. It names nobody, so it would be taken as the \
             person's. Say who with --as NAME, or --as @human if you are the person"
        ),
    };
    let acts_for_somebody = match asked {
        Asked::Who(_) | Asked::Log(_) | Asked::Groups(_) => false,
        // A hook's is for the agent in its pane, or for nobody.
        Asked::Read(read) => read.hook() == Hook::None,
        Asked::Ack(ack) => !ack.hook,
        _ => true,
    };
    (acts_for_somebody && !names_itself && service.is_person(caller, panes))
        .then(|| refused_as("", "not_the_human", &reason))
}

/// The agent detected in `pane`, by id.
fn agent_in_pane(shared: &Shared, pane: &str) -> Option<String> {
    let session = shared.lock();
    let agents = session.each_pane(|held| {
        (held.record.pane == pane).then(|| held.record.harness.clone()).flatten()
    });
    agents.into_iter().flatten().next()
}

/// Whether `wake_socket`, a nested agent's own, is that of a participant other than the one in `pane`:
/// a nested session that joined under a name of its own. A store from before nested agents were
/// told apart may have given the pane's participant that wake socket, and that one is the pane's.
pub(crate) fn wake_socket_of_its_own(
    shared: &Shared,
    wake_socket: &proto::msg_request::Inbox,
    pane: &str,
) -> bool {
    let wake_socket = WakeSocket {
        socket: wake_socket.socket.clone(),
        inode: wake_socket.inode,
        harness: wake_socket.harness.clone(),
        wake: wake_socket.wake.clone(),
    };
    let messages = shared.messages();
    messages
        .service
        .holding_wake_socket(&wake_socket)
        .is_some_and(|held| held.pane.as_deref() != Some(pane))
}

/// The answer, saying what each participant named after its pane is called, for it to be shown
/// by: `otter` rather than `p29te12q4t` alone. After the request, which may have made one. An
/// answer carried from another machine already says what that machine calls its names.
fn naming_the_panes(shared: &Shared, mut reply: Reply, panes: &Panes) -> Reply {
    if let Some(Detail::Msg(answer)) = reply.detail.as_deref_mut() {
        answer.called.extend(shared.messages().service.called(panes));
    }
    reply
}

/// The answer, saying what to call the human where it is shown (MIP-4, section 10). Read from
/// the session, which keeps it with the app's other settings, and never with the messages lock
/// held.
fn naming_the_human(shared: &Shared, mut reply: Reply) -> Reply {
    if let Some(Detail::Msg(answer)) = reply.detail.as_deref_mut()
        && let Some(name) = shared.lock().human_name()
    {
        name.clone_into(&mut answer.human_name);
    }
    reply
}

/// A request made on `peer`'s machine, carried here: by the person, done as the human, or by
/// `agent` there, done as that agent. The group's policy decides whether it can make the change.
pub(crate) fn carried(
    shared: &Arc<Shared>,
    peer: &zeno_msg::Peer,
    asked: Asked,
    agent: Option<&str>,
    hung_up: &dyn Fn() -> bool,
) -> Reply {
    let asked = carry::inward(peer, asked);
    let verb = carry::verb(&asked);
    log::info(
        "msg.carried",
        fields! { "machine" => peer.name, "verb" => verb, "agent" => agent.unwrap_or_default() },
    );
    let panes = Panes::of(shared);
    let mut caller = Caller { at_ms: now_ms(), ..Caller::default() };
    if let Some(agent) = agent {
        if carry::carried_to_its_home(&asked).is_none() {
            let words = format!("{verb} is not done here for an agent on another machine");
            return refused_as("", "not_carried", &words);
        }
        if let Err(refusal) = zeno_msg::check_participant(agent) {
            return refused("", &refusal);
        }
        caller.elsewhere = Some(peer.inward(agent));
    }
    let reply = respond(shared, &caller, asked, hung_up, &panes, RequestContext::default());
    naming_the_panes(shared, reply, &panes)
}

#[derive(Clone, Copy, Default)]
struct RequestContext<'a> {
    api: FromApi<'a>,
    delegated: Option<&'a crate::delegation::Authenticated>,
    connection: Option<u64>,
}

/// Answers `asked` on this machine, as `caller`.
fn respond(
    shared: &Arc<Shared>,
    caller: &Caller,
    asked: Asked,
    hung_up: &dyn Fn() -> bool,
    panes: &Panes,
    context: RequestContext<'_>,
) -> Reply {
    let reply = match asked {
        Asked::Post(post) => posting(shared, caller, &post, panes, context.api),
        Asked::Resume(resume) => resuming(shared, caller, &resume.group, panes),
        Asked::Wait(wait) => waiting(shared, caller, &wait, hung_up, panes, context.delegated),
        Asked::Log(log) if log.follow => following(shared, log, hung_up),
        Asked::Join(join) => joining(shared, caller, &join, panes),
        Asked::Leave(leave) => leaving(shared, caller, &leave, panes),
        Asked::Who(who) => whoing(shared, &who, panes),
        Asked::GroupNew(new) => grouping(shared, caller, new, panes),
        Asked::GroupMembers(members) => membering(shared, caller, &members, panes),
        Asked::GroupDelete(delete) => deleting(shared, caller, &delete.group, panes),
        Asked::Peer(_) => {
            refused_as("", "not_carried", "a link is held by the daemon it is asked of")
        }
        asked => {
            // A hook's held read moves nothing; its ack moves the place once the hook printed.
            let read = match &asked {
                Asked::Read(read) => !read.held,
                Asked::Ack(ack) => ack.hook,
                _ => false,
            };
            let hook = matches!(&asked, Asked::Read(read) if read.hook() != proto::msg_request::read::Hook::None);
            let (reply, told, telling) = {
                let mut messages = shared.messages();
                messages.cause = context.api.cause.cloned();
                let reply = messages.answer(caller, asked, panes, context.connection);
                messages.appended();
                messages.cause = None;
                // A ring still in a prompt is taken back once what it was for is read, before the
                // next Return anybody presses sends it.
                if hook || (read && !(messages.left.is_empty() && messages.rung.is_empty())) {
                    shared.doorbell.nudge();
                }
                (reply, messages.take_told(), std::mem::take(&mut messages.telling))
            };
            // What a member holds changes with this, and is told once the doorbell looks again.
            if holding::wanted(shared) {
                shared.doorbell.nudge();
            }
            tell_human(shared, told);
            peer::tell(shared, &telling);
            reply
        }
    };
    let told = shared.messages().take_told();
    tell_human(shared, told);
    reply
}

/// Deletes a group kept here (MIP-4, section 8; Fencil: messaging-group-policy-as-data). Its
/// follows are woken to find it gone, the
/// waits kept to it end, the windows hear nothing waits for the human there, and each machine
/// with a member is told to forget its replica.
fn deleting(shared: &Arc<Shared>, caller: &Caller, group: &str, panes: &Panes) -> Reply {
    let (result, told) = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return refused_as("", "handing_over", HANDING_OVER);
        }
        let result = messages.service.group_delete(caller, group, panes);
        if let Ok(deleted) = &result {
            messages.let_go(&deleted.ended);
            messages.told.push(nothing_waits(&deleted.group));
            messages.appended();
        }
        (result, messages.take_told())
    };
    tell_human(shared, told);
    let deleted = match result {
        Ok(deleted) => deleted,
        Err(refusal) => return refused("", &refusal),
    };
    if let Some(error) = &deleted.unsaved {
        kept_nothing(&Refusal::Store { error: error.clone() });
    }
    log::info(
        "msg.group.deleted",
        fields! {
            "by" => deleted.by,
            "group" => deleted.group,
            "entries" => deleted.entries,
            "let_go" => deleted.let_go.join(","),
        },
    );
    peer::forget(shared, &deleted.forget, &deleted.group);
    let answer = Answer::Deleted(msg_answer::Deleted {
        group: deleted.group,
        entries: deleted.entries,
        let_go: deleted.let_go,
    });
    answered(deleted.by, answer)
}

/// The questions in one of the human's groups the windows were told have their answer, and the
/// group's newest number and the human's place there when they were read.
#[derive(Debug)]
struct AnsweredTold {
    read_at: (Option<u64>, Option<u64>),
    questions: Vec<u64>,
}

/// What waits for the human, as the service decided it, for the windows to be told.
#[derive(Debug, Default)]
pub(crate) struct Told {
    order: u64,
    notices: Vec<msg_answer::Notice>,
    messaging_changed: bool,
}

/// Tells the windows attending this daemon what waits for the human now. The session is
/// locked here and never with the messages lock held, so [`Told::order`] is what keeps two
/// requests that raced to this point from leaving the older word standing.
fn tell_human(shared: &Shared, told: Told) {
    if !told.notices.is_empty() || told.messaging_changed {
        let mut session = shared.lock();
        session.tell_human(told.order, told.notices);
        if told.messaging_changed {
            session.emit(proto::event::Event::MessagingChanged(proto::MessagingChanged {}));
        }
    }
}

pub(crate) fn refresh_conversation_targets(shared: &Shared) {
    let told = {
        let mut messages = shared.messages();
        messages.tellings += 1;
        Told { order: messages.tellings, notices: messages.human(), messaging_changed: false }
    };
    tell_human(shared, told);
}

/// Nothing waits for the human in a group they left or someone deleted.
fn nothing_waits(group: &str) -> msg_answer::Notice {
    msg_answer::Notice { group: group.to_string(), ..msg_answer::Notice::default() }
}

fn exact_group(
    service: &Messaging<Files>,
    group: Option<&str>,
    exact: bool,
) -> Result<(), Refusal> {
    let group = group.unwrap_or_default();
    if exact && !service.human_is_in(group) {
        return Err(Refusal::NoSuchGroup { group: group.to_string() });
    }
    Ok(())
}

fn log_page(service: &Messaging<Files>, log: &proto::msg_request::Log) -> Result<Paged, Refusal> {
    exact_group(service, Some(&log.group), log.exact_group)?;
    service.log_page(&log.group, &Page { since: log.since, before: log.before, newest: log.newest })
}

fn group_entries(group: String, paged: &Paged, behind: Option<String>) -> msg_answer::GroupEntries {
    msg_answer::GroupEntries {
        group,
        entries: paged.entries.iter().map(entry_of).collect(),
        behind,
        earlier: paged.earlier,
    }
}

/// Answers a follow of a log once its group has an entry after `since`, at once if it already
/// does, or once the machine its replica is behind changes from what it was when the follow
/// began: a link dropping or coming back is said with no entries. It is woken by whatever may
/// have appended, and looks up every [`LOOK_UP`] to see whether its caller has gone and whether
/// the link moved, which wakes nothing.
fn following(shared: &Shared, log: proto::msg_request::Log, hung_up: &dyn Fn() -> bool) -> Reply {
    if log.before.is_some() {
        return refused_as(
            "",
            "bad_page",
            "a follow waits for entries after `since`, so it takes no `before`",
        );
    }
    let behind_now = |messages: &Messages| messages.service.behind(&log.group).map(str::to_string);
    let began = behind_now(&shared.messages());
    loop {
        let woken = {
            let mut messages = shared.messages();
            if messages.handing_over {
                return ended_by_handover();
            }
            let behind = behind_now(&messages);
            match log_page(&messages.service, &log) {
                Err(refusal) => return refused("", &refusal),
                Ok(paged) if !paged.entries.is_empty() || behind != began => {
                    let groups = vec![group_entries(log.group, &paged, behind)];
                    return answered(
                        String::new(),
                        Answer::Entries(msg_answer::Entries { groups }),
                    );
                }
                Ok(_) => {}
            }
            let (wake, woken) = mpsc::channel();
            messages.follows.push(wake);
            log::debug("msg.following", fields! { "since" => log.since });
            woken
        };
        loop {
            match woken.recv_timeout(LOOK_UP) {
                Ok(()) => break,
                Err(RecvTimeoutError::Disconnected) => return ended_by_handover(),
                Err(RecvTimeoutError::Timeout) if hung_up() => {
                    return refused_as("", "timed_out", "the caller hung up");
                }
                Err(RecvTimeoutError::Timeout) if behind_now(&shared.messages()) != began => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

fn ended_by_handover() -> Reply {
    refused_as("", "ended", "the daemon is handing over; ask again")
}

/// Wakes a change made, sorted under the service's lock to be delivered once it is let go.
#[derive(Debug, Default)]
pub(crate) struct Holding {
    sending: Vec<Wake>,
    ringing: Vec<String>,
    ring_reply: Option<mpsc::Receiver<Vec<doorbell::Came>>>,
    deferred: Vec<Deferral>,
    /// What waits for the human now, for the windows attending this daemon.
    told: Told,
    /// How members on other machines were reached, as their machine answered.
    elsewhere: Vec<msg_answer::Reached>,
}

/// What delivering a [`Holding`] came to: who could not be woken, and who is left for the
/// doorbell and until what; and for members on other machines, how their machine reached them.
#[derive(Debug, Default)]
struct Rang {
    failed: Vec<String>,
    deferred: Vec<Deferral>,
    elsewhere: Vec<msg_answer::Reached>,
}

/// A wake left for the doorbell, for whom and until what.
#[derive(Debug)]
struct Deferral {
    name: String,
    until: msg_answer::Until,
    /// What its agent's prompt showed when the doorbell looked to ring it just now, in words.
    held: Option<String>,
}

impl Rang {
    /// Takes in what a further delivery came to.
    fn add(&mut self, more: Rang) {
        self.failed.extend(more.failed);
        self.deferred.extend(more.deferred);
        self.elsewhere.extend(more.elsewhere);
    }
}

impl Deferral {
    fn until(name: &str, until: msg_answer::Until) -> Deferral {
        Deferral { name: name.to_string(), until, held: None }
    }
}

impl Messages {
    /// Ends each answered wait with what it was told.
    pub(crate) fn end_waits(&mut self, answered: &[AnsweredWait]) {
        for answered in answered {
            self.delegated_waits.remove(&answered.ticket);
            if let Some(wait) = self.waits.remove(&answered.ticket) {
                let _ = wait.send(WaitEnded::Ready(vec![notice_of(&answered.notice)]));
            }
        }
    }

    /// Ends the waits of members a group kept elsewhere let go of, as a leave ends its own.
    pub(crate) fn let_go(&mut self, tickets: &[u64]) {
        for ticket in tickets {
            self.delegated_waits.remove(ticket);
            if let Some(wait) = self.waits.remove(ticket) {
                let _ = wait.send(WaitEnded::Left);
            }
        }
    }

    /// Cancels any in-flight `msg wait` registered under a revoked or replaced delegated grant.
    pub(crate) fn cancel_delegated_waits(&mut self, revoked: &[u64]) {
        let tickets: Vec<u64> = self
            .delegated_waits
            .iter()
            .filter_map(|(ticket, grant)| revoked.contains(grant).then_some(*ticket))
            .collect();
        for ticket in tickets {
            self.delegated_waits.remove(&ticket);
            self.service.cancel_wait(ticket);
            if let Some(wait) = self.waits.remove(&ticket) {
                let _ = wait.send(WaitEnded::Revoked);
            }
        }
    }

    /// Whether a wake for `name` about `group` is on its way: waiting to be rung, rung and not yet
    /// taken, or handed to its session by command.
    fn wakes_for(&self, name: &str, group: &str) -> bool {
        self.pending.iter().any(|wake| wake.name == name && wake.notice.group == group)
            || self.delivering(name, group)
    }

    /// Whether a wake for `name` about `group` is past waiting: being rung, or rung and not yet
    /// taken.
    fn delivering(&self, name: &str, group: &str) -> bool {
        self.in_hand.contains(&(name.to_string(), group.to_string()))
            || self
                .initial_rings
                .iter()
                .flat_map(|request| &request.wakes)
                .any(|wake| wake.name == name && wake.notice.group == group)
            || self.rung.iter().any(|rung| rung.is_for(name, group))
    }

    /// Whether a wake for `name` about `group` is on its way to an agent at work, rather than
    /// waiting for it to be idle. A look takes in hand only a wake it may ring now.
    fn rings_at_work(&self, name: &str, group: &str) -> bool {
        self.in_hand.contains(&(name.to_string(), group.to_string()))
            || self
                .pending
                .iter()
                .chain(self.initial_rings.iter().flat_map(|request| &request.wakes))
                .chain(self.rung.iter().map(doorbell::Rung::wake))
                .any(|wake| {
                    wake.name == name && wake.notice.group == group && doorbell::is_urgent(wake)
                })
    }

    /// A wake that `wake` is left to while a doorbell look has it in hand, told by what held it at
    /// the look before, which is still recorded: nothing has been rung yet, and the look most
    /// likely finds the same again. Nothing when no look holds it, when it was rung already, or
    /// when nothing held it before, which is a look ringing it first.
    fn held_in_hand(&self, wake: &Wake, pane: &str) -> Option<Deferral> {
        let (name, group) = (&wake.name, &wake.notice.group);
        let rung = self.rung.iter().any(|rung| rung.is_for(name, group));
        if rung || !self.in_hand.contains(&(name.clone(), group.clone())) {
            return None;
        }
        let held = self.held.get(pane)?;
        Some(Deferral {
            held: Some(held.why().into_owned()),
            ..Deferral::until(name, msg_answer::Until::Prompt)
        })
    }

    /// Says, on each of `members` here, what waits on it unread and why, in `group` or in every
    /// group: what the stall watch would say of it, said whenever somebody asks.
    fn unread(&mut self, members: &mut [zeno_msg::Member], group: Option<&str>, panes: &Panes) {
        let waiting = stalls::members(self, panes);
        let called = stalls::called(self, panes, &waiting);
        let now_ms = now_ms();
        for member in members {
            if zeno_msg::split_machine(&member.name).is_none() {
                member.receives_at_work = Some(self.service.hooked(&member.name, now_ms, panes));
                member.prompt_unreachable = Some(plugin_posts::prompt_unreachable(
                    &self.service,
                    panes,
                    &member.name,
                    group,
                    now_ms,
                ));
                member.state_since_ms = member
                    .pane
                    .as_deref()
                    .and_then(|pane| panes.get(pane))
                    .and_then(|seen| seen.blocked_since_ms.or(seen.state_since_ms));
            }
            member.unread = waiting
                .iter()
                .filter(|held| held.holding.name == member.name)
                .filter(|held| group.is_none_or(|group| held.holding.group == group))
                .map(|held| zeno_msg::Unread {
                    group: held.holding.group.clone(),
                    first: held.holding.first,
                    first_at_ms: held.holding.first_at_ms,
                    authors: held.holding.authors.clone(),
                    why: stalls::unread_why(held, &called),
                })
                .collect();
        }
    }

    /// How many wakes wait to be rung.
    pub(crate) fn waiting(&self) -> usize {
        self.pending.len()
    }

    /// Ends the waits a change answered and sorts its wakes: sent now, rung now, or left for the
    /// doorbell. Under the lock, so a wait's answer and the service's record of it cannot part.
    pub(crate) fn hold(
        &mut self,
        wakes: &[Wake],
        answered: &[AnsweredWait],
        panes: &Panes,
    ) -> Holding {
        self.end_waits(answered);
        let now = clock::now();
        let mut holding = Holding::default();
        let mut ready = Vec::new();
        for wake in wakes {
            let pane = match &wake.via {
                Via::Pane(pane) => pane,
                Via::Human => {
                    self.told.push(self.for_human(&wake.notice));
                    continue;
                }
                Via::WakeSocket(_) => {
                    holding.sending.push(wake.clone());
                    continue;
                }
            };
            // A post to an idle agent woken already wakes it again, and just after a ring the agent
            // still reads idle: the ring on its way covers this one. Only an urgent post makes a
            // second.
            let urgent = doorbell::is_urgent(wake);
            if !urgent && self.delivering(&wake.name, &wake.notice.group) {
                holding.deferred.extend(self.held_in_hand(wake, pane));
                continue;
            }
            // A later wake for a group stands for any earlier one still waiting to ring: its
            // notice covers everything unread there.
            self.pending.retain(|earlier| {
                earlier.name != wake.name || earlier.notice.group != wake.notice.group
            });
            // A pane whose agent has not been found yet waits for it like a busy one.
            let ringing = panes.get(pane).map(|seen| doorbell::may_ring(seen, now, urgent, None));
            let until = match ringing {
                Some(Now::Ring) => {
                    holding.ringing.push(wake.name.clone());
                    ready.push(wake.clone());
                    continue;
                }
                Some(Now::AtIdle) => msg_answer::Until::Idle,
                Some(Now::Unblocked) => msg_answer::Until::Unblocked,
                Some(Now::Reading) => msg_answer::Until::Reading,
                Some(Now::At(..)) => msg_answer::Until::Prompt,
                None => msg_answer::Until::Agent,
            };
            holding.deferred.push(Deferral::until(&wake.name, until));
            self.pending.push(wake.clone());
        }
        if !ready.is_empty() {
            let (reply, receive) = mpsc::channel();
            self.initial_rings.push(doorbell::RingRequest { wakes: ready, reply });
            holding.ring_reply = Some(receive);
        }
        self.appended();
        holding.told = self.take_told();
        holding
    }
}

/// Delivers what [`Messages::hold`] sorted, with the service's lock let go.
fn ring(shared: &Shared, holding: Holding) -> Rang {
    let Holding { sending, ringing, ring_reply, mut deferred, told, elsewhere } = holding;
    tell_human(shared, told);
    shared.doorbell.nudge();
    let came = ring_reply.as_ref().and_then(|reply| shared.doorbell.initial_outcomes(reply));
    let mut failed_rings = Vec::new();
    for (index, name) in ringing.into_iter().enumerate() {
        match came.as_ref().and_then(|came| came.get(index)) {
            Some(doorbell::Came::Rang | doorbell::Came::Dropped) => {}
            Some(doorbell::Came::Refused) => failed_rings.push(name),
            came => deferred.push(Deferral {
                name,
                until: msg_answer::Until::Prompt,
                held: match came {
                    Some(doorbell::Came::Waits(held)) => {
                        held.as_ref().map(|held| held.why().into_owned())
                    }
                    _ => None,
                },
            }),
        }
    }
    let (failed, untried) = wake(shared, &sending);
    if !failed.is_empty() || !untried.is_empty() {
        let mut messages = shared.messages();
        if !messages.handing_over {
            for wake in &untried {
                if let Err(refusal) = messages.service.not_tried(wake) {
                    kept_nothing(&refusal);
                }
                messages.untried.insert((wake.name.clone(), wake.notice.group.clone()));
            }
            for wake in &failed {
                if let Err(refusal) = messages.service.delivered(wake, false) {
                    kept_nothing(&refusal);
                }
            }
        }
    }
    if !untried.is_empty() {
        shared.doorbell.nudge();
    }
    deferred.extend(untried.iter().map(|wake| Deferral {
        held: Some("the daemon is still starting".to_string()),
        ..Deferral::until(&wake.name, msg_answer::Until::Agent)
    }));
    let failed = failed.iter().map(|wake| wake.name.clone()).chain(failed_rings).collect();
    Rang { failed, deferred, elsewhere }
}

/// Makes the wakes that were not tried before the manifests loaded, once they have, and says how
/// long to leave it before looking again.
fn wake_untried(shared: &Shared) -> Duration {
    if shared.messages().untried.is_empty() {
        return doorbell::IDLE;
    }
    if shared.detecting.manifests().is_none() {
        return crate::control::MANIFESTS_PATIENCE;
    }
    let panes = Panes::of(shared);
    let holding = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return LOOK_AGAIN;
        }
        let untried = std::mem::take(&mut messages.untried);
        let wakes: Vec<Wake> = untried
            .iter()
            .filter_map(|(name, group)| messages.service.wake_again(name, group, &panes))
            .collect();
        messages.hold(&wakes, &[], &panes)
    };
    ring(shared, holding);
    doorbell::IDLE
}

fn joining(
    shared: &Arc<Shared>,
    caller: &Caller,
    join: &proto::msg_request::Join,
    panes: &Panes,
) -> Reply {
    let (name, group) = (join.name.as_deref(), join.group.as_deref());
    let route = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return refused_as("", "handing_over", HANDING_OVER);
        }
        messages.service.route_join(caller, name, group, panes)
    };
    let route = match route {
        Ok(Route::Ask { group }) => ask_around(shared, caller, name, &group, panes),
        other => other,
    };
    let joined = joined_by(shared, caller, name, group, route, panes);
    // A join here that renamed the caller did so even if the group then refused it, and one
    // refused after appending left its entries for other machines.
    send_folded(shared);
    let joined = match joined {
        Ok(joined) => joined,
        Err(reply) => return reply,
    };
    log::info(
        "msg.joined",
        fields! {
            "name" => joined.name,
            "group" => joined.group.clone().unwrap_or_default(),
            "created" => joined.created,
            "took_over" => joined.took_over,
        },
    );
    let answer = Answer::Joined(msg_answer::Joined {
        name: joined.name.clone(),
        group: joined.group,
        created: joined.created,
        took_over: joined.took_over,
        groups: joined.groups,
    });
    answered(joined.name, answer)
}

/// Joins where `route` says: through the group's home, or here.
fn joined_by(
    shared: &Arc<Shared>,
    caller: &Caller,
    name: Option<&str>,
    group: Option<&str>,
    route: Result<Route, Refusal>,
    panes: &Panes,
) -> Result<zeno_msg::Joined, Reply> {
    match route {
        Err(refusal) => Err(refused("", &refusal)),
        Ok(Route::Away(away)) => {
            let (settle, holding) = if name.is_some() {
                peer::call_away_as(shared, &away, caller)
            } else {
                peer::call_away(shared, &away)
            };
            ring(shared, holding);
            match settle.result {
                Ok(Settled::Joined(joined)) => Ok(joined),
                Ok(other) => Err(mismatched("join", &other)),
                Err(refusal) => Err(refused("", &refusal)),
            }
        }
        Ok(_) => {
            let joined = {
                let mut messages = shared.messages();
                if messages.handing_over {
                    return Err(refused_as("", "handing_over", HANDING_OVER));
                }
                let joined = messages.service.join(caller, name, group, panes, now_ms());
                messages.appended();
                joined
            };
            let joined = joined.map_err(|refusal| refused("", &refusal))?;
            peer::tell(shared, &joined.tell);
            let told = shared.messages().take_told();
            tell_human(shared, told);
            Ok(joined)
        }
    }
}

/// Sends what a join's folding a pane into a name left for other machines: the entries it
/// appended to groups kept here, and the joins that put the name in the pane's place in groups
/// kept elsewhere.
fn send_folded(shared: &Arc<Shared>) {
    let folded = {
        let mut messages = shared.messages();
        messages.appended();
        messages.service.take_folded()
    };
    peer::tell(shared, &folded.tell);
    for away in folded.away {
        let (settle, holding) = peer::call_away(shared, &away);
        fold_answered(shared, &away, settle, holding);
    }
}

fn fold_answered(shared: &Shared, away: &Away, settle: zeno_msg::Settle, holding: Holding) {
    ring(shared, holding);
    match settle.result {
        Ok(_) => {}
        Err(refusal @ (Refusal::Unreachable { .. } | Refusal::Unanswered { .. })) => {
            if let zeno_msg::Call::Join { name, was, .. } = &away.call {
                log::info(
                    "msg.fold.owed",
                    fields! {
                        "machine" => away.machine,
                        "group" => away.call.group(),
                        "name" => name,
                        "pane" => was.clone().unwrap_or_default(),
                        "why" => words(&refusal),
                        "then" => "asked again when the link to that machine comes up",
                    },
                );
            }
        }
        Err(refusal) => log::warn(
            "msg.fold.refused",
            fields! {
                "machine" => away.machine,
                "group" => away.call.group(),
                "why" => words(&refusal),
                "impact" => "the group still lists the agent by its pane's name there, and \
                             posts to that name find nobody here to wake, until that machine \
                             takes the name; it is asked again the next time the link comes up",
                "check" => "the reason given; a daemon there speaking a protocol before 1.4 \
                            takes this as an ordinary join its policy may refuse, and there \
                            `group add` adds the agent by its new name",
            },
        ),
    }
}

/// Asks each linked machine whether it keeps a group by this name, and joins it there if one
/// does; here, creating it, if none does.
fn ask_around(
    shared: &Arc<Shared>,
    caller: &Caller,
    name: Option<&str>,
    group: &str,
    panes: &Panes,
) -> Result<Route, Refusal> {
    let mut keeping = Vec::new();
    for machine in shared.peers.machines() {
        let call = zeno_msg::Call::Find { group: group.to_string() };
        let (settle, _) = peer::call_away(shared, &Away { machine: machine.clone(), call });
        if matches!(settle.result, Ok(Settled::Found(true))) {
            keeping.push(format!("{group}@{machine}"));
        }
    }
    match keeping.as_slice() {
        [] => {
            shared.messages().service.unchecked(group)?;
            Ok(Route::Here)
        }
        [there] => shared.messages().service.route_join(caller, name, Some(there), panes),
        _ => Err(Refusal::WhichGroup { candidates: keeping }),
    }
}

fn leaving(
    shared: &Arc<Shared>,
    caller: &Caller,
    leave: &proto::msg_request::Leave,
    panes: &Panes,
) -> Reply {
    let group = leave.group.as_deref();
    let away = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return refused_as("", "handing_over", HANDING_OVER);
        }
        messages.service.route_leave(caller, group, panes)
    };
    let away = match away {
        Ok(away) => away,
        Err(refusal) => return refused("", &refusal),
    };
    let (mut name, mut groups) = (String::new(), Vec::new());
    for away in &away {
        let (settle, holding) = peer::call_away(shared, away);
        ring(shared, holding);
        match settle.result {
            Ok(Settled::Left(left)) => {
                end_wait(shared, left.ended);
                name = left.name;
                groups.extend(left.groups);
            }
            Ok(other) => return mismatched("leave", &other),
            Err(refusal) => return refused("", &refusal),
        }
    }
    let mut stopped = false;
    if group.is_none() || away.is_empty() {
        let left = {
            let mut messages = shared.messages();
            if messages.handing_over {
                return refused_as("", "handing_over", HANDING_OVER);
            }
            let left = messages.service.leave(caller, group, panes, now_ms());
            messages.appended();
            left
        };
        match left {
            Ok(left) => {
                end_wait(shared, left.ended);
                peer::tell(shared, &left.tell);
                name = left.name;
                groups.extend(left.groups);
                stopped = left.stopped;
            }
            Err(refusal) => return refused("", &refusal),
        }
    }
    if name == zeno_msg::HUMAN {
        let told = {
            let mut messages = shared.messages();
            messages.told.extend(groups.iter().map(|group| nothing_waits(group)));
            messages.take_told()
        };
        tell_human(shared, told);
    }
    log::info(
        "msg.left",
        fields! { "name" => name, "groups" => groups.join(","), "stopped" => stopped },
    );
    answered(name, Answer::Left(msg_answer::Left { groups, stopped }))
}

fn end_wait(shared: &Shared, ticket: Option<u64>) {
    let wait = ticket.and_then(|ticket| {
        let mut messages = shared.messages();
        messages.delegated_waits.remove(&ticket);
        messages.waits.remove(&ticket)
    });
    if let Some(wait) = wait {
        let _ = wait.send(WaitEnded::Left);
    }
}

/// Members of a group, or every participant here: a group's members on another machine are
/// as that machine's daemon says, asked now.
fn whoing(shared: &Arc<Shared>, who: &proto::msg_request::Who, panes: &Panes) -> Reply {
    let group = who.group.as_deref();
    let found = {
        let mut messages = shared.messages();
        messages.service.who(group, panes).and_then(|mut members| {
            let away = messages.service.route_who(group)?;
            let key = group.map(|group| messages.service.locate(group)).transpose()?;
            messages.unread(&mut members, key.as_deref(), panes);
            Ok((members, away))
        })
    };
    let (mut members, away) = match found {
        Ok(found) => found,
        Err(refusal) => return refused("", &refusal),
    };
    for away in away {
        let (settle, holding) = peer::call_away(shared, &away);
        ring(shared, holding);
        if let Ok(Settled::Members(heard)) = settle.result {
            zeno_msg::heard(&mut members, &away.machine, &heard);
        }
    }
    let members = members.into_iter().map(member_of).collect();
    answered(String::new(), Answer::Members(msg_answer::Members { members }))
}

/// A reply from another machine that settled as another kind of answer than the call asked
/// for: two daemons disagreeing about the protocol, which is a bug.
fn mismatched(asked: &str, settled: &Settled) -> Reply {
    log::error(
        "msg.peer.mismatched",
        fields! {
            "asked" => asked,
            "settled" => format!("{settled:?}"),
            "impact" => "the request was refused, though the other machine may have done it",
            "check" => "whether both daemons are the same build; this is a bug if they are",
        },
    );
    refused_as("", "mismatched", &format!("the other machine answered a {asked} with {settled:?}"))
}

fn posting(
    shared: &Arc<Shared>,
    caller: &Caller,
    post: &proto::msg_request::Post,
    panes: &Panes,
    api: FromApi<'_>,
) -> Reply {
    let answering = post.answering.clone().map(answering_from);
    let operation = post.operation.clone().map(operation_from);
    // A program's repeat is answered before anything that could refuse it, a handoff included:
    // a post that happened is never told it did not.
    let mut sent = false;
    if let Some(operation) = &operation {
        let repeat = shared.messages().service.repeat(operation, now_ms());
        match repeat {
            Ok(Some(Repeat::Posted { group, seq })) => {
                let posted = msg_answer::Posted { group, seq, already: true, ..Default::default() };
                return answered(String::new(), Answer::Posted(posted));
            }
            Ok(Some(Repeat::Sent(_))) => sent = true,
            Ok(None) => {}
            Err(refusal) => return refused("", &refusal),
        }
    }
    let resolved = match between_on_linked_machines(shared, post) {
        Ok(resolved) => resolved,
        Err(reason) => return refused("", &reason),
    };
    let post = resolved.as_ref().unwrap_or(post);
    if !sent && let Err(reason) = validate_remote_recipients(shared, panes, &post.to) {
        return refused("", &reason);
    }
    let routed = finding(shared, panes, &post.to, |found| {
        let mut messages = shared.messages();
        if messages.handing_over {
            return Ok(None);
        }
        exact_group(&messages.service, post.group.as_deref(), post.exact_group)?;
        let draft = Draft {
            about_pane: api.about,
            ..draft_of(post, answering.as_ref(), operation.as_ref(), found)
        };
        messages.service.route_post(caller, &draft, panes).map(Some)
    });
    let (route, found) = match routed {
        Err(refusal) => return refused("", &refusal),
        Ok((None, _)) => return refused_as("", "handing_over", HANDING_OVER),
        Ok((Some(route), found)) => (route, found),
    };
    let delivered = if let Route::Away(away) = route {
        let Some(link) = shared.peers.to(&away.machine) else {
            let group = format!("{}@{}", away.call.group(), away.machine);
            return refused("", &Refusal::Unreachable { group, machine: away.machine });
        };
        if let Some(refusal) = unknown_at(link.speaks, post, &away) {
            return refusal;
        }
        let (settle, holding) = peer::call_away_on(shared, &link, &away);
        let rang = ring(shared, holding);
        match settle.result {
            Ok(Settled::Posted(posted)) => {
                let activities = activities_of(shared, &posted.reached, panes);
                Delivered { posted, rang, activities }
            }
            Ok(other) => return mismatched("post", &other),
            Err(refusal) => return refused("", &refusal),
        }
    } else {
        let delivered = delivering_caused(shared, panes, api.cause, |service| {
            exact_group(service, post.group.as_deref(), post.exact_group)?;
            let draft = Draft {
                about_pane: api.about,
                ..draft_of(post, answering.as_ref(), operation.as_ref(), &found)
            };
            service.post_draft(caller, &draft, panes, now_ms())
        });
        match delivered {
            Ok(delivered) => delivered,
            Err(reply) => return reply,
        }
    };
    waits::posted(
        shared,
        &delivered.posted.author,
        caller.pane.as_deref(),
        &delivered.posted.reached,
    );
    let posted = told("msg.posted", Some(post.body.len()), &delivered);
    answered(delivered.posted.author.clone(), Answer::Posted(posted))
}

/// A refusal for a post bound for a machine whose daemon cannot keep all of it.
fn unknown_at(
    speaks: proto::Version,
    post: &proto::msg_request::Post,
    away: &Away,
) -> Option<Reply> {
    if matches!(away.call, zeno_msg::Call::Post { require_exact_members: true, .. })
        && let Some((code, words)) = exact_post_unsupported(speaks, &away.machine)
    {
        return Some(refused_as("", code, &words));
    }
    let (code, words) =
        unsupported(post, speaks, away.call.group(), &away.machine).or_else(|| {
            // Routing can add the pane's attribution after the request was received.
            let zeno_msg::Call::Post { via_pane: Some(_), .. } = &away.call else { return None };
            pane_attribution_unsupported(speaks, &away.machine)
        })?;
    Some(refused_as("", code, &words))
}

fn exact_post_unsupported(speaks: proto::Version, machine: &str) -> Option<(&'static str, String)> {
    (speaks.minor < proto::version::EXACT_POST_MEMBERS).then(|| {
        let words = format!(
            "the zeno-daemon on {machine} speaks protocol {speaks} and cannot check the members \
             of an implicit conversation. Update Zeno there or choose the destination with --group"
        );
        ("exact_post_members_unsupported", words)
    })
}

fn pane_attribution_unsupported(
    speaks: proto::Version,
    machine: &str,
) -> Option<(&'static str, String)> {
    (speaks.minor < proto::version::PANE_POST_ATTRIBUTION).then(|| {
        let words = format!(
            "this post would be kept on {machine}, whose zeno-daemon speaks protocol {speaks} \
             and would attribute it to the person. Update Zeno there to send a post as @human \
             with the agent's pane attached"
        );
        ("attribution_unsupported", words)
    })
}

/// What the daemon keeping the group would drop without a word.
fn unsupported(
    post: &proto::msg_request::Post,
    speaks: proto::Version,
    group: &str,
    machine: &str,
) -> Option<(&'static str, String)> {
    let kept_on =
        format!("{group} is kept on {machine}, whose zeno-daemon speaks protocol {speaks}");
    if post.operation.is_some() && speaks.minor < proto::version::OPERATIONS {
        let words = format!(
            "{kept_on}, which cannot keep the program's name or its operation id, so a retry \
             could post twice. Update Zeno there"
        );
        return Some(("operations_unsupported", words));
    }
    if post.delivery() != proto::Delivery::Unspecified && speaks.minor < proto::version::DELIVERY {
        let words = format!(
            "{kept_on}, which cannot choose when to deliver a post. Update Zeno there, or post \
             without --now and --when-idle"
        );
        return Some(("delivery_unsupported", words));
    }
    let asks = !post.options.is_empty() || post.answering.is_some();
    if asks && speaks.minor < proto::version::ANSWERS {
        let words = format!(
            "{kept_on}, which cannot keep the answers a question offers or a reply picks. \
             Update Zeno there, or post without --option and --answer"
        );
        return Some(("answers_unsupported", words));
    }
    if answers_in_words(post) && speaks.minor < proto::version::ANSWERS_IN_WORDS {
        let words = format!(
            "{kept_on}, which cannot keep an answer in words, with none of the question's \
             answers picked. Update Zeno there, or pick one of its answers"
        );
        return Some(("in_words_unsupported", words));
    }
    (post.recommended.is_some() && speaks.minor < proto::version::RECOMMENDS_ANSWERS).then(|| {
        let words = format!(
            "{kept_on}, which cannot keep the answer a question recommends. Update Zeno there, \
             or post without --recommend"
        );
        ("recommended_unsupported", words)
    })
}

/// Whether `post` answers a question in its own words. A daemon before
/// [`proto::version::ANSWERS_IN_WORDS`] refuses one as not offering the empty answer, which says
/// nothing of why, so it is refused before it is sent there.
pub(super) fn answers_in_words(post: &proto::msg_request::Post) -> bool {
    post.answering.as_ref().is_some_and(|answering| answering.answer.is_empty())
}

fn draft_of<'a>(
    post: &'a proto::msg_request::Post,
    answering: Option<&'a Answering>,
    operation: Option<&'a Operation>,
    found: &'a [Found],
) -> Draft<'a> {
    Draft {
        group: post.group.as_deref(),
        between: &post.between,
        to: &post.to,
        found,
        body: &post.body,
        delivery: delivery_from(post.delivery()),
        no_reply: post.no_reply,
        answers: &post.options,
        recommended: post.recommended.as_deref(),
        answering,
        operation,
        via_pane: post.via_pane.as_deref(),
        about_pane: None,
    }
}

/// Adds and removes a group's members, finding a name added that means nobody here on the
/// machines linked to this one.
fn membering(
    shared: &Arc<Shared>,
    caller: &Caller,
    members: &proto::msg_request::GroupMembers,
    panes: &Panes,
) -> Reply {
    // Only the home should look up who can be added to a replicated group.
    let added_here = if shared.messages().service.home_of(&members.group).is_some() {
        &[][..]
    } else {
        members.add.as_slice()
    };
    let result = finding(shared, panes, added_here, |found| {
        let mut messages = shared.messages();
        if messages.handing_over {
            return Ok(None);
        }
        let (group, add, remove) = (&members.group, &members.add, &members.remove);
        let changed =
            messages.service.group_members(caller, group, add, remove, found, panes, now_ms());
        messages.appended();
        let answer = messages.members_changed(changed?);
        Ok(Some((answer, messages.take_told(), std::mem::take(&mut messages.telling))))
    });
    changed_members(shared, result)
}

/// Makes a group with its members, found as [`membering`] finds them.
fn grouping(
    shared: &Arc<Shared>,
    caller: &Caller,
    new: proto::msg_request::GroupNew,
    panes: &Panes,
) -> Reply {
    let proto::msg_request::GroupNew { group, policy, paused, members, mut only } = new;
    let policy = match policy {
        Some(asked) if !only.is_empty() => {
            let starting = shared.messages().service.starting_policy(&group);
            let says_paused = only.iter().any(|field| field == "paused");
            let paused = if says_paused { paused } else { starting.paused };
            only.retain(|field| field != "paused");
            let starting = Policy { paused, ..starting };
            match policy_with(starting, &policy_from(asked, false), &only) {
                Ok(policy) => Some(policy),
                Err(refusal) => return refused("", &refusal),
            }
        }
        policy => policy.map(|policy| policy_from(policy, paused)),
    };
    let result = finding(shared, panes, &members, |found| {
        let mut messages = shared.messages();
        if messages.handing_over {
            return Ok(None);
        }
        let made = messages.service.group_new(
            caller,
            &group,
            policy.clone(),
            &members,
            found,
            panes,
            now_ms(),
        );
        messages.appended();
        let answer = changed("made", made?, &mut messages.telling);
        Ok(Some((answer, messages.take_told(), std::mem::take(&mut messages.telling))))
    });
    changed_members(shared, result)
}

/// A change to who is in a group: who made it and what it came to, and what the windows and the
/// linked machines are to be told. None while this daemon hands over, when nothing is changed.
type MembersChanged = Option<((String, Answer), Told, Vec<Tell>)>;

/// The answer to a request that changed who is in a group, once everybody who hears of it is told.
fn changed_members(
    shared: &Shared,
    result: Result<(MembersChanged, Vec<Found>), Refusal>,
) -> Reply {
    match result {
        Err(refusal) => refused("", &refusal),
        Ok((None, _)) => refused_as("", "handing_over", HANDING_OVER),
        Ok((Some(((by, answer), told, telling)), _)) => {
            tell_human(shared, told);
            peer::tell(shared, &telling);
            answered(by, answer)
        }
    }
}

/// Runs `act` with the names other machines said they have. Each time it is refused for a name
/// that means nobody here, asks the machines linked to this one whom that name means there
/// (MIP-4, section 11; Fencil: messaging-across-machines) and runs it again, until it is refused
/// for a name already asked about,
/// or for anything else. Returns what was found with the outcome, for a later step of the same
/// request to take.
///
/// Of `addressed`, the names the request addresses somebody by, those a pane here goes by are
/// asked about first: a pane on another machine may go by the same name, and then the name
/// says neither, as it says neither to `zeno pane send`.
fn finding<T>(
    shared: &Shared,
    panes: &Panes,
    addressed: &[String],
    mut act: impl FnMut(&[Found]) -> Result<T, Refusal>,
) -> Result<(T, Vec<Found>), Refusal> {
    let mut found = Vec::new();
    let mut asked = BTreeSet::new();
    for name in addressed.iter().filter(|name| panes.pane_named(name).is_some()) {
        if asked.insert(name.clone()) {
            let there = whom(shared, name)?.found;
            found.extend(there.into_iter().map(|there| Found { name: name.clone(), there }));
        }
    }
    loop {
        let refusal = match act(&found) {
            Ok(outcome) => return Ok((outcome, found)),
            Err(refusal) => refusal,
        };
        // A name a pane here went by before is asked about too: an agent going by it now on
        // another machine is what it means, rather than a pointer to the pane renamed here.
        let (Refusal::NoSuchParticipant { name } | Refusal::Renamed { name, .. }) = &refusal else {
            return Err(refusal);
        };
        if !asked.insert(name.clone()) {
            return Err(refusal);
        }
        let Whom { found: there, renamed, canvas, .. } = whom(shared, name)?;
        if there.is_empty() {
            if let Some(canvas) = canvas {
                return Err(canvas);
            }
            return Err(with_renamed(refusal, renamed));
        }
        found.extend(there.into_iter().map(|there| Found { name: name.clone(), there }));
    }
}

/// What the machines linked to this one said a name means there.
#[derive(Debug, Default)]
pub(crate) struct Whom {
    /// Whom it means, as this machine writes it.
    pub(crate) found: Vec<String>,
    /// The panes that went by it before a rename, on machines where nobody does now
    /// ([`zeno_msg::renamed_on`]).
    pub(crate) renamed: Vec<String>,
    canvas: Option<Refusal>,
    absent: bool,
}

/// A refusal of a name nobody here goes by, with the panes linked machines said went by it
/// before a rename: nobody by it anywhere is better said as what those panes are called now.
fn with_renamed(refusal: Refusal, mut there: Vec<String>) -> Refusal {
    match refusal {
        _ if there.is_empty() => refusal,
        Refusal::Renamed { name, mut panes } => {
            panes.append(&mut there);
            Refusal::Renamed { name, panes }
        }
        Refusal::NoSuchParticipant { name } => Refusal::Renamed { name, panes: there },
        refusal => refusal,
    }
}

/// Whom `name` means on each machine linked to this one, as this machine writes it: only the
/// machine it names, for `name@machine`. A machine where the name means several agents names
/// each, by what reaches it alone there, so the request is refused naming every one; and one
/// where it is shadowed refuses the request.
pub(crate) fn whom(shared: &Shared, name: &str) -> Result<Whom, Refusal> {
    let (base, machines) = match zeno_msg::split_machine(name) {
        Some((base, machine)) => (base, vec![machine.to_string()]),
        None => (name, shared.peers.machines()),
    };
    let call = zeno_msg::Call::Whom { name: base.to_string() };
    if call.check().is_err() {
        return Ok(Whom::default());
    }
    let mut whom = Whom::default();
    for machine in machines {
        let away = Away { machine: machine.clone(), call: call.clone() };
        let (settle, _) = peer::call_away(shared, &away);
        match settle.result {
            Ok(Settled::Named(Some(there))) => whom.found.push(there),
            Ok(Settled::Named(None)) => whom.absent = true,
            Err(Refusal::WhichParticipant { candidates, .. }) => whom.found.extend(candidates),
            Err(shadowed @ Refusal::Shadowed { .. }) => return Err(shadowed),
            Err(Refusal::AddressedCanvas { name }) => {
                whom.canvas.get_or_insert_with(|| Refusal::AddressedCanvas {
                    name: format!("{name}@{machine}"),
                });
            }
            Err(Refusal::Renamed { panes, .. }) => {
                whom.renamed.extend(zeno_msg::renamed_on(panes, &machine));
            }
            _ => {}
        }
    }
    Ok(whom)
}

/// The peer that owns the closer's pane is the only one that can identify its agent.
pub(crate) fn linked_closer(shared: &Shared, pane: &str) -> Option<String> {
    if pane.is_empty() {
        return None;
    }
    let (_, peer) = shared.api.linked.connected_pane(pane)?;
    if Panes::of(shared).exists(pane) {
        return None;
    }
    let found = whom(shared, &format!("{pane}@{}", peer.name)).ok()?.found;
    let [author]: [String; 1] = found.try_into().ok()?;
    zeno_msg::split_machine(&author)
        .is_some_and(|(_, machine)| machine == peer.name)
        .then_some(author)
}

/// A cached member can outlive its pane. Only its own daemon can still answer for its address.
fn validate_remote_recipients(
    shared: &Shared,
    panes: &Panes,
    recipients: &[String],
) -> Result<(), Refusal> {
    for name in recipients {
        let Some((_, machine)) = zeno_msg::split_machine(name) else { continue };
        if zeno_msg::is_human(name)
            || panes.pane_named(name).is_some()
            || shared.peers.to(machine).is_none()
        {
            continue;
        }
        let whom = whom(shared, name)?;
        if let Some(canvas) = whom.canvas {
            return Err(canvas);
        }
        if whom.found.is_empty() && (whom.absent || !whom.renamed.is_empty()) {
            return Err(with_renamed(
                Refusal::NoSuchParticipant { name: name.clone() },
                whom.renamed,
            ));
        }
    }
    Ok(())
}

fn between_on_linked_machines(
    shared: &Shared,
    post: &proto::msg_request::Post,
) -> Result<Option<proto::msg_request::Post>, Refusal> {
    let mut resolved = None;
    for (index, name) in post.between.iter().enumerate() {
        let Some((_, machine)) = zeno_msg::split_machine(name) else { continue };
        if shared.peers.to(machine).is_none() {
            continue;
        }
        let Whom { found, canvas, .. } = whom(shared, name)?;
        match found.as_slice() {
            [participant] => {
                if participant != name {
                    resolved.get_or_insert_with(|| post.clone()).between[index]
                        .clone_from(participant);
                }
            }
            [] => {
                if let Some(canvas) = canvas {
                    return Err(canvas);
                }
            }
            _ => {
                return Err(Refusal::WhichParticipant { name: name.clone(), candidates: found });
            }
        }
    }
    Ok(resolved)
}

pub(crate) fn resolve_wait_sender(
    shared: &Shared,
    service: &mut proto::request::Service,
) -> Result<(), Reply> {
    let proto::request::Service::Pane(proto::PaneRequest {
        request: Some(proto::pane_request::Request::Report(report)),
    }) = service
    else {
        return Ok(());
    };
    let senders = crate::facts::wait_senders(report);
    if senders.is_empty() {
        return Ok(());
    }
    if senders.iter().any(|sender| sender.trim().is_empty())
        || report.waiting.as_deref().is_none_or(str::is_empty)
    {
        return Err(Reply::refused("--until-message-from needs senders and nonempty --waiting"));
    }
    if report.waiting_until_exits.is_some() {
        return Err(Reply::refused("use --until-message-from or --until-exits, not both"));
    }
    if senders.len() > crate::facts::WAIT_SENDERS {
        return Err(Reply::refused(format!(
            "--until-message-from names {} senders, and a wait may name at most {}",
            senders.len(),
            crate::facts::WAIT_SENDERS
        )));
    }
    let panes = Panes::of(shared);
    let (resolved, _) = finding(shared, &panes, &senders, |found| {
        let service = &shared.messages().service;
        senders
            .iter()
            .map(|sender| service.wait_sender(sender, &report.pane, found, &panes))
            .collect::<Result<Vec<_>, _>>()
    })
    .map_err(|why| Reply::refused(words(&why)))?;
    if resolved.contains(&report.pane) {
        return Err(Reply::refused("a wait cannot end on a message from its own pane"));
    }
    let mut seen = HashSet::new();
    report.waiting_until_messages_from =
        resolved.into_iter().filter(|sender| seen.insert(sender.clone())).collect();
    Ok(())
}

/// A resume wakes as a post does, and is answered as one.
fn resuming(shared: &Shared, caller: &Caller, group: &str, panes: &Panes) -> Reply {
    let delivered =
        delivering(shared, panes, |service| service.resume(caller, group, panes, now_ms()));
    match delivered {
        Ok(delivered) => {
            let resumed = told("msg.resumed", None, &delivered);
            answered(delivered.posted.author.clone(), Answer::Resumed(resumed))
        }
        Err(reply) => reply,
    }
}

/// What delivering a post's wakes came to.
struct Delivered {
    posted: zeno_msg::Posted,
    rang: Rang,
    activities: HashMap<String, Doing>,
}

/// What an agent is doing, and what covers its prompt when a detection rule names it.
struct Doing {
    activity: Activity,
    covered_by: Option<String>,
}

/// Runs `act` under the messaging lock, then delivers the wakes it returns with the lock let
/// go - rung, sent to a wake socket, answered to a wait, or left for the doorbell - and sends the
/// new entry on to the other machines with members in the group.
fn delivering(
    shared: &Shared,
    panes: &Panes,
    act: impl FnOnce(&mut Messaging<Files>) -> Result<zeno_msg::Posted, Refusal>,
) -> Result<Delivered, Reply> {
    delivering_caused(shared, panes, None, act)
}

/// [`delivering`], for the API request `cause`, whose correlation the events it causes carry.
fn delivering_caused(
    shared: &Shared,
    panes: &Panes,
    cause: Option<&Cause>,
    act: impl FnOnce(&mut Messaging<Files>) -> Result<zeno_msg::Posted, Refusal>,
) -> Result<Delivered, Reply> {
    delivering_checked(shared, panes, cause, |messages| {
        act(&mut messages.service).map_err(|refusal| refused("", &refusal))
    })
}

/// [`delivering_caused`], for a post whose refusals its caller words itself.
fn delivering_checked(
    shared: &Shared,
    panes: &Panes,
    cause: Option<&Cause>,
    act: impl FnOnce(&mut Messages) -> Result<zeno_msg::Posted, Reply>,
) -> Result<Delivered, Reply> {
    let (mut posted, mut rang) = storing_checked(shared, panes, cause, act)?;
    let elsewhere = peer::tell(shared, &posted.tell);
    posted
        .reached
        .extend(elsewhere.iter().map(|reached| (reached.name.clone(), wire::reach_from(reached))));
    rang.elsewhere.extend(elsewhere);
    let activities = activities_of(shared, &posted.reached, panes);
    Ok(Delivered { posted, rang, activities })
}

/// The part of [`delivering`] on this machine: runs `act` under the messaging lock and rings
/// whoever it wakes here once the lock is let go. The other machines with members in the group
/// are left to be told of the new entry, as `posted.tell` names them.
fn storing(
    shared: &Shared,
    panes: &Panes,
    cause: Option<&Cause>,
    act: impl FnOnce(&mut Messaging<Files>) -> Result<zeno_msg::Posted, Refusal>,
) -> Result<(zeno_msg::Posted, Rang), Reply> {
    storing_checked(shared, panes, cause, |messages| {
        act(&mut messages.service).map_err(|refusal| refused("", &refusal))
    })
}

fn storing_checked(
    shared: &Shared,
    panes: &Panes,
    cause: Option<&Cause>,
    act: impl FnOnce(&mut Messages) -> Result<zeno_msg::Posted, Reply>,
) -> Result<(zeno_msg::Posted, Rang), Reply> {
    let (posted, holding) = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return Err(refused_as("", "handing_over", HANDING_OVER));
        }
        messages.cause = cause.cloned();
        let posted = match act(&mut messages) {
            Ok(posted) => posted,
            Err(reply) => {
                // A refused post may have appended: naming its author can fold a pane's groups.
                messages.appended();
                messages.cause = None;
                return Err(reply);
            }
        };
        let holding = messages.hold(&posted.wakes, &posted.answered, panes);
        messages.cause = None;
        (posted, holding)
    };
    let rang = ring(shared, holding);
    if let Some(error) = &posted.unsaved {
        kept_nothing(&Refusal::Store { error: error.clone() });
    }
    Ok((posted, rang))
}

/// What each agent a post reached on this machine is doing.
fn activities_of(
    shared: &Shared,
    reached: &[(String, Reach)],
    panes: &Panes,
) -> HashMap<String, Doing> {
    let messages = shared.messages();
    reached
        .iter()
        .filter_map(|(name, _)| {
            let participant = messages.service.participant(name)?;
            let seen = panes.get(participant.pane.as_ref()?)?;
            let doing = Doing { activity: seen.activity?, covered_by: seen.covered_by.clone() };
            Some((name.clone(), doing))
        })
        .collect()
}

/// How a post reached each of `reached`: on this machine as delivering its wakes came to and with
/// what each agent is doing, and elsewhere as that machine answered. Both a post's answer and a
/// group's home answering another machine say it this way.
fn reached_as_told(
    reached: &[(String, Reach)],
    rang: &Rang,
    activities: &HashMap<String, Doing>,
) -> Vec<msg_answer::Reached> {
    // Catch-up can report both cached and fresh results for the same member, in that order.
    let mut seen = HashSet::with_capacity(reached.len());
    let mut outcomes: Vec<_> = reached
        .iter()
        .rev()
        .filter(|(name, _)| seen.insert(name.as_str()))
        .map(|(name, reach)| {
            if let Some(answered) = rang.elsewhere.iter().rfind(|answered| answered.name == *name) {
                return answered.clone();
            }
            let deferral = rang.deferred.iter().find(|deferral| deferral.name == *name);
            let reach = if rang.failed.contains(name) {
                Reach::Gone
            } else if deferral.is_some() {
                Reach::Deferred
            } else {
                *reach
            };
            let doing = activities.get(name);
            let activity = doing.map(|doing| doing.activity);
            msg_answer::Reached {
                name: name.clone(),
                reach: reach_of(reach).into(),
                activity: activity_of(activity).into(),
                until: deferral
                    .map_or(msg_answer::Until::Unspecified, |deferral| deferral.until)
                    .into(),
                held: deferral.and_then(|deferral| {
                    if activity == Some(Activity::Blocked) {
                        Some(stalls::at_a_dialog(
                            doing.and_then(|doing| doing.covered_by.as_deref()),
                        ))
                    } else {
                        deferral.held.clone()
                    }
                }),
                outcome_known: true,
            }
        })
        .collect();
    outcomes.reverse();
    outcomes
}

/// What a post or a resume did, as its answer and the daemon's log say it. `bytes` is a post's
/// size, never its body: the log records what happened, not what was said.
fn told(event: &'static str, bytes: Option<usize>, delivered: &Delivered) -> msg_answer::Posted {
    let Delivered { posted, rang, activities } = delivered;
    let reached = reached_as_told(&posted.reached, rang, activities);
    let named = |wanted: Reach| {
        let names: Vec<&str> = reached
            .iter()
            .filter(|reached| wire::reach_from(reached) == wanted)
            .map(|reached| reached.name.as_str())
            .collect();
        names.join(",")
    };
    log::info(
        event,
        fields! {
            "author" => posted.author,
            "group" => posted.group,
            "seq" => posted.seq,
            "bytes" => bytes.unwrap_or_default(),
            "woke" => named(Reach::Woken),
            "next_tool_call" => named(Reach::NextToolCall),
            "deferred" => named(Reach::Deferred),
            "already_woken" => named(Reach::AlreadyWoken),
            "waiting" => named(Reach::Waiting),
            "no_agent" => named(Reach::NoAgent),
            "no_doorbell" => named(Reach::NoDoorbell),
            "unreachable" => named(Reach::Unreachable),
            "gone" => named(Reach::Gone),
            "paused" => named(Reach::Paused),
        },
    );
    msg_answer::Posted {
        group: posted.group.clone(),
        seq: posted.seq,
        reached,
        already: posted.already,
    }
}

/// A change to a group, as its answer and the daemon's log say it. What other machines must
/// be sent of it is added to `telling`.
fn changed(what: &str, changed: Changed, telling: &mut Vec<Tell>) -> (String, Answer) {
    telling.extend(changed.tell);
    log::info(
        "msg.group.changed",
        fields! {
            "by" => changed.by,
            "group" => changed.group,
            "what" => what,
            "seq" => changed.seq.unwrap_or_default(),
            "added" => changed.added.join(","),
            "removed" => changed.removed.join(","),
        },
    );
    let answer = Answer::Changed(msg_answer::Changed {
        group: changed.group,
        seq: changed.seq,
        added: changed.added,
        removed: changed.removed,
    });
    (changed.by, answer)
}

/// Delivers each wake, returning those that could not be, and those that could not be tried
/// yet.
fn wake<'a>(shared: &Shared, wakes: &'a [Wake]) -> (Vec<&'a Wake>, Vec<&'a Wake>) {
    let (mut failed, mut untried) = (Vec::new(), Vec::new());
    let mut manifests = None;
    for wake in wakes {
        let Via::WakeSocket(wake_socket) = &wake.via else { continue };
        let notice = notice_of(&wake.notice);
        let text = messaging::wake_text(&notice);
        let (line, harness) = if wake_socket.wake.is_empty() {
            let manifests = manifests.get_or_insert_with(|| {
                shared.detecting.manifests_within(crate::control::MANIFESTS_PATIENCE)
            });
            let Some(manifests) = manifests.as_deref() else {
                log::warn(
                    "msg.wake.untried",
                    fields! {
                        "name" => wake.name,
                        "error" => "the harness definitions have not loaded, so no adapter can \
                                    say what a wake on its wake socket is",
                        "impact" => "it is woken once they load, or by the next message if \
                                     this daemon stops first",
                        "check" => "the daemon's log for why its harness definitions are slow to \
                                    load",
                    },
                );
                untried.push(wake);
                continue;
            };
            let Some(declared) = declared_wake(shared, manifests, &wake.name, wake_socket, &text)
            else {
                failed.push(wake);
                continue;
            };
            declared
        } else {
            (wake_socket::encode(&wake_socket.wake, &text), wake_socket.harness.clone())
        };
        let wait = waits::MessageWait::for_notice(
            shared,
            &wake.name,
            &wake.notice.group,
            wake.notice.first,
            wake.notice.last,
        );
        match wake_socket::deliver(&wake_socket.socket, wake_socket.inode, &line) {
            Ok(()) => {
                wait.finish(shared);
                log::info(
                    "msg.woke",
                    fields! {
                        "name" => wake.name,
                        "group" => notice.group,
                        "first" => notice.first,
                        "last" => notice.last,
                    },
                );
            }
            Err(error) => {
                log::warn(
                    "msg.wake.failed",
                    fields! {
                        "name" => wake.name,
                        "group" => notice.group,
                        "error" => error,
                        "impact" => "the participant is marked gone and is not woken again \
                                     until it joins or runs a msg command from a live session",
                        "check" => wake_socket::failure_check(&harness),
                    },
                );
                failed.push(wake);
            }
        }
    }
    (failed, untried)
}

/// The line that wakes the participant `name` on `wake_socket` with `text`, as its harness's adapter
/// declares it now, with that harness's id: for a wake socket kept from before the daemon recorded a
/// wake with it. None, said in the log, when nothing says which harness it runs or its adapter
/// declares no wake socket.
fn declared_wake(
    shared: &Shared,
    manifests: &Manifests,
    name: &str,
    wake_socket: &WakeSocket,
    text: &str,
) -> Option<(String, String)> {
    let in_its_pane = || {
        let pane = shared.messages().service.participant(name).and_then(|held| held.pane.clone());
        pane.and_then(|pane| agent_in_pane(shared, &pane))
    };
    let (harness, from) = harness_from(&wake_socket.harness, in_its_pane);
    let declared = harness.as_deref().and_then(|harness| manifests.adapter_for(harness));
    let Some(declared) = declared.and_then(zeno_detect::DirectoryAdapter::wake_socket) else {
        log::warn(
            "msg.wake.unencoded",
            fields! {
                "name" => name,
                "harness" => harness.as_deref().unwrap_or(""),
                "error" => match &harness {
                    Some(_) => "its harness's adapter declares no wake socket",
                    None => "nothing says which harness it runs: its wake socket was given without \
                             one, and no agent is detected in a pane of its",
                },
                "impact" => "the participant is marked gone and is not woken again until it \
                             joins or runs a msg command",
                "check" => "the [wake_socket] table of that harness's adapter.toml, and that the \
                            participant joined with a Zeno that sends its harness",
            },
        );
        return None;
    };
    if from != "its wake socket" {
        log::info(
            "msg.wake.harness",
            fields! {
                "name" => name,
                "harness" => harness.as_deref().unwrap_or(""),
                "from" => from,
            },
        );
    }
    Some((declared.encode(text), harness.unwrap_or_default()))
}

/// The harness a wake socket was given with, else the agent detected in its participant's pane, with
/// which one said. A wake socket kept from before callers said their harness has none, and its
/// participant, often waiting for this very wake, would otherwise never be woken to join again.
/// Nothing else is evidence of what listens on a socket, so with neither there is no harness.
fn harness_from(
    recorded: &str,
    in_its_pane: impl FnOnce() -> Option<String>,
) -> (Option<String>, &'static str) {
    if recorded.is_empty() {
        (in_its_pane(), "the agent in its pane")
    } else {
        (Some(recorded.to_string()), "its wake socket")
    }
}

fn wait_reader(shared: &Shared, caller: &Caller, panes: &Panes) -> String {
    let as_name = shared.messages().service.as_name_of(caller, panes);
    as_name
        .or_else(|| {
            caller.wake_socket.as_ref().and_then(|wake_socket| {
                shared.messages().service.holding_wake_socket(wake_socket).map(|p| p.name.clone())
            })
        })
        .or_else(|| caller.pane.clone())
        .unwrap_or_default()
}

fn delegation_ended(shared: &Shared, delegated: Option<&crate::delegation::Authenticated>) -> bool {
    delegated.is_some_and(|auth| !shared.lock().is_delegation_active(auth))
}

fn delegation_expired() -> Reply {
    refused_as("", "invalid_token", "delegated attachment token was revoked or expired")
}

fn deliver_wait_notices(
    shared: &Shared,
    reader: &str,
    notices: Vec<msg_answer::Notice>,
    delegated: Option<&crate::delegation::Authenticated>,
) -> Reply {
    if delegation_ended(shared, delegated) {
        return delegation_expired();
    }
    for notice in &notices {
        waits::heard_notice(shared, reader, &notice.group, notice.first, notice.last);
    }
    answered(String::new(), Answer::Notices(msg_answer::Notices { notices }))
}

fn waiting(
    shared: &Shared,
    caller: &Caller,
    wait: &proto::msg_request::Wait,
    hung_up: &dyn Fn() -> bool,
    panes: &Panes,
    delegated: Option<&crate::delegation::Authenticated>,
) -> Reply {
    let reader = wait_reader(shared, caller, panes);
    let (ticket, ended) = {
        let mut messages = shared.messages();
        if messages.handing_over {
            return refused_as("", "handing_over", HANDING_OVER);
        }
        let result = messages.service.wait(caller, wait.group.as_deref(), panes);
        match result {
            Err(refusal) => {
                let told = messages.take_told();
                drop(messages);
                tell_human(shared, told);
                return refused("", &refusal);
            }
            Ok(zeno_msg::Waited::Ready(notices)) => {
                let told = messages.take_told();
                drop(messages);
                tell_human(shared, told);
                let notices = notices.iter().map(notice_of).collect();
                return deliver_wait_notices(shared, &reader, notices, delegated);
            }
            Ok(zeno_msg::Waited::Waiting { ticket, superseded }) => {
                if let Some(older) = superseded {
                    messages.delegated_waits.remove(&older);
                    if let Some(older) = messages.waits.remove(&older) {
                        let _ = older.send(WaitEnded::Superseded);
                    }
                }
                let (end, ended) = mpsc::channel();
                messages.waits.insert(ticket, end);
                if let Some(auth) = delegated {
                    messages.delegated_waits.insert(ticket, auth.id);
                }
                log::debug("msg.waiting", fields! { "ticket" => ticket });
                let told = messages.take_told();
                drop(messages);
                tell_human(shared, told);
                (ticket, ended)
            }
        }
    };
    if delegation_ended(shared, delegated) {
        return give_up(shared, &reader, ticket, &ended, GaveUp::DelegationEnded);
    }
    let deadline =
        wait.timeout_ms.map(|ms| clock::machine_now() + Duration::from_millis(u64::from(ms)));
    loop {
        match ended.recv_timeout(LOOK_UP) {
            Ok(WaitEnded::Ready(notices)) => {
                return deliver_wait_notices(shared, &reader, notices, delegated);
            }
            Ok(WaitEnded::Left) => {
                return refused_as(
                    "",
                    "left",
                    "the participant left, so nothing will answer this wait",
                );
            }
            Ok(WaitEnded::Superseded) => {
                return refused_as(
                    "",
                    "superseded",
                    "a newer wait for this participant took over; at most one runs",
                );
            }
            Ok(WaitEnded::Revoked) => return delegation_expired(),
            Err(RecvTimeoutError::Disconnected) => {
                return refused_as(
                    "",
                    "ended",
                    "the wait ended because the daemon is handing over; wait again",
                );
            }
            Err(RecvTimeoutError::Timeout) => {
                let why = if delegation_ended(shared, delegated) {
                    Some(GaveUp::DelegationEnded)
                } else if deadline.is_some_and(|deadline| clock::machine_now() >= deadline) {
                    Some(GaveUp::TimedOut)
                } else if hung_up() {
                    Some(GaveUp::HungUp)
                } else {
                    pane_closed(shared, caller)
                };
                if let Some(why) = why {
                    return give_up(shared, &reader, ticket, &ended, why);
                }
            }
        }
    }
}

/// Why a wait stopped without being answered.
#[derive(Clone, Copy)]
enum GaveUp {
    TimedOut,
    HungUp,
    PaneClosed,
    DelegationEnded,
}

/// Ends a wait nothing answered, unless a post answered it between the look that ended it and
/// the lock, and counted it as woken: that answer is the one to give.
fn give_up(
    shared: &Shared,
    reader: &str,
    ticket: u64,
    ended: &mpsc::Receiver<WaitEnded>,
    why: GaveUp,
) -> Reply {
    let mut messages = shared.messages();
    if !matches!(why, GaveUp::DelegationEnded)
        && let Ok(WaitEnded::Ready(notices)) = ended.try_recv()
    {
        drop(messages);
        for notice in &notices {
            waits::heard_notice(shared, reader, &notice.group, notice.first, notice.last);
        }
        return answered(String::new(), Answer::Notices(msg_answer::Notices { notices }));
    }
    messages.service.cancel_wait(ticket);
    messages.waits.remove(&ticket);
    messages.delegated_waits.remove(&ticket);
    let named = match why {
        GaveUp::TimedOut => "timed_out",
        GaveUp::HungUp => "hung_up",
        GaveUp::PaneClosed => "pane_closed",
        GaveUp::DelegationEnded => "delegation_ended",
    };
    log::debug("msg.wait.ended", fields! { "ticket" => ticket, "why" => named });
    match why {
        GaveUp::PaneClosed => refused_as(
            "",
            "pane_closed",
            "the pane this wait was for has closed, so nothing will answer it",
        ),
        GaveUp::DelegationEnded => {
            refused_as("", "invalid_token", "delegated attachment token was revoked or expired")
        }
        GaveUp::TimedOut | GaveUp::HungUp => {
            refused_as("", "timed_out", "nothing arrived before the timeout")
        }
    }
}

/// The pane the caller ran in, when it names one.
fn pane_of_caller(caller: &Caller) -> Option<&str> {
    caller.pane.as_deref().filter(|pane| !pane.is_empty())
}

/// A wait run from a pane that has since closed, which nothing will answer: it would hold a dead
/// session open for as long as it waited.
fn pane_closed(shared: &Shared, caller: &Caller) -> Option<GaveUp> {
    let pane = pane_of_caller(caller)?;
    shared.lock().pane_io(pane).is_err().then_some(GaveUp::PaneClosed)
}

/// What the prompt of the agent `agent` in a pane holds, read as the doorbell reads it before
/// typing, at work too: nothing when the prompt is empty or cannot be read.
pub(crate) fn prompt_holds(
    io: &crate::pane::PaneIo,
    agent: &str,
    detecting: &crate::detect::Detecting,
) -> Option<String> {
    match prompt::look(io, agent, detecting, true) {
        prompt::AtPrompt::Holds(held) => Some(held),
        prompt::AtPrompt::Empty { .. } | prompt::AtPrompt::Not(..) => None,
    }
}

pub(crate) fn kept_nothing(refusal: &Refusal) {
    log::error(
        "msg.store.failed",
        fields! {
            "error" => words(refusal),
            "impact" => "what the service changed in memory is not on disk, so a daemon restart \
                         would lose it: who was woken, or a read cursor",
            "check" => "the message store beside the daemon's socket: whether the disk is full \
                        or the directory is writable by this user",
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Answers

fn answered(caller: String, answer: Answer) -> Reply {
    let answer = proto::MsgAnswer { caller, answer: Some(answer), ..proto::MsgAnswer::default() };
    Reply { detail: Some(Box::new(Detail::Msg(answer))), ..Reply::done() }
}

pub(super) fn refused(caller: &str, refusal: &Refusal) -> Reply {
    if let Refusal::Store { .. } = refusal {
        kept_nothing(refusal);
    }
    refused_as(caller, refusal.code(), &words(refusal))
}

pub(crate) fn refused_as(caller: &str, code: &str, reason: &str) -> Reply {
    let answer = proto::MsgAnswer {
        caller: caller.to_string(),
        refusal: code.to_string(),
        ..proto::MsgAnswer::default()
    };
    Reply { detail: Some(Box::new(Detail::Msg(answer))), ..Reply::refused(reason) }
}

/// A refusal in words, naming the command that gets the caller past it.
// A table with one arm per refusal: split into helpers it would be the same length with the
// correspondence broken up.
#[allow(clippy::too_many_lines)]
pub(super) fn words(refusal: &Refusal) -> String {
    let join = |group: &str| messaging::command(JOIN, &format!("--group {group}"));
    match refusal {
        Refusal::BadName { name } => {
            format!(
                "{name:?} cannot be a name: use letters, digits, '.', '_' and '-', at most 64 \
                 of them, or {LONGEST_GROUP} for a group"
            )
        }
        Refusal::NameInUse { name, wake_socket } => format!(
            "{name} is the name of a session that is still running ({}); join under another \
             name",
            wake_socket.as_deref().unwrap_or("it has no wake socket")
        ),
        Refusal::NameOfPane { name, pane } if name == pane => format!(
            "{pane} is the id of an open pane, and only the agent in that pane goes by it; join \
             under another name"
        ),
        Refusal::NameOfPane { name, pane } => format!(
            "pane {pane} is called {name}, and a post to {name} reaches the agent in it; join \
             under another name, or rename that pane first"
        ),
        Refusal::NoSuchGroup { group } => {
            format!("there is no group {group}; create it with `{}`", join(group))
        }
        Refusal::GroupNameClash { group, existing } => format!(
            "there is already a group {existing}, which differs from {group} only in case; use \
             --group {existing}, or another name"
        ),
        Refusal::PairTooLong { group: _ } => format!(
            "a post to all of these would make a group named after them, longer than a group \
             name may be; make one with `{}`, have them join it, and post with --group",
            messaging::command(JOIN, "--group <group>")
        ),
        Refusal::NoSuchParticipant { name } => {
            format!(
                "nobody here or on a machine linked to this one is called {name}; `{}` lists \
                 who is here",
                messaging::command(WHO, "")
            )
        }
        Refusal::WhichParticipant { name, candidates } => {
            format!("{name} could be {}; say which, by one of those", candidates.join(" or "))
        }
        Refusal::Renamed { name, panes } => format!(
            "nobody here or on a machine linked to this one is called {name} now: {} called \
             that before {} now called {}. Post --to what it is called now, its callsign or its \
             id; $ZENO_PANE holds a pane's id, which no rename changes",
            if panes.len() == 1 { "the pane" } else { "the panes" },
            if panes.len() == 1 { "is" } else { "are" },
            panes.join(" and "),
        ),
        Refusal::Shadowed { name, candidates } => format!(
            "{name} could be {}, or the participant here that joined as {name}, which has no \
             open pane to be named by instead. Post --to {} to reach {}, or rename the pane \
             called {name} so that {name} means the participant again",
            candidates.join(" or "),
            if candidates.len() == 1 { "it" } else { "one of those" },
            if candidates.len() == 1 { "that agent" } else { "those agents" },
        ),
        Refusal::Titled { name, panes } => match panes.as_slice() {
            [pane] => format!(
                "no pane is called {name:?}, and it cannot be a participant's name, but it is \
                 the title of pane {pane}: post --to {pane}. A title is what the program in a \
                 pane writes to its title bar, or what the pane's type calls it, and changes as \
                 it works, so it is not an address"
            ),
            _ => format!(
                "no pane is called {name:?}, and it cannot be a participant's name, but it is \
                 the title of panes {}: post --to whichever of those you meant. A title is what \
                 the program in a pane writes to its title bar, or what the pane's type calls \
                 it, and changes as it works, so it is not an address",
                panes.join(", ")
            ),
        },
        Refusal::Unreachable { group, machine } => format!(
            "{group} is kept on {machine}, which this machine cannot reach now: messages cross \
             machines only while a Zeno window is attached to both, and its connection to \
             {machine} may have dropped. Groups kept on this machine still work"
        ),
        Refusal::Unchecked { group, machines } => format!(
            "no group here is called {group}, and {} cannot be reached now to ask whether it \
             keeps one. Join it by its full name, {group}@<machine>, once the connection is \
             back, or make a group here with `{}`",
            machines.join(" and "),
            messaging::command(GROUP, &format!("new {group}"))
        ),
        Refusal::Unanswered { group, machine } => format!(
            "{machine} took this and did not answer in time, so it may or may not have been done \
             there; `{}` says whether before you try again",
            messaging::command(LOG, &format!("--group {group}"))
        ),
        Refusal::KeptElsewhere { group, machine } => {
            let there = zeno_msg::split_machine(group).map_or(group.as_str(), |(base, _)| base);
            format!(
                "{group} is kept on {machine}, and this machine only holds a copy. Try again \
                 with the link to {machine} up, or run the command on {machine}. To change the \
                 policy or members there, use `{}`, `{}` or `{}`",
                messaging::command(GROUP, &format!("set {there} --policy <file>")),
                messaging::command(GROUP, &format!("add {there} <name>")),
                messaging::command(GROUP, &format!("remove {there} <name>")),
            )
        }
        Refusal::HumanElsewhere { machine, calls_us } => format!(
            "this shell is the person at the Zeno window on {machine}, whose messages are \
             kept there, and this machine has no link to {machine} now to do this there for \
             you: a window attached to both machines links them. Until it does, run this on \
             {machine}, where a group kept here is named <group>@{calls_us}; here you can post \
             in and change a group kept here that you are in, and read its log"
        ),
        Refusal::NotAParticipant { name } => format!(
            "{} not taking part, so there is nothing to leave",
            name.as_ref().map_or("this session is".to_string(), |name| format!("{name} is"))
        ),
        Refusal::NotAMember { name, group, permitted: None, joins: false } => {
            format!("{name} is not in {group}")
        }
        Refusal::NotAMember { name, group, permitted: None, joins: true } => {
            format!("{name} is not in {group}; join it with `{}`", join(group))
        }
        Refusal::NotAMember { name, group, permitted: Some(permitted), .. } => format!(
            "{name} is not in {group}, and its policy lets only {} add members; ask one of them \
             to run `{}`. `{}` shows what is posted there",
            names(permitted),
            messaging::command(GROUP, &format!("add {group} {name}")),
            messaging::command(LOG, &format!("--group {group}"))
        ),
        Refusal::AddresseeNotInGroup { name, group } => format!(
            "{name} is not in {group}; post without --group to reach {name} directly, or ask \
             {name} to run `{}`",
            join(group)
        ),
        Refusal::AddressedSelf => "a post cannot be addressed to its own author".to_string(),
        Refusal::AddressedCanvas { name } => {
            format!("pane {name} is a canvas; update it with zeno canvas write")
        }
        Refusal::NoGroup => format!(
            "you are in no group, so a post with no --to has nowhere to go; name who it is for \
             with --to, or join a group with `{}`",
            messaging::command(JOIN, "--group <group>")
        ),
        Refusal::WhichGroup { candidates } => {
            format!("this post could go to {}; say which with --group", candidates.join(" or "))
        }
        Refusal::GroupMembersChanged { group } => {
            format!(
                "{group} now has other members. Retry to find a direct conversation, or use `--group {group}`."
            )
        }
        Refusal::Unread { group, count } => format!(
            "{count} unread message{} in {group}; read {} with `{}`, then post again",
            if *count == 1 { "" } else { "s" },
            if *count == 1 { "it" } else { "them" },
            messaging::command(READ, &format!("--group {group}"))
        ),
        Refusal::EmptyBody => "the message is empty".to_string(),
        Refusal::BodyTooLarge { bytes } => format!(
            "the message is {bytes} bytes, over the {LARGEST_BODY} a message may be; write it \
             to a file and post the file's path"
        ),
        Refusal::NotAllowed { addressee, group, allowed } => format!(
            "{group}'s policy does not let you address {addressee}; you may address {}. Post \
             without --to to wake whom the policy rings for you",
            names(allowed)
        ),
        Refusal::Policy { group, may_override } => format!(
            "{group}'s policy lets only {} post with --now. Post without it to let the group wait \
             for the recipients to go idle",
            names(may_override)
        ),
        Refusal::NotPermitted { name, group, action: Action::Make, permitted } => format!(
            "that policy lets only {} add members to {group}, leave it or change it, and you \
             would be its only member, as {name}, so nobody in it could run it. Take one of \
             those names first with `{}`, or make the group from the human's own shell",
            names(permitted),
            messaging::command(JOIN, "--name <name>")
        ),
        Refusal::NotPermitted { name, group, action: Action::Strand, permitted } => format!(
            "that policy lets only {} add members to {group}, leave it or change it, and \
             neither you, as {name}, nor any member of {group} is one of those, so nobody in it \
             could run it. Add one of those names to {group} first, or set the policy from the \
             human's own shell",
            names(permitted)
        ),
        Refusal::NotPermitted { name, group, action, permitted } => format!(
            "{group}'s policy does not let {name} {}; only {} may",
            action_words(*action, group),
            names(permitted)
        ),
        Refusal::GroupExists { group } => format!(
            "there is already a group {group}; change its policy with `{}`",
            messaging::command(GROUP, &format!("set {group} --policy <file>"))
        ),
        Refusal::TooManyAnswers { count } => format!(
            "this offers {count} answers, over the {MOST_ANSWERS} a question may offer; offer \
             the likeliest and let a reply say the rest"
        ),
        Refusal::AnswerTooLong { answer } => format!(
            "the answer \"{answer}\" is {} bytes, over the {LONGEST_ANSWER} an offered answer may \
             be; say the detail in the message and keep the answer short",
            answer.len()
        ),
        Refusal::BadAnswer { answer } => format!(
            "the answer \"{answer}\" cannot be offered: each is one line, not empty, and different \
             from the others"
        ),
        Refusal::AnswerOffersAnswers => "an answer offers no answers of its own; post the next \
                                         question as a message of its own"
            .to_string(),
        Refusal::NoSuchQuestion { group, question } => format!(
            "#{question} in {group} is not a question: no message offering answers has that \
             number there. `{}` shows it",
            messaging::command(LOG, &format!("--group {group}"))
        ),
        Refusal::RecommendedNotOffered { recommended, answers } if answers.is_empty() => format!(
            "the post recommends \"{recommended}\" but offers no answers; recommend one of its \
             --option answers, or post without --recommend"
        ),
        Refusal::RecommendedNotOffered { recommended, answers } => format!(
            "the post recommends \"{recommended}\", which is not one of its answers: {}",
            answers.iter().map(|answer| format!("\"{answer}\"")).collect::<Vec<_>>().join(", ")
        ),
        Refusal::NotOffered { group, question, answer, answers } => format!(
            "#{question} in {group} does not offer \"{answer}\"; it offers {}",
            answers.iter().map(|answer| format!("\"{answer}\"")).collect::<Vec<_>>().join(", ")
        ),
        Refusal::NotAskedOf { name, group, question } => format!(
            "#{question} in {group} was not asked of {name}, so {name} cannot pick its answer; \
             post an ordinary reply instead"
        ),
        Refusal::AlreadyAnswered { group, question, by, answer } => {
            let given = if answer.is_empty() {
                format!("{by} answered it in words")
            } else {
                format!("{by} picked \"{answer}\"")
            };
            format!(
                "#{question} in {group} is answered already: {given}. A question takes one \
                 answer; post an ordinary reply to say more"
            )
        }
        Refusal::OperationReused { id } => format!(
            "the operation id {id:?} named another post in the last day; a retry asks exactly \
             what the first request asked, and a new post takes a new id. Nothing was posted"
        ),
        Refusal::OperationNotFound => {
            "the group has no saved post under that operation id".to_string()
        }
        Refusal::PastNewest { group, through, newest } => format!(
            "{group} has no message #{through} yet: its newest is #{newest}, so nothing was \
             acknowledged"
        ),
        Refusal::Store { error } => format!("the daemon could not keep this: {error}"),
    }
}

/// A policy's list of names, as a sentence reads it.
fn names(names: &[String]) -> String {
    let names: Vec<&str> =
        names.iter().map(|name| if name == "*" { "anyone" } else { name.as_str() }).collect();
    match names.as_slice() {
        [] => "nobody".to_string(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

fn action_words(action: Action, group: &str) -> String {
    match action {
        Action::Join => format!(
            "join it; ask one of them to add you with `{}`",
            messaging::command(GROUP, &format!("add {group} <you>"))
        ),
        Action::Leave => {
            "leave it; stay, and end your turn when you have nothing to add".to_string()
        }
        Action::Add => "add members".to_string(),
        Action::Remove => "remove members".to_string(),
        Action::SetPolicy => "change its policy".to_string(),
        Action::Pause => "pause it".to_string(),
        Action::Resume => "resume it".to_string(),
        Action::Delete => "delete it".to_string(),
        Action::Make => "make it".to_string(),
        Action::Strand => "set a policy that strands it".to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Between the schema and the service

fn caller_of(caller: proto::msg_request::Caller) -> Caller {
    Caller {
        as_name: caller.as_name,
        wake_socket: caller.wake_socket.map(|wake_socket| WakeSocket {
            socket: wake_socket.socket,
            inode: wake_socket.inode,
            harness: wake_socket.harness,
            wake: wake_socket.wake,
        }),
        pane: caller.pane,
        directory: caller.directory,
        at_ms: now_ms(),
        // Only a request carried from another machine is done for a participant there.
        elsewhere: None,
    }
}

fn author_kind_of(kind: AuthorKind) -> msg_answer::AuthorKind {
    match kind {
        AuthorKind::Canvas => msg_answer::AuthorKind::Canvas,
    }
}

/// A kind this build does not know is no kind: the author is then shown by its name alone.
pub(super) fn author_kind_from(kind: msg_answer::AuthorKind) -> Option<AuthorKind> {
    match kind {
        msg_answer::AuthorKind::Canvas => Some(AuthorKind::Canvas),
        msg_answer::AuthorKind::Unspecified => None,
    }
}

pub(super) fn entry_of(entry: &Entry) -> msg_answer::Entry {
    use msg_answer::entry::What as Said;
    let what = match &entry.what {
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
            via_plugin,
            via_pane,
            raised,
            about_pane,
            helpers_of,
            author_kind,
            ..
        } => Said::Post(msg_answer::Message {
            author: author.clone(),
            to: to.clone(),
            body: body.clone(),
            delivery: delivery.delivery.map(|mode| delivery_of(Some(mode)).into()),
            r#override: delivery.override_delivery,
            no_reply: *no_reply,
            options: answers.clone(),
            recommended: recommended.clone(),
            answering: answering.as_ref().map(answering_of),
            via: via.clone(),
            via_plugin: via_plugin.clone(),
            via_pane: via_pane.as_deref().map(str::to_string),
            about_pane: about_pane
                .as_deref()
                .or_else(|| raised.as_ref().and_then(|raised| raised.pane.as_deref()))
                .map(str::to_string),
            author_kind: author_kind.map(|kind| author_kind_of(kind).into()),
            helpers_of: helpers_of.as_deref().map(str::to_string),
        }),
        What::Created { by, .. } => Said::Made(by.clone()),
        What::Joined { who } => Said::Joined(who.clone()),
        What::Left { who } => Said::Left(who.clone()),
        What::Changed { by, change, policy } => Said::Changed(msg_answer::entry::Changed {
            by: by.clone(),
            policy: policy.as_deref().map(policy_of),
            paused: policy.as_deref().is_some_and(|policy| policy.paused),
            change: match change {
                Change::SetPolicy => msg_answer::entry::Change::SetPolicy,
                Change::Paused => msg_answer::entry::Change::Paused,
                Change::Resumed => msg_answer::entry::Change::Resumed,
            }
            .into(),
        }),
    };
    let initial = match &entry.what {
        What::Created { initial_policy, .. } => initial_policy.as_deref(),
        _ => None,
    };
    msg_answer::Entry {
        number: entry.seq,
        at_ms: entry.at_ms,
        what: Some(what),
        initial_policy: initial.map(policy_of),
        starts_paused: initial.is_some_and(|policy| policy.paused),
    }
}

pub(crate) fn notice_of(notice: &zeno_msg::Notice) -> msg_answer::Notice {
    msg_answer::Notice {
        group: notice.group.clone(),
        first: notice.first,
        last: notice.last,
        count: notice.count,
        to_you: notice.to_you,
        now_count: notice.now_count,
        from: notice.from.clone(),
        again: notice.again,
        // Only the windows read these, and `Messages::for_human` says them.
        member: false,
        said: String::new(),
        answered: Vec::new(),
        target: None,
        helpers_of: None,
    }
}

pub(super) fn member_of(member: zeno_msg::Member) -> msg_answer::Member {
    let liveness = match member.liveness {
        Liveness::Alive => msg_answer::Liveness::Alive,
        Liveness::Gone => msg_answer::Liveness::Gone,
        Liveness::Human => msg_answer::Liveness::Human,
        Liveness::Unreachable => msg_answer::Liveness::Unreachable,
    };
    msg_answer::Member {
        name: member.name,
        liveness: liveness.into(),
        groups: member.groups,
        wake_socket: member.wake_socket,
        activity: activity_of(member.activity).into(),
        pane: member.pane,
        receives_at_work: member.receives_at_work,
        prompt_unreachable: member.prompt_unreachable,
        state_since_ms: member.state_since_ms,
        unread: member
            .unread
            .into_iter()
            .map(|unread| msg_answer::Unread {
                group: unread.group,
                first: unread.first,
                first_at_ms: unread.first_at_ms,
                from: unread.authors,
                why: unread.why,
            })
            .collect(),
    }
}

pub(super) fn reach_of(reach: Reach) -> msg_answer::Reach {
    match reach {
        Reach::Woken => msg_answer::Reach::Woken,
        Reach::NextToolCall => msg_answer::Reach::NextToolCall,
        Reach::Deferred => msg_answer::Reach::Deferred,
        Reach::NoAgent => msg_answer::Reach::NoAgent,
        Reach::NoDoorbell => msg_answer::Reach::NoDoorbell,
        Reach::AlreadyWoken => msg_answer::Reach::AlreadyWoken,
        Reach::Waiting => msg_answer::Reach::Waiting,
        Reach::Gone => msg_answer::Reach::Gone,
        Reach::Paused => msg_answer::Reach::Paused,
        Reach::Unreachable => msg_answer::Reach::Unreachable,
    }
}

pub(super) fn answering_of(answering: &Answering) -> proto::msg_request::Answering {
    proto::msg_request::Answering { question: answering.question, answer: answering.answer.clone() }
}

pub(super) fn answering_from(answering: proto::msg_request::Answering) -> Answering {
    Answering { question: answering.question, answer: answering.answer }
}

pub(super) fn operation_of(operation: &Operation) -> proto::msg_request::Operation {
    proto::msg_request::Operation {
        client: operation.client.clone(),
        id: operation.id.clone(),
        asked: operation.asked,
    }
}

pub(super) fn operation_from(operation: proto::msg_request::Operation) -> Operation {
    Operation { client: operation.client, id: operation.id, asked: operation.asked }
}

pub(crate) fn policy_of(policy: &Policy) -> proto::msg_request::Policy {
    let map = |map: &BTreeMap<String, Vec<String>>| {
        map.iter()
            .map(|(author, names)| {
                (author.clone(), proto::msg_request::Names { names: names.clone() })
            })
            .collect()
    };
    proto::msg_request::Policy {
        ring: map(&policy.ring),
        allow: map(&policy.allow),
        membership: policy.membership.clone(),
        may_override: policy
            .may_override
            .as_ref()
            .map(|names| proto::msg_request::Names { names: names.clone() }),
        delivery: Some(delivery_of(Some(policy.delivery)).into()),
    }
}

pub(crate) fn policy_from(policy: proto::msg_request::Policy, paused: bool) -> Policy {
    let map = |map: HashMap<String, proto::msg_request::Names>| {
        map.into_iter().map(|(author, names)| (author, names.names)).collect()
    };
    let delivery = delivery_from(policy.delivery()).unwrap_or_default();
    Policy {
        ring: map(policy.ring),
        allow: map(policy.allow),
        membership: policy.membership,
        delivery,
        may_override: policy.may_override.map(|names| names.names),
        paused,
    }
}

/// `kept` with the fields of `asked` that `only` names, by their names in the schema.
fn policy_with(kept: Policy, asked: &Policy, only: &[String]) -> Result<Policy, Refusal> {
    let mut policy = kept;
    for field in only {
        match field.as_str() {
            "ring" => policy.ring.clone_from(&asked.ring),
            "allow" => policy.allow.clone_from(&asked.allow),
            "membership" => policy.membership.clone_from(&asked.membership),
            "may_override" => policy.may_override.clone_from(&asked.may_override),
            "delivery" => policy.delivery = asked.delivery,
            _ => return Err(Refusal::BadName { name: field.clone() }),
        }
    }
    Ok(policy)
}

pub(super) fn delivery_from(delivery: proto::Delivery) -> Option<Delivery> {
    match delivery {
        proto::Delivery::Now => Some(Delivery::Now),
        proto::Delivery::WhenIdle => Some(Delivery::WhenIdle),
        proto::Delivery::Unspecified => None,
    }
}

pub(super) fn delivery_of(delivery: Option<Delivery>) -> proto::Delivery {
    match delivery {
        Some(Delivery::Now) => proto::Delivery::Now,
        Some(Delivery::WhenIdle) => proto::Delivery::WhenIdle,
        None => proto::Delivery::Unspecified,
    }
}

pub(super) fn activity_of(activity: Option<Activity>) -> msg_answer::Activity {
    match activity {
        None => msg_answer::Activity::Unspecified,
        Some(Activity::Working) => msg_answer::Activity::Working,
        Some(Activity::Blocked) => msg_answer::Activity::Blocked,
        Some(Activity::Idle) => msg_answer::Activity::Idle,
        Some(Activity::Stuck) => msg_answer::Activity::Stuck,
        Some(Activity::Waiting) => msg_answer::Activity::Waiting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> Messages {
        let directory =
            std::env::temp_dir().join(format!("zeno-messages-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("daemon.sock");
        let api = crate::api::of_daemon(&socket, 1);
        Messages::load(&socket, api)
    }

    fn session(name: &str) -> Caller {
        Caller {
            wake_socket: Some(WakeSocket {
                socket: format!("/nonexistent/{name}.sock"),
                inode: 1,
                harness: String::new(),
                wake: String::new(),
            }),
            ..Caller::default()
        }
    }

    /// Where the linked machines' participants run is copied whole, and a machine can hold
    /// hundreds of groups, so copying it for each group kept the plugins' thread at a full core.
    #[test]
    fn what_plugins_read_copies_the_linked_machines_participants_once_for_every_group() {
        let mut messages = scratch("plugin-groups");
        let a = session("a");
        for group in ["g", "h", "i"] {
            messages.service.join(&a, Some("a"), Some(group), &Panes::default(), 1).unwrap();
        }
        messages.published();
        let copied = &messages.api.linked.whereabouts_copied;
        copied.store(0, std::sync::atomic::Ordering::Relaxed);

        let mut world = zeno_lua::host::World::default();
        messages.plugin_groups(&mut world);

        assert_eq!(world.groups.len(), 3);
        assert_eq!(world.groups[0].record.participants[0].name, "a");
        assert_eq!(copied.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// Refused for the machine, not for the policy, so a script can tell "update that daemon"
    /// from "you may not".
    #[test]
    fn choosing_delivery_on_an_older_machine_has_a_distinct_refusal() {
        let speaking = |minor| proto::Version { major: 1, minor };
        let post = proto::msg_request::Post {
            delivery: proto::Delivery::Now.into(),
            ..Default::default()
        };
        let (code, words) = unsupported(&post, speaking(19), "review", "devenv").unwrap();
        assert_eq!(code, "delivery_unsupported");
        assert!(words.starts_with("review is kept on devenv, whose zeno-daemon speaks"), "{words}");
        assert_eq!(unsupported(&post, speaking(20), "review", "devenv"), None);
        let plain = proto::msg_request::Post::default();
        assert_eq!(unsupported(&plain, speaking(2), "review", "devenv"), None);
    }

    /// A question or a reply to one, sent to a daemon that would keep it without its answers,
    /// is refused rather than kept as an ordinary message.
    #[test]
    fn answers_to_a_machine_too_old_for_them_are_refused_with_their_own_code() {
        let speaking = |minor| proto::Version { major: 1, minor };
        let question = proto::msg_request::Post {
            options: vec!["Yes".to_string(), "No".to_string()],
            ..Default::default()
        };
        let reply = proto::msg_request::Post {
            answering: Some(proto::msg_request::Answering {
                question: 4,
                answer: "Yes".to_string(),
            }),
            ..Default::default()
        };
        for post in [&question, &reply] {
            let (code, _) = unsupported(post, speaking(7), "review", "devenv").unwrap();
            assert_eq!(code, "answers_unsupported");
            assert_eq!(unsupported(post, speaking(8), "review", "devenv"), None);
        }
    }

    /// A reply answering in its own words, sent to a daemon that would refuse it as not
    /// offering the empty answer, is refused here saying why instead.
    #[test]
    fn an_answer_in_words_to_a_machine_too_old_for_it_is_refused_with_its_own_code() {
        let speaking = |minor| proto::Version { major: 1, minor };
        let in_words = proto::msg_request::Post {
            body: "Answer: on Monday".to_string(),
            answering: Some(proto::msg_request::Answering { question: 4, answer: String::new() }),
            ..Default::default()
        };
        let older = speaking(proto::version::ANSWERS_IN_WORDS - 1);
        let (code, words) = unsupported(&in_words, older, "review", "devenv").unwrap();
        assert_eq!(code, "in_words_unsupported");
        assert!(words.contains("answer in words"), "{words}");
        let current = speaking(proto::version::ANSWERS_IN_WORDS);
        assert_eq!(unsupported(&in_words, current, "review", "devenv"), None);
        let (code, _) = unsupported(&in_words, speaking(7), "review", "devenv").unwrap();
        assert_eq!(code, "answers_unsupported");
    }

    /// A question recommending one of its answers, sent to a daemon that would drop the
    /// recommendation without a word, is refused here saying why instead.
    #[test]
    fn a_recommendation_to_a_machine_too_old_for_it_is_refused_with_its_own_code() {
        let speaking = |minor| proto::Version { major: 1, minor };
        let recommending = proto::msg_request::Post {
            options: vec!["Yes".to_string(), "No".to_string()],
            recommended: Some("No".to_string()),
            ..Default::default()
        };
        let older = speaking(proto::version::RECOMMENDS_ANSWERS - 1);
        let (code, words) = unsupported(&recommending, older, "review", "devenv").unwrap();
        assert_eq!(code, "recommended_unsupported");
        assert!(words.contains("--recommend"), "{words}");
        let current = speaking(proto::version::RECOMMENDS_ANSWERS);
        assert_eq!(unsupported(&recommending, current, "review", "devenv"), None);
    }

    /// The window's core names the human and Zeno to tell their messages apart, and depends
    /// on no daemon crate, so it spells them itself.
    #[test]
    fn the_human_and_zeno_are_spelled_as_the_service_names_them() {
        assert_eq!(zeno_core::posting::HUMAN, zeno_msg::HUMAN);
        assert_eq!(zeno_core::posting::ZENO, zeno_msg::ZENO);
    }

    #[test]
    fn a_handover_refuses_changes_and_still_answers_questions() {
        let mut messages = scratch("handing-over");
        messages.handing_over(true);
        let join = Asked::Join(proto::msg_request::Join {
            name: Some("a".to_string()),
            group: Some("g".to_string()),
        });
        let refused = messages.answer(&session("a"), join, &Panes::default(), None);
        assert_eq!(refused.outcome, proto::Outcome::Refused);
        let who = messages.answer(
            &session("a"),
            Asked::Who(proto::msg_request::Who::default()),
            &Panes::default(),
            None,
        );
        assert_eq!(who.outcome, proto::Outcome::Done);
    }

    /// Once a handover has begun the new daemon reads the store, so nothing may write it, even a
    /// change that reaches the service without passing the requests' own refusal, as an agent
    /// going idle does. A handover that fails writes again.
    #[test]
    fn a_handover_keeps_the_store_as_the_new_daemon_read_it_until_it_fails() {
        let mut messages = scratch("store-frozen");
        let (a, b) = (session("a"), session("b"));
        messages.service.join(&a, Some("a"), Some("g"), &Panes::default(), 1).unwrap();
        let directory = messages.service.store().directory().to_path_buf();
        let kept = || {
            let log = std::fs::read(directory.join("groups/g.log")).unwrap_or_default();
            (std::fs::read(directory.join("state.json")).unwrap(), log)
        };
        let read_by_the_new_daemon = kept();

        messages.handing_over(true);
        let late = messages.service.join(&b, Some("b"), Some("g"), &Panes::default(), 2);
        assert!(late.is_err(), "a change the store cannot keep is refused: {late:?}");
        let posted = messages.service.post(&a, None, &[], "late", &Panes::default(), 3);
        assert!(posted.is_err(), "{posted:?}");
        assert!(kept() == read_by_the_new_daemon, "the store changed under the new daemon");

        messages.handing_over(false);
        messages.service.join(&b, Some("b"), Some("g"), &Panes::default(), 4).unwrap();
        assert!(kept() != read_by_the_new_daemon, "a failed handover writes again");
    }

    /// Plugins declare their defaults for new groups once, and a failed handover rebuilds the
    /// service from the store, which does not hold them.
    #[test]
    fn a_failed_handover_keeps_the_plugins_defaults_for_new_groups() {
        let mut messages = scratch("failed-handover-defaults");
        let paused = zeno_msg::PolicyFields { paused: Some(true), ..Default::default() };
        messages.set_group_defaults(GroupDefaults::new(paused, BTreeMap::new()).unwrap());

        messages.handing_over(true);
        messages.handing_over(false);

        let a = session("a");
        messages.service.join(&a, Some("a"), Some("g"), &Panes::default(), 1).unwrap();
        assert!(messages.service.policy("g").unwrap().paused, "the group starts as declared");
    }

    /// A handover that fails leaves the daemon serving, and a wait it ended must not take the
    /// next wake: its caller has gone, so the wake would be delivered nowhere.
    #[test]
    fn a_wait_a_failed_handover_ended_does_not_take_the_next_wake() {
        let mut messages = scratch("failed-handover");
        let (a, b) = (session("a"), session("b"));
        messages.service.join(&a, Some("a"), Some("g"), &Panes::default(), 1).unwrap();
        messages.service.join(&b, Some("b"), Some("g"), &Panes::default(), 2).unwrap();
        let Ok(zeno_msg::Waited::Waiting { ticket, .. }) =
            messages.service.wait(&b, None, &Panes::default())
        else {
            panic!("b has nothing unread, so it waits");
        };
        let (end, _ended) = mpsc::channel();
        messages.waits.insert(ticket, end);

        messages.handing_over(true);
        messages.handing_over(false);
        let posted = messages.service.post(&a, None, &[], "after", &Panes::default(), 3).unwrap();
        assert!(posted.answered.is_empty(), "{posted:?}");
        assert_eq!(posted.wakes.iter().map(|wake| wake.name.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    fn pane_wake(name: &str, pane: &str, group: &str) -> Wake {
        Wake {
            name: name.to_string(),
            via: Via::Pane(pane.to_string()),
            notice: zeno_msg::Notice {
                group: group.to_string(),
                first: 7,
                last: 7,
                count: 1,
                to_you: 1,
                now_count: 0,
                from: vec!["lead".to_string()],
                again: false,
            },
        }
    }

    /// A pane is rung by one caller at a time, and not again while it holds a ring not yet taken,
    /// whichever group that ring was for.
    #[test]
    fn a_pane_being_rung_or_holding_an_untaken_ring_is_not_rung_again() {
        let mut messages = scratch("claim");
        assert!(doorbell::claim(&mut messages, "p3"));
        assert!(!doorbell::claim(&mut messages, "p3"), "two callers ringing one pane");
        assert!(doorbell::claim(&mut messages, "p4"), "another pane");

        messages.ringing.clear();
        messages.rung.push(doorbell::Rung::typed_now(pane_wake("heron", "p3", "g")));
        assert!(!doorbell::claim(&mut messages, "p3"), "a ring for another group is untaken");
        assert!(messages.ringing.is_empty(), "a pane that was not claimed is marked as rung");
        messages.rung.clear();
        messages.pressing.insert("p3".to_string());
        assert!(!doorbell::claim(&mut messages, "p3"), "its ring is out of `rung` to be looked at");
        messages.pressing.clear();
        assert!(doorbell::claim(&mut messages, "p3"));
    }

    /// A post that lands while a doorbell look has the agent's earlier wake in hand is reported
    /// by what held that wake at the last look - the draft in its prompt - rather than as woken:
    /// the look has rung nothing yet, and finds the draft again.
    #[test]
    fn a_wake_left_to_one_a_look_has_in_hand_is_told_by_what_held_it() {
        let mut messages = scratch("in-hand");
        let wake = pane_wake("heron", "p3", "g");
        messages.in_hand.insert(("heron".to_string(), "g".to_string()));
        messages.held.insert("p3".to_string(), doorbell::Held::Draft);

        let holding = messages.hold(std::slice::from_ref(&wake), &[], &Panes::default());
        let deferred: Vec<_> = holding
            .deferred
            .iter()
            .map(|deferral| (deferral.name.as_str(), deferral.until, deferral.held.as_deref()))
            .collect();
        assert_eq!(
            deferred,
            [(
                "heron",
                msg_answer::Until::Prompt,
                Some("its prompt holds something typed and not sent")
            )]
        );
        assert!(messages.pending.is_empty(), "the wake in hand stands for it");

        // Nothing held it before, so the look is ringing it for the first time.
        messages.held.clear();
        let holding = messages.hold(std::slice::from_ref(&wake), &[], &Panes::default());
        assert!(holding.deferred.is_empty(), "{:?}", holding.deferred);
    }

    /// Two posts can each find the prompt taken and put their wake back, in either order.
    #[test]
    fn of_two_wakes_put_back_for_a_group_the_newer_is_kept() {
        let older = pane_wake("heron", "p3", "g");
        let mut newer = older.clone();
        (newer.notice.last, newer.notice.count) = (8, 2);
        let another = pane_wake("heron", "p3", "h");
        for wakes in [[&older, &newer], [&newer, &older]] {
            let mut pending = vec![another.clone()];
            doorbell::put_back(&mut pending, wakes.map(Wake::clone).to_vec());
            assert_eq!(pending, [another.clone(), newer.clone()]);
        }
    }

    /// A nested agent acting as its pane gives the pane none of its own addresses, and one naming
    /// another participant, or whose wake socket is already a participant of its own, is a session of
    /// its own, without the pane. Codex's `codex exec` has no wake socket, and acts as the pane as it
    /// came.
    #[test]
    fn a_wake_socket_s_harness_is_its_own_else_its_pane_s_agent_else_none() {
        let pane = || Some("sprocket".to_string());
        assert_eq!(harness_from("cog", pane), (Some("cog".into()), "its wake socket"));
        assert_eq!(harness_from("", pane), (Some("sprocket".into()), "the agent in its pane"));
        assert_eq!(harness_from("", || None), (None, "the agent in its pane"));
    }

    /// A candidate of the harness `harness`, on the socket `socket`, woken with `wake`.
    fn candidate<'a>(harness: &str, socket: &'a str, wake: &str) -> Candidate<'a> {
        Candidate {
            harness: harness.to_string(),
            socket,
            variable: "",
            inode: 1,
            wake: wake.to_string(),
        }
    }

    /// The harness `wake_socket_among` chooses, given the harness in the caller's pane and the sockets
    /// accepting a connection, or why it chose none.
    fn chosen(
        candidates: &[Candidate],
        in_its_pane: Option<&str>,
        accepting: &[&str],
    ) -> Result<Option<String>, &'static str> {
        let pane = || {
            let harness = in_its_pane?;
            candidates.iter().find(|candidate| candidate.harness == harness).cloned()
        };
        let accepts = |socket: &str, _| accepting.contains(&socket);
        wake_socket_among(candidates, pane, accepts)
            .map(|chosen| chosen.map(|chosen| chosen.harness))
    }

    /// A session started inside another's has both wake sockets in its environment, and either may be
    /// listed first. A socket left behind by a session that has ended is passed over, and of two
    /// live ones the agent in its pane decides. With nothing to go on the caller has none rather
    /// than the outer session's.
    #[test]
    fn of_several_wake_sockets_the_caller_s_is_the_only_live_one_else_its_pane_s() {
        let (outer, inner) = (candidate("gear", "/outer", "g"), candidate("cog", "/inner", "c"));
        let both = [outer.clone(), inner.clone()];
        let some = |harness: &str| Ok(Some(harness.to_string()));

        assert_eq!(chosen(&[], None, &[]), Ok(None));
        assert_eq!(chosen(std::slice::from_ref(&outer), None, &[]), some("gear"));

        assert_eq!(chosen(&both, None, &["/inner"]), some("cog"));
        assert_eq!(chosen(&both, None, &["/outer"]), some("gear"));
        assert!(chosen(&both, None, &[]).is_err());

        let live = ["/outer", "/inner"];
        assert_eq!(chosen(&both, Some("cog"), &live), some("cog"));
        assert!(chosen(&both, None, &live).is_err());
        assert!(chosen(&both, Some("elsewhere"), &live).is_err());
        assert!(
            chosen(&both, Some("gear"), &["/inner"])
                .is_ok_and(|chosen| chosen == Some("cog".into()))
        );
    }

    /// Two harnesses can declare the same variable. Where they agree on the wake it does not
    /// matter which; where they do not, only the agent in the caller's pane says.
    #[test]
    fn one_socket_two_harnesses_declare_differently_is_the_pane_s_to_say() {
        let agreeing = [candidate("cog", "/s", "w"), candidate("gear", "/s", "w")];
        assert_eq!(chosen(&agreeing, None, &[]), Ok(Some("cog".to_string())));
        let differing = [candidate("cog", "/s", "c"), candidate("gear", "/s", "g")];
        assert_eq!(chosen(&differing, Some("gear"), &[]), Ok(Some("gear".to_string())));
        assert!(chosen(&differing, None, &[]).is_err());
    }

    #[test]
    fn a_nested_agent_gives_its_pane_none_of_its_addresses() {
        use proto::msg_request::{self as asked, Caller as Called, Join, Post};
        let wake_socket = asked::Inbox {
            socket: "/tmp/nested.sock".to_string(),
            inode: 7,
            harness: String::new(),
            wake: String::new(),
            variable: String::new(),
        };
        let nested =
            |as_name: Option<&str>, wake_socket: Option<asked::Inbox>, request, its_own| {
                let caller = Called {
                    as_name: as_name.map(str::to_string),
                    wake_socket,
                    pane: Some("p1".to_string()),
                    directory: None,
                    token: None,
                    offered: Vec::new(),
                    harness: None,
                };
                let request = proto::MsgRequest { caller: Some(caller), request: Some(request) };
                let caller = as_nested(request, its_own).caller.unwrap();
                (caller.pane, caller.wake_socket.map(|wake_socket| wake_socket.socket))
            };
        let post = || Asked::Post(Post { body: "hi".to_string(), ..Post::default() });
        let join = |name: Option<&str>| {
            Asked::Join(Join { name: name.map(str::to_string), group: Some("g".into()) })
        };
        let pane = (Some("p1".to_string()), None);
        let own = (None, Some("/tmp/nested.sock".to_string()));

        let read = || Asked::Read(asked::Read { group: None, ..Default::default() });
        let with = || Some(wake_socket.clone());
        assert_eq!(nested(None, with(), post(), false), pane, "a post as the pane");
        assert_eq!(nested(None, with(), join(None), false), pane, "a join as the pane");
        assert_eq!(nested(None, with(), join(Some("helper")), false), own, "join --name");
        assert_eq!(nested(Some("helper"), with(), post(), false), own, "--as");
        assert_eq!(nested(None, with(), read(), true), own, "a read once it joined as itself");
        assert_eq!(nested(None, with(), post(), true), own, "a post once it joined as itself");
        assert_eq!(nested(None, None, post(), false), pane, "codex exec");
    }

    #[test]
    fn entry_of_carries_raised_about_pane() {
        let make = |raised: Option<zeno_msg::Raised>, about_pane: Option<&str>| Entry {
            seq: 1,
            at_ms: 1000,
            what: What::Message {
                author: "@zeno".to_string(),
                to: vec!["@human".to_string()],
                body: "Check this pane".to_string(),
                delivery: zeno_msg::PostedDelivery::default(),
                no_reply: false,
                answers: Vec::new(),
                recommended: None,
                answering: None,
                via: None,
                operation: None,
                via_plugin: Some("helpers".to_string()),
                via_pane: None,
                raised: raised.map(Box::new),
                about_pane: about_pane.map(Into::into),
                helpers_of: None,
                author_kind: None,
            },
        };
        let with_raised = entry_of(&make(
            Some(zeno_msg::Raised {
                plugin: "helpers".to_string(),
                operation: "op".to_string(),
                pane: Some("p1".to_string()),
                ..zeno_msg::Raised::default()
            }),
            None,
        ));
        let Some(msg_answer::entry::What::Post(post)) = with_raised.what else {
            panic!("expected Post");
        };
        assert_eq!(post.about_pane.as_deref(), Some("p1"));

        // Replicated entry carries about_pane without a home-only Raised block.
        let replicated = entry_of(&make(None, Some("p2")));
        let Some(msg_answer::entry::What::Post(replica_post)) = replicated.what else {
            panic!("expected Post");
        };
        assert_eq!(replica_post.about_pane.as_deref(), Some("p2"));

        let without_about = entry_of(&make(None, None));
        let Some(msg_answer::entry::What::Post(plain)) = without_about.what else {
            panic!("expected Post");
        };
        assert_eq!(plain.about_pane, None);
    }
}
