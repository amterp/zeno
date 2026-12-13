//! How long a daemon takes to answer.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use muster_daemon_proto as proto;
use proto::connection;
use proto::pane_request::{Request, Seen};

/// Times `count` requests that change nothing and that a daemon of any age answers, for `within`
/// at most. A round trip still out then counts as what it had taken.
pub fn round_trips(socket: &Path, count: usize, within: Duration) -> Result<Vec<Duration>, String> {
    let deadline = Instant::now() + within;
    let (opened, opening) = mpsc::channel();
    let socket = PathBuf::from(socket);
    // A dial has a limit of its own, longer than this one can be.
    std::thread::spawn(move || {
        let kind = proto::ConnectionKind::Control;
        let _ = opened.send(crate::dial(&socket, kind, "muster link check"));
    });
    let Ok(opened) = opening.recv_timeout(within) else {
        return Err("the daemon did not answer in time".to_string());
    };
    let (mut stream, _) = opened.map_err(|error| error.to_string())?;
    let mut took = Vec::new();
    for id in 1..=count as u64 {
        let sent = Instant::now();
        let answered = answered(&mut stream, id, deadline);
        match answered {
            Ok(()) => took.push(sent.elapsed()),
            Err(why) if took.is_empty() => return Err(format!("the daemon did not answer: {why}")),
            Err(_) => {
                took.push(sent.elapsed());
                break;
            }
        }
    }
    Ok(took)
}

fn answered(stream: &mut UnixStream, id: u64, deadline: Instant) -> Result<(), String> {
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    stream.set_write_timeout(Some(left)).map_err(|error| error.to_string())?;
    stream.set_read_timeout(Some(left)).map_err(|error| error.to_string())?;
    let asked = proto::PaneRequest { request: Some(Request::Seen(Seen { panes: Vec::new() })) };
    let service = Some(proto::request::Service::Pane(asked));
    connection::send(stream, &proto::Request { id, service }).map_err(|error| error.to_string())?;
    match connection::receive::<proto::ControlMessage>(stream)? {
        Some(_) => Ok(()),
        None => Err("it closed the connection".to_string()),
    }
}
