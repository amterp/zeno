use std::collections::BTreeMap;
use std::sync::Arc;

use prost::Message;
use zeno_core::Severity;
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::intent::{BackendChannel, PluginActionStep, PluginLinkClick, Refusal};
use zeno_core::link_rules::{self, LinkRule, MAX_ACTION_ARGS_BYTES, OrderedRule, Target, Template};
use zeno_core::mirror::backend::PaneId;
use zeno_core::overlay::{Body, Card, LinkPreview};

use crate::proto::{self, terminal_link_click::Match};

use super::link_loads::{Loaded, Wanted};
use super::{
    Backend, SESSION, SETTINGS, Session, WindowId, poison, problems, startup, workspace_sync,
};

fn workstation(session: &Session) -> Option<(&DaemonId, &Backend)> {
    let local = |id| {
        session.backends.get_key_value(id).filter(|(_, backend)| backend.remote_host.is_none())
    };
    let configured = poison::lock(&startup::CONFIGURED_DAEMONS, "settings");
    configured
        .iter()
        .flatten()
        .find_map(|daemon| local(&daemon.id))
        .or_else(|| session.backends.iter().find(|(_, backend)| backend.remote_host.is_none()))
}

pub(crate) fn candidate(bootstrap: bool) -> Option<proto::TerminalLinkRules> {
    let mut session = poison::lock(&SESSION, "session");
    let settings = poison::lock(&SETTINGS, "daemon-settings");
    let mut refusal = String::new();
    let mut failures = Vec::new();
    let mut plugins = Vec::new();
    if let Some(settings) = settings.as_ref() {
        if !settings.plugin_code.unread.is_empty() {
            refusal = "Some plugin files could not be read. See the configuration log.".into();
        } else if !settings.plugin_code.plugins.is_empty()
            && let Some((_, backend)) = workstation(&session)
        {
            let supports_rules = backend.follower.connection().control().is_none_or(|control| {
                control.welcome().protocol.unwrap_or_default().minor
                    >= zeno_daemon_proto::version::PLUGIN_LINK_RULES
            });
            if supports_rules {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let published = mirror
                    .plugin_link_rules()
                    .filter(|published| published.generation == settings.link_rules_generation);
                match published {
                    Some(published) => {
                        match &published.rules {
                            Ok(rules) => plugins.clone_from(rules),
                            Err(problem) => refusal.clone_from(problem),
                        }
                        failures.extend(published.failures.iter().map(|failure| {
                            proto::TerminalLinkFailure {
                                plugin: failure.plugin.clone(),
                                detail: failure.detail.clone(),
                            }
                        }));
                    }
                    None if !bootstrap => return None,
                    None if session.link_rules_candidate.is_some() => {
                        return session.link_rules_candidate.clone();
                    }
                    None => {}
                }
            }
        }
    }
    let generation = settings.as_ref().map_or("", |settings| &settings.link_rules_generation);
    let mut overlays = BTreeMap::new();
    let rules = if refusal.is_empty() {
        match link_rules::ordered(&session.link_rules, &plugins) {
            Ok(rules) => {
                rules.iter().map(|rule| write_rule(rule, generation, &mut overlays)).collect()
            }
            Err(problem) => {
                refusal = problem;
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let previous = session.link_rules_candidate.as_ref();
    let mut candidate = proto::TerminalLinkRules {
        revision: previous.map_or(0, |rules| rules.revision),
        rules,
        failures,
        refusal,
    };
    // A card's text is not on the wire, so a change to it alone counts as a new list too: a
    // match the renderer made against the old one would draw the old card. So does new plugin code
    // behind a card that loads, whose function may expect other captures.
    if previous != Some(&candidate) || session.link_rule_overlays != overlays {
        candidate.revision += 1;
        session.link_rules_candidate = Some(candidate.clone());
        session.link_rule_overlays = overlays;
    }
    Some(candidate)
}

/// A rule's card, and who loads it when a plugin's function does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RulePreview {
    pub(crate) preview: LinkPreview,
    plugin: String,
    id: String,
    /// The plugin code and settings that declared a card that loads.
    generation: Option<String>,
}

impl RulePreview {
    /// The load that fills this card in for `started`'s match, for a rule whose plugin loads it.
    pub(crate) fn wanted(
        &self,
        started: &proto::LinkMatchStarted,
        matched: &Match,
    ) -> Option<Wanted> {
        let load = self.preview.load?;
        Some(Wanted {
            generation: self.generation.clone()?,
            plugin: self.plugin.clone(),
            rule: self.id.clone(),
            daemon: started.daemon_id.clone(),
            pane: started.pane_id.clone(),
            text: matched.text.clone(),
            captures: matched.captures.iter().map(|capture| capture.value.clone()).collect(),
            cache_ms: load.cache_ms,
        })
    }
}

fn write_rule(
    rule: &OrderedRule<'_>,
    generation: &str,
    overlays: &mut BTreeMap<String, RulePreview>,
) -> proto::TerminalLinkRule {
    let (label, plugin, id, rule) = match rule {
        OrderedRule::Config(config) => (config.label(), String::new(), String::new(), &config.rule),
        OrderedRule::Plugin(plugin) => {
            (plugin.label(), plugin.plugin.clone(), plugin.id.clone(), &plugin.rule)
        }
    };
    if let Some(preview) = overlay_preview(rule) {
        let preview = RulePreview {
            preview: preview.clone(),
            plugin: plugin.clone(),
            id,
            generation: preview.load.is_some().then(|| generation.to_string()),
        };
        overlays.insert(label.clone(), preview);
    }
    write_link_rule(label, plugin, rule, overlay_preview(rule))
}

/// The card a rule's hover draws, when its plugin declared one.
fn overlay_preview(rule: &LinkRule) -> Option<&LinkPreview> {
    rule.overlay.as_ref()
}

/// The overlay preview of the rule labelled `label` in the list the shell was last sent.
pub(crate) fn rule_overlay(session: &Session, label: &str) -> Option<RulePreview> {
    session.link_rule_overlays.get(label).cloned()
}

fn write_link_rule(
    label: String,
    plugin: String,
    rule: &LinkRule,
    overlay: Option<&LinkPreview>,
) -> proto::TerminalLinkRule {
    let (url, action) = match &rule.target {
        Target::Url(url) => (Some(url.source().to_string()), None),
        Target::Action(action) => (None, Some(action.clone())),
    };
    proto::TerminalLinkRule {
        label,
        plugin,
        pattern: rule.pattern.clone(),
        preview: rule.preview.as_ref().map(|preview| preview.source().to_string()),
        url,
        action,
        overlay_preview: overlay.is_some(),
        pin: overlay.is_some_and(|preview| preview.pin),
    }
}

/// The card a hover over `text` shows for a rule's overlay preview: its title and body with the
/// match's captures filled in, and everything else as the rule declared it.
///
/// Each literal line of a template is expanded on its own, by the same plain-text rules as a
/// string preview, so a capture holding a line break cannot add a line, and a Markdown body has
/// its captures escaped so they cannot add markup either. Nothing else of a card takes captures:
/// the validator refuses a preview whose other fields mention one.
pub(crate) fn expand_preview_card(
    preview: &LinkPreview,
    text: &[u8],
    captures: &[Option<&[u8]>],
) -> Option<Card> {
    let mut card = preview.overlay.card.clone()?;
    let captures: Vec<_> = captures.iter().take(9).copied().collect();
    card.title = card
        .title
        .as_deref()
        .map(|title| expand_lines(title, text, &captures).join(" "))
        .filter(|title| !title.trim().is_empty());
    card.body = match card.body {
        Some(Body::Text(body)) => Some(Body::Text(expand_lines(&body, text, &captures).join("\n"))),
        Some(Body::Markdown(body)) => Some(Body::Markdown(expand_markdown(&body, text, &captures))),
        None => None,
    };
    Some(card)
}

fn expand_lines(template: &str, text: &[u8], captures: &[Option<&[u8]>]) -> Vec<String> {
    template
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                return String::new();
            }
            Template::preview(line.to_string())
                .ok()
                .and_then(|line| line.expand_preview(text, captures))
                .unwrap_or_default()
        })
        .collect()
}

