//! Copies of files and folders between machines: this one, and any this daemon has an SSH link
//! to.
//!
//! One place runs every copy, whoever asks for it: a file dropped on a pane, `zeno cp`, a
//! program. Each asks with [`Copies::run`] or over the socket with `RunCopy`, and gets the same
//! names, progress and cancellation. The bytes pass through this daemon (`zeno_ssh::copy`), over
//! each machine's second SSH connection (`MachineLinks::lease`), so typing in its panes does not
//! wait behind them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;
use zeno_daemon_proto::install::drops_directory;
use zeno_daemon_proto::run_copy::Target;
use zeno_ssh::copy::{self, End, Failure, Measured, Watch};
use zeno_ssh::{Lease, quoted};

use crate::clock;
use crate::machine_links::MachineLinks;
use crate::session::{Reply, Shared};

/// The most one copy brings to a machine's drops folder, all of its files together: the size of
/// the cache a pasted image goes to.
const MAX_DROP_BYTES: u64 = 1 << 30;

/// A copy shorter than this is never shown.
const SHOWN_AFTER: Duration = Duration::from_secs(1);
/// Between two events about running copies: at least the first when something moved, and at most
/// the second whether or not it did, which is how a window that has just connected learns of one.
const EVENT_EVERY: (Duration, Duration) = (Duration::from_millis(250), Duration::from_secs(1));
const TICK: Duration = Duration::from_millis(100);

/// How long nothing may move before a copy counts as stalled. Counting the files of a large
/// folder, logging in, and waiting for the last bytes to cross a slow link all take a while with
/// nothing wrong.
const STALLED_AFTER: Duration = Duration::from_secs(5);
const STALLED_AFTER_BETWEEN: Duration = Duration::from_secs(30);

/// How long copies that are being ended have to say so.
const STOPS_WITHIN: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(crate) struct Copies {
    state: Mutex<State>,
    ended: Condvar,
}

#[derive(Debug, Default)]
struct State {
    running: Vec<Running>,
    /// Why no copy may start, while that holds.
    refusing: Option<&'static str>,
    told: Vec<proto::RunningCopy>,
    told_at: Option<Instant>,
}

#[derive(Debug)]
struct Running {
    began: Instant,
    watch: Arc<Watch>,
    described: proto::RunningCopy,
    /// What the watch said when it last said something new.
    progress: (bool, u64),
    progress_at: Instant,
    /// Why this daemon ended it.
    stopped: Option<&'static str>,
}

/// A copy that did not finish.
#[derive(Debug)]
pub(crate) struct Stopped {
    /// Where the sources before the one that failed are now.
    pub(crate) arrived: Vec<String>,
    pub(crate) why: Failure,
}

impl From<Failure> for Stopped {
    fn from(why: Failure) -> Stopped {
        Stopped { arrived: Vec::new(), why }
    }
}

