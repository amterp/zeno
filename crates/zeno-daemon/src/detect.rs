//! Agent detection in each pane (MIP-3 section 8, Fencil: daemon-agent-detection-and-reports):
//! zeno-detect, driven by the pane's reader.
//!
//! The reader owns its pane's [`Detection`] and ticks it on the poll's timeout, so detection
//! needs no thread of its own. A tick reads the pane's terminal under the pane's lock a piece at
//! a time and probes processes with no lock held. What it publishes goes to the publisher, like
//! every other report, so the reader never waits on the session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_detect::{
    Agent, Carried, CarriedReport, Detector, Drift, Manifests, PackageHarnesses, Pane, Progress,
    Publication, State, StateSource, System, UnreadableReason, UnreadableScreen, Warning,
};

use crate::clock::{self, Moment};
use crate::pane::PaneIo;
use crate::telemetry::Telemetry;

/// Where the harness directories Zeno ships are, when `--extras` said (`set_extras`).
static EXTRAS: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn set_extras(extras: PathBuf) {
    let _ = EXTRAS.set(extras);
}

/// The `--extras` this daemon was given, which a successor it starts is given too.
pub(crate) fn extras_given() -> Option<&'static Path> {
    EXTRAS.get().map(PathBuf::as_path)
}

/// Where the harness directories Zeno ships are for a daemon at `executable`: under the
/// adapters `--extras` names, else under those its install keeps beside it.
pub(crate) fn shipped_harnesses(executable: Option<&Path>) -> Option<PathBuf> {
    let extras =
        EXTRAS.get().cloned().or_else(|| executable.map(zeno_adapters::install::extras_beside))?;
    Some(extras.join("harnesses"))
}

/// The directories detection reads besides what the app sends.
#[derive(Debug, Clone, Default)]
pub(crate) struct Directories {
    /// The harness directories Zeno ships, `<extras>/harnesses/`.
    pub(crate) shipped: Option<PathBuf>,
    /// A person's harness directories synced from the machine an app runs on,
    /// `~/.zeno/synced/harnesses/`.
    pub(crate) synced: Option<PathBuf>,
    /// A person's harness directories, `~/.zeno/harnesses/`.
    pub(crate) harnesses: Option<PathBuf>,
    /// A person's manifest overrides, `~/.zeno/agent-detection/`.
    pub(crate) overrides: Option<PathBuf>,
    /// The packages installed on this machine, `~/.zeno/packages/`.
    pub(crate) packages: Option<PathBuf>,
    /// The packages whose harness directories were synced from the machine an app runs on,
    /// `~/.zeno/synced/packages/`.
    pub(crate) synced_packages: Option<PathBuf>,
}

impl Directories {
    fn sources<'a>(
        &'a self,
        app: &'a [(String, String)],
        packages: &'a [PackageHarnesses],
    ) -> zeno_detect::Sources<'a> {
        zeno_detect::Sources {
            shipped: self.shipped.as_deref(),
            app,
            packages,
            synced: self.synced.as_deref(),
            harnesses: self.harnesses.as_deref(),
            overrides: self.overrides.as_deref(),
        }
    }

    /// What a person's directories hold, as far as telling a change goes. A synced directory
    /// is named apart from the machine's own, since both can hold one id, and carries the
    /// digest its sync stamped it with: a sync dates every file it unpacks 1970, so an edit that
    /// keeps a file's size changes nothing else this looks at.
    fn fingerprint(&self) -> Fingerprint {
        let mut seen = self.overrides.as_deref().map(overrides_fingerprint).unwrap_or_default();
        seen.extend(self.harnesses.as_deref().map(harnesses_fingerprint).unwrap_or_default());
        if let Some(synced) = self.synced_packages.as_deref() {
            seen.push((stamp_of("synced packages stamp ", synced), 0, None));
        }
        // Named for the package and its commit, so a package put at another commit is a change
        // even where every file keeps its size.
        for layer in self.package_layers() {
            let prefix = format!("package {}/", layer.package);
            seen.extend(harnesses_fingerprint(&layer.directory).into_iter().map(
                |(name, size, modified)| {
                    let mut named = std::ffi::OsString::from(&prefix);
                    named.push(name);
                    (named, size, modified)
                },
            ));
            // What the person lets it replace is in its record, outside `harnesses/`.
            let named = format!("{prefix} replaces {:?}", layer.replaces);
            seen.push((std::ffi::OsString::from(named), 0, None));
        }
        if let Some(synced) = self.synced.as_deref() {
            seen.push((stamp_of("synced stamp ", synced), 0, None));
            seen.extend(harnesses_fingerprint(synced).into_iter().map(|(name, size, modified)| {
                let mut named = std::ffi::OsString::from("synced/");
                named.push(name);
                (named, size, modified)
            }));
        }
        seen
    }

    /// Whether there is anything of a person's to watch.
    fn personal(&self) -> bool {
        self.overrides.is_some()
            || self.harnesses.is_some()
            || self.synced.is_some()
            || self.packages.is_some()
            || self.synced_packages.is_some()
    }

    /// The harness directories of every package installed here or synced here, synced first so
    /// that a package of this machine's own beats one of the same name synced to it.
    fn package_layers(&self) -> Vec<PackageHarnesses> {
        let roots = [self.synced_packages.as_deref(), self.packages.as_deref()];
        zeno_core::packages::harness_directories(&roots)
            .into_iter()
            .map(|layer| PackageHarnesses {
                package: layer.label,
                directory: layer.directory,
                replaces: layer.replaces,
            })
            .collect()
    }
}

/// What a sync stamped `synced` with, after `label`: a sync dates every file it unpacks 1970,
/// so its digest is what tells one sync from the next.
fn stamp_of(label: &str, synced: &Path) -> std::ffi::OsString {
    let mut stamp = std::ffi::OsString::from(label);
    stamp.push(
        zeno_adapters::directory::read_regular(
            &synced.join(zeno_daemon_client::directory_sync::STAMP),
        )
        .unwrap_or_default(),
    );
    stamp
}

/// The manifests every pane is detected by: Zeno's own, sent by the app, and a person's
/// harness directories and overrides.
#[derive(Debug)]
pub(crate) struct Detecting {
    /// None until the first load lands.
    in_use: Mutex<Option<InUse>>,
    /// Told when `in_use` first holds some, for a reader that cannot go on without them.
    loaded: Condvar,
    /// Read again whenever the manifests are.
    directories: Directories,
    /// Told which harnesses the manifests in use are for.
    telemetry: Arc<Telemetry>,
}

