//! The Lua plugin runtime (`docs/lua-plugins.md`).

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

pub mod breaker;
mod canvas_document;
pub mod check;
pub mod command;
mod convert;
pub mod crew;
pub mod declaration;
mod diagnostics;
pub mod duration;
mod filter;
pub mod forward;
mod given;
pub mod group_change;
mod group_defaults;
pub mod host;
mod host_io;
pub mod identity;
pub mod instance;
pub mod kept_inputs;
mod link_rule;
pub mod loader;
pub mod operations;
pub mod pane_code;
pub mod pane_events;
mod pane_jobs;
pub mod pane_run;
mod pane_source;
pub mod pane_type;
mod pane_ui;
mod pattern;
mod plugin;
mod plugin_io;
mod plugin_json;
mod plugin_process;
pub mod program_type;
pub mod prompt;
mod records;
pub mod reference;
pub mod runtime;
mod sandbox;
mod source_check;
pub mod spawn_output;
pub mod store;
pub mod testing;
mod watch;
pub mod workspace;

pub use pane_ui::printable;
pub use plugin::{Captured, Interrupts, Limits, Logged};
pub use runtime::Runtime;

pub use zeno_core::plugin_manifest::{ApiVersion, PLUGIN_API, PLUGIN_API_MINIMUM};

/// The version of the Lua this crate was built with, as the interpreter itself reports it.
pub fn lua_version() -> String {
    let lua = mlua::Lua::new();
    lua.globals().get::<String>("_VERSION").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_interpreter_is_lua_5_4() {
        assert_eq!(super::lua_version(), "Lua 5.4");
    }
}
