//! What the API's subscribers are told of the messages, worked out under the messages lock after
//! every change to them by comparing the service with what was told last, and the pages of a
//! group's log that `msg.history` answers with.

use std::collections::{BTreeMap, BTreeSet};

use prost::Message;
use zeno_api as api;
use zeno_msg::{Delivery, Entry, GroupSummary, HUMAN, Messaging, Policy, Store, What, ZENO};

use super::hub::{Api, Cause, Feed, ForPeers};
use super::linked::FarParticipants;

/// How many of a group's waiting messages an `Unread` lists. A backlog past it is still counted,
/// and keeps every frame bounded however long the human stays away.
const WAITING_LISTED: usize = 500;

/// How many encoded bytes of entries a page of history holds, past its first: a quarter of a
/// frame, so a page of 1 MiB bodies is a handful of them and never near the limit.
const PAGE_BYTES: usize = 4 << 20;

/// What the subscribers were last told.
#[derive(Debug)]
pub(crate) struct Published {
    /// This daemon, as the home of the groups kept here.
    here: api::Home,
    groups: BTreeMap<String, Kept>,
}

#[derive(Debug)]
struct Kept {
    group: api::Group,
    /// While the human is in the group.
    unread: Option<Told>,
    /// Where each member on this machine has read.
    places: BTreeMap<String, u64>,
    plugin_holdings: Vec<api::PluginHolding>,
}

#[derive(Debug)]
struct Told {
    /// What the unread state was worked out from: the same again cannot have changed it.
    from: (u64, Option<u64>, Policy, Vec<api::Participant>),
    unread: api::Unread,
}

impl Published {
    pub(crate) fn new(api: &Api) -> Published {
        let machine = api.machine();
        let home = api::Home { daemon: api.source().daemon, machine: machine.name };
        Published { here: home, groups: BTreeMap::new() }
    }

    /// Publishes whatever changed in `service` since the last call: for each group, its entries
    /// since, then a change to it, then the human's unread state, which changes with both, then
    /// where each member has read, last, so that a place never reaches an entry not yet
    /// published.
    pub(crate) fn publish<S: Store>(
        &mut self,
        service: &Messaging<S>,
        api: &Api,
        cause: Option<&Cause>,
    ) {
        let telling = Telling { api, cause, peers: ForPeers::Projected(without_human_place) };
        let whereabouts = Whereabouts::new(service, api);
        let summaries = service.groups();
        let held: BTreeSet<&str> = summaries.iter().map(|summary| summary.name.as_str()).collect();
        let replicas: BTreeSet<String> = summaries
            .iter()
            .filter(|summary| summary.home.is_some())
            .map(|summary| summary.name.clone())
            .collect();
        // A followed copy of a group made a replica here goes before the replica is told of, and
        // comes back after a replica that went is told gone.
        api.linked.replicas_gained(api, &replicas);
        let gone: Vec<String> =
            self.groups.keys().filter(|name| !held.contains(name.as_str())).cloned().collect();
        for name in gone {
            if let Some(kept) = self.groups.remove(&name) {
                if !kept.plugin_holdings.is_empty() {
                    plugin_holdings_changed(&telling, &name, &[]);
                }
                deleted(&telling.about(&kept.group), kept);
            }
        }
        for summary in summaries {
            let api = &telling.about_summary(&summary);
            let place = service.human_place(&summary.name);
            let mut group = self.group_of(&summary, place);
            group.participants = whereabouts.each(&group.members);
            let places = service.places(&summary.name);
            let previous = self.groups.remove(&summary.name);
            let plugin_holdings = if previous.as_ref().is_some_and(|kept| {
                !replaced(&kept.group, &group)
                    && kept.group.latest == group.latest
                    && kept.group.members == group.members
                    && kept.places == places
            }) {
                previous.as_ref().expect("checked above").plugin_holdings.clone()
            } else {
                let holdings: Vec<_> = service
                    .plugin_holdings(&summary.name)
                    .into_iter()
                    .map(|(plugin, held)| api::PluginHolding {
                        plugin,
                        member: held.name,
                        pane: held.pane,
                        first: held.first,
                        first_at_ms: held.first_at_ms,
                        author: held.authors.into_iter().next().unwrap_or_default(),
                    })
                    .collect();
                let before =
                    previous.as_ref().map_or(&[][..], |kept| kept.plugin_holdings.as_slice());
                if before != holdings {
                    // The peer observes the unread post before it hears the post's log entry.
                    plugin_holdings_changed(&telling, &summary.name, &holdings);
                }
                holdings
            };
            let kept = match previous {
                Some(kept) if replaced(&kept.group, &group) => {
                    deleted(api, kept);
                    made(api, &whereabouts, group)
                }
                Some(mut kept) => {
                    if group.latest > kept.group.latest {
                        logged(api, &whereabouts, &summary.name, kept.group.latest);
                    }
                    if !same_but_where_read(&kept.group, &group) {
                        let changed = group.clone();
                        api.publish(api::Topic::Messages, || {
                            api::event::Event::GroupChanged(api::GroupChanged {
                                group: Some(changed),
                            })
                        });
                    }
                    kept.group = group;
                    kept
                }
                None => made(api, &whereabouts, group),
            };
            let unread = unread(api, &whereabouts, &summary, place, &kept.group, kept.unread);
            if places != kept.places {
                api.publish(api::Topic::Places, || {
                    api::event::Event::Places(api::Places {
                        group: summary.name.clone(),
                        places: places.clone(),
                    })
                });
            }
            self.groups.insert(summary.name, Kept { unread, places, plugin_holdings, ..kept });
        }
        api.linked.replicas_lost(api, replicas);
    }

