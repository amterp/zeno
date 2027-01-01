//! A `Host` that records what plugins ask for and answers as a daemon would, without one.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use zeno_api::pane_request::Request as PaneTypeAsked;
use zeno_core::canvas::{CanvasDocument, CanvasDocumentKind};
use zeno_core::diagnostics::poison;
use zeno_core::file_ref::{FileKind, FileRef, numbered_parts};
use zeno_core::input::{Chord, check_key_count};
use zeno_core::overlay::{Draft, Owner, Rejection, RejectionCode, Scope};
use zeno_rows::{Item, ListSource};
use zeno_verbs::asked::{self, Bindings, Change, Effect, Standing};
use zeno_verbs::{Detail, Ending, Outcome, Reason, Rules, UseId, lines};

use super::fixtures::Tag;
use super::io::{Execs, Files, MACHINES, Processes, SpawnFixtureEvent};
use super::lists::Lists;
use super::{FixturePane, FixtureWorld};
use crate::crew::StateId;
use crate::host::{
    Bound, Called, Clock, Decoration, FakeClock, Holding, Host, Intent, Json, JsonMap,
    MachineStatus, Observation, PanePlacement, PaneRead, PluginId, PluginIdentity, Publication,
    RecordPane, Refused, World, caps, intent_ended,
};
use crate::host::{
    Exec, ExecId, ExecResult, FileStat, IoFailure, PidInfo, PidWatch, ProcessEvent, ProcessId,
    Spawn, WriteFile,
};
use crate::host_io::{CopyDone, FileCall, FileDone, FileList, FilesCopied, Wake};
use crate::plugin::expect_to_json;

type LinkedSettings = BTreeMap<String, JsonMap>;

/// One try of an operation that a plugin's call began.
#[derive(Clone, Debug, PartialEq)]
pub struct Submission {
    /// Unique for good, and what the call's intent and `intent.ended` carry as `submission`.
    pub id: u64,
    pub plugin: PluginIdentity,
    pub operation: String,
    pub intent: Intent,
    use_id: UseId,
    try_number: u32,
    /// How it ended, once it has.
    pub ending: Option<Ending>,
}

