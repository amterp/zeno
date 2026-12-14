//! Reading a telemetry file that a newer build, or a machine that lost power, may have written.

use std::io::{self, BufRead};

use serde_json::Value;

use super::event::{Envelope, VERSION};
use super::files::Header;

/// What one file holds that this build can read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    pub header: Option<Header>,
    pub events: Vec<Envelope>,
    pub skipped: Skipped,
}

/// How many lines were passed over, and why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Skipped {
    /// Written in another version of the schema.
    pub unknown_version: u64,
    /// An event, or an answer in one, that this build does not have.
    pub unknown_event: u64,
    pub malformed: u64,
    /// The last line, when it has no newline: cut short, or still being written.
    pub truncated: u64,
}

pub fn read(mut lines: impl BufRead) -> io::Result<Contents> {
    let mut contents = Contents::default();
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        if lines.read_until(b'\n', &mut line)? == 0 {
            return Ok(contents);
        }
        if line.last() != Some(&b'\n') {
            contents.skipped.truncated += 1;
            return Ok(contents);
        }
        // Two programs that both found the last line cut short each end it.
        if line == b"\n" {
            continue;
        }
        take(&mut contents, &line, first);
        first = false;
    }
}

fn take(contents: &mut Contents, line: &[u8], first: bool) {
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        contents.skipped.malformed += 1;
        return;
    };
    if first && let Ok(header) = Header::deserialize_from(&value) {
        contents.header = Some(header);
        return;
    }
    match value.get("v").and_then(Value::as_u64) {
        None => contents.skipped.malformed += 1,
        Some(version) if version != u64::from(VERSION) => contents.skipped.unknown_version += 1,
        Some(_) => match serde_json::from_value(value) {
            Ok(envelope) => contents.events.push(envelope),
            Err(_) => contents.skipped.unknown_event += 1,
        },
    }
}

impl Header {
    fn deserialize_from(value: &Value) -> Result<Header, serde_json::Error> {
        serde::Deserialize::deserialize(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"header":1,"file_id":"ab","role":"cli","install":"release"}"#;
    const GOOD: &str = r#"{"v":1,"ts_ms":5,"event":{"kind":"feature_error","subsystem":"canvas","code":"failed"}}"#;

    fn contents(text: &str) -> Contents {
        read(text.as_bytes()).unwrap()
    }

    #[test]
    fn lines_this_build_cannot_read_are_counted_and_the_rest_are_kept() {
        let text = [
            HEADER,
            GOOD,
            r#"{"v":2,"ts_ms":5,"event":{"kind":"feature_error"}}"#,
            r#"{"v":1,"ts_ms":5,"event":{"kind":"telepathy"}}"#,
            r#"{"v":1,"ts_ms":5,"event":{"kind":"feature_error","subsystem":"later","code":"failed"}}"#,
            "{not json",
            "[]",
            "",
            GOOD,
            r#"{"v":1,"ts_"#,
        ]
        .join("\n");
        let contents = contents(&text);
        assert_eq!(contents.header.unwrap().install, "release");
        assert_eq!(contents.events.len(), 2);
        let skipped = Skipped { unknown_version: 1, unknown_event: 2, malformed: 2, truncated: 1 };
        assert_eq!(contents.skipped, skipped);
    }

    #[test]
    fn a_field_a_newer_build_added_does_not_cost_the_event() {
        let newer = GOOD.replace(r#""code""#, r#""added_later":3,"code""#);
        assert_eq!(contents(&format!("{HEADER}\n{newer}\n")).events.len(), 1);
    }

    #[test]
    fn an_empty_file_holds_nothing() {
        assert_eq!(contents(""), Contents::default());
    }
}
