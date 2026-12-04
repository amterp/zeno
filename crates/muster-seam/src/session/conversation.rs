//! A group's conversation, as the app keeps it (mip/0009-group-conversation.md, sections 1-4 and
//! 7): one followed log per visible group and a view and message box for each conversation pane.
//!
//! The rules - what folds, where the unread line goes, whom a draft addresses - are the core's
//! (`muster_core::conversation`). This asks the daemons, keeps what they answered, and tells the
//! shell.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use muster_core::attention::GroupKey;
use muster_core::composition::{DaemonId, PaneKey};
use muster_core::conversation::{self, Named};
use muster_core::conversation::{
    Draft, Edit, Group, Member, ThreadView, Unread, UtcOffsets, What, draft, members, thread,
};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::intent::{BackendIntent, Refusal};
use muster_core::mirror::backend::PaneId;
use muster_core::posting::{self, Sent};
use muster_core::roster::Roster;
use muster_daemon_client::control::Control;
use muster_daemon_client::convert::messaging;
use muster_daemon_proto::msg_answer;
use muster_daemon_proto::msg_request::{self, Request as Asked};

use super::{SESSION, Session, WindowId, answer_as_human, answered_as_human, save};
use crate::proto::{self, Event, Response, event, response};
use crate::{convert, ffi};

/// How many entries a page of a group's history holds.
const PAGE: u32 = 200;

/// How long the thread following a group waits on its follow at a time, between looking at
/// whether anybody still shows the group and whether a member moved.
const SLICE: Duration = Duration::from_millis(250);

/// How long it waits before asking again a daemon that could not answer.
const RETRY: Duration = Duration::from_secs(1);

/// How long a draft waits, unchanged, before it is written down: typing is a burst of edits, and
/// the arrangement is one file.
const DRAFT_QUIET: Duration = Duration::from_secs(1);

/// One window's view of the conversation it shows.
#[derive(Debug, Clone)]
pub(crate) struct Showing {
    group: GroupKey,
    pane: PaneKey,
    view: ThreadView,
    thread_sent: Option<proto::ConversationChanged>,
    members_sent: Option<proto::ConversationMembersChanged>,
    box_sent: Option<proto::MessageBoxChanged>,
    /// The window's last post here that was kept, and whom it woke, said under it.
    posted: Option<(u64, String)>,
}

/// Where a post from a message box stands, with what settling an unknown one from the log needs.
#[derive(Debug, Clone)]
pub(crate) struct Sending {
    sent: Sent,
    /// The draft as it was sent, which a kept post clears only while the box still holds it.
    draft: Draft,
    /// The last entry the conversation held when it was sent.
    after: u64,
}

/// What the app holds about a group some window shows.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    group: Group,
    /// Whether the first page has arrived.
    loaded: bool,
    /// Why the log could not be fetched, while it cannot.
    failed: Option<String>,
    /// A member's pane changed, so why it has not read may have too: `Who` is asked again.
    members_moved: bool,
    /// Which fetch of the group's log this is. A log let go and shown again at once is fetched
    /// afresh, and the thread still following the one before must leave the new one alone.
    generation: u64,
    /// The group is gone, so nothing follows it: showing it again asks afresh.
    ended: bool,
}

/// One follow thread's group: the log of one generation, which the thread fetches, follows and
/// writes into, and which it ends with.
#[derive(Debug, Clone)]
struct Following {
    group: GroupKey,
    generation: u64,
}

impl Following {
    /// The group's log while it is still the generation this thread fetched.
    fn shared<'a>(&self, session: &'a mut Session) -> Option<&'a mut Shared> {
        session
            .conversations
            .get_mut(&self.group)
            .filter(|shared| shared.generation == self.generation)
    }

    /// Whoever follows the group's log now, if any window shows it.
    fn now(group: &GroupKey) -> Option<Following> {
        let session = poison::lock(&SESSION, "session");
        let generation = session.conversations.get(group)?.generation;
        Some(Following { group: group.clone(), generation })
    }
}

impl Session {
    /// Whether the human is reading `group` in its conversation: shown in the window in front,
    /// while that window is focused (MIP-9, section 2), once its log has arrived. A second
    /// window showing it while another is in front reads nothing until it comes to the front, and
    /// a conversation still fetching, or failing to fetch, shows the human no message to read.
    pub(super) fn looking_at_conversation(&self, group: &GroupKey) -> bool {
        let front = &self.windows[self.front];
        front.is_open()
            && self.attention.focused()
            && front
                .conversations
                .get(group)
                .is_some_and(|shown| self.keyboard_key(self.front).as_ref() == Some(&shown.pane))
            && self.conversations.get(group).is_some_and(|shared| shared.loaded)
    }

    /// The open windows showing `group`'s conversation.
    fn showing(&self, group: &GroupKey) -> Vec<WindowId> {
        self.windows
            .iter()
            .filter(|(_, window)| window.is_open() && window.conversations.contains_key(group))
            .map(|(id, _)| id)
            .collect()
    }

    /// Opens `group`'s message box in each of `windows` showing it with the draft a conversation
    /// opens with, in place of none or of one the human has done nothing with, once there is a
    /// log and a policy to open it from. Whoever last wrote to the human, whom it opens
    /// addressed to, can change while the conversation is not shown.
    fn refresh_openings(&mut self, group: &GroupKey, windows: &[WindowId]) {
        let Some(shared) = self.conversations.get(group).filter(|shared| shared.loaded) else {
            return;
        };
        let opening = draft::opening(&shared.group);
        for &id in windows {
            let window = &mut self.windows[id];
            let shows = window.conversations.contains_key(group);
            if shows && window.drafts.get(group).is_none_or(Draft::untouched) {
                window.drafts.insert(group.clone(), opening.clone());
            }
        }
    }
}

pub(crate) static OPENING: Mutex<()> = Mutex::new(());

