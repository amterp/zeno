//! A pane type whose code is a program in any language (`docs/cli/pane-programs.md`).
//!
//! The program and Zeno write each other messages, a JSON object to a line. A [`Driver`] is Zeno's
//! end of that for one run of a program. It is a value with no process or thread, and its clock is
//! given to it: messages and what people do go in, and lines for the program and [`zeno_lua::pane_code::Update`]s for the
//! pane come out.

mod asking;
mod driver;
mod message;
mod read;
mod reply;
mod request;
#[cfg(test)]
mod schema;
mod under_way;
mod waiting;

pub use driver::{Driver, HandledKey, Limits, Machine, Opening, Program, Wake, Wants};
pub use reply::Reply;
pub use request::Work;
