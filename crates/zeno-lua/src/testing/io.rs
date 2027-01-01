use std::collections::{BTreeMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::host::{
    DEFAULT_MAX_SPAWNS, Exec, ExecId, ExecResult, FileStat, IoFailure, MAX_FILE_BYTES,
    OutputStream, PidExit, PidInfo, PidWatch, PluginIdentity, ProcessEvent, ProcessId, Spawn,
    SpawnExit, SpawnStreams, WatchingPid, WriteFile, expand_home,
};
use crate::spawn_output::SpawnOutput;

/// Where the files of other machines are kept, which this machine does not have.
pub(super) const MACHINES: &str = "/machines";

#[derive(Debug, Default)]
pub(super) struct Files {
    entries: BTreeMap<PathBuf, Entry>,
}

#[derive(Debug)]
struct Entry {
    content: Option<Vec<u8>>,
    modified_at_ms: u64,
}

fn path_in_home(path: &str, home: &str) -> Result<PathBuf, IoFailure> {
    if path.is_empty() || path.contains('\0') {
        return Err(IoFailure::new("invalid_path"));
    }
    let expanded = expand_home(path, home);
    let path = Path::new(&expanded);
    let mut normalized = if path.is_absolute() { PathBuf::from("/") } else { PathBuf::from(home) };
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
            _ => {}
        }
    }
    Ok(normalized)
}

