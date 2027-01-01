use std::time::Duration;

use regex::bytes::{Regex, RegexBuilder};

use crate::host::{DEFAULT_SPAWN_LINE_BYTES, IoFailure, OutputStream, Spawn, SpawnBatch};

const MAX_PATTERN_BYTES: usize = 16_384;
const REGEX_SIZE_BYTES: usize = 256 * 1024;
const MAX_UNCOALESCED_LINES: usize = 64;

/// Turns nonblocking pipe reads into a bounded set of callback batches.
#[derive(Debug)]
pub struct SpawnOutput {
    stdout: Line,
    stderr: Line,
    buffer: Buffer,
    max_line_bytes: usize,
}

#[derive(Debug, Default)]
struct Line {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Line {
    fn extend(&mut self, bytes: &[u8], max_line_bytes: usize) {
        let kept_bytes = bytes.len().min(max_line_bytes.saturating_sub(self.bytes.len()));
        self.bytes.extend_from_slice(&bytes[..kept_bytes]);
        self.truncated |= kept_bytes < bytes.len();
    }

    fn finish(&mut self, emit: impl FnOnce(&[u8], bool)) {
        emit(&self.bytes, self.truncated);
        self.bytes.clear();
        self.truncated = false;
    }

    fn read(&mut self, bytes: &[u8], max_line_bytes: usize, mut emit: impl FnMut(&[u8], bool)) {
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            if let Some(bytes) = part.strip_suffix(b"\n") {
                self.extend(bytes, max_line_bytes);
                if !self.truncated && self.bytes.last() == Some(&b'\r') {
                    self.bytes.pop();
                }
                self.finish(&mut emit);
            } else {
                self.extend(part, max_line_bytes);
            }
        }
    }

    fn close(&mut self, emit: impl FnOnce(&[u8], bool)) {
        if !self.bytes.is_empty() || self.truncated {
            self.finish(emit);
        }
    }
}

fn compile_pattern(pattern: &str) -> Result<Regex, IoFailure> {
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err(IoFailure::new("match_too_large"));
    }
    RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_BYTES)
        .dfa_size_limit(REGEX_SIZE_BYTES)
        .build()
        .map_err(|error| IoFailure { reason: "invalid_match", error: Some(error.to_string()) })
}

/// Matches exec's stdout as it is drained, even if the matching line is outside its capture limit.
#[derive(Debug)]
pub struct StdoutMatch {
    line: Line,
    pattern: Regex,
    matched: bool,
}

impl StdoutMatch {
    pub fn new(pattern: &str) -> Result<Self, IoFailure> {
        Ok(Self { line: Line::default(), pattern: compile_pattern(pattern)?, matched: false })
    }

    pub fn read(&mut self, bytes: &[u8]) {
        if !self.matched {
            self.line.read(bytes, DEFAULT_SPAWN_LINE_BYTES, |line, _| {
                self.matched |= self.pattern.is_match(line);
            });
        }
    }

    pub fn close(&mut self) {
        self.line.close(|line, _| self.matched |= self.pattern.is_match(line));
    }

    pub fn matched(&self) -> bool {
        self.matched
    }
}

#[derive(Debug, Clone)]
struct BufferedLine {
    bytes: Vec<u8>,
    stream: OutputStream,
    truncated: bool,
}

#[derive(Debug)]
struct Buffer {
    pattern: Option<Regex>,
    coalesce: Duration,
    max_batch_bytes: usize,
    keeps_all: bool,
    due: Option<Duration>,
    lines: Vec<BufferedLine>,
    size_bytes: usize,
    dropped: u64,
}

impl Buffer {
    fn push(&mut self, bytes: &[u8], truncated: bool, stream: OutputStream, now: Duration) {
        if self.pattern.as_ref().is_some_and(|pattern| !pattern.is_match(bytes)) {
            return;
        }

        let kept_bytes = bytes.len().min(self.max_batch_bytes - 1);
        let size_bytes = kept_bytes + 1;
        if !self.keeps_all && !self.has_room(size_bytes) {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }

        self.due.get_or_insert_with(|| now.saturating_add(self.coalesce));
        self.size_bytes += size_bytes;
        self.lines.push(BufferedLine {
            bytes: bytes[..kept_bytes].to_vec(),
            stream,
            truncated: truncated || kept_bytes < bytes.len(),
        });
    }

    fn has_room(&self, size_bytes: usize) -> bool {
        size_bytes <= self.max_batch_bytes.saturating_sub(self.size_bytes)
            && !(self.coalesce.is_zero() && self.lines.len() >= MAX_UNCOALESCED_LINES)
    }

    fn take(&mut self) -> Vec<SpawnBatch> {
        self.due = None;
        self.size_bytes = 0;
        let dropped = std::mem::take(&mut self.dropped);
        let lines = std::mem::take(&mut self.lines);
        if self.coalesce.is_zero() {
            let last = lines.len().saturating_sub(1);
            return lines
                .into_iter()
                .enumerate()
                .map(|(index, line)| SpawnBatch {
                    lines: vec![line.bytes],
                    stream: Some(line.stream),
                    dropped: if index == last { dropped } else { 0 },
                    truncated: line.truncated,
                })
                .collect();
        }

        if self.keeps_all {
            let of_stream = lines.chunk_by(|one, next| one.stream == next.stream);
            return of_stream.map(|lines| batch(lines.to_vec(), 0)).collect();
        }
        vec![batch(lines, dropped)]
    }
}

/// The stream is none for lines of both.
fn batch(lines: Vec<BufferedLine>, dropped: u64) -> SpawnBatch {
    let stream = lines
        .first()
        .map(|line| line.stream)
        .filter(|stream| lines.iter().all(|line| line.stream == *stream));
    SpawnBatch {
        stream,
        dropped,
        truncated: lines.iter().any(|line| line.truncated),
        lines: lines.into_iter().map(|line| line.bytes).collect(),
    }
}

impl SpawnOutput {
    pub fn new(request: &Spawn) -> Result<Self, IoFailure> {
        if request.max_batch_bytes == 0 || request.max_line_bytes == 0 {
            return Err(IoFailure::new("invalid_output_limit"));
        }
        let pattern = request.pattern.as_deref().map(compile_pattern).transpose()?;
        Ok(Self {
            stdout: Line::default(),
            stderr: Line::default(),
            max_line_bytes: request.max_line_bytes,
            buffer: Buffer {
                pattern,
                coalesce: request.coalesce,
                max_batch_bytes: request.max_batch_bytes,
                keeps_all: request.keeps_all,
                due: None,
                lines: Vec::new(),
                size_bytes: 0,
                dropped: 0,
            },
        })
    }

    pub fn read(&mut self, stream: OutputStream, bytes: &[u8], now: Duration) {
        let line = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        line.read(bytes, self.max_line_bytes, |bytes, truncated| {
            self.buffer.push(bytes, truncated, stream, now);
        });
    }

    pub fn close(&mut self, stream: OutputStream, now: Duration) {
        let line = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        line.close(|bytes, truncated| self.buffer.push(bytes, truncated, stream, now));
    }

    /// Whether no more may be read until what there is was taken.
    pub fn is_full(&self) -> bool {
        self.buffer.keeps_all && !self.buffer.has_room(1)
    }

    pub fn next(&self) -> Option<Duration> {
        self.buffer.due
    }

    pub fn take_ready(&mut self, now: Duration, flush: bool) -> Vec<SpawnBatch> {
        match self.next() {
            Some(due) if flush || due <= now => self.buffer.take(),
            _ => Vec::new(),
        }
    }
}
