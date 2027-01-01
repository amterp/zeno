//! Overlays in this app's windows: what every followed daemon publishes, which window shows each
//! card, where the shell should draw it, and what the person did with it.
//!
//! A daemon's overlay stream lands on the [`Board`]. After every change, and after every publish
//! of the windows, [`refresh`] projects the board onto the windows and tells each shell window
//! its cards (`OverlaysChanged`) when they differ from what it was last told. The shell measures
//! the cards and the targets they want and asks where they go (`LayoutOverlays`), which the
//! [`Placer`] answers without asking any daemon. What the person does with a card goes back to
//! the daemon that published it through [`DaemonOverlays`]: what became visible, a button, a
//! submission, a dismissal, and an effect the person produced that an observing card asked for.
//!
//! A card under a link match is the shell's own: [`link_match`] makes it from the rule and
//! withdraws it when the match ends, and no daemon hears of it.
//!
//! The run log names each card by id and generation, its role, why it is hidden and where it
//! went. Never its text, a match's text, a button's label or anything typed.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use zeno_core::composition::DaemonId;
use zeno_core::config::MessageBanners;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::mirror::backend::PaneId;
use zeno_core::overlay::{
    Absence, Board, Body, Card, CardId, CardPlacement, CardRequest, CardView, Context, Credit,
    Effect, Emphasis, Fallback, Features, Geometry, Gesture, Invocation, Layer, Layout, Limits,
    Observer, Outcome, OverlaySpec, PaneRef, Placement, Placer, Position, Presentation,
    Publication, Publisher, Rect, Reserved, Role, Scope, Side, Size, Target, TargetGeometry,
    TargetRef, Tone, Visibility, WINDOW_TARGET, Whereabouts, layer_of, validate,
};
use zeno_daemon_proto as daemon_proto;

use super::link_loads::{self, Loaded, Wanted};
use super::{SESSION, Session, WindowId};
use crate::proto::{self, Event, Response, event, response};
use crate::{convert, ffi};

/// Which window and card generation sent a report, so asynchronous refusals return to the right
/// window and only match replacements from the same daemon instance.
#[derive(Clone, Debug)]
pub(crate) struct ReportOrigin {
    pub(crate) window: String,
    pub(crate) card: CardId,
}

/// What the seam asks of the daemons that publish overlays.
pub(crate) trait DaemonOverlays: Send + Sync {
    /// Follows `daemon`'s overlays again: a new stream, starting with a snapshot.
    fn follow(&self, daemon: &DaemonId, foreground: bool);
    /// Tells `daemon` what became of one of its overlays here, or what the person did with it.
    fn report(
        &self,
        daemon: &DaemonId,
        report: daemon_proto::ReportOverlay,
        origin: Option<ReportOrigin>,
    );
}

/// Where reports and requests to follow again go. Until one is connected they are logged and
/// dropped, and a daemon hears nothing.
pub(crate) fn connect(link: Arc<dyn DaemonOverlays>) {
    poison::lock(&OVERLAYS, "overlays").link = Some(link);
}

/// The same, keeping a link already connected: a test's record of the traffic stays in place
/// of the daemons it follows.
pub(crate) fn connect_unless_connected(link: Arc<dyn DaemonOverlays>) {
    poison::lock(&OVERLAYS, "overlays").link.get_or_insert(link);
}

static OVERLAYS: LazyLock<Mutex<Overlays>> = LazyLock::new(|| Mutex::new(Overlays::default()));

#[derive(Default)]
struct Overlays {
    board: Board,
    observer: Observer,
    limits: Limits,
    /// Where the shell's message cards stand (`[message_banners]`).
    messages: MessageBanners,
    /// What each window was last told, by window name.
    windows: BTreeMap<String, Shown>,
    /// Cards under link matches, by the renderer's handle.
    links: BTreeMap<String, LinkCard>,
    next_link_sequence: u64,
    /// What each card's daemon was last told about where it shows, and on which of its streams,
    /// so it is told only changes.
    reported: HashMap<CardId, (u64, Presence)>,
    /// Cards scoped to a window that closed. Closing a window ends them, so a window opened
    /// again under the same name never shows them, or credits them, again.
    closed_with_window: HashSet<CardId>,
    /// The name this app attached each daemon under, by the identity its overlays name it by.
    identities: BTreeMap<String, DaemonId>,
    /// The window that last drew each live card, which is told when its generation ends.
    last_window: HashMap<CardId, String>,
    /// The button last pressed on each live card.
    pressed: HashMap<CardId, String>,
    /// Recent in-place replacements by old card id, so that a press arriving just after one counts
    /// on a card that asks the same thing, and a refusal is shown on the card there now.
    replaced: HashMap<String, ReplacedCard>,
    replaced_order: VecDeque<String>,
    link: Option<Arc<dyn DaemonOverlays>>,
}

const MAX_REPLACED_CARDS: usize = 256;
const MAX_REPLACEMENT_HOPS: usize = 16;

/// What the person is told of a press the card changed under.
pub(crate) const CARD_CHANGED: &str = "the card changed before your press arrived";

#[derive(Clone, Debug)]
struct ReplacedCard {
    old_card: CardId,
    next: CardId,
    spec: OverlaySpec,
    /// The button last pressed on the old card, whose repeat must not count on the new one.
    pressed: Option<String>,
}

#[derive(Default)]
struct Shown {
    revision: u64,
    sent: proto::OverlaysChanged,
    cards: Vec<Drawn>,
    placer: Placer,
    /// The last layout pass the shell started, so an answer to an older one is never sent.
    layout_epoch: u64,
}

/// One card a window was told about.
#[derive(Clone, Debug)]
struct Drawn {
    id: String,
    /// None for a card under a link match, which is the shell's own.
    card: Option<CardId>,
    key: String,
    target: TargetRef,
    request: CardRequest,
    observe: Option<(Effect, PaneRef)>,
    answerable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Presence {
    Visible { window: String },
    Suspended(daemon_proto::OverlaySuspendReason),
}

#[derive(Clone, Debug)]
struct LinkCard {
    window: String,
    pane: PaneRef,
    revision: u64,
    spec: OverlaySpec,
    card: Card,
    /// The load `card` waits for. None once it has answered, and for a card nothing loads.
    awaits: Option<Awaited>,
    pinned: bool,
    sequence: u64,
}

#[derive(Clone, Debug)]
struct Awaited {
    /// The rule's own card, which stays when the plugin brings none.
    declared: Card,
}

/// A link match's card before anything is loaded into it, and the load it wants.
struct Hovered {
    spec: OverlaySpec,
    card: Card,
    wanted: Option<Wanted>,
}

const LOADING: &str = "Loading\u{2026}";
const UNAVAILABLE: &str = "Preview unavailable";

/// Puts everything back as a fresh process has it.
pub(crate) fn forget() {
    *poison::lock(&OVERLAYS, "overlays") = Overlays::default();
    link_loads::forget();
}

/// The `[plugin_ui]` limits and where `[message_banners]` puts the message stack, applied from
/// the next layout pass.
pub(crate) fn configure(limits: Limits, messages: MessageBanners) {
    let mut overlays = poison::lock(&OVERLAYS, "overlays");
    overlays.limits = limits;
    overlays.messages = messages;
}

/// The publisher every message card stands under, so a stack gives plugins their own places
/// beside it rather than ranking each message against them.
const MESSAGES_PUBLISHER: &str = "zeno/messages";

/// The shell's message cards as placement asks for them: at the configured corner of the
/// window, nearest first.
fn message_requests(ids: &[String], messages: MessageBanners) -> Vec<CardRequest> {
    ids.iter()
        .enumerate()
        .map(|(index, id)| CardRequest {
            id: id.clone(),
            target: WINDOW_TARGET.to_string(),
            target_card: None,
            placement: Placement::Inside {
                position: messages.position,
                inset_pt: messages.inset_pt,
            },
            layer: Layer::Messages,
            // Newer sequences stand nearer the corner, so the first id gets the highest.
            sequence: u64::MAX - index as u64,
            publisher: MESSAGES_PUBLISHER.to_string(),
            emphasis: Emphasis::None,
            has_content: true,
        })
        .collect()
}

/// One message of `daemon`'s overlay stream, from its run `instance`, which lands only while
/// `followed` still says this follower's stream is the one heard: checked with the board locked,
/// so a message from a follower let go of cannot land after its daemon's cards were cleared.
pub(crate) fn received(
    daemon: &DaemonId,
    instance: u64,
    stream: daemon_proto::OverlayStream,
    followed: &dyn Fn() -> bool,
) {
    let scope = scope_of(daemon);
    let mut stream = stream;
    let mut reports = Vec::new();
    let (applied, receipt, follow_again) = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        if !followed() {
            return;
        }
        let answerable_before = newly_answerable(&overlays, daemon, instance, &stream);
        name_as_attached(&overlays.identities, &mut stream);
        let limits = overlays.limits.clone();
        let epoch = stream.stream_epoch;
        let sequence = stream.sequence;
        let mut receipt = None;
        let applied = apply_stream_change(
            &mut overlays,
            daemon,
            instance,
            &scope,
            &limits,
            epoch,
            sequence,
            stream.change,
            &mut receipt,
        );
        for card in &applied.gone {
            overlays.observer.end(card);
            overlays.reported.remove(card);
            overlays.pressed.remove(card);
        }
        if applied.gap {
            overlays.observer.forget_daemon(daemon.as_str());
        }
        if !applied.gap && !applied.stale {
            tell_again_what_shows(
                &mut overlays,
                daemon,
                instance,
                &answerable_before,
                &mut reports,
            );
        }
        let follow_again = applied.gap.then(|| overlays.link.clone()).flatten();
        // A receipt counts only once the stream took it in order: one from an older stream, or
        // one that arrives after a gap, could settle a draft against cards no longer held.
        let receipt = receipt.filter(|_| !applied.gap && !applied.stale);
        (applied, receipt, follow_again)
    };
    send(reports);
    log::info(
        "overlay.stream",
        fields! {
            "daemon" => daemon.to_string(),
            "epoch" => stream.stream_epoch,
            "sequence" => stream.sequence,
            "changed" => applied.changed,
            "gap" => applied.gap,
            "stale" => applied.stale,
            "gone" => applied.gone.len(),
        },
    );
    if let Some(link) = follow_again {
        link.follow(daemon, super::daemon_overlays::in_front());
    }
    if let Some(wire) = receipt {
        announce_receipt(daemon, instance, &wire);
    }
    if applied.changed {
        refresh();
    }
}