pub(crate) fn open_pane(key: &GroupKey) -> Option<(PaneKey, String)> {
    let session = poison::lock(&SESSION, "session");
    session.backends.iter().find_map(|(daemon, backend)| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        let pane = mirror.panes().find(|pane| pane.conversation.as_ref() == Some(key))?;
        Some((PaneKey::new(daemon, &pane.id), pane.callsign.clone().unwrap_or_default()))
    })
}

pub(crate) fn show(window: WindowId, daemon: &str, group: &str, placement: &str) -> Response {
    if group.is_empty() {
        return Response::failure(
            "no group was named, so no conversation was shown: `muster msg open --group G`",
        );
    }
    let daemon = match daemon {
        "" => match super::first_local_daemon(window) {
            Some(daemon) => daemon,
            None => {
                return Response::failure(
                    "this window is attached to no daemon on this machine, so no conversation \
                     was shown; name one with --daemon",
                );
            }
        },
        named => DaemonId::new(named),
    };
    let key = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(&daemon) else {
            return Response::failure(format!(
                "this window is attached to no daemon called {daemon}, so {group}'s conversation \
                 was not shown"
            ));
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        let known = mirror.human_notices().map(|(group, _)| group.as_str());
        let group = match conversation::named(group, known) {
            Named::Group(group) => group,
            Named::Unknown(known) => return unknown_group(group, &daemon, &known),
            Named::Several(several) => {
                return Response::failure(format!(
                    "{group} is the name of a group on more than one machine ({}), so no \
                     conversation was shown; name the one you mean",
                    several.join(", ")
                ));
            }
        };
        GroupKey { daemon, group }
    };
    let _opening = poison::lock(&OPENING, "conversation-open");
    if let Some((pane, callsign)) = open_pane(&key) {
        if let Err(refusal) = super::focus(window, &pane.daemon, &pane.pane) {
            return crate::handler::relayed(Err(refusal));
        }
        let holder = {
            let session = poison::lock(&SESSION, "session");
            session
                .locate(&pane.pane)
                .and_then(|(_, tab)| session.holding.holders().holder(&tab))
                .map_or_else(|| session.windows[window].name.to_string(), ToString::to_string)
        };
        return opened(holder, pane.pane.to_string(), callsign);
    }
    let response = crate::handler::open_conversation_pane(window, key, placement);
    match response.payload {
        Some(response::Payload::Made(made)) => {
            opened(super::window_name(window), made.pane_id, made.callsign)
        }
        _ => response,
    }
}

fn opened(window: String, pane_id: String, callsign: String) -> Response {
    Response {
        payload: Some(response::Payload::Opened(proto::Opened { window, pane_id, callsign })),
    }
}

fn unknown_group(group: &str, daemon: &DaemonId, known: &[String]) -> Response {
    let known = if known.is_empty() {
        "you are in no group there".to_string()
    } else {
        format!("the groups you are in there are {}", known.join(", "))
    };
    Response::failure(format!(
        "you are in no group called {group} on {daemon}, so no conversation was shown; {known}"
    ))
}

pub(crate) fn leave(window: WindowId, daemon: &str, pane: &str) -> Response {
    let target = {
        let session = poison::lock(&SESSION, "session");
        let held = &session.windows[window];
        if pane.is_empty() {
            session
                .keyboard_key(window)
                .filter(|key| held.conversations.values().any(|shown| &shown.pane == key))
        } else {
            held.conversations
                .values()
                .find(|shown| {
                    shown.pane.daemon.as_str() == daemon && shown.pane.pane.as_str() == pane
                })
                .map(|shown| shown.pane.clone())
        }
    };
    let Some(target) = target else {
        return Response::noted("no conversation pane to close");
    };
    let intent = BackendIntent::ClosePane { pane: target.pane, by: None };
    crate::handler::relayed(
        super::submit(window, &target.daemon, &intent, super::Keyboard::Follows)
            .map(|_| Response::ok()),
    )
}

pub(super) struct VisibilityChanges {
    windows: Vec<WindowId>,
    starts: Vec<Following>,
    changed_drafts: BTreeSet<WindowId>,
}

impl VisibilityChanges {
    pub(super) fn publish(self) {
        for window in self.changed_drafts {
            save_soon(window);
        }
        announce(&self.windows);
        for following in &self.starts {
            follow(following);
        }
    }
}

pub(super) struct Placement {
    group: GroupKey,
    pane: PaneKey,
    on_screen: bool,
}

pub(super) fn placed_in(roster: &Roster) -> Vec<Placement> {
    roster
        .panes()
        .filter_map(|pane| {
            Some(Placement {
                group: pane.conversation.clone()?,
                pane: pane.key.clone(),
                on_screen: pane.on_screen,
            })
        })
        .collect()
}

fn move_boxes(session: &mut Session, placed: &[(WindowId, Vec<Placement>)]) -> BTreeSet<WindowId> {
    let Session { backends, conversation_windows, windows, .. } = session;
    conversation_windows.retain(|pane, _| super::mirrored(backends, pane));
    let mut changed = BTreeSet::new();
    for (to, panes) in placed {
        for placement in panes {
            let Some(from) = conversation_windows.insert(placement.pane.clone(), *to) else {
                continue;
            };
            if from == *to {
                continue;
            }
            let group = &placement.group;
            if let Some(draft) = windows[from].drafts.remove(group) {
                windows[*to].drafts.insert(group.clone(), draft);
                changed.extend([from, *to]);
            }
            if let Some(post) = windows[from].sending.remove(group) {
                windows[*to].sending.insert(group.clone(), post);
            }
        }
    }
    changed
}

