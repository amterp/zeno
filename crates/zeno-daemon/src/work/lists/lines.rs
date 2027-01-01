//! The lines of a file, read as they are needed.
//!
//! Only where every 64th line begins is kept, so a log of a gigabyte costs a few megabytes. A line
//! is found from the last such place before it.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use sha2::{Digest, Sha256};
use zeno_daemon_proto::work_list::Item;
use zeno_lua::host::IoFailure;
use zeno_rows::{Search, line_text};

use super::filter::{Filter, look};
use super::has_settled;

/// How many lines apart the kept places are.
const LINES_APART: usize = 64;
/// How much of a file is read before the list looks at what else is asked of it.
const STEP_BYTES: usize = 4 << 20;
/// How much of a file's start, and of the end of what was read, tells whether it is still the same.
const SAMPLE_BYTES: u64 = 4096;
/// How far two reads of one long line overlap, so that text across the cut is found.
const OVERLAP_BYTES: usize = 4096;

#[derive(Debug)]
pub(super) struct Lines {
    path: PathBuf,
    file: Option<File>,
    seen: Seen,
    /// The time in `seen` tells whether the file changed since.
    has_settled: bool,
    places: Vec<u64>,
    /// How many lines have ended.
    ended: usize,
    /// Where the line after those begins.
    last_from_bytes: u64,
    read_bytes: u64,
    /// How large the file was when it was last looked at.
    size_bytes: u64,
    /// Of what was read. None before the first of it.
    sample: Option<Sample>,
}

/// The file as it was when it was last looked at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    device: u64,
    inode: u64,
    modified_ns: (i64, i64),
}

type Sample = [u8; 32];

/// How far a filter has looked through the lines that have ended.
#[derive(Debug, Default)]
pub(super) struct Looked {
    lines: usize,
    through_bytes: u64,
    /// The line it is in the middle of holds the filter.
    holds: bool,
}

/// What looking at a file again found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Now {
    Same,
    /// The lines there were are the same, and there may be more.
    Longer,
    /// Its lines are read again. `other` when they are not the ones they were.
    Again {
        other: bool,
    },
}

impl Lines {
    pub(super) fn new(path: PathBuf) -> Lines {
        Lines {
            path,
            file: None,
            seen: Seen::default(),
            has_settled: false,
            places: vec![0],
            ended: 0,
            last_from_bytes: 0,
            read_bytes: 0,
            size_bytes: 0,
            sample: None,
        }
    }

    /// Looks at the file, and opens it when it is not the one that was open.
    pub(super) fn look(&mut self) -> Result<Now, IoFailure> {
        let metadata = fs::metadata(&self.path).map_err(IoFailure::from)?;
        if !metadata.is_file() {
            return Err(IoFailure::new("not_regular"));
        }
        let (was, seen) = (self.seen, Seen::of(&metadata));
        let is_same_file = (was.device, was.inode) == (seen.device, seen.inode);
        if is_same_file && let Some(file) = &self.file {
            let looks_same = seen == was && metadata.len() == self.size_bytes;
            if looks_same && self.has_settled {
                return Ok(Now::Same);
            }
            let is_kept = metadata.len() >= self.read_bytes
                && sample(file, self.read_bytes).is_ok_and(|now| Some(now) == self.sample);
            if is_kept && (looks_same || metadata.len() > self.read_bytes) {
                self.seen = seen;
                self.has_settled = has_settled(&metadata);
                self.size_bytes = metadata.len();
                return Ok(if looks_same { Now::Same } else { Now::Longer });
            }
            self.begin(&metadata)?;
            return Ok(Now::Again { other: !is_kept });
        }
        let other = self.file.is_some();
        self.begin(&metadata)?;
        Ok(Now::Again { other })
    }