impl Submission {
    /// The intent as a test matches on it: the call's own fields as the plugin wrote them,
    /// `intent`, `operation` and the try's `submission`.
    pub fn described(&self) -> JsonMap {
        let mut fields = self.intent.described();
        if matches!(self.intent, Intent::Post { raised: Some(_), .. }) {
            fields.insert("track_reply".to_string(), Json::Bool(true));
        }
        let expect = &self.intent.guards().expect;
        if !expect.is_empty() {
            fields.insert("expect".to_string(), expect_to_json(expect));
        }
        fields.insert("operation".to_string(), Json::String(self.operation.clone()));
        fields.insert("submission".to_string(), Json::from(self.id));
        fields
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub plugin: PluginId,
    pub namespace: String,
    pub key: String,
    pub pane: Option<String>,
    pub value: Json,
    pub durable: bool,
    pub set_at_ms: u64,
    pub visible: bool,
}

impl Record {
    fn size_bytes(&self) -> usize {
        caps::record_bytes(
            self.plugin.as_str(),
            &self.namespace,
            &self.key,
            self.pane.as_deref(),
            caps::bytes(&self.value),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub plugin: PluginId,
    pub pane: String,
    pub key: String,
    pub decoration: Decoration,
}

/// Everything the host knows and has been asked.
#[derive(Debug)]
pub struct Recorded {
    pub world: FixtureWorld,
    pub(super) overlays: super::overlays::Overlays,
    pub linked_settings: BTreeMap<(Option<String>, String), LinkedSettings>,
    pub holdings: Vec<Holding>,
    pub unread_plugin_posts: Vec<(String, Holding)>,
    /// Every try a call began, in order.
    pub submissions: Vec<Submission>,
    /// How many calls reached the host, the ones it refused or answered from a binding included.
    pub calls: u64,
    /// How many submissions a test has already asserted on.
    pub asserted: usize,
    /// The operations a plugin cancelled or forgot while a try of theirs was in flight, in
    /// order, and how many a test has looked at.
    pub cancelled: Vec<String>,
    pub cancels_seen: usize,
    pub events: Vec<Json>,
    rates: BTreeMap<PluginId, caps::PublicationRate>,
    pub records: Vec<Record>,
    pub decorations: Vec<Drawn>,
    linked_machines: BTreeSet<String>,
    /// Machines whose link is down.
    pub down: HashSet<String>,
    /// Refuses every intent, as `zeno plugin check` wants.
    pub refuse_all: bool,
    /// Refuses each call that would begin a try, with this reason.
    pub refuse_with: Option<Reason>,
    /// The canvas documents a read finds, by pane id.
    pub canvases: BTreeMap<String, crate::host::CanvasRead>,
    /// What the last write that ended `done` left in each page, by pane ID.
    pub written: BTreeMap<String, CanvasDocument>,
    /// The rows `zeno.pane.read` finds, by pane ID. A pane with none is blank.
    pub pane_rows: BTreeMap<String, super::pane_text::PaneRows>,
    /// What `zeno.pane.describe`, `zeno.pane.get` and `zeno.pane.items` find, by pane ID.
    pub pane_types: BTreeMap<String, super::pane_type::PaneType>,
    pub latest_calls: Vec<crate::host::LatestCall>,
    /// The logs `zeno.msg.history` finds, by group. A group with none has an empty one.
    pub group_logs: BTreeMap<String, super::group_log::GroupLog>,
    /// The SSH forwards `zeno.forward.list` finds. None for a daemon that holds no SSH links.
    pub forwards: Option<Vec<zeno_api::Forward>>,
    /// The pictures `zeno.canvas.screenshot` is given, by pane ID. A pane with none is answered
    /// `needs_window`, as a plugin test has no window to take one.
    pub canvas_screenshots: BTreeMap<String, crate::host::CanvasScreenshot>,
    /// The pictures it is given with `full_page`, on the same terms.
    pub canvas_full_pages: BTreeMap<String, crate::host::CanvasScreenshot>,
    /// Where `zeno.canvas.scroll` is told a pane's page is, on the same terms.
    pub canvas_positions: BTreeMap<String, crate::host::CanvasScrolled>,
    /// What it asked for, as the pane ID, `to` and `by`.
    pub canvas_scrolls: Vec<(String, String, Option<f64>)>,
    /// The pictures `zeno.window.screenshot` is given, by window ID, on the same terms.
    pub window_screenshots: BTreeMap<String, crate::host::WindowScreenshot>,
    pub canvas_events: Vec<Json>,
    pub canvas_steps: Vec<Json>,
    pub opened_urls: Vec<String>,
    /// The operations a plugin forgot, in order.
    pub forgotten: Vec<String>,
    /// `intent.ended` observations that are ready and not yet delivered.
    pub completions: VecDeque<Observation>,
    /// Every answer a test gave to a banner, as a group's home keeps them.
    pub banner_answers: Vec<(PluginIdentity, crate::host::BannerAnswer)>,
    /// What a daemon that was asked keeps for each operation, under the rules a daemon follows.
    bindings: Bindings,
    /// How a try that ended unanswered really ended, by its submission.
    late: BTreeMap<u64, Ending>,
    next_use: u64,
    pub now_ms: u64,
}

impl Recorded {
    pub(super) fn remember_machine(&mut self, machine: &str) {
        if !machine.is_empty() && machine != self.world.machine.daemon {
            self.linked_machines.insert(machine.to_string());
        }
    }

    fn machines(&self) -> Vec<MachineStatus> {
        let here = &self.world.machine;
        let mut machines = Vec::with_capacity(self.linked_machines.len() + 1);
        if !here.daemon.is_empty() {
            machines.push(MachineStatus {
                daemon: here.daemon.clone(),
                name: here.name.clone(),
                version: here.version.clone(),
                state: "current".into(),
            });
        }
        machines.extend(self.linked_machines.iter().map(|daemon| MachineStatus {
            daemon: daemon.clone(),
            name: daemon.clone(),
            version: here.version.clone(),
            state: if self.down.contains(daemon) { "unreachable" } else { "current" }.into(),
        }));
        machines
    }

    /// Why a canvas of `kind` in `pane` could not be reached, if it could not.
    fn require_canvas(&self, pane: &str, kind: zeno_api::CanvasKind) -> Result<(), Reason> {
        let fixture =
            self.world.panes.iter().find(|fixture| fixture.id == pane).ok_or(Reason::NoPane)?;
        let projected = fixture.project().map_err(|_| Reason::Cannot)?;
        let holds = matches!(
            projected.record.body,
            Some(zeno_api::pane::Body::Canvas(canvas)) if canvas.kind() == kind
        );
        if !holds {
            return Err(Reason::Cannot);
        }
        if self.down.contains(&fixture.machine) { Err(Reason::Unreachable) } else { Ok(()) }
    }
}

impl Default for Recorded {
    fn default() -> Recorded {
        Recorded {
            canvases: BTreeMap::new(),
            written: BTreeMap::new(),
            pane_rows: BTreeMap::new(),
            pane_types: BTreeMap::new(),
            latest_calls: Vec::new(),
            group_logs: BTreeMap::new(),
            forwards: Some(Vec::new()),
            canvas_screenshots: BTreeMap::new(),
            canvas_full_pages: BTreeMap::new(),
            canvas_positions: BTreeMap::new(),
            canvas_scrolls: Vec::new(),
            window_screenshots: BTreeMap::new(),
            overlays: super::overlays::Overlays::default(),
            canvas_events: Vec::new(),
            canvas_steps: Vec::new(),
            opened_urls: Vec::new(),
            world: FixtureWorld::default(),
            linked_settings: BTreeMap::new(),
            holdings: Vec::new(),
            unread_plugin_posts: Vec::new(),
            submissions: Vec::new(),
            calls: 0,
            asserted: 0,
            cancelled: Vec::new(),
            cancels_seen: 0,
            events: Vec::new(),
            rates: BTreeMap::new(),
            records: Vec::new(),
            decorations: Vec::new(),
            linked_machines: BTreeSet::new(),
            down: HashSet::new(),
            refuse_all: false,
            refuse_with: None,
            forgotten: Vec::new(),
            completions: VecDeque::new(),
            banner_answers: Vec::new(),
            bindings: Bindings::new(Rules::DESIGN),
            late: BTreeMap::new(),
            next_use: 0,
            now_ms: 0,
        }
    }
}

impl Recorded {
    /// The machine whose daemon acts on an intent: its pane's, or this one.
    fn acting(&self, intent: &Intent) -> String {
        let pane = intent.pane().and_then(|pane| self.world.pane(pane));
        pane.map_or_else(|| self.world.machine.daemon.clone(), |pane| pane.machine.clone())
    }

    fn reachable(&self, machine: &str) -> bool {
        !self.down.contains(machine)
    }

    /// Carries out what a change to the bindings asks for. Only an ending is this host's to
    /// carry: nothing listens for a try or a cancel that is sent.
    fn carry_out(&mut self, change: Change) {
        let mut written = Vec::new();
        for effect in change.effects {
            let Effect::Tell { operation, submission, ending, .. } = effect else { continue };
            let Some(told) = self.submissions.iter_mut().find(|told| told.id == submission) else {
                continue;
            };
            told.ending = Some(ending.clone());
            if let (
                Intent::CanvasWrite { pane, document, .. },
                Some(Detail::CanvasWritten { revision }),
            ) = (&told.intent, &ending.detail)
            {
                written.push((pane.clone(), document.clone(), *revision));
            }
            let ended = intent_ended(
                &told.plugin,
                &operation,
                submission,
                &told.intent.described(),
                &ending,
                self.now_ms,
            );
            self.completions.push_back(ended);
        }
        for (pane, document, revision) in written {
            self.write_page(&pane, document, revision);
        }
    }

    /// The revision of the next document written to a page.
    fn next_revision(&self, pane: &str) -> u64 {
        let canvas = self.world.pane(pane).and_then(|pane| pane.body_fields.get("canvas"));
        1 + canvas.and_then(|canvas| canvas["revision"].as_u64()).unwrap_or_default()
    }

    /// Puts a document in a page, as the daemon that carried the write out has.
    fn write_page(&mut self, pane: &str, document: CanvasDocument, revision: u64) {
        let Some(fixture) = self.world.panes.iter_mut().find(|fixture| fixture.id == pane) else {
            return;
        };
        let (kind, image_type) = match document.kind {
            CanvasDocumentKind::Markdown => ("markdown", ""),
            CanvasDocumentKind::Html => ("html", ""),
            CanvasDocumentKind::Url => ("url", ""),
            CanvasDocumentKind::Image(image) => ("image", image.media_type()),
        };
        let held = serde_json::json!({
            "revision": revision, "kind": kind, "title": document.title,
            "bytes": document.bytes.len(), "daemon": document.daemon,
        });
        fixture.body_fields.insert("canvas".to_string(), held);
        let read = crate::host::CanvasRead {
            revision,
            kind,
            body: document.bytes.clone(),
            image_type: image_type.to_string(),
            title: document.title.clone(),
            daemon: document.daemon.clone(),
            script_errors: None,
        };
        self.canvases.insert(pane.to_string(), read);
        self.written.insert(pane.to_string(), document);
    }

    /// Ends a try as the daemon that acts would, and queues its `intent.ended`. The ending of one
    /// that ended unanswered is only kept, to be read and to answer the next try. A try that was
    /// never sent, or has ended otherwise, is not that daemon's to end, and nothing happens. A
    /// write to a page that is done without a revision has the next one.
    pub fn finish(&mut self, id: u64, mut ending: Ending) {
        let Some(submission) = self.submissions.iter().find(|submission| submission.id == id)
        else {
            return;
        };
        let (use_id, try_number) = (submission.use_id.clone(), submission.try_number);
        if let Intent::CanvasWrite { pane, .. } = &submission.intent
            && ending.outcome == Outcome::Done
            && ending.detail.is_none()
        {
            ending.detail = Some(Detail::CanvasWritten { revision: self.next_revision(pane) });
        }
        if self.is_unanswered(id) {
            self.late.insert(id, ending);
            return;
        }
        let change = self.bindings.heard(&use_id, try_number, ending, self.now_ms);
        self.carry_out(change);
    }

    /// The try in flight under an operation's name, whichever plugin's it is.
    pub fn in_flight(&self, operation: &str) -> Option<u64> {
        let named = self.bindings.iter().filter(|binding| binding.operation == operation);
        named.filter(|binding| binding.in_flight()).map(|binding| binding.submission).min()
    }

    /// The last try under an operation's name, if it ended unanswered.
    pub fn unanswered(&self, operation: &str) -> Option<u64> {
        let named = self.bindings.iter().filter(|binding| binding.operation == operation);
        named.map(|binding| binding.submission).find(|id| self.is_unanswered(*id))
    }

    pub fn is_unanswered(&self, id: u64) -> bool {
        self.bindings.iter().any(|binding| {
            binding.submission == id && binding.ending().is_some_and(Ending::is_unanswered)
        })
    }

    pub fn is_in_flight(&self, id: u64) -> bool {
        self.bindings.iter().any(|binding| binding.submission == id && binding.in_flight())
    }

    /// Whether the daemon that acts was sent this try, and so is the one to end it.
    pub fn was_sent(&self, id: u64) -> bool {
        self.bindings
            .iter()
            .any(|binding| binding.submission == id && binding.standing != Standing::Unsent)
    }

    /// Ends each try whose deadline has passed, as the daemon that was asked does by itself.
    pub fn deadlines(&mut self) {
        let change = self.bindings.deadlines(self.now_ms);
        self.carry_out(change);
    }

    /// When the next try in flight runs out of time.
    pub fn next_deadline_at_ms(&self) -> Option<u64> {
        self.bindings.next_deadline_at_ms()
    }

    /// What a restart or a handoff of this machine's daemon does to what it had queued: each
    /// try it was sent ends `gave_up` with `restarted`. The bindings are kept, as a daemon's
    /// are, and so is a try waiting on another machine.
    pub fn restart_acting(&mut self) {
        let here = self.world.machine.daemon.clone();
        let queued: Vec<u64> = self
            .bindings
            .iter()
            .filter(|binding| binding.acting == here && binding.in_flight())
            .map(|binding| binding.submission)
            .collect();
        for id in queued {
            self.finish(id, Ending::gave_up(Reason::Restarted));
        }
    }

    /// Sends what was waiting for a machine whose link just returned.
    pub fn link_returned(&mut self, machine: &str) {
        let change = self.bindings.link_returned(machine);
        self.carry_out(change);
        self.refuse_what_cannot_be_typed();
    }

    /// Ends each try the daemon that acts was sent with a line it cannot type at the agent's
    /// prompt, `refused` with `invalid`, as that daemon does when it comes to act.
    fn refuse_what_cannot_be_typed(&mut self) {
        let refused: Vec<u64> = self
            .submissions
            .iter()
            .filter(|told| told.ending.is_none() && cannot_be_typed(&told.intent))
            .filter(|told| {
                matches!(told.intent, Intent::Send { .. }) || self.runs_an_agent(&told.intent)
            })
            .map(|told| told.id)
            .filter(|id| self.was_sent(*id) && self.is_in_flight(*id))
            .collect();
        for id in refused {
            self.finish(id, Ending::refused(Reason::Invalid));
        }
    }

    /// Whether a daemon would get as far as an intent's line: its pane is known and runs an
    /// agent. Before that it refuses `no_pane` or `no_agent`, which a test finishes itself.
    fn runs_an_agent(&self, intent: &Intent) -> bool {
        let pane = intent.pane().and_then(|pane| self.world.pane(pane));
        pane.is_some_and(|pane| pane.harness.is_some())
    }
}

/// A file or folder among those a copy takes, by its path from the one that was asked for.
struct Held {
    path: String,
    /// None for a folder.
    content: Option<Vec<u8>>,
}

/// A daemon's copy, which a shell makes, says no more than this about why it failed.
fn copy_failed(error: String) -> IoFailure {
    IoFailure { reason: "io_error", error: Some(error) }
}

/// Whether a compaction, a clear or a send holds something a daemon would refuse to type.
fn cannot_be_typed(intent: &Intent) -> bool {
    match intent {
        Intent::Compact { focus, then, .. } => {
            lines::compact_lines(focus.as_deref(), then.as_deref()).is_err()
        }
        Intent::Clear { then, .. } => lines::then_prompt(then.as_deref()).is_err(),
        Intent::Send { text, keys, enter, .. } => {
            (text.is_empty() && keys.is_empty() && !enter)
                || check_key_count(keys.len()).is_err()
                || keys.iter().any(|key| Chord::parse(key).is_err())
        }
        _ => false,
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordingHost {
    recorded: Arc<Mutex<Recorded>>,
    clock: Arc<FakeClock>,
    execs: Arc<Mutex<Execs>>,
    processes: Arc<Mutex<Processes>>,
    files: Arc<Mutex<Files>>,
    pub(super) lists: Lists,
    /// What tells of each copy whether it is still under way, once a test holds them.
    held_copies: Arc<Mutex<Option<Vec<Weak<()>>>>>,
    /// The file calls that were made and not answered, once a test holds them.
    held_file_calls: Arc<Mutex<Option<Vec<HeldFileCall>>>>,
}

struct HeldFileCall {
    call: FileCall,
    done: FileDone,
    /// Gone once the call is canceled.
    wanted: Weak<()>,
}

impl std::fmt::Debug for HeldFileCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HeldFileCall").field("call", &self.call).finish_non_exhaustive()
    }
}

impl RecordingHost {
    pub fn new() -> RecordingHost {
        RecordingHost::default()
    }

    pub fn with_clock(clock: Arc<FakeClock>) -> RecordingHost {
        RecordingHost { clock, ..RecordingHost::default() }
    }

    /// A host that refuses every intent with `disabled`.
    pub fn refusing() -> RecordingHost {
        let host = RecordingHost::default();
        host.recorded().refuse_all = true;
        host
    }

    /// Has every copy from now on go on until nothing waits for it any more.
    pub fn hold_copies(&self) {
        poison::lock(&self.held_copies, "plugin.test.copies").get_or_insert_default();
    }

    /// How many of the held copies go on.
    pub fn copies_under_way(&self) -> usize {
        let held = poison::lock(&self.held_copies, "plugin.test.copies");
        held.iter().flatten().filter(|copy| copy.strong_count() > 0).count()
    }

    /// Has every file call of a pane from now on wait, as on a disk that does not answer, until
    /// [`answer_file_calls`](Self::answer_file_calls).
    pub fn hold_file_calls(&self) {
        poison::lock(&self.held_file_calls, "plugin.test.file_calls").get_or_insert_default();
    }

    /// The paths of the file calls that wait, canceled ones included.
    pub fn file_calls_under_way(&self) -> Vec<String> {
        let held = poison::lock(&self.held_file_calls, "plugin.test.file_calls");
        held.iter().flatten().map(|held| held.call.file().path.clone()).collect()
    }

    /// Has the disk answer the file calls that wait now. As in a daemon, nobody is told of a
    /// canceled one.
    pub fn answer_file_calls(&self) {
        let held = {
            let mut held = poison::lock(&self.held_file_calls, "plugin.test.file_calls");
            held.as_mut().map(std::mem::take).unwrap_or_default()
        };
        for HeldFileCall { call, done, wanted } in held {
            if wanted.strong_count() > 0 {
                done(call.make_here(self));
            }
        }
    }

    /// Whether `file` is one of this machine.
    pub(super) fn has_here(&self, file: &FileRef) -> bool {
        file.daemon.is_empty() || file.daemon == self.recorded().world.machine.daemon
    }

    /// Copies files and folders into a directory. As a daemon's copy does, it looks at every one
    /// before the first is copied.
    fn copy_each(&self, files: &[FileRef], directory: &FileRef) -> FilesCopied {
        let mut copied = FilesCopied::default();
        let kinds: Result<Vec<bool>, IoFailure> =
            files.iter().map(|file| self.is_folder(file)).collect();
        let done = kinds.and_then(|kinds| {
            for (file, is_folder) in files.iter().zip(kinds) {
                copied.files.push(self.copy(file, is_folder, directory)?);
            }
            Ok(())
        });
        copied.failure = done.err().map(IoFailure::worded);
        copied
    }

    fn stat_of(&self, file: &FileRef) -> Result<Option<FileStat>, IoFailure> {
        let home = self.recorded().world.machine.home.clone();
        poison::lock(&self.files, "plugin.test.fs").stat(&self.reach(file)?, &home)
    }

    fn is_folder(&self, file: &FileRef) -> Result<bool, IoFailure> {
        let missing = || copy_failed(format!("{} does not exist", file.path));
        Ok(self.stat_of(file)?.ok_or_else(missing)?.kind == "directory")
    }

    /// Copies one file or folder, and says where it is then.
    fn copy(
        &self,
        file: &FileRef,
        is_folder: bool,
        directory: &FileRef,
    ) -> Result<FileRef, IoFailure> {
        if self.stat_of(directory)?.is_none_or(|stat| stat.kind != "directory") {
            return Err(copy_failed(format!("there is no folder {}", directory.path)));
        }
        let name = file.path.rsplit('/').next().unwrap_or_default();
        let (stem, extension) = numbered_parts(name, is_folder);
        let mut number = 1;
        let copy = loop {
            let name =
                if number == 1 { name.into() } else { format!("{stem} {number}{extension}") };
            let path = format!("{}/{name}", directory.path.trim_end_matches('/'));
            let copy = FileRef { path, kind: None, size_bytes: None, ..directory.clone() };
            if self.stat_of(&copy)?.is_none() {
                break copy;
            }
            number += 1;
        };
        // All of it is read first, so that a folder copied into itself is not in its own copy.
        for Held { path, content } in self.held_in(file, is_folder)? {
            let path = format!("{}{path}", copy.path);
            let path = self.reach(&FileRef { path, ..copy.clone() })?;
            if let Some(content) = content {
                self.write_file(&path, &content, WriteFile::default())?;
            } else {
                let home = self.recorded().world.machine.home.clone();
                let now_ms = self.clock.now_ms();
                poison::lock(&self.files, "plugin.test.fs").make_directory(&path, &home, now_ms)?;
                self.lists.files_changed();
            }
        }
        Ok(copy)
    }

    /// Everything in a file or folder, itself first.
    fn held_in(&self, file: &FileRef, is_folder: bool) -> Result<Vec<Held>, IoFailure> {
        if !is_folder {
            return Ok(vec![Held { path: String::new(), content: Some(self.content_of(file)?) }]);
        }
        let mut held = vec![Held { path: String::new(), content: None }];
        for entry in self.entries_of(file)? {
            let Item::Entry { file, name, .. } = entry else { continue };
            let within = self.held_in(&file, file.kind == Some(FileKind::Directory))?;
            held.extend(
                within
                    .into_iter()
                    .map(|inner| Held { path: format!("/{name}{}", inner.path), ..inner }),
            );
        }
        Ok(held)
    }

    fn reach(&self, file: &FileRef) -> Result<String, IoFailure> {
        if self.recorded().down.contains(&file.daemon) {
            return Err(IoFailure::new("unreachable"));
        }
        Ok(self.fixture_path(file))
    }

    pub(super) fn content_of(&self, file: &FileRef) -> Result<Vec<u8>, IoFailure> {
        self.read_file(&self.reach(file)?, usize::MAX)
    }

    /// The entries of a directory, in no order.
    pub(super) fn entries_of(&self, directory: &FileRef) -> Result<Vec<Item>, IoFailure> {
        let path = self.reach(directory)?;
        let home = self.recorded().world.machine.home.clone();
        let entries = poison::lock(&self.files, "plugin.test.fs").entries(&path, &home)?;
        let item = |(name, stat): (String, FileStat)| {
            let is_file = stat.kind == "file";
            let file = FileRef {
                path: format!("{}/{name}", directory.path.trim_end_matches('/')),
                kind: Some(if is_file { FileKind::File } else { FileKind::Directory }),
                size_bytes: is_file.then_some(stat.size_bytes),
                ..directory.clone()
            };
            let modified_at_ms = stat.modified_at_ms.and_then(|at_ms| u64::try_from(at_ms).ok());
            Item::Entry { file, name, modified_at_ms }
        };
        Ok(entries.into_iter().map(item).collect())
    }

    /// Where the test keeps `file`: a file of another machine is apart from this one's.
    pub(super) fn fixture_path(&self, file: &FileRef) -> String {
        if self.has_here(file) {
            file.path.clone()
        } else {
            format!("{MACHINES}/{}{}", file.daemon, file.path)
        }
    }

    pub fn expect_exec(&self, delay: Duration, result: ExecResult) {
        poison::lock(&self.execs, "plugin.test.exec").answers.push_back((delay, result));
    }

    pub(super) fn fixture_file(&self, path: &str, content: Option<&[u8]>) -> Result<(), IoFailure> {
        if let Some(content) = content {
            self.write_file(
                path,
                content,
                WriteFile { create_parents: true, ..WriteFile::default() },
            )
        } else {
            let home = self.recorded().world.machine.home.clone();
            poison::lock(&self.files, "plugin.test.fs").remove(path, &home)?;
            self.lists.files_changed();
            Ok(())
        }
    }

    pub fn exec_requests(&self) -> Vec<(ExecId, Exec)> {
        poison::lock(&self.execs, "plugin.test.exec").requests.clone()
    }

    pub fn next_exec(&self) -> Option<Duration> {
        poison::lock(&self.execs, "plugin.test.exec")
            .waiting
            .iter()
            .map(|(_, ready, _)| ready.saturating_sub(self.clock.monotonic()))
            .min()
    }

    pub fn take_exec(&self) -> Option<(ExecId, ExecResult)> {
        poison::lock(&self.execs, "plugin.test.exec").take(self.clock.monotonic())
    }

    /// Has the lists of files keep the answers to what they are asked from now on, as those of a
    /// slow machine do, or give the ones they kept.
    pub fn hold_list_answers(&self, holds: bool) {
        self.lists.hold_answers(holds);
    }

    pub fn expect_spawn(&self, events: Vec<(Duration, SpawnFixtureEvent)>) {
        poison::lock(&self.processes, "plugin.test.processes").spawn_fixtures.push_back(events);
    }

    pub fn spawn_requests(&self) -> Vec<(ProcessId, Spawn)> {
        poison::lock(&self.processes, "plugin.test.processes").spawn_requests.clone()
    }

    pub fn spawn_stops(&self) -> Vec<(ProcessId, &'static str)> {
        poison::lock(&self.processes, "plugin.test.processes").spawn_stops.clone()
    }

    pub fn set_max_spawns(&self, max_spawns: u32) {
        poison::lock(&self.processes, "plugin.test.processes").max_spawns = max_spawns;
    }

    pub fn fixture_pid(&self, pid: i32, start_time_ns: u64, exit_after: Option<Duration>) {
        let exit = exit_after.map(|after| self.clock.monotonic().saturating_add(after));
        poison::lock(&self.processes, "plugin.test.processes")
            .pids
            .insert(pid, (start_time_ns, exit));
    }

    pub fn next_process(&self) -> Option<Duration> {
        poison::lock(&self.processes, "plugin.test.processes").next(self.clock.monotonic())
    }

    pub fn take_process(&self) -> Option<ProcessEvent> {
        poison::lock(&self.processes, "plugin.test.processes").take(self.clock.monotonic())
    }

    /// What a test gave a pane that is open and within reach.
    fn typed(&self, pane: &str) -> Result<super::pane_type::PaneType, Reason> {
        let recorded = self.recorded();
        let fixture = recorded.world.panes.iter().find(|fixture| fixture.id == pane);
        let fixture = fixture.ok_or(Reason::NoPane)?;
        if recorded.down.contains(&fixture.machine) {
            return Err(Reason::Unreachable);
        }
        Ok(recorded.pane_types.get(pane).cloned().unwrap_or_default())
    }

    pub fn recorded(&self) -> MutexGuard<'_, Recorded> {
        poison::lock(&self.recorded, "plugin.test.host")
    }
}

impl Host for RecordingHost {
    fn begin_overlays(&self, owner: &Owner) {
        self.recorded().overlays.begin(owner);
    }