    /// Every group, as last published.
    pub(crate) fn groups(&self) -> Vec<api::Group> {
        self.groups.values().map(|kept| kept.group.clone()).collect()
    }

    pub(crate) fn plugin_holdings(&self) -> Vec<api::PluginHoldings> {
        self.groups
            .iter()
            .filter(|(_, kept)| !kept.plugin_holdings.is_empty())
            .map(|(group, kept)| api::PluginHoldings {
                group: group.clone(),
                holdings: kept.plugin_holdings.clone(),
            })
            .collect()
    }

    /// The groups kept here, as another machine's daemon is shown them: without the copies of
    /// other machines' groups held here, and without where the human here has read.
    pub(crate) fn own_groups(&self) -> Vec<api::Group> {
        let own = self.groups.values().filter(|kept| !is_replica(&kept.group));
        own.map(|kept| api::Group { human_place: None, ..kept.group.clone() }).collect()
    }

    /// Where each member has read, for every group with a member on this machine, as last
    /// published. A group with none is left out, as an event with no places takes it away.
    pub(crate) fn places(&self) -> Vec<api::Places> {
        let places = |(name, kept): (&String, &Kept)| api::Places {
            group: name.clone(),
            places: kept.places.clone(),
        };
        self.groups.iter().filter(|(_, kept)| !kept.places.is_empty()).map(places).collect()
    }

    /// Each group with messages waiting for the human, as last published.
    pub(crate) fn waiting(&self) -> Vec<api::Unread> {
        let told = self.groups.values().filter_map(|kept| kept.unread.as_ref());
        told.filter(|told| told.unread.count > 0).map(|told| told.unread.clone()).collect()
    }

    /// The page of a group's log `asked` for, or why there is none, holding at most `most`
    /// entries. A connection from another machine's daemon, `own_only`, is given none of a copy
    /// of a third machine's group.
    pub(crate) fn history<S: Store>(
        &self,
        service: &Messaging<S>,
        api: &Api,
        asked: &api::History,
        most: usize,
        own_only: bool,
    ) -> Result<api::Page, String> {
        let group = asked.group.clone();
        let kept = self.groups.get(&group).filter(|kept| !own_only || !is_replica(&kept.group));
        let (Some(entries), Some(kept)) = (service.entries(&group), kept) else {
            if service.deleted(&group) {
                return Ok(api::Page { group, deleted: true, ..api::Page::default() });
            }
            return Err(format!(
                "this daemon holds no group {group}; the messages topic's snapshot names every \
                 group it holds"
            ));
        };
        let through = if asked.through == 0 { u64::MAX } else { asked.through };
        let range: Vec<&Entry> = entries
            .iter()
            .filter(|entry| entry.seq > asked.after && entry.seq <= through)
            .collect();
        let answers = answers(entries);
        let whereabouts = Whereabouts::new(service, api);
        let mut page = Vec::new();
        let mut bytes = 0;
        for entry in range.iter().rev().take(most) {
            let answered_by = answers.get(&entry.seq).copied();
            let entry = placed_entry(entry, answered_by, &whereabouts);
            // A field's tag and length come to a few bytes past the entry's own.
            bytes += entry.encoded_len() + 8;
            if !page.is_empty() && bytes > PAGE_BYTES {
                break;
            }
            page.push(entry);
        }
        let more = page.len() < range.len();
        page.reverse();
        Ok(api::Page {
            group,
            entries: page,
            more,
            held_after: kept.group.held_after,
            deleted: false,
        })
    }