/// Derive conversations from the panes the window draws, including restored panes.
pub(super) fn sync(
    session: &mut Session,
    placed: Vec<(WindowId, Vec<Placement>)>,
) -> VisibilityChanges {
    let changed_drafts = move_boxes(session, &placed);
    let mut windows = Vec::new();
    let mut all_groups = BTreeSet::new();
    let mut open = BTreeSet::new();
    for (id, placed) in placed {
        let mut next: BTreeMap<_, _> = placed
            .into_iter()
            .filter(|placement| placement.on_screen)
            .map(|placement| (placement.group, placement.pane))
            .collect();
        open.insert(id);
        all_groups.extend(next.keys().cloned());
        let held = &mut session.windows[id].conversations;
        let before = held.len();
        held.retain(|group, shown| {
            if next.get(group) == Some(&shown.pane) {
                next.remove(group);
                true
            } else {
                false
            }
        });
        if before != held.len() || !next.is_empty() {
            windows.push(id);
        }
        for (group, pane) in next {
            let unread_from = session
                .attention
                .human_notice(&group)
                .filter(|notice| notice.count > 0 && notice.first > 0)
                .map(|notice| notice.first);
            held.insert(
                group.clone(),
                Showing {
                    group,
                    pane,
                    view: ThreadView { unread_from, ..ThreadView::default() },
                    posted: None,
                    thread_sent: None,
                    members_sent: None,
                    box_sent: None,
                },
            );
        }
    }
    for id in session.windows.ids() {
        if !open.contains(&id) {
            session.windows[id].conversations.clear();
        }
    }
    session.conversations.retain(|group, _| all_groups.contains(group));
    let mut starts = Vec::new();
    static GENERATIONS: AtomicU64 = AtomicU64::new(0);
    for group in all_groups {
        if session.conversations.contains_key(&group) {
            session.refresh_openings(&group, &windows);
            continue;
        }
        let generation = GENERATIONS.fetch_add(1, Ordering::Relaxed);
        session.conversations.insert(group.clone(), Shared { generation, ..Shared::default() });
        starts.push(Following { group, generation });
    }
    VisibilityChanges { windows, starts, changed_drafts }
}

fn follow(following: &Following) {
    let spawned = std::thread::Builder::new().name("muster-conversation".into()).spawn({
        let following = following.clone();
        move || follow_log(&following)
    });
    if let Err(error) = spawned {
        failed(following, &format!("no thread could be started to fetch it ({error})"));
    }
}

fn follow_log(following: &Following) {
    let group = &following.group;
    loop {
        if !shown(following) {
            return;
        }
        match first_page(following) {
            Ok(()) => break,
            Err(Refusal::NotThere(why)) => return gone(following, &why),
            Err(refusal) => {
                failed(following, refusal.detail());
                std::thread::sleep(RETRY);
            }
        }
    }
    refresh_policy(following);
    {
        let mut session = poison::lock(&SESSION, "session");
        let windows = session.showing(group);
        session.refresh_openings(group, &windows);
    }
    refresh_members(following);
    announce_group(group, Parts::ALL);
    // Read for the human if they are looking at it, now that there is something to read.
    super::human_noticed(&group.daemon, &group.group);
    let mut connection: Option<Control> = None;
    let mut waiting = None;
    let mut telling = Coalesce::default();
    loop {
        if !shown(following) {
            return;
        }
        if telling.ready(Instant::now()) {
            tell(following, &mut telling);
        } else if members_moved(following) {
            refresh_members(following);
            // A conversation with one agent is titled with its callsign, which a rename moves.
            let one_agent = poison::lock(&SESSION, "session").partners.contains_key(group);
            announce_group(group, if one_agent { Parts::ALL } else { Parts::MEMBERS });
        }
        if waiting.is_none() {
            if connection.is_none() {
                match connect(group) {
                    Ok(opened) => connection = Some(opened),
                    Err(why) => {
                        again(group, &why);
                        continue;
                    }
                }
            }
            let log = msg_request::Log {
                group: group.group.clone(),
                since: head(following),
                follow: true,
                ..Default::default()
            };
            waiting = connection.as_ref().map(|opened| opened.as_human(Asked::Log(log)));
        }
        let Some(pending) = waiting.take() else { continue };
        match pending.poll(telling.wait(Instant::now())) {
            None => waiting = Some(pending),
            Some(Err(ended)) => {
                connection = None;
                again(group, &ended.to_string());
            }
            Some(Ok(answer)) => match answered_as_human(answer) {
                Ok(answer) => {
                    if let Some(changed_group) = arrived(following, &answer) {
                        telling.arrived(changed_group);
                    }
                }
                Err(Refusal::NotThere(why)) => return gone(following, &why),
                Err(refusal) => again(group, refusal.detail()),
            },
        }
    }
}

/// A connection of its own to the group's daemon, for its follow. The daemon answers one
/// connection's requests in order, and a follow is answered only once an entry arrives, so on the
/// window's own connection it would hold up every request after it: a post, a read, a pause.
fn connect(group: &GroupKey) -> Result<Control, String> {
    let socket = poison::lock(&SESSION, "session")
        .daemon_socket(&group.daemon)
        .ok_or_else(|| format!("this window is no longer attached to {}", group.daemon))?;
    Control::open(std::path::Path::new(&socket), "muster-conversation", |_, _| {})
        .map_err(|error| error.to_string())
}

/// Whether some open window still shows the group, in the log this thread fetched. Its log is
/// let go once none does, including once the last window showing it closed.
fn shown(following: &Following) -> bool {
    let mut session = poison::lock(&SESSION, "session");
    following.shared(&mut session).is_some()
}

fn head(following: &Following) -> u64 {
    let mut session = poison::lock(&SESSION, "session");
    following.shared(&mut session).map_or(0, |shared| shared.group.log.head())
}

fn members_moved(following: &Following) -> bool {
    let mut session = poison::lock(&SESSION, "session");
    following.shared(&mut session).is_some_and(|shared| std::mem::take(&mut shared.members_moved))
}

/// A follow that could not be answered: the daemon went, or a handover ended it. Asked again from
/// the last entry held once the daemon answers.
fn again(group: &GroupKey, why: &str) {
    log::info(
        "conversation.follow_again",
        fields! { "daemon" => group.daemon.to_string(), "group" => &group.group, "why" => why },
    );
    std::thread::sleep(RETRY);
}

