//! Which agent a pane's foreground is running.
//!
//! Ported from herdr v0.8.0 `src/detect/mod.rs` (identification) and `src/pane.rs` (the order
//! a probe asks its questions in; Apache-2.0), and changed: names resolve through the loaded
//! manifests rather than a compiled table, a package path is manifest data (`script_paths`)
//! rather than code, and Windows' `cmd` and PowerShell argument unwrapping is gone with
//! Windows.
//!
//! Most agents are not the process the kernel names. They are a script under `node`, `bun` or
//! `python`, a shell script, a Nix wrapper called `.codex-wrapped`, or a runtime that renamed
//! itself. So a process's name is only where the search starts: runtimes are unwrapped to the
//! script they run, argv[0] is consulted, and a symlink is followed to what it points at.

use std::path::Path;

use crate::process::{Job, Process, Processes};
use crate::{Agent, Manifests, Server};

/// What a probe of a pane's foreground found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The group the probe looked at.
    pub group: Option<u32>,
    /// The pane's own shell is in the foreground: whatever ran has returned to it.
    pub shell_in_foreground: bool,
    pub agent: Option<Agent>,
    /// The process the agent was found as, by its name or its hint.
    pub pid: Option<u32>,
    /// The name the agent was recognised by, for a log line.
    pub process_name: Option<String>,
}

/// Probes a pane's foreground group. A `ZENO_AGENT` hint on the leader beats its name; the
/// leader's name beats the other members' hints; those beat the best-scoring member's name.
/// The leader alone is asked first because that is one process to read, not all of them.
pub fn probe(
    shell: u32,
    group: Option<u32>,
    processes: &impl Processes,
    manifests: &Manifests,
) -> Probe {
    let hint = |process: &Process| {
        let agent = manifests.agent_named(&processes.agent_hint(process.pid)?)?;
        // A helper inherits the hint its agent was started with.
        (!is_helper_of(process, &agent, manifests)).then_some(agent)
    };
    // Known by its hint, since a variant's manifest can name a helper where its base's, by whose name
    // the process would be found, does not.
    let is_helper = |process: &Process| {
        manifests.agent_named(&normalized_process_name(process, manifests)).is_some()
            && processes
                .agent_hint(process.pid)
                .and_then(|name| manifests.agent_named(&name))
                .is_some_and(|agent| is_helper_of(process, &agent, manifests))
    };
    let is_shell = |job: &Job| {
        job.processes.iter().any(|process| {
            process.pid == shell
                && identify_process(process, manifests).is_none()
                && (has_shell_name(process) || hint(process).is_none())
        })
    };
    let found = |job: &Job, agent: Agent, pid: u32, process_name: String| Probe {
        group: Some(job.group),
        shell_in_foreground: is_shell(job),
        agent: Some(agent),
        pid: Some(pid),
        process_name: Some(process_name),
    };
    let hinted = |job: &Job, agent: Agent, pid: u32| {
        let name = agent.id().to_string();
        found(job, agent, pid, name)
    };

    let Some(group) = group else {
        return Probe {
            group: None,
            shell_in_foreground: false,
            agent: None,
            pid: None,
            process_name: None,
        };
    };

    if let Some(job) = processes.leader(group) {
        if let Some(agent) = job.leader().and_then(hint) {
            return hinted(&job, agent, job.group);
        }
        if !job.leader().is_some_and(is_helper)
            && let Some((agent, name)) = identify_in_job(&job, manifests)
        {
            return found(&job, agent, job.group, name);
        }
    }

    let Some(mut job) = processes.job(shell, group) else {
        return Probe {
            group: Some(group),
            shell_in_foreground: false,
            agent: None,
            pid: None,
            process_name: None,
        };
    };
    let started_by_helper = started_by(&job, is_helper);
    job.processes.retain(|process| !is_helper(process));
    if let Some(agent) = job.leader().and_then(hint) {
        return hinted(&job, agent, job.group);
    }
    let leader_alone =
        job.leader().map(|leader| Job { group: job.group, processes: vec![leader.clone()] });
    if let Some((agent, name)) = leader_alone.and_then(|leader| identify_in_job(&leader, manifests))
    {
        return found(&job, agent, job.group, name);
    }
    if let Some((agent, pid)) =
        job.processes.iter().filter(|process| process.pid != job.group).find_map(|process| {
            let agent = hint(process)?;
            // The hint says what started the helper, not what the helper started.
            if started_by_helper.contains(&process.pid)
                && identify_process(process, manifests).is_none()
            {
                return None;
            }
            // Everything an agent starts inherits its hint, so a process not named for the agent
            // gives way to a hinted parent. A hint put on a launcher therefore makes the launcher
            // the agent, unless what it started is named for the agent.
            let agent_process = topmost(&job, process, |child, parent| {
                hint(parent).as_ref() == Some(&agent)
                    && (runs_the_same(child, parent)
                        || !identify_process(child, manifests)
                            .is_some_and(|named| manifests.speaks_for(&agent, named.id())))
            });
            Some((agent, agent_process.pid))
        })
    {
        return hinted(&job, agent, pid);
    }
    let identified = identify_in_job(&job, manifests);
    let pid = identified
        .as_ref()
        .and_then(|(agent, _)| process_of(&job, agent, manifests))
        .map(|process| process.pid);
    Probe {
        group: Some(job.group),
        shell_in_foreground: is_shell(&job),
        agent: identified.as_ref().map(|(agent, _)| agent.clone()),
        pid,
        process_name: identified.map(|(_, name)| name),
    }
}