impl Copies {
    /// Copies files and folders and returns where each is, in the order asked. Blocks until the
    /// last has arrived, so call it from a thread of its own.
    ///
    /// `asked` says what `RunCopy` in `zeno_daemon.proto` does. A machine is named as its SSH
    /// link is, or empty for this one; both ends may be SSH machines. A name that is taken in a
    /// directory gets a number and nothing is replaced, unless `replacing` names the file to
    /// replace. A source that fails or a cancel leaves nothing of that source at the target.
    ///
    /// `still_wanted` is asked ten times a second, and the copy is canceled once it says no. So
    /// is one that [`cancel`](Self::cancel) names by its id.
    pub(crate) fn run(
        shared: &Shared,
        asked: proto::RunCopy,
        still_wanted: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<String>, Stopped> {
        let copies = &shared.copies;
        let copy = Copy::checked(asked)?;
        let watch = copies.begin(&copy)?;
        let began = clock::machine_now();
        let ended = std::thread::scope(|scope| {
            let (_finished, running) = mpsc::channel::<()>();
            let watching = Arc::clone(&watch);
            std::thread::Builder::new()
                .name("copy progress".into())
                .spawn_scoped(scope, move || {
                    loop {
                        if !still_wanted() {
                            watching.cancel();
                        }
                        copies.tell(shared);
                        if running.recv_timeout(TICK) != Err(RecvTimeoutError::Timeout) {
                            break;
                        }
                    }
                })
                .map_err(|error| Failure::Failed(format!("could not start copying: {error}")))?;
            copy.carry_out(shared, &watch)
        });
        let stopped = copies.end(&copy.id);
        copies.tell(shared);
        let ended = ended.map_err(|mut ended| {
            if let (Failure::Canceled, Some(why)) = (&ended.why, stopped) {
                ended.why = Failure::Failed(why.to_string());
            }
            ended
        });
        let (outcome, why) = match &ended {
            Ok(_) => ("done", ""),
            Err(Stopped { why: Failure::Canceled, .. }) => ("canceled", ""),
            Err(Stopped { why: Failure::Failed(why), .. }) => ("failed", why.as_str()),
            Err(Stopped { why: Failure::Unknown(why), .. }) => ("unconfirmed", why.as_str()),
        };
        log::info(
            "copies.ended",
            fields! {
                "outcome" => outcome,
                "why" => why,
                "from" => copy.sources[0].machine.clone(),
                "to" => copy.to().machine.clone(),
                "sources" => copy.sources.len(),
                "moved_bytes" => watch.moved_bytes(),
                "took_ms" => u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
            },
        );
        ended
    }

    /// [`Copies::run`] for a request over the socket.
    pub(crate) fn answer(
        shared: &Shared,
        asked: proto::RunCopy,
        still_wanted: &(dyn Fn() -> bool + Sync),
    ) -> Reply {
        let (paths, why) = match Copies::run(shared, asked, still_wanted) {
            Ok(paths) => (paths, None),
            Err(stopped) => (stopped.arrived, Some(stopped.why)),
        };
        let copied = proto::Copied {
            paths,
            unconfirmed: matches!(why, Some(Failure::Unknown(_))),
            canceled: matches!(why, Some(Failure::Canceled)),
        };
        let reply = match why {
            None => Reply::done(),
            Some(Failure::Canceled) => Reply::refused("the copy was canceled"),
            Some(Failure::Failed(why)) => Reply::refused(why),
            Some(Failure::Unknown(why)) => Reply::refused(format!(
                "the connection ended before the copy was confirmed, so it may have arrived: {why}"
            )),
        };
        Reply { detail: Some(Box::new(proto::answer::Detail::Copied(copied))), ..reply }
    }

    pub(crate) fn cancel(&self, id: &str) -> Reply {
        let state = self.lock();
        match state.running.iter().find(|running| running.described.id == id) {
            Some(running) => {
                running.watch.cancel();
                Reply::done()
            }
            None => Reply::not_there(format!("no running copy has the id {id:?}")),
        }
    }

    /// Ends every copy and refuses others, saying `why`, until [`resume`](Self::resume). Waits a
    /// moment for whoever asked for each to be told.
    pub(crate) fn stop(&self, why: &'static str) {
        let mut state = self.lock();
        state.refusing = Some(why);
        for running in &mut state.running {
            running.stopped = Some(why);
            running.watch.cancel();
        }
        let _ended = self
            .ended
            .wait_timeout_while(state, STOPS_WITHIN, |state| !state.running.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
    }

    pub(crate) fn resume(&self) {
        self.lock().refusing = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        poison::lock(&self.state, "copies")
    }

    fn begin(&self, copy: &Copy) -> Result<Arc<Watch>, Failure> {
        let mut state = self.lock();
        if let Some(why) = state.refusing {
            return Err(Failure::Failed(why.to_string()));
        }
        if state.running.iter().any(|running| running.described.id == copy.id) {
            return Err(Failure::Failed(format!("a copy with the id {:?} is running", copy.id)));
        }
        let watch = Arc::new(Watch::default());
        let now = clock::machine_now();
        state.running.push(Running {
            began: now,
            watch: Arc::clone(&watch),
            described: copy.described(),
            progress: (false, 0),
            progress_at: now,
            stopped: None,
        });
        Ok(watch)
    }

    fn measured(&self, id: &str, total_bytes: u64) {
        let mut state = self.lock();
        if let Some(running) = state.running.iter_mut().find(|running| running.described.id == id) {
            running.described.total_bytes = total_bytes;
        }
    }

    fn end(&self, id: &str) -> Option<&'static str> {
        let mut state = self.lock();
        let at = state.running.iter().position(|running| running.described.id == id)?;
        let ended = state.running.remove(at);
        self.ended.notify_all();
        ended.stopped
    }

    /// Tells every window about the running copies, when there is something to tell. The lock is
    /// held until it is sent, so that two threads cannot send theirs in the wrong order and leave
    /// a copy that has ended on screen.
    fn tell(&self, shared: &Shared) {
        let now = clock::machine_now();
        let mut state = self.lock();
        if let Some(copies) = state.news(now) {
            shared
                .lock()
                .emit_volatile(proto::event::Event::CopiesChanged(proto::CopiesChanged { copies }));
        }
    }
}

impl State {
    fn news(&mut self, now: Instant) -> Option<Vec<proto::RunningCopy>> {
        let copies: Vec<_> =
            self.running.iter_mut().filter_map(|running| running.at(now)).collect();
        let same_copies =
            copies.iter().map(|copy| &copy.id).eq(self.told.iter().map(|copy| &copy.id));
        let since = self.told_at.map_or(Duration::MAX, |told_at| now - told_at);
        let due = if copies.is_empty() || !same_copies {
            !same_copies
        } else {
            since >= EVENT_EVERY.1 || (since >= EVENT_EVERY.0 && copies != self.told)
        };
        due.then(|| {
            self.told_at = Some(now);
            self.told.clone_from(&copies);
            copies
        })
    }
}

impl Running {
    /// How it stands, once it has lasted long enough to be shown.
    fn at(&mut self, now: Instant) -> Option<proto::RunningCopy> {
        let progress = (self.watch.is_sending(), self.watch.moved_bytes());
        if progress != self.progress {
            self.progress = progress;
            self.progress_at = now;
        }
        let patience = if progress.0 { STALLED_AFTER } else { STALLED_AFTER_BETWEEN };
        self.described.moved_bytes = progress.1;
        self.described.stalled = now - self.progress_at >= patience;
        (now - self.began >= SHOWN_AFTER).then(|| self.described.clone())
    }
}

/// A request that makes sense, whatever the machines it names turn out to hold.
#[derive(Debug)]
struct Copy {
    id: String,
    sources: Vec<proto::CopyPlace>,
    target: Target,
}

/// The machines a copy involves, each with the lease that keeps its connection.
struct Machines<'a> {
    shared: &'a Shared,
    reached: BTreeMap<String, (End, Option<Lease>)>,
}

