use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};

use zeno_core::composition::{Saved, saved};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;

static WRITER: LazyLock<Arc<Writer>> = LazyLock::new(|| {
    let writer = Arc::new(Writer::default());
    let worker = Arc::clone(&writer);
    std::thread::Builder::new()
        .name("arrangement-writer".into())
        .spawn(move || worker.run(write))
        .expect("start the arrangement writer");
    writer
});

#[derive(Clone, Debug)]
pub(super) struct Arrangement {
    pub(super) path: String,
    latest: Option<Arc<Snapshot>>,
}

#[derive(Debug)]
struct Snapshot {
    saved: Saved,
    failed: AtomicBool,
}

impl Arrangement {
    pub(super) fn at(path: &str) -> Self {
        Self { path: path.to_string(), latest: None }
    }

    pub(super) fn save(&mut self, saved: Saved) {
        if self
            .latest
            .as_ref()
            .is_some_and(|latest| latest.saved == saved && !latest.failed.load(Ordering::Relaxed))
        {
            return;
        }
        let snapshot = Arc::new(Snapshot { saved, failed: AtomicBool::new(false) });
        self.latest = Some(Arc::clone(&snapshot));
        WRITER.queue(self.path.clone(), snapshot);
    }

    pub(super) fn latest(&self) -> Option<Saved> {
        self.latest.as_ref().map(|snapshot| snapshot.saved.clone())
    }
}

#[derive(Default)]
struct Writer {
    state: Mutex<State>,
    change: Condvar,
}

#[derive(Default)]
struct State {
    pending: VecDeque<(String, Arc<Snapshot>)>,
    writing: bool,
}

impl Writer {
    fn queue(&self, path: String, snapshot: Arc<Snapshot>) {
        let mut state = poison::lock(&self.state, "arrangement-writer");
        if let Some((_, pending)) = state.pending.iter_mut().find(|(queued, _)| queued == &path) {
            *pending = snapshot;
        } else {
            state.pending.push_back((path, snapshot));
        }
        self.change.notify_all();
    }

    fn run(&self, mut write: impl FnMut(&str, &Saved) -> std::io::Result<()>) {
        loop {
            self.write_next(&mut write);
        }
    }

    fn write_next(&self, write: impl FnOnce(&str, &Saved) -> std::io::Result<()>) {
        let (path, snapshot) = {
            let state = poison::lock(&self.state, "arrangement-writer");
            let mut state = self
                .change
                .wait_while(state, |state| state.pending.is_empty())
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.writing = true;
            state.pending.pop_front().expect("the writer was woken for a snapshot")
        };

        if let Err(error) = write(&path, &snapshot.saved) {
            snapshot.failed.store(true, Ordering::Relaxed);
            log::warn(
                "composition.save.failed",
                fields! {
                    "path" => path,
                    "detail" => error.to_string(),
                    "impact" => "the arrangement on disk may be older than this window",
                    "check" => "whether that directory exists and is writable",
                },
            );
        }
        poison::lock(&self.state, "arrangement-writer").writing = false;
        self.change.notify_all();
    }

    fn drain(&self) {
        let state = poison::lock(&self.state, "arrangement-writer");
        drop(
            self.change
                .wait_while(state, |state| state.writing || !state.pending.is_empty())
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }
}

pub(crate) fn drain() {
    if let Some(writer) = LazyLock::get(&WRITER) {
        writer.drain();
    }
}

fn write(path: &str, arrangement: &Saved) -> std::io::Result<()> {
    let path = Path::new(path);
    let staged = path.with_extension("writing");
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    std::fs::write(&staged, saved::to_toml(arrangement))?;
    std::fs::rename(staged, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn another_window_can_read_a_snapshot_that_has_not_reached_disk() {
        let mut session = super::super::Session::default();
        let path = "a-queued-arrangement.toml";
        let mut saved = Saved::default();
        saved.presentation.sidebar_width = 260.0;
        let latest = Arc::new(Snapshot { saved: saved.clone(), failed: AtomicBool::new(false) });
        session.windows[session.front].arrangement =
            Some(Arrangement { path: path.into(), latest: Some(latest) });
        assert_eq!(session.other_arrangement(path), Some(saved));
    }

    #[test]
    fn a_held_write_does_not_block_replacing_a_queued_snapshot() {
        let writer = Writer::default();
        let queue = |sidebar_width| {
            let mut saved = Saved::default();
            saved.presentation.sidebar_width = sidebar_width;
            writer.queue(
                "window.toml".into(),
                Arc::new(Snapshot { saved, failed: AtomicBool::new(false) }),
            );
        };
        queue(210.0);
        std::thread::scope(|scope| {
            let (started, holding) = mpsc::channel();
            let (resume, resumed) = mpsc::channel();
            let writer_ref = &writer;
            let worker = scope.spawn(move || {
                writer_ref.write_next(|_, saved| {
                    started.send(saved.presentation.sidebar_width).unwrap();
                    resumed.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                });
                let mut written = None;
                writer_ref.write_next(|_, saved| {
                    written = Some(saved.presentation.sidebar_width);
                    Ok(())
                });
                written
            });
            let width = holding.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!((width - 210.0).abs() < f64::EPSILON);
            queue(235.0);
            queue(260.0);
            resume.send(()).unwrap();
            let width = worker.join().unwrap().expect("the latest snapshot was written");
            assert!((width - 260.0).abs() < f64::EPSILON);
            writer.drain();
        });
    }
}