    fn retire_overlays(&self, owner: &Owner) {
        self.recorded().overlays.retire(owner);
    }

    fn put_overlay(
        &self,
        owner: &Owner,
        workstation: bool,
        key: &str,
        draft: Draft,
        by_person: bool,
    ) -> Result<(u64, String), Rejection> {
        let mut recorded = self.recorded();
        let daemon = recorded.world.machine.daemon.clone();
        let scope =
            if workstation { Scope::Workstation } else { Scope::Remote { daemon: &daemon } };
        recorded.overlays.put(owner, scope, key, draft, self.clock.now_ms(), by_person)
    }

    fn remove_overlay(&self, owner: &Owner, key: &str) {
        self.recorded().overlays.remove(owner, key);
    }

    fn respond_overlay(
        &self,
        workstation: bool,
        handle: &str,
        generation: u64,
        button: &str,
    ) -> Result<(), Rejection> {
        if !workstation {
            return Err(Rejection::new(
                RejectionCode::WrongScope,
                "scripted responses require the workstation",
            ));
        }
        self.recorded().overlays.respond(handle, generation, button)
    }

    fn acknowledge_overlay(
        &self,
        owner: &Owner,
        generation: u64,
        submission: &str,
        refusal: Option<String>,
    ) {
        self.recorded().overlays.ack(owner, generation, submission, refusal);
    }

