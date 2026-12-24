//! Lua given to the daemon by a request rather than found in a plugin's directory: a chunk run
//! once (`RunLua`) and a plugin loaded for a while (`WatchLua`).

use std::time::Duration;

use zeno_daemon_proto as proto;
use zeno_lua::runtime::{Call, Caller, Eval};

use super::{Asked, actions};
use crate::session::{Reply, Shared};

const SOURCE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Script {
    pub(crate) source: String,
    pub(crate) chunk_name: String,
    pub(crate) pane: Option<String>,
    pub(crate) timeout_ms: u64,
    pub(crate) json: bool,
    /// The control connection that asked, whose closing ends the script.
    pub(crate) connection: Option<super::AskedBy>,
}

impl From<proto::session_request::RunLua> for Script {
    fn from(asked: proto::session_request::RunLua) -> Self {
        let timeout_ms = match asked.timeout_ms {
            0 => proto::LUA_TIMEOUT_DEFAULT_MS,
            given => given.min(proto::LUA_TIMEOUT_MOST_MS),
        };
        Self {
            source: asked.source,
            chunk_name: if asked.chunk_name.is_empty() { "lua".into() } else { asked.chunk_name },
            pane: asked.pane,
            timeout_ms,
            json: asked.json,
            connection: None,
        }
    }
}

impl Script {
    pub(crate) fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub(crate) fn eval(&self) -> Eval {
        let call = Call {
            pane: self.pane.clone(),
            caller_pane: self.pane.clone(),
            json: self.json,
            ..Call::from(Caller::Cli)
        };
        Eval { source: self.source.clone(), chunk_name: self.chunk_name.clone(), call }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Watch {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) owner_pane: Option<String>,
    pub(crate) ttl_ms: Option<u64>,
}

impl From<proto::session_request::WatchLua> for Watch {
    fn from(asked: proto::session_request::WatchLua) -> Self {
        Self {
            name: asked.name,
            source: asked.source,
            owner_pane: asked.owner_pane,
            ttl_ms: asked.ttl_ms,
        }
    }
}

fn too_long(source: &str) -> Option<Reply> {
    (source.len() > SOURCE_BYTES).then(|| Reply::refused("the Lua code exceeds 1 MiB"))
}

/// Runs a script for control connection `script.connection`, and waits for it to end.
pub(crate) fn run(shared: &Shared, mut script: Script) -> Reply {
    if let Some(refused) = too_long(&script.source) {
        return refused;
    }
    if let Some(pane) = &script.pane {
        match shared.lock().resolve_pane_name(pane) {
            Ok(name) => script.pane = Some(name),
            Err(reason) => return reason,
        }
    }
    if let Some(connection) = script.connection {
        shared.plugins.may_ask_over(connection.id);
    }
    actions::ask(shared, Asked::RunLua(script))
}

/// Loads an ephemeral plugin.
pub(crate) fn watch(shared: &Shared, mut watch: Watch) -> Reply {
    if let Some(refused) = too_long(&watch.source) {
        return refused;
    }
    // A pane another machine runs is known here by its id alone, which the plugins' own list of
    // panes is asked about.
    if let Some(pane) = &watch.owner_pane
        && let Ok(name) = shared.lock().resolve_pane_name(pane)
    {
        watch.owner_pane = Some(name);
    }
    shared.plugins.ask(Asked::WatchLua(watch))
}
