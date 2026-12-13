use std::io::Write;
use std::process::{Command, Stdio};

use crate::tunnel::{Forward, MasterIdentity, change_forward, control_identity, master_answers};

/// The machine at the other end of a master somebody is already holding open.
///
/// Everything here rides that connection with `-S`, so nothing pays a handshake. The master
/// belongs to a [`crate::Tunnel`]; this is a handle to the far machine rather than to the
/// connection, and it is a plain value so that a caller can keep one without keeping the
/// tunnel borrowed.
///
/// Transport only, like the rest of this crate. What gets copied over there and what gets run
/// is the caller's vocabulary, not this one's.
#[derive(Debug, Clone)]
pub struct Remote {
    host: String,
    /// The `[[daemon]]` block's own ssh options, which say how to reach this host when the
    /// master is not there to ride and ssh connects on its own.
    options: Vec<String>,
    control_path: String,
    only_master: bool,
}

/// What the far machine says it is, in `uname`'s words.
///
/// Left in `uname`'s spelling rather than mapped to anything, because what the pair means is
/// the caller's question - a release asset name here, and something else to whoever asks next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub system: String,
    pub machine: String,
}

impl Platform {
    /// What `uname -sm` printed, as a system and a machine; `None` when it is not two words.
    pub fn from_uname(said: &str) -> Option<Platform> {
        let (system, machine) = said.trim().split_once(' ')?;
        Some(Platform { system: system.trim().to_string(), machine: machine.trim().to_string() })
    }
}

impl Remote {
    /// The far end of the master this forward opens.
    pub fn of(forward: &Forward) -> Remote {
        Remote {
            host: forward.host.clone(),
            options: forward.options.clone(),
            control_path: forward.control_path.clone(),
            only_master: false,
        }
    }

    pub fn at_master(control_path: String) -> Self {
        Self {
            host: "muster-transfer".into(),
            options: Vec::new(),
            control_path,
            only_master: true,
        }
    }

    pub fn sftp_batch(&self) -> Command {
        let mut command = crate::sealed_command("sftp");
        command
            .args(["-q", "-b", "-", "-F", "/dev/null"])
            .args(MASTER_ONLY)
            .arg("-o")
            .arg(format!("ControlPath={}", self.control_path))
            .args(["--", &self.host]);
        command
    }

