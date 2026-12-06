//! The Lua plugin runtime (`docs/lua-plugins.md`).

pub mod breaker;
pub mod check;
pub mod command;
mod convert;
pub mod duration;
mod filter;
mod group_defaults;
pub mod host;
pub mod loader;
pub mod operations;
mod pattern;
mod plugin;
pub mod runtime;
mod sandbox;
pub mod store;
pub mod testing;
mod watch;

use std::fmt;
use std::str::FromStr;

pub use plugin::{Captured, Limits, Logged};
pub use runtime::Runtime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: u32,
    minor: u32,
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

impl FromStr for ApiVersion {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        fn component(text: &str) -> Option<u32> {
            if text.bytes().all(|byte| byte.is_ascii_digit()) { text.parse().ok() } else { None }
        }

        let error = "`api` must be a version string such as \"0.2\"";
        let (major, minor) = text.split_once('.').ok_or(error)?;
        Ok(Self { major: component(major).ok_or(error)?, minor: component(minor).ok_or(error)? })
    }
}

pub const PLUGIN_API: ApiVersion = ApiVersion { major: 0, minor: 2 };
pub const PLUGIN_API_MINIMUM: ApiVersion = ApiVersion { major: 0, minor: 2 };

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