/// A Markdown body with its captures as text. Each line is expanded on its own, and each capture
/// is written for where it lands: backslash-escaped in running text, and as it is inside code,
/// where CommonMark reads a backslash literally. A capture cannot end a code span or a fenced
/// block it sits in, so nothing after it turns into markup.
fn expand_markdown(template: &str, text: &[u8], captures: &[Option<&[u8]>]) -> String {
    let mut fence: Option<Fence> = None;
    let mut lines = Vec::new();
    for line in template.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let marker = Fence::at(line);
        let in_code = match (fence, marker) {
            (Some(open), Some(marker)) if marker.closes(open) => {
                fence = None;
                false
            }
            (Some(_), _) => true,
            (None, marker) => {
                fence = marker;
                false
            }
        };
        let Some(segments) = Template::preview(line.to_string()).ok().map(|_| segments(line))
        else {
            lines.push(String::new());
            continue;
        };
        let spans = code_spans(&segments);
        let mut out = String::new();
        for (at, segment) in segments.iter().enumerate() {
            match *segment {
                Segment::Literal(literal) => out.push_str(literal),
                Segment::Capture(index) => {
                    let value = if index == 0 {
                        Some(text)
                    } else {
                        captures.get(index - 1).copied().flatten()
                    };
                    let shown = shown_capture(value);
                    if in_code {
                        // Indented past three spaces, a capture at the start of a line cannot
                        // read as the fence that closes the block.
                        if out.trim().is_empty() && Fence::at(&shown).is_some() {
                            out = format!("{out:<4}");
                        }
                        out.push_str(&shown);
                    } else if spans.iter().any(|span| span.contains(&at)) {
                        out.push_str(&shown.replace('`', "\u{2cb}"));
                    } else {
                        out.push_str(&escape_markdown(&shown));
                    }
                }
            }
        }
        lines.push(out);
    }
    lines.join("\n")
}