/// The manifests in use, what their load ignored, and what a person's directories held when they
/// were read.
#[derive(Debug)]
struct InUse {
    manifests: Arc<Manifests>,
    ignored: Arc<[Warning]>,
    revisions: Arc<Revisions>,
    packages: Arc<[PathBuf]>,
    overrides: Option<Fingerprint>,
}

/// The revision of each adapter in use whose harness keeps a copy of it, by the adapter's
/// directory, as the load read it ([`zeno_adapters::directory::revision`]).
pub(crate) type Revisions = BTreeMap<PathBuf, String>;

/// The manifests in use, and what the load that put them in use ignored and read: the revisions
/// of their adapters, and each installed package's harness directory. Kept from the load so that
/// listing them reads no file, since it is answered under the session lock.
pub(crate) struct Listing {
    pub(crate) manifests: Arc<Manifests>,
    pub(crate) ignored: Arc<[Warning]>,
    pub(crate) revisions: Arc<Revisions>,
    pub(crate) packages: Arc<[PathBuf]>,
}

/// Manifests from [`Detecting::load`], with the override directory they read: none when it
/// changed while they were loading, so what they read is not known.
#[derive(Debug)]
pub(crate) struct Loaded {
    manifests: Manifests,
    ignored: Vec<Warning>,
    revisions: Revisions,
    packages: Vec<PathBuf>,
    overrides: Option<Fingerprint>,
}

impl From<Loaded> for InUse {
    fn from(loaded: Loaded) -> InUse {
        InUse {
            manifests: Arc::new(loaded.manifests),
            ignored: loaded.ignored.into(),
            revisions: Arc::new(loaded.revisions),
            packages: loaded.packages.into(),
            overrides: loaded.overrides,
        }
    }
}

impl Detecting {
    /// Starts loading the manifests on a thread of their own. Compiling every manifest's
    /// patterns takes tens of milliseconds, which a daemon's first answer must not wait for;
    /// until they land, panes simply are not detected yet.
    pub(crate) fn start(directories: Directories, telemetry: Arc<Telemetry>) -> Arc<Detecting> {
        let detecting = Arc::new(Detecting {
            in_use: Mutex::new(None),
            loaded: Condvar::new(),
            directories,
            telemetry,
        });
        let loading = Arc::clone(&detecting);
        let started =
            std::thread::Builder::new().name("detect load".to_string()).spawn(move || {
                let loaded = load(&[], &loading.directories);
                let mut in_use = poison::lock(&loading.in_use, "daemon.detect.manifests");
                // An app's manifests that arrived first include these, and win.
                loading.tell_telemetry(in_use.get_or_insert_with(|| loaded.into()));
                loading.loaded.notify_all();
            });
        if let Err(error) = started {
            log::error(
                "daemon.detect.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "no pane's agent is detected until the app sends its manifests",
                    "check" => "whether the daemon is out of threads",
                },
            );
        }
        detecting
    }

    fn tell_telemetry(&self, in_use: &InUse) {
        let harnesses = in_use.manifests.listing();
        self.telemetry
            .harnesses_are(harnesses.iter().map(|listed| listed.agent.id().to_string()).collect());
    }

    pub(crate) fn manifests(&self) -> Option<Arc<Manifests>> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().map(|in_use| Arc::clone(&in_use.manifests))
    }

    /// What the manifests in use came from; none until the first load lands.
    pub(crate) fn listing(&self) -> Option<Listing> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().map(|in_use| Listing {
            manifests: Arc::clone(&in_use.manifests),
            ignored: Arc::clone(&in_use.ignored),
            revisions: Arc::clone(&in_use.revisions),
            packages: Arc::clone(&in_use.packages),
        })
    }

    /// [`Detecting::manifests`], waiting up to `patience` for the first load. For a reader whose
    /// answer is wrong rather than late without them: a report taken before they land is
    /// attributed to nothing, which a pane with no agent detected yet accepts.
    pub(crate) fn manifests_within(&self, patience: Duration) -> Option<Arc<Manifests>> {
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        let (in_use, _) = poison::recover(
            self.loaded.wait_timeout_while(in_use, patience, |in_use| in_use.is_none()),
            "daemon.detect.manifests",
        );
        in_use.as_ref().map(|in_use| Arc::clone(&in_use.manifests))
    }

    /// Compiles the manifests again, with the app's. Tens of milliseconds, and it reads the
    /// override directory, which can be on a mount that hangs: never done under the session
    /// lock.
    pub(crate) fn load(&self, app: &[(String, String)]) -> Loaded {
        load(app, &self.directories)
    }

    /// Puts manifests from [`Detecting::load`] in use, and returns the agents whose manifest
    /// changed: only their panes need detecting afresh.
    ///
    /// Put in use even when no manifest's text changed, since where each came from and what the
    /// load ignored may have: an override saved with the very text it replaces is in use as the
    /// override from then on.
    pub(crate) fn adopt(&self, loaded: Loaded) -> Vec<Agent> {
        let mut in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        let changed = match in_use.as_ref() {
            // Before the first load, nothing has been detected by anything.
            None => Vec::new(),
            Some(current) => loaded.manifests.changed_since(&current.manifests),
        };
        self.tell_telemetry(in_use.insert(loaded.into()));
        self.loaded.notify_all();
        changed
    }

    /// Whether the override directory holds something other than what the manifests in use
    /// were read from, or what they read is not known. Compared with that rather than with the
    /// last look, since a load can read the directory between two looks: a file saved and
    /// deleted again between them would be a change neither look saw, leaving the deleted
    /// manifest in use. False until the first load lands, which reads the directory itself.
    fn overrides_moved(&self) -> bool {
        if !self.directories.personal() {
            return false;
        }
        // Read with no lock held: the directory can sit on a mount that hangs.
        let now = self.directories.fingerprint();
        let in_use = poison::lock(&self.in_use, "daemon.detect.manifests");
        in_use.as_ref().is_some_and(|in_use| in_use.overrides.as_ref() != Some(&now))
    }
}

