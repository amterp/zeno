//! What a test needs to drive a real daemon: the daemon itself, waiting without sleeping, a
//! relay that loses answers on request, a fake agent the daemon detects, and a client of the API.

mod agents;
mod api_client;
mod control;
mod daemon;
mod input;
mod relay;
mod relay_daemon;
pub mod requests;
mod stream;
mod terminal;
mod until;
mod verb_pump;

pub use agents::{FAKE_INBOX, Layout, fake_agent_manifest, variant_manifest};
pub use api_client::{
    Api, ApiAsked, Tried, ack, history, new_pane, on_pane, post, read_pane, subscribe_to,
    test_client,
};
pub use control::{Asked, Control};
pub use daemon::{
    DAEMON_DATA, Daemon, EXTRAS, FIRST_ANSWER_BUDGET, Replacing, built_daemon, built_linux_daemons,
};
pub use input::Input;
pub use relay::{AnswerGate, Holding, Pump, Relay};
pub use stream::Stream;
pub use terminal::stty;
pub use until::{
    Detail, PATIENCE, until, until_exit, until_exit_within, until_file, until_some, until_within,
};
pub use verb_pump::{VerbFrame, VerbPump};