/// `daemon` went away or stopped being followed: none of its cards stays.
pub(crate) fn detached(daemon: &DaemonId) {
    let gone = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        let gone = overlays.board.detach(daemon.as_str());
        overlays.observer.forget_daemon(daemon.as_str());
        overlays.identities.retain(|_, attached| attached != daemon);
        for card in &gone {
            overlays.reported.remove(card);
        }
        gone
    };
    if !gone.is_empty() {
        log::info(
            "overlay.detached",
            fields! { "daemon" => daemon.to_string(), "cards" => gone.len() },
        );
        refresh();
    }
}

/// Who a daemon's overlays are checked as: the workstation's own, or another machine's.
fn scope_of(daemon: &DaemonId) -> OwnedScope {
    if poison::lock(&SESSION, "session").remote(daemon) {
        OwnedScope::Remote(daemon.to_string())
    } else {
        OwnedScope::Workstation
    }
}

/// `daemon` said its identity, which its overlays, and another daemon's that name its panes,
/// call it by. A card that named it before this was known now names it as this app does.
pub(crate) fn bound(daemon: &DaemonId, identity: String) {
    let renamed = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        overlays.identities.retain(|known, attached| attached != daemon && *known != identity);
        let renamed = overlays.board.rename_daemon(&identity, daemon.as_str());
        overlays.identities.insert(identity, daemon.clone());
        renamed
    };
    if renamed {
        refresh();
    }
}

/// Tells `daemon` again where the cards in its latest stream message show. A daemon that
/// streams to this app again forgets what was visible here, and a card this app has only now
/// come to answer was reported to the app that answered it before. The window says only what
/// changed, so this repeats what it last said.
fn tell_again_what_shows(
    overlays: &mut Overlays,
    daemon: &DaemonId,
    instance: u64,
    newly_answerable: &[(u64, bool)],
    reports: &mut Reports,
) {
    let Some(stream_epoch) = overlays.board.epoch(daemon.as_str()) else { return };
    for &(generation, newly) in newly_answerable {
        let card = CardId { daemon: daemon.to_string(), instance, generation };
        let Some((told_epoch, presence)) = overlays.reported.get(&card).cloned() else {
            continue;
        };
        if told_epoch != stream_epoch || newly {
            overlays.reported.remove(&card);
            report_presence(overlays, &card, presence, reports);
        }
    }
}

/// The publications in a stream message, by generation, each with whether this app answers it
/// now and did not before.
fn newly_answerable(
    overlays: &Overlays,
    daemon: &DaemonId,
    instance: u64,
    stream: &daemon_proto::OverlayStream,
) -> Vec<(u64, bool)> {
    use daemon_proto::overlay_stream::Change;
    let publications: &[daemon_proto::OverlayPublication] = match &stream.change {
        Some(Change::Snapshot(snapshot)) => &snapshot.publications,
        Some(Change::Upsert(wire)) => std::slice::from_ref(&**wire),
        _ => &[],
    };
    publications
        .iter()
        .map(|wire| {
            let card = CardId { daemon: daemon.to_string(), instance, generation: wire.generation };
            let was = overlays.board.publication(&card).is_some_and(|held| held.answerable);
            (wire.generation, wire.answerable && !was)
        })
        .collect()
}

/// The stream message with the daemon each anchor names put as this app attached it. A daemon
/// names a pane or a message by the identity of the daemon holding it, which a window never sees.
fn name_as_attached(
    identities: &BTreeMap<String, DaemonId>,
    stream: &mut daemon_proto::OverlayStream,
) {
    use daemon_proto::overlay_stream::Change;
    let wires: Vec<&mut daemon_proto::OverlayPublication> = match &mut stream.change {
        Some(Change::Snapshot(snapshot)) => snapshot.publications.iter_mut().collect(),
        Some(Change::Upsert(wire)) => vec![&mut **wire],
        _ => Vec::new(),
    };
    for wire in wires {
        let Some(named) = wire.spec.as_mut().and_then(|spec| spec.at.as_mut()?.daemon.as_mut())
        else {
            continue;
        };
        if let Some(attached) = identities.get(named.as_str()) {
            *named = attached.to_string();
        }
    }
}

/// The daemon attached here that said its identity is `identity`.
pub(crate) fn attached_as(identity: &str) -> Option<DaemonId> {
    poison::lock(&OVERLAYS, "overlays").identities.get(identity).cloned()
}

/// The identity of the daemon attached here as `daemon`, once it has said it.
pub(crate) fn identity(daemon: &DaemonId) -> Option<String> {
    identity_of(&poison::lock(&OVERLAYS, "overlays"), daemon.as_str())
}

fn identity_of(overlays: &Overlays, daemon: &str) -> Option<String> {
    overlays
        .identities
        .iter()
        .find(|(_, attached)| attached.as_str() == daemon)
        .map(|(identity, _)| identity.clone())
}

#[derive(Clone, Debug)]
enum OwnedScope {
    Workstation,
    Remote(String),
}

/// A publication as the board keeps it, once the spec passes the same validator its publisher's
/// did. A remote daemon naming another machine's pane is refused here whatever it sent.
fn accepted(
    daemon: &DaemonId,
    wire: daemon_proto::OverlayPublication,
    scope: &OwnedScope,
    limits: &Limits,
) -> Option<Publication> {
    let scope = match scope {
        OwnedScope::Workstation => Scope::Workstation,
        OwnedScope::Remote(daemon) => Scope::Remote { daemon },
    };
    let context = Context { scope, features: Features::all(), limits };
    let draft = daemon_proto::overlay::draft(&wire.spec.unwrap_or_default());
    let spec = match validate(&wire.key, &draft, &context) {
        Ok(spec) => spec,
        Err(rejection) => {
            log::warn(
                "overlay.refused",
                fields! {
                    "daemon" => daemon.to_string(),
                    "generation" => wire.generation,
                    "code" => rejection.code.name(),
                    "impact" => "the window does not draw it, and keeps whatever it drew under \
                                 the same key",
                },
            );
            return None;
        }
    };
    let publisher = wire.publisher.unwrap_or_default();
    let identity = match publisher.identity {
        Some(daemon_proto::overlay_publisher::Identity::Plugin(plugin)) => {
            Publisher::Plugin { name: plugin.name, source: plugin.source }
        }
        Some(daemon_proto::overlay_publisher::Identity::Client(name)) => Publisher::Client { name },
        None => Publisher::Client { name: String::new() },
    };
    Some(Publication {
        key: wire.key,
        generation: wire.generation,
        publisher: identity,
        epoch: publisher.epoch,
        spec,
        answerable: wire.answerable,
    })
}

/// Where the app's windows, tabs and panes are, read once per refresh.
#[derive(Debug, Default)]
struct Places {
    /// Open windows, by name, with their active tab.
    windows: BTreeMap<String, Option<String>>,
    tabs: BTreeMap<String, String>,
    panes: BTreeMap<(String, String), String>,
}

impl Places {
    fn read(session: &Session) -> Places {
        let mut places = Places::default();
        for (_, window) in session.windows.iter() {
            if !window.is_open() {
                continue;
            }
            let name = window.name.as_str().to_string();
            places
                .windows
                .insert(name.clone(), window.composition.showing().map(ToString::to_string));
            for tab in window.composition.held() {
                if session
                    .window_holding(tab)
                    .is_some_and(|holder| session.windows[holder].name == window.name)
                {
                    places.tabs.insert(tab.to_string(), name.clone());
                }
            }
        }
        for (daemon, backend) in &session.backends {
            let mirror = poison::lock(&backend.mirror, "mirror");
            for pane in mirror.panes() {
                places
                    .panes
                    .insert((daemon.to_string(), pane.id.to_string()), pane.tab.to_string());
            }
        }
        places
    }
}

impl Whereabouts for Places {
    fn has_window(&self, window: &str) -> bool {
        self.windows.contains_key(window)
    }

    fn window_of_tab(&self, tab: &str) -> Option<String> {
        self.tabs.get(tab).cloned()
    }

