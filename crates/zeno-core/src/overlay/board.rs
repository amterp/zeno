//! What every daemon a window follows publishes, merged, and which window shows each card.
//!
//! Each daemon sends its overlays as a stream: a snapshot, then ordered upserts and
//! withdrawals numbered within the stream's epoch. The board keeps the latest of each stream and
//! nothing else. A change from an older epoch is dropped; a gap in the numbering hides that
//! daemon's overlays until a new snapshot replaces them, which is the cue to follow again.
//!
//! [`Board::project`] answers which window shows each card and what it points at. A card lands
//! in at most one window: the one its spec names, the one holding the tab it names, or the one
//! showing the pane it names.

use std::collections::{BTreeMap, HashMap};

use super::card_id::CardId;
use super::layout::{Layer, WINDOW_TARGET};
use super::spec::{Card, Emphasis, OverlaySpec, PaneRef, Placement, Target};

/// Who published an overlay, which a window shows beside the card as its provenance.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Publisher {
    Plugin {
        name: String,
        source: String,
    },
    /// A CLI or API client, by the name it gave.
    Client {
        name: String,
    },
}

impl Publisher {
    pub fn name(&self) -> &str {
        match self {
            Publisher::Plugin { name, .. } | Publisher::Client { name } => name,
        }
    }

    /// Who published an overlay through `daemon`, for the person reading it. Empty for a plugin
    /// Zeno ships, whose cards are Zeno's own.
    pub fn provenance(&self, daemon: &str) -> String {
        match self {
            Publisher::Plugin { source, .. } if source == "builtin" => String::new(),
            _ => format!("{} on {daemon}", self.name()),
        }
    }
}

/// One overlay as its daemon's stream carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct Publication {
    pub key: String,
    pub generation: u64,
    pub publisher: Publisher,
    /// The publisher's load or connection.
    pub epoch: u64,
    pub spec: OverlaySpec,
    /// Whether this app answers it. Only one app answers an interactive generation.
    pub answerable: bool,
}

/// What a change to a stream did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The board holds something different now.
    pub changed: bool,
    /// A sequence number was skipped: the daemon's overlays are hidden until a new snapshot,
    /// and its overlays should be followed again.
    pub gap: bool,
    /// The change was for an epoch the board no longer follows and was dropped.
    pub stale: bool,
    /// Cards this change took away, replaced or withdrawn.
    pub gone: Vec<CardId>,
}

#[derive(Clone, Debug, Default)]
struct Stream {
    /// The daemon's run, `Welcome.instance`.
    instance: u64,
    epoch: u64,
    sequence: u64,
    /// False after a gap, until the next snapshot.
    live: bool,
    /// By generation.
    publications: BTreeMap<u64, Publication>,
}

/// A publisher's key on one daemon, at one load or connection of that publisher, which keeps
/// its place in a stack across replacements. Two connections that give the same client name
/// are two publishers.
type Slot = (String, Publisher, u64, String);

/// The overlays of every daemon this app follows.
#[derive(Clone, Debug, Default)]
pub struct Board {
    streams: BTreeMap<String, Stream>,
    /// Each slot's arrival number, given when its key first shows up and kept while the key
    /// holds anything, so that an update in place does not jump a stack's queue.
    slots: HashMap<Slot, u64>,
    next_slot: u64,
}

impl Board {
    /// A stream's first message, and the first after a gap or a reconnection: everything the
    /// daemon publishes now. A daemon whose run changed is a new daemon as far as cards go.
    pub fn snapshot(
        &mut self,
        daemon: &str,
        instance: u64,
        epoch: u64,
        sequence: u64,
        publications: Vec<Publication>,
    ) -> Applied {
        let before = self.streams.remove(daemon);
        let mut gone: Vec<CardId> = before
            .iter()
            .flat_map(|stream| {
                let restarted = stream.instance != instance;
                let publications = &publications;
                stream.publications.keys().filter_map(move |&generation| {
                    let kept =
                        !restarted && publications.iter().any(|p| p.generation == generation);
                    (!kept).then(|| CardId {
                        daemon: daemon.to_string(),
                        instance: stream.instance,
                        generation,
                    })
                })
            })
            .collect();
        gone.sort_by_key(|card| card.generation);
        let mut stream = Stream { instance, epoch, sequence, live: true, ..Stream::default() };
        for publication in publications {
            self.slot(daemon, &publication);
            stream.publications.insert(publication.generation, publication);
        }
        self.streams.insert(daemon.to_string(), stream);
        self.forget_empty_slots();
        Applied { changed: true, gone, ..Applied::default() }
    }