impl Files {
    pub(super) fn read(
        &self,
        path: &str,
        home: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, IoFailure> {
        let path = path_in_home(path, home)?;
        let entry = self.entries.get(&path).ok_or_else(|| {
            IoFailure::new(if is_home_dir(&path, home) { "not_regular" } else { "not_found" })
        })?;
        let content = entry.content.as_ref().ok_or_else(|| IoFailure::new("not_regular"))?;
        if content.len() > max_bytes.min(MAX_FILE_BYTES) {
            return Err(IoFailure::new("too_large"));
        }
        Ok(content.clone())
    }

    pub(super) fn write(
        &mut self,
        path: &str,
        home: &str,
        content: &[u8],
        options: WriteFile,
        now_ms: u64,
    ) -> Result<(), IoFailure> {
        if content.len() > MAX_FILE_BYTES {
            return Err(IoFailure::new("too_large"));
        }
        let path = path_in_home(path, home)?;
        if is_home_dir(&path, home)
            || self.entries.get(&path).is_some_and(|entry| entry.content.is_none())
        {
            return Err(IoFailure::new("not_regular"));
        }
        if let Some(parent) = path.parent() {
            for dir in parent.ancestors() {
                if is_home_dir(dir, home) {
                    break;
                }
                match self.entries.get(dir) {
                    Some(entry) if entry.content.is_some() => {
                        return Err(IoFailure::new("not_regular"));
                    }
                    None if !options.create_parents => return Err(IoFailure::new("not_found")),
                    _ => {}
                }
            }
            if options.create_parents {
                for dir in parent.ancestors().take_while(|dir| !is_home_dir(dir, home)) {
                    self.entries
                        .entry(dir.to_owned())
                        .or_insert(Entry { content: None, modified_at_ms: now_ms });
                }
            }
        }
        let file = self
            .entries
            .entry(path)
            .or_insert_with(|| Entry { content: Some(Vec::new()), modified_at_ms: now_ms });
        let bytes = file.content.as_mut().expect("directories were rejected");
        if !options.append {
            bytes.clear();
        }
        bytes.extend_from_slice(content);
        file.modified_at_ms = now_ms;
        Ok(())
    }

    pub(super) fn make_directory(
        &mut self,
        path: &str,
        home: &str,
        now_ms: u64,
    ) -> Result<(), IoFailure> {
        let directory = Entry { content: None, modified_at_ms: now_ms };
        self.entries.insert(path_in_home(path, home)?, directory);
        Ok(())
    }

    pub(super) fn stat(&self, path: &str, home: &str) -> Result<Option<FileStat>, IoFailure> {
        let path = path_in_home(path, home)?;
        if path
            .ancestors()
            .skip(1)
            .any(|parent| self.entries.get(parent).is_some_and(|entry| entry.content.is_some()))
        {
            return Err(IoFailure::new("io_error"));
        }
        Ok(match self.entries.get(&path) {
            Some(Entry { content, modified_at_ms }) => Some(FileStat {
                kind: if content.is_some() { "file" } else { "directory" },
                size_bytes: content.as_ref().map_or(0, |bytes| bytes.len() as u64),
                modified_at_ms: i64::try_from(*modified_at_ms).ok(),
            }),
            None if is_home_dir(&path, home) => {
                Some(FileStat { kind: "directory", size_bytes: 0, modified_at_ms: None })
            }
            None => None,
        })
    }

    /// What is in a directory, by name.
    pub(super) fn entries(
        &self,
        path: &str,
        home: &str,
    ) -> Result<BTreeMap<String, FileStat>, IoFailure> {
        match self.stat(path, home)? {
            None => return Err(IoFailure::new("not_found")),
            Some(stat) if stat.kind != "directory" => {
                let error = Some("Not a directory".to_string());
                return Err(IoFailure { reason: "io_error", error });
            }
            Some(_) => {}
        }
        let path = path_in_home(path, home)?;
        let known = self.entries.keys().map(PathBuf::as_path);
        // The directories that lead home are there without anybody making them.
        let known = known.chain(Path::new(home).ancestors());
        let inside =
            known.filter(|known| known.parent() == Some(&path) && *known != Path::new(MACHINES));
        let entry = |known: &Path| {
            let name = known.file_name()?.to_string_lossy().into_owned();
            Some((name, self.stat(&known.to_string_lossy(), home).ok()??))
        };
        Ok(inside.filter_map(entry).collect())
    }

    pub(super) fn remove(&mut self, path: &str, home: &str) -> Result<(), IoFailure> {
        let path = path_in_home(path, home)?;
        if self.entries.get(&path).is_some_and(|entry| entry.content.is_none()) {
            return Err(IoFailure::new("not_regular"));
        }
        self.entries.remove(&path);
        Ok(())
    }
}

fn is_home_dir(path: &Path, home: &str) -> bool {
    !home.is_empty() && Path::new(home).starts_with(path)
}

#[derive(Debug, Default)]
pub(super) struct Execs {
    pub requests: Vec<(ExecId, Exec)>,
    pub answers: VecDeque<(Duration, ExecResult)>,
    pub waiting: Vec<(ExecId, Duration, ExecResult)>,
}

impl Execs {
    pub(super) fn submit(
        &mut self,
        id: ExecId,
        exec: Exec,
        now: Duration,
    ) -> Result<(), IoFailure> {
        let matcher =
            exec.pattern.as_deref().map(crate::spawn_output::StdoutMatch::new).transpose()?;
        let answer = self.answers.pop_front();
        self.requests.push((id, exec));
        let (delay, mut result) = answer.ok_or_else(|| IoFailure::new("exec_unavailable"))?;
        if let Some(mut matcher) = matcher {
            matcher.read(&result.stdout);
            matcher.close();
            result.matched = Some(matcher.matched());
        }
        self.waiting.push((id, now.saturating_add(delay), result));
        Ok(())
    }

