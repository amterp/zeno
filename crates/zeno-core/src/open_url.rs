//! Strict `http://` and `https://` URL validation for `zeno open` (`BROWSER=zeno-open`).
//!
//! Pure, zero-dependency validation shared between the CLI, the core/seam, and tests. Only
//! `http` and `https` web URLs with a valid host and no userinfo, whitespace, control, or
//! invisible/bidi characters are accepted. Local and remote file paths, `file://`, `javascript:`,
//! and custom schemes are all refused before any browser is invoked.

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr};

/// Maximum URL length accepted by `zeno open`.
pub const MAX_URL_BYTES: usize = 8192;

/// Sliding window for `zeno open` rate limiting.
pub const RATE_WINDOW_MS: u64 = 10_000;
/// Maximum opens allowed per source pane within [`RATE_WINDOW_MS`].
pub const MAX_OPENS_PER_SOURCE: usize = 4;
/// Maximum opens allowed across the whole app within [`RATE_WINDOW_MS`].
pub const MAX_OPENS_GLOBAL: usize = 8;

/// Which rate limit rejected an open request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimit {
    PerSource,
    Global,
}

/// Deterministic sliding-window rate limiter bounding how rapidly programs can launch browser
/// windows on the Mac.
#[derive(Debug, Default)]
pub struct RateLimiter {
    global: VecDeque<u64>,
    per_source: HashMap<String, VecDeque<u64>>,
}

impl RateLimiter {
    /// Checks whether `source` may open a URL at `now_ms`. Records the open only when allowed.
    pub fn check(&mut self, source: &str, now_ms: u64) -> Result<(), RateLimit> {
        let cutoff = now_ms.saturating_sub(RATE_WINDOW_MS);
        while self.global.front().is_some_and(|&ts| ts <= cutoff) {
            self.global.pop_front();
        }
        self.per_source.retain(|_, times| {
            while times.front().is_some_and(|&ts| ts <= cutoff) {
                times.pop_front();
            }
            !times.is_empty()
        });

        let source_count = self.per_source.get(source).map_or(0, VecDeque::len);
        if source_count >= MAX_OPENS_PER_SOURCE {
            return Err(RateLimit::PerSource);
        }
        if self.global.len() >= MAX_OPENS_GLOBAL {
            return Err(RateLimit::Global);
        }

        self.global.push_back(now_ms);
        self.per_source.entry(source.to_string()).or_default().push_back(now_ms);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.global.clear();
        self.per_source.clear();
    }
}

/// A validated `http://` or `https://` URL safe to hand to the system browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidUrl {
    /// Original URL with its scheme normalized to lowercase.
    pub url: String,
    /// Lowercase scheme: `"http"` or `"https"`.
    pub scheme: String,
    /// Lowercase host (without brackets for IPv6, without port).
    pub host: String,
    /// Explicit port, when present in the URL.
    pub port: Option<u16>,
}

impl ValidUrl {
    /// Privacy-safe origin (`scheme://host[:port]`, omitting default 80/443) for run logs and
    /// transient window notices so query parameters and path tokens are never exposed.
    pub fn origin(&self) -> String {
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        match self.port {
            Some(port) if port != default_port => format!("{}://{host}:{port}", self.scheme),
            _ => format!("{}://{host}", self.scheme),
        }
    }
}

/// Who is asking whether a URL is one Zeno opens, which decides whose name a refusal carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opener {
    ZenoOpen,
    /// A refusal names nobody: the caller says what was refused before the reason.
    Unnamed,
}

/// The longest name of a program the notice about a page it opened shows.
const MAX_ASKER_CHARS: usize = 64;

/// What a program that names itself, such as an API client, is called in the notice about a page
/// it opened: its own name with nothing in it that could reorder or break the line.
pub fn asker_label(name: &str) -> String {
    let shown: String =
        name.chars().filter(|c| *c == ' ' || !is_unsafe_char(*c)).take(MAX_ASKER_CHARS).collect();
    let shown = shown.trim();
    if shown.is_empty() { "a program".to_string() } else { shown.to_string() }
}