impl Machines<'_> {
    fn reach(&mut self, place: &proto::CopyPlace) -> Result<End, Failure> {
        let links = &self.shared.machine_links;
        let end = if let Some((end, _)) = self.reached.get(&place.machine) {
            end.clone()
        } else {
            let (end, lease) = if place.machine.is_empty() {
                (End::Here, None)
            } else {
                let lease = links.lease(&place.machine).map_err(Failure::Failed)?;
                let name = place.machine.clone();
                (End::There { name, remote: lease.remote().clone() }, Some(lease))
            };
            self.reached.insert(place.machine.clone(), (end.clone(), lease));
            end
        };
        // Asked after the lease, so that it is about the link the lease is on.
        if let Some(expected) = &place.expected_daemon_socket
            && !links.leads_to(&place.machine, expected)
        {
            return Err(Failure::Failed(format!(
                "{}'s SSH link changed before the copy began, so nothing was copied",
                place.machine
            )));
        }
        Ok(end)
    }
}

impl Copy {
    fn checked(asked: proto::RunCopy) -> Result<Copy, Failure> {
        let refused = |why: String| Err(Failure::Failed(why));
        let proto::RunCopy { id, sources, target } = asked;
        if id.is_empty()
            || id.len() > 64
            || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return refused(format!("a copy's id is one word of letters and digits, not {id:?}"));
        }
        let Some(target) = target else {
            return refused("the copy names no place to go".into());
        };
        if sources.is_empty() {
            return refused("the copy names nothing to copy".into());
        }
        let named = match &target {
            Target::Into(place) | Target::Replacing(place) => Some(&place.path),
            Target::Drops(_) => None,
        };
        for path in sources.iter().map(|source| &source.path).chain(named) {
            if !path.starts_with('/') || path.chars().any(char::is_control) {
                return refused(format!(
                    "a copy needs absolute paths without control characters, not {path:?}"
                ));
            }
        }
        if matches!(target, Target::Replacing(_)) && sources.len() != 1 {
            return refused("only one file can replace another".into());
        }
        let directory = match &target {
            Target::Into(place) => Some((&place.machine, Path::new(&place.path))),
            Target::Replacing(place) => {
                Path::new(&place.path).parent().map(|parent| (&place.machine, parent))
            }
            Target::Drops(_) => None,
        };
        if let Some((machine, directory)) = directory
            && let Some(source) = sources
                .iter()
                .find(|source| source.machine == *machine && directory.starts_with(&source.path))
        {
            return refused(format!("{} cannot be copied into itself", name_of(&source.path)));
        }
        Ok(Copy { id, sources, target })
    }

    fn to(&self) -> &proto::CopyPlace {
        match &self.target {
            Target::Into(place) | Target::Replacing(place) | Target::Drops(place) => place,
        }
    }

    fn described(&self) -> proto::RunningCopy {
        let first = &self.sources[0];
        proto::RunningCopy {
            id: self.id.clone(),
            name: name_of(&first.path).to_string(),
            source_count: u32::try_from(self.sources.len()).unwrap_or(u32::MAX),
            from_machine: first.machine.clone(),
            to_machine: self.to().machine.clone(),
            ..proto::RunningCopy::default()
        }
    }

    fn carry_out(&self, shared: &Shared, watch: &Watch) -> Result<Vec<String>, Stopped> {
        let mut machines = Machines { shared, reached: BTreeMap::new() };
        let to = machines.reach(self.to())?;
        let mut from = Vec::new();
        for source in &self.sources {
            from.push(machines.reach(source)?);
        }
        let measured = self.measure(&from, watch)?;
        let total_bytes =
            measured.iter().fold(0u64, |total, each| total.saturating_add(each.bytes));
        shared.copies.measured(&self.id, total_bytes);

        let mut minter = Minter::new(Mint::Drawn);
        let made = match &self.target {
            Target::Drops(place) => {
                if total_bytes > MAX_DROP_BYTES {
                    return Err(Failure::Failed(format!(
                        "at most {} MiB is copied to another machine in one drop",
                        MAX_DROP_BYTES >> 20
                    ))
                    .into());
                }
                let root = drops_root(shared, place).map_err(Failure::Failed)?;
                let made: Vec<String> =
                    self.sources.iter().map(|_| format!("{root}/drop-{}", minter.pane())).collect();
                to.shell(&placing(&root, &made), watch).map_err(|why| {
                    in_words(why, |why| {
                        format!("could not make a place for the files on that machine: {why}")
                    })
                })?;
                Some(made)
            }
            _ => None,
        };

        let mut arrived = Vec::new();
        for (index, (source, measured)) in self.sources.iter().zip(measured).enumerate() {
            let target = match (&self.target, &made) {
                (_, Some(made)) => copy::Target::Into(&made[index]),
                (Target::Replacing(place), _) => copy::Target::Replacing(&place.path),
                (Target::Into(place) | Target::Drops(place), _) => copy::Target::Into(&place.path),
            };
            let staged = minter.pane().to_string();
            match copy::copy(&from[index], &source.path, measured, &to, target, &staged, watch) {
                Ok(path) => arrived.push(path),
                Err(why) => {
                    let why = if self.sources.len() == 1 {
                        why
                    } else {
                        in_words(why, |why| format!("{}: {why}", name_of(&source.path)))
                    };
                    return Err(match made {
                        Some(made) => {
                            let lease = machines.reached.remove(&self.to().machine);
                            remove_later(to, lease.and_then(|(_, lease)| lease), &made);
                            // Whatever arrived is removed, so there is nothing to look for.
                            match why {
                                Failure::Unknown(why) => Failure::Failed(why).into(),
                                why => why.into(),
                            }
                        }
                        None => Stopped { arrived, why },
                    });
                }
            }
        }
        Ok(arrived)
    }

    /// What each source holds, asking each machine once.
    fn measure(&self, from: &[End], watch: &Watch) -> Result<Vec<Measured>, Failure> {
        let mut machines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, source) in self.sources.iter().enumerate() {
            machines.entry(&source.machine).or_default().push(index);
        }
        let mut all = BTreeMap::new();
        for indexes in machines.values() {
            let paths: Vec<String> =
                indexes.iter().map(|index| self.sources[*index].path.clone()).collect();
            let measured = copy::measure(&from[indexes[0]], &paths, watch)?;
            all.extend(indexes.iter().copied().zip(measured));
        }
        Ok(all.into_values().collect())
    }
}