    pub(super) fn take(&mut self, now: Duration) -> Option<(ExecId, ExecResult)> {
        let index = self.waiting.iter().position(|(_, ready, _)| *ready <= now)?;
        let (id, _, result) = self.waiting.remove(index);
        Some((id, result))
    }
}

#[derive(Debug)]
pub enum SpawnFixtureEvent {
    Output(OutputStream, Vec<u8>),
    Exit(SpawnExit),
}

#[derive(Debug)]
struct RunningSpawn {
    plugin: PluginIdentity,
    streams: SpawnStreams,
    output: SpawnOutput,
    events: VecDeque<(Duration, SpawnFixtureEvent)>,
}

#[derive(Debug)]
pub(super) struct Processes {
    pub spawn_fixtures: VecDeque<Vec<(Duration, SpawnFixtureEvent)>>,
    pub spawn_requests: Vec<(ProcessId, Spawn)>,
    pub spawn_stops: Vec<(ProcessId, &'static str)>,
    pub max_spawns: u32,
    pub pids: BTreeMap<i32, (u64, Option<Duration>)>,
    pids_watched: BTreeMap<ProcessId, (Duration, PidExit)>,
    spawns: BTreeMap<ProcessId, RunningSpawn>,
    ready: VecDeque<ProcessEvent>,
}

impl Default for Processes {
    fn default() -> Self {
        Self {
            spawn_fixtures: VecDeque::new(),
            spawn_requests: Vec::new(),
            spawn_stops: Vec::new(),
            max_spawns: DEFAULT_MAX_SPAWNS,
            pids: BTreeMap::new(),
            pids_watched: BTreeMap::new(),
            spawns: BTreeMap::new(),
            ready: VecDeque::new(),
        }
    }
}

impl Processes {
    pub(super) fn spawn(
        &mut self,
        plugin: &PluginIdentity,
        id: ProcessId,
        request: &Spawn,
        now: Duration,
    ) -> Result<(), IoFailure> {
        self.spawn_requests.push((id, request.clone()));
        if self.spawns.values().filter(|spawn| &spawn.plugin == plugin).count()
            >= self.max_spawns as usize
        {
            return Err(IoFailure::new("spawn_limit"));
        }
        let output = SpawnOutput::new(request)?;
        let mut events =
            self.spawn_fixtures.pop_front().ok_or_else(|| IoFailure::new("spawn_unavailable"))?;
        events.sort_by_key(|(delay, _)| *delay);
        self.spawns.insert(
            id,
            RunningSpawn {
                plugin: plugin.clone(),
                streams: request.streams,
                output,
                events: events
                    .into_iter()
                    .map(|(delay, event)| (now.saturating_add(delay), event))
                    .collect(),
            },
        );
        if request.await_start {
            self.ready.push_back(ProcessEvent::SpawnStarted(id, Ok(())));
        }
        Ok(())
    }

    pub(super) fn stop_spawn(&mut self, id: ProcessId, reason: &'static str) {
        self.spawn_stops.push((id, reason));
        self.spawns.remove(&id);
        self.ready.retain(|event| event.id() != id);
    }

    pub(super) fn watch_pid(&mut self, id: ProcessId, request: PidWatch, now: Duration) -> PidInfo {
        let live = self.pids.get(&request.pid).filter(|(_, exit)| exit.is_none_or(|at| at > now));
        let observed =
            WatchingPid::observed(request, live.map(|(start_time_ns, _)| *start_time_ns));
        if let Some(exit) = observed.immediate_exit {
            self.ready.push_back(ProcessEvent::PidExited(id, exit));
        } else if let Some((_, Some(at))) = live {
            let exit = PidExit { pid: request.pid, already_gone: false, reason: None };
            self.pids_watched.insert(id, (*at, exit));
        }
        observed.info
    }

    pub(super) fn stop_watching_pid(&mut self, id: ProcessId) {
        self.pids_watched.remove(&id);
        self.ready.retain(|event| event.id() != id);
    }

    pub(super) fn next(&self, now: Duration) -> Option<Duration> {
        if !self.ready.is_empty() {
            return Some(Duration::ZERO);
        }
        self.spawns
            .values()
            .flat_map(|spawn| {
                [spawn.events.front().map(|(at, _)| *at), spawn.output.next()].into_iter().flatten()
            })
            .chain(self.pids_watched.values().map(|(at, _)| *at))
            .min()
            .map(|at| at.saturating_sub(now))
    }

