//! The system `git`, run as a child process, with the person's own configuration, credential
//! helpers and ssh agent: Muster keeps no credentials of its own and links no git library.
//!
//! Each package's history is kept in a bare repository of its own, which only fetches add to.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use muster_core::packages::MANIFEST;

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
    /// The repository at `path`, made empty when there is none yet, for the object format of
    /// `pin` when one is known: a 64-digit commit id is SHA-256, and git fetches nothing between
    /// repositories of different formats.
    pub(crate) fn open(path: &Path, prompts: Prompts, pin: Option<&str>) -> Result<Repo, String> {
        let repo = Repo { path: path.to_path_buf(), prompts };
        if !path.join("HEAD").is_file() {
            let format = pin.map(|pin| if pin.len() == 64 { "sha256" } else { "sha1" });
            repo.init(format)?;
        }
        Ok(repo)
    }

    fn init(&self, format: Option<&str>) -> Result<(), String> {
        let _ = std::fs::remove_dir_all(&self.path);
        std::fs::create_dir_all(&self.path)
            .map_err(|error| format!("could not make {}: {error}", self.path.display()))?;
        let format = format.map(|format| format!("--object-format={format}"));
        let mut args = vec!["init", "--bare", "--quiet"];
        args.extend(format.as_deref());
        self.git(&args).map(|_| ())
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
        let fetch = ["fetch", "--quiet", "--no-tags", "--force", "--", source, &asked];
        let fetched = self.git(&fetch).or_else(|said| match self.servers_format(&said) {
            Some(format) => self.init(Some(format)).and_then(|()| self.git(&fetch)),
            None => Err(said),
        });
        fetched.map_err(|error| match branch {
            Some(branch) => {
                format!("could not fetch the branch {branch} from {source}: {error}")
            }
            None => format!("could not fetch {source}: {error}"),
        })?;
        let commit = self.git(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
        self.keep(&commit)?;
        Ok(commit)
    }

    /// Makes sure `commit` is here, fetching it by id when the branch did not bring it: a pin
    /// on a commit no branch holds any more still installs from a source that serves it.
    pub(crate) fn ensure_commit(&self, source: &str, commit: &str) -> Result<(), String> {
        if !self.has(commit) {
            self.git(&["fetch", "--quiet", "--no-tags", "--", source, commit]).map_err(
                |error| {
                    format!("could not fetch the pinned commit {commit} from {source}: {error}")
                },
            )?;
            if !self.has(commit) {
                return Err(format!("{source} does not serve the pinned commit {commit}"));
            }
        }
        self.keep(commit)
    }

    /// The object format a source serves, when git refused to fetch into this repository, still
    /// empty, because it was made for the other: what `add` meets with a SHA-256 source, since it
    /// fetches before it knows a commit id.
    fn servers_format(&self, said: &str) -> Option<&'static str> {
        let (_, rest) = said.split_once("mismatched algorithms")?;
        let empty = self.git(&["for-each-ref", "--count=1"]).is_ok_and(|refs| refs.is_empty());
        let format = rest.split_once("server ")?.1.trim_start();
        let format = ["sha256", "sha1"].into_iter().find(|known| format.starts_with(known))?;
        empty.then_some(format)
    }

    fn has(&self, commit: &str) -> bool {
        self.git(&["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_ok()
    }

    fn keep(&self, commit: &str) -> Result<(), String> {
        self.git(&["update-ref", &format!("refs/muster/{commit}"), commit]).map(|_| ())
    }

    /// The files of the directory `path` of the commit, or of all of it when none, as a tar
    /// archive of paths relative to that directory: what an install unpacks. Refused once it
    /// passes `most_bytes`, so an oversized commit is never held whole.
    pub(crate) fn archive(
        &self,
        commit: &str,
        path: Option<&str>,
        most_bytes: u64,
    ) -> Result<Vec<u8>, String> {
        let tree = tree_of(commit, path);
        let mut child = self
            .command(&["archive", "--format=tar", &tree])
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not run git archive: {error}"))?;
        let mut archive = Vec::new();
        let read =
            child.stdout.take().map(|stdout| stdout.take(most_bytes + 1).read_to_end(&mut archive));
        if archive.len() as u64 > most_bytes {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "commit {commit} holds more than {} MiB, the most one package may hold",
                most_bytes / 1024 / 1024
            ));
        }
        let status = child.wait().map_err(|error| format!("git archive failed: {error}"))?;
        match read {
            Some(Ok(_)) if status.success() => Ok(archive),
            Some(Err(error)) => Err(format!("could not read git archive's output: {error}")),
            _ => Err(format!("git archive could not export commit {commit}")),
        }
    }

    /// How many commits `to` has that `from` does not, and the subjects of the newest `limit`,
    /// newest first, each after its short id: of those that changed the directory `path` when
    /// there is one, so a package shares no other package's history.
    pub(crate) fn between(
        &self,
        from: &str,
        to: &str,
        path: Option<&str>,
        limit: usize,
    ) -> Result<(usize, Vec<String>), String> {
        let range = format!("{from}..{to}");
        let within: Vec<&str> = path.map_or_else(Vec::new, |path| vec!["--", path]);
        let mut count = vec!["rev-list", "--count", &range];
        count.extend(&within);
        let count = self.git(&count)?.parse().unwrap_or(0);
        let max_count = format!("--max-count={limit}");
        let mut log = vec!["log", "--no-decorate", &max_count, "--format=%h %s", &range];
        log.extend(&within);
        let subjects = self.git(&log)?;
        Ok((count, subjects.lines().map(str::to_string).collect()))
    }

    /// Whether the directory `path` of the commit, or its root when none, holds a package's
    /// manifest.
    pub(crate) fn holds_manifest(&self, commit: &str, path: Option<&str>) -> bool {
        let manifest = match path {
            Some(path) => format!("{commit}:{path}/{MANIFEST}"),
            None => format!("{commit}:{MANIFEST}"),
        };
        self.git(&["cat-file", "-e", &manifest]).is_ok()
    }

    /// Every directory below the commit's root that holds a package's manifest, sorted: read
    /// from git's index of the tree, so a large repository is never exported to find them.
    pub(crate) fn manifest_directories(&self, commit: &str) -> Result<Vec<String>, String> {
        let output = self.run(&["ls-tree", "-r", "-z", "--name-only", commit])?;
        let suffix = format!("/{MANIFEST}");
        let mut found: Vec<String> = output
            .stdout
            .split(|byte| *byte == 0)
            .filter_map(|name| std::str::from_utf8(name).ok())
            .filter_map(|name| name.strip_suffix(suffix.as_str()))
            .map(str::to_string)
            .collect();
        found.sort();
        Ok(found)
    }

    /// The id of the tree of the directory `path` of the commit, or of its root when none: equal
    /// for two commits exactly when that directory's files are.
    pub(crate) fn tree(&self, commit: &str, path: Option<&str>) -> Result<String, String> {
        let tree = match path {
            Some(path) => format!("{commit}:{path}"),
            None => format!("{commit}^{{tree}}"),
        };
        self.git(&["rev-parse", "--verify", &tree])
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = self.run(args)?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.path).args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        // The output is read here rather than shown, so no pager; and a GIT_DIR from the
        // caller's environment would point every command at another repository.
        command.env("GIT_PAGER", "cat").env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
        if self.prompts == Prompts::Refused {
            command
                .stdin(Stdio::null())
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_SSH_COMMAND", self.ssh_in_batch_mode());
        }
        command
    }

    /// The ssh command git would run for this repository, in git's own order - the caller's
    /// `GIT_SSH_COMMAND`, then `core.sshCommand`, then `GIT_SSH`, then `ssh` - with batch mode
    /// added, so that it fails rather than asks. `GIT_SSH_COMMAND` outranks the configuration, so
    /// setting a plain `ssh` there would drop a person's key, jump host or wrapper.
    fn ssh_in_batch_mode(&self) -> String {
        let named = |variable: &str| std::env::var(variable).ok().filter(|value| !value.is_empty());
        let ssh = named("GIT_SSH_COMMAND")
            .or_else(|| self.configured_ssh())
            .or_else(|| {
                named("GIT_SSH").map(|program| muster_adapters::install::shell_word(&program))
            })
            .unwrap_or_else(|| "ssh".to_string());
        format!("{ssh} -o BatchMode=yes")
    }

    /// `core.sshCommand` as git reads it for this repository, its own configuration over the
    /// person's.
    fn configured_ssh(&self) -> Option<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.path)
            .args(["config", "--get", "core.sshCommand"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let configured = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (output.status.success() && !configured.is_empty()).then_some(configured)
    }

    fn run(&self, args: &[&str]) -> Result<Output, String> {
        let output = self.command(args).output().map_err(|error| {
            format!("could not run git ({error}); muster pkg needs git on the PATH")
        })?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(if said.is_empty() { format!("git {} failed", args[0]) } else { said });
        }
        Ok(output)
    }
}