/// The agent in a job: its leader if the leader is one, otherwise the member whose name says
/// so most directly - a name found by unwrapping outranks a plain one, and a plain one
/// outranks a runtime or shell that merely happens to be called like an agent.
pub fn identify_in_job(job: &Job, manifests: &Manifests) -> Option<(Agent, String)> {
    if let Some(leader) = job.leader() {
        let candidate = normalized_process_name(leader, manifests);
        if let Some(agent) = named_agent(leader, &candidate, manifests) {
            return Some((agent, candidate));
        }
    }

    let mut best: Option<(u8, Agent, String)> = None;
    for process in &job.processes {
        let candidate = normalized_process_name(process, manifests);
        let Some(agent) = named_agent(process, &candidate, manifests) else {
            continue;
        };
        let score = process_priority(process, &candidate);
        match &best {
            Some((best_score, _, _)) if *best_score >= score => {}
            _ => best = Some((score, agent, candidate)),
        }
    }
    best.map(|(_, agent, name)| (agent, name))
}

/// The agent one process is, by the names detection reads a foreground by: none for a shell, a
/// hook, an agent's helper or server, or anything else no manifest names.
pub fn identify_process(process: &Process, manifests: &Manifests) -> Option<Agent> {
    named_agent(process, &normalized_process_name(process, manifests), manifests)
}

/// The agent whose binary `process` is, serving sessions other than its own, as Codex's shared
/// app-server does - with the manifest's account of it - or None for any other process.
pub fn server_of(process: &Process, manifests: &Manifests) -> Option<(Agent, Server)> {
    let agent = manifests.agent_named(&normalized_process_name(process, manifests))?;
    let server = serving(process, &agent, manifests)?.clone();
    Some((agent, server))
}

fn serving<'m>(process: &Process, agent: &Agent, manifests: &'m Manifests) -> Option<&'m Server> {
    let server = manifests.server(agent)?;
    let subcommand = arguments_after_agent(process, agent, manifests)?.first()?;
    (*subcommand == server.subcommand).then_some(server)
}

/// What `process` was told after the word that names `agent`: `["--model", "opus"]` for `claude
/// --model opus`, and the same for `node .../claude/cli.js --model opus`. Everything after its
/// first word when no word names it.
fn arguments_after_agent<'p>(
    process: &'p Process,
    agent: &Agent,
    manifests: &Manifests,
) -> Option<&'p [String]> {
    let argv = process.argv.as_deref()?;
    let names_it = |token: &str| {
        agent_name_from_path_token(token, manifests)
            .and_then(|name| manifests.agent_named(&name))
            .is_some_and(|named| named == *agent)
    };
    let at = argv.iter().position(|word| names_it(word)).unwrap_or(0);
    argv.get(at + 1..)
}

/// Whether `process` is one of `agent`'s helpers, told by its first argument: the binary of the
/// agent, or of the harness it is a variant of, started with one of the agent's `own_arguments`.
fn is_helper_of(process: &Process, agent: &Agent, manifests: &Manifests) -> bool {
    let named = manifests.agent_named(&normalized_process_name(process, manifests));
    [Some(agent), named.as_ref()].into_iter().flatten().any(|name| {
        arguments_after_agent(process, name, manifests)
            .and_then(<[String]>::first)
            .is_some_and(|first| manifests.is_own_argument(agent, first))
    })
}

/// `job` without `agent`'s helpers, which a variant's manifest can name where its base's, by whose
/// name the process is found, does not.
pub fn without_helpers(mut job: Job, agent: &Agent, manifests: &Manifests) -> Job {
    job.processes.retain(|process| !is_helper_of(process, agent, manifests));
    job
}

/// Whether the job runs one of `agent`'s helpers and no agent, the helper having been given
/// `session` as an agent resuming it is: what a resume recorded from a helper's command line starts
/// in the agent's place. A helper the harness started itself is given no session.
pub fn helper_resumed(job: &Job, agent: &Agent, session: &str, manifests: &Manifests) -> bool {
    identify_in_job(&without_helpers(job.clone(), agent, manifests), manifests).is_none()
        && job.processes.iter().any(|process| {
            is_helper_of(process, agent, manifests)
                && process.argv.iter().flatten().any(|word| word == session)
        })
}

/// The agent `name` means for `process`, unless the process is one of that agent's helpers - its
/// own binary run under another argv[0] for work that is not a session, as Codex runs its sandbox
/// on Linux, in a process group of its own, or with an argument that says so - or its server.
fn named_agent(process: &Process, name: &str, manifests: &Manifests) -> Option<Agent> {
    let agent = manifests.agent_named(name)?;
    let program = process
        .argv0
        .as_deref()
        .or_else(|| process.argv.as_deref()?.first().map(String::as_str))
        .map(path_basename);
    match program {
        Some(program) if manifests.is_own_process(&agent, program) => None,
        _ if serving(process, &agent, manifests).is_some() => None,
        _ if is_helper_of(process, &agent, manifests) => None,
        _ => Some(agent),
    }
}