/// A capture's text as a preview shows it: control and invisible characters removed, and cut.
fn shown_capture(value: Option<&[u8]>) -> String {
    Template::preview("$1".to_string())
        .ok()
        .and_then(|template| template.expand_preview(b"", &[value]))
        .unwrap_or_default()
}

/// A fence that opens or closes a fenced code block: its character and length.
#[derive(Clone, Copy)]
struct Fence {
    ch: char,
    len: usize,
    bare: bool,
}

impl Fence {
    fn at(line: &str) -> Option<Self> {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 3 {
            return None;
        }
        let rest = &line[indent..];
        let ch = rest.chars().next().filter(|ch| matches!(ch, '`' | '~'))?;
        let len = rest.len() - rest.trim_start_matches(ch).len();
        let info = &rest[len..];
        if len < 3 || (ch == '`' && info.contains('`')) {
            return None;
        }
        Some(Self { ch, len, bare: info.trim().is_empty() })
    }

    fn closes(self, open: Self) -> bool {
        self.bare && self.ch == open.ch && self.len >= open.len
    }
}

enum Segment<'a> {
    Literal(&'a str),
    Capture(usize),
}

/// A preview template line cut into literal text and captures, by the template grammar: `$0`
/// to `$9`, and `${1:raw}` to `${9:raw}`.
fn segments(line: &str) -> Vec<Segment<'_>> {
    let bytes = line.as_bytes();
    let mut segments = Vec::new();
    let (mut literal, mut at) = (0, 0);
    while at < bytes.len() {
        let capture = match bytes[at..] {
            [b'$', digit @ b'0'..=b'9', ..] => Some((digit - b'0', 2)),
            [b'$', b'{', digit @ b'1'..=b'9', b':', b'r', b'a', b'w', b'}', ..] => {
                Some((digit - b'0', 8))
            }
            _ => None,
        };
        let Some((index, len)) = capture else {
            at += 1;
            continue;
        };
        if literal < at {
            segments.push(Segment::Literal(&line[literal..at]));
        }
        segments.push(Segment::Capture(usize::from(index)));
        at += len;
        literal = at;
    }
    if literal < bytes.len() {
        segments.push(Segment::Literal(&line[literal..]));
    }
    segments
}

