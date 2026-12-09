//! Work the app hands its own CLI when it launches, on a machine whose config asks for it: a
//! refresh of the copies harnesses keep of Muster's adapters (`refresh_adapters_at_launch`), and
//! an update of the packages that opted into one (`auto_update`). They run through this build's
//! CLI one after another on a thread of their own, so that launch never waits, and each says how
//! it went in the run log.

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
    args: &["harness", "refresh", "--auto", "--login"],
    impact: "a harness's copy of its adapter may still be old; muster window says when one differs",
    fix: "run muster harness refresh <harness> from a terminal for the harness the reason names",
};

pub(crate) const PACKAGE_UPDATE: Job = Job {
    name: "package.update",
    args: &["pkg", "update", "--auto"],
    impact: "the packages with auto_update on stay at the commit they were pinned to",
    fix: "run muster pkg update from a terminal, where git can ask for what it needs",
};

/// Starts `jobs` with the CLI in `commands`, the directory this build staged it in, each once the
/// one before it has finished, whether or not it succeeded.
pub(crate) fn start(jobs: Vec<&'static Job>, commands: Option<&str>) {
    if jobs.is_empty() {
        return;
    }
    let cli = commands.map(|commands| Path::new(commands).join("muster"));
    let _ = start_with(jobs, cli, |job, cli| {
        Command::new(cli).args(job.args).stdin(Stdio::null()).output()
    });
}

fn start_with(
    jobs: Vec<&'static Job>,
    cli: Option<PathBuf>,
    run: impl Fn(&'static Job, &Path) -> std::io::Result<Output> + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    let waiting = jobs.clone();
    let started = thread::Builder::new().name("launch-jobs".into()).spawn(move || {
        for job in jobs {
            run_one(job, cli.as_deref(), &run);
        }
    });
    if let Err(error) = &started {
        for job in waiting {
            failed(job, &format!("could not start the launch jobs' thread: {error}"));
        }
    }
    started
}

fn run_one(
    job: &'static Job,
    cli: Option<&Path>,
    run: &impl Fn(&'static Job, &Path) -> std::io::Result<Output>,
) {
    let Some(cli) = cli else {
        log::info(
            &format!("{}.skipped", job.name),
            fields! {
                "reason" => "this build staged no CLI, so the job was not run",
            },
        );
        return;
    };
    log::info(&format!("{}.starting", job.name), fields! { "args" => job.args.join(" ") });
    match run(job, cli) {
        Ok(output) if output.status.success() => {
            log::info(
                &format!("{}.finished", job.name),
                fields! {
                    "outcome" => String::from_utf8_lossy(&output.stdout).trim(),
                },
            );
        }
        // `muster pkg update` says why a package was not updated on its standard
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

    fn succeeded(stdout: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn starting_does_not_wait_for_the_job_s_process() {
        let (began, running) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let proceed = std::sync::Mutex::new(proceed);
        let worker = start_with(
            vec![&ADAPTER_REFRESH],
            Some(PathBuf::from("/fake/muster")),
            move |_, cli| {
                began.send(cli.to_path_buf()).unwrap();
                proceed.lock().unwrap().recv().unwrap();
                Ok(succeeded("Codex plugin matches this Muster"))
            },
        )
        .unwrap();
        assert_eq!(
            running.recv_timeout(Duration::from_secs(5)).unwrap(),
            Path::new("/fake/muster")
        );
        assert!(!worker.is_finished(), "the launcher returned while the process was running");
        release.send(()).unwrap();
        worker.join().unwrap();
    }

    /// The package update finishes before the adapter refresh starts, and the refresh still runs
    /// when the update failed: they share a thread, one after the other.
    #[test]
    fn jobs_run_one_after_another_on_one_thread() {
        let (said, heard) = mpsc::channel();
        let worker = start_with(
            vec![&PACKAGE_UPDATE, &ADAPTER_REFRESH],
            Some(PathBuf::from("/fake/muster")),
            move |job, _| {
                let thread = thread::current().name().unwrap_or_default().to_string();
                said.send(format!("start {} on {thread}", job.name)).unwrap();
                thread::sleep(Duration::from_millis(50));
                said.send(format!("end {}", job.name)).unwrap();
                if job.name == PACKAGE_UPDATE.name {
                    Err(std::io::Error::other("git could not be run"))
                } else {
                    Ok(succeeded(""))
                }
            },
        )
        .unwrap();
        worker.join().unwrap();
        let order: Vec<String> = heard.try_iter().collect();
        assert_eq!(
            order,
            [
                "start package.update on launch-jobs",
                "end package.update",
                "start adapter.refresh on launch-jobs",
                "end adapter.refresh",
            ]
        );
    }
}
