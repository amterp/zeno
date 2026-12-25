//! The one validator every overlay producer calls.
//!
//! It refuses with a [`RejectionCode`] a program can act on and a reason a person can read.
//! Structure is checked first, then scope, then features, then size, so a malformed draft is
//! called invalid even where it would also be out of scope.

use serde::{Deserialize, Serialize};

use super::features::Features;
use super::spec::{
    Anchor, Body, Button, Card, Choice, Composer, Draft, DraftAnchor, DraftCard, DraftLinkPreview,
    Effect, Emphasis, LinkPreview, MessageRef, OverlaySpec, PaneRef, Placement, Position,
    PreviewLoad, Role, Side, Target, Tone,
};
use crate::link_rules::Template;

pub const MAX_KEY_BYTES: usize = 64;
pub const MAX_ID_BYTES: usize = 32;
/// Window, tab, daemon, pane and match handle ids.
pub const MAX_REF_BYTES: usize = 128;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_LABEL_CHARS: usize = 40;
pub const MAX_STATUS_CHARS: usize = 120;
pub const MAX_PLACEHOLDER_CHARS: usize = 120;
pub const MAX_SHORTCUT_BYTES: usize = 64;
pub const MAX_ACTIONS: usize = 4;
pub const MAX_CHOICES: usize = 6;
pub const MAX_GAP_PT: f64 = 64.0;
pub const MAX_INSET_PT: f64 = 256.0;
pub const DEFAULT_GAP_PT: f64 = 8.0;
pub const MAX_TTL_MS: u64 = 10 * 60 * 1000;
pub const DEFAULT_SUBMIT_LABEL: &str = "Send";

/// The `[plugin_ui]` tunables. Defaults are the proposal's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub allow_spotlight: bool,
    pub stack_gap_pt: f64,
    pub max_stack_height_pct: u32,
    pub max_window_coverage_pct: u32,
    pub max_overlays_per_publisher: usize,
    pub max_card_bytes: usize,
    pub max_updates_per_second: u32,
    /// The window's alone: it is not sent to a daemon, and an older one would refuse the table.
    #[serde(skip)]
    pub link_preview_delay_ms: u32,
}

impl Limits {
    /// The most `max_card_bytes` can be set to.
    pub const MOST_CARD_BYTES: u32 = 65_536;
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            allow_spotlight: true,
            stack_gap_pt: 8.0,
            max_stack_height_pct: 35,
            max_window_coverage_pct: 25,
            max_overlays_per_publisher: 8,
            max_card_bytes: 4096,
            max_updates_per_second: 20,
            link_preview_delay_ms: 150,
        }
    }
}

/// Who is publishing, which decides what they may point at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope<'a> {
    /// A plugin or client on the workstation daemon: any attached target.
    Workstation,
    /// A plugin or client on another machine's daemon: only its own panes and their rows.
    Remote { daemon: &'a str },
    /// A workstation link rule compiling its preview, the only publisher of `terminal.match`.
    LinkRule,
}

#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub scope: Scope<'a>,
    /// What the accepting end serves: [`super::RUNTIME`] for a local publisher.
    pub features: Features,
    pub limits: &'a Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RejectionCode {
    Invalid,
    WrongScope,
    /// The key holds a card that is taking an answer.
    Busy,
    Limit,
    /// A hop to where the overlay goes does not serve something it needs.
    PeerTooOld,
    /// This build does not serve something it needs.
    Unsupported,
    /// The publisher's load or connection has been replaced by a newer one.
    Stale,
}

impl RejectionCode {
    pub fn name(self) -> &'static str {
        match self {
            RejectionCode::Invalid => "invalid",
            RejectionCode::WrongScope => "wrong_scope",
            RejectionCode::Busy => "busy",
            RejectionCode::Limit => "limit",
            RejectionCode::PeerTooOld => "peer_too_old",
            RejectionCode::Unsupported => "unsupported",
            RejectionCode::Stale => "stale",
        }
    }
}

/// A refusal before any generation exists: the previous version, if any, stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub code: RejectionCode,
    pub reason: String,
}