    fn active_tab(&self, window: &str) -> Option<String> {
        self.windows.get(window).cloned().flatten()
    }

    fn place_of(&self, pane: &PaneRef) -> Option<(String, String)> {
        let tab = self.panes.get(&(pane.daemon.clone(), pane.pane.clone()))?;
        Some((self.window_of_tab(tab)?, tab.clone()))
    }
}

/// Held from settling the windows until they are told, so that two threads cannot deliver a
/// window's revisions out of order. Taken before every other lock.
static TELLING: Mutex<()> = Mutex::new(());

/// Tells every window whose cards changed what it shows now. Does nothing, and reads nothing,
/// while no overlay exists.
pub(crate) fn refresh() {
    let telling = poison::lock(&TELLING, "overlays.telling");
    {
        let overlays = poison::lock(&OVERLAYS, "overlays");
        if overlays.board.is_empty()
            && overlays.links.is_empty()
            && overlays.windows.values().all(|shown| shown.cards.is_empty())
        {
            return;
        }
    }
    let places = Places::read(&poison::lock(&SESSION, "session"));
    let (events, reports) = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        settle(&mut overlays, &places)
    };
    for event in events {
        ffi::emit(&event);
    }
    drop(telling);
    send(reports);
}

type Reports =
    Vec<(Arc<dyn DaemonOverlays>, DaemonId, daemon_proto::ReportOverlay, Option<ReportOrigin>)>;

/// Projects the board onto the windows, and answers the events and reports that are owed.
fn settle(overlays: &mut Overlays, places: &Places) -> (Vec<Event>, Reports) {
    let projection = overlays.board.project(places);
    let mut reports = Vec::new();
    for (card, absence) in &projection.away {
        overlays.observer.set_visible(card, false);
        let reason = match absence {
            Absence::TabInactive => daemon_proto::OverlaySuspendReason::Hidden,
            Absence::NoWindow => continue,
        };
        report_presence(overlays, card, Presence::Suspended(reason), &mut reports);
    }
    let closed = &overlays.closed_with_window;
    let mut drawn: BTreeMap<String, Vec<Drawn>> = projection
        .windows
        .into_iter()
        .map(|(window, cards)| {
            let cards = cards.iter().filter(|view| !closed.contains(&view.id));
            (window, cards.map(drawn_from_board).collect())
        })
        .collect();
    for (handle, link) in &overlays.links {
        drawn.entry(link.window.clone()).or_default().push(drawn_from_link(handle, link));
    }
    let mut ended: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let board = &overlays.board;
    overlays.last_window.retain(|card, window| {
        let live = board.publication(card).is_some();
        if !live {
            ended.entry(window.clone()).or_default().push(card.to_string());
        }
        live
    });
    for (window, cards) in &drawn {
        for card in cards.iter().filter_map(|drawn| drawn.card.clone()) {
            overlays.last_window.insert(card, window.clone());
        }
    }
    let names: BTreeSet<String> = drawn.keys().chain(overlays.windows.keys()).cloned().collect();
    let mut events = Vec::new();
    for window in names {
        let cards = drawn.remove(&window).unwrap_or_default();
        let ended = ended.remove(&window).unwrap_or_default();
        for card in &cards {
            if let (Some(id), Some(_), false) = (&card.card, &card.observe, card.answerable) {
                // Another app answers this generation, so only that app may credit it.
                overlays.observer.end(id);
            }
            if let (Some(id), Some((effect, subject)), true) =
                (&card.card, &card.observe, card.answerable)
            {
                let tab = places.active_tab(&window);
                overlays.observer.watch(
                    id.clone(),
                    &card.key,
                    *effect,
                    subject.clone(),
                    &window,
                    tab.as_deref(),
                );
            }
        }
        let message = changed_message(overlays, &cards);
        let shown = overlays.windows.entry(window.clone()).or_default();
        shown.cards = cards;
        let mut unrevised = shown.sent.clone();
        unrevised.revision = 0;
        if unrevised == message && ended.is_empty() {
            continue;
        }
        shown.revision += 1;
        let mut message = message;
        message.revision = shown.revision;
        shown.sent = message.clone();
        message.ended = ended;
        log::info(
            "overlay.changed",
            fields! {
                "window" => window.clone(),
                "revision" => shown.revision,
                "cards" => message.cards.len(),
                "targets" => message.targets.len(),
            },
        );
        events.push(Event::new(event::Payload::OverlaysChanged(message)).for_window(window));
    }
    overlays.windows.retain(|window, shown| places.has_window(window) || !shown.cards.is_empty());
    (events, reports)
}

fn drawn_from_board(view: &CardView) -> Drawn {
    let id = view.id.to_string();
    Drawn {
        request: CardRequest {
            id: id.clone(),
            target: view.target.id.clone(),
            target_card: match &view.target.target {
                Target::Message(message) => Some(message.banner_id()),
                _ => None,
            },
            placement: view.placement,
            layer: view.layer,
            sequence: view.sequence,
            publisher: format!("{}/{}", view.id.daemon, view.publisher.name()),
            emphasis: view.emphasis,
            has_content: view.card.is_some(),
        },
        id,
        card: Some(view.id.clone()),
        key: view.key.clone(),
        target: view.target.clone(),
        observe: view.spec.observe.zip(view.spec.anchor.target.subject().cloned()),
        answerable: view.answerable,
    }
}

fn drawn_from_link(handle: &str, link: &LinkCard) -> Drawn {
    let target = TargetRef::of(&Target::TerminalMatch { handle: Some(handle.to_string()) });
    let id = link_card_id(handle);
    Drawn {
        request: CardRequest {
            id: id.clone(),
            target: target.id.clone(),
            target_card: None,
            placement: link.spec.anchor.placement,
            layer: layer_of(&link.spec, link.pinned),
            sequence: link.sequence,
            publisher: "links".to_string(),
            emphasis: Emphasis::None,
            has_content: true,
        },
        id,
        card: None,
        key: String::new(),
        target,
        observe: None,
        answerable: true,
    }
}

fn link_card_id(handle: &str) -> String {
    format!("link.{handle}")
}

/// What a window is told, revision left for the caller.
fn changed_message(overlays: &Overlays, cards: &[Drawn]) -> proto::OverlaysChanged {
    let mut targets: Vec<proto::OverlayTarget> = Vec::new();
    let mut views = Vec::with_capacity(cards.len());
    for drawn in cards {
        if !targets.iter().any(|target| target.id == drawn.target.id) {
            targets.push(target_message(&drawn.target));
        }
        let (spec, card, daemon, generation, provenance) = if let Some(id) = &drawn.card {
            let Some(publication) = overlays.board.publication(id) else { continue };
            let provenance = publication.publisher.provenance(&id.daemon);
            let spec = &publication.spec;
            (spec, spec.card.as_ref(), id.daemon.clone(), id.generation, provenance)
        } else {
            let handle = drawn.id.trim_start_matches("link.");
            let Some(link) = overlays.links.get(handle) else { continue };
            (&link.spec, Some(&link.card), link.pane.daemon.clone(), 0, "link".to_string())
        };
        views.push(proto::OverlayCardView {
            id: drawn.id.clone(),
            daemon_id: daemon,
            generation,
            target: drawn.target.id.clone(),
            placement: Some(placement_message(spec.anchor.placement)),
            emphasis: emphasis_message(spec.emphasis).into(),
            provenance,
            content: card.map(content_message),
            answerable: drawn.answerable,
            layer: layer_message(drawn.request.layer).into(),
            sequence: drawn.request.sequence,
            observing: drawn.card.as_ref().is_some_and(|id| overlays.observer.is_observing(id)),
        });
    }
    proto::OverlaysChanged { revision: 0, targets, cards: views, ended: Vec::new() }
}

fn target_message(target: &TargetRef) -> proto::OverlayTarget {
    use proto::OverlayTargetRole as R;
    let role = match target.target.role() {
        Role::PaneHeader => R::PaneHeader,
        Role::PaneBody => R::PaneBody,
        Role::SidebarRow => R::SidebarRow,
        Role::Tab => R::Tab,
        Role::WindowChrome => R::WindowChrome,
        Role::OmniBar => R::WindowOmniBar,
        Role::TerminalMatch => R::TerminalMatch,
        Role::Window => R::Window,
        Role::Pane => R::Pane,
        Role::Message => R::Message,
    };
    let pane = target.target.subject();
    let message = match &target.target {
        Target::Message(message) => Some(message),
        _ => None,
    };
    let daemon = pane.map(|pane| &pane.daemon).or(message.map(|message| &message.daemon));
    proto::OverlayTarget {
        id: target.id.clone(),
        role: role.into(),
        daemon_id: daemon.cloned().unwrap_or_default(),
        pane_id: pane.map(|pane| pane.pane.clone()).unwrap_or_default(),
        tab_id: match &target.target {
            Target::Tab { tab } => tab.clone(),
            _ => String::new(),
        },
        match_handle: match &target.target {
            Target::TerminalMatch { handle } => handle.clone().unwrap_or_default(),
            _ => String::new(),
        },
        group: message.map(|message| message.group.clone()).unwrap_or_default(),
        number: message.map(|message| message.number).unwrap_or_default(),
    }
}

