//! The workstation's windows, as the daemon that owns them keeps them.
//!
//! Which window holds each tab, in what order, which tab each shows and where each window
//! sits (Fencil `local-daemon-workspace-state`). Only the local daemon an app hands its SSH
//! configuration to owns one; a daemon reached over SSH holds panes and nothing about windows.

#![cfg_attr(not(test), expect(dead_code, reason = "nothing outside the tests builds a state yet"))]

mod state;
