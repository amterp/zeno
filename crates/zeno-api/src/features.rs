//! The fields the daemon advertises for clients of older API minors.

use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Manifest {
    /// Requests and entries the schema defines that the daemon does not serve yet: Welcome leaves
    /// them out, and the daemon refuses the requests as unsupported.
    pub unserved: Vec<String>,
    pub options: Vec<Feature>,
    pub fields: Vec<Feature>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Feature {
    /// Fully qualified protobuf field name.
    pub field: String,
    pub minor: u32,
    pub entry: String,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn serves(&self, name: &str) -> bool {
        !self.unserved.iter().any(|unserved| unserved == name)
    }
}

pub fn manifest() -> &'static Manifest {
    static MANIFEST: OnceLock<Manifest> = OnceLock::new();
    MANIFEST.get_or_init(|| {
        Manifest::parse(include_str!("../../../proto/zeno_api.features.toml"))
            .expect("the API feature manifest is valid")
    })
}