/// Validates a URL for `zeno open`. Never echoes the raw URL in error messages so a URL
/// carrying a secret token is not leaked into logs or stderr.
pub fn validate(raw: &str) -> Result<ValidUrl, String> {
    validate_for(Opener::ZenoOpen, raw)
}

/// The same checks as [`validate`], with refusals worded for `opener`.
pub fn validate_for(opener: Opener, raw: &str) -> Result<ValidUrl, String> {
    let named = opener == Opener::ZenoOpen;
    if raw.is_empty() {
        return Err("URL must not be empty; pass an http:// or https:// URL".to_string());
    }
    if raw.len() > MAX_URL_BYTES {
        return Err(format!(
            "URL is {} bytes, exceeding the {MAX_URL_BYTES}-byte limit",
            raw.len()
        ));
    }
    if raw.chars().any(is_unsafe_char) {
        return Err(
            "URL contains whitespace, control, or invisible formatting characters".to_string()
        );
    }

    let Some(colon) = scheme_colon(raw) else {
        if looks_like_file_path(raw) {
            return Err(if named {
                "zeno open only opens http:// and https:// URLs, not local or remote files"
            } else {
                "a local or remote file is not a URL"
            }
            .to_string());
        }
        return Err(if named {
            "URL has no scheme; zeno open only opens http:// and https:// URLs"
        } else {
            "URL has no scheme"
        }
        .to_string());
    };

    let raw_scheme = &raw[..colon];
    if !is_valid_scheme(raw_scheme) {
        return Err(if named {
            "URL has an invalid scheme; zeno open only opens http:// and https:// URLs"
        } else {
            "URL has an invalid scheme"
        }
        .to_string());
    }
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme == "file" {
        return Err(if named {
            "zeno open refuses file:// URLs; it only opens http:// and https:// URLs, not \
             local or remote files"
        } else {
            "file:// URLs are refused, as are local and remote files"
        }
        .to_string());
    }
    if scheme != "http" && scheme != "https" {
        return Err(if named {
            format!(
                "zeno open refuses '{scheme}:' URLs; only http:// and https:// URLs are allowed"
            )
        } else {
            format!("'{scheme}:' URLs are refused")
        });
    }

    let after_colon = &raw[colon + 1..];
    let Some(rest) = after_colon.strip_prefix("//") else {
        return Err(format!(
            "URL must start with '{scheme}://' followed by a host; relative '{scheme}:' URLs are \
             not allowed"
        ));
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let (host, port) = parse_authority(authority)?;
    let url = format!("{scheme}:{after_colon}");
    Ok(ValidUrl { url, scheme, host, port })
}

pub(crate) fn is_unsafe_char(ch: char) -> bool {
    ch.is_whitespace() || ch.is_control() || is_invisible_format(ch)
}

pub(crate) fn is_invisible_format(ch: char) -> bool {
    matches!(
        ch as u32,
        0x061C
            | 0x200B..=0x200F
            | 0x2028..=0x2029
            | 0x202A..=0x202E
            | 0x2060
            | 0x2066..=0x2069
            | 0xFEFF
    )
}

fn scheme_colon(raw: &str) -> Option<usize> {
    for (index, byte) in raw.bytes().enumerate() {
        match byte {
            b':' => return (index > 0).then_some(index),
            b'/' | b'?' | b'#' | b'\\' => return None,
            _ => {}
        }
    }
    None
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else { return false };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn looks_like_file_path(raw: &str) -> bool {
    raw.starts_with('/')
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw == "."
        || raw == ".."
        || raw.starts_with("~/")
        || raw == "~"
        || raw.contains('\\')
}

fn parse_authority(authority: &str) -> Result<(String, Option<u16>), String> {
    if authority.is_empty() {
        return Err("URL has no host".to_string());
    }
    // Reject backslashes in authority so parser differentials like `https://good.com\@evil.com`
    // cannot disagree between Zeno and the browser.
    if authority.contains('\\') {
        return Err("URL authority must not contain backslashes".to_string());
    }
    // Reject userinfo (`user@host`) to prevent `https://trusted.com@evil.com` spoofing and
    // accidental credential exposure.
    if authority.contains('@') {
        return Err(
            "URL must not contain userinfo (user@host); pass a plain http:// or https:// URL"
                .to_string(),
        );
    }

    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(close) = after_bracket.find(']') else {
            return Err("URL has an unclosed IPv6 host bracket".to_string());
        };
        let ipv6_str = &after_bracket[..close];
        let ipv6: Ipv6Addr =
            ipv6_str.parse().map_err(|_| "URL has an invalid IPv6 host".to_string())?;
        let remainder = &after_bracket[close + 1..];
        let port = if remainder.is_empty() {
            None
        } else if let Some(port_str) = remainder.strip_prefix(':') {
            Some(parse_port(port_str)?)
        } else {
            return Err("URL has unexpected characters after IPv6 host".to_string());
        };
        return Ok((ipv6.to_string(), port));
    }

    if authority.contains('[') || authority.contains(']') {
        return Err("URL has malformed host brackets".to_string());
    }

    let (host_str, port) = match authority.split_once(':') {
        Some((host, port_str)) => (host, Some(parse_port(port_str)?)),
        None => (authority, None),
    };
    validate_hostname(host_str)?;
    Ok((host_str.to_ascii_lowercase(), port))
}

fn parse_port(port_str: &str) -> Result<u16, String> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("URL has an invalid port".to_string());
    }
    let port: u16 = port_str.parse().map_err(|_| "URL port is out of range".to_string())?;
    if port == 0 {
        return Err("URL port must be between 1 and 65535".to_string());
    }
    Ok(port)
}