/// How git names the directory `path` of a commit, or the commit itself when none.
fn tree_of(commit: &str, path: Option<&str>) -> String {
    match path {
        Some(path) => format!("{commit}:{path}"),
        None => commit.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_that_reads_as_an_option_runs_nothing() {
        let scratch =
            std::env::temp_dir().join(format!("muster-git-option-{}", std::process::id()));
        let marker = scratch.join("marker");
        let repo = Repo::open(&scratch.join("repo"), Prompts::Refused, None).unwrap();
        let source = format!("--upload-pack=touch {}", marker.display());
        let fetched = repo.fetch_branch(&source, None);
        let ensured = repo.ensure_commit(&source, &"a".repeat(40));
        let ran = marker.exists();
        let _ = std::fs::remove_dir_all(&scratch);
        assert!(!ran, "git ran the source as a command");
        assert!(fetched.is_err() && ensured.is_err(), "{fetched:?} {ensured:?}");
    }
    /// An update nobody can answer keeps the ssh command the person configured for git, with
    /// batch mode added, rather than replacing it with a plain `ssh`: their key, jump host or
    /// wrapper is what reaches their private package.
    #[test]
    fn a_refused_prompt_runs_the_configured_ssh_command_in_batch_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch =
            std::env::temp_dir().join(format!("muster-git-ssh-command-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        let said = scratch.join("ssh-arguments");
        let ssh = scratch.join("my-ssh");
        std::fs::write(&ssh, format!("#!/bin/sh\necho \"$@\" >'{}'\nexit 1\n", said.display()))
            .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = Repo::open(&scratch.join("repo"), Prompts::Refused, None).unwrap();
        repo.git(&["config", "core.sshCommand", &format!("{} -i my-key", ssh.display())]).unwrap();

        let fetched = repo.fetch_branch("ssh://git@example.invalid/widgets.git", None);
        let arguments = std::fs::read_to_string(&said).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&scratch);
        assert!(fetched.is_err(), "{fetched:?}");
        assert!(arguments.starts_with("-i my-key -o BatchMode=yes"), "ssh ran with: {arguments}");
    }
}