    fn exec(&self, _: &PluginIdentity, id: ExecId, exec: Exec) -> Result<(), IoFailure> {
        let machine = exec.directory.as_ref().map(|directory| &directory.daemon);
        if machine.is_some_and(|machine| self.recorded().down.contains(machine)) {
            return Err(IoFailure::new("unreachable"));
        }
        poison::lock(&self.execs, "plugin.test.exec").submit(id, exec, self.clock.monotonic())
    }

    fn cancel_execs(&self, ids: &[ExecId]) {
        poison::lock(&self.execs, "plugin.test.exec")
            .waiting
            .retain(|(job, _, _)| !ids.contains(job));
    }

    fn spawn(
        &self,
        plugin: &PluginIdentity,
        id: ProcessId,
        request: Spawn,
    ) -> Result<(), IoFailure> {
        poison::lock(&self.processes, "plugin.test.processes").spawn(
            plugin,
            id,
            &request,
            self.clock.monotonic(),
        )
    }

    fn stop_spawn(&self, id: ProcessId, reason: &'static str) {
        poison::lock(&self.processes, "plugin.test.processes").stop_spawn(id, reason);
    }

    fn watch_pid(&self, id: ProcessId, request: PidWatch) -> Result<PidInfo, IoFailure> {
        Ok(poison::lock(&self.processes, "plugin.test.processes").watch_pid(
            id,
            request,
            self.clock.monotonic(),
        ))
    }