    fn begin(&mut self, metadata: &Metadata) -> Result<(), IoFailure> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.path)
            .map_err(IoFailure::from)?;
        *self = Lines {
            file: Some(file),
            seen: Seen::of(metadata),
            has_settled: has_settled(metadata),
            size_bytes: metadata.len(),
            ..Lines::new(std::mem::take(&mut self.path))
        };
        Ok(())
    }

    /// Reads on, and says whether that was all.
    pub(super) fn load(&mut self) -> Result<bool, IoFailure> {
        let Some(file) = &self.file else { return Ok(true) };
        let left = usize::try_from(self.size_bytes - self.read_bytes).unwrap_or(usize::MAX);
        let mut bytes = vec![0; left.min(STEP_BYTES)];
        let read = read_at(file, &mut bytes, self.read_bytes).map_err(IoFailure::from)?;
        for (at, _) in bytes[..read].iter().enumerate().filter(|(_, byte)| **byte == b'\n') {
            self.ended += 1;
            self.last_from_bytes = self.read_bytes + at as u64 + 1;
            if self.ended.is_multiple_of(LINES_APART) {
                self.places.push(self.last_from_bytes);
            }
        }
        self.read_bytes += read as u64;
        // One that got shorter while it was read ends here, and the next look finds out.
        let is_all = read < bytes.len() || self.read_bytes == self.size_bytes;
        // At each step, since the list may be told to look again before it has read all.
        self.sample = Some(sample(file, self.read_bytes).map_err(IoFailure::from)?);
        Ok(is_all)
    }

    pub(super) fn total(&self) -> usize {
        self.ended + usize::from(self.last_from_bytes < self.read_bytes)
    }

    /// Looks for the filter in more of the lines, and says whether that was all of them.
    pub(super) fn filter(&self, filter: &mut Filter) -> Result<bool, IoFailure> {
        let Some(file) = &self.file else { return Ok(true) };
        let Filter { matches, text, looked } = filter;
        // The line that had not ended may have grown.
        matches.truncate(looked.lines);
        let left = self.last_from_bytes - looked.through_bytes;
        if left == 0 {
            if self.total() > self.ended {
                let holds = self.last_holds(file, text).map_err(IoFailure::from)?;
                matches.push(holds);
            }
            return Ok(true);
        }
        let mut bytes = vec![0; usize::try_from(left).unwrap_or(usize::MAX).min(STEP_BYTES)];
        let read = read_at(file, &mut bytes, looked.through_bytes).map_err(IoFailure::from)?;
        let bytes = &bytes[..read];
        if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
            looked.lines = self.ended.min(look(text, &bytes[..=end], looked.holds, matches));
            looked.holds = false;
            looked.through_bytes += end as u64 + 1;
        } else if read <= OVERLAP_BYTES {
            // It got shorter since it was read, and the next look finds out.
            matches.skip_to(self.ended);
            looked.lines = self.ended;
            looked.through_bytes = self.last_from_bytes;
        } else {
            looked.holds = looked.holds || text.is_in(bytes);
            looked.through_bytes += (read - OVERLAP_BYTES) as u64;
        }
        Ok(false)
    }

    /// Whether the line that has not ended holds the filter.
    fn last_holds(&self, file: &File, text: &Search) -> io::Result<bool> {
        let mut at = self.last_from_bytes;
        let mut bytes = vec![0; STEP_BYTES];
        loop {
            let left = usize::try_from(self.read_bytes - at).unwrap_or(usize::MAX);
            let most = left.min(STEP_BYTES);
            let read = read_at(file, &mut bytes[..most], at)?;
            if text.is_in(&bytes[..read]) {
                return Ok(true);
            }
            if read < most || read == left || read <= OVERLAP_BYTES {
                return Ok(false);
            }
            at += (read - OVERLAP_BYTES) as u64;
        }
    }

    /// The lines at these positions, which go up. Each keeps at most `most_bytes`.
    pub(super) fn items(
        &self,
        positions: &[usize],
        most_bytes: usize,
    ) -> Result<Vec<Item>, IoFailure> {
        let Some(file) = &self.file else { return Ok(Vec::new()) };
        let mut items = Vec::with_capacity(positions.len());
        let mut reader = None;
        for &position in positions {
            let place = position / LINES_APART;
            let (mut next, mut from) = match reader.take() {
                Some((next, from)) if next / LINES_APART == place || next == position => {
                    (next, from)
                }
                _ => {
                    let from = self.places.get(place).copied().unwrap_or(0);
                    let from = At { file, from, through: self.read_bytes };
                    (place * LINES_APART, BufReader::with_capacity(16 << 10, from))
                }
            };
            while next < position {
                line(&mut from, 0).map_err(IoFailure::from)?;
                next += 1;
            }
            let (text, cut) = line(&mut from, most_bytes).map_err(IoFailure::from)?;
            let number = i64::try_from(position + 1).unwrap_or(i64::MAX);
            items.push(Item { text: line_text(&text, cut), number, cut, ..Item::default() });
            reader = Some((next + 1, from));
        }
        Ok(items)
    }

    /// What tells a later list whether its lines are the ones that this one had.
    pub(super) fn mark(&self) -> Vec<u8> {
        let Some(sample) = self.sample else { return Vec::new() };
        let mut mark = Vec::with_capacity(56);
        for part in [self.seen.device, self.seen.inode, self.read_bytes] {
            mark.extend(part.to_be_bytes());
        }
        mark.extend(sample);
        mark
    }

    pub(super) fn has_lines_of(&self, mark: &[u8]) -> bool {
        let (parts, was) = mark.as_chunks::<8>().0.split_at_checked(3).unwrap_or_default();
        let [device, inode, read_bytes] = parts else { return false };
        let read_bytes = u64::from_be_bytes(*read_bytes);
        [self.seen.device, self.seen.inode].map(u64::to_be_bytes) == [*device, *inode]
            && self.size_bytes >= read_bytes
            && self.file.as_ref().is_some_and(|file| {
                sample(file, read_bytes).is_ok_and(|now| now == *was.as_flattened())
            })
    }

    pub(super) fn index_bytes(&self) -> usize {
        self.places.len() * size_of::<u64>()
    }
}

