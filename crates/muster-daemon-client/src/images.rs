use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use muster_core::input::ImageCancellation;
use muster_core::input::image::check_png;
use muster_core::mirror::backend::PaneId;
use muster_daemon_proto::connection;
use muster_daemon_proto::{
    self as proto, answer, control_message, pane_request, request, session_request,
};

use crate::convert;

const WRITE_PATIENCE: Duration = Duration::from_secs(10);
const ANSWER_PATIENCE: Duration = Duration::from_mins(2);

/// The ids of the requests an upload's connection makes.
const SNAPSHOT: u64 = 1;
const STORE: u64 = 2;

/// Why an image was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStored {
    Failed(String),
    /// The daemon restarted after the person pasted the image, so the program it was for is gone.
    Restarted,
}

impl From<String> for NotStored {
    fn from(why: String) -> NotStored {
        NotStored::Failed(why)
    }
}

/// Stores `png` on `pane`'s machine, and returns its path there. `instance` is the daemon run the
/// person pasted it into.
pub fn store(
    socket: &Path,
    instance: u64,
    pane: &PaneId,
    png: Vec<u8>,
    cancellation: &ImageCancellation,
) -> Result<String, NotStored> {
    check_png(&png)?;
    if cancellation.is_canceled() {
        return Err(NotStored::Failed("the image paste was canceled".into()));
    }
    let (mut stream, welcome) =
        crate::dial(socket, proto::ConnectionKind::Control, "muster image paste")
            .map_err(|error| error.to_string())?;
    if let Some(why) = proto::version::too_old(
        "the pane's daemon",
        welcome.protocol.as_ref(),
        proto::version::IMAGE_PASTE,
        "store pasted images",
        "pasted",
    ) {
        return Err(NotStored::Failed(why));
    }
    let stop = stream.try_clone().map_err(|error| error.to_string())?;
    cancellation.on_cancel(move || {
        let _ = stop.shutdown(Shutdown::Both);
    });
    stream.set_write_timeout(Some(WRITE_PATIENCE)).map_err(|error| error.to_string())?;
    // SSH may still hold megabytes after the local socket takes the final write.
    stream.set_read_timeout(Some(ANSWER_PATIENCE)).map_err(|error| error.to_string())?;
    if welcome.instance != instance && restarted(&mut stream)? {
        return Err(NotStored::Restarted);
    }
    let store = request::Service::Pane(proto::PaneRequest {
        request: Some(pane_request::Request::StoreImage(pane_request::StoreImage {
            pane: pane.to_string(),
            png,
        })),
    });
    match ask(&mut stream, STORE, store)? {
        Some(answer::Detail::ImageStored(image)) if !image.path.is_empty() => Ok(image.path),
        _ => Err(NotStored::Failed(
            "the daemon confirmed an image upload without its file path".into(),
        )),
    }
}

/// Whether the daemon's run began with a restart rather than a handoff, which keeps every pane's
/// program.
fn restarted(stream: &mut UnixStream) -> Result<bool, String> {
    let snapshot = request::Service::Session(proto::SessionRequest {
        request: Some(session_request::Request::Snapshot(session_request::Snapshot {})),
    });
    match ask(stream, SNAPSHOT, snapshot)? {
        Some(answer::Detail::Snapshot(snapshot)) => Ok(convert::restarted(&snapshot)),
        _ => Err("the daemon changed during the image paste and did not say how".into()),
    }
}

/// Sends a request and waits for its answer, or says why the image was not stored.
fn ask(
    stream: &mut UnixStream,
    id: u64,
    service: request::Service,
) -> Result<Option<answer::Detail>, String> {
    connection::send(stream, &proto::Request { id, service: Some(service) })
        .map_err(|error| format!("the image upload stopped making progress: {error}"))?;
    loop {
        let message = connection::receive::<proto::ControlMessage>(stream)
            .map_err(|error| format!("the image upload was not answered: {error}"))?
            .ok_or("the daemon disconnected before confirming the image upload")?;
        if let Some(control_message::Message::Answer(answer)) = message.message {
            if answer.id != id {
                return Err("the daemon answered a different request".into());
            }
            if answer.outcome() != proto::Outcome::Done {
                return Err(answer.reason);
            }
            return Ok(answer.detail);
        }
    }
}