fn placement_message(placement: Placement) -> proto::overlay_card_view::Placement {
    use proto::overlay_card_view::Placement as P;
    match placement {
        Placement::Beside { side, gap_pt } => {
            P::Beside(proto::OverlayBeside { side: side_message(side).into(), gap_pt })
        }
        Placement::Inside { position, inset_pt } => P::Inside(proto::OverlayInside {
            position: position_message(position).into(),
            inset_pt,
        }),
    }
}

fn side_message(side: Side) -> proto::OverlayCardSide {
    match side {
        Side::Auto => proto::OverlayCardSide::Auto,
        Side::Above => proto::OverlayCardSide::Above,
        Side::Below => proto::OverlayCardSide::Below,
        Side::Left => proto::OverlayCardSide::Left,
        Side::Right => proto::OverlayCardSide::Right,
    }
}

fn position_message(position: Position) -> proto::OverlayCardPosition {
    use proto::OverlayCardPosition as P;
    match position {
        Position::TopLeft => P::TopLeft,
        Position::TopCenter => P::TopCenter,
        Position::TopRight => P::TopRight,
        Position::CenterLeft => P::CenterLeft,
        Position::Center => P::Center,
        Position::CenterRight => P::CenterRight,
        Position::BottomLeft => P::BottomLeft,
        Position::BottomCenter => P::BottomCenter,
        Position::BottomRight => P::BottomRight,
    }
}

fn emphasis_message(emphasis: Emphasis) -> proto::OverlayCardEmphasis {
    match emphasis {
        Emphasis::None => proto::OverlayCardEmphasis::None,
        Emphasis::Ring => proto::OverlayCardEmphasis::Ring,
        Emphasis::Spotlight => proto::OverlayCardEmphasis::Spotlight,
    }
}

fn layer_message(layer: Layer) -> proto::OverlayLayer {
    use proto::OverlayLayer as L;
    match layer {
        Layer::Sheet => L::Sheet,
        Layer::Editor => L::Editor,
        Layer::Critical => L::Critical,
        Layer::PinnedLink => L::PinnedLink,
        Layer::Messages => L::Messages,
        Layer::Guide => L::Guide,
        Layer::Hover => L::Hover,
        Layer::Hud => L::Hud,
    }
}

fn layer_of_message(layer: proto::OverlayLayer) -> Layer {
    use proto::OverlayLayer as L;
    match layer {
        L::Sheet => Layer::Sheet,
        L::Editor => Layer::Editor,
        L::Critical => Layer::Critical,
        L::PinnedLink => Layer::PinnedLink,
        L::Messages | L::Unspecified => Layer::Messages,
        L::Guide => Layer::Guide,
        L::Hover => Layer::Hover,
        L::Hud => Layer::Hud,
    }
}

fn content_message(card: &Card) -> proto::OverlayCardContent {
    let body = match &card.body {
        Some(Body::Markdown(text)) => convert::markdown(&zeno_core::markdown::parse(text)),
        Some(Body::Text(text)) => vec![proto::MarkdownBlock {
            kind: Some(proto::markdown_block::Kind::Paragraph(proto::MarkdownParagraph {
                runs: vec![proto::MarkdownRun {
                    text: text.clone(),
                    ..proto::MarkdownRun::default()
                }],
            })),
        }],
        None => Vec::new(),
    };
    proto::OverlayCardContent {
        title: card.title.clone().unwrap_or_default(),
        tone: tone_message(card.tone).into(),
        shortcut: card.shortcut.as_deref().and_then(shortcut_binding),
        body,
        actions: card
            .actions
            .iter()
            .map(|button| proto::OverlayCardButton {
                id: button.id.clone(),
                label: button.label.clone(),
            })
            .collect(),
        choices: card
            .choices
            .iter()
            .map(|choice| proto::OverlayCardChoice {
                id: choice.id.clone(),
                label: choice.label.clone(),
                recommended: choice.recommended,
            })
            .collect(),
        composer: card.composer.as_ref().map(|composer| proto::OverlayCardComposer {
            placeholder: composer.placeholder.clone().unwrap_or_default(),
            submit: composer.submit.clone(),
        }),
        status: card.status.clone().unwrap_or_default(),
        submission: None,
    }
}

pub(crate) fn tone_message(tone: Tone) -> proto::OverlayCardTone {
    match tone {
        Tone::Neutral => proto::OverlayCardTone::Neutral,
        Tone::Info => proto::OverlayCardTone::Info,
        Tone::Success => proto::OverlayCardTone::Success,
        Tone::Warning => proto::OverlayCardTone::Warning,
        Tone::Error => proto::OverlayCardTone::Error,
    }
}

/// The chord bound to a `core.` action now, or nothing for an action without one.
fn shortcut_binding(action: &str) -> Option<proto::Binding> {
    let parsed = zeno_core::input::Action::parse_catalog(action)?;
    let chord = super::startup::bindings().chord(parsed)?;
    Some(crate::handler::binding_message(action, Some(chord)))
}

/// Records what a card's daemon is to be told about where it shows, if that changed.
fn report_presence(
    overlays: &mut Overlays,
    card: &CardId,
    presence: Presence,
    reports: &mut Reports,
) {
    let Some(stream_epoch) = overlays.board.epoch(&card.daemon) else { return };
    if overlays.reported.get(card).is_some_and(|told| *told == (stream_epoch, presence.clone())) {
        return;
    }
    overlays.reported.insert(card.clone(), (stream_epoch, presence.clone()));
    let report = match presence {
        Presence::Visible { window } => {
            let tab = overlays
                .board
                .publication(card)
                .and_then(|publication| publication.spec.tab.clone());
            daemon_proto::report_overlay::Report::Visible(daemon_proto::OverlayVisible {
                window,
                tab,
            })
        }
        Presence::Suspended(reason) => {
            daemon_proto::report_overlay::Report::Suspended(daemon_proto::OverlaySuspended {
                reason: reason.into(),
            })
        }
    };
    queue_report(overlays, card, stream_epoch, report, None, reports);
}

fn queue_report(
    overlays: &Overlays,
    card: &CardId,
    stream_epoch: u64,
    report: daemon_proto::report_overlay::Report,
    origin: Option<ReportOrigin>,
    reports: &mut Reports,
) {
    let wire = daemon_proto::ReportOverlay {
        stream_epoch,
        generation: card.generation,
        report: Some(report),
    };
    match &overlays.link {
        Some(link) => reports.push((Arc::clone(link), DaemonId::new(&card.daemon), wire, origin)),
        None => log::debug(
            "overlay.report.unsent",
            fields! { "daemon" => card.daemon.clone(), "generation" => card.generation },
        ),
    }
}

fn send(reports: Reports) {
    for (link, daemon, report, origin) in reports {
        log::info(
            "overlay.report",
            fields! {
                "daemon" => daemon.to_string(),
                "generation" => report.generation,
                "epoch" => report.stream_epoch,
                "report" => report_name(report.report.as_ref()),
            },
        );
        link.report(&daemon, report, origin);
    }
}

fn report_name(report: Option<&daemon_proto::report_overlay::Report>) -> &'static str {
    use daemon_proto::report_overlay::Report;
    match report {
        Some(Report::Visible(_)) => "visible",
        Some(Report::Suspended(_)) => "suspended",
        Some(Report::Button(_)) => "button",
        Some(Report::Submitted(_)) => "submitted",
        Some(Report::Dismissed(_)) => "dismissed",
        Some(Report::Applied(_)) => "applied",
        None => "none",
    }
}

/// Answers a layout pass: where each card of the revision the shell measured goes.
pub(crate) fn layout(window: WindowId, asked: &proto::LayoutOverlays) -> Response {
    let started = Instant::now();
    let name = super::window_name(window);
    let mut overlays = poison::lock(&OVERLAYS, "overlays");
    let limits = overlays.limits.clone();
    let messages = message_requests(&asked.message_cards, overlays.messages);
    // A window with message cards and no plugin card has never been told a revision; it lays
    // its messages out under revision 0 all the same.
    if messages.is_empty() && !overlays.windows.contains_key(&name) {
        return layout_response(asked.revision, asked.layout_epoch, &Layout::default());
    }
    let shown = overlays.windows.entry(name.clone()).or_default();
    if asked.layout_epoch < shown.layout_epoch || asked.revision != shown.revision {
        log::info(
            "overlay.layout.stale",
            fields! {
                "window" => name,
                "revision" => asked.revision,
                "current_revision" => shown.revision,
                "layout_epoch" => asked.layout_epoch,
            },
        );
        return layout_response(shown.revision, asked.layout_epoch, &Layout::default());
    }
    shown.layout_epoch = asked.layout_epoch;
    let geometry = geometry_of(asked);
    let requests: Vec<CardRequest> =
        shown.cards.iter().map(|drawn| drawn.request.clone()).chain(messages).collect();
    let placed = shown.placer.place(&geometry, &requests, &limits);
    let cards = shown.cards.clone();
    let revision = shown.revision;
    for (drawn, placement) in cards.iter().zip(&placed.placements) {
        if let Some(card) = &drawn.card {
            // Only the shell's own report that it drew a card makes it visible; a placement it may
            // still discard never does. One the solver folded or suspended is not visible.
            if placement.presentation != Presentation::Shown {
                overlays.observer.set_visible(card, false);
            }
        }
        log_placement(&name, drawn, placement);
    }
    log::info(
        "overlay.layout",
        fields! {
            "window" => name,
            "revision" => revision,
            "layout_epoch" => asked.layout_epoch,
            "cards" => cards.len(),
            "messages" => asked.message_cards.len(),
            "folds" => placed.folds.len(),
            "elapsed_us" => u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        },
    );
    layout_response(revision, asked.layout_epoch, &placed)
}