impl Detecting {
    /// What `ReadHarnesses` answers: the manifests in use, by id, and what their load ignored.
    pub(crate) fn harnesses(&self) -> proto::Harnesses {
        let shown = |dir: &Option<PathBuf>| {
            dir.as_ref().map(|dir| dir.display().to_string()).unwrap_or_default()
        };
        let overrides = shown(&self.directories.overrides);
        let harness_directories = shown(&self.directories.harnesses);
        let shipped = shown(&self.directories.shipped);
        let synced = shown(&self.directories.synced);
        let Some(Listing { manifests, ignored, revisions, packages }) = self.listing() else {
            return proto::Harnesses {
                loaded: false,
                overrides,
                harness_directories,
                shipped,
                synced,
                ..Default::default()
            };
        };
        let packages = packages.iter().map(|directory| directory.display().to_string()).collect();
        let manifests = manifests
            .listing()
            .into_iter()
            .map(|listed| {
                let (source, origin, package) = source_of(&listed.source);
                let (adapter, adapter_directory) = listed.adapter.unwrap_or_default();
                let adapter_revision = revisions.get(&adapter_directory).cloned();
                proto::LoadedManifest {
                    id: listed.agent.id().to_string(),
                    source: source.into(),
                    origin,
                    version: listed.version.unwrap_or_default(),
                    min_engine_version: listed.min_engine,
                    aliases: listed.aliases,
                    adapter,
                    adapter_directory: adapter_directory.display().to_string(),
                    shadowed: listed
                        .shadowed
                        .iter()
                        .map(|shadowed| {
                            let (source, origin, package) = source_of(shadowed);
                            proto::ManifestOrigin { source: source.into(), origin, package }
                        })
                        .collect(),
                    package,
                    adapter_revision: adapter_revision.unwrap_or_default(),
                }
            })
            .collect();
        let problem = |warning: &Warning| {
            let (source, origin, package) = source_of(&warning.source);
            proto::IgnoredManifest {
                source: source.into(),
                origin,
                problem: match &warning.remedy {
                    Some(remedy) => format!("{}. {remedy}", warning.problem),
                    None => warning.problem.clone(),
                },
                package,
            }
        };
        proto::Harnesses {
            loaded: true,
            engine: zeno_detect::ENGINE_VERSION,
            overrides,
            manifests,
            ignored: ignored.iter().filter(|warning| !warning.loaded).map(problem).collect(),
            harness_directories,
            shipped,
            synced,
            warnings: ignored.iter().filter(|warning| warning.loaded).map(problem).collect(),
            packages,
        }
    }
}

/// What kind of layer a manifest came from, where, and for a package's, which package.
fn source_of(source: &zeno_detect::Source) -> (proto::ManifestSource, String, String) {
    let at = |kind, path: &Path| (kind, path.display().to_string(), String::new());
    match source {
        zeno_detect::Source::App(name) => (proto::ManifestSource::App, name.clone(), String::new()),
        zeno_detect::Source::Shipped(path) => at(proto::ManifestSource::Shipped, path),
        zeno_detect::Source::Package { package, path } => {
            (proto::ManifestSource::Package, path.display().to_string(), package.clone())
        }
        zeno_detect::Source::Synced(path) => at(proto::ManifestSource::Synced, path),
        zeno_detect::Source::Directory(path) => at(proto::ManifestSource::Directory, path),
        zeno_detect::Source::Override(path) => at(proto::ManifestSource::Override, path),
    }
}

/// How often the override directory is looked at for a change.
///
/// A person saving an override expects it to apply about as soon as Zeno's own config does,
/// and a look is a handful of `stat`s on one thread, so a couple of seconds costs nothing worth
/// counting and needs no file-watching API on either platform the daemon runs on.
const OVERRIDES_LOOK: Duration = Duration::from_secs(2);

/// A debug build's [`OVERRIDES_LOOK`] in milliseconds, when set, so a test need not wait for it.
const OVERRIDES_LOOK_SAID: &str = "ZENO_DAEMON_OVERRIDES_LOOK_MS";

fn overrides_look() -> Duration {
    said_ms(OVERRIDES_LOOK_SAID).unwrap_or(OVERRIDES_LOOK)
}

/// How often a debug build looks for a pane's agent, in milliseconds, when set. An agent is taken
/// to have left after six looks in a row miss it, and a test whose shell is stopped, and so never
/// takes the terminal back, would wait 30 seconds for them.
const AGENT_RECHECK_SAID: &str = "ZENO_DAEMON_AGENT_RECHECK_MS";

fn rechecking(detector: Detector) -> Detector {
    match said_ms(AGENT_RECHECK_SAID) {
        Some(every) => detector.rechecking_every(every),
        None => detector,
    }
}

/// The milliseconds a debug build's environment gives for `name`.
fn said_ms(name: &str) -> Option<Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var(name).ok()?.trim().parse().ok().map(Duration::from_millis)
}

/// In a debug build, a file whose existence holds every manifest load back, so a test can stand in
/// for a load reading a mount that hangs: the loader refuses any file that would hang it, a named
/// pipe included. A load waits at most [`HOLD_PATIENCE`], so a test that never lets go fails
/// rather than hanging.
const HOLD_SAID: &str = "ZENO_DAEMON_DETECT_HOLD";
const HOLD_PATIENCE: Duration = Duration::from_secs(30);

fn held() {
    if !cfg!(debug_assertions) {
        return;
    }
    let Some(hold) = std::env::var_os(HOLD_SAID) else { return };
    if Path::new(&hold).exists() {
        log::debug("daemon.detect.held", fields! {});
    }
    let until = clock::machine_now() + HOLD_PATIENCE;
    while Path::new(&hold).exists() && clock::machine_now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What the override directory holds, as far as telling a change goes: each manifest's name,
/// size and when it was last written. Empty for a directory that is not there.
type Fingerprint = Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)>;

fn overrides_fingerprint(overrides: &Path) -> Fingerprint {
    let Ok(entries) = std::fs::read_dir(overrides) else { return Vec::new() };
    let mut seen: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "toml"))
        .map(|entry| {
            let metadata = entry.metadata().ok();
            (
                entry.file_name(),
                metadata.as_ref().map_or(0, std::fs::Metadata::len),
                metadata.and_then(|metadata| metadata.modified().ok()),
            )
        })
        .collect();
    seen.sort();
    seen
}

