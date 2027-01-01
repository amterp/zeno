//! Build the page a shell draws in a canvas and state the rules it must enforce.

use std::fmt;
use std::ops::Range;
use std::str::{Utf8Error, from_utf8};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};

use crate::mirror::PaneId;
use crate::open_url;

pub const MAX_BODY: usize = 12 << 20;
const MAX_TITLE: usize = 256;

pub fn terminal_refusal(name: &str) -> String {
    format!("pane {name} is a canvas")
}

pub fn validate_title(title: &str) -> Result<(), &'static str> {
    if title.len() > MAX_TITLE || title.chars().any(char::is_control) {
        Err("a canvas title is at most 256 bytes and contains no control characters")
    } else {
        Ok(())
    }
}

mod highlight;
mod image;

const MARKDOWN_STYLE: &str = include_str!("canvas/markdown.css");
const IMAGE_STYLE: &str = include_str!("canvas/image.css");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasKind {
    Unknown,
    Markdown,
    Html,
    Image,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasInfo {
    pub revision: u64,
    pub kind: CanvasKind,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasMetadata {
    pub info: CanvasInfo,
    pub bytes: u64,
    pub opened_by: Option<PaneId>,
    /// As [`CanvasDocument::daemon`].
    pub daemon: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CanvasDocument {
    pub kind: CanvasDocumentKind,
    pub bytes: Vec<u8>,
    pub title: String,
    /// The identity of the daemon whose machine a URL's loopback address means, or empty for the
    /// canvas's own.
    pub daemon: String,
}

impl CanvasDocument {
    pub fn from_parts(
        kind: CanvasKind,
        bytes: Vec<u8>,
        title: String,
        media_type: &str,
        daemon: String,
    ) -> Result<Self, String> {
        validate_machine(kind, &daemon)?;
        let kind = match kind {
            CanvasKind::Markdown if media_type.is_empty() => CanvasDocumentKind::Markdown,
            CanvasKind::Html if media_type.is_empty() => CanvasDocumentKind::Html,
            CanvasKind::Url if media_type.is_empty() => {
                validate_url(&bytes)?;
                CanvasDocumentKind::Url
            }
            CanvasKind::Markdown | CanvasKind::Html | CanvasKind::Url => {
                return Err("a Markdown, HTML or URL canvas has no image type".to_string());
            }
            CanvasKind::Image => CanvasDocumentKind::Image(
                CanvasImageType::from_media_type(media_type)
                    .ok_or("a canvas image needs a supported media type")?,
            ),
            CanvasKind::Unknown => return Err("a canvas document needs a kind".to_string()),
        };
        Ok(Self { kind, bytes, title, daemon })
    }
}

/// Checks the daemon a document names for its address.
pub fn validate_machine(kind: CanvasKind, daemon: &str) -> Result<(), String> {
    if daemon.is_empty() {
        return Ok(());
    }
    if kind != CanvasKind::Url {
        return Err("only a URL canvas's document names the machine of its address".to_string());
    }
    if daemon.len() > MAX_TITLE || daemon.chars().any(char::is_control) {
        return Err("the machine of a canvas's address is a daemon's identity".to_string());
    }
    Ok(())
}

/// The URL a URL canvas's body holds, or why the body is not one a canvas loads. The refusal
/// never repeats the body: a URL can carry a token.
pub fn validate_url(body: &[u8]) -> Result<open_url::ValidUrl, String> {
    let refused = |why: &str| format!("a URL canvas takes an http:// or https:// URL: {why}");
    let text = from_utf8(body).map_err(|_| refused("its body is not UTF-8"))?;
    open_url::validate_for(open_url::Opener::Unnamed, text).map_err(|why| refused(&why))
}

pub fn opened_by<T>(
    from: &str,
    candidates: impl IntoIterator<Item = (T, String, Option<String>)>,
) -> Result<T, String> {
    let mut matches = Vec::new();
    let mut others = Vec::new();
    for (pane, name, opened_by) in candidates {
        if !from.is_empty() && opened_by.as_deref() == Some(from) {
            matches.push((pane, name));
        } else {
            others.push(name);
        }
    }
    if matches.len() == 1 {
        return Ok(matches.pop().expect("the only match").0);
    }
    let reason = if from.is_empty() {
        "this command has no opening pane".to_string()
    } else if matches.is_empty() {
        format!("pane {from} has no open canvas")
    } else {
        format!("pane {from} opened multiple canvases")
    };
    let mut names = if matches.is_empty() {
        others
    } else {
        matches.into_iter().map(|(_, name)| name).collect()
    };
    names.sort_unstable();
    if names.is_empty() {
        Err(format!("{reason}. Use --pane to name a canvas"))
    } else {
        Err(format!("{reason}. Use --pane with one of: {}", names.join(", ")))
    }
}

impl fmt::Debug for CanvasDocument {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CanvasDocument")
            .field("kind", &self.kind)
            .field("byte_count", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasRead {
    pub revision: u64,
    pub document: CanvasDocument,
    /// What a window said of this revision's page. `None` when none has reported on it.
    pub script_errors: Option<ScriptErrors>,
}

/// What went wrong in the scripts of an HTML canvas's page, oldest first.
///
/// Every string here was chosen by the page, a document a model wrote: it is drawn as plain
/// text and nothing acts on it. [`ScriptErrors::held`] is the bound on how much of it is kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptErrors {
    pub errors: Vec<ScriptError>,
    /// The page had more errors than `errors` holds.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptError {
    pub kind: ScriptErrorKind,
    pub message: String,
    /// Where in `source`, counted from 1, or 0 when the web view did not say.
    pub line: u32,
    pub column: u32,
    /// The script's URL, or empty for the canvas's own document.
    pub source: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptErrorKind {
    /// A script that did not parse, and so never ran.
    Parse,
    /// An exception no script caught.
    Exception,
    /// A rejected Promise nothing handled.
    Rejection,
    /// A `<script src>` that did not load.
    Load,
}

impl ScriptErrors {
    pub const MOST_ERRORS: usize = 20;
    pub const MOST_MESSAGE_BYTES: usize = 1024;
    pub const MOST_SOURCE_BYTES: usize = 2048;

    /// The same errors within what is kept of a page's: each string cut to its limit, an error
    /// that repeats an earlier one dropped, and the first [`Self::MOST_ERRORS`] of what is left.
    #[must_use]
    pub fn held(self) -> Self {
        let mut truncated = self.truncated;
        let mut errors: Vec<ScriptError> = Vec::new();
        for mut error in self.errors {
            cut(&mut error.message, Self::MOST_MESSAGE_BYTES);
            cut(&mut error.source, Self::MOST_SOURCE_BYTES);
            if errors.contains(&error) {
                continue;
            }
            if errors.len() == Self::MOST_ERRORS {
                truncated = true;
                break;
            }
            errors.push(error);
        }
        Self { errors, truncated }
    }
}

/// Shortens `text` to at most `most_bytes`, at a character's edge.
fn cut(text: &mut String, most_bytes: usize) {
    if text.len() > most_bytes {
        let end = (0..=most_bytes).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0);
        text.truncate(end);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasDocumentKind {
    Markdown,
    Html,
    Image(CanvasImageType),
    /// The body is the URL of a page on the web, which the shell loads itself.
    Url,
}

impl From<CanvasDocumentKind> for CanvasKind {
    fn from(kind: CanvasDocumentKind) -> Self {
        match kind {
            CanvasDocumentKind::Markdown => Self::Markdown,
            CanvasDocumentKind::Html => Self::Html,
            CanvasDocumentKind::Image(_) => Self::Image,
            CanvasDocumentKind::Url => Self::Url,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasImageType {
    Png,
    Jpeg,
    Gif,
    Webp,
    Svg,
}

impl CanvasImageType {
    pub fn from_media_type(media_type: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.media_type() == media_type)
    }

    const ALL: [Self; 5] = [Self::Png, Self::Jpeg, Self::Gif, Self::Webp, Self::Svg];

    pub fn detect(bytes: &[u8]) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.matches(bytes))
    }

    pub fn matches(self, bytes: &[u8]) -> bool {
        image::matches(self, bytes)
    }

    pub fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Svg => "image/svg+xml",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasPage {
    /// The page to draw. Empty when `url` names the page instead.
    pub html: String,
    /// For a URL canvas allowed to load: where the shell's web view goes.
    pub url: Option<String>,
    pub policy: CanvasPolicy,
}

/// The largest PNG a screenshot may be: what fits in one answer under the 16 MiB frame
/// ceiling with room to spare.
pub const MAX_SCREENSHOT_BYTES: usize = 15 << 20;

/// Why `png` cannot be handed back as a screenshot, if it cannot.
pub fn check_screenshot(png: &[u8]) -> Result<(), String> {
    if png.is_empty() {
        return Err("the window sent an empty picture".into());
    }
    if png.len() > MAX_SCREENSHOT_BYTES {
        return Err(format!(
            "the picture is {} bytes, past the {MAX_SCREENSHOT_BYTES}-byte limit for a \
             screenshot; make the pane or window pictured smaller, or picture a long page a view \
             at a time, and ask again",
            png.len()
        ));
    }
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("the window sent a picture that is not PNG data".into());
    }
    Ok(())
}

/// Where a scroll takes a canvas's page.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasScroll {
    /// From the top. Past the end means the end.
    YCssPx(f64),
    /// The first element this CSS selector matches goes to the top of the view.
    Selector(String),
    /// Views to move down, or up when negative.
    Pages(f64),
}

impl CanvasScroll {
    /// Reads the two ways a caller says where to scroll, of which it gives exactly one.
    pub fn parse(to: &str, by_pages: Option<f64>) -> Result<Self, String> {
        let to = to.trim();
        match (to, by_pages) {
            ("", None) => {
                Err("say where to scroll: to a place, or by a number of pages".to_string())
            }
            ("", Some(pages)) if pages.is_finite() && pages != 0.0 => Ok(Self::Pages(pages)),
            ("", Some(pages)) => {
                Err(format!("a canvas scrolls by a number of pages other than 0, not {pages}"))
            }
            (_, Some(_)) => Err("scroll to a place or by a number of pages, not both".to_string()),
            ("top", None) => Ok(Self::YCssPx(0.0)),
            ("bottom", None) => Ok(Self::YCssPx(f64::MAX)),
            (to, None) => match to.parse::<f64>() {
                Ok(y) if y < 0.0 => Err(format!(
                    "{to} is above the top of the page; scroll up by a negative number of pages"
                )),
                Ok(y) if y.is_finite() => Ok(Self::YCssPx(y)),
                _ => Ok(Self::Selector(to.to_string())),
            },
        }
    }
}

pub const MAX_EVENT_NAME_BYTES: usize = 128;
pub const MAX_EVENT_DATA_BYTES: usize = 64 * 1024;

pub fn validate_event(name: &str, data_json: &str) -> Result<serde_json::Value, &'static str> {
    if name.is_empty() || name.len() > MAX_EVENT_NAME_BYTES {
        return Err("a canvas event name must be 1 to 128 bytes");
    }
    if data_json.len() > MAX_EVENT_DATA_BYTES {
        return Err("a canvas event's JSON data is at most 64 KiB");
    }
    serde_json::from_str(data_json).map_err(|_| "a canvas event needs a valid JSON value")
}

/// What a shell must enforce on the page it draws. Each field is a permission, and a shell that
/// cannot enforce one that is false refuses to show the page.
///
/// Popups stay off under every policy, and a link opens externally only when the person
/// clicks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent permissions, one each")]
pub struct CanvasPolicy {
    /// The URL schemes the page may load from while `allow_network` is false. Install the
    /// rules before showing the page and refuse to load it if that fails.
    pub load_schemes: &'static [&'static str],
    pub scripts_enabled: bool,
    pub external_link_schemes: &'static [&'static str],
    /// Whether the page may load from and connect to anything. While false, only
    /// `load_schemes` load, and forms, dropped files and JavaScript dialogs stay disabled.
    pub allow_network: bool,
    /// Run the page only under the platform's strictest web content mode (WebKit's Lockdown
    /// Mode), and keep its scripts off if that mode cannot be set: the load rules do not
    /// cover WebRTC, and that mode removes it.
    pub lockdown_mode: bool,
    /// Whether the page is given `window.zeno`.
    pub bridge_enabled: bool,
    /// Whether the page may replace itself by navigating its main frame.
    pub allow_navigation: bool,
    /// Whether what the page stores outlives the page.
    pub persistent_store: bool,
}

impl CanvasPolicy {
    /// An HTML document gets what `mode` allows. A Markdown or image page is one Zeno
    /// builds, often from a file nobody vetted, and gets nothing under any mode. A URL is a
    /// page from the web: it loads only under `Unrestricted`, where it navigates and keeps
    /// what it stores, and under any other mode Zeno draws a refusal in its place, which
    /// gets nothing.
    pub const fn for_document(kind: CanvasDocumentKind, mode: CanvasPolicyMode) -> Self {
        let html = matches!(kind, CanvasDocumentKind::Html);
        let unrestricted = matches!(mode, CanvasPolicyMode::Unrestricted);
        let web = matches!(kind, CanvasDocumentKind::Url) && unrestricted;
        let offline = html && matches!(mode, CanvasPolicyMode::Offline);
        Self {
            // `zeno-canvas` is the scheme a shell serves the page itself from.
            load_schemes: &["zeno-canvas", "data", "blob", "about"],
            scripts_enabled: (html && unrestricted) || offline || web,
            external_link_schemes: &["http", "https", "mailto"],
            allow_network: (html && unrestricted) || web,
            lockdown_mode: offline,
            // Off under `Offline`: a page that can post to a pane can send out what it holds.
            // Never for a page from the web, which nobody here wrote.
            bridge_enabled: html && unrestricted,
            allow_navigation: web,
            persistent_store: web,
        }
    }
}

/// `canvas_policy`: what an HTML canvas may do. A Markdown or image canvas is a page Zeno
/// builds, and it is held to the same rules under every value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CanvasPolicyMode {
    #[default]
    Unrestricted,
    Offline,
    NoScripts,
}

impl CanvasPolicyMode {
    pub const ALL: [Self; 3] = [Self::Unrestricted, Self::Offline, Self::NoScripts];

    /// The value as `config.toml` spells it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unrestricted => "unrestricted",
            Self::Offline => "offline",
            Self::NoScripts => "no-scripts",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }
}

