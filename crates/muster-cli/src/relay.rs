use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use muster_daemon_proto::{Welcome, connection};
use muster_proto::{Request, request, response};

use crate::{Trouble, dial, environment};

pub(crate) struct Window {
    socket: String,
    pane: String,
}

impl Window {
    pub(crate) fn new(socket: &str, environment: &BTreeMap<String, String>) -> Self {
        Self {
            socket: socket.to_string(),
            pane: environment.get(environment::PANE_NAME).cloned().unwrap_or_default(),
        }
    }

    pub(crate) fn connect(
        &self,
        target: muster_proto::relay_daemon_control::Target,
        patience: Duration,
    ) -> Result<(UnixStream, Welcome), Trouble> {
        let mut request =
            Request::new(request::Payload::RelayDaemonControl(muster_proto::RelayDaemonControl {
                target: Some(target),
            }));
        request.from_pane.clone_from(&self.pane);
        let deadline = Instant::now() + patience;
        let mut answers = dial::follow_at(&request, &self.socket, patience)?;
        let error = |why| {
            Trouble::Unreachable(format!(
                "the window at {} could not relay to the daemon: {why}",
                self.socket
            ))
        };
        match answers.next(Some(deadline)).map_err(|ended| error(format!("{ended:?}")))?.payload {
            Some(response::Payload::Ok(_)) => {}
            Some(response::Payload::Failure(failure)) => {
                return Err(Trouble::Refused(failure.reason));
            }
            _ => return Err(error("it sent no relay answer".to_string())),
        }
        let mut stream = answers.into_stream();
        let _ = stream.set_read_timeout(Some(
            deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)),
        ));
        let welcome = connection::receive::<Welcome>(&mut stream)
            .map_err(error)?
            .ok_or_else(|| error("it sent no daemon welcome".to_string()))?;
        let _ = stream.set_read_timeout(None);
        Ok((stream, welcome))
    }
}
