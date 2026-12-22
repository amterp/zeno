//! A test binary of its own, because the schema is loaded once per process and any other test may
//! have loaded it already.

use std::sync::Arc;

use zeno_lua::host::FakeClock;
use zeno_lua::store::MemoryStore;
use zeno_lua::testing::RecordingHost;
use zeno_lua::{Limits, Runtime};

#[test]
fn the_first_handler_is_not_charged_for_loading_the_schema() {
    assert!(!zeno_api::json::schema_is_loaded());
    let _runtime = Runtime::new(
        Box::new(RecordingHost::new()),
        Arc::new(FakeClock::new()),
        Box::new(MemoryStore::new()),
        Limits::default(),
    );
    assert!(
        zeno_api::json::schema_is_loaded(),
        "the first handler to look at a pane would load it, and be charged for it"
    );
}
