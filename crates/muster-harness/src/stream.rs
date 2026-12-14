//! A stream connection as a test drives one: attach to a pane, then see every message in the
//! order the daemon sent it. Credit is the test's to give, or to withhold.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use muster_daemon_proto::connection;
use muster_daemon_proto::{self as proto, ConnectionKind, stream_message, stream_request};

use crate::readable::readable_before;
use crate::until::PATIENCE;

/// A welcomed stream connection.
#[derive(Debug)]
pub struct Stream {
    stream: UnixStream,
}

impl Stream {
    /// Connects and says hello, panicking if the daemon will not talk.
    pub fn connect(socket: &Path) -> Stream {
        let (stream, _) = connection::connect(socket, ConnectionKind::Stream, "harness")
            .unwrap_or_else(|error| {
                panic!("could not open a stream connection to {}: {error}", socket.display())
            });
        Stream { stream }
    }

    /// Asks for a pane's stream, at `grid` if one is given.
    pub fn attach(&mut self, pane: &str, grid: Option<proto::Grid>, takeover: bool) {
        self.attach_with_window(pane, grid, takeover, None);
    }

    /// Asks for a pane's stream with a window of `window` bytes, or the daemon's own.
    pub fn attach_with_window(
        &mut self,
        pane: &str,
        grid: Option<proto::Grid>,
        takeover: bool,
        window: Option<u64>,
    ) {
        self.send(stream_request::Request::Attach(stream_request::Attach {
            pane: pane.to_string(),
            grid,
            takeover,
            window,
        }));
    }

    /// Acknowledges output written to the surface.
    pub fn credit(&mut self, bytes: u64) {
        self.send(stream_request::Request::Credit(stream_request::Credit { bytes }));
    }

    pub fn resize(&mut self, grid: proto::Grid) {
        self.send(stream_request::Request::Resize(stream_request::Resize { grid: Some(grid) }));
    }

    /// The next message, `Some(None)` once the daemon hangs up, or `None` if nothing arrived
    /// within `within`.
    #[allow(clippy::option_option)] // three answers: a message, a hang-up, or nothing yet
    pub fn next_within(&mut self, within: Duration) -> Option<Option<stream_message::Message>> {
        if !readable_before(&self.stream, Instant::now() + within) {
            return None;
        }
        // Something has arrived, and the daemon writes a frame whole, so the rest of it follows.
        // macOS refuses the option once the daemon has hung up; what it sent is still there to
        // read, and then the end.
        let _ = self.stream.set_read_timeout(Some(PATIENCE));
        match connection::receive::<proto::StreamMessage>(&mut self.stream) {
            Ok(Some(message)) => Some(message.message),
            Ok(None) | Err(_) => Some(None),
        }
    }

    /// A write the daemon no longer reads is what a hung-up stream looks like from here, as it
    /// does to a real bridge, so it is not a failure; the next read reports the end.
    fn send(&mut self, request: stream_request::Request) {
        let _ =
            connection::send(&mut self.stream, &proto::StreamRequest { request: Some(request) });
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::sync::mpsc;

    use super::*;
    use crate::until::until;

    fn unread_bytes(stream: &UnixStream) -> i32 {
        let mut bytes = 0;
        // SAFETY: FIONREAD writes one int, which outlives the call.
        let asked = unsafe { libc::ioctl(stream.as_raw_fd(), libc::FIONREAD as _, &raw mut bytes) };
        assert_eq!(asked, 0);
        bytes
    }

    #[test]
    fn a_message_that_arrives_in_two_parts_is_read_whole() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let mut sent = Vec::new();
        let output = stream_message::Message::Output(vec![b'x'; 100]);
        let message = proto::StreamMessage { message: Some(output.clone()) };
        connection::send(&mut sent, &message).unwrap();
        let (begun, rest) = sent.split_at(sent.len() / 2);
        theirs.write_all(begun).unwrap();

        let ours_too = ours.try_clone().unwrap();
        let (said, heard) = mpsc::channel();
        let reading = std::thread::spawn(move || {
            let mut stream = Stream { stream: ours };
            loop {
                let message = stream.next_within(Duration::from_millis(10));
                if said.send(message.clone()).is_err() || message.is_some() {
                    return message;
                }
            }
        });
        until("the first half to be read", || unread_bytes(&ours_too) == 0, ());
        // Long enough for the wait to run out with half the message read.
        let early = heard.recv_timeout(Duration::from_millis(500));
        theirs.write_all(rest).unwrap();
        drop(theirs);
        assert_eq!(reading.join().unwrap(), Some(Some(output)), "after {early:?}");
    }
}