/// What the loader reads in a person's harness directories, by `<directory>/<file>`: its two
/// files, and each file its `adapter.toml` names, since a directory that names a file not yet
/// written is not loaded until it is. A named file not there counts as one with no size or time.
/// Each name carries where its links lead, since the loader refuses a file that leads outside
/// its directory, and a link moved to a file of the same size and time is still a change.
///
/// For a directory whose harness keeps a copy of its adapter, every other file too: the load
/// reads the adapter's revision from all of them, and a check of the copy is compared with it.
fn harnesses_fingerprint(harnesses: &Path) -> Fingerprint {
    let Ok(found) = zeno_adapters::directory::directories(harnesses) else { return Vec::new() };
    let mut seen = Vec::new();
    for directory in found {
        let files = [zeno_detect::MANIFEST_FILE, zeno_adapters::directory::FILE]
            .map(|file| directory.join(file))
            .into_iter()
            .chain(zeno_adapters::directory::named_files(&directory));
        for path in files {
            let metadata = std::fs::metadata(&path).ok();
            let mut name = path.strip_prefix(harnesses).unwrap_or(&path).as_os_str().to_os_string();
            if let Ok(resolved) = path.canonicalize() {
                name.push(" -> ");
                name.push(resolved);
            }
            seen.push((
                name,
                metadata.as_ref().map_or(0, std::fs::Metadata::len),
                metadata.and_then(|metadata| metadata.modified().ok()),
            ));
        }
        if zeno_adapters::directory::checks_its_copy(&directory) {
            let mut files = zeno_adapters::directory::regular_files(&directory).unwrap_or_default();
            files.sort_by(|(a, _), (b, _)| a.cmp(b));
            for (relative, metadata) in files {
                let path = directory.join(relative);
                let name = path.strip_prefix(harnesses).unwrap_or(&path).as_os_str().to_os_string();
                seen.push((name, metadata.len(), metadata.modified().ok()));
            }
        }
    }
    seen
}

/// Looks at a person's override and harness directories every [`OVERRIDES_LOOK`], and calls
/// `changed` when what they hold differs from what the manifests in use were read from, which
/// loading them again puts right. On a thread of its own, never joined: a directory can sit on a
/// mount that hangs, and a look that hangs costs only this thread. Ends once `stopped` says so.
/// Nothing to look at for a daemon with no home.
pub(crate) fn watch_directories(
    detecting: Arc<Detecting>,
    stopped: impl Fn() -> bool + Send + 'static,
    changed: impl Fn() + Send + 'static,
    mut look_at_harness_sync: impl FnMut() + Send + 'static,
) {
    if !detecting.directories.personal() {
        return;
    }
    let directories = detecting.directories.clone();
    let watching =
        std::thread::Builder::new().name("detect overrides".to_string()).spawn(move || {
            let look = overrides_look();
            loop {
                std::thread::sleep(look);
                if stopped() {
                    return;
                }
                if detecting.overrides_moved() {
                    log::info(
                        "daemon.detect.overrides_changed",
                        fields! {
                            "overrides" => directories.overrides.as_deref().unwrap_or(Path::new("")).display(),
                            "harnesses" => directories.harnesses.as_deref().unwrap_or(Path::new("")).display(),
                            "synced" => directories.synced.as_deref().unwrap_or(Path::new("")).display(),
                        },
                    );
                    changed();
                }
                look_at_harness_sync();
            }
        });
    if let Err(error) = watching {
        log::warn(
            "daemon.detect.overrides_unwatched",
            fields! {
                "error" => error,
                "impact" => "an override or harness directory saved while this daemon runs \
                             applies only when the app next connects",
                "check" => "whether the daemon is out of threads",
            },
        );
    }
}

fn load(app: &[(String, String)], directories: &Directories) -> Loaded {
    let started = clock::machine_now();
    // The directory is read at the end of a load that compiles every shipped manifest first,
    // which can take long enough under load for a file to be saved meanwhile. So it is looked at
    // on both sides of the load, and a load it changed during reads as unknown, which the next
    // look loads again.
    held();
    let before = directories.fingerprint();
    let packages = directories.package_layers();
    let (manifests, warnings) = Manifests::load(&directories.sources(app, &packages));
    let revisions = revisions(&manifests);
    let after = directories.fingerprint();
    let seen = (before == after).then_some(after);
    for warning in &warnings {
        // A warning's text already says what it costs and what to do.
        log::warn("daemon.detect.manifest_ignored", fields! { "warning" => warning });
    }
    log::info(
        "daemon.detect.loaded",
        fields! {
            "from_app" => app.len(),
            "ignored" => warnings.len(),
            "ms" => started.elapsed().as_millis(),
        },
    );
    let packages = packages.into_iter().map(|layer| layer.directory).collect();
    Loaded { manifests, ignored: warnings, revisions, packages, overrides: seen }
}

/// The revision of each adapter in `manifests` whose harness keeps a copy of it, read once a
/// load rather than by every `zeno window`, which compares its last check of the copy with it
/// (Fencil: `adapter-copy-check-cache`).
fn revisions(manifests: &Manifests) -> Revisions {
    let mut revisions = Revisions::new();
    for listed in manifests.listing() {
        let Some(adapter) = manifests.adapter_for(listed.agent.id()) else { continue };
        if adapter.adapter.helpers.differs.is_none() || revisions.contains_key(&adapter.directory) {
            continue;
        }
        match zeno_adapters::directory::revision(&adapter.directory) {
            Ok(revision) => {
                revisions.insert(adapter.directory.clone(), revision);
            }
            Err(error) => log::warn(
                "daemon.detect.adapter_unread",
                fields! {
                    "directory" => adapter.directory.display(),
                    "error" => error,
                    "impact" => "`zeno window` says nothing of whether this harness's copy of \
                                 its adapter is up to date",
                    "check" => "whether every file in the directory can be read",
                },
            ),
        }
    }
    revisions
}

/// One pane's detection, owned by its reader.
#[derive(Debug)]
pub(crate) struct Detection {
    detector: Detector,
    /// OSC 9 progress, which manifests match as the program wrote it: the terminal hands it on
    /// parsed, so the reader scans the raw output for it too.
    progress: Progress,
    due: Instant,
    /// Whether a Return or Esc left its dialog unchanged since the last publication.
    key_ignored: bool,
    /// Whether the last publication came after such a key.
    published_after_ignored_key: bool,
}

impl Detection {
    pub(crate) fn screen_wait_ran_out(&self) -> bool {
        self.detector.screen_wait_ran_out()
    }

    pub(crate) fn image_paste_ready(&self) -> bool {
        self.detector.image_paste_ready()
    }

    /// Detection for a pane whose shell is `shell`, when this daemon started one.
    pub(crate) fn new(shell: Option<i32>, now: Instant) -> Detection {
        let shell = shell.and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let detector = rechecking(Detector::new(shell, now));
        Detection {
            detector,
            progress: Progress::default(),
            due: now + Detector::FIRST_TICK,
            key_ignored: false,
            published_after_ignored_key: false,
        }
    }

