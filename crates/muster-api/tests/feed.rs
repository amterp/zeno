//! The API messages one daemon feeds another stay readable across builds, whatever the API's own
//! version rule lets through.
//!
//! Linked daemons read each other's panes and shared groups as API messages carried inside the
//! link, under the daemon protocol's version rule (`docs/contracts.md`, section 6.5). The API's
//! own check lets a break through once `SERVES_FROM` has moved past the baseline, since a daemon
//! then refuses the programs it would mis-decode. A linked daemon is not refused: the link is
//! gated by the daemon protocol alone. So the messages the feed carries get a stricter check
//! here: no break at all against the baseline, from the first baseline whose daemon has the feed.
//!
//! One baseline is kept, so this holds the feed to the last published schema and not to every
//! older daemon still linked.

use std::collections::BTreeSet;

use muster_baseline::{breaks_within, compile, proto_dir, reachable, recorded_version};
use muster_daemon_proto::version::{API_OVER_LINK, PROTOCOL};

/// What crosses a link whole: the handshake each way, everything a daemon says after it, and
/// the requests one daemon sends another: its subscription and pane reads, every pane request
/// (a program's request about a pane there is carried as it was asked), a page of a group's
/// history and a plugin's action.
const FEED: [&str; 8] = [
    "muster.api.Hello",
    "muster.api.HelloAnswer",
    "muster.api.DaemonMessage",
    "muster.api.ApiRequest",
    "muster.api.PaneRequest",
    "muster.api.History",
    "muster.api.RunPluginAction",
    "muster.api.RunPluginCommand",
];

/// The messages those requests are wrapped in. Their own fields cross a link, and the other
/// requests they can hold do not: a daemon is refused every `msg` request that writes.
const ENVELOPES: [&str; 3] =
    ["muster.api.Request", "muster.api.MsgRequest", "muster.api.PluginRequest"];

/// `fed`, with the envelopes' own fields.
fn with_envelopes(mut fed: BTreeSet<String>) -> BTreeSet<String> {
    fed.extend(ENVELOPES.iter().map(|name| (*name).to_string()));
    fed
}

/// Whether `breaks`, found in the feed's messages against the API's baseline, may stand, when
/// the daemon published with that baseline spoke protocol minor `baseline_minor`.
fn feed_rule(baseline_minor: u32, breaks: &[String]) -> Result<(), String> {
    // A daemon from before the feed is shown as too old and read by nobody, so nothing it wrote
    // is mis-decoded.
    if breaks.is_empty() || baseline_minor < API_OVER_LINK {
        return Ok(());
    }
    Err(format!(
        "proto/muster_api.proto no longer reads what a linked daemon of the baseline feeds this \
         one:\n  - {}\n  Impact: this daemon mis-decodes the panes and groups of a linked daemon \
         from the last release, silently, since a link is not refused by API version.\n  Fix: \
         give the changed field a new number and reserve the old one; raising SERVES_FROM does \
         not excuse a break here.",
        breaks.join("\n  - ")
    ))
}

#[test]
fn the_feed_between_daemons_reads_everything_the_baseline_fed() {
    let daemon_baseline = format!("muster_daemon.v{}.baseline.proto", PROTOCOL.major);
    let text = std::fs::read_to_string(proto_dir().join(&daemon_baseline))
        .unwrap_or_else(|error| panic!("{daemon_baseline}: {error}"));
    let (_, baseline_minor) = recorded_version(&text)
        .unwrap_or_else(|| panic!("{daemon_baseline} does not say which version it is"));
    let api_baseline = format!("muster_api.v{}.baseline.proto", muster_api::version::API.major);
    let before = compile(&proto_dir(), &api_baseline);
    let after = compile(&proto_dir(), "muster_api.proto");
    let fed = with_envelopes(reachable(&before, &FEED));
    if let Err(why) = feed_rule(baseline_minor, &breaks_within(&before, &after, &fed)) {
        panic!("{why}");
    }
}

#[test]
fn a_break_in_the_feed_stands_only_against_a_daemon_from_before_the_feed() {
    let moved = ["muster.api.Pane.state (field 4) was Int32 and is now String".to_string()];
    assert!(feed_rule(API_OVER_LINK - 1, &moved).is_ok());
    assert!(feed_rule(API_OVER_LINK, &moved).is_err());
    assert!(feed_rule(API_OVER_LINK + 3, &[]).is_ok());
}

/// The filter finds a break in a message the feed carries, the envelope of a request included.
#[test]
fn only_breaks_in_messages_the_feed_carries_are_counted() {
    let before = compile(&proto_dir(), "muster_api.proto");
    let mut after = before.clone();
    let api = after.file.iter_mut().find(|file| file.package() == "muster.api").unwrap();
    for name in ["Pane", "Request"] {
        let message = api.message_type.iter_mut().find(|message| message.name() == name).unwrap();
        message.field.remove(0);
    }
    let fed = with_envelopes(reachable(&before, &FEED));
    let found = breaks_within(&before, &after, &fed);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().any(|line| line.starts_with("muster.api.Pane.")), "{found:?}");
    assert!(found.iter().any(|line| line.starts_with("muster.api.Request.")), "{found:?}");
}
