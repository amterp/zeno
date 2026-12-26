//! Recording from a program that keeps running, without its threads ever waiting on the disk.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::TelemetrySettings;
use super::event::{ConfigSnapshot, Envelope, Setup, SnapshotTrigger, TelemetryEvent, ZenoVersion};
use super::files::Files;
use crate::diagnostics::{log, poison};
use crate::fields;

/// How many events wait for a slow disk before the newest is dropped.
const QUEUE: usize = 1024;

/// How often the directory is pruned with nothing recorded: other programs write in it too.
const PRUNE_EVERY: Duration = Duration::from_hours(1);
const PRUNE_EVERY_MS: u64 = 3_600_000;

type Append = Box<dyn FnMut(&Envelope) -> io::Result<()> + Send>;

/// Records events on a thread of its own, and prunes the directory it writes in. A directory
/// has one of these, whichever other programs append to files there.
#[derive(Debug)]
pub struct Recorder {
    messages: SyncSender<Message>,
    shared: Arc<Shared>,
    now_ms: fn() -> u64,
    snapshots: Mutex<Snapshots>,
}

#[derive(Debug, Default)]
struct Snapshots {
    last: Option<Setup>,
    launched: bool,
}

#[derive(Debug)]
struct Shared {
    settings: Mutex<TelemetrySettings>,
    dropped: AtomicU64,
}

#[derive(Debug)]
enum Message {
    Record(Box<Envelope>),
    SettingsChanged,
    Flush(SyncSender<()>),
}

impl Recorder {
    pub fn start(
        files: Files,
        settings: TelemetrySettings,
        now_ms: fn() -> u64,
    ) -> io::Result<Recorder> {
        let appending = files.clone();
        Recorder::appending(files, settings, now_ms, Box::new(move |line| appending.append(line)))
    }

    fn appending(
        files: Files,
        settings: TelemetrySettings,
        now_ms: fn() -> u64,
        append: Append,
    ) -> io::Result<Recorder> {
        let (messages, received) = mpsc::sync_channel(QUEUE);
        let shared =
            Arc::new(Shared { settings: Mutex::new(settings), dropped: AtomicU64::new(0) });
        let writer = Writer {
            files,
            shared: Arc::clone(&shared),
            now_ms,
            append,
            applied: None,
            marked: None,
            pruned_at_ms: 0,
            dropped_said: 0,
            failing: false,
        };
        std::thread::Builder::new()
            .name("telemetry".to_string())
            .spawn(move || writer.run(&received))?;
        Ok(Recorder { messages, shared, now_ms, snapshots: Mutex::default() })
    }