impl Rejection {
    pub fn new(code: RejectionCode, reason: impl Into<String>) -> Rejection {
        Rejection { code, reason: reason.into() }
    }

    fn invalid(reason: impl Into<String>) -> Rejection {
        Rejection::new(RejectionCode::Invalid, reason)
    }
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code.name(), self.reason)
    }
}

impl std::error::Error for Rejection {}

/// A key is 1 to 64 ASCII letters, digits, `-`, `_`, `.` and `:`, starting with a letter or
/// digit. It is the publisher's own name for one overlay and is never shown.
pub fn validate_key(key: &str) -> Result<(), Rejection> {
    let well_formed = !key.is_empty()
        && key.len() <= MAX_KEY_BYTES
        && key.starts_with(|c: char| c.is_ascii_alphanumeric())
        && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    if well_formed {
        Ok(())
    } else {
        Err(Rejection::invalid(
            "a key is 1 to 64 ASCII letters, digits, '-', '_', '.' and ':', starting with a \
             letter or digit",
        ))
    }
}

/// The emphasis a publication is given for the one it asked for. A spotlight dims everything but
/// its target, so it is kept only for a publisher answering the person at a window - running an
/// interactive action, or pressing one of its card's buttons - and only while `[plugin_ui]`
/// allows spotlights. Otherwise it is a ring around the target, or nothing at all once
/// spotlights are turned off, since `allow_spotlight = false` draws no ring in their place.
pub fn granted_emphasis(asked: Emphasis, limits: &Limits, by_person: bool) -> Emphasis {
    match asked {
        Emphasis::Spotlight if !limits.allow_spotlight => Emphasis::None,
        Emphasis::Spotlight if !by_person => Emphasis::Ring,
        asked => asked,
    }
}

/// Validates `draft` for publication under `key`.
pub fn validate(key: &str, draft: &Draft, context: &Context<'_>) -> Result<OverlaySpec, Rejection> {
    validate_key(key)?;
    let spec = structure(draft)?;
    check_scope(&spec, context.scope)?;
    check_features(&spec, context.features, RejectionCode::Unsupported, "this Zeno")?;
    check_size(&spec, context.limits)?;
    Ok(spec)
}

/// Refuses `spec` `peer_too_old` when the end it is about to cross to does not serve all of it.
/// The whole spec goes or none of it does.
pub fn require_features(spec: &OverlaySpec, peer: Features) -> Result<(), Rejection> {
    check_features(spec, peer, RejectionCode::PeerTooOld, "the receiving end")
}

/// Validates a link rule's table `preview`. The host supplies the Open or Run button, so the card
/// takes no buttons, answers or observation of its own, and only its title and body may hold
/// capture templates.
pub fn validate_link_preview(
    draft: &DraftLinkPreview,
    context: &Context<'_>,
) -> Result<LinkPreview, Rejection> {
    if draft.overlay.at.role != Role::TerminalMatch.name() {
        return Err(Rejection::invalid("a link preview overlay is at role terminal.match"));
    }
    if draft.overlay.at.handle.is_some() {
        return Err(Rejection::invalid("a link preview gets its match handle from each hover"));
    }
    let overlay = structure(&draft.overlay)?;
    check_scope(&overlay, context.scope)?;
    let card =
        overlay.card.as_ref().ok_or_else(|| Rejection::invalid("a link preview has a card"))?;
    check_answers_nothing(card)?;
    if overlay.observe.is_some() {
        return Err(Rejection::invalid("a link preview does not observe"));
    }
    if draft.load.is_some_and(|load| load.cache_ms > PreviewLoad::MAX_CACHE_MS) {
        return Err(Rejection::invalid(format!("cache_ms is 0 to {}", PreviewLoad::MAX_CACHE_MS)));
    }
    if overlay.ttl_ms.is_some() {
        return Err(Rejection::invalid("a link preview ends with its hover, not a ttl"));
    }
    for template in card.title.iter().chain(match &card.body {
        Some(Body::Text(text) | Body::Markdown(text)) => Some(text),
        None => None,
    }) {
        Template::preview(template.clone()).map_err(Rejection::invalid)?;
    }
    let untemplated = [&card.status, &card.shortcut];
    if untemplated.into_iter().flatten().any(|text| text.contains('$')) {
        return Err(Rejection::invalid("only a preview's title and body take captures"));
    }
    check_features(&overlay, context.features, RejectionCode::Unsupported, "this Zeno")?;
    check_size(&overlay, context.limits)?;
    Ok(LinkPreview { pin: draft.pin, overlay, load: draft.load })
}

