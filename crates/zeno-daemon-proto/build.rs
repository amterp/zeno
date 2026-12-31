//! Generates the daemon protocol's types, and fixes which install this build belongs to.
//!
//! protox rather than protoc, as in zeno-proto: no binary on PATH, and nothing generated is
//! committed.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The messages a daemon writes into its persisted state as they are, so that a setting added
/// to `Settings` is kept across a restart without anyone remembering to. A new message a
/// setting uses goes here too; a new enum needs nothing, since enum fields are `i32`s, but a
/// oneof inside a persisted message is a Rust enum of its own and needs the same derive through
/// `enum_attribute`. Derived only with the `serde` feature, which only the daemon enables.
const PERSISTED: &[&str] = &[
    ".zeno.daemon.Settings",
    ".zeno.daemon.Shell",
    ".zeno.daemon.Palette",
    ".zeno.daemon.Cursor",
    ".zeno.daemon.SetTelemetry",
    ".zeno.daemon.SetCallsignPool",
    ".zeno.daemon.Label",
    ".zeno.daemon.TabColor",
    ".zeno.daemon.SshMachine",
    ".zeno.daemon.SshAssets",
    ".zeno.daemon.ConversationTarget",
    ".zeno.daemon.PaneEpisode",
    ".zeno.daemon.PaneTurn",
    ".zeno.daemon.PaneWork",
    ".zeno.daemon.PaneWait",
    ".zeno.daemon.PaneOrphan",
    ".zeno.daemon.PaneCrash",
];

mod since {
    //! The minor each field and enum value of the schema came in, from its `Since 1.N` comments,
    //! written as tables `src/since.rs` reads. A field with no comment of its own takes the
    //! innermost message around it that has one.

    use std::collections::HashMap;
    use std::fmt::Write;
    use std::path::Path;

    use prost_types::field_descriptor_proto::Type;
    use prost_types::{DescriptorProto, EnumDescriptorProto, FileDescriptorSet};