    fn stop_watching_pid(&self, id: ProcessId) {
        poison::lock(&self.processes, "plugin.test.processes").stop_watching_pid(id);
    }

    fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, IoFailure> {
        poison::lock(&self.files, "plugin.test.fs").read(
            path,
            &self.recorded().world.machine.home,
            max_bytes,
        )
    }

    fn on_file(
        &self,
        _: &PluginIdentity,
        _: StateId,
        call: FileCall,
        done: FileDone,
    ) -> Box<dyn Any + Send> {
        if let Some(held) = &mut *poison::lock(&self.held_file_calls, "plugin.test.file_calls") {
            let wanted = Arc::new(());
            held.push(HeldFileCall { call, done, wanted: Arc::downgrade(&wanted) });
            return Box::new(wanted);
        }
        let mut call = call;
        let (FileCall::Read { file, .. } | FileCall::Write { file, .. } | FileCall::Stat { file }) =
            &mut call;
        done(if self.recorded().down.contains(&file.daemon) {
            Err(IoFailure::new("unreachable"))
        } else {
            file.path = self.fixture_path(file);
            call.make_here(self)
        });
        Box::new(())
    }

    fn copy_files(
        &self,
        _: &PluginIdentity,
        _: StateId,
        files: Vec<FileRef>,
        directory: FileRef,
        done: CopyDone,
    ) -> Box<dyn Any + Send> {
        if let Some(held) = &mut *poison::lock(&self.held_copies, "plugin.test.copies") {
            let under_way = Arc::new(());
            held.push(Arc::downgrade(&under_way));
            return Box::new(under_way);
        }
        done(self.copy_each(&files, &directory));
        Box::new(())
    }

