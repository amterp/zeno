use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use muster_core::names::{Mint, Minter};
use muster_daemon_proto as proto;
use muster_ssh::{Remote, quoted};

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
            return Err(Trouble::Refused("copy needs one local path and one MACHINE:/path".into()));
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

    let info = forward::ask(
        proto::session_request::Request::GetMachineLink(proto::GetMachineLink {
            name: machine.to_string(),
            expected: None,
        }),
        environment,
        Duration::from_secs(5),
        proto::version::MACHINE_LINKS,
    )?;
    let Some(proto::answer::Detail::MachineLink(link)) = info.detail else {
        return Err(Trouble::Refused(format!("the SSH coordinator did not describe {machine}")));
    };
    if link.control_socket.is_empty() {
        return Err(Trouble::Unreachable(format!("the SSH master for {machine} is unavailable")));
    }
    let connection = Remote::at_master(link.control_socket);
    let staged_name = format!(".muster-copy-{}", Minter::new(Mint::Drawn).pane());
    if downloading {
        download(&connection, remote, &local, &staged_name)
    } else {
        upload(&connection, &local, remote, &staged_name)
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

fn download(
    connection: &Remote,
    source: &str,
    destination: &Path,
    name: &str,
) -> Result<(), Trouble> {
    let staged_dir = destination.with_file_name(name);
    DirBuilder::new().mode(0o700).create(&staged_dir).map_err(|error| {
        Trouble::Refused(format!("could not create {}: {error}", staged_dir.display()))
    })?;
    let staged = staged_dir.join("file");
    let copied = (|| {
        let batch = format!("get {} {}\n", sftp_word(source), sftp_word(checked(&staged)?));
        transfer(connection, &batch).map_err(Trouble::Refused)?;
        fs::rename(&staged, destination).map_err(|error| {
            Trouble::Refused(format!("could not replace {}: {error}", destination.display()))
        })
    })();
    let file_cleanup = match fs::remove_file(staged) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    let dir_cleanup = fs::remove_dir(&staged_dir);
    match (copied, file_cleanup.and(dir_cleanup)) {
        (copied, Ok(())) => copied,
        (Ok(()), Err(why)) => Err(Trouble::Refused(format!(
            "copied the file, but could not remove the staging directory {}: {why}",
            staged_dir.display()
        ))),
        (Err(problem), Err(why)) => Err(Trouble::Refused(format!(
            "{}. Could not clean up the staging directory {}: {why}",
            problem.detail(),
            staged_dir.display()
        ))),
    }
}

fn upload(
    connection: &Remote,
    source: &Path,
    destination: &str,
    name: &str,
) -> Result<(), Trouble> {
    if !fs::metadata(source).is_ok_and(|metadata| metadata.is_file()) {
        return Err(Trouble::Refused(format!(
            "{} is not a readable regular file",
            source.display()
        )));
    }
    let staged_dir = Path::new(destination).with_file_name(name);
    let staged_dir_name = checked(&staged_dir)?;
    let staged = staged_dir.join("file");
    let staged_word = sftp_word(checked(&staged)?);
    let source_word = sftp_word(checked(source)?);
    let destination_word = sftp_word(destination);
    connection
        .run(&["mkdir", "-m", "700", "--", &quoted(staged_dir_name)])
        .map_err(Trouble::Refused)?;

    let copied = transfer(connection, &format!("put {source_word} {staged_word}\n"))
        .map_err(Trouble::Refused)
        .and_then(|()| {
            transfer(connection, &format!("rename {staged_word} {destination_word}\n")).map_err(
                |why| {
                    Trouble::Unanswered(format!(
                        "could not confirm the rename to {destination:?}: {why}. Check the destination before retrying."
                    ))
                },
            )
        });
    let cleanup = format!("-rm {staged_word}\nrmdir {}\n", sftp_word(staged_dir_name));
    match (copied, transfer(connection, &cleanup)) {
        (copied, Ok(())) => copied,
        (Ok(()), Err(why)) => Err(Trouble::Refused(format!(
            "copied the file, but could not remove the staging directory {staged_dir_name:?}: {why}"
        ))),
        (Err(problem), Err(_)) => {
            let reason = format!("{}; staging may remain at {staged_dir_name:?}", problem.detail());
            Err(if matches!(problem, Trouble::Unanswered(_)) {
                Trouble::Unanswered(reason)
            } else {
                Trouble::Refused(reason)
            })
        }
    }
}

fn sftp_word(path: &str) -> String {
    let mut word = String::from("\"");
    for ch in path.chars() {
        if matches!(ch, '\\' | '"') {
            word.push('\\');
        }
        word.push(ch);
    }
    word.push('"');
    word
}

fn transfer(connection: &Remote, batch: &str) -> Result<(), String> {
    let mut child = connection
        .sftp_batch()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start sftp: {error}"))?;
    let written = child.stdin.take().ok_or("sftp has no input")?.write_all(batch.as_bytes());
    let output =
        child.wait_with_output().map_err(|error| format!("sftp did not finish: {error}"))?;
    if !output.status.success() {
        return Err(format!("sftp failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    written.map_err(|error| format!("could not send the sftp command: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{checked, remote_path, sftp_word};
    use std::path::Path;

    #[test]
    fn one_remote_operand_names_a_configured_machine_and_an_absolute_path() {
        assert_eq!(remote_path("devenv:/tmp/team:report"), Some(("devenv", "/tmp/team:report")));
        assert_eq!(remote_path("./devenv:/tmp/team:report"), None);
        assert_eq!(remote_path("/tmp/local:report"), None);
        assert_eq!(remote_path("devenv:relative"), None);
    }

    #[test]
    fn sftp_receives_one_quoted_literal() {
        assert_eq!(sftp_word("/tmp/[draft] \"a'\\b\".txt"), r#""/tmp/[draft] \"a'\\b\".txt""#);
        assert!(checked(Path::new("/tmp/row\nrename")).is_err());
    }
}
