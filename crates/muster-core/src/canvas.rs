//! Build the page a shell draws in a canvas and state the rules it must enforce.

use std::fmt;
use std::str::{Utf8Error, from_utf8};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};

use crate::mirror::PaneId;

pub const MAX_BODY: usize = 4 << 20;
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
}

#[derive(Clone, PartialEq, Eq)]
pub struct CanvasDocument {
    pub kind: CanvasDocumentKind,
    pub bytes: Vec<u8>,
    pub title: String,
}

impl CanvasDocument {
    pub fn from_parts(
        kind: CanvasKind,
        bytes: Vec<u8>,
        title: String,
        media_type: &str,
    ) -> Result<Self, &'static str> {
        let kind = match kind {
            CanvasKind::Markdown if media_type.is_empty() => CanvasDocumentKind::Markdown,
            CanvasKind::Html if media_type.is_empty() => CanvasDocumentKind::Html,
            CanvasKind::Markdown | CanvasKind::Html => {
                return Err("a Markdown or HTML canvas has no image type");
            }
            CanvasKind::Image => CanvasDocumentKind::Image(
                CanvasImageType::from_media_type(media_type)
                    .ok_or("a canvas image needs a supported media type")?,
            ),
            CanvasKind::Unknown => return Err("a canvas document needs a kind"),
        };
        Ok(Self { kind, bytes, title })
    }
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasDocumentKind {
    Markdown,
    Html,
    Image(CanvasImageType),
}

impl From<CanvasDocumentKind> for CanvasKind {
    fn from(kind: CanvasDocumentKind) -> Self {
        match kind {
            CanvasDocumentKind::Markdown => Self::Markdown,
            CanvasDocumentKind::Html => Self::Html,
            CanvasDocumentKind::Image(_) => Self::Image,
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
    pub html: String,
    pub policy: CanvasPolicy,
}

/// Install the load rules before showing the page and refuse to load it if that fails.
/// Keep page navigation, file access, popups, and JavaScript dialogs disabled. Open a
/// link externally only when the person clicks it. Use a non-persistent data store. Run
/// page scripts only under the platform's strictest web content mode (WebKit's Lockdown
/// Mode), and keep them off if that mode cannot be set: the load rules do not cover
/// WebRTC, and that mode removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasPolicy {
    pub load_schemes: &'static [&'static str],
    pub scripts_enabled: bool,
    pub external_link_schemes: &'static [&'static str],
}

impl CanvasPolicy {
    const fn offline(scripts_enabled: bool) -> Self {
        Self {
            load_schemes: &["data", "blob", "about"],
            scripts_enabled,
            external_link_schemes: &["http", "https", "mailto"],
        }
    }
}

/// `canvas_scripts`: whether an HTML canvas runs the scripts its document carries. A Markdown
/// or image canvas is a page Muster builds, and it never needs them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CanvasScripts {
    #[default]
    On,
    Off,
}

/// Render the document as HTML. The daemon validates the image bytes before they get here.
pub fn render(document: &CanvasDocument, scripts: CanvasScripts) -> Result<CanvasPage, Utf8Error> {
    let html = match document.kind {
        CanvasDocumentKind::Markdown => {
            let source = from_utf8(&document.bytes)?;
            let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
            let mut page = page_start(&document.title, MARKDOWN_STYLE);
            html::push_html(&mut page, highlighted(Parser::new_ext(source, options)));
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
    };
    let scripts_enabled = document.kind == CanvasDocumentKind::Html && scripts == CanvasScripts::On;
    Ok(CanvasPage { html, policy: CanvasPolicy::offline(scripts_enabled) })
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