    fn write_file(&self, path: &str, content: &[u8], options: WriteFile) -> Result<(), IoFailure> {
        let home = self.recorded().world.machine.home.clone();
        poison::lock(&self.files, "plugin.test.fs").write(
            path,
            &home,
            content,
            options,
            self.clock.now_ms(),
        )?;
        self.lists.files_changed();
        Ok(())
    }

    fn open_list(
        &self,
        _: &PluginIdentity,
        _: StateId,
        file: &FileRef,
        of: FileList,
        wake: Wake,
    ) -> Result<Arc<dyn ListSource>, IoFailure> {
        Ok(self.lists.open(self, file, of, wake))
    }

    fn stat_file(&self, path: &str) -> Result<Option<FileStat>, IoFailure> {
        poison::lock(&self.files, "plugin.test.fs").stat(path, &self.recorded().world.machine.home)
    }

    fn world(&self) -> Arc<World> {
        let recorded = self.recorded();
        let mut world = recorded.world.project();
        world.machines = recorded.machines();
        world.holdings.clone_from(&recorded.holdings);
        let mut seen = HashSet::new();
        for (plugin, post) in &recorded.unread_plugin_posts {
            if seen.insert((plugin, &post.group, &post.member)) {
                world.plugin_holdings.entry(plugin.clone()).or_default().push(post.clone());
            }
        }
        Arc::new(world)
    }

    fn linked_pane_settings(&self, placement: &PanePlacement) -> Option<LinkedSettings> {
        let key = (placement.harness.clone(), placement.directory.clone());
        self.recorded().linked_settings.get(&key).cloned()
    }

    fn read_pane(&self, asked: &zeno_api::ReadPane) -> Result<PaneRead, Reason> {
        let recorded = self.recorded();
        let fixture = recorded.world.panes.iter().find(|fixture| fixture.id == asked.pane);
        let fixture = fixture.ok_or(Reason::NoPane)?;
        if recorded.down.contains(&fixture.machine) {
            return Err(Reason::Unreachable);
        }
        let projected = fixture.project().map_err(|_| Reason::Cannot)?;
        if matches!(projected.record.body, Some(zeno_api::pane::Body::Canvas(_))) {
            return Err(Reason::Invalid);
        }
        let rows = recorded.pane_rows.get(&asked.pane).cloned().unwrap_or_default();
        rows.read(asked.rows.as_ref())
    }

    fn read_pane_type(&self, asked: &PaneTypeAsked) -> Result<Json, Reason> {
        match asked {
            PaneTypeAsked::Describe(asked) => Ok(self.typed(&asked.pane)?.described(&asked.pane)),
            PaneTypeAsked::Get(asked) => self.typed(&asked.pane)?.read(asked.field.as_deref()),
            PaneTypeAsked::Items(asked) => self.typed(&asked.pane)?.items(asked),
            _ => Err(Reason::Cannot),
        }
    }

    fn read_pane_type_at_once(&self, asked: &PaneTypeAsked) -> Option<Result<Json, Reason>> {
        let pane = match asked {
            PaneTypeAsked::Describe(asked) => &asked.pane,
            PaneTypeAsked::Get(asked) => &asked.pane,
            PaneTypeAsked::Items(asked) => &asked.pane,
            _ => return None,
        };
        let is_far = |fixture: &FixturePane| fixture.id == *pane && !fixture.owned;
        let is_far = self.recorded().world.panes.iter().any(is_far);
        (!is_far).then(|| self.read_pane_type(asked))
    }

    fn call_latest(
        &self,
        call: crate::host::LatestCall,
        _is_current: &dyn Fn() -> bool,
    ) -> Result<(), Reason> {
        if !self.is_opening(&call.pane) {
            self.typed(&call.pane)?;
        }
        self.recorded().latest_calls.push(call);
        Ok(())
    }

