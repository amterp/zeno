//! A pane type whose code is a program in any language (`docs/cli/pane-programs.md`).
//!
//! The program and Zeno write each other messages, a JSON object to a line. A [`Driver`] is Zeno's
//! end of that for one run of a program. It is a value with no process, thread or clock: messages
//! and what people do go in, and lines for the program and [`zeno_lua::pane_code::Update`]s for the
//! pane come out.

mod asking;
mod driver;
mod message;
mod read;
mod waiting;

pub use driver::{Driver, Limits, Machine, Opening, Program, Wake};
pub use waiting::CloseReason;

/// The version of the messages that this Zeno speaks.
pub const CONTRACT: &str = "0.1";
