//! Which protocol minor a message needs of the daemon it is sent to.
//!
//! Linked daemons can be different builds, and a decoder that skips a field it does not know
//! would carry a verb out without the guard that field held (`docs/contracts.md`, section 4.6).
//! So the schema records the minor each field and enum value came in, as `Since 1.N` comments,
//! and a daemon asks here for the newest minor an encoded message uses before it sends one. A
//! field with no comment of its own takes the innermost message around it that has one.

use prost::bytes::Buf;
use prost::encoding::{WireType, decode_key, decode_varint};

#[derive(Debug)]
pub(crate) struct Field {
    message: &'static str,
    number: i32,
    name: &'static str,
    since: Option<u32>,
    /// Whether the field's own comment says its minor, where `since` may be its message's.
    own: bool,
    kind: Kind,
}

#[derive(Debug)]
pub(crate) enum Kind {
    Plain,
    Message(&'static str),
    Enum(&'static str),
}

#[derive(Debug)]
pub(crate) struct Value {
    of: &'static str,
    number: i32,
    name: &'static str,
    since: Option<u32>,
    /// Whether the value's own comment says its minor, where `since` may be its enum's.
    own: bool,
}

include!(concat!(env!("OUT_DIR"), "/since.rs"));

/// A minor to use for one field in place of the schema's, as `("VerbTry.left_ms", 21)`. Only a
/// test has any: it stands in for a build whose schema is a minor ahead.
pub type Instead<'a> = &'a [(String, u32)];

fn field(message: &str, number: u32) -> Option<&'static Field> {
    let number = i32::try_from(number).ok()?;
    let at = FIELDS
        .binary_search_by(|field| (field.message, field.number).cmp(&(message, number)))
        .ok()?;
    Some(&FIELDS[at])
}

fn value(of: &str, number: u64) -> Option<u32> {
    let number = i32::try_from(number).ok()?;
    VALUES.iter().find(|value| value.of == of && value.number == number)?.since
}

/// The newest minor among the fields and enum values `bytes` sets, read as the message named
/// `message` (`"VerbTry"`, without the package), nested messages included. A field the schema
/// does not have, and one that records no minor, count as 0.
pub fn newest_minor(message: &str, bytes: &[u8], instead: Instead<'_>) -> u32 {
    let mut newest = 0;
    let mut rest = bytes;
    while rest.has_remaining() {
        let Ok((number, wire)) = decode_key(&mut rest) else { break };
        let known = field(message, number);
        if let Some(known) = known {
            let named = instead
                .iter()
                .find(|(name, _)| name.strip_suffix(known.name) == Some(&format!("{message}.")))
                .map(|(_, minor)| *minor);
            newest = newest.max(named.or(known.since).unwrap_or(0));
        }
        let kind = known.map(|known| &known.kind);
        match wire {
            WireType::Varint => {
                let Ok(number) = decode_varint(&mut rest) else { break };
                if let Some(Kind::Enum(of)) = kind {
                    newest = newest.max(value(of, number).unwrap_or(0));
                }
            }
            WireType::LengthDelimited => {
                let Ok(length) = decode_varint(&mut rest) else { break };
                let Ok(length) = usize::try_from(length) else { break };
                if length > rest.len() {
                    break;
                }
                let (mut inside, after) = rest.split_at(length);
                match kind {
                    Some(Kind::Message(nested)) => {
                        newest = newest.max(newest_minor(nested, inside, instead));
                    }
                    // A repeated enum, packed.
                    Some(Kind::Enum(of)) => {
                        while let Ok(number) = decode_varint(&mut inside) {
                            newest = newest.max(value(of, number).unwrap_or(0));
                        }
                    }
                    Some(Kind::Plain) | None => {}
                }
                rest = after;
            }
            WireType::SixtyFourBit if rest.len() >= 8 => rest.advance(8),
            WireType::ThirtyTwoBit if rest.len() >= 4 => rest.advance(4),
            _ => break,
        }
    }
    newest
}

/// The fields of `message` itself that take their minor from the message around them, having
/// no `Since` comment of their own: each as its number and name. Right for a field that came
/// with its message, and wrong for one added to a message a daemon already ships.
pub fn dated_by_message(message: &str) -> Vec<(i32, &'static str)> {
    let fields = FIELDS.iter().filter(|field| field.message == message && !field.own);
    fields.map(|field| (field.number, field.name)).collect()
}

/// The values of `enum_name` itself that take their minor from the enum around them, having no
/// `Since` comment of their own: each as its number and name. Right for a value that came with
/// its enum, and wrong for one added to an enum a daemon already ships.
pub fn dated_by_enum(enum_name: &str) -> Vec<(i32, &'static str)> {
    let values = VALUES.iter().filter(|value| value.of == enum_name && !value.own);
    values.map(|value| (value.number, value.name)).collect()
}

/// The fields a message of `message` can hold, nested messages included, that record no minor:
/// each as `Message.field`.
pub fn unrecorded(message: &str) -> Vec<String> {
    let mut seen = vec![message];
    let mut missing = Vec::new();
    let mut next = 0;
    while let Some(message) = seen.get(next).copied() {
        next += 1;
        for field in FIELDS.iter().filter(|field| field.message == message) {
            if field.since.is_none() {
                missing.push(format!("{message}.{}", field.name));
            }
            match field.kind {
                Kind::Message(nested) if !seen.contains(&nested) => seen.push(nested),
                Kind::Enum(of) => {
                    let values = VALUES.iter().filter(|value| value.of == of);
                    missing.extend(
                        values
                            .filter(|value| value.since.is_none())
                            .map(|value| format!("{of}#{}", value.number)),
                    );
                }
                Kind::Message(_) | Kind::Plain => {}
            }
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;
    use crate::{Expect, VerbCancel, VerbEnded, VerbTry, verb_try};

    /// Every field a verb crosses a link in records its minor, so none can reach a daemon that
    /// would skip it.
    #[test]
    fn every_field_of_a_verb_between_daemons_records_its_minor() {
        for message in ["VerbTry", "VerbCancel", "VerbAdmitted", "VerbEnded"] {
            assert_eq!(unrecorded(message), Vec::<String>::new(), "{message}");
        }
    }

    fn guarded() -> VerbTry {
        VerbTry {
            use_id: "u1".to_string(),
            left_ms: 600_000,
            expect: Some(Expect { session: Some("s1".to_string()), ..Expect::default() }),
            verb: Some(verb_try::Verb::Clear(verb_try::Clear {
                pane: "p1".to_string(),
                then: None,
            })),
            ..VerbTry::default()
        }
    }

    #[test]
    fn a_try_needs_the_minor_verbs_came_in() {
        let bytes = guarded().encode_to_vec();
        assert_eq!(newest_minor("VerbTry", &bytes, &[]), crate::version::VERBS);
        assert_eq!(newest_minor("VerbCancel", &VerbCancel::default().encode_to_vec(), &[]), 0);
        let ended = VerbEnded { use_id: "u1".to_string(), ..VerbEnded::default() };
        assert_eq!(newest_minor("VerbEnded", &ended.encode_to_vec(), &[]), crate::version::VERBS);
    }

    /// A newer field counts only in a message that sets it, however deep it is nested.
    #[test]
    fn a_newer_field_raises_the_minor_only_where_it_is_set() {
        let newer = [("Expect.session".to_string(), 23), ("Expect.harness".to_string(), 25)];
        let bytes = guarded().encode_to_vec();
        assert_eq!(newest_minor("VerbTry", &bytes, &newer), 23);
        let unguarded = VerbTry { expect: None, ..guarded() }.encode_to_vec();
        assert_eq!(newest_minor("VerbTry", &unguarded, &newer), crate::version::VERBS);
    }

    #[test]
    fn bytes_cut_short_are_read_as_far_as_they_go() {
        let bytes = guarded().encode_to_vec();
        assert_eq!(newest_minor("VerbTry", &bytes[..3], &[]), crate::version::VERBS);
        assert_eq!(newest_minor("VerbTry", &[], &[]), 0);
    }

    #[test]
    fn dated_by_enum_lists_values_without_their_own_since_comment() {
        let values = dated_by_enum("MemberHolding.WakeState");
        assert!(values.contains(&(0, "WAKE_STATE_NONE")), "{values:?}");
        assert!(values.contains(&(4, "WAKE_STATE_HELD")), "{values:?}");
        assert!(dated_by_enum("NotAnEnum").is_empty());
    }
}