fn in_words(why: Failure, words: impl FnOnce(String) -> String) -> Failure {
    match why {
        Failure::Canceled => Failure::Canceled,
        Failure::Failed(why) => Failure::Failed(words(why)),
        Failure::Unknown(why) => Failure::Unknown(words(why)),
    }
}

fn name_of(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn drops_root(shared: &Shared, place: &proto::CopyPlace) -> Result<String, String> {
    let socket = if place.machine.is_empty() {
        shared.socket.path.to_string_lossy().into_owned()
    } else {
        let links: &MachineLinks = &shared.machine_links;
        links
            .far_socket(&place.machine)
            .ok_or_else(|| format!("{}'s daemon has not been reached", place.machine))?
    };
    let root = drops_directory(Path::new(&socket));
    root.to_str()
        .filter(|root| root.starts_with('/') && !root.chars().any(char::is_control))
        .map(str::to_string)
        .ok_or_else(|| format!("that machine's daemon has a socket Zeno cannot use: {socket:?}"))
}

/// The script that makes each drop's directory, after making sure the directory holding them is
/// a real one this user owns, in a directory nobody else can replace it in: a link or somebody
/// else's directory there, then or later, would send the copies wherever it pointed, or show
/// them to its owner. A parent writable by the user's own group passes, as a umask of 002 makes
/// it.
fn placing(root: &str, directories: &[String]) -> String {
    let parent = quoted(Path::new(root).parent().and_then(Path::to_str).unwrap_or("/"));
    let root = quoted(root);
    let made = words(directories);
    format!(
        "umask 077\n\
         me=\"$(id -u)\"\n\
         if [ -z \"$(find {parent} -maxdepth 0 -type d -user \"$me\" ! -perm -0002 \
         \\( ! -perm -0020 -o -group \"$(id -g)\" \\))\" ]; \
         then echo 'the daemon directory there is writable by other users' >&2; exit 1; fi\n\
         mkdir -p {root} || exit 1\n\
         if [ -L {root} ] || [ -z \"$(find {root} -maxdepth 0 -type d -user \"$me\")\" ]; \
         then echo 'the drops directory is not a directory this user owns' >&2; exit 1; fi\n\
         chmod 700 {root} && mkdir -- {made}\n"
    )
}

fn words(paths: &[String]) -> String {
    paths.iter().map(|path| quoted(path)).collect::<Vec<_>>().join(" ")
}

/// Removes what a failed drop left, on a thread of its own: the link that failed the drop may
/// take minutes to answer. What cannot be removed goes with the week-old drops.
fn remove_later(end: End, lease: Option<Lease>, directories: &[String]) {
    let made = words(directories);
    let script = format!("chmod -R u+rwx -- {made}\nrm -rf -- {made}\n");
    let _ = std::thread::Builder::new().name("drop cleanup".into()).spawn(move || {
        let _held = lease;
        let _ = end.shell(&script, &Watch::default());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(path: &str) -> proto::CopyPlace {
        proto::CopyPlace { path: path.to_string(), ..proto::CopyPlace::default() }
    }

    fn asked(id: &str, sources: &[&str], target: Option<Target>) -> proto::RunCopy {
        proto::RunCopy {
            id: id.to_string(),
            sources: sources.iter().map(|path| place(path)).collect(),
            target,
        }
    }

    #[test]
    fn a_request_that_makes_no_sense_is_refused_whole() {
        let into = || Some(Target::Into(place("/to")));
        assert!(Copy::checked(asked("c1", &["/a", "/b"], into())).is_ok());
        for (refused, why) in [
            (asked("", &["/a"], into()), "no id"),
            (asked("a b", &["/a"], into()), "an id of two words"),
            (asked("c1", &[], into()), "no sources"),
            (asked("c1", &["/a"], None), "no target"),
            (asked("c1", &["a"], into()), "a relative source"),
            (asked("c1", &["/a\nb"], into()), "a line break"),
            (asked("c1", &["/a"], Some(Target::Into(place("to")))), "a relative target"),
            (asked("c1", &["/a", "/b"], Some(Target::Replacing(place("/to")))), "two for one"),
        ] {
            assert!(Copy::checked(refused).is_err(), "{why}");
        }
    }

    #[test]
    fn a_folder_is_not_copied_into_itself_or_a_folder_inside_it() {
        let refused = |sources: &[&str], target| {
            Copy::checked(asked("c1", sources, Some(target))).err().map(|why| match why {
                Failure::Failed(why) => why,
                other => panic!("{other:?}"),
            })
        };
        let into = |path| Target::Into(place(path));
        let words = Some("tree cannot be copied into itself".to_string());
        assert_eq!(refused(&["/a/tree"], into("/a/tree")), words);
        assert_eq!(refused(&["/a/tree/"], into("/a/tree/deep/er")), words);
        assert_eq!(refused(&["/a/one", "/a/tree"], into("/a/tree")), words);
        assert_eq!(refused(&["/a/tree"], Target::Replacing(place("/a/tree/one"))), words);

        assert_eq!(refused(&["/a/tree"], into("/a")), None);
        assert_eq!(refused(&["/a/tree"], into("/a/tree-2")), None);
        assert_eq!(refused(&["/a/tree"], Target::Replacing(place("/a/tree"))), None);
        let there = proto::CopyPlace { machine: "devenv".into(), ..place("/a/tree") };
        assert_eq!(refused(&["/a/tree"], Target::Into(there)), None);
    }

    fn state(began: Instant) -> (State, Arc<Watch>) {
        let copies = Copies::default();
        let copy = Copy::checked(asked("c1", &["/from/a.txt"], Some(Target::Into(place("/to")))));
        let watch = copies.begin(&copy.unwrap()).unwrap();
        let mut state = copies.state.into_inner().unwrap();
        state.running[0].began = began;
        state.running[0].progress_at = began;
        (state, watch)
    }

    #[test]
    fn a_copy_is_told_of_after_a_second_then_every_second_and_once_more_as_it_ends() {
        let began = Instant::now();
        let (mut state, _watch) = state(began);
        let at = |ms: u64| began + Duration::from_millis(ms);
        assert_eq!(state.news(at(900)), None);
        let told = state.news(at(1000)).unwrap();
        assert_eq!((told[0].name.as_str(), told[0].source_count), ("a.txt", 1));
        assert_eq!(state.news(at(1900)), None, "nothing moved");
        assert!(state.news(at(2000)).is_some());
        state.running[0].described.total_bytes = 7;
        assert_eq!(state.news(at(2200)), None, "no more than four times a second");
        assert!(state.news(at(2250)).is_some());
        state.running.clear();
        assert_eq!(state.news(at(2260)), Some(Vec::new()));
        assert_eq!(state.news(at(9000)), None);
    }

    #[test]
    fn a_copy_that_ends_within_a_second_is_never_told_of() {
        let began = Instant::now();
        let (mut state, _watch) = state(began);
        assert_eq!(state.news(began + Duration::from_millis(500)), None);
        state.running.clear();
        assert_eq!(state.news(began + Duration::from_secs(2)), None);
    }

    fn placed(parent: &Path) -> std::process::Output {
        let drops = parent.join("daemon.drops");
        let made = drops.join("drop-a").to_string_lossy().into_owned();
        std::process::Command::new("/bin/sh")
            .args(["-c", &placing(drops.to_str().unwrap(), &[made])])
            .output()
            .unwrap()
    }

    #[test]
    fn drops_are_placed_only_in_a_private_root_nobody_else_can_replace() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = std::env::temp_dir().join(format!("zeno-place-{}", std::process::id()));
        let parent = scratch.join("daemon");
        std::fs::create_dir_all(&parent).unwrap();
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        mode(&parent, 0o755);
        let first = placed(&parent);
        assert!(first.status.success(), "{first:?}");
        let root = parent.join("daemon.drops");
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(root.join("drop-a").is_dir());

        mode(&parent, 0o777);
        std::fs::remove_dir(root.join("drop-a")).unwrap();
        let open = placed(&parent);
        assert!(!open.status.success() && !root.join("drop-a").exists(), "{open:?}");

        mode(&parent, 0o755);
        std::fs::rename(&root, scratch.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(scratch.join("elsewhere"), &root).unwrap();
        let linked = placed(&parent);
        assert!(!linked.status.success(), "{linked:?}");
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
