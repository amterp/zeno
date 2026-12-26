//! A group's conversation, as the app keeps it (mip/0009-group-conversation.md, sections 1-4 and
//! 7; Fencil: core-builds-conversation-models-and-markdown): one followed log per visible group and
//! a view and message box for each conversation pane.
//!
//! The rules - what folds, where the unread line goes, whom a draft addresses - are the core's
//! (`zeno_core::conversation`). This asks the daemons, keeps what they answered, and tells the
//! shell.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zeno_core::attention::{ConversationTarget, GroupKey};
use zeno_core::composition::saved::{self, SavedDraft};
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::conversation::{self, Named};
use zeno_core::conversation::{
    Delivery, Draft, Edit, Group, Member, ThreadView, Unread, UtcOffsets, What, draft, members,
    thread,
};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::intent::{BackendIntent, Refusal};
use zeno_core::mirror::backend::PaneId;
use zeno_core::posting::{self, Sent};
use zeno_core::roster::Roster;
use zeno_daemon_client::control::Control;
use zeno_daemon_client::convert::messaging;
use zeno_daemon_proto::msg_answer;
use zeno_daemon_proto::msg_request::{self, Request as Asked};

use super::posting::Answers;
use super::{Mirror, SESSION, Session, Window, WindowId, answer_as_human, answered_as_human};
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
/// the drafts share one file.
const DRAFT_QUIET: Duration = Duration::from_secs(1);

/// One window's view of the conversation it shows.
#[derive(Debug, Clone)]
pub(crate) struct Showing {
    group: GroupKey,
    pane: PaneKey,
    view: ThreadView,
    thread_sent: Option<proto::ConversationChanged>,
    /// The last entry the log held when the thread was last sent.
    sent_head: u64,
    members_sent: Option<proto::ConversationMembersChanged>,
    box_sent: Option<proto::MessageBoxChanged>,
    /// The window's last post here that was kept, and whom it woke, said under it.
    posted: Option<(u64, String)>,
}

/// Where a post from a message box stands, with what settling an unknown one from the log needs.
#[derive(Debug, Clone)]
struct Sending {
    sent: Sent,
    /// The draft as it was sent, which a kept post clears only while the box still holds it.
    draft: Draft,
    /// The last entry the conversation held when it was sent.
    after: u64,
}

#[derive(Debug, Default)]
pub(super) struct Boxes {
    panes: BTreeMap<PaneId, MessageBox>,
    file: Option<(PathBuf, String)>,
}

/// How much of a thread its pane has had on screen.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sight {
    /// The newest message whose start has been on screen.
    pub through: u64,
    /// While the thread's end is on screen, the last entry it was drawn with.
    end: Option<u64>,
}

#[derive(Debug)]
struct MessageBox {
    pane: PaneKey,
    group: GroupKey,
    draft: Option<Draft>,
    /// Which change to the draft this is, for the shell to tell an event's draft from a newer one.
    revision: u64,
    sending: Option<Sending>,
    /// When a window last began to show it, against the other boxes. The file keeps its rows in
    /// this order.
    shown: u64,
    sight: Sight,
    /// Its pane cannot come back, so the box is kept in memory only, for the group's next pane.
    pane_gone: bool,
}

impl MessageBox {
    fn new(pane: PaneKey, group: GroupKey, draft: Option<Draft>) -> Self {
        let mut made = Self {
            pane,
            group,
            draft: None,
            revision: 0,
            sending: None,
            shown: 0,
            sight: Sight::default(),
            pane_gone: false,
        };
        if let Some(draft) = draft {
            made.write(draft);
        }
        made
    }

