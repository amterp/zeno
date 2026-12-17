//! Agents' messages to each other (MIP-4, Fencil: zeno-msg-in-daemon-crate): who takes part,
//! which groups they are in, each group's
//! log, what each participant has read, and whom a new message should wake.
//!
//! Everything here is a function of that state and what a caller asks. How to reach a
//! participant, whether it is still there, and where the logs are kept belong to whatever hosts
//! this - zeno-daemon, over its sockets and its disk - and reach it through [`Store`] and
//! [`Presence`], or leave it as a [`Wake`] for the host to deliver. So a pane is an address the
//! crate knows only by name, as it knows a wake socket only by path; it names no tab or window, and
//! its tests run with no daemon.

mod across;
mod entry;
mod names;
mod operations;
mod policy;
mod refusal;
mod service;
mod store;

pub use across::{
    Answered, Applied, Away, CAUGHT_BYTES, Call, Caught, Folded, Found, HumanHome, Peer, Reply,
    Route, Settle, Settled, Tell, heard,
};
pub use entry::{
    Answering, AuthorKind, Change, Entry, OperationId, PostedDelivery, Raised, What, stood_down_by,
};
pub use names::{
    HUMAN, LONGEST_GROUP, ZENO, asked_of, check_group, check_participant, default_name, is_human,
    is_machine, is_zeno, pair_group, split_machine,
};
pub use operations::{OPERATION_RETENTION_MS, Repeat};
pub use policy::{Delivery, GroupDefaults, Policy, PolicyFields};
pub use refusal::{Action, Refusal};
pub use service::{
    Acked, Activity, AnsweredWait, BannerAnswer, Caller, CanvasPost, Changed, Closer, Deleted,
    Draft, Forgot, GroupSummary, Holding, HumanWhoState, Joined, Left, Liveness, Member, Messaging,
    Notice, Operation, Page, Paged, PaneClosed, Participant, Posted, Presence, Reach, Read,
    Removed, Ringable, Sole, Unread, Via, Waited, Waiting, Wake, WakeSocket, ZenoPost, renamed_on,
};
pub use store::{GroupRecord, Log, Memory, Operated, Saved, Sent, Store};

/// The largest message body, in bytes. A daemon frame may be 16 MiB, and a message is meant to
/// be read by a model, so this leaves room for everything else a frame carries.
pub const LARGEST_BODY: usize = 1024 * 1024;

/// How many answers a question may offer, and how long each may be in bytes: each is drawn as a
/// button under the message (MIP-9, section 6; Fencil: question-offered-answers-and-fill-reply).
pub const MOST_ANSWERS: usize = 6;
pub const LONGEST_ANSWER: usize = 120;