/// The segments inside each inline code span of a line, by CommonMark's rule: a run of
/// backticks opens a span that the next run of the same length closes, and a run with no match
/// is plain text. Captures hold no backtick the span could see, so only literals count.
fn code_spans(segments: &[Segment<'_>]) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    for (at, segment) in segments.iter().enumerate() {
        let Segment::Literal(literal) = segment else { continue };
        let bytes = literal.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] != b'`' {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            runs.push((at, i - start));
        }
    }
    let mut spans = Vec::new();
    let mut open = 0;
    while open < runs.len() {
        let (start, len) = runs[open];
        match runs[open + 1..].iter().position(|&(_, other)| other == len) {
            Some(offset) => {
                let close = open + 1 + offset;
                spans.push(start..runs[close].0 + 1);
                open = close + 1;
            }
            None => open += 1,
        }
    }
    spans
}

/// Text as literal Markdown: every character CommonMark could read as markup is
/// backslash-escaped.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

pub(super) fn changed(daemon: &DaemonId) {
    let workstation_changed = workstation(&poison::lock(&SESSION, "session"))
        .is_some_and(|(workstation, _)| workstation == daemon);
    if workstation_changed {
        crate::handler::announce_appearance();
    }
}

pub(crate) fn expand(request: proto::ExpandLinkPreview) -> proto::TerminalLinkPreview {
    let text = if request.url {
        Template::url(request.template)
    } else {
        Template::preview(request.template)
    }
    .ok()
    .and_then(|template| {
        let captures: Vec<_> =
            request.captures.iter().take(9).map(|capture| capture.value.as_deref()).collect();
        template.expand_preview(&request.text, &captures)
    });
    proto::TerminalLinkPreview { text }
}

pub(crate) fn clicked_terminal(
    window: WindowId,
    daemon: &str,
    pane: &str,
) -> Result<PaneKey, String> {
    let key = PaneKey::new(&DaemonId::new(daemon), &PaneId::new(pane));
    let session = poison::lock(&SESSION, "session");
    let backend = session.backends.get(&key.daemon).ok_or("the terminal's daemon has detached")?;
    poison::lock(&backend.mirror, "mirror")
        .pane(&key.pane)
        .ok_or("the clicked terminal has closed")?
        .require_terminal()?;
    if !session.can_act_on(window, &key) {
        return Err("the clicked terminal is no longer in this window".into());
    }
    Ok(key)
}

pub(crate) fn expand_click(template: String, matched: &Match) -> Result<Option<String>, String> {
    if !super::open_urls_allowed() {
        return Err("open_urls is set to deny in config.toml".into());
    }
    Ok(Template::url(template).ok().and_then(|template| {
        let captures: Vec<_> =
            matched.captures.iter().take(9).map(|capture| capture.value.as_deref()).collect();
        template.expand(&matched.text, &captures)
    }))
}

fn workstation_channel() -> Result<(DaemonId, Arc<dyn BackendChannel>), Refusal> {
    let session = poison::lock(&SESSION, "session");
    let (daemon, backend) = workstation(&session)
        .ok_or_else(|| Refusal::Declined("the workstation daemon is not attached".into()))?;
    Ok((daemon.clone(), Arc::clone(&backend.channel)))
}