    /// Where this pane's detection stands, for the daemon it is handed to.
    pub(crate) fn carried(&self, now: Moment) -> proto::handoff::Detection {
        let carried = self.detector.carried(now);
        let millis = |at: Duration| u32::try_from(at.as_millis()).unwrap_or(u32::MAX);
        let (emitted_agent, emitted_state) =
            carried.emitted.as_ref().map_or((None, proto::AgentState::Unknown), recorded);
        let (concluded_agent, concluded_state) =
            carried.concluded.as_ref().map_or((None, proto::AgentState::Unknown), recorded);
        let report = carried.report.as_ref();
        let pending = carried.pending.as_ref();
        proto::handoff::Detection {
            agent: carried.agent.as_ref().map(|agent| agent.id().to_string()),
            misses: carried.misses.into(),
            state: agent_state(carried.state).into(),
            visible: carried.visible,
            emitted: carried.emitted.is_some(),
            emitted_agent,
            emitted_state: emitted_state.into(),
            grace_left_ms: carried.grace_left.map(millis),
            idle_seen_ms_ago: carried.idle_seen_ago.map(millis),
            idle_confirmations: carried.idle_confirmations.into(),
            foreground_group: carried.foreground_group,
            probed: carried.probed,
            shell_clear_pending: carried.shell_clear_pending,
            shell_exit_reported: carried.shell_exit_reported,
            title_pending: carried.title_pending,
            progress: self.progress.get().to_string(),
            concluded: carried.concluded.is_some(),
            concluded_agent,
            concluded_state: concluded_state.into(),
            report_agent: report.map(|report| report.agent.id().to_string()),
            report_state: report
                .map_or(proto::AgentState::Unknown, |report| agent_state(report.state))
                .into(),
            report_ms_ago: report.map_or(0, |report| millis(report.ago)),
            report_confirmed: report.is_some_and(|report| report.confirmed),
            output_ms_ago: carried.output_ago.map(millis),
            emitted_reported: carried.emitted.as_ref().is_some_and(|emitted| emitted.reported),
            emitted_unreadable: carried.emitted.as_ref().is_some_and(|emitted| emitted.unreadable),
            rules_idle_ms_ago: carried.drift.rules_idle_ago.map(millis),
            unmatched_ms_ago: carried.drift.unmatched_ago.map(millis),
            working_ms_ago: carried.drift.working_ago.map(millis),
            active_ms_ago: carried.drift.active_ago.iter().copied().map(millis).collect(),
            blocker_ms_ago: carried.blocker_ago.map(millis),
            pending_agent: pending.map(|pending| pending.agent.id().to_string()),
            pending_state: pending
                .map_or(proto::AgentState::Unknown, |pending| agent_state(pending.state))
                .into(),
            pending_ms_ago: pending.map_or(0, |pending| millis(pending.ago)),
            emitted_source: carried
                .emitted
                .as_ref()
                .map_or(0, |said| state_source(said.source).into()),
            concluded_source: carried
                .concluded
                .as_ref()
                .map_or(0, |said| state_source(said.source).into()),
        }
    }

    /// Detection going on from where the daemon that handed the pane over left it.
    /// `title_writes` is the pane's count in this daemon.
    pub(crate) fn resumed(
        shell: Option<i32>,
        carried: &proto::handoff::Detection,
        now: clock::Both,
        title_writes: u64,
    ) -> Detection {
        let shell = shell.and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let millis = |ms: u32| Duration::from_millis(ms.into());
        let emitted = carried.emitted.then(|| Publication {
            agent: carried.emitted_agent.as_deref().map(Agent::new),
            state: state_of(carried.emitted_state()),
            source: state_source_of(carried.emitted_source(), carried.emitted_reported),
            reported: carried.emitted_reported,
            unreadable: carried.emitted_unreadable,
            waiting: None,
            prompt_covered_by: None,
            answering: false,
        });
        let concluded = carried.concluded.then(|| Publication {
            agent: carried.concluded_agent.as_deref().map(Agent::new),
            state: state_of(carried.concluded_state()),
            source: state_source_of(carried.concluded_source(), false),
            reported: false,
            unreadable: false,
            waiting: None,
            prompt_covered_by: None,
            answering: false,
        });
        let report = carried.report_agent.as_deref().map(|agent| CarriedReport {
            agent: Agent::new(agent),
            state: state_of(carried.report_state()),
            ago: millis(carried.report_ms_ago),
            confirmed: carried.report_confirmed,
        });
        let pending = carried.pending_agent.as_deref().map(|agent| CarriedReport {
            agent: Agent::new(agent),
            state: state_of(carried.pending_state()),
            ago: millis(carried.pending_ms_ago),
            confirmed: false,
        });
        let carried_here = Carried {
            agent: carried.agent.as_deref().map(Agent::new),
            misses: u8::try_from(carried.misses).unwrap_or(u8::MAX),
            state: state_of(carried.state()),
            visible: carried.visible,
            emitted,
            grace_left: carried.grace_left_ms.map(millis),
            idle_seen_ago: carried.idle_seen_ms_ago.map(millis),
            idle_confirmations: u8::try_from(carried.idle_confirmations).unwrap_or(u8::MAX),
            foreground_group: carried.foreground_group,
            probed: carried.probed,
            shell_clear_pending: carried.shell_clear_pending,
            shell_exit_reported: carried.shell_exit_reported,
            title_pending: carried.title_pending,
            concluded,
            report,
            pending,
            output_ago: carried.output_ms_ago.map(millis),
            drift: Drift {
                rules_idle_ago: carried.rules_idle_ms_ago.map(millis),
                unmatched_ago: carried.unmatched_ms_ago.map(millis),
                working_ago: carried.working_ms_ago.map(millis),
                active_ago: carried.active_ms_ago.iter().copied().map(millis).collect(),
            },
            blocker_ago: carried.blocker_ms_ago.map(millis),
        };
        let mut progress = Progress::default();
        if !carried.progress.is_empty() {
            progress.observe(format!("\x1b]9;{}\x07", carried.progress).as_bytes());
        }
        let detector =
            Detector::resumed(shell, carried_here, now.daemon, now.machine, title_writes);
        Detection {
            detector: rechecking(detector),
            progress,
            due: now.machine + Detector::FIRST_TICK,
            key_ignored: false,
            published_after_ignored_key: false,
        }
    }

    /// What the pane's agent says about its own state, ticked on at once.
    pub(crate) fn report(&mut self, agent: &str, state: State, now: clock::Both) {
        self.detector.report(Agent::new(agent), state, now.daemon);
        self.due = now.machine;
    }

    /// A Return or Esc somebody typed, ticked on at once: at a dialog the pane reads as blocked,
    /// it reads working from now until the screen shows what came of it.
    pub(crate) fn answered(&mut self, now: clock::Both) {
        self.detector.answered(now.daemon);
        self.due = now.machine;
    }

