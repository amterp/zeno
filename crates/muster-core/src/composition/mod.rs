//! What Muster itself decided: which daemons are attached, and which tabs a window shows.
//!
//! The only thing Muster owns rather than mirrors, and so the only thing worth writing
//! down: everything else it holds is derived from a daemon and can be asked for again
//! (`docs/architecture.md`, durability). That is why `record` is records and nothing else -
//! no closures, no handles, no view objects, nothing a file cannot hold. It is a few
//! hundred bytes, and its smallness is the point.
//!
//! It is also the one piece nobody else can save. A daemon's own export is scoped to
//! itself and structurally cannot describe a window spanning a laptop and a devenv, because
//! neither daemon knows the other exists.
//!
//! A window holds an ordered list of Muster tabs and shows one of them (MIP-2, Fencil:
//! muster-units-window-tab-pane). A tab holds a
//! region per machine that has panes in it, which is one region for every tab until somebody
//! groups two: a region is that machine's part of the tab, and the pane its keyboard was on.
//! How the tab is arranged is daemon truth, one tree over every machine it spans that each part
//! keeps a copy of (MIP-8, `crate::spanning`; Fencil:
//! spanning-tab-replicated-tree-with-foreign-leaves). Muster owns no tree of its own, because
//! owning one
//! is what would make it a multiplexer (a non-goal); a region's weight arranges only a tab whose
//! machines are too old to keep that tree.
//!
//! One window's worth of tabs, because there is one window. A second window keeps a list of its
//! own and leaves the daemons where they are - which daemons are attached is not a window's
//! business. Which window a tab belongs to is `holding`: a record every window shares, because
//! no tab may be in two of them.
//!
//! `saved` is what that smallness buys: the records write to a few hundred bytes of TOML and
//! read back, so a window reopens onto the tabs it was showing, in the order somebody put them
//! in. It writes intent and never observation - the tab that was
//! chosen, not what was in it - so what comes back is a wish that gets checked against what
//! the daemons turn out to hold.
//!
//! `view` is the other half: what those records plus a daemon's mirror add up to on screen.
//! Kept apart because they are owned differently - the records are Muster's decisions and
//! survive a restart, and a view is derived, disposable, and correct only for as long as
//! the mirror behind it is.

pub mod holding;
pub mod presentation;
pub mod record;
pub mod saved;
pub mod view;
pub mod workspace;

pub use holding::{HeldWindow, Holders, Taker, WindowName};
pub use presentation::{FontSizeChange, FontSizes, Frame, Presentation};
pub use record::{
    Composition, Daemon, DaemonId, Endpoint, MusterTab, PaneKey, Region, RegionId, TabKey,
};
pub use saved::{Restorable, Saved, SavedRegion, SavedTab};
pub use view::{Rect, Step, View, ViewFloat, ViewMachine, ViewPane, ViewTree, places_in};
