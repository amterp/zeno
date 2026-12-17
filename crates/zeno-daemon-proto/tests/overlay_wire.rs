//! The public API's overlay messages read and write the same bytes as the daemon's.
//!
//! The daemon serves `ui.put_overlay` by re-encoding the API's spec as its own and validating
//! that, so every message and enum the two schemas share by name must agree on field names,
//! numbers, types and enum values. A drift here would make the API mean something else on arrival.

use prost_types::{DescriptorProto, EnumDescriptorProto, FileDescriptorSet};
use zeno_baseline::{compile, proto_dir};

const SHARED_REQUESTS: [&str; 4] =
    ["PutOverlay", "RemoveOverlay", "RespondOverlay", "AckSubmission"];

fn file(set: &FileDescriptorSet) -> &prost_types::FileDescriptorProto {
    set.file.iter().last().expect("the schema compiles to a file")
}

fn is_shared(name: &str) -> bool {
    name.starts_with("Overlay") || SHARED_REQUESTS.contains(&name)
}

fn shape_of_message(message: &DescriptorProto, package: &str) -> Vec<String> {
    message
        .field
        .iter()
        .map(|field| {
            format!(
                "{} {} {:?} {:?} {} {}",
                field.name(),
                field.number(),
                field.r#type(),
                field.label(),
                field.proto3_optional(),
                field.type_name().replace(package, "")
            )
        })
        .collect()
}

fn shape_of_enum(value: &EnumDescriptorProto) -> Vec<String> {
    value.value.iter().map(|v| format!("{} {}", v.name(), v.number())).collect()
}

#[test]
fn the_apis_overlay_messages_are_the_daemons_on_the_wire() {
    let daemon = compile(&proto_dir(), "zeno_daemon.proto");
    let api = compile(&proto_dir(), "zeno_api.proto");
    let (daemon, api) = (file(&daemon), file(&api));
    let mut compared = 0;
    for message in api.message_type.iter().filter(|m| is_shared(m.name())) {
        let theirs = daemon
            .message_type
            .iter()
            .find(|m| m.name() == message.name())
            .unwrap_or_else(|| panic!("zeno_daemon.proto has no {}", message.name()));
        assert_eq!(
            shape_of_message(message, ".zeno.api."),
            shape_of_message(theirs, ".zeno.daemon."),
            "{} differs between the schemas",
            message.name()
        );
        compared += 1;
    }
    for value in api.enum_type.iter().filter(|e| is_shared(e.name())) {
        let theirs = daemon
            .enum_type
            .iter()
            .find(|e| e.name() == value.name())
            .unwrap_or_else(|| panic!("zeno_daemon.proto has no {}", value.name()));
        assert_eq!(shape_of_enum(value), shape_of_enum(theirs), "{} differs", value.name());
        compared += 1;
    }
    assert!(compared >= 25, "only {compared} overlay types were compared");
}