/// The card a link rule's function returned for one match. Its text is literal: the function was
/// handed the captures, so a `$1` in what it returns is not a template.
pub fn validate_loaded_card(draft: &DraftCard, max_card_bytes: usize) -> Result<Card, Rejection> {
    let card = card(draft)?;
    check_answers_nothing(&card)?;
    check_card_size(&card, max_card_bytes)?;
    Ok(card)
}

fn check_answers_nothing(card: &Card) -> Result<(), Rejection> {
    if card.actions.is_empty() && !card.is_interactive() {
        Ok(())
    } else {
        Err(Rejection::invalid("a link preview card has no actions, choices or composer"))
    }
}

fn structure(draft: &Draft) -> Result<OverlaySpec, Rejection> {
    let window = optional_ref("window", draft.window.as_deref())?;
    let tab = optional_ref("tab", draft.tab.as_deref())?;
    let anchor = anchor(&draft.at, window.is_some() || tab.is_some())?;
    let emphasis = match draft.emphasis.as_deref() {
        None => Emphasis::None,
        Some(name) => Emphasis::from_name(name)
            .ok_or_else(|| unknown("emphasis", name, Emphasis::ALL.map(Emphasis::name)))?,
    };
    let observe = match draft.observe.as_deref() {
        None => None,
        Some(name) => Some(
            Effect::from_name(name)
                .ok_or_else(|| unknown("observe", name, Effect::ALL.map(Effect::name)))?,
        ),
    };
    if observe.is_some() && anchor.target.subject().is_none() {
        return Err(Rejection::invalid("observe needs a subject pane: at.daemon and at.pane"));
    }
    if let Target::TerminalMatch { .. } = anchor.target
        && (emphasis != Emphasis::None || window.is_some() || tab.is_some())
    {
        return Err(Rejection::invalid(
            "a terminal.match overlay takes no emphasis, window or tab",
        ));
    }
    let card = draft.card.as_ref().map(card).transpose()?;
    if card.is_none() && emphasis == Emphasis::None {
        return Err(Rejection::invalid("an overlay with no card needs a ring or a spotlight"));
    }
    if let Some(ttl_ms) = draft.ttl_ms {
        if ttl_ms == 0 || ttl_ms > MAX_TTL_MS {
            return Err(Rejection::invalid(format!("ttl_ms is 1 to {MAX_TTL_MS}")));
        }
        if card.as_ref().is_some_and(Card::is_interactive) {
            return Err(Rejection::invalid("a card that takes an answer does not expire"));
        }
    }
    Ok(OverlaySpec { window, tab, anchor, emphasis, observe, card, ttl_ms: draft.ttl_ms })
}