fn failed(following: &Following, why: &str) {
    let group = &following.group;
    log::warn(
        "conversation.fetch_failed",
        fields! {
            "daemon" => group.daemon.to_string(),
            "group" => &group.group,
            "error" => why,
            "impact" => "the conversation shows no messages, and says why, until the log can be \
                         fetched; it keeps asking",
            "check" => "whether `muster msg log --group` answers for that group on that daemon",
        },
    );
    if let Some(shared) = following.shared(&mut poison::lock(&SESSION, "session")) {
        shared.failed =
            Some(format!("The group's messages could not be fetched: {why}. Muster keeps asking."));
    }
    announce_group(group, Parts::ALL);
}

/// A group deleted, or left from somewhere else, while a window shows it: it is said in the
/// conversation, and nothing asks after it again until it is shown again.
fn gone(following: &Following, why: &str) {
    let group = &following.group;
    log::info(
        "conversation.gone",
        fields! { "daemon" => group.daemon.to_string(), "group" => &group.group, "why" => why },
    );
    if let Some(shared) = following.shared(&mut poison::lock(&SESSION, "session")) {
        shared.failed = Some(format!(
            "{} was deleted or you left it, so nothing more arrives here.",
            group.group
        ));
        shared.ended = true;
    }
    announce_group(group, Parts::ALL);
}

/// The newest page of the group's log. A daemon before 1.8 does not page, and answers the whole
/// log: what a window showing a group kept there gets (MIP-9, section 7).
fn first_page(following: &Following) -> Result<(), Refusal> {
    let group = &following.group;
    let log =
        msg_request::Log { group: group.group.clone(), newest: Some(PAGE), ..Default::default() };
    let answer = answer_as_human(&group.daemon, Asked::Log(log))?;
    let held = messaging::log_page(&answer, &group.group);
    let count = held.entries.len();
    let settled = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(shared) = following.shared(&mut session) else { return Ok(()) };
        shared.group.called.extend(answer.called.clone());
        shared.group.log.behind = held.behind;
        shared.group.log.seen(held.last);
        shared.group.log.page(held.entries, held.earlier);
        shared.loaded = true;
        shared.failed = None;
        // A window's unknown post outlives the conversation being left, and the follow that
        // would have settled it ended with it: the page shows whether it was kept.
        settle(&mut session, group)
    };
    for window in settled {
        save_soon(window);
    }
    log::info(
        "conversation.fetched",
        fields! {
            "daemon" => group.daemon.to_string(),
            "group" => &group.group,
            "entries" => count,
            "earlier" => held.earlier,
        },
    );
    Ok(())
}

/// Entries that followed the last one held, kept for the shell to be told of (`tell`), or the
/// machine the group's replica is behind changing, which the follow says with no entries. Says
/// whether anything is to be told, and if so whether an entry changed the group.
fn arrived(following: &Following, answer: &muster_daemon_proto::MsgAnswer) -> Option<bool> {
    let group = &following.group;
    let held = messaging::log_page(answer, &group.group);
    let changed_group = held.entries.iter().any(|entry| !matches!(entry.what, What::Message(_)));
    // Not read here for the human: what wakes them arrives as the daemon's notice too, and
    // `human_noticed` reads it while they look. A message that wakes nobody asks for nothing.
    let settled = {
        let mut session = poison::lock(&SESSION, "session");
        let shared = following.shared(&mut session)?;
        shared.group.called.extend(answer.called.clone());
        let moved = shared.group.log.behind != held.behind;
        shared.group.log.behind = held.behind;
        shared.group.log.seen(held.last);
        let new = shared.group.log.followed(held.entries);
        if new.is_empty() {
            return moved.then_some(false);
        }
        settle(&mut session, group)
    };
    for window in settled {
        save_soon(window);
    }
    Some(changed_group)
}

/// Tells the shell what arrived since it was last told: who is in the group and why each has
/// not read, asked again, the group's policy too when a change to the group arrived, and every
/// part of the conversation.
fn tell(following: &Following, telling: &mut Coalesce) {
    if telling.changed_group {
        refresh_policy(following);
    }
    refresh_members(following);
    announce_group(&following.group, Parts::ALL);
    telling.told(Instant::now());
}

/// When to tell the shell of entries that arrived: at once for the first after a quiet
/// [`SLICE`], then at most once a slice while they keep coming. Each telling asks the daemon who
/// is in the group and rebuilds the whole thread, so a chatty group would otherwise cost a round
/// trip and a thread's worth of event per message.
#[derive(Debug, Default)]
struct Coalesce {
    /// When the shell was last told.
    told: Option<Instant>,
    /// Entries arrived since.
    due: bool,
    /// One of them changed the group, so its policy is asked again too.
    changed_group: bool,
}

impl Coalesce {
    fn arrived(&mut self, changed_group: bool) {
        self.due = true;
        self.changed_group |= changed_group;
    }

    /// Whether what arrived is to be told at `now`.
    fn ready(&self, now: Instant) -> bool {
        self.due && self.told.is_none_or(|told| now.duration_since(told) >= SLICE)
    }

    fn told(&mut self, now: Instant) {
        self.told = Some(now);
        self.due = false;
        self.changed_group = false;
    }

    /// How long the follow may wait for more before what arrived is due to be told.
    fn wait(&self, now: Instant) -> Duration {
        match self.told {
            Some(told) if self.due => (told + SLICE).saturating_duration_since(now),
            _ => SLICE,
        }
    }
}

/// Settles each window's unknown post to `group` that the log now shows was kept: its draft
/// clears, as a kept post's does. Says which windows' drafts changed.
fn settle(session: &mut Session, group: &GroupKey) -> Vec<WindowId> {
    let Some(shared) = session.conversations.get(group) else { return Vec::new() };
    let opening = draft::opening(&shared.group);
    let mut settled = Vec::new();
    for id in session.windows.ids() {
        let window = &mut session.windows[id];
        let Some(sending) = window.sending.get(group) else { continue };
        if !matches!(sending.sent, Sent::Unknown { .. }) {
            continue;
        }
        let Some(seq) = posting::settles(
            shared.group.log.logged(),
            sending.after,
            &sending.draft.to,
            &sending.draft.body(),
        ) else {
            continue;
        };
        let said = posting::KEPT_UNANSWERED.to_string();
        let sent = sending.draft.clone();
        window.sending.insert(
            group.clone(),
            Sending {
                sent: Sent::Posted { seq, said: said.clone(), heard: true },
                draft: sent.clone(),
                after: seq,
            },
        );
        clear_if_unchanged(window, group, &sent, &opening);
        if let Some(shown) = window.conversations.get_mut(group) {
            shown.posted = Some((seq, said));
        }
        settled.push(id);
    }
    settled
}

