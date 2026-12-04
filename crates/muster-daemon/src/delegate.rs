//! `muster-daemon delegate`: mint or revoke a delegated attachment token (`MUSTER_PANE_TOKEN`).
//!
//! Run by a pane's foreground agent (thin terminal client) to vouch for an out-of-process-group
//! worker (such as OpenCode `serve`/`attach`, Codex app-server, or Pi RPC mode). Prints only the
//! minted token on stdout and never echoes tokens to stderr.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use muster_daemon_proto::{self as proto, ConnectionKind, connection, pane_request};

use crate::session::HANDING_OVER;

const PATIENCE: Duration = Duration::from_secs(5);

const USAGE: &str = "usage: muster-daemon delegate mint [--pane PANE] [--attachment ID]\n       \
    muster-daemon delegate revoke [--pane PANE] [--attachment ID | --all] [--token TOKEN]\n\n\
    Mints or revokes a delegated attachment token (`MUSTER_PANE_TOKEN`) for an agent split into a \
    terminal client in a pane and a detached worker outside its process group.\n\n\
    `mint` requires positive attribution to the pane's foreground agent and binds the token to \
    that terminal client process (pid and start time) and `(pane, attachment)`. Minting again for \
    the same `(pane, attachment)` immediately revokes the previous token. Prints only the token \
    to stdout.\n\n\
    `revoke` removes an attachment either by presenting a valid token (`--token` or \
    `$MUSTER_PANE_TOKEN` when no pane/attachment flag is given) or by positive attribution to the \
    pane's foreground agent (`--pane` / `$MUSTER_PANE`, optional `--attachment`, or `--all`).";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Mint { pane: String, attachment: String },
    Revoke { pane: String, attachment: String, all: bool, token: Option<String> },
    Help,
}

