//! Every message in the API's schema is one a program can send or be sent.
//!
//! The schema holds only what a program is promised (`docs/contracts.md`, section 6.5). A message
//! reachable from no request, answer or event is one only a daemon used, which belongs in the
//! daemon's own protocol, or one nothing uses.

use muster_baseline::{compile, messages, proto_dir, reachable};

/// What crosses an API connection: the handshake each way, a request, and everything a daemon
/// says after its Welcome.
const WIRE: [&str; 4] = [
    "muster.api.Hello",
    "muster.api.HelloAnswer",
    "muster.api.Request",
    "muster.api.DaemonMessage",
];

#[test]
fn every_message_is_reachable_from_a_request_an_answer_or_an_event() {
    let schema = compile(&proto_dir(), "muster_api.proto");
    let used = reachable(&schema, &WIRE);
    let unused: Vec<String> =
        messages(&schema).into_iter().filter(|message| !used.contains(message)).collect();
    assert!(
        unused.is_empty(),
        "proto/muster_api.proto holds messages no request, answer or event can carry:\n  - {}\n  \
         Impact: the schema promises programs something no program can use.\n  Fix: delete the \
         message, or if only a daemon sends it, move it to proto/muster_daemon.proto.",
        unused.join("\n  - ")
    );
}