    /// An overlay published or replaced. It takes the place of whatever the stream held for
    /// the same publisher and key.
    pub fn upsert(
        &mut self,
        daemon: &str,
        epoch: u64,
        sequence: u64,
        publication: Publication,
    ) -> Applied {
        let mut applied = self.advance(daemon, epoch, sequence);
        if applied.gap || applied.stale {
            return applied;
        }
        let stream = self.streams.get_mut(daemon).expect("advance found the stream");
        let instance = stream.instance;
        let replaced: Vec<u64> = stream
            .publications
            .values()
            .filter(|held| {
                held.publisher == publication.publisher
                    && held.epoch == publication.epoch
                    && held.key == publication.key
            })
            .map(|held| held.generation)
            .filter(|&generation| generation != publication.generation)
            .collect();
        for generation in replaced {
            stream.publications.remove(&generation);
            applied.gone.push(CardId { daemon: daemon.to_string(), instance, generation });
        }
        self.slot(daemon, &publication);
        let stream = self.streams.get_mut(daemon).expect("advance found the stream");
        stream.publications.insert(publication.generation, publication);
        applied.changed = true;
        applied
    }

    pub fn withdraw(
        &mut self,
        daemon: &str,
        epoch: u64,
        sequence: u64,
        generation: u64,
    ) -> Applied {
        let mut applied = self.advance(daemon, epoch, sequence);
        if applied.gap || applied.stale {
            return applied;
        }
        let stream = self.streams.get_mut(daemon).expect("advance found the stream");
        if stream.publications.remove(&generation).is_some() {
            applied.changed = true;
            applied.gone.push(CardId {
                daemon: daemon.to_string(),
                instance: stream.instance,
                generation,
            });
        }
        self.forget_empty_slots();
        applied
    }

    /// A message of the stream that changes no overlay, such as a submission's receipt, which
    /// still takes its number.
    pub fn pass(&mut self, daemon: &str, epoch: u64, sequence: u64) -> Applied {
        self.advance(daemon, epoch, sequence)
    }

    /// The daemon went away, or the app stopped following it: none of its cards stays.
    pub fn detach(&mut self, daemon: &str) -> Vec<CardId> {
        let Some(stream) = self.streams.remove(daemon) else { return Vec::new() };
        self.forget_empty_slots();
        stream
            .publications
            .into_keys()
            .map(|generation| CardId {
                daemon: daemon.to_string(),
                instance: stream.instance,
                generation,
            })
            .collect()
    }

    /// The run the board holds a daemon's cards under.
    /// Has every held overlay that names something on daemon `from` name it on `to` instead, and
    /// says whether any did: a daemon learned to be called `to` here after an overlay named it.
    pub fn rename_daemon(&mut self, from: &str, to: &str) -> bool {
        let mut renamed = false;
        for stream in self.streams.values_mut() {
            for publication in stream.publications.values_mut() {
                if let Some(daemon) = publication.spec.anchor.target.daemon_mut()
                    && daemon == from
                {
                    *daemon = to.to_string();
                    renamed = true;
                }
            }
        }
        renamed
    }

    pub fn instance(&self, daemon: &str) -> Option<u64> {
        self.streams.get(daemon).map(|stream| stream.instance)
    }

    pub fn epoch(&self, daemon: &str) -> Option<u64> {
        self.streams.get(daemon).map(|stream| stream.epoch)
    }