/// Render the document as HTML. The daemon validates the image bytes before they get here.
pub fn render(document: &CanvasDocument, mode: CanvasPolicyMode) -> Result<CanvasPage, Utf8Error> {
    let policy = CanvasPolicy::for_document(document.kind, mode);
    let mut url = None;
    let html = match document.kind {
        CanvasDocumentKind::Markdown => {
            let source = after_front_matter(from_utf8(&document.bytes)?);
            let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
            let mut page = page_start(&document.title, MARKDOWN_STYLE);
            html::push_html(
                &mut page,
                highlighted(escape_unknown_html(Parser::new_ext(source, options))),
            );
            finish_page(page)
        }
        CanvasDocumentKind::Html => {
            let source = from_utf8(&document.bytes)?;
            if is_html_document(source) {
                source.to_owned()
            } else {
                let mut page = page_start(&document.title, "");
                page.push_str(source);
                finish_page(page)
            }
        }
        CanvasDocumentKind::Image(image_type) => {
            let mut page = page_start(&document.title, IMAGE_STYLE);
            page.push_str(concat!(
                r#"<input type="checkbox" id="actual-size" aria-label="Show image at actual size">"#,
                r#"<label for="actual-size"><img alt="Canvas image" src="data:"#,
            ));
            page.push_str(image_type.media_type());
            page.push_str(";base64,");
            STANDARD.encode_string(&document.bytes, &mut page);
            page.push_str(r#""></label>"#);
            finish_page(page)
        }
        CanvasDocumentKind::Url if policy.allow_navigation => {
            url = Some(from_utf8(&document.bytes)?.to_owned());
            String::new()
        }
        CanvasDocumentKind::Url => url_refusal_page(&document.title, mode),
    };
    Ok(CanvasPage { html, url, policy })
}

/// `source` without the YAML front matter it opens with, if it does: fields between two `---`
/// lines, the first of them the document's first line. A line that YAML would not take, or that a
/// section between two rules is likelier to hold, makes the `---` above it a rule, so no prose is
/// hidden.
fn after_front_matter(source: &str) -> &str {
    let is_fence = |line: &str| line.trim_end() == "---";
    let mut lines = source.split_inclusive('\n');
    let Some(first) = lines.next() else { return source };
    if !is_fence(first.trim_start_matches('\u{feff}')) {
        return source;
    }
    let mut read_bytes = first.len();
    let mut has_field = false;
    let mut may_nest = false;
    // How far the field whose text is being read is indented.
    let mut text_of: Option<usize> = None;
    let mut after_blank = false;
    for line in lines {
        read_bytes += line.len();
        if is_fence(line) {
            return if has_field && !after_blank { &source[read_bytes..] } else { source };
        }
        let text = line.trim_start();
        let indent = line.len() - text.len();
        if text_of.is_some_and(|field| text.is_empty() || indent > field) {
            after_blank = text.is_empty();
            continue;
        }
        if text.is_empty() || after_blank {
            return source;
        }
        text_of = None;
        match field_value(text) {
            Some(value) if indent == 0 || may_nest => {
                has_field = true;
                if indent == 0 {
                    may_nest = value == FieldValue::Below;
                }
                text_of = (value == FieldValue::TextBelow).then_some(indent);
            }
            None if line.starts_with('#') || (may_nest && text.starts_with("- ")) => {}
            _ => return source,
        }
    }
    source
}

/// Where a front matter field's value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldValue {
    /// After the colon.
    Beside,
    /// On the lines below, as a list or as fields of its own.
    Below,
    /// On the lines below that are indented further, as text that may say anything and hold blank
    /// lines: `key: |` or `key: >`.
    TextBelow,
}