    struct Tables<'a> {
        comments: HashMap<&'a [i32], String>,
        fields: Vec<((String, i32), String)>,
        values: Vec<((String, i32), String)>,
    }

    pub(super) fn write(descriptors: &FileDescriptorSet, out: &Path) {
        let file = descriptors
            .file
            .iter()
            .find(|file| file.package() == "zeno.daemon")
            .expect("the daemon's schema is among the files compiled");
        let locations = file.source_code_info.as_ref().map(|info| info.location.as_slice());
        let comments = locations
            .unwrap_or_default()
            .iter()
            .map(|location| {
                let said = [location.leading_comments(), location.trailing_comments()].join(" ");
                (location.path.as_slice(), said)
            })
            .collect();
        let mut tables = Tables { comments, fields: Vec::new(), values: Vec::new() };
        for (index, message) in file.message_type.iter().enumerate() {
            let at = [4, i32::try_from(index).expect("few messages")];
            tables.message(message, &at, message.name(), None);
        }
        for (index, values) in file.enum_type.iter().enumerate() {
            let at = [5, i32::try_from(index).expect("few enums")];
            tables.values_of(values, &at, values.name(), None);
        }
        tables.fields.sort_by(|a, b| a.0.cmp(&b.0));
        tables.values.sort_by(|a, b| a.0.cmp(&b.0));
        let mut text = String::new();
        writeln!(text, "pub(crate) static FIELDS: &[Field] = &[").unwrap();
        for (_, field) in &tables.fields {
            writeln!(text, "    {field},").unwrap();
        }
        writeln!(text, "];\npub(crate) static VALUES: &[Value] = &[").unwrap();
        for (_, value) in &tables.values {
            writeln!(text, "    {value},").unwrap();
        }
        writeln!(text, "];").unwrap();
        std::fs::write(out.join("since.rs"), text).expect("the build directory is writable");
    }

    /// The minor a comment says, as `Since 1.N`.
    fn said(comment: &str) -> Option<u32> {
        let rest = &comment[comment.find("Since 1.")? + "Since 1.".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    }

    fn option(minor: Option<u32>) -> String {
        minor.map_or_else(|| "None".to_string(), |minor| format!("Some({minor})"))
    }

    /// A type's name as the tables key it, without the package.
    fn bare(type_name: &str) -> &str {
        type_name.trim_start_matches(".zeno.daemon.")
    }

    impl Tables<'_> {
        fn since(&self, at: &[i32], around: Option<u32>) -> Option<u32> {
            self.comments.get(at).and_then(|comment| said(comment)).or(around)
        }

        fn message(
            &mut self,
            message: &DescriptorProto,
            at: &[i32],
            name: &str,
            around: Option<u32>,
        ) {
            let around = self.since(at, around);
            for (index, field) in message.field.iter().enumerate() {
                let here = [at, &[2, i32::try_from(index).expect("few fields")]].concat();
                let kind = match field.r#type() {
                    Type::Message => format!("Kind::Message({:?})", bare(field.type_name())),
                    Type::Enum => format!("Kind::Enum({:?})", bare(field.type_name())),
                    _ => "Kind::Plain".to_string(),
                };
                let own = self.since(&here, None).is_some();
                let row = format!(
                    "Field {{ message: {name:?}, number: {}, name: {:?}, since: {}, own: {own}, \
                     kind: {kind} }}",
                    field.number(),
                    field.name(),
                    option(self.since(&here, around)),
                );
                self.fields.push(((name.to_string(), field.number()), row));
            }
            for (index, nested) in message.nested_type.iter().enumerate() {
                let here = [at, &[3, i32::try_from(index).expect("few messages")]].concat();
                self.message(nested, &here, &format!("{name}.{}", nested.name()), around);
            }
            for (index, values) in message.enum_type.iter().enumerate() {
                let here = [at, &[4, i32::try_from(index).expect("few enums")]].concat();
                self.values_of(values, &here, &format!("{name}.{}", values.name()), around);
            }
        }

        fn values_of(
            &mut self,
            values: &EnumDescriptorProto,
            at: &[i32],
            name: &str,
            around: Option<u32>,
        ) {
            let around = self.since(at, around);
            for (index, value) in values.value.iter().enumerate() {
                let here = [at, &[2, i32::try_from(index).expect("few values")]].concat();
                let own = self.since(&here, None).is_some();
                let row = format!(
                    "Value {{ of: {name:?}, number: {}, name: {:?}, since: {}, own: {own} }}",
                    value.number(),
                    value.name(),
                    option(self.since(&here, around)),
                );
                self.values.push(((name.to_string(), value.number()), row));
            }
        }
    }
}

