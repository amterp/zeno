//! zeno-cli's integration tests, as one binary rather than one per file: see docs/testing.md.

mod adapter_guide;
mod argv;
mod asking_for_a_window;
mod claude_code_hooks;
mod config_check;
mod delegation;
mod derived_harness;
mod detecting;
mod docs;
mod driving_a_window;
mod events;
mod exit_codes;
mod harness;
#[cfg(target_os = "macos")]
mod install_main;
mod left_running;
mod lua;
mod messaging;
mod open_url;
mod packages;
mod plugins;
mod schedule;
mod ssh_links;
mod telemetry;
mod two_windows;
mod ui;
mod unknown_harness;
mod upgrading;
mod usage;
mod waiting_on_agents;
mod without_a_window;