/// Puts the opening draft in place of the one a kept post was sent from, unless the human has
/// written something else in the box since: that is theirs, and was never sent.
fn clear_if_unchanged(window: &mut super::Window, group: &GroupKey, sent: &Draft, opening: &Draft) {
    let unchanged = window.drafts.get(group).is_none_or(|held| {
        held.text == sent.text
            && held.to == sent.to
            && held.urgent == sent.urgent
            && held.picked == sent.picked
    });
    if unchanged {
        window.drafts.insert(group.clone(), opening.clone());
    }
}

/// Asks the group's daemon for its policy, which says whom an unaddressed post wakes and whether
/// the group is paused.
fn refresh_policy(following: &Following) {
    let group = &following.group;
    let answer = match answer_as_human(&group.daemon, Asked::Groups(msg_request::Groups {})) {
        Ok(answer) => answer,
        Err(refusal) => {
            log::info(
                "conversation.policy_unknown",
                fields! {
                    "daemon" => group.daemon.to_string(),
                    "group" => &group.group,
                    "why" => refusal.detail(),
                },
            );
            return;
        }
    };
    let Some(msg_answer::Answer::Groups(groups)) = answer.answer else { return };
    let Some(policy) = groups
        .groups
        .into_iter()
        .find(|held| held.name == group.group)
        .and_then(|held| held.policy)
    else {
        return;
    };
    let policy = messaging::policy(policy);
    if let Some(shared) = following.shared(&mut poison::lock(&SESSION, "session")) {
        shared.group.policy = Some(policy);
    }
}

/// Asks the group's daemon who is in it, and why each member has not read what waits on it.
fn refresh_members(following: &Following) {
    let group = &following.group;
    let who = msg_request::Who { group: Some(group.group.clone()) };
    let answer = match answer_as_human(&group.daemon, Asked::Who(who)) {
        Ok(answer) => answer,
        Err(refusal) => {
            log::info(
                "conversation.members_unknown",
                fields! {
                    "daemon" => group.daemon.to_string(),
                    "group" => &group.group,
                    "why" => refusal.detail(),
                },
            );
            return;
        }
    };
    let called = answer.called.clone();
    let Some(msg_answer::Answer::Members(listed)) = answer.answer else { return };
    let mut session = poison::lock(&SESSION, "session");
    let panes: Vec<Option<PaneKey>> = listed
        .members
        .iter()
        .map(|member| member.pane.as_deref().and_then(|pane| pane_of(&session, group, pane)))
        .collect();
    let Some(shared) = following.shared(&mut session) else { return };
    shared.group.called.extend(called);
    let members = listed
        .members
        .into_iter()
        .zip(panes)
        .map(|(member, pane)| {
            let liveness = messaging::liveness(member.liveness());
            let unread = member.unread.into_iter().find(|unread| unread.group == group.group).map(
                |unread| Unread {
                    first: unread.first,
                    from: unread
                        .from
                        .iter()
                        .map(|from| shared.group.shown(from))
                        .collect::<Vec<_>>()
                        .join(", "),
                    why: unread.why,
                },
            );
            Member { liveness, name: member.name, pane, unread }
        })
        .collect();
    shared.group.members = Some(members);
}

/// The pane a member is in, when this window follows it: on the group's daemon, or for a member
/// on another machine, whichever attached daemon holds it. A pane's name is unique across
/// machines.
pub(super) fn pane_of(session: &Session, group: &GroupKey, pane: &str) -> Option<PaneKey> {
    let id = PaneId::new(pane.split('@').next().unwrap_or(pane));
    let holds = |daemon: &DaemonId| {
        session.backends.get(daemon).is_some_and(|backend| {
            poison::lock(&backend.mirror, "mirror").panes().any(|held| held.id == id)
        })
    };
    if holds(&group.daemon) {
        return Some(PaneKey::new(&group.daemon, &id));
    }
    session.backends.keys().find(|daemon| holds(daemon)).map(|daemon| PaneKey::new(daemon, &id))
}

/// What the one agent in `group`'s conversation with the person is called, when a window
/// holds its pane: its callsign, or its label from a daemon before callsigns.
fn partner_called(session: &Session, group: &GroupKey) -> Option<String> {
    let pane = session.partners.get(group)?.pane.as_ref()?;
    let mirror = poison::lock(&session.backends.get(&pane.daemon)?.mirror, "mirror");
    let held = mirror.panes().find(|held| held.id == pane.pane)?;
    Some(held.callsign.clone().unwrap_or_else(|| muster_core::roster::pane_label(held)))
}

pub(super) fn messaging_changed() {
    let mut session = poison::lock(&SESSION, "session");
    for shared in session.conversations.values_mut() {
        shared.members_moved = true;
    }
}

/// Fetches the page of `group`'s log before the earliest entry held, for every window showing it.
pub(crate) fn load_earlier(daemon: &str, group: &str) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let before = {
        let session = poison::lock(&SESSION, "session");
        let Some(shared) = session.conversations.get(&key) else {
            return Response::failure(format!(
                "no window shows {group}'s conversation, so there is nothing to page"
            ));
        };
        if !shared.group.log.earlier() {
            return Response::noted("the conversation already holds the group's whole log");
        }
        shared.group.log.earliest()
    };
    let log = msg_request::Log {
        group: key.group.clone(),
        newest: Some(PAGE),
        before,
        ..Default::default()
    };
    let answer = match answer_as_human(&key.daemon, Asked::Log(log)) {
        Ok(answer) => answer,
        Err(refusal) => return refused(&refusal),
    };
    let held = messaging::log_page(&answer, &key.group);
    if let Some(shared) = poison::lock(&SESSION, "session").conversations.get_mut(&key) {
        shared.group.called.extend(answer.called.clone());
        shared.group.log.page(held.entries, held.earlier);
    }
    announce_group(&key, Parts::ALL);
    Response::ok()
}

