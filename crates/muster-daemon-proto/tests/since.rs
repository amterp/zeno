//! A field or enum value added to a verb's schema after it shipped says its own minor.
//!
//! A daemon refuses a verb whose fields or enum values its linked daemon is too old to read
//! (`docs/contracts.md`, section 4.6), by the minor each `Since 1.N` comment records. A field or
//! enum value with no comment takes its enclosing message's or enum's minor, which is right only
//! while the whole declaration is new. Once a daemon ships the message or enum, a member added
//! without a comment of its own would be dated as old as the declaration, and sent to daemons that
//! do not recognize it.

use muster_baseline::{compile, enum_value_numbers, field_numbers, proto_dir, reachable};
use muster_daemon_proto::since::{dated_by_enum, dated_by_message};
use muster_daemon_proto::version::PROTOCOL;

/// What crosses a link for a verb.
const VERBS: [&str; 4] = [
    "muster.daemon.VerbTry",
    "muster.daemon.VerbCancel",
    "muster.daemon.VerbAdmitted",
    "muster.daemon.VerbEnded",
];

#[test]
fn a_field_added_to_a_shipped_verb_message_says_its_own_minor() {
    let baseline = format!("muster_daemon.v{}.baseline.proto", PROTOCOL.major);
    let (before, after) =
        (compile(&proto_dir(), &baseline), compile(&proto_dir(), "muster_daemon.proto"));
    let mut undated = Vec::new();
    for message in reachable(&after, &VERBS) {
        // A message the baseline lacks is new whole, and its own comment dates every field.
        let Some(shipped) = field_numbers(&before, &message) else { continue };
        let bare = message.trim_start_matches("muster.daemon.");
        let added =
            dated_by_message(bare).into_iter().filter(|(number, _)| !shipped.contains(number));
        undated.extend(added.map(|(_, name)| format!("{bare}.{name}")));
    }
    assert!(
        undated.is_empty(),
        "proto/muster_daemon.proto adds fields to messages the last release shipped, with no \
         `Since 1.N` comment of their own:\n  - {}\n  Impact: each is dated as old as its message, \
         so a verb that sets it is sent to linked daemons that skip the field and act without \
         it.\n  Fix: put `Since {}.{}` in the comment above each field.",
        undated.join("\n  - "),
        PROTOCOL.major,
        PROTOCOL.minor
    );
}

#[test]
fn an_enum_value_added_to_a_shipped_verb_enum_says_its_own_minor() {
    let baseline = format!("muster_daemon.v{}.baseline.proto", PROTOCOL.major);
    let (before, after) =
        (compile(&proto_dir(), &baseline), compile(&proto_dir(), "muster_daemon.proto"));
    let mut undated = Vec::new();
    for enum_name in reachable(&after, &VERBS) {
        // An enum the baseline lacks is new whole, and its own comment dates every value.
        let Some(shipped) = enum_value_numbers(&before, &enum_name) else { continue };
        let bare = enum_name.trim_start_matches("muster.daemon.");
        let added = dated_by_enum(bare).into_iter().filter(|(number, _)| !shipped.contains(number));
        undated.extend(added.map(|(_, name)| format!("{bare}.{name}")));
    }
    assert!(
        undated.is_empty(),
        "proto/muster_daemon.proto adds enum values to enums the last release shipped, with no \
         `Since 1.N` comment of their own:\n  - {}\n  Impact: each is dated as old as its enum, \
         so a verb that sets it is sent to linked daemons that do not recognize the value.\n  \
         Fix: put `Since {}.{}` in the comment above each enum value.",
        undated.join("\n  - "),
        PROTOCOL.major,
        PROTOCOL.minor
    );
}