    fn history(&self, asked: &crate::host::HistoryAsked) -> Result<zeno_api::Page, Reason> {
        let recorded = self.recorded();
        let log = recorded.group_logs.get(&asked.group);
        let group = recorded.world.groups.iter().find(|group| group.group == asked.group);
        if group.is_none() && !log.is_some_and(|log| log.deleted) {
            return Err(Reason::NoGroup);
        }
        if group.is_some_and(|group| !group.owned && recorded.down.contains(&group.home.machine)) {
            return Err(Reason::Unreachable);
        }
        Ok(log.cloned().unwrap_or_default().page(asked))
    }

    fn forwards(&self, machine: Option<&str>) -> Result<Vec<zeno_api::Forward>, Reason> {
        let mut forwards = self.recorded().forwards.clone().ok_or(Reason::Unsupported)?;
        forwards.retain(|forward| machine.is_none_or(|machine| forward.machine == machine));
        Ok(forwards)
    }

    fn read_canvas(&self, pane: &str) -> Result<crate::host::CanvasRead, Reason> {
        let recorded = self.recorded();
        recorded.world.pane(pane).ok_or(Reason::NoPane)?;
        recorded.canvases.get(pane).cloned().ok_or(Reason::Cannot)
    }

    fn screenshot_canvas(
        &self,
        pane: &str,
        full_page: bool,
    ) -> Result<crate::host::CanvasScreenshot, Reason> {
        let recorded = self.recorded();
        let taken =
            if full_page { &recorded.canvas_full_pages } else { &recorded.canvas_screenshots };
        taken.get(pane).cloned().ok_or(Reason::NeedsWindow)
    }

    fn scroll_canvas(
        &self,
        pane: &str,
        to: &str,
        by_pages: Option<f64>,
    ) -> Result<crate::host::CanvasScrolled, Reason> {
        let mut recorded = self.recorded();
        let at = recorded.canvas_positions.get(pane).copied().ok_or(Reason::NeedsWindow)?;
        recorded.canvas_scrolls.push((pane.to_string(), to.to_string(), by_pages));
        Ok(at)
    }

    fn screenshot_window(&self, window: &str) -> Result<crate::host::WindowScreenshot, Reason> {
        self.recorded().window_screenshots.get(window).cloned().ok_or(Reason::NeedsWindow)
    }

    fn emit_canvas(&self, pane: &str, name: String, data_json: String) -> Result<(), Reason> {
        let data =
            zeno_core::canvas::validate_event(&name, &data_json).map_err(|_| Reason::Invalid)?;
        let mut recorded = self.recorded();
        recorded.require_canvas(pane, zeno_api::CanvasKind::Html)?;
        recorded
            .canvas_events
            .push(serde_json::json!({ "pane": pane, "name": name, "data": data }));
        Ok(())
    }

    fn navigate_canvas(&self, pane: &str, step: crate::host::CanvasMove) -> Result<(), Reason> {
        let mut recorded = self.recorded();
        recorded.require_canvas(pane, zeno_api::CanvasKind::Url)?;
        recorded.canvas_steps.push(serde_json::json!({ "pane": pane, "step": step.as_str() }));
        Ok(())
    }

    fn open_url(&self, _plugin: &PluginIdentity, url: &str) -> Result<(), Reason> {
        let url = zeno_core::open_url::validate(url).map_err(|_| Reason::Invalid)?.url;
        self.recorded().opened_urls.push(url);
        Ok(())
    }

    fn call(&self, plugin: &PluginIdentity, operation: &str, intent: Intent) -> Called {
        let mut recorded = self.recorded();
        recorded.calls += 1;
        // No reason says a host takes nothing at all, and a full queue is the nearest: the
        // call was not taken, and nothing about the work is said.
        if recorded.refuse_all {
            return Called::refused(Reason::QueueFull);
        }
        let caller = plugin.caller();
        let in_flight = |binding: &&asked::Binding| binding.caller == caller && binding.in_flight();
        let begins =
            recorded.bindings.named(&caller, operation).is_none_or(|bound| !bound.in_flight());
        if begins && let Some(reason) = recorded.refuse_with {
            return Called::refused(reason);
        }
        if begins
            && recorded.bindings.iter().filter(in_flight).count()
                >= caps::INTENTS_WAITING_PER_PLUGIN
        {
            return Called::refused(Reason::QueueFull);
        }
        recorded.next_use += 1;
        let acting = recorded.acting(&intent);
        let call = asked::Call {
            caller,
            operation: operation.to_string(),
            work: intent.work(),
            acting: acting.clone(),
            give_up_after_ms: intent.guards().give_up_after_ms.unwrap_or(asked::GIVE_UP_AFTER_MS),
            fresh: UseId(format!("use-{}", recorded.next_use)),
        };
        let now_ms = recorded.now_ms;
        let before = recorded.bindings.named(&call.caller, operation).map(|bound| bound.submission);
        let recorded_ending = before.and_then(|id| recorded.late.remove(&id));
        let (answer, change) = recorded.bindings.call(call, now_ms);
        recorded.carry_out(change);
        match answer {
            asked::Called::Reused => Called::refused(Reason::OperationReused),
            asked::Called::InFlight { submission, .. } => {
                Called { submission: Some(submission), ending: None }
            }
            asked::Called::Answered { submission, ending, .. } => {
                Called { submission: Some(submission), ending: Some(ending) }
            }
            asked::Called::Began { use_id, submission, try_number, .. } => {
                recorded.submissions.push(Submission {
                    id: submission,
                    plugin: plugin.clone(),
                    operation: operation.to_string(),
                    intent,
                    use_id: use_id.clone(),
                    try_number,
                    ending: None,
                });
                // A try for a machine whose link is down waits for the link, or its deadline.
                if recorded.reachable(&acting) {
                    let change = recorded.bindings.send(&use_id);
                    recorded.carry_out(change);
                }
                // The record answers a try of a use that acted.
                if let Some(ending) = recorded_ending.filter(|ending| !ending.did_nothing()) {
                    recorded.finish(submission, ending.again());
                }
                recorded.refuse_what_cannot_be_typed();
                Called { submission: Some(submission), ending: None }
            }
        }
    }

    fn cancel(&self, plugin: &PluginIdentity, operation: &str) {
        let mut recorded = self.recorded();
        let caller = plugin.caller();
        if recorded
            .bindings
            .named(&caller, operation)
            .is_some_and(|binding| binding.in_flight() || binding.owed())
        {
            recorded.cancelled.push(operation.to_string());
        }
        let now_ms = recorded.now_ms;
        let change = recorded.bindings.cancel(&caller, operation, now_ms);
        recorded.carry_out(change);
    }