fn main() {
    let proto = PathBuf::from("../../proto/zeno_daemon.proto");
    let root = proto.parent().expect("the schema has a directory");
    println!("cargo:rerun-if-changed={}", proto.display());
    println!("cargo:rerun-if-changed=build.rs");

    let descriptors = protox::Compiler::new([root])
        .expect("the schema's directory is readable")
        .include_source_info(true)
        .include_imports(true)
        .open_file(&proto)
        .expect("the schema compiles")
        .file_descriptor_set();
    since::write(&descriptors, &PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets it")));
    let mut config = prost_build::Config::new();
    config.skip_protoc_run();
    if std::env::var_os("CARGO_FEATURE_SERDE").is_some() {
        for &message in PERSISTED {
            // Defaults for what a file written before a field existed does not hold.
            config.message_attribute(
                message,
                "#[derive(serde::Serialize, serde::Deserialize)] #[serde(default)]",
            );
        }
        config.field_attribute(
            ".zeno.daemon.ConversationTarget.daemon",
            "#[serde(rename = \"daemon_id\")]",
        );
        // A helper's parent was its maker when the state file's format was set.
        for (field, kept) in [
            ("parent", "maker"),
            ("parent_label", "maker_label"),
            ("parent_closing", "maker_closing"),
        ] {
            config.field_attribute(
                format!(".zeno.daemon.PaneOrphan.{field}"),
                format!("#[serde(rename = \"{kept}\")]"),
            );
        }
    }
    // A handoff's pane dwarfs every other message it sends.
    config.boxed(".zeno.daemon.Handoff.message.pane");
    config.boxed(".zeno.daemon.PluginActions.link_rules");
    config.boxed(".zeno.daemon.Snapshot.settings");
    config.boxed(".zeno.daemon.TabPartRequest.request.create");
    config.boxed(".zeno.daemon.PeerReply.reply.canvas_read");
    config.boxed(".zeno.daemon.VerbEnded.detail.forwarded");
    config.boxed(".zeno.daemon.WorkAnswer.answer.list_shown");
    // A window's overlay stream queues changes, and an upsert carries a whole card.
    config.boxed(".zeno.daemon.OverlayStream.change.upsert");
    config.enum_attribute(
        ".zeno.daemon.OverlayRequest.request",
        "#[expect(clippy::large_enum_variant, reason = \"a request is never queued\")]",
    );
    config.skip_debug([".zeno.daemon.Handoff.ProgramResume"]);
    config.enum_attribute(".zeno.daemon.Handoff.ProgramResume.Framing.State", "#[derive(Debug)]");
    // Mirrors the detector's own flags, which are herdr's.
    config.message_attribute(
        ".zeno.daemon.Handoff.Detection",
        "#[expect(clippy::struct_excessive_bools, reason = \"the detector's flags, one each\")]",
    );
    // A control message is taken apart as soon as it is read, so none is held long enough for
    // its size to matter. Allowed rather than expected: whether an event or an answer is the
    // larger variant changes whenever either gains a field.
    config.enum_attribute(
        ".zeno.daemon.ControlMessage.message",
        "#[allow(clippy::large_enum_variant, reason = \"read and taken apart at once\")]",
    );
    // So is a call between linked daemons, whose carried request is its largest variant.
    config.enum_attribute(
        ".zeno.daemon.PeerCall.call",
        "#[allow(clippy::large_enum_variant, reason = \"read and taken apart at once\")]",
    );
    config.message_attribute(
        ".zeno.daemon.Pane",
        "#[expect(clippy::struct_excessive_bools, reason = \"independent facts, one each\")]",
    );
    config.message_attribute(
        ".zeno.daemon.VerbTry.Send",
        "#[expect(clippy::struct_excessive_bools, reason = \"each option is independent\")]",
    );
    config.message_attribute(
        ".zeno.daemon.PaneCan",
        "#[expect(clippy::struct_excessive_bools, reason = \"each capability is independent\")]",
    );
    // Allowed rather than expected: the attribute also reaches the message nested in it.
    config.message_attribute(
        ".zeno.daemon.MemberHolding",
        "#[allow(clippy::struct_excessive_bools, reason = \"independent facts, one each\")]",
    );
    config.message_attribute(
        ".zeno.daemon.WorkspaceSnapshot.Presentation",
        "#[expect(clippy::struct_excessive_bools, reason = \"independent facts, one each\")]",
    );
    config.compile_fds(descriptors).expect("the schema generates");

    println!("cargo:rerun-if-env-changed=ZENO_INSTALL");
    println!("cargo:rustc-env=ZENO_DAEMON_INSTALL={}", install());
    // Empty for a named install, so `install.rs` can read it in a const without parsing.
    let checkout = if std::env::var_os("ZENO_INSTALL").is_some() { "" } else { "yes" };
    println!("cargo:rustc-env=ZENO_DAEMON_INSTALL_IS_CHECKOUT={checkout}");
}

/// The install this build's daemon and clients belong to (`install.rs` says why).
///
/// `ZENO_INSTALL` names it for a build that ships. Otherwise it is this checkout: two working
/// trees built on one machine are two installs, because they are two versions of the code.
fn install() -> String {
    if let Ok(named) = std::env::var("ZENO_INSTALL") {
        assert!(
            !named.is_empty()
                && named.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "ZENO_INSTALL is {named:?}, and it names a socket file, so it has to be lowercase \
             letters, digits and hyphens."
        );
        return named;
    }
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let workspace = Path::new(&manifest).join("../..");
    let workspace = workspace.canonicalize().unwrap_or(workspace);
    let digest = Sha256::digest(workspace.as_os_str().as_encoded_bytes());
    let mut name = String::from("dev-");
    for byte in &digest[..6] {
        write!(name, "{byte:02x}").expect("writing to a String cannot fail");
    }
    name
}