/// The agent in a job and the arguments its process was started with, after the word that names
/// it: `["--model", "opus"]` for `claude --model opus`, and the same for `node .../claude/cli.js
/// --model opus`, whose runtime and script are how it was run rather than what it was told.
///
/// None when no process is an agent, or the kernel would not give the agent's arguments.
pub fn agent_arguments(job: &Job, manifests: &Manifests) -> Option<(Agent, Vec<String>)> {
    let (agent, process) = agent_process(job, manifests)?;
    let arguments = arguments_after_agent(process, &agent, manifests)?.to_vec();
    Some((agent, arguments))
}

/// The agent in a job and the process that is it: the leader when it is the agent, else the
/// first member that is. None when no process is an agent.
pub fn agent_process<'job>(
    job: &'job Job,
    manifests: &Manifests,
) -> Option<(Agent, &'job Process)> {
    let (agent, _) = identify_in_job(job, manifests)?;
    let process = process_of(job, &agent, manifests)?;
    Some((agent, process))
}

fn process_of<'job>(job: &'job Job, agent: &Agent, manifests: &Manifests) -> Option<&'job Process> {
    let found = job
        .leader()
        .into_iter()
        .chain(&job.processes)
        .find(|process| identify_process(process, manifests).as_ref() == Some(agent))?;
    Some(topmost(job, found, runs_the_same))
}

/// Whether `child` has run no program of its own since `parent` forked it. Until it runs one, a
/// process has its parent's name and arguments, so an agent that has just forked to run a tool is
/// in its job twice, and macOS lists the newer first.
fn runs_the_same(child: &Process, parent: &Process) -> bool {
    (&parent.name, &parent.argv0, &parent.argv) == (&child.name, &child.argv0, &child.argv)
}

/// The furthest process up from `found` that `steps_up(child, parent)` allows, one parent at a
/// time, and `found` itself when it allows none.
///
/// Told by the parent rather than by the lowest pid, because Codex runs as node and then its own
/// binary, both named as it, and it is the second that is the agent. Never the job's leader, which
/// is the pane's shell if that is in the job at all, and which was looked at first.
fn topmost<'job>(
    job: &'job Job,
    found: &'job Process,
    steps_up: impl Fn(&Process, &Process) -> bool,
) -> &'job Process {
    let mut process = found;
    // Each was read at a moment of its own, so a pid reused between two can make a loop.
    for _ in 0..job.processes.len() {
        let Some(parent) = job.processes.iter().find(|parent| {
            Some(parent.pid) == process.parent
                && parent.pid != job.group
                && steps_up(process, parent)
        }) else {
            break;
        };
        process = parent;
    }
    process
}

/// The members of `job` below one that `is_starter` holds of, at any depth.
fn started_by(job: &Job, is_starter: impl Fn(&Process) -> bool) -> Vec<u32> {
    let mut below = Vec::new();
    let mut parents: Vec<u32> =
        job.processes.iter().filter(|process| is_starter(process)).map(|it| it.pid).collect();
    while let Some(parent) = parents.pop() {
        for child in job.processes.iter().filter(|child| child.parent == Some(parent)) {
            if !below.contains(&child.pid) {
                below.push(child.pid);
                parents.push(child.pid);
            }
        }
    }
    below
}

/// The path the job's agent was started from, when its first word is one and names the agent
/// itself: `~/.claude/local/claude`, which an alias runs and `PATH` does not hold. None for an
/// agent started by its bare name, or through a runtime or a wrapper script.
pub fn agent_program(job: &Job, manifests: &Manifests) -> Option<String> {
    let (agent, process) = agent_process(job, manifests)?;
    let first = process.argv.as_deref()?.first()?;
    let names_it = agent_name_from_path_token(first, manifests)
        .and_then(|name| manifests.agent_named(&name))
        .is_some_and(|named| named == agent);
    (first.contains('/') && names_it).then(|| first.clone())
}

/// The name a process should be looked up by.
fn normalized_process_name(process: &Process, manifests: &Manifests) -> String {
    let effective = process.argv0.as_deref().unwrap_or(&process.name);
    let lower = effective.to_lowercase();

    if is_generic_runtime_or_shell(&lower)
        && let Some(wrapped) = wrapped_agent_name(&lower, process.argv.as_deref(), manifests)
    {
        return wrapped;
    }
    if manifests.agent_named(effective).is_some() {
        return effective.to_string();
    }
    let argv0 = process.argv.as_deref().and_then(<[String]>::first);
    if let Some(wrapped) = argv0
        .and_then(|argv0| agent_name_from_path_token(argv0, manifests))
        // The whole command line, split on spaces: a runtime that set its title to
        // "codex --model x" has one argv[0] with spaces in it.
        .or_else(|| {
            let cmdline = process.argv.as_deref()?.join(" ");
            agent_name_from_path_token(cmdline.split_whitespace().next()?, manifests)
        })
    {
        return wrapped;
    }
    effective.to_string()
}

