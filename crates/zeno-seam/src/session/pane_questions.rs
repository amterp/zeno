//! What the code of a pane's type asks the person (`docs/pane-types.md`, section 4.3): the window
//! that shows the pane draws the question, as it draws a plugin's.

use zeno_core::composition::{DaemonId, PaneKey, WindowName};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::mirror::backend::PaneId;
use zeno_daemon_client::control::PaneQuestionAsked;

use super::{SESSION, Session};
use crate::ffi;
use crate::handler::plugin_prompt_message;
use crate::proto::{self, event};

/// Where the person sees a pane.
enum ShownIn {
    Window(WindowName),
    QuickTerminal,
}

/// Runs on the daemon's reader thread, so that a withdrawal is never drawn before its question.
pub(super) fn asked(daemon: &DaemonId, asked: PaneQuestionAsked) {
    let pane = PaneKey::new(daemon, &PaneId::new(&asked.ask.pane));
    let shown_in = poison::lock(&SESSION, "session").shows(&pane);
    let (Some(shown_in), Some(prompt)) = (shown_in, asked.prompt()) else {
        return asked.taken(false);
    };
    log::info(
        "pane_question.shown",
        fields! { "daemon" => daemon.to_string(), "pane" => pane.pane.to_string() },
    );
    asked.taken(true);
    let question = |in_quick_terminal| {
        proto::Event::new(event::Payload::PaneQuestion(proto::PaneQuestion {
            pane_id: pane.pane.to_string(),
            prompt: Some(plugin_prompt_message(daemon, prompt)),
            in_quick_terminal,
        }))
    };
    ffi::emit(&match shown_in {
        ShownIn::Window(window) => question(false).for_window(window.as_str()),
        ShownIn::QuickTerminal => question(true),
    });
}

pub(super) fn withdrawn(daemon: &DaemonId, id: u64) {
    ffi::emit(&proto::Event::new(event::Payload::PaneQuestionWithdrawn(
        proto::PaneQuestionWithdrawn { daemon_id: daemon.to_string(), id },
    )));
}

impl Session {
    /// Where the person sees `pane`, or would once its tab comes forward. None for a pane in a
    /// hidden tab, or in one that no open window here holds.
    fn shows(&self, pane: &PaneKey) -> Option<ShownIn> {
        if self.quick_terminal.showing() == Some(pane) {
            return Some(ShownIn::QuickTerminal);
        }
        let window = self.window_floating(pane).or_else(|| {
            let backend = self.backends.get(&pane.daemon)?;
            let tab = poison::lock(&backend.mirror, "mirror").pane(&pane.pane)?.tab.clone();
            self.window_holding(&tab)
        })?;
        self.reachable(window, pane).then(|| ShownIn::Window(self.windows[window].name.clone()))
    }
}