    fn is_opening(&self, pane: &str) -> bool {
        let recorded = self.recorded();
        recorded.submissions.iter().any(|submission| {
            matches!(&submission.intent, Intent::New { pane: Some(opened), .. } if opened == pane)
                && submission.ending.is_none()
        })
    }

    fn read(&self, plugin: &PluginIdentity, operation: &str) -> Option<Bound> {
        let recorded = self.recorded();
        let binding = recorded.bindings.named(&plugin.caller(), operation)?;
        let here = binding.acting == recorded.world.machine.daemon;
        let late = recorded.late.get(&binding.submission).filter(|_| here);
        Some(Bound { recorded: late.cloned(), ..Bound::of(binding) })
    }

    fn adopt(&self, heir: &PluginIdentity) {
        let mut recorded = self.recorded();
        let by_name = PluginIdentity::named(heir.name.clone());
        let change = recorded.bindings.adopt(&by_name.caller(), &heir.caller());
        recorded.carry_out(change);
    }

    fn banner_answers(&self, plugin: &PluginIdentity) -> Vec<crate::host::BannerAnswer> {
        let recorded = self.recorded();
        let raised = |(raised_by, _): &&(PluginIdentity, _)| raised_by.is_for(plugin);
        let answers = recorded.banner_answers.iter().filter(raised);
        answers.map(|(_, answer)| answer.clone()).collect()
    }

    fn forget(&self, plugin: &PluginIdentity, operation: &str) {
        let mut recorded = self.recorded();
        recorded.forgotten.push(operation.to_string());
        // Forgetting a name whose try is in flight takes that try back, as a cancel does.
        let caller = plugin.caller();
        if recorded.bindings.named(&caller, operation).is_some_and(asked::Binding::in_flight) {
            recorded.cancelled.push(operation.to_string());
        }
        let now_ms = recorded.now_ms;
        let change = recorded.bindings.forget(&caller, operation, now_ms);
        recorded.carry_out(change);
    }

    fn publish(
        &self,
        plugin: &PluginId,
        publication: Publication,
        _cause: Option<&crate::host::Cause>,
    ) -> Result<(), Refused> {
        self.publish_with_rate(plugin, publication, true)
    }

    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish_with_rate(plugin, record, false)
    }

    fn remove_plugin_records(&self, plugin: &PluginId) {
        let mut recorded = self.recorded();
        recorded.records.retain(|record| record.plugin != *plugin);
        recorded.rates.remove(plugin);
    }

    fn pane_records(&self, plugin: &PluginId, pane: &str, state: RecordPane) {
        self.recorded().records.retain_mut(|record| {
            if record.plugin != *plugin || record.pane.as_deref() != Some(pane) {
                return true;
            }
            record.visible = state == RecordPane::Open;
            record.visible || (record.durable && state == RecordPane::Closed)
        });
    }

    fn reconcile_records(&self, world: &World) {
        self.recorded().records.retain_mut(|record| {
            let Some(pane) = &record.pane else { return true };
            record.visible = world.panes.iter().any(|open| open.record.pane == *pane);
            record.visible || (record.durable && world.closed(pane).is_some())
        });
    }
}

impl RecordingHost {
    fn publish_with_rate(
        &self,
        plugin: &PluginId,
        publication: Publication,
        rate: bool,
    ) -> Result<(), Refused> {
        caps::check(&publication)?;
        let mut recorded = self.recorded();
        let now = self.clock.monotonic();
        match publication {
            Publication::Event { namespace, name, pane, value, at_ms } => {
                recorded.rates.entry(plugin.clone()).or_default().take(true, now)?;
                recorded.events.push(serde_json::json!({"namespace": namespace, "name": name,
                    "pane": pane, "at_ms": at_ms, "value": value}));
            }
            Publication::Record { namespace, key, pane, value, durable, set_at_ms } => {
                if rate {
                    recorded.rates.entry(plugin.clone()).or_default().take(false, now)?;
                }
                let same = |record: &Record| {
                    record.plugin == *plugin
                        && record.namespace == namespace
                        && record.key == key
                        && record.pane == pane
                };
                let Some(value) = value else {
                    recorded.records.retain(|record| !same(record));
                    return Ok(());
                };
                let own = || {
                    recorded
                        .records
                        .iter()
                        .filter(|record| record.plugin == *plugin && !same(record))
                };
                let held_bytes = own().map(Record::size_bytes).sum::<usize>();
                let size_bytes = caps::record_bytes(
                    plugin.as_str(),
                    &namespace,
                    &key,
                    pane.as_deref(),
                    caps::bytes(&value),
                );
                caps::check_record_usage(own().count() + 1, held_bytes + size_bytes)?;
                let visible =
                    pane.as_ref().is_none_or(|pane| recorded.world.closed(pane).is_none());
                recorded.records.retain(|record| !same(record));
                recorded.records.push(Record {
                    plugin: plugin.clone(),
                    namespace,
                    key,
                    pane,
                    value,
                    durable,
                    set_at_ms,
                    visible,
                });
            }
            Publication::Decoration { pane, key, decoration } => {
                let replaced = recorded.decorations.iter().position(|drawn| {
                    drawn.plugin == *plugin && drawn.pane == pane && drawn.key == key
                });
                let Some(decoration) = decoration else {
                    if let Some(at) = replaced {
                        recorded.decorations.remove(at);
                    }
                    return Ok(());
                };
                if let Some(at) = replaced {
                    recorded.decorations[at].decoration = decoration;
                    return Ok(());
                }
                if recorded.world.pane(&pane).is_none() {
                    return Err(Refused::because("no_pane"));
                }
                let on_pane = || recorded.decorations.iter().filter(|drawn| drawn.pane == pane);
                if on_pane().filter(|drawn| drawn.plugin == *plugin).count()
                    >= caps::DECORATIONS_PER_PLUGIN_PER_PANE
                    || on_pane().count() >= caps::DECORATIONS_PER_PANE
                {
                    return Err(Refused::because("too_many_decorations"));
                }
                recorded.decorations.push(Drawn { plugin: plugin.clone(), pane, key, decoration });
            }
            Publication::Tag { pane, name, on } => {
                let held = recorded.world.panes.iter_mut().find(|held| held.id == pane);
                let tags = &mut held.ok_or_else(|| Refused::because("no_pane"))?.tags;
                let tag = Tag { plugin: plugin.to_string(), name };
                if !on {
                    tags.retain(|held| *held != tag);
                } else if !tags.contains(&tag) {
                    let own = tags.iter().filter(|held| held.plugin == tag.plugin).count();
                    caps::check_tags(own, tags.len())?;
                    tags.push(tag);
                }
            }
        }
        Ok(())
    }
}