fn wrapped_agent_name(
    runtime: &str,
    argv: Option<&[String]>,
    manifests: &Manifests,
) -> Option<String> {
    let argv = argv?;
    match crate::manifests::lookup_name(path_basename(runtime)).as_str() {
        "node" | "bun" => {
            script_arg_agent_name(argv, &["-e", "--eval", "-p", "--print"], &[], manifests)
        }
        "python" | "python3" => script_arg_agent_name(argv, &["-c"], &["-m"], manifests),
        "sh" | "bash" | "dash" | "zsh" | "fish" => {
            script_arg_agent_name(argv, &["-c"], &[], manifests)
        }
        _ => None,
    }
}

/// The script a runtime was asked to run, if it was asked to run a script: code passed on the
/// command line (`-e`, `-c`) or a module (`-m`) is not an agent however it is named.
fn script_arg_agent_name(
    argv: &[String],
    eval_flags: &[&str],
    module_flags: &[&str],
    manifests: &Manifests,
) -> Option<String> {
    let mut rest = argv.iter().skip(1);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            return rest.next().and_then(|token| agent_name_from_path_token(token, manifests));
        }
        if flag_matches(arg, eval_flags) || flag_matches(arg, module_flags) {
            return None;
        }
        if arg.starts_with('-') {
            if option_takes_value(arg) {
                let _ = rest.next();
            }
            continue;
        }
        return agent_name_from_path_token(arg, manifests);
    }
    None
}

fn flag_matches(arg: &str, flags: &[&str]) -> bool {
    flags
        .iter()
        .any(|flag| arg == *flag || short_flag_payload(arg, flag) || long_flag_value(arg, flag))
}

/// `-e'code'`: a short flag with its value attached.
fn short_flag_payload(arg: &str, flag: &str) -> bool {
    flag.starts_with('-')
        && !flag.starts_with("--")
        && arg.starts_with(flag)
        && arg.len() > flag.len()
}

/// `--eval=code`.
fn long_flag_value(arg: &str, flag: &str) -> bool {
    flag.starts_with("--") && arg.strip_prefix(flag).is_some_and(|rest| rest.starts_with('='))
}

fn option_takes_value(arg: &str) -> bool {
    matches!(
        arg,
        "-r" | "--require"
            | "--loader"
            | "--import"
            | "--experimental-loader"
            | "--inspect-port"
            | "-W"
            | "-X"
            | "-S"
            | "-L"
            | "-o"
    )
}

fn agent_name_from_path_token(token: &str, manifests: &Manifests) -> Option<String> {
    let trimmed = token.trim_matches(|c| matches!(c, '"' | '\''));
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let agent = manifests
        .agent_named(path_basename(trimmed))
        .or_else(|| manifests.agent_for_script_path(trimmed))
        .or_else(|| resolved_agent(trimmed, manifests))?;
    Some(agent.id().to_string())
}

/// Follows a path of two or more components to what it really is: `agent` symlinked to
/// `claude` is Claude Code.
fn resolved_agent(token: &str, manifests: &Manifests) -> Option<Agent> {
    let path = Path::new(token);
    if path.components().count() < 2 {
        return None;
    }
    let resolved = std::fs::canonicalize(path).ok()?;
    manifests.agent_named(resolved.file_name()?.to_str()?)
}

fn path_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|component| !component.is_empty()).unwrap_or(path)
}

fn process_priority(process: &Process, normalized_name: &str) -> u8 {
    let lower = normalized_name.to_lowercase();
    if lower != process.name.to_lowercase() {
        3
    } else if !is_generic_runtime_or_shell(&lower) {
        2
    } else {
        1
    }
}

/// Whether a name `process` goes by is a shell's. Linux names a script's process for the script, so
/// the shell running it is only in argv[0].
fn has_shell_name(process: &Process) -> bool {
    let argv0 = process.argv.as_deref().and_then(<[String]>::first);
    let names = [Some(&process.name), process.argv0.as_ref(), argv0];
    names.into_iter().flatten().any(|name| {
        matches!(
            path_basename(name).trim_start_matches('-'),
            "sh" | "ash"
                | "bash"
                | "dash"
                | "zsh"
                | "fish"
                | "ksh"
                | "ksh93"
                | "mksh"
                | "oksh"
                | "yash"
                | "rbash"
                | "csh"
                | "tcsh"
                | "nu"
                | "elvish"
                | "xonsh"
                | "pwsh"
        )
    })
}