    /// Every chunk of the pane's output, in order, before the terminal is given it. Returns the
    /// OSC 9 payload when one arrived, for the pane's screen to hold beside the output.
    pub(crate) fn observe(
        &mut self,
        bytes: &[u8],
        private: impl FnMut(zeno_detect::Private<'_>),
    ) -> Option<&str> {
        self.progress.observe_with_private(bytes, private).then(|| self.progress.get())
    }

    /// The agent took a compaction the daemon typed, ticked on at once: it reads working until
    /// the compaction has run.
    pub(crate) fn compacting(&mut self, typed: Moment, now: clock::Both) {
        self.detector.compacting(typed, now.daemon);
        self.due = now.machine;
    }

    /// The agent reported its context compacted or replaced, ticked on at once.
    pub(crate) fn context_changed(&mut self) {
        self.detector.context_changed();
        self.due = clock::machine_now();
    }

    /// The title stands unread, as the last agent's, until a program writes another.
    pub(crate) fn title_inherited(&self) -> bool {
        self.detector.title_inherited()
    }

    /// The last OSC 9 payload, or empty.
    pub(crate) fn progress(&self) -> &str {
        self.progress.get()
    }

    pub(crate) fn osc_framing(&self) -> zeno_detect::OscFraming {
        self.progress.framing()
    }

    pub(crate) fn restore_osc_framing(&mut self, framing: zeno_detect::OscFraming) {
        self.progress.restore_framing(framing);
    }

    /// Whether what the last tick published came after a Return or Esc left its dialog
    /// unchanged, so that blocked is that dialog again.
    pub(crate) fn published_after_ignored_key(&self) -> bool {
        self.published_after_ignored_key
    }

    /// Ticks at once, rather than when the next tick was due.
    pub(crate) fn look_now(&mut self) {
        self.due = clock::machine_now();
    }

    pub(crate) fn in_startup_grace(&self) -> bool {
        self.detector.in_startup_grace()
    }

    pub(crate) fn has_agent(&self) -> bool {
        self.detector.agent().is_some()
    }

    /// When the next tick is due.
    pub(crate) fn due(&self) -> Instant {
        self.due
    }

    /// Detects, and says what to publish if anything changed.
    pub(crate) fn tick(
        &mut self,
        pane: &str,
        io: &PaneIo,
        detecting: &Detecting,
        now: clock::Both,
        foreground_group: Option<i32>,
    ) -> Option<Publication> {
        // Taken before the manifests are read, so a reset asked for by a reload runs against
        // the manifests that reload put in use, never the ones it replaced.
        let reset = io.take_detection_reset();
        let Some(manifests) = detecting.manifests() else {
            // Nothing has been detected yet, so a reset has nothing to undo.
            self.due = now.machine + Detector::FIRST_TICK;
            return None;
        };
        // The daemon that handed this pane over can have shipped a harness this one does not. With
        // no rules left to read it by, its agent would settle as idle, whatever it is doing.
        let unknown = |agent: &Agent| manifests.agent_named(agent.id()).is_none();
        if reset || self.detector.agent().is_some_and(unknown) {
            self.detector.reset();
        }
        let mut observed = Observed { io, progress: &mut self.progress, foreground_group };
        let tick = self.detector.tick(now.daemon, now.machine, &mut observed, &System, &manifests);
        io.set_agent_group(self.detector.agent_group());
        io.set_agent_pid(self.detector.agent_pid());
        self.due = now.machine + clock::nap(tick.next);
        self.key_ignored |= tick.key_ignored.is_some();
        self.published_after_ignored_key =
            tick.publication.is_some() && std::mem::take(&mut self.key_ignored);
        if let Some(screen) = tick.unreadable_screen {
            unreadable_warning(pane, self.detector.agent(), screen);
        }
        if let Some(ignored) = tick.key_ignored {
            let blocked_for = ignored
                .blocked_for
                .map_or_else(|| "unknown".to_string(), |blocked| blocked.as_millis().to_string());
            log::warn(
                "daemon.pane.key_ignored",
                fields! {
                    "serial" => io.serial,
                    "agent" => self.detector.agent().map_or_else(String::new, |agent| agent.id().to_string()),
                    "blocked_for_ms" => blocked_for,
                    "impact" => "a Return or Esc typed at the pane's dialog left it unchanged, so \
                                 the dialog is still waiting; whoever sent the key may believe \
                                 it was answered",
                    "check" => "how soon after the pane read blocked the key came \
                                (blocked_for_ms): a harness can draw a dialog before it takes \
                                keys. Send the key again once `zeno pane read` shows the \
                                dialog still there",
                },
            );
        }
        tick.publication
    }
}

fn unreadable_warning(pane: &str, agent: Option<&Agent>, screen: UnreadableScreen) {
    let (reason, why) = match screen.reason {
        UnreadableReason::Unmatched => {
            ("no_matching_rule", "the screen kept changing and no rule matched its latest frame")
        }
        UnreadableReason::IdleAgainstWorking => (
            "idle_against_working_report",
            "for a minute the screen kept changing and read idle while the agent reported working",
        ),
    };
    let mut fields = fields! {
        "pane" => pane,
        "agent" => agent.map_or("", Agent::id),
        "reason" => reason,
        "why" => why,
        "impact" => "Zeno may show the wrong state when the agent's report is missing or stale",
        "check" => "compare the harness and manifest versions and check whether the harness's hooks are installed",
    };
    if let Some(rule) = screen.last_matched_rule {
        fields.insert("last_matched_rule".into(), rule);
    }
    if let Some((state, age)) = screen.report {
        fields.insert("report_state".into(), state.as_str().into());
        fields.insert("report_age_ms".into(), age.as_millis().to_string());
    }
    log::warn("daemon.detection.unreadable", fields);
}

/// A publication as the pane's record holds it.
pub(crate) fn recorded(publication: &Publication) -> (Option<String>, proto::AgentState) {
    let state = agent_state(publication.state);
    (publication.agent.as_ref().map(|agent| agent.id().to_string()), state)
}

pub(crate) fn state_source(source: StateSource) -> proto::StateSource {
    match source {
        StateSource::Hook => proto::StateSource::Hook,
        StateSource::Screen => proto::StateSource::Screen,
        StateSource::Process => proto::StateSource::Process,
    }
}

fn state_source_of(source: proto::StateSource, reported: bool) -> StateSource {
    match source {
        proto::StateSource::Hook => StateSource::Hook,
        proto::StateSource::Screen => StateSource::Screen,
        _ if reported => StateSource::Hook,
        _ => StateSource::Process,
    }
}

fn agent_state(state: State) -> proto::AgentState {
    match state {
        State::Working => proto::AgentState::Working,
        State::Blocked => proto::AgentState::Blocked,
        State::Idle => proto::AgentState::Idle,
        State::Unknown => proto::AgentState::Unknown,
    }
}

pub(crate) fn state_of(state: proto::AgentState) -> State {
    match state {
        proto::AgentState::Working => State::Working,
        proto::AgentState::Blocked => State::Blocked,
        proto::AgentState::Idle => State::Idle,
        proto::AgentState::Unknown => State::Unknown,
    }
}

/// A pane as detection reads it.
struct Observed<'a> {
    io: &'a PaneIo,
    progress: &'a mut Progress,
    foreground_group: Option<i32>,
}