fn log_placement(window: &str, drawn: &Drawn, placement: &CardPlacement) {
    log::debug(
        "overlay.placed",
        fields! {
            "window" => window.to_string(),
            "card" => drawn.id.clone(),
            "role" => drawn.target.target.role().name(),
            "presentation" => match placement.presentation {
                Presentation::Shown => "shown",
                Presentation::Folded => "folded",
                Presentation::Suspended => "suspended",
            },
            "side" => placement.side.map_or("", Side::name),
            "fallback" => placement.fallback.name(),
            "because" => placement.suspended_because.map_or("", Visibility::name),
        },
    );
}

fn geometry_of(asked: &proto::LayoutOverlays) -> Geometry {
    Geometry {
        safe_rect: rect_of(asked.safe_rect.as_ref()),
        targets: asked
            .targets
            .iter()
            .map(|target| TargetGeometry {
                id: target.id.clone(),
                visibility: visibility_of(target.visibility()),
                visible_rect: target.visible_rect.as_ref().map(|rect| rect_of(Some(rect))),
                pane_body_rect: target.pane_body_rect.as_ref().map(|rect| rect_of(Some(rect))),
            })
            .collect(),
        reserved: asked
            .reserved
            .iter()
            .map(|reserved| Reserved {
                rect: rect_of(reserved.rect.as_ref()),
                layer: layer_of_message(reserved.layer()),
            })
            .collect(),
        pane_headers: asked.pane_headers.iter().map(|rect| rect_of(Some(rect))).collect(),
        measured: asked
            .measured
            .iter()
            .map(|card| {
                (card.id.clone(), Size { width_pt: card.width_pt, height_pt: card.height_pt })
            })
            .collect(),
        backing_scale: asked.backing_scale,
        focused_card: (!asked.focused_card.is_empty()).then(|| asked.focused_card.clone()),
        expanded_stacks: asked.expanded_stacks.clone(),
    }
}

fn rect_of(rect: Option<&proto::OverlayRect>) -> Rect {
    rect.map_or_else(Rect::default, |rect| {
        Rect::new(rect.x_pt, rect.y_pt, rect.width_pt, rect.height_pt)
    })
}

fn rect_message(rect: Rect) -> proto::OverlayRect {
    proto::OverlayRect {
        x_pt: rect.x_pt,
        y_pt: rect.y_pt,
        width_pt: rect.width_pt,
        height_pt: rect.height_pt,
    }
}

fn visibility_of(visibility: proto::OverlayVisibility) -> Visibility {
    use proto::OverlayVisibility as V;
    match visibility {
        V::Visible => Visibility::Visible,
        V::Clipped => Visibility::Clipped,
        V::Covered => Visibility::Covered,
        V::Folded => Visibility::Folded,
        V::Hidden => Visibility::Hidden,
        V::Gone | V::Unspecified => Visibility::Gone,
    }
}

fn visibility_message(visibility: Visibility) -> proto::OverlayVisibility {
    use proto::OverlayVisibility as V;
    match visibility {
        Visibility::Visible => V::Visible,
        Visibility::Clipped => V::Clipped,
        Visibility::Covered => V::Covered,
        Visibility::Folded => V::Folded,
        Visibility::Hidden => V::Hidden,
        Visibility::Gone => V::Gone,
    }
}

fn layout_response(revision: u64, layout_epoch: u64, layout: &Layout) -> Response {
    let placements = layout
        .placements
        .iter()
        .map(|placement| proto::OverlayPlacement {
            id: placement.id.clone(),
            presentation: match placement.presentation {
                Presentation::Shown => proto::OverlayPresentation::Shown,
                Presentation::Folded => proto::OverlayPresentation::Folded,
                Presentation::Suspended => proto::OverlayPresentation::Suspended,
            }
            .into(),
            rect: placement.rect.map(rect_message),
            arrow_tip: placement
                .arrow_tip
                .map(|tip| proto::OverlayPoint { x_pt: tip.x_pt, y_pt: tip.y_pt }),
            side: placement.side.map_or(proto::OverlayCardSide::Unspecified, side_message).into(),
            fallback: match placement.fallback {
                Fallback::None => proto::OverlayFallback::None,
                Fallback::Flipped => proto::OverlayFallback::Flipped,
                Fallback::Clamped => proto::OverlayFallback::Clamped,
                Fallback::Folded => proto::OverlayFallback::Folded,
                Fallback::Suspended => proto::OverlayFallback::Suspended,
            }
            .into(),
            ring: placement.ring.map(rect_message),
            suspended_because: placement
                .suspended_because
                .map_or(proto::OverlayVisibility::Unspecified, visibility_message)
                .into(),
        })
        .collect();
    let folds = layout
        .folds
        .iter()
        .map(|fold| proto::OverlayFold {
            container: fold.container.clone(),
            position: position_message(fold.position).into(),
            rect: Some(rect_message(fold.rect)),
            hidden: fold.hidden,
            stack: fold.stack.clone(),
        })
        .collect();
    Response {
        payload: Some(response::Payload::OverlayLayout(proto::OverlayLayout {
            revision,
            layout_epoch,
            placements,
            folds,
            spotlight: layout.spotlight.as_ref().map(|spotlight| proto::OverlaySpotlight {
                card: spotlight.card.clone(),
                cutout: Some(rect_message(spotlight.cutout)),
            }),
        })),
    }
}

/// What the person did with a card, or whether it is visible to them now.
pub(crate) fn respond(window: WindowId, asked: &proto::OverlayResponse) -> Response {
    use proto::overlay_response::Response as Asked;
    let name = super::window_name(window);
    let mut reports = Vec::new();
    let outcome = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        let (answerable, card) = match resolve_response_card(&mut overlays, &name, asked) {
            ResponseTarget::Card { answerable, card } => (answerable, card),
            ResponseTarget::Link(withdrawn) => {
                drop(overlays);
                return finish_link(withdrawn);
            }
            ResponseTarget::Repeated => {
                log::info(
                    "overlay.response.repeated",
                    fields! { "window" => name, "card" => asked.card.clone() },
                );
                return Response::ok();
            }
            ResponseTarget::Rejected(message) => return Response::failure(message),
        };
        let Some(stream_epoch) = overlays.board.epoch(&card.daemon) else {
            return Response::failure("the daemon that published that overlay is gone");
        };
        let revision = overlays.windows.get(&name).map_or(0, |shown| shown.revision);
        match &asked.response {
            // A presentation of an older revision says nothing about what is on screen now.
            Some(Asked::Presented(_)) if asked.revision != revision => {
                log::info(
                    "overlay.response.stale",
                    fields! {
                        "window" => name,
                        "card" => asked.card.clone(),
                        "revision" => asked.revision,
                        "current_revision" => revision,
                    },
                );
                return Response::ok();
            }
            Some(Asked::Presented(presented)) => {
                overlays.observer.set_visible(&card, presented.visible);
                let presence = if presented.visible {
                    Presence::Visible { window: name.clone() }
                } else {
                    Presence::Suspended(suspend_reason(presented.because()))
                };
                report_presence(&mut overlays, &card, presence, &mut reports);
                "presented"
            }
            Some(_) if !answerable => {
                return Response::failure("another window answers that overlay");
            }
            Some(answer) => {
                let Some((report, said)) = answer_report(answer) else {
                    return Response::failure("an overlay response said nothing");
                };
                if let Asked::Button(button) = answer {
                    overlays.pressed.insert(card.clone(), button.clone());
                    if let Some(replaced) = overlays.replaced.get_mut(&asked.card) {
                        replaced.pressed = Some(button.clone());
                    }
                }
                let origin = Some(ReportOrigin { window: name.clone(), card: card.clone() });
                queue_report(&overlays, &card, stream_epoch, report, origin, &mut reports);
                said
            }
            None => return Response::failure("an overlay response said nothing"),
        }
    };
    log::info(
        "overlay.response",
        fields! { "window" => name, "card" => asked.card.clone(), "generation" => asked.generation, "response" => outcome },
    );
    if let Some(Asked::Submit(submit)) = &asked.response
        && !reports.is_empty()
    {
        ffi::emit(
            &Event::new(event::Payload::OverlaySubmissionChanged(
                proto::OverlaySubmissionChanged {
                    card: asked.card.clone(),
                    generation: asked.generation,
                    submission: submit.submission.clone(),
                    state: proto::OverlaySubmissionState::Pending.into(),
                    reason: String::new(),
                },
            ))
            .for_window(super::window_name(window)),
        );
    }
    send(reports);
    Response::ok()
}