    /// Puts `draft` in the box. Revisions rise across every box, so that a pane whose box was
    /// dropped and made again never repeats one its view has seen.
    fn write(&mut self, draft: Draft) {
        static REVISIONS: AtomicU64 = AtomicU64::new(1);
        if self.draft.as_ref() != Some(&draft) {
            self.draft = Some(draft);
            self.revision = REVISIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Puts the opening draft in place of the one a kept post was sent from, unless the human has
    /// written something else in the box since: that is theirs, and was never sent.
    fn clear_if_unchanged(&mut self, sent: &Draft, opening: Draft) {
        let unchanged = self.draft.as_ref().is_none_or(|held| {
            held.text == sent.text
                && held.to == sent.to
                && held.against_delivery == sent.against_delivery
                && held.picked == sent.picked
        });
        if unchanged {
            self.write(opening);
        }
    }

    /// What of it is worth writing down: words, or an answer picked.
    fn unsent(&self) -> Option<&Draft> {
        self.draft.as_ref().filter(|draft| holds_something(draft))
    }
}

fn holds_something(draft: &Draft) -> bool {
    !draft.text.is_empty() || draft.picked.is_some()
}

impl Boxes {
    pub(super) fn restore(holders: &str, arrangement: &str) -> Self {
        let Some(base) = [holders, arrangement].into_iter().find(|path| !path.is_empty()) else {
            return Self::default();
        };
        let mut filename = std::ffi::OsString::from(base);
        filename.push(".drafts.toml");
        let path = PathBuf::from(filename);
        match std::fs::read_to_string(&path) {
            Ok(text) => match saved::drafts_from_toml(&text) {
                Ok(drafts) => Self {
                    panes: (1..).zip(drafts).map(restored_draft).collect(),
                    file: Some((path, text)),
                },
                Err(error) => Self::unreadable(&path, &error),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Self { file: Some((path, String::new())), ..Self::default() }
            }
            Err(error) => Self::unreadable(&path, &error.to_string()),
        }
    }

    fn unreadable(path: &Path, error: &str) -> Self {
        log::warn(
            "conversation.drafts_unreadable",
            fields! {
                "path" => path.display().to_string(), "why" => error,
                "impact" => "this session keeps its conversation drafts in memory",
            },
        );
        Self::default()
    }

    /// Every box `group` has: its open pane's, and those of closed panes, which may hold a copy of
    /// the same draft.
    fn of_group(&mut self, group: &GroupKey) -> impl Iterator<Item = (&PaneId, &mut MessageBox)> {
        self.panes.iter_mut().filter(move |(_, box_)| &box_.group == group)
    }

    /// The box of the pane that last showed `group`.
    fn last_shown(&self, group: &GroupKey) -> Option<&MessageBox> {
        self.panes.values().filter(|box_| &box_.group == group).max_by_key(|box_| box_.shown)
    }

    /// Lets go of the boxes whose pane `may_return` says is gone for good, saying whether any
    /// went. The one that last showed its group stays in memory, off the file.
    fn forget_gone(&mut self, may_return: impl Fn(&PaneKey) -> bool) -> bool {
        let last: BTreeSet<PaneId> = self
            .panes
            .values()
            .filter_map(|box_| self.last_shown(&box_.group))
            .map(|box_| box_.pane.pane.clone())
            .collect();
        let mut forgot = false;
        self.panes.retain(|pane, box_| {
            let gone = !may_return(&box_.pane);
            forgot |= gone && !box_.pane_gone;
            box_.pane_gone = gone;
            !gone || last.contains(pane)
        });
        forgot
    }

    pub(super) fn save(&mut self) -> bool {
        let Some((path, written)) = &mut self.file else { return false };
        let mut boxes: Vec<_> = self.panes.values().collect();
        boxes.sort_by_key(|box_| box_.shown);
        let writable = |box_: &MessageBox| box_.unsent().filter(|_| !box_.pane_gone).cloned();
        let drafts: Vec<_> = boxes
            .iter()
            .enumerate()
            .filter_map(|(at, box_)| {
                // The group's latest box is written even with no words that may be, being empty or
                // its pane gone, when an older one has some. Those would otherwise read back as the
                // latest, and may have been sent since from a pane nothing remembers.
                let same_group = |other: &&&MessageBox| other.group == box_.group;
                let is_last = !boxes[at + 1..].iter().any(|later| same_group(&later));
                let outdates_a_draft = || {
                    let mut older = boxes[..at].iter().filter(same_group);
                    is_last && older.any(|box_| writable(box_).is_some())
                };
                let draft = writable(box_).or_else(|| outdates_a_draft().then(Draft::default))?;
                Some(SavedDraft {
                    pane: box_.pane.clone(),
                    daemon: box_.group.daemon.clone(),
                    group: box_.group.group.clone(),
                    text: draft.text,
                    to: draft.to,
                    against_delivery: draft.against_delivery,
                    picked: draft.picked,
                })
            })
            .collect();
        if drafts.is_empty() && written.is_empty() {
            return true;
        }
        let text = saved::drafts_to_toml(&drafts);
        if &text == written {
            return true;
        }
        if let Err(error) = write_drafts(path, &text) {
            log::warn(
                "conversation.drafts_unsaved",
                fields! {
                    "path" => path.display().to_string(), "why" => error.to_string(),
                    "impact" => "the latest conversation drafts are still in memory",
                },
            );
            return false;
        }
        *written = text;
        true
    }
}

fn write_drafts(path: &Path, text: &str) -> io::Result<()> {
    let parent =
        path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let staged = path.with_extension("writing");
    let mut file =
        File::options().write(true).create(true).truncate(true).mode(0o600).open(&staged)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(staged, path)?;
    File::open(parent)?.sync_all()
}

/// The box a row of the file was written from, `shown` being the row's place in it.
fn restored_draft((shown, kept): (u64, SavedDraft)) -> (PaneId, MessageBox) {
    let key = GroupKey { daemon: kept.daemon, group: kept.group };
    let draft = Draft {
        text: kept.text,
        to: kept.to,
        against_delivery: kept.against_delivery,
        addressed: conversation::Addressed::Chosen,
        picked: kept.picked,
    };
    let id = kept.pane.pane.clone();
    // A row with nothing in it opens as the conversation does, addressed to whoever wrote last.
    let mut restored = MessageBox::new(kept.pane, key, holds_something(&draft).then_some(draft));
    restored.shown = shown;
    (id, restored)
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
    /// How much of `group`'s conversation the human has had on screen, while they are in it: it
    /// has the keyboard in the window in front, while that window is focused (MIP-9, section 2; Fencil:
    /// conversation-reading-and-composer-addressing), once its log has arrived. A second
    /// window showing it while another is in front reads nothing until it comes to the front, and
    /// a conversation still fetching, or failing to fetch, shows the human no message to read.
    pub(super) fn looking_at_conversation(&self, group: &GroupKey) -> Option<Sight> {
        let front = &self.windows[self.front];
        let shown = front.conversations.get(group)?;
        let looking = front.is_open()
            && self.attention.focused()
            && self.keyboard_key(self.front).as_ref() == Some(&shown.pane)
            && self.conversations.get(group).is_some_and(|shared| shared.loaded && !shared.ended);
        let box_ = self.boxes.panes.get(&shown.pane.pane)?;
        looking.then_some(box_.sight)
    }

    /// How far the human, who is in `group`'s conversation, has it on screen now that `first` is
    /// the first message waiting there. At its end the thread scrolls to the start of the first
    /// message to arrive, so `first` counts when it is that one. A message behind another may be
    /// below the visible part, and counts once the shell says it was on screen.
    pub(super) fn seen_as_it_arrives(&mut self, group: &GroupKey, first: u64) -> u64 {
        let front = &self.windows[self.front];
        let Some(shown) = front.conversations.get(group) else { return 0 };
        let Some(box_) = self.boxes.panes.get_mut(&shown.pane.pane) else { return 0 };
        let Some(shared) = self.conversations.get(group) else { return 0 };
        let log = &shared.group.log;
        let next = box_.sight.end.is_some_and(|end| {
            first > box_.sight.through
                && log.head() + 1 >= first
                && !log.logged().any(|message| message.seq > end && message.seq < first)
        });
        if next {
            box_.sight = Sight { through: first, end: None };
        }
        box_.sight.through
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
        for &id in windows {
            let Some(shown) = self.windows[id].conversations.get(group) else { continue };
            let Some(box_) = self.boxes.panes.get_mut(&shown.pane.pane) else { continue };
            if box_.draft.as_ref().is_none_or(Draft::untouched) {
                box_.write(draft::opening(&shared.group));
            }
        }
    }
}

pub(crate) static OPENING: Mutex<()> = Mutex::new(());

pub(crate) fn open_pane(target: &ConversationTarget) -> Option<(PaneKey, String)> {
    let session = poison::lock(&SESSION, "session");
    session.backends.iter().find_map(|(daemon, backend)| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        let pane = mirror.panes().find(|pane| pane.kind.conversation() == Some(target))?;
        Some((PaneKey::new(daemon, &pane.id), pane.callsign.clone().unwrap_or_default()))
    })
}

pub(crate) fn show(
    window: WindowId,
    daemon: &str,
    group: &str,
    placement: &str,
    pane_id: &str,
    new_pane_daemon_id: &str,
    since: Option<u64>,
) -> Response {
    if group.is_empty() {
        return Response::failure(
            "no group was named, so no conversation was shown: `zeno msg open --group G`",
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
    let target = {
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
            Named::Unknown(known) => return unknown_group(group, &daemon, &known, "shown"),
            Named::Several(several) => {
                return Response::failure(format!(
                    "{group} is the name of a group on more than one machine ({}), so no \
                     conversation was shown; name the one you mean",
                    several.join(", ")
                ));
            }
        };
        let Some(target) = mirror.human_notice(&group).and_then(|notice| notice.target.clone())
        else {
            return Response::failure(format!(
                "{daemon} cannot identify the daemon that keeps {group}'s conversation. \
                 Wait for the link to catch up, or update the linked daemon if its protocol \
                 is older than 1.20."
            ));
        };
        target
    };
    let _opening = poison::lock(&OPENING, "conversation-open");
    if let Some((pane, callsign)) = open_pane(&target) {
        if let Err(refusal) = super::focus_unless_moved(window, &pane.daemon, &pane.pane, since) {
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
    let response = crate::handler::open_conversation_pane(
        window,
        target,
        placement,
        pane_id,
        new_pane_daemon_id,
        super::Keyboard::asked(true, since),
    );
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

fn unknown_group(group: &str, daemon: &DaemonId, known: &[String], verb: &str) -> Response {
    let known = if known.is_empty() {
        "you are in no group there".to_string()
    } else {
        format!("the groups you are in there are {}", known.join(", "))
    };
    Response::failure(format!(
        "you are in no group called {group} on {daemon}, so no conversation was {verb}; {known}"
    ))
}

pub(crate) fn close(window: WindowId, daemon: &str, pane: &str, group: &str) -> Response {
    let target = if group.is_empty() {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let view = session.view_with(window, &mirrors);
        let found = if pane.is_empty() {
            view.keyboard.clone()
        } else {
            mirrors
                .iter()
                .filter(|(daemon_id, _)| daemon.is_empty() || daemon_id.as_str() == daemon)
                .find_map(|(&daemon_id, mirror)| {
                    let record = mirror.panes().find(|record| {
                        record.id.as_str() == pane || record.callsign.as_deref() == Some(pane)
                    })?;
                    Some(PaneKey::new(daemon_id, &record.id))
                })
        };
        found.filter(|key| {
            mirrors
                .get(&key.daemon)
                .and_then(|mirror| mirror.pane(&key.pane))
                .is_some_and(|record| record.kind.conversation().is_some())
        })
    } else {
        let daemon = match daemon {
            "" => match super::first_local_daemon(window) {
                Some(daemon) => daemon,
                None => {
                    return Response::failure(
                        "this window is attached to no daemon on this machine, so no conversation \
                         was closed",
                    );
                }
            },
            named => DaemonId::new(named),
        };
        let resolved = {
            let session = poison::lock(&SESSION, "session");
            let Some(backend) = session.backends.get(&daemon) else {
                return Response::failure(format!(
                    "this window is attached to no daemon called {daemon}, so {group}'s \
                     conversation was not closed"
                ));
            };
            let mirror = poison::lock(&backend.mirror, "mirror");
            let known = mirror.human_notices().map(|(group, _)| group.as_str());
            let group = match conversation::named(group, known) {
                Named::Group(group) => group,
                Named::Unknown(known) => return unknown_group(group, &daemon, &known, "closed"),
                Named::Several(several) => {
                    return Response::failure(format!(
                        "{group} is the name of a group on more than one machine ({}), so no \
                         conversation was closed; name the one you mean",
                        several.join(", ")
                    ));
                }
            };
            mirror.human_notice(&group).and_then(|notice| notice.target.clone())
        };
        resolved.and_then(|conversation| open_pane(&conversation)).map(|(key, _)| key)
    };
    let Some(target) = target else {
        if !group.is_empty() {
            return Response::failure(format!("no conversation pane is open for {group}"));
        }
        if !pane.is_empty() {
            return Response::failure(format!("{pane} is not an open conversation pane"));
        }
        return Response::noted("no conversation pane to close");
    };
    let intent = BackendIntent::ClosePane {
        pane: target.pane,
        by: None,
        after_turn: false,
        accepted_helpers: Vec::new(),
    };
    crate::handler::relayed(
        super::submit(window, &target.daemon, &intent, super::Keyboard::Follows)
            .map(|_| Response::ok()),
    )
}

pub(super) struct VisibilityChanges {
    windows: Vec<WindowId>,
    starts: Vec<Following>,
}

impl VisibilityChanges {
    pub(super) fn publish(self) {
        announce(&self.windows);
        for following in &self.starts {
            follow(following);
        }
    }
}

pub(super) struct Placement {
    group: GroupKey,
    pane: PaneKey,
}

pub(super) fn route(
    mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    target: &ConversationTarget,
) -> Option<GroupKey> {
    mirrors.iter().find_map(|(&daemon, mirror)| {
        let (group, _) =
            mirror.human_notices().find(|(_, notice)| notice.target.as_ref() == Some(target))?;
        Some(GroupKey { daemon: daemon.clone(), group: group.clone() })
    })
}

pub(super) fn route_for_pane(
    mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    target: &ConversationTarget,
    pane: &PaneKey,
    showing: &BTreeMap<GroupKey, Showing>,
) -> Option<GroupKey> {
    route(mirrors, target).or_else(|| {
        // The existing follow can still tell an open pane that its group is gone.
        let shown = showing.values().find(|shown| &shown.pane == pane)?;
        let mirror = mirrors.get(&shown.group.daemon)?;
        mirror.human_notice(&shown.group.group).is_none().then(|| shown.group.clone())
    })
}

pub(super) fn placed_in(
    roster: &Roster,
    mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    showing: &BTreeMap<GroupKey, Showing>,
) -> Vec<Placement> {
    roster
        .panes()
        .filter(|pane| pane.on_screen)
        .filter_map(|pane| {
            let group = route_for_pane(mirrors, pane.kind.conversation()?, &pane.key, showing)?;
            Some(Placement { group, pane: pane.key.clone() })
        })
        .collect()
}

/// Lets go of the message boxes whose pane is gone for good, saying whether it let go of any. A
/// draft is what a person typed and chose not to send yet, so the file keeps it only while the pane
/// can still show it: open, or closed and still reopenable.
pub(super) fn forget_gone_boxes(session: &mut Session) -> bool {
    let mirrors: BTreeMap<&DaemonId, MutexGuard<'_, Mirror>> = session
        .backends
        .iter()
        .map(|(id, backend)| (id, poison::lock(&backend.mirror, "mirror")))
        .collect();
    session
        .boxes
        .forget_gone(|pane| box_may_return(mirrors.get(&pane.daemon).map(|mirror| &**mirror), pane))
}

/// Whether the pane a message box belongs to may still be shown, by what its daemon's mirror says.
/// Only a mirror that holds all of its daemon's panes can say a pane is gone: one not yet
/// attached, gone stale or still restoring says nothing, and a draft restored at launch waits for
/// it. Whether a closed pane can come back is the daemon's word, never this machine's clock.
fn box_may_return(mirror: Option<&Mirror>, pane: &PaneKey) -> bool {
    let Some(mirror) = mirror else { return true };
    if !mirror.is_complete() {
        return true;
    }
    mirror.holds_pane(&pane.pane) || mirror.may_reopen_closed(&pane.pane)
}

/// Gives `pane` its message box as a window begins to show it. A pane with none yet starts from the
/// draft its group was last left with, and from where a post of it stands unless it was kept.
fn open_box(session: &mut Session, group: &GroupKey, pane: &PaneKey) {
    let boxes = &mut session.boxes;
    let shown = 1 + boxes.panes.values().map(|box_| box_.shown).max().unwrap_or(0);
    if !boxes.panes.contains_key(&pane.pane) {
        let mut made = MessageBox::new(pane.clone(), group.clone(), None);
        if let Some(left) = boxes.last_shown(group) {
            if let Some(draft) = left.draft.clone().filter(|draft| !draft.untouched()) {
                made.write(draft);
            }
            made.sending =
                left.sending.clone().filter(|sending| !matches!(sending.sent, Sent::Posted { .. }));
        }
        boxes.panes.insert(pane.pane.clone(), made);
    }
    let box_ = boxes.panes.get_mut(&pane.pane).expect("made above when there was none");
    box_.pane.clone_from(pane);
    box_.group.clone_from(group);
    box_.shown = shown;
    // Messages may have arrived below the end it was left on.
    box_.sight.end = None;
}

/// Derive conversations from the panes the window draws, including restored panes.
pub(super) fn sync(
    session: &mut Session,
    placed: Vec<(WindowId, Vec<Placement>)>,
) -> VisibilityChanges {
    static GENERATIONS: AtomicU64 = AtomicU64::new(0);
    let mut windows = Vec::new();
    let mut all_groups = BTreeSet::new();
    let mut open = BTreeSet::new();
    for (id, placed) in placed {
        let mut next: BTreeMap<_, _> =
            placed.into_iter().map(|placement| (placement.group, placement.pane)).collect();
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
            open_box(session, &group, &pane);
            let unread_from = session
                .attention
                .human_notice(&group)
                .filter(|notice| notice.count > 0 && notice.first > 0)
                .map(|notice| notice.first);
            session.windows[id].conversations.insert(
                group.clone(),
                Showing {
                    group,
                    pane,
                    view: ThreadView { unread_from, ..ThreadView::default() },
                    posted: None,
                    thread_sent: None,
                    sent_head: 0,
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
    if forget_gone_boxes(session) {
        save_soon();
    }
    let mut starts = Vec::new();
    for group in all_groups {
        if session.conversations.contains_key(&group) {
            session.refresh_openings(&group, &windows);
            continue;
        }
        let generation = GENERATIONS.fetch_add(1, Ordering::Relaxed);
        session.conversations.insert(group.clone(), Shared { generation, ..Shared::default() });
        starts.push(Following { group, generation });
    }
    VisibilityChanges { windows, starts }
}

fn follow(following: &Following) {
    let spawned = std::thread::Builder::new().name("zeno-conversation".into()).spawn({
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
                exact_group: true,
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
    Control::open(Path::new(&socket), "zeno-conversation", |_, _| {})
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
            "check" => "whether `zeno msg log --group` answers for that group on that daemon",
        },
    );
    if let Some(shared) = following.shared(&mut poison::lock(&SESSION, "session")) {
        shared.failed =
            Some(format!("The group's messages could not be fetched: {why}. Zeno keeps asking."));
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

/// The newest page of the group's log, and those before it as far back as the first message
/// waiting for the human: the thread opens there, and reading a later one reads it too. A daemon
/// before 1.8 does not page, and answers the whole log: what a window showing a group kept there
/// gets (MIP-9, section 7).
fn first_page(following: &Following) -> Result<(), Refusal> {
    let group = &following.group;
    let answer = page(group, None)?;
    let mut called = answer.called.clone();
    let mut held = messaging::log_page(&answer, &group.group);
    let first_waiting = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(&group.daemon).and_then(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            mirror.human_notice(&group.group).filter(|notice| notice.count > 0).map(|it| it.first)
        })
    };
    while held.earlier {
        let earliest = held.entries.iter().map(|entry| entry.seq).min();
        if earliest.is_none() || first_waiting.is_none_or(|first| earliest <= Some(first)) {
            break;
        }
        let answer = page(group, earliest)?;
        let before = messaging::log_page(&answer, &group.group);
        called.extend(answer.called);
        held.earlier = before.earlier && !before.entries.is_empty();
        held.entries.extend(before.entries);
    }
    let count = held.entries.len();
    let settled = {
        let mut session = poison::lock(&SESSION, "session");
        let Some(shared) = following.shared(&mut session) else { return Ok(()) };
        shared.group.called.extend(called);
        shared.group.log.behind = held.behind;
        shared.group.log.seen(held.last);
        shared.group.log.page(held.entries, held.earlier);
        shared.loaded = true;
        shared.failed = None;
        // A window's unknown post outlives the conversation being left, and the follow that
        // would have settled it ended with it: the page shows whether it was kept.
        settle(&mut session, group)
    };
    if settled {
        save_soon();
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

/// Asks for the newest entries of the group's log, or the newest before entry `before`.
fn page(group: &GroupKey, before: Option<u64>) -> Result<zeno_daemon_proto::MsgAnswer, Refusal> {
    let log = msg_request::Log {
        group: group.group.clone(),
        newest: Some(PAGE),
        before,
        exact_group: true,
        ..Default::default()
    };
    answer_as_human(&group.daemon, Asked::Log(log))
}

/// Entries that followed the last one held, kept for the shell to be told of (`tell`), or the
/// machine the group's replica is behind changing, which the follow says with no entries. Says
/// whether anything is to be told, and if so whether an entry changed the group.
fn arrived(following: &Following, answer: &zeno_daemon_proto::MsgAnswer) -> Option<bool> {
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
    if settled {
        save_soon();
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

/// Settles an unknown post once the log shows it was kept.
fn settle(session: &mut Session, group: &GroupKey) -> bool {
    let Some(shared) = session.conversations.get(group) else { return false };
    let mut kept = Vec::new();
    for (pane, box_) in session.boxes.of_group(group) {
        let Some(sending) = box_.sending.as_mut() else { continue };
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
        let said = posting::KEPT_UNANSWERED;
        sending.sent = Sent::Posted { seq, said: said.to_string(), heard: true };
        sending.after = seq;
        kept.push(sending.draft.clone());
        note_posted(&mut session.windows, group, pane, seq, said);
    }
    for (_, box_) in session.boxes.of_group(group) {
        for sent in &kept {
            box_.clear_if_unchanged(sent, draft::opening(&shared.group));
        }
    }
    !kept.is_empty()
}

fn note_posted(
    windows: &mut super::Windows,
    group: &GroupKey,
    pane: &PaneId,
    seq: u64,
    said: &str,
) {
    for window in windows.values_mut() {
        if let Some(shown) =
            window.conversations.get_mut(group).filter(|shown| &shown.pane.pane == pane)
        {
            shown.posted = Some((seq, said.to_string()));
        }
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
    let Some(held) = groups.groups.into_iter().find(|held| held.group == group.group) else {
        return;
    };
    let Some(policy) = held.policy else { return };
    let policy = messaging::policy(policy, held.paused);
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
    Some(held.callsign.clone().unwrap_or_else(|| zeno_core::roster::pane_label(held)))
}

pub(super) fn messaging_changed() {
    let mut session = poison::lock(&SESSION, "session");
    for shared in session.conversations.values_mut() {
        shared.members_moved = true;
    }
}

/// Takes how much of `group`'s conversation `window` has had on screen, and reads that much of the
/// group for the human while they are in it: `through` is the newest message whose start was, and
/// `at_end` whether the thread's end is now.
pub(crate) fn seen(
    window: WindowId,
    daemon: &str,
    group: &str,
    through: u64,
    at_end: bool,
) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let waits = {
        let mut session = poison::lock(&SESSION, "session");
        let Session { boxes, windows, attention, .. } = &mut *session;
        let Some(shown) = windows[window].conversations.get(&key) else {
            return Response::noted("that conversation pane is no longer in this view");
        };
        let box_ = boxes.panes.get_mut(&shown.pane.pane).expect("a visible conversation has a box");
        // The shell may be speaking of a thread sent before the last one, or one still loading,
        // which is empty and shows its end too.
        let drew_the_last = shown.thread_sent.as_ref().is_some_and(|sent| {
            !sent.loading && last_message(sent).is_none_or(|last| through >= last)
        });
        box_.sight = Sight {
            through: through.max(box_.sight.through),
            end: (at_end && drew_the_last).then_some(shown.sent_head),
        };
        attention.human_notice(&key).is_some() && session.looking_at_conversation(&key).is_some()
    };
    if waits {
        super::human_noticed(&key.daemon, &key.group);
    }
    Response::ok()
}

fn last_message(thread: &proto::ConversationChanged) -> Option<u64> {
    thread.rows.iter().rev().find_map(|row| match &row.kind {
        Some(proto::conversation_row::Kind::Message(message)) => Some(message.seq),
        _ => None,
    })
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
    let answer = match page(&key, before) {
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
    if poison::lock(&SESSION, "session").conversations.get(&key).is_some_and(|shared| shared.ended)
    {
        return Response::failure(format!("{group} was deleted or you left it"));
    }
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
/// (`shown_box`): the shell already holds what it sent. The event can land after later keystrokes,
/// and its draft's revision is how the shell knows not to put that draft back.
pub(crate) fn save_draft(window: WindowId, daemon: &str, group: &str, edit: Edit) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let (answer, told) = {
        let mut session = poison::lock(&SESSION, "session");
        let Session { boxes, conversations, windows, .. } = &mut *session;
        let Some(shown) = windows[window].conversations.get(&key) else {
            return Response::failure("that conversation pane is no longer in this view");
        };
        let box_ = boxes.panes.get_mut(&shown.pane.pane).expect("a visible conversation has a box");
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        let before = box_.draft.clone().unwrap_or_else(|| draft::opening(group));
        let edited = draft::edited(&before, edit, group);
        let held = &mut windows[window];
        let cleared = edited_past_outcome(box_, &before, &edited.draft);
        box_.write(edited.draft.clone());
        let answer = convert::message_box_draft(
            &edited.draft,
            box_.revision,
            edited.cursor,
            &edited.completions,
            group,
        );
        let told = shown_box(held, box_, &key, group, cleared, &answer);
        (answer, told)
    };
    tell_box(told);
    save_soon();
    Response { payload: Some(response::Payload::Draft(answer)) }
}

/// Takes the outcome under the box away once the human writes the next draft: a kept post's
/// "Sent" and a refused one's "Not sent" are about words the box no longer holds. An unknown one
/// stays until the log settles it or the human sends again, since it warns that sending again
/// could post the message twice. Says whether it took one away.
fn edited_past_outcome(box_: &mut MessageBox, before: &Draft, after: &Draft) -> bool {
    let changed = before.text != after.text
        || before.to != after.to
        || before.against_delivery != after.against_delivery
        || before.picked != after.picked;
    let past = matches!(
        box_.sending,
        Some(Sending { sent: Sent::Posted { .. } | Sent::Refused { .. }, .. })
    );
    if changed && past {
        box_.sending = None;
    }
    changed && past
}

/// Records the message box a window showing `key` now holds, which the shell already has from
/// the edit's answer. When the edit took the outcome under it away, the shell is told, with the
/// very draft the answer carries: one carrying the box as `message_box` builds it would put the
/// cursor at the end of the words while the human writes in their middle.
fn shown_box(
    window: &mut Window,
    box_: &MessageBox,
    key: &GroupKey,
    group: &Group,
    cleared: bool,
    answer: &proto::MessageBoxDraft,
) -> Option<(String, proto::MessageBoxChanged)> {
    let current = message_box(Some(box_), key, group);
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
/// the pick back, and answers with the draft (MIP-9, section 6; Fencil:
/// question-offered-answers-and-fill-reply). Nothing is sent.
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
        let Session { boxes, conversations, windows, .. } = &mut *session;
        let Some(shown) = windows[window].conversations.get(&key) else {
            return Response::failure("that conversation pane is no longer in this view");
        };
        let box_ = boxes.panes.get_mut(&shown.pane.pane).expect("a visible conversation has a box");
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        let before = box_.draft.clone().unwrap_or_else(|| draft::opening(group));
        let picked = match draft::pick(&before, question, answer, group) {
            Ok(picked) => picked,
            Err(why) => return Response::failure(why),
        };
        let cursor = picked.text.chars().count();
        let held = &mut windows[window];
        let cleared = edited_past_outcome(box_, &before, &picked);
        box_.write(picked.clone());
        let answered = convert::message_box_draft(&picked, box_.revision, cursor, &[], group);
        let told = shown_box(held, box_, &key, group, cleared, &answered);
        (answered, told)
    };
    tell_box(told);
    save_soon();
    Response { payload: Some(response::Payload::Draft(answered)) }
}

/// Posts `window`'s draft for `group` as the human (MIP-9, sections 3 and 4; Fencil:
/// conversation-reading-and-composer-addressing, human-window-send-four-outcomes).
pub(crate) fn post(window: WindowId, daemon: &str, group: &str) -> Response {
    let key = GroupKey { daemon: DaemonId::new(daemon), group: group.to_string() };
    let (pane, draft, to_zeno, after, delivery) = {
        let mut session = poison::lock(&SESSION, "session");
        let shared = session.conversations.get(&key);
        let after = shared.map_or(0, |shared| shared.group.log.head());
        let delivery = shared.map_or(Delivery::Now, |shared| shared.group.delivery());
        let Session { boxes, conversations, windows, .. } = &mut *session;
        let Some(shown) = windows[window].conversations.get(&key) else {
            return Response::failure("that conversation pane is no longer in this view");
        };
        let pane = shown.pane.pane.clone();
        let held = boxes.panes.get_mut(&pane).expect("a visible conversation has a box");
        let Some(draft) = held.draft.as_ref().filter(|draft| draft.sends()) else {
            return Response::failure(
                "the message box is empty and no answer is picked, so nothing was posted",
            );
        };
        if matches!(held.sending, Some(Sending { sent: Sent::Pending { .. }, .. })) {
            return Response::failure(
                "a post from this message box is still on its way; it was not sent again",
            );
        }
        let draft = draft.clone();
        held.sending = Some(Sending {
            sent: Sent::Pending { text: draft.text.clone() },
            draft: draft.clone(),
            after,
        });
        let asked = draft
            .picked
            .as_ref()
            .and_then(|picked| conversations.get(&key)?.group.log.message(picked.question));
        let to_zeno = asked.is_some_and(|question| posting::is_zeno(&question.author));
        (pane, draft, to_zeno, after, delivery)
    };
    announce(&[window]);
    let answers = draft.picked.as_ref().map(|answering| Answers { answering, to_zeno });
    let sent = super::posting::post_as_human(
        &key,
        &draft.to,
        &draft.text,
        &draft.body(),
        answers.as_ref(),
        draft.delivery(delivery),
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
    {
        let mut session = poison::lock(&SESSION, "session");
        let Session { boxes, conversations, windows, .. } = &mut *session;
        let unheard = Group::default();
        let group = conversations.get(&key).map_or(&unheard, |shared| &shared.group);
        for (at, box_) in boxes.of_group(&key) {
            // The conversation may have been closed and opened again in another pane, whose box
            // took this post over while it was on its way.
            let sent_it = at == &pane
                || matches!(box_.sending, Some(Sending { sent: Sent::Pending { .. }, .. }));
            if let Sent::Posted { seq, said, .. } = &sent {
                box_.clear_if_unchanged(&draft, draft::opening(group));
                if sent_it {
                    note_posted(windows, &key, at, *seq, said);
                }
            }
            if sent_it {
                box_.sending = Some(Sending { sent: sent.clone(), draft: draft.clone(), after });
            }
        }
        // The follow may have brought the post's entry while it was still pending, when there
        // was nothing to settle, and nothing would bring it again.
        settle(&mut session, &key);
    }
    save_soon();
    announce_group(&key, Parts::ALL);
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

/// Saves the drafts once typing has stopped for a moment.
fn save_soon() {
    static DUE: Mutex<Option<Instant>> = Mutex::new(None);
    let starting = poison::lock(&DUE, "drafts").replace(Instant::now() + DRAFT_QUIET).is_none();
    if !starting {
        return;
    }
    let spawned = std::thread::Builder::new().name("zeno-drafts".into()).spawn(|| {
        loop {
            let wait = {
                let mut due = poison::lock(&DUE, "drafts");
                match *due {
                    Some(at) if at > Instant::now() => at - Instant::now(),
                    _ => {
                        *due = None;
                        break;
                    }
                }
            };
            std::thread::sleep(wait);
        }
        poison::lock(&SESSION, "session").boxes.save();
    });
    if let Err(error) = spawned {
        log::warn(
            "conversation.drafts_unsaved",
            fields! {
                "error" => error.to_string(),
                "impact" => "the drafts will be written when the app quits",
                "check" => "the process's thread limit",
            },
        );
        *poison::lock(&DUE, "drafts") = None;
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
        let Session { boxes, conversations, windows: held, .. } = &mut *session;
        let unheard = Shared::default();
        for &id in windows {
            let window = &mut held[id];
            let name = window.name.to_string();
            for key in window.conversations.keys().cloned().collect::<Vec<_>>() {
                if only.is_some_and(|only| only != &key) {
                    continue;
                }
                let shared = conversations.get(&key).unwrap_or(&unheard);
                let shown = window.conversations.get_mut(&key).expect("a visible conversation");
                let told = parts
                    .message_box
                    .then(|| message_box(boxes.panes.get(&shown.pane.pane), &key, &shared.group));
                if parts.thread {
                    let thread =
                        conversation(shown, shared, partners.get(&key).map(String::as_str));
                    shown.sent_head = shared.group.log.head();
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

fn message_box(
    box_: Option<&MessageBox>,
    key: &GroupKey,
    group: &Group,
) -> proto::MessageBoxChanged {
    proto::MessageBoxChanged {
        daemon_id: key.daemon.to_string(),
        group: key.group.clone(),
        draft: box_.and_then(|box_| Some((box_.draft.as_ref()?, box_.revision))).map(
            |(held, revision)| {
                convert::message_box_draft(held, revision, held.text.chars().count(), &[], group)
            },
        ),
        sent: box_
            .and_then(|box_| box_.sending.as_ref())
            .map(|sending| convert::sent(&sending.sent)),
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

    /// A mirror that has heard its daemon say it holds `open` and can reopen `closed` until
    /// `until_ms`.
    fn mirror_holding(open: &str, closed: &str, until_ms: u64) -> Mirror {
        let said = zeno_daemon_proto::Snapshot {
            panes: vec![zeno_daemon_proto::Pane { pane: open.into(), ..Default::default() }],
            closed: vec![zeno_daemon_proto::ClosedPane {
                pane: closed.into(),
                until_ms,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut mirror = Mirror::new();
        mirror.bootstrap(zeno_daemon_client::convert::snapshot(said).0);
        mirror
    }

    fn key(pane: &str) -> PaneKey {
        PaneKey::new(&DaemonId::new("local"), &PaneId::new(pane))
    }

    /// The pane a reply was sent from can expire before the one that still holds half of it, as
    /// when they are on two machines and one of those is out of reach.
    #[test]
    fn a_sent_draft_stays_gone_after_its_pane_expires_before_an_older_one() {
        half_a_reply_stays_gone_behind(None, "sent");
    }

    /// Which of the panes between them sent the older one's words is forgotten with those panes.
    #[test]
    fn an_older_draft_stays_behind_a_later_one_whose_pane_expired() {
        let later = Draft { text: "a new thought".to_string(), ..Draft::default() };
        half_a_reply_stays_gone_behind(Some(later), "later");
    }

    fn half_a_reply_stays_gone_behind(latest: Option<Draft>, name: &str) {
        let base = std::env::temp_dir().join(format!("zeno-drafts-{name}-{}", std::process::id()));
        let base = base.to_str().unwrap();
        let group = GroupKey { daemon: DaemonId::new("local"), group: "g".to_string() };
        let half = Draft { text: "half a reply".to_string(), ..Draft::default() };
        let mut boxes = Boxes::restore(base, "");
        for (shown, pane, draft) in [(1, "older", Some(half)), (2, "latest", latest)] {
            let mut made = MessageBox::new(key(pane), group.clone(), draft);
            made.shown = shown;
            boxes.panes.insert(PaneId::new(pane), made);
        }

        // The second launch reads what the first wrote after the pane had gone.
        for _ in 0..2 {
            boxes.forget_gone(|pane| pane.pane.as_str() == "older");
            assert!(boxes.save());
            boxes = Boxes::restore(base, "");
            let latest = boxes.last_shown(&group).expect("the group has a box");
            assert_eq!(latest.draft, None, "the half reply came back");
            let older = &boxes.panes[&PaneId::new("older")];
            assert_eq!(older.unsent().map(|draft| draft.text.as_str()), Some("half a reply"));
        }
        std::fs::remove_file(format!("{base}.drafts.toml")).unwrap();
    }

    #[test]
    fn a_box_is_kept_while_its_daemon_can_bring_its_pane_back() {
        let mirror = mirror_holding("open", "closed", 2_000);
        assert!(box_may_return(Some(&mirror), &key("open")));
        assert!(box_may_return(Some(&mirror), &key("closed")), "its daemon can still reopen it");
        assert!(!box_may_return(Some(&mirror), &key("never-remembered")));
    }

    /// The daemon makes room among the closed panes it remembers by forgetting expired ones,
    /// which it does not announce, so once the window's copy has trimmed its oldest, a pane
    /// missing from it may still be one the daemon can reopen.
    #[test]
    fn a_box_is_kept_once_the_windows_list_of_closed_panes_has_been_trimmed() {
        let mut mirror = mirror_holding("open", "closed", 2_000);
        for n in 0..zeno_core::mirror::backend::CLOSED_PANES_KEPT {
            let later = zeno_daemon_proto::ClosedPane {
                pane: format!("later-{n}"),
                until_ms: 3_000,
                ..Default::default()
            };
            mirror.apply(zeno_core::mirror::BackendEvent::PaneClosed(
                PaneId::new(format!("later-{n}")),
                Some(zeno_daemon_client::convert::closed(later)),
                None,
            ));
        }
        assert!(box_may_return(Some(&mirror), &key("closed")), "trimmed, not forgotten");
        mirror.bootstrap(zeno_core::mirror::Snapshot::default());
        assert!(!box_may_return(Some(&mirror), &key("closed")), "the daemon's own list says so");
    }

    #[test]
    fn a_box_is_kept_while_its_daemon_cannot_say_what_it_holds() {
        assert!(box_may_return(None, &key("gone")), "a daemon not attached yet");
        assert!(box_may_return(Some(&Mirror::new()), &key("gone")), "no snapshot yet");
        let mut stale = mirror_holding("open", "closed", 2_000);
        stale.mark_stale("quiet");
        assert!(box_may_return(Some(&stale), &key("gone")));
    }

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
