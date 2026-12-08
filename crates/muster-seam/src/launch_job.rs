//! Work the app hands its own CLI when it launches, on a machine whose config asks for it: a
//! refresh of the copies harnesses keep of Muster's adapters (`refresh_adapters_at_launch`), and
//! an update of the packages that opted into one (`auto_update`). Each runs through this build's
//! CLI on a thread of its own, so that launch never waits, and says how it went in the run log.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};

use muster_core::diagnostics::log;
use muster_core::fields;

/// One kind of launch-time work.
pub(crate) struct Job {
    /// The thread's name, and the prefix of the job's run-log events.
    name: &'static str,
    args: &'static [&'static str],
    /// What is left as it was when the job fails.
    impact: &'static str,
    /// What a person runs to see why.
    fix: &'static str,
}

pub(crate) const ADAPTER_REFRESH: Job = Job {
    name: "adapter.refresh",
    args: &["harness", "refresh", "--all", "--login"],
    impact: "a harness's copy of its adapter may still be old; muster window says when one differs",
    fix: "run muster harness refresh --all from a terminal to see which, and why",
};

pub(crate) const PACKAGE_UPDATE: Job = Job {
    name: "package.update",
    args: &["package", "update", "--auto"],
    impact: "the packages with auto_update on stay at the commit they were pinned to",
    fix: "run muster package update from a terminal, where git can ask for what it needs",
};

/// Starts `job` with the CLI in `commands`, the directory this build staged it in.
pub(crate) fn start(job: &'static Job, commands: Option<&str>) {
    let cli = commands.map(|commands| Path::new(commands).join("muster"));
    log::info(&format!("{}.starting", job.name), fields! { "args" => job.args.join(" ") });
    let _ =
        start_with(job, cli, |cli| Command::new(cli).args(job.args).stdin(Stdio::null()).output());
}

fn start_with(
    job: &'static Job,
    cli: Option<PathBuf>,
    run: impl FnOnce(PathBuf) -> std::io::Result<Output> + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    let started = thread::Builder::new().name(job.name.replace('.', "-")).spawn(move || {
        let Some(cli) = cli else {
            log::info(
                &format!("{}.skipped", job.name),
                fields! {
                    "reason" => "this build staged no CLI, so the job was not run",
                },
            );
            return;
        };
        match run(cli) {
            Ok(output) if output.status.success() => {
                log::info(
                    &format!("{}.finished", job.name),
                    fields! {
                        "outcome" => String::from_utf8_lossy(&output.stdout).trim(),
                    },
                );
            }
            // `muster package update` says why a package was not updated on its standard
            // output, beside those it did update, so both streams are kept.
            Ok(output) => {
                let said: Vec<String> = [&output.stdout, &output.stderr]
                    .into_iter()
                    .map(|bytes| String::from_utf8_lossy(bytes).trim().to_string())
                    .filter(|text| !text.is_empty())
                    .collect();
                failed(job, &format!("{}: {}", output.status, said.join("\n")));
            }
            Err(error) => failed(job, &error.to_string()),
        }
    });
    if let Err(error) = &started {
        failed(job, &format!("could not start the job's thread: {error}"));
    }
    started
}

fn failed(job: &Job, reason: &str) {
    log::warn(
        &format!("{}.failed", job.name),
        fields! {
            "reason" => reason,
            "impact" => job.impact,
            "fix" => job.fix,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn starting_does_not_wait_for_the_job_s_process() {
        let (began, running) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let worker =
            start_with(&ADAPTER_REFRESH, Some(PathBuf::from("/fake/muster")), move |cli| {
                began.send(cli).unwrap();
                proceed.recv().unwrap();
                Ok(Output {
                    status: std::process::ExitStatus::from_raw(0),
                    stdout: b"Codex plugin matches this Muster".to_vec(),
                    stderr: Vec::new(),
                })
            })
            .unwrap();
        assert_eq!(
            running.recv_timeout(Duration::from_secs(5)).unwrap(),
            Path::new("/fake/muster")
        );
        assert!(!worker.is_finished(), "the launcher returned while the process was running");
        release.send(()).unwrap();
        worker.join().unwrap();
    }
}