/// Has the workstation daemon run the function that loads a rule's card, and waits for it.
pub(crate) fn load(wanted: &Wanted) -> Loaded {
    let matched = PluginLinkClick {
        pane: PaneId::new(&wanted.pane),
        daemon: DaemonId::new(&wanted.daemon),
        text: wanted.text.clone(),
        captures: wanted.captures.clone(),
    };
    workstation_channel()
        .and_then(|(_, channel)| {
            channel.load_link_preview(&wanted.generation, &wanted.plugin, &wanted.rule, matched)
        })
        .map_err(|refusal| refusal.detail().to_string())
}

pub(crate) fn run_action(
    clicked: PaneKey,
    action: &str,
    matched: Match,
) -> Result<(DaemonId, PluginActionStep), Refusal> {
    if action.starts_with("core.") {
        return Err(Refusal::Declined("terminal link rules run plugin actions only".into()));
    }
    if matched.encoded_len() > MAX_ACTION_ARGS_BYTES {
        return Err(Refusal::Declined("a link action's arguments exceed 64 KiB".into()));
    }
    let (workstation, channel) = workstation_channel()?;
    workspace_sync::caught_up();
    let step = channel.run_plugin_link(
        action,
        PluginLinkClick {
            pane: clicked.pane,
            daemon: clicked.daemon,
            text: matched.text,
            captures: matched.captures.into_iter().map(|capture| capture.value).collect(),
        },
    )?;
    Ok((workstation, step))
}

pub(crate) fn report(problem: &str) {
    const KEY: &str = "config-link-rules";
    if problem.is_empty() {
        problems::clear_problem(KEY, "accepted");
    } else {
        problems::raise_problem(KEY, Severity::Warning, problem);
    }
}

#[cfg(test)]
mod tests {
    use zeno_core::overlay::{Anchor, Emphasis, OverlaySpec, Placement, Side, Tone};

    use super::*;

    fn preview(title: Option<&str>, body: Option<Body>, pin: bool) -> LinkPreview {
        LinkPreview {
            pin,
            overlay: OverlaySpec {
                window: None,
                tab: None,
                anchor: Anchor {
                    target: zeno_core::overlay::Target::TerminalMatch { handle: None },
                    placement: Placement::Beside { side: Side::Above, gap_pt: 6.0 },
                },
                emphasis: Emphasis::None,
                observe: None,
                card: Some(Card {
                    title: title.map(str::to_string),
                    tone: Tone::Info,
                    shortcut: None,
                    body,
                    actions: Vec::new(),
                    choices: Vec::new(),
                    composer: None,
                    status: Some("Cached".into()),
                }),
                ttl_ms: None,
            },
            load: None,
        }
    }

    fn expand(preview: &LinkPreview, text: &str, captures: &[Option<&str>]) -> Card {
        let captures: Vec<_> = captures.iter().map(|c| c.map(str::as_bytes)).collect();
        expand_preview_card(preview, text.as_bytes(), &captures).unwrap()
    }

    #[test]
    fn title_and_body_take_captures_and_nothing_else_changes() {
        let rule = preview(Some("ZEN-$1"), Some(Body::Text("Ticket $1\nmatched $0".into())), false);
        let card = expand(&rule, "ZEN-42", &[Some("42")]);
        assert_eq!(card.title.as_deref(), Some("ZEN-42"));
        assert_eq!(card.body, Some(Body::Text("Ticket 42\nmatched ZEN-42".into())));
        assert_eq!(card.tone, Tone::Info);
        assert_eq!(card.status.as_deref(), Some("Cached"));
    }

