use std::time::Duration;

use regex::bytes::{Regex, RegexBuilder};

use crate::host::{IoFailure, OutputStream, Spawn, SpawnBatch};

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

    fn finish(&mut self, buffer: &mut Buffer, stream: OutputStream, now: Duration) {
        let bytes = if self.truncated {
            self.bytes.as_slice()
        } else {
            self.bytes.strip_suffix(b"\r").unwrap_or(&self.bytes)
        };
        buffer.push(bytes, self.truncated, stream, now);
        self.bytes.clear();
        self.truncated = false;
    }
}

#[derive(Debug)]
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
        if size_bytes > self.max_batch_bytes - self.size_bytes
            || (self.coalesce.is_zero() && self.lines.len() == MAX_UNCOALESCED_LINES)
        {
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

        let stream = lines
            .first()
            .map(|line| line.stream)
            .filter(|stream| lines.iter().all(|line| line.stream == *stream));
        let truncated = lines.iter().any(|line| line.truncated);
        vec![SpawnBatch {
            lines: lines.into_iter().map(|line| line.bytes).collect(),
            stream,
            dropped,
            truncated,
        }]
    }
}

impl SpawnOutput {
    pub fn new(request: &Spawn) -> Result<Self, IoFailure> {
        if request.max_batch_bytes == 0 || request.max_line_bytes == 0 {
            return Err(IoFailure::new("invalid_output_limit"));
        }
        let pattern = request
            .pattern
            .as_deref()
            .map(|pattern| {
                if pattern.len() > MAX_PATTERN_BYTES {
                    return Err(IoFailure::new("match_too_large"));
                }
                RegexBuilder::new(pattern)
                    .size_limit(REGEX_SIZE_BYTES)
                    .dfa_size_limit(REGEX_SIZE_BYTES)
                    .build()
                    .map_err(|error| IoFailure {
                        reason: "invalid_match",
                        error: Some(error.to_string()),
                    })
            })
            .transpose()?;
        Ok(Self {
            stdout: Line::default(),
            stderr: Line::default(),
            max_line_bytes: request.max_line_bytes,
            buffer: Buffer {
                pattern,
                coalesce: request.coalesce,
                max_batch_bytes: request.max_batch_bytes,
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
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            if let Some(bytes) = part.strip_suffix(b"\n") {
                line.extend(bytes, self.max_line_bytes);
                line.finish(&mut self.buffer, stream, now);
            } else {
                line.extend(part, self.max_line_bytes);
            }
        }
    }

    pub fn close(&mut self, stream: OutputStream, now: Duration) {
        let line = match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        };
        if !line.bytes.is_empty() || line.truncated {
            line.finish(&mut self.buffer, stream, now);
        }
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
