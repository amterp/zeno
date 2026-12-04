//! The Lua plugin runtime (`docs/lua-plugins.md`).

pub mod breaker;
pub mod duration;
pub mod host;
pub mod store;

/// The plugin API version this build provides, which a plugin's `api` must not exceed.
pub const PLUGIN_API: u32 = 1;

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
