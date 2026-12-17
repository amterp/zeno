//! How a message is carried over the command socket.
//!
//! The framing is `zeno-frame`'s, shared with the daemon's protocol. What is this protocol's
//! own is the ceiling below, and the shape of a conversation: one request per connection,
//! answered once - or, for a `WatchPanes`, answered frame after frame until one end hangs up -
//! so which end is talking is decided by who dialed.
//!
//! Re-exported here so that the CLI and the window reach the framing through the schema they
//! already share. The CLI is built from this repo but runs as whatever version somebody has on
//! their PATH, so the framing has to be something both sides agree on without negotiating.

pub use zeno_frame::{read_frame, read_frame_or_end, write_frame};

/// The most a message either way may be.
///
/// Most requests are a few hundred bytes. The largest is a canvas document, up to 12 MiB when
/// `zeno canvas open` needs a window, and the largest answer is a pane's text, one page of up
/// to 4 MiB from its daemon. This matches the daemon's own ceiling, so whatever a window takes
/// it can pass on. It is here so that a caller who is not Zeno's CLI - a port scanner, a
/// truncated write, a client built against a different schema - cannot make the app reserve a
/// gigabyte by claiming to be about to send one, and so that the CLI is protected the same way
/// from the same mistake.
pub const LARGEST_MESSAGE: u32 = 16 << 20;