    pub fn publication(&self, card: &CardId) -> Option<&Publication> {
        let stream = self.streams.get(&card.daemon)?;
        (stream.instance == card.instance).then(|| stream.publications.get(&card.generation))?
    }

    /// The live publications on `daemon` that an upsert of `incoming` would replace.
    pub fn replaced_by(&self, daemon: &str, incoming: &Publication) -> Vec<(CardId, OverlaySpec)> {
        let Some(stream) = self.streams.get(daemon) else { return Vec::new() };
        stream
            .publications
            .values()
            .filter(|held| {
                held.publisher == incoming.publisher
                    && held.epoch == incoming.epoch
                    && held.key == incoming.key
                    && held.generation != incoming.generation
            })
            .map(|held| {
                (
                    CardId {
                        daemon: daemon.to_string(),
                        instance: stream.instance,
                        generation: held.generation,
                    },
                    held.spec.clone(),
                )
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.streams.values().all(|stream| !stream.live || stream.publications.is_empty())
    }

    fn advance(&mut self, daemon: &str, epoch: u64, sequence: u64) -> Applied {
        let Some(stream) = self.streams.get_mut(daemon) else {
            return Applied { stale: true, ..Applied::default() };
        };
        if epoch != stream.epoch || !stream.live {
            return Applied { stale: true, ..Applied::default() };
        }
        if sequence != stream.sequence + 1 {
            stream.live = false;
            let gone = stream
                .publications
                .keys()
                .map(|&generation| CardId {
                    daemon: daemon.to_string(),
                    instance: stream.instance,
                    generation,
                })
                .collect();
            return Applied { changed: true, gap: true, gone, stale: false };
        }
        stream.sequence = sequence;
        Applied::default()
    }

    fn slot(&mut self, daemon: &str, publication: &Publication) {
        let slot = slot_of(daemon, publication);
        if !self.slots.contains_key(&slot) {
            self.next_slot += 1;
            self.slots.insert(slot, self.next_slot);
        }
    }

    fn forget_empty_slots(&mut self) {
        let streams = &self.streams;
        self.slots.retain(|(daemon, publisher, epoch, key), _| {
            streams.get(daemon).is_some_and(|stream| {
                stream.publications.values().any(|held| {
                    &held.publisher == publisher && held.epoch == *epoch && &held.key == key
                })
            })
        });
    }

    /// Which window shows each live card, and the cards no window shows now and why.
    pub fn project(&self, workspace: &dyn Whereabouts) -> Projection {
        let mut projection = Projection::default();
        for (daemon, stream) in &self.streams {
            if !stream.live {
                continue;
            }
            for publication in stream.publications.values() {
                let card = CardId {
                    daemon: daemon.clone(),
                    instance: stream.instance,
                    generation: publication.generation,
                };
                let sequence =
                    self.slots.get(&slot_of(daemon, publication)).copied().unwrap_or_default();
                match locate(&publication.spec, workspace) {
                    Ok(window) => {
                        let view = card_view(card, daemon, publication, sequence);
                        projection.windows.entry(window).or_default().push(view);
                    }
                    Err(absence) => projection.away.push((card, absence)),
                }
            }
        }
        for cards in projection.windows.values_mut() {
            cards.sort_by(|a, b| {
                b.sequence.cmp(&a.sequence).then(a.id.generation.cmp(&b.id.generation))
            });
        }
        projection
    }
}

fn slot_of(daemon: &str, publication: &Publication) -> Slot {
    (daemon.to_string(), publication.publisher.clone(), publication.epoch, publication.key.clone())
}

/// What the board needs to know about the app's windows.
pub trait Whereabouts {
    fn has_window(&self, window: &str) -> bool;
    fn window_of_tab(&self, tab: &str) -> Option<String>;
    fn active_tab(&self, window: &str) -> Option<String>;
    /// The window and tab showing a pane, if any window of this app does.
    fn place_of(&self, pane: &PaneRef) -> Option<(String, String)>;
}

/// Why no window shows a card now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Absence {
    /// Restricted to a tab that is not its window's active tab.
    TabInactive,
    /// No window of this app holds what it names.
    NoWindow,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Projection {
    /// Each window's cards, newest slot first.
    pub windows: BTreeMap<String, Vec<CardView>>,
    pub away: Vec<(CardId, Absence)>,
}

/// Something a card points at or sits inside, named the same way in every message about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetRef {
    pub id: String,
    pub target: Target,
}

impl TargetRef {
    pub fn of(target: &Target) -> TargetRef {
        let role = target.role().name();
        let id = match target {
            Target::PaneHeader(pane)
            | Target::PaneBody(pane)
            | Target::SidebarRow(pane)
            | Target::Pane(pane) => {
                format!("{role}:{}/{}", pane.daemon, pane.pane)
            }
            Target::Tab { tab } => format!("{role}:{tab}"),
            Target::TerminalMatch { handle } => {
                format!("{role}:{}", handle.as_deref().unwrap_or_default())
            }
            Target::Message(message) => {
                format!("{role}:{}/{}#{}", message.daemon, message.group, message.number)
            }
            Target::Window => WINDOW_TARGET.to_string(),
            Target::WindowChrome { .. } | Target::OmniBar { .. } => role.to_string(),
        };
        TargetRef { id, target: target.clone() }
    }
}

/// One card as a window draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct CardView {
    pub id: CardId,
    pub key: String,
    pub target: TargetRef,
    pub placement: Placement,
    pub emphasis: Emphasis,
    pub provenance: String,
    pub publisher: Publisher,
    pub card: Option<Card>,
    pub answerable: bool,
    pub layer: Layer,
    /// The slot's arrival number: newer slots show first, and an update keeps its number.
    pub sequence: u64,
    pub spec: OverlaySpec,
}

