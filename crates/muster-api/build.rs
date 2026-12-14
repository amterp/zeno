//! Generates the API's types from `proto/muster_api.proto`, with protox rather than protoc as
//! muster-daemon-proto does: no binary on PATH, and nothing generated is committed.

use std::path::PathBuf;

fn main() {
    let proto = PathBuf::from("../../proto/muster_api.proto");
    let root = proto.parent().expect("the schema has a directory");
    println!("cargo:rerun-if-changed={}", proto.display());
    println!("cargo:rerun-if-changed=build.rs");
    let descriptors = protox::compile([&proto], [root]).expect("the schema compiles");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    std::fs::write(out_dir.join("muster_api.fds.bin"), prost::Message::encode_to_vec(&descriptors))
        .expect("the compiled descriptor set is written");
    let mut config = prost_build::Config::new();
    config.skip_protoc_run();
    // A pane outweighs every other event, and events wait in a queue per subscription.
    config.boxed(".muster.api.PaneAppeared.pane");
    config.boxed(".muster.api.PaneChanged.pane");
    // One daemon in a window keeps a workspace, and the others' snapshots should not carry its size.
    config.boxed(".muster.api.Snapshot.workspace");
    // Requests are read and handled on the connection, so their guards can stay inline.
    for request in [".muster.api.MsgRequest.request", ".muster.api.WorkspaceRequest.request"] {
        config.enum_attribute(
            request,
            "#[expect(clippy::large_enum_variant, reason = \"a request is never queued\")]",
        );
    }
    for name in
        [".muster.api.Pane", ".muster.api.PaneCan", ".muster.api.WorkspaceSnapshot.Presentation"]
    {
        config.message_attribute(
            name,
            "#[expect(clippy::struct_excessive_bools, reason = \"each field is independent\")]",
        );
    }
    config.btree_map([".muster.api.Places.places"]);
    config.compile_fds(descriptors).expect("the schema generates");
}