pub(crate) fn run(arguments: impl Iterator<Item = String>) -> ExitCode {
    let command = match parse(arguments, |name| std::env::var(name).ok()) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(command) => command,
        Err(problem) => {
            eprintln!("muster-daemon delegate: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(socket) =
        std::env::var_os("MUSTER_DAEMON_SOCKET").filter(|path| !path.is_empty()).map(PathBuf::from)
    else {
        eprintln!(
            "muster-daemon delegate: MUSTER_DAEMON_SOCKET is not set, so this is not running in a \
             pane of a Muster daemon"
        );
        return ExitCode::FAILURE;
    };
    match execute(&socket, command) {
        Ok(Some(token)) => {
            println!("{token}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("muster-daemon delegate: {problem}");
            ExitCode::FAILURE
        }
    }
}

fn parse(
    mut arguments: impl Iterator<Item = String>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<Command, String> {
    let Some(verb) = arguments.next() else {
        return Err("expected `mint` or `revoke`".to_string());
    };
    match verb.as_str() {
        "--help" | "-h" => Ok(Command::Help),
        "mint" => parse_mint(arguments, environment),
        "revoke" => parse_revoke(arguments, environment),
        other => Err(format!("{other} is not a delegate command (expected `mint` or `revoke`)")),
    }
}

fn parse_mint(
    mut arguments: impl Iterator<Item = String>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<Command, String> {
    let mut pane = None;
    let mut attachment = String::new();
    while let Some(argument) = arguments.next() {
        let mut value = |flag: &str| arguments.next().ok_or(format!("{flag} needs a value"));
        match argument.as_str() {
            "--pane" => pane = Some(value("--pane")?),
            "--attachment" => attachment = value("--attachment")?,
            "--help" | "-h" => return Ok(Command::Help),
            other => return Err(format!("{other} is not an option for `delegate mint`")),
        }
    }
    let pane = pane.or_else(|| environment("MUSTER_PANE").filter(|p| !p.is_empty())).ok_or(
        "MUSTER_PANE is not set, so this is not running in a Muster pane; name one with --pane",
    )?;
    Ok(Command::Mint { pane, attachment })
}

fn parse_revoke(
    mut arguments: impl Iterator<Item = String>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<Command, String> {
    let mut pane = None;
    let mut attachment = None;
    let mut all = false;
    let mut token = None;
    while let Some(argument) = arguments.next() {
        let mut value = |flag: &str| arguments.next().ok_or(format!("{flag} needs a value"));
        match argument.as_str() {
            "--pane" => pane = Some(value("--pane")?),
            "--attachment" => attachment = Some(value("--attachment")?),
            "--all" => all = true,
            "--token" => {
                let given = value("--token")?;
                if given.is_empty() {
                    return Err("--token cannot be empty".to_string());
                }
                token = Some(given);
            }
            "--help" | "-h" => return Ok(Command::Help),
            other => return Err(format!("{other} is not an option for `delegate revoke`")),
        }
    }
    if all && attachment.is_some() {
        return Err("--all and --attachment cannot be combined".to_string());
    }
    if token.is_some() && (all || attachment.is_some() || pane.is_some()) {
        return Err("--token cannot be combined with --pane, --attachment, or --all".to_string());
    }
    let explicit_pane_target = pane.is_some() || attachment.is_some() || all;
    let token = token.or_else(|| {
        (!explicit_pane_target)
            .then(|| environment("MUSTER_PANE_TOKEN").filter(|t| !t.is_empty()))
            .flatten()
    });
    if let Some(token) = token {
        return Ok(Command::Revoke {
            pane: String::new(),
            attachment: String::new(),
            all: false,
            token: Some(token),
        });
    }
    let pane = pane.or_else(|| environment("MUSTER_PANE").filter(|p| !p.is_empty())).ok_or(
        "neither MUSTER_PANE nor MUSTER_PANE_TOKEN is set; name a pane with --pane or pass \
             --token",
    )?;
    Ok(Command::Revoke { pane, attachment: attachment.unwrap_or_default(), all, token: None })
}

fn execute(socket: &Path, command: Command) -> Result<Option<String>, String> {
    let deadline = Instant::now() + PATIENCE;
    let (pane_request, expects_token) = match command {
        Command::Mint { pane, attachment } => {
            (pane_request::Request::Delegate(pane_request::Delegate { pane, attachment }), true)
        }
        Command::Revoke { pane, attachment, all, token } => (
            pane_request::Request::RevokeDelegation(pane_request::RevokeDelegation {
                pane,
                attachment,
                all,
                token,
            }),
            false,
        ),
        Command::Help => return Ok(None),
    };
    loop {
        match send_once(socket, pane_request.clone(), expects_token, deadline) {
            Err(SendError::HandingOver) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(SendError::HandingOver) => {
                return Err(format!(
                    "the daemon at {} was still handing over after {PATIENCE:?}",
                    socket.display()
                ));
            }
            Err(SendError::Failed(problem)) => return Err(problem),
            Ok(token) => return Ok(token),
        }
    }
}

enum SendError {
    HandingOver,
    Failed(String),
}

fn send_once(
    socket: &Path,
    request: pane_request::Request,
    expects_token: bool,
    deadline: Instant,
) -> Result<Option<String>, SendError> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| SendError::Failed(format!("timed out talking to {}", socket.display())))?;
    let mut stream = UnixStream::connect(socket).map_err(|error| {
        SendError::Failed(format!("no daemon at {}: {error}", socket.display()))
    })?;
    let _ = stream.set_read_timeout(Some(remaining));
    let _ = stream.set_write_timeout(Some(remaining));
    let welcome = connection::open(&mut stream, ConnectionKind::Control, "muster-daemon delegate")
        .map_err(|error| SendError::Failed(error.to_string()))?;
    if let Some(why) = proto::version::too_old(
        "the daemon",
        welcome.protocol.as_ref(),
        proto::version::DELEGATED_ATTACHMENTS,
        "manage delegated attachments",
        "changed",
    ) {
        return Err(SendError::Failed(why));
    }
    let frame = proto::Request {
        id: 1,
        service: Some(proto::request::Service::Pane(proto::PaneRequest { request: Some(request) })),
    };
    connection::send(&mut stream, &frame)
        .map_err(|error| SendError::Failed(format!("could not send delegate request: {error}")))?;
    let answer = match connection::receive::<proto::ControlMessage>(&mut stream) {
        Ok(Some(proto::ControlMessage {
            message: Some(proto::control_message::Message::Answer(answer)),
        })) => answer,
        Ok(_) => {
            return Err(SendError::Failed(
                "the daemon hung up without answering delegate request".to_string(),
            ));
        }
        Err(error) => {
            return Err(SendError::Failed(format!("could not read daemon answer: {error}")));
        }
    };
    match answer.outcome() {
        proto::Outcome::Done | proto::Outcome::AlreadySo => {
            if expects_token {
                match answer.detail {
                    Some(proto::answer::Detail::Delegated(delegated)) => Ok(Some(delegated.token)),
                    _ => Err(SendError::Failed(
                        "the daemon answered DONE without returning a token".to_string(),
                    )),
                }
            } else {
                Ok(None)
            }
        }
        proto::Outcome::Refused if answer.reason == HANDING_OVER => Err(SendError::HandingOver),
        _ => Err(SendError::Failed(if answer.reason.is_empty() {
            format!("the daemon refused the request ({:?})", answer.outcome())
        } else {
            answer.reason
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| pairs.iter().find_map(|(k, v)| (*k == name).then(|| (*v).to_string()))
    }

    #[test]
    fn mint_uses_pane_env_or_flag_and_attachment() {
        let cmd = parse(
            ["mint", "--attachment", "sess-1"].into_iter().map(String::from),
            env(&[("MUSTER_PANE", "p1")]),
        )
        .unwrap();
        assert_eq!(cmd, Command::Mint { pane: "p1".into(), attachment: "sess-1".into() });
    }

    #[test]
    fn revoke_prefers_env_token_when_no_pane_flags_given_and_pane_when_explicit() {
        let by_token = parse(
            ["revoke"].into_iter().map(String::from),
            env(&[("MUSTER_PANE", "p1"), ("MUSTER_PANE_TOKEN", "mdt_abc")]),
        )
        .unwrap();
        assert_eq!(
            by_token,
            Command::Revoke {
                pane: String::new(),
                attachment: String::new(),
                all: false,
                token: Some("mdt_abc".into()),
            }
        );

        let by_pane = parse(
            ["revoke", "--all"].into_iter().map(String::from),
            env(&[("MUSTER_PANE", "p1"), ("MUSTER_PANE_TOKEN", "mdt_abc")]),
        )
        .unwrap();
        assert_eq!(
            by_pane,
            Command::Revoke {
                pane: "p1".into(),
                attachment: String::new(),
                all: true,
                token: None,
            }
        );
    }

    #[test]
    fn revoke_refuses_empty_token_and_conflicting_flags() {
        assert!(parse(["revoke", "--token", ""].into_iter().map(String::from), env(&[])).is_err());
        assert!(
            parse(
                ["revoke", "--token", "mdt_abc", "--all"].into_iter().map(String::from),
                env(&[])
            )
            .is_err()
        );
    }
}