    pub(crate) fn group_of(&self, summary: &GroupSummary, place: Option<u64>) -> api::Group {
        let home = match &summary.home {
            Some(machine) => api::Home { daemon: String::new(), machine: machine.clone() },
            None => self.here.clone(),
        };
        api::Group {
            group: summary.name.clone(),
            home: Some(home),
            members: summary.members.clone(),
            policy: Some(policy_of(&summary.policy)),
            paused: summary.policy.paused,
            latest: summary.latest,
            human_place: place,
            held_after: summary.held_after,
            participants: Vec::new(),
        }
    }
}

/// Where the participants a group names run, as this daemon knows it now: its own participants'
/// panes, and what each linked machine last said of its panes and its groups' participants.
struct Whereabouts<'a, S: Store> {
    service: &'a Messaging<S>,
    here: String,
    far: BTreeMap<String, FarParticipants>,
}

impl<'a, S: Store> Whereabouts<'a, S> {
    fn new(service: &'a Messaging<S>, api: &Api) -> Whereabouts<'a, S> {
        Whereabouts { service, here: api.source().daemon, far: api.linked.whereabouts() }
    }

    fn place(&self, entry: &mut api::Entry) {
        if let Some(api::entry::What::Post(post)) = &mut entry.what {
            post.author_participant = Some(self.participant(&post.author));
            post.to_participants = self.each(&post.to);
        }
    }

    fn each(&self, names: &[String]) -> Vec<api::Participant> {
        names.iter().map(|name| self.participant(name)).collect()
    }

    fn participant(&self, name: &str) -> api::Participant {
        let (daemon, pane) = match zeno_msg::split_machine(name) {
            Some((base, machine)) => match self.far.get(machine) {
                Some(far) => (far.daemon.clone(), far_pane(far, base)),
                None => (String::new(), None),
            },
            None if name == HUMAN || name == ZENO => (self.here.clone(), None),
            None => {
                let held = self.service.participant(name);
                (self.here.clone(), held.and_then(|held| held.pane.clone()))
            }
        };
        api::Participant { name: name.to_string(), pane, daemon }
    }
}

/// The pane `name`, a participant on the linked machine `far` in that machine's own names, is.
fn far_pane(far: &FarParticipants, name: &str) -> Option<String> {
    if name == HUMAN {
        return None;
    }
    let pane = far.participant_panes.get(name).cloned();
    pane.or_else(|| far.panes.contains(name).then(|| name.to_string()))
}

/// The subscribers being told, the API request that caused what they are told, if one did, and
/// what a connection from another machine's daemon is told of it.
struct Telling<'a> {
    api: &'a Api,
    cause: Option<&'a Cause>,
    peers: ForPeers,
}

fn plugin_holdings_changed(api: &Telling<'_>, group: &str, holdings: &[api::PluginHolding]) {
    api.api.publish_for(api::Topic::Messages, api.cause, ForPeers::Only, || {
        api::event::Event::PluginHoldings(api::PluginHoldings {
            group: group.to_string(),
            holdings: holdings.to_vec(),
        })
    });
}

pub(crate) fn plugin_holding(group: &str, row: &api::PluginHolding) -> zeno_lua::host::Holding {
    zeno_lua::host::Holding {
        member: row.member.clone(),
        pane: Some(row.pane.clone()),
        group: group.to_string(),
        first: row.first,
        first_at_ms: row.first_at_ms,
        authors: vec![row.author.clone()],
        can_ring: false,
        ..zeno_lua::host::Holding::default()
    }
}

impl<'a> Telling<'a> {
    fn publish(&self, feed: impl Into<Feed>, event: impl FnOnce() -> api::event::Event) {
        self.api.publish_for(feed, self.cause, self.peers, event);
    }

    /// Telling of `group`: another machine's daemon hears nothing of a copy of a third's.
    fn about(&self, group: &api::Group) -> Telling<'a> {
        self.with_peers(is_replica(group))
    }

    fn about_summary(&self, summary: &GroupSummary) -> Telling<'a> {
        self.with_peers(summary.home.is_some())
    }

    fn with_peers(&self, replica: bool) -> Telling<'a> {
        let peers = if replica { ForPeers::Withheld } else { self.peers };
        Telling { api: self.api, cause: self.cause, peers }
    }
}

