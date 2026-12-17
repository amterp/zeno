use std::fmt::Write as _;
use std::path::PathBuf;

use crate::open_url::{self, MAX_URL_BYTES};

pub const MAX_RULES: usize = 64;
pub const MAX_ACTION_ARGS_BYTES: usize = 64 * 1024;
const MAX_PATTERN_BYTES: usize = 4096;
const MAX_PREVIEW_CHARS: usize = 240;

#[derive(Clone, Debug, PartialEq)]
pub struct LinkRule {
    pub pattern: String,
    pub target: Target,
    pub preview: Option<Template>,
    pub overlay: Option<crate::overlay::LinkPreview>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Url(Template),
    Action(String),
}

impl LinkRule {
    pub fn new(
        pattern: String,
        url: Option<String>,
        action: Option<String>,
        preview: Option<String>,
    ) -> Result<Self, &'static str> {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES || pattern.contains('\0') {
            return Err("pattern must contain 1 to 4096 bytes and no NUL");
        }
        let target = match (url, action) {
            (Some(url), None) => Target::Url(Template::url(url)?),
            (None, Some(action)) => Target::Action(action),
            _ => return Err("choose exactly one of url and action"),
        };
        let preview = preview.map(Template::preview).transpose()?;
        Ok(Self { pattern, target, preview, overlay: None })
    }

    pub fn preview_template(&self) -> Option<&Template> {
        self.preview.as_ref().or(match &self.target {
            Target::Url(url) => Some(url),
            Target::Action(_) => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigLinkRule {
    pub file: Option<PathBuf>,
    pub index: usize,
    pub rule: LinkRule,
}

impl ConfigLinkRule {
    pub fn label(&self) -> String {
        let number = self.index + 1;
        match &self.file {
            Some(file) => format!("[[links]] rule {number} in {}", file.display()),
            None => format!("[[links]] rule {number}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PluginLayer {
    Package,
    Local,
    User,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginLinkRule {
    pub plugin: String,
    pub layer: PluginLayer,
    pub id: String,
    pub priority: i64,
    pub rule: LinkRule,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginLinkRules {
    pub generation: String,
    pub rules: Result<Vec<PluginLinkRule>, String>,
    pub failures: Vec<PluginLinkFailure>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginLinkFailure {
    pub plugin: String,
    pub detail: String,
}

impl PluginLinkRule {
    pub fn label(&self) -> String {
        format!("plugin `{}` link rule `{}`", self.plugin, self.id)
    }
}

pub fn check_count(count: usize) -> Result<(), String> {
    if count > MAX_RULES {
        return Err(format!(
            "Zeno supports up to {MAX_RULES} custom link rules, but found {count}"
        ));
    }
    Ok(())
}

#[derive(Debug)]
pub enum OrderedRule<'a> {
    Config(&'a ConfigLinkRule),
    Plugin(&'a PluginLinkRule),
}

pub fn ordered<'a>(
    config: &'a [ConfigLinkRule],
    plugins: &'a [PluginLinkRule],
) -> Result<Vec<OrderedRule<'a>>, String> {
    check_count(config.len() + plugins.len())?;
    let mut sorted: Vec<_> = plugins.iter().collect();
    sorted.sort_by_key(|rule| (rule.priority, rule.layer, &rule.plugin, &rule.id));
    Ok(config
        .iter()
        .map(OrderedRule::Config)
        .chain(sorted.into_iter().map(OrderedRule::Plugin))
        .collect())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Template {
    source: String,
    parts: Vec<Part>,
    origin: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Part {
    Literal(std::ops::Range<usize>),
    Capture { index: usize, raw: bool },
}

impl Template {
    pub fn url(source: String) -> Result<Self, &'static str> {
        let Some((scheme, rest)) = source.split_once("://") else {
            return Err("url needs a literal http:// or https:// scheme");
        };
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err("url needs a literal http:// or https:// scheme");
        }
        let authority_end = scheme.len() + 3 + rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let literal_origin = &source[..authority_end];
        let origin = open_url::validate(literal_origin)
            .map_err(|_| "url needs a literal host and optional port, without userinfo")?
            .origin();
        let path_end = source[authority_end..]
            .find(['?', '#'])
            .map_or(source.len(), |end| authority_end + end);
        if source.len() > MAX_URL_BYTES || source.chars().any(open_url::is_unsafe_char) {
            return Err("url is too long or contains whitespace or invisible characters");
        }
        Self::parse(source, Some(origin), authority_end..path_end)
    }

    pub fn preview(source: String) -> Result<Self, &'static str> {
        Self::parse(source, None, 0..0)
    }

    fn parse(
        source: String,
        origin: Option<String>,
        path: std::ops::Range<usize>,
    ) -> Result<Self, &'static str> {
        if source.len() > MAX_URL_BYTES {
            return Err("template exceeds 8192 bytes");
        }
        let mut parts = Vec::new();
        let mut literal_start = 0;
        let mut search_start = 0;
        while let Some(dollar) = source[search_start..].find('$') {
            let start = search_start + dollar;
            let tail = &source.as_bytes()[start + 1..];
            let (index, raw, len_bytes) = match tail {
                [digit @ b'0'..=b'9', ..] => (digit - b'0', false, 2),
                [b'{', digit @ b'1'..=b'9', b':', b'r', b'a', b'w', b'}', ..] => {
                    (digit - b'0', true, 8)
                }
                [b'{', ..] => return Err("use ${1:raw} through ${9:raw} for raw captures"),
                _ => {
                    search_start = start + 1;
                    continue;
                }
            };
            if origin.is_some() && raw && !path.contains(&start) {
                return Err("raw URL captures belong in the path");
            }
            if literal_start < start {
                parts.push(Part::Literal(literal_start..start));
            }
            parts.push(Part::Capture { index: usize::from(index), raw });
            search_start = start + len_bytes;
            literal_start = search_start;
        }
        if literal_start < source.len() {
            parts.push(Part::Literal(literal_start..source.len()));
        }
        Ok(Self { source, parts, origin })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn is_url(&self) -> bool {
        self.origin.is_some()
    }

    pub fn expand(&self, text: &[u8], captures: &[Option<&[u8]>]) -> Option<String> {
        if text.len() > MAX_URL_BYTES {
            return None;
        }
        let mut expanded = String::new();
        for part in &self.parts {
            match part {
                Part::Literal(range) => expanded.push_str(&self.source[range.clone()]),
                Part::Capture { index, raw } => {
                    let value = if *index == 0 {
                        text
                    } else {
                        captures.get(*index - 1).copied().flatten().unwrap_or_default()
                    };
                    if value.len() > MAX_URL_BYTES {
                        return None;
                    }
                    if !self.is_url() {
                        expanded.push_str(&String::from_utf8_lossy(value));
                    } else if *raw {
                        expanded.push_str(raw_path(value)?);
                    } else {
                        encode(value, &mut expanded);
                    }
                }
            }
            if expanded.len() > MAX_URL_BYTES {
                return None;
            }
        }
        if let Some(origin) = &self.origin
            && open_url::validate(&expanded).ok()?.origin() != *origin
        {
            return None;
        }
        Some(expanded)
    }

    pub fn expand_preview(&self, text: &[u8], captures: &[Option<&[u8]>]) -> Option<String> {
        let expanded = self.expand(text, captures)?;
        let mut visible =
            expanded.chars().filter(|ch| !ch.is_control() && !open_url::is_invisible_format(*ch));
        let mut preview: String = visible.by_ref().take(MAX_PREVIEW_CHARS).collect();
        if visible.next().is_some() {
            preview.push('…');
        }
        (!preview.is_empty()).then_some(preview)
    }
}

fn encode(bytes: &[u8], out: &mut String) {
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

fn raw_path(bytes: &[u8]) -> Option<&str> {
    let path = std::str::from_utf8(bytes).ok()?;
    if path.chars().any(|ch| matches!(ch, '?' | '#' | '\\') || open_url::is_unsafe_char(ch)) {
        return None;
    }
    for segment in path.split('/') {
        let mut decoded = Vec::new();
        let mut bytes = segment.as_bytes().iter().copied();
        while let Some(byte) = bytes.next() {
            let byte = if byte == b'%' {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                u8::try_from(high * 16 + low).ok()?
            } else {
                byte
            };
            if matches!(byte, b'/' | b'\\' | b'%' | 0..=31 | 127) {
                return None;
            }
            decoded.push(byte);
        }
        if matches!(decoded.as_slice(), b"." | b"..") {
            return None;
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(source: &str) -> Template {
        Template::url(source.into()).unwrap()
    }

    #[test]
    fn url_requires_literal_scheme_host_and_port() {
        for template in [
            "$1://docs.example/",
            "https://$1.example/",
            "https://${1:raw}/items",
            "https://docs.example:$1/items",
            "https://user@docs.example/items",
            "https://bücher.example/items",
            "file:///fixture",
            "javascript:fixture",
        ] {
            assert!(Template::url(template.into()).is_err(), "{template}");
        }
        let literal = "https://xn--bcher-kva.example:8443/items/$1";
        assert_eq!(
            url(literal).expand(b"", &[Some(b"abc")]).as_deref(),
            Some("https://xn--bcher-kva.example:8443/items/abc")
        );
    }

    #[test]
    fn url_percent_encodes_capture_bytes() {
        let template = url("https://docs.example/$0?value=$1&absent=$2");
        assert_eq!(
            template.expand(b"REF-1", &[Some(b"@/#?%\r\n\0\xff"), None]).as_deref(),
            Some("https://docs.example/REF-1?value=%40%2F%23%3F%25%0D%0A%00%FF&absent=")
        );
    }

    #[test]
    fn raw_capture_stays_in_the_path() {
        let source = "https://docs.example/files/${1:raw}";
        let template = url(source);
        assert_eq!(
            template.expand(b"", &[Some(b"guide/chapter%20one")]).as_deref(),
            Some("https://docs.example/files/guide/chapter%20one")
        );
        for capture in [
            &b"."[..],
            b"guide/../chapter",
            b"%2e%2E",
            b"guide%2Fchapter",
            b"guide%5cchapter",
            b"guide%252Fchapter",
            b"chapter?query",
            b"chapter#anchor",
            b"not a url",
            b"\xff",
        ] {
            assert_eq!(template.expand(b"", &[Some(capture)]), None, "{capture:?}");
        }
        assert!(Template::url("https://docs.example/?path=${1:raw}".into()).is_err());
    }

    #[test]
    fn preview_is_plain_text_and_bounded() {
        let template = Template::preview("Open $1 ($2)".into()).unwrap();
        assert_eq!(
            template.expand_preview(b"", &[Some("é\r\n\u{202e}!".as_bytes()), None]).as_deref(),
            Some("Open é! ()")
        );
        let long = "é".repeat(MAX_PREVIEW_CHARS + 1);
        let preview = template.expand_preview(b"", &[Some(long.as_bytes())]).unwrap();
        assert_eq!(preview.chars().count(), MAX_PREVIEW_CHARS + 1);
        assert!(preview.ends_with('…'));
        assert_eq!(template.expand_preview(&[b'x'; MAX_URL_BYTES + 1], &[]), None);
        assert_eq!(url("https://docs.example/$1").expand(b"", &[Some(&[0; MAX_URL_BYTES])]), None);
    }

    #[test]
    fn config_rules_come_first_and_plugin_rules_use_all_sort_keys() {
        let config = crate::config::parse(
            "[[links]]\npattern = 'first'\nurl = 'https://docs.example/'\n\
             [[links]]\npattern = 'second'\nurl = 'https://docs.example/'\n",
        )
        .unwrap()
        .links;
        let rule = config[0].rule.clone();
        let plugin = |priority, layer, plugin: &str, id: &str| PluginLinkRule {
            plugin: plugin.into(),
            layer,
            id: id.into(),
            priority,
            rule: rule.clone(),
        };
        let plugins = [
            plugin(100, PluginLayer::User, "user", "a"),
            plugin(100, PluginLayer::Package, "z", "a"),
            plugin(100, PluginLayer::Package, "a", "z"),
            plugin(100, PluginLayer::Package, "a", "a"),
            plugin(99, PluginLayer::User, "user", "early"),
        ];
        let labels: Vec<_> = ordered(&config, &plugins)
            .unwrap()
            .into_iter()
            .map(|rule| match rule {
                OrderedRule::Config(config) => config.rule.pattern.as_str(),
                OrderedRule::Plugin(plugin) if plugin.plugin == "z" => "plugin z",
                OrderedRule::Plugin(plugin) if plugin.priority == 99 => "early",
                OrderedRule::Plugin(plugin) if plugin.layer == PluginLayer::User => "user",
                OrderedRule::Plugin(plugin) => plugin.id.as_str(),
            })
            .collect();
        assert_eq!(labels, ["first", "second", "early", "a", "z", "plugin z", "user"]);
        assert!(ordered(&config, &vec![plugins[0].clone(); 62]).is_ok());
        assert!(ordered(&config, &vec![plugins[0].clone(); 63]).is_err());
    }
}
