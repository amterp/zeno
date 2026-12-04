//! The system `git`, run as a child process, with the person's own configuration, credential
//! helpers and ssh agent: Muster keeps no credentials of its own and links no git library.
//!
//! Each package's history is kept in a bare repository of its own, which only fetches add to.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Whether git may ask a person for anything. A command run from a terminal may; one the app
/// starts at launch has nobody to answer, and a prompt there would wait forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prompts {
    Allowed,
    Refused,
}

/// A bare repository holding one package's fetched history.
pub(crate) struct Repo {
    path: PathBuf,
    prompts: Prompts,
}

impl Repo {
    /// The repository at `path`, made empty when there is none yet.
    pub(crate) fn open(path: &Path, prompts: Prompts) -> Result<Repo, String> {
        let repo = Repo { path: path.to_path_buf(), prompts };
        if !path.join("HEAD").is_file() {
            std::fs::create_dir_all(path)
                .map_err(|error| format!("could not make {}: {error}", path.display()))?;
            repo.git(&["init", "--bare", "--quiet"])?;
        }
        Ok(repo)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Fetches `branch` from `source`, or the branch its HEAD names when none, and answers the
    /// commit it is at. Kept under a ref so a later `git gc` cannot take it.
    pub(crate) fn fetch_branch(
        &self,
        source: &str,
        branch: Option<&str>,
    ) -> Result<String, String> {
        let asked = branch.map_or("HEAD".to_string(), |branch| format!("refs/heads/{branch}"));
        self.git(&["fetch", "--quiet", "--no-tags", "--force", source, &asked]).map_err(
            |error| match branch {
                Some(branch) => {
                    format!("could not fetch the branch {branch} from {source}: {error}")
                }
                None => format!("could not fetch {source}: {error}"),
            },
        )?;
        let commit = self.git(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
        self.keep(&commit)?;
        Ok(commit)
    }

    /// Makes sure `commit` is here, fetching it by id when the branch did not bring it: a pin
    /// on a commit no branch holds any more still installs from a source that serves it.
    pub(crate) fn ensure_commit(&self, source: &str, commit: &str) -> Result<(), String> {
        if !self.has(commit) {
            self.git(&["fetch", "--quiet", "--no-tags", source, commit]).map_err(|error| {
                format!("could not fetch the pinned commit {commit} from {source}: {error}")
            })?;
            if !self.has(commit) {
                return Err(format!("{source} does not serve the pinned commit {commit}"));
            }
        }
        self.keep(commit)
    }

    fn has(&self, commit: &str) -> bool {
        self.git(&["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_ok()
    }

    fn keep(&self, commit: &str) -> Result<(), String> {
        self.git(&["update-ref", &format!("refs/muster/{commit}"), commit]).map(|_| ())
    }

    /// The commit's files as a tar archive: what an install unpacks.
    pub(crate) fn archive(&self, commit: &str) -> Result<Vec<u8>, String> {
        let output = self.run(&["archive", "--format=tar", commit])?;
        Ok(output.stdout)
    }

    /// How many commits `to` has that `from` does not, and the subjects of the newest `limit`,
    /// newest first, each after its short id.
    pub(crate) fn between(
        &self,
        from: &str,
        to: &str,
        limit: usize,
    ) -> Result<(usize, Vec<String>), String> {
        let range = format!("{from}..{to}");
        let count = self.git(&["rev-list", "--count", &range])?.parse().unwrap_or(0);
        let subjects = self.git(&[
            "log",
            "--no-decorate",
            &format!("--max-count={limit}"),
            "--format=%h %s",
            &range,
        ])?;
        Ok((count, subjects.lines().map(str::to_string).collect()))
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = self.run(args)?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn run(&self, args: &[&str]) -> Result<Output, String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.path).args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        // The output is read here rather than shown, so no pager; and a GIT_DIR from the
        // caller.s environment would point every command at another repository.
        command.env("GIT_PAGER", "cat").env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
        if self.prompts == Prompts::Refused {
            command
                .stdin(Stdio::null())
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        let output = command.output().map_err(|error| {
            format!("could not run git ({error}); muster package needs git on the PATH")
        })?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if said.is_empty() { format!("git {} failed", args[0]) } else { said });
        }
        Ok(output)
    }
}
