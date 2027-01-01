//! The core's picture of what a daemon holds, and the vocabulary it is written in.
//!
//! Three files, split by what each is allowed to know. `backend` names the things - tabs and
//! panes - in the core's own types. `event` names what can change about them. `state` folds
//! the second into the first.

pub mod backend;
pub mod event;
pub mod ordered;
pub mod restart;
pub mod state;

pub use backend::{
    Adapter, AgentFacts, ClosedPane, CopyNode, Health, Pane, PaneAsks, PaneId, PendingCompaction,
    ProgramStatus, ProgramStatuses, Resume, Snapshot, Tab, TabId, UnreadInput,
};
pub use event::{BackendEvent, Change, Restored};
pub use restart::Restart;
pub use state::Mirror;
