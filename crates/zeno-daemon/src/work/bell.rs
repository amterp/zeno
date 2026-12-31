//! A bell that wakes one thread.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use zeno_core::diagnostics::poison;

use super::streams::{Listener, Stream};

#[derive(Debug, Default)]
pub(super) struct Bell {
    rung: Mutex<bool>,
    rings: Condvar,
}

impl Bell {
    /// One that rings whenever the other end of `stream` did something, or the connection ended.
    pub(super) fn ringing_for(stream: &Stream) -> Arc<Bell> {
        let bell = Arc::new(Bell::default());
        stream.tell(bell.ringer());
        bell
    }

    pub(super) fn ringer(self: &Arc<Self>) -> Listener {
        let bell = Arc::clone(self);
        Listener::new(move || bell.ring())
    }

    pub(super) fn ring(&self) {
        *poison::lock(&self.rung, "work.bell") = true;
        self.rings.notify_all();
    }

    /// Waits until it has been rung since the last wait.
    pub(super) fn wait(&self, most: Option<Duration>) {
        let rung = poison::lock(&self.rung, "work.bell");
        let mut rung = match most {
            Some(most) => {
                let waited = self.rings.wait_timeout_while(rung, most, |rung| !*rung);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
            None => {
                self.rings.wait_while(rung, |rung| !*rung).unwrap_or_else(PoisonError::into_inner)
            }
        };
        *rung = false;
    }
}