/// An event about a group kept here, as another machine's daemon is sent it.
fn without_human_place(event: api::event::Event) -> api::event::Event {
    match event {
        api::event::Event::GroupMade(api::GroupMade { group }) => {
            let group = group.map(|group| api::Group { human_place: None, ..group });
            api::event::Event::GroupMade(api::GroupMade { group })
        }
        api::event::Event::GroupChanged(api::GroupChanged { group }) => {
            let group = group.map(|group| api::Group { human_place: None, ..group });
            api::event::Event::GroupChanged(api::GroupChanged { group })
        }
        event => event,
    }
}

/// Whether this daemon holds `group` as a replica of one kept on another machine.
fn is_replica(group: &api::Group) -> bool {
    group.home.as_ref().is_some_and(|home| home.daemon.is_empty())
}

/// Whether `now` is another group under the name `before` had: one deleted and made again, or a
/// replica its home started over.
pub(super) fn replaced(before: &api::Group, now: &api::Group) -> bool {
    now.held_after != before.held_after || now.latest < before.latest
}

/// Whether two states of a group differ only in what Logged and Unread events move.
fn same_but_where_read(before: &api::Group, now: &api::Group) -> bool {
    before.group == now.group
        && before.home == now.home
        && before.members == now.members
        && before.participants == now.participants
        && before.policy == now.policy
        && before.paused == now.paused
        && before.held_after == now.held_after
}

/// Tells the subscribers of a group that appeared, then of each of its entries, so that a post
/// that made its group arrives with its body like any other.
fn made<S: Store>(api: &Telling<'_>, whereabouts: &Whereabouts<'_, S>, group: api::Group) -> Kept {
    let before_its_entries =
        api::Group { latest: group.held_after, human_place: None, ..group.clone() };
    api.publish(api::Topic::Messages, || {
        api::event::Event::GroupMade(api::GroupMade { group: Some(before_its_entries) })
    });
    logged(api, whereabouts, &group.group, group.held_after);
    Kept { group, unread: None, places: BTreeMap::new(), plugin_holdings: Vec::new() }
}

/// Tells the subscribers `kept` is gone, and that nothing waits for the human there and nobody
/// has read anything there.
fn deleted(api: &Telling<'_>, kept: Kept) {
    let name = kept.group.group;
    let group = name.clone();
    api.publish(api::Topic::Messages, || {
        api::event::Event::GroupDeleted(api::GroupDeleted { group })
    });
    if kept.unread.is_some() {
        let unread = api::Unread { group: name.clone(), ..api::Unread::default() };
        api.publish(Feed::Unread, || api::event::Event::Unread(unread));
    }
    if !kept.places.is_empty() {
        let places = api::Places { group: name, places: BTreeMap::new() };
        api.publish(api::Topic::Places, || api::event::Event::Places(places));
    }
}

/// Publishes each entry of `group` after `after`.
fn logged<S: Store>(api: &Telling<'_>, whereabouts: &Whereabouts<'_, S>, group: &str, after: u64) {
    let entries = whereabouts.service.entries(group).unwrap_or_default();
    let new = entries.partition_point(|entry| entry.seq <= after);
    for entry in &entries[new..] {
        api.publish(api::Topic::Messages, || {
            api::event::Event::Logged(api::Logged {
                group: group.to_string(),
                entry: Some(placed_entry(entry, None, whereabouts)),
            })
        });
    }
}

/// The human's unread state in a group, published when it changed since `told`.
fn unread<S: Store>(
    api: &Telling<'_>,
    whereabouts: &Whereabouts<'_, S>,
    summary: &GroupSummary,
    place: Option<u64>,
    group: &api::Group,
    told: Option<Told>,
) -> Option<Told> {
    if place.is_none() && told.is_none() {
        return None;
    }
    let from = (summary.latest, place, summary.policy.clone(), group.participants.clone());
    if let Some(told) = told.as_ref().filter(|told| told.from == from) {
        return Some(Told { from, unread: told.unread.clone() });
    }
    let unread = unread_of(whereabouts, &summary.name, place);
    if told.is_none_or(|told| told.unread != unread) {
        let event = unread.clone();
        api.publish(Feed::Unread, || api::event::Event::Unread(event));
    }
    place.map(|_| Told { from, unread })
}