fn validate_hostname(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("URL has no host".to_string());
    }
    if host.len() > 253 {
        return Err("URL host is too long".to_string());
    }
    if host.starts_with('.') || host.contains("..") {
        return Err("URL has an invalid host".to_string());
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
        return Err("URL host contains unsupported characters".to_string());
    }
    if !host.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err("URL has an invalid host".to_string());
    }

    let trimmed = host.strip_suffix('.').unwrap_or(host);
    let labels: Vec<&str> = trimmed.split('.').collect();
    for label in &labels {
        if label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return Err("URL has an invalid host label".to_string());
        }
    }

    // WHATWG URL host parsing treats any host whose final label is numeric-looking as an IPv4
    // number (expanding `127.1`, octal `0177.0.0.1`, hex `0x7f000001`, or rejecting `example.123`),
    // whereas Foundation leaves those spellings untouched. Require canonical dotted-decimal IPv4
    // whenever the final label looks numeric so the displayed origin matches the browser target.
    if let Some(last) = labels.last()
        && is_numeric_label(last)
        && !is_canonical_ipv4(host)
    {
        return Err(
            "URL uses a non-canonical numeric host; pass a canonical IPv4 address or hostname"
                .to_string(),
        );
    }
    Ok(())
}

fn is_numeric_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if label.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_canonical_ipv4(host: &str) -> bool {
    if host.ends_with('.') {
        return false;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    for part in &parts {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return false;
        }
    }
    host.parse::<Ipv4Addr>().is_ok()
}

/// How a loopback link names the machine it was printed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackHost {
    Localhost,
    Ipv4,
    Ipv6,
}

/// A web link to a port on the loopback interface of the machine that printed it:
/// `http://localhost:3000/x`, `https://127.0.0.1:8443`, `http://[::1]:5173/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackLink {
    pub host: LoopbackHost,
    /// The port the link names, or its scheme's default when it names none.
    pub port: u16,
    scheme: String,
    /// Everything after the authority: path, query and fragment, as the link spelled them.
    rest: String,
}