/// Pauses `group` or resumes it, as the human.
pub(crate) fn pause(daemon: &str, group: &str, paused: bool) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let asked = if paused {
        Asked::Pause(msg_request::Pause { group: key.group.clone() })
    } else {
        Asked::Resume(msg_request::Resume { group: key.group.clone() })
    };
    if let Err(refusal) = answer_as_human(&key.daemon, asked) {
        return refused(&refusal);
    }
    if let Some(following) = Following::now(&key) {
        refresh_policy(&following);
        announce_group(&key, Parts::ALL);
    }
    Response::ok()
}

fn refused(refusal: &Refusal) -> Response {
    match refusal {
        Refusal::Unanswered { detail, .. } => Response::unanswered(detail.clone()),
        refusal => Response::failure(refusal.detail().to_string()),
    }
}

/// Opens the fold whose first message is `first`, for `window` until it leaves.
pub(crate) fn open_fold(window: WindowId, daemon: &str, group: &str, first: u64) -> Response {
    viewing(window, daemon, group, |view| {
        view.open_folds.insert(first);
    })
}

/// Shows message `seq` whole in `window`.
pub(crate) fn show_whole(window: WindowId, daemon: &str, group: &str, seq: u64) -> Response {
    viewing(window, daemon, group, |view| {
        view.whole.insert(seq);
    })
}

fn viewing(
    window: WindowId,
    daemon: &str,
    group: &str,
    change: impl FnOnce(&mut ThreadView),
) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    {
        let mut session = poison::lock(&SESSION, "session");
        match session.windows[window].conversations.get_mut(&key) {
            Some(shown) => change(&mut shown.view),
            _ => {
                return Response::failure(format!(
                    "this window is not showing {group}'s conversation, so nothing in it was \
                     opened"
                ));
            }
        }
    }
    announce(&[window]);
    Response::ok()
}

/// Takes the message box as the shell holds it after the person changed it, and answers with the
/// draft as the core keeps it. Announced only when the edit takes the last post's outcome away
/// (`shown_box`): the shell already holds what it sent, and an event carrying it back could land
/// after the next keystroke and undo it.
pub(crate) fn save_draft(window: WindowId, daemon: &str, group: &str, edit: Edit) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let (answer, told) = {
        let mut session = poison::lock(&SESSION, "session");
        let Session { conversations, windows, .. } = &mut *session;
        if !windows[window].conversations.contains_key(&key) {
            return Response::failure("that conversation pane is no longer in this view");
        }
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        let before =
            windows[window].drafts.get(&key).cloned().unwrap_or_else(|| draft::opening(group));
        let edited = draft::edited(&before, edit, group);
        let answer =
            convert::message_box_draft(&edited.draft, edited.cursor, &edited.completions, group);
        let held = &mut windows[window];
        let cleared = edited_past_outcome(held, &key, &before, &edited.draft);
        held.drafts.insert(key.clone(), edited.draft);
        let told = shown_box(held, &key, group, cleared, &answer);
        (answer, told)
    };
    tell_box(told);
    save_soon(window);
    Response { payload: Some(response::Payload::Draft(answer)) }
}

/// Takes the outcome under the box away once the human writes the next draft: a kept post's
/// "Sent" and a refused one's "Not sent" are about words the box no longer holds. An unknown one
/// stays until the log settles it or the human sends again, since it warns that sending again
/// could post the message twice. Says whether it took one away.
fn edited_past_outcome(
    window: &mut super::Window,
    group: &GroupKey,
    before: &Draft,
    after: &Draft,
) -> bool {
    let changed = before.text != after.text
        || before.to != after.to
        || before.urgent != after.urgent
        || before.picked != after.picked;
    let past = matches!(
        window.sending.get(group),
        Some(Sending { sent: Sent::Posted { .. } | Sent::Refused { .. }, .. })
    );
    if changed && past {
        window.sending.remove(group);
    }
    changed && past
}

/// Records the message box a window showing `key` now holds, which the shell already has from
/// the edit's answer. When the edit took the outcome under it away, the shell is told, with the
/// very draft the answer carries: one carrying the box as `message_box` builds it would put the
/// cursor at the end of the words while the human writes in their middle.
fn shown_box(
    window: &mut super::Window,
    key: &GroupKey,
    group: &Group,
    cleared: bool,
    answer: &proto::MessageBoxDraft,
) -> Option<(String, proto::MessageBoxChanged)> {
    let current = message_box(window, key, group);
    let shown = window.conversations.get_mut(key)?;
    shown.box_sent = Some(current);
    cleared.then(|| {
        let told = proto::MessageBoxChanged {
            daemon_id: key.daemon.to_string(),
            group: key.group.clone(),
            draft: Some(answer.clone()),
            sent: None,
        };
        (window.name.to_string(), told)
    })
}

fn tell_box(told: Option<(String, proto::MessageBoxChanged)>) {
    let Some((name, told)) = told else { return };
    let _telling = poison::lock(&TELLING, "conversation");
    ffi::emit(&Event::new(event::Payload::MessageBoxChanged(told)).for_window(&name));
}

/// Picks answer `answer` of question `question` for `window`'s message box in `group`, or takes
/// the pick back, and answers with the draft (MIP-9, section 6). Nothing is sent.
pub(crate) fn pick(
    window: WindowId,
    daemon: &str,
    group: &str,
    question: u64,
    answer: Option<u32>,
) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let answer = answer.map(|answer| usize::try_from(answer).unwrap_or(usize::MAX));
    let (answered, told) = {
        let mut session = poison::lock(&SESSION, "session");
        let Session { conversations, windows, .. } = &mut *session;
        if !windows[window].conversations.contains_key(&key) {
            return Response::failure("that conversation pane is no longer in this view");
        }
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        let before =
            windows[window].drafts.get(&key).cloned().unwrap_or_else(|| draft::opening(group));
        let picked = match draft::pick(&before, question, answer, group) {
            Ok(picked) => picked,
            Err(why) => return Response::failure(why),
        };
        let cursor = picked.text.chars().count();
        let answered = convert::message_box_draft(&picked, cursor, &[], group);
        let held = &mut windows[window];
        let cleared = edited_past_outcome(held, &key, &before, &picked);
        held.drafts.insert(key.clone(), picked);
        let told = shown_box(held, &key, group, cleared, &answered);
        (answered, told)
    };
    tell_box(told);
    save_soon(window);
    Response { payload: Some(response::Payload::Draft(answered)) }
}

