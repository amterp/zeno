//! Muster's API for other programs (MIP-10, Fencil: public-api-own-schema-and-version): the
//! generated messages of `proto/muster_api.proto`,
//! whose header is the API's documentation, its version rule, and the client's half of opening a
//! connection. A program written in Rust can depend on this crate; one in any other language
//! generates its own bindings from the schema.

pub mod client_name;
pub mod connection;
pub mod features;
pub mod json;
pub mod version;

mod value_json;

/// Compiled protobuf `FileDescriptorSet` for `proto/muster_api.proto`.
pub const DESCRIPTOR_SET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/muster_api.fds.bin"));

include!(concat!(env!("OUT_DIR"), "/muster.api.rs"));

impl Pane {
    pub fn is_terminal(&self) -> bool {
        matches!(self.kind, Some(pane::Kind::Terminal(_)))
    }

    pub fn canvas(&self) -> Option<&Canvas> {
        match &self.kind {
            Some(pane::Kind::Canvas(canvas)) => Some(canvas),
            _ => None,
        }
    }

    pub fn conversation(&self) -> Option<&ConversationTarget> {
        match &self.kind {
            Some(pane::Kind::Conversation(conversation)) => Some(conversation),
            _ => None,
        }
    }
}