impl Seen {
    fn of(metadata: &Metadata) -> Seen {
        Seen {
            device: metadata.dev(),
            inode: metadata.ino(),
            modified_ns: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

/// Reads a file from a place of its own, whatever else reads it.
struct At<'a> {
    file: &'a File,
    from: u64,
    /// Where it stops, though the file may go on.
    through: u64,
}

impl Read for At<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.through.saturating_sub(self.from)).unwrap_or(usize::MAX);
        let most = bytes.len().min(left);
        let read = self.file.read_at(&mut bytes[..most], self.from)?;
        self.from += read as u64;
        Ok(read)
    }
}

/// Fills `bytes` as far as the file goes.
fn read_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<usize> {
    let mut left = At { file, from: at, through: u64::MAX };
    let mut read = 0;
    while read < bytes.len() {
        match left.read(&mut bytes[read..]) {
            Ok(0) => break,
            Ok(more) => read += more,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(read)
}

fn sample(file: &File, read_bytes: u64) -> io::Result<Sample> {
    let mut digest = Sha256::new();
    for from in [0, read_bytes.saturating_sub(SAMPLE_BYTES)] {
        let most = usize::try_from((read_bytes - from).min(SAMPLE_BYTES)).unwrap_or(0);
        let mut bytes = vec![0; most];
        let read = read_at(file, &mut bytes, from)?;
        digest.update(&bytes[..read]);
    }
    Ok(digest.finalize().into())
}

/// Reads one line and gives at most `most_bytes` of it, and whether there was more.
fn line(from: &mut impl BufRead, most_bytes: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut line = Vec::new();
    let mut cut = false;
    loop {
        let bytes = match from.fill_buf() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let end = bytes.iter().position(|byte| *byte == b'\n');
        let part = &bytes[..end.unwrap_or(bytes.len())];
        let kept = part.len().min(most_bytes - line.len());
        line.extend_from_slice(&part[..kept]);
        cut |= kept < part.len();
        let is_last = end.is_some() || bytes.is_empty();
        let used = part.len() + usize::from(end.is_some());
        from.consume(used);
        if is_last {
            return Ok((line, cut));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;
    use std::time::SystemTime;

    use super::*;
    use crate::work::lists::Scratch;

    const MOST_BYTES: usize = 100;
    const NONE: [usize; 0] = [];

    fn read_on(lines: &mut Lines) {
        while !lines.load().unwrap() {}
    }

    fn opened(path: &Path) -> Lines {
        let mut lines = Lines::new(path.to_path_buf());
        assert_eq!(lines.look().unwrap(), Now::Again { other: false });
        read_on(&mut lines);
        lines
    }

    fn shown_at(lines: &Lines, positions: &[usize]) -> Vec<(String, bool)> {
        let items = lines.items(positions, MOST_BYTES).unwrap();
        let numbers: Vec<_> = items.iter().map(|item| item.number).collect();
        let expected: Vec<_> = positions.iter().map(|at| i64::try_from(at + 1).unwrap()).collect();
        assert_eq!(numbers, expected);
        items.into_iter().map(|item| (item.text, item.cut)).collect()
    }

    fn all(lines: &Lines) -> Vec<(String, bool)> {
        shown_at(lines, &(0..lines.total()).collect::<Vec<_>>())
    }

    fn look_for(lines: &Lines, filter: &mut Filter) -> Vec<usize> {
        while !lines.filter(filter).unwrap() {}
        assert_eq!(filter.matches.known(), lines.total());
        filter.matches.from(0).collect()
    }

    fn holding(lines: &Lines, text: &str) -> Vec<usize> {
        look_for(lines, &mut Filter::new(text).unwrap())
    }

    /// The same, from the whole text at once.
    fn plain(content: &str) -> Vec<(String, bool)> {
        let mut lines: Vec<_> = content.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let cut = |line: &str| {
            let whole = line.strip_suffix('\r').unwrap_or(line);
            let most = whole.floor_char_boundary(MOST_BYTES);
            (whole[..most].to_string(), most < whole.len())
        };
        lines.into_iter().map(cut).collect()
    }

    #[test]
    fn lines_are_those_of_the_whole_text() {
        let scratch = Scratch::new("lines");
        let path = scratch.0.join("log");
        let numbered = |count| (1..=count).fold(String::new(), |log, at| log + &format!("{at}\n"));
        let many = numbered(200);
        let long = format!("{}é and more\n{}\nshort", "x".repeat(99), "y".repeat(100));
        let same: Vec<String> = ["", "\n", "one", "one\n", "one\ntwo", "a\r\nb\r\n", "\n\n\n"]
            .map(String::from)
            .into_iter()
            .chain([numbered(64), numbered(65), many.clone(), many.trim_end().into(), long])
            .collect();
        for content in same {
            fs::write(&path, &content).unwrap();
            let (lines, plain) = (opened(&path), plain(&content));
            assert_eq!(all(&lines), plain);
            let few: Vec<_> =
                [0, 3, 63, 64, 130, 199].into_iter().filter(|at| *at < plain.len()).collect();
            let expected: Vec<_> = few.iter().map(|at| plain[*at].clone()).collect();
            assert_eq!(shown_at(&lines, &few), expected);
            let ones = plain.iter().enumerate().filter(|(_, (line, _))| line.contains('1'));
            assert_eq!(holding(&lines, "1"), ones.map(|(at, _)| at).collect::<Vec<_>>());
        }
    }

    #[test]
    fn what_is_no_text_is_shown_as_far_as_it_is() {
        let scratch = Scratch::new("no-text");
        let path = scratch.0.join("log");
        fs::write(&path, b"a\xffb\nend\xc3\nTHE \xc3\x89ND").unwrap();
        let lines = opened(&path);
        let shown: Vec<_> = all(&lines).into_iter().map(|(text, _)| text).collect();
        assert_eq!(shown, ["a\u{fffd}b", "end\u{fffd}", "THE ÉND"]);
        assert_eq!(holding(&lines, "énd"), [2], "in whatever case");
        assert_eq!(holding(&lines, "end\nTHE"), NONE, "no line holds a line break");
    }

    #[test]
    fn a_line_longer_than_one_step_is_searched_whole() {
        let scratch = Scratch::new("long-line");
        let path = scratch.0.join("log");
        let mut long = "x".repeat(9 << 20);
        long.replace_range(STEP_BYTES - 3..STEP_BYTES + 3, "needle");
        for (end, last) in [("\n", "needle\n"), ("", "")] {
            let content = format!("{long}{end}{last}");
            fs::write(&path, &content).unwrap();
            let lines = opened(&path);
            assert_eq!(lines.total(), 1 + last.lines().count());
            assert_eq!(holding(&lines, "Needle"), (0..lines.total()).collect::<Vec<_>>());
            assert_eq!(holding(&lines, "needles"), NONE);
        }
    }

    #[test]
    fn a_log_that_grows_keeps_its_lines() {
        let scratch = Scratch::new("grows");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo").unwrap();
        let mut lines = opened(&path);
        let mut filter = Filter::new("wo!").unwrap();
        assert_eq!(look_for(&lines, &mut filter), NONE);
        assert_eq!(lines.look().unwrap(), Now::Same);

        let mut log = OpenOptions::new().append(true).open(&path).unwrap();
        for (added, holds, total) in [("!", vec![1], 2), ("\nthree\nwo!", vec![1, 3], 4)] {
            log.write_all(added.as_bytes()).unwrap();
            assert_eq!(lines.look().unwrap(), Now::Longer);
            read_on(&mut lines);
            assert_eq!(lines.total(), total);
            assert_eq!(look_for(&lines, &mut filter), holds);
        }
        let shown: Vec<_> = all(&lines).into_iter().map(|(text, _)| text).collect();
        assert_eq!(shown, ["one", "two!", "three", "wo!"]);
    }

    #[test]
    fn a_look_at_a_file_that_is_still_being_read_goes_on_with_it() {
        let scratch = Scratch::new("still-read");
        let path = scratch.0.join("log");
        fs::write(&path, "x\n".repeat(STEP_BYTES)).unwrap();
        let mut lines = Lines::new(path.clone());
        assert_eq!(lines.look().unwrap(), Now::Again { other: false });
        assert!(!lines.load().unwrap());
        assert_eq!(lines.look().unwrap(), Now::Same);
        assert!(opened(&path).has_lines_of(&lines.mark()), "what was read of it is still there");

        let mut log = OpenOptions::new().append(true).open(&path).unwrap();
        log.write_all(b"last\n").unwrap();
        assert_eq!(lines.look().unwrap(), Now::Longer);
        assert!(!lines.load().unwrap(), "it had the second half and a line left");
        read_on(&mut lines);
        assert_eq!(lines.total(), STEP_BYTES + 1);
    }

    #[test]
    fn a_line_that_grew_is_shown_as_it_was_when_the_file_was_read() {
        let scratch = Scratch::new("grew");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo").unwrap();
        let lines = opened(&path);
        let mut log = OpenOptions::new().append(true).open(&path).unwrap();
        log.write_all(b" and more\n").unwrap();
        assert_eq!(all(&lines), plain("one\ntwo"));
    }

    /// Two writes can have one time where a file system counts no finer than a few milliseconds.
    #[test]
    fn lines_written_over_at_the_time_of_the_last_look_are_read_again() {
        let scratch = Scratch::new("same-time");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo\n").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut lines = opened(&path);
        assert_eq!(lines.look().unwrap(), Now::Same);
        fs::write(&path, "two\none\n").unwrap();
        File::open(&path).unwrap().set_modified(modified).unwrap();
        assert_eq!(lines.look().unwrap(), Now::Again { other: true });
        read_on(&mut lines);
        assert_eq!(all(&lines), plain("two\none\n"));
    }

    #[test]
    fn lines_that_are_others_now_are_told_from_those_that_are_not() {
        let scratch = Scratch::new("others");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo\n").unwrap();
        let mut lines = opened(&path);
        let mark = lines.mark();
        fs::write(&path, "one\ntwo\n").unwrap();
        File::open(&path).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(lines.look().unwrap(), Now::Again { other: false }, "written again");
        read_on(&mut lines);
        assert!(lines.has_lines_of(&mark));
        fs::write(&path, "one\ntwo\nthree\n").unwrap();
        assert!(opened(&path).has_lines_of(&mark), "it only grew");

        read_on(&mut lines);
        fs::write(&path, "one\n").unwrap();
        assert_eq!(lines.look().unwrap(), Now::Again { other: true }, "cut short");
        read_on(&mut lines);
        assert!(!lines.has_lines_of(&mark));
        assert_eq!(all(&lines), plain("one\n"));

        fs::write(scratch.0.join("next"), "one\ntwo\n").unwrap();
        fs::rename(scratch.0.join("next"), &path).unwrap();
        assert_eq!(lines.look().unwrap(), Now::Again { other: true }, "another file");
        read_on(&mut lines);
        assert!(!lines.has_lines_of(&mark));
        assert!(!lines.has_lines_of(&[]) && !lines.has_lines_of(&mark[..30]));

        fs::remove_file(&path).unwrap();
        assert_eq!(lines.look().unwrap_err().reason, "not_found");
        fs::create_dir(&path).unwrap();
        assert_eq!(lines.look().unwrap_err().reason, "not_regular");
    }
}
