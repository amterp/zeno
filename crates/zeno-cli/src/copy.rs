use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;

use crate::{Trouble, forward};

pub(crate) fn run(
    from: &str,
    to: &str,
    here: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> Result<(), Trouble> {
    let source = remote_path(from);
    let destination = remote_path(to);
    let (machine, remote, local, downloading) = match (source, destination) {
        (Some((machine, remote)), None) => (machine, remote, to, true),
        (None, Some((machine, remote))) => (machine, remote, from, false),
        _ => {
            return Err(Trouble::Refused("copy needs one local path and one DAEMON:/path".into()));
        }
    };
    checked(Path::new(remote))?;
    let local = PathBuf::from(local);
    let local = if local.is_absolute() {
        local
    } else {
        here.ok_or_else(|| Trouble::Refused("the current directory is unavailable".into()))?
            .join(local)
    };
    checked(&local)?;

    let there = proto::CopyPlace {
        machine: machine.to_string(),
        path: remote.to_string(),
        expected_daemon_socket: None,
    };
    let here =
        proto::CopyPlace { path: checked(&local)?.to_string(), ..proto::CopyPlace::default() };
    let (source, target) = if downloading { (there, here) } else { (here, there) };
    // Ending this command closes its connection to the daemon, which cancels the copy.
    let answer = forward::ask_for_as_long_as_it_takes(
        proto::session_request::Request::RunCopy(proto::RunCopy {
            id: Minter::new(Mint::Drawn).pane().to_string(),
            sources: vec![source],
            target: Some(proto::run_copy::Target::Replacing(target)),
        }),
        environment,
    )?;
    match (answer.outcome(), answer.detail) {
        (proto::Outcome::Done, _) => Ok(()),
        (_, Some(proto::answer::Detail::Copied(copied))) if copied.unconfirmed => Err(
            Trouble::Unanswered(format!("{}. Check {to:?} before copying again.", answer.reason)),
        ),
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

fn remote_path(operand: &str) -> Option<(&str, &str)> {
    let (machine, path) = operand.split_once(':')?;
    (!machine.is_empty() && !machine.contains('/') && path.starts_with('/'))
        .then_some((machine, path))
}

fn checked(path: &Path) -> Result<&str, Trouble> {
    path.to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .filter(|_| path.file_name().is_some())
        .ok_or_else(|| {
            Trouble::Refused(format!(
                "copy needs a UTF-8 file path without control characters: {}",
                path.to_string_lossy().escape_debug()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::{checked, remote_path};
    use std::path::Path;

    #[test]
    fn one_remote_operand_names_a_configured_machine_and_an_absolute_path() {
        assert_eq!(remote_path("devenv:/tmp/team:report"), Some(("devenv", "/tmp/team:report")));
        assert_eq!(remote_path("./devenv:/tmp/team:report"), None);
        assert_eq!(remote_path("/tmp/local:report"), None);
        assert_eq!(remote_path("devenv:relative"), None);
    }

    #[test]
    fn a_path_with_a_line_break_is_refused() {
        assert!(checked(Path::new("/tmp/row\nrename")).is_err());
    }
}