/// Where the value of the field `line` opens is, if it is `key: value` or `key:`, the key a single
/// word.
fn field_value(line: &str) -> Option<FieldValue> {
    let (key, value) = line.split_once(':')?;
    let is_key = !key.is_empty()
        && key.chars().all(|letter| letter.is_alphanumeric() || "_-.".contains(letter));
    if !is_key || !(value.is_empty() || value.starts_with(char::is_whitespace)) {
        return None;
    }
    let first_word = value.split_whitespace().next().unwrap_or("#");
    let is_text_mark = first_word
        .strip_prefix(['|', '>'])
        .is_some_and(|rest| rest.chars().all(|mark| mark.is_ascii_digit() || "+-".contains(mark)));
    Some(if first_word.starts_with('#') {
        FieldValue::Below
    } else if is_text_mark {
        FieldValue::TextBelow
    } else {
        FieldValue::Beside
    })
}

/// Why `mode` keeps a URL canvas from loading, for whoever asked to open or write one.
pub fn url_refusal(mode: CanvasPolicyMode) -> Option<String> {
    (mode != CanvasPolicyMode::Unrestricted)
        .then(|| format!("canvas_policy = \"{}\" in config.toml allows no URL canvas", mode.name()))
}

/// What a URL canvas shows while `mode` keeps it off the network. It leaves the URL out: the
/// page is drawn where anyone at the screen reads it, and `zeno canvas read` prints it.
fn url_refusal_page(title: &str, mode: CanvasPolicyMode) -> String {
    let mut page = page_start(title, MARKDOWN_STYLE);
    page.push_str("<p>This canvas holds a web page, which <code>canvas_policy = \"");
    page.push_str(mode.name());
    page.push_str(concat!(
        "\"</code> in <code>config.toml</code> keeps Zeno from loading. Set it to ",
        "<code>\"unrestricted\"</code> to load the page here. ",
        "<code>zeno canvas read</code> prints its URL.</p>",
    ));
    finish_page(page)
}

