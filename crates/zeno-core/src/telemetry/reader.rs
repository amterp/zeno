//! Reading a telemetry file that a newer build, or a machine that lost power, may have written.

use std::io::{self, BufRead};
use std::ops::{AddAssign, ControlFlow};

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

impl Skipped {
    pub fn total(self) -> u64 {
        self.unknown_version + self.unknown_event + self.malformed + self.truncated
    }
}

impl AddAssign for Skipped {
    fn add_assign(&mut self, other: Skipped) {
        self.unknown_version += other.unknown_version;
        self.unknown_event += other.unknown_event;
        self.malformed += other.malformed;
        self.truncated += other.truncated;
    }
}

pub fn read(lines: impl BufRead) -> io::Result<Contents> {
    let mut events = Vec::new();
    let (header, skipped) = each(lines, |envelope| {
        events.push(envelope);
        ControlFlow::Continue(())
    })?;
    Ok(Contents { header, events, skipped })
}

/// Hands over each event as it is read, so that a file of any size can be gone through, until
/// `take` says to stop.
pub fn each(
    mut lines: impl BufRead,
    mut take: impl FnMut(Envelope) -> ControlFlow<()>,
) -> io::Result<(Option<Header>, Skipped)> {
    let mut header = None;
    let mut skipped = Skipped::default();
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        if lines.read_until(b'\n', &mut line)? == 0 {
            return Ok((header, skipped));
        }
        if line.last() != Some(&b'\n') {
            skipped.truncated += 1;
            return Ok((header, skipped));
        }
        // Two programs that both found the last line cut short each end it.
        if line == b"\n" {
            continue;
        }
        match understood(&line, std::mem::take(&mut first), &mut skipped) {
            Some(Line::Header(found)) => header = Some(found),
            Some(Line::Event(envelope)) => {
                if take(envelope).is_break() {
                    return Ok((header, skipped));
                }
            }
            None => {}
        }
    }
}

enum Line {
    Header(Header),
    Event(Envelope),
}

fn understood(line: &[u8], first: bool, skipped: &mut Skipped) -> Option<Line> {
    let Ok(value) = serde_json::from_slice::<Value>(line) else {
        skipped.malformed += 1;
        return None;
    };
    if first && let Ok(header) = Header::deserialize_from(&value) {
        return Some(Line::Header(header));
    }
    let count = match value.get("v").and_then(Value::as_u64) {
        None => &mut skipped.malformed,
        Some(version) if version != u64::from(VERSION) => &mut skipped.unknown_version,
        Some(_) => match serde_json::from_value(value) {
            Ok(envelope) => return Some(Line::Event(envelope)),
            Err(_) => &mut skipped.unknown_event,
        },
    };
    *count += 1;
    None
}

impl Header {
    fn deserialize_from(value: &Value) -> Result<Header, serde_json::Error> {
        serde::Deserialize::deserialize(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"header":1,"file_id":"ab","role":"cli"}"#;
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
        assert_eq!(contents.header.unwrap().file_id, "ab");
        assert_eq!(contents.events.len(), 2);
        let skipped = Skipped { unknown_version: 1, unknown_event: 2, malformed: 2, truncated: 1 };
        assert_eq!(contents.skipped, skipped);
        assert_eq!(skipped.total(), 6);
    }

    #[test]
    fn an_old_header_with_an_install_name_is_still_readable() {
        let old_header = r#"{"header":1,"file_id":"ab","role":"cli","install":"my-checkout"}"#;
        assert_eq!(
            contents(&format!("{old_header}\n{GOOD}\n")),
            contents(&format!("{HEADER}\n{GOOD}\n"))
        );
    }

    #[test]
    fn reading_stops_when_told_to() {
        let text = [HEADER, GOOD, GOOD, "{not json", ""].join("\n");
        let mut taken = 0;
        let (header, skipped) = each(text.as_bytes(), |_| {
            taken += 1;
            ControlFlow::Break(())
        })
        .unwrap();
        assert!(header.is_some());
        assert_eq!((taken, skipped.total()), (1, 0));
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