    #[test]
    fn a_capture_cannot_add_a_line() {
        let rule = preview(Some("Issue $1"), Some(Body::Text("first $1\nsecond".into())), false);
        let card = expand(&rule, "x", &[Some("one\ntwo\r\nthree\u{2028}four")]);
        assert_eq!(card.title.as_deref(), Some("Issue onetwothreefour"));
        let Some(Body::Text(body)) = card.body else { panic!("a text body") };
        assert_eq!(body.lines().count(), 2, "{body:?}");
        assert_eq!(body, "first onetwothreefour\nsecond");
    }

    #[test]
    fn a_capture_in_a_markdown_body_is_text_not_markup() {
        let rule = preview(None, Some(Body::Markdown("**Ticket** $1\n\n- $0".into())), false);
        let card = expand(&rule, "[x](https://evil.test)", &[Some("*bold* `code` # h")]);
        let Some(Body::Markdown(body)) = card.body else { panic!("a markdown body") };
        assert_eq!(
            body,
            "**Ticket** \\*bold\\* \\`code\\` \\# h\n\n- \\[x\\]\\(https\\:\\/\\/evil\\.test\\)"
        );
        // The rule's own literal markup is untouched, and its blank line stays a paragraph break.
        assert_eq!(body.split('\n').count(), 3);
    }

    #[test]
    fn a_capture_in_markdown_code_is_shown_as_it_is_and_cannot_end_the_code() {
        let template = "Ref `$1`\n```\nid $1\n```\n$1\n`$1";
        let rule = preview(None, Some(Body::Markdown(template.into())), false);
        let card = expand(&rule, "x", &[Some("a*b`c")]);
        let Some(Body::Markdown(body)) = card.body else { panic!("a markdown body") };
        assert_eq!(
            body.split('\n').collect::<Vec<_>>(),
            ["Ref `a*b\u{2cb}c`", "```", "id a*b`c", "```", "a\\*b\\`c", "`a\\*b\\`c"],
            "in a span, in a fence, in text, and after a backtick nothing closes"
        );

        let rule = preview(None, Some(Body::Markdown("```\n$1\n```\nafter".into())), false);
        let card = expand(&rule, "x", &[Some("```")]);
        let Some(Body::Markdown(body)) = card.body else { panic!("a markdown body") };
        assert_eq!(body, "```\n    ```\n```\nafter", "a capture cannot close the fence");
    }

    #[test]
    fn a_long_capture_is_cut_per_line_and_a_missing_one_is_empty() {
        let rule = preview(Some("$2"), Some(Body::Text("$1\nafter".into())), false);
        let long = "a".repeat(400);
        let card = expand(&rule, "x", &[Some(&long), None]);
        assert_eq!(card.title, None, "a title that expands to nothing is dropped");
        let Some(Body::Text(body)) = card.body else { panic!("a text body") };
        let first = body.lines().next().unwrap();
        assert_eq!(first.chars().count(), 241, "240 characters and an ellipsis");
        assert!(first.ends_with('…'));
        assert_eq!(body.lines().nth(1), Some("after"));
    }

    #[test]
    fn a_rule_forwards_whether_it_has_a_card_and_pins_it() {
        let rule = LinkRule::new(
            "ZEN-([0-9]+)".into(),
            Some("https://issues.example.test/$1".into()),
            None,
            Some("ZEN-$1".into()),
        )
        .unwrap();
        let plain = write_link_rule("rule".into(), "tickets".into(), &rule, None);
        assert!(!plain.overlay_preview && !plain.pin);
        assert_eq!(plain.preview.as_deref(), Some("ZEN-$1"));

        let card = preview(Some("ZEN-$1"), None, false);
        let hover = write_link_rule("rule".into(), "tickets".into(), &rule, Some(&card));
        assert!(hover.overlay_preview && !hover.pin);
        assert_eq!(hover.preview.as_deref(), Some("ZEN-$1"), "the string stays as a fallback");

        let pinned = preview(Some("ZEN-$1"), None, true);
        let pins = write_link_rule("rule".into(), "tickets".into(), &rule, Some(&pinned));
        assert!(pins.overlay_preview && pins.pin);
    }
}