fn anchor(at: &DraftAnchor, has_window: bool) -> Result<Anchor, Rejection> {
    if at.role.is_empty() {
        return Err(Rejection::invalid("at.role is required"));
    }
    let role = Role::from_name(&at.role)
        .ok_or_else(|| unknown("at.role", &at.role, Role::ALL.map(Role::name)))?;
    let message = role == Role::Message;
    let pane = if message { None } else { pane_ref(at)? };
    let tab = optional_ref("at.tab", at.tab.as_deref())?;
    let handle = optional_ref("at.handle", at.handle.as_deref())?;
    let needs_pane = || {
        pane.clone().ok_or_else(|| {
            Rejection::invalid(format!("at.role {} needs at.daemon and at.pane", role.name()))
        })
    };
    let refuse =
        |field: &str| Rejection::invalid(format!("at.role {} takes no {field}", role.name()));
    if tab.is_some() && role != Role::Tab {
        return Err(refuse("at.tab"));
    }
    if handle.is_some() && role != Role::TerminalMatch {
        return Err(refuse("at.handle"));
    }
    if (at.group.is_some() || at.number.is_some()) && !message {
        return Err(refuse("at.group or at.number"));
    }
    let target = match role {
        Role::PaneHeader => Target::PaneHeader(needs_pane()?),
        Role::PaneBody => Target::PaneBody(needs_pane()?),
        Role::SidebarRow => Target::SidebarRow(needs_pane()?),
        Role::Pane => Target::Pane(needs_pane()?),
        Role::Tab => {
            if pane.is_some() {
                return Err(refuse("at.daemon or at.pane"));
            }
            Target::Tab { tab: tab.ok_or_else(|| Rejection::invalid("at.role tab needs at.tab"))? }
        }
        Role::WindowChrome | Role::OmniBar | Role::Message if !has_window => {
            return Err(Rejection::invalid(format!(
                "at.role {} needs window or tab to locate its window",
                role.name()
            )));
        }
        Role::WindowChrome => Target::WindowChrome { subject: pane },
        Role::OmniBar => Target::OmniBar { subject: pane },
        Role::TerminalMatch => {
            if pane.is_some() {
                return Err(refuse("at.daemon or at.pane"));
            }
            Target::TerminalMatch { handle }
        }
        Role::Window => {
            if pane.is_some() {
                return Err(refuse("at.daemon or at.pane"));
            }
            if !has_window {
                return Err(Rejection::invalid("at.role window needs window"));
            }
            Target::Window
        }
        Role::Message => Target::Message(message_ref(at)?),
    };
    let placement = if role.is_container() {
        if at.side.is_some() || at.gap_pt.is_some() {
            return Err(Rejection::invalid(format!(
                "at.role {} is placed inside with at.position, not at.side or at.gap_pt",
                role.name()
            )));
        }
        let name = at.position.as_deref().ok_or_else(|| {
            Rejection::invalid(format!("at.role {} needs at.position", role.name()))
        })?;
        let position = Position::from_name(name)
            .ok_or_else(|| unknown("at.position", name, Position::ALL.map(Position::name)))?;
        let inset_pt = points("at.inset_pt", at.inset_pt.unwrap_or(0.0), MAX_INSET_PT)?;
        Placement::Inside { position, inset_pt }
    } else {
        if at.position.is_some() || at.inset_pt.is_some() {
            return Err(Rejection::invalid(format!(
                "at.role {} is placed beside with at.side, not at.position or at.inset_pt",
                role.name()
            )));
        }
        let side = match at.side.as_deref() {
            None => Side::Auto,
            Some(name) => Side::from_name(name)
                .ok_or_else(|| unknown("at.side", name, Side::ALL.map(Side::name)))?,
        };
        let gap_pt = points("at.gap_pt", at.gap_pt.unwrap_or(DEFAULT_GAP_PT), MAX_GAP_PT)?;
        Placement::Beside { side, gap_pt }
    };
    Ok(Anchor { target, placement })
}

fn pane_ref(at: &DraftAnchor) -> Result<Option<PaneRef>, Rejection> {
    let daemon = optional_ref("at.daemon", at.daemon.as_deref())?;
    let pane = optional_ref("at.pane", at.pane.as_deref())?;
    match (daemon, pane) {
        (Some(daemon), Some(pane)) => Ok(Some(PaneRef { daemon, pane })),
        (None, None) => Ok(None),
        _ => Err(Rejection::invalid("at.daemon and at.pane go together")),
    }
}

fn message_ref(at: &DraftAnchor) -> Result<MessageRef, Rejection> {
    if at.pane.is_some() {
        return Err(Rejection::invalid("at.role message takes no at.pane"));
    }
    let daemon = optional_ref("at.daemon", at.daemon.as_deref())?;
    let group = optional_ref("at.group", at.group.as_deref())?;
    match (daemon, group, at.number) {
        (Some(daemon), Some(group), Some(number)) if number > 0 => {
            Ok(MessageRef { daemon, group, number })
        }
        _ => Err(Rejection::invalid(
            "at.role message needs at.daemon, at.group and at.number, which is 1 or more",
        )),
    }
}

