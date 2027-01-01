//! What a test needs to drive a real daemon: the daemon itself, waiting without sleeping, a
//! relay that loses answers on request, a fake agent the daemon detects, and a client of the API.

mod agents;
mod api_client;
mod clock;
mod control;
mod daemon;
mod input;
mod readable;
mod relay;
mod relay_daemon;
pub mod requests;
mod scratch;
mod scripts;
mod stream;
mod terminal;
mod until;
mod verb_pump;

pub use agents::{
    FAKE_AGENT, FAKE_WAKE_SOCKET, Layout, descendant_process_states, fake_agent_manifest,
    variant_manifest,
};
pub use api_client::{
    Api, ApiAsked, Tried, ack, history, new_pane, on_pane, post, read_pane, subscribe_to,
    test_client,
};
pub use control::{Asked, Control};
pub use daemon::{
    Daemon, EXTRAS, FIRST_ANSWER_BUDGET, LUA_CANVAS, LUA_TERMINAL, Replacing, TEST_TYPES,
    built_daemon, built_linux_daemons, daemon_data, daemon_in_app, daemon_in_bundle,
};
pub use input::Input;
pub use relay::{AnswerGate, Holding, Pump, Relay};
pub use scratch::scratch_home;
pub use scripts::{
    HeldCopies, link_or_copy_executable, script_body_path, write_local_script, write_script,
};
pub use stream::Stream;
pub use terminal::{dd, stty};
pub use until::{
    Detail, PATIENCE, until, until_exit, until_exit_within, until_file, until_some, until_within,
};
pub use verb_pump::{VerbFrame, VerbPump};
