//! Copies of files between any machines, as `zeno.fs.copy` asks for them.
//!
//! A copy within one machine is run by its own daemon, so that the bytes never leave it. The
//! workstation's daemon runs every other, since it has the connections to the SSH machines.

use zeno_core::file_ref::FileRef;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as proto;
use zeno_daemon_proto::WorkAnswer;
use zeno_daemon_proto::run_copy::Target;
use zeno_daemon_proto::work_answer::{self, Answer};
use zeno_daemon_proto::work_request::{CopyFiles, Request, copy_files::Place};
use zeno_lua::host::{CopyDone, FilesCopied, IoFailure};
use zeno_ssh::copy::Failure;

use super::{Asked, Lasts, Machine, Run, Ticket, Work, failure, resolve};
use crate::copies::{Copies, Stopped};
use crate::messages;
use crate::session::Shared;

impl Work {
    /// Copies files and folders into `directory`, as `zeno.fs.copy` does. It is asked for once, so
    /// when the connection is lost at the wrong moment, whether it was done is `unknown`.
    pub(crate) fn copy(
        &self,
        run: &Run,
        files: Vec<FileRef>,
        directory: FileRef,
        done: CopyDone,
    ) -> Ticket {
        let asked =
            CopyFiles { sources: files.iter().map(place).collect(), into: Some(place(&directory)) };
        let request = Asked {
            request: Request::CopyFiles(asked.clone()),
            content: Vec::new(),
            repeats: false,
            lasts: Lasts::AsItMay,
        };
        let within = directory.clone();
        self.begin(
            run,
            move |shared| runs_copy(shared, files.iter().chain([&within])),
            request,
            move |here| Ok(carry_out(here.shared, &asked, &|| !here.cancel.is_cancelled())),
            |_, answer| match answer {
                Answer::FilesCopied(copied) => Some(copied),
                _ => None,
            },
            Box::new(move |copied| done(read(copied, &directory))),
        )
    }
}

/// The machine whose daemon is to run a copy that involves these files.
fn runs_copy<'a>(
    shared: &Shared,
    files: impl Iterator<Item = &'a FileRef>,
) -> Result<Machine, IoFailure> {
    let machines: Result<Vec<Machine>, IoFailure> =
        files.map(|file| resolve(shared, file)).collect();
    if let Ok(machines) = &machines
        && let [first, others @ ..] = machines.as_slice()
        && others.iter().all(|other| other.link == first.link)
    {
        return Ok(first.clone());
    }
    // It may know a machine that this one does not.
    if let Some(workstation) = messages::human_home_elsewhere(shared) {
        return Ok(Machine { link: workstation.clone(), name: workstation });
    }
    machines.map(|_| Machine::this(shared))
}

fn read(copied: Result<work_answer::FilesCopied, IoFailure>, directory: &FileRef) -> FilesCopied {
    let copied = match copied {
        Ok(copied) => copied,
        Err(why) => return FilesCopied { files: Vec::new(), failure: Some(why) },
    };
    let there = |path| FileRef { path, kind: None, size_bytes: None, ..directory.clone() };
    FilesCopied {
        files: copied.paths.into_iter().map(there).collect(),
        failure: copied.failure.map(|why| failure::from_wire(why).worded()),
    }
}

fn place(file: &FileRef) -> Place {
    let FileRef { daemon, machine, path, .. } = file.clone();
    Place { daemon, machine, path }
}

/// Runs a copy that another daemon asked for.
pub(super) fn serve(
    shared: &Shared,
    asked: &CopyFiles,
    still_wanted: &(dyn Fn() -> bool + Sync),
) -> WorkAnswer {
    WorkAnswer { answer: Some(Answer::FilesCopied(carry_out(shared, asked, still_wanted))) }
}

fn carry_out(
    shared: &Shared,
    asked: &CopyFiles,
    still_wanted: &(dyn Fn() -> bool + Sync),
) -> work_answer::FilesCopied {
    let (paths, failure) = match copied(shared, asked, still_wanted) {
        Ok(paths) => (paths, None),
        Err((arrived, why)) => (arrived, Some(failure::to_wire(why))),
    };
    work_answer::FilesCopied { paths, failure }
}

fn copied(
    shared: &Shared,
    asked: &CopyFiles,
    still_wanted: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<String>, (Vec<String>, IoFailure)> {
    let linked = |place: &Place| {
        let Place { daemon, machine, path } = place.clone();
        let file = FileRef { daemon, machine, path, ..FileRef::default() };
        let machine = resolve(shared, &file)?.link;
        Ok(proto::CopyPlace { machine, path: file.path, expected_daemon_socket: None })
    };
    let nothing = |why: IoFailure| (Vec::new(), why);
    let sources: Result<Vec<_>, _> = asked.sources.iter().map(linked).collect();
    let into = linked(&asked.into.clone().unwrap_or_default()).map_err(nothing)?;
    let asked = proto::RunCopy {
        id: Minter::new(Mint::Drawn).pane().to_string(),
        sources: sources.map_err(nothing)?,
        target: Some(Target::Into(into)),
    };
    Copies::run(shared, asked, still_wanted).map_err(|Stopped { arrived, why }| {
        let why = match why {
            Failure::Canceled => failure::cancelled(),
            Failure::Failed(why) => failure::said("io_error", why),
            Failure::Unknown(why) => failure::said("unknown", why),
        };
        (arrived, why)
    })
}