/// What to tell the author of an HTML document that links scripts or stylesheets from the
/// network when `mode` keeps the page off it, so the page they see is not blank without a
/// reason. Nothing for a page that may load them.
pub fn remote_resources_note(document: &CanvasDocument, mode: CanvasPolicyMode) -> Option<String> {
    if document.kind != CanvasDocumentKind::Html
        || CanvasPolicy::for_document(document.kind, mode).allow_network
    {
        return None;
    }
    let remote = remote_page_resources(from_utf8(&document.bytes).ok()?);
    let (first, rest) = remote.split_first()?;
    let others = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
    // The URL is the document's text, so escaping keeps its control characters off a terminal.
    let first = first.escape_debug();
    Some(format!(
        "this page loads {first}{others} from the network, which `canvas_policy = \"{}\"` \
         blocks; put its scripts and stylesheets in the document instead",
        mode.name()
    ))
}

/// The URLs of the scripts and stylesheets an HTML document links from the network: each `<script src>` and `<link rel="stylesheet" href>` whose URL is
/// `http:`, `https:` or protocol-relative. It reads tags rather than parsing the document, so a
/// tag a script writes is missed: it is for telling the author, never for deciding what loads.
pub fn remote_page_resources(html: &str) -> Vec<&str> {
    // ASCII lowercasing keeps every byte offset, so a range found in `lower` slices `html` too.
    let lower = html.to_ascii_lowercase();
    let mut remote = Vec::new();
    let mut at = 0;
    while let Some(open) = lower[at..].find('<') {
        at += open + 1;
        if lower[at..].starts_with("!--") {
            at = lower[at..].find("-->").map_or(lower.len(), |end| at + end + 3);
            continue;
        }
        // Checked before the name is read, so text full of stray `<` is still read once.
        if !lower[at..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let name_end = lower[at..].find(ends_tag_name).map_or(lower.len(), |end| at + end);
        let name = &lower[at..name_end];
        let tag = StartTag::read(&lower, name_end);
        at = tag.end;
        let url = match name {
            "script" => tag.value(&lower, "src"),
            "link"
                if tag.value(&lower, "rel").is_some_and(|rel| {
                    lower[rel].split(is_html_whitespace).any(|token| token == "stylesheet")
                }) =>
            {
                tag.value(&lower, "href")
            }
            _ => None,
        };
        if let Some(url) = url.map(|range| html[range].trim_matches(is_html_whitespace))
            && is_network_url(url)
        {
            remote.push(url);
        }
        // These elements hold text rather than markup, up to their closing tag.
        if TEXT_ELEMENTS.contains(&name) {
            at = closing_tag(&lower, at, name);
        }
    }
    remote
}

/// Where the closing tag of the text element `name` starts, searching from `at`: `</name`
/// followed by what ends a tag name, so `</textarea-example>` is still the textarea's text.
fn closing_tag(lower: &str, mut at: usize, name: &str) -> usize {
    let close = format!("</{name}");
    while let Some(found) = lower[at..].find(&close) {
        let after = at + found + close.len();
        if after == lower.len() || lower[after..].starts_with(ends_tag_name) {
            return at + found;
        }
        at = after;
    }
    lower.len()
}

fn ends_tag_name(c: char) -> bool {
    is_html_whitespace(c) || matches!(c, '/' | '>')
}

const TEXT_ELEMENTS: [&str; 8] =
    ["iframe", "noembed", "noframes", "script", "style", "textarea", "title", "xmp"];

/// A start tag's attributes, each a byte range of its name and of its value, and the offset just
/// past the tag's `>`.
struct StartTag {
    attributes: Vec<(Range<usize>, Range<usize>)>,
    end: usize,
}

impl StartTag {
    /// Read the attributes that follow a tag's name at `at` in a lowercased document.
    fn read(lower: &str, mut at: usize) -> Self {
        let bytes = lower.as_bytes();
        let is_space = |at: usize| bytes.get(at).is_some_and(|&b| is_html_whitespace(b.into()));
        let mut attributes = Vec::new();
        loop {
            while is_space(at) || bytes.get(at) == Some(&b'/') {
                at += 1;
            }
            match bytes.get(at) {
                None => return Self { attributes, end: at },
                Some(b'>') => return Self { attributes, end: at + 1 },
                Some(_) => {}
            }
            let name_start = at;
            at += 1;
            while bytes.get(at).is_some_and(|&b| !matches!(b, b'/' | b'>' | b'=')) && !is_space(at)
            {
                at += 1;
            }
            let name = name_start..at;
            while is_space(at) {
                at += 1;
            }
            if bytes.get(at) != Some(&b'=') {
                attributes.push((name, at..at));
                continue;
            }
            at += 1;
            while is_space(at) {
                at += 1;
            }
            let value = if let Some(&quote @ (b'"' | b'\'')) = bytes.get(at) {
                let start = at + 1;
                let end =
                    lower[start..].find(char::from(quote)).map_or(lower.len(), |end| start + end);
                at = (end + 1).min(lower.len());
                start..end
            } else {
                let start = at;
                while bytes.get(at).is_some_and(|&b| b != b'>') && !is_space(at) {
                    at += 1;
                }
                start..at
            };
            attributes.push((name, value));
        }
    }

    fn value(&self, lower: &str, name: &str) -> Option<Range<usize>> {
        self.attributes
            .iter()
            .find(|(found, _)| lower[found.clone()] == *name)
            .map(|(_, value)| value.clone())
    }
}

fn is_network_url(url: &str) -> bool {
    url.starts_with("//")
        || ["http:", "https:"].iter().any(|scheme| {
            url.get(..scheme.len()).is_some_and(|head| head.eq_ignore_ascii_case(scheme))
        })
}

/// Standard HTML element names allowed through raw in Markdown. Unknown tags such as
/// `Vec<String>` or `Option<i32>` are escaped as text instead of disappearing in the web view.
const KNOWN_HTML_TAGS: &[&str] = &[
    "a",
    "abbr",
    "acronym",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "font",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "marquee",
    "math",
    "menu",
    "meta",
    "meter",
    "nav",
    "nobr",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

fn is_known_tag_name(name: &str) -> bool {
    if KNOWN_HTML_TAGS.binary_search(&name).is_ok() {
        return true;
    }
    // Accept all-uppercase HTML tags of at least two letters (`<BR>`, `<DIV>`) while keeping
    // single-letter (`Vec<S>`) and mixed-case (`Vec<String>`) generic type arguments escaped.
    if name.len() >= 2 && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
        let lower = name.to_ascii_lowercase();
        return KNOWN_HTML_TAGS.binary_search(&lower.as_str()).is_ok();
    }
    false
}

fn is_known_html(raw: &str) -> bool {
    let trimmed = raw.trim_start_matches(is_html_whitespace);
    if trimmed.starts_with("<!--") {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix('<') else {
        return false;
    };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let end =
        rest.find(|c: char| is_html_whitespace(c) || matches!(c, '/' | '>')).unwrap_or(rest.len());
    is_known_tag_name(&rest[..end])
}

/// Tracks open `<svg>` and `<math>` containers so their child elements (`<path>`, `<mi>`, etc.)
/// pass through raw even when pulldown-cmark splits them across inline or block HTML events.
fn update_raw_container_depth(raw: &str, depth: &mut usize) {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            if let Some(end) = raw[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let mut cursor = i + 1;
        let closing = cursor < bytes.len() && bytes[cursor] == b'/';
        if closing {
            cursor += 1;
        }
        let name_start = cursor;
        while cursor < bytes.len()
            && !is_html_whitespace(bytes[cursor] as char)
            && !matches!(bytes[cursor], b'/' | b'>')
        {
            cursor += 1;
        }
        let name = &raw[name_start..cursor];
        let is_raw_container = is_known_tag_name(name)
            && (name.eq_ignore_ascii_case("svg") || name.eq_ignore_ascii_case("math"));
        if !is_raw_container {
            i = cursor.max(i + 1);
            continue;
        }
        let mut quote: Option<u8> = None;
        let mut tag_end = cursor;
        while tag_end < bytes.len() {
            let b = bytes[tag_end];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            tag_end += 1;
        }
        if closing {
            *depth = depth.saturating_sub(1);
        } else {
            let before_end = raw[cursor..tag_end].trim_end_matches(is_html_whitespace);
            if !before_end.ends_with('/') {
                *depth += 1;
            }
        }
        i = (tag_end + 1).min(bytes.len());
    }
}

fn escape_unknown_html<'a>(
    events: impl Iterator<Item = Event<'a>>,
) -> impl Iterator<Item = Event<'a>> {
    let mut html_block_known: Option<bool> = None;
    let mut raw_container_depth: usize = 0;
    events.map(move |event| match event {
        Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => {
            html_block_known = None;
            event
        }
        Event::Html(raw) => {
            let known = *html_block_known
                .get_or_insert_with(|| raw_container_depth > 0 || is_known_html(&raw));
            if known {
                update_raw_container_depth(&raw, &mut raw_container_depth);
                Event::Html(raw)
            } else {
                Event::Text(raw)
            }
        }
        Event::InlineHtml(raw) => {
            if raw_container_depth > 0 || is_known_html(&raw) {
                update_raw_container_depth(&raw, &mut raw_container_depth);
                Event::InlineHtml(raw)
            } else {
                Event::Text(raw)
            }
        }
        other => other,
    })
}