impl Pane for Observed<'_> {
    fn foreground_group(&self) -> Option<u32> {
        self.foreground_group.and_then(|group| u32::try_from(group).ok())
    }

    fn content_seq(&self) -> u64 {
        self.io.screen().content_seq()
    }

    fn input_at(&self) -> Option<Moment> {
        self.io.input_at()
    }

    fn screen_text(&mut self) -> String {
        let screen = self.io.screen();
        let terminal = screen.terminal();
        terminal.text(0, terminal.rows().saturating_sub(1))
    }

    fn drawn_and_typed(&mut self) -> (String, String) {
        let grid = {
            let screen = self.io.screen();
            let terminal = screen.terminal();
            terminal.viewport(terminal.columns(), terminal.rows())
        };
        crate::messages::views(&grid)
    }

    fn title(&self) -> String {
        self.io.screen().terminal().title()
    }

    fn title_writes(&self) -> u64 {
        self.io.screen().title_writes()
    }

    fn progress(&self) -> String {
        self.progress.get().to_string()
    }

    fn agent_changed(&mut self) {
        self.progress.clear();
        let mut screen = self.io.screen();
        screen.set_progress("");
        screen.inherit_title();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of this process's own for the test calling it, emptied. Each test names its
    /// own: they run side by side in one process, and two sharing a directory delete each other's
    /// files mid-test.
    fn scratch(name: &str) -> PathBuf {
        static TAKEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut taken = TAKEN.lock().unwrap();
        assert!(!taken.iter().any(|held| held == name), "two tests use the directory {name}");
        taken.push(name.to_string());
        let dir = std::env::temp_dir().join(format!("zeno-detect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn detecting(directories: Directories) -> Arc<Detecting> {
        let settings = zeno_core::telemetry::TelemetrySettings::default();
        let unused = Telemetry::beside(Path::new("/nonexistent/daemon.sock"), settings);
        Detecting::start(directories, Arc::new(unused))
    }

    /// Every field of a pane's detection, none at its default, so a field this daemon drops or
    /// mixes up on its way through reads differently coming back.
    fn handed_over() -> proto::handoff::Detection {
        proto::handoff::Detection {
            agent: Some("claude".to_string()),
            misses: 1,
            state: proto::AgentState::Blocked.into(),
            visible: true,
            emitted: true,
            emitted_agent: Some("claude".to_string()),
            emitted_state: proto::AgentState::Blocked.into(),
            emitted_source: proto::StateSource::Hook.into(),
            grace_left_ms: Some(1200),
            idle_seen_ms_ago: Some(300),
            idle_confirmations: 2,
            foreground_group: Some(4242),
            probed: true,
            shell_clear_pending: true,
            shell_exit_reported: true,
            title_pending: true,
            progress: "4;1;40".to_string(),
            concluded: true,
            concluded_agent: Some("claude".to_string()),
            concluded_state: proto::AgentState::Idle.into(),
            concluded_source: proto::StateSource::Screen.into(),
            report_agent: Some("claude".to_string()),
            report_state: proto::AgentState::Working.into(),
            report_ms_ago: 500,
            output_ms_ago: Some(50),
            emitted_reported: true,
            emitted_unreadable: true,
            rules_idle_ms_ago: Some(40_000),
            unmatched_ms_ago: Some(20_000),
            working_ms_ago: Some(30_000),
            active_ms_ago: vec![2000, 1000],
            report_confirmed: true,
            blocker_ms_ago: Some(3000),
            pending_agent: Some("claude".to_string()),
            pending_state: proto::AgentState::Blocked.into(),
            pending_ms_ago: 300,
        }
    }

    #[test]
    fn a_pane_handed_over_is_handed_on_as_it_came() {
        let now = clock::both();
        let carried = handed_over();
        let resumed = Detection::resumed(Some(100), &carried, now, 7);
        assert_eq!(resumed.carried(now.daemon), carried);
    }

    const SPRITE: &str = r#"
id = "sprite"

[[rules]]
id = "working"
state = "working"
priority = 10
region = "whole_recent"
contains = ["probe-state:working"]
"#;

    /// An override deleted after the manifests in use were read with it is a change, though no
    /// look ever saw it there: a load that reads the directory between two looks is how a
    /// deleted manifest went on detecting its agent.
    #[test]
    fn an_override_deleted_after_the_manifests_read_it_is_a_change() {
        let overrides = scratch("moved");
        std::fs::create_dir_all(&overrides).unwrap();
        std::fs::write(overrides.join("sprite.toml"), SPRITE).unwrap();
        let detecting =
            detecting(Directories { overrides: Some(overrides.clone()), ..Directories::default() });
        let manifests = detecting.manifests_within(Duration::from_secs(30));
        assert!(manifests.expect("the first load").agent_named("sprite").is_some());
        assert!(!detecting.overrides_moved(), "nothing has changed since the load");

        std::fs::remove_file(overrides.join("sprite.toml")).unwrap();
        assert!(detecting.overrides_moved());
        let changed = detecting.adopt(detecting.load(&[]));
        assert_eq!(changed.iter().map(Agent::id).collect::<Vec<_>>(), ["sprite"]);
        assert!(!detecting.overrides_moved(), "the reload read the directory as it is now");

        // A load the directory changed during says nothing of what it read.
        detecting.adopt(Loaded {
            manifests: Manifests::load(&zeno_detect::Sources::default()).0,
            ignored: Vec::new(),
            revisions: Revisions::new(),
            packages: Vec::new(),
            overrides: None,
        });
        assert!(detecting.overrides_moved());
        let _ = std::fs::remove_dir_all(&overrides);
    }

    /// A sync dates every file it unpacks 1970, so a synced manifest edited without changing its
    /// size is told from the one before by the stamp the sync leaves, not by its date.
    #[test]
    fn a_synced_edit_that_keeps_the_size_is_a_change() {
        let synced = scratch("synced");
        let sprite = synced.join("sprite");
        std::fs::create_dir_all(&sprite).unwrap();
        let unpack = |manifest: &str, stamp: &str| {
            let path = sprite.join("manifest.toml");
            std::fs::write(&path, manifest).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
            std::fs::write(synced.join(zeno_daemon_client::directory_sync::STAMP), stamp).unwrap();
        };
        unpack(SPRITE, "first");
        let detecting =
            detecting(Directories { synced: Some(synced.clone()), ..Directories::default() });
        let manifests = detecting.manifests_within(Duration::from_secs(30));
        assert!(manifests.expect("the first load").agent_named("sprite").is_some());
        assert!(!detecting.overrides_moved(), "nothing has changed since the load");

        let edited = SPRITE.replacen("priority = 10", "priority = 11", 1);
        assert_eq!(edited.len(), SPRITE.len());
        unpack(&edited, "second");
        assert!(detecting.overrides_moved(), "the stamp says a new sync landed");
        let _ = std::fs::remove_dir_all(&synced);
    }

    /// A sync keeps its copy behind a link it replaces whole: the layer loads through the link,
    /// and the replacement reads as a change, since the stamp it leads to is the next sync's.
    #[test]
    fn a_synced_layer_loads_through_the_sync_s_link_and_its_replacement_is_a_change() {
        let root = scratch("relinked");
        let copy = |name: &str, stamp: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("sprite")).unwrap();
            std::fs::write(dir.join("sprite/manifest.toml"), SPRITE).unwrap();
            std::fs::write(dir.join(zeno_daemon_client::directory_sync::STAMP), stamp).unwrap();
        };
        let synced = root.join("harnesses");
        copy("harnesses.1.first", "first");
        std::os::unix::fs::symlink("harnesses.1.first", &synced).unwrap();
        let detecting =
            detecting(Directories { synced: Some(synced.clone()), ..Directories::default() });
        let manifests = detecting.manifests_within(Duration::from_secs(30));
        assert!(manifests.expect("the first load").agent_named("sprite").is_some());
        assert!(!detecting.overrides_moved(), "nothing has changed since the load");

        copy("harnesses.2.second", "second");
        std::os::unix::fs::symlink("harnesses.2.second", root.join("next")).unwrap();
        std::fs::rename(root.join("next"), &synced).unwrap();
        assert!(detecting.overrides_moved(), "the link leads to the next sync's copy");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A harness directory whose `adapter.toml` names a file not yet written keeps detection
    /// without the adapter, and writing the file is a change that loads the adapter: copying a
    /// directory in can land the adapter before its files.
    #[test]
    fn a_file_an_adapter_names_appearing_is_a_change() {
        let harnesses = scratch("named");
        let sprite = harnesses.join("sprite");
        std::fs::create_dir_all(&sprite).unwrap();
        std::fs::write(sprite.join("manifest.toml"), SPRITE).unwrap();
        std::fs::write(
            sprite.join("adapter.toml"),
            "contract = 1\nname = \"Sprite\"\n[install]\nrun = [[\"{dir}/install.sh\"]]\n",
        )
        .unwrap();
        let detecting =
            detecting(Directories { harnesses: Some(harnesses.clone()), ..Directories::default() });
        let manifests =
            detecting.manifests_within(Duration::from_secs(30)).expect("the first load");
        assert!(manifests.agent_named("sprite").is_some());
        assert!(manifests.adapter_for("sprite").is_none());
        assert!(!detecting.overrides_moved(), "nothing has changed since the load");

        std::fs::write(sprite.join("install.sh"), "").unwrap();
        assert!(detecting.overrides_moved());
        detecting.adopt(detecting.load(&[]));
        assert!(detecting.manifests().expect("reloaded").adapter_for("sprite").is_some());
        let _ = std::fs::remove_dir_all(&harnesses);
    }

    /// A link an adapter names moved to another file is a change, whatever that file's size and
    /// time: where it leads decides whether the directory loads.
    #[test]
    fn a_link_an_adapter_names_leading_elsewhere_is_a_change() {
        let harnesses = scratch("relink-target");
        let sprite = harnesses.join("sprite");
        std::fs::create_dir_all(&sprite).unwrap();
        std::fs::write(
            sprite.join("adapter.toml"),
            "contract = 1\nname = \"Sprite\"\n[install]\nrun = [[\"{dir}/install.sh\"]]\n",
        )
        .unwrap();
        let written = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for target in ["a.sh", "b.sh"] {
            let file = std::fs::File::create(sprite.join(target)).unwrap();
            file.set_modified(written).unwrap();
        }
        std::os::unix::fs::symlink("a.sh", sprite.join("install.sh")).unwrap();
        let before = harnesses_fingerprint(&harnesses);
        std::fs::remove_file(sprite.join("install.sh")).unwrap();
        std::os::unix::fs::symlink("b.sh", sprite.join("install.sh")).unwrap();
        let after = harnesses_fingerprint(&harnesses);
        let _ = std::fs::remove_dir_all(&harnesses);
        assert_ne!(before, after);
    }

    /// A reload that changes only where a manifest came from, or what was ignored, starts no
    /// pane's detection over and is still what the daemon says it has.
    #[test]
    fn a_reload_that_changes_only_sources_and_ignored_files_is_put_in_use() {
        let overrides = scratch("sources");
        std::fs::create_dir_all(&overrides).unwrap();
        std::fs::write(overrides.join("broken.toml"), "id = ").unwrap();
        // Claude Code's manifest is one of the harness directories Zeno ships.
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        let detecting = detecting(Directories {
            shipped: Some(shipped),
            overrides: Some(overrides.clone()),
            ..Directories::default()
        });
        detecting.manifests_within(Duration::from_secs(30)).expect("the first load");
        let ignored = detecting.listing().unwrap().ignored;
        assert_eq!(ignored.len(), 1, "the broken file is kept as ignored");

        let claude = include_str!("../../../extras/harnesses/claude/manifest.toml");
        std::fs::write(overrides.join("claude.toml"), claude).unwrap();
        std::fs::remove_file(overrides.join("broken.toml")).unwrap();
        let changed = detecting.adopt(detecting.load(&[]));
        assert_eq!(changed, [], "the same text detects the same way");
        let Listing { manifests, ignored, .. } = detecting.listing().unwrap();
        assert_eq!(
            manifests.source(&Agent::new("claude")),
            Some(&zeno_detect::Source::Override(overrides.join("claude.toml")))
        );
        assert!(ignored.is_empty(), "the file that was ignored is gone: {ignored:?}");
        let _ = std::fs::remove_dir_all(&overrides);
    }
}
