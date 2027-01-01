//! Generates Zeno's message types from the committed schema.
//!
//! protox rather than protoc: it is a protobuf compiler written in Rust, so `cargo build`
//! needs no binary on PATH and rust-analyzer keeps working in a bare checkout. The Swift
//! side has no equivalent and uses swift-protobuf's own protoc, which `./dev` builds from
//! source - but both sides compile the same committed `.proto`, so neither can drift from
//! it or from each other.
//!
//! Nothing generated is committed. Cargo's own freshness tracking is the staleness check
//! on this side: touch the schema and the next build regenerates.

use std::path::PathBuf;

fn main() {
    let proto = PathBuf::from("../../proto/zeno.proto");
    let root = proto.parent().expect("the schema has a directory");
    println!("cargo:rerun-if-changed={}", proto.display());
    println!("cargo:rerun-if-changed=build.rs");

    let descriptors = protox::compile([&proto], [root]).expect("the schema compiles");
    let mut config = prost_build::Config::new();
    // protox already parsed it; without this prost goes looking for a protoc binary that
    // this build deliberately does not require.
    config.skip_protoc_run();
    // Every response is returned by value, including the one answering a keystroke, so the
    // size of the largest variant is paid on every request rather than on the one that needs
    // it. Appearance is that variant several times over - eight colours, a family name and a
    // palette - and is read exactly once, at launch. Boxing puts the cost where it belongs.
    // The Swift side needs no equivalent: swift-protobuf's messages are already references.
    config.boxed("Response.payload.appearance");
    // A window's view holds its whole split tree and tab metadata, and is only read on a
    // ReadWindow request; keeping it inline enlarges every Response returned by value.
    config.boxed("Window.view");
    config.boxed("Window.quick_terminal");
    config.boxed("Window.arranged_tree");
    config.boxed("RosterChanged.quick_terminal");
    // The same argument on the other side of the seam, and it bites harder there. Every event
    // is built by value, most of them are one pane's state change, and an agent transition is
    // supposed to cost that transition (`architecture.md`, fast is a feature). Appearance is
    // the largest variant by several times over and is sent when somebody saves a file.
    config.boxed("Event.payload.appearance_changed");
    // A pane's state change is that common event, and most panes have no session to resume, so
    // the resume is boxed rather than the state change: absent, it costs a pointer.
    config.boxed("PaneStateChanged.resume");
    // Unread input is rare too; keeping it inline enlarges every event carrying a pane state.
    config.boxed("PaneStateChanged.unread_input");
    config.boxed("PaneStateChanged.asks");
    // And the thresholds, which only a pane on a daemon that says them carries.
    config.boxed("PaneStateChanged.thresholds");
    // And a program's progress, which few panes report.
    config.boxed("PaneStateChanged.progress");
    // And an agent's facts, which grow with each reported field and would otherwise enlarge every
    // event on the seam.
    config.boxed("PaneStateChanged.facts");
    config.boxed("PaneStateChanged.program_status");
    config.boxed("PaneStateChanged.episodes");
    // A thread is mostly messages, but its dividers, merged changes and folds are rows too, and
    // a message row carries its body and its answers: boxed, the small rows stay small.
    config.boxed("ConversationRow.kind.message");
    config.message_attribute(
        "ConversationMessage",
        "#[expect(clippy::struct_excessive_bools, reason = \"independent facts, one each\")]",
    );
    for message in ["RosterPane", "RosterTab", "PaneStateChanged", "PaneCan"] {
        config.message_attribute(
            message,
            "#[expect(clippy::struct_excessive_bools, reason = \"independent facts, one each\")]",
        );
    }
    config.compile_fds(descriptors).expect("the schema generates");
}