/// The parser's events with each fenced block in a known language carrying its code as
/// highlighted HTML. pulldown-cmark still writes the block's `<pre><code class="language-...">`
/// and its close, so a block in a language not known here comes out exactly as it did before.
fn highlighted<'a>(events: impl Iterator<Item = Event<'a>>) -> impl Iterator<Item = Event<'a>> {
    let mut events = events.peekable();
    let mut language: Option<String> = None;
    std::iter::from_fn(move || {
        let event = events.next()?;
        match &event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                language = info.split(' ').next().map(str::to_owned);
            }
            Event::Text(_) if language.is_some() => {
                let mut code = String::new();
                if let Event::Text(text) = &event {
                    code.push_str(text);
                }
                while let Some(Event::Text(text)) = events.peek() {
                    code.push_str(text);
                    events.next();
                }
                let language = language.as_deref().unwrap_or_default();
                if let Some(html) = highlight::highlight(language, &code) {
                    return Some(Event::Html(html.into()));
                }
                return Some(Event::Text(code.into()));
            }
            Event::End(TagEnd::CodeBlock) => language = None,
            _ => {}
        }
        Some(event)
    })
}

fn is_html_document(source: &str) -> bool {
    let mut start =
        source.strip_prefix('\u{feff}').unwrap_or(source).trim_start_matches(is_html_whitespace);
    while let Some((_, rest)) = start.strip_prefix("<!--").and_then(|head| head.split_once("-->")) {
        start = rest.trim_start_matches(is_html_whitespace);
    }
    let Some((name, _)) = start
        .strip_prefix('<')
        .and_then(|tag| tag.split_once(|c| is_html_whitespace(c) || matches!(c, '>' | '/')))
    else {
        return false;
    };
    ["!doctype", "html", "head", "body"].iter().any(|tag| name.eq_ignore_ascii_case(tag))
}

fn is_html_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ')
}

fn page_start(title: &str, style: &str) -> String {
    let mut page = String::from(concat!(
        r#"<!doctype html><html><head><meta charset="utf-8">"#,
        r#"<meta name="viewport" content="width=device-width, initial-scale=1"><title>"#,
    ));
    html::push_html(&mut page, std::iter::once(Event::Text(title.into())));
    page.push_str("</title>");
    if !style.is_empty() {
        page.push_str("<style>");
        page.push_str(style);
        page.push_str("</style>");
    }
    page.push_str("</head><body>");
    page
}

fn finish_page(mut page: String) -> String {
    page.push_str("</body></html>");
    page
}
