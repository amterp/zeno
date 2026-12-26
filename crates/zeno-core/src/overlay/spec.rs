//! What an overlay asks for: the [`Draft`] a producer hands in, and the [`OverlaySpec`]
//! [`super::validate`] makes of it.
//!
//! A draft keeps enum values as the names Lua and JSON spell them, so the validator, not each
//! producer's parser, decides what an unknown name means and says so in one voice.

use serde::{Deserialize, Serialize};

/// An overlay as a producer hands it in, before validation. Field names are the public ones:
/// `ui.overlay(key, spec)`'s table and `zeno ui overlay --file`'s JSON.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Draft {
    pub window: Option<String>,
    pub tab: Option<String>,
    pub at: DraftAnchor,
    pub emphasis: Option<String>,
    pub observe: Option<String>,
    pub card: Option<DraftCard>,
    pub ttl_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftAnchor {
    pub role: String,
    pub daemon: Option<String>,
    pub pane: Option<String>,
    pub tab: Option<String>,
    pub handle: Option<String>,
    pub group: Option<String>,
    pub number: Option<u64>,
    pub side: Option<String>,
    pub gap_pt: Option<f64>,
    pub position: Option<String>,
    pub inset_pt: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftCard {
    pub title: Option<String>,
    pub tone: Option<String>,
    pub shortcut: Option<String>,
    pub body: Option<DraftBody>,
    pub actions: Vec<DraftButton>,
    pub choices: Vec<DraftChoice>,
    pub composer: Option<DraftComposer>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftBody {
    pub text: Option<String>,
    pub markdown: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftButton {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftChoice {
    pub id: String,
    pub label: String,
    pub recommended: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftComposer {
    pub placeholder: Option<String>,
    pub submit: Option<String>,
}

/// A link rule's `preview` when it is a table: `{ pin = true, overlay = { ... } }`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DraftLinkPreview {
    pub pin: bool,
    pub overlay: Draft,
    /// Set from the rule's Lua function, which JSON cannot carry.
    #[serde(skip)]
    pub load: Option<PreviewLoad>,
}

impl DraftLinkPreview {
    #[must_use]
    pub fn loading(mut self, cache_ms: u32) -> DraftLinkPreview {
        self.load = Some(PreviewLoad { cache_ms });
        self
    }
}

/// A valid overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlaySpec {
    /// Shown only in this window, and only while `tab` is its active tab when that is set too.
    pub window: Option<String>,
    pub tab: Option<String>,
    pub anchor: Anchor,
    pub emphasis: Emphasis,
    pub observe: Option<Effect>,
    pub card: Option<Card>,
    pub ttl_ms: Option<u64>,
}

impl OverlaySpec {
    /// Whether the card takes an answer, which holds its key until the generation ends.
    pub fn is_interactive(&self) -> bool {
        self.card.as_ref().is_some_and(Card::is_interactive)
    }

    /// Whether a person who read `self` has read all of `other` but its status line, so that a
    /// press meant for one may count for the other. What the card points at is part of that:
    /// "Close this pane?" on another pane is another question.
    pub fn asks_the_same_as(&self, other: &OverlaySpec) -> bool {
        let read = |spec: &OverlaySpec| {
            let mut spec = spec.clone();
            spec.ttl_ms = None;
            if let Some(card) = &mut spec.card {
                card.status = None;
            }
            spec
        };
        read(self) == read(other)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub target: Target,
    pub placement: Placement,
}

/// What an overlay points at or sits inside, with the identity its role needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    PaneHeader(PaneRef),
    PaneBody(PaneRef),
    SidebarRow(PaneRef),
    Tab {
        tab: String,
    },
    /// `subject` names the pane whose action an observing overlay credits.
    WindowChrome {
        subject: Option<PaneRef>,
    },
    OmniBar {
        subject: Option<PaneRef>,
    },
    /// Absent in a link rule's template; the renderer fills it in for one hover.
    TerminalMatch {
        handle: Option<String>,
    },
    Window,
    Pane(PaneRef),
    /// Wherever a window shows it: its banner, its line in a conversation, or its group's card
    /// in the sidebar.
    Message(MessageRef),
}

impl Target {
    pub fn role(&self) -> Role {
        match self {
            Target::PaneHeader(_) => Role::PaneHeader,
            Target::PaneBody(_) => Role::PaneBody,
            Target::SidebarRow(_) => Role::SidebarRow,
            Target::Tab { .. } => Role::Tab,
            Target::WindowChrome { .. } => Role::WindowChrome,
            Target::OmniBar { .. } => Role::OmniBar,
            Target::TerminalMatch { .. } => Role::TerminalMatch,
            Target::Window => Role::Window,
            Target::Pane(_) => Role::Pane,
            Target::Message(_) => Role::Message,
        }
    }

    /// The pane the target names, which an observed effect must be about.
    pub fn subject(&self) -> Option<&PaneRef> {
        match self {
            Target::PaneHeader(pane)
            | Target::PaneBody(pane)
            | Target::SidebarRow(pane)
            | Target::Pane(pane) => Some(pane),
            Target::WindowChrome { subject } | Target::OmniBar { subject } => subject.as_ref(),
            Target::Tab { .. }
            | Target::TerminalMatch { .. }
            | Target::Window
            | Target::Message(_) => None,
        }
    }

    /// The daemon holding what the target names.
    pub fn daemon_mut(&mut self) -> Option<&mut String> {
        match self {
            Target::PaneHeader(pane)
            | Target::PaneBody(pane)
            | Target::SidebarRow(pane)
            | Target::Pane(pane) => Some(&mut pane.daemon),
            Target::WindowChrome { subject } | Target::OmniBar { subject } => {
                subject.as_mut().map(|pane| &mut pane.daemon)
            }
            Target::Message(message) => Some(&mut message.daemon),
            Target::Tab { .. } | Target::TerminalMatch { .. } | Target::Window => None,
        }
    }
}

/// A pane by its stable ids, never a callsign: callsigns are resolved once, before a draft.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneRef {
    pub daemon: String,
    pub pane: String,
}

/// One message by the daemon holding its group and its number there.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageRef {
    pub daemon: String,
    pub group: String,
    pub number: u64,
}

impl MessageRef {
    /// The id its banner goes by in a window.
    pub fn banner_id(&self) -> String {
        format!("msg.{}/{}#{}", self.daemon, self.group, self.number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    PaneHeader,
    PaneBody,
    SidebarRow,
    Tab,
    WindowChrome,
    OmniBar,
    TerminalMatch,
    Window,
    Pane,
    Message,
}

impl Role {
    pub const ALL: [Role; 10] = [
        Role::PaneHeader,
        Role::PaneBody,
        Role::SidebarRow,
        Role::Tab,
        Role::WindowChrome,
        Role::OmniBar,
        Role::TerminalMatch,
        Role::Window,
        Role::Pane,
        Role::Message,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Role::PaneHeader => "pane.header",
            Role::PaneBody => "pane.body",
            Role::SidebarRow => "sidebar.row",
            Role::Tab => "tab",
            Role::WindowChrome => "window.chrome",
            Role::OmniBar => "window.omni_bar",
            Role::TerminalMatch => "terminal.match",
            Role::Window => "window",
            Role::Pane => "pane",
            Role::Message => "message",
        }
    }

    pub fn from_name(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.name() == name)
    }

    /// A container has an inside, placed at a [`Position`]; every other role is an element,
    /// placed beside it on a [`Side`].
    pub fn is_container(self) -> bool {
        matches!(self, Role::Window | Role::Pane)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    Beside { side: Side, gap_pt: f64 },
    Inside { position: Position, inset_pt: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Auto,
    Above,
    Below,
    Left,
    Right,
}

impl Side {
    pub const ALL: [Side; 5] = [Side::Auto, Side::Above, Side::Below, Side::Left, Side::Right];

    pub fn name(self) -> &'static str {
        match self {
            Side::Auto => "auto",
            Side::Above => "above",
            Side::Below => "below",
            Side::Left => "left",
            Side::Right => "right",
        }
    }

    pub fn from_name(name: &str) -> Option<Side> {
        Side::ALL.into_iter().find(|side| side.name() == name)
    }
}

/// One of nine places inside a container. Each is its own stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Position {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Position {
    pub const ALL: [Position; 9] = [
        Position::TopLeft,
        Position::TopCenter,
        Position::TopRight,
        Position::CenterLeft,
        Position::Center,
        Position::CenterRight,
        Position::BottomLeft,
        Position::BottomCenter,
        Position::BottomRight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Position::TopLeft => "top_left",
            Position::TopCenter => "top_center",
            Position::TopRight => "top_right",
            Position::CenterLeft => "center_left",
            Position::Center => "center",
            Position::CenterRight => "center_right",
            Position::BottomLeft => "bottom_left",
            Position::BottomCenter => "bottom_center",
            Position::BottomRight => "bottom_right",
        }
    }

    pub fn from_name(name: &str) -> Option<Position> {
        Position::ALL.into_iter().find(|position| position.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Emphasis {
    None,
    Ring,
    Spotlight,
}

impl Emphasis {
    pub const ALL: [Emphasis; 3] = [Emphasis::None, Emphasis::Ring, Emphasis::Spotlight];

    pub fn name(self) -> &'static str {
        match self {
            Emphasis::None => "none",
            Emphasis::Ring => "ring",
            Emphasis::Spotlight => "spotlight",
        }
    }

    pub fn from_name(name: &str) -> Option<Emphasis> {
        Emphasis::ALL.into_iter().find(|emphasis| emphasis.name() == name)
    }
}

/// A confirmed change a human made that an overlay can observe (`observe`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Effect {
    PaneSplitRight,
    PaneSelected,
    TabZoomed,
    TabUnzoomed,
    OmniBarOpened,
    PaneFloated,
    TabCreated,
}

impl Effect {
    pub const ALL: [Effect; 7] = [
        Effect::PaneSplitRight,
        Effect::PaneSelected,
        Effect::TabZoomed,
        Effect::TabUnzoomed,
        Effect::OmniBarOpened,
        Effect::PaneFloated,
        Effect::TabCreated,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Effect::PaneSplitRight => "pane.split_right",
            Effect::PaneSelected => "pane.selected",
            Effect::TabZoomed => "tab.zoomed",
            Effect::TabUnzoomed => "tab.unzoomed",
            Effect::OmniBarOpened => "omni_bar.opened",
            Effect::PaneFloated => "pane.floated",
            Effect::TabCreated => "tab.created",
        }
    }

    pub fn from_name(name: &str) -> Option<Effect> {
        Effect::ALL.into_iter().find(|effect| effect.name() == name)
    }
}