/// The link as a loopback link, or `None` for any other link and for one `validate` refuses.
pub fn loopback_link(raw: &str) -> Option<LoopbackLink> {
    let valid = validate(raw).ok()?;
    let host = match valid.host.as_str() {
        "localhost" => LoopbackHost::Localhost,
        "127.0.0.1" => LoopbackHost::Ipv4,
        "::1" => LoopbackHost::Ipv6,
        _ => return None,
    };
    let port = valid.port.unwrap_or(if valid.scheme == "https" { 443 } else { 80 });
    let after_authority = &valid.url[valid.scheme.len() + "://".len()..];
    let rest =
        &after_authority[after_authority.find(['/', '?', '#']).unwrap_or(after_authority.len())..];
    Some(LoopbackLink { host, port, scheme: valid.scheme, rest: rest.to_string() })
}

impl LoopbackLink {
    /// The link as this machine reaches the forward's end, listening on IPv4 loopback at
    /// `local_port`.
    ///
    /// `localhost` stays `localhost`: a server that checks its origin - CORS, an OAuth redirect,
    /// a cookie's host - sees the host it was configured with, and browsers fall back from `::1`
    /// to `127.0.0.1` for it. `[::1]` becomes `127.0.0.1`, since the forward listens on IPv4.
    pub fn here(&self, local_port: u16) -> String {
        let host = match self.host {
            LoopbackHost::Localhost => "localhost",
            LoopbackHost::Ipv4 | LoopbackHost::Ipv6 => "127.0.0.1",
        };
        format!("{}://{host}:{local_port}{}", self.scheme, self.rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_http_and_https_urls_case_insensitively() {
        let https = validate("https://github.com/org/repo/pull/42?tab=files#top").unwrap();
        assert_eq!(https.scheme, "https");
        assert_eq!(https.host, "github.com");
        assert_eq!(https.port, None);
        assert_eq!(https.origin(), "https://github.com");

        let upper = validate("HTTP://LocalHost:3000/callback?code=secret").unwrap();
        assert_eq!(upper.scheme, "http");
        assert_eq!(upper.host, "localhost");
        assert_eq!(upper.port, Some(3000));
        assert_eq!(upper.origin(), "http://localhost:3000");
        assert!(upper.url.starts_with("http://LocalHost:3000"));

        let default_port = validate("https://example.com:443/path").unwrap();
        assert_eq!(default_port.origin(), "https://example.com");

        let ipv4 = validate("http://127.0.0.1:8080/health").unwrap();
        assert_eq!(ipv4.origin(), "http://127.0.0.1:8080");

        let ipv6 = validate("http://[::1]:8080/oauth").unwrap();
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, Some(8080));
        assert_eq!(ipv6.origin(), "http://[::1]:8080");
    }

    #[test]
    fn refuses_disallowed_schemes_and_local_file_paths() {
        let file_err = validate("file:///etc/passwd").unwrap_err();
        assert!(file_err.contains("file://"), "{file_err}");
        assert!(file_err.contains("local or remote files"), "{file_err}");

        for path in ["/etc/passwd", "./index.html", "../secret.txt", "~/notes.md", r"C:\foo"] {
            let err = validate(path).unwrap_err();
            assert!(err.contains("http:// and https://"), "{path}: {err}");
        }

        for bad in [
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "ssh://user@host",
            "mailto:person@example.com",
            "ftp://example.com/file",
            "vscode://file/tmp/x",
            "example.com/no-scheme",
        ] {
            assert!(validate(bad).is_err(), "should refuse {bad}");
        }
    }

    #[test]
    fn refuses_control_chars_whitespace_bidi_userinfo_and_malformed_authority() {
        for bad in [
            "",
            "https://example.com/a b",
            "https://example.com/\nfoo",
            "https://example.com/\r\nHost:evil",
            "https://example.com/\tbar",
            "https://example.com/\x00null",
            "https://example.com/\u{202E}gpj.exe",
            "https://example.com/\u{200B}zero",
            "https:example.com",
            "https:/example.com",
            "https://",
            "https:///only-path",
            "https://good.com@evil.com/login",
            "https://user:secretpw@localhost:8080/",
            r"https://good.com\@evil.com/",
            "https://example.com:0/",
            "https://example.com:99999/",
            "https://example.com:abc/",
            "https://[::1/",
            "https://[not-ipv6]/",
            "https://..evil.com/",
            "https://-bad.com/",
            "https://bad-.com/",
            "https://a.-b.com/",
            "https://аpple.com/",
            "http://127.1/",
            "http://0177.0.0.1/",
            "http://0x7f000001/",
            "http://2130706433/",
            "http://127.00.0.1/",
            "http://127.0.0.1./",
            "https://example.123/",
        ] {
            let err = validate(bad).expect_err(&format!("should refuse {bad:?}"));
            assert!(!err.contains("evil.com"), "error echoed raw URL: {err}");
            assert!(!err.contains("secretpw"), "error echoed secret: {err}");
        }
    }

    #[test]
    fn refuses_oversized_url() {
        let huge = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(validate(&huge).is_err());
    }

    #[test]
    fn rate_limiter_bounds_per_source_and_global_bursts_and_recovers_after_window() {
        let mut limiter = RateLimiter::default();
        for i in 0..MAX_OPENS_PER_SOURCE {
            assert_eq!(limiter.check("local:p1", 1000 + i as u64), Ok(()));
        }
        assert_eq!(limiter.check("local:p1", 1010), Err(RateLimit::PerSource));

        // Another source can still open up to the global cap.
        for i in 0..(MAX_OPENS_GLOBAL - MAX_OPENS_PER_SOURCE) {
            assert_eq!(limiter.check("devenv:p2", 1020 + i as u64), Ok(()));
        }
        assert_eq!(limiter.check("devenv:p3", 1030), Err(RateLimit::Global));

        // After the window elapses, opens are allowed again.
        assert_eq!(limiter.check("local:p1", 1000 + RATE_WINDOW_MS + 100), Ok(()));
    }
    #[test]
    fn loopback_links_are_recognized_and_rewritten_to_the_forwarded_port() {
        let link = loopback_link("http://localhost:3000/api/v1?q=a%20b#top").unwrap();
        assert_eq!((link.host, link.port), (LoopbackHost::Localhost, 3000));
        assert_eq!(link.here(49152), "http://localhost:49152/api/v1?q=a%20b#top");

        let link = loopback_link("HTTPS://127.0.0.1:8443").unwrap();
        assert_eq!((link.host, link.port), (LoopbackHost::Ipv4, 8443));
        assert_eq!(link.here(8443), "https://127.0.0.1:8443");

        let link = loopback_link("http://[::1]:5173/?x").unwrap();
        assert_eq!((link.host, link.port), (LoopbackHost::Ipv6, 5173));
        assert_eq!(link.here(5173), "http://127.0.0.1:5173/?x");
    }

    #[test]
    fn a_loopback_link_without_a_port_names_its_schemes_default() {
        assert_eq!(loopback_link("http://localhost/").unwrap().port, 80);
        assert_eq!(loopback_link("https://localhost").unwrap().port, 443);
        assert_eq!(
            loopback_link("https://localhost#a").unwrap().here(4443),
            "https://localhost:4443#a"
        );
    }

    #[test]
    fn other_links_are_not_loopback_links() {
        for link in [
            "http://example.com:3000/",
            "http://localhost.example.com:3000/",
            "http://127.0.0.2:3000/",
            "http://0.0.0.0:3000/",
            "http://user@localhost:3000/",
            "http://localhost:0/",
            "ftp://localhost:21/",
            "file:///tmp/x",
            "http://127.1:3000/",
        ] {
            assert_eq!(loopback_link(link), None, "{link}");
        }
    }
}
