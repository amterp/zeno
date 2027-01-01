//! What a running program has to tell the code that started it.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;
use zeno_lua::host::{IoFailure, OutputStream, Spawn, SpawnBatch, SpawnExit};
use zeno_lua::spawn_output::SpawnOutput;

use crate::clock;

/// Keeps what a program has to tell until the code takes it.
pub(crate) struct Reports {
    waiting: Mutex<Waiting>,
    /// Told when there is something to take, once until it is taken.
    wake: Box<dyn Fn() + Send + Sync>,
    began: Instant,
}

struct Waiting {
    output: SpawnOutput,
    reported: Reported,
    woken: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Reported {
    /// Whether the program could be started, for code that awaits it.
    pub(crate) start: Option<Result<(), IoFailure>>,
    pub(crate) batches: Vec<SpawnBatch>,
    pub(crate) exit: Option<SpawnExit>,
}

impl std::fmt::Debug for Reports {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Reports").finish_non_exhaustive()
    }
}

impl Reports {
    pub(crate) fn new(
        request: &Spawn,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Reports, IoFailure> {
        let waiting = Waiting {
            output: SpawnOutput::new(request)?,
            reported: Reported::default(),
            woken: false,
        };
        Ok(Reports { waiting: Mutex::new(waiting), wake, began: clock::machine_now() })
    }

    pub(crate) fn take(&self) -> Reported {
        let mut waiting = self.lock();
        waiting.woken = false;
        std::mem::take(&mut waiting.reported)
    }

    pub(crate) fn started(&self, start: Result<(), IoFailure>) {
        let mut waiting = self.lock();
        waiting.reported.start = Some(start);
        self.notify(waiting);
    }

    pub(crate) fn read(&self, stream: OutputStream, bytes: &[u8]) {
        let now = self.now();
        self.lock().output.read(stream, bytes, now);
    }

    /// False while output that may not be dropped waits to be taken.
    pub(crate) fn has_room(&self) -> bool {
        !self.lock().output.is_full()
    }

    pub(crate) fn close(&self, stream: OutputStream) {
        let now = self.now();
        self.lock().output.close(stream, now);
    }

    /// Reports the lines whose time has come, unless earlier ones have not been taken. Gives how
    /// long until the next are due.
    pub(crate) fn deliver_ready(&self) -> Option<Duration> {
        let mut waiting = self.lock();
        if waiting.woken {
            return None;
        }
        let now = self.now();
        waiting.reported.batches = waiting.output.take_ready(now, false);
        if waiting.reported.batches.is_empty() {
            return waiting.output.next().map(|due| due.saturating_sub(now));
        }
        self.notify(waiting);
        None
    }

    pub(crate) fn finished(&self, exit: SpawnExit) {
        let mut waiting = self.lock();
        let batches = waiting.output.take_ready(self.now(), true);
        waiting.reported.batches.extend(batches);
        waiting.reported.exit = Some(exit);
        self.notify(waiting);
    }

    fn notify(&self, mut waiting: MutexGuard<'_, Waiting>) {
        let first = !std::mem::replace(&mut waiting.woken, true);
        drop(waiting);
        if first {
            (self.wake)();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        poison::lock(&self.waiting, "program.reports")
    }

    fn now(&self) -> Duration {
        self.began.elapsed()
    }
}