    /// Records an event, dated now. It is dropped, and counted, when [`QUEUE`] others are waiting.
    pub fn record(&self, event: TelemetryEvent) {
        if !self.settings().enabled {
            return;
        }
        let envelope = Box::new(Envelope::new((self.now_ms)(), event));
        if self.messages.try_send(Message::Record(envelope)).is_err() {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records how the program is set up, unless that is what was recorded last. The first is the
    /// `Launch` one.
    pub fn record_setup(&self, setup: Setup) {
        let mut snapshots = poison::lock(&self.snapshots, "telemetry.snapshots");
        if !self.settings().enabled {
            // So that turning recording on again records the setup as it is by then.
            snapshots.last = None;
            return;
        }
        if snapshots.last.as_ref() == Some(&setup) {
            return;
        }
        let trigger = if std::mem::replace(&mut snapshots.launched, true) {
            SnapshotTrigger::Reload
        } else {
            SnapshotTrigger::Launch
        };
        snapshots.last = Some(setup.clone());
        self.record(TelemetryEvent::ConfigSnapshot(ConfigSnapshot {
            trigger,
            zeno_version: ZenoVersion::running(),
            setup,
        }));
    }

    pub fn settings(&self) -> TelemetrySettings {
        *poison::lock(&self.shared.settings, "telemetry.settings")
    }

    /// Takes effect at once for what is recorded from now on, and on disk soon after.
    pub fn configure(&self, settings: TelemetrySettings) {
        *poison::lock(&self.shared.settings, "telemetry.settings") = settings;
        // A full queue needs no waking: the writer looks at the settings before each message.
        let _ = self.messages.try_send(Message::SettingsChanged);
    }

    /// How many events were not recorded, for want of room or because writing one failed.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Waits for what was recorded so far to be written, and says whether it was in time.
    pub fn flush(&self, within: Duration) -> bool {
        let (done, written) = mpsc::sync_channel(1);
        self.messages.try_send(Message::Flush(done)).is_ok() && written.recv_timeout(within).is_ok()
    }
}

struct Writer {
    files: Files,
    shared: Arc<Shared>,
    now_ms: fn() -> u64,
    append: Append,
    applied: Option<TelemetrySettings>,
    /// What the directory says of whether recording is on, none when it is not known to say it.
    marked: Option<bool>,
    pruned_at_ms: u64,
    dropped_said: u64,
    failing: bool,
}

impl Writer {
    fn run(mut self, messages: &Receiver<Message>) {
        loop {
            let settings = *poison::lock(&self.shared.settings, "telemetry.settings");
            self.keep_to(settings);
            match messages.recv_timeout(PRUNE_EVERY) {
                Ok(Message::Record(envelope)) => {
                    if poison::lock(&self.shared.settings, "telemetry.settings").enabled {
                        self.write(&envelope);
                    }
                }
                Ok(Message::Flush(done)) => {
                    let _ = done.try_send(());
                }
                Ok(Message::SettingsChanged) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Makes the directory agree with the settings when they change, and every hour after, which
    /// is also when whatever failed is tried again.
    fn keep_to(&mut self, settings: TelemetrySettings) {
        let now = (self.now_ms)();
        let changed = self.applied != Some(settings);
        self.applied = Some(settings);
        if !changed && now.abs_diff(self.pruned_at_ms) < PRUNE_EVERY_MS {
            return;
        }
        if self.marked != Some(settings.enabled) {
            self.mark(settings.enabled);
        }
        self.pruned_at_ms = now;
        if let Err(error) = self.files.prune(now, settings.retain_days, settings.max_disk_mb) {
            log::warn(
                "telemetry.not_pruned",
                fields! {
                    "directory" => self.files.directory().display(),
                    "error" => error,
                    "impact" => "usage records past `retain_days` or `max_disk_mb` stay on disk \
                                 until a later try, within the hour, deletes them",
                    "check" => "the permissions on the directory and the files in it",
                },
            );
        }
    }

    fn mark(&mut self, enabled: bool) {
        let Err(error) = self.files.mark(enabled) else {
            self.marked = Some(enabled);
            return;
        };
        self.marked = None;
        let impact = if enabled {
            "the `zeno` command goes on recording nothing here, though recording is on"
        } else {
            "the `zeno` command goes on recording its use here, though recording is off"
        };
        log::warn(
            "telemetry.not_marked",
            fields! {
                "directory" => self.files.directory().display(),
                "enabled" => enabled,
                "error" => error,
                "impact" => impact,
                "check" => "the permissions on the directory and whether the disk is full; it is \
                            tried again within the hour",
            },
        );
    }

    fn write(&mut self, envelope: &Envelope) {
        match (self.append)(envelope) {
            Ok(()) => {
                self.failing = false;
                self.say_dropped();
            }
            Err(error) => {
                self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                if std::mem::replace(&mut self.failing, true) {
                    return;
                }
                log::warn(
                    "telemetry.not_written",
                    fields! {
                        "directory" => self.files.directory().display(),
                        "error" => error,
                        "impact" => "usage is not being recorded, and nothing else is affected; \
                                     said once until a write works again",
                        "check" => "whether the disk is full, and who owns the directory",
                    },
                );
            }
        }
    }

    fn say_dropped(&mut self) {
        let dropped = self.shared.dropped.load(Ordering::Relaxed);
        if dropped == self.dropped_said {
            return;
        }
        log::warn(
            "telemetry.dropped",
            fields! {
                "events" => dropped - self.dropped_said,
                "impact" => "counts of what was used are short by this many events",
                "check" => "whether the disk was slow or full just before this",
            },
        );
        self.dropped_said = dropped;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::event::{ErrorCode, Subsystem};
    use super::super::{DISABLED, Role};
    use super::*;
    use crate::telemetry::tests::{Scratch, at};

    const PATIENCE: Duration = Duration::from_secs(10);

    fn now() -> u64 {
        at(2026, 12, 13)
    }

    fn event() -> TelemetryEvent {
        TelemetryEvent::FeatureError { subsystem: Subsystem::Canvas, code: ErrorCode::Failed }
    }

    fn started(scratch: &Scratch, settings: TelemetrySettings) -> Recorder {
        Recorder::start(Files::new(scratch.path(), Role::App), settings, now).unwrap()
    }

    fn lines(scratch: &Scratch) -> usize {
        fs::read_to_string(scratch.path().join("app-2026-12.jsonl"))
            .map_or(0, |text| text.lines().count())
    }

    #[test]
    fn turning_recording_off_stops_it_and_keeps_what_was_recorded() {
        let scratch = Scratch::new("off");
        let on = TelemetrySettings::default();
        let recorder = started(&scratch, on);
        recorder.record(event());
        recorder.configure(TelemetrySettings { enabled: false, ..on });
        assert!(recorder.flush(PATIENCE));
        let before = lines(&scratch);
        recorder.record(event());
        assert!(recorder.flush(PATIENCE));
        assert_eq!(lines(&scratch), before);
        assert!(scratch.path().join(DISABLED).exists());

        recorder.configure(on);
        recorder.record(event());
        assert!(recorder.flush(PATIENCE));
        assert!(!scratch.path().join(DISABLED).exists());
        assert!(lines(&scratch) > before);
    }

    #[test]
    fn a_directory_that_could_not_be_marked_off_is_marked_at_the_next_try() {
        let scratch = Scratch::new("unmarked");
        let directory = scratch.path().join("telemetry");
        fs::write(&directory, "in the way").unwrap();
        let off = TelemetrySettings { enabled: false, ..TelemetrySettings::default() };
        let files = Files::new(&directory, Role::App);
        let recorder = Recorder::start(files, off, now).unwrap();
        assert!(recorder.flush(PATIENCE));
        fs::remove_file(&directory).unwrap();
        // Stands in for the hour, which tries again too.
        recorder.configure(TelemetrySettings { retain_days: 7, ..off });
        assert!(recorder.flush(PATIENCE));
        assert!(directory.join(DISABLED).exists());
    }

    #[test]
    fn a_setup_is_recorded_at_launch_once_it_changes_and_once_recording_is_back_on() {
        let scratch = Scratch::new("setups");
        let on = TelemetrySettings::default();
        let recorder = started(&scratch, on);
        let setup = |daemons| Setup { daemon_count: Some(daemons), ..Setup::default() };
        recorder.record_setup(setup(1));
        recorder.record_setup(setup(1));
        recorder.record_setup(setup(2));
        // Recording off drops what is still queued.
        assert!(recorder.flush(PATIENCE));
        recorder.configure(TelemetrySettings { enabled: false, ..on });
        recorder.record_setup(setup(2));
        recorder.configure(on);
        recorder.record_setup(setup(2));
        assert!(recorder.flush(PATIENCE));

        let file = fs::File::open(scratch.path().join("app-2026-12.jsonl")).unwrap();
        let contents = super::super::read(io::BufReader::new(file)).unwrap();
        let snapshots: Vec<_> = contents
            .events
            .into_iter()
            .map(|envelope| match envelope.event {
                TelemetryEvent::ConfigSnapshot(snapshot) => {
                    (snapshot.trigger, snapshot.setup.daemon_count)
                }
                other => panic!("only setups were recorded, and this is {other:?}"),
            })
            .collect();
        let (launch, reload) = (SnapshotTrigger::Launch, SnapshotTrigger::Reload);
        assert_eq!(snapshots, [(launch, Some(1)), (reload, Some(2)), (reload, Some(2))]);
    }

    #[test]
    fn a_recorder_prunes_as_it_starts_and_when_its_limits_change() {
        let scratch = Scratch::new("prunes");
        fs::create_dir_all(scratch.path()).unwrap();
        for name in ["cli-2025-01.jsonl", "cli-2026-10.jsonl"] {
            fs::write(scratch.path().join(name), "x").unwrap();
        }
        let settings = TelemetrySettings::default();
        let recorder = started(&scratch, settings);
        assert!(recorder.flush(PATIENCE));
        assert_eq!(scratch.names(), ["cli-2026-10.jsonl"]);
        recorder.configure(TelemetrySettings { retain_days: 7, ..settings });
        assert!(recorder.flush(PATIENCE));
        assert!(scratch.names().is_empty());
    }

    #[test]
    fn a_stalled_disk_drops_the_newest_events_and_never_holds_up_the_caller() {
        let scratch = Scratch::new("stalled");
        let files = Files::new(scratch.path(), Role::App);
        let (entered, writing) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (written, count) = mpsc::channel();
        let append: Append = Box::new(move |_| {
            let _ = entered.send(());
            let _ = released.recv();
            let _ = written.send(());
            Ok(())
        });
        let recorder =
            Recorder::appending(files, TelemetrySettings::default(), now, append).unwrap();
        recorder.record(event());
        writing.recv_timeout(PATIENCE).expect("the first event reaches the disk");
        for _ in 0..QUEUE + 5 {
            recorder.record(event());
        }
        assert_eq!(recorder.dropped(), 5);
        assert!(!recorder.flush(Duration::ZERO));
        drop(release);
        for _ in 0..=QUEUE {
            count.recv_timeout(PATIENCE).expect("what was queued is written");
        }
    }

    #[test]
    fn an_event_that_cannot_be_written_is_counted() {
        let scratch = Scratch::new("unwritable");
        fs::create_dir_all(scratch.path()).unwrap();
        let file = scratch.path().join("in-the-way");
        fs::write(&file, "").unwrap();
        let files = Files::new(&file, Role::App);
        let recorder = Recorder::start(files, TelemetrySettings::default(), now).unwrap();
        recorder.record(event());
        recorder.record(event());
        assert!(recorder.flush(PATIENCE));
        assert_eq!(recorder.dropped(), 2);
    }
}
