//! Where the usage records this machine holds are.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufReader, ErrorKind};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use muster_core::telemetry::{self, Envelope, Held, Mirror, Skipped};
use muster_daemon_proto::install;

use crate::{Trouble, daemon};

/// What `--machine` and every answer call the machine this runs on.
pub(super) const LOCAL: &str = "local";

/// A machine whose records are here: this one, or one the app gathered them from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Machine {
    /// [`LOCAL`], or the identity Muster drew for the machine's daemon.
    pub name: String,
    directories: Vec<PathBuf>,
}

impl Machine {
    pub(super) fn is_local(&self) -> bool {
        self.name == LOCAL
    }

    /// Its files, the oldest month first in each directory.
    pub(super) fn files(&self) -> Result<Vec<Held>, Trouble> {
        let mut files = Vec::new();
        for directory in &self.directories {
            files
                .extend(telemetry::held(directory).map_err(|error| unreadable(directory, &error))?);
        }
        Ok(files)
    }

    /// Deletes the months that ended before `before_ms`, or every one.
    pub(super) fn delete(&self, before_ms: Option<u64>) -> Result<Vec<Held>, Trouble> {
        let mut deleted = Vec::new();
        for directory in &self.directories {
            let deleting = if self.is_local() {
                telemetry::delete_before(directory, before_ms)
            } else {
                let (machine, directory) = (self.name.clone(), directory.clone());
                Mirror { machine, directory }.clear(before_ms)
            };
            let went = deleting.map_err(|error| {
                Trouble::Refused(format!(
                    "the usage records in {} could not all be deleted ({error}). Some may be gone.",
                    directory.display()
                ))
            })?;
            deleted.extend(went);
        }
        Ok(deleted)
    }
}

/// This machine, then each the app gathered records from.
pub(super) fn machines(environment: &BTreeMap<String, String>) -> Result<Vec<Machine>, Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let app = install::app_telemetry_directory(&socket);
    let mut own = vec![install::telemetry_directory(&socket)];
    own.extend(app.clone());
    let mut machines = vec![Machine { name: LOCAL.to_string(), directories: own }];
    if let Some(app) = app {
        let mirrors = Mirror::all(&app).map_err(|error| unreadable(&app, &error))?;
        machines.extend(mirrors.into_iter().map(|Mirror { machine, directory }| Machine {
            name: machine,
            directories: vec![directory],
        }));
    }
    Ok(machines)
}

/// The one `--machine` named, or all of them.
pub(super) fn chosen(machines: Vec<Machine>, named: Option<&str>) -> Result<Vec<Machine>, Trouble> {
    let Some(named) = named else { return Ok(machines) };
    let known: Vec<&str> = machines.iter().map(|machine| machine.name.as_str()).collect();
    if !known.contains(&named) {
        return Err(Trouble::Refused(format!(
            "there are no usage records here for the machine `{named}`. --machine takes one of: {}.",
            known.join(", ")
        )));
    }
    Ok(machines.into_iter().filter(|machine| machine.name == named).collect())
}

/// Goes through the events in `file`, oldest first, until `take` says to stop.
pub(super) fn each(
    file: &Held,
    take: impl FnMut(Envelope) -> ControlFlow<()>,
) -> Result<Skipped, Trouble> {
    let opened = match fs::File::open(&file.path) {
        // Deleted since it was listed, by the daemon or the app keeping to its limits.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Skipped::default()),
        opened => opened,
    };
    opened
        .and_then(|opened| telemetry::each(BufReader::new(opened), take))
        .map(|(_, skipped)| skipped)
        .map_err(|error| unreadable(&file.path, &error))
}

fn unreadable(path: &Path, error: &io::Error) -> Trouble {
    Trouble::Refused(format!("the usage records at {} could not be read: {error}", path.display()))
}