fn card_view(card: CardId, daemon: &str, publication: &Publication, sequence: u64) -> CardView {
    let spec = &publication.spec;
    CardView {
        key: publication.key.clone(),
        target: TargetRef::of(&spec.anchor.target),
        placement: spec.anchor.placement,
        emphasis: spec.emphasis,
        provenance: publication.publisher.provenance(daemon),
        publisher: publication.publisher.clone(),
        card: spec.card.clone(),
        answerable: publication.answerable,
        layer: layer_of(spec, false),
        sequence,
        spec: spec.clone(),
        id: card,
    }
}

/// The layer a plugin's card reserves room in. A link card is hover help until it is pinned;
/// a card beside an element is a guide, and one inside a container is a passive HUD. Only the
/// host's own cards are critical, and the shell's layout says which card holds an editor.
pub fn layer_of(spec: &OverlaySpec, pinned: bool) -> Layer {
    match (&spec.anchor.target, spec.anchor.placement) {
        (Target::TerminalMatch { .. }, _) if pinned => Layer::PinnedLink,
        (Target::TerminalMatch { .. }, _) => Layer::Hover,
        (_, Placement::Beside { .. }) => Layer::Guide,
        (_, Placement::Inside { .. }) => Layer::Hud,
    }
}

/// The window a spec lands in, or why it lands in none.
fn locate(spec: &OverlaySpec, workspace: &dyn Whereabouts) -> Result<String, Absence> {
    let window = if let Some(window) = &spec.window {
        workspace.has_window(window).then(|| window.clone()).ok_or(Absence::NoWindow)?
    } else if let Some(tab) = &spec.tab {
        workspace.window_of_tab(tab).ok_or(Absence::NoWindow)?
    } else {
        match &spec.anchor.target {
            Target::Tab { tab } => workspace.window_of_tab(tab).ok_or(Absence::NoWindow)?,
            target => {
                let pane = target.subject().ok_or(Absence::NoWindow)?;
                workspace.place_of(pane).map(|(window, _)| window).ok_or(Absence::NoWindow)?
            }
        }
    };
    if let Some(tab) = &spec.tab
        && workspace.active_tab(&window).as_ref() != Some(tab)
    {
        return Err(Absence::TabInactive);
    }
    Ok(window)
}

#[cfg(test)]
mod tests;