    pub(super) fn take(&mut self, now: Duration) -> Option<ProcessEvent> {
        if self.ready.is_empty() {
            self.spawns.retain(|id, spawn| {
                let mut exit = None;
                while spawn.events.front().is_some_and(|(at, _)| *at <= now) {
                    let (at, event) = spawn.events.pop_front().expect("the event is due");
                    match event {
                        SpawnFixtureEvent::Output(stream, bytes)
                            if spawn.streams.includes(stream) =>
                        {
                            spawn.output.read(stream, &bytes, at);
                        }
                        SpawnFixtureEvent::Output(_, _) => {}
                        SpawnFixtureEvent::Exit(result) => {
                            spawn.output.close(OutputStream::Stdout, at);
                            spawn.output.close(OutputStream::Stderr, at);
                            exit = Some(result);
                            break;
                        }
                    }
                }
                let batches = spawn.output.take_ready(now, exit.is_some());
                if !batches.is_empty() {
                    self.ready.push_back(ProcessEvent::Lines(*id, batches));
                }
                if let Some(exit) = exit {
                    self.ready.push_back(ProcessEvent::SpawnExited(*id, exit));
                    return false;
                }
                true
            });
            self.pids_watched.retain(|id, (at, exit)| {
                if *at > now {
                    return true;
                }
                self.ready.push_back(ProcessEvent::PidExited(*id, *exit));
                false
            });
        }
        self.ready.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;
    use crate::host::{Clock, FakeClock, PluginId, PluginIdentity, SpawnBatch};
    use crate::testing::{RecordingHost, program};

    #[test]
    fn the_offline_host_uses_fake_time_and_cancels_pending_execs() {
        let clock = std::sync::Arc::new(FakeClock::new());
        let host = RecordingHost::with_clock(clock.clone());
        let plugin =
            PluginIdentity { name: PluginId::new("test").unwrap(), source: "local".into() };
        let delay = Duration::from_millis(10);
        let result =
            ExecResult { exit_code: Some(0), stdout: vec![0, 255], ..ExecResult::default() };
        let request = Exec {
            argv: vec!["fixture".into()],
            cwd: None,
            directory: None,
            env: BTreeMap::new(),
            stdin: Vec::new(),
            pattern: None,
            timeout: Duration::from_secs(1),
            max_output_bytes: 2,
            concurrency: 1,
            state_concurrency: None,
        };
        host.expect_exec(delay, result.clone());
        host.expect_exec(delay, result.clone());
        host.exec(&plugin, program(1), request.clone()).unwrap();
        host.exec(&plugin, program(2), request.clone()).unwrap();
        host.cancel_execs(&[program(1)]);
        assert_eq!(host.take_exec(), None);
        clock.advance(delay);
        assert_eq!(clock.monotonic(), delay);
        assert_eq!(host.take_exec(), Some((program(2), result)));
        assert_eq!(host.take_exec(), None);
        assert_eq!(host.exec_requests(), [(program(1), request.clone()), (program(2), request)]);
    }

    #[test]
    fn the_offline_file_fixture_keeps_bytes_and_respects_caps() {
        let mut files = Files::default();
        let home = "/home/test";
        let path = "~/dir/data";
        let stamp_ms = 42;
        let settings = WriteFile { create_parents: true, ..WriteFile::default() };
        files.write(path, home, &[0, 255], settings, stamp_ms).unwrap();
        assert_eq!(files.read("/home/test/dir/data", home, 2).unwrap(), [0, 255]);
        assert_eq!(files.read(path, home, 1).unwrap_err().reason, "too_large");
        let stat = files.stat(path, home).unwrap().unwrap();
        assert_eq!((stat.kind, stat.size_bytes, stat.modified_at_ms), ("file", 2, Some(42)));
    }

    #[test]
    fn spawn_fixture_filters_and_batches_bytes_on_the_fake_clock() {
        let clock = std::sync::Arc::new(FakeClock::new());
        let host = RecordingHost::with_clock(clock.clone());
        let plugin = PluginIdentity::named(PluginId::new("test").unwrap());
        let ms = Duration::from_millis;
        let exit = SpawnExit { exit_code: Some(3), ..SpawnExit::default() };
        host.expect_spawn(vec![
            (ms(1), SpawnFixtureEvent::Output(OutputStream::Stdout, b"skip\n".to_vec())),
            (ms(2), SpawnFixtureEvent::Output(OutputStream::Stdout, b"ok!".to_vec())),
            (ms(4), SpawnFixtureEvent::Output(OutputStream::Stdout, b"!\nok\n".to_vec())),
            (ms(5), SpawnFixtureEvent::Output(OutputStream::Stderr, b"ok\nok\n".to_vec())),
            (ms(20), SpawnFixtureEvent::Output(OutputStream::Stderr, b"ok\r".to_vec())),
            (ms(21), SpawnFixtureEvent::Exit(exit.clone())),
        ]);
        let request = Spawn {
            argv: vec!["fixture".into()],
            cwd: None,
            directory: None,
            env: BTreeMap::new(),
            await_start: false,
            streams: SpawnStreams::Both,
            pattern: Some("^ok".into()),
            coalesce: ms(10),
            max_batch_bytes: 10,
            max_line_bytes: 3,
            keeps_all: false,
        };
        host.spawn(&plugin, program(1), request.clone()).unwrap();
        host.set_max_spawns(1);
        assert_eq!(host.spawn(&plugin, program(2), request).unwrap_err().reason, "spawn_limit");

        clock.advance(ms(5));
        assert_eq!(host.take_process(), None);
        assert_eq!(host.next_process(), Some(ms(9)));
        clock.advance(ms(9));
        assert_eq!(
            host.take_process(),
            Some(ProcessEvent::Lines(
                program(1),
                vec![SpawnBatch {
                    lines: [b"ok!".to_vec(), b"ok".to_vec(), b"ok".to_vec()].into(),
                    stream: None,
                    dropped: 1,
                    truncated: true,
                }]
            ))
        );
        clock.advance(ms(7));
        assert!(matches!(host.take_process(), Some(ProcessEvent::Lines(id, batches))
            if id == program(1) && batches[0].lines == [b"ok\r".to_vec()]));
        assert_eq!(host.take_process(), Some(ProcessEvent::SpawnExited(program(1), exit)));
        assert_eq!(host.take_process(), None);
    }

    #[test]
    fn pid_fixture_distinguishes_reuse_from_exit_and_stop() {
        let clock = std::sync::Arc::new(FakeClock::new());
        let host = RecordingHost::with_clock(clock.clone());
        let delay = Duration::from_millis(10);
        host.fixture_pid(123, 42, Some(delay));
        let watch = |expected_start_time_ns| PidWatch { pid: 123, expected_start_time_ns };
        assert_eq!(host.watch_pid(program(1), watch(Some(41))).unwrap().start_time_ns, Some(42));
        assert_eq!(
            host.take_process(),
            Some(ProcessEvent::PidExited(
                program(1),
                PidExit { pid: 123, already_gone: true, reason: Some("pid_reused") }
            ))
        );
        host.watch_pid(program(2), watch(Some(42))).unwrap();
        host.watch_pid(program(3), watch(None)).unwrap();
        host.stop_watching_pid(program(3));
        assert_eq!(host.take_process(), None);
        clock.advance(delay);
        assert_eq!(
            host.take_process(),
            Some(ProcessEvent::PidExited(
                program(2),
                PidExit { pid: 123, already_gone: false, reason: None }
            ))
        );
        assert_eq!(host.watch_pid(program(4), watch(None)).unwrap().start_time_ns, None);
        assert!(matches!(host.take_process(), Some(ProcessEvent::PidExited(id, exit))
            if id == program(4) && exit.already_gone && exit.reason == Some("gone")));
        assert_eq!(host.take_process(), None);
    }
}