fn card(draft: &DraftCard) -> Result<Card, Rejection> {
    let title = line("card.title", draft.title.as_deref(), MAX_TITLE_CHARS)?;
    let status = line("card.status", draft.status.as_deref(), MAX_STATUS_CHARS)?;
    let tone = match draft.tone.as_deref() {
        None => Tone::Neutral,
        Some(name) => Tone::from_name(name)
            .ok_or_else(|| unknown("card.tone", name, Tone::ALL.map(Tone::name)))?,
    };
    let shortcut = match draft.shortcut.as_deref() {
        None => None,
        Some(action) if is_action_id(action) => Some(action.to_string()),
        Some(_) => {
            return Err(Rejection::invalid(
                "card.shortcut names an action id such as core.split_right",
            ));
        }
    };
    let body = match &draft.body {
        None => None,
        Some(body) => Some(match (&body.text, &body.markdown) {
            (Some(text), None) => Body::Text(block("card.body.text", text)?),
            (None, Some(markdown)) => Body::Markdown(block("card.body.markdown", markdown)?),
            _ => return Err(Rejection::invalid("card.body has exactly one of text and markdown")),
        }),
    };
    if title.is_none() && body.is_none() {
        return Err(Rejection::invalid("a card has a title or a body"));
    }
    if draft.actions.len() > MAX_ACTIONS {
        return Err(Rejection::invalid(format!("a card has at most {MAX_ACTIONS} actions")));
    }
    let actions = draft
        .actions
        .iter()
        .map(|button| {
            Ok(Button {
                id: id("card.actions[].id", &button.id)?,
                label: label("card.actions[].label", &button.label)?,
            })
        })
        .collect::<Result<Vec<_>, Rejection>>()?;
    distinct("card.actions", actions.iter().map(|button| button.id.as_str()))?;
    if draft.choices.len() > MAX_CHOICES {
        return Err(Rejection::invalid(format!("a card offers at most {MAX_CHOICES} choices")));
    }
    let choices = draft
        .choices
        .iter()
        .map(|choice| {
            Ok(Choice {
                id: id("card.choices[].id", &choice.id)?,
                label: label("card.choices[].label", &choice.label)?,
                recommended: choice.recommended,
            })
        })
        .collect::<Result<Vec<_>, Rejection>>()?;
    distinct("card.choices", choices.iter().map(|choice| choice.id.as_str()))?;
    if choices.iter().filter(|choice| choice.recommended).count() > 1 {
        return Err(Rejection::invalid("at most one choice is recommended"));
    }
    let composer = match &draft.composer {
        None => None,
        Some(composer) => Some(Composer {
            placeholder: line(
                "card.composer.placeholder",
                composer.placeholder.as_deref(),
                MAX_PLACEHOLDER_CHARS,
            )?,
            submit: match composer.submit.as_deref() {
                None => DEFAULT_SUBMIT_LABEL.to_string(),
                Some(submit) => label("card.composer.submit", submit)?,
            },
        }),
    };
    Ok(Card { title, tone, shortcut, body, actions, choices, composer, status })
}

fn check_scope(spec: &OverlaySpec, scope: Scope<'_>) -> Result<(), Rejection> {
    let target = &spec.anchor.target;
    let wrong = |why: String| Err(Rejection::new(RejectionCode::WrongScope, why));
    match scope {
        Scope::LinkRule if !matches!(target, Target::TerminalMatch { .. }) => {
            wrong("a link rule's preview attaches to terminal.match".to_string())
        }
        Scope::Workstation | Scope::Remote { .. }
            if matches!(target, Target::TerminalMatch { .. }) =>
        {
            wrong("only a workstation link rule attaches to terminal.match".to_string())
        }
        Scope::Remote { daemon } => match target {
            Target::Pane(pane)
            | Target::PaneHeader(pane)
            | Target::PaneBody(pane)
            | Target::SidebarRow(pane)
                if pane.daemon == daemon =>
            {
                Ok(())
            }
            Target::Pane(_)
            | Target::PaneHeader(_)
            | Target::PaneBody(_)
            | Target::SidebarRow(_) => {
                wrong(format!("a publisher on {daemon} names only its own panes"))
            }
            _ => wrong(format!(
                "a publisher on another machine attaches only to its own pane, pane.header, \
                 pane.body or sidebar.row, not {}",
                target.role().name()
            )),
        },
        Scope::Workstation | Scope::LinkRule => Ok(()),
    }
}