/// The semantic tone of a card. Only the host labels a system failure critical, so no plugin
/// tone says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

impl Tone {
    pub const ALL: [Tone; 5] =
        [Tone::Neutral, Tone::Info, Tone::Success, Tone::Warning, Tone::Error];

    pub fn name(self) -> &'static str {
        match self {
            Tone::Neutral => "neutral",
            Tone::Info => "info",
            Tone::Success => "success",
            Tone::Warning => "warning",
            Tone::Error => "error",
        }
    }

    pub fn from_name(name: &str) -> Option<Tone> {
        Tone::ALL.into_iter().find(|tone| tone.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub title: Option<String>,
    pub tone: Tone,
    /// An action id such as `core.split_right`, whose current binding the host shows.
    pub shortcut: Option<String>,
    pub body: Option<Body>,
    pub actions: Vec<Button>,
    pub choices: Vec<Choice>,
    pub composer: Option<Composer>,
    pub status: Option<String>,
}

impl Card {
    pub fn is_interactive(&self) -> bool {
        !self.choices.is_empty() || self.composer.is_some()
    }

    /// The UTF-8 bytes of every string the card carries, which `max_card_bytes` bounds. Counted
    /// the same way whatever encoding a producer used.
    pub fn content_bytes(&self) -> usize {
        let strings = [&self.title, &self.shortcut, &self.status]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>();
        let body = match &self.body {
            Some(Body::Text(text) | Body::Markdown(text)) => text.len(),
            None => 0,
        };
        let buttons = self.actions.iter().map(|b| b.id.len() + b.label.len()).sum::<usize>();
        let choices = self.choices.iter().map(|c| c.id.len() + c.label.len()).sum::<usize>();
        let composer = self
            .composer
            .as_ref()
            .map_or(0, |c| c.placeholder.as_ref().map_or(0, String::len) + c.submit.len());
        strings + body + buttons + choices + composer
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Text(String),
    Markdown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Composer {
    /// Absent when the publisher gave none, so the host draws its own and the spec crosses a
    /// wire without turning into a blank one the validator refuses.
    pub placeholder: Option<String>,
    pub submit: String,
}

/// A link rule's compiled preview. `overlay` targets `terminal.match` with no handle; a hover
/// fills one in locally.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkPreview {
    pub pin: bool,
    pub overlay: OverlaySpec,
    pub load: Option<PreviewLoad>,
}

/// A preview whose card a plugin's function replaces once the pointer rests on the match.
/// `overlay` is what shows until then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewLoad {
    /// How long a loaded card is shown again for the same match without another call.
    pub cache_ms: u32,
}

impl PreviewLoad {
    pub const DEFAULT_CACHE_MS: u32 = 60_000;
    pub const MAX_CACHE_MS: u32 = 3_600_000;
}

impl From<&OverlaySpec> for Draft {
    /// The draft that validates back to `spec`, which is how a spec crosses a wire whose
    /// receiver validates again.
    fn from(spec: &OverlaySpec) -> Draft {
        let (role, pane, tab, handle) = match &spec.anchor.target {
            Target::PaneHeader(pane)
            | Target::PaneBody(pane)
            | Target::SidebarRow(pane)
            | Target::Pane(pane) => (spec.anchor.target.role(), Some(pane), None, None),
            Target::Tab { tab } => (Role::Tab, None, Some(tab.clone()), None),
            Target::WindowChrome { subject } | Target::OmniBar { subject } => {
                (spec.anchor.target.role(), subject.as_ref(), None, None)
            }
            Target::TerminalMatch { handle } => (Role::TerminalMatch, None, None, handle.clone()),
            Target::Window => (Role::Window, None, None, None),
            Target::Message(_) => (Role::Message, None, None, None),
        };
        let mut at = DraftAnchor {
            role: role.name().to_string(),
            daemon: pane.map(|pane| pane.daemon.clone()),
            pane: pane.map(|pane| pane.pane.clone()),
            tab,
            handle,
            ..DraftAnchor::default()
        };
        if let Target::Message(message) = &spec.anchor.target {
            at.daemon = Some(message.daemon.clone());
            at.group = Some(message.group.clone());
            at.number = Some(message.number);
        }
        match spec.anchor.placement {
            Placement::Beside { side, gap_pt } => {
                at.side = Some(side.name().to_string());
                at.gap_pt = Some(gap_pt);
            }
            Placement::Inside { position, inset_pt } => {
                at.position = Some(position.name().to_string());
                at.inset_pt = Some(inset_pt);
            }
        }
        Draft {
            window: spec.window.clone(),
            tab: spec.tab.clone(),
            at,
            emphasis: Some(spec.emphasis.name().to_string()),
            observe: spec.observe.map(|effect| effect.name().to_string()),
            card: spec.card.as_ref().map(DraftCard::from),
            ttl_ms: spec.ttl_ms,
        }
    }
}

impl From<&Card> for DraftCard {
    fn from(card: &Card) -> DraftCard {
        DraftCard {
            title: card.title.clone(),
            tone: Some(card.tone.name().to_string()),
            shortcut: card.shortcut.clone(),
            body: card.body.as_ref().map(|body| match body {
                Body::Text(text) => DraftBody { text: Some(text.clone()), markdown: None },
                Body::Markdown(text) => DraftBody { text: None, markdown: Some(text.clone()) },
            }),
            actions: card
                .actions
                .iter()
                .map(|b| DraftButton { id: b.id.clone(), label: b.label.clone() })
                .collect(),
            choices: card
                .choices
                .iter()
                .map(|c| DraftChoice {
                    id: c.id.clone(),
                    label: c.label.clone(),
                    recommended: c.recommended,
                })
                .collect(),
            composer: card.composer.as_ref().map(|c| DraftComposer {
                placeholder: c.placeholder.clone(),
                submit: Some(c.submit.clone()),
            }),
            status: card.status.clone(),
        }
    }
}
