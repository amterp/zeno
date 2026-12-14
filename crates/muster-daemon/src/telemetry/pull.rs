//! Handing out this daemon's usage records (`PullTelemetry`), to an app that keeps a copy of each
//! file. Nothing here writes or deletes: several apps copy one daemon's files, each at its own
//! pace.

use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

use muster_core::telemetry::{Held, MAXIMUM_LINE_BYTES, header_of, held, open_to_read};
use muster_daemon_proto as proto;
use proto::answer::Detail;

use crate::session::{Reply, Shared};

const LEAST_BYTES: usize = MAXIMUM_LINE_BYTES;
const MOST_BYTES: usize = 256 * 1024;

/// How long an answer waits for what was just recorded to reach the disk. Without it, it would
/// still be right, and the next one would hold the rest.
const LATEST_WITHIN: Duration = Duration::from_millis(500);

pub(crate) fn serve(shared: &Shared, asked: &proto::PullTelemetry) -> Reply {
    shared.telemetry.flush(LATEST_WITHIN);
    match pulled(shared.telemetry.directory(), asked) {
        Ok(pull) => Reply {
            detail: Some(Box::new(Detail::TelemetryPull(proto::TelemetryPull {
                daemon: shared.api.source().daemon,
                ..pull
            }))),
            ..Reply::done()
        },
        // The kind alone: an error's text can name a path, and the app logs a refusal.
        Err(error) => Reply::refused(format!(
            "this daemon's usage records could not be listed: {}",
            error.kind()
        )),
    }
}

fn pulled(directory: &Path, asked: &proto::PullTelemetry) -> io::Result<proto::TelemetryPull> {
    let most = usize::try_from(asked.max_bytes).unwrap_or(MOST_BYTES);
    let mut room = most.clamp(LEAST_BYTES, MOST_BYTES);
    let mut pull = proto::TelemetryPull::default();
    for file in held(directory)? {
        let name = file.name();
        if let Some(cursor) = asked.cursors.iter().find(|cursor| cursor.name == name) {
            match chunk(&file, cursor, room) {
                Ok(Some(chunk)) => {
                    room -= chunk.bytes.len();
                    pull.chunks.push(chunk);
                }
                // Deleted since it was listed.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                // It costs the others nothing, and naming it with no chunk says so.
                Ok(None) | Err(_) => {}
            }
        }
        pull.available_files.push(name);
    }
    Ok(pull)
}

/// What follows `cursor` in `file`, as whole lines in at most `room` bytes. None for a file with
/// no header, since nothing could tell it from the one begun after it.
fn chunk(
    file: &Held,
    cursor: &proto::TelemetryFileCursor,
    room: usize,
) -> io::Result<Option<proto::TelemetryFileChunk>> {
    let opened = open_to_read(&file.path)?;
    let Some(header) = header_of(&opened)? else { return Ok(None) };
    let size = opened.metadata()?.len();
    let reset = cursor.offset > 0 && (cursor.file_id != header.file_id || size < cursor.offset);
    let from = if reset { 0 } else { cursor.offset };

    let mut bytes = vec![0; room];
    let mut read = 0;
    while read < room {
        match opened.read_at(&mut bytes[read..], from + read as u64)? {
            0 => break,
            more => read += more,
        }
    }
    bytes.truncate(read);
    // A line cut short waits for its end, unless it is longer than any line Muster writes. Held
    // back, that one would keep everything after it from ever being copied.
    match bytes.iter().rposition(|byte| *byte == b'\n') {
        Some(last) => bytes.truncate(last + 1),
        None if read < MAXIMUM_LINE_BYTES => bytes.clear(),
        None => {}
    }
    let next_offset = from + bytes.len() as u64;
    Ok(Some(proto::TelemetryFileChunk {
        name: cursor.name.clone(),
        file_id: header.file_id,
        next_offset,
        reset,
        has_more: size > next_offset,
        bytes,
    }))
}
