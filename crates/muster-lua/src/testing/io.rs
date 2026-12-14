use std::collections::{BTreeMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::host::{
    Exec, ExecId, ExecResult, FileStat, IoFailure, MAX_FILE_BYTES, WriteFile, expand_home,
};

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

    pub(super) fn stat(&self, path: &str, home: &str) -> Result<Option<FileStat>, IoFailure> {
        let path = path_in_home(path, home)?;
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
        let answer = self.answers.pop_front();
        self.requests.push((id, exec));
        let (delay, result) = answer.ok_or_else(|| IoFailure::new("exec_unavailable"))?;
        self.waiting.push((id, now.saturating_add(delay), result));
        Ok(())
    }

    pub(super) fn take(&mut self, now: Duration) -> Option<(ExecId, ExecResult)> {
        let index = self.waiting.iter().position(|(_, ready, _)| *ready <= now)?;
        let (id, _, result) = self.waiting.remove(index);
        Some((id, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;
    use crate::host::{Clock, FakeClock, PluginId, PluginIdentity};
    use crate::testing::RecordingHost;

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
            env: BTreeMap::new(),
            stdin: Vec::new(),
            timeout: Duration::from_secs(1),
            max_output_bytes: 2,
            concurrency: 1,
        };
        host.expect_exec(delay, result.clone());
        host.expect_exec(delay, result.clone());
        host.exec(&plugin, 1, request.clone()).unwrap();
        host.exec(&plugin, 2, request.clone()).unwrap();
        host.cancel_exec(1);
        assert_eq!(host.take_exec(), None);
        clock.advance(delay);
        assert_eq!(clock.monotonic(), delay);
        assert_eq!(host.take_exec(), Some((2, result)));
        assert_eq!(host.take_exec(), None);
        assert_eq!(host.exec_requests(), [(1, request.clone()), (2, request)]);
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
}