/// Posts `window`'s draft for `group` as the human (MIP-9, sections 3 and 4).
pub(crate) fn post(window: WindowId, daemon: &str, group: &str) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let (draft, after, pane) = {
        let mut session = poison::lock(&SESSION, "session");
        let after = session.conversations.get(&key).map_or(0, |shared| shared.group.log.head());
        let held = &mut session.windows[window];
        let Some(shown) = held.conversations.get(&key) else {
            return Response::failure("that conversation pane is no longer in this view");
        };
        let pane = shown.pane.clone();
        let Some(draft) = held.drafts.get(&key).filter(|draft| draft.sends()) else {
            return Response::failure(
                "the message box is empty and no answer is picked, so nothing was posted",
            );
        };
        if matches!(held.sending.get(&key), Some(Sending { sent: Sent::Pending { .. }, .. })) {
            return Response::failure(
                "a post from this message box is still on its way; it was not sent again",
            );
        }
        let draft = draft.clone();
        held.sending.insert(
            key.clone(),
            Sending {
                sent: Sent::Pending { text: draft.text.clone() },
                draft: draft.clone(),
                after,
            },
        );
        (draft, after, pane)
    };
    announce(&[window]);
    let sent = super::posting::post_as_human(
        &key,
        &draft.to,
        &draft.text,
        &draft.body(),
        draft.picked.as_ref(),
        draft.urgent,
        after,
    );
    log::info(
        "conversation.posted",
        fields! {
            "daemon" => key.daemon.to_string(),
            "group" => &key.group,
            "outcome" => super::posting::outcome(&sent),
        },
    );
    let response = super::posting::response(&sent);
    let (settled, window) = {
        let mut session = poison::lock(&SESSION, "session");
        let window = session.conversation_windows.get(&pane).copied().unwrap_or(window);
        let Session { conversations, windows, .. } = &mut *session;
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        let held = &mut windows[window];
        if let Sent::Posted { seq, said, .. } = &sent {
            clear_if_unchanged(held, &key, &draft, &draft::opening(group));
            if let Some(shown) = held.conversations.get_mut(&key) {
                shown.posted = Some((*seq, said.clone()));
            }
        }
        held.sending.insert(key.clone(), Sending { sent, draft, after });
        // The follow may have brought the post's entry while it was still pending, when there
        // was nothing to settle, and nothing would bring it again.
        (settle(&mut session, &key), window)
    };
    let mut changed = settled;
    if !changed.contains(&window) {
        changed.push(window);
    }
    for each in &changed {
        save_soon(*each);
    }
    announce(&changed);
    response
}

/// Notes that a pane's agent changed state, so a group showing it as a member asks again why it
/// has not read: whether it is at a dialog, or at work, is what that says.
pub(crate) fn member_moved(pane: &PaneKey) {
    let mut session = poison::lock(&SESSION, "session");
    for shared in session.conversations.values_mut() {
        let member = shared.group.members.iter().flatten().any(|m| m.pane.as_ref() == Some(pane));
        if member {
            shared.members_moved = true;
        }
    }
}

/// Writes `window`'s drafts down once they have been still for a moment.
fn save_soon(window: WindowId) {
    static DUE: Mutex<(BTreeSet<WindowId>, Option<Instant>)> = Mutex::new((BTreeSet::new(), None));
    let starting = {
        let mut due = poison::lock(&DUE, "drafts");
        due.0.insert(window);
        let starting = due.1.is_none();
        due.1 = Some(Instant::now() + DRAFT_QUIET);
        starting
    };
    if !starting {
        return;
    }
    let spawned = std::thread::Builder::new().name("muster-drafts".into()).spawn(|| {
        let windows = loop {
            let wait = {
                let mut due = poison::lock(&DUE, "drafts");
                match due.1 {
                    Some(at) if at > Instant::now() => at - Instant::now(),
                    _ => {
                        due.1 = None;
                        break std::mem::take(&mut due.0);
                    }
                }
            };
            std::thread::sleep(wait);
        };
        let mut session = poison::lock(&SESSION, "session");
        for window in windows {
            save(&mut session, window);
        }
    });
    if let Err(error) = spawned {
        log::warn(
            "conversation.drafts_unsaved",
            fields! {
                "error" => error.to_string(),
                "impact" => "the drafts are written with the arrangement's next save instead, \
                             which every change to the window makes",
                "check" => "the process's thread limit",
            },
        );
        poison::lock(&DUE, "drafts").1 = None;
    }
}

/// Held while events about the conversation are sent, and while `announce_parts` settles what to
/// send, so that no event built from an older state is sent after one built from a newer. An
/// edit's own event (`tell_box`) is built under the session's lock instead, from the state it
/// left.
static TELLING: Mutex<()> = Mutex::new(());

/// Which of a conversation's three events to settle: each changes at its own pace, and settling
/// one is never a reason to rebuild another.
#[derive(Debug, Clone, Copy)]
struct Parts {
    thread: bool,
    members: bool,
    message_box: bool,
}

impl Parts {
    const ALL: Parts = Parts { thread: true, members: true, message_box: true };
    const MEMBERS: Parts = Parts { thread: false, members: true, message_box: false };
}

/// Tells the shell what changed of every window showing `group`.
fn announce_group(group: &GroupKey, parts: Parts) {
    let windows = poison::lock(&SESSION, "session").showing(group);
    announce_parts(&windows, parts, Some(group));
}

