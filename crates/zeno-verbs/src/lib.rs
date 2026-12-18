//! The rules a verb follows from its call to its one ending (`docs/contracts.md`, sections 4.3
//! to 4.5), written from the model in `docs/models/verbs.qnt`.
//!
//! Two daemons keep a record of each use of an operation's name. [`asked`] is the binding of the
//! daemon that was asked, and [`acting`] is the record of the daemon that acts. A daemon that is
//! both keeps both and follows the same rules. Nothing here reads a clock or a disk: every
//! function takes the time, and returns which records changed so the caller can write them
//! before it acts on them.

pub mod acting;
pub mod asked;
mod guard;
pub mod lines;
mod rules;
mod words;

pub use guard::{
    Episode, EpisodeFacts, EpisodeWant, Expect, Holding, HoldingRevision, PaneFacts, Scalar,
    Unless, Want, admits,
};
pub use rules::Rules;
pub use words::{Detail, Ending, Field, GuardWord, Outcome, Reason, Step, UseId, Verb};

const HOUR_MS: u64 = 60 * 60 * 1000;