    #[must_use]
    pub fn only_master(mut self) -> Remote {
        self.only_master = true;
        self
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether the master this rides is up, which is whether the connection reaches the far
    /// machine at all: a master exits once its connection stops answering.
    ///
    /// Worth asking before anything here is run, when the answer matters. With the master
    /// gone, a command does not fail - ssh connects on its own instead - so a command run to
    /// learn whether the far machine is there says yes or no about a different connection.
    pub fn master_answers(&self) -> bool {
        master_answers(&self.host, &self.control_path)
    }

    pub fn master_identity(&self) -> Option<MasterIdentity> {
        control_identity(&self.control_path)
    }

    pub fn change_forward(
        &self,
        reverse: bool,
        adding: bool,
        endpoints: &str,
    ) -> Result<(), String> {
        change_forward(&self.host, &self.control_path, reverse, adding, endpoints)
    }

    /// An ssh to the far machine that still needs the command to run there.
    pub(crate) fn command(&self) -> Command {
        let mut command = crate::sealed_command("ssh");
        command.args(if self.only_master {
            master_client_arguments(&self.host, &self.control_path)
        } else {
            client_arguments(&self.host, &self.options, &self.control_path)
        });
        command
    }

    /// Runs one command over the master and hands back what it printed.
    ///
    /// The arguments are joined with spaces by ssh and parsed again by the far shell, so
    /// anything that could hold a space or a quote has to arrive already quoted - see
    /// [`quoted`]. That is a property of ssh rather than a choice here, and it is why this
    /// takes an argument vector it does not itself quote: a caller building a path knows
    /// whether it came from a person.
    pub fn run(&self, argv: &[&str]) -> Result<String, String> {
        self.run_on(argv, &[])
    }

    /// The same, with bytes on the command's standard input.
    fn run_on(&self, argv: &[&str], input: &[u8]) -> Result<String, String> {
        let mut child = self
            .command()
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                format!(
                    "could not run ssh to reach {} ({error}). Check that ssh is on PATH.",
                    self.host
                )
            })?;
        // Taken rather than borrowed, so the pipe is closed before the output is waited on. A
        // command reading its input would otherwise wait for an end that never comes, and this
        // would wait for it - each holding the other still.
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("ssh to {} would not take an input pipe", self.host))?;
        silence_sigpipe(&stdin);
        let written = stdin.write_all(input).and_then(|()| stdin.flush());
        drop(stdin);

        let output = child
            .wait_with_output()
            .map_err(|error| format!("ssh to {} would not finish ({error})", self.host))?;
        written.map_err(|error| {
            format!(
                "ssh to {} stopped taking input part-way through ({error}), so whatever was \
                 being sent arrived truncated. Its own message: {}",
                self.host,
                String::from_utf8_lossy(&output.stderr).trim(),
            )
        })?;
        if !output.status.success() {
            return Err(format!(
                "`{}` on {} failed ({}). Its own message: {}",
                argv.join(" "),
                self.host,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Runs a shell script over there.
    ///
    /// The script is quoted here, so a caller writes it as it would type it - but the paths
    /// *inside* it still need [`quoted`] of their own, because the far shell parses them once
    /// this outer layer is stripped.
    pub fn shell(&self, script: &str) -> Result<String, String> {
        self.shell_on(script, &[])
    }

    /// The same, with bytes on the script's standard input.
    pub fn shell_on(&self, script: &str, input: &[u8]) -> Result<String, String> {
        self.run_on(&["sh", "-c", &quoted(script)], input)
    }

    /// Puts these bytes at this path over there, and makes them executable if asked.
    ///
    /// Through a staged sibling and a rename, for the same reason the daemon's config file is
    /// written that way here: a copy that is interrupted half-way leaves a truncated file, and
    /// a truncated daemon is a machine that looks installed and will not start. The rename is
    /// the step that makes the path appear complete or not at all.
    ///
    /// `path` must be absolute. A tilde would need the far shell to expand it, which is exactly
    /// what the quoting below prevents - callers resolve it from the environment they already
    /// asked the far end for.
    pub fn place(&self, path: &str, bytes: &[u8], mode: &str) -> Result<(), String> {
        let directory = path.rsplit_once('/').map_or(".", |(parent, _)| parent);
        let staged = format!("{path}.placing");
        let script = format!(
            "mkdir -p {} && cat > {} && chmod {mode} {} && mv -f {} {}",
            quoted(directory),
            quoted(&staged),
            quoted(&staged),
            quoted(&staged),
            quoted(path),
        );
        self.shell_on(&script, bytes).map(|_| ())
    }

    /// What the far machine is, so a caller can work out what to send it.
    pub fn platform(&self) -> Result<Platform, String> {
        let answer = self.run(&["uname", "-sm"])?;
        Platform::from_uname(&answer).ok_or_else(|| {
            format!(
                "{} answered `uname -sm` with {:?}, which is not a system and a machine. There \
                 is no way to tell what binary that host would run.",
                self.host,
                answer.trim(),
            )
        })
    }
}

/// What an ssh riding a master is told, up to and including the host.
///
/// Shared by everything that runs a command over a master rather than asking it a `-O`
/// question, so that what makes such a client safe to run at Muster's control path is said
/// once.
///
/// The path is Muster's, and only the `-M` process Muster spawned may hold it. Left to a
/// personal config's `ControlMaster auto`, a client that found nothing answering there became
/// the master itself - with no forward, persisting ten minutes past its command - and the
/// supervisor's `-O check` called that tunnel healthy for 40 and then 75 minutes while every
/// request to the daemon was refused (kan a_2NnC4pyPm). `-O` requests need no pin: they are
/// only ever a client.
///
/// With the master gone the client connects by itself, so it is also told what the master was:
/// the `[[daemon]]` block's own options, and a connect timeout after them so that one named there
/// wins. Without them it reached a host the config said to reach some other way, and waited out
/// the operating system's TCP timeout on one that was not answering.
pub(crate) fn client_arguments(host: &str, options: &[String], control_path: &str) -> Vec<String> {
    let mut arguments: Vec<String> = [
        "-S",
        control_path,
        "-o",
        "BatchMode=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPersist=no",
    ]
    .map(str::to_string)
    .to_vec();
    arguments.extend(options.iter().cloned());
    arguments.extend(["-o".to_string(), "ConnectTimeout=15".to_string()]);
    arguments.push(host.to_string());
    arguments
}

pub(crate) fn master_client_arguments(host: &str, control_path: &str) -> Vec<String> {
    ["-F", "/dev/null", "-S", control_path]
        .into_iter()
        .chain(MASTER_ONLY)
        .chain([host])
        .map(str::to_string)
        .collect()
}

const MASTER_ONLY: [&str; 6] =
    ["-o", "BatchMode=yes", "-o", "ControlMaster=no", "-o", "ProxyCommand=false"];

/// One shell word, whatever is in it.
///
/// Needed twice over for anything sent through [`Remote::run`]: ssh hands the far shell a
/// command line rather than an argument vector, so a script arrives having been parsed once,
/// and the paths inside it are parsed a second time when the script runs.
///
/// Single quotes because they are the only quoting a POSIX shell does not look inside. A quote
/// within the text ends the run, escapes itself outside it, and opens a new one, which is the
/// `'\''` below.
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Makes a write to an ssh that has exited fail with `EPIPE` rather than raise SIGPIPE, which would
/// end the app: it loads this crate into a Swift process, which does not ignore the signal as a Rust
/// binary does. Every other program using this crate is a Rust binary, so Linux needs nothing.
pub(crate) fn silence_sigpipe(pipe: &std::process::ChildStdin) {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // From <sys/fcntl.h>: the libc crate has it only from 0.2.191.
        const F_SETNOSIGPIPE: libc::c_int = 73;
        // SAFETY: the fd is owned by `pipe` and outlives the call, which takes an int.
        unsafe { libc::fcntl(pipe.as_raw_fd(), F_SETNOSIGPIPE, 1) };
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = pipe;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_over_the_master_can_never_become_one() {
        // `ControlMaster auto` in a personal ssh config makes any client that finds nothing
        // answering its `-S` path the master for it. This path is Muster's, so such a client
        // would own it with no forward and persist past its command, and `-O check` would call
        // that tunnel healthy while every request to the daemon was refused (kan a_2NnC4pyPm).
        // ssh takes the first value it is given, so both pins have to come before the host.
        let told = client_arguments("dev@devenv", &[], "/tmp/m.ctl");
        let host = told.iter().position(|word| word == "dev@devenv").expect("the host is there");
        for pin in ["ControlMaster=no", "ControlPersist=no"] {
            let at = told.iter().position(|word| word == pin);
            assert!(
                at.is_some_and(|at| at < host && told[at - 1] == "-o"),
                "{pin} is not pinned ahead of the host, so a personal config decides it: {told:?}"
            );
        }
    }

    #[test]
    fn a_command_with_no_master_reaches_the_host_as_the_config_says() {
        // With the master gone ssh connects by itself, so it needs what the master was told,
        // and a timeout: the config's own come first so that a ConnectTimeout named there wins.
        let options = ["-p".to_string(), "2222".to_string()];
        let told = client_arguments("dev@devenv", &options, "/tmp/m.ctl");
        let at = |word: &str| told.iter().position(|said| said == word);
        let host = at("dev@devenv").expect("the host is there");
        let port = at("2222").expect("the config's options are there");
        let timeout = at("ConnectTimeout=15").expect("a connect timeout is there");
        assert!(told[port - 1] == "-p" && port < timeout && timeout < host, "{told:?}");
        assert_eq!(host, told.len() - 1, "nothing follows the host but the command: {told:?}");
    }

    #[test]
    fn no_master_at_the_control_path_does_not_answer() {
        // Asked of the control socket alone, so this reaches no network.
        let remote = Remote {
            host: "nowhere.invalid".to_string(),
            options: Vec::new(),
            control_path: "/tmp/muster-test-no-such-master.ctl".to_string(),
            only_master: false,
        };
        assert!(!remote.master_answers());
    }

    #[test]
    fn a_plain_word_is_quoted_whole() {
        assert_eq!(quoted("/home/dev/.muster"), "'/home/dev/.muster'");
    }

    #[test]
    fn a_space_survives_because_the_quotes_do() {
        assert_eq!(quoted("/home/a b/x"), "'/home/a b/x'");
    }

    #[test]
    fn a_quote_closes_and_reopens_rather_than_escaping() {
        assert_eq!(quoted("it's"), r"'it'\''s'");
    }

    #[test]
    fn quoting_a_quoted_script_survives_the_second_parse() {
        // What ssh actually sends: the script has already been quoted once for the shell that
        // runs it, and is quoted again for the shell that reads the command line.
        let script = format!("cat > {}", quoted("/tmp/x"));
        assert_eq!(quoted(&script), r"'cat > '\''/tmp/x'\'''");
    }

    /// Read back rather than written to: a Rust test binary ignores SIGPIPE, so a write here
    /// would fail politely either way.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_write_to_an_ssh_that_has_gone_raises_no_signal() {
        use std::os::fd::AsRawFd;
        const F_GETNOSIGPIPE: libc::c_int = 74;
        let mut child = Command::new("/usr/bin/true").stdin(Stdio::piped()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        silence_sigpipe(&stdin);
        // SAFETY: the fd is owned by `stdin`, and this command takes no argument.
        let silenced = unsafe { libc::fcntl(stdin.as_raw_fd(), F_GETNOSIGPIPE) };
        child.wait().unwrap();
        assert_eq!(silenced, 1);
    }
}