fn check_features(
    spec: &OverlaySpec,
    served: Features,
    code: RejectionCode,
    whom: &str,
) -> Result<(), Rejection> {
    let missing = served.missing(Features::required_by(spec));
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Rejection::new(code, format!("{whom} does not serve {}", missing.names())))
    }
}

fn check_size(spec: &OverlaySpec, limits: &Limits) -> Result<(), Rejection> {
    spec.card.as_ref().map_or(Ok(()), |card| check_card_size(card, limits.max_card_bytes))
}

fn check_card_size(card: &Card, max_card_bytes: usize) -> Result<(), Rejection> {
    let bytes = card.content_bytes();
    if bytes > max_card_bytes {
        return Err(Rejection::new(
            RejectionCode::Limit,
            format!("the card holds {bytes} bytes, past max_card_bytes {max_card_bytes}"),
        ));
    }
    Ok(())
}

fn unknown<const N: usize>(field: &str, name: &str, known: [&str; N]) -> Rejection {
    Rejection::invalid(format!("{field} {name:?} is not one of {}", known.join(", ")))
}

fn optional_ref(field: &str, value: Option<&str>) -> Result<Option<String>, Rejection> {
    match value {
        None => Ok(None),
        Some(value)
            if !value.is_empty()
                && value.len() <= MAX_REF_BYTES
                && !value.chars().any(|c| c.is_control() || c.is_whitespace()) =>
        {
            Ok(Some(value.to_string()))
        }
        Some(_) => Err(Rejection::invalid(format!(
            "{field} is 1 to {MAX_REF_BYTES} bytes with no spaces or control characters"
        ))),
    }
}

fn points(field: &str, value: f64, most: f64) -> Result<f64, Rejection> {
    if value.is_finite() && (0.0..=most).contains(&value) {
        Ok(value)
    } else {
        Err(Rejection::invalid(format!("{field} is 0 to {most} points")))
    }
}

fn id(field: &str, value: &str) -> Result<String, Rejection> {
    let well_formed = !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if well_formed {
        Ok(value.to_string())
    } else {
        Err(Rejection::invalid(format!(
            "{field} is 1 to {MAX_ID_BYTES} ASCII letters, digits, '-', '_' and '.'"
        )))
    }
}

fn label(field: &str, value: &str) -> Result<String, Rejection> {
    line(field, Some(value), MAX_LABEL_CHARS)?
        .ok_or_else(|| Rejection::invalid(format!("{field} is required")))
}

/// One line of at most `most` characters, with no control characters and not blank.
fn line(field: &str, value: Option<&str>, most: usize) -> Result<Option<String>, Rejection> {
    match value {
        None => Ok(None),
        Some(value)
            if !value.trim().is_empty()
                && value.chars().count() <= most
                && !value.chars().any(char::is_control) =>
        {
            Ok(Some(value.to_string()))
        }
        Some(_) => Err(Rejection::invalid(format!(
            "{field} is one nonblank line of at most {most} characters"
        ))),
    }
}

/// Text that may span lines: no control characters but newlines and tabs, and not blank. Its
/// length is bounded by `max_card_bytes`.
fn block(field: &str, value: &str) -> Result<String, Rejection> {
    let clean = value.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    if clean && !value.trim().is_empty() {
        Ok(value.to_string())
    } else {
        Err(Rejection::invalid(format!(
            "{field} is nonblank, with no control characters but newlines and tabs"
        )))
    }
}

fn distinct<'a>(field: &str, ids: impl Iterator<Item = &'a str>) -> Result<(), Rejection> {
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        if !seen.insert(id) {
            return Err(Rejection::invalid(format!("{field} repeats the id {id:?}")));
        }
    }
    Ok(())
}

fn is_action_id(value: &str) -> bool {
    value.len() <= MAX_SHORTCUT_BYTES
        && value.split('.').count() >= 2
        && value.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        })
}

#[cfg(test)]
mod tests;
