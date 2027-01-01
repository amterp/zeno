//! The schema that the page prints, for tests.

use boon::{Compiler, SchemaIndex, Schemas};
use serde_json::Value as Json;

pub(crate) struct Schema {
    schemas: Schemas,
    index: SchemaIndex,
}

impl Schema {
    /// What `proto/zeno_pane.schema.json` says under this name.
    pub(crate) fn of(name: &str) -> Schema {
        let path = conformance::repo_root().join("proto/zeno_pane.schema.json");
        let schema = std::fs::read_to_string(path).expect("the schema is in the repo");
        let schema = serde_json::from_str(&schema).expect("the schema is JSON");
        let mut compiler = Compiler::new();
        compiler.add_resource("zeno:///pane.json", schema).expect("the schema has a URL");
        let mut schemas = Schemas::new();
        let index = compiler.compile(&format!("zeno:///pane.json#/$defs/{name}"), &mut schemas);
        let index = index.unwrap_or_else(|wrong| panic!("{wrong:#}"));
        Schema { schemas, index }
    }

    pub(crate) fn allows(&self, message: &Json) -> bool {
        self.schemas.validate(message, self.index).is_ok()
    }
}