/// Tells the shell what each of these windows' conversation, members and message box are, where
/// they changed since it was last told.
pub(crate) fn announce(windows: &[WindowId]) {
    announce_parts(windows, Parts::ALL, None);
}

/// Settled and sent under one lock of its own, as the banners are: the handler's thread and each
/// group's following thread call this, and one that settled first and sent second would leave the
/// shell drawing an older thread.
fn announce_parts(windows: &[WindowId], parts: Parts, only: Option<&GroupKey>) {
    let _telling = poison::lock(&TELLING, "conversation");
    let mut events = Vec::new();
    {
        let mut session = poison::lock(&SESSION, "session");
        let partners: BTreeMap<GroupKey, String> = windows
            .iter()
            .flat_map(|&id| session.windows[id].conversations.keys())
            .filter(|group| only.is_none_or(|only| *group == only))
            .filter_map(|group| Some((group.clone(), partner_called(&session, group)?)))
            .collect();
        let Session { conversations, windows: held, .. } = &mut *session;
        let unheard = Shared::default();
        for &id in windows {
            let window = &mut held[id];
            let name = window.name.to_string();
            for key in window.conversations.keys().cloned().collect::<Vec<_>>() {
                if only.is_some_and(|only| only != &key) {
                    continue;
                }
                let shared = conversations.get(&key).unwrap_or(&unheard);
                let told = parts.message_box.then(|| message_box(window, &key, &shared.group));
                let shown = window.conversations.get_mut(&key).expect("a visible conversation");
                if parts.thread {
                    let thread =
                        conversation(shown, shared, partners.get(&key).map(String::as_str));
                    if shown.thread_sent.as_ref() != Some(&thread) {
                        shown.thread_sent = Some(thread.clone());
                        events.push(
                            Event::new(event::Payload::ConversationChanged(thread))
                                .for_window(&name),
                        );
                    }
                }
                if parts.members {
                    let members =
                        convert::conversation_members(&key, &members::rows(&shared.group));
                    if shown.members_sent.as_ref() != Some(&members) {
                        shown.members_sent = Some(members.clone());
                        events.push(
                            Event::new(event::Payload::ConversationMembersChanged(members))
                                .for_window(&name),
                        );
                    }
                }
                if let Some(told) = told.filter(|told| shown.box_sent.as_ref() != Some(told)) {
                    shown.box_sent = Some(told.clone());
                    events.push(
                        Event::new(event::Payload::MessageBoxChanged(told)).for_window(&name),
                    );
                }
            }
        }
    }
    for event in events {
        ffi::emit(&event);
    }
}

fn conversation(
    shown: &Showing,
    shared: &Shared,
    partner: Option<&str>,
) -> proto::ConversationChanged {
    let group = &shared.group;
    let view = ThreadView { utc_offsets: utc_offsets(group), ..shown.view.clone() };
    let rows = thread::rows(group, &view);
    let mut changed = convert::conversation(
        &shown.group,
        &members::header(&shown.group, group, partner),
        &rows,
        shown.posted.as_ref(),
    );
    changed.earlier = group.log.earlier();
    changed.loading = !shared.loaded && !shared.ended;
    changed.failed = shared.failed.clone().unwrap_or_default();
    changed
}

fn message_box(window: &super::Window, key: &GroupKey, group: &Group) -> proto::MessageBoxChanged {
    proto::MessageBoxChanged {
        daemon_id: key.daemon.to_string(),
        group: key.group.clone(),
        draft: window.drafts.get(key).map(|held: &Draft| {
            convert::message_box_draft(held, held.text.chars().count(), &[], group)
        }),
        sent: window.sending.get(key).map(|sending| convert::sent(&sending.sent)),
    }
}

/// This machine's offsets from UTC at each time `group` holds an entry from, which the thread's
/// dates are in: the window is on this machine, whichever machine keeps the group. Read at every
/// rebuild, and at each entry's own time, so an entry from before a change to daylight saving time
/// is dated as its own time beside it is, and a change to the zone moves the dividers with it.
fn utc_offsets(group: &Group) -> UtcOffsets {
    UtcOffsets::from_moments(group.log.entries().filter_map(|entry| {
        let at_s = libc::time_t::try_from(entry.at_ms / 1000).ok()?;
        Some((entry.at_ms, utc_offset_s(at_s)?))
    }))
}

/// This machine's offset from UTC at `at_s`, in Unix seconds.
fn utc_offset_s(at_s: libc::time_t) -> Option<i32> {
    // SAFETY: `localtime_r` writes into the `tm` it is handed and nothing else, which is why it
    // is the reentrant one.
    let local = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&raw const at_s, &raw mut local).is_null()).then_some(local)
    };
    local.and_then(|local| i32::try_from(local.tm_gmtoff).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_arrival_after_a_quiet_slice_is_told_at_once() {
        let start = Instant::now();
        let mut telling = Coalesce::default();
        assert!(!telling.ready(start), "nothing arrived");
        telling.arrived(false);
        assert!(telling.ready(start));
        telling.told(start);
        let later = start + SLICE * 2;
        telling.arrived(false);
        assert!(telling.ready(later), "a slice after the last telling");
    }

    #[test]
    fn arrivals_within_a_slice_are_told_once_it_has_passed() {
        let start = Instant::now();
        let mut telling = Coalesce::default();
        telling.arrived(true);
        telling.told(start);
        assert!(!telling.changed_group, "told, policy and all");

        let soon = start + SLICE / 5;
        telling.arrived(false);
        telling.arrived(true);
        assert!(!telling.ready(soon));
        assert_eq!(telling.wait(soon), SLICE / 5 * 4, "waits only until the slice ends");
        assert!(telling.ready(start + SLICE));
        assert!(telling.changed_group, "a change to the group within the slice is kept");
    }

    #[test]
    fn with_nothing_due_the_follow_waits_a_whole_slice() {
        let start = Instant::now();
        let mut telling = Coalesce::default();
        assert_eq!(telling.wait(start), SLICE);
        telling.arrived(false);
        telling.told(start);
        assert_eq!(telling.wait(start + SLICE / 2), SLICE);
    }
}
