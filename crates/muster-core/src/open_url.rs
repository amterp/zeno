//! Strict `http://` and `https://` URL validation for `muster open` (`BROWSER=muster-open`).
//!
//! Pure, zero-dependency validation shared between the CLI, the core/seam, and tests. Only
//! `http` and `https` web URLs with a valid host and no userinfo, whitespace, control, or
//! invisible/bidi characters are accepted. Local and remote file paths, `file://`, `javascript:`,
//! and custom schemes are all refused before any browser is invoked.

use std::net::Ipv6Addr;

/// Maximum URL length accepted by `muster open`.
pub const MAX_URL_BYTES: usize = 8192;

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

/// Validates a URL for `muster open`. Never echoes the raw URL in error messages so a URL
/// carrying a secret token is not leaked into logs or stderr.
pub fn validate(raw: &str) -> Result<ValidUrl, String> {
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
            return Err(
                "muster open only opens http:// and https:// URLs, not local or remote files"
                    .to_string(),
            );
        }
        return Err(
            "URL has no scheme; muster open only opens http:// and https:// URLs".to_string()
        );
    };

    let raw_scheme = &raw[..colon];
    if !is_valid_scheme(raw_scheme) {
        return Err("URL has an invalid scheme; muster open only opens http:// and https:// URLs"
            .to_string());
    }
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme == "file" {
        return Err(
            "muster open refuses file:// URLs; it only opens http:// and https:// URLs, not \
             local or remote files"
                .to_string(),
        );
    }
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "muster open refuses '{scheme}:' URLs; only http:// and https:// URLs are allowed"
        ));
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

fn is_unsafe_char(ch: char) -> bool {
    if ch.is_whitespace() || ch.is_control() {
        return true;
    }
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
    // cannot disagree between Muster and the browser.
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
    if host.starts_with('.') || host.starts_with('-') || host.contains("..") {
        return Err("URL has an invalid host".to_string());
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
        return Err("URL host contains unsupported characters".to_string());
    }
    if !host.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err("URL has an invalid host".to_string());
    }
    Ok(())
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
            "https://аpple.com/",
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
}