fn unread_of<S: Store>(
    whereabouts: &Whereabouts<'_, S>,
    group: &str,
    place: Option<u64>,
) -> api::Unread {
    let waiting = whereabouts.service.human_waiting(group);
    let listed = &waiting[waiting.len().saturating_sub(WAITING_LISTED)..];
    api::Unread {
        group: group.to_string(),
        place,
        count: waiting.len() as u64,
        waiting: listed
            .iter()
            .map(|post| api::WaitingPost {
                number: post.seq,
                at_ms: post.at_ms,
                author: post.author.clone(),
                author_participant: Some(whereabouts.participant(&post.author)),
                addressed: post.addressed,
                delivery: post.delivery.delivery.map(|mode| delivery_of(mode).into()),
                r#override: post.delivery.override_delivery,
            })
            .collect(),
    }
}

/// The post answering each question in `entries`, by the question's number. A question takes
/// one answer, so the first is the one.
fn answers(entries: &[Entry]) -> BTreeMap<u64, u64> {
    let mut answers = BTreeMap::new();
    for entry in entries {
        if let What::Message { answering: Some(answering), .. } = &entry.what {
            answers.entry(answering.question).or_insert(entry.seq);
        }
    }
    answers
}

fn delivery_of(mode: Delivery) -> api::Delivery {
    match mode {
        Delivery::Now => api::Delivery::Now,
        Delivery::WhenIdle => api::Delivery::WhenIdle,
    }
}

/// `entry`, with where its author and addressees run.
fn placed_entry<S: Store>(
    entry: &Entry,
    answered_by: Option<u64>,
    whereabouts: &Whereabouts<'_, S>,
) -> api::Entry {
    let mut placed = entry_of(entry, answered_by, str::to_string);
    whereabouts.place(&mut placed);
    placed
}

/// Gives a post in `entry` where its author and addressees run, for a reader outside the API's
/// own publishing, such as the plugins.
pub(crate) fn place_entry<S: Store>(entry: &mut api::Entry, service: &Messaging<S>, api: &Api) {
    Whereabouts::new(service, api).place(entry);
}

/// Where each of `names` runs, as [`place_entry`] places a post's names.
pub(crate) fn participants_of<S: Store>(
    names: &[String],
    service: &Messaging<S>,
    api: &Api,
) -> Vec<api::Participant> {
    Whereabouts::new(service, api).each(names)
}

pub(crate) fn entry_of(
    entry: &Entry,
    answered_by: Option<u64>,
    body_text: impl FnOnce(&str) -> String,
) -> api::Entry {
    use api::entry::What as Is;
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
            author_kind,
            ..
        } => Is::Post(api::Post {
            author: author.clone(),
            to: to.clone(),
            body: body_text(body),
            delivery: delivery.delivery.map(|mode| delivery_of(mode).into()),
            r#override: delivery.override_delivery,
            no_reply: *no_reply,
            options: answers.clone(),
            answering: answering.as_ref().map(|answering| api::Answering {
                question: answering.question,
                answer: answering.answer.clone(),
            }),
            answered_by,
            via: via.clone(),
            recommended: recommended.clone().unwrap_or_default(),
            via_plugin: via_plugin.clone(),
            via_pane: via_pane.as_deref().map(str::to_string),
            author_kind: author_kind.map(|kind| match kind {
                zeno_msg::AuthorKind::Canvas => api::AuthorKind::Canvas.into(),
            }),
            author_participant: None,
            to_participants: Vec::new(),
        }),
        What::Created { by, .. } => Is::Made(api::Made { by: by.clone() }),
        What::Joined { who } => Is::Joined(api::Joined { who: who.clone() }),
        What::Left { who } => Is::Left(api::Left { who: who.clone() }),
        What::Changed { by, change, policy } => Is::Changed(api::Changed {
            by: by.clone(),
            change: match change {
                zeno_msg::Change::SetPolicy => api::Change::PolicySet,
                zeno_msg::Change::Paused => api::Change::Paused,
                zeno_msg::Change::Resumed => api::Change::Resumed,
            }
            .into(),
            policy: policy.as_deref().map(policy_of),
        }),
    };
    api::Entry { number: entry.seq, at_ms: entry.at_ms, what: Some(what) }
}

pub(crate) fn policy_of(policy: &Policy) -> api::Policy {
    let names = |sets: &BTreeMap<String, Vec<String>>| {
        sets.iter()
            .map(|(author, names)| (author.clone(), api::Names { names: names.clone() }))
            .collect()
    };
    api::Policy {
        ring: names(&policy.ring),
        allow: names(&policy.allow),
        membership: policy.membership.clone(),
        may_override: policy.may_override.as_ref().map(|names| api::Names { names: names.clone() }),
        delivery: delivery_of(policy.delivery).into(),
    }
}