fn is_generic_runtime_or_shell(name: &str) -> bool {
    matches!(
        crate::manifests::lookup_name(path_basename(name)).as_str(),
        "sh" | "bash" | "dash" | "zsh" | "fish" | "tmux" | "node" | "bun" | "python" | "python3"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Wrapped {
        members: Vec<Process>,
        hinted: Vec<u32>,
        hint: &'static str,
    }

    impl Processes for Wrapped {
        fn leader(&self, group: u32) -> Option<Job> {
            let leader = self.members.iter().find(|process| process.pid == group)?.clone();
            Some(Job { group, processes: vec![leader] })
        }

        fn job(&self, _shell: u32, group: u32) -> Option<Job> {
            Some(Job { group, processes: self.members.clone() })
        }

        fn agent_hint(&self, pid: u32) -> Option<String> {
            self.hinted.contains(&pid).then(|| self.hint.to_string())
        }
    }

    /// Codex re-runs its own binary as its Linux sandbox, so the kernel names the helper `codex`
    /// and only its argv[0] says otherwise; macOS reports that argv[0] apart, as a basename.
    #[test]
    fn an_agents_helper_is_not_the_agent() {
        let manifests = crate::manifests::shipped_in_checkout();
        let process = |name: &str, argv0: Option<&str>, argv: &[&str]| Process {
            pid: 7,
            parent: None,
            name: name.to_string(),
            argv0: argv0.map(str::to_string),
            argv: Some(argv.iter().map(|word| (*word).to_string()).collect()),
        };
        let helper = process("codex", None, &["codex-linux-sandbox", "--sandbox-policy", "{}"]);
        assert_eq!(identify_process(&helper, &manifests), None);
        let by_path = process("codex", None, &["/tmp/arg0/codex-linux-sandbox", "--", "bash"]);
        assert_eq!(identify_process(&by_path, &manifests), None);
        let on_macos = process("codex", Some("codex-execve-wrapper"), &["codex-execve-wrapper"]);
        assert_eq!(identify_process(&on_macos, &manifests), None);
        let job = Job { group: 7, processes: vec![helper] };
        assert_eq!(identify_in_job(&job, &manifests), None);

        let nested = process("codex", None, &["codex", "exec", "hi"]);
        assert_eq!(identify_process(&nested, &manifests).unwrap().id(), "codex");
        let claude = process("claude", None, &["codex-linux-sandbox"]);
        assert_eq!(
            identify_process(&claude, &manifests).unwrap().id(),
            "claude",
            "a helper is only its own agent's"
        );
    }

    /// Codex's shared app-server, as Codex 0.160.0 starts it on macOS: its own binary, copied
    /// into its home, run with the subcommand that marks it (`corpus/codex-0.160.0/app-server.txt`).
    #[test]
    fn an_agents_server_is_not_the_agent_and_says_what_it_is() {
        let manifests = crate::manifests::shipped_in_checkout();
        let server = Process {
            pid: 7,
            parent: None,
            name: "codex".to_string(),
            argv0: None,
            argv: Some(
                [
                    "/Users/me/.codex/packages/app-server-daemon/releases/0.160.0/bin/codex",
                    "app-server",
                    "--listen",
                    "unix://",
                    "--managed-daemon",
                ]
                .map(str::to_string)
                .to_vec(),
            ),
        };
        assert_eq!(identify_process(&server, &manifests), None);
        let (agent, said) = server_of(&server, &manifests).unwrap();
        assert_eq!((agent.id(), said.subcommand.as_str()), ("codex", "app-server"));
        assert!(said.remedy.contains("daemon_auto_start"), "{}", said.remedy);

        let session = Process { argv: Some(vec!["codex".to_string()]), ..server.clone() };
        assert_eq!(identify_process(&session, &manifests).unwrap().id(), "codex");
        assert_eq!(server_of(&session, &manifests), None);
        let claude = Process {
            name: "claude".to_string(),
            argv: Some(vec!["claude".to_string(), "app-server".to_string()]),
            ..server
        };
        assert_eq!(server_of(&claude, &manifests), None, "a server is only its own agent's");
    }

    /// A script with a shell's shebang is that shell running the script, and is named by the
    /// script. Debian's `/bin/sh` is dash under its own name, and so is a `#!/bin/dash` script.
    #[test]
    fn a_script_a_shell_runs_is_named_by_the_script() {
        let manifests = crate::manifests::shipped_in_checkout();
        for shell in ["sh", "bash", "dash", "zsh"] {
            let script = process(1, shell, &[&format!("/bin/{shell}"), "/home/a/bin/claude"]);
            assert_eq!(normalized_process_name(&script, &manifests), "claude", "under {shell}");
        }
    }

    /// The process a probe found its agent as is the agent's own, under a wrapper that leads
    /// the group: a renamed binary its `ZENO_AGENT` hint names, or one named for the agent.
    #[test]
    fn a_probe_says_which_process_its_agent_is() {
        let manifests = crate::manifests::shipped_in_checkout();
        let wrapper = process(10, "rad", &["rad", "/home/a/bin/start-agent"]);
        let renamed = Wrapped {
            members: vec![wrapper.clone(), process(11, "my-claude", &["my-claude"])],
            hinted: vec![11],
            hint: "claude",
        };
        let found = probe(1, Some(10), &renamed, &manifests);
        assert_eq!(
            (found.agent.map(|a| a.id().to_string()), found.pid),
            (Some("claude".into()), Some(11))
        );
        let named = Wrapped {
            members: vec![wrapper.clone(), process(12, "claude", &["claude"])],
            hinted: vec![],
            hint: "claude",
        };
        let found = probe(1, Some(10), &named, &manifests);
        assert_eq!(
            (found.agent.map(|a| a.id().to_string()), found.pid),
            (Some("claude".into()), Some(12))
        );

        let twice = |hinted| Wrapped {
            members: vec![
                forked(11, process(12, "my-claude", &["my-claude"])),
                forked(10, process(11, "my-claude", &["my-claude"])),
                wrapper.clone(),
            ],
            hinted,
            hint: "claude",
        };
        let found = probe(1, Some(10), &twice(vec![11, 12]), &manifests);
        assert_eq!(found.pid, Some(11), "the agent, not the process it forked");
        let found = probe(1, Some(10), &twice(vec![12]), &manifests);
        assert_eq!(found.pid, Some(12), "the agent, not a launcher that ran itself again as it");

        let with_tool = Wrapped {
            members: vec![
                forked(12, process(13, "rg", &["rg", "needle"])),
                forked(11, process(12, "bash", &["bash", "-c", "rg needle"])),
                forked(10, process(11, "my-claude", &["my-claude"])),
                wrapper.clone(),
            ],
            hinted: vec![11, 12, 13],
            hint: "claude",
        };
        let found = probe(1, Some(10), &with_tool, &manifests);
        assert_eq!(found.pid, Some(11), "the agent, not a tool that inherited its hint");

        let named_under_hinted = Wrapped {
            members: vec![
                forked(12, process(13, "rg", &["rg", "needle"])),
                forked(11, process(12, "claude", &["/opt/claude/bin/claude"])),
                forked(10, process(11, "node", &["node", "/opt/bin/start-agent"])),
                wrapper.clone(),
            ],
            hinted: vec![11, 12, 13],
            hint: "claude",
        };
        let found = probe(1, Some(10), &named_under_hinted, &manifests);
        assert_eq!(found.pid, Some(12), "the process named for the agent, not its launcher");
    }

    #[test]
    fn a_hinted_codex_variant_uses_the_native_binary_pid() {
        use crate::{Draft, Sources, Written};

        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        let text = "id = \"my-codex\"\nextends = \"codex\"\nmin_engine_version = 23\n";
        let (manifests, warnings) = Manifests::load_with_draft(
            &Sources { shipped: Some(&shipped), ..Sources::default() },
            Draft {
                manifest: Written::parse(text).unwrap(),
                text,
                path: Path::new("my-codex.toml"),
            },
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let processes = Wrapped {
            members: vec![
                forked(11, process(12, "codex", &["/opt/codex/bin/codex"])),
                forked(10, process(11, "node", &["node", "/opt/bin/codex"])),
                forked(1, process(10, "sh", &["sh", "/opt/bin/start-agent"])),
            ],
            hinted: vec![11, 12],
            hint: "my-codex",
        };
        let found = probe(1, Some(10), &processes, &manifests);
        assert_eq!(found.agent, Some(Agent::new("my-codex")));
        assert_eq!(found.pid, Some(12));
    }

    fn forked(parent: u32, process: Process) -> Process {
        Process { parent: Some(parent), ..process }
    }

    fn agent_pid(processes: Vec<Process>) -> Option<u32> {
        let manifests = crate::manifests::shipped_in_checkout();
        let job = Job { group: 10, processes };
        agent_process(&job, &manifests).map(|(_, process)| process.pid)
    }

    #[test]
    fn a_process_an_agent_forked_is_not_the_agent_until_it_runs_something() {
        let wrapper = process(10, "rad", &["rad", "/home/a/bin/start-agent"]);
        let claude = |pid| process(pid, "claude", &["claude", "--model", "opus"]);
        let newest_first = vec![
            forked(12, claude(13)),
            forked(11, claude(12)),
            forked(10, claude(11)),
            wrapper.clone(),
        ];
        assert_eq!(agent_pid(newest_first), Some(11));

        let binary = process(12, "codex", &["/opt/codex/bin/codex"]);
        let node = process(11, "node", &["node", "/opt/bin/codex"]);
        let codex = vec![forked(11, binary), forked(10, node), wrapper.clone()];
        assert_eq!(agent_pid(codex), Some(12), "Codex's own binary, not the node that started it");

        let loops = vec![forked(12, claude(11)), forked(11, claude(12)), wrapper];
        assert!(agent_pid(loops).is_some());
    }

    #[test]
    fn plain_shell_flags_do_not_name_a_script() {
        let manifests = crate::manifests::shipped_in_checkout();
        let argv = ["bash".to_string(), "-lc".to_string()];
        assert_eq!(wrapped_agent_name("bash", Some(&argv), &manifests), None);
    }

    #[test]
    fn a_path_token_needs_an_exact_agent_basename() {
        let manifests = crate::manifests::shipped_in_checkout();
        assert_eq!(
            agent_name_from_path_token("/nix/store/example/bin/claude-code", &manifests).as_deref(),
            Some("claude")
        );
        assert_eq!(agent_name_from_path_token("/tmp/my-codex-helper", &manifests), None);
        assert_eq!(agent_name_from_path_token("--codex", &manifests), None);
    }

    #[test]
    fn eval_flags_are_recognised_attached_and_separate() {
        assert!(flag_matches("-e", &["-e"]));
        assert!(flag_matches("-econsole.log(1)", &["-e"]));
        assert!(flag_matches("--eval=1", &["--eval"]));
        assert!(!flag_matches("--evaluate", &["--eval"]));
    }

    fn process(pid: u32, name: &str, argv: &[&str]) -> Process {
        Process {
            pid,
            parent: None,
            name: name.to_string(),
            argv0: None,
            argv: Some(argv.iter().map(ToString::to_string).collect()),
        }
    }

    /// The agent's own arguments, whether it is the job's leader, a wrapper's child, or a script
    /// a runtime runs.
    #[test]
    fn an_agents_arguments_follow_the_word_that_names_it() {
        let manifests = crate::manifests::shipped_in_checkout();
        let alone =
            Job { group: 1, processes: vec![process(1, "claude", &["claude", "--model", "opus"])] };
        assert_eq!(
            agent_arguments(&alone, &manifests),
            Some((Agent::new("claude"), vec!["--model".to_string(), "opus".to_string()]))
        );

        let wrapped = Job {
            group: 1,
            processes: vec![
                process(1, "rad", &["rad", "/bin/ct", "-m", "2"]),
                process(2, "claude", &["/opt/claude", "--model", "opus", "--effort", "high"]),
            ],
        };
        assert_eq!(
            agent_arguments(&wrapped, &manifests).map(|(_, arguments)| arguments.join(" ")),
            Some("--model opus --effort high".to_string()),
            "the wrapper's own -m 2 is not the agent's"
        );

        let scripted = Job {
            group: 1,
            processes: vec![process(
                1,
                "sh",
                &["/bin/sh", "/home/a/bin/claude", "--model", "opus"],
            )],
        };
        assert_eq!(
            agent_arguments(&scripted, &manifests).map(|(_, arguments)| arguments.join(" ")),
            Some("--model opus".to_string())
        );

        let shell = Job { group: 1, processes: vec![process(1, "zsh", &["-zsh"])] };
        assert_eq!(agent_arguments(&shell, &manifests), None);
    }

    /// macOS lists the newer process of a group first, so a helper comes before the agent that
    /// started it wherever a launcher leads the group.
    #[test]
    fn a_harnesss_binary_started_with_one_of_its_own_arguments_is_not_the_agent() {
        let manifests = crate::manifests::shipped_in_checkout();
        let child = |pid, parent, argv: &[&str]| forked(parent, process(pid, "claude", argv));
        let helper = child(3, 2, &["/opt/claude", "--computer-use-helper"]);
        let agent = child(2, 1, &["claude", "--model", "opus"]);
        let launcher = process(1, "rad", &["rad", "/bin/ct"]);
        let job = Job { group: 1, processes: vec![helper.clone(), agent, launcher.clone()] };

        let (_, found) = agent_process(&job, &manifests).expect("the agent");
        assert_eq!(found.pid, 2);
        let arguments = agent_arguments(&job, &manifests).map(|(_, arguments)| arguments);
        assert_eq!(arguments, Some(vec!["--model".to_string(), "opus".to_string()]));

        let left_alone = Job { group: 1, processes: vec![helper, launcher] };
        assert_eq!(identify_in_job(&left_alone, &manifests), None);
        let claude = Agent::new("claude");
        assert!(!helper_resumed(&left_alone, &claude, "s-1", &manifests), "given no session");

        let replayed = child(4, 1, &["claude", "--computer-use-helper", "--resume", "s-1"]);
        let replayed = Job { group: 1, processes: vec![replayed, process(1, "rad", &["rad"])] };
        assert_eq!(identify_in_job(&replayed, &manifests), None);
        assert!(helper_resumed(&replayed, &claude, "s-1", &manifests));
        assert!(!helper_resumed(&replayed, &claude, "s-2", &manifests), "another session");
    }

    /// Everything an agent starts inherits its `ZENO_AGENT`, its helpers included.
    #[test]
    fn a_hint_does_not_make_a_helper_the_agent() {
        let manifests = crate::manifests::shipped_in_checkout();
        let helper = |pid| process(pid, "claude", &["claude", "--computer-use-helper"]);
        let alone = Wrapped { members: vec![helper(10)], hinted: vec![10], hint: "claude" };
        assert_eq!(probe(1, Some(10), &alone, &manifests).agent, None);

        let beside = Wrapped {
            members: vec![
                forked(11, helper(12)),
                forked(10, process(11, "claude", &["claude"])),
                process(10, "rad", &["rad", "/home/a/bin/start-agent"]),
            ],
            hinted: vec![11, 12],
            hint: "claude",
        };
        assert_eq!(probe(1, Some(10), &beside, &manifests).pid, Some(11));
    }

    /// What a helper starts inherits the hint too, and is an agent only when named for one.
    #[test]
    fn a_hint_does_not_make_what_a_helper_started_the_agent() {
        let manifests = crate::manifests::shipped_in_checkout();
        let helper = process(10, "claude", &["claude", "--computer-use-helper"]);
        let below = |last: Process| Wrapped {
            members: vec![
                forked(11, last),
                forked(10, process(11, "sh", &["/bin/sh", "-c", "run"])),
                helper.clone(),
            ],
            hinted: vec![10, 11, 12],
            hint: "claude",
        };
        let tool = below(process(12, "screencapture", &["screencapture", "-x"]));
        assert_eq!(probe(1, Some(10), &tool, &manifests).agent, None);
        let agent = below(process(12, "claude", &["claude", "--model", "opus"]));
        assert_eq!(probe(1, Some(10), &agent, &manifests).pid, Some(12));
    }

    /// The helper runs as the base's binary, and only the variant's manifest says it is one.
    #[test]
    fn a_variants_own_arguments_name_helpers_among_its_bases_processes() {
        use crate::{Draft, Sources, Written};

        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        let text = "id = \"my-codex\"\nextends = \"codex\"\nmin_engine_version = 26\n\
                    own_arguments = [\"--indexer\"]\n";
        let (manifests, warnings) = Manifests::load_with_draft(
            &Sources { shipped: Some(&shipped), ..Sources::default() },
            Draft {
                manifest: Written::parse(text).unwrap(),
                text,
                path: Path::new("my-codex.toml"),
            },
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let members = vec![
            forked(11, process(12, "codex", &["codex", "--indexer"])),
            forked(10, process(11, "codex", &["codex", "--model", "gpt"])),
            process(10, "rad", &["rad", "/home/a/bin/start-agent"]),
        ];
        let hinted = Wrapped { members: members.clone(), hinted: vec![11, 12], hint: "my-codex" };
        assert_eq!(probe(1, Some(10), &hinted, &manifests).pid, Some(11));

        let job = Job { group: 10, processes: members };
        let job = without_helpers(job, &Agent::new("my-codex"), &manifests);
        let arguments = agent_arguments(&job, &manifests).map(|(_, arguments)| arguments.join(" "));
        assert_eq!(arguments.as_deref(), Some("--model gpt"));

        let replayed = process(12, "codex", &["codex", "--indexer", "--resume", "s-1"]);
        let alone = Wrapped { members: vec![replayed.clone()], hinted: vec![12], hint: "my-codex" };
        assert_eq!(probe(1, Some(12), &alone, &manifests).agent, None);
        let launched = Wrapped {
            members: vec![forked(10, replayed.clone()), process(10, "rad", &["rad", "/bin/ct"])],
            hinted: vec![12],
            hint: "my-codex",
        };
        assert_eq!(probe(1, Some(10), &launched, &manifests).agent, None);
        let job = Job { group: 12, processes: vec![replayed] };
        assert!(helper_resumed(&job, &Agent::new("my-codex"), "s-1", &manifests));
    }

    /// Listing its own replaces its base's list, and it still runs its base's binary.
    #[test]
    fn a_variants_bases_helpers_are_its_helpers() {
        use crate::{Draft, Sources, Written};

        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
        let text = "id = \"my-claude\"\nextends = \"claude\"\nmin_engine_version = 26\n\
                    own_arguments = [\"--indexer\"]\n";
        let (manifests, warnings) = Manifests::load_with_draft(
            &Sources { shipped: Some(&shipped), ..Sources::default() },
            Draft {
                manifest: Written::parse(text).unwrap(),
                text,
                path: Path::new("my-claude.toml"),
            },
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let helper = process(10, "claude", &["claude", "--computer-use-helper"]);
        let alone = Wrapped { members: vec![helper], hinted: vec![10], hint: "my-claude" };
        assert_eq!(probe(1, Some(10), &alone, &manifests).agent, None);
        let saved = ["claude", "--computer-use-helper", "--resume", "s-1"].map(str::to_string);
        let (command, _) = manifests
            .resume_without_own_argument(&Agent::new("my-claude"), "s-1", &saved)
            .expect("the base's helper");
        assert_eq!(command.join(" "), "claude --resume s-1");
    }

    /// The path an agent was started from, which is what resumes it, only where its own first
    /// word is that path: a bare name is `PATH`'s to find, and a runtime is not the agent.
    #[test]
    fn an_agents_program_is_its_own_path_and_nothing_else() {
        let manifests = crate::manifests::shipped_in_checkout();
        let from = |argv: &[&str]| {
            let job = Job { group: 1, processes: vec![process(1, "claude", argv)] };
            agent_program(&job, &manifests)
        };
        assert_eq!(
            from(&["/Users/a/.claude/local/claude", "--model", "opus"]).as_deref(),
            Some("/Users/a/.claude/local/claude")
        );
        assert_eq!(from(&["claude", "--model", "opus"]), None, "a bare name is PATH's");
        let scripted = Job {
            group: 1,
            processes: vec![process(1, "sh", &["/bin/sh", "/home/a/bin/claude", "--model"])],
        };
        assert_eq!(agent_program(&scripted, &manifests), None, "the runtime is not the agent");
    }

    #[test]
    fn a_symlinked_argv0_resolves_to_the_agent_it_points_at() {
        let dir = std::env::temp_dir().join(format!("zeno-detect-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("opencode");
        let link = dir.join("agent");
        std::fs::write(&target, b"#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let job = Job {
            group: 42,
            processes: vec![Process {
                pid: 42,
                parent: None,
                name: "MainThread".to_string(),
                argv0: None,
                argv: Some(vec![
                    link.to_string_lossy().into_owned(),
                    "--use-system-ca".to_string(),
                    "/tmp/index.js".to_string(),
                ]),
            }],
        };
        let identified = identify_in_job(&job, &crate::manifests::shipped_in_checkout());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(identified, Some((Agent::new("opencode"), "opencode".to_string())));
    }
}