#[allow(clippy::too_many_arguments)]
fn apply_stream_change(
    overlays: &mut Overlays,
    daemon: &DaemonId,
    instance: u64,
    scope: &OwnedScope,
    limits: &Limits,
    epoch: u64,
    sequence: u64,
    change: Option<daemon_proto::overlay_stream::Change>,
    receipt: &mut Option<daemon_proto::OverlayReceipt>,
) -> zeno_core::overlay::Applied {
    use daemon_proto::overlay_stream::Change;
    match change {
        Some(Change::Snapshot(snapshot)) => {
            let publications: Vec<_> = snapshot
                .publications
                .into_iter()
                .filter_map(|wire| accepted(daemon, wire, scope, limits))
                .collect();
            let mut replaced = Vec::new();
            for publication in &publications {
                let next_card = CardId {
                    daemon: daemon.to_string(),
                    instance,
                    generation: publication.generation,
                };
                for (old_card, spec) in overlays.board.replaced_by(daemon.as_str(), publication) {
                    if old_card.instance == instance {
                        replaced.push((old_card, spec, next_card.clone()));
                    }
                }
            }
            let applied =
                overlays.board.snapshot(daemon.as_str(), instance, epoch, sequence, publications);
            if !applied.gap && !applied.stale {
                for (old_card, spec, next_card) in replaced {
                    record_replaced(overlays, old_card, spec, next_card);
                }
            }
            applied
        }
        Some(Change::Upsert(wire)) => match accepted(daemon, *wire, scope, limits) {
            Some(publication) => {
                let next_card = CardId {
                    daemon: daemon.to_string(),
                    instance,
                    generation: publication.generation,
                };
                let replaced = overlays.board.replaced_by(daemon.as_str(), &publication);
                let applied = overlays.board.upsert(daemon.as_str(), epoch, sequence, publication);
                if !applied.gap && !applied.stale {
                    for (old_card, spec) in replaced {
                        if old_card.instance == instance {
                            record_replaced(overlays, old_card, spec, next_card.clone());
                        }
                    }
                }
                applied
            }
            // Refused here as the daemon should have: what it held under the key stays.
            None => overlays.board.pass(daemon.as_str(), epoch, sequence),
        },
        Some(Change::Withdrawn(withdrawn)) => {
            overlays.board.withdraw(daemon.as_str(), epoch, sequence, withdrawn.generation)
        }
        Some(Change::Receipt(wire)) => {
            *receipt = Some(wire);
            overlays.board.pass(daemon.as_str(), epoch, sequence)
        }
        None => overlays.board.pass(daemon.as_str(), epoch, sequence),
    }
}

