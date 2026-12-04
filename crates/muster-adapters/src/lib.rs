//! Muster's bundled harness catalog and installation plans.

mod agy;
mod claude_code;
mod codex;

pub mod catalog;
pub mod directory;
pub mod install;

/// The inbox transport for the untyped path and inode that Muster already keeps.
pub mod inbox {
    pub use crate::claude_code::inbox::{WAKE_FAILURE_CHECK, alive, deliver, discover, inode};
}
