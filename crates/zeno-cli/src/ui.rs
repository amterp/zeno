use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::Subcommand;
use flexid::{OsRandom, RandomSource};
use serde_json::{Value, json};
use zeno_core::overlay::{self, Context, Draft, Feature, Features, Limits, Notice, Scope};
use zeno_daemon_proto::{
    self as proto, ConnectionKind, answer::Detail, connection, control_message::Message,
    overlay_request::Request,
};

use crate::{Trouble, daemon};

const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Publish an overlay and report its feedback until it ends or you interrupt the command
    Overlay {
        key: String,
        #[arg(long)]
        file: PathBuf,
    },
    /// Press a button using the publisher's response handle
    Respond { handle: String, generation: u64, button: String },
}

pub(crate) fn run(
    command: Command,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let (mut stream, welcome) = daemon::connect_welcomed(&socket, ConnectionKind::Control)?;
    let features = Features::from_wire(&welcome.overlay_features);
    if !features.contains(Feature::Placement) {
        return Err(Trouble::Refused(
            "peer_too_old: the daemon does not serve overlays".to_string(),
        ));
    }
    let watching = matches!(command, Command::Overlay { .. });
    let request = match command {
        Command::Overlay { key, file } => {
            let file = here.map_or(file.clone(), |here| here.join(&file));
            let draft = read_spec(&file)?;
            let limits = Limits::default();
            let context =
                Context { scope: Scope::Workstation, features: overlay::RUNTIME, limits: &limits };
            let spec =
                overlay::validate(&key, &draft, &context).map_err(|error| rejected(&error))?;
            overlay::require_features(&spec, features).map_err(|error| rejected(&error))?;
            Request::Put(proto::PutOverlay { key, spec: Some(proto::overlay::to_wire(&spec)) })
        }
        Command::Respond { handle, generation, button } => {
            let mut id = [0u8; 16];
            OsRandom.fill_bytes(&mut id).map_err(|error| Trouble::Refused(error.to_string()))?;
            Request::Respond(proto::RespondOverlay {
                handle,
                generation,
                button,
                response: format!("{:032x}", u128::from_le_bytes(id)),
            })
        }
    };
    let request = proto::Request {
        id: 1,
        service: Some(proto::request::Service::Overlay(proto::OverlayRequest {
            request: Some(request),
        })),
    };
    daemon::send(&mut stream, &socket, &request)?;
    let (answer, queued) = answer(&mut stream)?;
    if !matches!(answer.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo) {
        let code = match answer.detail {
            Some(Detail::OverlayRefused(refused)) => refused
                .rejection()
                .as_str_name()
                .trim_start_matches("OVERLAY_REJECTION_")
                .to_ascii_lowercase(),
            _ => "refused".to_string(),
        };
        return Err(Trouble::Refused(format!("{code}: {}", answer.reason)));
    }
    if !watching {
        return Ok(());
    }
    let Some(Detail::OverlayAccepted(accepted)) = answer.detail else {
        return Err(Trouble::Unanswered(
            "the daemon did not return the overlay generation".to_string(),
        ));
    };
    print(
        out,
        &json!({"key": accepted.key, "generation": accepted.generation, "handle": accepted.handle}),
    )?;
    let _ = stream.set_read_timeout(None);
    for notice in queued {
        if feedback(out, notice)? {
            return Ok(());
        }
    }
    while let Some(message) =
        connection::receive::<proto::ControlMessage>(&mut stream).map_err(Trouble::Unanswered)?
    {
        if let Some(Message::OverlayFeedback(wire)) = message.message
            && let Some(notice) = proto::overlay::notice(&wire)
            && feedback(out, notice)?
        {
            return Ok(());
        }
    }
    Err(Trouble::Unanswered("the daemon disconnected and the overlay ended".to_string()))
}

fn read_spec(path: &Path) -> Result<Draft, Trouble> {
    let refused =
        |error: &dyn std::fmt::Display| Trouble::Refused(format!("{}: {error}", path.display()));
    let file = std::fs::File::open(path).map_err(|error| refused(&error))?;
    let mut bytes = Vec::new();
    let limit_bytes = connection::LARGEST_MESSAGE as usize;
    file.take(limit_bytes as u64 + 1).read_to_end(&mut bytes).map_err(|error| refused(&error))?;
    if bytes.len() > limit_bytes {
        return Err(refused(&"overlay file exceeds the message size limit"));
    }
    serde_json::from_slice(&bytes).map_err(|error| refused(&error))
}

fn rejected(error: &overlay::Rejection) -> Trouble {
    Trouble::Refused(format!("{}: {}", error.code.name(), error.reason))
}

fn answer(stream: &mut UnixStream) -> Result<(proto::Answer, Vec<Notice>), Trouble> {
    let deadline = Instant::now() + PATIENCE;
    let timeout =
        || Trouble::Unanswered("the daemon did not answer the overlay request in time".into());
    let mut queued = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timeout());
        }
        stream
            .set_read_timeout(Some(left))
            .map_err(|error| Trouble::Unanswered(error.to_string()))?;
        match connection::receive::<proto::ControlMessage>(stream) {
            Ok(Some(message)) => match message.message {
                Some(Message::Answer(answer)) if answer.id == 1 => return Ok((answer, queued)),
                Some(Message::OverlayFeedback(wire)) if queued.len() < 256 => {
                    queued.extend(proto::overlay::notice(&wire));
                }
                _ => {}
            },
            Err(_) if Instant::now() >= deadline => return Err(timeout()),
            Ok(None) | Err(_) => {
                return Err(Trouble::Unanswered("the daemon disconnected before answering".into()));
            }
        }
    }
}

fn feedback(out: &mut impl Write, notice: Notice) -> Result<bool, Trouble> {
    print(out, &notice.to_json())?;
    Ok(matches!(notice, Notice::Overlay(feedback) if feedback.signal.is_terminal()))
}

fn print(out: &mut impl Write, line: &Value) -> Result<(), Trouble> {
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|error| Trouble::Refused(format!("could not write overlay feedback: {error}")))
}