enum ResponseTarget {
    Card {
        answerable: bool,
        card: CardId,
    },
    Link(bool),
    /// The second press of a double-click whose first one is already counted.
    Repeated,
    Rejected(&'static str),
}

fn resolve_response_card(
    overlays: &mut Overlays,
    window: &str,
    asked: &proto::OverlayResponse,
) -> ResponseTarget {
    use proto::overlay_response::Response as Asked;
    let drawn = overlays
        .windows
        .get(window)
        .and_then(|shown| shown.cards.iter().find(|drawn| drawn.id == asked.card))
        .cloned();
    if let Some(drawn) = drawn {
        let Some(card) = drawn.card else {
            // A link card: only dismissing it means anything to the core.
            let withdrawn = matches!(asked.response, Some(Asked::Dismiss(_)))
                && overlays.links.remove(drawn.id.trim_start_matches("link.")).is_some();
            return ResponseTarget::Link(withdrawn);
        };
        if card.generation == asked.generation {
            return ResponseTarget::Card { answerable: drawn.answerable, card };
        }
    } else if let Some(Asked::Button(button)) = &asked.response
        && let Some(replaced) = overlays.replaced.get(&asked.card)
    {
        if replaced.pressed.as_ref() == Some(button) {
            return ResponseTarget::Repeated;
        }
        if let Some((answerable, card)) = asking_the_same(overlays, window, replaced) {
            return ResponseTarget::Card { answerable, card };
        }
    }
    log::info(
        "overlay.response.stale",
        fields! { "window" => window, "card" => asked.card.clone(), "generation" => asked.generation },
    );
    ResponseTarget::Rejected(if overlays.replaced.contains_key(&asked.card) {
        CARD_CHANGED
    } else {
        "that overlay is no longer shown in this window"
    })
}

fn record_replaced(overlays: &mut Overlays, old_card: CardId, spec: OverlaySpec, next: CardId) {
    let old_id = old_card.to_string();
    let pressed = overlays.pressed.get(&old_card).cloned();
    overlays.replaced.insert(old_id.clone(), ReplacedCard { old_card, next, spec, pressed });
    overlays.replaced_order.push_back(old_id);
    while overlays.replaced_order.len() > MAX_REPLACED_CARDS {
        if let Some(oldest) = overlays.replaced_order.pop_front() {
            overlays.replaced.remove(&oldest);
        }
    }
}

/// What a person's answer to a card tells its publisher, and its name in the run log.
fn answer_report(
    answer: &proto::overlay_response::Response,
) -> Option<(daemon_proto::report_overlay::Report, &'static str)> {
    use daemon_proto::report_overlay::Report;
    use proto::overlay_response::Response as Asked;
    Some(match answer {
        Asked::Presented(_) => return None,
        Asked::Button(button) => (
            Report::Button(daemon_proto::OverlayButtonPressed { button: button.clone() }),
            "button",
        ),
        Asked::Submit(submit) => (
            Report::Submitted(daemon_proto::OverlaySubmitted {
                submission: submit.submission.clone(),
                choice: submit.choice.clone(),
                text: submit.text.clone(),
            }),
            "submitted",
        ),
        Asked::Dismiss(_) => (Report::Dismissed(daemon_proto::OverlayDismissed {}), "dismissed"),
    })
}

fn finish_link(withdrawn: bool) -> Response {
    if withdrawn {
        refresh();
    }
    Response::ok()
}

fn suspend_reason(because: proto::OverlayVisibility) -> daemon_proto::OverlaySuspendReason {
    use proto::OverlayVisibility as V;
    match because {
        V::Covered | V::Clipped => daemon_proto::OverlaySuspendReason::Covered,
        V::Folded => daemon_proto::OverlaySuspendReason::Folded,
        V::Hidden | V::Gone | V::Visible | V::Unspecified => {
            daemon_proto::OverlaySuspendReason::Hidden
        }
    }
}

/// A submission the daemon never took in, so no receipt for it will come on the stream.
pub(crate) enum Unsettled {
    Refused(String),
    Uncertain(&'static str),
}

/// Tells the window that sent a button press that it was refused, so a lost click is never
/// dropped silently even if the card was replaced or removed before settlement arrived.
pub(crate) fn button_refused(origin_window: &str, card: &CardId, button: &str, reason: String) {
    let target_card = {
        let overlays = poison::lock(&OVERLAYS, "overlays");
        let origin_id = card.to_string();
        let shown = overlays.windows.get(origin_window);
        if shown.is_some_and(|s| s.cards.iter().any(|drawn| drawn.id == origin_id)) {
            origin_id
        } else {
            let mut resolved = None;
            let mut current = origin_id.clone();
            for _ in 0..MAX_REPLACEMENT_HOPS {
                let Some(hop) = overlays.replaced.get(&current) else { break };
                if hop.old_card.instance != card.instance {
                    break;
                }
                let next_id = hop.next.to_string();
                if shown.is_some_and(|s| s.cards.iter().any(|drawn| drawn.id == next_id)) {
                    resolved = Some(next_id);
                    break;
                }
                current = next_id;
            }
            resolved.unwrap_or(origin_id)
        }
    };
    log::info(
        "overlay.button.refused",
        fields! {
            "window" => origin_window, "card" => target_card.clone(), "generation" => card.generation,
            "reason" => reason.clone(),
        },
    );
    ffi::emit(
        &Event::new(event::Payload::OverlayButtonRefused(proto::OverlayButtonRefused {
            card: target_card,
            generation: card.generation,
            button: button.to_string(),
            reason,
        }))
        .for_window(origin_window),
    );
}

/// The card `window` now shows in place of `first`, if it asks the same thing, and whether this
/// window answers it.
fn asking_the_same(
    overlays: &Overlays,
    window: &str,
    first: &ReplacedCard,
) -> Option<(bool, CardId)> {
    let shown = overlays.windows.get(window)?;
    let mut next = &first.next;
    for _ in 0..MAX_REPLACEMENT_HOPS {
        let next_id = next.to_string();
        if let Some(drawn) = shown.cards.iter().find(|drawn| drawn.id == next_id) {
            let card = drawn.card.clone()?;
            let live = overlays.board.publication(&card)?;
            return live.spec.asks_the_same_as(&first.spec).then_some((drawn.answerable, card));
        }
        next = &overlays.replaced.get(&next_id)?.next;
    }
    None
}

/// Tells the window holding `daemon`'s card of `generation` that its submission was refused, or
/// may not have arrived, so the draft is not left waiting.
pub(crate) fn submission_unsettled(
    daemon: &DaemonId,
    generation: u64,
    submission: &str,
    unsettled: Unsettled,
) {
    let held = {
        let overlays = poison::lock(&OVERLAYS, "overlays");
        overlays.windows.iter().find_map(|(window, shown)| {
            shown.cards.iter().find_map(|drawn| {
                let card = drawn.card.as_ref()?;
                (card.daemon == daemon.as_str() && card.generation == generation)
                    .then(|| (window.clone(), drawn.id.clone()))
            })
        })
    };
    let Some((window, card)) = held else { return };
    let (state, reason) = match unsettled {
        Unsettled::Refused(reason) => (proto::OverlaySubmissionState::Refused, reason),
        Unsettled::Uncertain(reason) => {
            (proto::OverlaySubmissionState::Uncertain, reason.to_string())
        }
    };
    log::info(
        "overlay.submission.unsettled",
        fields! { "window" => window.clone(), "card" => card.clone(), "state" => state.as_str_name() },
    );
    ffi::emit(
        &Event::new(event::Payload::OverlaySubmissionChanged(proto::OverlaySubmissionChanged {
            card,
            generation,
            submission: submission.to_string(),
            state: state.into(),
            reason,
        }))
        .for_window(window),
    );
}

/// A submission's final receipt, for the window that sent it.
fn announce_receipt(daemon: &DaemonId, instance: u64, receipt: &daemon_proto::OverlayReceipt) {
    use daemon_proto::OverlayDelivery as D;
    let card = CardId { daemon: daemon.to_string(), instance, generation: receipt.generation };
    let id = card.to_string();
    let window = {
        let overlays = poison::lock(&OVERLAYS, "overlays");
        overlays
            .windows
            .iter()
            .find(|(_, shown)| shown.cards.iter().any(|drawn| drawn.id == id))
            .map(|(window, _)| window.clone())
    };
    let Some(window) = window else { return };
    let state = match receipt.delivery() {
        D::Pending => proto::OverlaySubmissionState::Pending,
        D::Delivered => proto::OverlaySubmissionState::Delivered,
        D::Refused => proto::OverlaySubmissionState::Refused,
        D::Uncertain | D::Unspecified => proto::OverlaySubmissionState::Uncertain,
    };
    ffi::emit(
        &Event::new(event::Payload::OverlaySubmissionChanged(proto::OverlaySubmissionChanged {
            card: id,
            generation: receipt.generation,
            submission: receipt.submission.clone(),
            state: state.into(),
            reason: receipt.reason.clone(),
        }))
        .for_window(window),
    );
}

/// The renderer found the pointer over a match of a rule with an overlay preview, pinned it, or
/// the match it reported stopped holding.
pub(crate) fn link_match(window: WindowId, asked: &proto::LinkMatchOverlay) -> Response {
    use proto::link_match_overlay::Change;
    let name = super::window_name(window);
    let handle = asked.handle.clone();
    let change = match &asked.change {
        Some(Change::Started(started)) => {
            let made = {
                let session = poison::lock(&SESSION, "session");
                let current = session.link_rules_candidate.as_ref().map(|rules| rules.revision);
                if current == Some(started.revision) {
                    rule_preview(&session, started).map(|hovered| (hovered, started.revision))
                } else {
                    None
                }
            };
            let Some((Hovered { spec, mut card, wanted }, revision)) = made else {
                log::info(
                    "overlay.link.stale",
                    fields! { "window" => name, "revision" => started.revision },
                );
                return Response::failure(
                    "that match is from link rules this window no longer uses",
                );
            };
            let mut awaits = None;
            let mut load = None;
            if let Some(wanted) = wanted {
                if let Some(kept) = link_loads::kept(&wanted) {
                    card = kept.card.unwrap_or(card);
                } else {
                    let declared = card.clone();
                    card.status.get_or_insert_with(|| LOADING.to_string());
                    awaits = Some(Awaited { declared });
                    load = Some(wanted);
                }
            }
            let mut overlays = poison::lock(&OVERLAYS, "overlays");
            overlays.next_link_sequence += 1;
            let sequence = overlays.next_link_sequence;
            let pane = PaneRef { daemon: started.daemon_id.clone(), pane: started.pane_id.clone() };
            overlays.links.insert(
                handle.clone(),
                LinkCard {
                    window: name.clone(),
                    pane,
                    revision,
                    spec,
                    card,
                    awaits,
                    pinned: false,
                    sequence,
                },
            );
            let delay = Duration::from_millis(overlays.limits.link_preview_delay_ms.into());
            drop(overlays);
            if let Some(wanted) = load {
                link_loads::rest(handle, wanted, delay);
            }
            "started"
        }
        Some(Change::Pinned(_)) => {
            let mut overlays = poison::lock(&OVERLAYS, "overlays");
            let Some(link) = overlays.links.get_mut(&handle) else {
                return Response::failure("that match ended before it was pinned");
            };
            link.pinned = true;
            "pinned"
        }
        Some(Change::Ended(ended)) => {
            if poison::lock(&OVERLAYS, "overlays").links.remove(&handle).is_none() {
                return Response::ok();
            }
            log::info(
                "overlay.link",
                fields! { "window" => name.clone(), "change" => "ended", "reason" => ended.reason().as_str_name() },
            );
            refresh();
            return Response::ok();
        }
        None => return Response::failure("a link match change said nothing"),
    };
    log::info("overlay.link", fields! { "window" => name, "change" => change });
    refresh();
    Response::ok()
}

/// The card a rule's overlay preview shows for one match, its template filled in from the match.
/// None for a rule with no overlay preview, which keeps the shell's one-line preview.
fn rule_preview(session: &Session, started: &proto::LinkMatchStarted) -> Option<Hovered> {
    let rule = super::link_rules::rule_overlay(session, &started.rule)?;
    let matched = started.matched.as_ref()?;
    let captures: Vec<Option<&[u8]>> =
        matched.captures.iter().map(|capture| capture.value.as_deref()).collect();
    let card = super::link_rules::expand_preview_card(&rule.preview, &matched.text, &captures)?;
    let wanted = rule.wanted(started, matched);
    Some(Hovered { spec: rule.preview.overlay, card, wanted })
}

/// Whether the card under `handle` still shows and still waits for its load.
pub(crate) fn link_awaits(handle: &str) -> bool {
    poison::lock(&OVERLAYS, "overlays").links.get(handle).is_some_and(|link| link.awaits.is_some())
}

/// Draws what a load came to on the cards under `handles` that still show.
pub(crate) fn link_loaded(handles: &[String], loaded: &Loaded) {
    let mut changed = false;
    let mut overlays = poison::lock(&OVERLAYS, "overlays");
    for handle in handles {
        let Some(link) = overlays.links.get_mut(handle) else { continue };
        let Some(awaited) = link.awaits.take() else { continue };
        link.card = match loaded {
            Ok(Some(card)) => card.clone(),
            Ok(None) => awaited.declared,
            Err(_) => Card { status: Some(UNAVAILABLE.to_string()), ..awaited.declared },
        };
        changed = true;
    }
    drop(overlays);
    if changed {
        refresh();
    }
}

/// Withdraws every link card made against an older rule list: a new list invalidates every
/// match made against the old one.
pub(crate) fn link_rules_changed() {
    let revision =
        poison::lock(&SESSION, "session").link_rules_candidate.as_ref().map(|rules| rules.revision);
    let removed = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        let before = overlays.links.len();
        overlays.links.retain(|_, link| Some(link.revision) == revision);
        before - overlays.links.len()
    };
    if removed > 0 {
        refresh();
    }
}

/// A window closed: its cards are no longer shown and its link cards end.
pub(crate) fn window_closed(window: &str) {
    {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        let scoped: Vec<CardId> = overlays
            .windows
            .get(window)
            .into_iter()
            .flat_map(|shown| shown.cards.iter().filter_map(|drawn| drawn.card.clone()))
            .filter(|card| {
                overlays
                    .board
                    .publication(card)
                    .is_some_and(|publication| publication.spec.window.as_deref() == Some(window))
            })
            .collect();
        for card in &scoped {
            overlays.observer.end(card);
        }
        overlays.closed_with_window.extend(scoped);
        overlays.links.retain(|_, link| link.window != window);
        overlays.observer.forget_window(window);
        overlays.windows.remove(window);
    }
    refresh();
}

/// What a person's gesture is about, as an observer reads it, and the facts its outcome needs.
pub(crate) struct Began {
    invocation: String,
    gesture: Gesture,
    /// The pane a zoom is about, with what its tab had zoomed before.
    zoom: Option<(PaneRef, Vec<PaneRef>)>,
}

/// A request the shell marked as a person's gesture is about to run. Returns what its
/// completion needs, or None when no visible observing card in the window could credit it.
pub(crate) fn gesture_began(
    window: WindowId,
    invocation: &proto::HumanInvocation,
    payload: &proto::request::Payload,
) -> Option<Began> {
    if poison::lock(&OVERLAYS, "overlays").board.is_empty() {
        return None;
    }
    let (name, tab, gesture, zoom) = {
        let session = poison::lock(&SESSION, "session");
        let window_state = &session.windows[window];
        let name = window_state.name.as_str().to_string();
        let tab = window_state.composition.showing().map(ToString::to_string);
        let gesture = gesture_of(&session, window, payload)?;
        let zoom = match &gesture {
            Gesture::ToggleZoom { pane } => Some((pane.clone(), zoomed_beside(&session, pane))),
            Gesture::Unzoom => focused(&session, window).map(|pane| {
                let before = zoomed_beside(&session, &pane);
                (pane, before)
            }),
            _ => None,
        };
        (name, tab, gesture, zoom)
    };
    let tagged = poison::lock(&OVERLAYS, "overlays").observer.begin(Invocation {
        id: invocation.id.clone(),
        window: name.clone(),
        tab,
        gesture: gesture.clone(),
    });
    log::info(
        "overlay.gesture",
        fields! {
            "window" => name,
            "invocation" => invocation.id.clone(),
            "input" => invocation.input().as_str_name(),
            "gesture" => gesture.name(),
            "tagged" => tagged.len(),
        },
    );
    (!tagged.is_empty()).then(|| Began { invocation: invocation.id.clone(), gesture, zoom })
}

/// The gesture an action or request a person made is, as far as an observer cares.
fn gesture_of(
    session: &Session,
    window: WindowId,
    payload: &proto::request::Payload,
) -> Option<Gesture> {
    use proto::request::Payload as P;
    let pane_or_focused = |daemon: &str, pane: &str| {
        if pane.is_empty() {
            focused(session, window)
        } else {
            let daemon =
                if daemon.is_empty() { daemon_holding(session, pane)? } else { daemon.to_string() };
            Some(PaneRef { daemon, pane: pane.to_string() })
        }
    };
    match payload {
        P::RunAction(run) => {
            use zeno_core::input::Action as A;
            let action = A::parse_catalog(&run.action)?;
            let pane = || pane_or_focused(&run.daemon_id, &run.pane);
            Some(match action {
                A::SplitRight => Gesture::SplitRight { pane: pane()? },
                A::Zoom => Gesture::ToggleZoom { pane: pane()? },
                A::UnzoomTab => Gesture::Unzoom,
                A::FloatPane => Gesture::Float { pane: pane()? },
                A::NewTab => Gesture::NewTab,
                _ => return None,
            })
        }
        P::SplitPane(split) if split.side == "right" && split.floating.is_none() => {
            Some(Gesture::SplitRight { pane: pane_or_focused(&split.daemon_id, &split.pane_id)? })
        }
        P::PressNumberedChord(_) => Some(Gesture::Select { pane: None }),
        P::FocusPane(focus) => {
            Some(Gesture::Select { pane: Some(pane_or_focused(&focus.daemon_id, &focus.pane_id)?) })
        }
        P::ZoomPane(zoom) if zoom.mode() == proto::ZoomMode::Clear => Some(Gesture::Unzoom),
        // Only the toggle: setting, adding to and removing from a zoom set are other gestures.
        P::ZoomPane(zoom) if zoom.mode() == proto::ZoomMode::Toggle && zoom.pane_ids.is_empty() => {
            Some(Gesture::ToggleZoom { pane: pane_or_focused(&zoom.daemon_id, &zoom.pane_id)? })
        }
        P::SetFloatingPane(float)
            if matches!(float.change, Some(proto::set_floating_pane::Change::Float(_))) =>
        {
            Some(Gesture::Float { pane: pane_or_focused(&float.daemon_id, &float.pane_id)? })
        }
        P::CreateTab(_) => Some(Gesture::NewTab),
        P::BeginShellAction(begin) if begin.action == "core.omni_bar" => Some(Gesture::OmniBar),
        _ => None,
    }
}

fn daemon_holding(session: &Session, pane: &str) -> Option<String> {
    let pane = PaneId::new(pane);
    session
        .backends
        .iter()
        .find(|(_, backend)| poison::lock(&backend.mirror, "mirror").pane(&pane).is_some())
        .map(|(daemon, _)| daemon.to_string())
}

fn effect_message(effect: Effect) -> daemon_proto::OverlayEffect {
    use daemon_proto::OverlayEffect as E;
    match effect {
        Effect::PaneSplitRight => E::PaneSplitRight,
        Effect::PaneSelected => E::PaneSelected,
        Effect::TabZoomed => E::TabZoomed,
        Effect::TabUnzoomed => E::TabUnzoomed,
        Effect::OmniBarOpened => E::OmniBarOpened,
        Effect::PaneFloated => E::PaneFloated,
        Effect::TabCreated => E::TabCreated,
    }
}

fn focused(session: &Session, window: WindowId) -> Option<PaneRef> {
    let key = session.keyboard_key(window)?;
    Some(PaneRef { daemon: key.daemon.to_string(), pane: key.pane.to_string() })
}

/// What the tab holding `pane` has zoomed.
fn zoomed_beside(session: &Session, pane: &PaneRef) -> Vec<PaneRef> {
    let Some(backend) = session.backends.get(&DaemonId::new(&pane.daemon)) else {
        return Vec::new();
    };
    let mirror = poison::lock(&backend.mirror, "mirror");
    let Some(held) = mirror.pane(&PaneId::new(&pane.pane)) else { return Vec::new() };
    mirror.tab(&held.tab).map_or_else(Vec::new, |tab| {
        tab.zoomed
            .iter()
            .map(|zoomed| PaneRef { daemon: pane.daemon.clone(), pane: zoomed.to_string() })
            .collect()
    })
}

fn is_floating(session: &Session, pane: &PaneRef) -> bool {
    let Some(backend) = session.backends.get(&DaemonId::new(&pane.daemon)) else { return false };
    let mirror = poison::lock(&backend.mirror, "mirror");
    let Some(held) = mirror.pane(&PaneId::new(&pane.pane)) else { return false };
    mirror.tab(&held.tab).is_some_and(|tab| tab.float(&held.id).is_some())
}

/// What came of a gesture [`gesture_began`] tagged, from the response its request got.
pub(crate) fn gesture_ended(window: WindowId, began: &Began, answered: &Response) {
    let outcome = match &answered.payload {
        Some(response::Payload::Failure(_)) => Outcome::Refused,
        Some(response::Payload::Unanswered(_)) => Outcome::Uncertain,
        // The shell asks again under the same invocation once the pane can take the keyboard.
        Some(response::Payload::FocusWaits(_)) => return,
        _ => {
            let session = poison::lock(&SESSION, "session");
            match &began.gesture {
                Gesture::SplitRight { .. } => Outcome::Split,
                // Where the keyboard rests now: a focus that gave way to a later move by hand, or a
                // chord that went to a tab, answers success without selecting the pane.
                Gesture::Select { .. } => match focused(&session, window) {
                    Some(pane) => Outcome::Selected { pane },
                    None => Outcome::Superseded,
                },
                Gesture::ToggleZoom { .. } | Gesture::Unzoom => {
                    let (pane, before) = began.zoom.clone().unwrap_or_else(|| {
                        (PaneRef { daemon: String::new(), pane: String::new() }, Vec::new())
                    });
                    Outcome::Zoom { after: zoomed_beside(&session, &pane), before }
                }
                Gesture::Float { pane } if is_floating(&session, pane) => Outcome::Floated,
                Gesture::Float { .. } => Outcome::Refused,
                Gesture::NewTab => Outcome::TabCreated {
                    window: session.windows[window].name.as_str().to_string(),
                },
                // Confirmed only by the shell (`confirm_effect`).
                Gesture::OmniBar => return,
            }
        }
    };
    complete(&began.invocation, &outcome);
}

/// The shell began an action it carries out alone, such as opening the omni bar.
pub(crate) fn begin_shell_action(
    window: WindowId,
    invocation: Option<&proto::HumanInvocation>,
    begin: &proto::BeginShellAction,
) -> Response {
    let Some(invocation) = invocation else {
        return Response::failure("a shell action begins under the person's invocation");
    };
    gesture_began(window, invocation, &proto::request::Payload::BeginShellAction(begin.clone()));
    Response::ok()
}

/// The shell confirmed the effect of an action it began, in the window it began in.
pub(crate) fn confirm_effect(
    window: WindowId,
    confirmed: &proto::ConfirmOverlayEffect,
) -> Response {
    let name = super::window_name(window);
    let same_window = poison::lock(&OVERLAYS, "overlays")
        .observer
        .pending(&confirmed.invocation)
        .is_some_and(|invocation| invocation.window == name);
    if !same_window {
        return Response::ok();
    }
    match confirmed.effect() {
        proto::OverlayConfirmedEffect::OmniBarOpened => {
            complete(&confirmed.invocation, &Outcome::OmniBarOpened);
        }
        proto::OverlayConfirmedEffect::Unspecified => {}
    }
    Response::ok()
}

fn complete(invocation: &str, outcome: &Outcome) {
    let mut reports = Vec::new();
    let credits: Vec<Credit> = {
        let mut overlays = poison::lock(&OVERLAYS, "overlays");
        let credits = overlays.observer.complete(invocation, outcome);
        for credit in &credits {
            let Some(stream_epoch) = overlays.board.epoch(&credit.card.daemon) else { continue };
            let report =
                daemon_proto::report_overlay::Report::Applied(daemon_proto::OverlayApplied {
                    effect: effect_message(credit.effect).into(),
                    invocation: credit.invocation.clone(),
                    subject: Some(daemon_proto::OverlayPane {
                        daemon: identity_of(&overlays, &credit.subject.daemon)
                            .unwrap_or_else(|| credit.subject.daemon.clone()),
                        pane: credit.subject.pane.clone(),
                    }),
                });
            queue_report(&overlays, &credit.card, stream_epoch, report, None, &mut reports);
        }
        credits
    };
    for credit in &credits {
        log::info(
            "overlay.applied",
            fields! {
                "daemon" => credit.card.daemon.clone(),
                "generation" => credit.card.generation,
                "effect" => credit.effect.name(),
                "invocation" => credit.invocation.clone(),
            },
        );
    }
    send(reports);
    if !credits.is_empty() {
        refresh();
    }
}
